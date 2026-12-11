//! 五族统一指标（WP-P7-005；`JPA-03-002 §7`）。
//!
//! # 为什么规则表必须**建一次、反复用**
//!
//! [`MetricDefinition`] 的 `id` 是 `MetricId`（UUIDv7），而 `JPA-02-012 §8.5` 的
//! 序列身份是「相同 metric_id + 相同维度 = 相同序列」。如果每次采样都现构一张
//! 规则表，每个点就会带一个**新** metric_id——曲线在库里碎成一片长度为 1 的序列，
//! 而所有单点断言（点数、值、quality）仍然全绿。所以本模块的入口是
//! [`MetricCatalog`]：一次性分配全部身份，之后只读。
//! 用例 `catalog_reuses_one_metric_id_across_samples` 钉的就是这一条。
//!
//! # 统一指标名逐字取 `§7`
//!
//! `§7.3`/`§7.4`/`§7.5`/`§7.6` 给的是**点分名**（`jvm.memory.heap.used` 一类），
//! 本模块按原文建常量，不做任何「更简洁」的改写——这些名字会被 CLI、报告与
//! `metric_aggregate` 引用，改一个字符就等于换指标。
//!
//! **例外是 CPU**（`§7.2`）：那一节给的是**语义名**（`ProcessCpuTime`、
//! `SystemLoadAverage`）而不是统一指标名，规范没写点分形式。本模块因此自行
//! 定名并登记偏差；命名规则与其余四族一致（`jvm.*` = JVM 自报维度、
//! `host.*` = 宿主机维度），而这正是 `§7.2` 注 3/4 与计划「`JVM_Cpu` 与
//! `HostCpu` 必须分列」要求的分界。
//!
//! # 语义类型缺位（`MetricSemanticType` 无类加载 / 缓冲区 / 负载 / 运行时长）
//!
//! `domain::metric::MetricSemanticType` 只有 14 值（`§8.6`），**没有**类加载、
//! 缓冲区、系统负载、运行时长、编译耗时五个语义。四条出路里：
//!
//! * 借用 `MemoryUsage` 表达缓冲区 —— 会把 Direct Buffer 用量并入内存曲线，
//!   Stage 6 的堆资源评估就会拿错分母；
//! * 借用 `CpuUtilization` 表达 `SystemLoadAverage` —— `§7.2` 注 4 **明写**
//!   「SystemLoadAverage 不是 CPU 使用率」，直接违反规范；
//! * 借用 `GcDuration` 表达编译耗时 / `CpuTime` 表达 uptime —— 都是把两个
//!   不同的量塞进同一条检索键；
//! * 走 `Unknown` —— `§24.10` 第 3 条禁止把未知值当兜底。
//!
//! 故一律 `Custom` + 固定 tag 表（[`CUSTOM_SEMANTIC_ATTRIBUTE`] 与
//! [`custom_semantic_tags`]），并登记偏差。

use std::collections::BTreeMap;

use jpa_collector_core::json::Value;
use jpa_domain::ids::MetricId;
use jpa_domain::metric::{
    AggregationType, MetricDefinition, MetricScope, MetricSemanticType, MetricType, MetricUnit,
    MetricValueType, SamplingMethod,
};
use jpa_kernel::{JvmInstanceId, Timestamp};

use crate::normalizer::{extract, AttributeRule, AttributeSnapshot, Extraction, Normalizer};

// ───────────────────────────── 统一指标名（§7 原文） ─────────────────────────────

/// 统一指标名常量。`§7` 给了的按原文逐字，没给的（CPU 族、按需族）在本模块定名。
pub mod name {
    /// `§7.3`：`HeapMemoryUsage.used → jvm.memory.heap.used`
    pub const HEAP_USED: &str = "jvm.memory.heap.used";
    /// `§7.3`
    pub const HEAP_COMMITTED: &str = "jvm.memory.heap.committed";
    /// `§7.3`
    pub const HEAP_MAX: &str = "jvm.memory.heap.max";
    /// `§7.3`
    pub const NONHEAP_USED: &str = "jvm.memory.nonheap.used";
    /// `§7.3`：分代明细走 pool 维度（同一指标名 + `pool` 属性），
    /// 不为每个池发明一个名字——那会让「哪个池在涨」变成一次 schema 变更。
    pub const POOL_USED: &str = "jvm.memory.pool.used";
    /// `§7.3`
    pub const POOL_PEAK_USED: &str = "jvm.memory.pool.peak_used";
    /// `§7.3`
    pub const BUFFER_MEMORY_USED: &str = "jvm.buffer.memory.used";
    /// `§7.3`
    pub const BUFFER_CAPACITY: &str = "jvm.buffer.capacity";
    /// `§3.10` 的 `Count`（规范 `§7.3` 表未列，但不列就丢掉「多少个 buffer」这一维）
    pub const BUFFER_COUNT: &str = "jvm.buffer.count";
    /// `§3.4` 的待 finalize 对象数
    pub const MEMORY_PENDING_FINALIZATION: &str = "jvm.memory.pending_finalization";

    /// `§7.4` 四条逐字
    pub const GC_COUNT: &str = "jvm.gc.collection.count";
    /// `§7.4`
    pub const GC_TIME: &str = "jvm.gc.collection.time";
    /// `§7.4`
    pub const GC_COUNT_DELTA: &str = "jvm.gc.collection.count.delta";
    /// `§7.4`
    pub const GC_TIME_DELTA: &str = "jvm.gc.collection.time.delta";
    /// `§3.6` 的 `LastGcInfo`：计划 §Stage 4 第 3 条要求「最后一次」
    pub const GC_LAST_DURATION: &str = "jvm.gc.last.duration";
    /// 相对 JVM 启动的偏移，**不是** epoch（`§12` 时间语义）
    pub const GC_LAST_START: &str = "jvm.gc.last.start";

    /// `§7.5` 六条逐字
    pub const THREADS_LIVE: &str = "jvm.threads.live";
    /// `§7.5`
    pub const THREADS_PEAK: &str = "jvm.threads.peak";
    /// `§7.5`
    pub const THREADS_DAEMON: &str = "jvm.threads.daemon";
    /// `§7.5`
    pub const THREADS_STARTED_TOTAL: &str = "jvm.threads.started.total";
    /// `§7.5`
    pub const THREADS_CPU_TIME: &str = "jvm.threads.cpu.time";
    /// `§7.5`
    pub const THREADS_USER_TIME: &str = "jvm.threads.user.time";
    /// `§3.7.1` + 计划「`ThreadMXBean` 状态计数」：状态走 `state` 属性而不是
    /// 每个状态一个指标名
    pub const THREADS_STATE_COUNT: &str = "jvm.threads.state.count";

    /// `§7.6` 三条逐字
    pub const CLASSES_LOADED: &str = "jvm.classes.loaded";
    /// `§7.6`
    pub const CLASSES_LOADED_TOTAL: &str = "jvm.classes.loaded.total";
    /// `§7.6`
    pub const CLASSES_UNLOADED_TOTAL: &str = "jvm.classes.unloaded.total";

    /// `§7.2` 给语义不给点分名，本组为自定名（见模块头）。
    /// 前缀 `jvm.` = JVM 自报维度。
    pub const JVM_CPU_PROCESS_TIME: &str = "jvm.cpu.process.time";
    /// JMX 原生估计值：`§7.2` 尾句要求**保留为原始来源指标**
    pub const JVM_CPU_PROCESS_LOAD: &str = "jvm.cpu.process.load";
    /// 宿主机维度：与上面两条不同列
    pub const HOST_CPU_SYSTEM_LOAD: &str = "host.cpu.load";
    /// `§7.2` 注 5/6：JVM 可见逻辑处理器数 ≠ 物理核数 ≠ 容器配额
    pub const JVM_CPU_AVAILABLE_PROCESSORS: &str = "jvm.cpu.available.processors";
    /// `§7.2` 注 4：负载平均值**不是** CPU 使用率，故独立一名
    pub const HOST_LOAD_AVERAGE: &str = "host.load.average";
    /// `§7.2` 差分估算式的产出：与 `JVM_CPU_PROCESS_LOAD` **必须分列**
    pub const JVM_CPU_PROCESS_UTILIZATION_DERIVED: &str = "jvm.cpu.process.utilization.derived";

    /// 非五族但 `§3.1` 要求采的三条
    pub const JVM_UPTIME: &str = "jvm.uptime";
    /// `§3.9`
    pub const COMPILER_TIME: &str = "jvm.compiler.time";
}

/// `Custom` 语义的 tag 键名（写进 `MetricDefinition::attributes`）。
///
/// 键名与值都必须稳定：下游按它枚举「哪些指标是本 crate 自定义语义」，
/// 写成裸串就得靠 grep 对齐两侧。
pub const CUSTOM_SEMANTIC_ATTRIBUTE: &str = "custom_semantic";

/// 本模块用到的全部 `Custom` tag（逐条对应一个缺语义的维度）。
#[must_use]
pub const fn custom_semantic_tags() -> [&'static str; 7] {
    [
        "jvm.classes.*",
        "jvm.buffer.*",
        "jvm.threads.state.count",
        "jvm.memory.pending_finalization",
        "jvm.gc.last.start",
        "jvm.uptime",
        "jvm.compiler.time",
    ]
}

// ───────────────────────────── 采集族（WP-P7-005 五族） ─────────────────────────────

/// 计划 §Stage 4 第 3 条的五族。
///
/// 只用于**报告分组**与 `CollectionScope::Metrics` 的语义过滤——规则的存储键是
/// [`MBeanKey`]（哪个 MBean），两者不是一回事：CPU 族同时吃 `OperatingSystem`
/// 与 `Threading`，Heap 族吃 `Memory` + `MemoryPool` + `BufferPool`。
/// 用族名当存储键就会被迫复制规则。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Family {
    /// Heap（含分代与 pool 明细）
    Heap,
    /// GC（次数 / 耗时 / 最后一次）
    Gc,
    /// Thread（live / daemon / peak + 状态计数）
    Thread,
    /// ClassLoading（loaded / unloaded / total）
    ClassLoading,
    /// CPU（进程 CPU 时间 / 系统负载 / 每线程 CPU）
    Cpu,
}

impl Family {
    /// 五族。
    pub const ALL: [Family; 5] = [
        Family::Heap,
        Family::Gc,
        Family::Thread,
        Family::ClassLoading,
        Family::Cpu,
    ];

    /// 规范/计划用词。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Family::Heap => "HEAP",
            Family::Gc => "GC",
            Family::Thread => "THREAD",
            Family::ClassLoading => "CLASS_LOADING",
            Family::Cpu => "CPU",
        }
    }

    /// 本族涉及的 MBean。
    #[must_use]
    pub const fn mbeans(self) -> &'static [MBeanKey] {
        match self {
            Family::Heap => &[MBeanKey::Memory, MBeanKey::MemoryPool, MBeanKey::BufferPool],
            Family::Gc => &[MBeanKey::GarbageCollector],
            Family::Thread => &[MBeanKey::Threading],
            Family::ClassLoading => &[MBeanKey::ClassLoading],
            Family::Cpu => &[MBeanKey::OperatingSystem, MBeanKey::Threading],
        }
    }
}

/// 规则表的存储键 = `§3.1` 的 MBean 身份。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum MBeanKey {
    /// `java.lang:type=Runtime`
    Runtime,
    /// `java.lang:type=OperatingSystem`
    OperatingSystem,
    /// `java.lang:type=Memory`
    Memory,
    /// `java.lang:type=MemoryPool,name=*`
    MemoryPool,
    /// `java.lang:type=GarbageCollector,name=*`
    GarbageCollector,
    /// `java.lang:type=Threading`
    Threading,
    /// `java.lang:type=ClassLoading`
    ClassLoading,
    /// `java.lang:type=Compilation`
    Compilation,
    /// `java.nio:type=BufferPool,name=*`
    BufferPool,
}

impl MBeanKey {
    /// 全部键。
    pub const ALL: [MBeanKey; 9] = [
        MBeanKey::Runtime,
        MBeanKey::OperatingSystem,
        MBeanKey::Memory,
        MBeanKey::MemoryPool,
        MBeanKey::GarbageCollector,
        MBeanKey::Threading,
        MBeanKey::ClassLoading,
        MBeanKey::Compilation,
        MBeanKey::BufferPool,
    ];

    /// 把**具体** ObjectName 归类（通配项带 `name=xxx` 后缀）。
    ///
    /// 不用 `starts_with` 一把梭：`java.lang:type=MemoryPool,name=G1 Old Gen` 与
    /// `java.lang:type=Memory` 共享前缀 `java.lang:type=Memory`，按前缀匹配会把
    /// 内存池规则套到堆总量上，产出一堆同名不同义的指标点。
    /// 因此先精确比对 `type=` 段，再按 domain 消歧（`java.nio` 只有一个键）。
    ///
    /// 分隔符纪律：`ObjectName` 的**域与键属性表之间是 `:`**，键属性之间才是 `,`。
    /// 拿 `split(',')` 的第一段当 domain、又在逗号段里找 `starts_with("type=")`，
    /// 会因为首段实为 `java.lang:type=Runtime` 而一条都匹配不上——九个键全落
    /// `None`，归一化静默退化为「不产任何点」，且空表本身是合法返回值，
    /// 不会有任何报错。故这里先按 `:` 切域，再在剩余键属性里精确找 `type=`。
    #[must_use]
    pub fn classify(object_name: &str) -> Option<Self> {
        let (domain, key_properties) = object_name.split_once(':')?;
        let domain = domain.trim();
        let type_segment = key_properties
            .split(',')
            .map(str::trim)
            .find(|part| part.starts_with("type="))
            .map(|part| part["type=".len()..].trim())?;
        match (domain, type_segment) {
            ("java.lang", "Runtime") => Some(MBeanKey::Runtime),
            ("java.lang", "OperatingSystem") => Some(MBeanKey::OperatingSystem),
            ("java.lang", "Memory") => Some(MBeanKey::Memory),
            ("java.lang", "MemoryPool") => Some(MBeanKey::MemoryPool),
            ("java.lang", "GarbageCollector") => Some(MBeanKey::GarbageCollector),
            ("java.lang", "Threading") => Some(MBeanKey::Threading),
            ("java.lang", "ClassLoading") => Some(MBeanKey::ClassLoading),
            ("java.lang", "Compilation") => Some(MBeanKey::Compilation),
            ("java.nio", "BufferPool") => Some(MBeanKey::BufferPool),
            _ => None,
        }
    }

    /// `§3.1` 表里的 ObjectName 原文（通配项含 `name=*`）。
    #[must_use]
    pub const fn pattern(self) -> &'static str {
        match self {
            MBeanKey::Runtime => "java.lang:type=Runtime",
            MBeanKey::OperatingSystem => "java.lang:type=OperatingSystem",
            MBeanKey::Memory => "java.lang:type=Memory",
            MBeanKey::MemoryPool => "java.lang:type=MemoryPool,name=*",
            MBeanKey::GarbageCollector => "java.lang:type=GarbageCollector,name=*",
            MBeanKey::Threading => "java.lang:type=Threading",
            MBeanKey::ClassLoading => "java.lang:type=ClassLoading",
            MBeanKey::Compilation => "java.lang:type=Compilation",
            MBeanKey::BufferPool => "java.nio:type=BufferPool,name=*",
        }
    }

    /// `§8.1` 的默认采样间隔（秒）。取 `None` 表示「按需，不进高频轮询」。
    ///
    /// 这张表住在 metrics 而不是 sampling：`§8.1` 的分组就是按 MBean 分的，
    /// 两处各写一份就会出现「调度按 5 s 跑、规则表按 10 s 声明」。
    #[must_use]
    pub const fn default_interval_seconds(self) -> Option<u64> {
        match self {
            // 「JVM 基础状态 10 秒」
            MBeanKey::Runtime => Some(10),
            // 「CPU 指标 5 秒」
            MBeanKey::OperatingSystem => Some(5),
            // 「Heap/Non-Heap 5 秒」
            MBeanKey::Memory => Some(5),
            // 「Memory Pool 10 秒」
            MBeanKey::MemoryPool => Some(10),
            // 「GC 指标 5 秒」
            MBeanKey::GarbageCollector => Some(5),
            // 「线程数量 5 秒」；线程详细信息按需 ⇒ 见 `on_demand_specs`
            MBeanKey::Threading => Some(5),
            // 「类加载 10 秒」
            MBeanKey::ClassLoading => Some(10),
            // `§8.1` 未单列编译组 ⇒ 与 JVM 基础状态同频
            MBeanKey::Compilation => Some(10),
            // 「Buffer Pool 10 秒」
            MBeanKey::BufferPool => Some(10),
        }
    }

    /// 本键的候选属性（转 `§3.1` 表，披露用）。
    #[must_use]
    pub fn spec(self) -> Option<crate::mbeans::MBeanSpec> {
        crate::mbeans::ALL_MBEANS
            .iter()
            .copied()
            .find(|candidate| candidate.object_name == self.pattern())
    }
}

// ───────────────────────────── 规则表构造 ─────────────────────────────

/// 一条统一指标声明（规则表的输入）。
struct MetricSpec {
    /// 统一指标名（[`name`] 常量）
    unified: &'static str,
    /// MBean 属性名
    attribute: &'static str,
    /// 复合属性槽位（标量属性为 `""`）
    slot: &'static str,
    semantic: MetricSemanticType,
    metric_type: MetricType,
    value_type: MetricValueType,
    unit: MetricUnit,
    scope: MetricScope,
    extract: fn(&Value) -> Extraction,
    /// `Custom` 语义时的 tag
    custom_tag: Option<&'static str>,
}

impl MetricSpec {
    /// 无符号标量属性（计数、字节数）。
    const fn unsigned(
        unified: &'static str,
        attribute: &'static str,
        semantic: MetricSemanticType,
        metric_type: MetricType,
        unit: MetricUnit,
        scope: MetricScope,
    ) -> Self {
        Self {
            unified,
            attribute,
            slot: "",
            semantic,
            metric_type,
            value_type: MetricValueType::UnsignedInteger,
            unit,
            scope,
            extract: extract::unsigned,
            custom_tag: None,
        }
    }

    /// `Custom` 语义的无符号标量属性（模块头三条出路的落点）。
    const fn custom_unsigned(
        unified: &'static str,
        attribute: &'static str,
        metric_type: MetricType,
        unit: MetricUnit,
        scope: MetricScope,
        tag: &'static str,
    ) -> Self {
        Self {
            unified,
            attribute,
            slot: "",
            semantic: MetricSemanticType::Custom,
            metric_type,
            value_type: MetricValueType::UnsignedInteger,
            unit,
            scope,
            extract: extract::unsigned,
            custom_tag: Some(tag),
        }
    }

    /// 复合属性的一条槽位规则。
    const fn slotted(
        unified: &'static str,
        attribute: &'static str,
        slot: &'static str,
        semantic: MetricSemanticType,
        metric_type: MetricType,
        unit: MetricUnit,
        scope: MetricScope,
        extract: fn(&Value) -> Extraction,
    ) -> Self {
        Self {
            unified,
            attribute,
            slot,
            semantic,
            metric_type,
            value_type: MetricValueType::UnsignedInteger,
            unit,
            scope,
            extract,
            custom_tag: None,
        }
    }
}

/// 由声明造出可执行的规则（在此**一次性**分配 `MetricId`）。
fn build_rule(spec: &MetricSpec, metric_id: MetricId) -> AttributeRule {
    let mut definition = MetricDefinition::new(
        spec.unified,
        spec.semantic,
        spec.metric_type,
        spec.value_type,
        spec.unit,
        spec.scope,
    );
    definition.description = Some(if spec.slot.is_empty() {
        format!("{} ← {}", spec.unified, spec.attribute)
    } else {
        format!("{} ← {}.{}", spec.unified, spec.attribute, spec.slot)
    });
    definition.with_sampling(sampling_method(spec.metric_type));
    // `§7.1` 要求每项指标定义 Aggregation Policy：这里按类型给最小合规集，
    // 而不是留空——留空会让 Stage 9 的 `metric_aggregate` 降采样层无据可选。
    for aggregation in default_aggregations(spec.metric_type) {
        definition.with_aggregation(*aggregation);
    }
    if let Some(tag) = spec.custom_tag {
        definition
            .attributes
            .insert(CUSTOM_SEMANTIC_ATTRIBUTE.to_string(), tag.to_string());
    }
    AttributeRule {
        attribute: spec.attribute,
        slot: spec.slot,
        metric_id,
        definition,
        extract: spec.extract,
    }
}

/// 采样方式：派生量走 `Derived`，其余是定时轮询（`§8.1`）。
const fn sampling_method(metric_type: MetricType) -> SamplingMethod {
    match metric_type {
        MetricType::Derived => SamplingMethod::Derived,
        _ => SamplingMethod::PeriodicPoll,
    }
}

/// 按类型给的最小合规聚合（`§20.4` 的兼容矩阵由 `domain` 判，这里只提候选，
/// 违规项由 [`MetricDefinition::invalid_aggregations`] 检出而不是在此重复）。
const fn default_aggregations(metric_type: MetricType) -> &'static [AggregationType] {
    match metric_type {
        MetricType::Counter => &[
            AggregationType::Sum,
            AggregationType::Delta,
            AggregationType::Last,
        ],
        MetricType::Rate | MetricType::Derived => &[AggregationType::Avg, AggregationType::Max],
        MetricType::Gauge => &[
            AggregationType::Avg,
            AggregationType::Max,
            AggregationType::Last,
        ],
        _ => &[AggregationType::Last],
    }
}

// ───────────────────────────── 各族规则表（§7 逐字名） ─────────────────────────────

/// `§7.3` 堆与非堆（`MemoryMXBean`）。
///
/// `NonHeapMemoryUsage` 只映射 `used`：`§7.3` 表里就只给了这一条，而 Metaspace
/// 的 committed/max 在 MemoryPool 明细里已有同名维度，两处再产一遍就会出现
/// 「同一条曲线两个 metric_id」。
const MEMORY_SPECS: &[MetricSpec] = &[
    MetricSpec::slotted(
        name::HEAP_USED,
        "HeapMemoryUsage",
        "used",
        MetricSemanticType::HeapUsage,
        MetricType::Gauge,
        MetricUnit::Byte,
        MetricScope::Jvm,
        extract::used_bytes,
    ),
    MetricSpec::slotted(
        name::HEAP_COMMITTED,
        "HeapMemoryUsage",
        "committed",
        MetricSemanticType::HeapUsage,
        MetricType::Gauge,
        MetricUnit::Byte,
        MetricScope::Jvm,
        extract::committed_bytes,
    ),
    MetricSpec::slotted(
        name::HEAP_MAX,
        "HeapMemoryUsage",
        "max",
        MetricSemanticType::HeapUsage,
        MetricType::Gauge,
        MetricUnit::Byte,
        MetricScope::Jvm,
        extract::max_bytes,
    ),
    MetricSpec::slotted(
        name::NONHEAP_USED,
        "NonHeapMemoryUsage",
        "used",
        MetricSemanticType::MemoryUsage,
        MetricType::Gauge,
        MetricUnit::Byte,
        MetricScope::Jvm,
        extract::used_bytes,
    ),
    MetricSpec::custom_unsigned(
        name::MEMORY_PENDING_FINALIZATION,
        "ObjectPendingFinalizationCount",
        MetricType::Gauge,
        MetricUnit::Count,
        MetricScope::Jvm,
        "jvm.memory.pending_finalization",
    ),
];

/// `§7.3` 分代与池明细（`MemoryPoolMXBean`，通配实例）。
const MEMORY_POOL_SPECS: &[MetricSpec] = &[
    MetricSpec::slotted(
        name::POOL_USED,
        "Usage",
        "used",
        MetricSemanticType::MemoryUsage,
        MetricType::Gauge,
        MetricUnit::Byte,
        MetricScope::MemoryPool,
        extract::used_bytes,
    ),
    MetricSpec::slotted(
        name::POOL_PEAK_USED,
        "PeakUsage",
        "used",
        MetricSemanticType::MemoryUsage,
        MetricType::Gauge,
        MetricUnit::Byte,
        MetricScope::MemoryPool,
        extract::used_bytes,
    ),
];

/// `§7.4` 累计两条 + `§3.6` 最后一次两条。
///
/// 累计值在这里是 **Counter**，而 `§7.4` 的 `.delta` 两条是 **Derived**：
/// 差分不是「再采一次」能得到的量，它由前值参与，`MetricType::Counter` 会让
/// 下游以为它是一个可以直接 `sum` 的原始计数。差分点由 [`CounterLedger`] 产，
/// 不在属性规则表里（规则表的输入是「桥回的一个属性」，而差分的输入是两个点）。
const GC_SPECS: &[MetricSpec] = &[
    MetricSpec::unsigned(
        name::GC_COUNT,
        "CollectionCount",
        MetricSemanticType::GcCount,
        MetricType::Counter,
        MetricUnit::Count,
        MetricScope::Jvm,
    ),
    MetricSpec::unsigned(
        name::GC_TIME,
        "CollectionTime",
        MetricSemanticType::GcDuration,
        MetricType::Counter,
        MetricUnit::Millisecond,
        MetricScope::Jvm,
    ),
    MetricSpec::slotted(
        name::GC_LAST_DURATION,
        "LastGcInfo",
        "duration",
        MetricSemanticType::GcDuration,
        MetricType::Gauge,
        MetricUnit::Millisecond,
        MetricScope::Jvm,
        extract::last_gc_duration,
    ),
    MetricSpec {
        unified: name::GC_LAST_START,
        attribute: "LastGcInfo",
        slot: "startTime",
        semantic: MetricSemanticType::Custom,
        metric_type: MetricType::Gauge,
        value_type: MetricValueType::UnsignedInteger,
        // 它是「相对 JVM 启动的毫秒偏移」，不是时长也不是时刻：单位给 ms，
        // 语义走 Custom，避免被读成 epoch。
        unit: MetricUnit::Millisecond,
        scope: MetricScope::Jvm,
        extract: extract::last_gc_start,
        custom_tag: Some("jvm.gc.last.start"),
    },
];

/// `§7.5` 线程数量四条（状态计数与每线程 CPU 走按需面，见 [`ON_DEMAND_SPECS`]）。
const THREAD_SPECS: &[MetricSpec] = &[
    MetricSpec::unsigned(
        name::THREADS_LIVE,
        "ThreadCount",
        MetricSemanticType::ThreadCount,
        MetricType::Gauge,
        MetricUnit::Count,
        MetricScope::Thread,
    ),
    MetricSpec::unsigned(
        name::THREADS_PEAK,
        "PeakThreadCount",
        MetricSemanticType::ThreadCount,
        MetricType::Gauge,
        MetricUnit::Count,
        MetricScope::Thread,
    ),
    MetricSpec::unsigned(
        name::THREADS_DAEMON,
        "DaemonThreadCount",
        MetricSemanticType::ThreadCount,
        MetricType::Gauge,
        MetricUnit::Count,
        MetricScope::Thread,
    ),
    // `§7.5` 尾句：「线程数量是瞬时状态或累计计数，必须区分」——
    // 这一条是 Counter，上面三条是 Gauge。混成 Gauge 会让累计量被 `avg` 掉。
    MetricSpec::unsigned(
        name::THREADS_STARTED_TOTAL,
        "TotalStartedThreadCount",
        MetricSemanticType::ThreadCount,
        MetricType::Counter,
        MetricUnit::Count,
        MetricScope::Thread,
    ),
];

/// `§7.6` 类加载三条（`Custom` 语义 + tag）。
const CLASS_SPECS: &[MetricSpec] = &[
    MetricSpec::custom_unsigned(
        name::CLASSES_LOADED,
        "LoadedClassCount",
        MetricType::Gauge,
        MetricUnit::Count,
        MetricScope::Jvm,
        "jvm.classes.*",
    ),
    // `§7.6` 尾句：「Total 指标必须标记为 Counter」
    MetricSpec::custom_unsigned(
        name::CLASSES_LOADED_TOTAL,
        "TotalLoadedClassCount",
        MetricType::Counter,
        MetricUnit::Count,
        MetricScope::Jvm,
        "jvm.classes.*",
    ),
    MetricSpec::custom_unsigned(
        name::CLASSES_UNLOADED_TOTAL,
        "UnloadedClassCount",
        MetricType::Counter,
        MetricUnit::Count,
        MetricScope::Jvm,
        "jvm.classes.*",
    ),
];

/// `§7.2` CPU 族：JVM 维度与宿主机维度**分列**，原始估计与差分估算**分列**。
const CPU_SPECS: &[MetricSpec] = &[
    MetricSpec {
        unified: name::JVM_CPU_PROCESS_TIME,
        attribute: "ProcessCpuTime",
        slot: "",
        semantic: MetricSemanticType::CpuTime,
        metric_type: MetricType::Counter,
        value_type: MetricValueType::UnsignedInteger,
        // JDK 契约：`getProcessCpuTime()` 单位是**纳秒**
        unit: MetricUnit::Nanosecond,
        scope: MetricScope::Process,
        extract: extract::unsigned,
        custom_tag: None,
    },
    MetricSpec {
        unified: name::JVM_CPU_PROCESS_LOAD,
        attribute: "ProcessCpuLoad",
        slot: "",
        semantic: MetricSemanticType::CpuUtilization,
        metric_type: MetricType::Gauge,
        value_type: MetricValueType::FloatingPoint,
        unit: MetricUnit::Ratio,
        scope: MetricScope::Process,
        extract: extract::ratio,
        custom_tag: None,
    },
    MetricSpec {
        unified: name::HOST_CPU_SYSTEM_LOAD,
        attribute: "SystemCpuLoad",
        slot: "",
        semantic: MetricSemanticType::CpuUtilization,
        metric_type: MetricType::Gauge,
        value_type: MetricValueType::FloatingPoint,
        unit: MetricUnit::Ratio,
        // `§7.2` 注 3：系统维度 → Host 作用域，与 Process 不同列
        scope: MetricScope::Host,
        extract: extract::ratio,
        custom_tag: None,
    },
    MetricSpec::unsigned(
        name::JVM_CPU_AVAILABLE_PROCESSORS,
        "AvailableProcessors",
        MetricSemanticType::CpuUtilization,
        MetricType::Gauge,
        MetricUnit::CpuCore,
        MetricScope::Jvm,
    ),
    MetricSpec {
        unified: name::HOST_LOAD_AVERAGE,
        attribute: "SystemLoadAverage",
        slot: "",
        semantic: MetricSemanticType::Custom,
        metric_type: MetricType::Gauge,
        value_type: MetricValueType::FloatingPoint,
        // 负载平均值既不是字节也不是比例，也不是 CPU 利用率（`§7.2` 注 4）。
        // 给 `Unknown` 会被报告打印成「单位未知」——这是**正确**的披露，
        // 而给 `Ratio` 就是撒谎（它可以合法大于 1）。
        unit: MetricUnit::Unknown,
        scope: MetricScope::Host,
        extract: extract::load_average,
        custom_tag: Some("host.load.average"),
    },
];

/// `§3.2` 运行时长 + `§3.9` 编译耗时（都不是五族，但 `§3.1` 要求采）。
const RUNTIME_SPECS: &[MetricSpec] = &[MetricSpec::custom_unsigned(
    name::JVM_UPTIME,
    "Uptime",
    MetricType::Counter,
    MetricUnit::Millisecond,
    MetricScope::Jvm,
    "jvm.uptime",
)];

/// `§3.9`。
const COMPILATION_SPECS: &[MetricSpec] = &[MetricSpec::custom_unsigned(
    name::COMPILER_TIME,
    "TotalCompilationTime",
    MetricType::Counter,
    MetricUnit::Millisecond,
    MetricScope::Jvm,
    "jvm.compiler.time",
)];

/// `§7.3` 最后两条 + `§3.10` 的 `Count`（`Custom` 语义 + tag）。
const BUFFER_SPECS: &[MetricSpec] = &[
    MetricSpec::custom_unsigned(
        name::BUFFER_MEMORY_USED,
        "MemoryUsed",
        MetricType::Gauge,
        MetricUnit::Byte,
        MetricScope::Jvm,
        "jvm.buffer.*",
    ),
    MetricSpec::custom_unsigned(
        name::BUFFER_CAPACITY,
        "TotalCapacity",
        MetricType::Gauge,
        MetricUnit::Byte,
        MetricScope::Jvm,
        "jvm.buffer.*",
    ),
    MetricSpec::custom_unsigned(
        name::BUFFER_COUNT,
        "Count",
        MetricType::Gauge,
        MetricUnit::Count,
        MetricScope::Jvm,
        "jvm.buffer.*",
    ),
];

/// 按需面：`§8.1` 把「线程详细信息」列为**按需**，`§3.7` 追加
/// 「启用线程 CPU 时间测量不能在没有授权和资源评估的情况下自动开启」。
///
/// 因此 `jvm.threads.cpu.time` / `.user.time` **不进默认规则表**。落码后果
/// （必须写清，否则后来人会「顺手」把它们加进 [`THREAD_SPECS`]）：加进默认面
/// 就等于每 5 s 对全部线程调一次 `getThreadInfo`——在上万线程的进程上这会稳定
/// 抖动目标，而 POC-14 的开销画像会把它读成「JMX 监控本身很贵」。
///
/// 另外 `jvm.threads.cpu.time` **不得**从 `CurrentThreadCpuTime` 属性取：
/// 那是「执行这次 JMX 调用的线程」的 CPU 时间，即桥内 JMX agent 线程，
/// 与被观测的目标负载毫无关系。计划说的「每线程 CPU」只能走 `getThreadCpuTime(id)`。
const ON_DEMAND_SPECS: &[MetricSpec] = &[
    MetricSpec {
        unified: name::THREADS_CPU_TIME,
        attribute: "ThreadCpuTime",
        slot: "",
        semantic: MetricSemanticType::CpuTime,
        metric_type: MetricType::Counter,
        value_type: MetricValueType::UnsignedInteger,
        unit: MetricUnit::Nanosecond,
        scope: MetricScope::Thread,
        extract: extract::unsigned,
        custom_tag: None,
    },
    MetricSpec {
        unified: name::THREADS_USER_TIME,
        attribute: "ThreadUserTime",
        slot: "",
        semantic: MetricSemanticType::CpuTime,
        metric_type: MetricType::Counter,
        value_type: MetricValueType::UnsignedInteger,
        unit: MetricUnit::Nanosecond,
        scope: MetricScope::Thread,
        extract: extract::unsigned,
        custom_tag: None,
    },
];

/// 状态计数指标（它的值不是「桥回的某个属性」，而是一次枚举的聚合，
/// 所以规则表里只有定义、抽取器永不被调用；见 [`MetricCatalog::census_points`]）。
const STATE_COUNT_SPEC: MetricSpec = MetricSpec {
    unified: name::THREADS_STATE_COUNT,
    attribute: "ThreadStateCensus",
    slot: "",
    semantic: MetricSemanticType::Custom,
    metric_type: MetricType::Gauge,
    value_type: MetricValueType::UnsignedInteger,
    unit: MetricUnit::Count,
    scope: MetricScope::Thread,
    extract: extract::unsigned,
    custom_tag: Some("jvm.threads.state.count"),
};

// ───────────────────────────── 目录 ─────────────────────────────

/// 一次性分配身份、之后只读的统一指标目录。
#[derive(Debug, Clone)]
pub struct MetricCatalog {
    rules: BTreeMap<MBeanKey, Vec<AttributeRule>>,
    detail: bool,
    state_rule: AttributeRule,
}

impl MetricCatalog {
    /// 建默认目录（五族 + `§3.1` 补充三条 + 缓冲区三条）。
    #[must_use]
    pub fn new() -> Self {
        Self::build(false)
    }

    /// 建含按需面的目录（线程 CPU 时间；调用方**必须**已完成授权与资源评估）。
    #[must_use]
    pub fn with_thread_detail() -> Self {
        Self::build(true)
    }

    fn build(detail: bool) -> Self {
        let mut rules = BTreeMap::new();
        for key in MBeanKey::ALL {
            let built = specs_for(key, detail)
                .into_iter()
                .map(|spec| build_rule(spec, MetricId::new()))
                .collect();
            rules.insert(key, built);
        }
        let state_rule = build_rule(&STATE_COUNT_SPEC, MetricId::new());
        Self {
            rules,
            detail,
            state_rule,
        }
    }

    /// 是否含按需面（[`Self::with_thread_detail`] 为真）。
    #[must_use]
    pub const fn includes_thread_detail(&self) -> bool {
        self.detail
    }

    /// 某个具体 ObjectName 的规则表（未登记的 MBean 返回空表 = 不产点）。
    #[must_use]
    pub fn rules_for(&self, object_name: &str) -> &[AttributeRule] {
        MBeanKey::classify(object_name)
            .and_then(|key| self.rules.get(&key))
            .map_or(&[], Vec::as_slice)
    }

    /// 按 `MBeanKey` 取表。
    #[must_use]
    pub fn rules_by_key(&self, key: MBeanKey) -> &[AttributeRule] {
        self.rules.get(&key).map_or(&[], Vec::as_slice)
    }

    /// 语义类型 → 与之相关的采样组（`§8.1` 的分组投影）。
    ///
    /// 为什么返回「组」而不是「键」：调用方需要在 `Scheduler::poll` **之前**过滤。
    /// `poll` 有副作用（占一个在途名额、推一次轮号），若先 `poll` 再丢掉不相关的
    /// 组，那些组的采样时机就被白白烧掉——下一轮它们仍然到期，于是永远采不全。
    /// 空输入返回空表，由调用方解释成「不限定」（目录不为“未限定”发明一份默认值）。
    #[must_use]
    pub fn groups_for_semantic(
        &self,
        types: &[MetricSemanticType],
    ) -> Vec<crate::sampling::SamplingGroup> {
        let mut out: Vec<crate::sampling::SamplingGroup> = self
            .rules
            .iter()
            .filter(|(_, rules)| {
                rules
                    .iter()
                    .any(|rule| types.contains(&rule.definition.semantic_type))
            })
            .map(|(key, _)| crate::sampling::SamplingGroup::of(*key))
            .collect();
        out.sort_by_key(|group| group.label());
        out.dedup();
        out
    }

    /// 语义类型是否在本目录里有任意一条规则（用于披露「请求了采不到的指标」）。
    #[must_use]
    pub fn covers_semantic(&self, kind: MetricSemanticType) -> bool {
        self.rules
            .values()
            .flatten()
            .any(|rule| rule.definition.semantic_type == kind)
    }

    /// 全部定义（落 `metric_definition` 表用；写库由 `application` 侧负责）。
    #[must_use]
    pub fn definitions(&self) -> Vec<MetricDefinition> {
        self.rules
            .values()
            .flatten()
            .map(|rule| rule.definition.clone())
            .chain(std::iter::once(self.state_rule.definition.clone()))
            .collect()
    }

    /// 状态计数规则（身份由目录持有，因此多次产点仍落同一序列）。
    #[must_use]
    pub const fn state_rule(&self) -> &AttributeRule {
        &self.state_rule
    }

    /// 统一名 → metric_id（报告与 CLI 反查用）。
    #[must_use]
    pub fn metric_id(&self, unified: &str) -> Option<MetricId> {
        self.rules
            .values()
            .flatten()
            .chain(std::iter::once(&self.state_rule))
            .find(|rule| rule.definition.name == unified)
            .map(|rule| rule.metric_id)
    }

    /// 本族涉及的语义类型集合（`CollectionScope::Metrics` 的输入）。
    #[must_use]
    pub fn scope_for(&self, family: Family) -> Vec<MetricSemanticType> {
        let mut out: Vec<MetricSemanticType> = family
            .mbeans()
            .iter()
            .flat_map(|key| self.rules_by_key(*key))
            // 按需面未开时，该规则不在表里，也就不会被请求到——
            // 这条链式过滤是「未授权就不采」在 scope 层的体现。
            .filter(|rule| self.detail || !is_thread_cpu_time(&rule.definition.name))
            .map(|rule| rule.definition.semantic_type)
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// 五族的语义覆盖（收口清单与 `§1.2` 四式之外的一条自检：五族都不得为空）。
    #[must_use]
    pub fn family_semantics(&self) -> Vec<(Family, Vec<MetricSemanticType>)> {
        Family::ALL
            .iter()
            .map(|family| (*family, self.scope_for(*family)))
            .collect()
    }

    /// 规则条数。
    #[must_use]
    pub fn rule_count(&self) -> usize {
        self.rules.values().map(Vec::len).sum()
    }

    /// 全部统一指标名（`§7` 逐字核对用）。
    #[must_use]
    pub fn unified_names(&self) -> Vec<String> {
        self.rules
            .values()
            .flatten()
            .chain(std::iter::once(&self.state_rule))
            .map(|rule| rule.definition.name.clone())
            .collect()
    }

    /// 为一次状态枚举产出指标点（每个出现过的状态一个点，`state` 作维度）。
    ///
    /// # 为什么这里必须**跳过**计数为 0 的状态
    ///
    /// 桥回的枚举列表里出现过的状态才有计数；没出现过的状态填 0，就把
    /// 「这一瞬间确实没有 BLOCKED 线程」与「桥根本没回线程列表」压成同一件事
    /// ——而后者恰恰是 POC-13 的 `ThreadDump` 臂要区分出来的一行。
    /// [`StateCensus`] 因此只登记出现过的状态，用例
    /// `a_census_never_invents_zero_states` 钉住这一条。
    #[must_use]
    pub fn census_points(
        &self,
        normalizer: &Normalizer,
        snapshot: &AttributeSnapshot,
        census: &StateCensus,
    ) -> Vec<jpa_domain::metric::MetricPoint> {
        census
            .counts
            .iter()
            .map(|(state, count)| {
                let mut point = normalizer.point(
                    &self.state_rule.metric_id,
                    &self.state_rule.definition,
                    snapshot,
                    &self.state_rule,
                    jpa_domain::metric::MetricValue::Unsigned(*count),
                );
                point
                    .attributes
                    .insert("state".to_string(), (*state).to_string());
                if census.truncated {
                    // 截断必须落在点上而不是只落在日志里：一个被截断的计数
                    // 与一个完整计数在 `metric_point` 表里长得完全一样。
                    point
                        .attributes
                        .insert("truncated".to_string(), "true".to_string());
                }
                let label = census.quality_label();
                if label != "VALID" {
                    // `MetricPoint::quality` 只能装 `QualityState`（Observed/Inferred/
                    // Unavailable），PARTIAL 与 VALID 在那一列上同形。而「词表外状态」
                    // 只能从 `state=OTHER` 反推，反推不出「有几个」。把 `§13.1` 标签
                    // 直接落在属性上，下游与 [`StateCensus::quality_label`] 共用一份事实。
                    point
                        .attributes
                        .insert("census_quality".to_string(), label.to_string());
                }
                point
            })
            .collect()
    }

    /// 按需面的**每线程 CPU**点（`§7.6` 两条 + `§3.7` 尾两句的支持/启用双检）。
    ///
    /// 与 [`Self::census_points`] 一样由**接口方法调用**产出，因此也不走
    /// `getAttributes`（见 [`is_method_backed`]）。
    ///
    /// 取不到值时交**缺席台账**而不是 0：`getThreadCpuTime` 的 -1 与「这个线程不耗
    /// CPU」落进同一张时序表就分不开了，而后者是可下结论的事实。
    ///
    /// 返回 `(点, 缺席)`；缺席文本以 `§13.1` 标签开头，台账因此仍可按标签 grep。
    #[must_use]
    pub fn thread_cpu_points(
        &self,
        normalizer: &Normalizer,
        snapshot: &AttributeSnapshot,
        detail: &ThreadDetail,
    ) -> (Vec<jpa_domain::metric::MetricPoint>, Vec<(String, String)>) {
        let mut points = Vec::new();
        let mut absences = Vec::new();
        if !detail.cpu_requested {
            // 没请求就不欠披露：这一档本轮根本没进计划（`plan_round` 也不发它）。
            return (points, absences);
        }
        for rule in self
            .rules_by_key(MBeanKey::Threading)
            .iter()
            .filter(|rule| is_method_backed(&rule.definition.name))
        {
            let user_time = rule.definition.name == name::THREADS_USER_TIME;
            let mut produced = 0_usize;
            for row in &detail.rows {
                let value = if user_time { row.user_ns } else { row.cpu_ns };
                let Some(value) = value else { continue };
                let mut point = normalizer.point(
                    &rule.metric_id,
                    &rule.definition,
                    snapshot,
                    rule,
                    jpa_domain::metric::MetricValue::Unsigned(value),
                );
                // 线程维度必须落在点上：`jvm.threads.cpu.time` 是 `MetricScope::Thread`，
                // 不带 `thread_id` 的一千个点会塌成一条时序，而那条曲线的值是最后一次
                // 写入——一个看起来像「全部线程 CPU 之和」的假总量。
                point
                    .attributes
                    .insert("thread_id".to_string(), row.id.to_string());
                if let Some(state) = row.state {
                    point
                        .attributes
                        .insert("state".to_string(), (*state).to_string());
                }
                points.push(point);
                produced += 1;
            }
            if produced == 0 {
                absences.push((rule.key(&snapshot.object_name), detail.cpu_absence_reason()));
            }
        }
        (points, absences)
    }
}

impl Default for MetricCatalog {
    fn default() -> Self {
        Self::new()
    }
}

/// 是否属于「需要授权才能采」的线程 CPU 时间指标。
fn is_thread_cpu_time(unified: &str) -> bool {
    unified == name::THREADS_CPU_TIME || unified == name::THREADS_USER_TIME
}

/// 该规则的值是否由**接口方法调用**产出，而不是 `MBeanServer.getAttributes` 读得到。
///
/// 后果必须写清：漏了这一层过滤，`plan_round` 会对 `java.lang:type=Threading` 发一次
/// `getAttributes(["ThreadCpuTime", "ThreadUserTime"])`。`ThreadMXBean` 上这两个名字是
/// **带 long 形参的方法**、不是属性（实测的操作表只有 `getThreadCpuTime` 等 invoke 入
/// 口），于是台账里多出一条永久的 ABSENT，而真值正躺在 `read_thread_info` 的响应里
/// 没人读。首版正是这个形状。
pub(crate) fn is_method_backed(unified: &str) -> bool {
    is_thread_cpu_time(unified)
}

/// 某个 MBeanKey 在该用的规则表（`detail` 决定是否并入按需面）。
fn specs_for(key: MBeanKey, detail: bool) -> Vec<&'static MetricSpec> {
    let base: &'static [MetricSpec] = match key {
        MBeanKey::Runtime => RUNTIME_SPECS,
        MBeanKey::OperatingSystem => CPU_SPECS,
        MBeanKey::Memory => MEMORY_SPECS,
        MBeanKey::MemoryPool => MEMORY_POOL_SPECS,
        MBeanKey::GarbageCollector => GC_SPECS,
        MBeanKey::Threading => THREAD_SPECS,
        MBeanKey::ClassLoading => CLASS_SPECS,
        MBeanKey::Compilation => COMPILATION_SPECS,
        MBeanKey::BufferPool => BUFFER_SPECS,
    };
    let mut out: Vec<&'static MetricSpec> = base.iter().collect();
    if key == MBeanKey::Threading && detail {
        out.extend(ON_DEMAND_SPECS.iter());
    }
    out
}

// ───────────────────────────── §7.2 差分利用率与处理器容量 ─────────────────────────────

/// `§7.2` 的 EffectiveProcessorCapacity：**必须自带语义**，不能用一个 f64 代替。
///
/// 原文：「若使用宿主机逻辑处理器数作为分母，得到的指标与使用容器 CPU 配额作为
/// 分母的指标含义不同，不能混合比较」。做成两个变体而不是一个数加一个注释，
/// 是为了让「混用」在类型上就写不出来——同一个 f64 分母既能算出 37% 也能算出
/// 148%，而两个数进同一张表时没人能看出它们不可比。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ProcessorCapacity {
    /// 宿主机/JVM 可见逻辑处理器数（`AvailableProcessors`）
    VisibleProcessors(u64),
    /// 容器 CPU 配额（cgroup `cpu.max` 折算，本机不可得 ⇒ 见入口文档 §4）
    ContainerQuotaCores(f64),
}

impl ProcessorCapacity {
    /// 分母（≤ 0 视为不可用，返回 `None` 而不是让除法产出 inf）。
    #[must_use]
    pub const fn as_cores(&self) -> Option<f64> {
        match self {
            ProcessorCapacity::VisibleProcessors(count) => {
                if *count == 0 {
                    None
                } else {
                    // const fn 里不能 `as f64`？可以——整数转浮点是 const 允许的操作。
                    Some(*count as f64)
                }
            }
            ProcessorCapacity::ContainerQuotaCores(cores) => {
                if *cores > 0.0 {
                    Some(*cores)
                } else {
                    None
                }
            }
        }
    }

    /// 容量语义标签（必须与指标点同存，否则两条曲线不可比这件事就只剩注释在说）。
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            ProcessorCapacity::VisibleProcessors(_) => "VISIBLE_PROCESSORS",
            ProcessorCapacity::ContainerQuotaCores(_) => "CONTAINER_QUOTA",
        }
    }
}

/// `§7.2` 差分式的产出。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProcessUtilization {
    /// 0.0~N（N = 核数），已除以容量 ⇒ 归一化到 0~1
    pub ratio: f64,
    /// 分母语义（披露用）
    pub capacity: &'static str,
}

/// 按 `§7.2` 的公式估算进程 CPU 利用率。
///
/// ```text
/// CPU Utilization = Delta ProcessCpuTime / (ElapsedTime × EffectiveProcessorCapacity)
/// ```
///
/// 三条硬约束逐条落码：
/// 1. 分子是**纳秒**（`ProcessCpuTime` 的 JDK 单位），分母的 elapsed 是**毫秒**
///    ⇒ 换算必须显式，写错一个 1000 会得到 1000 倍的利用率；
/// 2. 结果是「自定义差分估算指标」，`§7.2` 尾句要求它与 JMX 原生
///    `ProcessCpuLoad` **不得混为一谈**——所以本函数只产 `*_DERIVED` 那条的值；
/// 3. 超出 1.0 一律拒绝：那说明容量语义选错了（拿容器配额当 1 核、却按宿主机
///    核数算过一遍），而不是「进程真的用了 150% 的机器」。
#[must_use]
pub fn process_utilization_from_delta(
    delta_cpu_nanos: u64,
    elapsed_millis: i64,
    capacity: ProcessorCapacity,
) -> Option<ProcessUtilization> {
    let cores = capacity.as_cores()?;
    if elapsed_millis <= 0 {
        return None;
    }
    let elapsed_seconds = (elapsed_millis as f64) / 1000.0;
    let cpu_seconds = (delta_cpu_nanos as f64) / 1_000_000_000.0;
    let ratio = cpu_seconds / (elapsed_seconds * cores);
    if !ratio.is_finite() || ratio > 1.0 {
        return None;
    }
    Some(ProcessUtilization {
        ratio,
        capacity: capacity.label(),
    })
}

// ───────────────────────────── §7.4 Counter 差分 ─────────────────────────────

/// 计数器回绕/重启的四种结局。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetState {
    /// 正常前进
    None,
    /// 前值消失（本身份首帧）：不产 delta
    NoPreviousSample,
    /// 当前值 < 前值 ⇒ 计数被重置（收集器卸载重载一类）
    CounterReset,
    /// JVM 重启（同一 PID 换了实例）
    JvmRestart,
}

impl ResetState {
    /// 规范标签（`RESET_DETECTED` 与 `§13.1` 同名，是刻意的：差分失效的成因
    /// 就是那十个结果质量之一，不该再造第三个词）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            ResetState::None => "OK",
            ResetState::NoPreviousSample => "NO_PREVIOUS_SAMPLE",
            ResetState::CounterReset => "RESET_DETECTED",
            ResetState::JvmRestart => "JVM_RESTART",
        }
    }

    /// 是否应当放弃本次差分。
    #[must_use]
    pub const fn suppresses_delta(self) -> bool {
        !matches!(self, ResetState::None)
    }
}

/// `§7.4` 要求的差分六要素，**一个都不许省**。
///
/// 缺「Collector Identity」会把 G1 Young 与 G1 Old 的差分相加成一个不存在的数；
/// 缺「计数器重置状态」会让一次 JVM 重启在图上表现为「GC 次数暴涨后归零」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CounterDelta {
    /// 1. JVMInstance
    pub jvm_instance: JvmInstanceId,
    /// 2. Collector Identity（ObjectName 的 `name=` 值，不是 Rust 枚举）
    pub collector_identity: String,
    /// 3. 采样时间（本次）
    pub sampled_at: Timestamp,
    /// 4. 前一有效值
    pub previous_value: u64,
    /// 5. 当前有效值
    pub current_value: u64,
    /// 6. 计数器重置状态
    pub reset: ResetState,
}

impl CounterDelta {
    /// 差分值（回绕时返回 `None`，不造一个天文数字）。
    #[must_use]
    pub const fn value(&self) -> Option<u64> {
        if self.reset.suppresses_delta() {
            return None;
        }
        self.current_value.checked_sub(self.previous_value)
    }

    /// 每秒速率（分母由调用方给 elapsed 毫秒；`None` 表示不可算）。
    #[must_use]
    pub fn per_second(&self, elapsed_millis: i64) -> Option<f64> {
        let delta = self.value()? as f64;
        if elapsed_millis <= 0 {
            return None;
        }
        Some(delta / ((elapsed_millis as f64) / 1000.0))
    }
}

/// 每个「实例 + 收集器身份」一个前值槽（`§7.4` 的记账本）。
#[derive(Debug, Clone, Default)]
pub struct CounterLedger {
    last: BTreeMap<(String, String), u64>,
}

impl CounterLedger {
    /// 新建空账本。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 已登记的身份数（PoC 与清单要报「差分覆盖了多少收集器」）。
    #[must_use]
    pub fn tracked(&self) -> usize {
        self.last.len()
    }

    /// 记一帧并算差分。
    ///
    /// 新身份与 `current < previous`（回绕）都走 [`ResetState`]，
    /// **不把负差截成 0**：截 0 会把一次重启伪装成「这一轮没有 GC」。
    /// 记完之后一定覆盖前值——回绕之后新值才是有效前值。
    pub fn observe(
        &mut self,
        jvm_instance: &JvmInstanceId,
        collector_identity: &str,
        current: u64,
        sampled_at: Timestamp,
        jvm_restarted: bool,
    ) -> CounterDelta {
        let key = (jvm_instance.to_string(), collector_identity.to_string());
        let (previous_value, reset) = match self.last.get(&key) {
            None => (current, ResetState::NoPreviousSample),
            Some(previous) => (
                *previous,
                if jvm_restarted {
                    ResetState::JvmRestart
                } else if current < *previous {
                    ResetState::CounterReset
                } else {
                    ResetState::None
                },
            ),
        };
        self.last.insert(key, current);
        CounterDelta {
            jvm_instance: *jvm_instance,
            collector_identity: collector_identity.to_string(),
            sampled_at,
            previous_value,
            current_value: current,
            reset,
        }
    }

    /// 目标实例整体失效（身份变化时清账，`JPA-05-001 §7.6` 第 4 条的采集侧落点）。
    pub fn forget(&mut self, jvm_instance: &JvmInstanceId) {
        let prefix = jvm_instance.to_string();
        self.last.retain(|(instance, _), _| *instance != prefix);
    }
}

// ───────────────────────────── §3.7 线程状态计数 ─────────────────────────────

/// `ThreadInfo.getThreadState()` 的六个取值 + 兜底。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum JvmThreadState {
    /// `NEW`
    New,
    /// `RUNNABLE`
    Runnable,
    /// `BLOCKED`
    Blocked,
    /// `WAITING`
    Waiting,
    /// `TIMED_WAITING`
    TimedWaiting,
    /// `TERMINATED`
    Terminated,
    /// 词表外取值（未来 JDK 加态时不得静默归类）
    Other,
}

impl JvmThreadState {
    /// 全态。
    pub const ALL: [JvmThreadState; 7] = [
        JvmThreadState::New,
        JvmThreadState::Runnable,
        JvmThreadState::Blocked,
        JvmThreadState::Waiting,
        JvmThreadState::TimedWaiting,
        JvmThreadState::Terminated,
        JvmThreadState::Other,
    ];

    /// 从 JDK 词表解析（不区分大小写：桥侧可能原样序列化枚举名）。
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.to_ascii_uppercase().as_str() {
            "NEW" => JvmThreadState::New,
            "RUNNABLE" => JvmThreadState::Runnable,
            "BLOCKED" => JvmThreadState::Blocked,
            "WAITING" => JvmThreadState::Waiting,
            "TIMED_WAITING" => JvmThreadState::TimedWaiting,
            "TERMINATED" => JvmThreadState::Terminated,
            _ => JvmThreadState::Other,
        }
    }

    /// JDK 词表原文。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            JvmThreadState::New => "NEW",
            JvmThreadState::Runnable => "RUNNABLE",
            JvmThreadState::Blocked => "BLOCKED",
            JvmThreadState::Waiting => "WAITING",
            JvmThreadState::TimedWaiting => "TIMED_WAITING",
            JvmThreadState::Terminated => "TERMINATED",
            JvmThreadState::Other => "OTHER",
        }
    }
}

/// 状态计数的产出。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateCensus {
    /// 状态 → 线程数（**只含出现过的状态**：填 0 会把「该状态不存在」与
    /// 「桥没回数据」混成一件事）
    pub counts: BTreeMap<&'static str, u64>,
    /// 枚举到的线程数（截断后实际计入的条数）
    pub enumerated: usize,
    /// 是否因 `max_threads` 截断（截断 ⇒ 结果只能 `PARTIAL`）
    pub truncated: bool,
    /// 词表外状态出现次数（披露，不归类为任何已知态）
    pub unrecognized: u64,
}

impl StateCensus {
    /// 计数合计。
    #[must_use]
    pub fn counts_sum(&self) -> u64 {
        self.counts.values().sum()
    }

    /// 结果质量标签（`§13.1`：截断是 PARTIAL，不是 VALID）。
    ///
    /// 未识别态也算 PARTIAL：线程条数没丢（它们带着 `state=OTHER` 成点），但
    /// 「这些线程处在什么状态」这个问题没答上。读成 VALID 会让下游把
    /// `RUNNABLE=2, OTHER=1` 当作一份完整的状态分布。
    #[must_use]
    pub const fn quality_label(&self) -> &'static str {
        if self.truncated || self.unrecognized > 0 {
            "PARTIAL"
        } else {
            "VALID"
        }
    }
}

/// 把桥回的**原始** `id → state` 列表聚合成状态计数。
///
/// # 为什么聚合发生在 Rust 侧而不是 Java 侧
///
/// `§15.3` 给 Java Bridge 的十条职责里没有「统计」，而它的禁止清单第一条就是
/// **指标分析**。在 Java 侧 `merge` 出计数看着只是几行，但它把「按什么口径分组、
/// 什么时候算截断」写进了一个不参与本 crate 测试的语言——截断语义（本函数的
/// `truncated`）也就随之失去断言面。
///
/// # `max_threads` 必填
///
/// `§3.7` 的「线程采集必须限制」五条里，最大线程数是唯一能在**聚合前**拦住的一
/// 条（其余四条落在间隔与超时上）。传 0 一律判截断而不是「无限制」：把 0 读成
/// 无限制会让一个配置疏漏变成一次全量线程枚举。
///
/// 线形（本模块与 `JmxBridge.java` 的约定，见入口文档的 result 结构偏差）：
/// `{"threads":[{"id":12,"state":"RUNNABLE"}, ...]}`。
#[must_use]
pub fn thread_state_census(raw: &Value, max_threads: usize) -> StateCensus {
    let mut counts: BTreeMap<&'static str, u64> = BTreeMap::new();
    let mut enumerated = 0_usize;
    let mut unrecognized = 0_u64;
    let entries = raw.get("threads").and_then(Value::as_array);
    if let Some(entries) = entries {
        for entry in entries.iter().take(max_threads) {
            let Some(state) = entry.get("state").and_then(Value::as_str) else {
                // 没有 state 字段的条目计入「未知」而不是跳过：跳过会让台账的
                // enumerated 与桥回的条数对不上，而那是唯一的漏解码信号。
                unrecognized = unrecognized.saturating_add(1);
                enumerated += 1;
                continue;
            };
            let state = JvmThreadState::parse(state);
            if state == JvmThreadState::Other {
                unrecognized = unrecognized.saturating_add(1);
            }
            *counts.entry(state.label()).or_insert(0) += 1;
            enumerated += 1;
        }
    }
    let truncated = raw
        .get("threads")
        .and_then(Value::as_array)
        .is_some_and(|entries| entries.len() > max_threads);
    StateCensus {
        counts,
        enumerated,
        truncated,
        unrecognized,
    }
}

/// 一行线程详情（`read_thread_info` 的 `threads[]` 元素里 Rust 侧要用的字段）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadRow {
    /// 线程 id（线形键 `id`，与 Java 侧 `ThreadInfo.threadId` 同义）
    pub id: u64,
    /// 状态标签；键不存在为 `None`，词表外的取 `JvmThreadState::Other` 的标签
    pub state: Option<&'static str>,
    /// 纳秒 CPU 时间；缺键或 JVM 回 -1 ⇒ `None`（**不是** 0）
    pub cpu_ns: Option<u64>,
    /// 纳秒用户态 CPU 时间；同上
    pub user_ns: Option<u64>,
}

impl ThreadRow {
    /// 是否拿到了任一 CPU 量（决定该要不要计入「有值行数」）。
    #[must_use]
    pub const fn has_cpu(&self) -> bool {
        self.cpu_ns.is_some() || self.user_ns.is_some()
    }
}

/// 一次 `read_thread_info` 的完整解码产出：状态计数 + 每线程 CPU + 三个能力位。
///
/// 为什么不是「一个 [`StateCensus`] 就够」：计划 §Stage 4 对 CPU 族明写了
/// 「每线程 CPU」，而那一列只能从同一个方法调用里搭便车取回——分两次
/// `read_thread_info` 会得到两份**不同时刻**的线程集合，状态计数与 CPU 值也就
/// 对不上账（一个线程在两次调用之间退出时尤其明显）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadDetail {
    /// 状态计数（复用 [`thread_state_census`]，不建第二套词表）
    pub census: StateCensus,
    /// 逐线程行（与 census 同一条 `max_threads` 截断线）
    pub rows: Vec<ThreadRow>,
    /// 桥自报的目标线程总数（截断前）
    pub thread_count: Option<u64>,
    /// 桥自报返回行数
    pub returned: Option<u64>,
    /// 桥自报「取详情前已退出」的线程数
    pub exited_before_dump: Option<u64>,
    /// 本轮是否**请求**了每线程 CPU
    pub cpu_requested: bool,
    /// 目标的 `ThreadCpuTimeSupported`（缺键 = 目标没回答，与 false 不同义）
    pub cpu_supported: Option<bool>,
    /// 目标的 `ThreadCpuTimeEnabled`（同上）
    pub cpu_enabled: Option<bool>,
}

impl ThreadDetail {
    /// 拿到 CPU 值的行数。
    #[must_use]
    pub fn rows_with_cpu(&self) -> usize {
        self.rows.iter().filter(|row| row.has_cpu()).count()
    }

    /// 「每线程 CPU 一行也没采到」的 `§13.1` 归因（标签打头，便于台账 grep）。
    ///
    /// 三档必须分开写：「这台 JVM 不提供」（UNSUPPORTED）、与「提供了但未启用」、
    /// 与「启用了但这次一行也没回」是三个结论——后者意味着采集链自坏了。
    /// 桥**不得**为了取值而自动 `setThreadCpuTimeEnabled(true)`（`§3.7` 尾句）。
    #[must_use]
    pub fn cpu_absence_reason(&self) -> String {
        match (self.cpu_supported, self.cpu_enabled) {
            (Some(false), _) => "UNSUPPORTED：目标 ThreadCpuTimeSupported=false".to_string(),
            (_, Some(false)) => {
                "UNSUPPORTED：目标 ThreadCpuTimeEnabled=false（桥不自动开启）".to_string()
            }
            (None, _) | (_, None) => {
                "UNSUPPORTED：目标没回答线程 CPU 的支持/启用状态位".to_string()
            }
            _ => "PARTIAL：请求了每线程 CPU 却没拿到任何一行值".to_string(),
        }
    }
}

/// 把一次 `read_thread_info` 的原始 result 解成 [`ThreadDetail`]。
///
/// 截断线与 [`thread_state_census`] 取同一条（`max_threads`）：两半共用一次枚举，
/// 若一边截一边不截，状态分布的总和与每线程 CPU 的行数就会不相等，而那个差值
/// 本来是「桥少给了几行」的唯一信号。
#[must_use]
pub fn thread_detail_of(raw: &Value, max_threads: usize) -> ThreadDetail {
    let census = thread_state_census(raw, max_threads);
    let mut rows = Vec::new();
    if let Some(entries) = raw.get("threads").and_then(Value::as_array) {
        for entry in entries.iter().take(max_threads) {
            let Some(id) = entry.get("id").and_then(Value::as_u64) else {
                continue;
            };
            let state = entry
                .get("state")
                .and_then(Value::as_str)
                .map(|value| JvmThreadState::parse(value).label());
            rows.push(ThreadRow {
                id,
                state,
                cpu_ns: unsigned_field(entry, "cpu_ns"),
                user_ns: unsigned_field(entry, "user_ns"),
            });
        }
    }
    ThreadDetail {
        census,
        rows,
        thread_count: raw.get("thread_count").and_then(Value::as_u64),
        returned: raw.get("returned").and_then(Value::as_u64),
        exited_before_dump: raw.get("exited_before_dump").and_then(Value::as_u64),
        cpu_requested: raw
            .get("thread_cpu_time_requested")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        cpu_supported: raw
            .get("thread_cpu_time_supported")
            .and_then(Value::as_bool),
        cpu_enabled: raw.get("thread_cpu_time_enabled").and_then(Value::as_bool),
    }
}

/// 取一个「负值即缺」的无符号字段（JVM 用 -1 表「拿不到」，不是 0）。
#[must_use]
fn unsigned_field(entry: &Value, key: &str) -> Option<u64> {
    entry.get(key).and_then(Value::as_u64).or_else(|| {
        entry
            .get(key)
            .and_then(Value::as_i64)
            .and_then(|value| u64::try_from(value).ok())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::normalizer::{AttributeSnapshot, Reading, SampleQuality};
    use jpa_collector_core::json::json;
    use jpa_domain::metric::{MetricScope, MetricType, MetricUnit};
    use jpa_kernel::Timestamp;

    fn catalog() -> MetricCatalog {
        MetricCatalog::new()
    }

    /// `§7.3`/`§7.4`/`§7.5`/`§7.6` 给名的条目必须**逐字**在册。
    ///
    /// 这些名字是 CLI、报告与 `metric_aggregate` 的引用键，改名等于换指标；
    /// 而漏一条（比如只做了 heap used 没做 committed）会让「曲线断在缺的地方」
    /// 被读成「JVM 没回这个属性」。
    #[test]
    fn section_7_unified_names_are_all_registered_verbatim() {
        let names = catalog().unified_names();
        for expected in [
            // §7.3
            "jvm.memory.heap.used",
            "jvm.memory.heap.committed",
            "jvm.memory.heap.max",
            "jvm.memory.nonheap.used",
            "jvm.memory.pool.used",
            "jvm.memory.pool.peak_used",
            "jvm.buffer.memory.used",
            "jvm.buffer.capacity",
            // §7.4 的两条累计名（差分两条由 CounterLedger 产，见下面的用例）
            "jvm.gc.collection.count",
            "jvm.gc.collection.time",
            // §7.5 的四条数量名
            "jvm.threads.live",
            "jvm.threads.peak",
            "jvm.threads.daemon",
            "jvm.threads.started.total",
            // §7.6
            "jvm.classes.loaded",
            "jvm.classes.loaded.total",
            "jvm.classes.unloaded.total",
        ] {
            assert!(
                names.iter().any(|n| n == expected),
                "缺统一指标名 {expected}"
            );
        }
    }

    /// **目录身份必须稳定**：同一份目录两次取规则，metric_id 不变。
    ///
    /// 这条断言看着像废话，实际钉的是本模块最容易写错的地方——把规则表做成
    /// `fn rules_for(...) -> Vec<AttributeRule>` 的现构函数，每次调用都会
    /// `MetricId::new()`，于是每条曲线碎成一串长度为 1 的序列，
    /// 而点数、值、quality 三类断言全都不会失败。
    #[test]
    fn catalog_reuses_one_metric_id_across_samples() {
        let catalog = catalog();
        let first = catalog.metric_id(name::HEAP_USED).expect("在册");
        let second = catalog.metric_id(name::HEAP_USED).expect("在册");
        assert_eq!(first, second, "同一指标两个身份 = 两条序列");
        // 不同指标的身份不得相同（否则堆用量与 GC 次数会落进同一条序列）。
        assert_ne!(
            catalog.metric_id(name::HEAP_USED),
            catalog.metric_id(name::HEAP_MAX)
        );
    }

    /// `MBeanKey::classify` 必须**精确**匹配 `type=` 段。
    ///
    /// 反例形状：`object_name.starts_with("java.lang:type=Memory")` 会把
    /// `MemoryPool` 归到 `Memory`，于是堆总量被套上池规则。
    #[test]
    fn memory_pool_is_not_mistaken_for_memory() {
        assert_eq!(
            MBeanKey::classify("java.lang:type=MemoryPool,name=G1 Old Gen"),
            Some(MBeanKey::MemoryPool)
        );
        assert_eq!(
            MBeanKey::classify("java.lang:type=Memory"),
            Some(MBeanKey::Memory)
        );
        assert_eq!(
            MBeanKey::classify("java.nio:type=BufferPool,name=direct"),
            Some(MBeanKey::BufferPool)
        );
        // 扩展 MBean 不进规则表：它没有指标面（`§4.1`）。
        assert_eq!(
            MBeanKey::classify("com.sun.management:type=HotSpotDiagnostic"),
            None
        );
        // 九个登记键全部得自认。分类函数返回 `Option`，「一条都不认得」与
        // 「认得但本轮无数据」在调用方看起来完全相同，只断言两三个名字挡不住
        // 分隔符写错这类整体失效。
        for key in MBeanKey::ALL {
            assert_eq!(
                MBeanKey::classify(key.pattern()),
                Some(key),
                "{} 无法归类",
                key.pattern()
            );
        }
    }

    /// `§7.5` 尾句：累计计数与瞬时状态必须区分类型。
    #[test]
    fn started_threads_is_a_counter_while_the_others_are_gauges() {
        let catalog = catalog();
        let typing = |unified: &str| {
            catalog
                .metric_id(unified)
                .and_then(|id| {
                    catalog
                        .rules_by_key(MBeanKey::Threading)
                        .iter()
                        .find(|rule| rule.metric_id == id)
                })
                .map(|rule| rule.definition.metric_type)
        };
        assert_eq!(
            typing(name::THREADS_STARTED_TOTAL),
            Some(MetricType::Counter)
        );
        assert_eq!(typing(name::THREADS_LIVE), Some(MetricType::Gauge));
        assert_eq!(typing(name::THREADS_PEAK), Some(MetricType::Gauge));
    }

    /// `§7.6` 尾句「Total 指标必须标记为 Counter」。
    #[test]
    fn class_loading_totals_are_counters() {
        let catalog = catalog();
        for unified in [name::CLASSES_LOADED_TOTAL, name::CLASSES_UNLOADED_TOTAL] {
            let id = catalog.metric_id(unified).expect("在册");
            let rule = catalog
                .rules_by_key(MBeanKey::ClassLoading)
                .iter()
                .find(|rule| rule.metric_id == id)
                .expect("规则在位");
            assert_eq!(
                rule.definition.metric_type,
                MetricType::Counter,
                "{unified}"
            );
            // §7.6 无对应语义 ⇒ Custom + tag（模块头的第三条出路）
            assert_eq!(rule.definition.semantic_type, MetricSemanticType::Custom);
            assert_eq!(
                rule.definition
                    .attributes
                    .get(CUSTOM_SEMANTIC_ATTRIBUTE)
                    .map(String::as_str),
                Some("jvm.classes.*")
            );
        }
    }

    /// `§7.2`：JVM 维度与宿主机维度**分列**，且各自带正确的 scope。
    ///
    /// 混列的后果 P6 已实测过一次（`vm.loadavg` 把整机负载算到进程头上）。
    #[test]
    fn cpu_columns_keep_jvm_and_host_dimensions_apart() {
        let catalog = catalog();
        let scope_of = |unified: &str| {
            let id = catalog.metric_id(unified).expect("在册");
            catalog
                .rules_by_key(MBeanKey::OperatingSystem)
                .iter()
                .find(|rule| rule.metric_id == id)
                .expect("规则在位")
                .definition
                .scope
        };
        assert_eq!(scope_of(name::JVM_CPU_PROCESS_TIME), MetricScope::Process);
        assert_eq!(scope_of(name::JVM_CPU_PROCESS_LOAD), MetricScope::Process);
        assert_eq!(scope_of(name::HOST_CPU_SYSTEM_LOAD), MetricScope::Host);
        assert_eq!(scope_of(name::HOST_LOAD_AVERAGE), MetricScope::Host);
        // 名字也必须不同：同名的两条曲线在 `metric_point` 里无法区分。
        let names = catalog.unified_names();
        assert_ne!(name::JVM_CPU_PROCESS_LOAD, name::HOST_CPU_SYSTEM_LOAD);
        assert!(names.iter().any(|n| n == name::HOST_LOAD_AVERAGE));
    }

    /// `§7.2` 注 4：`SystemLoadAverage` 不得挂到 CPU 利用率语义上。
    #[test]
    fn load_average_is_not_a_cpu_utilization() {
        let catalog = catalog();
        let id = catalog.metric_id(name::HOST_LOAD_AVERAGE).expect("在册");
        let rule = catalog
            .rules_by_key(MBeanKey::OperatingSystem)
            .iter()
            .find(|rule| rule.metric_id == id)
            .expect("规则在位");
        assert_ne!(
            rule.definition.semantic_type,
            MetricSemanticType::CpuUtilization
        );
        assert_eq!(rule.definition.semantic_type, MetricSemanticType::Custom);
        // 单位 Unknown 而不是 Ratio：负载平均值可以合法大于 1。
        assert_eq!(rule.definition.unit, MetricUnit::Unknown);
    }

    /// `§7.2` 尾句：JMX 原生估计与自定义差分估算必须是**两条**指标。
    #[test]
    fn native_load_estimate_and_derived_utilization_are_different_metrics() {
        let catalog = catalog();
        assert_ne!(
            name::JVM_CPU_PROCESS_LOAD,
            name::JVM_CPU_PROCESS_UTILIZATION_DERIVED
        );
        // 原生那条必须在册；派生那条不在规则表里（它不吃桥回的属性）。
        assert!(catalog.metric_id(name::JVM_CPU_PROCESS_LOAD).is_some());
        assert_eq!(
            catalog.metric_id(name::JVM_CPU_PROCESS_UTILIZATION_DERIVED),
            None
        );
    }

    /// 差分利用率的分母语义不可混（[`ProcessorCapacity`] 存在的全部理由）。
    #[test]
    fn the_denominator_carries_its_own_semantics() {
        // 同一份 CPU 时间增量，除以 8 核与除以 0.5 核配额是两个完全不同的结论。
        let host = process_utilization_from_delta(
            4_000_000_000,
            1_000,
            ProcessorCapacity::VisibleProcessors(8),
        );
        let quota = process_utilization_from_delta(
            4_000_000_000,
            1_000,
            ProcessorCapacity::ContainerQuotaCores(0.5),
        );
        assert_eq!(
            host.map(|u| (u.capacity, u.ratio)),
            Some(("VISIBLE_PROCESSORS", 0.5))
        );
        // 4 s CPU / 1 s × 0.5 核 = 8 ⇒ 超出 1.0 ⇒ 判不可算，而不是报「800% 利用率」。
        assert_eq!(
            quota, None,
            "超出容量的比值说明分母语义选错了，不是真实占用"
        );
        // 0 核 / 0 时长一律不可算（除零产出 inf 再被 is_finite 挡下太绕）。
        assert_eq!(
            process_utilization_from_delta(1, 1_000, ProcessorCapacity::VisibleProcessors(0)),
            None
        );
        assert_eq!(
            process_utilization_from_delta(1, 0, ProcessorCapacity::VisibleProcessors(8)),
            None
        );
    }

    /// `§7.4` 差分六要素逐条在册，且回绕**不产负 delta**。
    #[test]
    fn the_six_delta_elements_are_all_carried() {
        let instance = JvmInstanceId::new();
        let at = Timestamp::now();
        let mut ledger = CounterLedger::new();
        let first = ledger.observe(&instance, "G1 Young Generation", 10, at.clone(), false);
        assert_eq!(first.reset, ResetState::NoPreviousSample);
        assert_eq!(first.value(), None, "首帧没有前值，不能拿 10-10=0 冒充差分");
        // 六要素：实例 / 收集器身份 / 采样时刻 / 前值 / 现值 / 重置状态
        assert_eq!(first.jvm_instance, instance);
        assert_eq!(first.collector_identity, "G1 Young Generation");
        assert_eq!(first.previous_value, 10);
        assert_eq!(first.current_value, 10);

        let later = Timestamp::from_unix_millis(at.unix_millis().expect("有时刻") + 5_000);
        let second = ledger.observe(&instance, "G1 Young Generation", 13, later.clone(), false);
        assert_eq!(second.reset, ResetState::None);
        assert_eq!(second.value(), Some(3));
        assert_eq!(second.per_second(5_000), Some(0.6));

        // 回绕：前值覆盖为新值，本次不产 delta。
        let wrapped = ledger.observe(&instance, "G1 Young Generation", 1, later.clone(), false);
        assert_eq!(wrapped.reset, ResetState::CounterReset);
        assert_eq!(
            wrapped.value(),
            None,
            "把回绕截成 0 会把重启伪装成「没有 GC」"
        );
        assert_eq!(wrapped.reset.label(), "RESET_DETECTED");
        // 记账本已前进：下一帧以 1 为前值
        let after = ledger.observe(&instance, "G1 Young Generation", 4, later, false);
        assert_eq!(after.value(), Some(3));
        assert_eq!(ledger.tracked(), 1);
    }

    /// 两个收集器身份不得互相污染（G1 Young 与 Old 各自成序列）。
    #[test]
    fn collectors_are_ledged_separately() {
        let instance = JvmInstanceId::new();
        let at = Timestamp::now();
        let mut ledger = CounterLedger::new();
        ledger.observe(&instance, "G1 Young Generation", 100, at.clone(), false);
        let old = ledger.observe(&instance, "G1 Old Generation", 2, at.clone(), false);
        assert_eq!(old.reset, ResetState::NoPreviousSample);
        assert_eq!(ledger.tracked(), 2);
        // 同一 JVM 重启 ⇒ 身份换代后清账，旧账不得继续当下界
        ledger.forget(&instance);
        assert_eq!(ledger.tracked(), 0);
    }

    /// JVM 重启与前值消失是两件事（都在 `§7.4` 第 6 要素里）。
    #[test]
    fn a_jvm_restart_is_not_the_same_as_a_missing_previous_sample() {
        let instance = JvmInstanceId::new();
        let at = Timestamp::now();
        let mut ledger = CounterLedger::new();
        ledger.observe(&instance, "G1 Young Generation", 500, at.clone(), false);
        let restarted = ledger.observe(&instance, "G1 Young Generation", 3, at, true);
        assert_eq!(restarted.reset, ResetState::JvmRestart);
        assert_eq!(restarted.reset.label(), "JVM_RESTART");
        assert_eq!(restarted.value(), None);
    }

    /// 按需面（线程 CPU 时间）**不在默认目录里**——`§3.7`/`§8.1` 的授权前置。
    #[test]
    fn thread_cpu_time_is_not_in_the_default_catalog() {
        let default = catalog();
        assert_eq!(default.metric_id(name::THREADS_CPU_TIME), None);
        assert_eq!(default.metric_id(name::THREADS_USER_TIME), None);
        assert!(!default.includes_thread_detail());

        let opted = MetricCatalog::with_thread_detail();
        assert!(opted.metric_id(name::THREADS_CPU_TIME).is_some());
        assert!(opted.includes_thread_detail());
        // 开按需面只增加两条，不得把默认面里已有的四条挤掉。
        assert_eq!(catalog().rules_by_key(MBeanKey::Threading).len(), 4);
        assert_eq!(opted.rules_by_key(MBeanKey::Threading).len(), 6);
    }

    /// 同一份目录内多次取同一规则，身份一致（跨目录不一致是**预期**）。
    #[test]
    fn identities_are_stable_within_one_catalog_only() {
        let a = catalog();
        let b = catalog();
        assert_eq!(a.metric_id(name::HEAP_USED), a.metric_id(name::HEAP_USED));
        assert_ne!(
            a.metric_id(name::HEAP_USED),
            b.metric_id(name::HEAP_USED),
            "两份目录各自持有自己的定义身份；落库时应只写一份，见 definitions() 的用意"
        );
    }

    /// `§8.1` 的默认间隔表必须逐组在册，且「按需」两组的 MBean 不得给出高频间隔。
    ///
    /// 「线程详细信息」与「扩展 MBean」在 `§8.1` 里写的是**按需**，落码时给成
    /// 5 s 就等于把一次全量线程枚举塞进常态轮询——这是 POC-14 开销画像要防的事。
    #[test]
    fn section_8_1_default_intervals_are_per_group() {
        assert_eq!(MBeanKey::Runtime.default_interval_seconds(), Some(10));
        assert_eq!(
            MBeanKey::OperatingSystem.default_interval_seconds(),
            Some(5)
        );
        assert_eq!(MBeanKey::Memory.default_interval_seconds(), Some(5));
        assert_eq!(MBeanKey::MemoryPool.default_interval_seconds(), Some(10));
        assert_eq!(
            MBeanKey::GarbageCollector.default_interval_seconds(),
            Some(5)
        );
        assert_eq!(MBeanKey::Threading.default_interval_seconds(), Some(5));
        assert_eq!(MBeanKey::ClassLoading.default_interval_seconds(), Some(10));
        assert_eq!(MBeanKey::BufferPool.default_interval_seconds(), Some(10));
    }

    /// 每条规则声明了聚合语义（`§7.1` 第 8 项），且无一条与本表冲突。
    #[test]
    fn every_rule_declares_a_compatible_aggregation() {
        let catalog = catalog();
        for key in MBeanKey::ALL {
            for rule in catalog.rules_by_key(key) {
                assert!(
                    !rule.definition.aggregation.is_empty(),
                    "{} 未声明聚合策略",
                    rule.definition.name
                );
                assert!(
                    rule.definition.invalid_aggregations().is_empty(),
                    "{} 的聚合与本表冲突：{:?}",
                    rule.definition.name,
                    rule.definition.invalid_aggregations()
                );
            }
        }
    }

    /// 内存单位是 Byte（`§7.3` 尾句「统一单位采用 Byte」）。
    ///
    /// 按 `MBeanKey` 分组断言是不够的：`Memory` / `BufferPool` 两张表里除了字节量
    /// 还混着计数（`PendingFinalizationCount` 是对象个数、`Count` 是缓冲区个数），
    /// 「整组都是 Byte」的断言会把它们误伤，而放宽成「只断言字节那几条」又会让
    /// 「给计数随手贴 Byte」无人拦截。所以两面分别点名，字节面逐字对应 `§7.3` 的
    /// 八行，非字节面就是本表外的两条自补项。
    #[test]
    fn memory_metrics_are_in_bytes() {
        let catalog = catalog();
        let unit_of = |unified: &str| {
            catalog
                .definitions()
                .into_iter()
                .find(|definition| definition.name == unified)
                .map(|definition| definition.unit)
                .unwrap_or_else(|| panic!("{unified} 未入册"))
        };
        // `§7.3` 标准化映射表的八行。
        for unified in [
            name::HEAP_USED,
            name::HEAP_COMMITTED,
            name::HEAP_MAX,
            name::NONHEAP_USED,
            name::POOL_USED,
            name::POOL_PEAK_USED,
            name::BUFFER_MEMORY_USED,
            name::BUFFER_CAPACITY,
        ] {
            assert_eq!(unit_of(unified), MetricUnit::Byte, "{unified}");
        }
        // 名字里没 Byte、值也不是字节的两个计数得明写为 Count，不能靠「内存组」
        // 的标题顺手继承 Byte。
        assert_eq!(
            unit_of(name::MEMORY_PENDING_FINALIZATION),
            MetricUnit::Count
        );
        assert_eq!(unit_of(name::BUFFER_COUNT), MetricUnit::Count);
    }

    /// `§3.1` 的九个 MBean 都有 ObjectName 与之对应（表与规则表不能各说一套）。
    #[test]
    fn every_key_has_a_section_3_1_object_name() {
        for key in MBeanKey::ALL {
            assert!(
                key.spec().is_some(),
                "{} 在 mbeans.rs 表里没有对应条目",
                key.pattern()
            );
        }
    }

    /// 五族的 scope 都不为空（空族 = 该族根本没建规则，收口清单会假绿）。
    #[test]
    fn all_five_families_cover_something() {
        let catalog = catalog();
        for (family, semantics) in catalog.family_semantics() {
            assert!(
                !semantics.is_empty(),
                "{} 族没有任何语义类型，说明规则表漏建",
                family.label()
            );
        }
    }

    // ─────────── 线程状态计数 ───────────

    /// 状态计数**不得为没出现的状态填 0**。
    #[test]
    fn a_census_never_invents_zero_states() {
        let raw = json!({"threads": [
            {"id": 1, "state": "RUNNABLE"},
            {"id": 2, "state": "RUNNABLE"},
            {"id": 3, "state": "WAITING"}
        ]});
        let census = thread_state_census(&raw, 64);
        let keys: Vec<&str> = census.counts.keys().copied().collect();
        assert_eq!(
            keys,
            vec!["RUNNABLE", "WAITING"],
            "BLOCKED 没出现就不该有一条 0"
        );
        assert_eq!(census.counts.get("RUNNABLE"), Some(&2));
        assert_eq!(census.enumerated, 3);
        assert!(!census.truncated);
        assert_eq!(census.quality_label(), "VALID");
    }

    /// 截断必须显式（`§3.7` 的「最大线程数」限制被触发 ⇒ PARTIAL）。
    #[test]
    fn truncation_is_reported_as_partial_not_as_a_complete_count() {
        let raw = json!({"threads": [
            {"id": 1, "state": "RUNNABLE"},
            {"id": 2, "state": "RUNNABLE"},
            {"id": 3, "state": "BLOCKED"}
        ]});
        let census = thread_state_census(&raw, 2);
        assert!(census.truncated);
        assert_eq!(census.quality_label(), "PARTIAL");
        assert_eq!(census.enumerated, 2);
        // BLOCKED 被截掉了，因此**不在**计数里——而不是计成 0。
        assert!(!census.counts.contains_key("BLOCKED"));
    }

    /// `max_threads = 0` 是「一条都不许采」，不是「无限制」。
    #[test]
    fn a_zero_limit_enumerates_nothing() {
        let raw = json!({"threads": [{"id": 1, "state": "RUNNABLE"}]});
        let census = thread_state_census(&raw, 0);
        assert_eq!(census.enumerated, 0);
        assert!(census.counts.is_empty());
        assert!(census.truncated, "有数据却没取 ⇒ 一定是截断");
    }

    /// 词表外状态计入 OTHER 并披露，不并入任何已知态。
    ///
    /// 丢弃未知态会破一个硬不变式：`counts_sum == enumerated`。下游把各态计数
    /// 加起来就会得到比实际枚举数小的值，而「少一个线程」与「有一个线程的
    /// 状态叫不出名字」在两回事。因此 OTHER 正常成点，同时把
    /// `unrecognized` 计上并让质量降为 PARTIAL。
    #[test]
    fn an_unknown_state_is_disclosed_not_folded_in() {
        let raw = json!({"threads": [
            {"id": 1, "state": "RUNNABLE"},
            {"id": 2, "state": "SOME_FUTURE_STATE"},
            {"id": 3, "state": "runnable"}
        ]});
        let census = thread_state_census(&raw, 10);
        assert_eq!(census.unrecognized, 1);
        assert_eq!(census.counts.get("RUNNABLE"), Some(&2), "大小写不敏感");
        assert_eq!(census.counts.get("OTHER"), Some(&1), "未知态得成点，不能丢");
        assert_eq!(
            census.counts_sum(),
            census.enumerated as u64,
            "各态合计必须等于枚举条数，否则下游求和会默默少算"
        );
        assert_eq!(census.quality_label(), "PARTIAL", "叫不出名字不是完整观测");
        // 且不得并进任何一个已知态（否则 RUNNABLE 会变成 3）。
        assert_ne!(census.counts.get("RUNNABLE"), Some(&3));
    }

    /// 状态点带 `state` 维度，且截断信息落在点上（否则表里看不出这是残缺值）。
    #[test]
    fn census_points_carry_the_state_dimension() {
        let catalog = catalog();
        let normalizer = Normalizer::new("jvm-1", None);
        let mut snapshot = AttributeSnapshot::new("java.lang:type=Threading", Timestamp::now());
        snapshot.record("ThreadCount", Reading::Present(Value::from(3_i64)));
        let raw = json!({"threads": [
            {"id": 1, "state": "RUNNABLE"},
            {"id": 2, "state": "BLOCKED"},
            {"id": 3, "state": "BLOCKED"}
        ]});
        let census = thread_state_census(&raw, 2);
        let points = catalog.census_points(&normalizer, &snapshot, &census);
        assert_eq!(points.len(), 2, "出现两个状态就两个点");
        for point in &points {
            assert!(point.attributes.contains_key("state"));
            assert_eq!(
                point.attributes.get("truncated").map(String::as_str),
                Some("true"),
                "截断必须进指标点，不能只进日志"
            );
        }
        let blocked = points
            .iter()
            .find(|point| point.attributes.get("state").map(String::as_str) == Some("BLOCKED"))
            .expect("有 BLOCKED");
        assert_eq!(
            blocked.value,
            jpa_domain::metric::MetricValue::Unsigned(1),
            "只计入了前两条，第三条被截断"
        );
    }

    /// `absent` 的属性不会被目录里的规则凭空产出。
    #[test]
    fn an_absent_heap_yields_no_points_but_keeps_the_ledger() {
        let catalog = catalog();
        let normalizer = Normalizer::new("jvm-1", None);
        let mut snapshot = AttributeSnapshot::new("java.lang:type=Memory", Timestamp::now());
        snapshot.record(
            "HeapMemoryUsage",
            Reading::absent(SampleQuality::Timeout, "读超时"),
        );
        let out = normalizer.normalize(&snapshot, catalog.rules_for("java.lang:type=Memory"));
        assert_eq!(out.point_count(), 0);
        // HeapMemoryUsage 上有三条规则（used / committed / max），缺一次就是缺三条。
        assert_eq!(out.absences.len(), 3);
        assert!(out.has_gaps());
    }

    /// 线程详情的线形键必须与 `JmxBridge.java` 的写入侧**逐字一致**。
    ///
    /// 为什么不能只测本侧：这里的键一旦分叉，`thread_detail_of` 会读到「没有 threads
    /// 键」⇒ 零行零计数，而不是一个错——那是一个完整而错误的状态分布，与「这台 JVM
    /// 一个线程都没有」同形（crate 纪律第 1 条要拦的正是它）。用 `include_str!` 而不
    /// 是读文件：改名或缺文件在编译期就碎。
    #[test]
    fn the_thread_detail_wire_keys_match_the_java_writer() {
        let java = include_str!("../java/com/jpa/bridge/JmxBridge.java");
        // 写入侧：result 与行里 Rust 要读的每一个键。
        for literal in [
            "result.put(\"threads\"",
            "result.put(\"thread_count\"",
            "result.put(\"returned\"",
            "result.put(\"exited_before_dump\"",
            "result.put(\"thread_cpu_time_requested\"",
            "result.put(\"thread_cpu_time_supported\"",
            "result.put(\"thread_cpu_time_enabled\"",
            "row.put(\"id\"",
            "row.put(\"state\"",
            "row.put(\"cpu_ns\"",
            "row.put(\"user_ns\"",
        ] {
            assert!(
                java.contains(literal),
                "Java 侧不再写 {literal}：Rust 的线程详情解码已经断链"
            );
        }
        // 请求侧：Rust `bridge::thread_detail` 发的三个上限必须在桥里真被读。
        for literal in [
            "intValue(payload, \"max_threads\"",
            "intValue(payload, \"max_depth\"",
            "booleanValue(payload, \"thread_cpu_time\"",
        ] {
            assert!(
                java.contains(literal),
                "Java 侧不再读 {literal}：§3.7 的线程采集上限会被静默忽略"
            );
        }
    }

    /// 每线程 CPU：一行一个点，带 `thread_id` 维度，cpu 与 user 两条规则分流。
    ///
    /// 反证的是「塌成一条假总量」：`jvm.threads.cpu.time` 的 scope 是 Thread，
    /// 不带维度的话一千个点会写进同一序列，最终曲线的值是最后一次写入——
    /// 它看起来像「全部线程 CPU 之和」，而那是一个从没人采过的量。
    #[test]
    fn per_thread_cpu_points_carry_the_thread_dimension() {
        let raw = json!({
            "threads": [
                {"id": 1, "state": "RUNNABLE", "cpu_ns": 1000, "user_ns": 700},
                {"id": 2, "state": "BLOCKED", "cpu_ns": 2000, "user_ns": 900}
            ],
            "thread_count": 2,
            "returned": 2,
            "thread_cpu_time_requested": true,
            "thread_cpu_time_supported": true,
            "thread_cpu_time_enabled": true
        });
        let detail = thread_detail_of(&raw, 100);
        assert_eq!(detail.rows_with_cpu(), 2);
        let catalog = MetricCatalog::with_thread_detail();
        let normalizer = Normalizer::new("jvm-1", None);
        let snapshot = AttributeSnapshot::new("java.lang:type=Threading", Timestamp::now());
        let (points, absences) = catalog.thread_cpu_points(&normalizer, &snapshot, &detail);
        assert!(absences.is_empty(), "两行都拿到了值，不该有缺席台账");
        assert_eq!(points.len(), 4, "两行 × (cpu + user) 两条规则");
        let cpu_id = catalog
            .metric_id(name::THREADS_CPU_TIME)
            .expect("按需目录在册");
        let user_id = catalog
            .metric_id(name::THREADS_USER_TIME)
            .expect("按需目录在册");
        assert_ne!(cpu_id, user_id, "两条规则分流，否则 user 会盖掉 cpu");
        for point in &points {
            assert!(
                point.attributes.contains_key("thread_id"),
                "Thread scope 的点必须带线程维度"
            );
        }
        let cpu_points: Vec<_> = points
            .iter()
            .filter(|point| point.metric_id == cpu_id)
            .collect();
        assert_eq!(cpu_points.len(), 2);
        assert_eq!(
            cpu_points[0].value,
            jpa_domain::metric::MetricValue::Unsigned(1000)
        );
        assert_eq!(
            cpu_points[0].attributes.get("state").map(String::as_str),
            Some("RUNNABLE"),
            "状态随同一行带出，省掉第二次 read_thread_info"
        );
        // 默认目录里根本没有这两条规则 ⇒ 不授权就一条也发不出。
        let (baseline, _) = MetricCatalog::new().thread_cpu_points(&normalizer, &snapshot, &detail);
        assert!(baseline.is_empty(), "未开按需面的目录不产每线程 CPU");
    }

    /// 目标未启用线程 CPU 时记**缺席**，不写一行 0。
    ///
    /// 0 是「这个线程没耗 CPU」——一个能下结论的事实；未启用是「这台 JVM 没给数」。
    /// 两者进同一张时序表就再也分不开了，而 §3.7 明令桥不得自动 `setThreadCpuTimeEnabled`。
    #[test]
    fn a_disabled_thread_cpu_is_an_absence_not_a_row_of_zeroes() {
        let raw = json!({
            "threads": [
                {"id": 1, "state": "RUNNABLE"},
                {"id": 2, "state": "RUNNABLE"}
            ],
            "thread_cpu_time_requested": true,
            "thread_cpu_time_supported": true,
            "thread_cpu_time_enabled": false
        });
        let detail = thread_detail_of(&raw, 100);
        let catalog = MetricCatalog::with_thread_detail();
        let normalizer = Normalizer::new("jvm-1", None);
        let snapshot = AttributeSnapshot::new("java.lang:type=Threading", Timestamp::now());
        let (points, absences) = catalog.thread_cpu_points(&normalizer, &snapshot, &detail);
        assert!(points.is_empty(), "拿不到值就不能造点");
        assert_eq!(absences.len(), 2, "cpu 与 user 各记一条");
        for (_, reason) in &absences {
            assert!(
                reason.starts_with("UNSUPPORTED"),
                "§13.1 标签必须打头：{reason}"
            );
            assert!(reason.contains("Enabled=false"), "要指名是没启用：{reason}");
        }
    }

    /// 没请求每线程 CPU ⇒ 既不产点也不欠披露。
    ///
    /// 这一档本轮根本没进计划，记一条缺席会把「用户没开」写成「采集失败」，
    /// 于是每轮监控都稳定报缺，缺口台账再也看不出真故障。
    #[test]
    fn an_unrequested_cpu_makes_no_absence() {
        let raw = json!({
            "threads": [{"id": 1, "state": "RUNNABLE"}],
            "thread_cpu_time_requested": false
        });
        let detail = thread_detail_of(&raw, 100);
        let catalog = MetricCatalog::with_thread_detail();
        let normalizer = Normalizer::new("jvm-1", None);
        let snapshot = AttributeSnapshot::new("java.lang:type=Threading", Timestamp::now());
        let (points, absences) = catalog.thread_cpu_points(&normalizer, &snapshot, &detail);
        assert!(points.is_empty());
        assert!(absences.is_empty(), "未请求不是缺席");
    }

    /// JVM 用 -1 表「拿不到」，解码成 `None` 而不是 0；据此归因为 PARTIAL。
    ///
    /// `getThreadCpuTime` 对已退出或不被支持的线程返回 -1，`getThreadUserTime`
    /// 在未启用时同样。把它读成 0 就是造一个假的「该线程零占用」。
    #[test]
    fn a_negative_cpu_is_absent_not_zero() {
        let raw = json!({
            "threads": [
                {"id": 1, "state": "RUNNABLE", "cpu_ns": -1, "user_ns": -1}
            ],
            "thread_cpu_time_requested": true,
            "thread_cpu_time_supported": true,
            "thread_cpu_time_enabled": true
        });
        let detail = thread_detail_of(&raw, 100);
        assert_eq!(detail.rows.len(), 1, "行本身要留着，状态计数还得用");
        assert_eq!(detail.rows[0].cpu_ns, None, "-1 不是 0");
        assert_eq!(detail.rows[0].user_ns, None);
        assert_eq!(detail.rows_with_cpu(), 0);
        let catalog = MetricCatalog::with_thread_detail();
        let normalizer = Normalizer::new("jvm-1", None);
        let snapshot = AttributeSnapshot::new("java.lang:type=Threading", Timestamp::now());
        let (points, absences) = catalog.thread_cpu_points(&normalizer, &snapshot, &detail);
        assert!(points.is_empty());
        assert_eq!(absences.len(), 2);
        // 三位齐备却零行有值 ⇒ 归因是 PARTIAL（采集链自坏了），不是 UNSUPPORTED。
        for (_, reason) in &absences {
            assert!(reason.starts_with("PARTIAL"), "支持且启用却没值：{reason}");
        }
    }

    /// 残缺的状态分布要在点上留标签（`MetricPoint::quality` 装不下 PARTIAL）。
    #[test]
    fn a_partial_census_labels_its_points() {
        let catalog = catalog();
        let normalizer = Normalizer::new("jvm-1", None);
        let snapshot = AttributeSnapshot::new("java.lang:type=Threading", Timestamp::now());
        let partial = json!({"threads": [
            {"id": 1, "state": "RUNNABLE"},
            {"id": 2, "state": "SOME_FUTURE_STATE"}
        ]});
        let points =
            catalog.census_points(&normalizer, &snapshot, &thread_state_census(&partial, 10));
        for point in &points {
            assert_eq!(
                point.attributes.get("census_quality").map(String::as_str),
                Some("PARTIAL"),
                "词表外状态得能从指标行看出来"
            );
        }
        let clean = json!({"threads": [{"id": 1, "state": "RUNNABLE"}]});
        let points =
            catalog.census_points(&normalizer, &snapshot, &thread_state_census(&clean, 10));
        assert!(
            points
                .iter()
                .all(|point| !point.attributes.contains_key("census_quality")),
            "VALID 不写标签：写了就等于给每行都加一个恒真的噪声维度"
        );
    }
}
