//! 诊断上下文与问题特征识别（JPA-04-012 §4 诊断上下文模型、§5 问题特征识别）。
//!
//! ## 本模块只做「投影 + 定级」，不建第二份环境事实
//!
//! §4.4 的十一项环境上下文与 §4.5 的七项负载上下文，在 JPA 里**已经**有归属：
//! [`jpa_domain::environment`] 的 `EnvironmentSnapshot` / `RuntimeEnvironment` / `Host` /
//! `Container` / `JavaEnvironment` / `RuntimeConfiguration` 与
//! [`jpa_domain::application`] 的 `Application` / `Deployment`。因此 [`DiagnosticContext`]
//! 存的是这些结构的**引用摘要 + 环境指纹**（[`EnvironmentFingerprint`] 本身就是它们的
//! 确定性规范化投影，见入口文档 **C3/D-258**），而不是把十一个字段再抄一遍 ——
//! 抄一遍就会有「快照更新了、上下文还是旧的」这类第二套事实。
//!
//! ## §4.2 的目标范围与 `EntityType` 不是一套清单（入口文档 **D-269**）
//!
//! §4.2 要求六种诊断对象：`JVM Instance` / `Application` / `Service` /
//! `Service Instance` / `Endpoint` / `Trace Group`。而 `JPA-02-001 §24.1` 的实体类型
//! 是 18 项，**没有** `Service` / `ServiceInstance` / `Endpoint` / `TraceGroup`
//! （只有 `Application` / `Deployment` / `JvmInstance` / `Trace` / …）。
//! 这里不新增 `EntityType` 取值（那会动 `tests/enum_cardinality.rs` 锁定的 18/19 基数，
//! 属于跨阶段协议变更），改为在 [`TargetScope::kind`] 上给出 §4.2 的六类标签，
//! 由调用方说明「Service 维度当前由 `Application` + `Deployment` 组合表达」。
//! 代价写在 [`TargetScope::expansion_warning`] 里，报告必须引用它，不得外推
//! （R-82）。

use serde::{Deserialize, Serialize};

use jpa_domain::fingerprint::{EnvironmentFingerprint, WorkloadFingerprint};
use jpa_domain::relation::{EntityRef, EntityType};
use jpa_domain::root_cause::{ContextCompleteness, DiagnosticSession};
use jpa_domain::temporal::{BoundaryType, ObservationWindow};
use jpa_kernel::{QualityState, Timestamp};

use crate::error::{DiagnosticError, DiagnosticResult};

/// §4.2 的六类诊断对象（**逐字**）。
///
/// 这是「诊断目标的角色」而不是「实体的类型」：同一个 `EntityRef` 在不同会话里可以
/// 扮演不同角色（一份 `Deployment` 既可以是 Application 的部署，也可以是 Service 的替身）。
/// 因此本枚举不与 [`EntityType`] 合并， [`TargetScope::entity_type`] 给出单向投影。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TargetScope {
    /// 单个 JVM 实例。
    JvmInstance,
    /// 应用（跨实例）。
    Application,
    /// 服务（`EntityType` 无对应项，见模块头 D-269）。
    Service,
    /// 服务实例（同上）。
    ServiceInstance,
    /// 端点（同上）。
    Endpoint,
    /// 调用链分组（同上）。
    TraceGroup,
}

impl TargetScope {
    /// §4.2 六类。
    pub const ALL: [TargetScope; 6] = [
        TargetScope::JvmInstance,
        TargetScope::Application,
        TargetScope::Service,
        TargetScope::ServiceInstance,
        TargetScope::Endpoint,
        TargetScope::TraceGroup,
    ];

    /// 落库字面值（`diagnostic_session.target_scope` 列）。
    pub const fn label(self) -> &'static str {
        match self {
            TargetScope::JvmInstance => "JVM_INSTANCE",
            TargetScope::Application => "APPLICATION",
            TargetScope::Service => "SERVICE",
            TargetScope::ServiceInstance => "SERVICE_INSTANCE",
            TargetScope::Endpoint => "ENDPOINT",
            TargetScope::TraceGroup => "TRACE_GROUP",
        }
    }

    /// 投影到既有实体类型（单向）。
    pub const fn entity_type(self) -> EntityType {
        match self {
            TargetScope::JvmInstance => EntityType::JvmInstance,
            TargetScope::Application => EntityType::Application,
            // 四个无对应项的目标退到「最不离谱」的既有类型：Service 类退到
            // Application（同生命周期），TraceGroup 退到 Trace。退化方向是显式的，
            // 并且 `expansion_warning()` 会说明身份校验因此不可达。
            TargetScope::Service | TargetScope::ServiceInstance | TargetScope::Endpoint => {
                EntityType::Application
            }
            TargetScope::TraceGroup => EntityType::Trace,
        }
    }

    /// 该角色是否存在 `EntityType` 对应项（决定身份校验强度）。
    pub const fn has_native_entity(self) -> bool {
        matches!(self, TargetScope::JvmInstance | TargetScope::Application)
    }

    /// 退化说明（`has_native_entity()` 为假时必须进报告的 Limitations 段）。
    pub const fn expansion_warning(self) -> Option<&'static str> {
        match self {
            TargetScope::Service => Some("SERVICE scope is projected onto APPLICATION: entity type has no SERVICE (§4.2 vs JPA-02-001 §24.1, D-269)"),
            TargetScope::ServiceInstance => Some("SERVICE_INSTANCE scope is projected onto APPLICATION: entity type has no SERVICE_INSTANCE (§4.2, D-269)"),
            TargetScope::Endpoint => Some("ENDPOINT scope is projected onto APPLICATION: endpoint-level identity is not tracked, so §4.4 identity checks are application-wide (D-269)"),
            TargetScope::TraceGroup => Some("TRACE_GROUP scope is projected onto TRACE: a group of traces is not a first-class identity, so conclusions cannot be re-used across groups without re-verification (R-82)"),
            TargetScope::JvmInstance | TargetScope::Application => None,
        }
    }
}

/// §5.4 症状分类（**十项逐字**）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SymptomClass {
    /// 资源压力。
    ResourcePressure,
    /// 执行变慢。
    ExecutionSlowdown,
    /// 排队。
    Queueing,
    /// 竞争。
    Contention,
    /// 内存保留。
    MemoryRetention,
    /// GC 压力。
    GcPressure,
    /// 依赖延迟。
    DependencyLatency,
    /// JVM 内部停顿。
    JvmInternalDelay,
    /// 吞吐下降。
    ThroughputDegradation,
    /// 错误传播。
    ErrorPropagation,
}

impl SymptomClass {
    /// §5.4 十项。
    pub const ALL: [SymptomClass; 10] = [
        SymptomClass::ResourcePressure,
        SymptomClass::ExecutionSlowdown,
        SymptomClass::Queueing,
        SymptomClass::Contention,
        SymptomClass::MemoryRetention,
        SymptomClass::GcPressure,
        SymptomClass::DependencyLatency,
        SymptomClass::JvmInternalDelay,
        SymptomClass::ThroughputDegradation,
        SymptomClass::ErrorPropagation,
    ];

    /// 落库字面值（`diagnostic_session.symptom_class` 列，§21.1）。
    pub const fn label(self) -> &'static str {
        match self {
            SymptomClass::ResourcePressure => "RESOURCE_PRESSURE",
            SymptomClass::ExecutionSlowdown => "EXECUTION_SLOWDOWN",
            SymptomClass::Queueing => "QUEUEING",
            SymptomClass::Contention => "CONTENTION",
            SymptomClass::MemoryRetention => "MEMORY_RETENTION",
            SymptomClass::GcPressure => "GC_PRESSURE",
            SymptomClass::DependencyLatency => "DEPENDENCY_LATENCY",
            SymptomClass::JvmInternalDelay => "JVM_INTERNAL_DELAY",
            SymptomClass::ThroughputDegradation => "THROUGHPUT_DEGRADATION",
            SymptomClass::ErrorPropagation => "ERROR_PROPAGATION",
        }
    }
}

/// §5.2 问题特征（十项，逐项对应规范代码块）。
///
/// §5.1 是本模块的定位边界：「确定当前问题的可观测表现，**而不是直接确定根因**」。
/// 因此这里没有任何 `Hypothesis*` 类型 —— 从症状跳到假设的推理发生在
/// [`crate::hypothesis`]，并且必须经过 [`crate::evidence`] 的证据关联才能进结论。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProblemCharacteristic {
    /// 1/10 症状类型。
    pub symptom: SymptomClass,
    /// 2/10 受影响范围。
    pub affected_scope: Vec<EntityRef>,
    /// 3/10 起始时刻（`None` = 未观测到，不得默认成窗口起点）。
    pub start_time: Option<Timestamp>,
    /// 4/10 持续时长（毫秒）。
    pub duration_ms: Option<i64>,
    /// 5/10 幅度（无量纲，配合 [`magnitude_basis`] 才有意义）。
    pub magnitude: Option<f64>,
    /// 6/10 幅度口径（避免 `magnitude=0.5` 被读成 50% 或 0.5ms）。
    pub magnitude_basis: Option<String>,
    /// 7/10 频次（次/分钟）。
    pub frequency_per_minute: Option<f64>,
    /// 8/10 与负载的关系（`None` 表示「未观测到相关性」，**不等于**「无关」）。
    pub workload_relation: Option<WorkloadRelation>,
    /// 9/10 性能影响。
    pub performance_impact: Option<String>,
    /// 10/10 资源影响。
    pub resource_impact: Option<String>,
    /// 置信度（复用 `kernel::QualityState` 上限，不自造 0~1）。
    pub confidence: QualityState,
}

/// §5.2 第 7 项「Workload Relation」的三种可枚举关系。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum WorkloadRelation {
    /// 随负载同步变化（支持「负载驱动」假设）。
    TracksLoad,
    /// 负载不变而症状变化（削弱负载解释，支持配置/部署/代码变化解释）。
    IndependentOfLoad,
    /// 反向：负载下降而症状加重（典型的泄漏/碎片形态）。
    InverseToLoad,
}

impl ProblemCharacteristic {
    /// §5.2 字段清单。
    pub const FIELD_NAMES: [&'static str; 10] = [
        "symptom",
        "affected_scope",
        "start_time",
        "duration_ms",
        "magnitude",
        "frequency",
        "workload_relation",
        "performance_impact",
        "resource_impact",
        "confidence",
    ];

    /// 已填项数（进 [`DiagnosticContext::completeness`] 的分母外统计）。
    pub fn stated_dimensions(&self) -> usize {
        let mut n = 1; // symptom 是必填
        n += usize::from(!self.affected_scope.is_empty());
        n += usize::from(self.start_time.is_some());
        n += usize::from(self.duration_ms.is_some());
        n += usize::from(self.magnitude.is_some());
        n += usize::from(self.frequency_per_minute.is_some());
        n += usize::from(self.workload_relation.is_some());
        n += usize::from(self.performance_impact.is_some());
        n += usize::from(self.resource_impact.is_some());
        n += usize::from(self.confidence != QualityState::Unknown);
        n
    }

    /// 幅度是否可复核（§5.2 的 `Magnitude` 无口径即不可复核，R-75 的注水入口之一）。
    pub fn magnitude_is_reportable(&self) -> bool {
        match (self.magnitude, self.magnitude_basis.as_deref()) {
            (Some(value), Some(basis)) => value.is_finite() && !basis.trim().is_empty(),
            _ => false,
        }
    }
}

/// 时间范围维度（§4.3 八项，逐项）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeRangeContext {
    /// 1/8 问题起点。
    pub problem_start: Option<Timestamp>,
    /// 2/8 问题终点。
    pub problem_end: Option<Timestamp>,
    /// 3/8 基线时间范围。
    pub baseline: Option<ObservationWindow>,
    /// 4/8 观测时间范围。
    pub observation: Option<ObservationWindow>,
    /// 5/8 事件时刻。
    pub event_time: Option<Timestamp>,
    /// 6/8 入库时刻（§4.3 第 6 项，与事件时刻分列以支撑 §8.4 的偏差分析）。
    pub ingestion_time: Option<Timestamp>,
    /// 7/8 时钟源标识（`None` ⇒ §8.4 的跨源比较不可用）。
    pub clock_source: Option<String>,
    /// 8/8 时间不确定度（毫秒）。
    pub uncertainty_ms: Option<i64>,
}

impl TimeRangeContext {
    /// §4.3 八项清单。
    pub const FIELD_NAMES: [&'static str; 8] = [
        "problem_start",
        "problem_end",
        "baseline",
        "observation",
        "event_time",
        "ingestion_time",
        "clock_source",
        "uncertainty_ms",
    ];

    /// 已填项数。
    pub fn stated_count(&self) -> usize {
        [
            self.problem_start.is_some(),
            self.problem_end.is_some(),
            self.baseline.is_some(),
            self.observation.is_some(),
            self.event_time.is_some(),
            self.ingestion_time.is_some(),
            self.clock_source.is_some(),
            self.uncertainty_ms.is_some(),
        ]
        .iter()
        .filter(|stated| **stated)
        .count()
    }

    /// 本上下文的「诊断时间范围」（§19.1 第 4 节 Diagnostic Scope 与 §16.6 的
    /// `time_range` 共用它）：优先取观测窗口，没有时退回问题起止区间。
    ///
    /// 不新建一个 `window` 字段：§4.3 的八项里本来就把 baseline / observation /
    /// event / ingestion 分列，提前合并会丢信息（§8.4 的偏差分析依赖它们分列）。
    pub fn window(&self) -> ObservationWindow {
        if let Some(observation) = &self.observation {
            return observation.clone();
        }
        ObservationWindow::new(
            self.problem_start
                .clone()
                .unwrap_or(Timestamp::from_unix_millis(0)),
            self.problem_end
                .clone()
                .unwrap_or(Timestamp::from_unix_millis(0)),
            BoundaryType::ClosedClosed,
        )
    }

    /// 是否具备跨源时间比较的前提（§8.4：无时钟源即无先后结论）。
    pub fn supports_cross_source_ordering(&self) -> bool {
        self.clock_source.is_some() && self.uncertainty_ms.is_some()
    }
}

/// 诊断上下文（§4.1 十三项）。
///
/// §4.1 的 `Runtime Environment` / `Application Version` / `JVM Configuration` /
/// `Workload Context` 四项在这里是**指纹 + 质量标记**，不是字段副本（模块头依据）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiagnosticContext {
    /// 1/13 上下文标识。
    pub id: String,
    /// 2/13 所属诊断会话（domain 侧 [`jpa_domain::root_cause::DiagnosticSession`] 的 id）。
    pub session_id: String,
    /// 3/13 目标范围（§4.2）。
    pub target: EntityRef,
    /// 3/13 目标的诊断角色（§4.2 六类）。
    pub scope: TargetScope,
    /// 4/13 问题陈述。
    pub problem_statement: String,
    /// 5/13 时间范围（§4.3）。
    pub time: TimeRangeContext,
    /// 6/13 运行时环境指纹。
    pub environment: Option<EnvironmentFingerprint>,
    /// 7/13 应用版本。
    pub application_version: Option<String>,
    /// 8/13 JVM 配置摘要（关键参数 + 数量，非全量复制）。
    pub jvm_configuration: Option<JvmConfigurationSummary>,
    /// 9/13 负载上下文（§4.5）。
    pub workload: Option<WorkloadFingerprint>,
    /// 10/13 异常发现引用（`AnomalyCandidate` 的 id 清单；类型不在此处，
    /// 以免根因侧持有检测侧的私有结构，**C2**）。
    pub anomaly_refs: Vec<String>,
    /// 11/13 证据引用。
    pub evidence_refs: Vec<String>,
    /// 12/13 分析约束（§25.3 的预算 + 允许的验证方式）。
    pub constraints: AnalysisConstraints,
    /// 13/13 数据质量摘要。
    pub data_quality: QualityState,
}

/// §4.4 的 JVM 配置摘要（十一项环境上下文里「与根因相关且需可复核」的子集）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JvmConfigurationSummary {
    /// 垃圾收集器标识（§4.4 第 5 项）。
    pub garbage_collector: Option<String>,
    /// 堆配置（§4.4 第 6 项，人类可读原文如 `-Xmx256m`）。
    pub heap_configuration: Option<String>,
    /// CPU 容量（核数，§4.4 第 7 项）。
    pub cpu_capacity: Option<u32>,
    /// CPU 配额（§4.4 第 8 项；容器限额变化的判据，§9.5 混杂因素之一）。
    pub cpu_quota: Option<String>,
    /// 内存上限（§4.4 第 9 项）。
    pub memory_limit: Option<String>,
    /// JVM 参数条数（不复制全量参数，避免与 `RuntimeConfiguration` 形成两份事实）。
    pub argument_count: usize,
}

impl JvmConfigurationSummary {
    /// §4.4 缺失项清单（用于 §13 的 `Environment Unknown` 缺口）。
    pub fn missing_fields(&self) -> Vec<&'static str> {
        let mut missing = Vec::new();
        if self.garbage_collector.is_none() {
            missing.push("garbage_collector");
        }
        if self.heap_configuration.is_none() {
            missing.push("heap_configuration");
        }
        if self.cpu_capacity.is_none() {
            missing.push("cpu_capacity");
        }
        if self.cpu_quota.is_none() {
            missing.push("cpu_quota");
        }
        if self.memory_limit.is_none() {
            missing.push("memory_limit");
        }
        missing
    }
}

/// 分析约束（§4.1 第 12 项 + §25.3 资源预算六项，逐字）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnalysisConstraints {
    /// 1/6 最大持续时间（秒）。
    pub max_duration_seconds: u64,
    /// 2/6 最大数据量（字节）。
    pub max_data_bytes: u64,
    /// 3/6 最大内存（字节）。
    pub max_memory_bytes: u64,
    /// 4/6 最大 CPU（百分比，100 = 一核）。
    pub max_cpu_percent: u32,
    /// 5/6 最大并发采集数。
    pub max_concurrent_collections: u32,
    /// 6/6 最大验证次数。
    pub max_verification_rounds: u32,
    /// 是否只读（§25.1 默认只读；本 crate 无权关闭，见 [`crate::verification`]）。
    pub read_only: bool,
}

impl Default for AnalysisConstraints {
    /// 保守默认：5 分钟、64 MiB、256 MiB、50% CPU、并发 1、验证 1 轮、**只读**。
    ///
    /// 不提供 `..Default::default()` 的「无限制」选项：§25.3 是「每个会话必须设置」，
    /// 用 `usize::MAX` 表示不限制会让预算检查变成死代码。
    fn default() -> Self {
        AnalysisConstraints {
            max_duration_seconds: 300,
            max_data_bytes: 64 * 1024 * 1024,
            max_memory_bytes: 256 * 1024 * 1024,
            max_cpu_percent: 50,
            max_concurrent_collections: 1,
            max_verification_rounds: 1,
            read_only: true,
        }
    }
}

impl AnalysisConstraints {
    /// §25.3 六项预算清单（用例据此断言「无一项默认为 0/无限制」）。
    pub const BUDGET_FIELDS: [&'static str; 6] = [
        "max_duration_seconds",
        "max_data_bytes",
        "max_memory_bytes",
        "max_cpu_percent",
        "max_concurrent_collections",
        "max_verification_rounds",
    ];

    /// 任一预算为 0 即视为「未设置」⇒ §25.3 违规。
    pub fn budget_is_set(&self) -> bool {
        self.max_duration_seconds > 0
            && self.max_data_bytes > 0
            && self.max_memory_bytes > 0
            && self.max_cpu_percent > 0
            && self.max_concurrent_collections > 0
            && self.max_verification_rounds > 0
    }
}

impl DiagnosticContext {
    /// §4.1 字段清单（十三项）。
    pub const FIELD_NAMES: [&'static str; 13] = [
        "id",
        "session_id",
        "target",
        "problem_statement",
        "time_range",
        "runtime_environment",
        "application_version",
        "jvm_configuration",
        "workload_context",
        "anomaly_findings",
        "evidence_references",
        "analysis_constraints",
        "data_quality_summary",
    ];

    /// §4.6 上下文完整度（`INSUFFICIENT` 的判据是「目标身份 / 时间范围 / 环境」三必填
    /// 之一缺失，见 [`ContextCompleteness::from_missing_required`]）。
    pub fn completeness(&self) -> ContextCompleteness {
        let (missing, required_missing) = self.missing_counts();
        ContextCompleteness::from_missing_required(
            required_missing,
            missing,
            Self::FIELD_NAMES.len(),
        )
    }

    /// 逐项缺失计数：`(总缺失数, 必填缺失数)`。
    ///
    /// 这是全模块唯一的「缺了几项」出处：[`Self::completeness`] 与报告侧的
    /// 证据面覆盖率（[`crate::conclusion`] 的 `coverage`）共用它，避开两套计数。
    pub fn missing_counts(&self) -> (usize, usize) {
        let mut missing = 0usize;
        let mut required_missing = 0usize;
        if self.problem_statement.trim().is_empty() {
            missing += 1;
            required_missing += 1;
        }
        if self.time.problem_start.is_none() || self.time.problem_end.is_none() {
            missing += 1;
            required_missing += 1;
        }
        if self.time.baseline.is_none() {
            missing += 1;
        }
        if self.time.observation.is_none() {
            missing += 1;
            required_missing += 1;
        }
        if self.environment.is_none() {
            missing += 1;
            required_missing += 1;
        }
        if self.application_version.is_none() {
            missing += 1;
        }
        if self.jvm_configuration.is_none() {
            missing += 1;
        }
        if self.workload.is_none() {
            missing += 1;
        }
        if self.anomaly_refs.is_empty() {
            missing += 1;
        }
        if self.evidence_refs.is_empty() {
            missing += 1;
        }
        if self.data_quality == QualityState::Unknown {
            missing += 1;
        }
        if self.scope.expansion_warning().is_some() {
            // 角色退化算「部分缺失」而不是必填缺失：身份仍可查，只是粒度更粗。
            missing += 1;
        }
        (missing, required_missing)
    }

    /// 十三项里实际**有值**的项数（进结论的 `coverage.got`）。
    pub fn stated_field_count(&self) -> usize {
        Self::FIELD_NAMES.len() - self.missing_counts().0
    }

    /// 校验上下文可用性（§4.2 目标身份 + §4.3 时间合法性 + §25.3 预算）。
    pub fn validate(&self) -> DiagnosticResult<()> {
        if self.problem_statement.trim().is_empty() {
            return Err(DiagnosticError::InvalidContext);
        }
        // §23.1 的幂等性要求会话标识非空；空 id 会让「同一会话重复提交」无法识别。
        if self.id.trim().is_empty() || self.session_id.trim().is_empty() {
            return Err(DiagnosticError::InvalidContext);
        }
        if self.target.entity_id.trim().is_empty() {
            return Err(DiagnosticError::TargetIdentityMismatch);
        }
        if self.target.entity_type != self.scope.entity_type() {
            // 角色与实体类型不一致本身就是身份问题（把 Thread 当 JvmInstance 诊断，
            // 后续所有「同实例证据」的判定口径都错）。
            return Err(DiagnosticError::TargetIdentityMismatch);
        }
        if let Some(window) = &self.time.observation {
            if !window.is_valid() {
                return Err(DiagnosticError::IncompatibleTimeRange);
            }
        } else {
            return Err(DiagnosticError::InvalidContext);
        }
        if let Some(baseline) = &self.time.baseline {
            if !baseline.is_valid() {
                return Err(DiagnosticError::IncompatibleTimeRange);
            }
            // 基线窗口必须整体早于问题窗口，否则「回归」的比较方向不成立（§8.5）。
            // `Timestamp` 本身无 `Ord`（来路不同的时刻不可直接比），这里比的是
            // 归一后的 epoch 毫秒；任一側不可归一时保守地当作重叠拒绝。
            let observation = self.time.observation.as_ref().expect("上面已校验");
            let overlap = match (baseline.end.unix_millis(), observation.start.unix_millis()) {
                (Some(baseline_end), Some(observation_start)) => baseline_end >= observation_start,
                _ => true,
            };
            if overlap {
                return Err(DiagnosticError::IncompatibleTimeRange);
            }
        }
        if !self.constraints.budget_is_set() {
            return Err(DiagnosticError::ResourceBudgetExceeded);
        }
        Ok(())
    }

    /// 证据身份是否属于诊断目标（§4.4 末句「不能混合不同 JVM 实例的数据」）。
    ///
    /// 返回 `Err` 而不是 `bool`：调用方必须在「丢弃证据」与「中止会话」之间做选择，
    /// 布尔值会让这个决定在十处调用点各写一遍。
    pub fn ensure_same_target(&self, evidence_target: &EntityRef) -> DiagnosticResult<()> {
        if evidence_target == &self.target {
            return Ok(());
        }
        // 允许「同实例的下级实体」（Thread/Method/Span/Event）：它们的实体类型不同，
        // 但归属通过 id 前缀可查；不接受的是**另一个** JvmInstance。
        let is_child_of_target = evidence_target.entity_type != EntityType::JvmInstance
            && evidence_target.entity_type != EntityType::Application
            && self.target.entity_type == EntityType::JvmInstance;
        if is_child_of_target {
            return Ok(());
        }
        Err(DiagnosticError::TargetIdentityMismatch)
    }

    /// 某时刻是否落在观测窗口内（§4.3；无观测窗口时**拒绝**而不是放行）。
    pub fn contains_moment(&self, moment: Timestamp) -> DiagnosticResult<bool> {
        let window = self
            .time
            .observation
            .as_ref()
            .ok_or(DiagnosticError::IncompatibleTimeRange)?;
        // 同 `validate`：时刻比较走 `unix_millis`，不可归一时拒绝而不是放行。
        let (Some(moment), Some(start), Some(end)) = (
            moment.unix_millis(),
            window.start.unix_millis(),
            window.end.unix_millis(),
        ) else {
            return Err(DiagnosticError::IncompatibleTimeRange);
        };
        let within_start = match window.boundaries {
            BoundaryType::ClosedClosed | BoundaryType::ClosedOpen => moment >= start,
            BoundaryType::OpenClosed | BoundaryType::OpenOpen => moment > start,
        };
        let within_end = match window.boundaries {
            BoundaryType::ClosedClosed | BoundaryType::OpenClosed => moment <= end,
            BoundaryType::ClosedOpen | BoundaryType::OpenOpen => moment < end,
        };
        Ok(within_start && within_end)
    }
}

/// 测试夹具：一份 §4.1 十三项齐备的诊断上下文（跳模块用例共用，
/// 例如 [`crate::hypothesis`] 的生成用例）。放在模块层而不是 `mod tests` 里，
/// 是为了避开「每个模块各自维护一份完整上下文」的夹具漂移。
#[cfg(test)]
pub(crate) fn context_fixture() -> DiagnosticContext {
    tests::build_context()
}

/// 从会话重建一份**最小**上下文（§22.2 `ConclusionEngine::conclude` 只拿到会话
/// 与评估，没有上下文入参）。
///
/// 重建出的上下文**必然**不带 `environment` / `workload` / `application_version`，
/// 因此 [`DiagnosticContext::completeness`] 会落到 `INSUFFICIENT` 并被
/// [`crate::conclusion`] 压住上限 —— 这不是缺陷，而是「缺的信息不能因为过了
/// 一层 API 就被凭空补上」（R-82）。
pub(crate) fn context_from_session(session: &DiagnosticSession) -> DiagnosticContext {
    DiagnosticContext {
        id: session.id.clone(),
        session_id: session.id.clone(),
        target: session.target.clone(),
        scope: TargetScope::JvmInstance,
        problem_statement: session.problem_statement.clone(),
        time: TimeRangeContext {
            problem_start: Some(session.window.start.clone()),
            problem_end: Some(session.window.end.clone()),
            baseline: None,
            observation: Some(session.window.clone()),
            event_time: None,
            ingestion_time: None,
            clock_source: None,
            uncertainty_ms: None,
        },
        environment: None,
        application_version: None,
        jvm_configuration: None,
        workload: None,
        anomaly_refs: Vec::new(),
        evidence_refs: Vec::new(),
        constraints: AnalysisConstraints::default(),
        data_quality: session.context_quality,
    }
}

/// 测试夹具：与给定会话对齐的**完整**上下文（仅用于跳模块用例）。
#[cfg(test)]
pub(crate) fn context_fixture_for(session: &DiagnosticSession) -> DiagnosticContext {
    let mut context = tests::build_context();
    context.session_id = session.id.clone();
    context.target = session.target.clone();
    context.problem_statement = session.problem_statement.clone();
    context.time.observation = Some(session.window.clone());
    context
}

/// 测试夹具：一个已开的会话（与 [`context_fixture`] 共用同一目标身份）。
#[cfg(test)]
pub(crate) fn session_fixture() -> DiagnosticSession {
    let context = tests::build_context();
    DiagnosticSession {
        id: format!("session:{}", context.id),
        target: context.target.clone(),
        problem_statement: context.problem_statement.clone(),
        window: context.time.window(),
        status: jpa_domain::root_cause::SessionStatus::Running,
        context_quality: jpa_kernel::QualityState::Observed,
        created_at: Timestamp::from_unix_millis(1_000),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::fingerprint::{FingerprintSlot, WorkloadFingerprint};
    use jpa_domain::relation::EntityRef;

    fn jvm() -> EntityRef {
        EntityRef::new(EntityType::JvmInstance, "jvm-1").expect("身份非空")
    }

    fn window(start: i64, end: i64) -> ObservationWindow {
        ObservationWindow::new(
            Timestamp::from_unix_millis(start),
            Timestamp::from_unix_millis(end),
            BoundaryType::ClosedClosed,
        )
    }

    pub(crate) fn build_context() -> DiagnosticContext {
        let mut slots = Vec::new();
        for field in EnvironmentFingerprint::PARTICIPATING_FIELDS {
            slots.push((field, FingerprintSlot::Known(format!("{field}-v"))));
        }
        let environment = EnvironmentFingerprint {
            slots: slots.into_iter().collect(),
            // 被测对象侧的分量与本用例无关（它测的是十三项上下文的完整度计数）。
            annotations: Default::default(),
            canonical_hash: "0123456789abcdef".into(),
            recipe: EnvironmentFingerprint::RECIPE.to_string(),
        };
        let workload = WorkloadFingerprint::new(&[
            (
                "request_type",
                FingerprintSlot::Known("http-read".to_string()),
            ),
            (
                "container_cpu_quota",
                FingerprintSlot::Known("8".to_string()),
            ),
        ]);
        DiagnosticContext {
            id: "ctx-1".into(),
            session_id: "ds-1".into(),
            target: jvm(),
            scope: TargetScope::JvmInstance,
            problem_statement: "P99 从 120ms 涨到 900ms".into(),
            time: TimeRangeContext {
                problem_start: Some(Timestamp::from_unix_millis(1_000)),
                problem_end: Some(Timestamp::from_unix_millis(60_000)),
                baseline: Some(window(0, 900)),
                observation: Some(window(1_000, 60_000)),
                event_time: None,
                ingestion_time: None,
                clock_source: Some("host-monotonic".into()),
                uncertainty_ms: Some(5),
            },
            environment: Some(environment),
            application_version: Some("1.4.2".into()),
            jvm_configuration: Some(JvmConfigurationSummary {
                garbage_collector: Some("G1".into()),
                heap_configuration: Some("-Xmx256m".into()),
                cpu_capacity: Some(10),
                cpu_quota: Some("8".into()),
                memory_limit: Some("2g".into()),
                argument_count: 12,
            }),
            workload: Some(workload),
            anomaly_refs: vec!["an-1".into()],
            evidence_refs: vec!["ev-1".into()],
            constraints: AnalysisConstraints::default(),
            data_quality: QualityState::Observed,
        }
    }

    fn context() -> DiagnosticContext {
        build_context()
    }

    #[test]
    fn the_context_carries_exactly_the_thirteen_section_4_1_dimensions() {
        assert_eq!(DiagnosticContext::FIELD_NAMES.len(), 13);
        assert_eq!(TimeRangeContext::FIELD_NAMES.len(), 8, "§4.3 八项");
        assert_eq!(TargetScope::ALL.len(), 6, "§4.2 六类");
        assert_eq!(SymptomClass::ALL.len(), 10, "§5.4 十项");
        assert_eq!(ProblemCharacteristic::FIELD_NAMES.len(), 10, "§5.2 十项");
        assert_eq!(AnalysisConstraints::BUDGET_FIELDS.len(), 6, "§25.3 六项");
        assert_eq!(
            WorkloadFingerprint::ISOLATION_DIMENSIONS.len(),
            7,
            "§4.5 的负载隔离条件是七条（JPA-04-011 §6.5 同口径）"
        );
        let labels: Vec<&str> = SymptomClass::ALL.iter().map(|s| s.label()).collect();
        assert!(labels.contains(&"GC_PRESSURE"));
        assert!(labels.contains(&"ERROR_PROPAGATION"));
        assert!(labels.contains(&"JVM_INTERNAL_DELAY"));
    }

    #[test]
    fn a_context_without_target_identity_is_not_merely_partial() {
        // §4.2 末句 + §4.6 末句的机器形式：缺身份/环境时不是「扣一分」，而是
        // 直接 INSUFFICIENT，因为后续所有证据的归属都失去依据。
        let mut bare = context();
        bare.environment = None;
        assert_eq!(bare.completeness(), ContextCompleteness::Insufficient);
        let mut no_window = context();
        no_window.time.observation = None;
        assert_eq!(no_window.completeness(), ContextCompleteness::Insufficient);
        assert_eq!(no_window.validate(), Err(DiagnosticError::InvalidContext));
        assert_eq!(
            context().completeness(),
            ContextCompleteness::Complete,
            "十三项齐备时必须是 COMPLETE，否则 CONFIRMED 永远不可达"
        );
    }

    #[test]
    fn mixing_two_jvm_instances_is_a_hard_error_not_a_warning() {
        let ctx = context();
        assert_eq!(ctx.validate(), Ok(()));
        let other = EntityRef::new(EntityType::JvmInstance, "jvm-2").expect("身份非空");
        assert_eq!(
            ctx.ensure_same_target(&other),
            Err(DiagnosticError::TargetIdentityMismatch)
        );
        // 同实例的下级实体允许（Thread 属于 jvm-1 的诊断范围）。
        let thread = EntityRef::new(EntityType::Thread, "thread-7").expect("身份非空");
        assert!(ctx.ensure_same_target(&thread).is_ok());
        // 但另一个应用的证据必须拒绝。
        let app = EntityRef::new(EntityType::Application, "app-2").expect("身份非空");
        assert_eq!(
            ctx.ensure_same_target(&app),
            Err(DiagnosticError::TargetIdentityMismatch)
        );
    }

    #[test]
    fn a_baseline_overlapping_the_problem_window_cannot_prove_regression_order() {
        // §8.5「A 早于 B 不意味着 A 导致 B」的最小形式：连先后都说不清时直接拒。
        let mut ctx = context();
        ctx.time.baseline = Some(window(500, 2_000));
        assert_eq!(
            ctx.validate(),
            Err(DiagnosticError::IncompatibleTimeRange),
            "基线窗口与问题窗口重叠时接受它，等于默认了未经论证的时间顺序"
        );
    }

    #[test]
    fn a_degraded_target_role_must_ship_its_expansion_warning() {
        // D-269：EntityType 没有 SERVICE/ENDPOINT，退化必须自带说明，否则结论会被
        // 当成端点级事实外推（R-82 的直接形态）。
        for scope in TargetScope::ALL {
            if scope.has_native_entity() {
                assert!(
                    scope.expansion_warning().is_none(),
                    "{scope:?} 不应有退化说明"
                );
            } else {
                assert!(
                    scope.expansion_warning().is_some(),
                    "{scope:?} 退化到既有实体类型却没留说明"
                );
            }
        }
        let mut endpoint = context();
        endpoint.scope = TargetScope::Endpoint;
        endpoint.target = EntityRef::new(EntityType::Application, "app-1").expect("身份非空");
        assert_eq!(
            endpoint.completeness(),
            ContextCompleteness::Partial,
            "角色退化要拉低完整度，但不能伪装成缺身份"
        );
        assert!(
            endpoint.validate().is_ok(),
            "退化本身不是错误，只是范围变粗"
        );
    }

    #[test]
    fn an_unbounded_budget_is_rejected_instead_of_meaning_unlimited() {
        let mut ctx = context();
        ctx.constraints.max_verification_rounds = 0;
        assert_eq!(
            ctx.validate(),
            Err(DiagnosticError::ResourceBudgetExceeded),
            "§25.3 是「每个会话必须设置」，0 不得读成无限"
        );
        assert!(
            AnalysisConstraints::default().read_only,
            "§25.1 默认只读，翻转它必须显式写出"
        );
    }

    #[test]
    fn a_magnitude_without_its_basis_is_not_reportable() {
        let characteristic = ProblemCharacteristic {
            symptom: SymptomClass::ExecutionSlowdown,
            affected_scope: vec![jvm()],
            start_time: Some(Timestamp::from_unix_millis(1_000)),
            duration_ms: Some(5_000),
            magnitude: Some(7.5),
            magnitude_basis: None,
            frequency_per_minute: Some(2.0),
            workload_relation: Some(WorkloadRelation::TracksLoad),
            performance_impact: Some("P99 上升".into()),
            resource_impact: None,
            confidence: QualityState::Observed,
        };
        assert!(!characteristic.magnitude_is_reportable());
        assert_eq!(characteristic.stated_dimensions(), 9);
        let with_basis = ProblemCharacteristic {
            magnitude_basis: Some("倍（相对基线 p99）".into()),
            ..characteristic
        };
        assert!(with_basis.magnitude_is_reportable());
    }

    #[test]
    fn window_boundaries_are_honoured_when_testing_membership() {
        let mut ctx = context();
        ctx.time.observation = Some(ObservationWindow::new(
            Timestamp::from_unix_millis(1_000),
            Timestamp::from_unix_millis(2_000),
            BoundaryType::ClosedOpen,
        ));
        assert_eq!(
            ctx.contains_moment(Timestamp::from_unix_millis(1_000)),
            Ok(true)
        );
        assert_eq!(
            ctx.contains_moment(Timestamp::from_unix_millis(2_000)),
            Ok(false)
        );
        let mut blind = context();
        blind.time.observation = None;
        assert_eq!(
            blind.contains_moment(Timestamp::from_unix_millis(1_500)),
            Err(DiagnosticError::IncompatibleTimeRange),
            "没有观测窗口时不得默认放行"
        );
    }
}
