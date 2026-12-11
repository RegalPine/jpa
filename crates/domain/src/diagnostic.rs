//! 在线诊断任务本体（JPA-05-001 §7.1~§7.6、§8.1；计划 §Stage 2 原文）。
//!
//! P7 Stage 2 **只建模型**：调度归 `jpa-task`，编排归 `diagnostics`（Stage 7），
//! 本模块不知道 JMX / Attach / JFR / JVMTI 的存在。
//!
//! # 状态机裁定（本模块最容易建出第二套事实的地方）
//!
//! `JPA-05-001 §7.3/§7.4` 的 13 态与 `jpa-task::state::TaskState` 的 13 态
//! **是两套不同词汇**（前者含 `WAITING_AUTHORIZATION`/`COLLECTING`/`STOPPING`/
//! `FINALIZING`/`PARTIAL`，后者含 `Queued`/`Scheduled`/`Paused`/`Cancelling`/
//! `Interrupted`/`Recoverable`）。计划的裁定是：
//!
//! - 本模块的 [`DiagnosticPhase`] 承载 **§7.3 语义**（诊断业务态）；
//! - `jpa-task` 继续做**唯一调度器**，本模块**不含任何转换函数**——没有
//!   `allowed_targets()`、没有 `transition()`、没有事件驱动，因此不构成
//!   「第二个 FSM 引擎」（计划 §Stage 2 第 4 条的禁令）；
//! - `phase ↔ TaskState` 的双向 `TryFrom` 与全排列点名住在
//!   `crates/diagnostics/src/phase.rs`（Stage 2 建，Stage 7 用）。
//!   之所以不放本模块：`domain` 依架构守护不得依赖 `jpa-task`
//!   （`architecture_guard.rs` 的 `domain_objects_own_a_real_persistence_channel`
//!   一侧的禁边），映射表放在能同时看见两者的 `diagnostics` 才只有一份。
//!
//! # 三段引用只存 ID
//!
//! [`AuthorizationRef`] 与 [`AuditRef`] 是**引用**而不是内嵌：授权令牌住在
//! `security`（且 JPA-05-008 §6.6 禁止明文保存令牌），审计事件住在 `audit` 的
//! 哈希链。抄进本表就会造出第二套真相，并且哈希链一旦因复制而断开，审计就失去
//! 不可篡改性——这是计划 §Stage 2 原文「只存引用 ID，不复制 security/audit 的类型」的
//! 实际后果，不只是整洁性问题。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::capability::CapabilityKind;
use crate::ids::{CollectionSessionId, DiagnosticPlanId, DiagnosticTaskId};
use crate::kernel::{Confidence, JvmInstanceId, TaskId, Timestamp};

/// 诊断类型（JPA-05-001 §7.2 十值 + `Unknown` 兜底）。
///
/// 名字逐字取 §7.2 的清单，**不合并语义相近的两项**：`CPU_PROFILING` 与
/// `WALL_CLOCK_PROFILING` 在 P7 里分别走 JFR `jdk.ExecutionSample` 与
/// Thread Dump 多快照差分（计划 O6），数据来源与开销画像完全不同，合成一项
/// 就等于把两份画像报告压成一个数字。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DiagnosticType {
    /// 指标观测（JMX 实时采样）
    MetricsObservation,
    /// 线程快照（Thread Dump）
    ThreadSnapshot,
    /// CPU 采样画像（JFR `jdk.ExecutionSample`，计划 O6）
    CpuProfiling,
    /// Wall-clock 采样画像（Thread Dump 多快照差分，计划 O6）
    WallClockProfiling,
    /// JFR 录制
    JfrRecording,
    /// 锁诊断
    LockDiagnosis,
    /// 分配画像
    AllocationProfiling,
    /// 动态方法追踪（JVMTI，计划 O7）
    MethodTracing,
    /// 堆转储（§4.8 明写「不得被读成普通低成本操作」）
    HeapDump,
    /// 组合诊断（多种手段协同）
    CompositeDiagnosis,
    /// 未确定：不得据此选后端
    #[default]
    #[serde(other)]
    Unknown,
}

impl DiagnosticType {
    /// §7.2 全 list（11 值）。基数由 `tests/enum_cardinality.rs` 钉住。
    pub const ALL: [DiagnosticType; 11] = [
        DiagnosticType::MetricsObservation,
        DiagnosticType::ThreadSnapshot,
        DiagnosticType::CpuProfiling,
        DiagnosticType::WallClockProfiling,
        DiagnosticType::JfrRecording,
        DiagnosticType::LockDiagnosis,
        DiagnosticType::AllocationProfiling,
        DiagnosticType::MethodTracing,
        DiagnosticType::HeapDump,
        DiagnosticType::CompositeDiagnosis,
        DiagnosticType::Unknown,
    ];

    /// §7.2 逐字列举的十种任务类型（不含兜底）。
    ///
    /// 这十个标签是 `diagnostic_task.diagnostic_type` 的取值域，也是 POC-14
    /// 开销画像按手段分组的键——§7.2 原文就是大写带下划线，因此不存在「本层定名」
    /// 的自由度，写错一个字符即与规范不一致。
    pub const SPEC_TAGS: [&'static str; 10] = [
        "METRICS_OBSERVATION",
        "THREAD_SNAPSHOT",
        "CPU_PROFILING",
        "WALL_CLOCK_PROFILING",
        "JFR_RECORDING",
        "LOCK_DIAGNOSIS",
        "ALLOCATION_PROFILING",
        "METHOD_TRACING",
        "HEAP_DUMP",
        "COMPOSITE_DIAGNOSIS",
    ];

    /// 该诊断类型是否需要**目标 JVM 之外的产物落盘**（JFR 文件 / heap dump 文件）。
    ///
    /// 这一项被 §4.8 的资源评估直接用：需要落盘的类型必须先看磁盘剩余，
    /// 不需要的类型才可能走「只进内存」的轻路径。它不是启发式评分，而是
    /// 类型本身的定义属性。
    #[must_use]
    pub const fn produces_file_artifact(self) -> bool {
        matches!(
            self,
            DiagnosticType::JfrRecording | DiagnosticType::HeapDump
        )
    }

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            DiagnosticType::MetricsObservation => "METRICS_OBSERVATION",
            DiagnosticType::ThreadSnapshot => "THREAD_SNAPSHOT",
            DiagnosticType::CpuProfiling => "CPU_PROFILING",
            DiagnosticType::WallClockProfiling => "WALL_CLOCK_PROFILING",
            DiagnosticType::JfrRecording => "JFR_RECORDING",
            DiagnosticType::LockDiagnosis => "LOCK_DIAGNOSIS",
            DiagnosticType::AllocationProfiling => "ALLOCATION_PROFILING",
            DiagnosticType::MethodTracing => "METHOD_TRACING",
            DiagnosticType::HeapDump => "HEAP_DUMP",
            DiagnosticType::CompositeDiagnosis => "COMPOSITE_DIAGNOSIS",
            DiagnosticType::Unknown => "UNKNOWN",
        }
    }
}

/// 诊断业务态（JPA-05-001 §7.3 图 + §7.4 定义表，13 态逐字）。
///
/// **不含转换函数**，理由见模块头的状态机裁定。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DiagnosticPhase {
    /// 已创建（§7.4 第 1 行）
    Created,
    /// 正在验证（§7.4 第 2 行）
    Validating,
    /// 等待授权（§7.4 第 3 行）
    WaitingAuthorization,
    /// 可以执行（§7.4 第 4 行）
    Ready,
    /// 执行中（§7.4 第 5 行）
    Running,
    /// 采集中（§7.4 第 6 行）
    Collecting,
    /// 正在停止（§7.4 第 7 行）
    Stopping,
    /// 正在整理结果（§7.4 第 8 行）
    Finalizing,
    /// 成功（§7.4 第 9 行）
    Succeeded,
    /// 部分成功（§7.4 第 10 行）
    Partial,
    /// 失败（§7.4 第 11 行）
    Failed,
    /// 不允许执行（§7.4 第 12 行）
    Rejected,
    /// 已取消（§7.4 第 13 行）
    Cancelled,
    /// 未确定：**不在 §7.4 的 13 行里**，只作为 `#[serde(other)]` 的读侧兜底存在，
    /// 使历史数据里一个写错的状态名变成「不可判」而不是整行读不出来。
    #[default]
    #[serde(other)]
    Unknown,
}

impl DiagnosticPhase {
    /// §7.4 的十三行（**不含** `Unknown`）。
    ///
    /// 分成两个常量而不是给 `ALL` 加第 14 值再到处 `!= Unknown` 过滤：
    /// 「§7.4 定义了哪 13 态」是一个可被追溯的事实陈述，把读侧兜底混进去会让
    /// `enum_cardinality.rs` 断言的基数变成 14 而失去与规范对照的意义。
    pub const SPEC: [DiagnosticPhase; 13] = [
        DiagnosticPhase::Created,
        DiagnosticPhase::Validating,
        DiagnosticPhase::WaitingAuthorization,
        DiagnosticPhase::Ready,
        DiagnosticPhase::Running,
        DiagnosticPhase::Collecting,
        DiagnosticPhase::Stopping,
        DiagnosticPhase::Finalizing,
        DiagnosticPhase::Succeeded,
        DiagnosticPhase::Partial,
        DiagnosticPhase::Failed,
        DiagnosticPhase::Rejected,
        DiagnosticPhase::Cancelled,
    ];

    /// 含读侧兜底的全部取值（14 值），供遍历与表驱动断言使用。
    pub const ALL: [DiagnosticPhase; 14] = [
        DiagnosticPhase::Created,
        DiagnosticPhase::Validating,
        DiagnosticPhase::WaitingAuthorization,
        DiagnosticPhase::Ready,
        DiagnosticPhase::Running,
        DiagnosticPhase::Collecting,
        DiagnosticPhase::Stopping,
        DiagnosticPhase::Finalizing,
        DiagnosticPhase::Succeeded,
        DiagnosticPhase::Partial,
        DiagnosticPhase::Failed,
        DiagnosticPhase::Rejected,
        DiagnosticPhase::Cancelled,
        DiagnosticPhase::Unknown,
    ];

    /// §7.4 状态定义表的 13 行（**不含** `Unknown`）。
    ///
    /// 与 [`Self::SPEC`] 的关系是基数必须相等，但**不互为替品**：`SPEC` 是变体
    /// 数组（供状态机遍历），本表是落盘标签（供契约比对）——两者不等长时
    /// `enum_cardinality.rs` 的 `locked!` 会当场报出「ALL 应比规范恰多一个」。
    pub const SPEC_TAGS: [&'static str; 13] = [
        "CREATED",
        "VALIDATING",
        "WAITING_AUTHORIZATION",
        "READY",
        "RUNNING",
        "COLLECTING",
        "STOPPING",
        "FINALIZING",
        "SUCCEEDED",
        "PARTIAL",
        "FAILED",
        "REJECTED",
        "CANCELLED",
    ];

    /// §7.3 图里没有出边的五个态。
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            DiagnosticPhase::Succeeded
                | DiagnosticPhase::Partial
                | DiagnosticPhase::Failed
                | DiagnosticPhase::Rejected
                | DiagnosticPhase::Cancelled
        )
    }

    /// 是否为「有结论但结论不完整」的态。
    ///
    /// 只有 `PARTIAL` 一个。它与既有 Partial Result 口径的对齐方式是**类型层面**的：
    /// `PARTIAL` 的任务必须带一个低于上限的 `confidence`（见
    /// [`DiagnosticTask::partial_needs_low_confidence`]），这与 P6 已建立的
    /// `confidence_limit` 同一形状，而不是另发明一套「部分成功」的布尔标记。
    #[must_use]
    pub const fn is_partial(self) -> bool {
        matches!(self, DiagnosticPhase::Partial)
    }

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            DiagnosticPhase::Created => "CREATED",
            DiagnosticPhase::Validating => "VALIDATING",
            DiagnosticPhase::WaitingAuthorization => "WAITING_AUTHORIZATION",
            DiagnosticPhase::Ready => "READY",
            DiagnosticPhase::Running => "RUNNING",
            DiagnosticPhase::Collecting => "COLLECTING",
            DiagnosticPhase::Stopping => "STOPPING",
            DiagnosticPhase::Finalizing => "FINALIZING",
            DiagnosticPhase::Succeeded => "SUCCEEDED",
            DiagnosticPhase::Partial => "PARTIAL",
            DiagnosticPhase::Failed => "FAILED",
            DiagnosticPhase::Rejected => "REJECTED",
            DiagnosticPhase::Cancelled => "CANCELLED",
            DiagnosticPhase::Unknown => "UNKNOWN",
        }
    }
}

/// 取消原因（JPA-05-001 §7.6 六条 + `Unknown`）。
///
/// §7.6 列了**六**条取消途径，而计划 §Stage 3 的 `lifecycle.rs` 写的是「取消三径
/// （用户 / 超时 / 预算触发）」。这里按 §7.6 全集建模，Stage 3 的三径是它的子集——
/// 少建三条（身份变化 / 安全策略 / 采集器异常）会让那三类真实取消无处落字段，
/// 只能被塞进 `ErrorKind` 或写成用户取消，那是造假。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CancelReason {
    /// 用户取消（§7.6 第 1 条）
    UserRequested,
    /// 超时自动取消（§7.6 第 2 条）
    TimedOut,
    /// 资源预算触发（§7.6 第 3 条）
    BudgetExceeded,
    /// JVM 身份变化（§7.6 第 4 条；PID 复用或目标重启）
    IdentityChanged,
    /// 安全策略触发（§7.6 第 5 条；熔断或紧急停机）
    SecurityPolicy,
    /// 采集器异常（§7.6 第 6 条；Bridge 崩溃等）
    CollectorFault,
    /// 未记录原因：必须显式披露，不得兜成用户取消
    #[default]
    #[serde(other)]
    Unknown,
}

impl CancelReason {
    /// §7.6 全 list（7 值）。
    pub const ALL: [CancelReason; 7] = [
        CancelReason::UserRequested,
        CancelReason::TimedOut,
        CancelReason::BudgetExceeded,
        CancelReason::IdentityChanged,
        CancelReason::SecurityPolicy,
        CancelReason::CollectorFault,
        CancelReason::Unknown,
    ];

    /// §7.6 六条取消途径的落盘标签（不含兜底）。
    ///
    /// §7.6 原文是中文短句（「用户取消」/「超时自动取消」…）而没有给出标签词，
    /// 因此这六个名字是本层定名——但**六条一一对应**不得合并：少一条就得上
    /// `Unknown` 兜底，而「预算截断」与「用户不要了」读成同一件事会直接篡改报告结论。
    pub const SPEC_TAGS: [&'static str; 6] = [
        "USER_REQUESTED",
        "TIMED_OUT",
        "BUDGET_EXCEEDED",
        "IDENTITY_CHANGED",
        "SECURITY_POLICY",
        "COLLECTOR_FAULT",
    ];

    /// 是否为「非人为」取消——报告必须把它与用户主动取消区分开，
    /// 否则一次预算截断的采集会被读成「用户不要了」。
    #[must_use]
    pub const fn is_unilateral(self) -> bool {
        !matches!(self, CancelReason::UserRequested | CancelReason::Unknown)
    }

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            CancelReason::UserRequested => "USER_REQUESTED",
            CancelReason::TimedOut => "TIMED_OUT",
            CancelReason::BudgetExceeded => "BUDGET_EXCEEDED",
            CancelReason::IdentityChanged => "IDENTITY_CHANGED",
            CancelReason::SecurityPolicy => "SECURITY_POLICY",
            CancelReason::CollectorFault => "COLLECTOR_FAULT",
            CancelReason::Unknown => "UNKNOWN",
        }
    }
}

// ───────────────────────────── §7.1 三段引用 ─────────────────────────────

/// 授权引用（只存 ID，不复制 `security` 的类型）。
///
/// `JPA-05-007 §4.5` 的两人在场审批与 `security::IssuedToken` 都在 `security` 侧，
/// 本结构只回答「哪一次授权支撑了这次诊断」。字段全可空是刻意的：
/// `REJECTED` 态的任务恰恰是「没有授权」，若类型上要求非空就会迫使写侧编一个 ID。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AuthorizationRef {
    /// `security` 侧的授权/令牌标识
    pub token_ref: Option<String>,
    /// 审批记录标识（高风险走 `two_person_required` 时非空）
    pub approval_ref: Option<String>,
    /// 授权判定时生效的策略版本（事后改策略不得改写历史行的判定依据）
    pub policy_version: Option<String>,
}

impl AuthorizationRef {
    /// 是否已具备授权（两者任一非空即算「有授权痕迹」）。
    ///
    /// 用 `OR` 而不是 `AND`：不同 `security` 路径产出的标识不同，硬性要求两者齐全
    /// 会把合法的单人授权判成未授权。
    #[must_use]
    pub fn is_granted(&self) -> bool {
        self.token_ref.is_some() || self.approval_ref.is_some()
    }

    /// 完全空白的授权引用（用于 `VALIDATING` 期的任务）。
    #[must_use]
    pub const fn pending() -> Self {
        Self {
            token_ref: None,
            approval_ref: None,
            policy_version: None,
        }
    }
}

/// 审计引用（只存 ID，不复制 `audit` 的类型）。
///
/// `audit::SecuredAuditLog` 是哈希链，事件本体住在链上；本结构持链上标识。
/// 复制事件内容进本表会断开哈希链的可验证性。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AuditRef {
    /// 审计事件标识（一条操作至少一条）
    pub event_ref: Option<String>,
    /// 决策链标识（`event_from_decision` 产出的那条，用于回指「为什么允许」）
    pub decision_ref: Option<String>,
}

impl AuditRef {
    /// 是否已有审计落点。
    #[must_use]
    pub fn is_recorded(&self) -> bool {
        self.event_ref.is_some()
    }

    /// 尚无审计记录（新建任务时的初值）。
    #[must_use]
    pub const fn none() -> Self {
        Self {
            event_ref: None,
            decision_ref: None,
        }
    }
}

/// 安全上下文引用。
///
/// 同样**只存标识**：principal、租户、会话这些概念的权威定义在 `security`，
/// `domain` 依架构守护不能依赖它，因此本结构是「一组引用 + 当时的判定说明」，
/// 不是 `security` 模型的副本。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SecurityContextRef {
    /// 主体标识
    pub principal: Option<String>,
    /// 生效策略标识
    pub policy_ref: Option<String>,
    /// 交互会话标识（CLI / Desktop 会话）
    pub session_ref: Option<String>,
}

// ───────────────────────────── §4.8 影响评估 ─────────────────────────────

/// 对目标 JVM 的影响严重度（`TargetImpact` 的自有维度）。
///
/// **这不是 `security::RiskLevel`（R0~R4）的第二套**：两者度量的轴不同——
/// R0~R4 回答「该不该授权做」，本枚举回答「做了以后目标 JVM 会怎么样」。
/// Heap Dump 是典型分歧点：它的授权等级是 R4（Critical），而它对目标的影响
/// 形态是「一次性长停顿 + 大量磁盘写」，两者不能互相替代。当时的授权等级由
/// [`TargetImpact::authorized_risk_tier`] 以**标签引用**记录。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ImpactSeverity {
    /// 可忽略（只读属性查询）
    Negligible,
    /// 低（固定频率 JMX 采样）
    Low,
    /// 中（JFR 常规档）
    Moderate,
    /// 高（JFR profile 档、方法追踪）
    High,
    /// 严重（Heap Dump、无 `-g` 类上的探针）
    Severe,
    /// 未评估：§4.8 的高风险操作不得以「未评估」继续执行
    #[default]
    #[serde(other)]
    Unknown,
}

impl ImpactSeverity {
    /// 全 list（6 值）。
    pub const ALL: [ImpactSeverity; 6] = [
        ImpactSeverity::Negligible,
        ImpactSeverity::Low,
        ImpactSeverity::Moderate,
        ImpactSeverity::High,
        ImpactSeverity::Severe,
        ImpactSeverity::Unknown,
    ];

    /// 影响等级标签（不含兜底）。
    ///
    /// 分档依据是 `JPA-05-001 §4.8` 对「低风险 / 中风险 / 高风险」的要求加上
    /// `JPA-03-004 §5.5` 的「目标影响必须记录」；本表冻结的是落盘词而不是分档数量。
    pub const SPEC_TAGS: [&'static str; 5] = ["NEGLIGIBLE", "LOW", "MODERATE", "HIGH", "SEVERE"];

    /// 是否属于「必须先授权后执行」的高影响档（`JPA-05-001 §4.8`）。
    #[must_use]
    pub const fn requires_prior_authorization(self) -> bool {
        matches!(self, ImpactSeverity::High | ImpactSeverity::Severe)
    }

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            ImpactSeverity::Negligible => "NEGLIGIBLE",
            ImpactSeverity::Low => "LOW",
            ImpactSeverity::Moderate => "MODERATE",
            ImpactSeverity::High => "HIGH",
            ImpactSeverity::Severe => "SEVERE",
            ImpactSeverity::Unknown => "UNKNOWN",
        }
    }
}

/// 目标影响评估结果（`diagnostic_task.target_impact_json` 的对象）。
///
/// §4.8 的关键约束是「Heap Dump 不得被读成普通低成本操作」，落码面就是这里的
/// **每一个可空字段都必须能被区分成「评估过且没有」与「没评估」**：
/// `Option::None` 表示未评估，`Some(0)` 表示评估结果是零。把两者压成一个 0，
/// 「没算过磁盘占用」就会被读成「磁盘占用为零」，而 §4.8 的资源评估正是靠
/// 这个数字决定放不放行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct TargetImpact {
    /// 影响严重度
    pub severity: ImpactSeverity,
    /// 是否会造成安全点/长停顿（`None` = 未评估）
    pub may_pause_target: Option<bool>,
    /// 预计受影响线程数（`None` = 未评估或不可估）
    pub affected_threads: Option<u64>,
    /// 预计产物字节数（`None` = 不落盘或未估）
    pub estimated_bytes: Option<u64>,
    /// 预计持续毫秒（`None` = 未估）
    pub estimated_duration_ms: Option<u64>,
    /// 执行时生效的授权等级标签（引用 `security` 的 R0~R4，不复制其枚举）
    pub authorized_risk_tier: Option<String>,
    /// 评估说明（必须写清依据，不得留空让读者猜）
    pub notes: Option<String>,
}

impl TargetImpact {
    /// 未评估的影响记录（新建任务时的初值，`severity = UNKNOWN`）。
    #[must_use]
    pub const fn unevaluated() -> Self {
        Self {
            severity: ImpactSeverity::Unknown,
            may_pause_target: None,
            affected_threads: None,
            estimated_bytes: None,
            estimated_duration_ms: None,
            authorized_risk_tier: None,
            notes: None,
        }
    }

    /// 影响评估是否已完成（`severity` 落定且停顿判定存在）。
    #[must_use]
    pub fn is_evaluated(&self) -> bool {
        self.severity != ImpactSeverity::Unknown && self.may_pause_target.is_some()
    }
}

// ───────────────────────────── 资源预算声明 ─────────────────────────────

/// 诊断任务的资源预算声明（`diagnostic_task.budget_json` 的对象）。
///
/// 这是**声明**而不是计数器：实际扣减与判定在 `collector-core::budget`（Stage 3），
/// 那里才拿得到 RSS / CPU 时间 / 磁盘 statvfs 的实时读数。领域层只固定
/// 「本次任务生效的上界是哪些、各是多少」，以便任务结束后仍能回查当时的判定依据
/// （事后改预算不得改写历史行——`collection_session.budget_json` 同纪律）。
///
/// 全部上界都是 `Option`：`None` 表示「该维度不设限」，而 `Some(0)` 表示
/// 「设限为零，等于禁止」。这两件事必须可区分，否则一个「不给磁盘额度」的配置
/// 会被写成「无限制」而放行 Heap Dump。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ResourceBudget {
    /// 最长Wall-clock（毫秒）
    pub max_duration_ms: Option<u64>,
    /// 采样间隔下界（毫秒）——防止把目标打穿
    pub min_interval_ms: Option<u64>,
    /// 事件速率上界（条/秒）
    pub max_event_rate: Option<u64>,
    /// 产物字节上界
    pub max_artifact_bytes: Option<u64>,
    /// 产物条目上界
    pub max_artifact_count: Option<u64>,
    /// 允许丢弃样本（背压时丢点并计数）；`None` 表示未声明，`Some(false)` 表示必须排队或失败
    pub allow_drop: Option<bool>,
}

// ───────────────────────────── §8.1 诊断计划 ─────────────────────────────

/// 诊断步骤（`DiagnosticPlan::steps` 的元素，§8.1「Diagnostic Steps」）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticStep {
    /// 步骤序号（从 1 起，用于报告原文排版）
    pub ordinal: u32,
    /// 步骤动作标识（`jcmd` 子命令 / Bridge 操作名 / 探针安装等）
    pub action: String,
    /// 该步骤的前置条件描述（§8.3 的六项检查由执行侧填文本，本层不判定）
    pub precondition: Option<String>,
    /// 是否为必需步骤：`false` 时该步骤失败可以落 `PARTIAL` 而不是 `FAILED`
    pub required: bool,
}

/// 停止条件（§8.1「Stop Conditions」）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct StopConditions {
    /// 到达时长上界即停
    pub duration_reached: bool,
    /// 预算触发即停
    pub budget_exceeded: bool,
    /// 目标身份变化即停
    pub identity_changed: bool,
    /// 熔断规则命中即停（`security::CircuitBreakerRules`）
    pub circuit_broken: bool,
    /// 自定义停止谓词的标识（判定逻辑在执行侧，本层只记「用了哪个」）
    pub custom_condition: Option<String>,
}

/// 诊断计划（JPA-05-001 §8.1 十二字段逐字）。
///
/// 计划与任务分离是 §8.2 的要求：同一份计划可由用户手动指定、预定义模板、
/// 规则引擎产出，并被多个任务复用。把计划压进任务字段会让「这份计划是谁定的」
/// 这一问题在第二个任务上失去答案。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticPlan {
    /// 计划身份（§8.1 `Plan ID`）
    pub id: DiagnosticPlanId,
    /// 目标（§8.1 `Target`）；`None` 表示计划尚未绑定实例（模板态）
    pub target: Option<JvmInstanceId>,
    /// 诊断目标陈述（§8.1 `Diagnostic Objective`）
    pub objective: String,
    /// 步骤清单（§8.1 `Diagnostic Steps`）
    pub steps: Vec<DiagnosticStep>,
    /// 所需能力（§8.1 `Required Capabilities`）
    pub required_capabilities: Vec<CapabilityKind>,
    /// 数据来源（§8.1 `Data Sources`）
    pub data_sources: Vec<String>,
    /// 采样策略描述（§8.1 `Sampling Strategy`；与 `metric::SamplingMethod` 的分工是
    /// 这里记「本次计划怎么采」，那里记「该指标定义按什么方式采」）
    pub sampling_strategy: Option<String>,
    /// 计划时长（§8.1 `Duration`，毫秒）
    pub duration_ms: Option<u64>,
    /// 资源预算（§8.1 `Resource Budget`）
    pub budget: ResourceBudget,
    /// 风险评估（§8.1 `Risk Assessment`）
    pub risk_assessment: Option<TargetImpact>,
    /// 授权要求（§8.1 `Authorization Requirements`）：需要的能力清单文本，
    /// 与 `required_capabilities` 的区别是后者描述「能不能采」、前者描述
    /// 「必须拿到哪种授权」
    pub authorization_requirements: Vec<String>,
    /// 停止条件（§8.1 `Stop Conditions`）
    pub stop_conditions: StopConditions,
    /// 序列化契约版本
    pub schema_version: crate::kernel::VersionInfo,
}

impl DiagnosticPlan {
    /// 新建一份未绑定目标的计划。
    #[must_use]
    pub fn new(objective: impl Into<String>) -> Self {
        Self {
            id: DiagnosticPlanId::new(),
            target: None,
            objective: objective.into(),
            steps: Vec::new(),
            required_capabilities: Vec::new(),
            data_sources: Vec::new(),
            sampling_strategy: None,
            duration_ms: None,
            budget: ResourceBudget::default(),
            risk_assessment: None,
            authorization_requirements: Vec::new(),
            stop_conditions: StopConditions::default(),
            schema_version: crate::schema_version(),
        }
    }

    /// 必需步骤的数量（`PARTIAL` 判定要用「必需步骤是否全部完成」而不是「有没有失败」）。
    #[must_use]
    pub fn required_step_count(&self) -> usize {
        self.steps.iter().filter(|s| s.required).count()
    }
}

// ───────────────────────────── §7.1 诊断任务 ─────────────────────────────

/// 诊断任务（JPA-05-001 §7.1 十二字段逐项 + `diagnostic_task` 表的落库列）。
///
/// 十二字段的对应关系逐项写清，是为了让「规范要求的字段有没有落地」可被审计：
///
/// | §7.1 | 本结构字段 |
/// |---|---|
/// | Task ID | [`Self::task_id`] |
/// | Diagnostic Session ID | [`Self::session_id`] |
/// | Target JVM Instance | [`Self::target_jvm_instance`] |
/// | Diagnostic Type | [`Self::diagnostic_type`] |
/// | Diagnostic Plan | [`Self::plan`] |
/// | Required Capabilities | [`Self::plan.required_capabilities`]（唯一一份，不重复存） |
/// | Resource Budget | [`Self::plan.budget`]（同上） |
/// | Security Context | [`Self::security_context`] |
/// | Authorization | [`Self::authorization`] |
/// | Execution State | [`Self::phase`] |
/// | Result References | [`Self::result_references`] |
/// | Audit Reference | [`Self::audit`] |
///
/// **`Required Capabilities` 与 `Resource Budget` 不在任务上重复存一份**：§7.1 把
/// 它们同时列在 Task 与 Plan 上，但同一事实两处维护必然漂移（`JPA-07-009 §7.4`
/// 的三件套同步要求同源）。计划是权威载体，任务通过持有计划来满足 §7.1。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticTask {
    /// 诊断任务身份（§7.1 `Task ID`）
    pub task_id: DiagnosticTaskId,
    /// 调度侧身份（指向 `jpa-task` 的既有 `task` 表）
    ///
    /// `None` 是合法状态：诊断业务态可以在提交调度**之前**就存在
    /// （`CREATED` / `VALIDATING` / `REJECTED` 三段都可能在还没 task 行时被记录），
    /// 这也是本字段不与 [`Self::task_id`] 合并的原因。
    pub task_ref: Option<TaskId>,
    /// 会话身份（§7.1 `Diagnostic Session ID`）
    pub session_id: Option<CollectionSessionId>,
    /// 目标 JVM 实例（§7.1 `Target JVM Instance`）
    pub target_jvm_instance: Option<JvmInstanceId>,
    /// 观测到的 PID（**只是观测属性**，JPA-02-002 §7.5 明禁以 PID 作身份）
    pub observed_pid: Option<u32>,
    /// 诊断类型（§7.1 `Diagnostic Type`）
    pub diagnostic_type: DiagnosticType,
    /// 诊断计划（§7.1 `Diagnostic Plan`）
    pub plan: DiagnosticPlan,
    /// 安全上下文引用
    pub security_context: SecurityContextRef,
    /// 授权引用（§7.1 `Authorization`）
    pub authorization: AuthorizationRef,
    /// 业务态（§7.1 `Execution State`）
    pub phase: DiagnosticPhase,
    /// 结果引用清单（§7.1 `Result References`，复数）
    ///
    /// 落库时 `diagnostic_task.artifact_ref` 只存**首个**引用，完整清单在
    /// `metadata_json`——该表在 Stage 1 已定列且只开了单值列（偏差 D-119 的
    /// 同一条纪律：不为迁就字段形态临时加列）。
    pub result_references: Vec<String>,
    /// 审计引用（§7.1 `Audit Reference`）
    pub audit: AuditRef,
    /// 影响评估（`JPA-05-001 §4.8`，落 `target_impact_json`）
    pub impact: TargetImpact,
    /// 请求时刻
    pub requested_at: Timestamp,
    /// 开始时刻（未开始为 `None`，不是「epoch 0」）
    pub started_at: Option<Timestamp>,
    /// 结束时刻（未结束为 `None`）
    pub finished_at: Option<Timestamp>,
    /// 取消原因（仅 `CANCELLED` 态有语义；其它态应为 `None`）
    pub cancel_reason: Option<CancelReason>,
    /// 错误码（`FAILED` / `REJECTED` 时非空）
    pub error_code: Option<String>,
    /// 结论置信度（`PARTIAL` 与既有 Partial Result 口径的对齐面）
    pub confidence: Option<Confidence>,
    /// 附加维度
    pub attributes: BTreeMap<String, String>,
    /// 序列化契约版本
    pub schema_version: crate::kernel::VersionInfo,
}

impl DiagnosticTask {
    /// 由计划新建一个 `CREATED` 态任务。
    ///
    /// 初值刻意保守：`authorization` 空白、`impact` 未评估、`audit` 未记录——
    /// 因为「已创建」不等于「已授权」，把初值写成已授权会让 §4.8 的八要素
    /// 在对象构造那一步就被绕过。
    #[must_use]
    pub fn new(
        diagnostic_type: DiagnosticType,
        plan: DiagnosticPlan,
        requested_at: Timestamp,
    ) -> Self {
        Self {
            task_id: DiagnosticTaskId::new(),
            task_ref: None,
            session_id: None,
            target_jvm_instance: plan.target,
            observed_pid: None,
            diagnostic_type,
            plan,
            security_context: SecurityContextRef::default(),
            authorization: AuthorizationRef::pending(),
            phase: DiagnosticPhase::Created,
            result_references: Vec::new(),
            audit: AuditRef::none(),
            impact: TargetImpact::unevaluated(),
            requested_at,
            started_at: None,
            finished_at: None,
            cancel_reason: None,
            error_code: None,
            confidence: None,
            attributes: BTreeMap::new(),
            schema_version: crate::schema_version(),
        }
    }

    /// 首个结果引用（`diagnostic_task.artifact_ref` 列的值）。
    #[must_use]
    pub fn primary_result_reference(&self) -> Option<&str> {
        self.result_references.first().map(String::as_str)
    }

    /// `PARTIAL` 态是否与置信度自洽。
    ///
    /// 这是 §7.4 第 10 行（PARTIAL = 部分成功）与 P6 既有 Partial Result 口径的
    /// **对齐判据**：一个自称部分成功却带 `confidence = 1.0` 或没有置信度的任务，
    /// 等于把「有缺口」这件事在数字上抹平了。返回 `true` 表示自洽，
    /// `false` 表示出现了「PARTIAL 却按完整结论对待」的组合。
    ///
    /// 上限取自 `QualityState::Inferred.confidence_cap()`（0.75）而不是另写一个数：
    /// 部分成功的结论必然含推断成分，因此它与推断类共用同一个既有上限。
    #[must_use]
    pub fn partial_needs_low_confidence(&self) -> bool {
        if !self.phase.is_partial() {
            return true;
        }
        match self.confidence {
            Some(value) => value.value() <= crate::kernel::QualityState::Inferred.confidence_cap(),
            None => false,
        }
    }

    /// 该任务当前是否具备继续执行的全部前置（§8.3 中本层可判的项）。
    ///
    /// 只回答「已有授权痕迹 + 影响评估已完成」两件，**不是执行授权判定**——
    /// 真正的判定在 `security` 与 `diagnostics::policy`（Stage 7），本函数的
    /// 作用只是让「未授权就往下走」在类型层可见并可测。
    /// 目标身份是否有效也不在这里回答——那需要运行时信息（§8.3 第 1 项）。
    #[must_use]
    pub fn prerequisites_met(&self) -> bool {
        self.authorization.is_granted() && self.impact.is_evaluated()
    }

    /// 影响评估是否应当挡下本次执行（`JPA-05-001 §4.8`）。
    ///
    /// 两个挡下条件：未评估（`severity = UNKNOWN`）一律挡；高影响档在
    /// **没有授权痕迹**时挡。后者必须与前者分开，否则一个已走两人在场
    /// 审批的 Heap Dump 会被永久挡住，而 §4.8 要的是「先授权后执行」而不是
    /// 「禁止执行」。
    #[must_use]
    pub fn blocked_by_impact(&self) -> bool {
        self.impact.severity == ImpactSeverity::Unknown
            || (self.impact.severity.requires_prior_authorization()
                && !self.authorization.is_granted())
    }
}

// ─────────────────── 采集会话的落库投影（D-119 闭环） ───────────────────

/// 采集会话 → `collection_session` 行的**落库投影**（`JPA-03-004 §4.2` 十字段的库面）。
///
/// # 为什么类型住 domain 而不是 `collector-core`
///
/// 载体 `collector_core::contract::CollectionSession` 在 **P7 无法被映射**：
/// 落库只能经 `data-access`（`JPA-09-003 §4.4`），而本类型必须让 `data-access` 看得见
/// ——`domain::anomaly` 头部把这条记为「P7 的 `collection_session` 就是因此挂账
/// **D-119**，本轮不得重犯」。因此本类型是**投影行**而不是第二个会话模型：
///
/// 1. **不复制状态机**。`collector-core::SessionState` 的十三态词表**唯一出处在
///    collector-core**（`JPA-03-004 §4.3` 的转移图）；本类型只装它的 `label()` 串。
///    在 domain 再造一个同名十三态枚举就是第二套词表，且它与 `DiagnosticPhase`
///    （`JPA-05-001 §7.3` 的另一个十三态机，语义是诊断业务态）**并非同一件事**——
///    两者合并或复制都会让「会话卡在哪个态」出现两种互相矛盾的读法。
/// 2. **不携带行为**。转换、取消三径、预算判定全部仍在 collector-core；本类型是
///    收尾时拍的一张**结果快照**，与 P7 `capability::CapabilityProfileRow` 同法。
/// 3. **不新增列**。`migration.rs` 的 `collection_session` 表是 P7 Stage 1 建的，
///    本轮**不加不减列**（追溯矩阵 §3.9 的 D-119 行原文）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionSessionRecord {
    /// 会话身份（`JPA-03-004 §4.2` 第 1 项，同时是行的 `id`）
    pub session_id: CollectionSessionId,
    /// 幂等代号（`JPA-05-001 §7.5`）：同 `request_id` 重放不得产生两份产物。
    /// 非空是硬要求——它是 `ux_collection_session_request` 唯一索引的键，
    /// 空串会让第二条无关会话因主键冲突被静默丢弃。
    pub request_id: String,
    /// 本次会话执行的采集动作（`JPA-03-004 §4.2` 第 7 项 `Operation`）。
    ///
    /// **表里没有 `operation` 列**（P7 建表时把这一语义命名为 `collector_kind`），
    /// 故本字段落 `collector_kind`。这是同义改名而不是新增事实；登记见入口文档
    /// D-119 闭环行。不取 `AdapterId`（`jmx`/`attach`/`jfr`/`otel`）：适配器是
    /// **「谁来采」**，操作是**「采什么」**，一列装两件事就无法按操作查历史。
    pub operation: String,
    /// JVM 身份（校验前可为 `None`，那时状态只能是 `CREATED`/`VALIDATING`）
    pub jvm_instance_id: Option<JvmInstanceId>,
    /// 目标 PID（`§4.2` 第 3 项的寻址值）
    pub target_pid: u32,
    /// 会话态标签（词表唯一出处见类型头第 1 条）
    pub session_state: String,
    /// 桥侧回读的协议版本；`None` 表示从未握手（**不落本端常量**，两者不等才是有用信息）
    pub protocol_version: Option<String>,
    /// 开始时刻（`§4.2` 第 5 项）
    pub started_at: Timestamp,
    /// 结束时刻（`§4.2` 第 6 项）：终态下 `None` 是违规，由 `is_well_formed()` 判定
    pub ended_at: Option<Timestamp>,
    /// 取消原因（与错误码分开：「谁让我停」与「我为什么停」不同问）
    pub cancel_reason: Option<CancelReason>,
    /// 错误码
    pub error_code: Option<String>,
    /// 人读错误消息
    pub error_message: Option<String>,
    /// 产物条数（`result.artifacts.len()`；无结果时为 0 而不是 NULL，
    /// 因为「零产物」本身是事实）
    pub artifact_count: u64,
    /// 背压/预算丢弃条数：**`None` 与 `Some(0)` 必须是两回事**（migration.rs 的
    /// 列注释原文：「未发生背压丢弃」与「确实丢了 0 条」在报告里不能读成同一件事）
    pub dropped_count: Option<u64>,
    /// 会话生效的预算快照（事后调预算不得改写历史行的判定依据）
    pub budget: Option<ResourceBudget>,
}

impl CollectionSessionRecord {
    /// `collection_session` 的**提升列清单**（唯一出处，与写侧 `promoted()` 逐列对账）。
    ///
    /// 十七列里**只有十六列进清单**：`requested_at` 在 `JPA-03-004 §4.2` 的十字段中
    /// 没有对应事实（`Started At` 是会话出生时刻，不是「请求被提交」的时刻），
    /// 按 **D-272** 的纪律留 NULL 而不编值——用 `started_at` 冒充请求时刻会让
    /// 「排队等了多久」这一 §16.4 的开销结论永远为 0。
    pub const COLUMN_NAMES: [&'static str; 16] = [
        "session_id",
        "request_id",
        "collector_kind",
        "jvm_instance_id",
        "target_pid",
        "session_state",
        "protocol_version",
        "started_at",
        "ended_at",
        "cancel_reason",
        "error_code",
        "error_message",
        "artifact_count",
        "dropped_count",
        "budget_json",
        "duration_ms",
    ];

    /// 会话时长毫秒（`duration_ms` 列的唯一出处）。
    ///
    /// 未结束时是 `None` 而不是「至今」：投影行是收尾时拍的快照，用查询时刻倒推
    /// 会让同一行在不同时间读出一个不同的时长——那就不可能作为开销证据。
    /// 时间戳不可表达（越界 `i64`）时同样 `None`，不退回 0。
    #[must_use]
    pub fn duration_ms(&self) -> Option<i64> {
        let started = self.started_at.unix_millis()?;
        let ended = self.ended_at.as_ref()?.unix_millis()?;
        ended.checked_sub(started)
    }

    /// 是否已进入终态（只认 `JPA-03-004 §4.3` 的七个终态标签）。
    ///
    /// 判据取自标签而不是布尔字段：库里那列就是标签，若另存一个 `is_terminal`
    /// 就会与 `session_state` 分叉。
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        matches!(
            self.session_state.as_str(),
            "COMPLETED"
                | "REJECTED"
                | "FAILED"
                | "TIMEOUT"
                | "TARGET_EXITED"
                | "CANCELLED"
                | "DETACH_FAILED"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> DiagnosticPlan {
        DiagnosticPlan::new("定位堆增长来源")
    }

    fn millis_at(value: i64) -> Timestamp {
        use crate::kernel::{ClockDomainId, RawUnit, TimeScale};
        Timestamp::from_raw(
            value,
            RawUnit::Millisecond,
            ClockDomainId::host_wall_clock(),
            TimeScale::UnixTime,
        )
    }

    fn session_record(ended: bool) -> CollectionSessionRecord {
        CollectionSessionRecord {
            session_id: CollectionSessionId::new(),
            request_id: "req-1".into(),
            operation: "jfr_start".into(),
            jvm_instance_id: None,
            target_pid: 0,
            session_state: "EXECUTING".into(),
            protocol_version: None,
            started_at: millis_at(1_700_000_000_000),
            ended_at: ended.then(|| millis_at(1_700_000_003_000)),
            cancel_reason: None,
            error_code: None,
            error_message: None,
            artifact_count: 0,
            dropped_count: None,
            budget: None,
        }
    }

    #[test]
    fn wp_p8_d119_the_session_record_is_a_projection_not_a_second_state_machine() {
        // **不加不减列**：十六列可写 + `requested_at` 不写 = P7 建表的十七列。
        assert_eq!(CollectionSessionRecord::COLUMN_NAMES.len(), 16);
        // 反验：清单里没有「为凑映射而新增」的列，也没有与专列重叠的通用列。
        for forbidden in [
            "operation",
            "bridge_id",
            "result_json",
            "status",
            "requested_at",
        ] {
            assert!(
                !CollectionSessionRecord::COLUMN_NAMES.contains(&forbidden),
                "collection_session 的映射清单不得含 {forbidden}：前者不存在，后三者要么重复要么无来源"
            );
        }

        // 终态判定只从标签读，不另存布尔（否则两处会分叉）。
        assert!(!session_record(false).is_terminal());
        let mut done = session_record(true);
        assert!(!done.is_terminal(), "EXECUTING 不是终态");
        done.session_state = "DETACH_FAILED".into();
        assert!(done.is_terminal(), "§4.3 把 DETACH_FAILED 算终态但不算成功");

        // duration_ms 只能现算，未结束是 None 而不是「至今」。
        assert_eq!(session_record(false).duration_ms(), None);
        // 进了终态却没拍结束时刻（§4.4 第 4 条的违规形状）：仍不得倒推一个数。
        done.ended_at = None;
        assert_eq!(done.duration_ms(), None, "没有结束时刻就没有时长");
        let timed = session_record(true);
        assert_eq!(timed.duration_ms(), Some(3_000), "时长取结束与开始的毫秒差");

        // 协议版本不默认成任何字符串：「从未握手」与「握到某个版本」必须可区分。
        assert_eq!(timed.protocol_version, None);
    }

    #[test]
    fn wp_p7_010_phase_spec_is_thirteen_and_terminals_are_five() {
        // §7.4 恰 13 行；§7.3 图里无出边的恰 5 个。
        assert_eq!(DiagnosticPhase::SPEC.len(), 13);
        let terminals: Vec<_> = DiagnosticPhase::SPEC
            .iter()
            .copied()
            .filter(|phase| phase.is_terminal())
            .collect();
        assert_eq!(
            terminals.len(),
            5,
            "§7.3 的终态是 SUCCEEDED/PARTIAL/FAILED/REJECTED/CANCELLED"
        );
        // `Unknown` 不在 §7.4 的 13 行里，读侧兜底不得伪装成规范态。
        assert!(!DiagnosticPhase::SPEC.contains(&DiagnosticPhase::Unknown));
        assert!(DiagnosticPhase::ALL.contains(&DiagnosticPhase::Unknown));
    }

    #[test]
    fn wp_p7_010_cancel_paths_are_the_six_from_section_7_6() {
        // 计划 §Stage 3 只写「三径」，§7.6 写六条；本枚举按六条建，三径是子集。
        let named: Vec<_> = CancelReason::ALL
            .iter()
            .copied()
            .filter(|r| *r != CancelReason::Unknown)
            .collect();
        assert_eq!(named.len(), 6, "§7.6 列了六条取消途径");
        assert!(CancelReason::IdentityChanged.is_unilateral());
        assert!(CancelReason::SecurityPolicy.is_unilateral());
        assert!(!CancelReason::UserRequested.is_unilateral());
        // `Unknown` 不算单方面取消：没记录原因时不能替用户认领这次取消。
        assert!(!CancelReason::Unknown.is_unilateral());
    }

    #[test]
    fn wp_p7_010_heap_dump_is_not_a_low_cost_operation() {
        // §4.8 的关键约束：Heap Dump 必须落盘且属高影响档。
        assert!(DiagnosticType::HeapDump.produces_file_artifact());
        assert!(DiagnosticType::JfrRecording.produces_file_artifact());
        assert!(!DiagnosticType::MetricsObservation.produces_file_artifact());
        // 而 CPU / Wall-clock 两种画像在 §7.2 里是**两个**类型，不得合并。
        assert_ne!(
            DiagnosticType::CpuProfiling,
            DiagnosticType::WallClockProfiling,
            "O6 裁定的两条不同数据通路必须在类型上可区分"
        );
    }

    #[test]
    fn wp_p7_010_unevaluated_impact_is_not_zero_impact() {
        // Option::None = 未评估；Some(0) = 评估结果是零。
        let unevaluated = TargetImpact::unevaluated();
        assert!(!unevaluated.is_evaluated());
        assert_eq!(unevaluated.estimated_bytes, None);

        let evaluated_zero = TargetImpact {
            severity: ImpactSeverity::Negligible,
            may_pause_target: Some(false),
            estimated_bytes: Some(0),
            ..TargetImpact::unevaluated()
        };
        assert!(evaluated_zero.is_evaluated());
        assert_eq!(evaluated_zero.estimated_bytes, Some(0));
        assert_ne!(
            unevaluated.estimated_bytes, evaluated_zero.estimated_bytes,
            "「没算过」与「算出来是零」必须在数据上可区分"
        );
    }

    #[test]
    fn wp_p7_010_partial_phase_requires_bounded_confidence() {
        let at = Timestamp::now();
        let mut task = DiagnosticTask::new(DiagnosticType::HeapDump, plan(), at);
        // 非 PARTIAL 态一律自洽（本判据只管 PARTIAL 这一件事）。
        assert!(task.partial_needs_low_confidence());

        task.phase = DiagnosticPhase::Partial;
        assert!(
            !task.partial_needs_low_confidence(),
            "PARTIAL 且无置信度等于把缺口包装成完整结论"
        );

        task.confidence = Some(Confidence::CERTAIN);
        assert!(
            !task.partial_needs_low_confidence(),
            "PARTIAL 却带 1.0 置信度自相矛盾"
        );

        task.confidence = Some(Confidence::ZERO);
        assert!(task.partial_needs_low_confidence());
    }

    #[test]
    fn wp_p7_010_fresh_task_claims_no_authorization() {
        let at = Timestamp::now();
        // §4.8 八要素里「用户授权」的构造面防线：新建任务不得自带授权与审计。
        let task = DiagnosticTask::new(DiagnosticType::MethodTracing, plan(), Timestamp::now());
        assert!(!task.authorization.is_granted());
        assert!(!task.audit.is_recorded());
        assert!(!task.impact.is_evaluated());
        assert_eq!(task.phase, DiagnosticPhase::Created);
        assert_eq!(task.task_ref, None, "未提交调度时调度身份必须为空");
        // 未评估的影响一律挡下（§4.8）。
        assert!(task.blocked_by_impact());
        assert!(!task.prerequisites_met());

        // 走完授权并评估为高影响：仍因缺授权痕迹而被挡。
        let mut authorized = DiagnosticTask::new(DiagnosticType::MethodTracing, plan(), at);
        authorized.impact = TargetImpact {
            severity: ImpactSeverity::High,
            may_pause_target: Some(true),
            ..TargetImpact::unevaluated()
        };
        assert!(
            authorized.blocked_by_impact(),
            "高影响档没有授权痕迹时必须挡下"
        );

        // 拿到授权后不再被挡——§4.8 要的是「先授权后执行」而不是「禁止执行」。
        authorized.authorization = AuthorizationRef {
            token_ref: Some("token-1".into()),
            approval_ref: Some("approval-1".into()),
            policy_version: None,
        };
        assert!(!authorized.blocked_by_impact());
        assert!(authorized.prerequisites_met());
    }
}
