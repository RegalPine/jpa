//! 在线诊断用例的组合根（P7 计划 §Stage 9.1c，与 [`crate::monitor_service`]、
//! [`crate::memory_service`] 同构）。
//!
//! # 为什么需要一个专门的组合根
//!
//! `diagnostics` crate 依架构守护**只认 `jpa-collector-core` 的 trait**，不碰入口层、
//! 也不碰任何具体 collector（计划 §Stage 1 依赖倒置）。因此「把安全闸门（Stage 7 建的
//! [`jpa_diagnostics::SafetyGate`]）与产品需要的六条诊断命令接在一起」这件事只能落在
//! `application`——即本文件。入口层（`app-cli` / `app-desktop`）只调本服务、不再直接
//! `use jpa_diagnostics`。
//!
//! # 本服务交付的是「闸门」，不是「真机采集」
//!
//! 计划 §Stage 9.1 对 diagnose 六命令的硬要求只有一条能被 CI 稳定验证：
//! **未授权 / 超预算一律非零退出码 + 审计引用 ID 打印**。这条判据完全住在八要素闸门里
//! （`JPA-05-001 §4.8`），**不需要目标 JVM 存在**——`admit()` 是纯判定 + 审计落账。真机
//! 采集臂（attach 起 jcmd、jfr dump、agent 装载）按计划风险表归 PoC-13 / PoC-14 二进制，
//! 不在 crate 集成测试里 spawn 进程（偏差 **D-251**）。因此本层的 `diagnose` 做三件事：
//!
//! 1. 把六个操作映射成 §17.3 的 `Capability` + §4.8 的一份带 `risk_assessment` 的
//!    [`DiagnosticPlan`] + 一个由 PID 粗建的 [`JvmTarget`]（身份未确认，见下）；
//! 2. 复用 `ApplicationService` 的**同一份**审批台账、策略引擎与审计 sink 构造闸门
//!    （不建第二套安全逻辑，JPA-05-007 §5.1）；
//! 3. 跑 `SafetyGate::admit()`——**八条一次跑齐、不因某条拒绝提前返回**——把结论折成
//!    退出码（取判红要素自己的 `SafetyElement::exit_code`）与审计引用 ID 交出。
//!
//! # 默认拒绝（`DenyAllAuthorization`）不是偷懒，是 §17.3 的默认拒绝纪律
//!
//! `jpa diagnose` 的授权台账接 `jpa_security::DenyAllAuthorization`：在没有接入外部授权
//! 签发（生产由审批系统 / Desktop 确认框供 `Authorization` 实现）之前，任何诊断操作**一律
//! 在权限验证这一环判红**。这正是本竖切片在 CI 里可稳定断言的行为，也是最安全的默认。
//! 注入 `GrantAll` 后「预算 / 影响」两要素单独判红、以及真机放行采集，属本文件单测与
//! PoC 臂的范围（偏差 **D-251 / D-252**）。
//!
//! # 目标身份
//!
//! 闸门只需要目标的 `pid` + 环境档就能判授权 / 预算 / 影响；身份四分量（`instance_id` 等）
//! 由 attach 侧确认，属真机臂。故本层用 [`JvmTarget::by_pid`]（身份未确认），**不谎报**已
//! 认出实例——`is_production()` 只据环境档收紧，不据一个凭空的 UUID。

use std::sync::Arc;

use jpa_audit::SecuredAuditLog;
use jpa_diagnostics::{
    GateInputs, JvmTarget, SafetyElement, SafetyGate, SamplingStrategy, Subject,
};
use jpa_domain::diagnostic::{DiagnosticPlan, ImpactSeverity, ResourceBudget, TargetImpact};
use jpa_kernel::{ExitCode, JpaError, Timestamp};
use jpa_security::{
    ApprovalScope, ApprovalStore, Authorization, Capability, DefaultPolicy, DenyAllAuthorization,
    EnvironmentLevel, Policy,
};

use crate::monitor_service::MonitorService;
use crate::service::ApplicationService;
// C10 / D-338：报告 DTO 已迁出为 `jpa-report`（本层只做取数与组装），
// 这里保留既有路径以免入口与测试的 import 被动漂移。
pub use jpa_report::model::diagnostic::DiagnoseReport;

/// 六条诊断命令（计划 §Stage 9.1 点名的 `thread-dump|heap-dump|jfr-start|jfr-stop|
/// method-trace|cancel`，逐字照此顺序）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticOperation {
    /// `jpa diagnose thread-dump`
    ThreadDump,
    /// `jpa diagnose heap-dump`
    HeapDump,
    /// `jpa diagnose jfr-start`
    JfrStart,
    /// `jpa diagnose jfr-stop`
    JfrStop,
    /// `jpa diagnose method-trace`
    MethodTrace,
    /// `jpa diagnose cancel`
    Cancel,
}

impl DiagnosticOperation {
    /// 全 list（6 值 = 计划的六条命令）。
    pub const ALL: [DiagnosticOperation; 6] = [
        DiagnosticOperation::ThreadDump,
        DiagnosticOperation::HeapDump,
        DiagnosticOperation::JfrStart,
        DiagnosticOperation::JfrStop,
        DiagnosticOperation::MethodTrace,
        DiagnosticOperation::Cancel,
    ];

    /// CLI 子命令标签（kebab-case，与计划原文逐字一致）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            DiagnosticOperation::ThreadDump => "thread-dump",
            DiagnosticOperation::HeapDump => "heap-dump",
            DiagnosticOperation::JfrStart => "jfr-start",
            DiagnosticOperation::JfrStop => "jfr-stop",
            DiagnosticOperation::MethodTrace => "method-trace",
            DiagnosticOperation::Cancel => "cancel",
        }
    }

    /// 反查标签（读不回 `None`，不兜底成某个真命令）。
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|op| op.label() == text)
    }

    /// 对应的 §17.3 能力（`jfr-stop` 与 `jfr-start` 共用录制生命周期能力；
    /// `cancel` 走会话控制能力 `AttachToJvm`——它撤的是已建立的会话，偏差 **D-253**）。
    #[must_use]
    pub const fn capability(self) -> Capability {
        match self {
            DiagnosticOperation::ThreadDump => Capability::ThreadDump,
            DiagnosticOperation::HeapDump => Capability::HeapDump,
            DiagnosticOperation::JfrStart | DiagnosticOperation::JfrStop => {
                Capability::StartJfrRecording
            }
            DiagnosticOperation::MethodTrace => Capability::DynamicMethodTrace,
            DiagnosticOperation::Cancel => Capability::AttachToJvm,
        }
    }

    /// §4.8 影响档（供闸门影响评估要素判定；Heap Dump 属 Severe、方法追踪属 High，
    /// 与 `JPA-05-001 §4.8` 的高影响定义一致）。
    #[must_use]
    pub const fn severity(self) -> ImpactSeverity {
        match self {
            DiagnosticOperation::ThreadDump => ImpactSeverity::Moderate,
            DiagnosticOperation::HeapDump => ImpactSeverity::Severe,
            DiagnosticOperation::JfrStart => ImpactSeverity::Moderate,
            DiagnosticOperation::JfrStop => ImpactSeverity::Low,
            DiagnosticOperation::MethodTrace => ImpactSeverity::High,
            DiagnosticOperation::Cancel => ImpactSeverity::Negligible,
        }
    }

    /// 本次是否需要人工审批（高影响档 + 高危能力都要；`jfr-stop`/`cancel` 是收敛动作，
    /// 不新增风险故不强求先授权，但仍受权限验证约束）。
    #[must_use]
    pub const fn requires_approval(self) -> bool {
        self.severity().requires_prior_authorization() || self.capability().is_high_risk()
    }
}

/// 一次 `jpa diagnose *` 的闸门输入旋钮。
#[derive(Debug, Clone)]
pub struct DiagnoseOptions {
    /// 计划时长（秒；进 `plan.duration_ms` 供超时/预算要素判）。
    pub duration_secs: u64,
    /// 事件速率上界（条/秒）；`None` = 用默认有界档，给一个超过全局上限的值即触发
    /// 资源预算要素判红（这是「超预算」在 CI 里唯一可稳定复现的构造面）。
    pub max_event_rate: Option<u64>,
    /// 是否按生产环境档收紧（`JPA-05-007 §3.1`：预算六项必须齐、熔断必须开）。
    pub production: bool,
}

impl Default for DiagnoseOptions {
    fn default() -> Self {
        Self {
            duration_secs: 60,
            max_event_rate: None,
            production: false,
        }
    }
}

/// 在线诊断服务入口（组合根）。
pub struct DiagnosticService {
    authorization: Arc<dyn Authorization>,
    policy: Arc<dyn Policy>,
    approvals: Arc<dyn ApprovalStore>,
    audit: Arc<SecuredAuditLog>,
    principal: String,
}

impl DiagnosticService {
    /// 从 [`ApplicationService`] 构造：复用其审批台账、策略引擎与审计 sink；授权台账
    /// 接 `DenyAllAuthorization`（默认拒绝，见模块头）。
    pub fn from_service(service: &ApplicationService) -> Result<Self, JpaError> {
        Ok(Self {
            authorization: Arc::new(DenyAllAuthorization),
            policy: service.policy_engine(),
            approvals: service.approval_store(),
            audit: service.secured_audit_log(),
            principal: service.principal().to_string(),
        })
    }

    /// 注入授权实现的构造（单测用：验「预算 / 影响」要素能被单独判红，而非只被权限
    /// 这一环挡住）。策略接 `DefaultPolicy`、审批给空台账（默认无批条）。
    #[must_use]
    pub fn with_authorization(
        authorization: Arc<dyn Authorization>,
        approvals: Arc<dyn ApprovalStore>,
        audit: Arc<SecuredAuditLog>,
        principal: impl Into<String>,
    ) -> Self {
        Self {
            authorization,
            policy: Arc::new(DefaultPolicy),
            approvals,
            audit,
            principal: principal.into(),
        }
    }

    /// 跑一次诊断准入：建目标 / 计划 / 主体，过八要素闸门，折成 [`DiagnoseReport`]。
    ///
    /// `admit()` 只在**装配本身**失败时返回 `Err`（少接线）；「被拒」是 `Ok(report)` 且
    /// `!report.admitted`——这与计划「未授权也出一条可回查的审计记录」一致：拒绝不是
    /// 抛错逃逸，而是一条带审计引用、非零退出码的结论。
    pub fn diagnose(
        &self,
        operation: DiagnosticOperation,
        pid: u32,
        options: &DiagnoseOptions,
    ) -> Result<DiagnoseReport, JpaError> {
        if pid == 0 {
            return Err(JpaError::invalid_input("PID 必须为正整数")
                .with_operation(format!("diagnose.{}", operation.label()))
                .with_exit_code(ExitCode::UsageError));
        }
        let report = self.admit(
            operation.capability(),
            format!("diagnose.{}", operation.label()),
            pid,
            build_plan(operation, options),
            operation.requires_approval(),
            options.production,
        )?;
        Ok(fold(operation, pid, &report))
    }

    /// 以**外部构造好的计划**过一次同一份八要素闸门（P8 计划 §Stage 7 的 **O5** 落点）。
    ///
    /// # 为什么这个方法必须存在，而不是让根因侧自己判
    ///
    /// WP-P8-011 的产物是「待授权验证计划」（`jpa-analysis-root-cause` 的
    /// [`jpa_analysis_root_cause::verification::VerificationPlan`]）。该 crate 依 **O5**
    /// 明确**没有执行权**（`VerificationExecutor::execute` 恒拒绝），而它也不该有——
    /// `JPA-05-007 §5.1` 禁建第二套安全逻辑。于是「这份计划能不能下发」只能回到
    /// 本文件这**同一份**闸门（同一审批台账、同一策略引擎、同一审计 sink）来判。
    ///
    /// # 三条不猜的纪律
    ///
    /// 1. **计划由调用方给，本层不代填 `risk_assessment`**：根因侧的
    ///    `VerificationPlan.risk_assessment` 是一段人读文本，而闸门要的是结构化
    ///    [`TargetImpact`]。二者对不上时报「影响评估缺失」而不是按方法名猜一个档位——
    ///    猜出来的档位会让 `heap dump` 与 `passive observation` 走同一条放行路径。
    /// 2. **`approval_required` 由调用方按能力定**：与 [`DiagnosticOperation::requires_approval`]
    ///    同式（高影响档 ∪ 高危能力），本层不再造一份判据。
    /// 3. **拒绝仍然是 `Ok(GateReport)`**：调用方拿到的是可回查的审计引用，而不是
    ///    一个被 `?` 抛到 CLI 的错误。`jpa rootcause verify-plan` 的退出码由
    ///    判红要素自己给（见 [`DiagnoseReport::exit_code`]）。
    pub fn admit_plan(
        &self,
        capability: Capability,
        operation: impl Into<String>,
        pid: u32,
        plan: DiagnosticPlan,
        approval_required: bool,
        production: bool,
    ) -> Result<jpa_diagnostics::GateReport, JpaError> {
        self.admit(
            capability,
            operation,
            pid,
            plan,
            approval_required,
            production,
        )
    }

    /// 两个公开入口的共用体：装配 [`GateInputs`] 并跑闸门。
    fn admit(
        &self,
        capability: Capability,
        operation: impl Into<String>,
        pid: u32,
        plan: DiagnosticPlan,
        approval_required: bool,
        production: bool,
    ) -> Result<jpa_diagnostics::GateReport, JpaError> {
        if pid == 0 {
            return Err(JpaError::invalid_input("PID 必须为正整数")
                .with_operation("diagnose.admit")
                .with_exit_code(ExitCode::UsageError));
        }
        let operation = operation.into();
        let now = Timestamp::now().unix_millis().unwrap_or(0);
        let environment = if production {
            EnvironmentLevel::Production
        } else {
            EnvironmentLevel::Development
        };
        let target = JvmTarget::by_pid(pid, format!("jpa-diagnose-{pid}"), environment);
        let subject = Subject::human(self.principal.clone());
        let scope = ApprovalScope::default();
        let sampling = SamplingStrategy::RateLimited {
            // 预算入参只能来自计划：这里给的是「未特别限制」的默认有界档，
            // 而 `diagnose` 的调用方若要触发资源预算要素判红，走的是
            // `build_plan` 里的 `max_event_rate`（同一事实只有一个来源）。
            max_events_per_sec: plan.budget.max_event_rate.unwrap_or(1000),
        };
        let inputs = GateInputs::new(
            &subject,
            capability,
            &target,
            &plan,
            sampling,
            &scope,
            approval_required,
            now,
            now,
        );
        let gate = SafetyGate::new(
            Arc::clone(&self.authorization),
            Arc::clone(&self.policy),
            Arc::clone(&self.approvals),
            Arc::clone(&self.audit),
        );
        tracing::debug!(operation = %operation, "诊断准入过八要素闸门");
        gate.admit(&inputs)
    }
}

/// 构造一份带影响评估的诊断计划（§4.8 的预算六项在生产档必须齐备）。
fn build_plan(operation: DiagnosticOperation, options: &DiagnoseOptions) -> DiagnosticPlan {
    let duration_ms = options.duration_secs.saturating_mul(1000);
    let budget = ResourceBudget {
        max_duration_ms: Some(duration_ms.max(1)),
        min_interval_ms: Some(1),
        max_event_rate: Some(options.max_event_rate.unwrap_or(1000)),
        max_artifact_bytes: Some(64 * 1024 * 1024),
        max_artifact_count: Some(1024),
        allow_drop: Some(true),
    };
    let mut plan = DiagnosticPlan::new(operation.capability().label());
    plan.duration_ms = Some(duration_ms);
    plan.budget = budget;
    plan.risk_assessment = Some(TargetImpact {
        severity: operation.severity(),
        // 高影响档在环境为生产时要求此字段有值（未填 = 未评估 ⇒ 影响要素拒）；这里如实
        // 声明「Severe/High 档可能造成长停顿」，不是留空蒙混。
        may_pause_target: Some(operation.severity().requires_prior_authorization()),
        affected_threads: None,
        estimated_bytes: budget.max_artifact_bytes,
        estimated_duration_ms: plan.duration_ms,
        authorized_risk_tier: None,
        notes: Some(format!("jpa diagnose {}", operation.label())),
    });
    plan
}

/// 把 [`GateReport`] 折成对外的 [`DiagnoseReport`]（退出码 / 审计引用 / 拒因一次成型）。
fn fold(
    operation: DiagnosticOperation,
    pid: u32,
    report: &jpa_diagnostics::GateReport,
) -> DiagnoseReport {
    let admitted = report.is_admitted();
    let refusals: Vec<&'static str> = report
        .refusals()
        .into_iter()
        .map(SafetyElement::label)
        .collect();
    let exit_code = if admitted {
        // 放行但真机采集臂未在本 CLI 内跑（需在线 JVM，归 PoC 二进制）⇒ 部分结果。
        ExitCode::PartialSuccess
    } else {
        report
            .first_refusal()
            .map(|verdict| verdict.element.exit_code())
            .unwrap_or(ExitCode::PartialSuccess)
    };
    let confidence_limit = if admitted {
        "闸门八要素全过；真机采集臂需目标 JVM 在线（归 PoC 二进制），本 CLI 臂只交闸门与计划结论"
            .to_string()
    } else {
        format!(
            "操作被安全闸门拦下（{}），未下发任何诊断动作；结论可凭审计引用回查",
            refusals.join(" / ")
        )
    };
    DiagnoseReport {
        disclaimers: MonitorService::disclaimers(),
        operation: operation.label(),
        pid,
        capability: operation.capability().label().to_string(),
        impact_severity: operation.severity().label(),
        admitted,
        refusals,
        audit_ref: report.audit.event_ref.clone(),
        decision_ref: report.audit.decision_ref.clone(),
        audit_sequence: report.sequence,
        confidence_limit,
        partial: true,
        exit_code,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_security::MemoryApprovalStore;

    fn service() -> DiagnosticService {
        DiagnosticService::with_authorization(
            Arc::new(DenyAllAuthorization),
            Arc::new(MemoryApprovalStore::default()),
            Arc::new(SecuredAuditLog::new(Arc::new(
                jpa_audit::MemoryAuditSink::new(),
            ))),
            "tester",
        )
    }

    #[test]
    fn the_six_operations_are_the_six_cli_commands() {
        let labels: Vec<&str> = DiagnosticOperation::ALL
            .iter()
            .map(|op| op.label())
            .collect();
        assert_eq!(
            labels,
            [
                "thread-dump",
                "heap-dump",
                "jfr-start",
                "jfr-stop",
                "method-trace",
                "cancel"
            ]
        );
        for op in DiagnosticOperation::ALL {
            assert_eq!(DiagnosticOperation::parse(op.label()), Some(op));
        }
    }

    #[test]
    fn an_unauthorized_diagnose_is_refused_with_a_nonzero_code_and_audit_ref() {
        // 默认拒绝的授权台账：heap-dump 必须同时挂在用户授权与权限验证两环（§4.8 高影响
        // 档 + DenyAll 权限），退出码非零，且审计引用 ID 在（未授权也要可回查）。
        let report = service()
            .diagnose(
                DiagnosticOperation::HeapDump,
                4321,
                &DiagnoseOptions::default(),
            )
            .expect("拒绝是 Ok 报告而非抛错");
        assert!(!report.admitted, "未授权必须判红");
        assert!(report
            .refusals
            .contains(&SafetyElement::PermissionCheck.label()));
        assert!(report
            .refusals
            .contains(&SafetyElement::UserAuthorization.label()));
        assert_ne!(report.exit_code, ExitCode::Success, "拒绝必须非零退出");
        assert!(
            report.audit_ref.is_some(),
            "计划硬要求：未授权也要打印审计引用 ID"
        );
    }

    #[test]
    fn an_over_budget_diagnose_refuses_at_the_resource_budget_element() {
        // 事件速率远超全局上限：即便权限先拦，`admit` 也一条不落地判完八项，
        // RESOURCE_BUDGET 必须出现在拒因里（这就是「超预算非零退出」的可复现构造面）。
        let options = DiagnoseOptions {
            max_event_rate: Some(1_000_000_000),
            ..DiagnoseOptions::default()
        };
        let report = service()
            .diagnose(DiagnosticOperation::MethodTrace, 4321, &options)
            .expect("拒绝是 Ok 报告");
        assert!(report
            .refusals
            .contains(&SafetyElement::ResourceBudget.label()));
        assert_ne!(report.exit_code, ExitCode::Success);
        assert!(report.audit_ref.is_some());
    }

    #[test]
    fn a_zero_pid_is_a_usage_error_not_a_gate_run() {
        // PID 0 不是「闸门放行」也不是「闸门拒绝」，而是根本没到闸门——退 2 而不是八/九。
        let error = service()
            .diagnose(
                DiagnosticOperation::ThreadDump,
                0,
                &DiagnoseOptions::default(),
            )
            .expect_err("PID 0 必须判参数错");
        assert_eq!(error.exit_code(), ExitCode::UsageError);
    }
}
