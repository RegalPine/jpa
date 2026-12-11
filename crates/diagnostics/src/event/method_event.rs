//! `event::method_event` —— 方法事件本体（`JPA-05-002 §19.1` 的 `event/method_event.rs`，
//! 正文依据 §8.1 / §8.2 / §8.6 / §9.1 / §17.1 / §19.3）。
//!
//! # 十四字段是闭合集合，不是起点
//!
//! §8.1 用树形图列了 14 项，§17.1 又给了一份「默认只采集」的六项清单，两者的交集
//! 就是本类型允许的线上形状。用例 [`the_wire_shape_is_exactly_the_fourteen_spec_fields`]
//! 把序列化的键集合与 14 项**逐字对账**：任何人想加一个 `args` 或 `return_value`，
//! 不需要读规范条文就会看到红。这比注释可靠——注释不会因字段增删而失效。
//!
//! # §17.2 的禁止项一律不落地为字段
//!
//! 方法参数、返回值、完整对象内容、请求正文、认证令牌、密码、敏感异常消息、用户
//! 个人信息——这八项在本类型里**没有对应的 `Option` 字段**。留一个 `Option` 就等于
//! 留一条「只要调用方愿意就能填上」的路径，而 §23.4 要验的正是「不允许默认采集」
//! 与「敏感信息不会进入普通事件数据」。异常类名的采集需要 §17.3 的
//! `METHOD_TRACE_SENSITIVE`，其开通与审计在 [`crate::audit`]，不在事件层。
//!
//! # 为什么 Invocation ID 不是 `Option`
//!
//! §8.3「每次方法调用必须具有独立 Invocation ID」是无条件句。JVMTI 的原始记录里
//! 确实没有这个号（`planning::budget::EVENT_RECORD_BYTES` 的字段清单可证），
//! 但那属于**采集侧缺项**，由 [`crate::ingestion`] 的重建器补号；到了本类型这一层
//! 就必须在构造时给出，否则「没有 id 的事件」会以合法形态流入下游分析引擎。

use std::sync::atomic::{AtomicU64, Ordering};

use jpa_domain::method::MethodIdentity;
use jpa_kernel::{EventId, JvmInstanceId};
use serde::{Deserialize, Serialize};

use crate::async_context::TraceContext;
use crate::event::invocation::InvocationId;
use crate::probe::ProbeId;
use crate::TraceError;

/// §8.1 的字段数（守护用例与追溯矩阵引用它，不在多处写死 14）。
pub const EVENT_FIELD_COUNT: usize = 14;

/// §8.2 事件类型（六个词逐字，第七个是本层的读不回兜底）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MethodEventType {
    /// 方法进入
    MethodEnter,
    /// 方法正常退出
    MethodExit,
    /// 方法异常退出
    MethodException,
    /// 方法耗时（聚合后的耗时事件，非单次进入/退出）
    MethodDuration,
    /// 一次调用关系（调用方 → 被调方）
    MethodCall,
    /// 上下文关联事件（异步链路的连接记录，§11.3）
    MethodContextLink,
    /// 读不回：不得冒充前六类
    #[default]
    #[serde(other)]
    Unrecognized,
}

impl MethodEventType {
    /// §8.2 的六类（不含兜底）。
    pub const SPEC_TAGS: [&'static str; 6] = [
        "METHOD_ENTER",
        "METHOD_EXIT",
        "METHOD_EXCEPTION",
        "METHOD_DURATION",
        "METHOD_CALL",
        "METHOD_CONTEXT_LINK",
    ];

    /// 全 list（7 值）。
    pub const ALL: [MethodEventType; 7] = [
        MethodEventType::MethodEnter,
        MethodEventType::MethodExit,
        MethodEventType::MethodException,
        MethodEventType::MethodDuration,
        MethodEventType::MethodCall,
        MethodEventType::MethodContextLink,
        MethodEventType::Unrecognized,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            MethodEventType::MethodEnter => "METHOD_ENTER",
            MethodEventType::MethodExit => "METHOD_EXIT",
            MethodEventType::MethodException => "METHOD_EXCEPTION",
            MethodEventType::MethodDuration => "METHOD_DURATION",
            MethodEventType::MethodCall => "METHOD_CALL",
            MethodEventType::MethodContextLink => "METHOD_CONTEXT_LINK",
            MethodEventType::Unrecognized => "UNRECOGNIZED",
        }
    }

    /// 反查标签。
    pub fn parse(text: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|kind| kind.label() == text)
            .unwrap_or(MethodEventType::Unrecognized)
    }

    /// 是否为一次调用的**结束**观测（正常或异常）。§25 决策 9 要求两者可区分，
    /// 因此这里是一个集合而不是一个值。
    #[must_use]
    pub const fn is_completion(self) -> bool {
        matches!(
            self,
            MethodEventType::MethodExit | MethodEventType::MethodException
        )
    }

    /// 把 §20.1 的请求类别折算成 §8.2 的事件类别。
    ///
    /// 两套词表必须分开：请求侧只有三个词（ENTRY/EXIT/EXCEPTION），而事件侧还有
    /// 三类派生事件。把请求词直接当枚举值存下来，就会出现「请求了 DURATION」这种
    /// 规范里不存在的组合。
    #[must_use]
    pub const fn from_request_kind(kind: crate::probe::MethodEventKind) -> Option<Self> {
        match kind {
            crate::probe::MethodEventKind::Entry => Some(MethodEventType::MethodEnter),
            crate::probe::MethodEventKind::Exit => Some(MethodEventType::MethodExit),
            crate::probe::MethodEventKind::Exception => Some(MethodEventType::MethodException),
            crate::probe::MethodEventKind::Unknown => None,
        }
    }

    /// 反查请求类别（派生事件没有对应的请求词，返回 `None`）。
    #[must_use]
    pub const fn request_kind(self) -> Option<crate::probe::MethodEventKind> {
        match self {
            MethodEventType::MethodEnter => Some(crate::probe::MethodEventKind::Entry),
            MethodEventType::MethodExit => Some(crate::probe::MethodEventKind::Exit),
            MethodEventType::MethodException => Some(crate::probe::MethodEventKind::Exception),
            _ => None,
        }
    }

    /// 是否属于 §18.4 交给 JPA-04-008 的分析型事件（不是原始进入/退出）。
    #[must_use]
    pub const fn is_derived(self) -> bool {
        matches!(
            self,
            MethodEventType::MethodDuration
                | MethodEventType::MethodCall
                | MethodEventType::MethodContextLink
        )
    }
}

/// 执行状态（§8.1 的 `Completion Status`；§18.2 同名字段）。
///
/// §8 没有给这个字段的取值表，故本层定名（偏差登记见 P7 入口文档）：三个正式值
/// 正好对应 §8.2 的前三类事件，`Unknown` 兼作 `#[serde(other)]` 兜底。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CompletionStatus {
    /// 正常返回
    Returned,
    /// 抛出异常（§9.6：异常退出同样必须有结束时间）
    Threw,
    /// 只见进入、尚未见结束：这是**观测状态**而不是结论，结论见 [`CompletenessTag`]
    Pending,
    /// 读不回
    #[default]
    #[serde(other)]
    Unknown,
}

impl CompletionStatus {
    /// 三个正式值。
    pub const SPEC_TAGS: [&'static str; 3] = ["RETURNED", "THREW", "PENDING"];

    /// 全 list（4 值）。
    pub const ALL: [CompletionStatus; 4] = [
        CompletionStatus::Returned,
        CompletionStatus::Threw,
        CompletionStatus::Pending,
        CompletionStatus::Unknown,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            CompletionStatus::Returned => "RETURNED",
            CompletionStatus::Threw => "THREW",
            CompletionStatus::Pending => "PENDING",
            CompletionStatus::Unknown => "UNKNOWN",
        }
    }
}

/// §8.6 事件完整性标签（五个词逐字 + 兜底）。
///
/// 这五个值存在的全部理由是 §8.6 末句：「不得直接将缺失退出事件视为方法正常完成」。
/// 因此本层把它们放在 [`DataQuality`] 里而不是塞进 [`CompletionStatus`]——
/// 「没等到退出」与「正常完成」必须在类型上就不可互换。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CompletenessTag {
    /// 进入有、退出缺，且没有其他解释：一次未闭合的调用
    IncompleteInvocation,
    /// 线程在退出事件之前终止
    ThreadTerminated,
    /// 缓冲溢出导致退出事件被丢弃（§13.4）
    BufferDropped,
    /// 任务取消导致后续事件不再产生（§23.4 第 5 项）
    TaskCancelled,
    /// 确实无法判定完成状态
    UnknownCompletion,
    /// 读不回：不得当成上面五种标签之一，也不得当成「完整」
    #[default]
    #[serde(other)]
    Unlabelled,
}

impl CompletenessTag {
    /// §8.6 的五种标签（不含兜底）。
    pub const SPEC_TAGS: [&'static str; 5] = [
        "INCOMPLETE_INVOCATION",
        "THREAD_TERMINATED",
        "BUFFER_DROPPED",
        "TASK_CANCELLED",
        "UNKNOWN_COMPLETION",
    ];

    /// 全 list（6 值）。
    pub const ALL: [CompletenessTag; 6] = [
        CompletenessTag::IncompleteInvocation,
        CompletenessTag::ThreadTerminated,
        CompletenessTag::BufferDropped,
        CompletenessTag::TaskCancelled,
        CompletenessTag::UnknownCompletion,
        CompletenessTag::Unlabelled,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            CompletenessTag::IncompleteInvocation => "INCOMPLETE_INVOCATION",
            CompletenessTag::ThreadTerminated => "THREAD_TERMINATED",
            CompletenessTag::BufferDropped => "BUFFER_DROPPED",
            CompletenessTag::TaskCancelled => "TASK_CANCELLED",
            CompletenessTag::UnknownCompletion => "UNKNOWN_COMPLETION",
            CompletenessTag::Unlabelled => "UNLABELLED",
        }
    }

    /// 反查标签。
    pub fn parse(text: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|tag| tag.label() == text)
            .unwrap_or(CompletenessTag::Unlabelled)
    }

    /// 该标签是否指明「数据丢了」（三类丢弃/终止），影响 §18.3 的指标可信度。
    #[must_use]
    pub const fn indicates_data_loss(self) -> bool {
        matches!(
            self,
            CompletenessTag::ThreadTerminated
                | CompletenessTag::BufferDropped
                | CompletenessTag::TaskCancelled
        )
    }
}

/// 时钟来源（§9.2 的判据载体）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ClockSource {
    /// JVM 单调时钟（`System.nanoTime()` 一类）：可用于算耗时
    Monotonic,
    /// 原始记录的单调纳秒槽位（agent 环形缓冲的 `timestamp_nanos`）
    MonotonicNanos,
    /// 墙上时钟：可展示、**不可**用于算耗时（§9.2 禁令）
    WallClock,
    /// 未声明来源：与 `WallClock` 同等对待，不得默认放行
    #[default]
    #[serde(other)]
    Unknown,
}

impl ClockSource {
    /// 该时钟是否允许用于计算 Duration（§9.2 的机器可判形式）。
    #[must_use]
    pub const fn may_measure_duration(self) -> bool {
        matches!(self, ClockSource::Monotonic | ClockSource::MonotonicNanos)
    }

    /// 该时钟的读数换成毫秒需要除以多少。
    ///
    /// 存在的全部理由：[`MonotonicMillis`] 的数值单位由时钟决定（见其字段注释），
    /// 而 [`MeasuredDuration::millis`] 永远是毫秒。少了这一步换算，来自 agent
    /// 环形缓冲（纳秒）的耗时会被放大一百万倍写进报告——这不会报错，只会算错。
    #[must_use]
    pub const fn nanos_per_unit(self) -> i64 {
        match self {
            ClockSource::MonotonicNanos => 1_000_000,
            _ => 1,
        }
    }
}

/// 单调时刻。
///
/// 单位由 [`ClockSource`] 区分（`Monotonic` 为毫秒、`MonotonicNanos` 为纳秒），
/// 因此本类型不自带单位——自带单位的写法会让「同一条记录里两个字段单位不同」
/// 这种错误失去被编译期发现的可能。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct MonotonicMillis(pub i64);

impl MonotonicMillis {
    /// 与更早时刻的间隔（负值截断为零：时钟回拨不该产出负耗时）。
    #[must_use]
    pub const fn elapsed_since(self, earlier: MonotonicMillis) -> i64 {
        let delta = self.0 - earlier.0;
        if delta < 0 {
            0
        } else {
            delta
        }
    }
}

/// 一次事件的时刻（§8.1 的 `Event Timestamp`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventTimestamp {
    /// 单调时钟读数
    pub mono: MonotonicMillis,
    /// 墙上时钟读数（仅用于与人读时间轴对齐，不参与耗时计算）
    pub wall_unix_millis: Option<i64>,
    /// 单调读数的来源
    pub clock: ClockSource,
}

impl EventTimestamp {
    /// 只有墙上时钟可用时的构造：时刻可以记录，但耗时判定必须失效。
    #[must_use]
    pub fn wall_clock_only(wall_unix_millis: i64) -> Self {
        Self {
            mono: MonotonicMillis(wall_unix_millis),
            wall_unix_millis: Some(wall_unix_millis),
            clock: ClockSource::WallClock,
        }
    }

    /// 是否可用于计算 Duration（§9.2）。
    #[must_use]
    pub const fn may_measure(&self) -> bool {
        self.clock.may_measure_duration()
    }
}

/// 时间语义（§9.1 的五种逐项 + 兜底）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TimeSemantic {
    /// Wall-clock Duration：V1.0 普通探针唯一实测的语义（§9.1 末句）
    WallClock,
    /// CPU Time：普通方法探针测不出，必须有 Profiler 或线程 CPU 机制（§9.4）
    CpuTime,
    /// Queue Wait：排队等待（§11.4 由异步上下文给出）
    QueueWait,
    /// Lock Wait：锁等待
    LockWait,
    /// I/O Wait：I/O 等待
    IoWait,
    /// 未声明
    #[default]
    #[serde(other)]
    Unknown,
}

impl TimeSemantic {
    /// §9.1 的五种语义（不含兜底）。
    pub const SPEC_TAGS: [&'static str; 5] = [
        "WALL_CLOCK",
        "CPU_TIME",
        "QUEUE_WAIT",
        "LOCK_WAIT",
        "IO_WAIT",
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            TimeSemantic::WallClock => "WALL_CLOCK",
            TimeSemantic::CpuTime => "CPU_TIME",
            TimeSemantic::QueueWait => "QUEUE_WAIT",
            TimeSemantic::LockWait => "LOCK_WAIT",
            TimeSemantic::IoWait => "IO_WAIT",
            TimeSemantic::Unknown => "UNKNOWN",
        }
    }

    /// 是否为 V1.0 普通探针可实测的语义。
    #[must_use]
    pub const fn is_measured_in_v1(self) -> bool {
        matches!(self, TimeSemantic::WallClock)
    }
}

/// 一次耗时测量（§9.3 `Duration = EndMonotonicTime - StartMonotonicTime`）。
///
/// `estimated` 位的来源是 §18.3 末句「采样数据必须明确标记为估计值」与 §9.4 的
/// 「应明确估计误差」：一个 CPU Time 语义的耗时**必然**是估计值，类型上不给它
/// `false` 的余地（见 [`MeasuredDuration::cpu_time`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MeasuredDuration {
    /// 毫秒
    pub millis: i64,
    /// 属于哪一种时间语义
    pub semantic: TimeSemantic,
    /// 是否为估计值
    pub estimated: bool,
    /// 测量来源（时钟或机制说明，必须能回查依据）
    pub source: ClockSource,
}

impl MeasuredDuration {
    /// §9.3 的标准差值：两侧时钟必须可用于测耗时，否则返回 `None`（**不返回 0**）。
    ///
    /// 返回值一律折算到毫秒（[`ClockSource::nanos_per_unit`]）；不足一毫秒的差值
    /// 截断为 `0`，因此 `millis == 0` 的含义是「亚毫秒」而不是「瞬时返回」。
    #[must_use]
    pub fn from_monotonic(start: EventTimestamp, end: EventTimestamp) -> Option<Self> {
        if !start.may_measure() || !end.may_measure() || start.clock != end.clock {
            return None;
        }
        Some(Self {
            millis: end.mono.elapsed_since(start.mono) / end.clock.nanos_per_unit(),
            semantic: TimeSemantic::WallClock,
            estimated: false,
            source: end.clock,
        })
    }

    /// 来自 Profiler / 线程 CPU 机制的 CPU Time：一律标为估计值（§9.4）。
    #[must_use]
    pub fn cpu_time(millis: i64) -> Self {
        Self {
            millis,
            semantic: TimeSemantic::CpuTime,
            estimated: true,
            source: ClockSource::Unknown,
        }
    }
}

/// 线程身份（§8.1 的 `Thread Identity`）。
///
/// `os_thread_id` 取 JVMTI `GetThreadLocalStorage`/`thread_id` 一系的整数值，
/// **不是** Java `Thread.getId()` 的复用号：虚拟线程与平台线程的 id 空间会重号
/// （§25 决策 8 要求分离建模，故虚拟侧身份另用 [`VirtualThreadIdentity`]）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ThreadIdentity {
    /// 操作系统线程号
    pub os_thread_id: u64,
    /// 线程名（可空：agent 未取到名字时不得用 id 顶替，否则审计里出现假名字）
    pub name: Option<String>,
    /// 承载该虚拟线程的平台线程（§21.3 的「线程切换」证据）
    pub carrier_thread_id: Option<u64>,
}

impl ThreadIdentity {
    /// 平台线程。
    #[must_use]
    pub fn platform(os_thread_id: u64, name: Option<String>) -> Self {
        Self {
            os_thread_id,
            name,
            carrier_thread_id: None,
        }
    }

    /// 虚拟线程：虚拟身份与 carrier 分离记录（§25 决策 8）。
    #[must_use]
    pub fn virtual_thread(
        virtual_thread_id: u64,
        carrier_thread_id: u64,
        name: Option<String>,
    ) -> Self {
        Self {
            os_thread_id: virtual_thread_id,
            name,
            carrier_thread_id: Some(carrier_thread_id),
        }
    }

    /// 是否为虚拟线程身份（carrier 存在即为虚拟侧）。
    #[must_use]
    pub const fn is_virtual(&self) -> bool {
        self.carrier_thread_id.is_some()
    }
}

/// 虚拟线程身份（§8.1 的 `Virtual Thread Identity`；§25 决策 8）。
///
/// 与 [`ThreadIdentity::virtual_thread`] 的关系是「一份事实的两个视图」：本类型
/// 是 §8.1 明确列出的独立字段，因为**未挂载的虚拟线程没有 carrier**，
/// 用 `carrier: Option` 的 `ThreadIdentity` 表达就会把「虚拟线程」与「平台线程」
/// 混在同一个 `os_thread_id` 空间里。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VirtualThreadIdentity {
    /// 虚拟线程号
    pub virtual_thread_id: u64,
    /// 观测到的 carrier（`None` = 未挂载或不可观测）
    pub carrier: Option<u64>,
}

impl VirtualThreadIdentity {
    /// carrier 是否已知。
    #[must_use]
    pub const fn has_carrier(&self) -> bool {
        self.carrier.is_some()
    }
}

/// 数据质量（§8.1 的 `Data Quality`；取值依据 §8.6 与 §21.4 的七条提示）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct DataQuality {
    /// §8.6 完整性标签（`None` = 完整闭合，**必须**能与「没判过」区分开，
    /// 因此配合 [`DataQuality::assessed`]）
    pub completeness: Option<CompletenessTag>,
    /// 完整性是否真的判定过（`false` 时上面的 `None` 表示「没判」而不是「完整」）
    pub assessed: bool,
    /// §21.4 第 1/2 条：是否采样 + 采样率分母（`every_n`，`None` = 未采样）
    pub sampled: bool,
    pub sample_every_n: Option<u64>,
    /// §21.4 第 3 条：本事件之前已丢弃的事件数（§13.6 `Dropped Event Count`）
    pub dropped_before: u64,
    /// §21.4 第 5 条：异步关联缺失
    pub async_link_missing: bool,
    /// §21.4 第 6 条：时间精度不足（例如只有毫秒粒度的墙上时钟）
    pub coarse_clock: bool,
    /// §21.4 第 7 条：采集器降级中
    pub collector_degraded: bool,
}

impl DataQuality {
    /// 一条完整闭合的事件（`assessed = true` 且无标签）。
    #[must_use]
    pub const fn complete() -> Self {
        Self {
            completeness: None,
            assessed: true,
            sampled: false,
            sample_every_n: None,
            dropped_before: 0,
            async_link_missing: false,
            coarse_clock: false,
            collector_degraded: false,
        }
    }

    /// 尚未判定完整性的事件（用于刚构造出来的进入事件）。
    #[must_use]
    pub const fn unassessed() -> Self {
        Self {
            completeness: None,
            assessed: false,
            sampled: false,
            sample_every_n: None,
            dropped_before: 0,
            async_link_missing: false,
            coarse_clock: false,
            collector_degraded: false,
        }
    }

    /// 按 §8.6 打标（打标即视为已判定）。
    #[must_use]
    pub const fn with_completeness(mut self, tag: CompletenessTag) -> Self {
        self.completeness = Some(tag);
        self.assessed = true;
        self
    }

    /// 是否可作为事实参与指标计算（§21.4 末句「不能将不完整调用树呈现为完整事实」）。
    #[must_use]
    pub fn is_assertable(&self) -> bool {
        self.assessed
            && self.completeness.is_none()
            && !self.sampled
            && !self.async_link_missing
            && !self.collector_degraded
    }

    /// 人读缺失原因清单（CLI 与报告的 §21.4 提示直接用，不再各自拼一遍）。
    #[must_use]
    pub fn disclosure(&self) -> Vec<&'static str> {
        let mut items = Vec::new();
        if !self.assessed {
            items.push("COMPLETENESS_NOT_ASSESSED");
        }
        if self.sampled {
            items.push("SAMPLED");
        }
        if self.dropped_before > 0 {
            items.push("EVENTS_DROPPED");
        }
        if self.async_link_missing {
            items.push("ASYNC_LINK_MISSING");
        }
        if self.coarse_clock {
            items.push("COARSE_CLOCK");
        }
        if self.collector_degraded {
            items.push("COLLECTOR_DEGRADED");
        }
        if let Some(tag) = self.completeness {
            items.push(tag.label());
        }
        items
    }
}

/// §8.1 的方法事件（14 字段逐字对齐）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MethodEvent {
    /// 1. Event ID
    pub event_id: EventId,
    /// 2. Event Type
    pub event_type: MethodEventType,
    /// 3. Probe ID
    pub probe_id: ProbeId,
    /// 4. JVM Instance ID
    pub jvm_instance_id: JvmInstanceId,
    /// 5. Method Identity
    pub method: MethodIdentity,
    /// 6. Invocation ID（§8.3：每次调用独立，故非 `Option`）
    pub invocation_id: InvocationId,
    /// 7. Parent Invocation ID（根调用没有父，`None` 是合法结论而不是缺数据）
    pub parent_invocation_id: Option<InvocationId>,
    /// 8. Thread Identity
    pub thread: ThreadIdentity,
    /// 9. Virtual Thread Identity（平台线程为 `None`，§25 决策 8 分离建模）
    pub virtual_thread: Option<VirtualThreadIdentity>,
    /// 10. Trace Context
    pub trace: Option<TraceContext>,
    /// 11. Event Timestamp
    pub timestamp: EventTimestamp,
    /// 12. Duration（进入事件没有耗时，故 `Option`；§9.6 异常退出**必须**有）
    pub duration: Option<MeasuredDuration>,
    /// 13. Completion Status
    pub completion: CompletionStatus,
    /// 14. Data Quality
    pub quality: DataQuality,
}

impl MethodEvent {
    /// 构造一条事件：§8.1 的必填项一次给齐。
    ///
    /// 参数多达十个，这是刻意的——把「有 id 没质量标记」的半成品事件留在类型系统里，
    /// 比让调用方分两步填更容易出事（§19.3 的 trait 收到的就是成品批次）。
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn new(
        event_type: MethodEventType,
        probe_id: ProbeId,
        jvm_instance_id: JvmInstanceId,
        method: MethodIdentity,
        invocation_id: InvocationId,
        parent_invocation_id: Option<InvocationId>,
        thread: ThreadIdentity,
        timestamp: EventTimestamp,
        completion: CompletionStatus,
        quality: DataQuality,
    ) -> Self {
        Self {
            event_id: EventId::new(),
            event_type,
            probe_id,
            jvm_instance_id,
            method,
            invocation_id,
            parent_invocation_id,
            thread,
            virtual_thread: None,
            trace: None,
            timestamp,
            duration: None,
            completion,
            quality,
        }
    }

    /// 该事件的耗时是否可信（时长存在、来源是单调时钟、未被标为估计）。
    #[must_use]
    pub fn duration_is_trustworthy(&self) -> bool {
        self.duration
            .as_ref()
            .is_some_and(|value| value.source.may_measure_duration() && !value.estimated)
    }

    /// 是否为一次未闭合的调用（§8.6 的禁令落点：`Pending` 或带完整性标签）。
    #[must_use]
    pub fn is_incomplete(&self) -> bool {
        self.completion == CompletionStatus::Pending
            || self.quality.completeness.is_some()
            || !self.quality.assessed
    }
}

/// `process` 的返回（§19.3 列了签名未给形状，故本层定名并逐字对齐 §13.6 的可靠性口径）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EventProcessResult {
    /// 收下并纳入台账的事件数
    pub accepted: usize,
    /// 本批新开出的调用数
    pub invocations_opened: usize,
    /// 本批闭合的调用数（正常或异常）
    pub invocations_closed: usize,
    /// 本批判定为不完整的调用数（§8.6）
    pub incomplete: usize,
    /// 本批新建的调用关系数（§10.3）
    pub relations_built: usize,
    /// 被拒收的事件数（身份不可采信等）
    pub rejected: usize,
    /// 拒收原因清单（必须可回查，不得只留一个计数）
    pub rejection_reasons: Vec<String>,
}

impl EventProcessResult {
    /// 收下的事件是否等于处理总数（用于批次完整性自检）。
    #[must_use]
    pub fn is_balanced(&self, batch_len: usize) -> bool {
        self.accepted + self.rejected == batch_len
    }
}

/// §19.3 的第四个核心 trait（原文签名一字不差）。
///
/// 计划 §Stage 7 只点名了前三个 trait，本层按 §19.3 的**四个**实现（偏差登记为
/// 「超集实现」）：少了它，事件批次就没有规范的接收入口，`ingestion` 只能自造
/// 一个签名不同的方法名，那才是真正偏离 §19.3。
pub trait MethodEventProcessor {
    /// 处理一批方法事件。
    fn process(&self, events: &[MethodEvent]) -> Result<EventProcessResult, TraceError>;
}

/// 事件序号发生器（§13.6 `Event Sequence` 的 Rust 侧落点）。
///
/// 用原子而不是 `&mut self`：`MethodEventProcessor::process` 的签名是 `&self`，
/// 序号必须能在不改签名的前提下保持单调，而「序号重复」会让丢弃检测失效。
#[derive(Debug, Default)]
pub struct EventSequence(AtomicU64);

impl EventSequence {
    /// 取下一个序号（从 1 起，0 保留给「无序号」）。
    #[must_use]
    pub fn next(&self) -> u64 {
        self.0.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// 当前已发序号。
    #[must_use]
    pub fn current(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::MethodEventKind;
    use jpa_domain::class::ClassIdentity;
    use jpa_kernel::JvmInstanceId;

    fn instance() -> JvmInstanceId {
        JvmInstanceId::parse("01a241da-44cf-71d8-a355-1ee70e81f7db").expect("固定 UUID")
    }

    fn method() -> MethodIdentity {
        MethodIdentity {
            class_identity: ClassIdentity {
                jvm_instance_id: instance(),
                class_loader_id: None,
                internal_name: "com/example/OrderService".to_string(),
                definition_version: Some(1),
            },
            name: "createOrder".to_string(),
            descriptor: Some("(Lcom/example/Order;)V".to_string()),
        }
    }

    fn mono(millis: i64) -> EventTimestamp {
        EventTimestamp {
            mono: MonotonicMillis(millis),
            wall_unix_millis: Some(1_700_000_000_000 + millis),
            clock: ClockSource::Monotonic,
        }
    }

    fn event(event_type: MethodEventType) -> MethodEvent {
        MethodEvent::new(
            event_type,
            ProbeId::new("probe-1"),
            instance(),
            method(),
            InvocationId(1),
            None,
            ThreadIdentity::platform(42, Some("main".to_string())),
            mono(10),
            if event_type == MethodEventType::MethodEnter {
                CompletionStatus::Pending
            } else {
                CompletionStatus::Returned
            },
            DataQuality::complete(),
        )
    }

    #[test]
    fn the_wire_shape_is_exactly_the_fourteen_spec_fields() {
        // §8.1 的 14 字段逐个对账。加字段（尤其 §17.2 禁止项）会立刻红在这里。
        let json = serde_json::to_value(event(MethodEventType::MethodEnter)).expect("序列化");
        let object = json.as_object().expect("对象形状");
        let keys: Vec<&String> = object.keys().collect();
        let expected = [
            "event_id",
            "event_type",
            "probe_id",
            "jvm_instance_id",
            "method",
            "invocation_id",
            "parent_invocation_id",
            "thread",
            "virtual_thread",
            "trace",
            "timestamp",
            "duration",
            "completion",
            "quality",
        ];
        assert_eq!(object.len(), EVENT_FIELD_COUNT, "字段数必须等于 §8.1 的 14");
        for field in expected {
            assert!(
                keys.iter().any(|key| key.as_str() == field),
                "缺字段 {field}"
            );
        }
    }

    #[test]
    fn no_forbidden_payload_field_can_appear_on_an_event() {
        // §17.2 八项禁止采集：不是「默认为空」而是「没有这个位置」。
        let text = serde_json::to_string(&event(MethodEventType::MethodEnter)).expect("序列化");
        for forbidden in [
            "\"args\"",
            "\"parameters\"",
            "\"return_value\"",
            "\"returnValue\"",
            "\"request_body\"",
            "\"token\"",
            "\"password\"",
            "\"message\"",
            "\"pii\"",
        ] {
            assert!(
                !text.contains(forbidden),
                "事件线上形状出现了 §17.2 禁止项 {forbidden}"
            );
        }
    }

    #[test]
    fn six_event_types_are_named_verbatim() {
        let tags: Vec<&str> = MethodEventType::ALL
            .iter()
            .copied()
            .filter(|kind| *kind != MethodEventType::Unrecognized)
            .map(MethodEventType::label)
            .collect();
        assert_eq!(tags, MethodEventType::SPEC_TAGS.to_vec());
    }

    #[test]
    fn request_kinds_map_onto_event_types_without_collapsing_the_two_vocabularies() {
        // §20.1 的请求词表（ENTRY/EXIT/EXCEPTION）与 §8.2 的事件词表（METHOD_*）
        // 是两套字面量：请求侧的词不能原样落盘，事件侧的词也不能拿去当请求参数。
        let mapped: Vec<MethodEventType> = [
            MethodEventKind::Entry,
            MethodEventKind::Exit,
            MethodEventKind::Exception,
        ]
        .into_iter()
        .filter_map(MethodEventType::from_request_kind)
        .collect();
        assert_eq!(
            mapped,
            vec![
                MethodEventType::MethodEnter,
                MethodEventType::MethodExit,
                MethodEventType::MethodException
            ]
        );
        assert_eq!(
            MethodEventType::from_request_kind(MethodEventKind::Unknown),
            None
        );
        assert_eq!(
            MethodEventType::MethodEnter.request_kind(),
            Some(MethodEventKind::Entry)
        );
        assert_eq!(MethodEventType::MethodDuration.request_kind(), None);
        assert_eq!(
            MethodEventKind::Entry.label(),
            "ENTRY",
            "§20.1 原词不得被改写"
        );
        assert_eq!(MethodEventType::MethodEnter.label(), "METHOD_ENTER");
    }

    #[test]
    fn completion_and_duration_are_distinguished_for_exception_exit() {
        // §9.6：异常退出也必须记录结束时间，不得因抛异常丢耗时。
        let mut threw = event(MethodEventType::MethodException);
        threw.completion = CompletionStatus::Threw;
        threw.duration = MeasuredDuration::from_monotonic(mono(10), mono(35));
        assert!(threw.event_type.is_completion());
        assert_eq!(threw.duration.map(|value| value.millis), Some(25));
        assert!(threw.duration_is_trustworthy());
    }

    #[test]
    fn a_wall_clock_duration_is_refused_not_zeroed() {
        // §9.2 的反证：两侧都只有墙上时钟时，Duration 必须算不出来（而不是 0）。
        let start = EventTimestamp::wall_clock_only(1_700_000_000_000);
        let end = EventTimestamp::wall_clock_only(1_700_000_000_900);
        assert!(!start.may_measure());
        assert_eq!(MeasuredDuration::from_monotonic(start, end), None);
        assert!(!event(MethodEventType::MethodEnter).duration_is_trustworthy());
    }

    #[test]
    fn a_clock_switch_between_two_reads_is_refused() {
        // 两侧时钟不同（一次毫秒一次纳秒）时相减得到的数字没有意义。
        let start = EventTimestamp {
            mono: MonotonicMillis(1_000),
            wall_unix_millis: None,
            clock: ClockSource::Monotonic,
        };
        let end = EventTimestamp {
            mono: MonotonicMillis(1_000_000),
            wall_unix_millis: None,
            clock: ClockSource::MonotonicNanos,
        };
        assert_eq!(MeasuredDuration::from_monotonic(start, end), None);
    }

    #[test]
    fn a_nanosecond_clock_reading_is_scaled_into_milliseconds() {
        // agent 环形缓冲给的是纳秒：换算缺失会把 1.5 ms 写成 1_500_000 ms。
        let start = EventTimestamp {
            mono: MonotonicMillis(1_000_000_000),
            wall_unix_millis: None,
            clock: ClockSource::MonotonicNanos,
        };
        let end = EventTimestamp {
            mono: MonotonicMillis(1_001_500_000),
            wall_unix_millis: None,
            clock: ClockSource::MonotonicNanos,
        };
        let duration = MeasuredDuration::from_monotonic(start, end).expect("同时钟可算");
        assert_eq!(duration.millis, 1, "亚毫秒余数被截断");
        let sub = EventTimestamp {
            mono: MonotonicMillis(1_000_999_999),
            ..start
        };
        assert_eq!(
            MeasuredDuration::from_monotonic(start, sub).map(|value| value.millis),
            Some(0),
            "0 毫秒读作亚毫秒，不读作瞬时"
        );
        assert_eq!(ClockSource::Monotonic.nanos_per_unit(), 1);
    }

    #[test]
    fn cpu_time_is_always_marked_estimated() {
        // §9.4 + §18.3 末句：CPU Time 必须是估计值，不允许给出精确读数。
        let duration = MeasuredDuration::cpu_time(12);
        assert!(duration.estimated);
        assert_eq!(duration.semantic, TimeSemantic::CpuTime);
        assert!(!duration.semantic.is_measured_in_v1());
    }

    #[test]
    fn five_completeness_tags_are_named_verbatim() {
        let tags: Vec<&str> = CompletenessTag::ALL
            .iter()
            .copied()
            .filter(|tag| *tag != CompletenessTag::Unlabelled)
            .map(CompletenessTag::label)
            .collect();
        assert_eq!(tags, CompletenessTag::SPEC_TAGS.to_vec());
        assert!(CompletenessTag::BufferDropped.indicates_data_loss());
        assert!(!CompletenessTag::IncompleteInvocation.indicates_data_loss());
    }

    #[test]
    fn a_missing_exit_is_tagged_and_never_reads_as_returned() {
        // §8.6 末句的直接落码：未闭合调用的事件必须 `is_incomplete()`。
        let mut enter = event(MethodEventType::MethodEnter);
        assert!(enter.is_incomplete(), "只有进入时不能当成已完成");
        enter.completion = CompletionStatus::Pending;
        enter.quality =
            DataQuality::unassessed().with_completeness(CompletenessTag::IncompleteInvocation);
        assert!(enter.is_incomplete());
        assert_eq!(
            enter.quality.completeness,
            Some(CompletenessTag::IncompleteInvocation)
        );
        assert!(!enter.quality.is_assertable());
        assert!(enter
            .quality
            .disclosure()
            .contains(&"INCOMPLETE_INVOCATION"));
    }

    #[test]
    fn unassessed_quality_is_not_the_same_as_complete_quality() {
        // 「没判过」与「判定为完整」必须是两个值，否则 §21.4 的提示会静默消失。
        assert!(!DataQuality::unassessed().assessed);
        assert!(DataQuality::complete().assessed);
        assert!(!DataQuality::unassessed().is_assertable());
        assert!(DataQuality::unassessed()
            .disclosure()
            .contains(&"COMPLETENESS_NOT_ASSESSED"));
        assert!(DataQuality::complete().is_assertable());
        assert!(DataQuality::complete().disclosure().is_empty());
    }

    #[test]
    fn sampled_quality_is_visible_in_the_disclosure() {
        let quality = DataQuality {
            sampled: true,
            sample_every_n: Some(100),
            dropped_before: 7,
            collector_degraded: true,
            ..DataQuality::complete()
        };
        let items = quality.disclosure();
        assert!(items.contains(&"SAMPLED"));
        assert!(items.contains(&"EVENTS_DROPPED"));
        assert!(items.contains(&"COLLECTOR_DEGRADED"));
        assert!(!quality.is_assertable(), "采样数据不是事实");
        assert_eq!(quality.sample_every_n, Some(100), "§21.4 要求能回查采样率");
    }

    #[test]
    fn virtual_and_platform_thread_identities_are_distinguishable() {
        // §25 决策 8：虚拟线程与 carrier 分离建模。
        let platform = ThreadIdentity::platform(7, Some("pool-1".to_string()));
        let virtual_side = ThreadIdentity::virtual_thread(9_000, 7, None);
        assert!(!platform.is_virtual());
        assert!(virtual_side.is_virtual());
        assert_eq!(virtual_side.carrier_thread_id, Some(7));
        let identity = VirtualThreadIdentity {
            virtual_thread_id: 9_000,
            carrier: None,
        };
        assert!(
            !identity.has_carrier(),
            "未挂载的虚拟线程没有 carrier，不得编一个"
        );
    }

    #[test]
    fn monotonic_elapsed_saturates_instead_of_going_negative() {
        assert_eq!(MonotonicMillis(10).elapsed_since(MonotonicMillis(4)), 6);
        assert_eq!(
            MonotonicMillis(4).elapsed_since(MonotonicMillis(10)),
            0,
            "时钟回拨不得产出负耗时"
        );
    }

    #[test]
    fn serde_round_trip_keeps_the_spec_tags() {
        for kind in MethodEventType::ALL {
            let json = serde_json::to_string(&kind).expect("序列化");
            let back: MethodEventType = serde_json::from_str(&json).expect("反序列化");
            assert_eq!(back, kind, "{json} 往返");
        }
        let forward: MethodEventType =
            serde_json::from_str("\"METHOD_TOMBSTONE\"").expect("向前兼容");
        assert_eq!(forward, MethodEventType::Unrecognized);
        let tag: CompletenessTag =
            serde_json::from_str("\"BUFFER_DROPPED\"").expect("§8.6 标签可读回");
        assert_eq!(tag, CompletenessTag::BufferDropped);
        let semantic: TimeSemantic =
            serde_json::from_str("\"LOCK_WAIT\"").expect("§9.1 标签可读回");
        assert_eq!(semantic, TimeSemantic::LockWait);
        assert_eq!(
            TimeSemantic::SPEC_TAGS.len(),
            5,
            "§9.1 五种时间语义一个不少"
        );
    }

    #[test]
    fn derived_event_kinds_are_the_three_not_raw_probes() {
        // §18.4：DURATION / CALL / CONTEXT_LINK 是本层产出后交给 JPA-04-008 的派生事件，
        // 与进入/退出/异常三类原始观测必须能分开统计。
        for kind in [
            MethodEventType::MethodDuration,
            MethodEventType::MethodCall,
            MethodEventType::MethodContextLink,
        ] {
            assert!(kind.is_derived(), "{kind:?} 属于派生事件");
            assert!(!kind.is_completion());
        }
        for kind in [
            MethodEventType::MethodEnter,
            MethodEventType::MethodExit,
            MethodEventType::MethodException,
        ] {
            assert!(!kind.is_derived(), "{kind:?} 属于原始观测");
        }
    }

    #[test]
    fn event_sequence_is_monotonic_and_never_zero() {
        let sequence = EventSequence::default();
        assert_eq!(sequence.next(), 1);
        assert_eq!(sequence.next(), 2);
        assert_eq!(sequence.current(), 2);
    }

    #[test]
    fn process_result_balances_the_batch() {
        let result = EventProcessResult {
            accepted: 8,
            rejected: 2,
            ..Default::default()
        };
        assert!(result.is_balanced(10));
        assert!(!result.is_balanced(11), "少算一条就会被发现");
    }
}
