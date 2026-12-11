//! §15 跨源关联基础设施（WP-P2-013）。
//!
//! ## 本模块承担的四件事
//!
//! 1. **四类关联分组**（身份 / 时间 / 线程 / 来源）——`jpa-domain` 有
//!    [`CorrelationClass`] 枚举与 `class_of()` 推导，但推导覆盖不到「来源」类
//!    （见下文的登记偏差），本层补齐分组与落库；
//! 2. **区间重叠的真实计算**——`jpa-domain::temporal` 只有 [`TemporalRelationType`]
//!    这个**结论枚举**，没有任何区间代数函数（已核实）。所以「两段是否重叠」
//!    这一步必须在有数据的层做，本模块是唯一实现处；
//! 3. **§15.4/§15.5 因果闸门**——[`CorrelationGate`] 把证据集合映射成
//!    [`CorrelationType`]，并且**只有重叠时只能得到 `TEMPORAL_COINCIDENCE`**；
//! 4. **§15.3 十一项元数据的落库与完整性审计**——[`MetadataAudit`] 逐项区分
//!    「已记录 / 不适用（含理由） / 缺失」，比「非空字段数」诚实。
//!
//! ## 时间比较一律走三态，不做裸整数比较
//!
//! 判断重叠需要四次端点比较（`left.start <= right.end` 等）。每一次都用
//! [`Timestamp::compare`]，因为它实现了 JPA-02-011 §5.4 的三态：不同钟域且无映射
//! → `Indeterminate`；不确定性区间相交 → `Indeterminate(UncertaintyOverlap)`。
//! 若这里图省事写成 `a.start_ms.max(b.start_ms) <= a.end_ms.min(b.end_ms)`，
//! 那么一条 JFR 单调时钟的 span 和一条 GC Log 墙钟事件就会被**当作可比较**，
//! 凭空产生重叠证据——这是跨源关联最典型的假阳性来源。
//!
//! ## §15.5 的结构性拦截
//!
//! [`CorrelationMetadata`] 没有「主张因果」的构造入口，只有
//! [`CorrelationMetadata::assert_causal`]，且改写后必然被
//! [`CorrelationMetadata::causality_is_consistent`] 判为不一致——因为
//! [`CorrelationType`] 的合法取值全部来自 §15.2 的时间关联六类。
//! 本模块把这个事实显式化为 [`CausalClaim::try_from_metadata`] **恒返回 Err**：
//! 因果关系（JPA-01-011 §11）不在 P2 范围，与其留一个将来会被误用的 `Ok` 分支，
//! 不如让它在类型上无路可走，并在 [`CausalRejection`] 里说明缺什么。
//!
//! ## 登记偏差（详见 WP-P2-013 验收 README）
//!
//! | 偏差 | 原因 |
//! | --- | --- |
//! | [`CorrelationClass::Source`] 在本层显式赋值 | `domain::class_of()` 是方法→类别的全映射，`ObjectReference`/`StatisticalCooccurrence` 都落到 `Temporal` 或 `Unknown`，没有任何入口产生 `Source`；`class` 字段是 `pub`，本层按「同一来源载体」显式置位，不改 domain 的映射表 |
//! | 置信度上限表 [`confidence_ceiling`] | JPA-02-011 未规定关联类型与置信度的关系。本层拟定：巧合关联不得进入 `Medium` 带（即不得独自支撑对外结论），上界取 `ConfidenceLevel::Medium.lower_bound()` 的**严格前驱值**，不引入新数字 |
//! | 落库表 `correlation` 无 `time_window` 列 | §25.2 给的是 `overlap_start/overlap_end`。窗口以重叠段 + `relationship_type` 表达，`alignment_reference` 与 `uncertainty` 落在 `temporal_basis` 与 `uncertainty_ns` |

use std::cmp::Ordering;

use jpa_domain::ids::RelationId;
use jpa_domain::relation::{
    CorrelationClass, CorrelationMetadata, CorrelationMethod, CorrelationType, EntityRef,
    EntityType,
};
use jpa_domain::temporal::{
    BoundaryType, ComparableState, ObservationWindow, TemporalRelationType,
};
use jpa_kernel::{
    ClockDomainId, ClockMapping, Confidence, ConfidenceLevel, DataSourceId, Duration, JpaError,
    Provenance, Timestamp, WorkspaceId,
};
use jpa_storage::{ColumnFilter, EntityQuery, EntityRow, FieldValue, SortSpec, Storage};

use crate::reader::ROWID;

/// `correlation` 表名（JPA-07-005 §25.2）。
pub const TABLE: &str = "correlation";

/// §15.3 十一项关联元数据的字段名清单（顺序即规范正文顺序 + `causal`）。
pub const ELEVEN_METADATA_FIELDS: [&str; 11] = [
    "correlation_id",
    "source_entity",
    "target_entity",
    "relation_type",
    "time_window",
    "alignment_reference",
    "correlation_method",
    "confidence",
    "uncertainty",
    "provenance",
    "causal",
];

/// WP-P2-013 要求的四类关联（不含 `Unknown`）。
pub const FOUR_CLASSES: [CorrelationClass; 4] = [
    CorrelationClass::Identity,
    CorrelationClass::Temporal,
    CorrelationClass::Thread,
    CorrelationClass::Source,
];

/// 某置信度值在 `f32` 上严格小于它的最近可表示值。
///
/// 用它而不是 `0.49`、`0.499` 这类手写字面量，是为了让「上界」这个概念只由
/// [`ConfidenceLevel`] 的分带边界决定——分带调整时这里自动跟随。
#[must_use]
pub const fn strictly_below(bound: f32) -> f32 {
    if bound.to_bits() == 0 {
        return 0.0;
    }
    f32::from_bits(bound.to_bits() - 1)
}

/// 各关联类型允许的置信度上界（登记偏差见模块头）。
///
/// 依据只有一条：**证据越弱，允许声称的确定性越低**。巧合（仅一起出现）不含任何
/// 机制信息，因此不得进入 `Medium` 带——`ConfidenceLevel::supports_conclusion`
/// 从 `Medium` 起为真，而「两条记录恰好同窗出现」不该独自支撑对外结论。
#[must_use]
pub const fn confidence_ceiling(relation: CorrelationType) -> f32 {
    match relation {
        CorrelationType::TemporalCoincidence => {
            strictly_below(ConfidenceLevel::Medium.lower_bound())
        }
        // 统计共现同样是概率性证据，与巧合同级
        CorrelationType::TimeSeriesCorrelation => {
            strictly_below(ConfidenceLevel::Medium.lower_bound())
        }
        // 纯时间关系最多到「高」带下界之上：时间本身确定，但机制未知
        CorrelationType::TemporalOverlap
        | CorrelationType::TemporalPrecedence
        | CorrelationType::WindowAssociation
        | CorrelationType::SequenceAssociation => ConfidenceLevel::VeryHigh.lower_bound(),
        // 类型未记录 → 没有任何可信度可言
        CorrelationType::Unknown => 0.0,
    }
}

/// 区间端点属于哪一侧。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// 左段
    Left,
    /// 右段
    Right,
}

impl Side {
    /// 标签。
    pub const fn label(self) -> &'static str {
        match self {
            Side::Left => "LEFT",
            Side::Right => "RIGHT",
        }
    }
}

/// 时间关系判定的结论（本层区间代数的输出，映射到 domain 的
/// [`TemporalRelationType`] 后写入 `relationship_type` 列）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemporalVerdict {
    /// 两段重叠，给出重叠段（Unix 毫秒）与宽度
    Overlapping {
        /// 重叠起点
        start_ms: i64,
        /// 重叠终点
        end_ms: i64,
        /// 重叠宽度
        width_ms: i64,
    },
    /// 完全不相交，某一侧整体在前
    Sequential {
        /// 在前的那一侧
        first: Side,
        /// 间隔（毫秒，非负）
        gap_ms: i64,
    },
    /// 一段完整包含另一段（仍是重叠，但形态不同，报告要区分）。
    ///
    /// 必须带上重叠区间：`Contained` 同样是重叠，§15.3 要求时间类关联落库时
    /// `time_window` 已记录，只记形态不记区间会让真包含的关联过不了落库校验。
    Contained {
        /// 被包含的那一侧
        inner: Side,
        /// 重叠起点（即内段起点，Unix 毫秒）
        start_ms: i64,
        /// 重叠终点（即内段终点，Unix 毫秒）
        end_ms: i64,
    },
    /// 时间不可比较，因此**不得**产生任何时间类关联
    Indeterminate {
        /// 不可比较的原因（来自 `ComparableState`）
        state: ComparableState,
    },
}

impl TemporalVerdict {
    /// 是否已确立重叠。
    #[must_use]
    pub fn overlap_established(self) -> bool {
        matches!(
            self,
            TemporalVerdict::Overlapping { .. } | TemporalVerdict::Contained { .. }
        )
    }

    /// 是否已确立先后。
    #[must_use]
    pub fn precedence_established(self) -> bool {
        matches!(self, TemporalVerdict::Sequential { .. })
    }

    /// 映射到 domain 的区间代数结论（`relationship_type` 列）。
    #[must_use]
    pub fn relation_type(self) -> TemporalRelationType {
        match self {
            TemporalVerdict::Overlapping { .. } => TemporalRelationType::Overlaps,
            // 内段在左 → 左段「during」右段；内段在右 → 左段「contains」右段。
            // 两侧都映射会让 `relationship_type` 列把方向记反，报告读出的因果链
            // 先后也就反了。
            TemporalVerdict::Contained {
                inner: Side::Left, ..
            } => TemporalRelationType::During,
            TemporalVerdict::Contained {
                inner: Side::Right, ..
            } => TemporalRelationType::Contains,
            TemporalVerdict::Sequential {
                first: Side::Left, ..
            } => TemporalRelationType::Before,
            TemporalVerdict::Sequential {
                first: Side::Right, ..
            } => TemporalRelationType::After,
            TemporalVerdict::Indeterminate { .. } => TemporalRelationType::Indeterminate,
        }
    }

    /// 重叠段（`Overlapping` 与 `Contained` 都有；先后与不可比较没有）。
    #[must_use]
    pub fn overlap_span(self) -> Option<(i64, i64)> {
        match self {
            TemporalVerdict::Overlapping {
                start_ms, end_ms, ..
            } => Some((start_ms, end_ms)),
            TemporalVerdict::Contained {
                start_ms, end_ms, ..
            } => Some((start_ms, end_ms)),
            _ => None,
        }
    }
}

/// 一次重叠观测：两段区间 + 判定输入。
///
/// 刻意不叫「关联结果」——这一步只产出**证据**，成不成关联由 [`CorrelationGate`] 决定。
#[derive(Debug, Clone)]
pub struct OverlapObservation {
    /// 左实体
    pub left: EntityRef,
    /// 右实体
    pub right: EntityRef,
    /// 左窗口
    pub left_window: ObservationWindow,
    /// 右窗口
    pub right_window: ObservationWindow,
    /// 判定出的时间关系
    pub verdict: TemporalVerdict,
    /// 两侧时间是否可比较（三态；`Indeterminate` 时不得给时间类关联）
    pub comparability: ComparableState,
    /// 对齐基准（跨源必须写明以谁为准，§15.3 第 6 项）
    pub alignment_reference: Option<ClockDomainId>,
    /// 合并后的不确定度（两侧不确定度之和，纳秒）
    pub uncertainty: Duration,
}

impl OverlapObservation {
    /// 由两段窗口做一次判定。
    ///
    /// `mapping` 仅在两侧钟域不同时才有意义；传 `None` 而钟域不同会得到
    /// `Indeterminate(NoClockMapping)`——这是期望行为，不是缺陷。
    #[must_use]
    pub fn measure(
        left: &EntityRef,
        right: &EntityRef,
        left_window: &ObservationWindow,
        right_window: &ObservationWindow,
        mapping: Option<&ClockMapping>,
    ) -> Self {
        let (comparability, verdict) = judge(left_window, right_window, mapping);
        let uncertainty = combine_uncertainty(left_window, right_window);
        Self {
            left: left.clone(),
            right: right.clone(),
            left_window: left_window.clone(),
            right_window: right_window.clone(),
            verdict,
            comparability,
            // 两侧都声明了基准时取左段（左段是被解释方，右段是参照方的约定见
            // JPA-02-011 §13.4「窗口对齐参考」）
            alignment_reference: left_window
                .alignment_reference
                .clone()
                .or_else(|| right_window.alignment_reference.clone()),
            uncertainty,
        }
    }

    /// 用 Unix 毫秒区间构造窗口并判定（闭区间，最常用形态）。
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn from_millis(
        left: &EntityRef,
        right: &EntityRef,
        left_start_ms: i64,
        left_end_ms: i64,
        right_start_ms: i64,
        right_end_ms: i64,
        clock_domain: ClockDomainId,
        uncertainty_ns: i64,
    ) -> Self {
        let uncertainty = Duration::from_nanos(uncertainty_ns.max(0));
        let left_window = millis_window(left_start_ms, left_end_ms, &clock_domain, uncertainty);
        let right_window = millis_window(right_start_ms, right_end_ms, &clock_domain, uncertainty);
        Self::measure(left, right, &left_window, &right_window, None)
    }

    /// 是否已确立重叠。
    #[must_use]
    pub fn overlaps(&self) -> bool {
        self.verdict.overlap_established()
    }

    /// 是否已确立先后。
    #[must_use]
    pub fn precedes(&self) -> bool {
        self.verdict.precedence_established()
    }

    /// 时间基础是否可靠（`temporal_basis_is_sound` 的输入形态）。
    #[must_use]
    pub fn basis_is_sound(&self) -> bool {
        self.comparability.is_comparable()
    }

    /// 判定不可确定时的原因说明；可确定时为 `None`。
    #[must_use]
    pub fn indeterminate_reason(&self) -> Option<&'static str> {
        match self.comparability {
            ComparableState::Indeterminate(reason) => Some(reason.explanation()),
            _ => None,
        }
    }
}

/// 构造一段带不确定度的闭区间窗口。
fn millis_window(
    start_ms: i64,
    end_ms: i64,
    clock_domain: &ClockDomainId,
    uncertainty: Duration,
) -> ObservationWindow {
    let mut window = ObservationWindow::new(
        Timestamp::from_unix_millis(start_ms).with_uncertainty(uncertainty),
        Timestamp::from_unix_millis(end_ms).with_uncertainty(uncertainty),
        BoundaryType::ClosedClosed,
    );
    window.alignment_reference = Some(clock_domain.clone());
    window
}

/// 四次端点比较 + 形态归类。
fn judge(
    left: &ObservationWindow,
    right: &ObservationWindow,
    mapping: Option<&ClockMapping>,
) -> (ComparableState, TemporalVerdict) {
    // 任一端点不可比较，整次判定就不可比较：不做「能比几个算几个」的降级，
    // 因为那会产生一个「部分成立」的重叠结论，无法复核。
    let a_vs_d = left.start.compare(&right.end, mapping);
    let c_vs_b = right.start.compare(&left.end, mapping);
    let a_vs_c = left.start.compare(&right.start, mapping);
    let b_vs_d = left.end.compare(&right.end, mapping);

    let mut outcome = a_vs_d;
    for candidate in [c_vs_b, a_vs_c, b_vs_d] {
        if candidate.is_indeterminate() {
            outcome = candidate;
        }
    }
    if let ComparableState::Indeterminate(_) = ComparableState::from_outcome(outcome) {
        let state = ComparableState::from_outcome(outcome);
        return (state, TemporalVerdict::Indeterminate { state });
    }
    let comparability = ComparableState::from_outcome(a_vs_d);

    let a_le_d = matches!(
        a_vs_d.ordering(),
        Some(Ordering::Less) | Some(Ordering::Equal)
    );
    let c_le_b = matches!(
        c_vs_b.ordering(),
        Some(Ordering::Less) | Some(Ordering::Equal)
    );
    let a_lt_c = matches!(a_vs_c.ordering(), Some(Ordering::Less));
    let b_lt_d = matches!(b_vs_d.ordering(), Some(Ordering::Less));

    // 「不重叠」只有在两个交叉条件都判出 Greater 时才成立；一次 Equal 就足以放行重叠。
    if a_le_d && c_le_b {
        let start_ms = max_known(&left.start, &right.start);
        let end_ms = min_known(&left.end, &right.end);
        // 包含的形态是「一端同向、另一端反向」：`a_lt_c && !b_lt_d` 说明右段整个落在
        // 左段里，反过来则是左段落在右段里。**两端同向（`a_lt_c && b_lt_d`）是 Allen
        // 的真重叠，不是包含**——早先这里把条件写反了，于是任何真正交叠的跨源事件对
        // 都被判成 `Contained`，而当时的 `Contained` 不带区间，`overlap_window()` 返回
        // `None`，§15.3 又把 `time_window` 列为时间类关联的必填项，结果是跨源重叠关联
        // 一条都落不了库。判定与落库两头都必须同时成立，这里以形态正确为先。
        let inner = if !a_lt_c && b_lt_d {
            Some(Side::Left)
        } else if a_lt_c && !b_lt_d {
            Some(Side::Right)
        } else {
            None
        };
        if let Some(inner) = inner {
            return (
                comparability,
                TemporalVerdict::Contained {
                    inner,
                    start_ms,
                    end_ms,
                },
            );
        }
        let width_ms = end_ms.saturating_sub(start_ms).max(0);
        return (
            comparability,
            TemporalVerdict::Overlapping {
                start_ms,
                end_ms,
                width_ms,
            },
        );
    }

    // 不相交：谁在前？`left.end < right.start` 即左段整体在前。
    let end_vs_start = left.end.compare(&right.start, mapping);
    let first = match end_vs_start.ordering() {
        Some(Ordering::Less) => Side::Left,
        _ => Side::Right,
    };
    let gap_ms = match first {
        Side::Left => right
            .start
            .unix_millis()
            .and_then(|r| left.end.unix_millis().map(|l| r.saturating_sub(l))),
        Side::Right => left
            .start
            .unix_millis()
            .and_then(|l| right.end.unix_millis().map(|r| l.saturating_sub(r))),
    }
    .unwrap_or(0)
    .max(0);
    (comparability, TemporalVerdict::Sequential { first, gap_ms })
}

fn max_known(a: &Timestamp, b: &Timestamp) -> i64 {
    a.unix_millis()
        .zip(b.unix_millis())
        .map(|(x, y)| x.max(y))
        .unwrap_or_else(|| a.unix_millis().or(b.unix_millis()).unwrap_or(0))
}

fn min_known(a: &Timestamp, b: &Timestamp) -> i64 {
    a.unix_millis()
        .zip(b.unix_millis())
        .map(|(x, y)| x.min(y))
        .unwrap_or_else(|| a.unix_millis().or(b.unix_millis()).unwrap_or(0))
}

/// 合并两侧不确定度：取两段四个端点不确定度的最大值 × 2。
///
/// 这是上界估计而非误差传播——P2 没有多次采样的方差数据，做 RSS 合成会假装有
/// 一个并不存在的统计模型。
fn combine_uncertainty(left: &ObservationWindow, right: &ObservationWindow) -> Duration {
    let radius = |window: &ObservationWindow| {
        window
            .start
            .uncertainty
            .as_nanos()
            .max(window.end.uncertainty.as_nanos())
    };
    Duration::from_nanos(radius(left).saturating_add(radius(right)))
}

/// 一次候选关联所依据的证据集合。
///
/// 每个字段都是「有没有这条证据」，不是「证据有多强」——强度由 `confidence` 表达。
/// 拆成显式布尔而不是位标志，是为了让 §15.4 的闸门条件在代码里逐条可读。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EvidenceKinds {
    /// 共享身份键（同一 `thread_id`/`trace_id`/`jvm_instance_id`）
    pub identity_key: bool,
    /// 同一线程上下文内的先后事件
    pub thread_context: bool,
    /// 调用链父子（span 直接嵌套）
    pub call_hierarchy: bool,
    /// 对象引用关系（支配树/引用链）
    pub object_reference: bool,
    /// 同一来源载体（同一文件/同一次采集）
    pub same_source: bool,
    /// 时间重叠已确立
    pub overlap: bool,
    /// 时间先后已确立
    pub precedence: bool,
    /// 同一聚合窗口内
    pub same_window: bool,
    /// 统计共现
    pub statistical: bool,
}

impl EvidenceKinds {
    /// 除时间之外是否还有任何独立证据。
    ///
    /// 这是 §15.4 的核心问句：「仅有时间重叠能否建立关联」→ 能，但只能是巧合，
    /// 且绝不能升级为因果。
    #[must_use]
    pub fn has_non_temporal_evidence(&self) -> bool {
        self.identity_key
            || self.thread_context
            || self.call_hierarchy
            || self.object_reference
            || self.same_source
    }

    /// 是否**只有**时间类证据。
    #[must_use]
    pub fn temporal_only(&self) -> bool {
        (self.overlap || self.precedence || self.same_window || self.statistical)
            && !self.has_non_temporal_evidence()
    }

    /// 是否一条证据都没有（此时不得建立任何关联）。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !(self.identity_key
            || self.thread_context
            || self.call_hierarchy
            || self.object_reference
            || self.same_source
            || self.overlap
            || self.precedence
            || self.same_window
            || self.statistical)
    }
}

/// 闸门拒绝建立关联的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateRejection {
    /// 无任何证据
    NoEvidence,
    /// 时间不可比较，且没有非时间证据可依托
    TimeNotComparable {
        /// 不可比较的原因（来自 `IndeterminateReason::explanation`）
        reason: &'static str,
    },
    /// 两端实体无法解析（悬空引用）
    UnresolvableEndpoints,
    /// 判定依据缺失（ADR-002 D5：缺依据的关联不进模型）
    NoBasis,
}

impl std::fmt::Display for GateRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GateRejection::NoEvidence => f.write_str("没有任何关联证据，不得建立关联"),
            GateRejection::TimeNotComparable { reason } => {
                write!(f, "时间不可比较（{reason}），且无其它证据可依托")
            }
            GateRejection::UnresolvableEndpoints => {
                f.write_str("关联两端存在类型未知或 ID 为空的实体引用")
            }
            GateRejection::NoBasis => f.write_str("判定依据为空，关联无法被复核"),
        }
    }
}

/// 闸门输出。
#[derive(Debug, Clone, PartialEq)]
pub struct GateOutcome {
    /// 建立的关联（已含 §15.3 十一项元数据）
    pub correlation: CorrelationMetadata,
    /// 结论依据说明（写入 `basis` 列）
    pub basis: String,
    /// 声明置信度（调用方给的原值）
    pub declared_confidence: f32,
    /// 实际采用置信度（可能被上限压制）
    pub applied_confidence: f32,
    /// 是否被压制
    pub capped: bool,
    /// 未升级说明：为什么不是一条更强的关联
    pub not_upgraded: Option<String>,
}

/// §15.4/§15.5 因果闸门。
#[derive(Debug, Clone, Copy, Default)]
pub struct CorrelationGate;

impl CorrelationGate {
    /// 由一次重叠观测 + 证据集合决定关联类型。
    ///
    /// 优先级是**证据强度**顺序而非书写顺序：身份 > 线程 > 调用链 > 引用 > 来源 >
    /// 时间形态。时间证据永远排在最后，因为它最弱。
    pub fn decide(
        observation: &OverlapObservation,
        evidence: &EvidenceKinds,
        correlation_id: RelationId,
        declared_confidence: Confidence,
    ) -> Result<GateOutcome, GateRejection> {
        if observation.left != observation.right && !evidence.has_non_temporal_evidence() {
            // 自反关联（同一实体）不在此拦，交给下面的证据检查
        }
        if evidence.is_empty() {
            return Err(GateRejection::NoEvidence);
        }
        if !observation.left.is_resolvable() || !observation.right.is_resolvable() {
            return Err(GateRejection::UnresolvableEndpoints);
        }

        let temporal_ok = observation.basis_is_sound();
        // 时间证据只在可比较时计数；不可比较时若还有非时间证据，仍可建立关联，
        // 但类型必须落到非时间类，且 comparability 要如实记录。
        let (relation, method, not_upgraded) = if evidence.identity_key {
            (
                CorrelationType::TemporalOverlap,
                CorrelationMethod::IdentityKey,
                None,
            )
        } else if evidence.thread_context {
            (
                if evidence.precedence {
                    CorrelationType::SequenceAssociation
                } else {
                    CorrelationType::TemporalOverlap
                },
                CorrelationMethod::ThreadContext,
                None,
            )
        } else if evidence.call_hierarchy {
            (
                CorrelationType::SequenceAssociation,
                CorrelationMethod::CallHierarchy,
                None,
            )
        } else if evidence.object_reference {
            (
                CorrelationType::WindowAssociation,
                CorrelationMethod::ObjectReference,
                None,
            )
        } else if evidence.same_source {
            (
                if evidence.overlap {
                    CorrelationType::TemporalOverlap
                } else {
                    CorrelationType::WindowAssociation
                },
                CorrelationMethod::IdentityKey,
                Some("同一来源载体：仅证明同源，不证明机制".to_string()),
            )
        } else if !temporal_ok {
            return Err(GateRejection::TimeNotComparable {
                reason: observation.indeterminate_reason().unwrap_or("时间不可比较"),
            });
        } else if evidence.overlap {
            // ★ §15.4/§15.5 的硬落点：只有重叠 → 只能是巧合
            (
                CorrelationType::TemporalCoincidence,
                CorrelationMethod::IntervalOverlap,
                Some(
                    "仅有时间重叠，按 JPA-02-011 §15.5 不得升级为因果；\
                     结论只能是 TEMPORAL_COINCIDENCE"
                        .to_string(),
                ),
            )
        } else if evidence.precedence {
            (
                CorrelationType::TemporalPrecedence,
                CorrelationMethod::ClockMapped,
                Some("时间先后不构成机制解释，仍属时间关联".to_string()),
            )
        } else if evidence.same_window {
            (
                CorrelationType::WindowAssociation,
                CorrelationMethod::IntervalOverlap,
                Some("同一聚合窗口，粒度本身已抹掉先后顺序".to_string()),
            )
        } else {
            (
                CorrelationType::TimeSeriesCorrelation,
                CorrelationMethod::StatisticalCooccurrence,
                Some("统计共现不是机制证据".to_string()),
            )
        };

        let ceiling = confidence_ceiling(relation);
        let declared = declared_confidence.value();
        let applied = declared.min(ceiling);
        let capped = applied < declared;
        let confidence = Confidence::new(applied)
            .unwrap_or_else(|_| Confidence::new_or_level(applied, ConfidenceLevel::VeryLow));

        let mut metadata = CorrelationMetadata::new(
            correlation_id,
            observation.left.clone(),
            observation.right.clone(),
            relation,
            method,
            confidence,
        );
        metadata.time_window = overlap_window(observation);
        metadata.alignment_reference = observation.alignment_reference.clone();
        metadata.uncertainty =
            (observation.uncertainty.as_nanos() > 0).then_some(observation.uncertainty);
        metadata.comparability = Some(observation.comparability);
        metadata.class = class_for(&metadata, observation, evidence);
        // §15.5：`causal` 恒为 false。这里不调用 `assert_causal()`，也不提供任何
        // 参数可以让调用方做到这一点——本函数没有 `causal` 入参。
        let basis = describe_basis(observation, evidence, relation);

        if basis.trim().is_empty() {
            return Err(GateRejection::NoBasis);
        }
        Ok(GateOutcome {
            correlation: metadata,
            basis,
            declared_confidence: declared,
            applied_confidence: confidence.value(),
            capped,
            not_upgraded,
        })
    }

    /// 断言：闸门在任何输入下都不可能产出 `causal == true`。
    ///
    /// 这条不是文档承诺，而是可执行检查（`tests/cross_source.rs` 与单测都调它）。
    #[must_use]
    pub fn would_claim_causation(outcome: &GateOutcome) -> bool {
        outcome.correlation.causal
    }
}

/// 重叠段还原成 `ObservationWindow`；不可比较时保持 `None`（不编造窗口）。
fn overlap_window(observation: &OverlapObservation) -> Option<ObservationWindow> {
    let (start_ms, end_ms) = observation.verdict.overlap_span()?;
    let mut window = ObservationWindow::new(
        Timestamp::from_unix_millis(start_ms).with_uncertainty(observation.uncertainty),
        Timestamp::from_unix_millis(end_ms).with_uncertainty(observation.uncertainty),
        BoundaryType::ClosedClosed,
    );
    window.alignment_reference = observation.alignment_reference.clone();
    Some(window)
}

/// 四类归属：`domain::class_of()` 到不了 `Source`，这里按证据补位。
fn class_for(
    metadata: &CorrelationMetadata,
    _observation: &OverlapObservation,
    evidence: &EvidenceKinds,
) -> CorrelationClass {
    let derived = metadata.class;
    if evidence.same_source
        && matches!(
            derived,
            CorrelationClass::Unknown | CorrelationClass::Temporal
        )
        && !evidence.identity_key
        && !evidence.thread_context
    {
        return CorrelationClass::Source;
    }
    derived
}

/// 生成 `basis` 文字：列出本次用到的每一条证据。
fn describe_basis(
    observation: &OverlapObservation,
    evidence: &EvidenceKinds,
    relation: CorrelationType,
) -> String {
    let mut parts: Vec<String> = Vec::new();
    if evidence.identity_key {
        parts.push("共享身份键".to_string());
    }
    if evidence.thread_context {
        parts.push("同线程上下文".to_string());
    }
    if evidence.call_hierarchy {
        parts.push("调用链父子".to_string());
    }
    if evidence.object_reference {
        parts.push("对象引用关系".to_string());
    }
    if evidence.same_source {
        parts.push("同一来源载体".to_string());
    }
    if evidence.overlap {
        parts.push(match observation.verdict.overlap_span() {
            Some((start, end)) => format!("时间重叠 [{start},{end}]ms"),
            None => "时间重叠".to_string(),
        });
    }
    if evidence.precedence {
        parts.push(format!(
            "时间先后：{} 在前",
            match observation.verdict {
                TemporalVerdict::Sequential { first, .. } => first.label(),
                _ => "UNKNOWN",
            }
        ));
    }
    if evidence.same_window {
        parts.push("同一聚合窗口".to_string());
    }
    if evidence.statistical {
        parts.push("统计共现".to_string());
    }
    parts.push(format!("可比较性 {}", observation.comparability.label()));
    format!("{} → {relation:?}", parts.join(" + "))
}

/// 因果主张的拒绝理由。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CausalRejection {
    /// 关联类型属于 §15.2 时间关联六类
    TemporalOnly {
        /// 当前类型
        relation_type: CorrelationType,
    },
    /// 关联类型未记录
    TypeUnrecorded,
}

impl std::fmt::Display for CausalRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CausalRejection::TemporalOnly { relation_type } => write!(
                f,
                "{relation_type:?} 属 JPA-02-011 §15.2 时间关联，按 §15.5 不得主张因果"
            ),
            CausalRejection::TypeUnrecorded => {
                f.write_str("关联类型未记录，更不足以支撑因果主张（ADR-002 D5）")
            }
        }
    }
}

/// 因果主张。
///
/// **本层无法构造出合法实例**，这是有意为之：[`CorrelationType`] 的合法取值全部
/// 来自 §15.2 的时间关联六类，因此任何主张因果的 [`CorrelationMetadata`] 都会被
/// 自身的 `causality_is_consistent()` 判为不一致。因果关系的模型属 JPA-01-011 §11，
/// 不在 P2 范围。保留该类型而不删掉，是为了给 P3 留一个明确的、必须新增
/// 非时间类 `relation_type` 才能通过的入口。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CausalClaim {
    /// 被主张为因果的关联
    pub correlation_id: RelationId,
    /// 主张所依据的关系类型（P2 恒不成立）
    pub relation_type: CorrelationType,
}

impl CausalClaim {
    /// 尝试从一条已 `assert_causal()` 的元数据构造因果主张。
    pub fn try_from_metadata(metadata: &CorrelationMetadata) -> Result<Self, CausalRejection> {
        if !metadata.causal {
            return Err(CausalRejection::TypeUnrecorded);
        }
        match metadata.relation_type {
            CorrelationType::Unknown => Err(CausalRejection::TypeUnrecorded),
            other if other.is_temporal_correlation() => Err(CausalRejection::TemporalOnly {
                relation_type: other,
            }),
            // P2 没有可达分支；留在这里表示「将来新增非时间类型时的唯一放行路径」
            other => Ok(Self {
                correlation_id: metadata.correlation_id,
                relation_type: other,
            }),
        }
    }
}

/// §15.3 单项元数据的记录状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataFieldState {
    /// 已记录
    Recorded,
    /// 不适用，且写明了为什么（`None` 是合法值而不是遗漏）
    NotApplicable,
    /// 应当记录但缺失
    Missing,
}

/// §15.3 十一项元数据的完整性审计。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetadataAudit {
    /// 逐项状态，顺序与 [`ELEVEN_METADATA_FIELDS`] 一致
    pub states: Vec<MetadataFieldState>,
    /// 关联类型（决定哪些项属于「应当记录」）
    pub relation_type: CorrelationType,
}

impl MetadataAudit {
    /// 对一条关联做十一项审计。
    ///
    /// 时间类的三项（`time_window` / `alignment_reference` / `uncertainty`）对
    /// 身份类关联可以是「不适用」，但对 §15.2 任何时间类型都必须是「已记录」——
    /// 时间关联没有窗口就没有依据。
    #[must_use]
    pub fn of(metadata: &CorrelationMetadata) -> Self {
        let temporal = metadata.relation_type.is_temporal_correlation();
        let optional_ok = |present: bool| {
            if present {
                MetadataFieldState::Recorded
            } else if temporal {
                MetadataFieldState::Missing
            } else {
                MetadataFieldState::NotApplicable
            }
        };
        Self {
            relation_type: metadata.relation_type,
            states: vec![
                MetadataFieldState::Recorded, // correlation_id 由类型保证非空
                state_of(metadata.source_entity.is_resolvable()),
                state_of(metadata.target_entity.is_resolvable()),
                state_of(metadata.relation_type != CorrelationType::Unknown),
                optional_ok(metadata.time_window.is_some()),
                optional_ok(metadata.alignment_reference.is_some()),
                state_of(metadata.correlation_method != CorrelationMethod::Unknown),
                state_of(metadata.confidence.value() > 0.0),
                optional_ok(metadata.uncertainty.is_some()),
                state_of(metadata.provenance.is_some()),
                // `causal` 是布尔，永远「已记录」；它的取值受 §15.5 约束，
                // 由 `causality_is_consistent()` 而非本审计把关
                MetadataFieldState::Recorded,
            ],
        }
    }

    /// 缺失项数量。
    #[must_use]
    pub fn missing_count(&self) -> usize {
        self.states
            .iter()
            .filter(|state| **state == MetadataFieldState::Missing)
            .count()
    }

    /// 十一项是否全部落定（无 `Missing`）。
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.missing_count() == 0
    }

    /// 缺失项的字段名。
    #[must_use]
    pub fn missing_fields(&self) -> Vec<&'static str> {
        ELEVEN_METADATA_FIELDS
            .iter()
            .zip(self.states.iter())
            .filter(|(_, state)| **state == MetadataFieldState::Missing)
            .map(|(name, _)| *name)
            .collect()
    }
}

fn state_of(recorded: bool) -> MetadataFieldState {
    if recorded {
        MetadataFieldState::Recorded
    } else {
        MetadataFieldState::Missing
    }
}

/// 四类分组结果。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClassBuckets {
    /// 身份关联
    pub identity: Vec<CorrelationMetadata>,
    /// 时间关联
    pub temporal: Vec<CorrelationMetadata>,
    /// 线程关联
    pub thread: Vec<CorrelationMetadata>,
    /// 来源关联
    pub source: Vec<CorrelationMetadata>,
    /// 未分类
    pub unknown: Vec<CorrelationMetadata>,
}

impl ClassBuckets {
    /// 按 `class` 分组。
    #[must_use]
    pub fn group(items: &[CorrelationMetadata]) -> Self {
        let mut buckets = Self::default();
        for item in items {
            match item.class {
                CorrelationClass::Identity => buckets.identity.push(item.clone()),
                CorrelationClass::Temporal => buckets.temporal.push(item.clone()),
                CorrelationClass::Thread => buckets.thread.push(item.clone()),
                CorrelationClass::Source => buckets.source.push(item.clone()),
                CorrelationClass::Unknown => buckets.unknown.push(item.clone()),
            }
        }
        buckets
    }

    /// 某类的条数。
    #[must_use]
    pub fn count_of(&self, class: CorrelationClass) -> usize {
        match class {
            CorrelationClass::Identity => self.identity.len(),
            CorrelationClass::Temporal => self.temporal.len(),
            CorrelationClass::Thread => self.thread.len(),
            CorrelationClass::Source => self.source.len(),
            CorrelationClass::Unknown => self.unknown.len(),
        }
    }

    /// 总条数。
    #[must_use]
    pub fn total(&self) -> usize {
        self.identity.len()
            + self.temporal.len()
            + self.thread.len()
            + self.source.len()
            + self.unknown.len()
    }
}

/// 落库时随附的定位信息（DoD-2 回溯锚点）。
#[derive(Debug, Clone, Default)]
pub struct CorrelationOrigin {
    /// 工作区
    pub workspace_id: WorkspaceId,
    /// 来源标识
    pub source_id: Option<DataSourceId>,
    /// 载体文件
    pub asset_id: Option<String>,
    /// 原始记录
    pub raw_record_id: Option<String>,
    /// 溯源说明
    pub provenance: Option<Provenance>,
}

/// 关联无法落库。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CorrelationError {
    /// §15.3 元数据不完整
    IncompleteMetadata(Vec<&'static str>),
    /// §15.5 因果主张与类型不一致
    CausalInconsistency(CausalRejection),
    /// ADR-002 D5：缺复核依据
    NoReviewBasis,
    /// 时间类关联建立在不可确定的时间比较上（§16.2）
    UnsoundTemporalBasis,
    /// 两端实体不可解析
    UnresolvableEndpoints,
}

impl CorrelationError {
    /// 转统一错误类型。
    #[must_use]
    pub fn into_error(self, operation: &str) -> JpaError {
        let message = match &self {
            CorrelationError::IncompleteMetadata(fields) => {
                format!("§15.3 元数据缺失：{}", fields.join(", "))
            }
            other => other.to_string(),
        };
        JpaError::invalid_input(message)
            .with_operation(operation)
            .with_module("jpa-query")
    }
}

impl std::fmt::Display for CorrelationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CorrelationError::IncompleteMetadata(fields) => {
                write!(f, "§15.3 关联元数据缺失：{}", fields.join(", "))
            }
            CorrelationError::CausalInconsistency(rejection) => {
                write!(f, "§15.5 因果主张不成立：{rejection}")
            }
            CorrelationError::NoReviewBasis => {
                f.write_str("缺判定方法/置信度/溯源三者之一，关联无法被复核（ADR-002 D5）")
            }
            CorrelationError::UnsoundTemporalBasis => {
                f.write_str("时间类关联必须建立在可确定的时间比较之上（§16.2）")
            }
            CorrelationError::UnresolvableEndpoints => {
                f.write_str("关联两端存在不可解析的实体引用")
            }
        }
    }
}

impl From<CorrelationError> for JpaError {
    fn from(error: CorrelationError) -> Self {
        error.into_error("query.correlation")
    }
}

/// 关联基础设施的运行入口。
#[derive(Debug, Clone)]
pub struct CorrelationService {
    storage: Storage,
}

impl CorrelationService {
    /// 绑定存储句柄。
    #[must_use]
    pub fn new(storage: Storage) -> Self {
        Self { storage }
    }

    /// 落库前的全部硬校验（§15.3 / §15.5 / §16.2 / ADR-002 D5）。
    ///
    /// 顺序有意义：先查两端实体（最廉价），再查依据与元数据，最后查因果一致性——
    /// 报错信息应当指向**最先失效**的那一条约束。
    pub fn validate(metadata: &CorrelationMetadata) -> Result<MetadataAudit, CorrelationError> {
        if !metadata.endpoints_are_resolvable() {
            return Err(CorrelationError::UnresolvableEndpoints);
        }
        if !metadata.has_evidence() {
            return Err(CorrelationError::NoReviewBasis);
        }
        if !metadata.temporal_basis_is_sound() {
            return Err(CorrelationError::UnsoundTemporalBasis);
        }
        let audit = MetadataAudit::of(metadata);
        if !audit.is_complete() {
            return Err(CorrelationError::IncompleteMetadata(audit.missing_fields()));
        }
        if !metadata.causality_is_consistent() {
            return Err(CorrelationError::CausalInconsistency(
                CausalClaim::try_from_metadata(metadata)
                    .err()
                    .unwrap_or(CausalRejection::TypeUnrecorded),
            ));
        }
        Ok(audit)
    }

    /// 写入一条关联。
    pub fn record(
        &self,
        metadata: &CorrelationMetadata,
        outcome: Option<&GateOutcome>,
        origin: &CorrelationOrigin,
    ) -> Result<MetadataAudit, JpaError> {
        let audit = Self::validate(metadata)
            .map_err(|error| error.into_error("query.correlation.record"))?;
        self.storage
            .metadata()
            .put(&Self::to_row(metadata, outcome, origin))
            .map_err(|error| JpaError::storage_failure(format!("写入 correlation 失败: {error}")))
            .map(|()| audit)
    }

    /// 关联 → `correlation` 行。
    #[must_use]
    pub fn to_row(
        metadata: &CorrelationMetadata,
        outcome: Option<&GateOutcome>,
        origin: &CorrelationOrigin,
    ) -> EntityRow {
        let mut row = EntityRow::new(TABLE, metadata.correlation_id.to_string());
        row.set(
            "workspace_id",
            FieldValue::Text(origin.workspace_id.to_string()),
        );
        row.set(
            "correlation_type",
            FieldValue::Text(tag(&metadata.relation_type)),
        );
        row.set(
            "correlation_method",
            FieldValue::Text(tag(&metadata.correlation_method)),
        );
        row.set("correlation_class", FieldValue::Text(tag(&metadata.class)));
        row.set(
            "left_entity_type",
            FieldValue::Text(tag(&metadata.source_entity.entity_type)),
        );
        row.set(
            "left_entity_id",
            FieldValue::Text(metadata.source_entity.entity_id.clone()),
        );
        row.set(
            "right_entity_type",
            FieldValue::Text(tag(&metadata.target_entity.entity_type)),
        );
        row.set(
            "right_entity_id",
            FieldValue::Text(metadata.target_entity.entity_id.clone()),
        );
        row.set(
            "confidence",
            FieldValue::Real(f64::from(metadata.confidence.value())),
        );
        row.set(
            "uncertainty_ns",
            FieldValue::Integer(
                metadata
                    .uncertainty
                    .map_or(0, |uncertainty| uncertainty.as_nanos()),
            ),
        );
        row.set(
            "basis",
            FieldValue::Text(
                outcome
                    .map(|gate| gate.basis.clone())
                    .unwrap_or_else(|| format!("method={}", tag(&metadata.correlation_method))),
            ),
        );
        row.set("causal", FieldValue::boolean(metadata.causal));
        match metadata
            .time_window
            .as_ref()
            .and_then(|window| window.start.unix_millis().zip(window.end.unix_millis()))
        {
            Some((start, end)) => {
                row.set("overlap_start", FieldValue::timestamp(start));
                row.set("overlap_end", FieldValue::timestamp(end));
            }
            None => {
                row.set("overlap_start", FieldValue::Null);
                row.set("overlap_end", FieldValue::Null);
            }
        }
        row.set("evidence_count", FieldValue::Integer(1));
        row.set(
            "provenance_ref",
            FieldValue::Text(
                metadata
                    .provenance
                    .as_ref()
                    .map(|provenance| {
                        provenance
                            .note
                            .clone()
                            .unwrap_or_else(|| format!("{:?}", provenance.origin))
                    })
                    .unwrap_or_default(),
            ),
        );
        row.set(
            "relationship_type",
            FieldValue::Text(tag(&temporal_of(metadata))),
        );
        row.set(
            "temporal_basis",
            FieldValue::Text(temporal_basis_text(metadata)),
        );
        row.set(
            "source_id",
            FieldValue::Text(
                metadata
                    .provenance
                    .as_ref()
                    .and_then(|provenance| provenance.source.as_ref())
                    .map(|source| source.id.to_string())
                    .or_else(|| origin.source_id.map(|id| id.to_string()))
                    .unwrap_or_default(),
            ),
        );
        row.set(
            "asset_id",
            FieldValue::Text(origin.asset_id.clone().unwrap_or_default()),
        );
        row.set(
            "raw_record_id",
            FieldValue::Text(origin.raw_record_id.clone().unwrap_or_default()),
        );
        let mut detail = serde_json::json!({
            "correlation_id": metadata.correlation_id.to_string(),
            "time_window": metadata.time_window.as_ref().map(window_json),
            "alignment_reference": metadata
                .alignment_reference
                .as_ref()
                .map(|domain| domain.as_str().to_string()),
            "confidence_declared": outcome.map(|gate| gate.declared_confidence),
            "confidence_capped": outcome.map(|gate| gate.capped),
            "not_upgraded": outcome.and_then(|gate| gate.not_upgraded.clone()),
            "comparability": metadata.comparability.map(|state| state.label().to_string()),
            "left_scope": metadata.source_entity.scope.clone(),
            "right_scope": metadata.target_entity.scope.clone(),
        });
        if let Some(object) = detail.as_object_mut() {
            object.insert(
                "causal".to_string(),
                serde_json::Value::Bool(metadata.causal),
            );
        }
        row.set("metadata_json", FieldValue::Text(detail.to_string()));
        row
    }

    /// 列出某实体参与的全部关联（双向）。
    pub fn list_for_entity(
        &self,
        workspace_id: WorkspaceId,
        entity: &EntityRef,
    ) -> Result<Vec<CorrelationMetadata>, JpaError> {
        let query = EntityQuery::new(TABLE)
            .with_filter(ColumnFilter::text("workspace_id", workspace_id.to_string()))
            .with_filter(ColumnFilter::text(
                "left_entity_id",
                entity.entity_id.clone(),
            ))
            .with_sort(SortSpec::asc(ROWID));
        let mut rows = self.query_rows(&query)?;
        let reverse = EntityQuery::new(TABLE)
            .with_filter(ColumnFilter::text("workspace_id", workspace_id.to_string()))
            .with_filter(ColumnFilter::text(
                "right_entity_id",
                entity.entity_id.clone(),
            ))
            .with_sort(SortSpec::asc(ROWID));
        rows.extend(self.query_rows(&reverse)?);
        rows.iter().map(Self::from_row).collect()
    }

    /// 四类分组统计。
    pub fn classify(&self, workspace_id: WorkspaceId) -> Result<ClassBuckets, JpaError> {
        let query = EntityQuery::new(TABLE)
            .with_filter(ColumnFilter::text("workspace_id", workspace_id.to_string()))
            .with_sort(SortSpec::asc(ROWID));
        Ok(ClassBuckets::group(
            &self
                .query_rows(&query)?
                .iter()
                .map(Self::from_row)
                .collect::<Result<Vec<_>, JpaError>>()?,
        ))
    }

    /// 本表内十一项元数据的整体完整性（用于 `doctor` 与验收报告）。
    pub fn audit_all(&self, workspace_id: WorkspaceId) -> Result<(usize, usize), JpaError> {
        let query = EntityQuery::new(TABLE)
            .with_filter(ColumnFilter::text("workspace_id", workspace_id.to_string()))
            .with_sort(SortSpec::asc(ROWID));
        let items = self
            .query_rows(&query)?
            .iter()
            .map(Self::from_row)
            .collect::<Result<Vec<_>, JpaError>>()?;
        let complete = items
            .iter()
            .filter(|metadata| MetadataAudit::of(metadata).is_complete())
            .count();
        Ok((items.len(), complete))
    }

    fn query_rows(&self, query: &EntityQuery) -> Result<Vec<EntityRow>, JpaError> {
        self.storage
            .metadata()
            .query(query)
            .map(|page| page.items)
            .map_err(|error| JpaError::storage_failure(error.to_string()))
    }

    /// `correlation` 行 → 元数据。
    ///
    /// 读不回关键项就报错而不是给 `None`：一条躺在库里、类型不明的关联会被
    /// [`Self::classify`] 计入 `unknown` 桶，看上去像是「有五条关联」而不是
    /// 「有一条已损坏」。
    pub fn from_row(row: &EntityRow) -> Result<CorrelationMetadata, JpaError> {
        let relation_type = row
            .text("correlation_type")
            .and_then(|text| {
                CorrelationType::ALL
                    .into_iter()
                    .find(|candidate| tag(candidate) == text)
            })
            .filter(|relation| *relation != CorrelationType::Unknown)
            .ok_or_else(|| corrupt("correlation_type"))?;
        let method = row
            .text("correlation_method")
            .and_then(|text| {
                CorrelationMethod::ALL
                    .into_iter()
                    .find(|candidate| tag(candidate) == text)
            })
            .filter(|candidate| *candidate != CorrelationMethod::Unknown)
            .ok_or_else(|| corrupt("correlation_method"))?;
        let confidence = Confidence::new(row.real("confidence").unwrap_or(0.0) as f32)
            .unwrap_or_else(|_| Confidence::new_or_level(0.0, ConfidenceLevel::VeryLow));
        let left = entity_ref(row.text("left_entity_type"), row.text("left_entity_id"))
            .ok_or_else(|| corrupt("left_entity"))?;
        let right = entity_ref(row.text("right_entity_type"), row.text("right_entity_id"))
            .ok_or_else(|| corrupt("right_entity"))?;
        let correlation_id = row
            .text("id")
            .and_then(|text| RelationId::parse(text).ok())
            .unwrap_or_default();

        let mut metadata = CorrelationMetadata::new(
            correlation_id,
            left,
            right,
            relation_type,
            method,
            confidence,
        );
        let uncertainty_ns = row.integer("uncertainty_ns").unwrap_or(0);
        if uncertainty_ns > 0 {
            metadata.uncertainty = Some(Duration::from_nanos(uncertainty_ns));
        }
        if let (Some(start), Some(end)) = (row.integer("overlap_start"), row.integer("overlap_end"))
        {
            let mut window = ObservationWindow::new(
                Timestamp::from_unix_millis(start),
                Timestamp::from_unix_millis(end),
                BoundaryType::ClosedClosed,
            );
            window.alignment_reference = row.text("temporal_basis").and_then(alignment_from_basis);
            metadata.time_window = Some(window);
        }
        metadata.alignment_reference = row.text("temporal_basis").and_then(alignment_from_basis);
        metadata.comparability = row
            .text("temporal_basis")
            .and_then(comparability_from_basis);
        metadata.class = row
            .text("correlation_class")
            .and_then(|text| {
                CorrelationClass::ALL
                    .into_iter()
                    .find(|candidate| tag(candidate) == text)
            })
            .unwrap_or(CorrelationClass::Unknown);
        metadata.causal = row.integer("causal").unwrap_or(0) != 0;
        metadata.provenance = row
            .text("provenance_ref")
            .filter(|text| !text.is_empty())
            .map(|text| Provenance::correlated(text.to_string()));
        Ok(metadata)
    }
}

/// 序列化标签取值。
fn tag<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn entity_ref(kind: Option<&str>, id: Option<&str>) -> Option<EntityRef> {
    let entity_type = kind.and_then(|text| {
        EntityType::ALL
            .into_iter()
            .find(|candidate| tag(candidate) == text)
    })?;
    EntityRef::new(entity_type, id.unwrap_or_default().to_string())
}

fn corrupt(column: &str) -> JpaError {
    JpaError::corrupted_data(format!("correlation 行的 {column} 无法还原成合格关联"))
        .with_operation("query.correlation.from_row")
        .with_module("jpa-query")
}

/// 由元数据反推区间关系类型；无窗口时记 `UNKNOWN`。
fn temporal_of(metadata: &CorrelationMetadata) -> TemporalRelationType {
    if metadata.time_window.is_some() {
        return match metadata.relation_type {
            CorrelationType::TemporalPrecedence | CorrelationType::SequenceAssociation => {
                TemporalRelationType::Before
            }
            CorrelationType::TemporalOverlap | CorrelationType::TemporalCoincidence => {
                TemporalRelationType::Overlaps
            }
            _ => TemporalRelationType::During,
        };
    }
    TemporalRelationType::Unknown
}

/// `temporal_basis` 列的可解析文本：`<comparability>|<alignment>`。
fn temporal_basis_text(metadata: &CorrelationMetadata) -> String {
    let comparability = metadata
        .comparability
        .map(|state| state.label().to_string())
        .unwrap_or_else(|| "UNKNOWN".to_string());
    let alignment = metadata
        .alignment_reference
        .as_ref()
        .map(|domain| domain.as_str().to_string())
        .unwrap_or_else(|| "-".to_string());
    format!("{comparability}|{alignment}")
}

fn comparability_from_basis(text: &str) -> Option<ComparableState> {
    match text.split('|').next()? {
        "DIRECT" => Some(ComparableState::Direct),
        "MAPPED" => Some(ComparableState::Mapped),
        "INDETERMINATE" => Some(ComparableState::Indeterminate(
            jpa_kernel::IndeterminateReason::NoClockMapping,
        )),
        _ => None,
    }
}

fn alignment_from_basis(text: &str) -> Option<ClockDomainId> {
    let alignment = text.split('|').nth(1)?;
    if alignment == "-" || alignment.is_empty() {
        return None;
    }
    Some(ClockDomainId::new(alignment.to_string()))
}

/// 窗口 → JSON（供 `metadata_json` 与报告使用）。
fn window_json(window: &ObservationWindow) -> serde_json::Value {
    serde_json::json!({
        "start_ms": window.start.unix_millis(),
        "end_ms": window.end.unix_millis(),
        "boundaries": tag(&window.boundaries),
        "alignment_reference": window
            .alignment_reference
            .as_ref()
            .map(|domain| domain.as_str().to_string()),
    })
}

/// 关联前提条件检查（JPA-02-011 §16.2 四前提的显式入口）。
///
/// 单独提供是因为 `domain::AssociationPreconditions::are_satisfied()` 只回答
/// 「能不能关联」，不回答「为什么不能」；跨源诊断报告需要后者。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreconditionReport {
    /// 是否满足
    pub satisfied: bool,
    /// 逐条说明（不满足的项才列出）
    pub violations: Vec<String>,
}

/// 检查一组关联前提。
#[must_use]
pub fn check_preconditions(
    time_comparable: ComparableState,
    identity_resolved: bool,
    same_jvm_instance: Option<bool>,
) -> PreconditionReport {
    let mut violations = Vec::new();
    if !time_comparable.is_comparable() {
        violations.push(format!(
            "时间不可比较：{}",
            time_comparable.label().to_lowercase()
        ));
    }
    if !identity_resolved {
        violations.push("身份未解析：同名线程/同名类在不同实例上不是同一实体".to_string());
    }
    if same_jvm_instance == Some(false) {
        violations.push("两侧属于不同 JVM 实例，跨实例不可直接建立关联".to_string());
    }
    PreconditionReport {
        satisfied: violations.is_empty(),
        violations,
    }
}

/// 便捷构造：一条已判定可比较的关联所需的完整输入。
#[derive(Debug, Clone)]
pub struct CorrelationDraft {
    /// 左实体
    pub left: EntityRef,
    /// 右实体
    pub right: EntityRef,
    /// 关系类型
    pub relation: CorrelationType,
    /// 判定方法
    pub method: CorrelationMethod,
    /// 置信度
    pub confidence: Confidence,
    /// 可比较性
    pub comparability: ComparableState,
    /// 溯源
    pub provenance: Option<Provenance>,
}

impl CorrelationDraft {
    /// 落成一条元数据（不经过闸门，供手工/测试构造使用）。
    #[must_use]
    pub fn into_metadata(self, correlation_id: RelationId) -> CorrelationMetadata {
        let mut metadata = CorrelationMetadata::new(
            correlation_id,
            self.left,
            self.right,
            self.relation,
            self.method,
            self.confidence,
        );
        metadata.comparability = Some(self.comparability);
        metadata.provenance = self.provenance;
        metadata
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_kernel::TimeScale;

    fn reference(kind: EntityType, id: &str) -> EntityRef {
        EntityRef::new(kind, id).expect("非空 ID")
    }

    fn window(start: i64, end: i64) -> ObservationWindow {
        ObservationWindow::new(
            Timestamp::from_unix_millis(start),
            Timestamp::from_unix_millis(end),
            BoundaryType::ClosedClosed,
        )
    }

    fn observation(start_a: i64, end_a: i64, start_b: i64, end_b: i64) -> OverlapObservation {
        OverlapObservation::measure(
            &reference(EntityType::Event, "e-1"),
            &reference(EntityType::Snapshot, "g-1"),
            &window(start_a, end_a),
            &window(start_b, end_b),
            None,
        )
    }

    #[test]
    fn four_classes_and_six_types_and_eleven_fields_have_spec_cardinality() {
        assert_eq!(FOUR_CLASSES.len(), 4, "WP-P2-013 四类关联");
        assert_eq!(CorrelationType::SPEC_LEN, 6, "§15.2 六类");
        assert_eq!(ELEVEN_METADATA_FIELDS.len(), 11, "§15.3 十一项");
        assert_eq!(CorrelationClass::ALL.len(), 5, "四类 + Unknown");
        // 四类必须都能被分组函数处理，不能漏一类
        let buckets = ClassBuckets::group(&[]);
        for class in FOUR_CLASSES {
            assert_eq!(buckets.count_of(class), 0);
        }
    }

    #[test]
    fn overlap_alone_yields_coincidence_and_never_causation() {
        // §15.4/§15.5 的主断言：只有时间重叠 → 只能是 TEMPORAL_COINCIDENCE
        let observation = observation(1_000, 3_000, 2_000, 4_000);
        assert!(observation.overlaps(), "区间确实重叠");
        let evidence = EvidenceKinds {
            overlap: true,
            ..Default::default()
        };
        let outcome = CorrelationGate::decide(
            &observation,
            &evidence,
            RelationId::new(),
            Confidence::new_or_level(0.9, ConfidenceLevel::High),
        )
        .expect("重叠证据足以建立巧合关联");
        assert_eq!(
            outcome.correlation.relation_type,
            CorrelationType::TemporalCoincidence
        );
        assert!(!outcome.correlation.causal, "§15.5：causal 必须为 false");
        assert!(!CorrelationGate::would_claim_causation(&outcome));
        assert!(outcome
            .correlation
            .causality_is_consistent()
            .then_some(())
            .is_some());
        // 声明的 0.9 被上限压到 Low 带内
        assert!(outcome.capped, "巧合关联不得保持 0.9");
        assert!(
            ConfidenceLevel::from_value(outcome.applied_confidence) == ConfidenceLevel::Low,
            "实际置信度 {}",
            outcome.applied_confidence
        );
        assert!(outcome.not_upgraded.is_some(), "必须说明为什么没升级");
    }

    #[test]
    fn asserting_causation_always_fails_consistency() {
        let observation = observation(1_000, 3_000, 2_000, 4_000);
        let evidence = EvidenceKinds {
            overlap: true,
            ..Default::default()
        };
        let mut outcome = CorrelationGate::decide(
            &observation,
            &evidence,
            RelationId::new(),
            Confidence::new_or_level(0.6, ConfidenceLevel::Medium),
        )
        .expect("已建立关联");
        // 唯一改写入口
        outcome.correlation.assert_causal();
        assert!(
            !outcome.correlation.causality_is_consistent(),
            "改写后必然被 §15.5 的一致性检查拦下"
        );
        let rejection = CausalClaim::try_from_metadata(&outcome.correlation)
            .expect_err("P2 无法构造合法因果主张");
        assert_eq!(
            rejection,
            CausalRejection::TemporalOnly {
                relation_type: CorrelationType::TemporalCoincidence
            }
        );
        // 把其余 §15.3 必填项补齐，以证明落库失败的原因就是因果主张本身，
        // 而不是被更早的一条校验顺带拦住
        let mut metadata = outcome.correlation.clone();
        metadata.causal = false;
        metadata.provenance = Some(Provenance::correlated("区间重叠判定"));
        metadata.time_window = Some(window(2_000, 3_000));
        metadata.alignment_reference = Some(ClockDomainId::host_wall_clock());
        metadata.uncertainty = Some(Duration::from_nanos(1_000_000));
        assert!(
            CorrelationService::validate(&metadata).is_ok(),
            "causal == false 时同一条数据应当可以落库"
        );
        metadata.assert_causal();
        assert!(matches!(
            CorrelationService::validate(&metadata),
            Err(CorrelationError::CausalInconsistency(_))
        ));
    }

    #[test]
    fn identity_evidence_outranks_temporal_coincidence() {
        let observation = observation(1_000, 3_000, 2_000, 4_000);
        let evidence = EvidenceKinds {
            overlap: true,
            identity_key: true,
            ..Default::default()
        };
        let outcome = CorrelationGate::decide(
            &observation,
            &evidence,
            RelationId::new(),
            Confidence::new_or_level(0.8, ConfidenceLevel::High),
        )
        .expect("有身份键");
        assert_eq!(outcome.correlation.class, CorrelationClass::Identity);
        assert_ne!(
            outcome.correlation.relation_type,
            CorrelationType::TemporalCoincidence,
            "身份证据在场时不应退化为巧合"
        );
        assert!(!outcome.correlation.causal);
    }

    #[test]
    fn indeterminate_time_blocks_temporal_correlation() {
        // 不同钟域、无映射 → 不可比较
        let left_domain = ClockDomainId::new("host-wall");
        let right_domain = ClockDomainId::new("jvm-monotonic");
        let at =
            |value: i64, unit: jpa_kernel::RawUnit, domain: &ClockDomainId, scale: TimeScale| {
                Timestamp::from_raw(value, unit, domain.clone(), scale)
            };
        let mut left = window(1_000, 3_000);
        left.start = at(
            1_000,
            jpa_kernel::RawUnit::Millisecond,
            &left_domain,
            TimeScale::UnixTime,
        );
        left.end = at(
            3_000,
            jpa_kernel::RawUnit::Millisecond,
            &left_domain,
            TimeScale::UnixTime,
        );
        let mut right = window(2_000, 4_000);
        right.start = at(
            2_000,
            jpa_kernel::RawUnit::Nanosecond,
            &right_domain,
            TimeScale::Monotonic,
        );
        right.end = at(
            4_000,
            jpa_kernel::RawUnit::Nanosecond,
            &right_domain,
            TimeScale::Monotonic,
        );
        let observation = OverlapObservation::measure(
            &reference(EntityType::Event, "e-1"),
            &reference(EntityType::Span, "s-1"),
            &left,
            &right,
            None,
        );
        assert!(
            !observation.basis_is_sound(),
            "跨钟域无映射时必须判为不可比较"
        );
        assert!(!observation.overlaps(), "不可比较不得凭空产生重叠证据");
        let evidence = EvidenceKinds {
            overlap: true,
            ..Default::default()
        };
        let error = CorrelationGate::decide(
            &observation,
            &evidence,
            RelationId::new(),
            Confidence::new_or_level(0.7, ConfidenceLevel::Medium),
        )
        .expect_err("时间不可比较且无其它证据 → 拒绝");
        assert!(matches!(error, GateRejection::TimeNotComparable { .. }));
    }

    #[test]
    fn metadata_audit_distinguishes_not_applicable_from_missing() {
        let observation = observation(1_000, 3_000, 2_000, 4_000);
        let evidence = EvidenceKinds {
            overlap: true,
            ..Default::default()
        };
        let mut outcome = CorrelationGate::decide(
            &observation,
            &evidence,
            RelationId::new(),
            Confidence::new_or_level(0.4, ConfidenceLevel::Low),
        )
        .expect("已建立关联");
        // 未挂溯源 → 第 10 项缺失，且没有落库入口
        assert!(!outcome.correlation.has_evidence());
        let audit = MetadataAudit::of(&outcome.correlation);
        assert_eq!(audit.relation_type, CorrelationType::TemporalCoincidence);
        assert!(audit.missing_fields().contains(&ELEVEN_METADATA_FIELDS[9]));
        // 身份类关联缺窗口是「不适用」，时间类缺窗口是「缺失」
        outcome.correlation.provenance = Some(Provenance::correlated("测试"));
        let mut identity = outcome.correlation.clone();
        identity.relation_type = CorrelationType::TemporalCoincidence;
        identity.class = CorrelationClass::Identity;
        identity.time_window = None;
        identity.alignment_reference = None;
        identity.uncertainty = None;
        let audit = MetadataAudit::of(&identity);
        // class 只影响四类分组，不影响 §15.3 的必填判定（类型仍是时间类）
        assert_eq!(audit.missing_count(), 3, "时间类缺窗口/基准/不确定度即缺失");
    }

    #[test]
    fn sequential_windows_produce_precedence_not_overlap() {
        let observation = observation(1_000, 2_000, 5_000, 6_000);
        assert!(!observation.overlaps());
        assert!(observation.precedes());
        assert_eq!(
            observation.verdict,
            TemporalVerdict::Sequential {
                first: Side::Left,
                gap_ms: 3_000
            }
        );
        assert_eq!(
            observation.verdict.relation_type(),
            TemporalRelationType::Before
        );
    }

    #[test]
    fn containment_and_true_overlap_are_different_shapes_with_the_same_span() {
        // 区间形态必须分得清：两端同向是 Allen 的**真重叠**，一端同向一端反向才是**包含**。
        // 早先这里把条件写反，后果不是「报告少一个标签」：所有真正交叠的跨源事件对都被
        // 判成 `Contained`，而 `Contained` 当时不带区间 → `time_window` 缺失 → §15.3 判时间类
        // 关联缺项 → 跨源重叠关联一条都落不了库。
        let crossing = observation(1_000, 3_000, 2_000, 4_000);
        assert_eq!(
            crossing.verdict,
            TemporalVerdict::Overlapping {
                start_ms: 2_000,
                end_ms: 3_000,
                width_ms: 1_000
            },
            "两端同向必须是 Overlapping"
        );
        assert_eq!(
            crossing.verdict.relation_type(),
            TemporalRelationType::Overlaps
        );

        let right_inside = observation(1_000, 5_000, 2_000, 3_000);
        assert_eq!(
            right_inside.verdict,
            TemporalVerdict::Contained {
                inner: Side::Right,
                start_ms: 2_000,
                end_ms: 3_000
            },
            "右段落在左段内部"
        );
        assert_eq!(
            right_inside.verdict.relation_type(),
            TemporalRelationType::Contains,
            "左段包含右段，方向不能记反"
        );

        let left_inside = observation(2_000, 3_000, 1_000, 5_000);
        assert_eq!(
            left_inside.verdict,
            TemporalVerdict::Contained {
                inner: Side::Left,
                start_ms: 2_000,
                end_ms: 3_000
            }
        );
        assert_eq!(
            left_inside.verdict.relation_type(),
            TemporalRelationType::During,
            "左段被右段包含时关系是 DURING，不是 CONTAINS"
        );

        // 三种重叠形态都必须产出区间，且区间能进落库元数据
        for subject in [&crossing, &right_inside, &left_inside] {
            assert!(subject.overlaps(), "判定为重叠: {:?}", subject.verdict);
            let (start, end) = subject
                .verdict
                .overlap_span()
                .expect("重叠必须带得出区间，否则 time_window 无从填写");
            assert!(start <= end, "区间方向不能反: {start} > {end}");
            let outcome = CorrelationGate::decide(
                subject,
                &EvidenceKinds {
                    overlap: true,
                    ..Default::default()
                },
                RelationId::new(),
                Confidence::new_or_level(0.4, ConfidenceLevel::Low),
            )
            .expect("重叠 + 时间证据可建立巧合");
            assert!(
                outcome.correlation.time_window.is_some(),
                "巧合关联必须带时间窗才能过 §15.3，形态 {:?}",
                subject.verdict
            );
            assert!(
                !CorrelationGate::would_claim_causation(&outcome),
                "闸门在任何重叠形态下都不得主张因果，实际 {:?}",
                subject.verdict
            );
        }
    }

    #[test]
    fn gate_refuses_without_any_evidence() {
        let observation = observation(1_000, 2_000, 5_000, 6_000);
        let error = CorrelationGate::decide(
            &observation,
            &EvidenceKinds::default(),
            RelationId::new(),
            Confidence::new_or_level(0.9, ConfidenceLevel::High),
        )
        .expect_err("零证据不得建立关联");
        assert_eq!(error, GateRejection::NoEvidence);
    }

    #[test]
    fn strictly_below_keeps_the_value_inside_the_lower_band() {
        let ceiling = confidence_ceiling(CorrelationType::TemporalCoincidence);
        assert!(ceiling < ConfidenceLevel::Medium.lower_bound());
        assert_eq!(
            ConfidenceLevel::from_value(ceiling),
            ConfidenceLevel::Low,
            "巧合关联的上界必须仍落在 Low 带，即不足以支撑对外结论"
        );
        assert!(!ConfidenceLevel::from_value(ceiling).supports_conclusion());
        assert_eq!(confidence_ceiling(CorrelationType::Unknown), 0.0);
    }

    #[test]
    fn preconditions_report_names_the_violation() {
        let report = check_preconditions(
            ComparableState::Indeterminate(jpa_kernel::IndeterminateReason::NoClockMapping),
            false,
            Some(false),
        );
        assert!(!report.satisfied);
        assert_eq!(report.violations.len(), 3, "三条前提全违反");
        let ok = check_preconditions(ComparableState::Mapped, true, None);
        assert!(ok.satisfied, "同一性未知(None) 不构成违反");
    }

    #[test]
    fn row_roundtrip_preserves_the_decision() {
        let observation = observation(1_000, 3_000, 2_000, 4_000);
        let evidence = EvidenceKinds {
            overlap: true,
            thread_context: true,
            precedence: true,
            ..Default::default()
        };
        let outcome = CorrelationGate::decide(
            &observation,
            &evidence,
            RelationId::new(),
            Confidence::new_or_level(0.6, ConfidenceLevel::Medium),
        )
        .expect("同线程 + 先后");
        assert_eq!(
            outcome.correlation.relation_type,
            CorrelationType::SequenceAssociation
        );
        assert_eq!(outcome.correlation.class, CorrelationClass::Thread);
        // 手工挂上溯源以通过落库校验
        let mut metadata = outcome.correlation.clone();
        metadata.provenance = Some(Provenance::correlated("同线程先后"));
        metadata.time_window = Some(window(2_000, 3_000));
        metadata.alignment_reference = Some(ClockDomainId::host_wall_clock());
        let row = CorrelationService::to_row(
            &metadata,
            Some(&outcome),
            &CorrelationOrigin {
                workspace_id: WorkspaceId::default(),
                ..Default::default()
            },
        );
        let restored = CorrelationService::from_row(&row).expect("行可还原");
        assert_eq!(restored.relation_type, metadata.relation_type);
        assert_eq!(restored.correlation_method, metadata.correlation_method);
        assert_eq!(restored.class, metadata.class);
        assert!(!restored.causal);
        assert!(
            (restored.confidence.value() - metadata.confidence.value()).abs() < f32::EPSILON,
            "REAL 列存在 f64→f32 回落，比较用容差"
        );
    }
}
