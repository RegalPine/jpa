//! `policy::authorization` —— 权限验证与用户授权（`JPA-05-002 §19.1` 的
//! `policy/authorization.rs`；八要素的前两环）。
//!
//! 这一层**不实现任何判定规则**，只做三件事：
//!
//! 1. 把 `JvmTarget` + 能力翻译成 `security::PolicyRequest`（[`policy_request_for`]）；
//! 2. 调用现成件（[`authorize`] 走 `security::Authorization`、[`decide`] 走
//!    `security::Policy`、[`approval_gate`] 走 `security::approval::check`）；
//! 3. 把它们的拒绝**归到具体要素**上，产出 `domain::diagnostic::AuthorizationRef`
//!    （[`consume_approval_token`]），让 §7.1 的 `Authorization` 字段有唯一来源。
//!
//! # 为什么拒绝必须分要素
//!
//! `DefaultPolicy` 给出的退出码已经分好三档（7 权限 / 8 审批 / 9 策略），但
//! WP-P7-012 要的是「**每个要素都能被证明真的接了线**」。因此在转换处按退出码归素：
//! 8 → [`SafetyElement::UserAuthorization`]，7/9 → [`SafetyElement::PermissionCheck`]，
//! 并且**保留原 kind / exit_code**（用 [`DiagnosticError::wrap`] 而不是 `refuse`），
//! 否则会出现「策略说 9、包装后说 7」这种两份真相。
//!
//! # 默认拒绝
//!
//! [`authorize`] 的语义是「查不到授权记录 = 没授权」，绝不把「台账里没有」读成
//! 「没有禁止事项所以允许」——`security::DenyAllAuthorization` 就是为此存在的空实现。

use jpa_domain::diagnostic::AuthorizationRef;
use jpa_kernel::Timestamp;
use jpa_security::approval::{ApprovalCheck, ApprovalStore};
use jpa_security::{
    approval, two_person_required, Approver, Authorization, Capability, Decision, EnvironmentLevel,
    EnvironmentProfile, Policy, PolicyRequest, RequestLimits, RiskLevel,
};
use serde::{Deserialize, Serialize};

use crate::probe::ProbeOperation;
use crate::target::JvmTarget;
use crate::{DiagnosticError, SafetyElement, TraceError};

/// 发起诊断的主体。
///
/// 与 `security::Approver` 的分工：本类型描述「**谁在请求**」（进审计的 principal），
/// `Approver` 描述「**谁在批准**」。两者可以是同一个人，但四眼原则由 `Approver`
/// 那一侧强制（`grant` 拒绝 `reviewer.id == requester.id`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subject {
    /// 主体标识（脱敏后的本机用户或组件名）
    pub principal: String,
    /// 是否为自动化身份（Agent）：自动化身份**只能提出请求，不能签发批准**
    pub automated: bool,
}

impl Subject {
    /// 人类主体。
    #[must_use]
    pub fn human(principal: impl Into<String>) -> Self {
        Self {
            principal: principal.into(),
            automated: false,
        }
    }

    /// 自动化主体（Agent / CLI 脚本）。
    #[must_use]
    pub fn agent(principal: impl Into<String>) -> Self {
        Self {
            principal: principal.into(),
            automated: true,
        }
    }

    /// 转成审批人视图（用于提出审批请求）。
    #[must_use]
    pub fn approver(&self) -> Approver {
        if self.automated {
            Approver::agent(self.principal.clone())
        } else {
            Approver::human(self.principal.clone())
        }
    }
}

/// 由目标与能力构造策略请求。
///
/// `environment_level` 与 `jvm_instance` 都从 [`JvmTarget`] 取真值；取不到就留 `None`
/// 让 `security` 走它的保守分支（§3.4「环境无法确认时按最严等级参与风险评估」），
/// **不在这里猜一个「开发环境」**——猜了就会让生产高危操作在报告里看起来合规。
#[must_use]
pub fn policy_request_for(
    target: &JvmTarget,
    capability: Capability,
    approval_granted: bool,
    requested: Option<RequestLimits>,
) -> PolicyRequest {
    let mut request = PolicyRequest::new(
        capability,
        target.audit_key(),
        EnvironmentProfile {
            production: target.is_production(),
            // 「同用户」由 attach 侧的 uid 比对给出；本层没有该证据时留 false（保守侧）。
            same_user_as_target: false,
            elevated: false,
        },
        approval_granted,
    );
    request.environment_level = Some(target.environment);
    request.jvm_instance = target
        .instance_id
        .as_ref()
        .map(|instance| instance.to_string());
    request.requested = requested;
    request
}

/// 权限验证：主体是否被授予该能力。
pub fn authorize(
    auth: &dyn Authorization,
    subject: &Subject,
    capability: Capability,
    target: &JvmTarget,
) -> Result<(), TraceError> {
    if auth.is_granted(&subject.principal, capability, &target.audit_key()) {
        return Ok(());
    }
    Err(DiagnosticError::refuse(
        SafetyElement::PermissionCheck,
        format!(
            "主体 {} 未被授予 {}（目标 {}）：查无授权记录即视为未授权",
            subject.principal,
            capability.label(),
            target.audit_key()
        ),
    )
    .into_error())
}

/// 把 `security` 的判定结果转成拒绝/放行，并按退出码归素。
pub fn decide(policy: &dyn Policy, request: &PolicyRequest) -> Result<Decision, TraceError> {
    let decision = policy.decide(request);
    if decision.is_allowed() {
        return Ok(decision);
    }
    let element = match decision.exit_code() {
        Some(jpa_kernel::ExitCode::ApprovalRequired) => SafetyElement::UserAuthorization,
        _ => SafetyElement::PermissionCheck,
    };
    let error = decision.into_result().expect_err("上面的分支已保证是拒绝");
    Err(DiagnosticError::wrap(element, error).into_error())
}

/// 用户授权联查（不消费令牌）。
pub fn approval_gate(
    store: &dyn ApprovalStore,
    capability: Capability,
    target: &JvmTarget,
    scope: &jpa_security::ApprovalScope,
    required: bool,
    now: &Timestamp,
) -> Result<ApprovalCheck, TraceError> {
    let check = approval::check(store, capability, &target.audit_key(), scope, required, now)
        .map_err(|error| DiagnosticError::wrap(SafetyElement::UserAuthorization, error))?;
    if check.is_satisfied() {
        return Ok(check);
    }
    Err(DiagnosticError::refuse(
        SafetyElement::UserAuthorization,
        format!(
            "{} 在目标 {} 上没有可用审批（{}）：一令牌一操作，须重新走审批",
            capability.label(),
            target.audit_key(),
            approval_reason(check)
        ),
    )
    .into_error())
}

/// 授权结果：联查结论 + 可直接写进 §7.1 `Authorization` 字段的引用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizationOutcome {
    /// 联查结论
    pub check: ApprovalCheck,
    /// 落库引用
    pub authorization: AuthorizationRef,
}

/// 消费一次性令牌并产出 `AuthorizationRef`。
///
/// `policy_version` 取**授权判定时**的版本：事后改策略不得改写历史行的判定依据
/// （`domain::diagnostic::AuthorizationRef` 的字段注释就是这条）。
pub fn consume_approval_token(
    store: &dyn ApprovalStore,
    approval_id: jpa_kernel::ApprovalId,
    presented: &str,
    shown_scope: &jpa_security::ApprovalScope,
    consumer: &Subject,
    policy_version: &str,
    now: &Timestamp,
) -> Result<AuthorizationOutcome, TraceError> {
    let mut record = store
        .load(approval_id)
        .map_err(|error| DiagnosticError::wrap(SafetyElement::UserAuthorization, error))?
        .ok_or_else(|| {
            DiagnosticError::refuse(
                SafetyElement::UserAuthorization,
                format!("审批 {approval_id} 不存在，令牌无处核对"),
            )
            .into_error()
        })?;
    record
        .consume(presented, shown_scope, consumer.principal.clone(), now)
        .map_err(|error| DiagnosticError::wrap(SafetyElement::UserAuthorization, error))?;
    store
        .save(&record)
        .map_err(|error| DiagnosticError::wrap(SafetyElement::UserAuthorization, error))?;
    Ok(AuthorizationOutcome {
        check: ApprovalCheck::Available,
        authorization: AuthorizationRef {
            token_ref: Some(record.token_digest.clone().unwrap_or_default()),
            approval_ref: Some(approval_id.to_string()),
            policy_version: Some(policy_version.to_string()),
        },
    })
}

/// 是否需要双人审批（直接引用现成件，不复制判据）。
#[must_use]
pub fn two_person_needed(environment: EnvironmentLevel, risk: RiskLevel) -> bool {
    two_person_required(environment, risk)
}

// ───────────────── §17.3 七项方法追踪权限 ─────────────────
//
// `JPA-05-002 §17.3` 的七个 `METHOD_TRACE_*` 在仓库里没有第二处定义：
// `security::Capability` 只有粗粒度的 `DYNAMIC_METHOD_TRACE`（9 值，面向「能不能做」
// 的风险分档），而 §17.3 面向的是「能做哪一步」——只看、只建计划、能装、能停、
// 能卸、能导出、能碰敏感数据。两者不是重复：前者进风险评估，后者进探针操作闸门。
// 把七项压成一个布尔就会让「有权看结果」等于「有权往生产 JVM 装探针」。

/// §17.3 七项权限的落盘词表（逐字、逐项对应原文顺序）。
pub const TRACE_PERMISSION_TAGS: [&str; 7] = [
    "METHOD_TRACE_VIEW",
    "METHOD_TRACE_CREATE",
    "METHOD_TRACE_INSTALL",
    "METHOD_TRACE_STOP",
    "METHOD_TRACE_REMOVE",
    "METHOD_TRACE_EXPORT",
    "METHOD_TRACE_SENSITIVE",
];

/// 一项方法追踪权限（§17.3）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TracePermission {
    /// METHOD_TRACE_VIEW：只看已有追踪结果
    View,
    /// METHOD_TRACE_CREATE：建立追踪计划
    Create,
    /// METHOD_TRACE_INSTALL：装载探针
    Install,
    /// METHOD_TRACE_STOP：停止采集
    Stop,
    /// METHOD_TRACE_REMOVE：撤销探针
    Remove,
    /// METHOD_TRACE_EXPORT：导出追踪产物
    Export,
    /// METHOD_TRACE_SENSITIVE：采集 §17.2 默认禁止的那几项（必须独立授予）
    Sensitive,
    /// 未归类兜底：不对应任何真实权限，因此**永不**可被授予
    #[default]
    #[serde(other)]
    Unspecified,
}

impl TracePermission {
    /// 全 list（8 值 = §17.3 七项 + 兜底）。
    pub const ALL: [TracePermission; 8] = [
        TracePermission::View,
        TracePermission::Create,
        TracePermission::Install,
        TracePermission::Stop,
        TracePermission::Remove,
        TracePermission::Export,
        TracePermission::Sensitive,
        TracePermission::Unspecified,
    ];

    /// §17.3 的七项词表（不含兜底）。
    pub const SPEC_TAGS: [&str; 7] = TRACE_PERMISSION_TAGS;

    /// 落盘标签。
    pub const fn label(self) -> &'static str {
        match self {
            TracePermission::View => "METHOD_TRACE_VIEW",
            TracePermission::Create => "METHOD_TRACE_CREATE",
            TracePermission::Install => "METHOD_TRACE_INSTALL",
            TracePermission::Stop => "METHOD_TRACE_STOP",
            TracePermission::Remove => "METHOD_TRACE_REMOVE",
            TracePermission::Export => "METHOD_TRACE_EXPORT",
            TracePermission::Sensitive => "METHOD_TRACE_SENSITIVE",
            TracePermission::Unspecified => "UNSPECIFIED",
        }
    }

    /// 反查标签；未知标签落兜底而不是落「最小的那一项」。
    pub fn parse(text: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|permission| permission.label() == text)
            .unwrap_or(TracePermission::Unspecified)
    }

    /// 是否可被授予：只有兜底不可。策略文件里写 `METHOD_TRACE_FOO` 时应当报警，
    /// 而不是默默当成某项已有权限。
    #[must_use]
    pub const fn is_grantable(self) -> bool {
        !matches!(self, TracePermission::Unspecified)
    }

    /// 是否为敏感数据权限（§17.3 末句要求它独立管理）。
    #[must_use]
    pub const fn is_sensitive(self) -> bool {
        matches!(self, TracePermission::Sensitive)
    }

    /// 本权限蕴含的其它权限。**恒为空**——这是「独立管理」的机器可判形式：
    /// 任何「装了 INSTALL 就能 EXPORT」的便捷推断都会让一次授权变成六项授权。
    #[must_use]
    pub const fn implies(self) -> &'static [TracePermission] {
        &[]
    }

    /// 对应的粗粒度能力（用于走 `security` 的风险评估）。兜底不代表任何能力。
    #[must_use]
    pub const fn capability(self) -> Option<Capability> {
        match self {
            // 只看结果与导出产物都不再触及目标 JVM：它们读的是已经落盘的东西。
            TracePermission::View | TracePermission::Export => Some(Capability::ReadOfflineFile),
            TracePermission::Create
            | TracePermission::Install
            | TracePermission::Stop
            | TracePermission::Remove
            | TracePermission::Sensitive => Some(Capability::DynamicMethodTrace),
            TracePermission::Unspecified => None,
        }
    }
}

/// 一个探针操作需要的那一项权限。
///
/// **规范分歧点（偏差登记）**：§17.3 只有七项，没有 `METHOD_TRACE_ACTIVATE`，
/// 而 §19.3 的 `ProbeController::activate` 确实是一个独立动作。本层裁定
/// 「激活要求不低于装载」：激活才意味着事件真的开始冲击业务线程，
/// 若给 `Declare` 那种低权限挡位开口子，「装了没开」就会变成一个合法的规避路径。
/// 兜底动作返回兜底权限，于是 [`check_permission`] 恒拒（未知动作无法映射到权限）。
#[must_use]
pub const fn required_permission(operation: ProbeOperation) -> TracePermission {
    match operation {
        ProbeOperation::Declare => TracePermission::Create,
        ProbeOperation::Install | ProbeOperation::Activate => TracePermission::Install,
        ProbeOperation::Stop => TracePermission::Stop,
        ProbeOperation::Remove => TracePermission::Remove,
        ProbeOperation::Unspecified => TracePermission::Unspecified,
    }
}

/// 一次权限核对的结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionCheck {
    /// 已授予
    Granted { permission: TracePermission },
    /// 未授予
    Missing { permission: TracePermission },
    /// 该动作映不到任何权限（兜底动作），按最严拒
    Unmappable { operation: ProbeOperation },
}

impl PermissionCheck {
    /// 是否放行。
    #[must_use]
    pub const fn is_granted(&self) -> bool {
        matches!(self, PermissionCheck::Granted { .. })
    }

    /// 拒绝理由（进审计 detail）。
    #[must_use]
    pub fn refusal(&self) -> Option<&'static str> {
        match self {
            PermissionCheck::Granted { .. } => None,
            PermissionCheck::Missing { .. } => Some("缺权限"),
            PermissionCheck::Unmappable { .. } => Some("动作无法映射到权限"),
        }
    }
}

/// 核对：`granted` 里有没有这个动作需要的那一项权限。
///
/// 只看显式包含：`implies()` 恒空使得这里不可能出现「凭另一项放行」。
#[must_use]
pub fn check_permission(granted: &[TracePermission], operation: ProbeOperation) -> PermissionCheck {
    let permission = required_permission(operation);
    if !permission.is_grantable() {
        return PermissionCheck::Unmappable { operation };
    }
    if granted.contains(&permission) {
        PermissionCheck::Granted { permission }
    } else {
        PermissionCheck::Missing { permission }
    }
}

/// 敏感数据权限是否已显式授予（§17.2 那八项的唯一放行口）。
#[must_use]
pub fn sensitive_authorized(granted: &[TracePermission]) -> bool {
    granted.contains(&TracePermission::Sensitive)
}

fn approval_reason(check: ApprovalCheck) -> &'static str {
    match check {
        ApprovalCheck::Missing => "无审批记录",
        ApprovalCheck::Spent(status) => status.label(),
        ApprovalCheck::Available => "可用",
        ApprovalCheck::NotRequired => "该能力无需审批",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::element_of;
    use jpa_kernel::JvmInstanceId;
    use jpa_security::{ApprovalScope, DenyAllAuthorization, MemoryApprovalStore};
    use std::sync::Mutex;

    fn target(production: bool) -> JvmTarget {
        let instance =
            JvmInstanceId::parse("01a241da-44cf-71d8-a355-1ee70e81f7db").expect("固定 UUID");
        let mut target = JvmTarget::identified(
            1234,
            instance,
            1_700_000_000_000,
            501,
            "App",
            if production {
                EnvironmentLevel::Production
            } else {
                EnvironmentLevel::Development
            },
        );
        target.instance_id = Some(instance);
        target
    }

    /// 只授予 `DynamicMethodTrace` 的假授权台账。
    #[derive(Default)]
    struct GrantOne(Mutex<Vec<(String, Capability, String)>>);

    impl GrantOne {
        fn grant(&self, principal: &str, capability: Capability, target: &str) {
            self.0.lock().expect("锁").push((
                principal.to_string(),
                capability,
                target.to_string(),
            ));
        }
    }

    impl Authorization for GrantOne {
        fn is_granted(&self, principal: &str, capability: Capability, target: &str) -> bool {
            self.0
                .lock()
                .expect("锁")
                .iter()
                .any(|(p, c, t)| p == principal && *c == capability && t == target)
        }
    }

    #[test]
    fn a_missing_authorization_record_is_a_refusal_not_a_pass() {
        // 反证（权限验证要素）：默认拒绝。
        let err = authorize(
            &DenyAllAuthorization,
            &Subject::human("alice"),
            Capability::DynamicMethodTrace,
            &target(false),
        )
        .expect_err("查无记录必须判红");
        assert_eq!(element_of(&err), SafetyElement::PermissionCheck);
        assert_eq!(err.exit_code(), jpa_kernel::ExitCode::PermissionDenied);
        assert_eq!(err.kind(), jpa_kernel::ErrorKind::PermissionDenied);
    }

    #[test]
    fn an_granted_principal_passes_and_a_different_one_does_not() {
        let auth = GrantOne::default();
        let one = target(false);
        auth.grant("alice", Capability::DynamicMethodTrace, &one.audit_key());
        assert!(authorize(
            &auth,
            &Subject::human("alice"),
            Capability::DynamicMethodTrace,
            &one
        )
        .is_ok());
        assert!(
            authorize(
                &auth,
                &Subject::human("bob"),
                Capability::DynamicMethodTrace,
                &one
            )
            .is_err(),
            "授权按主体收紧，不得串号"
        );
        assert!(
            authorize(&auth, &Subject::human("alice"), Capability::HeapDump, &one).is_err(),
            "一种能力的授权不得被读成全部能力"
        );
    }

    #[test]
    fn unapproved_high_risk_is_attributed_to_the_authorization_element() {
        // 反证（用户授权要素）：退出码必须是 8（缺审批）而不是 7（权限不足）。
        let request =
            policy_request_for(&target(false), Capability::DynamicMethodTrace, false, None);
        let decision = jpa_security::DefaultPolicy.decide(&request);
        let err = decide(&jpa_security::DefaultPolicy, &request).expect_err("动态方法追踪需要审批");
        assert!(!decision.is_allowed());
        assert_eq!(element_of(&err), SafetyElement::UserAuthorization);
        assert_eq!(err.exit_code(), jpa_kernel::ExitCode::ApprovalRequired);
        assert!(err.summary().contains("需要显式审批"), "{}", err.summary());
    }

    #[test]
    fn production_high_risk_is_a_policy_denial_not_a_missing_approval() {
        // 同样是拒绝，要素与退出码必须不同：用户补救动作不一样。
        let request = policy_request_for(&target(true), Capability::HeapDump, true, None);
        let err =
            decide(&jpa_security::DefaultPolicy, &request).expect_err("生产环境堆转储被策略禁止");
        assert_eq!(element_of(&err), SafetyElement::PermissionCheck);
        assert_eq!(err.exit_code(), jpa_kernel::ExitCode::PolicyDenied);
        assert_eq!(
            request.effective_environment(),
            EnvironmentLevel::Production
        );
    }

    #[test]
    fn the_request_carries_the_real_environment_not_a_guess() {
        let request = policy_request_for(
            &target(true),
            Capability::DynamicMethodTrace,
            true,
            Some(RequestLimits {
                duration_secs: Some(60),
                concurrency: None,
                output_bytes: None,
            }),
        );
        assert_eq!(
            request.environment_level,
            Some(EnvironmentLevel::Production)
        );
        assert!(request.environment.production);
        assert!(request.budgeted(), "申报了时长即算有预算（§5.4 第十一条）");
        assert!(
            request.jvm_instance.is_some(),
            "实例身份必须随请求走，否则 APPLICATION 层匹配不上"
        );
        assert_eq!(request.approvals, 1);
    }

    #[test]
    fn an_unbudgeted_request_is_visible_to_the_policy_engine() {
        let request =
            policy_request_for(&target(false), Capability::DynamicMethodTrace, true, None);
        assert!(!request.budgeted(), "没申报任何上界");
    }

    #[test]
    fn the_approval_gate_distinguishes_missing_from_spent() {
        // 反证：缺审批与批条用完必须是两个结论（补救动作不同：前者补批、后者重批）。
        let store = MemoryApprovalStore::default();
        let now = Timestamp::from_unix_millis(1_700_000_000_000);
        let scope = ApprovalScope {
            jvm_instance: Some(target(false).instance_id.unwrap().to_string()),
            ..ApprovalScope::default()
        };
        let missing = approval_gate(
            &store,
            Capability::DynamicMethodTrace,
            &target(false),
            &scope,
            true,
            &now,
        )
        .expect_err("一条审批都没有必须判红");
        assert_eq!(element_of(&missing), SafetyElement::UserAuthorization);
        assert_eq!(missing.exit_code(), jpa_kernel::ExitCode::ApprovalRequired);
        assert!(
            missing.summary().contains("无审批记录"),
            "{}",
            missing.summary()
        );

        assert_eq!(
            approval_gate(
                &store,
                Capability::DynamicMethodTrace,
                &target(false),
                &scope,
                false,
                &now
            )
            .expect("该能力本轮不要求审批"),
            ApprovalCheck::NotRequired
        );
    }

    #[test]
    fn a_consumed_token_cannot_be_used_twice() {
        // §17.5 幂等实验的授权面：一次性令牌用完即失效。
        let store = MemoryApprovalStore::default();
        let now = Timestamp::from_unix_millis(1_700_000_000_000);
        let scope = ApprovalScope {
            jvm_instance: Some("jvm-1".to_string()),
            ..ApprovalScope::default()
        };
        let mut record = jpa_security::Approval::request(
            Approver::human("alice"),
            Capability::DynamicMethodTrace,
            "jvm:jvm-1:pid=1234",
            scope.clone(),
            RiskLevel::R3,
            &now,
        );
        let token = record
            .grant(&Approver::human("bob"), "本次追踪需要", 600, &now)
            .expect("批准")
            .expect("非双人，直接发令牌");
        store.save(&record).expect("落盘");

        let outcome = consume_approval_token(
            &store,
            record.approval_id,
            &token.secret,
            &scope,
            &Subject::human("collector"),
            "policy-v1",
            &now,
        )
        .expect("首次消费");
        assert_eq!(outcome.check, ApprovalCheck::Available);
        assert_eq!(
            outcome.authorization.policy_version.as_deref(),
            Some("policy-v1"),
            "策略版本必须在授权那一刻定稿"
        );
        assert!(outcome.authorization.approval_ref.is_some());
        let err = consume_approval_token(
            &store,
            record.approval_id,
            &token.secret,
            &scope,
            &Subject::human("collector"),
            "policy-v1",
            &now,
        )
        .expect_err("第二次消费必须失败");
        assert_eq!(element_of(&err), SafetyElement::UserAuthorization);
        assert_eq!(err.exit_code(), jpa_kernel::ExitCode::ApprovalRequired);
    }

    #[test]
    fn a_token_issued_for_one_jvm_cannot_be_spent_on_another() {
        let store = MemoryApprovalStore::default();
        let now = Timestamp::from_unix_millis(1_700_000_000_000);
        let approved = ApprovalScope {
            jvm_instance: Some("jvm-1".to_string()),
            ..ApprovalScope::default()
        };
        let mut record = jpa_security::Approval::request(
            Approver::human("alice"),
            Capability::DynamicMethodTrace,
            "jvm:jvm-1:pid=1234",
            approved.clone(),
            RiskLevel::R3,
            &now,
        );
        let token = record
            .grant(&Approver::human("bob"), "只批 jvm-1", 600, &now)
            .expect("批准")
            .expect("发令牌");
        store.save(&record).expect("落盘");
        let presented = ApprovalScope {
            jvm_instance: Some("jvm-2".to_string()),
            ..ApprovalScope::default()
        };
        let err = consume_approval_token(
            &store,
            record.approval_id,
            &token.secret,
            &presented,
            &Subject::human("collector"),
            "v1",
            &now,
        )
        .expect_err("跨 JVM 使用必须判红");
        assert_eq!(element_of(&err), SafetyElement::UserAuthorization);
    }

    #[test]
    fn an_automated_identity_can_request_but_never_grant() {
        // JPA-05-007 §15：Agent 无法自行审批。本层的 Subject 必须把这一点带过去。
        let agent = Subject::agent("jpa-agent");
        assert!(agent.approver().automated);
        let now = Timestamp::from_unix_millis(1_700_000_000_000);
        let mut record = jpa_security::Approval::request(
            agent.approver(),
            Capability::DynamicMethodTrace,
            "jvm:jvm-1:pid=1234",
            ApprovalScope::default(),
            RiskLevel::R3,
            &now,
        );
        let err = record
            .grant(&agent.approver(), "自我批准", 600, &now)
            .expect_err("自动化身份不得签发");
        assert_eq!(err.exit_code(), jpa_kernel::ExitCode::ApprovalRequired);
    }

    #[test]
    fn the_two_person_rule_is_delegated_not_reimplemented() {
        assert!(two_person_needed(
            EnvironmentLevel::CriticalProduction,
            RiskLevel::R1
        ));
        assert!(two_person_needed(
            EnvironmentLevel::Development,
            RiskLevel::R4
        ));
        assert!(!two_person_needed(
            EnvironmentLevel::Production,
            RiskLevel::R3
        ));
        assert_eq!(
            two_person_needed(EnvironmentLevel::Production, RiskLevel::R3),
            approval::two_person_required(EnvironmentLevel::Production, RiskLevel::R3),
            "判据只有一份"
        );
    }

    #[test]
    fn the_subject_maps_to_both_approver_shapes() {
        let human = Subject::human("alice");
        assert!(!human.approver().automated);
        assert_eq!(human.approver().id, "alice");
        assert!(Subject::agent("svc").approver().automated);
    }

    #[test]
    fn the_seven_permissions_are_named_verbatim() {
        let tags: Vec<&str> = TracePermission::ALL
            .iter()
            .copied()
            .filter(|permission| *permission != TracePermission::Unspecified)
            .map(TracePermission::label)
            .collect();
        assert_eq!(tags, TRACE_PERMISSION_TAGS.to_vec());
        assert_eq!(tags.len(), 7, "§17.3 点名七项，多一项少一项都是词表漂移");
        for permission in TracePermission::ALL {
            assert_eq!(TracePermission::parse(permission.label()), permission);
        }
    }

    #[test]
    fn no_permission_implies_another_one() {
        // §17.3 末句「敏感数据采集权限必须独立管理」的强形式：本层不做任何蕴含。
        for permission in TracePermission::ALL {
            assert!(
                permission.implies().is_empty(),
                "{} 不得带出其它权限：{:?}",
                permission.label(),
                permission.implies()
            );
        }
        // 给了其余六项仍不算拿到敏感权限。
        let broad: Vec<TracePermission> = TracePermission::ALL
            .into_iter()
            .filter(|permission| !permission.is_sensitive() && permission.is_grantable())
            .collect();
        assert_eq!(broad.len(), 6);
        assert!(!sensitive_authorized(&broad), "六项非敏感权限凑不出第七项");
    }

    #[test]
    fn activating_a_probe_needs_no_less_than_installing_it() {
        assert_eq!(
            required_permission(ProbeOperation::Activate),
            required_permission(ProbeOperation::Install),
            "「装了没开」不能成为一个低权限规避路径"
        );
        assert_eq!(
            required_permission(ProbeOperation::Declare),
            TracePermission::Create
        );
        assert_eq!(
            required_permission(ProbeOperation::Remove),
            TracePermission::Remove
        );
        assert_eq!(
            required_permission(ProbeOperation::Stop),
            TracePermission::Stop
        );
    }

    #[test]
    fn a_grant_list_only_opens_the_operation_it_names() {
        let granted = [TracePermission::Install];
        assert!(check_permission(&granted, ProbeOperation::Install).is_granted());
        assert!(check_permission(&granted, ProbeOperation::Activate).is_granted());
        assert_eq!(
            check_permission(&granted, ProbeOperation::Remove),
            PermissionCheck::Missing {
                permission: TracePermission::Remove
            }
        );
        assert_eq!(
            check_permission(&granted, ProbeOperation::Declare),
            PermissionCheck::Missing {
                permission: TracePermission::Create
            }
        );
        assert_eq!(
            check_permission(&[], ProbeOperation::Unspecified),
            PermissionCheck::Unmappable {
                operation: ProbeOperation::Unspecified
            }
        );
        // 兜底动作没有「放行」这条路，即使 granted 里写了兜底也仍然拒。
        assert_eq!(
            check_permission(&[TracePermission::Unspecified], ProbeOperation::Install),
            PermissionCheck::Missing {
                permission: TracePermission::Install
            }
        );
    }

    #[test]
    fn an_unmappable_refusal_still_explains_itself() {
        let check = PermissionCheck::Unmappable {
            operation: ProbeOperation::Unspecified,
        };
        assert!(!check.is_granted());
        assert_eq!(check.refusal(), Some("动作无法映射到权限"));
        assert_eq!(
            PermissionCheck::Missing {
                permission: TracePermission::Sensitive
            }
            .refusal(),
            Some("缺权限")
        );
        assert_eq!(
            PermissionCheck::Granted {
                permission: TracePermission::View
            }
            .refusal(),
            None
        );
    }

    #[test]
    fn only_view_and_export_stop_touching_the_target_jvm() {
        for permission in TracePermission::ALL {
            match permission {
                TracePermission::View | TracePermission::Export => {
                    assert_eq!(permission.capability(), Some(Capability::ReadOfflineFile));
                    assert!(
                        !permission.capability().unwrap().touches_target_jvm(),
                        "{} 读的是已落盘的结果",
                        permission.label()
                    );
                }
                TracePermission::Unspecified => {
                    assert_eq!(permission.capability(), None, "兜底不得冒充任何粗粒度能力")
                }
                other => {
                    assert_eq!(
                        other.capability(),
                        Some(Capability::DynamicMethodTrace),
                        "{}",
                        other.label()
                    );
                    assert!(other.capability().unwrap().is_high_risk());
                }
            }
        }
    }

    #[test]
    fn unknown_permission_tags_degrade_and_the_catch_all_is_not_grantable() {
        assert_eq!(
            TracePermission::parse("METHOD_TRACE_RETRANSFORM"),
            TracePermission::Unspecified
        );
        assert!(!TracePermission::Unspecified.is_grantable());
        for permission in TracePermission::ALL {
            let text = serde_json::to_string(&permission).expect("序列化");
            assert_eq!(
                serde_json::from_str::<TracePermission>(&text).expect("反"),
                permission,
                "{text}"
            );
        }
        let unknown: TracePermission =
            serde_json::from_str("\"METHOD_TRACE_FUTURE\"").expect("未知标签不得报错");
        assert_eq!(unknown, TracePermission::Unspecified);
        // 兜底词不得混进落盘词表（与 domain 同纪律）。
        assert!(!TRACE_PERMISSION_TAGS.contains(&"UNSPECIFIED"));
    }
}
