//! 实体引用与关联关系（JPA-02-012 §24.1、JPA-02-011 §15~§16、ADR-002 D5）。
//!
//! 本模块最硬的一条约束来自 JPA-02-011 §15.5：
//!
//! > Temporal Correlation 与 Causal Relationship 必须使用不同的领域关系类型。
//! > 跨域关联引擎不得将时间重叠自动升级为因果关系。
//!
//! 落地方式是**结构性**而非纪律性的：[`CorrelationMetadata`] 同时携带
//! `relation_type` 与 `causal` 两个字段，并由
//! [`CorrelationMetadata::causality_is_consistent`] 断言
//! 「凡 `relation_type` 属于纯时间类，则 `causal` 必须为 `false`」。
//! 于是「把重叠写成因果」不是靠 code review 拦住，而是模型自己拒绝该记录合法化。
//!
//! **登记偏差**：JPA-02-011 §15.3 原文只列举 **10 项**关联元数据
//! （correlation_id / source_entity / target_entity / relation_type / time_window /
//! alignment_reference / correlation_method / confidence / uncertainty / provenance），
//! 而本计划 WP-P2-013 要求 **十一项**。第 11 项取为 `causal`——它正是 §15.5
//! 「必须使用不同关系类型」在数据层的落点，缺了它就无法表达「相关但不因果」。

use serde::{Deserialize, Serialize};

use crate::ids::RelationId;
use crate::kernel::{
    Confidence, DataSourceId, Duration, EventId, JvmInstanceId, Provenance, Timestamp,
};
use crate::temporal::{ComparableState, ObservationWindow};

/// 实体类型（JPA-02-012 §24.1 `EntityType`，**恰 18 值**）。
///
/// 该基数由 `tests/enum_cardinality.rs` 锁定：规范正文以代码块给出枚举，
/// 增减一个取值即属类型体系变更，必须显式修改测试而非静默通过。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EntityType {
    /// 应用
    Application,
    /// 部署
    Deployment,
    /// JVM 实例
    JvmInstance,
    /// 操作系统进程
    Process,
    /// 主机
    Host,
    /// 容器
    Container,
    /// 线程
    Thread,
    /// 类
    Class,
    /// 方法
    Method,
    /// Profile
    Profile,
    /// 调用链
    Trace,
    /// 调用片段
    Span,
    /// 事件
    Event,
    /// 指标
    Metric,
    /// 快照
    Snapshot,
    /// 分析结果
    AnalysisResult,
    /// 诊断发现
    Finding,
    /// 诊断证据
    Evidence,
    /// §24.1 未定义未知值；此处补一个 `Unknown` 以满足 §24.10 第 7 条「枚举必须支持未知值」。
    /// **注意**：`Unknown` 不在规范的 18 值之内，故 [`EntityType::SPEC_LEN`] 单独记为 18，
    /// 基数测试同时断言两者（18 个规范标签逐个可解析 + `ALL.len() == 19`）。
    #[default]
    #[serde(other)]
    Unknown,
}

impl EntityType {
    /// §24.1 原文列举的取值数（不含本层补充的 `Unknown`）。
    pub const SPEC_LEN: usize = 18;

    /// 全部取值（18 + `Unknown`）。
    pub const ALL: [EntityType; 19] = [
        EntityType::Unknown,
        EntityType::Application,
        EntityType::Deployment,
        EntityType::JvmInstance,
        EntityType::Process,
        EntityType::Host,
        EntityType::Container,
        EntityType::Thread,
        EntityType::Class,
        EntityType::Method,
        EntityType::Profile,
        EntityType::Trace,
        EntityType::Span,
        EntityType::Event,
        EntityType::Metric,
        EntityType::Snapshot,
        EntityType::AnalysisResult,
        EntityType::Finding,
        EntityType::Evidence,
    ];

    /// §24.1 的 18 个规范标签（基数测试的比对基准）。
    pub const SPEC_TAGS: [&'static str; 18] = [
        "APPLICATION",
        "DEPLOYMENT",
        "JVM_INSTANCE",
        "PROCESS",
        "HOST",
        "CONTAINER",
        "THREAD",
        "CLASS",
        "METHOD",
        "PROFILE",
        "TRACE",
        "SPAN",
        "EVENT",
        "METRIC",
        "SNAPSHOT",
        "ANALYSIS_RESULT",
        "FINDING",
        "EVIDENCE",
    ];

    /// 是否属于观测对象（观测对象不得被分析结论反向污染，JPA-02-012 §3.3）。
    pub const fn is_observation(self) -> bool {
        matches!(
            self,
            EntityType::Profile
                | EntityType::Trace
                | EntityType::Span
                | EntityType::Event
                | EntityType::Metric
                | EntityType::Snapshot
        )
    }

    /// 是否属于分析/诊断产物。
    pub const fn is_derived(self) -> bool {
        matches!(
            self,
            EntityType::AnalysisResult | EntityType::Finding | EntityType::Evidence
        )
    }
}

/// 实体引用（JPA-02-012 §24.1）。
///
/// §24.1 把 `entity_id` 写成 `String`，而 §24.10 第 1 条又要求「优先使用领域类型，
/// 避免全系统使用无语义字符串」。这里的取舍是：**引用层保留字符串**（因为 18 类实体的
/// ID 各自是不同类型，跨类引用无法用单一强类型），但强制要求 `scope` 用来标注
/// 该字符串来自哪个 ID 命名空间，从而避免「把 PID 当 thread_id」这类跨类误用。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EntityRef {
    /// 实体类型
    pub entity_type: EntityType,
    /// 实体标识（UUIDv7 字符串形式；跨类引用的统一承载）
    pub entity_id: String,
    /// 作用域标注（如 `jvm:<instance-id>`、`dataset:<id>`），无作用域时为 `None`
    pub scope: Option<String>,
}

impl EntityRef {
    /// 新建实体引用；空 ID 直接拒绝（引用无目标即断链）。
    pub fn new(entity_type: EntityType, entity_id: impl Into<String>) -> Option<Self> {
        let entity_id = entity_id.into();
        if entity_id.trim().is_empty() {
            return None;
        }
        Some(Self {
            entity_type,
            entity_id,
            scope: None,
        })
    }

    /// 以 JVM 实例作用域构造（线程/类/方法等实例内实体必须带作用域，§3.4）。
    pub fn in_jvm(
        entity_type: EntityType,
        entity_id: impl Into<String>,
        jvm_instance_id: JvmInstanceId,
    ) -> Option<Self> {
        Self::new(entity_type, entity_id).map(|mut reference| {
            reference.scope = Some(format!("jvm:{}", jvm_instance_id));
            reference
        })
    }

    /// 引用是否可用（类型已知且 ID 非空）。
    pub fn is_resolvable(&self) -> bool {
        self.entity_type != EntityType::Unknown && !self.entity_id.is_empty()
    }
}

/// 关联类型（JPA-02-011 §15.2 **六类**）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CorrelationType {
    /// 时间重叠
    TemporalOverlap,
    /// 时间先后
    TemporalPrecedence,
    /// 时间巧合（在同一时间窗内共同出现，**最弱**的一类）
    TemporalCoincidence,
    /// 时序相关（时间序列形态相关）
    TimeSeriesCorrelation,
    /// 序列关联（事件顺序上的伴生）
    SequenceAssociation,
    /// 窗口关联（同一聚合窗口内）
    WindowAssociation,
    /// 未分类
    #[default]
    #[serde(other)]
    Unknown,
}

impl CorrelationType {
    /// §15.2 原文列举的取值数（不含本层补充的 `Unknown`）。
    pub const SPEC_LEN: usize = 6;

    /// 全部取值（6 + `Unknown`）。
    pub const ALL: [CorrelationType; 7] = [
        CorrelationType::Unknown,
        CorrelationType::TemporalOverlap,
        CorrelationType::TemporalPrecedence,
        CorrelationType::TemporalCoincidence,
        CorrelationType::TimeSeriesCorrelation,
        CorrelationType::SequenceAssociation,
        CorrelationType::WindowAssociation,
    ];

    /// §15.2 的六个标签。
    pub const SPEC_TAGS: [&'static str; 6] = [
        "TEMPORAL_OVERLAP",
        "TEMPORAL_PRECEDENCE",
        "TEMPORAL_COINCIDENCE",
        "TIME_SERIES_CORRELATION",
        "SEQUENCE_ASSOCIATION",
        "WINDOW_ASSOCIATION",
    ];

    /// 是否属于 JPA-02-011 §15.2 的**时间关联**。
    ///
    /// §15.2 的标题就是「Temporal Correlation 支持」，其下列出的六个取值**全部**
    /// 是时间关联的子类，因此 `SEQUENCE_ASSOCIATION` 也在其中——它断言的是事件
    /// 先后序列，仍然是「基于时间关系建立的关联」（§15.1 定义）。
    ///
    /// 该判定是 §15.4/§15.5 闸门的唯一入口：漏掉任何一个 §15.2 类型，
    /// 就等于允许该类型绕过「时间相关性不得单独证明因果」的硬约束。
    /// 基数由 `tests/enum_cardinality.rs` 锁定。
    pub const fn is_temporal_correlation(self) -> bool {
        matches!(
            self,
            CorrelationType::TemporalOverlap
                | CorrelationType::TemporalPrecedence
                | CorrelationType::TemporalCoincidence
                | CorrelationType::TimeSeriesCorrelation
                | CorrelationType::SequenceAssociation
                | CorrelationType::WindowAssociation
        )
    }
}

/// 关联判定方法（§15.3 `correlation_method`；ADR-002 D5 要求「缺依据的关联不进模型」）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CorrelationMethod {
    /// 共享身份键（同一 `thread_id`/`trace_id` 直接对齐）
    IdentityKey,
    /// 时间区间重叠
    IntervalOverlap,
    /// 钟域映射后的时间对齐
    ClockMapped,
    /// 线程上下文（同线程内的先后事件）
    ThreadContext,
    /// 调用链父子关系
    CallHierarchy,
    /// 对象引用关系（支配树/引用链）
    ObjectReference,
    /// 统计共现（窗口内一起出现）
    StatisticalCooccurrence,
    /// 人工建立
    Manual,
    /// 未记录（不合格：方法缺失即无法复核）
    #[default]
    #[serde(other)]
    Unknown,
}

impl CorrelationMethod {
    /// 全部取值（8 类方法 + `Unknown`）。
    pub const ALL: [CorrelationMethod; 9] = [
        CorrelationMethod::Unknown,
        CorrelationMethod::IdentityKey,
        CorrelationMethod::IntervalOverlap,
        CorrelationMethod::ClockMapped,
        CorrelationMethod::ThreadContext,
        CorrelationMethod::CallHierarchy,
        CorrelationMethod::ObjectReference,
        CorrelationMethod::StatisticalCooccurrence,
        CorrelationMethod::Manual,
    ];

    /// 四类基础关联（身份/时间/线程/来源）对应的首选方法集合，用于 WP-P2-013 的分组。
    pub const fn is_deterministic(self) -> bool {
        matches!(
            self,
            CorrelationMethod::IdentityKey
                | CorrelationMethod::CallHierarchy
                | CorrelationMethod::ObjectReference
                | CorrelationMethod::ThreadContext
                | CorrelationMethod::Manual
        )
    }
}

/// 关联类别（WP-P2-013 的四类：身份 / 时间 / 线程 / 来源）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CorrelationClass {
    /// 身份关联
    Identity,
    /// 时间关联
    Temporal,
    /// 线程关联
    Thread,
    /// 来源关联
    Source,
    /// 未分类
    #[default]
    #[serde(other)]
    Unknown,
}

impl CorrelationClass {
    /// 全部取值（四类 + `Unknown`）。
    pub const ALL: [CorrelationClass; 5] = [
        CorrelationClass::Unknown,
        CorrelationClass::Identity,
        CorrelationClass::Temporal,
        CorrelationClass::Thread,
        CorrelationClass::Source,
    ];
}

/// 关联元数据（JPA-02-011 §15.3 十项 + `causal`，共 **11 项**）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CorrelationMetadata {
    /// 1/11 关联标识
    pub correlation_id: RelationId,
    /// 2/11 源实体
    pub source_entity: EntityRef,
    /// 3/11 目标实体
    pub target_entity: EntityRef,
    /// 4/11 关联类型
    pub relation_type: CorrelationType,
    /// 5/11 时间窗口
    pub time_window: Option<ObservationWindow>,
    /// 6/11 对齐参考（钟域；跨源关联必须说明以谁为基准）
    pub alignment_reference: Option<crate::kernel::ClockDomainId>,
    /// 7/11 判定方法
    pub correlation_method: CorrelationMethod,
    /// 8/11 置信度
    pub confidence: Confidence,
    /// 9/11 不确定度
    pub uncertainty: Option<Duration>,
    /// 10/11 溯源
    pub provenance: Option<Provenance>,
    /// 11/11 是否主张因果（§15.5 要求与时间关联分类型；纯时间关联必须为 `false`）
    pub causal: bool,
    /// 关联类别（WP-P2-013 四类分组用）
    pub class: CorrelationClass,
    /// 时间可比较性（ADR-002 D3 三态；不可确定时不得给出时间类关联）
    pub comparability: Option<ComparableState>,
}

impl CorrelationMetadata {
    /// 最小可用构造：三条实体信息 + 类型 + 方法 + 置信度，`causal` 一律为 `false`。
    ///
    /// 因果主张没有构造入口是有意的——它只能通过 [`CorrelationMetadata::assert_causal`]
    /// 显式改写，且改写后必须自己满足 [`CorrelationMetadata::causality_is_consistent`]
    /// （即 `relation_type` 不能是纯时间类）。
    pub fn new(
        correlation_id: RelationId,
        source_entity: EntityRef,
        target_entity: EntityRef,
        relation_type: CorrelationType,
        correlation_method: CorrelationMethod,
        confidence: Confidence,
    ) -> Self {
        Self {
            correlation_id,
            source_entity,
            target_entity,
            relation_type,
            time_window: None,
            alignment_reference: None,
            correlation_method,
            confidence,
            uncertainty: None,
            provenance: None,
            causal: false,
            class: Self::class_of(relation_type, correlation_method),
            comparability: None,
        }
    }

    /// 由关联类型与判定方法**确定性**地导出四类归属（WP-P2-013 的分组轴）。
    ///
    /// 这是全映射而非启发式：不涉及阈值、样本或概率，同样的输入永远得到同样的输出。
    /// 身份/线程方法优先，因为它们的语义比「落在同一时间窗」更强。
    fn class_of(
        relation_type: CorrelationType,
        correlation_method: CorrelationMethod,
    ) -> CorrelationClass {
        match correlation_method {
            CorrelationMethod::IdentityKey => CorrelationClass::Identity,
            CorrelationMethod::ThreadContext => CorrelationClass::Thread,
            _ if relation_type.is_temporal_correlation() => CorrelationClass::Temporal,
            _ => CorrelationClass::Unknown,
        }
    }

    /// 显式主张因果（§15.5 的分类型要求在此收口：调用后必须自查一致性）。
    pub fn assert_causal(&mut self) {
        self.causal = true;
    }

    /// 因果主张是否与关联类型一致（**§15.4/§15.5 的可断言形式**）。
    ///
    /// §15.5 要求「Temporal Correlation 与 Causal Relationship 必须使用不同的领域
    /// 关系类型」，而 [`CorrelationType`] 的全部合法取值都来自 §15.2 的时间关联六类，
    /// 所以一条 `CorrelationMetadata` 只要主张因果即不一致——这不是保守，而是类型
    /// 体系的直接推论：因果关系在本模型里根本没有可写入的 `relation_type`。
    /// `Unknown`（未记录类型）同样不放行。
    ///
    /// 保留 `relation_type` 分支而不是写成 `!self.causal`，是为了在 §15.2 将来
    /// 真的扩出非时间类型时仍然正确；因果关系本身属 JPA-01-011 §11，不在 P2 范围。
    pub fn causality_is_consistent(&self) -> bool {
        let temporal = match self.relation_type {
            // 类型未记录时更不可能支撑因果主张（ADR-002 D5「缺依据不进模型」）
            CorrelationType::Unknown => true,
            other => other.is_temporal_correlation(),
        };
        !(self.causal && temporal)
    }

    /// 该关联是否具备复核依据（ADR-002 D5：方法 + 置信度 + 溯源三者齐备）。
    pub fn has_evidence(&self) -> bool {
        self.correlation_method != CorrelationMethod::Unknown
            && self.confidence.value() > 0.0
            && self.provenance.is_some()
    }

    /// 两端实体是否真实存在且可解析（防止悬空关联，ADR-002 Q5 的判定口径）。
    pub fn endpoints_are_resolvable(&self) -> bool {
        self.source_entity.is_resolvable() && self.target_entity.is_resolvable()
    }

    /// 时间类关联是否建立在可确定的时间比较之上（§16.2 关联前提条件）。
    pub fn temporal_basis_is_sound(&self) -> bool {
        if !self.relation_type.is_temporal_correlation() {
            return true;
        }
        matches!(self.comparability, Some(state) if state.is_comparable())
    }
}

/// 事件级关联（ADR-002 D5 `EventLink` 六项齐备的硬性约束）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventLink {
    /// 起点事件
    pub from_event: EventId,
    /// 终点事件
    pub to_event: EventId,
    /// 关系类型
    pub relation: CorrelationType,
    /// 判定方法
    pub method: CorrelationMethod,
    /// 置信度
    pub confidence: Confidence,
    /// 依据说明（原文，不得为空）
    pub evidence: String,
}

impl EventLink {
    /// 六项是否齐备（缺依据的关联不进模型）。
    pub fn is_complete(&self) -> bool {
        self.from_event != self.to_event
            && self.relation != CorrelationType::Unknown
            && self.method != CorrelationMethod::Unknown
            && self.confidence.value() > 0.0
            && !self.evidence.trim().is_empty()
    }
}

/// 无关联记录（ADR-002 D5：「找不到」必须落盘）。
///
/// `candidate_count` 的意义是让下游能区分「一个候选都没有」与
/// 「有 11 个候选但证据不足」——前者是数据缺失，后者是判定保守。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnlinkedRecord {
    /// 未被关联的事件
    pub event_id: EventId,
    /// 事件类别
    pub event_type: crate::event::EventCategory,
    /// 未关联原因
    pub reason: UnlinkedReason,
    /// 候选数量
    pub candidate_count: u32,
    /// 记录时间
    pub recorded_at: Option<Timestamp>,
}

/// 未关联原因分类。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum UnlinkedReason {
    /// 没有任何候选
    NoCandidate,
    /// 有候选但证据不足
    InsufficientEvidence,
    /// 时间不可比较（钟域缺映射）
    TimeNotComparable,
    /// 身份不明确（跨实例同名）
    IdentityAmbiguous,
    /// 来源不支持该类关联
    SourceUnsupported,
    /// 未记录
    #[default]
    #[serde(other)]
    Unknown,
}

/// 领域关系及其基数（JPA-02-002 §18.1 核心关系表的代码化）。
///
/// 之所以把关系表放进领域层而不是只写在文档里：`storage` 的关系表外键约束与
/// `query` 的可达性推导都要以此为准，三处共用一个来源才不会各自漂移。
///
/// **为什么要同时保留 `*_name` 与 `*_type` 两套字段**——这是一处规范冲突的落地，
/// 必须显式记录而不是糊过去：
///
/// > JPA-02-002 §18.1 关系表的值域含
/// > `DeploymentUnit / RuntimeEnvironment / JDKDistribution / JVMImplementation /
/// > RuntimeConfiguration / RuntimeIdentity / RuntimeLifecycle`，
/// > 而 JPA-02-012 §24.1 的 `EntityType` **只有 18 个取值且不含上述任一项**
/// > （`EnvironmentSnapshot` 可映射为 `SNAPSHOT`）。
///
/// 两种处置方式里选了前者：
/// - 拒绝：给 `EntityType` 加值——**不采用**，因为 §24.1 的 18 值是序列化契约，
///   破坏它会让已落库数据与新读侧不一致，且基数测试正是为了拦住这种「顺手加一个」；
/// - 采用：关系表以**规范原文名**为主键（`domain_name` / `range_name`），
///   `EntityType` 映射作为可选的辅助字段（`domain` / `range`）。映射不到就是 `None`，
///   **绝不用 `Application` 之类的无关变体占位**——占位会让 `query` 的可达性推导得出错误结论。
///
/// 上述七类实体在本 Crate 内确实有领域类型（[`crate::application::DeploymentUnit`]、
/// [`crate::environment::RuntimeEnvironment`] 等），缺的只是 `EntityType` 标签；
/// 是否扩充 §24.1 属本体规范变更，需走 ADR，不在实现层自行决定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct IdentityRelation {
    /// 定义域的 §18.1 原文名
    pub domain_name: &'static str,
    /// 定义域映射到的 `EntityType`；§24.1 未定义时为 `None`
    pub domain: Option<EntityType>,
    /// 关系名（§18.1 原文）
    pub name: &'static str,
    /// 值域的 §18.1 原文名
    pub range_name: &'static str,
    /// 值域映射到的 `EntityType`；§24.1 未定义时为 `None`
    pub range: Option<EntityType>,
    /// 基数下界（以单个定义域实例为视角：「1:N」→ 1，「N:0..1」→ 0）
    pub min: u32,
    /// 基数上界（`None` 表示多；「N:1」→ `Some(1)`）
    pub max: Option<u32>,
    /// 是否为时间有效关系（§18.1「时间属性」列＝是）
    pub time_variant: bool,
}

impl IdentityRelation {
    /// 两端是否都能映射进 §24.1 的 `EntityType`（false 即该关系只能按原文名检索）。
    pub const fn is_typed(self) -> bool {
        self.domain.is_some() && self.range.is_some()
    }
}

/// §18.1 的十三条关系（逐行对齐原文表格）。
pub const IDENTITY_RELATIONS: [IdentityRelation; 13] = [
    IdentityRelation {
        domain_name: "Application",
        domain: Some(EntityType::Application),
        name: "hasDeployment",
        range_name: "Deployment",
        range: Some(EntityType::Deployment),
        min: 1,
        max: None,
        time_variant: true,
    },
    IdentityRelation {
        domain_name: "Deployment",
        domain: Some(EntityType::Deployment),
        name: "containsUnit",
        range_name: "DeploymentUnit",
        range: None,
        min: 1,
        max: None,
        time_variant: true,
    },
    IdentityRelation {
        domain_name: "DeploymentUnit",
        domain: None,
        name: "hostsRuntime",
        range_name: "JVMInstance",
        range: Some(EntityType::JvmInstance),
        min: 1,
        max: None,
        time_variant: true,
    },
    IdentityRelation {
        domain_name: "JVMInstance",
        domain: Some(EntityType::JvmInstance),
        name: "associatedWith",
        range_name: "Process",
        range: Some(EntityType::Process),
        min: 1,
        max: Some(1),
        time_variant: true,
    },
    IdentityRelation {
        domain_name: "Process",
        domain: Some(EntityType::Process),
        name: "runsOn",
        range_name: "Host",
        range: Some(EntityType::Host),
        min: 1,
        max: Some(1),
        time_variant: true,
    },
    IdentityRelation {
        domain_name: "Process",
        domain: Some(EntityType::Process),
        name: "runsIn",
        range_name: "Container",
        range: Some(EntityType::Container),
        min: 0,
        max: Some(1),
        time_variant: true,
    },
    IdentityRelation {
        domain_name: "JVMInstance",
        domain: Some(EntityType::JvmInstance),
        name: "usesEnvironment",
        range_name: "RuntimeEnvironment",
        range: None,
        min: 1,
        max: Some(1),
        time_variant: true,
    },
    IdentityRelation {
        domain_name: "RuntimeEnvironment",
        domain: None,
        name: "usesJDK",
        range_name: "JDKDistribution",
        range: None,
        min: 1,
        max: Some(1),
        time_variant: false,
    },
    IdentityRelation {
        domain_name: "RuntimeEnvironment",
        domain: None,
        name: "usesJVM",
        range_name: "JVMImplementation",
        range: None,
        min: 1,
        max: Some(1),
        time_variant: false,
    },
    IdentityRelation {
        domain_name: "JVMInstance",
        domain: Some(EntityType::JvmInstance),
        name: "hasConfiguration",
        range_name: "RuntimeConfiguration",
        range: None,
        min: 1,
        max: None,
        time_variant: true,
    },
    IdentityRelation {
        domain_name: "JVMInstance",
        domain: Some(EntityType::JvmInstance),
        name: "hasSnapshot",
        range_name: "EnvironmentSnapshot",
        range: Some(EntityType::Snapshot),
        min: 1,
        max: None,
        time_variant: true,
    },
    IdentityRelation {
        domain_name: "JVMInstance",
        domain: Some(EntityType::JvmInstance),
        name: "hasIdentity",
        range_name: "RuntimeIdentity",
        range: None,
        min: 1,
        max: None,
        time_variant: true,
    },
    IdentityRelation {
        domain_name: "JVMInstance",
        domain: Some(EntityType::JvmInstance),
        name: "hasLifecycle",
        range_name: "RuntimeLifecycle",
        range: None,
        min: 1,
        max: None,
        time_variant: true,
    },
];

/// §18.1 中值域**不在** §24.1 `EntityType` 内的关系条数（漂移哨兵）。
///
/// 该常量存在的意义不是文档：`tests/enum_cardinality.rs` 同时断言
/// 「实际统计值 == [`UNMAPPED_RANGE_RELATIONS_EXPECTED`]」，而后者写死为 7
/// （containsUnit / usesEnvironment / usesJDK / usesJVM / hasConfiguration /
/// hasIdentity / hasLifecycle，即 JPA-02-002 §18.1 里值域落在 DeploymentUnit、
/// RuntimeEnvironment、JDKDistribution、JVMImplementation、RuntimeConfiguration、
/// RuntimeIdentity、RuntimeLifecycle 这七类上的关系——它们都不在 §24.1 的 18 个
/// `EntityType` 内）。
/// 若将来 §24.1 扩充了 `EntityType`（走 ADR），统计值会变化而常量不变，
/// 测试即失败，强制开发者同步更新关系表映射与偏差登记，
/// 而不是留下「文档说改了、代码没改」的裂缝。
pub const UNMAPPED_RANGE_RELATIONS_EXPECTED: usize = 7;

/// 实际统计当前关系表中值域无法映射的条数。
pub fn unmapped_range_relations() -> usize {
    IDENTITY_RELATIONS
        .iter()
        .filter(|relation| relation.range.is_none())
        .count()
}

/// 跨数据源关联的前提条件（JPA-02-011 §16.2）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssociationPreconditions {
    /// 两侧是否已归属同一 JVM 实例（不同实例的同名线程不可关联）
    pub same_jvm_instance: Option<bool>,
    /// 时间是否可比较（三态）
    pub time_comparable: ComparableState,
    /// 身份是否已解析
    pub identity_resolved: bool,
    /// 来源标识
    pub source: DataSourceId,
}

impl AssociationPreconditions {
    /// 前提是否满足（§16.2：任一不满足即不得建立关联，而不是降级关联）。
    pub fn are_satisfied(&self) -> bool {
        self.time_comparable.is_comparable()
            && self.identity_resolved
            && self.same_jvm_instance != Some(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::EventCategory;
    use crate::kernel::ClockDomainId;

    fn reference(kind: EntityType, id: &str) -> EntityRef {
        EntityRef::new(kind, id).expect("非空 ID")
    }

    fn correlation(relation: CorrelationType, method: CorrelationMethod) -> CorrelationMetadata {
        CorrelationMetadata::new(
            RelationId::new(),
            reference(EntityType::Event, "e-1"),
            reference(EntityType::Snapshot, "g-1"),
            relation,
            method,
            Confidence::new(0.62).unwrap(),
        )
    }

    #[test]
    fn entity_type_has_exactly_eighteen_spec_values() {
        // §24.1 的硬基数：这是最容易被人「顺手加一个」破坏的契约
        assert_eq!(EntityType::SPEC_TAGS.len(), EntityType::SPEC_LEN);
        assert_eq!(EntityType::ALL.len(), EntityType::SPEC_LEN + 1, "+ Unknown");
        for tag in EntityType::SPEC_TAGS {
            let parsed: EntityType =
                serde_json::from_str(&format!("\"{tag}\"")).expect("§24.1 取值必须可解析");
            assert_ne!(parsed, EntityType::Unknown, "{tag} 被 Unknown 吞掉");
        }
        assert_eq!(
            serde_json::from_str::<EntityType>("\"VIRTUAL_THREAD\"").unwrap(),
            EntityType::Unknown,
            "§24.10 第 7 条：未知值必须可容纳"
        );
    }

    #[test]
    fn correlation_types_are_six_plus_unknown() {
        assert_eq!(CorrelationType::SPEC_TAGS.len(), CorrelationType::SPEC_LEN);
        assert_eq!(CorrelationType::ALL.len(), 7);
        assert!(CorrelationType::TemporalCoincidence.is_temporal_correlation());
        assert!(CorrelationType::TemporalOverlap.is_temporal_correlation());
        // §15.2 列在 Temporal Correlation 之下，故序列关联同样受 §15.4 四禁约束
        assert!(CorrelationType::SequenceAssociation.is_temporal_correlation());
        // 六类全部受约束，只有兜底值不属于任何关联类型
        let constrained = CorrelationType::ALL
            .iter()
            .filter(|value| value.is_temporal_correlation())
            .count();
        assert_eq!(constrained, CorrelationType::SPEC_TAGS.len());
        assert!(!CorrelationType::Unknown.is_temporal_correlation());
    }

    #[test]
    fn temporal_overlap_can_never_claim_causality() {
        // §15.4/§15.5 的核心断言：仅有重叠时结论只能是 TEMPORAL_COINCIDENCE 且 causal == false
        let mut record = correlation(
            CorrelationType::TemporalCoincidence,
            CorrelationMethod::IntervalOverlap,
        );
        assert!(!record.causal, "构造默认不主张因果");
        assert!(record.causality_is_consistent());

        record.assert_causal();
        assert!(
            !record.causality_is_consistent(),
            "把时间巧合升级为因果必须被模型判为不一致"
        );
    }

    #[test]
    fn no_correlation_record_can_legitimately_claim_causality() {
        // §15.5「必须使用不同的领域关系类型」+ CorrelationType 取值域全为时间关联
        // ⇒ 本模型里任何因果主张都不成立，包括非时间法的判定依据（CallHierarchy）。
        // 该测试是「闸门没有被悄悄开一条缝」的证据。
        for relation_type in CorrelationType::ALL {
            for method in CorrelationMethod::ALL {
                let mut record = correlation(relation_type, method);
                assert!(
                    record.causality_is_consistent(),
                    "默认不主张因果：{relation_type:?} + {method:?}"
                );
                record.assert_causal();
                assert!(
                    !record.causality_is_consistent(),
                    "{relation_type:?} + {method:?} 竟被允许主张因果，违 §15.5"
                );
            }
        }
    }

    #[test]
    fn metadata_carries_eleven_fields() {
        // 计划 WP-P2-013 要求的十一项元数据逐项存在（§15.3 十项 + causal）
        let record = correlation(
            CorrelationType::TemporalOverlap,
            CorrelationMethod::ClockMapped,
        );
        let _ = (
            &record.correlation_id,
            &record.source_entity,
            &record.target_entity,
            record.relation_type,
            &record.time_window,
            &record.alignment_reference,
            record.correlation_method,
            record.confidence,
            &record.uncertainty,
            &record.provenance,
            record.causal,
        );
        assert!(!record.has_evidence(), "缺 provenance 即缺复核依据");
    }

    #[test]
    fn temporal_correlation_needs_comparable_time() {
        let mut record = correlation(
            CorrelationType::TemporalOverlap,
            CorrelationMethod::IdentityKey,
        );
        assert!(
            !record.temporal_basis_is_sound(),
            "未表态可比较性即不可成立"
        );
        record.comparability = Some(ComparableState::Mapped);
        assert!(record.temporal_basis_is_sound());
        record.comparability = Some(ComparableState::Indeterminate(
            crate::kernel::IndeterminateReason::NoClockMapping,
        ));
        assert!(!record.temporal_basis_is_sound());
    }

    #[test]
    fn reference_rejects_empty_target() {
        assert!(EntityRef::new(EntityType::Thread, "").is_none());
        assert!(EntityRef::new(EntityType::Thread, "  ").is_none());
        assert!(reference(EntityType::Thread, "t-1").is_resolvable());
        assert!(!EntityRef {
            entity_type: EntityType::Unknown,
            entity_id: "x".into(),
            scope: None,
        }
        .is_resolvable());
    }

    #[test]
    fn jvm_scoped_reference_keeps_scope() {
        let jvm = JvmInstanceId::new();
        let scoped = EntityRef::in_jvm(EntityType::Thread, "21", jvm).unwrap();
        assert_eq!(scoped.scope, Some(format!("jvm:{jvm}")));
    }

    #[test]
    fn event_link_requires_all_six_parts() {
        let base = EventLink {
            from_event: EventId::new(),
            to_event: EventId::new(),
            relation: CorrelationType::SequenceAssociation,
            method: CorrelationMethod::ThreadContext,
            confidence: Confidence::new(0.88).unwrap(),
            evidence: "同一线程内前后相邻".into(),
        };
        assert!(base.is_complete());
        let self_link = EventLink {
            to_event: base.from_event,
            ..base.clone()
        };
        assert!(!self_link.is_complete(), "自关联不是关联");
        let no_evidence = EventLink {
            evidence: "  ".into(),
            ..base.clone()
        };
        assert!(!no_evidence.is_complete());
        let no_method = EventLink {
            method: CorrelationMethod::Unknown,
            ..base
        };
        assert!(!no_method.is_complete());
    }

    #[test]
    fn unlinked_records_are_first_class() {
        // ADR-002 D5：「找不到」必须落盘，且区分无候选与证据不足
        let none_found = UnlinkedRecord {
            event_id: EventId::new(),
            event_type: EventCategory::GcEvent,
            reason: UnlinkedReason::NoCandidate,
            candidate_count: 0,
            recorded_at: None,
        };
        let ambiguous = UnlinkedRecord {
            reason: UnlinkedReason::InsufficientEvidence,
            candidate_count: 11,
            ..none_found.clone()
        };
        assert_eq!(none_found.candidate_count, 0);
        assert_eq!(ambiguous.candidate_count, 11);
        assert_ne!(none_found.reason, ambiguous.reason);
    }

    #[test]
    fn identity_relations_cover_spec_rows() {
        // §18.1 十三条
        assert_eq!(IDENTITY_RELATIONS.len(), 13);
        let jvm_to_process = IDENTITY_RELATIONS
            .iter()
            .find(|relation| relation.name == "associatedWith")
            .expect("§18.1 必须有 JVM↔Process");
        assert_eq!(jvm_to_process.max, Some(1), "1:1 关系");
        assert!(jvm_to_process.time_variant);
        let runs_in = IDENTITY_RELATIONS
            .iter()
            .find(|relation| relation.name == "runsIn")
            .expect("§18.1 必须有 Process→Container");
        assert_eq!(runs_in.min, 0, "N:0..1");
        // §18.1 原文的关系名一个都不能少
        for name in [
            "hasDeployment",
            "containsUnit",
            "hostsRuntime",
            "associatedWith",
            "runsOn",
            "runsIn",
            "usesEnvironment",
            "usesJDK",
            "usesJVM",
            "hasConfiguration",
            "hasSnapshot",
            "hasIdentity",
            "hasLifecycle",
        ] {
            assert!(
                IDENTITY_RELATIONS.iter().any(|r| r.name == name),
                "§18.1 缺少关系 {name}"
            );
        }
    }

    #[test]
    fn relation_table_does_not_fake_entity_types() {
        // §18.1 的值域有七类不在 §24.1 的 18 个 EntityType 内。
        // 这里锁定「无法映射」的条数，防止有人为了让字段非 None 而拿无关变体占位。
        assert_eq!(
            unmapped_range_relations(),
            UNMAPPED_RANGE_RELATIONS_EXPECTED,
            "关系表的值域映射与 §24.1 基数发生漂移"
        );
        for relation in IDENTITY_RELATIONS.iter().filter(|r| r.range.is_none()) {
            assert!(
                !relation.range_name.eq_ignore_ascii_case("Application"),
                "{} 的值域不得用 Application 占位",
                relation.name
            );
        }
        // usesJDK / usesJVM 在原文里是「否」（不随时间变化），与 hasSnapshot 的「是」相对
        let uses_jdk = IDENTITY_RELATIONS
            .iter()
            .find(|r| r.name == "usesJDK")
            .expect("§18.1 必须有 usesJDK");
        assert!(!uses_jdk.time_variant);
        let uses_env = IDENTITY_RELATIONS
            .iter()
            .find(|r| r.name == "usesEnvironment")
            .expect("§18.1 必须有 usesEnvironment");
        assert!(uses_env.time_variant);
    }

    #[test]
    fn preconditions_block_uncomparable_association() {
        let mut preconditions = AssociationPreconditions {
            same_jvm_instance: Some(true),
            time_comparable: ComparableState::Indeterminate(
                crate::kernel::IndeterminateReason::UncertaintyOverlap,
            ),
            identity_resolved: true,
            source: DataSourceId::new(),
        };
        assert!(!preconditions.are_satisfied());
        preconditions.time_comparable = ComparableState::Direct;
        assert!(preconditions.are_satisfied());
        // 跨实例（Some(false)）必须拦下，§16.2 与 ADR-002 D5 的理由
        preconditions.same_jvm_instance = Some(false);
        assert!(!preconditions.are_satisfied());
        preconditions.same_jvm_instance = None;
        assert!(preconditions.are_satisfied(), "未知不等同跨实例");
    }

    #[test]
    fn observation_scope_alignment_reference_is_optional() {
        let mut record = correlation(
            CorrelationType::WindowAssociation,
            CorrelationMethod::StatisticalCooccurrence,
        );
        assert_eq!(record.alignment_reference, None);
        record.alignment_reference = Some(ClockDomainId::host_wall_clock());
        assert_eq!(record.class, CorrelationClass::Temporal);
        assert_eq!(CorrelationClass::ALL.len(), 5);
    }
}
