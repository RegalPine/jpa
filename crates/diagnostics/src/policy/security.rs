//! `policy::security` —— 生产安全八要素的**总闸**（`JPA-05-002 §19.1` 的
//! `policy/security.rs`；计划 §Stage 7 点名的 `safety.rs`，落位映射见偏差 **D-190**）。
//!
//! # 本文件只做一件事：把八根线接起来，并让每一根都能被单独判红
//!
//! `JPA-05-001 §4.8` 的八项要求（用户授权 / 权限验证 / 资源预算 / 影响评估 / 操作审计 /
//! 超时 / 取消 / 安全停止）在仓库里**全部已有实现**——问题是「已有」不等于「接上了」。
//! 一个诊断入口只调 `DefaultPolicy` 也照样能在评审材料里写成「具备生产安全控制」。
//! 因此本文件的判定标准不是「有没有这段逻辑」，而是：
//!
//! 1. 每一环都必须调用对应的现成件（[`super::authorization`] / [`crate::planning::budget`] /
//!    `domain::diagnostic::TargetImpact` / `audit::SecuredAuditLog` /
//!    [`crate::probe::TimeoutPolicy`] / [`CancellationRoute`] /
//!    `security::policy::{CircuitBreakerRules, EmergencyStopRules}`）；
//! 2. 输出的 [`GateReport`] **恒为八条**且顺序钉死（[`GATE_ORDER`]）——少接一环就
//!    **装配不出报告**（[`gate_report_of`] 直接判红），于是「凭『已有』二字略过」在
//!    类型上不可能静默发生；
//! 3. 每一环各有一条「故意违反必须判红」的反证用例（见文件末 `tests`）；
//! 4. `JPA-09-004 §17.5` 的**八项安全实验**一项一个端到端用例，落在
//!    `crates/diagnostics/tests/safety_experiments.rs`（清单见 [`SECURITY_EXPERIMENTS`]）。
//!    本文件的单测只回答「这一环接上线了吗」，那八个用例回答的是
//!    「一次真实调用从头走到尾，这一项会不会真的拦得住」——两者不可互替。
//!
//! # 判定顺序 ≠ 书写顺序
//!
//! 八项判定彼此独立地先算完（除影响评估要看授权结论），**审计落笔在最后**——否则
//! 「拒绝也留痕」会变成「留一半痕」：第 6/7/8 环的结论还没出来就把事件写死了。
//! [`GateReport`] 里仍然按 [`GATE_ORDER`] 排布，读者看到的顺序与 §4.8 一致。
//!
//! # 不复判、不改写
//!
//! 每一环的拒绝**保留原 `kind` / `exit_code`**（[`ElementOutcome::Refused`] 把两者一起存），
//! 因为 `security` 已经按 7/8/9 分好档（权限 / 缺审批 / 策略）。在本层重判一次就会
//! 出现「策略说 9、闸门报告说 7」这种两份真相（`JPA-07-009 §7.4` 的同步同源教训）。
//! 同一个原因可以同时挂在两个要素上（缺审批既让「用户授权」红也让「权限验证」红）：
//! 报告每一行回答的是「**这一环有没有接上线并给出结论**」，不是「这一环独家负责的错误」。
//!
//! # 未采到 ≠ 没超限
//!
//! [`TargetObservation`] 的 `None` 一律**不参与**熔断判定， [`CircuitVerdict::WithinThreshold`]
//! 用 `blind` 位披露「阈值设了但没观测值」。把它当成「已确认安全」就等于用缺失数据
//! 给高风险操作放行（`TargetImpact` 的 `Option` 语义同源）。

use std::sync::Arc;

use jpa_audit::{
    event::RiskRecord, event_from_decision, AuditAction, AuditEvent, AuditOutcome,
    CriticalOperation, EmergencyOutcome, SecuredAuditLog,
};
use jpa_collector_core::budget::OnlineBudget;
use jpa_domain::diagnostic::{
    AuditRef, AuthorizationRef, CancelReason, DiagnosticPlan, ImpactSeverity,
};
use jpa_kernel::{ErrorKind, ExitCode, JpaError, Timestamp};
use jpa_security::{
    ApprovalCheck, ApprovalScope, Authorization, Capability, CircuitBreakerRules, Decision,
    EmergencyStopRules, LayeredPolicyEngine, Policy, RiskLevel,
};

use super::authorization::{approval_gate, authorize, decide, policy_request_for, Subject};
use crate::planning::budget::{reconcile_with_global, require_bounded, require_bounded_sampling};
use crate::probe::{SamplingStrategy, TimeoutLayer, TimeoutPolicy};
use crate::{DiagnosticError, SafetyElement, TraceError};

/// §4.8 的要素数量（**不含**兜底 [`SafetyElement::Unknown`]）。
pub const GATED_ELEMENTS: usize = 8;

/// 闸门报告的书写顺序 = `SafetyElement` 的声明顺序 = 计划 §Stage 7 点名的接线顺序。
///
/// 钉成常量而不是「凑够八条就行」：报告要能被逐条对账，读者必须知道第 3 行就是预算。
pub const GATE_ORDER: [SafetyElement; GATED_ELEMENTS] = [
    SafetyElement::UserAuthorization,
    SafetyElement::PermissionCheck,
    SafetyElement::ResourceBudget,
    SafetyElement::ImpactAssessment,
    SafetyElement::OperationAudit,
    SafetyElement::Timeout,
    SafetyElement::Cancellation,
    SafetyElement::SafeStop,
];

/// `JPA-09-004 §17.5` 的八项安全实验 → 钉住它的**端到端用例名**。
///
/// 为什么这份表住在 `src` 而不是只写在测试文件里：追溯矩阵（`JPA-P0-003 §3.8`）
/// 与终审计都要按「八项逐条」对账，而一张只在测试注释里的表无法被 grep 到宽度。
/// 第二列由 `tests/safety_experiments.rs` 拿**自己的源码文本**逐条断言存在（偏差
/// **D-202**：Rust 无法在运行时枚举本二进制里的 `#[test]` 名，只能反过来 grep 文件；
/// 于是「用例被删了/改名了」会红，而不是让这张表悄悄变成假账）。
pub const SECURITY_EXPERIMENTS: [(&str, &str); 8] = [
    (
        "UNAUTHORIZED_REFUSED",
        "exp1_unauthorized_operation_is_refused_before_anything_is_submitted",
    ),
    (
        "OVER_BUDGET_REFUSED",
        "exp2_over_budget_operation_is_refused_by_the_gate",
    ),
    (
        "USER_CANCEL",
        "exp3_user_cancel_signals_without_claiming_already_stopped",
    ),
    (
        "TASK_TIMEOUT",
        "exp4_task_timeout_refuses_further_instructions",
    ),
    (
        "CONNECTION_LOST",
        "exp5_connection_loss_is_unilateral_and_disclosed",
    ),
    (
        "DISK_SHORTFALL",
        "exp6_disk_shortfall_is_measured_before_it_cancels_the_run",
    ),
    (
        "PROCESS_EXIT",
        "exp7_target_process_exit_is_read_as_target_gone",
    ),
    (
        "FAILURE_RECOVERY",
        "exp8_failed_load_recovers_only_against_a_live_target",
    ),
];

/// 单个要素的判定结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ElementOutcome {
    /// 接了线且判定通过
    Passed,
    /// 判红。`kind` / `code` 一律沿用被复用件的原始判定，本层不改写。
    Refused {
        /// 人读原因（进审计 detail）
        reason: String,
        /// 原错误类别
        kind: ErrorKind,
        /// 原退出码
        code: ExitCode,
    },
}

impl ElementOutcome {
    /// 是否通过。
    #[must_use]
    pub const fn is_passed(&self) -> bool {
        matches!(self, ElementOutcome::Passed)
    }

    /// 拒绝时的退出码；通过时 `None`。
    #[must_use]
    pub const fn exit_code(&self) -> Option<ExitCode> {
        match self {
            ElementOutcome::Passed => None,
            ElementOutcome::Refused { code, .. } => Some(*code),
        }
    }
}

/// 一条要素结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElementVerdict {
    /// 是哪一要素
    pub element: SafetyElement,
    /// 结论
    pub outcome: ElementOutcome,
}

impl ElementVerdict {
    /// 通过。
    #[must_use]
    pub fn passed(element: SafetyElement) -> Self {
        Self {
            element,
            outcome: ElementOutcome::Passed,
        }
    }

    /// 由既有拒绝构造（保留 kind / exit_code）。
    #[must_use]
    pub fn refused(element: SafetyElement, error: &JpaError) -> Self {
        Self {
            element,
            outcome: ElementOutcome::Refused {
                reason: error.summary().to_string(),
                kind: error.kind(),
                code: error.exit_code(),
            },
        }
    }

    /// 把一个 `Result` 折成结论（带值也行：结论只关心成败，值另存）。
    #[must_use]
    pub fn of<T>(element: SafetyElement, result: &Result<T, TraceError>) -> Self {
        match result {
            Ok(_) => Self::passed(element),
            Err(error) => Self::refused(element, error),
        }
    }

    /// 是否通过。
    #[must_use]
    pub const fn is_passed(&self) -> bool {
        self.outcome.is_passed()
    }

    /// 拒绝原因；通过时 `None`。
    #[must_use]
    pub fn reason(&self) -> Option<&str> {
        match &self.outcome {
            ElementOutcome::Passed => None,
            ElementOutcome::Refused { reason, .. } => Some(reason),
        }
    }

    /// 还原成共享错误（要素写进诊断字段，kind / exit_code 用存的原件）。
    #[must_use]
    pub fn to_error(&self) -> Option<TraceError> {
        let ElementOutcome::Refused { reason, kind, code } = &self.outcome else {
            return None;
        };
        Some(
            JpaError::with_kind(*kind, reason.clone())
                .with_exit_code(*code)
                .with_module("jpa-diagnostics")
                .with_diagnostic(crate::ELEMENT_DIAGNOSTIC_KEY, self.element.label())
                .with_operation("diagnostic.gate"),
        )
    }
}

/// 八要素闸门报告。
///
/// 只有 [`gate_report_of`] 能构造它——这是「少一环就装配不出来」的强制点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateReport {
    /// 恒 8 条，顺序恒等于 [`GATE_ORDER`]
    pub verdicts: Vec<ElementVerdict>,
    /// 审计落点（两条线：策略判定线 + 闸门结论线）
    pub audit: AuditRef,
    /// 授权引用（令牌摘要 / 审批标识 / 判定时策略版本）
    pub authorization: AuthorizationRef,
    /// 闸门结论线在审计链上的序号
    pub sequence: Option<u64>,
}

impl GateReport {
    /// 取某要素的结论。
    #[must_use]
    pub fn verdict(&self, element: SafetyElement) -> Option<&ElementVerdict> {
        self.verdicts.iter().find(|v| v.element == element)
    }

    /// 八条是否全过。
    #[must_use]
    pub fn is_admitted(&self) -> bool {
        self.verdicts.iter().all(ElementVerdict::is_passed)
    }

    /// 判红的要素（按书写顺序）。
    #[must_use]
    pub fn refusals(&self) -> Vec<SafetyElement> {
        self.verdicts
            .iter()
            .filter(|v| !v.is_passed())
            .map(|v| v.element)
            .collect()
    }

    /// 第一条拒绝。
    #[must_use]
    pub fn first_refusal(&self) -> Option<&ElementVerdict> {
        self.verdicts.iter().find(|v| !v.is_passed())
    }

    /// 八条是否真的齐备（结构性自检，正常情况下恒真）。
    #[must_use]
    pub fn covers_all_elements(&self) -> bool {
        self.verdicts.len() == GATED_ELEMENTS
            && self
                .verdicts
                .iter()
                .zip(GATE_ORDER)
                .all(|(v, e)| v.element == e)
    }

    /// 折成一个 `Result`：把第一条拒绝原样上抛。
    pub fn to_result(&self) -> Result<(), TraceError> {
        match self.first_refusal().and_then(ElementVerdict::to_error) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

/// 装配报告：**缺环、重环、错序、把兜底当要素**都在这里判红。
///
/// 计划原文「一个都不许凭『已有』二字略过」的落码点就是这一个函数——它让「忘接一环」
/// 从一次评审漏网变成一次运行期可见的失败（对应用例
/// `the_report_refuses_to_be_assembled_when_an_element_is_missing`）。
///
/// 装配失败产出的错误**故意**归到 [`SafetyElement::Unknown`]：它不是八要素任何一环
/// 的拒绝，而是「这一环没人负责」。压成某个正式要素就会掩盖接线缺陷。
pub fn gate_report_of(
    verdicts: Vec<ElementVerdict>,
    audit: AuditRef,
    authorization: AuthorizationRef,
) -> Result<GateReport, TraceError> {
    if verdicts.len() != GATED_ELEMENTS {
        return Err(DiagnosticError::refuse(
            SafetyElement::Unknown,
            format!(
                "闸门报告只有 {} 条结论，§4.8 要求 {GATED_ELEMENTS} 条：缺要素即视为未接线",
                verdicts.len()
            ),
        )
        .into_error());
    }
    for (index, verdict) in verdicts.iter().enumerate() {
        if !verdict.element.is_gated() {
            return Err(DiagnosticError::refuse(
                SafetyElement::Unknown,
                format!(
                    "闸门报告第 {} 条是兜底要素 UNKNOWN，不得冒充 §4.8 的要素",
                    index + 1
                ),
            )
            .into_error());
        }
        if verdict.element != GATE_ORDER[index] {
            return Err(DiagnosticError::refuse(
                SafetyElement::Unknown,
                format!(
                    "闸门报告第 {} 条是 {}，应为 {}（顺序钉死才可逐条对账，重复或缺环同样在此判红）",
                    index + 1,
                    verdict.element.label(),
                    GATE_ORDER[index].label()
                ),
            )
            .into_error());
        }
    }
    Ok(GateReport {
        verdicts,
        audit,
        authorization,
        sequence: None,
    })
}

/// §4.8「取消」要素的三条途径（计划口径）。
///
/// `domain::diagnostic::CancelReason` 有 §7.6 的**六条**途径 + 兜底，比这里的三径更细，
/// 因此 [`cancellation_route_of`] 是一张**多对一**映射表（偏差 **D-194**）。三径的用处是
/// 面向用户的口径（谁让它停的），六值的作用面是落库与报告（为什么停）：合成一套就会
/// 出现「预算截断」被写成「用户不要了」这种直接篡改结论的情况。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CancellationRoute {
    /// 用户主动取消
    UserRequested,
    /// 系统触发（超时 / 预算 / 身份变化 / 安全策略）
    SystemTriggered,
    /// 采集器侧故障（Bridge 崩溃、agent 失联）
    CollectorFault,
}

impl CancellationRoute {
    /// 全 list（3 值）。
    pub const ALL: [CancellationRoute; 3] = [
        CancellationRoute::UserRequested,
        CancellationRoute::SystemTriggered,
        CancellationRoute::CollectorFault,
    ];

    /// 落盘标签。
    pub const fn label(self) -> &'static str {
        match self {
            CancellationRoute::UserRequested => "USER_REQUESTED",
            CancellationRoute::SystemTriggered => "SYSTEM_TRIGGERED",
            CancellationRoute::CollectorFault => "COLLECTOR_FAULT",
        }
    }

    /// 是否为「非人为」取消——报告必须把它与用户主动取消区分开（与
    /// `CancelReason::is_unilateral` 同一条纪律在用户口径侧的投影）。
    #[must_use]
    pub const fn is_unilateral(self) -> bool {
        !matches!(self, CancellationRoute::UserRequested)
    }
}

/// 六值取消原因 → 三径的用户口径。
///
/// 返回 `Option` 而不是给 `Unknown` 硬分一档：`CancelReason::Unknown` 的字段注释是
/// 「必须显式披露，不得兜成用户取消」，而 §7.6 也没有一条途径叫「系统触发」能覆盖它——
/// 「没记录」与「系统让它停」是两件事。调用方拿到 `None` 必须走披露路径。
#[must_use]
pub const fn cancellation_route_of(reason: CancelReason) -> Option<CancellationRoute> {
    match reason {
        CancelReason::UserRequested => Some(CancellationRoute::UserRequested),
        CancelReason::TimedOut
        | CancelReason::BudgetExceeded
        | CancelReason::IdentityChanged
        | CancelReason::SecurityPolicy => Some(CancellationRoute::SystemTriggered),
        CancelReason::CollectorFault => Some(CancellationRoute::CollectorFault),
        CancelReason::Unknown => None,
    }
}

/// 取消通道在准入时刻的状态（§4.8「必须支持取消」的前置条件）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelChannel {
    /// 会话已登记取消回调，三条途径都能落到 `CancelReason`
    Established,
    /// 通道尚未建立（会话未注册）
    Pending,
    /// 后端明确不支持取消
    Unsupported(String),
}

impl CancelChannel {
    /// 是否可取消。`Pending` 与 `Unsupported` 都算否——前者是「还没接上」，
    /// 后者是「接不上」，两者都不允许高风险操作起步。
    #[must_use]
    pub const fn is_cancellable(&self) -> bool {
        matches!(self, CancelChannel::Established)
    }

    /// 拒绝原因（通过时 `None`）。
    #[must_use]
    pub fn refusal(&self) -> Option<String> {
        match self {
            CancelChannel::Established => None,
            CancelChannel::Pending => Some(
                "取消通道未建立：一旦探针装上去就停不下来，§4.8 的取消要素不得凭「稍后会接上」放行"
                    .to_string(),
            ),
            CancelChannel::Unsupported(why) => Some(format!(
                "后端不支持取消（{why}）：必须先给出停止路径再谈装载"
            )),
        }
    }
}

/// 目标侧的实时观测量（熔断判据的输入）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TargetObservation {
    /// 目标 JVM 的 CPU 占用百分比；`None` = 这一路没采到
    pub target_cpu_percent: Option<u8>,
    /// 观测到的最长 STW 暂停毫秒；`None` = 这一路没采到
    pub max_pause_millis: Option<u64>,
}

impl TargetObservation {
    /// 完全没有观测值。**不得**用 `Default` 冒充「已确认未超限」。
    #[must_use]
    pub const fn unobserved() -> Self {
        Self {
            target_cpu_percent: None,
            max_pause_millis: None,
        }
    }
}

/// 熔断规则的评估结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CircuitVerdict {
    /// 规则被关闭：没有熔断即没有安全停止的一半
    Disabled,
    /// 阈值未命中。`blind = true` 表示规则设了阈值但那一维没有观测值——
    /// 「没采到」不等于「已确认安全」。
    WithinThreshold {
        /// 是否存在被设了阈值却无观测值的维度
        blind: bool,
    },
    /// 命中阈值，必须停
    Tripped {
        /// 是哪一路信号命中的（含实测值与阈值，供审计与用户提示）
        signal: String,
    },
}

impl CircuitVerdict {
    /// 是否允许继续采集。
    #[must_use]
    pub const fn may_continue(&self) -> bool {
        !matches!(self, CircuitVerdict::Tripped { .. })
    }

    /// 落盘标签。
    pub const fn label(&self) -> &'static str {
        match self {
            CircuitVerdict::Disabled => "DISABLED",
            CircuitVerdict::WithinThreshold { blind: false } => "WITHIN_THRESHOLD",
            CircuitVerdict::WithinThreshold { blind: true } => "BLIND",
            CircuitVerdict::Tripped { .. } => "TRIPPED",
        }
    }
}

/// 熔断判定：只读规则与观测量，不产生新阈值。
#[must_use]
pub fn judge_circuit(rules: &CircuitBreakerRules, observed: &TargetObservation) -> CircuitVerdict {
    if !rules.enabled {
        return CircuitVerdict::Disabled;
    }
    if let (Some(threshold), Some(percent)) = (rules.cpu_percent, observed.target_cpu_percent) {
        if u16::from(percent) >= u16::from(threshold) {
            return CircuitVerdict::Tripped {
                signal: format!("目标 CPU {percent}% 达到熔断阈值 {threshold}%"),
            };
        }
    }
    if let (Some(threshold), Some(pause)) = (rules.pause_millis, observed.max_pause_millis) {
        if pause >= threshold {
            return CircuitVerdict::Tripped {
                signal: format!("STW 暂停 {pause}ms 达到熔断阈值 {threshold}ms"),
            };
        }
    }
    CircuitVerdict::WithinThreshold {
        blind: (rules.cpu_percent.is_some() && observed.target_cpu_percent.is_none())
            || (rules.pause_millis.is_some() && observed.max_pause_millis.is_none()),
    }
}

/// 紧急停止的评估结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmergencyStopVerdict {
    /// 没有可用的停止路径（规则被关闭，或压根没尝试记录）
    Rejected(String),
    /// 已落链
    Recorded {
        /// 审计链序号
        sequence: u64,
        /// 是否已 sync 到介质
        durable: bool,
    },
    /// 审计故障期间进入本地缓冲（§16.4 第 2 条：停止动作不得被审计阻断）
    Buffered {
        /// 待补传条数
        pending: usize,
        /// 缓冲本身是否已落盘
        durable: bool,
    },
    /// 停是停了但超过生效期限
    MissedDeadline {
        /// 实际耗时毫秒
        elapsed_millis: u64,
        /// 规则给的上界毫秒
        deadline_millis: u64,
        /// 证据是否被保留（落链或落盘缓冲都算）
        preserved: bool,
    },
}

impl EmergencyStopVerdict {
    /// 是否合规（被拒绝与超窗都不合规）。
    #[must_use]
    pub const fn is_compliant(&self) -> bool {
        matches!(
            self,
            EmergencyStopVerdict::Recorded { .. } | EmergencyStopVerdict::Buffered { .. }
        )
    }

    /// 落盘标签。
    pub const fn label(&self) -> &'static str {
        match self {
            EmergencyStopVerdict::Rejected(_) => "REJECTED",
            EmergencyStopVerdict::Recorded { .. } => "RECORDED",
            EmergencyStopVerdict::Buffered { .. } => "BUFFERED",
            EmergencyStopVerdict::MissedDeadline { .. } => "MISSED_DEADLINE",
        }
    }
}

/// 紧急停止判定：规则上先关住「没有停止路径」这一事实，再看证据与生效期限。
///
/// `elapsed_millis` 由调用方交出（停止指令发出到确认的实测值），本层不猜时钟。
#[must_use]
pub fn judge_emergency_stop(
    rules: &EmergencyStopRules,
    outcome: Option<&EmergencyOutcome>,
    elapsed_millis: u64,
) -> EmergencyStopVerdict {
    if !rules.enabled {
        return EmergencyStopVerdict::Rejected(
            "紧急停止被规则禁用：审计故障或目标失控时没有任何路径能让采集侧停下".to_string(),
        );
    }
    let Some(outcome) = outcome else {
        return EmergencyStopVerdict::Rejected(
            "未尝试记录紧急停止：无证据即视为没有停止路径（§16.4 第 2 条要求永不被阻断，不要求可以不留痕）"
                .to_string(),
        );
    };
    let deadline_millis = rules.deadline_secs.saturating_mul(1_000);
    let preserved = outcome.preserved();
    if elapsed_millis > deadline_millis {
        return EmergencyStopVerdict::MissedDeadline {
            elapsed_millis,
            deadline_millis,
            preserved,
        };
    }
    match outcome {
        EmergencyOutcome::Recorded(confirmation) => EmergencyStopVerdict::Recorded {
            sequence: confirmation.sequence,
            durable: confirmation.durable,
        },
        EmergencyOutcome::Buffered { pending, durable } => EmergencyStopVerdict::Buffered {
            pending: *pending,
            durable: *durable,
        },
    }
}

/// 一次准入判定需要的输入。
#[derive(Debug, Clone)]
pub struct GateInputs<'a> {
    /// 发起主体
    pub subject: &'a Subject,
    /// 请求的能力
    pub capability: Capability,
    /// 目标
    pub target: &'a crate::target::JvmTarget,
    /// 待执行计划（预算与影响评估的唯一来源）
    pub plan: &'a DiagnosticPlan,
    /// 采样策略（预算要素的第二判据：`ALL` / `UNSPECIFIED` 在生产直接拒）
    pub sampling: SamplingStrategy,
    /// 出示的审批作用域
    pub scope: &'a ApprovalScope,
    /// 本次是否要求审批（由调用方按能力与档位决定，本层不猜）
    pub approval_required: bool,
    /// 会话起始毫秒
    pub started_at_millis: i64,
    /// 判定时刻毫秒
    pub now_millis: i64,
    /// 取消通道状态
    pub cancel_channel: CancelChannel,
    /// 准入时刻已知的目标观测量
    pub observation: TargetObservation,
}

impl<'a> GateInputs<'a> {
    /// 构造一次准入输入（取消通道默认「已建立」、观测量默认「未采到」）。
    ///
    /// 九项不得拆成两个参数群：闸门要的是「一次性交齐」，拆开就会出现
    /// 「给了起始时间却没给判定时间」这种半张输入。
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn new(
        subject: &'a Subject,
        capability: Capability,
        target: &'a crate::target::JvmTarget,
        plan: &'a DiagnosticPlan,
        sampling: SamplingStrategy,
        scope: &'a ApprovalScope,
        approval_required: bool,
        started_at_millis: i64,
        now_millis: i64,
    ) -> Self {
        Self {
            subject,
            capability,
            target,
            plan,
            sampling,
            scope,
            approval_required,
            started_at_millis,
            now_millis,
            cancel_channel: CancelChannel::Established,
            observation: TargetObservation::unobserved(),
        }
    }
}

/// 八要素总闸。持有的是**接口**而不是具体实现，因此 CLI / 桌面 / Agent 三个入口
/// 共用同一个闸门（不建第二套安全逻辑）。
pub struct SafetyGate {
    authorization: Arc<dyn Authorization>,
    policy: Arc<dyn Policy>,
    approvals: Arc<dyn jpa_security::ApprovalStore>,
    audit: Arc<SecuredAuditLog>,
    timeout: TimeoutPolicy,
    global: OnlineBudget,
    circuit: CircuitBreakerRules,
    emergency: EmergencyStopRules,
    engine: Option<Arc<LayeredPolicyEngine>>,
}

impl std::fmt::Debug for SafetyGate {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SafetyGate")
            .field("policy", &self.policy.name())
            .field("audit", &self.audit.health())
            .field("timeout", &self.timeout)
            .field("circuit", &self.circuit)
            .field("emergency", &self.emergency)
            .field("layered_engine", &self.engine.is_some())
            .finish_non_exhaustive()
    }
}

impl SafetyGate {
    /// 以四件现成协作件构造闸门；超时、全局预算、熔断与紧急停止取各自默认值。
    #[must_use]
    pub fn new(
        authorization: Arc<dyn Authorization>,
        policy: Arc<dyn Policy>,
        approvals: Arc<dyn jpa_security::ApprovalStore>,
        audit: Arc<SecuredAuditLog>,
    ) -> Self {
        Self {
            authorization,
            policy,
            approvals,
            audit,
            timeout: TimeoutPolicy::default(),
            global: OnlineBudget::default(),
            circuit: CircuitBreakerRules::default(),
            emergency: EmergencyStopRules::default(),
            engine: None,
        }
    }

    /// 指定会话/操作双层超时上界。
    #[must_use]
    pub fn with_timeout(mut self, timeout: TimeoutPolicy) -> Self {
        self.timeout = timeout;
        self
    }

    /// 指定全局采集预算（事件速率对账的参照）。
    #[must_use]
    pub fn with_global_budget(mut self, global: OnlineBudget) -> Self {
        self.global = global;
        self
    }

    /// 指定熔断规则。
    #[must_use]
    pub fn with_circuit_breaker(mut self, circuit: CircuitBreakerRules) -> Self {
        self.circuit = circuit;
        self
    }

    /// 指定紧急停止规则。
    #[must_use]
    pub fn with_emergency_stop(mut self, emergency: EmergencyStopRules) -> Self {
        self.emergency = emergency;
        self
    }

    /// 挂上七层策略引擎，让审计里的风险记录走 §5.1 的升降档而不是本层自算。
    #[must_use]
    pub fn with_policy_engine(mut self, engine: Arc<LayeredPolicyEngine>) -> Self {
        self.engine = Some(engine);
        self
    }

    /// 当前超时策略（`probe::lifecycle` 的操作级判定要用同一份，不得两处各配一套）。
    #[must_use]
    pub const fn timeout(&self) -> &TimeoutPolicy {
        &self.timeout
    }

    /// 熔断判定（复用 [`judge_circuit`]，跑中重评估也用这一个入口）。
    #[must_use]
    pub fn circuit_verdict(&self, observed: &TargetObservation) -> CircuitVerdict {
        judge_circuit(&self.circuit, observed)
    }

    /// 紧急停止判定。
    #[must_use]
    pub fn emergency_stop_verdict(
        &self,
        outcome: Option<&EmergencyOutcome>,
        elapsed_millis: u64,
    ) -> EmergencyStopVerdict {
        judge_emergency_stop(&self.emergency, outcome, elapsed_millis)
    }

    /// 跑完八项判定并落审计，产出 [`GateReport`]。
    ///
    /// 本方法**不因某一项拒绝而提前返回**：提前返回就等于后面的要素「没接线」。
    pub fn admit(&self, inputs: &GateInputs<'_>) -> Result<GateReport, TraceError> {
        let now = Timestamp::from_unix_millis(inputs.now_millis);
        let production = inputs.target.is_production();
        let mut verdicts = Vec::with_capacity(GATED_ELEMENTS);

        // ── 1 用户授权：security::approval::check（一次性令牌联查，不消费）
        let approval = approval_gate(
            &*self.approvals,
            inputs.capability,
            inputs.target,
            inputs.scope,
            inputs.approval_required,
            &now,
        );
        let approval_ok = approval.is_ok();
        let approved = approval.as_ref().ok().cloned();
        verdicts.push(ElementVerdict::of(
            SafetyElement::UserAuthorization,
            &approval,
        ));

        // ── 2 权限验证：security::Authorization（默认拒绝）+ security::Policy
        let request = policy_request_for(
            inputs.target,
            inputs.capability,
            approval_ok,
            Some(jpa_security::RequestLimits {
                duration_secs: inputs.plan.duration_ms.map(|ms| (ms / 1_000).max(1)),
                concurrency: None,
                output_bytes: inputs.plan.budget.max_artifact_bytes,
            }),
        );
        let permission = authorize(
            &*self.authorization,
            inputs.subject,
            inputs.capability,
            inputs.target,
        )
        .and_then(|()| decide(&*self.policy, &request));
        let decision = permission.as_ref().ok().cloned();
        verdicts.push(ElementVerdict::of(
            SafetyElement::PermissionCheck,
            &permission,
        ));

        // ── 3 资源预算：collector-core::budget 的全局上界 + planning::budget 的六项
        let budget = self.check_budget(inputs, production);
        verdicts.push(ElementVerdict::of(SafetyElement::ResourceBudget, &budget));

        // ── 4 影响评估：domain::diagnostic::TargetImpact（要素 1 的结论参与判定）
        let impact = self.check_impact(inputs, approved);
        verdicts.push(ElementVerdict::of(SafetyElement::ImpactAssessment, &impact));

        // ── 6 超时：probe::lifecycle 的会话级上界
        let timeout = self
            .timeout
            .session_deadline(inputs.started_at_millis)
            .check(TimeoutLayer::Session, inputs.now_millis);
        verdicts.push(ElementVerdict::of(SafetyElement::Timeout, &timeout));

        // ── 7 取消：取消通道必须已经建立
        let cancellation = match inputs.cancel_channel.refusal() {
            Some(why) => {
                Err(DiagnosticError::refuse(SafetyElement::Cancellation, why).into_error())
            }
            None => Ok(()),
        };
        verdicts.push(ElementVerdict::of(
            SafetyElement::Cancellation,
            &cancellation,
        ));

        // ── 8 安全停止：熔断 + 紧急停止两条路径都要在准入时刻就成立
        let safe_stop = self.check_safe_stop(inputs, production);
        verdicts.push(ElementVerdict::of(SafetyElement::SafeStop, &safe_stop));

        // ── 5 操作审计：留到最后落笔，才能把八条结论一起写进去（见模块头说明）
        let (audit_verdict, audit_ref, sequence, authorization_ref) =
            self.record(inputs, &verdicts, decision.as_ref(), &request, &now);
        verdicts.push(audit_verdict);
        verdicts.sort_by_key(|verdict| {
            GATE_ORDER
                .iter()
                .position(|element| *element == verdict.element)
                .unwrap_or(usize::MAX)
        });
        let mut report = gate_report_of(verdicts, audit_ref, authorization_ref)?;
        report.sequence = sequence;
        Ok(report)
    }

    /// 预算三判：六项齐备 → 采样形态有界 → 与全局上界对账。
    fn check_budget(&self, inputs: &GateInputs<'_>, production: bool) -> Result<(), TraceError> {
        require_bounded(&inputs.plan.budget, production)?;
        require_bounded_sampling(inputs.sampling, production)?;
        reconcile_with_global(&inputs.plan.budget, &self.global)?;
        Ok(())
    }

    /// 影响评估判定。
    ///
    /// 「未评估」与「评估过但没这项」在 `TargetImpact` 里靠 `Option` 区分，这里也照此
    /// 处理：`risk_assessment == None` 与 `severity == Unknown` 都是**没评估**，生产上
    /// 高影响档还要求 `may_pause_target` 有值。
    fn check_impact(
        &self,
        inputs: &GateInputs<'_>,
        approved: Option<ApprovalCheck>,
    ) -> Result<(), TraceError> {
        let Some(impact) = inputs.plan.risk_assessment.as_ref() else {
            return Err(DiagnosticError::refuse(
                SafetyElement::ImpactAssessment,
                "计划的 risk_assessment 为空：§4.8 的高风险操作不得以「未评估」继续执行",
            )
            .into_error());
        };
        if !matches!(
            impact.severity,
            ImpactSeverity::Negligible
                | ImpactSeverity::Low
                | ImpactSeverity::Moderate
                | ImpactSeverity::High
                | ImpactSeverity::Severe
        ) {
            return Err(DiagnosticError::refuse(
                SafetyElement::ImpactAssessment,
                format!(
                    "影响严重度是 {:?}（未评估或读不回）：不得据此授权",
                    impact.severity
                ),
            )
            .into_error());
        }
        if impact.severity.requires_prior_authorization() {
            let granted = match approved {
                Some(ApprovalCheck::Available) => true,
                Some(other) => {
                    return Err(DiagnosticError::refuse(
                        SafetyElement::ImpactAssessment,
                        format!(
                            "{} 影响属高影响档（须先授权后执行），但审批联查结论是 {other:?}：NotRequired / Spent 都不是用户已经授权",
                            inputs.capability.label()
                        ),
                    )
                    .into_error());
                }
                None => {
                    return Err(DiagnosticError::refuse(
                        SafetyElement::ImpactAssessment,
                        format!(
                            "{} 的影响档要求先取得用户授权再执行（§4.8），本次审批联查本身就判红",
                            inputs.capability.label()
                        ),
                    )
                    .into_error());
                }
            };
            if !granted {
                return Err(DiagnosticError::refuse(
                    SafetyElement::ImpactAssessment,
                    format!(
                        "{} 的影响档要求先取得用户授权再执行（§4.8），本次没有可用审批令牌",
                        inputs.capability.label()
                    ),
                )
                .into_error());
            }
            if inputs.target.is_production() && impact.may_pause_target.is_none() {
                return Err(DiagnosticError::refuse(
                    SafetyElement::ImpactAssessment,
                    "生产环境的高影响操作没有填写「是否会造成安全点/长停顿」：留空是未评估而不是无影响",
                )
                .into_error());
            }
        }
        Ok(())
    }

    /// 安全停止判定：熔断路径 + 紧急停止路径。
    fn check_safe_stop(&self, inputs: &GateInputs<'_>, production: bool) -> Result<(), TraceError> {
        if production && !self.circuit.enabled {
            return Err(DiagnosticError::refuse(
                SafetyElement::SafeStop,
                "生产环境关闭了熔断：目标 CPU / STW 越界时没有自动停止路径（JPA-05-007 §5.3）",
            )
            .into_error());
        }
        if !self.emergency.enabled {
            return Err(DiagnosticError::refuse(
                SafetyElement::SafeStop,
                "紧急停止被禁用：审计故障或目标失控时没有任何停下路径",
            )
            .into_error());
        }
        if !self.emergency.allowed_without_audit && !self.audit.health().can_reliably_record() {
            return Err(DiagnosticError::refuse(
                SafetyElement::SafeStop,
                "规则要求紧急停止必须先有可靠审计，而当前审计不可靠：停止动作会被自己卡死（§16.4 第 2 条）",
            )
            .into_error());
        }
        if !self.circuit_verdict(&inputs.observation).may_continue() {
            return Err(DiagnosticError::refuse(
                SafetyElement::SafeStop,
                format!(
                    "准入时刻目标已处在熔断条件里：{}",
                    circuit_signal(&self.circuit_verdict(&inputs.observation))
                ),
            )
            .into_error());
        }
        Ok(())
    }

    /// 落两条审计线（策略判定 + 闸门结论），返回该要素的结论与引用。
    ///
    /// `SecuredAuditLog::append` 失败即本要素判红：fail-closed 是 §16.4 第 1 条，
    /// 「审计写不进去但操作照跑」是本要素的反证用例。
    #[allow(clippy::type_complexity)]
    fn record(
        &self,
        inputs: &GateInputs<'_>,
        verdicts: &[ElementVerdict],
        decision: Option<&Decision>,
        request: &jpa_security::PolicyRequest,
        now: &Timestamp,
    ) -> (ElementVerdict, AuditRef, Option<u64>, AuthorizationRef) {
        let target = inputs.target.audit_key();
        let mut verdict_of_audit = ElementVerdict::passed(SafetyElement::OperationAudit);
        let mut event_ref = None;
        let mut decision_ref = None;
        let mut sequence = None;

        // 闸门本身先过 §16.3 的关键操作闸门：审计不可靠就不得启动高风险操作。
        if let Err(error) = self
            .audit
            .ensure_can_start(CriticalOperation::DynamicProbeInstall)
        {
            return (
                ElementVerdict::refused(SafetyElement::OperationAudit, &error),
                AuditRef::default(),
                None,
                AuthorizationRef::default(),
            );
        }
        if let Some(decision) = decision {
            let event = event_from_decision(
                &inputs.subject.principal,
                AuditAction::OnlineDiagnostic,
                &target,
                decision,
                self.policy.name(),
            );
            match self.audit.append(&event) {
                Ok(_) => decision_ref = Some(event.event_id.to_string()),
                Err(error) => {
                    verdict_of_audit =
                        ElementVerdict::refused(SafetyElement::OperationAudit, &error)
                }
            }
        }
        if verdict_of_audit.is_passed() {
            let refusals: Vec<&str> = verdicts
                .iter()
                .filter(|v| !v.is_passed())
                .map(|v| v.element.label())
                .collect();
            let outcome = if refusals.is_empty() {
                AuditOutcome::Allowed
            } else {
                AuditOutcome::Denied
            };
            let detail = if refusals.is_empty() {
                format!(
                    "八要素全部通过：{} @ {}",
                    inputs.capability.label(),
                    self.policy.name()
                )
            } else {
                format!("闸门拒绝，判红要素：{}", refusals.join(", "))
            };
            let event = AuditEvent::new(
                &inputs.subject.principal,
                AuditAction::OnlineDiagnostic,
                &target,
                outcome,
            )
            .with_policy(self.policy.name())
            .with_detail(detail.clone())
            .with_risk(self.risk_record(request, inputs, now))
            .with_occurred_at(now.clone())
            .with_classification(jpa_audit::event::DataClassification::Internal)
            .with_exit_code(if refusals.is_empty() {
                ExitCode::Success
            } else {
                ExitCode::PolicyDenied
            });
            match self.audit.append(&event) {
                Ok(confirmation) => {
                    event_ref = Some(event.event_id.to_string());
                    sequence = Some(confirmation.sequence);
                }
                Err(error) => {
                    verdict_of_audit =
                        ElementVerdict::refused(SafetyElement::OperationAudit, &error)
                }
            }
        }
        let authorization = AuthorizationRef {
            token_ref: None,
            approval_ref: decision_ref.clone(),
            policy_version: Some(self.policy.name().to_string()),
        };
        (
            verdict_of_audit,
            AuditRef {
                event_ref,
                decision_ref,
            },
            sequence,
            authorization,
        )
    }

    /// 风险记录：挂了策略引擎就走 §5.1 的升降档，没挂就只报基础档并说明口径。
    fn risk_record(
        &self,
        request: &jpa_security::PolicyRequest,
        inputs: &GateInputs<'_>,
        now: &Timestamp,
    ) -> RiskRecord {
        match self.engine.as_ref() {
            Some(engine) => {
                let evaluation = engine.evaluate(request, now);
                RiskRecord::from_assessment(&evaluation.assessment, "layered-policy-v1")
            }
            None => {
                let base = RiskLevel::base_for(request.capability);
                RiskRecord {
                    environment: request.effective_environment(),
                    base_risk: base,
                    effective_risk: base,
                    authorization_required: inputs
                        .plan
                        .risk_assessment
                        .as_ref()
                        .is_some_and(|impact| impact.severity.requires_prior_authorization()),
                    approval_required: inputs.approval_required,
                    restrictions: Vec::new(),
                    // 没有引擎参与就没有升降档，版本号必须写 default，
                    // 否则事后复盘会以为这条走过七层求值。
                    assessment_version: "default-policy-v1".to_string(),
                }
            }
        }
    }
}

/// 取熔断命中的信号文本（未命中时给标签）。
#[must_use]
pub fn circuit_signal(verdict: &CircuitVerdict) -> String {
    match verdict {
        CircuitVerdict::Tripped { signal } => signal.clone(),
        other => other.label().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::element_of;
    use crate::probe::{MethodEventKind, SamplingStrategy, SelectionReport};
    use crate::target::JvmTarget;
    use jpa_audit::MemoryAuditSink;
    use jpa_domain::class::ClassIdentity;
    use jpa_domain::method::MethodIdentity;
    use jpa_kernel::JvmInstanceId;
    use jpa_security::{
        Approval, ApprovalScope, ApprovalStore, Approver, DenyAllAuthorization, EnvironmentLevel,
        MemoryApprovalStore, RiskLevel,
    };

    const AT: i64 = 1_700_000_000_000;

    fn instance() -> JvmInstanceId {
        JvmInstanceId::parse("01a241da-44cf-71d8-a355-1ee70e81f7db").expect("固定 UUID")
    }

    fn target(environment: EnvironmentLevel) -> JvmTarget {
        JvmTarget::identified(1234, instance(), AT, 501, "OrderService", environment)
    }

    /// 一律授予的授权台账（反证用例靠**换实现**而不是靠改这里）。
    struct GrantAll;

    impl Authorization for GrantAll {
        fn is_granted(&self, _principal: &str, _capability: Capability, _target: &str) -> bool {
            true
        }
    }

    fn selection() -> SelectionReport {
        let identity = MethodIdentity {
            class_identity: ClassIdentity {
                jvm_instance_id: instance(),
                class_loader_id: None,
                internal_name: "com/example/OrderService".to_string(),
                definition_version: Some(1),
            },
            name: "createOrder".to_string(),
            descriptor: Some("()V".to_string()),
        };
        SelectionReport {
            admitted: vec![identity],
            classes_matched: 1,
            unsupported: 0,
            dropped_for_missing_descriptor: 0,
            dropped_for_inadmissible_identity: 0,
            notes: None,
        }
    }

    fn plan(environment: EnvironmentLevel) -> DiagnosticPlan {
        let target = target(environment);
        let request = crate::planning::TracePlanRequest::new(
            target.clone(),
            "com.example.OrderService",
            Some("createOrder".to_string()),
            Some("()V".to_string()),
            vec![MethodEventKind::Entry, MethodEventKind::Exit],
            SamplingStrategy::RateLimited {
                max_events_per_sec: 500,
            },
            60,
        );
        crate::planning::plan_trace(&request, &selection(), &OnlineBudget::default())
            .expect("夹具必须能出计划")
    }

    /// 一条已批准、未消费的审批记录（高影响档的先授权要求靠它满足）。
    fn approved_store(target: &JvmTarget) -> Arc<MemoryApprovalStore> {
        let store = Arc::new(MemoryApprovalStore::default());
        let now = Timestamp::from_unix_millis(AT);
        let mut record = Approval::request(
            Approver::human("alice"),
            Capability::DynamicMethodTrace,
            target.audit_key(),
            ApprovalScope::default(),
            RiskLevel::R3,
            &now,
        );
        record
            .grant(&Approver::human("bob"), "本次追踪需要", 600, &now)
            .expect("批准")
            .expect("R3 + 非核心生产，单枚令牌即可");
        store.save(&record).expect("落盘");
        store
    }

    fn inputs<'a>(
        subject: &'a Subject,
        target: &'a JvmTarget,
        plan: &'a DiagnosticPlan,
        scope: &'a ApprovalScope,
    ) -> GateInputs<'a> {
        GateInputs::new(
            subject,
            Capability::DynamicMethodTrace,
            target,
            plan,
            SamplingStrategy::RateLimited {
                max_events_per_sec: 500,
            },
            scope,
            true,
            AT,
            AT,
        )
    }

    struct Harness {
        subject: Subject,
        target: JvmTarget,
        plan: DiagnosticPlan,
        scope: ApprovalScope,
        sink: Arc<MemoryAuditSink>,
        log: Arc<SecuredAuditLog>,
    }

    impl Harness {
        fn development() -> Self {
            Self::with_environment(EnvironmentLevel::Development)
        }

        fn with_environment(environment: EnvironmentLevel) -> Self {
            let target = target(environment);
            let sink = Arc::new(MemoryAuditSink::new());
            let log = Arc::new(SecuredAuditLog::new(sink.clone()));
            Self {
                subject: Subject::human("alice"),
                scope: ApprovalScope::default(),
                plan: plan(environment),
                target,
                sink,
                log,
            }
        }

        fn gate(&self) -> SafetyGate {
            SafetyGate::new(
                Arc::new(GrantAll),
                Arc::new(jpa_security::DefaultPolicy),
                approved_store(&self.target),
                self.log.clone(),
            )
        }

        fn admit(&self) -> GateReport {
            self.gate()
                .admit(&inputs(
                    &self.subject,
                    &self.target,
                    &self.plan,
                    &self.scope,
                ))
                .expect("夹具必须装配得出报告")
        }
    }

    #[test]
    fn a_fully_wired_request_passes_all_eight_elements() {
        let harness = Harness::development();
        let report = harness.admit();
        assert!(report.is_admitted(), "判红清单 {:?}", report.refusals());
        assert!(report.covers_all_elements());
        assert_eq!(report.verdicts.len(), GATED_ELEMENTS);
        assert!(report.audit.event_ref.is_some(), "闸门结论必须落审计");
        assert!(report.audit.decision_ref.is_some(), "放行理由必须可回指");
        assert!(
            report.sequence.is_some(),
            "链序号必须回报，否则无法定位这条记录"
        );
        let events = harness.sink.events();
        assert_eq!(events.len(), 2, "判定线 + 结论线，一条都不能少");
        assert!(
            events
                .iter()
                .all(|event| event.action == AuditAction::OnlineDiagnostic),
            "八要素的落笔动作类别必须统一"
        );
    }

    #[test]
    fn the_report_refuses_to_be_assembled_when_an_element_is_missing() {
        // 计划原文「一个都不许凭『已有』二字略过」的强制点：少一环就装配不出报告。
        let verdicts: Vec<ElementVerdict> = GATE_ORDER
            .iter()
            .take(GATED_ELEMENTS - 1)
            .copied()
            .map(ElementVerdict::passed)
            .collect();
        let err = gate_report_of(verdicts, AuditRef::default(), AuthorizationRef::default())
            .expect_err("七条不得当成八条");
        assert_eq!(
            element_of(&err),
            SafetyElement::Unknown,
            "缺环不是某一要素的拒绝，而是「没人负责」"
        );
        assert!(err.summary().contains("缺要素"), "{}", err.summary());
    }

    #[test]
    fn a_duplicated_or_reordered_verdict_is_refused() {
        let mut verdicts: Vec<ElementVerdict> = GATE_ORDER
            .iter()
            .copied()
            .map(ElementVerdict::passed)
            .collect();
        // 把最后一条换成第一条：既重复又错序。
        verdicts[GATED_ELEMENTS - 1] = ElementVerdict::passed(SafetyElement::UserAuthorization);
        let err = gate_report_of(verdicts, AuditRef::default(), AuthorizationRef::default())
            .expect_err("重复即错序");
        assert!(err.summary().contains("应为"), "{}", err.summary());

        let mut swapped = vec![
            ElementVerdict::passed(GATE_ORDER[1]),
            ElementVerdict::passed(GATE_ORDER[0]),
        ];
        swapped.extend(GATE_ORDER[2..].iter().copied().map(ElementVerdict::passed));
        assert!(gate_report_of(swapped, AuditRef::default(), AuthorizationRef::default()).is_err());
    }

    #[test]
    fn the_catch_all_cannot_stand_in_for_a_real_element() {
        let mut verdicts: Vec<ElementVerdict> = GATE_ORDER
            .iter()
            .copied()
            .map(ElementVerdict::passed)
            .collect();
        verdicts[2] = ElementVerdict::passed(SafetyElement::Unknown);
        let err = gate_report_of(verdicts, AuditRef::default(), AuthorizationRef::default())
            .expect_err("UNKNOWN 不得冒充 §4.8 的要素");
        assert!(err.summary().contains("UNKNOWN"), "{}", err.summary());
    }

    #[test]
    fn missing_approval_turns_the_user_authorization_element_red() {
        // 反证（要素 1 用户授权）：批条一条都没有。
        let harness = Harness::development();
        let gate = SafetyGate::new(
            Arc::new(GrantAll),
            Arc::new(jpa_security::DefaultPolicy),
            Arc::new(MemoryApprovalStore::default()),
            Arc::new(SecuredAuditLog::new(harness.sink.clone())),
        );
        let report = gate
            .admit(&inputs(
                &harness.subject,
                &harness.target,
                &harness.plan,
                &harness.scope,
            ))
            .expect("报告装配");
        assert!(!report.is_admitted());
        assert_eq!(
            report
                .verdict(SafetyElement::UserAuthorization)
                .expect("第 1 条")
                .outcome,
            ElementOutcome::Refused {
                reason: report
                    .verdict(SafetyElement::UserAuthorization)
                    .and_then(ElementVerdict::reason)
                    .expect("拒绝必有原因")
                    .to_string(),
                kind: ErrorKind::PermissionDenied,
                code: ExitCode::ApprovalRequired,
            }
        );
        assert_eq!(
            report.first_refusal().expect("首条").element,
            SafetyElement::UserAuthorization
        );
        // 缺审批也必须留痕：审计里至少一条结论线，且判定为 Denied。
        let events = harness.sink.events();
        assert!(!events.is_empty(), "拒绝同样要落审计");
        assert!(events
            .iter()
            .any(|event| event.outcome == AuditOutcome::Denied));
    }

    #[test]
    fn an_ungranted_principal_turns_the_permission_element_red() {
        // 反证（要素 2 权限验证）：审批齐了但主体没被授予能力 → 默认拒绝。
        let harness = Harness::development();
        let gate = SafetyGate::new(
            Arc::new(DenyAllAuthorization),
            Arc::new(jpa_security::DefaultPolicy),
            approved_store(&harness.target),
            Arc::new(SecuredAuditLog::new(harness.sink.clone())),
        );
        let report = gate
            .admit(&inputs(
                &harness.subject,
                &harness.target,
                &harness.plan,
                &harness.scope,
            ))
            .expect("报告装配");
        let verdict = report
            .verdict(SafetyElement::PermissionCheck)
            .expect("第 2 条");
        assert!(!verdict.is_passed());
        assert_eq!(
            verdict.outcome.exit_code(),
            Some(ExitCode::PermissionDenied)
        );
        assert!(
            report
                .verdict(SafetyElement::UserAuthorization)
                .expect("第 1 条")
                .is_passed(),
            "第 2 环红不得把第 1 环也写成红"
        );
    }

    #[test]
    fn a_budget_missing_an_upper_bound_turns_the_budget_element_red() {
        // 反证（要素 3 资源预算）：生产环境缺一项上界即判红，退出码 10。
        let mut harness = Harness::with_environment(EnvironmentLevel::Production);
        harness.plan.budget.max_event_rate = None;
        let report = harness.admit();
        let verdict = report
            .verdict(SafetyElement::ResourceBudget)
            .expect("第 3 条");
        assert_eq!(
            verdict.outcome.exit_code(),
            Some(ExitCode::ResourceLimit),
            "预算超限走 10 而不是 9"
        );
        assert!(
            verdict.reason().expect("原因").contains("max_event_rate"),
            "{}",
            verdict.reason().expect("原因")
        );
    }

    #[test]
    fn an_unbounded_sampling_strategy_turns_the_budget_element_red() {
        // 同一要素的第二条判据：生产上 `ALL` 就是自造 DoS。
        let harness = Harness::with_environment(EnvironmentLevel::Production);
        let subject = Subject::human("alice");
        let mut inputs = inputs(&subject, &harness.target, &harness.plan, &harness.scope);
        inputs.sampling = SamplingStrategy::All;
        let report = harness.gate().admit(&inputs).expect("报告装配");
        assert!(!report
            .verdict(SafetyElement::ResourceBudget)
            .expect("第 3 条")
            .is_passed());
    }

    #[test]
    fn an_unevaluated_impact_turns_the_impact_element_red() {
        // 反证（要素 4 影响评估）：§4.8 的「未评估不得执行」。
        let mut harness = Harness::development();
        harness.plan.risk_assessment = None;
        let report = harness.admit();
        let verdict = report
            .verdict(SafetyElement::ImpactAssessment)
            .expect("第 4 条");
        assert_eq!(
            element_of(&verdict.to_error().expect("拒绝")),
            SafetyElement::ImpactAssessment
        );
        assert_eq!(verdict.outcome.exit_code(), Some(ExitCode::PolicyDenied));
        assert!(
            verdict.reason().expect("原因").contains("未评估"),
            "{}",
            verdict.reason().expect("原因")
        );
    }

    #[test]
    fn a_high_impact_plan_without_user_approval_is_refused_by_impact_too() {
        // 要素 4 与要素 1 的耦合点：影响档要求「先授权后执行」，
        // 而 `NotRequired`（本轮不要求审批）不等于用户已经授权。
        let harness = Harness::development();
        let subject = Subject::human("alice");
        let mut inputs = inputs(&subject, &harness.target, &harness.plan, &harness.scope);
        inputs.approval_required = false;
        let report = harness.gate().admit(&inputs).expect("报告装配");
        assert!(!report
            .verdict(SafetyElement::ImpactAssessment)
            .expect("第 4 条")
            .is_passed());
        assert!(
            report
                .verdict(SafetyElement::ImpactAssessment)
                .and_then(ElementVerdict::reason)
                .expect("原因")
                .contains("NotRequired"),
            "必须写清是「没授权」而不是笼统一句拒绝"
        );
    }

    #[test]
    fn an_unwritable_audit_sink_turns_the_audit_element_red() {
        // 反证（要素 5 操作审计）：fail-closed——审计写不进去，操作就不许跑。
        let harness = Harness::development();
        harness.sink.fail_next(4);
        let report = harness.admit();
        let verdict = report
            .verdict(SafetyElement::OperationAudit)
            .expect("第 5 条");
        assert!(!verdict.is_passed());
        assert_eq!(verdict.outcome.exit_code(), Some(ExitCode::AuditFailure));
        assert_eq!(
            report.refusals(),
            vec![SafetyElement::OperationAudit],
            "其余七环不得被连带改写"
        );
    }

    #[test]
    fn an_expired_session_turns_the_timeout_element_red() {
        // 反证（要素 6 超时）：会话上界到点即拒，且**不发指令**（本层没有 agent 可调）。
        let harness = Harness::development();
        let subject = Subject::human("alice");
        let mut inputs = inputs(&subject, &harness.target, &harness.plan, &harness.scope);
        inputs.now_millis = AT + 61_000;
        let report = harness.gate().admit(&inputs).expect("报告装配");
        let verdict = report.verdict(SafetyElement::Timeout).expect("第 6 条");
        assert_eq!(verdict.outcome.exit_code(), Some(ExitCode::Timeout));
        assert_eq!(
            element_of(&verdict.to_error().expect("拒绝")),
            SafetyElement::Timeout
        );
    }

    #[test]
    fn an_uncancellable_run_turns_the_cancellation_element_red() {
        // 反证（要素 7 取消）：装上去停不下来就不许装。
        let harness = Harness::development();
        let subject = Subject::human("alice");
        let mut inputs = inputs(&subject, &harness.target, &harness.plan, &harness.scope);
        inputs.cancel_channel = CancelChannel::Unsupported("后端未实现 stop 语义".to_string());
        let report = harness.gate().admit(&inputs).expect("报告装配");
        let verdict = report
            .verdict(SafetyElement::Cancellation)
            .expect("第 7 条");
        assert_eq!(verdict.outcome.exit_code(), Some(ExitCode::Cancelled));
        assert!(
            verdict.reason().expect("原因").contains("stop 语义"),
            "{}",
            verdict.reason().expect("原因")
        );
    }

    #[test]
    fn a_pending_cancel_channel_is_not_treated_as_cancellable() {
        let harness = Harness::development();
        let subject = Subject::human("alice");
        let mut inputs = inputs(&subject, &harness.target, &harness.plan, &harness.scope);
        inputs.cancel_channel = CancelChannel::Pending;
        let report = harness.gate().admit(&inputs).expect("报告装配");
        assert!(
            !report
                .verdict(SafetyElement::Cancellation)
                .expect("第 7 条")
                .is_passed(),
            "「稍后会接上」不是已接上"
        );
    }

    #[test]
    fn a_disabled_emergency_stop_turns_the_safe_stop_element_red() {
        // 反证（要素 8 安全停止）：关掉紧急停止 = 没有停下路径。
        let harness = Harness::development();
        let gate = harness.gate().with_emergency_stop(EmergencyStopRules {
            enabled: false,
            ..EmergencyStopRules::default()
        });
        let subject = Subject::human("alice");
        let report = gate
            .admit(&inputs(
                &subject,
                &harness.target,
                &harness.plan,
                &harness.scope,
            ))
            .expect("报告装配");
        let verdict = report.verdict(SafetyElement::SafeStop).expect("第 8 条");
        assert_eq!(
            element_of(&verdict.to_error().expect("拒绝")),
            SafetyElement::SafeStop
        );
        assert!(
            verdict.reason().expect("原因").contains("紧急停止"),
            "{}",
            verdict.reason().expect("原因")
        );
    }

    #[test]
    fn production_refuses_a_disabled_circuit_breaker() {
        // 熔断路径是安全停止的另一半；生产上关不得过闸（开发环境不判）。
        let harness = Harness::with_environment(EnvironmentLevel::Production);
        let gate = harness.gate().with_circuit_breaker(CircuitBreakerRules {
            enabled: false,
            ..CircuitBreakerRules::default()
        });
        let subject = Subject::human("alice");
        let report = gate
            .admit(&inputs(
                &subject,
                &harness.target,
                &harness.plan,
                &harness.scope,
            ))
            .expect("报告装配");
        assert!(!report
            .verdict(SafetyElement::SafeStop)
            .expect("第 8 条")
            .is_passed());
    }

    #[test]
    fn a_target_already_inside_the_breaker_is_not_admitted() {
        // 反证（要素 8 的实测侧）：准入时刻就已越界，不得再往上装探针。
        let harness = Harness::development();
        let subject = Subject::human("alice");
        let mut inputs = inputs(&subject, &harness.target, &harness.plan, &harness.scope);
        inputs.observation = TargetObservation {
            target_cpu_percent: Some(95),
            max_pause_millis: None,
        };
        let report = harness.gate().admit(&inputs).expect("报告装配");
        let verdict = report.verdict(SafetyElement::SafeStop).expect("第 8 条");
        assert!(
            verdict.reason().expect("原因").contains("95%"),
            "{}",
            verdict.reason().expect("原因")
        );
    }

    #[test]
    fn one_refusal_does_not_short_circuit_the_other_seven() {
        // 计划要求的「逐个接线」在报告形状上的体现：同时 sabotage 两环，八条仍在。
        let harness = Harness::development();
        harness.sink.fail_next(4);
        let subject = Subject::human("alice");
        let mut inputs = inputs(&subject, &harness.target, &harness.plan, &harness.scope);
        inputs.now_millis = AT + 61_000;
        let report = harness
            .gate()
            .admit(&inputs)
            .expect("审计写失败也不得让报告装配失败（结论本身就是要拒）");
        assert_eq!(report.verdicts.len(), GATED_ELEMENTS);
        assert!(report.covers_all_elements());
        assert!(report.refusals().contains(&SafetyElement::OperationAudit));
        assert!(report.refusals().contains(&SafetyElement::Timeout));
        assert!(report.to_result().is_err());
    }

    #[test]
    fn every_cancel_reason_maps_onto_the_three_user_facing_routes() {
        // D-194：六值全映射，兜底**不**被硬塞进某一径。
        let mapped: Vec<(CancelReason, Option<CancellationRoute>)> = CancelReason::ALL
            .into_iter()
            .map(|reason| (reason, cancellation_route_of(reason)))
            .collect();
        assert_eq!(mapped.len(), 7);
        assert_eq!(
            cancellation_route_of(CancelReason::UserRequested),
            Some(CancellationRoute::UserRequested)
        );
        for reason in [
            CancelReason::TimedOut,
            CancelReason::BudgetExceeded,
            CancelReason::IdentityChanged,
            CancelReason::SecurityPolicy,
        ] {
            assert_eq!(
                cancellation_route_of(reason),
                Some(CancellationRoute::SystemTriggered),
                "{reason:?}"
            );
        }
        assert_eq!(
            cancellation_route_of(CancelReason::CollectorFault),
            Some(CancellationRoute::CollectorFault)
        );
        assert_eq!(
            cancellation_route_of(CancelReason::Unknown),
            None,
            "「没记录原因」不得被读成系统触发"
        );
        // 映射两侧的非人为了性质必须一致，否则报告口径会翻转。
        for (reason, route) in mapped {
            let Some(route) = route else { continue };
            assert_eq!(
                route.is_unilateral(),
                reason.is_unilateral(),
                "{reason:?} → {route:?}"
            );
        }
    }

    #[test]
    fn a_blind_circuit_verdict_does_not_claim_safety() {
        // 「没采到」不等于「没超限」：blind 位必须能被读出来。
        let rules = CircuitBreakerRules::default();
        let blind = judge_circuit(&rules, &TargetObservation::unobserved());
        assert_eq!(blind, CircuitVerdict::WithinThreshold { blind: true });
        assert_eq!(blind.label(), "BLIND");
        assert_eq!(
            judge_circuit(
                &rules,
                &TargetObservation {
                    target_cpu_percent: Some(10),
                    max_pause_millis: Some(1),
                }
            ),
            CircuitVerdict::WithinThreshold { blind: false }
        );
        assert_eq!(
            judge_circuit(
                &CircuitBreakerRules {
                    enabled: false,
                    ..CircuitBreakerRules::default()
                },
                &TargetObservation {
                    target_cpu_percent: Some(100),
                    max_pause_millis: None,
                }
            ),
            CircuitVerdict::Disabled
        );
    }

    #[test]
    fn a_tripped_breaker_names_the_signal_that_crossed() {
        let rules = CircuitBreakerRules::default();
        let tripped = judge_circuit(
            &rules,
            &TargetObservation {
                target_cpu_percent: Some(80),
                max_pause_millis: None,
            },
        );
        assert!(!tripped.may_continue());
        assert!(
            circuit_signal(&tripped).contains("80%"),
            "{}",
            circuit_signal(&tripped)
        );
        let paused = judge_circuit(
            &rules,
            &TargetObservation {
                target_cpu_percent: Some(1),
                max_pause_millis: Some(250),
            },
        );
        assert!(
            circuit_signal(&paused).contains("STW"),
            "{}",
            circuit_signal(&paused)
        );
    }

    #[test]
    fn emergency_stop_reports_the_audit_evidence_and_the_deadline() {
        let rules = EmergencyStopRules::default();
        let sink = Arc::new(MemoryAuditSink::new());
        let log = SecuredAuditLog::new(sink.clone());
        let event = AuditEvent::new(
            "alice",
            AuditAction::EmergencyStop,
            "jvm:1234",
            AuditOutcome::Allowed,
        );
        let recorded = log.record_emergency_stop(&event);
        assert_eq!(
            judge_emergency_stop(&rules, Some(&recorded), 1_000),
            EmergencyStopVerdict::Recorded {
                sequence: 1,
                // 内存 sink 永远报 `durable: false`：它做不了 `sync_all`，所以「已落盘」
                // 这项结论落不到它头上（不是测试造出来的值）。
                durable: false
            }
        );
        // 审计故障期间：停止照做、事件进缓冲（§16.4 第 2 条）。
        sink.fail_next(1);
        let buffered = log.record_emergency_stop(&event);
        let verdict = judge_emergency_stop(&rules, Some(&buffered), 1_000);
        assert!(matches!(
            verdict,
            EmergencyStopVerdict::Buffered { pending: 1, .. }
        ));
        assert!(verdict.is_compliant(), "延迟写入不等于不合规");
        assert!(matches!(
            judge_emergency_stop(&rules, Some(&buffered), 6_000),
            EmergencyStopVerdict::MissedDeadline { .. }
        ));
        assert!(
            !judge_emergency_stop(&rules, None, 1_000).is_compliant(),
            "没证据即没有停止路径"
        );
        assert_eq!(
            judge_emergency_stop(
                &EmergencyStopRules {
                    enabled: false,
                    ..EmergencyStopRules::default()
                },
                Some(&recorded),
                1_000
            )
            .label(),
            "REJECTED"
        );
    }

    #[test]
    fn a_denied_decision_is_still_written_to_the_audit_chain() {
        // 「全部操作有审计记录」包含被拒的操作：本层落结论线。
        let harness = Harness::development();
        let gate = SafetyGate::new(
            Arc::new(DenyAllAuthorization),
            Arc::new(jpa_security::DefaultPolicy),
            approved_store(&harness.target),
            Arc::new(SecuredAuditLog::new(harness.sink.clone())),
        );
        let report = gate
            .admit(&inputs(
                &harness.subject,
                &harness.target,
                &harness.plan,
                &harness.scope,
            ))
            .expect("报告装配");
        assert!(!report.is_admitted());
        let events = harness.sink.events();
        assert_eq!(events.len(), 1, "没有放行的判定线，只有一条结论线");
        assert_eq!(events[0].outcome, AuditOutcome::Denied);
        assert!(
            events[0]
                .detail
                .as_deref()
                .expect("结论线必须写清拒在哪一环")
                .contains("PERMISSION_CHECK"),
            "{:?}",
            events[0].detail
        );
        assert!(report.audit.event_ref.is_some());
    }

    #[test]
    fn the_risk_record_carries_the_assessment_version() {
        // 风险升降必须有版本号：事后复盘要能区分「走过七层引擎」与「只报了基础档」。
        let harness = Harness::development();
        let sink = harness.sink.clone();
        let gate = SafetyGate::new(
            Arc::new(GrantAll),
            Arc::new(jpa_security::DefaultPolicy),
            approved_store(&harness.target),
            Arc::new(SecuredAuditLog::new(sink.clone())),
        )
        .with_policy_engine(Arc::new(LayeredPolicyEngine::with_defaults()));
        let subject = Subject::human("alice");
        gate.admit(&inputs(
            &subject,
            &harness.target,
            &harness.plan,
            &harness.scope,
        ))
        .expect("报告装配");
        let events = sink.events();
        let risks: Vec<&str> = events
            .iter()
            .filter_map(|event| event.risk.as_ref())
            .map(|risk| risk.assessment_version.as_str())
            .collect();
        assert!(!risks.is_empty(), "闸门结论线必须带风险记录");
        assert!(
            risks.iter().all(|version| *version == "layered-policy-v1"),
            "挂了引擎就得用引擎的升降档：{risks:?}"
        );
    }

    #[test]
    fn gate_order_and_element_vocabulary_agree() {
        // 报告顺序与 §4.8 词表必须同源：一处改动就要在这里红。
        assert_eq!(GATED_ELEMENTS, SafetyElement::SPEC_TAGS.len());
        let labels: Vec<&str> = GATE_ORDER.iter().map(|e| e.label()).collect();
        assert_eq!(labels, SafetyElement::SPEC_TAGS.to_vec());
        assert_eq!(CancellationRoute::ALL.len(), 3);
        assert!(!SafetyElement::Unknown.is_gated());
    }
}
