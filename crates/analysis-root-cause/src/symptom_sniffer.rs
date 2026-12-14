//! 症状自动嗅探（**M2**，痛点 12；对齐 `docs/JPA-04-012` §5.5）。
//!
//! # 这一层解决的是一句话：「本层不猜症状」不等于「不能给候选」
//!
//! 现场那次 `root-cause analyze` 报的是 `USAGE_ERROR`——问题陈述里认不出 §5.4 十类
//! 症状之一，且调用方没给 `--symptom`。**不猜是对的**：症状是假设生成器的入口
//! （[`crate::hypothesis::RuleGenerator::generate`] 的第三个入参），猜错一个症状会
//! 生成一整条错误的假设链，而那份报告看起来与一次正常分析完全一样。
//!
//! 但用户可以**显式请求**工具把「我已经算出来的观测」摊开来看，问一句「这些数字
//! 更像十类症状里的哪一类」。那就是本模块：它不读问题陈述、不做自然语言匹配，只对
//! 已经算好的比例与计数套一张可逐行审计的规则表，并且把**命中依据**连同结果一起交
//! 出去——一份没有依据的症状候选与猜出来的没有区别。
//!
//! # 为什么入参不是 `MemoryReport` / `ThreadReport` / `LockReport`
//!
//! 计划 M2 字面写的是 `sniff(memory: Option<&MemoryReport>, …)`。那三个类型住
//! `jpa-report`，而 `jpa-report` 在 `analysis-*` **之上**：本 crate 的依赖面只有
//! kernel + domain + serde（见 `Cargo.toml` 与 lib.rs 模块头），架构守护
//! `analysis_crates_do_not_reach_each_other_or_the_parser_layer` 连 dev-dependency
//! 一起拦，向上引用会直接判红。
//!
//! 因此这里把边界画在本仓既有分工上：**判定规则住本模块，取数折叠住
//! `jpa-application`**（与 [`crate::context`] 只认 `EntityRef` 而不认存储行同法）。
//! 本模块的输入是三个**中性观测面**——纯 `pub` 字段的比例/计数，每个字段都写明
//! 「分子是谁、分母是谁、缺数据时是 `None` 而不是 0」。
//!
//! # 三条护栏
//!
//! 1. **质量档锁死 [`QualityState::Inferred`]**。计划原文写的是 `QualityState::Derived`，
//!    但本仓的质量词表是 §6 的七档，没有第八档，「由已知事实推导得出」那一档就叫
//!    `Inferred`（[`QualityState::confidence_cap`] = 0.75）。新增一档会让七档计数
//!    用例与 `JPA-02-011 §6` 同时失效，代价远大于换个名字。
//! 2. **嗅探结果不得把结论态抬到 POSSIBLE 以上**。这不是措辞约定而是构造期不变量：
//!    [`crate::conclusion::ConclusionBuilder`] 在 `symptom_source = Sniffed` 时按
//!    [`CapReason::SymptomInferred`](crate::conclusion::CapReason) 压上限。
//! 3. **拿不到分母就不命中**。观测面字段是 `Option`，缺数据 ⇒ 该规则**跳过**，
//!    而不是按 0 比较——把「没测到」读成「比例为 0」是 R-75 的注水入口。

use jpa_kernel::QualityState;

use crate::context::{ProblemCharacteristic, SymptomClass};

/// 内存侧观测面（一份 `jpa-memory-report` 产物里嗅探用得着的读数）。
///
/// 字段全部是**事实读数**，不含任何形态判断：走势标签怎么折见
/// `jpa_analysis_memory::timeline`，本层只吃折好的计数。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MemoryObservations {
    /// 来源产物的文件名（进 `basis` 让读者能回指；不写绝对路径）。
    pub source: String,
    /// 图节点总数。`0` = 未拿到图计数（此时可达占比不可算）。
    pub graph_nodes: u64,
    /// 不可达节点数（垃圾）。与 [`MemoryObservations::graph_nodes`] 一起才有占比。
    pub unreachable_nodes: u64,
    /// 超级根 retained 字节 ≈ 可达部分总量。`0` = 未算支配树。
    pub reachable_retained_bytes: u64,
    /// 按直接支配者归因的 retained 最大那一档的类名（在报告给出的 Top-N 窗口内选档，
    /// 类名原样带出、不做改写）。**不是** `top_classes[0]`：那一列的排序键是含嵌套
    /// 重复计数的 `retained_sum`，与本面的分母不同口径。
    pub top_class: Option<String>,
    /// 该档按直接支配者归因的 retained 字节（与 [`MemoryObservations::reachable_retained_bytes`]
    /// 同为「每节点只计一次」，因此占比可对账）。
    pub top_class_retained_bytes: u64,
    /// 泄漏候选条数（H1~H4 合计）。
    pub candidate_count: usize,
    /// 候选里跨 dump 走势为 `MONOTONIC_INCREASING` 的条数。
    ///
    /// 只在喂进 ≥2 份 dump 时才会非 0：单份的走势是 `SINGLE_DUMP`，**不是**「没增长」。
    /// 反方向的 `MONOTONIC_DECREASING` 不在本面：它是 H1 的**反证**，归
    /// `memory_service` 的候选段处理，嗅探层不拿它参与任何比例。
    pub candidates_increasing: usize,
}

/// 线程侧观测面。
///
/// 三张计数表（状态 / 栈顶桶 / 组件）是 `jpa thread` 产物里**已印出来的行**，
/// 本层只拿原值。「什么算阻塞、什么算远程 IO」是本模块的判定，因此住
/// [`BLOCKED_STATE_LABEL`] / [`REMOTE_IO_COMPONENTS`] 这两张表，不住取数层：
/// 判定与规则同处才能逐行审计，否则「阈值 15%」和「阻塞怎么数」分在两个 crate 里，
/// 改哪一边都不报错。
///
/// M1 的共现线程数与池模式命中数不在本面：没有规则读它们（理由同
/// [`LockObservations`] 段末）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThreadObservations {
    /// 来源产物的文件名。
    pub source: String,
    /// 参与计数的线程条数（最后一份快照，与 [`ThreadObservations::wait_bucket_counts`] 同人群）。`0` = 没有可用线程。
    ///
    /// 它不是 [`ThreadObservations::state_reported_threads`] 之和：状态分布只收录
    /// 解出 `Thread.State:` 行的线程，JVM 内部线程不在里面（现场 288 : 255）。
    /// 两个比例类指标用前一个人群，BLOCKED 用后一个，**不得串**。
    pub thread_count: usize,
    /// 线程状态 → 条数（原样带出，标签大小写不敏感匹配）。
    pub state_counts: Vec<(String, usize)>,
    /// 栈顶等待桶 → 条数（`SOCKET_READ` / `BLOCKING_QUEUE_TAKE` 一类，M1 口径）。
    pub wait_bucket_counts: Vec<(String, usize)>,
    /// 组件指纹 → 命中线程条数。
    pub component_counts: Vec<(String, usize)>,
    /// 逐线程的累计 cpu 毫秒行（只有拿到 `cpu=` 头行的线程才在里面）。
    pub cpu_rows: Vec<ThreadCpuRow>,
    /// `cpu_rows` 是否覆盖全部已计数线程。
    ///
    /// `false` ⇒ 逐线程表被 Top-N 截过，拿它的和当分母就是「用部分集合算全量占比」，
    /// 两个 cpu 类指标会直接跳过而不是给出一个偏大的比例。
    pub cpu_rows_are_complete: bool,
}

/// 一条线程的累计 cpu 读数（dump 头行的 `cpu=` 字面量，是**状态量**不是区间量）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadCpuRow {
    /// 线程名（原样，不改写）。
    pub name: String,
    /// 累计 cpu 毫秒。
    pub cpu_ms: u64,
}

/// JVM 内部线程名的前缀表（SN-09 的命中条件）。
///
/// 只列**确定是 JVM 自己拉起**的名字，不列 `Reference Handler` / `Finalizer` 一类
/// 应用可见的守护线程：它们的 CPU 不能归给「JVM 内部停顿」。
pub const JVM_INTERNAL_THREAD_PREFIXES: &[&str] = &[
    "GC Thread#",
    "G1 Concurrent Refinement Thread#",
    "VM Thread",
    "C1 CompilerThread",
    "C2 CompilerThread",
    "JIT CompilerThread",
    "Sweeper thread",
];

/// 栈顶等待桶标签（与 `jpa-analysis-thread::stack_signature::WaitBucket::label()` 同串）。
///
/// 为何写字面量而不是引那个类型：`JPA-09-003 §5.3` 禁 Analysis A→B，本 crate 不
/// 能依赖 `jpa-analysis-thread`（架构守护连 dev-dependency 一起拦）。本层的字面量表
/// 加 [`thread_side_labels_match_the_product_vocabulary`] 用例是两侧词表的锚点：
/// 那边改标签，这里的用例与 app-cli 端到端用例会红。
pub const QUEUE_WAIT_BUCKET: &str = "BLOCKING_QUEUE_TAKE";
/// socket 读等待桶。
pub const SOCKET_READ_BUCKET: &str = "SOCKET_READ";

/// 「阻塞」的状态标签（`JavaThreadState::Blocked` 的产品字面值）。
pub const BLOCKED_STATE_LABEL: &str = "BLOCKED";

/// 远程 IO 组件指纹（SN-07/SN-08 的命中集）及为什么算依赖侧。
///
/// 反面同样重要：`Jackson`（序列化）与 `SkyWalking`（探针）不在列——
/// 前者耗 CPU 不等待外部，后者的栈出现在任何线程里都不能说明依赖侧慢。
pub const REMOTE_IO_COMPONENTS: &[(&str, &str)] = &[
    ("Lettuce", "Redis 客户端"),
    ("OkHttp", "HTTP 客户端"),
    ("HikariCP", "数据库连接池（等连接就是等外部资源）"),
    ("HighGo", "数据库驱动"),
    ("MyBatis", "数据库访问层"),
    ("Nacos", "配置/注册中心客户端"),
];

/// 锁侧观测面。
///
/// 只有三项：本面只装**规则吃得下的读数**。`holder_is_also_waiting`、
/// `distinct_relations_in_stats`、死锁环数一类在产品报告里都存在，但没有规则
/// 读它们，放进面里就变成「填了却没人核对是否还填得对」的死字段——与本模块
/// 唯一能钉住这种漂移的 [`every_rule_names_a_metric_that_the_faces_can_supply`]
/// 用例相冲。要加锁侧规则，同时加读数与本表那一行即可。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LockObservations {
    /// 来源产物的文件名。
    pub source: String,
    /// 锁总数（`graph.lock_count`，SN-05 的分母）。
    ///
    /// 不用热点里的关系数当分母：那是「参与热点统计的关系数」，它自己已经被
    /// 热点筛选削过一道，拿它做分母得到的比例里含有一个未声明的预筛。
    pub lock_count: usize,
    /// 竞争热点里「等待者 ≥ 2」的锁把数（SN-05 的分子）。
    pub contended_locks: usize,
}

impl ThreadObservations {
    /// 逐线程 cpu 行合计出的（内部线程 cpu, 总 cpu, 最忙单线程 cpu）。
    ///
    /// 逐线程表被 Top-N 截过时三项都是 `None`：部分集合的和不是全 JVM 的分母。
    #[must_use]
    pub fn cpu_totals(&self) -> Option<(u64, u64, u64)> {
        if !self.cpu_rows_are_complete || self.cpu_rows.is_empty() {
            return None;
        }
        let mut internal = 0_u64;
        let mut total = 0_u64;
        let mut busiest = 0_u64;
        for row in &self.cpu_rows {
            total = total.saturating_add(row.cpu_ms);
            busiest = busiest.max(row.cpu_ms);
            if JVM_INTERNAL_THREAD_PREFIXES
                .iter()
                .any(|prefix| row.name.starts_with(prefix))
            {
                internal = internal.saturating_add(row.cpu_ms);
            }
        }
        Some((internal, total, busiest))
    }

    /// 状态分布覆盖的线程条数（[`Metric::BlockedShare`] 的分母）。
    ///
    /// 为什么不能改用 [`ThreadObservations::thread_count`]：BLOCKED 的分子是从
    /// `state_counts` 里取的，而那一列只包解出 `Thread.State:` 行的线程；两个分母
    /// 在现场差 13%（288 : 255），串用会把同一份读数直接抬高或稀释那么多。
    /// 反方向同样错：等待桶覆盖每一条线程，拿状态人群当分母只会虚高。
    #[must_use]
    pub fn state_reported_threads(&self) -> usize {
        self.state_counts.iter().map(|(_, count)| count).sum()
    }

    /// 按标签求和（大小写不敏感）；标签表里没有该键时返回 `None` 而不是 0。
    ///
    /// 「产品没印这个桶」与「桶里 0 条线程」必须能被区分：前者该跳过规则，
    /// 后者是一个真的 0% 读数（不会命中任何阈值，但分母仍然成立）。
    #[must_use]
    pub fn count_by_label(table: &[(String, usize)], wanted: &str) -> Option<usize> {
        table
            .iter()
            .find(|(label, _)| label.eq_ignore_ascii_case(wanted))
            .map(|(_, count)| *count)
    }

    /// 远程 IO 组件命中的线程条数（只统计 [`REMOTE_IO_COMPONENTS`] 里的指纹）。
    ///
    /// 一张都没认出来时返回 `None`：组件表为空是「栈里没命中中间件」，
    /// 拿它算比例会得到 0% 并让人以为「已经排除依赖侧」。
    #[must_use]
    pub fn remote_io_threads(&self) -> Option<usize> {
        if self.component_counts.is_empty() {
            return None;
        }
        Some(
            REMOTE_IO_COMPONENTS
                .iter()
                .filter_map(|(label, _)| Self::count_by_label(&self.component_counts, label))
                .sum(),
        )
    }
}

/// 嗅探指标（规则表的左值）。
///
/// 每个指标都是**比例或计数**，且带一个「分母是谁」的口径串——`basis` 里没有口径
/// 的数字会被读成结论，口径在位才能被复核。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Metric {
    /// 可达节点占比（1 − 不可达/总节点）。
    ReachableShare,
    /// 最大 retained 类占总可达 retained 的比。
    TopClassShare,
    /// 跨 dump 单调上升的候选占比。
    IncreasingCandidateShare,
    /// `BLOCKED` 线程占比。
    BlockedShare,
    /// 阻塞队列等待线程占比。
    QueueWaitShare,
    /// socket 读等待线程占比。
    SocketReadShare,
    /// 远程 IO 组件指纹线程占比。
    RemoteIoShare,
    /// 内部线程 cpu 占比。
    InternalCpuShare,
    /// 最忙单线程 cpu 占比。
    BusiestCpuShare,
    /// 线程总数（绝对值，不是比例）。
    ThreadCount,
    /// 锁里「等待者 ≥2」的把数占比（竞争集中度）。
    ContendedLockShare,
}

impl Metric {
    /// 机器标签（进 JSON / 进 `basis`）。
    pub const fn label(self) -> &'static str {
        match self {
            Metric::ReachableShare => "REACHABLE_SHARE",
            Metric::TopClassShare => "TOP_CLASS_SHARE",
            Metric::IncreasingCandidateShare => "INCREASING_CANDIDATE_SHARE",
            Metric::BlockedShare => "BLOCKED_SHARE",
            Metric::QueueWaitShare => "QUEUE_WAIT_SHARE",
            Metric::SocketReadShare => "SOCKET_READ_SHARE",
            Metric::RemoteIoShare => "REMOTE_IO_SHARE",
            Metric::InternalCpuShare => "INTERNAL_CPU_SHARE",
            Metric::BusiestCpuShare => "BUSIEST_CPU_SHARE",
            Metric::ThreadCount => "THREAD_COUNT",
            Metric::ContendedLockShare => "CONTENDED_LOCK_SHARE",
        }
    }

    /// 口径说明（分子/分母/缺数语义）。
    pub const fn caliber(self) -> &'static str {
        match self {
            Metric::ReachableShare => {
                "可达节点 / 图节点总数（HPROF 单份快照的支配树可达性，非实时堆占用）"
            }
            Metric::TopClassShare => {
                "按直接支配者归因的 retained 最大档的 by-idom / 超级根 retained（两侧同为「每节点只计一次」的可对账口径；同一个类跨 ClassLoader 已合并；只在报告给出的 Top-N 窗口内选档，窗口截断只会低估、不会虚高）"
            }
            Metric::IncreasingCandidateShare => {
                "跨 dump 走势为 MONOTONIC_INCREASING 的候选 / 泄漏候选总数（需 ≥2 份 dump）"
            }
            Metric::BlockedShare => {
                "BLOCKED 线程 / 状态分布覆盖的线程数（只统计解出 `Thread.State:` 行的线程，\
                 JVM 内部线程无该行、不在本人群）"
            }
            Metric::QueueWaitShare => {
                "栈顶桶为 BLOCKING_QUEUE_TAKE 的线程 / 最后一份快照的线程条数（与分子同人群；\
                 无栈不落桶）"
            }
            Metric::SocketReadShare => {
                "栈顶桶为 SOCKET_READ 的线程 / 最后一份快照的线程条数（与分子同人群；\
                 快照时刻的瞬时状态，非累计等待时长）"
            }
            Metric::RemoteIoShare => {
                "命中远程 IO 组件指纹的线程 / 最后一份快照的线程条数（一条线程可命中多个\
                 指纹，因此分子是上界；指纹是包名前缀命中，不等于正在发请求）"
            }
            Metric::InternalCpuShare => {
                "JVM 内部线程（GC/VM/JIT）累计 cpu 毫秒 / 已列线程累计 cpu 毫秒（仅当逐线程表未被 Top-N 截断）"
            }
            Metric::BusiestCpuShare => {
                "最忙单线程累计 cpu 毫秒 / 已列线程累计 cpu 毫秒（累计值之比，不是瞬时占用率）"
            }
            Metric::ThreadCount => "最后一份快照的线程条数（绝对值，含无状态行的 JVM 内部线程）",
            Metric::ContendedLockShare => {
                "等待者 ≥2 的锁把数 / 锁总数（竞争集中度，不是竞争时长）"
            }
        }
    }
}

/// 一条嗅探规则：指标过阈值 ⇒ 落到某个症状类。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SniffRule {
    /// 规则号（进 `basis`，便于规范与用例逐条点名）。
    pub id: &'static str,
    /// 左值指标。
    pub metric: Metric,
    /// 阈值（**含等号**：`observed >= threshold` 命中）。
    pub threshold: f64,
    /// 命中的症状类。
    pub symptom: SymptomClass,
    /// 为什么这个读数与该症状同向（一句话，不含因果断言）。
    pub rationale: &'static str,
}

/// 规则表（逐行可读、逐行可打；阈值改动必须同步 §5.5）。
///
/// 阈值是**下界**而不是判据：过线只说明「这个比例到了值得看的量级」，它回答的是
/// §5.1 的「可观测表现」，不回答「是不是根因」。
pub const SNIFF_RULES: &[SniffRule] = &[
    SniffRule {
        id: "SN-01",
        metric: Metric::TopClassShare,
        threshold: 0.20,
        symptom: SymptomClass::MemoryRetention,
        rationale: "单个类的 retained 占了可达总量的两成以上，堆里有一类东西在被留住",
    },
    SniffRule {
        id: "SN-02",
        metric: Metric::ReachableShare,
        threshold: 0.60,
        symptom: SymptomClass::MemoryRetention,
        rationale: "多数节点是可达的，占比高说明这不是「垃圾来不及清」而是「对象还在被引用」",
    },
    SniffRule {
        id: "SN-03",
        metric: Metric::IncreasingCandidateShare,
        threshold: 0.30,
        symptom: SymptomClass::MemoryRetention,
        rationale: "跨 dump 走势单调上升的候选占了三成以上，与保留形态同向",
    },
    SniffRule {
        id: "SN-04",
        metric: Metric::BlockedShare,
        threshold: 0.15,
        symptom: SymptomClass::Contention,
        rationale: "BLOCKED 线程占了 15% 以上，取锁等待已经不是零星现象",
    },
    SniffRule {
        id: "SN-05",
        metric: Metric::ContendedLockShare,
        threshold: 0.20,
        symptom: SymptomClass::Contention,
        rationale: "多把锁同时有多个等待者，竞争集中在锁而不是个别线程",
    },
    SniffRule {
        id: "SN-06",
        metric: Metric::QueueWaitShare,
        threshold: 0.15,
        symptom: SymptomClass::Queueing,
        rationale: "线程停在阻塞队列的取元素上，形态是等活而不是干活",
    },
    SniffRule {
        id: "SN-07",
        metric: Metric::SocketReadShare,
        threshold: 0.20,
        symptom: SymptomClass::DependencyLatency,
        rationale: "两成以上线程卡在 socket 读，等待对象在进程外",
    },
    SniffRule {
        id: "SN-08",
        metric: Metric::RemoteIoShare,
        threshold: 0.20,
        symptom: SymptomClass::DependencyLatency,
        rationale: "远程客户端组件指纹覆盖了两成以上线程，与依赖侧延迟同向",
    },
    SniffRule {
        id: "SN-09",
        metric: Metric::InternalCpuShare,
        threshold: 0.15,
        symptom: SymptomClass::JvmInternalDelay,
        rationale: "GC/VM/JIT 线程吃掉的累计 cpu 过了一成半，停顿的来源在 JVM 内部",
    },
    SniffRule {
        id: "SN-10",
        metric: Metric::ThreadCount,
        threshold: 400.0,
        symptom: SymptomClass::ResourcePressure,
        rationale: "线程数量级到了几百条，调度与栈内存本身构成资源压力",
    },
    SniffRule {
        id: "SN-11",
        metric: Metric::BusiestCpuShare,
        threshold: 0.30,
        symptom: SymptomClass::ExecutionSlowdown,
        rationale: "累计 cpu 高度集中在单条线程，执行路径上有一个热点在耗时间",
    },
];

/// 一条命中的结果：症状 + 是哪几条规则给的 + 每个数字的口径。
#[derive(Debug, Clone, PartialEq)]
pub struct SniffedSymptom {
    /// §5.2 问题特征（`confidence` 恒为 `Inferred`，见模块头护栏 1）。
    pub characteristic: ProblemCharacteristic,
    /// 规则号（`SN-01` 一类），按 id 升序。
    pub rules: Vec<&'static str>,
    /// 主要指标（多规则命中同一症状时取**超出阈值最多**的那个）。
    pub metric: Metric,
    /// 该指标的观测值。
    pub observed: f64,
    /// 该指标的阈值。
    pub threshold: f64,
    /// 逐条命中依据（`规则号 指标=值 ≥ 阈值（口径） 来源文件 为什么同向`）。
    pub basis: Vec<String>,
    /// 本条推断所依据的产物文件名（去重升序）。
    pub sources: Vec<String>,
}

impl SniffedSymptom {
    /// 证据段的来源标记（计划 M2 逐字要求：`source=sniffer`）。
    pub const SOURCE_TAG: &'static str = "source=sniffer";

    /// 进报告 Limitations 的一句话。
    ///
    /// 「非用户申报」必须写在症状旁边而不是文末：读者第一眼看到的应该是这个症状
    /// 是谁给的，否则嗅探结果会被当成用户诉求去复核。
    #[must_use]
    pub fn limitation(&self) -> String {
        format!(
            "症状 {} 由工具从 {} 推断（{}），非用户申报；结论态上限压到 POSSIBLE",
            self.characteristic.symptom.label(),
            if self.sources.is_empty() {
                "已分析产物".to_string()
            } else {
                self.sources.join("、")
            },
            Self::SOURCE_TAG
        )
    }
}

/// 症状的来源（**护栏 2** 的载体）。
///
/// 它不是注释字段：[`crate::conclusion::ConclusionBuilder`] 在本值为
/// [`SymptomSource::Sniffed`] 时把结论上限压到 `POSSIBLE` 并写明
/// [`CapReason::SymptomInferred`](crate::conclusion::CapReason)。因此「忘了标来源」
/// 在类型层无处可写——`conclude_with` 的入参是**必选**的，编译器不接受缺省。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SymptomSource {
    /// 用户申报：`--symptom` 显式给定，或问题陈述里逐字命中 §5.4 标签。
    Declared,
    /// 工具嗅探：本模块的规则表从已分析产物推断得出。
    Sniffed,
}

impl SymptomSource {
    /// 字面值（进 JSON 与审计行）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            SymptomSource::Declared => "DECLARED",
            SymptomSource::Sniffed => "SNIFFED",
        }
    }

    /// 本来源是否要求压档到 `POSSIBLE`（§5.5）。
    #[must_use]
    pub const fn caps_the_conclusion(self) -> bool {
        matches!(self, SymptomSource::Sniffed)
    }
}

/// 嗅探一个指标。缺分母 ⇒ `None`（该规则跳过，不按 0 比较）。
fn observe(
    metric: Metric,
    memory: Option<&MemoryObservations>,
    thread: Option<&ThreadObservations>,
    lock: Option<&LockObservations>,
) -> Option<f64> {
    match metric {
        Metric::ReachableShare | Metric::TopClassShare | Metric::IncreasingCandidateShare => {
            let memory = memory?;
            match metric {
                Metric::ReachableShare => {
                    let reachable = memory.graph_nodes.checked_sub(memory.unreachable_nodes)?;
                    int_ratio(reachable, memory.graph_nodes)
                }
                Metric::TopClassShare => int_ratio(
                    memory.top_class_retained_bytes,
                    memory.reachable_retained_bytes,
                ),
                _ => int_ratio(
                    memory.candidates_increasing as u64,
                    memory.candidate_count as u64,
                ),
            }
        }
        Metric::BlockedShare
        | Metric::QueueWaitShare
        | Metric::SocketReadShare
        | Metric::RemoteIoShare
        | Metric::ThreadCount
        | Metric::InternalCpuShare
        | Metric::BusiestCpuShare => {
            let thread = thread?;
            if thread.thread_count == 0 {
                return None;
            }
            let count = thread.thread_count as u64;
            match metric {
                Metric::ThreadCount => Some(thread.thread_count as f64),
                // cpu 类比例只能从逐线程行算：那里才知道表是否被 Top-N 截过。
                Metric::InternalCpuShare | Metric::BusiestCpuShare => {
                    let (internal, total, busiest) = thread.cpu_totals()?;
                    if metric == Metric::InternalCpuShare {
                        int_ratio(internal, total)
                    } else {
                        int_ratio(busiest, total)
                    }
                }
                // 计数表里没有该标签 ⇒ None（跳过规则），而不是「该桶 0 条」。
                // BLOCKED 的分母是另一个人群：它的分子只住在状态分布里。
                Metric::BlockedShare => int_ratio(
                    ThreadObservations::count_by_label(&thread.state_counts, BLOCKED_STATE_LABEL)?
                        as u64,
                    thread.state_reported_threads() as u64,
                ),
                Metric::QueueWaitShare => int_ratio(
                    ThreadObservations::count_by_label(
                        &thread.wait_bucket_counts,
                        QUEUE_WAIT_BUCKET,
                    )? as u64,
                    count,
                ),
                Metric::SocketReadShare => int_ratio(
                    ThreadObservations::count_by_label(
                        &thread.wait_bucket_counts,
                        SOCKET_READ_BUCKET,
                    )? as u64,
                    count,
                ),
                _ => int_ratio(thread.remote_io_threads()? as u64, count),
            }
        }
        Metric::ContendedLockShare => {
            let lock = lock?;
            int_ratio(lock.contended_locks as u64, lock.lock_count as u64)
        }
    }
}

/// `u64` 计数折成比例，分母 0 → `None`。
fn int_ratio(numerator: u64, denominator: u64) -> Option<f64> {
    if denominator == 0 {
        None
    } else {
        Some(numerator as f64 / denominator as f64)
    }
}

/// 指标读数落在哪个产物上（`basis` 与 `sources` 的可追溯处）。
fn source_of(metric: Metric, faces: &Faces) -> Option<String> {
    let name = match metric {
        Metric::ReachableShare | Metric::TopClassShare | Metric::IncreasingCandidateShare => {
            faces.0.source.as_str()
        }
        Metric::ContendedLockShare => faces.2.source.as_str(),
        _ => faces.1.source.as_str(),
    };
    (!name.is_empty()).then(|| name.to_string())
}

/// 三面观测值的 owned 形态（`basis` 里要回指文件名，故先各克隆一份缺省值）。
type Faces = (MemoryObservations, ThreadObservations, LockObservations);

/// 读数在说什么对象（能指名就指名）。
///
/// 「`TOP_CLASS_SHARE = 0.4`」与「`TOP_CLASS_SHARE = 0.4`，首个类是
/// `com/synth/Session`」不是一回事：前者只是一个过线的比例，后者才让人看出
/// 这个比例在说什么。没有可指名对象的指标返回 `None`，**不编一个**。
fn subject_of(metric: Metric, faces: &Faces) -> Option<String> {
    match metric {
        Metric::TopClassShare => faces.0.top_class.clone(),
        Metric::BlockedShare => Some(BLOCKED_STATE_LABEL.to_string()),
        Metric::QueueWaitShare => Some(QUEUE_WAIT_BUCKET.to_string()),
        Metric::SocketReadShare => Some(SOCKET_READ_BUCKET.to_string()),
        Metric::RemoteIoShare => Some(
            REMOTE_IO_COMPONENTS
                .iter()
                .map(|(label, _)| *label)
                .collect::<Vec<_>>()
                .join("/"),
        ),
        Metric::InternalCpuShare => Some("GC/VM/JIT 线程".to_string()),
        _ => None,
    }
}

/// 跑一次嗅探。
///
/// 三份观测面都是 `Option`：**只喂得出的那一侧参与判定**（只喂线程报告就只能嗅出
/// 线程/锁形态的症状类，这是事实而不是缺陷）。
///
/// 返回按「命中规则条数降序 → 超出阈值幅度降序 → 症状标签升序」排序的**候选清单**，
/// 同症状的多条规则合并成一条。空 `Vec` = 一个都没过线，调用方必须把它当
/// 「没有证据支撑任何候选」处理（退 rc=2 让用户显式给 `--symptom`），
/// **不得**为了不让命令失败而放宽阈值或退回首条。
#[must_use]
pub fn sniff(
    memory: Option<&MemoryObservations>,
    thread: Option<&ThreadObservations>,
    lock: Option<&LockObservations>,
) -> Vec<SniffedSymptom> {
    let faces: Faces = (
        memory.cloned().unwrap_or_default(),
        thread.cloned().unwrap_or_default(),
        lock.cloned().unwrap_or_default(),
    );

    let mut by_symptom: Vec<SniffedSymptom> = Vec::new();
    for rule in SNIFF_RULES {
        let Some(observed) = observe(rule.metric, memory, thread, lock) else {
            continue;
        };
        if !(observed >= rule.threshold && observed.is_finite()) {
            continue;
        }
        let mut basis_line = format!(
            "{} {}={:.4} ≥ 阈值 {:.4}；口径：{}；依据：{}",
            rule.id,
            rule.metric.label(),
            observed,
            rule.threshold,
            rule.metric.caliber(),
            rule.rationale,
        );
        if let Some(subject) = subject_of(rule.metric, &faces) {
            basis_line.push_str(&format!("；读数对象：{subject}"));
        }
        let source = source_of(rule.metric, &faces);
        let margin = observed - rule.threshold;
        if let Some(existing) = by_symptom
            .iter_mut()
            .find(|item| item.characteristic.symptom == rule.symptom)
        {
            existing.rules.push(rule.id);
            existing.basis.push(basis_line);
            if let Some(name) = source.filter(|name| !existing.sources.contains(name)) {
                existing.sources.push(name);
            }
            // 主要指标取「超出阈值最多」的一条：并列时保留先到，保证同输入同输出。
            if margin > existing.observed - existing.threshold {
                existing.metric = rule.metric;
                existing.observed = observed;
                existing.threshold = rule.threshold;
            }
            continue;
        }
        by_symptom.push(SniffedSymptom {
            characteristic: characteristic_of(rule.symptom, rule.metric, observed),
            rules: vec![rule.id],
            metric: rule.metric,
            observed,
            threshold: rule.threshold,
            basis: vec![basis_line],
            sources: source.into_iter().collect(),
        });
    }

    for item in &mut by_symptom {
        item.rules.sort_unstable();
        item.rules.dedup();
        item.sources.sort();
    }
    by_symptom.sort_by(|left, right| {
        right
            .rules
            .len()
            .cmp(&left.rules.len())
            .then_with(|| {
                (right.observed - right.threshold)
                    .partial_cmp(&(left.observed - left.threshold))
                    .unwrap_or(core::cmp::Ordering::Equal)
            })
            .then_with(|| {
                left.characteristic
                    .symptom
                    .label()
                    .cmp(right.characteristic.symptom.label())
            })
    });
    by_symptom
}

/// 组一条 §5.2 问题特征。
///
/// 只有 `symptom` / `magnitude` / `magnitude_basis` / `confidence` 四项有值：
/// 其余六项（受影响范围、起始时刻、时长、频次、负载关系、性能与资源影响）需要
/// 用户申报或跨窗口数据，快照类产物给不出，**留 `None` 而不是编一个**。
/// `start_time` 尤其不能拿 dump 的采集时刻顶替——那是「我什么时候看的」，
/// 不是「问题什么时候开始的」（`docs/JPA-02-011` §5.4）。
fn characteristic_of(
    symptom: SymptomClass,
    metric: Metric,
    observed: f64,
) -> ProblemCharacteristic {
    ProblemCharacteristic {
        symptom,
        affected_scope: Vec::new(),
        start_time: None,
        duration_ms: None,
        magnitude: Some(observed),
        magnitude_basis: Some(metric.caliber().to_string()),
        frequency_per_minute: None,
        workload_relation: None,
        performance_impact: None,
        resource_impact: None,
        confidence: QualityState::Inferred,
    }
}

/// 十类症状里**不嗅探**的三类及原因（进 §5.5 与报告，防止用户以为「没报就是没有」）。
///
/// 本表与 [`SNIFF_RULES`] 的映射必须覆盖 §5.4 十类，否则一类会既进不了规则表、
/// 又不在「本层不判断」清单里——报告就会把「从没看过这个量」读成「这个量正常」。
/// 覆盖关系由 `the_ten_symptom_classes_are_all_accounted_for` 钉住。
pub const NOT_SNIFFABLE: [(&SymptomClassNote, &str); 3] = [
    (
        &SymptomClassNote(SymptomClass::ThroughputDegradation),
        "吞吐是速率量，需要跨窗口的请求计数；单份 dump 里没有任何一侧的分母",
    ),
    (
        &SymptomClassNote(SymptomClass::ErrorPropagation),
        "错误传播需要 span/日志的因果边，堆与线程快照里没有错误对象谱系",
    ),
    (
        &SymptomClassNote(SymptomClass::GcPressure),
        "GC 压力是暂停时长/频率量，它的读数属 `jpa-gc-report` 的字段（已被 §5.5 的输入面排除）；堆与线程快照只有 GC 线程的累计 cpu，那属于 JVM_INTERNAL_DELAY，不等于 GC 压力",
    ),
];

/// [`NOT_SNIFFABLE`] 的载体（`const` 数组里要能带症状类，故包一层）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SymptomClassNote(pub SymptomClass);

impl SymptomClassNote {
    /// 症状标签。
    #[must_use]
    pub const fn label(self) -> &'static str {
        self.0.label()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory() -> MemoryObservations {
        MemoryObservations {
            source: "mem.json".to_string(),
            graph_nodes: 1_000_000,
            unreachable_nodes: 200_000,
            reachable_retained_bytes: 1_000_000_000,
            top_class: Some("com/synth/Session".to_string()),
            top_class_retained_bytes: 400_000_000,
            candidate_count: 10,
            candidates_increasing: 5,
        }
    }

    fn thread() -> ThreadObservations {
        ThreadObservations {
            source: "thr.json".to_string(),
            thread_count: 500,
            state_counts: vec![
                (BLOCKED_STATE_LABEL.to_string(), 100),
                ("RUNNABLE".to_string(), 200),
                ("WAITING".to_string(), 200),
            ],
            wait_bucket_counts: vec![
                (QUEUE_WAIT_BUCKET.to_string(), 80),
                (SOCKET_READ_BUCKET.to_string(), 120),
                ("PARK".to_string(), 150),
            ],
            component_counts: vec![
                ("Lettuce".to_string(), 50),
                ("OkHttp".to_string(), 40),
                ("HikariCP".to_string(), 30),
                ("Jackson".to_string(), 90),
            ],
            cpu_rows: vec![
                ThreadCpuRow {
                    name: "GC Thread#0".to_string(),
                    cpu_ms: 600,
                },
                ThreadCpuRow {
                    name: "VM Thread".to_string(),
                    cpu_ms: 400,
                },
                ThreadCpuRow {
                    name: "http-nio-8080-exec-1".to_string(),
                    cpu_ms: 4_000,
                },
                ThreadCpuRow {
                    name: "main".to_string(),
                    cpu_ms: 5_000,
                },
            ],
            cpu_rows_are_complete: true,
        }
    }

    fn lock() -> LockObservations {
        LockObservations {
            source: "lock.json".to_string(),
            lock_count: 20,
            contended_locks: 5,
        }
    }

    #[test]
    fn thread_side_labels_match_the_product_vocabulary() {
        // 本 crate 不能依赖 `jpa-analysis-thread`（C2 裁定），因此两侧词表靠字面量对齐。
        // 这里钉的是「本侧的常量没被人顺手改掉」；另一侧（产品真的印什么串）由
        // `app-cli/tests/diagnosis.rs` 的端到端用例钉：那边改标签，这条与它一起红。
        assert_eq!(QUEUE_WAIT_BUCKET, "BLOCKING_QUEUE_TAKE");
        assert_eq!(SOCKET_READ_BUCKET, "SOCKET_READ");
        assert_eq!(BLOCKED_STATE_LABEL, "BLOCKED");
        // 判定表的故意遗漏：这两类指纹出现在栈里不能说明依赖侧慢。
        let labels: Vec<&str> = REMOTE_IO_COMPONENTS
            .iter()
            .map(|(label, _)| *label)
            .collect();
        for not_dependency in ["Jackson", "SkyWalking", "TongWeb"] {
            assert!(
                !labels.contains(&not_dependency),
                "{not_dependency} 不该被当成远程 IO 组件"
            );
        }
        assert!(REMOTE_IO_COMPONENTS.iter().all(|(_, why)| !why.is_empty()));
        // 内部线程表只列 JVM 自己拉起的名字，应用可见的守护线程不在列。
        for visible in ["Reference Handler", "Finalizer", "Signal Dispatcher"] {
            assert!(
                !JVM_INTERNAL_THREAD_PREFIXES
                    .iter()
                    .any(|prefix| visible.starts_with(prefix)),
                "{visible} 的 CPU 不能归给 JVM 内部停顿"
            );
        }
        // 护栏 3：「表里没这个标签」与「标签下是 0」必须可区分。
        let face = ThreadObservations {
            state_counts: vec![(BLOCKED_STATE_LABEL.to_string(), 0)],
            thread_count: 100,
            ..Default::default()
        };
        assert_eq!(
            ThreadObservations::count_by_label(&face.state_counts, "BLOCKED"),
            Some(0)
        );
        assert_eq!(
            ThreadObservations::count_by_label(&face.state_counts, "NEW"),
            None,
            "产品没印这个桶 ≠ 桶里 0 条"
        );
        // Top-N 截断时 cpu 类指标整体不给值，不用部分集合算全量占比。
        let truncated = ThreadObservations {
            cpu_rows: face_cpu_rows(),
            cpu_rows_are_complete: false,
            ..Default::default()
        };
        assert!(truncated.cpu_totals().is_none());
        assert!(observe(Metric::InternalCpuShare, None, Some(&truncated), None).is_none());
    }

    fn face_cpu_rows() -> Vec<ThreadCpuRow> {
        vec![ThreadCpuRow {
            name: "GC Thread#0".to_string(),
            cpu_ms: 100,
        }]
    }

    /// 两个线程人群不得互串（本次现场偏离的直接回归用例）。
    ///
    /// 人群差取现场 ctl1（快照 288 : 有状态行 255），139 条排队线程因此从 0.4826
    /// 被报成 0.5451；反向拿 288 去除状态人群里的 BLOCKED 则把读数稀释 13%。
    /// 而在仓库夹具（`sniff_product_contract`）上，桶总数 31 除以状态人群 21 = 1.48，
    /// 「份额」加起来超过 100%。（BLOCKED 的具体条数是合成的——现场四份都没有
    /// BLOCKED 线程，那条规则在本案例里因「表里没这个标签」而被跳过。）
    #[test]
    fn the_two_thread_denominators_do_not_cross_populations() {
        let face = ThreadObservations {
            source: "thr.json".to_string(),
            thread_count: 288,
            state_counts: vec![
                (BLOCKED_STATE_LABEL.to_string(), 86),
                ("RUNNABLE".to_string(), 100),
                ("WAITING".to_string(), 69),
            ],
            wait_bucket_counts: vec![
                (QUEUE_WAIT_BUCKET.to_string(), 139),
                (SOCKET_READ_BUCKET.to_string(), 96),
            ],
            component_counts: vec![("OkHttp".to_string(), 6)],
            ..Default::default()
        };
        assert_eq!(
            face.state_reported_threads(),
            255,
            "33 条 JVM 内部线程无状态行"
        );
        let ratio = |metric: Metric| observe(metric, None, Some(&face), None).expect("有分母");
        for (metric, want) in [
            (Metric::QueueWaitShare, 139.0 / 288.0),
            (Metric::SocketReadShare, 96.0 / 288.0),
            (Metric::RemoteIoShare, 6.0 / 288.0),
            (Metric::BlockedShare, 86.0 / 255.0),
        ] {
            assert!(
                (ratio(metric) - want).abs() < 1e-12,
                "{} 的分母串了人群：实得 {}，应为 {want}",
                metric.label(),
                ratio(metric)
            );
        }
        // 串回去会超 1 的是「桶总份额」：现场 ctl1 的桶之和恰等于快照条数 288，
        // 除以窄人群 255 得 1.13。本面只保证每个比例都在自己的分母里算。
        assert!(ratio(Metric::QueueWaitShare) <= 1.0, "份额不得超过 1");
        assert_eq!(
            ratio(Metric::ThreadCount),
            288.0,
            "THREAD_COUNT 给的是快照人群"
        );
        // 状态表为空 ⇒ BLOCKED 没有分母，跳过规则而不是报 0%（与「桶里 0 条」区分）。
        let no_state = ThreadObservations {
            state_counts: Vec::new(),
            ..face.clone()
        };
        assert_eq!(
            observe(Metric::BlockedShare, None, Some(&no_state), None),
            None
        );
        assert!(
            observe(Metric::QueueWaitShare, None, Some(&no_state), None).is_some(),
            "快照人群仍成立，排队份额不得因为状态表缺数而被跳过"
        );
    }

    #[test]
    fn every_rule_names_a_metric_that_the_faces_can_supply() {
        // 加了规则却忘了在 `observe` 里接指标 ⇒ 该规则永不命中，而表看起来是对的。
        // 这条用例把「表里有、算不出」的漂移钉住：三个面全给足时每条规则都必须给值。
        let faces: Faces = (memory(), thread(), lock());
        for rule in SNIFF_RULES {
            assert!(
                observe(rule.metric, Some(&faces.0), Some(&faces.1), Some(&faces.2)).is_some(),
                "规则 {} 的指标 {} 在三面齐备时算不出来",
                rule.id,
                rule.metric.label()
            );
        }
    }

    #[test]
    fn a_hit_carries_its_rule_id_observed_value_and_caliber() {
        let hits = sniff(Some(&memory()), None, None);
        let retention = hits
            .iter()
            .find(|hit| hit.characteristic.symptom == SymptomClass::MemoryRetention)
            .expect("可达 80% + 首类 40% 必须命中保留");
        assert_eq!(retention.rules, vec!["SN-01", "SN-02", "SN-03"]);
        assert_eq!(retention.characteristic.confidence, QualityState::Inferred);
        assert!(retention.basis.iter().all(|line| line.contains("口径：")));
        // 比例得说清它在说什么对象，否则「40%」会被读成一个无关主体的统计量。
        assert!(retention
            .basis
            .iter()
            .any(|line| line.contains("读数对象：com/synth/Session")));
        assert_eq!(retention.sources, vec!["mem.json".to_string()]);
        assert!(retention.limitation().contains("非用户申报"));
        assert!(retention.limitation().contains(SniffedSymptom::SOURCE_TAG));
    }

    #[test]
    fn a_missing_denominator_skips_the_rule_instead_of_comparing_zero() {
        let mut face = memory();
        face.reachable_retained_bytes = 0; // 支配树没算 ⇒ 首类占比没有分母
        let hits = sniff(Some(&face), None, None);
        assert!(
            hits.iter()
                .flat_map(|hit| hit.rules.iter())
                .all(|id| *id != "SN-01"),
            "分母缺失时 SN-01 必须被跳过：{hits:?}"
        );
        // 其余有分母的规则照常工作。
        assert!(hits.iter().any(|hit| hit.rules.contains(&"SN-02")));
    }

    #[test]
    fn an_empty_input_produces_no_candidates() {
        assert!(sniff(None, None, None).is_empty());
        let quiet = MemoryObservations {
            source: "mem.json".to_string(),
            graph_nodes: 100,
            unreachable_nodes: 99,
            reachable_retained_bytes: 1_000,
            top_class: Some("a/B".to_string()),
            top_class_retained_bytes: 10,
            candidate_count: 0,
            candidates_increasing: 0,
        };
        assert!(sniff(Some(&quiet), None, None).is_empty());
    }

    #[test]
    fn the_ordering_is_deterministic_for_equal_scores() {
        let first = sniff(Some(&memory()), Some(&thread()), Some(&lock()));
        let second = sniff(Some(&memory()), Some(&thread()), Some(&lock()));
        let labels = |hits: &[SniffedSymptom]| -> Vec<String> {
            hits.iter()
                .map(|hit| {
                    format!(
                        "{}:{}",
                        hit.characteristic.symptom.label(),
                        hit.rules.join("+")
                    )
                })
                .collect()
        };
        assert_eq!(labels(&first), labels(&second), "同输入必须同序同内容");
        assert!(
            first.len() >= 4,
            "三面齐备时至少该有保留/竞争/排队/依赖四条：{first:?}"
        );
    }

    #[test]
    fn a_thread_only_input_never_reaches_a_memory_symptom() {
        let hits = sniff(None, Some(&thread()), None);
        assert!(
            hits.iter()
                .all(|hit| hit.characteristic.symptom != SymptomClass::MemoryRetention),
            "没喂内存产物却嗅出内存保留 = 拿别的域的数编症状：{hits:?}"
        );
        assert!(hits
            .iter()
            .any(|hit| hit.sources == vec!["thr.json".to_string()]));
    }

    #[test]
    fn the_threshold_is_inclusive() {
        let face = ThreadObservations {
            thread_count: 400,
            ..Default::default()
        };
        let hits = sniff(None, Some(&face), None);
        assert!(
            hits.iter()
                .any(|hit| hit.rules.contains(&"SN-10") && (hit.observed - 400.0).abs() < 1e-9),
            "阈值含等号：恰好 400 条线程必须命中 SN-10：{hits:?}"
        );
    }

    #[test]
    fn the_not_sniffable_classes_are_never_emitted() {
        // 全量输入也不许嗅出这几类（它们需要的分母在本层根本没有）。
        let hits = sniff(Some(&memory()), Some(&thread()), Some(&lock()));
        for (note, _) in NOT_SNIFFABLE {
            assert!(
                !hits.iter().any(|hit| hit.characteristic.symptom == note.0),
                "{} 不在可嗅探之列，规则表把它放出来了",
                note.label()
            );
        }
        assert!(NOT_SNIFFABLE.iter().all(|(_, why)| !why.is_empty()));
    }

    #[test]
    fn the_ten_symptom_classes_are_all_accounted_for() {
        // §5.4 的每一类要么能被某条规则嗅出，要么被点名「本层不看这个量」。
        // 缺了这层覆盖检查，一类就会从两侧同时静默消失：规则表没有它、
        // NOT_SNIFFABLE 也没有它，于是报告里的「没报」被读成「这个量正常」。
        let mut covered: Vec<&'static str> = SNIFF_RULES
            .iter()
            .map(|rule| rule.symptom.label())
            .collect();
        covered.extend(NOT_SNIFFABLE.iter().map(|(note, _)| note.label()));
        for class in SymptomClass::ALL {
            assert!(
                covered.contains(&class.label()),
                "{} 既不在规则表也不在不嗅探清单",
                class.label()
            );
        }
        assert_eq!(SymptomClass::ALL.len(), 10, "§5.4 十类是本章的前提");
        // 两张表不得打架：被规则放出来的类不能再被声明为不判断。
        for (note, _) in NOT_SNIFFABLE {
            assert!(
                !SNIFF_RULES.iter().any(|rule| rule.symptom == note.0),
                "{} 同时出现在规则表与不嗅探清单",
                note.label()
            );
        }
    }

    #[test]
    fn the_sniffer_never_emits_a_declared_confidence() {
        // 护栏 1：任何一条候选的质量档都必须是 Inferred，且不超过该档的置信上限。
        let hits = sniff(Some(&memory()), Some(&thread()), Some(&lock()));
        assert!(!hits.is_empty());
        for hit in &hits {
            assert_eq!(hit.characteristic.confidence, QualityState::Inferred);
            assert!(hit.characteristic.confidence.confidence_cap() <= 0.75);
            // §5.2 十项里嗅探只能填三项（symptom / magnitude / confidence）：
            // `magnitude_basis` 是口径而非独立项（`stated_dimensions` 不数它），
            // 其余六项需要用户申报或跨窗口数据。嗅探报告读起来应该是「只有三个数」。
            assert_eq!(hit.characteristic.stated_dimensions(), 3);
            assert!(
                hit.characteristic.magnitude_is_reportable(),
                "给了幅度就必须带口径，否则这个数不可复核（R-75）"
            );
        }
    }
}
