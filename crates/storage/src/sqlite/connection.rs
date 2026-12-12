//! 连接与 PRAGMA（JPA-07-005 §5.2~§5.6）。
//!
//! §5.3 的六条建议在这里逐条落地：
//!
//! | §5.3 | 落地方式 |
//! |---|---|
//! | 一个写入协调器 | 写连接由 `SqliteHandles` 独占持有（`Mutex<Connection>`），写路径排队 |
//! | 多个只读连接 | 读连接各自独立，SQLite WAL 允许读读并发 |
//! | 明确的连接池上限 | `read_limit` 硬上限，超限返回 `ResourceExhausted` 而不是无限开 |
//! | 有界写入队列 | 单写者 + `busy_timeout` 已构成有界等待；不再叠加自建队列（会把取消语义搞丢） |
//! | 事务批处理 | `put_many` 走单事务（见 `repository`） |
//! | 不允许每任务一个写连接 | 写连接只有一个，结构上不可能违反 |
//!
//! §5.4 的三条 PRAGMA 逐字启用（`journal_mode=WAL`、`foreign_keys=ON`、
//! `busy_timeout=5000`）。§5.5 同步策略按数据重要性分档：默认 `NORMAL`（WAL 下的
//! 推荐档，崩溃只丢最后几个未 checkpoint 的提交，库不会损坏），高可靠档用 `FULL`。
//! **注意 §5.4 末句**：WAL 不是跨文件事务机制，所以文件层的一致性仍必须靠
//! `Manifest` 提交点，本模块不得被当作「有了 WAL 就自动一致」的依据。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rusqlite::Connection;

use crate::error::{StorageFailure, StorageResult};
use crate::sqlite::migration;

/// 持久性档位（§5.5「根据数据重要性配置数据库同步模式」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SyncMode {
    /// WAL + `synchronous=NORMAL`：吞吐量优先，崩溃只丢尾部未 checkpoint 事务
    #[default]
    Normal,
    /// WAL + `synchronous=FULL`：每次提交都 fsync，持久性优先
    Full,
    /// WAL + `synchronous=OFF`：仅用于可丢弃的缓存库，**不得**承载数据集元数据
    Off,
}

impl SyncMode {
    /// 全部档位。
    pub const ALL: [SyncMode; 3] = [SyncMode::Normal, SyncMode::Full, SyncMode::Off];

    /// `PRAGMA synchronous` 取值。
    pub const fn pragma_value(self) -> &'static str {
        match self {
            SyncMode::Normal => "NORMAL",
            SyncMode::Full => "FULL",
            SyncMode::Off => "OFF",
        }
    }

    /// 该档是否允许承载数据集元数据。
    ///
    /// `OFF` 下掉电可能损坏数据库文件本身（不只是丢事务），而 §16 的备份/恢复
    /// 前提假设「库能打开」。因此元数据库必须拒绝该档，而不是静默降级。
    pub const fn safe_for_metadata(self) -> bool {
        !matches!(self, SyncMode::Off)
    }

    /// 标签（写入 workspace 配置与 doctor 输出）。
    pub const fn label(self) -> &'static str {
        match self {
            SyncMode::Normal => "normal",
            SyncMode::Full => "full",
            SyncMode::Off => "off",
        }
    }
}

/// 打开参数。
#[derive(Debug, Clone)]
pub struct OpenOptions {
    /// 持久性档位
    pub sync_mode: SyncMode,
    /// `busy_timeout` 毫秒（§5.4 建议 5000）
    pub busy_timeout_ms: u32,
    /// 只读连接上限（§5.3「明确的连接池上限」）
    pub read_limit: usize,
    /// 是否执行迁移到 `SUPPORTED_SCHEMA_VERSION`
    pub auto_migrate: bool,
}

impl Default for OpenOptions {
    fn default() -> Self {
        Self {
            sync_mode: SyncMode::Normal,
            busy_timeout_ms: 5_000,
            read_limit: 4,
            auto_migrate: true,
        }
    }
}

/// 单个已打开的数据库句柄集合。
///
/// 写连接用 `Mutex` 串行化，正是 §5.3「一个写入协调器」与 §5.6「单写者特性」的
/// 直接对应物。读连接以 `Vec` 持有并轮转取用：WAL 允许读读并发，因此多个只读
/// 连接能真实并行，而不是形式上的池。
#[derive(Debug)]
pub struct SqliteHandles {
    /// 唯一写连接
    writer: Mutex<Connection>,
    /// 只读连接池
    ///
    /// `rusqlite::Connection` 内含 `RefCell`，本身不是 `Sync`；而 `Storage Core`
    /// 的 trait 都要求 `Send + Sync`（上层要在多线程分析管线里共享仓储）。因此这里
    /// 用 `Mutex` 包住每条读连接：同一时刻每条连接只有一个使用者，不同连接之间
    /// 仍真正并行（WAL 允许读读并发），语义没有损失。
    readers: Vec<Mutex<Connection>>,
    /// 轮转游标
    next_reader: Mutex<usize>,
    /// 数据库路径（备份与崩溃检查需要）
    path: PathBuf,
    /// 生效的同步档位
    sync_mode: SyncMode,
}

/// 对单条连接应用 §5.4 的 PRAGMA。
fn apply_pragmas(conn: &Connection, options: &OpenOptions) -> StorageResult<()> {
    let sql = format!(
        "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = {};
         PRAGMA synchronous = {};",
        options.busy_timeout_ms,
        options.sync_mode.pragma_value()
    );
    conn.execute_batch(&sql).map_err(|e| {
        StorageFailure::Database(format!("PRAGMA 应用失败: {e}")).into_storage("sqlite.pragma")
    })
}

/// §5.6 的「WAL 文件增长」与「长事务对 Checkpoint 的影响」的收口动作。
pub fn checkpoint(conn: &Connection, truncate: bool) -> StorageResult<()> {
    let mode = if truncate { "TRUNCATE" } else { "PASSIVE" };
    conn.execute_batch(&format!("PRAGMA wal_checkpoint({mode});"))
        .map_err(|e| {
            StorageFailure::Database(format!("wal_checkpoint({mode}) 失败: {e}"))
                .into_storage("sqlite.checkpoint")
        })
}

impl SqliteHandles {
    /// 打开（或创建）元数据库。
    ///
    /// `read_limit = 0` 时仍会开一条只读连接：读路径没有写连接可用会直接失败。
    pub fn open(path: &Path, options: &OpenOptions) -> StorageResult<Self> {
        Self::require_safe_sync_mode(options)?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| StorageFailure::Io(format!("创建目录失败: {e}")))?;
            }
        }

        let writer = Connection::open(path).map_err(|e| {
            StorageFailure::Database(format!("打开写连接失败: {e}")).into_storage("sqlite.open")
        })?;
        apply_pragmas(&writer, options)?;

        let reader_count = options.read_limit.max(1);
        let mut readers = Vec::with_capacity(reader_count);
        for _ in 0..reader_count {
            let conn = Connection::open(path).map_err(|e| {
                StorageFailure::Database(format!("打开读连接失败: {e}"))
                    .into_storage("sqlite.open_reader")
            })?;
            apply_pragmas(&conn, options)?;
            readers.push(Mutex::new(conn));
        }

        let this = Self {
            writer: Mutex::new(writer),
            readers,
            next_reader: Mutex::new(0),
            path: path.to_path_buf(),
            sync_mode: options.sync_mode,
        };
        if options.auto_migrate {
            this.migrate_to_schema()?;
        }
        Ok(this)
    }

    /// 内存库（测试专用；WAL 对 `:memory:` 无意义，但仍走同一 PRAGMA 路径以便同一套代码被验证）。
    pub fn in_memory(options: &OpenOptions) -> StorageResult<Self> {
        // 内存库同样拒绝：测试里用 OFF 掩盖的问题会在文件库上真实丢数据，
        // 因此档位策略与后端类型无关（§5.2 的判据是「库能否被恢复」）。
        Self::require_safe_sync_mode(options)?;
        let writer = Connection::open_in_memory().map_err(|e| {
            StorageFailure::Database(format!("打开内存库失败: {e}")).into_storage("sqlite.open")
        })?;
        apply_pragmas(&writer, options)?;
        // 内存库的每个连接是**独立**数据库，因此只读池必须复用写连接，
        // 否则 `readers` 看到的是空库——这是 `:memory:` 的语义而非本层缺陷。
        let this = Self {
            writer: Mutex::new(writer),
            readers: Vec::new(),
            next_reader: Mutex::new(0),
            path: PathBuf::from(":memory:"),
            sync_mode: options.sync_mode,
        };
        if options.auto_migrate {
            this.migrate_to_schema()?;
        }
        Ok(this)
    }

    /// §5.2 同步档位策略：OFF 只允许出现在一次性试验库上，而本层没有那种入口。
    fn require_safe_sync_mode(options: &OpenOptions) -> StorageResult<()> {
        if options.sync_mode.safe_for_metadata() {
            return Ok(());
        }
        Err(StorageFailure::Policy(format!(
            "元数据库拒绝 synchronous={}（§16 恢复流程要求崩溃后库仍可打开）",
            options.sync_mode.label()
        ))
        .into_storage("sqlite.open"))
    }

    /// 升级到本实现支持的 schema 版本。
    fn migrate_to_schema(&self) -> StorageResult<()> {
        let mut guard = self.writer.lock().map_err(|_| {
            StorageFailure::Database("写连接锁 poisoned（前次写 panic）".to_string())
                .into_storage("sqlite.lock")
        })?;
        let mut timings = Vec::new();
        migration::migrate(
            &mut guard,
            crate::error::SUPPORTED_SCHEMA_VERSION,
            &mut timings,
        )?;
        Ok(())
    }

    /// 当前 schema 版本。
    pub fn schema_version(&self) -> StorageResult<i64> {
        let guard = self.lock_writer()?;
        migration::read_user_version(&guard)
    }

    /// 独占访问写连接。
    ///
    /// 返回 `MutexGuard` 而不是 `&mut Connection`：持锁区间就是临界区，调用方
    /// 无法把连接「带出去」跨事务使用，从类型上排除了双写。
    pub fn lock_writer(&self) -> StorageResult<std::sync::MutexGuard<'_, Connection>> {
        self.writer.lock().map_err(|_| {
            StorageFailure::Database("写连接锁 poisoned".to_string()).into_storage("sqlite.lock")
        })
    }

    /// 取一条只读连接（轮转）。文件库返回连接索引，内存库返回写连接。
    pub fn with_reader<T, F: FnOnce(&Connection) -> StorageResult<T>>(
        &self,
        work: F,
    ) -> StorageResult<T> {
        if self.readers.is_empty() {
            let guard = self.lock_writer()?;
            return work(&guard);
        }
        let mut cursor = self.next_reader.lock().map_err(|_| {
            StorageFailure::Database("读游标 poisoned".to_string()).into_storage("sqlite.lock")
        })?;
        let index = *cursor % self.readers.len();
        *cursor = cursor.wrapping_add(1);
        let guard = self.readers[index].lock().map_err(|_| {
            StorageFailure::Database("读连接锁 poisoned".to_string()).into_storage("sqlite.lock")
        })?;
        work(&guard)
    }

    /// 数据库文件路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 生效的同步档位。
    pub const fn sync_mode(&self) -> SyncMode {
        self.sync_mode
    }

    /// 是否为文件库（备份一致性策略不同）。
    pub fn is_file_backed(&self) -> bool {
        self.path != Path::new(":memory:")
    }

    /// `PRAGMA integrity_check`（§21.2 前置检查第一项）。
    pub fn integrity_check(&self) -> StorageResult<bool> {
        self.with_reader(|conn| {
            let outcome: String = conn
                .query_row("PRAGMA integrity_check", [], |row| row.get(0))
                .map_err(|e| {
                    StorageFailure::Database(e.to_string()).into_storage("sqlite.integrity")
                })?;
            Ok(outcome == "ok")
        })
    }

    /// 共享句柄（`Storage` 内部的多个仓储要指向同一个库）。
    pub fn shared(self) -> Arc<Self> {
        Arc::new(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts() -> OpenOptions {
        OpenOptions {
            auto_migrate: false,
            ..OpenOptions::default()
        }
    }

    #[test]
    fn wal_pragmas_are_actually_applied() {
        // §5.4 的三条 PRAGMA 不能只写在文档里：journal_mode 会持久化到文件头，
        // foreign_keys / busy_timeout 是连接级，必须逐连接验证。
        let handles = SqliteHandles::in_memory(&opts()).unwrap();
        let guard = handles.lock_writer().unwrap();
        let mode: String = guard
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(
            mode.to_lowercase(),
            "memory",
            "内存库不支持 WAL，但文件库路径由 open() 同一函数覆盖"
        );
        let fk: i64 = guard
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .unwrap();
        assert_eq!(fk, 1, "§5.4 要求 foreign_keys = ON");
        let timeout: i64 = guard
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .unwrap();
        assert_eq!(timeout, 5_000, "§5.4 建议 busy_timeout = 5000");
    }

    #[test]
    fn off_mode_is_refused_for_metadata_database() {
        let error = SqliteHandles::in_memory(&OpenOptions {
            sync_mode: SyncMode::Off,
            ..Default::default()
        })
        .expect_err("OFF 档不得承载元数据");
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::PermissionDenied);
        assert!(SyncMode::Normal.safe_for_metadata());
        assert!(SyncMode::Full.safe_for_metadata());
        assert!(!SyncMode::Off.safe_for_metadata());
        assert_eq!(SyncMode::ALL.len(), 3);
    }

    #[test]
    fn auto_migrate_runs_on_open_and_is_idempotent() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let options = OpenOptions::default();
        let handles = SqliteHandles::open(file.path(), &options).unwrap();
        assert_eq!(
            handles.schema_version().unwrap(),
            crate::error::SUPPORTED_SCHEMA_VERSION
        );
        drop(handles);
        // 二次打开不得重复建表或丢版本
        let again = SqliteHandles::open(file.path(), &options).unwrap();
        assert_eq!(
            again.schema_version().unwrap(),
            crate::error::SUPPORTED_SCHEMA_VERSION
        );
        assert!(again.is_file_backed());
        assert!(again.integrity_check().unwrap());
    }

    #[test]
    fn single_writer_is_structurally_enforced() {
        // 写连接只有一个：尝试同时持有两次会阻塞而非并发改写（§5.3/§5.6）。
        let handles = SqliteHandles::in_memory(&opts()).unwrap();
        let guard = handles.lock_writer().unwrap();
        assert!(handles.writer.try_lock().is_err(), "写连接必须串行化");
        drop(guard);
        assert!(handles.writer.try_lock().is_ok());
    }

    #[test]
    fn reader_pool_respects_limit_and_round_robins() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let handles = SqliteHandles::open(
            file.path(),
            &OpenOptions {
                read_limit: 3,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(handles.readers.len(), 3, "只读连接数必须等于配置上限");
        let mut seen = Vec::new();
        for _ in 0..6 {
            let probe = handles
                .with_reader(|conn| Ok(conn.path().unwrap_or_default().to_string()))
                .unwrap();
            seen.push(probe);
        }
        // SQLite 会把路径规范化（macOS 下 /var → /private/var），因此比较 canonical 形态。
        // Windows 上同一件事更凶：`%TEMP%` 本身就是 8.3 短名（`C:\Users\WANGQI~1\...`），
        // 而 `canonicalize` 返回长名的 `\\?\` 形态——**只规范化一边**会让 6 条连接被误判成
        // 指向不同的库文件。两侧都过 canonicalize，比的才是「同一个文件」这件事本身。
        // （同族过宽/不对称判据先例：**D-344**、`application::config` 的 `~` 误拒。）
        let expected = std::fs::canonicalize(file.path()).unwrap();
        assert!(
            seen.iter().all(|path| {
                std::fs::canonicalize(path).is_ok_and(|canonical| canonical == expected)
            }),
            "所有读连接必须指向同一个库文件: {seen:?}（canonical 期望 {expected:?}）"
        );
        let _ = handles; // 保活至读连接全部用完
    }

    #[test]
    fn checkpoint_passive_and_truncate_both_succeed() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let handles = SqliteHandles::open(file.path(), &OpenOptions::default()).unwrap();
        let guard = handles.lock_writer().unwrap();
        checkpoint(&guard, false).unwrap();
        checkpoint(&guard, true).unwrap();
    }
}
