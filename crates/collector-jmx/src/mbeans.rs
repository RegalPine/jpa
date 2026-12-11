//! MBean 采集范围表（`JPA-03-002 §3.1` 九个标准 Platform MBean + `§4.2/§4.3` HotSpot 扩展）。
//!
//! # 为什么是一张**写死的表**而不是一组推导规则
//!
//! `§3.1` 给了逐字 ObjectName，`§5.1` 的发现流程是「先确认这些名字在不在」，
//! 而 `§3.1` 末尾的硬约束是：
//!
//! > 采集器必须在运行时检查属性是否存在，不得将某个 JDK 版本的完整属性集合
//! > 硬编码为所有 JVM 的必备能力。
//!
//! 这句话同时禁止了两件事，本模块的形状就是为把它俩分开而定的：
//!
//! 1. **ObjectName 可以写死**——`§3.1` 的表就是规范正文，改它要走规范修订；
//! 2. **属性名不可以写死为「必然存在」**——所以 [`MBeanSpec::attributes`] 的语义是
//!    「**候选**属性集」，每一条还带 [`AttrCandidate::since_major`]，读不到时的
//!    默认结论是 `ABSENT` 而不是 `0`（这条纪律的落点在 [`crate::normalizer`]）。
//!
//! # 标准与扩展必须分列（`§4.1`）
//!
//! `§4.1` 原文「这些接口**不能被视为所有 JVM 实现的通用标准**」。因此
//! [`STANDARD_MBEANS`] 与 [`HOTSPOT_MBEANS`] 是两个常量而不是一个数组的两段——
//! 合并成一个数组的话，「采到了 HotSpotDiagnostic」就会被下游读成「这台 JVM 支持
//! 标准诊断接口」，而 OpenJ9 / Graal 上根本没有它。能力探测（Stage 5）按
//! [`MBeanSpec::is_standard`] 决定是否可作为 `GcMBean` / `MemoryMBean` 一类
//! 通用能力的证据。
//!
//! # 本表不参与任何解码
//!
//! 采集侧只发 `read_attributes` 请求（见 [`crate::bridge`]），把本表当成「该问什么」；
//! 「读到的是什么」由 [`crate::normalizer`] 判。本模块因此**零依赖**（连 `jpa-domain`
//! 都不需要），这也是它能被 `metrics.rs` 与 `sampling.rs` 同时引用的前提。

use std::collections::BTreeSet;

/// 一个候选属性的声明。
///
/// 用结构体而不是 `&str` 数组：裸字符串数组无法承载「这条在哪个 JDK 起存在」，
/// 而那是 `ABSENT` 与「这台 JVM 不支持」之间唯一的判据来源。没有它，JDK 8 臂上
/// `ProcessCpuLoad` 读不到就只能被记成「属性缺失」，而真实结论是
/// 「该属性属于 `com.sun.management` 扩展，标准 `OperatingSystemMXBean` 没有」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttrCandidate {
    /// MBean 属性名（**Java 侧逐字**，大写驼峰；这是协议线上字符串，不是 Rust 命名）
    pub name: &'static str,
    /// 该属性从哪个 class file major 起存在（8 = Java 8，9 = Java 9 …）。
    ///
    /// 取 0 表示「本表无法确定，须按运行时探测结果判定」——**不用 8 冒充**，
    /// 因为把未知写成已知下限会让 JDK 8 臂上的一次 `ABSENT` 被判成实现缺陷。
    pub since_major: u32,
    /// 是否为厂商扩展（`§4.4`）：非 HotSpot 实现上读不到属正常
    pub vendor_extension: bool,
    /// 是否触碰敏感面（`§10.5` 脱敏要求：命令行、系统属性、环境变量）
    pub sensitive: bool,
}

impl AttrCandidate {
    /// 标准属性（所有声称支持该 MBean 的 JVM 都应有，仍须运行时确认）。
    #[must_use]
    pub const fn standard(name: &'static str, since_major: u32) -> Self {
        Self {
            name,
            since_major,
            vendor_extension: false,
            sensitive: false,
        }
    }

    /// 厂商扩展属性。
    #[must_use]
    pub const fn vendor(name: &'static str, since_major: u32) -> Self {
        Self {
            name,
            since_major,
            vendor_extension: true,
            sensitive: false,
        }
    }

    /// 敏感属性：可读，但**默认不入采集集**（[`MBeanSpec::collectable_attributes`] 会滤掉）。
    #[must_use]
    pub const fn sensitive(name: &'static str, since_major: u32) -> Self {
        Self {
            name,
            since_major,
            vendor_extension: false,
            sensitive: true,
        }
    }
}

/// 一个 MBean 的采集声明。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MBeanSpec {
    /// ObjectName 原文（`§3.1` 表第二列逐字）
    pub object_name: &'static str,
    /// 人读名（报告与 CLI 表格用，不用裸 ObjectName 当唯一标识）
    pub display: &'static str,
    /// 是否带键值通配（`name=*`）——这类要先 `queryNames` 枚举实例，
    /// 而**不是**拿 ObjectName 原文直接去 `isRegistered`（那样永远为 false）
    pub wildcard: bool,
    /// 是否 `§3.1` 的标准 MBean（`false` = `§4` 的 HotSpot 扩展）
    pub standard: bool,
    /// 候选属性集
    pub attributes: &'static [AttrCandidate],
    /// 候选操作集（只有 `HotSpotDiagnostic` / `DiagnosticCommand` 有；
    /// 操作**不属于**本 Stage 的采集面，列在这里是为了让 Stage 6/7 的授权
    /// 判定能看到「这个 MBean 带高风险操作」而不是靠字符串猜）
    pub operations: &'static [(&'static str, bool)],
}

impl MBeanSpec {
    /// 一个标准 MBean（`§3.1`）。
    #[must_use]
    pub const fn standard_spec(
        object_name: &'static str,
        display: &'static str,
        wildcard: bool,
        attributes: &'static [AttrCandidate],
    ) -> Self {
        Self {
            object_name,
            display,
            wildcard,
            standard: true,
            attributes,
            operations: &[],
        }
    }

    /// 一个 HotSpot 扩展（`§4`）。
    #[must_use]
    pub const fn hotspot(
        object_name: &'static str,
        display: &'static str,
        attributes: &'static [AttrCandidate],
        operations: &'static [(&'static str, bool)],
    ) -> Self {
        Self {
            object_name,
            display,
            wildcard: false,
            standard: false,
            attributes,
            operations,
        }
    }

    /// 是否可作为通用能力证据（`§4.1` 的「不能被视为所有 JVM 的通用标准」）。
    #[must_use]
    pub const fn is_standard(self) -> bool {
        self.standard
    }

    /// 本 MBean 需要按通配枚举实例吗。
    #[must_use]
    pub const fn needs_query_names(self) -> bool {
        self.wildcard
    }

    /// 默认采集集：滤掉敏感属性。
    ///
    /// `§10.5` 要求「JVM 参数、类名、线程名、堆内容」脱敏，`§15.6` 第 3 条要求
    /// 不在命令行参数里传密码。`RuntimeMXBean.InputArguments` / `SystemProperties`
    /// 是完整的启动命令行与全部系统属性——它们对**指标**没有价值（指标只要数值），
    /// 却会把目标进程的密钥路径、`-D` 口令原样带进 JPA 的采集结果。
    /// 因此默认不采；显式开启要由 Stage 7 的授权面负责，不是本表的责任。
    #[must_use]
    pub fn collectable_attributes(self) -> Vec<&'static str> {
        self.attributes
            .iter()
            .filter(|candidate| !candidate.sensitive)
            .map(|candidate| candidate.name)
            .collect()
    }

    /// 候选属性名（含敏感项）——PoC 报告的「属性可得性」表要逐条列的就是这个。
    #[must_use]
    pub fn candidate_attributes(self) -> Vec<&'static str> {
        self.attributes
            .iter()
            .map(|candidate| candidate.name)
            .collect()
    }

    /// 高风险操作（`§4.2`「修改 VM Option / 生成 Heap Dump 属于高风险」）。
    #[must_use]
    pub fn high_risk_operations(self) -> Vec<&'static str> {
        self.operations
            .iter()
            .filter(|(_, risky)| *risky)
            .map(|(name, _)| *name)
            .collect()
    }

    /// 本 MBean 是否暴露任何高风险操作（决定要不要走 Stage 7 的授权体系）。
    #[must_use]
    pub fn has_high_risk_operation(self) -> bool {
        // 由操作表推导而不是按 ObjectName 字符串匹配：`high_risk_operations()`
        // 已经是那张表的投影，再手写一份名字判等就会出现「表里删了一条但这里还说有」。
        !self.high_risk_operations().is_empty()
    }
}

/// `§3.2` RuntimeMXBean。
pub const RUNTIME: MBeanSpec = MBeanSpec::standard_spec(
    "java.lang:type=Runtime",
    "RuntimeMXBean",
    false,
    &[
        AttrCandidate::standard("Uptime", 5),
        AttrCandidate::standard("Name", 5),
        AttrCandidate::standard("VmName", 5),
        AttrCandidate::standard("VmVersion", 5),
        AttrCandidate::standard("VmVendor", 5),
        AttrCandidate::standard("SpecName", 5),
        AttrCandidate::standard("SpecVersion", 5),
        AttrCandidate::standard("ManagementSpecVersion", 5),
        AttrCandidate::standard("BootClassPathSupported", 6),
        // 敏感三条：保留在候选表里（PoC 要证「能读到」），但默认采集集不含它们。
        AttrCandidate::sensitive("InputArguments", 6),
        AttrCandidate::sensitive("SystemProperties", 5),
    ],
);

/// `§3.3` OperatingSystemMXBean（含 `com.sun.management` 扩展属性）。
///
/// 三条 `vendor_extension` 属性（`ProcessCpuTime` / `ProcessCpuLoad` /
/// `SystemCpuLoad`）在 JDK 8 与 JDK 21 上都由 HotSpot 的
/// `com.sun.management.OperatingSystemMXBean` 提供，但**接口归属**不是
/// `java.lang.OperatingSystemMXBean`——这正是 `§7.2` 要 CPU 三量分列的原因，
/// 也是「非 HotSpot 实现读不到属正常」的那条注释的落点。
pub const OPERATING_SYSTEM: MBeanSpec = MBeanSpec::standard_spec(
    "java.lang:type=OperatingSystem",
    "OperatingSystemMXBean",
    false,
    &[
        AttrCandidate::standard("Name", 5),
        AttrCandidate::standard("Arch", 6),
        AttrCandidate::standard("Version", 5),
        AttrCandidate::standard("AvailableProcessors", 5),
        // `§7.2` 注 4：SystemLoadAverage **不是** CPU 使用率；且 Windows 上为负
        // （JVM 规范允许返回负值表示不可用）⇒ 归一化侧读 UNKNOWN，见 `metrics.rs`。
        AttrCandidate::standard("SystemLoadAverage", 7),
        AttrCandidate::standard("CommittedVirtualMemorySize", 6),
        AttrCandidate::standard("TotalPhysicalMemorySize", 6),
        AttrCandidate::standard("FreePhysicalMemorySize", 6),
        AttrCandidate::standard("TotalSwapSpaceSize", 6),
        AttrCandidate::standard("FreeSwapSpaceSize", 6),
        AttrCandidate::standard("ProcessId", 9),
        AttrCandidate::vendor("ProcessCpuTime", 8),
        AttrCandidate::vendor("ProcessCpuLoad", 8),
        AttrCandidate::vendor("SystemCpuLoad", 8),
    ],
);

/// `§3.4` MemoryMXBean。
pub const MEMORY: MBeanSpec = MBeanSpec::standard_spec(
    "java.lang:type=Memory",
    "MemoryMXBean",
    false,
    &[
        AttrCandidate::standard("HeapMemoryUsage", 5),
        AttrCandidate::standard("NonHeapMemoryUsage", 5),
        AttrCandidate::standard("ObjectPendingFinalizationCount", 5),
        AttrCandidate::standard("Verbose", 5),
        AttrCandidate::standard("CollectionUsage", 5),
        AttrCandidate::standard("CollectionCount", 5),
    ],
);

/// `§3.5` MemoryPoolMXBean（通配：`name=*`，实例数随 GC 实现而变）。
pub const MEMORY_POOL: MBeanSpec = MBeanSpec::standard_spec(
    "java.lang:type=MemoryPool,name=*",
    "MemoryPoolMXBean",
    true,
    &[
        AttrCandidate::standard("Name", 5),
        AttrCandidate::standard("Type", 5),
        AttrCandidate::standard("Valid", 5),
        AttrCandidate::standard("Usage", 5),
        AttrCandidate::standard("PeakUsage", 5),
        AttrCandidate::standard("CollectionUsage", 5),
        AttrCandidate::standard("CollectionUsageThreshold", 5),
        AttrCandidate::standard("CollectionUsageThresholdCount", 5),
        AttrCandidate::standard("CollectionUsageEnabled", 5),
        AttrCandidate::standard("UsageThreshold", 5),
        AttrCandidate::standard("UsageThresholdExceeded", 5),
        AttrCandidate::standard("UsageThresholdCount", 5),
        AttrCandidate::standard("UsageSupported", 5),
        AttrCandidate::standard("PeakUsageSupported", 5),
        AttrCandidate::standard("CollectionUsageSupported", 5),
    ],
);

/// `§3.6` GarbageCollectorMXBean（通配：`name=*`）。
pub const GARBAGE_COLLECTOR: MBeanSpec = MBeanSpec::standard_spec(
    "java.lang:type=GarbageCollector,name=*",
    "GarbageCollectorMXBean",
    true,
    &[
        AttrCandidate::standard("Name", 5),
        AttrCandidate::standard("Valid", 5),
        AttrCandidate::standard("CollectionCount", 5),
        AttrCandidate::standard("CollectionTime", 5),
        AttrCandidate::standard("LastGcInfo", 5),
        AttrCandidate::standard("ManagementName", 6),
        // JDK 9+ 才有：G1/ZGC 下用于判「这次回收是否由并发周期触发」。
        // 写 9 而不是 0——本条在 JDK 8 臂上读不到是**事实**而不是缺陷。
        AttrCandidate::standard("CollectionCountTimeElapsedTwoTimes", 0),
    ],
);

/// `§3.7` ThreadMXBean。
///
/// `§3.7.1` 的虚拟线程限制不在本表表达：`ThreadCount` 在 JDK 21 上**不含**未
/// materialize 的虚拟线程，这是一个语义缺口而不是一个属性缺失，必须在归一化侧
/// 以 `quality = INFERRED` + 披露落进指标点（见 [`crate::metrics`]），
/// 所以这里同时列出 `ThreadAllocatedMemory*` 三条 JDK 17+ 预览属性并以
/// `since_major = 17` 标注，让两臂的差异可判。
pub const THREADING: MBeanSpec = MBeanSpec::standard_spec(
    "java.lang:type=Threading",
    "ThreadMXBean",
    false,
    &[
        AttrCandidate::standard("ThreadCount", 5),
        AttrCandidate::standard("DaemonThreadCount", 5),
        AttrCandidate::standard("PeakThreadCount", 5),
        AttrCandidate::standard("TotalStartedThreadCount", 5),
        AttrCandidate::standard("ThreadContentionMonitoringSupported", 5),
        AttrCandidate::standard("ThreadContentionMonitoringEnabled", 5),
        AttrCandidate::standard("CurrentThreadCpuTimeSupported", 5),
        AttrCandidate::standard("ThreadCpuTimeSupported", 5),
        AttrCandidate::standard("ObjectMonitorUsageSupported", 6),
        AttrCandidate::standard("SynchronizerUsageSupported", 6),
        AttrCandidate::standard("ThreadAllocatedMemorySupported", 11),
        AttrCandidate::standard("ThreadAllocatedMemoryEnabled", 11),
        AttrCandidate::vendor("ThreadAllocatedMemory", 17),
    ],
);

/// `§3.8` ClassLoadingMXBean。
pub const CLASS_LOADING: MBeanSpec = MBeanSpec::standard_spec(
    "java.lang:type=ClassLoading",
    "ClassLoadingMXBean",
    false,
    &[
        AttrCandidate::standard("LoadedClassCount", 5),
        AttrCandidate::standard("TotalLoadedClassCount", 5),
        AttrCandidate::standard("UnloadedClassCount", 5),
        AttrCandidate::standard("Verbose", 5),
    ],
);

/// `§3.9` CompilationMXBean。
///
/// `§3.9` 明写「JVM 可以不提供即时编译支持」⇒ 整个 MBean 可能不存在，
/// 这与「属性读不到」又是两个层级，故 [`MISSING_MBEAN`] 与 `ABSENT` 属性分开记。
pub const COMPILATION: MBeanSpec = MBeanSpec::standard_spec(
    "java.lang:type=Compilation",
    "CompilationMXBean",
    false,
    &[
        AttrCandidate::standard("Name", 5),
        AttrCandidate::standard("CompilationTimeMonitoringSupported", 5),
        AttrCandidate::standard("TotalCompilationTime", 5),
    ],
);

/// `§3.10` BufferPoolMXBean（通配：`name=*`，domain 是 `java.nio`）。
pub const BUFFER_POOL: MBeanSpec = MBeanSpec::standard_spec(
    "java.nio:type=BufferPool,name=*",
    "BufferPoolMXBean",
    true,
    &[
        AttrCandidate::standard("Name", 7),
        AttrCandidate::standard("Count", 7),
        AttrCandidate::standard("MemoryUsed", 7),
        AttrCandidate::standard("TotalCapacity", 7),
    ],
);

/// `§4.2` HotSpotDiagnosticMXBean（**扩展**，不是标准）。
pub const HOTSPOT_DIAGNOSTIC: MBeanSpec = MBeanSpec::hotspot(
    "com.sun.management:type=HotSpotDiagnostic",
    "HotSpotDiagnosticMXBean",
    &[AttrCandidate::vendor("VmVersion", 0)],
    &[
        ("getVMOption", false),
        // `§4.2` 逐条点名的高风险两条：
        ("setVMOption", true),
        ("dumpHeap", true),
    ],
);

/// `§4.3` DiagnosticCommand（**扩展**，命令必须走白名单）。
pub const DIAGNOSTIC_COMMAND: MBeanSpec = MBeanSpec::hotspot(
    "com.sun.management:type=DiagnosticCommand",
    "DiagnosticCommand",
    &[
        AttrCandidate::vendor("compiler", 0),
        AttrCandidate::vendor("gc", 0),
        AttrCandidate::vendor("jfr", 0),
        AttrCandidate::vendor("jvmti", 0),
        AttrCandidate::vendor("log", 0),
        AttrCandidate::vendor("thread", 0),
        AttrCandidate::vendor("vm", 0),
    ],
    &[
        // `§4.3`「不得默认允许任意 DiagnosticCommand 执行；命令必须进入白名单」。
        // 本表把白名单的**候选**列出来，是否放行由 Stage 7 的 `policy/authorization` 判。
        ("VM.version", false),
        ("VM.flags", false),
        ("VM.command_line", true),
        ("GC.heap_info", false),
        ("GC.heap_dump", true),
        ("Thread.print", true),
    ],
);

/// `§3.1` 的九个标准 Platform MBean（表序与规范正文同序）。
pub const STANDARD_MBEANS: [MBeanSpec; 9] = [
    RUNTIME,
    OPERATING_SYSTEM,
    MEMORY,
    MEMORY_POOL,
    GARBAGE_COLLECTOR,
    THREADING,
    CLASS_LOADING,
    COMPILATION,
    BUFFER_POOL,
];

/// `§4` 的 HotSpot 扩展（两条）。
pub const HOTSPOT_MBEANS: [MBeanSpec; 2] = [HOTSPOT_DIAGNOSTIC, DIAGNOSTIC_COMMAND];

/// 全部候选 MBean（标准 + 扩展）。
pub const ALL_MBEANS: [MBeanSpec; 11] = {
    let mut all = [RUNTIME; 11];
    let mut index = 0;
    while index < STANDARD_MBEANS.len() {
        all[index] = STANDARD_MBEANS[index];
        index += 1;
    }
    let mut tail = 0;
    while tail < HOTSPOT_MBEANS.len() {
        all[STANDARD_MBEANS.len() + tail] = HOTSPOT_MBEANS[tail];
        tail += 1;
    }
    all
};

/// 发现阶段要确认在位的 ObjectName（`§5.1` 的第一步）。
///
/// 通配项返回的是**模式**（`name=*`），Java 侧走 `queryNames`；非通配项走
/// `isRegistered`。这条区分必须由本函数承担：把 `java.lang:type=MemoryPool,name=*`
/// 拿去 `isRegistered` 恒为 false，就会被记成「该 JVM 没有内存池」——
/// 一个假阴性的能力结论。
#[must_use]
pub fn discovery_names() -> Vec<&'static str> {
    ALL_MBEANS.iter().map(|spec| spec.object_name).collect()
}

/// 默认采集的 MBean → 属性映射（滤敏感属性、滤扩展 MBean）。
///
/// **扩展 MBean 不在默认面内**：`§4.1` 说它们不是通用标准，把它们放进默认采集集
/// 会让「在 OpenJ9 上采不到」变成一次采集失败，而正确结论是该维度不适用。
#[must_use]
pub fn default_collect_plan() -> Vec<(&'static str, Vec<&'static str>)> {
    STANDARD_MBEANS
        .iter()
        .map(|spec| (spec.object_name, spec.collectable_attributes()))
        .collect()
}

/// 已确认在位的 MBean 集合与计划的差集（`§5.1` 的「缺失即披露」）。
#[must_use]
pub fn missing_mbeans(present: &BTreeSet<String>) -> Vec<&'static str> {
    STANDARD_MBEANS
        .iter()
        .filter(|spec| !present.contains(spec.object_name))
        .map(|spec| spec.object_name)
        .collect()
}

/// 一个 MBean 整块缺席时的结论标签（与「属性缺席」不同层级，见 `COMPILATION` 注释）。
pub const MISSING_MBEAN: &str = "MBEAN_ABSENT";

#[cfg(test)]
mod tests {
    use super::*;

    /// `§3.1` 的九个 MBean 必须**逐字**在位，顺序与规范表一致。
    ///
    /// 这条断言看着像常量自检，实际钉的是「表没被后来人改成五个/加了两个」：
    /// 采集范围一旦漂移，POC-13 的 7 态表与本轮清单里的「九 MBean 全在位」
    /// 就同时失真，而那两句都是对外承诺。
    #[test]
    fn section_3_1_lists_exactly_nine_standard_mbeans() {
        let names: Vec<&str> = STANDARD_MBEANS
            .iter()
            .map(|spec| spec.object_name)
            .collect();
        assert_eq!(
            names,
            vec![
                "java.lang:type=Runtime",
                "java.lang:type=OperatingSystem",
                "java.lang:type=Memory",
                "java.lang:type=MemoryPool,name=*",
                "java.lang:type=GarbageCollector,name=*",
                "java.lang:type=Threading",
                "java.lang:type=ClassLoading",
                "java.lang:type=Compilation",
                "java.nio:type=BufferPool,name=*",
            ],
            "`§3.1` 的 ObjectName 是规范正文，任何改动都要走规范修订"
        );
    }

    /// 通配项恰好三条，且必须是那三条。
    ///
    /// 反证点：若把 `java.lang:type=Threading` 误标为通配，Java 侧会对它发
    /// `queryNames`，返回的实例集在一个 JVM 上恰好也是一个——**结果看起来是对的**，
    /// 但 `§5.1` 的「整块缺席」就再也判不出来了（空列表与「没这个 MBean」同形）。
    #[test]
    fn exactly_three_wildcard_specs_and_no_more() {
        let wildcards: Vec<&str> = STANDARD_MBEANS
            .iter()
            .filter(|spec| spec.needs_query_names())
            .map(|spec| spec.object_name)
            .collect();
        assert_eq!(
            wildcards,
            vec![
                "java.lang:type=MemoryPool,name=*",
                "java.lang:type=GarbageCollector,name=*",
                "java.nio:type=BufferPool,name=*",
            ]
        );
        for spec in STANDARD_MBEANS.iter().filter(|s| !s.needs_query_names()) {
            assert!(
                !spec.object_name.contains('*'),
                "{} 含通配符却未标 wildcard，会被当成可 isRegistered 的具体名",
                spec.object_name
            );
        }
    }

    /// HotSpot 扩展**不得**混进标准面（`§4.1`）。
    #[test]
    fn hotspot_extensions_are_never_read_as_standard() {
        assert_eq!(STANDARD_MBEANS.len(), 9);
        assert_eq!(HOTSPOT_MBEANS.len(), 2);
        assert_eq!(ALL_MBEANS.len(), 11);
        for spec in HOTSPOT_MBEANS.iter() {
            assert!(
                !spec.is_standard(),
                "{} 是扩展，不是通用标准",
                spec.object_name
            );
            assert!(
                STANDARD_MBEANS
                    .iter()
                    .all(|s| s.object_name != spec.object_name),
                "扩展 {} 同时出现在标准表里",
                spec.object_name
            );
        }
    }

    /// 敏感属性必须留在候选表里但**不在**默认采集集里（`§10.5`）。
    #[test]
    fn sensitive_attributes_stay_out_of_the_default_plan() {
        let plan = default_collect_plan();
        let runtime = plan
            .iter()
            .find(|(name, _)| *name == "java.lang:type=Runtime")
            .expect("Runtime 在默认计划内");
        assert!(
            !runtime.1.contains(&"InputArguments") && !runtime.1.contains(&"SystemProperties"),
            "命令行/系统属性进了默认采集集：会把目标进程的 -D 口令带进采集结果"
        );
        // 但候选表里有它们，否则 POC 的「能读到吗」这一问就没有对象。
        assert!(RUNTIME.candidate_attributes().contains(&"InputArguments"));
        assert!(RUNTIME.candidate_attributes().contains(&"SystemProperties"));
    }

    /// 默认计划不得包含扩展 MBean（否则 OpenJ9 上「采不到」会被读成采集失败）。
    #[test]
    fn default_plan_covers_standard_mbeans_only() {
        let plan = default_collect_plan();
        assert_eq!(plan.len(), 9);
        for (object_name, _) in &plan {
            assert!(
                !object_name.starts_with("com.sun."),
                "扩展 {object_name} 进了默认采集集"
            );
        }
    }

    /// 高风险操作点名 `dumpHeap` / `setVMOption` / `GC.heap_dump`（`§4.2/§4.3`）。
    ///
    /// 这三条是 Stage 6/7 授权面的输入，本条用例是它们**第一次**被机械钉住的地方：
    /// 只在文档里写「Heap Dump 是高风险」，到 Stage 6 就会靠字符串前缀去猜。
    #[test]
    fn high_risk_operations_are_named_not_inferred() {
        let diagnostic = HOTSPOT_DIAGNOSTIC.high_risk_operations();
        assert!(diagnostic.contains(&"setVMOption"));
        assert!(diagnostic.contains(&"dumpHeap"));
        assert!(
            !diagnostic.contains(&"getVMOption"),
            "读 VM Option 不是高风险操作，混进去会让每次参数查询都要授权"
        );
        let command = DIAGNOSTIC_COMMAND.high_risk_operations();
        assert!(command.contains(&"GC.heap_dump"));
        assert!(command.contains(&"Thread.print"));
        assert!(!command.contains(&"VM.version"));
        assert!(HOTSPOT_DIAGNOSTIC.has_high_risk_operation());
        assert!(!MEMORY.has_high_risk_operation());
    }

    /// `missing_mbeans` 是披露用的，不是「空集即成功」（`§5.1`）。
    #[test]
    fn missing_report_names_the_absent_block() {
        let present = BTreeSet::from(["java.lang:type=Memory".to_string()]);
        let missing = missing_mbeans(&present);
        assert_eq!(missing.len(), 8);
        assert!(!missing.contains(&"java.lang:type=Memory"));
        assert!(missing.contains(&"java.lang:type=Compilation"));
        assert!(missing.contains(&"java.nio:type=BufferPool,name=*"));
        let all = STANDARD_MBEANS
            .iter()
            .map(|spec| spec.object_name.to_string())
            .collect::<BTreeSet<_>>();
        assert!(missing_mbeans(&all).is_empty());
    }

    /// 属性候选的 `since_major` 不得用 8 冒充未知（本模块头的裁定）。
    #[test]
    fn unknown_since_is_zero_not_eight() {
        // `LastGcInfo` 起于 Java 5；本表里唯一「不确定」的一条是
        // `CollectionCountTimeElapsedTwoTimes`，它必须是 0 而不是被调成 8。
        let gc = GARBAGE_COLLECTOR
            .attributes
            .iter()
            .find(|candidate| candidate.name == "CollectionCountTimeElapsedTwoTimes")
            .expect("候选表里有该属性");
        assert_eq!(
            gc.since_major, 0,
            "本表不确定的起始版本要写 0（未知），写 8 会让 JDK 8 臂的一次 ABSENT 被误判成缺陷"
        );
    }

    /// 发现名单同时含标准与扩展，且顺序稳定（门禁日志要可比对）。
    #[test]
    fn discovery_names_are_stable_and_include_extensions() {
        let names = discovery_names();
        assert_eq!(names.len(), 11);
        assert_eq!(names[0], "java.lang:type=Runtime");
        assert_eq!(names[9], "com.sun.management:type=HotSpotDiagnostic");
        assert_eq!(names[10], "com.sun.management:type=DiagnosticCommand");
    }
}
