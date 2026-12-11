//! `jpa-query` —— 统一查询服务 / 数据质量框架 / 关联基础设施（WP-P2-011~013）。
//!
//! ## 本 crate 在架构里的位置
//!
//! JPA-09-003 §4.3 给 `jpa-query` 定了七项职责（统一查询、跨源关联、质量评估、
//! 查询限制、结果投影、取消、下推编排），但**没有**给模块命名清单。因此本 crate 的
//! 模块划分按 WP 边界自拟，差异登记在 `docs/reports` 的 WP-P2 验收 README 里：
//!
//! | 模块 | 承载 | 规范锚点 |
//! | --- | --- | --- |
//! | [`limits`] | 六项资源限制、预算核算、并发额度、取消令牌 | JPA-07-005 §12.5 |
//! | [`request`] | 十一类查询、六类下推、目标表目录、请求校验 | JPA-07-005 §12.2/§12.3/§12.4 |
//! | [`reader`] | 统一读取接口与可中途停止的记录流 | JPA-07-005 §12.1 |
//! | [`service`] | 查询编排：预算 × 分页 × 下推 × 回溯定位 | JPA-07-005 §12 全节 |
//! | [`quality`] | 九维度 / 十一类问题 / 七字段评估的运行框架 | JPA-02-012 §21 |
//! | [`correlation`] | 四类关联 × 六类类型 × 十一项元数据 + 因果闸门 | JPA-02-011 §15 |
//! | [`timeline`] | JFR 事件时间线（排序 / 过滤 / 分组 / 时间窗 / chunk 边界） | WP-P3-005 |
//!
//! ## 三条刻意不做的东西
//!
//! 1. **不自己算分页**。分页三分的实现在 `jpa-data-access`，本层只选形态并把预算
//!    扣在它身上。两处各写一份 `OFFSET` 计算迟早分叉，而分叉的表现是「翻页时
//!    偶发漏行」——最难查的那类 bug。
//! 2. **不重定义领域模型**。九维度、十一类问题、七字段评估、十一项关联元数据都在
//!    `jpa-domain`（WP-P2-004/006 已实装并有守护测试），本层提供的是**运行框架**：
//!    评估怎么产生、怎么落 `data_quality`、怎么与查询结果合成。
//! 3. **不碰数据库连接**。只经 `jpa-storage` 暴露的 core trait 取数
//!    （JPA-07-001 §5.3「业务层仅依赖 Storage Core」）。
//!
//! 依赖方向受架构守护测试约束（`crates/application/tests/architecture_guard.rs`）：
//! `query → storage / data-access / domain / kernel`，**禁止** `query → app-*`。

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![warn(missing_debug_implementations)]

pub mod correlation;
pub mod limits;
pub mod quality;
pub mod reader;
pub mod request;
pub mod service;
pub mod timeline;

pub use correlation::{
    check_preconditions, confidence_ceiling, CausalClaim, CausalRejection, ClassBuckets,
    CorrelationDraft, CorrelationError, CorrelationGate, CorrelationOrigin, CorrelationService,
    EvidenceKinds, GateOutcome, GateRejection, MetadataAudit, MetadataFieldState,
    OverlapObservation, PreconditionReport, Side, TemporalVerdict, ELEVEN_METADATA_FIELDS,
    FOUR_CLASSES,
};
pub use limits::{
    sample_memory, Budget, BudgetUsage, CancelToken, ConcurrencyBudget, LimitAudit, LimitHit,
    LimitKind, MemoryCheck, MemoryReading, Permit, QueryLimits, QueryStatus, UnenforcedLimit,
    DEFAULT_MAX_CONCURRENCY, DEFAULT_MAX_DURATION_MS, DEFAULT_MAX_MEMORY_BYTES,
    DEFAULT_MAX_RECORDS, DEFAULT_MAX_SCANNED_BYTES,
};
pub use quality::{QualityFinding, QualityFramework, QualityScaffold, UnionIssue};
pub use reader::{
    DataReader, DatasetReadMetadata, FoundRecord, LookupRequest, RecordStream, ScanBatch,
    ScanRequest, StorageReader, ROWID,
};
pub use request::{
    op_text, CompiledQuery, Predicate, PredicateKind, PushdownEntry, QueryError, QueryKind,
    QueryRequest, TargetSchema, TimeSemantics,
};
pub use service::{PushdownEvidence, QueryOutcome, QueryService, ResultLocator, ScanOutcome};
/// 窗口越界判定的毫秒截断容差（与 `TimelineOutcome::window_edge_rounding` 配对使用）。
pub use timeline::EPOCH_TRUNCATION_TOLERANCE_MS;
pub use timeline::{
    ChunkWindow, SourceChannel, TimelineBucket, TimelineGroup, TimelineOrder, TimelineOutcome,
    TimelinePoint, TimelineQuery, ViolationSide, WindowViolation,
};
