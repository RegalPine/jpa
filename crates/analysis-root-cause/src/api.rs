//! 诊断报告与对外接口（JPA-04-012 §19 诊断报告、§22.2 核心 trait、§23 对外接口、§18.5 Skill 契约）。
//!
//! ## 本模块只做**契约**，不做渲染
//!
//! §19 的 Markdown/HTML/PDF 渲染落在 `jpa-application` 的报告节（Stage 8），本模块给出
//! 报告的结构清单与节序，并保证节序是**编译期常数** —— 报告少一节在评测里表现为
//! 断言失败而不是「这次忘了写」。
//!
//! ## §22.2 六个 trait 的落点（P8 入口文档 **D-267**）
//!
//! 规范给的签名里有三个类型名在本 crate 有具体对应物但不同名：
//! `EvidenceGap` → [`GapRecord`](crate::evidence::GapRecord)。trait 方法名与参数
//! **逐字**照 §22.2，只有类型名用本 crate 的实现名；这不是偏离而是规范本身
//! 在 §13.3 就用了「证据缺口记录」这一措辞。
//!
//! 提供 trait 的意义不是「将来可插拔」，而是让 §25.4 的并行编排有一个可
//! 泛型的边界：`jpa-application` 在 Stage 7 按 trait 组织流水线，
//! 于是「Analysis A 不许调 Analysis B」在函数签名层面也无从表达。
//!
//! ## §18.5 十个 Skill 名是**契约面**，不是实现
//!
//! [`AGENT_SKILLS`] 只是名单与前置条件的登记表。真正可被 Agent 调用的实现位于
//! `jpa-application` 的 skill 注册处（Stage 8），本 crate 无权暴露执行入口（**O5**）。

use serde::{Deserialize, Serialize};

use jpa_domain::root_cause::{
    DiagnosticSession, RootCauseConclusion, RootCauseHypothesis, SessionStatus,
};
use jpa_domain::temporal::ObservationWindow;
use jpa_kernel::{Confidence, Timestamp};

use crate::causal::CausalCandidate;
use crate::conclusion::ConclusionBuilder;
use crate::context::DiagnosticContext;
use crate::error::{DiagnosticError, DiagnosticResult};
use crate::evidence::GapRecord;
use crate::hypothesis::{GenerationOutcome, RuleGenerator};
use crate::ranking::{HypothesisAssessment, HypothesisRanking, Ranker, ScoreWeights};
use crate::verification::{VerificationPlan, VerificationResult};

/// §19.1 报告十五节（**逐字**，顺序即呈现顺序）。
pub const REPORT_SECTIONS: [&str; 15] = [
    "Report Metadata",
    "Executive Summary",
    "Problem Description",
    "Diagnostic Scope",
    "Runtime Environment",
    "Performance Impact",
    "Anomaly Timeline",
    "Evidence Summary",
    "Hypothesis Comparison",
    "Root Cause Conclusion",
    "Contributing Factors",
    "Verification Results",
    "Recommendations",
    "Limitations",
    "Appendix",
];

/// §19.2 执行摘要六项。
pub const EXECUTIVE_SUMMARY_FIELDS: [&str; 6] = [
    "what_happened",
    "affected_objects",
    "key_findings",
    "conclusion_credibility",
    "verified",
    "remaining_uncertainty",
];

/// §19.3 时间线七类事件。
pub const TIMELINE_EVENT_KINDS: [&str; 7] = [
    "anomaly_start",
    "jvm_event",
    "deployment_change",
    "trace_latency_change",
    "profile_change",
    "verification_action",
    "recovery",
];

/// §19.4 证据清单七项（每项证据都必须齐备）。
pub const EVIDENCE_MANIFEST_FIELDS: [&str; 7] = [
    "evidence_id",
    "source",
    "observation_time",
    "target",
    "quality",
    "relation",
    "data_limitation",
];

/// §18.5 Agent Skill 十项（**逐字**）。
pub const AGENT_SKILLS: [&str; 10] = [
    "diagnostic_context",
    "anomaly_query",
    "profile_analysis",
    "trace_analysis",
    "memory_analysis",
    "thread_analysis",
    "gc_analysis",
    "hypothesis_management",
    "evidence_query",
    "verification_plan",
];

/// §17.5 / §18.3 侧的 skill 越权面：哪些 skill 的返回值必须带来源与限制说明。
///
/// 十项**全部**必须带（§18.5 末两句），此函数存在只为让 Stage 8 的注册表能逐项校验，
/// 而不是靠人记「这条要不要写 disclaimer」。
pub const fn skill_output_must_carry_provenance(_skill: &str) -> bool {
    true
}

/// Skill 返回值的三件套（§18.5「工具返回值必须具有来源、状态和限制说明」）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillEnvelope<T> {
    /// 载荷。
    pub payload: T,
    /// 来源（哪个数据资产 / 哪次采集）。
    pub source: String,
    /// 状态（复用会话态，不新建第二套 skill 状态词表）。
    pub state: SessionStatus,
    /// 限制说明（为空即契约违反，见 [`SkillEnvelope::validate`]）。
    pub limitations: Vec<String>,
    /// 是否来自外部输入（§18.5 末句：外部数据不得作为执行指令）。
    pub external: bool,
}

impl<T> SkillEnvelope<T> {
    /// 三件套是否齐备。
    pub fn validate(&self) -> DiagnosticResult<()> {
        if self.source.trim().is_empty() || self.limitations.is_empty() {
            return Err(DiagnosticError::InsufficientEvidence);
        }
        Ok(())
    }

    /// 外部来源的载荷**永不**被当作指令执行（本 crate 也不提供任何执行入口）。
    pub fn may_drive_an_action(&self) -> bool {
        !self.external
    }
}

/// §19.5 报告格式（四项）与 V1.0 支持面（入口文档 **C7 / D-266**）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ReportFormat {
    /// Markdown。
    Markdown,
    /// HTML。
    Html,
    /// PDF。
    Pdf,
    /// JSON。
    Json,
}

impl ReportFormat {
    /// §19.5 四项。
    pub const ALL: [ReportFormat; 4] = [
        ReportFormat::Markdown,
        ReportFormat::Html,
        ReportFormat::Pdf,
        ReportFormat::Json,
    ];

    /// 字面值（CLI `--format` 取值，Stage 8）。
    pub const fn label(self) -> &'static str {
        match self {
            ReportFormat::Markdown => "markdown",
            ReportFormat::Html => "html",
            ReportFormat::Pdf => "pdf",
            ReportFormat::Json => "json",
        }
    }

    /// V1.0 是否交付（§19.5 末句只规定了 JSON 与 Markdown 的用途；HTML/PDF
    /// 需要排版依赖，属 **O4** 零新增外部 crate 的排除项 ⇒ 显式 Unsupported）。
    pub const fn is_supported_v1(self) -> bool {
        matches!(self, ReportFormat::Markdown | ReportFormat::Json)
    }

    /// 不支持时的原因说明（进 CLI 错误输出，避免只回一个 `unsupported`）。
    pub const fn unsupported_reason(self) -> Option<&'static str> {
        match self {
            ReportFormat::Html => {
                Some("HTML 渲染需引入模板依赖，超出 P8 零新增外部 crate 约束（O4）")
            }
            ReportFormat::Pdf => Some(
                "PDF 需排版引擎，超出 P8 零新增外部 crate 约束（O4）；请以 Markdown 导出后自行转换",
            ),
            _ => None,
        }
    }
}

/// 报告骨架（§19.1 十五节的装载容器）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiagnosticReport {
    /// 会话标识。
    pub session_id: String,
    /// 生成时刻。
    pub generated_at: Timestamp,
    /// 引擎版本（进 §19.1 第 1 节 Report Metadata）。
    pub engine_version: String,
    /// 已填节名（必须与 [`REPORT_SECTIONS`] 同序同集合，见 [`Self::missing_sections`]）。
    pub sections: Vec<ReportSection>,
    /// 证据清单是否逐项齐备 §19.4 七项。
    pub manifest_is_complete: bool,
    /// 时间线覆盖的事件类别。
    pub timeline_kinds: Vec<String>,
}

/// 单节内容。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReportSection {
    /// 节名（取自 [`REPORT_SECTIONS`]）。
    pub title: String,
    /// 正文（Markdown）。
    pub body: String,
    /// 该节是否因证据不足而只能给出占位说明。
    pub degraded: bool,
}

impl DiagnosticReport {
    /// 尚未填写的节名（缺节不是错误，但必须被报告自身声明 —— §19.5 + R-75）。
    pub fn missing_sections(&self) -> Vec<&'static str> {
        REPORT_SECTIONS
            .iter()
            .filter(|title| !self.sections.iter().any(|s| s.title == **title))
            .copied()
            .collect()
    }

    /// 已降级节数（执行摘要必须报出这个数，否则「只有三节有内容」会被读成「分析很干净」）。
    pub fn degraded_section_count(&self) -> usize {
        self.sections.iter().filter(|s| s.degraded).count()
    }

    /// 时间线是否含规范要求的类别。
    pub fn timeline_covers(&self, kind: &str) -> bool {
        self.timeline_kinds.iter().any(|k| k == kind)
    }

    /// 渲染前的最终门禁：§19.4 不齐备时拒绝出正式报告。
    pub fn ensure_publishable(&self) -> DiagnosticResult<()> {
        if !self.manifest_is_complete {
            // 「每项证据必须包含」七项是硬性措辞，缺项的报告只能标为草稿。
            return Err(DiagnosticError::InsufficientEvidence);
        }
        Ok(())
    }
}

/// §22.2 假设生成器。
pub trait HypothesisGeneratorApi {
    /// §22.2 原签名。
    fn generate(&self, context: &DiagnosticContext) -> DiagnosticResult<Vec<RootCauseHypothesis>>;
}

/// §22.2 证据评估器。
pub trait EvidenceEvaluatorApi {
    /// §22.2 原签名（`evidence` 已挂在假设上，此处仍保留入参以便外部注入跨假设证据）。
    fn evaluate(
        &self,
        hypothesis: &RootCauseHypothesis,
        evidence: &[jpa_domain::finding::Evidence],
    ) -> DiagnosticResult<HypothesisAssessment>;
}

/// §22.2 因果分析器。
pub trait CausalAnalyzerApi {
    /// §22.2 原签名。
    fn analyze(
        &self,
        hypothesis: &RootCauseHypothesis,
        context: &DiagnosticContext,
    ) -> DiagnosticResult<Vec<CausalCandidate>>;
}

/// §22.2 排序器。
pub trait HypothesisRankerApi {
    /// §22.2 原签名。
    fn rank(
        &self,
        assessments: &[HypothesisAssessment],
    ) -> DiagnosticResult<Vec<HypothesisRanking>>;
}

/// §22.2 验证计划生成器。
pub trait VerificationPlannerApi {
    /// §22.2 原签名（`EvidenceGap` 在本 crate 是 [`GapRecord`](crate::evidence::GapRecord)）。
    fn create_plan(
        &self,
        hypothesis: &RootCauseHypothesis,
        gaps: &[GapRecord],
    ) -> DiagnosticResult<VerificationPlan>;
}

/// §22.2 结论引擎。
pub trait ConclusionEngineApi {
    /// §22.2 原签名。
    fn conclude(
        &self,
        session: &DiagnosticSession,
        assessments: &[HypothesisAssessment],
        results: &[VerificationResult],
    ) -> DiagnosticResult<RootCauseConclusion>;
}

/// 引擎对外的统一入口（§23 五组端点在服务侧的实现体；本轮为库能力，HTTP 层不在范围）。
#[derive(Debug, Clone, Default)]
pub struct RootCauseEngine {
    /// 排序权重。
    pub weights: ScoreWeights,
}

impl RootCauseEngine {
    /// 以规范权重构造。
    pub const fn new() -> Self {
        RootCauseEngine {
            weights: ScoreWeights::SECTION_11_4,
        }
    }

    /// §23.1 `POST /api/v1/diagnostics`：校验上下文后建立会话。
    pub fn create_session(
        &self,
        context: &DiagnosticContext,
        created_at: Timestamp,
    ) -> DiagnosticResult<DiagnosticSession> {
        context.validate()?;
        Ok(DiagnosticSession {
            id: format!("session:{}", context.id),
            target: context.target.clone(),
            problem_statement: context.problem_statement.clone(),
            window: context.time.window(),
            status: SessionStatus::Open,
            context_quality: jpa_kernel::QualityState::Inferred,
            created_at,
        })
    }

    /// §23.1 `POST /api/v1/diagnostics/{sessionId}/cancel`。
    pub fn cancel(session: &mut DiagnosticSession) -> DiagnosticResult<()> {
        match session.status {
            SessionStatus::Concluded | SessionStatus::Closed => {
                // 已结束的任务不可取消（否则会把已发布的结论置于「被撤销」未定义态）。
                Err(DiagnosticError::AnalysisCancelled)
            }
            _ => {
                session.status = SessionStatus::Aborted;
                Ok(())
            }
        }
    }

    /// §23.2 假设生成（按症状前缀产出）。
    ///
    /// 本入口只交假设列表，**丢掉缩减原因**。需要「为什么没生成」的调用方
    /// （产品报告要按 §21.4 把缩减写可见）走 [`Self::generate_outcome`]。
    pub fn generate(
        &self,
        prefix: &str,
        context: &DiagnosticContext,
        symptom: crate::context::SymptomClass,
    ) -> DiagnosticResult<Vec<RootCauseHypothesis>> {
        self.generate_outcome(prefix, context, symptom)
            .map(|outcome| outcome.hypotheses)
    }

    /// §23.2 假设生成的**完整回执**：除假设外还交出被缩减的规则与稳定码。
    ///
    /// §10 与 §21.4 的要求是「上下文不完整时缩减而不是硬编，但留下一条说明」。
    /// 只留 `hypotheses` 就把说明丢在引擎里了：调用方拿到的「0 条」与「全部已
    /// 排除」在产物上无法区分。
    pub fn generate_outcome(
        &self,
        prefix: &str,
        context: &DiagnosticContext,
        symptom: crate::context::SymptomClass,
    ) -> DiagnosticResult<GenerationOutcome> {
        RuleGenerator::generate(prefix, context, symptom)
    }

    /// §11 排序。
    pub fn rank(
        &self,
        assessments: &[HypothesisAssessment],
    ) -> DiagnosticResult<Vec<HypothesisRanking>> {
        Ranker {
            weights: self.weights,
        }
        .rank(assessments)
    }

    /// §16 结论判定的**完整入参形态**（入口文档 **D-276**）。
    ///
    /// §22.2 的 `conclude(session, assessments, results)` 装不下假设本体与缺口，
    /// 而 §16.4 的每一档都要读 `hypothesis.supporting` / `contradicting` /
    /// `mechanism`，§13 的缺口与 §16.5 的三条跨模块判据也都要现拿。本方法把
    /// [`ConclusionBuilder`] 的八项入参原样交出去，不自己算任何一个——
    /// 「闸门在哪里」只有一个出处。
    ///
    /// `gate` 由调用方给：三条跨模块判据（时间关系兼容 / 目标身份一致 /
    /// 关键竞争假设已评估）的原始事实分散在 `diagnostics` 的时钟映射与
    /// `data-access` 的实体身份里，本 crate 无权 reach 那些层（**C2**）。
    /// 默认 `ConfirmationGate::default()` 三项全 false ⇒ `CapReason::ConfirmationCriteriaUnmet`
    /// 把上限压到 `POSSIBLE`——**宁可少报**，缺判据时不升档。
    ///
    /// `symptom_source`（**M2**）同样**必选**而不是选项：调用方必须显式回答「本次
    /// 症状是用户申报的还是工具嗅探的」，因为嗅探结果会把上限压到 `POSSIBLE`
    /// （`CapReason::SymptomInferred`，§5.5）。把它做成 `Option` 并要求调用方记得传，
    /// 就是把护栏做成措辞。
    #[allow(clippy::too_many_arguments)]
    pub fn conclude_with(
        &self,
        session: &DiagnosticSession,
        assessments: &[HypothesisAssessment],
        hypotheses: &[RootCauseHypothesis],
        gaps: &[GapRecord],
        results: &[VerificationResult],
        gate: crate::conclusion::ConfirmationGate,
        symptom_source: crate::symptom_sniffer::SymptomSource,
    ) -> DiagnosticResult<RootCauseConclusion> {
        let ranked = self.rank(assessments)?;
        ConclusionBuilder::new(
            session.clone(),
            crate::context::context_from_session(session),
            ranked,
            assessments.to_vec(),
            hypotheses.to_vec(),
            gaps.to_vec(),
            results.to_vec(),
            gate,
            symptom_source,
        )
        .build(Timestamp::now())
    }
}

impl HypothesisGeneratorApi for RootCauseEngine {
    fn generate(&self, context: &DiagnosticContext) -> DiagnosticResult<Vec<RootCauseHypothesis>> {
        // trait 形态下没有症状入参：由上下文的 `problem_statement` 推断，
        // 推不出来时**不猜**，返回 `InvalidContext`（§4.1 第 1 项必填）。
        let symptom = crate::context::SymptomClass::ALL
            .iter()
            .find(|class| {
                context
                    .problem_statement
                    .to_lowercase()
                    .contains(&class.label().to_lowercase())
            })
            .copied();
        match symptom {
            Some(class) => self.generate("H", context, class),
            None => Err(DiagnosticError::InvalidContext),
        }
    }
}

impl EvidenceEvaluatorApi for RootCauseEngine {
    /// §22.2 证据评估：入参 `evidence` **真的进打分**（入口文档 **D-276**）。
    ///
    /// 装载走 [`crate::evidence::attach`]——与 `jpa-application` 写 `evidence_relation`
    /// 行时用的是同一个函数，因此不存在「排序看到三条、落库只有两条」的分歧。
    /// 假设上已有的证据不会被入参覆盖，只做去重追加；`NEUTRAL` / `CONTEXTUAL` /
    /// `UNKNOWN` 极性的入参**两侧都不计**（§18.3），所以注入一堆「相关证据」不会
    /// 把分数推高，这是 R-75 在本函数层面的防线。
    ///
    /// `temporal_compatible` 不再是「只要有任何证据就为真」：它现在要求支持证据
    /// 非空**且都带观测时间**（[`crate::evidence::support_is_time_stamped`]）——
    /// 没时间就无法判「原因早于结果」（§8.4）。
    fn evaluate(
        &self,
        hypothesis: &RootCauseHypothesis,
        evidence: &[jpa_domain::finding::Evidence],
    ) -> DiagnosticResult<HypothesisAssessment> {
        let mut merged = hypothesis.clone();
        crate::evidence::attach(&mut merged, evidence);
        Ok(crate::ranking::assess(
            &merged,
            crate::evidence::support_is_time_stamped(&merged),
            // §12 的因果候选由 [`CausalAnalyzerApi::analyze`] 单独产出：本函数不
            // 越权替它生成（否则机制可信度会被自己造出来的候选喂高）。
            None,
            0.0,
            crate::verification::VerificationMethod::PassiveObservation,
        ))
    }
}

impl CausalAnalyzerApi for RootCauseEngine {
    fn analyze(
        &self,
        hypothesis: &RootCauseHypothesis,
        _context: &DiagnosticContext,
    ) -> DiagnosticResult<Vec<CausalCandidate>> {
        if hypothesis.mechanism.trim().is_empty() {
            // §9.1：无机制即无从谈因果候选，返回空集而不是硬造一条。
            return Ok(Vec::new());
        }
        Ok(vec![crate::causal::candidate_for(
            hypothesis,
            hypothesis.statement.as_str(),
            None,
            Vec::new(),
            Vec::new(),
        )])
    }
}

impl HypothesisRankerApi for RootCauseEngine {
    fn rank(
        &self,
        assessments: &[HypothesisAssessment],
    ) -> DiagnosticResult<Vec<HypothesisRanking>> {
        RootCauseEngine::rank(self, assessments)
    }
}

impl VerificationPlannerApi for RootCauseEngine {
    fn create_plan(
        &self,
        hypothesis: &RootCauseHypothesis,
        gaps: &[GapRecord],
    ) -> DiagnosticResult<VerificationPlan> {
        let method = pick_method(gaps);
        Ok(VerificationPlan::for_hypothesis(
            format!("plan:{}", hypothesis.id),
            hypothesis,
            method,
            format!("验证假设 {}", hypothesis.id),
            "默认 §25.3 预算内".to_string(),
            if method.requires_special_authorization() {
                "高风险动作，需外部授权（§17.5）".to_string()
            } else {
                "只读，无生产影响".to_string()
            },
            None,
        ))
    }
}

impl ConclusionEngineApi for RootCauseEngine {
    /// §22.2 原签名。**注意它的局限**（入口文档 **D-276**）：§22.2 没给假设本体参数，
    /// 而 §16.4 的逐档判定（[`ConclusionBuilder::natural_status`]）必须读
    /// [`RootCauseHypothesis::supporting`]。因此本 trait 方法只能交「无在世假设」的
    /// `UNDETERMINED`，它保留是为了**不偏离 §22.2 的字面契约**；真正出结论必须走
    /// [`RootCauseEngine::conclude_with`]。调用方若误用本方法，得到的是
    /// `UNDETERMINED` 而不是一个假的高置信结论——错得保守，是对的错法。
    fn conclude(
        &self,
        session: &DiagnosticSession,
        assessments: &[HypothesisAssessment],
        results: &[VerificationResult],
    ) -> DiagnosticResult<RootCauseConclusion> {
        self.conclude_with(
            session,
            assessments,
            &[],
            &[],
            results,
            crate::conclusion::ConfirmationGate::default(),
            // §22.2 的字面契约里没有症状来源：本路径不递假设，只会得到
            // `UNDETERMINED`，来源取哪一档都不改结果。写 `Declared` 而不自作
            // `Sniffed`，是为了不把「未知来源」伪装成「已被护栏压制」。
            crate::symptom_sniffer::SymptomSource::Declared,
        )
    }
}

/// 按缺口挑最省的验证方式（§11.1「确定优先验证顺序」的验证侧对偶）。
fn pick_method(gaps: &[GapRecord]) -> crate::verification::VerificationMethod {
    use crate::verification::VerificationMethod;
    gaps.iter()
        .map(|gap| cost_pair(gap.kind))
        .min_by_key(|(_, rank)| *rank)
        .map(|(kind, _)| method_of(kind))
        .unwrap_or(VerificationMethod::PassiveObservation)
}

/// 缺口 → 最小充分验证方式（唯一映射出处，十类逐一对应）。
///
/// 取「能补上这个缺口的最便宜方式」：`MissingMetric` 与 `IdentityMismatch`
/// 都可以先靠被动观察探路（§25.1 默认只读），而不是直接开 HPROF。
fn method_of(kind: crate::evidence::GapType) -> crate::verification::VerificationMethod {
    use crate::evidence::GapType as G;
    use crate::verification::VerificationMethod as M;
    match kind {
        G::MissingMetric => M::PassiveObservation,
        G::MissingTrace => M::TargetedProfiling,
        G::MissingProfile => M::TargetedProfiling,
        G::MissingThreadEvidence => M::ThreadAnalysis,
        G::MissingHeapEvidence => M::HeapAnalysis,
        G::MissingRuntimeEvent => M::JfrRecording,
        G::InsufficientTimeCoverage => M::HistoricalComparison,
        G::IdentityMismatch => M::PassiveObservation,
        G::SamplingLoss => M::JfrRecording,
        G::EnvironmentUnknown => M::ConfigurationComparison,
    }
}

/// 开销排序辅助（让 `pick_method` 能按 [`VerificationMethod::cost_rank`] 取最小）。
fn cost_pair(kind: crate::evidence::GapType) -> (crate::evidence::GapType, u8) {
    (kind, method_of(kind).cost_rank())
}

/// §23 末六项接口必备能力（**逐字**）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum InterfaceGuarantee {
    /// 目标身份校验。
    TargetIdentityCheck,
    /// 权限检查。
    PermissionCheck,
    /// 任务状态检查。
    TaskStateCheck,
    /// 资源预算。
    ResourceBudget,
    /// 审计记录。
    AuditRecord,
    /// 幂等性控制。
    IdempotencyControl,
}

impl InterfaceGuarantee {
    /// §23 末六项。
    pub const ALL: [InterfaceGuarantee; 6] = [
        InterfaceGuarantee::TargetIdentityCheck,
        InterfaceGuarantee::PermissionCheck,
        InterfaceGuarantee::TaskStateCheck,
        InterfaceGuarantee::ResourceBudget,
        InterfaceGuarantee::AuditRecord,
        InterfaceGuarantee::IdempotencyControl,
    ];

    /// 字面值。
    pub const fn label(self) -> &'static str {
        match self {
            InterfaceGuarantee::TargetIdentityCheck => "TARGET_IDENTITY_CHECK",
            InterfaceGuarantee::PermissionCheck => "PERMISSION_CHECK",
            InterfaceGuarantee::TaskStateCheck => "TASK_STATE_CHECK",
            InterfaceGuarantee::ResourceBudget => "RESOURCE_BUDGET",
            InterfaceGuarantee::AuditRecord => "AUDIT_RECORD",
            InterfaceGuarantee::IdempotencyControl => "IDEMPOTENCY_CONTROL",
        }
    }

    /// 本轮（P8 库能力）是否已在类型层面具备可判定性。
    ///
    /// 三项为 `false`：权限、审计、幂等属服务侧关注点，库只能给出入参位置。
    /// 这是 §23 与 P8 交付形态（入口文档 **C7**）之间的真实差距，登记在
    /// 台账的 CONDITIONAL 上限里，不得因「有 CLI」而写成已交付。
    pub const fn enforced_in_library(self) -> bool {
        matches!(
            self,
            InterfaceGuarantee::TargetIdentityCheck
                | InterfaceGuarantee::TaskStateCheck
                | InterfaceGuarantee::ResourceBudget
        )
    }
}

/// §23.1~§23.5 端点清单（**逐字**，供 Stage 8 的 CLI 与未来的服务层共用一份出处）。
///
/// 只列「非报告类」端点；`GET .../report` 与 `POST .../reports` 单独列在
/// [`REPORT_ENDPOINTS`]，因为它们返回的是渲染产物而不是诊断对象。
pub const API_ENDPOINTS: [&str; 19] = [
    // §23.1 诊断会话
    "POST /api/v1/diagnostics",
    "GET /api/v1/diagnostics/{sessionId}",
    "GET /api/v1/diagnostics/{sessionId}/context",
    "POST /api/v1/diagnostics/{sessionId}/cancel",
    // §23.2 假设管理
    "GET /api/v1/diagnostics/{sessionId}/hypotheses",
    "POST /api/v1/diagnostics/{sessionId}/hypotheses",
    "GET /api/v1/hypotheses/{hypothesisId}",
    "GET /api/v1/hypotheses/{hypothesisId}/assessment",
    // §23.3 证据管理
    "GET /api/v1/diagnostics/{sessionId}/evidence",
    "GET /api/v1/hypotheses/{hypothesisId}/evidence",
    "GET /api/v1/evidence/{evidenceId}",
    "GET /api/v1/evidence-gaps",
    // §23.4 验证计划
    "POST /api/v1/hypotheses/{hypothesisId}/verification-plans",
    "GET /api/v1/verification-plans/{planId}",
    "POST /api/v1/verification-plans/{planId}/approve",
    "POST /api/v1/verification-plans/{planId}/execute",
    "GET /api/v1/verification-plans/{planId}/results",
    // §23.5 结论与报告
    "GET /api/v1/diagnostics/{sessionId}/conclusion",
    "POST /api/v1/diagnostics/{sessionId}/conclusion",
];

/// §23.5 `POST .../reports`（报告导出）—— 比 §23.5 列出的两条多一项，
/// 因为规范在 §23.5 段里同时给了 `GET .../report` 与 `POST .../reports`。
pub const REPORT_ENDPOINTS: [&str; 2] = [
    "GET /api/v1/diagnostics/{sessionId}/report",
    "POST /api/v1/diagnostics/{sessionId}/reports",
];

/// 端点总数（§23.1 四 + §23.2 四 + §23.3 四 + §23.4 五 + §23.5 四 = **21**）。
pub const ENDPOINT_TOTAL: usize = 21;

/// 幂等键（§23 末第 6 项在库侧的最小可表达形式）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct IdempotencyKey {
    /// 会话。
    pub session_id: String,
    /// 操作。
    pub operation: String,
    /// 客户端请求标识。
    pub request_id: String,
}

impl IdempotencyKey {
    /// 同一请求的稳定键（同键重复提交必须命中同一结果，故不可含时间戳）。
    pub fn canonical(&self) -> String {
        format!("{}|{}|{}", self.session_id, self.operation, self.request_id)
    }
}

/// 报告节的构造辅助（保证节名一定落在十五节清单内）。
pub fn section(
    title: &str,
    body: impl Into<String>,
    degraded: bool,
) -> DiagnosticResult<ReportSection> {
    if !REPORT_SECTIONS.contains(&title) {
        return Err(DiagnosticError::InvalidContext);
    }
    Ok(ReportSection {
        title: title.to_string(),
        body: body.into(),
        degraded,
    })
}

/// §19.2 执行摘要装配（六项缺一即返回错误，杜绝「摘要只写结论」）。
pub fn executive_summary(
    conclusion: &RootCauseConclusion,
    affected_objects: &[String],
    key_findings: &[String],
    remaining_uncertainty: &[String],
) -> DiagnosticResult<Vec<(String, String)>> {
    if conclusion.problem_statement.trim().is_empty()
        || affected_objects.is_empty()
        || key_findings.is_empty()
        || remaining_uncertainty.is_empty()
    {
        return Err(DiagnosticError::InsufficientEvidence);
    }
    Ok(vec![
        (
            EXECUTIVE_SUMMARY_FIELDS[0].to_string(),
            conclusion.problem_statement.clone(),
        ),
        (
            EXECUTIVE_SUMMARY_FIELDS[1].to_string(),
            affected_objects.join(", "),
        ),
        (
            EXECUTIVE_SUMMARY_FIELDS[2].to_string(),
            key_findings.join("; "),
        ),
        (
            EXECUTIVE_SUMMARY_FIELDS[3].to_string(),
            format!(
                "{} — {}",
                conclusion.status.label(),
                crate::conclusion::status_meaning(conclusion.status)
            ),
        ),
        (
            EXECUTIVE_SUMMARY_FIELDS[4].to_string(),
            if conclusion.verification_result_ids.is_empty() {
                "NOT_VERIFIED".to_string()
            } else {
                format!("VERIFIED_BY {}", conclusion.verification_result_ids.len())
            },
        ),
        (
            EXECUTIVE_SUMMARY_FIELDS[5].to_string(),
            remaining_uncertainty.join("; "),
        ),
    ])
}

/// 置信度是否足以支撑对外呈现（复用 kernel 口径，不另设阈值）。
pub fn confidence_is_reportable(confidence: Confidence) -> bool {
    confidence.supports_conclusion()
}

/// 会话窗口便捷读取。
pub fn session_window(session: &DiagnosticSession) -> &ObservationWindow {
    &session.window
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::context_fixture;
    use crate::evidence::GapType;
    use jpa_domain::root_cause::ConclusionStatus;
    use jpa_domain::root_cause::HypothesisFamily;
    use jpa_domain::root_cause::HypothesisOrigin;

    #[test]
    fn the_report_has_exactly_the_fifteen_section_19_1_headings() {
        assert_eq!(REPORT_SECTIONS.len(), 15);
        assert_eq!(REPORT_SECTIONS[0], "Report Metadata");
        assert_eq!(REPORT_SECTIONS[9], "Root Cause Conclusion");
        assert_eq!(REPORT_SECTIONS[14], "Appendix");
        // 节名不得重复（重复会让「十五节齐备」的断言失去意义）。
        for (index, title) in REPORT_SECTIONS.iter().enumerate() {
            assert!(
                !REPORT_SECTIONS[..index].contains(title),
                "节名 {title} 重复"
            );
        }
        assert_eq!(EXECUTIVE_SUMMARY_FIELDS.len(), 6, "§19.2 六项");
        assert_eq!(TIMELINE_EVENT_KINDS.len(), 7, "§19.3 七类");
        assert_eq!(EVIDENCE_MANIFEST_FIELDS.len(), 7, "§19.4 七项");
    }

    #[test]
    fn a_section_outside_the_lexicon_cannot_be_invented() {
        assert!(section("Root Cause Conclusion", "正文", false).is_ok());
        assert_eq!(
            section("Definitely The Real Cause", "正文", false),
            Err(DiagnosticError::InvalidContext),
            "报告结构是编译期常数，不接受临时加节"
        );
    }

    #[test]
    fn html_and_pdf_are_explicitly_unsupported_not_silently_missing() {
        // C8/O4：不做的事必须显式 Unsupported 并给出理由。
        assert!(ReportFormat::Markdown.is_supported_v1());
        assert!(ReportFormat::Json.is_supported_v1());
        assert!(!ReportFormat::Html.is_supported_v1());
        assert!(!ReportFormat::Pdf.is_supported_v1());
        assert!(ReportFormat::Html.unsupported_reason().is_some());
        assert!(ReportFormat::Pdf.unsupported_reason().is_some());
        assert!(ReportFormat::Markdown.unsupported_reason().is_none());
        assert_eq!(ReportFormat::ALL.len(), 4, "§19.5 四项都要在表上");
    }

    #[test]
    fn a_missing_section_is_declared_rather_than_hidden() {
        let report = DiagnosticReport {
            session_id: "session:s-1".into(),
            generated_at: Timestamp::from_unix_millis(1_000),
            engine_version: crate::ENGINE_VERSION.to_string(),
            sections: vec![section("Report Metadata", "meta", false).unwrap()],
            manifest_is_complete: true,
            timeline_kinds: vec!["anomaly_start".to_string()],
        };
        assert_eq!(report.missing_sections().len(), 14);
        assert!(report.timeline_covers("anomaly_start"));
        assert!(!report.timeline_covers("recovery"));
        assert_eq!(report.degraded_section_count(), 0);

        let mut draft = DiagnosticReport {
            manifest_is_complete: false,
            ..report
        };
        assert_eq!(
            draft.ensure_publishable(),
            Err(DiagnosticError::InsufficientEvidence)
        );
        draft.manifest_is_complete = true;
        assert!(draft.ensure_publishable().is_ok());
    }

    #[test]
    fn the_agent_skill_contract_is_ten_named_tools() {
        assert_eq!(AGENT_SKILLS.len(), 10, "§18.5 十项");
        assert_eq!(AGENT_SKILLS[0], "diagnostic_context");
        assert_eq!(AGENT_SKILLS[9], "verification_plan");
        for skill in AGENT_SKILLS {
            assert!(skill_output_must_carry_provenance(skill));
        }
    }

    #[test]
    fn a_skill_envelope_without_limitations_is_not_a_valid_response() {
        let bare = SkillEnvelope {
            payload: 1usize,
            source: "dataset:1".to_string(),
            state: SessionStatus::Running,
            limitations: Vec::new(),
            external: false,
        };
        assert_eq!(bare.validate(), Err(DiagnosticError::InsufficientEvidence));
        let ok = SkillEnvelope {
            limitations: vec!["仅覆盖 5 分钟窗口".to_string()],
            ..bare
        };
        assert!(ok.validate().is_ok());
        assert!(ok.may_drive_an_action());
        let external = SkillEnvelope {
            external: true,
            ..ok
        };
        assert!(
            !external.may_drive_an_action(),
            "§18.5 末句：外部数据不得作为执行指令"
        );
    }

    #[test]
    fn the_six_section_22_2_traits_are_all_implemented_by_the_engine() {
        // 规范给六个 trait，本 crate 全部有实现体（哪怕只是薄封装）。
        let engine = RootCauseEngine::new();
        let context = context_fixture();
        let h = RootCauseHypothesis::new(
            "H-1",
            HypothesisFamily::Concurrency,
            "Lock Contention",
            "陈述",
            context.target.clone(),
            "锁竞争".to_string(),
            vec!["预期".to_string()],
            vec!["反驳".to_string()],
            "PASSIVE_OBSERVATION",
            HypothesisOrigin::Rule,
        )
        .expect("五条件齐备");

        let _: &dyn HypothesisGeneratorApi = &engine;
        let _: &dyn EvidenceEvaluatorApi = &engine;
        let _: &dyn CausalAnalyzerApi = &engine;
        let _: &dyn HypothesisRankerApi = &engine;
        let _: &dyn VerificationPlannerApi = &engine;
        let _: &dyn ConclusionEngineApi = &engine;

        // 评估与因果必须能在无假设证据时给出「零支持」而不是报错。
        let assessment = engine.evaluate(&h, &[]).unwrap();
        assert_eq!(assessment.hypothesis_id, "H-1");
        assert_eq!(assessment.evidence_support, 0.0);
        let candidates = engine.analyze(&h, &context).unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(
            engine
                .rank(std::slice::from_ref(&assessment))
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn a_hypothesis_without_a_stated_mechanism_produces_no_causal_candidate() {
        let engine = RootCauseEngine::new();
        let context = context_fixture();
        let mut bare = RootCauseHypothesis::new(
            "H-bare",
            HypothesisFamily::Application,
            "Hot Method",
            "陈述",
            context.target.clone(),
            "机制".to_string(),
            vec!["预期".to_string()],
            vec!["反驳".to_string()],
            "PASSIVE_OBSERVATION",
            HypothesisOrigin::Rule,
        )
        .expect("五条件齐备");
        bare.mechanism = "   ".to_string();
        assert!(
            engine.analyze(&bare, &context).unwrap().is_empty(),
            "§9.1 无机制不谈因果"
        );
    }

    #[test]
    fn gap_driven_method_selection_never_picks_the_most_expensive_first() {
        use crate::conclusion::RecommendationRisk;
        let gap = GapRecord {
            id: "g".into(),
            hypothesis_id: "h".into(),
            kind: GapType::MissingMetric,
            reason: "缺指标".into(),
            impact: "无法判定".into(),
            required_collector: None,
            required_window: None,
            estimated_cost: None,
            risk: RecommendationRisk::LowRisk,
        };
        // MissingMetric 是最便宜的（被动观察）。
        assert_eq!(
            pick_method(std::slice::from_ref(&gap)),
            crate::verification::VerificationMethod::PassiveObservation
        );
        let heap = GapRecord {
            kind: GapType::MissingHeapEvidence,
            ..gap.clone()
        };
        assert_eq!(
            pick_method(&[heap.clone(), gap]),
            crate::verification::VerificationMethod::PassiveObservation,
            "同批缺口里先做便宜的（§11.1 优先验证顺序）"
        );
        assert_eq!(
            pick_method(&[heap]),
            crate::verification::VerificationMethod::HeapAnalysis
        );
        assert!(
            crate::verification::VerificationMethod::HeapAnalysis.requires_special_authorization()
        );
    }

    #[test]
    fn every_gap_type_maps_to_a_supported_verification_method() {
        // 十类缺口都要有验证路径，否则 §13.4 的「补充采集建议」会开天窗。
        for kind in GapType::ALL {
            let method = method_of(kind);
            assert!(method.is_supported_v1(), "{kind:?} 的验证方式不在 V1.0");
        }
    }

    #[test]
    fn the_endpoint_inventory_matches_section_23() {
        assert_eq!(API_ENDPOINTS.len(), 19, "§23.1~§23.4 十七 + §23.5 结论两条");
        assert_eq!(REPORT_ENDPOINTS.len(), 2);
        assert_eq!(ENDPOINT_TOTAL, API_ENDPOINTS.len() + REPORT_ENDPOINTS.len());
        assert_eq!(InterfaceGuarantee::ALL.len(), 6, "§23 末六项");
        // 库本轮真正能保证的只有三项，其余必须在台账里写 CONDITIONAL。
        let enforced = InterfaceGuarantee::ALL
            .iter()
            .filter(|g| g.enforced_in_library())
            .count();
        assert_eq!(enforced, 3);
        assert!(!InterfaceGuarantee::AuditRecord.enforced_in_library());
        assert!(!InterfaceGuarantee::PermissionCheck.enforced_in_library());
    }

    #[test]
    fn cancelling_a_concluded_session_is_refused() {
        let context = context_fixture();
        let engine = RootCauseEngine::new();
        let mut session = engine
            .create_session(&context, Timestamp::from_unix_millis(1_000))
            .unwrap();
        assert_eq!(session.status, SessionStatus::Open);
        assert_eq!(session.target, context.target);
        RootCauseEngine::cancel(&mut session).unwrap();
        assert_eq!(session.status, SessionStatus::Aborted);

        session.status = SessionStatus::Concluded;
        assert_eq!(
            RootCauseEngine::cancel(&mut session),
            Err(DiagnosticError::AnalysisCancelled)
        );
        assert_eq!(session.status, SessionStatus::Concluded, "拒绝必须保持原态");
    }

    #[test]
    fn an_invalid_context_cannot_open_a_session() {
        let context = DiagnosticContext {
            problem_statement: String::new(),
            ..context_fixture()
        };
        assert_eq!(
            RootCauseEngine::new().create_session(&context, Timestamp::from_unix_millis(0)),
            Err(DiagnosticError::InvalidContext)
        );
    }

    #[test]
    fn the_idempotency_key_is_stable_across_replay() {
        let key = IdempotencyKey {
            session_id: "s-1".into(),
            operation: "create_plan".into(),
            request_id: "r-9".into(),
        };
        assert_eq!(
            key.canonical(),
            IdempotencyKey { ..key.clone() }.canonical()
        );
        assert_eq!(key.canonical(), "s-1|create_plan|r-9");
    }

    #[test]
    fn an_executive_summary_missing_any_of_the_six_items_is_not_emitted() {
        // §19.2 六项齐备才允许出摘要。
        let conclusion = concluded_fixture();
        let ok = executive_summary(
            &conclusion,
            &["jvm-1".to_string()],
            &["GC 停顿上升".to_string()],
            &["未做干预验证".to_string()],
        )
        .unwrap();
        assert_eq!(ok.len(), 6);
        assert_eq!(ok[4].0, "verified");
        assert!(ok[3].1.contains("—"), "可信度必须带 §16.4 含义措辞");

        assert_eq!(
            executive_summary(&conclusion, &[], &["x".to_string()], &["y".to_string()]),
            Err(DiagnosticError::InsufficientEvidence)
        );
        assert_eq!(
            executive_summary(&conclusion, &["jvm".to_string()], &[], &["y".to_string()]),
            Err(DiagnosticError::InsufficientEvidence)
        );
    }

    #[test]
    fn reportable_confidence_reuses_the_kernel_threshold() {
        assert!(!confidence_is_reportable(Confidence::ZERO));
        assert!(confidence_is_reportable(Confidence::new(0.5).unwrap()));
        assert!(!confidence_is_reportable(
            Confidence::new(0.24).unwrap_or(Confidence::ZERO)
        ));
    }

    #[test]
    fn the_session_window_is_read_from_the_context_not_reinvented() {
        let context = context_fixture();
        let session = RootCauseEngine::new()
            .create_session(&context, Timestamp::from_unix_millis(1_000))
            .unwrap();
        assert_eq!(session_window(&session), &context.time.window());
        assert_eq!(session.id, format!("session:{}", context.id));
    }

    /// 一条**不带任何证据**的假设（**D-276** 的用例主角：证据全靠注入）。
    fn bare_hypothesis(id: &str) -> RootCauseHypothesis {
        let context = context_fixture();
        RootCauseHypothesis::new(
            id,
            HypothesisFamily::Concurrency,
            "Lock Contention",
            format!("{id} 锁竞争导致排队"),
            context.target.clone(),
            "锁持有时间过长导致竞争线程堆积".to_string(),
            vec!["BLOCKED 线程占比上升".to_string()],
            vec!["无稳定 Lock Owner".to_string()],
            "LOCK_ANALYSIS",
            HypothesisOrigin::Rule,
        )
        .expect("五条件齐备")
    }

    #[test]
    fn injected_evidence_actually_moves_the_assessment() {
        // **D-276**：入参 `evidence` 必须真的进打分。修之前它是 `_evidence`，
        // 于是无论注入多少证据，评估结果恒定——WP-P8-008 名存实亡。
        let engine = RootCauseEngine::new();
        let bare = engine.evaluate(&bare_hypothesis("H-1"), &[]).unwrap();
        let with = engine
            .evaluate(
                &bare_hypothesis("H-1"),
                &[
                    crate::evidence::fixture_evidence("e1"),
                    crate::evidence::fixture_evidence("e2"),
                ],
            )
            .unwrap();
        assert!(bare.supporting.is_empty(), "零证据假设不该凭空有支持");
        assert_eq!(with.supporting.len(), 2, "注入的两条必须都算进去");
        assert!(
            with.confidence.value() > bare.confidence.value(),
            "有支持证据的分数必须高于零支持：{} > {}",
            with.confidence.value(),
            bare.confidence.value()
        );
        // 时间兼容只在「支持证据都带观测时间」时为真（夹具带时间）。
        assert_eq!(bare.temporal_compatibility, 0.0);
        assert_eq!(with.temporal_compatibility, 1.0);
    }

    #[test]
    fn neutral_and_unrecorded_polarities_are_not_counted_as_support() {
        // §18.3「相关不是因果」+ R-75：注入一堆中性/未记录极性的证据不得抬分。
        use jpa_domain::finding::EvidencePolarity;
        let engine = RootCauseEngine::new();
        let inert: Vec<_> = ["n1", "n2", "n3"]
            .iter()
            .enumerate()
            .map(|(index, id)| {
                let mut item = crate::evidence::fixture_evidence(id);
                item.polarity = match index {
                    0 => EvidencePolarity::Neutral,
                    1 => EvidencePolarity::Contextual,
                    _ => EvidencePolarity::Unknown,
                };
                item
            })
            .collect();
        let with = engine.evaluate(&bare_hypothesis("H-1"), &inert).unwrap();
        let bare = engine.evaluate(&bare_hypothesis("H-1"), &[]).unwrap();
        assert!(with.supporting.is_empty() && with.contradicting.is_empty());
        assert_eq!(
            with.confidence.value(),
            bare.confidence.value(),
            "中性证据不得改变分数"
        );
    }

    #[test]
    fn the_same_evidence_is_never_counted_twice_across_lists() {
        // §7.6 同源不重复计数（装载面）：同一条反复注入只算一次。
        let engine = RootCauseEngine::new();
        let item = crate::evidence::fixture_evidence("e1");
        let once = engine
            .evaluate(&bare_hypothesis("H-1"), std::slice::from_ref(&item))
            .unwrap();
        let twice = engine
            .evaluate(&bare_hypothesis("H-1"), &[item.clone(), item])
            .unwrap();
        assert_eq!(once.supporting, twice.supporting);
        assert_eq!(once.confidence.value(), twice.confidence.value());
    }

    #[test]
    fn the_conclude_trait_form_cannot_reach_a_status_needing_hypotheses() {
        // **D-276** 的反面钉住：§22.2 字面签名没有假设入参，只能出 UNDETERMINED。
        let engine = RootCauseEngine::new();
        let context = context_fixture();
        let session = engine
            .create_session(&context, Timestamp::from_unix_millis(0))
            .unwrap();
        let hypothesis = bare_hypothesis("H-1");
        let assessment = engine
            .evaluate(
                &hypothesis,
                &[
                    crate::evidence::fixture_evidence("e1"),
                    crate::evidence::fixture_evidence("e2"),
                ],
            )
            .unwrap();
        let via_trait = engine
            .conclude(&session, std::slice::from_ref(&assessment), &[])
            .unwrap();
        assert_eq!(via_trait.status, ConclusionStatus::Undetermined);

        let mut loaded = hypothesis;
        crate::evidence::attach(&mut loaded, &[crate::evidence::fixture_evidence("e1")]);
        let via_inherent = engine
            .conclude_with(
                &session,
                std::slice::from_ref(&assessment),
                std::slice::from_ref(&loaded),
                &[],
                &[],
                crate::conclusion::ConfirmationGate::default(),
                crate::symptom_sniffer::SymptomSource::Declared,
            )
            .unwrap();
        assert!(
            via_inherent.status != ConclusionStatus::Undetermined,
            "假设带上证据后必须离开 UNDETERMINED，实际：{}",
            via_inherent.status.label()
        );
    }

    #[test]
    fn the_confirmation_gate_decides_whether_strongly_supported_is_reachable() {
        // §16.5 三条跨模块判据没过时，两项高质量直接证据也只能停在 POSSIBLE。
        let engine = RootCauseEngine::new();
        let context = context_fixture();
        let session = engine
            .create_session(&context, Timestamp::from_unix_millis(0))
            .unwrap();
        let injected = vec![
            crate::evidence::fixture_evidence("e1"),
            crate::evidence::fixture_evidence("e2"),
        ];
        let mut hypothesis = bare_hypothesis("H-1");
        crate::evidence::attach(&mut hypothesis, &injected);
        let assessment = engine.evaluate(&hypothesis, &injected).unwrap();
        let assessments = [assessment];

        let capped = engine
            .conclude_with(
                &session,
                &assessments,
                &[hypothesis.clone()],
                &[],
                &[],
                crate::conclusion::ConfirmationGate::default(),
                crate::symptom_sniffer::SymptomSource::Declared,
            )
            .unwrap();
        let released = engine
            .conclude_with(
                &session,
                &assessments,
                &[hypothesis.clone()],
                &[],
                &[],
                crate::conclusion::ConfirmationGate {
                    temporal_is_compatible: true,
                    target_identity_matches: true,
                    competitors_are_assessed: true,
                },
                crate::symptom_sniffer::SymptomSource::Declared,
            )
            .unwrap();
        // **M2 护栏必须在 API 边界也生效**：闸门全过但症状是嗅探来的，仍不得过 POSSIBLE。
        // 只测 `ConclusionBuilder` 而不在这里测一笔，就留给「调错了 `conclude_with` 入参」
        // 一个无声的出口。
        let sniffed = engine
            .conclude_with(
                &session,
                &assessments,
                &[hypothesis],
                &[],
                &[],
                crate::conclusion::ConfirmationGate {
                    temporal_is_compatible: true,
                    target_identity_matches: true,
                    competitors_are_assessed: true,
                },
                crate::symptom_sniffer::SymptomSource::Sniffed,
            )
            .unwrap();
        assert!(
            sniffed.status >= ConclusionStatus::Possible,
            "嗅探症状不得高于 POSSIBLE，实际：{}",
            sniffed.status.label()
        );
        // 上限序「越大越弱」（见 `the_conclusion_lexicon_has_exactly_one_source`），
        // 因此降档 = 序号变大。
        assert!(
            sniffed.status > released.status,
            "同一假设只换症状来源必须看到降档：{} vs {}",
            sniffed.status.label(),
            released.status.label()
        );
        assert_eq!(capped.status, ConclusionStatus::Possible, "缺判据必须压档");
        assert!(
            released.status < capped.status,
            "闸门全过必须比默认档更强：{} vs {}",
            released.status.label(),
            capped.status.label()
        );
        assert!(
            matches!(
                released.status,
                ConclusionStatus::StronglySupported | ConclusionStatus::Probable
            ),
            "两条 Observed 直接证据应进 PROBABLE 及以上，实际：{}",
            released.status.label()
        );
    }

    fn concluded_fixture() -> RootCauseConclusion {
        let context = context_fixture();
        let h = RootCauseHypothesis::new(
            "H-1",
            HypothesisFamily::Concurrency,
            "Lock Contention",
            "锁竞争导致排队",
            context.target.clone(),
            "锁竞争".to_string(),
            vec!["预期".to_string()],
            vec!["反驳".to_string()],
            "PASSIVE_OBSERVATION",
            HypothesisOrigin::Rule,
        )
        .expect("五条件齐备");
        let builder = ConclusionBuilder::new(
            RootCauseEngine::new()
                .create_session(&context, Timestamp::from_unix_millis(0))
                .unwrap(),
            context,
            Vec::new(),
            Vec::new(),
            vec![h],
            Vec::new(),
            Vec::new(),
            crate::conclusion::ConfirmationGate::default(),
            crate::symptom_sniffer::SymptomSource::Declared,
        );
        builder.build(Timestamp::from_unix_millis(2_000)).unwrap()
    }
}
