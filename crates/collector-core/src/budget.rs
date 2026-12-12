//! 在线预算：目标 JVM 侧的采样频率上限、事件速率上限、并行度与**丢弃计数**
//! （计划 §Stage 3 `budget.rs`；`JPA-09-004 §17.4` 开销画像八原则的可执行面）。
//!
//! # 本模块只做「在线专属量」，其余一律复用既有杠杆
//!
//! 计划原文：「复用 `kernel::procres` + `task::resource` 既有杠杆（磁盘 statvfs / RSS /
//! CPU 时间），新增**在线专属量**」。落成三行对照：
//!
//! | 杠杆 | 归属 | 本模块的用法 |
//! |---|---|---|
//! | 磁盘写前水位 | `kernel::procres::usable_disk_bytes` → `task::resource::reserve_disk` | 只调，不重写 statvfs 逻辑 |
//! | RSS 双源证据 | `kernel::procres::check_memory_evidence` → `task::resource::EnvironmentProbe` | 只调，`memory_suspicious()` 一并透出 |
//! | 句柄上限 | `kernel::procres::file_handle_limit` → `task::resource::HandleBudget` | 持 `Arc<HandleBudget>`，一次进程一份 |
//! | 准入七步 | `task::resource::ResourceLedger::admit_real` | 组合而不是复制 |
//! | **采样频率上限** | 本模块 | 离线解析侧不存在这个概念 |
//! | **事件速率上限** | 本模块 | 同上（Bridge 是持续流，批处理不是） |
//! | **丢弃计数** | 本模块 | `dropped_count` 不得静默（计划原文） |
//!
//! 复用 `task::resource` 需要 `jpa-collector-core → jpa-task` 这条边，而 §Stage 1 的
//! 依赖表允许组合里没写它——两处计划字面不一致，裁定与依据登记为入口文档 **D-126**。
//! 裁定的落点是：这条边**只允许走到 `jpa_task::resource` 与 `jpa_task::core::definition`**，
//! 不得碰 `jpa_task::{scheduler, manager, worker}`。理由是「不建第二套调度器」（计划
//! 「明确不做」第 7 条）：借用它的预算算术不等于把采集交给它调度，调度住在
//! `jpa-diagnostics::task`（Stage 7）。该边界由用例 [`crate::budget`] 下方的
//! `scheduler_levers_are_not_imported` 用源码扫描钉住——纯依赖关系查不出这种越界，
//! `cargo tree` 上 `jpa-task` 是一个整体。
//!
//! # 三条不能弯的口径
//!
//! 1. **超频即拒，不静默降频**（[`OnlineBudget::clamp_sampling`] 返回 `Err` 而不是
//!    改小间隔）。计划 §Stage 4 `policy_templates.rs` 原文「超预算即拒即审，不得静默
//!    降频」；`JPA-09-004 §17.4` 第 3 条要求「固定参数」——一次被悄悄降频的采样会让
//!    开销画像与结论都失去可比性，而且报告里看不出发生过什么。
//! 2. **并行度默认 4，禁止用 `available_parallelism()` 当 worker 数**（计划 §Stage 3
//!    原文，依据 POC-08 实测）。本机核数只作为**披露信息**保留（[`OnlineBudget::host_cores_hint`]），
//!    永不参与并行度取值；用例 [`parallelism_never_follows_host_core_count`] 钉住这点。
//! 3. **丢弃必须有名有姓**（[`DropKind`] 三值 + thread-local 计数）。丢弃量与完整性是
//!    两个字段（见 `contract::CollectionResult` 的说明），合成一支会把一次正常背压
//!    降频读成一次失败采集——P6 已钉的「静默丢数据」形状。

use std::cell::Cell;
use std::path::Path;
use std::sync::Arc;

use jpa_kernel::JpaError;
use jpa_task::core::definition::{ResourceRequest, TaskPriority};
use jpa_task::resource::{
    Admission, AdmissionDecision, EnvironmentProbe, HandleBudget, ResourceBudget, ResourceLedger,
    ResourceQuota,
};
use serde::{Deserialize, Serialize};

use crate::contract::{DroppedCounts, SamplingPolicy};

// ───────────────────────────── 常量与默认值 ─────────────────────────────

/// 采集调度并行度默认值（计划 §Stage 3 原文：「默认 4（≈本机 8 逻辑核一半）」）。
///
/// 这是**常量**而不是 `available_parallelism() / 2`：POC-08 的实测结论是并行度与
/// 核数不成正比，把公式写进代码等于把一个已被推翻的假设重新固化成"看起来自适应"。
pub const DEFAULT_PARALLELISM: u32 = 4;

/// 并行度硬上限（高于此值即属配置错误，不是"更快"）。
pub const MAX_PARALLELISM: u32 = 8;

/// 默认采样频率上限（毫赫兹，1 000 mHz = 1 Hz）。
///
/// 1 Hz 是 WP-P7-005 五族实时指标的默认节奏；上限取 2 倍默认值，留出「手动快采」
/// 的臂而不至于让调用方把间隔写成 0。`JPA-03-002 §8` 要求的是「每目标最大频率」，
/// 具体阈值按 O3 纪律**先定后测**：本值在 POC-14 B 臂（低开销监控）之前不会因数据改动，
/// 若实测要求放宽，必须走偏差而不是改常量凑数。
pub const DEFAULT_MAX_SAMPLING_MILLIHERTZ: u64 = 2_000;

/// 默认事件速率上限（条/秒，Bridge 心跳与 JFR 事件流共用这一支）。
///
/// 与帧速率（[`DEFAULT_MAX_FRAME_RATE_PER_SEC`]）分开是有意的：一条事件可能占多帧，
/// 反过来一帧也可能带多条事件。合成一个上限会让「大批小事件」与「小批大帧」互相遮蔽。
pub const DEFAULT_MAX_EVENT_RATE_PER_SEC: u64 = 10_000;

/// 默认帧速率上限（帧/秒）。
pub const DEFAULT_MAX_FRAME_RATE_PER_SEC: u64 = 2_000;

/// 默认磁盘写前水位（字节）。
///
/// 与 `task::resource` 的离线侧水位同值口径，取 1 GiB：在线产物里只有 heap dump 会
/// 真正吃磁盘（`ArtifactKind::is_high_cost`），而一次 dump 失败在写满的盘上表现为
/// 一个**截断文件**——比拒绝更难诊断。
pub const DEFAULT_DISK_WATERMARK_BYTES: u64 = 1024 * 1024 * 1024;

/// 单次会话默认磁盘申请（字节）：thread dump / JFR chunk 的量级。
pub const DEFAULT_SESSION_DISK_BYTES: u64 = 512 * 1024 * 1024;

/// 堆转储会话的磁盘申请（字节）——高开销产物必须显式换档，不得沿用默认值。
pub const HEAP_DUMP_SESSION_DISK_BYTES: u64 = 8 * 1024 * 1024 * 1024;

/// 单次会话默认内存申请（字节）。
pub const DEFAULT_SESSION_MEMORY_BYTES: u64 = 256 * 1024 * 1024;

// ───────────────────────────── 丢弃计数（thread-local） ─────────────────────────────
//
// 计划 §Stage 3 第 114 行的教训（POC-15）：全局原子量会被并发测试污染，既造假红又造假绿。
// 于是「一次会话内丢了多少」只能住在 thread_local；跨会话总量另由 `totals` 走原子，
// 两层各自可断言。protocol.rs 的帧计数是同一形状（那里管解码，这里管预算触发）。

/// 丢弃发生的类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DropKind {
    /// 采样点：采集慢于周期时的背压丢点（`JPA-03-002 §8`）
    Point,
    /// 事件：桥侧事件速率超限
    Event,
    /// 帧：解码护栏拒绝（由 `protocol::FrameStream` 汇入）
    Frame,
}

impl DropKind {
    /// 三类丢弃（计数与报告用，不用裸下标）。
    pub const ALL: [DropKind; 3] = [DropKind::Point, DropKind::Event, DropKind::Frame];

    /// 规范标签。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            DropKind::Point => "DROP_POINT",
            DropKind::Event => "DROP_EVENT",
            DropKind::Frame => "DROP_FRAME",
        }
    }
}

thread_local! {
    /// 本线程（≈本会话）丢弃的采样点数。
    static DROP_POINTS: Cell<u64> = const { Cell::new(0) };
    /// 本线程丢弃的事件数。
    static DROP_EVENTS: Cell<u64> = const { Cell::new(0) };
    /// 本线程丢弃的帧数。
    static DROP_FRAMES: Cell<u64> = const { Cell::new(0) };
}

/// 跨线程总量：仅用于「本进程一共丢了多少」的粗画像。
pub mod totals {
    use std::sync::atomic::{AtomicU64, Ordering};

    /// 进程级丢弃采样点数。
    pub static POINTS: AtomicU64 = AtomicU64::new(0);
    /// 进程级丢弃事件数。
    pub static EVENTS: AtomicU64 = AtomicU64::new(0);
    /// 进程级丢弃帧数。
    pub static FRAMES: AtomicU64 = AtomicU64::new(0);

    /// 三项总量快照（不保证同一时刻，只用于画像）。
    #[must_use]
    pub fn snapshot() -> (u64, u64, u64) {
        (
            POINTS.load(Ordering::Relaxed),
            EVENTS.load(Ordering::Relaxed),
            FRAMES.load(Ordering::Relaxed),
        )
    }
}

/// 记一次丢弃，返回本线程该类别累计值（调用方可直接用返回值写日志，不必再读一次）。
///
/// 返回值**不带** `#[must_use]`：「丢弃不得静默」不是靠「不读返回值就报警」钉住的
/// ——丢弃量已经进了 thread-local，会话收尾必须走 [`dropped_snapshot`] 与
/// [`has_undisclosed_drops`]（用例 `drop_counters_are_thread_local_and_never_silent` 钉住）。
pub fn record_drop(kind: DropKind) -> u64 {
    let (slot, global) = match kind {
        DropKind::Point => (&DROP_POINTS, &totals::POINTS),
        DropKind::Event => (&DROP_EVENTS, &totals::EVENTS),
        DropKind::Frame => (&DROP_FRAMES, &totals::FRAMES),
    };
    let observed = slot.with(|counter| {
        let next = counter.get().saturating_add(1);
        counter.set(next);
        next
    });
    global.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    observed
}

/// 一次批量丢弃（背压一次丢 N 个点比循环调用 N 次更贴近事实：它们发生在同一时刻）。
pub fn record_drops(kind: DropKind, count: u64) -> u64 {
    let (slot, global) = match kind {
        DropKind::Point => (&DROP_POINTS, &totals::POINTS),
        DropKind::Event => (&DROP_EVENTS, &totals::EVENTS),
        DropKind::Frame => (&DROP_FRAMES, &totals::FRAMES),
    };
    let observed = slot.with(|counter| {
        let next = counter.get().saturating_add(count);
        counter.set(next);
        next
    });
    global.fetch_add(count, std::sync::atomic::Ordering::Relaxed);
    observed
}

/// 本线程当前的丢弃台账（可直接赋给 [`CollectionResult::dropped`]）。
#[must_use]
pub fn dropped_snapshot() -> DroppedCounts {
    DroppedCounts {
        points: DROP_POINTS.with(Cell::get),
        events: DROP_EVENTS.with(Cell::get),
        frames: DROP_FRAMES.with(Cell::get),
    }
}

/// 清零本线程的丢弃台账（一次采集开始前调用）。
///
/// 只提供清零，不提供读进程总量的捷径——「忘了清零」应当表现为一个可见的大数字，
/// 而不是被隐藏在一个不存在的"自动按会话切分"假象里。
pub fn reset_drops() {
    DROP_POINTS.with(|counter| counter.set(0));
    DROP_EVENTS.with(|counter| counter.set(0));
    DROP_FRAMES.with(|counter| counter.set(0));
}

/// 本线程是否有未披露的丢弃（会话收尾时的断言点）。
#[must_use]
pub fn has_undisclosed_drops() -> bool {
    dropped_snapshot().any()
}

// ───────────────────────────── 速率闸（滑动窗口，thread-local） ─────────────────────────────

/// 事件速率闸的一个窗口。
///
/// 用「窗口内已受理条数 + 窗口起点秒」而不是令牌桶：令牌桶要维护浮点余额，
/// 而在线侧真正要回答的问题只有一个——**这一秒已经放进来多少条**。
/// 桶深与余额的区分在这里没有意义，但「窗口边界重置」的语义必须显式，
/// 否则一个长会话会累积出一个永不触发的高速限制。
#[derive(Debug, Clone, Copy, Default)]
struct RateGate {
    /// 当前窗口起点（Unix 秒）
    window_started_at: u64,
    /// 当前窗口内已受理条数
    accepted: u64,
}

impl RateGate {
    fn admit(&mut self, now_seconds: u64, ceiling: u64) -> bool {
        if ceiling == 0 {
            return false;
        }
        if self.window_started_at != now_seconds {
            self.window_started_at = now_seconds;
            self.accepted = 0;
        }
        if self.accepted >= ceiling {
            return false;
        }
        self.accepted = self.accepted.saturating_add(1);
        true
    }
}

thread_local! {
    /// 本线程的事件速率闸。
    static EVENT_GATE: std::cell::RefCell<RateGate> = const { std::cell::RefCell::new(RateGate { window_started_at: 0, accepted: 0 }) };
    /// 本线程的帧速率闸。
    static FRAME_GATE: std::cell::RefCell<RateGate> = const { std::cell::RefCell::new(RateGate { window_started_at: 0, accepted: 0 }) };
}

/// 速率闸的窗口时钟（Unix 秒）。
///
/// 这里**故意不用** `kernel::Timestamp`：`Timestamp::now()` 的归一化结果可能是 `None`
/// （落在单调钟域），而速率闸需要一个必然可用的粗粒度秒数。用它做**数据时间戳**
/// 会是错的（那要求披露时钟域与来源），用它回答「现在是第几秒」只是内部窗口切分——
/// 两种用途不同，混用会让「闸有没有开」依赖于时间戳能否归一化这一无关事实。
fn window_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

// ───────────────────────────── 在线预算 ─────────────────────────────

/// 一次在线采集的预算。
///
/// `base` 与 `ledger` 是**既有**杠杆的载体，本结构只在它们之上加在线专属量；
/// 任何「重新算一遍磁盘余量」的写法在这里都是错的（`JPA-09-004 §17.4` 第 8 条
/// 「前后对比」要求两侧用的是同一把尺）。
#[derive(Debug, Clone)]
pub struct OnlineBudget {
    /// 总量与保留额（复用 `task::resource::ResourceBudget`）
    pub base: ResourceBudget,
    /// 目标 JVM 侧采样频率上限，单位毫赫兹（`JPA-03-002 §8`「每目标最大频率」）
    pub max_sampling_millihertz: u64,
    /// 事件速率上限（条/秒）
    pub max_event_rate_per_sec: u64,
    /// 帧速率上限（帧/秒）
    pub max_frame_rate_per_sec: u64,
    /// 采集调度并行度（默认 [`DEFAULT_PARALLELISM`]）
    pub parallelism: u32,
    /// 磁盘写前水位
    pub disk_watermark_bytes: u64,
    /// 单会话磁盘申请
    pub session_disk_bytes: u64,
    /// 单会话内存申请
    pub session_memory_bytes: u64,
    /// 句柄台账（一进程一份，故用 Arc）
    handles: Arc<HandleBudget>,
    /// 准入账本（一进程一份，同上）
    ledger: Arc<ResourceLedger>,
    /// 优先级：在线采集是后台量，**不得**动用交互保留额（§8.3 语义）
    priority: TaskPriority,
}

impl Default for OnlineBudget {
    fn default() -> Self {
        Self::online_default(DEFAULT_SESSION_DISK_BYTES)
    }
}

impl OnlineBudget {
    /// 在线默认预算（堆转储一类的普通高产出会话）。
    #[must_use]
    pub fn online_default(session_disk_bytes: u64) -> Self {
        let total = ResourceQuota {
            cpu_units: DEFAULT_PARALLELISM,
            memory_bytes: 2 * DEFAULT_SESSION_MEMORY_BYTES,
            io_weight: 1,
            disk_bytes: session_disk_bytes.saturating_mul(2),
        };
        // 保留额给交互/关键任务留底：在线采集被拒是可接受的，把机器拖住不是。
        let reserved = ResourceQuota {
            cpu_units: 1,
            memory_bytes: DEFAULT_SESSION_MEMORY_BYTES / 2,
            io_weight: 0,
            disk_bytes: session_disk_bytes / 2,
        };
        Self {
            base: ResourceBudget::new(total, reserved),
            max_sampling_millihertz: DEFAULT_MAX_SAMPLING_MILLIHERTZ,
            max_event_rate_per_sec: DEFAULT_MAX_EVENT_RATE_PER_SEC,
            max_frame_rate_per_sec: DEFAULT_MAX_FRAME_RATE_PER_SEC,
            parallelism: DEFAULT_PARALLELISM,
            disk_watermark_bytes: DEFAULT_DISK_WATERMARK_BYTES,
            session_disk_bytes,
            session_memory_bytes: DEFAULT_SESSION_MEMORY_BYTES,
            handles: Arc::new(HandleBudget::from_process()),
            ledger: Arc::new(ResourceLedger::new()),
            priority: TaskPriority::P4Low,
        }
    }

    /// 堆转储会话的预算：磁盘申请换档，其余不变（**只有磁盘变**是刻意的——
    /// 一次 heap dump 不会因为要 8 GiB 就允许把采样频率调高）。
    #[must_use]
    pub fn heap_dump() -> Self {
        Self::online_default(HEAP_DUMP_SESSION_DISK_BYTES)
    }

    // ── 在线专属闸 ──

    /// 采样频率是否超限（只判不改，钳制的语义是「拒绝」）。
    #[must_use]
    pub fn sampling_within_ceiling(&self, policy: &SamplingPolicy) -> bool {
        policy.requested_millihertz() <= self.max_sampling_millihertz
    }

    /// 钳制采样策略：超限即**拒并给数字**，绝不静默降频。
    pub fn clamp_sampling(&self, policy: &SamplingPolicy) -> Result<(), JpaError> {
        let requested = policy.requested_millihertz();
        if requested <= self.max_sampling_millihertz {
            return Ok(());
        }
        Err(JpaError::resource_exhausted(format!(
            "采样频率超限：请求 {} mHz，上限 {} mHz（超频不静默降频，须显式改预算）",
            requested, self.max_sampling_millihertz
        ))
        .with_module("jpa-collector-core::budget")
        .with_operation("clamp_sampling")
        .with_diagnostic("requested_millihertz", requested.to_string())
        .with_diagnostic("limit_millihertz", self.max_sampling_millihertz.to_string()))
    }

    /// 受理一条事件；超限即记丢弃并返回 `false`（调用方**必须**在结果里披露丢弃数）。
    pub fn admit_event(&self) -> bool {
        let granted = EVENT_GATE.with(|gate| {
            gate.borrow_mut()
                .admit(window_seconds(), self.max_event_rate_per_sec)
        });
        if !granted {
            record_drop(DropKind::Event);
        }
        granted
    }

    /// 受理一帧；超限即记丢弃并返回 `false`。
    pub fn admit_frame(&self) -> bool {
        let granted = FRAME_GATE.with(|gate| {
            gate.borrow_mut()
                .admit(window_seconds(), self.max_frame_rate_per_sec)
        });
        if !granted {
            record_drop(DropKind::Frame);
        }
        granted
    }

    /// 因背压丢弃一批采样点（采集慢于周期时的正常结果，仍要计数）。
    pub fn note_backpressure_drops(&self, count: u64) -> u64 {
        record_drops(DropKind::Point, count)
    }

    // ── 既有杠杆的组合 ──

    /// 采集一次真实环境读数（RSS 双源 + 句柄 + 写前磁盘）。
    ///
    /// `disk_path` 为 `None` 时跳过磁盘项而不是伪造一个健康值（`EnvironmentProbe`
    /// 的既有纪律，R-15 族）。
    pub fn probe(&self, disk_path: Option<&Path>) -> Result<EnvironmentProbe, JpaError> {
        EnvironmentProbe::capture(
            disk_path,
            self.session_disk_bytes,
            self.disk_watermark_bytes,
            &self.handles,
        )
    }

    /// 会话启动前的资源准入：先环境实测，再走 §8.4 七步纯算术。
    ///
    /// 返回的 [`BudgetCheck`] 保留结论与决策痕迹（`step` / `detail`），因为
    /// WP-P7-010 的「资源评估段」要求「不足即拒并**给数字**」——只返回 `bool`
    /// 会把那四个字丢掉。
    pub fn admit_session(&self, disk_path: Option<&Path>) -> Result<BudgetCheck, JpaError> {
        let request = self.session_request();
        let env = self.probe(disk_path)?;
        let decision = self
            .ledger
            .admit_real(&request, self.priority, &self.base, &env);
        Ok(BudgetCheck {
            granted: decision.is_granted(),
            admission: decision.admission.clone(),
            granted_quota: decision.granted,
            step: decision.step,
            detail: decision.detail,
            memory_suspicious: env.memory_suspicious(),
            disk_reserved: env
                .disk
                .as_ref()
                .is_some_and(|reservation| reservation.granted()),
        })
    }

    /// 本预算下会话的资源申请（CPU 单元 = 并行度，其余按会话档位）。
    #[must_use]
    pub fn session_request(&self) -> ResourceRequest {
        ResourceRequest {
            cpu_units: self.parallelism,
            memory_bytes: self.session_memory_bytes,
            io_weight: 1,
            disk_bytes: self.session_disk_bytes,
            max_parallelism: self.parallelism,
        }
    }

    /// 句柄上限与当前用量（Bridge 启动前后各读一次，差值即泄漏信号）。
    #[must_use]
    pub fn handle_usage(&self) -> (u64, u64) {
        (self.handles.in_use(), self.handles.limit())
    }

    /// 句柄台账（Stage 3 `bridge.rs` 在每次管道/文件打开前取 guard 用同一个实例）。
    #[must_use]
    pub fn handles(&self) -> &Arc<HandleBudget> {
        &self.handles
    }

    /// 本机核数提示，**只用于披露**，不参与任何并行度取值（见模块头第 2 条口径）。
    ///
    /// 保留这个入口是为了让报告能写出「本机 8 核但并行度取 4」这条真实差异；
    /// 若哪天有人把它的返回值喂给 `parallelism`，用例
    /// [`parallelism_never_follows_host_core_count`] 会当场判红。
    #[must_use]
    pub fn host_cores_hint() -> usize {
        std::thread::available_parallelism().map_or(0, usize::from)
    }
}

// 上限与配额相等 ⇒ 两个预算可互为替身。
///
/// **故意不用 `derive`**：`handles` / `ledger` 是 `Arc`，自动派生会逐层比较到
/// 句柄台账的实时用量——那等于把「两份配置相同的预算」判为不等，而它们在
/// 幂等重放（`JPA-05-001 §7.5`）里必须是同一个预算。同样，**实时用量不进等式**：
/// 它不是身份，两次读取本来就该不同。
impl PartialEq for OnlineBudget {
    fn eq(&self, other: &Self) -> bool {
        self.base == other.base
            && self.max_sampling_millihertz == other.max_sampling_millihertz
            && self.max_event_rate_per_sec == other.max_event_rate_per_sec
            && self.max_frame_rate_per_sec == other.max_frame_rate_per_sec
            && self.parallelism == other.parallelism
            && self.disk_watermark_bytes == other.disk_watermark_bytes
            && self.session_disk_bytes == other.session_disk_bytes
            && self.session_memory_bytes == other.session_memory_bytes
            && self.priority == other.priority
            && self.handles.limit() == other.handles.limit()
    }
}

/// [`OnlineBudget::admit_session`] 的结论：判定 + 可行动的数字。
#[derive(Debug, Clone, PartialEq)]
pub struct BudgetCheck {
    /// 是否放行
    pub granted: bool,
    /// 原始准入结论（保留给审计，不落第二套结论枚举）
    pub admission: Admission,
    /// 实际授予的配额（未授予时为零）
    pub granted_quota: ResourceQuota,
    /// 命中的 §8.4 步骤
    pub step: u8,
    /// 人读说明（含四个数字）
    pub detail: String,
    /// RSS 双源是否可疑（可疑要披露，不是静默理由）
    pub memory_suspicious: bool,
    /// 磁盘预留是否成功
    pub disk_reserved: bool,
}

impl BudgetCheck {
    /// 拒绝时的可行动原因；放行时 `None`。
    #[must_use]
    pub fn refusal(&self) -> Option<&str> {
        if self.granted {
            None
        } else {
            Some(self.detail.as_str())
        }
    }

    /// 转统一错误（拒绝路径专用；错误码走 `RESOURCE_LIMIT`，CLI 据此非零退出）。
    pub fn to_error(&self) -> Option<JpaError> {
        if self.granted {
            return None;
        }
        match &self.admission {
            Admission::Denied(exhausted) => Some(exhausted.to_error()),
            other => Some(
                JpaError::resource_exhausted(if self.detail.is_empty() {
                    format!("采集会话未获准入：{}", other.label())
                } else {
                    self.detail.clone()
                })
                .with_module("jpa-collector-core::budget")
                .with_operation("admit_session")
                .with_diagnostic("admission", other.label())
                .with_diagnostic("step", self.step.to_string()),
            ),
        }
    }
}

/// 并行度钳制：越界即夹到 [`MAX_PARALLELISM`]，0 视为「未配置」回落到默认值。
///
/// 这是本模块**唯一**允许静默调整的地方，且调整的是自己的配置项而不是用户的请求：
/// 传 0 或 64 都不是「一次采集的语义」，而是预算构造错误；与之对照，采样频率是
/// 用户明确请求的量，改它必须显式报错。两者的差别就是本函数与
/// [`OnlineBudget::clamp_sampling`] 分成两个 API 的理由。
#[must_use]
pub fn clamp_parallelism(requested: u32) -> u32 {
    if requested == 0 {
        return DEFAULT_PARALLELISM;
    }
    requested.min(MAX_PARALLELISM)
}

/// 预算摘要（CLI `jpa monitor` 与审计用；结构化而不是拼一大串）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct BudgetSummary {
    /// 采样频率上限（mHz）
    pub max_sampling_millihertz: u64,
    /// 事件速率上限（条/秒）
    pub max_event_rate_per_sec: u64,
    /// 帧速率上限（帧/秒）
    pub max_frame_rate_per_sec: u64,
    /// 并行度
    pub parallelism: u32,
    /// 磁盘水位
    pub disk_watermark_bytes: u64,
    /// 会话磁盘申请
    pub session_disk_bytes: u64,
    /// 会话内存申请
    pub session_memory_bytes: u64,
    /// 磁盘总配额
    pub disk_quota_bytes: u64,
    /// 内存总配额
    pub memory_quota_bytes: u64,
}

impl OnlineBudget {
    /// 结构化摘要（报告与 `jpa jvm capabilities` 的预算段）。
    #[must_use]
    pub fn summary(&self) -> BudgetSummary {
        BudgetSummary {
            max_sampling_millihertz: self.max_sampling_millihertz,
            max_event_rate_per_sec: self.max_event_rate_per_sec,
            max_frame_rate_per_sec: self.max_frame_rate_per_sec,
            parallelism: self.parallelism,
            disk_watermark_bytes: self.disk_watermark_bytes,
            session_disk_bytes: self.session_disk_bytes,
            session_memory_bytes: self.session_memory_bytes,
            disk_quota_bytes: self.base.total.disk_bytes,
            memory_quota_bytes: self.base.total.memory_bytes,
        }
    }

    /// 判定表要用的 `AdmissionDecision` 形状（`diagnostics` 侧记录决策链时复用，
    /// 避免为同一个结论再造一个枚举）。
    #[must_use]
    pub fn decision_of(&self, check: &BudgetCheck) -> AdmissionDecision {
        AdmissionDecision {
            admission: check.admission.clone(),
            granted: check.granted_quota,
            step: check.step,
            detail: check.detail.clone(),
        }
    }
}

// ─────────────────────────────── 用例 ───────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_kernel::Duration;

    fn policy_every(nanos: i64) -> SamplingPolicy {
        SamplingPolicy::new(Duration::from_nanos(nanos), Duration::ZERO)
    }

    #[test]
    fn default_parallelism_is_four_not_half_the_host_cores() {
        // 计划 §Stage 3 原文的两条一起钉：默认 4，且不是从核数算出来的。
        assert_eq!(DEFAULT_PARALLELISM, 4);
        assert_eq!(OnlineBudget::default().parallelism, DEFAULT_PARALLELISM);
        assert_eq!(MAX_PARALLELISM, 8);
        assert!(
            clamp_parallelism(0) == DEFAULT_PARALLELISM,
            "0 必须回落到默认而不是保留 0（0 worker 的会话永远不产出）"
        );
        assert_eq!(clamp_parallelism(64), MAX_PARALLELISM);
        assert_eq!(clamp_parallelism(3), 3, "范围内的值不得被改动");
    }

    #[test]
    fn parallelism_never_follows_host_core_count() {
        // 反证：实现若改成 `available_parallelism()/2`，本例在核数不是 8、9 的机器上
        // 判红（12 核 ⇒ 6，4 核 ⇒ 2）；重合的那一格由
        // `available_parallelism_is_read_only_for_disclosure` 逐行核对源码兜住。
        let cores = OnlineBudget::host_cores_hint();
        assert_eq!(
            OnlineBudget::default().parallelism,
            DEFAULT_PARALLELISM,
            "并行度随本机核数漂移：POC-08 的结论被推翻了，必须走偏差而不是改代码"
        );
        assert!(
            cores >= 1,
            "披露读数不得是 0，否则报告里「本机 N 核」是假话"
        );
        // 上一版这里补的是 `assert_eq!(cores / 2, parallelism)`：注释写「常量不等于
        // 公式」，代码断的却是**相等**——它在 8 核机上靠巧合通过，换机必红（实测本机
        // 12 核 ⇒ left 6 / right 4）。方向写反的判据不能留给换机碰运气（D-344 同族：
        // 过宽/错位判据），结构性反证本就有专门的源码逐行用例承担。
        eprintln!(
            "[宿主披露] 本机 {cores} 核，并行度仍取常数 {DEFAULT_PARALLELISM}（半核公式会给 {}）",
            cores / 2
        );
    }

    #[test]
    fn over_frequency_is_rejected_not_silently_clamped() {
        let budget = OnlineBudget::default();
        let legal = policy_every(1_000_000_000);
        assert!(budget.sampling_within_ceiling(&legal));
        assert!(budget.clamp_sampling(&legal).is_ok());

        // 200 ms = 5 Hz > 2 Hz 上限：必须报错，且**原对象不变**（钳制不是改写）。
        let illegal = policy_every(200_000_000);
        let requested = illegal.requested_millihertz();
        let error = budget
            .clamp_sampling(&illegal)
            .expect_err("超频必须被拒，不能静默降频");
        assert!(
            requested > budget.max_sampling_millihertz,
            "夹具本身要成立：{requested} mHz 应超过上限"
        );
        assert_eq!(
            illegal.interval,
            Duration::from_nanos(200_000_000),
            "被拒的策略必须原样留在调用方手里，静默改小间隔就是把拒绝伪装成成功"
        );
        assert!(error.summary().contains("采样频率超限"));
        assert!(
            error.summary().contains(&requested.to_string()),
            "拒绝要给数字：{}",
            error.summary()
        );
    }

    #[test]
    fn zero_interval_is_treated_as_fastest_and_rejected() {
        // `requested_millihertz` 对 <=0 间隔返回 u64::MAX，钳制必须接住这一支而不是除零。
        let budget = OnlineBudget::default();
        let mut eager = policy_every(1_000_000_000);
        eager.interval = Duration::ZERO;
        assert_eq!(eager.requested_millihertz(), u64::MAX);
        assert!(!budget.sampling_within_ceiling(&eager));
        assert!(budget.clamp_sampling(&eager).is_err());
    }

    #[test]
    fn drop_counters_are_thread_local_and_never_silent() {
        // POC-15 反证用例的预算侧对应物：跨线程不得互相污染。
        reset_drops();
        assert_eq!(record_drop(DropKind::Point), 1);
        assert_eq!(record_drop(DropKind::Point), 2);
        assert_eq!(record_drops(DropKind::Event, 7), 7);
        let local = dropped_snapshot();
        assert_eq!((local.points, local.events, local.frames), (2, 7, 0));
        assert!(local.any());
        assert_eq!(local.total(), 9);

        let observed_in_thread = std::thread::spawn(|| {
            let fresh = dropped_snapshot();
            let bumped = record_drop(DropKind::Frame);
            (fresh, bumped)
        })
        .join()
        .expect("线程必须正常退出");

        assert_eq!(
            observed_in_thread.0,
            DroppedCounts::default(),
            "新线程看到了别的线程的丢弃量：计数没做成 thread-local"
        );
        assert_eq!(observed_in_thread.1, 1);
        // 主线程的 frames 不受影响，但 events 的总量必须包含子线程那一次。
        assert_eq!(dropped_snapshot().frames, 0);
        assert_eq!(dropped_snapshot().points, 2);

        let aggregate = totals::snapshot();
        assert!(
            aggregate.0 >= 2 && aggregate.1 >= 7 && aggregate.2 >= 1,
            "总量必须单调不回退：{aggregate:?}"
        );

        reset_drops();
        let cleared = dropped_snapshot();
        assert!(!cleared.any(), "清零只清本线程，本线程清零后必须为空");
    }

    #[test]
    fn event_rate_gate_opens_closes_and_resets_on_window_boundary() {
        let budget = OnlineBudget {
            max_event_rate_per_sec: 3,
            ..OnlineBudget::default()
        };
        reset_drops();
        // 同一秒内前 3 条放行、第 4 条拒并计数。窗口边界取决于真实时钟，
        // 因此这里只断「放行数不超过上限 + 被拒必有丢弃记录」这一不依赖时序的下界。
        let mut accepted = 0_u64;
        for _ in 0..6 {
            if budget.admit_event() {
                accepted = accepted.saturating_add(1);
            }
        }
        assert!(
            accepted <= 3,
            "一窗口内放行 {accepted} 条，超过上限 3：速率闸没生效"
        );
        assert!(accepted < 6, "6 条全过说明速率闸形同虚设（上限 3）");
        let dropped = dropped_snapshot();
        assert_eq!(
            dropped.events,
            6_u64.saturating_sub(accepted),
            "被拒的事件必须逐条进丢弃计数，不得静默"
        );
        assert_eq!(dropped.points, 0, "事件丢弃不得冒名成采样点丢弃");
        reset_drops();
    }

    #[test]
    fn frame_rate_is_a_separate_ceiling_from_event_rate() {
        // 两支上限各管各的：调事件上限不应让帧放行数变化（合并成一支就会）。
        let budget = OnlineBudget {
            max_event_rate_per_sec: 1,
            max_frame_rate_per_sec: 100,
            ..OnlineBudget::default()
        };
        reset_drops();
        assert!(budget.admit_frame());
        assert!(budget.admit_frame());
        assert_eq!(dropped_snapshot().frames, 0);
        assert!(budget.admit_event());
        assert!(!budget.admit_event());
        let counts = dropped_snapshot();
        assert_eq!((counts.events, counts.frames), (1, 0));
        reset_drops();
    }

    #[test]
    fn heap_dump_budget_only_changes_the_disk_demand() {
        let normal = OnlineBudget::default();
        let dumper = OnlineBudget::heap_dump();
        assert_eq!(
            dumper.session_disk_bytes, HEAP_DUMP_SESSION_DISK_BYTES,
            "堆转储必须换档（计划 §Stage 6：资源评估段要给出数字）"
        );
        assert!(dumper.session_disk_bytes > normal.session_disk_bytes);
        assert_eq!(
            dumper.max_sampling_millihertz, normal.max_sampling_millihertz,
            "要更多磁盘不等于允许更高采样频率——两个旋钮必须独立"
        );
        assert_eq!(dumper.parallelism, normal.parallelism);
        assert_eq!(dumper.disk_watermark_bytes, normal.disk_watermark_bytes);
    }

    #[test]
    fn admission_reuse_surfaces_the_four_numbers_and_a_step() {
        // 复用 task::resource 的证据：拒绝结论里必须带 LimitKind 的四个数字，
        // 自己新写一个「资源不足」字符串就把它们丢了（R-15 族）。
        let budget = OnlineBudget {
            base: ResourceBudget::new(
                ResourceQuota {
                    cpu_units: 1,
                    memory_bytes: 1024,
                    io_weight: 1,
                    disk_bytes: 1024,
                },
                ResourceQuota::zero(),
            ),
            ..OnlineBudget::default()
        };
        let check = budget
            .admit_session(None)
            .expect("环境读数不得因路径缺位而失败");
        assert!(!check.granted, "1 KiB 内存配额下 256 MiB 申请必须被拒");
        assert!(check.step > 0, "决策要留下 §8.4 的步骤痕迹");
        let error = check.to_error().expect("拒绝必须能转成带退出码的错误");
        let summary = error.summary();
        assert!(
            summary.contains("限额") && summary.contains("已用") && summary.contains("申请")
                || summary.contains("未获准入")
                || summary.contains("超限"),
            "拒绝要给可行动的数字：{summary}"
        );
        assert_eq!(
            error.exit_code(),
            jpa_kernel::ExitCode::ResourceLimit,
            "预算拒绝必须走 RESOURCE_LIMIT，CLI 据此非零退出"
        );
        assert!(check.refusal().is_some());
    }

    #[test]
    fn admission_grants_when_quotas_are_generous() {
        let budget = OnlineBudget {
            base: ResourceBudget::new(
                ResourceQuota {
                    cpu_units: 16,
                    memory_bytes: 64 * 1024 * 1024 * 1024,
                    io_weight: 8,
                    disk_bytes: 512 * 1024 * 1024 * 1024,
                },
                ResourceQuota::zero(),
            ),
            ..OnlineBudget::default()
        };
        let check = budget.admit_session(None).expect("环境读数本身不得失败");
        // 本机真实 RSS 可能已经很高（R-15 的现实面），故只断「结论自洽」而非「必定放行」。
        assert_eq!(
            check.granted,
            check.admission.is_granted(),
            "granted 必须与 Admission 同源，不得两处各算一次"
        );
        assert_eq!(check.refusal().is_some(), !check.granted);
        if check.granted {
            assert_eq!(
                check.granted_quota.memory_bytes,
                budget.session_memory_bytes
            );
        }
    }

    #[test]
    fn disk_probe_without_path_skips_instead_of_faking_health() {
        let budget = OnlineBudget::default();
        let probe = budget.probe(None).expect("无磁盘路径时跳过该项，不是失败");
        assert!(
            probe.disk.is_none(),
            "None 路径必须留 None，不得伪造一个预留"
        );
        // 给了路径就要真读 statvfs（临时目录所在卷必然有余量或必然报缺，不允许「未知」）。
        let dir = std::env::temp_dir();
        let with_path = budget.probe(Some(&dir)).expect("临时目录必须可读磁盘余量");
        assert!(with_path.disk.is_some());
        assert_eq!(with_path.handles_in_use, budget.handle_usage().0);
        assert_eq!(with_path.handle_limit, budget.handle_usage().1);
    }

    #[test]
    fn summary_is_structured_not_a_string_blob() {
        let budget = OnlineBudget::default();
        let summary = budget.summary();
        assert_eq!(summary.parallelism, DEFAULT_PARALLELISM);
        assert_eq!(
            summary.max_sampling_millihertz,
            DEFAULT_MAX_SAMPLING_MILLIHERTZ
        );
        assert_eq!(
            summary.max_event_rate_per_sec,
            DEFAULT_MAX_EVENT_RATE_PER_SEC
        );
        assert_eq!(
            summary.max_frame_rate_per_sec,
            DEFAULT_MAX_FRAME_RATE_PER_SEC
        );
        assert_eq!(summary.disk_quota_bytes, budget.base.total.disk_bytes);
        assert_eq!(
            summary.memory_quota_bytes,
            budget
                .base
                .total
                .memory_bytes
                .saturating_add(budget.base.reserved.memory_bytes)
                - budget.base.reserved.memory_bytes
        );
        let json = serde_json::to_string(&summary).expect("摘要必须可序列化（审计要落 JSON）");
        assert!(json.contains("\"parallelism\":4"));
        let back: BudgetSummary = serde_json::from_str(&json).expect("往返必须成");
        assert_eq!(back, summary);
    }

    #[test]
    fn drop_kind_labels_are_stable_and_complete() {
        let labels: Vec<&str> = DropKind::ALL.iter().map(|kind| kind.label()).collect();
        assert_eq!(labels, vec!["DROP_POINT", "DROP_EVENT", "DROP_FRAME"]);
        let json = serde_json::to_string(&DropKind::ALL).expect("丢弃类别要能落审计");
        assert_eq!(json, "[\"POINT\",\"EVENT\",\"FRAME\"]");
        let back: [DropKind; 3] = serde_json::from_str(&json).expect("往返必须成");
        assert_eq!(back, DropKind::ALL);
    }

    /// 只留真代码行：丢弃注释行与行内注释尾部，并截到 `#[cfg(test)]` 之前。
    ///
    /// 源码扫描类断言若不排除注释，就会被自己的解释文字绊倒（本轮实测踩过：
    /// 模块头写着「不得碰 `jpa_task::{scheduler,…}`」，扫描器自己命中了它）。
    fn code_lines(source: &str) -> Vec<String> {
        source
            .split("#[cfg(test)]")
            .next()
            .unwrap_or(source)
            .lines()
            .filter_map(|line| {
                if line.trim_start().starts_with("//") {
                    return None;
                }
                line.split("//")
                    .next()
                    .map(str::to_owned)
                    .filter(|text| !text.trim().is_empty())
            })
            .collect()
    }

    #[test]
    fn scheduler_levers_are_not_imported() {
        // D-126 的边界：jpa-task 这条边只许走 resource 与 core::definition。
        // 依赖图上查不出来（jpa-task 是一个整体），故扫源码文本钉住。
        let compact: String = code_lines(include_str!("budget.rs"))
            .join(" ")
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        for forbidden in [
            "jpa_task::scheduler",
            "jpa_task::manager",
            "jpa_task::worker",
            "jpa_task::concurrency",
            "TaskManager",
            "TaskQueue",
        ] {
            assert!(
                !compact.contains(forbidden),
                "预算模块碰到了调度器面 {forbidden}：采集预算不是第二套调度器（计划「明确不做」第 7 条）"
            );
        }
        // 反向断言：这条边确实存在（否则上面的扫描是在空转）。
        assert!(compact.contains("jpa_task::resource"));
        assert!(compact.contains("jpa_task::core::definition"));
    }

    #[test]
    fn available_parallelism_is_read_only_for_disclosure() {
        // 本机核数的读取必须只发生在披露助手里的这一行，不得出现在任何其它代码行。
        let offenders: Vec<String> = code_lines(include_str!("budget.rs"))
            .into_iter()
            .filter(|line| line.contains("available_parallelism"))
            .filter(|line| {
                !line.contains("std::thread::available_parallelism().map_or(0, usize::from)")
            })
            .collect();
        assert!(
            offenders.is_empty(),
            "available_parallelism 出现在披露助手之外：{offenders:?}"
        );
        // 并且那一行本身必须只在 host_cores_hint 里（而不是喂给并行度字段）。
        let hint_line = code_lines(include_str!("budget.rs"))
            .into_iter()
            .find(|line| line.contains("available_parallelism"))
            .expect("披露助手必须真的读了核数，否则它是死代码");
        assert!(
            !hint_line.contains("parallelism:"),
            "读数被直接赋给了并行度字段：{hint_line}"
        );
    }
}
