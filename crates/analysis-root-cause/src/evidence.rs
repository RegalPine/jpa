//! 证据管理、时间关系与证据缺口（JPA-04-012 §7 证据管理引擎、§8 时间关系分析、§13 证据缺口）。
//!
//! ## 三处「不建第二套词表」的裁定（入口文档 **D-269**）
//!
//! 1. **时间关系类型**：§8.2 给了九个（含 `NEAR_IN_TIME`），但
//!    [`jpa_domain::temporal::TemporalRelationType`] 已有 JPA-02-011 §14.2 的十个
//!    （Allen 八关系 + `Indeterminate` + `Unknown`）。§8.2 的八项都能一一对上，唯一例外是
//!    `NEAR_IN_TIME` —— Allen 区间代数里**没有**「时间上接近」这一关系，它是**距离判断**
//!    而不是**顺序判断**。因此本模块不往既有枚举里塞第 11 个取值（那会动
//!    `tests/enum_cardinality.rs` 锁定的 10），改为在 [`TemporalRelation`] 上挂一个正交字段
//!    [`Proximity`]。语义上更对：一条证据完全可以既是 `BEFORE` 又是 `NEAR_IN_TIME`，
//!    把两者做成互斥枚举反而丢信息。
//! 2. **§7.2 十一类证据类型** vs `JPA-02-010 §8.2` 的十三类 [`EvidenceType`]：
//!    §7.2 缺 `GC`/`JVM 内部`/`日志`/`外部上下文`，多 `Method`/`Verification`。
//!    [`Section72Class`] 是一个**纯投影**（`total function → EvidenceType`），不落库、
//!    不新增可序列化身份，仅用于把 §10 各子节的措辞翻译到既有类型上。
//! 3. **§7.4 六类来源分类** vs 既有 [`crate::finding::Evidence`] 的 `source_kind`
//!    （kernel 产物来源：JFR/GC log/…）：两者问的不是一个问题（「哪段原始数据」vs
//!    「这条证据是直接观测还是推断」）。§7.4 落在 [`EvidenceOrigin`]，与
//!    `quality`（[`jpa_kernel::QualityState`]）配合使用，不复用也不覆盖 `source_kind`。
//!
//! ## §8.4 是本模块的硬约束
//!
//! 「当时间不确定区间重叠时，不得强行确定事件先后顺序」—— [`relate`] 在两侧不确定区间
//! 重叠时返回 [`TemporalRelationType::Indeterminate`] 而不是「按名义时刻排」。这是 R-80
//! （跨源时钟偏差致时间关系误判）的唯一机器防线，用例
//! [`tests::overlapping_uncertainty_never_produces_an_ordering`] 直接钉住。

use serde::{Deserialize, Serialize};

use jpa_domain::finding::{Evidence, EvidencePolarity, EvidenceType};
use jpa_domain::relation::EntityRef;
use jpa_domain::root_cause::{EvidenceRelation, RootCauseHypothesis};
use jpa_domain::temporal::{ObservationWindow, TemporalRelationType};
use jpa_kernel::{Confidence, QualityState, SourceKind, Timestamp};
// 只有测试给夹具做稳定身份时才直接点名 `EvidenceId`（见 [`evidence_id`]）。
#[cfg(test)]
use jpa_kernel::EvidenceId;

use crate::error::{DiagnosticError, DiagnosticResult};

/// §7.4 证据来源分类（六项，**逐字**）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EvidenceOrigin {
    /// 直接观测。
    DirectObservation,
    /// 确定性推导（纯函数的结果，例如 GC 占比 = 停顿和 / 窗口长度）。
    DerivedAnalysis,
    /// 统计估计（分位数、均值等，带抽样误差）。
    StatisticalEstimate,
    /// 关联观测（跨源时间对齐后的共现）。
    CorrelatedObservation,
    /// 推断结果（无直接观测支撑的模型推断）。
    InferredResult,
    /// 用户确认。
    UserConfirmed,
}

impl EvidenceOrigin {
    /// §7.4 六项。
    pub const ALL: [EvidenceOrigin; 6] = [
        EvidenceOrigin::DirectObservation,
        EvidenceOrigin::DerivedAnalysis,
        EvidenceOrigin::StatisticalEstimate,
        EvidenceOrigin::CorrelatedObservation,
        EvidenceOrigin::InferredResult,
        EvidenceOrigin::UserConfirmed,
    ];

    /// 落库字面值（`evidence_relation.origin` 列，Stage 3 加列）。
    pub const fn label(self) -> &'static str {
        match self {
            EvidenceOrigin::DirectObservation => "DIRECT_OBSERVATION",
            EvidenceOrigin::DerivedAnalysis => "DERIVED_ANALYSIS",
            EvidenceOrigin::StatisticalEstimate => "STATISTICAL_ESTIMATE",
            EvidenceOrigin::CorrelatedObservation => "CORRELATED_OBSERVATION",
            EvidenceOrigin::InferredResult => "INFERRED_RESULT",
            EvidenceOrigin::UserConfirmed => "USER_CONFIRMED",
        }
    }

    /// 该来源是否可参与 `CONFIRMED`（§16.5 第 2 条「高质量**直接**证据」）。
    ///
    /// `CorrelatedObservation` 不在其列：关联观测的强度依赖时钟对齐质量（§8.4），
    /// 允许它撑起 CONFIRMED 等于把 R-80 重新放进来。
    pub const fn may_support_confirmation(self) -> bool {
        matches!(
            self,
            EvidenceOrigin::DirectObservation | EvidenceOrigin::DerivedAnalysis
        )
    }

    /// §11.4 分量 \(E\)（支持证据强度）的来源系数，取值 ∈ [0,1]。
    ///
    /// 系数出处是 §7.5「质量评估应考虑数据来源可靠性」的排序，不是拟合结果；
    /// 用例 [`tests::origin_weights_are_monotone_and_bounded`] 钉住单调性，
    /// 任何「为提升评测分数而调高 `INFERRED_RESULT`」的改动都会判红（R-77）。
    pub const fn weight(self) -> f64 {
        match self {
            EvidenceOrigin::DirectObservation => 1.0,
            EvidenceOrigin::DerivedAnalysis => 0.9,
            EvidenceOrigin::StatisticalEstimate => 0.7,
            EvidenceOrigin::CorrelatedObservation => 0.6,
            EvidenceOrigin::UserConfirmed => 0.5,
            EvidenceOrigin::InferredResult => 0.3,
        }
    }
}

/// §7.5 证据质量四档（**逐字**），与 kernel 七态 [`QualityState`] 的映射面。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EvidenceQualityTier {
    /// 高。
    High,
    /// 中。
    Medium,
    /// 低。
    Low,
    /// 未知。
    Unknown,
}

impl EvidenceQualityTier {
    /// §7.5 四档。
    pub const ALL: [EvidenceQualityTier; 4] = [
        EvidenceQualityTier::High,
        EvidenceQualityTier::Medium,
        EvidenceQualityTier::Low,
        EvidenceQualityTier::Unknown,
    ];

    /// 字面值。
    pub const fn label(self) -> &'static str {
        match self {
            EvidenceQualityTier::High => "HIGH",
            EvidenceQualityTier::Medium => "MEDIUM",
            EvidenceQualityTier::Low => "LOW",
            EvidenceQualityTier::Unknown => "UNKNOWN",
        }
    }

    /// 由既有 [`QualityState`] 投影（**不**新增独立评级，ADR-008 同口径）。
    pub const fn from_quality(quality: QualityState) -> EvidenceQualityTier {
        match quality {
            QualityState::Verified => EvidenceQualityTier::High,
            QualityState::Observed => EvidenceQualityTier::High,
            // 推断证据按 §7.5 的「分析方法可靠性」只能给到 MEDIUM。
            QualityState::Inferred => EvidenceQualityTier::Medium,
            QualityState::UserProvided => EvidenceQualityTier::Medium,
            QualityState::Conflicted => EvidenceQualityTier::Low,
            QualityState::Unavailable => EvidenceQualityTier::Low,
            QualityState::Unknown => EvidenceQualityTier::Unknown,
        }
    }

    /// §11.4 分量 \(Q\) 的取值。
    pub const fn weight(self) -> f64 {
        match self {
            EvidenceQualityTier::High => 1.0,
            EvidenceQualityTier::Medium => 0.6,
            EvidenceQualityTier::Low => 0.2,
            EvidenceQualityTier::Unknown => 0.0,
        }
    }
}

/// §7.2 的十一类证据类型 → 既有 [`EvidenceType`] 的**纯投影**（模块头裁定 2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Section72Class {
    /// Metric Evidence。
    Metric,
    /// Event Evidence。
    Event,
    /// Profile Evidence。
    Profile,
    /// Trace Evidence。
    Trace,
    /// Method Evidence。
    Method,
    /// Thread Evidence。
    Thread,
    /// Lock Evidence。
    Lock,
    /// Heap Evidence。
    Heap,
    /// Runtime Evidence（JIT / Safepoint）。
    Runtime,
    /// Environment Evidence（CPU Quota / JVM 参数）。
    Environment,
    /// Verification Evidence。
    Verification,
}

impl Section72Class {
    /// §7.2 十一类。
    pub const ALL: [Section72Class; 11] = [
        Section72Class::Metric,
        Section72Class::Event,
        Section72Class::Profile,
        Section72Class::Trace,
        Section72Class::Method,
        Section72Class::Thread,
        Section72Class::Lock,
        Section72Class::Heap,
        Section72Class::Runtime,
        Section72Class::Environment,
        Section72Class::Verification,
    ];

    /// 投影到既有类型（`Method` 走 Profile：方法级数据在 JPA 里由采样派生；
    /// `Verification` 走 Experimental：§14.5 的对照实验正是验证产物）。
    pub const fn to_evidence_type(self) -> EvidenceType {
        match self {
            Section72Class::Metric => EvidenceType::MetricEvidence,
            Section72Class::Event => EvidenceType::EventEvidence,
            Section72Class::Profile => EvidenceType::ProfileEvidence,
            Section72Class::Trace => EvidenceType::TraceEvidence,
            Section72Class::Method => EvidenceType::ProfileEvidence,
            Section72Class::Thread => EvidenceType::ThreadEvidence,
            Section72Class::Lock => EvidenceType::LockEvidence,
            Section72Class::Heap => EvidenceType::HeapEvidence,
            Section72Class::Runtime => EvidenceType::JvmInternalEvidence,
            Section72Class::Environment => EvidenceType::ConfigurationEvidence,
            Section72Class::Verification => EvidenceType::ExperimentalEvidence,
        }
    }
}

/// §8.2 `NEAR_IN_TIME` 的正交表达（模块头裁定 1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Proximity {
    /// 间隔在容差内（时间上接近）。
    Within,
    /// 间隔超出容差。
    Beyond,
    /// 无法判断（缺时刻或缺映射）。
    Unknown,
}

/// 时间关联结果（§8.6 七项，逐项）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemporalRelation {
    /// 1/7 源事件。
    pub source: String,
    /// 2/7 目标事件。
    pub target: String,
    /// 3/7 关系类型（复用既有 [`TemporalRelationType`]）。
    pub relation: TemporalRelationType,
    /// 4/7 时间差（毫秒，带符号：`target - source`）。
    pub difference_ms: Option<i64>,
    /// 5/7 时钟源说明（两侧不同即 `Indeterminate`）。
    pub clock_source: Option<String>,
    /// 6/7 时间不确定度（毫秒，取两侧较大者）。
    pub uncertainty_ms: i64,
    /// 7/7 置信度。
    pub confidence: Confidence,
    /// §8.2 的接近判断（正交字段，不参与 [`TemporalRelationType`] 的基数）。
    pub proximity: Proximity,
}

impl TemporalRelation {
    /// §8.6 七项清单。
    pub const FIELD_NAMES: [&'static str; 7] = [
        "source_event",
        "target_event",
        "relation_type",
        "time_difference",
        "clock_source",
        "time_uncertainty",
        "confidence",
    ];

    /// §8.5 的可判定形式：本关系能否作为因果方向的证据。
    ///
    /// `Indeterminate` / `Unknown` 一律拒绝 —— 「时间先后只是必要参考之一」（§8.5）意味着
    /// 连先后都不确定时，方向性论断必须为零，而不是降权后继续用。
    pub fn may_orient_causality(&self) -> bool {
        matches!(
            self.relation,
            TemporalRelationType::Before | TemporalRelationType::Starts
        ) && self.confidence.value() >= 0.5
    }

    /// 是否只允许「相关」表述（§8.5 末句 + R-80 的报告口径）。
    pub fn wording_is_correlational(&self) -> bool {
        !self.may_orient_causality()
    }
}

/// 比较两个窗口的时间关系（§8.2、§8.4）。
///
/// `uncertainty_ms` 是两侧的时钟不确定半径取大者；`clock_comparable` 为假表示
/// 无跨源映射（此时**只报 UNKNOWN**，不报名义顺序）。
pub fn relate(
    source: &str,
    target: &str,
    left: &ObservationWindow,
    right: &ObservationWindow,
    uncertainty_ms: i64,
    clock_comparable: bool,
    near_tolerance_ms: i64,
) -> TemporalRelation {
    let (Some(l0), Some(l1), Some(r0), Some(r1)) = (
        left.start.unix_millis(),
        left.end.unix_millis(),
        right.start.unix_millis(),
        right.end.unix_millis(),
    ) else {
        return unknown_relation(source, target, uncertainty_ms);
    };
    if !clock_comparable {
        // §8.4：跨主机无偏差修正时，不得由名义时间戳定序。
        let mut relation = unknown_relation(source, target, uncertainty_ms);
        relation.relation = TemporalRelationType::Indeterminate;
        return relation;
    }
    let gap = if l1 <= r0 {
        r0 - l1
    } else if r1 <= l0 {
        l0 - r1
    } else {
        0
    };
    // 不确定区间重叠 ⇒ 顺序不可判（§8.4 的直接实现）。
    if gap <= uncertainty_ms && !(l1 <= r0 || r1 <= l0) {
        let mut relation = unknown_relation(source, target, uncertainty_ms);
        relation.relation = TemporalRelationType::Overlaps;
        relation.proximity = Proximity::Within;
        relation.difference_ms = Some(r0.saturating_sub(l0));
        return relation;
    }
    if gap > uncertainty_ms {
        let relation = if l1 < r0 {
            TemporalRelationType::Before
        } else {
            TemporalRelationType::After
        };
        return TemporalRelation {
            source: source.to_string(),
            target: target.to_string(),
            relation,
            difference_ms: Some(r0.saturating_sub(l0)),
            clock_source: None,
            uncertainty_ms,
            confidence: Confidence::new(0.9).expect("常数在定义域内"),
            proximity: if gap <= near_tolerance_ms {
                Proximity::Within
            } else {
                Proximity::Beyond
            },
        };
    }
    // 到这里：区间确实重叠且间隔小于不确定度 ⇒ 关系只能是不确定（不强行给 During/Contains，
    // 因为包含判断同样会被不确定度翻转）。
    let mut relation = unknown_relation(source, target, uncertainty_ms);
    relation.relation = TemporalRelationType::Indeterminate;
    relation
}

fn unknown_relation(source: &str, target: &str, uncertainty_ms: i64) -> TemporalRelation {
    TemporalRelation {
        source: source.to_string(),
        target: target.to_string(),
        relation: TemporalRelationType::Unknown,
        difference_ms: None,
        clock_source: None,
        uncertainty_ms,
        confidence: Confidence::ZERO,
        proximity: Proximity::Unknown,
    }
}

/// 证据独立性分组（§7.6：同一批采样的多种呈现**不得**重复增强置信度）。
///
/// 返回「每组保留一条」的索引清单，保留规则是确定的：组内取质量最高者，平级取
/// `evidence_id` 字典序最小者。这让 §11.4 的 \(E\) 分量不会因呈现形式增多而虚高。
///
/// 入参既可以是 `&[Evidence]` 也可以是 `&[&Evidence]`：打分侧只持有引用，
/// 不应为了数「独立来源数」把整条证据（十余个 `String` 与溯源链）再克隆一遍。
pub fn independent_subset<T: core::borrow::Borrow<Evidence>>(evidence: &[T]) -> Vec<usize> {
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for (index, item) in evidence.iter().enumerate() {
        let item = item.borrow();
        let key = item
            .independence
            .as_ref()
            .map(|group| group.origin_group.clone())
            // 未声明独立性分组的证据按「自己一组」处理，但 §11.4 会因
            // `independence.is_none()` 打折（见 ranking::evidence_independence_factor）。
            .unwrap_or_else(|| format!("unmanaged:{}", item.evidence_id));
        match groups.iter_mut().find(|(existing, _)| *existing == key) {
            Some((_, members)) => members.push(index),
            None => groups.push((key, vec![index])),
        }
    }
    let mut chosen = Vec::new();
    for (_, members) in groups {
        let best = members
            .into_iter()
            .min_by(|left, right| {
                let (left_item, right_item) = (evidence[*left].borrow(), evidence[*right].borrow());
                let left_quality = left_item.quality.confidence_cap();
                let right_quality = right_item.quality.confidence_cap();
                right_quality
                    .partial_cmp(&left_quality)
                    .unwrap_or(core::cmp::Ordering::Equal)
                    .then_with(|| left_item.evidence_id.cmp(&right_item.evidence_id))
            })
            .expect("非空组");
        chosen.push(best);
    }
    chosen.sort_unstable();
    chosen
}

/// 独立来源数量（§11.3「Evidence Independence」分量）。
pub fn independent_origin_count<T: core::borrow::Borrow<Evidence>>(evidence: &[T]) -> usize {
    independent_subset(evidence).len()
}

/// §7.8 证据追溯七项是否齐备。
///
/// 不重写一份四段链路判定：直接复用
/// [`ProvenanceExt::chain_is_complete`](jpa_domain::finding::ProvenanceExt::chain_is_complete)
/// 与 [`record_traceability_is_complete`](jpa_domain::finding::ProvenanceExt::record_traceability_is_complete)
/// —— 那两条已是 JPA-02-010 §8.6 / §24.2 的实现，在这里再造一个「差不多」的版本就是
/// 第二套事实（入口文档 **D-256** 同一口径）。
pub fn is_traceable(evidence: &Evidence) -> bool {
    let provenance_ok = evidence
        .provenance
        .as_ref()
        .is_some_and(|provenance| provenance.chain_is_complete());
    !evidence.source_reference.trim().is_empty()
        && evidence.source_kind != SourceKind::Unknown
        && evidence.observation_time.is_some()
        && provenance_ok
}

/// §13.2 证据缺口类型（十项，**逐字**）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GapType {
    /// 缺指标。
    MissingMetric,
    /// 缺 Trace。
    MissingTrace,
    /// 缺 Profile。
    MissingProfile,
    /// 缺线程证据。
    MissingThreadEvidence,
    /// 缺堆证据。
    MissingHeapEvidence,
    /// 缺运行时事件。
    MissingRuntimeEvent,
    /// 时间覆盖不足。
    InsufficientTimeCoverage,
    /// 身份不一致。
    IdentityMismatch,
    /// 采样丢失。
    SamplingLoss,
    /// 环境未知。
    EnvironmentUnknown,
}

impl GapType {
    /// §13.2 十项。
    pub const ALL: [GapType; 10] = [
        GapType::MissingMetric,
        GapType::MissingTrace,
        GapType::MissingProfile,
        GapType::MissingThreadEvidence,
        GapType::MissingHeapEvidence,
        GapType::MissingRuntimeEvent,
        GapType::InsufficientTimeCoverage,
        GapType::IdentityMismatch,
        GapType::SamplingLoss,
        GapType::EnvironmentUnknown,
    ];

    /// 字面值（`evidence_gap.type` 列）。
    pub const fn label(self) -> &'static str {
        match self {
            GapType::MissingMetric => "MISSING_METRIC",
            GapType::MissingTrace => "MISSING_TRACE",
            GapType::MissingProfile => "MISSING_PROFILE",
            GapType::MissingThreadEvidence => "MISSING_THREAD_EVIDENCE",
            GapType::MissingHeapEvidence => "MISSING_HEAP_EVIDENCE",
            GapType::MissingRuntimeEvent => "MISSING_RUNTIME_EVENT",
            GapType::InsufficientTimeCoverage => "INSUFFICIENT_TIME_COVERAGE",
            GapType::IdentityMismatch => "IDENTITY_MISMATCH",
            GapType::SamplingLoss => "SAMPLING_LOSS",
            GapType::EnvironmentUnknown => "ENVIRONMENT_UNKNOWN",
        }
    }

    /// §13.4 补充采集建议（表格六行 + 其余四项的保守建议，**逐字对应规范表**）。
    pub const fn collection_advice(self) -> &'static str {
        match self {
            GapType::MissingProfile => "低开销 CPU Sampling",
            GapType::MissingRuntimeEvent => "定向锁分析 / 补充 GC 事件",
            GapType::MissingHeapEvidence => "授权后采集快照",
            GapType::MissingTrace => "检查上下文传播和 Span 完整性",
            GapType::MissingMetric => "补充 JMX 采样或 JFR 计数器",
            GapType::MissingThreadEvidence => "定向 Thread Dump（多次间隔采样）",
            GapType::InsufficientTimeCoverage => "延长观测窗口至覆盖一次完整周期",
            GapType::IdentityMismatch => "重取目标身份（先修归属，再谈证据）",
            GapType::SamplingLoss => "提高采样频率前先核开销预算",
            GapType::EnvironmentUnknown => "补齐 §4.4 环境上下文",
        }
    }

    /// 该缺口是否阻断 `CONFIRMED`（§16.5 第 6 条「验证结果支持该机制」的前提）。
    pub const fn blocks_confirmation(self) -> bool {
        !matches!(self, GapType::SamplingLoss | GapType::MissingMetric)
    }
}

/// 缺口记录（§13.3 九项 + §13.2 的类型键）。
///
/// `domain::root_cause::EvidenceGap` 承载落库形态（Stage 3），本类型是引擎内部的
/// 计算中间态；两者的关系是「本类型 `project()` 到 domain 类型」，单向。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GapRecord {
    /// 1/9 缺口标识。
    pub id: String,
    /// 2/9 关联假设。
    pub hypothesis_id: String,
    /// 3/9 缺失证据类型（§13.2）。
    pub kind: GapType,
    /// 4/9 原因。
    pub reason: String,
    /// 5/9 影响。
    pub impact: String,
    /// 6/9 需要的采集器。
    pub required_collector: Option<String>,
    /// 7/9 需要的时间窗口。
    pub required_window: Option<ObservationWindow>,
    /// 8/9 预估开销。
    pub estimated_cost: Option<String>,
    /// 9/9 风险等级（§17.4 四级复用，不另建风险词表）。
    pub risk: crate::conclusion::RecommendationRisk,
}

impl GapRecord {
    /// §13.3 九项清单。
    pub const FIELD_NAMES: [&'static str; 9] = [
        "gap_id",
        "related_hypothesis",
        "missing_evidence_type",
        "reason",
        "impact",
        "required_collector",
        "required_time_window",
        "estimated_cost",
        "risk_level",
    ];

    /// 是否构成结论上限（§13 的缺口只要**存在**就压制升档，R-75）。
    pub fn caps_the_conclusion(&self) -> bool {
        self.kind.blocks_confirmation()
    }
}

/// 由假设的 `missing_evidence` 文本推导缺口类型。
///
/// 关键词表是**唯一**出处（避免各处各写一套 `contains("heap")`）；匹配不上时归入
/// [`GapType::MissingMetric`] 并在 `reason` 里保留原文，而不是丢弃缺口。
pub fn classify_missing(text: &str) -> GapType {
    let lower = text.to_lowercase();
    if lower.contains("heap") || lower.contains("dominator") || lower.contains("dump") {
        GapType::MissingHeapEvidence
    } else if lower.contains("trace") || lower.contains("span") {
        GapType::MissingTrace
    } else if lower.contains("profile") || lower.contains("sampling") {
        GapType::MissingProfile
    } else if lower.contains("thread") {
        GapType::MissingThreadEvidence
    } else if lower.contains("safepoint") || lower.contains("jfr") || lower.contains("event") {
        GapType::MissingRuntimeEvent
    } else if lower.contains("window") || lower.contains("coverage") {
        GapType::InsufficientTimeCoverage
    } else if lower.contains("identity") || lower.contains("instance") {
        GapType::IdentityMismatch
    } else if lower.contains("environment") || lower.contains("quota") {
        GapType::EnvironmentUnknown
    } else {
        GapType::MissingMetric
    }
}

/// 校验一组证据关系是否与证据自身极性一致（§7.7 与 §8.3 的交叉约束）。
///
/// 用途：Stage 3 落库后回读时，`evidence_relation.kind` 与 `evidence.polarity` 若互相
/// 打架（关系写 SUPPORTS 而证据极性是 CONTRADICTING），说明某处写入顺序有 bug。
pub fn relations_are_coherent(
    relations: &[EvidenceRelation],
    evidence: &[Evidence],
) -> DiagnosticResult<()> {
    for relation in relations {
        let Some(found) = evidence
            .iter()
            .find(|item| item.evidence_id.to_string() == relation.evidence_id)
        else {
            // §7.4「引用存在但原始件已不在数据集里」正是这个错误码的定义场景。
            return Err(DiagnosticError::EvidenceUnavailable);
        };
        let expected = relation.kind.to_polarity();
        if found.polarity != expected && expected != jpa_domain::finding::EvidencePolarity::Neutral
        {
            return Err(DiagnosticError::HypothesisConflict);
        }
        if relation.quality != found.quality && relation.quality > found.quality {
            // 关系记的质量高于证据本身的质量 = 注水（R-75）。
            return Err(DiagnosticError::InsufficientEvidence);
        }
    }
    Ok(())
}

/// 目标身份是否可核验（§4.4 的证据侧投影：证据声明的目标须落在上下文目标范围内）。
pub fn target_matches(evidence_target: &EntityRef, context_target: &EntityRef) -> bool {
    evidence_target == context_target
}

/// 把缺口清单投影为「本轮结论不得升档」的证据不足判定（§13.1 与 §16.4 的接缝）。
pub fn gap_blocks(gaps: &[GapRecord]) -> bool {
    gaps.iter().any(GapRecord::caps_the_conclusion)
}

/// 时刻是否落在证据观测时间内（§19.4「每项证据必须包含观测时间」的可检形式）。
pub fn moment_within(evidence: &Evidence, moment: Timestamp) -> bool {
    evidence
        .observation_time
        .as_ref()
        .and_then(|window| Some((window.start.unix_millis()?, window.end.unix_millis()?)))
        .is_some_and(|(start, end)| {
            moment
                .unix_millis()
                .is_some_and(|value| value >= start && value <= end)
        })
}

/// 证据装载的四条计数（进报告，让「证据进没进结论」是可核对的数字而不是断言）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Attachment {
    /// 本轮新增进 `supporting` 的条数。
    pub supporting: usize,
    /// 本轮新增进 `contradicting` 的条数。
    pub contradicting: usize,
    /// 因极性是 `NEUTRAL` / `CONTEXTUAL` / `UNKNOWN` 而**两侧都不计入**的条数。
    pub uncommitted: usize,
    /// 因同一 `evidence_id` 已在清单里而跳过的条数。
    pub duplicate: usize,
}

impl Attachment {
    /// 真正进入假设清单的条数。
    #[must_use]
    pub const fn committed(&self) -> usize {
        self.supporting + self.contradicting
    }
}

/// 按 §8.3 极性把证据装进假设的支持 / 反证清单（**全仓唯一装载口径**）。
///
/// 引擎的 `evaluate` 与本 crate 之外的落库调用方共用这一份实现，因此
/// 「打分看到的证据」与「落库 `evidence_relation` 的证据」不可能给出两个答案 —— 分成两份实现就是**第二套事实**（入口文档 **C2**）。
///
/// 三条硬规则：
/// 1. `NEUTRAL` / `CONTEXTUAL` / `UNKNOWN` 两侧都不计入。「这条证据与该假设相关」
///    不等于「这条证据支持该假设」（§18.3 明令）；把它塞进 `supporting` 就能凭空
///    把结论抬到 `PROBABLE`，那正是风险 **R-75**（根因误报）的成因。
/// 2. 同一 `evidence_id` 只装一次，且支持 / 反证两侧合查 —— 一条证据不能同时
///    既是支持又是反证。注意去重挡的是「同一条数两遍」，「两条不同证据其实同源」
///    由 [`independent_origin_count`] 在打分侧处理，两件事不互相替代。
/// 3. 本函数**只改清单不改状态**：[`HypothesisStatus`](jpa_domain::root_cause::HypothesisStatus)
///    的推进属 §6.3 生命周期，不由装载动作触发。
///
/// 返回的 [`Attachment`] 不标 `#[must_use]`：引擎内部的装载只关心结果清单，
/// 而编排层（`jpa-application`）要把计数写进报告，它自己接住返回值即可。
pub fn attach(hypothesis: &mut RootCauseHypothesis, evidence: &[Evidence]) -> Attachment {
    let mut out = Attachment::default();
    for item in evidence {
        let supporting = item.polarity == EvidencePolarity::Supporting;
        let contradicting = item.polarity == EvidencePolarity::Contradicting;
        if !supporting && !contradicting {
            out.uncommitted += 1;
            continue;
        }
        if hypothesis
            .supporting
            .iter()
            .chain(hypothesis.contradicting.iter())
            .any(|held| held.evidence_id == item.evidence_id)
        {
            out.duplicate += 1;
            continue;
        }
        if supporting {
            hypothesis.supporting.push(item.clone());
            out.supporting += 1;
        } else {
            hypothesis.contradicting.push(item.clone());
            out.contradicting += 1;
        }
    }
    out
}

/// 支持证据是否**都带观测时间**（§19.4 的时间维前置条件）。
///
/// 没有观测时间就无法判「原因早于结果」，此时不得声称时间兼容（§8.4 / **R-80**）。
/// 空清单返回 `false`：零证据不构成时间兼容的证据。
#[must_use]
pub fn support_is_time_stamped(hypothesis: &RootCauseHypothesis) -> bool {
    !hypothesis.supporting.is_empty()
        && hypothesis
            .supporting
            .iter()
            .all(|e| e.observation_time.is_some())
}

/// 稳定映射的测试用身份（`EvidenceId::new()` 每次不同，会让
/// [`independent_subset`] 的平局顺序不可重放）。
///
/// 放在模块层而不是 `mod tests` 里：`ranking`/`hypothesis` 的测试也要构造证据，
/// 各写一份会造出两套「什么是一条合法证据」的口径（入口文档 **D-256** 同法）。
#[cfg(test)]
pub(crate) fn evidence_id(tag: &str) -> EvidenceId {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in tag.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    EvidenceId::parse(&format!(
        "00000000-0000-4000-8000-{:012x}",
        hash & 0x0000_ffff_ffff_ffff
    ))
    .expect("合成 UUID 合法")
}

/// 一条**完整可追溯**的证据夹具（溯源链四段齐备，故 [`is_traceable`] 为真）。
///
/// 构造口径逐字对齐 `jpa_domain::finding::tests::provenance_chain_must_reach_raw_data`，
/// 避免在本 crate 里再造一个「差一点就算可追溯」的宽松版本。
#[cfg(test)]
pub(crate) fn fixture_evidence(id: &str) -> Evidence {
    use jpa_domain::finding::{EvidenceLocator, EvidencePolarity, ProvenanceExt};
    use jpa_domain::ids::AnalysisResultId;
    use jpa_domain::temporal::BoundaryType;
    use jpa_kernel::{Provenance, ProvenanceOrigin, VersionComponent, VersionInfo};

    let mut evidence = Evidence::new(
        evidence_id(id),
        EvidenceType::GcEvidence,
        format!("证据 {id}"),
        format!("gc.log:{id}"),
    )
    .expect("必填四项非空");
    evidence.quality = QualityState::Observed;
    evidence.source_kind = SourceKind::GcLog;
    evidence.locator = EvidenceLocator::FileByteRange {
        file: format!("{id}.gc"),
        start: 0,
        end: 128,
    };
    evidence.observation_time = Some(ObservationWindow::new(
        Timestamp::from_unix_millis(1_000),
        Timestamp::from_unix_millis(2_000),
        BoundaryType::ClosedClosed,
    ));
    evidence.polarity = EvidencePolarity::Supporting;
    evidence.provenance = Some(ProvenanceExt {
        raw_artifact: Some(format!("{id}.gc")),
        normalized_reference: Some(format!("dataset:1/evidence:{id}")),
        analysis_result: Some(AnalysisResultId::new()),
        derivation: Some("夹具：按 §7.8 四段链路构造".to_string()),
        algorithm_version: Some(VersionInfo::new(
            VersionComponent::Engine,
            crate::ENGINE_VERSION,
        )),
        ..ProvenanceExt::new(Provenance {
            origin: ProvenanceOrigin::Captured,
            source: None,
            location: None,
            collected_at: Some(Box::new(Timestamp::from_unix_millis(2_500))),
            note: None,
        })
    });
    evidence
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::finding::{EvidenceIndependence, EvidenceLocator};
    use jpa_domain::root_cause::EvidenceRelationKind;
    use jpa_domain::temporal::BoundaryType;

    /// 把夹具改造成**不可追溯**（只留文字定位，四段链路全缺）。
    fn untraceable(id: &str) -> Evidence {
        let mut evidence = fixture_evidence(id);
        evidence.provenance = None;
        evidence.locator = EvidenceLocator::Unlocatable;
        evidence
    }

    fn dependent(id: &str, group: &str) -> Evidence {
        let mut evidence = fixture_evidence(id);
        evidence.independence = Some(EvidenceIndependence {
            origin_group: group.to_string(),
            derived_from: None,
        });
        evidence
    }

    fn window(start: i64, end: i64) -> ObservationWindow {
        ObservationWindow::new(
            Timestamp::from_unix_millis(start),
            Timestamp::from_unix_millis(end),
            BoundaryType::ClosedClosed,
        )
    }

    #[test]
    fn the_section_7_lexicons_have_their_stated_cardinality() {
        assert_eq!(EvidenceOrigin::ALL.len(), 6, "§7.4 六类");
        assert_eq!(EvidenceQualityTier::ALL.len(), 4, "§7.5 四档");
        assert_eq!(Section72Class::ALL.len(), 11, "§7.2 十一类");
        assert_eq!(GapType::ALL.len(), 10, "§13.2 十项");
        assert_eq!(GapRecord::FIELD_NAMES.len(), 9, "§13.3 九项");
        assert_eq!(TemporalRelation::FIELD_NAMES.len(), 7, "§8.6 七项");
        // 投影必须是全函数且不退化到 UNKNOWN。
        for class in Section72Class::ALL {
            assert_ne!(class.to_evidence_type(), EvidenceType::Unknown);
        }
    }

    #[test]
    fn overlapping_uncertainty_never_produces_an_ordering() {
        // §8.4 末句 + R-80。
        let left = window(0, 1_100);
        let right = window(1_000, 2_000);
        let relation = relate("deployment", "latency-rise", &left, &right, 50, true, 60);
        assert!(
            !relation.may_orient_causality(),
            "重叠区间给出了先后顺序：{:?}",
            relation.relation
        );
        // 名义上完全分离，但不确定度大到把间隙吞掉 ⇒ 仍不可判。
        let relation = relate(
            "deployment",
            "latency-rise",
            &window(0, 100),
            &window(120, 200),
            40,
            true,
            60,
        );
        assert_eq!(relation.relation, TemporalRelationType::Indeterminate);
        assert!(!relation.may_orient_causality());
        assert!(relation.wording_is_correlational());
    }

    #[test]
    fn an_unmapped_clock_pair_is_indeterminate_not_unknown_by_default() {
        // 无时钟映射与「数据缺失」必须可区分：前者是 `Indeterminate`（我们知道有先后
        // 但不知道谁先），后者是 `Unknown`。
        let relation = relate("a", "b", &window(0, 100), &window(200, 300), 5, false, 50);
        assert_eq!(relation.relation, TemporalRelationType::Indeterminate);
        let blind = relate("a", "b", &window(0, 100), &window(200, 300), 5, true, 0);
        assert_eq!(blind.relation, TemporalRelationType::Before);
        assert_eq!(
            blind.proximity,
            Proximity::Beyond,
            "容差 0 时间隙 100ms 不可能接近"
        );
    }

    #[test]
    fn near_in_time_is_orthogonal_to_the_ordering_relation() {
        // D-269 的设计后果：同一对事件可以既 BEFORE 又 NEAR_IN_TIME。
        let relation = relate(
            "deploy",
            "spike",
            &window(0, 100),
            &window(120, 300),
            5,
            true,
            50,
        );
        assert_eq!(relation.relation, TemporalRelationType::Before);
        assert_eq!(relation.proximity, Proximity::Within);
        assert!(
            relation.may_orient_causality(),
            "先且近 ⇒ 允许作为方向性证据"
        );
    }

    #[test]
    fn same_origin_evidence_is_counted_once() {
        // §7.6：CPU Profile / 火焰图 / 热点排名是同批采样。
        let set = vec![
            dependent("ev-1", "jfr-execution-sample"),
            dependent("ev-2", "jfr-execution-sample"),
            dependent("ev-3", "jfr-execution-sample"),
            dependent("ev-4", "gc-log"),
        ];
        assert_eq!(
            independent_subset(&set).len(),
            2,
            "三份同批呈现只算一份独立证据"
        );
        assert_eq!(independent_origin_count(&set), 2);
        // 未声明分组的证据各自成组（不猜）。
        let loose = vec![fixture_evidence("ev-1"), fixture_evidence("ev-2")];
        assert_eq!(independent_subset(&loose).len(), 2);
    }

    #[test]
    fn untraceable_evidence_is_named_not_tolerated() {
        // 先证止向：夹具本身必须是可追溯的（否则下面四个断言会因「始终为假」而假通过）。
        let complete = fixture_evidence("ev-0");
        assert!(is_traceable(&complete), "夹具必须能过 §7.8 四段链");
        assert!(untraceable("ev-0").locator == EvidenceLocator::Unlocatable);
        // 然后逐个要件拆掉，每拆一个都必须掉出可追溯集。
        let mut unknown_source = fixture_evidence("ev-2");
        unknown_source.source_kind = SourceKind::Unknown;
        assert!(
            !is_traceable(&unknown_source),
            "来源类别未知时不得记为可追溯"
        );
        assert!(
            !is_traceable(&untraceable("ev-3")),
            "缺 §7.8 追溯链时不得记为可追溯"
        );
        let mut drifting = fixture_evidence("ev-4");
        drifting.observation_time = None;
        assert!(!is_traceable(&drifting), "无观测时间时无法回溯到时间范围");
        let mut anonymous = fixture_evidence("ev-5");
        anonymous.source_reference = "  ".to_string();
        assert!(!is_traceable(&anonymous), "原始数据定位为空时不得追溯");
        // 关系引用缺失时走的是另一个错误码（§7.4）而不是静默丢弃。
        assert!(
            !untraceable("ev-6").is_high_quality(),
            "溯源链被拆后不得再算高质量证据"
        );
    }

    #[test]
    fn an_incomplete_relation_set_is_reported_not_tolerated() {
        let anchor = fixture_evidence("ev-1");
        let evidence = vec![anchor.clone()];
        let known_id = anchor.evidence_id.to_string();
        let dangling = EvidenceRelation {
            id: "rel-1".into(),
            hypothesis_id: "h-1".into(),
            evidence_id: "ev-missing".into(),
            kind: EvidenceRelationKind::Supports,
            quality: QualityState::Observed,
            explanation: "引用存在但原始件已不在数据集".into(),
        };
        assert_eq!(
            relations_are_coherent(&[dangling], &evidence),
            Err(DiagnosticError::EvidenceUnavailable)
        );
        let inflated = EvidenceRelation {
            id: "rel-2".into(),
            hypothesis_id: "h-1".into(),
            evidence_id: known_id.clone(),
            kind: EvidenceRelationKind::Supports,
            quality: QualityState::Verified,
            explanation: "把关系质量抬到证据质量之上".into(),
        };
        assert_eq!(
            relations_are_coherent(&[inflated], &evidence),
            Err(DiagnosticError::InsufficientEvidence),
            "R-75 的注水路径之一"
        );
        // 极性打架：关系写 SUPPORTS 而证据极性是 CONTRADICTING。
        let mut against = anchor.clone();
        against.polarity = jpa_domain::finding::EvidencePolarity::Contradicting;
        let warring = EvidenceRelation {
            id: "rel-3".into(),
            hypothesis_id: "h-1".into(),
            evidence_id: known_id,
            kind: EvidenceRelationKind::Supports,
            quality: against.quality,
            explanation: "写入顺序 bug".into(),
        };
        assert_eq!(
            relations_are_coherent(&[warring], &[against]),
            Err(DiagnosticError::HypothesisConflict)
        );
    }

    #[test]
    fn origin_weights_are_monotone_and_bounded() {
        // R-77 的机器防线：来源系数必须由「可靠性排序」决定，不得在评测集上调。
        assert!(
            EvidenceOrigin::DirectObservation.weight() > EvidenceOrigin::DerivedAnalysis.weight()
        );
        assert!(
            EvidenceOrigin::DerivedAnalysis.weight() > EvidenceOrigin::StatisticalEstimate.weight()
        );
        assert!(EvidenceOrigin::InferredResult.weight() > 0.0);
        assert_eq!(EvidenceOrigin::InferredResult.weight(), 0.3);
        assert!(!EvidenceOrigin::CorrelatedObservation.may_support_confirmation());
        assert!(EvidenceOrigin::DirectObservation.may_support_confirmation());
        assert_eq!(EvidenceQualityTier::Unknown.weight(), 0.0);
        assert_eq!(
            EvidenceQualityTier::from_quality(QualityState::Inferred),
            EvidenceQualityTier::Medium,
            "推断证据不得进 HIGH（§7.5 的分析方法可靠性）"
        );
    }

    #[test]
    fn missing_evidence_text_always_lands_on_a_known_gap_type() {
        for text in [
            "缺少 Heap Dump",
            "no trace context",
            "CPU Profile 未采集",
            "thread dump 缺失",
            "safepoint 事件",
            "窗口覆盖不足",
            "instance identity unknown",
            "cpu quota 未知",
            "完全没听过的东西",
        ] {
            let kind = classify_missing(text);
            assert!(GapType::ALL.contains(&kind), "{text} 落到了集合外");
            assert!(!kind.collection_advice().trim().is_empty());
        }
        assert_eq!(
            classify_missing("缺少 Heap Dump"),
            GapType::MissingHeapEvidence
        );
        assert!(GapType::MissingHeapEvidence.blocks_confirmation());
        assert!(!GapType::SamplingLoss.blocks_confirmation());
    }

    #[test]
    fn a_gap_caps_the_conclusion_through_the_shared_predicate() {
        let blocking = GapRecord {
            id: "gap-1".into(),
            hypothesis_id: "h-1".into(),
            kind: GapType::MissingHeapEvidence,
            reason: "无 HPROF".into(),
            impact: "无法区分分配与保留".into(),
            required_collector: Some("heap-dump".into()),
            required_window: None,
            estimated_cost: None,
            risk: crate::conclusion::RecommendationRisk::HighRisk,
        };
        assert!(gap_blocks(std::slice::from_ref(&blocking)));
        assert!(!gap_blocks(&[]));
        let soft = GapRecord {
            kind: GapType::SamplingLoss,
            ..blocking
        };
        assert!(!gap_blocks(&[soft]));
    }

    #[test]
    fn evidence_without_an_observation_time_is_excluded_from_the_timeline() {
        let mut timed = fixture_evidence("ev-1");
        assert!(moment_within(&timed, Timestamp::from_unix_millis(1_500)));
        assert!(!moment_within(&timed, Timestamp::from_unix_millis(3_000)));
        timed.observation_time = None;
        assert!(
            !moment_within(&timed, Timestamp::from_unix_millis(1_500)),
            "§19.4 要求每项证据带观测时间；缺失时不得默认落在任何区间内"
        );
    }
}
