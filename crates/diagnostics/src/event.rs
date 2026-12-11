//! `diagnostics::event` —— 方法事件模型与调用关系重建（`JPA-05-002 §19.1` 的 `event/`）。
//!
//! 三个文件的分工照 §8 / §9 / §10 的章节切分：
//!
//! - [`method_event`] —— §8.1 的 14 字段事件本体、§8.2 六类事件、§8.6 完整性标签，
//!   以及 §19.3 的第四个 trait；
//! - [`invocation`] —— §8.3~§8.5 的 Invocation 身份与父子/递归层级、§9 的时间测量、
//!   §10.1~§10.2 的线程级调用栈；
//! - [`relation`] —— §10.3 的十种调用关系、§10.4 反射、§10.5 代理去重、§10.6 框架过滤。
//!
//! 三者不与 `analysis-method` 争职责：§18.4 明写「方法事件标准化、调用关系分析、
//! 方法调用树、热点分析」归 JPA-04-008，本层只负责**产出可交给它的证据**，
//! 不做热点排序。因此这里没有 percentile / 火焰图之类的代码——那是下游的。

pub mod invocation;
pub mod method_event;
pub mod relation;

pub use invocation::{
    align_recursion, close_dangling, Invocation, InvocationBuilder, InvocationId,
    InvocationLedgerSnapshot, ThreadFrame, ThreadInvocationContext,
};
pub use method_event::{
    ClockSource, CompletenessTag, CompletionStatus, DataQuality, EventProcessResult, EventSequence,
    EventTimestamp, MeasuredDuration, MethodEvent, MethodEventProcessor, MethodEventType,
    MonotonicMillis, ThreadIdentity, TimeSemantic, VirtualThreadIdentity, EVENT_FIELD_COUNT,
};
pub use relation::{
    basis_label, build_relation, is_duplicate_proxy_observation, matches_filter, quality_for,
    AsyncPhase, CallRelation, FilterAction, FilterRule, FilterScope, FrameworkFilter,
    InvocationRelation, ProxyDedupKey, RelationBasis, RelationEvidence, RELATION_TAGS,
};
