//! `jpa-diagnostics` —— 运行时诊断编排：动态方法追踪 + 生产安全控制
//! （JPA-05-001 §7/§8、JPA-05-002 §19.1/§19.3、JPA-09-004 §17.5；P7 计划 §Stage 1 建档、
//! §Stage 7 落地实现；WP-P7-011 动态方法追踪 / WP-P7-012 生产环境安全控制）。
//!
//! # 本 crate 当前的交付状态
//!
//! **Stage 1 脚手架**：不交付任何类型。Stage 7 的模块节序**逐字取 `JPA-05-002 §19.1`**，
//! 不得自创（这是本 crate 最容易被判「未按时序建」的地方）：
//!
//! ```text
//! target/{resolver,identity}  probe/{probe,selector,registry,lifecycle}
//! planning/{planner,budget}   policy/{authorization,security}
//! event/{method_event,invocation,relation}  async_context/context
//! ingestion/{receiver,normalizer}  result/artifact
//! audit/probe_audit  api/{task_api,probe_api,event_api}
//! ```
//!
//! 三个核心 trait 名照 §19.3：`MethodSelector` / `ProbeInstaller` /
//! `ProbeController`，`activate` / `stop` / `remove` 三方法**一字不差**。
//! （三者均在 Stage 7 定义；这里刻意用代码而非 intra-doc 链接，避免在
//! 类型尚不存在时把 `cargo doc` 的断链警告引进基线。）
//!
//! # 三条裁定（不得留到实施时临场猜）
//!
//! 1. **不建第二套调度器**：`DiagnosticTask` 投给 `jpa-task`，本 crate 与
//!    `domain::diagnostic::DiagnosticPhase`（Stage 2）之间只有**一张纯函数映射表** +
//!    双向 `TryFrom` + 全排列基数断言；`JPA-05-001 §7.3` 的 13 态与
//!    `jpa-task::TaskState` 的 13 态是**两套不同词汇**，不得合并、不得再造第三套。
//! 2. **字节码重写做不到就不做**（计划口径 **O7**）：`JPA-05-002 §19.2` 假设的
//!    「Java Agent + bytecode-transformer」在无 ASM/ByteBuddy 环境下无法产生方法级
//!    回调，按 §1 冲突处理原则登记偏差并走规范回写；后端改 Rust/C 胶水的 JVMTI agent。
//! 3. **安全八要素逐个接线，一个都不许凭「已有」二字略过**（计划 §Stage 7 原文）：
//!    用户授权 / 权限验证 / 资源预算 / 影响评估 / 操作审计 / 超时 / 取消 / 安全停止，
//!    **每个要素都要有一条「故意违反必须判红」的反证用例**（PD-25 族纪律：
//!    只有正例的门禁等于没门禁）。
//!
//! # 依赖纪律（依赖倒置是本 crate 的架构要点）
//!
//! collector 侧**只认 `jpa-collector-core` 的 trait，不认具体 collector**：
//! 不得依赖 `jpa-collector-jmx` / `-attach` / `-jfr` / `-otel`（守护显式禁），
//! 也不得依赖 `jpa-agent-jvmti`（agent 由 attach 侧以文件路径装载）；
//! 不得碰 storage / data-access / query / application / app-*。
//!
//! # 映射表（Stage 2 交付）
//!
//! [`phase`] —— `domain::diagnostic::DiagnosticPhase` ↔ `jpa_task::TaskState` 之间的
//! **那张**纯函数映射表（上面裁定 1 的落码处）。它住在本 crate 而不是 `domain`，
//! 是因为 `domain` 依架构守护拿不到 `jpa-task`，只有这里能同时看见两套词表——
//! 映射因此只可能有一份。
//!
//! # Stage 7 交付面与 §19.1 的两处命名映射（偏差 **D-190**）
//!
//! 模块树逐字照 `JPA-05-002 §19.1` 建（10 目录 / 21 个叶子文件，不落 `mod.rs`，
//! 与 `collector-jfr` 的 `heap_dump.rs` + `heap_dump/` 同构）。两处必须说清的映射：
//!
//! 1. 计划 §Stage 7 点名的 `safety.rs` → 落位 **`policy/security.rs`**；
//! 2. 计划 §Stage 7 点名的 `task.rs` → 落位 **`api/task_api.rs`**。
//!
//! 两者都**不另建同名文件**：§19.1 的树里没有 `src/safety.rs`，凭空加一个就是把
//! 「模块节序逐字取 §19.1」判成可选项。`policy/security.rs` 与 `policy/authorization.rs`
//! 的分工是「八要素的接线与闸门」对「单要素的授权判定」。
//!
//! §19.3 的四个 trait 的落位（§19.3 **没说**每个 trait 住哪个文件，故本层定名后
//! 在这里钉住，避免第二轮另找一处再定义一遍）：
//!
//! | trait | 落位 | 依据 |
//! |---|---|---|
//! | [`target::identity`] 里的 `JvmTarget` | `target/identity.rs` | §19.3 的 `MethodSelector::resolve(&JvmTarget)` 参数类型 |
//! | `MethodSelector` | `probe/selector.rs` | 选择器本身就是探针语义 |
//! | `ProbeInstaller` / `ProbeController` | `probe/lifecycle.rs` | 装载/卸载/超时/失败恢复的归属地（计划原文） |
//! | `MethodEventProcessor` | `event/method_event.rs` | §19.3 列了**四个** trait，计划 §Stage 7 只点名前三个，本层按超集实现（偏差 **D-191**） |

pub mod api;
pub mod async_context;
pub mod audit;
pub mod event;
pub mod ingestion;
pub mod phase;
pub mod planning;
pub mod policy;
pub mod probe;
pub mod result;
pub mod target;

pub use api::{
    build_call_tree, create_task, derive_idempotency_key, disk_headroom_ok, empty_tree,
    handle_recovery, install_probe, list_probes, operate_probe, page_invocations, phase_edge_legal,
    query_events, resource_request_for, statistics, stop_all_probes, target_is_bindable,
    task_definition_for, task_view, ApiRejection, CallContext, CallTree, CallTreeNode,
    ControlAction, EventInvocationId, EventQuery, IdempotencyLedger, MethodSelectorDto, Page,
    PageResult, ProbeAction, ProbeActionReport, ProbeCall, ProbeEndpoint, ProbeListPage, ProbeRow,
    RecoveryDisclosure, RecoveryOutcome, RecoveryTrigger, SamplingDto, StopAllReport, StopRow,
    TargetIdentityVerdict, TaskReceipt, TaskView, TraceTaskRequest, API_CONSTRAINTS,
    API_SCHEMA_VERSION, DEFAULT_PAGE_LIMIT, EVENT_ENDPOINTS, MAX_DURATION_SECS, MAX_PAGE_LIMIT,
    MAX_WINDOW_SECS, PROBE_ENDPOINTS, STATISTICS_METRICS, TIME_RANGE_DISCLOSES,
};
pub use async_context::{
    async_link_quality, correlate, AsyncContextId, AsyncExecutionContext, AsyncScenario,
    CorrelationEvidence, CorrelationQuality, CorrelationRoute, PropagationStatus, TraceContext,
};
pub use audit::{
    audit_action_of, authorization_label, authorize_capture, critical_gate, describe_sampling,
    exit_code_of, CaptureGrant, CaptureItem, CaptureRefusal, CaptureRequest, CaptureTier,
    CollectionOverhead, ProbeAudit, ProbeAuditError, ProbeAuditLedger, ProbeConfigRecord,
    QuarantinedAudit, AUDIT_FIELD_COUNT, DEFAULT_COLLECTION_SCOPE, IMPACT_FIELD_TAG,
    PROBE_AUDIT_FIELDS, PROHIBITED_CAPTURE_ITEMS,
};
pub use event::{
    align_recursion, basis_label, build_relation, close_dangling, Invocation, InvocationBuilder,
    InvocationId, InvocationLedgerSnapshot, InvocationRelation, MethodEvent, MethodEventProcessor,
    MethodEventType, ThreadFrame, ThreadInvocationContext,
};
pub use ingestion::{
    build_batch, build_bye, build_cancel_ack, build_discard, build_hello, build_record,
    decode_batch, encode_command, encode_frame, hello_cap, normalize_batch, record_flag,
    record_kind, record_offset, AgentBatch, AgentBye, AgentCancelAck, AgentDiscard, AgentHello,
    BusinessThreadConstraint, CloseCause, CollectorStatus, CompletenessIndicator, CtlCommand,
    CtlKind, DecodedBatch, DecodedRecord, DictionaryEntry, DropAction, DropDecision, DropPolicy,
    EventRecord, FrameKind, Ingested, MethodDictionary, NormalizedBatch, Normalizer,
    NormalizerReport, RateWindow, Receiver, ReceiverPhase, ReceiverPolicy, RejectReason, Rejection,
    ReliabilitySnapshot, ResumeVerdict, StopCause, TransportStatus, BUFFER_STRATEGIES, BUILD_MAX,
    BUSINESS_THREAD_PROHIBITIONS, DROP_EVERYTHING, DROP_STRATEGIES, FRAME_HEADER_BYTES,
    FRAME_MAGIC, HELLO_FIXED_BYTES, INSTANCE_BYTES, RECORD_FIELD_COUNT, TOKEN_BYTES,
    UNKNOWN_METHOD_DISCLOSES,
};

pub use phase::{
    to_diagnostic_phase, to_task_state, PhaseMappingError, ReversePhaseError, SchedulerState,
};
pub use planning::{
    budget_for, derive_sizing, estimate_impact, event_record_bytes, plan_trace,
    reconcile_with_global, require_bounded, require_bounded_sampling, step_inventory,
    SizingDisclosure, StepSpec, TracePlanRequest, TraceSizing, EVENT_RECORD_BYTES, PLAN_STEP_COUNT,
};
pub use policy::{
    approval_gate, authorize, cancellation_route_of, check_permission, consume_approval_token,
    decide, gate_report_of, policy_request_for, required_permission, sensitive_authorized,
    two_person_needed, AuthorizationOutcome, CancellationRoute, CircuitVerdict, ElementOutcome,
    ElementVerdict, EmergencyStopVerdict, GateInputs, GateReport, PermissionCheck, SafetyGate,
    Subject, TracePermission, GATED_ELEMENTS, GATE_ORDER, TRACE_PERMISSION_TAGS,
};
pub use probe::{
    ClassInventory, ClassNamePatternSelector, Deadline, DeclareOutcome, KnownClass, KnownMethod,
    MethodEventKind, MethodProbe, MethodSelector, ProbeController, ProbeEntry, ProbeId,
    ProbeInstallResult, ProbeInstaller, ProbeLifecycle, ProbeOperation, ProbeRegistry,
    ProbeRemovalResult, ProbeState, RemovalReport, SafeStopReport, SamplingStrategy,
    SelectionReport, StateChange, StopOutcome, TimeoutLayer, TimeoutPolicy,
};
pub use result::{
    judge_health, span_mapping_census, AverageRequest, HealthVerdict, MetricOwner, ProbeArtifact,
    ProbeHealth, RunStats, SilencePolicy, SpanMapping, TraceMetric, METRIC_COUNT, TRACE_METRICS,
};
pub use target::{
    confirm_identity, EvidenceSource, JvmTarget, TargetIdentityEvidence, TargetMatch, TargetQuery,
    TargetResolver, VerifiedTarget,
};

// ───────────────────── 共享错误词汇（§19.1 的树里没有 error 模块）─────────────────────
//
// §19.3 的四个 trait 一律返回 `Result<_, TraceError>`，而 §19.1 没给错误模块——
// 于是错误词汇只能住 crate 根，且**只能有一份**。刻意不建 `DiagnosticErrorKind`
// 之类的第二套枚举：`kernel::ErrorKind` 的 11 值已经覆盖拒绝语义，再造一套就会
// 出现「同一个拒绝在两个词表里各有名字」（`JPA-07-009 §7.4` 的三件套同步同源教训）。

use std::fmt;

use jpa_kernel::{ErrorKind, ExitCode, JpaError};
use serde::{Deserialize, Serialize};

/// §19.3 四个 trait 签名里的错误类型。**别名而不是新类型**：
/// 本 crate 的失败必须能沿既有错误链上抛到 CLI 的退出码，
/// 换一个新错误类型就等于让 WP-P7-012 的拒绝进不了统一门禁面。
pub type TraceError = JpaError;

/// [`SafetyElement`] 写进 `JpaError` 诊断字段时用的键名。
///
/// 走诊断字段而不是新错误类型，是为了让「哪个要素拒的」随错误一起流转而不改签名
/// （§19.3 的签名一字不差是硬约束）；键名是固定字面量，因此可以 grep、可以断言。
pub const ELEMENT_DIAGNOSTIC_KEY: &str = "safety_element";

/// WP-P7-012 的生产安全要素（`JPA-05-001 §4.8` 的八项逐字 + 一个不得滥用的兜底）。
///
/// 八个值与计划 §Stage 7 点名的八条接线一一对应，顺序即闸门执行顺序：
/// 授权→权限→预算→影响→审计→超时→取消→安全停止。兜底 `Unknown` **不参与闸门**，
/// 它只回答「这条错误不是八要素任一环产出的」，把「没归类」与「已拒绝」区分开。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SafetyElement {
    /// 用户授权（`security::Approval` + 一次性令牌）
    UserAuthorization,
    /// 权限验证（`security::Authorization` + `Capability`）
    PermissionCheck,
    /// 资源预算（`collector-core::budget`）
    ResourceBudget,
    /// 影响评估（`domain::diagnostic::TargetImpact`）
    ImpactAssessment,
    /// 操作审计（`audit::SecuredAuditLog`）
    OperationAudit,
    /// 超时（会话级 + 操作级双层）
    Timeout,
    /// 取消（计划口径三径，落 `domain::diagnostic::CancelReason` 的六条途径）
    Cancellation,
    /// 安全停止（`CircuitBreakerRules` + `EmergencyStopRules` + `EmergencyOutcome`）
    SafeStop,
    /// 未归类：不得拿它当「反正拒了」的兜底
    #[default]
    #[serde(other)]
    Unknown,
}

impl SafetyElement {
    /// 全 list（9 值 = 8 要素 + 兜底）。
    pub const ALL: [SafetyElement; 9] = [
        SafetyElement::UserAuthorization,
        SafetyElement::PermissionCheck,
        SafetyElement::ResourceBudget,
        SafetyElement::ImpactAssessment,
        SafetyElement::OperationAudit,
        SafetyElement::Timeout,
        SafetyElement::Cancellation,
        SafetyElement::SafeStop,
        SafetyElement::Unknown,
    ];

    /// §4.8 八要素的落盘标签（不含兜底）。
    ///
    /// 这八个词是本层定名而非规范原文——`JPA-05-001 §4.8` 给的是中文短句
    /// （「用户授权」…），与 `CancelReason::SPEC_TAGS` 同一纪律：八条一一对应不得合并，
    /// 少一条就得落兜底，而「预算截断」与「用户不要了」读成同一件事会直接篡改结论。
    pub const SPEC_TAGS: [&'static str; 8] = [
        "USER_AUTHORIZATION",
        "PERMISSION_CHECK",
        "RESOURCE_BUDGET",
        "IMPACT_ASSESSMENT",
        "OPERATION_AUDIT",
        "TIMEOUT",
        "CANCELLATION",
        "SAFE_STOP",
    ];

    /// 规范标签（兜底落 `UNKNOWN`）。
    pub const fn label(self) -> &'static str {
        match self {
            SafetyElement::UserAuthorization => "USER_AUTHORIZATION",
            SafetyElement::PermissionCheck => "PERMISSION_CHECK",
            SafetyElement::ResourceBudget => "RESOURCE_BUDGET",
            SafetyElement::ImpactAssessment => "IMPACT_ASSESSMENT",
            SafetyElement::OperationAudit => "OPERATION_AUDIT",
            SafetyElement::Timeout => "TIMEOUT",
            SafetyElement::Cancellation => "CANCELLATION",
            SafetyElement::SafeStop => "SAFE_STOP",
            SafetyElement::Unknown => "UNKNOWN",
        }
    }

    /// 反查标签。读不回就是 `Unknown`——不伪造一个「看起来像」的要素。
    pub fn parse(text: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|element| element.label() == text)
            .unwrap_or(SafetyElement::Unknown)
    }

    /// 该要素的拒绝属于哪一类错误（`kernel::ErrorKind` 的 11 值，不另造词表）。
    pub const fn kind(self) -> ErrorKind {
        match self {
            SafetyElement::UserAuthorization | SafetyElement::PermissionCheck => {
                ErrorKind::PermissionDenied
            }
            SafetyElement::ResourceBudget => ErrorKind::ResourceExhausted,
            SafetyElement::ImpactAssessment | SafetyElement::SafeStop => {
                ErrorKind::PermissionDenied
            }
            SafetyElement::OperationAudit => ErrorKind::InternalFailure,
            SafetyElement::Timeout => ErrorKind::Timeout,
            SafetyElement::Cancellation => ErrorKind::Cancelled,
            SafetyElement::Unknown => ErrorKind::InternalFailure,
        }
    }

    /// 该要素对应的 CLI 退出码（`JPA-06-002 §23.1`）。
    ///
    /// 授权缺条走 8（缺审批）、权限不足走 7、策略性拒绝走 9——这三档在 CLI 侧是
    /// 不同的用户动作（补审批 / 换主体 / 改策略），压成一个码就等于不给指引。
    pub const fn exit_code(self) -> ExitCode {
        match self {
            SafetyElement::UserAuthorization => ExitCode::ApprovalRequired,
            SafetyElement::PermissionCheck => ExitCode::PermissionDenied,
            SafetyElement::ResourceBudget => ExitCode::ResourceLimit,
            SafetyElement::ImpactAssessment => ExitCode::PolicyDenied,
            SafetyElement::OperationAudit => ExitCode::AuditFailure,
            SafetyElement::Timeout => ExitCode::Timeout,
            SafetyElement::Cancellation => ExitCode::Cancelled,
            SafetyElement::SafeStop => ExitCode::PolicyDenied,
            SafetyElement::Unknown => ExitCode::UnknownState,
        }
    }

    /// 是否为 §4.8 的正式要素（兜底不算）。
    pub const fn is_gated(self) -> bool {
        !matches!(self, SafetyElement::Unknown)
    }
}

/// 带要素归属的拒绝。
///
/// 存在的唯一理由：§19.3 的签名只允许 `TraceError`，而 WP-P7-012 要求
/// 「每个要素都能被证明真的接了线」。本类型在转换成 `TraceError` 时把要素
/// 写进诊断字段，于是签名不变、反证仍可做（用例断言 `element_of(&err)`）。
///
/// 不派 `PartialEq` / `Clone`：`kernel::JpaError` 自己就只派 `Debug`（它持有
/// `Box<dyn Error>` 源），所以下面的用例比的是 kind / exit_code / summary 三件事实。
#[derive(Debug)]
pub struct DiagnosticError {
    element: SafetyElement,
    message: String,
    error: JpaError,
}

impl DiagnosticError {
    /// 由要素自己决定错误类别与退出码，产出一条拒绝。
    pub fn refuse(element: SafetyElement, message: impl Into<String>) -> Self {
        let message = message.into();
        let error = JpaError::with_kind(element.kind(), message.clone())
            .with_exit_code(element.exit_code())
            .with_module("jpa-diagnostics");
        Self {
            element,
            message,
            error,
        }
    }

    /// 包装既有拒绝（`Decision::into_result`、`BudgetCheck::to_error`、`SecuredAuditLog`
    /// 的失败等），**保留原 kind / exit_code**：现成件已经判过的事实在这里重判一次，
    /// 就会出现「策略说 9、包装后说 7」这种两份真相。
    pub fn wrap(element: SafetyElement, error: JpaError) -> Self {
        let message = error.summary().to_string();
        Self {
            element,
            message,
            error,
        }
    }

    /// 是哪一要素拒的。
    #[must_use]
    pub const fn element(&self) -> SafetyElement {
        self.element
    }

    /// 人读说明（进审计 detail）。
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    /// 底层错误（kind / exit_code 未被改写）。
    #[must_use]
    pub const fn error(&self) -> &JpaError {
        &self.error
    }

    /// 落到共享错误类型，要素写进诊断字段。
    #[must_use]
    pub fn into_error(self) -> JpaError {
        self.error
            .with_diagnostic(ELEMENT_DIAGNOSTIC_KEY, self.element.label())
            .with_operation("diagnostic.gate")
    }
}

impl fmt::Display for DiagnosticError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} 要素拒绝：{}",
            self.element.label(),
            self.message
        )
    }
}

impl std::error::Error for DiagnosticError {}

impl From<DiagnosticError> for JpaError {
    fn from(value: DiagnosticError) -> Self {
        value.into_error()
    }
}

/// 从共享错误里读回要素；读不到一律 `Unknown`（**不得**猜一个）。
#[must_use]
pub fn element_of(error: &JpaError) -> SafetyElement {
    error
        .context()
        .diagnostic(ELEMENT_DIAGNOSTIC_KEY)
        .map(SafetyElement::parse)
        .unwrap_or(SafetyElement::Unknown)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eight_elements_are_wired_one_per_spec_clause() {
        // §4.8 八要素逐个点名：少了任何一条，闸门就会出现「没人负责的要素」。
        let tags: Vec<&str> = SafetyElement::ALL
            .iter()
            .copied()
            .filter(|element| element.is_gated())
            .map(SafetyElement::label)
            .collect();
        assert_eq!(tags, SafetyElement::SPEC_TAGS.to_vec(), "八要素的落盘词表");
        assert!(!SafetyElement::Unknown.is_gated(), "兜底不参与闸门");
        assert_eq!(SafetyElement::ALL.len(), 9, "8 要素 + 1 兜底");
    }

    #[test]
    fn element_survives_the_conversion_into_the_shared_error() {
        // 接线证据的正例：要素必须能跨过 §19.3 的签名活下来。
        let err: JpaError =
            DiagnosticError::refuse(SafetyElement::ResourceBudget, "事件速率超上限").into();
        assert_eq!(element_of(&err), SafetyElement::ResourceBudget);
        assert_eq!(err.kind(), ErrorKind::ResourceExhausted);
        assert_eq!(err.exit_code(), ExitCode::ResourceLimit);
    }

    #[test]
    fn a_foreign_error_reports_unknown_instead_of_a_guessed_element() {
        // 反证：别的层抛上来的错误不得被本层顺手贴一个要素标签，
        // 否则「这条拒绝是八要素之一产出的」在审计里就成了假话。
        let err = JpaError::timeout("bridge 未应答");
        assert_eq!(element_of(&err), SafetyElement::Unknown);
    }

    #[test]
    fn wrapping_keeps_the_original_classification() {
        // `wrap` 不得改写既有判定（JPA-05-007 §5.4 的策略拒绝必须仍是策略拒绝）。
        let inner = JpaError::permission_denied("策略拒绝").with_exit_code(ExitCode::PolicyDenied);
        let wrapped = DiagnosticError::wrap(SafetyElement::PermissionCheck, inner);
        assert_eq!(wrapped.error().kind(), ErrorKind::PermissionDenied);
        assert_eq!(wrapped.error().exit_code(), ExitCode::PolicyDenied);
        assert_eq!(
            wrapped.error().summary(),
            "策略拒绝",
            "原拒绝文本不得被改写"
        );
        assert_eq!(
            element_of(&JpaError::from(wrapped)),
            SafetyElement::PermissionCheck
        );
    }

    #[test]
    fn labels_round_trip_and_unknown_tags_degrade_to_the_catch_all() {
        for element in SafetyElement::ALL {
            assert_eq!(SafetyElement::parse(element.label()), element);
            let json = serde_json::to_string(&element).expect("序列化");
            let back: SafetyElement = serde_json::from_str(&json).expect("反序列化");
            assert_eq!(back, element, "{json} 往返");
        }
        let forward: SafetyElement =
            serde_json::from_str("\"A_ELEMENT_INVENTED_AFTER_THIS_BUILD\"").expect("向前兼容");
        assert_eq!(forward, SafetyElement::Unknown);
    }
}
