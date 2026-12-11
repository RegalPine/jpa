//! `policy` —— 生产安全八要素的授权与闸门（`JPA-05-002 §19.1` 的
//! `policy/{authorization,security}`）。
//!
//! 两个文件的分工：
//!
//! - [`authorization`] 只管**「谁被允许做这件事」**这一件事：权限验证（`Authorization`
//!   与 `Policy`）与用户授权（`Approval` + 一次性令牌），产出
//!   `domain::diagnostic::AuthorizationRef`；
//! - [`security`] 是八要素的**总闸与顺序**：授权→权限→预算→影响→审计→超时→取消→
//!   安全停止，逐个接线到现成件并给出可反证的报告。
//!
//! 计划 §Stage 7 点名的 `safety.rs` 落在 [`security`]（偏差 **D-190**）：§19.1 的树里
//! 没有 `src/safety.rs`，凭空加一个就等于把「模块节序逐字取 §19.1」判成可选项。
//!
//! # 复用而非重写
//!
//! 八要素里没有一项是本 crate 自己实现的判定逻辑：授权用 `jpa-security::approval`、
//! 权限用 `jpa-security::{Policy, Authorization}`、预算用 `jpa-collector-core::budget`、
//! 影响用 `jpa-domain::diagnostic::TargetImpact`、审计用 `jpa-audit::SecuredAuditLog`、
//! 超时/取消/安全停止用 `probe::lifecycle` + `security::policy::{CircuitBreakerRules,
//! EmergencyStopRules}` + `audit::EmergencyOutcome`。本层做的一切是**把它们接起来并
//! 让每一环都能被单独判红**——计划原文：「一个都不许凭『已有』二字略过」。

pub mod authorization;
pub mod security;

pub use authorization::{
    approval_gate, authorize, check_permission, consume_approval_token, decide, policy_request_for,
    required_permission, sensitive_authorized, two_person_needed, AuthorizationOutcome,
    PermissionCheck, Subject, TracePermission, TRACE_PERMISSION_TAGS,
};
pub use security::{
    cancellation_route_of, circuit_signal, gate_report_of, judge_circuit, judge_emergency_stop,
    CancelChannel, CancellationRoute, CircuitVerdict, ElementOutcome, ElementVerdict,
    EmergencyStopVerdict, GateInputs, GateReport, SafetyGate, TargetObservation, GATED_ELEMENTS,
    GATE_ORDER, SECURITY_EXPERIMENTS,
};
