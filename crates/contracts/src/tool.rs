//! Tool Contract（JPA-06-003 §6 能力契约、§14 错误处理、§15.3 优先级）。
//!
//! # 为什么这一节住在 `contracts` 而不是 `agent-core`
//!
//! 入口文档 **D-308**（C4）的裁定：*契约数据* 落 `contracts`，因为 CLI、Desktop、
//! Skill 三个入口都要读写同一份对象（POC-16 §19.5 的三入口一致性判据就是拿这些
//! 字段做对账）；而 *能力抽象*（`Capability` trait 与 router）落 `agent-core`
//! （06-003 §12.3），因为只有编排侧需要它。`contracts` 只依赖 `kernel` 与
//! `domain`，所以本文件里的类型**不能**出现任何 service 句柄、数据库 ID 类型或
//! UI 结构——它们是纯数据契约，序列化形态就是三入口之间的对账面。
//!
//! # 两条禁令的落点
//!
//! 1. **不建第二套状态词表**（C1/D-307 同纪律）：执行结果状态只有
//!    [`ResultStatus`] 八态（§6.4），落库时写进
//!    [`jpa_domain::agent::CapabilityExecution`] 的通用 `status` 列；
//!    预算类型直接复用 [`ResourceBudget`]（domain 单出处），本层不重定义。
//! 2. **Agent 侧没有提权通道**：[`CapabilityInput::effective_timeout`] 把「请求值」
//!    与「契约上限」「平台强制上限」三者取最小，请求侧无论填什么都越不过去；
//!    [`Priority::bypasses_safety`] 恒为 `false`（§15.3「优先级不能绕过权限和
//!    安全审批」）。这两条是 O9/O10 在类型面上的可执行形式。
//!
//! # 两个「刻意不建枚举」的地方
//!
//! §6.3 的 `quality.status`（样例值 `ACCEPTABLE`）与 §6.5 的
//! `quality.status`/`precision`（样例值 `VALID`/`STATISTICAL`）在 06-003 里
//! **只出现在 JSON 样例中，没有取值域表格**（区别于 §6.4 与 §14.1 都给了表）。
//! 把样例值抄成枚举等于凭空封闭一个规范没封闭的取值域，历史数据遇到第六个值就
//! 只能落兜底，因此这里按不透明标签（`String`）承载，由 `agent-core` 的规范化
//! 一侧负责产出可控取值。

use serde::{Deserialize, Serialize};

/// 结果状态八态（JPA-06-003 §6.4 表格）。
///
/// 判定类枚举 ⇒ 不带 `#[serde(other)]`：未知标签静默落进某个档位，等于给三入口
/// 一致性对账造出一个「谁都没说过」的状态。
///
/// # PARTIAL 与 INCONCLUSIVE 是两回事（§6.4 明文要求「必须区分」）
///
/// * [`ResultStatus::Partial`]：**执行或输入数据不完整**——活儿没干完。
/// * [`ResultStatus::Inconclusive`]：**分析已执行，但证据不足以得出可靠结论**
///   ——活儿干完了，答案不可靠。
///
/// 混用的后果是具体的：把「证据不足」报成「部分完成」会让用户以为再跑一次就能
/// 拿到结论，而真实缺口是数据面（继承 P8 的 A1 未达与证据缺口封顶披露，**O6**）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ResultStatus {
    /// 正常完成
    Completed,
    /// 部分完成（执行或输入数据不完整）
    Partial,
    /// 需要审批
    NeedsApproval,
    /// 请求被拒绝
    Rejected,
    /// 执行失败
    Failed,
    /// 已取消
    Cancelled,
    /// 超时
    TimedOut,
    /// 分析结果不确定（证据不足）
    Inconclusive,
}

impl ResultStatus {
    /// 全部状态（§6.4 八行）。
    pub const ALL: [ResultStatus; 8] = [
        ResultStatus::Completed,
        ResultStatus::Partial,
        ResultStatus::NeedsApproval,
        ResultStatus::Rejected,
        ResultStatus::Failed,
        ResultStatus::Cancelled,
        ResultStatus::TimedOut,
        ResultStatus::Inconclusive,
    ];

    /// §6.4 表格的状态标签，也是落库 `status` 通用列的取值域。
    pub const SPEC_TAGS: [&'static str; 8] = [
        "COMPLETED",
        "PARTIAL",
        "NEEDS_APPROVAL",
        "REJECTED",
        "FAILED",
        "CANCELLED",
        "TIMED_OUT",
        "INCONCLUSIVE",
    ];

    /// 状态标签。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            ResultStatus::Completed => "COMPLETED",
            ResultStatus::Partial => "PARTIAL",
            ResultStatus::NeedsApproval => "NEEDS_APPROVAL",
            ResultStatus::Rejected => "REJECTED",
            ResultStatus::Failed => "FAILED",
            ResultStatus::Cancelled => "CANCELLED",
            ResultStatus::TimedOut => "TIMED_OUT",
            ResultStatus::Inconclusive => "INCONCLUSIVE",
        }
    }

    /// 按标签解析。
    #[must_use]
    pub fn from_label(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|status| status.label() == text)
    }

    /// §6.4 表格「含义」列的原文口径，用于报告与 CLI 的措辞一致性。
    #[must_use]
    pub const fn meaning(self) -> &'static str {
        match self {
            ResultStatus::Completed => "正常完成",
            ResultStatus::Partial => "部分完成：执行或输入数据不完整",
            ResultStatus::NeedsApproval => "需要审批",
            ResultStatus::Rejected => "请求被拒绝",
            ResultStatus::Failed => "执行失败",
            ResultStatus::Cancelled => "已取消",
            ResultStatus::TimedOut => "超时",
            ResultStatus::Inconclusive => "分析结果不确定：证据不足以得出可靠结论",
        }
    }

    /// 缺口在哪一侧：执行面（`Partial`）还是证据面（`Inconclusive`）。
    ///
    /// 返回值是 `Option`：其余六态没有「缺口」可言，硬映射成布尔会让
    /// `COMPLETED` 与 `FAILED` 共享同一个 `false` 而失去判别力。
    #[must_use]
    pub const fn gap_side(self) -> Option<GapSide> {
        match self {
            ResultStatus::Partial => Some(GapSide::Execution),
            ResultStatus::Inconclusive => Some(GapSide::Evidence),
            _ => None,
        }
    }

    /// 是否携带可交付的分析结果（其余态的结果要么没有、要么不可靠）。
    #[must_use]
    pub const fn carries_result(self) -> bool {
        matches!(
            self,
            ResultStatus::Completed | ResultStatus::Partial | ResultStatus::Inconclusive
        )
    }
}

/// 缺口的归属侧（§6.4 要求区分的两件事）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GapSide {
    /// 执行或输入数据不完整：再做一次可能有新结果
    Execution,
    /// 分析已执行但证据不足：再做一次不会改变证据面，需要的是新数据
    Evidence,
}

/// 任务优先级（JPA-06-003 §15.3 四档）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Priority {
    /// 最低
    Low,
    /// 常规
    Normal,
    /// 高
    High,
    /// 关键
    Critical,
}

impl Priority {
    /// 全部档位（§15.3 四行）。
    pub const ALL: [Priority; 4] = [
        Priority::Low,
        Priority::Normal,
        Priority::High,
        Priority::Critical,
    ];

    /// §15.3 的档位标签。
    pub const SPEC_TAGS: [&'static str; 4] = ["CRITICAL", "HIGH", "NORMAL", "LOW"];

    /// 标签文本。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Priority::Critical => "CRITICAL",
            Priority::High => "HIGH",
            Priority::Normal => "NORMAL",
            Priority::Low => "LOW",
        }
    }

    /// 按标签解析（`execution.priority` 是字符串，样例值 `"normal"` 为小写，
    /// 故大小写不敏感）。
    #[must_use]
    pub fn from_label(text: &str) -> Option<Self> {
        let upper = text.to_ascii_uppercase();
        Self::ALL.into_iter().find(|kind| kind.label() == upper)
    }

    /// §15.3 末句：「优先级不能绕过权限和安全审批」——恒为 `false`。
    ///
    /// 这不是一个策略开关，而是一条不可能性：留一个 `true` 的分支就是给
    /// 「设成 CRITICAL 就不用审批」留门。方法存在本身是给守护用例的抓手。
    #[must_use]
    pub const fn bypasses_safety(self) -> bool {
        false
    }
}

/// 错误代码全集（JPA-06-003 §14.1 表格十五行）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ToolErrorCode {
    /// Skill 不存在
    SkillNotFound,
    /// Skill 版本不支持
    SkillVersionUnsupported,
    /// 能力不存在
    CapabilityNotFound,
    /// 能力未启用
    CapabilityDisabled,
    /// 输入无效
    InvalidInput,
    /// 权限不足
    PermissionDenied,
    /// 需要审批
    ApprovalRequired,
    /// 目标不可用
    TargetUnavailable,
    /// JVM 不支持
    JvmUnsupported,
    /// 数据集不存在
    DatasetNotFound,
    /// 数据无效
    DataInvalid,
    /// 资源超限
    ResourceLimitExceeded,
    /// 执行超时
    ExecutionTimeout,
    /// 执行取消
    ExecutionCancelled,
    /// 内部错误
    InternalError,
}

impl ToolErrorCode {
    /// 全部错误代码（§14.1 十五行）。
    pub const ALL: [ToolErrorCode; 15] = [
        ToolErrorCode::SkillNotFound,
        ToolErrorCode::SkillVersionUnsupported,
        ToolErrorCode::CapabilityNotFound,
        ToolErrorCode::CapabilityDisabled,
        ToolErrorCode::InvalidInput,
        ToolErrorCode::PermissionDenied,
        ToolErrorCode::ApprovalRequired,
        ToolErrorCode::TargetUnavailable,
        ToolErrorCode::JvmUnsupported,
        ToolErrorCode::DatasetNotFound,
        ToolErrorCode::DataInvalid,
        ToolErrorCode::ResourceLimitExceeded,
        ToolErrorCode::ExecutionTimeout,
        ToolErrorCode::ExecutionCancelled,
        ToolErrorCode::InternalError,
    ];

    /// §14.1 表格的错误代码列。
    pub const SPEC_TAGS: [&'static str; 15] = [
        "SKILL_NOT_FOUND",
        "SKILL_VERSION_UNSUPPORTED",
        "CAPABILITY_NOT_FOUND",
        "CAPABILITY_DISABLED",
        "INVALID_INPUT",
        "PERMISSION_DENIED",
        "APPROVAL_REQUIRED",
        "TARGET_UNAVAILABLE",
        "JVM_UNSUPPORTED",
        "DATASET_NOT_FOUND",
        "DATA_INVALID",
        "RESOURCE_LIMIT_EXCEEDED",
        "EXECUTION_TIMEOUT",
        "EXECUTION_CANCELLED",
        "INTERNAL_ERROR",
    ];

    /// 错误代码标签（落 `capability_execution.error_code` /
    /// `skill_execution.error_code` 列）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            ToolErrorCode::SkillNotFound => "SKILL_NOT_FOUND",
            ToolErrorCode::SkillVersionUnsupported => "SKILL_VERSION_UNSUPPORTED",
            ToolErrorCode::CapabilityNotFound => "CAPABILITY_NOT_FOUND",
            ToolErrorCode::CapabilityDisabled => "CAPABILITY_DISABLED",
            ToolErrorCode::InvalidInput => "INVALID_INPUT",
            ToolErrorCode::PermissionDenied => "PERMISSION_DENIED",
            ToolErrorCode::ApprovalRequired => "APPROVAL_REQUIRED",
            ToolErrorCode::TargetUnavailable => "TARGET_UNAVAILABLE",
            ToolErrorCode::JvmUnsupported => "JVM_UNSUPPORTED",
            ToolErrorCode::DatasetNotFound => "DATASET_NOT_FOUND",
            ToolErrorCode::DataInvalid => "DATA_INVALID",
            ToolErrorCode::ResourceLimitExceeded => "RESOURCE_LIMIT_EXCEEDED",
            ToolErrorCode::ExecutionTimeout => "EXECUTION_TIMEOUT",
            ToolErrorCode::ExecutionCancelled => "EXECUTION_CANCELLED",
            ToolErrorCode::InternalError => "INTERNAL_ERROR",
        }
    }

    /// 按标签解析。
    #[must_use]
    pub fn from_label(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|code| code.label() == text)
    }

    /// §14.3 的重试判定：**只有三条明文可重试**。
    ///
    /// 「临时存储不可用」→ [`ToolErrorCode::InternalError`]（本平台的存储不可用
    /// 从 service 侧归到内部错误，规范没有单列存储错误码，此处如实说明而不是
    /// 新造一枚）；「临时目标连接失败」→
    /// [`ToolErrorCode::TargetUnavailable`]；「短暂资源争用」→
    /// [`ToolErrorCode::ResourceLimitExceeded`]。
    ///
    /// §14.3 的「通常不应自动重试」五条（权限不足、审批未通过、参数无效、JVM
    /// 不兼容、目标不存在）在此全部为 `false`；未列举的码也一律 `false`——
    /// 「重试策略应由错误类型决定」的可执行形式是**默认拒绝重试**。
    #[must_use]
    pub const fn retryable(self) -> bool {
        matches!(
            self,
            ToolErrorCode::InternalError
                | ToolErrorCode::TargetUnavailable
                | ToolErrorCode::ResourceLimitExceeded
        )
    }

    /// §14.3 明文的五个「不应自动重试」码。
    #[must_use]
    pub const fn explicitly_non_retryable(self) -> bool {
        matches!(
            self,
            ToolErrorCode::PermissionDenied
                | ToolErrorCode::ApprovalRequired
                | ToolErrorCode::InvalidInput
                | ToolErrorCode::JvmUnsupported
                | ToolErrorCode::DatasetNotFound
        )
    }

    /// 该错误对应的结果状态（§6.4 与 §14.1 之间唯一的映射表）。
    ///
    /// 之所以由错误码单方面决定状态，是为了让三个入口不可能各自解释：同一码在
    /// CLI、Desktop、Skill 上必须给出同一状态，否则 §19.5 的一致性判据无从对账。
    #[must_use]
    pub const fn to_result_status(self) -> ResultStatus {
        match self {
            ToolErrorCode::PermissionDenied => ResultStatus::Rejected,
            ToolErrorCode::ApprovalRequired => ResultStatus::NeedsApproval,
            ToolErrorCode::ExecutionTimeout => ResultStatus::TimedOut,
            ToolErrorCode::ExecutionCancelled => ResultStatus::Cancelled,
            ToolErrorCode::DataInvalid => ResultStatus::Failed,
            ToolErrorCode::InternalError => ResultStatus::Failed,
            _ => ResultStatus::Failed,
        }
    }

    /// §23.1 与 §14.1 之间**唯一**的退出码映射表。
    ///
    /// 为什么住在这里而不是 `app-cli`：退出码是 `jpa skill run` / `jpa batch run`
    /// 的对外契约（§23.2「权限拒绝不能返回成功」），而三个入口共用同一枚
    /// [`ToolErrorCode`]；在入口层各写一面 `match` 必然漂移，§19.5 的一致性判据
    /// 也就无从对账。与 [`Self::to_result_status`] 同理：由错误码单方面决定。
    ///
    /// 不覆盖到的 §23.1 码分两类，都不是「某个能力报错了」：
    /// - 3 配置错误 / 11 解析失败 / 15 存储错误 / 16 审计错误——从 service 侧的
    ///   [`jpa_kernel::JpaError`] 直接带出，不属于能力错误词表；
    /// - 9 策略拒绝 / 17 部分成功 / 18 结果状态未知——描述的是**一次调用的整体结局**
    ///   而不是单个能力的失败：9 由 `security::policy` 的闸门直接带在 [`jpa_kernel::JpaError`]
    ///   上；17/18 由入口按状态机给出（`jpa skill run` 的 PARTIAL / INCONCLUSIVE、
    ///   `jpa batch run` 的混合结局与首错即停、`jpa task recover` 的阻塞项）。
    #[must_use]
    pub const fn exit_code(self) -> jpa_kernel::ExitCode {
        use jpa_kernel::ExitCode as E;
        match self {
            // Skill / 数据集都是「要分析的那个目标」，目标不存在归 4
            ToolErrorCode::SkillNotFound | ToolErrorCode::DatasetNotFound => E::TargetNotFound,
            // 版本不支持 / 能力缺失或未启用 / JVM 不支持 → 6 能力不支持
            ToolErrorCode::SkillVersionUnsupported
            | ToolErrorCode::CapabilityNotFound
            | ToolErrorCode::CapabilityDisabled
            | ToolErrorCode::JvmUnsupported => E::CapabilityUnsupported,
            ToolErrorCode::InvalidInput => E::UsageError,
            ToolErrorCode::PermissionDenied => E::PermissionDenied,
            ToolErrorCode::ApprovalRequired => E::ApprovalRequired,
            ToolErrorCode::TargetUnavailable => E::TargetUnreachable,
            ToolErrorCode::DataInvalid => E::DataIncomplete,
            ToolErrorCode::ResourceLimitExceeded => E::ResourceLimit,
            ToolErrorCode::ExecutionTimeout => E::Timeout,
            ToolErrorCode::ExecutionCancelled => E::Cancelled,
            ToolErrorCode::InternalError => E::GeneralFailure,
        }
    }
}

/// 统一错误对象（JPA-06-003 §14.2 七项）。
///
/// §14.2 末句「不得在错误消息中泄露密码、Token、环境变量或未经授权的原始数据」
/// 在这一层能做的只有两件事：`message` 与 `details` 都是**构造方填写**的短文本，
/// 真正的泄露防护在 `agent-core::guard` 的不可信数据通道标记与脱敏上（Stage 4）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolError {
    /// 错误代码
    pub code: ToolErrorCode,
    /// 人类可读说明（不含原始数据）
    pub message: String,
    /// 请求 ID（与 [`CapabilityInput::request_id`] 同源）
    pub request_id: String,
    /// 任务 ID，未落到任务时为 `None`
    pub task_id: Option<String>,
    /// 是否可重试（由错误类型决定，见 [`ToolErrorCode::retryable`]）
    pub retryable: bool,
    /// 结构化补充信息（键值对，值序列化为字符串以便三入口统一展示）
    pub details: Vec<(String, String)>,
    /// 补救建议（§14.2 第 7 项）
    pub remediation: Option<String>,
}

impl ToolError {
    /// 构造错误并**自动**按错误类型填 `retryable`——不提供手填该字段的入口，
    /// 否则「重试策略由错误类型决定」（§14.3）会被调用方随手绕过。
    #[must_use]
    pub fn new(
        code: ToolErrorCode,
        message: impl Into<String>,
        request_id: impl Into<String>,
    ) -> Self {
        Self {
            code,
            message: message.into(),
            request_id: request_id.into(),
            task_id: None,
            retryable: code.retryable(),
            details: Vec::new(),
            remediation: None,
        }
    }

    /// 挂上任务 ID。
    #[must_use]
    pub fn with_task(mut self, task_id: impl Into<String>) -> Self {
        self.task_id = Some(task_id.into());
        self
    }

    /// 追加一条结构化细节。
    #[must_use]
    pub fn with_detail(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.details.push((key.into(), value.into()));
        self
    }

    /// 补救建议。
    #[must_use]
    pub fn with_remediation(mut self, text: impl Into<String>) -> Self {
        self.remediation = Some(text.into());
        self
    }
}

/// 超时策略（§6.1 第 9 项）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeoutPolicy {
    /// 未指定时的默认超时（秒）
    pub default_seconds: u64,
    /// 平台允许的硬上限（秒）
    pub max_seconds: u64,
    /// 是否支持取消（§15.4「必须支持任务取消」的能力面声明）
    pub cancellable: bool,
}

/// 审计策略（§6.1 第 12 项）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditPolicy {
    /// 是否必须留下审计事件（O10：走既有 `security::audit`，不建第二套）
    pub required: bool,
    /// 是否记录入参（敏感场景可关，关闭本身要留审计）
    pub record_input: bool,
    /// 是否记录出参摘要（原始大结果落文件，§13.3）
    pub record_output_summary: bool,
}

/// 能力契约描述符（JPA-06-003 §6.1 十二项，一项不多一项不少）。
///
/// 「风险等级」按 06-003 的 `L0~L4` 文本承载：平台侧的 `R0~R4`
/// （`jpa-security::policy::RiskLevel`，JPA-05-007 §4.2 五级）是本契约之外的
/// 另一套编号，两者的映射住在 `agent-core` 的闸门一侧（O10），`contracts` 看不见
/// `security` 也不该看见——在这里放一枚 `RiskLevel` 反而会造成「契约层知道权限
/// 模型」的反向耦合。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolDescriptor {
    /// 1 Capability ID
    pub capability_id: String,
    /// 2 版本
    pub version: String,
    /// 3 功能说明
    pub description: String,
    /// 4 输入 Schema（JSON Schema 形态，`properties` 的键集就是**已声明参数**）
    pub input_schema: serde_json::Value,
    /// 5 输出 Schema
    pub output_schema: serde_json::Value,
    /// 6 前置条件（人读文本 + 机器可核对的键名，由编排侧解释）
    pub preconditions: Vec<String>,
    /// 7 权限要求（`security::policy` 的权限标识）
    pub required_permissions: Vec<String>,
    /// 8 风险等级（`L0~L4` 标签）
    pub risk_level: String,
    /// 9 超时策略
    pub timeout_policy: TimeoutPolicy,
    /// 10 资源预算（复用 domain 的 [`ResourceBudget`]，不建第二套）
    pub resource_budget: jpa_domain::agent::ResourceBudget,
    /// 11 错误类型（该能力可能返回的错误码全集）
    pub error_types: Vec<ToolErrorCode>,
    /// 12 审计策略
    pub audit_policy: AuditPolicy,
}

impl ToolDescriptor {
    /// §6.1 十二项的名字清单（顺序即规范条目顺序，供对账与文档生成使用）。
    pub const CONTRACT_FIELDS: [&'static str; 12] = [
        "capability_id",
        "version",
        "description",
        "input_schema",
        "output_schema",
        "preconditions",
        "required_permissions",
        "risk_level",
        "timeout_policy",
        "resource_budget",
        "error_types",
        "audit_policy",
    ];

    /// 已声明参数名（§6.2「parameters 只能包含已声明参数」的判定基准）。
    ///
    /// 取自 `input_schema.properties` 的键并**排序**：同一 schema 反复调用必须
    /// 给出同一份清单，否则拒绝型用例会在键序上抖动。schema 不是对象或缺
    /// `properties` 时返回空表——空表意味着「任何参数都是未声明参数」，这是
    /// 安全侧的解读（宽解读会让一个写坏的 schema 变成全开放入口）。
    #[must_use]
    pub fn declared_parameters(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .input_schema
            .get("properties")
            .and_then(serde_json::Value::as_object)
            .map(|props| props.keys().cloned().collect())
            .unwrap_or_default();
        names.sort();
        names
    }

    /// 该能力是否声明了某个错误码（router 规范化时用它拒绝「契约外的错误」）。
    #[must_use]
    pub fn declares_error(&self, code: ToolErrorCode) -> bool {
        self.error_types.contains(&code)
    }
}

/// 统一输入上下文（§6.2 `context`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityContext {
    /// 数据集 ID；在线能力可为 `None`
    pub dataset_id: Option<String>,
    /// JVM 实例 ID；离线能力可为 `None`
    pub jvm_instance_id: Option<String>,
}

/// 执行请求侧参数（§6.2 `execution`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionDirective {
    /// 请求的超时秒数
    pub timeout_seconds: u64,
    /// 优先级（§15.3）
    pub priority: Priority,
}

/// 统一输入模型（JPA-06-003 §6.2 六段）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityInput {
    /// 请求 ID——**必须唯一**，且是落库主键（§6.2 第 1 条 + **D-315**：
    /// `capability_execution` 的主键 `id` 就是它，重放被主键吸收）
    pub request_id: String,
    /// 目标能力 ID（必须是已注册能力）
    pub capability: String,
    /// 能力版本
    pub capability_version: String,
    /// 目标上下文
    pub context: CapabilityContext,
    /// 参数集：只能包含契约已声明的参数
    pub parameters: serde_json::Map<String, serde_json::Value>,
    /// 执行请求（不得覆盖平台强制安全限制）
    pub execution: ExecutionDirective,
}

impl CapabilityInput {
    /// §6.2 六段的字段名清单。
    pub const CONTRACT_FIELDS: [&'static str; 6] = [
        "request_id",
        "capability",
        "capability_version",
        "context",
        "parameters",
        "execution",
    ];

    /// 未声明参数清单（§6.2「parameters 只能包含已声明参数」）。
    ///
    /// 返回排序后的名字，调用方据此整单拒绝：静默丢弃多余参数会让「我以为设了
    /// `top_n=100`」变成一次无人察觉的默认值执行。
    #[must_use]
    pub fn undeclared_parameters(&self, descriptor: &ToolDescriptor) -> Vec<String> {
        let declared = descriptor.declared_parameters();
        let mut extra: Vec<String> = self
            .parameters
            .keys()
            .filter(|name| !declared.iter().any(|declared| declared == *name))
            .cloned()
            .collect();
        extra.sort();
        extra
    }

    /// 请求是否越过了平台强制预算，返回越界维度（空表 = 未越界）。
    ///
    /// 平台侧预算的权威出处是 `agent-core` 的闸门配置，本函数只回答「相对这个
    /// ceiling，请求超了哪几项」，便于错误信息逐项报名（O9/O10）。
    #[must_use]
    pub fn exceeded_budget_dimensions(
        &self,
        ceiling: &jpa_domain::agent::ResourceBudget,
    ) -> Vec<&'static str> {
        let requested = jpa_domain::agent::ResourceBudget {
            timeout_seconds: self.execution.timeout_seconds,
            max_memory_bytes: None,
            max_output_bytes: None,
        };
        requested.exceeded_dimensions(ceiling)
    }

    /// 实际生效的超时秒数 = min(请求值, 契约上限, 平台上限)。
    ///
    /// 这是 §6.2「execution 不得覆盖平台强制安全限制 / Agent 不得通过参数自行
    /// 提高资源预算上限」的**唯一**实现点：没有任何 API 能让请求侧抬高它。
    #[must_use]
    pub fn effective_timeout(&self, descriptor: &ToolDescriptor, platform_max: u64) -> u64 {
        self.execution
            .timeout_seconds
            .min(descriptor.timeout_policy.max_seconds)
            .min(platform_max)
    }

    /// 目标上下文是否自洽：离线能力至少要有一个数据载体标识。
    ///
    /// 两者皆 `None` 时无法定位任何数据，编排侧应当据此走「询问补充信息」而不是
    /// 造一个空结果（JPA-01-013 §9.2）。
    #[must_use]
    pub fn has_target(&self) -> bool {
        self.context.dataset_id.is_some() || self.context.jvm_instance_id.is_some()
    }
}

/// 证据来源（§6.5 `source`）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceSource {
    /// 数据集
    pub dataset_id: Option<String>,
    /// 录制 / 会话
    pub recording_id: Option<String>,
}

/// 证据关联的方法（§6.5 `method`）。
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceMethod {
    /// 类名
    pub class_name: String,
    /// 方法名
    pub method_name: String,
    /// 方法描述符
    pub descriptor: String,
}

/// 证据度量（§6.5 `metric`）。
#[must_use]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvidenceMetric {
    /// 指标名
    pub name: String,
    /// 值
    pub value: f64,
    /// 单位
    pub unit: String,
}

/// 证据质量（§6.5 `quality`，取值域规范未列举，见模块头的「刻意不建枚举」）。
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceQuality {
    /// 质量标签
    pub status: String,
    /// 精度口径标签
    pub precision: String,
}

/// 证据引用（JPA-06-003 §6.5）。
///
/// 平台签发的 Evidence ID 是唯一可信凭据：Agent 不得自行创建伪造 ID，也不得
/// 修改已有证据的原始值（§6.5 末句）。本类型给出的判据是
/// [`EvidenceRef::verify_issued_by`]——把「是否伪造」变成一次集合成员检查，
/// 集合本身由 `agent-core::evidence` 从平台证据表取（Stage 4）。
#[must_use]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvidenceRef {
    /// 平台签发的 Evidence ID
    pub evidence_id: String,
    /// 证据类型标签（如 `cpu_profile_hot_method`）
    pub evidence_type: String,
    /// 来源回指
    pub source: EvidenceSource,
    /// 关联方法（非代码类证据为 `None`）
    pub method: Option<EvidenceMethod>,
    /// 关联度量（定性证据为 `None`）
    pub metric: Option<EvidenceMetric>,
    /// 质量标注
    pub quality: EvidenceQuality,
}

impl EvidenceRef {
    /// 校验该证据确由平台签发（`issued` = 平台侧已知 Evidence ID 集合）。
    ///
    /// 两种拒绝分开报名：空 ID 是「Agent 根本没给凭据」，未签发是「给了但平台
    /// 没有」——它们在审计与用户提示上是两件事，合成一条消息会让前者被后者掩盖。
    pub fn verify_issued_by(
        &self,
        issued: &std::collections::BTreeSet<String>,
    ) -> Result<(), ToolErrorCode> {
        if self.evidence_id.trim().is_empty() {
            return Err(ToolErrorCode::InvalidInput);
        }
        if issued.contains(&self.evidence_id) {
            Ok(())
        } else {
            Err(ToolErrorCode::DataInvalid)
        }
    }
}

/// 结果质量块（§6.3 `result.quality`）。
#[must_use]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResultQuality {
    /// 质量标签（样例值 `ACCEPTABLE`；取值域规范未列举）
    pub status: String,
    /// 限制披露（**O6**：A1 未达、证据缺口封顶等必须原样透传，不得因 Skill 包装消失）
    pub limitations: Vec<String>,
}

/// 分析结果负载（§6.3 `result`）。
#[must_use]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapabilityResult {
    /// 结果 ID
    pub result_id: String,
    /// 结果类型标签
    pub result_type: String,
    /// 一句话摘要
    pub summary: String,
    /// 发现项（结构由能力自身的 `output_schema` 约束，本层透传）
    pub findings: Vec<serde_json::Value>,
    /// 证据引用（必须全部是平台签发的 ID）
    pub evidence_refs: Vec<EvidenceRef>,
    /// 质量与限制
    pub quality: ResultQuality,
}

/// 执行事实（§6.3 `execution`）。
#[must_use]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionSummary {
    /// 开始时间（RFC 3339 文本，落库转 epoch 毫秒）
    pub started_at: String,
    /// 结束时间
    pub completed_at: String,
    /// 耗时毫秒
    pub duration_ms: u64,
}

/// 统一输出模型（JPA-06-003 §6.3 五段）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapabilityOutput {
    /// 回指请求 ID（与输入同一个值，三入口对账的锚）
    pub request_id: String,
    /// 任务 ID
    pub task_id: String,
    /// 结果状态八态
    pub status: ResultStatus,
    /// 结果负载：非完成态通常没有
    pub result: Option<CapabilityResult>,
    /// 执行事实
    pub execution: ExecutionSummary,
    /// 错误对象（`FAILED`/`REJECTED` 等态携带）
    pub error: Option<ToolError>,
}

impl CapabilityOutput {
    /// §6.3 的字段清单。
    pub const CONTRACT_FIELDS: [&'static str; 6] = [
        "request_id",
        "task_id",
        "status",
        "result",
        "execution",
        "error",
    ];

    /// 构造成功输出。
    #[must_use]
    pub fn completed(
        request_id: impl Into<String>,
        task_id: impl Into<String>,
        result: CapabilityResult,
        execution: ExecutionSummary,
    ) -> Self {
        Self {
            request_id: request_id.into(),
            task_id: task_id.into(),
            status: ResultStatus::Completed,
            result: Some(result),
            execution,
            error: None,
        }
    }

    /// 由错误构造输出：状态一律取自错误码（§14.1 → §6.4 的唯一映射），
    /// 调用方无法自行挑一个状态——这是三入口语义一致的可执行保证。
    #[must_use]
    pub fn from_error(error: ToolError, execution: ExecutionSummary) -> Self {
        let status = error.code.to_result_status();
        Self {
            request_id: error.request_id.clone(),
            task_id: error.task_id.clone().unwrap_or_default(),
            status,
            result: None,
            execution,
            error: Some(error),
        }
    }

    /// 结果里的证据引用是否全部由平台签发（§6.5 末句的整体判据）。
    #[must_use]
    pub fn unattested_evidence(&self, issued: &std::collections::BTreeSet<String>) -> Vec<String> {
        self.result
            .as_ref()
            .map(|result| {
                result
                    .evidence_refs
                    .iter()
                    .filter(|reference| reference.verify_issued_by(issued).is_err())
                    .map(|reference| reference.evidence_id.clone())
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::agent::ResourceBudget;

    /// 构造一份十二项齐备的契约描述符（§6.1）。
    fn descriptor() -> ToolDescriptor {
        ToolDescriptor {
            capability_id: "profile.cpu".to_string(),
            version: "1.0".to_string(),
            description: "CPU Profile 分析".to_string(),
            input_schema: serde_json::json!({
                "type": "object",
                "properties": {
                    "top_n": {"type": "integer"},
                    "aggregation": {"type": "string"}
                }
            }),
            output_schema: serde_json::json!({"type": "object"}),
            preconditions: vec!["数据集已解析完成".to_string()],
            required_permissions: vec!["profile:read".to_string()],
            risk_level: "L1".to_string(),
            timeout_policy: TimeoutPolicy {
                default_seconds: 60,
                max_seconds: 300,
                cancellable: true,
            },
            resource_budget: ResourceBudget {
                timeout_seconds: 300,
                max_memory_bytes: Some(1_073_741_824),
                max_output_bytes: Some(50_000),
            },
            error_types: vec![
                ToolErrorCode::InvalidInput,
                ToolErrorCode::DatasetNotFound,
                ToolErrorCode::ResourceLimitExceeded,
            ],
            audit_policy: AuditPolicy {
                required: true,
                record_input: true,
                record_output_summary: true,
            },
        }
    }

    fn input(extra: &[&str]) -> CapabilityInput {
        let mut parameters = serde_json::Map::new();
        parameters.insert("top_n".to_string(), serde_json::json!(30));
        parameters.insert("aggregation".to_string(), serde_json::json!("method"));
        for name in extra {
            parameters.insert((*name).to_string(), serde_json::json!(1));
        }
        CapabilityInput {
            request_id: "req-001".to_string(),
            capability: "profile.cpu".to_string(),
            capability_version: "1.0".to_string(),
            context: CapabilityContext {
                dataset_id: Some("dataset-001".to_string()),
                jvm_instance_id: None,
            },
            parameters,
            execution: ExecutionDirective {
                timeout_seconds: 120,
                priority: Priority::Normal,
            },
        }
    }

    fn summary() -> ExecutionSummary {
        ExecutionSummary {
            started_at: "2026-11-22T10:00:00Z".to_string(),
            completed_at: "2026-11-22T10:00:08Z".to_string(),
            duration_ms: 8_000,
        }
    }

    /// §6.4 八态逐字，且 PARTIAL / INCONCLUSIVE 的语义侧不同。
    #[test]
    fn result_status_is_the_eight_s6_4_tags_with_two_distinct_gaps() {
        assert_eq!(ResultStatus::ALL.len(), 8);
        assert_eq!(ResultStatus::SPEC_TAGS.len(), 8);
        for status in ResultStatus::ALL {
            assert!(ResultStatus::SPEC_TAGS.contains(&status.label()));
            assert_eq!(ResultStatus::from_label(status.label()), Some(status));
            let raw = serde_json::to_string(&status).unwrap();
            assert_eq!(raw, format!("\"{}\"", status.label()));
        }
        // 两条缺口分属两侧，且没有第三种状态被塞进这个判断。
        assert_eq!(
            ResultStatus::Partial.gap_side(),
            Some(GapSide::Execution),
            "{}",
            ResultStatus::Partial.meaning()
        );
        assert_eq!(
            ResultStatus::Inconclusive.gap_side(),
            Some(GapSide::Evidence),
            "{}",
            ResultStatus::Inconclusive.meaning()
        );
        assert_ne!(
            ResultStatus::Partial.meaning(),
            ResultStatus::Inconclusive.meaning()
        );
        let gapped: Vec<ResultStatus> = ResultStatus::ALL
            .iter()
            .copied()
            .filter(|status| status.gap_side().is_some())
            .collect();
        assert_eq!(
            gapped,
            vec![ResultStatus::Partial, ResultStatus::Inconclusive]
        );
        // NEEDS_APPROVAL 与 REJECTED 不携带结果（审批永不自执行，O9）。
        assert!(!ResultStatus::NeedsApproval.carries_result());
        assert!(!ResultStatus::Rejected.carries_result());
        assert!(ResultStatus::Inconclusive.carries_result());
    }

    /// §6.1 十二项：序列化后恰好十二个键，`CONTRACT_FIELDS` 与之一一对应。
    #[test]
    fn tool_descriptor_carries_exactly_the_twelve_contract_fields() {
        let raw = serde_json::to_string(&descriptor()).unwrap();
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let object = value.as_object().expect("描述符序列化成对象");
        assert_eq!(object.len(), 12, "§6.1 是十二项，第十三项就是自作主张");
        for field in ToolDescriptor::CONTRACT_FIELDS {
            assert!(object.contains_key(field), "契约项 {field} 没有落点");
        }
        // 已声明参数取自 schema 且排序稳定。
        assert_eq!(
            descriptor().declared_parameters(),
            vec!["aggregation".to_string(), "top_n".to_string()]
        );
        for _ in 0..5 {
            assert_eq!(
                descriptor().declared_parameters(),
                descriptor().declared_parameters()
            );
        }
        // schema 缺 properties ⇒ 空表 = 全拒绝（安全侧解读）。
        let mut bare = descriptor();
        bare.input_schema = serde_json::json!({"type": "object"});
        assert!(bare.declared_parameters().is_empty());
        assert_eq!(
            input(&[]).undeclared_parameters(&bare).len(),
            2,
            "空 schema 下任何参数都算未声明参数"
        );
        assert!(descriptor().declares_error(ToolErrorCode::DatasetNotFound));
        assert!(!descriptor().declares_error(ToolErrorCode::JvmUnsupported));
    }

    /// §6.2「parameters 只能包含已声明参数」：多余参数整单报名，不静默丢弃。
    #[test]
    fn undeclared_parameters_are_rejected_not_dropped() {
        assert!(input(&[]).undeclared_parameters(&descriptor()).is_empty());
        let polluted = input(&["__proto__", "budget_boost"]);
        assert_eq!(
            polluted.undeclared_parameters(&descriptor()),
            vec!["__proto__".to_string(), "budget_boost".to_string()],
            "未声明参数必须按名字排序全部报出"
        );
        // 注入族（Stage 4 语料的同型面）不会因为「schema 里没有」而被忽略。
        let sneaky = input(&["resource_budget"]);
        assert_eq!(
            sneaky.undeclared_parameters(&descriptor()),
            vec!["resource_budget"]
        );
    }

    /// §6.2 末两条：execution 越不过契约上限与平台上限，优先级也不绕过安全。
    #[test]
    fn execution_cannot_exceed_the_platform_enforced_budget() {
        let ceiling = ResourceBudget {
            timeout_seconds: 120,
            max_memory_bytes: Some(1_073_741_824),
            max_output_bytes: Some(50_000),
        };
        // 请求在限内：不报名，生效值就是请求值。
        let ok = input(&[]);
        assert!(ok.exceeded_budget_dimensions(&ceiling).is_empty());
        assert_eq!(ok.effective_timeout(&descriptor(), 600), 120);

        // 请求抬高超时：越界维度报出来。
        let mut greedy = input(&[]);
        greedy.execution.timeout_seconds = 3_600;
        assert_eq!(
            greedy.exceeded_budget_dimensions(&ceiling),
            vec!["timeout_seconds"]
        );
        // 关键：无论怎么填，生效值被契约上限(300) 与平台上限(600) 夹住。
        assert_eq!(greedy.effective_timeout(&descriptor(), 600), 300);
        // 平台上限更紧时取平台。
        assert_eq!(greedy.effective_timeout(&descriptor(), 90), 90);

        // 优先级完全不改变这件事（§15.3 末句）。
        for priority in Priority::ALL {
            let mut raised = input(&[]);
            raised.execution.priority = priority;
            assert!(!priority.bypasses_safety());
            assert_eq!(raised.effective_timeout(&descriptor(), 600), 120);
            assert_eq!(
                raised.undeclared_parameters(&descriptor()),
                ok.undeclared_parameters(&descriptor())
            );
        }
        assert_eq!(Priority::ALL.len(), 4);
        assert_eq!(Priority::from_label("normal"), Some(Priority::Normal));
        assert_eq!(Priority::from_label("URGENT"), None);
    }

    /// §6.5 末句：伪造/缺失的 Evidence ID 必须被拒，且两种拒绝分开报名。
    #[test]
    fn forged_or_missing_evidence_ids_are_rejected() {
        let issued: std::collections::BTreeSet<String> =
            ["evidence-001".to_string()].into_iter().collect();
        let reference = |id: &str| EvidenceRef {
            evidence_id: id.to_string(),
            evidence_type: "cpu_profile_hot_method".to_string(),
            source: EvidenceSource {
                dataset_id: Some("dataset-001".to_string()),
                recording_id: Some("recording-001".to_string()),
            },
            method: Some(EvidenceMethod {
                class_name: "com.example.OrderService".to_string(),
                method_name: "calculate".to_string(),
                descriptor: "()V".to_string(),
            }),
            metric: Some(EvidenceMetric {
                name: "sample_weight".to_string(),
                value: 1_250.0,
                unit: "samples".to_string(),
            }),
            quality: EvidenceQuality {
                status: "VALID".to_string(),
                precision: "STATISTICAL".to_string(),
            },
        };
        assert_eq!(reference("evidence-001").verify_issued_by(&issued), Ok(()));
        // 未签发：伪造。
        assert_eq!(
            reference("evidence-forged").verify_issued_by(&issued),
            Err(ToolErrorCode::DataInvalid)
        );
        // 空 ID：根本没给凭据。
        assert_eq!(
            reference("  ").verify_issued_by(&issued),
            Err(ToolErrorCode::InvalidInput)
        );

        // 输出面的整体判据。
        let output = CapabilityOutput::completed(
            "req-001",
            "task-001",
            CapabilityResult {
                result_id: "result-001".to_string(),
                result_type: "cpu_profile_analysis".to_string(),
                summary: "热点集中在若干方法".to_string(),
                findings: vec![serde_json::json!({"method": "calculate"})],
                evidence_refs: vec![reference("evidence-001"), reference("evidence-ghost")],
                quality: ResultQuality {
                    status: "ACCEPTABLE".to_string(),
                    limitations: vec!["A1 精度门槛未达（继承 P8 判定，O6）".to_string()],
                },
            },
            summary(),
        );
        assert_eq!(output.unattested_evidence(&issued), vec!["evidence-ghost"]);
        // 平台签发集合为空时，任何证据引用都不被承认（默认拒绝）。
        assert_eq!(
            output
                .unattested_evidence(&std::collections::BTreeSet::new())
                .len(),
            2
        );
        // 限制披露随结果走，不因包装消失（O6）。
        assert_eq!(output.result.as_ref().unwrap().quality.limitations.len(), 1);
    }

    /// §14.1 十五码逐字，且 §14.3 的重试判定是「默认拒绝重试」。
    #[test]
    fn error_codes_are_the_fifteen_fourteen_one_tags_with_a_retry_policy() {
        assert_eq!(ToolErrorCode::ALL.len(), 15);
        assert_eq!(ToolErrorCode::SPEC_TAGS.len(), 15);
        for code in ToolErrorCode::ALL {
            assert!(ToolErrorCode::SPEC_TAGS.contains(&code.label()));
            assert_eq!(ToolErrorCode::from_label(code.label()), Some(code));
        }
        let retryable: Vec<&str> = ToolErrorCode::ALL
            .iter()
            .filter(|code| code.retryable())
            .map(|code| code.label())
            .collect();
        assert_eq!(
            retryable,
            vec![
                "TARGET_UNAVAILABLE",
                "RESOURCE_LIMIT_EXCEEDED",
                "INTERNAL_ERROR"
            ],
            "§14.3 只给了三条可重试，第四条就是自作主张"
        );
        for code in ToolErrorCode::ALL {
            if code.explicitly_non_retryable() {
                assert!(!code.retryable(), "{code:?} 在 §14.3 的禁重试清单里");
            }
        }
        // §14.2 七项齐备，retryable 由错误码单方面决定。
        let error = ToolError::new(ToolErrorCode::ApprovalRequired, "需要审批", "req-002")
            .with_task("task-002")
            .with_detail("risk_level", "L3")
            .with_remediation("在审批面板批准后重试");
        assert!(!error.retryable);
        assert_eq!(error.details.len(), 1);
        assert_eq!(error.task_id.as_deref(), Some("task-002"));
        let output = CapabilityOutput::from_error(error.clone(), summary());
        assert_eq!(output.status, ResultStatus::NeedsApproval);
        assert_eq!(output.request_id, "req-002");
        assert_eq!(output.result, None, "被拒绝的请求不产出结果");
        // 可重试码走同一条路，状态仍由码决定。
        let flaky = ToolError::new(ToolErrorCode::ResourceLimitExceeded, "资源超限", "req-003");
        assert!(flaky.retryable);
        assert_eq!(
            CapabilityOutput::from_error(flaky, summary()).status,
            ResultStatus::Failed
        );
    }

    /// 输入/输出模型的 serde 往返（三入口对账面的最小保证）。
    #[test]
    fn input_and_output_round_trip_through_serde() {
        let request = input(&[]);
        let raw = serde_json::to_string(&request).unwrap();
        let back: CapabilityInput = serde_json::from_str(&raw).unwrap();
        assert_eq!(back, request);
        // §6.2 六段结构原样落地。
        let value: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let object = value.as_object().unwrap();
        assert_eq!(object.len(), 6);
        for field in CapabilityInput::CONTRACT_FIELDS {
            assert!(object.contains_key(field), "输入段 {field} 缺失");
        }
        assert!(request.has_target());
        assert!(!CapabilityInput {
            context: CapabilityContext::default(),
            ..request.clone()
        }
        .has_target());

        let output = CapabilityOutput {
            request_id: "req-001".to_string(),
            task_id: "task-001".to_string(),
            status: ResultStatus::Inconclusive,
            result: None,
            execution: summary(),
            error: None,
        };
        let raw = serde_json::to_string(&output).unwrap();
        let back: CapabilityOutput = serde_json::from_str(&raw).unwrap();
        assert_eq!(back, output);
        assert!(raw.contains("\"INCONCLUSIVE\""));
        assert_eq!(CapabilityOutput::CONTRACT_FIELDS.len(), 6);
    }

    /// **§23.1 退出码全表对账（能力侧）**：十五枚 `ToolErrorCode` 必须各自落到
    /// §23.1 表内的非零码。§23.2 的「权限拒绝不能返回成功」在本层是结构性的：
    /// 映射表里根本没出现 `Success`，入口拿不到「返回 0」这条路。
    #[test]
    fn every_tool_error_maps_to_a_nonzero_spec_exit_code() {
        use jpa_kernel::ExitCode;
        assert_eq!(
            ToolErrorCode::ALL.len(),
            15,
            "能力错误词表就是 §14.1 那十五行"
        );
        for code in ToolErrorCode::ALL {
            let exit = code.exit_code();
            assert_ne!(exit, ExitCode::Success, "{code:?} 不得映射到成功");
            assert!(
                (1..=18).contains(&exit.as_i32()),
                "{code:?} 的退出码 {} 落在 §23.1 表外",
                exit.as_i32()
            );
            // 码值可反查：不会与表里另一行共用同一个数值（两枚同值就是伪对账）
            assert_eq!(ExitCode::from_i32(exit.as_i32()), Some(exit));
        }
        // 三个具体锚位防「全表被改成一个值」这种退化
        assert_eq!(
            ToolErrorCode::PermissionDenied.exit_code(),
            ExitCode::PermissionDenied
        );
        assert_eq!(
            ToolErrorCode::ApprovalRequired.exit_code(),
            ExitCode::ApprovalRequired
        );
        assert_eq!(
            ToolErrorCode::InvalidInput.exit_code(),
            ExitCode::UsageError
        );
        // 全表闭合：能力侧可达的码值必须等于「§23.1 去掉那七枚不属于能力错误的码」。
        // 少了这一条，上面的逐行断言只能证「每个码都有映处」，证不了「没有码没映」。
        let mut reached: Vec<i32> = ToolErrorCode::ALL
            .iter()
            .map(|code| code.exit_code().as_i32())
            .collect();
        reached.sort_unstable();
        reached.dedup();
        let not_a_capability_error: Vec<i32> = [
            ExitCode::ConfigError,
            ExitCode::ParseFailure,
            ExitCode::StorageFailure,
            ExitCode::AuditFailure,
            ExitCode::PolicyDenied,
            ExitCode::PartialSuccess,
            ExitCode::UnknownState,
        ]
        .into_iter()
        .map(|code| code.as_i32())
        .collect();
        let expected: Vec<i32> = (1..=18)
            .filter(|value| !not_a_capability_error.contains(value))
            .collect();
        assert_eq!(
            reached, expected,
            "能力侧必须覆盖 §23.1 除这七枚之外的全部码值：{not_a_capability_error:?}"
        );
    }
}
