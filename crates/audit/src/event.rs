//! 审计事件的组成结构（JPA-05-008 §3.2/§3.3/§4/§6.2~§6.6）。
//!
//! `AuditEvent` 本体在 `lib.rs`，本模块只放 §6.1 树里那些**有内部结构的字段**，
//! 目的有两个：
//! 1. 让「补齐到 §6.1」可以用代码核对，而不是靠文档承诺；
//! 2. 哈希链需要规范化载荷——把这些结构定成有序、可确定性序列化的类型，
//!    规范化才有意义（散乱的 `serde_json::json!` 拼出来的字段顺序不稳定）。

use std::collections::BTreeMap;

use jpa_kernel::{
    is_forbidden_diagnostic_key, sanitize_diagnostic_value, AgentSessionId, SpanId, Timestamp,
    TraceId,
};
use jpa_security::{EnvironmentLevel, PolicyProvenance, RiskLevel};
use serde::{Deserialize, Serialize};

use crate::{AuditAction, AuditOutcome};

/// 审计分类（JPA-05-008 §3.2 十四类）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AuditEventType {
    /// 身份认证和会话
    Identity,
    /// 权限检查和访问拒绝
    AccessControl,
    /// 诊断任务操作
    DiagnosticOperation,
    /// JVM 数据采集
    Collection,
    /// Agent 行为和工具调用
    Agent,
    /// 用户授权
    Authorization,
    /// 高风险操作审批
    Approval,
    /// 数据读取和查询
    DataAccess,
    /// 文件和报告导出
    DataExport,
    /// 安全策略变更
    Policy,
    /// 资源预算和消耗
    Resource,
    /// 安全异常和违规
    SecurityEvent,
    /// 系统管理操作
    Administration,
    /// 审计配置和归档
    AuditManagement,
}

impl AuditEventType {
    /// 全部十四类（顺序即 §3.2 表序）。
    pub const ALL: [AuditEventType; 14] = [
        AuditEventType::Identity,
        AuditEventType::AccessControl,
        AuditEventType::DiagnosticOperation,
        AuditEventType::Collection,
        AuditEventType::Agent,
        AuditEventType::Authorization,
        AuditEventType::Approval,
        AuditEventType::DataAccess,
        AuditEventType::DataExport,
        AuditEventType::Policy,
        AuditEventType::Resource,
        AuditEventType::SecurityEvent,
        AuditEventType::Administration,
        AuditEventType::AuditManagement,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            AuditEventType::Identity => "IDENTITY",
            AuditEventType::AccessControl => "ACCESS_CONTROL",
            AuditEventType::DiagnosticOperation => "DIAGNOSTIC_OPERATION",
            AuditEventType::Collection => "COLLECTION",
            AuditEventType::Agent => "AGENT",
            AuditEventType::Authorization => "AUTHORIZATION",
            AuditEventType::Approval => "APPROVAL",
            AuditEventType::DataAccess => "DATA_ACCESS",
            AuditEventType::DataExport => "DATA_EXPORT",
            AuditEventType::Policy => "POLICY",
            AuditEventType::Resource => "RESOURCE",
            AuditEventType::SecurityEvent => "SECURITY_EVENT",
            AuditEventType::Administration => "ADMINISTRATION",
            AuditEventType::AuditManagement => "AUDIT_MANAGEMENT",
        }
    }

    /// 由动作推导默认分类。分类必须可推导，否则调用方会随手填一个好看的值。
    pub const fn for_action(action: AuditAction) -> Self {
        match action {
            AuditAction::TaskSubmit | AuditAction::TaskCancel | AuditAction::TaskFinish => {
                AuditEventType::DiagnosticOperation
            }
            AuditAction::OnlineDiagnostic => AuditEventType::Collection,
            AuditAction::DataRead => AuditEventType::DataAccess,
            AuditAction::ConfigChange => AuditEventType::Policy,
            AuditAction::Doctor => AuditEventType::Administration,
            // 策略拒绝属于访问控制：它记录的是「拦下了什么」。
            AuditAction::PolicyDeny => AuditEventType::AccessControl,
            // 紧急停止是安全异常处置，不是普通诊断操作（§14.2）。
            AuditAction::EmergencyStop => AuditEventType::SecurityEvent,
            AuditAction::DataExport => AuditEventType::DataExport,
        }
    }
}

/// 审计操作类型（JPA-05-008 §3.3 二十种）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum OperationKind {
    /// CREATE
    Create,
    /// READ
    Read,
    /// UPDATE
    Update,
    /// DELETE
    Delete,
    /// EXECUTE
    Execute,
    /// START
    Start,
    /// STOP
    Stop,
    /// CANCEL
    Cancel,
    /// PAUSE
    Pause,
    /// RESUME
    Resume,
    /// APPROVE
    Approve,
    /// REJECT
    Reject,
    /// EXPORT
    Export,
    /// IMPORT
    Import,
    /// DOWNLOAD
    Download,
    /// UPLOAD
    Upload,
    /// CONFIGURE
    Configure,
    /// GRANT
    Grant,
    /// REVOKE
    Revoke,
    /// EMERGENCY_STOP
    EmergencyStop,
}

impl OperationKind {
    /// 全部二十种。
    pub const ALL: [OperationKind; 20] = [
        OperationKind::Create,
        OperationKind::Read,
        OperationKind::Update,
        OperationKind::Delete,
        OperationKind::Execute,
        OperationKind::Start,
        OperationKind::Stop,
        OperationKind::Cancel,
        OperationKind::Pause,
        OperationKind::Resume,
        OperationKind::Approve,
        OperationKind::Reject,
        OperationKind::Export,
        OperationKind::Import,
        OperationKind::Download,
        OperationKind::Upload,
        OperationKind::Configure,
        OperationKind::Grant,
        OperationKind::Revoke,
        OperationKind::EmergencyStop,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            OperationKind::Create => "CREATE",
            OperationKind::Read => "READ",
            OperationKind::Update => "UPDATE",
            OperationKind::Delete => "DELETE",
            OperationKind::Execute => "EXECUTE",
            OperationKind::Start => "START",
            OperationKind::Stop => "STOP",
            OperationKind::Cancel => "CANCEL",
            OperationKind::Pause => "PAUSE",
            OperationKind::Resume => "RESUME",
            OperationKind::Approve => "APPROVE",
            OperationKind::Reject => "REJECT",
            OperationKind::Export => "EXPORT",
            OperationKind::Import => "IMPORT",
            OperationKind::Download => "DOWNLOAD",
            OperationKind::Upload => "UPLOAD",
            OperationKind::Configure => "CONFIGURE",
            OperationKind::Grant => "GRANT",
            OperationKind::Revoke => "REVOKE",
            OperationKind::EmergencyStop => "EMERGENCY_STOP",
        }
    }

    /// 由动作推导默认操作类型。
    pub const fn for_action(action: AuditAction) -> Self {
        match action {
            AuditAction::TaskSubmit => OperationKind::Create,
            AuditAction::TaskCancel => OperationKind::Cancel,
            AuditAction::TaskFinish => OperationKind::Stop,
            AuditAction::OnlineDiagnostic => OperationKind::Execute,
            AuditAction::DataRead => OperationKind::Read,
            AuditAction::ConfigChange => OperationKind::Configure,
            AuditAction::Doctor => OperationKind::Read,
            AuditAction::PolicyDeny => OperationKind::Reject,
            AuditAction::EmergencyStop => OperationKind::EmergencyStop,
            AuditAction::DataExport => OperationKind::Export,
        }
    }
}

/// 主体类型（JPA-05-008 §4.1 七种）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SubjectType {
    /// 人类用户
    HumanUser,
    /// 服务账户
    ServiceAccount,
    /// Agent 身份
    AgentIdentity,
    /// 自动化任务
    AutomationIdentity,
    /// 系统内部组件
    SystemIdentity,
    /// 管理员
    Administrator,
    /// 安全操作人员
    SecurityOperator,
}

impl SubjectType {
    /// 全部七种。
    pub const ALL: [SubjectType; 7] = [
        SubjectType::HumanUser,
        SubjectType::ServiceAccount,
        SubjectType::AgentIdentity,
        SubjectType::AutomationIdentity,
        SubjectType::SystemIdentity,
        SubjectType::Administrator,
        SubjectType::SecurityOperator,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            SubjectType::HumanUser => "HUMAN_USER",
            SubjectType::ServiceAccount => "SERVICE_ACCOUNT",
            SubjectType::AgentIdentity => "AGENT_IDENTITY",
            SubjectType::AutomationIdentity => "AUTOMATION_IDENTITY",
            SubjectType::SystemIdentity => "SYSTEM_IDENTITY",
            SubjectType::Administrator => "ADMINISTRATOR",
            SubjectType::SecurityOperator => "SECURITY_OPERATOR",
        }
    }
}

/// Actor Identity（JPA-05-008 §4.2 全十二字段）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditActor {
    /// 1. Actor ID
    pub actor_id: String,
    /// 2. Actor Type
    pub actor_type: SubjectType,
    /// 3. Principal ID
    pub principal_id: String,
    /// 4. Display Name
    pub display_name: Option<String>,
    /// 5. Organization ID
    pub organization_id: Option<String>,
    /// 6. Role References
    pub role_references: Vec<String>,
    /// 7. Authentication Context
    pub authentication_context: Option<String>,
    /// 8. Session ID
    pub session_id: Option<String>,
    /// 9. Client Type
    pub client_type: Option<String>,
    /// 10. Client Version
    pub client_version: Option<String>,
    /// 11. Source Address
    pub source_address: Option<String>,
    /// 12. Identity Assurance Level
    pub identity_assurance_level: Option<String>,
}

impl AuditActor {
    /// 以本机用户构造人类主体。§4.3 明确「不能仅依赖显示名称识别主体」，
    /// 因此 `actor_id` 与 `principal_id` 都取稳定标识而不是展示名。
    /// 地址类字段一律脱敏后入库。
    pub fn for_principal(principal: impl Into<String>) -> Self {
        let principal = sanitize_diagnostic_value(&principal.into());
        Self {
            actor_id: principal.clone(),
            actor_type: SubjectType::HumanUser,
            principal_id: principal,
            display_name: None,
            organization_id: None,
            role_references: Vec::new(),
            authentication_context: Some("local-process-user".to_string()),
            session_id: None,
            client_type: Some("jpa".to_string()),
            client_version: Some(env!("CARGO_PKG_VERSION").to_string()),
            source_address: None,
            identity_assurance_level: Some("LOCAL".to_string()),
        }
    }

    /// 系统内部组件身份（`jpa doctor` 一类的自检由组件自己发起）。
    pub fn system(component: impl Into<String>) -> Self {
        let component = component.into();
        Self {
            actor_id: component.clone(),
            actor_type: SubjectType::SystemIdentity,
            principal_id: component,
            display_name: None,
            organization_id: None,
            role_references: Vec::new(),
            authentication_context: Some("in-process".to_string()),
            session_id: None,
            client_type: Some("jpa-core".to_string()),
            client_version: Some(env!("CARGO_PKG_VERSION").to_string()),
            source_address: None,
            identity_assurance_level: Some("INTERNAL".to_string()),
        }
    }
}

/// Initiator（§6.1 第 9 项、§4.4 用户与 Agent 的责任关系）：
/// 实际操作者之外，还得记下「是谁让它做的」。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Initiator {
    /// 发起主体标识
    pub actor_id: String,
    /// 发起主体类型
    pub actor_type: SubjectType,
    /// Agent 会话（Agent 代执行时必填，用于回溯是哪次推理发起的操作）
    pub agent_session_id: Option<AgentSessionId>,
    /// 责任说明（§4.4：Agent 的行为责任归属于授权用户）
    pub on_behalf_of: Option<String>,
}

impl Initiator {
    /// 用户直接发起。
    pub fn direct(actor: &AuditActor) -> Self {
        Self {
            actor_id: actor.actor_id.clone(),
            actor_type: actor.actor_type,
            agent_session_id: None,
            on_behalf_of: None,
        }
    }

    /// Agent 代用户发起。
    pub fn by_agent(actor: &AuditActor, session: AgentSessionId, on_behalf_of: &str) -> Self {
        Self {
            actor_id: actor.actor_id.clone(),
            actor_type: SubjectType::AgentIdentity,
            agent_session_id: Some(session),
            on_behalf_of: Some(sanitize_diagnostic_value(on_behalf_of)),
        }
    }
}

/// Execution Identity（§6.1 第 10 项）：执行该操作的具体组件与进程位置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionIdentity {
    /// 组件名
    pub component: String,
    /// 组件版本
    pub version: String,
    /// 执行所在主机标识
    pub host_id: Option<String>,
    /// 执行进程号
    pub pid: Option<u32>,
    /// 执行器是否已注册（JPA-05-007 §5.4「默认禁止未注册执行器」的审计侧证据）
    pub registered_executor: bool,
}

impl ExecutionIdentity {
    /// 本机进程的执行身份。
    pub fn local(component: impl Into<String>) -> Self {
        Self {
            component: component.into(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            host_id: None,
            pid: Some(std::process::id()),
            registered_executor: true,
        }
    }
}

/// 时钟来源（§6.2「如果事件来自远程 JVM 或 Agent，应保留其时钟来源和精度信息」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ClockSource {
    /// 本机墙钟
    Local,
    /// 远程 JVM 侧时钟
    RemoteJvm,
    /// Agent 侧时钟
    Agent,
}

impl ClockSource {
    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            ClockSource::Local => "LOCAL",
            ClockSource::RemoteJvm => "REMOTE_JVM",
            ClockSource::Agent => "AGENT",
        }
    }

    /// 是否为跨主机时钟（跨主机的时间戳不得默认与本机对齐）。
    pub const fn is_remote(self) -> bool {
        !matches!(self, ClockSource::Local)
    }
}

/// Clock Metadata（§6.1 第 7 项、§6.2 末段、§16.6 来源时钟信息）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClockMetadata {
    /// 时钟域标识（复用 kernel `ClockDomainId`）
    pub clock_domain: String,
    /// 时间尺度（UTC / LOCAL / MONOTONIC …）
    pub time_scale: String,
    /// 精度（纳秒）。用纳秒而不是微秒：kernel 时间戳的默认精度是 1ns，
    /// 折算成微秒会被截断成 0，等于把「我们知道精度」说成「我们没有精度」。
    pub precision_nanos: i64,
    /// 不确定半径（纳秒）
    pub uncertainty_nanos: i64,
    /// 时钟来源
    pub source: ClockSource,
    /// 是否已与其他主机对齐。默认 `false`——不能默认不同主机时间一致。
    pub synchronized: bool,
    /// 源序列号（§16.6 乱序事件：远程事件可能乱序到达）
    pub source_sequence: Option<u64>,
}

impl ClockMetadata {
    /// 从 kernel 时间戳提取时钟信息（本机来源）。
    pub fn from_timestamp(stamp: &Timestamp) -> Self {
        Self {
            clock_domain: stamp.clock_domain.as_str().to_string(),
            time_scale: stamp.time_scale.label().to_string(),
            precision_nanos: stamp.precision.as_nanos(),
            uncertainty_nanos: stamp.uncertainty.as_nanos(),
            source: ClockSource::Local,
            synchronized: false,
            source_sequence: None,
        }
    }

    /// 标记为远程时钟来源（JVM / Agent），并带上源序列号。
    pub fn remote(stamp: &Timestamp, source: ClockSource, sequence: Option<u64>) -> Self {
        let mut meta = Self::from_timestamp(stamp);
        meta.source = source;
        meta.synchronized = false;
        meta.source_sequence = sequence;
        meta
    }
}

/// §6.4 明列禁记项的键名片段。
///
/// kernel 的 [`jpa_kernel::FORBIDDEN_DIAGNOSTIC_KEYS`] 覆盖的是命令行/环境变量/系统属性，
/// §6.4 还额外点名「密码 / Token / 私钥」——两类必须合并判定，否则一个名为
/// `ldap_password` 的参数会原样进审计文件。
const SENSITIVE_KEY_FRAGMENTS: [&str; 12] = [
    "password",
    "passwd",
    "pwd",
    "token",
    "secret",
    "privatekey",
    "apikey",
    "accesskey",
    "credential",
    "authorization",
    "cookie",
    "sessionkey",
];

/// 键名是否属于禁记项（大小写 / 分隔符不敏感）。
pub fn is_sensitive_key(key: &str) -> bool {
    if is_forbidden_diagnostic_key(key) {
        return true;
    }
    let compact: String = key
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    SENSITIVE_KEY_FRAGMENTS
        .iter()
        .any(|frag| compact.contains(frag))
}

/// Operation Parameters（§6.1 第 18 项、§6.4）。
///
/// §6.4 禁止无条件记录密码 / Token / 私钥 / 完整请求正文 / 业务对象内容 / 原始敏感参数。
/// 这里用 kernel 的禁用键清单做**写入即拦截**：命中即替换为 `<redacted>` 并计数，
/// 而不是指望调用方自觉。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OperationParameters {
    fields: BTreeMap<String, String>,
    redacted: u32,
}

impl OperationParameters {
    /// 空参数集。
    pub fn new() -> Self {
        Self::default()
    }

    /// 记录一个参数。键名命中禁用清单，或值看起来像 `key=value` 形式的敏感项时，
    /// 只保留脱敏后的值。
    pub fn insert(&mut self, key: impl Into<String>, value: impl Into<String>) -> &mut Self {
        let key = key.into();
        let raw = value.into();
        if is_sensitive_key(&key) {
            self.fields.insert(key, "<redacted>".to_string());
            self.redacted += 1;
            return self;
        }
        self.fields.insert(key, sanitize_diagnostic_value(&raw));
        self
    }

    /// 已记录的参数（只读）。
    pub fn get(&self, key: &str) -> Option<&str> {
        self.fields.get(key).map(String::as_str)
    }

    /// 参数条数。
    pub fn len(&self) -> usize {
        self.fields.len()
    }

    /// 是否为空（`clippy::len_without_is_empty`）。
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }

    /// 被脱敏掉的参数个数——审计查询要能回答「这条记录藏了几件事」。
    pub fn redacted_count(&self) -> u32 {
        self.redacted
    }

    /// 参数名列表（不含值），供 CLI 摘要展示。
    pub fn keys(&self) -> Vec<&str> {
        self.fields.keys().map(String::as_str).collect()
    }
}

/// Authorization Context（§6.1 第 19 项、§9.1 十字段）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AuthorizationContext {
    /// 1. 授权主体
    pub subject: String,
    /// 2. 授权目标
    pub target: String,
    /// 3. 授权操作
    pub operation: String,
    /// 4. 授权范围
    pub scope: String,
    /// 5. 授权原因
    pub reason: String,
    /// 6. 授权时间（毫秒）
    pub granted_at_millis: Option<i64>,
    /// 7. 有效期（毫秒）
    pub valid_until_millis: Option<i64>,
    /// 8. 撤销时间（毫秒）
    pub revoked_at_millis: Option<i64>,
    /// 9. 撤销主体
    pub revoked_by: Option<String>,
    /// 10. 关联诊断任务
    pub task_ref: Option<String>,
    /// 审批身份（§9.5 审批与执行关联：每个需审批的操作要能回溯审批记录）
    pub approval_id: Option<String>,
}

/// Policy Context（§6.1 第 20 项、JPA-05-007 §5.5 五字段）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyContext {
    /// 做出判定的策略引擎名
    pub engine: String,
    /// §5.5 五字段（策略 ID / 版本 / 匹配结果 / 风险评估版本 / 授权规则版本）
    pub provenance: PolicyProvenance,
}

/// Risk Assessment（§6.1 第 21 项、JPA-05-007 §4.6 要素）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RiskRecord {
    /// 目标环境等级
    pub environment: EnvironmentLevel,
    /// 基础风险
    pub base_risk: RiskLevel,
    /// 有效风险（含环境与非预算修正）
    pub effective_risk: RiskLevel,
    /// 是否需要显式授权
    pub authorization_required: bool,
    /// 是否需要审批
    pub approval_required: bool,
    /// 附加限制
    pub restrictions: Vec<String>,
    /// 风险评估版本（§4.6「风险评估结果必须可追溯」）
    pub assessment_version: String,
}

impl RiskRecord {
    /// 由 `jpa_security` 的风险评估结果构造，保留风险升降过程而不是只留终值——
    /// 事后复盘需要知道「为什么一个 R2 操作最后按 R4 处理」。
    pub fn from_assessment(
        assessment: &jpa_security::RiskAssessment,
        version: impl Into<String>,
    ) -> Self {
        Self {
            environment: assessment.environment,
            base_risk: assessment.base_risk,
            effective_risk: assessment.effective_risk,
            authorization_required: assessment.required_authorization,
            approval_required: assessment.required_approval,
            restrictions: assessment.restrictions.clone(),
            assessment_version: version.into(),
        }
    }
}

/// Error Information（§6.1 第 23 项、§6.6 六字段）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditErrorInfo {
    /// 1. Error Code
    pub code: String,
    /// 2. Error Category
    pub category: String,
    /// 3. Error Message（已脱敏）
    pub message: String,
    /// 4. Failure Stage
    pub failure_stage: String,
    /// 5. Retryable
    pub retryable: bool,
    /// 6. Related Component
    pub related_component: String,
}

impl AuditErrorInfo {
    /// 从错误摘要构造；消息一律过脱敏管线（§6.6 末段）。
    pub fn new(
        code: impl Into<String>,
        category: impl Into<String>,
        message: impl Into<String>,
        failure_stage: impl Into<String>,
        retryable: bool,
        related_component: impl Into<String>,
    ) -> Self {
        Self {
            code: code.into(),
            category: category.into(),
            message: sanitize_diagnostic_value(&message.into()),
            failure_stage: failure_stage.into(),
            retryable,
            related_component: related_component.into(),
        }
    }
}

/// Resource Usage（§6.1 第 24 项、§13.2 资源审计指标的最小子集）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AuditResourceUsage {
    /// 实际持续毫秒
    pub duration_millis: Option<u64>,
    /// 消耗 CPU 秒
    pub cpu_seconds: Option<u64>,
    /// 峰值内存字节
    pub peak_memory_bytes: Option<u64>,
    /// 落盘字节
    pub disk_bytes: Option<u64>,
    /// 是否发生资源超限（§13.5）
    pub exceeded: bool,
}

/// Result（§6.1 第 22 项、§6.5 九要素）——执行结果的可核对视图。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AuditResultContext {
    /// 是否降级（§6.5 第 5 项）
    pub degraded: bool,
    /// 是否重试（第 6 项）
    pub retried: bool,
    /// 是否资源超限（第 7 项）
    pub resource_exceeded: bool,
    /// 是否存在数据缺失（第 8 项）
    pub data_missing: bool,
    /// 是否需要人工处理（第 9 项）
    pub needs_human_action: bool,
    /// 实际执行目标（可能与请求目标不同，第 2 项）
    pub effective_target: Option<String>,
    /// 开始时间（毫秒，第 3 项）
    pub started_at_millis: Option<i64>,
    /// 结束时间（毫秒，第 4 项）
    pub finished_at_millis: Option<i64>,
}

impl AuditResultContext {
    /// 由结果推导默认九要素。降级/重试/超限等只能由调用方显式改写，
    /// 默认值一律为「没有发生」——把未知当作否，比当作是安全。
    pub fn for_outcome(outcome: AuditOutcome) -> Self {
        Self {
            needs_human_action: outcome.needs_attention(),
            ..Default::default()
        }
    }
}

/// 数据分级（§6.1 第 26 项 `Data Classification`）。
///
/// 偏差登记：JPA-05-008 只给出字段名而未定义取值域（§3.2/§6.4 均无枚举表），
/// 本实现采用四级。该划分仅用于审计侧标记“这条记录能给谁看”，
/// 不等同于存储侧加密策略；与 JPA-07-005 的映射待 P2 ADR 确定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DataClassification {
    /// 可公开
    Public,
    /// 仅本机使用者可见（默认）
    Internal,
    /// 含运行时数据/路径/类名，需脱敏后分享
    Sensitive,
    /// 含对象内容或凭证痕迹，不得导出
    Restricted,
}

impl DataClassification {
    /// 全部四级。
    pub const ALL: [DataClassification; 4] = [
        DataClassification::Public,
        DataClassification::Internal,
        DataClassification::Sensitive,
        DataClassification::Restricted,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            DataClassification::Public => "PUBLIC",
            DataClassification::Internal => "INTERNAL",
            DataClassification::Sensitive => "SENSITIVE",
            DataClassification::Restricted => "RESTRICTED",
        }
    }

    /// 是否需要脱敏后才能导出。
    pub const fn restricts_export(self) -> bool {
        matches!(self, DataClassification::Restricted)
    }
}

/// Application Context（§6.1 第 12 项）：被分析的应用与被操作 JVM 的运行上下文。
///
/// 与 [`ExecutionIdentity`] 区别：这里记的是“对哪个应用做的”，
/// 那里记的是“由哪个 JPA 组件执行的”。两者混用会导致审计无法回答
/// “谁对哪个生产服务做了什么”。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ApplicationContext {
    /// 应用标识（主类 / war 名 / 服务名，已脱敏）
    pub application: Option<String>,
    /// 应用版本
    pub application_version: Option<String>,
    /// 环境标识（开发 / 预发 / 生产，脱敏后）
    pub environment: Option<String>,
    /// 目标 JVM 实例标识（§6.3 关联标识之一）
    pub jvm_instance_id: Option<String>,
    /// 被分析进程的 PID（只能作为观测属性，不得当身份，JPA-02-002 §7.5）
    pub pid: Option<u32>,
}

impl ApplicationContext {
    /// 从目标描述构造（只记脱敏后的应用标识）。
    pub fn for_target(target: impl Into<String>) -> Self {
        Self {
            application: Some(sanitize_diagnostic_value(&target.into())),
            ..Default::default()
        }
    }
}

/// 审计记录自身的来源（§6.1 第 28 项 `Provenance`）。
///
/// 与 kernel `Provenance`（描述**被分析数据**的来源）语义不同：这里描述的是
/// 「这条审计记录是谁、在哪个组件、以哪套规则生成的」。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditProvenance {
    /// 生成组件
    pub producer: String,
    /// 生成器版本
    pub producer_version: String,
    /// 事件模型版本（与 `AuditEvent::event_version` 一致，冗余便于按版本检索）
    pub schema_version: String,
    /// 采集/生成方式
    pub method: String,
    /// 是否为审计故障期间的延迟写入（§16.4 第 4 条）。
    ///
    /// 这一位必须随记录一起落盘：否则补传后的记录看起来像
    /// 「故障当时就写成功了」，时间序与事实序就被抹平了。
    #[serde(default)]
    pub deferred: bool,
}

impl AuditProvenance {
    /// 本进程生成。
    pub fn local(producer: impl Into<String>, method: impl Into<String>) -> Self {
        let version = env!("CARGO_PKG_VERSION").to_string();
        Self {
            producer: producer.into(),
            producer_version: version.clone(),
            schema_version: version,
            method: method.into(),
            deferred: false,
        }
    }
}

/// 链路上下文（§6.1 第 17 项 Trace Context 的补充部分）。
///
/// `AuditEvent.trace_id` 直接承载 §6.3 的 Trace ID；这里补的是 Span 侧信息，
/// 并显式标注该链路是否来自被分析 JVM——JPA-07-001 §13.3 要求内部 Trace 与
/// 被分析 JVM 的分布式 Trace 命名空间隔离，`remote = true` 就是越界信号。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TraceContext {
    /// Trace ID（与 `AuditEvent.trace_id` 同源，冗余存放使 Trace Context 单独可读）
    pub trace_id: Option<TraceId>,
    /// Span ID
    pub span_id: Option<SpanId>,
    /// 父 Span ID
    pub parent_span_id: Option<SpanId>,
    /// 是否取自被分析 JVM 的分布式链路（审计链必须为 `false`）
    pub remote: bool,
}

impl TraceContext {
    /// 内部链路（JPA 自己的 Trace/Span）。
    pub fn internal(trace: TraceId, span: Option<SpanId>) -> Self {
        Self {
            trace_id: Some(trace),
            span_id: span,
            parent_span_id: None,
            remote: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AuditAction;

    #[test]
    fn event_type_and_operation_kind_cover_the_spec_tables() {
        assert_eq!(AuditEventType::ALL.len(), 14, "§3.2 分类必须 14 项");
        assert_eq!(OperationKind::ALL.len(), 20, "§3.3 操作类型必须 20 项");
        assert_eq!(SubjectType::ALL.len(), 7, "§4.1 主体类型必须 7 项");
        let labels: Vec<&str> = AuditEventType::ALL.iter().map(|t| t.label()).collect();
        assert_eq!(labels[0], "IDENTITY");
        assert_eq!(labels[13], "AUDIT_MANAGEMENT");
        assert_eq!(OperationKind::EmergencyStop.label(), "EMERGENCY_STOP");
        assert_eq!(SubjectType::SecurityOperator.label(), "SECURITY_OPERATOR");
        // 每个枚举值都能被序列化，且标签唯一
        let mut unique = labels.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), 14);
    }

    #[test]
    fn derivation_is_total_and_sane() {
        assert_eq!(
            AuditEventType::for_action(AuditAction::PolicyDeny),
            AuditEventType::AccessControl
        );
        assert_eq!(
            AuditEventType::for_action(AuditAction::OnlineDiagnostic),
            AuditEventType::Collection
        );
        assert_eq!(
            OperationKind::for_action(AuditAction::TaskSubmit),
            OperationKind::Create
        );
        assert_eq!(
            OperationKind::for_action(AuditAction::TaskCancel),
            OperationKind::Cancel
        );
    }

    #[test]
    fn forbidden_keys_are_redacted_at_insert_time() {
        let mut params = OperationParameters::new();
        params
            .insert("duration_seconds", "30")
            .insert("password", "hunter2")
            .insert("ldap_password", "hunter3")
            .insert("token", "abcdef")
            .insert("command_line", "java -jar app.jar")
            .insert("target_jvm", "jvm-instance-id");
        assert_eq!(params.get("duration_seconds"), Some("30"));
        assert_eq!(params.get("password"), Some("<redacted>"));
        assert_eq!(params.get("ldap_password"), Some("<redacted>"));
        assert_eq!(params.get("token"), Some("<redacted>"));
        assert_eq!(
            params.get("command_line"),
            Some("<redacted>"),
            "kernel 清单同样生效"
        );
        assert_eq!(params.redacted_count(), 4);
        // §6.4 约束的是「值」，参数存在性本身是审计信息：审查者需要知道
        // 「这次操作传了密码」而不能只看到条数变少。
        assert_eq!(params.len(), 6, "命中禁记项只脱敏值，不删字段");
        assert!(!params.is_empty());
        // 明文绝不能从序列化结果里漏出去
        let json = serde_json::to_string(&params).expect("可序列化");
        assert!(!json.contains("hunter2"), "{json}");
        assert!(!json.contains("abcdef"), "{json}");
        assert!(!json.contains("app.jar"), "{json}");
        assert!(json.contains("\"fields\""), "{json}");
        assert!(is_sensitive_key("AWS_SecretKey"));
        assert!(!is_sensitive_key("sampling_interval"));
    }

    #[test]
    fn parameter_fields_are_ordered_for_canonical_hashing() {
        let mut a = OperationParameters::new();
        a.insert("zeta", "1")
            .insert("alpha", "2")
            .insert("mid", "3");
        let mut b = OperationParameters::new();
        b.insert("mid", "3")
            .insert("alpha", "2")
            .insert("zeta", "1");
        assert_eq!(
            serde_json::to_string(&a).unwrap(),
            serde_json::to_string(&b).unwrap(),
            "插入顺序不得影响序列化结果，否则哈希链会假性断链"
        );
        assert_eq!(a.keys(), vec!["alpha", "mid", "zeta"]);
    }

    #[test]
    fn actor_identifies_by_stable_principal_not_display_name() {
        let actor = AuditActor::for_principal("/Users/alice");
        assert_eq!(actor.actor_id, "/Users/<user>");
        assert_eq!(actor.principal_id, actor.actor_id);
        assert_eq!(actor.actor_type, SubjectType::HumanUser);
        assert!(actor.display_name.is_none(), "不得只靠显示名称识别主体");
        let system = AuditActor::system("jpa-doctor");
        assert_eq!(system.actor_type, SubjectType::SystemIdentity);
        assert_eq!(system.authentication_context.as_deref(), Some("in-process"));
    }

    #[test]
    fn initiator_keeps_agent_accountability() {
        let actor = AuditActor::system("jpa-agent");
        let direct = Initiator::direct(&actor);
        assert_eq!(direct.actor_id, actor.actor_id);
        assert!(direct.agent_session_id.is_none());
        let agent = Initiator::by_agent(&actor, AgentSessionId::new(), "/Users/bob");
        assert_eq!(agent.actor_type, SubjectType::AgentIdentity);
        assert!(agent.agent_session_id.is_some());
        assert_eq!(agent.on_behalf_of.as_deref(), Some("/Users/<user>"));
    }

    #[test]
    fn clock_metadata_does_not_assume_cross_host_agreement() {
        let stamp = Timestamp::now();
        let local = ClockMetadata::from_timestamp(&stamp);
        assert_eq!(local.source, ClockSource::Local);
        assert!(!local.synchronized, "本机时钟也不得声称已跨主机对齐");
        assert_eq!(local.clock_domain, "host:wall-clock");
        assert_eq!(local.time_scale, "UTC");
        assert_eq!(
            local.precision_nanos, 1,
            "本机时钟精度按 kernel 时间戳原样保留"
        );
        assert_eq!(local.source_sequence, None);
        let remote = ClockMetadata::remote(&stamp, ClockSource::RemoteJvm, Some(7));
        assert_eq!(remote.source, ClockSource::RemoteJvm);
        assert!(!remote.synchronized);
        assert_eq!(remote.source_sequence, Some(7));
        assert!(ClockSource::Agent.is_remote() && !ClockSource::Local.is_remote());
    }

    fn event() -> TraceContext {
        TraceContext::internal(TraceId::new(), Some(SpanId::new()))
    }

    #[test]
    fn trace_context_flags_cross_namespace_as_remote() {
        let internal = event();
        assert!(internal.trace_id.is_some(), "链路上下文必须自带 Trace ID");
        assert!(internal.parent_span_id.is_none());
        assert!(!internal.remote);
        let leaked = TraceContext {
            remote: true,
            ..internal
        };
        assert!(leaked.remote, "被分析 JVM 的链路一旦被写进审计链必须可辨");
    }

    #[test]
    fn classification_and_application_context_are_conservative() {
        assert_eq!(DataClassification::ALL.len(), 4);
        assert_eq!(DataClassification::Restricted.label(), "RESTRICTED");
        assert!(DataClassification::Restricted.restricts_export());
        assert!(!DataClassification::Internal.restricts_export());
        let app = ApplicationContext::for_target("/Users/alice/orders-1.3.war");
        assert_eq!(
            app.application.as_deref(),
            Some("/Users/<user>/orders-1.3.war")
        );
        assert_eq!(app.pid, None, "PID 只是观测属性，不得当身份");
        let outcome = AuditResultContext::for_outcome(AuditOutcome::Denied);
        assert!(outcome.needs_human_action);
        assert!(!outcome.degraded);
        assert!(!AuditResultContext::for_outcome(AuditOutcome::Allowed).needs_human_action);
    }

    #[test]
    fn error_info_sanitizes_message() {
        let info = AuditErrorInfo::new(
            "E-SEC-003",
            "PERMISSION_DENIED",
            "token=secret123 访问 /Users/alice/app.jar 被拒",
            "ADMISSION",
            false,
            "jpa-security",
        );
        assert!(!info.message.contains("secret123"), "{}", info.message);
        assert!(!info.message.contains("/Users/alice"), "{}", info.message);
        assert_eq!(info.failure_stage, "ADMISSION");
        assert!(!info.retryable);
    }
}
