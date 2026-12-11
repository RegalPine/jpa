//! §20.3 的探针管理 API：五个端点、四个动作、一条不落审计的放行都不存在。
//!
//! # 端点与动作的对应关系（一处规范分歧，登记偏差）
//!
//! `JPA-05-002 §19.3` 的探针生命周期有**五个**操作（declare/install/activate/stop/remove），
//! 而 §20.3 只给了**五个端点且没有 declare**（GET 列表、POST 装载、POST 激活、POST 停止、
//! DELETE 撤销）。本层的裁定：**装载即声明**——[`crate::probe::ProbeLifecycle::install`] 内部
//! 本来就先 `declare` 再交给 installer，API 面再开一个「只声明不装载」的口子等于允许
//! 创建一种「台账里有、agent 里没有、审计里什么都没发生」的探针。因此
//! [`ProbeAction`] 只有四值，`ProbeOperation::Declare` 不从 API 面暴露。
//!
//! # 为什么每个动作都必须先过审计再谈成功
//!
//! 计划 §Stage 7 的验收口径是「全部操作有审计记录与 `TargetImpact` 记录」。落到代码上
//! 只有一种写法成立：**记账失败 = 操作失败**（[`ProbeAuditLedger::record`] 返回 `Err` 时
//! 本层返回 [`AUDIT_RECORDING`](super::task_api::API_CONSTRAINTS) 拒绝）。反过来，
//! 「先执行、记账失败就吞掉」会留下一批已经在业务线程上生效、却在审计链上查不到的探针
//! ——那正是 §17.5 装载实验要抓的形状。
//!
//! 但**权限与影响评估必须在触碰 agent 之前**判完：先装再拒会把「拒了」变成「装了又没记」，
//! 拒绝比执行更不该有副作用。[`ProbeAction::touches_target`] 的四条动作每条都要求
//! 交来一条 [`TargetImpact`]，`None` 直接拒（`None` = 没评估，与「评估结果为零」不是一回事，
//! 见 `domain::diagnostic::TargetImpact` 的字段纪律）。
//!
//! # 装载时刻从台账取，不由调用方交
//!
//! `Stop`/`Remove`/`Activate` 的审计必填项包含**安装时间**（`§17.5` 十项第 6 条）。
//! 让调用方随手填一个时间戳就等于允许审计说谎，因此本层从
//! [`crate::probe::ProbeLifecycle::entry`] 的状态历史里回查**第一次进入 INSTALLED 的时刻**。
//! 查不到（装载失败过、从未装成）就让它成为一条不完整记录，由台账按 §17.5 拒收——
//! 失败方式落在审计侧，正是我们要的。

use serde::{Deserialize, Serialize};

use jpa_audit::event::AuditErrorInfo;
use jpa_audit::AuditOutcome;
use jpa_domain::diagnostic::{AuditRef, AuthorizationRef, TargetImpact};
use jpa_kernel::TaskId;

use crate::api::event_api::{Page, PageResult};
use crate::api::task_api::ApiRejection;
use crate::audit::{CollectionOverhead, ProbeAudit, ProbeAuditError, ProbeAuditLedger};
use crate::policy::{check_permission, PermissionCheck, TracePermission};
use crate::probe::{
    MethodProbe, ProbeController, ProbeId, ProbeInstaller, ProbeLifecycle, ProbeOperation,
    ProbeRemovalResult, ProbeState, StopOutcome,
};
use crate::SafetyElement;

/// §20.3 的五个端点（路径与 HTTP 方法逐字取原文顺序）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbeEndpoint {
    /// HTTP 方法
    pub http: &'static str,
    /// 路径模板
    pub path: &'static str,
    /// 对应的动作标签；`None` = 只读列表端点
    pub action: Option<&'static str>,
}

/// §20.3 端点表。
pub const PROBE_ENDPOINTS: [ProbeEndpoint; 5] = [
    ProbeEndpoint {
        http: "GET",
        path: "/api/v1/method-traces/{taskId}/probes",
        action: None,
    },
    ProbeEndpoint {
        http: "POST",
        path: "/api/v1/method-traces/{taskId}/probes",
        action: Some("INSTALL"),
    },
    ProbeEndpoint {
        http: "POST",
        path: "/api/v1/probes/{probeId}/activate",
        action: Some("ACTIVATE"),
    },
    ProbeEndpoint {
        http: "POST",
        path: "/api/v1/probes/{probeId}/stop",
        action: Some("STOP"),
    },
    ProbeEndpoint {
        http: "DELETE",
        path: "/api/v1/probes/{probeId}",
        action: Some("REMOVE"),
    },
];

/// API 面可发起的四种探针动作。
///
/// 它是 [`ProbeOperation`] 的**子集**而不是副本：四个变体直接映到生命周期词表，
/// 所以下面每一个方法都是转手，没有一套新的状态语义住在本层。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ProbeAction {
    /// 装载（§20.3 的 `POST .../probes`）
    Install,
    /// 激活（开始产事件）
    Activate,
    /// 停止（不再产事件，探针仍在）
    Stop,
    /// 撤销（探针拆除）
    Remove,
}

impl ProbeAction {
    /// 全 list（4 值 = §20.3 的四个写动作）。
    pub const ALL: [ProbeAction; 4] = [
        ProbeAction::Install,
        ProbeAction::Activate,
        ProbeAction::Stop,
        ProbeAction::Remove,
    ];

    /// 规范标签（与 `ProbeOperation` 的词表同源，不另立一套）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        self.to_operation().label()
    }

    /// 映射到生命周期动作。
    #[must_use]
    pub const fn to_operation(self) -> ProbeOperation {
        match self {
            ProbeAction::Install => ProbeOperation::Install,
            ProbeAction::Activate => ProbeOperation::Activate,
            ProbeAction::Stop => ProbeOperation::Stop,
            ProbeAction::Remove => ProbeOperation::Remove,
        }
    }

    /// `operate_probe` 能接的三种控制动作（装载需要 `ProbeInstaller`，只能走
    /// [`install_probe`]）。用单独类型而不是在运行时拒一个变体：接口就不能调错。
    #[must_use]
    pub const fn as_control(self) -> Option<ControlAction> {
        match self {
            ProbeAction::Install => None,
            ProbeAction::Activate => Some(ControlAction::Activate),
            ProbeAction::Stop => Some(ControlAction::Stop),
            ProbeAction::Remove => Some(ControlAction::Remove),
        }
    }

    /// 该动作需要的 §17.3 权限（复用 `required_permission`，本层不另立映射表）。
    #[must_use]
    pub const fn required_permission(self) -> TracePermission {
        crate::policy::required_permission(self.to_operation())
    }

    /// 是否会作用于目标 JVM（四条动作全都会，因此 `TargetImpact` 一条都不能缺）。
    ///
    /// 这个函数存在的意义是**反证**：用例断言它对四个动作恒为真，于是
    /// 「新增一个不碰目标的写动作」会在这一条用例上红，而不是悄悄少一份影响记录。
    #[must_use]
    pub const fn touches_target(self) -> bool {
        // Declare 不在本层词表里（见模块头），因此四个动作全部命中 `touches_target`。
        self.to_operation().touches_target()
    }

    /// 反查标签；读不回就是 `None`（不兜底成 `Install`——把未知标签当成一个真动作
    /// 等于凭空多出一个可调用入口）。
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.label() == text)
    }
}

/// 控制类动作（激活 / 停止 / 撤销）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ControlAction {
    /// 激活
    Activate,
    /// 停止
    Stop,
    /// 撤销
    Remove,
}

impl ControlAction {
    /// 全 list（3 值）。
    pub const ALL: [ControlAction; 3] = [
        ControlAction::Activate,
        ControlAction::Stop,
        ControlAction::Remove,
    ];

    /// 对应的生命周期动作。
    #[must_use]
    pub const fn to_operation(self) -> ProbeOperation {
        match self {
            ControlAction::Activate => ProbeOperation::Activate,
            ControlAction::Stop => ProbeOperation::Stop,
            ControlAction::Remove => ProbeOperation::Remove,
        }
    }

    /// 规范标签。
    #[must_use]
    pub const fn label(self) -> &'static str {
        self.to_operation().label()
    }

    /// 回到 API 词表。
    #[must_use]
    pub const fn action(self) -> ProbeAction {
        match self {
            ControlAction::Activate => ProbeAction::Activate,
            ControlAction::Stop => ProbeAction::Stop,
            ControlAction::Remove => ProbeAction::Remove,
        }
    }

    /// 是否会作用于目标 JVM。
    #[must_use]
    pub const fn touches_target(self) -> bool {
        self.to_operation().touches_target()
    }
}

/// 一次探针操作的公共入参。
///
/// 三个时刻分开给：`session_started_at_millis` 供会话级超时判定、
/// `issued_at_millis`/`answered_at_millis` 供操作级超时判定（迟到应答**不得**记成成功，
/// 见 `probe::lifecycle` 的双层超时）。不由本层取 `now()`：那样用例无法复现。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeCall {
    /// 操作人（进审计时脱敏）
    pub operator: String,
    /// 出示的 §17.3 权限集
    pub granted: Vec<TracePermission>,
    /// 关联任务（`None` = 单探针操作）
    pub task_id: Option<TaskId>,
    /// 授权引用（§17.5 第 5 项）。成功档的记录必须有它：
    /// `AuditOutcome::Allowed` 不需要人工关注，于是「有授权痕迹」只能由本字段提供，
    /// 拿不出来就落不了账——而不是编一个 ID。
    pub authorization: Option<AuthorizationRef>,
    /// 目标影响记录（`None` = 未评估，四个动作一律拒）
    pub impact: Option<TargetImpact>,
    /// 采集开销（`None` = 未测；`Stop`/`Remove` 是结账点，缺它记录不完整）
    pub overhead: Option<CollectionOverhead>,
    /// 事件丢弃量（`None` = 未测，**不是** 零）
    pub dropped_events: Option<u64>,
    /// 会话起点
    pub session_started_at_millis: i64,
    /// 指令发出时刻
    pub issued_at_millis: i64,
    /// 应答时刻
    pub answered_at_millis: i64,
}

impl ProbeCall {
    /// 三个时刻同值的最小构造（权限与影响都留空，由调用方显式补齐）。
    #[must_use]
    pub fn at(operator: impl Into<String>, granted: Vec<TracePermission>, now_millis: i64) -> Self {
        Self {
            operator: operator.into(),
            granted,
            task_id: None,
            authorization: None,
            impact: None,
            overhead: None,
            dropped_events: None,
            session_started_at_millis: now_millis,
            issued_at_millis: now_millis,
            answered_at_millis: now_millis,
        }
    }

    /// 本次操作影响的动作在审计里的必填检查由 [`ProbeAudit::required_fields`] 负责，
    /// 这里只交出权限切片。
    #[must_use]
    pub fn permissions(&self) -> &[TracePermission] {
        &self.granted
    }
}

/// 一次探针动作的成功回执（§20.3 的响应体）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeActionReport {
    /// 动作标签
    pub action: &'static str,
    /// 探针标识
    pub probe_id: String,
    /// 动作后的台账状态
    pub state_after: &'static str,
    /// 审计结果档
    pub outcome: &'static str,
    /// 审计落点（缺了它这条操作就回查不到）
    pub audit: AuditRef,
    /// 本次是否真的动了目标（幂等空操作为 `false`）
    pub executed: bool,
    /// 是否随附了一条目标影响记录
    pub impact_recorded: bool,
    /// 移除后仍报出的残留事件数（非撤销动作为 0，且 0 的含义是「本次没有撤销」）
    pub residual_events: u64,
}

impl ProbeActionReport {
    /// 是否干净：落了审计、动了目标、没有残留。
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.audit.event_ref.is_some() && self.residual_events == 0
    }
}

/// 生命周期返回的错误统一按「任务态不成立」上抛。
///
/// 保留原错误的 kind / exit_code 而不是重新包一个：上层要能区分
/// 「探针不存在」（TargetNotFound）与「非法状态转变」（拒），压成一句
/// 「操作失败」就丢掉了唯一的诊断线索。
fn state_rejection(error: crate::TraceError) -> ApiRejection {
    ApiRejection::new("TASK_STATE_VALIDATION", error)
}

/// 装载前的三道硬闸：§17.3 权限 + §4.8 影响记录 + 结账字段齐备。
fn pre_gate(action: ProbeAction, call: &ProbeCall) -> Result<(), ApiRejection> {
    match check_permission(call.permissions(), action.to_operation()) {
        PermissionCheck::Granted { .. } => {}
        PermissionCheck::Missing { permission } => {
            return Err(ApiRejection::from_element(
                SafetyElement::PermissionCheck,
                format!(
                    "{} 需要权限 {}，本次未出示（§17.3 七项独立管理，另一项权限顶不了）",
                    action.label(),
                    permission.label()
                ),
            ));
        }
        PermissionCheck::Unmappable { operation } => {
            return Err(ApiRejection::from_element(
                SafetyElement::PermissionCheck,
                format!("动作 {} 映不到任何权限，按最严拒", operation.label()),
            ));
        }
    }
    if action.touches_target() && call.impact.is_none() {
        return Err(ApiRejection::from_element(
            SafetyElement::ImpactAssessment,
            format!(
                "{} 会作用于目标 JVM 却没交影响记录：`None` 是「没评估」而不是「无影响」，\
                 没有评估结论的操作不允许落到业务线程上",
                action.label()
            ),
        ));
    }
    // 结账字段必须在**动手之前**齐备：`Stop`/`Remove` 的审计必填开销与丢弃量，
    // 如果等执行完才发现缺项，目标侧已经被改了而这次操作又记不上——那正是最坏的
    // 「拒了但己生效」。这里先拒，agent 一次也不会被碰到。
    if action.to_operation().closes_collection()
        && (call.overhead.is_none_or(|item| !item.is_measured())
            || call.dropped_events.is_none()
            || call.authorization.is_none())
    {
        return Err(ApiRejection::from_element(
            SafetyElement::OperationAudit,
            format!(
                "{} 是采集面的结账点，必须事先备齐「已测开销 / 丢弃量 / 授权引用」三项\
                 （缺任何一项都记不出一条完整的 §17.5 记录），故未下发指令",
                action.label()
            ),
        ));
    }
    Ok(())
}

/// 把一条已回填完的审计落账，失败即转成 `AUDIT_RECORDING` 拒绝。
///
/// 拒绝理由直接用台账自己给出的缺项清单，而不是本层再猜一个「记录不完整」：
/// 「缺哪一项」是 §17.5 实验要回答的东西，也是修代码时的唯一入口。
fn commit_audit(
    ledger: &mut ProbeAuditLedger,
    audit: ProbeAudit,
) -> Result<AuditRef, ApiRejection> {
    let probe_id = audit.probe_id.clone();
    let operation = audit.operation.label();
    ledger.record(audit).map_err(|error| {
        let reason = match &error {
            ProbeAuditError::Incomplete { missing } => format!("缺记录项 {missing:?}"),
            ProbeAuditError::SinkRejected { reason } => format!("审计链拒收：{reason}"),
        };
        ApiRejection::from_element(
            SafetyElement::OperationAudit,
            format!(
                "{operation} 的审计未能落账（探针 {probe_id}，{reason}）——\
                 一条记不住的探针操作必须当作失败，否则目标侧被改了而审计链上一片空白",
            ),
        )
    })
}

/// 回填与目标相关的快照字段（四个动作同构，抽出一处避免三份写法漂移）。
fn with_snapshot(mut audit: ProbeAudit, call: &ProbeCall) -> ProbeAudit {
    if let Some(impact) = call.impact.clone() {
        audit = audit.with_impact(impact);
    }
    if let Some(task_id) = call.task_id {
        audit = audit.with_task(task_id);
    }
    if let Some(authorization) = call.authorization.clone() {
        audit = audit.with_authorization(authorization);
    }
    audit.overhead = call.overhead;
    audit.dropped_events = call.dropped_events;
    audit
}

/// §20.3 第 2 个端点：装载探针。
///
/// 失败也审计：装载失败是一条 `FAILURE` 记录，而不是一句抛出的错误——
/// §17.5 的装载失败实验要回答的是「目标 JVM 现在还活着吗、装上去的东西拆干净了吗」，
/// 只抛不记就答不上后半句。
pub fn install_probe<I>(
    lifecycle: &ProbeLifecycle,
    installer: &I,
    ledger: &mut ProbeAuditLedger,
    probe: &MethodProbe,
    call: &ProbeCall,
) -> Result<ProbeActionReport, ApiRejection>
where
    I: ProbeInstaller + ?Sized,
{
    pre_gate(ProbeAction::Install, call)?;
    let mut audit = with_snapshot(
        ProbeAudit::open(
            ProbeOperation::Install,
            probe,
            &call.operator,
            call.permissions(),
            call.answered_at_millis,
        ),
        call,
    );

    let result = lifecycle.install(installer, probe.clone(), call.answered_at_millis);
    match result {
        Err(error) => {
            audit.outcome = AuditOutcome::Failed;
            audit.failure = Some(AuditErrorInfo::new(
                "INSTALL_FAILED",
                "PROBE_INSTALL",
                error.summary().to_string(),
                "probe.install",
                error.is_retryable(),
                "diagnostics.probe",
            ));
            commit_audit(ledger, audit)?;
            Err(state_rejection(error))
        }
        Ok(result) => {
            let unsupported = result.grade == jpa_domain::capability::SupportGrade::Unsupported;
            // 回执自洽性只有一处判定：`ProbeLifecycle::install` 已按 `is_well_formed()`
            // 拒过不可信数字，本层再判一次就是同一件事两处措辞（且永远为假）。
            // 真出现回填失败，这条记录会缺 INSTALL_TIME 而由台账在 `commit_audit`
            // 里按缺项拒收——不完整的出口只有一个，就是审计侧。
            let _ = audit.apply_install(&result, call.answered_at_millis);
            audit.outcome = if unsupported {
                AuditOutcome::PartiallyAllowed
            } else {
                AuditOutcome::Allowed
            };
            if unsupported {
                audit.note = Some(
                    "结构性不支持：无 -g / 无 LineNumberTable，不是失败也不是可重试项".to_string(),
                );
            }
            let audit_ref = commit_audit(ledger, audit)?;
            let state_after = lifecycle
                .entry(&probe.id)
                .map(|entry| entry.state())
                .unwrap_or(ProbeState::Unknown);
            Ok(ProbeActionReport {
                action: ProbeAction::Install.label(),
                probe_id: probe.id.as_str().to_string(),
                state_after: state_after.label(),
                outcome: if unsupported {
                    "PARTIAL_SUCCESS"
                } else {
                    "SUCCESS"
                },
                audit: audit_ref,
                executed: true,
                impact_recorded: true,
                residual_events: 0,
            })
        }
    }
}

/// §20.3 第 3~5 个端点：激活 / 停止 / 撤销。
///
/// 探针声明一律从台账取（`entry`），不接受调用方递来的副本：那会让审计里记着一份
/// 与台账不符的方法身份。「装的是 A、记的是 B」在审计链上是最坏的一种说谎。
pub fn operate_probe<C>(
    lifecycle: &ProbeLifecycle,
    controller: &C,
    ledger: &mut ProbeAuditLedger,
    action: ControlAction,
    probe_id: &ProbeId,
    call: &ProbeCall,
) -> Result<ProbeActionReport, ApiRejection>
where
    C: ProbeController + ?Sized,
{
    pre_gate(action.action(), call)?;
    let entry = lifecycle.entry(probe_id).ok_or_else(|| {
        ApiRejection::from_element(
            SafetyElement::ImpactAssessment,
            format!("探针 {probe_id} 不在台账里，{} 无从执行", action.label()),
        )
    })?;
    // 安装时间从台账的状态历史回查，不由调用方递交：让写审计的人自选时间戳，
    // §17.5 第 6 项就只是形式存在。查不到（从未装成）会让这条记录不完整，
    // 随后由台账拒收——失败落在审计侧而不是被一个假时间掩盖。
    let installed_at = entry
        .history
        .iter()
        .find(|(state, _)| *state == ProbeState::Installed)
        .map(|(_, at)| *at);
    let mut audit = with_snapshot(
        ProbeAudit::open(
            action.to_operation(),
            &entry.probe,
            &call.operator,
            call.permissions(),
            call.answered_at_millis,
        ),
        call,
    );
    audit.installed_at_millis = installed_at;

    let (outcome, executed, residual_events) = match action {
        ControlAction::Activate => match lifecycle.activate(
            controller,
            probe_id,
            call.session_started_at_millis,
            call.issued_at_millis,
            call.answered_at_millis,
        ) {
            Ok(()) => (AuditOutcome::Allowed, true, 0_u64),
            Err(error) => {
                fill_failure(&mut audit, &error, "ACTIVATE_FAILED", "probe.activate");
                commit_audit(ledger, audit)?;
                return Err(state_rejection(error));
            }
        },
        ControlAction::Stop => match lifecycle.stop(
            controller,
            probe_id,
            call.issued_at_millis,
            call.answered_at_millis,
        ) {
            Ok(StopOutcome::Stopped) => (AuditOutcome::Allowed, true, 0_u64),
            // 幂等空操作：已在 STOPPED/REMOVED/UNSUPPORTED 时不再向 agent 发第二条 stop。
            // 记 `PARTIAL_SUCCESS` 而不是 `SUCCESS`——一次「什么都没做」的操作谎报成功，
            // 事后就查不出「到底停了几次、哪次是真停」。
            Ok(StopOutcome::Noop(state)) => {
                audit.note = Some(format!("stop=IDEMPOTENT_NOOP state={}", state.label()));
                (AuditOutcome::PartiallyAllowed, false, 0_u64)
            }
            Err(error) => {
                fill_failure(&mut audit, &error, "STOP_FAILED", "probe.stop");
                commit_audit(ledger, audit)?;
                return Err(state_rejection(error));
            }
        },
        ControlAction::Remove => match lifecycle.remove(
            controller,
            probe_id,
            call.issued_at_millis,
            call.answered_at_millis,
        ) {
            Ok(report) => {
                audit.apply_removal(
                    &ProbeRemovalResult {
                        probe_id: report.probe_id.as_str().to_string(),
                        removed: report.removed,
                        residual_events: report.residual_events,
                        state_after: report.state_after,
                        notes: None,
                    },
                    call.answered_at_millis,
                );
                // 幂等空操作不能伪造一个新的撤销时刻，也不能留空（一次成功的撤销
                // 按 §17.5 第 7 项是必填）：回查台账里真正撤下的那一刻。这条记录
                // 说的是「它何时被撤」，而不是「它何时被再问一次」。
                if !report.removed {
                    audit.removed_at_millis = entry
                        .history
                        .iter()
                        .find(|(state, _)| *state == ProbeState::Removed)
                        .map(|(_, at)| *at);
                }
                (
                    if report.removed {
                        AuditOutcome::Allowed
                    } else {
                        AuditOutcome::PartiallyAllowed
                    },
                    report.removed,
                    report.residual_events,
                )
            }
            Err(error) => {
                fill_failure(&mut audit, &error, "REMOVE_FAILED", "probe.remove");
                commit_audit(ledger, audit)?;
                return Err(state_rejection(error));
            }
        },
    };
    audit.outcome = outcome;
    let outcome_label = outcome.label();
    let state_after = lifecycle
        .entry(probe_id)
        .map(|current| current.state())
        .unwrap_or(ProbeState::Unknown);
    let audit_ref = commit_audit(ledger, audit)?;
    Ok(ProbeActionReport {
        action: action.label(),
        probe_id: probe_id.as_str().to_string(),
        state_after: state_after.label(),
        outcome: outcome_label,
        audit: audit_ref,
        executed,
        impact_recorded: call.impact.is_some(),
        residual_events,
    })
}

/// 失败档的审计回填（三个动作共用一份写法，避免三处字段各填各的）。
fn fill_failure(audit: &mut ProbeAudit, error: &crate::TraceError, code: &str, stage: &str) {
    audit.outcome = AuditOutcome::Failed;
    audit.failure = Some(AuditErrorInfo::new(
        code,
        "PROBE_CONTROL",
        error.summary().to_string(),
        stage,
        error.is_retryable(),
        "diagnostics.probe",
    ));
}

/// `Stop`/`Remove` 之后仍留在业务线程上的探针（§20.3 的 GET 列表要能回答「还剩几个」）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeRow {
    /// 探针标识
    pub probe_id: String,
    /// 当前状态标签
    pub state: &'static str,
    /// 支持度档
    pub grade: &'static str,
    /// 是否仍在产事件
    pub producing: bool,
    /// 是否仍需在目标侧撤销
    pub needs_removal: bool,
}

/// 探针列表的一页 + 台账清点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeListPage {
    /// 分页结果
    pub page: PageResult<ProbeRow>,
    /// 按状态汇总的条数（顺序与 `ProbeState::ALL` 一致，不受分页影响）
    pub counts: Vec<(&'static str, u64)>,
    /// 仍在产事件的探针数
    pub producing: u64,
}

/// §20.3 第 1 个端点：任务作用域下的探针列表。
///
/// 只读，因此没有权限与审计闸门（§17.3 的七项权限里 `LIST` 一类不改变目标状态，
/// 本层刻意不给它开口子：列不到就让它列，读一个状态不该要求出示装载权限）。
/// `counts` 取自**全量**台账而不是本页，否则一次分页会让「还剩几个探针」随页码变化。
#[must_use]
pub fn list_probes(lifecycle: &ProbeLifecycle, page: Page) -> ProbeListPage {
    let snapshot = lifecycle.snapshot();
    let producing: Vec<String> = lifecycle
        .producing()
        .iter()
        .map(|probe_id| probe_id.as_str().to_string())
        .collect();
    let rows: Vec<ProbeRow> = snapshot
        .iter()
        .map(|(probe_id, state)| ProbeRow {
            probe_id: probe_id.clone(),
            state: state.label(),
            grade: lifecycle
                .entry(&ProbeId::new(probe_id.clone()))
                .map(|entry| entry.probe.grade.label())
                .unwrap_or("UNKNOWN"),
            producing: producing.iter().any(|item| item == probe_id),
            needs_removal: !matches!(state, ProbeState::Removed | ProbeState::Unsupported),
        })
        .collect();
    let counts = ProbeState::ALL
        .iter()
        .map(|state| {
            (
                state.label(),
                snapshot.values().filter(|at| *at == state).count() as u64,
            )
        })
        .collect();
    ProbeListPage {
        page: paginate_rows(rows, page),
        counts,
        producing: producing.len() as u64,
    }
}

/// 列表分页（复用 `event_api` 的同一件分页器语义，不另写一套边界）。
fn paginate_rows(rows: Vec<ProbeRow>, page: Page) -> PageResult<ProbeRow> {
    let limit = usize::try_from(page.clamp_limit()).unwrap_or(usize::MAX);
    let start = usize::try_from(page.offset).unwrap_or(usize::MAX);
    let total_matched = rows.len() as u64;
    let items = if start >= rows.len() {
        Vec::new()
    } else {
        rows[start..rows.len().min(start.saturating_add(limit))].to_vec()
    };
    let end = start.saturating_add(items.len());
    let has_more = (end as u64) < total_matched;
    PageResult {
        items,
        offset: page.offset,
        limit: page.clamp_limit(),
        total_matched,
        has_more,
        next_offset: has_more.then_some(end as u64),
    }
}

/// 一次全量安全停止（§17.5 的「安全停止」实验在 API 面的入口）。
///
/// 台账里每个仍在产事件的探针都留下一条 `Remove` 记录，**部分失败不中断其余**：
/// 一个停不下来的探针不能阻止其他探针被撤下。聚合回执按 `stop_all` 报回的总数交出，
/// 本层不把它按探针摊平——摊平出来的每探针数字都是猜的。
pub fn stop_all_probes<C>(
    lifecycle: &ProbeLifecycle,
    controller: &C,
    ledger: &mut ProbeAuditLedger,
    call: &ProbeCall,
) -> Result<StopAllReport, ApiRejection>
where
    C: ProbeController + ?Sized,
{
    pre_gate(ProbeAction::Remove, call)?;
    let sweep = lifecycle.producing();
    let report = match lifecycle.stop_all(controller, call.answered_at_millis) {
        Ok(report) => report,
        Err(error) => return Err(state_rejection(error)),
    };
    let mut rows = Vec::new();
    for probe_id in &sweep {
        let Some(entry) = lifecycle.entry(probe_id) else {
            rows.push(StopRow {
                probe_id: probe_id.as_str().to_string(),
                state_after: "UNKNOWN",
                outcome: "UNKNOWN",
                audited: false,
                error: Some("台账里已查不到该探针".to_string()),
            });
            continue;
        };
        let mut audit = with_snapshot(
            ProbeAudit::open(
                ProbeOperation::Remove,
                &entry.probe,
                &call.operator,
                call.permissions(),
                call.answered_at_millis,
            ),
            call,
        );
        audit.installed_at_millis = entry
            .history
            .iter()
            .find(|(state, _)| *state == ProbeState::Installed)
            .map(|(_, at)| *at);
        let failed = report
            .failed
            .iter()
            .find(|(id, _, _)| id == probe_id)
            .map(|(_, summary, _)| summary.clone());
        let state_after = entry.state();
        if state_after == ProbeState::Removed {
            audit.removed_at_millis = Some(call.answered_at_millis);
        }
        // 残留事件数在 `stop_all` 里只有**聚合**值。把它按探针摊平就是凭空分配
        // （三个探针分到 5 条残留，哪个是真的？）；这里只记下聚合值与
        // 「不按探针归因」这个事实，残留的真正定位属于采集侧的每探针计数。
        audit.note = Some(format!(
            "safe_stop=residual_aggregate={} per_probe=NOT_ATTRIBUTABLE",
            report.residual_events
        ));
        audit.outcome = if failed.is_some() {
            AuditOutcome::Failed
        } else {
            AuditOutcome::Allowed
        };
        if let Some(summary) = &failed {
            audit.failure = Some(AuditErrorInfo::new(
                "SAFE_STOP_INCOMPLETE",
                "PROBE_CONTROL",
                summary.clone(),
                "probe.stop_all",
                true,
                "diagnostics.probe",
            ));
        }
        // 一条记不上的停止记录不能反过来阻止其余探针继续撤下：这里降级为「未落账」行，
        // 由 `StopAllReport::unaudited` 交出去，而不是让整次清扫半途返回。
        let outcome_label = audit.outcome.label();
        let audited = commit_audit(ledger, audit).is_ok();
        rows.push(StopRow {
            probe_id: probe_id.as_str().to_string(),
            state_after: state_after.label(),
            outcome: outcome_label,
            audited,
            error: failed,
        });
    }
    Ok(StopAllReport {
        swept: sweep.len() as u64,
        stopped: report.stopped.len() as u64,
        already_quiet: report.already_quiet.len() as u64,
        failed: report.failed.len() as u64,
        residual_events: report.residual_events,
        rows,
    })
}

/// 全量停止里一条探针的回执。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopRow {
    /// 探针标识
    pub probe_id: String,
    /// 停止后的台账状态
    pub state_after: &'static str,
    /// 审计结果档
    pub outcome: &'static str,
    /// 是否已落账（`false` = 记录不完整，必须单独披露）
    pub audited: bool,
    /// 停不下来的原因
    pub error: Option<String>,
}

/// 一次全量安全停止的聚合回执。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopAllReport {
    /// 本次清点到的在产探针数
    pub swept: u64,
    /// 真正停下来的
    pub stopped: u64,
    /// 本来就不产事件的（幂等计入，不算失败）
    pub already_quiet: u64,
    /// 停不下来的
    pub failed: u64,
    /// 移除后仍报出的残留事件总数（聚合值，不按探针摊平）
    pub residual_events: u64,
    /// 逐探针回执
    pub rows: Vec<StopRow>,
}

impl StopAllReport {
    /// 目标侧是否已无遗留（停失败为零且无残留事件）。
    #[must_use]
    pub fn is_quiet(&self) -> bool {
        self.failed == 0 && self.residual_events == 0
    }

    /// 未落账的记录条数（§17.5 要求「每条操作都可回查」，这一栗非零就是缺陷）。
    #[must_use]
    pub fn unaudited(&self) -> u64 {
        self.rows.iter().filter(|row| !row.audited).count() as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::audit::PROBE_AUDIT_FIELDS;
    use crate::probe::{MethodEventKind, ProbeInstallResult, SamplingStrategy};
    use crate::target::JvmTarget;
    use jpa_domain::class::ClassIdentity;
    use jpa_domain::diagnostic::ImpactSeverity;
    use jpa_domain::method::MethodIdentity;
    use jpa_kernel::{JpaError, JvmInstanceId};
    use jpa_security::EnvironmentLevel;
    use std::sync::atomic::{AtomicUsize, Ordering};

    const NOW: i64 = 1_700_000_000_000;

    fn instance() -> JvmInstanceId {
        JvmInstanceId::parse("01a241da-44cf-71d8-a355-1ee70e81f7db").expect("固定 UUID")
    }

    fn target() -> JvmTarget {
        JvmTarget::identified(
            1234,
            instance(),
            NOW,
            501,
            "com.example.OrderService",
            EnvironmentLevel::Development,
        )
    }

    fn probe(name: &str) -> MethodProbe {
        let target = target();
        let method = MethodIdentity {
            class_identity: ClassIdentity {
                jvm_instance_id: target.instance_id.expect("构造时已带身份"),
                class_loader_id: None,
                internal_name: "com/example/OrderService".to_string(),
                definition_version: Some(1),
            },
            name: name.to_string(),
            descriptor: Some("()V".to_string()),
        };
        MethodProbe::declare(
            target,
            method,
            vec![MethodEventKind::Entry],
            SamplingStrategy::RateLimited {
                max_events_per_sec: 100,
            },
            NOW,
        )
    }

    /// 已评估的影响记录（`is_evaluated()` 要求严重度落定 + 停顿判定存在）。
    fn impact() -> TargetImpact {
        TargetImpact {
            severity: ImpactSeverity::High,
            may_pause_target: Some(false),
            affected_threads: Some(1),
            estimated_bytes: Some(1_024),
            estimated_duration_ms: Some(60_000),
            authorized_risk_tier: Some("R2".to_string()),
            notes: Some("方法追踪：按 §4.8 评为高影响".to_string()),
        }
    }

    fn authorization() -> AuthorizationRef {
        AuthorizationRef {
            token_ref: Some("tok-1".to_string()),
            approval_ref: None,
            policy_version: Some("p7r1".to_string()),
        }
    }

    fn overhead() -> CollectionOverhead {
        CollectionOverhead {
            added_micros_per_invocation: Some(12),
            peak_buffer_bytes: Some(4_096),
            events_per_second: Some(80),
            retransform_count: Some(1),
        }
    }

    fn call(granted: Vec<TracePermission>) -> ProbeCall {
        ProbeCall {
            authorization: Some(authorization()),
            impact: Some(impact()),
            ..ProbeCall::at("ops@example.com", granted, NOW)
        }
    }

    fn full_granted() -> Vec<TracePermission> {
        vec![
            TracePermission::Create,
            TracePermission::Install,
            TracePermission::Stop,
            TracePermission::Remove,
        ]
    }

    #[derive(Default)]
    struct FakeInstaller {
        calls: AtomicUsize,
        fail: bool,
        ill_formed: bool,
    }

    impl ProbeInstaller for FakeInstaller {
        fn install(&self, probe: &MethodProbe) -> Result<ProbeInstallResult, crate::TraceError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                return Err(JpaError::timeout("agent 未应答"));
            }
            Ok(ProbeInstallResult {
                probe_id: probe.id.as_str().to_string(),
                installed_count: if self.ill_formed { 7 } else { 1 },
                unsupported_count: 0,
                installed_methods: vec![probe.method.clone()],
                grade: jpa_domain::capability::SupportGrade::Supported,
                notes: None,
            })
        }
    }

    #[derive(Default)]
    struct FakeController {
        activate: AtomicUsize,
        stop: AtomicUsize,
        remove: AtomicUsize,
        fail_stop: bool,
        residual: u64,
    }

    impl FakeController {
        fn counts(&self) -> (usize, usize, usize) {
            (
                self.activate.load(Ordering::SeqCst),
                self.stop.load(Ordering::SeqCst),
                self.remove.load(Ordering::SeqCst),
            )
        }
    }

    impl ProbeController for FakeController {
        fn activate(&self, _probe_id: &str) -> Result<(), crate::TraceError> {
            self.activate.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn stop(&self, _probe_id: &str) -> Result<(), crate::TraceError> {
            self.stop.fetch_add(1, Ordering::SeqCst);
            if self.fail_stop {
                return Err(JpaError::timeout("stop 未在时限内应答"));
            }
            Ok(())
        }

        fn remove(&self, probe_id: &str) -> Result<ProbeRemovalResult, crate::TraceError> {
            self.remove.fetch_add(1, Ordering::SeqCst);
            Ok(ProbeRemovalResult {
                probe_id: probe_id.to_string(),
                removed: true,
                residual_events: self.residual,
                state_after: ProbeState::Removed,
                notes: None,
            })
        }
    }

    /// 结账动作共用的入参（开销与丢弃量都已备齐）。
    fn settlement_call() -> ProbeCall {
        let mut call = call(full_granted());
        call.overhead = Some(overhead());
        call.dropped_events = Some(0);
        call
    }

    /// 装好一个 ACTIVE 探针（装载 + 激活两步都走 API 面，不绕过闸门）。
    fn active_probe(
        lifecycle: &ProbeLifecycle,
        ledger: &mut ProbeAuditLedger,
        name: &str,
    ) -> MethodProbe {
        let installer = FakeInstaller::default();
        let controller = FakeController::default();
        let probe = probe(name);
        install_probe(lifecycle, &installer, ledger, &probe, &call(full_granted()))
            .expect("装载应成功");
        operate_probe(
            lifecycle,
            &controller,
            ledger,
            ControlAction::Activate,
            &probe.id,
            &settlement_call(),
        )
        .expect("激活应成功");
        probe
    }

    /// 同一套授权与影响、但时刻推后的结账入参。
    /// 专门用来证明「幂等空操作不会盖一个新的撤销时刻」——两个时刻相同就证不出这件事。
    fn later_settlement(at: i64) -> ProbeCall {
        let mut call = settlement_call();
        call.session_started_at_millis = at;
        call.issued_at_millis = at;
        call.answered_at_millis = at;
        call
    }

    #[test]
    fn the_five_endpoints_are_four_writes_and_one_read() {
        let http: Vec<&str> = PROBE_ENDPOINTS
            .iter()
            .map(|endpoint| endpoint.http)
            .collect();
        assert_eq!(http, ["GET", "POST", "POST", "POST", "DELETE"]);
        let actions: Vec<Option<&str>> = PROBE_ENDPOINTS
            .iter()
            .map(|endpoint| endpoint.action)
            .collect();
        assert_eq!(
            actions,
            vec![
                None,
                Some("INSTALL"),
                Some("ACTIVATE"),
                Some("STOP"),
                Some("REMOVE")
            ]
        );
        assert_eq!(ProbeAction::ALL.len(), 4);
        assert_eq!(ControlAction::ALL.len(), 3);
        for action in ProbeAction::ALL {
            assert_eq!(ProbeAction::parse(action.label()), Some(action));
        }
    }

    #[test]
    fn no_api_action_declares_a_probe_without_installing_it() {
        // §20.3 没有 declare 端点：本层的四个动作全部碰目标，因此全部要影响记录。
        assert!(ProbeAction::ALL
            .iter()
            .all(|action| action.touches_target()));
        assert!(ControlAction::ALL
            .iter()
            .all(|action| action.touches_target()));
        assert_eq!(ProbeAction::parse("DECLARE"), None);
        assert_eq!(ProbeAction::Install.as_control(), None);
        assert_eq!(
            ProbeAction::ALL
                .iter()
                .filter(|action| action.to_operation() == ProbeOperation::Declare)
                .count(),
            0
        );
    }

    #[test]
    fn every_action_needs_its_own_permission_and_nothing_else() {
        // §17.3 七项独立管理：给 Remove 权限不能用来装载。
        let lifecycle = ProbeLifecycle::new();
        let installer = FakeInstaller::default();
        let mut ledger = ProbeAuditLedger::local();
        let mut call = call(vec![TracePermission::Remove]);
        call.impact = None;
        let rejected = install_probe(&lifecycle, &installer, &mut ledger, &probe("m"), &call)
            .expect_err("只给了 Remove 权限不能装载");
        assert_eq!(rejected.constraint, "PERMISSION_VALIDATION");
        assert_eq!(
            installer.calls.load(Ordering::SeqCst),
            0,
            "拒绝不得触碰 agent"
        );
        assert!(ledger.records().is_empty(), "被拒的请求不进探针台账");
    }

    #[test]
    fn a_target_touching_action_without_an_impact_record_is_refused() {
        let lifecycle = ProbeLifecycle::new();
        let installer = FakeInstaller::default();
        let mut ledger = ProbeAuditLedger::local();
        let mut call = call(full_granted());
        call.impact = None;
        let rejected = install_probe(&lifecycle, &installer, &mut ledger, &probe("m"), &call)
            .expect_err("没有影响记录就不允许动目标");
        assert_eq!(rejected.constraint, "TARGET_IDENTITY_VALIDATION");
        assert_eq!(installer.calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_successful_install_lands_a_complete_record() {
        let lifecycle = ProbeLifecycle::new();
        let installer = FakeInstaller::default();
        let mut ledger = ProbeAuditLedger::local();
        let report = install_probe(
            &lifecycle,
            &installer,
            &mut ledger,
            &probe("m"),
            &call(full_granted()),
        )
        .expect("装载应成功");
        assert_eq!(report.action, "INSTALL");
        assert_eq!(report.state_after, "INSTALLED");
        assert!(report.is_clean());
        assert_eq!(ledger.records().len(), 1);
        assert!(
            ledger.records()[0].missing_fields().is_empty(),
            "成功记录不得缺项：{:?}",
            ledger.records()[0].missing_fields()
        );
        assert!(ledger.is_clean());
    }

    #[test]
    fn a_failed_install_is_still_audited() {
        let lifecycle = ProbeLifecycle::new();
        let installer = FakeInstaller {
            calls: AtomicUsize::new(0),
            fail: true,
            ill_formed: false,
        };
        let mut ledger = ProbeAuditLedger::local();
        let rejected = install_probe(
            &lifecycle,
            &installer,
            &mut ledger,
            &probe("m"),
            &call(full_granted()),
        )
        .expect_err("装载失败必须上抛");
        assert_eq!(rejected.constraint, "TASK_STATE_VALIDATION");
        assert_eq!(ledger.records().len(), 1, "失败也要有一条记录");
        let record = &ledger.records()[0];
        assert_eq!(record.outcome, AuditOutcome::Failed);
        assert!(record.failure.is_some(), "失败原因是必填项");
        assert!(record.missing_fields().is_empty());
        assert_eq!(ledger.operations_of(&probe("m").id).len(), 1);
    }

    #[test]
    fn an_untrusted_install_receipt_is_refused_and_not_recorded() {
        let lifecycle = ProbeLifecycle::new();
        let installer = FakeInstaller {
            calls: AtomicUsize::new(0),
            fail: false,
            ill_formed: true,
        };
        let mut ledger = ProbeAuditLedger::local();
        let rejected = install_probe(
            &lifecycle,
            &installer,
            &mut ledger,
            &probe("m"),
            &call(full_granted()),
        )
        .expect_err("回执不自洽必须拒");
        assert_eq!(rejected.constraint, "TASK_STATE_VALIDATION");
        // 拒收不等于不落账：目标侧被碰过了就得有一条 FAILURE 记录（§17.5）。
        assert_eq!(ledger.records().len(), 1, "装载失败也要留下一条记录");
        let record = &ledger.records()[0];
        assert_eq!(record.outcome, AuditOutcome::Failed);
        assert_eq!(
            record.config.installed_methods, None,
            "不可信的 7 不得写进审计链：没采信就是没值，而不是带着假数字通过必填检查"
        );
    }

    #[test]
    fn stop_and_remove_inherit_the_install_time_from_the_ledger() {
        let lifecycle = ProbeLifecycle::new();
        let mut ledger = ProbeAuditLedger::local();
        let probe = active_probe(&lifecycle, &mut ledger, "m");
        let controller = FakeController::default();
        let stopped = operate_probe(
            &lifecycle,
            &controller,
            &mut ledger,
            ControlAction::Stop,
            &probe.id,
            &settlement_call(),
        )
        .expect("停止应成功");
        assert_eq!(stopped.state_after, "STOPPED");
        assert_eq!(stopped.outcome, "SUCCESS");
        let install_time = ledger.records()[0].installed_at_millis;
        assert!(install_time.is_some());
        for record in &ledger.records()[1..] {
            assert_eq!(
                record.installed_at_millis, install_time,
                "后续记录的装载时刻必须回查台账，不能由调用方另给一个"
            );
        }
        let removed = operate_probe(
            &lifecycle,
            &controller,
            &mut ledger,
            ControlAction::Remove,
            &probe.id,
            &settlement_call(),
        )
        .expect("撤销应成功");
        assert_eq!(removed.state_after, "REMOVED");
        assert!(removed.executed);
        assert!(ledger.is_clean(), "四条记录都该完整");
    }

    #[test]
    fn a_settlement_action_without_the_audit_fields_never_reaches_the_agent() {
        let lifecycle = ProbeLifecycle::new();
        let mut ledger = ProbeAuditLedger::local();
        let probe = active_probe(&lifecycle, &mut ledger, "m");
        let controller = FakeController::default();
        let mut thin = call(full_granted());
        thin.dropped_events = None;
        let rejected = operate_probe(
            &lifecycle,
            &controller,
            &mut ledger,
            ControlAction::Stop,
            &probe.id,
            &thin,
        )
        .expect_err("结账字段不齐就该先拒");
        assert_eq!(rejected.constraint, "AUDIT_RECORDING");
        assert_eq!(controller.counts().1, 0, "不能出现「拒了但已生效」");
        assert_eq!(lifecycle.snapshot()[probe.id.as_str()], ProbeState::Active);
    }

    #[test]
    fn an_idempotent_second_stop_is_recorded_as_partial_success() {
        let lifecycle = ProbeLifecycle::new();
        let mut ledger = ProbeAuditLedger::local();
        let probe = active_probe(&lifecycle, &mut ledger, "m");
        let controller = FakeController::default();
        operate_probe(
            &lifecycle,
            &controller,
            &mut ledger,
            ControlAction::Stop,
            &probe.id,
            &settlement_call(),
        )
        .expect("首次停止应成功");
        let again = operate_probe(
            &lifecycle,
            &controller,
            &mut ledger,
            ControlAction::Stop,
            &probe.id,
            &settlement_call(),
        )
        .expect("第二次停止是幂等空操作，不是错误");
        assert!(!again.executed);
        assert_eq!(again.outcome, "PARTIAL_SUCCESS");
        assert_eq!(controller.counts().1, 1, "不向 agent 发第二条 stop");
    }

    #[test]
    fn a_second_remove_does_not_stamp_a_new_removal_time() {
        let lifecycle = ProbeLifecycle::new();
        let mut ledger = ProbeAuditLedger::local();
        let probe = active_probe(&lifecycle, &mut ledger, "m");
        let controller = FakeController::default();
        let settlement = settlement_call();
        for action in [ControlAction::Stop, ControlAction::Remove] {
            operate_probe(
                &lifecycle,
                &controller,
                &mut ledger,
                action,
                &probe.id,
                &settlement,
            )
            .expect("停稳再撤");
        }
        let first_removed_at = ledger.records().last().expect("有记录").removed_at_millis;
        let again = operate_probe(
            &lifecycle,
            &controller,
            &mut ledger,
            ControlAction::Remove,
            &probe.id,
            &later_settlement(NOW + 5_000),
        )
        .expect("重复撤销幂等");
        assert!(!again.executed);
        assert_eq!(controller.counts().2, 1, "不向 agent 发第二条 remove");
        let record = ledger.records().last().expect("第二次也有记录");
        assert_eq!(
            record.removed_at_millis, first_removed_at,
            "第二次什么都没做，撤销时刻只能回查首次真撤的那一刻，不能是本次的 NOW + 5_000"
        );
        assert_eq!(record.recorded_at_millis, NOW + 5_000, "记录时刻是本次的");
        assert_eq!(first_removed_at, Some(NOW));
    }

    #[test]
    fn every_recorded_operation_carries_a_target_impact() {
        let lifecycle = ProbeLifecycle::new();
        let mut ledger = ProbeAuditLedger::local();
        let probe = active_probe(&lifecycle, &mut ledger, "m");
        let controller = FakeController::default();
        let settlement = settlement_call();
        for action in [ControlAction::Stop, ControlAction::Remove] {
            operate_probe(
                &lifecycle,
                &controller,
                &mut ledger,
                action,
                &probe.id,
                &settlement,
            )
            .expect("逐个执行");
        }
        assert_eq!(ledger.records().len(), 4);
        assert!(
            ledger.operations_missing_impact().is_empty(),
            "§4.8 要求每个操作都带影响记录"
        );
        for record in ledger.records() {
            assert!(
                record.missing_fields().is_empty(),
                "{:?}  incomplete: {:?}",
                record.operation,
                record.missing_fields()
            );
        }
        // 「十项齐」在本层永远不成立：成功操作本来就没有失败原因（这一格由
        // `audit::probe_audit` 自己的用例钉住）。本层能交出的最强结论是：一次
        // 成功的撤销齐九项，缺的恰好只有 FAILURE_REASON。
        let removed = ledger.records().last().expect("有记录");
        assert_eq!(
            removed.missing_fields(),
            Vec::<&str>::new(),
            "必填项一个不缺"
        );
        assert!(
            !removed.carries_all_ten_fields() && !removed.is_field_present(PROBE_AUDIT_FIELDS[9]),
            "成功撤销缺的只能是第十项，而不是任何一项实际该写的东西"
        );
    }

    #[test]
    fn an_unknown_probe_is_refused_before_anything_is_recorded() {
        let lifecycle = ProbeLifecycle::new();
        let mut ledger = ProbeAuditLedger::local();
        let controller = FakeController::default();
        let rejected = operate_probe(
            &lifecycle,
            &controller,
            &mut ledger,
            ControlAction::Stop,
            &ProbeId::new("ghost"),
            &settlement_call(),
        )
        .expect_err("台账里没有的探针不能假装停过了");
        assert_eq!(rejected.constraint, "TARGET_IDENTITY_VALIDATION");
        assert_eq!(controller.counts().1, 0);
        assert!(ledger.records().is_empty());
    }

    #[test]
    fn a_sweep_records_every_producing_probe_and_does_not_stop_early() {
        let lifecycle = ProbeLifecycle::new();
        let mut ledger = ProbeAuditLedger::local();
        let first = active_probe(&lifecycle, &mut ledger, "first");
        let second = active_probe(&lifecycle, &mut ledger, "second");
        let before = ledger.records().len();
        let controller = FakeController {
            stop: AtomicUsize::new(0),
            activate: AtomicUsize::new(0),
            remove: AtomicUsize::new(0),
            fail_stop: true,
            residual: 3,
        };
        let report = stop_all_probes(&lifecycle, &controller, &mut ledger, &settlement_call())
            .expect("清扫本身要跑完");
        assert_eq!(report.swept, 2, "两个在产探针都要清点");
        assert_eq!(report.failed, 2, "两个都停不下来（fail_stop）");
        assert_eq!(report.rows.len(), 2, "部分失败不中断其余");
        assert_eq!(report.unaudited(), 0, "每条都要落账");
        assert!(!report.is_quiet());
        assert_eq!(ledger.records().len(), before + 2);
        for id in [&first.id, &second.id] {
            assert_eq!(
                ledger.operations_of(id).last(),
                Some(&ProbeOperation::Remove),
                "清扫记录以撤销动作入台账"
            );
        }
    }

    #[test]
    fn the_list_endpoint_pages_rows_but_counts_the_whole_ledger() {
        let lifecycle = ProbeLifecycle::new();
        let mut ledger = ProbeAuditLedger::local();
        active_probe(&lifecycle, &mut ledger, "first");
        active_probe(&lifecycle, &mut ledger, "second");
        let page = list_probes(&lifecycle, Page::new(0, 1));
        assert_eq!(page.page.items.len(), 1);
        assert_eq!(page.page.total_matched, 2, "总数不随分页变化");
        assert_eq!(page.producing, 2);
        let total: u64 = page.counts.iter().map(|(_, count)| count).sum();
        assert_eq!(total, 2);
        assert!(page.page.items[0].needs_removal);
        let rest = list_probes(&lifecycle, Page::new(1, 1));
        assert_ne!(
            rest.page.items[0].probe_id, page.page.items[0].probe_id,
            "翻页要看到另一条"
        );
    }
}
