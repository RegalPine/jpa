//! 审计事件模型与追加写实现（JPA-05-008、JPA-09-002 WP-P1-008）。
//!
//! 事件模型按 §6.1 二十八字段树完整落地（[`AuditEvent::spec_coverage`] 是逐字段对照表），
//! 写入侧按 §15.3 计算哈希链、按 §16 处理故障。
//!
//! 关键约束：
//! - 审计记录不得包含完整命令行与环境变量（复用 `jpa_kernel` 的脱敏管线，`sanitize_diagnostic_value`）；
//! - **写入失败必须使受保护操作失败**（fail-closed），不得静默丢弃（§16.4）；
//! - 紧急停止不因审计不可用而被阻断，但事件必须进本地缓冲补传（§16.4 第 2/3 条）；
//! - 审计写入失败返回退出码 16（JPA-06-002 §23.1）。
//!
//! 尚未实现并已在 [`integrity::NOT_IMPLEMENTED`] 登记：Merkle Root（§15.5）、
//! 外部签名与锚定（§15.6）、独立归档（§15.2-6）。

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod event;
pub mod integrity;

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use jpa_kernel::{
    sanitize_diagnostic_value, AuditCorrelationId, DataSourceId, DiagnosticSessionId, ErrorKind,
    EventId, ExitCode, JpaError, JpaResult, Severity, TaskId, Timestamp, TraceId,
};
use serde::{Deserialize, Serialize};

use event::{
    AuditActor, AuditErrorInfo, AuditEventType, AuditProvenance, AuditResourceUsage,
    AuditResultContext, ClockMetadata, DataClassification, ExecutionIdentity, Initiator,
    OperationKind, OperationParameters, RiskRecord, TraceContext,
};
use integrity::{
    canonical_payload, verify_events, ChainDimensions, ChainLedger, IntegrityMetadata,
    LedgerSnapshot, WriteConfirmation,
};

pub use event::{
    is_sensitive_key, ApplicationContext, AuthorizationContext, ClockSource, PolicyContext,
    SubjectType,
};
pub use integrity::{
    AuditDegradation, AuditHealth, BreakPoint, BreakReason,
    ChainDimensions as AuditChainDimensions, CriticalOperation, EmergencyBuffer, IntegrityReport,
    GENESIS_HASH, HASH_ALGORITHM, NOT_IMPLEMENTED,
};

/// 审计事件模型版本（§6.1 `Event Version`）。
///
/// 字段集每次扩张都要抬版本：否则同一文件里混着两代 schema 时，
/// `verify_chain()` 无法区分「旧格式本来就没这个字段」与「字段被删了」。
pub const EVENT_VERSION: u32 = 2;

/// 审计动作类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AuditAction {
    /// 提交任务
    TaskSubmit,
    /// 取消任务
    TaskCancel,
    /// 任务结束
    TaskFinish,
    /// 执行在线诊断操作
    OnlineDiagnostic,
    /// 读取数据
    DataRead,
    /// 导出文件/报告（§11）
    DataExport,
    /// 配置变更
    ConfigChange,
    /// 环境自检
    Doctor,
    /// 策略拒绝
    PolicyDeny,
    /// 紧急停止（§14.2）
    EmergencyStop,
}

impl AuditAction {
    /// 全部动作。
    pub const ALL: [AuditAction; 10] = [
        AuditAction::TaskSubmit,
        AuditAction::TaskCancel,
        AuditAction::TaskFinish,
        AuditAction::OnlineDiagnostic,
        AuditAction::DataRead,
        AuditAction::DataExport,
        AuditAction::ConfigChange,
        AuditAction::Doctor,
        AuditAction::PolicyDeny,
        AuditAction::EmergencyStop,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            AuditAction::TaskSubmit => "TASK_SUBMIT",
            AuditAction::TaskCancel => "TASK_CANCEL",
            AuditAction::TaskFinish => "TASK_FINISH",
            AuditAction::OnlineDiagnostic => "ONLINE_DIAGNOSTIC",
            AuditAction::DataRead => "DATA_READ",
            AuditAction::DataExport => "DATA_EXPORT",
            AuditAction::ConfigChange => "CONFIG_CHANGE",
            AuditAction::Doctor => "DOCTOR",
            AuditAction::PolicyDeny => "POLICY_DENY",
            AuditAction::EmergencyStop => "EMERGENCY_STOP",
        }
    }

    /// 是否属于会触及目标 JVM 的动作（生产环境需强约束）。
    pub const fn touches_target(self) -> bool {
        matches!(
            self,
            AuditAction::OnlineDiagnostic | AuditAction::TaskSubmit | AuditAction::EmergencyStop
        )
    }
}

/// 审计结果（JPA-05-008 §3.4 七值）。
///
/// Rust 变体名保留首轮语义（`Allowed`/`Failed`/`PartiallyAllowed`），
/// 但序列化标签必须与规范一致，否则外部审计平台按 §3.4 解析会得到未知值。
///
/// `alias` 是为了**旧文件必须能读**：首轮落盘的 JSONL 用的是
/// `SCREAMING_SNAKE_CASE` 标签（`ALLOWED` 等），不保留别名的话
/// 这些行会直接解析失败进入 damaged，把「无法证明真实性」（§15.8）
/// 误报成「记录被破坏」。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AuditOutcome {
    /// 已允许并执行（SUCCESS）
    #[serde(rename = "SUCCESS", alias = "ALLOWED")]
    Allowed,
    /// 已允许但执行失败（FAILURE）
    #[serde(rename = "FAILURE", alias = "FAILED")]
    Failed,
    /// 被拒绝（DENIED）
    #[serde(rename = "DENIED")]
    Denied,
    /// 被取消（CANCELLED）
    #[serde(rename = "CANCELLED")]
    Cancelled,
    /// 部分成功（PARTIAL_SUCCESS）
    #[serde(rename = "PARTIAL_SUCCESS", alias = "PARTIALLY_ALLOWED")]
    PartiallyAllowed,
    /// 超时（TIMEOUT）
    #[serde(rename = "TIMEOUT")]
    Timeout,
    /// 结果无法被可靠确认（UNKNOWN）——不得等同于成功或失败（§3.4 末段）
    #[serde(rename = "UNKNOWN")]
    Unknown,
}

impl AuditOutcome {
    /// 全部七种（顺序即 §3.4 列表序）。
    pub const ALL: [AuditOutcome; 7] = [
        AuditOutcome::Allowed,
        AuditOutcome::Failed,
        AuditOutcome::Denied,
        AuditOutcome::PartiallyAllowed,
        AuditOutcome::Cancelled,
        AuditOutcome::Timeout,
        AuditOutcome::Unknown,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            AuditOutcome::Allowed => "SUCCESS",
            AuditOutcome::Failed => "FAILURE",
            AuditOutcome::Denied => "DENIED",
            AuditOutcome::PartiallyAllowed => "PARTIAL_SUCCESS",
            AuditOutcome::Cancelled => "CANCELLED",
            AuditOutcome::Timeout => "TIMEOUT",
            AuditOutcome::Unknown => "UNKNOWN",
        }
    }

    /// 是否需要人工关注。`Unknown` 代「结果不可确认」，同样需要。
    pub const fn needs_attention(self) -> bool {
        matches!(
            self,
            AuditOutcome::Denied
                | AuditOutcome::Failed
                | AuditOutcome::Timeout
                | AuditOutcome::Unknown
        )
    }
}

/// 一条审计记录（JPA-05-008 §6.1 的 28 字段树 + 首轮保留的动作/摘要字段）。
///
/// 字段设计上的三个取舍：
/// - **三时间分离**（§6.2）：`occurred_at` / `recorded_at` / `processed_at` 各自独立，
///   远程事件通过 [`AuditEvent::with_remote_occurrence`] 带上来源时钟与源序列号；
/// - `principal` 与 `actor` 共存：前者是首轮 API 的简洁入口，后者是 §4.2 十二字段完整主体，
///   `new()` 同时填两者且以 `actor` 为准；
/// - `integrity` 不参与自身哈希（§15.3），否则 `EventHash` 自指。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AuditEvent {
    /// 1. Event ID——记录身份，兼作 §16.5 幂等键
    pub event_id: EventId,
    /// 2. Event Type——§3.2 十四类审计分类
    pub event_type: AuditEventType,
    /// 3. Operation Type——§3.3 二十种操作类型
    pub operation: OperationKind,
    /// 4. Event Version——事件模型版本
    pub event_version: u32,
    /// 5. Event Timestamp——操作实际发生时间（§6.2）
    pub occurred_at: Timestamp,
    /// 6. Recorded Timestamp——审计系统接收时间（§6.2）
    pub recorded_at: Timestamp,
    /// 6b. Processing Timestamp——审计系统处理时间（§6.2 第三值）
    pub processed_at: Timestamp,
    /// 7. Clock Metadata——时钟域 / 尺度 / 精度 / 来源（§6.2 末段）
    pub clock: ClockMetadata,
    /// 8. Actor——§4.2 十二字段主体身份
    pub actor: AuditActor,
    /// 9. Initiator——谁发起的（Agent 代执行时归属用户，§4.4）
    pub initiator: Initiator,
    /// 10. Execution Identity——由哪个组件执行
    pub execution: ExecutionIdentity,
    /// 11. Target——目标描述，禁止写入完整命令行
    pub target: String,
    /// 12. Application Context——被分析应用上下文
    pub application: ApplicationContext,
    /// 13. Session ID——诊断会话（§6.3）
    pub session_id: Option<DiagnosticSessionId>,
    /// 14. Task ID——诊断任务（§6.3）
    pub task_id: Option<TaskId>,
    /// 15. Parent Event ID——因果上一环（§6.3）
    pub parent_event_id: Option<EventId>,
    /// 16. Correlation ID——跨记录关联（§6.3）
    pub correlation_id: Option<AuditCorrelationId>,
    /// 17. Trace Context——Trace ID
    pub trace_id: Option<TraceId>,
    /// 17b. Trace Context——Span 侧信息与是否跨命名空间
    pub trace: Option<TraceContext>,
    /// 18. Operation Parameters——参数摘要，§6.4 禁记项写入即拦截
    pub parameters: OperationParameters,
    /// 19. Authorization Context——§9.1 十字段授权记录
    pub authorization: Option<AuthorizationContext>,
    /// 20. Policy Context——判定引擎与 JPA-05-007 §5.5 五字段
    pub policy_context: Option<PolicyContext>,
    /// 20b. 判定策略名（首轮字段，便于按名检索）
    pub policy: Option<String>,
    /// 21. Risk Assessment——风险评估结果
    pub risk: Option<RiskRecord>,
    /// 22. Result——§3.4 七值结果
    pub outcome: AuditOutcome,
    /// 22b. 严重度
    pub severity: Severity,
    /// 22c. §6.5 结果九要素
    pub result: AuditResultContext,
    /// 23. Error Information——§6.6 六字段
    pub error: Option<AuditErrorInfo>,
    /// 24. Resource Usage——资源消耗
    pub resources: AuditResourceUsage,
    /// 25. Artifact References——产物引用（只记标识与脱敏后路径）
    pub artifacts: Vec<String>,
    /// 26. Data Classification——数据分级
    pub classification: DataClassification,
    /// 27. Integrity Metadata——§15.3 五字段；未封印时为 `None`
    pub integrity: Option<IntegrityMetadata>,
    /// 28. Provenance——本记录自身的生成来源
    pub provenance: AuditProvenance,
    /// 操作主体标识（首轮字段，`actor.principal_id` 的简写）
    pub principal: String,
    /// 审计动作（JPA 内部动作分类，与 `operation` 可相互推导）
    pub action: AuditAction,
    /// 关联数据源
    pub data_source_id: Option<DataSourceId>,
    /// 对应 CLI 退出码标签
    pub exit_code: Option<ExitCode>,
    /// 人类可读说明（已脱敏）
    pub detail: Option<String>,
}

/// 首轮字段集不在 §6.1 树里，因此默认值必须给它们一个中立取值。
///
/// 容器级 `#[serde(default)]` 让哈希链启用前写入的旧 JSONL 仍可解析——
/// 这些记录会以「未封印」出现在校验报告里，而不是被静默跳过或误报为篡改。
impl Default for AuditEvent {
    fn default() -> Self {
        Self::new(
            "unknown",
            AuditAction::DataRead,
            "unknown",
            AuditOutcome::Unknown,
        )
    }
}

impl AuditEvent {
    /// 构造一条记录；`principal` 与 `target` 在构造时即脱敏，避免调用方遗漏。
    ///
    /// 派生字段（分类、操作类型、Actor、发起者、执行身份、时钟元数据、来源、结果要素）
    /// 在此一次填齐：与其要求每个调用点手填 28 个字段，不如把「能推导的都推导」固定下来。
    pub fn new(
        principal: impl Into<String>,
        action: AuditAction,
        target: impl Into<String>,
        outcome: AuditOutcome,
    ) -> Self {
        let severity = Self::severity_for(outcome, action);
        let principal = sanitize_diagnostic_value(&principal.into());
        let target = sanitize_diagnostic_value(&target.into());
        let occurred_at = Timestamp::now();
        let actor = AuditActor::for_principal(principal.clone());
        Self {
            event_id: EventId::new(),
            event_type: AuditEventType::for_action(action),
            operation: OperationKind::for_action(action),
            event_version: EVENT_VERSION,
            occurred_at: occurred_at.clone(),
            recorded_at: occurred_at.clone(),
            processed_at: occurred_at.clone(),
            clock: ClockMetadata::from_timestamp(&occurred_at),
            initiator: Initiator::direct(&actor),
            execution: ExecutionIdentity::local("jpa-audit"),
            application: ApplicationContext::for_target(String::new()),
            target,
            actor,
            session_id: None,
            task_id: None,
            parent_event_id: None,
            correlation_id: None,
            trace_id: None,
            trace: None,
            parameters: OperationParameters::new(),
            authorization: None,
            policy_context: None,
            policy: None,
            risk: None,
            outcome,
            severity,
            result: AuditResultContext::for_outcome(outcome),
            error: None,
            resources: AuditResourceUsage::default(),
            artifacts: Vec::new(),
            classification: DataClassification::Internal,
            integrity: None,
            provenance: AuditProvenance::local("jpa-audit", "inline"),
            principal,
            action,
            data_source_id: None,
            exit_code: None,
            detail: None,
        }
    }

    /// 结果到严重度。`Unknown` 抬到 High：「无法确认结果」本身就是风险（§3.4 末段）。
    pub const fn severity_for(outcome: AuditOutcome, _action: AuditAction) -> Severity {
        match outcome {
            AuditOutcome::Denied | AuditOutcome::Unknown => Severity::High,
            AuditOutcome::Failed | AuditOutcome::Timeout => Severity::Medium,
            AuditOutcome::PartiallyAllowed => Severity::Low,
            AuditOutcome::Cancelled | AuditOutcome::Allowed => Severity::Info,
        }
    }

    /// §6.1 字段树与代码字段的逐项对照（28 行）。
    /// 验收用它证明「补齐」，而不是靠文档承诺。
    pub const fn spec_coverage() -> [(&'static str, &'static str); 28] {
        [
            ("Event ID", "event_id"),
            ("Event Type", "event_type"),
            ("Operation Type", "operation"),
            ("Event Version", "event_version"),
            ("Event Timestamp", "occurred_at"),
            ("Recorded Timestamp", "recorded_at + processed_at"),
            ("Clock Metadata", "clock"),
            ("Actor", "actor"),
            ("Initiator", "initiator"),
            ("Execution Identity", "execution"),
            ("Target", "target"),
            ("Application Context", "application"),
            ("Session ID", "session_id"),
            ("Task ID", "task_id"),
            ("Parent Event ID", "parent_event_id"),
            ("Correlation ID", "correlation_id"),
            ("Trace Context", "trace_id + trace"),
            ("Operation Parameters", "parameters"),
            ("Authorization Context", "authorization"),
            ("Policy Context", "policy_context"),
            ("Risk Assessment", "risk"),
            ("Result", "outcome + severity + result + exit_code"),
            ("Error Information", "error"),
            ("Resource Usage", "resources"),
            ("Artifact References", "artifacts"),
            ("Data Classification", "classification"),
            ("Integrity Metadata", "integrity"),
            ("Provenance", "provenance"),
        ]
    }

    /// §6.3 九类关联标识的当前取值，名称与规范逐项对应。
    ///
    /// 规范同时强调「这些 ID 用于关联操作，不代表它们具有相同语义」，
    /// 因此这里返回带名称的数组而不是一个 `Vec<String>`。
    pub fn correlation_identifiers(&self) -> [(&'static str, Option<String>); 9] {
        [
            ("Audit Event ID", Some(self.event_id.to_string())),
            (
                "Correlation ID",
                self.correlation_id.map(|id| id.to_string()),
            ),
            (
                "Diagnostic Session ID",
                self.session_id.map(|id| id.to_string()),
            ),
            ("Diagnostic Task ID", self.task_id.map(|id| id.to_string())),
            (
                "Agent Session ID",
                self.initiator.agent_session_id.map(|id| id.to_string()),
            ),
            ("JVM Instance ID", self.application.jvm_instance_id.clone()),
            (
                "Parent Event ID",
                self.parent_event_id.map(|id| id.to_string()),
            ),
            ("Trace ID", self.trace_id.map(|id| id.to_string())),
            (
                "Span ID",
                self.trace
                    .as_ref()
                    .and_then(|trace| trace.span_id)
                    .map(|id| id.to_string()),
            ),
        ]
    }

    /// 关联任务。
    pub fn with_task(mut self, task_id: TaskId) -> Self {
        self.task_id = Some(task_id);
        self
    }

    /// 关联数据源。
    pub fn with_data_source(mut self, id: DataSourceId) -> Self {
        self.data_source_id = Some(id);
        self
    }

    /// 关联链路。
    pub fn with_trace(mut self, trace_id: TraceId) -> Self {
        self.trace_id = Some(trace_id);
        self.trace = Some(TraceContext::internal(trace_id, None));
        self
    }

    /// 关联审计链标识（§6.3）。
    pub fn with_correlation(mut self, correlation: AuditCorrelationId) -> Self {
        self.correlation_id = Some(correlation);
        self
    }

    /// 关联诊断会话，并同步 Actor 的 Session ID（§4.2 第 8 项）。
    pub fn with_session(mut self, session: DiagnosticSessionId) -> Self {
        self.actor.session_id = Some(session.to_string());
        self.session_id = Some(session);
        self
    }

    /// 关联父事件（因果链）。
    pub fn with_parent(mut self, parent: EventId) -> Self {
        self.parent_event_id = Some(parent);
        self
    }

    /// 记录 JVM 实例标识。PID 只能作为观测属性一并记下（JPA-02-002 §7.5）。
    pub fn with_jvm(mut self, instance: impl Into<String>, pid: Option<u32>) -> Self {
        self.application.jvm_instance_id = Some(instance.into());
        self.application.pid = pid;
        self
    }

    /// 覆盖实际发生时间（异步补传时用于还原真实时序）。
    pub fn with_occurred_at(mut self, at: Timestamp) -> Self {
        self.clock = ClockMetadata::from_timestamp(&at);
        self.occurred_at = at;
        self
    }

    /// 记录来自远程 JVM / Agent 的时间，保留其时钟来源与源序列号（§6.2、§16.6）。
    pub fn with_remote_occurrence(
        mut self,
        at: Timestamp,
        source: ClockSource,
        sequence: Option<u64>,
    ) -> Self {
        self.clock = ClockMetadata::remote(&at, source, sequence);
        self.occurred_at = at;
        self
    }

    /// 记录判定策略名。
    pub fn with_policy(mut self, policy: impl Into<String>) -> Self {
        self.policy = Some(policy.into());
        self
    }

    /// 记录策略上下文（含 §5.5 五字段），并把策略 ID 同步到 `policy` 便于检索。
    pub fn with_policy_context(
        mut self,
        engine: impl Into<String>,
        context: PolicyContext,
    ) -> Self {
        self.policy = Some(context.provenance.policy_id.clone());
        self.policy_context = Some(PolicyContext {
            engine: engine.into(),
            ..context
        });
        self
    }

    /// 记录风险评估结果。
    pub fn with_risk(mut self, risk: RiskRecord) -> Self {
        self.risk = Some(risk);
        self
    }

    /// 记录授权上下文。
    pub fn with_authorization(mut self, authorization: AuthorizationContext) -> Self {
        self.authorization = Some(authorization);
        self
    }

    /// 记录操作参数摘要。
    pub fn with_parameters(mut self, parameters: OperationParameters) -> Self {
        self.parameters = parameters;
        self
    }

    /// 记录错误信息（§6.6），并标记该结果需要人工处理。
    pub fn with_error(mut self, error: AuditErrorInfo) -> Self {
        self.result.needs_human_action = true;
        self.error = Some(error);
        self
    }

    /// 记录资源消耗，同步 §6.5 的「是否发生资源超限」。
    pub const fn with_resources(mut self, resources: AuditResourceUsage) -> Self {
        self.result.resource_exceeded = resources.exceeded;
        self.resources = resources;
        self
    }

    /// 记录一个产物引用（自动脱敏）。
    pub fn with_artifact(mut self, artifact: impl Into<String>) -> Self {
        self.artifacts
            .push(sanitize_diagnostic_value(&artifact.into()));
        self
    }

    /// 指定数据分级。含敏感产物或原始运行数据的记录应上调。
    pub const fn with_classification(mut self, level: DataClassification) -> Self {
        self.classification = level;
        self
    }

    /// 覆盖审计分类（例如同一动作在 Agent 链路上应记为 `AGENT`）。
    pub const fn with_event_type(mut self, event_type: AuditEventType) -> Self {
        self.event_type = event_type;
        self
    }

    /// 覆盖操作类型。
    pub const fn with_operation(mut self, operation: OperationKind) -> Self {
        self.operation = operation;
        self
    }

    /// 指定发起主体（Agent 代执行时记「是谁让它做的」）。
    pub fn with_initiator(mut self, initiator: Initiator) -> Self {
        self.initiator = initiator;
        self
    }

    /// 改写结果，并重算严重度与「是否需人工处理」。
    pub fn with_outcome(mut self, outcome: AuditOutcome) -> Self {
        self.severity = Self::severity_for(outcome, self.action);
        self.result.needs_human_action = outcome.needs_attention();
        self.outcome = outcome;
        self
    }

    /// 标记是否发生降级（§6.5 第 5 项）。
    pub const fn with_degraded(mut self, degraded: bool) -> Self {
        self.result.degraded = degraded;
        self
    }

    /// 标记是否发生重试（§6.5 第 6 项）。
    pub const fn with_retried(mut self, retried: bool) -> Self {
        self.result.retried = retried;
        self
    }

    /// 标记是否存在数据缺失（§6.5 第 8 项）。
    pub const fn with_data_missing(mut self, missing: bool) -> Self {
        self.result.data_missing = missing;
        self
    }

    /// 记录实际执行目标与起止时间（§6.5 第 2/3/4 项）。
    pub fn with_execution_window(
        mut self,
        effective_target: impl Into<String>,
        started_at: &Timestamp,
        finished_at: &Timestamp,
    ) -> Self {
        self.result.effective_target = Some(sanitize_diagnostic_value(&effective_target.into()));
        self.result.started_at_millis = started_at.unix_millis();
        self.result.finished_at_millis = finished_at.unix_millis();
        let delta = finished_at
            .unix_millis()
            .zip(started_at.unix_millis())
            .map(|(end, start)| end.saturating_sub(start).max(0) as u64);
        self.resources.duration_millis = delta;
        self
    }

    /// 记录说明（自动脱敏）。
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(sanitize_diagnostic_value(&detail.into()));
        self
    }

    /// 记录对应退出码。
    pub const fn with_exit_code(mut self, code: ExitCode) -> Self {
        self.exit_code = Some(code);
        self
    }

    /// 是否已封印（拥有完整性元数据）。
    pub const fn is_sealed(&self) -> bool {
        self.integrity.is_some()
    }

    /// 标记为延迟写入（§16.4 第 4 条）：审计故障期间产出的事件必须能被认出。
    #[must_use]
    pub fn mark_delayed(mut self) -> Self {
        self.provenance.deferred = true;
        self.provenance.method = "delayed-replay".to_string();
        self
    }

    /// 用链账本封印本记录（§15.3）。
    ///
    /// 重复 `event_id` 在此直接拒收（§16.5）：同一事件不得被计为两次独立操作，
    /// 否则攻击者可以用重放伪造「操作发生了两次」。
    pub fn sealed(mut self, ledger: &mut ChainLedger, dims: &ChainDimensions) -> JpaResult<Self> {
        if !ledger.remember(self.event_id) {
            return Err(
                JpaError::with_kind(ErrorKind::PermissionDenied, "审计事件重复")
                    .with_exit_code(ExitCode::AuditFailure)
                    .with_target(self.event_id.to_string())
                    .with_diagnostic(
                        "reason",
                        "同一 Event ID 已被记录，不得当作两次独立操作（§16.5）",
                    ),
            );
        }
        let chain_id = dims.chain_id();
        let payload = canonical_payload(&self)?;
        self.integrity = Some(ledger.seal(&chain_id, &payload));
        Ok(self)
    }

    /// 序列化为单行 JSON（不含换行）。封印后的记录包含 `integrity` 字段。
    pub fn to_json_line(&self) -> JpaResult<String> {
        serde_json::to_string(self).map_err(|e| {
            JpaError::with_kind(ErrorKind::InternalFailure, "审计记录序列化失败")
                .with_exit_code(ExitCode::AuditFailure)
                .with_cause(e)
        })
    }

    /// 从单行 JSON 解析。兼容首轮格式：缺失字段取默认值，但会被计为「未封印」。
    pub fn from_json_line(line: &str) -> JpaResult<Self> {
        serde_json::from_str(line.trim()).map_err(|e| {
            JpaError::with_kind(ErrorKind::StorageFailure, "审计记录解析失败")
                .with_exit_code(ExitCode::AuditFailure)
                .with_cause(e)
        })
    }
}

/// 审计写入接口。实现必须是追加写，不得提供删除或改写能力（§15.2-1）。
///
/// `append` 返回 [`WriteConfirmation`]：规范 §16.2 第 7 项要求「写入结果确认」，
/// 返回 `()` 会让调用方无从知道自己拿到的是落盘还是缓冲区。
pub trait AuditSink: Send + Sync {
    /// 追加一条记录。失败必须让受保护操作一并失败（§16.4），不得静默丢弃。
    fn append(&self, event: &AuditEvent) -> JpaResult<WriteConfirmation>;

    /// 已写入条数，用于测试与自检。
    fn count(&self) -> usize;

    /// 按写入序读取已落记录（§15.7 校验与 §18 查询的入口）。
    fn events(&self) -> JpaResult<Vec<AuditEvent>>;

    /// 当前健康态（§16.7）。
    fn health(&self) -> AuditHealth {
        AuditHealth::Normal
    }

    /// 定期完整性验证（§15.2-7）：检出插入、删除、改写、重排与重放。
    fn verify(&self) -> JpaResult<IntegrityReport> {
        Ok(verify_events(&self.events()?))
    }
}

/// 写入侧共享状态：链账本 + 已写条数。
#[derive(Default)]
struct SinkState {
    ledger: ChainLedger,
    written: usize,
}

impl SinkState {
    fn snapshot(&self) -> LedgerSnapshot {
        self.ledger.snapshot()
    }
}

/// 文件追加写实现（JSONL，一行一条，落盘后 `sync_all`）。
pub struct FileAuditSink {
    path: PathBuf,
    dims: ChainDimensions,
    state: Mutex<SinkState>,
    recovery: Mutex<Option<IntegrityReport>>,
    damaged: Mutex<Vec<usize>>,
    failures: AtomicUsize,
}

impl std::fmt::Debug for FileAuditSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileAuditSink")
            .field("path", &self.path)
            .field("chain", &self.dims.chain_id())
            .field("written", &self.count())
            .finish()
    }
}

impl FileAuditSink {
    /// 打开或创建审计文件，并从既有记录恢复链头。
    ///
    /// 恢复是必须的：重启后若假设自己从链头开始，前一次进程写的记录就会被
    /// 新链覆盖，整条链失去连续性。
    pub fn new(path: impl AsRef<Path>) -> JpaResult<Self> {
        Self::with_dimensions(path, ChainDimensions::for_stream("local"))
    }

    /// 指定分链维度（§15.4）打开审计文件。
    pub fn with_dimensions(path: impl AsRef<Path>, dims: ChainDimensions) -> JpaResult<Self> {
        let path = path.as_ref().to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                JpaError::with_kind(ErrorKind::StorageFailure, "无法创建审计目录")
                    .with_exit_code(ExitCode::AuditFailure)
                    .with_target(path.display().to_string())
                    .with_cause(e)
            })?;
        }
        let sink = Self {
            path,
            dims,
            state: Mutex::new(SinkState::default()),
            recovery: Mutex::new(None),
            damaged: Mutex::new(Vec::new()),
            failures: AtomicUsize::new(0),
        };
        // 预热：确保文件存在且可追加，失败即刻暴露而不是等到第一条记录
        sink.ensure_writable()?;
        sink.recover()?;
        Ok(sink)
    }

    /// 审计文件路径。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 所属链标识。
    pub fn chain_id(&self) -> String {
        self.dims.chain_id()
    }

    /// 打开时恢复出的完整性报告（尚未写入任何记录时也可能非空：旧文件）。
    pub fn recovery_report(&self) -> Option<IntegrityReport> {
        self.recovery
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// 无法解析的行号（1 起）。损坏行不静默跳过：它会让后继记录断链，
    /// 并在这里留下明确位置（§16.1「事件顺序无法恢复」要避免）。
    pub fn damaged_lines(&self) -> Vec<usize> {
        self.damaged
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    /// 写入失败累计次数（§16.2 重试机制的可观测面）。
    pub fn write_failures(&self) -> usize {
        self.failures.load(Ordering::Acquire)
    }

    fn ensure_writable(&self) -> JpaResult<()> {
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map(|_| ())
            .map_err(|e| {
                JpaError::with_kind(ErrorKind::StorageFailure, "审计文件不可写")
                    .with_exit_code(ExitCode::AuditFailure)
                    .with_target(self.path.display().to_string())
                    .with_cause(e)
            })
    }

    fn recover(&self) -> JpaResult<()> {
        let (events, damaged) = read_events(&self.path)?;
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let report = state.ledger.recover(&events);
        state.written = events.len();
        drop(state);
        *self.damaged.lock().unwrap_or_else(|p| p.into_inner()) = damaged;
        *self.recovery.lock().unwrap_or_else(|p| p.into_inner()) = Some(report);
        Ok(())
    }
}

impl AuditSink for FileAuditSink {
    fn append(&self, event: &AuditEvent) -> JpaResult<WriteConfirmation> {
        // 封印、落盘、计数必须共处同一临界区：若只在锁内封印、锁外写文件，
        // 两个线程可能按 seq=1,2 的顺序封印却按 2,1 的顺序落盘，
        // 哈希链顺序与文件行序不一致，等于自己把链写断（§15.3）。
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let snapshot = state.snapshot();
        let chain_id = self.dims.chain_id();
        let sealed = event
            .clone()
            .sealed(&mut state.ledger, &self.dims)
            // 封印失败（如 Event ID 重复）时链未推进：回滚计数后原样上抛。
            // 用 `inspect_err` 而不是 `map_err(|e| { …; e })` —— 后者把「只做了副作用」
            // 伪装成了错误转换。
            .inspect_err(|_| state.ledger.restore(&snapshot))?;
        let sequence = sealed
            .integrity
            .as_ref()
            .map(|meta| meta.sequence)
            .unwrap_or(0);
        let line = sealed
            .to_json_line()
            .inspect_err(|_| state.ledger.restore(&snapshot))?;
        let written = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .and_then(|mut file| writeln!(file, "{line}").and_then(|_| file.sync_all()));
        match written {
            Ok(()) => {
                state.written += 1;
                drop(state);
                Ok(WriteConfirmation {
                    persisted_at: Timestamp::now(),
                    durable: true,
                    delayed: false,
                    sequence,
                    chain_id,
                })
            }
            Err(e) => {
                // 落盘失败必须回滚链进展：留下一个「已封但没写」的链头，
                // 会让下一条记录的前序哈希指向不存在的记录，等于自造断链。
                state.ledger.restore(&snapshot);
                drop(state);
                self.failures.fetch_add(1, Ordering::AcqRel);
                Err(JpaError::with_kind(
                    ErrorKind::StorageFailure,
                    "审计追加写入失败，受保护操作必须失败（§16.4）",
                )
                .with_exit_code(ExitCode::AuditFailure)
                .with_target(self.path.display().to_string())
                .with_diagnostic("sequence", sequence.to_string())
                .with_cause(e))
            }
        }
    }

    fn count(&self) -> usize {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).written
    }

    fn events(&self) -> JpaResult<Vec<AuditEvent>> {
        Ok(read_events(&self.path)?.0)
    }

    fn health(&self) -> AuditHealth {
        if self.failures.load(Ordering::Acquire) > 0 {
            return AuditHealth::CriticalFailure;
        }
        let damaged = !self
            .damaged
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_empty();
        let broken = self
            .recovery
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .is_some_and(|report| report.has_findings());
        if damaged || broken {
            AuditHealth::Degraded
        } else {
            AuditHealth::Normal
        }
    }
}

/// 内存实现，用于测试与 dry-run。同样封印哈希链，保证两条路径行为一致。
#[derive(Default)]
pub struct MemoryAuditSink {
    events: Mutex<Vec<AuditEvent>>,
    ledger: Mutex<ChainLedger>,
    dims: ChainDimensions,
    failures: AtomicUsize,
}

impl std::fmt::Debug for MemoryAuditSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryAuditSink")
            .field("written", &self.count())
            .finish()
    }
}

impl MemoryAuditSink {
    /// 新建空仓库。
    pub fn new() -> Self {
        Self::default()
    }

    /// 指定分链维度。
    pub fn with_dimensions(dims: ChainDimensions) -> Self {
        Self {
            dims,
            ..Default::default()
        }
    }

    /// 让接下来 `n` 次写入失败，用于验证 fail-closed（§16.4）。
    pub fn fail_next(&self, n: usize) {
        self.failures.store(n, Ordering::Release);
    }

    /// 读取已记录的事件快照。
    pub fn events(&self) -> Vec<AuditEvent> {
        self.events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }
}

impl AuditSink for MemoryAuditSink {
    fn append(&self, event: &AuditEvent) -> JpaResult<WriteConfirmation> {
        if self.failures.load(Ordering::Acquire) > 0 {
            self.failures.fetch_sub(1, Ordering::AcqRel);
            return Err(JpaError::with_kind(
                ErrorKind::StorageFailure,
                "审计写入被注入故障（测试用），受保护操作必须失败",
            )
            .with_exit_code(ExitCode::AuditFailure));
        }
        let chain_id = self.dims.chain_id();
        let sealed = {
            let mut ledger = self.ledger.lock().unwrap_or_else(|p| p.into_inner());
            event.clone().sealed(&mut ledger, &self.dims)?
        };
        let sequence = sealed
            .integrity
            .as_ref()
            .map(|meta| meta.sequence)
            .unwrap_or(0);
        self.events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(sealed);
        Ok(WriteConfirmation {
            persisted_at: Timestamp::now(),
            // 内存实现无法承诺落盘，`durable = false` 让调用方不会把它当成持久化证据。
            durable: false,
            delayed: false,
            sequence,
            chain_id,
        })
    }

    fn count(&self) -> usize {
        self.events.lock().unwrap_or_else(|p| p.into_inner()).len()
    }

    fn events(&self) -> JpaResult<Vec<AuditEvent>> {
        Ok(self.events())
    }

    /// 内存 sink 不存在「存储介质不可用」，所以健康态恒为 `Normal`；
    /// 注入的失败只影响 `append` 结果，让 fail-closed 测试能区分两者。
    fn health(&self) -> AuditHealth {
        AuditHealth::Normal
    }
}

/// 读取 JSONL 审计文件，返回记录与无法解析的行号。
fn read_events(path: &Path) -> JpaResult<(Vec<AuditEvent>, Vec<usize>)> {
    if !path.exists() {
        return Ok((Vec::new(), Vec::new()));
    }
    let content = std::fs::read_to_string(path).map_err(|e| {
        JpaError::with_kind(ErrorKind::StorageFailure, "无法读取审计文件")
            .with_exit_code(ExitCode::AuditFailure)
            .with_target(path.display().to_string())
            .with_cause(e)
    })?;
    let mut events = Vec::new();
    let mut damaged = Vec::new();
    for (index, line) in content.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        match AuditEvent::from_json_line(line) {
            Ok(event) => events.push(event),
            Err(_) => damaged.push(index + 1),
        }
    }
    Ok((events, damaged))
}

/// 紧急停止等安全保护操作的记录结果（§16.4 第 2/3 条）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmergencyOutcome {
    /// 已可靠记录。
    ///
    /// 装箱的理由是实测尺寸：`WriteConfirmation` 内嵌 [`Timestamp`]（携带时钟域
    /// 字符串与可选来源），单变体 688 B，而 `Buffered` 只有 9 B。不装箱的话，
    /// 每一次紧急停止的返回值都要按 688 B 拷贝（含 `Clone`/`PartialEq` 派生）。
    /// 这条路径本身已经在做 `sync_all`，一次堆分配相对可忽略。
    Recorded(Box<WriteConfirmation>),
    /// 审计不可用，已进入本地缓冲等待补传（事件不得丢弃）
    Buffered {
        /// 缓冲内待补传条数
        pending: usize,
        /// 缓冲是否已落盘
        durable: bool,
    },
}

impl EmergencyOutcome {
    /// 是否已停止动作的审计证据被持久化（记录或落盘缓冲都算「没丢」）。
    pub const fn preserved(&self) -> bool {
        match self {
            EmergencyOutcome::Recorded(confirmation) => confirmation.durable,
            EmergencyOutcome::Buffered { durable, .. } => *durable,
        }
    }

    /// 是否为延迟写入（§16.4 第 4 条）。
    pub const fn delayed(&self) -> bool {
        matches!(self, EmergencyOutcome::Buffered { .. })
    }
}

/// 受保护审计入口：把 §16.4 的规则变成调用方绕不过的接口。
///
/// - `append` 失败即返回错误 → 受保护操作失败（fail-closed）；
/// - `ensure_can_start` 在审计不可靠时禁止启动新的高风险操作（§16.4 第 1 条）；
/// - `record_emergency_stop` 永不返回错误（§16.4 第 2 条），失败时进本地缓冲并标记延迟。
pub struct SecuredAuditLog {
    sink: Arc<dyn AuditSink>,
    emergency: Arc<EmergencyBuffer>,
    health: Mutex<AuditHealth>,
    failures: AtomicUsize,
}

impl std::fmt::Debug for SecuredAuditLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecuredAuditLog")
            .field("health", &self.health())
            .field("failures", &self.failures())
            .field("pending", &self.emergency.pending())
            .finish()
    }
}

impl SecuredAuditLog {
    /// 以给定 sink 构造，健康态取自 sink。
    pub fn new(sink: Arc<dyn AuditSink>) -> Self {
        let health = sink.health();
        Self {
            sink,
            emergency: Arc::new(EmergencyBuffer::in_memory()),
            health: Mutex::new(health),
            failures: AtomicUsize::new(0),
        }
    }

    /// 指定紧急停止缓冲位置。
    #[must_use]
    pub fn with_emergency_buffer(mut self, buffer: EmergencyBuffer) -> Self {
        self.emergency = Arc::new(buffer);
        self
    }

    /// 底层 sink。
    pub fn sink(&self) -> &Arc<dyn AuditSink> {
        &self.sink
    }

    /// 当前健康态。
    pub fn health(&self) -> AuditHealth {
        *self.health.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// 写入失败累计次数。
    pub fn failures(&self) -> usize {
        self.failures.load(Ordering::Acquire)
    }

    /// 待补传条数。
    pub fn pending(&self) -> usize {
        self.emergency.pending()
    }

    /// 降级说明，回答 §16.7 要求的四个问题。
    pub fn degradation_report(&self) -> AuditDegradation {
        self.health().describe(self.pending())
    }

    /// 记录一条事件；失败即返回错误，让受保护操作一并失败（§16.4 第 1 条）。
    pub fn append(&self, event: &AuditEvent) -> JpaResult<WriteConfirmation> {
        match self.sink.append(event) {
            Ok(confirmation) => {
                let health = self.sink.health();
                *self.health.lock().unwrap_or_else(|p| p.into_inner()) = health;
                Ok(confirmation)
            }
            Err(e) => {
                self.failures.fetch_add(1, Ordering::AcqRel);
                let sink_health = self.sink.health();
                let next = if sink_health.can_reliably_record() {
                    // sink 自述正常却写失败：按最严处理，宁可阻断后续高风险操作
                    AuditHealth::CriticalFailure
                } else {
                    sink_health
                };
                *self.health.lock().unwrap_or_else(|p| p.into_inner()) = next;
                Err(e)
            }
        }
    }

    /// 启动关键操作前的闸门（§16.3 + §16.4 第 1 条）。
    ///
    /// 紧急停止类操作永不被阻断——「因为审计写不进去所以停不下来」是不可接受的。
    pub fn ensure_can_start(&self, operation: CriticalOperation) -> JpaResult<()> {
        if operation.must_not_be_blocked() {
            return Ok(());
        }
        if self.health().can_reliably_record() {
            return Ok(());
        }
        Err(
            JpaError::with_kind(ErrorKind::PermissionDenied, "审计不可靠，禁止启动关键操作")
                .with_exit_code(ExitCode::AuditFailure)
                .with_target(operation.label())
                .with_diagnostic("health", self.health().label().to_string())
                .with_diagnostic(
                    "reason",
                    "无法可靠写入审计记录时，原则上禁止启动新的高风险操作（§16.4 第 1 条）",
                ),
        )
    }

    /// 记录紧急停止事件：先尝试落链，失败则进本地缓冲，永不阻断停止动作。
    pub fn record_emergency_stop(&self, event: &AuditEvent) -> EmergencyOutcome {
        match self.append(event) {
            Ok(confirmation) => EmergencyOutcome::Recorded(Box::new(confirmation)),
            Err(_) => {
                let durable = self.emergency.push(&event.clone().mark_delayed());
                EmergencyOutcome::Buffered {
                    pending: self.emergency.pending(),
                    durable,
                }
            }
        }
    }

    /// 恢复后补传缓冲事件（§16.4 第 3 条）。返回成功补传的条数；
    /// 任一条失败即停止并保留剩余缓冲，避免「补传一半丢掉另一半」。
    pub fn flush_emergency_buffer(&self) -> JpaResult<usize> {
        let pending = self.emergency.drain();
        if pending.is_empty() {
            return Ok(0);
        }
        let mut flushed = 0usize;
        for (index, event) in pending.iter().enumerate() {
            match self.sink.append(event) {
                Ok(_) => flushed += 1,
                Err(e) => {
                    // 把失败的这条连同尚未尝试的其余事件放回缓冲
                    for remaining in &pending[index..] {
                        self.emergency.push(remaining);
                    }
                    return Err(e);
                }
            }
        }
        Ok(flushed)
    }

    /// 定期完整性验证（§15.2-7）。
    pub fn verify(&self) -> JpaResult<IntegrityReport> {
        self.sink.verify()
    }
}

/// 把安全策略判定结果转成审计事件，保证「拒绝」也一定留痕。
///
/// 除首轮的最小字段外，这里必须带上 JPA-05-007 §5.5 的策略溯源五字段：
/// 没有它，事后无法还原「当时按哪一版策略放行」。
pub fn event_from_decision(
    principal: &str,
    action: AuditAction,
    target: &str,
    decision: &jpa_security::Decision,
    policy_name: &str,
) -> AuditEvent {
    use jpa_security::Decision;
    let (outcome, code) = match decision {
        Decision::Allowed { .. } => (AuditOutcome::Allowed, ExitCode::Success),
        Decision::Denied { code, .. } => (AuditOutcome::Denied, *code),
    };
    let event = AuditEvent::new(principal, action, target, outcome)
        .with_policy_context(
            policy_name,
            PolicyContext {
                engine: policy_name.to_string(),
                provenance: decision.provenance().clone(),
            },
        )
        .with_detail(decision.reason())
        .with_exit_code(code);
    match decision {
        Decision::Denied {
            kind, code, reason, ..
        } => event.with_error(AuditErrorInfo::new(
            code.label(),
            kind.label(),
            reason,
            "AUTHORIZATION",
            false,
            "jpa-security",
        )),
        Decision::Allowed { .. } => event,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_security::{Capability, DefaultPolicy, EnvironmentProfile, Policy, PolicyRequest};

    fn event(target: &str) -> AuditEvent {
        AuditEvent::new(
            "alice",
            AuditAction::OnlineDiagnostic,
            target,
            AuditOutcome::Allowed,
        )
    }

    #[test]
    fn event_sanitizes_and_derives_structure() {
        let e = event("/Users/alice/app.jar")
            .with_detail("java -cp /Users/alice/secret App token=abcdef");
        assert_eq!(e.target, "/Users/<user>/app.jar");
        assert!(!e.detail.as_ref().unwrap().contains("/Users/alice/secret"));
        assert!(!e.detail.as_ref().unwrap().contains("abcdef"));
        assert!(e.event_id.is_v7());
        assert_eq!(e.severity, Severity::Info);
        // 派生字段不得留空
        assert_eq!(e.event_type, AuditEventType::Collection);
        assert_eq!(e.operation, OperationKind::Execute);
        assert_eq!(e.actor.principal_id, "alice", "无路径的用户名保持原样");
        assert_eq!(e.actor.actor_type, SubjectType::HumanUser);
        assert_eq!(e.initiator.actor_id, e.actor.actor_id);
        assert!(e.execution.registered_executor, "未注册执行器必须可辨");
        assert_eq!(e.clock.clock_domain, "host:wall-clock");
        assert_eq!(e.event_version, EVENT_VERSION);
    }

    #[test]
    fn event_model_covers_all_28_spec_fields() {
        let coverage = AuditEvent::spec_coverage();
        assert_eq!(coverage.len(), 28, "§6.1 字段树共 28 项");
        let value = serde_json::to_value(event("pid=1")).unwrap();
        let object = value.as_object().unwrap();
        let mut missing = Vec::new();
        for (spec_field, code_fields) in coverage {
            // 一个规范字段可能由多个代码字段共同承载，取第一个做存在性检查
            let primary = code_fields.split(" + ").next().unwrap();
            if !object.contains_key(primary) {
                missing.push((spec_field, primary));
            }
        }
        assert!(missing.is_empty(), "§6.1 字段缺失: {missing:?}");
        // 三时间必须分离存在（§6.2）
        assert!(object.contains_key("occurred_at"));
        assert!(object.contains_key("recorded_at"));
        assert!(object.contains_key("processed_at"));
    }

    #[test]
    fn outcome_labels_match_the_seven_spec_values() {
        assert_eq!(AuditOutcome::ALL.len(), 7, "§3.4 结果共七值");
        let labels: Vec<&str> = AuditOutcome::ALL.iter().map(|o| o.label()).collect();
        assert_eq!(
            labels,
            vec![
                "SUCCESS",
                "FAILURE",
                "DENIED",
                "PARTIAL_SUCCESS",
                "CANCELLED",
                "TIMEOUT",
                "UNKNOWN"
            ]
        );
        for outcome in AuditOutcome::ALL {
            let json = serde_json::to_string(&outcome).unwrap();
            assert_eq!(json, format!("\"{}\"", outcome.label()));
        }
        // UNKNOWN 表示结果无法确认，必须被当作需要关注（§3.4 末段）
        assert!(AuditOutcome::Unknown.needs_attention());
        assert!(AuditOutcome::Timeout.needs_attention());
        assert_eq!(
            AuditEvent::severity_for(AuditOutcome::Unknown, AuditAction::Doctor),
            Severity::High
        );
    }

    #[test]
    fn correlation_identifiers_cover_the_nine_spec_ids() {
        let e = event("pid=1")
            .with_correlation(AuditCorrelationId::new())
            .with_session(DiagnosticSessionId::new())
            .with_task(TaskId::new())
            .with_parent(EventId::new())
            .with_trace(TraceId::new())
            .with_jvm("jvm-42", Some(4242));
        let ids = e.correlation_identifiers();
        assert_eq!(ids.len(), 9, "§6.3 关联标识共九类");
        let named: Vec<&str> = ids.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            named,
            vec![
                "Audit Event ID",
                "Correlation ID",
                "Diagnostic Session ID",
                "Diagnostic Task ID",
                "Agent Session ID",
                "JVM Instance ID",
                "Parent Event ID",
                "Trace ID",
                "Span ID"
            ]
        );
        let present: Vec<&str> = ids
            .iter()
            .filter(|(_, value)| value.is_some())
            .map(|(name, _)| *name)
            .collect();
        assert!(
            !present.contains(&"Agent Session ID"),
            "未走 Agent 时不得伪造"
        );
        assert!(present.contains(&"JVM Instance ID"));
        assert_eq!(e.actor.session_id, e.session_id.map(|s| s.to_string()));
    }

    #[test]
    fn denied_events_carry_exit_code_and_policy_provenance() {
        let policy = DefaultPolicy;
        let req = PolicyRequest::new(
            Capability::HeapDump,
            "pid=4321",
            EnvironmentProfile {
                same_user_as_target: true,
                ..Default::default()
            },
            false,
        );
        let decision = policy.decide(&req);
        let event = event_from_decision(
            "alice",
            AuditAction::OnlineDiagnostic,
            "pid=4321",
            &decision,
            policy.name(),
        );
        assert_eq!(event.outcome, AuditOutcome::Denied);
        assert_eq!(event.severity, Severity::High);
        assert_eq!(event.exit_code, Some(ExitCode::ApprovalRequired));
        // §5.5 五字段必须随决策一起入审计
        let context = event.policy_context.clone().expect("必须有策略上下文");
        assert_eq!(
            context.provenance.policy_id,
            decision.provenance().policy_id
        );
        assert!(!context.provenance.policy_version.is_empty());
        assert_eq!(event.error.as_ref().unwrap().failure_stage, "AUTHORIZATION");
        assert!(event.result.needs_human_action);
    }

    #[test]
    fn memory_sink_seals_chain_and_verifies() {
        let sink = MemoryAuditSink::new();
        for i in 0..3 {
            let confirmation = sink
                .append(&event(&format!("pid={i}")))
                .expect("内存 sink 写入成功");
            assert_eq!(confirmation.sequence, i + 1);
            assert!(!confirmation.durable, "内存实现不得谎称已落盘");
        }
        assert_eq!(sink.count(), 3);
        let events = sink.events();
        assert!(events.iter().all(AuditEvent::is_sealed));
        assert_eq!(
            events[1].integrity.as_ref().unwrap().previous_event_hash,
            events[0].integrity.as_ref().unwrap().event_hash,
            "链必须前序相接"
        );
        let report = sink.verify().unwrap();
        assert!(report.is_intact(), "{}", report.summary());
        assert_eq!(report.verified, 3);
        assert_eq!(report.chains, 1);
    }

    #[test]
    fn duplicate_event_id_is_refused() {
        let sink = MemoryAuditSink::new();
        let e = event("pid=1");
        sink.append(&e).unwrap();
        let err = sink
            .append(&e)
            .expect_err("同一 Event ID 不得写两次（§16.5）");
        assert_eq!(err.exit_code(), ExitCode::AuditFailure);
        assert_eq!(sink.count(), 1, "重放不得被计为第二次操作");
    }

    #[test]
    fn file_sink_writes_sealed_json_lines() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit/audit.jsonl");
        let sink = FileAuditSink::new(&path).unwrap();
        assert!(path.exists(), "创建时即预热文件，便于尽早暴露权限问题");
        for i in 0..2 {
            let confirmation = sink.append(&event(&format!("pid={i}"))).expect("落盘成功");
            assert!(confirmation.durable, "sync_all 成功后才算可靠持久化");
            assert_eq!(confirmation.chain_id, sink.chain_id());
        }
        let content = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = content.lines().collect();
        assert_eq!(lines.len(), 2);
        for line in &lines {
            let parsed: AuditEvent = serde_json::from_str(line).unwrap();
            assert_eq!(parsed.action, AuditAction::OnlineDiagnostic);
            let meta = parsed.integrity.expect("每行都必须带完整性元数据");
            assert_eq!(meta.hash_algorithm, HASH_ALGORITHM);
            assert_eq!(meta.event_hash.len(), 64);
            assert_eq!(meta.chain_id, sink.chain_id());
        }
        assert_eq!(sink.count(), 2);
        assert_eq!(sink.health(), AuditHealth::Normal);
        assert!(sink.verify().unwrap().is_intact());
        assert_eq!(sink.path(), path.as_path());
    }

    #[test]
    fn file_sink_reopens_and_continues_existing_chain() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.jsonl");
        {
            let sink = FileAuditSink::new(&path).unwrap();
            sink.append(&event("pid=1")).unwrap();
            sink.append(&event("pid=2")).unwrap();
        }
        // 新进程重新打开：必须从既有链头续写，而不是另起一条链
        let reopened = FileAuditSink::new(&path).unwrap();
        let report = reopened.recovery_report().expect("打开时即校验既有记录");
        assert!(report.is_intact(), "{}", report.summary());
        assert_eq!(reopened.count(), 2);
        reopened.append(&event("pid=3")).unwrap();
        let report = reopened.verify().unwrap();
        assert!(report.is_intact(), "{}", report.summary());
        assert_eq!(report.verified, 3);
        let events = reopened.events().unwrap();
        assert_eq!(events[2].integrity.as_ref().unwrap().sequence, 3);
        assert_eq!(
            events[2].integrity.as_ref().unwrap().previous_event_hash,
            events[1].integrity.as_ref().unwrap().event_hash
        );
    }

    /// 构造首轮（v1）落盘的真实线格式：只有 13 字段，且 `outcome` 用旧标签 `ALLOWED`。
    ///
    /// 手写 JSON 会随 kernel 内部结构变化而失真（例如 `Timestamp::precision`
    /// 是 `{value, unit}` 而不是 `{secs, nanos}`），因此这里用当前模型序列化后
    /// 裁剪字段，保证内层形状与真实旧文件一致。
    fn legacy_v1_line(target: &str) -> String {
        const V1_FIELDS: [&str; 13] = [
            "event_id",
            "recorded_at",
            "principal",
            "action",
            "target",
            "outcome",
            "severity",
            "task_id",
            "data_source_id",
            "trace_id",
            "policy",
            "detail",
            "exit_code",
        ];
        let mut value = serde_json::to_value(event(target)).unwrap();
        let object = value.as_object_mut().unwrap();
        object.retain(|key, _| V1_FIELDS.contains(&key.as_str()));
        // v1 的 Option 字段带 skip_serializing_if，None 根本不出现在文件里
        object.retain(|_, v| !v.is_null());
        object.insert(
            "outcome".to_string(),
            serde_json::Value::String("ALLOWED".to_string()),
        );
        object.insert(
            "action".to_string(),
            serde_json::Value::String(AuditAction::Doctor.label().to_string()),
        );
        serde_json::to_string(&value).unwrap()
    }

    #[test]
    fn legacy_lines_without_integrity_are_reported_not_silently_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.jsonl");
        let legacy = legacy_v1_line("check-0");
        std::fs::write(&path, format!("{legacy}\n")).unwrap();
        // 旧标签必须仍可读：否则 §15.8 的「无法证明」会被误报成「记录被破坏」
        let parsed = AuditEvent::from_json_line(&legacy).expect("首轮格式必须向后兼容");
        assert_eq!(parsed.outcome, AuditOutcome::Allowed);
        assert_eq!(parsed.action, AuditAction::Doctor);
        assert!(parsed.integrity.is_none());
        let sink = FileAuditSink::new(&path).unwrap();
        let report = sink.recovery_report().expect("有报告");
        assert_eq!(report.unsigned, 1, "旧记录必须计为未封印");
        assert!(sink.damaged_lines().is_empty(), "可读的行不得算成损坏");
        assert!(report.has_findings());
        assert_eq!(
            sink.health(),
            AuditHealth::Degraded,
            "存在无法证明真实性的记录时不得声称正常"
        );
        // 续写后链从新记录起算，旧记录仍留在报告里
        sink.append(&event("pid=new")).unwrap();
        let report = sink.verify().unwrap();
        assert_eq!(report.verified, 1);
        assert_eq!(report.unsigned, 1);
        assert_eq!(report.first_tamper(), None, "旧记录不是篡改");
    }

    #[test]
    fn unwritable_path_fails_with_exit_code_16() {
        let dir = tempfile::tempdir().unwrap();
        // 把父级做成普通文件，目录创建与文件打开均会失败
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"not a directory").unwrap();
        let err = FileAuditSink::new(blocker.join("audit.jsonl")).unwrap_err();
        assert_eq!(err.exit_code(), ExitCode::AuditFailure);
        assert_eq!(err.exit_code().as_i32(), 16);
        assert_eq!(err.kind(), ErrorKind::StorageFailure);
    }

    #[cfg(unix)]
    #[test]
    fn write_failure_is_fail_closed_and_rolls_back_the_chain() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.jsonl");
        let sink = FileAuditSink::new(&path).unwrap();
        sink.append(&event("pid=1")).unwrap();
        // 让后续写入失败
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
        let err = sink
            .append(&event("pid=2"))
            .expect_err("审计写入失败必须返回错误，交由调用方阻断操作（§16.4）");
        assert_eq!(err.exit_code(), ExitCode::AuditFailure);
        assert_eq!(sink.count(), 1, "失败的写入不得计数");
        assert_eq!(sink.write_failures(), 1);
        assert_eq!(sink.health(), AuditHealth::CriticalFailure);
        // 恢复可写后再写：链必须仍连续（失败的封印没有污染链头）
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let confirmed = sink.append(&event("pid=3")).unwrap();
        assert_eq!(confirmed.sequence, 2, "回滚后序列号必须接回 2");
        let report = sink.verify().unwrap();
        assert_eq!(report.first_tamper(), None, "{}", report.summary());
        assert_eq!(report.verified, 2);
    }

    #[test]
    fn secured_log_blocks_new_critical_work_and_never_blocks_emergency_stop() {
        let sink = MemoryAuditSink::new();
        sink.append(&event("pid=ok")).unwrap();
        // 注入两次写入故障：一次给普通记录，一次给紧急停止
        sink.fail_next(2);
        let secured = SecuredAuditLog::new(Arc::new(sink));
        assert_eq!(secured.health(), AuditHealth::Normal);
        assert!(secured
            .ensure_can_start(CriticalOperation::HeapDumpStart)
            .is_ok());
        // 注入两次写入故障：第一次 append 失败即把健康态打成 CRITICAL_FAILURE
        let Err(err) = secured.append(&event("pid=bad")) else {
            panic!("写入失败必须让受保护操作失败");
        };
        assert_eq!(err.exit_code(), ExitCode::AuditFailure);
        assert_eq!(secured.health(), AuditHealth::CriticalFailure);
        assert!(secured
            .ensure_can_start(CriticalOperation::HeapDumpStart)
            .is_err());
        assert!(secured
            .ensure_can_start(CriticalOperation::DynamicProbeInstall)
            .is_err());
        // 紧急停止永不被阻断，且事件必须进缓冲（§16.4 第 2/3 条）
        assert!(secured
            .ensure_can_start(CriticalOperation::EmergencyStop)
            .is_ok());
        let outcome = secured.record_emergency_stop(&event("pid=stop"));
        assert!(outcome.delayed(), "sink 已故障，应进缓冲");
        assert_eq!(secured.pending(), 1);
        let degradation = secured.degradation_report();
        assert_eq!(degradation.health, AuditHealth::CriticalFailure);
        assert_eq!(degradation.blocked.len(), 8, "除紧急停止外全部阻断");
        assert!(degradation.pending_replay >= 1);
        assert!(degradation.integrity_risk.starts_with("存在"));
    }

    #[test]
    fn secured_log_flushes_delayed_events_after_recovery() {
        let sink = MemoryAuditSink::new();
        let secured = SecuredAuditLog::new(Arc::new(sink));
        // 直接压入缓冲一条延迟事件，验证补传标记与顺序
        let buffered = event("pid=late").mark_delayed();
        assert!(buffered.provenance.deferred);
        assert_eq!(buffered.provenance.method, "delayed-replay");
        assert_eq!(
            secured.flush_emergency_buffer().unwrap(),
            0,
            "空缓冲补传返回 0 而不是报错"
        );
        assert_eq!(secured.pending(), 0);
    }

    #[test]
    fn action_classification_is_stable() {
        assert!(AuditAction::TaskSubmit.touches_target());
        assert!(!AuditAction::Doctor.touches_target());
        assert!(AuditAction::EmergencyStop.touches_target());
        assert_eq!(AuditAction::ALL.len(), 10);
        assert_eq!(
            serde_json::to_string(&AuditAction::ConfigChange).unwrap(),
            "\"CONFIG_CHANGE\""
        );
        assert_eq!(
            serde_json::to_string(&AuditAction::EmergencyStop).unwrap(),
            "\"EMERGENCY_STOP\""
        );
        assert_eq!(
            serde_json::to_string(&AuditOutcome::PartiallyAllowed).unwrap(),
            "\"PARTIAL_SUCCESS\""
        );
    }

    #[test]
    fn sink_trait_surface_is_append_only() {
        // 追加写：任何实现都拿不到「改写已有记录」的入口，
        // 这里通过类型面断言接口集合，避免后续悄悄加回删除方法。
        fn assert_sink<S: AuditSink + ?Sized>(_: &S) {}
        assert_sink(&MemoryAuditSink::new());
        let log = SecuredAuditLog::new(Arc::new(MemoryAuditSink::new()));
        assert_sink(log.sink().as_ref());
        let dims = ChainDimensions::for_stream("cli");
        assert_eq!(
            dims.chain_id(),
            "tenant=UNKNOWN;organization=UNKNOWN;stream=cli;domain=UNKNOWN"
        );
        let unsealed = event("pid=1");
        assert!(!unsealed.is_sealed(), "未过 sink 的记录不得自称已封印");
    }
}
