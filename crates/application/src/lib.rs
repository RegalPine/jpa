//! Application Service 层（JPA-09-003 §4.2.1、JPA-09-002 WP-P1-011）。
//!
//! CLI 与 Desktop 共用同一套 UseCase，产品入口只做输入输出适配（DoD1）。
//! 依赖禁令（JPA-09-003 §4.2.1/§5.3）：本 Crate 不得依赖 `clap` 与 `eframe`，
//! 由 `tests/architecture_guard.rs` 通过依赖图守护。

#![forbid(unsafe_code)]
#![warn(missing_docs)]

/// 综合报告装订用例（**M5**，`jpa report generate` 的组合根）：只读**已落盘产物**
/// （JSON 走 M3 时间轴与 M2 嗅探取数，Markdown 走正文装订），不重跑分析。
/// 取数必须落本层——`jpa-report` 是纯渲染层，开不了文件。
pub mod composite_service;
pub mod config;
/// CPU 分析用例（WP-P4-004~008 出口，计划 §Stage 6.1）：取数 → 分析 → 火焰图 → 定性。
///
/// 与 `import_service` 同层同范式：判定全在这里，`app-cli` / `app-desktop` 只做输入
/// 输出适配（DoD1），因此两个入口不可能对同一个数据集给出不同的热点数字。
pub mod cpu_service;
/// P8 异常检测与根因分析的组合根（P8 计划 §Stage 7）：`analysis-anomaly` 与
/// `analysis-root-cause` 依入口文档 **C2** 互不可见，两个引擎的串接、落库与
/// 验证计划的 **O5** 闸门只能落在本层。入口层只调本服务，不直接 `use` 两个分析 crate。
pub mod diagnosis_service;
/// 在线诊断组合根（P7 计划 §Stage 9.1c）：把 Stage 7 的八要素安全闸门
/// [`jpa_diagnostics::SafetyGate`] 与 `jpa diagnose` 六命令接在一起。入口层只调本服务、
/// 不直接 `use jpa_diagnostics`；未授权 / 超预算一律非零退出码 + 审计引用 ID（默认拒绝）。
pub mod diagnostic_service;
pub mod dto;
/// GC 分析用例（WP-P5-010/011，P5 计划 §Stage 7.1）：接受 `Vec<GcEvent>` 入参，
/// 分臂出指标与效率 + 跨域关联因果免责。与 `memory_service` 同层，
/// CLI / Desktop 两入口不可能对同一事件集给出不同数字。
pub mod gc_service;
pub mod import_service;
/// 锁分析用例（WP-P6-004~006，P6 计划 §Stage 6.2）：与 [`thread_service`] 共用同一份
/// [`DumpBundle`]，因此 `jpa thread deadlock` 与 `jpa lock graph` 不可能给出两张不同的
/// 等待图；竞争段按 JPA-04-007 §9.1 四口径分组输出，跨口径不求和。
pub mod lock_service;
/// 内存分析用例（WP-P5-005~009，P5 计划 §Stage 7.1）：接 HPROF 文件→
/// `graph::build_compact` → dominator/hotspot/leak 一线到底。只出 `LeakCandidate`，
/// 不出「内存泄漏」结论（Stage 5.3 硬纪律）。
pub mod memory_service;
/// 在线监控组合根（P7 计划 §Stage 9.2，`memory_service` 同构）：`jvm list|capabilities|describe`
/// 走 collector-attach，`monitor sample|watch|series` 走 collector-jmx。跨采集包的串接
/// 只能落这一层（采集五兄弟互不可见），入口层不直接 `use` collector。
pub mod monitor_service;
// 交付物渲染（计划 §6.2 / P4）：把报告 DTO 排成 JSON / Markdown / HTML / PDF。
// C10 / **D-338**（P9 Stage 8）：原先的 `pub mod report;` 已拆出为独立 crate
// `jpa-report`（`crates/report/`）。这里不再开一个同名子模块，只在下面
// `pub use jpa_report::{…}` 保留旧的根路径（`jpa_application::GcReport`）；
// 入口 crate 改为直接依 `jpa-report`（计划 §Stage 8「app-cli/desktop/agent-core
// 改 import」），渲染层的真出口只有一个。
pub mod service;
/// 症状嗅探的取数层（**M2**，痛点 12）：把 `jpa report memory|thread|lock` 的已分析
/// JSON 折成中性观测面喂给 `jpa_analysis_root_cause::symptom_sniffer`。
/// 规则表与阈值不在本层——向上引 `jpa-report` 的 DTO 会被架构守护判红。
pub mod symptom_service;
pub mod telemetry;
/// 线程分析用例（WP-P6-001~003 + 补交 WP-P3-010/011，P6 计划 §Stage 6.2）：
/// Thread Dump 文本 → 领域线程/锁实体 → 归一事件 → 等待图 → 死锁候选，
/// 一次读取同时出「生命周期 / 虚拟线程 / 线程池 / 死锁」四段产品视图。
pub mod thread_service;
/// 跨快照时间轴聚合用例（**M3**，`jpa report timeline` 的组合根）：只读
/// 已分析 JSON（不重跑分析）、折逐份读数与走势、定退出码。JSON 读取必须落在
/// 本层——`jpa-report` 只依 kernel/domain/analysis-memory，开不了文件。
pub mod timeline_service;
/// 调用链分析用例（WP-P6-007~012，P6 计划 §Stage 6.2）：OTLP 文件经
/// `jpa_data_format::otel` 解到归一层，再映射成领域 Span 跑「树 / 异步上下文 /
/// 逻辑调用 / 关键路径 / 跨域关联」五件。时间重叠不建边、不伪造父链两条护栏
/// 直接进产品字段。
pub mod trace_service;
/// 离线升级包（JPA-07-010 §12.4 八项 + §12.3 六项前置校验；WP-P9-012，入口文档 **C9**）。
///
/// 只出**结论**不出安装动作：§12.1 把更新服务的职责划在「检查 / 取信息 / 验清单 /
/// 给说明」，而 §12.3 明写「不得仅凭下载成功就执行安装」。
pub mod upgrade;

pub use jpa_kernel as kernel;

// P8 入口层的取值词汇表（**C2** 的配套）：`jpa anomaly` / `jpa rootcause` /
// `jpa report *` 只从本 crate 根拿这些名字，不 `use jpa_analysis_*` 也不 `use jpa_domain`。
// 守护用例 `only_the_application_layer_wires_detection_into_root_cause` 只约束「同时
// 依赖两个分析 crate 的包」，因此递名字是合法的、递判定才违法——下面全是不含逻辑的
// 再导出，与 [`diagnosis_service::DetectOptions`] / [`diagnosis_service::AnalyzeOptions`]
// 的字段类型逐一对应（少递一个，入口层就只能自己 import，那一环就断了）。
pub use jpa_analysis_anomaly::{domains::Domain, model::MetricUnit, normalizer::Aggregation};
// **M4 跨项目化**：单例规则的入口类型同样只递名字（同上纪律）——`app-cli` 不依
// 靠 `jpa-analysis-memory`，它需要 `UserSingletonRule` 装 options、需要 `RuleSource`
// 区分来源，两者都从本层递出去。
pub use jpa_analysis_memory::singleton::{RuleSource, UserSingletonRule};
pub use jpa_analysis_root_cause::{
    context::{AnalysisConstraints, SymptomClass, TargetScope},
    verification::{VerificationMethod, VerificationPlan},
};
pub use jpa_domain::{
    relation::{EntityRef, EntityType},
    root_cause::EvidenceRelationKind,
    temporal::ComparableState,
};
pub use jpa_kernel::{IndeterminateReason, QualityState};

pub use composite_service::{CompositeOutcome, CompositeService, GenerateOptions};
pub use config::{
    layer_candidates_from_env as config_sources, AgentConfig, AnalysisConfig, CollectionConfig,
    DegradationPolicy, DiagnosticsBudget, DiskBudget, JvmConnectionConfig, LogConfig, MemoryBudget,
    PipelineBudget, SecurityConfig, StorageConfig, Strictness, SystemConfig,
};
pub use config::{
    load as load_config, load_for_data_dir as load_config_for_data_dir,
    load_from as load_config_from, load_with_env, migrate as migrate_config, AppConfig,
    BudgetConfig, ConfigLayer, ConfigProblem, ConfigSources, DowngradeRecord, LayerRecord,
    LoadedConfig, QueueConfig, RuntimeConfig, SetOutcome, ValidationKind, ENVIRONMENT_BINDINGS,
    MIN_SUPPORTED_VERSION, SCHEMA_VERSION, STRICTNESS_RULES, WRITABLE_KEYS,
};
pub use cpu_service::{
    infer_profile_type, parse_profile_type, parse_weight_unit, CpuAnalysisReport,
    CpuAnalyzeOptions, CpuService, DiffMode, ProfileQualityReport, DEFAULT_CANVAS_WIDTH_PX,
    DEFAULT_TOP,
};
pub use diagnostic_service::{
    DiagnoseOptions, DiagnoseReport, DiagnosticOperation, DiagnosticService,
};
// P8 Stage 7/8：编排层产物与两个报告节的全部对外面（CLI 只从 crate 根取，
// 不 `use jpa_analysis_*`——那是守护 `only_the_application_layer_wires_detection_into_root_cause`
// 的成立前提）。
pub use diagnosis_service::{
    default_query_limits, parse_aggregation, parse_comparability, parse_domain, parse_entity_type,
    parse_indeterminate_reason, parse_metric_unit, parse_quality_state, parse_relation_kind,
    parse_symptom_class, parse_target_scope, parse_verification_method, plan_missing_steps,
    plan_requires_approval, AnalysisReport, AnalyzeOptions, AnomalyExplanation, BaselineBoard,
    BaselineRow, DetectOptions, DetectReport, DiagnosisService, EvidenceLoad, GateState,
    GraphFacts, HypothesisLine, PlanLine, SignalBinding, SignalSlot, ThresholdPolicy,
};
pub use dto::{
    AppVersion, CheckStatus, DoctorCheck, DoctorReport, ParityCounters, ScenarioSummary,
    SnapshotDto, TaskDto, TransitionDto,
};
pub use gc_service::{GcAnalysisReport, GcAnalyzeOptions, GcService};
pub use import_service::{
    dataset_type_for, DatasetReport, DatasetRow, ImportReceipt, ImportRequest, ImportService,
    InspectReport, IntegrityProbe, SessionSummary, Traceability,
};
pub use jpa_report::{
    AnomalyReport, CpuReport, DiagnosticReport, GcReport, LockReport, MemoryReport, MonitorReport,
    ReportFormat, RootCauseReport, ThreadReport, TimelineReportRenderer, TraceReport,
};
pub use lock_service::{
    HotspotRow, LockAnalysisReport, LockAnalyzeOptions, LockContentionSummary, LockGraphSummary,
    LockService, LockViewRow,
};
pub use memory_service::{
    admitted_policy_labels, looks_like_hprof, parse_policy_label, parse_singleton_rules,
    GraphSummary, MemoryAnalysisReport, MemoryAnalyzeOptions, MemoryService, ParseSummary,
    ReferencePathSummary,
};
pub use monitor_service::{
    JvmCapabilityReport, JvmDescribeReport, JvmDivergenceRow, JvmInventoryReport, JvmTargetRow,
    MonitorSampleReport, MonitorSeriesReport, MonitorService, MonitorSource, MonitorWatchReport,
    SourceHit, MONITOR_DISCLAIMERS,
};
pub use service::{ApplicationService, ServiceOptions, TaskEvent};
pub use telemetry::{
    component_directives, emit as emit_log_line, init as init_telemetry, init_report,
    preview as preview_logging, redact, CorrelationId, LogField, LogFields, LogInitReport,
    LogStatus, LogWriter, RotationMode, TelemetryGuard, TraceNamespace, WriterStats, MAX_VALUE_LEN,
};
pub use thread_service::{
    disclaimers as thread_disclaimers, CycleSummary, DeadlockSummary, DumpSourceSummary,
    LifecycleSummary, PoolRow, PoolSummary, ThreadAnalysisReport, ThreadAnalyzeOptions,
    ThreadService, TransitionSummary,
};
pub use timeline_service::{TimelineOptions, TimelineService};
pub use trace_service::{
    TraceAnalysisReport, TraceAnalyzeOptions, TraceAsyncSummary, TraceLinkSummary,
    TraceLogicalSummary, TracePathSummary, TraceService, TraceSourceSummary, TraceTreeSummary,
};
pub use upgrade::{
    build_manifest, checksum_index, migration_spec, role_of, supported_schema_version,
    PackageError, PackageFile, PackageProblem, PackageReadiness, PackageRole, SignatureProvenance,
    SigningState, UpgradeManifest, UpgradePackage, CHECKSUM_INDEX_NAME, EIGHT_PACKAGE_ITEMS,
    HASH_ALGORITHM, MANIFEST_FILE_NAME, MANIFEST_SCHEMA_VERSION, MIN_GUIDE_BYTES,
    SIGNING_UNSUPPORTED, SIGNING_UNSUPPORTED_CONTROL, SIGNING_UNSUPPORTED_REASON,
};
