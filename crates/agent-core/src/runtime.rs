//! Skill 生命周期的平台侧装配（06-003 §5.1~§5.2、§12.3~§12.5；WP-P9-007/008，Stage 6）。
//!
//! # 这一层存在的唯一理由：O10
//!
//! `jpa-agent-skill::invocation` 只定义五个口子（catalog / router / gate / executor /
//! auditor），刻意不含任何判定——因为 [`AccessGrant`] 与 [`ExecutionContext`] 只能由
//! 可信侧构造（`AccessGrant::attest` 与 `ExecutionContext::issue` 都是 `pub(crate)`）。
//! 本模块把五个口子接到平台既有设施上：
//!
//! ```text
//! SkillCatalog   ← jpa-agent-skill::registry（随码十 Skill + 部署目录可选追加）
//! CapabilityRouter ← skills::SKILL_CAPABILITIES ∩ guard::ToolAllowList
//! PermissionGate ← guard::SecurityGate::attest（逐能力签发凭证，暂存待执行段消费）
//! SkillExecutor  ← tools::Router::dispatch（19 条真出口，零 mock）
//! AuditRecorder  ← jpa-audit::AuditSink（与三入口同一条哈希链）
//! ```
//!
//! # 凭证为什么要过一道暂存
//!
//! 生命周期把 permission 与 execute 分成两个 trait 注入（Skill 框架不能自带闸门），
//! 于是「执行段拿到了什么授权」必须有明确来源。这里的选择是**一次性凭证金库**：
//! 闸门签发的 [`AccessGrant`] 按 `request_id` 暂存，执行段取出即删除；取不到就拒。
//! 这让「绕开 permission 直接调 executor」在运行时必然失败（用例
//! `executor_refuses_without_a_grant`），而不只是文档上不允许。
//!
//! # 多能力 Skill 的重放问题
//!
//! `SecurityGate` 第 1 步按 `ask.request_id` 判重放（§5.5）。一个 Skill 声明 3~4 条
//! 能力，若逐条 attest 都沿用同一个 `request_id`，第二条起全被判成重放。这里的口径是
//! `{invocation_request_id}#{capability_id}`：幂等键仍然是同一次调用，但每条能力各有
//! 一份申请，重放判据按「同一能力的第二次申请」生效。
//!
//! [`AccessGrant`]: crate::tools::AccessGrant

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use jpa_agent_skill::invocation::{
    AuditRecorder, CapabilityRouter, InvocationContext, InvocationOutcome, InvocationPipeline,
    InvocationTrace, PermissionGate, RawOutcome, Rejection, RouteTarget, SkillCatalog,
    SkillExecutor, SkillRequest,
};
use jpa_agent_skill::loader::{load_tree, LoadError, LoadedSkill};
use jpa_agent_skill::manifest::{risk_requires_approval, SkillManifest};
use jpa_agent_skill::registry::{RegistryError, SkillRegistry};
use jpa_agent_skill::validator::{ReferenceIndex, SkillValidator};
use jpa_audit::{AuditAction, AuditEvent, AuditOutcome, AuditSink};
use jpa_contracts::tool::{ResultStatus, ToolErrorCode};
use jpa_domain::agent::{AutonomyLevel, ResourceBudget};
use jpa_kernel::Timestamp;
use jpa_security::approval::ApprovalStore;
use jpa_security::policy::EnvironmentLevel;
use jpa_security::Capability as SecurityCapability;
use jpa_security::EnvironmentProfile;

use crate::evidence::{EvidenceLedger, EvidenceRecord};
use crate::guard::{GateDenial, OperationAsk, SecurityGate, Subject, ToolAllowList};
use crate::skills::{self, SKILL_CAPABILITIES};
use crate::tools::{
    AccessGrant, BusinessContext, CapabilityRegistry, DatasetInspectCapability, RegistrationError,
    Router,
};

/// 平台装配的产品版本线。
///
/// Skill manifest 的 `compatibility.product.min_version` 是 `2.0.0`（P9 交付的目标
/// 版本），而 workspace 版本号要到 Stage 8 才 bump。两者不同源时**以 manifest 为准**
/// 显式声明：`SkillValidator` 与能力注册表都用这个数，不由 `ApplicationService::version()`
/// 推导——否则 Stage 6~7 期间十个 Skill 全部校验判红，只能靠改 manifest 变绿，那是把
/// 测试写在实现里。Stage 8 bump 完成后本常量与产品版本同源（偏差在入口文档登记）。
pub const SKILL_PRODUCT_VERSION: &str = "2.0.0";

/// 平台侧超时上限（秒）：既是 `Router` 的第三重取小，也是主体的预算天花板。
///
/// 组织默认策略另有 300s 的时长上限（`jpa-security`），这里取 3600 只表示
/// 「Agent 面不再额外收紧」，不代表能力可以跑一小时——生效值永远是三重取小的结果。
pub const PLATFORM_MAX_SECONDS: u64 = 3600;

/// 随码十 Skill 引用的全部能力（19 条 + `data.inspect`，供引用索引与白名单共用）。
#[must_use]
pub fn routable_capability_ids() -> Vec<&'static str> {
    SKILL_CAPABILITIES
        .iter()
        .map(|spec| spec.id)
        .chain(std::iter::once(DatasetInspectCapability::ID))
        .collect()
}

/// Skill 面的工具白名单。
///
/// **必须并集**而不是 `ToolAllowList::from_pfm_domains()`：PFM-01~12 表声明的能力 ID
/// 与 POC-16 冻结的 19 能力表只重合 3 条，直接用 PFM 表会让闸门在第 2 步
/// （[`GateDenial::NotAllowListed`]）把其余 16 条全判红。这不是「白名单太严」的实现
/// 麻烦，而是两份清单本来就在回答两个问题（§11.1 的规划面 vs §12.5 的 Skill 调用面），
/// 因此登记为偏差（入口文档 Stage 6 节），并保留「PFM 表仍在白名单内」这一半事实。
#[must_use]
pub fn skill_allow_list() -> ToolAllowList {
    let mut list = ToolAllowList::from_pfm_domains();
    for capability_id in routable_capability_ids() {
        list.admit(capability_id);
    }
    list
}

/// 能力 → `jpa-security` 的能力分类（策略引擎与审批判据的输入）。
///
/// 只有两条需要区分：枚举 JVM 进程与读 JVM 属性在安全侧是独立能力（各有审批面），
/// 其余 17 条都落在「读离线文件 / 读已落库产物」这一档——Skill 面不触发在线采集，
/// 触发在线采集的那两条已经由 [`skills::CapabilitySpec::online`] 标出并在闸门第 7 步
/// 单独判。`report.export` 会写文件，但安全侧没有「写文件」分类，按最接近的
/// `ReadOfflineFile` 记并在审计里以 `DataExport` 动作体现（不假装存在一个更严的分类）。
#[must_use]
pub fn security_capability_for(capability_id: &str) -> SecurityCapability {
    match capability_id {
        "jvm.inspect" => SecurityCapability::ListJvmProcesses,
        "jvm.compatibility" => SecurityCapability::ReadJvmProperties,
        _ => SecurityCapability::ReadOfflineFile,
    }
}

/// 风险档 → 申请自主等级（§16.1）。
///
/// 需要在线采集的能力申请 A2（「低风险采集」），其余申请 A1（只读查询）。默认主体
/// 授予 A1，因此在线采集臂在 [`Subject::allowing_online_collection`] 之外还需要平台
/// 显式把授予值抬到 A2——两处都由平台侧配置决定，Agent 无法自称（O9）。
#[must_use]
pub const fn autonomy_required_for(online: bool) -> AutonomyLevel {
    if online {
        AutonomyLevel::A2
    } else {
        AutonomyLevel::A1
    }
}

/// 运行时配置。
#[derive(Debug, Clone)]
pub struct RuntimeOptions {
    /// 产品版本线（校验器与能力注册表共用）
    pub product_version: String,
    /// 审计主体
    pub principal: String,
    /// 入口标识（`cli` / `desktop` / `skill`）
    pub entry: String,
    /// 主体持有的 §9.2 权限集
    pub permissions: Vec<String>,
    /// 平台授予的自主等级（不是申请值）
    pub granted_autonomy: AutonomyLevel,
    /// 是否放开在线采集面（平台侧配置，Agent 不可自称）
    pub online_collection_allowed: bool,
    /// 环境等级（`None` = 未确认）。
    ///
    /// 这不是一个可选装饰：策略引擎 §3.4「环境未知不得当成开发环境」会在第 11 步
    /// 直接拒掉一切触及目标 JVM 的在线操作。因此采集面与等级必须**成对**给出
    /// （见 [`RuntimeOptions::allowing_collection`]）——只放开采集却不声明等级，
    /// 结果是调用方看到一条与采集权无关的拒绝，那是误导而不是保守。
    pub environment_level: Option<EnvironmentLevel>,
    /// 平台超时上限（秒）
    pub platform_max_seconds: u64,
    /// 追加装载 Skill 的目录（`None` = 只用随码十 Skill）
    pub skills_dir: Option<PathBuf>,
}

impl RuntimeOptions {
    /// 默认档：随码十 Skill + 全部 §9.2 权限 + A1 + 不放开在线采集。
    #[must_use]
    pub fn local() -> Self {
        Self {
            product_version: SKILL_PRODUCT_VERSION.to_string(),
            principal: "skill-runtime".to_string(),
            entry: "skill".to_string(),
            permissions: jpa_agent_skill::validator::SKILL_PERMISSION_IDS
                .iter()
                .copied()
                .map(String::from)
                .collect(),
            granted_autonomy: AutonomyLevel::AGENT_SELF_CEILING,
            online_collection_allowed: false,
            environment_level: None,
            platform_max_seconds: PLATFORM_MAX_SECONDS,
            skills_dir: None,
        }
    }

    /// 平台侧放开采集面（`jvm-inspection` 的在线臂）。
    ///
    /// 这是**平台配置**而不是调用参数：`InvocationContext` 与 `SkillRequest` 里都没有
    /// 这两个开关，外部 Agent 拿不到它们（O9/O10）。环境等级必须一起给——按 §3.4，
    /// 等级未确认时在线操作一律被拒，只放开采集面会造成一条看不懂的拒绝。
    #[must_use]
    pub fn allowing_collection(mut self, environment_level: EnvironmentLevel) -> Self {
        self.online_collection_allowed = true;
        self.environment_level = Some(environment_level);
        // 在线采集落在 A2（低风险采集）；授予值不越过平台档位。
        if self.granted_autonomy < AutonomyLevel::A2 {
            self.granted_autonomy = AutonomyLevel::A2;
        }
        self
    }
}

/// 装配失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeError {
    /// 能力注册表构造失败（产品版本号非法或 ID 重复声明）。
    Capability(RegistrationError),
    /// Skill 装载失败（manifest / SKILL.md 语法或目录名不一致）。
    Load(LoadError),
    /// Skill 入库被拒（校验未过或版本静默覆盖）。
    Register(RegistryError),
}

impl RuntimeError {
    /// 披露文案。
    #[must_use]
    pub fn disclose(&self) -> String {
        match self {
            RuntimeError::Capability(error) => format!("能力注册表装配失败：{error:?}"),
            RuntimeError::Load(error) => format!("Skill 装载失败：{}", error.disclose()),
            RuntimeError::Register(error) => format!("Skill 入库被拒：{}", error.disclose()),
        }
    }

    /// 契约错误码。
    #[must_use]
    pub const fn code(&self) -> ToolErrorCode {
        match self {
            RuntimeError::Capability(_) => ToolErrorCode::InternalError,
            RuntimeError::Load(_) => ToolErrorCode::InvalidInput,
            RuntimeError::Register(_) => ToolErrorCode::SkillVersionUnsupported,
        }
    }
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.disclose())
    }
}

impl std::error::Error for RuntimeError {}

/// 装载失败直接归入装配失败（`load_skills` 的两条来源都返回 [`LoadError`]）。
impl From<LoadError> for RuntimeError {
    fn from(error: LoadError) -> Self {
        RuntimeError::Load(error)
    }
}

/// 本次调用的目标锚点（由 [`SkillRuntime::run`] 从业务参数投影）。
///
/// 为什么不在 `PermissionGate::check` 里现算：该接口的签名是
/// `(context, skill, targets)`——**没有**参数表。闸门需要数据集来签发作用域受限的
/// 凭证，而参数只有调用方有。因此由 `run` 在进链之前投影一次并暂存，permission 与
/// execute 读同一份，避免出现「闸门按数据集 A 批、执行段跑数据集 B」。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Anchors {
    dataset: Option<String>,
    jvm: Option<String>,
    /// 被当成锚点用掉的参数名（据此区分「参数没生效」与「参数变成了目标」）
    consumed: BTreeSet<String>,
}

/// 平台侧的内部状态（五个口子共用同一个 `Arc`，凭证因此可对账）。
struct Inner {
    capabilities: Arc<CapabilityRegistry>,
    skills: SkillRegistry,
    gate: SecurityGate,
    options: RuntimeOptions,
    /// 运行环境画像（**由服务给出**，见 [`SkillRuntime::new`]）
    environment: EnvironmentProfile,
    /// 审计汇（与三入口同一条哈希链，由 `ApplicationService` 提供）
    sink: Arc<dyn AuditSink>,
    /// `request_id` → 逐能力签发的凭证（取出即删）
    grants: Mutex<BTreeMap<String, Vec<(String, AccessGrant)>>>,
    /// `request_id` → 目标锚点（`run` 结束时清除）
    anchors: Mutex<BTreeMap<String, Anchors>>,
    /// 生命周期轨迹副本（审计汇之外留一份可查询面，供三入口对账用例读）
    trails: Mutex<Vec<InvocationTrace>>,
}

/// Skill 运行时：把十个 Skill 端到端接到 19 条真出口上。
pub struct SkillRuntime {
    inner: Arc<Inner>,
    pipeline: InvocationPipeline,
}

impl std::fmt::Debug for SkillRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SkillRuntime")
            .field("capabilities", &self.inner.capabilities.len())
            .field("skills", &self.inner.skills.len())
            .field("entry", &self.inner.options.entry)
            .finish_non_exhaustive()
    }
}

impl SkillRuntime {
    /// 装配运行时。
    ///
    /// `service` 提供两件事：能力真出口（19 条都闭包持有它）与审批/审计单例
    /// ——闸门复用同一个 `Arc<dyn ApprovalStore>` 与同一条审计哈希链，不自建第二套
    /// （O10 + C3）。
    pub fn new(
        service: &Arc<jpa_application::ApplicationService>,
        options: RuntimeOptions,
    ) -> Result<Self, RuntimeError> {
        let capabilities = Arc::new(
            skills::build_capability_registry(service, &options.product_version)
                .map_err(RuntimeError::Capability)?,
        );
        let references = ReferenceIndex::new().with_capabilities(routable_capability_ids());
        let mut skills = SkillRegistry::new(SkillValidator::new(
            references.clone(),
            options.product_version.clone(),
        ));
        for loaded in load_skills(&options)? {
            skills
                .register(loaded.manifest)
                .map_err(RuntimeError::Register)?;
        }
        let sink: Arc<dyn AuditSink> = Arc::clone(service.secured_audit_log().sink());
        let gate = SecurityGate::new(
            skill_allow_list(),
            service.approval_store() as Arc<dyn ApprovalStore>,
            Arc::clone(&sink),
        );
        let inner = Arc::new(Inner {
            capabilities,
            skills,
            gate,
            environment: service.security_environment(),
            options,
            sink,
            grants: Mutex::new(BTreeMap::new()),
            anchors: Mutex::new(BTreeMap::new()),
            trails: Mutex::new(Vec::new()),
        });
        let pipeline = InvocationPipeline::new(
            Arc::new(SkillValidator::new(
                references,
                inner.options.product_version.clone(),
            )),
            Arc::clone(&inner) as Arc<dyn SkillCatalog>,
            Arc::clone(&inner) as Arc<dyn CapabilityRouter>,
            Arc::clone(&inner) as Arc<dyn PermissionGate>,
            Arc::clone(&inner) as Arc<dyn SkillExecutor>,
            Arc::clone(&inner) as Arc<dyn AuditRecorder>,
        );
        Ok(Self { inner, pipeline })
    }

    /// 默认档装配（随码十 Skill，不放开采集面）。
    pub fn local(service: &Arc<jpa_application::ApplicationService>) -> Result<Self, RuntimeError> {
        Self::new(service, RuntimeOptions::local())
    }

    /// 走完六个步骤（唯一入口：目标锚点的投影与清理都挂在这里）。
    ///
    /// 刻意不提供「跳过 validate 直接 execute」的 API——`InvocationPipeline` 的五个
    /// 口子虽然各自是 trait 对象，但凭证金库只对 `run` 路径有效。
    pub fn run(&self, context: &InvocationContext, request: &SkillRequest) -> InvocationOutcome {
        let anchors = anchors_of(&request.arguments);
        self.inner
            .anchors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(request.request_id.clone(), anchors);
        let outcome = self.pipeline.run(context, request);
        let mut anchors = self
            .inner
            .anchors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        anchors.remove(&request.request_id);
        // 被拦在 permission 之前时金库里不会有凭证，但「闸门签发后执行段报错」的
        // 残票必须清掉——留在账上等于给同 request_id 的第二次调用留下可用的旧授权。
        self.inner
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&request.request_id);
        drop(anchors);
        outcome
    }

    /// 已记录的调用轨迹（与审计汇同源，用例据此断言「拒绝也留痕」）。
    #[must_use]
    pub fn trails(&self) -> Vec<InvocationTrace> {
        self.inner
            .trails
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// 已装载的 Skill ID（升序）。
    #[must_use]
    pub fn skill_ids(&self) -> Vec<String> {
        self.inner
            .skills
            .discover()
            .iter()
            .map(|registered| registered.manifest.skill.id.clone())
            .collect()
    }

    /// 能力注册表。
    #[must_use]
    pub fn capabilities(&self) -> &Arc<CapabilityRegistry> {
        &self.inner.capabilities
    }

    /// Skill 注册表。
    #[must_use]
    pub fn skills(&self) -> &SkillRegistry {
        &self.inner.skills
    }

    /// 配置。
    #[must_use]
    pub fn options(&self) -> &RuntimeOptions {
        &self.inner.options
    }

    /// 待消费凭证数（用例断言「执行段取走即删」）。
    #[must_use]
    pub fn pending_grants(&self, request_id: &str) -> usize {
        self.inner
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(request_id)
            .map_or(0, Vec::len)
    }

    /// 执行口子的直接视图。
    ///
    /// 唯一用途是让负例用例得以绕过 `run` 直接调 `execute`，从而**在运行时**证明
    /// 「绕开闸门必然拿不到凭证」。把它当成逃生通道是错的：这条路没有锚点也没有
    /// 凭证，`execute` 只会返回 `PermissionDenied`（用例
    /// `executor_refuses_without_a_grant`）。
    #[must_use]
    pub fn executor(&self) -> Arc<dyn SkillExecutor> {
        Arc::clone(&self.inner) as Arc<dyn SkillExecutor>
    }

    /// 权限口子的直接视图（与 [`Self::executor`] 同理，供「先判定后改参数」的负例用）。
    #[must_use]
    pub fn gate(&self) -> Arc<dyn PermissionGate> {
        Arc::clone(&self.inner) as Arc<dyn PermissionGate>
    }
}

/// 装载 Skill：随码十份 + 可选部署目录。
///
/// 目录里的同名同版本条目会撞 [`RegistryError::Conflict`]（版本不可静默覆盖），
/// 这是想要的行为而不是缺陷：部署面覆盖随码内容必须显式换版本，否则「装了哪十个」
/// 变成运行期才知道的谜。
fn load_skills(options: &RuntimeOptions) -> Result<Vec<LoadedSkill>, LoadError> {
    let mut loaded = jpa_agent_skill::shipped::load()?;
    if let Some(dir) = &options.skills_dir {
        loaded.extend(load_tree(dir)?);
    }
    Ok(loaded)
}

/// 业务参数 → 目标锚点。
///
/// 主数据集的取值顺序 `dataset_id` → `dataset_id_a`：后者只在
/// `jpa.performance-regression` 里出现（冻结 manifest 用的就是 a/b 两名），把它认成
/// 主侧是「A 是基线侧还是被测侧」的最小歧义选择——manifest 的 `SKILL.md` 里写明
/// A 为当前侧、B 为对照侧，本层按同一口径投影。
fn anchors_of(arguments: &BTreeMap<String, String>) -> Anchors {
    let mut consumed = BTreeSet::new();
    let mut dataset = None;
    for key in ["dataset_id", "dataset_id_a"] {
        if let Some(value) = arguments.get(key) {
            dataset = Some(value.clone());
            consumed.insert(key.to_string());
            break;
        }
    }
    let jvm = arguments.get("jvm_instance_id").cloned();
    if jvm.is_some() {
        consumed.insert("jvm_instance_id".to_string());
    }
    Anchors {
        dataset,
        jvm,
        consumed,
    }
}

impl Inner {
    /// 由调用上下文组主体（授权面全部来自平台配置，不来自请求）。
    fn subject(&self, context: &InvocationContext) -> Subject {
        let mut subject =
            Subject::local(self.options.principal.clone(), self.options.entry.clone())
                .with_permissions(self.options.permissions.clone())
                .allowing_online_collection(self.options.online_collection_allowed)
                .with_granted_autonomy(self.options.granted_autonomy);
        subject.agent_id = context.agent_id.clone();
        // 画像来自服务，不来自请求：`read_offline_file` 一类判据要求「与目标进程同用户」，
        // 那是部署事实。让调用方能自报它，等于把策略引擎的第 11 步变成可填写的表格。
        subject.environment = self.environment.clone();
        // 等级同样是平台声明：`None` 走 §3.4 的保守分支（在线操作一律被拒），
        // Agent 侧无论给什么参数都改不了它。
        subject.environment_level = self.options.environment_level;
        subject.platform_budget = ResourceBudget {
            timeout_seconds: self.options.platform_max_seconds,
            max_memory_bytes: None,
            max_output_bytes: None,
        };
        subject
    }

    fn anchors(&self, request_id: &str) -> Option<Anchors> {
        self.anchors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(request_id)
            .cloned()
    }

    fn deny(denial: GateDenial, capability_id: &str) -> Rejection {
        Rejection {
            code: denial.code(),
            reason: format!("{}（能力 {capability_id}）", denial.disclose()),
        }
    }
}

impl SkillCatalog for Inner {
    fn resolve(&self, skill_id: &str, version: Option<&str>) -> Option<SkillManifest> {
        let registered = match version {
            Some(version) => self.skills.get(skill_id, version)?,
            None => self.skills.latest(skill_id)?,
        };
        Some(registered.manifest.clone())
    }
}

impl CapabilityRouter for Inner {
    /// 路由判据 = 能力注册表已启用（按产品版本） ∩ 白名单已列入（按 §11.1/§12.5）。
    ///
    /// 两份清单都要问：注册表回答「这条能力在当前产品版本下存在吗」，白名单回答
    /// 「部署有没有把它开放给 Agent 调用」。只问前者会让部署裁剪形同虚设。
    fn route(&self, capability_id: &str) -> Option<RouteTarget> {
        let spec = skills::spec_of(capability_id)?;
        self.capabilities.latest(capability_id)?;
        if !self.gate.allow_list().allows(capability_id) {
            return None;
        }
        let descriptor = skills::descriptor_of(spec);
        Some(RouteTarget {
            capability_id: capability_id.to_string(),
            version: descriptor.version,
            requires_approval: risk_requires_approval(&descriptor.risk_level),
        })
    }
}

impl PermissionGate for Inner {
    /// 逐能力过闸门，签发一份份凭证暂存。
    ///
    /// 任一条被拒就整体拒绝并清空暂存：一半凭证可用比全部不可用更危险——它让
    /// 执行段可以「先跑通的那几条」出一个看起来完整的 Skill 结果。
    fn check(
        &self,
        context: &InvocationContext,
        skill: &SkillManifest,
        targets: &[RouteTarget],
    ) -> Result<(), Rejection> {
        let Some(anchors) = self.anchors(&context.request_id) else {
            return Err(Rejection {
                code: ToolErrorCode::InvalidInput,
                reason: format!(
                    "Skill {} 的调用没有目标锚点：必须经 SkillRuntime::run 进入（§12.4 的可信上下文由平台构造）",
                    skill.skill.id
                ),
            });
        };
        let subject = self.subject(context);
        let now = Timestamp::now();
        let mut issued: Vec<(String, AccessGrant)> = Vec::with_capacity(targets.len());
        for target in targets {
            let Some(spec) = skills::spec_of(&target.capability_id) else {
                self.clear_grants(&context.request_id);
                return Err(Rejection {
                    code: ToolErrorCode::CapabilityNotFound,
                    reason: format!(
                        "能力 {} 不在 19 能力表内，无法组闸门申请",
                        target.capability_id
                    ),
                });
            };
            let descriptor = skills::descriptor_of(spec);
            let mut required_permissions = descriptor.required_permissions.clone();
            // Skill 自己声明的权限也一并核：manifest.permissions ⊆ 主体权限集才允许
            // 调用（§9.2 的「Skill 不得申请未持有的权限」在平台侧的落点）。
            for permission in &skill.skill.permissions {
                if !required_permissions.iter().any(|held| held == permission) {
                    required_permissions.push(permission.clone());
                }
            }
            let ask = OperationAsk {
                request_id: format!("{}#{}", context.request_id, target.capability_id),
                capability_id: target.capability_id.clone(),
                security_capability: security_capability_for(&target.capability_id),
                required_permissions,
                risk_level: descriptor.risk_level.clone(),
                autonomy_required: autonomy_required_for(spec.online),
                target_jvm: anchors.jvm.clone(),
                dataset_id: anchors.dataset.clone(),
                task_id: None,
                budget: ResourceBudget {
                    timeout_seconds: grant_seconds(spec, &skill.skill.execution),
                    max_memory_bytes: Some(
                        skill
                            .skill
                            .resources
                            .max_memory_mb
                            .saturating_mul(1_048_576),
                    ),
                    max_output_bytes: descriptor.resource_budget.max_output_bytes,
                },
                requires_online_collection: spec.online,
                instrumentation: false,
                path: None,
                approval_brief: None,
            };
            match self.gate.attest(&now, &subject, &ask) {
                Ok(grant) => issued.push((target.capability_id.clone(), grant)),
                Err(denial) => {
                    self.clear_grants(&context.request_id);
                    return Err(Inner::deny(denial, &target.capability_id));
                }
            }
        }
        self.grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(context.request_id.clone(), issued);
        Ok(())
    }
}

impl Inner {
    fn clear_grants(&self, request_id: &str) {
        self.grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(request_id);
    }
}

impl SkillExecutor for Inner {
    /// 逐能力派发真出口，把多份产物聚合成一个 Skill 结果。
    ///
    /// 聚合口径是**不利的一个**（worst-wins）：三条能力里有一条 `PARTIAL`，整个
    /// Skill 就不能报 `COMPLETED`。取平均或取第一个会在报告侧造出「整体没问题」的
    /// 错觉，而那正是 §6.4 状态八态要防的事。
    fn execute(
        &self,
        context: &InvocationContext,
        skill: &SkillManifest,
        targets: &[RouteTarget],
        arguments: &BTreeMap<String, String>,
    ) -> Result<RawOutcome, Rejection> {
        // 凭证取出即消费：没有凭证 = 没经过闸门，凭证条数不符 = 闸门结果被改过。
        //
        // 这条检查排在锚点之前，顺序是有意的：绕开 `run` 直接调执行口子时，两件事
        // 同时缺失，而要先报的那条是「你没被授权」——把「缺锚点」报成第一个错误，
        // 会让调用方以为补上参数就能执行（O10 要防的正是这种读法）。
        let Some(issued) = self
            .grants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&context.request_id)
        else {
            return Err(Rejection {
                code: ToolErrorCode::PermissionDenied,
                reason: format!(
                    "Skill {} 的执行段没有可消费的授权凭证：判定必须发生在执行之前（O10）",
                    skill.skill.id
                ),
            });
        };
        if issued.len() != targets.len() {
            return Err(Rejection {
                code: ToolErrorCode::PermissionDenied,
                reason: format!(
                    "授权凭证 {} 份与路由目标 {} 份不一致，拒绝执行",
                    issued.len(),
                    targets.len()
                ),
            });
        }
        let Some(anchors) = self.anchors(&context.request_id) else {
            return Err(Rejection {
                code: ToolErrorCode::InvalidInput,
                reason: format!("Skill {} 的执行段拿不到目标锚点", skill.skill.id),
            });
        };
        let mut disclosure: Vec<String> = Vec::new();
        // 证据由平台签发（§6.5 末句）：先按本次调用的锚点记账，再交给路由器验签。
        let mut ledger = EvidenceLedger::new();
        let mut issued_evidence: Vec<serde_json::Value> = Vec::new();
        for anchor in anchors.facts() {
            ledger
                .record(EvidenceRecord::observed(
                    anchor.evidence_id.clone(),
                    anchor.evidence_type.clone(),
                    anchor.source_ref.clone(),
                ))
                .map_err(|error| Rejection {
                    code: ToolErrorCode::InternalError,
                    reason: error.disclose(),
                })?;
            issued_evidence.push(serde_json::json!({
                "evidence_id": anchor.evidence_id,
                "evidence_type": anchor.evidence_type,
                "source_ref": anchor.source_ref,
            }));
            disclosure.push(format!(
                "平台已签发证据 {}（{} ← {}）：能力侧不自报证据 ID",
                anchor.evidence_id, anchor.evidence_type, anchor.source_ref
            ));
        }
        let router = Router::new(
            Arc::clone(&self.capabilities),
            self.options.platform_max_seconds,
            ledger.attested_ids(),
        );
        let business = BusinessContext {
            request_id: context.request_id.clone(),
            task_id: None,
            agent_id: context.agent_id.clone(),
            investigation_id: None,
        };
        let mut sides = serde_json::Map::new();
        let mut worst = ResultStatus::Completed;
        for (capability_id, grant) in issued {
            let spec = skills::spec_of(&capability_id).ok_or_else(|| Rejection {
                code: ToolErrorCode::CapabilityNotFound,
                reason: format!("能力 {capability_id} 不在 19 能力表内"),
            })?;
            for key in unfed_arguments(&capability_id, arguments, &anchors.consumed) {
                disclosure.push(format!(
                    "{capability_id}：参数 {key} 既不是该能力的声明入参、也没被当作目标锚点，本次未生效"
                ));
            }
            let input = skills::capability_input(
                format!("{}#{}", context.request_id, capability_id),
                &capability_id,
                anchors.dataset.clone(),
                anchors.jvm.clone(),
                arguments,
                grant_seconds(spec, &skill.skill.execution),
            );
            if spec.timeout_seconds != skill.skill.execution.timeout_seconds {
                let descriptor = skills::descriptor_of(spec);
                disclosure.push(format!(
                    "{capability_id}：Skill 声明超时 {}s，能力契约默认 {}s / 上限 {}s，生效值 {}s（三重取小，本层不抬它）",
                    skill.skill.execution.timeout_seconds,
                    spec.timeout_seconds,
                    descriptor.timeout_policy.max_seconds,
                    input.effective_timeout(
                        &descriptor,
                        self.options.platform_max_seconds
                            .min(grant_seconds(spec, &skill.skill.execution))
                    )
                ));
            }
            let output = router.dispatch(&grant, &business, &input);
            let status = output.status;
            if rank(status) > rank(worst) {
                worst = status;
            }
            let mut entry = serde_json::Map::new();
            entry.insert("status".to_string(), serde_json::json!(status.label()));
            match output.error {
                Some(error) => {
                    entry.insert(
                        "error_code".to_string(),
                        serde_json::json!(format!("{:?}", error.code)),
                    );
                    entry.insert(
                        "message".to_string(),
                        serde_json::json!(crate::guard::redact(&error.message)),
                    );
                    disclosure.push(format!(
                        "{capability_id} 未产出结果（{}）：{}",
                        status.label(),
                        crate::guard::redact(&error.message)
                    ));
                }
                None => match output.result {
                    Some(result) => {
                        entry.insert("summary".to_string(), serde_json::json!(result.summary));
                        entry.insert(
                            "findings".to_string(),
                            serde_json::Value::Array(result.findings),
                        );
                        entry.insert(
                            "limitations".to_string(),
                            serde_json::json!(result.quality.limitations),
                        );
                        entry.insert(
                            "quality".to_string(),
                            serde_json::json!(result.quality.status),
                        );
                        // O6：限制披露原样透传，不因 Skill 包装而消失。
                        for limitation in &result.quality.limitations {
                            disclosure.push(format!("{capability_id}：{limitation}"));
                        }
                    }
                    None => {
                        entry.insert(
                            "message".to_string(),
                            serde_json::json!(format!("状态 {} 未携带结果体", status.label())),
                        );
                    }
                },
            }
            sides.insert(capability_id.clone(), serde_json::Value::Object(entry));
        }
        let output_key = skill
            .skill
            .outputs
            .first()
            .map(|output| output.name.clone())
            .unwrap_or_else(|| "result".to_string());
        let mut outputs: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        if !sides.is_empty() {
            // 全失败也留一份产物：里面逐条记着「哪条能力、什么码、为什么」。把它
            // 省略掉会让调用方只拿到一个 `FAILED` 标签，而 §6.4 的失败是要能归因的。
            outputs.insert(
                output_key,
                serde_json::json!({
                    "skill_id": skill.skill.id,
                    "skill_version": skill.skill.version,
                    "capabilities": sides,
                    "evidence": issued_evidence,
                }),
            );
        }
        Ok(RawOutcome {
            status: worst.label().to_string(),
            outputs,
            task_id: None,
            disclosure,
        })
    }
}

impl Anchors {
    /// 本次调用可锚定的平台证据（数据集行与 JVM 目标各一条）。
    fn facts(&self) -> Vec<crate::evidence::EvidenceRecord> {
        let mut facts = Vec::new();
        if let Some(dataset) = &self.dataset {
            facts.push(crate::evidence::EvidenceRecord::observed(
                skills::dataset_anchor(dataset),
                "dataset_inventory",
                format!("dataset:{dataset}"),
            ));
        }
        if let Some(jvm) = &self.jvm {
            facts.push(crate::evidence::EvidenceRecord::observed(
                skills::jvm_anchor(jvm),
                "jvm_target",
                format!("jvm:{jvm}"),
            ));
        }
        facts
    }
}

/// 本次申请的超时秒数：能力契约默认值与 Skill 声明值**取大**。
///
/// 取大而不是取小，因为凭证里的预算回答的是「闸门允许这次跑多久」：按 manifest 的
/// 60s 给一条默认 120s 的能力签发预算，`precheck` 会把一次正常调用判成越权
/// （`ResourceLimitExceeded`）。真正的天花板住在描述符的 `timeout_policy.max_seconds`
/// 与平台上限，这两处本层不绕过——生效值永远是三重取小的结果，并在披露里写明。
#[must_use]
fn grant_seconds(
    spec: &skills::CapabilitySpec,
    execution: &jpa_agent_skill::manifest::ExecutionSpec,
) -> u64 {
    spec.timeout_seconds.max(execution.timeout_seconds)
}

/// 该能力没吃到、也没被当目标锚点用的参数名（执行段据此写披露）。
fn unfed_arguments(
    capability_id: &str,
    arguments: &BTreeMap<String, String>,
    consumed: &BTreeSet<String>,
) -> Vec<String> {
    let spec = skills::spec_of(capability_id);
    arguments
        .keys()
        .filter(|key| !consumed.contains(*key))
        .filter(|key| match spec {
            Some(spec) => !spec.parameters.contains(&key.as_str()),
            None => true,
        })
        .cloned()
        .collect()
}

/// 八态的「最不利」序（聚合口径，顺序取 §6.4 表格的严重方向）。
#[must_use]
const fn rank(status: ResultStatus) -> u8 {
    match status {
        ResultStatus::Completed => 0,
        ResultStatus::Partial => 1,
        ResultStatus::Inconclusive => 2,
        ResultStatus::NeedsApproval => 3,
        ResultStatus::TimedOut => 4,
        ResultStatus::Cancelled => 5,
        ResultStatus::Failed => 6,
        ResultStatus::Rejected => 7,
    }
}

impl AuditRecorder for Inner {
    /// 一条生命周期轨迹落一次审计（§16.4 fail-closed 由调用方 `InvocationPipeline` 处理）。
    ///
    /// 动作取 `TaskFinish`：一次 Skill 调用就是一次有始有终的任务，`DataRead` 属于
    /// 能力侧的每次读（已在闸门里逐能力留痕），两者混成一条会让「读了多少次」与
    /// 「调了几次 Skill」在账上无法区分。
    fn record(&self, trace: &InvocationTrace) -> Result<(), String> {
        let outcome = if trace.status == ResultStatus::Rejected.label() {
            AuditOutcome::Denied
        } else if trace.status == ResultStatus::Failed.label() {
            AuditOutcome::Failed
        } else if trace.status == ResultStatus::Partial.label() {
            AuditOutcome::PartiallyAllowed
        } else if trace.status == ResultStatus::Cancelled.label() {
            AuditOutcome::Cancelled
        } else if trace.status == ResultStatus::TimedOut.label() {
            AuditOutcome::Timeout
        } else {
            AuditOutcome::Allowed
        };
        let event = AuditEvent::new(
            self.options.principal.clone(),
            AuditAction::TaskFinish,
            format!("{}@{}", trace.skill_id, trace.skill_version),
            outcome,
        )
        .with_detail(format!(
            "stage={} status={} error={:?} disclosure={}",
            trace.stage,
            trace.status,
            trace.error_code,
            trace.disclosure.len()
        ));
        // 轨迹副本先落：审计写失败时用例仍要能读到「这次被拦在哪一步」。
        self.trails
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(trace.clone());
        match self.sink.append(&event) {
            Ok(_) => Ok(()),
            Err(error) => Err(error.summary().to_string()),
        }
    }
}
