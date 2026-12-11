//! 分层安全策略引擎（JPA-05-007 §5）。
//!
//! 与 `lib.rs` 里保守的 `DefaultPolicy` 的分工：`DefaultPolicy` 是无策略配置时的
//! 兜底判定（默认拒绝 + 生产保护），本模块是规范要求的**七层策略求值**：
//! - §5.1 七个策略层级；
//! - §5.2 冲突取更严格，且低层级的允许规则不得覆盖高层级的禁止规则；
//! - §5.3 `ProductionSecurityPolicy` 全 16 字段；
//! - §5.4 十一条默认策略逐条可断言；
//! - §5.5 策略版本五字段进决策记录，运行中任务遇更严策略触发重评估。

use jpa_kernel::{ErrorKind, ExitCode, Timestamp};
use serde::{Deserialize, Serialize};

use crate::{Capability, Decision, Policy, PolicyRequest};

/// 环境等级（JPA-05-007 §3.1 五级）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EnvironmentLevel {
    /// 本地开发环境
    Development,
    /// 测试环境
    Test,
    /// 预生产环境
    Staging,
    /// 生产环境
    Production,
    /// 核心生产环境
    CriticalProduction,
}

impl EnvironmentLevel {
    /// 全部等级，由宽到严。
    pub const ALL: [EnvironmentLevel; 5] = [
        EnvironmentLevel::Development,
        EnvironmentLevel::Test,
        EnvironmentLevel::Staging,
        EnvironmentLevel::Production,
        EnvironmentLevel::CriticalProduction,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            EnvironmentLevel::Development => "DEVELOPMENT",
            EnvironmentLevel::Test => "TEST",
            EnvironmentLevel::Staging => "STAGING",
            EnvironmentLevel::Production => "PRODUCTION",
            EnvironmentLevel::CriticalProduction => "CRITICAL_PRODUCTION",
        }
    }

    /// 严格度序位（0 最宽）。
    pub const fn rank(self) -> u8 {
        match self {
            EnvironmentLevel::Development => 0,
            EnvironmentLevel::Test => 1,
            EnvironmentLevel::Staging => 2,
            EnvironmentLevel::Production => 3,
            EnvironmentLevel::CriticalProduction => 4,
        }
    }

    /// §3.3 多来源冲突时取更严格的等级。
    pub const fn stricter(self, other: Self) -> Self {
        if self.rank() >= other.rank() {
            self
        } else {
            other
        }
    }

    /// 是否属于生产范畴（含核心生产）。
    pub const fn is_production(self) -> bool {
        self.rank() >= EnvironmentLevel::Production.rank()
    }

    /// 按标签解析（供配置与环境识别复用）。
    pub fn from_label(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|l| l.label() == text)
    }
}

/// 基础风险等级（JPA-05-007 §4.2 五级）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum RiskLevel {
    /// Offline：仅分析已有数据
    R0,
    /// Low：低开销只读在线采集
    R1,
    /// Moderate：有限在线采集
    R2,
    /// High：增强诊断或动态探针
    R3,
    /// Critical：高影响运行时操作
    R4,
}

impl RiskLevel {
    /// 全部等级。
    pub const ALL: [RiskLevel; 5] = [
        RiskLevel::R0,
        RiskLevel::R1,
        RiskLevel::R2,
        RiskLevel::R3,
        RiskLevel::R4,
    ];

    /// 等级标签。
    pub const fn label(self) -> &'static str {
        match self {
            RiskLevel::R0 => "R0",
            RiskLevel::R1 => "R1",
            RiskLevel::R2 => "R2",
            RiskLevel::R3 => "R3",
            RiskLevel::R4 => "R4",
        }
    }

    /// 序位（0..=4）。
    pub const fn rank(self) -> u8 {
        match self {
            RiskLevel::R0 => 0,
            RiskLevel::R1 => 1,
            RiskLevel::R2 => 2,
            RiskLevel::R3 => 3,
            RiskLevel::R4 => 4,
        }
    }

    /// 取更严（更高）的风险等级。
    pub const fn at_least(self, other: Self) -> Self {
        if self.rank() >= other.rank() {
            self
        } else {
            other
        }
    }

    /// 按能力给出 §4.3 的默认基线等级。
    ///
    /// 规范明确「风险等级必须根据实际操作重新评估，不能仅依赖表格中的默认值」，
    /// 因此这里只是 `RiskAssessment` 的输入，不是最终结论。
    pub const fn base_for(capability: Capability) -> Self {
        match capability {
            Capability::ReadOfflineFile => RiskLevel::R0,
            Capability::ListJvmProcesses | Capability::ReadJvmProperties => RiskLevel::R1,
            Capability::AttachToJvm | Capability::ThreadDump | Capability::StartJfrRecording => {
                RiskLevel::R2
            }
            // 在线 Heap Dump 可造成显著停顿（§4.3 行：在线 Heap Dump → R4）。
            Capability::HeapDump => RiskLevel::R4,
            // 广泛方法追踪 + 修改运行期参数属高影响运行时操作（§4.3 R4 行）。
            Capability::DynamicMethodTrace | Capability::ModifyRuntimeOption => RiskLevel::R4,
        }
    }
}

/// 策略层级（JPA-05-007 §5.1 七层），`rank` 越小层级越高。
/// `Default` 落在 ORGANIZATION——默认作用域必须是最高层，而不是可被绕过会话层。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PolicyLayer {
    /// 组织级
    #[default]
    Organization,
    /// 环境级
    Environment,
    /// 应用级
    Application,
    /// JVM 级
    Jvm,
    /// 诊断类型级
    DiagnosticType,
    /// 用户级
    User,
    /// 会话级
    Session,
}

impl PolicyLayer {
    /// 全部层级，由高到低。
    pub const ALL: [PolicyLayer; 7] = [
        PolicyLayer::Organization,
        PolicyLayer::Environment,
        PolicyLayer::Application,
        PolicyLayer::Jvm,
        PolicyLayer::DiagnosticType,
        PolicyLayer::User,
        PolicyLayer::Session,
    ];

    /// 规范标签（§5.1 逐项）。
    pub const fn label(self) -> &'static str {
        match self {
            PolicyLayer::Organization => "ORGANIZATION_POLICY",
            PolicyLayer::Environment => "ENVIRONMENT_POLICY",
            PolicyLayer::Application => "APPLICATION_POLICY",
            PolicyLayer::Jvm => "JVM_POLICY",
            PolicyLayer::DiagnosticType => "DIAGNOSTIC_TYPE_POLICY",
            PolicyLayer::User => "USER_POLICY",
            PolicyLayer::Session => "SESSION_POLICY",
        }
    }

    /// 层级序位（0 为最高）。
    pub const fn rank(self) -> u8 {
        match self {
            PolicyLayer::Organization => 0,
            PolicyLayer::Environment => 1,
            PolicyLayer::Application => 2,
            PolicyLayer::Jvm => 3,
            PolicyLayer::DiagnosticType => 4,
            PolicyLayer::User => 5,
            PolicyLayer::Session => 6,
        }
    }
}

/// §5.5 的策略匹配结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MatchResult {
    /// 命中的层级（由高到低）
    Matched(Vec<PolicyLayer>),
    /// 没有任何策略覆盖该请求
    NoMatch,
}

/// 一次决策必须记录的五字段（JPA-05-007 §5.5）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyProvenance {
    /// 1. 策略 ID
    pub policy_id: String,
    /// 2. 策略版本
    pub policy_version: String,
    /// 3. 策略匹配结果
    pub match_result: MatchResult,
    /// 4. 风险评估版本
    pub risk_assessment_version: String,
    /// 5. 授权规则版本
    pub authorization_rule_version: String,
}

impl PolicyProvenance {
    /// 未走分层引擎时的占位记录（`DefaultPolicy` 兜底判定）。
    /// 用占位而不是 `Option`，是为了让「五字段必在」成为审计 schema 的硬约束——
    /// 否则策略升级后老记录会静默缺字段，事后无法还原当时按哪一版放行。
    pub fn unattributed() -> Self {
        Self {
            policy_id: "jpa.default".to_string(),
            policy_version: "0.0.0".to_string(),
            match_result: MatchResult::NoMatch,
            risk_assessment_version: "none".to_string(),
            authorization_rule_version: "none".to_string(),
        }
    }
}

/// 策略作用域（§5.3 `Scope`）。`None` 表示该维度不限定。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PolicyScope {
    /// 所属层级
    pub layer: PolicyLayer,
    /// 限定应用标识
    pub application: Option<String>,
    /// 限定 JVM 实例标识
    pub jvm_instance: Option<String>,
    /// 限定诊断类型（能力标签）
    pub diagnostic_type: Option<String>,
}

impl PolicyScope {
    /// 构造某层级的通用作用域。
    pub fn for_layer(layer: PolicyLayer) -> Self {
        Self {
            layer,
            ..Default::default()
        }
    }

    /// 作用域是否覆盖本次请求。限定维度越具体，匹配越严格。
    pub fn matches(&self, request: &PolicyRequest) -> bool {
        if let Some(app) = &self.application {
            if request.application.as_deref() != Some(app.as_str()) {
                return false;
            }
        }
        if let Some(jvm) = &self.jvm_instance {
            if request.jvm_instance.as_deref() != Some(jvm.as_str()) {
                return false;
            }
        }
        if let Some(kind) = &self.diagnostic_type {
            if kind != request.capability.label() {
                return false;
            }
        }
        true
    }
}

/// 资源限制（§5.3 `Resource Limits`）。`None` 表示本层不设限。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ResourceLimits {
    /// CPU 占用上限（百分比）
    pub max_cpu_percent: Option<u8>,
    /// 内存上限（MiB）
    pub max_memory_mb: Option<u64>,
    /// 单次采集输出字节上限
    pub max_output_bytes: Option<u64>,
}

impl ResourceLimits {
    /// 取两层的更严格集合（逐字段取较小值，`None` 视为不设限）。
    pub fn stricter(self, other: Self) -> Self {
        Self {
            max_cpu_percent: min_opt(self.max_cpu_percent, other.max_cpu_percent),
            max_memory_mb: min_opt(self.max_memory_mb, other.max_memory_mb),
            max_output_bytes: min_opt(self.max_output_bytes, other.max_output_bytes),
        }
    }
}

/// 时长限制（§5.3 `Duration Limits`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DurationLimits {
    /// 任务最长运行秒数
    pub max_duration_secs: Option<u64>,
    /// 单次采样窗口上限秒数
    pub max_sampling_window_secs: Option<u64>,
}

impl DurationLimits {
    /// 取更严格集合。
    pub fn stricter(self, other: Self) -> Self {
        Self {
            max_duration_secs: min_opt(self.max_duration_secs, other.max_duration_secs),
            max_sampling_window_secs: min_opt(
                self.max_sampling_window_secs,
                other.max_sampling_window_secs,
            ),
        }
    }
}

/// 并发限制（§5.3 `Concurrency Limits`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ConcurrencyLimits {
    /// 同时运行的诊断任务上限
    pub max_concurrent_tasks: Option<u64>,
    /// 同一 JVM 上的并发诊断上限
    pub max_per_jvm: Option<u64>,
}

impl ConcurrencyLimits {
    /// 取更严格集合。
    pub fn stricter(self, other: Self) -> Self {
        Self {
            max_concurrent_tasks: min_opt(self.max_concurrent_tasks, other.max_concurrent_tasks),
            max_per_jvm: min_opt(self.max_per_jvm, other.max_per_jvm),
        }
    }
}

/// 数据保护规则（§5.3 `Data Protection Rules`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataProtectionRules {
    /// 最小数据采集（§5.4 第三条）
    pub minimal_collection: bool,
    /// 必须脱敏凭证与用户路径
    pub redact_values: bool,
    /// 数据分级标签（进入审计 §6.1 `Data Classification`）
    pub classification: String,
}

impl Default for DataProtectionRules {
    fn default() -> Self {
        Self {
            minimal_collection: true,
            redact_values: true,
            classification: "INTERNAL".to_string(),
        }
    }
}

/// 授权规则（§5.3 `Authorization Rules`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthorizationRules {
    /// 最小权限：未显式授予即拒绝（§5.4 第二条）
    pub require_grant: bool,
    /// 禁止未注册执行器（§5.4 第五条）
    pub forbid_unregistered_executor: bool,
    /// 禁止任意 Agent 加载（§5.4 第六条）
    pub forbid_arbitrary_agent_load: bool,
    /// 禁止任意字节码修改（§5.4 第七条）
    pub forbid_arbitrary_bytecode_modification: bool,
    /// 要求与目标进程同用户（§6.5 最小权限）
    pub require_same_user: bool,
    /// 达到该风险等级即需要显式授权（§4.4）
    pub authorization_from: RiskLevel,
}

impl Default for AuthorizationRules {
    fn default() -> Self {
        Self {
            require_grant: true,
            forbid_unregistered_executor: true,
            forbid_arbitrary_agent_load: true,
            forbid_arbitrary_bytecode_modification: true,
            require_same_user: true,
            authorization_from: RiskLevel::R3,
        }
    }
}

/// 审批规则（§5.3 `Approval Rules`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRules {
    /// 需要审批的能力标签集合
    pub required_for: Vec<String>,
    /// 是否要求双人审批（§3.5 核心生产可配置）
    pub two_person: bool,
    /// 审批令牌有效期秒数
    pub ttl_secs: u64,
    /// 在线 Heap Dump 是否受限（§5.4 第八条：默认限制）
    pub restrict_online_heap_dump: bool,
}

impl Default for ApprovalRules {
    fn default() -> Self {
        Self {
            required_for: Capability::ALL
                .iter()
                .filter(|c| c.requires_approval())
                .map(|c| c.label().to_string())
                .collect(),
            two_person: false,
            ttl_secs: 600,
            restrict_online_heap_dump: true,
        }
    }
}

/// 熔断规则（§5.3 `Circuit Breaker Rules`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CircuitBreakerRules {
    /// 是否启用熔断
    pub enabled: bool,
    /// 目标 CPU 超此百分比即熔断
    pub cpu_percent: Option<u8>,
    /// STW 暂停超此毫秒即熔断
    pub pause_millis: Option<u64>,
}

impl Default for CircuitBreakerRules {
    fn default() -> Self {
        Self {
            enabled: true,
            cpu_percent: Some(80),
            pause_millis: Some(200),
        }
    }
}

/// 紧急停止规则（§5.3 `Emergency Stop Rules`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmergencyStopRules {
    /// 是否允许紧急停止
    pub enabled: bool,
    /// 停止必须在多少秒内生效
    pub deadline_secs: u64,
    /// 审计不可用时是否仍允许停止（JPA-05-008 §16.4：安全保护动作不得被审计阻断）
    pub allowed_without_audit: bool,
}

impl Default for EmergencyStopRules {
    fn default() -> Self {
        Self {
            enabled: true,
            deadline_secs: 5,
            allowed_without_audit: true,
        }
    }
}

/// 生效期（§5.3 `Effective Period`）。两端均为 `None` 表示长期有效。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EffectivePeriod {
    /// 起始毫秒时间戳（含）
    pub from_millis: Option<i64>,
    /// 结束毫秒时间戳（含）
    pub to_millis: Option<i64>,
}

impl EffectivePeriod {
    /// 长期有效。
    pub const ALWAYS: Self = Self {
        from_millis: None,
        to_millis: None,
    };

    /// 在指定时刻是否生效。读不到系统时钟时按「不生效」处理——过期策略不能被
    /// 时钟故障悄悄放行。
    pub fn is_active_at(self, now: &Timestamp) -> bool {
        match now.unix_millis() {
            Some(millis) => {
                self.from_millis.is_none_or(|from| millis >= from)
                    && self.to_millis.is_none_or(|to| millis <= to)
            }
            None => false,
        }
    }
}

/// 一条生产安全策略（JPA-05-007 §5.3 全 16 字段）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProductionSecurityPolicy {
    /// 1. Policy ID
    pub policy_id: String,
    /// 2. Policy Version
    pub policy_version: String,
    /// 3. Scope
    pub scope: PolicyScope,
    /// 4. Environment Level
    pub environment_level: EnvironmentLevel,
    /// 5. Allowed Operations
    pub allowed_operations: Vec<String>,
    /// 6. Denied Operations
    pub denied_operations: Vec<String>,
    /// 7. Risk Threshold
    pub risk_threshold: RiskLevel,
    /// 8. Resource Limits
    pub resource_limits: ResourceLimits,
    /// 9. Duration Limits
    pub duration_limits: DurationLimits,
    /// 10. Concurrency Limits
    pub concurrency_limits: ConcurrencyLimits,
    /// 11. Data Protection Rules
    pub data_protection: DataProtectionRules,
    /// 12. Authorization Rules
    pub authorization: AuthorizationRules,
    /// 13. Approval Rules
    pub approval: ApprovalRules,
    /// 14. Circuit Breaker Rules
    pub circuit_breaker: CircuitBreakerRules,
    /// 15. Emergency Stop Rules
    pub emergency_stop: EmergencyStopRules,
    /// 16. Effective Period
    pub effective: EffectivePeriod,
}

impl ProductionSecurityPolicy {
    /// 构造一条策略，未指定的规则取各子结构的保守默认值。
    pub fn new(policy_id: impl Into<String>, layer: PolicyLayer) -> Self {
        Self {
            policy_id: policy_id.into(),
            policy_version: "1.0.0".to_string(),
            scope: PolicyScope::for_layer(layer),
            environment_level: EnvironmentLevel::CriticalProduction,
            allowed_operations: Vec::new(),
            denied_operations: Vec::new(),
            risk_threshold: RiskLevel::R1,
            resource_limits: ResourceLimits::default(),
            duration_limits: DurationLimits::default(),
            concurrency_limits: ConcurrencyLimits::default(),
            data_protection: DataProtectionRules::default(),
            authorization: AuthorizationRules::default(),
            approval: ApprovalRules::default(),
            circuit_breaker: CircuitBreakerRules::default(),
            emergency_stop: EmergencyStopRules::default(),
            effective: EffectivePeriod::ALWAYS,
        }
    }

    /// §5.4 的十一条组织级默认策略。逐条落进 §5.3 的字段，而不是另设一套开关——
    /// 否则「默认值」与真实判定会各说各话。
    pub fn organization_default() -> Self {
        let mut policy = Self::new("jpa.organization.default", PolicyLayer::Organization);
        // 组织级默认对所有环境生效（`environment_level` 是该策略生效的环境下限）。
        policy.environment_level = EnvironmentLevel::Development;
        // 只读优先：默认只放行 R0/R1 的只读能力，其余靠 `risk_threshold` 卡住。
        policy.allowed_operations = [
            Capability::ReadOfflineFile,
            Capability::ListJvmProcesses,
            Capability::ReadJvmProperties,
        ]
        .iter()
        .map(|c| c.label().to_string())
        .collect();
        // 默认禁止无限制方法追踪 / 无限制事件采集 / 无预算任务：用上限表达。
        policy.duration_limits = DurationLimits {
            max_duration_secs: Some(300),
            max_sampling_window_secs: Some(60),
        };
        policy.resource_limits = ResourceLimits {
            max_cpu_percent: Some(25),
            max_memory_mb: Some(512),
            max_output_bytes: Some(512 * 1024 * 1024),
        };
        policy.concurrency_limits = ConcurrencyLimits {
            max_concurrent_tasks: Some(2),
            max_per_jvm: Some(1),
        };
        policy
    }

    /// 本层是否参与该请求：作用域匹配 + 未过期 + 请求环境不低于本策略的环境下限。
    /// 环境未知时仍让策略参与，按最严处理（§3.4 不得默认当作开发环境）。
    pub fn covers(&self, request: &PolicyRequest, now: &Timestamp) -> bool {
        if !self.scope.matches(request) || !self.effective.is_active_at(now) {
            return false;
        }
        match request.environment_level {
            None => true,
            Some(level) => level.rank() >= self.environment_level.rank(),
        }
    }

    /// 本层允许某能力吗（`Denied` 优先于 `Allowed`）。
    pub fn permits(&self, capability: Capability) -> Option<bool> {
        let label = capability.label();
        if self.denied_operations.iter().any(|d| d == label) {
            return Some(false);
        }
        if self.allowed_operations.iter().any(|a| a == label) {
            return Some(true);
        }
        None
    }

    /// §5.4 十一条默认原则的**派生视图**：每条都从上面的字段真值算出来，
    /// 因此测试断言的是实现，不是文案。
    pub fn posture(&self) -> SecurityPosture {
        let unbounded_tracing = self
            .denied_operations
            .iter()
            .any(|d| d == Capability::DynamicMethodTrace.label())
            || self.duration_limits.max_duration_secs.is_some();
        SecurityPosture {
            readonly_first: self.risk_threshold.rank() <= RiskLevel::R1.rank()
                && self.allowed_operations.iter().all(|label| {
                    Capability::parse(label)
                        .is_none_or(|cap| RiskLevel::base_for(cap).rank() <= RiskLevel::R1.rank())
                }),
            least_privilege: self.authorization.require_grant,
            minimal_collection: self.data_protection.minimal_collection,
            minimal_resource: self.resource_limits.max_cpu_percent.is_some()
                || self.resource_limits.max_memory_mb.is_some(),
            forbid_unregistered_executor: self.authorization.forbid_unregistered_executor,
            forbid_arbitrary_agent_load: self.authorization.forbid_arbitrary_agent_load,
            forbid_arbitrary_bytecode_modification: self
                .authorization
                .forbid_arbitrary_bytecode_modification,
            restrict_online_heap_dump: self.approval.restrict_online_heap_dump
                || self
                    .denied_operations
                    .iter()
                    .any(|d| d == Capability::HeapDump.label()),
            forbid_unbounded_method_tracing: unbounded_tracing,
            forbid_unbounded_event_collection: self.resource_limits.max_output_bytes.is_some(),
            forbid_unbudgeted_task: self.duration_limits.max_duration_secs.is_some(),
        }
    }
}

/// §5.4 十一条默认策略的逐条断言视图。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SecurityPosture {
    /// 只读优先
    pub readonly_first: bool,
    /// 最小权限
    pub least_privilege: bool,
    /// 最小数据采集
    pub minimal_collection: bool,
    /// 最小资源占用
    pub minimal_resource: bool,
    /// 默认禁止未注册执行器
    pub forbid_unregistered_executor: bool,
    /// 默认禁止任意 Agent 加载
    pub forbid_arbitrary_agent_load: bool,
    /// 默认禁止任意字节码修改
    pub forbid_arbitrary_bytecode_modification: bool,
    /// 默认限制在线 Heap Dump
    pub restrict_online_heap_dump: bool,
    /// 默认禁止无限制方法追踪
    pub forbid_unbounded_method_tracing: bool,
    /// 默认禁止无限制事件采集
    pub forbid_unbounded_event_collection: bool,
    /// 默认禁止无预算任务
    pub forbid_unbudgeted_task: bool,
}

impl SecurityPosture {
    /// 十一条原则的名称与取值，用于自检输出与测试逐条断言。
    pub fn entries(&self) -> [(&'static str, bool); 11] {
        [
            ("只读优先", self.readonly_first),
            ("最小权限", self.least_privilege),
            ("最小数据采集", self.minimal_collection),
            ("最小资源占用", self.minimal_resource),
            ("默认禁止未注册执行器", self.forbid_unregistered_executor),
            ("默认禁止任意 Agent 加载", self.forbid_arbitrary_agent_load),
            (
                "默认禁止任意字节码修改",
                self.forbid_arbitrary_bytecode_modification,
            ),
            ("默认限制在线 Heap Dump", self.restrict_online_heap_dump),
            (
                "默认禁止无限制方法追踪",
                self.forbid_unbounded_method_tracing,
            ),
            (
                "默认禁止无限制事件采集",
                self.forbid_unbounded_event_collection,
            ),
            ("默认禁止无预算任务", self.forbid_unbudgeted_task),
        ]
    }
}

/// 请求方申报的运行参数（§5.4「默认禁止无预算任务」的判据）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RequestLimits {
    /// 期望运行秒数
    pub duration_secs: Option<u64>,
    /// 期望并发数
    pub concurrency: Option<u64>,
    /// 期望输出字节
    pub output_bytes: Option<u64>,
}

/// 单个层对一次请求的表态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// 允许
    Allow,
    /// 禁止，附带原因
    Deny(String),
    /// 本层未表态（作用域不匹配或未配置该能力）
    Abstain,
}

impl Verdict {
    /// 是否禁止。
    pub fn is_deny(&self) -> bool {
        matches!(self, Verdict::Deny(_))
    }
}

/// 一层的评价记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerOpinion {
    /// 层级
    pub layer: PolicyLayer,
    /// 策略标识
    pub policy_id: String,
    /// 表态
    pub verdict: Verdict,
}

/// 合并后的有效限制。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MergedLimits {
    /// 允许的最高风险
    pub max_risk: Option<RiskLevel>,
    /// 资源上限
    pub resources: ResourceLimits,
    /// 时长上限
    pub duration: DurationLimits,
    /// 并发上限
    pub concurrency: ConcurrencyLimits,
}

/// §4.6 风险评估结果（保留可追溯所需的要素）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RiskAssessment {
    /// 目标环境等级
    pub environment: EnvironmentLevel,
    /// 操作类型
    pub operation: Capability,
    /// 基础风险
    pub base_risk: RiskLevel,
    /// 环境修正量（等级序位差）
    pub environment_modifier: u8,
    /// 无预算/超预算修正量
    pub resource_modifier: u8,
    /// 最终风险
    pub effective_risk: RiskLevel,
    /// 是否需要显式授权
    pub required_authorization: bool,
    /// 是否需要审批
    pub required_approval: bool,
    /// 附加限制说明
    pub restrictions: Vec<String>,
}

impl RiskAssessment {
    /// 按 §4.2/§4.3 基线 + §4.1 的环境与资源因素评估一次请求。
    #[must_use]
    pub fn assess(request: &PolicyRequest, limits: &MergedLimits) -> Self {
        let environment = request.effective_environment();
        let base = RiskLevel::base_for(request.capability);
        // 生产/核心生产把风险上推一级/两级：同一操作在产线的影响面更大（§4.1）。
        // 仅对触及目标 JVM 的能力生效（§4.2 的 R0 定义就是「仅分析已有数据」），
        // 离线分析不因「环境未知」被凭空抬级。
        let environment_modifier = if request.capability.touches_target_jvm() {
            environment.rank().saturating_sub(2)
        } else {
            0
        };
        let resource_modifier = if request.budgeted() { 0 } else { 1 };
        let effective_risk = bump(base, environment_modifier + resource_modifier);
        let mut restrictions = Vec::new();
        if let Some(max) = limits.max_risk {
            restrictions.push(format!("风险上限 {}", max.label()));
        }
        if let Some(secs) = limits.duration.max_duration_secs {
            restrictions.push(format!("时长上限 {secs}s"));
        }
        if let Some(cpu) = limits.resources.max_cpu_percent {
            restrictions.push(format!("CPU 上限 {cpu}%"));
        }
        Self {
            environment,
            operation: request.capability,
            base_risk: base,
            environment_modifier,
            resource_modifier,
            effective_risk,
            required_authorization: effective_risk.rank() >= RiskLevel::R3.rank(),
            required_approval: request.capability.requires_approval()
                || effective_risk == RiskLevel::R4,
            restrictions,
        }
    }
}

/// 一次完整求值的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evaluation {
    /// 最终判定
    pub decision: Decision,
    /// 逐层表态（按层级由高到低）
    pub opinions: Vec<LayerOpinion>,
    /// 合并后的限制
    pub limits: MergedLimits,
    /// 风险评估
    pub assessment: RiskAssessment,
}

/// 七层策略求值引擎。
#[derive(Debug, Clone)]
pub struct LayeredPolicyEngine {
    policies: Vec<ProductionSecurityPolicy>,
    risk_assessment_version: String,
    authorization_rule_version: String,
}

impl Default for LayeredPolicyEngine {
    fn default() -> Self {
        Self::with_defaults()
    }
}

impl LayeredPolicyEngine {
    /// 以给定策略集构造。
    pub fn new(policies: Vec<ProductionSecurityPolicy>) -> Self {
        Self {
            policies,
            risk_assessment_version: "risk-2026.11".to_string(),
            authorization_rule_version: "authz-2026.11".to_string(),
        }
    }

    /// 只带 §5.4 组织级默认策略的引擎。
    pub fn with_defaults() -> Self {
        Self::new(vec![ProductionSecurityPolicy::organization_default()])
    }

    /// 追加一条策略。
    pub fn push(&mut self, policy: ProductionSecurityPolicy) -> &mut Self {
        self.policies.push(policy);
        self
    }

    /// 当前策略集。
    pub fn policies(&self) -> &[ProductionSecurityPolicy] {
        &self.policies
    }

    /// §5.1 + §5.2 求值：任何层级的禁止都生效，数值限制取最严，
    /// 低层级的允许不能覆盖高层级的禁止。
    pub fn evaluate(&self, request: &PolicyRequest, now: &Timestamp) -> Evaluation {
        let mut opinions = Vec::new();
        let mut merged = MergedLimits::default();
        let mut matched: Vec<&ProductionSecurityPolicy> = Vec::new();
        for policy in self.policies.iter().filter(|p| p.covers(request, now)) {
            matched.push(policy);
        }
        // 层级由高到低遍历，保证先命中的禁止来自最高层级。
        matched.sort_by_key(|p| p.scope.layer.rank());
        for policy in &matched {
            // 风险上限取更严的一侧（数值越低越严）。
            merged.max_risk = Some(match merged.max_risk {
                None => policy.risk_threshold,
                Some(current) => lower_risk(current, policy.risk_threshold),
            });
            merged.resources = merged.resources.stricter(policy.resource_limits);
            merged.duration = merged.duration.stricter(policy.duration_limits);
            merged.concurrency = merged.concurrency.stricter(policy.concurrency_limits);
            let verdict = self.opinion_of(policy, request);
            opinions.push(LayerOpinion {
                layer: policy.scope.layer,
                policy_id: policy.policy_id.clone(),
                verdict,
            });
        }
        let assessment = RiskAssessment::assess(request, &merged);
        let provenance = self.provenance(&matched, &opinions);
        let decision = self.settle(
            request,
            &assessment,
            &merged,
            &matched,
            &opinions,
            provenance,
        );
        Evaluation {
            decision,
            opinions,
            limits: merged,
            assessment,
        }
    }

    /// 单层表态。
    fn opinion_of(&self, policy: &ProductionSecurityPolicy, request: &PolicyRequest) -> Verdict {
        if let Some(allowed) = policy.permits(request.capability) {
            if !allowed {
                return Verdict::Deny(format!(
                    "{} 被 {} 层策略 {} 禁止",
                    request.capability.label(),
                    policy.scope.layer.label(),
                    policy.policy_id
                ));
            }
        }
        if !request.budgeted() {
            return Verdict::Deny("无预算任务被默认策略禁止（JPA-05-007 §5.4）".to_string());
        }
        Verdict::Allow
    }

    /// 汇总出最终判定。
    fn settle(
        &self,
        request: &PolicyRequest,
        assessment: &RiskAssessment,
        merged: &MergedLimits,
        matched: &[&ProductionSecurityPolicy],
        opinions: &[LayerOpinion],
        provenance: crate::PolicyProvenance,
    ) -> Decision {
        let deny = |reason: String, code: ExitCode| Decision::Denied {
            reason,
            code,
            kind: ErrorKind::PermissionDenied,
            provenance: provenance.clone(),
        };
        // 1) 任何层级的禁止都生效（§5.2：允许规则不得覆盖更高层级的禁止规则）。
        if let Some(opinion) = opinions.iter().find(|o| o.verdict.is_deny()) {
            let Verdict::Deny(reason) = &opinion.verdict else {
                unreachable!("上面已按 is_deny 过滤");
            };
            return deny(reason.clone(), ExitCode::PolicyDenied);
        }
        // 2) 环境未知不得当成开发环境（§3.4）。
        if request.environment_level.is_none() && assessment.operation.touches_target_jvm() {
            return deny(
                "目标环境无法确认，禁止自动执行在线诊断（JPA-05-007 §3.4）".to_string(),
                ExitCode::PolicyDenied,
            );
        }
        // 3) 风险上限。
        if let Some(max) = merged.max_risk {
            if assessment.effective_risk.rank() > max.rank() {
                return deny(
                    format!(
                        "有效风险 {} 超过策略允许的 {}",
                        assessment.effective_risk.label(),
                        max.label()
                    ),
                    ExitCode::PolicyDenied,
                );
            }
        }
        // 4) 授权：需要显式授权的风险等级 + 跨用户。只让参与求值的策略说话，
        // 过期/不适用环境的策略不得继续施加约束。
        for policy in matched.iter().filter(|p| p.authorization.require_same_user) {
            if !request.environment.same_user_as_target && !request.environment.elevated {
                return deny(
                    format!(
                        "{} 要求与目标进程同用户（{} 层 {}）",
                        request.capability.label(),
                        policy.scope.layer.label(),
                        policy.policy_id
                    ),
                    ExitCode::PermissionDenied,
                );
            }
        }
        if assessment.required_authorization {
            for policy in matched.iter().filter(|p| p.authorization.require_grant) {
                if !policy.permits(request.capability).unwrap_or(false) {
                    return deny(
                        format!(
                            "{} 需要显式授权，{} 层策略未授予",
                            request.capability.label(),
                            policy.scope.layer.label()
                        ),
                        ExitCode::PermissionDenied,
                    );
                }
            }
        }
        // 5) 审批（含双人）。
        let needs_approval = matched.iter().any(|p| {
            p.approval
                .required_for
                .iter()
                .any(|label| *label == request.capability.label())
        });
        if needs_approval {
            let required = usize::from(matched.iter().any(|p| p.approval.two_person)).max(1);
            if (request.approvals as usize) < required || !request.approval_granted {
                let reason = if required > 1 {
                    format!(
                        "{} 需要 {required} 人审批，当前 {} 份",
                        request.capability.label(),
                        request.approvals
                    )
                } else {
                    format!("{} 需要显式审批", request.capability.label())
                };
                return deny(reason, ExitCode::ApprovalRequired);
            }
        }
        // 6) 运行参数不得超过合并后的最严限制。
        if let Some(limits) = &request.requested {
            if let (Some(want), Some(cap)) =
                (limits.duration_secs, merged.duration.max_duration_secs)
            {
                if want > cap {
                    return deny(
                        format!("请求时长 {want}s 超过策略上限 {cap}s"),
                        ExitCode::PolicyDenied,
                    );
                }
            }
            if let (Some(want), Some(cap)) =
                (limits.concurrency, merged.concurrency.max_concurrent_tasks)
            {
                if want > cap {
                    return deny(
                        format!("请求并发 {want} 超过策略上限 {cap}"),
                        ExitCode::PolicyDenied,
                    );
                }
            }
            if let (Some(want), Some(cap)) =
                (limits.output_bytes, merged.resources.max_output_bytes)
            {
                if want > cap {
                    return deny(
                        format!("请求输出 {want} 字节超过策略上限 {cap}"),
                        ExitCode::PolicyDenied,
                    );
                }
            }
        }
        let summary = if opinions.is_empty() {
            "无策略匹配，按默认拒绝的例外放行只读能力".to_string()
        } else {
            format!(
                "{} 层允许（风险评估 {}）",
                opinions
                    .iter()
                    .map(|o| o.layer.label())
                    .collect::<Vec<_>>()
                    .join("+"),
                assessment.effective_risk.label()
            )
        };
        Decision::Allowed {
            reason: summary,
            provenance,
        }
    }

    /// §5.5 五字段决策记录。
    fn provenance(
        &self,
        matched: &[&ProductionSecurityPolicy],
        opinions: &[LayerOpinion],
    ) -> crate::PolicyProvenance {
        let (policy_id, policy_version) = match matched.first() {
            Some(policy) => (policy.policy_id.clone(), policy.policy_version.clone()),
            None => ("jpa.none".to_string(), "0.0.0".to_string()),
        };
        crate::PolicyProvenance {
            policy_id,
            policy_version,
            match_result: if matched.is_empty() {
                crate::MatchResult::NoMatch
            } else {
                crate::MatchResult::Matched(opinions.iter().map(|o| o.layer).collect::<Vec<_>>())
            },
            risk_assessment_version: self.risk_assessment_version.clone(),
            authorization_rule_version: self.authorization_rule_version.clone(),
        }
    }
}

impl Policy for LayeredPolicyEngine {
    fn decide(&self, request: &PolicyRequest) -> Decision {
        self.evaluate(request, &Timestamp::now()).decision
    }

    fn name(&self) -> &str {
        "layered"
    }
}

/// §5.5 末段：策略变更后对**运行中任务**的重评估结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reevaluation {
    /// 新策略不更严，行为不变（「策略变更不应静默改变已经执行中的任务行为」）
    Keep,
    /// 降级：收窄采集范围
    Degrade(String),
    /// 暂停：等待人工或自动恢复
    Pause,
    /// 停止：能力已被禁止，附带触发停止的策略理由
    Stop(String),
}

/// 运行中任务的策略快照（准入时记录，重评估时对照）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningPolicy {
    /// 准入时的请求
    pub request: PolicyRequest,
    /// 准入时刻生效的限制
    pub granted: MergedLimits,
    /// 准入时的策略版本
    pub policy_version: String,
}

/// 新策略更严时按严格程度选降级/暂停/停止；不得因为「已经跑起来了」就放任。
pub fn reevaluate(
    running: &RunningPolicy,
    engine: &LayeredPolicyEngine,
    now: &Timestamp,
) -> Reevaluation {
    let evaluation = engine.evaluate(&running.request, now);
    if evaluation.decision.is_allowed() {
        let narrowed = running
            .granted
            .duration
            .stricter(evaluation.limits.duration);
        let tightened = running
            .granted
            .concurrency
            .stricter(evaluation.limits.concurrency);
        if tightened.max_concurrent_tasks != running.granted.concurrency.max_concurrent_tasks {
            return Reevaluation::Pause;
        }
        if narrowed.max_duration_secs != running.granted.duration.max_duration_secs
            || tightened.max_per_jvm != running.granted.concurrency.max_per_jvm
        {
            return Reevaluation::Degrade(format!(
                "新策略收窄运行限制：时长 {:?}",
                narrowed.max_duration_secs
            ));
        }
        return Reevaluation::Keep;
    }
    // 被禁止的能力必须停止；仅预算超限可以暂停。
    match &evaluation.decision {
        Decision::Denied { code, reason, .. } if *code == ExitCode::ApprovalRequired => {
            Reevaluation::Degrade(format!("审批条件变化，需重新取得审批：{reason}"))
        }
        Decision::Denied { reason, .. } => Reevaluation::Stop(reason.clone()),
        _ => Reevaluation::Keep,
    }
}

/// 逐字段取较小值（`None` 表示不设限，因此只要有值就以有值者为准）。
fn min_opt<T: Ord>(a: Option<T>, b: Option<T>) -> Option<T> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (x, y) => x.or(y),
    }
}

/// 风险上限取更严的一侧（数值更低）。
fn lower_risk(a: RiskLevel, b: RiskLevel) -> RiskLevel {
    if a.rank() <= b.rank() {
        a
    } else {
        b
    }
}

/// 把等级序位上推，上限 R4。
fn bump(base: RiskLevel, modifier: u8) -> RiskLevel {
    let rank = (base.rank() + modifier).min(RiskLevel::R4.rank());
    RiskLevel::ALL[usize::from(rank)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EnvironmentProfile;

    fn request(capability: Capability) -> PolicyRequest {
        PolicyRequest {
            capability,
            target: "pid=4321".to_string(),
            environment: EnvironmentProfile {
                same_user_as_target: true,
                ..Default::default()
            },
            approval_granted: true,
            approvals: 1,
            environment_level: Some(EnvironmentLevel::Development),
            application: Some("orders".to_string()),
            jvm_instance: Some("jvm-a".to_string()),
            requested: Some(RequestLimits {
                duration_secs: Some(30),
                concurrency: Some(1),
                output_bytes: Some(1024),
            }),
        }
    }

    fn policy(layer: PolicyLayer, capability: Capability, allow: bool) -> ProductionSecurityPolicy {
        let mut p = ProductionSecurityPolicy::new(format!("p-{layer:?}"), layer);
        p.risk_threshold = RiskLevel::R4;
        // 测试里的策略都应对开发环境生效，否则 `covers` 恒假、冲突矩阵空跑。
        p.environment_level = EnvironmentLevel::Development;
        p.authorization.require_grant = false;
        p.approval = ApprovalRules {
            required_for: Vec::new(),
            ..Default::default()
        };
        if allow {
            p.allowed_operations = vec![capability.label().to_string()];
        } else {
            p.denied_operations = vec![capability.label().to_string()];
        }
        p
    }

    #[test]
    fn seven_layers_and_five_environment_levels_are_named_per_spec() {
        let layers: Vec<&str> = PolicyLayer::ALL.iter().map(|l| l.label()).collect();
        assert_eq!(
            layers,
            [
                "ORGANIZATION_POLICY",
                "ENVIRONMENT_POLICY",
                "APPLICATION_POLICY",
                "JVM_POLICY",
                "DIAGNOSTIC_TYPE_POLICY",
                "USER_POLICY",
                "SESSION_POLICY"
            ]
        );
        let ranks: Vec<u8> = PolicyLayer::ALL.iter().map(|l| l.rank()).collect();
        assert_eq!(ranks, (0..7).collect::<Vec<u8>>(), "层级序位必须严格递增");
        let envs: Vec<&str> = EnvironmentLevel::ALL.iter().map(|e| e.label()).collect();
        assert_eq!(
            envs,
            [
                "DEVELOPMENT",
                "TEST",
                "STAGING",
                "PRODUCTION",
                "CRITICAL_PRODUCTION"
            ]
        );
        assert_eq!(RiskLevel::ALL.len(), 5);
        assert_eq!(RiskLevel::R4.label(), "R4");
    }

    #[test]
    fn every_layer_pair_resolves_to_the_stricter_side() {
        // §5.2 冲突取更严格：C(7,2)=21 个层级对× {高层禁止、低层允许, 高层允许、
        // 低层禁止, 两侧都允许} = 63 组。**两侧中任一侧禁止都必须判禁**，
        // 而两侧都允许时必须放行（否则「取更严」退化成了「默认拒绝」）。
        let cap = Capability::StartJfrRecording;
        let mut cases = 0usize;
        for high in PolicyLayer::ALL {
            for low in PolicyLayer::ALL {
                if high.rank() >= low.rank() {
                    continue;
                }
                for (deny_high, deny_low) in [(true, false), (false, true), (false, false)] {
                    let mut engine = LayeredPolicyEngine::new(Vec::new());
                    engine.push(policy(high, cap, !deny_high));
                    engine.push(policy(low, cap, !deny_low));
                    let decision = engine.decide(&request(cap));
                    let denied = high.label().to_string();
                    let lower = low.label().to_string();
                    if deny_high || deny_low {
                        assert!(
                            !decision.is_allowed(),
                            "{denied} deny={deny_high} / {lower} deny={deny_low} 必须仍判禁：{}",
                            decision.reason()
                        );
                        // 拒绝原因必须指名禁止的那一层，否则无法解释是谁卡的。
                        let blaming = if deny_high { &denied } else { &lower };
                        assert!(
                            decision.reason().contains(blaming),
                            "拒绝原因未指出禁止层级 {blaming}：{}",
                            decision.reason()
                        );
                    } else {
                        assert!(
                            decision.is_allowed(),
                            "两侧都允许却被拒：{}",
                            decision.reason()
                        );
                    }
                    cases += 1;
                }
            }
        }
        assert_eq!(cases, 21 * 3, "必须覆盖全部 C(7,2) 层级对 × 三种情形");
    }

    #[test]
    fn specification_example_organization_allows_but_application_denies() {
        // §5.2 原文示例：组织允许 CPU Profile，应用禁止 → 最终禁止。
        let mut engine = LayeredPolicyEngine::new(Vec::new());
        engine.push(policy(
            PolicyLayer::Organization,
            Capability::StartJfrRecording,
            true,
        ));
        engine.push(policy(
            PolicyLayer::Application,
            Capability::StartJfrRecording,
            false,
        ));
        let decision = engine.decide(&request(Capability::StartJfrRecording));
        assert!(!decision.is_allowed());
        assert_eq!(
            decision.exit_code(),
            Some(ExitCode::PolicyDenied),
            "策略禁止必须是 9 而不是 7/8"
        );
    }

    #[test]
    fn numeric_limits_merge_to_the_strictest() {
        let mut loose = policy(PolicyLayer::Organization, Capability::ThreadDump, true);
        loose.duration_limits = DurationLimits {
            max_duration_secs: Some(300),
            max_sampling_window_secs: None,
        };
        loose.concurrency_limits = ConcurrencyLimits {
            max_concurrent_tasks: Some(4),
            max_per_jvm: Some(2),
        };
        let mut tight = policy(PolicyLayer::Environment, Capability::ThreadDump, true);
        tight.duration_limits = DurationLimits {
            max_duration_secs: Some(60),
            max_sampling_window_secs: None,
        };
        tight.concurrency_limits = ConcurrencyLimits {
            max_concurrent_tasks: Some(1),
            max_per_jvm: None,
        };
        let engine = LayeredPolicyEngine::new(vec![loose, tight]);
        let evaluation = engine.evaluate(&request(Capability::ThreadDump), &Timestamp::now());
        assert_eq!(evaluation.limits.duration.max_duration_secs, Some(60));
        assert_eq!(
            evaluation.limits.concurrency.max_concurrent_tasks,
            Some(1),
            "并发上限必须取两层里更严的那个"
        );
        // 超出合并上限的请求必须被拒。
        let mut over = request(Capability::ThreadDump);
        over.requested = Some(RequestLimits {
            duration_secs: Some(120),
            concurrency: Some(1),
            output_bytes: Some(1024),
        });
        let decision = engine.decide(&over);
        assert!(
            !decision.is_allowed(),
            "超时长请求竟然放行：{}",
            decision.reason()
        );
        assert!(decision.reason().contains("60s"), "{}", decision.reason());
    }

    #[test]
    fn organization_defaults_satisfy_all_eleven_principles() {
        let posture = ProductionSecurityPolicy::organization_default().posture();
        for (name, value) in posture.entries() {
            assert!(value, "§5.4 默认策略未满足：{name}");
        }
        assert_eq!(posture.entries().len(), 11);
    }

    #[test]
    fn posture_is_derived_not_decorated() {
        // 关掉字段后派生值必须跟着变，否则「逐条断言」是在读文案。
        let mut policy = ProductionSecurityPolicy::organization_default();
        policy.authorization.forbid_arbitrary_agent_load = false;
        policy.duration_limits.max_duration_secs = None;
        let posture = policy.posture();
        assert!(!posture.forbid_arbitrary_agent_load);
        assert!(
            !posture.forbid_unbudgeted_task,
            "去掉时长上限后仍报「禁止无预算任务」说明派生是假的"
        );
    }

    #[test]
    fn unknown_environment_is_not_treated_as_development() {
        // §3.4：环境无法确认时不得默认按开发环境处理。
        let mut engine = LayeredPolicyEngine::new(Vec::new());
        let mut p = policy(PolicyLayer::Organization, Capability::ThreadDump, true);
        p.authorization.require_same_user = false;
        engine.push(p);
        let mut req = request(Capability::ThreadDump);
        req.environment_level = None;
        let decision = engine.decide(&req);
        assert!(!decision.is_allowed(), "未知环境被放行了");
        assert!(decision.reason().contains("环境"), "{}", decision.reason());
        // 离线只读不受此限制
        let offline = PolicyRequest {
            capability: Capability::ReadOfflineFile,
            environment_level: None,
            ..request(Capability::ReadOfflineFile)
        };
        assert!(engine.decide(&offline).is_allowed());
    }

    #[test]
    fn session_risk_never_goes_down_below_its_highest_member() {
        // §4.5：组合诊断的整体风险不能取最低子任务风险。
        let risks = [
            RiskLevel::base_for(Capability::ReadJvmProperties),
            RiskLevel::base_for(Capability::StartJfrRecording),
            RiskLevel::base_for(Capability::HeapDump),
        ];
        let session = risks
            .into_iter()
            .reduce(|a, b| a.at_least(b))
            .expect("非空");
        assert_eq!(session, RiskLevel::R4, "含 Heap Dump 的会话必须至少 R4");
        assert!(session.rank() >= risks.iter().map(|r| r.rank()).min().unwrap());
    }

    #[test]
    fn decision_carries_the_five_policy_version_fields() {
        // §5.5：每个诊断任务必须记录五字段。
        let engine = LayeredPolicyEngine::with_defaults();
        let decision = engine.decide(&request(Capability::ReadOfflineFile));
        let provenance = decision.provenance();
        assert_eq!(provenance.policy_id, "jpa.organization.default");
        assert_eq!(provenance.policy_version, "1.0.0");
        assert_eq!(
            provenance.match_result,
            crate::MatchResult::Matched(vec![PolicyLayer::Organization])
        );
        assert!(!provenance.risk_assessment_version.is_empty());
        assert!(!provenance.authorization_rule_version.is_empty());
        let json = serde_json::to_string(provenance).expect("五字段必须可序列化进审计");
        for key in [
            "policy_id",
            "policy_version",
            "match_result",
            "risk_assessment_version",
            "authorization_rule_version",
        ] {
            assert!(json.contains(key), "缺 {key}: {json}");
        }
    }

    #[test]
    fn unbudgeted_task_is_denied_by_default() {
        let engine = LayeredPolicyEngine::with_defaults();
        let mut req = request(Capability::ListJvmProcesses);
        req.requested = None;
        let decision = engine.decide(&req);
        assert!(!decision.is_allowed(), "无预算任务必须被拒");
        assert!(
            decision.reason().contains("无预算"),
            "{}",
            decision.reason()
        );
    }

    #[test]
    fn expired_policy_stops_applying() {
        let mut p = policy(PolicyLayer::Organization, Capability::ThreadDump, false);
        p.effective = EffectivePeriod {
            from_millis: None,
            to_millis: Some(1),
        };
        let engine = LayeredPolicyEngine::new(vec![p]);
        let evaluation = engine.evaluate(&request(Capability::ThreadDump), &Timestamp::now());
        assert!(evaluation.opinions.is_empty(), "已过期策略仍参与求值");
        assert_eq!(
            evaluation.decision.provenance().match_result,
            crate::MatchResult::NoMatch
        );
    }

    #[test]
    fn stricter_policy_triggers_degrade_pause_or_stop() {
        // §5.5 末段：更严策略命中运行中任务时给降级/暂停/停止三径。
        let request = request(Capability::ThreadDump);
        let loose_engine = {
            let mut p = policy(PolicyLayer::Organization, Capability::ThreadDump, true);
            p.duration_limits = DurationLimits {
                max_duration_secs: Some(600),
                max_sampling_window_secs: Some(600),
            };
            p.concurrency_limits = ConcurrencyLimits {
                max_concurrent_tasks: Some(4),
                max_per_jvm: Some(4),
            };
            p.policy_version = "1.0.0".to_string();
            LayeredPolicyEngine::new(vec![p])
        };
        let granted = loose_engine.evaluate(&request, &Timestamp::now()).limits;
        let running = RunningPolicy {
            request: request.clone(),
            granted,
            policy_version: "1.0.0".to_string(),
        };
        // 同样的策略 → 行为不变
        assert_eq!(
            reevaluate(&running, &loose_engine, &Timestamp::now()),
            Reevaluation::Keep
        );
        // 并发被收紧 → 暂停
        let mut tighter = policy(PolicyLayer::Organization, Capability::ThreadDump, true);
        tighter.duration_limits = DurationLimits {
            max_duration_secs: Some(600),
            max_sampling_window_secs: Some(600),
        };
        tighter.concurrency_limits = ConcurrencyLimits {
            max_concurrent_tasks: Some(1),
            max_per_jvm: Some(4),
        };
        let pause_engine = LayeredPolicyEngine::new(vec![tighter]);
        assert_eq!(
            reevaluate(&running, &pause_engine, &Timestamp::now()),
            Reevaluation::Pause
        );
        // 能力被禁止 → 停止
        let mut banned = policy(PolicyLayer::Organization, Capability::ThreadDump, false);
        banned.duration_limits = DurationLimits {
            max_duration_secs: Some(600),
            max_sampling_window_secs: Some(600),
        };
        let stop_engine = LayeredPolicyEngine::new(vec![banned]);
        assert!(matches!(
            reevaluate(&running, &stop_engine, &Timestamp::now()),
            Reevaluation::Stop(_)
        ));
    }

    #[test]
    fn risk_escalates_in_production_and_without_budget() {
        let merged = MergedLimits::default();
        let mut req = request(Capability::ThreadDump);
        let dev = RiskAssessment::assess(&req, &merged);
        assert_eq!(dev.base_risk, RiskLevel::R2);
        assert_eq!(dev.effective_risk, RiskLevel::R2, "开发环境不上推");
        req.environment_level = Some(EnvironmentLevel::CriticalProduction);
        let prod = RiskAssessment::assess(&req, &merged);
        assert_eq!(prod.effective_risk, RiskLevel::R4);
        assert!(prod.required_approval);
        req.requested = None;
        let unbudgeted = RiskAssessment::assess(&req, &merged);
        assert_eq!(
            unbudgeted.effective_risk,
            RiskLevel::R4,
            "已经到顶时不得溢出"
        );
        assert_eq!(unbudgeted.resource_modifier, 1);
    }
}
