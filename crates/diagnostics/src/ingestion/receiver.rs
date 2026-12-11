//! `ingestion::receiver` —— agent 事件通道的帧语义（`JPA-05-002 §19.4` 七项 + §13.6 三项指标）。
//!
//! # §19.4 七项要求与代码的对应关系（逐条点名，缺一条就是没交付）
//!
//! | §19.4 要求 | 落点 | 钉住它的用例 |
//! |---|---|---|
//! | 版本协商 | [`AgentHello::major`] / [`Receiver::supported_major`]，主版本不符即断 | `a_foreign_major_is_refused_before_any_event` |
//! | 消息长度限制 | [`ReceiverPolicy::max_frame_bytes`]（引用 `protocol::MAX_FRAME_BYTES`）在**分配前**判定 | `an_oversized_declared_length_is_refused_without_buffering` |
//! | 身份校验 | 实例身份 + 一次性令牌双校验，未握手的数据一律断链 | `data_before_the_handshake_kills_the_channel` |
//! | 批量事件传输 | [`FrameKind::Batch`]，`10 + 64 × count` 的精确长度式 | `a_batch_whose_length_disagrees_with_its_count_is_refused` |
//! | 背压 | [`Receiver::wants_pacing`] 高低水位 + [`CtlCommand::Pause`] | `pacing_is_demanded_before_the_queue_overflows` |
//! | 连接恢复 | [`Receiver::restart`] + [`ResumeVerdict`]（重放/缺口都要显式判定） | `a_replayed_sequence_is_never_read_as_contiguous` |
//! | 任务取消 | [`CtlCommand::Cancel`] + [`FrameKind::CancelAck`] + [`AgentHello::supports_cancel`] | `a_cancel_without_declared_support_is_not_claimed` |
//!
//! # 三条不可协商的判定
//!
//! 1. **长度检查先于分配**：先读 9 字节头拿到声明长度，超限立刻断链并清空缓冲，
//!    绝不 `Vec::with_capacity(declared)`——一个恶意/损坏的 `u32` 长度就能把采集
//!    进程换出 OOM，而 §13.4 明令「不能为了保证所有事件都被记录而无限扩大缓冲区」。
//! 2. **未握手没有例外**：`BATCH` 出现在 `HELLO` 之前是断链而不是丢弃。丢弃意味着
//!    「数据已知但没留」，而这里连数据是谁发的都不知道，写成丢弃会伪造来源。
//! 3. **本模块不丢事件**：§13.4 的五条丢弃策略住在 [`super::normalizer`]。接收侧只做
//!    §13.6 的前三项指标与背压信号；把丢弃放进接收侧会让「收到了多少」与「留下了多少」
//!    在同一个计数里分不清，而这两个数的差正是开销画像的关键证据（计划 §Stage 7 POC 节）。
//!
//! # 与 C 侧的同源关系
//!
//! 本文件的偏移常量与 [`build_hello`] 等构造函数**就是** `crates/agent-jvmti/src/jvmti_agent.c`
//! 的 `write_frame` / `struct probe_event` 的形状（偏差 **D-196**：C 侧无 serde，形状只能靠
//! 两侧各自的常量维持一致，因此下面每个偏移都有注释写明宽度，且
//! [`the_record_layout_is_the_one_the_planner_budgeted`] 把记录宽度钉回
//! [`crate::EVENT_RECORD_BYTES`]——改任何一侧都会红）。

use std::collections::VecDeque;
use std::fmt;

use jpa_collector_core::protocol::{MAX_FRAME_BYTES, PROTOCOL_VERSION, SUPPORTED_MAJOR};
use jpa_domain::diagnostic::CancelReason;
use jpa_kernel::{ErrorKind, ExitCode, JpaError, JvmInstanceId, TaskId, Uuid};
use serde::{Deserialize, Serialize};

use crate::EVENT_RECORD_BYTES;

/// 帧魔数：与 agent 侧 `FRAME_MAGIC` 同四个字面量。
pub const FRAME_MAGIC: [u8; 4] = *b"JPA1";

/// 帧头宽度：`magic(4) + kind(1) + length(u32 LE)`。
pub const FRAME_HEADER_BYTES: usize = 9;

/// `HELLO` 的定长部分：`major(1) + minor(1) + caps(2) + ring_capacity(4) +
/// sequence_base(8) + instance(16) + token(32) + build_len(1)`。
pub const HELLO_FIXED_BYTES: usize = 65;

/// 实例身份的线宽（UUID 二进制 16 字节）。
pub const INSTANCE_BYTES: usize = 16;

/// 令牌宽度（与 attach 侧下发的一次性 secret 同长）。
pub const TOKEN_BYTES: usize = 32;

/// agent 构建串的上限（只用于披露，不得当数据源）。
pub const BUILD_MAX: usize = 64;

/// `struct probe_event` 的字段数（`method_id / thread_id / timestamp_nanos / depth /
/// kind / flags / pad / exception_tag` 八个，与 `planning/budget.rs` 的字节清单逐项对应）。
pub const RECORD_FIELD_COUNT: usize = 8;

/// `BATCH` 头的宽度：`sequence_first(8) + record_count(2)`。
const BATCH_HEADER_BYTES: usize = 10;

/// `DISCARD` 的宽度：`dropped(8) + overflow(8) + ring_used(4) + probes(2) + caps(2)`。
const DISCARD_BYTES: usize = 24;

/// `BYE` 的宽度：`reason(1) + residual(8)`。
const BYE_BYTES: usize = 9;

/// `CANCEL_ACK` 的宽度：`task(16) + stopped_probes(2) + drained(8)`。
const CANCEL_ACK_BYTES: usize = 26;

/// 记录内各字段的字节偏移（C 侧结构体逐字对应）。
pub mod record_offset {
    /// 8 字节
    pub const METHOD_ID: usize = 0;
    /// 8 字节
    pub const THREAD_ID: usize = 8;
    /// 8 字节
    pub const TIMESTAMP_NANOS: usize = 16;
    /// 4 字节
    pub const DEPTH: usize = 24;
    /// 2 字节
    pub const KIND: usize = 28;
    /// 2 字节
    pub const FLAGS: usize = 30;
    /// 2 字节（必须为零）
    pub const PAD: usize = 32;
    /// 8 字节
    pub const EXCEPTION_TAG: usize = 34;
    /// 保留区起点（`EVENT_RECORD_BYTES - 42` 字节，必须全零）
    pub const RESERVED: usize = 42;
}

/// 记录 `kind` 的取值（agent 只产这三类，其余由核心侧派生）。
pub mod record_kind {
    /// 方法进入
    pub const ENTER: u16 = 1;
    /// 方法正常退出
    pub const EXIT: u16 = 2;
    /// 方法异常退出
    pub const EXCEPTION: u16 = 3;
}

/// 记录 `flags` 的位定义。
pub mod record_flag {
    /// `thread_id` 槽位装的是虚拟线程 id
    pub const VIRTUAL_THREAD: u16 = 1;
    /// 时间戳粒度被降级（低分辨率时钟）
    pub const COARSE_CLOCK: u16 = 2;
    /// 环形缓冲在本条之前发生过覆盖
    pub const RING_WRAPPED: u16 = 4;
    /// 观测到该线程在退出事件之前终止
    pub const THREAD_TERMINATED: u16 = 8;
}

/// `HELLO` 的能力位。
pub mod hello_cap {
    /// 该 agent 会回 `CANCEL_ACK`（不支持则取消只能靠断连推断）
    pub const CANCEL_ACK: u16 = 1;
    /// 该 agent 会在缓冲覆盖时主动报 `DISCARD`
    pub const DISCARD_REPORT: u16 = 2;
}

/// 入站帧类别（**只有**这五种；出站类别见 [`CtlKind`]）。
///
/// 两套类别分开定义是安全要求而不是美学：合并成一个枚举就意味着 agent 可以给我们
/// 发 `PAUSE`，而我们会「正确地」把它读进来——一个能被对端写入的控制帧等于反向控制通道。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FrameKind {
    /// 握手帧
    Hello,
    /// 事件批次
    Batch,
    /// agent 侧丢弃/溢出上报
    Discard,
    /// agent 侧告别
    Bye,
    /// 取消回执
    CancelAck,
}

impl FrameKind {
    /// 全 list（5 值）。
    pub const ALL: [FrameKind; 5] = [
        FrameKind::Hello,
        FrameKind::Batch,
        FrameKind::Discard,
        FrameKind::Bye,
        FrameKind::CancelAck,
    ];

    /// 线上传输码。
    pub const fn as_u8(self) -> u8 {
        match self {
            FrameKind::Hello => 1,
            FrameKind::Batch => 2,
            FrameKind::Discard => 3,
            FrameKind::Bye => 4,
            FrameKind::CancelAck => 5,
        }
    }

    /// 反查传输码；读不回 `None`（未知类别必须断链而不是「当没看见」）。
    pub const fn from_u8(code: u8) -> Option<Self> {
        match code {
            1 => Some(FrameKind::Hello),
            2 => Some(FrameKind::Batch),
            3 => Some(FrameKind::Discard),
            4 => Some(FrameKind::Bye),
            5 => Some(FrameKind::CancelAck),
            _ => None,
        }
    }

    /// 落盘标签。
    pub const fn label(self) -> &'static str {
        match self {
            FrameKind::Hello => "HELLO",
            FrameKind::Batch => "BATCH",
            FrameKind::Discard => "DISCARD",
            FrameKind::Bye => "BYE",
            FrameKind::CancelAck => "CANCEL_ACK",
        }
    }
}

/// 出站控制帧类别（核心 → agent）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CtlKind {
    /// 要求 agent 暂停投递（背压）
    Pause,
    /// 解除暂停
    Resume,
    /// 取消任务（§19.4 任务取消）
    Cancel,
    /// 停止探针（§13.4 第 5 条「必要时停止探针」）
    Stop,
}

/// `Stop` 帧的两种载荷宽度（偏差 **D-198**）。
///
/// §19.4 的帧表只给 `Stop` 定了「一个原因字节」，而 §19.3 的
/// `ProbeController::stop(probe_id)` 是逐探针的。只扩**载荷**而不新造入站类别，
/// 是为了保住两件事：一、`CtlKind` 的基数不变（枚举基数守卡不用改）；
/// 二、agent 侧仍然只能**接**命令不能发命令——安全面不新增任何一条。
pub const STOP_GLOBAL_BYTES: usize = 1;

/// 见 [`STOP_GLOBAL_BYTES`]：`cause(1) + method_id(8 LE)` 的单探针停止宽度。
pub const STOP_PROBE_BYTES: usize = 9;

impl CtlKind {
    /// 全 list（4 值）。
    pub const ALL: [CtlKind; 4] = [
        CtlKind::Pause,
        CtlKind::Resume,
        CtlKind::Cancel,
        CtlKind::Stop,
    ];

    /// 线上传输码（与 [`FrameKind`] 的取值空间不重叠）。
    pub const fn as_u8(self) -> u8 {
        match self {
            CtlKind::Pause => 0x10,
            CtlKind::Resume => 0x11,
            CtlKind::Cancel => 0x12,
            CtlKind::Stop => 0x13,
        }
    }

    /// 落盘标签。
    pub const fn label(self) -> &'static str {
        match self {
            CtlKind::Pause => "PAUSE",
            CtlKind::Resume => "RESUME",
            CtlKind::Cancel => "CANCEL",
            CtlKind::Stop => "STOP",
        }
    }
}

/// 停止探针的原因（§13.4 第 5 条的落地口径）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum StopCause {
    /// 用户取消
    UserRequested,
    /// 会话/操作超时
    TimedOut,
    /// 资源预算触发
    BudgetExceeded,
    /// 身份变化或安全策略触发
    SecurityStop,
    /// 采集侧自身故障
    InternalFault,
    /// 未记录原因：不得兜成上面任何一档
    #[default]
    Unknown,
}

impl StopCause {
    /// 全 list（6 值）。
    pub const ALL: [StopCause; 6] = [
        StopCause::UserRequested,
        StopCause::TimedOut,
        StopCause::BudgetExceeded,
        StopCause::SecurityStop,
        StopCause::InternalFault,
        StopCause::Unknown,
    ];

    /// 线上传输码。
    pub const fn as_u8(self) -> u8 {
        match self {
            StopCause::UserRequested => 1,
            StopCause::TimedOut => 2,
            StopCause::BudgetExceeded => 3,
            StopCause::SecurityStop => 4,
            StopCause::InternalFault => 5,
            StopCause::Unknown => 0,
        }
    }

    /// 反查传输码。
    pub const fn from_u8(code: u8) -> Self {
        match code {
            1 => StopCause::UserRequested,
            2 => StopCause::TimedOut,
            3 => StopCause::BudgetExceeded,
            4 => StopCause::SecurityStop,
            5 => StopCause::InternalFault,
            _ => StopCause::Unknown,
        }
    }

    /// 落盘标签。
    pub const fn label(self) -> &'static str {
        match self {
            StopCause::UserRequested => "USER_REQUESTED",
            StopCause::TimedOut => "TIMED_OUT",
            StopCause::BudgetExceeded => "BUDGET_EXCEEDED",
            StopCause::SecurityStop => "SECURITY_STOP",
            StopCause::InternalFault => "INTERNAL_FAULT",
            StopCause::Unknown => "UNKNOWN",
        }
    }

    /// 由 `domain::diagnostic::CancelReason` 折算（§7.6 的七值 → 本层六值）。
    ///
    /// 不复用 `CancelReason` 本身：agent 只需要知道「该停下的理由类别」，而
    /// `IdentityChanged` 与 `SecurityPolicy` 在探针侧是同一个动作（立即停且不再重连）。
    /// 这个合并必须留在这里而不是让调用方自己写，否则两处会各合一次、合出两种结果。
    pub const fn from_cancel_reason(reason: CancelReason) -> Self {
        match reason {
            CancelReason::UserRequested => StopCause::UserRequested,
            CancelReason::TimedOut => StopCause::TimedOut,
            CancelReason::BudgetExceeded => StopCause::BudgetExceeded,
            CancelReason::IdentityChanged | CancelReason::SecurityPolicy => StopCause::SecurityStop,
            CancelReason::CollectorFault => StopCause::InternalFault,
            CancelReason::Unknown => StopCause::Unknown,
        }
    }
}

/// 一条定长事件记录（`struct probe_event` 的 64 字节槽位）。
///
/// 这里**只做字节读取**，不做语义解释：解释需要方法字典（`jmethodID` → 方法身份），
/// 而字典是 `probe::registry` 在装载时建立的事实，归 [`super::normalizer`] 使用。
#[derive(Clone, PartialEq, Eq)]
pub struct EventRecord(pub [u8; EVENT_RECORD_BYTES]);

impl EventRecord {
    /// 从字节切片构造；长度不足 64 字节返回 `None`（**不得补零凑数**）。
    pub fn from_slice(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < EVENT_RECORD_BYTES {
            return None;
        }
        let mut slot = [0u8; EVENT_RECORD_BYTES];
        slot.copy_from_slice(&bytes[..EVENT_RECORD_BYTES]);
        Some(Self(slot))
    }

    /// 原始字节。
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// `method_id`（JVMTI `jmethodID` 的数值化形式）。
    #[must_use]
    pub fn method_id(&self) -> u64 {
        le_u64(&self.0, record_offset::METHOD_ID)
    }

    /// `thread_id`（虚拟线程时为 vthread id，见 [`flags`](Self::flags)）。
    #[must_use]
    pub fn thread_id(&self) -> u64 {
        le_u64(&self.0, record_offset::THREAD_ID)
    }

    /// `timestamp_nanos`（单调时钟，§9.2 唯一可用于算耗时的时间源）。
    #[must_use]
    pub fn timestamp_nanos(&self) -> i64 {
        le_u64(&self.0, record_offset::TIMESTAMP_NANOS) as i64
    }

    /// `depth`（线程栈深度，§8.5 递归层级的证据）。
    #[must_use]
    pub fn depth(&self) -> u32 {
        le_u32(&self.0, record_offset::DEPTH)
    }

    /// `kind`（见 [`record_kind`]）。
    #[must_use]
    pub fn kind(&self) -> u16 {
        le_u16(&self.0, record_offset::KIND)
    }

    /// `flags`（见 [`record_flag`]）。
    #[must_use]
    pub fn flags(&self) -> u16 {
        le_u16(&self.0, record_offset::FLAGS)
    }

    /// `exception_tag`（异常退出时的 `jthrowable` 数值化形式；非异常为 0）。
    #[must_use]
    pub fn exception_tag(&self) -> u64 {
        le_u64(&self.0, record_offset::EXCEPTION_TAG)
    }

    /// 某个标志位是否置起。
    #[must_use]
    pub fn has_flag(&self, mask: u16) -> bool {
        self.flags() & mask != 0
    }

    /// `pad` 必须为零、保留区必须全零（agent 写野了就是协议违例）。
    #[must_use]
    pub fn reserved_is_clean(&self) -> bool {
        if le_u16(&self.0, record_offset::PAD) != 0 {
            return false;
        }
        self.0[record_offset::RESERVED..]
            .iter()
            .all(|byte| *byte == 0)
    }

    /// 该记录是否声明「时间戳粒度被降级」（仍可测，但必须披露）。
    #[must_use]
    pub fn is_coarse_clock(&self) -> bool {
        self.has_flag(record_flag::COARSE_CLOCK)
    }

    /// 该记录是否声明「本条之前环形缓冲发生过覆盖」（§13.4 的丢弃证据来源之一）。
    #[must_use]
    pub fn ring_wrapped(&self) -> bool {
        self.has_flag(record_flag::RING_WRAPPED)
    }

    /// 该记录是否声明「该线程在退出事件之前终止」。
    #[must_use]
    pub fn thread_terminated(&self) -> bool {
        self.has_flag(record_flag::THREAD_TERMINATED)
    }
}

impl fmt::Debug for EventRecord {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // 逐字节打印会把「方法身份」写成人读不了的十六进制串，而记录里没有任何用户数据
        // （§17.2 的禁止项在 C 侧就没有槽位），因此只打八个字段值。
        formatter
            .debug_struct("EventRecord")
            .field("method_id", &self.method_id())
            .field("thread_id", &self.thread_id())
            .field("timestamp_nanos", &self.timestamp_nanos())
            .field("depth", &self.depth())
            .field("kind", &self.kind())
            .field("flags", &self.flags())
            .field("exception_tag", &self.exception_tag())
            .finish()
    }
}

/// 握手帧。
#[derive(Clone, PartialEq, Eq)]
pub struct AgentHello {
    /// agent 侧协议主版本
    pub major: u8,
    /// agent 侧协议次版本
    pub minor: u8,
    /// 能力位（见 [`hello_cap`]）
    pub caps: u16,
    /// 环形缓冲容量（条）
    pub ring_capacity: u32,
    /// 本次会话的首个事件序号（0 = 全新会话）
    pub sequence_base: u64,
    /// agent 声称的 JVM 实例身份
    pub instance_id: JvmInstanceId,
    /// 一次性令牌（**不进 Debug、不进审计**：§17.2 明令禁止采集认证令牌）
    pub token: [u8; TOKEN_BYTES],
    /// agent 构建串（披露用）
    pub build: String,
}

impl AgentHello {
    /// 是否声明支持取消回执（§19.4 任务取消的可信度取决于此）。
    #[must_use]
    pub const fn supports_cancel(&self) -> bool {
        self.caps & hello_cap::CANCEL_ACK != 0
    }

    /// 是否声明支持主动丢弃上报（不支持则 `Dropped Event Count` 只能靠序号缺口推断）。
    #[must_use]
    pub const fn reports_discards(&self) -> bool {
        self.caps & hello_cap::DISCARD_REPORT != 0
    }
}

impl fmt::Debug for AgentHello {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AgentHello")
            .field("major", &self.major)
            .field("minor", &self.minor)
            .field("caps", &self.caps)
            .field("ring_capacity", &self.ring_capacity)
            .field("sequence_base", &self.sequence_base)
            .field("instance_id", &self.instance_id)
            .field("token", &"[REDACTED]")
            .field("build", &self.build)
            .finish()
    }
}

/// agent 侧的丢弃/溢出上报。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDiscard {
    /// 累计丢弃事件数
    pub dropped_total: u64,
    /// 累计缓冲溢出次数
    pub overflow_total: u64,
    /// 当前环形缓冲占用（条）
    pub ring_used: u32,
    /// 当前活跃探针数
    pub probes_active: u16,
    /// agent 侧能力/状态位
    pub caps: u16,
}

/// agent 告别原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AgentBye {
    /// 探针被正常卸载
    Detached,
    /// 目标 JVM 正在退出
    TargetExiting,
    /// 缓冲耗尽后 agent 自行退出
    BufferExhausted,
    /// 收到停止指令后退出
    Stopped,
    /// 读不回：不得从上面四档里猜一个
    Unknown(u8),
}

impl AgentBye {
    /// 传输码 → 语义。
    pub const fn from_code(code: u8) -> Self {
        match code {
            1 => AgentBye::Detached,
            2 => AgentBye::TargetExiting,
            3 => AgentBye::BufferExhausted,
            4 => AgentBye::Stopped,
            other => AgentBye::Unknown(other),
        }
    }

    /// 落盘标签。
    pub fn label(&self) -> &'static str {
        match self {
            AgentBye::Detached => "DETACHED",
            AgentBye::TargetExiting => "TARGET_EXITING",
            AgentBye::BufferExhausted => "BUFFER_EXHAUSTED",
            AgentBye::Stopped => "STOPPED",
            AgentBye::Unknown(_) => "UNKNOWN",
        }
    }

    /// 是否为「目标已经没了」（影响恢复路径：不得重连）。
    #[must_use]
    pub const fn means_target_gone(&self) -> bool {
        matches!(self, AgentBye::TargetExiting)
    }
}

/// 取消回执（§19.4 任务取消的证据）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentCancelAck {
    /// 回执针对的任务
    pub task_id: TaskId,
    /// 已停止的探针数
    pub stopped_probes: u16,
    /// 停止前排空的事件数
    pub drained_events: u64,
}

/// 一次 `feed` 交出的入站内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ingested {
    /// 握手成功
    Hello(AgentHello),
    /// 一批事件
    Batch(AgentBatch),
    /// agent 侧丢弃上报
    Discard(AgentDiscard),
    /// agent 告别
    Bye(AgentBye),
    /// 取消回执
    CancelAck(AgentCancelAck),
}

/// 一批事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentBatch {
    /// 本批首条事件的序号
    pub sequence_first: u64,
    /// 定长记录
    pub records: Vec<EventRecord>,
}

impl AgentBatch {
    /// 本批条数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// 是否为空批（构造上不会出现空批，这里只为 `len` 的 clippy 契约）。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// 本批末条事件的序号。
    #[must_use]
    pub fn sequence_last(&self) -> u64 {
        if self.records.is_empty() {
            return self.sequence_first.saturating_sub(1);
        }
        self.sequence_first
            .saturating_add(self.records.len() as u64 - 1)
    }
}

/// §13.6 `Collector Status`。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CollectorStatus {
    /// 尚未开始
    #[default]
    Idle,
    /// 正常收集
    Running,
    /// 背压中（仍收集，但要求 agent 降速）
    Backpressured,
    /// 已判定在丢事件（§13.4 生效）
    Degraded,
    /// 已停止收集
    Stopped,
}

impl CollectorStatus {
    /// 全 list（5 值）。
    pub const ALL: [CollectorStatus; 5] = [
        CollectorStatus::Idle,
        CollectorStatus::Running,
        CollectorStatus::Backpressured,
        CollectorStatus::Degraded,
        CollectorStatus::Stopped,
    ];

    /// 落盘标签。
    pub const fn label(self) -> &'static str {
        match self {
            CollectorStatus::Idle => "IDLE",
            CollectorStatus::Running => "RUNNING",
            CollectorStatus::Backpressured => "BACKPRESSURED",
            CollectorStatus::Degraded => "DEGRADED",
            CollectorStatus::Stopped => "STOPPED",
        }
    }
}

/// §13.6 `Transport Status`。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TransportStatus {
    /// 通道未建立
    #[default]
    Idle,
    /// 握手中
    Handshaking,
    /// 正在收帧
    Streaming,
    /// 断链待恢复
    Reconnecting,
    /// 因故障关闭（细节由调用方持有的 [`CloseCause`] 承载，本快照只给状态位）
    Fault,
    /// 对端正常告别后关闭
    Closed,
}

impl TransportStatus {
    /// 全 list（6 值）。
    pub const ALL: [TransportStatus; 6] = [
        TransportStatus::Idle,
        TransportStatus::Handshaking,
        TransportStatus::Streaming,
        TransportStatus::Reconnecting,
        TransportStatus::Fault,
        TransportStatus::Closed,
    ];

    /// 落盘标签。
    pub const fn label(self) -> &'static str {
        match self {
            TransportStatus::Idle => "IDLE",
            TransportStatus::Handshaking => "HANDSHAKING",
            TransportStatus::Streaming => "STREAMING",
            TransportStatus::Reconnecting => "RECONNECTING",
            TransportStatus::Fault => "FAULT",
            TransportStatus::Closed => "CLOSED",
        }
    }

    /// 该状态下还能收数据吗。
    #[must_use]
    pub const fn accepts_frames(self) -> bool {
        !matches!(
            self,
            TransportStatus::Fault | TransportStatus::Closed | TransportStatus::Idle
        )
    }
}

/// §13.6 `Completeness Indicator`。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CompletenessIndicator {
    /// 序号连续且无丢弃上报
    #[default]
    Complete,
    /// 存在序号缺口（原因可能是 agent 覆盖或网络截断）
    Gapped,
    /// 已知在丢（agent 报了非零丢弃量）
    Lossy,
    /// 无法判定：agent 未声明丢弃上报能力，且序号本身不可信
    Unknown,
}

impl CompletenessIndicator {
    /// 全 list（4 值）。
    pub const ALL: [CompletenessIndicator; 4] = [
        CompletenessIndicator::Complete,
        CompletenessIndicator::Gapped,
        CompletenessIndicator::Lossy,
        CompletenessIndicator::Unknown,
    ];

    /// 落盘标签。
    pub const fn label(self) -> &'static str {
        match self {
            CompletenessIndicator::Complete => "COMPLETE",
            CompletenessIndicator::Gapped => "GAPPED",
            CompletenessIndicator::Lossy => "LOSSY",
            CompletenessIndicator::Unknown => "UNKNOWN",
        }
    }

    /// 能否拿这批数据当「完整观测」用。
    #[must_use]
    pub const fn is_assertable(self) -> bool {
        matches!(self, CompletenessIndicator::Complete)
    }
}

/// §13.6 六项可靠性指标里的前三项 + 三项状态（本模块负责的部分）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReliabilitySnapshot {
    /// `Event Sequence`：已观测到的最大序号
    pub event_sequence: u64,
    /// `Dropped Event Count`：已知丢弃条数（agent 上报 + 序号缺口推断之和）
    pub dropped_event_count: u64,
    /// `Buffer Overflow Count`：已知溢出次数
    pub buffer_overflow_count: u64,
    /// `Collector Status`
    pub collector_status: CollectorStatus,
    /// `Transport Status`
    pub transport_status: TransportStatus,
    /// `Completeness Indicator`
    pub completeness: CompletenessIndicator,
}

impl ReliabilitySnapshot {
    /// §13.6 点名的指标条数（守护用例引用它，不在测试里写死 6）。
    pub const METRIC_COUNT: usize = 6;
}

/// 断链原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CloseCause {
    /// 主版本不被支持
    VersionRejected {
        /// agent 声明的主版本
        major: u8,
        /// agent 声明的次版本
        minor: u8,
    },
    /// 实例身份与握手时确认的目标不符
    IdentityMismatch,
    /// 令牌不符
    AuthMismatch,
    /// 声明长度超过上限（分配前判定）
    OversizedFrame {
        /// 声明长度
        declared: usize,
        /// 实际生效的上限
        limit: usize,
    },
    /// 帧形状不合法（魔数、类别、长度式）
    MalformedFrame(&'static str),
    /// 未完成握手就收到数据
    UnauthenticatedData,
    /// 对端告别
    PeerClosed,
    /// 本侧关闭
    LocalClosed,
}

impl CloseCause {
    /// 落盘标签。
    pub const fn label(&self) -> &'static str {
        match self {
            CloseCause::VersionRejected { .. } => "VERSION_REJECTED",
            CloseCause::IdentityMismatch => "IDENTITY_MISMATCH",
            CloseCause::AuthMismatch => "AUTH_MISMATCH",
            CloseCause::OversizedFrame { .. } => "OVERSIZED_FRAME",
            CloseCause::MalformedFrame(_) => "MALFORMED_FRAME",
            CloseCause::UnauthenticatedData => "UNAUTHENTICATED_DATA",
            CloseCause::PeerClosed => "PEER_CLOSED",
            CloseCause::LocalClosed => "LOCAL_CLOSED",
        }
    }

    /// 转成共享错误（kind / 退出码沿用 crate 头的既有词表，不另造）。
    #[must_use]
    pub fn to_error(self) -> JpaError {
        let detail = match self {
            CloseCause::VersionRejected { major, minor } => {
                format!("agent 协议版本 {major}.{minor} 不被支持")
            }
            CloseCause::OversizedFrame { declared, limit } => {
                format!("帧声明长度 {declared} 超过上限 {limit}")
            }
            CloseCause::MalformedFrame(reason) => format!("帧形状不合法：{reason}"),
            other => other.label().to_string(),
        };
        let error = match self {
            CloseCause::VersionRejected { .. } => {
                JpaError::with_kind(ErrorKind::UnsupportedVersion, detail)
            }
            CloseCause::IdentityMismatch | CloseCause::AuthMismatch => {
                JpaError::permission_denied(detail)
            }
            CloseCause::OversizedFrame { .. } => JpaError::resource_exhausted(detail),
            CloseCause::MalformedFrame(_) | CloseCause::UnauthenticatedData => {
                JpaError::with_kind(ErrorKind::CorruptedData, detail)
            }
            CloseCause::PeerClosed | CloseCause::LocalClosed => {
                JpaError::with_kind(ErrorKind::InternalFailure, detail)
            }
        };
        let code = match self {
            CloseCause::VersionRejected { .. } => ExitCode::CapabilityUnsupported,
            CloseCause::IdentityMismatch | CloseCause::AuthMismatch => ExitCode::PermissionDenied,
            CloseCause::OversizedFrame { .. } => ExitCode::ResourceLimit,
            CloseCause::MalformedFrame(_) | CloseCause::UnauthenticatedData => {
                ExitCode::ParseFailure
            }
            CloseCause::PeerClosed => ExitCode::TargetUnreachable,
            CloseCause::LocalClosed => ExitCode::GeneralFailure,
        };
        error
            .with_exit_code(code)
            .with_module("jpa-diagnostics")
            .with_diagnostic("close_cause", self.label())
    }
}

/// 序号续接判定（§19.4 连接恢复的机器可判形式）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResumeVerdict {
    /// 全新会话
    Fresh,
    /// 连续续接
    Contiguous,
    /// 有缺口：中间少了 `missing` 条（不得当作连续）
    Gap {
        /// 缺失条数
        missing: u64,
    },
    /// 重放：序号往回走（重复观测，不得计入新事件）
    Replay {
        /// 与已观测区间重叠的条数
        overlap: u64,
    },
}

impl ResumeVerdict {
    /// 是否可当作「完整续接」。
    #[must_use]
    pub const fn is_contiguous(&self) -> bool {
        matches!(self, ResumeVerdict::Contiguous | ResumeVerdict::Fresh)
    }

    /// 落盘标签。
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            ResumeVerdict::Fresh => "FRESH",
            ResumeVerdict::Contiguous => "CONTIGUOUS",
            ResumeVerdict::Gap { .. } => "GAP",
            ResumeVerdict::Replay { .. } => "REPLAY",
        }
    }
}

/// 接收策略。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiverPolicy {
    /// 握手必须确认到的 JVM 实例身份
    pub expected_instance: JvmInstanceId,
    /// 一次性令牌（attach 侧下发；本层不生成、不持久化）
    pub shared_secret: [u8; TOKEN_BYTES],
    /// 单帧声明长度上限
    pub max_frame_bytes: usize,
    /// 未消费批次数达到该值即要求 agent 降速（高水位）
    pub pause_batches: usize,
    /// 未消费批次回落到该值即解除降速（低水位）
    pub resume_batches: usize,
}

impl ReceiverPolicy {
    /// 以既有协议上限与默认水位构造（数字只有 `protocol::MAX_FRAME_BYTES` 一处）。
    #[must_use]
    pub fn new(expected_instance: JvmInstanceId, shared_secret: [u8; TOKEN_BYTES]) -> Self {
        Self {
            expected_instance,
            shared_secret,
            max_frame_bytes: MAX_FRAME_BYTES,
            pause_batches: 64,
            resume_batches: 16,
        }
    }
}

/// 通道阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiverPhase {
    /// 等待握手
    AwaitingHello,
    /// 已握手，正在收帧
    Streaming,
    /// 已握手，但因背压暂停投递
    Paused,
    /// 已关闭
    Closed(CloseCause),
}

impl ReceiverPhase {
    /// 落盘标签。
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            ReceiverPhase::AwaitingHello => "AWAITING_HELLO",
            ReceiverPhase::Streaming => "STREAMING",
            ReceiverPhase::Paused => "PAUSED",
            ReceiverPhase::Closed(_) => "CLOSED",
        }
    }
}

/// 字节流接收器。
#[derive(Debug)]
pub struct Receiver {
    policy: ReceiverPolicy,
    phase: ReceiverPhase,
    buffer: Vec<u8>,
    hello: Option<AgentHello>,
    last_sequence: u64,
    pending: VecDeque<u16>,
    status: ReliabilitySnapshot,
    faults: Vec<String>,
    frames: u64,
    rejected_frames: u64,
    resumes: u32,
    pending_cancel: Option<TaskId>,
    cancel_ack: Option<AgentCancelAck>,
    peer_gone: bool,
}

impl Receiver {
    /// 本侧支持的主版本（直接读 `protocol::SUPPORTED_MAJOR`，不写第二份数字）。
    #[must_use]
    pub fn supported_major() -> u8 {
        SUPPORTED_MAJOR.as_bytes().first().copied().unwrap_or(b'0') - b'0'
    }

    /// 本侧支持的次版本（直接读 `protocol::PROTOCOL_VERSION`）。
    #[must_use]
    pub fn supported_minor() -> u8 {
        PROTOCOL_VERSION
            .split_once('.')
            .and_then(|(_, minor)| minor.parse::<u8>().ok())
            .unwrap_or(0)
    }

    /// 新建接收器（初始 `AwaitingHello`）。
    #[must_use]
    pub fn new(policy: ReceiverPolicy) -> Self {
        Self {
            policy,
            phase: ReceiverPhase::AwaitingHello,
            buffer: Vec::new(),
            hello: None,
            last_sequence: 0,
            pending: VecDeque::new(),
            status: ReliabilitySnapshot {
                event_sequence: 0,
                dropped_event_count: 0,
                buffer_overflow_count: 0,
                collector_status: CollectorStatus::Idle,
                transport_status: TransportStatus::Handshaking,
                completeness: CompletenessIndicator::Unknown,
            },
            faults: Vec::new(),
            frames: 0,
            rejected_frames: 0,
            resumes: 0,
            pending_cancel: None,
            cancel_ack: None,
            peer_gone: false,
        }
    }

    /// 生效策略。
    #[must_use]
    pub const fn policy(&self) -> &ReceiverPolicy {
        &self.policy
    }

    /// 当前阶段。
    #[must_use]
    pub const fn phase(&self) -> ReceiverPhase {
        self.phase
    }

    /// 握手结果。
    #[must_use]
    pub fn hello(&self) -> Option<&AgentHello> {
        self.hello.as_ref()
    }

    /// §13.6 指标快照。
    #[must_use]
    pub const fn reliability(&self) -> ReliabilitySnapshot {
        self.status
    }

    /// 已解码帧数。
    #[must_use]
    pub const fn frames(&self) -> u64 {
        self.frames
    }

    /// 被拒帧数（拒因可在 [`faults`](Self::faults) 里回查）。
    #[must_use]
    pub const fn rejected_frames(&self) -> u64 {
        self.rejected_frames
    }

    /// 拒因清单。
    #[must_use]
    pub fn faults(&self) -> &[String] {
        &self.faults
    }

    /// 重连次数。
    #[must_use]
    pub const fn resumes(&self) -> u32 {
        self.resumes
    }

    /// 待消费的批次数。
    #[must_use]
    pub fn pending_batches(&self) -> usize {
        self.pending.len()
    }

    /// 尚未被消费的事件条数。
    #[must_use]
    pub fn pending_records(&self) -> usize {
        self.pending.iter().map(|count| usize::from(*count)).sum()
    }

    /// 缓冲里还没凑齐一帧的字节数（长度拒收后必须归零）。
    #[must_use]
    pub fn buffered_bytes(&self) -> usize {
        self.buffer.len()
    }

    /// 是否已经要求 agent 降速。
    #[must_use]
    pub fn wants_pacing(&self) -> bool {
        matches!(self.phase, ReceiverPhase::Paused)
    }

    /// 对端是否已经消失（消失后不得再安排重连）。
    #[must_use]
    pub const fn peer_gone(&self) -> bool {
        self.peer_gone
    }

    /// 最近一次取消回执。
    #[must_use]
    pub const fn cancel_ack(&self) -> Option<AgentCancelAck> {
        self.cancel_ack
    }

    /// 喂入字节流，返回解出的帧。
    ///
    /// 出错即断链（帧流已不可信，续读只会把错位数据当成事件），
    /// 且**缓冲一定被清空**——留着一堆无法解释的字节等于给自己造一个无界缓冲。
    pub fn feed(&mut self, chunk: &[u8]) -> Result<Vec<Ingested>, CloseCause> {
        if let ReceiverPhase::Closed(cause) = self.phase {
            self.rejected_frames += 1;
            return Err(cause);
        }
        self.buffer.extend_from_slice(chunk);
        let mut out = Vec::new();
        loop {
            if self.buffer.len() < FRAME_HEADER_BYTES {
                break;
            }
            if self.buffer[..4] != FRAME_MAGIC {
                return Err(self.fail(CloseCause::MalformedFrame("magic")));
            }
            let kind = match FrameKind::from_u8(self.buffer[4]) {
                Some(kind) => kind,
                None => return Err(self.fail(CloseCause::MalformedFrame("frame kind"))),
            };
            let declared = le_u32(&self.buffer, 5) as usize;
            if declared > self.policy.max_frame_bytes {
                return Err(self.fail(CloseCause::OversizedFrame {
                    declared,
                    limit: self.policy.max_frame_bytes,
                }));
            }
            let total = FRAME_HEADER_BYTES + declared;
            if self.buffer.len() < total {
                break;
            }
            let payload = self.buffer[FRAME_HEADER_BYTES..total].to_vec();
            self.buffer.drain(..total);
            self.frames += 1;
            match self.handle(kind, &payload) {
                Ok(item) => out.push(item),
                Err(cause) => return Err(self.fail(cause)),
            }
        }
        Ok(out)
    }

    /// 告知接收器「前 `batches` 批已被下游消费」，并在水位以下解除降速。
    ///
    /// 返回 `true` 表示本调用让通道从 `Paused` 回到 `Streaming`（调用方据此发
    /// [`CtlCommand::Resume`]，别让降速变成永久停摆）。
    pub fn note_consumed(&mut self, batches: usize) -> bool {
        for _ in 0..batches {
            self.pending.pop_front();
        }
        if self.pending_batches() <= self.policy.resume_batches {
            if let ReceiverPhase::Paused = self.phase {
                self.phase = ReceiverPhase::Streaming;
                self.status.transport_status = TransportStatus::Streaming;
                self.status.collector_status = CollectorStatus::Running;
                return true;
            }
        }
        false
    }

    /// 主动关闭通道。
    pub fn close(&mut self, cause: CloseCause) {
        self.phase = ReceiverPhase::Closed(cause);
        self.status.transport_status = TransportStatus::Fault;
        self.status.collector_status = CollectorStatus::Stopped;
        self.buffer.clear();
    }

    /// 本侧发命令给 agent（编码后交给传输层写出）。
    ///
    /// 同时登记取消状态：[`CtlCommand::Cancel`] 之后 [`Self::cancel_ack`] 才有资格
    /// 被接受，且必须任务号对得上——否则任何一条迟到回执都能把「已取消」写成事实。
    #[must_use]
    pub fn command(&mut self, command: CtlCommand) -> Vec<u8> {
        if let CtlCommand::Cancel { task_id } = command {
            self.pending_cancel = Some(task_id);
        }
        encode_command(&command)
    }

    /// 连接恢复：仅允许从 `Closed` 回到 `AwaitingHello`。
    ///
    /// 活着的通道不允许「重启握手」（那会绕过身份校验，见用例
    /// `a_live_channel_cannot_be_re_handshaked_to_swap_the_identity`）。
    #[must_use = "重连结果决定了还能不能继续采集，不得当成 void 调用"]
    pub fn restart(&mut self) -> Result<u32, CloseCause> {
        let ReceiverPhase::Closed(cause) = self.phase else {
            self.faults.push("在活跃通道上请求重新握手被拒".to_string());
            return Err(CloseCause::MalformedFrame("restart on a live channel"));
        };
        if self.peer_gone {
            return Err(cause);
        }
        self.phase = ReceiverPhase::AwaitingHello;
        self.hello = None;
        self.buffer.clear();
        self.pending.clear();
        self.resumes += 1;
        self.status.transport_status = TransportStatus::Reconnecting;
        Ok(self.resumes)
    }

    /// 处理一帧。
    fn handle(&mut self, kind: FrameKind, payload: &[u8]) -> Result<Ingested, CloseCause> {
        match kind {
            FrameKind::Hello => self.on_hello(payload).map(Ingested::Hello),
            FrameKind::Batch => self.on_batch(payload).map(Ingested::Batch),
            FrameKind::Discard => self.on_discard(payload).map(Ingested::Discard),
            FrameKind::Bye => self.on_bye(payload).map(Ingested::Bye),
            FrameKind::CancelAck => self.on_cancel_ack(payload).map(Ingested::CancelAck),
        }
    }

    /// 版本协商 + 身份校验。
    fn on_hello(&mut self, payload: &[u8]) -> Result<AgentHello, CloseCause> {
        if self.hello.is_some() {
            // 已经握手成功还再来一份 HELLO：换身份的 attempts 一律断链。
            return Err(CloseCause::MalformedFrame("second hello on a live channel"));
        }
        if payload.len() < HELLO_FIXED_BYTES {
            return Err(CloseCause::MalformedFrame("hello too short"));
        }
        let build_len = usize::from(payload[64]);
        if build_len > BUILD_MAX || payload.len() < HELLO_FIXED_BYTES + build_len {
            return Err(CloseCause::MalformedFrame("hello build length"));
        }
        let major = payload[0];
        let minor = payload[1];
        if major != Self::supported_major() {
            return Err(CloseCause::VersionRejected { major, minor });
        }
        if minor > Self::supported_minor() {
            self.faults.push(format!(
                "agent 次版本 {minor} 高于本侧 {}，按兼容子集接收并披露",
                Self::supported_minor()
            ));
        }
        let mut instance_bytes = [0u8; INSTANCE_BYTES];
        instance_bytes.copy_from_slice(&payload[16..32]);
        let instance_id = JvmInstanceId::from_uuid(Uuid::from_bytes(instance_bytes));
        if instance_id.is_nil() || instance_id != self.policy.expected_instance {
            return Err(CloseCause::IdentityMismatch);
        }
        if payload[32..32 + TOKEN_BYTES] != self.policy.shared_secret[..] {
            return Err(CloseCause::AuthMismatch);
        }
        let hello = AgentHello {
            major,
            minor,
            caps: le_u16(payload, 2),
            ring_capacity: le_u32(payload, 4),
            sequence_base: le_u64(payload, 8),
            instance_id,
            token: {
                let mut token = [0u8; TOKEN_BYTES];
                token.copy_from_slice(&payload[32..32 + TOKEN_BYTES]);
                token
            },
            build: String::from_utf8_lossy(
                &payload[HELLO_FIXED_BYTES..HELLO_FIXED_BYTES + build_len],
            )
            .into_owned(),
        };
        let verdict = self.judge_sequence(hello.sequence_base);
        if !verdict.is_contiguous() {
            self.faults
                .push(format!("握手序号续接判定 {}", verdict.label()));
        }
        self.phase = ReceiverPhase::Streaming;
        self.status.transport_status = TransportStatus::Streaming;
        self.status.collector_status = CollectorStatus::Running;
        if !hello.reports_discards() {
            // 对端不会主动报丢弃，序号就是唯一证据；一旦有序号缺口只能判 Unknown 而不是 Complete。
            self.status.completeness = CompletenessIndicator::Unknown;
        }
        self.hello = Some(hello.clone());
        Ok(hello)
    }

    /// 批量事件：长度式 + 序号续接 + 背压水位。
    fn on_batch(&mut self, payload: &[u8]) -> Result<AgentBatch, CloseCause> {
        if self.hello.is_none() {
            return Err(CloseCause::UnauthenticatedData);
        }
        if payload.len() < BATCH_HEADER_BYTES {
            return Err(CloseCause::MalformedFrame("batch too short"));
        }
        let count = usize::from(le_u16(payload, 8));
        if count == 0 {
            return Err(CloseCause::MalformedFrame("empty batch"));
        }
        let expected = BATCH_HEADER_BYTES + count.saturating_mul(EVENT_RECORD_BYTES);
        if payload.len() != expected {
            return Err(CloseCause::MalformedFrame(
                "batch length disagrees with count",
            ));
        }
        let mut records = Vec::with_capacity(count);
        for index in 0..count {
            let start = BATCH_HEADER_BYTES + index * EVENT_RECORD_BYTES;
            match EventRecord::from_slice(&payload[start..start + EVENT_RECORD_BYTES]) {
                Some(record) => records.push(record),
                None => return Err(CloseCause::MalformedFrame("truncated record")),
            }
        }
        let sequence_first = le_u64(payload, 0);
        let verdict = self.judge_sequence(sequence_first);
        let last = sequence_first.saturating_add(count as u64 - 1);
        // 缺口也要推进高水位：否则下一条会拿旧基线重算一次同样的缺口，
        // `Dropped Event Count` 会随批数线性膨胀（一个只会越算越大的假数字）。
        // 唯独重放不能推进——那是同一批事件的第二次投递，推进就等于否认重叠。
        if !matches!(verdict, ResumeVerdict::Replay { .. }) {
            self.last_sequence = last;
            self.status.event_sequence = last;
        }
        self.pending.push_back(count as u16);
        if self.pending_batches() >= self.policy.pause_batches {
            self.phase = ReceiverPhase::Paused;
            self.status.transport_status = TransportStatus::Streaming;
            self.status.collector_status = CollectorStatus::Backpressured;
        }
        Ok(AgentBatch {
            sequence_first,
            records,
        })
    }

    /// agent 侧丢弃上报：累计值取 max，**不相加**。
    fn on_discard(&mut self, payload: &[u8]) -> Result<AgentDiscard, CloseCause> {
        if self.hello.is_none() {
            return Err(CloseCause::UnauthenticatedData);
        }
        if payload.len() != DISCARD_BYTES {
            return Err(CloseCause::MalformedFrame("discard length"));
        }
        let report = AgentDiscard {
            dropped_total: le_u64(payload, 0),
            overflow_total: le_u64(payload, 8),
            ring_used: le_u32(payload, 16),
            probes_active: le_u16(payload, 20),
            caps: le_u16(payload, 22),
        };
        self.status.dropped_event_count = self.status.dropped_event_count.max(report.dropped_total);
        self.status.buffer_overflow_count =
            self.status.buffer_overflow_count.max(report.overflow_total);
        if report.dropped_total > 0 {
            self.status.completeness = CompletenessIndicator::Lossy;
            self.status.collector_status = CollectorStatus::Degraded;
        }
        Ok(report)
    }

    /// 对端告别。
    fn on_bye(&mut self, payload: &[u8]) -> Result<AgentBye, CloseCause> {
        if payload.len() != BYE_BYTES {
            return Err(CloseCause::MalformedFrame("bye length"));
        }
        let bye = AgentBye::from_code(payload[0]);
        let residual = le_u64(payload, 1);
        if residual > 0 {
            self.faults.push(format!(
                "卸载后仍有 {residual} 条残留事件被 agent 计入告别帧"
            ));
        }
        self.peer_gone = bye.means_target_gone();
        self.status.transport_status = TransportStatus::Closed;
        self.status.collector_status = CollectorStatus::Stopped;
        self.phase = ReceiverPhase::Closed(CloseCause::PeerClosed);
        self.buffer.clear();
        Ok(bye)
    }

    /// 取消回执：能力未声明、或任务号与本次发出的取消不一致，都不得当作取消证据。
    fn on_cancel_ack(&mut self, payload: &[u8]) -> Result<AgentCancelAck, CloseCause> {
        if payload.len() != CANCEL_ACK_BYTES {
            return Err(CloseCause::MalformedFrame("cancel ack length"));
        }
        let mut task_bytes = [0u8; INSTANCE_BYTES];
        task_bytes.copy_from_slice(&payload[..INSTANCE_BYTES]);
        let ack = AgentCancelAck {
            task_id: TaskId::from_uuid(Uuid::from_bytes(task_bytes)),
            stopped_probes: le_u16(payload, 16),
            drained_events: le_u64(payload, 18),
        };
        if !self.hello.as_ref().is_some_and(AgentHello::supports_cancel) {
            // 一个从未声明支持回执的对端交出了回执：它没有可引用的事实，
            // 收下就等于把「我们猜测探针已停」写成「对端确认已停」（§21.4）。
            self.faults
                .push("agent 未声明取消回执能力，其 CANCEL_ACK 仅记录不作证据".to_string());
            self.rejected_frames += 1;
            return Ok(ack);
        }
        if self.pending_cancel != Some(ack.task_id) {
            self.faults
                .push("收到未登记的取消回执，已记录但不作为取消证据".to_string());
            self.rejected_frames += 1;
            return Ok(ack);
        }
        self.cancel_ack = Some(ack);
        self.pending_cancel = None;
        Ok(ack)
    }

    /// 判定序号续接（`0` 表示全新会话，序号从 1 起）。
    fn judge_sequence(&mut self, first: u64) -> ResumeVerdict {
        if self.last_sequence == 0 || first == 0 {
            return ResumeVerdict::Fresh;
        }
        if first > self.last_sequence + 1 {
            let missing = first - self.last_sequence - 1;
            self.status.dropped_event_count =
                self.status.dropped_event_count.saturating_add(missing);
            // 只有「已知在丢」（Lossy）比「有缺口」更强。`Unknown` 必须能被改写：
            // 它当初只是因为对端不报丢弃而下的「无从判定」，现在序号自己供出了缺口，
            // 继续留着 Unknown 就是把一条确定的证据当成没证据。
            if self.status.completeness != CompletenessIndicator::Lossy {
                self.status.completeness = CompletenessIndicator::Gapped;
            }
            return ResumeVerdict::Gap { missing };
        }
        if first <= self.last_sequence {
            let overlap = self.last_sequence - first + 1;
            self.status.completeness = CompletenessIndicator::Unknown;
            self.faults
                .push(format!("序号回退 {overlap} 条，判为重放而不是新事件"));
            return ResumeVerdict::Replay { overlap };
        }
        ResumeVerdict::Contiguous
    }

    /// 记一次失败并落 `Closed`。
    fn fail(&mut self, cause: CloseCause) -> CloseCause {
        self.rejected_frames += 1;
        self.faults.push(format!("断链：{}", cause.label()));
        self.close(cause);
        cause
    }
}

/// 出站命令。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CtlCommand {
    /// 暂停投递
    Pause,
    /// 恢复投递
    Resume,
    /// 取消任务
    Cancel {
        /// 被取消的任务
        task_id: TaskId,
    },
    /// 停止探针
    Stop {
        /// 停止原因
        cause: StopCause,
    },
    /// 只停一个探针（§19.3 `ProbeController::stop(probe_id)` 的线上形状）。
    ///
    /// 与 [`CtlCommand::Stop`] 同传输码，只多 8 字节 `method_id`（见
    /// [`STOP_PROBE_BYTES`]）；`method_id` 是**字典里的 id**，不是 `jmethodID`——
    /// C 侧只认自己收到过的 id（偏差 D-197：id 由核心侧经 options 下发）。
    StopProbe {
        /// 被停探针的方法 id
        method_id: u64,
        /// 停止原因
        cause: StopCause,
    },
}

impl CtlCommand {
    /// 该命令的传输码。
    #[must_use]
    pub const fn kind(&self) -> CtlKind {
        match self {
            CtlCommand::Pause => CtlKind::Pause,
            CtlCommand::Resume => CtlKind::Resume,
            CtlCommand::Cancel { .. } => CtlKind::Cancel,
            CtlCommand::Stop { .. } | CtlCommand::StopProbe { .. } => CtlKind::Stop,
        }
    }
}

/// 编码一帧（含头）。
#[must_use]
pub fn encode_frame(code: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(FRAME_HEADER_BYTES + payload.len());
    out.extend_from_slice(&FRAME_MAGIC);
    out.push(code);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// 编码一条出站命令。
#[must_use]
pub fn encode_command(command: &CtlCommand) -> Vec<u8> {
    match command {
        CtlCommand::Pause | CtlCommand::Resume => encode_frame(command.kind().as_u8(), &[]),
        CtlCommand::Cancel { task_id } => {
            let mut payload = Vec::with_capacity(INSTANCE_BYTES);
            payload.extend_from_slice(task_id.as_uuid().as_bytes());
            encode_frame(command.kind().as_u8(), &payload)
        }
        CtlCommand::Stop { cause } => encode_frame(command.kind().as_u8(), &[cause.as_u8()]),
        CtlCommand::StopProbe { method_id, cause } => {
            let mut payload = [0u8; STOP_PROBE_BYTES];
            payload[0] = cause.as_u8();
            payload[1..].copy_from_slice(&method_id.to_le_bytes());
            encode_frame(command.kind().as_u8(), &payload)
        }
    }
}

/// 构造 `HELLO` 帧（与 C 侧 `write_hello` 同布局）。
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn build_hello(
    major: u8,
    minor: u8,
    caps: u16,
    ring_capacity: u32,
    sequence_base: u64,
    instance_id: JvmInstanceId,
    token: &[u8; TOKEN_BYTES],
    build: &str,
) -> Vec<u8> {
    let build = build.as_bytes();
    let build_len = build.len().min(BUILD_MAX);
    let mut payload = Vec::with_capacity(HELLO_FIXED_BYTES + build_len);
    payload.push(major);
    payload.push(minor);
    payload.extend_from_slice(&caps.to_le_bytes());
    payload.extend_from_slice(&ring_capacity.to_le_bytes());
    payload.extend_from_slice(&sequence_base.to_le_bytes());
    payload.extend_from_slice(instance_id.as_uuid().as_bytes());
    payload.extend_from_slice(token);
    payload.push(build_len as u8);
    payload.extend_from_slice(&build[..build_len]);
    encode_frame(FrameKind::Hello.as_u8(), &payload)
}

/// 构造 `BATCH` 帧。
#[must_use]
pub fn build_batch(sequence_first: u64, records: &[[u8; EVENT_RECORD_BYTES]]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(BATCH_HEADER_BYTES + records.len() * EVENT_RECORD_BYTES);
    payload.extend_from_slice(&sequence_first.to_le_bytes());
    payload.extend_from_slice(&(records.len() as u16).to_le_bytes());
    for record in records {
        payload.extend_from_slice(record);
    }
    encode_frame(FrameKind::Batch.as_u8(), &payload)
}

/// 构造 `DISCARD` 帧。
#[must_use]
pub fn build_discard(
    dropped_total: u64,
    overflow_total: u64,
    ring_used: u32,
    probes_active: u16,
    caps: u16,
) -> Vec<u8> {
    let mut payload = Vec::with_capacity(DISCARD_BYTES);
    payload.extend_from_slice(&dropped_total.to_le_bytes());
    payload.extend_from_slice(&overflow_total.to_le_bytes());
    payload.extend_from_slice(&ring_used.to_le_bytes());
    payload.extend_from_slice(&probes_active.to_le_bytes());
    payload.extend_from_slice(&caps.to_le_bytes());
    encode_frame(FrameKind::Discard.as_u8(), &payload)
}

/// 构造 `BYE` 帧。
#[must_use]
pub fn build_bye(reason: u8, residual_events: u64) -> Vec<u8> {
    let mut payload = Vec::with_capacity(BYE_BYTES);
    payload.push(reason);
    payload.extend_from_slice(&residual_events.to_le_bytes());
    encode_frame(FrameKind::Bye.as_u8(), &payload)
}

/// 构造 `CANCEL_ACK` 帧。
#[must_use]
pub fn build_cancel_ack(task_id: TaskId, stopped_probes: u16, drained_events: u64) -> Vec<u8> {
    let mut payload = Vec::with_capacity(CANCEL_ACK_BYTES);
    payload.extend_from_slice(task_id.as_uuid().as_bytes());
    payload.extend_from_slice(&stopped_probes.to_le_bytes());
    payload.extend_from_slice(&drained_events.to_le_bytes());
    encode_frame(FrameKind::CancelAck.as_u8(), &payload)
}

/// 组装一条定长记录（用例与真机侧共用，避免「测试自己造一套形状」）。
#[must_use]
pub fn build_record(
    method_id: u64,
    thread_id: u64,
    timestamp_nanos: i64,
    depth: u32,
    kind: u16,
    flags: u16,
    exception_tag: u64,
) -> [u8; EVENT_RECORD_BYTES] {
    let mut slot = [0u8; EVENT_RECORD_BYTES];
    slot[record_offset::METHOD_ID..record_offset::METHOD_ID + 8]
        .copy_from_slice(&method_id.to_le_bytes());
    slot[record_offset::THREAD_ID..record_offset::THREAD_ID + 8]
        .copy_from_slice(&thread_id.to_le_bytes());
    slot[record_offset::TIMESTAMP_NANOS..record_offset::TIMESTAMP_NANOS + 8]
        .copy_from_slice(&timestamp_nanos.to_le_bytes());
    slot[record_offset::DEPTH..record_offset::DEPTH + 4].copy_from_slice(&depth.to_le_bytes());
    slot[record_offset::KIND..record_offset::KIND + 2].copy_from_slice(&kind.to_le_bytes());
    slot[record_offset::FLAGS..record_offset::FLAGS + 2].copy_from_slice(&flags.to_le_bytes());
    slot[record_offset::EXCEPTION_TAG..record_offset::EXCEPTION_TAG + 8]
        .copy_from_slice(&exception_tag.to_le_bytes());
    slot
}

// ───────────────────────────── 小端读取（无外部依赖）─────────────────────────────

fn le_u16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn le_u32(bytes: &[u8], at: usize) -> u32 {
    let mut window = [0u8; 4];
    window.copy_from_slice(&bytes[at..at + 4]);
    u32::from_le_bytes(window)
}

fn le_u64(bytes: &[u8], at: usize) -> u64 {
    let mut window = [0u8; 8];
    window.copy_from_slice(&bytes[at..at + 8]);
    u64::from_le_bytes(window)
}

impl Default for ReceiverPolicy {
    fn default() -> Self {
        Self::new(JvmInstanceId::nil(), [0u8; TOKEN_BYTES])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 固例身份：握手必须对上它。
    fn instance() -> JvmInstanceId {
        JvmInstanceId::parse("01a241da-44cf-71d8-a355-1ee70e81f7db").expect("固定 UUID")
    }

    /// 另一个真实形状的身份（用于验证「形状合法但不是目标」而不是「解析失败」）。
    fn foreign_instance() -> JvmInstanceId {
        JvmInstanceId::parse("02b241da-44cf-71d8-a355-1ee70e81f7db").expect("固定 UUID")
    }

    fn token() -> [u8; TOKEN_BYTES] {
        [0x5a; TOKEN_BYTES]
    }

    fn caps_all() -> u16 {
        hello_cap::CANCEL_ACK | hello_cap::DISCARD_REPORT
    }

    fn hello_frame(caps: u16) -> Vec<u8> {
        hello_frame_from(instance(), caps)
    }

    fn hello_frame_from(from: JvmInstanceId, caps: u16) -> Vec<u8> {
        hello_frame_versioned(
            Receiver::supported_major(),
            Receiver::supported_minor(),
            caps,
            from,
        )
    }

    fn hello_frame_versioned(major: u8, minor: u8, caps: u16, from: JvmInstanceId) -> Vec<u8> {
        build_hello(
            major,
            minor,
            caps,
            4096,
            0,
            from,
            &token(),
            "jpa-agent-0.5.0",
        )
    }

    fn record(method: u64, thread: u64, nanos: i64, kind: u16) -> [u8; EVENT_RECORD_BYTES] {
        build_record(method, thread, nanos, 0, kind, 0, 0)
    }

    /// 已握手的接收器（后续用例只关心数据帧判定）。
    fn streaming(caps: u16) -> Receiver {
        let mut receiver = Receiver::new(ReceiverPolicy::new(instance(), token()));
        receiver.feed(&hello_frame(caps)).expect("握手必须成功");
        receiver
    }

    #[test]
    fn the_record_layout_is_the_one_the_planner_budgeted() {
        // 记录宽度必须等于 `planning/budget.rs` 算预算时用的那个数：两侧各自写 64
        // 的话，预算按 48 字节算、线上按 64 字节发，开销画像就成了假数字。
        assert_eq!(EVENT_RECORD_BYTES, 64);
        assert_eq!(RECORD_FIELD_COUNT, 8);
        assert_eq!(FRAME_HEADER_BYTES, 9);
        assert_eq!(
            HELLO_FIXED_BYTES,
            1 + 1 + 2 + 4 + 8 + INSTANCE_BYTES + TOKEN_BYTES + 1,
            "HELLO 定长部分必须等于逐字段宽度之和"
        );
        assert_eq!(record_offset::EXCEPTION_TAG + 8, record_offset::RESERVED);
        assert_eq!(EVENT_RECORD_BYTES - record_offset::RESERVED, 22);
    }

    #[test]
    fn the_eight_record_fields_do_not_overlap() {
        let slot = build_record(
            0x0101_0101_0101_0101,
            0x0202_0202_0202_0202,
            0x0303_0303_0303_0303,
            0x0404_0404,
            0x0505,
            0x0606,
            0x0707_0707_0707_0707,
        );
        let parsed = EventRecord::from_slice(&slot).expect("64 字节");
        assert_eq!(parsed.method_id(), 0x0101_0101_0101_0101);
        assert_eq!(parsed.thread_id(), 0x0202_0202_0202_0202);
        assert_eq!(parsed.timestamp_nanos(), 0x0303_0303_0303_0303);
        assert_eq!(parsed.depth(), 0x0404_0404);
        assert_eq!(parsed.kind(), 0x0505);
        assert_eq!(parsed.flags(), 0x0606);
        assert_eq!(parsed.exception_tag(), 0x0707_0707_0707_0707);
        assert!(parsed.reserved_is_clean(), "构造器不得脏化保留区");
        // 不足 64 字节只能返回 None：补零凑数会把一条截断记录读成合法事件。
        assert!(EventRecord::from_slice(&slot[..63]).is_none());
    }

    #[test]
    fn a_dirty_reserved_region_is_visible_to_the_decoder() {
        let mut slot = record(9, 1, 10, record_kind::ENTER);
        slot[record_offset::RESERVED] = 0xff;
        assert!(!EventRecord::from_slice(&slot)
            .expect("仍够宽")
            .reserved_is_clean());
        // pad 非零同样脏：它是 C 侧对齐假设失效的第一信号。
        let mut padded = record(9, 1, 10, record_kind::ENTER);
        padded[record_offset::PAD] = 1;
        assert!(!EventRecord::from_slice(&padded)
            .expect("仍够宽")
            .reserved_is_clean());
    }

    #[test]
    fn a_foreign_major_is_refused_before_any_event() {
        // §19.4 版本协商：主版本不符是断链，不是「按本侧语义试读」。
        let mut receiver = Receiver::new(ReceiverPolicy::new(instance(), token()));
        let frame =
            hello_frame_versioned(Receiver::supported_major() + 1, 0, caps_all(), instance());
        let cause = receiver.feed(&frame).expect_err("异主版本必须断链");
        assert!(matches!(
            cause,
            CloseCause::VersionRejected { major, minor } if major == Receiver::supported_major() + 1 && minor == 0
        ));
        assert_eq!(receiver.phase(), ReceiverPhase::Closed(cause));
        assert!(receiver.hello().is_none(), "协商失败不得留下半份握手事实");
        assert_eq!(receiver.buffered_bytes(), 0);
        // 已断的通道再喂字节，只能拿到同一个理由（不得悄悄复活）。
        assert_eq!(receiver.feed(&[0u8; 8]).expect_err("保持断链"), cause);
    }

    #[test]
    fn a_newer_minor_version_is_accepted_with_disclosure() {
        // 次版本向后兼容是 §19.4 的应有之义，但「按兼容子集接收」必须留痕。
        let mut receiver = Receiver::new(ReceiverPolicy::new(instance(), token()));
        let frame = hello_frame_versioned(
            Receiver::supported_major(),
            Receiver::supported_minor() + 1,
            caps_all(),
            instance(),
        );
        receiver.feed(&frame).expect("次版本更高仍可接收");
        assert_eq!(receiver.phase(), ReceiverPhase::Streaming);
        assert!(
            receiver.faults().iter().any(|f| f.contains("高于本侧")),
            "兼容性降级未披露"
        );
    }

    #[test]
    fn an_oversized_declared_length_is_refused_without_buffering() {
        // §19.4 消息长度限制 + §13.4「不得无限扩大缓冲区」：判定必须在分配之前。
        let mut header = Vec::new();
        header.extend_from_slice(&FRAME_MAGIC);
        header.push(FrameKind::Batch.as_u8());
        header.extend_from_slice(&((MAX_FRAME_BYTES + 1) as u32).to_le_bytes());
        let mut receiver = streaming(caps_all());
        let cause = receiver.feed(&header).expect_err("超限帧必须拒收");
        assert!(matches!(
            cause,
            CloseCause::OversizedFrame { declared, limit } if declared == MAX_FRAME_BYTES + 1 && limit == MAX_FRAME_BYTES
        ));
        assert_eq!(
            receiver.buffered_bytes(),
            0,
            "拒收后不得留下一堆无法解释的字节"
        );
        assert_eq!(receiver.rejected_frames(), 1);
    }

    #[test]
    fn the_declared_limit_is_the_shared_protocol_one() {
        // 本层不写第二份上限数字。
        assert_eq!(
            ReceiverPolicy::new(instance(), token()).max_frame_bytes,
            MAX_FRAME_BYTES
        );
        assert_eq!(MAX_FRAME_BYTES, 4 * 1024 * 1024);
    }

    #[test]
    fn data_before_the_handshake_kills_the_channel() {
        // §19.4 身份校验：未握手的数据连来源都不知道，写成「丢弃」就是伪造来源。
        let mut receiver = Receiver::new(ReceiverPolicy::new(instance(), token()));
        let batch = build_batch(1, &[record(7, 1, 100, record_kind::ENTER)]);
        assert_eq!(
            receiver.feed(&batch).expect_err("未认证数据必须断链"),
            CloseCause::UnauthenticatedData
        );
        assert!(receiver
            .faults()
            .iter()
            .any(|f| f.contains("UNAUTHENTICATED_DATA")));
        // DISCARD 也是数据：它能伪造「丢了 999 条」，同样不得在未握手时收下。
        let mut second = Receiver::new(ReceiverPolicy::new(instance(), token()));
        assert_eq!(
            second
                .feed(&build_discard(999, 9, 4096, 2, 0))
                .expect_err("未认证丢弃上报必须断链"),
            CloseCause::UnauthenticatedData
        );
        assert_eq!(second.reliability().dropped_event_count, 0);
    }

    #[test]
    fn an_identity_mismatch_and_a_bad_token_are_different_refusals() {
        // 「连错了机器」与「令牌不对」在审计里是两件事，合并就没法区分中间人与误装。
        let mut wrong_target = Receiver::new(ReceiverPolicy::new(instance(), token()));
        assert_eq!(
            wrong_target
                .feed(&hello_frame_from(foreign_instance(), caps_all()))
                .expect_err("身份不符必须断链"),
            CloseCause::IdentityMismatch
        );
        let mut nil_target = Receiver::new(ReceiverPolicy::new(instance(), token()));
        assert_eq!(
            nil_target
                .feed(&hello_frame_from(JvmInstanceId::nil(), caps_all()))
                .expect_err("nil 身份不得被当成匹配"),
            CloseCause::IdentityMismatch
        );
        let mut bad_token = Receiver::new(ReceiverPolicy::new(instance(), [0x11; TOKEN_BYTES]));
        assert_eq!(
            bad_token
                .feed(&hello_frame(caps_all()))
                .expect_err("令牌不符必须断链"),
            CloseCause::AuthMismatch
        );
    }

    #[test]
    fn a_hello_with_a_broken_build_length_is_refused() {
        // build_len 声称有 200 字节却没带：越界读必须在长度式上被挡住。
        let mut payload = vec![
            Receiver::supported_major(),
            Receiver::supported_minor(),
            0,
            0,
        ];
        payload.extend_from_slice(&[0u8; 4 + 8]);
        payload.extend_from_slice(instance().as_uuid().as_bytes());
        payload.extend_from_slice(&token());
        payload.push(200);
        let mut receiver = Receiver::new(ReceiverPolicy::new(instance(), token()));
        assert_eq!(
            receiver
                .feed(&encode_frame(FrameKind::Hello.as_u8(), &payload))
                .expect_err("声称长度不足必须断链"),
            CloseCause::MalformedFrame("hello build length")
        );
        let mut short = Receiver::new(ReceiverPolicy::new(instance(), token()));
        assert_eq!(
            short
                .feed(&encode_frame(FrameKind::Hello.as_u8(), &[0u8; 40]))
                .expect_err("定长部分不足必须断链"),
            CloseCause::MalformedFrame("hello too short")
        );
    }

    #[test]
    fn the_agent_build_string_is_capped_at_the_declared_maximum() {
        let frame = build_hello(
            Receiver::supported_major(),
            Receiver::supported_minor(),
            caps_all(),
            4096,
            0,
            instance(),
            &token(),
            &"b".repeat(BUILD_MAX * 3),
        );
        let mut receiver = Receiver::new(ReceiverPolicy::new(instance(), token()));
        receiver.feed(&frame).expect("截断后仍可握手");
        assert_eq!(receiver.hello().expect("已握手").build.len(), BUILD_MAX);
    }

    #[test]
    fn a_batch_whose_length_disagrees_with_its_count_is_refused() {
        // §19.4 批量事件传输：`10 + 64 × count` 是唯一合法长度式。按声称条数读会越界，
        // 按实际字节读会把半条记录当成一条。
        let mut payload = Vec::new();
        payload.extend_from_slice(&3u64.to_le_bytes());
        payload.extend_from_slice(&2u16.to_le_bytes());
        payload.extend_from_slice(&record(1, 1, 10, record_kind::ENTER));
        let mut receiver = streaming(caps_all());
        assert_eq!(
            receiver
                .feed(&encode_frame(FrameKind::Batch.as_u8(), &payload))
                .expect_err("长度与条数不符必须断链"),
            CloseCause::MalformedFrame("batch length disagrees with count")
        );
        // 零条数的批次不是「没数据」而是伪帧：它会白白占一个序号区间并让水位失真。
        let mut empty = streaming(caps_all());
        let mut zero = Vec::new();
        zero.extend_from_slice(&1u64.to_le_bytes());
        zero.extend_from_slice(&0u16.to_le_bytes());
        assert_eq!(
            empty
                .feed(&encode_frame(FrameKind::Batch.as_u8(), &zero))
                .expect_err("空批必须断链"),
            CloseCause::MalformedFrame("empty batch")
        );
    }

    #[test]
    fn a_wellformed_batch_is_read_field_by_field() {
        let mut receiver = streaming(caps_all());
        let first = record(11, 101, 1_000, record_kind::ENTER);
        let second = record(11, 101, 2_500, record_kind::EXIT);
        let out = receiver
            .feed(&build_batch(1, &[first, second]))
            .expect("合法批次必须收下");
        let Ingested::Batch(batch) = &out[0] else {
            panic!("应当解出批次: {out:?}");
        };
        assert_eq!(batch.len(), 2);
        assert_eq!(batch.sequence_first, 1);
        assert_eq!(batch.sequence_last(), 2);
        assert_eq!(batch.records[0].method_id(), 11);
        assert_eq!(batch.records[1].timestamp_nanos(), 2_500);
        assert_eq!(receiver.reliability().event_sequence, 2);
        assert_eq!(receiver.pending_batches(), 1);
        assert_eq!(receiver.pending_records(), 2);
    }

    #[test]
    fn pacing_is_demanded_before_the_queue_overflows() {
        // §19.4 背压：接收侧只发 PAUSE，不在这里丢数据（丢弃归 normalizer）。
        let mut policy = ReceiverPolicy::new(instance(), token());
        policy.pause_batches = 3;
        policy.resume_batches = 1;
        let mut receiver = Receiver::new(policy);
        receiver.feed(&hello_frame(caps_all())).expect("握手");
        for index in 0..2 {
            receiver
                .feed(&build_batch(
                    1 + index,
                    &[record(1, 1, index as i64, record_kind::ENTER)],
                ))
                .expect("批次应收下");
        }
        assert!(
            !receiver.wants_pacing(),
            "未到高水位就要求降速会把开销压到 agent 侧"
        );
        receiver
            .feed(&build_batch(3, &[record(1, 1, 3, record_kind::ENTER)]))
            .expect("批次应收下");
        assert!(receiver.wants_pacing());
        assert_eq!(receiver.phase(), ReceiverPhase::Paused);
        assert_eq!(
            receiver.reliability().collector_status,
            CollectorStatus::Backpressured
        );
        assert_eq!(
            receiver.pending_records(),
            3,
            "降速不是丢弃：已收条数必须原样保留"
        );
        // 水位以下才解除降速（迟滞否则会让 agent 在边界上反复抖动）。
        assert!(!receiver.note_consumed(1), "仍在低水位之上");
        assert_eq!(receiver.phase(), ReceiverPhase::Paused);
        assert!(receiver.note_consumed(2), "回落到低水位应返回解除信号");
        assert_eq!(receiver.phase(), ReceiverPhase::Streaming);
        assert_eq!(receiver.pending_batches(), 0);
        assert_eq!(
            receiver.reliability().collector_status,
            CollectorStatus::Running
        );
    }

    #[test]
    fn a_replayed_sequence_is_never_read_as_contiguous() {
        // §19.4 连接恢复：重放意味着同一批事件的第二次投递，当成新事件会把一次调用数成两次。
        let mut receiver = streaming(caps_all());
        let frame = build_batch(1, &[record(1, 1, 10, record_kind::ENTER)]);
        receiver.feed(&frame).expect("首批");
        let before = receiver.reliability();
        receiver.feed(&frame).expect("重放帧形状合法");
        let after = receiver.reliability();
        assert_eq!(
            after.event_sequence, before.event_sequence,
            "重放不得推进高水位"
        );
        assert_eq!(after.completeness, CompletenessIndicator::Unknown);
        assert!(!after.completeness.is_assertable());
        assert!(receiver
            .faults()
            .iter()
            .any(|f| f.contains("重放") && f.contains("序号回退")));
    }

    #[test]
    fn a_sequence_gap_becomes_a_dropped_count_and_advances_the_ceiling() {
        // 序号缺口是 `Dropped Event Count` 的唯一可信代理（agent 不报丢弃时）。
        let mut receiver = streaming(0);
        receiver
            .feed(&build_batch(1, &[record(1, 1, 10, record_kind::ENTER)]))
            .expect("首批");
        assert_eq!(
            receiver.reliability().completeness,
            CompletenessIndicator::Unknown,
            "未声明丢弃上报能力的对端不能默认判为完整"
        );
        receiver
            .feed(&build_batch(4, &[record(1, 1, 40, record_kind::ENTER)]))
            .expect("缺口帧仍可解");
        let snapshot = receiver.reliability();
        assert_eq!(snapshot.dropped_event_count, 2, "2、3 两条缺失");
        assert_eq!(snapshot.completeness, CompletenessIndicator::Gapped);
        assert_eq!(
            snapshot.event_sequence, 4,
            "缺口后必须推进高水位，否则丢弃数会脉上加成"
        );
        // 推进后再接上连续批次：不应重复计入同一段缺口。
        receiver
            .feed(&build_batch(5, &[record(1, 1, 50, record_kind::ENTER)]))
            .expect("续接");
        assert_eq!(
            receiver.reliability().dropped_event_count,
            2,
            "缺口不得被计两次"
        );
        assert_eq!(receiver.reliability().event_sequence, 5);
    }

    #[test]
    fn a_cancel_without_declared_support_is_not_claimed() {
        // 从未声明会回 CANCEL_ACK 的对端交出了回执：它没有可引用的事实。
        let mut receiver = streaming(0);
        assert!(!receiver.hello().expect("已握手").supports_cancel());
        let task = TaskId::new();
        // 即使对端不会回执，取消仍必须能下发（回执只是证据，不是前提）。
        assert!(!receiver
            .command(CtlCommand::Cancel { task_id: task })
            .is_empty());
        receiver
            .feed(&build_cancel_ack(task, 3, 10))
            .expect("帧本身合法");
        assert!(receiver.cancel_ack().is_none(), "未声明的能力不得凭空出现");
        assert_eq!(receiver.rejected_frames(), 1);
        assert!(receiver
            .faults()
            .iter()
            .any(|f| f.contains("未声明取消回执能力")));
    }

    #[test]
    fn an_ack_for_another_task_is_not_cancel_evidence() {
        let mut receiver = streaming(caps_all());
        assert!(receiver.hello().expect("已握手").supports_cancel());
        let task = TaskId::new();
        assert!(
            !receiver
                .command(CtlCommand::Cancel { task_id: task })
                .is_empty(),
            "取消命令必须能被编码下发"
        );
        receiver
            .feed(&build_cancel_ack(TaskId::new(), 1, 1))
            .expect("帧合法");
        assert!(
            receiver.cancel_ack().is_none(),
            "迟到的旧任务回执不能算本任务已取消"
        );
        let ack = AgentCancelAck {
            task_id: task,
            stopped_probes: 4,
            drained_events: 99,
        };
        receiver
            .feed(&build_cancel_ack(task, 4, 99))
            .expect("帧合法");
        assert_eq!(receiver.cancel_ack(), Some(ack));
    }

    #[test]
    fn a_live_channel_cannot_be_re_handshaked_to_swap_the_identity() {
        // 活通道上再来一份 HELLO 是换身份攻击面，必须拒；restart 只能从 Closed 走。
        let mut receiver = streaming(caps_all());
        assert!(receiver.restart().is_err(), "活跃通道不得重新握手");
        let swap = hello_frame_from(foreign_instance(), caps_all());
        assert_eq!(
            receiver.feed(&swap).expect_err("第两份 HELLO 必须被拒"),
            CloseCause::MalformedFrame("second hello on a live channel")
        );
        assert_eq!(
            receiver.hello().expect("原握手仍在").instance_id,
            instance()
        );
        // 正常关闭后可以重连，且重连后旧事实不得残留。
        let mut closed = streaming(caps_all());
        closed.close(CloseCause::LocalClosed);
        assert_eq!(closed.restart().expect("允许重连"), 1);
        assert_eq!(closed.phase(), ReceiverPhase::AwaitingHello);
        assert!(closed.hello().is_none());
        assert_eq!(closed.pending_batches(), 0);
        assert_eq!(closed.buffered_bytes(), 0);
        assert_eq!(
            closed.reliability().transport_status,
            TransportStatus::Reconnecting
        );
    }

    #[test]
    fn a_bye_naming_target_exit_blocks_the_reconnect() {
        let mut gone = streaming(caps_all());
        let out = gone.feed(&build_bye(2, 7)).expect("告别帧应解出");
        assert_eq!(out[0], Ingested::Bye(AgentBye::TargetExiting));
        assert!(gone.peer_gone());
        assert_eq!(gone.reliability().transport_status, TransportStatus::Closed);
        assert_eq!(gone.phase(), ReceiverPhase::Closed(CloseCause::PeerClosed));
        assert!(gone.restart().is_err(), "目标已退出不得安排重连");
        assert!(
            gone.faults().iter().any(|f| f.contains("残留事件")),
            "卸载后仍有事件必须披露"
        );
        let mut detached = streaming(caps_all());
        detached.feed(&build_bye(1, 0)).expect("告别帧应解出");
        assert!(!detached.peer_gone(), "正常卸载不是目标消失");
        assert!(detached.restart().is_ok());
    }

    #[test]
    fn the_hello_debug_never_leaks_the_token() {
        // §17.2 明令禁止采集认证令牌：进 Debug 就等于进日志。
        let receiver = streaming(caps_all());
        let text = format!("{:?}", receiver.hello().expect("已握手"));
        assert!(text.contains("REDACTED"), "令牌字段必须被脱敏");
        assert!(!text.contains("5a5a5a"), "令牌原文泄露到 Debug");
        assert!(text.contains("jpa-agent-0.5.0"), "构建串仅供披露，应当可见");
    }

    #[test]
    fn the_record_debug_prints_fields_not_bytes() {
        let slot = record(12, 34, 56, record_kind::EXIT);
        let text = format!("{:?}", EventRecord::from_slice(&slot).expect("已构造"));
        assert!(text.contains("method_id: 12"), "记录 Debug 应可读: {text}");
        assert!(text.contains("timestamp_nanos: 56"));
        assert!(!text.contains("["), "不应把整块字节打进日志");
    }

    #[test]
    fn discard_reports_accumulate_as_a_maximum_not_a_sum() {
        // agent 报的是累计值，相加会把一次溢出数成 N 次。
        let mut receiver = streaming(caps_all());
        receiver
            .feed(&build_discard(5, 2, 4096, 3, 0))
            .expect("丢弃上报应收下");
        receiver
            .feed(&build_discard(3, 1, 4096, 3, 0))
            .expect("较小的累计值不报错");
        let snapshot = receiver.reliability();
        assert_eq!(snapshot.dropped_event_count, 5);
        assert_eq!(snapshot.buffer_overflow_count, 2);
        assert_eq!(snapshot.completeness, CompletenessIndicator::Lossy);
        assert_eq!(snapshot.collector_status, CollectorStatus::Degraded);
        // 丢弃为零时不得把完整性判成丢失。
        let mut quiet = streaming(caps_all());
        quiet
            .feed(&build_discard(0, 0, 10, 3, 0))
            .expect("零丢弃上报");
        assert_eq!(
            quiet.reliability().completeness,
            CompletenessIndicator::Unknown,
            "未声明丢弃上报时未知仍是唯一结论"
        );
    }

    #[test]
    fn the_inbound_channel_cannot_carry_a_control_frame() {
        // 入站/出站类别分开定义是安全要求：能被对端写入的控制帧 = 反向控制通道。
        for code in CtlKind::ALL {
            let mut receiver = Receiver::new(ReceiverPolicy::new(instance(), token()));
            assert_eq!(
                receiver
                    .feed(&encode_frame(code.as_u8(), &[]))
                    .expect_err("控制帧码不在入站空间"),
                CloseCause::MalformedFrame("frame kind")
            );
        }
        let outbound: Vec<u8> = CtlKind::ALL.iter().map(|kind| kind.as_u8()).collect();
        let inbound: Vec<u8> = FrameKind::ALL
            .iter()
            .copied()
            .map(FrameKind::as_u8)
            .collect();
        for code in &outbound {
            assert!(!inbound.contains(code), "入站与出站传输码空间重叠: {code}");
        }
    }

    #[test]
    fn an_unknown_frame_kind_is_a_break_not_a_skip() {
        for code in [0u8, 6, 9, 255] {
            let mut receiver = streaming(caps_all());
            assert_eq!(
                receiver
                    .feed(&encode_frame(code, &[0u8; 4]))
                    .expect_err("未知类别必须断链"),
                CloseCause::MalformedFrame("frame kind"),
                "类别 {code} 被当没看见"
            );
        }
        assert!(FrameKind::from_u8(0).is_none());
        assert!(FrameKind::from_u8(6).is_none());
    }

    #[test]
    fn a_magic_mismatch_is_refused_before_the_kind_is_read() {
        let mut receiver = streaming(caps_all());
        let mut forged = vec![b'X', b'P', b'D', b'F'];
        forged.push(FrameKind::Batch.as_u8());
        forged.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(
            receiver.feed(&forged).expect_err("魔数不符必须断链"),
            CloseCause::MalformedFrame("magic")
        );
        assert_eq!(receiver.buffered_bytes(), 0);
    }

    #[test]
    fn a_truncated_frame_waits_for_the_rest_of_the_stream() {
        let mut receiver = Receiver::new(ReceiverPolicy::new(instance(), token()));
        let frame = hello_frame(caps_all());
        let (head, tail) = frame.split_at(frame.len() / 2);
        assert!(receiver.feed(head).expect("半个帧不是错误").is_empty());
        assert_eq!(receiver.phase(), ReceiverPhase::AwaitingHello);
        assert!(receiver.buffered_bytes() > 0);
        let out = receiver.feed(tail).expect("补齐后应解帧");
        assert_eq!(out.len(), 1);
        assert!(matches!(out[0], Ingested::Hello(_)));
        assert_eq!(receiver.buffered_bytes(), 0, "凑齐一帧就应从缓冲里取走");
        // 只到帧头：声明长度已知但载荷未到，仍属等待而不是拒收。
        let mut header_only = streaming(caps_all());
        let batch = build_batch(9, &[record(1, 1, 10, record_kind::ENTER)]);
        let (header, body) = batch.split_at(FRAME_HEADER_BYTES);
        assert!(header_only.feed(header).expect("帧头合法").is_empty());
        assert_eq!(header_only.buffered_bytes(), FRAME_HEADER_BYTES);
        assert_eq!(header_only.feed(body).expect("载荷补齐").len(), 1);
    }

    #[test]
    fn two_frames_in_one_chunk_are_both_delivered_in_order() {
        let mut receiver = Receiver::new(ReceiverPolicy::new(instance(), token()));
        let mut chunk = hello_frame(caps_all());
        chunk.extend_from_slice(&build_batch(
            1,
            &[
                record(1, 1, 10, record_kind::ENTER),
                record(1, 1, 20, record_kind::EXIT),
            ],
        ));
        chunk.extend_from_slice(&build_discard(0, 0, 100, 1, 0));
        let out = receiver.feed(&chunk).expect("三个帧均应解出");
        assert_eq!(out.len(), 3);
        assert!(matches!(out[0], Ingested::Hello(_)));
        assert!(matches!(out[1], Ingested::Batch(_)));
        assert!(matches!(out[2], Ingested::Discard(_)));
        assert_eq!(receiver.frames(), 3);
        assert_eq!(receiver.buffered_bytes(), 0);
    }

    #[test]
    fn five_inbound_frame_kinds_are_the_protocol_surface() {
        for kind in FrameKind::ALL {
            assert_eq!(FrameKind::from_u8(kind.as_u8()), Some(kind));
        }
        let labels: Vec<&str> = FrameKind::ALL
            .iter()
            .copied()
            .map(FrameKind::label)
            .collect();
        assert_eq!(
            labels,
            vec!["HELLO", "BATCH", "DISCARD", "BYE", "CANCEL_ACK"]
        );
    }

    #[test]
    fn stop_cause_absorbs_every_cancel_reason_without_losing_one() {
        let mapped: Vec<StopCause> = CancelReason::ALL
            .iter()
            .map(|reason| StopCause::from_cancel_reason(*reason))
            .collect();
        assert_eq!(mapped.len(), 7, "§7.6 七值必须逐个映射");
        assert_eq!(
            mapped,
            vec![
                StopCause::UserRequested,
                StopCause::TimedOut,
                StopCause::BudgetExceeded,
                StopCause::SecurityStop,
                StopCause::SecurityStop,
                StopCause::InternalFault,
                StopCause::Unknown,
            ]
        );
        for cause in StopCause::ALL {
            assert_eq!(StopCause::from_u8(cause.as_u8()), cause);
        }
        assert_eq!(StopCause::from_u8(99), StopCause::Unknown, "未知码不得猜档");
    }

    #[test]
    fn the_receiver_exposes_exactly_the_first_three_reliability_metrics() {
        // §13.6 六项里接收侧只拥有前三项的原始事实，但快照必须是完整的六字段形状。
        let mut receiver = streaming(caps_all());
        receiver
            .feed(&build_batch(1, &[record(1, 1, 10, record_kind::ENTER)]))
            .expect("批次");
        receiver
            .feed(&build_discard(4, 1, 4096, 2, 0))
            .expect("丢弃上报");
        let snapshot = receiver.reliability();
        assert_eq!(ReliabilitySnapshot::METRIC_COUNT, 6);
        let json = serde_json::to_value(snapshot).expect("快照可序列化");
        assert_eq!(
            json.as_object().expect("对象形状").len(),
            ReliabilitySnapshot::METRIC_COUNT
        );
        assert_eq!(json["event_sequence"], 1);
        assert_eq!(json["dropped_event_count"], 4);
        assert_eq!(json["buffer_overflow_count"], 1);
        assert_eq!(json["collector_status"], "DEGRADED");
        assert_eq!(json["transport_status"], "STREAMING");
        assert_eq!(json["completeness"], "LOSSY");
    }

    #[test]
    fn the_close_cause_reuses_the_shared_error_vocabulary() {
        let cases = [
            (
                CloseCause::VersionRejected { major: 9, minor: 0 },
                ErrorKind::UnsupportedVersion,
                ExitCode::CapabilityUnsupported,
            ),
            (
                CloseCause::IdentityMismatch,
                ErrorKind::PermissionDenied,
                ExitCode::PermissionDenied,
            ),
            (
                CloseCause::AuthMismatch,
                ErrorKind::PermissionDenied,
                ExitCode::PermissionDenied,
            ),
            (
                CloseCause::OversizedFrame {
                    declared: 1,
                    limit: 0,
                },
                ErrorKind::ResourceExhausted,
                ExitCode::ResourceLimit,
            ),
            (
                CloseCause::MalformedFrame("magic"),
                ErrorKind::CorruptedData,
                ExitCode::ParseFailure,
            ),
            (
                CloseCause::UnauthenticatedData,
                ErrorKind::CorruptedData,
                ExitCode::ParseFailure,
            ),
            (
                CloseCause::PeerClosed,
                ErrorKind::InternalFailure,
                ExitCode::TargetUnreachable,
            ),
            (
                CloseCause::LocalClosed,
                ErrorKind::InternalFailure,
                ExitCode::GeneralFailure,
            ),
        ];
        let mut seen_labels: Vec<&str> = Vec::new();
        for (cause, kind, code) in cases {
            let error = cause.to_error();
            assert_eq!(error.kind(), kind, "{cause:?} 的分类不合适");
            assert_eq!(error.exit_code(), code, "{cause:?} 的退出码不合适");
            assert!(
                error.summary().contains(reason_hint(cause)),
                "{cause:?} 的摘要没带上可回查的理由: {}",
                error.summary()
            );
            seen_labels.push(cause.label());
        }
        // 八种断链理由必须各 自占一个落盘词：合并就等于抹掉一类失败。
        let before = seen_labels.len();
        seen_labels.sort_unstable();
        seen_labels.dedup();
        assert_eq!(seen_labels.len(), before, "断链理由的落盘标签出现了重合");
        assert_eq!(before, 8);
    }

    /// 每种断链理由在摘要里必须留下的字面量（不进诊断键就只能从摘要里回查）。
    fn reason_hint(cause: CloseCause) -> &'static str {
        match cause {
            CloseCause::VersionRejected { .. } => "不被支持",
            CloseCause::OversizedFrame { .. } => "超过上限",
            CloseCause::MalformedFrame(_) => "帧形状不合法",
            other => other.label(),
        }
    }

    #[test]
    fn outbound_commands_are_encoded_with_the_shared_frame_header() {
        let task = TaskId::new();
        let cancel = encode_command(&CtlCommand::Cancel { task_id: task });
        assert_eq!(&cancel[..4], &FRAME_MAGIC);
        assert_eq!(cancel[4], CtlKind::Cancel.as_u8());
        assert_eq!(
            le_u32(&cancel, 5) as usize,
            INSTANCE_BYTES,
            "CANCEL 的载荷就是任务号"
        );
        assert_eq!(&cancel[FRAME_HEADER_BYTES..], task.as_uuid().as_bytes());
        let stop = encode_command(&CtlCommand::Stop {
            cause: StopCause::BudgetExceeded,
        });
        assert_eq!(stop[4], CtlKind::Stop.as_u8());
        assert_eq!(
            &stop[FRAME_HEADER_BYTES..],
            &[StopCause::BudgetExceeded.as_u8()]
        );
        for command in [CtlCommand::Pause, CtlCommand::Resume] {
            let bytes = encode_command(&command);
            assert_eq!(bytes.len(), FRAME_HEADER_BYTES, "无载荷命令不得带尾巴");
        }
    }

    #[test]
    fn a_single_probe_stop_shares_the_stop_code_and_carries_the_id_little_endian() {
        // D-198 的可测面：单探针停止不得占一个新传输码（那会改变 CtlKind 基数），
        // 而载荷必须是 `cause(1) + method_id(8 LE)`——C 侧 `reader_main` 就按这个
        // 偏移读（`le_u64(payload + 1)`），两边差一个字节就是停错探针。
        let single = encode_command(&CtlCommand::StopProbe {
            method_id: 0x0102_0304_0506_0708,
            cause: StopCause::UserRequested,
        });
        assert_eq!(single[4], CtlKind::Stop.as_u8(), "同传输码");
        assert_eq!(
            le_u32(&single, 5) as usize,
            STOP_PROBE_BYTES,
            "单探针停止的载荷是 9 字节"
        );
        let payload = &single[FRAME_HEADER_BYTES..];
        assert_eq!(payload[0], StopCause::UserRequested.as_u8());
        assert_eq!(
            u64::from_le_bytes(payload[1..].try_into().unwrap()),
            0x0102_0304_0506_0708
        );
        // 全局停与单探针停必须能只凭载荷长度区分（C 侧就是 `len >= 9` 判的）。
        let global = encode_command(&CtlCommand::Stop {
            cause: StopCause::BudgetExceeded,
        });
        assert_eq!(le_u32(&global, 5) as usize, STOP_GLOBAL_BYTES);
        assert_eq!(
            global[4], single[4],
            "两者共用 Stop 传输码：新造一个码就会破 CtlKind 的基数守护"
        );
    }

    #[test]
    fn an_unknown_bye_reason_stays_unknown() {
        // 读不回不得猜成「正常卸载」：那会把崩溃卸载写成成功卸载。
        for code in [0u8, 5, 200] {
            assert_eq!(
                AgentBye::from_code(code),
                AgentBye::Unknown(code),
                "告别码 {code} 被猜了一个档位"
            );
            assert!(!AgentBye::from_code(code).means_target_gone());
        }
        assert!(AgentBye::TargetExiting.means_target_gone());
        assert!(!AgentBye::BufferExhausted.means_target_gone());
    }

    #[test]
    fn the_supported_version_is_read_from_the_shared_protocol() {
        // 本层不另写一份协议版本数字。
        assert_eq!(Receiver::supported_major(), 1);
        assert_eq!(Receiver::supported_minor(), 0);
    }
}
