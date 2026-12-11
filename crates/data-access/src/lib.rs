//! `jpa-data-access` —— 数据访问层（JPA-07-005 §10、§13；WP-P2-010）。
//!
//! 定位：**`storage` 提供能力，`data-access` 提供面向领域对象的 Repository**。
//! 二者的分工不是风格问题而是约束问题——`JPA-09-003` §4.3 把 `storage` 与
//! `data-access` 列为两个 crate，且架构守护禁止 `data-access → app-*`：
//!
//! - `jpa-storage` 只知道「表 + 行 + 批次 + 清单」，不知道 `JvmInstance` 是什么；
//! - 本 crate 负责 `domain` 对象 ↔ `EntityRow` 的双向映射、分页封装、索引管理与
//!   事务边界，使 `application` 层拿到的是一等公民的领域仓储而不是通用行接口；
//! - `crates/task` 的 P1 最小 SQLite 持久化在本层迁移到正式 `storage`，
//!   原 4 个持久化测试保留为回归（计划 §8 WP-P2-010 明确要求）。
//!
//! ## 模块划分（对应 §4.3.2 六项职责）
//!
//! | 模块 | 职责 |
//! | --- | --- |
//! | `dataset_repository` | Repository 实现：Dataset 七态、版本、快照、可查询性判定（§13） |
//! | `entity_store` | 领域对象 ↔ `EntityRow` 的双向映射：提升列 + 完整 JSON + 读回对账（§10.1，WP-P2-001~006 的落库通道） |
//! | `session_repository` | 数据访问适配：导入会话 / 解析会话 / 原始记录定位（§4.2、§19、DoD-2） |
//! | `task_repository` | `crates/task` 的 P1 最小 SQLite 实现迁到正式 storage（回归保留） |
//! | `pagination` | 分页三形态 OFFSET / KEYSET / STREAMING（§12.4） |
//! | `index_admin` | 索引管理：清单、体检、重建、删除闸门（§10、§10.5） |
//! | `transaction` | 数据库事务实现：UnitOfWork 攒批与原子提交（§11.3/§11.4） |
//! | `import_pipeline` | 真实数据导入管线：`ParseSink` 的写库实装 + 五步入库编排（§10，DoD-1/2/3） |
//! | `import_transaction` | §11.5 跨存储一致性的两阶段登记与中间态恢复 |
//! | `columnar_export` | 事件表 → 分块列式 part 的按需导出与逐行对账（ADR-004 D1/N3、§4.3 关键约束「SQLite 不承担高频原始事件唯一存储」） |
//! | `lifecycle_service` | 保留、软删除优先、归档、备份恢复与崩溃恢复编排（§15、§16） |
//!
//! 「查询执行」落在 `jpa-query`（计划 §9），本层只提供取数原语——把查询优化
//! 写进数据访问层会让 `query → data-access` 的禁边变成事实上的双向依赖。

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![warn(missing_debug_implementations)]

pub mod columnar_export;
pub mod dataset_repository;
pub mod entity_store;
pub mod import_pipeline;
pub mod import_transaction;
pub mod index_admin;
pub mod lifecycle_service;
pub mod pagination;
pub mod session_repository;
pub mod task_repository;
pub mod transaction;

pub use columnar_export::{
    merged_path, part_path, ColumnarExporter, ExportOutcome, ExportPlan, MultisetDigest,
    Reconciliation, DEFAULT_BLOCK_ROWS, DEFAULT_READ_BATCH, DEFAULT_ROWS_PER_PART, SCHEMA_ID,
    SOURCE_TABLE,
};
pub use dataset_repository::{DatasetRepository, Queryability};
pub use entity_store::gc_log::{
    normalize as normalize_gc_log, planned_gc_categories, GcLogContext, NormalizedGc,
};
pub use entity_store::jfr::{
    category_of, derived_event_id, normalize, planned_categories, stored_event, JfrContext,
    NormalizedJfr, MAPPING_VERSION, NORMALIZED_KEY, STRUCTURAL_EVENTS, UNSUPPORTED_CODE,
};
pub use entity_store::{EntityMapping, EntityStore, UnsupportedRecord};
// 导入管线的公开签名里带着这三个类型（`ImportOutcome::format`、
// `import_into(.., Option<ParseOptions>, ..)`）。不重新导出的话，任何调用方都只能
// 自己再依赖 `jpa-data-format` 才能名字可达——那等于把依赖选择权强行外溢。
// 本层不重新定义它们，仅作为访问层的对外门面（JPA-09-003 §4.3.2）。
pub use import_pipeline::{
    quality_issue_dimension, quality_issue_of, Carrier, ImportOutcome, ImportPipeline, SinkSummary,
    StorageSink, LINE_IMAGE_LIMIT_BYTES,
};
pub use import_transaction::{BeginOutcome, ImportTransaction, PendingBatch, RecoveryPlanner};
pub use index_admin::{IndexAdmin, IndexHealthReport};
pub use jpa_data_format::{DataFormat, ParseOptions, ParserRegistry};
pub use lifecycle_service::{DeleteGate, DeleteOutcome, LifecycleService};
pub use pagination::{
    KeysetCursor, PageMode, PageOutcome, Paginator, RowStream, DEFAULT_BATCH_ROWS,
};
pub use session_repository::{
    ImportSession, ParsingSession, ParsingStatus, RecordLocation, SessionRepository,
};
#[cfg(feature = "sqlite")]
pub use task_repository::import_legacy_tasks;
pub use task_repository::{LegacyImport, StorageTaskRepository};
pub use transaction::{Operation, UnitOfWork};
