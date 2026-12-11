//! 任务仓储的正式 storage 实现（JPA-07-006 §18.1/§18.2/§18.3、WP-P2-010）。
//!
//! ## 为什么这一层必须存在
//!
//! `crates/task` 首轮自带一个 `SqliteTaskRepository`：它自己 `Connection::open`、
//! 自己 `execute_batch(SCHEMA)`、自己 `ALTER TABLE` 补列。这在 P1 是最小可用，到 P2
//! 就成了三个回避不掉的问题：
//!
//! 1. **两个 SQLite 文件、两套迁移**。任务库不在工作区布局里，`backup` 备不到它，
//!    `crash_scan` 看不见它的中间态，`preflight` 的「有活动任务拒绝迁移」也数不到它；
//! 2. **绕过存储契约**。§20.3 要求业务层只依赖 Storage Core，直接持有连接意味着
//!    WAL/同步策略/写事务串行化在 storage 之外另立了一套；
//! 3. **表结构无人守护**。列名写错时 SQLite 照收，恢复入口会静默少扫一批任务。
//!
//! 本模块把同一份契约落到 [`Storage`] 上：四张表在 schema v1 目录里（`task` /
//! `task_checkpoint` / `task_execution` / `task_transition`），写走
//! [`jpa_storage::MetadataStore::with_transaction`]，读走 [`jpa_storage::MetadataStore::query`]。P1
//! 的实现保留为遗留任务库的兼容读取路径，生产装配改走这里。
//!
//! ## 主键与序号约定
//!
//! 存储层的通用主键是 `TEXT`，而 P1 的 `task_checkpoint` / `task_execution` 用
//! `INTEGER PRIMARY KEY AUTOINCREMENT`。这里统一改成**复合语义主键**：
//!
//! - `task` → `task_id`
//! - `task_transition` → `{task_id}:{ordinal}`，ordinal 从 0 起
//! - `task_checkpoint` / `task_execution` → `{task_id}:{seq}`，seq 从 1 起
//!
//! 序号在事务内「从探测起点往后找第一个空号」占用。探测与写入必须同事务，否则两个
//! 并发写拿到同一个号，`INSERT OR REPLACE` 会静默盖掉前一条 —— 丢一条转换历史不会
//! 有任何报错。起点用「该任务已有行数」，因此常态下只探测一次。
//!
//! ## 权威来源
//!
//! 与 P1 一致：`task.payload` 是恢复的权威来源（§18.2 的列不足以无损承载 §5.1 的完整
//! 定义），`task_transition` 是转换日志的权威来源（§6.3）。合并规则与「同一条边」的
//! 判定一律复用 `jpa-task` 导出的 [`authoritative_history`] / [`same_transition`]，
//! 不在本层重述——重述就会与内存实现、遗留实现漂移。
//!
//! 遗留库的兼容读取见 `import_legacy_tasks`（`sqlite` feature）：合库之后老路径不再被读，必须在装配时
//! 显式搬一次，否则启动恢复会扫到零个任务。

use std::collections::BTreeMap;

use jpa_kernel::{JpaError, PageRequest, TaskId, Timestamp, MAX_PAGE_SIZE};
use jpa_storage::{
    ColumnFilter, EntityQuery, EntityRow, FieldValue, FilterOp, OpenOptions, SortSpec, Storage,
    StorageError, WorkspaceLayout, WriteTx, SUPPORTED_SCHEMA_VERSION,
};
use jpa_task::persistence::{
    authoritative_history, operation_source_label, parse_operation_source, same_transition,
};
use jpa_task::{
    TaskCheckpoint, TaskExecution, TaskFilter, TaskRecord, TaskRepository, TaskState,
    TransitionRecord,
};

/// 单页回捞上限：`task` 表按工作区规模增长，一次 5000 行足够覆盖列表页后的截断。
const SCAN_PAGE_SIZE: u32 = MAX_PAGE_SIZE;

/// 基于正式 `jpa-storage` 的任务仓储。
///
/// 可以廉价 `clone`（内部 `Storage` 全是 `Arc`），克隆体共享同一个工作区数据库。
#[derive(Debug, Clone)]
pub struct StorageTaskRepository {
    storage: Storage,
}

impl StorageTaskRepository {
    /// 复用已打开的工作区存储。
    #[must_use]
    pub fn new(storage: Storage) -> Self {
        Self { storage }
    }

    /// 打开（或创建）工作区并返回仓储：建表与迁移由 [`Storage::open`] 负责。
    pub fn open(layout: &WorkspaceLayout, options: &OpenOptions) -> Result<Self, JpaError> {
        Storage::open(layout, options)
            .map(Self::new)
            .map_err(|error| storage_error("storage.open", &error))
    }

    /// 内存库（单测与无盘模式）。
    pub fn in_memory(options: &OpenOptions) -> Result<Self, JpaError> {
        Storage::in_memory(options)
            .map(Self::new)
            .map_err(|error| storage_error("storage.in_memory", &error))
    }

    /// 取回底层句柄：备份、生命周期、数据集登记与任务状态共用同一个工作区。
    #[must_use]
    pub fn storage(&self) -> &Storage {
        &self.storage
    }

    /// 按 `ordinal` 升序回查转换历史（一条查询，不依赖序号稠密）。
    fn read_transitions(&self, task_id: TaskId) -> Result<Vec<TransitionRecord>, JpaError> {
        let rows = self.select(
            "task_transition",
            EntityQuery::new("task_transition")
                .with_filter(ColumnFilter::text("task_id", task_id.to_string()))
                .with_sort(SortSpec::asc("ordinal")),
        )?;
        rows.iter().map(read_transition).collect()
    }

    /// 某任务在追加型表里的现有行数，作为下一个序号的探测起点。
    fn row_count_for(&self, table: &str, task_id: TaskId) -> Result<i64, JpaError> {
        let page = self
            .storage
            .metadata()
            .query(
                &EntityQuery::new(table)
                    .with_filter(ColumnFilter::text("task_id", task_id.to_string()))
                    .with_projection(&["id"])
                    .with_page(PageRequest {
                        page: 1,
                        page_size: 1,
                    }),
            )
            .map_err(|error| storage_error(table, &error))?;
        Ok(i64::try_from(page.total.unwrap_or(0)).unwrap_or(i64::MAX))
    }

    /// 执行一次多行回捞，按 `SCAN_PAGE_SIZE` 翻页取全。
    fn select(&self, operation: &str, mut query: EntityQuery) -> Result<Vec<EntityRow>, JpaError> {
        let metadata = self.storage.metadata();
        let mut out: Vec<EntityRow> = Vec::new();
        let mut page = 1_u32;
        loop {
            query = query.with_page(PageRequest {
                page,
                page_size: SCAN_PAGE_SIZE,
            });
            let outcome = metadata
                .query(&query)
                .map_err(|error| storage_error(operation, &error))?;
            let more = outcome.has_more;
            out.extend(outcome.items);
            if !more {
                return Ok(out);
            }
            page += 1;
        }
    }

    /// 在单个事务里占用「该表的下一个空序号」并写入。
    ///
    /// 只给一个 `build(seq)` 投影函数：行内容由序号决定，占号与写行之间不给任何
    /// 可失败的步骤，事务里因此只剩 `get`/`put` 两个动作。
    fn append_sequenced(
        &self,
        table: &str,
        task_id: TaskId,
        hint: i64,
        build: &dyn Fn(i64) -> BTreeMap<String, FieldValue>,
    ) -> Result<(), JpaError> {
        self.storage
            .metadata()
            .with_transaction(&mut |tx: &mut dyn WriteTx| {
                let mut seq = hint;
                loop {
                    let id = format!("{task_id}:{seq}");
                    if tx.get(table, &id)?.is_none() {
                        let fields = build(seq);
                        return tx.put(table, &fields);
                    }
                    seq += 1;
                }
            })
            .map_err(|error| storage_error(table, &error))
    }

    /// 按过滤条件取任务 `payload`（`created_at` 升序，跨页取全后再按 `limit` 截断）。
    fn select_payloads(&self, filter: &TaskFilter) -> Result<Vec<String>, JpaError> {
        let mut query = EntityQuery::new("task")
            .with_sort(SortSpec::asc("created_at"))
            .with_projection(&["payload"]);
        if let Some(workspace) = &filter.workspace_id {
            query = query.with_filter(ColumnFilter::text("workspace_id", workspace.to_string()));
        }
        if let Some(states) = &filter.states {
            // 空集合下推成恒假谓词（存储层把空 `IN` 渲染成 `0`），
            // 而不是退化成「不过滤」——那会让 `list(states: Some(vec![]))` 返回全部任务。
            query = query.with_filter(ColumnFilter {
                column: "status".to_string(),
                op: FilterOp::In(
                    states
                        .iter()
                        .map(|state| FieldValue::Text(state.label().to_string()))
                        .collect(),
                ),
            });
        }
        let metadata = self.storage.metadata();
        let mut payloads: Vec<String> = Vec::new();
        let mut page = 1_u32;
        loop {
            query = query.with_page(PageRequest {
                page,
                page_size: SCAN_PAGE_SIZE,
            });
            let outcome = metadata
                .query(&query)
                .map_err(|error| storage_error("task.list", &error))?;
            let more = outcome.has_more;
            payloads.extend(
                outcome
                    .items
                    .iter()
                    .filter_map(|row| row.text("payload").map(str::to_string)),
            );
            if let Some(limit) = filter.limit {
                if payloads.len() >= limit {
                    payloads.truncate(limit);
                    break;
                }
            }
            if !more {
                break;
            }
            page += 1;
        }
        Ok(payloads)
    }
}

impl TaskRepository for StorageTaskRepository {
    /// 落盘 = 覆盖任务投影 + 按序号补写缺失的转换，两件事**同一个事务**。
    ///
    /// 分成两次写会出现「任务已是 SCHEDULED 但那条转换还没入库」，而 §6.3 要的正是
    /// 「每条受控转换都可回查」；恢复入口按转换历史判断任务走到哪一步，缺一条就会
    /// 把任务恢复到错误的前置状态。
    fn save(&self, record: &TaskRecord) -> Result<(), JpaError> {
        let payload = serde_json::to_string(record).map_err(|error| {
            JpaError::storage_failure(format!("任务记录序列化失败: {error}"))
                .with_operation("data-access.task.save")
                .with_module("jpa-data-access")
        })?;
        let task_id = record.task_id();
        let fields = task_row(record, &payload).fields;
        // 行内容只依赖入参，先在事务外算好：事务里不做序列化、不做解析。
        let prepared: Vec<(String, BTreeMap<String, FieldValue>)> = record
            .transitions
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                (
                    format!("{task_id}:{index}"),
                    transition_fields(task_id, i64::try_from(index).unwrap_or(0), entry),
                )
            })
            .collect();
        // 同序号已存在的行留在 `probed` 里出事务，用于冲突告警：比对要解析状态标签，
        // 而解析失败属于数据损坏（`JpaError`），不该塞进只认 `StorageError` 的事务闭包。
        let mut probed: Vec<(usize, EntityRow)> = Vec::new();
        self.storage
            .metadata()
            .with_transaction(&mut |tx: &mut dyn WriteTx| {
                tx.put("task", &fields)?;
                for (index, (id, entry_fields)) in prepared.iter().enumerate() {
                    match tx.get("task_transition", id)? {
                        // 只增不改：已有行一律保留（§6.3 的转换日志不可覆写）
                        Some(stored) => probed.push((index, stored)),
                        None => tx.put("task_transition", entry_fields)?,
                    }
                }
                Ok(())
            })
            .map_err(|error| storage_error("task.save", &error))?;

        let conflicts = probed
            .iter()
            .filter(|(index, stored)| !stored_matches(stored, &record.transitions[*index]))
            .count();
        if conflicts > 0 {
            tracing::warn!(
                %task_id,
                stored = probed.len(),
                history = record.transitions.len(),
                conflicts,
                "同一序号上出现不同转换，保留库内既有行不覆盖（JPA-07-006 §6.3）"
            );
        }
        Ok(())
    }

    fn load(&self, task_id: TaskId) -> Result<Option<TaskRecord>, JpaError> {
        let row = self
            .storage
            .metadata()
            .get("task", &task_id.to_string())
            .map_err(|error| storage_error("task.get", &error))?;
        let Some(row) = row else {
            return Ok(None);
        };
        let mut record = decode_payload(row.text("payload").unwrap_or_default())?;
        let stored = self.read_transitions(task_id)?;
        record.transitions = authoritative_history(stored, record.transitions);
        Ok(Some(record))
    }

    fn list(&self, filter: &TaskFilter) -> Result<Vec<TaskRecord>, JpaError> {
        let payloads = self.select_payloads(filter)?;
        let mut out = Vec::with_capacity(payloads.len());
        for payload in payloads {
            let mut record = decode_payload(&payload)?;
            let stored = self.read_transitions(record.task_id())?;
            record.transitions =
                authoritative_history(stored, std::mem::take(&mut record.transitions));
            out.push(record);
        }
        Ok(out)
    }

    /// 显式追加占下一个空号：内容与已有行相同也照样新增。
    ///
    /// 这是「调用方就是要多一条历史」的语义（例如重放出一条新的中断记录），与
    /// `save` 的按序号对账刻意不同 —— 后者是幂等补写，前者只增。
    fn append_transition(&self, task_id: TaskId, entry: &TransitionRecord) -> Result<(), JpaError> {
        let hint = self.row_count_for("task_transition", task_id)?;
        let entry = entry.clone();
        self.append_sequenced("task_transition", task_id, hint, &move |seq| {
            transition_fields(task_id, seq, &entry)
        })
    }

    fn transitions(&self, task_id: TaskId) -> Result<Vec<TransitionRecord>, JpaError> {
        self.read_transitions(task_id)
    }

    fn save_checkpoint(&self, checkpoint: &TaskCheckpoint) -> Result<(), JpaError> {
        let checkpoint = checkpoint.clone();
        let hint = self.row_count_for("task_checkpoint", checkpoint.task_id)? + 1;
        self.append_sequenced("task_checkpoint", checkpoint.task_id, hint, &move |seq| {
            checkpoint_fields(&checkpoint, seq)
        })
    }

    /// 取最新检查点按 `seq` 倒序，不按 `created_at`。
    ///
    /// `seq` 由占号事务保证严格递增，而同一毫秒写两条检查点是完全可能的：按毫秒
    /// 时间戳排序会在这一毫秒里随机取到旧的那条，恢复就会从错误的阶段续跑。
    fn latest_checkpoint(&self, task_id: TaskId) -> Result<Option<TaskCheckpoint>, JpaError> {
        let rows = self.select(
            "task_checkpoint",
            EntityQuery::new("task_checkpoint")
                .with_filter(ColumnFilter::text("task_id", task_id.to_string()))
                .with_sort(SortSpec::desc("seq"))
                .with_page(PageRequest {
                    page: 1,
                    page_size: 1,
                }),
        )?;
        Ok(rows.first().map(|row| checkpoint_from_row(task_id, row)))
    }

    fn record_execution(&self, execution: &TaskExecution) -> Result<(), JpaError> {
        let execution = execution.clone();
        let hint = self.row_count_for("task_execution", execution.task_id)? + 1;
        self.append_sequenced("task_execution", execution.task_id, hint, &move |seq| {
            execution_fields(&execution, seq)
        })
    }

    fn executions(&self, task_id: TaskId) -> Result<Vec<TaskExecution>, JpaError> {
        let rows = self.select(
            "task_execution",
            EntityQuery::new("task_execution")
                .with_filter(ColumnFilter::text("task_id", task_id.to_string()))
                .with_sort(SortSpec::asc("attempt"))
                .with_sort(SortSpec::asc("seq")),
        )?;
        rows.iter()
            .map(|row| execution_from_row(task_id, row))
            .collect()
    }

    /// 在册任务数直接数表：`list` 会把每条记录的转换历史都回捞一遍，计数不该付这个钱。
    fn count(&self) -> Result<usize, JpaError> {
        self.storage
            .metadata()
            .count("task")
            .map(|value| usize::try_from(value).unwrap_or(usize::MAX))
            .map_err(|error| storage_error("task.count", &error))
    }
}

/// `task` 行：§18.2 的可查询投影 + 恢复用的 `payload`。
///
/// 投影列每次整体重写（存储层的 `put` 是 `INSERT OR REPLACE`，未写的列回落 DEFAULT），
/// 因此这里必须覆盖 [`task_row`] 之外读取侧用到的全部列。通用列 `version` 与
/// `metadata_json` 刻意留空：任务投影不做乐观锁，行内容的版本由 `payload` 自带。
fn task_row(record: &TaskRecord, payload: &str) -> EntityRow {
    let mut row = EntityRow::empty("task");
    row.set("id", FieldValue::Text(record.task_id().to_string()));
    row.set(
        "workspace_id",
        FieldValue::Text(record.context.workspace_id.to_string()),
    );
    row.set(
        "parent_task_id",
        record
            .context
            .parent_task_id
            .map_or(FieldValue::Null, |id| FieldValue::Text(id.to_string())),
    );
    row.set(
        "task_type",
        FieldValue::Text(record.definition.task_type.label().to_string()),
    );
    row.set(
        "execution_class",
        FieldValue::Text(record.definition.execution_class.label().to_string()),
    );
    // §18.2 `priority` 是 INTEGER，落 `TaskPriority::level()`（0 最高）。
    row.set(
        "priority",
        FieldValue::Integer(i64::from(record.definition.priority.level())),
    );
    row.set("status", FieldValue::Text(record.state.label().to_string()));
    // §18.2 `progress` 是 REAL：落 0..1 的比例；总量未知时 `percentage` 为 `None`，
    // 写 NULL 而不是 0——0 会让「还没开始」与「进度未知」在排序/筛选里无法区分。
    row.set(
        "progress",
        record
            .progress
            .percentage
            .map_or(FieldValue::Null, |percentage| {
                FieldValue::Real(f64::from(percentage) / 100.0)
            }),
    );
    row.set("created_at", timestamp_field(&record.context.submitted_at));
    row.set(
        "started_at",
        record
            .started_at
            .as_ref()
            .map_or(FieldValue::Null, timestamp_field),
    );
    row.set(
        "completed_at",
        record
            .finished_at
            .as_ref()
            .or(record.started_at.as_ref())
            .map_or(FieldValue::Null, timestamp_field),
    );
    row.set("payload", FieldValue::Text(payload.to_string()));
    row.set(
        "schema_version",
        FieldValue::Integer(SUPPORTED_SCHEMA_VERSION),
    );
    // `updated_at` 取最后一次受控转换的时刻；没有转换时退回提交时刻。
    let updated = record
        .transitions
        .last()
        .map(|entry| &entry.at)
        .unwrap_or(&record.context.submitted_at);
    row.set("updated_at", timestamp_field(updated));
    row
}

/// `task_transition` 的一行。序号进主键也进 `ordinal` 列：前者给点查，后者给排序。
fn transition_fields(
    task_id: TaskId,
    ordinal: i64,
    entry: &TransitionRecord,
) -> BTreeMap<String, FieldValue> {
    let mut fields = BTreeMap::new();
    fields.insert(
        "id".to_string(),
        FieldValue::Text(format!("{task_id}:{ordinal}")),
    );
    fields.insert("task_id".to_string(), FieldValue::Text(task_id.to_string()));
    fields.insert("ordinal".to_string(), FieldValue::Integer(ordinal));
    fields.insert(
        "from_s".to_string(),
        FieldValue::Text(entry.from.label().to_string()),
    );
    fields.insert(
        "to_s".to_string(),
        FieldValue::Text(entry.to.label().to_string()),
    );
    // `TransitionRecord.at` 是必填时刻，未归一（`unix_millis()` 为 `None`）落 0，
    // 与 P1 一致：转换必须有时刻，写 NULL 会让排序把它随机甩到两端。
    fields.insert(
        "at".to_string(),
        FieldValue::Integer(entry.at.unix_millis().unwrap_or(0)),
    );
    fields.insert("reason".to_string(), FieldValue::Text(entry.reason.clone()));
    fields.insert(
        "source".to_string(),
        FieldValue::Text(operation_source_label(entry.source).to_string()),
    );
    fields.insert(
        "error".to_string(),
        entry
            .error
            .as_ref()
            .map_or(FieldValue::Null, |value| FieldValue::Text(value.clone())),
    );
    fields.insert(
        "status".to_string(),
        FieldValue::Text(entry.to.label().to_string()),
    );
    fields.insert(
        "created_at".to_string(),
        FieldValue::Integer(entry.at.unix_millis().unwrap_or(0)),
    );
    fields.insert(
        "schema_version".to_string(),
        FieldValue::Integer(SUPPORTED_SCHEMA_VERSION),
    );
    fields
}

/// 库内转换行 → 领域转换记录。标签解析失败是数据损坏，必须报错而不是回落默认值。
fn read_transition(row: &EntityRow) -> Result<TransitionRecord, JpaError> {
    let from = TaskState::parse(row.text("from_s").unwrap_or_default()).ok_or_else(|| {
        JpaError::corrupted_data(format!(
            "未知任务状态: {}",
            row.text("from_s").unwrap_or("")
        ))
        .with_operation("data-access.transition.parse")
        .with_module("jpa-data-access")
    })?;
    let to = TaskState::parse(row.text("to_s").unwrap_or_default()).ok_or_else(|| {
        JpaError::corrupted_data(format!("未知任务状态: {}", row.text("to_s").unwrap_or("")))
            .with_operation("data-access.transition.parse")
            .with_module("jpa-data-access")
    })?;
    Ok(TransitionRecord {
        from,
        to,
        at: Timestamp::from_unix_millis(row.integer("at").unwrap_or_default()),
        reason: row.text("reason").unwrap_or_default().to_string(),
        source: parse_operation_source(row.text("source").unwrap_or_default())?,
        error: row.text("error").map(str::to_string),
    })
}

/// 库内行是否与待写转换是同一条边。
///
/// 解析失败按「不同」处理：宁可对账告警，也不可把读不懂的行当成「已存在」而静默跳过
/// ——那正是 §6.3 最怕的「历史少一条且无人知道」。
fn stored_matches(row: &EntityRow, entry: &TransitionRecord) -> bool {
    read_transition(row)
        .map(|stored| same_transition(&stored, entry))
        .unwrap_or(false)
}

/// `task_checkpoint` 的一行（§18.2 列 + `seq`，见 [`crate::task_repository`] 主键约定）。
fn checkpoint_fields(checkpoint: &TaskCheckpoint, seq: i64) -> BTreeMap<String, FieldValue> {
    let mut fields = BTreeMap::new();
    fields.insert(
        "id".to_string(),
        FieldValue::Text(format!("{}:{seq}", checkpoint.task_id)),
    );
    fields.insert(
        "task_id".to_string(),
        FieldValue::Text(checkpoint.task_id.to_string()),
    );
    fields.insert("seq".to_string(), FieldValue::Integer(seq));
    fields.insert(
        "stage".to_string(),
        FieldValue::Text(checkpoint.stage.clone()),
    );
    fields.insert(
        "partition_id".to_string(),
        checkpoint
            .partition_id
            .as_ref()
            .map_or(FieldValue::Null, |value| FieldValue::Text(value.clone())),
    );
    fields.insert(
        "checkpoint_data".to_string(),
        FieldValue::Text(checkpoint.checkpoint_data.clone()),
    );
    fields.insert(
        "status".to_string(),
        FieldValue::Text("WRITTEN".to_string()),
    );
    fields.insert(
        "created_at".to_string(),
        timestamp_field(&checkpoint.created_at),
    );
    fields.insert(
        "updated_at".to_string(),
        timestamp_field(&checkpoint.created_at),
    );
    fields.insert(
        "schema_version".to_string(),
        FieldValue::Integer(SUPPORTED_SCHEMA_VERSION),
    );
    fields
}

fn checkpoint_from_row(task_id: TaskId, row: &EntityRow) -> TaskCheckpoint {
    TaskCheckpoint {
        // §18.2 的 `id` 是无序 TEXT 代理键，对外暴露的 `id` 用承载顺序的 `seq`。
        id: row.integer("seq").unwrap_or_default(),
        task_id,
        stage: row.text("stage").unwrap_or_default().to_string(),
        partition_id: row
            .text("partition_id")
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        checkpoint_data: row.text("checkpoint_data").unwrap_or_default().to_string(),
        created_at: Timestamp::from_unix_millis(row.integer("created_at").unwrap_or_default()),
    }
}

/// `task_execution` 的一行（§18.2 列 + `seq`）。
fn execution_fields(execution: &TaskExecution, seq: i64) -> BTreeMap<String, FieldValue> {
    let mut fields = BTreeMap::new();
    fields.insert(
        "id".to_string(),
        FieldValue::Text(format!("{}:{seq}", execution.task_id)),
    );
    fields.insert(
        "task_id".to_string(),
        FieldValue::Text(execution.task_id.to_string()),
    );
    fields.insert("seq".to_string(), FieldValue::Integer(seq));
    fields.insert(
        "worker_type".to_string(),
        FieldValue::Text(execution.worker_type.clone()),
    );
    fields.insert(
        "attempt".to_string(),
        FieldValue::Integer(i64::from(execution.attempt)),
    );
    fields.insert(
        "started_at".to_string(),
        timestamp_field(&execution.started_at),
    );
    fields.insert(
        "ended_at".to_string(),
        execution
            .ended_at
            .as_ref()
            .map_or(FieldValue::Null, timestamp_field),
    );
    fields.insert(
        "exit_status".to_string(),
        FieldValue::Text(execution.exit_status.clone()),
    );
    fields.insert(
        "status".to_string(),
        FieldValue::Text(execution.exit_status.clone()),
    );
    fields.insert(
        "created_at".to_string(),
        timestamp_field(&execution.started_at),
    );
    fields.insert(
        "updated_at".to_string(),
        timestamp_field(execution.ended_at.as_ref().unwrap_or(&execution.started_at)),
    );
    fields.insert(
        "schema_version".to_string(),
        FieldValue::Integer(SUPPORTED_SCHEMA_VERSION),
    );
    fields
}

fn execution_from_row(task_id: TaskId, row: &EntityRow) -> Result<TaskExecution, JpaError> {
    Ok(TaskExecution {
        id: row.integer("seq").unwrap_or_default(),
        task_id,
        worker_type: row.text("worker_type").unwrap_or_default().to_string(),
        attempt: u32::try_from(row.integer("attempt").unwrap_or_default()).map_err(|_| {
            JpaError::corrupted_data(format!(
                "执行记录的 attempt 越界: {}",
                row.integer("attempt").unwrap_or_default()
            ))
            .with_operation("data-access.execution.parse")
            .with_module("jpa-data-access")
        })?,
        started_at: Timestamp::from_unix_millis(row.integer("started_at").unwrap_or_default()),
        ended_at: row.integer("ended_at").map(Timestamp::from_unix_millis),
        exit_status: row.text("exit_status").unwrap_or_default().to_string(),
    })
}

/// payload → 记录。损坏必须报错：静默丢弃一条任务记录等于抹掉它的恢复入口。
fn decode_payload(payload: &str) -> Result<TaskRecord, JpaError> {
    serde_json::from_str(payload).map_err(|error| {
        JpaError::corrupted_data(format!("任务记录反序列化失败: {error}"))
            .with_operation("data-access.task.decode")
            .with_module("jpa-data-access")
    })
}

/// 时间戳落库为 Unix 毫秒；未归一写 NULL（§24.10「未知不得伪装成 0」）。
fn timestamp_field(value: &Timestamp) -> FieldValue {
    value
        .unix_millis()
        .map_or(FieldValue::Null, FieldValue::Integer)
}

/// 遗留任务库的导入结果（P1 的 `tasks.sqlite3` → 工作区库）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LegacyImport {
    /// 遗留库里读到的任务数
    pub scanned: usize,
    /// 实际搬进正式 storage 的任务数
    pub imported: usize,
    /// 正式库里已存在同 ID 而跳过的任务数（幂等保护）
    pub skipped: usize,
}

/// 把 P1 的独立任务库导入正式 storage；文件不存在时返回 `Ok(None)` 什么都不做。
///
/// 为什么必须有这一步：任务表合入工作区库之后，老用户数据目录里的 `tasks.sqlite3`
/// 不再被读取，§18.3 的启动恢复会扫到零个未终结任务——正在跑的任务与它的转换历史
/// 就这么静默消失了。导入按 ID 幂等，重复启动不会搬两遍。
///
/// 搬什么：任务记录（含 payload，转换历史由 [`TaskRepository::save`] 按序号补齐）、
/// **最新**一条检查点、全部执行记录。遗留库没有「列举全部检查点」的契约方法，而
/// §18.3 第 4 步只用到最新检查点，因此不为此扩 `jpa-task` 的 trait。
#[cfg(feature = "sqlite")]
pub fn import_legacy_tasks(
    legacy_path: &std::path::Path,
    target: &dyn TaskRepository,
) -> Result<Option<LegacyImport>, JpaError> {
    if !legacy_path.exists() {
        return Ok(None);
    }
    let legacy = jpa_task::SqliteTaskRepository::open(legacy_path)?;
    let mut report = LegacyImport::default();
    for record in legacy.list(&TaskFilter::default())? {
        report.scanned += 1;
        let task_id = record.task_id();
        if target.load(task_id)?.is_some() {
            report.skipped += 1;
            continue;
        }
        target.save(&record)?;
        if let Some(checkpoint) = legacy.latest_checkpoint(task_id)? {
            target.save_checkpoint(&checkpoint)?;
        }
        for execution in legacy.executions(task_id)? {
            target.record_execution(&execution)?;
        }
        report.imported += 1;
    }
    if report.imported > 0 {
        tracing::info!(
            path = %legacy_path.display(),
            scanned = report.scanned,
            imported = report.imported,
            skipped = report.skipped,
            "遗留任务库已导入工作区存储（JPA-07-006 §18.3 启动恢复的前置）"
        );
    }
    Ok(Some(report))
}

/// 存储层错误 → kernel 错误。
///
/// `StorageError` 的文本已在构造侧脱敏（`sanitize_diagnostic_value`），可直接进摘要；
/// 统一走 `storage_failure` 而不是逐变体映射，是为了不在这里复制一份存储层的分类表
/// ——那份表变了不会有人来同步这里，错误类型会静默失真。
fn storage_error(operation: &str, error: &StorageError) -> JpaError {
    JpaError::storage_failure(error.to_string())
        .with_operation(format!("data-access.{operation}"))
        .with_module("jpa-data-access")
}
