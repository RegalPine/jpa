//! `event::invocation` —— Invocation 身份、线程级调用栈与耗时闭合
//! （`JPA-05-002 §19.1` 的 `event/invocation.rs`，正文依据 §8.3~§8.6、§9、§10.1~§10.2、§18.2）。
//!
//! # 本文件是 §19.3 第四个 trait 的落地实现
//!
//! [`InvocationBuilder`] 实现 [`MethodEventProcessor`]：把一批 [`MethodEvent`] 折叠成
//! 可交给 JPA-04-008 的 [`Invocation`] 台账。之所以需要内部可变状态，是 §19.3 把
//! `process` 定成了 `&self`——而线程级调用栈（§10.1）本质上是跨批次累积的，
//! 用 `&mut self` 反而会让 trait 签名偏离原文。
//!
//! # 三条不可让的判定
//!
//! 1. **退出事件找不到进入事件时拒收**（不是凭空补一条已完成的调用）：凭空补就是
//!    §8.6 明禁的「将缺失退出事件视为方法正常完成」的反向版本；
//! 2. **乱序退出时，被跨过的那些帧一律打 `INCOMPLETE_INVOCATION`**：它们确实没闭合；
//! 3. **递归层级只增不合**（§8.5）：同一方法在同一线程的嵌套次数直接来自栈深
//!    （[`align_recursion`]），因此不存在「按方法名合并」的代码路径。

use std::collections::HashMap;
use std::sync::Mutex;

use jpa_domain::method::MethodIdentity;
use serde::{Deserialize, Serialize};

use crate::async_context::TraceContext;
use crate::event::method_event::{
    CompletenessTag, CompletionStatus, DataQuality, EventProcessResult, EventSequence,
    EventTimestamp, MeasuredDuration, MethodEvent, MethodEventProcessor, MethodEventType,
    ThreadIdentity,
};
use crate::TraceError;
use jpa_kernel::{ErrorKind, ExitCode, JpaError};

/// 调用标识（§8.3）。
///
/// 由本层在重建时分配并保证批次内唯一，0 保留给「无调用」。之所以不用 UUID：
/// agent 的定长记录里没有 id 槽位（见 `planning::budget::EVENT_RECORD_BYTES`），
/// 一个 UUID 会让每条事件多占 16 字节却换不来任何可核对的信息。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct InvocationId(pub u64);

impl InvocationId {
    /// 是否为可用标识。
    #[must_use]
    pub const fn is_valid(self) -> bool {
        self.0 != 0
    }
}

impl std::fmt::Display for InvocationId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "inv-{}", self.0)
    }
}

/// 栈上的一帧（§10.2 `Invocation Stack` 的元素）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadFrame {
    /// 本次调用的标识
    pub invocation_id: InvocationId,
    /// 被调方法
    pub method: MethodIdentity,
    /// 进入时刻
    pub entered_at: EventTimestamp,
    /// 递归层级（同方法在本线程的第几层，1 起）
    pub recursion_depth: u32,
}

/// §10.2 的 `ThreadInvocationContext`（四字段逐字）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadInvocationContext {
    /// 1. Thread Identity
    pub thread: ThreadIdentity,
    /// 2. Invocation Stack
    pub stack: Vec<ThreadFrame>,
    /// 3. Current Trace Context
    pub current_trace: Option<TraceContext>,
    /// 4. Current Task Context（异步任务上下文标识，见 `async_context`）
    pub current_task: Option<String>,
}

impl ThreadInvocationContext {
    /// 新建空栈上下文。
    #[must_use]
    pub fn new(thread: ThreadIdentity) -> Self {
        Self {
            thread,
            stack: Vec::new(),
            current_trace: None,
            current_task: None,
        }
    }

    /// 当前栈深。
    #[must_use]
    pub fn depth(&self) -> usize {
        self.stack.len()
    }

    /// 栈顶（即当前的父调用）。
    #[must_use]
    pub fn parent(&self) -> Option<InvocationId> {
        self.stack.last().map(|frame| frame.invocation_id)
    }

    /// 该方法在本线程已嵌套了几层（§8.5 的递归层级来源）。
    #[must_use]
    pub fn recursion_depth_for(&self, method: &MethodIdentity) -> u32 {
        align_recursion(&self.stack, method)
    }
}

/// §8.5 的递归层级：栈上同名同描述符的帧数 + 1。
///
/// 判据用的是**方法身份全等**（含 ClassLoader 与 descriptor），不是类名+方法名——
/// 后者正是 §7.2 明令禁止的身份形态，用它算层数会把两个 ClassLoader 下的同名方法
/// 合并成一条递归链。
#[must_use]
pub fn align_recursion(stack: &[ThreadFrame], method: &MethodIdentity) -> u32 {
    stack
        .iter()
        .filter(|frame| &frame.method == method)
        .count()
        .saturating_add(1) as u32
}

/// §18.2 的 Invocation（11 字段逐字 + 两个规范另有要求但 §18.2 未列的字段）。
///
/// 多出的两项各有出处，不是顺手加的：
///
/// - `recursion_depth` —— §8.5「必须保留递归层级」，11 字段里没有任何位置能放它；
/// - `self_duration_millis` —— §9.5 明确要求 Total 与 Self 两个指标，且规定
///   「只有在调用关系完整且时间测量可靠时，Self Duration 才能作为有效指标」，
///   故本类型同时提供 [`Invocation::self_duration_is_valid`] 作为那道闸门。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invocation {
    /// 1. Invocation ID
    pub invocation_id: InvocationId,
    /// 2. Method Identity
    pub method: MethodIdentity,
    /// 3. Parent Invocation ID
    pub parent_invocation_id: Option<InvocationId>,
    /// 4. Thread Identity
    pub thread: ThreadIdentity,
    /// 5. Trace ID
    pub trace_id: Option<String>,
    /// 6. Span ID
    pub span_id: Option<String>,
    /// 7. Start Timestamp
    pub start: EventTimestamp,
    /// 8. End Timestamp（`None` = 尚未闭合）
    pub end: Option<EventTimestamp>,
    /// 9. Duration（§9.3；时钟不可用时为 `None`，不为 0）
    pub duration: Option<MeasuredDuration>,
    /// 10. Completion Status
    pub completion: CompletionStatus,
    /// 11. Completeness（`None` + `closed = false` 表示「还没判」）
    pub completeness: Option<CompletenessTag>,
    /// §8.5 递归层级
    pub recursion_depth: u32,
    /// §9.5 Self Duration
    pub self_duration_millis: Option<i64>,
    /// 是否已闭合（有结束观测或被显式判为不完整）
    pub closed: bool,
    /// 子调用是否全部闭合（§9.5 的「调用关系完整」判据）
    pub children_complete: bool,
}

impl Invocation {
    /// 由一次进入事件开出一条调用记录（初值：未闭合、无耗时）。
    #[must_use]
    pub fn opened(event: &MethodEvent, recursion_depth: u32) -> Self {
        Self {
            invocation_id: event.invocation_id,
            method: event.method.clone(),
            parent_invocation_id: event.parent_invocation_id,
            thread: event.thread.clone(),
            trace_id: event
                .trace
                .as_ref()
                .and_then(|trace| trace.trace_id_raw.clone()),
            span_id: event
                .trace
                .as_ref()
                .and_then(|trace| trace.span_id_raw.clone()),
            start: event.timestamp,
            end: None,
            duration: None,
            completion: CompletionStatus::Pending,
            completeness: None,
            recursion_depth,
            self_duration_millis: None,
            closed: false,
            children_complete: false,
        }
    }

    /// 用一次结束观测闭合：耗时按 §9.3 由单调时刻相减得到。
    ///
    /// 时钟不可用时打 `UNKNOWN_COMPLETION` 而不是留下一个没有耗时的闭合记录——
    /// 「结束了但测不出多久」与「结束了且测得 0 毫秒」在性能结论上是两回事。
    pub fn close(&mut self, event: &MethodEvent, threw: bool) {
        self.end = Some(event.timestamp);
        self.completion = if threw {
            CompletionStatus::Threw
        } else {
            CompletionStatus::Returned
        };
        self.duration = MeasuredDuration::from_monotonic(self.start, event.timestamp);
        if self.duration.is_none() {
            self.completeness = Some(CompletenessTag::UnknownCompletion);
        }
        if let Some(duration) = event.duration {
            // agent 侧已给出耗时时以实测值覆盖，但语义与估计位一并带过来。
            if self.duration.is_none() || duration.millis > self.duration.map_or(0, |v| v.millis) {
                self.duration = Some(duration);
            }
        }
        self.closed = true;
    }

    /// 显式判为不完整（线程终止、缓冲丢弃、任务取消等）。
    pub fn mark_incomplete(&mut self, tag: CompletenessTag) {
        self.completeness = Some(tag);
        self.completion = CompletionStatus::Pending;
        self.closed = true;
    }

    /// 是否可作为事实参与统计（§21.4 末句）。
    #[must_use]
    pub fn is_assertable(&self) -> bool {
        self.closed
            && self.completeness.is_none()
            && self.duration.is_some()
            && self
                .duration
                .is_some_and(|value| value.source.may_measure_duration() && !value.estimated)
    }

    /// §9.5 的 Self Duration 有效性闸门：关系完整 + 总耗时可靠 + 子调用耗时可扣减。
    #[must_use]
    pub fn self_duration_is_valid(&self) -> bool {
        self.is_assertable() && self.children_complete && self.self_duration_millis.is_some()
    }

    /// 完整性标签对应的数据质量位（交给下游时不用重新拼）。
    #[must_use]
    pub fn quality(&self) -> DataQuality {
        let base = DataQuality::complete();
        match self.completeness {
            Some(tag) => base.with_completeness(tag),
            None if !self.closed => DataQuality::unassessed(),
            None => base,
        }
    }
}

/// 把栈上尚未闭合的帧全部判为不完整（§8.6 的批量落点）。
///
/// 返回被补标的调用数。就地弹出栈帧，因此调用方拿到的计数与栈的收敛是一致的——
/// 如果只打标记不弹栈，第二批事件会继续往这些帧上挂父子关系。
pub fn close_dangling(
    context: &mut ThreadInvocationContext,
    tag: CompletenessTag,
    ledger: &mut HashMap<InvocationId, Invocation>,
    closed: &mut Vec<Invocation>,
) -> usize {
    let mut count = 0;
    for frame in context.stack.drain(..) {
        if let Some(invocation) = ledger.get_mut(&frame.invocation_id) {
            if !invocation.closed {
                invocation.mark_incomplete(tag);
                count += 1;
                closed.push(invocation.clone());
            }
        }
    }
    count
}

/// 台账快照（供 §18.1 的 ProbeArtifact 与 §20.4 的事件查询复用）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InvocationLedgerSnapshot {
    /// 全部调用记录（含未闭合）
    pub invocations: Vec<Invocation>,
    /// 已闭合数
    pub closed: usize,
    /// 不完整数
    pub incomplete: usize,
    /// 仍在线程栈上的帧数
    pub open: usize,
    /// 各线程当前栈深
    pub thread_depths: Vec<(ThreadIdentity, usize)>,
}

/// 跨批次累积的调用栈重建器（实现 §19.3 的 `MethodEventProcessor`）。
#[derive(Debug, Default)]
pub struct InvocationBuilder {
    state: Mutex<BuilderState>,
    sequence: EventSequence,
}

#[derive(Debug, Default)]
struct BuilderState {
    contexts: HashMap<ThreadIdentity, ThreadInvocationContext>,
    invocations: HashMap<InvocationId, Invocation>,
    closed: Vec<Invocation>,
    rejected: usize,
    reasons: Vec<String>,
}

impl InvocationBuilder {
    /// 新建空重建器。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// §13.6 `Event Sequence`：本重建器发出的下一个序号（供 `ingestion` 复用同一源）。
    #[must_use]
    pub fn next_sequence(&self) -> u64 {
        self.sequence.next()
    }

    /// 已开出的调用总数（含未闭合）。
    #[must_use]
    pub fn opened(&self) -> usize {
        self.state.lock().expect("重建器锁中毒").invocations.len()
    }

    /// 快照（§20.4 的 `/invocations` 数据源）。
    #[must_use]
    pub fn snapshot(&self) -> InvocationLedgerSnapshot {
        let state = self.state.lock().expect("重建器锁中毒");
        let mut invocations: Vec<Invocation> = state.invocations.values().cloned().collect();
        invocations.sort_by_key(|invocation| invocation.invocation_id);
        let closed = invocations
            .iter()
            .filter(|invocation| invocation.closed)
            .count();
        let incomplete = invocations
            .iter()
            .filter(|invocation| invocation.completeness.is_some())
            .count();
        let mut thread_depths: Vec<(ThreadIdentity, usize)> = state
            .contexts
            .values()
            .map(|context| (context.thread.clone(), context.depth()))
            .collect();
        thread_depths.sort_by_key(|(thread, _)| thread.os_thread_id);
        InvocationLedgerSnapshot {
            open: thread_depths.iter().map(|(_, depth)| depth).sum(),
            invocations,
            closed,
            incomplete,
            thread_depths,
        }
    }

    /// 已闭合调用的完整台账（按调用号排序）。
    #[must_use]
    pub fn closed_invocations(&self) -> Vec<Invocation> {
        let state = self.state.lock().expect("重建器锁中毒");
        let mut ledger = state.closed.clone();
        ledger.sort_by_key(|invocation| invocation.invocation_id);
        ledger
    }

    /// 累计拒收条数（§13.6 的可靠性指标之一）。
    #[must_use]
    pub fn rejected_count(&self) -> usize {
        self.state.lock().expect("重建器锁中毒").rejected
    }

    /// 累计拒收原因（必须可回查，不得只留计数）。
    #[must_use]
    pub fn rejections(&self) -> Vec<String> {
        self.state.lock().expect("重建器锁中毒").reasons.clone()
    }

    /// 线程终止：该线程栈上的未闭合调用全部打 `THREAD_TERMINATED`（§8.6 第二个词）。
    pub fn on_thread_terminated(&self, thread: &ThreadIdentity) -> usize {
        // 先穿一次 `DerefMut` 拿到内部结构的可变引用：直接写 `state.contexts` +
        // `state.invocations` 会被借检看作对同一个 guard 的两次可变借位。
        let state = &mut *self.state.lock().expect("重建器锁中毒");
        let Some(context) = state.contexts.get_mut(thread) else {
            return 0;
        };
        let ledger = &mut state.invocations;
        let closed = &mut state.closed;
        close_dangling(context, CompletenessTag::ThreadTerminated, ledger, closed)
    }

    /// 会话收尾：把所有线程栈上仍未闭合的调用按给定标签判掉（任务取消/缓冲丢弃）。
    ///
    /// 这里的参数类型只能是 `Result`：标签为 `Unlabelled`（读不回）时必须拒收，
    /// 否则「不知道什么原因」会被写成 §8.6 的某个正式原因，事后无法回溯。
    pub fn finish(&self, tag: CompletenessTag) -> Result<usize, TraceError> {
        if tag == CompletenessTag::Unlabelled {
            return Err(JpaError::with_kind(
                ErrorKind::InvalidInput,
                "收尾标签读不回，不得当成 §8.6 的正式原因",
            )
            .with_exit_code(ExitCode::UsageError)
            .with_module("jpa-diagnostics"));
        }
        let state = &mut *self.state.lock().expect("重建器锁中毒");
        let mut total = 0;
        for context in state.contexts.values_mut() {
            let ledger = &mut state.invocations;
            let closed = &mut state.closed;
            total += close_dangling(context, tag, ledger, closed);
        }
        Ok(total)
    }

    /// 记录一次拒收（原因必须留文本，§13.6 的可回查要求）。
    fn reject(state: &mut BuilderState, reason: impl Into<String>) {
        state.rejected += 1;
        state.reasons.push(reason.into());
    }
}

impl MethodEventProcessor for InvocationBuilder {
    fn process(&self, events: &[MethodEvent]) -> Result<EventProcessResult, TraceError> {
        let state = &mut *self.state.lock().expect("重建器锁中毒");
        let mut result = EventProcessResult::default();
        let rejected_before = state.rejected;
        let reasons_before = state.reasons.len();
        for event in events {
            if !event.method.is_admissible() {
                // §7.2：身份不完整的事件不得进入台账（宁可少一条，也不留一条假身份）。
                Self::reject(
                    state,
                    format!(
                        "方法身份不可采信：{}",
                        event.method.class_identity.internal_name
                    ),
                );
                continue;
            }
            if !event.invocation_id.is_valid() {
                Self::reject(state, "调用标识无效（§8.3 要求每次调用独立且非零）");
                continue;
            }
            match event.event_type {
                MethodEventType::MethodEnter => {
                    if state.invocations.contains_key(&event.invocation_id) {
                        // §8.3 的「独立」在此处是可判定的：同 id 两次进入就是重号。
                        Self::reject(state, format!("调用标识 {} 重复出现", event.invocation_id));
                        continue;
                    }
                    let context = state
                        .contexts
                        .entry(event.thread.clone())
                        .or_insert_with(|| ThreadInvocationContext::new(event.thread.clone()));
                    let depth = context.recursion_depth_for(&event.method);
                    let invocation = Invocation::opened(event, depth);
                    context.stack.push(ThreadFrame {
                        invocation_id: event.invocation_id,
                        method: event.method.clone(),
                        entered_at: event.timestamp,
                        recursion_depth: depth,
                    });
                    if let Some(trace) = &event.trace {
                        context.current_trace = Some(trace.clone());
                    }
                    state.invocations.insert(event.invocation_id, invocation);
                    result.accepted += 1;
                    result.invocations_opened += 1;
                }
                MethodEventType::MethodExit | MethodEventType::MethodException => {
                    let threw = event.event_type == MethodEventType::MethodException;
                    let Some(invocation) = state.invocations.get_mut(&event.invocation_id) else {
                        // 找不到进入事件：绝不凭空补一条已完成的调用（§8.6 末句的反向）。
                        Self::reject(
                            state,
                            format!(
                                "结束事件 {} 没有对应的进入事件，不得视为正常完成",
                                event.invocation_id
                            ),
                        );
                        continue;
                    };
                    if invocation.closed {
                        let reason =
                            format!("调用 {} 已闭合，拒收第二次结束观测", event.invocation_id);
                        Self::reject(state, reason);
                        continue;
                    }
                    invocation.close(event, threw);
                    if event.duration.is_none() && invocation.duration.is_none() {
                        result.incomplete += 1;
                    }
                    result.closed_or_skipped(invocation.completeness);
                    state.closed.push(invocation.clone());
                    // 弹栈：被跨过的帧（乱序退出）逐条判为不完整。
                    let crossed = Self::pop_to(state, event.invocation_id);
                    if let Some(parent) = event.parent_invocation_id {
                        refresh_parent_completeness(state, parent);
                    }
                    result.incomplete += crossed;
                    result.relations_built += usize::from(event.parent_invocation_id.is_some());
                    result.accepted += 1;
                }
                MethodEventType::MethodDuration
                | MethodEventType::MethodCall
                | MethodEventType::MethodContextLink => {
                    // 派生事件不改变栈；它们本身就是本层产出的结论，收下游送回来的副本时
                    // 只计数、不再重建父子关系（§18.4 的去向是 JPA-04-008，不是这里）。
                    if event.parent_invocation_id.is_some()
                        && event.event_type == MethodEventType::MethodCall
                    {
                        result.relations_built += 1;
                    }
                    result.accepted += 1;
                }
                MethodEventType::Unrecognized => {
                    Self::reject(state, "事件类型读不回，不得按任一正式类别处理（§8.2）");
                }
            }
        }
        // 拒收台账必须回填到返回值：只往内部计数器里累加、批次结果永远报 0，
        // §13.6 的丢弃可发现性就成了假话。
        result.rejected = state.rejected - rejected_before;
        result.rejection_reasons = state.reasons[reasons_before..].to_vec();
        Ok(result)
    }
}

impl InvocationBuilder {
    /// 弹出到指定调用为止，返回被跨过（即未闭合而被判掉）的帧数。
    fn pop_to(state: &mut BuilderState, target: InvocationId) -> usize {
        let mut crossed = 0;
        let thread = state
            .invocations
            .get(&target)
            .map(|invocation| invocation.thread.clone());
        let Some(thread) = thread else {
            return 0;
        };
        let Some(context) = state.contexts.get_mut(&thread) else {
            return 0;
        };
        while let Some(frame) = context.stack.last().cloned() {
            context.stack.pop();
            if frame.invocation_id == target {
                break;
            }
            if let Some(invocation) = state.invocations.get_mut(&frame.invocation_id) {
                if !invocation.closed {
                    invocation.mark_incomplete(CompletenessTag::IncompleteInvocation);
                    crossed += 1;
                    state.closed.push(invocation.clone());
                }
            }
        }
        // 父调用的 Self Duration 是否可用，取决于它的**全部**子调用是否都已闭合
        // （§9.5「只有在调用关系完整且时间测量可靠时」的机器可判形式）。
        refresh_parent_completeness(state, target);
        crossed
    }
}

/// 重算某个调用的「子调用是否全部闭合」。
///
/// 判据只有一条：台账里所有以它为父的调用都已闭合。没有任何子调用时**保持
/// `false`**——「没有子调用」不等于「子调用完整」，前者对本方法而言无意义，
/// 把它当成 `true` 会让叶子方法的 Self Duration 凭空成立。
fn refresh_parent_completeness(state: &mut BuilderState, parent: InvocationId) {
    let children_complete = {
        let mut saw_child = false;
        let mut all_closed = true;
        for invocation in state.invocations.values() {
            if invocation.parent_invocation_id == Some(parent) {
                saw_child = true;
                all_closed &= invocation.closed;
            }
        }
        saw_child && all_closed
    };
    if let Some(invocation) = state.invocations.get_mut(&parent) {
        invocation.children_complete = children_complete;
    }
    let ancestors: Vec<Option<InvocationId>> = state
        .invocations
        .get(&parent)
        .map(|invocation| vec![invocation.parent_invocation_id])
        .unwrap_or_default();
    for ancestor in ancestors.into_iter().flatten() {
        refresh_parent_completeness(state, ancestor);
    }
}

impl EventProcessResult {
    /// 内部记账：闭合时顺带登记不完整标签（保持 `incomplete` 与 §8.6 标签同步）。
    fn closed_or_skipped(&mut self, completeness: Option<CompletenessTag>) {
        self.invocations_closed += 1;
        if completeness.is_some() {
            self.incomplete += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::method_event::{
        ClockSource, DataQuality, MethodEventType, MonotonicMillis, ThreadIdentity,
    };
    use crate::probe::ProbeId;
    use jpa_domain::class::ClassIdentity;
    use jpa_kernel::JvmInstanceId;

    fn instance() -> JvmInstanceId {
        JvmInstanceId::parse("01a241da-44cf-71d8-a355-1ee70e81f7db").expect("固定 UUID")
    }

    fn loader() -> jpa_domain::ids::ClassLoaderId {
        // 固定而非随机：本模块的用例靠 MethodIdentity 全等判父子与递归，
        // 一个每次不同的 loader id 会把同一方法的递归读成两个方法。
        jpa_domain::ids::ClassLoaderId::parse("01a241da-44cf-71d8-a355-1ee70e81f7dc")
            .expect("固定 UUID")
    }

    fn method(name: &str) -> MethodIdentity {
        MethodIdentity {
            class_identity: ClassIdentity {
                jvm_instance_id: instance(),
                class_loader_id: Some(loader()),
                internal_name: "com/example/OrderService".to_string(),
                definition_version: Some(1),
            },
            name: name.to_string(),
            descriptor: Some("(I)V".to_string()),
        }
    }

    fn mono(millis: i64) -> EventTimestamp {
        EventTimestamp {
            mono: MonotonicMillis(millis),
            wall_unix_millis: Some(1_700_000_000_000 + millis),
            clock: ClockSource::Monotonic,
        }
    }

    fn worker(id: u64) -> ThreadIdentity {
        ThreadIdentity::platform(id, Some(format!("pool-{id}")))
    }

    fn enter(invocation: u64, parent: Option<u64>, name: &str, at: i64) -> MethodEvent {
        MethodEvent::new(
            MethodEventType::MethodEnter,
            ProbeId::new("p1"),
            instance(),
            method(name),
            InvocationId(invocation),
            parent.map(InvocationId),
            worker(1),
            mono(at),
            CompletionStatus::Pending,
            DataQuality::unassessed(),
        )
    }

    fn exit(invocation: u64, parent: Option<u64>, name: &str, at: i64) -> MethodEvent {
        let mut event = MethodEvent::new(
            MethodEventType::MethodExit,
            ProbeId::new("p1"),
            instance(),
            method(name),
            InvocationId(invocation),
            parent.map(InvocationId),
            worker(1),
            mono(at),
            CompletionStatus::Returned,
            DataQuality::complete(),
        );
        event.duration = MeasuredDuration::from_monotonic(mono(at - 5), mono(at));
        event
    }

    #[test]
    fn nested_calls_get_a_parent_from_the_thread_stack() {
        // §8.4 的 A→B→C 例：父关系来自线程栈而不是方法名。
        let builder = InvocationBuilder::new();
        let batch = vec![
            enter(1, None, "A", 100),
            enter(2, Some(1), "B", 110),
            enter(3, Some(2), "C", 120),
        ];
        let result = builder.process(&batch).expect("处理成功");
        assert_eq!(result.invocations_opened, 3);
        let snapshot = builder.snapshot();
        let third = snapshot
            .invocations
            .iter()
            .find(|invocation| invocation.invocation_id == InvocationId(3))
            .expect("调用 3");
        assert_eq!(third.parent_invocation_id, Some(InvocationId(2)));
        assert_eq!(snapshot.thread_depths[0].1, 3, "栈深即调用层级");
    }

    #[test]
    fn recursion_keeps_its_levels_and_is_not_merged() {
        // §8.5：同一方法递归三次必须留下 1/2/3 三层。
        let builder = InvocationBuilder::new();
        let batch = vec![
            enter(1, None, "fib", 100),
            enter(2, Some(1), "fib", 110),
            enter(3, Some(2), "fib", 120),
        ];
        builder.process(&batch).expect("处理成功");
        let snapshot = builder.snapshot();
        let depths: Vec<u32> = snapshot
            .invocations
            .iter()
            .map(|invocation| invocation.recursion_depth)
            .collect();
        assert_eq!(depths, vec![1, 2, 3], "递归层级不得合并");
    }

    #[test]
    fn recursion_depth_comes_from_the_stack_not_from_a_counter() {
        // §10.2 `Invocation Stack` 是层级的唯一来源；同方法不同 descriptor 不共栈。
        let stack = vec![
            ThreadFrame {
                invocation_id: InvocationId(1),
                method: method("run"),
                entered_at: mono(1),
                recursion_depth: 1,
            },
            ThreadFrame {
                invocation_id: InvocationId(2),
                method: method("other"),
                entered_at: mono(2),
                recursion_depth: 1,
            },
            ThreadFrame {
                invocation_id: InvocationId(3),
                method: method("run"),
                entered_at: mono(3),
                recursion_depth: 2,
            },
        ];
        assert_eq!(align_recursion(&stack, &method("run")), 3);
        assert_eq!(align_recursion(&stack, &method("other")), 2);
        assert_eq!(align_recursion(&stack, &method("never_called")), 1);
    }

    #[test]
    fn an_exit_without_an_enter_is_rejected_not_invented() {
        // §8.6 末句的反向落码：缺进入事件时不得凭空造一条正常完成的调用。
        let builder = InvocationBuilder::new();
        let result = builder
            .process(&[exit(9, None, "ghost", 500)])
            .expect("处理成功");
        assert_eq!(result.accepted, 0);
        assert_eq!(result.rejected, 1);
        assert_eq!(result.invocations_closed, 0);
        assert!(result
            .rejection_reasons
            .iter()
            .any(|reason| reason.contains("没有对应的进入事件")));
        assert!(
            builder.snapshot().invocations.is_empty(),
            "台账里不得出现补出来的调用"
        );
    }

    #[test]
    fn a_duplicate_invocation_id_is_rejected() {
        // §8.3 的「独立」在重号时必须可判定，否则两次调用会被合成一次。
        let builder = InvocationBuilder::new();
        let result = builder
            .process(&[enter(1, None, "A", 100), enter(1, None, "A", 200)])
            .expect("处理成功");
        assert_eq!(result.invocations_opened, 1);
        assert_eq!(result.rejected, 1);
        assert_eq!(builder.opened(), 1);
    }

    #[test]
    fn closing_a_nested_call_measures_the_duration() {
        // §9.3：Duration = EndMonotonic − StartMonotonic。
        let builder = InvocationBuilder::new();
        builder
            .process(&[enter(1, None, "A", 100), exit(1, None, "A", 260)])
            .expect("处理成功");
        let snapshot = builder.snapshot();
        let invocation = &snapshot.invocations[0];
        assert_eq!(invocation.duration.map(|value| value.millis), Some(160));
        assert_eq!(invocation.completion, CompletionStatus::Returned);
        assert!(invocation.is_assertable());
        assert_eq!(snapshot.closed, 1);
        assert_eq!(snapshot.open, 0, "闭合后栈必须清空");
    }

    #[test]
    fn an_out_of_order_exit_leaves_the_crossed_frame_incomplete() {
        // A 里调 B，B 没退出就收到 A 的退出：B 必须被标 INCOMPLETE_INVOCATION。
        let builder = InvocationBuilder::new();
        let result = builder
            .process(&[
                enter(1, None, "A", 100),
                enter(2, Some(1), "B", 110),
                exit(1, None, "A", 300),
            ])
            .expect("处理成功");
        assert_eq!(result.incomplete, 1);
        let snapshot = builder.snapshot();
        let second = snapshot
            .invocations
            .iter()
            .find(|invocation| invocation.invocation_id == InvocationId(2))
            .expect("调用 2");
        assert_eq!(
            second.completeness,
            Some(CompletenessTag::IncompleteInvocation)
        );
        assert!(!second.is_assertable());
        assert_eq!(snapshot.incomplete, 1);
    }

    #[test]
    fn an_exit_whose_clock_is_unmeasurable_is_marked_unknown_completion() {
        // §9.2 + §8.6：只有墙上时钟时不得给出一条「完成了但耗时未知」的无标记记录。
        let builder = InvocationBuilder::new();
        let mut enter_event = enter(1, None, "A", 100);
        enter_event.timestamp = EventTimestamp::wall_clock_only(1_700_000_000_000);
        let mut exit_event = exit(1, None, "A", 200);
        exit_event.timestamp = EventTimestamp::wall_clock_only(1_700_000_000_100);
        exit_event.duration = None;
        builder
            .process(&[enter_event, exit_event])
            .expect("处理成功");
        let snapshot = builder.snapshot();
        let invocation = &snapshot.invocations[0];
        assert_eq!(
            invocation.completeness,
            Some(CompletenessTag::UnknownCompletion),
            "测不出耗时必须留标签"
        );
        assert_eq!(invocation.duration, None, "不得凭空得到 100 毫秒");
        assert!(!invocation.is_assertable());
    }

    #[test]
    fn a_second_exit_for_the_same_call_is_rejected() {
        // 重复结束观测会把耗时改写，必须拒收而不是后到覆盖先到。
        let builder = InvocationBuilder::new();
        let result = builder
            .process(&[
                enter(1, None, "A", 100),
                exit(1, None, "A", 200),
                exit(1, None, "A", 900),
            ])
            .expect("处理成功");
        assert_eq!(result.rejected, 1);
        let snapshot = builder.snapshot();
        assert_eq!(
            snapshot.invocations[0].duration.map(|value| value.millis),
            Some(100),
            "耗时以第一次闭合为准"
        );
    }

    #[test]
    fn thread_termination_tags_the_open_frames() {
        // §8.6 第二个词：THREAD_TERMINATED。
        let builder = InvocationBuilder::new();
        builder
            .process(&[enter(1, None, "A", 100), enter(2, Some(1), "B", 110)])
            .expect("处理成功");
        let closed = builder.on_thread_terminated(&worker(1));
        assert_eq!(closed, 2);
        let snapshot = builder.snapshot();
        assert!(snapshot
            .invocations
            .iter()
            .all(|invocation| invocation.completeness == Some(CompletenessTag::ThreadTerminated)));
        assert_eq!(snapshot.open, 0, "判掉之后栈不再持有帧");
    }

    #[test]
    fn finishing_with_an_unreadable_tag_is_refused() {
        // 反证：「不知道什么原因」不得被写成 §8.6 的某个正式原因。
        let builder = InvocationBuilder::new();
        let error = builder
            .finish(CompletenessTag::Unlabelled)
            .expect_err("兜底标签必须被拒");
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert_eq!(builder.opened(), 0);
    }

    #[test]
    fn finishing_tags_every_open_call() {
        let builder = InvocationBuilder::new();
        builder
            .process(&[enter(1, None, "A", 100), enter(2, None, "A", 110)])
            .expect("处理成功");
        let cancelled = builder
            .finish(CompletenessTag::TaskCancelled)
            .expect("收尾成功");
        assert_eq!(cancelled, 2);
        assert!(builder
            .snapshot()
            .invocations
            .iter()
            .all(|invocation| invocation.completeness == Some(CompletenessTag::TaskCancelled)));
    }

    #[test]
    fn self_duration_requires_a_complete_child_set() {
        // §9.5 末句：只有在关系完整且测量可靠时 Self Duration 才有效。
        let mut invocation = Invocation::opened(&enter(1, None, "A", 100), 1);
        assert!(!invocation.self_duration_is_valid(), "未闭合时不成立");
        invocation.close(&exit(1, None, "A", 200), false);
        invocation.self_duration_millis = Some(50);
        assert!(
            !invocation.self_duration_is_valid(),
            "子调用未判完整时不成立"
        );
        invocation.children_complete = true;
        assert!(invocation.self_duration_is_valid());
        assert!(invocation.is_assertable());
    }

    #[test]
    fn an_inadmissible_method_identity_never_enters_the_ledger() {
        // §7.2：只有类名 + 方法名（无 descriptor）的身份不可采信。
        let builder = InvocationBuilder::new();
        let mut event = enter(1, None, "A", 100);
        event.method.descriptor = None;
        assert!(event.method.is_class_name_plus_method_name());
        let result = builder.process(&[event]).expect("处理成功");
        assert_eq!(result.rejected, 1);
        assert_eq!(builder.opened(), 0);
        assert!(result
            .rejection_reasons
            .iter()
            .any(|reason| reason.contains("不可采信")));
    }

    #[test]
    fn a_zero_invocation_id_is_rejected() {
        let builder = InvocationBuilder::new();
        let result = builder
            .process(&[enter(0, None, "A", 100)])
            .expect("处理成功");
        assert_eq!(result.rejected, 1);
        assert!(!InvocationId(0).is_valid());
        assert_eq!(InvocationId(3).to_string(), "inv-3");
    }

    #[test]
    fn derived_events_do_not_touch_the_stack() {
        // §18.4：DURATION / CALL / CONTEXT_LINK 是结论不是观测，不能改变调用层级。
        let builder = InvocationBuilder::new();
        let mut link = enter(1, None, "A", 100);
        link.event_type = MethodEventType::MethodCall;
        let result = builder.process(&[link]).expect("处理成功");
        assert_eq!(result.accepted, 1);
        assert_eq!(result.invocations_opened, 0);
        assert_eq!(builder.snapshot().open, 0);
        assert_eq!(builder.opened(), 0);
    }

    #[test]
    fn an_unrecognized_event_type_is_rejected_rather_than_guessed() {
        let builder = InvocationBuilder::new();
        let mut event = enter(1, None, "A", 100);
        event.event_type = MethodEventType::Unrecognized;
        let result = builder.process(&[event]).expect("处理成功");
        assert_eq!(result.rejected, 1);
        assert_eq!(builder.opened(), 0);
    }

    #[test]
    fn the_snapshot_is_ordered_by_invocation_id() {
        // §20.4 的分页查询要求稳定顺序，HashMap 的迭代序会破坏分页。
        let builder = InvocationBuilder::new();
        builder
            .process(&[
                enter(3, None, "A", 100),
                enter(1, None, "B", 110),
                enter(2, None, "C", 120),
            ])
            .expect("处理成功");
        let ids: Vec<u64> = builder
            .snapshot()
            .invocations
            .iter()
            .map(|invocation| invocation.invocation_id.0)
            .collect();
        assert_eq!(ids, vec![1, 2, 3]);
    }

    #[test]
    fn the_quality_view_carries_the_completeness_tag() {
        let mut invocation = Invocation::opened(&enter(1, None, "A", 100), 1);
        assert!(!invocation.quality().assessed, "未闭合 = 没判过");
        invocation.mark_incomplete(CompletenessTag::BufferDropped);
        assert_eq!(
            invocation.quality().completeness,
            Some(CompletenessTag::BufferDropped)
        );
        assert!(!invocation.quality().is_assertable(), "带标签即不可断言");
    }

    #[test]
    fn sequence_numbers_are_shared_with_the_ingestion_side() {
        // §13.6 `Event Sequence`：一个重建器一个序列源，不另起计数器。
        let builder = InvocationBuilder::new();
        assert_eq!(builder.next_sequence(), 1);
        assert_eq!(builder.next_sequence(), 2);
    }
}
