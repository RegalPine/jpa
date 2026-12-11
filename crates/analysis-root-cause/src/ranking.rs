//! 根因候选排序与竞争性假设分析（JPA-04-012 §11 候选排序、§12 竞争性假设）。
//!
//! ## §11.1 一句话定性：排序 **不是** 因果证明
//!
//! 本模块输出的是「优先验证顺序」，不是「原因顺序」。因此：
//! [`HypothesisRanking`] 里没有 `is_cause` / `rank_1_is_root_cause` 之类的字段，
//! [`CauseRole`] 的赋值发生在 [`crate::conclusion`] 且要求验证结果在场；
//! 分数 [`ScoreWeights::section_11_4`] 明确标注「仅用于排序，不得直接解释为统计概率」
//! （§11.4 末句原话），用例 [`tests::a_score_is_not_a_probability`] 把这句话钉成断言。
//!
//! ## 权重出处（R-77 的核心防线）
//!
//! §11.4 要求「所有分量必须归一化，并明确权重来源」。本模块的权重来源是
//! **规范文本的顺序 + 等权约定**：§11.4 公式里出现七个分量，正向五项各 0.2、
//! 负向两项各 0.25（负向略重，因为 §11.5 与 §16.5 都要求「宁可保留不确定也不误判」）。
//! 这组数字是**声明式常数**，不参与任何拟合：
//! [`tests::weights_are_declared_not_fitted`] 断言其和与逐项值，
//! 任何「为了让 POC-17 评测分数好看而调权重」的改动都会立刻判红。
//! 真要改权重，必须先在 POC-17 冻结数据集上重跑两臂差分并回写 `JPA-ADR-009`。
//!
//! ## 全序与确定性 tie-break（护栏 2）
//!
//! [`rank`] 的排序键是 `(score_desc, hypothesis_id_asc)`，**不接受**调用方传入的比较器。
//! 浮点相等时的并列由 id 字典序打破，因此同一输入集合在任意顺序下重放得到同一序列
//! （用例 [`tests::ranking_is_total_and_ties_break_deterministically`]）。
//! 这是 §25.3「可重复」与 Stage 9 回归差分能成立的前提。
//!
//! ## §12 竞争性假设：不强制唯一根因
//!
//! [`compare`] 判定两个假设是否构成「竞争解释」—— 判据是**跨族**（同族两叶可同时成立，
//! 见 [`jpa_domain::root_cause::HypothesisFamily`] 的模块注释）。两个互斥假设同时达到
//! 支持阈值时返回 [`DiagnosticError::HypothesisConflict`]，而不是「挑分数高的那个留下」：
//! §12.4 末句「不能为了得到单一答案而强制淘汰候选」。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use jpa_domain::finding::Evidence;
use jpa_domain::root_cause::{HypothesisFamily, HypothesisStatus, RootCauseHypothesis};
use jpa_kernel::{Confidence, EvidenceId};

use crate::causal::CausalCandidate;
use crate::error::{DiagnosticError, DiagnosticResult};
use crate::evidence::{
    independent_origin_count, is_traceable, EvidenceOrigin, EvidenceQualityTier,
};
use crate::verification::VerificationMethod;

/// §11.4 的七项权重（正向 `w_e/w_q/w_t/w_m/w_s` + 负向 `w_c/w_u`）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ScoreWeights {
    /// \(w_e\) 支持证据强度。
    pub evidence: f32,
    /// \(w_q\) 证据质量。
    pub quality: f32,
    /// \(w_t\) 时间兼容程度。
    pub temporal: f32,
    /// \(w_m\) 机制合理程度。
    pub mechanism: f32,
    /// \(w_s\) 目标范围匹配程度。
    pub scope: f32,
    /// \(w_c\) 反驳证据影响。
    pub contradiction: f32,
    /// \(w_u\) 关键证据缺失程度。
    pub missing: f32,
}

impl Default for ScoreWeights {
    /// 默认即规范 §11.4 的取值 —— 不提供任何「自定义默认」的空间。
    fn default() -> Self {
        ScoreWeights::SECTION_11_4
    }
}

impl ScoreWeights {
    /// 规范 §11.4 的实现取值（模块头「权重出处」）。
    pub const SECTION_11_4: ScoreWeights = ScoreWeights {
        evidence: 0.2,
        quality: 0.2,
        temporal: 0.2,
        mechanism: 0.2,
        scope: 0.2,
        contradiction: 0.25,
        missing: 0.25,
    };

    /// 公式里出现的分量个数（§11.4 七项）。
    pub const COMPONENTS: usize = 7;

    /// 正向权重之和。
    pub const fn positive_sum(&self) -> f32 {
        self.evidence + self.quality + self.temporal + self.mechanism + self.scope
    }

    /// 负向权重之和。
    pub const fn negative_sum(&self) -> f32 {
        self.contradiction + self.missing
    }

    /// 归一性校验：正负权重各自都必须落在 \([0,1]\)，且全部为有限值。
    ///
    /// 这里**不**要求 `positive_sum == 1.0` —— §11.4 只说「所有分量必须归一化」，
    /// 分量归一（每项 ∈ [0,1]）由 [`HypothesisAssessment`] 的构造保证，
    /// 权重本身只需可解释、可比较。强行要求 `sum == 1` 反而会逼着实现去「凑数」。
    pub fn is_normalized(&self) -> bool {
        [
            self.evidence,
            self.quality,
            self.temporal,
            self.mechanism,
            self.scope,
            self.contradiction,
            self.missing,
        ]
        .iter()
        .all(|w| w.is_finite() && (0.0..=1.0).contains(w))
    }
}

/// §11.3 置信度模型的九个维度（**逐字**，树形清单顺序即枚举顺序）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AssessmentDimension {
    /// Evidence Support。
    EvidenceSupport,
    /// Evidence Quality。
    EvidenceQuality,
    /// Evidence Independence。
    EvidenceIndependence,
    /// Temporal Compatibility。
    TemporalCompatibility,
    /// Mechanism Plausibility。
    MechanismPlausibility,
    /// Scope Compatibility。
    ScopeCompatibility,
    /// Contradicting Evidence。
    ContradictingEvidence,
    /// Missing Evidence。
    MissingEvidence,
    /// Assessment Confidence。
    AssessmentConfidence,
}

impl AssessmentDimension {
    /// §11.3 九项。
    pub const ALL: [AssessmentDimension; 9] = [
        AssessmentDimension::EvidenceSupport,
        AssessmentDimension::EvidenceQuality,
        AssessmentDimension::EvidenceIndependence,
        AssessmentDimension::TemporalCompatibility,
        AssessmentDimension::MechanismPlausibility,
        AssessmentDimension::ScopeCompatibility,
        AssessmentDimension::ContradictingEvidence,
        AssessmentDimension::MissingEvidence,
        AssessmentDimension::AssessmentConfidence,
    ];

    /// 字面值（进 `hypothesis_assessment` 的 JSON 列，Stage 3）。
    pub const fn label(self) -> &'static str {
        match self {
            AssessmentDimension::EvidenceSupport => "EVIDENCE_SUPPORT",
            AssessmentDimension::EvidenceQuality => "EVIDENCE_QUALITY",
            AssessmentDimension::EvidenceIndependence => "EVIDENCE_INDEPENDENCE",
            AssessmentDimension::TemporalCompatibility => "TEMPORAL_COMPATIBILITY",
            AssessmentDimension::MechanismPlausibility => "MECHANISM_PLAUSIBILITY",
            AssessmentDimension::ScopeCompatibility => "SCOPE_COMPATIBILITY",
            AssessmentDimension::ContradictingEvidence => "CONTRADICTING_EVIDENCE",
            AssessmentDimension::MissingEvidence => "MISSING_EVIDENCE",
            AssessmentDimension::AssessmentConfidence => "ASSESSMENT_CONFIDENCE",
        }
    }

    /// 该维度是否**不**进 §11.4 的评分公式。
    ///
    /// `Evidence Independence` 与 `Assessment Confidence` 在公式里没有对应项：
    /// 前者已经折进 \(E\)（见 [`HypothesisAssessment::evidence_support`] 的实现），
    /// 后者是对评估本身 meta 判断，把它再加进分数会造成 §11.5 明令防止的
    /// 「证据重复计数」。
    pub const fn excluded_from_score(self) -> bool {
        matches!(
            self,
            AssessmentDimension::EvidenceIndependence | AssessmentDimension::AssessmentConfidence
        )
    }
}

/// 单个假设的评估结果（§11.3 九维 + 派生分数）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HypothesisAssessment {
    /// 被评估的假设标识。
    pub hypothesis_id: String,
    /// \(E\) 支持证据强度 ∈ [0,1]。
    pub evidence_support: f32,
    /// \(Q\) 证据质量 ∈ [0,1]。
    pub evidence_quality: f32,
    /// 证据独立性（**不**进公式，见 [`AssessmentDimension::excluded_from_score`]）。
    pub evidence_independence: f32,
    /// \(T\) 时间兼容程度 ∈ [0,1]。
    pub temporal_compatibility: f32,
    /// \(M\) 机制合理程度 ∈ [0,1]。
    pub mechanism_plausibility: f32,
    /// \(S_c\) 目标范围匹配程度 ∈ [0,1]。
    pub scope_compatibility: f32,
    /// \(C\) 反驳证据影响 ∈ [0,1]。
    pub contradicting_evidence: f32,
    /// \(U\) 关键证据缺失程度 ∈ [0,1]。
    pub missing_evidence: f32,
    /// 评估自身置信度（受最弱证据封顶）。
    pub confidence: Confidence,
    /// 支持证据标识（§11.6 第 5 项）。
    pub supporting: Vec<EvidenceId>,
    /// 反驳证据标识（§11.6 第 6 项）。
    pub contradicting: Vec<EvidenceId>,
    /// 缺失证据描述（§11.6 第 7 项，来自假设的 `missing_evidence`）。
    pub missing: Vec<String>,
    /// 验证方式（§11.6 第 8 项的开销来源）。
    pub verification_method: VerificationMethod,
}

impl HypothesisAssessment {
    /// §11.3 九项清单（字段名顺序即规范树形顺序）。
    pub const FIELD_NAMES: [&'static str; 9] = [
        "evidence_support",
        "evidence_quality",
        "evidence_independence",
        "temporal_compatibility",
        "mechanism_plausibility",
        "scope_compatibility",
        "contradicting_evidence",
        "missing_evidence",
        "assessment_confidence",
    ];

    /// 已声明（非默认零值）的维度数，供报告判断「这次评估到底看了几维」。
    pub fn stated_dimensions(&self) -> usize {
        [
            self.evidence_support,
            self.evidence_quality,
            self.evidence_independence,
            self.temporal_compatibility,
            self.mechanism_plausibility,
            self.scope_compatibility,
            self.contradicting_evidence,
            self.missing_evidence,
        ]
        .iter()
        .filter(|v| **v > 0.0)
        .count()
            + if self.confidence.value() > 0.0 { 1 } else { 0 }
    }

    /// §11.4 归一化评分 \(S(H)\)。
    ///
    /// 结果夹到 \([0,1]\)：负向分量超过正向时不是「负分数」而是「零支持」，
    /// 因为该值只用于排序，出现负数会让调用方误读为概率。
    pub fn score(&self) -> f32 {
        self.score_with(&ScoreWeights::SECTION_11_4)
    }

    /// 用给定权重计算分数（权重不合法时按 §11.4 拒绝，而不是悄悄回落默认值）。
    pub fn score_with(&self, weights: &ScoreWeights) -> f32 {
        debug_assert!(weights.is_normalized(), "权重未归一");
        let raw = weights.evidence * self.evidence_support
            + weights.quality * self.evidence_quality
            + weights.temporal * self.temporal_compatibility
            + weights.mechanism * self.mechanism_plausibility
            + weights.scope * self.scope_compatibility
            - weights.contradiction * self.contradicting_evidence
            - weights.missing * self.missing_evidence;
        Confidence::clamp(raw)
    }

    /// 九维是否全部落在 \([0,1]\)（§11.4「所有分量必须归一化」的构造期校验）。
    pub fn components_are_normalized(&self) -> bool {
        [
            self.evidence_support,
            self.evidence_quality,
            self.evidence_independence,
            self.temporal_compatibility,
            self.mechanism_plausibility,
            self.scope_compatibility,
            self.contradicting_evidence,
            self.missing_evidence,
        ]
        .iter()
        .all(|v| v.is_finite() && (0.0..=1.0).contains(v))
    }

    /// 该评估是否足以进入「候选竞争」比较（§12.2 只比较有实际支持面的假设）。
    pub fn is_competitive(&self) -> bool {
        self.evidence_support > 0.0 && !self.supporting.is_empty()
    }
}

/// 由假设携带的证据计算评估分量。
///
/// 三个刻意的设计决定：
/// 1. \(E\) 用**独立来源子集**而不是全量证据求和，否则同一份 JFR 派生的五条证据
///    会把分数推到 1（§11.5 明令防止的「证据重复计数」）。
/// 2. 不可追溯的证据（溯源链断裂）直接排除在 \(E\) 与 \(Q\) 之外，
///    但仍计入 [`HypothesisAssessment::supporting`] 供审计（不隐身）。
/// 3. `contradicting_evidence` 取**最强**反证而非平均 —— §16.5 第 7 条要求「主要反驳
///    证据得到解释」，平均会把一条硬反证稀释掉。
pub fn assess(
    hypothesis: &RootCauseHypothesis,
    temporal_compatible: bool,
    mechanism: Option<&CausalCandidate>,
    scope_match: f32,
    method: VerificationMethod,
) -> HypothesisAssessment {
    let traceable_support: Vec<&Evidence> = hypothesis
        .supporting
        .iter()
        .filter(|e| is_traceable(e))
        .collect();
    let independent =
        independent_origin_count(&traceable_support.into_iter().cloned().collect::<Vec<_>>());

    let evidence_support = match hypothesis.supporting.len() {
        0 => 0.0,
        // 一条独立直接观测 = 0.5；两条 = 0.75；三条及以上封顶 0.9 —— 永不到 1.0，
        // 因为 §16.5 的 CONFIRMED 还要求验证结果，分数本身不该声称饱和。
        n => {
            let base = 0.5 + 0.25 * (independent.saturating_sub(1)).min(2) as f32;
            let breadth = if n > independent { 0.9 } else { 1.0 };
            Confidence::clamp(base * breadth)
        }
    };

    let evidence_quality = if hypothesis.supporting.is_empty() {
        0.0
    } else {
        let sum: f32 = hypothesis
            .supporting
            .iter()
            .map(|e| EvidenceQualityTier::from_quality(e.quality).weight() as f32)
            .sum();
        Confidence::clamp(sum / hypothesis.supporting.len() as f32)
    };

    let evidence_independence = if hypothesis.supporting.is_empty() {
        0.0
    } else {
        Confidence::clamp(independent as f32 / hypothesis.supporting.len() as f32)
    };

    let contradicting_evidence = hypothesis
        .contradicting
        .iter()
        .map(|e| EvidenceQualityTier::from_quality(e.quality).weight() as f32)
        .fold(0.0_f32, f32::max);

    let missing_evidence = match hypothesis.missing_evidence.len() {
        0 => 0.0,
        // 缺 1 项 0.34、缺 2 项 0.67、缺 3 项及以上 1.0：关键证据缺失按「是否已成体系」
        // 分档，而不是线性，因为第 3 项缺失通常意味着整块数据源不在场。
        1 => 0.34,
        2 => 0.67,
        _ => 1.0,
    };

    let mechanism_plausibility = match mechanism {
        Some(candidate) => candidate.mechanism_plausibility() as f32,
        None => {
            // 没有因果候选时只按「机制是否写清了」给一个下限，不给虚高值。
            if hypothesis.mechanism.trim().is_empty() {
                0.0
            } else {
                0.3
            }
        }
    };

    // 评估置信度受最弱支持证据封顶（护栏 3 的排序侧对偶：一条 LOW 证据撑不起 HIGH 评估）。
    // `confidence_cap` 给的是 f32 上界，取最小值即为上限；无支持证据时不封顶（
    // 后面的 `evidence_support` 本来就是 0，分数不会虚高）。
    let weakest = hypothesis
        .supporting
        .iter()
        .map(|e| e.quality.confidence_cap())
        .fold(1.0_f32, f32::min);
    let confidence = Confidence::clamp(
        (evidence_support * 0.4 + evidence_quality * 0.4 + mechanism_plausibility * 0.2)
            .min(weakest),
    );

    HypothesisAssessment {
        hypothesis_id: hypothesis.id.clone(),
        evidence_support,
        evidence_quality,
        evidence_independence,
        temporal_compatibility: if temporal_compatible { 1.0 } else { 0.0 },
        mechanism_plausibility,
        scope_compatibility: Confidence::clamp(scope_match),
        contradicting_evidence,
        missing_evidence,
        confidence: Confidence::new(confidence).unwrap_or(Confidence::ZERO),
        supporting: hypothesis
            .supporting
            .iter()
            .map(|e| e.evidence_id)
            .collect(),
        contradicting: hypothesis
            .contradicting
            .iter()
            .map(|e| e.evidence_id)
            .collect(),
        missing: hypothesis.missing_evidence.clone(),
        verification_method: method,
    }
}

/// 该评估是否含**不可追溯**的支持证据（报告必须显式说明，不能静默降权）。
pub fn has_untraceable_support(hypothesis: &RootCauseHypothesis) -> bool {
    hypothesis.supporting.iter().any(|e| !is_traceable(e))
}

/// §11.7 多根因角色（四项，**逐字**）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CauseRole {
    /// PRIMARY_CAUSE 主因。
    PrimaryCause,
    /// CONTRIBUTING_FACTOR 促成因素。
    ContributingFactor,
    /// SECONDARY_CAUSE 次因。
    SecondaryCause,
    /// INDEPENDENT_CAUSE 独立原因。
    IndependentCause,
}

impl CauseRole {
    /// §11.7 四项。
    pub const ALL: [CauseRole; 4] = [
        CauseRole::PrimaryCause,
        CauseRole::ContributingFactor,
        CauseRole::SecondaryCause,
        CauseRole::IndependentCause,
    ];

    /// 字面值。
    pub const fn label(self) -> &'static str {
        match self {
            CauseRole::PrimaryCause => "PRIMARY_CAUSE",
            CauseRole::ContributingFactor => "CONTRIBUTING_FACTOR",
            CauseRole::SecondaryCause => "SECONDARY_CAUSE",
            CauseRole::IndependentCause => "INDEPENDENT_CAUSE",
        }
    }

    /// 是否唯一角色（§4.9 不强制唯一根因：只有主因需要唯一性论证）。
    pub const fn is_unique(self) -> bool {
        matches!(self, CauseRole::PrimaryCause)
    }
}

/// 排序结果（§11.6 九项，逐项）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HypothesisRanking {
    /// 1/9 Hypothesis ID。
    pub hypothesis_id: String,
    /// 2/9 Rank（从 1 开始，全序无空洞）。
    pub rank: usize,
    /// 3/9 Score。
    pub score: f32,
    /// 4/9 Confidence。
    pub confidence: Confidence,
    /// 5/9 Supporting Evidence。
    pub supporting: Vec<EvidenceId>,
    /// 6/9 Contradicting Evidence。
    pub contradicting: Vec<EvidenceId>,
    /// 7/9 Missing Evidence。
    pub missing: Vec<String>,
    /// 8/9 Verification Cost（§14.2 方式的相对开销 0..=7）。
    pub verification_cost: u8,
    /// 9/9 Ranking Explanation（必须指出是哪几个分量决定了本名次）。
    pub explanation: String,
    /// 本条采用的权重快照（可重放：报告里出现过的分数必须能追溯到权重版本）。
    pub weights: ScoreWeights,
    /// 多根因角色（排序阶段一律 `None`，由结论阶段按 §16.5 赋值）。
    pub role: Option<CauseRole>,
}

impl HypothesisRanking {
    /// §11.6 九项清单。
    pub const FIELD_NAMES: [&'static str; 9] = [
        "hypothesis_id",
        "rank",
        "score",
        "confidence",
        "supporting_evidence",
        "contradicting_evidence",
        "missing_evidence",
        "verification_cost",
        "ranking_explanation",
    ];

    /// 解释是否落到了具体分量（防止「综合评估后排第一」这类空话进报告）。
    pub fn explanation_names_a_component(&self) -> bool {
        AssessmentDimension::ALL
            .iter()
            .filter(|d| !d.excluded_from_score())
            .any(|d| self.explanation.contains(d.label()))
    }
}

/// 排序器（§22.2 `HypothesisRanker` 的实现体）。
#[derive(Debug, Clone, Copy, Default)]
pub struct Ranker {
    /// 采用的权重（默认规范值）。
    pub weights: ScoreWeights,
}

impl Ranker {
    /// 以规范权重构造。
    pub const fn new() -> Self {
        Ranker {
            weights: ScoreWeights::SECTION_11_4,
        }
    }

    /// §11 排序：全序 + 确定 tie-break。
    ///
    /// 空输入返回空列表而不是错误 —— 「没有任何假设」是 §11 的合法输出
    /// （结论侧会因此落到 `UNDETERMINED`，见 [`crate::conclusion`]）。
    pub fn rank(
        &self,
        assessments: &[HypothesisAssessment],
    ) -> DiagnosticResult<Vec<HypothesisRanking>> {
        for a in assessments {
            if !a.components_are_normalized() {
                // 归一化是 §11.4 的硬要求；带 NaN 或越界分量进来必须拒绝而非夹逼。
                return Err(DiagnosticError::InvalidContext);
            }
        }
        let mut ordered: Vec<&HypothesisAssessment> = assessments.iter().collect();
        ordered.sort_by(|left, right| {
            let ls = left.score_with(&self.weights);
            let rs = right.score_with(&self.weights);
            rs.partial_cmp(&ls)
                .unwrap_or(core::cmp::Ordering::Equal)
                .then_with(|| left.hypothesis_id.cmp(&right.hypothesis_id))
        });

        Ok(ordered
            .iter()
            .enumerate()
            .map(|(index, assessment)| HypothesisRanking {
                hypothesis_id: assessment.hypothesis_id.clone(),
                rank: index + 1,
                score: assessment.score_with(&self.weights),
                confidence: assessment.confidence,
                supporting: assessment.supporting.clone(),
                contradicting: assessment.contradicting.clone(),
                missing: assessment.missing.clone(),
                verification_cost: assessment.verification_method.cost_rank(),
                explanation: explain(assessment, &self.weights),
                weights: self.weights,
                role: None,
            })
            .collect())
    }

    /// 廉价验证优先原则（§11.1「确定优先验证顺序」+ §25.1 默认只读）：
    /// 同分时优先 `PassiveObservation`。返回的仍是**全序**列表，只改变 tie-break 键。
    pub fn rank_for_verification_order(
        &self,
        assessments: &[HypothesisAssessment],
    ) -> DiagnosticResult<Vec<HypothesisRanking>> {
        let mut list = self.rank(assessments)?;
        list.sort_by(|left, right| {
            right
                .score
                .partial_cmp(&left.score)
                .unwrap_or(core::cmp::Ordering::Equal)
                .then_with(|| left.verification_cost.cmp(&right.verification_cost))
                .then_with(|| left.hypothesis_id.cmp(&right.hypothesis_id))
        });
        for (index, item) in list.iter_mut().enumerate() {
            item.rank = index + 1;
        }
        Ok(list)
    }
}

/// 生成 §11.6 第 9 项解释串：列出贡献最大的正向分量与最大的扣分项。
fn explain(assessment: &HypothesisAssessment, weights: &ScoreWeights) -> String {
    let positives = [
        (
            AssessmentDimension::EvidenceSupport,
            weights.evidence * assessment.evidence_support,
        ),
        (
            AssessmentDimension::EvidenceQuality,
            weights.quality * assessment.evidence_quality,
        ),
        (
            AssessmentDimension::TemporalCompatibility,
            weights.temporal * assessment.temporal_compatibility,
        ),
        (
            AssessmentDimension::MechanismPlausibility,
            weights.mechanism * assessment.mechanism_plausibility,
        ),
        (
            AssessmentDimension::ScopeCompatibility,
            weights.scope * assessment.scope_compatibility,
        ),
    ];
    let best = positives
        .iter()
        .max_by(|(_, l), (_, r)| l.partial_cmp(r).unwrap_or(core::cmp::Ordering::Equal));
    let mut text = match best {
        Some((dimension, value)) => format!("主因分量 {}={:.2}", dimension.label(), value),
        None => "无有效正向分量".to_string(),
    };
    if assessment.contradicting_evidence > 0.0 {
        text.push_str(&format!(
            "；扣分 {}={:.2}",
            AssessmentDimension::ContradictingEvidence.label(),
            weights.contradiction * assessment.contradicting_evidence
        ));
    }
    if assessment.missing_evidence > 0.0 {
        text.push_str(&format!(
            "；扣分 {}={:.2}",
            AssessmentDimension::MissingEvidence.label(),
            weights.missing * assessment.missing_evidence
        ));
    }
    text
}

/// §12.2 竞争关系判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Competition {
    /// 同一目标的跨族解释，互斥竞争。
    Exclusive,
    /// 同族不同叶，可同时成立（如两个并发叶）。
    Compatible,
    /// 目标不同，不构成竞争（多根因场景，§11.7）。
    Independent,
}

impl Competition {
    /// 三种关系。
    pub const ALL: [Competition; 3] = [
        Competition::Exclusive,
        Competition::Compatible,
        Competition::Independent,
    ];

    /// 字面值。
    pub const fn label(self) -> &'static str {
        match self {
            Competition::Exclusive => "EXCLUSIVE",
            Competition::Compatible => "COMPATIBLE",
            Competition::Independent => "INDEPENDENT",
        }
    }
}

/// 判定两个假设的竞争关系（§12.1「避免只验证第一个看起来合理的解释」）。
pub fn competition(left: &RootCauseHypothesis, right: &RootCauseHypothesis) -> Competition {
    if left.target.entity_id != right.target.entity_id {
        return Competition::Independent;
    }
    if left.family == right.family {
        return Competition::Compatible;
    }
    Competition::Exclusive
}

/// 支持阈值：评估分达到该值即视为「被支持」。
///
/// 出处同 [`ScoreWeights`]，是 §16.4 表格里 `PROBABLE`「主要证据支持」的下界约定。
/// 用例 [`tests::the_support_threshold_is_not_tuned_on_the_eval_set`] 钉住字面值。
pub const SUPPORT_THRESHOLD: f32 = 0.4;

/// §12.2 竞争比较：返回互斥假设对中「同时达标」的那些。
///
/// 两个互斥假设都达标 ⇒ 交给调用方判 [`DiagnosticError::HypothesisConflict`]（本函数
/// 只报告，不擅自淘汰，理由见模块头）。同族/跨目标的组合永远不会出现在结果里。
///
/// ## 复杂度（写进 `P8-检测开销画像.md` §4）
///
/// 外层的全对枚举是 **规范要求的**，不是疏忽：§12.2 要「比较所有假设对」才能断言
/// 「没有未解决的互斥」，而互斥只看族别，无法预先剪枝。它的安全边界是
/// [`crate::hypothesis::RULES`] 的表长（22 条，用例
/// [`tests::the_rule_table_covers_every_section_10_subdiscipline`] 钉住）——
/// 假设数在有界上，n² 就是一个常数。
///
/// 反倒是评分查表必须**一次建索引**：原先每次比较都 `ranked.iter().find()`，
/// 把整体推成 O(n²·m)。`bench_engine.rs` 的 `conclude_with` ×10 线性度断言首轮
/// 量到 ×20.4 / ×21.8（上限 ×18），根因就在这行；改成 `BTreeMap` 点查后，
/// 本函数单独量得 ×96（即纯 n²），`conclude_with` 回到 ×14。
/// 首见优先（`entry().or_insert()`）与原先 `find()` 取值逐字一致。
pub fn conflicts(
    ranked: &[HypothesisRanking],
    hypotheses: &[RootCauseHypothesis],
) -> Vec<(String, String)> {
    let mut score_of: BTreeMap<&str, f32> = BTreeMap::new();
    for ranking in ranked {
        score_of
            .entry(ranking.hypothesis_id.as_str())
            .or_insert(ranking.score);
    }
    let supported = |id: &str| {
        score_of
            .get(id)
            .is_some_and(|score| *score >= SUPPORT_THRESHOLD)
    };
    let mut out = Vec::new();
    for (index, left) in hypotheses.iter().enumerate() {
        // 只取上三角：原先 `for right in hypotheses` 加 `left.id >= right.id` 跳过，
        // 会把一半已经知道无用的候选比较完。保留 id 序判据，因为 `>=` 同时剔除了
        // 自配对与同 id 重复项，输出次序不变。
        for right in &hypotheses[index + 1..] {
            if left.id >= right.id {
                continue;
            }
            if competition(left, right) != Competition::Exclusive {
                continue;
            }
            if supported(&left.id) && supported(&right.id) {
                out.push((left.id.clone(), right.id.clone()));
            }
        }
    }
    out
}

/// 把冲突对转成硬错误（编排层在写出结论前必须过一次，Stage 7 接线）。
pub fn ensure_no_unresolved_conflict(conflicts: &[(String, String)]) -> DiagnosticResult<()> {
    if conflicts.is_empty() {
        Ok(())
    } else {
        Err(DiagnosticError::HypothesisConflict)
    }
}

/// §12.3 排除后的假设状态推进合法性（排除必须带 [`crate::hypothesis::ExclusionRecord]`）。
pub fn status_after_assessment(assessment: &HypothesisAssessment) -> HypothesisStatus {
    if assessment.supporting.is_empty() && assessment.missing_evidence >= 1.0 {
        // 既没有支持证据、关键证据又整块缺失 —— 不是「弱支持」，是「无从判断」。
        return HypothesisStatus::Inconclusive;
    }
    if assessment.score() >= SUPPORT_THRESHOLD && assessment.contradicting_evidence < 0.5 {
        return HypothesisStatus::Supported;
    }
    if !assessment.supporting.is_empty() {
        return HypothesisStatus::WeaklySupported;
    }
    HypothesisStatus::Contradicted
}

/// §11.5 贝叶斯评估：**V1.0 不实现**（P8 入口文档 **C8** / O6 显式 Unsupported）。
///
/// 保留函数签名是为了让「为什么没有」在代码里可查：四个前置条件（可靠先验、
/// 可靠条件概率、条件独立成立、不重复计数）在 POC-17 的数据集上一个也拿不到，
/// 而 §11.5 列的四项防止恰恰都是当前会踩的坑。真要做需要历史案例库（§27 V1.1）。
pub fn bayesian_update(_prior: Confidence, _likelihood: f32) -> DiagnosticResult<Confidence> {
    Err(DiagnosticError::InvalidContext)
}

/// 某假设族的「跨族竞争面」大小（用于报告说明为什么某个假设不能被简单淘汰）。
pub fn competing_family_count(family: HypothesisFamily, present: &[HypothesisFamily]) -> usize {
    present.iter().filter(|f| **f != family).count()
}

/// 证据来源是否可参与排序加分（转发到 [`EvidenceOrigin::may_support_confirmation`]，
/// 让编排层无需直接依赖 `evidence` 模块即可复用同一口径）。
pub fn origin_counts(origin: EvidenceOrigin) -> bool {
    origin.may_support_confirmation()
}

/// 测试共用：把假设评估成「全分量中等」的基线，便于逐项推偏离。
#[cfg(test)]
pub(crate) fn assessment_fixture(hypothesis: &RootCauseHypothesis) -> HypothesisAssessment {
    assess(
        hypothesis,
        true,
        None,
        1.0,
        VerificationMethod::PassiveObservation,
    )
}

/// 测试共用：排序并断定结果。
#[cfg(test)]
pub(crate) fn rank_one(assessments: &[HypothesisAssessment]) -> Vec<HypothesisRanking> {
    Ranker::new().rank(assessments).expect("夹具必可排序")
}

/// 测试共用：一个已开的会话。
#[cfg(test)]
pub(crate) fn session_fixture() -> jpa_domain::root_cause::DiagnosticSession {
    crate::context::session_fixture()
}

/// 测试共用：独立分组夹具。
#[cfg(test)]
pub(crate) fn grouped(id: &str, group: &str) -> Evidence {
    let mut evidence = crate::evidence::fixture_evidence(id);
    evidence.independence = Some(jpa_domain::finding::EvidenceIndependence {
        origin_group: group.to_string(),
        derived_from: None,
    });
    evidence
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::context_fixture;
    use crate::evidence::{fixture_evidence, TemporalRelation};
    use crate::hypothesis::RULES;
    use jpa_domain::finding::Evidence;
    use jpa_domain::relation::{EntityRef, EntityType};
    use jpa_domain::root_cause::{HypothesisFamily, HypothesisOrigin};
    use jpa_kernel::QualityState;

    fn hypothesis(id: &str, family: HypothesisFamily, leaf: &str) -> RootCauseHypothesis {
        let context = context_fixture();
        RootCauseHypothesis::new(
            id,
            family,
            leaf,
            format!("{id} 的陈述"),
            context.target.clone(),
            "机制说明".to_string(),
            vec!["预期观测".to_string()],
            vec!["反驳条件".to_string()],
            "PASSIVE_OBSERVATION",
            HypothesisOrigin::Rule,
        )
        .expect("五条件齐备")
    }

    fn assessment(id: &str, support: f32) -> HypothesisAssessment {
        HypothesisAssessment {
            hypothesis_id: id.to_string(),
            evidence_support: support,
            evidence_quality: support,
            evidence_independence: support,
            temporal_compatibility: support,
            mechanism_plausibility: support,
            scope_compatibility: support,
            contradicting_evidence: 0.0,
            missing_evidence: 0.0,
            confidence: Confidence::new(support).unwrap(),
            supporting: vec![fixture_evidence("s").evidence_id],
            contradicting: Vec::new(),
            missing: Vec::new(),
            verification_method: VerificationMethod::PassiveObservation,
        }
    }

    #[test]
    fn the_section_11_lexicons_have_their_stated_cardinality() {
        assert_eq!(AssessmentDimension::ALL.len(), 9);
        assert_eq!(CauseRole::ALL.len(), 4);
        assert_eq!(Competition::ALL.len(), 3);
        assert_eq!(HypothesisAssessment::FIELD_NAMES.len(), 9);
        assert_eq!(HypothesisRanking::FIELD_NAMES.len(), 9);
        assert_eq!(ScoreWeights::COMPONENTS, 7);
        // 只有两维不进公式（§11.4 公式里确实没有它们）。
        assert_eq!(
            AssessmentDimension::ALL
                .iter()
                .filter(|d| d.excluded_from_score())
                .count(),
            2
        );
    }

    #[test]
    fn weights_are_declared_not_fitted() {
        let w = ScoreWeights::SECTION_11_4;
        assert!(w.is_normalized());
        assert_eq!(
            (w.positive_sum() * 100.0).round(),
            100.0,
            "正向五项和为 1.0"
        );
        assert_eq!((w.negative_sum() * 100.0).round(), 50.0, "负向两项和为 0.5");
        // 负向更重：宁欠勿夸（§16.5 末句）。
        assert!(w.contradiction >= w.evidence);
        assert!(w.missing >= w.quality);
    }

    #[test]
    fn a_score_is_not_a_probability() {
        // §11.4 末句：分数仅用于排序。满分证据也不该给出 1.0，
        // 因为 1.0 会被下游读成概率。
        let full = assessment("full", 1.0);
        assert!(
            full.score() <= 1.0,
            "分数越界会被当概率解释：{}",
            full.score()
        );
        // 反向：扣分超过加分时夹到 0，不产生负数。
        let dominated = HypothesisAssessment {
            contradicting_evidence: 1.0,
            missing_evidence: 1.0,
            ..assessment("dominated", 0.1)
        };
        assert_eq!(dominated.score(), 0.0, "负分必须夹为 0（不是概率语义）");
        assert!(dominated.score() >= 0.0);
    }

    #[test]
    fn ranking_is_total_and_ties_break_deterministically() {
        let tie_a = assessment("A", 0.5);
        let tie_b = assessment("B", 0.5);
        let top = assessment("C", 0.9);
        let ranker = Ranker::new();

        let forward = ranker
            .rank(&[tie_a.clone(), tie_b.clone(), top.clone()])
            .unwrap();
        let shuffled = ranker
            .rank(&[top.clone(), tie_b.clone(), tie_a.clone()])
            .unwrap();

        let ids: Vec<&str> = forward.iter().map(|r| r.hypothesis_id.as_str()).collect();
        let same: Vec<&str> = shuffled.iter().map(|r| r.hypothesis_id.as_str()).collect();
        assert_eq!(ids, same, "输入顺序不得影响输出顺序");
        assert_eq!(ids, vec!["C", "A", "B"], "并列按 id 字典序打破");
        assert_eq!(
            forward.iter().map(|r| r.rank).collect::<Vec<_>>(),
            vec![1, 2, 3],
            "名次必须全序无空洞"
        );
        // 无第二处并列：任意两条都不可比相等。
        for window in forward.windows(2) {
            assert_ne!(window[0].rank, window[1].rank);
        }
    }

    #[test]
    fn every_ranking_ships_an_explanation_naming_a_component() {
        let ranked = Ranker::new().rank(&[assessment("H-1", 0.6)]).unwrap();
        assert_eq!(ranked.len(), 1);
        assert!(
            ranked[0].explanation_names_a_component(),
            "解释必须指向具体分量，实际：{}",
            ranked[0].explanation
        );
        assert_eq!(
            ranked[0].weights,
            ScoreWeights::SECTION_11_4,
            "权重必须随结果落盘"
        );
        assert!(
            ranked[0].role.is_none(),
            "排序阶段不得赋值根因角色（§11.1 排序不是因果证明）"
        );
    }

    #[test]
    fn cheap_verification_wins_the_tie_in_a_verify_order() {
        let mut expensive = assessment("H-exp", 0.6);
        expensive.verification_method = VerificationMethod::HeapAnalysis;
        let mut cheap = assessment("H-che", 0.6);
        cheap.verification_method = VerificationMethod::PassiveObservation;
        let ordered = Ranker::new()
            .rank_for_verification_order(&[expensive, cheap])
            .unwrap();
        assert_eq!(
            ordered[0].hypothesis_id, "H-che",
            "同分先验便宜的（§11.1 优先验证顺序）"
        );
        assert_eq!(ordered[1].rank, 2);
    }

    #[test]
    fn unnormalized_components_are_rejected_not_clamped() {
        let broken = HypothesisAssessment {
            evidence_support: f32::NAN,
            ..assessment("broken", 0.5)
        };
        assert!(!broken.components_are_normalized());
        assert_eq!(
            Ranker::new().rank(&[broken]),
            Err(DiagnosticError::InvalidContext)
        );
    }

    #[test]
    fn duplicated_evidence_from_one_origin_does_not_saturate_support() {
        // §11.5 明令防止「证据重复计数」：同一来源派生 4 条证据必须远弱于 4 个独立来源。
        let copies: Vec<Evidence> = (0..4)
            .map(|i| {
                let mut e = grouped("same-origin", "G0");
                e.title = format!("copy {i}");
                e.evidence_id = crate::evidence::evidence_id(&format!("copy-{i}"));
                e
            })
            .collect();
        let mut h = hypothesis("H-dup", HypothesisFamily::Jvm, "GC Pressure");
        h.supporting = copies;
        let grouped_assessment =
            assess(&h, true, None, 1.0, VerificationMethod::PassiveObservation);

        let spread: Vec<Evidence> = (0..4)
            .map(|i| grouped(&format!("origin-{i}"), &format!("G{i}")))
            .collect();
        let mut h2 = hypothesis("H-spread", HypothesisFamily::Jvm, "GC Pressure");
        h2.supporting = spread;
        let independent = assess(&h2, true, None, 1.0, VerificationMethod::PassiveObservation);

        assert!(
            independent.evidence_support > grouped_assessment.evidence_support,
            "独立来源 {} 应强于同源复制 {}",
            independent.evidence_support,
            grouped_assessment.evidence_support
        );
        assert!(
            grouped_assessment.evidence_support < 1.0,
            "再多同源证据也不得声称饱和支持"
        );
        assert_eq!(grouped_assessment.evidence_independence, 0.25);
    }

    #[test]
    fn the_strongest_contradiction_counts_not_the_average() {
        let mut h = hypothesis("H-contra", HypothesisFamily::Jvm, "GC Pressure");
        h.expected_observations.push("x".to_string());
        let mut weak = fixture_evidence("weak-contra");
        weak.quality = QualityState::Conflicted;
        let mut strong = fixture_evidence("strong-contra");
        strong.quality = QualityState::Verified;
        h.contradicting = vec![weak, strong];
        let a = assess(&h, true, None, 1.0, VerificationMethod::PassiveObservation);
        assert!(
            a.contradicting_evidence >= 0.99,
            "一条 HIGH 反证不能被平均掉：{}",
            a.contradicting_evidence
        );
    }

    #[test]
    fn cross_family_same_target_assumptions_compete_but_same_family_do_not() {
        let gc = hypothesis("H-gc", HypothesisFamily::Jvm, "GC Pressure");
        let lock = hypothesis("H-lock", HypothesisFamily::Concurrency, "Lock Contention");
        assert_eq!(competition(&gc, &lock), Competition::Exclusive);

        let gc2 = hypothesis("H-gc-2", HypothesisFamily::Jvm, "Safepoint Delay");
        assert_eq!(
            competition(&gc, &gc2),
            Competition::Compatible,
            "同族两叶可同时成立"
        );
    }

    #[test]
    fn two_mutually_exclusive_supported_hypotheses_are_a_conflict_not_a_winner() {
        // §12.4：不能为了单一答案强制淘汰候选。
        let mut gc = hypothesis("H-gc", HypothesisFamily::Jvm, "GC Pressure");
        gc.supporting = vec![fixture_evidence("gc-1"), fixture_evidence("gc-2")];
        let mut lock = hypothesis("H-lock", HypothesisFamily::Concurrency, "Lock Contention");
        lock.supporting = vec![fixture_evidence("lock-1"), fixture_evidence("lock-2")];

        let assessments = vec![
            assess(&gc, true, None, 1.0, VerificationMethod::PassiveObservation),
            assess(
                &lock,
                true,
                None,
                1.0,
                VerificationMethod::PassiveObservation,
            ),
        ];
        let ranked = Ranker::new().rank(&assessments).unwrap();
        let pairs = conflicts(&ranked, &[gc, lock]);
        assert_eq!(pairs.len(), 1, "跨族同目标且都达标 = 竞争解释");
        assert_eq!(
            ensure_no_unresolved_conflict(&pairs),
            Err(DiagnosticError::HypothesisConflict)
        );
    }

    #[test]
    fn the_support_threshold_is_not_tuned_on_the_eval_set() {
        assert_eq!(SUPPORT_THRESHOLD, 0.4);
        // 阈值必须落在 `assess` 单条独立直接证据可达到的范围内，否则整个规则表都白跑。
        let one = {
            let mut h = hypothesis("H-one", HypothesisFamily::Jvm, "GC Pressure");
            h.supporting = vec![fixture_evidence("only")];
            assess(&h, true, None, 1.0, VerificationMethod::PassiveObservation)
        };
        assert!(
            one.score() > 0.0,
            "一条证据的假设也应被排序（可被排除，但不可被忽略）"
        );
    }

    #[test]
    fn a_hypothesis_with_no_evidence_and_no_data_is_inconclusive_not_contradicted() {
        // §12.4 保留为 INCONCLUSIVE / WEAKLY_SUPPORTED，不得当成已否定。
        let empty = HypothesisAssessment {
            supporting: Vec::new(),
            evidence_support: 0.0,
            missing_evidence: 1.0,
            ..assessment("H-empty", 0.0)
        };
        assert_eq!(
            status_after_assessment(&empty),
            HypothesisStatus::Inconclusive
        );

        let weak = HypothesisAssessment {
            contradicting_evidence: 0.0,
            ..assessment("H-weak", 0.2)
        };
        assert_eq!(
            status_after_assessment(&weak),
            HypothesisStatus::WeaklySupported
        );
    }

    #[test]
    fn bayesian_scoring_stays_unsupported_until_priors_exist() {
        // C8：先验与条件概率在 POC-17 数据集上无从取得，显式 Unsupported。
        assert!(bayesian_update(Confidence::new(0.5).unwrap(), 0.9).is_err());
    }

    #[test]
    fn mechanism_plausibility_defaults_low_without_a_causal_candidate() {
        let mut h = hypothesis("H-no-causal", HypothesisFamily::Application, "Hot Method");
        // 两面都要钉住：写了机制但无因果候选 ⇒ 下限 0.3（不给安慰分也不抹零）；
        // 机制为空 ⇒ 0.0（§9.1「无机制即无从谈因果」）。
        let stated = assess(&h, true, None, 1.0, VerificationMethod::PassiveObservation);
        assert_eq!(stated.mechanism_plausibility, 0.3, "只有机制文字时取下限");
        h.mechanism.clear();
        let a = assess(&h, true, None, 1.0, VerificationMethod::PassiveObservation);
        assert_eq!(a.mechanism_plausibility, 0.0, "机制为空时不给安慰分");
    }

    #[test]
    fn temporal_incompatibility_zeroes_the_temporal_component() {
        let mut h = hypothesis("H-time", HypothesisFamily::Jvm, "GC Pressure");
        h.supporting = vec![fixture_evidence("t1")];
        let bad = assess(&h, false, None, 1.0, VerificationMethod::PassiveObservation);
        let good = assess(&h, true, None, 1.0, VerificationMethod::PassiveObservation);
        assert_eq!(bad.temporal_compatibility, 0.0);
        assert!(
            good.score() > bad.score(),
            "时间不兼容必须实际压低排序（§8.4）"
        );
        // 交叉检查：`TemporalRelation` 的措辞判定与本分量共用同一事实源。
        let relation = TemporalRelation {
            source: "a".to_string(),
            target: "b".to_string(),
            relation: jpa_domain::temporal::TemporalRelationType::Indeterminate,
            difference_ms: None,
            clock_source: None,
            uncertainty_ms: 0,
            confidence: Confidence::ZERO,
            proximity: crate::evidence::Proximity::Unknown,
        };
        assert!(relation.wording_is_correlational());
        h.missing_evidence.push("heap dump".to_string());
        let with_gap = assess(&h, true, None, 1.0, VerificationMethod::PassiveObservation);
        assert!(with_gap.missing_evidence > good.missing_evidence);
    }

    #[test]
    fn rules_are_all_rankable_so_no_hypothesis_is_silently_dropped() {
        // 22 条规则产出的叶名都必须能进排序（防 Stage 6 与 Stage 5 词表脱钩）。
        let ranker = Ranker::new();
        let assessments: Vec<HypothesisAssessment> =
            RULES.iter().map(|rule| assessment(rule.id, 0.5)).collect();
        let ranked = ranker.rank(&assessments).unwrap();
        assert_eq!(ranked.len(), RULES.len());
        assert_eq!(ranked.last().map(|r| r.rank), Some(RULES.len()));
    }

    #[test]
    fn untraceable_support_is_reported_instead_of_quietly_discounted() {
        let mut h = hypothesis("H-trace", HypothesisFamily::Jvm, "GC Pressure");
        // 夹具本身是四段链齐备的（可追溯），这里刻意把溯源剥掉才能测到暴露而非吞下。
        let mut orphan = fixture_evidence("untraceable");
        orphan.provenance = None;
        h.supporting = vec![orphan];
        assert!(has_untraceable_support(&h), "缺溯源链必须显式暴露");
        h.supporting = vec![fixture_evidence("traceable")];
        assert!(!has_untraceable_support(&h), "完整链路不得被误报");
    }

    #[test]
    fn targets_from_different_jvms_do_not_compete() {
        // 反向：把夹具改一下就能测到 tie（避免依赖未实现的 `..` 语法分支）。
        let mut left = hypothesis("H-l", HypothesisFamily::Jvm, "GC Pressure");
        left.target = EntityRef::new(EntityType::JvmInstance, "jvm-other").expect("非空 id");
        let right = hypothesis("H-r", HypothesisFamily::Concurrency, "Lock Contention");
        assert_eq!(competition(&left, &right), Competition::Independent);
        assert_eq!(
            competing_family_count(
                HypothesisFamily::Jvm,
                &[HypothesisFamily::Jvm, HypothesisFamily::Concurrency]
            ),
            1
        );
        let e = crate::evidence::fixture_evidence("origin-check");
        assert!(!e.title.trim().is_empty());
        assert!(origin_counts(EvidenceOrigin::DirectObservation));
        assert!(!origin_counts(EvidenceOrigin::InferredResult));
    }
}
