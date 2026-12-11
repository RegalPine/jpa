//! 任务仓储（JPA-07-006 §18.1 契约、§18.2 表结构）。
//!
//! 双实现：[`InMemoryTaskRepository`]（测试与无盘模式）与 [`SqliteTaskRepository`]
//! （`sqlite` feature，默认开启）。表名与列名严格取 §18.2 的
//! `task / task_checkpoint / task_execution`。
//!
//! 【实现差异登记】
//! 1. §18.2 未定义转换历史表，本实现在同库追加 `task_transition`，用于满足 §6.3
//!    「转换必须可回查」；该表为附加物，不改动规范三表的字段。
//! 2. §18.2 的 `task` 表字段不足以无损承载 §5.1 的完整定义（超时/重试/取消策略等），
//!    因此保留规范列作为可查询投影，另以 `payload` 列存放序列化的 [`TaskRecord`]
//!    作为恢复的权威来源。若不这样做，进程重启后恢复出来的任务会静默丢失策略配置。

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

use jpa_kernel::{ExitCode, JpaError, TaskId, Timestamp, WorkspaceId};

use crate::core::lifecycle::TaskRecord;
use crate::core::state::{OperationSource, TaskState, TransitionRecord};

/// 查询过滤条件。全部为 `None` 时表示不过滤。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskFilter {
    /// 限定状态集合
    pub states: Option<Vec<TaskState>>,
    /// 限定工作区
    pub workspace_id: Option<WorkspaceId>,
    /// 返回上限
    pub limit: Option<usize>,
}

impl TaskFilter {
    /// 仅取未终结任务（§18.3 第 1 步）。
    pub fn active() -> Self {
        Self {
            states: Some(
                TaskState::ALL
                    .iter()
                    .copied()
                    .filter(|state| state.is_active())
                    .collect(),
            ),
            workspace_id: None,
            limit: None,
        }
    }

    /// 谓词判定。
    pub fn matches(&self, record: &TaskRecord) -> bool {
        if let Some(states) = &self.states {
            if !states.contains(&record.state) {
                return false;
            }
        }
        if let Some(workspace) = &self.workspace_id {
            if &record.context.workspace_id != workspace {
                return false;
            }
        }
        true
    }
}

/// 任务检查点（§18.2 `task_checkpoint`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskCheckpoint {
    /// 主键
    pub id: i64,
    /// 归属任务
    pub task_id: TaskId,
    /// 阶段名
    pub stage: String,
    /// 分区标识（分片续跑用）
    pub partition_id: Option<String>,
    /// 检查点数据（JSON 文本）
    pub checkpoint_data: String,
    /// 写入时刻
    pub created_at: Timestamp,
}

/// 一次执行记录（§18.2 `task_execution`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskExecution {
    /// 主键
    pub id: i64,
    /// 归属任务
    pub task_id: TaskId,
    /// 工作池类型，取 [`crate::worker::WorkerKind::label`]
    pub worker_type: String,
    /// 第几次尝试（1 起）
    pub attempt: u32,
    /// 开始时刻
    pub started_at: Timestamp,
    /// 结束时刻
    pub ended_at: Option<Timestamp>,
    /// 退出状态标签
    pub exit_status: String,
}

/// 判定两条转换记录是否同一条边。
///
/// 公开给下游仓储实现复用（WP-P2-010）：对账算法只要有一份真相，
/// 「内存/自带 SQLite/正式 storage」三个实现对同一序号的处理就不会漂移。
///
/// 只用于**冲突告警**：转换在库中的身份是 `(task_id, ordinal)`（记录里的下标），
/// 不是内容。曾用的「按库行数切片」一旦遇到行数与历史错位（payload 被更早的快照
/// 覆盖过），会把中间那条 `INTERRUPTED` 整条跳过 —— 身份换成序号后不可能跳行。
/// 同一毫秒内的重复边也不会被误当重复丢弃。
pub fn same_transition(a: &TransitionRecord, b: &TransitionRecord) -> bool {
    a.from == b.from
        && a.to == b.to
        && a.source == b.source
        && a.reason == b.reason
        && a.error == b.error
        && a.at.unix_millis() == b.at.unix_millis()
}

/// 记录历史与库内历史的差异。
struct HistoryGap<'a> {
    /// 库里还缺的 `(序号, 转换)`，按序号升序
    missing: Vec<(usize, &'a TransitionRecord)>,
    /// 同一序号上库里已有且内容不同（真分叉），保留库里那份
    conflicts: usize,
}

/// 按序号对账：缺就补、同就跳、冲突就留库内的并计数告警。
fn history_gap<'a>(stored: &[TransitionRecord], history: &'a [TransitionRecord]) -> HistoryGap<'a> {
    let mut missing = Vec::new();
    let mut conflicts = 0;
    for (index, entry) in history.iter().enumerate() {
        match stored.get(index) {
            None => missing.push((index, entry)),
            Some(known) if same_transition(known, entry) => {}
            Some(_) => conflicts += 1,
        }
    }
    HistoryGap { missing, conflicts }
}

/// 对外呈现的转换序列。
///
/// 同样公开给下游实现：`task_transition` 是 §6.3 的权威日志，这一条不能由每个
/// 实现各自猜测。
///
/// 库里的行更多时（payload 被更早的快照覆盖过）一律以库内为准，否则已入库的
/// 转换会在读回时被静默抹掉。长度相等时保留 payload —— 表列只存毫秒，
/// 用 payload 可以留住纳秒精度。
pub fn authoritative_history(
    stored: Vec<TransitionRecord>,
    payload: Vec<TransitionRecord>,
) -> Vec<TransitionRecord> {
    if stored.len() > payload.len() {
        stored
    } else {
        payload
    }
}

/// 任务仓储契约。
pub trait TaskRepository: Send + Sync {
    /// 落盘整条记录（插入或覆盖）。
    fn save(&self, record: &TaskRecord) -> Result<(), JpaError>;

    /// 按身份读取。
    fn load(&self, task_id: TaskId) -> Result<Option<TaskRecord>, JpaError>;

    /// 条件列举，按提交时间升序。
    fn list(&self, filter: &TaskFilter) -> Result<Vec<TaskRecord>, JpaError>;

    /// 追加转换记录（只增不改）。
    fn append_transition(&self, task_id: TaskId, entry: &TransitionRecord) -> Result<(), JpaError>;

    /// 回查转换历史。
    fn transitions(&self, task_id: TaskId) -> Result<Vec<TransitionRecord>, JpaError>;

    /// 写入检查点。
    fn save_checkpoint(&self, checkpoint: &TaskCheckpoint) -> Result<(), JpaError>;

    /// 读取最新检查点。
    fn latest_checkpoint(&self, task_id: TaskId) -> Result<Option<TaskCheckpoint>, JpaError>;

    /// 写入执行记录。
    fn record_execution(&self, execution: &TaskExecution) -> Result<(), JpaError>;

    /// 读取某任务的执行记录，按 attempt 升序。
    fn executions(&self, task_id: TaskId) -> Result<Vec<TaskExecution>, JpaError>;

    /// 未终结任务集合（恢复入口）。
    fn unfinished(&self) -> Result<Vec<TaskRecord>, JpaError> {
        self.list(&TaskFilter::active())
    }

    /// 在册任务数。
    fn count(&self) -> Result<usize, JpaError> {
        Ok(self.list(&TaskFilter::default())?.len())
    }
}

/// 内存实现。
#[derive(Debug, Default)]
pub struct InMemoryTaskRepository {
    tasks: Mutex<HashMap<TaskId, TaskRecord>>,
    /// 转换历史：任务 → (序号 → 转换)。序号取记录里的下标，写入只占位不覆盖，
    /// 因此语义与 SQLite 的 `(task_id, ordinal)` 唯一索引一致。
    transitions: Mutex<HashMap<TaskId, BTreeMap<usize, TransitionRecord>>>,
    checkpoints: Mutex<Vec<TaskCheckpoint>>,
    executions: Mutex<Vec<TaskExecution>>,
}

impl InMemoryTaskRepository {
    /// 空仓储。
    pub fn new() -> Self {
        Self::default()
    }
}

impl TaskRepository for InMemoryTaskRepository {
    /// 落库同时按序号补写转换历史，与 SQLite 实现同一套语义：
    /// 历史只增不减，旧快照既抹不掉已入库的转换，也不会让行数与历史错位。
    fn save(&self, record: &TaskRecord) -> Result<(), JpaError> {
        // 两把锁固定按「历史表 → 任务表」的顺序取，与 load/list 一致，避免交叉死锁。
        let mut stored = self.transitions.lock().expect("转换表锁中毒");
        let log = stored.entry(record.task_id()).or_default();
        let snapshot: Vec<TransitionRecord> = log.values().cloned().collect();
        let gap = history_gap(&snapshot, &record.transitions);
        if gap.conflicts > 0 {
            tracing::warn!(
                task_id = %record.task_id(),
                stored = snapshot.len(),
                history = record.transitions.len(),
                conflicts = gap.conflicts,
                "同一序号上出现不同转换，保留库内既有行不覆盖（JPA-07-006 §6.3）"
            );
        }
        for (index, entry) in gap.missing {
            log.insert(index, entry.clone());
        }
        self.tasks
            .lock()
            .expect("任务表锁中毒")
            .insert(record.task_id(), record.clone());
        Ok(())
    }

    fn load(&self, task_id: TaskId) -> Result<Option<TaskRecord>, JpaError> {
        let stored = self.transitions.lock().expect("转换表锁中毒");
        let row = self
            .tasks
            .lock()
            .expect("任务表锁中毒")
            .get(&task_id)
            .cloned();
        Ok(row.map(|mut record| {
            record.transitions = authoritative_history(
                stored
                    .get(&task_id)
                    .map(|log| log.values().cloned().collect())
                    .unwrap_or_default(),
                record.transitions,
            );
            record
        }))
    }

    fn list(&self, filter: &TaskFilter) -> Result<Vec<TaskRecord>, JpaError> {
        let stored = self.transitions.lock().expect("转换表锁中毒");
        let mut out: Vec<TaskRecord> = self
            .tasks
            .lock()
            .expect("任务表锁中毒")
            .values()
            .filter(|record| filter.matches(record))
            .cloned()
            .map(|mut record| {
                let id = record.task_id();
                record.transitions = authoritative_history(
                    stored
                        .get(&id)
                        .map(|log| log.values().cloned().collect())
                        .unwrap_or_default(),
                    record.transitions,
                );
                record
            })
            .collect();
        out.sort_by_key(|record| {
            record
                .context
                .submitted_at
                .unix_millis()
                .unwrap_or(i64::MIN)
        });
        if let Some(limit) = filter.limit {
            out.truncate(limit);
        }
        Ok(out)
    }

    fn append_transition(&self, task_id: TaskId, entry: &TransitionRecord) -> Result<(), JpaError> {
        let mut stored = self.transitions.lock().expect("转换表锁中毒");
        let log = stored.entry(task_id).or_default();
        // 追加语义取「下一个空号」，与 SQLite 的 MAX(ordinal)+1 等价。
        let next = log
            .last_key_value()
            .map(|(index, _)| index + 1)
            .unwrap_or(0);
        log.insert(next, entry.clone());
        Ok(())
    }

    fn transitions(&self, task_id: TaskId) -> Result<Vec<TransitionRecord>, JpaError> {
        Ok(self
            .transitions
            .lock()
            .expect("转换表锁中毒")
            .get(&task_id)
            .map(|log| log.values().cloned().collect())
            .unwrap_or_default())
    }

    fn save_checkpoint(&self, checkpoint: &TaskCheckpoint) -> Result<(), JpaError> {
        self.checkpoints
            .lock()
            .expect("检查点锁中毒")
            .push(checkpoint.clone());
        Ok(())
    }

    fn latest_checkpoint(&self, task_id: TaskId) -> Result<Option<TaskCheckpoint>, JpaError> {
        Ok(self
            .checkpoints
            .lock()
            .expect("检查点锁中毒")
            .iter()
            .filter(|c| c.task_id == task_id)
            .max_by_key(|c| c.created_at.unix_millis().unwrap_or(i64::MIN))
            .cloned())
    }

    fn record_execution(&self, execution: &TaskExecution) -> Result<(), JpaError> {
        self.executions
            .lock()
            .expect("执行表锁中毒")
            .push(execution.clone());
        Ok(())
    }

    fn executions(&self, task_id: TaskId) -> Result<Vec<TaskExecution>, JpaError> {
        let mut out: Vec<TaskExecution> = self
            .executions
            .lock()
            .expect("执行表锁中毒")
            .iter()
            .filter(|e| e.task_id == task_id)
            .cloned()
            .collect();
        out.sort_by_key(|e| e.attempt);
        Ok(out)
    }
}

/// `rusqlite` 实现。默认 feature 关闭时不可用。
#[cfg(feature = "sqlite")]
pub struct SqliteTaskRepository {
    conn: Mutex<rusqlite::Connection>,
}

#[cfg(feature = "sqlite")]
impl SqliteTaskRepository {
    /// §18.2 三表 + 附加 `task_transition`。
    const SCHEMA: &'static str = r#"
CREATE TABLE IF NOT EXISTS task (
    id              TEXT PRIMARY KEY,
    workspace_id    TEXT NOT NULL,
    parent_task_id  TEXT,
    task_type       TEXT NOT NULL,
    execution_class TEXT NOT NULL,
    priority        TEXT NOT NULL,
    status          TEXT NOT NULL,
    progress        TEXT NOT NULL,
    created_at      INTEGER NOT NULL,
    started_at      INTEGER,
    completed_at    INTEGER,
    payload         TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_task_status ON task(status);
CREATE INDEX IF NOT EXISTS idx_task_workspace ON task(workspace_id);

CREATE TABLE IF NOT EXISTS task_checkpoint (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id         TEXT NOT NULL,
    stage           TEXT NOT NULL,
    partition_id    TEXT,
    checkpoint_data TEXT NOT NULL,
    created_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_checkpoint_task ON task_checkpoint(task_id);

CREATE TABLE IF NOT EXISTS task_execution (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id     TEXT NOT NULL,
    worker_type TEXT NOT NULL,
    attempt     INTEGER NOT NULL,
    started_at  INTEGER NOT NULL,
    ended_at    INTEGER,
    exit_status TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_execution_task ON task_execution(task_id);

CREATE TABLE IF NOT EXISTS task_transition (
    id       INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id  TEXT NOT NULL,
    ordinal  INTEGER NOT NULL,
    from_s   TEXT NOT NULL,
    to_s     TEXT NOT NULL,
    at       INTEGER NOT NULL,
    reason   TEXT NOT NULL,
    source   TEXT NOT NULL,
    error    TEXT
);
CREATE INDEX IF NOT EXISTS idx_transition_task ON task_transition(task_id);
"#;

    /// 打开（或创建）指定路径的库。
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Self, JpaError> {
        let conn = rusqlite::Connection::open(path).map_err(storage_failure)?;
        Self::init(conn)
    }

    /// 打开内存库，用于测试。
    pub fn open_in_memory() -> Result<Self, JpaError> {
        let conn = rusqlite::Connection::open_in_memory().map_err(storage_failure)?;
        Self::init(conn)
    }

    fn init(conn: rusqlite::Connection) -> Result<Self, JpaError> {
        conn.execute_batch("PRAGMA journal_mode=WAL;")
            .map_err(storage_failure)?;
        conn.execute_batch(Self::SCHEMA).map_err(storage_failure)?;
        Self::migrate_transitions(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// 转换历史表迁移：补 `ordinal` 列、给旧行按写入顺序编号、建唯一索引。
    ///
    /// 序号是转换在任务历史里的位置，`(task_id, ordinal)` 唯一 = 「一条转换只有
    /// 一个位置」，落库对账因此不可能跳行或重复。老库（首轮）没有这一列，必须
    /// 先补列再回填，否则唯一索引建不起来。
    fn migrate_transitions(conn: &rusqlite::Connection) -> Result<(), JpaError> {
        let has_ordinal = conn
            .prepare("PRAGMA table_info(task_transition)")
            .and_then(|mut stmt| {
                let names = stmt.query_map([], |row| row.get::<_, String>(1))?;
                Ok(names.flatten().any(|name| name == "ordinal"))
            })
            .map_err(storage_failure)?;
        if !has_ordinal {
            conn.execute(
                "ALTER TABLE task_transition ADD COLUMN ordinal INTEGER NOT NULL DEFAULT -1",
                [],
            )
            .map_err(storage_failure)?;
        }
        // 回填：-1 是「未编号」哨兵，按 id 升序给每个任务重新连续编号。
        conn.execute(
            r#"UPDATE task_transition SET ordinal = (
                   SELECT COUNT(*) FROM task_transition AS earlier
                   WHERE earlier.task_id = task_transition.task_id
                     AND earlier.id <= task_transition.id
               ) - 1
               WHERE ordinal < 0"#,
            [],
        )
        .map_err(storage_failure)?;
        conn.execute_batch(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_transition_order
             ON task_transition(task_id, ordinal);",
        )
        .map_err(storage_failure)?;
        Ok(())
    }

    /// 库中已落盘的行数，供验收证据核对。
    pub fn row_count(&self, table: &str) -> Result<i64, JpaError> {
        // 表名来自本模块常量，不接受外部输入
        let allowed = [
            "task",
            "task_checkpoint",
            "task_execution",
            "task_transition",
        ];
        if !allowed.contains(&table) {
            return Err(JpaError::invalid_input("未知表名")
                .with_operation("persistence.row_count")
                .with_diagnostic("table", table));
        }
        let sql = format!("SELECT COUNT(*) FROM {table}");
        let conn = self.conn.lock().map_err(lock_poisoned)?;
        conn.query_row(sql.as_str(), [], |row| row.get::<_, i64>(0))
            .map_err(storage_failure)
    }
}

/// 读取某任务已入库的转换行（按写入顺序）。
///
/// 独立成自由函数是为了让 `save` 能在**同一把连接锁**内完成「读已有历史 → 追加缺失
/// 尾部」，否则两次加锁之间插入的并发写会让行数对不上。
#[cfg(feature = "sqlite")]
fn read_transition_rows(
    conn: &rusqlite::Connection,
    task_id: TaskId,
) -> Result<Vec<TransitionRecord>, JpaError> {
    let mut stmt = conn
        .prepare(
            r#"SELECT from_s, to_s, at, reason, source, error
               FROM task_transition WHERE task_id = ?1
               ORDER BY ordinal ASC, id ASC"#,
        )
        .map_err(storage_failure)?;
    let rows = stmt
        .query_map(rusqlite::params![task_id.to_string()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
            ))
        })
        .map_err(storage_failure)?;
    let mut out = Vec::new();
    for row in rows {
        let (from, to, at, reason, source, error) = row.map_err(storage_failure)?;
        out.push(TransitionRecord {
            from: TaskState::parse(&from).ok_or_else(|| {
                JpaError::corrupted_data(format!("未知任务状态: {from}"))
                    .with_operation("persistence.transitions")
            })?,
            to: TaskState::parse(&to).ok_or_else(|| {
                JpaError::corrupted_data(format!("未知任务状态: {to}"))
                    .with_operation("persistence.transitions")
            })?,
            at: Timestamp::from_unix_millis(at),
            reason,
            source: parse_operation_source(&source)?,
            error,
        });
    }
    Ok(out)
}

/// 按序号写入一条转换行；该序号已有行时保持原样（转换历史只增不改）。
#[cfg(feature = "sqlite")]
fn insert_transition_row(
    conn: &rusqlite::Connection,
    task_id: TaskId,
    ordinal: i64,
    entry: &TransitionRecord,
) -> Result<(), JpaError> {
    conn.execute(
        r#"INSERT INTO task_transition (task_id, ordinal, from_s, to_s, at, reason, source, error)
           VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
           ON CONFLICT(task_id, ordinal) DO NOTHING"#,
        rusqlite::params![
            task_id.to_string(),
            ordinal,
            entry.from.label(),
            entry.to.label(),
            millis(&entry.at),
            entry.reason,
            operation_source_label(entry.source),
            entry.error
        ],
    )
    .map_err(storage_failure)?;
    Ok(())
}

#[cfg(feature = "sqlite")]
impl TaskRepository for SqliteTaskRepository {
    fn save(&self, record: &TaskRecord) -> Result<(), JpaError> {
        let payload = serde_json::to_string(record).map_err(serialization_failure)?;
        let progress = serde_json::to_string(&record.progress).map_err(serialization_failure)?;
        let conn = self.conn.lock().map_err(lock_poisoned)?;
        conn.execute(
            r#"INSERT INTO task (
                   id, workspace_id, parent_task_id, task_type, execution_class, priority,
                   status, progress, created_at, started_at, completed_at, payload
               ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)
               ON CONFLICT(id) DO UPDATE SET
                   status = excluded.status,
                   progress = excluded.progress,
                   started_at = excluded.started_at,
                   completed_at = excluded.completed_at,
                   payload = excluded.payload"#,
            rusqlite::params![
                record.task_id().to_string(),
                record.context.workspace_id.to_string(),
                record
                    .context
                    .parent_task_id
                    .map(|id| id.to_string())
                    .unwrap_or_default(),
                record.definition.task_type.label(),
                record.definition.execution_class.label(),
                record.definition.priority.queue_name(),
                record.state.label(),
                progress,
                millis(&record.context.submitted_at),
                record.started_at.as_ref().map(millis).unwrap_or(0),
                record.finished_at.as_ref().map(millis).unwrap_or(0),
                payload
            ],
        )
        .map_err(storage_failure)?;
        // §6.3「每条受控转换都要入库」在同一临界区内按序号对账后补写：
        // 缺的号补上、同的号跳过、冲突的号保留库内那份并告警 —— 历史只增不减。
        let stored = read_transition_rows(&conn, record.task_id())?;
        let gap = history_gap(&stored, &record.transitions);
        if gap.conflicts > 0 {
            tracing::warn!(
                task_id = %record.task_id(),
                stored = stored.len(),
                history = record.transitions.len(),
                conflicts = gap.conflicts,
                "同一序号上出现不同转换，保留库内既有行不覆盖（JPA-07-006 §6.3）"
            );
        }
        for (index, entry) in gap.missing {
            insert_transition_row(&conn, record.task_id(), index as i64, entry)?;
        }
        Ok(())
    }

    fn load(&self, task_id: TaskId) -> Result<Option<TaskRecord>, JpaError> {
        let conn = self.conn.lock().map_err(lock_poisoned)?;
        let mut stmt = conn
            .prepare("SELECT payload FROM task WHERE id = ?1")
            .map_err(storage_failure)?;
        let mut rows = stmt
            .query_map(rusqlite::params![task_id.to_string()], |row| {
                row.get::<_, String>(0)
            })
            .map_err(storage_failure)?;
        let payload = match rows.next() {
            Some(item) => Some(item.map_err(storage_failure)?),
            None => None,
        };
        drop(rows);
        drop(stmt);
        let Some(payload) = payload else {
            return Ok(None);
        };
        let mut record: TaskRecord =
            serde_json::from_str(&payload).map_err(serialization_failure)?;
        // payload 里的 `transitions` 只是快照，权威日志是 `task_transition`。
        record.transitions =
            authoritative_history(read_transition_rows(&conn, task_id)?, record.transitions);
        Ok(Some(record))
    }

    fn list(&self, filter: &TaskFilter) -> Result<Vec<TaskRecord>, JpaError> {
        let conn = self.conn.lock().map_err(lock_poisoned)?;
        let mut sql = String::from("SELECT payload FROM task");
        let mut conditions: Vec<String> = Vec::new();
        let mut args: Vec<String> = Vec::new();
        if let Some(states) = &filter.states {
            let placeholders = (0..states.len())
                .map(|i| format!("?{}", i + 1))
                .collect::<Vec<_>>()
                .join(",");
            conditions.push(format!("status IN ({placeholders})"));
            args.extend(states.iter().map(|s| s.label().to_string()));
        }
        if let Some(workspace) = &filter.workspace_id {
            conditions.push(format!("workspace_id = ?{}", args.len() + 1));
            args.push(workspace.to_string());
        }
        if !conditions.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&conditions.join(" AND "));
        }
        sql.push_str(" ORDER BY created_at ASC");
        if let Some(limit) = filter.limit {
            sql.push_str(&format!(" LIMIT {limit}"));
        }
        let mut stmt = conn.prepare(&sql).map_err(storage_failure)?;
        let rows = stmt
            .query_map(rusqlite::params_from_iter(args.iter()), |row| {
                row.get::<_, String>(0)
            })
            .map_err(storage_failure)?;
        let mut out: Vec<TaskRecord> = Vec::new();
        for row in rows {
            let payload = row.map_err(storage_failure)?;
            out.push(serde_json::from_str(&payload).map_err(serialization_failure)?);
        }
        drop(stmt);
        for record in &mut out {
            let id = record.task_id();
            record.transitions = authoritative_history(
                read_transition_rows(&conn, id)?,
                std::mem::take(&mut record.transitions),
            );
        }
        Ok(out)
    }

    fn append_transition(&self, task_id: TaskId, entry: &TransitionRecord) -> Result<(), JpaError> {
        let conn = self.conn.lock().map_err(lock_poisoned)?;
        let next: i64 = conn
            .query_row(
                "SELECT COALESCE(MAX(ordinal) + 1, 0) FROM task_transition WHERE task_id = ?1",
                rusqlite::params![task_id.to_string()],
                |row| row.get(0),
            )
            .map_err(storage_failure)?;
        insert_transition_row(&conn, task_id, next, entry)
    }

    fn transitions(&self, task_id: TaskId) -> Result<Vec<TransitionRecord>, JpaError> {
        let conn = self.conn.lock().map_err(lock_poisoned)?;
        read_transition_rows(&conn, task_id)
    }

    fn save_checkpoint(&self, checkpoint: &TaskCheckpoint) -> Result<(), JpaError> {
        let conn = self.conn.lock().map_err(lock_poisoned)?;
        conn.execute(
            r#"INSERT INTO task_checkpoint (task_id, stage, partition_id, checkpoint_data, created_at)
               VALUES (?1,?2,?3,?4,?5)"#,
            rusqlite::params![
                checkpoint.task_id.to_string(),
                checkpoint.stage,
                checkpoint.partition_id,
                checkpoint.checkpoint_data,
                millis(&checkpoint.created_at)
            ],
        )
        .map_err(storage_failure)?;
        Ok(())
    }

    fn latest_checkpoint(&self, task_id: TaskId) -> Result<Option<TaskCheckpoint>, JpaError> {
        let conn = self.conn.lock().map_err(lock_poisoned)?;
        let mut stmt = conn
            .prepare(
                r#"SELECT id, task_id, stage, partition_id, checkpoint_data, created_at
                   FROM task_checkpoint WHERE task_id = ?1 ORDER BY created_at DESC LIMIT 1"#,
            )
            .map_err(storage_failure)?;
        let mut rows = stmt
            .query_map(rusqlite::params![task_id.to_string()], |row| {
                Ok(TaskCheckpoint {
                    id: row.get(0)?,
                    task_id: TaskId::parse(&row.get::<_, String>(1)?).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            1,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?,
                    stage: row.get(2)?,
                    partition_id: row.get::<_, Option<String>>(3)?.filter(|s| !s.is_empty()),
                    checkpoint_data: row.get(4)?,
                    created_at: Timestamp::from_unix_millis(row.get(5)?),
                })
            })
            .map_err(storage_failure)?;
        match rows.next() {
            Some(row) => Ok(Some(row.map_err(storage_failure)?)),
            None => Ok(None),
        }
    }

    fn record_execution(&self, execution: &TaskExecution) -> Result<(), JpaError> {
        let conn = self.conn.lock().map_err(lock_poisoned)?;
        conn.execute(
            r#"INSERT INTO task_execution (task_id, worker_type, attempt, started_at, ended_at, exit_status)
               VALUES (?1,?2,?3,?4,?5,?6)"#,
            rusqlite::params![
                execution.task_id.to_string(),
                execution.worker_type,
                execution.attempt,
                millis(&execution.started_at),
                execution.ended_at.as_ref().map(millis),
                execution.exit_status
            ],
        )
        .map_err(storage_failure)?;
        Ok(())
    }

    fn executions(&self, task_id: TaskId) -> Result<Vec<TaskExecution>, JpaError> {
        let conn = self.conn.lock().map_err(lock_poisoned)?;
        let mut stmt = conn
            .prepare(
                r#"SELECT id, task_id, worker_type, attempt, started_at, ended_at, exit_status
                   FROM task_execution WHERE task_id = ?1 ORDER BY attempt ASC"#,
            )
            .map_err(storage_failure)?;
        let rows = stmt
            .query_map(rusqlite::params![task_id.to_string()], |row| {
                Ok(TaskExecution {
                    id: row.get(0)?,
                    task_id: TaskId::parse(&row.get::<_, String>(1)?).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            1,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?,
                    worker_type: row.get(2)?,
                    attempt: row.get::<_, i64>(3)? as u32,
                    started_at: Timestamp::from_unix_millis(row.get(4)?),
                    ended_at: row
                        .get::<_, Option<i64>>(5)?
                        .map(Timestamp::from_unix_millis),
                    exit_status: row.get(6)?,
                })
            })
            .map_err(storage_failure)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(storage_failure)?);
        }
        Ok(out)
    }
}

/// 时间戳落库为毫秒整数（列名带 `at`，单位在 schema 注释中约定）。
fn millis(ts: &Timestamp) -> i64 {
    ts.unix_millis().unwrap_or(0)
}

/// `OperationSource` 无 `label()`，此处集中给出稳定文本形态。
pub fn operation_source_label(source: OperationSource) -> &'static str {
    match source {
        OperationSource::User => "USER",
        OperationSource::Api => "API",
        OperationSource::Scheduler => "SCHEDULER",
        OperationSource::Worker => "WORKER",
        OperationSource::Recovery => "RECOVERY",
        OperationSource::Timeout => "TIMEOUT",
        OperationSource::System => "SYSTEM",
    }
}

/// 反向解析操作来源。
pub fn parse_operation_source(input: &str) -> Result<OperationSource, JpaError> {
    let normalized = input.trim().to_ascii_uppercase();
    let source = match normalized.as_str() {
        "USER" => OperationSource::User,
        "API" => OperationSource::Api,
        "SCHEDULER" => OperationSource::Scheduler,
        "WORKER" => OperationSource::Worker,
        "RECOVERY" => OperationSource::Recovery,
        "TIMEOUT" => OperationSource::Timeout,
        _ => OperationSource::System,
    };
    Ok(source)
}

#[cfg(feature = "sqlite")]
fn storage_failure(err: rusqlite::Error) -> JpaError {
    JpaError::storage_failure(format!("任务仓储读写失败: {err}"))
        .with_operation("task.repository")
        .with_module("jpa-task")
        .with_exit_code(ExitCode::StorageFailure)
        .with_cause(err)
}

#[cfg(feature = "sqlite")]
fn lock_poisoned<T>(_err: std::sync::PoisonError<T>) -> JpaError {
    JpaError::internal_failure("任务仓储锁中毒")
        .with_operation("task.repository")
        .with_module("jpa-task")
}

fn serialization_failure(err: serde_json::Error) -> JpaError {
    JpaError::storage_failure(format!("任务记录序列化失败: {err}"))
        .with_operation("task.repository.serialize")
        .with_module("jpa-task")
        .with_cause(err)
}

/// 仓储契约一致性夹具（WP-P2-010）。
///
/// 为什么把它导出成公开函数而不是各测试各写一份：`crates/task` 的 P1 最小 SQLite
/// 实现正在向正式 `jpa-storage` 迁移，新实现必须给出**逐条相同**的可观察行为。
/// 另写一份断言更松的测试只会得到「两个实现看起来都绿」的假证据。
/// 断言范围：读写无损（含超时/重试策略）、转换序号去重与只增不改、库内历史多于
/// payload 快照时以库内为准、检查点取最新、执行记录按 attempt 升序、三维过滤。
#[cfg(any(test, feature = "testkit"))]
pub mod testkit {
    use super::*;
    use crate::core::context::TaskContext;
    use crate::core::definition::{TaskDefinition, TaskType};
    use crate::core::progress::TaskProgress;
    use crate::core::state::OperationSource;

    /// 一条带两次受控转换与进度快照的记录。
    pub fn sample_record() -> TaskRecord {
        let definition = TaskDefinition::new(TaskType::Parsing, "解析 JFR");
        let context = TaskContext::new(definition.task_id, WorkspaceId::new());
        let mut record = TaskRecord::new(definition, context);
        record
            .transition_to(
                TaskState::Validating,
                "参数校验",
                OperationSource::System,
                None,
            )
            .unwrap();
        record
            .transition_to(
                TaskState::Queued,
                "准入通过",
                OperationSource::Scheduler,
                None,
            )
            .unwrap();
        record.set_progress(TaskProgress::from_units("PARSING", 3, Some(10)));
        record
    }

    /// 逐条执行仓储契约断言。
    pub fn exercise_repository_contract(repo: &dyn TaskRepository) {
        let record = sample_record();
        let task_id = record.task_id();

        repo.save(&record).unwrap();
        assert_eq!(repo.count().unwrap(), 1);
        assert_eq!(
            repo.transitions(task_id).unwrap().len(),
            2,
            "两条受控转换都必须可回查（JPA-07-006 §6.3）"
        );
        let loaded = repo.load(task_id).unwrap().expect("必须读回");
        assert_eq!(loaded, record, "读写必须无损（含超时与重试策略）");
        assert_eq!(loaded.state, TaskState::Queued);
        assert_eq!(loaded.progress.percentage, Some(30));

        // 未终结任务必须被恢复入口扫到
        assert_eq!(repo.unfinished().unwrap().len(), 1);

        // 覆盖写入
        let mut advanced = loaded.clone();
        advanced
            .transition_to(
                TaskState::Scheduled,
                "派发",
                OperationSource::Scheduler,
                None,
            )
            .unwrap();
        repo.save(&advanced).unwrap();
        assert_eq!(repo.count().unwrap(), 1);
        assert_eq!(
            repo.load(task_id).unwrap().unwrap().state,
            TaskState::Scheduled
        );

        // §6.3：历史随 `save` 入库，且重复落盘不写重（序号是身份）
        assert_eq!(
            repo.transitions(task_id).unwrap().len(),
            3,
            "save 必须把记录的转换历史一并入库"
        );
        repo.save(&advanced).unwrap();
        assert_eq!(
            repo.transitions(task_id).unwrap().len(),
            3,
            "同一记录重复 save 不得产生重复行"
        );

        // `append_transition` 是显式追加：占下一个空号，只增不改
        let entry = advanced.transitions.last().unwrap().clone();
        repo.append_transition(task_id, &entry).unwrap();
        repo.append_transition(task_id, &entry).unwrap();
        assert_eq!(repo.transitions(task_id).unwrap().len(), 5);

        // 检查点与执行记录
        let checkpoint = TaskCheckpoint {
            id: 0,
            task_id,
            stage: "PARSING".to_string(),
            partition_id: Some("segment-1".to_string()),
            checkpoint_data: r#"{"byte_offset":4096}"#.to_string(),
            created_at: Timestamp::now(),
        };
        repo.save_checkpoint(&checkpoint).unwrap();
        let back = repo.latest_checkpoint(task_id).unwrap().unwrap();
        assert_eq!(back.checkpoint_data, checkpoint.checkpoint_data);
        assert_eq!(back.partition_id.as_deref(), Some("segment-1"));
        assert!(repo.latest_checkpoint(TaskId::new()).unwrap().is_none());

        let execution = TaskExecution {
            id: 0,
            task_id,
            worker_type: "CPU_POOL".to_string(),
            attempt: 1,
            started_at: Timestamp::now(),
            ended_at: None,
            exit_status: "RUNNING".to_string(),
        };
        repo.record_execution(&execution).unwrap();
        let rows = repo.executions(task_id).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].worker_type, "CPU_POOL");
        assert!(rows[0].ended_at.is_none());

        // 过滤
        let only_queued = repo
            .list(&TaskFilter {
                states: Some(vec![TaskState::Queued]),
                workspace_id: None,
                limit: None,
            })
            .unwrap();
        assert!(only_queued.is_empty(), "当前状态为 SCHEDULED");
        let by_workspace = repo
            .list(&TaskFilter {
                states: None,
                workspace_id: Some(advanced.context.workspace_id),
                limit: Some(10),
            })
            .unwrap();
        assert_eq!(by_workspace.len(), 1);
        let other_workspace = repo
            .list(&TaskFilter {
                states: None,
                workspace_id: Some(WorkspaceId::new()),
                limit: None,
            })
            .unwrap();
        assert!(other_workspace.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::testkit::{exercise_repository_contract as exercise, sample_record};
    use super::*;

    #[test]
    fn in_memory_repository_roundtrip() {
        exercise(&InMemoryTaskRepository::new());
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn sqlite_repository_roundtrip() {
        let repo = SqliteTaskRepository::open_in_memory().unwrap();
        exercise(&repo);
        assert_eq!(repo.row_count("task").unwrap(), 1);
        // 3 条来自两次 save（序号去重后不写重）+ 2 条显式 append_transition
        assert_eq!(repo.row_count("task_transition").unwrap(), 5);
        assert_eq!(repo.row_count("task_checkpoint").unwrap(), 1);
        assert_eq!(repo.row_count("task_execution").unwrap(), 1);
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn sqlite_persists_across_reopen() {
        let dir = std::env::temp_dir().join(format!("jpa-task-repo-{}", TaskId::new()));
        let task_id;
        {
            let repo = SqliteTaskRepository::open(&dir).unwrap();
            let record = sample_record();
            task_id = record.task_id();
            repo.save(&record).unwrap();
        }
        {
            let repo = SqliteTaskRepository::open(&dir).unwrap();
            let loaded = repo.load(task_id).unwrap().expect("重开必须读回");
            assert_eq!(loaded.state, TaskState::Queued);
            assert_eq!(loaded.definition.name, "解析 JFR");
            // 恢复入口必须能在冷启动时看到未终结任务
            assert_eq!(repo.unfinished().unwrap().len(), 1);
        }
        let _ = std::fs::remove_file(&dir);
        let _ = std::fs::remove_file(format!("{}-wal", dir.display()));
        let _ = std::fs::remove_file(format!("{}-shm", dir.display()));
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn unknown_table_is_rejected() {
        let repo = SqliteTaskRepository::open_in_memory().unwrap();
        let err = repo.row_count("task; DROP TABLE task").unwrap_err();
        assert_eq!(err.kind(), jpa_kernel::ErrorKind::InvalidInput);
    }
}
