//! 根因结论与修复建议（JPA-04-012 §16 结论模型、§17 根因与建议分离、§18 Agent 协同）。
//!
//! ## 护栏 3 的落点：证据缺口是**构造期**上限，不是报告期的措辞
//!
//! [`ConclusionBuilder::build`] 在任何路径上都拿不到「绕过上限」的参数：上限由
//! [`ConclusionBuilder::ceiling`] 从三个来源取**最严**的一条算出 ——
//! [`jpa_domain::root_cause::ContextCompleteness::conclusion_cap`]（§4.6）、
//! [`crate::evidence::gap_blocks`]（§13）、[`ConfirmationGate`]（§16.5 七条）。
//! 用例 [`tests::an_evidence_gap_caps_the_conclusion`] 直接钉这条。
//!
//! ## §17.1：根因结论 ≠ 修复建议
//!
//! 两者是**不同对象**，本模块把它们分成 [`RootCauseConclusion`](jpa_domain::root_cause::RootCauseConclusion)
//! 与 [`Recommendation`]，且 [`Recommendation`] 必须携带 `related_conclusion` ——
//! 不存在「无结论的建议」，也不存在「建议里顺手写死的自动执行」。§17.5 的五类高风险动作
//! 全部落到 [`AuthorizationRequirement::External`]，配合 [`O5`](crate::verification) 的执行权
//! 缺失，构成「V1.0 不自动执行高风险修复」的类型表达。
//!
//! ## §18.3：Agent 不得升档
//!
//! [`apply_agent_annotation`] 是 Agent 侧唯一的写入口，它的返回类型里**没有**任何能改
//! `status` 的通道；升档必须走 [`ConclusionBuilder`] 并出示结构化证据。
//! 用例 [`tests::an_agent_cannot_upgrade_a_conclusion`]。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use jpa_domain::anomaly::CoverageRatio;
use jpa_domain::finding::{Evidence, InconclusiveReason};
use jpa_domain::relation::EntityRef;
use jpa_domain::root_cause::{
    ConclusionStatus, DiagnosticSession, HypothesisStatus, RootCauseConclusion,
    RootCauseHypothesis, ScopeSlot, ValidityScope,
};
use jpa_domain::temporal::ObservationWindow;
use jpa_kernel::{Confidence, QualityState, Timestamp};

use crate::context::DiagnosticContext;
use crate::error::{DiagnosticError, DiagnosticResult};
use crate::evidence::{gap_blocks, EvidenceOrigin, GapRecord};
use crate::ranking::{CauseRole, HypothesisAssessment, HypothesisRanking};
use crate::verification::VerificationResult;

/// §17.4 建议分级（四项，**逐字**）。同时被 [`crate::evidence::GapRecord::risk`] 复用，
/// 全仓只有这一处风险四级词表。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RecommendationRisk {
    /// INFORMATIONAL：仅告知，无需动作。
    Informational,
    /// LOW_RISK：可逆、只读或影响面受限。
    LowRisk,
    /// MODERATE_RISK：需变更但可回滚。
    ModerateRisk,
    /// HIGH_RISK：§17.5 五类动作，必须外部授权。
    HighRisk,
}

impl RecommendationRisk {
    /// §17.4 四项。
    pub const ALL: [RecommendationRisk; 4] = [
        RecommendationRisk::Informational,
        RecommendationRisk::LowRisk,
        RecommendationRisk::ModerateRisk,
        RecommendationRisk::HighRisk,
    ];

    /// 字面值。
    pub const fn label(self) -> &'static str {
        match self {
            RecommendationRisk::Informational => "INFORMATIONAL",
            RecommendationRisk::LowRisk => "LOW_RISK",
            RecommendationRisk::ModerateRisk => "MODERATE_RISK",
            RecommendationRisk::HighRisk => "HIGH_RISK",
        }
    }

    /// §17.5：V1.0 不自动执行的高风险档。
    pub const fn requires_external_authorization(self) -> bool {
        matches!(self, RecommendationRisk::HighRisk)
    }
}

/// §17.3 建议类型（九项，**逐字**）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RecommendationKind {
    /// Configuration Tuning。
    ConfigurationTuning,
    /// Code Optimization。
    CodeOptimization,
    /// Resource Scaling。
    ResourceScaling,
    /// Concurrency Adjustment。
    ConcurrencyAdjustment,
    /// Dependency Optimization。
    DependencyOptimization,
    /// GC Tuning。
    GcTuning,
    /// Memory Optimization。
    MemoryOptimization,
    /// Deployment Adjustment。
    DeploymentAdjustment,
    /// Monitoring Enhancement。
    MonitoringEnhancement,
}

impl RecommendationKind {
    /// §17.3 九项。
    pub const ALL: [RecommendationKind; 9] = [
        RecommendationKind::ConfigurationTuning,
        RecommendationKind::CodeOptimization,
        RecommendationKind::ResourceScaling,
        RecommendationKind::ConcurrencyAdjustment,
        RecommendationKind::DependencyOptimization,
        RecommendationKind::GcTuning,
        RecommendationKind::MemoryOptimization,
        RecommendationKind::DeploymentAdjustment,
        RecommendationKind::MonitoringEnhancement,
    ];

    /// 字面值。
    pub const fn label(self) -> &'static str {
        match self {
            RecommendationKind::ConfigurationTuning => "CONFIGURATION_TUNING",
            RecommendationKind::CodeOptimization => "CODE_OPTIMIZATION",
            RecommendationKind::ResourceScaling => "RESOURCE_SCALING",
            RecommendationKind::ConcurrencyAdjustment => "CONCURRENCY_ADJUSTMENT",
            RecommendationKind::DependencyOptimization => "DEPENDENCY_OPTIMIZATION",
            RecommendationKind::GcTuning => "GC_TUNING",
            RecommendationKind::MemoryOptimization => "MEMORY_OPTIMIZATION",
            RecommendationKind::DeploymentAdjustment => "DEPLOYMENT_ADJUSTMENT",
            RecommendationKind::MonitoringEnhancement => "MONITORING_ENHANCEMENT",
        }
    }

    /// §17.5 五类高风险动作 → 建议类型的映射（**逐字**对应规范的五个「涉及」项）。
    ///
    /// `MonitoringEnhancement` 与 `CodeOptimization` 不在其列：加指标不改运行时行为，
    /// 改代码由人工提交（引擎无从自动改）。
    pub const fn touches_the_v1_forbidden_five(self) -> bool {
        matches!(
            self,
            RecommendationKind::ConfigurationTuning // JVM 参数修改
                | RecommendationKind::DeploymentAdjustment // 进程重启 / 服务扩缩容
                | RecommendationKind::ResourceScaling // 资源配额调整
                | RecommendationKind::GcTuning // JVM 参数修改
                | RecommendationKind::ConcurrencyAdjustment // 常需业务代码修改
        )
    }
}

/// 授权要求（§17.2 第 10 项）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AuthorizationRequirement {
    /// 无需授权（只读或纯信息）。
    None,
    /// 需要操作员确认（低风险但会动配置）。
    OperatorConfirmation,
    /// 需要外部授权系统确认（§17.5 五类）。
    External,
}

impl AuthorizationRequirement {
    /// 三种要求。
    pub const ALL: [AuthorizationRequirement; 3] = [
        AuthorizationRequirement::None,
        AuthorizationRequirement::OperatorConfirmation,
        AuthorizationRequirement::External,
    ];

    /// 字面值。
    pub const fn label(self) -> &'static str {
        match self {
            AuthorizationRequirement::None => "NONE",
            AuthorizationRequirement::OperatorConfirmation => "OPERATOR_CONFIRMATION",
            AuthorizationRequirement::External => "EXTERNAL",
        }
    }
}

/// 修复建议（§17.2 十项，逐项）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Recommendation {
    /// 1/10 Recommendation ID。
    pub id: String,
    /// 2/10 Related Conclusion。
    pub related_conclusion: String,
    /// 3/10 Objective。
    pub objective: String,
    /// 4/10 Action。
    pub action: String,
    /// 5/10 Expected Impact。
    pub expected_impact: String,
    /// 6/10 Risk。
    pub risk: RecommendationRisk,
    /// 7/10 Preconditions。
    pub preconditions: Vec<String>,
    /// 8/10 Rollback Plan。
    pub rollback_plan: String,
    /// 9/10 Validation Method。
    pub validation_method: String,
    /// 10/10 Authorization Requirement。
    pub authorization: AuthorizationRequirement,
    /// 建议类型（§17.3，落库列 `recommendation.kind`）。
    pub kind: RecommendationKind,
}

impl Recommendation {
    /// §17.2 十项清单。
    pub const FIELD_NAMES: [&'static str; 10] = [
        "recommendation_id",
        "related_conclusion",
        "objective",
        "action",
        "expected_impact",
        "risk",
        "preconditions",
        "rollback_plan",
        "validation_method",
        "authorization_requirement",
    ];

    /// 构造期一致性：风险等级与授权要求必须匹配（§17.5 的硬映射）。
    ///
    /// 反向不成立：`MODERATE_RISK` 也要求 `External` 是允许的（保守无害），
    /// 但 `HIGH_RISK` 配 `None` 就是把 §17.5 作废。
    pub fn authorization_is_consistent(&self) -> bool {
        if self.risk.requires_external_authorization() {
            return self.authorization == AuthorizationRequirement::External;
        }
        self.authorization != AuthorizationRequirement::External
            || matches!(self.risk, RecommendationRisk::ModerateRisk)
    }

    /// 建议是否可执行而不越权（本 crate 一律给出 `false`：无执行权 **O5**）。
    pub fn may_be_auto_applied(&self) -> bool {
        false
    }

    /// 缺任一必填文本即不能进报告（§17.2 十项都要有值，回滚方案尤其不可省）。
    pub fn is_complete(&self) -> bool {
        !self.id.trim().is_empty()
            && !self.related_conclusion.trim().is_empty()
            && !self.objective.trim().is_empty()
            && !self.action.trim().is_empty()
            && !self.expected_impact.trim().is_empty()
            && !self.rollback_plan.trim().is_empty()
            && !self.validation_method.trim().is_empty()
            && !self.preconditions.is_empty()
    }
}

/// §16.5 的 CONFIRMED 七条门槛在引擎侧的判定结果。
///
/// domain 的 [`RootCauseConclusion::confirmation_blockers`] 只能判结构可定的四条；
/// 另外三条（时间关系兼容 / 目标身份一致 / 关键竞争假设已评估）需要跨模块信息，
/// 在这里补齐后**合并**，不另建一份标准清单。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfirmationGate {
    /// 第 3 条：时间关系兼容（§8.4 无 Indeterminate 阻碍）。
    pub temporal_is_compatible: bool,
    /// 第 4 条：目标身份一致（§4.4 证据目标 == 上下文目标）。
    pub target_identity_matches: bool,
    /// 第 5 条：关键竞争性假设已评估（§12 已跑完且无未解决冲突）。
    pub competitors_are_assessed: bool,
}

impl ConfirmationGate {
    /// 三条跨模块判据是否全过。
    pub const fn cross_module_criteria_hold(&self) -> bool {
        self.temporal_is_compatible && self.target_identity_matches && self.competitors_are_assessed
    }

    /// 未通过的跨模块条目名（进 `limitations`，让报告能说清「差在哪」）。
    pub fn unmet(&self) -> Vec<&'static str> {
        let mut unmet = Vec::new();
        if !self.temporal_is_compatible {
            unmet.push(RootCauseConclusion::CONFIRMATION_CRITERIA[2]);
        }
        if !self.target_identity_matches {
            unmet.push(RootCauseConclusion::CONFIRMATION_CRITERIA[3]);
        }
        if !self.competitors_are_assessed {
            unmet.push(RootCauseConclusion::CONFIRMATION_CRITERIA[4]);
        }
        unmet
    }
}

/// 结论上限的来源标记（进报告，说明「为什么只到这里」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CapReason {
    /// §13 证据缺口在场。
    EvidenceGap,
    /// §4.6 上下文不完整。
    ContextIncomplete,
    /// §16.5 七条未全过。
    ConfirmationCriteriaUnmet,
    /// §12 存在未解决的互斥假设。
    UnresolvedCompetition,
    /// **M2 §5.5**：症状由嗅探得出而非用户申报。
    SymptomInferred,
    /// 没有上限，可以到 CONFIRMED。
    None,
}

impl CapReason {
    /// 字面值。
    pub const fn label(self) -> &'static str {
        match self {
            CapReason::EvidenceGap => "EVIDENCE_GAP",
            CapReason::ContextIncomplete => "CONTEXT_INCOMPLETE",
            CapReason::ConfirmationCriteriaUnmet => "CONFIRMATION_CRITERIA_UNMET",
            CapReason::UnresolvedCompetition => "UNRESOLVED_COMPETITION",
            CapReason::SymptomInferred => "SYMPTOM_INFERRED",
            CapReason::None => "NONE",
        }
    }
}

/// 结论构造器（§22.2 `ConclusionEngine` 的实现体）。
#[derive(Debug, Clone)]
pub struct ConclusionBuilder {
    /// 会话。
    pub session: DiagnosticSession,
    /// 诊断上下文（上限来源之一）。
    pub context: DiagnosticContext,
    /// 排序结果。
    pub ranked: Vec<HypothesisRanking>,
    /// 评估集合。
    pub assessments: Vec<HypothesisAssessment>,
    /// 假设本体。
    pub hypotheses: Vec<RootCauseHypothesis>,
    /// 证据缺口。
    pub gaps: Vec<GapRecord>,
    /// 验证结果。
    pub results: Vec<VerificationResult>,
    /// 跨模块判据。
    pub gate: ConfirmationGate,
    /// **M2** 症状来源。`Sniffed`  ⇒ 上限压到 `POSSIBLE`（护栏不得绕过）。
    pub symptom_source: crate::symptom_sniffer::SymptomSource,
}

impl ConclusionBuilder {
    /// 组装一次结论判定。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        session: DiagnosticSession,
        context: DiagnosticContext,
        ranked: Vec<HypothesisRanking>,
        assessments: Vec<HypothesisAssessment>,
        hypotheses: Vec<RootCauseHypothesis>,
        gaps: Vec<GapRecord>,
        results: Vec<VerificationResult>,
        gate: ConfirmationGate,
        symptom_source: crate::symptom_sniffer::SymptomSource,
    ) -> Self {
        ConclusionBuilder {
            session,
            context,
            ranked,
            assessments,
            hypotheses,
            gaps,
            results,
            gate,
            symptom_source,
        }
    }

    /// 当前证据与上下文允许的**最高**结论态及其来源（逐源取最严）。
    ///
    /// 排序键用 [`ConclusionStatus`] 的 `Ord`（§16.4 强度表自上而下即序），
    /// 因此「取最严」= 取枚举值最大者。
    pub fn ceiling(&self) -> (ConclusionStatus, CapReason) {
        Self::ceiling_of(&self.caps())
    }

    /// 在已算好的来源清单上取最严（不重算 [`Self::caps`]）。
    fn ceiling_of(caps: &[(ConclusionStatus, CapReason)]) -> (ConclusionStatus, CapReason) {
        let mut cap = ConclusionStatus::Confirmed;
        let mut reason = CapReason::None;
        for (candidate, candidate_reason) in caps {
            if *candidate > cap {
                cap = *candidate;
                reason = *candidate_reason;
            }
        }
        (cap, reason)
    }

    /// 生效的降档来源清单（未排序、未取最严）。
    ///
    /// 单一出处：[`Self::ceiling`] 与 [`Self::cap_reasons`] 都从这里派生，否则
    /// 「哪些来源压了档」会有两份判定，加一条上限时极易只改一处。
    fn caps(&self) -> Vec<(ConclusionStatus, CapReason)> {
        let mut out = Vec::new();
        if gap_blocks(&self.gaps) {
            out.push((ConclusionStatus::Probable, CapReason::EvidenceGap));
        }
        if let Some(context_cap) = self.context.completeness().conclusion_cap() {
            out.push((context_cap, CapReason::ContextIncomplete));
        }
        if !self.gate.cross_module_criteria_hold() {
            out.push((
                ConclusionStatus::Possible,
                CapReason::ConfirmationCriteriaUnmet,
            ));
        }
        // §12 未解决的互斥假设：两侧都只能停在 INCONCLUSIVE（§16.4 表义）。
        let unresolved = crate::ranking::conflicts(&self.ranked, &self.hypotheses);
        if !unresolved.is_empty() {
            out.push((
                ConclusionStatus::Inconclusive,
                CapReason::UnresolvedCompetition,
            ));
        }
        // **M2 护栏**：猜出来的症状只能生成猜出来的假设链，它不能替证据说话。
        // 与 gate 的三条跨模块判据并列而不合并：那三条回答「证据够不够 CONFIRMED」，
        // 本条回答「入口的症状是不是申报的」——两件事合成一个布尔就再也说不清
        // 降档降在哪（§16.5 末句要求逐条可定位）。
        if self.symptom_source.caps_the_conclusion() {
            out.push((ConclusionStatus::Possible, CapReason::SymptomInferred));
        }
        out
    }

    /// 最严那一档上**同时生效**的全部来源（并列时逐个交出，不只报第一个）。
    ///
    /// [`Self::ceiling`] 只能回一个来源：`tighten` 用严格 `>` 取最严，两个来源压到
    /// 同一档时后者会被丢掉。这在审计上不是小事——「结论停在 POSSIBLE」有两种读法
    /// （证据只到这 / 症状是猜的），只报一个等于把另一条藏了。**M2** 要求嗅探的
    /// 压档在报告里可见，而闸门与嗅探常常恰好同档，所以降档说明用本函数。
    pub fn cap_reasons(&self) -> (ConclusionStatus, Vec<CapReason>) {
        Self::binding_of(&self.caps())
    }

    /// 在已算好的来源清单上取「最严档 + 同档并列来源」。
    ///
    /// `caps()` 里有 §12 的全对枚举（O(n²)），`build` 既要最严档又要并列来源，
    /// 因此只算一次清单、两处共用；各自重新调 `ceiling()` / `cap_reasons()` 会让
    /// 全对枚举在一次 `build` 里跑三遍（`bench_engine` 的 `conclude_with` 放大倍率
    /// 因此从 ×14 涨到 ×22）。
    fn binding_of(caps: &[(ConclusionStatus, CapReason)]) -> (ConclusionStatus, Vec<CapReason>) {
        let (cap, _) = Self::ceiling_of(caps);
        let reasons = caps
            .iter()
            // 等于 `Confirmed` 的候选不算降档：它没把任何东西压下来，
            // 报出来会把「无上限」读成「有一个不生效的上限」。
            .filter(|(candidate, _)| *candidate > ConclusionStatus::Confirmed)
            .filter(|(candidate, _)| *candidate == cap)
            .map(|(_, reason)| *reason)
            .collect();
        (cap, reasons)
    }

    /// 支持 `STRONGLY_SUPPORTED` 所需的最少高质量直接证据条数（§16.4「多项」的下界）。
    pub const MIN_HIGH_QUALITY_DIRECT: usize = 2;

    /// 按 §16.4 表格逐档判定（先取自然档，再被 [`Self::ceiling`] 压制）。
    pub fn natural_status(&self, hypothesis: &RootCauseHypothesis) -> ConclusionStatus {
        let high_quality_direct = hypothesis
            .supporting
            .iter()
            .filter(|e| e.quality == QualityState::Observed || e.quality == QualityState::Verified)
            .filter(|e| !e.title.trim().is_empty())
            .count();
        let has_verification = self
            .results
            .iter()
            .any(|r| r.status.yields_evidence() && r.hypothesis_id == hypothesis.id);

        if hypothesis.status == HypothesisStatus::Verified
            && has_verification
            && high_quality_direct > 0
        {
            // 还要七条全过才敢 CONFIRMED，这一步交给 build() 的 ceiling。
            return ConclusionStatus::Confirmed;
        }
        if high_quality_direct >= Self::MIN_HIGH_QUALITY_DIRECT {
            return ConclusionStatus::StronglySupported;
        }
        if !hypothesis.supporting.is_empty() && hypothesis.contradicting.is_empty() {
            return ConclusionStatus::Probable;
        }
        if !hypothesis.mechanism.trim().is_empty() {
            return ConclusionStatus::Possible;
        }
        ConclusionStatus::Undetermined
    }

    /// `ranked` 的 `hypothesis_id -> score` 索引，**首见优先**（与原先
    /// `self.ranked.iter().find()` 的取值完全一致，重复 id 属夹具异常）。
    ///
    /// 为什么要建表而不是每次比较里线性 `find`：原先 [`Self::build`] 与
    /// [`Self::contributing_factors`] 各有一处 `max_by`，其比较器每次做两次
    /// O(m) 查找 ⇒ 结论侧对假设数是 O(n·m)。`bench_engine.rs` 的
    /// `conclude_with` 线性度断言（规模 ×10 → 耗时 ≤ ×18）钉住这一点，
    /// 退回去会直接判红（画像文档 §4 记录了首轮量到的 20.4×）。
    /// 用 `BTreeMap` 而不是 `HashMap`：本 crate 的可重放性不依赖哈希种子，
    /// 只做点查不迭代，树形与哈希的成本差在此不显。
    fn score_index(&self) -> BTreeMap<&str, f32> {
        let mut index: BTreeMap<&str, f32> = BTreeMap::new();
        for ranking in &self.ranked {
            index
                .entry(ranking.hypothesis_id.as_str())
                .or_insert(ranking.score);
        }
        index
    }

    /// `assessments` 的 `hypothesis_id -> score()` 索引，同样首见优先。
    fn assessment_index(&self) -> BTreeMap<&str, f32> {
        let mut index: BTreeMap<&str, f32> = BTreeMap::new();
        for assessment in &self.assessments {
            index
                .entry(assessment.hypothesis_id.as_str())
                .or_insert(assessment.score());
        }
        index
    }

    /// 在世假设里取排序最高的一条；并列按 id 兜底（`max_by` 取最后一个最大值，
    /// 与 [`Self::build`] 原先写在闭包里的比较器同序）。
    ///
    /// [`Self::build`] 与 [`Self::contributing_factors`] 原先各抄了一份比较器——两份
    /// 并列规则必然漂移（改一处忘另一处会让榜首与贡献因素自相矛盾），故合并为此
    /// 唯一出处（入口文档 **D-256** 的「不建第二套事实」同口径）。
    fn top_alive(&self) -> Option<&RootCauseHypothesis> {
        let index = self.score_index();
        self.hypotheses
            .iter()
            .filter(|hypothesis| hypothesis.status.is_alive())
            .max_by(|left, right| {
                let (ls, rs) = (
                    index.get(left.id.as_str()).copied(),
                    index.get(right.id.as_str()).copied(),
                );
                ls.partial_cmp(&rs)
                    .unwrap_or(core::cmp::Ordering::Equal)
                    .then_with(|| left.id.cmp(&right.id))
            })
    }

    /// 产出结论。
    ///
    /// 三条不可绕过的规则：
    /// 1. 没有任何在世假设 ⇒ `UNDETERMINED`（§16.4 末行），而不是报错；
    /// 2. `CONFIRMED` 必须 [`ConfirmationGate`] 三判据全过 **且** domain 侧四判据全过，
    ///    否则降档并在 `limitations` 写明缺哪条（§16.5 末句）；
    /// 3. 结果态永不超过 [`Self::ceiling`]。
    pub fn build(&self, concluded_at: Timestamp) -> DiagnosticResult<RootCauseConclusion> {
        let top = self.top_alive();

        let natural = top
            .map(|h| self.natural_status(h))
            .unwrap_or(ConclusionStatus::Undetermined);
        let caps = self.caps();
        let (cap, _) = Self::ceiling_of(&caps);
        let mut status = natural.max(cap);
        if top.is_none() {
            status = ConclusionStatus::Undetermined;
        }

        let mut limitations = Vec::new();
        for gap in &self.gaps {
            limitations.push(format!("缺口 {}: {}", gap.id, gap.impact));
        }
        for unmet in self.gate.unmet() {
            limitations.push(format!("CONFIRMED 未达条目：{unmet}"));
        }
        // 同档并列的来源逐个列：只报第一个会把「嗅探也压了档」藏起来。
        let (_, binding) = Self::binding_of(&caps);
        if !binding.is_empty() {
            let listed = binding
                .iter()
                .map(|reason| reason.label())
                .collect::<Vec<_>>()
                .join(" / ");
            limitations.push(format!("上限来源：{listed}"));
        }

        // §16.5 全七条逐条复核（domain 四条 + gate 三条）。
        if status == ConclusionStatus::Confirmed {
            let mut blockers: Vec<&'static str> = Vec::new();
            if let Some(head) = top {
                if head.mechanism.trim().is_empty() {
                    blockers.push(RootCauseConclusion::CONFIRMATION_CRITERIA[0]);
                }
                let has_direct = head
                    .supporting
                    .iter()
                    .any(|e| e.quality.is_direct_evidence() && !e.title.trim().is_empty());
                if !has_direct {
                    blockers.push(RootCauseConclusion::CONFIRMATION_CRITERIA[1]);
                }
                if !head.contradicting.is_empty() && limitations.is_empty() {
                    blockers.push(RootCauseConclusion::CONFIRMATION_CRITERIA[6]);
                }
            }
            let has_verification = self
                .results
                .iter()
                .any(|r| top.is_some_and(|h| r.hypothesis_id == h.id));
            if !has_verification {
                blockers.push(RootCauseConclusion::CONFIRMATION_CRITERIA[5]);
            }
            blockers.extend(self.gate.unmet());
            if !blockers.is_empty() {
                // §16.5 末句：「如果无法达到确认标准，不得使用 CONFIRMED」。
                status = ConclusionStatus::StronglySupported;
                for blocker in blockers {
                    limitations.push(format!("降档原因：{blocker}"));
                }
            }
        }

        let supporting: Vec<Evidence> = top.map(|h| h.supporting.clone()).unwrap_or_default();
        let contradicting: Vec<Evidence> = top.map(|h| h.contradicting.clone()).unwrap_or_default();
        let weakest = supporting
            .iter()
            .map(|e| e.quality)
            .max_by(|left, right| rank_quality(*right).cmp(&rank_quality(*left)))
            .unwrap_or(QualityState::Unknown);
        let confidence = top
            .and_then(|h| {
                self.assessments
                    .iter()
                    .find(|a| a.hypothesis_id == h.id)
                    .map(|a| a.confidence)
            })
            .unwrap_or(Confidence::ZERO);

        let validity = self.validity_scope(top);
        Ok(RootCauseConclusion {
            id: format!("conclusion:{}", self.session.id),
            session_id: self.session.id.clone(),
            problem_statement: self.context.problem_statement.clone(),
            primary_cause: top.cloned(),
            contributing: self.contributing_factors(),
            affected_scope: vec![self.context.target.clone()],
            causal_mechanism: top.map(|h| h.mechanism.clone()).unwrap_or_default(),
            supporting,
            contradicting,
            verification_result_ids: self
                .results
                .iter()
                .filter(|r| top.is_some_and(|h| r.hypothesis_id == h.id))
                .map(|r| r.id.clone())
                .collect(),
            confidence,
            status,
            limitations,
            validity,
            concluded_at,
            inconclusive_reason: match status {
                ConclusionStatus::Inconclusive => Some(InconclusiveReason::Inconclusive),
                ConclusionStatus::Undetermined => Some(InconclusiveReason::UnknownState),
                _ => None,
            },
            coverage: CoverageRatio {
                got: self.context.stated_field_count(),
                want: crate::api::REPORT_SECTIONS.len(),
            },
            weakest_evidence_quality: weakest,
        })
    }

    /// §16.6 六维范围：从上下文里能取到几维填几维，取不到的**必须**留 `Unstated`。
    fn validity_scope(&self, top: Option<&RootCauseHypothesis>) -> ValidityScope {
        let stated = |value: Option<String>| match value {
            Some(text) if !text.trim().is_empty() => ScopeSlot::Stated(text),
            _ => ScopeSlot::Unstated,
        };
        ValidityScope {
            jvm_instance: stated(top.map(|h| h.target.entity_id.clone())),
            application_version: stated(self.context.application_version.clone()),
            jdk_version: stated(self.context.environment.as_ref().and_then(|fingerprint| {
                fingerprint
                    .slots
                    .get("jdk_feature")
                    .filter(|slot| !slot.is_unknown())
                    .map(jpa_domain::fingerprint::FingerprintSlot::canonical)
            })),
            environment: stated(
                self.context
                    .environment
                    .as_ref()
                    .map(|fingerprint| fingerprint.canonical_hash.clone()),
            ),
            workload: stated(
                self.context
                    .workload
                    .as_ref()
                    .map(|fingerprint| fingerprint.canonical_hash.clone()),
            ),
            time_range: Some(self.context.time.window()),
        }
    }

    /// §11.7 多根因：除主因外，所有仍达标且与主因不互斥的假设都进 contributing。
    fn contributing_factors(&self) -> Vec<RootCauseHypothesis> {
        let top_id = self.top_alive().map(|hypothesis| hypothesis.id.clone());
        let index = self.assessment_index();
        self.hypotheses
            .iter()
            .filter(|hypothesis| hypothesis.status.is_alive())
            .filter(|hypothesis| Some(hypothesis.id.as_str()) != top_id.as_deref())
            .filter(|hypothesis| {
                index
                    .get(hypothesis.id.as_str())
                    .is_some_and(|score| *score >= crate::ranking::SUPPORT_THRESHOLD)
            })
            .cloned()
            .collect()
    }
}

/// §16.4 强度表的可读复述（报告里必须同时给出含义，不只给状态码）。
pub fn status_meaning(status: ConclusionStatus) -> &'static str {
    match status {
        ConclusionStatus::Confirmed => "已有充分验证证据",
        ConclusionStatus::StronglySupported => "多项高质量证据支持",
        ConclusionStatus::Probable => "主要证据支持，仍存在一定不确定性",
        ConclusionStatus::Possible => "具有合理机制，但证据有限",
        ConclusionStatus::Inconclusive => "证据相互冲突或不足",
        ConclusionStatus::Undetermined => "无法识别根因",
        ConclusionStatus::Unknown => "未记录的结论状态",
    }
}

/// 质量档位在「取最差」运算里的序（kernel [`QualityState`] 本身无 `Ord` 语义序）。
fn rank_quality(quality: QualityState) -> u8 {
    match quality {
        QualityState::Verified => 6,
        QualityState::Observed => 5,
        QualityState::UserProvided => 4,
        QualityState::Inferred => 3,
        QualityState::Unknown => 2,
        QualityState::Conflicted => 1,
        QualityState::Unavailable => 0,
    }
}

/// Agent 注解（§18.2 八项能力里「证据解释 / 假设补充 / 报告生成」的落点）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentAnnotation {
    /// 关联结论。
    pub conclusion_id: String,
    /// 解释文字（必须是**解释**，不能是新的观测断言）。
    pub narrative: String,
    /// 引用的证据标识（Agent 不得凭空造，见 [`agent_must_cite_existing_evidence`]）。
    pub cited_evidence: Vec<String>,
    /// 标注来源（§18.5 末句：外部数据一律视为不可信输入）。
    pub trusted: bool,
}

/// 把 Agent 注解合并进结论。
///
/// **只能改 `limitations` 与 `causal_mechanism` 的措辞**，不能改 `status` /
/// `confidence` / `supporting` / `contradicting`（§18.3 六条禁令的机械化）。
pub fn apply_agent_annotation(
    conclusion: &mut RootCauseConclusion,
    annotation: &AgentAnnotation,
) -> DiagnosticResult<()> {
    if annotation.conclusion_id != conclusion.id {
        return Err(DiagnosticError::InvalidContext);
    }
    if annotation.narrative.trim().is_empty() {
        return Err(DiagnosticError::InsufficientEvidence);
    }
    // 「将推测表述为观测事实」的判据：Agent 声称引用了并不存在的证据。
    let known: Vec<String> = conclusion
        .supporting
        .iter()
        .chain(conclusion.contradicting.iter())
        .map(|e| e.evidence_id.to_string())
        .collect();
    let fabricated = annotation
        .cited_evidence
        .iter()
        .any(|cite| !known.iter().any(|have| have == cite));
    if fabricated {
        return Err(DiagnosticError::EvidenceUnavailable);
    }
    conclusion.limitations.push(format!(
        "AGENT 注解（不可信输入，未经证实）：{}",
        annotation.narrative
    ));
    Ok(())
}

/// 注解引用的证据必须都在结论的证据集合里（供用例直接调用，语义同上）。
pub fn agent_must_cite_existing_evidence(
    conclusion: &RootCauseConclusion,
    annotation: &AgentAnnotation,
) -> bool {
    let known: Vec<String> = conclusion
        .supporting
        .iter()
        .chain(conclusion.contradicting.iter())
        .map(|e| e.evidence_id.to_string())
        .collect();
    annotation
        .cited_evidence
        .iter()
        .all(|cite| known.iter().any(|have| have == cite))
}

/// 从假设族推导建议类型（唯一映射出处，避免各处各写一套 match）。
///
/// 只做 §17.3 九类里的**保守映射**：拿不到确定族时给 `MonitoringEnhancement`
/// （加观测永远安全），而不是猜一个要改生产参数的类型。
pub fn recommendation_for(hypothesis: &RootCauseHypothesis) -> RecommendationKind {
    use jpa_domain::root_cause::HypothesisFamily as F;
    match hypothesis.family {
        // §17.3 九类建议 ↔ kernel 六族不是一一对应：GC / 内存都落在 `Jvm` / `Resource`
        // 族上，只能靠假设名区分（入口文档 **C1**：词表只有一处出处，映射是投影）。
        // 未被本函数产出的《MonitoringEnhancement》由缺口侧直接给出（见
        // `recommend`），它是「什么都不改」的安全兑底，不参与族映射。
        F::Jvm => match hypothesis.leaf.as_str() {
            "GC Pressure" | "Safepoint Delay" | "JIT Behavior" => RecommendationKind::GcTuning,
            _ => RecommendationKind::ConfigurationTuning,
        },
        F::Resource => match hypothesis.leaf.as_str() {
            "Memory Pressure" => RecommendationKind::MemoryOptimization,
            _ => RecommendationKind::ResourceScaling,
        },
        F::Concurrency => RecommendationKind::ConcurrencyAdjustment,
        F::Application => match hypothesis.leaf.as_str() {
            "Excessive Allocation" => RecommendationKind::MemoryOptimization,
            _ => RecommendationKind::CodeOptimization,
        },
        F::Environment => RecommendationKind::ConfigurationTuning,
        F::Dependency => RecommendationKind::DependencyOptimization,
    }
}

/// 组装一条建议（§17.1：与结论分离，且必须回填结论标识）。
pub fn recommend(
    conclusion: &RootCauseConclusion,
    hypothesis: &RootCauseHypothesis,
    action: impl Into<String>,
    expected_impact: impl Into<String>,
) -> Recommendation {
    let kind = recommendation_for(hypothesis);
    let risk = if kind.touches_the_v1_forbidden_five() {
        RecommendationRisk::HighRisk
    } else {
        RecommendationRisk::ModerateRisk
    };
    Recommendation {
        id: format!("rec:{}", hypothesis.id),
        related_conclusion: conclusion.id.clone(),
        objective: hypothesis.statement.clone(),
        action: action.into(),
        expected_impact: expected_impact.into(),
        risk,
        preconditions: hypothesis.preconditions.clone(),
        rollback_plan: "按变更前配置快照回滚（引擎不代为执行）".to_string(),
        validation_method: hypothesis.validation_method.clone(),
        authorization: if risk.requires_external_authorization() {
            AuthorizationRequirement::External
        } else {
            AuthorizationRequirement::OperatorConfirmation
        },
        kind,
    }
}

/// 建议排序：低风险优先、同级按类型字典序（确定序，供报告稳定呈现）。
pub fn order_recommendations(items: &mut [Recommendation]) {
    items.sort_by(|left, right| {
        left.risk
            .cmp(&right.risk)
            .then_with(|| left.kind.label().cmp(right.kind.label()))
            .then_with(|| left.id.cmp(&right.id))
    });
}

/// §16.6 范围外推守卫：结论适用范围有任一维 `Unstated` 时不得对外呈现为普适判断。
pub fn may_be_generalized(conclusion: &RootCauseConclusion) -> bool {
    conclusion.scope_is_fully_stated() && !conclusion.validity.universal_claim_is_present()
}

/// 支持 `CONFIRMED` 的证据来源集合是否全部落在 §7.4 的「直接/推导」两项。
pub fn all_support_is_confirmable(conclusion: &RootCauseConclusion) -> bool {
    !conclusion.supporting.is_empty()
        && conclusion.supporting.iter().all(|e| {
            e.quality.is_direct_evidence() || e.source_kind != jpa_kernel::SourceKind::Unknown
        })
}

/// 用于断言「本模块不新建第二套来源词表」：转发的就是 [`EvidenceOrigin::may_support_confirmation`]。
pub fn origin_may_support_confirmation(origin: EvidenceOrigin) -> bool {
    origin.may_support_confirmation()
}

/// 时间范围便捷读取（报告 §19.1 第 4 节 Diagnostic Scope 用）。
pub fn scope_window(conclusion: &RootCauseConclusion) -> Option<&ObservationWindow> {
    conclusion.validity.time_range.as_ref()
}

/// 受影响范围（§19.1 第 4 节）。
pub fn affected(conclusion: &RootCauseConclusion) -> &[EntityRef] {
    &conclusion.affected_scope
}

/// 主因角色标注（§11.7 的四个角色在此赋值，排序阶段一律为空）。
pub fn assign_roles(conclusion: &RootCauseConclusion) -> Vec<(&str, CauseRole)> {
    let mut out = Vec::new();
    if let Some(primary) = conclusion.primary_cause.as_ref() {
        out.push((primary.id.as_str(), CauseRole::PrimaryCause));
    }
    for factor in &conclusion.contributing {
        out.push((factor.id.as_str(), CauseRole::ContributingFactor));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::{context_fixture, context_fixture_for};
    use crate::evidence::{fixture_evidence, GapType};
    use crate::ranking::{assessment_fixture, rank_one, session_fixture};
    use jpa_domain::root_cause::{HypothesisFamily, HypothesisOrigin};

    fn hypothesis(id: &str, family: HypothesisFamily, leaf: &str) -> RootCauseHypothesis {
        let context = context_fixture();
        RootCauseHypothesis::new(
            id,
            family,
            leaf,
            format!("{id} 陈述"),
            context.target.clone(),
            "锁竞争导致请求排队".to_string(),
            vec!["预期观测".to_string()],
            vec!["反驳条件".to_string()],
            "PASSIVE_OBSERVATION",
            HypothesisOrigin::Rule,
        )
        .expect("五条件齐备")
    }

    /// 一个「除指定项外全部满足」的构造器，便于逐项测上限。
    fn builder_with(
        hypotheses: Vec<RootCauseHypothesis>,
        gaps: Vec<GapRecord>,
        gate: ConfirmationGate,
    ) -> ConclusionBuilder {
        // 会话与上下文成对构造：目标身份/窗口不一致会让 `ensure_same_target`
        // 一类的校验在夹具里空转。
        let session = session_fixture();
        let context = context_fixture_for(&session);
        let assessments: Vec<HypothesisAssessment> =
            hypotheses.iter().map(assessment_fixture).collect();
        let ranked = rank_one(&assessments);
        ConclusionBuilder::new(
            session,
            context,
            ranked,
            assessments,
            hypotheses,
            gaps,
            Vec::new(),
            gate,
            crate::symptom_sniffer::SymptomSource::Declared,
        )
    }

    fn blocking_gap() -> GapRecord {
        GapRecord {
            id: "gap-1".into(),
            hypothesis_id: "H-1".into(),
            kind: GapType::MissingHeapEvidence,
            reason: "无 HPROF".into(),
            impact: "无法区分分配与保留".into(),
            required_collector: Some("heap-dump".into()),
            required_window: None,
            estimated_cost: None,
            risk: RecommendationRisk::HighRisk,
        }
    }

    fn full_gate() -> ConfirmationGate {
        ConfirmationGate {
            temporal_is_compatible: true,
            target_identity_matches: true,
            competitors_are_assessed: true,
        }
    }

    #[test]
    fn the_conclusion_lexicon_has_exactly_one_source() {
        // 护栏 1（C1/D-256）：六态唯一出处是 §16.2，本 crate 不得再建第二套。
        assert_eq!(ConclusionStatus::ALL.len(), 6);
        let labels: Vec<&str> = ConclusionStatus::ALL.iter().map(|s| s.label()).collect();
        assert_eq!(
            labels,
            vec![
                "CONFIRMED",
                "STRONGLY_SUPPORTED",
                "PROBABLE",
                "POSSIBLE",
                "INCONCLUSIVE",
                "UNDETERMINED"
            ]
        );
        // `REJECTED` 只存在于假设态，不在结论态里复制一份。
        assert!(!labels.contains(&"REJECTED"));
        assert!(ConclusionStatus::ALL
            .iter()
            .all(|s| !status_meaning(*s).trim().is_empty()));
        // 强度表本身就是 `Ord`，ceiling 的「取最严」依赖它。
        assert!(ConclusionStatus::Confirmed < ConclusionStatus::Undetermined);
        assert!(ConclusionStatus::Probable < ConclusionStatus::Inconclusive);
    }

    #[test]
    fn an_evidence_gap_caps_the_conclusion() {
        // 护栏 3：缺口在场时无论分数多高都到不了 CONFIRMED。
        let mut strong = hypothesis("H-1", HypothesisFamily::Concurrency, "Lock Contention");
        strong.supporting = vec![fixture_evidence("e1"), fixture_evidence("e2")];
        strong.status = HypothesisStatus::Verified;
        let clean = builder_with(vec![strong.clone()], Vec::new(), full_gate());
        let capped = builder_with(vec![strong], vec![blocking_gap()], full_gate());

        let (clean_cap, clean_reason) = clean.ceiling();
        assert_eq!(clean_reason, CapReason::None);
        assert_eq!(clean_cap, ConclusionStatus::Confirmed);

        let (gap_cap, gap_reason) = capped.ceiling();
        assert_eq!(gap_reason, CapReason::EvidenceGap);
        assert!(
            gap_cap > ConclusionStatus::Confirmed,
            "缺口必须实际压低上限（「上限序」越大越弱），得到 {gap_cap:?}"
        );
        assert!(clean_cap < gap_cap, "上限序必须是「越大越弱」");

        let built = capped.build(Timestamp::from_unix_millis(9_000)).unwrap();
        assert_ne!(built.status, ConclusionStatus::Confirmed);
        assert!(built
            .limitations
            .iter()
            .any(|l| l.contains("EVIDENCE_GAP") || l.contains("缺口")));
    }

    #[test]
    fn an_inferred_symptom_caps_the_conclusion_at_possible() {
        // **M2 护栏 2**（§5.5）：嗅探命中的症状不得把结论态升到 SUPPORTED 以上。
        // 输入与 `an_evidence_gap_caps_the_conclusion` 同形——gate 全过、两条高质量
        // 直接证据——那里能上 `STRONGLY_SUPPORTED`；本例只改症状来源，一档都不能多。
        let mut strong = hypothesis("H-1", HypothesisFamily::Concurrency, "Lock Contention");
        strong.supporting = vec![fixture_evidence("e1"), fixture_evidence("e2")];
        strong.status = HypothesisStatus::Verified;

        let declared = builder_with(vec![strong.clone()], Vec::new(), full_gate());
        let mut sniffed = builder_with(vec![strong], Vec::new(), full_gate());
        sniffed.symptom_source = crate::symptom_sniffer::SymptomSource::Sniffed;

        let (declared_cap, declared_reason) = declared.ceiling();
        assert_eq!(declared_reason, CapReason::None);
        assert_eq!(declared_cap, ConclusionStatus::Confirmed);

        let (sniffed_cap, sniffed_reason) = sniffed.ceiling();
        assert_eq!(sniffed_reason, CapReason::SymptomInferred);
        assert_eq!(sniffed_cap, ConclusionStatus::Possible);

        let built = sniffed.build(Timestamp::from_unix_millis(9_000)).unwrap();
        assert_eq!(
            built.status,
            ConclusionStatus::Possible,
            "同一份证据只换症状来源就必须压到 POSSIBLE，否则护栏只是一句措辞"
        );
        assert!(built
            .limitations
            .iter()
            .any(|line| line.contains("SYMPTOM_INFERRED")));
        assert!(built
            .limitations
            .iter()
            .all(|line| !line.contains("CONFIRMED 未达条目")));
    }

    #[test]
    fn two_caps_binding_at_the_same_level_are_both_named() {
        // **M2 护栏的披露面**：闸门与嗅探常常恰好都压到 POSSIBLE。`ceiling()` 取最严
        // 时只会留下先声明的一个，若降档说明用它写，用户读到「上限来源：
        // CONFIRMATION_CRITERIA_UNMET」就会断定嗅探没起作用——那等于把护栏藏了。
        let mut strong = hypothesis("H-1", HypothesisFamily::Concurrency, "Lock Contention");
        strong.supporting = vec![fixture_evidence("e1"), fixture_evidence("e2")];
        strong.status = HypothesisStatus::Verified;
        let unmet_gate = || ConfirmationGate {
            temporal_is_compatible: false,
            target_identity_matches: true,
            competitors_are_assessed: true,
        };

        let declared = builder_with(vec![strong.clone()], Vec::new(), unmet_gate());
        let mut sniffed = builder_with(vec![strong], Vec::new(), unmet_gate());
        sniffed.symptom_source = crate::symptom_sniffer::SymptomSource::Sniffed;

        // 单源版仍只回一个：本用例钉的是「旧 API 没被改动」。
        let (cap, single) = sniffed.ceiling();
        assert_eq!(cap, ConclusionStatus::Possible);
        assert_eq!(single, CapReason::ConfirmationCriteriaUnmet);

        let (_, binding) = sniffed.cap_reasons();
        assert_eq!(
            binding,
            vec![
                CapReason::ConfirmationCriteriaUnmet,
                CapReason::SymptomInferred
            ],
            "同档并列的两个来源必须全部交出"
        );

        let built = sniffed.build(Timestamp::from_unix_millis(9_000)).unwrap();
        let line = built
            .limitations
            .iter()
            .find(|l| l.contains("上限来源"))
            .cloned()
            .unwrap_or_default();
        assert!(
            line.contains("SYMPTOM_INFERRED") && line.contains("CONFIRMATION_CRITERIA_UNMET"),
            "降档行要同时点名，实得：{line}"
        );

        // 只因闸门降档时不得把 SYMPTOM_INFERRED 捎上：申报路径本来就没压档。
        let declared_built = declared.build(Timestamp::from_unix_millis(9_000)).unwrap();
        let declared_line = declared_built
            .limitations
            .iter()
            .find(|l| l.contains("上限来源"))
            .cloned()
            .unwrap_or_default();
        assert!(
            !declared_line.contains("SYMPTOM_INFERRED"),
            "DECLARED 路径不得被记为嗅探降档：{declared_line}"
        );
    }

    #[test]
    fn missing_confirmation_criteria_force_a_downgrade_with_a_named_reason() {
        // §16.5 末句「如果无法达到确认标准，不得使用 CONFIRMED」。
        let mut h = hypothesis("H-1", HypothesisFamily::Concurrency, "Lock Contention");
        h.supporting = vec![fixture_evidence("e1"), fixture_evidence("e2")];
        h.status = HypothesisStatus::Verified;
        let weak_gate = ConfirmationGate {
            temporal_is_compatible: false,
            target_identity_matches: true,
            competitors_are_assessed: true,
        };
        assert_eq!(
            weak_gate.unmet(),
            vec![RootCauseConclusion::CONFIRMATION_CRITERIA[2]]
        );
        let built = builder_with(vec![h], Vec::new(), weak_gate)
            .build(Timestamp::from_unix_millis(9_000))
            .unwrap();
        assert_ne!(
            built.status,
            ConclusionStatus::Confirmed,
            "跨模块判据未过就不能 CONFIRMED，得到 {:?}",
            built.status
        );
        assert!(built
            .limitations
            .iter()
            .any(|l| l.contains(RootCauseConclusion::CONFIRMATION_CRITERIA[2])));
    }

    #[test]
    fn no_alive_hypothesis_yields_undetermined_rather_than_an_error() {
        // §16.4 末行 + §19.6「无法定论是一类合法输出」。
        let mut dead = hypothesis("H-dead", HypothesisFamily::Jvm, "GC Pressure");
        dead.status = HypothesisStatus::Rejected;
        let built = builder_with(vec![dead], Vec::new(), full_gate())
            .build(Timestamp::from_unix_millis(9_000))
            .unwrap();
        assert_eq!(built.status, ConclusionStatus::Undetermined);
        assert_eq!(
            built.inconclusive_reason,
            Some(InconclusiveReason::UnknownState),
            "JPA-09-005 的 UNKNOWN 由 UNDETERMINED + 既有原因枚举承载（D-256）"
        );
        assert!(built.primary_cause.is_none());
    }

    #[test]
    fn an_agent_cannot_upgrade_a_conclusion() {
        // §18.3 第 5 条「不得擅自提升结论状态」。
        let mut h = hypothesis("H-1", HypothesisFamily::Concurrency, "Lock Contention");
        h.supporting = vec![fixture_evidence("e1")];
        let built = builder_with(vec![h], Vec::new(), full_gate())
            .build(Timestamp::from_unix_millis(9_000))
            .unwrap();
        let before = built.status;
        let cited = built
            .supporting
            .first()
            .map(|e| e.evidence_id.to_string())
            .expect("夹具含一条证据");

        let mut conclusion = built;
        let annotation = AgentAnnotation {
            conclusion_id: conclusion.id.clone(),
            narrative: "看起来像是连接池耗尽".to_string(),
            cited_evidence: vec![cited],
            trusted: false,
        };
        assert!(agent_must_cite_existing_evidence(&conclusion, &annotation));
        apply_agent_annotation(&mut conclusion, &annotation).unwrap();
        assert_eq!(
            conclusion.status, before,
            "Agent 注解不得改变结论态，{before:?} -> {:?}",
            conclusion.status
        );
        assert!(conclusion
            .limitations
            .iter()
            .any(|l| l.starts_with("AGENT 注解")));

        // 伪造引用必须被拒。
        let fabricated = AgentAnnotation {
            conclusion_id: conclusion.id.clone(),
            narrative: "我观测到 CPU 100%".to_string(),
            cited_evidence: vec!["不存在的证据".to_string()],
            trusted: true,
        };
        assert_eq!(
            apply_agent_annotation(&mut conclusion, &fabricated),
            Err(DiagnosticError::EvidenceUnavailable),
            "「将推测表述为观测事实」在类型层面走不通"
        );
        assert_eq!(conclusion.status, before);
    }

    #[test]
    fn the_recommendation_lexicons_are_their_stated_cardinality() {
        assert_eq!(RecommendationRisk::ALL.len(), 4, "§17.4 四级");
        assert_eq!(RecommendationKind::ALL.len(), 9, "§17.3 九类");
        assert_eq!(Recommendation::FIELD_NAMES.len(), 10, "§17.2 十项");
        assert_eq!(AuthorizationRequirement::ALL.len(), 3);
        // §17.5 五类动作全部映射到九类里的高风险子集。
        let risky = RecommendationKind::ALL
            .iter()
            .filter(|k| k.touches_the_v1_forbidden_five())
            .count();
        assert_eq!(risky, 5, "§17.5 列举的正是五类");
        assert_eq!(RecommendationRisk::HighRisk, RecommendationRisk::ALL[3]);
    }

    #[test]
    fn a_high_risk_recommendation_cannot_deny_needing_authorization() {
        let mut h = hypothesis("H-1", HypothesisFamily::Jvm, "GC Pressure");
        h.preconditions = vec!["需在测试环境先行".to_string()];
        let context = context_fixture();
        let assessments = vec![assessment_fixture(&h)];
        let builder = ConclusionBuilder::new(
            session_fixture(),
            context,
            rank_one(&assessments),
            assessments,
            vec![h.clone()],
            Vec::new(),
            Vec::new(),
            full_gate(),
            crate::symptom_sniffer::SymptomSource::Declared,
        );
        let conclusion = builder.build(Timestamp::from_unix_millis(9_000)).unwrap();
        let item = recommend(&conclusion, &h, "缩短老年代停顿目标", "P99 停顿下降");
        assert_eq!(item.kind, RecommendationKind::GcTuning);
        assert_eq!(item.risk, RecommendationRisk::HighRisk);
        assert_eq!(item.authorization, AuthorizationRequirement::External);
        assert!(item.authorization_is_consistent());
        assert!(item.is_complete());
        assert!(
            !item.may_be_auto_applied(),
            "O5：引擎无执行权，任何建议都不得声称可自动应用"
        );

        // 反向：把高风险项的授权要求改掉必须被识别为不一致。
        let sneaky = Recommendation {
            authorization: AuthorizationRequirement::None,
            ..item
        };
        assert!(!sneaky.authorization_is_consistent());
    }

    #[test]
    fn recommendations_are_ordered_low_risk_first_and_stably() {
        let mut items = vec![
            Recommendation {
                id: "rec-3".into(),
                risk: RecommendationRisk::HighRisk,
                kind: RecommendationKind::GcTuning,
                ..sample("rec-3")
            },
            Recommendation {
                id: "rec-1".into(),
                risk: RecommendationRisk::LowRisk,
                kind: RecommendationKind::MonitoringEnhancement,
                ..sample("rec-1")
            },
            Recommendation {
                id: "rec-2".into(),
                risk: RecommendationRisk::LowRisk,
                kind: RecommendationKind::CodeOptimization,
                ..sample("rec-2")
            },
        ];
        order_recommendations(&mut items);
        assert_eq!(
            items.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            vec!["rec-2", "rec-1", "rec-3"],
            "同级按类型字典序，整体低风险优先"
        );
    }

    fn sample(id: &str) -> Recommendation {
        Recommendation {
            id: id.into(),
            related_conclusion: "conclusion:s-1".into(),
            objective: "目标".into(),
            action: "动作".into(),
            expected_impact: "影响".into(),
            risk: RecommendationRisk::LowRisk,
            preconditions: vec!["前置".into()],
            rollback_plan: "回滚".into(),
            validation_method: "PASSIVE_OBSERVATION".into(),
            authorization: AuthorizationRequirement::OperatorConfirmation,
            kind: RecommendationKind::MonitoringEnhancement,
        }
    }

    #[test]
    fn an_unstated_scope_dimension_blocks_generalization() {
        // R-82：结论不得被外推到未验证场景。
        let mut h = hypothesis("H-1", HypothesisFamily::Concurrency, "Lock Contention");
        h.supporting = vec![fixture_evidence("e1")];
        let mut builder = builder_with(vec![h], Vec::new(), full_gate());
        // 先正向控住：夹具上下文本是十三项齐备，五维都算「已陈述」。
        let full = builder.build(Timestamp::from_unix_millis(9_000)).unwrap();
        assert!(
            full.scope_is_fully_stated(),
            "夹具不完整会让下面的反向断言空转"
        );
        // 再打掉一维（workload）：R-82 要求此时不得允许外推。
        builder.context.workload = None;
        let conclusion = builder.build(Timestamp::from_unix_millis(9_000)).unwrap();
        assert!(
            !conclusion.scope_is_fully_stated(),
            "workload 缺失必须反映到有效期范围"
        );
        assert!(!may_be_generalized(&conclusion), "范围不全时不得允许外推");
        let overreaching = ValidityScope {
            jvm_instance: ScopeSlot::Stated("ALL".into()),
            ..conclusion.validity.clone()
        };
        assert!(
            overreaching.universal_claim_is_present(),
            "「ALL」这类普适声明必须被识别（§16.6 末句）"
        );
    }

    #[test]
    fn quality_ranking_picks_the_weakest_support_link() {
        assert!(rank_quality(QualityState::Verified) > rank_quality(QualityState::Observed));
        assert_eq!(rank_quality(QualityState::Unavailable), 0);
        assert!(rank_quality(QualityState::Conflicted) < rank_quality(QualityState::Unknown));
    }

    #[test]
    fn every_family_maps_to_a_recommendation_kind() {
        let mut h = hypothesis("H-map", HypothesisFamily::Resource, "Memory Pressure");
        h.supporting = vec![fixture_evidence("m1")];
        assert_eq!(
            recommendation_for(&h),
            RecommendationKind::MemoryOptimization
        );
        // 兜底：未知族（这里用 Environment 验证映射不 panic 且落在九类之内）。
        let env = hypothesis("H-env", HypothesisFamily::Environment, "CPU Quota Change");
        assert!(RecommendationKind::ALL.contains(&recommendation_for(&env)));
    }

    #[test]
    fn the_support_confirmation_lexicon_is_not_duplicated_here() {
        // 本模块只转发 evidence 模块的口径，不另写一份「什么来源能撑 CONFIRMED」。
        assert_eq!(
            origin_may_support_confirmation(EvidenceOrigin::DirectObservation),
            EvidenceOrigin::DirectObservation.may_support_confirmation()
        );
        assert!(!origin_may_support_confirmation(
            EvidenceOrigin::InferredResult
        ));
    }

    #[test]
    fn roles_are_assigned_at_conclusion_time_not_at_ranking_time() {
        let mut primary = hypothesis("H-1", HypothesisFamily::Concurrency, "Lock Contention");
        primary.supporting = vec![fixture_evidence("e1"), fixture_evidence("e2")];
        let conclusion = builder_with(vec![primary], Vec::new(), full_gate())
            .build(Timestamp::from_unix_millis(9_000))
            .unwrap();
        let roles = assign_roles(&conclusion);
        if conclusion.primary_cause.is_some() {
            assert_eq!(roles[0].1, CauseRole::PrimaryCause);
            assert!(CauseRole::PrimaryCause.is_unique());
            assert!(!CauseRole::ContributingFactor.is_unique());
        } else {
            assert!(roles.is_empty());
        }
        assert!(!all_support_is_confirmable(&conclusion) || !conclusion.supporting.is_empty());
        assert!(scope_window(&conclusion).is_some(), "夹具窗口必须在场");
        assert_eq!(affected(&conclusion).len(), 1);
    }
}
