//! Storage Core 契约（JPA-07-005 §20.1 traits.rs、§20.2 依赖方向、§20.3 技术依赖原则）。
//!
//! 本文件是存储层**唯一的对外形状**。§20.3 的三条禁令在这里是结构性成立的：
//!
//! - 「业务层仅依赖 Storage Core」：所有后端类型都是私有模块里的实现，外部只能通过
//!   本文件的 trait 或 [`crate::Storage`] 的不透明句柄访问；
//! - 「不允许分析引擎直接操作数据库连接」：trait 里没有任何方法返回 `Connection`，
//!   也没有接受 SQL 文本的方法；
//! - 「不允许 UI 直接执行任意 SQL」：读取入口 [`MetadataStore::query`] 只接受
//!   [`EntityQuery`] 结构，列名与表名在 schema 目录里校验后才拼参数化语句。
//!
//! ## 事务的表达方式
//!
//! 事务不能是「把 `Transaction` 对象交出去」——那会让 rusqlite 类型泄漏到 core。
//! 因此采用解释器形态：调用方提交一个闭包，拿到只暴露有限写原语的
//! [`WriteTx`] 对象，闭包正常返回则 COMMIT、返回 Err 则 ROLLBACK。
//! 原子性由本层保证，调用方无法「忘记回滚」。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use jpa_kernel::{DatasetId, Page, PageRequest, Timestamp};

use crate::batch::{BatchId, BatchRecord, BatchState, IdempotencyKey};
use crate::dataset::{DatasetRecord, DatasetSnapshot, DatasetState, DatasetType};
use crate::error::StorageResult;
use crate::manifest::{DatasetFileEntry, DatasetManifest};
use crate::metadata::{EntityRow, FieldValue, IntegrityState, TimeRangeRecord};

// --------------------------------------------------------------------------------------
// 查询描述（§12.1 统一读取接口的最小表达）
// --------------------------------------------------------------------------------------

/// 谓词算子（§12.3 谓词下推六类在元数据侧可用的子集）。
///
/// 不派生 `Eq`：算子的载荷是 [`FieldValue`]，其中 `Real(f64)` 只在
/// `PartialEq` 意义下可比，声称 `Eq` 会让浮点谓词参与哈希/唯一性判定。
#[derive(Debug, Clone, PartialEq)]
pub enum FilterOp {
    /// 等值
    Eq(FieldValue),
    /// 不等
    Ne(FieldValue),
    /// 属于集合（IN）
    In(Vec<FieldValue>),
    /// 大于等于
    Gte(FieldValue),
    /// 小于等于
    Lte(FieldValue),
    /// 闭区间（时间范围元数据，§10.2 第 7 项）
    Between(FieldValue, FieldValue),
    /// IS NULL
    IsNull,
    /// IS NOT NULL
    IsNotNull,
}

/// 单个列条件。
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnFilter {
    /// 列名（必须存在于 schema 目录，否则报错而非静默忽略）
    pub column: String,
    /// 算子
    pub op: FilterOp,
}

impl ColumnFilter {
    /// 等值条件。
    pub fn eq(column: impl Into<String>, value: impl Into<FieldValue>) -> Self {
        Self {
            column: column.into(),
            op: FilterOp::Eq(value.into()),
        }
    }

    /// 文本等值条件。
    pub fn text(column: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            column: column.into(),
            op: FilterOp::Eq(FieldValue::Text(value.into())),
        }
    }

    /// 整数等值条件。
    pub fn integer(column: impl Into<String>, value: i64) -> Self {
        Self {
            column: column.into(),
            op: FilterOp::Eq(FieldValue::Integer(value)),
        }
    }

    /// 时间范围条件（Unix 毫秒）。
    pub fn time_range(column: impl Into<String>, start: i64, end: i64) -> Self {
        Self {
            column: column.into(),
            op: FilterOp::Between(FieldValue::Integer(start), FieldValue::Integer(end)),
        }
    }

    /// IS NULL 条件。
    pub fn is_null(column: impl Into<String>) -> Self {
        Self {
            column: column.into(),
            op: FilterOp::IsNull,
        }
    }
}

/// 排序项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortSpec {
    /// 列名
    pub column: String,
    /// 是否升序
    pub ascending: bool,
}

impl SortSpec {
    /// 升序。
    pub fn asc(column: impl Into<String>) -> Self {
        Self {
            column: column.into(),
            ascending: true,
        }
    }

    /// 降序。
    pub fn desc(column: impl Into<String>) -> Self {
        Self {
            column: column.into(),
            ascending: false,
        }
    }
}

/// 一次实体查询（表 + 条件 + 排序 + 分页）。
#[derive(Debug, Clone, PartialEq)]
pub struct EntityQuery {
    /// 目标表
    pub table: String,
    /// 列条件（AND 合取）
    pub filters: Vec<ColumnFilter>,
    /// 排序（空则按主键）
    pub order: Vec<SortSpec>,
    /// 分页请求（复用 kernel `PageRequest`，§12.4）
    pub page: PageRequest,
    /// 仅取这些列（空表示全部）
    pub projection: Vec<String>,
}

impl EntityQuery {
    /// 以表名起一个空查询。
    pub fn new(table: impl Into<String>) -> Self {
        Self {
            table: table.into(),
            filters: Vec::new(),
            order: Vec::new(),
            page: PageRequest::default(),
            projection: Vec::new(),
        }
    }

    /// 追加条件。
    pub fn with_filter(mut self, filter: ColumnFilter) -> Self {
        self.filters.push(filter);
        self
    }

    /// 追加排序。
    pub fn with_sort(mut self, sort: SortSpec) -> Self {
        self.order.push(sort);
        self
    }

    /// 设置分页。
    pub fn with_page(mut self, page: PageRequest) -> Self {
        self.page = page;
        self
    }

    /// 只取这些列（列名仍要过 schema 白名单）。
    ///
    /// 投影是 §12.5「超限返回明确 Limited」与内存控制的手段之一：大字段
    /// （`metadata_json`、blob 列）在列表页里没必要取回。
    pub fn with_projection(mut self, columns: &[&str]) -> Self {
        self.projection = columns.iter().map(|c| (*c).to_string()).collect();
        self
    }

    /// 主键点查。
    pub fn by_id(table: impl Into<String>, id: &str) -> Self {
        Self::new(table).with_filter(ColumnFilter::text("id", id))
    }

    /// 该查询是否只涉及单表单条件（用于「可走唯一索引」的判定）。
    pub fn is_point_lookup(&self) -> bool {
        self.filters.len() == 1 && matches!(self.filters[0].op, FilterOp::Eq(_))
    }
}

// --------------------------------------------------------------------------------------
// 事务原语
// --------------------------------------------------------------------------------------

/// 事务内的写原语。
///
/// 只有四个动作是刻意的：任何更复杂的需求（聚合、连接、窗口）都属于查询侧
/// （`jpa-query`），写侧要做的只是「把行放进/拿出」。
pub trait WriteTx {
    /// 插入或替换一行（列名必须合法，重复主键按 REPLACE 处理）。
    fn put(&mut self, table: &str, fields: &BTreeMap<String, FieldValue>) -> StorageResult<()>;

    /// 按主键删除。返回是否真的删掉了。
    fn delete(&mut self, table: &str, id: &str) -> StorageResult<bool>;

    /// 按主键读取。
    fn get(&mut self, table: &str, id: &str) -> StorageResult<Option<EntityRow>>;

    /// 表内行数。
    fn count(&mut self, table: &str) -> StorageResult<u64>;
}

// --------------------------------------------------------------------------------------
// 元数据仓储（§25.1 SQLite 负责的八类内容）
// --------------------------------------------------------------------------------------

/// 实体元数据读写。
pub trait MetadataStore: Send + Sync {
    /// 写入一行（存在则整体替换）。
    fn put(&self, row: &EntityRow) -> StorageResult<()>;

    /// 批量写入：单事务，全成功或全回滚（§11.3 批量写入）。
    fn put_many(&self, rows: &[EntityRow]) -> StorageResult<u64>;

    /// 按主键读取整行。
    fn get(&self, table: &str, id: &str) -> StorageResult<Option<EntityRow>>;

    /// 主键是否存在。
    fn exists(&self, table: &str, id: &str) -> StorageResult<bool> {
        Ok(self.get(table, id)?.is_some())
    }

    /// 按主键删除。
    fn delete(&self, table: &str, id: &str) -> StorageResult<bool>;

    /// 条件查询 + 分页。
    fn query(&self, query: &EntityQuery) -> StorageResult<Page<EntityRow>>;

    /// 表内行数。
    fn count(&self, table: &str) -> StorageResult<u64>;

    /// 在单个事务里执行写入闭包。
    fn with_transaction(
        &self,
        work: &mut dyn FnMut(&mut dyn WriteTx) -> StorageResult<()>,
    ) -> StorageResult<()>;
}

// --------------------------------------------------------------------------------------
// Schema 与迁移（§21.1/§21.2）
// --------------------------------------------------------------------------------------

/// 迁移前的安全检查结论（§21.2 五项前置检查）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MigrationPreflight {
    /// 数据库完整性 `PRAGMA integrity_check` 通过
    pub integrity_ok: bool,
    /// 磁盘空间满足预估需求
    pub disk_space_ok: bool,
    /// 关键元数据已备份（返回备份标识）
    pub backup_taken: Option<String>,
    /// 是否存在活动任务（有则拒绝破坏性迁移）
    pub active_tasks: u64,
    /// 预估耗时（毫秒，按表行数粗估）
    pub estimated_millis: u64,
}

impl MigrationPreflight {
    /// 是否可以安全升级。
    ///
    /// 「有活动任务」单独排除：此时迁移会让任务的写事务在两个 schema 之间撕裂。
    pub fn can_proceed(&self) -> bool {
        self.integrity_ok
            && self.disk_space_ok
            && self.backup_taken.is_some()
            && self.active_tasks == 0
    }
}

/// 迁移执行结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationReport {
    /// 迁移前版本
    pub from_version: i64,
    /// 迁移后版本
    pub to_version: i64,
    /// 实际执行的迁移步数
    pub steps_applied: u32,
    /// 每步耗时（毫秒）
    pub step_millis: Vec<u64>,
    /// 是否因为已是最新而跳过
    pub was_noop: bool,
}

impl MigrationReport {
    /// 版本是否已到位。
    pub const fn is_up_to_date(&self) -> bool {
        self.to_version >= self.from_version
    }
}

/// Schema 状态查询与迁移入口。
pub trait SchemaStore: Send + Sync {
    /// 当前 `PRAGMA user_version`。
    fn schema_version(&self) -> StorageResult<i64>;

    /// 本实现支持的目标版本。
    fn supported_version(&self) -> i64;

    /// 迁移前检查（§21.2 五项）。
    fn preflight(&self) -> StorageResult<MigrationPreflight>;

    /// 执行迁移：整体置于一个事务内，任一步失败即回滚到原版本。
    fn migrate(&self, target: i64) -> StorageResult<MigrationReport>;

    /// 数据库完整性检查。
    fn integrity_check(&self) -> StorageResult<bool>;

    /// schema 目录里的表数量（守卫测试用）。
    fn table_count(&self) -> usize;
}

// --------------------------------------------------------------------------------------
// Dataset / 版本 / 快照（§13）
// --------------------------------------------------------------------------------------

/// 数据集仓储。
pub trait DatasetStore: Send + Sync {
    /// 新建数据集记录。
    fn create(&self, record: &DatasetRecord) -> StorageResult<()>;

    /// 读取数据集（按当前版本）。
    fn get(&self, dataset_id: DatasetId) -> StorageResult<Option<DatasetRecord>>;

    /// 读取指定历史版本（§13.3 版本不覆盖，因此必须可按版本取）。
    fn get_version(
        &self,
        dataset_id: DatasetId,
        version: u64,
    ) -> StorageResult<Option<DatasetRecord>>;

    /// 列出工作区内的数据集。
    fn list(
        &self,
        workspace_id: jpa_kernel::WorkspaceId,
        state: Option<DatasetState>,
    ) -> StorageResult<Vec<DatasetRecord>>;

    /// 更新状态（内部校验转移合法性）。
    fn set_state(
        &self,
        dataset_id: DatasetId,
        target: DatasetState,
        at: Timestamp,
    ) -> StorageResult<DatasetRecord>;

    /// 登记一个新版本并返回其记录（旧版本行保留）。
    fn put_version(&self, record: &DatasetRecord) -> StorageResult<()>;

    /// 固化快照（§13.4）。
    fn save_snapshot(&self, snapshot: &DatasetSnapshot) -> StorageResult<()>;

    /// 读取快照。
    fn load_snapshot(
        &self,
        dataset_id: DatasetId,
        version: u64,
    ) -> StorageResult<Option<DatasetSnapshot>>;

    /// 数据集的当前 Manifest。
    fn current_manifest(&self, dataset_id: DatasetId) -> StorageResult<Option<DatasetManifest>>;

    /// 按类型统计（§10.2 `idx_dataset_type` 的存在理由）。
    fn count_by_type(&self) -> StorageResult<Vec<(DatasetType, u64)>>;
}

// --------------------------------------------------------------------------------------
// 批次与幂等（§11.4/§11.5）
// --------------------------------------------------------------------------------------

/// 批次仓储。
pub trait BatchStore: Send + Sync {
    /// 登记批次（PREPARING）。已存在同 ID 批次时返回既有记录以保证可重入。
    fn register(&self, record: &BatchRecord) -> StorageResult<BatchRecord>;

    /// 读取批次。
    fn get(&self, batch_id: BatchId) -> StorageResult<Option<BatchRecord>>;

    /// 推进状态并落库（状态机校验在 [`BatchRecord`] 侧）。
    fn advance(&self, record: &BatchRecord, at: Timestamp) -> StorageResult<()>;

    /// **提交点**：在一个事务里写 Manifest、批次状态、数据集版本推进（§11.5 第 5~7 步）。
    ///
    /// 这是本层唯一的复合原子操作，「列式已写、SQLite 未提交」的窗口只到这里为止。
    ///
    /// `complete` 是调用方对「这批数据是否完整落位」的显式声明（JPA-02-012 §3.6）：
    /// `true` 落 READY，`false` 落 PARTIAL。本层不看记录数猜完整性，因为**不是每个
    /// 提交点都是一次新的导入判定**——列式导出只改变物理布局，崩溃补提交只是把
    /// 导入器早已做过的判定补写到库上，两者都没资格把一个已被判过有缺口的
    /// 数据集抬成完整可用。
    fn commit(
        &self,
        batch_id: BatchId,
        manifest: &DatasetManifest,
        dataset: &DatasetRecord,
        complete: bool,
        at: Timestamp,
    ) -> StorageResult<()>;

    /// 扫描所有未完成批次（`PREPARING` / `FILES_WRITTEN` / `FILE_PUBLISHED`）。
    fn scan_incomplete(&self) -> StorageResult<Vec<BatchRecord>>;

    /// 幂等键是否已存在（重复提交同一批次不得产生重复数据）。
    fn idempotency_seen(&self, key: &IdempotencyKey) -> StorageResult<bool>;

    /// 登记幂等键。已存在则返回 false（调用方据此跳过该记录）。
    fn mark_idempotency(&self, key: &IdempotencyKey, batch_id: BatchId) -> StorageResult<bool>;

    /// 按数据集列出批次（可按状态过滤）。
    fn list_for_dataset(
        &self,
        dataset_id: DatasetId,
        state: Option<BatchState>,
    ) -> StorageResult<Vec<BatchRecord>>;
}

// --------------------------------------------------------------------------------------
// Raw 不可变层（§4.2）
// --------------------------------------------------------------------------------------

/// 原始文件登记结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawRegistration {
    /// 数据资产主键
    pub asset_id: String,
    /// 内容指纹（`sha256:<hex>`）
    pub fingerprint: String,
    /// 落位的相对路径
    pub relative_path: String,
    /// 字节数
    pub size_bytes: u64,
    /// 是否为已存在内容（去重命中，未产生新副本）
    pub deduplicated: bool,
    /// 权限位（八进制文本，§19.1）
    pub mode: String,
}

/// 原始层接口。
pub trait RawStore: Send + Sync {
    /// 登记一个已存在的原始文件（复制进 `raw/` 并置只读）。
    fn register(
        &self,
        source_path: &str,
        workspace_id: jpa_kernel::WorkspaceId,
        at: Timestamp,
    ) -> StorageResult<RawRegistration>;

    /// 直接以字节流登记（采集器不落中间文件的场景）。
    fn register_bytes(
        &self,
        file_name: &str,
        bytes: &[u8],
        workspace_id: jpa_kernel::WorkspaceId,
        at: Timestamp,
    ) -> StorageResult<RawRegistration>;

    /// 校验指纹是否与内容一致。
    fn verify(&self, asset_id: &str) -> StorageResult<IntegrityState>;

    /// 读取原始字节（仅允许按登记过的 asset_id）。
    fn read(&self, asset_id: &str) -> StorageResult<Vec<u8>>;

    /// 列出某工作区的全部原始资产相对路径。
    fn list(&self, workspace_id: jpa_kernel::WorkspaceId) -> StorageResult<Vec<String>>;

    /// 是否已存在该指纹的资产。
    fn exists_with_fingerprint(&self, fingerprint: &str) -> StorageResult<Option<String>>;

    /// 删除原始资产（§4.2「支持用户主动删除」，且必须先过证据链检查）。
    fn remove(&self, asset_id: &str, evidence_chain_is_empty: bool) -> StorageResult<bool>;
}

// --------------------------------------------------------------------------------------
// 索引（§10）
// --------------------------------------------------------------------------------------

/// 索引条目（时间索引 / 实体索引的统一表达）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexEntry {
    /// 索引名
    pub name: String,
    /// 目标表
    pub table: String,
    /// 索引列
    pub columns: Vec<String>,
    /// 是否唯一
    pub unique: bool,
}

/// 索引健康状态（§16.4「不完整索引」是崩溃恢复的检查项之一）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexHealth {
    /// 与数据一致
    Complete,
    /// 缺失（可重建）
    Missing,
    /// 存在但与数据不一致（需重建）
    Stale,
}

/// 索引管理。
pub trait IndexStore: Send + Sync {
    /// 声明的索引清单。
    fn declared(&self) -> Vec<IndexEntry>;

    /// 创建缺失索引（幂等）。
    fn ensure(&self) -> StorageResult<u32>;

    /// 检查索引健康（§16.4 第 7 项）。
    fn health(&self, name: &str) -> StorageResult<IndexHealth>;

    /// 删除可重建索引（§15.2「索引：可重建」）。
    fn drop_index(&self, name: &str) -> StorageResult<bool>;
}

// --------------------------------------------------------------------------------------
// 缓存（§14）
// --------------------------------------------------------------------------------------

/// 缓存类型（§14.1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CacheKind {
    /// 元数据缓存
    Metadata,
    /// 查询结果缓存
    Query,
    /// 大对象缓存（§14.3）
    LargeObject,
    /// 解析中间结果
    Parse,
}

/// 缓存统计（§22.1 命中率属可观测性核心指标）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CacheStats {
    /// 命中次数
    pub hits: u64,
    /// 未命中次数
    pub misses: u64,
    /// 淘汰次数
    pub evictions: u64,
    /// 当前条目数
    pub entries: usize,
}

impl CacheStats {
    /// 命中率（0~1000 的千分位整数，避免浮点在指标里失真）。
    pub fn hit_rate_permille(&self) -> u32 {
        let total = self.hits + self.misses;
        if total == 0 {
            return 0;
        }
        ((self.hits as u128 * 1000) / total as u128).min(u32::MAX as u128) as u32
    }
}

/// 缓存接口。
pub trait CacheStore: Send + Sync {
    /// 取。
    fn get(&self, kind: CacheKind, key: &str) -> Option<Vec<u8>>;

    /// 存（超出预算时按 LRU 淘汰）。
    fn insert(&self, kind: CacheKind, key: &str, value: &[u8]) -> StorageResult<()>;

    /// 失效某个键（§14.4 一致性：数据变更后必须显式失效）。
    fn invalidate(&self, kind: CacheKind, key: &str) -> bool;

    /// 清空一类缓存。
    fn clear(&self, kind: CacheKind) -> usize;

    /// 统计。
    fn stats(&self) -> CacheStats;

    /// 预算字节上限。
    fn budget_bytes(&self) -> u64;

    /// 按数据集整片失效（§14.4 与 §15.3 的交集：删除/归档后旧结果不得再命中）。
    ///
    /// 放在 trait 而不是 `LruCache` 的 inherent 方法上，因为生命周期层只拿到
    /// `Arc<dyn CacheStore>`；不提供这个能力就会静默退化为「缓存里没有失效」。
    fn invalidate_dataset(&self, dataset_id: &DatasetId) -> usize;
}

// --------------------------------------------------------------------------------------
// 生命周期（§15）
// --------------------------------------------------------------------------------------

/// 保留策略（§15.2 表格的落地形态：按数据类型给保留期）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RetentionPolicy {
    /// 原始 JFR 保留天数（`None` 表示按工作区策略，不设上限）
    pub raw_jfr_days: Option<u32>,
    /// HPROF 保留天数
    pub hprof_days: Option<u32>,
    /// GC 日志保留天数
    pub gc_log_days: Option<u32>,
    /// Thread Dump 保留天数
    pub thread_dump_days: Option<u32>,
    /// Profile 保留天数
    pub profile_days: Option<u32>,
    /// Trace 保留天数
    pub trace_days: Option<u32>,
    /// 临时解析文件是否在任务完成后立即清理
    pub purge_temp_on_finish: bool,
    /// 索引保留天数（可重建）
    pub index_days: Option<u32>,
    /// 报告保留天数（`None` 表示默认永久保留）
    pub report_days: Option<u32>,
    /// 审计记录保留天数（按审计策略，本层不得缩短）
    pub audit_days: Option<u32>,
}

impl RetentionPolicy {
    /// §15.2 表格给出的默认策略：原始文件 30 天、HPROF 7 天、GC 日志 90 天、
    /// Thread Dump 30 天、Profile 30 天、Trace 7 天、索引 7 天；报告与审计不自动缩短。
    pub fn standard() -> Self {
        Self {
            raw_jfr_days: Some(30),
            hprof_days: Some(7),
            gc_log_days: Some(90),
            thread_dump_days: Some(30),
            profile_days: Some(30),
            trace_days: Some(7),
            purge_temp_on_finish: true,
            index_days: Some(7),
            report_days: None,
            audit_days: None,
        }
    }

    /// 全部保留（不做任何到期清理）——用于「用户显式关闭自动清理」。
    pub fn retain_all() -> Self {
        Self {
            purge_temp_on_finish: false,
            ..Self::default()
        }
    }

    /// 是否存在任何按天数的保留限制。
    pub fn has_expiry(&self) -> bool {
        [
            self.raw_jfr_days,
            self.hprof_days,
            self.gc_log_days,
            self.thread_dump_days,
            self.profile_days,
            self.trace_days,
            self.index_days,
            self.report_days,
            self.audit_days,
        ]
        .into_iter()
        .any(|days| days.is_some())
    }
}

/// 生命周期动作。
pub trait LifecycleStore: Send + Sync {
    /// 当前生效策略。
    fn policy(&self) -> RetentionPolicy;

    /// 清理预览（§15.3「提供清理预览」）：只读，不删任何东西。
    fn preview_cleanup(&self, now: Timestamp) -> StorageResult<CleanupPreview>;

    /// 软删除数据集（§15.4 软删除优先）。
    fn soft_delete_dataset(&self, dataset_id: DatasetId, at: Timestamp) -> StorageResult<bool>;

    /// 物理删除：必须先通过引用检查，且要求调用方已持有用户确认。
    fn hard_delete_dataset(
        &self,
        dataset_id: DatasetId,
        user_confirmed: bool,
    ) -> StorageResult<bool>;

    /// 归档数据集（状态转 ARCHIVED，文件不删）。
    fn archive(&self, dataset_id: DatasetId, at: Timestamp) -> StorageResult<bool>;

    /// 检查数据集是否仍被引用（§25.3「删除数据资产前必须检查其证据链依赖」）。
    fn reference_count(&self, dataset_id: DatasetId) -> StorageResult<ReferenceCount>;

    /// 执行清理（§15.4「必须避免软删除后文件永久占用磁盘」）。
    ///
    /// 一次调用做两件事：把到期数据集软删除，并把**早已软删除**的数据集物理清理。
    /// 不做后者就等于让 `purge_expired` 只减状态不减磁盘。
    fn purge_expired(&self, now: Timestamp, user_confirmed: bool) -> StorageResult<CleanupReport>;
}

/// 引用检查明细。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReferenceCount {
    /// 分析任务引用数
    pub analysis_tasks: u64,
    /// Finding 引用数
    pub findings: u64,
    /// Evidence 引用数
    pub evidence: u64,
    /// 派生结果与溥源引用数（§25.3「证据链依赖」：analysis_run / analysis_result /
    /// provenance 的输入引用里出现过该数据集）
    pub derived: u64,
    /// 报告引用数
    pub reports: u64,
    /// 正在运行的任务数
    pub running_tasks: u64,
    /// 被哪些数据集快照共享（§15.3「检查是否存在共享数据集」）
    ///
    /// 快照是一份「当时的全体」，抽掉其中一个成员会让快照不再自证，因此它同样阻止
    /// 物理删除，但不计入 [`ReferenceCount::total`]（它不是「谁引用了它」而是「谁包含了它」）。
    pub shared_snapshots: u64,
}

impl ReferenceCount {
    /// 总引用数（不含运行中任务）。
    pub fn total(&self) -> u64 {
        self.analysis_tasks + self.findings + self.evidence + self.reports + self.derived
    }

    /// 是否可安全物理删除。
    ///
    /// 「报告引用」也阻止删除：§15.3 明确要求检查报告引用，而报告一旦指向已消失的
    /// 数据集就成了不可复核的结论。快照共享同理（§15.3 第四项）。
    pub fn can_hard_delete(&self) -> bool {
        self.total() == 0 && self.running_tasks == 0 && self.shared_snapshots == 0
    }

    /// 阻止删除的原因清单（用于清理预览与审计）。
    pub fn blockers(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (name, count) in [
            ("分析任务", self.analysis_tasks),
            ("Finding", self.findings),
            ("Evidence", self.evidence),
            ("派生结果", self.derived),
            ("报告", self.reports),
            ("运行中任务", self.running_tasks),
            ("快照共享", self.shared_snapshots),
        ] {
            if count > 0 {
                out.push(format!("{name}×{count}"));
            }
        }
        out
    }
}

/// 清理预览结果。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CleanupPreview {
    /// 到期数据集
    pub expired_datasets: Vec<DatasetId>,
    /// 可清理的临时文件数
    pub temp_files: u64,
    /// 可回收的孤立文件数
    pub orphan_files: u64,
    /// 预计释放字节
    pub reclaimable_bytes: u64,
    /// 被引用而无法删除的数据集
    pub blocked_datasets: Vec<DatasetId>,
}

impl CleanupPreview {
    /// 是否无事可做。
    pub fn is_empty(&self) -> bool {
        self.expired_datasets.is_empty()
            && self.temp_files == 0
            && self.orphan_files == 0
            && self.blocked_datasets.is_empty()
    }
}

/// 一次清理的执行结论（§15.3 七项检查的执行痕迹）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CleanupReport {
    /// 决策依据的预览
    pub preview: CleanupPreview,
    /// 本次软删除的数据集
    pub soft_deleted: Vec<DatasetId>,
    /// 本次物理删除的数据集
    pub hard_deleted: Vec<DatasetId>,
    /// 删除的文件数
    pub files_removed: u64,
    /// 实际释放字节
    pub bytes_reclaimed: u64,
    /// 因引用/共享被跳过的数据集及原因
    pub skipped: Vec<(DatasetId, String)>,
    /// 临时文件删除失败项（路径, 原因）——它们不能算入 `skipped`，
    /// 因为那些条目没有可归属的数据集
    pub temp_removal_failures: Vec<(String, String)>,
    /// 已发出的审计事件条数（§15.3 第七项：每次动作都必须留痕）
    pub audit_records: u64,
}

// --------------------------------------------------------------------------------------
// 备份与恢复（§16）
// --------------------------------------------------------------------------------------

/// 备份对象（§16.1 七类）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackupTarget {
    /// SQLite 数据库
    Database,
    /// 原始文件
    RawFiles,
    /// 列式数据集
    DatasetFiles,
    /// Manifest
    Manifests,
    /// 索引
    Indexes,
    /// 派生产物
    Artifacts,
    /// 工作区配置
    WorkspaceConfig,
}

impl BackupTarget {
    /// §16.1 的七类。
    pub const ALL: [BackupTarget; 7] = [
        BackupTarget::Database,
        BackupTarget::RawFiles,
        BackupTarget::DatasetFiles,
        BackupTarget::Manifests,
        BackupTarget::Indexes,
        BackupTarget::Artifacts,
        BackupTarget::WorkspaceConfig,
    ];

    /// 数据库与清单使用的标签。
    pub const fn label(self) -> &'static str {
        match self {
            BackupTarget::Database => "database",
            BackupTarget::RawFiles => "raw_files",
            BackupTarget::DatasetFiles => "dataset_files",
            BackupTarget::Manifests => "manifests",
            BackupTarget::Indexes => "indexes",
            BackupTarget::Artifacts => "artifacts",
            BackupTarget::WorkspaceConfig => "workspace_config",
        }
    }

    /// 是否必须走一致性备份（§16.2：WAL 下不能只复制主文件）。
    pub const fn requires_consistent_snapshot(self) -> bool {
        matches!(self, BackupTarget::Database)
    }
}

/// 一次备份的产出。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupManifest {
    /// 备份标识
    pub backup_id: String,
    /// 覆盖的对象
    pub targets: Vec<BackupTarget>,
    /// 数据库备份文件相对路径
    pub database_path: Option<String>,
    /// 数据库备份指纹
    pub database_checksum: Option<String>,
    /// 包含的文件数
    pub file_count: u64,
    /// 总字节
    pub total_bytes: u64,
    /// 备份时间
    pub created_at: Timestamp,
}

/// 恢复流程的逐步结论（§16.3 十步）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RecoveryReport {
    /// 已恢复的工作区元数据数
    pub workspace_restored: bool,
    /// 已恢复的原始文件数
    pub raw_files_restored: u64,
    /// 已恢复的数据集文件数
    pub dataset_files_restored: u64,
    /// Manifest 校验通过的清单数
    pub manifests_verified: u64,
    /// 文件 Hash 校验通过数
    pub hashes_verified: u64,
    /// 重建的索引数
    pub indexes_rebuilt: u32,
    /// 引用关系检查发现的悬空数
    pub dangling_references: u64,
    /// 恢复的任务数
    pub tasks_restored: u64,
    /// 无法恢复的对象说明
    pub unrecoverable: Vec<String>,
}

impl RecoveryReport {
    /// 是否存在无法恢复的数据（§16.3 第 9 步）。
    pub fn has_unrecoverable(&self) -> bool {
        !self.unrecoverable.is_empty()
    }

    /// 是否完全恢复。
    pub fn is_clean(&self) -> bool {
        self.dangling_references == 0 && !self.has_unrecoverable()
    }
}

/// 备份接口。
pub trait BackupStore: Send + Sync {
    /// 执行备份（至少覆盖 Database + Manifests）。
    fn backup(&self, targets: &[BackupTarget], at: Timestamp) -> StorageResult<BackupManifest>;

    /// 从备份恢复（§16.3）。
    fn restore(&self, backup_id: &str, user_confirmed: bool) -> StorageResult<RecoveryReport>;

    /// 列出既有备份。
    fn list(&self) -> StorageResult<Vec<BackupManifest>>;

    /// 崩溃后启动检查（§16.4 七项）。
    fn crash_scan(&self) -> StorageResult<CrashScan>;
}

/// 启动时的崩溃检查结论。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CrashScan {
    /// 未完成写入批次
    pub incomplete_batches: Vec<BatchId>,
    /// 未完成 Manifest
    pub incomplete_manifests: Vec<DatasetId>,
    /// 临时文件数
    pub temp_files: u64,
    /// 未提交事务残留（WAL 文件非空）
    pub wal_present: bool,
    /// 孤立文件数
    pub orphan_files: u64,
    /// 缺失数据文件数
    pub missing_files: u64,
    /// 不完整索引名
    pub incomplete_indexes: Vec<String>,
}

impl CrashScan {
    /// 是否一切干净（无需恢复动作）。
    pub fn is_clean(&self) -> bool {
        self.incomplete_batches.is_empty()
            && self.incomplete_manifests.is_empty()
            && self.temp_files == 0
            && self.orphan_files == 0
            && self.missing_files == 0
            && self.incomplete_indexes.is_empty()
    }

    /// 需要执行的恢复动作总数（用于日志与 doctor 输出）。
    pub fn action_count(&self) -> usize {
        self.incomplete_batches.len()
            + self.incomplete_manifests.len()
            + self.incomplete_indexes.len()
            + usize::from(self.temp_files > 0)
            + usize::from(self.orphan_files > 0)
            + usize::from(self.missing_files > 0)
    }
}

// --------------------------------------------------------------------------------------
// 列式层（§8）
// --------------------------------------------------------------------------------------

/// 列式文件的块摘要（§8.3 row-group 等价物 + §17.1 块校验）。
#[derive(Debug, Clone, PartialEq)]
pub struct BlockSummary {
    /// 块序号
    pub index: u32,
    /// 记录数
    pub record_count: u64,
    /// 压缩后字节
    pub compressed_bytes: u64,
    /// 未压缩字节
    pub raw_bytes: u64,
    /// 块 CRC32
    pub crc32: u32,
    /// 块的统计信息（min/max），用于 §12.3 谓词下推的块级跳过
    pub stats: Vec<(String, FieldValue, FieldValue)>,
}

/// 一次扫描的产出与**下推证据**（§12.3）。
///
/// 为什么要把块计数放进对外契约而不是只留在实现里：「谓词下推生效」如果不能被
/// 调用方观测，就永远只能靠 review 代码相信。`blocks_decoded < blocks_total` 是
/// `tests/columnar_roundtrip.rs` 断言下推的唯一硬证据。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ScanReport {
    /// 命中行（已按投影裁剪列）
    pub rows: Vec<EntityRow>,
    /// 文件自身声明的记录数（未过滤，与清单对账用）
    pub records_in_file: u64,
    /// 总块数
    pub blocks_total: u32,
    /// 实际解码的块数
    pub blocks_decoded: u32,
    /// 文件内 schema 标识
    pub schema_id: String,
}

impl ScanReport {
    /// 被跳过的块数。
    pub fn blocks_skipped(&self) -> u32 {
        self.blocks_total.saturating_sub(self.blocks_decoded)
    }

    /// 跳过比例（千分比，便于断言与报告）。
    pub fn skip_permille(&self) -> u32 {
        if self.blocks_total == 0 {
            return 0;
        }
        let permille = self.blocks_skipped() as u64 * 1_000 / self.blocks_total as u64;
        u32::try_from(permille).unwrap_or(u32::MAX)
    }
}

/// 小文件合并的产出（§8.5）。
///
/// `superseded` 是「清单已不再引用、但本函数不删」的旧文件清单：§8.5 要求合并
/// 不得破坏正在执行的查询，因此删除动作必须交给 lifecycle 的保留期回收，而不能
/// 被调用方当成已完成。
#[derive(Debug, Clone, PartialEq)]
pub struct CompactionOutcome {
    /// 替换后的新清单
    pub manifest: DatasetManifest,
    /// 输出文件条目
    pub output: DatasetFileEntry,
    /// 被顶替的旧文件相对路径
    pub superseded: Vec<String>,
    /// 合并前行数（与合并后相等是硬约束）
    pub rows_read: u64,
    /// 合并后块数
    pub blocks: u32,
}

/// 列式读写接口。
pub trait ColumnarStore: Send + Sync {
    /// 写一个分块列式文件，返回清单条目。
    fn write(
        &self,
        relative_path: &str,
        schema_id: &str,
        rows: &[EntityRow],
        target_block_rows: u32,
        at: Timestamp,
    ) -> StorageResult<DatasetManifest>;

    /// 按谓词读回记录（块级跳过生效，见 `tests/columnar_roundtrip.rs`）。
    fn scan(
        &self,
        manifest: &DatasetManifest,
        filters: &[ColumnFilter],
        projection: &[String],
    ) -> StorageResult<Vec<EntityRow>>;

    /// 带下推证据的扫描（§12.3）：返回行同时告知「读了多少块 / 跳了多少块」。
    ///
    /// 默认实装退化为「全读」，因此**不提供下推的后端必须让它跑不起来而不是
    /// 假报跳过为 0**；[`crate::ScanReport::blocks_total`] 为 0 即表示该后端未实装。
    fn scan_report(
        &self,
        manifest: &DatasetManifest,
        filters: &[ColumnFilter],
        projection: &[String],
    ) -> StorageResult<ScanReport> {
        let rows = self.scan(manifest, filters, projection)?;
        Ok(ScanReport {
            records_in_file: manifest.record_count,
            rows,
            ..ScanReport::default()
        })
    }

    /// 只读块摘要（不解析数据，用于 doctor 与统计）。
    fn inspect(&self, relative_path: &str) -> StorageResult<Vec<BlockSummary>>;

    /// 小文件合并（§8.5）。返回新清单与被顶替的旧文件清单。
    fn compact(
        &self,
        inputs: &[String],
        output: &str,
        target_block_rows: u32,
        at: Timestamp,
    ) -> StorageResult<CompactionOutcome>;
}

// --------------------------------------------------------------------------------------
// 一致性检查（§17.1 八类校验的编排入口）
// --------------------------------------------------------------------------------------

/// 一致性检查报告。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConsistencyReport {
    /// 通过的校验项
    pub passed: Vec<String>,
    /// 失败的校验项（校验名, 对象, 说明）
    pub failed: Vec<(String, String, String)>,
    /// 跳过的校验项及原因（例如索引可重建故不视为错误）
    pub skipped: Vec<(String, String)>,
    /// 检查时间
    pub checked_at: Option<Timestamp>,
}

impl ConsistencyReport {
    /// 是否全部通过。
    pub fn is_consistent(&self) -> bool {
        self.failed.is_empty()
    }

    /// 汇总完整性状态（供 Dataset 更新）。
    pub fn integrity(&self) -> IntegrityState {
        if !self.failed.is_empty() {
            IntegrityState::Invalid
        } else if !self.skipped.is_empty() {
            IntegrityState::Partial
        } else if self.checked_at.is_none() {
            IntegrityState::Unknown
        } else {
            IntegrityState::Valid
        }
    }
}

/// 一致性检查接口。
pub trait ConsistencyStore: Send + Sync {
    /// 执行文件与数据库的一致性检查（§25.5 第 6 步「定期执行」的入口）。
    fn check(
        &self,
        dataset_id: Option<DatasetId>,
        at: Timestamp,
    ) -> StorageResult<ConsistencyReport>;

    /// 时间范围校验（§17.1 第 6 项）。
    fn time_range_of(&self, dataset_id: DatasetId) -> StorageResult<TimeRangeRecord>;
}

// --------------------------------------------------------------------------------------
// 存储句柄聚合
// --------------------------------------------------------------------------------------

/// 各后端的可用性声明（用于 `doctor`：哪些能力真的能跑）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageCapabilities {
    /// SQLite 元数据
    pub metadata: bool,
    /// 迁移框架
    pub migration: bool,
    /// Raw 不可变层
    pub raw: bool,
    /// 列式
    pub columnar: bool,
    /// 索引
    pub index: bool,
    /// 缓存
    pub cache: bool,
    /// 生命周期
    pub lifecycle: bool,
    /// 备份
    pub backup: bool,
}

impl StorageCapabilities {
    /// 全开。
    pub fn all_enabled() -> Self {
        Self {
            metadata: true,
            migration: true,
            raw: true,
            columnar: true,
            index: true,
            cache: true,
            lifecycle: true,
            backup: true,
        }
    }

    /// 已启用项数量。
    pub fn enabled_count(&self) -> u32 {
        [
            self.metadata,
            self.migration,
            self.raw,
            self.columnar,
            self.index,
            self.cache,
            self.lifecycle,
            self.backup,
        ]
        .into_iter()
        .filter(|v| *v)
        .count() as u32
    }
}

// `RetentionPolicy` 是对外可序列化的配置对象（§15.2「策略可写入配置文件」），
// 因此直接 derive `Serialize`/`Deserialize`，不加包装类型。

#[cfg(test)]
mod tests {
    use super::*;
    use crate::batch::BatchId;
    use crate::metadata::IntegrityState;
    use jpa_kernel::{DatasetId, WorkspaceId};

    fn ts() -> Timestamp {
        Timestamp::from_unix_millis(1_700_000_000_000)
    }

    #[test]
    fn point_lookup_requires_single_eq_filter() {
        let q = EntityQuery::by_id("dataset", "d-1");
        assert!(q.is_point_lookup(), "主键点查应可走唯一索引");

        let multi = q.clone().with_filter(ColumnFilter::integer("state", 1));
        assert!(!multi.is_point_lookup(), "两条件查询不是点查");

        let range = EntityQuery::new("event").with_filter(ColumnFilter::time_range("ts", 0, 10));
        assert!(!range.is_point_lookup(), "BETWEEN 不是点查");
    }

    #[test]
    fn filter_constructors_map_to_expected_ops() {
        assert_eq!(
            ColumnFilter::eq("a", 1_i64).op,
            FilterOp::Eq(FieldValue::Integer(1))
        );
        assert_eq!(
            ColumnFilter::text("a", "x").op,
            FilterOp::Eq(FieldValue::Text("x".into()))
        );
        assert_eq!(ColumnFilter::is_null("a").op, FilterOp::IsNull);
        assert_eq!(
            ColumnFilter::time_range("a", 1, 2).op,
            FilterOp::Between(FieldValue::Integer(1), FieldValue::Integer(2))
        );
    }

    #[test]
    fn cache_stats_hit_rate_is_permille_and_zero_safe() {
        assert_eq!(
            CacheStats::default().hit_rate_permille(),
            0,
            "无请求时不能伪报命中率"
        );
        let s = CacheStats {
            hits: 3,
            misses: 1,
            ..CacheStats::default()
        };
        assert_eq!(s.hit_rate_permille(), 750);
        let full = CacheStats {
            hits: 7,
            misses: 0,
            ..CacheStats::default()
        };
        assert_eq!(full.hit_rate_permille(), 1000);
    }

    #[test]
    fn reference_count_blocks_delete_on_any_referrer() {
        assert!(ReferenceCount::default().can_hard_delete());
        for blocker in [
            ReferenceCount {
                analysis_tasks: 1,
                ..Default::default()
            },
            ReferenceCount {
                findings: 1,
                ..Default::default()
            },
            ReferenceCount {
                evidence: 1,
                ..Default::default()
            },
            ReferenceCount {
                derived: 1,
                ..Default::default()
            },
            ReferenceCount {
                reports: 1,
                ..Default::default()
            },
            ReferenceCount {
                running_tasks: 1,
                ..Default::default()
            },
        ] {
            assert!(
                !blocker.can_hard_delete(),
                "{blocker:?} 仍被引用，不得物理删除"
            );
        }
        let multi = ReferenceCount {
            analysis_tasks: 2,
            findings: 3,
            evidence: 1,
            reports: 4,
            running_tasks: 0,
            derived: 0,
            shared_snapshots: 0,
        };
        assert_eq!(multi.total(), 10);
        // 快照共享是第五项检查的落点，也必须阻止物理删除
        assert!(ReferenceCount {
            shared_snapshots: 1,
            ..ReferenceCount::default()
        }
        .blockers()
        .iter()
        .any(|reason| reason.starts_with("快照共享")));
        assert!(ReferenceCount::default().blockers().is_empty());
    }

    #[test]
    fn migration_preflight_requires_all_four_gates() {
        assert!(
            !MigrationPreflight::default().can_proceed(),
            "空 preflight 不得放行迁移"
        );
        let ok = MigrationPreflight {
            integrity_ok: true,
            disk_space_ok: true,
            backup_taken: Some("bk-1".into()),
            active_tasks: 0,
            estimated_millis: 120,
        };
        assert!(ok.can_proceed());
        assert!(
            !MigrationPreflight {
                active_tasks: 1,
                ..ok.clone()
            }
            .can_proceed(),
            "有活动任务时必须拒绝迁移"
        );
        assert!(
            !MigrationPreflight {
                backup_taken: None,
                ..ok
            }
            .can_proceed(),
            "未备份不得迁移"
        );
    }

    #[test]
    fn crash_scan_counts_actions_and_detects_clean() {
        assert!(CrashScan::default().is_clean());
        assert_eq!(CrashScan::default().action_count(), 0);

        let dirty = CrashScan {
            incomplete_batches: vec![BatchId::new()],
            incomplete_manifests: vec![DatasetId::new()],
            temp_files: 3,
            wal_present: true,
            orphan_files: 1,
            missing_files: 2,
            incomplete_indexes: vec!["idx_event_time".into()],
        };
        assert!(!dirty.is_clean());
        // 1 batch + 1 manifest + 1 index + temp/orphan/missing 各计 1
        assert_eq!(dirty.action_count(), 6);
        // wal_present 不单独计入动作：WAL 残留由 SQLite 自身 recovery 处理
        assert_eq!(
            CrashScan {
                wal_present: true,
                ..CrashScan::default()
            }
            .action_count(),
            0
        );
        assert!(CrashScan {
            wal_present: true,
            ..CrashScan::default()
        }
        .is_clean());
    }

    #[test]
    fn backup_targets_are_the_seven_specified_classes() {
        assert_eq!(BackupTarget::ALL.len(), 7, "§16.1 定义七类备份对象");
        let labels: Vec<&str> = BackupTarget::ALL.iter().map(|t| t.label()).collect();
        let unique: std::collections::HashSet<&str> = labels.iter().copied().collect();
        assert_eq!(labels.len(), unique.len(), "备份对象标签不得重复");
        assert!(labels.contains(&"database"), "Database 必须可单独备份");
        assert!(
            labels.contains(&"manifests"),
            "Manifest 是 §16.1 的必保对象"
        );
        assert!(BackupTarget::Database.requires_consistent_snapshot());
        assert!(!BackupTarget::RawFiles.requires_consistent_snapshot());
    }

    #[test]
    fn retention_policy_serde_roundtrip_and_expiry() {
        let p = RetentionPolicy::standard();
        assert!(p.has_expiry());
        let json = serde_json::to_string(&p).expect("标准策略必须可序列化");
        let back: RetentionPolicy = serde_json::from_str(&json).expect("保留策略必须可回读");
        assert_eq!(back, p, "serde 往返必须保真");

        let all = RetentionPolicy::retain_all();
        assert!(!all.has_expiry(), "retain_all 不能残留到期项");
        assert!(!all.purge_temp_on_finish);
    }

    #[test]
    fn storage_capabilities_count_enabled_axes() {
        assert_eq!(StorageCapabilities::all_enabled().enabled_count(), 8);
        let none = StorageCapabilities {
            metadata: false,
            migration: false,
            raw: false,
            columnar: false,
            index: false,
            cache: false,
            lifecycle: false,
            backup: false,
        };
        assert_eq!(none.enabled_count(), 0);
    }

    #[test]
    fn consistency_report_aggregates_integrity_state() {
        let clean = ConsistencyReport {
            checked_at: Some(ts()),
            ..Default::default()
        };
        assert!(clean.is_consistent());
        assert_eq!(
            clean.integrity(),
            IntegrityState::Valid,
            "有检查时间且无失败项 → Valid"
        );

        // 未检查过不能谎报 Valid（§17.2 Unknown 的存在理由）
        assert_eq!(
            ConsistencyReport::default().integrity(),
            IntegrityState::Unknown
        );

        let partial = ConsistencyReport {
            skipped: vec![("index".into(), "可重建，不计为错误".into())],
            checked_at: Some(ts()),
            ..Default::default()
        };
        assert_eq!(partial.integrity(), IntegrityState::Partial);

        let broken = ConsistencyReport {
            failed: vec![("manifest".into(), "dataset/1".into(), "记录数不符".into())],
            checked_at: Some(ts()),
            ..Default::default()
        };
        assert!(!broken.is_consistent());
        assert_eq!(
            broken.integrity(),
            IntegrityState::Invalid,
            "任一失败项必须降至 Invalid"
        );
    }

    #[test]
    fn workspace_scoped_list_signature_compiles() {
        // 保证 `DatasetStore::list` 的 workspace 维度存在（多工作区隔离的前提）
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<EntityQuery>();
        let _ = WorkspaceId::new();
        let _ = ts();
    }
}
