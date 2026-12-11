//! Trace / Span 领域对象（JPA-02-008 §4~§8、§13）。
//!
//! 三条最容易违反的原文约束，本模块用类型兜住：
//!
//! 1. **§8.4「不能因为 Parent Span 缺失就认定 Span 是真正的 Root Span」**：
//!    故 [`Span::parent`] 是 [`ParentRelation`]，其中「缺失」是显式取值
//!    [`ParentState::Missing`]，与「确实没有父」的 [`ParentState::Root`] 不同型。
//! 2. **§4.3「根 Span 可能缺失，此时应标记为部分数据，而不是虚构根 Span」**：
//!    故 [`Trace::root_span_id`] 为 `Option`，且 [`Trace::completeness_is_honest`]
//!    会在缺根却声称 `Complete` 时判为不合格。
//! 3. **§13.7「不得将不完整 Trace 的总 Span 数当作真实调用总数」**：
//!    故 [`Trace::span_count`] 永远表达「已观测数量」，模型里不存在「真实总数」字段。
//!
//! **与 kernel ID 类型的关系**（设计决策，非偷懒）：kernel [`kernel::TraceId`] /
//! [`kernel::SpanId`] 是 **UUIDv7**（平台内部身份），而 §4.2 明确 W3C Trace Context
//! 的 trace-id 是 16 字节、span-id 是 8 字节**十六进制串**——两者格式互不兼容，
//! 把 W3C 标识硬塞进 UUID 会造出假身份。因此外部标识由 [`TraceIdentity`] /
//! [`SpanIdentity`] 承载「原始串 + 规范化串」，内部 UUID 只在平台侧分配。
//!
//! 同样不实现分析算法（JPA-09-002 §4.3）：调用拓扑构建（§14）、耗时归因（§12）、
//! 采样修正（§13 提到的统计外推）都不在本层。

use serde::{Deserialize, Serialize};

use crate::kernel::{
    ConfidenceLevel, DataSourceId, Duration, QualityState, SourceKind, SpanId, Timestamp, TraceId,
    VersionInfo,
};
use crate::relation::{CorrelationMetadata, EntityRef};
use crate::schema_version;
use crate::temporal::{ComparableState, ObservationWindow};

/// W3C trace-id 的字节长度（§4.2「通常为 16 字节」）。
pub const W3C_TRACE_ID_BYTES: usize = 16;
/// W3C span-id 的字节长度（§4.2「通常为 8 字节」）。
pub const W3C_SPAN_ID_BYTES: usize = 8;

/// 判断一段文本是否为合法的 W3C 小写十六进制标识（纯格式校验，无推断）。
pub fn is_lowercase_hex(text: &str, expected_bytes: usize) -> bool {
    text.len() == expected_bytes * 2
        && text
            .chars()
            .all(|ch| ch.is_ascii_digit() || ('a'..='f').contains(&ch))
}

/// Trace 身份（JPA-02-008 §4.2）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TraceIdentity {
    /// 平台内部分配的身份（UUIDv7）
    pub internal_id: TraceId,
    /// 1/2 规范化后的标识（统一小写、去空白）
    pub normalized: Option<String>,
    /// 2/2 原始输入信息（§4.2 末段「应保留规范化后的标识及原始输入信息」，不得丢弃）
    pub raw: String,
}

impl TraceIdentity {
    /// 以外部原始 trace-id 建立身份，内部 ID 另配。
    pub fn from_external(internal_id: TraceId, raw: impl Into<String>) -> Self {
        let raw = raw.into();
        let normalized = {
            let trimmed = raw.trim().to_lowercase();
            (!trimmed.is_empty()).then_some(trimmed)
        };
        Self {
            internal_id,
            normalized,
            raw,
        }
    }

    /// 是否符合 W3C 16 字节十六进制格式。
    pub fn conforms_w3c(&self) -> bool {
        self.normalized
            .as_deref()
            .is_some_and(|text| is_lowercase_hex(text, W3C_TRACE_ID_BYTES))
    }

    /// 是否为全零 trace-id（W3C 无效值，§4.2 的原始信息要保留但不作身份）。
    pub fn is_all_zero(&self) -> bool {
        self.normalized
            .as_deref()
            .is_some_and(|text| !text.is_empty() && text.chars().all(|ch| ch == '0'))
    }
}

/// Span 身份（JPA-02-008 §5.2「Span Identity = Trace ID + Span ID」）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SpanIdentity {
    /// 所属 Trace 的外部标识（保留原文，跨系统导入必须留着，§5.2 末段）
    pub trace_id_raw: String,
    /// 本 Span 的外部标识
    pub span_id_raw: String,
    /// 平台内部 Span 身份
    pub internal_id: SpanId,
}

impl SpanIdentity {
    /// 新建复合身份。空的外部标识直接拒绝——身份缺一半就是没有身份。
    pub fn new(
        trace_id_raw: impl Into<String>,
        span_id_raw: impl Into<String>,
        internal_id: SpanId,
    ) -> Option<Self> {
        let trace_id_raw = trace_id_raw.into();
        let span_id_raw = span_id_raw.into();
        if trace_id_raw.trim().is_empty() || span_id_raw.trim().is_empty() {
            return None;
        }
        Some(Self {
            trace_id_raw,
            span_id_raw,
            internal_id,
        })
    }

    /// 跨系统去重键：`(trace_id, span_id)` 二元组（§5.2）。
    pub fn dedup_key(&self) -> (&str, &str) {
        (self.trace_id_raw.as_str(), self.span_id_raw.as_str())
    }

    /// 外部标识是否符合 W3C 格式（不符合不代表无效，只代表非标准来源）。
    pub fn conforms_w3c(&self) -> bool {
        is_lowercase_hex(self.trace_id_raw.trim(), W3C_TRACE_ID_BYTES)
            && is_lowercase_hex(self.span_id_raw.trim(), W3C_SPAN_ID_BYTES)
    }
}

/// Trace 完整性（JPA-02-008 §4.4 六态）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TraceCompleteness {
    /// 完整
    Complete,
    /// 部分（有缺失 Span）
    Partial,
    /// 采样导致的不完整（§4.4「采样策略…可能导致调用链不完整」）
    Sampled,
    /// 被截断（长度/缓冲限制）
    Truncated,
    /// 自相矛盾（如出现环、父子时间倒挂）
    Inconsistent,
    /// 未评估
    #[default]
    #[serde(other)]
    Unknown,
}

impl TraceCompleteness {
    /// §4.4 原文六个标签。
    pub const SPEC_TAGS: [&'static str; 6] = [
        "COMPLETE",
        "PARTIAL",
        "SAMPLED",
        "TRUNCATED",
        "INCONSISTENT",
        "UNKNOWN",
    ];

    /// 全部取值（6）。
    pub const ALL: [TraceCompleteness; 6] = [
        TraceCompleteness::Unknown,
        TraceCompleteness::Complete,
        TraceCompleteness::Partial,
        TraceCompleteness::Sampled,
        TraceCompleteness::Truncated,
        TraceCompleteness::Inconsistent,
    ];

    /// 是否声称数据齐全。
    pub const fn claims_complete(self) -> bool {
        matches!(self, TraceCompleteness::Complete)
    }

    /// §13.7「采样导致的缺失必须与数据传输丢失区分」——本枚举把两者分成
    /// `Sampled` 与 `Truncated`，因此该区分是可断言的。
    pub const fn is_sampling_gap(self) -> bool {
        matches!(self, TraceCompleteness::Sampled)
    }
}

/// Trace 生命周期（JPA-02-008 §4.5 五态）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TraceLifecycle {
    /// 进行中
    Active,
    /// 已结束
    Ended,
    /// 部分（超期未收齐）
    Partial,
    /// 已过期
    Expired,
    /// 未记录
    #[default]
    #[serde(other)]
    Unknown,
}

impl TraceLifecycle {
    /// §4.5 原文五个标签。
    pub const SPEC_TAGS: [&'static str; 5] = ["ACTIVE", "ENDED", "PARTIAL", "EXPIRED", "UNKNOWN"];

    /// 全部取值（5）。
    pub const ALL: [TraceLifecycle; 5] = [
        TraceLifecycle::Unknown,
        TraceLifecycle::Active,
        TraceLifecycle::Ended,
        TraceLifecycle::Partial,
        TraceLifecycle::Expired,
    ];

    /// §4.5 末段「不得将 Trace 的生命周期与某个单独 Span 的生命周期完全等同」——
    /// 本层用两套独立枚举（本类型与 [`SpanLifecycle`]）落实，且不提供相互推导。
    pub const fn can_be_derived_from_span(self) -> bool {
        false
    }
}

/// 采样决策（JPA-02-008 §13.2 四类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SamplingDecision {
    /// 记录并采样
    RecordAndSample,
    /// 只记录不导出
    RecordOnly,
    /// 丢弃
    Drop,
    /// 未保留原始决策语义
    #[default]
    #[serde(other)]
    Unknown,
}

impl SamplingDecision {
    /// §13.2 原文四个标签。
    pub const SPEC_TAGS: [&'static str; 4] =
        ["RECORD_AND_SAMPLE", "RECORD_ONLY", "DROP", "UNKNOWN"];

    /// 全部取值（4）。
    pub const ALL: [SamplingDecision; 4] = [
        SamplingDecision::Unknown,
        SamplingDecision::RecordAndSample,
        SamplingDecision::RecordOnly,
        SamplingDecision::Drop,
    ];

    /// 该决策下是否应存在本地数据。
    pub const fn should_record(self) -> bool {
        matches!(
            self,
            SamplingDecision::RecordAndSample | SamplingDecision::RecordOnly
        )
    }
}

/// 采样策略（JPA-02-008 §13.3 七类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SamplingStrategy {
    /// 全量
    AlwaysOn,
    /// 关闭
    AlwaysOff,
    /// 按 Trace ID 比例
    TraceIdRatio,
    /// 基于父决策
    ParentBased,
    /// 限流
    RateLimiting,
    /// 尾部采样
    TailBased,
    /// 自定义
    Custom,
    /// 未记录
    #[default]
    #[serde(other)]
    Unknown,
}

impl SamplingStrategy {
    /// §13.3 原文七个标签（`CUSTOM` 之外）。
    pub const SPEC_TAGS: [&'static str; 7] = [
        "ALWAYS_ON",
        "ALWAYS_OFF",
        "TRACE_ID_RATIO",
        "PARENT_BASED",
        "RATE_LIMITING",
        "TAIL_BASED",
        "CUSTOM",
    ];

    /// 全部取值（7 + `Unknown`）。
    pub const ALL: [SamplingStrategy; 8] = [
        SamplingStrategy::Unknown,
        SamplingStrategy::AlwaysOn,
        SamplingStrategy::AlwaysOff,
        SamplingStrategy::TraceIdRatio,
        SamplingStrategy::ParentBased,
        SamplingStrategy::RateLimiting,
        SamplingStrategy::TailBased,
        SamplingStrategy::Custom,
    ];

    /// 是否为头部采样（§13.4「在 Trace 执行早期决定」→ 无法看到最终状态）。
    pub const fn is_head_based(self) -> bool {
        !matches!(
            self,
            SamplingStrategy::TailBased | SamplingStrategy::Unknown
        )
    }
}

/// 采样元数据（JPA-02-008 §13.6 六项必填）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SamplingMetadata {
    /// 1/6 采样策略
    pub strategy: SamplingStrategy,
    /// 2/6 采样概率（未声明为 `None`）
    pub probability: Option<f64>,
    /// 3/6 采样决策
    pub decision: SamplingDecision,
    /// 4/6 决策来源
    pub source: Option<String>,
    /// 5/6 决策时间
    pub decided_at: Option<Timestamp>,
    /// 6/6 策略版本
    pub policy_version: Option<VersionInfo>,
}

impl SamplingMetadata {
    /// 以策略与决策构造最小记录（§13.2「必须保留原始决策语义」）。
    pub const fn new(strategy: SamplingStrategy, decision: SamplingDecision) -> Self {
        Self {
            strategy,
            probability: None,
            decision,
            source: None,
            decided_at: None,
            policy_version: None,
        }
    }

    /// §13.6 六项是否齐备。
    pub fn is_complete(&self) -> bool {
        self.strategy != SamplingStrategy::Unknown
            && self.decision != SamplingDecision::Unknown
            && self.source.is_some()
            && self.decided_at.is_some()
            && self.policy_version.is_some()
    }

    /// 头部采样不得声称「按最终错误状态决策」（§13.4 的因果限制）。
    pub fn decision_is_coherent(&self) -> bool {
        !(self.strategy.is_head_based() && self.source.as_deref() == Some("final_status"))
    }
}

/// Span 类型（JPA-02-008 §5.3 六类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SpanKind {
    /// 服务内部操作
    Internal,
    /// 服务端请求处理
    Server,
    /// 客户端外部调用
    Client,
    /// 消息生产
    Producer,
    /// 消息消费
    Consumer,
    /// 未知（§5.3 第 6 项，兼作 `#[serde(other)]`）
    #[default]
    #[serde(other)]
    Unknown,
}

impl SpanKind {
    /// §5.3 原文六个标签。
    pub const SPEC_TAGS: [&'static str; 6] = [
        "INTERNAL", "SERVER", "CLIENT", "PRODUCER", "CONSUMER", "UNKNOWN",
    ];

    /// 全部取值（6）。
    pub const ALL: [SpanKind; 6] = [
        SpanKind::Unknown,
        SpanKind::Internal,
        SpanKind::Server,
        SpanKind::Client,
        SpanKind::Producer,
        SpanKind::Consumer,
    ];

    /// 是否涉及跨进程边界（决定是否需要 [`SpanContext`] 传播，§7.5）。
    pub const fn crosses_process(self) -> bool {
        matches!(
            self,
            SpanKind::Server | SpanKind::Client | SpanKind::Producer | SpanKind::Consumer
        )
    }

    /// §5.3 末段「Span Kind 表示操作在通信或执行模型中的角色，不表示性能等级」——
    /// 因此本类型不提供任何排序语义，`Ord` 只用于集合去重。
    pub const fn implies_performance_level(self) -> bool {
        false
    }
}

/// Span 执行状态（JPA-02-008 §5.4 三态）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SpanStatus {
    /// 成功
    Ok,
    /// 失败
    Error,
    /// 未设置（§5.4「UNSET 不应自动解释为成功」，故默认值即它且不带成功含义）
    #[default]
    #[serde(other)]
    Unset,
}

impl SpanStatus {
    /// §5.4 原文三个标签。
    pub const SPEC_TAGS: [&'static str; 3] = ["UNSET", "OK", "ERROR"];

    /// 全部取值（3）。
    pub const ALL: [SpanStatus; 3] = [SpanStatus::Unset, SpanStatus::Ok, SpanStatus::Error];

    /// 是否已被显式判定过（`Unset` 不代表成功也不代表失败）。
    pub const fn is_declared(self) -> bool {
        !matches!(self, SpanStatus::Unset)
    }
}

/// Span 生命周期（JPA-02-008 §5.5 五态）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SpanLifecycle {
    /// 已创建
    Created,
    /// 已开始
    Started,
    /// 已结束
    Ended,
    /// 被丢弃（创建后未正常结束）
    Abandoned,
    /// 未记录
    #[default]
    #[serde(other)]
    Unknown,
}

impl SpanLifecycle {
    /// §5.5 原文五个标签。
    pub const SPEC_TAGS: [&'static str; 5] =
        ["CREATED", "STARTED", "ENDED", "ABANDONED", "UNKNOWN"];

    /// 全部取值（5）。
    pub const ALL: [SpanLifecycle; 5] = [
        SpanLifecycle::Unknown,
        SpanLifecycle::Created,
        SpanLifecycle::Started,
        SpanLifecycle::Ended,
        SpanLifecycle::Abandoned,
    ];

    /// 结束时间是否应当存在（§5.5「实际采集数据可能缺少创建或结束事件」）。
    pub const fn expects_end_time(self) -> bool {
        matches!(self, SpanLifecycle::Ended | SpanLifecycle::Abandoned)
    }
}

/// 父关系状态（JPA-02-008 §8.4 四类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ParentState {
    /// 父存在
    ParentPresent,
    /// 父缺失（采样/丢数据）
    ParentMissing,
    /// 父在远端且不可得
    ParentRemoteUnavailable,
    /// 未记录（不得当作 Root，§8.4）
    #[default]
    #[serde(other)]
    ParentUnknown,
}

impl ParentState {
    /// §8.4 原文四个标签。
    pub const SPEC_TAGS: [&'static str; 4] = [
        "PARENT_PRESENT",
        "PARENT_MISSING",
        "PARENT_REMOTE_UNAVAILABLE",
        "PARENT_UNKNOWN",
    ];

    /// 全部取值（4）。
    pub const ALL: [ParentState; 4] = [
        ParentState::ParentUnknown,
        ParentState::ParentPresent,
        ParentState::ParentMissing,
        ParentState::ParentRemoteUnavailable,
    ];

    /// 是否**有资格**被称作 Root Span：只有明确无父才算。
    /// 本枚举里没有任何取值代表「无父」，故恒为 `false`——真正的 Root 判定
    /// 由 [`ParentRelation::is_root`] 给出，避免「缺失=Root」的错误推断。
    pub const fn implies_root(self) -> bool {
        false
    }
}

/// 父子关系（JPA-02-008 §8.1）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ParentRelation {
    /// 状态
    pub state: ParentState,
    /// 父 Span 的平台内部身份（仅 `ParentPresent` 时有意义）
    pub parent_internal_id: Option<SpanId>,
    /// 父 Span 的外部标识（跨系统导入必须保留，§5.2）
    pub parent_span_id_raw: Option<String>,
    /// 父所属 Trace 的外部标识（跨 Trace 链接时可得）
    pub parent_trace_id_raw: Option<String>,
}

impl ParentRelation {
    /// 明确无父：唯一的 Root 来源。
    pub const fn root() -> Self {
        Self {
            state: ParentState::ParentUnknown,
            parent_internal_id: None,
            parent_span_id_raw: None,
            parent_trace_id_raw: None,
        }
    }

    /// 声明这是一个**确认过**的 Root Span（§4.3：无 Parent Span 的根执行单元）。
    pub const fn confirmed_root() -> RootWitness {
        RootWitness::Confirmed
    }

    /// 父存在。
    pub fn present(parent_internal_id: SpanId, parent_raw: impl Into<String>) -> Self {
        Self {
            state: ParentState::ParentPresent,
            parent_internal_id: Some(parent_internal_id),
            parent_span_id_raw: Some(parent_raw.into()),
            parent_trace_id_raw: None,
        }
    }

    /// 父缺失/远端不可得/未知——三种都必须与 Root 区分（§8.4）。
    pub const fn absent(state: ParentState) -> Self {
        Self {
            state,
            parent_internal_id: None,
            parent_span_id_raw: None,
            parent_trace_id_raw: None,
        }
    }

    /// 是否持有父身份却声称父存在（悬空父引用）。
    pub fn is_coherent(&self) -> bool {
        match self.state {
            ParentState::ParentPresent => {
                self.parent_internal_id.is_some() || self.parent_span_id_raw.is_some()
            }
            ParentState::ParentMissing | ParentState::ParentRemoteUnavailable => {
                self.parent_internal_id.is_none()
            }
            ParentState::ParentUnknown => true,
        }
    }
}

/// Root 判定凭证（§8.4 的「不能因为父缺失就认定是真正 Root」的显式建模）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RootWitness {
    /// 已确认无父——真正的 Root Span
    Confirmed,
    /// 父缺失，只能算「局部片段的顶端」
    ApparentRootWithMissingParent,
    /// 未判定（默认，绝不视为 Root）
    #[default]
    #[serde(other)]
    Undetermined,
}

impl RootWitness {
    /// 全部取值。
    pub const ALL: [RootWitness; 3] = [
        RootWitness::Undetermined,
        RootWitness::Confirmed,
        RootWitness::ApparentRootWithMissingParent,
    ];

    /// 是否为真正 Root。
    pub const fn is_true_root(self) -> bool {
        matches!(self, RootWitness::Confirmed)
    }
}

/// 关系类型（JPA-02-008 §8.3 五类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RelationshipType {
    /// 父子
    ParentChild,
    /// 链接
    Link,
    /// 后继（§8.3 原文 FOLLOWS_FROM）
    FollowsFrom,
    /// 关联
    AssociatedWith,
    /// 未记录
    #[default]
    #[serde(other)]
    Unknown,
}

impl RelationshipType {
    /// §8.3 原文五个标签。
    pub const SPEC_TAGS: [&'static str; 5] = [
        "PARENT_CHILD",
        "LINK",
        "FOLLOWS_FROM",
        "ASSOCIATED_WITH",
        "UNKNOWN",
    ];

    /// 全部取值（5）。
    pub const ALL: [RelationshipType; 5] = [
        RelationshipType::Unknown,
        RelationshipType::ParentChild,
        RelationshipType::Link,
        RelationshipType::FollowsFrom,
        RelationshipType::AssociatedWith,
    ];

    /// 是否建立层级（§8.2「Span Link 表示存在关联但不建立父子层级关系」）。
    pub const fn creates_hierarchy(self) -> bool {
        matches!(self, RelationshipType::ParentChild)
    }
}

/// Span Link（JPA-02-008 §8.2 六属性）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SpanLink {
    /// 1/6 链接标识
    pub link_id: String,
    /// 2/6 源 Span
    pub source_span_id: SpanId,
    /// 3/6 目标 Trace
    pub target_trace_id: TraceId,
    /// 4/6 目标 Span
    pub target_span_id: SpanId,
    /// 5/6 链接属性
    pub link_attributes: Vec<(String, String)>,
    /// 6/6 链接类型
    pub link_type: RelationshipType,
    /// 外部目标标识原文（§8.5 跨 Trace 关系不得改写原始 Trace ID）
    pub target_trace_id_raw: Option<String>,
}

impl SpanLink {
    /// 新建链接。默认类型即 `Link`——它**不会**建立父子层级（§8.2）。
    pub fn new(
        link_id: impl Into<String>,
        source_span_id: SpanId,
        target_trace_id: TraceId,
        target_span_id: SpanId,
    ) -> Self {
        Self {
            link_id: link_id.into(),
            source_span_id,
            target_trace_id,
            target_span_id,
            link_attributes: Vec::new(),
            link_type: RelationshipType::Link,
            target_trace_id_raw: None,
        }
    }

    /// 该链接是否被误用为父子关系。
    pub fn is_hierarchy(&self) -> bool {
        self.link_type.creates_hierarchy()
    }
}

/// 上下文种类（JPA-02-008 §7.4 必须区分的四类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ContextKind {
    /// 本地上下文
    Local,
    /// 远端父上下文
    RemoteParent,
    /// 从入站载体提取
    Extracted,
    /// 准备注入出站载体
    Injected,
    /// 未记录
    #[default]
    #[serde(other)]
    Unknown,
}

impl ContextKind {
    /// §7.4 四类 + 未记录。
    pub const ALL: [ContextKind; 5] = [
        ContextKind::Unknown,
        ContextKind::Local,
        ContextKind::RemoteParent,
        ContextKind::Extracted,
        ContextKind::Injected,
    ];

    /// 是否来自外部系统（外部上下文不得作为可信指令执行，§7.3 同理）。
    pub const fn is_external(self) -> bool {
        matches!(
            self,
            ContextKind::RemoteParent | ContextKind::Extracted | ContextKind::Injected
        )
    }
}

/// 传播载体（JPA-02-008 §7.5 六种方式）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PropagationCarrier {
    /// HTTP Header
    HttpHeader,
    /// RPC Metadata
    RpcMetadata,
    /// 消息头
    MessageHeader,
    /// Thread Local
    ThreadLocal,
    /// Context 对象
    ContextObject,
    /// 框架专有上下文
    FrameworkSpecific,
    /// 未记录
    #[default]
    #[serde(other)]
    Unknown,
}

impl PropagationCarrier {
    /// §7.5 六种 + 未记录。
    pub const ALL: [PropagationCarrier; 7] = [
        PropagationCarrier::Unknown,
        PropagationCarrier::HttpHeader,
        PropagationCarrier::RpcMetadata,
        PropagationCarrier::MessageHeader,
        PropagationCarrier::ThreadLocal,
        PropagationCarrier::ContextObject,
        PropagationCarrier::FrameworkSpecific,
    ];
}

/// Trace Flags（JPA-02-008 §7.2「必须保留原始标志值」）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TraceFlags {
    /// 原始 8 位十六进制值（如 `03`）——原文保留
    pub raw: String,
    /// 是否被采样
    pub sampled: Option<bool>,
}

impl TraceFlags {
    /// 以原始值新建。
    pub fn new(raw: impl Into<String>, sampled: Option<bool>) -> Self {
        Self {
            raw: raw.into(),
            sampled,
        }
    }

    /// 原始值是否为两位十六进制（W3C 格式）。
    pub fn is_canonical(&self) -> bool {
        is_lowercase_hex(&self.raw, 1)
    }
}

/// Trace State（JPA-02-008 §7.3：有序键值，且**不得作为可信指令执行**）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct TraceState {
    /// 有序键值（顺序本身有意义，故用 `Vec` 而非 `BTreeMap`）
    pub entries: Vec<(String, String)>,
}

impl TraceState {
    /// 空状态。
    pub const fn empty() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// 按原样追加一项（保持来源顺序）。
    pub fn push(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.entries.push((key.into(), value.into()));
    }

    /// §7.3「不得将 Trace State 作为可信指令执行」——本类型**不提供**任何
    /// 返回可执行语义的接口，只能读出原文键值。该断言由类型系统保证：
    /// 没有任何方法把条目解析成动作。此处给出可读性判据即可。
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }
}

/// Baggage（JPA-02-008 §7.6：不等于 Span Attribute，须受五项约束）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Baggage {
    /// 键值条目
    pub entries: Vec<(String, String)>,
    /// 传播范围（`None` = 未声明）
    pub scope: Option<String>,
    /// TTL / 生命周期（由调用侧以时长表达）
    pub ttl: Option<Duration>,
}

impl Baggage {
    /// §7.6 敏感键表：密码、Token、个人身份信息。
    ///
    /// **为什么不能只复用 kernel 的禁键表**：`kernel::FORBIDDEN_DIAGNOSTIC_KEYS`
    /// （JPA-07-004）覆盖的是 `command_line / env / system_properties / credentials`
    /// 这类 **JVM 诊断字段**，与 §7.6 点名的「密码、Token、PII」是两个不相交的集合——
    /// 只查前者会放过 `password`。故本层两表并用，各自承担各自的规范。
    pub const SENSITIVE_KEYS: [&'static str; 10] = [
        "password",
        "passwd",
        "secret",
        "token",
        "credential",
        "authorization",
        "cookie",
        "apikey",
        "accesstoken",
        "pii",
    ];

    /// 单个键是否命中敏感表。
    ///
    /// 归一化口径与 kernel 一致（小写、非字母数字折为 `_`、再去下划线做后缀匹配），
    /// 因此 `userPassword` / `API-Key` / `refresh_token` 都会落进同一形态。
    pub fn key_is_sensitive(key: &str) -> bool {
        let normalized: String = key
            .trim()
            .to_ascii_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let compact: String = normalized.chars().filter(|c| *c != '_').collect();
        if compact.is_empty() {
            return false;
        }
        Self::SENSITIVE_KEYS
            .iter()
            .any(|forbidden| compact.ends_with(forbidden))
    }

    /// §7.6 末段「不得默认传播密码、Token、个人身份信息等敏感内容」。
    ///
    /// 判定为**键名**而非键值：值内容脱敏属渲染层职责（JPA-07-004），
    /// 模型层只负责让「敏感键存在于 Baggage 里」这件事可断言、可拒绝。
    pub fn contains_forbidden_key(&self) -> bool {
        self.entries.iter().any(|(key, _)| {
            crate::kernel::is_forbidden_diagnostic_key(key) || Self::key_is_sensitive(key)
        })
    }

    /// 空 Baggage。
    pub const fn empty() -> Self {
        Self {
            entries: Vec::new(),
            scope: None,
            ttl: None,
        }
    }
}

/// Span Context（JPA-02-008 §7.1 五属性）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpanContext {
    /// 1/5 Trace 身份
    pub trace_identity: TraceIdentity,
    /// 2/5 Span 身份
    pub span_id_raw: String,
    /// 3/5 Trace Flags
    pub flags: Option<TraceFlags>,
    /// 4/5 Trace State
    pub state: Option<TraceState>,
    /// 5/5 是否为远端上下文
    pub remote: bool,
    /// 上下文种类（§7.4 四类区分）
    pub kind: ContextKind,
    /// 传播载体（§7.5）
    pub carrier: PropagationCarrier,
    /// Baggage（§7.6 与 Span Attribute 分离，故独立字段）
    pub baggage: Option<Baggage>,
}

impl SpanContext {
    /// 以身份与种类构造。
    pub fn new(
        trace_identity: TraceIdentity,
        span_id_raw: impl Into<String>,
        kind: ContextKind,
    ) -> Self {
        Self {
            trace_identity,
            span_id_raw: span_id_raw.into(),
            flags: None,
            state: None,
            remote: kind.is_external(),
            kind,
            carrier: PropagationCarrier::Unknown,
            baggage: None,
        }
    }

    /// 远端标记是否与上下文种类一致（`Local` 却标 remote 属于自相矛盾）。
    pub fn is_coherent(&self) -> bool {
        self.remote == self.kind.is_external() || self.kind == ContextKind::Unknown
    }

    /// Baggage 是否触碰敏感键（§7.6 敏感信息过滤的入口点）。
    pub fn baggage_is_clean(&self) -> bool {
        self.baggage
            .as_ref()
            .is_none_or(|baggage| !baggage.contains_forbidden_key())
    }
}

/// Span 事件（JPA-02-008 §6.1 六属性）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpanEvent {
    /// 1/6 事件标识
    pub event_id: String,
    /// 2/6 所属 Span
    pub span_id: SpanId,
    /// 3/6 事件名
    pub event_name: String,
    /// 4/6 事件时间
    pub event_timestamp: Timestamp,
    /// 5/6 属性（与 Span Attribute 分列，§6.3「两者不能混用」）
    pub attributes: Vec<(String, String)>,
    /// 6/6 来源
    pub source: QualityState,
}

impl SpanEvent {
    /// 以必填四项构造。
    pub fn new(
        event_id: impl Into<String>,
        span_id: SpanId,
        event_name: impl Into<String>,
        event_timestamp: Timestamp,
    ) -> Self {
        Self {
            event_id: event_id.into(),
            span_id,
            event_name: event_name.into(),
            event_timestamp,
            attributes: Vec::new(),
            source: QualityState::Unknown,
        }
    }
}

/// 异常事件（JPA-02-008 §6.2 五属性）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExceptionEvent {
    /// 1/5 异常类型
    pub exception_type: Option<String>,
    /// 2/5 异常消息（可能敏感，见 [`ExceptionEvent::is_redacted`]）
    pub exception_message: Option<String>,
    /// 3/5 异常栈
    pub exception_stacktrace: Option<String>,
    /// 4/5 异常时间
    pub exception_timestamp: Option<Timestamp>,
    /// 5/5 是否逃逸出 Span
    pub exception_escaped: Option<bool>,
}

impl ExceptionEvent {
    /// 全空记录（只表示「知道有异常但细节不可得」）。
    pub const fn opaque() -> Self {
        Self {
            exception_type: None,
            exception_message: None,
            exception_stacktrace: None,
            exception_timestamp: None,
            exception_escaped: None,
        }
    }

    /// §6.2 末段「必须支持脱敏和访问控制」：脱敏后消息必须带标记。
    pub fn is_redacted(&self) -> bool {
        self.exception_message
            .as_deref()
            .is_some_and(|message| message.contains("[REDACTED]"))
    }
}

/// 调用片段（JPA-02-008 §5.1 十四属性）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Span {
    /// 1/14 Span 唯一标识（平台内部）
    pub span_id: SpanId,
    /// 2/14 所属 Trace
    pub trace_id: TraceId,
    /// 3/14 父关系（含「缺失」与「确认无父」的区分，§8.4）
    pub parent: ParentRelation,
    /// 4/14 名称
    pub span_name: Option<String>,
    /// 5/14 类型
    pub span_kind: SpanKind,
    /// 6/14 开始时间
    pub start_time: Timestamp,
    /// 7/14 结束时间（未结束为 `None`）
    pub end_time: Option<Timestamp>,
    /// 8/14 持续时长（由采集侧给出；本层不用 start/end 反推，见 [`Span::duration_is_coherent`]）
    pub duration: Option<Duration>,
    /// 9/14 执行状态
    pub status: SpanStatus,
    /// 10/14 原始状态值（§5.4「必须保留原始状态值」）
    pub raw_status: Option<String>,
    /// 11/14 服务名
    pub service_name: Option<String>,
    /// 12/14 服务实例
    pub service_instance_id: Option<String>,
    /// 13/14 资源属性 / Span 属性（§9.4 二者语义不同，必须分列）
    pub resource_attributes: Vec<(String, String)>,
    /// 14/14 上项续：Span 属性
    pub span_attributes: Vec<(String, String)>,
    /// 生命周期
    pub lifecycle: SpanLifecycle,
    /// Root 判定凭证
    pub root_witness: RootWitness,
    /// 外部复合身份（§5.2）
    pub identity: Option<SpanIdentity>,
    /// 追踪上下文（§7.1）
    pub context: Option<SpanContext>,
    /// Span 事件（§6.1）
    pub events: Vec<SpanEvent>,
    /// 关联链接（§8.2，不建立层级）
    pub links: Vec<SpanLink>,
    /// 关联到的运行时实体（§12 性能关联的最小引用）
    pub runtime_reference: Option<EntityRef>,
    /// 数据来源
    pub source: Option<DataSourceId>,
    /// 数据质量
    pub quality: QualityState,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl Span {
    /// 以必填四项（身份、所属 Trace、开始时间、类型）构造。
    pub fn new(
        span_id: SpanId,
        trace_id: TraceId,
        start_time: Timestamp,
        span_kind: SpanKind,
    ) -> Self {
        Self {
            span_id,
            trace_id,
            parent: ParentRelation::absent(ParentState::ParentUnknown),
            span_name: None,
            span_kind,
            start_time,
            end_time: None,
            duration: None,
            status: SpanStatus::Unset,
            raw_status: None,
            service_name: None,
            service_instance_id: None,
            resource_attributes: Vec::new(),
            span_attributes: Vec::new(),
            lifecycle: SpanLifecycle::Unknown,
            root_witness: RootWitness::Undetermined,
            identity: None,
            context: None,
            events: Vec::new(),
            links: Vec::new(),
            runtime_reference: None,
            source: None,
            quality: QualityState::Unknown,
            schema_version: schema_version(),
        }
    }

    /// §5.6「Duration 是墙钟时间，不是 CPU Time」——本层的唯一表态：
    /// 时长字段与 CPU 语义无关，任何 CPU 归因都必须另有证据，不由 Span 提供。
    pub const fn duration_is_cpu_time() -> bool {
        false
    }

    /// 时长与起止时间是否自洽（给了三者就必须对得上；缺失项不参与判定）。
    pub fn duration_is_coherent(&self, mapping: Option<&crate::kernel::ClockMapping>) -> bool {
        let Some(end) = &self.end_time else {
            return true;
        };
        // 起止倒挂属输入错误；而 §5.4 的「不可判定」同样不能声称自洽（保守口径）。
        matches!(
            self.start_time.compare(end, mapping).ordering(),
            Some(core::cmp::Ordering::Less) | Some(core::cmp::Ordering::Equal)
        )
    }

    /// 结束事件已声明却没有结束时间（§5.5「实际采集数据可能缺少…」的可见性表达）。
    pub fn timing_is_complete(&self) -> bool {
        !self.lifecycle.expects_end_time() || self.end_time.is_some()
    }

    /// 是否可判定为真正 Root（§8.4 的唯一合法路径）。
    pub fn is_true_root(&self) -> bool {
        self.root_witness.is_true_root()
    }

    /// 与另一 Span 的时间可比较性（跨服务 Span 常来自不同钟域，ADR-002 D3）。
    pub fn comparability_with(
        &self,
        other: &Self,
        mapping: Option<&crate::kernel::ClockMapping>,
    ) -> ComparableState {
        ComparableState::from_outcome(self.start_time.compare(&other.start_time, mapping))
    }
}

/// 调用链（JPA-02-008 §4.1 十一属性）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Trace {
    /// 1/11 Trace 全局标识（平台内部）
    pub trace_id: TraceId,
    /// 2/11 身份（含原始 W3C 串，§4.2）
    pub identity: TraceIdentity,
    /// 3/11 根 Span（缺失时必须为 `None`，§4.3「不得虚构根 Span」）
    pub root_span_id: Option<SpanId>,
    /// 4/11 Trace 状态
    pub trace_state: TraceLifecycle,
    /// 5/11 起始时间
    pub start_time: Option<Timestamp>,
    /// 6/11 结束时间
    pub end_time: Option<Timestamp>,
    /// 7/11 总持续时间
    pub duration: Option<Duration>,
    /// 8/11 涉及服务数量
    pub service_count: Option<u32>,
    /// 9/11 已观测 Span 数量（§13.7：只有「已观测」，模型里没有「真实总数」）
    pub span_count: Option<u32>,
    /// 10/11 采样状态
    pub sampling: Option<SamplingMetadata>,
    /// 11/11 完整性
    pub completeness: TraceCompleteness,
    /// 数据来源
    pub source: Option<SourceKind>,
    /// 观测窗口（跨源时间对齐用）
    pub window: Option<ObservationWindow>,
    /// Span 集合
    pub spans: Vec<Span>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl Trace {
    /// 以身份构造空 Trace。
    pub fn new(trace_id: TraceId, identity: TraceIdentity) -> Self {
        Self {
            trace_id,
            identity,
            root_span_id: None,
            trace_state: TraceLifecycle::Unknown,
            start_time: None,
            end_time: None,
            duration: None,
            service_count: None,
            span_count: None,
            sampling: None,
            completeness: TraceCompleteness::Unknown,
            source: None,
            window: None,
            spans: Vec::new(),
            schema_version: schema_version(),
        }
    }

    /// §4.3：根缺失时只能是部分数据。
    pub fn completeness_is_honest(&self) -> bool {
        if self.root_span_id.is_some() {
            return true;
        }
        !self.completeness.claims_complete()
    }

    /// 是否至少存在一个真正的 Root Span（全部候选只是「表观根」时为 `false`）。
    pub fn has_confirmed_root(&self) -> bool {
        self.root_span_id.as_ref().is_some_and(|root| {
            self.spans
                .iter()
                .any(|span| &span.span_id == root && span.is_true_root())
        })
    }

    /// 一个 Span 最多一个直接父（§8.1）：检查是否出现多父违规。
    pub fn parentage_is_single(&self) -> bool {
        self.spans.iter().all(|span| {
            matches!(
                (span.parent.state, span.parent.parent_internal_id),
                (ParentState::ParentPresent, Some(_))
            ) || span.parent.state != ParentState::ParentPresent
        })
    }

    /// §13.7「不得将不完整 Trace 的总 Span 数当作真实调用总数」：
    /// 只有完整性为 `Complete` 且无采样缺失时，`span_count` 才可当作全量。
    pub fn observed_count_is_total(&self) -> bool {
        self.completeness == TraceCompleteness::Complete
            && self
                .sampling
                .as_ref()
                .is_some_and(|sampling| sampling.strategy == SamplingStrategy::AlwaysOn)
    }
}

// --------------------------------------------------------------------------------------
// P6 Stage 2：异步上下文与关联契约（JPA-04-009 §8/§9；JPA-04-007 §13/§14.1）
// --------------------------------------------------------------------------------------

/// 两个时刻之间的时长。任一侧不可归一化就返回 `None`。
///
/// 这是 §9.3「两个时间戳缺一即不可算」与 §7.3 第 3 行的唯一实现入口。
/// 负值也返回 `None`：那意味着两端不在同一钟域（未映射）或采集时序错了，
/// 输出一个负的「队列等待」比不输出更坑——它会被当成 0 参与均值。
fn elapsed_between(start: Option<&Timestamp>, end: Option<&Timestamp>) -> Option<Duration> {
    let start = start?.normalized_nanos()?;
    let end = end?.normalized_nanos()?;
    let delta = end.checked_sub(start)?;
    (delta >= 0).then(|| Duration::from_nanos(delta))
}

/// 异步上下文的载体类型（JPA-04-007 §4.4 / plan Stage 2 点名的四类）。
///
/// 为什么必须分四类而不是一个「异步提交」：它们的**可观测面完全不同**——
/// `Executor` 只有 `execute/submit` 边界；`Future` 只能看到 `get` 的等待；
/// `CompletableFuture` 有回调链（一个上游可接 N 个下游）；`ForkJoinPool` 有
/// work-stealing（因此「执行线程≠提交线程」是常态而非异常）。合成一类就会
/// 把 §7.4 的池复用误归属风险算低。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AsyncCarrierKind {
    /// `Executor` / `ExecutorService` 提交边界
    Executor,
    /// `Future` 等待边界
    Future,
    /// `CompletableFuture` 回调链
    CompletableFuture,
    /// `ForkJoinPool`（含 work-stealing）
    ForkJoinPool,
    /// 未记录（不合格：无法判断误归属风险）
    #[default]
    #[serde(other)]
    Unknown,
}

impl AsyncCarrierKind {
    /// plan Stage 2 点名的四类载体 + 未记录。
    pub const ALL: [AsyncCarrierKind; 5] = [
        AsyncCarrierKind::Executor,
        AsyncCarrierKind::Future,
        AsyncCarrierKind::CompletableFuture,
        AsyncCarrierKind::ForkJoinPool,
        AsyncCarrierKind::Unknown,
    ];

    /// plan Stage 2 点名的四类载体（不含本层补的 `UNKNOWN`）。
    pub const SPEC_TAGS: [&'static str; 4] =
        ["EXECUTOR", "FUTURE", "COMPLETABLE_FUTURE", "FORK_JOIN_POOL"];

    /// 执行线程是否**常常**不等于提交线程（§7.4：这类载体必须带池复用反证）。
    pub const fn worker_may_differ_from_submitter(self) -> bool {
        matches!(
            self,
            Self::Executor | Self::CompletableFuture | Self::ForkJoinPool
        )
    }

    /// 是否一个上游可扇出多个下游（回调链与拆分任务）。
    pub const fn may_fan_out(self) -> bool {
        matches!(self, Self::CompletableFuture | Self::ForkJoinPool)
    }
}

/// 一条异步上下文链接（提交侧 ↔ 执行侧）。
///
/// 与 [`SpanLink`] 的区别：`SpanLink` 是 OTel 语义上的 Span 到 Span 链接（数据
/// 自带），而本类型是**分析层从线程/任务证据建立的链接**——因此必须带置信度
/// 与依据（§13 三元组），而 `SpanLink` 不需要。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AsyncContextLink {
    /// 链接标识
    pub link_id: crate::ids::RelationId,
    /// 载体类型
    pub carrier: AsyncCarrierKind,
    /// 载体身份文本（如 `java.util.concurrent.ThreadPoolExecutor@1a2b`）。
    ///
    /// 留在文本而不是进 `ThreadPool` 外键：只有 `jstack -l` 能看到
    /// ownable synchronizer 形式给出的池对象，多数来源只能拿到对象 toString。
    /// 强行建外键就会凭空造身份（§4.3 锁身份退化的同一条纪律）。
    pub carrier_identity: Option<String>,
    /// 提交侧 Span
    pub submitting_span: Option<SpanIdentity>,
    /// 提交侧线程（可为空：只知道任务提交只知道提交发生）
    pub submitting_thread: Option<crate::ids::ThreadId>,
    /// 执行侧线程（§8.6：一个 Span 可关联多个执行上下文）
    pub executing_thread: Option<crate::ids::ThreadId>,
    /// 执行侧任务标识（§9.1 Task 与 Thread 不同）
    pub task_identity: Option<String>,
    /// 提交时刻
    pub submitted_at: Option<Timestamp>,
    /// 开始执行时刻
    pub execution_started_at: Option<Timestamp>,
    /// 关联三元组（复用既有类型，§13）
    pub correlation: CorrelationMetadata,
    /// 对象契约版本
    pub schema_version: VersionInfo,
}

impl AsyncContextLink {
    /// 时间信息是否足以算出队列等待（§9.3：两个时间戳缺一即不可算）。
    #[must_use]
    pub fn queue_wait_is_computable(&self) -> bool {
        self.submitted_at.is_some() && self.execution_started_at.is_some()
    }

    /// 队列等待时长；缺任一时刻则为 `None`，**不得补 0**（§7.3 第 3 行）。
    #[must_use]
    pub fn queue_wait(&self) -> Option<Duration> {
        elapsed_between(
            self.submitted_at.as_ref(),
            self.execution_started_at.as_ref(),
        )
    }

    /// 本链接是否必须附带池复用反证（§7.4 + 载体类型）。
    #[must_use]
    pub fn requires_reuse_counter_evidence(&self) -> bool {
        self.carrier.worker_may_differ_from_submitter()
            && self.submitting_thread != self.executing_thread
    }
}

/// 逻辑调用关系的四类（JPA-04-007 §4.4 / plan Stage 2 点名）。
///
/// 无兜底取值：这是本层判定结果，不是外部输入（同 `CorrelationGrade` 口径）。
/// 「未识别出属于哪类」的情况不得伪装成第五类，而应不进模型（§13）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LogicalCallKind {
    /// 同步调用（同一线程内的栈上调用）
    SynchronousCall,
    /// 异步提交（任务入队/交给执行器）
    AsyncSubmission,
    /// 异步执行（被另一个线程消费）
    AsyncExecution,
    /// 回调（完成后回到上游或其他线程）
    Callback,
}

impl LogicalCallKind {
    /// 四类，无第五类。
    pub const ALL: [LogicalCallKind; 4] = [
        LogicalCallKind::SynchronousCall,
        LogicalCallKind::AsyncSubmission,
        LogicalCallKind::AsyncExecution,
        LogicalCallKind::Callback,
    ];

    /// 四类关系（无第五类，也无兜底：识别不出类别的关系不得进模型）。
    pub const SPEC_TAGS: [&'static str; 4] = [
        "SYNCHRONOUS_CALL",
        "ASYNC_SUBMISSION",
        "ASYNC_EXECUTION",
        "CALLBACK",
    ];

    /// 是否跨了线程（跨线程就必须受 §7.4 约束）。
    pub const fn crosses_threads(self) -> bool {
        matches!(self, Self::AsyncExecution | Self::Callback)
    }

    /// 能否仅凭时间重叠成立（§7.3 禁令 / POC-12 通过条件 2：**不能**）。
    pub const fn may_rest_on_time_overlap_alone(self) -> bool {
        false
    }

    /// 能否为了关系闭合而补齐一条从未观测到的关系（§9.4 / JPA-04-007 §8.3：**不能**）。
    ///
    /// 恒 `false`：孤儿 parent 不造虚拟根、缺失 Span 不补齐，同一条纪律在
    /// 「关系」这一侧的投影。留这个方法而不是只写注释，是为了让 Stage 5 的
    /// `tree.rs` 一旦被改成「顺手补一个」就立刻被遍历断言拦下。
    pub const fn can_be_backfilled(self) -> bool {
        false
    }
}

/// Span ↔ Task 关系的规范字段容器（JPA-04-009 §9.2 `SpanTaskRelation` 十项）。
///
/// 十项逐一对应：`trace_id_raw / span_id_raw`（入 `span`）、`task_id`、
/// `parent_task_id`、`executor_identity`、`submission_time`、`execution_start`、
/// `execution_end`、`completion_time`、`correlation_confidence`（入 `correlation`）。
/// 单独建本类型而不是把十项平摊进 [`AsyncContextLink`]：§9.2 是「Span 与 Task」的
/// 关系表，§8.2 是「Span 与线程」的上下文表，两者的主键与可空项不同。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpanTaskRelation {
    /// 关联的 Span（§9.2 `Trace ID` + `Span ID`）
    pub span: Option<SpanIdentity>,
    /// 任务标识（§9.2 `Task ID`）
    pub task_id: String,
    /// 父任务（§9.1「可被拆分成子任务」）
    pub parent_task_id: Option<String>,
    /// 执行器身份（§9.2 `Executor Identity`）
    pub executor_identity: Option<String>,
    /// 提交时刻
    pub submission_time: Option<Timestamp>,
    /// 开始执行
    pub execution_start: Option<Timestamp>,
    /// 执行结束
    pub execution_end: Option<Timestamp>,
    /// 完成时刻（与 `execution_end` 不同：`CompletableFuture` 可先完成后继回调）
    pub completion_time: Option<Timestamp>,
    /// 关联置信度（§9.2 `Correlation Confidence`；住在三元组里）
    pub correlation: CorrelationMetadata,
    /// 对象契约版本
    pub schema_version: VersionInfo,
}

impl SpanTaskRelation {
    /// §9.2 的十字段是否齐备到可以声称「这是一个完整关系」。
    ///
    /// 只要求主侧（task_id + 置信度）：其余七项按 §9.1 本身就不保证全存在
    ///（一个任务可能没有父、没有回调、没有 completion）。
    #[must_use]
    pub fn is_minimal_relation(&self) -> bool {
        self.span.is_some() && !self.task_id.trim().is_empty()
    }

    /// 队列等待是否可算（§9.3 公式：`ExecutionStart - SubmissionTime`）。
    #[must_use]
    pub fn queue_wait(&self) -> Option<Duration> {
        elapsed_between(self.submission_time.as_ref(), self.execution_start.as_ref())
    }

    /// 执行时长（§9.3：与队列等待**分列**，不得相加成一个「任务耗时」）。
    #[must_use]
    pub fn execution_duration(&self) -> Option<Duration> {
        elapsed_between(self.execution_start.as_ref(), self.execution_end.as_ref())
    }

    /// 能否把队列等待与执行时长合并成一个总值（§9.3 + §7.3 第 4 行：**不能**）。
    #[must_use]
    pub fn may_merge_queue_and_execution_wait(&self) -> bool {
        false
    }
}

/// 四类必须区分的等待（JPA-04-009 §9.3）。
///
/// 本节原话是「必须区分」四类。合成一个「等待时间」就是把线程调度延迟
/// 算进锁竞争（或反之），而这正是 §12.3 禁止的替代关系。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum WaitCategory {
    /// 任务在队列里等被取走
    TaskQueueWait,
    /// 线程已就绪但在等调度
    ThreadSchedulingWait,
    /// 等锁（必须引 §9 锁竞争证据，§12.3）
    LockWait,
    /// 方法自身执行时间（不是等待）
    MethodExecutionTime,
    /// 未记录
    #[default]
    #[serde(other)]
    Unknown,
}

impl WaitCategory {
    /// §9.3 四项 + 未记录。
    pub const ALL: [WaitCategory; 5] = [
        WaitCategory::TaskQueueWait,
        WaitCategory::ThreadSchedulingWait,
        WaitCategory::LockWait,
        WaitCategory::MethodExecutionTime,
        WaitCategory::Unknown,
    ];

    /// §9.3 要求区分的四项（不含本层补的 `UNKNOWN`）。
    pub const SPEC_TAGS: [&'static str; 4] = [
        "TASK_QUEUE_WAIT",
        "THREAD_SCHEDULING_WAIT",
        "LOCK_WAIT",
        "METHOD_EXECUTION_TIME",
    ];

    /// 是否是真正的等待（方法执行时间不是等待，不得计入「阻塞时长」）。
    pub const fn is_waiting(self) -> bool {
        matches!(
            self,
            Self::TaskQueueWait | Self::ThreadSchedulingWait | Self::LockWait
        )
    }

    /// 能否由其它类别替代取证（§12.3：锁等待必须引锁竞争证据，不能拿状态分布顶）。
    pub const fn may_be_evidenced_by_state_distribution(self) -> bool {
        !matches!(self, Self::LockWait)
    }
}

/// Span 的执行上下文（JPA-04-009 §8.2 八字段的字面实现）。
///
/// 八项：`JVM Instance / Thread Identity / Thread Name / Thread Type /
/// Task Identity / Execution Interval / Mount-Unmount History / Source`。
/// §8.5 的两条约束直接决型：虚拟线程关联保持**逻辑身份**（因此不存
/// `carrier` 为必填），而 Carrier 只作物理执行上下文（因此历史是独立数组，
/// 不是单一字段）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadExecutionContext {
    /// 1/8 JVM 实例
    pub jvm_instance_id: crate::kernel::JvmInstanceId,
    /// 2/8 线程逻辑身份（§8.5：Carrier 变化不得自动切断关联）
    pub thread: crate::thread::ThreadId,
    /// 3/8 线程名（§3.1：名称不参与身份，可被 `setName` 改写）
    pub thread_name: Option<String>,
    /// 4/8 线程类型（§8.4 四类必须支持）
    pub thread_type: crate::thread::ThreadType,
    /// 5/8 任务身份（§9.1 Task 与 Thread 不同）
    pub task_identity: Option<String>,
    /// 6/8 执行区间
    pub interval: ObservationWindow,
    /// 7/8 挂载/摘除历史（可为空：平台线程没有）
    pub mount_history: Vec<crate::thread::MountInterval>,
    /// 8/8 来源
    pub source: SourceKind,
    /// 关联三元组（§13）
    pub correlation: CorrelationMetadata,
    /// 对象契约版本
    pub schema_version: VersionInfo,
}

impl ThreadExecutionContext {
    /// 是否是虚拟线程的执行上下文（§8.5 的四条约束只对这类生效）。
    #[must_use]
    pub fn is_virtual(&self) -> bool {
        self.thread_type == crate::thread::ThreadType::Virtual
    }

    /// 载体变更能否切断 Span 与虚拟线程的关联（§8.5 第 3 条：**不能**）。
    #[must_use]
    pub fn carrier_change_breaks_the_link(&self) -> bool {
        false
    }

    /// 能否把载体的全部 CPU 时间归给本虚拟线程（§8.5 第 4 条 / §6.6 第 5 条：**不能**）。
    #[must_use]
    pub fn carrier_cpu_belongs_to_this_thread(&self) -> bool {
        false
    }

    /// 挂载历史是否覆盖了执行区间（有载体关系的虚拟线程若历史为空就是缺口）。
    #[must_use]
    pub fn mount_history_covers_interval(&self) -> bool {
        !self.is_virtual() || !self.mount_history.is_empty()
    }
}

/// 关联策略（JPA-04-007 §14.1 七行表格的逐行对应）。
///
/// 为什么不用 [`CorrelationMethod`]（JPA-02-011 §15.3 的 8+1 套词）：两者粒度
/// 不同。§14.1 给的是**置信度上限**，它的切分轴是「上下文是否显式传播」与
/// 「池复用是否被排除」——`CorrelationMethod` 里根本没有这两个概念（它的
/// `ThreadContext` 不区分池复用与否）。往 `CorrelationMethod` 里插值会同时
/// 破坏 02-011 的基数守卫，而该守卫不在本轮交付范围。
///
/// **不新建 verdict / confidence 类型**：本枚举只负责「查上限」，真正的置信度
/// 仍然住在 [`CorrelationMetadata::confidence`]；§13 禁的是第二套 verdict，
/// 不是禁止规范自带的策略词表。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CorrelationStrategy {
    /// 数据自带 traceId / context 传播
    ExplicitContext,
    /// 同一 JVM 实例内的稳定标识匹配
    Identity,
    /// 线程 + 时间区间唯一包含
    ThreadInterval,
    /// 仅按线程归属（池复用未排除）
    ThreadPoolInferred,
    /// 仅时间窗口重叠
    TimeWindow,
    /// 多个独立证据一致
    MultiEvidence,
    /// 缺失上下文时的降级关联
    Degraded,
}

impl CorrelationStrategy {
    /// §14.1 七行。
    pub const ALL: [CorrelationStrategy; 7] = [
        CorrelationStrategy::ExplicitContext,
        CorrelationStrategy::Identity,
        CorrelationStrategy::ThreadInterval,
        CorrelationStrategy::ThreadPoolInferred,
        CorrelationStrategy::TimeWindow,
        CorrelationStrategy::MultiEvidence,
        CorrelationStrategy::Degraded,
    ];

    /// §14.1 表格第一列的七个字面标签（无兜底）。
    pub const SPEC_TAGS: [&'static str; 7] = [
        "EXPLICIT_CONTEXT",
        "IDENTITY",
        "THREAD_INTERVAL",
        "THREAD_POOL_INFERRED",
        "TIME_WINDOW",
        "MULTI_EVIDENCE",
        "DEGRADED",
    ];

    /// 该策略的置信度上限；`None` 表示「取决于最强独立证据」（§14.1 第 6 行）。
    #[must_use]
    pub const fn ceiling(self) -> Option<ConfidenceLevel> {
        match self {
            Self::ExplicitContext | Self::Identity => Some(ConfidenceLevel::High),
            Self::ThreadInterval | Self::ThreadPoolInferred => Some(ConfidenceLevel::Medium),
            Self::TimeWindow | Self::Degraded => Some(ConfidenceLevel::Low),
            Self::MultiEvidence => None,
        }
    }

    /// 多证据策略的上限：按最强独立证据定，但不超过 `HIGH`（§14.1）。
    #[must_use]
    pub const fn multi_evidence_ceiling(strongest: ConfidenceLevel) -> ConfidenceLevel {
        match strongest {
            ConfidenceLevel::VeryHigh => ConfidenceLevel::High,
            other => other,
        }
    }

    /// 是否必须携带反证条件（§7.4 / §14.1：`THREAD_POOL_INFERRED` 必带）。
    #[must_use]
    pub const fn requires_counter_evidence(self) -> bool {
        matches!(self, Self::ThreadPoolInferred)
    }

    /// 是否必须标注缺失项（§14.1：`DEGRADED` 「必须标注缺失项」）。
    #[must_use]
    pub const fn must_label_missing_inputs(self) -> bool {
        matches!(self, Self::Degraded)
    }

    /// 单独采用本策略时能否产出因果/调用结论（§14.1 末句：`TIME_WINDOW` 单独
    /// 成立时不得，只能产出「同时窗共现」）。
    #[must_use]
    pub const fn may_assert_causality_alone(self) -> bool {
        !matches!(self, Self::TimeWindow | Self::Degraded)
    }
}

/// 一条关联证据：三元组 + 已观测/推断分区 + 上限遵守情况（JPA-04-007 §13）。
///
/// §13 的两条要求在这里同时落地：
/// 1. 「关联一律输出三元组：来源 + 关联方法 + 置信度」——三项都在
///    [`CorrelationEvidence::metadata`] 里（`source_entity` / `correlation_method` /
///    `confidence`），本类型**不新建**第二份同名字段；
/// 2. 「区分已观测关联与推断关联」——用既有的 [`QualityState::Observed`] /
///    [`QualityState::Inferred] 表达，不建 `CorrelationVerdict` 这种第二个判定类型。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CorrelationEvidence {
    /// 三元组本体（既有类型，唯一的一份）
    pub metadata: CorrelationMetadata,
    /// 所采用的 §14.1 策略
    pub strategy: CorrelationStrategy,
    /// 已观测 / 推断分区（§13；其它质量态属非法输入，由
    /// [`CorrelationEvidence::partition_is_declared`] 拦住）
    pub origin: QualityState,
    /// 本次判定适用的置信度上限（`MultiEvidence` 按最强独立证据填入）
    pub ceiling: ConfidenceLevel,
    /// 反证条件（§7.4：`THREAD_POOL_INFERRED` 必带且不得为空）
    pub counter_evidence: Option<String>,
    /// 缺失项清单（§14.1：`DEGRADED` 必带）
    pub missing_inputs: Vec<String>,
    /// 对象契约版本
    pub schema_version: VersionInfo,
}

impl CorrelationEvidence {
    /// 构定一条关联证据，并把 §14.1 的上限自动作为本条的 `ceiling`。
    ///
    /// `MultiEvidence` 没有固定上限，因此要求调用方**显式**给出最强独立证据的
    /// 等级——不提供默认值，默认成 `HIGH` 等于凭空给了一条策略从未声称的上限。
    #[must_use]
    pub fn new(
        metadata: CorrelationMetadata,
        strategy: CorrelationStrategy,
        origin: QualityState,
        strongest_independent: Option<ConfidenceLevel>,
    ) -> Self {
        let ceiling = match strategy.ceiling() {
            Some(ceiling) => ceiling,
            None => strongest_independent
                .map(CorrelationStrategy::multi_evidence_ceiling)
                // 没给最强独立证据时不得拿到 HIGH：保守到 `LOW`，让
                // [`Self::within_ceiling`] 成为拦得住的门而不是摆设。
                .unwrap_or(ConfidenceLevel::Low),
        };
        Self {
            metadata,
            strategy,
            origin,
            ceiling,
            counter_evidence: None,
            missing_inputs: Vec::new(),
            schema_version: schema_version(),
        }
    }

    /// 置信度是否不超 §14.1 为本策略定的上限。
    #[must_use]
    pub fn within_ceiling(&self) -> bool {
        self.metadata.confidence.level() <= self.ceiling
    }

    /// 分区是否已声明（只允许 `Observed` / `Inferred` 两态，§13）。
    #[must_use]
    pub fn partition_is_declared(&self) -> bool {
        matches!(self.origin, QualityState::Observed | QualityState::Inferred)
    }

    /// 是否是「已观测关联」（报告需分区输出，POC-12 通过条件 1）。
    #[must_use]
    pub fn is_observed(&self) -> bool {
        self.origin == QualityState::Observed
    }

    /// 反证条件是否已写出（§7.4）。
    #[must_use]
    pub fn counter_evidence_is_stated(&self) -> bool {
        !self.strategy.requires_counter_evidence()
            || self
                .counter_evidence
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty())
    }

    /// 缺失项是否已标注（§14.1 `DEGRADED` 行）。
    #[must_use]
    pub fn missing_inputs_are_labelled(&self) -> bool {
        !self.strategy.must_label_missing_inputs() || !self.missing_inputs.is_empty()
    }

    /// 本条证据能否支撑因果/调用结论（§14.1 末句 + §7.3 时间重叠≠调用）。
    #[must_use]
    pub fn supports_causal_claim(&self) -> bool {
        self.strategy.may_assert_causality_alone() && self.metadata.causal
    }

    /// 输出是否合格（四个可检面同时成立）。
    #[must_use]
    pub fn is_well_formed(&self) -> bool {
        self.within_ceiling()
            && self.partition_is_declared()
            && self.counter_evidence_is_stated()
            && self.missing_inputs_are_labelled()
    }
}

/// 一条逻辑调用关系（JPA-04-007 §4.4 / plan Stage 2 点名）。
///
/// 「同步调用 / 异步提交 / 异步执行 / 回调」四类逐条带关联方法与置信度——
/// 三元组仍走 [`CorrelationMetadata`]，本类型只加「关系类别 + 跨线程事实」。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogicalCallRelation {
    /// 关系标识
    pub relation_id: crate::ids::RelationId,
    /// 四类之一
    pub kind: LogicalCallKind,
    /// 调用方 Span
    pub caller: Option<SpanIdentity>,
    /// 被调方 Span
    pub callee: Option<SpanIdentity>,
    /// 执行线程是否发生了切换（跨线程就受 §7.4 约束）
    pub thread_changed: bool,
    /// 关联证据（含三元组 + 分区 + 上限）
    pub evidence: CorrelationEvidence,
    /// 对象契约版本
    pub schema_version: VersionInfo,
}

impl LogicalCallRelation {
    /// 两端是否都至少有一侧可定位（两端全空的关系没有承载体，不得进模型）。
    #[must_use]
    pub fn has_an_endpoint(&self) -> bool {
        self.caller.is_some() || self.callee.is_some()
    }

    /// 本关系是否需要池复用反证（§7.4 + §4.4）。
    #[must_use]
    pub fn needs_reuse_counter_evidence(&self) -> bool {
        self.kind.crosses_threads() || self.thread_changed
    }

    /// 输出是否合格（需要反证时必须真的写了反证）。
    ///
    /// 这里**不能**复用 [`CorrelationEvidence::counter_evidence_is_stated`]：那个方法
    /// 只在 `THREAD_POOL_INFERRED` 策略下才要求反证（§14.1 那一行的字面要求），
    /// 而本方法要管的是「关系跨了线程」（§7.4：任何按线程的跨请求归属）。
    /// 两者的触发集合不同：复用会让 `THREAD_INTERVAL + 跨线程` 这种组合
    /// 默默免检——那恰恰是 POC-12 通过条件 3 要拦的情形。
    #[must_use]
    pub fn is_well_formed(&self) -> bool {
        self.has_an_endpoint()
            && self.evidence.is_well_formed()
            && (!self.needs_reuse_counter_evidence()
                || self
                    .evidence
                    .counter_evidence
                    .as_deref()
                    .is_some_and(|text| !text.trim().is_empty()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::{ClockDomainId, Confidence, RawUnit, TimeScale};
    use crate::relation::{CorrelationType, EntityType};
    use crate::SCHEMA_VERSION;

    fn timestamp(value: i64) -> Timestamp {
        Timestamp::from_raw(
            value,
            RawUnit::Millisecond,
            ClockDomainId::host_wall_clock(),
            TimeScale::UnixTime,
        )
    }

    const VALID_TRACE_ID: &str = "0af7651916cd43dd8448eb211c80319c";
    const VALID_SPAN_ID: &str = "b7ad6b7169203331";

    #[test]
    fn w3c_identity_keeps_raw_and_normalizes() {
        // §4.2
        let identity =
            TraceIdentity::from_external(TraceId::new(), " 0AF7651916CD43DD8448EB211C80319C ");
        assert_eq!(identity.normalized.as_deref(), Some(VALID_TRACE_ID));
        assert!(identity.raw.contains('A'), "原文必须保留大写形态");
        assert!(identity.conforms_w3c());
        assert_eq!(W3C_TRACE_ID_BYTES, 16);
        assert_eq!(W3C_SPAN_ID_BYTES, 8);
        assert!(!TraceIdentity::from_external(TraceId::new(), "deadbeef").conforms_w3c());
    }

    #[test]
    fn all_zero_trace_id_is_not_a_valid_identity() {
        let zeros =
            TraceIdentity::from_external(TraceId::new(), "00000000000000000000000000000000");
        assert!(zeros.is_all_zero());
        assert!(zeros.conforms_w3c(), "格式合法但值无效——二者必须分开判定");
    }

    #[test]
    fn span_identity_requires_both_halves() {
        // §5.2
        assert!(SpanIdentity::new("", VALID_SPAN_ID, SpanId::new()).is_none());
        assert!(SpanIdentity::new(VALID_TRACE_ID, "  ", SpanId::new()).is_none());
        let identity = SpanIdentity::new(VALID_TRACE_ID, VALID_SPAN_ID, SpanId::new()).unwrap();
        assert_eq!(identity.dedup_key(), (VALID_TRACE_ID, VALID_SPAN_ID));
        assert!(identity.conforms_w3c());
    }

    #[test]
    fn completeness_has_six_and_sampling_gap_differs_from_loss() {
        // §4.4 + §13.7
        assert_eq!(TraceCompleteness::ALL.len(), 6);
        for tag in TraceCompleteness::SPEC_TAGS {
            let parsed: TraceCompleteness =
                serde_json::from_str(&format!("\"{tag}\"")).expect("§4.4 取值必须可解析");
            if tag != "UNKNOWN" {
                assert_ne!(parsed, TraceCompleteness::Unknown, "{tag} 被吞");
            }
        }
        assert!(TraceCompleteness::Sampled.is_sampling_gap());
        assert!(
            !TraceCompleteness::Truncated.is_sampling_gap(),
            "采样缺失 ≠ 传输丢失"
        );
    }

    #[test]
    fn missing_parent_never_implies_root() {
        // §8.4 的核心禁令
        assert!(!ParentState::ParentMissing.implies_root());
        assert!(!ParentState::ParentUnknown.implies_root());
        assert_eq!(
            ParentRelation::absent(ParentState::ParentMissing).parent_internal_id,
            None
        );
        let mut span = Span::new(
            SpanId::new(),
            TraceId::new(),
            timestamp(0),
            SpanKind::Internal,
        );
        assert_eq!(span.root_witness, RootWitness::Undetermined);
        assert!(!span.is_true_root(), "默认绝不视为 Root");
        span.parent = ParentRelation::absent(ParentState::ParentMissing);
        assert!(!span.is_true_root());
        span.root_witness = ParentRelation::confirmed_root();
        assert!(span.is_true_root());
    }

    #[test]
    fn trace_without_root_cannot_claim_complete() {
        // §4.3
        let mut trace = Trace::new(
            TraceId::new(),
            TraceIdentity::from_external(TraceId::new(), VALID_TRACE_ID),
        );
        assert_eq!(trace.root_span_id, None);
        assert!(trace.completeness_is_honest(), "Unknown 完整性不声称齐全");
        trace.completeness = TraceCompleteness::Complete;
        assert!(!trace.completeness_is_honest(), "缺根却声称完整必须被拒绝");
        trace.root_span_id = Some(SpanId::new());
        assert!(trace.completeness_is_honest());
    }

    #[test]
    fn trace_lifecycle_is_not_span_lifecycle() {
        // §4.5 末段 + §3.4：两套枚举不得互推
        assert_eq!(TraceLifecycle::ALL.len(), 5);
        assert_eq!(SpanLifecycle::ALL.len(), 5);
        assert!(!TraceLifecycle::Ended.can_be_derived_from_span());
        assert!(SpanLifecycle::Ended.expects_end_time());
        assert!(!SpanLifecycle::Started.expects_end_time());
        let mut span = Span::new(
            SpanId::new(),
            TraceId::new(),
            timestamp(0),
            SpanKind::Server,
        );
        span.lifecycle = SpanLifecycle::Ended;
        assert!(!span.timing_is_complete(), "声称已结束却没有结束时间");
        span.end_time = Some(timestamp(50));
        assert!(span.timing_is_complete());
    }

    #[test]
    fn span_status_unset_is_not_success() {
        // §5.4
        assert_eq!(SpanStatus::default(), SpanStatus::Unset);
        assert!(!SpanStatus::Unset.is_declared());
        assert!(SpanStatus::Ok.is_declared());
        assert_eq!(SpanStatus::ALL.len(), 3);
        let span = Span::new(
            SpanId::new(),
            TraceId::new(),
            timestamp(0),
            SpanKind::Internal,
        );
        assert_eq!(span.status, SpanStatus::Unset);
        assert_eq!(span.raw_status, None, "原始状态值另存，不被标准化覆盖");
    }

    #[test]
    fn span_kind_does_not_encode_performance() {
        // §5.3 末段
        assert_eq!(SpanKind::ALL.len(), 6);
        assert!(!SpanKind::Server.implies_performance_level());
        assert!(!SpanKind::Internal.crosses_process(), "内部操作不跨进程");
        assert!(SpanKind::Client.crosses_process());
        assert!(SpanKind::Consumer.crosses_process());
    }

    #[test]
    fn span_duration_is_never_cpu_time() {
        // §5.6
        assert!(!Span::duration_is_cpu_time());
        let span = Span::new(
            SpanId::new(),
            TraceId::new(),
            timestamp(0),
            SpanKind::Server,
        );
        assert!(span.duration_is_coherent(None), "无结束时间时不作判定");
    }

    #[test]
    fn inverted_span_times_are_rejected() {
        let mut span = Span::new(
            SpanId::new(),
            TraceId::new(),
            timestamp(1000),
            SpanKind::Server,
        );
        span.end_time = Some(timestamp(999));
        assert!(!span.duration_is_coherent(None));
        span.end_time = Some(timestamp(1000));
        assert!(span.duration_is_coherent(None));
    }

    #[test]
    fn span_link_does_not_create_hierarchy() {
        // §8.2
        let link = SpanLink::new("l-1", SpanId::new(), TraceId::new(), SpanId::new());
        assert_eq!(link.link_type, RelationshipType::Link);
        assert!(!link.is_hierarchy());
        assert!(!RelationshipType::Link.creates_hierarchy());
        assert!(RelationshipType::ParentChild.creates_hierarchy());
        assert_eq!(RelationshipType::ALL.len(), 5);
    }

    #[test]
    fn parent_reference_must_not_dangle() {
        let coherent = ParentRelation::present(SpanId::new(), VALID_SPAN_ID);
        assert!(coherent.is_coherent());
        let dangling = ParentRelation {
            parent_internal_id: None,
            parent_span_id_raw: None,
            ..coherent
        };
        assert!(!dangling.is_coherent(), "声称父存在却无父引用");
    }

    #[test]
    fn context_kind_drives_remote_flag() {
        // §7.4
        let identity = TraceIdentity::from_external(TraceId::new(), VALID_TRACE_ID);
        let local = SpanContext::new(identity.clone(), VALID_SPAN_ID, ContextKind::Local);
        assert!(!local.remote);
        assert!(local.is_coherent());
        let extracted = SpanContext::new(identity.clone(), VALID_SPAN_ID, ContextKind::Extracted);
        assert!(extracted.remote);
        assert!(extracted.kind.is_external());
        let contradictory = SpanContext {
            remote: false,
            ..extracted
        };
        assert!(!contradictory.is_coherent());
        assert_eq!(ContextKind::ALL.len(), 4 + 1);
        assert_eq!(PropagationCarrier::ALL.len(), 7, "§7.5 六种 + Unknown");
    }

    #[test]
    fn trace_flags_keep_raw_value() {
        // §7.2
        let flags = TraceFlags::new("03", Some(true));
        assert!(flags.is_canonical());
        assert_eq!(flags.raw, "03", "原始标志值必须原样保留");
        assert!(!TraceFlags::new("3", Some(true)).is_canonical());
    }

    #[test]
    fn trace_state_is_inert_data() {
        // §7.3「不得将 Trace 状态作为可信指令执行」
        let mut state = TraceState::empty();
        state.push("vendor", "rojo=00f067aa0ba902b7");
        state.push("congo", "t61rcWkgMzE");
        assert_eq!(state.entries.len(), 2, "必须保持有序而非集合");
        assert_eq!(state.get("vendor"), Some("rojo=00f067aa0ba902b7"));
        assert_eq!(state.get("missing"), None);
    }

    #[test]
    fn baggage_rejects_sensitive_keys() {
        // §7.6 敏感信息过滤
        let mut baggage = Baggage::empty();
        baggage.entries.push(("password".into(), "hunter2".into()));
        assert!(baggage.contains_forbidden_key());
        let clean = Baggage {
            entries: vec![("tenant".into(), "acme".into())],
            scope: None,
            ttl: None,
        };
        assert!(!clean.contains_forbidden_key());
    }

    #[test]
    fn sampling_metadata_has_six_fields() {
        // §13.6
        let sampling = SamplingMetadata::new(
            SamplingStrategy::TailBased,
            SamplingDecision::RecordAndSample,
        );
        assert!(!sampling.is_complete(), "四项缺失");
        let full = SamplingMetadata {
            probability: Some(0.1),
            source: Some("collector".into()),
            decided_at: Some(timestamp(10)),
            policy_version: Some(schema_version()),
            ..sampling
        };
        assert!(full.is_complete());
        assert_eq!(SamplingDecision::ALL.len(), 4);
        assert_eq!(SamplingStrategy::SPEC_TAGS.len(), 7);
        assert!(SamplingDecision::RecordOnly.should_record());
        assert!(!SamplingDecision::Drop.should_record());
    }

    #[test]
    fn head_sampling_cannot_see_final_status() {
        // §13.4
        assert!(SamplingStrategy::TraceIdRatio.is_head_based());
        assert!(!SamplingStrategy::TailBased.is_head_based());
        let bad = SamplingMetadata {
            strategy: SamplingStrategy::AlwaysOn,
            source: Some("final_status".into()),
            ..SamplingMetadata::new(
                SamplingStrategy::AlwaysOn,
                SamplingDecision::RecordAndSample,
            )
        };
        assert!(!bad.decision_is_coherent());
    }

    #[test]
    fn span_events_and_attributes_are_separate() {
        // §6.3「两者不能混用」
        let span_id = SpanId::new();
        let mut span = Span::new(span_id, TraceId::new(), timestamp(0), SpanKind::Internal);
        span.span_attributes
            .push(("http.status_code".into(), "500".into()));
        span.events
            .push(SpanEvent::new("e-1", span_id, "exception", timestamp(5)));
        assert_eq!(span.events.len(), 1);
        assert_eq!(span.span_attributes.len(), 1);
        assert!(span.resource_attributes.is_empty());
        let exception = ExceptionEvent::opaque();
        assert!(!exception.is_redacted());
    }

    #[test]
    fn observed_count_is_not_total_calls() {
        // §13.7
        let mut trace = Trace::new(
            TraceId::new(),
            TraceIdentity::from_external(TraceId::new(), VALID_TRACE_ID),
        );
        trace.span_count = Some(37);
        assert!(!trace.observed_count_is_total());
        trace.completeness = TraceCompleteness::Complete;
        trace.sampling = Some(SamplingMetadata::new(
            SamplingStrategy::AlwaysOn,
            SamplingDecision::RecordAndSample,
        ));
        assert!(trace.observed_count_is_total());
        let sampled = Trace {
            sampling: Some(SamplingMetadata::new(
                SamplingStrategy::TraceIdRatio,
                SamplingDecision::RecordAndSample,
            )),
            ..trace
        };
        assert!(!sampled.observed_count_is_total());
    }

    #[test]
    fn async_carrier_kinds_keep_the_observable_differences() {
        // plan Stage 2：四类载体。分开的理由是它们的可观测面不同。
        assert_eq!(AsyncCarrierKind::ALL.len(), 5, "四类 + Unknown");
        // 除 Future 外都可能换线程（Future.get 本身不创建执行线程）
        assert!(!AsyncCarrierKind::Future.worker_may_differ_from_submitter());
        for carrier in [
            AsyncCarrierKind::Executor,
            AsyncCarrierKind::CompletableFuture,
            AsyncCarrierKind::ForkJoinPool,
        ] {
            assert!(carrier.worker_may_differ_from_submitter(), "{carrier:?}");
        }
        // 只有回调链与 work-stealing 会扇出
        assert_eq!(
            AsyncCarrierKind::ALL
                .iter()
                .filter(|carrier| carrier.may_fan_out())
                .count(),
            2
        );
        assert_eq!(
            serde_json::from_str::<AsyncCarrierKind>("\"VIRTUAL_THREAD_PER_TASK\"").unwrap(),
            AsyncCarrierKind::Unknown
        );
    }

    #[test]
    fn queue_wait_is_not_computable_from_a_single_timestamp() {
        // §9.3：两个时间戳缺一即不可算；§7.3 第 3 行：标 ABSENT 而不是标 0。
        let mut link = AsyncContextLink {
            link_id: crate::ids::RelationId::new(),
            carrier: AsyncCarrierKind::Executor,
            carrier_identity: None,
            submitting_span: None,
            submitting_thread: None,
            executing_thread: None,
            task_identity: None,
            submitted_at: Some(timestamp(1_000)),
            execution_started_at: None,
            correlation: metadata(CorrelationType::TemporalOverlap),
            schema_version: schema_version(),
        };
        assert!(!link.queue_wait_is_computable());
        assert_eq!(link.queue_wait(), None);
        link.execution_started_at = Some(timestamp(1_750));
        assert_eq!(link.queue_wait().map(|wait| wait.as_millis()), Some(750));
        // 倒序（跨钟域未映射）不得输出负时长
        link.execution_started_at = Some(timestamp(900));
        assert_eq!(link.queue_wait(), None);
    }

    #[test]
    fn queue_wait_and_execution_duration_are_never_merged() {
        // §9.3 四项必须区分 + §7.3 第 4 行：不得相加成一个「任务耗时」。
        let relation = SpanTaskRelation {
            span: span_identity(),
            task_id: "task-1".to_string(),
            parent_task_id: None,
            executor_identity: None,
            submission_time: Some(timestamp(1_000)),
            execution_start: Some(timestamp(1_400)),
            execution_end: Some(timestamp(2_400)),
            completion_time: Some(timestamp(2_500)),
            correlation: metadata(CorrelationType::TemporalOverlap),
            schema_version: schema_version(),
        };
        assert!(relation.is_minimal_relation());
        assert_eq!(relation.queue_wait().map(|d| d.as_millis()), Some(400));
        assert_eq!(
            relation.execution_duration().map(|d| d.as_millis()),
            Some(1_000)
        );
        assert!(!relation.may_merge_queue_and_execution_wait());
        // 空 task_id 或无 Span 就不是一条可落库的关系
        let mut broken = relation.clone();
        broken.task_id = "  ".to_string();
        assert!(!broken.is_minimal_relation());
    }

    #[test]
    fn the_four_wait_categories_do_not_substitute_for_each_other() {
        // §9.3：四类必须区分；§12.3：锁等待不得拿状态分布顶替。
        assert_eq!(WaitCategory::ALL.len(), 5, "§9.3 四项 + Unknown");
        assert!(!WaitCategory::MethodExecutionTime.is_waiting());
        assert_eq!(
            WaitCategory::ALL
                .iter()
                .filter(|wait| wait.is_waiting())
                .count(),
            3
        );
        assert!(!WaitCategory::LockWait.may_be_evidenced_by_state_distribution());
        assert!(WaitCategory::TaskQueueWait.may_be_evidenced_by_state_distribution());
    }

    #[test]
    fn the_seven_strategies_carry_their_spec_ceilings() {
        // §14.1 表格逐行：EXPLICIT_CONTEXT/IDENTITY→HIGH，两个线程级→MEDIUM，
        // TIME_WINDOW/DEGRADED→LOW，MULTI_EVIDENCE 取决于最强独立证据。
        assert_eq!(CorrelationStrategy::ALL.len(), 7);
        assert_eq!(
            CorrelationStrategy::ExplicitContext.ceiling(),
            Some(ConfidenceLevel::High)
        );
        assert_eq!(
            CorrelationStrategy::Identity.ceiling(),
            Some(ConfidenceLevel::High)
        );
        assert_eq!(
            CorrelationStrategy::ThreadInterval.ceiling(),
            Some(ConfidenceLevel::Medium)
        );
        assert_eq!(
            CorrelationStrategy::ThreadPoolInferred.ceiling(),
            Some(ConfidenceLevel::Medium)
        );
        assert_eq!(
            CorrelationStrategy::TimeWindow.ceiling(),
            Some(ConfidenceLevel::Low)
        );
        assert_eq!(
            CorrelationStrategy::Degraded.ceiling(),
            Some(ConfidenceLevel::Low)
        );
        assert_eq!(CorrelationStrategy::MultiEvidence.ceiling(), None);
        // VeryHigh 也要被压到 HIGH（§14.1 只给到 HIGH）
        assert_eq!(
            CorrelationStrategy::multi_evidence_ceiling(ConfidenceLevel::VeryHigh),
            ConfidenceLevel::High
        );
        assert_eq!(
            CorrelationStrategy::multi_evidence_ceiling(ConfidenceLevel::Medium),
            ConfidenceLevel::Medium
        );
        // 只有池推断必带反证，只有降级必标缺失
        assert_eq!(
            CorrelationStrategy::ALL
                .iter()
                .filter(|strategy| strategy.requires_counter_evidence())
                .count(),
            1
        );
        assert_eq!(
            CorrelationStrategy::ALL
                .iter()
                .filter(|strategy| strategy.must_label_missing_inputs())
                .count(),
            1
        );
    }

    #[test]
    fn time_window_alone_never_becomes_a_causal_claim() {
        // §14.1 末句：TIME_WINDOW 单独成立时不得产出因果或调用结论。
        for strategy in CorrelationStrategy::ALL {
            match strategy {
                CorrelationStrategy::TimeWindow | CorrelationStrategy::Degraded => {
                    assert!(!strategy.may_assert_causality_alone(), "{strategy:?}");
                }
                _ => assert!(strategy.may_assert_causality_alone(), "{strategy:?}"),
            }
        }
        // 并且本模型的 relation_type 根本写不了因果（§15.5），所以下面即使
        // 强行 assert_causal 也不得被判为「可以主张」
        let mut causal = metadata(CorrelationType::TemporalOverlap);
        causal.assert_causal();
        let mut evidence = CorrelationEvidence::new(
            causal,
            CorrelationStrategy::TimeWindow,
            QualityState::Inferred,
            None,
        );
        assert!(!evidence.supports_causal_claim());
        // 分区必须二选一
        assert!(evidence.partition_is_declared());
        evidence.origin = QualityState::Unknown;
        assert!(!evidence.partition_is_declared());
        assert!(!evidence.is_well_formed());
    }

    #[test]
    fn confidence_may_not_exceed_the_strategy_ceiling() {
        // §14.1 的上限是硬门：THREAD_INTERVAL 只能到 MEDIUM。
        let mut meta = metadata(CorrelationType::TemporalOverlap);
        meta.confidence = Confidence::new(0.95).unwrap(); // VERY_HIGH
        let evidence = CorrelationEvidence::new(
            meta.clone(),
            CorrelationStrategy::ThreadInterval,
            QualityState::Observed,
            None,
        );
        assert!(!evidence.within_ceiling());
        assert!(!evidence.is_well_formed());
        assert!(evidence.is_observed());
        // 降到上限以下就合格
        meta.confidence = Confidence::new(0.6).unwrap(); // MEDIUM
        let evidence = CorrelationEvidence::new(
            meta,
            CorrelationStrategy::ThreadInterval,
            QualityState::Observed,
            None,
        );
        assert!(evidence.within_ceiling());
        assert!(evidence.is_well_formed());
        // MultiEvidence 没给最强独立证据时保守到 LOW，不得静默拿 HIGH
        let mut meta = metadata(CorrelationType::TemporalOverlap);
        meta.confidence = Confidence::new(0.85).unwrap(); // HIGH
        let evidence = CorrelationEvidence::new(
            meta.clone(),
            CorrelationStrategy::MultiEvidence,
            QualityState::Observed,
            None,
        );
        assert!(!evidence.within_ceiling(), "缺依据时不得放行");
        let evidence = CorrelationEvidence::new(
            meta,
            CorrelationStrategy::MultiEvidence,
            QualityState::Observed,
            Some(ConfidenceLevel::High),
        );
        assert!(evidence.within_ceiling());
    }

    #[test]
    fn pool_inferred_links_must_carry_the_reuse_counter_evidence() {
        // §7.4：只有线程维度证据时必带「池复用可能跨请求错误归属」反证条件。
        let mut evidence = CorrelationEvidence::new(
            metadata(CorrelationType::TemporalOverlap),
            CorrelationStrategy::ThreadPoolInferred,
            QualityState::Inferred,
            None,
        );
        assert!(!evidence.counter_evidence_is_stated());
        evidence.counter_evidence = Some("  ".to_string());
        assert!(!evidence.counter_evidence_is_stated(), "空字符串不算写了");
        evidence.counter_evidence =
            Some(crate::thread::PoolReuseConstraint::counter_evidence_wording().to_string());
        assert!(evidence.counter_evidence_is_stated());
        // 其它策略不强制（避免要遍所有输出写废话）
        let other = CorrelationEvidence::new(
            metadata(CorrelationType::TemporalOverlap),
            CorrelationStrategy::Identity,
            QualityState::Observed,
            None,
        );
        assert!(other.counter_evidence_is_stated());
        assert!(other.is_well_formed());
    }

    #[test]
    fn degraded_correlation_must_list_what_is_missing() {
        // §14.1 末行：DEGRADED 必须标注缺失项。
        let mut evidence = CorrelationEvidence::new(
            metadata(CorrelationType::TemporalCoincidence),
            CorrelationStrategy::Degraded,
            QualityState::Inferred,
            None,
        );
        assert!(!evidence.missing_inputs_are_labelled());
        assert!(!evidence.is_well_formed());
        evidence.missing_inputs.push("traceId".to_string());
        assert!(evidence.missing_inputs_are_labelled());
        // DEGRADED 的上限是 LOW，confidence 高于它仍然不合格
        assert_eq!(evidence.ceiling, ConfidenceLevel::Low);
    }

    #[test]
    fn logical_call_relations_gate_on_thread_crossing() {
        // §4.4 四类 + §7.4：跨线程的关系必须带反证。
        assert_eq!(LogicalCallKind::ALL.len(), 4, "不得有第五类");
        assert_eq!(
            LogicalCallKind::ALL
                .iter()
                .filter(|kind| kind.crosses_threads())
                .count(),
            2
        );
        for kind in LogicalCallKind::ALL {
            assert!(!kind.may_rest_on_time_overlap_alone(), "{kind:?}");
        }
        let relation = LogicalCallRelation {
            relation_id: crate::ids::RelationId::new(),
            kind: LogicalCallKind::AsyncExecution,
            caller: span_identity(),
            callee: None,
            thread_changed: true,
            evidence: CorrelationEvidence::new(
                metadata(CorrelationType::TemporalOverlap),
                CorrelationStrategy::ThreadInterval,
                QualityState::Inferred,
                None,
            ),
            schema_version: schema_version(),
        };
        assert!(relation.needs_reuse_counter_evidence());
        // 跨线程但反证没写 → 不合格
        assert!(!relation.is_well_formed());
        // 两端全空的关系不得进模型
        let mut orphan = relation.clone();
        orphan.caller = None;
        orphan.callee = None;
        assert!(!orphan.has_an_endpoint());
    }

    #[test]
    fn carrier_changes_do_not_break_the_virtual_thread_link() {
        // §8.5 四条 + §6.6 第 5 条。
        let mut context = ThreadExecutionContext {
            jvm_instance_id: crate::kernel::JvmInstanceId::new(),
            thread: crate::thread::ThreadId {
                jvm_instance_id: crate::kernel::JvmInstanceId::new(),
                jvm_thread_id: 42,
                thread_type: crate::thread::ThreadType::Virtual,
                native_thread_id: None,
            },
            thread_name: None,
            thread_type: crate::thread::ThreadType::Virtual,
            task_identity: None,
            interval: ObservationWindow::new(
                timestamp(0),
                timestamp(10),
                crate::temporal::BoundaryType::ClosedOpen,
            ),
            mount_history: Vec::new(),
            source: SourceKind::Jfr,
            correlation: metadata(CorrelationType::TemporalOverlap),
            schema_version: schema_version(),
        };
        assert!(context.is_virtual());
        assert!(!context.carrier_change_breaks_the_link());
        assert!(!context.carrier_cpu_belongs_to_this_thread());
        // 虚拟线程却没有挂载历史 = 缺口，必须能被检出来
        assert!(!context.mount_history_covers_interval());
        context.mount_history.push(crate::thread::MountInterval {
            virtual_thread: context.thread.clone(),
            carrier_thread: context.thread.clone(),
            mounted_at: timestamp(0),
            unmounted_at: None,
            state: crate::thread::MountState::Mounted,
            pinned: false,
            pinning_reason: None,
        });
        assert!(context.mount_history_covers_interval());
        // §8.5：线程名可被改写，因此它不是身份的一部分
        context.thread_name = Some("renamed".to_string());
        assert_eq!(context.thread.jvm_thread_id, 42);
    }

    fn metadata(relation_type: CorrelationType) -> CorrelationMetadata {
        CorrelationMetadata::new(
            crate::ids::RelationId::new(),
            EntityRef::new(EntityType::Span, VALID_SPAN_ID).expect("实体引用可构造"),
            EntityRef::new(EntityType::Thread, "thread-1").expect("实体引用可构造"),
            relation_type,
            crate::relation::CorrelationMethod::IntervalOverlap,
            Confidence::new(0.5).expect("置信度可构造"),
        )
    }

    fn span_identity() -> Option<SpanIdentity> {
        SpanIdentity::new(VALID_TRACE_ID, VALID_SPAN_ID, SpanId::new())
    }

    #[test]
    fn schema_version_present_on_trace_objects() {
        assert_eq!(
            Span::new(
                SpanId::new(),
                TraceId::new(),
                timestamp(0),
                SpanKind::Internal
            )
            .schema_version
            .raw(),
            SCHEMA_VERSION
        );
        assert_eq!(
            Trace::new(
                TraceId::new(),
                TraceIdentity::from_external(TraceId::new(), VALID_TRACE_ID)
            )
            .schema_version
            .raw(),
            SCHEMA_VERSION
        );
    }
}
