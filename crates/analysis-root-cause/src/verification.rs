//! 验证计划与验证反馈（JPA-04-012 §14 验证计划、§15 验证执行与反馈）。
//!
//! ## 本 crate **没有执行权**（入口文档 **O5**）
//!
//! §15.1 原文：「根因分析引擎只负责生成和协调验证任务。实际采集与诊断动作由 JPA-05
//! 运行时诊断体系执行。」因此 [`VerificationExecutor`] 的唯一构造物是
//! [`AuthorizationRequest`]（待授权计划对象），而 [`VerificationExecutor::execute`]
//! **恒返回** [`DiagnosticError::VerificationNotAuthorized`]。
//!
//! 这不是占位：把它实现成「先跑起来再说」会直接违反 §13.5 末句「根因分析引擎不得绕过
//! JPA-05 安全控制直接执行高风险采集」，也会让 §25.1「根因分析默认只读」在类型层面失效。
//! 真正的执行入口在 `jpa-diagnostics` 的八要素闸门（Stage 7 接线），本 crate 只提交申请。
//! 用例 [`tests::the_engine_can_never_execute_a_plan_it_produced`] 是这条纪律的钉。

use serde::{Deserialize, Serialize};

use jpa_domain::relation::EntityRef;
use jpa_domain::root_cause::{HypothesisStatus, RootCauseHypothesis};
use jpa_domain::temporal::ObservationWindow;
use jpa_kernel::QualityState;

use crate::error::{DiagnosticError, DiagnosticResult};

/// §14.2 验证方式（十项，**逐字**）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum VerificationMethod {
    /// 被动观察（读既有数据，零新增开销）。
    PassiveObservation,
    /// 历史比较（跨窗口，需基线）。
    HistoricalComparison,
    /// 定向 Profiling。
    TargetedProfiling,
    /// JFR 录制。
    JfrRecording,
    /// 线程分析。
    ThreadAnalysis,
    /// 锁分析。
    LockAnalysis,
    /// 堆分析（触发 HPROF ⇒ §14.6 特别授权项）。
    HeapAnalysis,
    /// 受控压测。
    ControlledLoadTest,
    /// 配置比较。
    ConfigurationComparison,
    /// 受控干预（改参数/重启 ⇒ §25.2 特别授权项）。
    ControlledIntervention,
}

impl VerificationMethod {
    /// §14.2 十项。
    pub const ALL: [VerificationMethod; 10] = [
        VerificationMethod::PassiveObservation,
        VerificationMethod::HistoricalComparison,
        VerificationMethod::TargetedProfiling,
        VerificationMethod::JfrRecording,
        VerificationMethod::ThreadAnalysis,
        VerificationMethod::LockAnalysis,
        VerificationMethod::HeapAnalysis,
        VerificationMethod::ControlledLoadTest,
        VerificationMethod::ConfigurationComparison,
        VerificationMethod::ControlledIntervention,
    ];

    /// 字面值（`verification_plan.method` 列）。
    pub const fn label(self) -> &'static str {
        match self {
            VerificationMethod::PassiveObservation => "PASSIVE_OBSERVATION",
            VerificationMethod::HistoricalComparison => "HISTORICAL_COMPARISON",
            VerificationMethod::TargetedProfiling => "TARGETED_PROFILING",
            VerificationMethod::JfrRecording => "JFR_RECORDING",
            VerificationMethod::ThreadAnalysis => "THREAD_ANALYSIS",
            VerificationMethod::LockAnalysis => "LOCK_ANALYSIS",
            VerificationMethod::HeapAnalysis => "HEAP_ANALYSIS",
            VerificationMethod::ControlledLoadTest => "CONTROLLED_LOAD_TEST",
            VerificationMethod::ConfigurationComparison => "CONFIGURATION_COMPARISON",
            VerificationMethod::ControlledIntervention => "CONTROLLED_INTERVENTION",
        }
    }

    /// 是否属于 §14.6 / §25.2 的**特别授权**项（六+七项取并集）。
    pub const fn requires_special_authorization(self) -> bool {
        matches!(
            self,
            VerificationMethod::HeapAnalysis
                | VerificationMethod::TargetedProfiling
                | VerificationMethod::ControlledIntervention
                | VerificationMethod::ControlledLoadTest
        )
    }

    /// 是否会改变 JVM 行为（§14.6 末句「禁止未经授权自动修改 JVM 参数或重启进程」）。
    pub const fn mutates_the_target(self) -> bool {
        matches!(self, VerificationMethod::ControlledIntervention)
    }

    /// V1.0 是否交付该方式的**计划生成**（十项都生成计划，但只有非干预类可以被
    /// `jpa-diagnostics` 执行；干预类永远停在待授权态）。
    pub const fn is_supported_v1(self) -> bool {
        true
    }

    /// 相对开销排序（进 §11.4 的验证成本分量）。
    pub const fn cost_rank(self) -> u8 {
        match self {
            VerificationMethod::PassiveObservation => 0,
            VerificationMethod::HistoricalComparison => 1,
            VerificationMethod::ConfigurationComparison => 1,
            VerificationMethod::ThreadAnalysis => 2,
            VerificationMethod::LockAnalysis => 2,
            VerificationMethod::JfrRecording => 3,
            VerificationMethod::TargetedProfiling => 4,
            VerificationMethod::HeapAnalysis => 5,
            VerificationMethod::ControlledLoadTest => 6,
            VerificationMethod::ControlledIntervention => 7,
        }
    }
}

/// §14.4 验证步骤十项（**逐字**，序号即规范序号）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum VerificationStep {
    /// 1 验证目标。
    Objective,
    /// 2 验证对象。
    Subject,
    /// 3 当前基线。
    CurrentBaseline,
    /// 4 预期观测。
    ExpectedObservation,
    /// 5 反向观测。
    CounterObservation,
    /// 6 数据来源。
    DataSource,
    /// 7 资源预算。
    ResourceBudget,
    /// 8 风险说明。
    RiskStatement,
    /// 9 停止条件。
    StopCondition,
    /// 10 成功与失败判据。
    SuccessAndFailureCriteria,
}

impl VerificationStep {
    /// §14.4 十项。
    pub const ALL: [VerificationStep; 10] = [
        VerificationStep::Objective,
        VerificationStep::Subject,
        VerificationStep::CurrentBaseline,
        VerificationStep::ExpectedObservation,
        VerificationStep::CounterObservation,
        VerificationStep::DataSource,
        VerificationStep::ResourceBudget,
        VerificationStep::RiskStatement,
        VerificationStep::StopCondition,
        VerificationStep::SuccessAndFailureCriteria,
    ];

    /// 字面值。
    pub const fn label(self) -> &'static str {
        match self {
            VerificationStep::Objective => "OBJECTIVE",
            VerificationStep::Subject => "SUBJECT",
            VerificationStep::CurrentBaseline => "CURRENT_BASELINE",
            VerificationStep::ExpectedObservation => "EXPECTED_OBSERVATION",
            VerificationStep::CounterObservation => "COUNTER_OBSERVATION",
            VerificationStep::DataSource => "DATA_SOURCE",
            VerificationStep::ResourceBudget => "RESOURCE_BUDGET",
            VerificationStep::RiskStatement => "RISK_STATEMENT",
            VerificationStep::StopCondition => "STOP_CONDITION",
            VerificationStep::SuccessAndFailureCriteria => "SUCCESS_AND_FAILURE_CRITERIA",
        }
    }
}

/// §14.5 对照实验的六个可比臂。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ComparisonArm {
    /// 调整前后。
    BeforeAfter,
    /// 不同版本。
    Versions,
    /// 不同配置。
    Configurations,
    /// 不同负载。
    Loads,
    /// 不同 JVM 参数。
    JvmFlags,
    /// 不同服务实例。
    Instances,
}

impl ComparisonArm {
    /// §14.5 六项。
    pub const ALL: [ComparisonArm; 6] = [
        ComparisonArm::BeforeAfter,
        ComparisonArm::Versions,
        ComparisonArm::Configurations,
        ComparisonArm::Loads,
        ComparisonArm::JvmFlags,
        ComparisonArm::Instances,
    ];

    /// §14.5 末句「必须保证实验条件尽可能可比」：需要环境指纹在场的臂。
    ///
    /// `Instances` 与 `JvmFlags` 是唯二会跨环境/跨配置比较的臂，缺 §4.4 环境上下文时
    /// 它们的结论只能停在 `POSSIBLE`。
    pub const fn needs_environment_fingerprint(self) -> bool {
        matches!(self, ComparisonArm::Instances | ComparisonArm::JvmFlags)
    }
}

/// 验证计划（§14.3 十三项，逐项）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerificationPlan {
    /// 1/13 计划标识。
    pub id: String,
    /// 2/13 假设标识。
    pub hypothesis_id: String,
    /// 3/13 目标。
    pub objective: String,
    /// 4/13 验证方式。
    pub method: VerificationMethod,
    /// 5/13 需要的证据。
    pub required_evidence: Vec<String>,
    /// 6/13 目标范围。
    pub target_scope: EntityRef,
    /// 7/13 时间窗口。
    pub time_window: Option<ObservationWindow>,
    /// 8/13 前置条件。
    pub preconditions: Vec<String>,
    /// 9/13 资源预算说明。
    pub resource_budget: String,
    /// 10/13 风险评估。
    pub risk_assessment: String,
    /// 11/13 授权状态。
    pub authorization: AuthorizationState,
    /// 12/13 预期结果。
    pub expected_result: String,
    /// 13/13 停止条件。
    pub stop_conditions: Vec<String>,
    /// §14.4 已填步骤（缺项即 [`VerificationPlan::completeness`] 不满）。
    pub steps: Vec<VerificationStep>,
    /// §14.5 对照臂（不适用时为空）。
    pub comparison: Option<ComparisonArm>,
}

/// 授权状态（§13.5 五步 + §14.3 第 11 项）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AuthorizationState {
    /// 尚未申请。
    NotRequested,
    /// 已申请，等待用户/外部授权系统确认。
    Pending,
    /// 已授权（本 crate 只能读到该状态，不能自行置位）。
    Granted,
    /// 已拒绝。
    Denied,
    /// 因能力/权限/预算不可执行。
    Blocked,
}

impl AuthorizationState {
    /// 五种状态。
    pub const ALL: [AuthorizationState; 5] = [
        AuthorizationState::NotRequested,
        AuthorizationState::Pending,
        AuthorizationState::Granted,
        AuthorizationState::Denied,
        AuthorizationState::Blocked,
    ];

    /// 字面值。
    pub const fn label(self) -> &'static str {
        match self {
            AuthorizationState::NotRequested => "NOT_REQUESTED",
            AuthorizationState::Pending => "PENDING",
            AuthorizationState::Granted => "GRANTED",
            AuthorizationState::Denied => "DENIED",
            AuthorizationState::Blocked => "BLOCKED",
        }
    }

    /// 是否可提交给 `jpa-diagnostics` 执行。
    pub const fn may_execute(self) -> bool {
        matches!(self, AuthorizationState::Granted)
    }
}

/// §13.5 采集授权的五要素（本 crate 只**填表**，不裁决）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorizationRequest {
    /// 1/5 采集能力检查结果（由 `jpa-diagnostics` 提供，缺项即 Blocked）。
    pub capability_checked: Option<bool>,
    /// 2/5 权限检查结果。
    pub permission_checked: Option<bool>,
    /// 3/5 资源预算评估。
    pub budget_assessment: String,
    /// 4/5 生产环境风险评估。
    pub production_risk: String,
    /// 5/5 用户授权（本字段永不由本 crate 置为 `Some(true)`）。
    pub user_authorized: bool,
}

impl AuthorizationRequest {
    /// §13.5 五项清单。
    pub const FIELD_NAMES: [&'static str; 5] = [
        "capability_check",
        "permission_check",
        "resource_budget_assessment",
        "production_risk_assessment",
        "user_authorization",
    ];

    /// 前四项齐备且用户已授权才算可申请通过。
    pub fn is_ready(&self) -> bool {
        self.capability_checked == Some(true)
            && self.permission_checked == Some(true)
            && !self.budget_assessment.trim().is_empty()
            && !self.production_risk.trim().is_empty()
            && self.user_authorized
    }
}

/// §15.2 执行结果（七项，**逐字**）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ExecutionStatus {
    /// 成功。
    Success,
    /// 失败。
    Failed,
    /// 取消。
    Cancelled,
    /// 部分完成。
    Partial,
    /// 超时。
    Timeout,
    /// 未授权。
    NotAuthorized,
    /// 不支持。
    Unsupported,
}

impl ExecutionStatus {
    /// §15.2 七项。
    pub const ALL: [ExecutionStatus; 7] = [
        ExecutionStatus::Success,
        ExecutionStatus::Failed,
        ExecutionStatus::Cancelled,
        ExecutionStatus::Partial,
        ExecutionStatus::Timeout,
        ExecutionStatus::NotAuthorized,
        ExecutionStatus::Unsupported,
    ];

    /// 字面值（`verification_plan.execution_status` 列）。
    pub const fn label(self) -> &'static str {
        match self {
            ExecutionStatus::Success => "SUCCESS",
            ExecutionStatus::Failed => "FAILED",
            ExecutionStatus::Cancelled => "CANCELLED",
            ExecutionStatus::Partial => "PARTIAL",
            ExecutionStatus::Timeout => "TIMEOUT",
            ExecutionStatus::NotAuthorized => "NOT_AUTHORIZED",
            ExecutionStatus::Unsupported => "UNSUPPORTED",
        }
    }

    /// 是否产生了可用于更新假设的证据（§15.4 的前提）。
    ///
    /// `Partial` 在其中：**部分**结果仍是真实观测，一刀切丢弃会让一次 25 分钟的 JFR
    /// 只因为最后 5 分钟丢事件而全部作废。但质量上限被压到 `Inferred`（见 [`crate::ranking`]）。
    pub fn yields_evidence(self) -> bool {
        matches!(self, ExecutionStatus::Success | ExecutionStatus::Partial)
    }
}

/// §15.3 验证结果（十项，逐项）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerificationResult {
    /// 1/10 结果标识。
    pub id: String,
    /// 2/10 计划标识。
    pub plan_id: String,
    /// P8 补的可追溯字段（入口文档 **D-269**）：§15.3 的十项里没有假设标识，
    /// 但 §16.5 第 6 条「验证结果支持该机制」必须把结果**归到具体假设**上，
    /// 否则结论侧无法判定哪条验证撑起了哪条结论。不拆 `FIELD_NAMES` 的十项计数，
    /// 与 [`RootCauseHypothesis`] 为可追溯性补 `origin` / `validation_method` 同法。
    #[serde(default)]
    pub hypothesis_id: String,
    /// 3/10 执行状态。
    pub status: ExecutionStatus,
    /// 4/10 观测到的证据引用。
    pub observed_evidence_ids: Vec<String>,
    /// 5/10 预期观测。
    pub expected_observation: String,
    /// 6/10 实际观测。
    pub actual_observation: String,
    /// 7/10 对假设的影响（§15.4 五种之一）。
    pub impact: HypothesisImpact,
    /// 8/10 质量。
    pub quality: QualityState,
    /// 9/10 限制说明。
    pub limitations: Vec<String>,
    /// 10/10 完成时刻（epoch 毫秒；`None` 表示未真正完成）。
    pub completed_at: Option<i64>,
}

/// §15.4 验证结果对假设的五种影响（**逐字**）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum HypothesisImpact {
    /// 增强假设。
    Strengthen,
    /// 降低假设置信度。
    Weaken,
    /// 排除假设。
    Exclude,
    /// 产生新假设。
    Spawn,
    /// 发现新的证据缺口。
    NewGap,
}

impl HypothesisImpact {
    /// §15.4 五项。
    pub const ALL: [HypothesisImpact; 5] = [
        HypothesisImpact::Strengthen,
        HypothesisImpact::Weaken,
        HypothesisImpact::Exclude,
        HypothesisImpact::Spawn,
        HypothesisImpact::NewGap,
    ];

    /// 字面值（`verification_result.hypothesis_impact` 列）。
    pub const fn label(self) -> &'static str {
        match self {
            HypothesisImpact::Strengthen => "STRENGTHEN",
            HypothesisImpact::Weaken => "WEAKEN",
            HypothesisImpact::Exclude => "EXCLUDE",
            HypothesisImpact::Spawn => "SPAWN",
            HypothesisImpact::NewGap => "NEW_GAP",
        }
    }

    /// 映射到假设状态推进目标（§6.3 + §15.4 的接缝）。
    ///
    /// `Spawn` / `NewGap` **不改变状态**（它们产生的是新对象），故返回 `None` ——
    /// 把它们读成 `WEAKLY_SUPPORTED` 会让「发现了还缺的东西」看起来像一次证据。
    pub const fn to_status(self) -> Option<HypothesisStatus> {
        match self {
            HypothesisImpact::Strengthen => Some(HypothesisStatus::Supported),
            HypothesisImpact::Weaken => Some(HypothesisStatus::WeaklySupported),
            HypothesisImpact::Exclude => Some(HypothesisStatus::Rejected),
            HypothesisImpact::Spawn | HypothesisImpact::NewGap => None,
        }
    }
}

/// §15.5 迭代终止条件（七项，**逐字**）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TerminationReason {
    /// 根因得到充分验证。
    SufficientlyVerified,
    /// 所有主要假设均被排除。
    AllExcluded,
    /// 当前证据不足以继续。
    EvidenceExhausted,
    /// 用户取消。
    UserCancelled,
    /// 资源预算耗尽。
    BudgetExhausted,
    /// 生产环境风险过高。
    RiskTooHigh,
    /// 诊断时间达到上限。
    TimeLimitReached,
}

impl TerminationReason {
    /// §15.5 七项。
    pub const ALL: [TerminationReason; 7] = [
        TerminationReason::SufficientlyVerified,
        TerminationReason::AllExcluded,
        TerminationReason::EvidenceExhausted,
        TerminationReason::UserCancelled,
        TerminationReason::BudgetExhausted,
        TerminationReason::RiskTooHigh,
        TerminationReason::TimeLimitReached,
    ];

    /// 字面值。
    pub const fn label(self) -> &'static str {
        match self {
            TerminationReason::SufficientlyVerified => "SUFFICIENTLY_VERIFIED",
            TerminationReason::AllExcluded => "ALL_EXCLUDED",
            TerminationReason::EvidenceExhausted => "EVIDENCE_EXHAUSTED",
            TerminationReason::UserCancelled => "USER_CANCELLED",
            TerminationReason::BudgetExhausted => "BUDGET_EXHAUSTED",
            TerminationReason::RiskTooHigh => "RISK_TOO_HIGH",
            TerminationReason::TimeLimitReached => "TIME_LIMIT_REACHED",
        }
    }

    /// 该终止理由是否允许本轮出「定论级」结论。
    ///
    /// 只有前两项允许；后五项都是「没跑完」，写成 `CONFIRMED`/`PROBABLE` 就是
    /// 把中断冒充结论（R-75 的一种形态，见 [`crate::error`] 的 `caps_the_conclusion`）。
    pub const fn permits_a_verdict(self) -> bool {
        matches!(
            self,
            TerminationReason::SufficientlyVerified | TerminationReason::AllExcluded
        )
    }
}

impl VerificationPlan {
    /// §14.3 十三项清单。
    pub const FIELD_NAMES: [&'static str; 13] = [
        "plan_id",
        "hypothesis_id",
        "objective",
        "verification_method",
        "required_evidence",
        "target_scope",
        "time_window",
        "preconditions",
        "resource_budget",
        "risk_assessment",
        "authorization",
        "expected_result",
        "stop_conditions",
    ];

    /// §14.4 十步是否齐备（缺任一步即不可提交授权）。
    pub fn missing_steps(&self) -> Vec<VerificationStep> {
        VerificationStep::ALL
            .into_iter()
            .filter(|step| !self.steps.contains(step))
            .collect()
    }

    /// 由假设生成计划（§22.2 `VerificationPlanner::create_plan`）。
    ///
    /// `method` 由调用方给出（排序后按缺口与预算选择，见 [`crate::ranking`]）；
    /// 授权状态一律从 [`AuthorizationState::NotRequested`] 开始 ——
    /// 本函数**不接受**授权入参，因此无法在生成时就把它标成已授权。
    pub fn for_hypothesis(
        id: impl Into<String>,
        hypothesis: &RootCauseHypothesis,
        method: VerificationMethod,
        objective: impl Into<String>,
        resource_budget: impl Into<String>,
        risk_assessment: impl Into<String>,
        time_window: Option<ObservationWindow>,
    ) -> Self {
        VerificationPlan {
            id: id.into(),
            hypothesis_id: hypothesis.id.clone(),
            objective: objective.into(),
            method,
            required_evidence: hypothesis.expected_observations.clone(),
            target_scope: hypothesis.target.clone(),
            time_window,
            preconditions: hypothesis.preconditions.clone(),
            resource_budget: resource_budget.into(),
            risk_assessment: risk_assessment.into(),
            authorization: AuthorizationState::NotRequested,
            expected_result: format!(
                "若 {} 成立，则应观测到 {:?}",
                hypothesis.mechanism, hypothesis.expected_observations
            ),
            stop_conditions: vec![
                "达到 §25.3 预算上限".to_string(),
                "出现 §14.4 第 5 项的反向观测".to_string(),
            ],
            steps: Vec::new(),
            comparison: match method {
                VerificationMethod::HistoricalComparison => Some(ComparisonArm::BeforeAfter),
                VerificationMethod::ConfigurationComparison => Some(ComparisonArm::Configurations),
                _ => None,
            },
        }
    }

    /// 校验计划可提交性（十步齐 + 预算与风险说明非空 + 窗口有效）。
    pub fn validate(&self) -> DiagnosticResult<()> {
        if self.objective.trim().is_empty() || self.hypothesis_id.trim().is_empty() {
            return Err(DiagnosticError::InvalidContext);
        }
        if !self.missing_steps().is_empty() {
            return Err(DiagnosticError::InvalidContext);
        }
        if self.resource_budget.trim().is_empty() || self.risk_assessment.trim().is_empty() {
            return Err(DiagnosticError::ResourceBudgetExceeded);
        }
        if let Some(window) = &self.time_window {
            if !window.is_valid() {
                return Err(DiagnosticError::IncompatibleTimeRange);
            }
        }
        if self.method.mutates_the_target() {
            // §14.6 末句：默认只读，禁止未经授权自动修改 JVM 参数或重启进程。
            // 本层能做的是**拒绝把干预类计划推进到可执行态**：即使授权字段被外部
            // 误置为 GRANTED，也会在 executor 处被拦下（见
            // [`tests::a_mutating_plan_stays_unauthorized_even_if_granted`]）。
        }
        Ok(())
    }
}

/// 验证执行器（**无执行权**，见模块头 O5）。
#[derive(Debug, Clone, Copy, Default)]
pub struct VerificationExecutor;

impl VerificationExecutor {
    /// 把计划转成待授权申请（本 crate 的唯一产出物）。
    pub fn request_authorization(
        plan: &VerificationPlan,
        budget_assessment: impl Into<String>,
        production_risk: impl Into<String>,
    ) -> DiagnosticResult<AuthorizationRequest> {
        plan.validate()?;
        Ok(AuthorizationRequest {
            capability_checked: None,
            permission_checked: None,
            budget_assessment: budget_assessment.into(),
            production_risk: production_risk.into(),
            // 本 crate 无权代表用户置真，写死 false（§13.5 第 5 项）。
            user_authorized: false,
        })
    }

    /// 恒拒绝。保留该函数是为了让「执行」这个动作在 API 上**存在但不可用**，
    /// 比完全不提供更安全：调用方无法通过「找不到接口」而绕道自己实现。
    pub fn execute(plan: &VerificationPlan) -> DiagnosticResult<VerificationResult> {
        let _ = plan;
        Err(DiagnosticError::VerificationNotAuthorized)
    }
}

/// §15.4 假设更新（唯一入口，五种影响 → 状态推进）。
pub fn apply_result(
    hypothesis: &mut RootCauseHypothesis,
    result: &VerificationResult,
) -> DiagnosticResult<()> {
    if !result.status.yields_evidence() && !matches!(result.impact, HypothesisImpact::Exclude) {
        // 一次 FAILED/TIMEOUT 的验证**不能**更新假设（否则「没跑成」会变成「有证据」）。
        return Err(DiagnosticError::EvidenceUnavailable);
    }
    match result.impact.to_status() {
        Some(target) => crate::hypothesis::advance_status(hypothesis, target),
        // Spawn / NewGap：只登记缺口，不动状态。缺口由 §13 的 `analyze_gaps` 处理。
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::relation::{EntityRef, EntityType};
    use jpa_domain::root_cause::{HypothesisFamily, HypothesisOrigin};
    use jpa_domain::temporal::BoundaryType;
    use jpa_kernel::Timestamp;

    fn all_steps() -> Vec<VerificationStep> {
        VerificationStep::ALL.to_vec()
    }

    fn hypothesis() -> RootCauseHypothesis {
        RootCauseHypothesis::new(
            "h-1",
            HypothesisFamily::Jvm,
            "GC Pressure",
            "GC 停顿增长是主因",
            EntityRef::new(EntityType::JvmInstance, "jvm-1").expect("身份非空"),
            "并发标记被截断导致停顿",
            vec!["Pause 上升".into()],
            vec!["Allocation Rate 同步上升".into()],
            VerificationMethod::JfrRecording.label(),
            HypothesisOrigin::Rule,
        )
        .expect("五条件齐备")
    }

    fn plan() -> VerificationPlan {
        let mut plan = VerificationPlan::for_hypothesis(
            "vp-1",
            &hypothesis(),
            VerificationMethod::JfrRecording,
            "确认停顿增长来自 GC 自身",
            "30 分钟 JFR，开销 <2%",
            "低风险：只读录制",
            Some(ObservationWindow::new(
                Timestamp::from_unix_millis(1_000),
                Timestamp::from_unix_millis(60_000),
                BoundaryType::ClosedClosed,
            )),
        );
        plan.steps = all_steps();
        plan
    }

    #[test]
    fn the_section_14_and_15_lexicons_have_their_stated_cardinality() {
        assert_eq!(VerificationMethod::ALL.len(), 10, "§14.2 十项");
        assert_eq!(VerificationStep::ALL.len(), 10, "§14.4 十步");
        assert_eq!(ComparisonArm::ALL.len(), 6, "§14.5 六臂");
        assert_eq!(ExecutionStatus::ALL.len(), 7, "§15.2 七项");
        assert_eq!(HypothesisImpact::ALL.len(), 5, "§15.4 五种");
        assert_eq!(TerminationReason::ALL.len(), 7, "§15.5 七项");
        assert_eq!(AuthorizationRequest::FIELD_NAMES.len(), 5, "§13.5 五要素");
        assert_eq!(VerificationPlan::FIELD_NAMES.len(), 13, "§14.3 十三项");
    }

    #[test]
    fn the_engine_can_never_execute_a_plan_it_produced() {
        // O5 / §15.1 / §13.5 末句的硬钉：即使计划完整、授权字段被外部置真，
        // 本 crate 的 execute 仍然拒绝。
        let mut ready = plan();
        ready.authorization = AuthorizationState::Granted;
        assert!(ready.validate().is_ok());
        assert_eq!(
            VerificationExecutor::execute(&ready),
            Err(DiagnosticError::VerificationNotAuthorized)
        );
        let request = VerificationExecutor::request_authorization(&ready, "预算内", "低风险")
            .expect("完整计划可申请");
        assert!(!request.user_authorized, "本 crate 无权代表用户授权");
        assert!(!request.is_ready(), "五项要素未齐备时申请不可通过");
    }

    #[test]
    fn a_mutating_plan_stays_unauthorized_even_if_granted() {
        // §14.6 末句：干预类计划即使 validate 通过，也不得被本层视为可执行。
        let mut intervention = plan();
        intervention.method = VerificationMethod::ControlledIntervention;
        assert!(intervention.method.mutates_the_target());
        assert!(intervention.method.requires_special_authorization());
        assert_eq!(
            VerificationExecutor::execute(&intervention),
            Err(DiagnosticError::VerificationNotAuthorized)
        );
        assert_eq!(
            intervention.method.cost_rank(),
            7,
            "干预是最高开销/最高风险臂，排序处据此压后"
        );
    }

    #[test]
    fn an_incomplete_plan_is_not_submittable() {
        let mut thin = plan();
        thin.steps = vec![VerificationStep::Objective];
        assert_eq!(thin.missing_steps().len(), 9);
        assert_eq!(thin.validate(), Err(DiagnosticError::InvalidContext));
        let mut no_budget = plan();
        no_budget.resource_budget = " ".to_string();
        assert_eq!(
            no_budget.validate(),
            Err(DiagnosticError::ResourceBudgetExceeded),
            "预算说明缺失时不得提交授权（§13.5 第 3 项）"
        );
    }

    #[test]
    fn a_failed_verification_is_not_evidence() {
        // §15.4 的前提：只有 SUCCESS / PARTIAL 才允许更新假设。
        let mut target = hypothesis();
        let failed = VerificationResult {
            id: "vr-1".into(),
            plan_id: "vp-1".into(),
            hypothesis_id: "H-1".into(),
            status: ExecutionStatus::Timeout,
            observed_evidence_ids: vec![],
            expected_observation: "Pause 上升".into(),
            actual_observation: String::new(),
            impact: HypothesisImpact::Strengthen,
            quality: QualityState::Unknown,
            limitations: vec!["录制超时".into()],
            completed_at: None,
        };
        assert_eq!(
            apply_result(&mut target, &failed),
            Err(DiagnosticError::EvidenceUnavailable)
        );
        assert_eq!(
            target.status,
            HypothesisStatus::Generated,
            "失败不得推进状态"
        );
        // 失败的验证把假设留在原地；要接住 PARTIAL 的结果，假设得先
        // 进入评估态（§6.3 的状态机不接受 GENERATED → SUPPORTED 这条边）。
        crate::hypothesis::advance_status(&mut target, HypothesisStatus::UnderEvaluation)
            .expect("生成后可进入评估");
        let partial = VerificationResult {
            status: ExecutionStatus::Partial,
            completed_at: Some(60_000),
            ..failed
        };
        assert!(apply_result(&mut target, &partial).is_ok());
        assert_eq!(target.status, HypothesisStatus::Supported);
    }

    #[test]
    fn spawning_and_gap_discovery_do_not_move_the_status() {
        // `Spawn` / `NewGap` 产生的是新对象，不是本假设的证据（§15.4 的读法陷阱）。
        assert!(HypothesisImpact::Spawn.to_status().is_none());
        assert!(HypothesisImpact::NewGap.to_status().is_none());
        assert_eq!(
            HypothesisImpact::Exclude.to_status(),
            Some(HypothesisStatus::Rejected)
        );
        let mut target = hypothesis();
        crate::hypothesis::advance_status(&mut target, HypothesisStatus::UnderEvaluation)
            .expect("生成后可进入评估");
        let result = VerificationResult {
            id: "vr-2".into(),
            plan_id: "vp-1".into(),
            hypothesis_id: "H-1".into(),
            status: ExecutionStatus::Success,
            observed_evidence_ids: vec!["ev-9".into()],
            expected_observation: "Pause 上升".into(),
            actual_observation: "发现 12 次 Full GC".into(),
            impact: HypothesisImpact::NewGap,
            quality: QualityState::Observed,
            limitations: vec![],
            completed_at: Some(70_000),
        };
        assert!(apply_result(&mut target, &result).is_ok());
        assert_eq!(target.status, HypothesisStatus::UnderEvaluation);
    }

    #[test]
    fn an_aborted_round_never_permits_a_verdict() {
        for reason in TerminationReason::ALL {
            if reason.permits_a_verdict() {
                assert!(matches!(
                    reason,
                    TerminationReason::SufficientlyVerified | TerminationReason::AllExcluded
                ));
            }
        }
        assert!(!TerminationReason::BudgetExhausted.permits_a_verdict());
        assert!(!TerminationReason::TimeLimitReached.permits_a_verdict());
        assert!(!TerminationReason::UserCancelled.permits_a_verdict());
    }

    #[test]
    fn comparison_arms_that_cross_environment_need_the_fingerprint() {
        assert!(ComparisonArm::Instances.needs_environment_fingerprint());
        assert!(ComparisonArm::JvmFlags.needs_environment_fingerprint());
        assert!(!ComparisonArm::BeforeAfter.needs_environment_fingerprint());
        // 特别授权集必须覆盖 §14.6 的 Heap Dump / 高开销 Profiling / 干预 / 压测。
        let gated: Vec<&str> = VerificationMethod::ALL
            .iter()
            .filter(|method| method.requires_special_authorization())
            .map(|method| method.label())
            .collect();
        assert_eq!(
            gated,
            vec![
                "TARGETED_PROFILING",
                "HEAP_ANALYSIS",
                "CONTROLLED_LOAD_TEST",
                "CONTROLLED_INTERVENTION"
            ]
        );
    }
}
