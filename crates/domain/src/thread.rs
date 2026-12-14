//! 线程对象（JPA-02-006 §4~§10）。
//!
//! 三条设计原则直接决定模型形态：
//! - §3.1 线程身份与名称分离：`thread_name` 可被 `Thread.setName` 改写，绝不参与身份；
//! - §3.3 逻辑线程与载体线程分离：虚拟线程与 Carrier 是**不同实体**（§6.6 第 1 条），
//!   承载关系带时间范围（第 4 条），且不得把 Carrier 的全部 CPU 时间归给某个虚拟线程（第 5 条）；
//! - §3.6 观测与推断分离：线程状态是**观测记录**（§8.6），不是实体的常驻字段——
//!   因此 [`Thread`] 只保存「最后一次观测」并强制携带观测元数据 [`ThreadStateObservation`]。

use serde::{Deserialize, Serialize};

use crate::kernel::{Confidence, Duration, JvmInstanceId, QualityState, Timestamp, VersionInfo};
use crate::quality::{AbsentReason, Presence};
use crate::schema_version;

/// 线程类型（JPA-02-006 §4.3 五类）。
///
/// §4.3 明确 `INTERNAL` 是**用途分类**，可与 `PLATFORM` 等实现属性同时成立，
/// 因此这里用「主类型 + 是否内部线程」两个字段表达（见 [`Thread::kind`] 与
/// [`Thread::is_internal`]），而不是把 `INTERNAL` 当成与二者互斥的第三态。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ThreadType {
    /// 平台线程
    Platform,
    /// 虚拟线程
    Virtual,
    /// JVM 内部线程（GC、CompilerThread 等用途分类）
    Internal,
    /// 原生线程或外部线程
    Native,
    /// 未知
    #[default]
    #[serde(other)]
    Unknown,
}

impl ThreadType {
    /// 全部取值（§4.3 五类）。
    pub const ALL: [ThreadType; 5] = [
        ThreadType::Unknown,
        ThreadType::Platform,
        ThreadType::Virtual,
        ThreadType::Internal,
        ThreadType::Native,
    ];

    /// 是否可能存在载体线程关系（§6：只有虚拟线程需要建模 Mount）。
    pub const fn has_carrier(self) -> bool {
        matches!(self, ThreadType::Virtual)
    }
}

/// Java 标准线程状态（JPA-02-006 §8.1 六态 + 未知）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum JavaThreadState {
    /// 尚未启动
    New,
    /// JVM 定义的可运行状态（§8.2：不保证正在消耗 CPU）
    Runnable,
    /// 等待进入 Monitor
    Blocked,
    /// 无限期等待其他线程动作
    Waiting,
    /// 限时等待
    TimedWaiting,
    /// 已终止
    Terminated,
    /// 未知/未观测
    #[default]
    #[serde(other)]
    Unknown,
}

impl JavaThreadState {
    /// 全部取值（§8.1 六态 + `Unknown`，共 7）。
    pub const ALL: [JavaThreadState; 7] = [
        JavaThreadState::Unknown,
        JavaThreadState::New,
        JavaThreadState::Runnable,
        JavaThreadState::Blocked,
        JavaThreadState::Waiting,
        JavaThreadState::TimedWaiting,
        JavaThreadState::Terminated,
    ];

    /// 是否表示「线程不在推进业务」——§8.2 强调 RUNNABLE 也可能只在等待 I/O，
    /// 因此本方法只覆盖 JVM 明确定义的等待/阻塞态，不含 RUNNABLE。
    pub const fn is_parked_by_jvm(self) -> bool {
        matches!(
            self,
            JavaThreadState::Blocked | JavaThreadState::Waiting | JavaThreadState::TimedWaiting
        )
    }
}

/// 线程生命周期阶段（JPA-02-006 §7.1 七阶段）。
///
/// §7.1 明确这些阶段**不是严格顺序**，线程可在运行状态间反复转换，
/// 因此本类型只作为「观测到的阶段」记录，不提供状态机转换校验。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ThreadLifecycleStage {
    /// 已创建
    Created,
    /// 已启动
    Started,
    /// 可运行
    Runnable,
    /// 等待
    Waiting,
    /// 阻塞
    Blocked,
    /// 限时等待
    TimedWaiting,
    /// 已终止
    Terminated,
    /// 未知
    #[default]
    #[serde(other)]
    Unknown,
}

impl ThreadLifecycleStage {
    /// 全部取值（§7.1 七阶段 + `Unknown`，共 8）。
    pub const ALL: [ThreadLifecycleStage; 8] = [
        ThreadLifecycleStage::Unknown,
        ThreadLifecycleStage::Created,
        ThreadLifecycleStage::Started,
        ThreadLifecycleStage::Runnable,
        ThreadLifecycleStage::Waiting,
        ThreadLifecycleStage::Blocked,
        ThreadLifecycleStage::TimedWaiting,
        ThreadLifecycleStage::Terminated,
    ];
}

/// 线程生命周期事件类型（JPA-02-006 §7.2 六类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ThreadLifecycleEventType {
    /// 线程创建
    Created,
    /// 线程启动
    Started,
    /// 状态变更
    StateChanged,
    /// 线程终止
    Terminated,
    /// 虚拟线程挂载
    Mounted,
    /// 虚拟线程卸载
    Unmounted,
    /// 未分类
    #[default]
    #[serde(other)]
    Unknown,
}

impl ThreadLifecycleEventType {
    /// 全部取值（§7.2 六类 + `Unknown`，共 7）。
    pub const ALL: [ThreadLifecycleEventType; 7] = [
        ThreadLifecycleEventType::Unknown,
        ThreadLifecycleEventType::Created,
        ThreadLifecycleEventType::Started,
        ThreadLifecycleEventType::StateChanged,
        ThreadLifecycleEventType::Terminated,
        ThreadLifecycleEventType::Mounted,
        ThreadLifecycleEventType::Unmounted,
    ];
}

/// 挂载状态（JPA-02-006 §6.4 五类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MountState {
    /// 已挂载到载体线程
    Mounted,
    /// 已卸载
    Unmounted,
    /// 挂起
    Parked,
    /// 已终止
    Terminated,
    /// 未知（采集器不具备该维度时也必须留在此值，§6.4「根据采集器能力确定」）
    #[default]
    #[serde(other)]
    Unknown,
}

/// Pinning 原因分类（JPA-02-006 §6.5 四类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PinningReason {
    /// JVM Monitor 相关（`synchronized` 块内阻塞）
    Monitor,
    /// Native 方法相关
    NativeMethod,
    /// 其他运行时限制
    RuntimeLimitation,
    /// 无法确认原因的 Carrier 占用（§6.5 第四类，必须显式表达而非猜测）
    #[default]
    #[serde(other)]
    Unknown,
}

impl PinningReason {
    /// 全部取值（§6.5 四类）。
    pub const ALL: [PinningReason; 4] = [
        PinningReason::Unknown,
        PinningReason::Monitor,
        PinningReason::NativeMethod,
        PinningReason::RuntimeLimitation,
    ];

    /// 是否具备可行动性（能提示用户改代码的原因）。
    pub const fn is_actionable(self) -> bool {
        matches!(self, PinningReason::Monitor | PinningReason::NativeMethod)
    }
}

/// 栈完整性（JPA-02-006 §10.4 五类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum StackCompleteness {
    /// 完整
    Complete,
    /// 被截断
    Truncated,
    /// 部分（缺帧但已知缺）
    Partial,
    /// 不可得
    Unavailable,
    /// 未知
    #[default]
    #[serde(other)]
    Unknown,
}

impl StackCompleteness {
    /// 全部取值（§10.4 五类）。
    pub const ALL: [StackCompleteness; 5] = [
        StackCompleteness::Unknown,
        StackCompleteness::Complete,
        StackCompleteness::Truncated,
        StackCompleteness::Partial,
        StackCompleteness::Unavailable,
    ];

    /// §10.4：栈缺失不代表线程没有执行调用——本方法即该约束的代码表达。
    pub const fn implies_no_execution(self) -> bool {
        // 任何取值都不蕴含「没有调用」，恒为 false 是有意的建模结论。
        false
    }
}

/// 栈来源类型（JPA-02-006 §10.3 四类，不同来源精度不可直接混用）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum StackSourceKind {
    /// Thread Dump
    ThreadDump,
    /// Profile 采样栈
    ProfileSample,
    /// JFR 栈轨迹
    Jfr,
    /// 运行时诊断命令
    RuntimeDiagnostic,
    /// 未记录
    #[default]
    #[serde(other)]
    Unknown,
}

impl StackSourceKind {
    /// 全部取值（§10.3 四类 + `Unknown`，共 5）。
    pub const ALL: [StackSourceKind; 5] = [
        StackSourceKind::Unknown,
        StackSourceKind::ThreadDump,
        StackSourceKind::ProfileSample,
        StackSourceKind::Jfr,
        StackSourceKind::RuntimeDiagnostic,
    ];
}

/// 线程身份（JPA-02-006 §4.2）。
///
/// 身份组成：JVM 实例 + JVM 线程 ID + 线程类型；虚拟线程**必须**优先用 JVM 逻辑身份
/// （§4.2 末段），因此 [`ThreadId::platform_hint`] 允许为空而 [`ThreadId::jvm_thread_id`] 不允许。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ThreadId {
    /// JVM 实例（线程实体必须具有 JVM 作用域，§4.1）
    pub jvm_instance_id: JvmInstanceId,
    /// JVM 侧线程 ID（`Thread.getId()`）
    pub jvm_thread_id: u64,
    /// 线程类型（参与身份，避免同 ID 的平台/虚拟线程混淆）
    pub thread_type: ThreadType,
    /// 操作系统原生线程 ID；虚拟线程或未观测时为 `None`
    pub native_thread_id: Option<u64>,
}

/// 线程头行的运行时计数（JPA-02-006 §3.6：状态量也必须带观测元数据）。
///
/// HotSpot 的 thread dump 在头行写了 `cpu=<ms>s elapsed=<s>s`（JDK9+）与
/// `cpu=<ms>ms elapsed=<ms>ms`（部分 JDK21 形态）。两个值都是**累计量（状态量）**
/// 而不是事件时刻：不得拿它算「两次采样间隔」，也不得当作 dump 内的事件时间参与
/// 时序对齐（JPA-02-011 §5.4）。本结构只存原文给出的事实与它的来源档位，
/// **不在此处做「忙/闲」判定**（领域层不做启发式，JPA-02-001 §3.2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadRuntimeCounters {
    /// 累计 CPU 时间（毫秒）；原文没有 `cpu=` 时为 `None`
    pub cpu_time_ms: Option<u64>,
    /// 已运行时长（毫秒）；原文没有 `elapsed=` 时为 `None`
    pub elapsed_ms: Option<u64>,
    /// 计数来源（thread dump 原文是 `Observed`；JMX/在线采样给的是 `Derived`）
    pub source: QualityState,
}

impl ThreadRuntimeCounters {
    /// 由纳秒状态量构造（解析层的 `cpu_ns / elapsed_ns` 确实是**纳秒**，
    /// `duration_from_nanos` 同口径）。
    ///
    /// 负值钳到 0 而不是丢弃：负数只会来自 32 位溢出或畸形文本，丢掉会让
    /// 「原文写了但写坏」与「原文没写」两种事实混成同一种（JPA-02-006 §3.4）。
    /// 不足 1 ms 的累计量落 `Some(0)` 而非 `None`：那是「写了但小于 1 ms」。
    #[must_use]
    pub const fn from_nanos(
        cpu_ns: Option<i64>,
        elapsed_ns: Option<i64>,
        source: QualityState,
    ) -> Option<Self> {
        let cpu = match cpu_ns {
            Some(value) if value > 0 => Some(value as u64 / 1_000_000),
            Some(_) => Some(0),
            None => None,
        };
        let elapsed = match elapsed_ns {
            Some(value) if value > 0 => Some(value as u64 / 1_000_000),
            Some(_) => Some(0),
            None => None,
        };
        if cpu.is_none() && elapsed.is_none() {
            // 两项都没有 ⇒ 没有这组事实，落 `None` 而不是「全 0 的计数」。
            return None;
        }
        Some(Self {
            cpu_time_ms: cpu,
            elapsed_ms: elapsed,
            source,
        })
    }

    /// 是否至少给出了一项计数。
    #[must_use]
    pub const fn has_any(&self) -> bool {
        self.cpu_time_ms.is_some() || self.elapsed_ms.is_some()
    }
}

/// 线程观测实体（JPA-02-006 §4.1）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Thread {
    /// 平台分配的线程身份 ID（与 §4.2 的逻辑身份分离，便于跨窗口引用）
    pub id: crate::ids::ThreadId,
    /// 逻辑身份（§4.2）
    pub identity: ThreadId,
    /// 线程名称（展示用，不参与身份，§3.1）
    pub thread_name: Option<String>,
    /// 是否守护线程
    pub daemon: Option<bool>,
    /// 线程优先级
    pub priority: Option<u32>,
    /// 线程组名（§4.4 逻辑分类，不代表共享生命周期）
    pub group_name: Option<String>,
    /// 创建时间；采集窗口外创建时必须为 `None`（§7.3 不得把窗口起点当创建时间）
    pub creation_time: Option<Timestamp>,
    /// 终止时间
    pub termination_time: Option<Timestamp>,
    /// 生命周期阶段
    pub lifecycle_state: ThreadLifecycleStage,
    /// 是否为 JVM 内部线程（§4.3：与主类型不互斥，故独立成字段）
    pub is_internal: bool,
    /// 最后一次状态观测（§3.6：状态必须有观测元数据）
    pub last_observation: Option<ThreadStateObservation>,
    /// 头行的 cpu / elapsed 状态量（L3 贯通：解析层已解出，此前止步于 `state_fields`）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_counters: Option<ThreadRuntimeCounters>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl Thread {
    /// 以逻辑身份新建线程实体。
    pub fn new(id: crate::ids::ThreadId, identity: ThreadId) -> Self {
        Self {
            id,
            identity,
            thread_name: None,
            daemon: None,
            priority: None,
            group_name: None,
            creation_time: None,
            termination_time: None,
            lifecycle_state: ThreadLifecycleStage::Unknown,
            is_internal: false,
            last_observation: None,
            runtime_counters: None,
            schema_version: schema_version(),
        }
    }

    /// 是否已知为终止（同时看生命周期阶段与终止时刻，任一成立即为真——非启发式，
    /// 二者都是采集侧显式给出的事实）。
    pub fn is_terminated(&self) -> bool {
        self.lifecycle_state == ThreadLifecycleStage::Terminated || self.termination_time.is_some()
    }

    /// 创建时间是否可能被采集窗口边界遮蔽（§7.3 的完整性表达）。
    ///
    /// `window_start` 为本次采集窗口的起点：创建时间缺失且窗口起点存在时，
    /// 必须记为「生命周期不完整」，禁止把窗口起点当创建时间。
    pub fn lifecycle_is_partial_at_start(&self, window_start: Option<&Timestamp>) -> bool {
        self.creation_time.is_none() && window_start.is_some()
    }
}

/// 一次线程状态观测（JPA-02-006 §8.6 七字段）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadStateObservation {
    /// 观测记录标识
    pub observation_id: String,
    /// 被观测线程
    pub thread_id: ThreadId,
    /// 观测到的状态
    pub observed_state: JavaThreadState,
    /// 观测时刻
    pub observed_at: Timestamp,
    /// 观测持续时长（`None` 表示瞬时快照）
    pub observation_duration: Option<Duration>,
    /// 来源
    pub source: QualityState,
    /// 结论可信度
    pub confidence: Confidence,
}

impl ThreadStateObservation {
    /// 新建一次状态观测。
    pub fn new(
        observation_id: impl Into<String>,
        thread_id: ThreadId,
        observed_state: JavaThreadState,
        observed_at: Timestamp,
        source: QualityState,
        confidence: Confidence,
    ) -> Self {
        Self {
            observation_id: observation_id.into(),
            thread_id,
            observed_state,
            observed_at,
            observation_duration: None,
            source,
            confidence,
        }
    }
}

/// 虚拟线程与载体线程的一次挂载关系（JPA-02-006 §6.3/§6.6 第 4 条）。
///
/// 挂载**必须具有时间范围**：`unmounted_at` 为 `None` 只表示「截至本记录生成仍未卸载」，
/// 由 [`MountInterval::is_open`] 显式表达，不得当成零时长。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MountInterval {
    /// 虚拟线程
    pub virtual_thread: ThreadId,
    /// 载体线程（必须是独立实体，§6.6 第 1 条）
    pub carrier_thread: ThreadId,
    /// 挂载时刻
    pub mounted_at: Timestamp,
    /// 卸载时刻；未卸载为 `None`
    pub unmounted_at: Option<Timestamp>,
    /// 挂载状态
    pub state: MountState,
    /// 是否发生 Pinning（§6.5：必须有明确证据，本字段由采集侧显式置位）
    pub pinned: bool,
    /// Pinning 原因；`pinned == false` 时必须为 `None`
    pub pinning_reason: Option<PinningReason>,
}

impl MountInterval {
    /// 该挂载区间是否仍开放（未观测到卸载）。
    pub fn is_open(&self) -> bool {
        self.unmounted_at.is_none()
    }

    /// 校验 Pinning 证据一致性（§6.5「必须具有明确证据」的构造不变量）：
    /// 声称被 Pin 却没给原因，或没声称被 Pin 却带原因，都属于不合格记录。
    pub fn pinning_evidence_is_coherent(&self) -> bool {
        self.pinned == self.pinning_reason.is_some()
    }
}

/// 一条线程生命周期事件（JPA-02-006 §7.2 六必备字段 + JPA-04-007 §17 的可落库列）。
///
/// 后四个字段（`carrier_thread_id` / `observed_state` / `source_id` /
/// `completeness`）不是自由发挥：§17 为 `thread_lifecycle_event` 列了 8 列，而
/// Stage 1 已按该清单建表。若本类型只有 §7.2 的六字段，就有三列永远为空，
/// 存储接线会“建了表但无人写”——那比不建更容易被误读成已交付。
///
/// `thread_id` 取 [`crate::ids::ThreadId`]（`thread` 表主键）而不是本模块的
/// 逻辑身份四元组：`EntityMapping for Thread::entity_id()` 返回的就是它，
/// 用逻辑身份作外键会造出四列复合键 JOIN，与 §17 的单列主键设定冲突。
/// 理由与 `lock.rs` 头部同一份，不重复写第二遍。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadLifecycleEvent {
    /// 观测标识（§17 主键 `observation_id`，逐字同名）
    pub observation_id: String,
    /// 目标线程（外键 → `thread` 表主键）
    pub thread_id: crate::ids::ThreadId,
    /// 事件类型
    pub event_type: ThreadLifecycleEventType,
    /// 事件时刻（§17 列名 `occurred_at`，逐字同名）
    pub occurred_at: Timestamp,
    /// 虚拟线程事件的载体线程（§17 可空）。
    ///
    /// 非虚拟线程没有载体，落 NULL 而不是 0；`Mounted`/`Unmounted` 事件缺它
    /// 则是数据缺口，因此不得拿 `None` 同时表达两件事——见
    /// [`ThreadLifecycleEvent::carrier_absence_is_expected`]。
    pub carrier_thread_id: Option<crate::ids::ThreadId>,
    /// 本事件观测到的 Java 状态（§17 `state`）。
    ///
    /// `None` 只用于「本事件不涉及状态迁移」（如 `Created`），不是 UNKNOWN。
    pub observed_state: Option<JavaThreadState>,
    /// 来源数据集（§17 `source_id`，与 §16 的 Provenance 要求对齐）
    pub source_id: Option<crate::kernel::DataSourceId>,
    /// 生命周期完备度（§21.2 第 4 条：**不完整必须明确标记**）。
    ///
    /// 复用 §10.3/§8.2 的四值而不是新建一个 `LifecycleCompleteness`：
    /// 同一个概念两个类型是 §10.1「同一事实只有一个图类型」同样要避免的漂移。
    pub completeness: crate::lock::CollectionCompleteness,
    /// 来源（采集手段说明，§7.2 第六字段；无对应列，随 `metadata_json` 无损保存）
    pub source: String,
    /// 质量状态
    pub quality: QualityState,
    /// 对象契约版本
    pub schema_version: VersionInfo,
}

impl ThreadLifecycleEvent {
    /// 本事件类型是否需要载体线程（§6：只有虚拟线程的 Mount/Unmount 需要）。
    #[must_use]
    pub const fn carrier_is_expected(&self) -> bool {
        matches!(
            self.event_type,
            ThreadLifecycleEventType::Mounted | ThreadLifecycleEventType::Unmounted
        )
    }

    /// 载体为空是否是一个可接受的空（而非缺口）。
    ///
    /// 非 Mount/Unmount 事件没有载体是事实；Mount/Unmount 缺载体则必须已被
    /// `completeness` 标为不完整（§21.2 第 4 条）。
    #[must_use]
    pub fn carrier_absence_is_expected(&self) -> bool {
        self.carrier_thread_id.is_some()
            || !self.carrier_is_expected()
            || self.completeness != crate::lock::CollectionCompleteness::Complete
    }
}

// --------------------------------------------------------------------------------------
// P6 Stage 2：线程池本体与饥饿/耗尽判定容器（JPA-02-006 §11、§15；JPA-04-007 §7、§12）
// --------------------------------------------------------------------------------------

/// 线程池（JPA-02-006 §11.1）。
///
/// **字段集合严格等于 §11.1 列出的 11 项**（`pool_id / pool_name / pool_type /
/// runtime_id / core_size / maximum_size / current_size / active_count /
/// queue_size / completed_task_count / rejected_task_count`），一个不多一个不少——
/// JPA-04-007 §7.1 第一句就是把本类型的字段「以 §11.1 为准」。多出 §11.1 没有的
/// 字段（如 `saturation_ratio`）会把「派生指标」混进「本体」，与 §3 原则 3
/// 「单一数据契约」冲突；指标一律走 [`ThreadPoolSnapshot::utilization`] 这类方法。
///
/// 七个数值项用 [`Presence`] 而不是 `u64`：§7.1 第 1 条明确「未知与零必须区分」，
/// 并在第 2 条点名「来源只有 `jstack` 时 `completed_task_count` /
/// `rejected_task_count` 通常不可得 → ABSENT，**不得填 0 参与统计**」。
/// 一个 `u64` 字段无法承载这条禁令，`Option<u64>` 也不行（丢原因）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadPool {
    /// 池身份（§11.1 `pool_id`）
    pub id: crate::ids::ThreadPoolId,
    /// 池名（§11.1 `pool_name`）。可空：`jstack` 的 `-l` 段不保证给池名。
    pub pool_name: Option<String>,
    /// 池类型（§11.1 `pool_type`）。
    ///
    /// **刻意是文本而不是枚举**：§11.1 只给了属性名，全规范都没给它定义取值域
    ///（不同于 §19.5 之于 `LockType`）。凭空造一个 `ThreadPoolType` 就是把
    /// 「ThreadPoolExecutor / ForkJoinPool / ScheduledThreadPoolExecutor …」
    /// 这份我自己想的清单当成规范——真来源给出 `VirtualThreadPerTaskExecutor`
    /// 之类新名字时只会退化成 `Unknown`，反而丢信息。此处原样保留观测文本，
    /// 归一化属分析层（WP-P6-003）且必须先回写 §11.1。
    pub pool_type: Option<String>,
    /// 运行时标识（§11.1 `runtime_id`）
    pub runtime_id: Option<String>,
    /// 核心线程数（§11.1 `core_size`）
    pub core_size: Presence<u64>,
    /// 最大线程数（§11.1 `maximum_size`）。利用率的分母，缺则不产出利用率。
    pub maximum_size: Presence<u64>,
    /// 当前线程数（§11.1 `current_size`）
    pub current_size: Presence<u64>,
    /// 活跃线程数（§11.1 `active_count`）
    pub active_count: Presence<u64>,
    /// 队列长度（§11.1 `queue_size`）
    pub queue_size: Presence<u64>,
    /// 已完成任务数（§11.1 `completed_task_count`）
    pub completed_task_count: Presence<u64>,
    /// 拒绝任务数（§11.1 `rejected_task_count`）
    pub rejected_task_count: Presence<u64>,
    /// 对象契约版本（JPA-04-007 §16：实体类输出均带 `schema_version`）
    pub schema_version: VersionInfo,
}

impl ThreadPool {
    /// §11.1 列出的数值字段个数（本类型必须与它逐一对应，不多不少）。
    pub const NUMERIC_FIELDS: usize = 7;

    /// 只带身份、所有观测值一律 ABSENT 的池。
    ///
    /// 起点必须是「全缺」而不是「全 0」：`ThreadPoolExecutor` 的 `active=0` 是
    /// 一个观测事实，而没读到 `ThreadPoolMXBean` 是信息缺口，§7.1 要求二者可分。
    #[must_use]
    pub fn new(id: crate::ids::ThreadPoolId) -> Self {
        Self {
            id,
            pool_name: None,
            pool_type: None,
            runtime_id: None,
            core_size: Presence::absent(AbsentReason::Unrecorded),
            maximum_size: Presence::absent(AbsentReason::Unrecorded),
            current_size: Presence::absent(AbsentReason::Unrecorded),
            active_count: Presence::absent(AbsentReason::Unrecorded),
            queue_size: Presence::absent(AbsentReason::Unrecorded),
            completed_task_count: Presence::absent(AbsentReason::Unrecorded),
            rejected_task_count: Presence::absent(AbsentReason::Unrecorded),
            schema_version: schema_version(),
        }
    }

    /// 尚未采到的数值字段数。全部可采时才是「完整的池画像」。
    #[must_use]
    pub fn absent_field_count(&self) -> usize {
        [
            &self.core_size,
            &self.maximum_size,
            &self.current_size,
            &self.active_count,
            &self.queue_size,
            &self.completed_task_count,
            &self.rejected_task_count,
        ]
        .iter()
        .filter(|presence| presence.is_absent())
        .count()
    }

    /// 「确实无持有/无排队」这一肯定性事实是否成立（§8.2：`KnownEmpty` 是证据，不是缺口）。
    #[must_use]
    pub fn queue_is_known_empty(&self) -> bool {
        matches!(
            self.queue_size,
            Presence::Measured(0) | Presence::Absent(AbsentReason::KnownEmpty)
        )
    }
}

/// 队列的容量语义（JPA-04-007 §7.3 第 2 行：「队列本身有无界/有界语义**必须记录**」）。
///
/// 为什么不能省：同样 `queue_size = 1000`，有界队列意味着「接近拒绝」，无界队列
/// 意味着「只是积压」。缺这一项就会把 §11.5 第 1 条禁止的「积压即阻塞」误读
/// 重新引入。`Unknown` 是合法终态（`jstack` 不给 `offer` 边界），但必须显式说出。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum QueueBound {
    /// 有界队列（拒绝策略可达）
    Bounded,
    /// 无界队列（`queue_size` 增长不构成拒绝前兆）
    Unbounded,
    /// 未记录（如来源不提供队列对象）
    #[default]
    #[serde(other)]
    Unknown,
}

impl QueueBound {
    /// 全部取值。
    pub const ALL: [QueueBound; 3] = [
        QueueBound::Bounded,
        QueueBound::Unbounded,
        QueueBound::Unknown,
    ];

    /// §7.3 第 2 行要求的两种语义（不含本层补的 `UNKNOWN`）。
    pub const SPEC_TAGS: [&'static str; 2] = ["BOUNDED", "UNBOUNDED"];

    /// 队列增长是否可作为「即将拒绝」的前兆（§7.3 第 2 行 + §11.5 第 1 条）。
    pub const fn backlog_implies_rejection_risk(self) -> bool {
        matches!(self, QueueBound::Bounded)
    }
}

/// 池字段在某一观测时刻的取值集合（JPA-04-007 §7.1 第 2 段的字面实现）。
///
/// 本体字段住在 [`ThreadPool`] 里，本类型只补「观测元数据」：时刻、来源、
/// 完备度，以及 §7.3 要求记录但不属于 §11.1 的队列容量语义。
/// 之所以不把这四项也塞进 `ThreadPool`：那样 `ThreadPool` 就同时是
/// 「实体」和「一次读数」，跨快照比较时无从判断哪一部分变了。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadPoolSnapshot {
    /// 本次观测标识
    pub observation_id: String,
    /// 被观测的池及其全部 §11.1 字段取值
    pub pool: ThreadPool,
    /// 观测时刻
    pub observed_at: Timestamp,
    /// 队列容量语义（§7.3 第 2 行）
    pub queue_bound: QueueBound,
    /// 来源数据集（§17 约束 4：可回溯）
    pub source_id: Option<crate::kernel::DataSourceId>,
    /// 本次池画像的采集完备度（复用 §10.3/§8.2 的四值，不建第二个枚举）
    pub completeness: crate::lock::CollectionCompleteness,
    /// 对象契约版本
    pub schema_version: VersionInfo,
}

impl ThreadPoolSnapshot {
    /// 池利用率 `active_count / maximum_size`（§7.3 第 1 行）。
    ///
    /// **分母为 0 或未采到时返回 `None`，不返回 0**——§7.3 原话是「不产出该指标
    /// 而不是产出 0」。返回 0 会被下游读成「池完全空闲」，与真实的「读不到」
    /// 恰好相反，而这正是 §15.1 第 2 条要点名的错误。
    #[must_use]
    pub fn utilization(&self) -> Option<f64> {
        let to_f64 = |value: &u64| -> f64 { *value as f64 };
        let active = self.pool.active_count.value().map(to_f64);
        let maximum = self.pool.maximum_size.value().map(to_f64);
        let (active, maximum) = match (active, maximum) {
            (Some(active), Some(maximum)) => (active, maximum),
            // 任一分母/分子未采到：不产出指标（而不是产出 0）
            _ => return None,
        };
        // `maximum_size = 0` 不是「利用率无穷大」，而是这条指标不可产出：JUC 允许
        // maximumSize=0 的池（全靠 core 之外临时创建），也可能 0 本身就是误采。
        (maximum > 0.0).then_some(active / maximum)
    }

    /// 活跃数是否已达上限（§7.3 禁令 2 的第一判据组成部分）。
    ///
    /// 注意这只是**一个必要条件**：由它推出「池故障/饥饿」是 §15.4 明令禁止的，
    /// 见 [`ThreadPoolSnapshot::size_at_maximum_alone_proves_exhaustion`]。
    #[must_use]
    pub fn is_at_maximum_capacity(&self) -> bool {
        match (
            self.pool.active_count.value(),
            self.pool.maximum_size.value(),
        ) {
            (Some(active), Some(maximum)) => *active >= *maximum && *maximum > 0,
            _ => false,
        }
    }

    /// 单凭「线程数达到最大值」能否判定线程池发生故障（§15.4 末条：**不能**）。
    ///
    /// 恒 `false`。它是 §7.3 禁令 3 / §15.4 末条的代码化身：分析层要产出
    /// 「池耗尽」结论必须走 [`PoolExhaustionEvidence`] 的证据门，而不能直接
    /// 消费本快照的这一位布尔。测试遍历断言它恒假，防止后来者「顺手」改成实用。
    #[must_use]
    pub const fn size_at_maximum_alone_proves_exhaustion(&self) -> bool {
        false
    }

    /// 队列积压能否单独证明线程阻塞（§11.5 第 1 条：**不能**）。
    #[must_use]
    pub const fn backlog_alone_proves_blocking(&self) -> bool {
        false
    }
}

/// 饱和的三种形态（JPA-04-007 §7.3 禁令 2：必须区分，不得混为一个「池饱和」）。
///
/// 判据在规范里是逐条给出的：容量不足 = `active` 达上限且 `queue` 增长；
/// 任务执行缓慢 = `active` 未满但单任务时长长；下游资源等待 = worker 大量
/// `WAITING` 在非锁资源上。三者需要的证据完全不同，因此必须是三个取值。
///
/// **无 `#[serde(other)]` 兜底**：这是判定结果类取值（同 `DeadlockGrade`），
/// 兜底会把「无法归类」伪装成规范承认的第四种形态。无法归类时应落
/// [`SaturationShape`] 之外的「只输出观察」路径，见 [`PoolExhaustionEvidence::may_diagnose`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SaturationShape {
    /// 容量不足：`active` 达上限且队列在增长
    CapacityShortfall,
    /// 任务本身执行缓慢：`active` 未满但单任务时长长
    SlowTaskExecution,
    /// 下游资源等待：worker 大量停在非锁资源上
    DownstreamResourceWait,
}

impl SaturationShape {
    /// 全部取值（§7.3 禁令 2 的三项，无第四项）。
    pub const ALL: [SaturationShape; 3] = [
        SaturationShape::CapacityShortfall,
        SaturationShape::SlowTaskExecution,
        SaturationShape::DownstreamResourceWait,
    ];

    /// §7.3 禁令 2 的三形态（无兜底）。
    pub const SPEC_TAGS: [&'static str; 3] = [
        "CAPACITY_SHORTFALL",
        "SLOW_TASK_EXECUTION",
        "DOWNSTREAM_RESOURCE_WAIT",
    ];

    /// 该形态是否由「池容量」解释（另两种的处方是提速任务/修下游，扩容无用）。
    pub const fn is_a_capacity_problem(self) -> bool {
        matches!(self, SaturationShape::CapacityShortfall)
    }
}

/// §12.1 的三件事——**不得互相冒充**。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PerformancePhenomenon {
    /// 线程长期得不到执行资源或调度机会（§15.1）
    ThreadStarvation,
    /// 池可用容量不足导致任务无法及时开始（§15.2）
    ThreadPoolExhaustion,
    /// 待处理队列达到容量阈值（§15.3）
    QueueSaturation,
}

impl PerformancePhenomenon {
    /// 全部取值。
    pub const ALL: [PerformancePhenomenon; 3] = [
        PerformancePhenomenon::ThreadStarvation,
        PerformancePhenomenon::ThreadPoolExhaustion,
        PerformancePhenomenon::QueueSaturation,
    ];

    /// §12.1 三行（无兜底）。
    pub const SPEC_TAGS: [&'static str; 3] = [
        "THREAD_STARVATION",
        "THREAD_POOL_EXHAUSTION",
        "QUEUE_SATURATION",
    ];

    /// 本现象能否直接当作另一现象的证据（§12.1 表第三列 + §15.3：**不能**）。
    ///
    /// 恒 `false`。§15.3 原话是「Queue Saturation 不必然等同于 Thread
    /// Starvation」，§12.1 又把「队列短暂积压」列为耗尽**不得**误报成的对象。
    /// 三者两两都需要各自的证据，因此这里不做逐对表格，一律为假。
    pub const fn implies(self, _other: Self) -> bool {
        false
    }

    /// 该现象成立所需的诊断轴最少条数（§12.2）。
    pub const fn min_diagnostic_axes(self) -> usize {
        PoolExhaustionEvidence::MIN_AXES_FOR_DIAGNOSIS
    }
}

/// §15.4 要求的六项诊断输入。
///
/// **无兜底取值**：本枚举是「规范穷举的清单」而不是「外部输入的分类」——§15.4
/// 只列六项且没有「其它」。出现第七项时必须先回写 §15.4，而不是让反序列化
/// 静默吞掉（那会让「少于三项」的门禁算出错误的分母）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DiagnosticAxis {
    /// 活跃 worker 数
    ActiveWorker,
    /// 队列等待时长
    QueueWaitDuration,
    /// 任务执行时长
    TaskExecutionDuration,
    /// 拒绝计数
    RejectionCount,
    /// worker 线程状态
    WorkerThreadState,
    /// 下游等待行为
    DownstreamWaitBehavior,
}

impl DiagnosticAxis {
    /// 全部取值（§15.4 六项）。
    pub const ALL: [DiagnosticAxis; 6] = [
        DiagnosticAxis::ActiveWorker,
        DiagnosticAxis::QueueWaitDuration,
        DiagnosticAxis::TaskExecutionDuration,
        DiagnosticAxis::RejectionCount,
        DiagnosticAxis::WorkerThreadState,
        DiagnosticAxis::DownstreamWaitBehavior,
    ];

    /// §15.4 六项（无兜底：出现第七项必须先改 §15.4）。
    pub const SPEC_TAGS: [&'static str; 6] = [
        "ACTIVE_WORKER",
        "QUEUE_WAIT_DURATION",
        "TASK_EXECUTION_DURATION",
        "REJECTION_COUNT",
        "WORKER_THREAD_STATE",
        "DOWNSTREAM_WAIT_BEHAVIOR",
    ];
}

/// 线程池耗尽判定的证据容器（JPA-02-006 §15.2 的属性清单 + §12.2 的诊断门）。
///
/// 字段与 §15.2 一一对应：`pool_id / active_worker_count / maximum_worker_count /
/// queue_size / rejection_count / observation_window / evidence`。注意 §15.2 用的是
/// `*_worker_count` 而 §11.1 用 `active_count / maximum_size`：**同名指标在两个
/// 本体里叫法不同**，本类型按 §15.2 的字段名建模（它是耗尽判据的直接来源），
/// 由 [`PoolExhaustionEvidence::from_snapshot`] 负责跨名取值，避免调用方自己猜对应关系。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PoolExhaustionEvidence {
    /// 目标池（§15.2 `pool_id`）
    pub pool_id: crate::ids::ThreadPoolId,
    /// 活跃 worker 数（§15.2 `active_worker_count`）
    pub active_worker_count: Presence<u64>,
    /// 最大 worker 数（§15.2 `maximum_worker_count`）
    pub maximum_worker_count: Presence<u64>,
    /// 队列长度（§15.2 `queue_size`）
    pub queue_size: Presence<u64>,
    /// 拒绝计数（§15.2 `rejection_count`）
    pub rejection_count: Presence<u64>,
    /// 观测窗口（§15.2 `observation_window`）。
    ///
    /// 没有窗口就不能说「持续」：§15.2 把「导致任务**无法及时开始**」定义为
    /// 一个跨时间的判断，单点采样只能给瞬时值。
    pub observation_window: Option<Duration>,
    /// 实际拿到依据的诊断轴（§15.4 六项的子集）
    pub axes: Vec<DiagnosticAxis>,
    /// 证据引用（§15.2 `evidence`；§16 要求可回溯）
    pub evidence: Vec<crate::lock::EvidenceRef>,
    /// 对象契约版本
    pub schema_version: VersionInfo,
}

impl PoolExhaustionEvidence {
    /// 出诊断结论所需的最少诊断轴数（JPA-04-007 §12.2：**少于三项只输出观察**）。
    pub const MIN_AXES_FOR_DIAGNOSIS: usize = 3;

    /// 从一次池快照取 §15.2 的四个计数（跨名映射唯一的一份实现）。
    #[must_use]
    pub fn from_snapshot(snapshot: &ThreadPoolSnapshot) -> Self {
        Self {
            pool_id: snapshot.pool.id,
            active_worker_count: snapshot.pool.active_count.clone(),
            maximum_worker_count: snapshot.pool.maximum_size.clone(),
            queue_size: snapshot.pool.queue_size.clone(),
            rejection_count: snapshot.pool.rejected_task_count.clone(),
            observation_window: None,
            axes: Vec::new(),
            evidence: Vec::new(),
            schema_version: schema_version(),
        }
    }

    /// 已登记某条诊断轴的依据。
    pub fn record_axis(&mut self, axis: DiagnosticAxis) {
        if !self.axes.contains(&axis) {
            self.axes.push(axis);
        }
    }

    /// 诊断轴是否有重复（重复登记会让「少于三项」的门禁算出假份数）。
    #[must_use]
    pub fn axes_are_unique(&self) -> bool {
        self.axes.len() <= DiagnosticAxis::ALL.len()
            && self
                .axes
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len()
                == self.axes.len()
    }

    /// 能否产出诊断结论（§12.2 的字面门禁：三项依据 + 观测窗口 + 非空证据）。
    ///
    /// 这是**规范给定的门槛**，不是启发式：它不含任何阈值猜测，只做计数。
    /// 不达门槛时分析层仍应输出观察（各字段的实测值），因此另备
    /// [`Self::only_observation_is_producible`]。
    #[must_use]
    pub fn may_diagnose(&self) -> bool {
        self.axes_are_unique()
            && self.axes.len() >= Self::MIN_AXES_FOR_DIAGNOSIS
            && self.observation_window.is_some()
            && !self.evidence.is_empty()
    }

    /// 是否只能输出观察而不能输出诊断（§12.2 的降级侧，与 `may_diagnose` 互补）。
    #[must_use]
    pub fn only_observation_is_producible(&self) -> bool {
        !self.may_diagnose()
    }

    /// 「仅凭线程数达上限」是否足以构成本证据（§15.4 末条：**否**）。
    ///
    /// 即使四个计数全部采到、`active == maximum`，只要诊断轴不足三项仍不得
    /// 出结论——本方法把这条压成一个可断言的不变式。
    #[must_use]
    pub fn is_derivable_from_capacity_only(&self) -> bool {
        false
    }
}

/// 一次采集内按 Java 线程状态计数的容器（§12.1 三形态判据、§12.3 边界）。
///
/// **只有真观测到的状态才进 `entries`**：缺项 = 没观测，不等于该状态计数 0
///（§7.1 的同一条纪律在计数场景的投影）。这也是不用 `[u32; 7]` 的原因——
/// 数组会让「没采到 BLOCKED」与「BLOCKED 为 0」在类型上无法区分。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ThreadStateCensus {
    /// 采集时刻（双快照场景下必须带时刻，否则无法判断分布是瞬时还是持续）
    pub observed_at: Timestamp,
    /// 状态 → 计数（同一状态至多出现一次）
    pub entries: Vec<(JavaThreadState, u64)>,
    /// 参与统计的线程总数。与 `entries` 之和不等即为不一致（可见但不修正）。
    pub total_threads: Presence<u64>,
    /// 来源数据集
    pub source_id: Option<crate::kernel::DataSourceId>,
    /// 本次计数的完备度
    pub completeness: crate::lock::CollectionCompleteness,
    /// 对象契约版本
    pub schema_version: VersionInfo,
}

impl ThreadStateCensus {
    /// 某状态的观测计数；`None` 表示**没观测过**该状态，不是「计数为 0」。
    #[must_use]
    pub fn count_of(&self, state: JavaThreadState) -> Option<u64> {
        self.entries
            .iter()
            .find(|(candidate, _)| *candidate == state)
            .map(|(_, count)| *count)
    }

    /// 某状态是否被观测覆盖。
    #[must_use]
    pub fn is_observed(&self, state: JavaThreadState) -> bool {
        self.count_of(state).is_some()
    }

    /// `RUNNABLE` 是否意味着正在消耗 CPU（JPA-02-006 §8.2：**不保证**）。
    ///
    /// 恒 `false`，与 `parser-thread-dump::JavaThreadState::implies_cpu_running()`
    /// 同一口径的两侧（那里管文本来源，这里管领域计数）。
    #[must_use]
    pub fn runnable_implies_cpu_running(&self) -> bool {
        false
    }

    /// 仅凭状态分布能否证明「长时间锁竞争」（§12.3：**不能**，必须引锁竞争证据）。
    #[must_use]
    pub fn state_distribution_proves_contention(&self) -> bool {
        false
    }

    /// 同一状态是否被重复登记（会让求和翻倍）。
    #[must_use]
    pub fn entries_are_unique(&self) -> bool {
        self.entries
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len()
            == self.entries.len()
    }
}

/// 饥饿原因分类（JPA-02-006 §15.1 列出的五项，§12.2 要求**逐项**给出）。
///
/// 无兜底：§15.1 是穷举清单，且 §12.2 末句明写「**不得**只给「线程饥饿」而不
/// 说明属于哪一类」——一个 `Unknown` 恰恰会把这句话变成空话。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum StarvationCause {
    /// 高优先级线程持续占用资源
    HighPriorityOccupancy,
    /// 线程池工作线程全部被占用
    PoolWorkersFullyOccupied,
    /// 长时间锁竞争
    ProlongedLockContention,
    /// 下游资源等待
    DownstreamResourceWait,
    /// 调度资源不足
    SchedulingShortfall,
}

impl StarvationCause {
    /// 全部取值（§15.1 五项）。
    pub const ALL: [StarvationCause; 5] = [
        StarvationCause::HighPriorityOccupancy,
        StarvationCause::PoolWorkersFullyOccupied,
        StarvationCause::ProlongedLockContention,
        StarvationCause::DownstreamResourceWait,
        StarvationCause::SchedulingShortfall,
    ];

    /// §15.1 列出的五项可能原因（无兜底：§12.2 禁止不给分类）。
    pub const SPEC_TAGS: [&'static str; 5] = [
        "HIGH_PRIORITY_OCCUPANCY",
        "POOL_WORKERS_FULLY_OCCUPIED",
        "PROLONGED_LOCK_CONTENTION",
        "DOWNSTREAM_RESOURCE_WAIT",
        "SCHEDULING_SHORTFALL",
    ];

    /// 该原因成立是否需要锁竞争证据（§12.3：需要，且不得用状态分布替代）。
    pub const fn requires_contention_evidence(self) -> bool {
        matches!(self, StarvationCause::ProlongedLockContention)
    }

    /// 该原因是否需要池维度证据（§15.2/§15.4）。
    pub const fn requires_pool_evidence(self) -> bool {
        matches!(self, StarvationCause::PoolWorkersFullyOccupied)
    }
}

/// 单个原因逐项核对的结果（§12.2「逐项给出是否成立及依据」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CauseVerdict {
    /// 成立（有依据）
    Established,
    /// 不成立（有反证）
    NotEstablished,
    /// 证据不足，无法判定（**不等于**不成立，也不参与统计）
    EvidenceInsufficient,
}

impl CauseVerdict {
    /// 全部取值。
    pub const ALL: [CauseVerdict; 3] = [
        CauseVerdict::Established,
        CauseVerdict::NotEstablished,
        CauseVerdict::EvidenceInsufficient,
    ];

    /// §12.2「逐项给出是否成立及依据」的三态（无兜底：把「不知道」当成
    /// 「不成立」是 §15.1 第 2 条同族的错误）。
    pub const SPEC_TAGS: [&'static str; 3] =
        ["ESTABLISHED", "NOT_ESTABLISHED", "EVIDENCE_INSUFFICIENT"];

    /// 能否写成结论（`EvidenceInsufficient` 只能写成观察，§15.1 第 7 条降级要求）。
    pub const fn may_be_asserted(self) -> bool {
        matches!(self, CauseVerdict::Established)
    }
}

/// 一个原因及其依据（§12.2 要求逐项给出，缺一项就是清单不完整）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StarvationCauseAssessment {
    /// 原因
    pub cause: StarvationCause,
    /// 是否成立
    pub verdict: CauseVerdict,
    /// 依据（`Established`/`NotEstablished` 都必须有实质内容；
    /// `EvidenceInsufficient` 必须说明缺什么）
    pub basis: String,
}

/// 线程饥饿判定容器（JPA-04-007 §12.1 第一行 + §12.2 + §12.3）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StarvationAssessment {
    /// 被判饥饿的线程（线程级饥饿时给出；池级饥饿可为 `None`）
    pub thread_id: Option<crate::ids::ThreadId>,
    /// 关联的池（§12.1 第二行需要）
    pub pool_id: Option<crate::ids::ThreadPoolId>,
    /// 逐原因核对结果（§12.2：必须覆盖 [`StarvationCause::ALL`] 全部五项）
    pub causes: Vec<StarvationCauseAssessment>,
    /// 判据用到的状态分布（可选；只有它时不得得出锁竞争结论）
    pub state_census: Option<ThreadStateCensus>,
    /// 锁竞争证据引用（§12.3：`ProlongedLockContention` 成立的前置）
    pub contention_refs: Vec<crate::lock::EvidenceRef>,
    /// 对象契约版本
    pub schema_version: VersionInfo,
}

impl StarvationAssessment {
    /// 是否逐项覆盖了五个原因（§12.2「逐项给出」的机械形式）。
    #[must_use]
    pub fn covers_every_cause(&self) -> bool {
        StarvationCause::ALL.iter().all(|cause| {
            self.causes
                .iter()
                .filter(|item| item.cause == *cause)
                .count()
                == 1
        })
    }

    /// 是否说明了「属于哪一类」（§12.2 末句：不得只给「线程饥饿」）。
    #[must_use]
    pub fn names_an_established_cause(&self) -> bool {
        self.causes
            .iter()
            .any(|item| item.verdict.may_be_asserted() && !item.basis.trim().is_empty())
    }

    /// 锁竞争这一原因是否按 §12.3 引了锁竞争证据（而不是仅凭状态分布）。
    #[must_use]
    pub fn contention_cause_is_properly_evidenced(&self) -> bool {
        let claimed = self.causes.iter().any(|item| {
            item.cause.requires_contention_evidence() && item.verdict.may_be_asserted()
        });
        !claimed || !self.contention_refs.is_empty()
    }

    /// 证据不足项的数量（降级输出必须带上它，§15.1 第 7 条）。
    #[must_use]
    pub fn insufficient_cause_count(&self) -> usize {
        self.causes
            .iter()
            .filter(|item| item.verdict == CauseVerdict::EvidenceInsufficient)
            .count()
    }
}

/// 池复用对关联置信度的约束（JPA-04-007 §7.4）。
///
/// 住在领域层而不是分析层的原因：这是一条**规范给定的上限**，不是一个可调
/// 阈值。若它只存在于分析层的 `if` 里，第二个消费者（CLI/报告）就可以自由选择
/// 不遵守。此处提供唯一一份常量，三处共用。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PoolReuseConstraint;

impl PoolReuseConstraint {
    /// 只有线程维度证据时的置信度上限（§7.4：不得高于 `MEDIUM`）。
    pub const CEILING: crate::kernel::ConfidenceLevel = crate::kernel::ConfidenceLevel::Medium;

    /// §7.4 要求随结论一并输出的反证条件原文（不得只写「可能误归属」这种
    /// 无法核对的改写）。
    pub const fn counter_evidence_wording() -> &'static str {
        "线程池复用可能跨请求错误归属"
    }

    /// 线程维度证据能否给出高于 [`Self::CEILING`] 的置信度（§7.4：**不能**）。
    #[must_use]
    pub fn allows_exceeding_ceiling() -> bool {
        false
    }

    /// `traceId` 与线程推断冲突时以何者为准（§7.4：显式上下文，并记录被否决的推断）。
    #[must_use]
    pub fn prefer_explicit_context_over_thread_inference() -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::{ClockDomainId, RawUnit, TimeScale};

    fn ts(value: i64) -> Timestamp {
        Timestamp::from_raw(
            value,
            RawUnit::Millisecond,
            ClockDomainId::host_wall_clock(),
            TimeScale::UnixTime,
        )
    }

    fn tid(jvm: JvmInstanceId, raw: u64, kind: ThreadType) -> ThreadId {
        ThreadId {
            jvm_instance_id: jvm,
            jvm_thread_id: raw,
            thread_type: kind,
            native_thread_id: None,
        }
    }

    #[test]
    fn thread_type_cardinality() {
        assert_eq!(ThreadType::ALL.len(), 5);
        assert!(ThreadType::Virtual.has_carrier());
        assert!(!ThreadType::Platform.has_carrier());
    }

    #[test]
    fn java_thread_state_has_seven_values() {
        assert_eq!(JavaThreadState::ALL.len(), 7);
        assert!(JavaThreadState::Blocked.is_parked_by_jvm());
        // §8.2：RUNNABLE 不蕴含在消耗 CPU，因此不得归入「被 JVM 挂起」
        assert!(!JavaThreadState::Runnable.is_parked_by_jvm());
    }

    #[test]
    fn lifecycle_stages_are_not_a_state_machine() {
        // §7.1：阶段可反复转换，因此模型不提供「非法转换」判定，只做记录。
        assert_eq!(ThreadLifecycleStage::ALL.len(), 8);
        assert_eq!(ThreadLifecycleEventType::ALL.len(), 7);
    }

    #[test]
    fn thread_type_participates_in_identity() {
        let jvm = JvmInstanceId::new();
        // 同一 JVM 内同 ID 不同类型必须是不同身份（§4.2 身份组成）
        assert_ne!(
            tid(jvm, 1, ThreadType::Platform),
            tid(jvm, 1, ThreadType::Virtual)
        );
    }

    #[test]
    fn missing_creation_time_is_flagged_not_invented() {
        // §7.3：不得把采集窗口起点误认为线程创建时间
        let thread = Thread::new(
            crate::ids::ThreadId::new(),
            tid(JvmInstanceId::new(), 7, ThreadType::Platform),
        );
        assert!(thread.lifecycle_is_partial_at_start(Some(&ts(1_000))));
        assert!(!thread.lifecycle_is_partial_at_start(None));
        assert_eq!(thread.creation_time, None);
    }

    #[test]
    fn pinning_requires_an_explicit_reason() {
        let virtual_thread = tid(JvmInstanceId::new(), 20, ThreadType::Virtual);
        let carrier = tid(JvmInstanceId::new(), 21, ThreadType::Platform);
        let mut mount = MountInterval {
            virtual_thread,
            carrier_thread: carrier,
            mounted_at: ts(1),
            unmounted_at: None,
            state: MountState::Mounted,
            pinned: false,
            pinning_reason: None,
        };
        assert!(mount.pinning_evidence_is_coherent());
        assert!(mount.is_open());
        // 声称被 Pin 却没给原因 → 不合格记录
        mount.pinned = true;
        assert!(!mount.pinning_evidence_is_coherent());
        mount.pinning_reason = Some(PinningReason::Monitor);
        assert!(mount.pinning_evidence_is_coherent());
        assert!(PinningReason::Monitor.is_actionable());
        assert!(!PinningReason::Unknown.is_actionable());
    }

    #[test]
    fn stack_absence_never_means_no_calls() {
        // §10.4：栈缺失不代表线程没有执行调用
        for completeness in StackCompleteness::ALL {
            assert!(!completeness.implies_no_execution());
        }
        assert_eq!(StackCompleteness::ALL.len(), 5);
        assert_eq!(StackSourceKind::ALL.len(), 5);
    }

    #[test]
    fn observation_carries_source_and_confidence() {
        // §8.6 七字段齐备
        let observation = ThreadStateObservation::new(
            "obs-1",
            tid(JvmInstanceId::new(), 3, ThreadType::Platform),
            JavaThreadState::Blocked,
            ts(1),
            QualityState::Observed,
            Confidence::new(0.9).unwrap(),
        );
        assert_eq!(observation.observation_duration, None);
        assert!(observation.source.is_direct_evidence());
    }

    #[test]
    fn unknown_tags_are_absorbed() {
        assert_eq!(
            serde_json::from_str::<ThreadType>("\"COOPERATIVE\"").unwrap(),
            ThreadType::Unknown
        );
        assert_eq!(
            serde_json::from_str::<JavaThreadState>("\"MOUNTED_WAITING\"").unwrap(),
            JavaThreadState::Unknown
        );
        assert_eq!(
            serde_json::from_str::<MountState>("\"SWAPPED\"").unwrap(),
            MountState::Unknown
        );
    }

    #[test]
    fn pool_fields_are_exactly_the_eleven_of_jpa_02_006_s11_1() {
        // §7.1 第一句：字段以 §11.1 为准。新建时七个数值全 ABSENT，一个不多一个不少。
        let pool = ThreadPool::new(crate::ids::ThreadPoolId::new());
        assert_eq!(ThreadPool::NUMERIC_FIELDS, 7);
        assert_eq!(pool.absent_field_count(), 7);
        // 名字没采到就是 None，不得空串兜底
        assert_eq!(pool.pool_name, None);
        // §11.1 没给 pool_type 的取值域，所它是文本（不存枚举）
        assert!(pool.pool_type.is_none());
    }

    #[test]
    fn absent_pool_counters_never_become_zero() {
        // §7.1 第 1 条：`active_count = 0` 与「没采到」是两件事。
        let mut pool = ThreadPool::new(crate::ids::ThreadPoolId::new());
        pool.active_count = Presence::measured(0);
        assert_eq!(pool.active_count.value(), Some(&0));
        assert_eq!(pool.absent_field_count(), 6);
        // jstack 单源典型场景：完成/拒绝计数不可得（§7.1 第 2 条点名）
        pool.completed_task_count = Presence::absent(AbsentReason::CapabilityMissing);
        pool.rejected_task_count = Presence::absent(AbsentReason::CapabilityMissing);
        assert_eq!(
            pool.completed_task_count.reason(),
            Some(AbsentReason::CapabilityMissing)
        );
        // 可补采 vs 永久缺口必须能分开（§15.1 第 1 条逐类披露）
        assert!(!AbsentReason::CapabilityMissing.is_recoverable());
        let not_requested: Presence<u64> = Presence::absent(AbsentReason::NotRequested);
        assert!(not_requested
            .reason()
            .is_some_and(|reason| reason.is_recoverable()));
    }

    #[test]
    fn utilization_is_not_produced_when_the_denominator_is_missing_or_zero() {
        let mut pool = ThreadPool::new(crate::ids::ThreadPoolId::new());
        pool.active_count = Presence::measured(4);
        let mut snapshot = snapshot_of(pool.clone());
        // 分母未采到 → 不产出（§7.3 第 1 行：而不是产出 0）
        assert_eq!(snapshot.utilization(), None);
        pool.maximum_size = Presence::measured(0);
        snapshot = snapshot_of(pool.clone());
        // 分母为 0 → 不产出，也不产出无穷大
        assert_eq!(snapshot.utilization(), None);
        assert!(!snapshot.is_at_maximum_capacity());
        pool.maximum_size = Presence::measured(8);
        snapshot = snapshot_of(pool);
        assert_eq!(snapshot.utilization(), Some(0.5));
    }

    #[test]
    fn capacity_at_maximum_is_never_a_diagnosis_by_itself() {
        // §15.4 末条 + §7.3 禁令 3：不得仅凭线程数达最大值就判定池故障。
        // §11.5 第 1 条：队列积压不必然意味着线程阻塞。两个恒假量必须永远为假。
        let mut pool = ThreadPool::new(crate::ids::ThreadPoolId::new());
        pool.active_count = Presence::measured(8);
        pool.maximum_size = Presence::measured(8);
        pool.queue_size = Presence::measured(10_000);
        let snapshot = snapshot_of(pool);
        assert!(snapshot.is_at_maximum_capacity());
        assert!(!snapshot.size_at_maximum_alone_proves_exhaustion());
        assert!(!snapshot.backlog_alone_proves_blocking());
        // 有界/无界必须记录：同是积压，含义不同（§7.3 第 2 行）
        assert!(QueueBound::Bounded.backlog_implies_rejection_risk());
        assert!(!QueueBound::Unbounded.backlog_implies_rejection_risk());
        assert!(!QueueBound::Unknown.backlog_implies_rejection_risk());
    }

    #[test]
    fn fewer_than_three_diagnostic_axes_produce_observation_only() {
        // §12.2：少于三项可依据证据时，只输出观察不输出诊断结论。
        let mut evidence = PoolExhaustionEvidence {
            pool_id: crate::ids::ThreadPoolId::new(),
            active_worker_count: Presence::measured(8),
            maximum_worker_count: Presence::measured(8),
            queue_size: Presence::measured(120),
            rejection_count: Presence::absent(AbsentReason::CapabilityMissing),
            observation_window: Some(Duration::from_millis(60_000).unwrap()),
            axes: Vec::new(),
            evidence: vec![evidence_ref()],
            schema_version: schema_version(),
        };
        assert!(evidence.only_observation_is_producible());
        evidence.record_axis(DiagnosticAxis::ActiveWorker);
        evidence.record_axis(DiagnosticAxis::WorkerThreadState);
        assert!(
            evidence.only_observation_is_producible(),
            "两项仍不够（§12.2）"
        );
        evidence.record_axis(DiagnosticAxis::QueueWaitDuration);
        assert!(evidence.may_diagnose());
        // 重复登记同一轴不得算成两项（否则门栈可被刷数字绕过）
        evidence.record_axis(DiagnosticAxis::QueueWaitDuration);
        assert!(evidence.axes_are_unique());
        assert_eq!(evidence.axes.len(), 3);
        // 无证据不得诊断，即使轴数达标
        evidence.evidence.clear();
        assert!(evidence.only_observation_is_producible());
        // §15.4：轴齐了但没有观测窗口，仍不得说「持续」（§15.2）
        evidence.evidence.push(evidence_ref());
        evidence.observation_window = None;
        assert!(evidence.only_observation_is_producible());
        assert!(!evidence.is_derivable_from_capacity_only());
    }

    #[test]
    fn the_three_phenomena_never_imply_each_other() {
        // §12.1 三件不同的事 + §15.3「Queue Saturation 不必然等同于 Thread Starvation」。
        assert_eq!(PerformancePhenomenon::ALL.len(), 3);
        for from in PerformancePhenomenon::ALL {
            for to in PerformancePhenomenon::ALL {
                assert!(!from.implies(to), "{from:?} 不得直接当成 {to:?} 的证据");
            }
        }
        // §7.3 禁令 2：三形态必须分开，且只有容量不足能拿扩容当处方
        assert_eq!(SaturationShape::ALL.len(), 3);
        assert_eq!(
            SaturationShape::ALL
                .iter()
                .filter(|s| s.is_a_capacity_problem())
                .count(),
            1
        );
    }

    #[test]
    fn census_absence_is_not_a_zero_count() {
        let census = ThreadStateCensus {
            observed_at: ts(1),
            entries: vec![
                (JavaThreadState::Runnable, 3),
                (JavaThreadState::Waiting, 1),
            ],
            total_threads: Presence::measured(4),
            source_id: None,
            completeness: crate::lock::CollectionCompleteness::Complete,
            schema_version: schema_version(),
        };
        // BLOCKED 没出现在 entries = 没观测，不是 0
        assert!(!census.is_observed(JavaThreadState::Blocked));
        assert_eq!(census.count_of(JavaThreadState::Blocked), None);
        assert_eq!(census.count_of(JavaThreadState::Runnable), Some(3));
        assert!(census.entries_are_unique());
        // §8.2：RUNNABLE 不意味着正在消耗 CPU；状态分布不能证明锁竞争
        assert!(!census.runnable_implies_cpu_running());
        assert!(!census.state_distribution_proves_contention());
    }

    #[test]
    fn starvation_must_name_which_cause_and_back_lock_claims() {
        // §12.2 末句：不得只给「线程饥饿」而不说明属于哪一类；
        // §12.3：锁竞争导致的饥饿必须引锁竞争证据（不只凭状态分布）。
        let assessment = StarvationAssessment {
            thread_id: None,
            pool_id: Some(crate::ids::ThreadPoolId::new()),
            causes: StarvationCause::ALL
                .iter()
                .map(|cause| StarvationCauseAssessment {
                    cause: *cause,
                    verdict: CauseVerdict::EvidenceInsufficient,
                    basis: "未采到对应证据".to_string(),
                })
                .collect(),
            state_census: None,
            contention_refs: Vec::new(),
            schema_version: schema_version(),
        };
        assert_eq!(StarvationCause::ALL.len(), 5);
        assert!(assessment.covers_every_cause());
        assert!(!assessment.names_an_established_cause());
        assert_eq!(assessment.insufficient_cause_count(), 5);
        // 未声称锁竞争时，无引用不算违规
        assert!(assessment.contention_cause_is_properly_evidenced());
        // 声称锁竞争却不引证据 → 按 §12.3 不合格
        let mut claiming = assessment.clone();
        claiming.causes[2] = StarvationCauseAssessment {
            cause: StarvationCause::ProlongedLockContention,
            verdict: CauseVerdict::Established,
            basis: "BLOCKED 占比高".to_string(),
        };
        assert!(!claiming.contention_cause_is_properly_evidenced());
        assert!(claiming.names_an_established_cause());
        claiming.contention_refs.push(evidence_ref());
        assert!(claiming.contention_cause_is_properly_evidenced());
        // 只有 §15.1 列出的两项要求额外证据类型
        assert_eq!(
            StarvationCause::ALL
                .iter()
                .filter(|cause| cause.requires_contention_evidence())
                .count(),
            1
        );
        assert_eq!(
            StarvationCause::ALL
                .iter()
                .filter(|cause| cause.requires_pool_evidence())
                .count(),
            1
        );
    }

    #[test]
    fn pool_reuse_caps_thread_only_correlation_at_medium() {
        // §7.4：只有线程维度证据时，关联置信度不得高于 MEDIUM，且必须带反证条件。
        assert_eq!(
            PoolReuseConstraint::CEILING,
            crate::kernel::ConfidenceLevel::Medium
        );
        assert!(!PoolReuseConstraint::allows_exceeding_ceiling());
        assert!(PoolReuseConstraint::prefer_explicit_context_over_thread_inference());
        assert!(PoolReuseConstraint::counter_evidence_wording().contains("跨请求错误归属"));
        // HIGH 高于上限：上限判定必须能拦住它
        assert!(crate::kernel::ConfidenceLevel::High > PoolReuseConstraint::CEILING);
    }

    #[test]
    fn mount_events_without_a_carrier_must_be_marked_incomplete() {
        // §21.2 第 4 条：生命周期不完整必须明确标记，不得默默当成正常事件。
        let mut event = ThreadLifecycleEvent {
            observation_id: "obs-1".to_string(),
            thread_id: crate::ids::ThreadId::new(),
            event_type: ThreadLifecycleEventType::Mounted,
            occurred_at: ts(1),
            carrier_thread_id: None,
            observed_state: None,
            source_id: None,
            completeness: crate::lock::CollectionCompleteness::Partial,
            source: "jstack".to_string(),
            quality: QualityState::Inferred,
            schema_version: schema_version(),
        };
        assert!(event.carrier_is_expected());
        assert!(
            event.carrier_absence_is_expected(),
            "已标 Partial 就是可接受的空"
        );
        // 自称 Complete 却缺载体 → 自相矛盾，必须被拦住
        event.completeness = crate::lock::CollectionCompleteness::Complete;
        assert!(!event.carrier_absence_is_expected());
        // 非 Mount 事件没有载体是事实，不是缺口
        event.event_type = ThreadLifecycleEventType::Created;
        assert!(event.carrier_absence_is_expected());
    }

    fn snapshot_of(pool: ThreadPool) -> ThreadPoolSnapshot {
        ThreadPoolSnapshot {
            observation_id: "pool-obs-1".to_string(),
            pool,
            observed_at: ts(1),
            queue_bound: QueueBound::Unknown,
            source_id: None,
            completeness: crate::lock::CollectionCompleteness::Complete,
            schema_version: schema_version(),
        }
    }

    fn evidence_ref() -> crate::lock::EvidenceRef {
        crate::lock::EvidenceRef {
            evidence_id: crate::kernel::EvidenceId::new(),
            source: crate::lock::LockEventSource::Jfr,
            locator: "jfr://jdk.ThreadPark#12".to_string(),
        }
    }

    /// L3 字段名叫 `*_ms`，而解析层给的是纳秒：差三个量级就是本次现场报的数
    /// （`cpu=207.53ms` 读成 207530 会比原值大 1000 倍）。
    #[test]
    fn runtime_counters_report_milliseconds_not_microseconds() {
        let counters = ThreadRuntimeCounters::from_nanos(
            Some(207_530_000),
            Some(18_200_000_000),
            QualityState::Observed,
        )
        .expect("两项都有值");
        assert_eq!(counters.cpu_time_ms, Some(207));
        assert_eq!(counters.elapsed_ms, Some(18_200));
        assert_eq!(counters.source, QualityState::Observed);
        assert!(counters.has_any());
    }

    /// 「没写」与「写了但不足 1 ms / 写坏了」必须仍是两种事实（§3.4）。
    #[test]
    fn absent_counters_are_not_collapsed_into_zeroed_ones() {
        assert_eq!(
            ThreadRuntimeCounters::from_nanos(None, None, QualityState::Observed),
            None,
            "两项都没写 ⇒ 没有这组事实，不落全 0 计数"
        );
        let written =
            ThreadRuntimeCounters::from_nanos(Some(250_000), Some(-1), QualityState::Observed)
                .expect("写了就是写了，哪怕不足 1 ms 或是负数");
        assert_eq!(written.cpu_time_ms, Some(0));
        assert_eq!(written.elapsed_ms, Some(0));
        assert!(written.has_any());
        assert_eq!(
            ThreadRuntimeCounters::from_nanos(Some(1_500_000), None, QualityState::Observed)
                .map(|item| item.elapsed_ms),
            Some(None::<u64>),
            "cpu 有值不能让缺失的 elapsed 沾光成 0"
        );
    }
}
