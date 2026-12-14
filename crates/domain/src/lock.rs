//! 锁、竞争与等待关系领域对象（JPA-02-006 §12~§14、§19.5/§19.6/§19.7；
//! JPA-04-007 §4/§8~§11/§16/§17）。
//!
//! ## 本层的边界
//!
//! **只建模型与契约，不放任何启发式算法**（`JPA-09-002 §4.3`、P6 计划 §Stage 2 首句）。
//! 三源归一的解析在 `analysis-lock::normalize`（WP-P6-004），环检测在
//! `analysis-thread::deadlock`（WP-P3-011），热点排序在 `analysis-lock::contention`。
//! 本层允许的表达形式只有三种：构造校验（不变量）、枚举全集（`ALL`）、序列化契约。
//!
//! ## JPA-02-006 §19.7 七条类型约束的逐条落点
//!
//! | # | 原文约束 | 在 Rust 里的落点 |
//! |---|---|---|
//! | 1 | Thread Identity 与 Thread Name 分离 | 本模块**不含任何线程名字段**，线程一律以 [`crate::ids::ThreadId`] 引用 |
//! | 2 | Platform / Virtual 使用统一 Thread 抽象 | 同上，不因线程类型分叉出两套锁引用类型 |
//! | 3 | Carrier 关系必须支持时间区间 | 住在 [`crate::thread::MountInterval`]（已存在），本模块不重复建模 |
//! | 4 | Thread State Observation 不得直接覆盖生命周期状态 | 与锁无关；由 `thread.rs` 保证 |
//! | 5 | **Lock Owner 允许未知** | [`LockContention::owner_thread_id`] 是 `Option`（§19.6 原样），且 [`WaitEdge::blocking_thread`] 用 [`Presence`] 显式区分「未知」与「没采」 |
//! | 6 | **Lock Contention 必须关联证据** | [`LockContention::evidence`] 非空是构造后不变量，由 [`LockContention::evidence_is_present`] 判定，落库前置见 `JPA-04-007 §17` 约束 2 |
//! | 7 | **Deadlock 必须引用 Wait-For Graph 或相应证据** | [`DeadlockCandidate`] 同时持有环的节点序列 [`WaitGraphNode`] 与逐跳 [`WaitHopEvidence`]，缺任一即 [`DeadlockCandidate::evidence_is_complete`] 为假 |
//!
//! ## `JPA-04-007 §16` 为什么 `Lock` / `LockContention` 比 §19.5/§19.6 多一个字段
//!
//! §16 明文「实体类输出走 `Thread` / `Lock` / `LockContention` domain 对象，**均带
//! `schema_version`**」。因此本模块在 §19.5/§19.6 的字段清单之外补 `schema_version`，
//! 与既有的 [`crate::thread::Thread`] 完全同构（也是 §19.2 清单 + `id` + `schema_version`）。
//! 除该字段外**不改名、不拆分、不合并**（§4.1 首句的硬要求）。
//!
//! ## `LockAcquisition` 为什么没有独立的 Rust 类型
//!
//! §4.1 给它的说明是「本规范建模，**落库以 `LockContention` 为承载**」，而 §17 只开
//! `lock_event` / `lock_contention` / `thread_lifecycle_event` 三张表。逐属性核对后，
//! §13.1 的七个建议属性在本层全部有落点：
//!
//! | §13.1 | 本层落点 |
//! |---|---|
//! | `acquisition_id` | [`LockEvent::event_id`] |
//! | `thread_id` | [`LockEvent::thread_id`] |
//! | `lock_id` | [`LockEvent::lock_id`] |
//! | `attempt_time` | [`LockEvent::attempt_at`] |
//! | `acquisition_time` | [`LockEvent::acquired_at`] |
//! | `result` | [`LockEvent::kind`]（§8.1 的归一语义已含「尝试 / 等待 / 持有」三态） |
//! | `source` | [`LockEvent::source`]（经 [`LockEventKind::source`] 亦可回溯） |
//!
//! 再造一个只有七个字段的平行结构会留下「同一事实两个写入点」的漂移面，故不做。
//!
//! ## 为什么线程引用用 `ids::ThreadId` 而不是 `thread::ThreadId`
//!
//! `thread::ThreadId` 是**逻辑身份四元组**（JVM 实例 + JVM 线程号 + 类型 + 原生号），
//! 而 `lock_event.thread_id` / `lock_contention.owner_thread_id` 是要与 `thread` 表
//! 主键 JOIN 的外键，`thread` 表主键是 [`crate::ids::ThreadId`]（UUIDv7，见
//! `EntityMapping for Thread::entity_id`）。用逻辑身份当外键会造出复合键 JOIN，
//! 与 §17 的单列主键设计冲突。锁对象侧同理（[`Lock::runtime_id`] 保留原始标识）。

use serde::{Deserialize, Serialize};

use crate::ids::{ContentionId, DeadlockId, LockId};
use crate::kernel::{Confidence, DataSourceId, EvidenceId, QualityState, Timestamp, VersionInfo};
use crate::quality::{AbsentReason, Presence};
use crate::schema_version;

// --------------------------------------------------------------------------------------
// §19.5 Lock
// --------------------------------------------------------------------------------------

/// 锁形态（JPA-02-006 §19.5 九值，**取值集合以该节为准**）。
///
/// `JPA-04-007 §4.1` 追加了两条硬约束：
///
/// 1. `CountDownLatch` / `CyclicBarrier` / `Phaser` **一律落 [`LockType::AqsSynchronizer`]**，
///    具体实现名写进 [`Lock::implementation_name`]。§12.1 的 Synchronization Primitive
///    分类（含 `COUNT_DOWN_LATCH` 等）是**本体分类**不是本枚举，为它们扩枚举值属
///    本体变更，必须先改 JPA-02-006 §19.5。
/// 2. `StampedLock` 的**乐观读**无法归一（§8.4）：不得静默丢弃，登记
///    `unsupported_lock_event_count` 并保留原文引用；锁本身仍落本值。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LockType {
    /// `synchronized` 的监视器（HotSpot monitor）
    Monitor,
    /// `java.util.concurrent.locks` 的显式锁
    ExplicitLock,
    /// `ReadWriteLock`（读写分离）
    ReadWriteLock,
    /// `StampedLock`（含无法归一的乐观读，见 §8.4）
    StampedLock,
    /// AQS 系同步器（`ReentrantLock` 的内部 Sync、`Semaphore` 之外的 JUC 工具等）
    AqsSynchronizer,
    /// `Semaphore`
    Semaphore,
    /// `Condition` 条件队列（§12.6：与 Monitor 条件队列**不同实体**）
    Condition,
    /// 已识别但不属于上述任何一类的同步机制
    Other,
    /// 无法判定（§8.4：此时 `implementation_name` 必须保留原样）
    #[default]
    #[serde(other)]
    Unknown,
}

impl LockType {
    /// 全部取值（§19.5 九值，含末位 `Unknown`）。
    pub const ALL: [LockType; 9] = [
        LockType::Monitor,
        LockType::ExplicitLock,
        LockType::ReadWriteLock,
        LockType::StampedLock,
        LockType::AqsSynchronizer,
        LockType::Semaphore,
        LockType::Condition,
        LockType::Other,
        LockType::Unknown,
    ];

    /// 规范列举的九个取值（`JPA-02-006 §19.5` 与 `JPA-04-007 §4.1` 均以
    /// Rust 标识符列出，含 `Unknown` 本身）。写死在此是为了冻住
    /// 落盘标签：改一个变体名就会静默改变已有库里的 `lock_type` 列值。
    pub const SPEC_TAGS: [&'static str; 9] = [
        "MONITOR",
        "EXPLICIT_LOCK",
        "READ_WRITE_LOCK",
        "STAMPED_LOCK",
        "AQS_SYNCHRONIZER",
        "SEMAPHORE",
        "CONDITION",
        "OTHER",
        "UNKNOWN",
    ];

    /// 是否由 `jstack -l` 的 ownable synchronizers 段才可见（§8.2 的采集约束）。
    ///
    /// 这条判定直接决定 `jcmd` 臂能不能拿到持有者：Monitor 走 `locked <0x…>` 行，
    /// 其余五类只在 `-l` 段出现。**误判的后果不是少一条数据，而是把「有环」
    /// 读成「无环」**（POC-12 实测 jcmd 臂 ownable 段数为 0）。
    pub const fn needs_ownable_synchronizers(self) -> bool {
        matches!(
            self,
            LockType::ExplicitLock
                | LockType::ReadWriteLock
                | LockType::StampedLock
                | LockType::AqsSynchronizer
                | LockType::Semaphore
        )
    }
}

/// 锁对象（JPA-02-006 §19.5 五字段 + §16 要求的 `schema_version`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Lock {
    /// 平台分配的锁身份（§19.1 `LockId`）
    pub id: LockId,
    /// 运行时标识（§19.5 `runtime_id`）：`identity_hash` 或对象引用号的原样文本
    pub runtime_id: String,
    /// 锁形态
    pub lock_type: LockType,
    /// 实现类名（§4.1：`CountDownLatch` 等 JUC 工具靠本字段区分，不靠扩枚举）
    pub implementation_name: Option<String>,
    /// 对象引用（`<0x7f…>` 原样文本）。**不是身份**（§4.3 第 3 条），
    /// 缺失时身份退化为 `(class, identity_hash, 快照批次)` 三元组并必须标注推断
    pub object_reference: Option<String>,
    /// 身份是否为降级三元组（§4.3 第 3 条：退化使用必须显式标注）
    pub identity_is_downgraded: bool,
    /// 序列化契约版本（§16）
    pub schema_version: VersionInfo,
}

impl Lock {
    /// 以 §19.5 的三件必填信息新建锁对象。
    pub fn new(id: LockId, runtime_id: impl Into<String>, lock_type: LockType) -> Self {
        Self {
            id,
            runtime_id: runtime_id.into(),
            lock_type,
            implementation_name: None,
            object_reference: None,
            identity_is_downgraded: false,
            schema_version: schema_version(),
        }
    }

    /// 身份是否可跨快照复用（§3.2 / JPA-02-004 §5.5 同口径）：
    /// 只有带 `object_reference` 且未降级时才允许，其余情况不得跨批次判同。
    pub fn identity_is_portable(&self) -> bool {
        self.object_reference.is_some() && !self.identity_is_downgraded
    }
}

// --------------------------------------------------------------------------------------
// §8 锁事件标准化（`lock_event` 表的领域对象）
// --------------------------------------------------------------------------------------

/// 锁事件的归一来源（JPA-04-007 §8.1 的三源 + §11.1 第 2 条的 JVM 自述）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LockEventSource {
    /// JFR 事件（`jdk.JavaMonitorEnter` / `jdk.JavaMonitorWait` / `jdk.ThreadPark`）
    Jfr,
    /// Thread Dump 文本行（`waiting to lock` / `locked` / `- parking on condition`）
    ThreadDumpText,
    /// Thread Dump `-l` 段的 `Locked ownable synchronizers:` 列表
    OwnableSynchronizers,
    /// JVM 自述死锁段（§11.1 第 2 条：**只有 HotSpot 自己写出才算自述**，
    /// 分析层伪造的环不得冒充此源）
    VmSelfReport,
    /// 未记录来源（不合格：§8.1 要求每个来源各自声明能力边界）
    #[default]
    #[serde(other)]
    Unknown,
}

impl LockEventSource {
    /// 全部取值（§8.1 三源 + §11.1 自述 + `Unknown`）。
    pub const ALL: [LockEventSource; 5] = [
        LockEventSource::Jfr,
        LockEventSource::ThreadDumpText,
        LockEventSource::OwnableSynchronizers,
        LockEventSource::VmSelfReport,
        LockEventSource::Unknown,
    ];

    /// §8.1 表格列出的四个真实来源（不含本层补的 `UNKNOWN`）。
    pub const SPEC_TAGS: [&'static str; 4] = [
        "JFR",
        "THREAD_DUMP_TEXT",
        "OWNABLE_SYNCHRONIZERS",
        "VM_SELF_REPORT",
    ];

    /// 是否为「只有 `jstack -l` 才提供」的来源（§8.2 硬性采集约束的代码表达）。
    pub const fn requires_jstack_l(self) -> bool {
        matches!(self, LockEventSource::OwnableSynchronizers)
    }
}

/// 归一后的锁事件语义（JPA-04-007 §8.1 表格逐行对应，**每行一种**）。
///
/// 三条不可折叠的区分：
///
/// 1. `Object.wait`（[`LockEventKind::MonitorWait`]，JFR `jdk.JavaMonitorWait`）与
///    `Condition.await`（[`LockEventKind::AqsConditionWait`]）是**两个不同实体**
///    （§8.3 / §12.6），归一时不得合成一个「等待事件」。
/// 2. 「等待进入 Monitor」（`waiting to lock`）与「已持有 Monitor」（`locked`）
///    方向相反，合成一条会让等待图建出反向边。
/// 3. HPROF **不作为锁事件来源**（§8.1 末行：快照无等待历史），因此本枚举**没有**
///    HPROF 对应的取值——它只能作对象身份旁证。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LockEventKind {
    /// JFR `jdk.JavaMonitorEnter`：Monitor 获取尝试（`duration` 仅在阈值以上才有）
    MonitorEnterAttempt,
    /// JFR `jdk.JavaMonitorWait`：`Object.wait` 条件等待
    MonitorWait,
    /// JFR `jdk.ThreadPark`：AQS / `LockSupport.park`（`jdk.LockEvent` 语义映射）
    ThreadPark,
    /// Thread Dump `waiting to lock <0x…>`：Monitor 等待
    MonitorAwait,
    /// Thread Dump `locked <0x…>`：Monitor 持有
    MonitorHold,
    /// Thread Dump `- parking on condition` / `waiting on condition`：AQS 等待
    AqsConditionWait,
    /// Thread Dump `-l` 段 ownable synchronizers：显式锁 / AQS 持有
    OwnableSynchronizerHold,
    /// 未分类（§8.4：无法归一时保留原文引用并计入 `unsupported_lock_event_count`）
    #[default]
    #[serde(other)]
    Unknown,
}

impl LockEventKind {
    /// 全部取值（§8.1 六行可用形态 + HPROF 除外 + `Unknown`，共 7 + 1）。
    pub const ALL: [LockEventKind; 8] = [
        LockEventKind::MonitorEnterAttempt,
        LockEventKind::MonitorWait,
        LockEventKind::ThreadPark,
        LockEventKind::MonitorAwait,
        LockEventKind::MonitorHold,
        LockEventKind::AqsConditionWait,
        LockEventKind::OwnableSynchronizerHold,
        LockEventKind::Unknown,
    ];

    /// §8.1 七行归一语义（不含本层补的 `UNKNOWN`）。
    pub const SPEC_TAGS: [&'static str; 7] = [
        "MONITOR_ENTER_ATTEMPT",
        "MONITOR_WAIT",
        "THREAD_PARK",
        "MONITOR_AWAIT",
        "MONITOR_HOLD",
        "AQS_CONDITION_WAIT",
        "OWNABLE_SYNCHRONIZER_HOLD",
    ];

    /// 该形态表达的是一次「持有 / 拥有」事实（参与等待图的持有者侧）。
    pub const fn is_hold(self) -> bool {
        matches!(
            self,
            LockEventKind::MonitorHold | LockEventKind::OwnableSynchronizerHold
        )
    }

    /// 该形态表达的是一次「等待」（参与等待图的等待侧）。
    pub const fn is_wait(self) -> bool {
        matches!(
            self,
            LockEventKind::MonitorEnterAttempt
                | LockEventKind::MonitorWait
                | LockEventKind::ThreadPark
                | LockEventKind::MonitorAwait
                | LockEventKind::AqsConditionWait
        )
    }
}

/// 一条归一后的锁事件（JPA-04-007 §17 `lock_event` 表的九列逐一对应）。
///
/// 这是「三源归一后的最小事实」：一行只描述**一个线程**对**一把锁**的**一次**动作。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LockEvent {
    /// 1/9 事件标识（§17 主键，TEXT）
    pub event_id: String,
    /// 2/9 锁对象
    pub lock_id: LockId,
    /// 3/9 动作主体线程（§19.7 第 1 条：不含线程名）
    pub thread_id: crate::ids::ThreadId,
    /// 4/9 归一语义
    pub kind: LockEventKind,
    /// 5/9 尝试获取时刻
    pub attempt_at: Option<Timestamp>,
    /// 6/9 获取成功时刻；没采到与「尚未成功」必须分开（§15.1 第 2 条）
    pub acquired_at: Presence<Timestamp>,
    /// 7/9 事件时长（纳秒）。JFR 自报值受阈值影响是**下界**（§9.1 `ACTUAL` 行），
    /// 因此本字段不得被当成精确值参与长期趋势外推（§9.4）
    pub duration_ns: Presence<u64>,
    /// 8/9 数据源标识（三源之一，见 [`LockEvent::source`]）
    pub source_id: Option<DataSourceId>,
    /// 9/9 该条事件的置信度
    pub confidence: Confidence,
    /// 归一来源（§8.1 要求每条可回溯到原发源；由 `kind` 也可推导）
    pub source: LockEventSource,
    /// 原始数据定位（§11.5 第 2 条：行号 / 事件偏移），报告直接引用
    pub locator: Option<String>,
    /// 未识别锁形态的原文引用（§8.4：不得静默丢弃）
    pub raw_text: Option<String>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl LockEvent {
    /// 以 §17 的五个必填列构造一条事件；两个可空列一律落成「未记录」而不是 0。
    ///
    /// `acquired_at` / `duration_ns` 取 [`AbsentReason::Unrecorded`] 而非
    /// [`AbsentReason::KnownEmpty`] 是有意的：构造点尚未声明缺段原因时，
    /// 宁可留成不合格状态，也不让它被读成「确实没采到」。
    pub fn new(
        event_id: impl Into<String>,
        lock_id: LockId,
        thread_id: crate::ids::ThreadId,
        kind: LockEventKind,
        source: LockEventSource,
        confidence: Confidence,
    ) -> Self {
        Self {
            event_id: event_id.into(),
            lock_id,
            thread_id,
            kind,
            attempt_at: None,
            acquired_at: Presence::absent(AbsentReason::Unrecorded),
            duration_ns: Presence::absent(AbsentReason::Unrecorded),
            source_id: None,
            confidence,
            source,
            locator: None,
            raw_text: None,
            schema_version: schema_version(),
        }
    }

    /// 该事件的可回溯性（§8.1「每条可回溯到原发源」）：要么有数据源行，
    /// 要么有原文定位，两者全无即是一条无法复核的记录。
    pub fn is_traceable(&self) -> bool {
        self.source_id.is_some() || self.locator.is_some() || self.raw_text.is_some()
    }
}

/// 三源归一结果的采集完备度（JPA-04-007 §10.3 三档；§8.2 第 4 条复用同一组分档名，
/// 故 [`WaitForGraph::completeness`] 与本类型同源，不建第二个三档枚举）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CollectionCompleteness {
    /// 全部等待边都有持有者依据，且来源覆盖声明无缺口（§10.3 `COMPLETE`）
    Complete,
    /// 存在 `OWNER_UNKNOWN` 悬挂边，或某来源声明缺段（如未用 `-l`）
    Partial,
    /// 线程身份无法解析或锁标识冲突不可消解：只报数据质量问题，不做死锁判定
    Unusable,
    /// 未判定（默认，不得当成 `Complete`）
    #[default]
    #[serde(other)]
    Unknown,
}

impl CollectionCompleteness {
    /// 全部取值（§10.3 三档 + `Unknown`）。
    pub const ALL: [CollectionCompleteness; 4] = [
        CollectionCompleteness::Complete,
        CollectionCompleteness::Partial,
        CollectionCompleteness::Unusable,
        CollectionCompleteness::Unknown,
    ];

    /// §10.3 的三档（表格字面标签，不含本层补的 `UNKNOWN`）。
    pub const SPEC_TAGS: [&'static str; 3] = ["COMPLETE", "PARTIAL", "UNUSABLE"];

    /// 死锁结论等级上限（§11.3「等级受图完备度上限约束」的代码表达）：
    /// `COMPLETE` 才可到 `CONFIRMED`，`PARTIAL` 封顶 `CANDIDATE`，
    /// `UNUSABLE` 只能到 `INCOMPLETE_GRAPH`。
    pub const fn deadlock_grade_ceiling(self) -> DeadlockGrade {
        match self {
            CollectionCompleteness::Complete => DeadlockGrade::Confirmed,
            CollectionCompleteness::Partial => DeadlockGrade::Candidate,
            CollectionCompleteness::Unusable => DeadlockGrade::IncompleteGraph,
            // 未判定即不得给出任何死锁结论档（§11.3 硬禁令第 2 条）
            CollectionCompleteness::Unknown => DeadlockGrade::IncompleteGraph,
        }
    }
}

// --------------------------------------------------------------------------------------
// §13.5 / §9.1 竞争类型与四口径
// --------------------------------------------------------------------------------------

/// 竞争类型（JPA-02-006 §13.5 六类建议分类）。
///
/// 末位 `UnknownContention` **同时**承担两个角色（与 [`crate::thread::ThreadType::Unknown`]
/// 同构：规范自带 Unknown 的枚举不再另加 serde 兜底变体，否则一个语义两个取值）：
/// §13.5 的「未知竞争」判定，以及未来新增标签的反序列化兜底。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ContentionType {
    /// Monitor 进入争用（`waiting to lock` / `jdk.JavaMonitorEnter`）
    MonitorEnterContention,
    /// 显式锁争用（`ReentrantLock` 等，`-l` 段可见）
    ExplicitLockContention,
    /// 条件等待（`Object.wait` / `Condition.await`，§12.6 两源在此按锁类型区分）
    ConditionWait,
    /// AQS 队列等待（`jdk.ThreadPark` / `- parking on condition`）
    AqsQueueWait,
    /// `Semaphore` 许可等待
    SemaphoreWait,
    /// 未知竞争类型
    #[default]
    #[serde(other)]
    UnknownContention,
}

impl ContentionType {
    /// 全部取值（§13.5 六类）。
    pub const ALL: [ContentionType; 6] = [
        ContentionType::MonitorEnterContention,
        ContentionType::ExplicitLockContention,
        ContentionType::ConditionWait,
        ContentionType::AqsQueueWait,
        ContentionType::SemaphoreWait,
        ContentionType::UnknownContention,
    ];

    /// §13.5 列举的六个标签（`UNKNOWN_CONTENTION` **本身就是列举的一项**，
    /// 所以本枚举不另加兜底变体，ALL 与 SPEC_TAGS 等长）。
    pub const SPEC_TAGS: [&'static str; 6] = [
        "MONITOR_ENTER_CONTENTION",
        "EXPLICIT_LOCK_CONTENTION",
        "CONDITION_WAIT",
        "AQS_QUEUE_WAIT",
        "SEMAPHORE_WAIT",
        "UNKNOWN_CONTENTION",
    ];

    /// §13.5 的规范标签（与 serde 线上契约同词表，`ALL` 下标一致）。
    ///
    /// 标签只有一个出处、且不由上层用 `{:?}` 现拼：本枚举的 Debug 形是
    /// `ConditionWait`，规范词是 `CONDITION_WAIT`，借调试格式当对外标签一定漂
    /// （`JVM_REPORTED` 那一档就是靠显式 rename 才没写进库一个规范里没有的词）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            ContentionType::MonitorEnterContention => "MONITOR_ENTER_CONTENTION",
            ContentionType::ExplicitLockContention => "EXPLICIT_LOCK_CONTENTION",
            ContentionType::ConditionWait => "CONDITION_WAIT",
            ContentionType::AqsQueueWait => "AQS_QUEUE_WAIT",
            ContentionType::SemaphoreWait => "SEMAPHORE_WAIT",
            ContentionType::UnknownContention => "UNKNOWN_CONTENTION",
        }
    }

    /// 本形态是否是**获取阻塞**——线程被挡在「拿到这把锁」这一步。
    ///
    /// §13.5 六类里只有前两档是。其余三档等的是别的东西：`CONDITION_WAIT` 等被
    /// 唤醒（`Object.wait()` / `Condition.await()`），`SEMAPHORE_WAIT` 等许可，
    /// `AQS_QUEUE_WAIT` 两样都有——dump 里同一句 `- parking to wait for` 既见于
    /// `ReentrantLock` 的获取队列，也见于 `ConditionObject` 的等待队列，本层不猜。
    /// 因此「竞争条数高」与「锁被挡住」不是同一件事（JPA-04-007 §12.6 的两源问题），
    /// 只有本方法为真的档位才支撑前者。
    #[must_use]
    pub const fn blocks_on_acquire(self) -> bool {
        matches!(
            self,
            ContentionType::MonitorEnterContention | ContentionType::ExplicitLockContention
        )
    }
}

/// 等待时间的口径（JPA-04-007 §9.1 四口径表逐行）。
///
/// **四者不得汇总为同一个数字**（§9.1 末段）：任何「总等待时间」输出必须同时
/// 给出它的构成口径清单。本枚举就是那条约束的载体——`lock_contention.caliber`
/// 列记录每条记录的口径归属，汇总侧必须按 caliber 分组而不是直接求和。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum WaitTimeCaliber {
    /// JFR 事件自报 duration。受阈值影响：低于阈值的事件不发，故它是**下界**
    Actual,
    /// 采样型 profiler 的 wall-clock 命中。估算值，**必须给出采样间隔**
    SampledEstimate,
    /// 两次 Thread Dump 之间同一等待关系仍成立。只能给下界，分辨率由快照间隔决定
    SnapshotIntervalInferred,
    /// JVM 自述（死锁段、`ThreadMXBean`）。可信度依实现与版本。
    ///
    /// 显式 rename：§9.1 的字面标签是 `JVM_REPORTED` 而不是由变体名导出的
    /// `VM_REPORTED`。写进库的是规范那个词。
    #[serde(rename = "JVM_REPORTED")]
    VmReported,
    /// 口径未记录。不合格：不知道口径的时长不得进入任何统计
    #[default]
    #[serde(other)]
    Unknown,
}

impl WaitTimeCaliber {
    /// 全部取值（§9.1 四口径 + `Unknown`）。
    pub const ALL: [WaitTimeCaliber; 5] = [
        WaitTimeCaliber::Actual,
        WaitTimeCaliber::SampledEstimate,
        WaitTimeCaliber::SnapshotIntervalInferred,
        WaitTimeCaliber::VmReported,
        WaitTimeCaliber::Unknown,
    ];

    /// §9.1 原文的四个标签（基数测试的比对基准）。
    pub const SPEC_TAGS: [&'static str; 4] = [
        "ACTUAL",
        "SAMPLED_ESTIMATE",
        "SNAPSHOT_INTERVAL_INFERRED",
        "JVM_REPORTED",
    ];

    /// 是否为**下界**型口径（true 表示该数只能读成「至少这么久」）。
    ///
    /// 只有两条：§9.1 表格的「可信度」列只在 `ACTUAL`（受阈值影响，低于阈值的事件
    /// 不发）与 `SNAPSHOT_INTERVAL_INFERRED`（只能给下界）两处写了「下界」。
    /// `SAMPLED_ESTIMATE` 是估算而非下界；`VM_REPORTED` 只说「依实现与版本」——
    /// 把它算进下界会替规范主张一个它没写的方向性结论，故走
    /// [`WaitTimeCaliber::semantics_depend_on_the_implementation`]。
    pub const fn is_a_lower_bound(self) -> bool {
        matches!(
            self,
            WaitTimeCaliber::Actual | WaitTimeCaliber::SnapshotIntervalInferred
        )
    }

    /// 该口径的语义是否「依实现与版本」（§9.1 `JVM_REPORTED` 行原文）。
    ///
    /// 单独立一个谓词而不是并进下界：这一类数字既不能当精确值、也不能安全地
    /// 当方向已知的近似值，下游只能连实现名与版本一起呈现（§11.5 第 2 条）。
    pub const fn semantics_depend_on_the_implementation(self) -> bool {
        matches!(self, WaitTimeCaliber::VmReported)
    }

    /// 是否为快照型来源（§9.4：快照不得外推成「持续锁竞争」）。
    pub const fn comes_from_snapshot(self) -> bool {
        matches!(self, WaitTimeCaliber::SnapshotIntervalInferred)
    }
}

// --------------------------------------------------------------------------------------
// §19.6 LockContention
// --------------------------------------------------------------------------------------

/// 竞争记录引用的证据指针（§19.6 `evidence: Vec<EvidenceRef>` 的落地类型）。
///
/// **不复制 `domain::finding::Evidence` 的 12 个属性**：证据本体只有一份，
/// 住在 `evidence` 表（WP-P2-006 已交付）。本类型只做三件事——指向那条证据、
/// 说明它属于哪个源、带一份可直接渲染的定位串。复制会让「改了证据、
/// 竞争记录里还是旧的」这类漂移无法检出。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EvidenceRef {
    /// 指向已落库的 `Evidence` 主键
    pub evidence_id: EvidenceId,
    /// 原发源（§8.1 三源之一）
    pub source: LockEventSource,
    /// 原始数据定位（行号 / 事件偏移；§11.5 第 2 条「每跳带来源与位置」）
    pub locator: String,
}

impl EvidenceRef {
    /// 新建一条证据引用。空定位串直接拒绝——引用不带位置就等于没有引用。
    #[must_use]
    pub fn new(
        evidence_id: EvidenceId,
        source: LockEventSource,
        locator: impl Into<String>,
    ) -> Option<Self> {
        let locator = locator.into();
        if locator.trim().is_empty() {
            return None;
        }
        Some(Self {
            evidence_id,
            source,
            locator,
        })
    }
}

/// 锁竞争记录（JPA-02-006 §19.6 八字段 + §13.2 的 `contention_type` +
/// §9.1 的 `caliber` + §16 的 `schema_version`，对应 §17 `lock_contention` 十列）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LockContention {
    /// 1/10 竞争标识
    pub id: ContentionId,
    /// 2/10 被竞争的锁
    pub lock_id: LockId,
    /// 3/10 持有者，**允许未知**（§19.7 第 5 条 / §21.4 第 2 条：
    /// 「不能假设所有同步器都能提供准确的 Owner Thread」）
    pub owner_thread_id: Option<crate::ids::ThreadId>,
    /// 4/10 等待者（§19.6 里这是必填项：没有等待者就不叫竞争）
    pub waiter_thread_id: crate::ids::ThreadId,
    /// 5/10 等待开始时刻
    pub start_time: Timestamp,
    /// 6/10 等待结束时刻；未闭合为 `None`（§9.2：配不上对时输出下界 + 未闭合标记，
    /// **不得**用窗口终点补成精确值）
    pub end_time: Option<Timestamp>,
    /// 7/10 等待时长（纳秒）；口径见 `caliber`，下界型口径不得当精确值用
    pub wait_duration_ns: Option<u64>,
    /// 8/10 竞争类型（§13.5）
    pub contention_type: ContentionType,
    /// 9/10 时长口径（§9.1 四口径；§17 `caliber` 列）
    pub caliber: WaitTimeCaliber,
    /// 10/10 证据集合，**非空是落库前置条件**（§19.7 第 6 条 / §17 约束 2）
    pub evidence: Vec<EvidenceRef>,
    /// 序列化契约版本（§16）
    pub schema_version: VersionInfo,
}

impl LockContention {
    /// 以 §19.6 的必填四件构造一条竞争记录（证据集合初始为空，
    /// 必须经 [`LockContention::push_evidence`] 补足后才可落库）。
    pub fn new(
        id: ContentionId,
        lock_id: LockId,
        waiter_thread_id: crate::ids::ThreadId,
        start_time: Timestamp,
    ) -> Self {
        Self {
            id,
            lock_id,
            owner_thread_id: None,
            waiter_thread_id,
            start_time,
            end_time: None,
            wait_duration_ns: None,
            contention_type: ContentionType::default(),
            caliber: WaitTimeCaliber::default(),
            evidence: Vec::new(),
            schema_version: schema_version(),
        }
    }

    /// 追加一条证据。
    pub fn push_evidence(&mut self, evidence: EvidenceRef) {
        self.evidence.push(evidence);
    }

    /// §19.7 第 6 条 + §17 约束 2 的代码表达：空证据即建模错误，不得落库。
    pub fn evidence_is_present(&self) -> bool {
        !self.evidence.is_empty()
    }

    /// 该记录是否可进入竞争热点统计：要求证据非空**且**口径已记录。
    ///
    /// 口径为 `Unknown` 时排除是必须的——§9.1 末段禁止把不同口径汇总成一个数字，
    /// 而不知道口径的数连该进哪一组都无法判定。
    pub fn is_aggregatable(&self) -> bool {
        self.evidence_is_present() && self.caliber != WaitTimeCaliber::Unknown
    }

    /// 等待关系是否仍然开放（未观测到结束）。
    pub fn is_open(&self) -> bool {
        self.end_time.is_none()
    }

    /// §9.4：单次快照只能证明「该时刻存在等待关系」。本方法给出**可外推性**判定，
    /// 供分析层引用而不是让它自己重新发明规则。
    pub fn supports_sustained_contention_claim(&self) -> bool {
        // 三个条件全部来自 §9.4 原文：非快照来源 + 时长可得 + 证据非空。
        !self.caliber.comes_from_snapshot()
            && self.wait_duration_ns.is_some()
            && self.evidence_is_present()
    }
}

// --------------------------------------------------------------------------------------
// §14.2 / §14.3 等待图（本规范唯一的等待关系图类型）
// --------------------------------------------------------------------------------------

/// 等待图节点种类（§10.1「节点：Thread（含虚拟线程）、Lock」两类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum WaitGraphNodeKind {
    /// 线程节点（平台线程与虚拟线程同型，§19.7 第 2 条）
    Thread,
    /// 锁 / 同步资源节点
    Lock,
    /// 未记录
    #[default]
    #[serde(other)]
    Unknown,
}

impl WaitGraphNodeKind {
    /// 全部取值（§10.1 两类 + `Unknown`）。
    pub const ALL: [WaitGraphNodeKind; 3] = [
        WaitGraphNodeKind::Thread,
        WaitGraphNodeKind::Lock,
        WaitGraphNodeKind::Unknown,
    ];

    /// §10.1 的两类节点（不含本层补的 `UNKNOWN`）。
    pub const SPEC_TAGS: [&'static str; 2] = ["THREAD", "LOCK"];
}

/// 等待图节点（§10.1 的二部图一侧）。
///
/// 节点身份用 `(kind, key)` 而不是单一 UUID：一个节点可能只代表「某把锁」或
/// 「某个线程」，两类 ID 不同源，必须靠 `kind` 区分命名空间，否则
/// `LockId` 与 `ThreadId` 的字符串形式一旦相撞就会把线程和锁并成一个节点。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WaitGraphNode {
    /// 节点种类
    pub kind: WaitGraphNodeKind,
    /// 节点身份（`LockId` 或 `ids::ThreadId` 的字符串形式）
    pub key: String,
}

impl WaitGraphNode {
    /// 线程节点。
    pub fn thread(id: crate::ids::ThreadId) -> Self {
        Self {
            kind: WaitGraphNodeKind::Thread,
            key: id.to_string(),
        }
    }

    /// 锁节点。
    pub fn lock(id: LockId) -> Self {
        Self {
            kind: WaitGraphNodeKind::Lock,
            key: id.to_string(),
        }
    }
}

/// 一条 wait-for 边（JPA-02-006 §14.2 七属性，JPA-04-007 §10.1 逐条对齐）。
///
/// §10.2 的三件建边条件在这里是**类型约束**而非运行期检查：
///
/// 1. 等待主体明确 → `waiting_thread` 是必填；
/// 2. 等待资源明确 → `resource` 是必填（可以是降级三元组，见 [`Lock`]）；
/// 3. 持有者有依据 → `blocking_thread` 用 [`Presence`]，未知时落
///    [`Presence::Absent`]，**不得**猜一个线程上去。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WaitEdge {
    /// 1/7 关系标识（§14.2 `relation_id`）
    pub relation_id: crate::ids::RelationId,
    /// 2/7 等待线程
    pub waiting_thread: crate::ids::ThreadId,
    /// 3/7 阻塞它的线程；未知即 `Absent`，且该边不得参与环检测（§10.2 末段）
    pub blocking_thread: Presence<crate::ids::ThreadId>,
    /// 4/7 被等待的资源（§14.2 `resource_id`）
    pub resource_id: LockId,
    /// 5/7 等待开始时刻
    pub wait_start_time: Option<Timestamp>,
    /// 6/7 证据来源集合（§10.2 第 3 条：持有者依据必须可回溯）
    pub evidence_source: Vec<EvidenceRef>,
    /// 7/7 置信度
    pub confidence: Confidence,
    /// 数据质量状态（§14.3 要求边携带质量，缺省不得是「一切正常」）
    pub quality: QualityState,
}

impl WaitEdge {
    /// 构造一条边；持有者未知时**必须**走本构造器传 `Absent`，不得省略字段。
    pub fn new(
        relation_id: crate::ids::RelationId,
        waiting_thread: crate::ids::ThreadId,
        blocking_thread: Presence<crate::ids::ThreadId>,
        resource_id: LockId,
        confidence: Confidence,
    ) -> Self {
        Self {
            relation_id,
            waiting_thread,
            blocking_thread,
            resource_id,
            wait_start_time: None,
            evidence_source: Vec::new(),
            confidence,
            quality: QualityState::Unknown,
        }
    }

    /// 是否为悬挂边（持有者未知，§10.2 的 `OWNER_UNKNOWN`）。
    pub fn is_dangling(&self) -> bool {
        self.blocking_thread.is_absent()
    }

    /// 该边是否可参与环检测（§10.2 末段 + §11.2 末条：**环检测只在有
    /// 持有者依据的边上进行**；证据为空集的边同样排除）。
    pub fn is_cycle_admissible(&self) -> bool {
        !self.is_dangling() && !self.evidence_source.is_empty()
    }
}

/// 等待-图（§14.3 / §10.1）。
///
/// **本类型是 P6 唯一的等待关系图类型**：`analysis-thread` 的线程等待图与
/// `analysis-lock` 的锁依赖图是同一份图的两种投影（§10.1 明文「不得建第二套图类型」），
/// 两个 crate 之间也不得建依赖边，共享只经由本 domain 类型。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WaitForGraph {
    /// 观测时刻（§11.5 第 3 条：检测时间）
    pub detected_at: Timestamp,
    /// 节点集合
    pub nodes: Vec<WaitGraphNode>,
    /// 边集合（含悬挂边）
    pub edges: Vec<WaitEdge>,
    /// 图完备度（§10.3 三档，直接封顶死锁结论等级）
    pub completeness: CollectionCompleteness,
    /// 因超预算被裁剪掉的边数（§10.4：超预算必须声明被裁剪数量，不得静默截断）
    pub pruned_edge_count: u64,
    /// 遍历深度上界（§10.4 的兜底参数；0 表示未设限，属不合格配置）
    pub max_depth: u32,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl WaitForGraph {
    /// 以观测时刻与完备度建档一张空图。
    pub fn new(detected_at: Timestamp, completeness: CollectionCompleteness) -> Self {
        Self {
            detected_at,
            nodes: Vec::new(),
            edges: Vec::new(),
            completeness,
            pruned_edge_count: 0,
            max_depth: 0,
            schema_version: schema_version(),
        }
    }

    /// 悬挂边数量（§11.5 第 4 条要求死锁结论披露被排除的边）。
    pub fn dangling_edge_count(&self) -> usize {
        self.edges.iter().filter(|edge| edge.is_dangling()).count()
    }

    /// 可参与环检测的边（§10.2 / §11.2 的过滤器，不含任何猜测）。
    pub fn cycle_admissible_edges(&self) -> Vec<&WaitEdge> {
        self.edges
            .iter()
            .filter(|edge| edge.is_cycle_admissible())
            .collect()
    }

    /// §10.4 的资源约束是否已满足：预算未设限（`max_depth == 0`）时**不得**
    /// 进行大图遍历（分析入口的「预算非法时拒绝而不是无界运行」，§18 约束 4）。
    pub fn traversal_budget_is_valid(&self) -> bool {
        self.max_depth > 0
    }
}

// --------------------------------------------------------------------------------------
// §11 死锁候选
// --------------------------------------------------------------------------------------

/// 死锁结论等级（JPA-04-007 §11.3 表格四档）。
///
/// 这是**判定结果**而非外部来源取值，故**不带** `#[serde(other)]`——
/// 兜底吞掉未知标签等于允许一个不存在的档位进入结论（同
/// `crates/domain/tests/enum_cardinality.rs` 对判定类枚举的统一要求）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DeadlockGrade {
    /// 环闭合 + 逐跳证据齐全 + 图 `COMPLETE` + 与 JVM 自述一致（或 JVM 明确自述）
    /// → 允许表达「检测到死锁」
    Confirmed,
    /// 环闭合 + 逐跳证据齐全，但图 `PARTIAL` 或仅单次快照 → 只能表达
    /// 「死锁候选」+ 反证条件
    Candidate,
    /// 存在疑似闭环但有边缺失 → 「可能存在循环等待」
    PotentialCircularWait,
    /// 图 `UNUSABLE` 或关键来源缺段 → 只报数据质量，不给死锁结论
    IncompleteGraph,
}

impl DeadlockGrade {
    /// 全部取值（§11.3 四档）。
    pub const ALL: [DeadlockGrade; 4] = [
        DeadlockGrade::Confirmed,
        DeadlockGrade::Candidate,
        DeadlockGrade::PotentialCircularWait,
        DeadlockGrade::IncompleteGraph,
    ];

    /// §11.3 表格的四行等级（无兜底：它是判定结果而不是外部输入）。
    pub const SPEC_TAGS: [&'static str; 4] = [
        "CONFIRMED",
        "CANDIDATE",
        "POTENTIAL_CIRCULAR_WAIT",
        "INCOMPLETE_GRAPH",
    ];

    /// §11.3 表格「允许的表达」——措辞本身是规范的一部分，写死在此处，
    /// 报告层不得自造更强的说法。
    pub const fn allowed_wording(self) -> &'static str {
        match self {
            DeadlockGrade::Confirmed => "检测到死锁",
            DeadlockGrade::Candidate => "死锁候选",
            DeadlockGrade::PotentialCircularWait => "可能存在循环等待",
            DeadlockGrade::IncompleteGraph => "等待图不完整，不给出死锁结论",
        }
    }

    /// 是否已构成可对外结论的死锁（`INCOMPLETE_GRAPH` 只报质量、不算死锁结论）。
    pub const fn is_a_conclusion(self) -> bool {
        !matches!(self, DeadlockGrade::IncompleteGraph)
    }
}

/// 死锁类型（JPA-02-006 §14.4 五类）。
///
/// §11.4 追加硬约束：Monitor 边与 AQS 边混在同一个环**必须**判
/// [`DeadlockType::MixedLockDeadlock`]，**不得**按「多数边类型」归类。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DeadlockType {
    /// 纯 Monitor 环
    MonitorDeadlock,
    /// 纯 ownable synchronizer 环（`-l` 段才可见）
    OwnableSynchronizerDeadlock,
    /// Monitor 边与 AQS 边混合
    MixedLockDeadlock,
    /// 非锁资源（信号量、连接池配额等）造成的环
    ResourceDeadlock,
    /// 类型不可判
    #[default]
    #[serde(other)]
    UnknownDeadlock,
}

impl DeadlockType {
    /// 全部取值（§14.4 五类）。
    pub const ALL: [DeadlockType; 5] = [
        DeadlockType::MonitorDeadlock,
        DeadlockType::OwnableSynchronizerDeadlock,
        DeadlockType::MixedLockDeadlock,
        DeadlockType::ResourceDeadlock,
        DeadlockType::UnknownDeadlock,
    ];

    /// §14.4 原文的五个标签（基数测试的比对基准）。
    pub const SPEC_TAGS: [&'static str; 5] = [
        "MONITOR_DEADLOCK",
        "OWNABLE_SYNCHRONIZER_DEADLOCK",
        "MIXED_LOCK_DEADLOCK",
        "RESOURCE_DEADLOCK",
        "UNKNOWN_DEADLOCK",
    ];
}

/// JVM 自述数量与检出环数的一致性判定（§11.3 硬禁令第 3 条、§11.5 第 6 条）。
///
/// 「不一致时以差异项上报，**不得择一掩盖**」——三态里没有「以某一方为准」。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SelfReportConsistency {
    /// 检出环数与 JVM 自述数一致
    Consistent,
    /// 不一致：必须上报差异项，双方数字都保留
    Inconsistent,
    /// JVM 未自述（没有 `Found … deadlock` 段）
    NotReported,
}

impl SelfReportConsistency {
    /// 全部取值（§11.5 第 6 条的三档）。
    pub const ALL: [SelfReportConsistency; 3] = [
        SelfReportConsistency::Consistent,
        SelfReportConsistency::Inconsistent,
        SelfReportConsistency::NotReported,
    ];

    /// §11.5 第 6 项的三种一致性结论（无兜底）。
    pub const SPEC_TAGS: [&'static str; 3] = ["CONSISTENT", "INCONSISTENT", "NOT_REPORTED"];
}

/// 死锁环的一跳证据（§11.5 第 2 条「逐跳证据：`thread → lock → owner`，每跳带来源与位置」）。
///
/// golden 锚点按本结构的行序逐跳对账（`tests/golden/thread/*.yaml` 的
/// `thread→lock→owner` 行号），因此一跳只能表达一条有向关系，不得合并多跳。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct WaitHopEvidence {
    /// 本跳的等待线程身份
    pub thread_key: String,
    /// 本跳被等待的锁身份
    pub lock_key: String,
    /// 本跳的持有者；未知即 `Absent(原因)`（§19.7 第 5 条）
    pub owner: Presence<String>,
    /// 原始数据定位（行号 / 事件偏移）
    pub locator: String,
    /// 该跳的证据来源
    pub source: LockEventSource,
}

/// 死锁候选（JPA-02-006 §14.7 / §19.7 第 7 条；JPA-04-007 §11.5 六项输出要求）。
///
/// **类型名就叫 `DeadlockCandidate` 而不是 `Deadlock`**，这是 §11.3 硬禁令第 1 条
/// 的结构化表达：单次 Thread Dump 只能产出候选，模型里根本不存在
/// 「确定死锁 + 持续时长」这种字段。要升级为 `CONFIRMED` 只能通过
/// [`DeadlockCandidate::grade`] 定级，不能改名。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeadlockCandidate {
    /// 环身份（§19.1 `DeadlockId`）
    pub id: DeadlockId,
    /// 结论等级（§11.3）
    pub grade: DeadlockGrade,
    /// 死锁类型（§11.4）
    pub deadlock_type: DeadlockType,
    /// §11.5 第 1 条：环的有序节点序列（线程 ↔ 锁交替）
    pub cycle: Vec<WaitGraphNode>,
    /// §11.5 第 2 条：逐跳证据，长度必须与环的边数一致
    pub hops: Vec<WaitHopEvidence>,
    /// 构成该环的 wait-for 边（§19.7 第 7 条「必须引用 Wait-For Graph 或相应证据」）
    pub edges: Vec<crate::ids::RelationId>,
    /// §11.5 第 3 条：参与观测的时间戳集合
    pub observed_at: Vec<Timestamp>,
    /// §11.5 第 4 条：图完备度与被排除的边数
    pub graph_completeness: CollectionCompleteness,
    /// §10.2 第 3 条 / §11.5 第 4 条：因「持有者未知」而不参与环检测的悬挂边数。
    /// 必须报数而不是静默丢弃，否则读侧无法判断「无环」是事实还是证据不足。
    pub excluded_edge_count: u64,
    /// §11.5 第 5 条：反证条件（如「两次快照间隔内锁已释放则不成立」）
    pub counter_evidence: String,
    /// §11.5 第 6 条：与 JVM 自述的一致性
    pub self_report: SelfReportConsistency,
    /// JVM 自述数量（`Found N deadlock.` 的 N）；未自述为 `None`
    pub self_report_count: Option<u64>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl DeadlockCandidate {
    /// 以 §11.5 三件必填信息建档（其余五项输出要求由构造方逐项补齐）。
    pub fn new(
        id: DeadlockId,
        grade: DeadlockGrade,
        deadlock_type: DeadlockType,
        counter_evidence: impl Into<String>,
    ) -> Self {
        Self {
            id,
            grade,
            deadlock_type,
            cycle: Vec::new(),
            hops: Vec::new(),
            edges: Vec::new(),
            observed_at: Vec::new(),
            graph_completeness: CollectionCompleteness::Unknown,
            excluded_edge_count: 0,
            counter_evidence: counter_evidence.into(),
            self_report: SelfReportConsistency::NotReported,
            self_report_count: None,
            schema_version: schema_version(),
        }
    }

    /// §19.7 第 7 条 + §11.5 第 2 条：每个节点对都要有逐跳证据，且每跳可回溯。
    pub fn evidence_is_complete(&self) -> bool {
        // 环的跳数 = 节点数（首尾相连），少一跳就有一条边没有证据。
        !self.cycle.is_empty()
            && self.hops.len() == self.cycle.len()
            && !self.edges.is_empty()
            && self.hops.iter().all(|hop| !hop.locator.trim().is_empty())
    }

    /// §11.2 环检测的边界要求：环长度下限为 2（两个线程互等）。
    pub fn cycle_length_is_admissible(&self) -> bool {
        self.cycle.len() >= 2
    }

    /// 定级是否越过了图完备度的上限（§11.3「等级受图完备度上限约束」的可检面）。
    ///
    /// `DeadlockGrade` 的声明序就是强弱序（`Confirmed` < `Candidate` < …），
    /// 因此用 `Ord` 比较即可，不含任何阈值猜测。
    pub fn grade_within_ceiling(&self) -> bool {
        self.grade >= self.graph_completeness.deadlock_grade_ceiling()
    }

    /// §11.3 硬禁令第 3 条：检出环数与 JVM 自述数不一致时必须能报出差异项，
    /// 本方法给出「是否需要上报差异」的判定。
    pub fn must_report_discrepancy(&self) -> bool {
        self.self_report == SelfReportConsistency::Inconsistent
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{ContentionId, DeadlockId, LockId, RelationId};
    use crate::kernel::{ClockDomainId, RawUnit, TimeScale};

    fn ts(value: i64) -> Timestamp {
        Timestamp::from_raw(
            value,
            RawUnit::Millisecond,
            ClockDomainId::host_wall_clock(),
            TimeScale::UnixTime,
        )
    }

    fn confidence(value: f32) -> Confidence {
        Confidence::new(value).expect("测试内的合法置信度")
    }

    #[test]
    fn lock_type_is_exactly_the_nine_values_of_jpa_02_006_s19_5() {
        assert_eq!(LockType::ALL.len(), 9);
        // §4.1：JUC 工具不扩枚举，靠 implementation_name 区分——`Other` 必须真实存在
        assert!(LockType::ALL.contains(&LockType::Other));
        assert!(LockType::ALL.contains(&LockType::Unknown));
        // 五个只有 `-l` 段才看得见的形态
        assert!(LockType::ExplicitLock.needs_ownable_synchronizers());
        assert!(LockType::AqsSynchronizer.needs_ownable_synchronizers());
        assert!(!LockType::Monitor.needs_ownable_synchronizers());
        assert!(!LockType::Condition.needs_ownable_synchronizers());
    }

    #[test]
    fn lock_identity_is_not_portable_when_downgraded() {
        let mut lock = Lock::new(LockId::new(), "0x7f001", LockType::Monitor);
        // 没有 object_reference 时不得声称身份可跨快照复用
        assert!(!lock.identity_is_portable());
        lock.object_reference = Some("0x7f001".into());
        assert!(lock.identity_is_portable());
        // 降级三元组必须显式标注，标注后就不便携（§4.3 第 3 条）
        lock.identity_is_downgraded = true;
        assert!(!lock.identity_is_portable());
    }

    #[test]
    fn lock_event_kinds_keep_the_three_source_separation() {
        assert_eq!(LockEventKind::ALL.len(), 8);
        // §8.3：Object.wait 与 Condition.await 是两个实体，不能同型
        assert_ne!(LockEventKind::MonitorWait, LockEventKind::AqsConditionWait);
        // 持有侧与等待侧必须分家，否则等待图会建出反向边
        assert!(LockEventKind::MonitorHold.is_hold());
        assert!(LockEventKind::OwnableSynchronizerHold.is_hold());
        assert!(!LockEventKind::MonitorHold.is_wait());
        assert!(LockEventKind::MonitorAwait.is_wait());
        assert!(!LockEventKind::Unknown.is_hold() && !LockEventKind::Unknown.is_wait());
        // §8.1 末行 / 本枚举文档第 3 条：HPROF **不作为锁事件来源**（快照无等待历史），
        // 因此取值集合里不得出现它——按 serde 标签扫，防止后来者悄悄加一个 HPROF 变体。
        let tags: Vec<String> = LockEventSource::ALL
            .iter()
            .map(|source| {
                serde_json::to_value(source)
                    .expect("LockEventSource 必须能序列化成字符串标签")
                    .as_str()
                    .expect("标签必须是字符串")
                    .to_owned()
            })
            .collect();
        assert_eq!(tags.len(), LockEventSource::ALL.len());
        assert!(tags.iter().all(|tag| !tag.contains("HPROF")));
        // 兜底必须真实存在（§8.1 要求每个来源各自声明能力边界）
        assert!(LockEventSource::ALL.contains(&LockEventSource::Unknown));
        assert!(LockEventSource::OwnableSynchronizers.requires_jstack_l());
        assert!(!LockEventSource::Jfr.requires_jstack_l());
    }

    #[test]
    fn new_lock_event_does_not_invent_zero_durations() {
        // §15.1 第 2 条：没采到不得落成 0
        let event = LockEvent::new(
            "evt-1",
            LockId::new(),
            crate::ids::ThreadId::new(),
            LockEventKind::MonitorEnterAttempt,
            LockEventSource::Jfr,
            confidence(0.8),
        );
        assert!(event.duration_ns.is_absent());
        assert_eq!(event.duration_ns.reason(), Some(AbsentReason::Unrecorded));
        assert!(!event.is_traceable(), "无定位无来源的事件不可复核");
    }

    #[test]
    fn contention_requires_evidence_before_it_may_be_persisted() {
        // §17 约束 2 / §19.7 第 6 条
        let mut contention = LockContention::new(
            ContentionId::new(),
            LockId::new(),
            crate::ids::ThreadId::new(),
            ts(1_000),
        );
        assert!(!contention.evidence_is_present());
        assert!(!contention.is_aggregatable());
        assert!(
            contention.owner_thread_id.is_none(),
            "§19.7 第 5 条：owner 允许未知"
        );
        contention.caliber = WaitTimeCaliber::Actual;
        // 口径记下了但证据仍为空 → 依旧不可聚合
        assert!(!contention.is_aggregatable());
        contention.push_evidence(
            EvidenceRef::new(
                EvidenceId::new(),
                LockEventSource::Jfr,
                "jfr:chunk=3,offset=0x1c40",
            )
            .expect("非空定位"),
        );
        assert!(contention.evidence_is_present());
        assert!(contention.is_aggregatable());
        assert!(EvidenceRef::new(EvidenceId::new(), LockEventSource::Jfr, "  ").is_none());
    }

    #[test]
    fn the_four_calibers_are_never_summed_together() {
        // §9.1 四口径逐行可表 + 下界归属取自表格「可信度」列原文
        assert_eq!(WaitTimeCaliber::ALL.len(), 5);
        assert_eq!(WaitTimeCaliber::SPEC_TAGS.len(), 4);
        assert!(WaitTimeCaliber::Actual.is_a_lower_bound());
        assert!(WaitTimeCaliber::SnapshotIntervalInferred.is_a_lower_bound());
        // JVM 自述只被标为「依实现与版本」，它不是下界也不是精确值（§9.1）
        assert!(!WaitTimeCaliber::VmReported.is_a_lower_bound());
        assert!(WaitTimeCaliber::VmReported.semantics_depend_on_the_implementation());
        // 采样估算不是下界，是另一件事（必须给采样间隔）
        assert!(!WaitTimeCaliber::SampledEstimate.is_a_lower_bound());
        // §9.4：只有快照型口径被禁止外推
        assert!(WaitTimeCaliber::SnapshotIntervalInferred.comes_from_snapshot());
        assert!(!WaitTimeCaliber::Actual.comes_from_snapshot());
    }

    #[test]
    fn the_six_contention_forms_carry_spec_tags_and_a_blocking_split() {
        // §13.5：`label()` 必须与 serde 落盘标签、与 `SPEC_TAGS` 同序逐字相等，
        // 否则「报告里的词」与「库里的词」分成两套。
        assert_eq!(ContentionType::ALL.len(), ContentionType::SPEC_TAGS.len());
        for (index, kind) in ContentionType::ALL.iter().copied().enumerate() {
            let persisted = serde_json::to_value(kind)
                .expect("ContentionType 必须能序列化成字符串标签")
                .as_str()
                .expect("标签必须是字符串")
                .to_owned();
            assert_eq!(persisted, ContentionType::SPEC_TAGS[index]);
            assert_eq!(kind.label(), persisted);
            // Debug 形不是标签（`ConditionWait` ≠ `CONDITION_WAIT`）：
            // 任何拿 `{:?}` 当对外标签的写法在本测试里就会红。
            assert_ne!(format!("{kind:?}"), kind.label());
        }
        // 「竞争条数高」不等于「锁被挡住」：只有获取阻塞两档支撑后者（§12.6 两源）
        assert!(ContentionType::MonitorEnterContention.blocks_on_acquire());
        assert!(ContentionType::ExplicitLockContention.blocks_on_acquire());
        assert!(!ContentionType::ConditionWait.blocks_on_acquire());
        // AQS 既可能是获取队列也可能是条件队列，本层不替它选边
        assert!(!ContentionType::AqsQueueWait.blocks_on_acquire());
        assert!(!ContentionType::SemaphoreWait.blocks_on_acquire());
        assert!(!ContentionType::UnknownContention.blocks_on_acquire());
    }

    #[test]
    fn snapshot_only_contention_cannot_claim_sustained_competition() {
        // §9.4
        let mut contention = LockContention::new(
            ContentionId::new(),
            LockId::new(),
            crate::ids::ThreadId::new(),
            ts(1_000),
        );
        contention.caliber = WaitTimeCaliber::SnapshotIntervalInferred;
        contention.wait_duration_ns = Some(5_000);
        contention.push_evidence(
            EvidenceRef::new(
                EvidenceId::new(),
                LockEventSource::ThreadDumpText,
                "dump#2:line=88",
            )
            .expect("非空定位"),
        );
        assert!(!contention.supports_sustained_contention_claim());
    }

    #[test]
    fn dangling_edges_are_excluded_from_cycle_detection() {
        // §10.2 末段 + §11.2 末条
        let lock = LockId::new();
        let waiting = crate::ids::ThreadId::new();
        let blocking = crate::ids::ThreadId::new();
        let with_owner = WaitEdge::new(
            RelationId::new(),
            waiting,
            Presence::measured(blocking),
            lock,
            confidence(0.9),
        );
        let without_owner = WaitEdge::new(
            RelationId::new(),
            waiting,
            Presence::absent(AbsentReason::NotRequested),
            lock,
            confidence(0.9),
        );
        assert!(!with_owner.is_dangling());
        assert!(without_owner.is_dangling());
        // 证据为空的边同样不许参与环检测：持有者「有值但无依据」比未知更危险
        assert!(!with_owner.is_cycle_admissible());
        assert!(!without_owner.is_cycle_admissible());

        let mut graph = WaitForGraph::new(ts(2_000), CollectionCompleteness::Partial);
        graph.edges.push(with_owner);
        graph.edges.push(without_owner.clone());
        assert_eq!(graph.dangling_edge_count(), 1);
        assert!(graph.cycle_admissible_edges().is_empty());
        // §10.4 / §18 约束 4：未设深度上界的图就是「允许无界运行」，必须拒绝
        assert!(!graph.traversal_budget_is_valid());
        graph.max_depth = 64;
        assert!(graph.traversal_budget_is_valid());
    }

    #[test]
    fn graph_completeness_caps_the_deadlock_grade() {
        // §11.3 表的三行上限
        assert_eq!(
            CollectionCompleteness::Complete.deadlock_grade_ceiling(),
            DeadlockGrade::Confirmed
        );
        assert_eq!(
            CollectionCompleteness::Partial.deadlock_grade_ceiling(),
            DeadlockGrade::Candidate
        );
        assert_eq!(
            CollectionCompleteness::Unusable.deadlock_grade_ceiling(),
            DeadlockGrade::IncompleteGraph
        );
        assert_eq!(
            CollectionCompleteness::Unknown.deadlock_grade_ceiling(),
            DeadlockGrade::IncompleteGraph
        );
        assert!(!DeadlockGrade::IncompleteGraph.is_a_conclusion());
        assert_eq!(DeadlockGrade::Candidate.allowed_wording(), "死锁候选");
    }

    #[test]
    fn candidate_needs_one_evidence_row_per_cycle_hop() {
        // §11.5 第 2 条 + §19.7 第 7 条
        let thread_a = crate::ids::ThreadId::new();
        let thread_b = crate::ids::ThreadId::new();
        let lock_x = LockId::new();
        let lock_y = LockId::new();
        let hop = |thread: crate::ids::ThreadId, lock: LockId, locator: &str| WaitHopEvidence {
            thread_key: thread.to_string(),
            lock_key: lock.to_string(),
            owner: Presence::measured("thread-2".into()),
            locator: locator.into(),
            source: LockEventSource::OwnableSynchronizers,
        };
        let mut candidate = DeadlockCandidate::new(
            DeadlockId::new(),
            DeadlockGrade::Candidate,
            DeadlockType::MixedLockDeadlock,
            "两次快照间隔内锁已释放则不成立",
        );
        assert!(!candidate.cycle_length_is_admissible());
        assert!(!candidate.evidence_is_complete());

        candidate.cycle = vec![
            WaitGraphNode::thread(thread_a),
            WaitGraphNode::lock(lock_x),
            WaitGraphNode::thread(thread_b),
            WaitGraphNode::lock(lock_y),
        ];
        // 少一跳证据 = 有一条边不可回溯
        candidate.hops = vec![hop(thread_a, lock_x, "dump#1:line=12")];
        candidate.edges = vec![RelationId::new()];
        assert!(!candidate.evidence_is_complete());
        candidate.hops.push(hop(thread_b, lock_x, "dump#1:line=13"));
        candidate.hops.push(hop(thread_b, lock_y, "dump#1:line=20"));
        candidate.hops.push(hop(thread_a, lock_y, "dump#1:line=21"));
        assert!(candidate.evidence_is_complete());
        assert!(candidate.cycle_length_is_admissible());
    }

    #[test]
    fn grade_may_not_exceed_the_graph_completeness() {
        let mut candidate = DeadlockCandidate::new(
            DeadlockId::new(),
            DeadlockGrade::Confirmed,
            DeadlockType::MonitorDeadlock,
            "单次快照不能证明持续阻塞",
        );
        candidate.graph_completeness = CollectionCompleteness::Partial;
        // PARTIAL 图上给 CONFIRMED 就是 §11.3 硬禁令第 2 条的越级
        assert!(!candidate.grade_within_ceiling());
        candidate.graph_completeness = CollectionCompleteness::Complete;
        assert!(candidate.grade_within_ceiling());
        // INCOMPLETE_GRAPH 只报质量，不算结论
        candidate.grade = DeadlockGrade::IncompleteGraph;
        assert!(!candidate.grade.is_a_conclusion());
    }

    #[test]
    fn self_report_consistency_has_no_silent_winner() {
        // §11.3 硬禁令第 3 条：不一致时双方数字都保留
        assert_eq!(SelfReportConsistency::ALL.len(), 3);
        let mut candidate = DeadlockCandidate::new(
            DeadlockId::new(),
            DeadlockGrade::Candidate,
            DeadlockType::MonitorDeadlock,
            "反证条件",
        );
        assert_eq!(candidate.self_report, SelfReportConsistency::NotReported);
        assert!(!candidate.must_report_discrepancy());
        candidate.self_report = SelfReportConsistency::Inconsistent;
        candidate.self_report_count = Some(1);
        assert!(candidate.must_report_discrepancy());
    }

    #[test]
    fn unknown_tags_are_absorbed_only_where_the_spec_allows_it() {
        // 外部来源类枚举必须兜底（§24.10 第 7 条）
        assert_eq!(
            serde_json::from_str::<LockType>("\"VIRTUAL_THREAD_PARK\"").unwrap(),
            LockType::Unknown
        );
        assert_eq!(
            serde_json::from_str::<LockEventKind>("\"OBJECT_WAIT\"").unwrap(),
            LockEventKind::Unknown
        );
        assert_eq!(
            serde_json::from_str::<ContentionType>("\"PHASER_WAIT\"").unwrap(),
            ContentionType::UnknownContention
        );
        assert_eq!(
            serde_json::from_str::<WaitTimeCaliber>("\"EXTRAPOLATED\"").unwrap(),
            WaitTimeCaliber::Unknown
        );
        assert_eq!(
            serde_json::from_str::<AbsentReason>("\"FILE_MISSING\"").unwrap(),
            AbsentReason::Unrecorded
        );
        // 判定结果类枚举不得兜底：伪造的档位必须解析失败而不是静默通过
        assert!(serde_json::from_str::<DeadlockGrade>("\"SOMEWHAT_DEADLOCKED\"").is_err());
        assert!(serde_json::from_str::<SelfReportConsistency>("\"MAYBE\"").is_err());
    }
}
