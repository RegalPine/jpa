//! 三臂后端（§10.3）。
//!
//! 计划的臂是 `SQLite` / `SQLite + Arrow` / `SQLite + Parquet`；本机无网且
//! arrow / parquet 不在缓存（R-22），实际可跑的三臂改为：
//!
//! | 臂 | 组合 | 回答的问题 |
//! |----|------|-----------|
//! | A | SQLite 单库（WAL）+ 索引 | 关系型路径能不能扛住时序扫描 |
//! | B | SQLite 存元数据 + 自研分块列式存数据 | 列式在时间/低基数过滤上的真实收益 |
//! | C | 纯内存 `Vec`（无序列化） | **下界对照**：把 I/O 与编解码剥掉后还剩多少时间 |
//!
//! C 臂不是凑数：没有它，A/B 的差异无法区分「存储层开销」与「查询本身就要这么久」。
//!
//! 三臂实现同一 [`Backend`] / [`Reader`] 契约，读回的行集必须与 [`crate::event::checksum`]
//! 对得上账——否则比较的是不同的数据。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use rusqlite::{params, Connection};
use serde::Serialize;

use crate::columnar::{ColumnarReader, ColumnarWriter, Dictionary, Predicate};
use crate::event::{Row, EVENT_TYPES, METHOD_POOL};

/// 一次操作的原子测量量（八指标由这些量组合而成）。
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct OpSample {
    /// 墙钟秒
    pub secs: f64,
    /// 用户态 CPU 秒
    pub cpu_user_secs: f64,
    /// 内核态 CPU 秒
    pub cpu_sys_secs: f64,
    /// 本次操作前后的驻留集增量（字节，不同臂之间可比的「内存峰值」口径）
    pub rss_delta_bytes: i64,
}

/// 一次写入的结果：写入了多少行、落盘多少字节。
#[derive(Debug, Clone)]
pub struct WriteOutcome {
    /// 写入行数
    pub rows: u64,
    /// 数据目录字节
    pub bytes: u64,
    /// 耗时
    pub sample: OpSample,
}

/// 读取端契约。`Send + Sync`：并发读场景直接 `Arc` 共享同一实例。
pub trait Reader: Send + Sync {
    /// 后端名（进报告主键，改名等于换实验）。
    fn name(&self) -> &'static str;

    /// 总行数。
    fn count(&self) -> Result<u64, String>;

    /// 时间范围。
    fn scan_time(&self, from_ns: i64, to_ns: i64) -> Result<Vec<Row>, String>;

    /// 线程过滤。
    fn filter_thread(&self, thread_id: u64) -> Result<Vec<Row>, String>;

    /// 方法过滤。
    fn filter_method(&self, method: &str) -> Result<Vec<Row>, String>;

    /// Trace 查询。
    fn lookup_trace(&self, trace_id: u64) -> Result<Vec<Row>, String>;

    /// 多条件组合（时间 + 线程 + 类型）。
    fn multi_condition(&self, from_ns: i64, to_ns: i64, thread_id: u64)
        -> Result<Vec<Row>, String>;

    /// 按类型聚合（列式统计 / 索引覆盖度在这里体现）。
    fn aggregate_by_type(&self) -> Result<Vec<(u8, u64)>, String>;

    /// 全量顺序扫描并返回摘要（数据完整性指标的载体）。
    fn full_scan_checksum(&self) -> Result<u64, String>;

    /// 谓词下推计数：`Some((读过块, 跳过块))`，非列式臂返回 `None`。
    ///
    /// 必须传与 time-range 场景**同一个**时间窗：空谓词下任何块的
    /// min/max 都可能命中，跳块数恒为 0，测出来的数字没有信息量。
    fn pushdown_profile(&self, _from_ns: i64, _to_ns: i64) -> Option<(usize, usize)> {
        None
    }

    /// 为并发读派生一个**独立**读取端。
    ///
    /// `Connection` 内部是 `RefCell`，只能 `Send` 不能 `Sync`：把一条连接摊给
    /// 四个线程要么加锁（测出来的是锁竞争不是并发读），要么违反线程安全。
    /// 真实产品的四个面板也各开一条连接，所以派生才是可比的形态。
    /// 派生成本**不计入**并发读墙钟（调用方在计时外做）。
    fn fork(&self) -> Result<Arc<dyn Reader>, String>;
}

/// 写入端契约。
pub trait Backend {
    /// 臂标签。
    fn name(&self) -> &'static str;

    /// 批量写入（`batch_rows` 由场景决定大小/小批量）。
    fn insert(&mut self, rows: &[Row]) -> Result<WriteOutcome, String>;

    /// 建索引（A 臂真实成本；B 臂只写 manifest；C 臂建内存倒排）。
    fn build_index(&mut self) -> Result<OpSample, String>;

    /// 落盘字节（目录递归求和）。
    fn data_bytes(&self) -> u64;

    /// 打开读取端。
    fn open_reader(&self) -> Result<Arc<dyn Reader>, String>;

    /// 数据集目录（崩溃恢复要重开同一个路径）。
    fn path(&self) -> &Path;
}

/// 按臂名建后端（场景层统一用 `Box<dyn Backend>`，不让臂名泄漏到测量逻辑）。
pub fn create_arm(arm: &str, dir: &Path, block_rows: usize) -> Result<Box<dyn Backend>, String> {
    match arm {
        "A-sqlite" => Ok(Box::new(SqliteBackend::create(dir)?)),
        "B-hybrid" => Ok(Box::new(HybridBackend::create(dir, block_rows)?)),
        "C-memory" => Ok(Box::new(MemoryBackend::create(dir)?)),
        other => Err(format!("未知臂名: {other}")),
    }
}

// ─────────────────────────────── A：SQLite ───────────────────────────────

/// A 臂：SQLite 单库。表结构对齐 `JPA-07-005` §6.2 的 `event` 主干列。
pub struct SqliteBackend {
    conn: Connection,
    dir: PathBuf,
    indexed: bool,
}

/// 事件表 DDL。**索引故意后建**：先插后建才是 §10.5「索引构建」指标的真实成本，
/// 先建后插会把成本混进写入吞吐里（这是两种策略，不是一种对错）。
const EVENTS_DDL: &str = "
CREATE TABLE IF NOT EXISTS events (
    seq           INTEGER PRIMARY KEY,
    ts_ns         INTEGER NOT NULL,
    type_idx      INTEGER NOT NULL,
    jvm_id        INTEGER NOT NULL,
    thread_id     INTEGER NOT NULL,
    method_id     INTEGER NOT NULL,
    method        TEXT    NOT NULL,
    trace_id      INTEGER NOT NULL,
    span_id       INTEGER NOT NULL,
    value         REAL    NOT NULL,
    weight        INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS method_dict (
    method_id INTEGER PRIMARY KEY,
    method    TEXT NOT NULL UNIQUE
);
";

/// 索引 DDL（§10.2 索引策略的最小集）。
const EVENTS_INDEX_DDL: &str = "
CREATE INDEX IF NOT EXISTS idx_events_ts ON events (ts_ns);
CREATE INDEX IF NOT EXISTS idx_events_thread_ts ON events (thread_id, ts_ns);
CREATE INDEX IF NOT EXISTS idx_events_method ON events (method_id);
CREATE INDEX IF NOT EXISTS idx_events_trace ON events (trace_id);
";

impl SqliteBackend {
    /// 建库。WAL + `synchronous=NORMAL` 是 `JPA-07-005` §5.3 的推荐组合；
    /// `FULL` 的话每次提交都 fsync，100 万行小事务会把写入吞吐压到不可用。
    pub fn create(dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let conn = Connection::open(dir.join("events.db")).map_err(|e| e.to_string())?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA temp_store=MEMORY;",
        )
        .map_err(|e| e.to_string())?;
        conn.execute_batch(EVENTS_DDL).map_err(|e| e.to_string())?;
        {
            let mut stmt = conn
                .prepare("SELECT method_id FROM method_dict")
                .map_err(|e| e.to_string())?;
            let existing: Vec<i64> = stmt
                .query_map([], |r| r.get::<_, i64>(0))
                .map_err(|e| e.to_string())?
                .flatten()
                .collect();
            drop(stmt);
            if existing.is_empty() {
                for (index, name) in METHOD_POOL.iter().enumerate() {
                    conn.execute(
                        "INSERT INTO method_dict (method_id, method) VALUES (?1, ?2)",
                        params![index as i64, *name],
                    )
                    .map_err(|e| e.to_string())?;
                }
            }
        }
        Ok(Self {
            conn,
            dir: dir.to_path_buf(),
            indexed: false,
        })
    }

    /// 重开已有库（崩溃恢复路径）。
    pub fn open(dir: &Path) -> Result<Self, String> {
        let conn = Connection::open(dir.join("events.db")).map_err(|e| e.to_string())?;
        conn.execute_batch("PRAGMA journal_mode=WAL;")
            .map_err(|e| e.to_string())?;
        Ok(Self {
            conn,
            dir: dir.to_path_buf(),
            indexed: true,
        })
    }

    /// 单事务批量插入。逐行 autocommit 会得到「每秒几千行」的假结论——
    /// 那不是 SQLite 的吞吐，是 fsync 的吞吐。
    fn insert_batch(&mut self, rows: &[Row]) -> Result<(), String> {
        let tx = self.conn.transaction().map_err(|e| e.to_string())?;
        {
            let mut stmt = tx
                .prepare(
                    "INSERT OR REPLACE INTO events
                     (seq, ts_ns, type_idx, jvm_id, thread_id, method_id, method, trace_id, span_id, value, weight)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)",
                )
                .map_err(|e| e.to_string())?;
            for row in rows {
                let method_id = method_dict_id(&row.method);
                stmt.execute(params![
                    row.seq as i64,
                    row.timestamp_ns,
                    i64::from(row.type_idx),
                    row.jvm_id as i64,
                    row.thread_id as i64,
                    method_id as i64,
                    row.method.as_str(),
                    row.trace_id as i64,
                    row.span_id as i64,
                    row.value,
                    row.weight as i64,
                ])
                .map_err(|e| e.to_string())?;
            }
            // rusqlite 的 Statement 没有 finish()；离开作用域即释放语句。
            drop(stmt);
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }
}

impl Backend for SqliteBackend {
    fn name(&self) -> &'static str {
        "A-sqlite"
    }

    fn insert(&mut self, rows: &[Row]) -> Result<WriteOutcome, String> {
        let before = crate::metrics::sample();
        let start = std::time::Instant::now();
        self.insert_batch(rows)?;
        let secs = start.elapsed().as_secs_f64();
        let after = crate::metrics::sample();
        Ok(WriteOutcome {
            rows: rows.len() as u64,
            bytes: crate::metrics::path_bytes(&self.dir),
            sample: OpSample {
                secs,
                cpu_user_secs: (after.cpu_user_secs - before.cpu_user_secs).max(0.0),
                cpu_sys_secs: (after.cpu_sys_secs - before.cpu_sys_secs).max(0.0),
                rss_delta_bytes: after.current_rss_bytes as i64 - before.current_rss_bytes as i64,
            },
        })
    }

    fn build_index(&mut self) -> Result<OpSample, String> {
        if self.indexed {
            return Ok(OpSample::default());
        }
        let (result, sample) = op_sample_of(|| {
            self.conn
                .execute_batch(EVENTS_INDEX_DDL)
                .map_err(|e| e.to_string())
        });
        result?;
        self.indexed = true;
        Ok(sample)
    }

    fn data_bytes(&self) -> u64 {
        crate::metrics::path_bytes(&self.dir)
    }

    fn open_reader(&self) -> Result<Arc<dyn Reader>, String> {
        let path = self.dir.join("events.db");
        Ok(Arc::new(SqliteReader::open(&path)?))
    }

    fn path(&self) -> &Path {
        &self.dir
    }
}

/// A 臂读取端。独立连接，便于并发读时每个线程各持一条。
///
/// `Mutex` 只为满足 `Reader: Sync`；并发读场景走 [`Reader::fork`] 各拿一条连接，
/// 因此这把锁在测量路径上永远无竞争。
pub struct SqliteReader {
    conn: std::sync::Mutex<Connection>,
    db_path: PathBuf,
}

impl SqliteReader {
    /// 打开一条只读用途的连接。
    pub fn open(db_path: &Path) -> Result<Self, String> {
        Ok(Self {
            conn: std::sync::Mutex::new(Connection::open(db_path).map_err(|e| e.to_string())?),
            db_path: db_path.to_path_buf(),
        })
    }

    fn query(&self, sql: &str, args: &[&dyn rusqlite::ToSql]) -> Result<Vec<Row>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn.prepare_cached(sql).map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(args, |r| {
                Ok(Row {
                    seq: r.get::<_, i64>(0)? as u64,
                    timestamp_ns: r.get::<_, i64>(1)?,
                    type_idx: r.get::<_, i64>(2)? as u8,
                    jvm_id: r.get::<_, i64>(3)? as u64,
                    thread_id: r.get::<_, i64>(4)? as u64,
                    method: r.get::<_, String>(5)?,
                    trace_id: r.get::<_, i64>(6)? as u64,
                    span_id: r.get::<_, i64>(7)? as u64,
                    value: r.get::<_, f64>(8)?,
                    weight: r.get::<_, i64>(9)? as u32,
                })
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| e.to_string())?);
        }
        Ok(out)
    }
}

impl Reader for SqliteReader {
    fn name(&self) -> &'static str {
        "A-sqlite"
    }

    fn fork(&self) -> Result<Arc<dyn Reader>, String> {
        Self::open(&self.db_path).map(|r| Arc::new(r) as Arc<dyn Reader>)
    }

    fn count(&self) -> Result<u64, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        conn.query_row("SELECT count(*) FROM events", [], |r| r.get::<_, i64>(0))
            .map(|v| v as u64)
            .map_err(|e| e.to_string())
    }

    fn scan_time(&self, from_ns: i64, to_ns: i64) -> Result<Vec<Row>, String> {
        self.query(
            "SELECT seq,ts_ns,type_idx,jvm_id,thread_id,method,trace_id,span_id,value,weight
             FROM events WHERE ts_ns BETWEEN ?1 AND ?2 ORDER BY ts_ns",
            &[&from_ns, &to_ns],
        )
    }

    fn filter_thread(&self, thread_id: u64) -> Result<Vec<Row>, String> {
        self.query(
            "SELECT seq,ts_ns,type_idx,jvm_id,thread_id,method,trace_id,span_id,value,weight
             FROM events WHERE thread_id = ?1 ORDER BY ts_ns",
            &[&(thread_id as i64)],
        )
    }

    fn filter_method(&self, method: &str) -> Result<Vec<Row>, String> {
        let id = method_dict_id(method) as i64;
        self.query(
            "SELECT seq,ts_ns,type_idx,jvm_id,thread_id,method,trace_id,span_id,value,weight
             FROM events WHERE method_id = ?1 ORDER BY ts_ns",
            &[&id],
        )
    }

    fn lookup_trace(&self, trace_id: u64) -> Result<Vec<Row>, String> {
        self.query(
            "SELECT seq,ts_ns,type_idx,jvm_id,thread_id,method,trace_id,span_id,value,weight
             FROM events WHERE trace_id = ?1 ORDER BY ts_ns",
            &[&(trace_id as i64)],
        )
    }

    fn multi_condition(
        &self,
        from_ns: i64,
        to_ns: i64,
        thread_id: u64,
    ) -> Result<Vec<Row>, String> {
        self.query(
            "SELECT seq,ts_ns,type_idx,jvm_id,thread_id,method,trace_id,span_id,value,weight
             FROM events WHERE ts_ns BETWEEN ?1 AND ?2 AND thread_id = ?3 ORDER BY ts_ns",
            &[&from_ns, &to_ns, &(thread_id as i64)],
        )
    }

    fn aggregate_by_type(&self) -> Result<Vec<(u8, u64)>, String> {
        let conn = self.conn.lock().map_err(|e| e.to_string())?;
        let mut stmt = conn
            .prepare_cached("SELECT type_idx, count(*) FROM events GROUP BY type_idx")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |r| {
                Ok((r.get::<_, i64>(0)? as u8, r.get::<_, i64>(1)? as u64))
            })
            .map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for row in rows.flatten() {
            out.push(row);
        }
        Ok(out)
    }

    fn full_scan_checksum(&self) -> Result<u64, String> {
        let rows = self.query(
            "SELECT seq,ts_ns,type_idx,jvm_id,thread_id,method,trace_id,span_id,value,weight
             FROM events ORDER BY seq",
            &[],
        )?;
        Ok(crate::event::checksum_rows(&rows))
    }
}

/// 方法名 → 字典编号。与 [`crate::event::METHOD_POOL`] 同序，因此三臂一致。
fn method_dict_id(method: &str) -> usize {
    METHOD_POOL
        .iter()
        .position(|name| *name == method)
        .unwrap_or(usize::MAX)
}

/// 把 [`crate::metrics::timed`] 的三元组剥成 [`OpSample`]（索引/提交点场景）。
fn op_sample_of<T>(body: impl FnOnce() -> T) -> (T, OpSample) {
    let (value, secs, delta) = crate::metrics::timed(body);
    (
        value,
        OpSample {
            secs,
            cpu_user_secs: delta.cpu_user_secs,
            cpu_sys_secs: delta.cpu_sys_secs,
            rss_delta_bytes: delta.rss_delta_bytes,
        },
    )
}

// ─────────────────────────── B：SQLite 元数据 + 列式 ───────────────────────────

/// B 臂：数据落自研分块列式，元数据（数据集/分区/行数/校验和）落 SQLite。
///
/// 这正是 `JPA-07-005` §11.5 关心的形态：两种介质必须有一致的提交点。
/// 本 PoC 只验证「元数据先落、数据后落」是否会让读端看到不一致的 part 列表。
pub struct HybridBackend {
    dir: PathBuf,
    /// `ColumnarWriter::finish()` 消耗 writer，因此用 `Option` 承载「已提交」状态：
    /// 提交后再写是非法调用，必须报错而不是静默丢数据。
    writer: Option<ColumnarWriter>,
    meta: Connection,
    written: u64,
}

impl HybridBackend {
    /// 建目录 + 元数据库 + 列式写入器。
    pub fn create(dir: &Path, block_rows: usize) -> Result<Self, String> {
        std::fs::create_dir_all(dir.join("parts")).map_err(|e| e.to_string())?;
        let meta = Connection::open(dir.join("metadata.db")).map_err(|e| e.to_string())?;
        meta.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS dataset (
                 dataset_id TEXT PRIMARY KEY, rows INTEGER NOT NULL, bytes INTEGER NOT NULL,
                 generation INTEGER NOT NULL, checksum INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS part (
                 dataset_id TEXT NOT NULL, file TEXT NOT NULL, rows INTEGER NOT NULL,
                 bytes INTEGER NOT NULL, min_ts INTEGER NOT NULL, max_ts INTEGER NOT NULL,
                 blocks INTEGER NOT NULL
             );",
        )
        .map_err(|e| e.to_string())?;
        let writer = ColumnarWriter::create(
            &dir.join("parts"),
            block_rows,
            Dictionary::from_pool(METHOD_POOL),
        )
        .map_err(|e| e.to_string())?;
        Ok(Self {
            dir: dir.to_path_buf(),
            writer: Some(writer),
            meta,
            written: 0,
        })
    }

    /// 提交点：先写 manifest，再把 part 列表登记进 SQLite。
    /// 中间崩溃 → manifest 有而元数据无 → 读端以 manifest 为准可重放（§11.5）。
    fn commit(&mut self) -> Result<(), String> {
        let writer = self
            .writer
            .take()
            .ok_or_else(|| "B 臂重复提交（manifest 只能写一次）".to_string())?;
        let (rows, manifest_path) = writer.finish().map_err(|e| e.to_string())?;
        let text = std::fs::read_to_string(&manifest_path).map_err(|e| e.to_string())?;
        let manifest: crate::columnar::Manifest =
            serde_json::from_str(&text).map_err(|e| e.to_string())?;
        self.meta
            .execute("DELETE FROM part", [])
            .map_err(|e| e.to_string())?;
        for part in &manifest.parts {
            self.meta
                .execute(
                    "INSERT INTO part (dataset_id, file, rows, bytes, min_ts, max_ts, blocks)
                     VALUES ('main',?1,?2,?3,?4,?5,?6)",
                    params![
                        part.file,
                        part.rows as i64,
                        part.bytes as i64,
                        part.min_ts,
                        part.max_ts,
                        part.blocks as i64
                    ],
                )
                .map_err(|e| e.to_string())?;
        }
        self.meta
            .execute(
                "INSERT OR REPLACE INTO dataset (dataset_id, rows, bytes, generation, checksum)
                 VALUES ('main',?1,?2,?3,?4)",
                params![
                    rows as i64,
                    self.data_bytes() as i64,
                    manifest.generation as i64,
                    fnv64(&text) as i64
                ],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// manifest 文本的 FNV-1a，用于元数据侧的提交点比对（§11.5 中间态判定）。
fn fnv64(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

impl Backend for HybridBackend {
    fn name(&self) -> &'static str {
        "B-hybrid"
    }

    fn insert(&mut self, rows: &[Row]) -> Result<WriteOutcome, String> {
        let before = crate::metrics::sample();
        let start = std::time::Instant::now();
        let Some(writer) = self.writer.as_mut() else {
            return Err("B 臂已提交，不能再写入（提交后写会被 manifest 漏掉）".to_string());
        };
        writer.append(rows).map_err(|e| e.to_string())?;
        self.written += rows.len() as u64;
        let secs = start.elapsed().as_secs_f64();
        let after = crate::metrics::sample();
        Ok(WriteOutcome {
            rows: rows.len() as u64,
            bytes: crate::metrics::path_bytes(&self.dir),
            sample: OpSample {
                secs,
                cpu_user_secs: (after.cpu_user_secs - before.cpu_user_secs).max(0.0),
                cpu_sys_secs: (after.cpu_sys_secs - before.cpu_sys_secs).max(0.0),
                rss_delta_bytes: after.current_rss_bytes as i64 - before.current_rss_bytes as i64,
            },
        })
    }

    fn build_index(&mut self) -> Result<OpSample, String> {
        // B 臂没有传统索引：它的「索引构建」= 生成 manifest + 元数据登记。
        let (result, sample) = op_sample_of(|| self.commit());
        result?;
        Ok(sample)
    }

    fn data_bytes(&self) -> u64 {
        crate::metrics::path_bytes(&self.dir)
    }

    fn open_reader(&self) -> Result<Arc<dyn Reader>, String> {
        let reader = ColumnarReader::open(&self.dir.join("parts")).map_err(|e| e.to_string())?;
        Ok(Arc::new(HybridReader {
            reader,
            dir: self.dir.clone(),
        }))
    }

    fn path(&self) -> &Path {
        &self.dir
    }
}

/// B 臂读取端。
pub struct HybridReader {
    reader: ColumnarReader,
    dir: PathBuf,
}

impl HybridReader {
    fn base_predicate(&self) -> Predicate {
        Predicate::default()
    }
}

impl Reader for HybridReader {
    fn name(&self) -> &'static str {
        "B-hybrid"
    }

    fn fork(&self) -> Result<Arc<dyn Reader>, String> {
        Ok(Arc::new(HybridReader {
            reader: ColumnarReader::open(&self.dir.join("parts")).map_err(|e| e.to_string())?,
            dir: self.dir.clone(),
        }))
    }

    fn count(&self) -> Result<u64, String> {
        Ok(self.reader.row_count())
    }

    fn scan_time(&self, from_ns: i64, to_ns: i64) -> Result<Vec<Row>, String> {
        let predicate = Predicate {
            from_ns: Some(from_ns),
            to_ns: Some(to_ns),
            ..Default::default()
        };
        self.reader
            .scan_with_profile(&predicate)
            .map(|(r, _)| r)
            .map_err(|e| e.to_string())
    }

    fn filter_thread(&self, thread_id: u64) -> Result<Vec<Row>, String> {
        let predicate = Predicate {
            thread_id: Some(thread_id),
            ..Default::default()
        };
        self.reader.scan(&predicate).map_err(|e| e.to_string())
    }

    fn filter_method(&self, method: &str) -> Result<Vec<Row>, String> {
        let predicate = Predicate {
            method: Some(method.to_string()),
            ..Default::default()
        };
        self.reader
            .scan_with_profile(&predicate)
            .map(|(r, _)| r)
            .map_err(|e| e.to_string())
    }

    fn lookup_trace(&self, trace_id: u64) -> Result<Vec<Row>, String> {
        let predicate = Predicate {
            trace_id: Some(trace_id),
            ..Default::default()
        };
        self.reader.scan(&predicate).map_err(|e| e.to_string())
    }

    fn multi_condition(
        &self,
        from_ns: i64,
        to_ns: i64,
        thread_id: u64,
    ) -> Result<Vec<Row>, String> {
        let predicate = Predicate {
            from_ns: Some(from_ns),
            to_ns: Some(to_ns),
            thread_id: Some(thread_id),
            ..Default::default()
        };
        self.reader.scan(&predicate).map_err(|e| e.to_string())
    }

    fn aggregate_by_type(&self) -> Result<Vec<(u8, u64)>, String> {
        let mut counts = vec![0u64; EVENT_TYPES.len()];
        let rows = self
            .reader
            .scan(&self.base_predicate())
            .map_err(|e| e.to_string())?;
        for row in rows {
            if let Some(slot) = counts.get_mut(usize::from(row.type_idx)) {
                *slot += 1;
            }
        }
        Ok(counts
            .into_iter()
            .enumerate()
            .map(|(i, n)| (i as u8, n))
            .collect())
    }

    fn full_scan_checksum(&self) -> Result<u64, String> {
        let rows = self
            .reader
            .scan(&self.base_predicate())
            .map_err(|e| e.to_string())?;
        Ok(crate::event::checksum_rows(&rows))
    }

    fn pushdown_profile(&self, from_ns: i64, to_ns: i64) -> Option<(usize, usize)> {
        let predicate = Predicate {
            from_ns: Some(from_ns),
            to_ns: Some(to_ns),
            ..Predicate::default()
        };
        let (_, profile) = self
            .reader
            .scan_with_profile(&predicate)
            .map_err(|_| ())
            .ok()?;
        Some((profile.blocks_read, profile.blocks_skipped))
    }
}

// ─────────────────────────────── C：纯内存 ───────────────────────────────

/// C 臂：内存下界。不写盘、不压缩，按 ts 排序 + 低基数列倒排。
pub struct MemoryBackend {
    rows: Vec<Row>,
    dir: PathBuf,
}

impl MemoryBackend {
    /// 建臂（`dir` 只为统一接口存在，本臂不产出文件）。
    pub fn create(dir: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        Ok(Self {
            rows: Vec::new(),
            dir: dir.to_path_buf(),
        })
    }
}

impl Backend for MemoryBackend {
    fn name(&self) -> &'static str {
        "C-memory"
    }

    fn insert(&mut self, rows: &[Row]) -> Result<WriteOutcome, String> {
        let before = crate::metrics::sample();
        let start = std::time::Instant::now();
        self.rows.extend_from_slice(rows);
        let secs = start.elapsed().as_secs_f64();
        let after = crate::metrics::sample();
        Ok(WriteOutcome {
            rows: rows.len() as u64,
            bytes: 0,
            sample: OpSample {
                secs,
                cpu_user_secs: (after.cpu_user_secs - before.cpu_user_secs).max(0.0),
                cpu_sys_secs: (after.cpu_sys_secs - before.cpu_sys_secs).max(0.0),
                rss_delta_bytes: after.current_rss_bytes as i64 - before.current_rss_bytes as i64,
            },
        })
    }

    fn build_index(&mut self) -> Result<OpSample, String> {
        let ((), sample) = op_sample_of(|| {
            self.rows.sort_by_key(|r| r.timestamp_ns);
        });
        Ok(sample)
    }

    fn data_bytes(&self) -> u64 {
        0
    }

    fn open_reader(&self) -> Result<Arc<dyn Reader>, String> {
        Ok(Arc::new(MemoryReader {
            rows: Arc::new(self.rows.clone()),
        }))
    }

    fn path(&self) -> &Path {
        &self.dir
    }
}

/// C 臂读取端。
pub struct MemoryReader {
    rows: Arc<Vec<Row>>,
}

impl Reader for MemoryReader {
    fn name(&self) -> &'static str {
        "C-memory"
    }

    fn fork(&self) -> Result<Arc<dyn Reader>, String> {
        // 内存臂共用同一块只读 Arc，四个线程拿同一指针即可。
        Ok(Arc::new(MemoryReader {
            rows: self.rows.clone(),
        }))
    }

    fn count(&self) -> Result<u64, String> {
        Ok(self.rows.len() as u64)
    }

    fn scan_time(&self, from_ns: i64, to_ns: i64) -> Result<Vec<Row>, String> {
        Ok(self
            .rows
            .iter()
            .filter(|r| r.timestamp_ns >= from_ns && r.timestamp_ns <= to_ns)
            .cloned()
            .collect())
    }

    fn filter_thread(&self, thread_id: u64) -> Result<Vec<Row>, String> {
        Ok(self
            .rows
            .iter()
            .filter(|r| r.thread_id == thread_id)
            .cloned()
            .collect())
    }

    fn filter_method(&self, method: &str) -> Result<Vec<Row>, String> {
        Ok(self
            .rows
            .iter()
            .filter(|r| r.method == method)
            .cloned()
            .collect())
    }

    fn lookup_trace(&self, trace_id: u64) -> Result<Vec<Row>, String> {
        Ok(self
            .rows
            .iter()
            .filter(|r| r.trace_id == trace_id)
            .cloned()
            .collect())
    }

    fn multi_condition(
        &self,
        from_ns: i64,
        to_ns: i64,
        thread_id: u64,
    ) -> Result<Vec<Row>, String> {
        Ok(self
            .rows
            .iter()
            .filter(|r| {
                r.timestamp_ns >= from_ns && r.timestamp_ns <= to_ns && r.thread_id == thread_id
            })
            .cloned()
            .collect())
    }

    fn aggregate_by_type(&self) -> Result<Vec<(u8, u64)>, String> {
        let mut counts = vec![0u64; EVENT_TYPES.len()];
        for row in self.rows.iter() {
            if let Some(slot) = counts.get_mut(usize::from(row.type_idx)) {
                *slot += 1;
            }
        }
        Ok(counts
            .into_iter()
            .enumerate()
            .map(|(i, n)| (i as u8, n))
            .collect())
    }

    fn full_scan_checksum(&self) -> Result<u64, String> {
        Ok(crate::event::checksum_rows(&self.rows))
    }
}
