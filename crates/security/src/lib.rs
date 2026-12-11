//! 安全与授权基础设施（JPA-05-007、JPA-09-002 WP-P1-008）。
//!
//! 三个模块各有分工，避免「默认拒绝」与「策略引擎」各说各话：
//! - [`Capability`] / [`Authorization`]：能力分类与授权主体接口；
//! - [`DefaultPolicy`]：无策略配置时的兜底判定；
//! - [`policy::LayeredPolicyEngine`]：JPA-05-007 §5 的七层策略求值与风险评估；
//! - [`approval`]：一次性审批令牌（grant / consume / expire / revoke + 持久化）。
//!
//! 判定必须可解释：每个决策都携带 `reason` 与 §5.5 的策略溯源，供审计（`jpa-audit`）
//! 与 CLI 退出码使用。
//!
//! 两块分工：`DefaultPolicy` 是**无策略配置时的兜底判定**（默认拒绝 + 生产保护），
//! `policy::LayeredPolicyEngine` 是 JPA-05-007 §5 要求的**七层策略求值引擎**。

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use jpa_kernel::{ErrorKind, ExitCode, JpaError};
use serde::{Deserialize, Serialize};

pub mod approval;
pub mod policy;

pub use approval::{
    check as check_approval, two_person_required, Approval, ApprovalCheck, ApprovalScope,
    ApprovalStatus, ApprovalStore, Approver, FileApprovalStore, IssuedToken, MemoryApprovalStore,
};
pub use policy::{
    reevaluate, ApprovalRules, AuthorizationRules, CircuitBreakerRules, ConcurrencyLimits,
    DataProtectionRules, DurationLimits, EffectivePeriod, EmergencyStopRules, EnvironmentLevel,
    Evaluation, LayerOpinion, LayeredPolicyEngine, MatchResult, MergedLimits, PolicyLayer,
    PolicyProvenance, PolicyScope, ProductionSecurityPolicy, Reevaluation, RequestLimits,
    ResourceLimits, RiskAssessment, RiskLevel, RunningPolicy, SecurityPosture, Verdict,
};

/// 被请求的能力。命名与 JPA-05-007 的在线诊断能力对齐。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Capability {
    /// 只读离线文件
    ReadOfflineFile,
    /// 列出本机 JVM 进程
    ListJvmProcesses,
    /// 读取 JVM 系统属性
    ReadJvmProperties,
    /// Attach 到运行中的 JVM
    AttachToJvm,
    /// 开启 JFR 录制（有性能开销）
    StartJfrRecording,
    /// 动态方法追踪（高风险）
    DynamicMethodTrace,
    /// 触发线程转储
    ThreadDump,
    /// 触发堆转储（可能导致 STW，属高危）
    HeapDump,
    /// 修改运行期参数
    ModifyRuntimeOption,
}

impl Capability {
    /// 全部能力，供策略文件的字符串标签反查与默认值遍历。
    pub const ALL: [Capability; 9] = [
        Capability::ReadOfflineFile,
        Capability::ListJvmProcesses,
        Capability::ReadJvmProperties,
        Capability::AttachToJvm,
        Capability::StartJfrRecording,
        Capability::DynamicMethodTrace,
        Capability::ThreadDump,
        Capability::HeapDump,
        Capability::ModifyRuntimeOption,
    ];

    /// 按标签反查能力。策略里的 `Allowed/Denied Operations` 是字符串，
    /// 未知标签必须返回 `None` 而不是悄悄当成某个已存在的能力。
    pub fn parse(text: &str) -> Option<Capability> {
        Self::ALL.into_iter().find(|c| c.label() == text)
    }

    /// 是否为高危能力：会改变目标 JVM 状态或造成显著停顿。
    pub const fn is_high_risk(self) -> bool {
        matches!(
            self,
            Capability::HeapDump
                | Capability::DynamicMethodTrace
                | Capability::ModifyRuntimeOption
                | Capability::StartJfrRecording
        )
    }

    /// 是否会触及目标 JVM。
    ///
    /// §4.2 把 R0 定义为「仅分析已有数据」：离线分析根本不存在「目标 JVM 环境」
    /// 这一因素（§4.1 列的是**目标**环境等级），因此环境修正只能对触及目标
    /// 进程的能力生效——否则未知环境会把所有离线分析推离 R0，R0 成为拿不到的等级。
    pub const fn touches_target_jvm(self) -> bool {
        !matches!(self, Capability::ReadOfflineFile)
    }

    /// 是否必须审批才能执行。
    pub const fn requires_approval(self) -> bool {
        self.is_high_risk() || matches!(self, Capability::AttachToJvm)
    }

    /// 能力标签。
    pub const fn label(self) -> &'static str {
        match self {
            Capability::ReadOfflineFile => "READ_OFFLINE_FILE",
            Capability::ListJvmProcesses => "LIST_JVM_PROCESSES",
            Capability::ReadJvmProperties => "READ_JVM_PROPERTIES",
            Capability::AttachToJvm => "ATTACH_TO_JVM",
            Capability::StartJfrRecording => "START_JFR_RECORDING",
            Capability::DynamicMethodTrace => "DYNAMIC_METHOD_TRACE",
            Capability::ThreadDump => "THREAD_DUMP",
            Capability::HeapDump => "HEAP_DUMP",
            Capability::ModifyRuntimeOption => "MODIFY_RUNTIME_OPTION",
        }
    }
}

/// 运行环境画像，用于判定是否为生产环境。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EnvironmentProfile {
    /// 是否被判定为生产环境（JPA-05-007 要求生产环境默认收紧）
    pub production: bool,
    /// 是否以目标进程同用户身份运行
    pub same_user_as_target: bool,
    /// 当前进程是否为 root
    pub elevated: bool,
}

/// 一次策略判定请求。除能力与环境画像外，还带上海量求值需要的
/// 环境等级、作用域标识与申报预算（JPA-05-007 §3.1 / §5.1 / §5.4）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyRequest {
    /// 请求的能力
    pub capability: Capability,
    /// 目标描述（不含完整命令行）
    pub target: String,
    /// 环境画像
    pub environment: EnvironmentProfile,
    /// 是否已获得审批
    pub approval_granted: bool,
    /// 已取得的审批份数（§3.5 核心生产可要求双人审批）
    pub approvals: u8,
    /// 目标环境等级（§3.1）。`None` 表示环境未知，走 §3.4 的保守分支
    pub environment_level: Option<EnvironmentLevel>,
    /// 应用标识（APPLICATION_POLICY 的匹配维度）
    pub application: Option<String>,
    /// JVM 实例标识（JVM_POLICY 的匹配维度）
    pub jvm_instance: Option<String>,
    /// 申报的运行参数（§5.4「默认禁止无预算任务」的判据）
    pub requested: Option<RequestLimits>,
}

impl PolicyRequest {
    /// 构造一次请求：环境等级与作用域标识留空、无申报预算，
    /// 由调用方按已知信息补齐——留空比伪造一个「开发环境」安全。
    pub fn new(
        capability: Capability,
        target: impl Into<String>,
        environment: EnvironmentProfile,
        approval_granted: bool,
    ) -> Self {
        Self {
            capability,
            target: target.into(),
            environment,
            approval_granted,
            approvals: u8::from(approval_granted),
            environment_level: None,
            application: None,
            jvm_instance: None,
            requested: None,
        }
    }

    /// §3.4：环境无法确认时按最严等级参与风险评估，不得当成开发环境。
    /// 只有 `production` 布尔位时落在 PRODUCTION，两者皆无落在 CRITICAL_PRODUCTION。
    #[must_use]
    pub fn effective_environment(&self) -> EnvironmentLevel {
        match self.environment_level {
            Some(level) => level,
            None if self.environment.production => EnvironmentLevel::Production,
            None => EnvironmentLevel::CriticalProduction,
        }
    }

    /// 是否申报了预算（§5.4 第十一条）：三项运行参数至少要有一项被显式设定。
    #[must_use]
    pub fn budgeted(&self) -> bool {
        self.requested.is_some_and(|limits| {
            limits.duration_secs.is_some()
                || limits.concurrency.is_some()
                || limits.output_bytes.is_some()
        })
    }
}

/// 判定结果：允许或拒绝，并给出原因、对应退出码与 §5.5 的策略溯源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// 允许
    Allowed {
        /// 判定说明
        reason: String,
        /// 命中的策略与版本（§5.5 五字段）
        provenance: PolicyProvenance,
    },
    /// 拒绝
    Denied {
        /// 拒绝原因
        reason: String,
        /// 归属的退出码（7 权限 / 8 审批 / 9 策略）
        code: ExitCode,
        /// 对应的错误类别
        kind: ErrorKind,
        /// 命中的策略与版本（§5.5 五字段）
        provenance: PolicyProvenance,
    },
}

impl Decision {
    /// 是否允许。
    pub fn is_allowed(&self) -> bool {
        matches!(self, Decision::Allowed { .. })
    }

    /// 拒绝时转成统一错误；允许时返回 `Ok(())`。
    pub fn into_result(self) -> Result<(), JpaError> {
        match self {
            Decision::Allowed { .. } => Ok(()),
            Decision::Denied {
                reason, code, kind, ..
            } => Err(JpaError::with_kind(kind, reason).with_exit_code(code)),
        }
    }

    /// 判定说明文本（拒绝时即拒绝原因）。
    pub fn reason(&self) -> &str {
        match self {
            Decision::Allowed { reason, .. } | Decision::Denied { reason, .. } => reason,
        }
    }

    /// 本次判定引用的策略溯源。审计事件必须带上它，否则事后无法还原
    /// 「当时按哪一版策略放行」。
    #[must_use]
    pub fn provenance(&self) -> &PolicyProvenance {
        match self {
            Decision::Allowed { provenance, .. } | Decision::Denied { provenance, .. } => {
                provenance
            }
        }
    }

    /// 拒绝时的退出码；允许时为 `None`。
    #[must_use]
    pub fn exit_code(&self) -> Option<ExitCode> {
        match self {
            Decision::Allowed { .. } => None,
            Decision::Denied { code, .. } => Some(*code),
        }
    }

    /// 补写策略溯源。分层引擎在求值末尾统一挂上，兜底策略挂占位记录，
    /// 保证审计里不会出现缺字段的决策。
    #[must_use]
    pub fn with_provenance(self, provenance: PolicyProvenance) -> Self {
        match self {
            Decision::Allowed { reason, .. } => Decision::Allowed { reason, provenance },
            Decision::Denied {
                reason, code, kind, ..
            } => Decision::Denied {
                reason,
                code,
                kind,
                provenance,
            },
        }
    }
}

/// 策略引擎接口。实现方必须保证判定是确定性的、可解释的。
pub trait Policy: Send + Sync {
    /// 对一次请求作出判定。
    fn decide(&self, request: &PolicyRequest) -> Decision;

    /// 引擎名称与版本，用于审计记录。
    fn name(&self) -> &str;
}

/// 保守的默认策略：
/// - 离线只读永远允许；
/// - 需要审批的能力在未审批时返回 8；
/// - 生产环境下高危能力一律返回 9；
/// - 非目标进程同用户且能力涉及 Attach 时返回 7。
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultPolicy;

impl Policy for DefaultPolicy {
    fn decide(&self, request: &PolicyRequest) -> Decision {
        Self::judge(request)
    }

    fn name(&self) -> &str {
        "default"
    }
}

/// 兜底判定的构造入口：它不参与分层求值，因此挂占位溯源而不是留空字段，
/// 保证审计事件里的 §5.5 五字段在两条路径上都存在。
fn allow(reason: impl Into<String>) -> Decision {
    Decision::Allowed {
        reason: reason.into(),
        provenance: PolicyProvenance::unattributed(),
    }
}

fn deny(reason: impl Into<String>, code: ExitCode) -> Decision {
    Decision::Denied {
        reason: reason.into(),
        code,
        kind: ErrorKind::PermissionDenied,
        provenance: PolicyProvenance::unattributed(),
    }
}

impl DefaultPolicy {
    fn judge(request: &PolicyRequest) -> Decision {
        let cap = request.capability;
        if matches!(
            cap,
            Capability::ReadOfflineFile | Capability::ListJvmProcesses
        ) {
            return allow("只读且不触及目标进程");
        }
        if cap.requires_approval() && !request.approval_granted {
            return deny(
                format!("{} 需要显式审批", cap.label()),
                ExitCode::ApprovalRequired,
            );
        }
        if request.environment.production && cap.is_high_risk() {
            return deny(
                format!("{} 在生产环境被安全策略禁止（JPA-05-007）", cap.label()),
                ExitCode::PolicyDenied,
            );
        }
        if matches!(
            cap,
            Capability::AttachToJvm | Capability::ReadJvmProperties | Capability::HeapDump
        ) && !request.environment.same_user_as_target
            && !request.environment.elevated
        {
            return deny(
                "目标进程属主与当前用户不同，且未提权",
                ExitCode::PermissionDenied,
            );
        }
        allow("满足默认策略要求")
    }
}

/// 权限授予记录（最小实现，用于 WP-P1-008 的判定链路与审计）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Permission {
    /// 能力
    pub capability: Capability,
    /// 授权主体（本机用户标识，不含敏感信息）
    pub principal: String,
    /// 作用目标
    pub target: String,
}

// 审批记录已升级到 `approval::Approval`（带状态机、有效期与一次性令牌），
// 首轮交付的静态三元组在此移除，避免两套「审批」并存。

/// 授权检查接口：把「是否已授权」与「策略是否允许」分离，便于组合。
pub trait Authorization: Send + Sync {
    /// 主体是否被授予该能力。
    fn is_granted(&self, principal: &str, capability: Capability, target: &str) -> bool;
}

/// 无任何授权记录的空实现，用于默认拒绝。
#[derive(Debug, Default, Clone)]
pub struct DenyAllAuthorization;

impl Authorization for DenyAllAuthorization {
    fn is_granted(&self, _principal: &str, _capability: Capability, _target: &str) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(capability: Capability, env: EnvironmentProfile, approved: bool) -> PolicyRequest {
        PolicyRequest::new(capability, "pid=4321", env, approved)
    }

    #[test]
    fn offline_read_is_always_allowed() {
        let policy = DefaultPolicy;
        let d = policy.decide(&request(
            Capability::ReadOfflineFile,
            EnvironmentProfile::default(),
            false,
        ));
        assert!(d.is_allowed());
        assert_eq!(policy.name(), "default");
    }

    #[test]
    fn unapproved_high_risk_maps_to_exit_code_8() {
        let d = DefaultPolicy.decide(&request(
            Capability::HeapDump,
            EnvironmentProfile {
                same_user_as_target: true,
                ..Default::default()
            },
            false,
        ));
        assert!(!d.is_allowed());
        let err = d.into_result().unwrap_err();
        assert_eq!(err.exit_code(), ExitCode::ApprovalRequired);
        assert_eq!(err.exit_code().as_i32(), 8);
        assert_eq!(err.kind(), ErrorKind::PermissionDenied);
    }

    #[test]
    fn production_blocks_risky_capabilities() {
        let d = DefaultPolicy.decide(&request(
            Capability::DynamicMethodTrace,
            EnvironmentProfile {
                production: true,
                same_user_as_target: true,
                elevated: true,
            },
            true,
        ));
        let code = d.into_result().unwrap_err().exit_code();
        assert_eq!(code, ExitCode::PolicyDenied, "生产环境策略拒绝为 9");
        assert_eq!(code.as_i32(), 9);
    }

    #[test]
    fn cross_user_attach_is_permission_denied() {
        let d = DefaultPolicy.decide(&request(
            Capability::AttachToJvm,
            EnvironmentProfile {
                production: false,
                same_user_as_target: false,
                elevated: false,
            },
            true,
        ));
        let err = d.into_result().unwrap_err();
        assert_eq!(err.exit_code(), ExitCode::PermissionDenied);
        assert_eq!(err.exit_code().as_i32(), 7);
    }

    #[test]
    fn approved_same_user_attach_is_allowed() {
        let d = DefaultPolicy.decide(&request(
            Capability::AttachToJvm,
            EnvironmentProfile {
                production: false,
                same_user_as_target: true,
                elevated: false,
            },
            true,
        ));
        assert!(d.is_allowed(), "{}", d.reason());
    }

    #[test]
    fn capability_classification_is_consistent() {
        assert!(Capability::HeapDump.requires_approval());
        assert!(Capability::AttachToJvm.requires_approval());
        assert!(!Capability::ListJvmProcesses.requires_approval());
        assert!(!Capability::ThreadDump.is_high_risk());
        assert_eq!(Capability::ALL.len(), 9, "§6.4 要求的能力清单必须可枚举");
        for c in Capability::ALL {
            assert!(!c.label().is_empty());
            let json = serde_json::to_string(&c).unwrap();
            assert_eq!(json, format!("\"{}\"", c.label()));
            // 策略文件里的字符串必须能反查回能力，未知标签返回 None。
            assert_eq!(Capability::parse(c.label()), Some(c));
        }
        assert_eq!(Capability::parse("INSTALL_PROBE"), None);
    }

    #[test]
    fn deny_all_is_default_deny() {
        let auth = DenyAllAuthorization;
        assert!(!auth.is_granted("alice", Capability::HeapDump, "pid=1"));
        let p = Permission {
            capability: Capability::ThreadDump,
            principal: "alice".to_string(),
            target: "pid=1".to_string(),
        };
        // 审批必须是带状态的一次性令牌，而不是无生命周期的静态三元组。
        let approval = Approval::request(
            Approver::human("alice"),
            Capability::ThreadDump,
            "pid=1",
            ApprovalScope::default(),
            RiskLevel::R2,
            &jpa_kernel::Timestamp::now(),
        );
        assert_eq!(approval.status, ApprovalStatus::Requested);
        assert_eq!(approval.capability, p.capability);
        assert!(approval.token_digest.is_none(), "未批准不得有令牌");
    }
}
