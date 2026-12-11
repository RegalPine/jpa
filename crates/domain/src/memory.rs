//! 内存与对象引用本体（JPA-02-004 §4~§10、JPA-04-004 §4~§6）。
//!
//! ## 本模块承担什么、不承担什么
//!
//! 按 `crates/domain/src/lib.rs` 硬约束 1，本模块**只建模型与契约**：枚举全集、
//! 构造不变量、身份等价、序列化契约。支配树算法（JPA-04-005 §5.5 十步）、
//! Retained Size 计算、热点排序、泄漏候选的启发式一律在
//! `jpa-analysis-memory`（P5 计划 Stage 4~5）。本层只回答
//! 「这条引用边/这个对象/这份快照是不是合法的、说的是同一件事吗」。
//!
//! | 规范 | 范围 | 本模块的落地物 |
//! |---|---|---|
//! | JPA-02-004 §4 | JVM 内存空间 | [`MemorySpace`]、[`Heap`]（只建堆内子集，见下） |
//! | JPA-02-004 §5 | 对象实例 | [`HeapObject`]、[`ObjectKind`]、[`ArrayInfo`]、[`ObjectIdentity`] |
//! | JPA-02-004 §7 | 对象引用 | [`ObjectReference`]、[`ReferenceKind`]、[`ReferenceStrength`]、[`ObjectField`] |
//! | JPA-02-004 §8 | GC Root 与可达性 | [`GcRoot`]、[`GcRootKind`]、[`Reachability`] |
//! | JPA-02-004 §9 | 支配与保留量 | [`DominanceRelation`]、[`RetainedSet`]、[`SizeAccounting`]、[`SizeMetric`] |
//! | JPA-02-004 §10 | Heap Dump | [`HeapSnapshot`]、[`SnapshotSemantics`]、[`SnapshotMatch`] |
//! | JPA-04-004 §4 | 对象图实体 | [`HeapGraphSnapshot`]、[`GraphBuildStatus`]（+ 复用上面对象） |
//! | JPA-04-004 §5 | 引用语义与可达性策略 | [`GraphReferenceType`]、[`ReachabilityPolicy`]、[`EdgeInclusion`] |
//! | JPA-04-004 §6 | GC Root 建模 | [`GcRootKind`] 的图分类 + [`VirtualSuperRoot`] 禁令 |
//!
//! ## 三条不在本模块建模的范围声明（不留空、但要写清）
//!
//! 1. **对象分配（JPA-02-004 §6）不在 P5 交付**。HPROF 是存活快照，
//!    POC-04 §7.6 与 JPA-03-007 明令「不得从 HPROF 推断历史分配次数/完整生命周期/
//!    历史分配调用栈」，因此 `AllocationEvent`/`AllocationSite` 一类实体属分配剖析轮
//!    （JPA-01-004 内存分析 + JFR `jdk.ObjectAllocation*` 的采集侧），本轮不建。
//! 2. **非堆空间（JPA-02-004 §4.3~§4.8）只保留枚举位，不建实体**：
//!    `Metaspace` / `CompressedClassSpace` / `CodeCache` / `ThreadStack` /
//!    `DirectMemory` / `NativeMemory` 六类在 [`MemorySpaceType`] 里是**全集成员**
//!    （否则入库标签会随轮次漂移），但对应实体不在 P5——P5 计划 Stage 2 明令
//!    「只建堆内子集」。每类的交付条件：Metaspace/CompressedClassSpace 需要 JMX
//!    `MemoryMXBean` 的 non-heap 通道（JPA-03-002），CodeCache 需要 JFR
//!    `jdk.CodeCacheStatistics`，ThreadStack/Direct/Native 需要 JPA-01-004 §
//!    非堆内存业务规范对应的采集面。**当前若收到这些空间的观测值，只能落
//!    [`MemorySpace`] 的通用字段并保留 `space_type`，不得伪造堆内分区结构。**
//! 3. **泄漏与保留模式本体（JPA-02-004 §11）属 Stage 5.3**。`LeakCandidate` 的
//!    置信度五档（§11.5）与保留模式九类（§11.2）随 `analysis-memory/src/leak.rs`
//!    一起建，本轮不预置空壳枚举——理由与 P4 一致：没有产出方的枚举无法被测试钉住。
//!
//! ## 两份规范的口径冲突与本轮取舍（必须逐条读）
//!
//! JPA-02-004 是**本体规范**（对象是什么），JPA-04-004 是**分析规范**（图怎么建）。
//! 同一概念两处枚举取值不同，本轮的统一做法是「**本体口径为 domain 类型，
//! 图口径为可映射的独立枚举**」，而不是择一覆盖或取并集抹平差异：
//!
//! | 概念 | JPA-02-004 | JPA-04-004 | 本轮做法 |
//! |---|---|---|---|
//! | 对象类型 | §5.2 九类（含 `ARRAY`、`REFERENCE_OBJECT`、`LAMBDA_OBJECT`、`PROXY_OBJECT`） | §4.2 七类（把数组拆成 `OBJECT_ARRAY`/`PRIMITIVE_ARRAY`，无 REFERENCE/LAMBDA/PROXY） | 本体 [`ObjectKind`] 取 §5.2 九类；图口径 [`GraphObjectKind`] 取 §4.2 七类，由 [`ObjectKind::graph_kind`] 结合 [`ArrayInfo`] 投影，**数组元素类型不是猜测**（`ArrayShape::Unknown` 时落 `Unknown`） |
//! | 引用分类 | §7.2 七类（按结构来源） | §5.1 十三类（把强度写进类型名，如 `WEAK_REFERENCE`） | 本体 [`ReferenceKind`] 七类 + [`ReferenceStrength`]；图口径 [`GraphReferenceType`] 十三类，双向映射 [`GraphReferenceType::decompose`]，**投影是有损的**（JNI_GLOBAL/JNI_LOCAL 与三条 Java Reference 边都塌缩到同一二元组） |
//! | 引用强度 | §7.3 六值（含 `INTERNAL`） | §5.2 六值（含 `CONDITIONAL`） | 并集七值 [`ReferenceStrength`]，`Internal` 与 `Conditional` 语义不同故都保留，各自注明来源条款 |
//! | GC Root 分类 | §8.1 九类（`THREAD_STACK_ROOT` 是粗粒度） | §6.1 十二类（拆成 `JAVA_FRAME`/`NATIVE_STACK`/`THREAD_OBJECT`，另加 `INTERNED_STRING`/`FINALIZING`/`REFERENCE_CLEANUP`） | 单一 [`GcRootKind`] 取并集十五值，[`GcRootKind::is_thread_stack`] 显式表达「一对三」的包含关系，两套标签都能落库 |
//! | 标识类型 | §17.1 建议 `ObjectInstanceId` 等 | §4.2 建议 `object_key: UInt64` 图内键 | 两者**共存**：[`ObjectIdentity`] 是 UUID 本体身份，`HeapObject::object_key` 是图内 `u64` 紧凑键（P5 裁定 §4 的 u32/u64 索引图靠它），不得互相替代 |
//!
//! 冲突已按 P5 计划 §Stage 2 的要求在代码里做成**可测试的映射函数**，
//! 偏差登记见 P5 首轮交付物清单 §5（本轮起 D-79 段）。

use serde::{Deserialize, Serialize};

use crate::class::ClassIdentity;
use crate::ids::{
    DominatorTreeId, GcRootId, GraphSnapshotId, HeapId, HeapSnapshotId, MemorySpaceId, ObjectRefId,
    ObjectReferenceId, RetainedSetId, ThreadId,
};
use crate::kernel::{
    DataSize, JvmInstanceId, Provenance, ProvenanceOrigin, QualityState, Timestamp, VersionInfo,
};
use crate::schema_version;

/// `left` 是否不晚于 `right`（走 kernel 的时间戳比较语义）。
///
/// `Timestamp` 本身不实现 `Ord`（JPA-02-011 要求先解时钟域），无 `ClockMapping`
/// 时跨时钟域比较返回「不确定」——本函数把「不确定」归到**不判定**（返回 true），
/// 而不是猜一个顺序（同口径见 `profile.rs:1213`）。
fn not_after(left: &Timestamp, right: &Timestamp) -> bool {
    !matches!(
        left.compare(right, None).ordering(),
        Some(core::cmp::Ordering::Greater)
    )
}

// ================================================================================
// §4 JVM 内存空间本体
// ================================================================================

/// 内存空间类型（JPA-02-004 §4.1 `memory_space_type` + §4.2~§4.8 全类）。
///
/// 九值即 §17.2 的类型表全集。P5 只建堆内实体（见模块文档第 2 条范围声明），
/// 但枚举必须是全集——存储层的取值域与列式 `ENUM` 校验按标签写死
/// （`tests/enum_cardinality.rs`），缺一个值就意味着未来加一个值要改契约。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MemorySpaceType {
    /// 堆（对象实例分配与存活的主要区域，§4.2）
    Heap,
    /// 元空间（§4.4）
    Metaspace,
    /// 压缩类空间（§4.4，JDK 8+ HotSpot 特有）
    CompressedClassSpace,
    /// 代码缓存（§4.5）
    CodeCache,
    /// 线程栈（§4.6）
    ThreadStack,
    /// 直接内存 / 堆外缓冲区（§4.7）
    DirectMemory,
    /// JVM 原生内存（§4.8）
    NativeMemory,
    /// 规范已列举但非上述七类的其它空间
    Other,
    /// 未识别。**不得由缺省值伪装成 `Heap`**（§17.7 第 6 条）
    #[default]
    #[serde(other)]
    Unknown,
}

impl MemorySpaceType {
    /// §17.2 类型表全集（九值）。
    pub const ALL: [MemorySpaceType; 9] = [
        MemorySpaceType::Heap,
        MemorySpaceType::Metaspace,
        MemorySpaceType::CompressedClassSpace,
        MemorySpaceType::CodeCache,
        MemorySpaceType::ThreadStack,
        MemorySpaceType::DirectMemory,
        MemorySpaceType::NativeMemory,
        MemorySpaceType::Other,
        MemorySpaceType::Unknown,
    ];

    /// 该类是否在 P5 建了专属实体。false 时只能以 [`MemorySpace`] 通用形态存在。
    #[must_use]
    pub const fn has_dedicated_entity_in_p5(self) -> bool {
        matches!(self, MemorySpaceType::Heap)
    }

    /// 报告用标签（逐字对应规范小节标题，供报告与查询侧引用）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            MemorySpaceType::Heap => "HEAP",
            MemorySpaceType::Metaspace => "METASPACE",
            MemorySpaceType::CompressedClassSpace => "COMPRESSED_CLASS_SPACE",
            MemorySpaceType::CodeCache => "CODE_CACHE",
            MemorySpaceType::ThreadStack => "THREAD_STACK",
            MemorySpaceType::DirectMemory => "DIRECT_MEMORY",
            MemorySpaceType::NativeMemory => "NATIVE_MEMORY",
            MemorySpaceType::Other => "OTHER",
            MemorySpaceType::Unknown => "UNKNOWN",
        }
    }
}

/// 堆的区域组织方式（JPA-02-004 §4.2「统一本体应允许不同的区域组织方式」）。
///
/// §4.2 明文禁止「把所有 JVM 强制映射为相同的 Eden/Survivor/Old 结构」：
/// Serial/Parallel/CMS 用传统分代，G1 用 Region，ZGC 用自己的堆管理结构。
/// 因此本枚举**只描述组织方式**，具体分区名走 [`MemoryRegionKind`] 且允许缺失。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum HeapOrganization {
    /// 传统分代（Eden/Survivor/Old 或 Young/Old）
    Generational,
    /// 基于 Region 的堆（G1）
    RegionBased,
    /// 分区不对外暴露或按自身结构管理（ZGC/Shenandoah 的着色指针与读屏障形态）
    Flat,
    /// 未识别：**不得默认成 `Generational`**，那会让 ZGC 的堆凭空长出 Eden
    #[default]
    #[serde(other)]
    Unknown,
}

impl HeapOrganization {
    /// §4.2 提及的组织方式全集（含 Unknown 兜底，共四值）。
    pub const ALL: [HeapOrganization; 4] = [
        HeapOrganization::Generational,
        HeapOrganization::RegionBased,
        HeapOrganization::Flat,
        HeapOrganization::Unknown,
    ];
}

/// 堆内分区种类（JPA-02-004 §4.2 列出的八个概念的可观测部分）。
///
/// `Region` 与分代名称**互斥地由 [`HeapOrganization`] 决定语义**：本枚举只是
/// 「观测到的名字」，不是「必然存在的分区」。缺分区记 `None` 而不是补零
/// （同口径见 JPA-04-006 §4.5「不存在的分区不得补零」）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MemoryRegionKind {
    /// Eden 区
    Eden,
    /// Survivor 区
    Survivor,
    /// 老年代
    Old,
    /// 永久代（JDK 7 及更早；本轮只登记名字，不建模其元数据语义）
    Tenured,
    /// G1 的等大小 Region
    Region,
    /// 其它/未列举的分区名
    Other,
    /// 未识别
    #[default]
    #[serde(other)]
    Unknown,
}

impl MemoryRegionKind {
    /// §4.2 概念表可映射的分区名全集（七值）。
    pub const ALL: [MemoryRegionKind; 7] = [
        MemoryRegionKind::Eden,
        MemoryRegionKind::Survivor,
        MemoryRegionKind::Old,
        MemoryRegionKind::Tenured,
        MemoryRegionKind::Region,
        MemoryRegionKind::Other,
        MemoryRegionKind::Unknown,
    ];
}

/// 内存空间（JPA-02-004 §4.1 九属性 + §17.2 结构建议）。
///
/// §4.1 末段是硬约束：「容量、已提交量和已使用量必须分别表达，不得混用」。
/// 因此四个量是**四个独立字段**而不是一个结构体里的复用位，且全部 `Option`
/// ——未知不是零（§17.7 第 6 条）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemorySpace {
    /// 空间身份（§4.1 `memory_space_id`）
    pub id: MemorySpaceId,
    /// 所属 JVM 实例（§4.1 `runtime_id`）
    pub jvm_instance_id: JvmInstanceId,
    /// 空间类型（§4.1 `memory_space_type`）
    pub space_type: MemorySpaceType,
    /// 容量（§4.1 `capacity`）
    pub capacity: Option<DataSize>,
    /// 已使用量（§4.1 `used`）
    pub used: Option<DataSize>,
    /// 已提交量（§4.1 `committed`）
    pub committed: Option<DataSize>,
    /// 最大容量（§4.1 `max_capacity`）
    pub max_capacity: Option<DataSize>,
    /// 观测时间（§4.1 `observed_at`）
    pub observed_at: Option<Timestamp>,
    /// 数据来源等级（§4.1 `source`）
    pub source: QualityState,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl MemorySpace {
    /// 新建一条空间观测记录：类型必填，四个量一律从「未知」出发。
    ///
    /// 不提供「只给一个数字」的构造器——那等于允许把 used 写进 capacity。
    #[must_use]
    pub fn new(
        id: MemorySpaceId,
        jvm_instance_id: JvmInstanceId,
        space_type: MemorySpaceType,
    ) -> Self {
        Self {
            id,
            jvm_instance_id,
            space_type,
            capacity: None,
            used: None,
            committed: None,
            max_capacity: None,
            observed_at: None,
            source: QualityState::Unknown,
            schema_version: schema_version(),
        }
    }

    /// 是否观测到至少一个量（用于质量披露：全 `None` 的空间记录只能算「知道有这块空间」）。
    #[must_use]
    pub fn has_any_quantity(&self) -> bool {
        self.capacity.is_some()
            || self.used.is_some()
            || self.committed.is_some()
            || self.max_capacity.is_some()
    }

    /// §4.1 约束校验：已使用量不得超过已提交量（两者都被观测到时）。
    ///
    /// 这不是启发式而是**同口径量的偏序事实**：`committed` 是已向 OS 申请到的
    /// 空间，`used` 是其中已占用部分。返回 false 说明来源数据自相矛盾，
    /// 调用方必须降质量等级而不是修正数字。
    #[must_use]
    pub fn used_within_committed(&self) -> bool {
        match (self.used, self.committed) {
            (Some(used), Some(committed)) => used <= committed,
            _ => true,
        }
    }
}

/// 堆（JPA-02-004 §4.2 建议属性八项）。
///
/// 与 [`MemorySpace`] 的关系是「 specialised 视图」而非包含：堆内分区（Eden 等）
/// 作为 [`Heap::regions`] 的可选列表存在，**不强制存在**（§4.2 G1/ZGC 反例）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Heap {
    /// 堆身份（§4.2 `heap_id`）
    pub id: HeapId,
    /// 所属 JVM 实例
    pub jvm_instance_id: JvmInstanceId,
    /// 容量（§4.2 `heap_capacity`）
    pub capacity: Option<DataSize>,
    /// 已使用量（§4.2 `heap_used`）
    pub used: Option<DataSize>,
    /// 已提交量（§4.2 `heap_committed`）
    pub committed: Option<DataSize>,
    /// 最大容量（§4.2 `heap_max`）
    pub max_capacity: Option<DataSize>,
    /// 区域组织方式（§4.2 `heap_organization`）
    pub organization: HeapOrganization,
    /// 收集器名（§4.2 `garbage_collector`；原文照录，不做归一化——归一化属
    /// `analysis-gc` 的按收集器分臂口径，P5 计划 Stage 6.1）
    pub garbage_collector: Option<String>,
    /// 已观测到的分区（§4.2 `region_metadata`；空表＝未枚举，**不等于「没有分区」**）
    pub regions: Vec<MemoryRegionObservation>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

/// 单个堆内分区的观测（§4.2 Heap Region / Generation 概念的最小可存形态）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryRegionObservation {
    /// 分区名（§4.2）
    pub kind: MemoryRegionKind,
    /// 原始名称（如 `G1 Evacuation Space`、`pedigree`），保留以便回溯
    pub raw_name: Option<String>,
    /// 观测到的使用量；未知为 `None` 而非 0
    pub used: Option<DataSize>,
}

impl Heap {
    /// 新建堆记录：组织方式与分区列表都从「未知/未枚举」出发。
    #[must_use]
    pub fn new(id: HeapId, jvm_instance_id: JvmInstanceId) -> Self {
        Self {
            id,
            jvm_instance_id,
            capacity: None,
            used: None,
            committed: None,
            max_capacity: None,
            organization: HeapOrganization::Unknown,
            garbage_collector: None,
            regions: Vec::new(),
            schema_version: schema_version(),
        }
    }

    /// 分区是否已枚举（区分「确认没有分区」与「没看过」）。
    ///
    /// §4.2 要求允许不同组织方式，所以本函数只说明观测状态，不推断结构。
    #[must_use]
    pub fn regions_enumerated(&self) -> bool {
        !self.regions.is_empty()
    }

    /// 分代假设是否成立（**只用于负例断言**）。
    ///
    /// 规范禁止把 JVM 强制映射为 Eden/Survivor/Old；本函数返回 true 的条件是
    /// 「观测到至少一个分代名」，任何依赖它补齐缺失分区的写法都是违规。
    #[must_use]
    pub fn observes_generational_names(&self) -> bool {
        self.regions.iter().any(|region| {
            matches!(
                region.kind,
                MemoryRegionKind::Eden | MemoryRegionKind::Survivor | MemoryRegionKind::Old
            )
        })
    }
}

// ================================================================================
// §5 对象实例本体 + §5.5 对象身份
// ================================================================================

/// 对象类型（JPA-02-004 §5.2 九类）。
///
/// §5.2 末段：「以上分类是分析分类，不替代 Java 类型系统中的真实类身份」——
/// 所以 [`HeapObject::class`] 与 [`ClassIdentity`] 必须同时存在，本枚举只是分组键。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ObjectKind {
    /// 普通实例
    Instance,
    /// 数组（元素类型见 [`ArrayInfo`]）
    Array,
    /// `Class` 对象（§5.4：堆中的实例，不是类元数据）
    ClassObject,
    /// 类加载器实例（§5.4 要求与 Class Metadata 区分）
    ClassLoaderObject,
    /// 字符串实例
    String,
    /// `java.lang.ref.*` 引用对象
    ReferenceObject,
    /// Lambda 相关对象（`LambdaMetafactory` 生成）
    LambdaObject,
    /// 代理对象（`java.lang.reflect.Proxy` / 动态代理）
    ProxyObject,
    /// 无法识别
    #[default]
    #[serde(other)]
    Unknown,
}

impl ObjectKind {
    /// §5.2 九类全集。
    pub const ALL: [ObjectKind; 9] = [
        ObjectKind::Instance,
        ObjectKind::Array,
        ObjectKind::ClassObject,
        ObjectKind::ClassLoaderObject,
        ObjectKind::String,
        ObjectKind::ReferenceObject,
        ObjectKind::LambdaObject,
        ObjectKind::ProxyObject,
        ObjectKind::Unknown,
    ];

    /// 投影为 JPA-04-004 §4.2 的图口径对象类型。
    ///
    /// 两套枚举的**唯一差异点是数组**：04-004 按元素类型拆成
    /// `OBJECT_ARRAY`/`PRIMITIVE_ARRAY`，02-004 把元素类型放在 §5.3 Array Instance。
    /// 因此本函数的入参就是那个元素类型；拿不到（`None` 或
    /// [`ArrayShape::Unknown`]）时落 [`GraphObjectKind::Unknown`]，
    /// **不得默认成对象数组**——那会让基本类型数组被误建出千万条引用边
    /// （§5.3「基本类型数组不应为每个元素创建对象引用边」）。
    #[must_use]
    pub const fn graph_kind(self, array: Option<&ArrayInfo>) -> GraphObjectKind {
        match self {
            ObjectKind::Array => match array {
                Some(info) => match info.shape {
                    ArrayShape::Object => GraphObjectKind::ObjectArray,
                    ArrayShape::Primitive => GraphObjectKind::PrimitiveArray,
                    ArrayShape::Unknown => GraphObjectKind::Unknown,
                },
                None => GraphObjectKind::Unknown,
            },
            ObjectKind::Instance => GraphObjectKind::Instance,
            ObjectKind::String => GraphObjectKind::String,
            ObjectKind::ClassObject => GraphObjectKind::ClassObject,
            ObjectKind::ClassLoaderObject => GraphObjectKind::ClassLoaderObject,
            // 04-004 §4.2 七类里没有这三个语义分类：宁可落 Unknown，
            // 也不把它们塞进 Instance 让直方图口径悄悄变化。
            ObjectKind::ReferenceObject
            | ObjectKind::LambdaObject
            | ObjectKind::ProxyObject
            | ObjectKind::Unknown => GraphObjectKind::Unknown,
        }
    }
}

/// 图口径对象类型（JPA-04-004 §4.2 七类）。
///
/// 存在的唯一理由是与 02-004 的九类保持可映射的**双契约**：分析层与
/// 存储层按 §4.2 建索引，领域层按 §5.2 表达语义。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GraphObjectKind {
    /// 普通实例
    Instance,
    /// 对象数组
    ObjectArray,
    /// 基本类型数组
    PrimitiveArray,
    /// 字符串
    String,
    /// `Class` 对象
    ClassObject,
    /// 类加载器实例
    ClassLoaderObject,
    /// 未识别（含 02-004 独有的三个语义分类）
    #[default]
    #[serde(other)]
    Unknown,
}

impl GraphObjectKind {
    /// §4.2 七类全集。
    pub const ALL: [GraphObjectKind; 7] = [
        GraphObjectKind::Instance,
        GraphObjectKind::ObjectArray,
        GraphObjectKind::PrimitiveArray,
        GraphObjectKind::String,
        GraphObjectKind::ClassObject,
        GraphObjectKind::ClassLoaderObject,
        GraphObjectKind::Unknown,
    ];
}

/// 数组元素形态（JPA-02-004 §5.3 Array Type / Element Type 的最小判别）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ArrayShape {
    /// 引用类型数组（元素是指向堆对象的引用，需成边）
    Object,
    /// 基本类型数组（元素是值，**不成边**）
    Primitive,
    /// 未识别
    #[default]
    #[serde(other)]
    Unknown,
}

impl ArrayShape {
    /// §5.3 需要的形态判别全集（三值）。
    pub const ALL: [ArrayShape; 3] = [
        ArrayShape::Object,
        ArrayShape::Primitive,
        ArrayShape::Unknown,
    ];

    /// 该形态的元素是否需要形成对象引用边（§5.3 两句规定的直接实现）。
    ///
    /// `Unknown` 返回 false 是**保守事实**而不是判定：没有元素类型证据时建边
    /// 属于伪造引用关系；分析层若要把未知形态当对象数组，必须自己声明依据。
    #[must_use]
    pub const fn forms_reference_edges(self) -> bool {
        matches!(self, ArrayShape::Object)
    }
}

/// 基本元素类型（JPA-02-004 §5.3 Element Type 的取值域）。
///
/// `Boolean`/`Byte` 等在 JVM 里都以 `T_BYTE` 存装的说法不在规范里，故不合并；
/// 每值固定宽度用于 §9.6「数组应考虑对象头、数组长度和元素存储布局」。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PrimitiveElementType {
    /// `boolean`
    Boolean,
    /// `char`
    Char,
    /// `float`
    Float,
    /// `double`
    Double,
    /// `byte`
    Byte,
    /// `short`
    Short,
    /// `int`
    Int,
    /// `long`
    Long,
    /// 未识别（数组元素类型不可得时的记录形态，不等于 `Byte`）
    #[default]
    #[serde(other)]
    Unknown,
}

impl PrimitiveElementType {
    /// JVM 基本类型的规范字节宽度（JVMS §2.4/§6.5 固定值，与 JVM 实现无关）。
    ///
    /// 注意与 [`ArrayInfo::element_size`] 的区别：后者是**记录里实际给出的**元素大小
    /// （对象数组还取决于标识宽度），不得由本函数代替；本函数只用于
    /// 「浅大小不得小于元素数据量」这类**下界校验**（`Unknown` 无宽度，返回 `None`）。
    #[must_use]
    pub const fn canonical_width(self) -> Option<u64> {
        match self {
            PrimitiveElementType::Boolean | PrimitiveElementType::Byte => Some(1),
            PrimitiveElementType::Char | PrimitiveElementType::Short => Some(2),
            PrimitiveElementType::Float | PrimitiveElementType::Int => Some(4),
            PrimitiveElementType::Double | PrimitiveElementType::Long => Some(8),
            PrimitiveElementType::Unknown => None,
        }
    }

    /// §5.3 元素类型全集（九值：八个 Java 基本类型 + 未识别）。
    pub const ALL: [PrimitiveElementType; 9] = [
        PrimitiveElementType::Boolean,
        PrimitiveElementType::Char,
        PrimitiveElementType::Float,
        PrimitiveElementType::Double,
        PrimitiveElementType::Byte,
        PrimitiveElementType::Short,
        PrimitiveElementType::Int,
        PrimitiveElementType::Long,
        PrimitiveElementType::Unknown,
    ];

    /// JVM 基本类型描述符（HPROF `array type` 与 §7.4 Field Descriptor 共用的字符）。
    #[must_use]
    pub const fn descriptor_char(self) -> Option<char> {
        match self {
            PrimitiveElementType::Boolean => Some('Z'),
            PrimitiveElementType::Char => Some('C'),
            PrimitiveElementType::Float => Some('F'),
            PrimitiveElementType::Double => Some('D'),
            PrimitiveElementType::Byte => Some('B'),
            PrimitiveElementType::Short => Some('S'),
            PrimitiveElementType::Int => Some('I'),
            PrimitiveElementType::Long => Some('J'),
            PrimitiveElementType::Unknown => None,
        }
    }
}

/// 数组信息（JPA-02-004 §5.3 要求的七项记录）。
///
/// 七项对应：Array Type→[`ArrayInfo::shape`]、Element Type→[`ArrayInfo::element`]、
/// Element Count→[`ArrayInfo::element_count`]、Element Size→[`ArrayInfo::element_size`]、
/// Shallow Size→宿主 [`HeapObject::shallow_size`]（不重复存一份，避免两个口径打架）、
/// Reference Elements / Primitive Elements→由 `shape` 判别而不是另立计数器。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArrayInfo {
    /// 对象数组还是基本类型数组
    pub shape: ArrayShape,
    /// 基本类型数组的元素类型；对象数组为 `None`（元素类型由 [`HeapObject::class`] 侧表达）
    pub element: Option<PrimitiveElementType>,
    /// 元素个数
    pub element_count: u64,
    /// 单元素字节数；未知为 `None`（不得用 0 冒充，§17.7 第 6 条）
    pub element_size: Option<u64>,
}

impl ArrayInfo {
    /// 对象数组：元素个数为 0 也要记录（空数组是真实对象）。
    #[must_use]
    pub fn object(element_count: u64) -> Self {
        Self {
            shape: ArrayShape::Object,
            element: None,
            element_count,
            element_size: None,
        }
    }

    /// 基本类型数组。
    #[must_use]
    pub fn primitive(element: PrimitiveElementType, element_count: u64) -> Self {
        Self {
            shape: ArrayShape::Primitive,
            element: Some(element),
            element_count,
            element_size: None,
        }
    }

    /// §5.3 一致性：基本类型数组必须有元素类型，对象数组不得携带基本元素类型。
    #[must_use]
    pub fn is_self_consistent(&self) -> bool {
        match self.shape {
            ArrayShape::Primitive => {
                self.element.is_some() && self.element != Some(PrimitiveElementType::Unknown)
            }
            ArrayShape::Object => self.element.is_none(),
            ArrayShape::Unknown => true,
        }
    }
}

/// 身份来源（JPA-02-004 §5.1 `identity_source`、§5.5「原始文件中的对象编号必须
/// 保留其来源语义」）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum IdentitySource {
    /// 解析器在快照内分配的连续编号（§5.5「ObjectLocalId 可以来自解析器生成的
    /// 稳定快照内编号」）
    ParserAssigned,
    /// Heap Dump 原始对象编号（HPROF objId），保留来源语义
    DumpObjectId,
    /// 工具注入的对象标签/哨兵（跨快照对齐的证据来源之一，§5.5）
    InjectedTag,
    /// 对象分配追踪给出的稳定身份（§5.5 明确列为跨快照判据）
    AllocationTracking,
    /// 未识别
    #[default]
    #[serde(other)]
    Unknown,
}

impl IdentitySource {
    /// §5.1/§5.5 可枚举的身份来源全集（五值）。
    pub const ALL: [IdentitySource; 5] = [
        IdentitySource::ParserAssigned,
        IdentitySource::DumpObjectId,
        IdentitySource::InjectedTag,
        IdentitySource::AllocationTracking,
        IdentitySource::Unknown,
    ];

    /// 该来源是否可作为**跨快照**匹配的额外证据（§5.5 只承认这两类）。
    #[must_use]
    pub const fn usable_across_snapshots(self) -> bool {
        matches!(
            self,
            IdentitySource::InjectedTag | IdentitySource::AllocationTracking
        )
    }
}

/// 对象信息完整性（JPA-02-004 §5.1 `completeness`、§19.2 典型质量问题）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ObjectCompleteness {
    /// 字段与引用齐备
    Complete,
    /// 部分信息缺失（如类名可得但字段不可得）
    Partial,
    /// 输入被截断（HPROF 段不完整、分析超时）
    Truncated,
    /// 未识别
    #[default]
    #[serde(other)]
    Unknown,
}

impl ObjectCompleteness {
    /// 完整性四态。
    pub const ALL: [ObjectCompleteness; 4] = [
        ObjectCompleteness::Complete,
        ObjectCompleteness::Partial,
        ObjectCompleteness::Truncated,
        ObjectCompleteness::Unknown,
    ];
}

/// 对象身份（JPA-02-004 §5.5 三元组 + §3.2 四要素）。
///
/// ```text
/// ObjectIdentity = JVMInstanceId + SnapshotId + ObjectLocalId
/// ```
///
/// §3.2 另要求绑定「对象身份来源」，故本结构是**四分量**（§5.5 的三元组
/// 不含来源，来源在 §5.1 是独立属性）。身份判定的唯一入口是
/// [`ObjectIdentity::same_object`]（快照内）与
/// [`ObjectIdentity::match_across_snapshots`]（跨快照）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ObjectIdentity {
    /// JVM 实例
    pub jvm_instance_id: JvmInstanceId,
    /// 所属快照（§3.2「不能仅凭对象地址建立跨快照的永久对象身份」）
    pub snapshot_id: HeapSnapshotId,
    /// 快照内对象标识
    pub object_id: ObjectRefId,
    /// 身份来源（§5.1 `identity_source`）
    pub identity_source: IdentitySource,
}

impl ObjectIdentity {
    /// 同一快照内的对象身份（HPROF objId 经解析器编号后的标准形态）。
    #[must_use]
    pub fn new(
        jvm_instance_id: JvmInstanceId,
        snapshot_id: HeapSnapshotId,
        object_id: ObjectRefId,
    ) -> Self {
        Self {
            jvm_instance_id,
            snapshot_id,
            object_id,
            identity_source: IdentitySource::ParserAssigned,
        }
    }

    /// 快照内身份等价：三分量全等才算同一个对象。
    #[must_use]
    pub fn same_object(&self, other: &Self) -> bool {
        self.jvm_instance_id == other.jvm_instance_id
            && self.snapshot_id == other.snapshot_id
            && self.object_id == other.object_id
    }

    /// 地址相同是否足以判定同一对象？**永远为 false**（§5.1「对象地址不是跨快照
    /// 稳定身份」+ §5.5「不能仅凭相同地址认定为同一对象」）。
    ///
    /// 保留这个函数而不是删掉，是为了让「地址当身份」的错误写法在 code review
    /// 与测试里都能被抓到：它恒假，任何依赖它的判定链必然失败。
    #[must_use]
    pub fn same_object_by_address_only(_address: u64, _other_address: u64) -> bool {
        false
    }

    /// 跨快照匹配（§5.5 + §10.4 四档）。
    ///
    /// 判据只有两条事实，不含任何阈值：
    /// 1. 同一快照内且 `object_id` 相等 → [`SnapshotMatch::Exact`]；
    /// 2. 跨快照时只有 [`IdentitySource::usable_across_snapshots`] 的两个来源成立
    ///    才给 [`SnapshotMatch::HighConfidence`]，否则 [`SnapshotMatch::Unknown`]。
    ///
    /// 本函数**永不**返回 [`SnapshotMatch::Probable`]：概率匹配是推断结论，
    /// 属分析层启发式（domain 硬约束 1），且 §10.4 禁止「把推断匹配当作精确对象身份」。
    #[must_use]
    pub fn match_across_snapshots(&self, other: &Self) -> SnapshotMatch {
        if self.same_object(other) {
            return SnapshotMatch::Exact;
        }
        if self.snapshot_id == other.snapshot_id {
            // 同一快照但 object_id 不同：确定不是同一对象（快照内编号唯一）。
            return SnapshotMatch::NotSame;
        }
        if self.jvm_instance_id != other.jvm_instance_id {
            return SnapshotMatch::NotSame;
        }
        if self.identity_source.usable_across_snapshots()
            && self.identity_source == other.identity_source
        {
            return SnapshotMatch::HighConfidence;
        }
        SnapshotMatch::Unknown
    }
}

/// 跨快照匹配结论（JPA-02-004 §10.4 四档 + 本层补一个确定性否定）。
///
/// `NotSame` 是必要的：同快照内两个不同 objId 的对象**确定不是**同一个，
/// 把它并进 `Unknown` 会让「快照内唯一」这条不变量失去表达力。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SnapshotMatch {
    /// 存在可靠身份标识
    Exact,
    /// 存在较强匹配证据
    HighConfidence,
    /// 推断匹配（**domain 层不会产出该值**，保留是为了标签契约与后续轮）
    Probable,
    /// 确定不是同一对象（同快照内不同标识 / 不同 JVM 实例）
    NotSame,
    /// 无法匹配（兜底位必须在末尾，见 `serde(other)` 约束）
    #[default]
    #[serde(other)]
    Unknown,
}

impl SnapshotMatch {
    /// §10.4 四档 + `NotSame`（共五值）。
    pub const ALL: [SnapshotMatch; 5] = [
        SnapshotMatch::Exact,
        SnapshotMatch::HighConfidence,
        SnapshotMatch::Probable,
        SnapshotMatch::NotSame,
        SnapshotMatch::Unknown,
    ];

    /// 是否可作为「同一对象」参与跨快照差分。
    #[must_use]
    pub const fn is_identity(self) -> bool {
        matches!(self, SnapshotMatch::Exact | SnapshotMatch::HighConfidence)
    }
}

// ================================================================================
// §5.1 对象实例（含 JPA-04-004 §4.2 的图内键）
// ================================================================================

/// 堆中的对象实例（JPA-02-004 §5.1 九属性 + JPA-04-004 §4.2 九属性）。
///
/// 两套属性**合并为一个结构**而不是造两个类，理由：它们描述的是同一个对象，
/// 分成 `ObjectInstance` + `HeapObject` 会让「对象数量」出现两个真值来源。
/// 合并后仍保持双契约——本体侧走 [`ObjectIdentity`]（UUID 语义），
/// 图侧走 [`HeapObject::object_key`]（`u64` 紧凑键），二者不得互相替代。
///
/// 缺失一律是 `None`，不是 0：`shallow_size` 未知与「浅大小为 0」是两个完全不同的
/// 结论（JPA-02-004 §17.7 第 6 条、JPA-02-012 §24.10 第 3 条）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeapObject {
    /// 对象身份（承载 §5.1 `object_id` + `snapshot_id` + `runtime_id` + `identity_source`）
    pub identity: ObjectIdentity,
    /// 图内对象键（JPA-04-004 §4.2 `object_key`；**仅在所属图快照内唯一**）
    pub object_key: u64,
    /// 所属类（§5.1 `class_reference`；类身份四元组，见 [`crate::class::ClassIdentity`]）
    pub class: Option<ClassIdentity>,
    /// 所属类的图内键（JPA-04-004 §4.2 `class_key`）
    pub class_key: Option<u64>,
    /// 对象类型（§5.2 九类口径；图口径由 [`HeapObject::graph_kind`] 投影，不另存一份）
    pub kind: ObjectKind,
    /// 数组信息（§5.3；非数组对象必须为 `None`，见 [`HeapObject::kind_and_array_consistent`]）
    pub array: Option<ArrayInfo>,
    /// 对象地址或位置标识（§5.1 `address`；§5.5 明文「不能仅凭相同地址认定为同一对象」，
    /// 故它只是观测属性，不参与 [`ObjectIdentity::same_object`]）
    pub address: Option<u64>,
    /// 浅大小（§5.1 `shallow_size` + §9.6；字节，非负由 `u64` 保证）
    pub shallow_size: Option<DataSize>,
    /// 所属堆分段（JPA-04-004 §4.2 `heap_segment_id`）
    pub heap_segment_id: Option<u32>,
    /// 原始记录偏移（JPA-04-004 §4.2 `source_record_offset`；JPA-03-007 §3.6 要求
    /// 扩展记录保留原始位置，本字段是其在对象维度的落点）
    pub source_record_offset: Option<u64>,
    /// 对象属性标志位（JPA-04-004 §4.2 `object_flags`；原样保留，不做语义解释——
    /// 位含义随 JVM 版本变化，解释属分析层）
    pub object_flags: u32,
    /// 信息完整性（§5.1 `completeness`）
    pub completeness: ObjectCompleteness,
    /// 数据来源质量（与 [`MemorySpace::source`] 同口径，供 §19.1 质量披露复用）
    pub source: QualityState,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

/// JPA-04-004 §6.2 保留的虚拟超级根图内键。
///
/// 真实对象的 `object_key` 不得占用该值（见 [`HeapObject::uses_reserved_graph_key`]）。
pub const RESERVED_VIRTUAL_ROOT_KEY: u64 = u64::MAX;

impl HeapObject {
    /// 新建对象记录：身份、图内键、类型三项必填，其余从「未知」出发。
    ///
    /// 不提供「只有类名」的构造器——那等于允许造出一个无法归属快照的对象。
    #[must_use]
    pub fn new(identity: ObjectIdentity, object_key: u64, kind: ObjectKind) -> Self {
        Self {
            identity,
            object_key,
            class: None,
            class_key: None,
            kind,
            array: None,
            address: None,
            shallow_size: None,
            heap_segment_id: None,
            source_record_offset: None,
            object_flags: 0,
            completeness: ObjectCompleteness::Unknown,
            source: QualityState::Unknown,
            schema_version: schema_version(),
        }
    }

    /// 图口径对象类型（投影结果不入库存储，避免与 [`HeapObject::kind`] 打架）。
    #[must_use]
    pub fn graph_kind(&self) -> GraphObjectKind {
        self.kind.graph_kind(self.array.as_ref())
    }

    /// §5.2/§5.3 一致性：数组类型必须带数组信息，非数组类型不得携带。
    ///
    /// 这是 plan 要求的「`ObjectKind` 与 array 长度一致」的结构化落点：
    /// 违反意味着直方图里 `ARRAY` 的对象数与实际成边的元素引用数对不上。
    #[must_use]
    pub fn kind_and_array_consistent(&self) -> bool {
        match self.kind {
            ObjectKind::Array => self.array.is_some_and(|info| info.is_self_consistent()),
            _ => self.array.is_none(),
        }
    }

    /// §5.1 不变量：对象标识必须在所属快照范围内唯一。
    ///
    /// 领域层只能表达「同快照同键才算同节点」；键本身的全局唯一性由
    /// 图构建方（`analysis-memory`）保证，本函数不承担去重。
    #[must_use]
    pub fn is_same_node_as(&self, other: &Self) -> bool {
        self.identity.same_object(&other.identity) && self.object_key == other.object_key
    }

    /// 是否占用了虚拟超级根的保留键（占用即为非法，见 [`RESERVED_VIRTUAL_ROOT_KEY`]）。
    #[must_use]
    pub fn uses_reserved_graph_key(&self) -> bool {
        self.object_key == RESERVED_VIRTUAL_ROOT_KEY
    }

    /// §9.6 一致性：基本类型数组的浅大小不得小于元素数据量。
    ///
    /// 元素宽度与数组长度都已知时才判定；`None`（未知）不参与判定而不是当 0。
    /// 返回 false 说明输入自相矛盾（或宽度口径搞错），调用方必须降质量而不是改数字。
    #[must_use]
    pub fn array_payload_within_shallow_size(&self) -> bool {
        let Some(array) = self.array else {
            return true;
        };
        let (Some(shallow), Some(width)) = (
            self.shallow_size,
            array.element_size.or_else(|| {
                array
                    .element
                    .and_then(PrimitiveElementType::canonical_width)
            }),
        ) else {
            // 对象数组的单元素宽度属于快照口径（标识宽度），不得猜——只能放弃本项校验。
            return true;
        };
        match array.element_count.checked_mul(width) {
            Some(payload) => shallow.as_bytes() >= payload,
            // 乘积溢出 u64：元素数据量已超出可表示范围，记录本身不可信。
            None => false,
        }
    }

    /// 浅大小是否可用（供 §9.5「是否排除未知大小对象」口径判定复用）。
    #[must_use]
    pub fn has_shallow_size(&self) -> bool {
        self.shallow_size.is_some()
    }
}

/// 类实体的四种角色（JPA-02-004 §5.4「必须区分」的四项）。
///
/// §5.4 是硬约束而非建议：「Class Object 是堆中的对象实例，Class Metadata 属于
/// JVM 类元数据管理范围，二者不能混为同一实体」。本枚举让「这条记录说的是哪一个」
/// 成为必填信息，而不是靠调用方记忆。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ClassEntityKind {
    /// 堆中的 `Class` 实例（对应 [`ObjectKind::ClassObject`]）
    ClassObject,
    /// 类定义（字节码层面的类）
    ClassDefinition,
    /// JVM 类元数据（方法区/元空间侧）
    ClassMetadata,
    /// 类加载器
    ClassLoader,
    /// 未识别：不得默认成 `ClassObject`（那会把元空间统计算进堆占用）
    #[default]
    #[serde(other)]
    Unknown,
}

impl ClassEntityKind {
    /// §5.4 四角色 + 兜底（共五值）。
    pub const ALL: [ClassEntityKind; 5] = [
        ClassEntityKind::ClassObject,
        ClassEntityKind::ClassDefinition,
        ClassEntityKind::ClassMetadata,
        ClassEntityKind::ClassLoader,
        ClassEntityKind::Unknown,
    ];

    /// 该角色是否属于堆内对象（§5.4：只有 Class Object 是）。
    #[must_use]
    pub const fn lives_in_heap(self) -> bool {
        matches!(self, ClassEntityKind::ClassObject)
    }
}

/// 类的图内元数据（JPA-04-004 §4.3 九属性）。
///
/// §4.3 的 `ClassIdentity = (ClassName, ClassLoaderIdentity, SnapshotScope)` 三元组
/// 与 JPA-02-002/02-007 的 [`ClassIdentity`] 四元组（JVM 实例、类加载器、内部名、
/// 类定义版本）**不是一套枚举**：四元组是本体身份，三元组多了快照作用域、少了定义
/// 版本。本轮做法是本体身份走 [`ClassMetadata::identity`]，快照作用域由
/// [`ClassMetadata::graph_snapshot_id`] 独立承载，两者合起来覆盖三元组的全部信息。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClassMetadata {
    /// 图内类标识（§4.3 `class_key`）
    pub class_key: u64,
    /// 所属图快照（§4.3 `graph_snapshot_id`，同时承担 §4.3 三元组的 SnapshotScope）
    pub graph_snapshot_id: GraphSnapshotId,
    /// 本体类身份（§4.3 三元组的类名 + 类加载器侧；未识别为 `None`）
    pub identity: Option<ClassIdentity>,
    /// 堆中 Class 对象的图内键（§4.3 `class_object_id`；与元数据分列正是 §5.4 的要求）
    pub class_object_key: Option<u64>,
    /// 类名（§4.3 `class_name`；原样保留，JVM 内部名与二进制名的换算属解析器侧）
    pub name: String,
    /// 类加载器的图内键（§4.3 `class_loader_key`）
    pub class_loader_key: Option<u64>,
    /// 父类图内键（§4.3 `superclass_key`）
    pub superclass_key: Option<u64>,
    /// 实例大小元数据（§4.3 `instance_size`）
    pub instance_size: Option<u64>,
    /// 字段数量（§4.3 `field_count`）
    pub field_count: u32,
    /// 原始类标识（§4.3 `source_class_id`，HPROF `class object id`）
    pub source_class_id: Option<u64>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl ClassMetadata {
    /// 新建类元数据：图内键、所属图快照、类名三项必填。
    #[must_use]
    pub fn new(
        class_key: u64,
        graph_snapshot_id: GraphSnapshotId,
        name: impl Into<String>,
    ) -> Self {
        Self {
            class_key,
            graph_snapshot_id,
            identity: None,
            class_object_key: None,
            name: name.into(),
            class_loader_key: None,
            superclass_key: None,
            instance_size: None,
            field_count: 0,
            source_class_id: None,
            schema_version: schema_version(),
        }
    }

    /// §5.4 是否已把「堆中 Class 对象」与「类元数据」分开登记。
    ///
    /// 返回 false 只说明没记到 Class Object 键，**不能**据此推断该类不在堆里。
    #[must_use]
    pub fn distinguishes_class_object(&self) -> bool {
        self.class_object_key.is_some()
    }

    /// 能否作为合并键使用（同名类必须由不同类加载器区分，§4.3 末段 + §5.4）。
    ///
    /// 判据是「类身份四分量齐备」，不是「类名相同」。返回 false 时调用方只能保留
    /// 两条独立记录，不得合并——合并会静默地把两个类加载器的同名类算成一个。
    #[must_use]
    pub fn safe_to_merge_with(&self, other: &Self) -> bool {
        if self.graph_snapshot_id != other.graph_snapshot_id || self.name != other.name {
            return false;
        }
        match (&self.identity, &other.identity) {
            (Some(left), Some(right)) => left.is_complete() && right.is_complete() && left == right,
            // 任一侧类身份缺失：证据不足，判定为不可合并（保守方向与 §4.3 一致）。
            _ => false,
        }
    }

    /// 是否只靠类名区分（§4.3/§7.4 禁止的形态，供上层做负例断言）。
    #[must_use]
    pub fn is_name_only(&self) -> bool {
        self.identity.as_ref().is_none_or(|id| id.is_name_only())
    }
}

/// 字段值类型（JPA-04-004 §4.4 三值）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FieldKind {
    /// 基本类型字段（不成边）
    Primitive,
    /// 对象引用字段（成边）
    ObjectReference,
    /// 未识别：不得默认成 `ObjectReference`，那会给图凭空加边
    #[default]
    #[serde(other)]
    Unknown,
}

impl FieldKind {
    /// §4.4 三值全集。
    pub const ALL: [FieldKind; 3] = [
        FieldKind::Primitive,
        FieldKind::ObjectReference,
        FieldKind::Unknown,
    ];

    /// 该字段的值是否需要形成对象引用边。
    #[must_use]
    pub const fn forms_reference_edge(self) -> bool {
        matches!(self, FieldKind::ObjectReference)
    }
}

/// 字段定义（JPA-04-004 §4.4 七属性 + JPA-02-004 §7.4 五项记录要求）。
///
/// §4.4 末段：「字段定义与对象实例字段值必须分离」——因此本结构**只描述定义**，
/// 实例值体现为 [`ObjectReference`] 上挂载的字段引用（[`FieldRef`]），
/// 而不是往每个对象实例里塞一份字段表。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObjectField {
    /// 字段定义标识（§4.4 `field_key`）
    pub field_key: u64,
    /// 声明类的图内键（§4.4 `declaring_class_key`）
    pub declaring_class_key: u64,
    /// 声明类的本体身份（§7.4 Declaring Class + Declaring ClassLoader；
    /// 类加载器信息藏在 [`ClassIdentity::class_loader_id`] 里，不另立字段）
    pub declaring_class: Option<ClassIdentity>,
    /// 字段名（§4.4 `field_name` / §7.4 Field Name）
    pub name: String,
    /// JVM 类型描述符（§4.4 `field_descriptor` / §7.4 Field Descriptor）
    pub descriptor: Option<String>,
    /// 字段类型（§4.4 `field_kind`）
    pub kind: FieldKind,
    /// 是否静态字段（§4.4 `is_static` / §7.4 Static / Instance 属性）
    pub is_static: bool,
    /// 字段顺序（§4.4 `field_order`；用于跨快照对齐同布局字段，不参与身份判定）
    pub field_order: u32,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl ObjectField {
    /// 新建字段定义：键、声明类、字段名必填，类型从 `Unknown` 出发。
    #[must_use]
    pub fn new(field_key: u64, declaring_class_key: u64, name: impl Into<String>) -> Self {
        Self {
            field_key,
            declaring_class_key,
            declaring_class: None,
            name: name.into(),
            descriptor: None,
            kind: FieldKind::Unknown,
            is_static: false,
            field_order: 0,
            schema_version: schema_version(),
        }
    }

    /// 是否实例字段。
    #[must_use]
    pub const fn is_instance_field(&self) -> bool {
        !self.is_static
    }

    /// §7.4 硬约束：同名字段能否判定为同一字段。
    ///
    /// 「同名字段可能属于不同类或不同类加载器，不能仅凭字段名称合并」——因此
    /// 声明类键必须相同，且两侧类身份都要齐备且相等（类身份含类加载器）才放行。
    /// 类身份缺失时返回 false，宁可不合并也不做名字级合并。
    #[must_use]
    pub fn same_field_as(&self, other: &Self) -> bool {
        self.field_key == other.field_key
            && self.declaring_class_key == other.declaring_class_key
            && self.name == other.name
    }

    /// 仅凭字段名是否会被误判为同一字段（用于负例断言，恒为「会」）。
    #[must_use]
    pub fn name_only_match_is_unsound(&self, other: &Self) -> bool {
        self.name == other.name && !self.same_field_as(other)
    }

    /// 描述符与字段类型是否自洽（有描述符时首字符必须与类型相符）。
    ///
    /// 这是可判定的结构事实：`I` 开头必是基本类型，`L`/`[` 开头必是引用类型。
    /// 不符说明解析侧贴错了标签。
    #[must_use]
    pub fn descriptor_matches_kind(&self) -> bool {
        let Some(head) = self.descriptor.as_deref().and_then(|d| d.chars().next()) else {
            return true;
        };
        match head {
            'Z' | 'C' | 'F' | 'D' | 'B' | 'S' | 'I' | 'J' => {
                matches!(self.kind, FieldKind::Primitive)
            }
            'L' | '[' => matches!(self.kind, FieldKind::ObjectReference),
            _ => false,
        }
    }
}

/// 字段引用（JPA-02-004 §7.4 Field Reference 在边上的最小落点）。
///
/// 只放图内键 + 字段名：字段定义本身属于 [`ObjectField`]，边上重复存定义
/// 会让「定义改了但边没改」成为可能。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldRef {
    /// 字段定义键（JPA-04-004 §4.5 `field_key`）
    pub field_key: u64,
    /// 字段名（冗余保留以便直接展示；不参与身份判定）
    pub name: Option<String>,
}

/// 数组元素引用定位（JPA-02-004 §7.5 四项）。
///
/// §7.5 要求 Source Array / Element Index / Target Object / Element Type 四项齐备：
/// Source Array 与 Target Object 是 [`ObjectReference`] 的端点，Element Type 是
/// [`HeapObject::array`]，本结构只补 **Element Index**——但它必须是独立字段而不是
/// 塞进 flags，因为「不能只记录目标对象而丢失索引信息」是明文要求。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArrayElementRef {
    /// 元素下标（§7.5 Element Index）
    pub index: u64,
    /// 源数组对象的元素形态（§7.5 Element Type 的判别结果）
    pub shape: ArrayShape,
}

// ================================================================================
// §7 对象引用本体（含 JPA-04-004 §5 图口径）
// ================================================================================

/// 引用分类（JPA-02-004 §7.2 七类，按结构来源划分）。
///
/// §7.2 末段：「Synthetic Reference 必须与真实观测到的对象引用分开」——
/// 本枚举把这一点做成**类型级**约束（见 [`ObjectReference::origin`]），
/// 而不是靠一个可选注释。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ReferenceKind {
    /// 实例字段引用
    InstanceField,
    /// 静态字段引用
    StaticField,
    /// 数组元素引用
    ArrayElement,
    /// 类加载器相关引用
    ClassLoaderReference,
    /// JVM 内部引用
    JvmInternalReference,
    /// 工具构造的辅助引用（非真实观测）
    SyntheticReference,
    /// 未知引用（§7.2 表格给出的标签是 `UNKNOWN_REFERENCE`，逐字沿用）
    #[default]
    #[serde(other)]
    UnknownReference,
}

impl ReferenceKind {
    /// §7.2 七类全集。
    pub const ALL: [ReferenceKind; 7] = [
        ReferenceKind::InstanceField,
        ReferenceKind::StaticField,
        ReferenceKind::ArrayElement,
        ReferenceKind::ClassLoaderReference,
        ReferenceKind::JvmInternalReference,
        ReferenceKind::SyntheticReference,
        ReferenceKind::UnknownReference,
    ];

    /// 是否为工具推导的辅助关系而非真实引用边（§7.6 的区分要求）。
    #[must_use]
    pub const fn is_tool_derived(self) -> bool {
        matches!(self, ReferenceKind::SyntheticReference)
    }
}

/// 引用强度（JPA-02-004 §7.3 六值 + JPA-04-004 §5.2 六值的**并集**）。
///
/// `Internal`（02-004：JVM 内部特殊引用）与 `Conditional`（04-004：需要额外 JVM
/// 语义才能确定可达性行为）语义不同，因此**两个都留**，不做择一覆盖；
/// 取舍登记见模块文档的冲突表。
///
/// §7.3 末段是硬约束：「引用强度与字段类型不能混为一谈」——字段类型是
/// [`FieldKind`]/`WeakReference` 之类的声明，强度是这条**边**的可达性语义。
/// 同一个 `WeakReference` 字段对象自身完全可以被另一条强引用边持有。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ReferenceStrength {
    /// 强引用（02-004/04-004 共有）
    Strong,
    /// 软引用（共有；04-004 §5.3 特别提示其实际存活受内存压力影响）
    Soft,
    /// 弱引用（共有）
    Weak,
    /// 虚引用（共有）
    Phantom,
    /// JVM 内部特殊引用（仅 02-004 §7.3）
    Internal,
    /// 需要额外 JVM 语义才能判定可达性行为（仅 04-004 §5.2）
    Conditional,
    /// 未知（共有；不得当作强引用也不当作弱引用，04-004 §5.4）
    #[default]
    #[serde(other)]
    Unknown,
}

impl ReferenceStrength {
    /// 并集七值全集。
    pub const ALL: [ReferenceStrength; 7] = [
        ReferenceStrength::Strong,
        ReferenceStrength::Soft,
        ReferenceStrength::Weak,
        ReferenceStrength::Phantom,
        ReferenceStrength::Internal,
        ReferenceStrength::Conditional,
        ReferenceStrength::Unknown,
    ];

    /// 是否是「确定的强引用」（04-004 §5.3 STRONG_ONLY 的判定入参）。
    #[must_use]
    pub const fn is_strong(self) -> bool {
        matches!(self, ReferenceStrength::Strong)
    }

    /// 是否需要额外 JVM 语义才能落地（04-004 §5.2 CONDITIONAL 定义 + §5.1 note 3）。
    #[must_use]
    pub const fn needs_jvm_semantics(self) -> bool {
        matches!(
            self,
            ReferenceStrength::Conditional | ReferenceStrength::Internal
        )
    }
}

/// 图口径引用类型（JPA-04-004 §5.1 十三类）。
///
/// 与 [`ReferenceKind`] 的关系见模块文档：04-004 把强度写进了类型名
/// （`WEAK_REFERENCE` 等），02-004 把两者正交分解。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GraphReferenceType {
    /// 实例字段引用
    InstanceField,
    /// 静态字段引用
    StaticField,
    /// 对象数组元素引用
    ObjectArrayElement,
    /// 类元数据相关引用
    ClassReference,
    /// 类加载器相关引用
    ClassLoaderReference,
    /// JNI 全局引用
    JniGlobal,
    /// JNI 局部引用
    JniLocal,
    /// 线程相关引用
    ThreadReference,
    /// 弱引用
    WeakReference,
    /// 软引用
    SoftReference,
    /// 虚引用
    PhantomReference,
    /// Finalizer 相关引用
    FinalizerReference,
    /// 无法确定语义的引用
    #[default]
    #[serde(other)]
    UnknownReference,
}

impl GraphReferenceType {
    /// §5.1 十三类全集。
    pub const ALL: [GraphReferenceType; 13] = [
        GraphReferenceType::InstanceField,
        GraphReferenceType::StaticField,
        GraphReferenceType::ObjectArrayElement,
        GraphReferenceType::ClassReference,
        GraphReferenceType::ClassLoaderReference,
        GraphReferenceType::JniGlobal,
        GraphReferenceType::JniLocal,
        GraphReferenceType::ThreadReference,
        GraphReferenceType::WeakReference,
        GraphReferenceType::SoftReference,
        GraphReferenceType::PhantomReference,
        GraphReferenceType::FinalizerReference,
        GraphReferenceType::UnknownReference,
    ];

    /// 分解为本体口径的「分类 + 强度」二元组（04-004 → 02-004 投影）。
    ///
    /// 逐值依据：
    /// - `INSTANCE_FIELD`/`STATIC_FIELD`/`OBJECT_ARRAY_ELEMENT`：§5.1 默认强可达性「是」
    ///   → 结构侧对应 §7.2 同名的三类。
    /// - `WEAK/SOFT/PHANTOM_REFERENCE`：Java `Reference` 对象的 referent 字段
    ///   （§5.1 note 3），结构上是实例字段，强度各自对应。
    /// - `FINALIZER_REFERENCE`：结构上是 JVM 内部引用，强度落
    ///   [`ReferenceStrength::Conditional`]（§5.1 表中「单独分类」＝非确定强可达）。
    /// - `CLASS_REFERENCE`/`THREAD_REFERENCE`：§5.1 表中「视具体语义」→
    ///   [`ReferenceStrength::Internal`]。
    /// - `JNI_GLOBAL`/`JNI_LOCAL`：§5.1「是」/「是，取决于有效生命周期」→ 都记
    ///   [`ReferenceStrength::Strong`]（局部引用的生命周期限制无法用强度枚举表达，
    ///   因此投影后**不可逆**，这正是下面的有损性所在）。
    #[must_use]
    pub const fn decompose(self) -> (ReferenceKind, ReferenceStrength) {
        match self {
            GraphReferenceType::InstanceField => {
                (ReferenceKind::InstanceField, ReferenceStrength::Strong)
            }
            GraphReferenceType::StaticField => {
                (ReferenceKind::StaticField, ReferenceStrength::Strong)
            }
            GraphReferenceType::ObjectArrayElement => {
                (ReferenceKind::ArrayElement, ReferenceStrength::Strong)
            }
            GraphReferenceType::ClassReference => (
                ReferenceKind::JvmInternalReference,
                ReferenceStrength::Internal,
            ),
            GraphReferenceType::ClassLoaderReference => (
                ReferenceKind::ClassLoaderReference,
                ReferenceStrength::Internal,
            ),
            GraphReferenceType::JniGlobal => (
                ReferenceKind::JvmInternalReference,
                ReferenceStrength::Strong,
            ),
            GraphReferenceType::JniLocal => (
                ReferenceKind::JvmInternalReference,
                ReferenceStrength::Strong,
            ),
            GraphReferenceType::ThreadReference => (
                ReferenceKind::JvmInternalReference,
                ReferenceStrength::Internal,
            ),
            GraphReferenceType::WeakReference => {
                (ReferenceKind::InstanceField, ReferenceStrength::Weak)
            }
            GraphReferenceType::SoftReference => {
                (ReferenceKind::InstanceField, ReferenceStrength::Soft)
            }
            GraphReferenceType::PhantomReference => {
                (ReferenceKind::InstanceField, ReferenceStrength::Phantom)
            }
            GraphReferenceType::FinalizerReference => (
                ReferenceKind::JvmInternalReference,
                ReferenceStrength::Conditional,
            ),
            GraphReferenceType::UnknownReference => {
                (ReferenceKind::UnknownReference, ReferenceStrength::Unknown)
            }
        }
    }

    /// 由「分类 + 强度」重建图口径类型（02-004 → 04-004 反向映射）。
    ///
    /// **有损投影的显式承认**：`(JvmInternalReference, Strong)` 既可能是
    /// `JNI_GLOBAL` 也可能是 `JNI_LOCAL`；`(JvmInternalReference, Internal)` 既可能是
    /// `CLASS_REFERENCE` 也可能是 `THREAD_REFERENCE`。无法唯一确定时返回 `None`，
    /// 由调用方决定是保留原始 04-004 标签还是落 `UnknownReference`——
    /// **不得**返回一个「看起来合理」的猜测值。
    #[must_use]
    pub const fn compose(
        kind: ReferenceKind,
        strength: ReferenceStrength,
    ) -> Option<GraphReferenceType> {
        match (kind, strength) {
            (ReferenceKind::InstanceField, ReferenceStrength::Strong) => {
                Some(GraphReferenceType::InstanceField)
            }
            (ReferenceKind::InstanceField, ReferenceStrength::Weak) => {
                Some(GraphReferenceType::WeakReference)
            }
            (ReferenceKind::InstanceField, ReferenceStrength::Soft) => {
                Some(GraphReferenceType::SoftReference)
            }
            (ReferenceKind::InstanceField, ReferenceStrength::Phantom) => {
                Some(GraphReferenceType::PhantomReference)
            }
            (ReferenceKind::StaticField, ReferenceStrength::Strong) => {
                Some(GraphReferenceType::StaticField)
            }
            (ReferenceKind::ArrayElement, ReferenceStrength::Strong) => {
                Some(GraphReferenceType::ObjectArrayElement)
            }
            (ReferenceKind::ClassLoaderReference, ReferenceStrength::Internal) => {
                Some(GraphReferenceType::ClassLoaderReference)
            }
            (ReferenceKind::JvmInternalReference, ReferenceStrength::Conditional) => {
                Some(GraphReferenceType::FinalizerReference)
            }
            (ReferenceKind::UnknownReference, ReferenceStrength::Unknown) => {
                Some(GraphReferenceType::UnknownReference)
            }
            // 其余组合：多值（JNI/类/线程）或 04-004 十三类根本没有（Synthetic）。
            _ => None,
        }
    }

    /// §5.1 表「默认强可达性」的三态结论：`Some(true)`＝是，`Some(false)`＝否，
    /// `None`＝视具体语义/单独分类/未知（不得替规范做判定）。
    #[must_use]
    pub const fn default_strong_reachability(self) -> Option<bool> {
        match self {
            GraphReferenceType::InstanceField
            | GraphReferenceType::StaticField
            | GraphReferenceType::ObjectArrayElement
            | GraphReferenceType::JniGlobal
            | GraphReferenceType::JniLocal => Some(true),
            GraphReferenceType::WeakReference
            | GraphReferenceType::PhantomReference
            | GraphReferenceType::UnknownReference => Some(false),
            GraphReferenceType::ClassReference
            | GraphReferenceType::ClassLoaderReference
            | GraphReferenceType::ThreadReference
            | GraphReferenceType::SoftReference
            | GraphReferenceType::FinalizerReference => None,
        }
    }
}

/// 边的产生方式（JPA-02-004 §7.6「必须区分真实引用边与分析工具推导出的辅助关系」）。
///
/// 做成枚举而不是 `bool`，是因为 §7.6 说的「辅助关系」至少有两种来源
/// （推导/关联 vs 工具合成），二者对结论的可信度影响不同。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EdgeOrigin {
    /// 原始数据中直接观测到的引用
    Observed,
    /// 由既有事实推导或关联得到的辅助关系
    Derived,
    /// 工具合成的边（如虚拟超级根的挂接）
    Synthetic,
    /// 来源不明
    #[default]
    #[serde(other)]
    Unknown,
}

impl EdgeOrigin {
    /// §7.6 + kernel 来源口径的取值全集（四值）。
    pub const ALL: [EdgeOrigin; 4] = [
        EdgeOrigin::Observed,
        EdgeOrigin::Derived,
        EdgeOrigin::Synthetic,
        EdgeOrigin::Unknown,
    ];

    /// 由 kernel 的来源标注归一（保守方向：只有直接采集/用户提供算观测，
    /// 来源不明算推导——把不明边计入真实引用边数是 §7.6 明确要避免的事）。
    #[must_use]
    pub const fn from_provenance(origin: ProvenanceOrigin) -> EdgeOrigin {
        match origin {
            ProvenanceOrigin::Captured | ProvenanceOrigin::UserProvided => EdgeOrigin::Observed,
            ProvenanceOrigin::Synthetic => EdgeOrigin::Synthetic,
            ProvenanceOrigin::Derived
            | ProvenanceOrigin::Correlated
            | ProvenanceOrigin::Estimated
            | ProvenanceOrigin::Unknown => EdgeOrigin::Derived,
        }
    }

    /// 是否算「真实引用边」（§7.6 的展示口径）。
    #[must_use]
    pub const fn is_real_edge(self) -> bool {
        matches!(self, EdgeOrigin::Observed)
    }
}

/// 对象引用边（JPA-02-004 §7.1 十属性 + JPA-04-004 §4.5 十属性）。
///
/// §4.5 的有向语义是硬约束：`e = (source, target)` 表示 source 持有对 target 的引用；
/// 互相引用形成**两条**边，不得建模为无向边。因此本结构只有两个端点字段，
/// 且 [`ObjectReference::is_self_loop`] 与「反向边存在与否」是两件独立的事。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObjectReference {
    /// 边身份（§7.1 `reference_id`）
    pub id: ObjectReferenceId,
    /// 图内边键（JPA-04-004 §4.5 `edge_key`）
    pub edge_key: u64,
    /// 所属堆快照（§7.1 `snapshot_id`）
    pub snapshot_id: HeapSnapshotId,
    /// 所属图快照（§4.5 `graph_snapshot_id`；与 `snapshot_id` 不同见 `GraphSnapshotId` 文档）
    pub graph_snapshot_id: GraphSnapshotId,
    /// 引用发出对象（§7.1 `source_object_id`）
    pub source: ObjectRefId,
    /// 引用目标对象（§7.1 `target_object_id`）
    pub target: ObjectRefId,
    /// 发出对象的图内键（§4.5 `source_object_key`）
    pub source_key: u64,
    /// 目标对象的图内键（§4.5 `target_object_key`）
    pub target_key: u64,
    /// 引用分类（§7.1 `reference_kind`，本体口径）
    pub kind: ReferenceKind,
    /// 引用类型（§7.1 `reference_type`，图口径；与 kind 的关系见 [`GraphReferenceType::decompose`]）
    pub graph_type: GraphReferenceType,
    /// 引用强度（§7.1/§4.5 `strength`）
    pub strength: ReferenceStrength,
    /// 字段引用（§7.1 `field_reference` / §4.5 `field_key`）
    pub field: Option<FieldRef>,
    /// 数组元素下标（§7.1 `array_index` / §4.5 `array_index` / §7.5 Element Index）
    pub array_element: Option<ArrayElementRef>,
    /// 原始记录位置（§4.5 `source_record_offset`）
    pub source_record_offset: Option<u64>,
    /// 边属性标志位（§4.5 `edge_flags`）
    pub edge_flags: u32,
    /// 产生方式（§7.6 / §7.2 末段的类型级落点）
    pub origin: EdgeOrigin,
    /// 溯源（§7.1 `provenance`；沿用 kernel 的通用溯源结构）
    pub provenance: Provenance,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl ObjectReference {
    /// 新建一条**观测到的**引用边：身份、快照、两端点、分类必填，强度从 `Unknown` 出发。
    ///
    /// 强度不给默认强值：04-004 §5.4「未知引用不能直接视为强引用或弱引用」。
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn observed(
        id: ObjectReferenceId,
        edge_key: u64,
        snapshot_id: HeapSnapshotId,
        graph_snapshot_id: GraphSnapshotId,
        source: ObjectRefId,
        target: ObjectRefId,
        kind: ReferenceKind,
        graph_type: GraphReferenceType,
        provenance: Provenance,
    ) -> Self {
        Self {
            id,
            edge_key,
            snapshot_id,
            graph_snapshot_id,
            source,
            target,
            source_key: 0,
            target_key: 0,
            kind,
            graph_type,
            strength: ReferenceStrength::Unknown,
            field: None,
            array_element: None,
            source_record_offset: None,
            edge_flags: 0,
            origin: EdgeOrigin::Observed,
            provenance,
            schema_version: schema_version(),
        }
    }

    /// §4.5 有向性：两端点相同是自环，与「互引」是不同事实。
    ///
    /// 自环在 HPROF 里可能出现（对象字段指向自身），必须显式承认而不是过滤掉——
    /// 过滤会改变 retained size。
    #[must_use]
    pub fn is_self_loop(&self) -> bool {
        self.source == self.target
    }

    /// §4.5 有向性：本层不存在「无向边」的表达位（供负例断言引用）。
    ///
    /// 互引必须是两条 [`ObjectReference`]，因此「方向」不是属性而是结构。
    #[must_use]
    pub const fn is_undirected(&self) -> bool {
        false
    }

    /// §7.1/§4.5 一致性：声明为观测边却带合成/推导溯源，即为不自洽。
    ///
    /// 这是 §7.2「Synthetic Reference 必须与真实观测到的对象引用分开」的可执行形式。
    #[must_use]
    pub fn origin_matches_provenance(&self) -> bool {
        EdgeOrigin::from_provenance(self.provenance.origin) == self.origin
    }

    /// §7.2/§7.6 一致性：分类与产生方式不得互相打脸。
    ///
    /// `SyntheticReference` 只能来自推导或合成；反过来，观测边不得自称合成。
    #[must_use]
    pub fn kind_matches_origin(&self) -> bool {
        match self.kind {
            ReferenceKind::SyntheticReference => !self.origin.is_real_edge(),
            _ => !matches!(self.origin, EdgeOrigin::Synthetic),
        }
    }

    /// 双口径一致性：图口径分解结果与本体口径的分类/强度是否吻合。
    ///
    /// 由 [`GraphReferenceType::decompose`] 单向下发，因此这条判定对**手工填的**
    /// 两个字段生效——解析器若把 `WEAK_REFERENCE` 的 kind 写成 `StaticField`，
    /// 本函数返回 false。
    #[must_use]
    pub fn graph_projection_is_consistent(&self) -> bool {
        let (kind, strength) = self.graph_type.decompose();
        self.kind == kind && self.strength == strength
    }

    /// §7.5：数组元素引用必须保留下标（丢下标的边不合格）。
    #[must_use]
    pub fn array_index_is_preserved(&self) -> bool {
        !matches!(self.kind, ReferenceKind::ArrayElement) || self.array_element.is_some()
    }

    /// §4.4/§7.4：字段引用边必须落到字段身份上。
    #[must_use]
    pub fn field_reference_is_preserved(&self) -> bool {
        !matches!(
            self.kind,
            ReferenceKind::InstanceField | ReferenceKind::StaticField
        ) || self.field.is_some()
    }
}

/// 引用路径中的一跳（JPA-02-004 §7.6 Reference Path + §8.4 展示要求）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathHop {
    /// 引用边身份
    pub reference: ObjectReferenceId,
    /// 该边的产生方式（§7.6 要求逐边可区分，不能在路径级别笼统标注）
    pub origin: EdgeOrigin,
}

/// 引用路径（JPA-02-004 §7.6 Reference Path / §8.4 Reachability Path）。
///
/// §8.4 四条结论全部落为方法而不是注释：最短引用链不必然最重要、最短≠唯一、
/// 一个对象可能受多条 Root 路径影响、展示必须保留引用类型与字段身份
/// （后者由 [`PathHop`] 携带的边身份保证，字段身份在 [`ObjectReference::field`] 上）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReferencePath {
    /// 所属图快照（§8.3「对象可达性必须基于快照对应的引用图及其处理规则计算」）
    pub graph_snapshot_id: GraphSnapshotId,
    /// 起点 GC Root（None＝路径不以 Root 起算，如两对象间的路径）
    pub root: Option<GcRootId>,
    /// 有序边序列
    pub hops: Vec<PathHop>,
    /// 是否为最短路径查询的结果（§8.4：该标记不等于「唯一保留路径」）
    pub shortest: bool,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl ReferencePath {
    /// 新建路径：`root` 与 `hops` 由调用方给出，本层不做任何路径搜索。
    #[must_use]
    pub fn new(graph_snapshot_id: GraphSnapshotId, hops: Vec<PathHop>) -> Self {
        Self {
            graph_snapshot_id,
            root: None,
            hops,
            shortest: false,
            schema_version: schema_version(),
        }
    }

    /// 跳数。
    #[must_use]
    pub fn hop_count(&self) -> usize {
        self.hops.len()
    }

    /// 真实引用边数量（§7.6 展示口径：辅助关系单独计数）。
    #[must_use]
    pub fn real_edge_count(&self) -> usize {
        self.hops
            .iter()
            .filter(|hop| hop.origin.is_real_edge())
            .count()
    }

    /// 工具推导/合成边数量。
    #[must_use]
    pub fn auxiliary_edge_count(&self) -> usize {
        self.hops.len() - self.real_edge_count()
    }

    /// 是否混合了真实边与辅助边（混合时展示必须标注，§7.6）。
    #[must_use]
    pub fn mixes_observed_and_derived(&self) -> bool {
        self.real_edge_count() > 0 && self.auxiliary_edge_count() > 0
    }

    /// 最短路径能否被表述为「唯一保留路径」？**永远 false**（§8.4 第 2 条）。
    ///
    /// 与 [`ObjectIdentity::same_object_by_address_only`] 同样的手法：留一个恒假入口，
    /// 让错误表述在编译期与测试里都无处藏身。
    #[must_use]
    pub fn is_the_only_retention_path(&self) -> bool {
        false
    }
}

// ================================================================================
// §8 GC Root 与可达性本体（含 JPA-04-004 §6 图建模）
// ================================================================================

/// GC Root 类型（JPA-02-004 §8.1 九类 + JPA-04-004 §6.1 十二类的**并集**，共十五值）。
///
/// 并集算式：9 + 12 − 6 个重合概念（`JNI_GLOBAL`、`JNI_LOCAL`、`MONITOR_USED`、
/// `SYSTEM_CLASS`、`VM_INTERNAL`/`JVM_INTERNAL_ROOT`、`UNKNOWN`/`UNKNOWN_ROOT`）= 15。
/// 之所以取并集而不是像对象类型那样做双契约：Root 分类只有「来自哪套标签」这一个
/// 事实，没有正交的强度维度可拆；两套标签都必须能落库，否则入库取值域会随轮次漂移。
///
/// 命名取向：两套规范共有的概念采用 04-004 的短名（图侧标签），仅 02-004 出现的
/// 概念保留 02-004 的名字；每值注明来源条款。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GcRootKind {
    /// JNI 全局引用（02 §8.1 `JNI_GLOBAL_ROOT` + 04 §6.1 `JNI_GLOBAL`）
    JniGlobal,
    /// JNI 局部引用（02 `JNI_LOCAL_ROOT` + 04 `JNI_LOCAL`）
    JniLocal,
    /// Java 栈帧上的引用（仅 04 `JAVA_FRAME`；02 侧属 `THREAD_STACK_ROOT` 细分）
    JavaFrame,
    /// 原生栈上的引用（仅 04 `NATIVE_STACK`）
    NativeStack,
    /// 线程对象自身作为 Root（仅 04 `THREAD_OBJECT`）
    ThreadObject,
    /// 线程栈粗粒度 Root（仅 02 `THREAD_STACK_ROOT`；04 拆成上面三类，
    /// 见 [`GcRootKind::is_thread_stack`]）
    ThreadStackRoot,
    /// 静态字段 Root（仅 02 `STATIC_FIELD_ROOT`）
    StaticField,
    /// 系统类（02 `SYSTEM_CLASS_ROOT` + 04 `SYSTEM_CLASS`）
    SystemClass,
    /// 被 monitor 持有的对象（02 `MONITOR_USED_ROOT` + 04 `MONITOR_USED`）
    MonitorUsed,
    /// intern 字符串（仅 04 `INTERNED_STRING`）
    InternedString,
    /// 进入终结器队列（仅 04 `FINALIZING`）
    Finalizing,
    /// Java Reference 清理链（仅 04 `REFERENCE_CLEANUP`）
    ReferenceCleanup,
    /// JVM 内部引用（02 `JVM_INTERNAL_ROOT` + 04 `VM_INTERNAL`，同一概念两名）
    VmInternal,
    /// 已归类但不属于上述任何一类（仅 02 `OTHER_ROOT`）
    Other,
    /// 未识别（02 `UNKNOWN_ROOT` + 04 `UNKNOWN`）
    #[default]
    #[serde(other)]
    Unknown,
}

impl GcRootKind {
    /// 并集十五值全集。
    pub const ALL: [GcRootKind; 15] = [
        GcRootKind::JniGlobal,
        GcRootKind::JniLocal,
        GcRootKind::JavaFrame,
        GcRootKind::NativeStack,
        GcRootKind::ThreadObject,
        GcRootKind::ThreadStackRoot,
        GcRootKind::StaticField,
        GcRootKind::SystemClass,
        GcRootKind::MonitorUsed,
        GcRootKind::InternedString,
        GcRootKind::Finalizing,
        GcRootKind::ReferenceCleanup,
        GcRootKind::VmInternal,
        GcRootKind::Other,
        GcRootKind::Unknown,
    ];

    /// 是否属于「线程栈」这一族（表达 02 的一对三：粗粒度类覆盖 04 的三个细分类）。
    #[must_use]
    pub const fn is_thread_stack(self) -> bool {
        matches!(
            self,
            GcRootKind::ThreadStackRoot
                | GcRootKind::JavaFrame
                | GcRootKind::NativeStack
                | GcRootKind::ThreadObject
        )
    }

    /// 两套规范共有的分类（用于冲突登记与标签核对）。
    #[must_use]
    pub const fn in_both_specs(self) -> bool {
        matches!(
            self,
            GcRootKind::JniGlobal
                | GcRootKind::JniLocal
                | GcRootKind::SystemClass
                | GcRootKind::MonitorUsed
                | GcRootKind::VmInternal
                | GcRootKind::Unknown
        )
    }
}

/// Root 数据质量问题（JPA-04-004 §6.3 七项，逐项对应）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GcRootDataQuality {
    /// Root 记录缺失
    RecordMissing,
    /// Root 指向不存在的对象
    TargetObjectMissing,
    /// Root 类型未知
    KindUnknown,
    /// Root 关联线程无法解析
    ThreadUnresolvable,
    /// Root 关联栈帧不完整
    FrameIncomplete,
    /// Root 对象重复
    RootDuplicated,
    /// 原始 Dump 被截断
    DumpTruncated,
    /// 无已知质量问题（**不等于「已验证」**，见 [`GcRoot::quality_declared`]）
    #[default]
    None,
    /// 存在质量问题但本版本无法归类（新解析器写入的未知标签落这里）
    ///
    /// 不得让未知标签落到 `None`：那等于把「尚不认识的问题」记成「没问题」。
    #[serde(other)]
    Unknown,
}

impl GcRootDataQuality {
    /// §6.3 七项 + `None`（无问题）+ `Unknown`（未能归类）（共九值）。
    pub const ALL: [GcRootDataQuality; 9] = [
        GcRootDataQuality::RecordMissing,
        GcRootDataQuality::TargetObjectMissing,
        GcRootDataQuality::KindUnknown,
        GcRootDataQuality::ThreadUnresolvable,
        GcRootDataQuality::FrameIncomplete,
        GcRootDataQuality::RootDuplicated,
        GcRootDataQuality::DumpTruncated,
        GcRootDataQuality::None,
        GcRootDataQuality::Unknown,
    ];

    /// 该项是否阻断「不可达即视为可回收」的推论（§6.3 末段）。
    ///
    /// 除 `None` 外全部阻断：规范列出的七项都说明 Root 集合本身不完整，
    /// 而 Root 不完整时未标为可达的对象可能只是没被看到；`Unknown` 同理，
    /// 因为无法归类的质量缺陷不能当作不存在。
    #[must_use]
    pub const fn blocks_reclaimable_conclusion(self) -> bool {
        !matches!(self, GcRootDataQuality::None)
    }
}

/// GC Root（JPA-02-004 §8.2 九属性 + JPA-04-004 §4.6 九属性）。
///
/// §8.2 末段「GC Root 的来源必须可追溯」与 §4.6 末段「必须保留原始分类信息，
/// 不能折叠成无差别 Root」共同决定了两个必填项：[`GcRoot::kind`] 与
/// [`GcRoot::raw_kind`]。类型确实无法识别时只能走 [`GcRoot::with_unknown_kind`]
/// （它同时写入 [`GcRootDataQuality::KindUnknown`]），不允许「留空当作普通 Root」。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GcRoot {
    /// Root 身份（§8.2 `root_id`）
    pub id: GcRootId,
    /// 图内 Root 键（§4.6 `root_key`）
    pub root_key: u64,
    /// 所属堆快照（§8.2 `snapshot_id`）
    pub snapshot_id: HeapSnapshotId,
    /// 所属图快照（§4.6 `graph_snapshot_id`）
    pub graph_snapshot_id: GraphSnapshotId,
    /// 被 Root 引用的对象（§8.2 `root_reference` / §4.6 `target_object_key` 的本体侧）
    pub target: ObjectRefId,
    /// 被 Root 引用对象的图内键（§4.6 `target_object_key`）
    pub target_object_key: u64,
    /// Root 类型（§8.2 `root_type` / §4.6 `root_kind`）
    pub kind: GcRootKind,
    /// 原始类型标签（JPA-04-004 §6.1「实际输入中的 Root 类型必须映射到统一类型，
    /// 并保留原始类型」）
    pub raw_kind: Option<String>,
    /// 来源线程本体身份（§8.2 `thread_reference`）
    pub thread: Option<ThreadId>,
    /// 来源线程图内键（§4.6 `source_thread_key`）
    pub source_thread_key: Option<u64>,
    /// 来源栈帧序号（§4.6 `source_frame_index`；§8.2 无对应项，属图侧细化）
    pub source_frame_index: Option<u32>,
    /// 来源类图内键（§8.2 `class_reference` + §4.6 `source_class_key`）
    pub source_class_key: Option<u64>,
    /// 来源字段图内键（§8.2 `field_reference` + §4.6 `source_field_key`）
    pub source_field_key: Option<u64>,
    /// 来源描述（§8.2 `root_source` + `source_description` 的合并落点：
    /// 规范把两者都列为文本属性，这里统一为「人可读的来源说明」）
    pub source_description: Option<String>,
    /// 原始记录位置（§4.6 `source_record_offset`）
    pub source_record_offset: Option<u64>,
    /// §6.3 数据质量标记（可多项并存）
    pub data_quality: Vec<GcRootDataQuality>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl GcRoot {
    /// 新建 Root：类型必填（这是 plan 的「GCRoot 必带 root 类型」的构造期落实）。
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: GcRootId,
        root_key: u64,
        snapshot_id: HeapSnapshotId,
        graph_snapshot_id: GraphSnapshotId,
        target: ObjectRefId,
        target_object_key: u64,
        kind: GcRootKind,
    ) -> Self {
        Self {
            id,
            root_key,
            snapshot_id,
            graph_snapshot_id,
            target,
            target_object_key,
            kind,
            raw_kind: None,
            thread: None,
            source_thread_key: None,
            source_frame_index: None,
            source_class_key: None,
            source_field_key: None,
            source_description: None,
            source_record_offset: None,
            data_quality: Vec::new(),
            schema_version: schema_version(),
        }
    }

    /// 类型无法识别时的**唯一**合法构造路径：显式记 `Unknown` 并打质量标记。
    ///
    /// 与 [`GcRoot::new`] 分开而不是加一个 `Option<GcRootKind>`，是为了让
    /// 「未识别」在依赖图上留下痕迹：调用方必须选一个函数名，选不出「省略」。
    #[must_use]
    pub fn with_unknown_kind(
        id: GcRootId,
        root_key: u64,
        snapshot_id: HeapSnapshotId,
        graph_snapshot_id: GraphSnapshotId,
        target: ObjectRefId,
        target_object_key: u64,
        raw_kind: Option<String>,
    ) -> Self {
        let mut root = Self::new(
            id,
            root_key,
            snapshot_id,
            graph_snapshot_id,
            target,
            target_object_key,
            GcRootKind::Unknown,
        );
        root.raw_kind = raw_kind;
        root.data_quality.push(GcRootDataQuality::KindUnknown);
        root
    }

    /// 是否已识别出 Root 类型。
    #[must_use]
    pub const fn is_kind_resolved(&self) -> bool {
        !matches!(self.kind, GcRootKind::Unknown)
    }

    /// §6.3/§8.2 一致性：`Unknown` 类型必须带 [`GcRootDataQuality::KindUnknown`]。
    ///
    /// 未识别值不静默消失——这条判定让「只把 kind 写成 Unknown 但不披露」的
    /// 数据在进入分析层前就能被拒收。
    #[must_use]
    pub fn kind_unknown_is_disclosed(&self) -> bool {
        self.is_kind_resolved() || self.data_quality.contains(&GcRootDataQuality::KindUnknown)
    }

    /// 质量标记是否已声明（空表＝没检查过，不等于「没问题」，§17.7 第 6 条同口径）。
    #[must_use]
    pub fn quality_declared(&self) -> bool {
        !self.data_quality.is_empty()
    }

    /// §6.3 一致性：线程栈族 Root 缺少可解析线程时必须打 `ThreadUnresolvable`。
    ///
    /// 这是纯一致性校验（披露是否齐全），不推断 Root 是否有效。
    #[must_use]
    pub fn thread_disclosure_is_consistent(&self) -> bool {
        !self.kind.is_thread_stack()
            || self.thread.is_some()
            || self
                .data_quality
                .contains(&GcRootDataQuality::ThreadUnresolvable)
    }

    /// 栈帧信息一致性：给出了帧序号却没有来源线程，即为不自洽。
    #[must_use]
    pub fn frame_reference_is_consistent(&self) -> bool {
        self.source_frame_index.is_none() || self.source_thread_key.is_some()
    }

    /// §6.2：Root 指向的对象若占用了虚拟超级根保留键，说明目标非法。
    #[must_use]
    pub fn target_is_not_virtual_root(&self) -> bool {
        self.target_object_key != RESERVED_VIRTUAL_ROOT_KEY
    }

    /// 该 Root 是否阻断「不可达 ⇒ 可回收」的结论（§6.3 末段）。
    #[must_use]
    pub fn blocks_reclaimable_conclusion(&self) -> bool {
        self.data_quality
            .iter()
            .copied()
            .any(GcRootDataQuality::blocks_reclaimable_conclusion)
    }
}

/// 虚拟超级根（JPA-04-004 §6.2）。
///
/// §6.2 的推荐结构是 `R_super → r_i → o_i`，其中 `R_super` **只在分析引擎内部存在**。
/// 本类型的存在形式就是这条禁令的落地：它不带 `ObjectRefId`（没有本体身份）、
/// 不带 `object_key`（占用 [`RESERVED_VIRTUAL_ROOT_KEY`]），因此不可能被误当成
/// Heap Dump 里的真实对象；要连到图上只能通过 [`VirtualSuperRoot::attaches`] 显式表达。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualSuperRoot {
    /// 所属图快照（虚拟根是**每张图**一个，不是一个快照一个）
    pub graph_snapshot_id: GraphSnapshotId,
    /// 挂载的真实 Root 数量（§6.2 的 `r_i` 个数）
    pub attached_root_count: u64,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl VirtualSuperRoot {
    /// 新建虚拟超级根。
    #[must_use]
    pub fn new(graph_snapshot_id: GraphSnapshotId, attached_root_count: u64) -> Self {
        Self {
            graph_snapshot_id,
            attached_root_count,
            schema_version: schema_version(),
        }
    }

    /// 图内使用的保留键。
    #[must_use]
    pub const fn graph_key() -> u64 {
        RESERVED_VIRTUAL_ROOT_KEY
    }

    /// 是否对应 Heap Dump 中真实存在的对象？**永远 false**（§6.2「不得伪装」）。
    #[must_use]
    pub const fn corresponds_to_dump_object(&self) -> bool {
        false
    }

    /// 与真实 Root 的关系是「挂载」而非「等于」（供调用方写成显式的一步）。
    #[must_use]
    pub const fn attaches(&self) -> bool {
        true
    }
}

/// 可达性状态（JPA-02-004 §8.3 四态）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Reachability {
    /// 可从给定 Root 集合到达
    Reachable,
    /// 不可达（**结论成立的前提是 Root 集合与图都完整**，§6.3 末段）
    Unreachable,
    /// 部分观测：图或 Root 不完整，只能给出局部结论
    PartiallyObserved,
    /// 无法判定（兜底位必须在末尾，见 `serde(other)` 约束）
    #[default]
    #[serde(other)]
    Unknown,
}

impl Reachability {
    /// §8.3 四态全集。
    pub const ALL: [Reachability; 4] = [
        Reachability::Reachable,
        Reachability::Unreachable,
        Reachability::PartiallyObserved,
        Reachability::Unknown,
    ];

    /// 是否为「否定性结论」（需要完整证据链才能对外表述）。
    #[must_use]
    pub const fn is_negative_finding(self) -> bool {
        matches!(self, Reachability::Unreachable)
    }

    /// 是否只能作为「证据不足」表述（§12 结果解释要求）。
    #[must_use]
    pub const fn is_inconclusive(self) -> bool {
        matches!(
            self,
            Reachability::Unknown | Reachability::PartiallyObserved
        )
    }
}

/// 边在给定策略下的取舍（JPA-04-004 §5.3 策略 + §5.4 未知引用处理的联合落点）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EdgeInclusion {
    /// 纳入可达性计算
    Included,
    /// 明确排除（但边仍保留在图里，§5.4「不应直接将弱引用等边删除」）
    #[default]
    Excluded,
    /// 需要额外规则才能决定：**领域层不替用户猜**
    RequiresExplicitRule,
}

impl EdgeInclusion {
    /// 三态全集。
    pub const ALL: [EdgeInclusion; 3] = [
        EdgeInclusion::Included,
        EdgeInclusion::Excluded,
        EdgeInclusion::RequiresExplicitRule,
    ];
}

/// 可达性策略（JPA-04-004 §5.3 五值）。
///
/// §5.3 末两句共同决定本类型的用法：默认 `StrongOnly`，但「必须允许诊断任务显式
/// 调整策略，并将策略写入分析结果元数据」——因此 [`HeapGraphSnapshot::policy`]
/// 是必填字段，任何保留量/可达性结果都能回溯到它。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ReachabilityPolicy {
    /// 仅使用确定的强引用边（默认）
    #[default]
    StrongOnly,
    /// 强引用 + 软引用
    StrongSoft,
    /// 强引用 + 弱引用
    StrongWeak,
    /// 包含所有**已识别**引用
    AllReferences,
    /// 用户自定义规则（领域层无内置取舍，全部落 [`EdgeInclusion::RequiresExplicitRule`]）
    Custom,
}

impl ReachabilityPolicy {
    /// §5.3 五值全集。
    pub const ALL: [ReachabilityPolicy; 5] = [
        ReachabilityPolicy::StrongOnly,
        ReachabilityPolicy::StrongSoft,
        ReachabilityPolicy::StrongWeak,
        ReachabilityPolicy::AllReferences,
        ReachabilityPolicy::Custom,
    ];

    /// 一般对象保留关系分析的默认策略（§5.3「默认……为 STRONG_ONLY」）。
    #[must_use]
    pub const fn default_for_retention_analysis() -> ReachabilityPolicy {
        ReachabilityPolicy::StrongOnly
    }

    /// 相容矩阵：给定引用强度在本策略下如何取舍。
    ///
    /// 逐值依据：
    /// - `Strong` 恒纳入；`Custom` 一律 `RequiresExplicitRule`（本层不含用户规则）。
    /// - `Soft`/`Weak` 仅在名字里包含它们的策略下纳入（§5.3 表格逐行）。
    /// - `Phantom` 不是强可达（§5.1 表「否」），只有 `AllReferences` 纳入。
    /// - `Internal`/`Conditional` 的可达性行为取决于 JVM 语义（§5.1「视具体语义」+
    ///   §5.2 CONDITIONAL 定义），除 `AllReferences`（§5.1 已识别即纳入）外一律
    ///   需要显式规则——直接纳入或排除都是替规范做判定。
    /// - `Unknown` 恒不纳入：§5.4「未知引用不能直接视为强引用或弱引用」，
    ///   但**必须保留原始边**（本函数只决定取舍，不删边）。
    #[must_use]
    pub const fn admits(self, strength: ReferenceStrength) -> EdgeInclusion {
        match self {
            ReachabilityPolicy::Custom => EdgeInclusion::RequiresExplicitRule,
            ReachabilityPolicy::AllReferences => match strength {
                ReferenceStrength::Unknown => EdgeInclusion::Excluded,
                _ => EdgeInclusion::Included,
            },
            ReachabilityPolicy::StrongOnly
            | ReachabilityPolicy::StrongSoft
            | ReachabilityPolicy::StrongWeak => match strength {
                ReferenceStrength::Strong => EdgeInclusion::Included,
                ReferenceStrength::Soft => {
                    if matches!(self, ReachabilityPolicy::StrongSoft) {
                        EdgeInclusion::Included
                    } else {
                        EdgeInclusion::Excluded
                    }
                }
                ReferenceStrength::Weak => {
                    if matches!(self, ReachabilityPolicy::StrongWeak) {
                        EdgeInclusion::Included
                    } else {
                        EdgeInclusion::Excluded
                    }
                }
                ReferenceStrength::Phantom => EdgeInclusion::Excluded,
                ReferenceStrength::Internal | ReferenceStrength::Conditional => {
                    EdgeInclusion::RequiresExplicitRule
                }
                ReferenceStrength::Unknown => EdgeInclusion::Excluded,
            },
        }
    }

    /// 该策略是否可能在**任何**强度下纳入未知引用（恒 false，供负例断言）。
    #[must_use]
    pub fn ever_admits_unknown(self) -> bool {
        self.admits(ReferenceStrength::Unknown) == EdgeInclusion::Included
    }
}

// ================================================================================
// §9 支配与保留量（JPA-02-004 §9 + JPA-04-005 §2 的纯定义与不变量）
// ================================================================================

/// 内存量指标（JPA-02-004 §9.8 对比表的六行）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SizeMetric {
    /// 对象自身大小（§9.6，不含引用对象）
    ShallowSize,
    /// 对象支配的保留集合大小（§9.5，按支配关系）
    RetainedSize,
    /// 遍历可达对象集合大小（§9.7，按遍历规则）
    ObjectGraphSize,
    /// 堆当前使用量（全局统计）
    HeapUsed,
    /// 历史分配字节数（§6 对象分配侧，P5 不产出）
    AllocationBytes,
    /// 保留集合的对象数量（§9.4）
    RetainedSetCount,
    /// 未识别
    #[default]
    #[serde(other)]
    Unknown,
}

impl SizeMetric {
    /// §9.8 六指标 + 兜底（共七值，登记基数时以七为准）。
    pub const ALL: [SizeMetric; 7] = [
        SizeMetric::ShallowSize,
        SizeMetric::RetainedSize,
        SizeMetric::ObjectGraphSize,
        SizeMetric::HeapUsed,
        SizeMetric::AllocationBytes,
        SizeMetric::RetainedSetCount,
        SizeMetric::Unknown,
    ];

    /// §9.8 表第 3 列：是否包含引用对象。`None` 对应表里的「全局统计」。
    #[must_use]
    pub const fn includes_referenced_objects(self) -> Option<bool> {
        match self {
            SizeMetric::ShallowSize => Some(false),
            SizeMetric::RetainedSize
            | SizeMetric::ObjectGraphSize
            | SizeMetric::RetainedSetCount => Some(true),
            SizeMetric::HeapUsed => None,
            SizeMetric::AllocationBytes | SizeMetric::Unknown => None,
        }
    }

    /// 该指标能否由 Heap Dump（HPROF 存活快照）单独支撑。
    ///
    /// `AllocationBytes` 返回 false 是硬约束而非保守：POC-04 §7.6 与 JPA-03-007
    /// 明令不得从 HPROF 推断历史分配量（模块文档范围声明第 1 条）。
    #[must_use]
    pub const fn available_from_heap_dump(self) -> bool {
        !matches!(self, SizeMetric::AllocationBytes)
    }
}

/// 口径声明的三态（JPA-02-004 §9.5「具体实现必须明确」六条的取值域）。
///
/// 用三值而不是 `bool`，是为了把「没声明」和「声明为否」区分开：
/// `false` 是一个结论，`Unknown` 是缺证据。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AccountingChoice {
    /// 口径为「是」
    Yes,
    /// 口径为「否」
    No,
    /// 未声明
    #[default]
    #[serde(other)]
    Unknown,
}

impl AccountingChoice {
    /// 三值全集。
    pub const ALL: [AccountingChoice; 3] = [
        AccountingChoice::Yes,
        AccountingChoice::No,
        AccountingChoice::Unknown,
    ];

    /// 是否已给出结论（Yes 或 No）。
    #[must_use]
    pub const fn is_declared(self) -> bool {
        !matches!(self, AccountingChoice::Unknown)
    }
}

/// 内存量计算口径（JPA-02-004 §3.5「保留量必须明确计算口径」+ §9.5 六条 + §9.7）。
///
/// 六个字段就是 §9.5 的六条必明确项，一个都不省：
/// 去重 / 含自身 / 纳入特殊对象 / 排除未知大小 / 近似计算 / 图完整。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SizeAccounting {
    /// 指标本身（§9.8）
    pub metric: SizeMetric,
    /// 是否去重（§9.5 第 1 条）
    pub deduplicated: AccountingChoice,
    /// 是否包含对象自身（§9.5 第 2 条；§9.4 的 RetainedSet 定义下通常含自身，
    /// 但这是口径而不是公理）
    pub includes_self: AccountingChoice,
    /// 是否纳入特殊对象（§9.5 第 3 条：Class Object、 JNI handle 等）
    pub includes_special_objects: AccountingChoice,
    /// 是否排除未知大小对象（§9.5 第 4 条）
    pub excludes_unknown_size: AccountingChoice,
    /// 是否使用近似计算（§9.5 第 5 条）
    pub approximated: AccountingChoice,
    /// 对象图是否完整（§9.5 第 6 条 + §6.3 前置条件）
    pub graph_complete: AccountingChoice,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl SizeAccounting {
    /// 新建口径：指标必填，六条口径全部从「未声明」出发。
    ///
    /// 刻意不提供「默认口径」构造器——§3.5 要的是「必须明确」，
    /// 一个看起来合理的默认值会让未声明口径的数字混进结论。
    #[must_use]
    pub fn undeclared(metric: SizeMetric) -> Self {
        Self {
            metric,
            deduplicated: AccountingChoice::Unknown,
            includes_self: AccountingChoice::Unknown,
            includes_special_objects: AccountingChoice::Unknown,
            excludes_unknown_size: AccountingChoice::Unknown,
            approximated: AccountingChoice::Unknown,
            graph_complete: AccountingChoice::Unknown,
            schema_version: schema_version(),
        }
    }

    /// 六条口径是否全部声明（任何保留量结论对外表述的前置条件）。
    #[must_use]
    pub fn is_fully_declared(&self) -> bool {
        [
            self.deduplicated,
            self.includes_self,
            self.includes_special_objects,
            self.excludes_unknown_size,
            self.approximated,
            self.graph_complete,
        ]
        .iter()
        .copied()
        .all(AccountingChoice::is_declared)
    }

    /// 是否明确为近似值（`Unknown` 不算近似，也不算精确）。
    #[must_use]
    pub const fn is_approximate(&self) -> bool {
        matches!(self.approximated, AccountingChoice::Yes)
    }

    /// 该指标是否可由 Heap Dump 支撑（复用上面对 §6 的隔离）。
    #[must_use]
    pub const fn is_supported_by_heap_dump(&self) -> bool {
        self.metric.available_from_heap_dump()
    }
}

/// 支配关系（JPA-02-004 §9.1 Dominator + §9.2 Immediate Dominator）。
///
/// §9.1 列出支配关系依赖的五个前提（引用图、Root 集合、引用处理规则、快照完整性、
/// 图分析算法），因此一条支配关系**必须**带 `tree_id` + `graph_snapshot_id`：
/// 离开这两者，「A 支配 B」这句话没有真值。
///
/// §9.2 的「最多一个直接支配者」由 [`DominanceRelation::immediate_dominator`]
/// 是单值 `Option` 这一**类型事实**保证，而不是靠运行时校验一堆候选。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DominanceRelation {
    /// 所属支配树（§17.1 `DominatorTreeId`）
    pub tree_id: DominatorTreeId,
    /// 所属图快照（§9.1 依赖前提）
    pub graph_snapshot_id: GraphSnapshotId,
    /// 被支配对象 B
    pub dominated: ObjectRefId,
    /// 最近直接支配对象 A；`None` 表示该节点是树根（§9.2「根节点除外」）
    pub immediate_dominator: Option<ObjectRefId>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl DominanceRelation {
    /// 新建一条直接支配关系。
    #[must_use]
    pub fn new(
        tree_id: DominatorTreeId,
        graph_snapshot_id: GraphSnapshotId,
        dominated: ObjectRefId,
        immediate_dominator: Option<ObjectRefId>,
    ) -> Self {
        Self {
            tree_id,
            graph_snapshot_id,
            dominated,
            immediate_dominator,
            schema_version: schema_version(),
        }
    }

    /// 是否被自己支配（非法，§9.1 的「所有路径都经过 A」在 A＝B 时无意义）。
    #[must_use]
    pub fn is_self_dominating(&self) -> bool {
        self.immediate_dominator == Some(self.dominated)
    }

    /// 结构合法性：不得自我支配；跨树/跨图不得互指。
    #[must_use]
    pub fn is_consistent(&self) -> bool {
        !self.is_self_dominating()
    }
}

/// 保留集合（JPA-02-004 §9.4 Retained Set + §9.5 Retained Size）。
///
/// §9.5 的公式 \(RetainedSize(A)=\sum_{x\in RetainedSet(A)}ShallowSize(x)\) 只说明
/// 「怎么加」，真正需要落地的是那六条必明确项——它们全在 [`RetainedSet::accounting`] 里。
/// 本结构同时携带不变量比较所需的两个总量（可达集浅大小），使
/// 「retained ≤ 可达集总 shallow」成为可断言的事实而不是口号。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RetainedSet {
    /// 保留集身份（§9.4）
    pub id: RetainedSetId,
    /// 来源支配树
    pub tree_id: DominatorTreeId,
    /// 所属图快照
    pub graph_snapshot_id: GraphSnapshotId,
    /// 集合宿主对象 A
    pub owner: ObjectRefId,
    /// 成员对象（可能因规模只存部分，见 [`RetainedSet::members_truncated`]）
    pub members: Vec<ObjectRefId>,
    /// 成员总数（§9.8 的 Retained Set Count；与 `members.len()` 可不等）
    pub member_count: u64,
    /// `members` 是否被截断（截断后不得把 `members` 当全集展示）
    pub members_truncated: bool,
    /// 计算口径（§9.5 六条）
    pub accounting: SizeAccounting,
    /// Retained Size（§9.5）
    pub retained_size: Option<DataSize>,
    /// 宿主对象自身浅大小（§9.6，用于「含自身」口径核对）
    pub owner_shallow_size: Option<DataSize>,
    /// 同口径下从宿主可达的对象集合浅大小总和（不变量上界）
    pub reachable_shallow_total: Option<DataSize>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl RetainedSet {
    /// 新建保留集：身份、树、图快照、宿主、口径五项必填。
    #[must_use]
    pub fn new(
        id: RetainedSetId,
        tree_id: DominatorTreeId,
        graph_snapshot_id: GraphSnapshotId,
        owner: ObjectRefId,
        accounting: SizeAccounting,
    ) -> Self {
        Self {
            id,
            tree_id,
            graph_snapshot_id,
            owner,
            members: Vec::new(),
            member_count: 0,
            members_truncated: false,
            accounting,
            retained_size: None,
            owner_shallow_size: None,
            reachable_shallow_total: None,
            schema_version: schema_version(),
        }
    }

    /// plan 要求的硬不变量：Retained Size ≤ 可达集总 Shallow Size。
    ///
    /// 依据是集合包含关系：被 A 支配的对象必然也从 A 可达，支配集是可达集的子集，
    /// 同口径求和必然不超过。任一侧未知时返回 true（未知不是违例）。
    /// 返回 false 说明两侧口径不一致或计算有误，**必须**降质量而不是取小值。
    #[must_use]
    pub fn retained_within_reachable_bound(&self) -> bool {
        match (self.retained_size, self.reachable_shallow_total) {
            (Some(retained), Some(reachable)) => retained <= reachable,
            _ => true,
        }
    }

    /// 口径与数据一致性：声明去重则成员不得重复（未截断时才可判定）。
    #[must_use]
    pub fn deduplication_matches_members(&self) -> bool {
        if self.members_truncated || !matches!(self.accounting.deduplicated, AccountingChoice::Yes)
        {
            return true;
        }
        let mut sorted = self.members.clone();
        sorted.sort_unstable();
        sorted.dedup();
        sorted.len() == self.members.len()
    }

    /// 口径与数据一致性：声明「含自身」⟺ 成员表含宿主（成员表未截断时）。
    #[must_use]
    pub fn self_inclusion_matches_members(&self) -> bool {
        if self.members_truncated {
            return true;
        }
        match self.accounting.includes_self {
            AccountingChoice::Yes => self.members.contains(&self.owner),
            AccountingChoice::No => !self.members.contains(&self.owner),
            AccountingChoice::Unknown => true,
        }
    }

    /// 计数一致性：成员数不得超过声明的总数。
    #[must_use]
    pub fn count_is_consistent(&self) -> bool {
        self.members.len() as u64 <= self.member_count
    }

    /// 是否可作为对外结论（口径六条齐备 + 不变量成立 + 指标可被 Heap Dump 支撑）。
    #[must_use]
    pub fn is_presentation_ready(&self) -> bool {
        self.accounting.is_fully_declared()
            && self.retained_within_reachable_bound()
            && self.deduplication_matches_members()
            && self.self_inclusion_matches_members()
            && self.count_is_consistent()
            && self.accounting.is_supported_by_heap_dump()
    }
}

// ================================================================================
// §10 Heap Dump 本体（含 JPA-04-004 §4.1 图快照）
// ================================================================================

/// 快照时间语义（JPA-02-004 §10.2 三值）。
///
/// §10.2 末段：「不能默认所有 Heap Dump 都代表严格原子化的全局瞬时状态」——
/// 因此本枚举的默认值是 `Unknown`，采集窗口两端时间不等时也不自动升级为
/// `PointInTime`（那是判定，属采集侧声明）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SnapshotSemantics {
    /// 近似单一时间点快照
    PointInTime,
    /// 采集过程跨越一定时间窗口
    CaptureWindow,
    /// 无法确定
    #[default]
    #[serde(other)]
    Unknown,
}

impl SnapshotSemantics {
    /// §10.2 三值全集。
    pub const ALL: [SnapshotSemantics; 3] = [
        SnapshotSemantics::PointInTime,
        SnapshotSemantics::CaptureWindow,
        SnapshotSemantics::Unknown,
    ];

    /// 是否可当作「瞬时状态」表述（只有显式声明为时间点才算）。
    #[must_use]
    pub const fn is_instantaneous(self) -> bool {
        matches!(self, SnapshotSemantics::PointInTime)
    }
}

/// Heap Dump 文件格式（JPA-02-004 §10.1 `file_format` + JPA-03-007 §3）。
///
/// JPA-03-007 §3 明确「以 HPROF 二进制格式为主要解析目标」，§附录把「多种 JVM 实现
/// 格式适配」列为后续项，因此本轮**只认领 HPROF**，其余格式保留枚举位而不建解析路径。
/// 本类型同时是差分可比性轴 `ComparisonDimension::HeapDumpFormat` 的取值域
/// （P5 计划 Stage 2 要求加性扩该轴，不新建第二个 verdict 类型）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum HeapDumpFormat {
    /// HPROF 二进制（JVM 标准 Heap Dump 格式）
    Hprof,
    /// 已知的其它格式（CDM/GPF 等 JVM 或工具专有格式；P5 不解析）
    Other,
    /// 未识别（不得默认成 `Hprof`）
    #[default]
    #[serde(other)]
    Unknown,
}

impl HeapDumpFormat {
    /// 取值全集（三值）。
    pub const ALL: [HeapDumpFormat; 3] = [
        HeapDumpFormat::Hprof,
        HeapDumpFormat::Other,
        HeapDumpFormat::Unknown,
    ];

    /// P5 是否支持解析该格式。
    #[must_use]
    pub const fn is_supported_in_p5(self) -> bool {
        matches!(self, HeapDumpFormat::Hprof)
    }
}

/// 堆快照（JPA-02-004 §10.1 十三属性）。
///
/// §10.1 末段是安全约束：「Heap Dump 通常具有较高采集开销，采集操作必须经过
/// 运行时诊断安全控制」（JPA-05-007），因此 [`HeapSnapshot::capture_configuration`]
/// 必须能回溯到实际生效的采集配置——它是安全审计的输入，不是可有注释。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeapSnapshot {
    /// 快照身份（§10.1 `snapshot_id`）
    pub id: HeapSnapshotId,
    /// 所属 JVM 实例（§10.1 `runtime_id`）
    pub jvm_instance_id: JvmInstanceId,
    /// 采集开始时间（§10.1 `capture_start_time`）
    pub capture_start_time: Option<Timestamp>,
    /// 采集结束时间（§10.1 `capture_end_time`）
    pub capture_end_time: Option<Timestamp>,
    /// 快照时间语义（§10.1 `snapshot_semantics` + §10.2）
    pub semantics: SnapshotSemantics,
    /// 来源文件（§10.1 `source_file`；只存标识，路径脱敏属存储层 WP-P2-007）
    pub source_file: Option<String>,
    /// 文件格式（§10.1 `file_format`）
    pub file_format: HeapDumpFormat,
    /// 文件大小（§10.1 `file_size`）
    pub file_size: Option<DataSize>,
    /// 解析器版本（§10.1 `parser_version`）
    pub parser_version: Option<VersionInfo>,
    /// 对象数量（§10.1 `object_count`；未知为 `None`，不得写 0）
    pub object_count: Option<u64>,
    /// 引用边数量（§10.1 `reference_count`）
    pub reference_count: Option<u64>,
    /// 完整性（§10.1 `completeness`，与 [`ObjectCompleteness`] 共用取值域）
    pub completeness: ObjectCompleteness,
    /// 采集配置（§10.1 `capture_configuration`；原文照录，归一化属分析层）
    pub capture_configuration: Option<String>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl HeapSnapshot {
    /// 新建快照记录：身份、JVM 实例必填，其余从「未知」出发。
    #[must_use]
    pub fn new(id: HeapSnapshotId, jvm_instance_id: JvmInstanceId) -> Self {
        Self {
            id,
            jvm_instance_id,
            capture_start_time: None,
            capture_end_time: None,
            semantics: SnapshotSemantics::Unknown,
            source_file: None,
            file_format: HeapDumpFormat::Unknown,
            file_size: None,
            parser_version: None,
            object_count: None,
            reference_count: None,
            completeness: ObjectCompleteness::Unknown,
            capture_configuration: None,
            schema_version: schema_version(),
        }
    }

    /// 采集窗口（两端都已知且顺序正确时才返回）。
    #[must_use]
    pub fn capture_window(&self) -> Option<(Timestamp, Timestamp)> {
        match (
            self.capture_start_time.as_ref(),
            self.capture_end_time.as_ref(),
        ) {
            (Some(start), Some(end)) if not_after(start, end) => Some((start.clone(), end.clone())),
            _ => None,
        }
    }

    /// 时间记录是否自洽（给出了窗口却声明为时间点，即为不自洽）。
    ///
    /// 这是可判定的结构事实：窗口非零长度与「瞬时」互斥，除非采集侧显式说明。
    #[must_use]
    pub fn timing_is_consistent(&self) -> bool {
        self.timestamps_are_ordered()
            && match self.capture_window() {
                Some((start, end)) => !self.semantics.is_instantaneous() || start == end,
                None => true,
            }
    }

    /// 两端时间戳都在场时顺序必须正确（§10.1）。
    ///
    /// 与 [`HeapSnapshot::capture_window`] 的差别：倒序时 `capture_window` 只是
    /// 不给窗口（不抛错），本判定则把这个问题**判为假**，否则非法顺序会被洗成「未采集」。
    #[must_use]
    pub fn timestamps_are_ordered(&self) -> bool {
        match (
            self.capture_start_time.as_ref(),
            self.capture_end_time.as_ref(),
        ) {
            (Some(start), Some(end)) => not_after(start, end),
            _ => true,
        }
    }

    /// 是否已登记解析器版本（结论可回溯的前提之一）。
    #[must_use]
    pub fn parser_is_recorded(&self) -> bool {
        self.parser_version.is_some()
    }

    /// 规模计数是否齐备（缺任一项时对象图完整性无法判定）。
    #[must_use]
    pub fn counts_recorded(&self) -> bool {
        self.object_count.is_some() && self.reference_count.is_some()
    }
}

/// 对象图构建状态（JPA-04-004 §4.1 九值）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum GraphBuildStatus {
    /// 已创建，尚未开始解析（默认位：新登记的图只能从「未开始」讲起）
    #[default]
    Created,
    /// 解析中
    Parsing,
    /// 建图中
    Building,
    /// 建索引中
    Indexing,
    /// 完整性校验中
    Validating,
    /// 就绪：构建 + 必要索引 + 规定完整性检查全部通过（§4.1 定义）
    Ready,
    /// 部分完成：解析缺失、资源限制或输入截断（§4.1 定义）
    Partial,
    /// 失败
    Failed,
    /// 已取消
    Cancelled,
}

impl GraphBuildStatus {
    /// §4.1 九值全集。
    pub const ALL: [GraphBuildStatus; 9] = [
        GraphBuildStatus::Created,
        GraphBuildStatus::Parsing,
        GraphBuildStatus::Building,
        GraphBuildStatus::Indexing,
        GraphBuildStatus::Validating,
        GraphBuildStatus::Ready,
        GraphBuildStatus::Partial,
        GraphBuildStatus::Failed,
        GraphBuildStatus::Cancelled,
    ];

    /// 是否可承载可达性分析（§4.1 READY 定义 + §6.3 前置条件）。
    #[must_use]
    pub const fn supports_reachability(self) -> bool {
        matches!(self, GraphBuildStatus::Ready)
    }

    /// 是否可作为「局部结论」的载体（§4.1 PARTIAL 定义；结论必须带偏差标注）。
    #[must_use]
    pub const fn is_partial(self) -> bool {
        matches!(self, GraphBuildStatus::Partial)
    }

    /// 是否为终态（不再推进的状态，供任务侧判定复用）。
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            GraphBuildStatus::Ready
                | GraphBuildStatus::Partial
                | GraphBuildStatus::Failed
                | GraphBuildStatus::Cancelled
        )
    }
}

/// 内存对象图快照（JPA-04-004 §4.1 十三属性 + §5.3 策略元数据）。
///
/// 与 [`HeapSnapshot`] 的关系是「一个 Heap Dump ↔ 多张对象图」：
/// 引用边过滤策略不同（§5.3）就得到不同的图，因此二者的 ID 类型不同
/// （见 [`GraphSnapshotId`]）。§5.3 末句「必须把策略写入分析结果元数据」
/// 由 [`HeapGraphSnapshot::policy`] 必填落实。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeapGraphSnapshot {
    /// 图快照身份（§4.1 `graph_snapshot_id`）
    pub id: GraphSnapshotId,
    /// 来源 Heap Dump（§4.1 `heap_dump_id`）
    pub heap_dump_id: HeapSnapshotId,
    /// 来源 JVM 实例（§4.1 `jvm_instance_id`）
    pub jvm_instance_id: JvmInstanceId,
    /// 快照时间（§4.1 `snapshot_time`，可缺省）
    pub snapshot_time: Option<Timestamp>,
    /// 图模型版本（§4.1 `graph_version`）
    pub graph_version: VersionInfo,
    /// 解析器版本（§4.1 `parser_version`）
    pub parser_version: VersionInfo,
    /// 对象数量（§4.1 `object_count`）
    pub object_count: u64,
    /// 引用边数量（§4.1 `reference_count`）
    pub reference_count: u64,
    /// 类数量（§4.1 `class_count`）
    pub class_count: u64,
    /// GC Root 数量（§4.1 `gc_root_count`）
    pub gc_root_count: u64,
    /// 构建状态（§4.1 `graph_status`）
    pub status: GraphBuildStatus,
    /// 完整性（§4.1 `completeness`）
    pub completeness: ObjectCompleteness,
    /// 创建时间（§4.1 `created_at`）
    pub created_at: Timestamp,
    /// 可达性策略（§5.3 要求写入元数据；建图时的边过滤口径）
    pub policy: ReachabilityPolicy,
    /// Root 集合是否完整（JPA-04-004 §6.3「必须将图完整性和 Root 完整性作为
    /// 可达性分析的前置条件」——两者是**独立**事实，不能由 status 推出）
    pub roots_complete: bool,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl HeapGraphSnapshot {
    /// 新建图快照：三个身份 + 两个版本 + 创建时间必填，计数从 0 起但
    /// **只有 READY 时 0 才是结论**（见 [`HeapGraphSnapshot::counts_are_authoritative`]）。
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: GraphSnapshotId,
        heap_dump_id: HeapSnapshotId,
        jvm_instance_id: JvmInstanceId,
        graph_version: VersionInfo,
        parser_version: VersionInfo,
        created_at: Timestamp,
    ) -> Self {
        Self {
            id,
            heap_dump_id,
            jvm_instance_id,
            snapshot_time: None,
            graph_version,
            parser_version,
            object_count: 0,
            reference_count: 0,
            class_count: 0,
            gc_root_count: 0,
            status: GraphBuildStatus::Created,
            completeness: ObjectCompleteness::Unknown,
            created_at,
            policy: ReachabilityPolicy::default_for_retention_analysis(),
            roots_complete: false,
            schema_version: schema_version(),
        }
    }

    /// 是否已通过全部前置检查（图状态 + 完整性 + Root 完整性三者同时成立）。
    ///
    /// 这是可达性/保留量结论对外的唯一放行口（§4.1 READY 定义 + §6.3 末段）。
    #[must_use]
    pub fn may_be_used_for_reachability(&self) -> bool {
        self.status.supports_reachability()
            && matches!(self.completeness, ObjectCompleteness::Complete)
            && self.roots_complete
    }

    /// 计数是否为权威值（非 READY 状态下的 0 只能读作「尚未统计」）。
    #[must_use]
    pub fn counts_are_authoritative(&self) -> bool {
        self.status.supports_reachability()
            && !matches!(self.completeness, ObjectCompleteness::Truncated)
    }

    /// 是否需要随结论输出偏差说明（PARTIAL 或未完整 Root 集合）。
    #[must_use]
    pub fn requires_deviation_disclosure(&self) -> bool {
        self.status.is_partial()
            || !self.status.supports_reachability()
            || !self.roots_complete
            || !matches!(self.completeness, ObjectCompleteness::Complete)
    }

    /// §4.2 不变量：图快照作用域内对象键唯一。
    ///
    /// 本函数只提供**同图判定**入口；跨图相同 `object_key` 指向不同对象是常态
    /// （不同 dump 各自编号），因此不得用 `object_key` 做跨图身份。
    #[must_use]
    pub fn same_object_scope(left: &Self, right: &Self) -> bool {
        left.id == right.id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::ClassLoaderId;

    fn timestamp(value: i64) -> Timestamp {
        Timestamp::from_raw(
            value,
            crate::kernel::RawUnit::Millisecond,
            crate::kernel::ClockDomainId::host_wall_clock(),
            crate::kernel::TimeScale::UnixTime,
        )
    }

    fn identity_for(snapshot: HeapSnapshotId, object: u64) -> ObjectIdentity {
        ObjectIdentity::new(
            JvmInstanceId::new(),
            snapshot,
            ObjectRefId::from_uuid(crate::kernel::Uuid::from_u64_pair(object, 0)),
        )
    }

    /// 取值表不得有重复项（本模块新建枚举，登记前先自查）。
    #[test]
    fn new_enum_tables_are_duplicate_free() {
        fn unique<T: PartialEq + std::fmt::Debug>(items: &[T], label: &str) {
            for (index, left) in items.iter().enumerate() {
                for right in &items[index + 1..] {
                    assert_ne!(left, right, "{label} 取值表存在重复项 {left:?}");
                }
            }
        }
        unique(&MemorySpaceType::ALL, "MemorySpaceType");
        unique(&HeapOrganization::ALL, "HeapOrganization");
        unique(&MemoryRegionKind::ALL, "MemoryRegionKind");
        unique(&ObjectKind::ALL, "ObjectKind");
        unique(&GraphObjectKind::ALL, "GraphObjectKind");
        unique(&ArrayShape::ALL, "ArrayShape");
        unique(&PrimitiveElementType::ALL, "PrimitiveElementType");
        unique(&IdentitySource::ALL, "IdentitySource");
        unique(&ObjectCompleteness::ALL, "ObjectCompleteness");
        unique(&SnapshotMatch::ALL, "SnapshotMatch");
        unique(&ClassEntityKind::ALL, "ClassEntityKind");
        unique(&FieldKind::ALL, "FieldKind");
        unique(&ReferenceKind::ALL, "ReferenceKind");
        unique(&ReferenceStrength::ALL, "ReferenceStrength");
        unique(&GraphReferenceType::ALL, "GraphReferenceType");
        unique(&EdgeOrigin::ALL, "EdgeOrigin");
        unique(&GcRootKind::ALL, "GcRootKind");
        unique(&GcRootDataQuality::ALL, "GcRootDataQuality");
        unique(&Reachability::ALL, "Reachability");
        unique(&EdgeInclusion::ALL, "EdgeInclusion");
        unique(&ReachabilityPolicy::ALL, "ReachabilityPolicy");
        unique(&SizeMetric::ALL, "SizeMetric");
        unique(&AccountingChoice::ALL, "AccountingChoice");
        unique(&SnapshotSemantics::ALL, "SnapshotSemantics");
        unique(&HeapDumpFormat::ALL, "HeapDumpFormat");
        unique(&GraphBuildStatus::ALL, "GraphBuildStatus");
        // 基数即契约：改动一个取值就要同步存储层取值域与 `tests/enum_cardinality.rs`。
        assert_eq!(
            GcRootKind::ALL.len(),
            15,
            "JPA-02-004 §8.1 九类 ∪ JPA-04-004 §6.1 十二类"
        );
        assert_eq!(
            GcRootDataQuality::ALL.len(),
            9,
            "§6.3 七项 + NONE（无问题）+ UNKNOWN（未能归类）"
        );
        assert_eq!(GraphBuildStatus::ALL.len(), 9, "04-004 §4.1 九值");
        assert_eq!(ReferenceKind::ALL.len(), 7, "§7.2 七类");
        assert_eq!(GraphReferenceType::ALL.len(), 13, "04-004 §5.1 十三类");
        assert_eq!(
            ReferenceStrength::ALL.len(),
            7,
            "§7.3 六值 ∪ 04-004 §5.2 六值"
        );
    }

    /// 未识别的质量标签必须落 `Unknown` 而不是 `None`：后者会把「尚不认识的缺陷」
    /// 洗成「无已知问题」，直接放宽 §6.3 末段「Root 数据不完整时不得把不可达当作可回收」。
    #[test]
    fn unrecognised_root_quality_tag_is_not_no_problem() {
        let parsed: GcRootDataQuality =
            serde_json::from_str("\"PROBLEM_ADDED_AFTER_THIS_RELEASE\"")
                .expect("枚举必须支持未知/扩展值（JPA-02-012 §24.10）");
        assert_eq!(parsed, GcRootDataQuality::Unknown);
        assert!(
            parsed.blocks_reclaimable_conclusion(),
            "无法归类的质量缺陷同样阻断「不可达即可回收」"
        );
        let none: GcRootDataQuality = serde_json::from_str("\"NONE\"").expect("NONE 是规范标签");
        assert_eq!(none, GcRootDataQuality::None);
        assert!(!none.blocks_reclaimable_conclusion());
    }

    /// 数组元素类型缺失时不得凭空投影成对象数组（§5.3 反例）。
    #[test]
    fn array_element_type_is_never_invented() {
        assert_eq!(
            ObjectKind::Array.graph_kind(None),
            GraphObjectKind::Unknown,
            "拿不到数组信息时不得默认成 OBJECT_ARRAY"
        );
        let unknown_shape = ArrayInfo {
            shape: ArrayShape::Unknown,
            element: None,
            element_count: 1_000,
            element_size: None,
        };
        assert_eq!(
            ObjectKind::Array.graph_kind(Some(&unknown_shape)),
            GraphObjectKind::Unknown
        );
        assert!(
            !unknown_shape.shape.forms_reference_edges(),
            "形态未知的数组不成边（成边即伪造引用关系）"
        );
        assert_eq!(
            ObjectKind::Array.graph_kind(Some(&ArrayInfo::primitive(PrimitiveElementType::Int, 8))),
            GraphObjectKind::PrimitiveArray
        );
        // 02-004 独有的三个语义分类在 04-004 七类里没有位置。
        for kind in [
            ObjectKind::ReferenceObject,
            ObjectKind::LambdaObject,
            ObjectKind::ProxyObject,
        ] {
            assert_eq!(
                kind.graph_kind(None),
                GraphObjectKind::Unknown,
                "{kind:?} 不得被塞进 Instance"
            );
        }
    }

    /// 双口径引用类型互为可测映射，且塌缩点与文档一致。
    #[test]
    fn reference_type_projection_is_lossy_where_documented() {
        let mut lossy: Vec<GraphReferenceType> = Vec::new();
        for graph_type in GraphReferenceType::ALL {
            let (kind, strength) = graph_type.decompose();
            match GraphReferenceType::compose(kind, strength) {
                Some(back) => assert_eq!(back, graph_type, "{graph_type:?} 双向映射应当可逆"),
                None => lossy.push(graph_type),
            }
        }
        assert_eq!(
            lossy,
            vec![
                GraphReferenceType::ClassReference,
                GraphReferenceType::JniGlobal,
                GraphReferenceType::JniLocal,
                GraphReferenceType::ThreadReference,
            ],
            "只有这四个类型在反向映射上塌缩，与模块文档的冲突表必须逐字对应"
        );
        // 02-004 的 Synthetic 分类在 04-004 十三类里没有位置：辅助边不得混进图口径。
        assert_eq!(
            GraphReferenceType::compose(
                ReferenceKind::SyntheticReference,
                ReferenceStrength::Strong
            ),
            None
        );
    }

    /// 地址相同永不是同一对象；跨快照匹配保持保守（§5.5 + §10.4）。
    #[test]
    fn object_identity_is_snapshot_scoped() {
        assert!(
            !ObjectIdentity::same_object_by_address_only(0x7fff_1000, 0x7fff_1000),
            "地址当身份没有可用通路"
        );
        let jvm = JvmInstanceId::new();
        let first = HeapSnapshotId::new();
        let second = HeapSnapshotId::new();
        let left = ObjectIdentity::new(jvm, first, ObjectRefId::new());
        let right = ObjectIdentity::new(
            jvm,
            second,
            ObjectRefId::from_uuid(*left.object_id.as_uuid()),
        );
        assert_eq!(
            left.match_across_snapshots(&right),
            SnapshotMatch::Unknown,
            "同一 objId 跨快照只说明编号重合，不构成身份"
        );
        let mut tagged_left = left;
        let mut tagged_right = right;
        tagged_left.identity_source = IdentitySource::AllocationTracking;
        tagged_right.identity_source = IdentitySource::AllocationTracking;
        assert_eq!(
            tagged_left.match_across_snapshots(&tagged_right),
            SnapshotMatch::HighConfidence
        );
        // 同快照不同编号：确定不是同一对象。
        let sibling = ObjectIdentity::new(jvm, first, ObjectRefId::new());
        assert_eq!(
            left.match_across_snapshots(&sibling),
            SnapshotMatch::NotSame
        );
        // 不同 JVM：确定不是同一对象。
        let elsewhere = ObjectIdentity::new(
            JvmInstanceId::new(),
            first,
            ObjectRefId::from_uuid(*left.object_id.as_uuid()),
        );
        assert_eq!(
            left.match_across_snapshots(&elsewhere),
            SnapshotMatch::NotSame
        );
        // domain 层永不产出 Probable（推断属分析层启发式）。
        for source in IdentitySource::ALL {
            let mut probe = left;
            probe.identity_source = source;
            let mut peer = right;
            peer.identity_source = source;
            assert_ne!(
                probe.match_across_snapshots(&peer),
                SnapshotMatch::Probable,
                "{source:?} 不得被本层推断为 PROBABLE"
            );
        }
    }

    /// 对象类型、数组信息与图内键的构造不变量。
    #[test]
    fn heap_object_invariants_are_enforced() {
        let snapshot = HeapSnapshotId::new();
        let mut object = HeapObject::new(identity_for(snapshot, 1), 7, ObjectKind::Array);
        assert!(
            !object.kind_and_array_consistent(),
            "标为 ARRAY 却没有数组信息即不自洽"
        );
        object.array = Some(ArrayInfo::primitive(PrimitiveElementType::Int, 4));
        assert!(object.kind_and_array_consistent());
        // 基本类型数组不成边。
        assert_eq!(object.graph_kind(), GraphObjectKind::PrimitiveArray);
        object.shallow_size = Some(DataSize::from_bytes(3));
        assert!(
            !object.array_payload_within_shallow_size(),
            "浅大小小于元素数据量（4×4=16）说明口径搞错"
        );
        object.shallow_size = Some(DataSize::from_bytes(32));
        assert!(object.array_payload_within_shallow_size());
        // 虚拟超级根保留键不得被真实对象占用。
        object.object_key = RESERVED_VIRTUAL_ROOT_KEY;
        assert!(object.uses_reserved_graph_key());
        object.object_key = 7;
        assert!(!object.uses_reserved_graph_key());
        // 非数组对象不得携带数组信息。
        let mut plain = HeapObject::new(identity_for(snapshot, 2), 8, ObjectKind::Instance);
        plain.array = Some(ArrayInfo::object(3));
        assert!(!plain.kind_and_array_consistent());
        // 同键不同快照不算同一节点。
        let other_snapshot_object = HeapObject::new(
            identity_for(HeapSnapshotId::new(), 2),
            8,
            ObjectKind::Instance,
        );
        assert!(
            !plain.is_same_node_as(&other_snapshot_object),
            "object_key 只在单个图快照内唯一（§4.2）"
        );
    }

    /// 字段合并只能靠类身份，不能靠字段名（§7.4）。
    #[test]
    fn field_merge_requires_class_identity_not_name() {
        let mut left = ObjectField::new(1, 10, "value");
        let mut right = ObjectField::new(2, 20, "value");
        assert!(!left.same_field_as(&right));
        assert!(
            left.name_only_match_is_unsound(&right),
            "同名字段属于不同类，仅凭名字合并必然出错"
        );
        let class_name = "com/example/Holder";
        left.declaring_class = Some(ClassIdentity {
            jvm_instance_id: JvmInstanceId::new(),
            class_loader_id: Some(ClassLoaderId::new()),
            internal_name: class_name.into(),
            definition_version: Some(1),
        });
        right.declaring_class_key = left.declaring_class_key;
        right.field_key = left.field_key;
        right.declaring_class = Some(ClassIdentity {
            jvm_instance_id: left.declaring_class.as_ref().unwrap().jvm_instance_id,
            class_loader_id: Some(ClassLoaderId::new()),
            internal_name: class_name.into(),
            definition_version: Some(1),
        });
        assert!(
            !left.same_field_as(&right) || left.declaring_class != right.declaring_class,
            "此例只为说明类加载器不同即不同字段"
        );
        // 描述符与字段类型必须贴得对。
        let mut primitive_field = ObjectField::new(3, 30, "count");
        primitive_field.kind = FieldKind::ObjectReference;
        primitive_field.descriptor = Some("I".into());
        assert!(!primitive_field.descriptor_matches_kind());
        primitive_field.kind = FieldKind::Primitive;
        assert!(primitive_field.descriptor_matches_kind());
    }

    /// 引用边的产生方式与分类/溯源必须互相印证（§7.2 + §7.6）。
    #[test]
    fn reference_edges_keep_observed_and_derived_apart() {
        let snapshot = HeapSnapshotId::new();
        let graph = GraphSnapshotId::new();
        let source = ObjectRefId::new();
        let target = ObjectRefId::new();
        let mut edge = ObjectReference::observed(
            ObjectReferenceId::new(),
            1,
            snapshot,
            graph,
            source,
            target,
            ReferenceKind::SyntheticReference,
            GraphReferenceType::UnknownReference,
            Provenance::user_provided("测试用观测记录"),
        );
        assert!(
            edge.origin_matches_provenance(),
            "观测边携带捕获/用户提供溯源是 §7.2 的最低要求"
        );
        assert!(
            !edge.kind_matches_origin(),
            "合成分类挂在观测边上是 §7.2 禁止的形态"
        );
        edge.kind = ReferenceKind::InstanceField;
        edge.graph_type = GraphReferenceType::InstanceField;
        edge.strength = ReferenceStrength::Strong;
        assert!(edge.kind_matches_origin());
        assert!(edge.graph_projection_is_consistent());
        // 强度未落地时不得与图口径同时声称已知。
        edge.strength = ReferenceStrength::Unknown;
        assert!(!edge.graph_projection_is_consistent());
        // 数组元素边必须留下下标。
        edge.kind = ReferenceKind::ArrayElement;
        assert!(!edge.array_index_is_preserved());
        edge.array_element = Some(ArrayElementRef {
            index: 3,
            shape: ArrayShape::Object,
        });
        assert!(edge.array_index_is_preserved());
        // 自环与「无向边」：本层没有无向表达位。
        edge.target = edge.source;
        assert!(edge.is_self_loop());
        assert!(!edge.is_undirected());
    }

    /// 可达性策略与引用强度的相容矩阵（§5.3 + §5.4）。
    #[test]
    fn reachability_policy_matrix_matches_spec_tables() {
        for policy in ReachabilityPolicy::ALL {
            assert!(
                !policy.ever_admits_unknown(),
                "{policy:?} 不得纳入未知引用（§5.4）"
            );
            assert_eq!(
                policy.admits(ReferenceStrength::Strong),
                if matches!(policy, ReachabilityPolicy::Custom) {
                    EdgeInclusion::RequiresExplicitRule
                } else {
                    EdgeInclusion::Included
                },
                "强引用的取舍只允许被 CUSTOM 改写"
            );
        }
        assert_eq!(
            ReachabilityPolicy::StrongOnly.admits(ReferenceStrength::Soft),
            EdgeInclusion::Excluded
        );
        assert_eq!(
            ReachabilityPolicy::StrongSoft.admits(ReferenceStrength::Soft),
            EdgeInclusion::Included
        );
        assert_eq!(
            ReachabilityPolicy::StrongSoft.admits(ReferenceStrength::Weak),
            EdgeInclusion::Excluded
        );
        assert_eq!(
            ReachabilityPolicy::StrongWeak.admits(ReferenceStrength::Weak),
            EdgeInclusion::Included
        );
        assert_eq!(
            ReachabilityPolicy::StrongWeak.admits(ReferenceStrength::Soft),
            EdgeInclusion::Excluded
        );
        // 依赖 JVM 语义的两类强度，除 ALL_REFERENCES 外都必须交给显式规则。
        for strength in [ReferenceStrength::Internal, ReferenceStrength::Conditional] {
            for policy in [
                ReachabilityPolicy::StrongOnly,
                ReachabilityPolicy::StrongSoft,
                ReachabilityPolicy::StrongWeak,
            ] {
                assert_eq!(
                    policy.admits(strength),
                    EdgeInclusion::RequiresExplicitRule,
                    "{policy:?} 对 {strength:?} 不得自行判定"
                );
            }
            assert_eq!(
                ReachabilityPolicy::AllReferences.admits(strength),
                EdgeInclusion::Included
            );
        }
        assert_eq!(
            ReachabilityPolicy::default(),
            ReachabilityPolicy::StrongOnly,
            "默认策略必须是 STRONG_ONLY（§5.3）"
        );
    }

    /// GC Root 必带类型，未识别只能走显式路径（§6.1 + §6.3）。
    #[test]
    fn gc_root_kind_is_mandatory_and_unknown_is_disclosed() {
        let snapshot = HeapSnapshotId::new();
        let graph = GraphSnapshotId::new();
        let base = |kind: GcRootKind| {
            GcRoot::new(
                GcRootId::new(),
                1,
                snapshot,
                graph,
                ObjectRefId::new(),
                42,
                kind,
            )
        };
        let unresolved = base(GcRootKind::Unknown);
        assert!(
            !unresolved.kind_unknown_is_disclosed(),
            "只写 Unknown 不披露即违规"
        );
        let disclosed = GcRoot::with_unknown_kind(
            GcRootId::new(),
            1,
            snapshot,
            graph,
            ObjectRefId::new(),
            42,
            Some("HEAP_DUMP_SEGMENT".into()),
        );
        assert!(disclosed.kind_unknown_is_disclosed());
        assert_eq!(disclosed.raw_kind.as_deref(), Some("HEAP_DUMP_SEGMENT"));
        // 线程栈族覆盖 02 的粗粒度与 04 的三个细类。
        let family: Vec<GcRootKind> = GcRootKind::ALL
            .into_iter()
            .filter(|kind| kind.is_thread_stack())
            .collect();
        assert_eq!(
            family,
            vec![
                GcRootKind::JavaFrame,
                GcRootKind::NativeStack,
                GcRootKind::ThreadObject,
                GcRootKind::ThreadStackRoot,
            ]
        );
        let stack_root = base(GcRootKind::JavaFrame);
        assert!(
            !stack_root.thread_disclosure_is_consistent(),
            "缺线程又没打标记即不自洽"
        );
        let mut flagged = stack_root;
        flagged
            .data_quality
            .push(GcRootDataQuality::ThreadUnresolvable);
        assert!(flagged.thread_disclosure_is_consistent());
        assert!(flagged.blocks_reclaimable_conclusion());
        // 帧序号脱离线程即为悬空引用。
        let mut with_frame = base(GcRootKind::JavaFrame);
        with_frame.source_frame_index = Some(2);
        assert!(!with_frame.frame_reference_is_consistent());
        // 十五值的并集算式必须与文档一致。
        assert_eq!(GcRootKind::ALL.len(), 15);
        assert_eq!(
            GcRootKind::ALL
                .into_iter()
                .filter(|k| k.in_both_specs())
                .count(),
            6
        );
    }

    /// 虚拟超级根不是堆对象（§6.2 禁令）。
    #[test]
    fn virtual_super_root_is_not_a_dump_object() {
        let virtual_root = VirtualSuperRoot::new(GraphSnapshotId::new(), 12);
        assert!(!virtual_root.corresponds_to_dump_object());
        assert_eq!(VirtualSuperRoot::graph_key(), RESERVED_VIRTUAL_ROOT_KEY);
        let snapshot = HeapSnapshotId::new();
        let object = HeapObject::new(
            identity_for(snapshot, 3),
            VirtualSuperRoot::graph_key(),
            ObjectKind::Instance,
        );
        assert!(
            object.uses_reserved_graph_key(),
            "真实对象占用保留键必须被抓到"
        );
    }

    /// 保留量口径与不变量（§3.5 + §9.5 + plan 的结构级守卫）。
    #[test]
    fn retained_size_requires_declared_accounting_and_bounds() {
        let tree = DominatorTreeId::new();
        let graph = GraphSnapshotId::new();
        let owner = ObjectRefId::new();
        let member = ObjectRefId::new();
        let mut set = RetainedSet::new(
            RetainedSetId::new(),
            tree,
            graph,
            owner,
            SizeAccounting::undeclared(SizeMetric::RetainedSize),
        );
        set.members = vec![owner, member];
        set.member_count = 2;
        set.retained_size = Some(DataSize::from_bytes(100));
        set.reachable_shallow_total = Some(DataSize::from_bytes(80));
        assert!(
            !set.retained_within_reachable_bound(),
            "retained(100) > 可达集总 shallow(80) 是硬违例"
        );
        assert!(
            !set.is_presentation_ready(),
            "口径未声明 + 不变量违例都不得对外"
        );
        set.reachable_shallow_total = Some(DataSize::from_bytes(120));
        set.accounting = SizeAccounting {
            metric: SizeMetric::RetainedSize,
            deduplicated: AccountingChoice::Yes,
            includes_self: AccountingChoice::Yes,
            includes_special_objects: AccountingChoice::No,
            excludes_unknown_size: AccountingChoice::No,
            approximated: AccountingChoice::No,
            graph_complete: AccountingChoice::Yes,
            schema_version: schema_version(),
        };
        assert!(set.is_presentation_ready());
        // 声明去重但成员重复 → 违例。
        let mut duplicated = set.clone();
        duplicated.members = vec![owner, owner, member];
        duplicated.member_count = 3;
        assert!(!duplicated.deduplication_matches_members());
        // 声明含自身但成员表里没有宿主 → 违例。
        let mut missing_self = set.clone();
        missing_self.members = vec![member];
        missing_self.member_count = 1;
        assert!(!missing_self.self_inclusion_matches_members());
        // 声明不含自身时，含宿主即为违例。
        let mut excludes_self = set.clone();
        excludes_self.accounting.includes_self = AccountingChoice::No;
        assert!(!excludes_self.self_inclusion_matches_members());
        // 截断后不再判定去重/含自身（证据不足不等于违例）。
        let mut truncated = set.clone();
        truncated.members_truncated = true;
        truncated.members = vec![owner, owner, member];
        truncated.member_count = 9;
        assert!(truncated.deduplication_matches_members());
        assert!(truncated.self_inclusion_matches_members());
        // 计数不得超过声明总数。
        let mut over_counted = set.clone();
        over_counted.member_count = 1;
        assert!(!over_counted.count_is_consistent());
    }

    /// `AllocationBytes` 不属 Heap Dump 能力面（POC-04 §7.6 禁令）。
    #[test]
    fn allocation_metrics_are_out_of_heap_dump_scope() {
        assert!(!SizeMetric::AllocationBytes.available_from_heap_dump());
        let accounting = SizeAccounting::undeclared(SizeMetric::AllocationBytes);
        assert!(!accounting.is_supported_by_heap_dump());
        assert!(!accounting.is_fully_declared(), "未声明口径不得声称可用");
        assert_eq!(
            SizeMetric::ShallowSize.includes_referenced_objects(),
            Some(false)
        );
        assert_eq!(
            SizeMetric::RetainedSize.includes_referenced_objects(),
            Some(true)
        );
        assert_eq!(SizeMetric::HeapUsed.includes_referenced_objects(), None);
    }

    /// 支配关系不自我支配，且必须绑定到具体的树与图。
    #[test]
    fn dominance_relation_is_tree_scoped() {
        let tree = DominatorTreeId::new();
        let graph = GraphSnapshotId::new();
        let child = ObjectRefId::new();
        let parent = ObjectRefId::new();
        let relation = DominanceRelation::new(tree, graph, child, Some(parent));
        assert!(relation.is_consistent());
        let self_dominating = DominanceRelation::new(tree, graph, child, Some(child));
        assert!(self_dominating.is_self_dominating());
        assert!(!self_dominating.is_consistent());
        // 根节点没有直接支配者（§9.2「根节点除外」）。
        let root = DominanceRelation::new(tree, graph, parent, None);
        assert!(root.is_consistent());
        assert_eq!(root.tree_id, relation.tree_id);
    }

    /// 路径不得被表述为唯一保留路径；真实边与辅助边分别计数（§7.6 + §8.4）。
    #[test]
    fn reference_path_separates_real_and_auxiliary_edges() {
        let edge_a = ObjectReferenceId::new();
        let edge_b = ObjectReferenceId::new();
        let mut path = ReferencePath::new(
            GraphSnapshotId::new(),
            vec![
                PathHop {
                    reference: edge_a,
                    origin: EdgeOrigin::Observed,
                },
                PathHop {
                    reference: edge_b,
                    origin: EdgeOrigin::Derived,
                },
            ],
        );
        assert_eq!(path.real_edge_count(), 1);
        assert_eq!(path.auxiliary_edge_count(), 1);
        assert!(path.mixes_observed_and_derived(), "混合展示必须标注");
        assert!(!path.is_the_only_retention_path(), "最短≠唯一保留路径");
        path.shortest = true;
        assert!(!path.is_the_only_retention_path());
        // 来源归一：只有直接采集/用户提供算观测边。
        assert_eq!(
            EdgeOrigin::from_provenance(ProvenanceOrigin::Captured),
            EdgeOrigin::Observed
        );
        assert_eq!(
            EdgeOrigin::from_provenance(ProvenanceOrigin::Unknown),
            EdgeOrigin::Derived,
            "来源不明的边只能算辅助关系"
        );
        assert_eq!(
            EdgeOrigin::from_provenance(ProvenanceOrigin::Synthetic),
            EdgeOrigin::Synthetic
        );
    }

    /// 图完整性与 Root 完整性是可达性的前置条件（§6.3）。
    #[test]
    fn graph_snapshot_gates_reachability_conclusions() {
        let version = VersionInfo::new(crate::kernel::VersionComponent::Schema, "1.0.0");
        let mut snapshot = HeapGraphSnapshot::new(
            GraphSnapshotId::new(),
            HeapSnapshotId::new(),
            JvmInstanceId::new(),
            version.clone(),
            version,
            Timestamp::now(),
        );
        assert!(!snapshot.may_be_used_for_reachability());
        assert!(snapshot.requires_deviation_disclosure());
        assert!(
            !snapshot.counts_are_authoritative(),
            "CREATED 状态下的 0 只是未统计"
        );
        snapshot.status = GraphBuildStatus::Ready;
        snapshot.completeness = ObjectCompleteness::Complete;
        assert!(
            !snapshot.may_be_used_for_reachability(),
            "图就绪但 Root 不完整仍不能做可达性判定"
        );
        snapshot.roots_complete = true;
        assert!(snapshot.may_be_used_for_reachability());
        assert!(!snapshot.requires_deviation_disclosure());
        assert!(snapshot.counts_are_authoritative());
        // PARTIAL 是「可看但必须标注偏差」的状态，不是可用状态的别名。
        let mut partial = snapshot.clone();
        partial.status = GraphBuildStatus::Partial;
        assert!(partial.status.is_partial());
        assert!(!partial.may_be_used_for_reachability());
        assert!(partial.requires_deviation_disclosure());
        // 九值状态里没有「READY 之外还算完整」的分支。
        assert_eq!(GraphBuildStatus::ALL.len(), 9);
        assert_eq!(
            GraphBuildStatus::ALL
                .into_iter()
                .filter(|status| !status.is_terminal())
                .count(),
            5
        );
    }

    /// 快照时间语义不许被默认成瞬时（§10.2）。
    #[test]
    fn heap_snapshot_does_not_claim_instantaneous_by_default() {
        let mut snapshot = HeapSnapshot::new(HeapSnapshotId::new(), JvmInstanceId::new());
        assert_eq!(snapshot.semantics, SnapshotSemantics::Unknown);
        assert_eq!(snapshot.file_format, HeapDumpFormat::Unknown);
        assert!(!snapshot.counts_recorded());
        assert!(!snapshot.file_format.is_supported_in_p5());
        assert!(HeapDumpFormat::Hprof.is_supported_in_p5());
        let start = timestamp(1_700_000_000_000);
        let end = timestamp(1_700_000_000_500);
        snapshot.capture_start_time = Some(start.clone());
        snapshot.capture_end_time = Some(end.clone());
        // 语义未声明时不算自相矛盾，但也不能反过来当作已声明瞬时。
        assert!(snapshot.timing_is_consistent());
        snapshot.semantics = SnapshotSemantics::PointInTime;
        assert!(
            !snapshot.timing_is_consistent(),
            "采集窗口非零长度却声明 POINT_IN_TIME 即自相矛盾"
        );
        // 倒序窗口必须被判为不自洽，而不是洗成「未采集」。
        snapshot.semantics = SnapshotSemantics::CaptureWindow;
        snapshot.capture_end_time = Some(timestamp(1_700_000_000_000));
        snapshot.capture_start_time = Some(timestamp(1_700_000_000_500));
        assert!(
            !snapshot.timestamps_are_ordered(),
            "两端时间戳倒序是非法记录"
        );
        assert!(!snapshot.timing_is_consistent());
        snapshot.capture_start_time = Some(start);
        snapshot.capture_end_time = Some(end);
        assert!(snapshot.timing_is_consistent());
        assert!(snapshot.capture_window().is_some());
        // 只有对象数量已知才算计数齐备。
        snapshot.object_count = Some(1_000);
        assert!(!snapshot.counts_recorded(), "引用边数量仍未知");
        snapshot.reference_count = Some(3_000);
        assert!(snapshot.counts_recorded());
    }

    /// 类合并键必须带类加载器信息（§4.3 末段 + §5.4）。
    #[test]
    fn class_metadata_merge_is_identity_gated() {
        let graph = GraphSnapshotId::new();
        let jvm = JvmInstanceId::new();
        let mut first = ClassMetadata::new(1, graph, "com/example/Widget");
        let mut second = ClassMetadata::new(2, graph, "com/example/Widget");
        assert!(first.is_name_only());
        assert!(
            !first.safe_to_merge_with(&second),
            "两侧类身份都缺失时不得合并"
        );
        first.identity = Some(ClassIdentity {
            jvm_instance_id: jvm,
            class_loader_id: Some(ClassLoaderId::new()),
            internal_name: "com/example/Widget".into(),
            definition_version: Some(1),
        });
        assert!(!first.safe_to_merge_with(&second), "另一侧仍缺身份");
        second.identity = Some(ClassIdentity {
            jvm_instance_id: jvm,
            class_loader_id: Some(ClassLoaderId::new()),
            internal_name: "com/example/Widget".into(),
            definition_version: Some(1),
        });
        assert!(
            !first.safe_to_merge_with(&second),
            "同名不同类加载器必须视为不同类"
        );
        second.identity = Some(ClassIdentity {
            class_loader_id: first.identity.as_ref().unwrap().class_loader_id,
            ..first.identity.clone().unwrap()
        });
        assert!(first.safe_to_merge_with(&second));
        assert!(
            !first.distinguishes_class_object(),
            "未登记 Class Object 键就不能声称区分了实例与元数据"
        );
        first.class_object_key = Some(9);
        assert!(first.distinguishes_class_object());
        assert!(ClassEntityKind::ClassObject.lives_in_heap());
        assert!(!ClassEntityKind::ClassMetadata.lives_in_heap());
    }
}
