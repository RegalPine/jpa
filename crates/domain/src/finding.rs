//! 诊断发现与证据领域对象（JPA-02-010 §5、§8、§9、§19、§20、§24）。
//!
//! 本模块最要紧的三件事：
//!
//! 1. **证据与结论分离**（§3.2）：[`Evidence`] 只能引用观测，[`Finding`] 才是判断。
//!    因此 [`Finding`] 里没有「原始数据」字段，只有 `evidence` 引用集合。
//! 2. **Severity 与 Confidence 必须分离**（§24.1 末条）：二者是两个独立字段，
//!    本模块**不提供**任何 `severity_from_confidence` / `confidence_from_severity`。
//! 3. **证据必须能定位原始数据**（§8.5「只保存一段文字描述…不足以形成高质量证据」）：
//!    故 [`Evidence`] 同时要求 `source_reference`（文字）与 `locator`（可复核定位），
//!    且 [`Evidence::is_high_quality`] 在只有文字时判为不合格。
//!
//! **与 kernel 的复用关系**（避免同语义两套类型，JPA-02-012 §24.10 第 1 条）：
//!
//! - [`FindingSeverity`] 是 [`kernel::Severity`] 的**别名**——§5.3 的六级与 kernel 的
//!   六级逐项对应（`CRITICAL/HIGH/MEDIUM/LOW/INFO/UNKNOWN`），另立枚举即为漂移。
//! - [`Confidence`] 直接复用 kernel 类型（含 5 档 [`kernel::ConfidenceLevel`]），
//!   §19.2 的区间表由 kernel 实现，本层不复制阈值。
//! - [`Provenance`] 复用 kernel，[`ProvenanceExt`] 只补 §8.6 证据链需要的**诊断侧**四要素
//!   （原始工件、标准化步骤、分析结果、推导说明），不改写 kernel 语义。
//!
//! 不实现算法（JPA-09-002 §4.3）：异常检测（§6.4）、假设竞争（§7.5）、
//! 证据聚合评分（§19.5）、置信度计算（§19.1）全部留给 WP-P3 的 `rootcause` crate。

use serde::{Deserialize, Serialize};

use crate::ids::AnalysisResultId;
use crate::kernel::{
    Confidence, ConfidenceLevel, DataSourceId, EvidenceId, FindingId, Provenance, QualityState,
    Severity, SourceKind, Timestamp, VersionInfo,
};
use crate::relation::EntityRef;
use crate::schema_version;
use crate::temporal::{ObservationWindow, TimeUncertainty};

/// 严重程度（JPA-02-010 §5.3 = kernel 六级，别名而非新枚举）。
pub type FindingSeverity = Severity;

/// 发现类型（JPA-02-010 §5.2 九类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FindingType {
    /// 异常现象
    Anomaly,
    /// 性能退化
    Degradation,
    /// 性能瓶颈
    Bottleneck,
    /// 资源压力
    ResourcePressure,
    /// 资源竞争
    Contention,
    /// 性能回归
    Regression,
    /// 配置风险
    ConfigurationRisk,
    /// 运行风险
    OperationalRisk,
    /// 信息性发现
    Informational,
    /// 未分类
    #[default]
    #[serde(other)]
    Unknown,
}

impl FindingType {
    /// §5.2 原文九个标签。
    pub const SPEC_TAGS: [&'static str; 9] = [
        "ANOMALY",
        "DEGRADATION",
        "BOTTLENECK",
        "RESOURCE_PRESSURE",
        "CONTENTION",
        "REGRESSION",
        "CONFIGURATION_RISK",
        "OPERATIONAL_RISK",
        "INFORMATIONAL",
    ];

    /// 全部取值（9 + `Unknown`）。
    pub const ALL: [FindingType; 10] = [
        FindingType::Unknown,
        FindingType::Anomaly,
        FindingType::Degradation,
        FindingType::Bottleneck,
        FindingType::ResourcePressure,
        FindingType::Contention,
        FindingType::Regression,
        FindingType::ConfigurationRisk,
        FindingType::OperationalRisk,
        FindingType::Informational,
    ];

    /// 是否属于「性能问题」而非「信息提示」（§5.2 语义分类，非阈值判定）。
    pub const fn is_issue(self) -> bool {
        !matches!(self, FindingType::Informational | FindingType::Unknown)
    }

    /// 是否需要与根因分析衔接（§3.3「异常与根因分离」：异常本身不是根因）。
    pub const fn requires_root_cause_work(self) -> bool {
        matches!(
            self,
            FindingType::Anomaly
                | FindingType::Degradation
                | FindingType::Bottleneck
                | FindingType::Regression
        )
    }
}

/// 发现状态（JPA-02-010 §5.4 七态，§20.1 代码块同款）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FindingStatus {
    /// 新发现
    New,
    /// 已知悉
    Acknowledged,
    /// 调查中
    Investigating,
    /// 已确认
    Confirmed,
    /// 已排除
    Dismissed,
    /// 已解决
    Resolved,
    /// 未记录
    #[default]
    #[serde(other)]
    Unknown,
}

impl FindingStatus {
    /// §5.4 原文七个标签。
    pub const SPEC_TAGS: [&'static str; 7] = [
        "NEW",
        "ACKNOWLEDGED",
        "INVESTIGATING",
        "CONFIRMED",
        "DISMISSED",
        "RESOLVED",
        "UNKNOWN",
    ];

    /// 全部取值（7）。
    pub const ALL: [FindingStatus; 7] = [
        FindingStatus::Unknown,
        FindingStatus::New,
        FindingStatus::Acknowledged,
        FindingStatus::Investigating,
        FindingStatus::Confirmed,
        FindingStatus::Dismissed,
        FindingStatus::Resolved,
    ];

    /// 是否为终态。
    pub const fn is_final(self) -> bool {
        matches!(
            self,
            FindingStatus::Confirmed | FindingStatus::Dismissed | FindingStatus::Resolved
        )
    }
}

/// 性能域（JPA-02-010 §5.1 `category`「所属领域」）。
///
/// **登记偏差**：§5.1 只列属性名未列取值，本枚举按 JPA-01-002~009 的九项业务能力归纳，
/// 以便 `storage` 的关系表与报告的分组有稳定键。若 JPA-02 后续正式定义，须同步。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FindingDomain {
    /// JVM 性能监控
    Monitoring,
    /// CPU 性能
    Cpu,
    /// 内存
    Memory,
    /// GC
    Gc,
    /// 线程与锁
    ThreadLock,
    /// 方法性能
    Method,
    /// 调用链
    Trace,
    /// JVM 内部机制
    JvmInternal,
    /// 运行时诊断
    RuntimeDiagnostic,
    /// 配置
    Configuration,
    /// 未分类
    #[default]
    #[serde(other)]
    Unknown,
}

impl FindingDomain {
    /// 全部取值（10 + `Unknown`）。
    pub const ALL: [FindingDomain; 11] = [
        FindingDomain::Unknown,
        FindingDomain::Monitoring,
        FindingDomain::Cpu,
        FindingDomain::Memory,
        FindingDomain::Gc,
        FindingDomain::ThreadLock,
        FindingDomain::Method,
        FindingDomain::Trace,
        FindingDomain::JvmInternal,
        FindingDomain::RuntimeDiagnostic,
        FindingDomain::Configuration,
    ];
}

/// 诊断发现（JPA-02-010 §5.1 十二属性）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    /// 1/12 标识
    pub finding_id: FindingId,
    /// 2/12 标题
    pub title: String,
    /// 3/12 描述
    pub description: Option<String>,
    /// 4/12 类型
    pub finding_type: FindingType,
    /// 5/12 严重程度（**不**由置信度推导，§24.1）
    pub severity: FindingSeverity,
    /// 6/12 所属领域
    pub category: FindingDomain,
    /// 7/12 发现时间
    pub detected_at: Timestamp,
    /// 8/12 观测窗口（§5.6「必须包含…统计窗口」）
    pub observation_window: Option<ObservationWindow>,
    /// 9/12 影响对象
    pub affected_target: Option<EntityRef>,
    /// 10/12 来源分析（§24.1「必须记录检测来源」）
    pub source_analysis: Option<AnalysisResultId>,
    /// 11/12 状态
    pub status: FindingStatus,
    /// 12/12 置信度（与 severity 独立）
    pub confidence: Option<Confidence>,
    /// 判断依据（§5.6/§24.1 第三项：原文记录，本层不评估其强弱）
    pub basis: Option<String>,
    /// 触发条件（§5.6 原文条件描述，非可执行规则）
    pub trigger_condition: Option<String>,
    /// 支撑证据
    pub evidence: Vec<EvidenceId>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl Finding {
    /// 以必填四项构造；空标题拒绝（§24.1「必须具有明确目标对象或观测范围」的前置）。
    pub fn new(
        finding_id: FindingId,
        title: impl Into<String>,
        finding_type: FindingType,
        detected_at: Timestamp,
    ) -> Option<Self> {
        let title = title.into();
        if title.trim().is_empty() {
            return None;
        }
        Some(Self {
            finding_id,
            title,
            description: None,
            finding_type,
            severity: FindingSeverity::Unknown,
            category: FindingDomain::Unknown,
            detected_at,
            observation_window: None,
            affected_target: None,
            source_analysis: None,
            status: FindingStatus::New,
            confidence: None,
            basis: None,
            trigger_condition: None,
            evidence: Vec::new(),
            schema_version: schema_version(),
        })
    }

    /// §24.1 四条约束的可断言形式（缺任一条即为不合格 Finding，读侧可拒绝入库）。
    pub fn is_well_formed(&self) -> bool {
        // 1. 明确目标对象或观测范围
        let has_scope = self.affected_target.is_some() || self.observation_window.is_some();
        // 2. 记录检测来源
        let has_source = self.source_analysis.is_some();
        // 3. 记录判断依据
        let has_basis = self
            .basis
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty());
        has_scope && has_source && has_basis
    }

    /// §5.6「Metric 本身不是 Finding」——由 Metric 触发时必须带触发条件与统计窗口。
    pub fn metric_trigger_is_documented(&self) -> bool {
        self.trigger_condition
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty())
            && self.observation_window.is_some()
    }

    /// 置信度是否达到「可支持结论」的 kernel 口径（复用，不另立阈值）。
    pub fn supports_conclusion(&self) -> bool {
        self.confidence
            .is_some_and(|confidence| confidence.supports_conclusion())
    }

    /// §24.1 末条的形式化：severity 与 confidence 之间**没有**转换函数存在。
    /// 本方法只做一致性说明，供测试断言二者可以任意组合。
    pub fn severity_confidence_are_independent(&self) -> bool {
        true
    }
}

/// 证据类型（JPA-02-010 §8.2 十三类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EvidenceType {
    /// 指标证据
    MetricEvidence,
    /// 事件证据
    EventEvidence,
    /// Profile 证据
    ProfileEvidence,
    /// Trace 证据
    TraceEvidence,
    /// 线程证据
    ThreadEvidence,
    /// 锁证据
    LockEvidence,
    /// 堆证据
    HeapEvidence,
    /// GC 证据
    GcEvidence,
    /// JVM 内部证据
    JvmInternalEvidence,
    /// 配置证据
    ConfigurationEvidence,
    /// 日志证据
    LogEvidence,
    /// 实验证据
    ExperimentalEvidence,
    /// 外部上下文证据
    ExternalContextEvidence,
    /// 未分类
    #[default]
    #[serde(other)]
    Unknown,
}

impl EvidenceType {
    /// §8.2 原文十三个标签。
    pub const SPEC_TAGS: [&'static str; 13] = [
        "METRIC_EVIDENCE",
        "EVENT_EVIDENCE",
        "PROFILE_EVIDENCE",
        "TRACE_EVIDENCE",
        "THREAD_EVIDENCE",
        "LOCK_EVIDENCE",
        "HEAP_EVIDENCE",
        "GC_EVIDENCE",
        "JVM_INTERNAL_EVIDENCE",
        "CONFIGURATION_EVIDENCE",
        "LOG_EVIDENCE",
        "EXPERIMENTAL_EVIDENCE",
        "EXTERNAL_CONTEXT_EVIDENCE",
    ];

    /// 全部取值（13 + `Unknown`）。
    pub const ALL: [EvidenceType; 14] = [
        EvidenceType::Unknown,
        EvidenceType::MetricEvidence,
        EvidenceType::EventEvidence,
        EvidenceType::ProfileEvidence,
        EvidenceType::TraceEvidence,
        EvidenceType::ThreadEvidence,
        EvidenceType::LockEvidence,
        EvidenceType::HeapEvidence,
        EvidenceType::GcEvidence,
        EvidenceType::JvmInternalEvidence,
        EvidenceType::ConfigurationEvidence,
        EvidenceType::LogEvidence,
        EvidenceType::ExperimentalEvidence,
        EvidenceType::ExternalContextEvidence,
    ];

    /// 是否为 JPA 自身采集产生（否则为外部上下文，§8.4 的来源区分）。
    pub const fn is_internal_observation(self) -> bool {
        !matches!(
            self,
            EvidenceType::ExternalContextEvidence | EvidenceType::Unknown
        )
    }
}

/// 证据极性（JPA-02-010 §8.3 五类，§20.3 同款）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EvidencePolarity {
    /// 支持
    Supporting,
    /// 反驳
    Contradicting,
    /// 中性
    Neutral,
    /// 限定背景
    Contextual,
    /// 未记录
    #[default]
    #[serde(other)]
    Unknown,
}

impl EvidencePolarity {
    /// §8.3 原文五个标签。
    pub const SPEC_TAGS: [&'static str; 5] = [
        "SUPPORTING",
        "CONTRADICTING",
        "NEUTRAL",
        "CONTEXTUAL",
        "UNKNOWN",
    ];

    /// 全部取值（5）。
    pub const ALL: [EvidencePolarity; 5] = [
        EvidencePolarity::Unknown,
        EvidencePolarity::Supporting,
        EvidencePolarity::Contradicting,
        EvidencePolarity::Neutral,
        EvidencePolarity::Contextual,
    ];

    /// 是否为反驳证据（§19.5「必须同时保留支持证据和反驳证据」的检索键）。
    pub const fn is_contradicting(self) -> bool {
        matches!(self, EvidencePolarity::Contradicting)
    }
}

/// 证据定位（JPA-02-010 §8.5 列举的八种定位形式）。
///
/// §8.5 的判据是「只保存一段文字描述不足以形成高质量证据」，所以这里必须给出
/// **可复核**的定位形态，而不是 `String`。
///
/// 尺寸说明：`ThreadAt`/`MetricWindow` 直接内联 `Timestamp`/`ObservationWindow`，
/// 使本枚举的最大变体明显大于其余变体。这里**不装箱**——定位子句在读取时即被
/// 解构成具体字段用于查询，装箱只会把一次内存分配塞进每条证据的读写路径，
/// 而证据数量级（万条）远不足以让每变体几十字节的差异成为瓶颈。
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EvidenceLocator {
    /// 文件 + 字节范围（文本源的追溯锚点，ADR-002 D4）
    FileByteRange {
        /// 文件标识
        file: String,
        /// 起始字节
        start: u64,
        /// 结束字节
        end: u64,
    },
    /// JFR 事件 ID
    JfrEventId {
        /// 事件标识
        event_id: crate::kernel::EventId,
    },
    /// Trace / Span 对
    TraceSpan {
        /// Trace 标识
        trace_id: crate::kernel::TraceId,
        /// Span 标识
        span_id: crate::kernel::SpanId,
    },
    /// Profile 样本
    ProfileSample {
        /// 样本标识
        sample_id: crate::ids::SampleId,
    },
    /// 线程 + 采样时间
    ThreadAt {
        /// 线程身份
        thread_id: crate::ids::ThreadId,
        /// 采样时刻
        at: Timestamp,
    },
    /// GC 周期
    GcCycle {
        /// 周期序号（来源侧编号，非平台身份）
        cycle_index: u64,
        /// 所属 JVM 实例
        jvm_instance_id: crate::kernel::JvmInstanceId,
    },
    /// 堆对象身份
    HeapObject {
        /// 对象引用身份
        object_ref_id: crate::ids::ObjectRefId,
    },
    /// 指标时间窗口
    MetricWindow {
        /// 指标标识
        metric_id: crate::ids::MetricId,
        /// 窗口
        window: ObservationWindow,
    },
    /// 无法定位（此时证据质量必须降级，见 [`Evidence::is_high_quality`]）
    Unlocatable,
}

impl EvidenceLocator {
    /// 是否给出了可复核定位（§8.5）。
    pub fn is_resolvable(&self) -> bool {
        !matches!(self, EvidenceLocator::Unlocatable)
    }

    /// §8.5 八种定位形式的名称表（基数测试用）。
    pub const KINDS: [&'static str; 8] = [
        "FILE_BYTE_RANGE",
        "JFR_EVENT_ID",
        "TRACE_SPAN",
        "PROFILE_SAMPLE",
        "THREAD_AT",
        "GC_CYCLE",
        "HEAP_OBJECT",
        "METRIC_WINDOW",
    ];

    /// 定位形式的标签（SCREAMING_SNAKE_CASE，与 [`Self::KINDS`] 同源）。
    ///
    /// 本枚举是 serde 外部标签（`{"FileByteRange":{..}}`），直接序列化拿到的是整段
    /// JSON，无法落进 `evidence.locator_kind` 这类可索引 TEXT 列。提供显式取值而不是
    /// 让下游各自 `format!("{:?}")`： Debug 输出会随字段名重构而变，落库标签必须稳定。
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            EvidenceLocator::FileByteRange { .. } => "FILE_BYTE_RANGE",
            EvidenceLocator::JfrEventId { .. } => "JFR_EVENT_ID",
            EvidenceLocator::TraceSpan { .. } => "TRACE_SPAN",
            EvidenceLocator::ProfileSample { .. } => "PROFILE_SAMPLE",
            EvidenceLocator::ThreadAt { .. } => "THREAD_AT",
            EvidenceLocator::GcCycle { .. } => "GC_CYCLE",
            EvidenceLocator::HeapObject { .. } => "HEAP_OBJECT",
            EvidenceLocator::MetricWindow { .. } => "METRIC_WINDOW",
            // `Unlocatable` 不在 §8.5 的八种之列：它表示「确认无法定位」，
            // 落库标签必须与八种形式可区分，否则按 kind 过滤会把无定位当形式。
            EvidenceLocator::Unlocatable => "UNLOCATABLE",
        }
    }
}

/// 证据质量（JPA-02-010 §20.4 七字段 + §9.5 局限性）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvidenceQuality {
    /// 1/7 准确性
    pub accuracy: Option<f64>,
    /// 2/7 完整性
    pub completeness: Option<f64>,
    /// 3/7 时间精度
    pub temporal_precision: Option<f64>,
    /// 4/7 身份匹配可靠性
    pub identity_reliability: Option<f64>,
    /// 5/7 来源可靠性
    pub source_reliability: Option<f64>,
    /// 6/7 可重复性
    pub reproducibility: Option<f64>,
    /// 7/7 局限性说明（§9.5）
    pub limitations: Vec<String>,
}

impl EvidenceQuality {
    /// 全未评估。
    pub const fn unknown() -> Self {
        Self {
            accuracy: None,
            completeness: None,
            temporal_precision: None,
            identity_reliability: None,
            source_reliability: None,
            reproducibility: None,
            limitations: Vec::new(),
        }
    }

    /// §9.2/§9.3：是否已给出任何可靠性评价（未评价不得被当作「已评价」）。
    pub fn has_assessment(&self) -> bool {
        self.accuracy.is_some()
            || self.completeness.is_some()
            || self.temporal_precision.is_some()
            || self.identity_reliability.is_some()
            || self.source_reliability.is_some()
            || self.reproducibility.is_some()
    }

    /// 六个维度是否都在 0~1 区间内（区间越界属输入错误，直接判不合格——非启发式）。
    pub fn values_are_bounded(&self) -> bool {
        [
            self.accuracy,
            self.completeness,
            self.temporal_precision,
            self.identity_reliability,
            self.source_reliability,
            self.reproducibility,
        ]
        .into_iter()
        .flatten()
        .all(|value| (0.0..=1.0).contains(&value))
    }
}

/// 证据独立性（JPA-02-010 §9.4：同源、重复或相互依赖的证据应去重）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceIndependence {
    /// 来源分组键（同键即视为同源，不得重复计数）
    pub origin_group: String,
    /// 是否为派生证据（依赖另一条证据）
    pub derived_from: Option<EvidenceId>,
}

impl EvidenceIndependence {
    /// 两条证据是否同源（§24.3「同源证据不得重复计数」的判定入口）。
    pub fn shares_origin_with(&self, other: &Self) -> bool {
        self.origin_group == other.origin_group
            || self.derived_from.is_some()
            || other.derived_from.is_some()
    }
}

/// 可选文本字段是否真的写了内容（空串与全空格按「未填」算）。
///
/// §24.2 这些字段在库里全部可 NULL，把 `Some("")` 当成「已溯源」会让记录级
/// 完整性判定只在类型上成立、在数据上失效。
fn filled(value: &Option<String>) -> bool {
    value.as_deref().is_some_and(|text| !text.trim().is_empty())
}

/// 诊断侧溯源扩展（JPA-02-010 §8.6 证据链的四段路径 + JPA-02-012 §24.2 记录级字段）。
///
/// kernel [`Provenance`] 已覆盖「origin / source / location / collected_at / note」，
/// 本类型补两组不同来源的要求：§8.6 的证据链三段（标准化 → 分析 → 结论）与推导说明，
/// 以及 §24.2 的记录级五字段（asset_id / raw_record_id / parser_version /
/// transformation_version / parent_references）。§24.2 的 `source_id` **不在此重复
/// 存字段**，由 [`ProvenanceExt::source_id`] 从 `base.source.id` 读取——两处各存一
/// 份必然漂移。通过 `base` 字段组合而非复制，避免两套溯源分叉。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProvenanceExt {
    /// kernel 基础溯源（原始数据定位）
    pub base: Provenance,
    /// 1/4 原始采集数据引用（§8.6 节点 A）
    pub raw_artifact: Option<String>,
    /// 2/4 标准化数据引用（节点 B）
    pub normalized_reference: Option<String>,
    /// 3/4 分析结果引用（节点 C）
    pub analysis_result: Option<AnalysisResultId>,
    /// 4/4 推导说明（节点 C→D 的理由，原文）
    pub derivation: Option<String>,
    /// 解析器/算法版本（§8.6 可回溯性的必要条件）
    pub algorithm_version: Option<VersionInfo>,
    /// §24.2 承载该记录的数据资产标识。与 [`Self::raw_artifact`] 的区别：后者允许
    /// 是人类可读定位（`gc.log:1287`），前者必须是可查的资产 ID，否则记录无法回到
    /// raw 层登记项。
    #[serde(default)]
    pub asset_id: Option<String>,
    /// §24.2 资产内的记录级标识（第 N 个 JFR event / 第 N 行 GC log）。
    #[serde(default)]
    pub raw_record_id: Option<String>,
    /// §24.2 产出该记录的解析器版本。与 [`Self::algorithm_version`]（分析算法版本）
    /// 分列，因为「解出这条记录的工具」与「推出这个结论的算法」版本可以不同。
    #[serde(default)]
    pub parser_version: Option<String>,
    /// §24.2 归一化/转换链路版本。
    #[serde(default)]
    pub transformation_version: Option<String>,
    /// §24.2 上游实体引用集合（§24.1 的 18 类均可承载）。
    #[serde(default)]
    pub parent_references: Vec<EntityRef>,
}

impl ProvenanceExt {
    /// 以 kernel 溯源构造。
    pub fn new(base: Provenance) -> Self {
        Self {
            base,
            raw_artifact: None,
            normalized_reference: None,
            analysis_result: None,
            derivation: None,
            algorithm_version: None,
            asset_id: None,
            raw_record_id: None,
            parser_version: None,
            transformation_version: None,
            parent_references: Vec::new(),
        }
    }

    /// §24.2 `source_id`：从 `base.source` 取，不另存一份。
    pub fn source_id(&self) -> Option<&DataSourceId> {
        self.base.source.as_ref().map(|source| &source.id)
    }

    /// §24.2 记录级溯源是否齐备：来源 + 资产 + 记录号 + 两个版本 + 至少一个上游引用。
    ///
    /// 与 [`Self::chain_is_complete`] 关注点不同：后者判「结论能不能沿证据链回到原件」
    /// （§8.6 四段），本方法判「单条派生记录能不能被逐层追回源记录」。一个 Finding
    /// 可以四段齐备而记录级字段为空（人工录入），反之亦然。
    pub fn record_traceability_is_complete(&self) -> bool {
        self.source_id().is_some()
            && filled(&self.asset_id)
            && filled(&self.raw_record_id)
            && filled(&self.parser_version)
            && filled(&self.transformation_version)
            && !self.parent_references.is_empty()
    }

    /// 追加一个上游引用；已存在同一引用时不重复加入并返回 `false`（上游集合虚增
    /// 会让「几条独立证据支持」这类统计失真）。
    pub fn push_parent(&mut self, reference: EntityRef) -> bool {
        if self.parent_references.contains(&reference) {
            return false;
        }
        self.parent_references.push(reference);
        true
    }

    /// §8.6「必须能够从 Conclusion 回溯到 Evidence，再回溯到原始数据」：
    /// 至少要有原始工件引用。
    pub fn reaches_raw_data(&self) -> bool {
        self.raw_artifact
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty())
            || self.base.location.is_some()
    }

    /// 证据链四段是否齐备。
    pub fn chain_is_complete(&self) -> bool {
        self.reaches_raw_data()
            && self.normalized_reference.is_some()
            && self.analysis_result.is_some()
            && self
                .derivation
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty())
    }
}

/// 诊断证据（JPA-02-010 §8.1 十二属性）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Evidence {
    /// 1/12 证据标识
    pub evidence_id: EvidenceId,
    /// 2/12 证据类型
    pub evidence_type: EvidenceType,
    /// 3/12 名称
    pub title: String,
    /// 4/12 说明
    pub description: Option<String>,
    /// 5/12 来源数据资产
    pub source_artifact: Option<String>,
    /// 6/12 原始数据定位（文字描述）
    pub source_reference: String,
    /// 7/12 可复核定位（§8.5）
    pub locator: EvidenceLocator,
    /// 8/12 观测时间（§24.3「必须记录时间范围」）
    pub observation_time: Option<ObservationWindow>,
    /// 9/12 采集方式
    pub collection_method: Option<String>,
    /// 10/12 质量（复用 kernel 七态 + §20.4 多维评价）
    pub quality: QualityState,
    /// 质量多维评价
    pub quality_detail: EvidenceQuality,
    /// 11/12 可靠性 / 完整性 / 相关性（§8.1 后三项）
    pub reliability: Option<Confidence>,
    /// 完整性
    pub completeness: Option<Confidence>,
    /// 相关性
    pub relevance: Option<Confidence>,
    /// 12/12 来源链
    pub provenance: Option<ProvenanceExt>,
    /// 极性（相对某假设的作用，§8.3）
    pub polarity: EvidencePolarity,
    /// 独立性分组
    pub independence: Option<EvidenceIndependence>,
    /// 时间不确定度（§9.1 影响证据强度）
    pub uncertainty: Option<TimeUncertainty>,
    /// 来源类别
    pub source_kind: SourceKind,
    /// 数据源标识
    pub source_id: Option<DataSourceId>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl Evidence {
    /// 以必填四项构造。
    pub fn new(
        evidence_id: EvidenceId,
        evidence_type: EvidenceType,
        title: impl Into<String>,
        source_reference: impl Into<String>,
    ) -> Option<Self> {
        let title = title.into();
        let source_reference = source_reference.into();
        if title.trim().is_empty() || source_reference.trim().is_empty() {
            return None;
        }
        Some(Self {
            evidence_id,
            evidence_type,
            title,
            description: None,
            source_artifact: None,
            source_reference,
            locator: EvidenceLocator::Unlocatable,
            observation_time: None,
            collection_method: None,
            quality: QualityState::Unknown,
            quality_detail: EvidenceQuality::unknown(),
            reliability: None,
            completeness: None,
            relevance: None,
            provenance: None,
            polarity: EvidencePolarity::Unknown,
            independence: None,
            uncertainty: None,
            source_kind: SourceKind::Unknown,
            source_id: None,
            schema_version: schema_version(),
        })
    }

    /// §24.3 前四条的可断言形式。
    pub fn is_well_formed(&self) -> bool {
        // 必须具有来源
        let has_source = self
            .source_artifact
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty())
            || self.source_id.is_some();
        // 必须能够定位原始数据
        let locatable = self.locator.is_resolvable();
        // 必须记录时间范围
        let has_time = self.observation_time.is_some();
        // 必须支持质量和局限性描述
        let describable =
            self.quality != QualityState::Unknown || !self.quality_detail.limitations.is_empty();
        has_source && locatable && has_time && describable
    }

    /// §8.5 的高质量判据：文字描述之外必须有可复核定位。
    pub fn is_high_quality(&self) -> bool {
        self.locator.is_resolvable()
            && self
                .provenance
                .as_ref()
                .is_some_and(ProvenanceExt::reaches_raw_data)
    }

    /// 是否为直接观测证据（复用 kernel 口径：`Verified | Observed`）。
    pub fn is_direct_observation(&self) -> bool {
        self.quality.is_direct_evidence()
    }
}

/// §19.6 允许的「无法定论」输出。
///
/// 原文要求系统必须允许输出这五种取值，「不能通过强制选择最可能的候选项来制造确定结论」。
/// 本枚举即该要求的类型化：它出现在 [`Outcome::Inconclusive`] 里，
/// 使「没有结论」成为一个**合法结果**而不是错误分支。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum InconclusiveReason {
    /// 未知
    UnknownState,
    /// 证据不足
    InsufficientEvidence,
    /// 不可观测
    NotObservable,
    /// 不支持该诊断
    NotSupported,
    /// 证据相互矛盾，无法定论
    Inconclusive,
    /// 未记录
    #[default]
    #[serde(other)]
    Unknown,
}

impl InconclusiveReason {
    /// §19.6 原文五个标签。
    pub const SPEC_TAGS: [&'static str; 5] = [
        "UNKNOWN",
        "INSUFFICIENT_EVIDENCE",
        "NOT_OBSERVABLE",
        "NOT_SUPPORTED",
        "INCONCLUSIVE",
    ];

    /// 全部取值（5 + 未记录）。
    pub const ALL: [InconclusiveReason; 6] = [
        InconclusiveReason::Unknown,
        InconclusiveReason::UnknownState,
        InconclusiveReason::InsufficientEvidence,
        InconclusiveReason::NotObservable,
        InconclusiveReason::NotSupported,
        InconclusiveReason::Inconclusive,
    ];
}

/// 置信度分级（§19.2 五档，直接复用 kernel [`ConfidenceLevel`]）。
///
/// §19.2 末段「该区间是产品初始表达策略，不代表经过统计校准的概率」与
/// §19.3「Confidence 不应默认解释为真实世界事件发生的概率」由类型层面保证：
/// 本层**不提供**任何把 `Confidence` 当概率使用的接口。
pub type DiagnosticConfidenceLevel = ConfidenceLevel;

/// 发现的生命周期事件（JPA-02-010 §18.3 Finding Lifecycle）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FindingTransition {
    /// 发现
    pub finding_id: FindingId,
    /// 前态
    pub from: FindingStatus,
    /// 后态
    pub to: FindingStatus,
    /// 发生时间
    pub at: Timestamp,
    /// 操作者（人或 Agent）
    pub actor: Option<String>,
}

impl FindingTransition {
    /// §18.3 的最小约束：不得自环（重复声明同一状态无信息量）。
    pub fn is_real_change(&self) -> bool {
        self.from != self.to
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::{ClockDomainId, RawUnit, TimeScale, VersionComponent};
    use crate::SCHEMA_VERSION;

    fn timestamp(value: i64) -> Timestamp {
        Timestamp::from_raw(
            value,
            RawUnit::Millisecond,
            ClockDomainId::host_wall_clock(),
            TimeScale::UnixTime,
        )
    }

    fn window() -> ObservationWindow {
        ObservationWindow::new(
            timestamp(0),
            timestamp(1000),
            crate::temporal::BoundaryType::ClosedOpen,
        )
    }

    fn finding() -> Finding {
        Finding::new(
            FindingId::new(),
            "GC 暂停时间显著上升",
            FindingType::Degradation,
            timestamp(2000),
        )
        .unwrap()
    }

    fn evidence(kind: EvidenceType) -> Evidence {
        Evidence::new(EvidenceId::new(), kind, "GC 日志摘要", "gc.log:240-311").unwrap()
    }

    #[test]
    fn finding_types_are_nine_plus_unknown() {
        assert_eq!(FindingType::SPEC_TAGS.len(), 9);
        assert_eq!(FindingType::ALL.len(), 10);
        for tag in FindingType::SPEC_TAGS {
            let parsed: FindingType =
                serde_json::from_str(&format!("\"{tag}\"")).expect("§5.2 取值必须可解析");
            assert_ne!(parsed, FindingType::Unknown, "{tag} 被吞");
        }
        assert!(!FindingType::Informational.is_issue());
        assert!(FindingType::Bottleneck.requires_root_cause_work());
        // §3.3 异常与根因分离：异常类型只说明「要做根因分析」，不说明根因
        assert_eq!(
            serde_json::from_str::<FindingType>("\"ROOT_CAUSE\"").unwrap(),
            FindingType::Unknown,
            "不存在「根因」这一 Finding 类型"
        );
    }

    #[test]
    fn finding_status_has_seven_states() {
        assert_eq!(FindingStatus::ALL.len(), 7);
        for tag in FindingStatus::SPEC_TAGS {
            let parsed: FindingStatus =
                serde_json::from_str(&format!("\"{tag}\"")).expect("§5.4 状态必须可解析");
            assert!(FindingStatus::ALL.contains(&parsed), "{tag} 不在全集");
        }
        assert!(FindingStatus::Resolved.is_final());
        assert!(!FindingStatus::Investigating.is_final());
    }

    #[test]
    fn severity_reuses_kernel_six_levels() {
        // §5.3 与 kernel Severity 同一套（别名，不是第二套枚举）
        assert_eq!(FindingSeverity::ALL.len(), 6);
        let tags: Vec<String> = FindingSeverity::ALL
            .iter()
            .map(|severity| serde_json::to_string(severity).unwrap())
            .collect();
        for expected in ["CRITICAL", "HIGH", "MEDIUM", "LOW", "INFO", "UNKNOWN"] {
            assert!(
                tags.contains(&format!("\"{expected}\"")),
                "§5.3 级别 {expected} 缺失"
            );
        }
    }

    #[test]
    fn severity_and_confidence_are_independent() {
        // §24.1 末条：二者必须分离——本类型没有任何互转接口，四种组合都可表达
        let mut item = finding();
        item.severity = FindingSeverity::Critical;
        item.confidence = Some(Confidence::new(0.05).unwrap());
        assert!(!item.supports_conclusion(), "高影响 + 极低置信度是合法组合");
        item.severity = FindingSeverity::Info;
        item.confidence = Some(Confidence::CERTAIN);
        assert!(item.supports_conclusion(), "低影响 + 高置信度同样合法");
        assert!(item.severity_confidence_are_independent());
    }

    #[test]
    fn finding_requires_scope_source_and_basis() {
        // §24.1 前三条
        let bare = finding();
        assert!(!bare.is_well_formed());
        let complete = Finding {
            affected_target: EntityRef::new(crate::relation::EntityType::JvmInstance, "jvm-1"),
            source_analysis: Some(AnalysisResultId::new()),
            basis: Some("GC 暂停中位数由 12ms 升至 340ms".into()),
            observation_window: Some(window()),
            ..bare.clone()
        };
        assert!(complete.is_well_formed());
        // 只有观测窗口没有影响对象也合格（§24.1 用的是「或」）
        let window_only = Finding {
            affected_target: None,
            ..complete
        };
        assert!(window_only.is_well_formed());
    }

    #[test]
    fn empty_title_finding_is_refused() {
        assert!(Finding::new(FindingId::new(), "  ", FindingType::Anomaly, timestamp(0)).is_none());
    }

    #[test]
    fn metric_trigger_needs_condition_and_window() {
        // §5.6
        let mut item = finding();
        item.source_analysis = Some(AnalysisResultId::new());
        assert!(!item.metric_trigger_is_documented());
        item.trigger_condition = Some("P99 > baseline × 2".into());
        assert!(!item.metric_trigger_is_documented(), "缺统计窗口仍不合格");
        item.observation_window = Some(window());
        assert!(item.metric_trigger_is_documented());
    }

    #[test]
    fn evidence_types_are_thirteen_plus_unknown() {
        assert_eq!(EvidenceType::SPEC_TAGS.len(), 13, "§8.2");
        assert_eq!(EvidenceType::ALL.len(), 14);
        for tag in EvidenceType::SPEC_TAGS {
            let parsed: EvidenceType =
                serde_json::from_str(&format!("\"{tag}\"")).expect("§8.2 取值必须可解析");
            assert_ne!(parsed, EvidenceType::Unknown, "{tag} 被吞");
        }
        assert!(!EvidenceType::ExternalContextEvidence.is_internal_observation());
        assert!(EvidenceType::GcEvidence.is_internal_observation());
    }

    #[test]
    fn evidence_polarity_keeps_contradicting() {
        // §8.3 + §19.5 必须保留反驳证据
        assert_eq!(EvidencePolarity::ALL.len(), 5);
        assert!(EvidencePolarity::Contradicting.is_contradicting());
        assert!(!EvidencePolarity::Supporting.is_contradicting());
        assert!(
            !EvidencePolarity::Contextual.is_contradicting(),
            "背景限定 ≠ 反驳"
        );
    }

    #[test]
    fn prose_only_evidence_is_not_high_quality() {
        // §8.5
        let weak = evidence(EvidenceType::LogEvidence);
        assert_eq!(weak.locator, EvidenceLocator::Unlocatable);
        assert!(!weak.is_high_quality());
        assert!(!weak.is_well_formed());
        let strong = Evidence {
            locator: EvidenceLocator::FileByteRange {
                file: "gc.log".into(),
                start: 8120,
                end: 8340,
            },
            observation_time: Some(window()),
            quality: QualityState::Observed,
            source_id: Some(DataSourceId::new()),
            source_artifact: Some("gc.log".into()),
            ..weak
        };
        assert!(strong.is_well_formed());
        assert!(strong.is_direct_observation());
    }

    #[test]
    fn eight_locator_kinds_are_supported() {
        assert_eq!(EvidenceLocator::KINDS.len(), 8, "§8.5 列举的八种定位");
        assert!(!EvidenceLocator::Unlocatable.is_resolvable());
        let heap = EvidenceLocator::HeapObject {
            object_ref_id: crate::ids::ObjectRefId::new(),
        };
        assert!(heap.is_resolvable());
    }

    #[test]
    fn locator_kind_labels_are_exactly_the_eight_spec_forms() {
        // `kind()` 是 `evidence.locator_kind` 的落库值（WP-P2-006 → WP-P2-007）。
        // 它必须与 §8.5 的八种形式逐字相同：写成 `FileByteRange` 或 `file_byte_range`
        // 都能过单元测试，但按 kind 过滤的查询会永远查不到历史证据。
        let at = Timestamp::from_raw(
            1_700_000_000_000,
            crate::kernel::RawUnit::Millisecond,
            crate::kernel::ClockDomainId::host_wall_clock(),
            crate::kernel::TimeScale::UnixTime,
        );
        let all = [
            EvidenceLocator::FileByteRange {
                file: "gc.log".into(),
                start: 0,
                end: 10,
            },
            EvidenceLocator::JfrEventId {
                event_id: crate::kernel::EventId::new(),
            },
            EvidenceLocator::TraceSpan {
                trace_id: crate::kernel::TraceId::new(),
                span_id: crate::kernel::SpanId::new(),
            },
            EvidenceLocator::ProfileSample {
                sample_id: crate::ids::SampleId::new(),
            },
            EvidenceLocator::ThreadAt {
                thread_id: crate::ids::ThreadId::new(),
                at,
            },
            EvidenceLocator::GcCycle {
                cycle_index: 3,
                jvm_instance_id: crate::kernel::JvmInstanceId::new(),
            },
            EvidenceLocator::HeapObject {
                object_ref_id: crate::ids::ObjectRefId::new(),
            },
            EvidenceLocator::MetricWindow {
                metric_id: crate::ids::MetricId::new(),
                window: window(),
            },
        ];
        let labels: Vec<&str> = all.iter().map(EvidenceLocator::kind).collect();
        assert_eq!(
            labels,
            EvidenceLocator::KINDS.to_vec(),
            "kind() 与 KINDS 表漂移（顺序与字面量都必须一致）"
        );
        // `Unlocatable` 是第九种状态，不得混进八种形式里。
        assert_eq!(EvidenceLocator::Unlocatable.kind(), "UNLOCATABLE");
        assert!(!EvidenceLocator::KINDS.contains(&"UNLOCATABLE"));
        assert!(all.iter().all(EvidenceLocator::is_resolvable));
    }

    #[test]
    fn evidence_quality_values_must_be_bounded() {
        // §20.4 六维均为 0~1 比例
        let out_of_range = EvidenceQuality {
            accuracy: Some(1.4),
            ..EvidenceQuality::unknown()
        };
        assert!(!out_of_range.values_are_bounded());
        let sane = EvidenceQuality {
            accuracy: Some(0.95),
            completeness: Some(0.8),
            limitations: vec!["只有 3 个 GC 周期样本".into()],
            ..EvidenceQuality::unknown()
        };
        assert!(sane.values_are_bounded());
        assert!(sane.has_assessment());
        assert!(!EvidenceQuality::unknown().has_assessment());
    }

    #[test]
    fn same_origin_evidence_shares_group() {
        // §9.4 / §24.3 同源不得重复计数
        let a = EvidenceIndependence {
            origin_group: "gc-log-2026-11-28".into(),
            derived_from: None,
        };
        let same = EvidenceIndependence {
            origin_group: "gc-log-2026-11-28".into(),
            derived_from: Some(EvidenceId::new()),
        };
        let other = EvidenceIndependence {
            origin_group: "jfr-run-7".into(),
            derived_from: None,
        };
        assert!(a.shares_origin_with(&same));
        assert!(!a.shares_origin_with(&other));
    }

    #[test]
    fn provenance_ext_carries_section_24_2_fields() {
        // §24.2 计划 §0 裁定：以 kernel 版为基、补 asset_id / raw_record_id /
        // parser_version / transformation_version / parent_references。
        let source = crate::kernel::SourceMetadata {
            id: DataSourceId::new(),
            kind: SourceKind::GcLog,
            display_name: "gc.log".into(),
            schema_version: None,
            producer_version: None,
            parser_version: None,
            dataset_version: None,
            engine_version: None,
            quality: QualityState::Observed,
            size: None,
        };
        let expected_id = source.id;
        let base = Provenance {
            origin: crate::kernel::ProvenanceOrigin::Captured,
            source: Some(source),
            location: None,
            collected_at: Some(Box::new(timestamp(0))),
            note: None,
        };

        // source_id 不重复存字段，而是从 base 读。
        let mut ext = ProvenanceExt::new(base);
        assert_eq!(ext.source_id(), Some(&expected_id));
        // 新建时记录级字段全空：不得假装已溯源。
        assert!(!ext.record_traceability_is_complete());
        assert!(ext.asset_id.is_none() && ext.parent_references.is_empty());
        // §8.6 四段与 §24.2 记录级是两个独立判定，空对象两边都不成立。
        assert!(!ext.chain_is_complete());

        ext.asset_id = Some("asset-77".into());
        ext.raw_record_id = Some("event#1287".into());
        ext.parser_version = Some("jfr-chunk/0.3.0".into());
        ext.transformation_version = Some("normalize/1".into());
        assert!(
            ext.push_parent(
                EntityRef::new(crate::relation::EntityType::JvmInstance, "jvm-1").unwrap()
            ),
            "首个上游引用必须能加入"
        );
        assert!(ext.record_traceability_is_complete());

        // 同一引用不得重复计入上游集合。
        let again = EntityRef::new(crate::relation::EntityType::JvmInstance, "jvm-1").unwrap();
        assert!(!ext.push_parent(again.clone()));
        assert_eq!(ext.parent_references.len(), 1);
        assert!(ext
            .push_parent(EntityRef::new(crate::relation::EntityType::Thread, "thread-9").unwrap()));
        assert_eq!(ext.parent_references.len(), 2);

        // 五个必填位任缺其一都不算齐备（防「只看一个字段就放行」）。
        for missing in 0..5 {
            let mut broken = ext.clone();
            match missing {
                0 => broken.asset_id = None,
                1 => broken.raw_record_id = None,
                2 => broken.parser_version = None,
                3 => broken.transformation_version = None,
                _ => broken.parent_references.clear(),
            }
            assert!(
                !broken.record_traceability_is_complete(),
                "删除第 {missing} 项后仍判为齐备"
            );
        }
    }

    #[test]
    fn blank_text_does_not_count_as_traced() {
        // `Some("")` / 全空格在数据上等于没填，不能过得了记录级完整性判定。
        let base = Provenance {
            origin: crate::kernel::ProvenanceOrigin::Captured,
            source: Some(crate::kernel::SourceMetadata {
                id: DataSourceId::new(),
                kind: SourceKind::GcLog,
                display_name: "gc.log".into(),
                schema_version: None,
                producer_version: None,
                parser_version: None,
                dataset_version: None,
                engine_version: None,
                quality: QualityState::Observed,
                size: None,
            }),
            location: None,
            collected_at: Some(Box::new(timestamp(0))),
            note: None,
        };
        let mut ext = ProvenanceExt::new(base);
        ext.asset_id = Some("".into());
        ext.raw_record_id = Some("   ".into());
        ext.parser_version = Some("0.3.0".into());
        ext.transformation_version = Some("1".into());
        ext.parent_references
            .push(EntityRef::new(crate::relation::EntityType::Host, "h1").unwrap());
        assert!(!ext.record_traceability_is_complete());
        // 两个字段分别验证空串与全空格，避免 `filled` 只处理其中一种。
        assert!(!filled(&ext.asset_id));
        assert!(!filled(&ext.raw_record_id));
        assert!(filled(&ext.parser_version));
    }

    #[test]
    fn provenance_chain_must_reach_raw_data() {
        // §8.6
        let base = Provenance {
            origin: crate::kernel::ProvenanceOrigin::Captured,
            source: None,
            location: None,
            collected_at: Some(Box::new(timestamp(0))),
            note: None,
        };
        let partial = ProvenanceExt::new(base.clone());
        assert!(!partial.reaches_raw_data());
        assert!(!partial.chain_is_complete());
        let full = ProvenanceExt {
            raw_artifact: Some("gc.log".into()),
            normalized_reference: Some("dataset:12/unified_event:88".into()),
            analysis_result: Some(AnalysisResultId::new()),
            derivation: Some("按 §6.2 规则聚合 GC 暂停".into()),
            algorithm_version: Some(VersionInfo::new(VersionComponent::Engine, "0.1.0")),
            ..partial.clone()
        };
        assert!(full.reaches_raw_data());
        assert!(full.chain_is_complete());
        assert!(!partial.chain_is_complete());
    }

    #[test]
    fn inconclusive_outputs_are_first_class() {
        // §19.6 五种「无法定论」必须可表达
        assert_eq!(InconclusiveReason::SPEC_TAGS.len(), 5);
        for tag in InconclusiveReason::SPEC_TAGS {
            let parsed: InconclusiveReason =
                serde_json::from_str(&format!("\"{tag}\"")).expect("§19.6 取值必须可解析");
            assert!(InconclusiveReason::ALL.contains(&parsed), "{tag} 不在全集");
        }
        assert_eq!(InconclusiveReason::ALL.len(), 6);
    }

    #[test]
    fn confidence_is_not_a_probability() {
        // §19.3：本层不给任何「转成概率」的接口，只做分级（§19.2 五档复用 kernel）
        let five = [
            DiagnosticConfidenceLevel::VeryLow,
            DiagnosticConfidenceLevel::Low,
            DiagnosticConfidenceLevel::Medium,
            DiagnosticConfidenceLevel::High,
            DiagnosticConfidenceLevel::VeryHigh,
        ];
        assert_eq!(five.len(), 5);
        // §19.2 区间表逐条对齐：0.90~1.00 VERY_HIGH / 0.75~0.90 HIGH / 0.50~0.75 MEDIUM
        assert_eq!(
            Confidence::new(0.95).unwrap().level(),
            DiagnosticConfidenceLevel::VeryHigh
        );
        assert_eq!(
            Confidence::new(0.80).unwrap().level(),
            DiagnosticConfidenceLevel::High
        );
        assert_eq!(
            Confidence::new(0.60).unwrap().level(),
            DiagnosticConfidenceLevel::Medium
        );
        assert_eq!(
            Confidence::new(0.30).unwrap().level(),
            DiagnosticConfidenceLevel::Low
        );
        assert_eq!(
            Confidence::new(0.10).unwrap().level(),
            DiagnosticConfidenceLevel::VeryLow
        );
        assert!(!Confidence::new(0.4).unwrap().supports_conclusion());
        assert!(Confidence::new(0.55).unwrap().supports_conclusion());
    }

    #[test]
    fn finding_transitions_must_be_real_changes() {
        let noop = FindingTransition {
            finding_id: FindingId::new(),
            from: FindingStatus::New,
            to: FindingStatus::New,
            at: timestamp(1),
            actor: None,
        };
        assert!(!noop.is_real_change());
        let real = FindingTransition {
            to: FindingStatus::Investigating,
            actor: Some("agent:rule-12".into()),
            ..noop
        };
        assert!(real.is_real_change());
    }

    #[test]
    fn empty_title_or_source_evidence_is_refused() {
        assert!(Evidence::new(EvidenceId::new(), EvidenceType::GcEvidence, "", "gc.log").is_none());
        assert!(
            Evidence::new(EvidenceId::new(), EvidenceType::GcEvidence, "标题", " ").is_none(),
            "§8.5：无来源定位描述即拒绝构造"
        );
    }

    #[test]
    fn schema_version_present_on_diagnostic_objects() {
        assert_eq!(finding().schema_version.raw(), SCHEMA_VERSION);
        assert_eq!(
            evidence(EvidenceType::GcEvidence).schema_version.raw(),
            SCHEMA_VERSION
        );
    }
}
