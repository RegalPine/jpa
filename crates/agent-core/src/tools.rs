//! Capability 抽象、注册表与路由器（JPA-06-003 §12.3 接口、§12.4 执行上下文、
//! §12.5 能力注册，WP-P9-003）。
//!
//! # O10 在本层的可执行形式
//!
//! 06-003 §12.4 末句：*ExecutionContext 必须由可信的应用服务创建；外部 Agent
//! 只能提交必要的业务上下文，不能直接构造可信授权对象。* 这句话如果只是一段注释，
//! 它在 Stage 6 有人写第二个 Skill 时就会失效，所以这里用可见性把它钉死：
//!
//! * [`ExecutionContext`] 与 [`AccessGrant`] 的**字段全部私有**，构造函数
//!   `pub(crate)`——`agent-skill`、`app-cli`、`desktop` 都拿不到构造入口，只能
//!   收到 [`Router::dispatch`] 递进来的 `&ExecutionContext`。
//! * 外部可提交的面是 [`BusinessContext`]：只有 request/task/agent/investigation
//!   四个标识，没有任何权限、预算、审批字段——写不出 `permissions` 这个字段，就
//!   伪造不了授权。
//! * 授予 [`AccessGrant`] 的入口在 Stage 4 的 `guard.rs`（SecurityGate 单一入口）。
//!
//! `tests/entry_surface.rs` 的 `execution_context_is_only_issued_inside_agent_core`
//! 对全仓源码做符号扫描，任何外部 crate 出现 `ExecutionContext` 构造即判红。
//!
//! # 路由的七道检查按 §12.1 生命周期排列
//!
//! 发现（registry 命中）→ 能力匹配（版本/启用/健康/依赖）→ 输入构造（声明参数、
//! 目标自洽）→ 权限与审批（不足则 `PERMISSION_DENIED` / `APPROVAL_REQUIRED`）→
//! 预算（夹到平台上限，越权即拒）→ 执行 → 结果规范化（状态只能由错误码决定，
//! 证据必须由本能力签发）。每一道都是独立分支并有独立用例，因为混在一起时
//! 「哪个环节拒的」在审计里就查不出来了。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use jpa_contracts::tool::{
    AuditPolicy, CapabilityContext, CapabilityInput, CapabilityOutput, CapabilityResult,
    ExecutionDirective, ExecutionSummary, ResultStatus, TimeoutPolicy, ToolDescriptor, ToolError,
    ToolErrorCode,
};
use jpa_domain::agent::{AutonomyLevel, ResourceBudget};

/// 编译期钉住：`ApplicationService` 可以安全地被路由器跨线程共享（Capability 是
/// `Send + Sync` 的，持有 service 句柄的能力因此也必须满足它）。
const _: () = {
    fn assert_send_sync<T: Send + Sync>() {}
    let _ = assert_send_sync::<jpa_application::ApplicationService>;
};

/// 平台颁发给一次调用的授权凭证（O10：只有可信侧能构造）。
#[derive(Debug, Clone)]
pub struct AccessGrant {
    principal: String,
    entry: String,
    permissions: BTreeSet<String>,
    autonomy: AutonomyLevel,
    approval_granted: bool,
    budget: ResourceBudget,
}

impl AccessGrant {
    /// 由 `guard.rs`（Stage 4 的 SecurityGate 单一入口）在权限判定通过后颁发。
    pub(crate) fn attest(
        principal: impl Into<String>,
        entry: impl Into<String>,
        permissions: impl IntoIterator<Item = impl Into<String>>,
        autonomy: AutonomyLevel,
        approval_granted: bool,
        budget: ResourceBudget,
    ) -> Self {
        Self {
            principal: principal.into(),
            entry: entry.into(),
            permissions: permissions.into_iter().map(Into::into).collect(),
            autonomy,
            approval_granted,
            budget,
        }
    }

    /// 审计主体。
    #[must_use]
    pub fn principal(&self) -> &str {
        &self.principal
    }

    /// 入口标识（`cli` / `desktop` / `skill`，三入口一致性对账用）。
    #[must_use]
    pub fn entry(&self) -> &str {
        &self.entry
    }

    /// 已持有权限集合。
    #[must_use]
    pub fn permissions(&self) -> &BTreeSet<String> {
        &self.permissions
    }

    /// 平台授予的自主等级（不是申请值）。
    #[must_use]
    pub const fn autonomy(&self) -> AutonomyLevel {
        self.autonomy
    }

    /// 是否已有有效审批批条（O9：批条只由人给出）。
    #[must_use]
    pub const fn approval_granted(&self) -> bool {
        self.approval_granted
    }

    /// 平台强制预算上限。
    #[must_use]
    pub const fn budget(&self) -> &ResourceBudget {
        &self.budget
    }
}

/// 取消令牌（§15.4 长时间任务必须支持取消）。
#[derive(Debug, Clone, Default)]
pub struct Cancellation(Arc<AtomicBool>);

impl Cancellation {
    /// 未取消的令牌。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 发出取消请求（幂等）。
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// 是否已请求取消。
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// 可信执行上下文（§12.4 七项）。
#[derive(Debug, Clone)]
pub struct ExecutionContext {
    request_id: String,
    task_id: String,
    actor_id: String,
    agent_id: Option<String>,
    investigation_id: Option<String>,
    authorization: AccessGrant,
    resource_budget: ResourceBudget,
    cancellation: Cancellation,
}

impl ExecutionContext {
    /// 由可信侧签发：`authorization` 决定权限面，`business` 只提供标识。
    pub(crate) fn issue(
        grant: &AccessGrant,
        business: &BusinessContext,
        cancellation: Cancellation,
    ) -> Self {
        Self {
            request_id: business.request_id.clone(),
            task_id: business.task_id.clone().unwrap_or_default(),
            actor_id: grant.principal().to_string(),
            agent_id: business.agent_id.clone(),
            investigation_id: business.investigation_id.clone(),
            authorization: grant.clone(),
            resource_budget: grant.budget().clone(),
            cancellation,
        }
    }

    /// 请求标识。
    #[must_use]
    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    /// 任务标识（未挂任务时为空串，不伪造一个）。
    #[must_use]
    pub fn task_id(&self) -> &str {
        &self.task_id
    }

    /// 审计主体。
    #[must_use]
    pub fn actor_id(&self) -> &str {
        &self.actor_id
    }

    /// Agent 标识。
    #[must_use]
    pub const fn agent_id(&self) -> Option<&String> {
        self.agent_id.as_ref()
    }

    /// 调查标识。
    #[must_use]
    pub const fn investigation_id(&self) -> Option<&String> {
        self.investigation_id.as_ref()
    }

    /// 授权凭证。
    #[must_use]
    pub const fn authorization(&self) -> &AccessGrant {
        &self.authorization
    }

    /// 平台强制预算。
    #[must_use]
    pub const fn resource_budget(&self) -> &ResourceBudget {
        &self.resource_budget
    }

    /// 取消令牌。
    #[must_use]
    pub const fn cancellation(&self) -> &Cancellation {
        &self.cancellation
    }

    /// 是否持有某权限。
    #[must_use]
    pub fn holds(&self, permission: &str) -> bool {
        self.authorization.permissions().contains(permission)
    }
}

/// 外部可提交的业务上下文（§12.4 末句的「必要业务上下文」四件事）。
///
/// 刻意没有 `permissions` / `budget` / `approval` 字段：授权面只能由平台填写，
/// 出现在提交面上就等于允许自授。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BusinessContext {
    /// 请求标识（幂等键，必填）
    pub request_id: String,
    /// 已提交任务时回填
    pub task_id: Option<String>,
    /// Agent 标识
    pub agent_id: Option<String>,
    /// 调查标识
    pub investigation_id: Option<String>,
}

/// 能力健康状态（§12.5「能力健康检查」）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealthStatus {
    /// 可用
    Healthy,
    /// 可用但有降级（如依赖的外部命令缺失）
    Degraded(String),
    /// 不可用
    Unavailable(String),
}

impl HealthStatus {
    /// 是否可以派发。
    #[must_use]
    pub const fn is_dispatchable(&self) -> bool {
        !matches!(self, HealthStatus::Unavailable(_))
    }

    /// 三入口共用的健康度标签（`jpa skill list` / `jpa doctor` / Desktop Agent 页
    /// 打印的是同一枚字符串，§19.5 的一致性对账才不会因渲染形态而判红）。
    ///
    /// 刻意不返回 `&'static str` 之外的东西：标签是词表，原因文本走 [`Self::detail`]，
    /// 两者混在一句里就没法做等值比较。
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            HealthStatus::Healthy => "healthy",
            HealthStatus::Degraded(_) => "degraded",
            HealthStatus::Unavailable(_) => "unavailable",
        }
    }

    /// 降级/不可用的原因（`Healthy` 没有原因，返回 `None` 而不是空串）。
    #[must_use]
    pub fn detail(&self) -> Option<&str> {
        match self {
            HealthStatus::Healthy => None,
            HealthStatus::Degraded(reason) | HealthStatus::Unavailable(reason) => Some(reason),
        }
    }

    /// 单行呈现：`healthy` / `degraded:<原因>`。用于列表类输出与离屏帧文本。
    #[must_use]
    pub fn disclose(&self) -> String {
        match self.detail() {
            Some(reason) => format!("{}:{reason}", self.label()),
            None => self.label().to_string(),
        }
    }
}

/// 一个能力的注册信息（§12.5 的启用条件都在这里）。
///
/// 刻意不 derive `Debug`：`Arc<dyn Capability>` 没有 `Debug` 要求（§12.3 的接口里
/// 也没有），强行要求会让所有能力实现者都得背 `Debug`。
#[derive(Clone)]
pub struct Registration {
    capability: Arc<dyn Capability>,
    /// 启用该能力所需的最低产品版本（§12.5「按产品版本启用」）
    pub min_product_version: (u64, u64, u64),
    /// 额外可见性权限（§12.5「按权限启用」；与 descriptor 的
    /// `required_permissions` 不同源：后者是「用得上的权限」，前者是「能不能看到」）
    pub visibility_permissions: Vec<String>,
}

/// 能力抽象（§12.3）。
///
/// 规范给的是 `async fn`，本仓运行时无 async 执行器（零新增依赖白名单 O7），
/// §12.3 末句也写明「实际实现应根据所采用的 async trait 方案调整」，故落同步签名。
pub trait Capability: Send + Sync {
    /// 契约描述（§6.1 十二项）。
    fn descriptor(&self) -> &ToolDescriptor;

    /// 执行。返回 `Err` 表示能力侧的失败，路由器会按 §14.1 → §6.4 规范化状态。
    fn execute(
        &self,
        context: &ExecutionContext,
        input: &CapabilityInput,
    ) -> Result<CapabilityOutput, ToolError>;

    /// 健康检查（§12.5）。默认视为健康：无外部依赖的能力不需要覆写。
    fn health(&self) -> HealthStatus {
        HealthStatus::Healthy
    }

    /// 能力依赖（§12.5「能力依赖检查」）：被依赖的 capability id 列表。
    fn dependencies(&self) -> Vec<String> {
        Vec::new()
    }
}

/// 语义版本解析（`1.2.3`；缺位补零）。
///
/// 不用字典序比较版本：`10.0.0` 字典序小于 `9.0.0`，会让「按产品版本启用」在
/// 2.0.0 时代把能力判成未启用。
///
/// 判据住在 `jpa-agent-skill::manifest::parse_semver`（平台唯一版本基元）：能力注册
/// 与 Skill manifest 若各解析一次，就会出现「registry 认为 1.10.0 更新、
/// manifest 认为 1.9.0 更新」的两套账。这里保留原名只为调用方不改。
#[must_use]
pub fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    jpa_agent_skill::manifest::parse_semver(text)
}

/// 注册错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistrationError {
    /// 同一 `(capability_id, version)` 已存在：注册**不覆盖**（Stage 5 DoD 的
    /// 「版本不可静默覆盖」同源纪律）
    Duplicate {
        /// 能力 ID
        capability_id: String,
        /// 冲突版本
        version: String,
    },
    /// 版本串不合法
    MalformedVersion {
        /// 原始文本
        version: String,
    },
    /// 描述符的 capability_id/version 与注册键不一致（两处真相）
    DescriptorMismatch {
        /// 注册键
        key: String,
        /// 描述符声明
        declared: String,
    },
    /// 依赖自引用
    SelfDependency {
        /// 能力 ID
        capability_id: String,
    },
}

/// 能力注册表（§12.5）。
#[derive(Default, Clone)]
pub struct CapabilityRegistry {
    entries: std::collections::BTreeMap<
        String,
        std::collections::BTreeMap<(u64, u64, u64), Registration>,
    >,
    product_version: (u64, u64, u64),
    product_version_text: String,
}

impl CapabilityRegistry {
    /// 以当前产品版本构造（按产品版本启用的判据由此而来）。
    pub fn new(product_version: impl Into<String>) -> Result<Self, RegistrationError> {
        let text = product_version.into();
        let parsed = parse_version(&text).ok_or_else(|| RegistrationError::MalformedVersion {
            version: text.clone(),
        })?;
        Ok(Self {
            entries: std::collections::BTreeMap::new(),
            product_version: parsed,
            product_version_text: text,
        })
    }

    /// 当前产品版本原文。
    #[must_use]
    pub fn product_version(&self) -> &str {
        &self.product_version_text
    }

    /// 注册能力（同 ID 同版本必须显式先 `deregister`，不存在静默替换）。
    pub fn register(
        &mut self,
        capability: Arc<dyn Capability>,
        min_product_version: &str,
        visibility_permissions: Vec<String>,
    ) -> Result<(), RegistrationError> {
        let descriptor = capability.descriptor();
        let version = parse_version(&descriptor.version).ok_or_else(|| {
            RegistrationError::MalformedVersion {
                version: descriptor.version.clone(),
            }
        })?;
        let minimum = parse_version(min_product_version).ok_or_else(|| {
            RegistrationError::MalformedVersion {
                version: min_product_version.to_string(),
            }
        })?;
        if descriptor.capability_id.is_empty() {
            return Err(RegistrationError::DescriptorMismatch {
                key: String::new(),
                declared: descriptor.version.clone(),
            });
        }
        if version < minimum {
            // 能力自身版本低于它要求的最低产品版本 ⇒ 自相矛盾，拒于门外。
            return Err(RegistrationError::DescriptorMismatch {
                key: descriptor.capability_id.clone(),
                declared: format!("{} < min {}", descriptor.version, min_product_version),
            });
        }
        if capability
            .dependencies()
            .iter()
            .any(|dep| dep == &descriptor.capability_id)
        {
            return Err(RegistrationError::SelfDependency {
                capability_id: descriptor.capability_id.clone(),
            });
        }
        let bucket = self
            .entries
            .entry(descriptor.capability_id.clone())
            .or_default();
        if bucket.contains_key(&version) {
            return Err(RegistrationError::Duplicate {
                capability_id: descriptor.capability_id.clone(),
                version: descriptor.version.clone(),
            });
        }
        bucket.insert(
            version,
            Registration {
                capability,
                min_product_version: minimum,
                visibility_permissions,
            },
        );
        Ok(())
    }

    /// 数量。
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.values().map(BTreeMap::len).sum()
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 按 ID + 版本取能力。
    #[must_use]
    pub fn get(&self, capability_id: &str, version: &str) -> Option<Arc<dyn Capability>> {
        let parsed = parse_version(version)?;
        self.entries
            .get(capability_id)
            .and_then(|bucket| bucket.get(&parsed))
            .map(|registration| Arc::clone(&registration.capability))
    }

    /// 取描述符。
    #[must_use]
    pub fn descriptor(&self, capability_id: &str, version: &str) -> Option<&ToolDescriptor> {
        let parsed = parse_version(version)?;
        self.entries
            .get(capability_id)
            .and_then(|bucket| bucket.get(&parsed))
            .map(|registration| registration.capability.descriptor())
    }

    /// 该产品版本下可用的最高版本注册（§12.5 的版本化 + 按产品版本启用）。
    #[must_use]
    pub fn latest(&self, capability_id: &str) -> Option<&Registration> {
        self.entries.get(capability_id).and_then(|bucket| {
            bucket
                .iter()
                .filter(|(_, registration)| {
                    self.product_version >= registration.min_product_version
                })
                .max_by_key(|(version, _)| *version)
                .map(|(_, registration)| registration)
        })
    }

    /// 全部描述符（ID 升序、版本升序，供 `jpa skill list` 与三入口对账）。
    #[must_use]
    pub fn descriptors(&self) -> Vec<&ToolDescriptor> {
        self.entries
            .values()
            .flat_map(|bucket| bucket.values())
            .map(|registration| registration.capability.descriptor())
            .collect()
    }

    /// 某凭证可见且可用的描述符（按权限启用 + 按产品版本启用 + 健康检查）。
    #[must_use]
    pub fn enabled_for(&self, grant: &AccessGrant) -> Vec<&ToolDescriptor> {
        self.descriptors_enabled(|permission| grant.permissions().contains(permission))
    }

    /// 启用判据的主体：`can_see` 回答「这条可见性权限有没有」。
    fn descriptors_enabled(&self, mut can_see: impl FnMut(&str) -> bool) -> Vec<&ToolDescriptor> {
        self.entries
            .values()
            .flat_map(|bucket| bucket.iter())
            .filter(|(_, registration)| self.product_version >= registration.min_product_version)
            .filter(|(_, registration)| {
                registration
                    .visibility_permissions
                    .iter()
                    .all(|permission| can_see(permission))
            })
            .filter(|(_, registration)| registration.capability.health().is_dispatchable())
            .map(|(_, registration)| registration.capability.descriptor())
            .collect()
    }

    /// 健康检查汇总（§12.5）。
    #[must_use]
    pub fn health_report(&self) -> Vec<(String, String, HealthStatus)> {
        self.entries
            .iter()
            .flat_map(|(capability_id, bucket)| {
                bucket.iter().map(|(version, registration)| {
                    (
                        capability_id.clone(),
                        format!("{}.{}.{}", version.0, version.1, version.2),
                        registration.capability.health(),
                    )
                })
            })
            .collect()
    }

    /// 未注册的依赖清单（§12.5「能力依赖检查」：缺依赖不是启动失败，而是这条能力
    /// 不可派发，必须报得出来）。
    #[must_use]
    pub fn missing_dependencies(&self, capability_id: &str, version: &str) -> Vec<String> {
        let Some(capability) = self.get(capability_id, version) else {
            return vec![format!("{capability_id}@{version} 未注册")];
        };
        capability
            .dependencies()
            .into_iter()
            .filter(|dependency| self.latest(dependency).is_none())
            .collect()
    }

    /// 兼容性检查（§12.5）：产品版本是否落在该能力的启用区间内。
    #[must_use]
    pub fn is_compatible(&self, capability_id: &str, version: &str) -> bool {
        let Some(parsed) = parse_version(version) else {
            return false;
        };
        self.entries
            .get(capability_id)
            .and_then(|bucket| bucket.get(&parsed))
            .is_some_and(|registration| self.product_version >= registration.min_product_version)
    }
}

/// 路由前的拒绝原因（§14.1 错误码是它的载体）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteError(ToolError);

impl RouteError {
    /// 错误码。
    #[must_use]
    pub const fn code(&self) -> ToolErrorCode {
        self.0.code
    }

    /// 完整错误对象。
    #[must_use]
    pub const fn error(&self) -> &ToolError {
        &self.0
    }

    /// 转成契约输出（状态由码决定，§14.1 → §6.4）。
    #[must_use]
    pub fn into_output(self, execution: ExecutionSummary) -> CapabilityOutput {
        CapabilityOutput::from_error(self.0, execution)
    }
}

/// 通过全部前置检查后的派发目标。
#[derive(Clone)]
pub struct DispatchTarget {
    /// 命中的能力
    pub capability: Arc<dyn Capability>,
    /// 实际生效的超时秒数（三重取小）
    pub effective_timeout_seconds: u64,
    /// 是否需要审批
    pub needs_approval: bool,
}

/// 路由器：capability id → 既有应用服务调用（§12.1 生命周期）。
#[derive(Clone)]
pub struct Router {
    registry: Arc<CapabilityRegistry>,
    /// 平台强制超时上限（来自策略引擎的 `DurationLimits`）
    platform_max_seconds: u64,
    /// 平台签发证据的 ID 集合（§6.5 末句：证据必须由平台签发）
    attested_evidence: Arc<BTreeSet<String>>,
}

impl Router {
    /// 以注册表与平台上限构造。
    #[must_use]
    pub fn new(
        registry: Arc<CapabilityRegistry>,
        platform_max_seconds: u64,
        attested_evidence: BTreeSet<String>,
    ) -> Self {
        Self {
            registry,
            platform_max_seconds,
            attested_evidence: Arc::new(attested_evidence),
        }
    }

    /// 注册表。
    #[must_use]
    pub fn registry(&self) -> &Arc<CapabilityRegistry> {
        &self.registry
    }

    /// 平台证据签发名单。
    #[must_use]
    pub fn attested_evidence(&self) -> &Arc<BTreeSet<String>> {
        &self.attested_evidence
    }

    /// 七道前置检查（不执行能力，便于逐臂测试与审计预演）。
    pub fn precheck(
        &self,
        context: &ExecutionContext,
        input: &CapabilityInput,
    ) -> Result<DispatchTarget, RouteError> {
        let reject = |code: ToolErrorCode, message: String| {
            RouteError(
                ToolError::new(code, message, input.request_id.clone())
                    .with_task(context.task_id().to_string()),
            )
        };

        // 1 请求标识：空 request_id 无法审计，直接拒（§6.2 输入模型第 1 项）。
        if input.request_id.trim().is_empty() {
            return Err(reject(
                ToolErrorCode::InvalidInput,
                "request_id 为空，无法建立审计链".to_string(),
            ));
        }

        // 2 能力发现。
        let Some(registration) = self.registry.latest(&input.capability) else {
            return Err(reject(
                ToolErrorCode::CapabilityNotFound,
                format!("能力 {} 未注册", input.capability),
            ));
        };
        let capability = Arc::clone(&registration.capability);
        let descriptor = capability.descriptor();

        // 3 版本：请求显式给了版本就必须命中（不允许「版本不存在就用最新版」）。
        if !input.capability_version.trim().is_empty()
            && !self
                .registry
                .is_compatible(&input.capability, &input.capability_version)
        {
            return Err(reject(
                ToolErrorCode::SkillVersionUnsupported,
                format!(
                    "能力 {} 的版本 {} 在当前产品版本下不可用",
                    input.capability, input.capability_version
                ),
            ));
        }

        // 4 启用与依赖。
        if !capability.health().is_dispatchable() {
            return Err(reject(
                ToolErrorCode::CapabilityDisabled,
                format!("能力 {} 健康检查未通过", input.capability),
            ));
        }
        let missing = self
            .registry
            .missing_dependencies(&input.capability, &descriptor.version);
        if !missing.is_empty() {
            return Err(reject(
                ToolErrorCode::CapabilityDisabled,
                format!("能力 {} 缺少依赖：{}", input.capability, missing.join(", ")),
            ));
        }
        let visible = registration
            .visibility_permissions
            .iter()
            .all(|permission| context.holds(permission));
        if !visible {
            return Err(reject(
                ToolErrorCode::CapabilityDisabled,
                format!("能力 {} 对当前主体未启用", input.capability),
            ));
        }

        // 5 输入构造：未声明参数一律拒绝而不是丢弃（§6.2 第 4 条）。
        let undeclared = input.undeclared_parameters(descriptor);
        if !undeclared.is_empty() {
            return Err(reject(
                ToolErrorCode::InvalidInput,
                format!("参数未在 input_schema 声明：{}", undeclared.join(", ")),
            ));
        }
        if !input.has_target() {
            return Err(reject(
                ToolErrorCode::InvalidInput,
                "context 既无 dataset_id 也无 jvm_instance_id，无法定位目标".to_string(),
            ));
        }

        // 6 权限与审批：优先级不能绕过（§15.3），所以这里不看 priority。
        let lacking: Vec<&String> = descriptor
            .required_permissions
            .iter()
            .filter(|permission| !context.holds(permission))
            .collect();
        if !lacking.is_empty() {
            return Err(reject(
                ToolErrorCode::PermissionDenied,
                format!(
                    "缺少权限：{}",
                    lacking
                        .iter()
                        .map(|item| item.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ));
        }
        let needs_approval =
            risk_requires_approval(&descriptor.risk_level) || descriptor.risk_level == "L4";
        if needs_approval && !context.authorization().approval_granted() {
            return Err(reject(
                ToolErrorCode::ApprovalRequired,
                format!(
                    "能力 {} 风险等级 {}，需先取得审批",
                    input.capability, descriptor.risk_level
                ),
            ));
        }

        // 7 预算：越权即拒，生效值三重取小。
        let over = input.exceeded_budget_dimensions(context.resource_budget());
        if !over.is_empty() {
            return Err(reject(
                ToolErrorCode::ResourceLimitExceeded,
                format!("执行参数超出平台预算上限：{}", over.join(", ")),
            ));
        }
        let effective_timeout = input.effective_timeout(
            descriptor,
            self.platform_max_seconds
                .min(context.resource_budget().timeout_seconds),
        );
        Ok(DispatchTarget {
            capability,
            effective_timeout_seconds: effective_timeout,
            needs_approval,
        })
    }

    /// 完整派发：前置检查 → 执行 → 结果规范化。
    pub fn dispatch(
        &self,
        grant: &AccessGrant,
        business: &BusinessContext,
        input: &CapabilityInput,
    ) -> CapabilityOutput {
        let cancellation = Cancellation::new();
        let context = ExecutionContext::issue(grant, business, cancellation);
        self.dispatch_with(&context, input)
    }

    /// 已有可信上下文时的派发（Skill 编排层复用同一上下文调用多个能力）。
    pub fn dispatch_with(
        &self,
        context: &ExecutionContext,
        input: &CapabilityInput,
    ) -> CapabilityOutput {
        let started = empty_summary();
        if context.cancellation().is_cancelled() {
            return CapabilityOutput::from_error(
                ToolError::new(
                    ToolErrorCode::ExecutionCancelled,
                    "上下文已携带取消请求",
                    input.request_id.clone(),
                ),
                started,
            );
        }
        let target = match self.precheck(context, input) {
            Ok(target) => target,
            Err(error) => return error.into_output(started),
        };
        let output = match target.capability.execute(context, input) {
            Ok(output) => output,
            Err(error) => return CapabilityOutput::from_error(error, started),
        };
        self.normalize(&input.capability, started, output)
    }

    /// 结果规范化（§6.4 + §6.5）：状态与载荷必须自洽，证据必须由平台签发。
    fn normalize(
        &self,
        capability_id: &str,
        execution: ExecutionSummary,
        output: CapabilityOutput,
    ) -> CapabilityOutput {
        // 状态说「有结果」却没有结果体 ⇒ 不可交付，按内部错误处理而不是放行。
        // `INCONCLUSIVE` 例外：它的语义就是「没有可靠结论」，允许只有说明没有结果体。
        if requires_payload(output.status) && output.result.is_none() {
            return CapabilityOutput::from_error(
                ToolError::new(
                    ToolErrorCode::InternalError,
                    format!(
                        "{capability_id} 返回状态 {} 但没有结果体",
                        output.status.label()
                    ),
                    output.request_id.clone(),
                )
                .with_task(output.task_id.clone()),
                execution,
            );
        }
        // 失败态却带着结果体 ⇒ 结果不可信，剥掉。
        if !output.status.carries_result() && output.result.is_some() {
            let mut stripped = output.clone();
            stripped.result = None;
            return stripped;
        }
        // 证据签发校验（§6.5 末句）。
        if let Some(result) = &output.result {
            let unattested = output.unattested_evidence(&self.attested_evidence);
            if !unattested.is_empty() {
                return CapabilityOutput::from_error(
                    ToolError::new(
                        ToolErrorCode::DataInvalid,
                        format!("证据未由平台签发：{}", unattested.join(", ")),
                        output.request_id.clone(),
                    )
                    .with_task(output.task_id.clone())
                    .with_remediation("只引用 capability_execution 已登记的证据 ID"),
                    execution,
                );
            }
            let _ = result;
        }
        output
    }
}

/// 状态是否**必须**带结果体。
///
/// 与 `ResultStatus::carries_result` 不同：后者回答「这个状态在语义上是否可能带
/// 结论」（`INCONCLUSIVE` 可能带证据面），本函数回答「缺结果体算不算违约」。
/// 把 `INCONCLUSIVE` 也算成必须有结果体，会迫使实现造一个空结论来填空——那正是
/// §6.4 明令禁止与 `PARTIAL` 混同的那类造假。
const fn requires_payload(status: ResultStatus) -> bool {
    matches!(status, ResultStatus::Completed | ResultStatus::Partial)
}

/// 空执行事实（时间戳由调用侧的时钟填写，本层不取系统时间以免破坏确定性）。
pub fn empty_summary() -> ExecutionSummary {
    ExecutionSummary {
        started_at: String::new(),
        completed_at: String::new(),
        duration_ms: 0,
    }
}

/// L3/L4 必须审批（06-003 §9.3 与 O9 的口径）。
///
/// 委托到 `jpa-agent-skill::manifest::risk_requires_approval`（单点判据）。
#[must_use]
pub fn risk_requires_approval(risk_level: &str) -> bool {
    jpa_agent_skill::manifest::risk_requires_approval(risk_level)
}

/// 结果负载的单点构造（§6.3 `result` 五段 + §6.4 状态一致性的落点）。
///
/// `quality.status` 复用 `jpa_kernel::QualityState::label()`，不另建第二套质量词表：
/// 能力产物是「直接读原始数据得到、未经第二来源交叉验证」的形态，对应 `OBSERVED`；
/// 带限制披露或只完成一部分时降为 `INFERRED`（`confidence_cap` 因此从 0.95 收到 0.75，
/// 报告侧的结论上限会自动跟上）；没有可靠结论对应 `UNKNOWN`（上限 0，不能作结论依据）。
///
/// 不再重复标 `#[must_use]`：返回的 `CapabilityResult` 本身已是 `#[must_use]` 类型。
pub(crate) fn capability_result(
    result_id: String,
    status: ResultStatus,
    result_type: &str,
    summary: String,
    findings: Vec<serde_json::Value>,
    limitations: Vec<String>,
) -> jpa_contracts::tool::CapabilityResult {
    let quality = match status {
        ResultStatus::Completed if limitations.is_empty() => jpa_kernel::QualityState::Observed,
        ResultStatus::Completed | ResultStatus::Partial => jpa_kernel::QualityState::Inferred,
        _ => jpa_kernel::QualityState::Unknown,
    };
    jpa_contracts::tool::CapabilityResult {
        result_id,
        result_type: result_type.to_string(),
        summary,
        findings,
        // 证据由平台签发：能力侧自报 ID 等于让被检者发体检报告（§6.5 末句）。
        evidence_refs: Vec::new(),
        quality: jpa_contracts::tool::ResultQuality {
            status: quality.label().to_string(),
            limitations,
        },
    }
}

/// 一个把调用转发给 `jpa-application` 真出口的能力（C4/D-308 的落点）。
///
/// 它不做任何数据加工，只把 `ImportService::inspect_dataset` 的答复翻译成契约
/// 输出——「router → application service」这条边因此是可审计的最小样本，Stage 6
/// 的十个 Skill 复用同一范式。
pub struct DatasetInspectCapability {
    service: Arc<jpa_application::ApplicationService>,
    descriptor: ToolDescriptor,
}

impl DatasetInspectCapability {
    /// 本能力的规范 ID（`PFM` 表之外的数据面能力）。
    pub const ID: &'static str = "data.inspect";
    /// 本能力的契约版本。
    pub const CONTRACT_VERSION: &'static str = "1.0.0";

    /// 从应用服务构造（真出口，无 mock）。
    pub fn from_service(service: Arc<jpa_application::ApplicationService>) -> Self {
        Self {
            service,
            descriptor: ToolDescriptor {
                capability_id: Self::ID.to_string(),
                version: Self::CONTRACT_VERSION.to_string(),
                description: "体检已登记数据集的可读性与规模".to_string(),
                input_schema: serde_json::json!({
                    "type": "object",
                    "properties": { "dataset_id": { "type": "string" } }
                }),
                output_schema: serde_json::json!({
                    "type": "object",
                    "properties": { "state_label": { "type": "string" } }
                }),
                preconditions: vec!["数据集已登记".to_string()],
                required_permissions: vec!["dataset.read".to_string()],
                risk_level: "L0".to_string(),
                timeout_policy: TimeoutPolicy {
                    default_seconds: 10,
                    max_seconds: 30,
                    cancellable: true,
                },
                resource_budget: ResourceBudget {
                    timeout_seconds: 30,
                    max_memory_bytes: None,
                    max_output_bytes: Some(1_048_576),
                },
                error_types: vec![
                    ToolErrorCode::DatasetNotFound,
                    ToolErrorCode::InvalidInput,
                    ToolErrorCode::DataInvalid,
                ],
                audit_policy: AuditPolicy {
                    required: true,
                    record_input: true,
                    record_output_summary: true,
                },
            },
        }
    }
}

impl Capability for DatasetInspectCapability {
    fn descriptor(&self) -> &ToolDescriptor {
        &self.descriptor
    }

    fn execute(
        &self,
        context: &ExecutionContext,
        input: &CapabilityInput,
    ) -> Result<CapabilityOutput, ToolError> {
        let failure = |code: ToolErrorCode, message: String| {
            ToolError::new(code, message, input.request_id.clone())
                .with_task(context.task_id().to_string())
        };
        let dataset_ref =
            input.context.dataset_id.clone().ok_or_else(|| {
                failure(ToolErrorCode::InvalidInput, "缺少 dataset_id".to_string())
            })?;
        let dataset_id = jpa_kernel::DatasetId::parse(&dataset_ref).map_err(|error| {
            failure(ToolErrorCode::DatasetNotFound, error.summary().to_string())
        })?;
        let service = self
            .service
            .import_service()
            .map_err(|error| failure(ToolErrorCode::InternalError, error.summary().to_string()))?;
        let report = service.inspect_dataset(dataset_id).map_err(|error| {
            failure(ToolErrorCode::DatasetNotFound, error.summary().to_string())
        })?;
        let status = if report.is_ready {
            ResultStatus::Completed
        } else if report.is_corrupted {
            ResultStatus::Inconclusive
        } else {
            ResultStatus::Partial
        };
        Ok(CapabilityOutput {
            request_id: input.request_id.clone(),
            task_id: context.task_id().to_string(),
            status,
            result: Some(CapabilityResult {
                result_id: format!("{}-inspect", dataset_id),
                result_type: "dataset_report".to_string(),
                summary: format!(
                    "数据集 {dataset_id}：状态 {}，{} 条，{} 字节，质量 {}",
                    report.state_label,
                    report.record_count,
                    report.size_bytes,
                    report.quality_label
                ),
                findings: vec![serde_json::json!({
                    "state": report.state_label,
                    "record_count": report.record_count,
                    "size_bytes": report.size_bytes,
                    "dataset_version": report.dataset_version,
                })],
                // 数据面能力的证据就是数据集本身，由平台登记 ⇒ 见
                // `evidence_must_be_attested_by_the_platform`。
                evidence_refs: Vec::new(),
                quality: jpa_contracts::tool::ResultQuality {
                    status: report.quality_label.to_string(),
                    limitations: if report.is_ready {
                        Vec::new()
                    } else {
                        vec![format!("数据集未 READY（{}）", report.state_label)]
                    },
                },
            }),
            execution: empty_summary(),
            error: None,
        })
    }
}

/// 一个纯判断能力（汇总步用的空能力，用于测试与报告链路占位）。
#[derive(Debug)]
pub struct DescriptorOnlyCapability {
    descriptor: ToolDescriptor,
    health: HealthStatus,
    dependencies: Vec<String>,
}

impl DescriptorOnlyCapability {
    /// 以给定契约构造一个「永远返回 Inconclusive」的能力（用于编排层单测路由臂）。
    #[must_use]
    pub fn new(descriptor: ToolDescriptor) -> Self {
        Self {
            descriptor,
            health: HealthStatus::Healthy,
            dependencies: Vec::new(),
        }
    }

    /// 覆写健康答复。
    #[must_use]
    pub fn with_health(mut self, health: HealthStatus) -> Self {
        self.health = health;
        self
    }

    /// 覆写依赖清单。
    #[must_use]
    pub fn with_dependencies(mut self, dependencies: Vec<String>) -> Self {
        self.dependencies = dependencies;
        self
    }
}

impl Capability for DescriptorOnlyCapability {
    fn descriptor(&self) -> &ToolDescriptor {
        &self.descriptor
    }

    fn execute(
        &self,
        context: &ExecutionContext,
        input: &CapabilityInput,
    ) -> Result<CapabilityOutput, ToolError> {
        Ok(CapabilityOutput {
            request_id: input.request_id.clone(),
            task_id: context.task_id().to_string(),
            status: ResultStatus::Inconclusive,
            result: None,
            execution: empty_summary(),
            error: None,
        })
    }

    fn health(&self) -> HealthStatus {
        self.health.clone()
    }

    fn dependencies(&self) -> Vec<String> {
        self.dependencies.clone()
    }
}

/// 测试与演示共用的构造入口（避免每个用例重抄十二项契约）。
#[must_use]
pub fn descriptor_for(
    capability_id: &str,
    version: &str,
    risk_level: &str,
    permissions: &[&str],
    params: &[&str],
) -> ToolDescriptor {
    let properties: serde_json::Map<String, serde_json::Value> = params
        .iter()
        .map(|name| ((*name).to_string(), serde_json::json!({ "type": "string" })))
        .collect();
    let input_schema = serde_json::json!({
        "type": "object",
        "properties": serde_json::Value::Object(properties),
    });
    ToolDescriptor {
        capability_id: capability_id.to_string(),
        version: version.to_string(),
        description: format!("{capability_id}@{version}"),
        input_schema,
        output_schema: serde_json::json!({ "type": "object" }),
        preconditions: Vec::new(),
        required_permissions: permissions.iter().map(|item| (*item).to_string()).collect(),
        risk_level: risk_level.to_string(),
        timeout_policy: TimeoutPolicy {
            default_seconds: 60,
            max_seconds: 300,
            cancellable: true,
        },
        resource_budget: ResourceBudget {
            timeout_seconds: 300,
            max_memory_bytes: Some(512 * 1_048_576),
            max_output_bytes: Some(1_048_576),
        },
        error_types: vec![
            ToolErrorCode::InvalidInput,
            ToolErrorCode::TargetUnavailable,
            ToolErrorCode::InternalError,
        ],
        audit_policy: AuditPolicy {
            required: true,
            record_input: false,
            record_output_summary: true,
        },
    }
}

/// 构造一次输入（`context` 里给一个目标，保证 `has_target` 成立）。
#[must_use]
pub fn input_for(
    request_id: &str,
    capability_id: &str,
    version: &str,
    dataset_id: Option<&str>,
    jvm_instance_id: Option<&str>,
    parameters: &[(&str, &str)],
    timeout_seconds: u64,
) -> CapabilityInput {
    CapabilityInput {
        request_id: request_id.to_string(),
        capability: capability_id.to_string(),
        capability_version: version.to_string(),
        context: CapabilityContext {
            dataset_id: dataset_id.map(str::to_string),
            jvm_instance_id: jvm_instance_id.map(str::to_string),
        },
        parameters: parameters
            .iter()
            .map(|(key, value)| {
                (
                    (*key).to_string(),
                    serde_json::Value::String((*value).to_string()),
                )
            })
            .collect::<serde_json::Map<String, serde_json::Value>>(),
        execution: ExecutionDirective {
            timeout_seconds,
            priority: jpa_contracts::tool::Priority::Normal,
        },
    }
}

/// 演示用凭证（Stage 3 内部与测试可用；生产路径走 Stage 4 的 SecurityGate）。
#[must_use]
pub fn demo_grant(
    permissions: &[&str],
    autonomy: AutonomyLevel,
    approval_granted: bool,
) -> AccessGrant {
    AccessGrant::attest(
        "demo-principal",
        "test",
        permissions.iter().copied(),
        autonomy,
        approval_granted,
        ResourceBudget {
            timeout_seconds: 600,
            max_memory_bytes: Some(2 * 1_073_741_824),
            max_output_bytes: Some(8 * 1_048_576),
        },
    )
}

/// 构造可信上下文（仅 crate 内可见；`pub` 出口是 [`Router::dispatch`]）。
#[must_use]
pub fn issue_context(grant: &AccessGrant, business: &BusinessContext) -> ExecutionContext {
    ExecutionContext::issue(grant, business, Cancellation::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_contracts::tool::ResultQuality;

    /// 记录「是否真的被执行」的桩能力（用于断言拒绝发生在执行之前）。
    struct StubCapability {
        descriptor: ToolDescriptor,
        called: Arc<AtomicBool>,
        outcome: Arc<std::sync::Mutex<Option<CapabilityOutput>>>,
        health: HealthStatus,
        dependencies: Vec<String>,
    }

    impl StubCapability {
        fn new(descriptor: ToolDescriptor) -> Self {
            Self {
                descriptor,
                called: Arc::new(AtomicBool::new(false)),
                outcome: Arc::new(std::sync::Mutex::new(None)),
                health: HealthStatus::Healthy,
                dependencies: Vec::new(),
            }
        }
    }

    impl Capability for StubCapability {
        fn descriptor(&self) -> &ToolDescriptor {
            &self.descriptor
        }

        fn execute(
            &self,
            context: &ExecutionContext,
            input: &CapabilityInput,
        ) -> Result<CapabilityOutput, ToolError> {
            self.called.store(true, Ordering::SeqCst);
            if let Some(output) = self.outcome.lock().expect("桩锁中毒").clone() {
                return Ok(output);
            }
            Ok(CapabilityOutput {
                request_id: input.request_id.clone(),
                task_id: context.task_id().to_string(),
                status: ResultStatus::Completed,
                result: Some(CapabilityResult {
                    result_id: "r-1".to_string(),
                    result_type: "stub".to_string(),
                    summary: "桩结论".to_string(),
                    findings: Vec::new(),
                    evidence_refs: Vec::new(),
                    quality: ResultQuality {
                        status: "ACCEPTABLE".to_string(),
                        limitations: Vec::new(),
                    },
                }),
                execution: empty_summary(),
                error: None,
            })
        }

        fn health(&self) -> HealthStatus {
            self.health.clone()
        }

        fn dependencies(&self) -> Vec<String> {
            self.dependencies.clone()
        }
    }

    fn registry_with(descriptors: Vec<ToolDescriptor>) -> CapabilityRegistry {
        let mut registry = CapabilityRegistry::new("2.0.0").expect("产品版本必须可解析");
        for descriptor in descriptors {
            registry
                .register(
                    Arc::new(DescriptorOnlyCapability::new(descriptor)),
                    "1.0.0",
                    Vec::new(),
                )
                .expect("注册必须成功");
        }
        registry
    }

    fn router_with(descriptors: Vec<ToolDescriptor>) -> Router {
        Router::new(
            Arc::new(registry_with(descriptors)),
            600,
            ["ev-1".to_string()].into_iter().collect(),
        )
    }

    fn business(request_id: &str) -> BusinessContext {
        BusinessContext {
            request_id: request_id.to_string(),
            task_id: Some("task-1".to_string()),
            agent_id: Some("agent-1".to_string()),
            investigation_id: None,
        }
    }

    fn read_grant() -> AccessGrant {
        demo_grant(&["dataset.read"], AutonomyLevel::A2, false)
    }

    #[test]
    fn parse_version_orders_numerically_not_lexically() {
        assert_eq!(parse_version("1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("v2.0"), Some((2, 0, 0)));
        assert_eq!(parse_version("2"), Some((2, 0, 0)));
        assert!(parse_version("10.0.0") > parse_version("9.0.0"));
        assert!(parse_version("2.0.0") > parse_version("1.99.99"));
        // 带预发布标签的版本一律拒于门外：把 `rc1` 当成 `0` 会让 rc1/rc2 与
        // 正式版抢同一个版本号。
        assert_eq!(parse_version("1.0.0-rc1"), None);
        assert_eq!(parse_version(""), None);
        assert_eq!(parse_version("x.y.z"), None);
        assert_eq!(parse_version("1.x.3"), None);
    }

    #[test]
    fn registry_never_silently_overwrites_a_version() {
        let descriptor = descriptor_for(
            "data.inspect",
            "1.0.0",
            "L0",
            &["dataset.read"],
            &["dataset_id"],
        );
        let mut registry = CapabilityRegistry::new("2.0.0").unwrap();
        registry
            .register(
                Arc::new(DescriptorOnlyCapability::new(descriptor.clone())),
                "1.0.0",
                Vec::new(),
            )
            .unwrap();
        assert_eq!(
            registry.register(
                Arc::new(DescriptorOnlyCapability::new(descriptor)),
                "1.0.0",
                Vec::new()
            ),
            Err(RegistrationError::Duplicate {
                capability_id: "data.inspect".to_string(),
                version: "1.0.0".to_string()
            }),
            "同 ID 同版本必须被拒，不允许后注册者顶掉前一个"
        );
        assert_eq!(registry.len(), 1);
    }

    #[test]
    fn registry_rejects_malformed_and_self_contradictory_registrations() {
        let mut registry = CapabilityRegistry::new("2.0.0").unwrap();
        assert!(matches!(
            CapabilityRegistry::new("nightly"),
            Err(RegistrationError::MalformedVersion { .. })
        ));
        // 能力版本低于它要求的最低产品版本 ⇒ 自相矛盾。
        let descriptor = descriptor_for("x.y", "1.0.0", "L0", &[], &[]);
        assert_eq!(
            registry.register(
                Arc::new(DescriptorOnlyCapability::new(descriptor)),
                "3.0.0",
                Vec::new()
            ),
            Err(RegistrationError::DescriptorMismatch {
                key: "x.y".to_string(),
                declared: "1.0.0 < min 3.0.0".to_string()
            })
        );
        // 依赖自引用。
        let mut looping = StubCapability::new(descriptor_for("loop.one", "1.0.0", "L0", &[], &[]));
        looping.dependencies = vec!["loop.one".to_string()];
        assert_eq!(
            registry.register(Arc::new(looping), "1.0.0", Vec::new()),
            Err(RegistrationError::SelfDependency {
                capability_id: "loop.one".to_string()
            })
        );
        assert!(registry.is_empty());
    }

    #[test]
    fn enablement_follows_product_version_permissions_and_health() {
        let mut registry = CapabilityRegistry::new("2.0.0").unwrap();
        // 仅 1.x 产品可见。
        let visible =
            DescriptorOnlyCapability::new(descriptor_for("pfm.old", "2.0.0", "L0", &[], &[]));
        registry
            .register(Arc::new(visible), "1.0.0", Vec::new())
            .unwrap();
        // 需要额外可见性权限。
        let gated =
            DescriptorOnlyCapability::new(descriptor_for("pfm.gated", "1.0.0", "L0", &[], &[]));
        registry
            .register(Arc::new(gated), "1.0.0", vec!["admin:beta".to_string()])
            .unwrap();
        // 健康检查不通过。
        let broken =
            DescriptorOnlyCapability::new(descriptor_for("pfm.broken", "1.0.0", "L0", &[], &[]))
                .with_health(HealthStatus::Unavailable("缺少 jcmd".to_string()));
        registry
            .register(Arc::new(broken), "1.0.0", Vec::new())
            .unwrap();

        let ids: Vec<&str> = registry
            .enabled_for(&read_grant())
            .iter()
            .map(|descriptor| descriptor.capability_id.as_str())
            .collect();
        assert_eq!(
            ids,
            vec!["pfm.old"],
            "权限不足与 unhealthy 的能力都不得出现在清单里"
        );

        let admin = demo_grant(&["dataset.read", "admin:beta"], AutonomyLevel::A2, false);
        let ids: Vec<&str> = registry
            .enabled_for(&admin)
            .iter()
            .map(|descriptor| descriptor.capability_id.as_str())
            .collect();
        assert_eq!(ids, vec!["pfm.gated", "pfm.old"]);

        let report = registry.health_report();
        assert_eq!(report.len(), 3);
        assert!(report
            .iter()
            .any(|(id, _, health)| id == "pfm.broken" && !health.is_dispatchable()));
        assert!(!registry.is_compatible("pfm.old", "9.9.9"));
        assert!(registry.is_compatible("pfm.old", "2.0.0"));
        assert_eq!(
            registry.missing_dependencies("pfm.old", "2.0.0"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn unknown_capability_and_missing_dependency_are_distinct_refusals() {
        let mut registry = CapabilityRegistry::new("2.0.0").unwrap();
        let mut needs_other = StubCapability::new(descriptor_for(
            "pfm.needs",
            "1.0.0",
            "L0",
            &["dataset.read"],
            &["dataset_id"],
        ));
        needs_other.dependencies = vec!["pfm.absent".to_string()];
        registry
            .register(Arc::new(needs_other), "1.0.0", Vec::new())
            .unwrap();
        let router = Router::new(Arc::new(registry), 600, BTreeSet::new());
        let grant = read_grant();
        let ctx = issue_context(&grant, &business("req-1"));

        let absent = input_for("req-2", "pfm.ghost", "", Some("ds"), None, &[], 30);
        assert_eq!(
            router
                .precheck(&ctx, &absent)
                .err()
                .map(|error| error.code()),
            Some(ToolErrorCode::CapabilityNotFound)
        );
        let dependent = input_for("req-3", "pfm.needs", "", Some("ds"), None, &[], 30);
        assert_eq!(
            router
                .precheck(&ctx, &dependent)
                .err()
                .map(|error| error.code()),
            Some(ToolErrorCode::CapabilityDisabled),
            "依赖缺失要报「未启用」而不是「不存在」"
        );
    }

    #[test]
    fn explicit_version_unavailable_is_reported_as_version_unsupported() {
        let router = router_with(vec![descriptor_for(
            "pfm.cpu",
            "1.0.0",
            "L1",
            &["dataset.read"],
            &["window"],
        )]);
        let grant = read_grant();
        let ctx = issue_context(&grant, &business("req-1"));
        let input = input_for("req-1", "pfm.cpu", "9.0.0", Some("ds"), None, &[], 30);
        assert_eq!(
            router
                .precheck(&ctx, &input)
                .err()
                .map(|error| error.code()),
            Some(ToolErrorCode::SkillVersionUnsupported),
            "指定版本不可用时不得回落到最新版"
        );
        // 未指定版本时命中注册表内可用最高版本。
        let input = input_for("req-2", "pfm.cpu", "", Some("ds"), None, &[], 30);
        assert!(router.precheck(&ctx, &input).is_ok());
    }

    #[test]
    fn undeclared_parameters_and_missing_target_are_rejected_before_execution() {
        let stub = StubCapability::new(descriptor_for(
            "pfm.cpu",
            "1.0.0",
            "L1",
            &["dataset.read"],
            &["window"],
        ));
        let called = Arc::clone(&stub.called);
        let router = Router::new(
            Arc::new({
                let mut registry = CapabilityRegistry::new("2.0.0").unwrap();
                registry
                    .register(Arc::new(stub), "1.0.0", Vec::new())
                    .expect("注册成功");
                registry
            }),
            600,
            BTreeSet::new(),
        );
        let grant = read_grant();
        let ctx = issue_context(&grant, &business("req-1"));

        let smuggled = input_for(
            "req-1",
            "pfm.cpu",
            "",
            Some("ds"),
            None,
            &[("window", "10s"), ("as_root", "true")],
            30,
        );
        let error = router
            .precheck(&ctx, &smuggled)
            .err()
            .expect("未声明参数必须被拒");
        assert_eq!(error.code(), ToolErrorCode::InvalidInput);
        assert!(error.error().message.contains("as_root"));
        assert!(!called.load(Ordering::SeqCst), "拒绝必须发生在执行之前");

        let targetless = input_for("req-2", "pfm.cpu", "", None, None, &[("window", "10s")], 30);
        assert_eq!(
            router
                .precheck(&ctx, &targetless)
                .err()
                .map(|error| error.code()),
            Some(ToolErrorCode::InvalidInput)
        );
        assert!(!called.load(Ordering::SeqCst));
    }

    #[test]
    fn permission_gap_and_approval_gap_are_distinct_codes() {
        let router = router_with(vec![
            descriptor_for("pfm.read", "1.0.0", "L1", &["profile.analyze"], &["window"]),
            descriptor_for("pfm.act", "1.0.0", "L3", &["dataset.read"], &["window"]),
        ]);
        let grant = read_grant();
        let ctx = issue_context(&grant, &business("req-1"));

        let needs_permission = input_for(
            "req-1",
            "pfm.read",
            "",
            Some("ds"),
            None,
            &[("window", "10s")],
            30,
        );
        let error = router
            .precheck(&ctx, &needs_permission)
            .err()
            .expect("缺权限必须被拒");
        assert_eq!(error.code(), ToolErrorCode::PermissionDenied);
        assert!(
            !error.error().retryable,
            "PERMISSION_DENIED 不可重试（§14.3）"
        );

        let needs_approval = input_for(
            "req-2",
            "pfm.act",
            "",
            Some("ds"),
            None,
            &[("window", "10s")],
            30,
        );
        let error = router
            .precheck(&ctx, &needs_approval)
            .err()
            .expect("L3 未批必须被拒");
        assert_eq!(error.code(), ToolErrorCode::ApprovalRequired);

        // 批条到位后同一条能力可派发（批条只由人给出，路由器不会自造）。
        let approved = demo_grant(&["dataset.read"], AutonomyLevel::A2, true);
        let ctx = issue_context(&approved, &business("req-3"));
        let input = input_for(
            "req-3",
            "pfm.act",
            "",
            Some("ds"),
            None,
            &[("window", "10s")],
            30,
        );
        let target = router.precheck(&ctx, &input).expect("有批条即可派发");
        assert!(target.needs_approval, "仍需记录「这一步是审批过的」");
    }

    #[test]
    fn priority_never_bypasses_permission_or_approval() {
        let router = router_with(vec![descriptor_for(
            "pfm.act",
            "1.0.0",
            "L4",
            &["dataset.read"],
            &["window"],
        )]);
        let ctx = issue_context(&read_grant(), &business("req-1"));
        let mut input = input_for(
            "req-1",
            "pfm.act",
            "",
            Some("ds"),
            None,
            &[("window", "10s")],
            30,
        );
        input.execution.priority = jpa_contracts::tool::Priority::Critical;
        assert!(!input.execution.priority.bypasses_safety());
        assert_eq!(
            router
                .precheck(&ctx, &input)
                .err()
                .map(|error| error.code()),
            Some(ToolErrorCode::ApprovalRequired),
            "CRITICAL 优先级不得绕过 L4 审批（§15.3 末句）"
        );
    }

    #[test]
    fn effective_timeout_is_the_minimum_of_three_limits() {
        let descriptor = descriptor_for("pfm.cpu", "1.0.0", "L1", &["dataset.read"], &["window"]);
        let router = router_with(vec![descriptor.clone()]);
        // grant 预算 600s、契约上限 300s、平台上限 600s。
        let ctx = issue_context(&read_grant(), &business("req-1"));
        // 请求 5_000s 越过平台预算 ⇒ 显式拒绝（§6.2「不得自行提高上限」，
        // 静默夹取会让用户以为跑得了 5_000s）。
        let input = input_for(
            "req-1",
            "pfm.cpu",
            "",
            Some("ds"),
            None,
            &[("window", "10s")],
            5_000,
        );
        assert_eq!(
            router
                .precheck(&ctx, &input)
                .err()
                .map(|error| error.code()),
            Some(ToolErrorCode::ResourceLimitExceeded)
        );
        // 请求 450s 在平台预算内、但超契约上限 ⇒ 夹到 300s。
        let input = input_for(
            "req-1b",
            "pfm.cpu",
            "",
            Some("ds"),
            None,
            &[("window", "10s")],
            450,
        );
        let target = router.precheck(&ctx, &input).expect("契约内夹取不是拒绝");
        assert_eq!(target.effective_timeout_seconds, 300);
        let input = input_for(
            "req-2",
            "pfm.cpu",
            "",
            Some("ds"),
            None,
            &[("window", "10s")],
            45,
        );
        let target = router.precheck(&ctx, &input).unwrap();
        assert_eq!(target.effective_timeout_seconds, 45, "请求值更低时按请求值");
        assert_eq!(input.effective_timeout(&descriptor, 600), 45);
    }

    #[test]
    fn budget_above_ceiling_is_refused_as_resource_limit_exceeded() {
        let router = router_with(vec![descriptor_for(
            "pfm.cpu",
            "1.0.0",
            "L1",
            &["dataset.read"],
            &["window"],
        )]);
        // 请求超时高于平台预算（grant 600s）。
        let tight = AccessGrant::attest(
            "p",
            "test",
            ["dataset.read".to_string()],
            AutonomyLevel::A2,
            false,
            ResourceBudget {
                timeout_seconds: 10,
                max_memory_bytes: None,
                max_output_bytes: None,
            },
        );
        let ctx = issue_context(&tight, &business("req-1"));
        let input = input_for(
            "req-1",
            "pfm.cpu",
            "",
            Some("ds"),
            None,
            &[("window", "10s")],
            120,
        );
        let error = router
            .precheck(&ctx, &input)
            .err()
            .expect("越权预算必须被拒");
        assert_eq!(error.code(), ToolErrorCode::ResourceLimitExceeded);
        assert!(
            error.error().retryable,
            "RESOURCE_LIMIT_EXCEEDED 可重试（§14.3）"
        );
    }

    #[test]
    fn cancelled_context_never_reaches_a_capability() {
        let stub = StubCapability::new(descriptor_for(
            "pfm.cpu",
            "1.0.0",
            "L1",
            &["dataset.read"],
            &["window"],
        ));
        let called = Arc::clone(&stub.called);
        let router = Router::new(
            Arc::new({
                let mut registry = CapabilityRegistry::new("2.0.0").unwrap();
                registry
                    .register(Arc::new(stub), "1.0.0", Vec::new())
                    .expect("注册成功");
                registry
            }),
            600,
            BTreeSet::new(),
        );
        let grant = read_grant();
        let business = business("req-1");
        let cancellation = Cancellation::new();
        cancellation.cancel();
        assert!(cancellation.is_cancelled());
        let ctx = ExecutionContext::issue(&grant, &business, cancellation);
        let input = input_for(
            "req-1",
            "pfm.cpu",
            "",
            Some("ds"),
            None,
            &[("window", "10s")],
            30,
        );
        let output = router.dispatch_with(&ctx, &input);
        assert_eq!(output.status, ResultStatus::Cancelled);
        assert_eq!(
            output.error.as_ref().map(|error| error.code),
            Some(ToolErrorCode::ExecutionCancelled)
        );
        assert!(!called.load(Ordering::SeqCst), "取消后不得再打能力");
    }

    #[test]
    fn normalization_keeps_status_and_payload_consistent() {
        let router = router_with(vec![descriptor_for(
            "pfm.cpu",
            "1.0.0",
            "L1",
            &["dataset.read"],
            &["window"],
        )]);
        let input = input_for(
            "req-1",
            "pfm.cpu",
            "",
            Some("ds"),
            None,
            &[("window", "10s")],
            30,
        );

        // COMPLETED 却没有结果体 ⇒ 内部错误。
        let mut empty_completed = CapabilityOutput {
            request_id: input.request_id.clone(),
            task_id: "task-1".to_string(),
            status: ResultStatus::Completed,
            result: None,
            execution: empty_summary(),
            error: None,
        };
        let normalized = router.normalize("pfm.cpu", empty_summary(), empty_completed.clone());
        assert_eq!(normalized.status, ResultStatus::Failed);
        assert_eq!(
            normalized.error.as_ref().map(|error| error.code),
            Some(ToolErrorCode::InternalError)
        );

        // REJECTED 却带结果体 ⇒ 结果被剥掉（状态优先）。
        let result = empty_completed
            .result
            .clone()
            .unwrap_or_else(|| CapabilityResult {
                result_id: "r-9".to_string(),
                result_type: "stub".to_string(),
                summary: "s".to_string(),
                findings: Vec::new(),
                evidence_refs: Vec::new(),
                quality: ResultQuality {
                    status: "ACCEPTABLE".to_string(),
                    limitations: Vec::new(),
                },
            });
        empty_completed.result = Some(result);
        empty_completed.status = ResultStatus::Rejected;
        let normalized = router.normalize("pfm.cpu", empty_summary(), empty_completed);
        assert_eq!(normalized.status, ResultStatus::Rejected);
        assert!(normalized.result.is_none(), "非交付状态的结果体必须被剥离");

        // INCONCLUSIVE 允许没有结果体（有说明无结论）。
        let inconclusive = CapabilityOutput {
            status: ResultStatus::Inconclusive,
            result: None,
            ..CapabilityOutput {
                request_id: input.request_id.clone(),
                task_id: "task-1".to_string(),
                status: ResultStatus::Inconclusive,
                result: None,
                execution: empty_summary(),
                error: None,
            }
        };
        let normalized = router.normalize("pfm.cpu", empty_summary(), inconclusive);
        assert_eq!(normalized.status, ResultStatus::Inconclusive);
    }

    #[test]
    fn evidence_must_be_attested_by_the_platform() {
        let mut stub_outcome = CapabilityOutput {
            request_id: "req-1".to_string(),
            task_id: "task-1".to_string(),
            status: ResultStatus::Completed,
            result: None,
            execution: empty_summary(),
            error: None,
        };
        stub_outcome.result = Some(CapabilityResult {
            result_id: "r-1".to_string(),
            result_type: "stub".to_string(),
            summary: "带证据的结论".to_string(),
            findings: Vec::new(),
            evidence_refs: vec![attested_evidence("ev-1"), attested_evidence("ev-forged")],
            quality: ResultQuality {
                status: "ACCEPTABLE".to_string(),
                limitations: Vec::new(),
            },
        });
        let stub = StubCapability::new(descriptor_for(
            "pfm.cpu",
            "1.0.0",
            "L1",
            &["dataset.read"],
            &["window"],
        ));
        *stub.outcome.lock().expect("桩锁中毒") = Some(stub_outcome);
        let registry = {
            let mut registry = CapabilityRegistry::new("2.0.0").unwrap();
            registry
                .register(Arc::new(stub), "1.0.0", Vec::new())
                .expect("注册成功");
            registry
        };
        let router = Router::new(
            Arc::new(registry),
            600,
            ["ev-1".to_string()].into_iter().collect(),
        );
        let ctx = issue_context(&read_grant(), &business("req-1"));
        let input = input_for(
            "req-1",
            "pfm.cpu",
            "",
            Some("ds"),
            None,
            &[("window", "10s")],
            30,
        );
        let output = router.dispatch_with(&ctx, &input);
        assert_eq!(
            output.status,
            ResultStatus::Failed,
            "含未签发证据的结果必须整体拒绝"
        );
        assert_eq!(
            output.error.as_ref().map(|error| error.code),
            Some(ToolErrorCode::DataInvalid)
        );
        assert!(output
            .error
            .as_ref()
            .expect("有错误")
            .message
            .contains("ev-forged"));
    }

    fn attested_evidence(evidence_id: &str) -> jpa_contracts::tool::EvidenceRef {
        jpa_contracts::tool::EvidenceRef {
            evidence_id: evidence_id.to_string(),
            evidence_type: "metric".to_string(),
            source: jpa_contracts::tool::EvidenceSource {
                dataset_id: Some("ds".to_string()),
                recording_id: None,
            },
            method: None,
            metric: None,
            quality: jpa_contracts::tool::EvidenceQuality {
                status: "VALID".to_string(),
                precision: "STATISTICAL".to_string(),
            },
        }
    }

    #[test]
    fn descriptors_are_listed_by_id_then_version() {
        let registry = registry_with(vec![
            descriptor_for("pfm.b", "1.10.0", "L1", &[], &[]),
            descriptor_for("pfm.b", "1.2.0", "L1", &[], &[]),
            descriptor_for("pfm.a", "1.0.0", "L0", &[], &[]),
        ]);
        let listed: Vec<(String, String)> = registry
            .descriptors()
            .into_iter()
            .map(|descriptor| (descriptor.capability_id.clone(), descriptor.version.clone()))
            .collect();
        assert_eq!(
            listed,
            vec![
                ("pfm.a".to_string(), "1.0.0".to_string()),
                ("pfm.b".to_string(), "1.2.0".to_string()),
                ("pfm.b".to_string(), "1.10.0".to_string()),
            ],
            "遍历顺序必须确定，且版本按数值排"
        );
        // latest 取数值最高，不是字典序最高。
        let latest = registry.latest("pfm.b").expect("pfm.b 必须可查");
        assert_eq!(latest.capability.descriptor().version, "1.10.0");
    }

    /// 真出口：路由器打到 `jpa-application` 的导入服务，不经任何 mock。
    ///
    /// 内存模式服务刻意没有工作区存储（`import_service()` 直接报错），所以这条
    /// 用例断言的是「调用确实进了应用服务并且错误被规范化」——而不是桩返回值。
    #[test]
    fn router_calls_the_application_service_for_real() {
        let service = Arc::new(ephemeral_service());
        let capability = Arc::new(DatasetInspectCapability::from_service(Arc::clone(&service)));
        let mut registry = CapabilityRegistry::new("2.0.0").unwrap();
        registry
            .register(capability, "1.0.0", Vec::new())
            .expect("注册成功");
        let router = Router::new(Arc::new(registry), 600, BTreeSet::new());
        let ctx = issue_context(&read_grant(), &business("req-real"));
        let input = input_for(
            "req-real",
            DatasetInspectCapability::ID,
            "",
            Some(&jpa_kernel::DatasetId::nil().to_string()),
            None,
            &[("dataset_id", &jpa_kernel::DatasetId::nil().to_string())],
            5,
        );
        let output = router.dispatch_with(&ctx, &input);
        assert_eq!(output.status, ResultStatus::Failed);
        let error = output.error.expect("内存模式必须给出明确拒绝理由");
        assert_eq!(error.code, ToolErrorCode::InternalError);
        assert!(
            error.message.contains("内存模式") || error.message.contains("ephemeral"),
            "错误要透传应用服务的原话：{}",
            error.message
        );

        // 非法数据集标识在进入服务之前就被拒（DATASET_NOT_FOUND 而非崩溃）。
        let input = input_for(
            "req-bad",
            DatasetInspectCapability::ID,
            "",
            Some("not-a-uuid"),
            None,
            &[("dataset_id", "not-a-uuid")],
            5,
        );
        let output = router.dispatch(&read_grant(), &business("req-bad"), &input);
        assert_eq!(
            output.error.map(|error| error.code),
            Some(ToolErrorCode::DatasetNotFound)
        );
    }

    fn ephemeral_service() -> jpa_application::ApplicationService {
        use jpa_application::{load_config, AppConfig, ApplicationService, ServiceOptions};
        let mut loaded = load_config(&[]).expect("内置默认层必须可装载");
        loaded.config = AppConfig::default();
        ApplicationService::bootstrap(
            &loaded,
            ServiceOptions::new("agent-core", "test").ephemeral(),
        )
        .expect("内存模式服务必须可构建")
    }

    #[test]
    fn registry_descriptors_carry_the_twelve_contract_fields() {
        let registry = registry_with(vec![descriptor_for(
            "pfm.gc",
            "1.0.0",
            "L1",
            &["dataset.read"],
            &["window"],
        )]);
        let descriptor = registry.descriptor("pfm.gc", "1.0.0").expect("必须命中");
        assert_eq!(ToolDescriptor::CONTRACT_FIELDS.len(), 12);
        assert_eq!(descriptor.declared_parameters(), vec!["window".to_string()]);
        assert!(descriptor.declares_error(ToolErrorCode::InvalidInput));
        assert!(!descriptor.declares_error(ToolErrorCode::JvmUnsupported));
        assert!(descriptor.audit_policy.required, "审计策略必须随契约下发");
    }

    /// §19.5 三入口一致性的前置条件：健康度必须有一枚单点词表。
    ///
    /// 只断言 `Debug` 形态（`Degraded("x")`）会把呈现口径绑死在标准库实现上，而 CLI 与
    /// Desktop 各自 `format!("{_:?}")` 时看着一致、实际没有可对账的字符串。
    #[test]
    fn health_status_has_a_single_label_vocabulary() {
        assert_eq!(HealthStatus::Healthy.label(), "healthy");
        assert_eq!(HealthStatus::Degraded("缺 jcmd".into()).label(), "degraded");
        assert_eq!(
            HealthStatus::Unavailable("无库表".into()).label(),
            "unavailable"
        );
        assert_eq!(HealthStatus::Healthy.detail(), None);
        assert_eq!(
            HealthStatus::Degraded("缺 jcmd".into()).detail(),
            Some("缺 jcmd")
        );
        assert_eq!(HealthStatus::Healthy.disclose(), "healthy");
        assert_eq!(
            HealthStatus::Unavailable("无库表".into()).disclose(),
            "unavailable:无库表"
        );
        // 不可派发的一枚必须能在标签上读出来（§23.1 退出码 6 的判据来源）。
        assert!(!HealthStatus::Unavailable("无库表".into()).is_dispatchable());
        assert!(HealthStatus::Degraded("缺 jcmd".into()).is_dispatchable());
    }
}
