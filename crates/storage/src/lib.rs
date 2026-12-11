//! `jpa-storage` —— 数据基础设施层（JPA-07-005）。
//!
//! ## 对外形状：只有 core trait
//!
//! §20.3 第一条「业务层仅依赖 Storage Core」在本 crate 里是**结构性**成立的：
//!
//! - `traits` 模块是唯一对外暴露的能力面（`MetadataStore` / `DatasetStore` /
//!   `BatchStore` / `RawStore` / `IndexStore` / `CacheStore` / `LifecycleStore` /
//!   `BackupStore` / `ColumnarStore` / `ConsistencyStore`）；
//! - 全部后端实现（`sqlite` / `raw` / `columnar` / `index` / `cache` / `lifecycle`）
//!   都是**私有模块**，其中的 `rusqlite::Connection` 等类型不会出现在任何 `pub`
//!   签名里，因此业务层在类型系统的层面就无法拿到连接去拼 SQL；
//! - 对外只以 [`Storage`] 不透明句柄聚合各能力（见 `handle` 模块）。
//!
//! ## 五层存储（§4.1）
//!
//! ```text
//! Raw 不可变层  ── 解析 ──▶ 列式数据层 ── 汇总 ──▶ SQLite 元数据层
//!      │                        │                      │
//!      └── 指纹/权限位 ─────────┴── Manifest（提交点）─┴── 索引/缓存
//! ```
//!
//! Raw 层的不可覆盖性由 §4.2 六条要求约束，实装在 `raw` 模块并在
//! `tests/raw_immutable.rs` 里以「导入前后 checksum 相同 / 覆写被拒 / 只读权限位 /
//! 重复导入产生新版本」四组证据固定。
//!
//! ## 一致性模型
//!
//! SQLite 与文件之间**没有**统一事务（§11.5 原文），因此本 crate 不把「原子写」
//! 当作既有能力，而是要求所有写入走「批次登记 → 临时文件 → 原子发布 → Manifest
//! → 数据库提交」的可判定中间态，见 `BatchRecord` 与 `DatasetManifest`。崩溃后任何中间态
//! 都有确定的恢复动作，见 [`BatchRecovery`]。

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![warn(missing_debug_implementations)]
#![warn(clippy::needless_pass_by_value)]

mod batch;
mod cache;
pub(crate) mod columnar;
mod dataset;
mod error;
mod handle;
mod hash;
mod index;
mod layout;
mod lifecycle;
mod manifest;
mod metadata;
mod raw;
mod sqlite;
mod traits;

pub use handle::Storage;
pub use layout::{
    is_dataset_category, is_raw_category, WorkspaceLayout, DATASET_CATEGORY_DIRS, RAW_CATEGORY_DIRS,
};
pub use lifecycle::recovery::{CrashRecovery, RecoveryAction, RecoveryOutcome};
pub use sqlite::connection::{OpenOptions, SyncMode};
// 任务终态清单必须对外可见：`jpa-task` 的 `TaskState::is_terminal()` 与本 crate 的
// 迁移守卫靠这份清单对齐，而依赖方向禁止 `storage → task`（JPA-09-003 §5.3），
// 因此守护断言只能写在同时依赖两者的 `data-access` 测试里。
// `declared_columns` 同为对外能力：上层（`EntityStore`）要在写库前自检提升列名
// 是否存在于 schema，避免把 `no such column` 留给用户的「导入」按钮去发现。
pub use sqlite::migration::{declared_columns, TERMINAL_TASK_STATUSES};
// P8 Stage 3（**D-258**）：v2 的增量目录对外可见，是为了让跨进程的升级用例
// （`tests/migration.rs`）能按同一份事实造出「v1 旧库」——如果测试自己重写
// 一份表名/列名清单，目录改了它仍会绿，而用户库会静默缺表。
pub use sqlite::migration::{V2_ADDED_COLUMNS, V2_NEW_TABLES, V3_NEW_TABLES};

pub use raw::artifact::{mode_of, set_read_only, RawArtifact, READONLY_MODE, WRITABLE_MODE};
pub use raw::checksum::{CheckOutcome, ChecksumVerifier};
pub use raw::fingerprint::Fingerprint;

pub use batch::{BatchId, BatchRecord, BatchRecovery, BatchState, IdempotencyKey};
pub use cache::{cache_key, global_key};
pub use dataset::{DatasetRecord, DatasetSnapshot, DatasetState, DatasetType};
pub use error::{
    expect_ok, IntegrityTarget, StorageError, StorageFailure, StorageResult,
    SUPPORTED_SCHEMA_VERSION,
};
pub use lifecycle::archive::{ArchiveSidecar, ArchiveVerify, SIDECAR_SUFFIX};
pub use lifecycle::cleanup::{CleanupAudit, CleanupAuditEvent, NullAudit, RecordingAudit};
pub use lifecycle::retention::{ExpiryDecision, LifecycleStage, PolicyKey, DAY_MILLIS};
pub use manifest::{
    DatasetFileEntry, DatasetFileKind, DatasetManifest, ManifestIssue, ManifestVerdict,
};
pub use metadata::{EntityRow, FieldValue, IntegrityState, TimeRangeRecord, COMMON_FIELDS};
pub use traits::{
    BackupManifest, BackupStore, BackupTarget, BatchStore, BlockSummary, CacheKind, CacheStats,
    CacheStore, CleanupPreview, CleanupReport, ColumnFilter, ColumnarStore, CompactionOutcome,
    ConsistencyReport, ConsistencyStore, CrashScan, DatasetStore, EntityQuery, FilterOp,
    IndexEntry, IndexHealth, IndexStore, LifecycleStore, MetadataStore, MigrationPreflight,
    MigrationReport, RawRegistration, RawStore, RecoveryReport, ReferenceCount, RetentionPolicy,
    ScanReport, SchemaStore, SortSpec, StorageCapabilities, WriteTx,
};
