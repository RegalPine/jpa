//! `async_context::context` —— 异步上下文与 Trace 关联的判定表
//! （`JPA-05-002 §19.1` 的 `async_context/context.rs`，正文依据 §11 与 §12）。
//!
//! # 为什么关联质量是一张表而不是一个布尔
//!
//! §12.5 要求关联结果**必须标记** DIRECT / PROPAGATED / CORRELATED / INFERRED /
//! UNAVAILABLE，并且明写「时间重叠不能单独作为 DIRECT 关联证据」。本文件的
//! [`correlate`] 就是那条禁令的落码处：它的输入 [`CorrelationEvidence`] 里
//! `time_overlap_only` 与身份字段是**分开的两件事**，因此「只重叠、没有身份」
//! 在这张表上不可能得出 `Direct`（用例 `time_overlap_alone_never_becomes_direct` 反向钉住）。
//!
//! # 上下文不得凭猜测补齐
//!
//! §11.1 的出发点是「只依赖 ThreadLocal 或线程 ID 无法准确还原异步关系」。
//! 因此 [`AsyncExecutionContext`] 的 `execution_thread`、`trace`、`propagation`
//! 全部可空，且**空值与零值不可互换**：`queue_wait()` 在缺少执行时刻时返回 `None`，
//! 返回 0 就是把「没测到」写成「没有排队」。

use serde::{Deserialize, Serialize};

use crate::event::invocation::InvocationId;
use crate::event::method_event::ThreadIdentity;

/// 异步上下文标识。
///
/// 与 [`crate::probe::ProbeId`] 同理用数字而不是 UUID：JVMTI agent 的环形缓冲里
/// 只有整数槽位（见 `planning::budget::EVENT_RECORD_BYTES` 的字段清单），
/// 让 Rust 侧凭空造 UUID 就等于给一条没有来源的身份编一个号。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AsyncContextId(pub u64);

impl AsyncContextId {
    /// 标识是否有效（0 保留给「无上下文」，不得当成一个真实上下文）。
    #[must_use]
    pub const fn is_valid(self) -> bool {
        self.0 != 0
    }
}

impl std::fmt::Display for AsyncContextId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "async-{}", self.0)
    }
}

/// §11.2 支持的异步场景（十个词逐字，第十一个是本层的读不回兜底）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AsyncScenario {
    /// Executor
    Executor,
    /// ThreadPoolExecutor
    ThreadPoolExecutor,
    /// ForkJoinPool
    ForkJoinPool,
    /// CompletableFuture
    CompletableFuture,
    /// ScheduledExecutorService
    ScheduledExecutorService,
    /// Future
    Future,
    /// Callback
    Callback,
    /// Reactive Pipeline
    ReactivePipeline,
    /// Virtual Thread
    VirtualThread,
    /// 用户自定义任务调度器
    CustomScheduler,
    /// 读不回：不得拿它冒充上面十种之一
    #[default]
    #[serde(other)]
    Unrecognized,
}

impl AsyncScenario {
    /// §11.2 的十种场景（不含兜底）。
    pub const SPEC_TAGS: [&'static str; 10] = [
        "EXECUTOR",
        "THREAD_POOL_EXECUTOR",
        "FORK_JOIN_POOL",
        "COMPLETABLE_FUTURE",
        "SCHEDULED_EXECUTOR_SERVICE",
        "FUTURE",
        "CALLBACK",
        "REACTIVE_PIPELINE",
        "VIRTUAL_THREAD",
        "CUSTOM_SCHEDULER",
    ];

    /// 全 list（11 值 = 10 场景 + 1 兜底）。
    pub const ALL: [AsyncScenario; 11] = [
        AsyncScenario::Executor,
        AsyncScenario::ThreadPoolExecutor,
        AsyncScenario::ForkJoinPool,
        AsyncScenario::CompletableFuture,
        AsyncScenario::ScheduledExecutorService,
        AsyncScenario::Future,
        AsyncScenario::Callback,
        AsyncScenario::ReactivePipeline,
        AsyncScenario::VirtualThread,
        AsyncScenario::CustomScheduler,
        AsyncScenario::Unrecognized,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            AsyncScenario::Executor => "EXECUTOR",
            AsyncScenario::ThreadPoolExecutor => "THREAD_POOL_EXECUTOR",
            AsyncScenario::ForkJoinPool => "FORK_JOIN_POOL",
            AsyncScenario::CompletableFuture => "COMPLETABLE_FUTURE",
            AsyncScenario::ScheduledExecutorService => "SCHEDULED_EXECUTOR_SERVICE",
            AsyncScenario::Future => "FUTURE",
            AsyncScenario::Callback => "CALLBACK",
            AsyncScenario::ReactivePipeline => "REACTIVE_PIPELINE",
            AsyncScenario::VirtualThread => "VIRTUAL_THREAD",
            AsyncScenario::CustomScheduler => "CUSTOM_SCHEDULER",
            AsyncScenario::Unrecognized => "UNRECOGNIZED",
        }
    }

    /// 反查标签；读不回落 `Unrecognized`。
    pub fn parse(text: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|scenario| scenario.label() == text)
            .unwrap_or(AsyncScenario::Unrecognized)
    }

    /// 是否属于 §11.2 的正式场景（兜底不算）。
    #[must_use]
    pub const fn is_supported(self) -> bool {
        !matches!(self, AsyncScenario::Unrecognized)
    }

    /// 是否属于 V1.0 的「基础异步上下文」范围（§24 V1.0 第 6 项）。
    ///
    /// §24 把 CompletableFuture / ForkJoinPool / 虚拟线程的深度关联与 Reactive
    /// 管道明确推到 V1.1 与 V1.2，因此这四种场景**可以建立上下文、不得宣称已深度
    /// 关联**。把它写成布尔位，报告里就无法区分「没做」与「做了一半」。
    #[must_use]
    pub const fn is_deep_correlation_pending(self) -> bool {
        matches!(
            self,
            AsyncScenario::CompletableFuture
                | AsyncScenario::ForkJoinPool
                | AsyncScenario::VirtualThread
                | AsyncScenario::ReactivePipeline
        )
    }
}

/// §11.3 的 `Propagation Status`（规范只给了字段名、未给取值，故本层定名）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PropagationStatus {
    /// 提交侧捕获、执行侧原样恢复（上下文对象随任务一起传了过去）
    Carried,
    /// 由框架适配器补齐（§12.3 第 3 优先级）
    Adapted,
    /// 线程切换发生且上下文没跟上：关系只能靠证据推断
    Broken,
    /// 观测过但判不出（例如上下文对象存在但字段为空）
    ObservedEmpty,
    /// 未观测：不得写成 `Broken`——「没看」与「看了没接上」是两件事
    #[default]
    #[serde(other)]
    NotObserved,
}

impl PropagationStatus {
    /// 全 list（5 值）。
    pub const ALL: [PropagationStatus; 5] = [
        PropagationStatus::Carried,
        PropagationStatus::Adapted,
        PropagationStatus::Broken,
        PropagationStatus::ObservedEmpty,
        PropagationStatus::NotObserved,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            PropagationStatus::Carried => "CARRIED",
            PropagationStatus::Adapted => "ADAPTED",
            PropagationStatus::Broken => "BROKEN",
            PropagationStatus::ObservedEmpty => "OBSERVED_EMPTY",
            PropagationStatus::NotObserved => "NOT_OBSERVED",
        }
    }

    /// 上下文是否算接上了（只有前两者）。
    #[must_use]
    pub const fn is_link_established(self) -> bool {
        matches!(
            self,
            PropagationStatus::Carried | PropagationStatus::Adapted
        )
    }
}

/// §12.5 关联质量（五个词逐字，第六个是本层的读不回兜底）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CorrelationQuality {
    /// DIRECT：直接读取到已传播的 Trace Context（§12.3 第 1 优先级）
    Direct,
    /// PROPAGATED：显式上下文传递或框架适配器传播（§12.3 第 2/3 优先级）
    Propagated,
    /// CORRELATED：其他可验证上下文关系（§12.3 第 4 优先级）
    Correlated,
    /// INFERRED：只有间接证据（时间、线程、命名），未达可验证关系
    Inferred,
    /// UNAVAILABLE：关联不上
    Unavailable,
    /// 读不回：不得冒充上面五档中的任何一档
    #[default]
    #[serde(other)]
    Unreadable,
}

impl CorrelationQuality {
    /// §12.5 的五档（不含兜底）。
    pub const SPEC_TAGS: [&'static str; 5] = [
        "DIRECT",
        "PROPAGATED",
        "CORRELATED",
        "INFERRED",
        "UNAVAILABLE",
    ];

    /// 全 list（6 值）。
    pub const ALL: [CorrelationQuality; 6] = [
        CorrelationQuality::Direct,
        CorrelationQuality::Propagated,
        CorrelationQuality::Correlated,
        CorrelationQuality::Inferred,
        CorrelationQuality::Unavailable,
        CorrelationQuality::Unreadable,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            CorrelationQuality::Direct => "DIRECT",
            CorrelationQuality::Propagated => "PROPAGATED",
            CorrelationQuality::Correlated => "CORRELATED",
            CorrelationQuality::Inferred => "INFERRED",
            CorrelationQuality::Unavailable => "UNAVAILABLE",
            CorrelationQuality::Unreadable => "UNREADABLE",
        }
    }

    /// 反查标签。
    pub fn parse(text: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|quality| quality.label() == text)
            .unwrap_or(CorrelationQuality::Unreadable)
    }

    /// 该档位是否可当作事实呈现（§21.4「不能将不完整调用树呈现为完整事实」同源）。
    ///
    /// `Inferred` 及以下**不是**事实而是推测，报告与 CLI 必须按估计值标注。
    #[must_use]
    pub const fn is_assertable(self) -> bool {
        matches!(
            self,
            CorrelationQuality::Direct
                | CorrelationQuality::Propagated
                | CorrelationQuality::Correlated
        )
    }

    /// 可信度排序（越大越可信），供 §21.4 的数据完整性提示取最差值汇总。
    #[must_use]
    pub const fn rank(self) -> u8 {
        match self {
            CorrelationQuality::Direct => 4,
            CorrelationQuality::Propagated => 3,
            CorrelationQuality::Correlated => 2,
            CorrelationQuality::Inferred => 1,
            CorrelationQuality::Unavailable => 0,
            CorrelationQuality::Unreadable => 0,
        }
    }
}

/// §12.3 关联方式（四级优先级逐字 + 兜底）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CorrelationRoute {
    /// 1. 直接读取已传播的 Trace Context
    ReadPropagatedContext,
    /// 2. 显式上下文传递
    ExplicitTransfer,
    /// 3. 框架适配器传播
    FrameworkAdapter,
    /// 4. 其他可验证上下文关系
    VerifiableContextRelation,
    /// 没有可用路径：不得拿「时间接近」冒充第 4 级
    #[default]
    #[serde(other)]
    None,
}

impl CorrelationRoute {
    /// 全 list（5 值）。
    pub const ALL: [CorrelationRoute; 5] = [
        CorrelationRoute::ReadPropagatedContext,
        CorrelationRoute::ExplicitTransfer,
        CorrelationRoute::FrameworkAdapter,
        CorrelationRoute::VerifiableContextRelation,
        CorrelationRoute::None,
    ];

    /// §12.3 的优先级序号（1 最高；`None` 给 5 表示不参与排序）。
    #[must_use]
    pub const fn priority(self) -> u8 {
        match self {
            CorrelationRoute::ReadPropagatedContext => 1,
            CorrelationRoute::ExplicitTransfer => 2,
            CorrelationRoute::FrameworkAdapter => 3,
            CorrelationRoute::VerifiableContextRelation => 4,
            CorrelationRoute::None => 5,
        }
    }

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            CorrelationRoute::ReadPropagatedContext => "READ_PROPAGATED_CONTEXT",
            CorrelationRoute::ExplicitTransfer => "EXPLICIT_TRANSFER",
            CorrelationRoute::FrameworkAdapter => "FRAMEWORK_ADAPTER",
            CorrelationRoute::VerifiableContextRelation => "VERIFIABLE_CONTEXT_RELATION",
            CorrelationRoute::None => "NONE",
        }
    }

    /// 取两条路径里优先级更高的一条（§12.3「优先级」的直接翻译）。
    #[must_use]
    pub const fn preferred(self, other: CorrelationRoute) -> CorrelationRoute {
        if self.priority() <= other.priority() {
            self
        } else {
            other
        }
    }
}

/// §12.2 关联属性的载体（六项中的 Trace Context 一项，其余五项分属事件与任务）。
///
/// `trace_id_raw` / `span_id_raw` 保留**原文**而不是解析后的值：跨系统导入时必须
/// 能回查原始输入（`JPA-02-008 §4.2` 末段同纪律），归一化之后原文就丢了。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TraceContext {
    /// Trace ID 原文
    pub trace_id_raw: Option<String>,
    /// Span ID 原文
    pub span_id_raw: Option<String>,
    /// Parent Span ID 原文
    pub parent_span_id_raw: Option<String>,
    /// W3C traceparent 之类的整串上下文（存在即优先保留）
    pub trace_parent: Option<String>,
    /// 该上下文是怎么来的（决定关联质量，不是装饰字段）
    pub route: CorrelationRoute,
}

impl TraceContext {
    /// 是否至少带了一个可用的 trace-id。
    #[must_use]
    pub fn has_trace_id(&self) -> bool {
        self.trace_id_raw
            .as_deref()
            .or(self.trace_parent.as_deref())
            .is_some_and(|text| !text.trim().is_empty())
    }

    /// 是否带 span 身份。
    #[must_use]
    pub fn has_span_id(&self) -> bool {
        self.span_id_raw
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty())
    }

    /// 与另一份上下文是否共享 trace-id（§12.3 第 4 级的判据之一）。
    #[must_use]
    pub fn shares_trace(&self, other: &TraceContext) -> bool {
        match (self.trace_key(), other.trace_key()) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        }
    }

    /// trace 判等用的键（trim 后小写；空串视为无）。
    fn trace_key(&self) -> Option<String> {
        self.trace_id_raw
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(|text| text.to_ascii_lowercase())
    }
}

/// 一次关联判定的输入证据。
///
/// 四个字段缺一不可，因为 §12.5 的禁令正是针对「只有时间重叠」这一种输入：
/// 如果证据里没有 `time_overlap_only` 这个位置，那条禁令就只能靠注释约束。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorrelationEvidence {
    /// 关联路径（§12.3 四级）
    pub route: CorrelationRoute,
    /// 双方是否共享 trace-id
    pub shares_trace_id: bool,
    /// 双方是否共享 span-id（同一 span 下的两次调用）
    pub shares_span_id: bool,
    /// 证据是否**只有**时间重叠
    pub time_overlap_only: bool,
}

impl CorrelationEvidence {
    /// 由两份上下文构造证据：这是最常见的调用形态，也是「重叠」最容易混进来的地方。
    #[must_use]
    pub fn between(left: &TraceContext, right: &TraceContext, time_overlap_only: bool) -> Self {
        Self {
            route: left.route.preferred(right.route),
            shares_trace_id: left.shares_trace(right),
            shares_span_id: match (left.has_span_id(), right.has_span_id()) {
                (true, true) => left.span_id_raw == right.span_id_raw,
                _ => false,
            },
            time_overlap_only,
        }
    }
}

/// §12.5 的判定表：证据进、关联质量出。
///
/// 规则顺序有意先判「身份是否存在」再判「路径」：**声称读到了上下文却没有身份**
/// 比「没读到」更危险，因为它会留下一条看起来合法的 DIRECT。
#[must_use]
pub fn correlate(evidence: &CorrelationEvidence) -> CorrelationQuality {
    let has_identity = evidence.shares_trace_id || evidence.shares_span_id;
    if !has_identity {
        // 没有任何身份重合：重叠只能推断，路径再高也不给关联结论。
        return if evidence.time_overlap_only {
            CorrelationQuality::Inferred
        } else {
            CorrelationQuality::Unavailable
        };
    }
    if evidence.time_overlap_only {
        // §12.5 末句：时间重叠不能单独作为 DIRECT 证据。走到这里身份是有的，
        // 但「单独」二字已由上一条分支挡掉，故这里按路径正常降级即可。
        return match evidence.route {
            CorrelationRoute::ReadPropagatedContext => CorrelationQuality::Direct,
            CorrelationRoute::ExplicitTransfer | CorrelationRoute::FrameworkAdapter => {
                CorrelationQuality::Propagated
            }
            CorrelationRoute::VerifiableContextRelation => CorrelationQuality::Correlated,
            CorrelationRoute::None => CorrelationQuality::Inferred,
        };
    }
    match evidence.route {
        CorrelationRoute::ReadPropagatedContext => CorrelationQuality::Direct,
        CorrelationRoute::ExplicitTransfer | CorrelationRoute::FrameworkAdapter => {
            CorrelationQuality::Propagated
        }
        CorrelationRoute::VerifiableContextRelation => CorrelationQuality::Correlated,
        // 有身份重合但没有任何声明路径：最多算可验证关系的弱化版。
        CorrelationRoute::None => CorrelationQuality::Correlated,
    }
}

/// §11.3 的 `AsyncExecutionContext`（八字段逐字对齐，命名按本层既有 snake_case 惯例）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AsyncExecutionContext {
    /// 1. Context ID
    pub context_id: AsyncContextId,
    /// 2. Parent Invocation ID（调用链上的祖父调用；`None` = 提交方本身是根）
    pub parent_invocation_id: Option<InvocationId>,
    /// 3. Submission Invocation ID（提交任务的那次方法调用）
    pub submission_invocation_id: InvocationId,
    /// 4. Trace Context
    pub trace: Option<TraceContext>,
    /// 5. Task ID（**业务任务标识**，不是 `kernel::TaskId`：见字段说明）
    pub task_label: Option<String>,
    /// 6. Submission Thread
    pub submission_thread: ThreadIdentity,
    /// 7. Execution Thread（`None` = 尚未开始执行，或切换未被观测到）
    pub execution_thread: Option<ThreadIdentity>,
    /// 8. Propagation Status
    pub propagation: PropagationStatus,
    /// §11.4 Submission Time（单调毫秒；与下面一项都不属于 §11.3 的八字段，
    /// 但 §11.4 要求区分提交与执行时刻，没有时间就无从区分）
    pub submitted_at_mono_millis: i64,
    /// §11.4 Execution Time（`None` = 未开始）
    pub started_at_mono_millis: Option<i64>,
    /// 场景（§11.2 十选一）
    pub scenario: AsyncScenario,
}

impl AsyncExecutionContext {
    /// 刚提交、尚未执行（§11.4 的最初状态）。
    ///
    /// `propagation` 初值是 `NotObserved` 而不是 `Carried`：上下文是否真的跟过去了，
    /// 要等执行侧的观测到位才能判（§11.1 反对的正是「以为跟过去了」）。
    #[must_use]
    pub fn submitted(
        context_id: AsyncContextId,
        submission_invocation_id: InvocationId,
        submission_thread: ThreadIdentity,
        scenario: AsyncScenario,
        submitted_at_mono_millis: i64,
    ) -> Self {
        Self {
            context_id,
            parent_invocation_id: None,
            submission_invocation_id,
            trace: None,
            task_label: None,
            submission_thread,
            execution_thread: None,
            propagation: PropagationStatus::NotObserved,
            submitted_at_mono_millis,
            started_at_mono_millis: None,
            scenario,
        }
    }

    /// 记录执行侧观测，并按 §11.3 的语义判定传播状态。
    ///
    /// 判据只有两条且互相独立：线程是否换了、上下文是否带过来了。
    /// 同线程执行（例如 direct executor）不算「上下文传播成功」——它根本没跨线程。
    pub fn observe_execution(
        &mut self,
        execution_thread: ThreadIdentity,
        started_at_mono_millis: i64,
        carried_trace: Option<TraceContext>,
    ) {
        self.execution_thread = Some(execution_thread.clone());
        self.started_at_mono_millis = Some(started_at_mono_millis);
        let crossed = self.submission_thread != execution_thread;
        self.propagation = match carried_trace {
            Some(trace) if trace.has_trace_id() || trace.has_span_id() => {
                self.trace = Some(trace);
                match self.trace.as_ref().map(|value| value.route) {
                    Some(CorrelationRoute::FrameworkAdapter) => PropagationStatus::Adapted,
                    _ => PropagationStatus::Carried,
                }
            }
            Some(_) => PropagationStatus::ObservedEmpty,
            None if crossed => PropagationStatus::Broken,
            None => PropagationStatus::NotObserved,
        };
    }

    /// §11.4 Queue Wait Time（提交到开始执行的间隔）。缺任一侧观测返回 `None`。
    #[must_use]
    pub fn queue_wait_millis(&self) -> Option<i64> {
        self.started_at_mono_millis
            .map(|started| started.saturating_sub(self.submitted_at_mono_millis))
    }

    /// 是否观测到线程切换（§21.3 的「线程切换」展示项）。
    #[must_use]
    pub fn crossed_threads(&self) -> bool {
        self.execution_thread
            .as_ref()
            .is_some_and(|execution| *execution != self.submission_thread)
    }

    /// 上下文与提交调用的关联质量（§12.5 在本模型上的投影）。
    #[must_use]
    pub fn correlation_quality(&self) -> CorrelationQuality {
        async_link_quality(self)
    }
}

/// 异步链路本身的关联质量。
///
/// 与 [`correlate`] 的分工：`correlate` 判「两份上下文之间」，本函数判
/// 「一次异步切换有没有把链路接住」。判据依次是：
///
/// 1. 没有执行侧观测 ⇒ `Unavailable`（链路根本没接上，谈不上质量）；
/// 2. `NotObserved` ⇒ `Unavailable`（观测缺失不得被读成「接上了」）；
/// 3. 接住了上下文且有 trace 身份 ⇒ 由路径决定质量（`CorrelationRoute::None`
///    时给 `Inferred`，因为「上下文对象传过去了但没人声明它是谁」仍是推断）；
/// 4. `Broken` / `ObservedEmpty` ⇒ `Inferred`（只剩时间与线程号可用）。
#[must_use]
pub fn async_link_quality(context: &AsyncExecutionContext) -> CorrelationQuality {
    if context.execution_thread.is_none() || context.propagation == PropagationStatus::NotObserved {
        return CorrelationQuality::Unavailable;
    }
    match context.propagation {
        PropagationStatus::Carried | PropagationStatus::Adapted => {
            let route = context
                .trace
                .as_ref()
                .map(|trace| trace.route)
                .unwrap_or(CorrelationRoute::None);
            if context
                .trace
                .as_ref()
                .is_some_and(TraceContext::has_trace_id)
            {
                correlate(&CorrelationEvidence {
                    route,
                    shares_trace_id: true,
                    shares_span_id: false,
                    time_overlap_only: false,
                })
            } else {
                CorrelationQuality::Inferred
            }
        }
        PropagationStatus::Broken | PropagationStatus::ObservedEmpty => {
            CorrelationQuality::Inferred
        }
        PropagationStatus::NotObserved => CorrelationQuality::Unavailable,
    }
}

/// §11.2 的场景数（守护用例与追溯矩阵都用它，不写死数字）。
pub const SCENARIO_COUNT: usize = 10;

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(id: u64) -> ThreadIdentity {
        ThreadIdentity::platform(id, Some(format!("worker-{id}")))
    }

    fn trace(id: &str, route: CorrelationRoute) -> TraceContext {
        TraceContext {
            trace_id_raw: Some(id.to_string()),
            span_id_raw: Some(format!("span-{id}")),
            parent_span_id_raw: None,
            trace_parent: None,
            route,
        }
    }

    fn submitted() -> AsyncExecutionContext {
        AsyncExecutionContext::submitted(
            AsyncContextId(7),
            InvocationId(101),
            thread(1),
            AsyncScenario::ThreadPoolExecutor,
            1_000,
        )
    }

    #[test]
    fn eight_context_fields_are_all_present_and_distinguishable() {
        // §11.3 八字段的接线证据：一次完整观测必须能把八项都填上真实值。
        let mut context = submitted();
        context.parent_invocation_id = Some(InvocationId(99));
        context.task_label = Some("order-sync-task".to_string());
        context.observe_execution(
            thread(2),
            1_250,
            Some(trace("abc", CorrelationRoute::ExplicitTransfer)),
        );
        assert_eq!(context.context_id, AsyncContextId(7));
        assert_eq!(context.parent_invocation_id, Some(InvocationId(99)));
        assert_eq!(context.submission_invocation_id, InvocationId(101));
        assert!(context.trace.is_some(), "Trace Context");
        assert!(context.task_label.is_some(), "Task ID");
        assert_eq!(context.submission_thread.os_thread_id, 1);
        assert_eq!(context.execution_thread.as_ref().unwrap().os_thread_id, 2);
        assert_eq!(
            context.propagation,
            PropagationStatus::Carried,
            "Propagation Status"
        );
    }

    #[test]
    fn ten_spec_scenarios_are_named_verbatim() {
        // §11.2 十个词逐个点名：少一个就意味着有一种异步机制没人认领。
        let tags: Vec<&str> = AsyncScenario::ALL
            .iter()
            .copied()
            .filter(|scenario| scenario.is_supported())
            .map(AsyncScenario::label)
            .collect();
        assert_eq!(tags, AsyncScenario::SPEC_TAGS.to_vec());
        assert_eq!(tags.len(), SCENARIO_COUNT);
        assert_eq!(
            AsyncScenario::ALL.len(),
            SCENARIO_COUNT + 1,
            "十场景 + 一兜底"
        );
    }

    #[test]
    fn an_unreadable_scenario_tag_does_not_borrow_a_supported_identity() {
        // 反证：未来新增的场景标签不得被读成已有的十种之一，否则兼容性结论会被冒领。
        assert_eq!(
            AsyncScenario::parse("GRAAL_NATIVE_IMAGE"),
            AsyncScenario::Unrecognized
        );
        assert!(!AsyncScenario::Unrecognized.is_supported());
    }

    #[test]
    fn queue_wait_is_none_before_execution_is_observed() {
        // §11.4：区分 Submission Time 与 Execution Time。未执行时给 0 就是造假。
        let context = submitted();
        assert_eq!(context.queue_wait_millis(), None);
        assert!(!context.crossed_threads());
        assert_eq!(context.propagation, PropagationStatus::NotObserved);
    }

    #[test]
    fn queue_wait_is_measured_from_the_two_observations() {
        let mut context = submitted();
        context.observe_execution(thread(9), 1_430, None);
        assert_eq!(context.queue_wait_millis(), Some(430));
        assert!(context.crossed_threads());
        assert_eq!(
            context.propagation,
            PropagationStatus::Broken,
            "换了线程且没带上下文 = 链路断了，不是没观测"
        );
    }

    #[test]
    fn same_thread_execution_is_not_reported_as_a_carried_link() {
        // 反证：direct executor 在同一线程跑完，「线程没换」不等于「上下文跟上了」。
        let mut context = submitted();
        context.observe_execution(thread(1), 1_010, None);
        assert!(!context.crossed_threads());
        assert_eq!(context.propagation, PropagationStatus::NotObserved);
        assert_eq!(
            context.correlation_quality(),
            CorrelationQuality::Unavailable,
            "没有任何上下文证据时不得宣称关联成功"
        );
    }

    #[test]
    fn time_overlap_alone_never_becomes_direct() {
        // §12.5 末句的直接落码：只有时间重叠 ⇒ 最高只能到 INFERRED。
        let quality = correlate(&CorrelationEvidence {
            route: CorrelationRoute::ReadPropagatedContext,
            shares_trace_id: false,
            shares_span_id: false,
            time_overlap_only: true,
        });
        assert_eq!(quality, CorrelationQuality::Inferred);
        assert!(!quality.is_assertable(), "推断档不得当事实呈现");
    }

    #[test]
    fn a_claimed_context_without_any_identity_is_unavailable_not_direct() {
        // 反证：声称「读到了已传播上下文」却拿不出 trace/span 身份 ⇒ UNAVAILABLE。
        // 这一条挡的是「上下文对象存在」被误写成「关联成功」。
        let quality = correlate(&CorrelationEvidence {
            route: CorrelationRoute::ReadPropagatedContext,
            shares_trace_id: false,
            shares_span_id: false,
            time_overlap_only: false,
        });
        assert_eq!(quality, CorrelationQuality::Unavailable);
    }

    #[test]
    fn route_priority_decides_the_quality_when_both_contexts_have_ids() {
        let high = trace("trace-1", CorrelationRoute::ReadPropagatedContext);
        let low = trace("trace-1", CorrelationRoute::FrameworkAdapter);
        assert_eq!(
            correlate(&CorrelationEvidence::between(&high, &low, false)),
            CorrelationQuality::Direct,
            "§12.3 取优先级最高的可用路径"
        );
        assert_eq!(
            correlate(&CorrelationEvidence::between(&low, &low.clone(), false)),
            CorrelationQuality::Propagated
        );
        assert_eq!(
            CorrelationRoute::VerifiableContextRelation
                .preferred(CorrelationRoute::ExplicitTransfer),
            CorrelationRoute::ExplicitTransfer
        );
    }

    #[test]
    fn a_framework_adapter_link_is_propagated_not_direct() {
        // §24 把框架深度关联推到后续版本，本层必须把它落在 PROPAGATED 而不是 DIRECT。
        let mut context = submitted();
        context.observe_execution(
            thread(3),
            1_100,
            Some(trace("trace-9", CorrelationRoute::FrameworkAdapter)),
        );
        assert_eq!(context.propagation, PropagationStatus::Adapted);
        assert_eq!(
            context.correlation_quality(),
            CorrelationQuality::Propagated
        );
        assert!(context.correlation_quality().is_assertable());
    }

    #[test]
    fn a_broken_link_degrades_to_inferred_instead_of_disappearing() {
        // 链路断了仍要留下 INFERRED 与披露位，不能让这条关联记录静默消失（§21.4）。
        let mut context = submitted();
        context.observe_execution(thread(4), 1_050, None);
        assert_eq!(context.correlation_quality(), CorrelationQuality::Inferred);
        assert_eq!(
            context.correlation_quality().rank(),
            CorrelationQuality::Inferred.rank()
        );
    }

    #[test]
    fn a_framework_adapter_propagation_survives_an_empty_observed_trace() {
        // `Adapted` 只在「上下文由框架补齐」时给出：观测到空上下文必须是 OBSERVED_EMPTY，
        // 且质量仍是 INFERRED —— 补齐失败不能被写成补齐成功。
        let mut context = submitted();
        let mut empty = trace("trace-x", CorrelationRoute::FrameworkAdapter);
        empty.trace_id_raw = None;
        empty.span_id_raw = None;
        context.observe_execution(thread(5), 1_080, Some(empty));
        assert_eq!(context.propagation, PropagationStatus::ObservedEmpty);
        assert_eq!(context.correlation_quality(), CorrelationQuality::Inferred);
        assert!(!context.propagation.is_link_established());
    }

    #[test]
    fn deep_correlation_scenarios_are_flagged_as_pending_by_spec_scope() {
        // §24：四类场景 V1.0 只做「基础上下文」，报告里必须能被区分出来。
        let pending = [
            AsyncScenario::CompletableFuture,
            AsyncScenario::ForkJoinPool,
            AsyncScenario::VirtualThread,
            AsyncScenario::ReactivePipeline,
        ];
        for scenario in pending {
            assert!(
                scenario.is_deep_correlation_pending(),
                "{scenario:?} 属于 V1.1/V1.2 范围"
            );
        }
        assert!(!AsyncScenario::Executor.is_deep_correlation_pending());
        assert!(!AsyncScenario::CustomScheduler.is_deep_correlation_pending());
    }

    #[test]
    fn context_id_zero_means_no_context() {
        assert!(!AsyncContextId(0).is_valid());
        assert!(AsyncContextId(1).is_valid());
        assert_eq!(AsyncContextId(42).to_string(), "async-42");
    }

    #[test]
    fn trace_identity_is_compared_normalized_but_keeps_the_raw_text() {
        // §12.2 与 JPA-02-008 §4.2：判等用归一化值，落盘仍留原文。
        let left = TraceContext {
            trace_id_raw: Some("  TRACE-ABC ".to_string()),
            span_id_raw: None,
            parent_span_id_raw: None,
            trace_parent: None,
            route: CorrelationRoute::VerifiableContextRelation,
        };
        let right = trace("trace-abc", CorrelationRoute::VerifiableContextRelation);
        assert!(left.shares_trace(&right), "大小写与空白不得阻断身份判等");
        assert_eq!(
            left.trace_id_raw.as_deref(),
            Some("  TRACE-ABC "),
            "原文不得被归一化覆盖"
        );
        assert_eq!(
            correlate(&CorrelationEvidence::between(&left, &right, false)),
            CorrelationQuality::Correlated
        );
    }

    #[test]
    fn serde_round_trip_keeps_the_spec_tags() {
        for quality in CorrelationQuality::ALL {
            let json = serde_json::to_string(&quality).expect("序列化");
            let back: CorrelationQuality = serde_json::from_str(&json).expect("反序列化");
            assert_eq!(back, quality, "{json} 往返");
        }
        let forward: CorrelationQuality =
            serde_json::from_str("\"CORRELATED_BY_MAGIC\"").expect("向前兼容");
        assert_eq!(forward, CorrelationQuality::Unreadable);
        let scenario: AsyncScenario =
            serde_json::from_str("\"VIRTUAL_THREAD\"").expect("§11.2 标签可读回");
        assert_eq!(scenario, AsyncScenario::VirtualThread);
        let status: PropagationStatus =
            serde_json::from_str("\"CARRIED\"").expect("§11.3 标签可读回");
        assert_eq!(status, PropagationStatus::Carried);
    }

    #[test]
    fn quality_tags_round_trip_through_parse() {
        for quality in CorrelationQuality::ALL {
            assert_eq!(CorrelationQuality::parse(quality.label()), quality);
        }
        assert_eq!(
            CorrelationQuality::SPEC_TAGS.len(),
            5,
            "§12.5 给了五档，一档都不能少"
        );
        assert!(!CorrelationQuality::Unreadable.is_assertable());
        assert_eq!(CorrelationQuality::Unreadable.rank(), 0);
    }
}
