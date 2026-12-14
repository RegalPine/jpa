//! JPA 领域实体（JPA-09-003 §4.1.2；JPA-02-001~012 本体规范）。
//!
//! P2 首轮按 WP-P2-001~006 充实，覆盖六类对象族：
//!
//! | WP | 主题 | 模块 |
//! |---|---|---|
//! | WP-P2-001 | 十二类身份对象（JPA-02-001 §5.1、JPA-02-002） | [`application`]、[`jvm`]、[`process`]、[`environment`]、[`capability`] |
//! | WP-P2-002 | 线程 / 类 / 方法（JPA-02-006、JPA-02-007） | [`thread`]、[`class`]、[`method`] |
//! | WP-P2-003 | 统一事件与时间语义（JPA-02-011、JPA-02-012 §15、ADR-002） | [`event`]、[`temporal`] |
//! | WP-P2-004 | Profile 会话 / 采样 / 栈（JPA-02-003） | [`profile`] |
//! | WP-P2-005 | Trace / Span（JPA-02-008） | [`trace`] |
//! | WP-P2-006 | 发现 / 证据 / 溯源 / 质量 / 关联（JPA-02-010、JPA-02-012 §21/§24、JPA-02-011 §15） | [`finding`]、[`quality`]、[`relation`] |
//!
//! P5 首轮增建两类内存对象族（本体口径 JPA-02-004/02-005，分析口径
//! JPA-04-004/04-005/04-006）：
//!
//! | WP | 主题 | 模块 |
//! |---|---|---|
//! | WP-P5-001~005 | 内存空间 / 对象实例与身份 / 引用 / GC Root 与可达性 / 支配与保留量 / Heap Dump（JPA-02-004 §4~§10、JPA-04-004 §4~§6、JPA-04-005 §2） | [`memory`] |
//! | WP-P5-006 | GC 事件 / 周期 / 阶段 / 停顿 / 堆状态（JPA-02-005、JPA-04-006 §4~§6） | [`gc`] |
//!
//! P7 Stage 2 增建两类在线侧对象族（只建模型，不放采集逻辑——计划 §Stage 2 原文）：
//!
//! | WP | 主题 | 模块 |
//! |---|---|---|
//! | WP-P7-005/007 | 指标定义 / 指标点 / 序列 / 聚合 / 保留声明（JPA-02-012 §8.2~§8.6、§16.5、§20.1~§20.5、§24.5/§24.6、§27.1） | [`metric`] |
//! | WP-P7-011/012 | 诊断任务 / 计划 / 业务态 / 影响评估 / 三段引用（JPA-05-001 §7.1~§7.6、§8.1） | [`diagnostic`] |
//! | WP-P7-002 | 支持度投影 `SupportGrade` + §16.4 七态标签（JPA-ADR-008） | [`capability`] |
//!
//! ## 硬约束
//!
//! 1. **只建模型与契约，不实现分析算法**（JPA-09-002 §4.3）。本 Crate 内不得出现
//!    启发式判定、阈值比较、异常检测或根因推理逻辑；允许的表达形式只有：
//!    构造校验（不变量）、枚举全集（`ALL`）、身份等价、序列化契约。
//! 2. **依赖约束**（JPA-09-003 §5.3）：`domain` 只能依赖 `kernel`，禁止依赖
//!    `rusqlite` / `egui` / `clap` 等存储层或表现层实现，也禁止反向依赖 `app-*`。
//!    该约束由 `crates/application/tests/architecture_guard.rs` 以依赖图守护。
//! 3. **类型体系**（JPA-02-012 §24.10）：优先领域类型而非无语义字符串；外部 ID 用独立
//!    映射类型；不允许未知值默认转成零；所有枚举支持未知/扩展值。
//! 4. **身份口径**沿用 ADR-003：`(host_id, pid, process_start_time, pid_namespace)` +
//!    UUIDv7，能力沿用七态（见 [`capability`]）。
//! 5. **复杂对象版本化序列化**：每个顶层对象都带 [`schema_version`] 字段，
//!    由 `tests/serde_contract.rs` 逐类断言存在且往返无损。

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub use jpa_kernel as kernel;

pub mod agent;
pub mod anomaly;
pub mod application;
pub mod capability;
pub mod class;
pub mod diagnostic;
pub mod environment;
pub mod event;
pub mod finding;
pub mod fingerprint;
pub mod gc;
pub mod ids;
pub mod jvm;
pub mod jvm_identity;
pub mod lock;
pub mod memory;
pub mod method;
pub mod metric;
pub mod process;
pub mod profile;
pub mod quality;
pub mod relation;
pub mod root_cause;
pub mod temporal;
pub mod thread;
pub mod trace;

/// 领域模型的序列化契约版本（JPA-02-012 §24.10 第 5 条）。
///
/// 与 `crate::VERSION`（产品版本）解耦：只有在字段增删或语义变化时才递增，
/// 使得 P2 之后导入的旧数据集仍可按本版本判定可读性。
pub const SCHEMA_VERSION: &str = "1.0.0";

/// 新建对象时写入的 `schema_version` 取值。
///
/// 领域层不做迁移（迁移属存储层 WP-P2-007），只提供「本层产出的是哪个版本」这一事实。
pub fn schema_version() -> kernel::VersionInfo {
    kernel::VersionInfo::new(kernel::VersionComponent::Schema, SCHEMA_VERSION)
}

/// 校验一个已存在的 `schema_version` 是否可被本模型读取。
///
/// 判据只有一条主版本兼容性（JPA-02-012 §24.10 不要求领域层处理跨大版本迁移，
/// 跨大版本的读侧策略由 `storage` 的迁移框架负责），因此不含任何启发式。
pub fn is_readable(version: &kernel::VersionInfo) -> bool {
    match version.major() {
        Some(major) => major == 1,
        // 未解析出主版本号时不判定为可读：宁可让调用方显式处理，也不默认放行。
        None => false,
    }
}

/// 常用类型的预导入。
pub mod prelude {
    pub use super::{
        application::{Application, Deployment, DeploymentUnit},
        capability::{
            CapabilityEntry, CapabilityKind, CapabilityProbeSource, CapabilityProfile,
            CapabilityProfileRow, CapabilityReportLabel, CapabilityState, SupportGrade,
            UnavailableReason,
        },
        class::{Class, ClassLoader},
        diagnostic::{
            AuditRef, AuthorizationRef, CancelReason, DiagnosticPhase, DiagnosticPlan,
            DiagnosticStep, DiagnosticTask, DiagnosticType, ImpactSeverity, ResourceBudget,
            SecurityContextRef, StopConditions, TargetImpact,
        },
        environment::{EnvironmentSnapshot, Host, RuntimeEnvironment},
        event::{EventCategory, UnifiedEvent},
        finding::{Evidence, Finding, ProvenanceExt},
        gc::{
            CollectionTarget, CollectorFamily, CycleLinkBasis, DuplicateOrigin, GarbageCollector,
            GcAffectedScope, GcApplicationConcurrency, GcCause, GcCauseInfo, GcConcurrencyInfo,
            GcCycle, GcCycleStatus, GcCycleType, GcDedupDecision, GcEvent, GcEventType,
            GcExecutionMode, GcParallelism, GcPause, GcPauseType, GcPhase, GcPhaseType,
            GcRawPreservation, GcReclamationResult, GcRequester, GcStandardizedField, GcTrigger,
            GenerationKind, HeapState, PauseDuration, ReclaimedBytesBasis,
        },
        is_readable,
        jvm::JvmInstance,
        lock::{
            CollectionCompleteness, ContentionType, DeadlockCandidate, DeadlockGrade, DeadlockType,
            EvidenceRef, Lock, LockContention, LockEvent, LockEventKind, LockEventSource, LockType,
            SelfReportConsistency, WaitEdge, WaitForGraph, WaitGraphNode, WaitGraphNodeKind,
            WaitHopEvidence, WaitTimeCaliber,
        },
        memory::{
            DominanceRelation, GcRoot, GcRootKind, GraphReferenceType, Heap, HeapGraphSnapshot,
            HeapObject, HeapSnapshot, MemorySpace, ObjectIdentity, ObjectKind, ObjectReference,
            Reachability, ReachabilityPolicy, ReferenceKind, ReferenceStrength, RetainedSet,
            SizeAccounting, SizeMetric, SnapshotMatch,
        },
        method::Method,
        metric::{
            AggregationType, AggregationWindow, AggregationWindowKind, DecimalValue,
            DistributionValue, HistogramBucket, HistogramValue, MetricAggregation,
            MetricDefinition, MetricPoint, MetricScope, MetricSemanticType, MetricSeries,
            MetricType, MetricUnit, MetricUnitDimension, MetricValue, MetricValueType,
            QuantileValue, RetentionClass, RetentionPolicy, SamplingMethod, ScalarColumnSlot,
        },
        process::{Process, ProcessIdentity},
        profile::{Frame, ProfileSession, Sample, SampleWeight as Weight, Stack},
        quality::{AbsentReason, Presence, QualityDimension, QualityIssue},
        relation::{CorrelationMetadata, CorrelationType, EntityRef, EntityType},
        schema_version,
        temporal::{ClockMetadata, EventTimeline, TimeUncertainty},
        thread::Thread,
        trace::{Span, Trace},
        SCHEMA_VERSION,
    };
    pub use jpa_kernel::prelude::*;
}
