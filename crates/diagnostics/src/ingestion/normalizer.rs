//! `ingestion::normalizer` —— 定长记录到 §8.1 事件的重建，与 §13.3/§13.4/§13.5 的策略落点。
//!
//! # 为什么这里必须有一张「方法字典」
//!
//! agent 侧的 64 字节记录（[`EventRecord`]）刻意**不带方法全名**：记录落在业务线程上，
//! 每条多拷几十字节的类名就是 §22.1 点名的「事件对象创建成本 + 缓冲写入成本」。
//! 于是 `jmethodID → 方法身份` 的关联只能在**装载时**建立、在接收时查表。
//! 这张表因此是硬要求而不是可选优化：查不到的 `method_id` 一律拒收并计数
//! （[`RejectReason::UnknownMethod`]），**绝不**拿「上一个方法」或「探针的第一个方法」顶替——
//! 那等于把一次没观测过的调用写成观测过（§21.4 的可信度纪律）。
//!
//! # §13.4 五条丢弃策略（逐条对应，缺一条就是没实现）
//!
//! | 规范原文 | 落点 | 钉住它的用例 |
//! |---|---|---|
//! | 降低采样率 | [`DropAction::Downsample`]（`every_n = ceil(observed / budget)`） | `an_over_budget_window_downsamples_instead_of_dropping` |
//! | 丢弃低优先级事件 | [`DropAction::DropLowPriority`]（深栈帧先丢） | `deep_frames_are_the_first_to_go` |
//! | 记录丢弃计数 | [`DropAction::CountDropped`] + [`NormalizerReport::dropped`] | `every_dropped_event_leaves_a_count_and_a_reason` |
//! | 触发资源降级 | [`DropAction::DegradeCollector`] | `an_overflow_degrades_the_collector_and_says_so` |
//! | 必要时停止探针 | [`DropAction::StopProbes`] → [`Normalizer::wants_probe_stop`] | `repeated_overflow_asks_for_a_probe_stop` |
//!
//! 末句「不能为了保证所有事件都被记录而无限扩大缓冲区」的落码方式是
//! [`DropPolicy::capacity_is_bounded`]：容量下限为 1 且**永不增长**，
//! 溢出只会走上面五条，不会走「再要一点内存」。
//!
//! # 与 §19.3 第四个 trait 的接合点
//!
//! 本模块产出 `Vec<MethodEvent>` 后交给任何 [`MethodEventProcessor`] 实现
//! （默认实现是 `event::invocation::InvocationBuilder`）；
//! [`NormalizedBatch::to_process_result`] 给出同一批数据的 §19.3 返回形状，
//! 于是「规范化计数」与「处理结果」不会各说一套数。

use std::collections::BTreeMap;

use jpa_collector_core::budget::DEFAULT_MAX_EVENT_RATE_PER_SEC;
use jpa_domain::method::MethodIdentity;
use serde::{Deserialize, Serialize};

use crate::event::invocation::InvocationId;
use crate::event::method_event::{
    ClockSource, CompletenessTag, CompletionStatus, DataQuality, EventProcessResult,
    EventTimestamp, MeasuredDuration, MethodEvent, MethodEventType, MonotonicMillis,
    ThreadIdentity, VirtualThreadIdentity,
};
use crate::ingestion::receiver::{record_flag, record_kind, AgentBatch, EventRecord, StopCause};
use crate::probe::{ProbeId, ProbeInstallResult};

/// §13.3 缓冲策略（五条逐项，落盘词表）。
pub const BUFFER_STRATEGIES: [&str; 5] = [
    "BOUNDED_BUFFER",
    "BATCH_COMMIT",
    "ASYNC_TRANSPORT",
    "BACKPRESSURE",
    "BOUNDED_RETRY",
];

/// §13.4 丢弃策略（五条逐项，落盘词表）。
pub const DROP_STRATEGIES: [&str; 5] = [
    "DOWNSAMPLE",
    "DROP_LOW_PRIORITY",
    "COUNT_DROPPED",
    "DEGRADE_COLLECTOR",
    "STOP_PROBES",
];

/// §13.5 业务线程七项禁止（探针代码不得做的事，逐条点名）。
///
/// 这份清单住在 Rust 侧的理由：`crates/diagnostics/tests/agent_protocol.rs` 要拿它
/// 去 grep C 源（偏差 **D-197**：C 侧无法在类型系统里表达禁令，只能靠断言把「清单」
/// 与「源码」钉在一起）。该用例**不住在 `crates/agent-jvmti/tests/`**：那个 crate 是
/// `crate-type = ["cdylib"]` 且 `test = false`，集成用例无从链接它（见偏差 **D-205**），
/// 而对账需要的常量表恰好全在本模块与 `receiver.rs`，放在这里不必跨 crate 重复一份。
pub const BUSINESS_THREAD_PROHIBITIONS: [&str; 7] = [
    "NETWORK_REQUEST",
    "DISK_WRITE",
    "BLOCKING_QUEUE_WAIT",
    "LONG_CONTENDED_GLOBAL_LOCK",
    "LARGE_OBJECT_SERIALIZATION",
    "COMPLEX_STRING_FORMATTING",
    "USER_CODE_INVOCATION",
];

/// 字典条目：一个 `jmethodID` 对应的探针与方法身份。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictionaryEntry {
    /// 装载该方法的探针
    pub probe_id: ProbeId,
    /// 方法身份（§8.1 第 5 字段的来源）
    pub method: MethodIdentity,
}

/// `jmethodID → 方法身份` 字典。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MethodDictionary {
    entries: BTreeMap<u64, DictionaryEntry>,
    unknown_hits: u64,
    collisions: u64,
}

impl MethodDictionary {
    /// 空字典。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 登记一条映射；`false` 表示该 `method_id` 已被占用（**覆盖被拒绝**，
    /// 因为两个方法共享一个 id 意味着装载记录本身不可信，静默覆盖会择一为真）。
    pub fn register(&mut self, method_id: u64, entry: DictionaryEntry) -> bool {
        if method_id == 0 {
            // 0 是「没有 jmethodID」的哨兵值，不得进入字典。
            self.collisions += 1;
            return false;
        }
        if let Some(present) = self.entries.get(&method_id) {
            if present != &entry {
                self.collisions += 1;
                return false;
            }
            return true;
        }
        self.entries.insert(method_id, entry);
        true
    }

    /// 由一次装载结果批量登记。
    ///
    /// `base_id` 是 agent 回传的起始 `jmethodID` 数值（真机由 C 侧给出，用例里由夹具给出）。
    /// 返回成功登记条数——少登记一条就多一条查不到的事件，这个数必须能被断言。
    pub fn register_install(
        &mut self,
        base_id: u64,
        probe_id: &ProbeId,
        installed: &ProbeInstallResult,
    ) -> usize {
        let mut registered = 0usize;
        for (offset, method) in installed.installed_methods.iter().enumerate() {
            let method_id = base_id.saturating_add(offset as u64);
            let entry = DictionaryEntry {
                probe_id: probe_id.clone(),
                method: method.clone(),
            };
            if self.register(method_id, entry) {
                registered += 1;
            }
        }
        registered
    }

    /// 查表。
    #[must_use]
    pub fn get(&self, method_id: u64) -> Option<&DictionaryEntry> {
        self.entries.get(&method_id)
    }

    /// 条目数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否为空字典（空字典意味着任何事件都无从解释）。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 查不到的 `method_id` 命中次数。
    #[must_use]
    pub const fn unknown_hits(&self) -> u64 {
        self.unknown_hits
    }

    /// 被拒绝的重号次数。
    #[must_use]
    pub const fn collisions(&self) -> u64 {
        self.collisions
    }

    /// 记一次查不到。
    pub fn note_unknown(&mut self) -> u64 {
        self.unknown_hits += 1;
        self.unknown_hits
    }
}

/// 拒收原因（每条都必须落盘可回查）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RejectReason {
    /// `jmethodID` 不在字典里
    UnknownMethod,
    /// `kind` 不是 §8.2 前三类（agent 不该产出派生事件）
    BadKind,
    /// `pad`/保留区非零（记录被写野）
    DirtyReserved,
    /// `thread_id` 为零（没有线程身份的事件无法归属）
    NoThread,
    /// 记录声明的时钟不可用于测耗时
    ClockUntrusted,
    /// 兜底：不得拿它当「反正拒了」
    #[default]
    Unspecified,
}

impl RejectReason {
    /// 全 list（6 值）。
    pub const ALL: [RejectReason; 6] = [
        RejectReason::UnknownMethod,
        RejectReason::BadKind,
        RejectReason::DirtyReserved,
        RejectReason::NoThread,
        RejectReason::ClockUntrusted,
        RejectReason::Unspecified,
    ];

    /// 落盘标签。
    pub const fn label(self) -> &'static str {
        match self {
            RejectReason::UnknownMethod => "UNKNOWN_METHOD",
            RejectReason::BadKind => "BAD_KIND",
            RejectReason::DirtyReserved => "DIRTY_RESERVED",
            RejectReason::NoThread => "NO_THREAD",
            RejectReason::ClockUntrusted => "CLOCK_UNTRUSTED",
            RejectReason::Unspecified => "UNSPECIFIED",
        }
    }
}

/// 一条被拒的记录（下标 + 原因）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rejection {
    /// 在批次内的下标
    pub index: usize,
    /// 拒因
    pub reason: RejectReason,
}

/// 一条已解码但尚未归属调用的记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedRecord {
    /// `jmethodID`
    pub method_id: u64,
    /// 已解析的方法身份
    pub entry: DictionaryEntry,
    /// §8.2 事件类别
    pub event_type: MethodEventType,
    /// 线程身份
    pub thread: ThreadIdentity,
    /// 虚拟线程身份（未观测到 carrier 时只给 id）
    pub virtual_thread: Option<VirtualThreadIdentity>,
    /// 时刻（单调纳秒，§9.2）
    pub timestamp: EventTimestamp,
    /// 栈深（§8.5 递归层级证据）
    pub depth: u32,
    /// 异常槽位
    pub exception_tag: u64,
    /// 原始标志位
    pub flags: u16,
}

impl DecodedRecord {
    /// 是否为一次调用结束观测。
    #[must_use]
    pub const fn is_completion(&self) -> bool {
        self.event_type.is_completion()
    }

    /// 该记录是否自带「缓冲覆盖」声明（§13.4 的第二证据来源）。
    #[must_use]
    pub const fn ring_wrapped(&self) -> bool {
        self.flags & record_flag::RING_WRAPPED != 0
    }
}

/// 一批解码结果。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DecodedBatch {
    /// 可解释的记录
    pub decoded: Vec<DecodedRecord>,
    /// 拒收清单
    pub rejected: Vec<Rejection>,
    /// 记录里声明的覆盖次数（§13.6 `Buffer Overflow Count` 的记录侧来源）
    pub wrapped: u64,
}

impl DecodedBatch {
    /// 总记录数（解码 + 拒收）。
    #[must_use]
    pub fn total(&self) -> usize {
        self.decoded.len() + self.rejected.len()
    }
}

/// 解码一批记录（不做丢弃决策，纯形状与字典校验）。
#[must_use]
pub fn decode_batch(dictionary: &MethodDictionary, records: &[EventRecord]) -> DecodedBatch {
    let mut batch = DecodedBatch::default();
    for (index, record) in records.iter().enumerate() {
        if !record.reserved_is_clean() {
            batch.rejected.push(Rejection {
                index,
                reason: RejectReason::DirtyReserved,
            });
            continue;
        }
        let event_type = match record.kind() {
            record_kind::ENTER => MethodEventType::MethodEnter,
            record_kind::EXIT => MethodEventType::MethodExit,
            record_kind::EXCEPTION => MethodEventType::MethodException,
            _ => {
                // §8.2 的 DURATION/CALL/CONTEXT_LINK 是核心侧派生事件，agent 产出它们
                // 就说明对端与本层对「谁来派生」的理解不一致，不能顺手当成进入事件收下。
                batch.rejected.push(Rejection {
                    index,
                    reason: RejectReason::BadKind,
                });
                continue;
            }
        };
        let thread_id = record.thread_id();
        if thread_id == 0 {
            batch.rejected.push(Rejection {
                index,
                reason: RejectReason::NoThread,
            });
            continue;
        }
        let virtual_thread = record.has_flag(record_flag::VIRTUAL_THREAD).then_some({
            // carrier 未观测 ⇒ 留 None，不写 0（§25 决策 8 的分离建模）。
            VirtualThreadIdentity {
                virtual_thread_id: thread_id,
                carrier: None,
            }
        });
        let entry = match dictionary.get(record.method_id()) {
            Some(entry) => entry.clone(),
            None => {
                batch.rejected.push(Rejection {
                    index,
                    reason: RejectReason::UnknownMethod,
                });
                continue;
            }
        };
        let timestamp = EventTimestamp {
            mono: MonotonicMillis(record.timestamp_nanos()),
            // 记录里没有墙上时钟槽位：留 None，由核心侧在落库时补关联时刻。
            wall_unix_millis: None,
            clock: ClockSource::MonotonicNanos,
        };
        batch.decoded.push(DecodedRecord {
            method_id: record.method_id(),
            entry,
            event_type,
            thread: ThreadIdentity::platform(thread_id, None),
            virtual_thread,
            timestamp,
            depth: record.depth(),
            exception_tag: record.exception_tag(),
            flags: record.flags(),
        });
        batch.wrapped += u64::from(record.ring_wrapped());
    }
    batch
}

/// §13.4 的单条策略。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DropAction {
    /// 降低采样率
    Downsample,
    /// 丢弃低优先级事件
    DropLowPriority,
    /// 记录丢弃计数
    CountDropped,
    /// 触发资源降级
    DegradeCollector,
    /// 停止探针
    StopProbes,
    /// 兜底：不得冒充上面五条
    #[default]
    Unspecified,
}

impl DropAction {
    /// 全 list（6 值 = §13.4 五条 + 兜底）。
    pub const ALL: [DropAction; 6] = [
        DropAction::Downsample,
        DropAction::DropLowPriority,
        DropAction::CountDropped,
        DropAction::DegradeCollector,
        DropAction::StopProbes,
        DropAction::Unspecified,
    ];

    /// 五条正式策略。
    pub const SPEC_TAGS: [&'static str; 5] = DROP_STRATEGIES;

    /// 落盘标签。
    pub const fn label(self) -> &'static str {
        match self {
            DropAction::Downsample => "DOWNSAMPLE",
            DropAction::DropLowPriority => "DROP_LOW_PRIORITY",
            DropAction::CountDropped => "COUNT_DROPPED",
            DropAction::DegradeCollector => "DEGRADE_COLLECTOR",
            DropAction::StopProbes => "STOP_PROBES",
            DropAction::Unspecified => "UNSPECIFIED",
        }
    }

    /// 是否为正式策略（兜底不算）。
    #[must_use]
    pub const fn is_specified(self) -> bool {
        !matches!(self, DropAction::Unspecified)
    }
}

/// 一次丢弃决策。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DropDecision {
    /// 生效的策略（按 §13.4 原文顺序）
    pub actions: Vec<DropAction>,
    /// 本窗口计划丢弃条数
    pub dropped: u64,
    /// 降采样保留比例分母（`None` = 未降采样）
    pub every_n: Option<u64>,
    /// 人读披露（进 §21.4 提示与审计 detail）
    pub disclosure: Vec<String>,
}

impl DropDecision {
    /// 是否发生了降采样（§18.3 末句：采样数据必须标为估计值）。
    #[must_use]
    pub const fn downsampled(&self) -> bool {
        self.every_n.is_some()
    }
}

/// 丢弃与缓冲策略。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DropPolicy {
    /// 窗口长度（毫秒）
    pub window_millis: u64,
    /// 窗口内允许的事件条数（预算，来自 §8.2 的事件速率上限折算）
    pub window_budget: u64,
    /// 缓冲容量（条，**永不增长**）
    pub capacity: usize,
    /// 优先保留的栈深上界（超过它的帧属于「低优先级」）
    pub keep_depth_ceiling: u32,
    /// 连续溢出达到该次数即要求停止探针
    pub stop_after_overflows: u64,
}

impl Default for DropPolicy {
    fn default() -> Self {
        Self {
            window_millis: 1_000,
            // 默认取全局事件速率上限的十分之一：一秒钟的预算按十个窗口结算，
            // 这样「瞬时尖峰」与「持续超限」在指标上可区分（前者不该触发停止探针）。
            window_budget: DEFAULT_MAX_EVENT_RATE_PER_SEC / 10,
            capacity: 8_192,
            keep_depth_ceiling: 32,
            stop_after_overflows: 3,
        }
    }
}

/// 「一条都收不下」的降采样分母（预算为零时的专有名，不拿 `u64::MAX` 的魔法值直接比较）。
pub const DROP_EVERYTHING: u64 = u64::MAX;

impl DropPolicy {
    /// 指定预算构造（容量至少 1，钳制而不是拒绝——0 容量意味着什么都收不下）。
    ///
    /// 默认预算直接引用 `collector-core::budget` 的全局事件速率上限，本层不写第二份数字。
    #[must_use]
    pub fn with_budget(window_budget: u64, capacity: usize) -> Self {
        Self {
            window_budget,
            capacity: capacity.max(1),
            ..Self::default()
        }
    }

    /// 全局事件速率上限（条/秒），与预算折算同源。
    #[must_use]
    pub const fn global_event_rate_per_sec() -> u64 {
        DEFAULT_MAX_EVENT_RATE_PER_SEC
    }

    /// 缓冲是否有界（§13.4 末句的机器可判形式）。
    #[must_use]
    pub const fn capacity_is_bounded(&self) -> bool {
        self.capacity >= 1
    }

    /// 由窗口观测条数与溢出次数产出决策。
    ///
    /// 判定顺序即优先级：先降采样（保住「有数据」），再丢低优先级（保住「浅栈」），
    /// 然后计数、降级，最后才停探针——把「停探针」放最前会让一次尖峰就掐断整轮观测。
    #[must_use]
    pub fn decide(&self, observed: u64, overflow_total: u64) -> DropDecision {
        let mut decision = DropDecision::default();
        if overflow_total > 0 {
            decision.actions.push(DropAction::DegradeCollector);
            decision.disclosure.push(format!(
                "缓冲累计溢出 {overflow_total} 次，采集已降级（§13.4 第 4 条）"
            ));
        }
        if self.window_budget == 0 {
            // 预算为零不是「不限」，而是「一条都收不下」：全丢并说明。
            decision.actions.push(DropAction::Downsample);
            decision.every_n = Some(DROP_EVERYTHING);
            decision.dropped = observed;
            decision
                .disclosure
                .push("事件预算为零，本窗口全部丢弃".to_string());
        } else if observed > self.window_budget {
            let every_n = observed.saturating_add(self.window_budget - 1) / self.window_budget;
            decision.actions.push(DropAction::Downsample);
            decision.every_n = Some(every_n);
            // 保留数必须与 `normalize` 里的 `index % every_n == 0` 同一算法：
            // 一个算「向下取整」、一个算「向上取整」的话，计划丢弃数与实际丢弃数就对不上。
            let kept = observed.saturating_add(every_n - 1) / every_n;
            decision.dropped = observed.saturating_sub(kept);
            decision.disclosure.push(format!(
                "观测 {observed} 条超过窗口预算 {} 条，按每 {every_n} 条保留 1 条降采样",
                self.window_budget
            ));
        }
        if overflow_total > 0 || observed > self.window_budget {
            let low_priority = observed.saturating_sub(self.window_budget);
            if low_priority > 0 {
                decision.actions.push(DropAction::DropLowPriority);
                decision.disclosure.push(format!(
                    "深于 {} 层的帧按低优先级处理，候选 {low_priority} 条",
                    self.keep_depth_ceiling
                ));
            }
        }
        if decision.dropped > 0 {
            decision.actions.push(DropAction::CountDropped);
        }
        if overflow_total >= self.stop_after_overflows && self.stop_after_overflows > 0 {
            decision.actions.push(DropAction::StopProbes);
            decision
                .disclosure
                .push(format!("溢出 {overflow_total} 次已达阈值，要求停止探针"));
        }
        decision
    }
}

/// 一个观测窗口（§13.6 的 `Dropped Event Count` 按窗口累计）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RateWindow {
    /// 窗口起点（毫秒）
    pub started_at_millis: i64,
    /// 窗口内观测条数
    pub observed: u64,
    /// 窗口内已丢弃条数
    pub dropped: u64,
    /// 生效的降采样分母
    pub every_n: Option<u64>,
}

impl RateWindow {
    /// 是否已超预算。
    #[must_use]
    pub const fn is_over(&self, budget: u64) -> bool {
        self.observed > budget
    }
}

/// 规范化累计报告。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NormalizerReport {
    /// 收到的记录总数
    pub received: u64,
    /// 成功解码条数
    pub decoded: u64,
    /// 拒收条数
    pub rejected: u64,
    /// 丢弃条数（§13.4 第 3 条的计数）
    pub dropped: u64,
    /// 其中因降采样丢弃的条数
    pub downsampled_away: u64,
    /// 其中因低优先级丢弃的条数
    pub low_priority_dropped: u64,
    /// 溢出次数
    pub overflow: u64,
    /// 降级窗口数
    pub degraded_windows: u64,
    /// 新开调用数
    pub invocations_opened: u64,
    /// 闭合调用数
    pub invocations_closed: u64,
    /// 判定为不完整的调用数
    pub incomplete: u64,
    /// 因预算要求停止探针的次数
    pub stop_demands: u64,
}

/// 一批规范化输出。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NormalizedBatch {
    /// 重建出的事件
    pub events: Vec<MethodEvent>,
    /// 拒收清单
    pub rejected: Vec<Rejection>,
    /// 本次生效的丢弃决策
    pub decision: DropDecision,
    /// 新开调用数
    pub opened: usize,
    /// 闭合调用数
    pub closed: usize,
    /// 判定为不完整的调用数
    pub incomplete: usize,
    /// 本批被丢弃的条数（§13.4 第 3 条：「每条记录都有下落」才能成立）
    pub dropped: usize,
}

impl NormalizedBatch {
    /// 折算成 §19.3 的返回形状（与 `MethodEventProcessor::process` 同一口径）。
    ///
    /// 丢弃必须并进 `rejected` 一起计：否则 `is_balanced` 在降采样窗口里永远为假，
    /// 而「收了多少 / 留了多少」正是开销画像要的那对数字（计划 §Stage 7 POC 节）。
    #[must_use]
    pub fn to_process_result(&self) -> EventProcessResult {
        let mut reasons: Vec<String> = self
            .rejected
            .iter()
            .map(|item| format!("{}:{}", item.index, item.reason.label()))
            .collect();
        if self.dropped > 0 {
            // 丢弃也要带上「走了哪几条策略」，否则报告里只有一个孤零零的丢数。
            let via: Vec<&str> = self
                .decision
                .actions
                .iter()
                .map(|action| action.label())
                .collect();
            reasons.push(format!("DROPPED:{} via {}", self.dropped, via.join("+")));
        }
        EventProcessResult {
            accepted: self.events.len(),
            invocations_opened: self.opened,
            invocations_closed: self.closed,
            incomplete: self.incomplete,
            relations_built: 0,
            rejected: self.rejected.len() + self.dropped,
            rejection_reasons: reasons,
        }
    }

    /// 本批是否留下了可断言的完整调用。
    #[must_use]
    pub fn has_assertable_completion(&self) -> bool {
        self.events
            .iter()
            .any(|event| event.completion != CompletionStatus::Pending && !event.is_incomplete())
    }
}

/// 栈帧（Invocation 归属的临时状态）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Frame {
    invocation_id: InvocationId,
    parent: Option<InvocationId>,
    opened: EventTimestamp,
    method_id: u64,
    depth: u32,
}

/// 记录流 → 事件流的规范化器。
#[derive(Debug)]
pub struct Normalizer {
    dictionary: MethodDictionary,
    policy: DropPolicy,
    /// 每线程的调用栈。键是 `(线程号, 是否虚拟侧)`：定长记录只有一个线程槽位，
    /// 而虚拟线程与平台线程的 id 空间会重号（§25 决策 8），少了第二个分量就会把
    /// 两个线程的调用压进同一个栈，凭空造出父子关系。
    stacks: BTreeMap<(u64, bool), Vec<Frame>>,
    next_invocation: u64,
    seen_in_window: u64,
    window_started_at_millis: i64,
    /// 本窗口生效的降采样分母（进事件质量标记必须用它，不得另算一次）
    every_n: Option<u64>,
    report: NormalizerReport,
    degraded: bool,
    stop_demanded: bool,
    /// 收尾时采用的完整性标签（未收尾为 `None`）
    finish_tag: Option<CompletenessTag>,
}

impl Normalizer {
    /// 以字典与策略构造。
    #[must_use]
    pub fn new(dictionary: MethodDictionary, policy: DropPolicy) -> Self {
        Self {
            dictionary,
            policy,
            stacks: BTreeMap::new(),
            next_invocation: 0,
            seen_in_window: 0,
            window_started_at_millis: i64::MIN,
            every_n: None,
            report: NormalizerReport::default(),
            degraded: false,
            stop_demanded: false,
            finish_tag: None,
        }
    }

    /// 生效策略。
    #[must_use]
    pub const fn policy(&self) -> &DropPolicy {
        &self.policy
    }

    /// 方法字典。
    #[must_use]
    pub fn dictionary(&self) -> &MethodDictionary {
        &self.dictionary
    }

    /// 字典可变引用（装载结果回来后才能登记）。
    pub fn dictionary_mut(&mut self) -> &mut MethodDictionary {
        &mut self.dictionary
    }

    /// 累计报告。
    #[must_use]
    pub const fn report(&self) -> NormalizerReport {
        self.report
    }

    /// 当前窗口。
    #[must_use]
    pub fn window(&self) -> RateWindow {
        RateWindow {
            started_at_millis: self.window_started_at_millis,
            observed: self.seen_in_window,
            dropped: self.report.dropped,
            every_n: self.every_n,
        }
    }

    /// 是否已判定采集降级。
    #[must_use]
    pub const fn is_degraded(&self) -> bool {
        self.degraded
    }

    /// 收尾标签（审计与报告要写「为什么标成不完整」）。
    #[must_use]
    pub const fn finish_tag(&self) -> Option<CompletenessTag> {
        self.finish_tag
    }

    /// 是否应当要求停止探针（§13.4 第 5 条）。
    #[must_use]
    pub fn wants_probe_stop(&self) -> Option<StopCause> {
        self.stop_demanded.then_some(StopCause::BudgetExceeded)
    }

    /// 尚未闭合的调用数（各线程栈深之和）。
    #[must_use]
    pub fn open_invocations(&self) -> usize {
        self.stacks.values().map(Vec::len).sum()
    }

    /// 规范化一批事件。
    pub fn normalize(&mut self, batch: &AgentBatch, now_millis: i64) -> NormalizedBatch {
        let total = batch.records.len() as u64;
        self.report.received += total;
        let decoded = decode_batch(&self.dictionary, &batch.records);
        self.report.decoded += decoded.decoded.len() as u64;
        self.report.rejected += decoded.rejected.len() as u64;
        let unknown = decoded
            .rejected
            .iter()
            .filter(|item| item.reason == RejectReason::UnknownMethod)
            .count();
        for _ in 0..unknown {
            self.dictionary.note_unknown();
        }

        self.roll_window(now_millis);
        self.report.overflow += decoded.wrapped;
        let observed = self.seen_in_window.saturating_add(total);
        let decision = self.policy.decide(observed, self.report.overflow);
        self.seen_in_window = observed;
        self.every_n = decision.every_n;
        if decision.downsampled() {
            self.report.degraded_windows += 1;
            self.degraded = true;
        }
        if decision.actions.contains(&DropAction::StopProbes) {
            self.report.stop_demands += 1;
            self.stop_demanded = true;
        }

        let every_n = decision.every_n.unwrap_or(1).max(1);
        // 先把「全丢」判出来再交出处置权：`decision` 下面要搬进 `out`，
        // 搬完再读它的字段就过不了借用检查（而这两个判定必须同源，不能各算一遍）。
        let drops_everything = decision.every_n == Some(DROP_EVERYTHING);
        let mut out = NormalizedBatch {
            rejected: decoded.rejected,
            decision,
            ..NormalizedBatch::default()
        };
        let mut low_in_batch = 0usize;
        for (index, record) in decoded.decoded.into_iter().enumerate() {
            let keep = !drops_everything && (index as u64) % every_n == 0;
            let low_priority = record.depth > self.policy.keep_depth_ceiling;
            if !keep {
                self.report.dropped += 1;
                self.report.downsampled_away += 1;
                out.dropped += 1;
                continue;
            }
            if low_priority && self.degraded {
                self.report.dropped += 1;
                self.report.low_priority_dropped += 1;
                low_in_batch += 1;
                out.dropped += 1;
                continue;
            }
            let event = self.rebuild(record);
            if event.quality.completeness.is_some() {
                out.incomplete += 1;
            }
            if event.event_type == MethodEventType::MethodEnter {
                out.opened += 1;
            } else if event.duration.is_some() {
                out.closed += 1;
            }
            out.events.push(event);
        }
        // 降级粘性（`self.degraded`）跨窗口保留，而 `decide()` 只看本窗口预算：
        // 于是「深栈帧被丢」可以发生在一个本身不超限的窗口里。少补这一段，
        // §13.4 第 2/3 条就会只剩计数而没有理由。
        if low_in_batch > 0 && !out.decision.actions.contains(&DropAction::DropLowPriority) {
            out.decision.actions.push(DropAction::DropLowPriority);
            out.decision.disclosure.push(format!(
                "采集已降级，深于 {} 层的帧按低优先级丢弃 {low_in_batch} 条（§13.4 第 2 条）",
                self.policy.keep_depth_ceiling
            ));
        }
        if out.dropped > 0 && !out.decision.actions.contains(&DropAction::CountDropped) {
            out.decision.actions.push(DropAction::CountDropped);
        }
        if out.dropped > 0 {
            out.decision.disclosure.push(format!(
                "本批丢弃 {} 条，已计入累计台账（§13.4 第 3 条）",
                out.dropped
            ));
        }
        out
    }

    /// 任务收尾：把仍未闭合的栈帧标为不完整（§8.6 末句的落点）。
    ///
    /// 返回被标注的调用数。少了这一步，报告就会把「还在栈上没返回」写成
    /// 「正常返回」——取消场景（`TASK_CANCELLED`）尤其致命。
    pub fn finish(&mut self, tag: CompletenessTag) -> usize {
        let count = self.open_invocations();
        self.stacks.clear();
        self.report.incomplete += count as u64;
        self.finish_tag = Some(tag);
        count
    }

    /// 推进窗口（跨窗口时归零观测计数）。
    fn roll_window(&mut self, now_millis: i64) {
        // 用 `i64::MIN` 而不是 0 当「窗口尚未开启」的哨兵：单调时钟完全可以从 0 起读，
        // 拿 0 当哨兵会让首个窗口的 `elapsed` 永远算不出来（观测计数也就不再归零）。
        if self.window_started_at_millis == i64::MIN {
            self.window_started_at_millis = now_millis;
            return;
        }
        let elapsed = now_millis.saturating_sub(self.window_started_at_millis);
        if elapsed >= self.policy.window_millis.max(1) as i64 {
            self.window_started_at_millis = now_millis;
            self.seen_in_window = 0;
        }
    }

    /// 取下一个 Invocation ID（§8.3：每次调用独立）。
    fn next_invocation_id(&mut self) -> InvocationId {
        self.next_invocation += 1;
        InvocationId(self.next_invocation)
    }

    /// 由一条解码记录重建 §8.1 事件（含 Invocation 归属与 Duration 配对）。
    fn rebuild(&mut self, record: DecodedRecord) -> MethodEvent {
        // 先把栈取出再写回：`entry()` 借出的 `&mut Vec` 会让下面的 `self.report`
        // 与 `self.next_invocation_id()` 全过不了借用检查，而手工拆开写又容易忘塞回去。
        let thread_key = (
            record.thread.os_thread_id,
            record.flags & record_flag::VIRTUAL_THREAD != 0,
        );
        let mut stack = self.stacks.remove(&thread_key).unwrap_or_default();
        let completion_status = if record.event_type == MethodEventType::MethodException {
            CompletionStatus::Threw
        } else {
            CompletionStatus::Returned
        };
        let (invocation_id, parent, duration, completion, tag) = if record.is_completion() {
            match Self::pop_matching(&mut stack, record.method_id, record.depth) {
                Some((frame, shadowed)) => {
                    self.report.invocations_closed += 1;
                    // 配对帧之上被一并丢弃的帧同样没等到退出：它们是不完整调用。
                    self.report.incomplete += shadowed;
                    (
                        frame.invocation_id,
                        frame.parent,
                        MeasuredDuration::from_monotonic(frame.opened, record.timestamp),
                        completion_status,
                        None,
                    )
                }
                None => {
                    // 只有退出没有进入：这是数据缺失而不是「瞬时返回」，不得配出耗时。
                    self.report.incomplete += 1;
                    (
                        self.next_invocation_id(),
                        stack.last().map(|frame| frame.invocation_id),
                        None,
                        completion_status,
                        Some(self.orphan_tag(&record)),
                    )
                }
            }
        } else {
            self.report.invocations_opened += 1;
            let invocation_id = self.next_invocation_id();
            let parent = stack.last().map(|frame| frame.invocation_id);
            stack.push(Frame {
                invocation_id,
                parent,
                opened: record.timestamp,
                method_id: record.method_id,
                depth: record.depth,
            });
            // 进入事件不贴 §8.6 标签：它只是「还没等到」，而不是「已判定丢失」。
            // 真正的判定发生在 [`Normalizer::finish`] 或下一条孤儿完成事件上。
            (invocation_id, parent, None, CompletionStatus::Pending, None)
        };
        self.stacks.insert(thread_key, stack);
        let mut quality = if completion == CompletionStatus::Pending || tag.is_some() {
            DataQuality::unassessed()
        } else {
            DataQuality::complete()
        };
        quality.completeness = tag;
        quality.dropped_before = self.report.dropped;
        quality.coarse_clock = record.flags & record_flag::COARSE_CLOCK != 0;
        quality.collector_degraded = self.degraded;
        // §18.3 末句：本批只要动过降采样，留下的每一条都必须带采样标记与分母。
        // 只读累计数会漏标第一条：`index 0` 在任何丢弃发生**之前**重建，此时
        // `downsampled_away` 还是 0——采样与否是当前窗口的判定，不是历史副作用。
        // 后半句保住粘性：本窗口没降采样也不该把上一窗口已降采样的数据写成未采样。
        quality.sampled = self.every_n.is_some() || self.report.downsampled_away > 0;
        quality.sample_every_n = self.every_n;
        // 线程身份**不在这里重写**：定长记录只有一个线程槽位，未挂载的虚拟线程没有
        // carrier，而 `ThreadIdentity::is_virtual()` 以 carrier 存在为唯一判据。拿
        // 虚拟线程号去填 `os_thread_id` 会造出一个「看起来是平台线程、实际上是虚拟
        // 线程」的身份（§25 决策 8 禁止混用 id 空间）。虚拟侧事实交给 §8.1 第 9 字段。
        let thread = record.thread.clone();
        let mut event = MethodEvent::new(
            record.event_type,
            record.entry.probe_id.clone(),
            record.entry.method.class_identity.jvm_instance_id,
            record.entry.method.clone(),
            invocation_id,
            parent,
            thread,
            record.timestamp,
            completion,
            quality,
        );
        event.virtual_thread = record.virtual_thread;
        event.duration = duration;
        event
    }

    /// 孤儿完成事件的标签（§8.6 五档按证据强弱取，不得一律 `UNKNOWN_COMPLETION`）。
    fn orphan_tag(&self, record: &DecodedRecord) -> CompletenessTag {
        if record.flags & record_flag::THREAD_TERMINATED != 0 {
            CompletenessTag::ThreadTerminated
        } else if record.ring_wrapped() || self.report.dropped > 0 || self.report.overflow > 0 {
            CompletenessTag::BufferDropped
        } else {
            CompletenessTag::UnknownCompletion
        }
    }

    /// 按 `method_id` + `depth` 在栈上找配对的进入帧。
    ///
    /// 从栈顶往下找而不是只看栈顶：代理框架会在被插桩方法之间塞进未插桩的帧，
    /// 严格 LIFO 匹配会把这类正常情形误判成数据丢失。找不到才算孤儿。
    /// 返回的第二个值是「被一并丢弃的上层帧数」（那些调用没等到退出）。
    fn pop_matching(stack: &mut Vec<Frame>, method_id: u64, depth: u32) -> Option<(Frame, u64)> {
        let offset = stack
            .iter()
            .rev()
            .position(|frame| frame.method_id == method_id && frame.depth >= depth)?;
        let position = stack.len() - 1 - offset;
        let frame = stack[position];
        // 目标之上还压着的帧一并丢弃：它们的退出事件要么永不到来、要么已在覆盖中丢了。
        stack.truncate(position);
        Some((frame, offset as u64))
    }
}

/// 一次性规范化（无状态入口：只做形状与字典校验，不跑丢弃策略）。
#[must_use]
pub fn normalize_batch(dictionary: &MethodDictionary, batch: &AgentBatch) -> DecodedBatch {
    decode_batch(dictionary, &batch.records)
}

/// §13.5 的七项禁止之一（供 C 侧断言清单使用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum BusinessThreadConstraint {
    /// 不得执行网络请求
    NetworkRequest,
    /// 不得写磁盘
    DiskWrite,
    /// 不得阻塞队列等待
    BlockingQueueWait,
    /// 不得获取可能长时间竞争的全局锁
    LongContendedGlobalLock,
    /// 不得序列化大型对象
    LargeObjectSerialization,
    /// 不得复杂字符串格式化
    ComplexStringFormatting,
    /// 不得调用用户业务代码
    UserCodeInvocation,
}

impl BusinessThreadConstraint {
    /// 全 list（7 值）。
    pub const ALL: [BusinessThreadConstraint; 7] = [
        BusinessThreadConstraint::NetworkRequest,
        BusinessThreadConstraint::DiskWrite,
        BusinessThreadConstraint::BlockingQueueWait,
        BusinessThreadConstraint::LongContendedGlobalLock,
        BusinessThreadConstraint::LargeObjectSerialization,
        BusinessThreadConstraint::ComplexStringFormatting,
        BusinessThreadConstraint::UserCodeInvocation,
    ];

    /// 落盘标签。
    pub const fn label(self) -> &'static str {
        match self {
            BusinessThreadConstraint::NetworkRequest => "NETWORK_REQUEST",
            BusinessThreadConstraint::DiskWrite => "DISK_WRITE",
            BusinessThreadConstraint::BlockingQueueWait => "BLOCKING_QUEUE_WAIT",
            BusinessThreadConstraint::LongContendedGlobalLock => "LONG_CONTENDED_GLOBAL_LOCK",
            BusinessThreadConstraint::LargeObjectSerialization => "LARGE_OBJECT_SERIALIZATION",
            BusinessThreadConstraint::ComplexStringFormatting => "COMPLEX_STRING_FORMATTING",
            BusinessThreadConstraint::UserCodeInvocation => "USER_CODE_INVOCATION",
        }
    }
}

/// 供用例引用的常量：查不到方法时的披露口径（写死一处，报告与审计不得各写一份）。
pub const UNKNOWN_METHOD_DISCLOSES: &str = "事件引用了未登记的方法身份，已拒收";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingestion::receiver::{
        build_batch, build_hello, record_offset, Ingested, Receiver, ReceiverPolicy, TOKEN_BYTES,
    };
    use crate::EVENT_RECORD_BYTES;
    use jpa_domain::capability::SupportGrade;
    use jpa_domain::class::ClassIdentity;
    use jpa_kernel::JvmInstanceId;

    fn instance() -> JvmInstanceId {
        JvmInstanceId::parse("01a241da-44cf-71d8-a355-1ee70e81f7db").expect("固定 UUID")
    }

    fn method(name: &str) -> MethodIdentity {
        MethodIdentity {
            class_identity: ClassIdentity {
                jvm_instance_id: instance(),
                class_loader_id: None,
                internal_name: "com/example/OrderService".to_string(),
                definition_version: Some(1),
            },
            name: name.to_string(),
            descriptor: Some("()V".to_string()),
        }
    }

    /// 两个已登记方法：id 1 = createOrder，id 2 = charge。
    fn dictionary() -> MethodDictionary {
        let mut map = MethodDictionary::new();
        for (id, name) in [(1u64, "createOrder"), (2, "charge")] {
            assert!(
                map.register(
                    id,
                    DictionaryEntry {
                        probe_id: ProbeId::new("probe-1"),
                        method: method(name),
                    },
                ),
                "夹具登记失败"
            );
        }
        map
    }

    fn slot(
        method_id: u64,
        thread: u64,
        nanos: i64,
        depth: u32,
        kind: u16,
        flags: u16,
    ) -> [u8; EVENT_RECORD_BYTES] {
        crate::ingestion::receiver::build_record(method_id, thread, nanos, depth, kind, flags, 0)
    }

    fn enter(method_id: u64, thread: u64, nanos: i64) -> [u8; EVENT_RECORD_BYTES] {
        slot(method_id, thread, nanos, 0, record_kind::ENTER, 0)
    }

    fn exit(method_id: u64, thread: u64, nanos: i64) -> [u8; EVENT_RECORD_BYTES] {
        // 与配对的 ENTER 同深：退出的是栈顶那一帧，而不是它下面那个。
        slot(method_id, thread, nanos, 0, record_kind::EXIT, 0)
    }

    /// 把原始字节凑成一个 `AgentBatch`（走一遍真实接收器，不让测试自构形状）。
    fn batch_of(records: &[[u8; EVENT_RECORD_BYTES]]) -> AgentBatch {
        let mut receiver = Receiver::new(ReceiverPolicy::new(instance(), [0u8; TOKEN_BYTES]));
        receiver
            .feed(&build_hello(
                Receiver::supported_major(),
                Receiver::supported_minor(),
                0,
                4096,
                0,
                instance(),
                &[0u8; TOKEN_BYTES],
                "test",
            ))
            .expect("夹具握手");
        let out = receiver
            .feed(&build_batch(1, records))
            .expect("夹具批次应当合法");
        match &out[0] {
            Ingested::Batch(batch) => batch.clone(),
            other => panic!("夹具应当产出批次: {other:?}"),
        }
    }

    /// 把裸字节变成 `EventRecord`（`decode_batch` 收的是已接收的记录，不是字节）。
    fn rec(bytes: [u8; EVENT_RECORD_BYTES]) -> EventRecord {
        EventRecord::from_slice(&bytes).expect("夹具记录定长")
    }

    #[test]
    fn the_five_buffer_and_five_drop_strategies_are_named_verbatim() {
        // §13.3 与 §13.4 各五条，少一条就是没实现（而不是「这条不适用」）。
        assert_eq!(BUFFER_STRATEGIES.len(), 5);
        assert_eq!(DROP_STRATEGIES.len(), 5);
        let labels: Vec<&str> = DropAction::ALL
            .iter()
            .copied()
            .filter(|action| action.is_specified())
            .map(DropAction::label)
            .collect();
        assert_eq!(labels, DROP_STRATEGIES.to_vec());
        assert_eq!(DropAction::SPEC_TAGS, DROP_STRATEGIES);
        assert!(!DropAction::Unspecified.is_specified());
        assert_eq!(
            DropAction::ALL.len(),
            6,
            "五条正式策略 + 一个不得冒充的兜底"
        );
    }

    #[test]
    fn the_seven_business_thread_prohibitions_are_named_verbatim() {
        assert_eq!(BUSINESS_THREAD_PROHIBITIONS.len(), 7);
        let labels: Vec<&str> = BusinessThreadConstraint::ALL
            .iter()
            .copied()
            .map(BusinessThreadConstraint::label)
            .collect();
        assert_eq!(labels, BUSINESS_THREAD_PROHIBITIONS.to_vec());
    }

    #[test]
    fn an_unregistered_method_id_is_refused_and_never_substituted() {
        // 拿「上一个方法」顶替就等于把一次没观测过的调用写成观测过。
        let records = [rec(slot(99, 1, 100, 0, record_kind::ENTER, 0))];
        let out = decode_batch(&dictionary(), &records);
        assert!(out.decoded.is_empty(), "查不到的方法不得产出事件");
        assert_eq!(out.rejected.len(), 1);
        assert_eq!(out.rejected[0].reason, RejectReason::UnknownMethod);
        assert_eq!(out.rejected[0].index, 0, "拒因必须能回查到原始下标");
        assert_eq!(out.total(), 1);
        assert!(!UNKNOWN_METHOD_DISCLOSES.is_empty());
    }

    #[test]
    fn a_reused_method_id_is_refused_not_overwritten() {
        let mut map = dictionary();
        let clash = DictionaryEntry {
            probe_id: ProbeId::new("probe-2"),
            method: method("other"),
        };
        assert!(!map.register(1, clash.clone()), "重号必须被拒");
        assert_eq!(map.collisions(), 1);
        assert_eq!(
            map.get(1).expect("原登记仍在").method.name,
            "createOrder",
            "静默覆盖等于择一为真"
        );
        // 同一条目重复登记是幂等的（不得把重试算成碰撞）。
        let same = map.get(1).expect("已在").clone();
        assert!(map.register(1, same));
        assert_eq!(map.collisions(), 1);
    }

    #[test]
    fn method_id_zero_is_a_sentinel_that_never_enters_the_dictionary() {
        let mut map = dictionary();
        assert!(
            !map.register(
                0,
                DictionaryEntry {
                    probe_id: ProbeId::new("probe-1"),
                    method: method("createOrder"),
                },
            ),
            "0 是「没有 jmethodID」的哨兵值"
        );
        assert!(map.get(0).is_none());
        // 即使登记了 0，解码侧也会因查不到而拒收（双层拦截）。
        let empty = MethodDictionary::new();
        assert!(empty.is_empty());
        let out = decode_batch(&empty, &[rec(enter(1, 1, 10))]);
        assert_eq!(out.rejected[0].reason, RejectReason::UnknownMethod);
    }

    #[test]
    fn the_install_result_populates_the_dictionary_one_row_per_method() {
        let installed = ProbeInstallResult {
            probe_id: "probe-9".to_string(),
            installed_count: 3,
            unsupported_count: 1,
            installed_methods: vec![method("a"), method("b"), method("c")],
            grade: SupportGrade::Supported,
            notes: None,
        };
        let mut map = MethodDictionary::new();
        assert_eq!(
            map.register_install(10, &ProbeId::new("probe-9"), &installed),
            3,
            "登记条数必须可断言：少一条就多一条查不到的事件"
        );
        assert_eq!(map.len(), 3);
        assert_eq!(map.get(12).expect("第三条").method.name, "c");
        assert_eq!(map.get(9), None, "base_id 之前的号不得凭空存在");
    }

    #[test]
    fn a_kind_outside_the_three_agent_events_is_a_protocol_mismatch() {
        // DURATION/CALL/CONTEXT_LINK 是核心侧派生事件；agent 产出它们说明两边对
        // 「谁来派生」的理解已经不一致，不能顺手当成进入事件收下。
        for kind in [0u16, 4, 5, 6, 9] {
            let out = decode_batch(&dictionary(), &[rec(slot(1, 1, 100, 0, kind, 0))]);
            assert_eq!(
                out.rejected[0].reason,
                RejectReason::BadKind,
                "kind {kind} 被当成合法记录"
            );
            assert!(out.decoded.is_empty());
        }
        for kind in [
            record_kind::ENTER,
            record_kind::EXIT,
            record_kind::EXCEPTION,
        ] {
            let out = decode_batch(&dictionary(), &[rec(slot(1, 1, 100, 0, kind, 0))]);
            assert!(out.rejected.is_empty(), "kind {kind} 是 agent 合法产出");
            assert_eq!(out.decoded.len(), 1);
        }
    }

    #[test]
    fn a_record_without_a_thread_cannot_be_attributed() {
        let out = decode_batch(&dictionary(), &[rec(enter(1, 0, 100))]);
        assert_eq!(out.rejected[0].reason, RejectReason::NoThread);
        assert!(out.decoded.is_empty());
    }

    #[test]
    fn a_dirty_reserved_region_is_rejected_before_the_dictionary_is_consulted() {
        let mut dirty = enter(1, 1, 100);
        dirty[record_offset::RESERVED] = 0x01;
        let out = decode_batch(&dictionary(), &[rec(dirty)]);
        assert_eq!(out.rejected[0].reason, RejectReason::DirtyReserved);
        // 字典查不到与写野必须能区分：后者是协议/内存问题，前者是装载问题。
        let unknown = decode_batch(&dictionary(), &[rec(enter(99, 1, 100))]);
        assert_eq!(unknown.rejected[0].reason, RejectReason::UnknownMethod);
    }

    #[test]
    fn the_decoded_timestamp_keeps_the_nanosecond_clock_provenance() {
        // 记录里只有一个时间槽，时钟来源必须随事件走下去（§9.2 只允许单调时钟算耗时）。
        let out = decode_batch(&dictionary(), &[rec(enter(1, 7, 123_456_789))]);
        let record = &out.decoded[0];
        assert_eq!(record.timestamp.clock, ClockSource::MonotonicNanos);
        assert_eq!(record.timestamp.mono, MonotonicMillis(123_456_789));
        assert_eq!(
            record.timestamp.wall_unix_millis, None,
            "记录里没有墙上时钟槽位"
        );
        assert_eq!(record.thread.os_thread_id, 7);
        assert_eq!(record.entry.method.name, "createOrder");
    }

    #[test]
    fn a_virtual_thread_record_carries_the_separate_identity() {
        let out = decode_batch(
            &dictionary(),
            &[rec(slot(
                1,
                42,
                100,
                0,
                record_kind::ENTER,
                record_flag::VIRTUAL_THREAD,
            ))],
        );
        let record = &out.decoded[0];
        let virtual_thread = record.virtual_thread.expect("虚拟侧身份应单独建模");
        assert_eq!(virtual_thread.virtual_thread_id, 42);
        assert!(
            virtual_thread.carrier.is_none(),
            "未观测到 carrier 不得写 0 冒充已观测"
        );
        assert!(
            !record.thread.is_virtual(),
            "把虚拟线程号填进 os_thread_id 会造出假的平台线程身份"
        );
    }

    #[test]
    fn an_enter_exit_pair_becomes_one_invocation_with_a_duration() {
        let mut norm = Normalizer::new(dictionary(), DropPolicy::default());
        let out = norm.normalize(&batch_of(&[enter(1, 10, 1_000), exit(1, 10, 2_500_000)]), 0);
        assert_eq!(out.events.len(), 2);
        assert!(out.rejected.is_empty());
        assert_eq!(out.dropped, 0);
        let opened = &out.events[0];
        let closed = &out.events[1];
        assert_eq!(
            opened.invocation_id, closed.invocation_id,
            "同一次调用必须共享 Invocation ID"
        );
        assert_eq!(opened.parent_invocation_id, None);
        assert_eq!(closed.parent_invocation_id, None);
        let duration = closed.duration.expect("配对成功必有耗时");
        assert_eq!(duration.millis, 2, "纳秒读数必须被折算成毫秒");
        assert_eq!(duration.source, ClockSource::MonotonicNanos);
        assert!(!duration.estimated);
        assert!(closed.duration_is_trustworthy());
        assert_eq!(closed.completion, CompletionStatus::Returned);
        assert_eq!(out.opened, 1);
        assert_eq!(out.closed, 1);
        assert!(out.has_assertable_completion());
        assert_eq!(norm.report().invocations_opened, 1);
        assert_eq!(norm.report().invocations_closed, 1);
        assert_eq!(norm.open_invocations(), 0, "配对后不得留下悬空栈帧");
    }

    #[test]
    fn an_exception_exit_keeps_the_duration_but_names_the_completion_differently() {
        // §25 决策 9：正常返回与异常退出必须可区分，但两者都必须有结束时间。
        let mut norm = Normalizer::new(dictionary(), DropPolicy::default());
        let out = norm.normalize(
            &batch_of(&[
                enter(1, 10, 1_000),
                slot(1, 10, 6_000_000, 0, record_kind::EXCEPTION, 0),
            ]),
            0,
        );
        assert_eq!(out.events[1].completion, CompletionStatus::Threw);
        assert_eq!(out.events[1].event_type, MethodEventType::MethodException);
        // 5.999 毫秒截断为 5：不足一毫秒的部分被丢弃而不是四舍五入，因此这里必须是 5。
        // 拿 6 当期望值等于承认「换算规则由测试决定」，而 §9.3 只规定了截断这一种口径。
        assert_eq!(
            out.events[1].duration.expect("异常退出必须有耗时").millis,
            5
        );
    }

    #[test]
    fn an_exit_without_an_enter_is_incomplete_not_instant() {
        let mut norm = Normalizer::new(dictionary(), DropPolicy::default());
        let out = norm.normalize(&batch_of(&[exit(1, 10, 5_000)]), 0);
        let event = &out.events[0];
        assert!(event.duration.is_none(), "缺进入不得配出一个 0 耗时");
        assert_eq!(
            event.quality.completeness,
            Some(CompletenessTag::UnknownCompletion),
            "无其它证据时只能判 UNKNOWN_COMPLETION"
        );
        assert!(event.is_incomplete());
        assert_eq!(out.incomplete, 1);
        assert!(!out.has_assertable_completion());
        assert_eq!(out.closed, 0, "孤儿完成事件不算闭合了一次调用");
    }

    #[test]
    fn a_thread_termination_flag_names_the_missing_exit() {
        let mut norm = Normalizer::new(dictionary(), DropPolicy::default());
        let out = norm.normalize(
            &batch_of(&[slot(
                1,
                10,
                5_000,
                0,
                record_kind::EXIT,
                record_flag::THREAD_TERMINATED,
            )]),
            0,
        );
        assert_eq!(
            out.events[0].quality.completeness,
            Some(CompletenessTag::ThreadTerminated),
            "证据在手却仍写 UNKNOWN_COMPLETION 就是报告失真"
        );
        assert!(out.events[0]
            .quality
            .completeness
            .unwrap()
            .indicates_data_loss());
    }

    #[test]
    fn a_ring_wrap_flag_names_the_missing_exit() {
        let mut norm = Normalizer::new(dictionary(), DropPolicy::default());
        let out = norm.normalize(
            &batch_of(&[slot(
                1,
                10,
                5_000,
                0,
                record_kind::EXIT,
                record_flag::RING_WRAPPED,
            )]),
            0,
        );
        assert_eq!(
            out.events[0].quality.completeness,
            Some(CompletenessTag::BufferDropped)
        );
        assert_eq!(norm.report().overflow, 1);
    }

    #[test]
    fn nested_calls_get_parent_invocations_from_the_same_stack() {
        let mut norm = Normalizer::new(dictionary(), DropPolicy::default());
        let out = norm.normalize(
            &batch_of(&[
                slot(1, 10, 100, 0, record_kind::ENTER, 0),
                slot(2, 10, 200, 1, record_kind::ENTER, 0),
                slot(2, 10, 300, 1, record_kind::EXIT, 0),
                slot(1, 10, 400, 0, record_kind::EXIT, 0),
            ]),
            0,
        );
        assert_eq!(out.events.len(), 4);
        let outer = out.events[0].invocation_id;
        let inner = out.events[1].invocation_id;
        assert_ne!(outer, inner);
        assert_eq!(out.events[0].parent_invocation_id, None);
        assert_eq!(out.events[1].parent_invocation_id, Some(outer));
        assert_eq!(out.events[2].invocation_id, inner);
        assert_eq!(out.events[3].invocation_id, outer);
        assert_eq!(out.events[3].parent_invocation_id, None);
        assert_eq!(norm.open_invocations(), 0);
    }

    #[test]
    fn recursive_calls_reuse_the_method_identity_without_collapsing() {
        let mut norm = Normalizer::new(dictionary(), DropPolicy::default());
        let out = norm.normalize(
            &batch_of(&[
                slot(1, 10, 100, 0, record_kind::ENTER, 0),
                slot(1, 10, 200, 1, record_kind::ENTER, 0),
                slot(1, 10, 300, 1, record_kind::EXIT, 0),
                slot(1, 10, 400, 0, record_kind::EXIT, 0),
            ]),
            0,
        );
        // §8.5：同一个方法的递归是多次调用，不得因为 method_id 相同就合一次。
        assert_eq!(out.events[0].method, out.events[1].method);
        assert_ne!(out.events[0].invocation_id, out.events[1].invocation_id);
        assert_eq!(
            out.events[1].parent_invocation_id,
            Some(out.events[0].invocation_id)
        );
        assert_eq!(out.closed, 2);
    }

    #[test]
    fn a_virtual_thread_and_a_platform_thread_do_not_share_a_stack() {
        // 同一个整数值在两个 id 空间里重号（§25 决策 8），共栈就会凭空造出父子关系。
        let mut norm = Normalizer::new(dictionary(), DropPolicy::default());
        let out = norm.normalize(
            &batch_of(&[
                slot(1, 42, 100, 0, record_kind::ENTER, 0),
                slot(
                    1,
                    42,
                    200,
                    0,
                    record_kind::ENTER,
                    record_flag::VIRTUAL_THREAD,
                ),
            ]),
            0,
        );
        assert_eq!(out.events[0].parent_invocation_id, None);
        assert_eq!(
            out.events[1].parent_invocation_id, None,
            "虚拟线程 42 不得被当成平台线程 42 的上层调用"
        );
        assert_ne!(out.events[0].invocation_id, out.events[1].invocation_id);
        assert!(out.events[0].virtual_thread.is_none());
        assert!(out.events[1].virtual_thread.is_some());
        assert_eq!(norm.open_invocations(), 2, "两个线程各留一帧");
    }

    #[test]
    fn a_completion_of_another_thread_is_not_matched() {
        let mut norm = Normalizer::new(dictionary(), DropPolicy::default());
        let out = norm.normalize(&batch_of(&[enter(1, 1, 100), exit(1, 2, 200)]), 0);
        assert!(
            out.events[1].duration.is_none(),
            "跳线程配对会算出一个根本不存在的耗时"
        );
        assert_eq!(out.incomplete, 1);
        assert_eq!(norm.open_invocations(), 1, "线程 1 的帧仍开着");
    }

    #[test]
    fn finish_labels_every_open_invocation() {
        // §8.6 末句的强制出口：「还在栈上」必须被标成不完整而不是被遗忘。
        let mut norm = Normalizer::new(dictionary(), DropPolicy::default());
        norm.normalize(&batch_of(&[enter(1, 10, 100)]), 0);
        assert_eq!(norm.open_invocations(), 1);
        let labelled = norm.finish(CompletenessTag::TaskCancelled);
        assert_eq!(labelled, 1);
        assert_eq!(norm.open_invocations(), 0);
        assert_eq!(norm.report().incomplete, 1);
        assert_eq!(norm.finish_tag(), Some(CompletenessTag::TaskCancelled));
        // 收尾不是一次新的判定：重复调用不得再计一次不完整。
        assert_eq!(norm.finish(CompletenessTag::TaskCancelled), 0);
        assert_eq!(norm.report().incomplete, 1);
    }

    #[test]
    fn an_over_budget_window_downsamples_instead_of_dropping() {
        let mut norm = Normalizer::new(dictionary(), DropPolicy::with_budget(4, 16));
        let records: Vec<[u8; EVENT_RECORD_BYTES]> = (0..10)
            .map(|index| enter(1, 10, 100 + index * 10))
            .collect();
        let out = norm.normalize(&batch_of(&records), 0);
        assert_eq!(out.decision.every_n, Some(3), "ceil(10 / 4) = 3");
        assert_eq!(out.events.len(), 4, "下标 0/3/6/9 共四条");
        assert_eq!(out.dropped, 6);
        assert_eq!(out.decision.dropped, 6, "计划丢弃数必须与实际丢弃数同源");
        assert!(out.decision.downsampled());
        assert!(out.decision.actions.contains(&DropAction::Downsample));
        assert!(out.decision.actions.contains(&DropAction::CountDropped));
        assert_eq!(norm.report().downsampled_away, 6);
        assert!(norm.is_degraded());
        // §18.3 末句：采样数据必须被明确标为估计值，且分母要跟着走。
        for event in &out.events {
            assert!(event.quality.sampled, "降采样窗口里的事件未标采样");
            assert_eq!(event.quality.sample_every_n, Some(3));
        }
    }

    #[test]
    fn deep_frames_are_the_first_to_go() {
        let mut policy = DropPolicy::with_budget(4, 16);
        policy.keep_depth_ceiling = 2;
        let mut norm = Normalizer::new(dictionary(), policy);
        let shallow: Vec<[u8; EVENT_RECORD_BYTES]> = (0..8)
            .map(|index| slot(1, 10, index, 0, record_kind::ENTER, 0))
            .collect();
        norm.normalize(&batch_of(&shallow), 0);
        assert!(norm.is_degraded(), "第一窗口超预算，应当已判定降级");
        // 第二窗口本身不超限（时钟已跨过窗口），但降级粘性仍在。
        let mixed: Vec<[u8; EVENT_RECORD_BYTES]> = (0..4)
            .map(|index| {
                slot(
                    1,
                    10,
                    2_000 + index,
                    if index % 2 == 0 { 0 } else { 5 },
                    record_kind::ENTER,
                    0,
                )
            })
            .collect();
        let out = norm.normalize(&batch_of(&mixed), 10_000);
        assert_eq!(out.decision.every_n, None, "本窗口 4 条不超 4 的预算");
        assert_eq!(out.dropped, 2, "两条 depth 5 被当低优先级丢掉");
        assert_eq!(norm.report().low_priority_dropped, 2);
        assert!(out.decision.actions.contains(&DropAction::DropLowPriority));
        assert!(
            out.decision
                .disclosure
                .iter()
                .any(|text| text.contains("低优先级")),
            "丢了低优先级却没披露理由"
        );
        // `MethodEvent` 没有 depth 字段（§8.1 十字段里没有它），因此只能从「留下的是谁」
        // 反证：保留下来的时间戳恰好是两条 depth 0 的，depth 5 的两条一个不剩。
        let kept: Vec<i64> = out
            .events
            .iter()
            .map(|event| event.timestamp.mono.0)
            .collect();
        assert_eq!(kept, vec![2_000, 2_002], "深栈帧混进了保留集");
    }

    #[test]
    fn an_overflow_degrades_the_collector_and_says_so() {
        let mut norm = Normalizer::new(dictionary(), DropPolicy::with_budget(100, 8));
        let out = norm.normalize(
            &batch_of(&[slot(
                1,
                10,
                100,
                0,
                record_kind::ENTER,
                record_flag::RING_WRAPPED,
            )]),
            0,
        );
        assert_eq!(norm.report().overflow, 1);
        assert!(out.decision.actions.contains(&DropAction::DegradeCollector));
        assert!(out
            .decision
            .disclosure
            .iter()
            .any(|text| text.contains("溢出")));
        assert_eq!(norm.policy().capacity, 8, "溢出不得让缓冲扩容");
        assert!(norm.policy().capacity_is_bounded());
    }

    #[test]
    fn repeated_overflow_asks_for_a_probe_stop() {
        let mut policy = DropPolicy::with_budget(100, 8);
        policy.stop_after_overflows = 3;
        let mut norm = Normalizer::new(dictionary(), policy);
        assert!(norm.wants_probe_stop().is_none());
        for index in 0..3 {
            let out = norm.normalize(
                &batch_of(&[slot(
                    1,
                    10,
                    index,
                    0,
                    record_kind::ENTER,
                    record_flag::RING_WRAPPED,
                )]),
                index,
            );
            if index < 2 {
                assert!(
                    !out.decision.actions.contains(&DropAction::StopProbes),
                    "刚溢出一次就停探针会把一个尖峰当成事故"
                );
            }
        }
        assert_eq!(norm.report().overflow, 3);
        assert_eq!(norm.wants_probe_stop(), Some(StopCause::BudgetExceeded));
        assert!(norm.report().stop_demands >= 1);
    }

    #[test]
    fn a_zero_budget_window_keeps_nothing_and_says_so() {
        // 预算为零不是「不限」：`index % u64::MAX == 0` 会留下第 0 条，
        // 而披露文案已经断言「本窗口全部丢弃」——两者矛盾就是报告失真。
        let mut norm = Normalizer::new(dictionary(), DropPolicy::with_budget(0, 16));
        let records: Vec<[u8; EVENT_RECORD_BYTES]> =
            (0..3).map(|index| enter(1, 10, 100 + index)).collect();
        let out = norm.normalize(&batch_of(&records), 1_000);
        assert_eq!(out.decision.every_n, Some(DROP_EVERYTHING));
        assert!(
            out.events.is_empty(),
            "零预算还留下第 0 条就与实际丢弃数不同源"
        );
        assert_eq!(out.dropped, 3);
        assert_eq!(out.decision.dropped, 3, "计划丢弃数必须与实际丢弃数同源");
        assert!(norm.is_degraded());
        assert_eq!(
            norm.open_invocations(),
            0,
            "被丢弃的进入事件不得留下悬空栈帧"
        );
        assert_eq!(norm.report().downsampled_away, 3);
        assert!(out
            .decision
            .disclosure
            .iter()
            .any(|text| text.contains("事件预算为零")));
    }

    #[test]
    fn every_dropped_event_leaves_a_count_and_a_reason() {
        // §13.4 第 3 条「每条记录都有下落」的机器可判形式：
        // 丢弃不并进 §19.3 的计账，`is_balanced` 就会在任何一次降采样后永远为假。
        let mut norm = Normalizer::new(dictionary(), DropPolicy::with_budget(2, 16));
        let records: Vec<[u8; EVENT_RECORD_BYTES]> =
            (0..5).map(|index| enter(1, 10, 100 + index * 10)).collect();
        let out = norm.normalize(&batch_of(&records), 1_000);
        assert_eq!(norm.report().received, 5);
        assert_eq!(norm.report().decoded, 5);
        assert_eq!(norm.report().rejected, 0, "解码失败与丢弃是两笔账");
        assert_eq!(
            out.dropped + out.events.len(),
            norm.report().decoded as usize,
            "留下的加上丢掉的必须等于解码成功的"
        );
        let result = out.to_process_result();
        assert_eq!(result.accepted, out.events.len());
        assert_eq!(result.rejected, out.rejected.len() + out.dropped);
        assert!(result.is_balanced(5), "丢弃没并进计账就永远不平衡");
        assert!(result
            .rejection_reasons
            .iter()
            .any(|text| text.starts_with("DROPPED:")));
        assert!(out.decision.actions.contains(&DropAction::CountDropped));
    }

    #[test]
    fn dropping_is_preferred_over_growing_the_buffer() {
        // §13.4 末句：不能为了保证所有事件都被记录而无限扩大缓冲区。
        let mut norm = Normalizer::new(dictionary(), DropPolicy::with_budget(2, 8));
        let records: Vec<[u8; EVENT_RECORD_BYTES]> =
            (0..6).map(|index| enter(1, 10, i64::from(index))).collect();
        for round in 0..20 {
            norm.normalize(&batch_of(&records), i64::from(round) * 2_000);
            assert_eq!(norm.policy().capacity, 8, "溢出压力不得让缓冲扩容");
            assert!(norm.policy().capacity_is_bounded());
        }
        assert!(norm.report().dropped >= 20);
        // 0 容量是被钳到 1 而不是被拒绝：拒绝会让上层拿不到任何可用策略。
        assert_eq!(DropPolicy::with_budget(1, 0).capacity, 1);
    }

    #[test]
    fn the_window_opens_at_a_real_reading_of_zero() {
        // 单调时钟完全可以从 0 起读；拿 0 当「窗口未开启」哨兵会让首窗口的
        // elapsed 永远算不出来，于是观测计数永不归零、平稳流量被判成持续超限。
        let mut norm = Normalizer::new(dictionary(), DropPolicy::with_budget(4, 16));
        let records: Vec<[u8; EVENT_RECORD_BYTES]> =
            (0..3).map(|index| enter(1, 10, i64::from(index))).collect();
        norm.normalize(&batch_of(&records), 0);
        assert_eq!(norm.window().started_at_millis, 0, "首窗口应当在 0 点开启");
        assert_eq!(norm.window().observed, 3);
        norm.normalize(&batch_of(&records), 500);
        assert_eq!(norm.window().observed, 6, "未跨窗口的两次调用应当累加");
        norm.normalize(&batch_of(&records), 5_000);
        assert_eq!(norm.window().started_at_millis, 5_000);
        assert_eq!(norm.window().observed, 3, "跨窗口必须归零");
    }

    #[test]
    fn the_process_result_names_each_rejection_by_index_and_label() {
        // 拒收原因必须能回查到具体那一条记录：只有计数就等于无法复核。
        let mut norm = Normalizer::new(dictionary(), DropPolicy::default());
        let out = norm.normalize(&batch_of(&[enter(1, 10, 100), enter(7, 10, 200)]), 0);
        assert_eq!(out.rejected.len(), 1);
        assert_eq!(out.rejected[0].reason, RejectReason::UnknownMethod);
        assert_eq!(out.rejected[0].index, 1);
        let result = out.to_process_result();
        assert_eq!(result.rejection_reasons[0], "1:UNKNOWN_METHOD");
        assert_eq!(result.accepted, 1);
        assert_eq!(result.rejected, 1);
        assert!(result.is_balanced(2));
        assert_eq!(
            norm.dictionary().unknown_hits(),
            1,
            "查不到的次数要能被审计回查"
        );
        assert_eq!(norm.report().rejected, 1);
        assert!(
            out.decision.disclosure.is_empty(),
            "拒收不是丢弃，不该编出丢弃披露"
        );
    }

    #[test]
    fn a_drop_is_reported_as_a_count_never_as_a_payload() {
        // §17.2：丢弃说明只能给「丢了多少、按哪条策略丢」，
        // 把被丢事件的方法名与线程号抄进披露文本等于绕过了禁止采集项。
        let mut norm = Normalizer::new(dictionary(), DropPolicy::with_budget(2, 16));
        let records: Vec<[u8; EVENT_RECORD_BYTES]> = (0..5)
            .map(|index| slot(1, 4242, 100 + index * 10, 0, record_kind::ENTER, 0))
            .collect();
        let out = norm.normalize(&batch_of(&records), 1_000);
        assert!(out.dropped > 0, "夹具必须真的触发丢弃");
        let text = format!(
            "{}\n{:?}\n{:?}",
            out.decision.disclosure.join("\n"),
            out.rejected,
            out.to_process_result()
        );
        assert!(!text.contains("createOrder"), "披露文本抄进了方法身份");
        assert!(!text.contains("OrderService"), "披露文本泄漏了类名");
        assert!(!text.contains("4242"), "披露文本抄进了线程号");
    }
}
