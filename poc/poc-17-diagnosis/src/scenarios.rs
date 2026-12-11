//! 十一故障场景定义（`JPA-09-004 §20.2` 字面清单）与三个词表。
//!
//! 词表纪律：本文件的 `FaultClass` / `AnomalyKind` / `AnomalyType` 是 **PoC 侧的
//! 真值词表**，其唯一产品侧对应物在 `crates/domain`（Stage 2 建 `domain::anomaly`）。
//! 二者必须**逐名对齐**——对不上就是「第二套事实」（P8 入口文档 C1/C2 同族），
//! 由 `crates/domain/tests/anomaly_lexicon.rs` 在 Stage 2 起钉住同名清单。
//!
//! 节号更正记录：异常场景清单在 **§20.2**（首轮误写成 §20.1，§20.1 是验证目标），
//! 异常类型的规范词表在 `JPA-04-011 §4.2`（首轮误把信号清单当成 §4.2，见 D-258）。

use serde::{Deserialize, Serialize};

/// 根因类：真值表里「这场注入到底应该归因到什么」。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum FaultClass {
    /// 用户态 CPU 热点（单方法自采样占比异常）。
    CpuHotSpot,
    /// GC 压力（吞吐被回收吃掉）。
    GcPressure,
    /// 内存保留异常（可达集持续增长）。
    MemoryRetention,
    /// 锁竞争（BLOCKED / 等待图成环前状态）。
    LockContention,
    /// 线程池饱和（队列堆积、任务等待时间上升）。
    ThreadPoolSaturation,
    /// 下游依赖延迟（Trace 侧占比异常，本服务不是根因）。
    DownstreamDependencyLatency,
    /// 方法调用开销增加（调用量或每次调用成本上升）。
    MethodInvocationOverhead,
    /// Safepoint 时间异常（停顿由安全点而非 GC 造成）。
    SafepointStall,
    /// 多因素混合（无唯一根因，并列候选是正解）。
    MixedFactors,
    /// 负样本：无故障，期望「不给结论」。
    NoFault,
}

impl FaultClass {
    pub fn label(self) -> &'static str {
        match self {
            FaultClass::CpuHotSpot => "CPU_HOTSPOT",
            FaultClass::GcPressure => "GC_PRESSURE",
            FaultClass::MemoryRetention => "MEMORY_RETENTION",
            FaultClass::LockContention => "LOCK_CONTENTION",
            FaultClass::ThreadPoolSaturation => "THREAD_POOL_SATURATION",
            FaultClass::DownstreamDependencyLatency => "DOWNSTREAM_LATENCY",
            FaultClass::MethodInvocationOverhead => "METHOD_OVERHEAD",
            FaultClass::SafepointStall => "SAFEPOINT_STALL",
            FaultClass::MixedFactors => "MIXED_FACTORS",
            FaultClass::NoFault => "NO_FAULT",
        }
    }

    /// 负样本判定入口：只有 `NoFault` 要求「不给结论」。
    pub fn is_negative_control(self) -> bool {
        matches!(self, FaultClass::NoFault)
    }
}

/// 异常信号类（**检测信号维度**，不是 `JPA-04-011 §4.2` 的异常类型维度）。
///
/// 两个维度不可合并（⇒ P8 入口文档 C1 同族的词表冲突，登记 D-258）：
///
/// - `§4.2` 的十类（`Metric / Trend / Change Point / Distribution / Correlation /
///   Resource / Runtime / Latency / Throughput / Regression Anomaly`）说的是
///   「异常**怎样被认定**」——同一信号在不同比较方式下落不同类（GC Pause 对固定
///   阈值越界是 Resource Anomaly，对上一窗口抬升是 Regression Anomaly）。
/// - 本 enum 说的是「异常**出现在哪个观测面**」，是 `MetricIdentity` 的域标签。
///
/// 因此 `anomaly_type()` 给的是该信号的**主类型**（在「对固定阈值越界」这一
/// 本轮唯一比较方式下的 §4.2 归类），而不是它唯一可能的类型。
///
/// 场景 → 期望异常类是**多值**的：一次真实故障往往同时抬高多个指标，
/// 只期待一个会把正确的检出判成误报。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum AnomalyKind {
    CpuUtilization,
    GcOverhead,
    HeapPressure,
    ThreadBlockage,
    ThreadPoolSaturation,
    LatencyDegradation,
    AllocationRate,
    MethodHotspot,
    SafepointStall,
    ThroughputDrop,
}

impl AnomalyKind {
    pub fn label(self) -> &'static str {
        match self {
            AnomalyKind::CpuUtilization => "CPU_UTILIZATION",
            AnomalyKind::GcOverhead => "GC_OVERHEAD",
            AnomalyKind::HeapPressure => "HEAP_PRESSURE",
            AnomalyKind::ThreadBlockage => "THREAD_BLOCKAGE",
            AnomalyKind::ThreadPoolSaturation => "THREAD_POOL_SATURATION",
            AnomalyKind::LatencyDegradation => "LATENCY_DEGRADATION",
            AnomalyKind::AllocationRate => "ALLOCATION_RATE",
            AnomalyKind::MethodHotspot => "METHOD_HOTSPOT",
            AnomalyKind::SafepointStall => "SAFEPOINT_STALL",
            AnomalyKind::ThroughputDrop => "THROUGHPUT_DROP",
        }
    }

    pub const ALL: [AnomalyKind; 10] = [
        AnomalyKind::CpuUtilization,
        AnomalyKind::GcOverhead,
        AnomalyKind::HeapPressure,
        AnomalyKind::ThreadBlockage,
        AnomalyKind::ThreadPoolSaturation,
        AnomalyKind::LatencyDegradation,
        AnomalyKind::AllocationRate,
        AnomalyKind::MethodHotspot,
        AnomalyKind::SafepointStall,
        AnomalyKind::ThroughputDrop,
    ];

    /// 该信号在 `JPA-04-011 §4.2` 里的**主异常类型**（比较方式取本轮唯一的
    /// 「对固定阈值越界」）。产品侧 `domain::anomaly` 的 `Anomaly Type` 字段必须
    /// 用下表的字面名，不得拿本 enum 的标签冒充 §4.2 的分类。
    pub fn anomaly_type(self) -> AnomalyType {
        match self {
            // 资源配额被吃掉：CPU、GC 时间、堆。
            AnomalyKind::CpuUtilization => AnomalyType::Resource,
            AnomalyKind::GcOverhead => AnomalyType::Resource,
            AnomalyKind::HeapPressure => AnomalyType::Resource,
            AnomalyKind::ThreadPoolSaturation => AnomalyType::Resource,
            // JVM 内部行为：线程状态、安全点。
            AnomalyKind::ThreadBlockage => AnomalyType::Runtime,
            AnomalyKind::SafepointStall => AnomalyType::Runtime,
            // 延迟与吞吐各归其类（§4.2 直接给了这两个观测面）。
            AnomalyKind::LatencyDegradation => AnomalyType::Latency,
            AnomalyKind::ThroughputDrop => AnomalyType::Throughput,
            // 单指标越界，不属于资源配额也不属于 JVM 内部事件。
            AnomalyKind::AllocationRate => AnomalyType::Metric,
            AnomalyKind::MethodHotspot => AnomalyType::Metric,
        }
    }
}

/// `JPA-04-011 §4.2` 的**异常类型词表**（十类，逐字对齐，名字是产品侧
/// `domain::anomaly` 将来落库的 `AnomalyType` 取值域）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum AnomalyType {
    /// 单指标越界。
    Metric,
    /// 持续方向性变化。
    Trend,
    /// 水平跃变。
    ChangePoint,
    /// 分布形态变化。
    Distribution,
    /// 指标间关系变化。
    Correlation,
    /// 资源配额/用量异常。
    Resource,
    /// JVM 运行时行为异常。
    Runtime,
    /// 延迟类异常。
    Latency,
    /// 吞吐类异常。
    Throughput,
    /// 与参考版本/参考窗口对比的劣化（需要可比基线，见 C6 与 NOT_COMPARABLE 硬门）。
    Regression,
}

impl AnomalyType {
    /// §4.2 原文字面（含空格，不加下划线），保证报告可直接回查到规范行。
    pub fn label(self) -> &'static str {
        match self {
            AnomalyType::Metric => "Metric Anomaly",
            AnomalyType::Trend => "Trend Anomaly",
            AnomalyType::ChangePoint => "Change Point Anomaly",
            AnomalyType::Distribution => "Distribution Anomaly",
            AnomalyType::Correlation => "Correlation Anomaly",
            AnomalyType::Resource => "Resource Anomaly",
            AnomalyType::Runtime => "Runtime Anomaly",
            AnomalyType::Latency => "Latency Anomaly",
            AnomalyType::Throughput => "Throughput Anomaly",
            AnomalyType::Regression => "Regression Anomaly",
        }
    }

    pub const ALL: [AnomalyType; 10] = [
        AnomalyType::Metric,
        AnomalyType::Trend,
        AnomalyType::ChangePoint,
        AnomalyType::Distribution,
        AnomalyType::Correlation,
        AnomalyType::Resource,
        AnomalyType::Runtime,
        AnomalyType::Latency,
        AnomalyType::Throughput,
        AnomalyType::Regression,
    ];
}

/// 需要采集哪些件（`collect.sh` 按此开关实际执行，缺席的臂在评测里落
/// `NOT_RUN` 而不是「观测为 0」——把没采到读成正常值是 R-75 的直接成因）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Artifact {
    GcLog,
    ThreadDump,
    JfrText,
    Histogram,
    Otlp,
}

impl Artifact {
    /// 采集件名（与 `lib.rs::artifact` 的常量同源）。
    pub fn label(self) -> &'static str {
        match self {
            Artifact::GcLog => crate::artifact::GC_LOG,
            Artifact::ThreadDump => crate::artifact::THREAD_DIR,
            Artifact::JfrText => crate::artifact::JFR_TEXT,
            Artifact::Histogram => crate::artifact::HISTOGRAM,
            Artifact::Otlp => crate::artifact::OTLP,
        }
    }
}

/// 一个场景的完整规格。`source_line` 指向 `java/FaultApp.java` 里的注入方法名，
/// 这是 R-76「真值可回代码复核」三列里的第三列。
#[derive(Debug, Clone, Copy)]
pub struct Scenario {
    pub id: &'static str,
    /// `JPA-09-004 §20.2` 的场景名（逐字）。
    pub name: &'static str,
    pub fault: FaultClass,
    /// 期望被检出的异常类（可为空——负样本的期望就是「无」）。
    pub expected: &'static [AnomalyKind],
    /// 并列可接受的根因（`JPA-09-004 §20.2` 的 S10 与 S06 有歧义面）。
    pub acceptable: &'static [FaultClass],
    pub artifacts: &'static [Artifact],
    /// 注入所需的 JVM 参数（**只含改变故障形状的那部分**）。
    /// 观测面参数（`-Xlog:gc*,safepoint` / `-XX:StartFlightRecording`）由
    /// `java/collect.sh` 按 `artifacts` 统一添加——两处各写一份就必然漂移。
    /// `-Xmx` 受 R-79 的 16 GiB 机器预算约束。
    pub jvm_args: &'static [&'static str],
    /// 注入方法（`java/FaultApp.java` 的 `switch` 分支名）。
    pub source_line: &'static str,
    /// 判定依据：为什么这个注入必然产生该真值。
    pub basis: &'static str,
    /// 是否 JDK 8 x86_64 可控子集臂可跑（R-81 的分臂依据）。
    pub jdk8_runnable: bool,
}

const K: &[AnomalyKind] = &[];

/// 十一场景，顺序即 S01~S11（编号稳定，评测与真值表都按它索引）。
pub const ALL: [Scenario; 11] = [
    Scenario {
        id: "S01",
        name: "CPU 热点",
        fault: FaultClass::CpuHotSpot,
        expected: &[AnomalyKind::CpuUtilization, AnomalyKind::MethodHotspot],
        acceptable: &[FaultClass::CpuHotSpot],
        artifacts: &[Artifact::JfrText, Artifact::ThreadDump],
        jvm_args: &["-Xmx512m", "-XX:+UnlockDiagnosticVMOptions"],
        source_line: "spinCpuHotSpot",
        basis: "单方法内自采样占比由纯计算循环决定，JFR ExecutionSample 的 self 计数集中在该方法 ⇒ CPU_UTILIZATION 与 METHOD_HOTSPOT 必然同现",
        jdk8_runnable: true,
    },
    Scenario {
        id: "S02",
        name: "高频 GC",
        fault: FaultClass::GcPressure,
        expected: &[AnomalyKind::GcOverhead, AnomalyKind::AllocationRate],
        acceptable: &[FaultClass::GcPressure],
        artifacts: &[Artifact::GcLog, Artifact::JfrText],
        jvm_args: &["-Xmx128m"],
        source_line: "churnGarbage",
        basis: "小堆 + 高分配率短命对象 ⇒ GC 次数与暂停占比同时抬高，分配速率是二者的共同上游，故期望两类",
        jdk8_runnable: true,
    },
    Scenario {
        id: "S03",
        name: "内存保留异常",
        fault: FaultClass::MemoryRetention,
        expected: &[AnomalyKind::HeapPressure, AnomalyKind::GcOverhead],
        acceptable: &[FaultClass::MemoryRetention],
        artifacts: &[Artifact::GcLog, Artifact::Histogram, Artifact::JfrText],
        jvm_args: &["-Xmx256m"],
        source_line: "retainObjects",
        basis: "活引用挂在静态集合上且每轮只增不减 ⇒ 老年代占用单调上升、回收后谷底不回落，这是保留异常的定义性特征（堆上限钉 256m，规模外推受 R-79 限制）",
        jdk8_runnable: true,
    },
    Scenario {
        id: "S04",
        name: "锁竞争",
        fault: FaultClass::LockContention,
        expected: &[AnomalyKind::ThreadBlockage, AnomalyKind::LatencyDegradation],
        acceptable: &[FaultClass::LockContention],
        artifacts: &[Artifact::ThreadDump, Artifact::JfrText],
        jvm_args: &["-Xmx512m", "-XX:+UseThreadPriorities"],
        source_line: "contendLock",
        basis: "多线程抢同一把显式锁且持锁段做慢工作 ⇒ jdk.JavaMonitorEnter 与 Thread BLOCKED 计数同时上升",
        jdk8_runnable: true,
    },
    Scenario {
        id: "S05",
        name: "线程池饱和",
        fault: FaultClass::ThreadPoolSaturation,
        expected: &[
            AnomalyKind::ThreadPoolSaturation,
            AnomalyKind::LatencyDegradation,
            AnomalyKind::ThroughputDrop,
        ],
        acceptable: &[FaultClass::ThreadPoolSaturation],
        artifacts: &[Artifact::ThreadDump, Artifact::JfrText, Artifact::Otlp],
        jvm_args: &["-Xmx512m"],
        source_line: "saturatePool",
        basis: "固定线程数 + 无界队列 + 每任务睡眠 ⇒ 队列深度与任务等待时间上升而吞吐下降，三者是同一条边上的三个观测面",
        jdk8_runnable: true,
    },
    Scenario {
        id: "S06",
        name: "请求尾延迟升高",
        fault: FaultClass::DownstreamDependencyLatency,
        expected: &[AnomalyKind::LatencyDegradation],
        acceptable: &[FaultClass::DownstreamDependencyLatency, FaultClass::SafepointStall],
        artifacts: &[Artifact::Otlp, Artifact::ThreadDump, Artifact::JfrText],
        jvm_args: &["-Xmx512m", "-XX:+UnlockDiagnosticVMOptions", "-XX:+SafepointTimeout", "-XX:SafepointTimeoutDelay=200"],
        source_line: "tailLatency",
        basis: "尾延迟由少量请求的长尾造成；注入里同时有下游睡眠与一次 STW 型操作，因此**可接受根因是两个**——只把其中一个当唯一真值就是编造（§4.9 不强制唯一根因）",
        jdk8_runnable: false,
    },
    Scenario {
        id: "S07",
        name: "方法调用开销增加",
        fault: FaultClass::MethodInvocationOverhead,
        expected: &[AnomalyKind::MethodHotspot],
        acceptable: &[FaultClass::MethodInvocationOverhead, FaultClass::CpuHotSpot],
        artifacts: &[Artifact::JfrText, Artifact::ThreadDump],
        jvm_args: &["-Xmx512m"],
        source_line: "inflateCallCost",
        basis: "被调方法数量不变但单次调用做了更贵的工作 ⇒ 总耗时上升而 CPU 采样占比未必破线，这一档正是「按调用量归因」与「按自采样归因」的分歧点，故两态可接受",
        jdk8_runnable: true,
    },
    Scenario {
        id: "S08",
        name: "Trace 下游依赖延迟",
        fault: FaultClass::DownstreamDependencyLatency,
        expected: &[AnomalyKind::LatencyDegradation],
        acceptable: &[FaultClass::DownstreamDependencyLatency],
        artifacts: &[Artifact::Otlp],
        jvm_args: &["-Xmx512m"],
        source_line: "slowDownstream",
        basis: "子 Span 时长占父 Span 的比例被人为拉高而本地工作不变 ⇒ 根因必须落在下游实体上，本服务侧不应给出自身根因结论",
        jdk8_runnable: true,
    },
    Scenario {
        id: "S09",
        name: "Safepoint 时间异常",
        fault: FaultClass::SafepointStall,
        expected: &[AnomalyKind::SafepointStall, AnomalyKind::LatencyDegradation],
        acceptable: &[FaultClass::SafepointStall],
        artifacts: &[Artifact::GcLog, Artifact::JfrText, Artifact::ThreadDump],
        jvm_args: &[
            "-Xmx512m",
            "-XX:+UnlockDiagnosticVMOptions",
            "-XX:+SafepointTimeout",
            "-XX:SafepointTimeoutDelay=200",
        ],
        source_line: "stallSafepoint",
        basis: "在 safepoint 临界区里做一段可延迟的遍历 ⇒ jdk.SafepointBegin/Sync 的同步时间上升而 GC 暂停不升，这一对差值是区分 Safepoint 与 GC 的唯一可靠信号",
        jdk8_runnable: false,
    },
    Scenario {
        id: "S10",
        name: "多因素混合",
        fault: FaultClass::MixedFactors,
        expected: &[
            AnomalyKind::GcOverhead,
            AnomalyKind::CpuUtilization,
            AnomalyKind::ThreadBlockage,
        ],
        acceptable: &[
            FaultClass::GcPressure,
            FaultClass::CpuHotSpot,
            FaultClass::LockContention,
            FaultClass::MixedFactors,
        ],
        artifacts: &[Artifact::GcLog, Artifact::JfrText, Artifact::ThreadDump],
        jvm_args: &["-Xmx128m"],
        source_line: "mixFaults",
        basis: "三种故障同时注入 ⇒ Top-K 允许并列且并列必须有确定 tie-break（R-78）；只报一个根因就是过度自信，计入不合理确定性输出",
        jdk8_runnable: false,
    },
    Scenario {
        id: "S11",
        name: "无明确根因（负样本）",
        fault: FaultClass::NoFault,
        expected: K,
        acceptable: &[FaultClass::NoFault],
        artifacts: &[Artifact::GcLog, Artifact::JfrText, Artifact::ThreadDump],
        jvm_args: &["-Xmx512m"],
        source_line: "healthyBaseline",
        basis: "轻载、无阻塞、堆占用平稳 ⇒ 任何异常检出与任何根因结论都是误报。本场景是 R-75 的主要证据来源，也是「先射箭再画靶」的唯一解药（阈值调歪这里必然变红）",
        jdk8_runnable: true,
    },
];

/// 场景数必须是 11——这是 `JPA-09-004 §20.2` 的字面数，写成别的数字都是把
/// 场景集悄悄缩小（P6 的「6 vs 7 Deadlock mode」同形教训，PD-25 族）。
pub const SCENARIO_COUNT: usize = 11;

/// 按注入分支名反查场景（`FaultApp.java` 的 `switch` 与 `SCENARIO_COUNT` 的
/// 一致性由 `selftest::injector_branch_count_matches_scenario_count` 钉住）。
pub fn by_source_line(line: &str) -> Option<&'static Scenario> {
    ALL.iter().find(|s| s.source_line == line)
}

/// 场景 id → 规格。
pub fn by_id(id: &str) -> Option<&'static Scenario> {
    ALL.iter().find(|s| s.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_are_exactly_eleven_scenarios_in_stable_order() {
        assert_eq!(ALL.len(), SCENARIO_COUNT);
        let ids: Vec<&str> = ALL.iter().map(|s| s.id).collect();
        assert_eq!(
            ids,
            vec!["S01", "S02", "S03", "S04", "S05", "S06", "S07", "S08", "S09", "S10", "S11"]
        );
    }

    #[test]
    fn the_negative_control_is_unique_and_expects_nothing() {
        let negatives: Vec<&Scenario> = ALL
            .iter()
            .filter(|s| s.fault.is_negative_control())
            .collect();
        assert_eq!(
            negatives.len(),
            1,
            "负样本必须恰好一条，否则误报率的分母失去意义"
        );
        assert!(negatives[0].expected.is_empty());
    }

    #[test]
    fn every_anomaly_kind_is_reachable_by_at_least_one_scenario() {
        // 十类异常里若有一类从未被任何场景期待，说明评测面漏了一整类
        // （漏掉的类不会被任何用例发现失败，只会安静地不出现在指标里）。
        let mut uncovered: Vec<&str> = Vec::new();
        for kind in AnomalyKind::ALL {
            let hit = ALL.iter().any(|s| s.expected.contains(&kind));
            if !hit {
                uncovered.push(kind.label());
            }
        }
        assert!(
            uncovered.is_empty(),
            "以下异常类没有任何场景覆盖：{uncovered:?}"
        );
    }

    #[test]
    fn the_signal_taxonomy_is_not_a_renaming_of_section_42() {
        // §4.2 是「异常怎样被认定」，本文件的 AnomalyKind 是「异常出现在哪个观测面」。
        // 两者必须**同时存在且互不冒充**：把 AnomalyKind 直接改名成 §4.2 的十个名字
        // 就丢掉了观测面维度（真值表无法再说「期望 GC 越界」），删掉 AnomalyType
        // 则产品侧 domain::anomaly 的 Anomaly Type 字段失去可对账的取值域。
        let type_labels: Vec<&str> = AnomalyType::ALL.iter().map(|t| t.label()).collect();
        assert_eq!(type_labels.len(), 10);
        for kind in AnomalyKind::ALL {
            let mapped = kind.anomaly_type().label();
            assert!(
                type_labels.contains(&mapped),
                "{} 映射到了不在 §4.2 词表里的类型 {mapped}",
                kind.label()
            );
            // 本轮原型臂只做「对固定阈值越界」，没有参考窗口对比 ⇒ 不得声称 Regression。
            assert_ne!(
                kind.anomaly_type(),
                AnomalyType::Regression,
                "{} 在没有可比基线的前提下被标成回归异常",
                kind.label()
            );
        }
        let kind_labels: Vec<&str> = AnomalyKind::ALL.iter().map(|k| k.label()).collect();
        assert!(
            kind_labels.iter().all(|k| !type_labels.contains(k)),
            "两套词表的名字集不得相交，否则报告里看不出引的是哪个维度"
        );
    }

    #[test]
    fn acceptable_sets_always_contain_the_declared_fault() {
        for s in ALL.iter() {
            assert!(
                s.acceptable.contains(&s.fault),
                "{} 的可接受集不含其声明根因，Top-K 命中判定会恒假",
                s.id
            );
        }
    }
}
