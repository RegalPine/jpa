//! GC 事件本体（JPA-02-005 §4~§10、JPA-04-006 §4~§6）。
//!
//! ## 本模块承担什么、不承担什么
//!
//! 与 [`crate::memory`] 同样的分层纪律（`lib.rs` 硬约束 1）：只建模型与契约。
//! GC 指标计算、效率判定、暂停分布、跨快照/跨窗口差分一律在 `jpa-analysis-gc`
//! （P5 计划 Stage 6）。本层负责的是「一条 GC 事件/周期/阶段/停顿/堆状态
//! 记录说清楚了自己是什么、缺了什么、能不能这么解释」。
//!
//! | 规范 | 范围 | 本模块的落地物 |
//! |---|---|---|
//! | JPA-02-005 §4 | 核心概念 | [`GarbageCollector`]、[`GcEvent`]、[`GcCycle`]、[`GcPhase`] |
//! | JPA-02-005 §5 | GC 类型 | [`GcCycleType`]（七值，同时覆盖 JPA-04-006 §6.2 的 `CONCURRENT_CYCLE` 别名） |
//! | JPA-02-005 §6 | 暂停与 STW | [`GcPause`]、[`GcPauseType`]、[`PauseDuration`] |
//! | JPA-02-005 §7 | 并发阶段 | [`GcExecutionMode`]、[`GcParallelism`]、[`GcApplicationConcurrency`] |
//! | JPA-02-005 §8 | GC Cause | [`GcCause`]、[`GcCauseInfo`]（Cause/Trigger/Requester/Operation 四分离） |
//! | JPA-02-005 §9 | 回收目标 | [`CollectionTarget`]、[`GenerationKind`] |
//! | JPA-02-005 §10 | 回收效果 | [`GcReclamationResult`]、[`ReclaimedBytesBasis`]、[`HeapState`] |
//! | JPA-04-006 §4 | 领域分析模型 | 上述五类实体的图/分析侧属性合并 |
//! | JPA-04-006 §5 | 事件标准化 | [`GcEventType`]、[`GcStandardizedField`]、[`GcRawPreservation`]、[`DuplicateOrigin`] |
//! | JPA-04-006 §6 | Cycle 识别与关联 | [`GcCycleStatus`]、[`CycleLinkBasis`] |
//!
//! ## 与统一事件模型的关系（不得改基数）
//!
//! [`crate::event::EventCategory::GcEvent`]（`event.rs:38`）是 GC 事件在统一事件层
//! 的类别标签，十类基数由 JPA-02-012 §8.8 锁定，本模块**不触碰**。关系是
//! 「一条 [`GcEvent`] 对应一条 `event_type = GcEvent` 的 `UnifiedEvent`」：
//! 两者共用 [`kernel::EventId`]，故 [`GcEvent::id`] 直接取 `EventId`，
//! 而周期/阶段/停顿各有独立 ID（见 `crates/domain/src/ids.rs` 的注释）。
//!
//! ## 两份规范的口径差异与本轮取舍
//!
//! | 概念 | JPA-02-005 | JPA-04-006 | 本轮做法 |
//! |---|---|---|---|
//! | Cycle 类型 | §5.1 七类，并发项叫 `CONCURRENT_GC` | §6.2 七类，叫 `CONCURRENT_CYCLE` | 同一概念的别名，取 **七值**单一枚举（序列化标签用 `CONCURRENT_CYCLE`，`CONCURRENT_GC` 在文档标注），不建两套枚举——否则「并发周期数」会出现两个真值 |
//! | 阶段执行模式 | §7.1 五值混合了「STW/并发」与「串行/并行后台」两个轴 | §7.2 明确指出是两个维度，建议拆成 `execution_parallelism` + `application_concurrency` | **两者共存**：保留 [`GcExecutionMode`] 五值以承载来源标签，同时按 §7.2 用 [`GcParallelism`] 与 [`GcApplicationConcurrency`] 两个正交字段表达分析口径；[`GcExecutionMode::parallelism`] / [`GcExecutionMode::concurrency`] 给出投影 |
//! | 数据缺失状态 | 未单列 | §5.3 第 8 项要求保留 | 复用 §5.2 的十四项标准化字段清单作为缺失词汇表（[`GcRawPreservation::missing_fields`]），不另立枚举——同一份「必须包含」清单正是「可能缺什么」的取值域 |
//! | 回收字节 | §10.3/§10.4 三分类 | §4.5 只给 Heap State | 取 §10.4 的 [`ReclaimedBytesBasis`] 三值，并把 §10.3 的禁令做成恒假入口 |

use serde::{Deserialize, Serialize};

use crate::ids::{GcCollectorId, GcCycleId, GcPauseId, GcPhaseId, GcReclamationId};
use crate::kernel::{
    DataSize, DataSourceId, Duration, DurationUnit, EventId, JvmInstanceId, QualityState,
    SourceKind, Timestamp, VersionInfo,
};
use crate::schema_version;

/// `left` 是否不晚于 `right`（走 kernel 的时间戳比较语义）。
///
/// `Timestamp` 不实现 `Ord`（JPA-02-011：得先解时钟域），无 `ClockMapping` 时
/// 跨时钟域比较返回「不确定」——本函数把不确定归到**不判定**（返回 true），
/// 不猜顺序（同口径见 `profile.rs:1213`）。
fn not_after(left: &Timestamp, right: &Timestamp) -> bool {
    !matches!(
        left.compare(right, None).ordering(),
        Some(core::cmp::Ordering::Greater)
    )
}

/// 两个时间点之间的时长（仅当双方都可归一化到 epoch 纳秒且顺序正确）。
///
/// 单调时钟来源没有 `normalized_nanos`（JPA-02-011 相对语义），此时返回 `None`
/// 而不是把两个不同量纲的纳秒值相减。
fn elapsed(start: &Timestamp, end: &Timestamp) -> Option<Duration> {
    match (start.normalized_nanos(), end.normalized_nanos()) {
        (Some(first), Some(last)) if last >= first => Some(Duration::from_nanos(last - first)),
        _ => None,
    }
}

// ================================================================================
// §4.1 收集器 + §5 GC 类型
// ================================================================================

/// 收集器家族（JPA-02-005 §4.1 列举的常见收集器）。
///
/// §4.1 末段：「收集器名称和行为必须结合 JDK 版本解释」——因此本枚举只是
/// **家族**归组，具体行为口径在 `analysis-gc` 按「收集器 × JDK 版本」分臂
/// （P5 计划 Stage 6.1），不得由家族名直接推导语义。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CollectorFamily {
    /// Serial GC（单线程年轻代 + 串行 Full）
    Serial,
    /// Parallel GC（Throughput 收集器）
    Parallel,
    /// CMS（历史版本，JDK 9 起废弃、JDK 14 移除）
    Cms,
    /// G1 GC（Region 化分代）
    G1,
    /// ZGC（并发着色指针）
    Zgc,
    /// Shenandoah GC（并发转发指针）
    Shenandoah,
    /// Epsilon GC（不执行常规垃圾回收，§4.1 明确列出）
    Epsilon,
    /// 其它/未列举的收集器（含第三方与实验实现）
    Other,
    /// 未识别：**不得默认成 `Serial`**
    #[default]
    #[serde(other)]
    Unknown,
}

impl CollectorFamily {
    /// §4.1 列举 + 兜底（共九值）。
    pub const ALL: [CollectorFamily; 9] = [
        CollectorFamily::Serial,
        CollectorFamily::Parallel,
        CollectorFamily::Cms,
        CollectorFamily::G1,
        CollectorFamily::Zgc,
        CollectorFamily::Shenandoah,
        CollectorFamily::Epsilon,
        CollectorFamily::Other,
        CollectorFamily::Unknown,
    ];

    /// 该家族是否具备并发回收能力（JPA-02-005 §4.1 `concurrent_capability` 的家族级默认）。
    ///
    /// 这是**家族级提示**而不是结论：`Unknown`/`Other` 返回 false 只表示「不声称具备」，
    /// 收集器实例的实际能力走 [`GarbageCollector::concurrent_capability`]。
    #[must_use]
    pub const fn may_collect_concurrently(self) -> bool {
        matches!(
            self,
            CollectorFamily::Cms
                | CollectorFamily::G1
                | CollectorFamily::Zgc
                | CollectorFamily::Shenandoah
        )
    }
}

/// 垃圾收集器（JPA-02-005 §4.1 建议属性八项）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GarbageCollector {
    /// 收集器身份（§4.1 `collector_id`）
    pub id: GcCollectorId,
    /// 所属 JVM 实例（§4.1 `runtime_reference`）
    pub jvm_instance_id: JvmInstanceId,
    /// 收集器名称（§4.1 `collector_name`；原文照录，是观测属性不是身份）
    pub name: Option<String>,
    /// 实现版本（§4.1 `collector_version`）
    pub version: Option<VersionInfo>,
    /// 家族（§4.1 `collector_family`）
    pub family: CollectorFamily,
    /// 支持的堆区域（§4.1 `supported_generations`；空表＝未观测到，不等于「无分代」，
    /// 与 [`crate::memory::Heap::regions_enumerated`] 同口径）
    pub supported_generations: Vec<GenerationKind>,
    /// 并发能力（§4.1 `concurrent_capability`；`None`＝未知，不是「不具备」）
    pub concurrent_capability: Option<bool>,
    /// 配置参数（§4.1 `configuration`；原文保留，敏感项脱敏属存储层）
    pub configuration: Option<String>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl GarbageCollector {
    /// 新建收集器记录：身份与 JVM 实例必填，其余从「未知」出发。
    #[must_use]
    pub fn new(id: GcCollectorId, jvm_instance_id: JvmInstanceId) -> Self {
        Self {
            id,
            jvm_instance_id,
            name: None,
            version: None,
            family: CollectorFamily::Unknown,
            supported_generations: Vec::new(),
            concurrent_capability: None,
            configuration: None,
            schema_version: schema_version(),
        }
    }

    /// 是否已把名称与 JDK 版本一起登记（§4.1 末段要求的可解释性前提）。
    #[must_use]
    pub fn is_interpretable(&self) -> bool {
        self.name.is_some() && self.version.is_some()
    }

    /// 并发能力是否已声明（`None` 时不得把周期当纯 STW 处理）。
    #[must_use]
    pub const fn concurrency_declared(&self) -> bool {
        self.concurrent_capability.is_some()
    }
}

/// 分代类型（JPA-02-005 §9.2 四类）。
///
/// §9.2 末段是硬约束：「不同收集器可能没有传统意义上的 Generation，因此
/// Generation 必须允许为空」——所以所有携带分代的字段都是 `Option`/`Vec`，
/// 缺分代信息时**不得补成 `Young`+`Old`**（同口径见 JPA-02-004 §4.2）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GenerationKind {
    /// 年轻代（§9.2 `YOUNG_GENERATION`）
    YoungGeneration,
    /// 老年代（§9.2 `OLD_GENERATION`）
    OldGeneration,
    /// 永久代（§9.2 `PERMANENT_GENERATION`；历史 JVM，JDK 8 起被元空间取代）
    PermanentGeneration,
    /// 其它/收集器特定的区域分类（§9.2 `OTHER_GENERATION`）
    OtherGeneration,
    /// 未识别（§9.2 未列举，本层 `#[serde(other)]` 兜底）
    #[default]
    #[serde(other)]
    Unknown,
}

impl GenerationKind {
    /// §9.2 四类 + 兜底（共五值）。
    pub const ALL: [GenerationKind; 5] = [
        GenerationKind::YoungGeneration,
        GenerationKind::OldGeneration,
        GenerationKind::PermanentGeneration,
        GenerationKind::OtherGeneration,
        GenerationKind::Unknown,
    ];
}

/// GC 周期类型（JPA-02-005 §5.1 七类 + JPA-04-006 §6.2 七类，同一套取值）。
///
/// `ConcurrentCycle` 即 02-005 的 `CONCURRENT_GC`（两套规范同概念不同名，
/// 模块文档冲突表已登记）。
///
/// §5.4/§6.2 的禁令做成方法：[`GcCycleType::may_be_inferred_from_pause`] 恒 false，
/// 对应「FULL_GC 必须依据来源事件语义识别，不得仅根据暂停时间长短判断」（04 §6.2 末段）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GcCycleType {
    /// 年轻代回收（§5.1/§6.2 `YOUNG_GC`；**不等于只回收 Eden**，§5.2 末段）
    YoungGc,
    /// 老年代回收（`OLD_GC`）
    OldGc,
    /// 混合回收（`MIXED_GC`；§5.3：与特定收集器相关，不得假定所有分代收集器都有）
    MixedGc,
    /// 全堆/大范围回收（`FULL_GC`；§5.4：范围与阶段依收集器和版本而定）
    FullGc,
    /// 并发回收周期（02 §5.1 `CONCURRENT_GC` / 04 §6.2 `CONCURRENT_CYCLE`，
    /// 持久化标签取 04 的 `CONCURRENT_CYCLE`）
    ConcurrentCycle,
    /// 元数据相关回收（§5.1/§6.2 `METADATA_GC`）
    MetadataGc,
    /// 无法准确分类（04 §6.2 列的就是 `UNKNOWN`，不带 `_GC` 后缀）
    #[default]
    #[serde(other)]
    Unknown,
}

impl GcCycleType {
    /// §5.1/§6.2 七值全集。
    pub const ALL: [GcCycleType; 7] = [
        GcCycleType::YoungGc,
        GcCycleType::OldGc,
        GcCycleType::MixedGc,
        GcCycleType::FullGc,
        GcCycleType::ConcurrentCycle,
        GcCycleType::MetadataGc,
        GcCycleType::Unknown,
    ];

    /// 能否凭暂停时长推断本类型？**永远 false**（04 §6.2 末段）。
    #[must_use]
    pub const fn may_be_inferred_from_pause() -> bool {
        false
    }

    /// 该类型是否必然包含并发阶段（§5.5：并发回收不代表整个周期没有 STW）。
    #[must_use]
    pub const fn implies_concurrent_work(self) -> bool {
        matches!(self, GcCycleType::ConcurrentCycle)
    }
}

// ================================================================================
// §5 事件标准化（JPA-04-006 §5）
// ================================================================================

/// 标准事件分类（JPA-04-006 §5.1 表格十三类 + 未分类）。
///
/// §5.1 末段：「上述事件类型用于统一分类，不意味着每种收集器都能提供全部事件」
/// ——因此本枚举是**词汇表**而不是能力清单，收集器实际提供哪些由 Parser Capability
/// 声明（JPA-03-007 §3.5 同口径）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GcEventType {
    /// GC 开始/结束（Lifecycle）
    Lifecycle,
    /// GC 周期（Young/Old/Full/Mixed）
    Cycle,
    /// GC 暂停（Pause Start/End）
    Pause,
    /// GC 阶段（Mark/Sweep/Compact/Evacuate）
    Phase,
    /// 并发阶段（Concurrent Mark/Sweep）
    ConcurrentPhase,
    /// 堆状态（Heap Before/After）
    HeapState,
    /// 分配事件（Allocation Failure、Humongous Allocation）
    Allocation,
    /// 晋升事件（Promotion、Tenuring）
    Promotion,
    /// 引用处理（Soft/Weak/Phantom）
    ReferenceProcessing,
    /// 类卸载
    ClassUnloading,
    /// 安全点（Safepoint Begin/End）
    Safepoint,
    /// 收集器配置
    Configuration,
    /// GC 告警（To-space Exhausted、Allocation Stall 等）
    Warning,
    /// 未分类
    #[default]
    #[serde(other)]
    Unknown,
}

impl GcEventType {
    /// §5.1 十三类 + 未分类（共十四值）。
    pub const ALL: [GcEventType; 14] = [
        GcEventType::Lifecycle,
        GcEventType::Cycle,
        GcEventType::Pause,
        GcEventType::Phase,
        GcEventType::ConcurrentPhase,
        GcEventType::HeapState,
        GcEventType::Allocation,
        GcEventType::Promotion,
        GcEventType::ReferenceProcessing,
        GcEventType::ClassUnloading,
        GcEventType::Safepoint,
        GcEventType::Configuration,
        GcEventType::Warning,
        GcEventType::Unknown,
    ];

    /// 该事件是否代表堆使用量变化的观测点（供 Stage 6 指标口径复用，非判定结论）。
    #[must_use]
    pub const fn carries_heap_state(self) -> bool {
        matches!(
            self,
            GcEventType::HeapState | GcEventType::Cycle | GcEventType::Allocation
        )
    }
}

/// 标准化字段清单（JPA-04-006 §5.2「统一事件模型必须包含」十四项）。
///
/// 本枚举有两个用途：① 作为 §5.2 契约的可测试载体
/// （[`GcEvent::missing_standardized_fields`]）；② 作为 §5.3 第 8 项「数据缺失状态」
/// 的取值域（[`GcRawPreservation::missing_fields`]），避免另立一套高度重合的枚举。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GcStandardizedField {
    /// Event Identity
    #[default]
    EventIdentity,
    /// JVM Identity
    JvmIdentity,
    /// Source Identity
    SourceIdentity,
    /// Event Timestamp
    EventTimestamp,
    /// Event Duration
    EventDuration,
    /// Event Type
    EventType,
    /// Collector Type
    CollectorType,
    /// GC Cycle Identity
    GcCycleIdentity,
    /// GC Phase Identity
    GcPhaseIdentity,
    /// GC Cause
    GcCause,
    /// Heap State
    HeapState,
    /// Pause Information
    PauseInformation,
    /// Concurrency Information
    ConcurrencyInformation,
    /// Quality Metadata
    QualityMetadata,
}

impl GcStandardizedField {
    /// §5.2 十四项全集（顺序与规范逐字对应）。
    pub const ALL: [GcStandardizedField; 14] = [
        GcStandardizedField::EventIdentity,
        GcStandardizedField::JvmIdentity,
        GcStandardizedField::SourceIdentity,
        GcStandardizedField::EventTimestamp,
        GcStandardizedField::EventDuration,
        GcStandardizedField::EventType,
        GcStandardizedField::CollectorType,
        GcStandardizedField::GcCycleIdentity,
        GcStandardizedField::GcPhaseIdentity,
        GcStandardizedField::GcCause,
        GcStandardizedField::HeapState,
        GcStandardizedField::PauseInformation,
        GcStandardizedField::ConcurrencyInformation,
        GcStandardizedField::QualityMetadata,
    ];

    /// 是否为**必需**字段（必需项缺失即事件不合格；非必需项由来源能力决定）。
    ///
    /// 判据来自 §5.2「必须包含」与 JPA-03-008 各来源可得性的交集：
    /// 周期/阶段身份、Cause、堆状态、暂停与并发信息都可能因收集器与事件类型而缺失，
    /// 因此它们是「条件性」字段。
    #[must_use]
    pub const fn is_mandatory(self) -> bool {
        matches!(
            self,
            GcStandardizedField::EventIdentity
                | GcStandardizedField::JvmIdentity
                | GcStandardizedField::SourceIdentity
                | GcStandardizedField::EventTimestamp
                | GcStandardizedField::EventType
                | GcStandardizedField::QualityMetadata
        )
    }
}

/// 去重来源区分（JPA-04-006 §5.4 四类）。
///
/// §5.4 末段是硬约束：「不能仅根据时间接近和 GC 名称相同就删除事件」
/// ——见 [`DuplicateOrigin::time_and_name_only_suffices`]（恒 false）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DuplicateOrigin {
    /// 同一来源的重复记录（可去重，但必须保留原始记录）
    SameSourceRepeat,
    /// 不同来源观测到同一活动（必须生成统一活动关联记录并保留全部来源）
    CrossSourceSameActivity,
    /// 同一周期内的不同阶段（**不是重复**，误删会丢掉阶段结构）
    SameCycleDifferentPhase,
    /// 不同 JVM 实例中的相似事件（**不是重复**，ADR-002 D5 同源问题）
    DifferentJvmSimilarEvent,
    /// 未判定
    #[default]
    #[serde(other)]
    Unknown,
}

impl DuplicateOrigin {
    /// §5.4 四类 + 未判定（共五值）。
    pub const ALL: [DuplicateOrigin; 5] = [
        DuplicateOrigin::SameSourceRepeat,
        DuplicateOrigin::CrossSourceSameActivity,
        DuplicateOrigin::SameCycleDifferentPhase,
        DuplicateOrigin::DifferentJvmSimilarEvent,
        DuplicateOrigin::Unknown,
    ];

    /// 该情形是否**不构成重复**（后两类是不同事实，删除即失真）。
    #[must_use]
    pub const fn is_not_a_duplicate(self) -> bool {
        matches!(
            self,
            DuplicateOrigin::SameCycleDifferentPhase | DuplicateOrigin::DifferentJvmSimilarEvent
        )
    }

    /// 合并时是否必须保留全部原始来源（§5.4 末段只对跨来源合并提出该要求，
    /// 但同源重复同样要求可回溯，故除未判定外全部为 true）。
    #[must_use]
    pub const fn must_preserve_sources(self) -> bool {
        !matches!(self, DuplicateOrigin::Unknown)
    }

    /// 仅凭时间接近 + 名称相同是否足以判定重复？**永远 false**（§5.4）。
    #[must_use]
    pub const fn time_and_name_only_suffices() -> bool {
        false
    }
}

/// 原始数据保留（JPA-04-006 §5.3 八项）。
///
/// §5.3 首句是原则：「标准化不能替代原始数据」。八项里
/// 「数据缺失状态」用 [`GcStandardizedField`] 表达（见该类型文档）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GcRawPreservation {
    /// 原始日志记录（§5.3 第 1 项；GC Log 原文行，脱敏与截断属存储层）
    pub raw_record: Option<String>,
    /// JFR 原始事件引用（§5.3 第 2 项）
    pub raw_event_ref: Option<String>,
    /// 解析器版本（§5.3 第 3 项）
    pub parser_version: Option<VersionInfo>,
    /// 原始时间戳（§5.3 第 4 项）
    pub raw_timestamp: Option<Timestamp>,
    /// 标准化时间戳（§5.3 第 5 项）
    pub standardized_timestamp: Option<Timestamp>,
    /// 字段映射规则（§5.3 第 6 项；规则标识或原文）
    pub mapping_rule: Option<String>,
    /// 解析警告（§5.3 第 7 项；可多条）
    pub parse_warnings: Vec<String>,
    /// 数据缺失状态（§5.3 第 8 项，取值为 §5.2 的字段清单）
    pub missing_fields: Vec<GcStandardizedField>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl GcRawPreservation {
    /// 新建保留记录：八项全部从「未保留」出发，不做任何假设。
    #[must_use]
    pub fn empty() -> Self {
        Self {
            raw_record: None,
            raw_event_ref: None,
            parser_version: None,
            raw_timestamp: None,
            standardized_timestamp: None,
            mapping_rule: None,
            parse_warnings: Vec::new(),
            missing_fields: Vec::new(),
            schema_version: schema_version(),
        }
    }

    /// 是否保留了可回溯的原始载体（原始记录或原始事件引用，二者至少其一）。
    #[must_use]
    pub fn has_raw_carrier(&self) -> bool {
        self.raw_record.is_some() || self.raw_event_ref.is_some()
    }

    /// 双时间戳是否都保留（§5.3 要求原始与标准化**分别**保留，缺一即无法核对换算）。
    #[must_use]
    pub fn both_timestamps_preserved(&self) -> bool {
        self.raw_timestamp.is_some() && self.standardized_timestamp.is_some()
    }

    /// 缺失状态是否已声明（空表＝没检查过，不等于「什么都不缺」）。
    #[must_use]
    pub fn missing_state_recorded(&self) -> bool {
        !self.missing_fields.is_empty()
    }
}

/// GC 原因分类（JPA-02-005 §8.1 十一类）。
///
/// §8.1 末段：「实际原因名称由 JVM 和收集器决定」——所以标准化值必须与
/// 原文一起保留（[`GcCauseInfo::raw_cause`]）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GcCause {
    /// 分配失败
    AllocationFailure,
    /// 分配压力
    AllocationPressure,
    /// 堆占用阈值
    HeapOccupancyThreshold,
    /// 元数据阈值
    MetadataThreshold,
    /// 系统请求
    SystemRequest,
    /// 显式 `System.gc()` 一类请求
    ExplicitGcRequest,
    /// 周期性回收
    PeriodicGc,
    /// 并发周期触发
    ConcurrentCycleTrigger,
    /// 大对象分配
    HumongousAllocation,
    /// 收集器内部策略
    InternalPolicy,
    /// 未知原因（§8.1 `UNKNOWN_CAUSE`，逐字沿用）
    #[default]
    #[serde(other)]
    UnknownCause,
}

impl GcCause {
    /// §8.1 十一类全集。
    pub const ALL: [GcCause; 11] = [
        GcCause::AllocationFailure,
        GcCause::AllocationPressure,
        GcCause::HeapOccupancyThreshold,
        GcCause::MetadataThreshold,
        GcCause::SystemRequest,
        GcCause::ExplicitGcRequest,
        GcCause::PeriodicGc,
        GcCause::ConcurrentCycleTrigger,
        GcCause::HumongousAllocation,
        GcCause::InternalPolicy,
        GcCause::UnknownCause,
    ];

    /// 「未知原因」能否由周期类型反推？**永远 false**（§8.3 末段：
    /// 不能仅根据 Full GC 类型反向推断其一定由内存分配失败触发）。
    #[must_use]
    pub const fn may_be_back_filled_from_cycle_type() -> bool {
        false
    }
}

/// 触发机制（JPA-02-005 §8.2 四分离中的 Trigger 维度）。
///
/// §8.2 的四个维度（Trigger / Cause / Requester / Operation）必须分开记录，
/// 例：`System.gc()` 是 Requester，实际执行的 Operation 可能是 Young 也可能是 Full。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GcTrigger {
    /// 由分配路径触发
    Allocation,
    /// 由阈值/水位触发
    OccupancyThreshold,
    /// 由外部请求触发
    ExternalRequest,
    /// 由定时/周期性策略触发
    Scheduled,
    /// 由收集器内部策略触发
    CollectorPolicy,
    /// 未识别
    #[default]
    #[serde(other)]
    Unknown,
}

impl GcTrigger {
    /// §8.2 Trigger 维度取值全集（六值）。
    pub const ALL: [GcTrigger; 6] = [
        GcTrigger::Allocation,
        GcTrigger::OccupancyThreshold,
        GcTrigger::ExternalRequest,
        GcTrigger::Scheduled,
        GcTrigger::CollectorPolicy,
        GcTrigger::Unknown,
    ];
}

/// 请求发起者（§8.2 的 Requester 维度）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GcRequester {
    /// 应用程序代码（`System.gc()`）
    Application,
    /// 管理工具（JMX/命令行）
    ManagementTool,
    /// JVM 自身
    Vm,
    /// 其它已识别的请求来源（不是「不知道」，见 [`GcRequester::Unknown`]）
    Other,
    /// 无请求方（绝大多数自动回收）
    #[default]
    None,
    /// 请求方无法归类（新来源写入的未知标签落这里，而不是被记成「无请求方」）
    #[serde(other)]
    Unknown,
}

impl GcRequester {
    /// §8.2 Requester 维度取值全集（四分离下的五种归属 + 未能归类，共六值）。
    pub const ALL: [GcRequester; 6] = [
        GcRequester::Application,
        GcRequester::ManagementTool,
        GcRequester::Vm,
        GcRequester::Other,
        GcRequester::None,
        GcRequester::Unknown,
    ];
}

/// GC Cause 记录（JPA-02-005 §8.2 四分离 + §8.3 Cause Evidence 六项）。
///
/// §8.3 六项：原始 Cause 文本、标准化 Cause、来源事件、解析器版本、可信度、
/// 是否为推断值。其中「是否为推断值」与 §6.4「INFERRED 不得与来源原生 ID 等同」
/// 是同一纪律，故 [`GcCauseInfo::is_inferred`] 为 true 时**必须**保留原文。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GcCauseInfo {
    /// 标准化 Cause（§8.3 第 2 项）
    pub cause: GcCause,
    /// 原始 Cause 文本（§8.3 第 1 项；未知原因的落点）
    pub raw_cause: Option<String>,
    /// 来源事件（§8.3 第 3 项）
    pub source_event: Option<EventId>,
    /// 解析器版本（§8.3 第 4 项）
    pub parser_version: Option<VersionInfo>,
    /// 可信度（§8.3 第 5 项；用质量态而不是数值，避免领域层出现阈值）
    pub confidence: QualityState,
    /// 是否为推断值（§8.3 第 6 项）
    pub is_inferred: bool,
    /// 触发机制（§8.2 Trigger）
    pub trigger: GcTrigger,
    /// 请求发起者（§8.2 Requester）
    pub requester: GcRequester,
    /// 最终执行的回收操作（§8.2 Operation）
    pub operation: Option<GcCycleType>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl GcCauseInfo {
    /// 新建 Cause 记录：标准化值必填，文本从「未保留」出发。
    #[must_use]
    pub fn new(cause: GcCause) -> Self {
        Self {
            cause,
            raw_cause: None,
            source_event: None,
            parser_version: None,
            confidence: QualityState::Unknown,
            is_inferred: false,
            trigger: GcTrigger::Unknown,
            requester: GcRequester::None,
            operation: None,
            schema_version: schema_version(),
        }
    }

    /// §8.3 证据是否齐备（原文 + 标准化 + 来源 + 版本 + 可信度五项都登记）。
    #[must_use]
    pub fn evidence_is_complete(&self) -> bool {
        self.raw_cause.is_some()
            && self.source_event.is_some()
            && self.parser_version.is_some()
            && self.confidence != QualityState::Unknown
    }

    /// 推断值必须可回溯到原文（§8.2/§8.3：推断不能冒充来源事实）。
    #[must_use]
    pub fn inferred_is_disclosed(&self) -> bool {
        !self.is_inferred || self.raw_cause.is_some()
    }

    /// Cause 与最终操作是否互相矛盾（`ExplicitGcRequest` 却声称必然执行了 Full GC
    /// 一类反例由调用方给出 `operation`；本函数只拦「有请求方但没记录操作」）。
    #[must_use]
    pub fn request_has_resolved_operation(&self) -> bool {
        !matches!(
            self.requester,
            GcRequester::Application | GcRequester::ManagementTool
        ) || self.operation.is_some()
    }
}

/// 事件去重判定记录（JPA-04-006 §5.4）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GcDedupDecision {
    /// 保留下来的事件
    pub kept: EventId,
    /// 被判定为重复/同源观测的事件
    pub dropped: EventId,
    /// 重复来源（§5.4 四类）
    pub origin: DuplicateOrigin,
    /// 判定依据（原文说明；**不得**只写「时间接近 + 名称相同」）
    pub basis: String,
    /// 全部原始来源（§5.4 末段要求跨来源合并保留）
    pub sources: Vec<DataSourceId>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl GcDedupDecision {
    /// 新建去重记录。
    #[must_use]
    pub fn new(
        kept: EventId,
        dropped: EventId,
        origin: DuplicateOrigin,
        basis: impl Into<String>,
    ) -> Self {
        Self {
            kept,
            dropped,
            origin,
            basis: basis.into(),
            sources: Vec::new(),
            schema_version: schema_version(),
        }
    }

    /// 该判定是否合法（不构成重复的情形不得产出删除记录；来源必须保留）。
    #[must_use]
    pub fn is_sound(&self) -> bool {
        self.kept != self.dropped
            && !self.origin.is_not_a_duplicate()
            && !self.basis.trim().is_empty()
            && (!self.origin.must_preserve_sources() || !self.sources.is_empty())
    }
}

/// GC 事件（JPA-04-006 §4.1 十二属性 + JPA-02-005 §4.2 十一属性）。
///
/// 身份直接用 [`kernel::EventId`]：一条 GC 事件同时是一条
/// `EventCategory::GcEvent` 的统一事件，两者必须可对照（见模块文档）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GcEvent {
    /// 事件标识（§4.1 `event_id` + §4.2 `gc_event_id`；与统一事件共用）
    pub id: EventId,
    /// JVM 实例（§4.1 `jvm_instance_id` + §4.2 `runtime_id`）
    pub jvm_instance_id: JvmInstanceId,
    /// 数据来源（§4.1 `source_id` + §4.2 `source_reference`）
    pub source_id: DataSourceId,
    /// 来源侧标识（§4.1 `source_event_id`；GC Log 行号、JFR 事件 ID 等）
    pub source_event_id: Option<String>,
    /// 标准事件分类（§4.1 `event_type` + §5.1）
    pub event_type: GcEventType,
    /// 事件名原文（§4.2 `event_name`；展示与检索用，不作身份）
    pub event_name: Option<String>,
    /// 标准化事件时间（§4.1 `timestamp` + §4.2 `event_timestamp`）
    pub timestamp: Timestamp,
    /// 持续时长（§4.1 `duration` + §4.2 `event_duration`；未知为 `None`，不是 0）
    pub duration: Option<Duration>,
    /// 所属 GC 周期（§4.1 `gc_id` + §4.2 `gc_cycle_reference`）
    pub cycle_id: Option<GcCycleId>,
    /// 所属 GC 阶段（§4.2 `event_phase` + §5.2 GC Phase Identity）
    pub phase_id: Option<GcPhaseId>,
    /// 收集器身份（§4.2 `collector_id`）
    pub collector_id: Option<GcCollectorId>,
    /// 收集器名原文（§4.1 `collector`；原文照录，归一化属 `analysis-gc` 分臂口径）
    pub collector: Option<String>,
    /// 触发原因（§4.1 `cause` + §4.2/§8）
    pub cause: Option<GcCauseInfo>,
    /// 堆状态观测点（§5.2 Heap State；只有 Heap Before/After 类事件携带）
    pub heap_state: Option<HeapState>,
    /// 暂停信息（§5.2 Pause Information）
    pub pause: Option<GcPause>,
    /// 并发信息（§5.2 Concurrency Information）
    pub concurrency: Option<GcConcurrencyInfo>,
    /// 原始数据位置（§4.1 `raw_reference`）
    pub raw_reference: Option<String>,
    /// 数据质量（§4.1 `quality` + §4.2 `quality`）
    pub quality: QualityState,
    /// 原始数据保留（§5.3 八项）
    pub preservation: GcRawPreservation,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl GcEvent {
    /// 新建事件：身份、JVM 实例、来源、类型、时间五项必填（§5.2 的必需字段）。
    #[must_use]
    pub fn new(
        id: EventId,
        jvm_instance_id: JvmInstanceId,
        source_id: DataSourceId,
        event_type: GcEventType,
        timestamp: Timestamp,
    ) -> Self {
        Self {
            id,
            jvm_instance_id,
            source_id,
            source_event_id: None,
            event_type,
            event_name: None,
            timestamp,
            duration: None,
            cycle_id: None,
            phase_id: None,
            collector_id: None,
            collector: None,
            cause: None,
            heap_state: None,
            pause: None,
            concurrency: None,
            raw_reference: None,
            quality: QualityState::Unknown,
            preservation: GcRawPreservation::empty(),
            schema_version: schema_version(),
        }
    }

    /// §5.2 缺失的标准化字段（十四项逐一核对）。
    ///
    /// 返回的清单可直接作为 §5.3 第 8 项「数据缺失状态」的输入，因此调用方
    /// 不需要自己维护第二份词汇表。
    #[must_use]
    pub fn missing_standardized_fields(&self) -> Vec<GcStandardizedField> {
        let mut missing = Vec::new();
        let mut probe = |field: GcStandardizedField, present: bool| {
            if !present {
                missing.push(field);
            }
        };
        probe(GcStandardizedField::EventIdentity, true);
        probe(GcStandardizedField::JvmIdentity, true);
        probe(GcStandardizedField::SourceIdentity, true);
        probe(GcStandardizedField::EventTimestamp, true);
        probe(GcStandardizedField::EventDuration, self.duration.is_some());
        probe(
            GcStandardizedField::EventType,
            !matches!(self.event_type, GcEventType::Unknown),
        );
        probe(
            GcStandardizedField::CollectorType,
            self.collector_id.is_some() || self.collector.is_some(),
        );
        probe(
            GcStandardizedField::GcCycleIdentity,
            self.cycle_id.is_some(),
        );
        probe(
            GcStandardizedField::GcPhaseIdentity,
            self.phase_id.is_some(),
        );
        probe(GcStandardizedField::GcCause, self.cause.is_some());
        probe(GcStandardizedField::HeapState, self.heap_state.is_some());
        probe(GcStandardizedField::PauseInformation, self.pause.is_some());
        probe(
            GcStandardizedField::ConcurrencyInformation,
            self.concurrency.is_some(),
        );
        probe(
            GcStandardizedField::QualityMetadata,
            self.quality != QualityState::Unknown,
        );
        missing
    }

    /// 必需字段是否齐备（§5.2 + 本层 `is_mandatory` 口径）。
    #[must_use]
    pub fn mandatory_fields_present(&self) -> bool {
        self.missing_standardized_fields()
            .into_iter()
            .all(|field| !field.is_mandatory())
    }

    /// 质量元数据是否已声明（未知质量的事件不得进入指标计算）。
    #[must_use]
    pub fn quality_declared(&self) -> bool {
        self.quality != QualityState::Unknown
    }

    /// §5.2 Event Timestamp 是否**可用**于排序与时长计算。
    ///
    /// 类型上 `timestamp` 必填，但「填了」不等于「能用」：未归一化的时间戳
    /// （单调时钟裸 tick）不能参与跨事件求差，因此这里给出真实判据而不是恒真占位。
    #[must_use]
    pub fn timestamp_is_usable(&self) -> bool {
        self.timestamp.is_normalized()
    }
}

/// 并发信息（JPA-04-006 §5.2 Concurrency Information + JPA-02-005 §5.5 四项分别记录）。
///
/// §5.5 末段是硬约束：「Concurrent GC 不代表整个回收周期没有 Stop-The-World 阶段」，
/// 因此本结构同时携带并发量与暂停量，二者不得互相替代。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GcConcurrencyInfo {
    /// 是否存在并发阶段（§5.5）
    pub has_concurrent_phase: bool,
    /// 并发阶段总时长（§5.5 Concurrent Phase Duration）
    pub concurrent_duration: Option<Duration>,
    /// 并发阶段 GC CPU 时间（§5.5 Concurrent CPU Time）
    pub concurrent_cpu_time: Option<Duration>,
    /// 该周期内记录的暂停总量（§5.5 GC Pause Duration）
    pub pause_duration: Option<Duration>,
    /// 应用线程是否在该区间运行（§5.5 Application Thread Activity）
    pub application_active: Option<bool>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl GcConcurrencyInfo {
    /// 新建并发信息。
    #[must_use]
    pub fn new(has_concurrent_phase: bool) -> Self {
        Self {
            has_concurrent_phase,
            concurrent_duration: None,
            concurrent_cpu_time: None,
            pause_duration: None,
            application_active: None,
            schema_version: schema_version(),
        }
    }

    /// §7.3 末段：Concurrent Work Duration ≠ GC CPU Time（并行时 CPU 总和可能更大）。
    ///
    /// 本函数只在两者都记录时判定，返回 false 表示「CPU 时间小于墙上时长」这一
    /// 不可能成立的事实，说明来源口径被混用。
    #[must_use]
    pub fn cpu_time_not_less_than_wall(&self) -> bool {
        match (self.concurrent_cpu_time, self.concurrent_duration) {
            (Some(cpu), Some(wall)) => cpu >= wall,
            _ => true,
        }
    }

    /// 并发时长能否直接当作应用性能损失？**永远 false**（§7.4 末段）。
    #[must_use]
    pub const fn concurrent_duration_is_application_loss() -> bool {
        false
    }
}

// ================================================================================
// §6 GC Cycle（JPA-02-005 §4.3 + JPA-04-006 §4.2/§6）
// ================================================================================

/// 周期状态（JPA-04-006 §6.3 状态机五值）。
///
/// §6.3 的状态图里没有「PARTIAL 可回到 RUNNING」的边，因此
/// [`GcCycleStatus::is_terminal`] 是重建流程的收口判据。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GcCycleStatus {
    /// 发现周期线索，尚未确认开始
    Detected,
    /// 周期已开始，尚未结束
    Running,
    /// 有足够数据确认周期完成
    Completed,
    /// 数据不完整，但可保留部分结果
    #[default]
    Partial,
    /// 解析或重建失败
    Failed,
}

impl GcCycleStatus {
    /// §6.3 五值全集。
    pub const ALL: [GcCycleStatus; 5] = [
        GcCycleStatus::Detected,
        GcCycleStatus::Running,
        GcCycleStatus::Completed,
        GcCycleStatus::Partial,
        GcCycleStatus::Failed,
    ];

    /// 是否为终态。
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            GcCycleStatus::Completed | GcCycleStatus::Partial | GcCycleStatus::Failed
        )
    }

    /// 是否可对外给出周期级指标（只有 COMPLETED 是；PARTIAL 只能出局部结果）。
    #[must_use]
    pub const fn supports_cycle_metrics(self) -> bool {
        matches!(self, GcCycleStatus::Completed)
    }
}

/// 周期关联依据（JPA-04-006 §6.4 优先级五级，1 最高）。
///
/// §6.4 末段：「通过时间邻近推断的关联必须标记为 INFERRED，
/// 不得与来源原生 ID 等同」——由 [`CycleLinkBasis::is_inferred`] 承载。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CycleLinkBasis {
    /// 来源原生 GC ID（优先级 1）
    NativeGcId,
    /// JFR Event Identity 与关联字段（优先级 2）
    JfrEventIdentity,
    /// 明确的开始/结束记录关系（优先级 3）
    StartEndPair,
    /// 收集器特定关联规则（优先级 4）
    CollectorSpecificRule,
    /// 时间与事件顺序辅助推断（优先级 5，即 INFERRED）
    #[default]
    TimeOrderInference,
}

impl CycleLinkBasis {
    /// §6.4 五级全集。
    pub const ALL: [CycleLinkBasis; 5] = [
        CycleLinkBasis::NativeGcId,
        CycleLinkBasis::JfrEventIdentity,
        CycleLinkBasis::StartEndPair,
        CycleLinkBasis::CollectorSpecificRule,
        CycleLinkBasis::TimeOrderInference,
    ];

    /// 规范给出的优先级序号（1 最高）。
    #[must_use]
    pub const fn priority(self) -> u8 {
        match self {
            CycleLinkBasis::NativeGcId => 1,
            CycleLinkBasis::JfrEventIdentity => 2,
            CycleLinkBasis::StartEndPair => 3,
            CycleLinkBasis::CollectorSpecificRule => 4,
            CycleLinkBasis::TimeOrderInference => 5,
        }
    }

    /// 是否为推断关联（须显式标记 INFERRED）。
    #[must_use]
    pub const fn is_inferred(self) -> bool {
        matches!(self, CycleLinkBasis::TimeOrderInference)
    }

    /// 能否与来源原生 ID 等同？**永远 false 之外的答案只有 NativeGcId**。
    #[must_use]
    pub const fn is_authoritative(self) -> bool {
        matches!(self, CycleLinkBasis::NativeGcId)
    }
}

/// GC 周期（JPA-02-005 §4.3 十一属性 + JPA-04-006 §4.2 十一属性）。
///
/// §4.3 末段与 §6.5 共同决定了两条纪律：
/// 1. 并发收集器的 `total_duration` 包含应用线程仍在运行的时间，**不等于**停顿
///    （→ [`GcCycle::pause_is_not_wall_duration`]）；
/// 2. 一个周期的阶段可重叠、可有多个暂停区间，**不得**强行串成无重叠时间线
///    （→ [`GcCycle::may_be_serialized_into_single_timeline`] 恒 false）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GcCycle {
    /// 周期身份（§4.3 `cycle_id`）
    pub id: GcCycleId,
    /// JVM 实例（§4.3 `runtime_id`）
    pub jvm_instance_id: JvmInstanceId,
    /// 收集器身份（§4.3 `collector_id`）
    pub collector_id: Option<GcCollectorId>,
    /// 收集器原文（§4.2 `collector`）
    pub collector: Option<String>,
    /// 周期类型（§4.2 `cycle_type` + §6.2）
    pub cycle_type: GcCycleType,
    /// 触发原因（§4.3 `trigger_cause` + §4.2 `gc_cause`）
    pub cause: Option<GcCauseInfo>,
    /// 开始时间（§4.3 `start_time`）
    pub start_time: Option<Timestamp>,
    /// 结束时间（§4.3 `end_time`）
    pub end_time: Option<Timestamp>,
    /// 周期总耗时／墙钟耗时（§4.3 `total_duration` + §4.2 `wall_duration`）
    pub wall_duration: Option<Duration>,
    /// 暂停时间汇总（§4.3 `pause_duration` + §4.2 `pause_duration`）
    pub pause_duration: Option<Duration>,
    /// GC CPU 时间（§4.2 `gc_cpu_time`；与墙钟耗时不同维度，不得互相替代）
    pub gc_cpu_time: Option<Duration>,
    /// 完成状态（§4.3 `cycle_status` + §4.2 `completion_status`）
    pub status: GcCycleStatus,
    /// 关联依据（§6.4；默认最弱，必须显式升级）
    pub link_basis: CycleLinkBasis,
    /// 来源原生 GC ID（§6.4 优先级 1 的证据；缺失时 `link_basis` 不能是本 ID 级别）
    pub native_gc_id: Option<u64>,
    /// 数据来源（§4.3 `source`）
    pub source: Option<DataSourceId>,
    /// 归属事件集合（§6.1「从事件流中重建完整或部分 GC Cycle」）
    pub event_ids: Vec<EventId>,
    /// 暂停区间数量（§6.1「一个或多个暂停」；0 是合法值，见 §6.5/§4.4）
    pub pause_count: u32,
    /// 是否存在与其它周期/应用活动重叠的区间（§6.5 周期区间重叠）
    pub has_overlap: bool,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl GcCycle {
    /// 新建周期：身份、JVM 实例必填；类型未知时必须显式写 [`GcCycleType::Unknown`]。
    #[must_use]
    pub fn new(id: GcCycleId, jvm_instance_id: JvmInstanceId) -> Self {
        Self {
            id,
            jvm_instance_id,
            collector_id: None,
            collector: None,
            cycle_type: GcCycleType::Unknown,
            cause: None,
            start_time: None,
            end_time: None,
            wall_duration: None,
            pause_duration: None,
            gc_cpu_time: None,
            status: GcCycleStatus::Detected,
            link_basis: CycleLinkBasis::TimeOrderInference,
            native_gc_id: None,
            source: None,
            event_ids: Vec::new(),
            pause_count: 0,
            has_overlap: false,
            schema_version: schema_version(),
        }
    }

    /// 起止时间是否构成有效区间（两端已知且顺序正确）。
    #[must_use]
    pub fn interval(&self) -> Option<(Timestamp, Timestamp)> {
        match (self.start_time.as_ref(), self.end_time.as_ref()) {
            (Some(start), Some(end)) if not_after(start, end) => Some((start.clone(), end.clone())),
            _ => None,
        }
    }

    /// 时间记录自洽性：只校「已知量之间是否互相打脸」，不在本层做推断。
    ///
    /// 起止都在场但顺序错误是硬违例；有起止无时长属可接受（未计算），
    /// 有时长无起止也属可接受（来源只给了时长）。
    #[must_use]
    pub fn timing_is_consistent(&self) -> bool {
        if self.start_time.is_some() && self.end_time.is_some() && self.interval().is_none() {
            return false;
        }
        match (self.wall_duration, self.interval()) {
            (Some(wall), Some((start, end))) => elapsed(&start, &end) == Some(wall),
            _ => true,
        }
    }

    /// §4.3 末段：周期墙钟耗时可否读作应用停顿时间？**只有无并发阶段时才可能**，
    /// 而本层不判定并发与否（那是阶段事实），因此恒返回 false 并保留入口。
    #[must_use]
    pub fn pause_is_not_wall_duration(&self) -> bool {
        match (self.pause_duration, self.wall_duration) {
            (Some(pause), Some(wall)) => {
                pause != wall || !self.cycle_type.implies_concurrent_work()
            }
            _ => true,
        }
    }

    /// 能否把所有阶段串成无重叠时间线？**永远 false**（§6.5 末段）。
    #[must_use]
    pub const fn may_be_serialized_into_single_timeline(&self) -> bool {
        false
    }

    /// 能否由总耗时推算暂停总耗时？**永远 false**（02-005 §6.5 末段：
    /// 「当采集数据不完整时，不能根据 Cycle 总耗时推算 Pause 总耗时」）。
    #[must_use]
    pub const fn may_infer_pause_from_wall_duration(&self) -> bool {
        false
    }

    /// 关联依据是否与证据相符（声称来源原生 ID 却无该 ID 即为违例）。
    #[must_use]
    pub fn link_basis_is_honest(&self) -> bool {
        !matches!(self.link_basis, CycleLinkBasis::NativeGcId) || self.native_gc_id.is_some()
    }

    /// 是否可对外作为「完整周期」（状态终态 + 关联非推断 + 时间齐备）。
    #[must_use]
    pub fn is_complete_cycle(&self) -> bool {
        self.status.supports_cycle_metrics()
            && !self.link_basis.is_inferred()
            && self.interval().is_some()
    }

    /// 是否需要输出 PARTIAL 偏差说明（§6.3）。
    #[must_use]
    pub fn requires_deviation_disclosure(&self) -> bool {
        !self.status.supports_cycle_metrics()
            || self.link_basis.is_inferred()
            || self.interval().is_none()
    }
}

// ================================================================================
// §7 GC Phase（JPA-02-005 §4.5/§7.1 + JPA-04-006 §4.3/§7.1~§7.3）
// ================================================================================

/// 通用阶段类别（JPA-04-006 §7.1 十三类）。
///
/// §7.1 末段：「通用类别只是标准化分类，不能取代各 GC 算法的真实阶段名称」
/// ——因此 [`GcPhase::source_phase_name`] 是必须保留的原文（JPA-02-005 §4.5 同名属性）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GcPhaseType {
    /// 初始标记
    InitialMark,
    /// Root 扫描
    RootScan,
    /// 并发标记
    ConcurrentMark,
    /// 重新标记
    Remark,
    /// 清理
    Cleanup,
    /// 疏散复制
    Evacuation,
    /// 引用更新
    UpdateReferences,
    /// 清扫
    Sweep,
    /// 压缩整理
    Compaction,
    /// 引用处理
    ReferenceProcessing,
    /// 类卸载
    ClassUnloading,
    /// Finalization 相关处理
    Finalization,
    /// 未知阶段
    #[default]
    #[serde(other)]
    Unknown,
}

impl GcPhaseType {
    /// §7.1 十三类全集。
    pub const ALL: [GcPhaseType; 13] = [
        GcPhaseType::InitialMark,
        GcPhaseType::RootScan,
        GcPhaseType::ConcurrentMark,
        GcPhaseType::Remark,
        GcPhaseType::Cleanup,
        GcPhaseType::Evacuation,
        GcPhaseType::UpdateReferences,
        GcPhaseType::Sweep,
        GcPhaseType::Compaction,
        GcPhaseType::ReferenceProcessing,
        GcPhaseType::ClassUnloading,
        GcPhaseType::Finalization,
        GcPhaseType::Unknown,
    ];

    /// 该类别是否**可能**与应用线程并发执行（§7.2 的常识性提示，非判定）。
    ///
    /// 阶段是否真的并发必须由执行模式字段给出，本函数只为报告分组服务。
    #[must_use]
    pub const fn may_run_concurrently(self) -> bool {
        matches!(
            self,
            GcPhaseType::ConcurrentMark | GcPhaseType::Sweep | GcPhaseType::ReferenceProcessing
        )
    }
}

/// 阶段执行模式（JPA-02-005 §7.1 五值，来源侧标签口径）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GcExecutionMode {
    /// 应用线程被暂停
    StopTheWorld,
    /// 与应用线程并发
    Concurrent,
    /// 串行后台执行
    SerialBackground,
    /// 并行后台执行
    ParallelBackground,
    /// 未识别
    #[default]
    #[serde(other)]
    Unknown,
}

impl GcExecutionMode {
    /// §7.1 五值全集。
    pub const ALL: [GcExecutionMode; 5] = [
        GcExecutionMode::StopTheWorld,
        GcExecutionMode::Concurrent,
        GcExecutionMode::SerialBackground,
        GcExecutionMode::ParallelBackground,
        GcExecutionMode::Unknown,
    ];

    /// 投影为 JPA-04-006 §7.2 的并行度维度。
    #[must_use]
    pub const fn parallelism(self) -> GcParallelism {
        match self {
            GcExecutionMode::SerialBackground => GcParallelism::Serial,
            GcExecutionMode::ParallelBackground | GcExecutionMode::Concurrent => {
                GcParallelism::Parallel
            }
            // STW 阶段的并行度是独立事实（§7.2：STW 与 PARALLEL 是两个轴），
            // 来源只给执行模式时无法得知，只能落 Unknown。
            GcExecutionMode::StopTheWorld | GcExecutionMode::Unknown => GcParallelism::Unknown,
        }
    }

    /// 投影为 JPA-04-006 §7.2 的应用并发性维度。
    #[must_use]
    pub const fn concurrency(self) -> GcApplicationConcurrency {
        match self {
            GcExecutionMode::StopTheWorld => GcApplicationConcurrency::StopTheWorld,
            GcExecutionMode::Concurrent
            | GcExecutionMode::SerialBackground
            | GcExecutionMode::ParallelBackground => GcApplicationConcurrency::Concurrent,
            GcExecutionMode::Unknown => GcApplicationConcurrency::Unknown,
        }
    }
}

/// 阶段并行度（JPA-04-006 §7.2 `execution_parallelism` 三值）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GcParallelism {
    /// 单个工作线程
    Serial,
    /// 多个工作线程
    Parallel,
    /// 未识别
    #[default]
    #[serde(other)]
    Unknown,
}

impl GcParallelism {
    /// §7.2 三值全集。
    pub const ALL: [GcParallelism; 3] = [
        GcParallelism::Serial,
        GcParallelism::Parallel,
        GcParallelism::Unknown,
    ];
}

/// 应用并发性（JPA-04-006 §7.2 `application_concurrency` 三值）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GcApplicationConcurrency {
    /// 与应用线程互斥（STW）
    StopTheWorld,
    /// 与应用线程并发
    Concurrent,
    /// 未识别
    #[default]
    #[serde(other)]
    Unknown,
}

impl GcApplicationConcurrency {
    /// §7.2 三值全集。
    pub const ALL: [GcApplicationConcurrency; 3] = [
        GcApplicationConcurrency::StopTheWorld,
        GcApplicationConcurrency::Concurrent,
        GcApplicationConcurrency::Unknown,
    ];

    /// 该阶段是否构成 STW 停顿来源。
    #[must_use]
    pub const fn stops_application(self) -> bool {
        matches!(self, GcApplicationConcurrency::StopTheWorld)
    }
}

/// GC 阶段（JPA-02-005 §4.5 十属性 + JPA-04-006 §4.3 十一属性）。
///
/// §4.5 末段「阶段允许嵌套」由 [`GcPhase::parent_phase_id`] 表达（可空且可成链），
/// 但嵌套关系必须无环——由 [`GcPhase::is_self_parent`] 拦下最直接的一种违例。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GcPhase {
    /// 阶段身份（§4.3 `phase_id`）
    pub id: GcPhaseId,
    /// 所属周期（§4.3 `cycle_id`；并发阶段可能归属不明，故可空）
    pub cycle_id: Option<GcCycleId>,
    /// 标准化阶段名（§4.3 `phase_name`）
    pub name: Option<String>,
    /// 真实阶段名原文（JPA-02-005 §4.5 `source_phase_name`）
    pub source_phase_name: Option<String>,
    /// 通用类别（§4.3 `phase_type`）
    pub phase_type: GcPhaseType,
    /// 开始时间（§4.3 `start_time`）
    pub start_time: Option<Timestamp>,
    /// 结束时间（§4.3 `end_time`）
    pub end_time: Option<Timestamp>,
    /// 时长（§4.3 `duration`）
    pub duration: Option<Duration>,
    /// 执行模式（§4.3 `execution_mode`，来源侧口径）
    pub execution_mode: GcExecutionMode,
    /// 并行度（04-006 §7.2 正交字段）
    pub parallelism: GcParallelism,
    /// 应用并发性（04-006 §7.2 正交字段）
    pub application_concurrency: GcApplicationConcurrency,
    /// 暂停类型（§4.3 `pause_type`；非 STW 阶段为 `None`，不是 `Unknown`）
    pub pause_type: Option<GcPauseType>,
    /// 父阶段（§4.3 `parent_phase_id` + §4.5 `parent_phase`）
    pub parent_phase_id: Option<GcPhaseId>,
    /// 贡献该阶段来源事件（§4.3 `source_event_ids`）
    pub source_event_ids: Vec<EventId>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl GcPhase {
    /// 新建阶段：身份 + 通用类别 + 三个执行维度必填（§7.2「每个 Phase 必须标记」）。
    #[must_use]
    pub fn new(
        id: GcPhaseId,
        phase_type: GcPhaseType,
        execution_mode: GcExecutionMode,
        parallelism: GcParallelism,
        application_concurrency: GcApplicationConcurrency,
    ) -> Self {
        Self {
            id,
            cycle_id: None,
            name: None,
            source_phase_name: None,
            phase_type,
            start_time: None,
            end_time: None,
            duration: None,
            execution_mode,
            parallelism,
            application_concurrency,
            pause_type: None,
            parent_phase_id: None,
            source_event_ids: Vec::new(),
            schema_version: schema_version(),
        }
    }

    /// §7.3 时长是否可由起止时间得出（两者都缺时**不得**推断，见 §7.3 末段）。
    #[must_use]
    pub fn duration_is_observed(&self) -> bool {
        self.duration.is_some()
    }

    /// 时间自洽性：给出了起止就必须顺序正确；有起止无时长属可接受（未算），
    /// 有时长无起止则必须能回溯到来源事件。
    #[must_use]
    pub fn timing_is_consistent(&self) -> bool {
        if let (Some(start), Some(end)) = (self.start_time.as_ref(), self.end_time.as_ref()) {
            if !not_after(start, end) {
                return false;
            }
        }
        self.duration.is_none()
            || (self.start_time.is_some() && self.end_time.is_some())
            || !self.source_event_ids.is_empty()
    }

    /// §7.3 末段：时间缺失时能否自动补全持续时间？**永远 false**。
    #[must_use]
    pub const fn may_infer_missing_duration(&self) -> bool {
        false
    }

    /// 是否直接挂在自己下面（嵌套环的最小违例，供负例断言）。
    #[must_use]
    pub fn is_self_parent(&self) -> bool {
        self.parent_phase_id == Some(self.id)
    }

    /// §7.2 正交性自检：来源模式与两个独立维度不得互相打脸。
    #[must_use]
    pub fn execution_axes_are_consistent(&self) -> bool {
        self.execution_mode.concurrency() == self.application_concurrency
            && (self.execution_mode.parallelism() == self.parallelism
                || self.parallelism == GcParallelism::Unknown
                || self.execution_mode == GcExecutionMode::StopTheWorld)
    }

    /// STW 阶段必须给出暂停类型；并发阶段不得挂暂停类型。
    #[must_use]
    pub fn pause_type_matches_execution(&self) -> bool {
        match self.application_concurrency {
            GcApplicationConcurrency::StopTheWorld => self.pause_type.is_some(),
            GcApplicationConcurrency::Concurrent => self.pause_type.is_none(),
            GcApplicationConcurrency::Unknown => true,
        }
    }

    /// §7.1 末段 + §4.5：通用类别不得取代真实阶段名，因此原文必须单独在场。
    ///
    /// 只有 [`GcPhase::name`]（标准化名）而原文缺失，说明结论里剩下的只是十三
    /// 个通用桶之一，收集器的真实阶段信息已经丢掉。
    #[must_use]
    pub fn raw_phase_name_is_preserved(&self) -> bool {
        self.source_phase_name.is_some()
    }
}

/// 暂停类型（JPA-02-005 §6.3 七类）。
///
/// §6.3 末段「分类必须允许扩展」由 `#[serde(other)]` 的 `UnknownPause` 兜底落实。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GcPauseType {
    /// 初始标记停顿
    InitialMarkPause,
    /// 重新标记停顿
    RemarkPause,
    /// 疏散复制停顿
    EvacuationPause,
    /// Full GC 停顿
    FullGcPause,
    /// 并发标记最终停顿
    FinalMarkPause,
    /// 已归类但不属于上述任何一类
    OtherGcPause,
    /// 未识别
    #[default]
    #[serde(other)]
    UnknownPause,
}

impl GcPauseType {
    /// §6.3 七类全集。
    pub const ALL: [GcPauseType; 7] = [
        GcPauseType::InitialMarkPause,
        GcPauseType::RemarkPause,
        GcPauseType::EvacuationPause,
        GcPauseType::FullGcPause,
        GcPauseType::FinalMarkPause,
        GcPauseType::OtherGcPause,
        GcPauseType::UnknownPause,
    ];
}

/// 暂停时长记录（JPA-02-005 §6.4 五项必须保留）。
///
/// §6.4 建议内部统一用纳秒：[`kernel::Duration`] 即为纳秒存储，
/// 因此「标准化持续时间」落在 [`PauseDuration::normalized`]，
/// 原始值与原始单位另存以免换算丢精度。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PauseDuration {
    /// 原始持续时间（§6.4 第 1 项；保留原值不做换算，可能是小数毫秒）
    pub raw_value: Option<String>,
    /// 原始时间单位（§6.4 第 2 项）
    pub raw_unit: Option<DurationUnit>,
    /// 标准化持续时间（§6.4 第 3 项，纳秒存储）
    pub normalized: Duration,
    /// 时间精度（§6.4 第 4 项；如来源只给到 ms 则记 1 ms）
    pub precision: Option<Duration>,
    /// 数据来源（§6.4 第 5 项）
    pub source: SourceKind,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl PauseDuration {
    /// 新建时长记录：标准化值与来源必填，原始表示从「未保留」出发。
    #[must_use]
    pub fn new(normalized: Duration, source: SourceKind) -> Self {
        Self {
            raw_value: None,
            raw_unit: None,
            normalized,
            precision: None,
            source,
            schema_version: schema_version(),
        }
    }

    /// 原始表示是否保留（§6.4「必须保留」，缺原始值即为降级）。
    #[must_use]
    pub fn raw_is_preserved(&self) -> bool {
        self.raw_value.is_some() && self.raw_unit.is_some()
    }

    /// 时长是否非负（STW 停顿为负说明时钟或换算有问题，不能当作 0 处理）。
    #[must_use]
    pub const fn is_non_negative(&self) -> bool {
        !self.normalized.is_negative()
    }
}

/// GC 暂停（JPA-02-005 §6.1 十属性 + JPA-04-006 §4.4 八属性）。
///
/// §4.4 末段是结构纪律：「GC Pause 与 GC Phase 不应直接合并，某些 GC Phase
/// 可能是并发阶段，不构成 Stop-The-World Pause」——因此 [`GcPause::phase_ids`]
/// 是**多对多关联表**而不是阶段的一个字段，且并发阶段不得出现在这里。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GcPause {
    /// 暂停身份（§4.4 `pause_id`）
    pub id: GcPauseId,
    /// 所属周期（§4.4 `cycle_id`）
    pub cycle_id: Option<GcCycleId>,
    /// 相关阶段（§4.4 与 Phase 的关联；一个暂停可覆盖多个阶段，如 Remark + Cleanup）
    pub phase_ids: Vec<GcPhaseId>,
    /// 开始时间（§4.4 `start_time`）
    pub start_time: Option<Timestamp>,
    /// 结束时间（§4.4 `end_time`）
    pub end_time: Option<Timestamp>,
    /// 暂停时长（§4.4 `duration` + §6.4 五分项）
    pub duration: Option<PauseDuration>,
    /// 暂停类型（§4.4 `pause_type` + §6.3）
    pub pause_type: GcPauseType,
    /// 影响范围（§4.4 `affected_scope` + §6.1 `affected_runtime`/`affected_thread_scope`）
    pub affected_scope: GcAffectedScope,
    /// 暂停原因（§6.1 `pause_cause`）
    pub cause: Option<GcCauseInfo>,
    /// 可信度（§4.4 `confidence`；用质量态，避免领域层阈值）
    pub confidence: QualityState,
    /// 贡献该暂停的来源事件（§4.4 `source_event_ids`）
    pub source_event_ids: Vec<EventId>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

/// 暂停影响范围（JPA-02-005 §6.2 STW 定义「在指定 JVM 执行范围内」+ §6.1 两项）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GcAffectedScope {
    /// 全部应用线程（典型 STW）
    AllApplicationThreads,
    /// 部分线程或仅特定区域（ZGC/Shenandoah 的读屏障停顿等）
    PartialThreadScope,
    /// 仅 GC 工作线程，不停止应用线程
    GcThreadsOnly,
    /// 未识别
    #[default]
    #[serde(other)]
    Unknown,
}

impl GcAffectedScope {
    /// 取值全集（四值）。
    pub const ALL: [GcAffectedScope; 4] = [
        GcAffectedScope::AllApplicationThreads,
        GcAffectedScope::PartialThreadScope,
        GcAffectedScope::GcThreadsOnly,
        GcAffectedScope::Unknown,
    ];

    /// 是否真的停止应用线程（§6.2：STW 是执行行为，不是所有阶段的通用属性）。
    #[must_use]
    pub const fn stops_application_threads(self) -> bool {
        matches!(
            self,
            GcAffectedScope::AllApplicationThreads | GcAffectedScope::PartialThreadScope
        )
    }
}

impl GcPause {
    /// 新建暂停：身份 + 类型 + 影响范围必填，时长从「未知」出发。
    #[must_use]
    pub fn new(id: GcPauseId, pause_type: GcPauseType, affected_scope: GcAffectedScope) -> Self {
        Self {
            id,
            cycle_id: None,
            phase_ids: Vec::new(),
            start_time: None,
            end_time: None,
            duration: None,
            pause_type,
            affected_scope,
            cause: None,
            confidence: QualityState::Unknown,
            source_event_ids: Vec::new(),
            schema_version: schema_version(),
        }
    }

    /// 暂停区间是否完整（两端已知且顺序正确）。
    #[must_use]
    pub fn interval(&self) -> Option<(Timestamp, Timestamp)> {
        match (self.start_time.as_ref(), self.end_time.as_ref()) {
            (Some(start), Some(end)) if not_after(start, end) => Some((start.clone(), end.clone())),
            _ => None,
        }
    }

    /// 时长与区间是否吻合（两者都在场时必然相等，否则来源口径混用）。
    #[must_use]
    pub fn duration_matches_interval(&self) -> bool {
        match (&self.duration, self.interval()) {
            (Some(pause), Some((start, end))) => elapsed(&start, &end) == Some(pause.normalized),
            _ => true,
        }
    }

    /// §4.4 末段：本暂停能否被合并进阶段（当成阶段的一个属性）？**永远 false**。
    #[must_use]
    pub const fn may_be_merged_with_phase(&self) -> bool {
        false
    }

    /// 是否构成真实的 STW 停顿（§6.2 的「执行行为」判据 + §6.3 类型未识别不算)。
    #[must_use]
    pub fn is_stop_the_world(&self) -> bool {
        self.affected_scope.stops_application_threads()
    }

    /// 影响范围未识别时是否被当作 STW 统计？**永远 false**（保守方向）。
    #[must_use]
    pub const fn unknown_scope_counts_as_stw() -> bool {
        false
    }
}

// ================================================================================
// §4.5 Heap State + §9/§10 回收效果
// ================================================================================

/// 堆状态观测（JPA-04-006 §4.5 十属性）。
///
/// §4.5 末段是硬约束：「不同收集器暴露的内存分区并不完全一致，
/// 不能将不存在的分区补成确定的零值」——因此所有分区用量都是 `Option`，
/// 并由 [`HeapState::observed_partitions`] 给出「实际观测到哪些分区」。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeapState {
    /// 回收前堆使用量（§4.5 `heap_used_before`）
    pub heap_used_before: Option<DataSize>,
    /// 回收后堆使用量（§4.5 `heap_used_after`）
    pub heap_used_after: Option<DataSize>,
    /// 已提交量（§4.5 `heap_committed`）
    pub heap_committed: Option<DataSize>,
    /// 最大容量（§4.5 `heap_max`）
    pub heap_max: Option<DataSize>,
    /// 年轻代用量（§4.5 `young_used`；无分代收集器为 `None`）
    pub young_used: Option<DataSize>,
    /// 老年代用量（§4.5 `old_used`）
    pub old_used: Option<DataSize>,
    /// Survivor 用量（§4.5 `survivor_used`）
    pub survivor_used: Option<DataSize>,
    /// Region 用量（§4.5 `region_used`；G1/ZGC 等区域化堆）
    pub region_used: Option<DataSize>,
    /// 测量时间（§4.5 `measurement_time`）
    pub measurement_time: Option<Timestamp>,
    /// 测量来源（§4.5 `measurement_source`）
    pub measurement_source: Option<SourceKind>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl HeapState {
    /// 新建堆状态：全部字段从「未观测」出发（§4.5 末段禁止补零）。
    #[must_use]
    pub fn empty() -> Self {
        Self {
            heap_used_before: None,
            heap_used_after: None,
            heap_committed: None,
            heap_max: None,
            young_used: None,
            old_used: None,
            survivor_used: None,
            region_used: None,
            measurement_time: None,
            measurement_source: None,
            schema_version: schema_version(),
        }
    }

    /// 实际观测到的分区（供「该收集器没有传统分代」这类披露使用）。
    ///
    /// Survivor 归入年轻代（§9.2 只有代际粒度，没有 survivor 这一档）；
    /// Region 型堆不属于任何传统代，落 `OtherGeneration` 而不是补一个假代。
    #[must_use]
    pub fn observed_partitions(&self) -> Vec<GenerationKind> {
        let mut observed = Vec::new();
        if self.young_used.is_some() || self.survivor_used.is_some() {
            observed.push(GenerationKind::YoungGeneration);
        }
        if self.old_used.is_some() {
            observed.push(GenerationKind::OldGeneration);
        }
        if self.region_used.is_some() {
            observed.push(GenerationKind::OtherGeneration);
        }
        observed
    }

    /// 是否具备回收效果判定的最小观测（前后堆使用量都在场）。
    #[must_use]
    pub fn has_before_after(&self) -> bool {
        self.heap_used_before.is_some() && self.heap_used_after.is_some()
    }

    /// 分区用量不得为不存在的分区补零（自检：出现 0 即视为可疑）。
    ///
    /// 返回 false 不代表数据一定错，而是**必须**由调用方给出说明：
    /// 0 与「未暴露该分区」在本体里是两个事实。
    #[must_use]
    pub fn partition_values_are_non_zero(&self) -> bool {
        [
            self.young_used,
            self.old_used,
            self.survivor_used,
            self.region_used,
        ]
        .into_iter()
        .flatten()
        .all(|used| !used.is_zero())
    }
}

/// 回收字节口径（JPA-02-005 §10.4 末段三分类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ReclaimedBytesBasis {
    /// 观测到的堆使用量差值（§10.4 公式，受五类因素影响）
    #[default]
    ObservedHeapUsageDelta,
    /// 估算的回收字节数
    EstimatedReclaimedBytes,
    /// 收集器自报的回收字节数（唯一可称「精确」的来源，§10.3）
    CollectorReportedReclaimedBytes,
}

impl ReclaimedBytesBasis {
    /// §10.4 三分类全集。
    pub const ALL: [ReclaimedBytesBasis; 3] = [
        ReclaimedBytesBasis::ObservedHeapUsageDelta,
        ReclaimedBytesBasis::EstimatedReclaimedBytes,
        ReclaimedBytesBasis::CollectorReportedReclaimedBytes,
    ];

    /// 该口径能否对外表述为「精确回收字节数」（§10.3：只有收集器自报可以）。
    #[must_use]
    pub const fn may_be_called_exact(self) -> bool {
        matches!(self, ReclaimedBytesBasis::CollectorReportedReclaimedBytes)
    }

    /// 该口径是否为近似值（需要披露不确定性）。
    #[must_use]
    pub const fn is_approximate(self) -> bool {
        !self.may_be_called_exact()
    }
}

/// 回收目标类型（JPA-02-005 §9.1 七类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CollectionTarget {
    /// 整个堆
    Heap,
    /// 某个分代
    Generation,
    /// 堆区域（G1 Region 等）
    HeapRegion,
    /// 对象集合
    ObjectSet,
    /// 引用集合
    ReferenceSet,
    /// 类元数据
    ClassMetadata,
    /// 原生资源
    NativeResource,
    /// 未识别
    #[default]
    #[serde(other)]
    Unknown,
}

impl CollectionTarget {
    /// §9.1 七类 + 兜底（共八值）。
    pub const ALL: [CollectionTarget; 8] = [
        CollectionTarget::Heap,
        CollectionTarget::Generation,
        CollectionTarget::HeapRegion,
        CollectionTarget::ObjectSet,
        CollectionTarget::ReferenceSet,
        CollectionTarget::ClassMetadata,
        CollectionTarget::NativeResource,
        CollectionTarget::Unknown,
    ];
}

/// GC 回收效果（JPA-02-005 §10.1 九属性 + §10.4 三分类 + §9.4 目标/效果分离）。
///
/// §9.4 是硬约束：「GC Cycle 声明回收目标，不代表该目标中的全部对象都被回收，
/// 必须将目标范围和实际回收效果分开记录」——因此 [`GcReclamationResult::target`]
/// 与回收量字段并存但语义独立。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GcReclamationResult {
    /// 结果身份（§10.1 `result_id`）
    pub id: GcReclamationId,
    /// 所属周期（§10.1 `cycle_id`）
    pub cycle_id: Option<GcCycleId>,
    /// 回收目标范围（§9.1/§9.4）
    pub target: Option<CollectionTarget>,
    /// 回收前堆状态（§10.1 `heap_before` + §10.2）
    pub heap_before: Option<DataSize>,
    /// 回收后堆状态（§10.1 `heap_after` + §10.2）
    pub heap_after: Option<DataSize>,
    /// 回收前已提交量（§10.2 `Heap Committed Before`）
    pub committed_before: Option<DataSize>,
    /// 回收后已提交量（§10.2）
    pub committed_after: Option<DataSize>,
    /// 回收前最大容量（§10.2 `Heap Max Before`）
    pub max_before: Option<DataSize>,
    /// 回收后最大容量（§10.2）
    pub max_after: Option<DataSize>,
    /// 回收字节数（§10.1 `reclaimed_bytes` + §10.3）
    pub reclaimed_bytes: Option<DataSize>,
    /// 回收字节的口径（§10.4 三分类；决定本数字能否称「精确」）
    pub basis: ReclaimedBytesBasis,
    /// 回收对象数量（§10.1 `reclaimed_objects`）
    pub reclaimed_objects: Option<u64>,
    /// 回收区域数量（§10.1 `reclaimed_regions`）
    pub reclaimed_regions: Option<u64>,
    /// 结果质量（§10.1 `result_quality`）
    pub quality: QualityState,
    /// 数据来源（§10.1 `source`）
    pub source: Option<SourceKind>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl GcReclamationResult {
    /// 新建回收结果：身份 + 口径必填，所有量从「未知」出发。
    #[must_use]
    pub fn new(id: GcReclamationId, basis: ReclaimedBytesBasis) -> Self {
        Self {
            id,
            cycle_id: None,
            target: None,
            heap_before: None,
            heap_after: None,
            committed_before: None,
            committed_after: None,
            max_before: None,
            max_after: None,
            reclaimed_bytes: None,
            basis,
            reclaimed_objects: None,
            reclaimed_regions: None,
            quality: QualityState::Unknown,
            source: None,
            schema_version: schema_version(),
        }
    }

    /// §10.4 堆使用量差值（负值表示下降，用有符号语义表达；缺任一半场则未知）。
    #[must_use]
    pub fn heap_usage_delta(&self) -> Option<i64> {
        match (self.heap_before, self.heap_after) {
            (Some(before), Some(after)) => Some(after.as_bytes() as i64 - before.as_bytes() as i64),
            _ => None,
        }
    }

    /// §10.6 前置条件：口径与数据是否自洽——
    /// 只有「收集器自报」口径才允许 `reclaimed_bytes` 与差值不同。
    #[must_use]
    pub fn basis_matches_data(&self) -> bool {
        match self.basis {
            ReclaimedBytesBasis::CollectorReportedReclaimedBytes => true,
            _ => self.reclaimed_bytes.is_none() || self.heap_usage_delta().is_some(),
        }
    }

    /// 六项前后指标是否成对记录（§10.2「这些指标的变化不能互相替代」）。
    #[must_use]
    pub fn before_after_pairs_are_complete(&self) -> bool {
        [
            (self.heap_before, self.heap_after),
            (self.committed_before, self.committed_after),
            (self.max_before, self.max_after),
        ]
        .into_iter()
        .all(|(before, after)| before.is_some() == after.is_some())
    }

    /// 能否对外表述为「精确回收字节数」（§10.3 + §10.4）。
    #[must_use]
    pub fn may_be_reported_as_exact(&self) -> bool {
        self.basis.may_be_called_exact() && self.quality != QualityState::Unknown
    }

    /// §10.5：具体对象级回收结论的可行性——本结构**不携带对象身份**，
    /// 因此恒为 false；对象级回收只能由具备身份与证据的通道给出。
    #[must_use]
    pub const fn reports_per_object_reclamation(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::{ClockDomainId, RawUnit, TimeScale, VersionComponent};

    fn timestamp(value: i64) -> Timestamp {
        Timestamp::from_raw(
            value,
            RawUnit::Millisecond,
            ClockDomainId::host_wall_clock(),
            TimeScale::UnixTime,
        )
    }

    fn unique<T: PartialEq + core::fmt::Debug>(items: &[T], label: &str) {
        for (index, left) in items.iter().enumerate() {
            for right in &items[index + 1..] {
                assert_ne!(left, right, "{label} 取值表存在重复项 {left:?}");
            }
        }
    }

    /// 枚举取值表无重复，且基数与规范条款逐一对得上。
    #[test]
    fn gc_enum_tables_are_duplicate_free() {
        unique(&CollectorFamily::ALL, "CollectorFamily");
        unique(&GenerationKind::ALL, "GenerationKind");
        unique(&GcCycleType::ALL, "GcCycleType");
        unique(&GcEventType::ALL, "GcEventType");
        unique(&GcStandardizedField::ALL, "GcStandardizedField");
        unique(&DuplicateOrigin::ALL, "DuplicateOrigin");
        unique(&GcCause::ALL, "GcCause");
        unique(&GcTrigger::ALL, "GcTrigger");
        unique(&GcRequester::ALL, "GcRequester");
        unique(&GcCycleStatus::ALL, "GcCycleStatus");
        unique(&CycleLinkBasis::ALL, "CycleLinkBasis");
        unique(&GcPhaseType::ALL, "GcPhaseType");
        unique(&GcExecutionMode::ALL, "GcExecutionMode");
        unique(&GcParallelism::ALL, "GcParallelism");
        unique(&GcApplicationConcurrency::ALL, "GcApplicationConcurrency");
        unique(&GcPauseType::ALL, "GcPauseType");
        unique(&GcAffectedScope::ALL, "GcAffectedScope");
        unique(&ReclaimedBytesBasis::ALL, "ReclaimedBytesBasis");
        unique(&CollectionTarget::ALL, "CollectionTarget");
        // 基数即契约：改一个取值就要同步存储层取值域与 `tests/enum_cardinality.rs`。
        assert_eq!(CollectorFamily::ALL.len(), 9, "§4.1 七例 + 其他 + 未识别");
        assert_eq!(GcCycleType::ALL.len(), 7, "§5.1/§6.2 七值合一");
        assert_eq!(GcEventType::ALL.len(), 14, "§5.1 十三类 + 未识别");
        assert_eq!(GcStandardizedField::ALL.len(), 14, "§5.2 十四项");
        assert_eq!(GcCause::ALL.len(), 11, "§8.1 十一类");
        assert_eq!(GcPhaseType::ALL.len(), 13, "§7.1 十三类");
        assert_eq!(GcPauseType::ALL.len(), 7, "§6.3 七类");
        assert_eq!(GenerationKind::ALL.len(), 5, "§9.2 四类 + 未识别");
        assert_eq!(CollectionTarget::ALL.len(), 8, "§9.1 七个目标范围 + 未识别");
        assert_eq!(DuplicateOrigin::ALL.len(), 5, "04 §5.4 四类 + 未识别");
        assert_eq!(
            GcTrigger::ALL.len(),
            6,
            "§8.2 Trigger 维度（本层归一）+ 未识别"
        );
        assert_eq!(
            GcRequester::ALL.len(),
            6,
            "§8.2 Requester 维度 + NONE + 未能归类"
        );
        assert_eq!(GcCycleStatus::ALL.len(), 5, "04 §6.3 状态机五值");
        assert_eq!(CycleLinkBasis::ALL.len(), 5, "04 §6.4 五级优先级");
        assert_eq!(ReclaimedBytesBasis::ALL.len(), 3, "§10.4 必须区分三项");
        assert_eq!(GcExecutionMode::ALL.len(), 5, "§7.1 五值（含 UNKNOWN）");
        assert_eq!(GcParallelism::ALL.len(), 3, "04 §7.2 并行轴");
        assert_eq!(GcApplicationConcurrency::ALL.len(), 3, "04 §7.2 应用并发轴");
        assert_eq!(GcAffectedScope::ALL.len(), 4, "§6.1/§6.2 三档 + 未识别");
    }

    /// 未知请求方标签不得被记成「无请求方」：那会把「谁发起了这次回收」
    /// 从「不确定」变成「没有」，正好违反 §8.2 的四分离。
    #[test]
    fn unrecognised_requester_tag_is_not_no_requester() {
        let parsed: GcRequester = serde_json::from_str("\"REQUESTER_ADDED_AFTER_THIS_RELEASE\"")
            .expect("枚举必须支持未知/扩展值（JPA-02-012 §24.10）");
        assert_eq!(parsed, GcRequester::Unknown);
        assert_ne!(
            GcRequester::default(),
            GcRequester::Unknown,
            "默认值是「无请求方」（自动回收），不能反过来把未知当成默认"
        );
    }

    /// §5.2 十四项逐一核对，且缺失清单保持规范字段顺序（可直接用作 §5.3 第 8 项）。
    #[test]
    fn standardized_field_contract_lists_missing_items_in_order() {
        let event = GcEvent::new(
            EventId::new(),
            JvmInstanceId::new(),
            DataSourceId::new(),
            GcEventType::Cycle,
            timestamp(1_700_000_000_000),
        );
        let missing = event.missing_standardized_fields();
        for field in [
            GcStandardizedField::EventIdentity,
            GcStandardizedField::JvmIdentity,
            GcStandardizedField::SourceIdentity,
            GcStandardizedField::EventTimestamp,
            GcStandardizedField::EventType,
        ] {
            assert!(
                !missing.contains(&field),
                "{field:?} 由构造函数保证，不应出现在缺失表"
            );
        }
        assert!(missing.contains(&GcStandardizedField::QualityMetadata));
        assert!(missing.contains(&GcStandardizedField::HeapState));
        let ordered: Vec<GcStandardizedField> = GcStandardizedField::ALL
            .into_iter()
            .filter(|field| missing.contains(field))
            .collect();
        assert_eq!(ordered, missing, "缺失清单必须按 §5.2 顺序给出");
        // 质量元数据属必需项：未声明质量的事件不合格，不得进指标计算。
        assert!(!event.mandatory_fields_present());
        assert!(!event.quality_declared());
        assert!(event.timestamp_is_usable());
        let mut complete = event;
        complete.quality = QualityState::Observed;
        complete.duration = Some(Duration::from_nanos(1_500_000));
        complete.collector = Some("G1 Young Generation".into());
        assert!(complete.mandatory_fields_present(), "六项必需已齐");
        assert!(
            complete
                .missing_standardized_fields()
                .contains(&GcStandardizedField::GcCycleIdentity),
            "周期身份是条件性字段，缺失只降级不阻断"
        );
    }

    /// §5.3 八项保留各自独立：原始载体、双时间戳、缺失状态缺一不可。
    #[test]
    fn raw_preservation_is_checked_item_by_item() {
        let mut preservation = GcRawPreservation::empty();
        assert!(!preservation.has_raw_carrier());
        assert!(!preservation.both_timestamps_preserved());
        assert!(
            !preservation.missing_state_recorded(),
            "空表是没检查过，不等于什么都不缺"
        );
        preservation.raw_record = Some("[GC (Allocation Failure) [PSYoungGen: ...]".into());
        preservation.raw_timestamp = Some(timestamp(1_700_000_000_000));
        assert!(preservation.has_raw_carrier());
        assert!(
            !preservation.both_timestamps_preserved(),
            "只留原始时间无法核对换算规则"
        );
        preservation.standardized_timestamp = Some(timestamp(1_700_000_000_001));
        preservation.parser_version = Some(VersionInfo::new(VersionComponent::Parser, "0.5.0"));
        preservation.missing_fields = vec![GcStandardizedField::HeapState];
        assert!(preservation.both_timestamps_preserved());
        assert!(preservation.missing_state_recorded());
    }

    /// §5.4 四类重复必须区分，删除记录只在成立时产出。
    #[test]
    fn dedup_origin_decides_whether_a_deletion_is_legal() {
        assert!(
            !DuplicateOrigin::time_and_name_only_suffices(),
            "去重依据不能只是时间接近与名称相同"
        );
        assert!(DuplicateOrigin::SameCycleDifferentPhase.is_not_a_duplicate());
        assert!(DuplicateOrigin::DifferentJvmSimilarEvent.is_not_a_duplicate());
        assert!(!DuplicateOrigin::SameSourceRepeat.is_not_a_duplicate());
        let kept = EventId::new();
        let dropped = EventId::new();
        let same_phase = GcDedupDecision::new(
            kept,
            dropped,
            DuplicateOrigin::SameCycleDifferentPhase,
            "同一周期内的两个不同阶段",
        );
        assert!(!same_phase.is_sound(), "不构成重复的情形不得产出删除记录");
        let undiagnosed = GcDedupDecision::new(kept, dropped, DuplicateOrigin::Unknown, "");
        assert!(!undiagnosed.is_sound(), "未判定与空依据都不合法");
        let mut legal = GcDedupDecision::new(
            kept,
            dropped,
            DuplicateOrigin::CrossSourceSameActivity,
            "GC Log 与 JFR 记录同一次 Young GC",
        );
        assert!(
            !legal.is_sound(),
            "跨来源合并必须保留全部原始来源（§5.4 末段）"
        );
        legal.sources = vec![DataSourceId::new(), DataSourceId::new()];
        assert!(legal.is_sound());
        legal.dropped = kept;
        assert!(!legal.is_sound(), "自删除不是去重");
    }

    /// §8.2/§8.3：Trigger、Cause、Requester、Operation 四分离且证据可回溯。
    #[test]
    fn cause_records_trigger_requester_and_operation_separately() {
        assert!(
            !GcCause::may_be_back_filled_from_cycle_type(),
            "不得由 Full GC 类型反推必然是分配失败"
        );
        let mut info = GcCauseInfo::new(GcCause::SystemRequest);
        assert!(!info.evidence_is_complete(), "只有标准化值时证据不齐");
        assert!(info.inferred_is_disclosed());
        assert!(
            info.request_has_resolved_operation(),
            "无请求方时不要求记录操作"
        );
        info.raw_cause = Some("System.gc()".into());
        info.source_event = Some(EventId::new());
        info.parser_version = Some(VersionInfo::new(VersionComponent::Parser, "0.5.0"));
        info.confidence = QualityState::Observed;
        info.trigger = GcTrigger::ExternalRequest;
        info.requester = GcRequester::Application;
        assert!(info.evidence_is_complete());
        assert!(
            !info.request_has_resolved_operation(),
            "System.gc() 是请求来源，不代表一定执行了 Full GC（§8.2）"
        );
        info.operation = Some(GcCycleType::FullGc);
        assert!(info.request_has_resolved_operation());
        info.is_inferred = true;
        assert!(info.inferred_is_disclosed(), "推断值必须能回到原文");
        info.raw_cause = None;
        assert!(!info.inferred_is_disclosed());
    }

    /// §6.2：周期类型不得由暂停反推；并发标签与别名合一。
    #[test]
    fn cycle_type_is_never_inferred_from_pause() {
        assert!(
            !GcCycleType::may_be_inferred_from_pause(),
            "只有一个短暂暂停不能把周期判为 Young"
        );
        assert!(GcCycleType::ConcurrentCycle.implies_concurrent_work());
        assert!(!GcCycleType::YoungGc.implies_concurrent_work());
        assert!(!GcCycleType::Unknown.implies_concurrent_work());
        // §6.5：并发周期不得被串成单一时间线。
        let cycle = GcCycle::new(GcCycleId::new(), JvmInstanceId::new());
        assert!(!cycle.may_be_serialized_into_single_timeline());
        assert!(!cycle.may_infer_pause_from_wall_duration());
    }

    /// §6.4：关联优先级唯一且可解释；声称依据必须与证据相符。
    #[test]
    fn cycle_link_basis_is_unique_and_honest() {
        let mut priorities: Vec<u8> = CycleLinkBasis::ALL
            .iter()
            .map(|basis| basis.priority())
            .collect();
        priorities.sort_unstable();
        assert_eq!(
            priorities,
            vec![1, 2, 3, 4, 5],
            "§6.4 五级优先级不得重号或跳号"
        );
        assert!(CycleLinkBasis::NativeGcId.is_authoritative());
        assert!(!CycleLinkBasis::JfrEventIdentity.is_authoritative());
        assert!(CycleLinkBasis::TimeOrderInference.is_inferred());
        let mut cycle = GcCycle::new(GcCycleId::new(), JvmInstanceId::new());
        // 默认就是推断关联：新建周期必须带 PARTIAL 类偏差说明。
        assert!(cycle.requires_deviation_disclosure());
        assert!(!cycle.is_complete_cycle());
        cycle.link_basis = CycleLinkBasis::NativeGcId;
        assert!(
            !cycle.link_basis_is_honest(),
            "声称来源原生 GC ID 却没有该 ID 即是不诚实"
        );
        cycle.native_gc_id = Some(7_788);
        assert!(cycle.link_basis_is_honest());
        assert!(
            cycle.requires_deviation_disclosure(),
            "关联可靠但起止时间缺失，仍不能当完整周期"
        );
    }

    /// §6.3 状态机：只有终态可出周期级指标，PARTIAL 只能出局部结果。
    #[test]
    fn cycle_status_gates_metric_publication() {
        assert_eq!(GcCycleStatus::ALL.len(), 5);
        assert!(GcCycleStatus::Completed.supports_cycle_metrics());
        assert!(!GcCycleStatus::Partial.supports_cycle_metrics());
        assert!(!GcCycleStatus::Running.supports_cycle_metrics());
        let mut cycle = GcCycle::new(GcCycleId::new(), JvmInstanceId::new());
        cycle.status = GcCycleStatus::Completed;
        cycle.link_basis = CycleLinkBasis::StartEndPair;
        cycle.start_time = Some(timestamp(1_700_000_000_000));
        cycle.end_time = Some(timestamp(1_700_000_000_120));
        assert!(cycle.is_complete_cycle());
        assert!(!cycle.requires_deviation_disclosure());
        // 起止倒序是硬违例（不能靠 not_after 的不确定性洗成「未采集」）。
        cycle.start_time = Some(timestamp(1_700_000_000_500));
        cycle.end_time = Some(timestamp(1_700_000_000_100));
        assert!(!cycle.timing_is_consistent());
        assert!(!cycle.is_complete_cycle());
    }

    /// §4.3 末段 + §5.5：墙钟不等于暂停，并发时长不等于应用性能损失。
    #[test]
    fn wall_duration_is_never_pause_duration() {
        let mut cycle = GcCycle::new(GcCycleId::new(), JvmInstanceId::new());
        cycle.cycle_type = GcCycleType::ConcurrentCycle;
        cycle.wall_duration = Some(Duration::from_nanos(20_000_000));
        cycle.pause_duration = Some(Duration::from_nanos(20_000_000));
        assert!(
            !cycle.pause_is_not_wall_duration(),
            "并发周期的墙钟耗时与应用停顿相等即是口径混用"
        );
        cycle.pause_duration = Some(Duration::from_nanos(1_000_000));
        assert!(cycle.pause_is_not_wall_duration());
        let mut concurrency = GcConcurrencyInfo::new(true);
        concurrency.concurrent_duration = Some(Duration::from_nanos(50_000_000));
        concurrency.concurrent_cpu_time = Some(Duration::from_nanos(120_000_000));
        assert!(
            concurrency.cpu_time_not_less_than_wall(),
            "并行工作线程的 CPU 总和可以大于墙上时长（§7.3）"
        );
        concurrency.concurrent_cpu_time = Some(Duration::from_nanos(5_000_000));
        assert!(
            !concurrency.cpu_time_not_less_than_wall(),
            "CPU 时间小于并发时长说明两个量纲被混用"
        );
        assert!(
            !GcConcurrencyInfo::concurrent_duration_is_application_loss(),
            "并发阶段时长不能直接读作应用性能损失（§7.4 末段）"
        );
    }

    /// §7.2：执行并行度与应用并发性是两个正交轴，STW 阶段可以是并行的。
    #[test]
    fn phase_execution_axes_are_orthogonal() {
        let stw_parallel = GcPhase::new(
            GcPhaseId::new(),
            GcPhaseType::Evacuation,
            GcExecutionMode::StopTheWorld,
            GcParallelism::Parallel,
            GcApplicationConcurrency::StopTheWorld,
        );
        assert!(stw_parallel.execution_axes_are_consistent());
        assert!(
            !stw_parallel.pause_type_matches_execution(),
            "STW 阶段没给暂停类型即无法回答「这一下停了多久」"
        );
        assert!(stw_parallel.application_concurrency.stops_application());
        assert_eq!(
            GcExecutionMode::ParallelBackground.parallelism(),
            GcParallelism::Parallel
        );
        assert_eq!(
            GcExecutionMode::ParallelBackground.concurrency(),
            GcApplicationConcurrency::Concurrent
        );
        // STW 模式本身不携带并行度信息（两个轴不得由一个标签推出来）。
        assert_eq!(
            GcExecutionMode::StopTheWorld.parallelism(),
            GcParallelism::Unknown
        );
        let mut mixed_up = stw_parallel;
        mixed_up.application_concurrency = GcApplicationConcurrency::Concurrent;
        assert!(
            !mixed_up.execution_axes_are_consistent(),
            "来源模式与并发性字段互相打脸"
        );
    }

    /// §7.1 末段：通用类别不得取代真实阶段名；§7.3 时间缺失不得推断。
    #[test]
    fn phase_keeps_raw_name_and_does_not_invent_time() {
        let mut phase = GcPhase::new(
            GcPhaseId::new(),
            GcPhaseType::ConcurrentMark,
            GcExecutionMode::Concurrent,
            GcParallelism::Parallel,
            GcApplicationConcurrency::Concurrent,
        );
        assert!(
            !phase.raw_phase_name_is_preserved(),
            "只剩十三个通用桶时真实阶段信息已经丢掉"
        );
        phase.name = Some("Concurrent Mark".into());
        phase.source_phase_name = Some("Pause Remark".into());
        assert!(phase.raw_phase_name_is_preserved());
        assert!(!phase.may_infer_missing_duration());
        assert!(phase.timing_is_consistent(), "无时间记录不算不一致");
        phase.duration = Some(Duration::from_nanos(1_000_000));
        assert!(
            !phase.timing_is_consistent(),
            "有耗时无起止又无来源事件即不可回溯"
        );
        phase.source_event_ids = vec![EventId::new()];
        assert!(phase.timing_is_consistent());
        // 并发阶段不得挂暂停类型（§4.4 末段）；STW 阶段必须给出暂停类型。
        assert!(phase.pause_type_matches_execution());
        phase.pause_type = Some(GcPauseType::RemarkPause);
        assert!(
            !phase.pause_type_matches_execution(),
            "并发阶段挂上暂停类型就是把并发阶段当 STW"
        );
        phase.pause_type = None;
        assert!(phase.pause_type_matches_execution());
        let id = GcPhaseId::new();
        phase.id = id;
        phase.parent_phase_id = Some(id);
        assert!(phase.is_self_parent(), "嵌套不得成环");
    }

    /// §4.4/§6.2：暂停不是阶段的一个属性，未识别范围不算 STW。
    #[test]
    fn pause_is_not_a_phase_attribute() {
        let mut pause = GcPause::new(
            GcPauseId::new(),
            GcPauseType::RemarkPause,
            GcAffectedScope::AllApplicationThreads,
        );
        assert!(
            !pause.may_be_merged_with_phase(),
            "Pause 与 Phase 不应直接合并"
        );
        assert!(pause.is_stop_the_world());
        assert!(
            !GcAffectedScope::Unknown.stops_application_threads(),
            "未识别范围不得当作 STW（否则零暂停会被统计成满暂停）"
        );
        assert!(!GcPause::unknown_scope_counts_as_stw());
        pause.affected_scope = GcAffectedScope::GcThreadsOnly;
        assert!(!pause.is_stop_the_world(), "只有 GC 线程在跑不构成应用停顿");
        // 一个周期可以对应零/一/多个暂停：本结构以多对多关联表表达。
        pause.phase_ids = vec![GcPhaseId::new(), GcPhaseId::new()];
        assert_eq!(pause.phase_ids.len(), 2);
    }

    /// §6.4：时长五项分别可缺，但原始表示与标准化值不得相互替位。
    #[test]
    fn pause_duration_keeps_raw_and_normalized_apart() {
        let mut duration = PauseDuration::new(Duration::from_nanos(120_000_000), SourceKind::GcLog);
        assert!(duration.is_non_negative());
        assert!(
            !duration.raw_is_preserved(),
            "只剩标准化值就无法核对来源精度"
        );
        duration.raw_value = Some("120.5".into());
        duration.raw_unit = Some(DurationUnit::Millisecond);
        duration.precision = Some(Duration::from_millis(1).expect("1ms 是合法精度"));
        assert!(duration.raw_is_preserved());
        let negative = PauseDuration::new(Duration::from_nanos(-1), SourceKind::GcLog);
        assert!(
            !negative.is_non_negative(),
            "负时长必须被拦住，不能当 0 处理"
        );
    }

    /// §4.4：暂停区间与时长互校；影响范围与类型各自成立。
    #[test]
    fn pause_interval_matches_duration_when_both_present() {
        let mut pause = GcPause::new(
            GcPauseId::new(),
            GcPauseType::EvacuationPause,
            GcAffectedScope::PartialThreadScope,
        );
        pause.start_time = Some(timestamp(1_700_000_000_000));
        pause.end_time = Some(timestamp(1_700_000_000_010));
        assert!(pause.duration_matches_interval(), "无时长不算矛盾");
        pause.duration = Some(PauseDuration::new(
            Duration::from_nanos(5_000_000),
            SourceKind::GcLog,
        ));
        assert!(
            !pause.duration_matches_interval(),
            "区间给出 10ms 而时长记 5ms，必然来源口径混用"
        );
        pause.duration = Some(PauseDuration::new(
            Duration::from_nanos(10_000_000),
            SourceKind::GcLog,
        ));
        assert!(pause.duration_matches_interval());
    }

    /// §4.5：不存在的分区不得补零；前后六项指标必须成对。
    #[test]
    fn heap_state_does_not_invent_missing_partitions() {
        let mut state = HeapState::empty();
        assert!(state.observed_partitions().is_empty(), "未观测到任何分区");
        assert!(state.partition_values_are_non_zero());
        assert!(!state.has_before_after());
        state.young_used = Some(DataSize::from_bytes(1_000));
        state.heap_used_before = Some(DataSize::from_bytes(8_000));
        assert_eq!(
            state.observed_partitions(),
            vec![GenerationKind::YoungGeneration]
        );
        // 补零与「未暴露」在本体里是两个事实
        state.old_used = Some(DataSize::from_bytes(0));
        assert!(
            !state.partition_values_are_non_zero(),
            "老年代记 0 与老年代不存在不能混写"
        );
        state.old_used = None;
        assert!(state.partition_values_are_non_zero());
    }

    /// §10.1~§10.5：回收口径三分类与精确性声明。
    #[test]
    fn reclaimed_bytes_basis_controls_exactness_claims() {
        let mut result = GcReclamationResult::new(
            GcReclamationId::new(),
            ReclaimedBytesBasis::ObservedHeapUsageDelta,
        );
        assert!(
            result.before_after_pairs_are_complete(),
            "全未记录也是成对的"
        );
        result.heap_before = Some(DataSize::from_bytes(100_000_000));
        result.heap_after = Some(DataSize::from_bytes(60_000_000));
        result.committed_before = Some(DataSize::from_bytes(200_000_000));
        assert!(
            !result.before_after_pairs_are_complete(),
            "§10.2 六项前后指标不得只记半场"
        );
        result.committed_after = Some(DataSize::from_bytes(200_000_000));
        assert_eq!(
            result.heap_usage_delta(),
            Some(-40_000_000),
            "负值表示堆使用量下降"
        );
        assert!(!ReclaimedBytesBasis::ObservedHeapUsageDelta.may_be_called_exact());
        assert!(!result.may_be_reported_as_exact());
        assert!(!result.reports_per_object_reclamation());
        result.basis = ReclaimedBytesBasis::CollectorReportedReclaimedBytes;
        assert!(
            !result.may_be_reported_as_exact(),
            "口径对但质量未声明仍不得称精确"
        );
        result.quality = QualityState::Verified;
        assert!(result.may_be_reported_as_exact());
        // §10.3：只有差值时不得凭空填一个 reclaimed_bytes。
        result.basis = ReclaimedBytesBasis::EstimatedReclaimedBytes;
        result.reclaimed_bytes = Some(DataSize::from_bytes(40_000_000));
        assert!(result.basis_matches_data());
        let mut unsupported = GcReclamationResult::new(
            GcReclamationId::new(),
            ReclaimedBytesBasis::ObservedHeapUsageDelta,
        );
        unsupported.reclaimed_bytes = Some(DataSize::from_bytes(1));
        assert!(
            !unsupported.basis_matches_data(),
            "声称观测差值却没给前后堆用量"
        );
        // §9.4：目标范围与实际回收分开记录。
        unsupported.target = Some(CollectionTarget::Generation);
        assert!(
            unsupported.reclaimed_objects.is_none(),
            "§10.5 普通 GC 日志给不出对象数"
        );
    }

    /// §4.1：收集器名称不是身份，必须与 JDK 版本同列才可解释。
    #[test]
    fn collector_name_is_not_identity() {
        let mut collector = GarbageCollector::new(GcCollectorId::new(), JvmInstanceId::new());
        collector.name = Some("G1".into());
        assert!(
            !collector.is_interpretable(),
            "同一名称在不同 JDK 版本上行为不同（§4.1 末段）"
        );
        assert!(
            !collector.concurrency_declared(),
            "并发能力未声明时不得当纯 STW 处理"
        );
        collector.version = Some(VersionInfo::new(VersionComponent::Producer, "17.0.10"));
        collector.concurrent_capability = Some(true);
        assert!(collector.is_interpretable());
        assert!(collector.concurrency_declared());
        // §9.2：Generation 必须允许为空——未声明不等于 Serial。
        assert!(collector.supported_generations.is_empty());
        assert_eq!(GenerationKind::ALL.len(), 5, "§9.2 四类 + 未识别");
        assert!(CollectorFamily::Zgc.may_collect_concurrently());
        assert!(!CollectorFamily::Serial.may_collect_concurrently());
    }

    /// §5.1：标准事件类型与堆状态携带能力对齐，不影响枚举基数。
    #[test]
    fn gc_event_categories_are_distinguishable() {
        assert!(GcEventType::Allocation.carries_heap_state());
        assert!(GcEventType::HeapState.carries_heap_state());
        assert!(GcEventType::Cycle.carries_heap_state());
        assert!(!GcEventType::Safepoint.carries_heap_state());
        assert!(!GcEventType::Unknown.carries_heap_state());
        // GcEvent 的身份就是统一事件身份（模块文档的口径声明）：
        // `id` 直接取 [`EventId`]，所以下面构造出的事件能与 `EventCategory::GcEvent` 对照。
        let event = GcEvent::new(
            EventId::new(),
            JvmInstanceId::new(),
            DataSourceId::new(),
            GcEventType::Pause,
            timestamp(1_700_000_000_000),
        );
        assert!(event.heap_state.is_none(), "暂停事件不自带堆状态");
        assert!(event.preservation.raw_record.is_none());
        let mut with_heap = event;
        with_heap.event_type = GcEventType::HeapState;
        with_heap.heap_state = Some(HeapState::empty());
        assert!(with_heap.heap_state.is_some());
        assert!(!with_heap
            .missing_standardized_fields()
            .contains(&GcStandardizedField::HeapState));
    }
}
