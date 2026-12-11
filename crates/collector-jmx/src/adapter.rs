//! `contract::Collector` 的 JMX 实现（`JPA-09-003 §4.4.1` 八项职责的落地面）。
//!
//! # 本模块只做「装配」，不做任何新的采集语义
//!
//! 一轮该发什么请求住在 [`crate::bridge::JmxBridge::plan_round`]，值怎么变成点住在
//! [`crate::normalizer`]，什么时候该发住在 [`crate::sampling::Scheduler`]。本模块
//! 干的是把它们接成 trait 要求的形状：`preflight → start → poll* → stop/cancel`。
//! 任何在这里重新实现的分批/归一化/节流都是第二套真相（R-17 族）。
//!
//! # 为什么传输层是注入的
//!
//! [`BridgeFactory`] 而不是「直接在 `start` 里 `Command::new("java")`」：CI 上没有
//! JDK，而计划 §Test Plan 的 CLI 行明确要求「假 bridge，CI 无 JDK 也必须全绿」。
//! 真进程臂在 [`crate::transport::ProcessTransport`]，测试臂是一个闭包。
//! 这不是为了测试而做的抽象——`JPA-03-002 §15.7` 的两臂（tools.jar / `jdk.attach`）
//! 本来就需要按探测结果换不同的启动规格，注入点是业务需求本身。
//!
//! # 身份复核为什么是推断而不是直读
//!
//! `JPA-05-001 §7.6` 第 4 条要求「JVM 身份变化取消」。桥在握手时回
//! `target_started_at_ms`，此后每轮只读 `Runtime#Uptime`。于是
//! `观测启动时刻 ≈ 本轮观测时刻 − Uptime`，与握手值比对即可判「换了一个 JVM」。
//! 这是**推断**而不是直接证据，因此：
//! - 它进 [`JmxAdapter::identity_grade`] 并回报 [`SupportGrade::PartiallySupported`]
//!   （`InstanceStartTimePrecision` 这一行在 §16.4 表里就应该是 PARTIALLY，不是 SUPPORTED）；
//! - 阈值取 5 s，比任何真实时钟粒度宽、比一次 JVM 重启快，依据写在
//!   [`IDENTITY_DRIFT_TOLERANT_MILLIS`]。
//! 想要直读得把 `StartTime` 加进规则表，那会让 `§7` 的统一名与 `metric_rule` 计数
//! 一起动，属于 P8 的范围（入口文档 **D-140** 一并登记）。

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use jpa_collector_core::bridge::BridgeSpec;
use jpa_collector_core::contract::{
    AdapterId, CollectionHandle, CollectionMetadata, CollectionRequest, CollectionResult,
    CollectionScope, Collector, DroppedCounts, PollOutcome, Preflight,
};
use jpa_collector_core::protocol::{BridgeRequest, BridgeResponse};
use jpa_domain::capability::{CapabilityKind, SupportGrade};
use jpa_domain::diagnostic::CancelReason;
use jpa_domain::ids::MetricPointId;
use jpa_domain::metric::MetricPoint;
use jpa_kernel::{
    Duration, JpaError, PartialResult, SourceKind, Timestamp, VersionComponent, VersionInfo,
};

use crate::bridge::{BridgeTransport, FailedObject, JmxBridge};
use crate::metrics::{thread_detail_of, MBeanKey, MetricCatalog};
use crate::normalizer::{stale_reading_verdict, SampleQuality, StaleVerdict, SuccessClock};
use crate::sampling::{
    Jitter, MergePolicy, ReconnectPolicy, SamplingGroup, ScheduledRound, Scheduler, Timeouts,
};
use crate::transport::ProcessTransport;

/// 本适配器的注册身份。
pub const ADAPTER: AdapterId = AdapterId::JMX;

/// 桥主类（`collector-core::bridge` 的测试里同名写死）。
pub const MAIN_CLASS: &str = "com.jpa.bridge.JmxBridge";

/// 身份复核的容差（毫秒）。
///
/// 取 5 s 的理由：`Uptime` 是毫秒精度的**近似**量（`ManagementFactory` 用它自己的
/// 单调时钟起点算），跨握手两次读数的偏差远小于 1 s；而一次 JVM 重启后新实例的
/// 推算启动时刻至少差着整个运行时长。5 s 同时满足「不误报」与「不漏报重启」。
pub const IDENTITY_DRIFT_TOLERANT_MILLIS: i64 = 5_000;

/// 本适配器承诺的能力白名单（`§3.1` 九个 MBean 能支撑的那几行）。
///
/// 不含 `Attach`：JMX 走的是「已经拿到的 connector 地址或已开 jmxremote 的目标」，
/// attach 那一臂是 `collector-attach`（Stage 5）的职责，兄弟 crate 之间不得互见
/// （计划 §Stage 1 依赖表的硬禁边）。
pub const CAPABILITIES: [CapabilityKind; 5] = [
    CapabilityKind::JmxLocalConnector,
    CapabilityKind::GcMBean,
    CapabilityKind::MemoryMBean,
    CapabilityKind::ThreadInspection,
    CapabilityKind::InstanceStartTimePrecision,
];

// ───────────────────────────── 传输层注入 ─────────────────────────────

/// 类型擦除后的传输。
///
/// 为什么不直接把 `Box<dyn BridgeTransport>` 塞进 `JmxBridge<T>`：`bridge.rs` 已经给
/// 闭包做了 blanket impl（`impl<F: FnMut(&BridgeRequest)> BridgeTransport for F`），
/// 再加一条 `impl BridgeTransport for Box<dyn …>` 会与它重叠（一个同时是 `FnMut`
/// 又是 `BridgeTransport` 的 `Box` 两头都能套），而上游的 blanket impl 不可扩展——
/// 只能中间垫一层新类型。这一层同时把 `Send` 带上来（`Collector` 要 `Send + Sync`）。
pub struct DynTransport(pub Box<dyn BridgeTransport + Send>);

impl BridgeTransport for DynTransport {
    fn exchange(&mut self, request: &BridgeRequest) -> Result<BridgeResponse, JpaError> {
        self.0.exchange(request)
    }
}

/// 开一条桥传输。
///
/// 参数只用 `pid` 与两个时限，**不**把整个 `CollectionRequest` 交出去：否则每个工厂
/// 都能看到凭据与预算，而 §15.6 第 3 条要求凭据不进命令行。
pub trait BridgeFactory: Send + Sync {
    /// 为目标启动一条桥（失败必须返回错误，不得返回一个「以后再说」的占位传输）。
    fn open(
        &self,
        pid: u32,
        idle_timeout: std::time::Duration,
        max_runtime: std::time::Duration,
    ) -> Result<Box<dyn BridgeTransport + Send>, JpaError>;
}

/// 用闭包造工厂（测试与 Stage 9 CLI 的假桥臂）。
pub struct FnFactory<F>(pub F);

impl<F> BridgeFactory for FnFactory<F>
where
    F: Fn(u32) -> Result<Box<dyn BridgeTransport + Send>, JpaError> + Send + Sync,
{
    fn open(
        &self,
        pid: u32,
        _idle_timeout: std::time::Duration,
        _max_runtime: std::time::Duration,
    ) -> Result<Box<dyn BridgeTransport + Send>, JpaError> {
        self.0(pid)
    }
}

/// 真进程工厂：定位 java → 组 `BridgeSpec` → `ProcessTransport::spawn`。
///
/// `bridge_classes` 是 `JmxBridge.class` 所在目录或 jar；`installation` 由
/// `collector-core::bridge::select_installation` 产出（**必须**经过 `java -version`
/// 实校，不得信 `/usr/libexec/java_home` 的返回——本机已实测该回退陷阱）。
pub struct ProcessFactory {
    /// 已探明的桥宿主
    pub spec: BridgeSpec,
    /// classpath 条目（目录或 jar；JDK 8 臂还要带 `lib/tools.jar`）
    pub classpath: Vec<std::path::PathBuf>,
    /// 单次请求的等待上限（`§15.6` 第 4 条）
    pub read_timeout: std::time::Duration,
}

impl ProcessFactory {
    /// 组装桥的**程序参数**（进 `main(String[])`，不是 JVM 选项）。
    ///
    /// 这条分界是真踩出来的：`bridge::build_command` 把 `spec.args` 拼在主类**之前**
    /// （那是 `-D` / `-Xmx` 的位置），而 `--pid=` 属于主类自己的参数——把前者当后者
    /// 用，java 直接 `Unrecognized option: --pid=1234` 退场（首次真 JVM 冒烟实测）。
    /// 假桥用例永远走不到这条路，所以它必须是件能单列断言的纯函数。
    ///
    /// 参数用 `--pid=` 形式（`JmxBridge$Options` 的解析口径），不用 `--pid <v>`：
    /// 两段式会让「未知参数即报错」的守卫形同虚设。
    #[must_use]
    pub fn program_args(
        pid: u32,
        idle_timeout: std::time::Duration,
        max_runtime: std::time::Duration,
    ) -> Vec<String> {
        vec![
            format!("--pid={pid}"),
            format!("--idle-ms={}", idle_timeout.as_millis()),
            format!("--max-runtime-ms={}", max_runtime.as_millis()),
        ]
    }
}

impl BridgeFactory for ProcessFactory {
    fn open(
        &self,
        pid: u32,
        idle_timeout: std::time::Duration,
        max_runtime: std::time::Duration,
    ) -> Result<Box<dyn BridgeTransport + Send>, JpaError> {
        let args = Self::program_args(pid, idle_timeout, max_runtime);
        // `spec.args` 一个都不能被这里填（理由见 [`Self::program_args`]）：本工厂
        // 只读 `self.spec`，拼出来的 argv 形如
        // `java [-cp …] [<JVM 选项…>] com.jpa.bridge.JmxBridge --pid=… --idle-ms=… --max-runtime-ms=…`。
        let transport =
            ProcessTransport::spawn(&self.spec, &self.classpath, &args, self.read_timeout)?;
        Ok(Box::new(transport))
    }
}

// ───────────────────────────── 配置 ─────────────────────────────

/// 适配器配置（每一项都在 `collector-jmx` 里已有校验函数，这里不重复判）。
#[derive(Clone)]
pub struct JmxConfig {
    /// 规则目录（建一次反复用，理由见 `metrics` 模块头）
    pub catalog: MetricCatalog,
    /// 去重与分批
    pub merge: MergePolicy,
    /// `§8.4` 四类超时
    pub timeouts: Timeouts,
    /// 重连退避
    pub reconnect: ReconnectPolicy,
    /// 是否把线程详情排进按需面（`§8.1`「按需」，不进默认轮）
    pub thread_detail: bool,
    /// 一次 `read_thread_info` 最多返多少行（`§3.7`「每次请求返回数量」）
    ///
    /// 桥侧启动参数 `--max-threads` 是另一条硬上限（默认 1000），payload 只能在它
    /// **之下**收紧。本 Stage 未开「把更大的上限传给桥」的口（已登记偏差）。
    /// 取 0 是配置错误而不是「无限制」（`§3.7`「线程采集必须限制」）。
    pub max_threads: usize,
    /// 栈深度上限（`§3.7` 五条限制之一；默认 0 = 不取栈）
    ///
    /// 完整调用栈属于 WP-P7-009 的 thread dump 臂，这里只为状态计数附近的
    /// 少量帧留一个开关；上千线程 × 16 帧会直接顶穿单帧上限。
    pub max_stack_depth: usize,
    /// 是否请求**每线程** CPU（`§3.7` 尾句的授权面）
    ///
    /// 默认 `false`：原文是「启用线程 CPU 时间测量不能在没有授权和资源评估的情况下
    /// 自动开启」。本适配器只**读**支持/启用状态位，永不调 `setThreadCpuTimeEnabled`。
    pub thread_cpu_time: bool,
    /// `§13.4` 陈旧值的可展示窗口（毫秒）
    ///
    /// 规范只说「断线期间旧数据可以用于历史展示，但必须标记为 STALE」，**未给
    /// 上限数值**（已登记偏差）。这里的窗口不是「多久才开始标 STALE」——`§13.4`
    /// 要的是失败当下就标——而是「旧值还能续展多久」：取默认采样周期（`§8.1` 最快
    /// 组 10 s）的三倍，既能吞几轮抖动，也不会让一个早已断线的目标长期装作可用。
    pub stale_ttl_millis: i64,
    /// 抖动上限（`§8.1`「默认建议频率」派生的抖动，默认 1 s）
    pub jitter: Jitter,
    /// `§8.2`「用户自定义间隔」的落点：按组覆盖 `§8.1` 的默认值
    ///
    /// 不建这个入口就只能让 [`Scheduler::set_interval`] 停在测试里——那 `§8.2`
    /// 八项中的「动态调整频率」与「用户自定义间隔」就只有名字没有实体。
    pub interval_overrides: Vec<(SamplingGroup, Duration)>,
}

impl Default for JmxConfig {
    fn default() -> Self {
        Self {
            catalog: MetricCatalog::default(),
            merge: MergePolicy::default(),
            timeouts: Timeouts::default(),
            reconnect: ReconnectPolicy::default(),
            thread_detail: false,
            max_threads: DEFAULT_MAX_THREADS,
            max_stack_depth: 0,
            thread_cpu_time: false,
            stale_ttl_millis: DEFAULT_STALE_TTL_MILLIS,
            jitter: Jitter::default(),
            interval_overrides: Vec::new(),
        }
    }
}

/// `§13.4` 陈旧窗口的默认值（见 [`JmxConfig::stale_ttl_millis`]）。
pub const DEFAULT_STALE_TTL_MILLIS: i64 = 30_000;

/// `§3.7`「每次请求返回数量」的默认上限（规范只要求「必须限制」，**未给数值**，已登记偏差）。
///
/// 与 `JmxBridge.java` 的 `--max-threads` 默认值故意取同一个数：两侧不同时，桥会先截
/// 而 Rust 侧的 `truncated` 会读成 false，于是「截了几百个线程」只剩桥的 `partial`
/// 一条披露——而那条在本路径上不进本轮台账（单请求不走 `read_round`）。
pub const DEFAULT_MAX_THREADS: usize = 1_000;

impl JmxConfig {
    /// 校验配置（`§8.4` 单调性 + `§8.3` 单次属性上限非零 + `§8.2` 自定义间隔为正）。
    pub fn validate(&self) -> Result<(), JpaError> {
        self.timeouts.validate()?;
        self.merge.validate()?;
        // 零/负间隔必须在 preflight 就被拒：`Scheduler::set_interval` 也判它，但那只
        // 发生在 `start` 里——一次注定失败的启动已经把一个桥进程拉起来了。
        for (group, interval) in &self.interval_overrides {
            if interval.is_zero() || interval.is_negative() {
                return Err(JpaError::invalid_input(format!(
                    "{} 组的自定义间隔必须为正，收到 {}",
                    group.label(),
                    interval.human()
                )));
            }
        }
        // `§3.7`「线程采集必须限制」：0 不是「无限制」而是「一条都不许采」，
        // 把配置疏漏当成不限制会让一个开关变成一次全量线程枚举。
        if self.max_threads == 0 {
            return Err(JpaError::invalid_input(
                "线程详情上限必须为正：0 不是「无限制」（§3.7「线程采集必须限制」）",
            ));
        }
        // 按需面的规则只在 `with_thread_detail()` 目录里；两个开关分开配就会
        // 「以为开了每线程 CPU」而目录里根本没那两条规则（静默交空表）。
        if self.thread_cpu_time && !self.catalog.includes_thread_detail() {
            return Err(JpaError::invalid_input(
                "thread_cpu_time 需要目录含按需面：请用 MetricCatalog::with_thread_detail()",
            ));
        }
        Ok(())
    }

    /// 本轮会话的调度器：在途上限来自预算并行度，间隔覆盖来自配置。
    ///
    /// 并行度**必须来自 [`jpa_collector_core::budget::OnlineBudget::parallelism`]**
    /// 而不是写死：计划 §Stage 4 的硬条件是「禁止用 `available_parallelism()` 直接
    /// 当 worker 数」，而 `Scheduler::new()` 的在途容量是 1——那会把 `§8.1` 的六个采样组
    /// 退化成「每轮只采一组」（第一轮落码就是这么错的）。
    fn scheduler_for(&self, parallelism: u32) -> Scheduler {
        let capacity = usize::try_from(parallelism).unwrap_or(1).max(1);
        let mut scheduler = Scheduler::with_limits(self.jitter, capacity);
        for (group, interval) in &self.interval_overrides {
            // `validate()` 已拒过非正值；这里再失败就是编程错误，但不能靠
            // `expect` 把一轮采集换成 panic，故直接丢弃该覆盖（回到 `§8.1` 默认值）。
            let _ = scheduler.set_interval(*group, *interval);
        }
        scheduler
    }
}

// ───────────────────────────── 会话 ─────────────────────────────

/// 一个进行中的采集会话。
///
/// `pid` 与 `started_at_ms` 存在这里而不是只存进 `generation`：身份复核要算的是
/// 「本轮推算的启动时刻与握手值差多少毫秒」，把代号压成一个整数就把那个「差多少」
/// 丢掉了——报告里只能写「身份变了」而不能写变了多久，那是可披露性的损失。
struct Session {
    bridge: JmxBridge<DynTransport>,
    handle: CollectionHandle,
    metadata: CollectionMetadata,
    /// 目标 pid（握手回读，非身份）
    pid: u32,
    /// 握手时目标 JVM 的启动时刻（毫秒）
    started_at_ms: i64,
    /// 已累计的点（`stop` 一次性交回）
    points: Vec<MetricPoint>,
    /// 主动丢弃计数（背压/预算触发，不得静默）
    dropped: DroppedCounts,
    /// 桥侧保留的未知字段总数
    unknown_fields: usize,
    /// 失败对象台账（按 ObjectName 归并，最近一条理由留下）
    failures: BTreeMap<String, String>,
    /// 缺口原因台账（`object#单元` → 披露文本，多数就是 `§13.1` 标签）
    gaps: BTreeMap<String, String>,
    /// 每个请求对象的成功时钟与最后一次成功产出的点（`§13.4` 的两半）
    ledgers: BTreeMap<String, ObjectLedger>,
    /// 本轮重发了多少个陈旧点（只描述本轮，不累计）
    stale_served: usize,
    /// 已完成轮次
    rounds: u64,
    /// `CollectionScope::Metrics` 限定出的相关采样组；`None` = 不限定
    ///
    /// 存组而不是存键：到期判定在 `Scheduler::poll`，它接受的粒度就是组。存键就
    /// 得在 `poll` 之后再筛一次，而那些键的轮次已经被消耗（见 `due_keys` 注释）。
    relevant: Option<Vec<SamplingGroup>>,
    /// 是否已有过至少一次成功轮次（一次都没有的结果不能报 Complete）
    produced: bool,
}

/// JMX 实时指标适配器。
pub struct JmxAdapter {
    factory: Arc<dyn BridgeFactory>,
    config: JmxConfig,
    sessions: Mutex<BTreeMap<String, Session>>,
    /// 最近一次成功握手看到的桥版本（进 `CollectionMetadata.bridge_version`）
    bridge_version: Mutex<Option<VersionInfo>>,
}

/// 一个请求对象的成功账（`§13.4` 的判定依据）。
///
/// 按**请求侧 ObjectName** 归键（通配族就是通配串）：`round.failures` 用的就是它，
/// 而快照键是具体实例名——两者不同轴，所以点靠 `mbean` 属性反查回请求名。
#[derive(Debug, Default)]
struct ObjectLedger {
    clock: SuccessClock,
    /// 最后一次**成功**轮该对象产出的点（原时刻保留）
    last_points: Vec<MetricPoint>,
}

/// 一轮的调度结论。
///
/// `denied_requests` 是被背压挡下的**请求数**（不是组数）：§8.2 要的是「丢点并计数」，
/// 而一个组挡下多少请求由 `plan_round` 已知（同一对象的分批也算），拿它而不是拿
/// 「挡了几个组」才能与实际少采了多少条曲线对上。拿不到时宁可算 0，也不算 1。
#[derive(Debug)]
struct RoundPlan {
    keys: Vec<MBeanKey>,
    denied_requests: u64,
    /// 本轮实际放行（即占了在途名额）的组数——一轮收尾必须按这个数归还
    admitted: usize,
    /// 被闸门挡下的组（要落到缺口台账，不能只住在 `denied_requests` 那个总数里）
    denied: Vec<SamplingGroup>,
    /// 本轮是否可以发 `read_thread_info`（按需面**跟着 Threading 组的节奏**走）
    ///
    /// 首版直接把 `Scheduler::on_demand_keys()` 并进 `keys`，于是每次 `poll` 都读一次
    /// 线程面——那比 `§8.1` 给的间隔密，而且绕过了背压与公平序（缺陷 12）。
    thread_detail_due: bool,
}

impl JmxAdapter {
    /// 以注入的传输工厂构造。
    #[must_use]
    pub fn new(factory: Arc<dyn BridgeFactory>, config: JmxConfig) -> Self {
        Self {
            factory,
            config,
            sessions: Mutex::new(BTreeMap::new()),
            bridge_version: Mutex::new(None),
        }
    }

    /// 配置借用（Stage 9 的报告节要按目录反查统一名）。
    #[must_use]
    pub const fn config(&self) -> &JmxConfig {
        &self.config
    }

    /// 当前活跃会话数（门禁的「Bridge 不泄漏」断言读它）。
    #[must_use]
    pub fn active_sessions(&self) -> usize {
        self.lock_sessions().len()
    }

    /// 身份复核的可知程度（见模块头「为什么是推断」）。
    #[must_use]
    pub const fn identity_grade(&self) -> SupportGrade {
        SupportGrade::PartiallySupported
    }

    fn lock_sessions(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Session>> {
        // 持锁方 panic 的唯一路径是桥编排里的断言，会话表本身没被改坏，
        // 因此这里恢复内部数据而不是让第二个线程跟着 panic（那会把一次断言
        // 放大成整个测试二进制不可用）。
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn lock_bridge_version(&self) -> std::sync::MutexGuard<'_, Option<VersionInfo>> {
        self.bridge_version
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// 本轮要读哪些对象：调度器到期组（`§8.1`），并判定本轮能否发线程详情。
    ///
    /// 到期与背压判定全部交给 [`Scheduler::plan`]，本函数不再自己比较时间戳：
    /// 否则 `sampling.rs` 的抖动、公平序与背压就对不上账了。敲闸门的顺序（谁优先）
    /// 是调度器的职责——真 JVM 实测过在这里按 `SamplingGroup::ALL` 顺序循环 `poll`，
    /// 尾部四个组会一个点都采不到（见 [`Scheduler::plan`] 的说明）。
    ///
    /// `relevant` 是范围限定（`None` = 全部）：过滤必须发生在 `poll` **之前**。`poll`
    /// 一旦调用就会占一个在途名额并推一次轮号，先 `poll` 再丢结果会把无关组的采样
    /// 时机白白烧掉（§8.2 的背压账也会多出不曾发生的跳过）。
    fn due_keys(
        bridge: &mut JmxBridge<DynTransport>,
        now: &Timestamp,
        thread_detail: bool,
        relevant: Option<&[SamplingGroup]>,
    ) -> RoundPlan {
        let candidates: Vec<SamplingGroup> = SamplingGroup::ALL
            .into_iter()
            .filter(|group| relevant.is_none_or(|wanted| wanted.contains(group)))
            .collect();
        let scheduled = bridge.scheduler_mut().plan(&candidates, now);
        let ScheduledRound { due, denied } = scheduled;
        let keys = bridge.scheduler().due_keys(&due);
        // 按需面也得落在范围内：范围说了「只要 Heap」，却因一个配置开关把线程指标
        // 一并交回去，等于同一个请求产出两套结论。
        let detail_wanted =
            relevant.is_none_or(|wanted| wanted.contains(&SamplingGroup::of(MBeanKey::Threading)));
        // **不追加键**：按需面用的就是 Threading 组本轮已被放行的那批键，只在它们全部
        // 已在册时才发方法调用。这把 `§8.1` 的「线程详细信息｜按需｜不作为默认高频任务」
        // 与 `§3.7` 的「请求频率」限制落在同一个调度器上，而不是另开一条旁路。
        let detail_keys = Scheduler::on_demand_keys();
        let thread_detail_due =
            thread_detail && detail_wanted && detail_keys.iter().all(|key| keys.contains(key));
        // 「开着却本轮没采」不是需要登记的缺口（本轮本就不该采）：线程面长期为空时，
        // 答案在 Threading 组的间隔里（`§8.1`），而不在本轮台账里。
        // 挡下的组本来要发多少请求，用与本轮完全同一个规划器算（不另建一份估算）。
        let denied_requests = if denied.is_empty() {
            0
        } else {
            let denied_keys = bridge.scheduler().due_keys(&denied);
            u64::try_from(bridge.plan_round(&denied_keys).len()).unwrap_or(u64::MAX)
        };
        RoundPlan {
            keys,
            denied_requests,
            admitted: due.len(),
            denied,
            thread_detail_due,
        }
    }

    /// 把一轮快照归一成点，并把缺口写进台账。
    ///
    /// 缺口台账的键是 `object#attribute`——与桥侧 `absent` 的原因串一起，才能回答
    /// 「这台 JVM 到底有没有这个属性」；只记数量就会退化成「这次少了 3 个」，
    /// 而那在三台不同 JVM 之间是完全不同的结论。
    ///
    /// 不额外返一个「本轮是否有缺口」的 bool：台账本身就是那份事实，再返一个
    /// 汇总位就是第二套真相（且它一旦与台账不一致，没人会发现哪个在驱动报告）。
    fn absorb(session: &mut Session, round: &crate::bridge::Round) -> Vec<MetricPoint> {
        let mut points = Vec::new();
        for snapshot in round.snapshots.values() {
            let object_name = snapshot.object_name.clone();
            let requested = round.requested_of(&object_name);
            let normalized = session.bridge.normalize_snapshot(snapshot, &requested);
            for (key, tag) in normalized.absences {
                // 键已经是 `object#attribute[#slot]`（`AttributeRule::key` 就按这个形状造），
                // 再拼一次 ObjectName 会得到 `obj#obj#attr`——真 JVM 首跑的披露里正是
                // 那个形状，读起来像「两个不同对象出了同一个属性」。
                session.gaps.insert(key, tag.to_string());
            }
            for attribute in normalized.unanswered {
                session.gaps.insert(
                    format!("{object_name}#{attribute}"),
                    "UNANSWERED".to_string(),
                );
            }
            points.extend(normalized.points);
        }
        // 桥自报的部分成功（`§15.5` 第 7 项）必须原样上抛：它说的是「桥少给了几项」，
        // 与属性台账（实现侧自己数的）是两个基数，合并就互相顶了。
        for partial in &round.partials {
            let detail = if partial.reason.is_empty() {
                format!(
                    "collected={} missing={}",
                    partial.collected, partial.missing
                )
            } else {
                format!(
                    "collected={} missing={}: {}",
                    partial.collected, partial.missing, partial.reason
                )
            };
            if partial.collected == 0 {
                // 一个都没取到却标 partial：按完全失败读（`BridgePartial::is_consistent`
                // 的注释），所以进 `failures` 而不是 `gaps`——后者会被读成「只是缺几个属性」。
                session.failures.insert(
                    format!("{}#bridge-partial", partial.object_name),
                    format!("桥自报全缺（不是部分成功）{detail}"),
                );
            } else if partial.missing == 0 {
                // 声明冗余：不谎报缺口，但也不静默——它意味着桥的自报位不可信。
                session.gaps.insert(
                    format!("{}#bridge-partial", partial.object_name),
                    format!("桥自报 partial 却 missing=0，声明与项数不自洽（{detail}）"),
                );
            } else {
                session.gaps.insert(
                    format!("{}#bridge-partial", partial.object_name),
                    format!("桥自报部分成功（{detail}）"),
                );
            }
        }
        points
    }

    /// 采一次线程详情并产点（`§8.1`「线程详细信息｜按需」+ `§3.7` 的五条限制）。
    ///
    /// 三个形状各有必须的理由：
    ///
    /// * **失败只披露不外抛**：线程详情是一条附加曲线，整轮属性点已经到手；外抛会
    ///   让一次 `getThreadInfo` 超时把 Heap/GC 曲线一起抹掉（`§13.3` 的部分成功）。
    /// * **快照就地造**而不是借本轮的 Threading 属性快照：两者观测时刻不同（本请求在
    ///   整轮之后），共用一个 `observed_at` 等于给一次枚举伪造了一个更早的时刻。
    /// * **来源名取桥回读**：`§14.3` 要 provenance 写真实 ObjectName；回读与登记键
    ///   不一致时按来源异常披露，不悄悄改名。
    fn collect_thread_detail(
        session: &mut Session,
        round_no: u64,
        config: &JmxConfig,
    ) -> Vec<MetricPoint> {
        let pattern = MBeanKey::Threading.pattern();
        let raw = match session.bridge.thread_detail(
            &format!("thread-detail-{round_no}"),
            config.max_threads,
            config.max_stack_depth,
            config.thread_cpu_time,
        ) {
            Ok(raw) => raw,
            Err(error) => {
                // 进 `failures` 而不是 `gaps`：那是一个完整结论（本次没采到），
                // 而不是一条「缺了几个」的注脚。
                session.failures.insert(
                    format!("{pattern}#thread-detail"),
                    error.summary().to_string(),
                );
                return Vec::new();
            }
        };
        let detail = thread_detail_of(&raw, config.max_threads);
        let object_name = raw
            .get("object_name")
            .and_then(jpa_collector_core::json::Value::as_str)
            .unwrap_or(pattern);
        if object_name != pattern {
            session.gaps.insert(
                format!("{pattern}#thread-detail"),
                format!("来源异常：桥回的 object_name 是 {object_name}，不是登记的 {pattern}"),
            );
        }
        let snapshot = crate::normalizer::AttributeSnapshot::new(object_name, Timestamp::now());
        // 产出序已经是确定性的（census 走 `BTreeMap`、CPU 行走桥的回读序），
        // 不再 sort：排一次只会让「谁与谁同一时序」这件事多一个隐式口径。
        let (points, absences) = {
            let bridge = &session.bridge;
            let census =
                bridge
                    .catalog()
                    .census_points(bridge.normalizer(), &snapshot, &detail.census);
            let (cpu, absences) =
                bridge
                    .catalog()
                    .thread_cpu_points(bridge.normalizer(), &snapshot, &detail);
            (census.into_iter().chain(cpu).collect::<Vec<_>>(), absences)
        };
        for (key, reason) in absences {
            session.gaps.insert(key, reason);
        }
        if detail.census.truncated {
            // 截断必须同时落在点属性（上面的 `truncated`）与会话台账上：前者让单点可
            // 追溯到「这是一个被裁短的分布」，后者让报告能答「本轮为什么只有 1000 行」。
            let total = detail.thread_count.unwrap_or(0);
            session.gaps.insert(
                format!("{object_name}#thread-detail"),
                format!(
                    "PARTIAL：线程数 {total} 超过 max_threads={}，已截断枚举（§3.7）",
                    config.max_threads
                ),
            );
        }
        if detail.exited_before_dump.unwrap_or(0) > 0 {
            session.gaps.insert(
                format!("{object_name}#exited-before-dump"),
                format!(
                    "PARTIAL：{} 个线程在取详情前已退出（桥自报 exited_before_dump）",
                    detail.exited_before_dump.unwrap_or(0)
                ),
            );
        }
        points
    }

    /// 按对象记成功/失败，并为失败对象产陈旧点（`§13.4` 的正例面）。
    ///
    /// 陈旧点带**原观测时刻**与**新的 `point_id`**：时刻不动是 §13.4 的第一句
    /// 「断线期间不得持续刷新旧值的时间戳」；换身份是因为它是一次新的展示事件，
    /// 与上一次那条记录不是同一个点——否则 `stop` 交回的累计台账会把同一次观测
    /// 数两遍。另带 `last_success_at`：§13.4 第二句除了「必须标 STALE」还要求
    /// 「并显示最后成功采集时间」，那个时间必须落在数据上而不是只进披露。
    ///
    /// 判定走 [`stale_reading_verdict`]：失败且在窗口内 ⇒ 以 STALE 重发；超窗 ⇒
    /// 断线不重发（但仍进披露）；从未成功 ⇒ 没陈旧可谈。
    fn record_object_ledgers(
        session: &mut Session,
        round: &crate::bridge::Round,
        observed: &[MetricPoint],
        now: &Timestamp,
        ttl_millis: i64,
    ) -> Vec<MetricPoint> {
        let mut failed: BTreeMap<String, ()> = BTreeMap::new();
        for failure in &round.failures {
            let _ = failed.insert(failure.object_name.clone(), ());
        }
        // 本轮成功产出的点按请求名归组（一个通配族的多个实例汇成同一条请求）。
        let mut produced: BTreeMap<String, Vec<MetricPoint>> = BTreeMap::new();
        for point in observed {
            if let Some(batch) = point
                .attributes
                .get("mbean")
                .and_then(|name| MBeanKey::classify(name))
                .map(|key| key.pattern().to_string())
            {
                produced.entry(batch).or_default().push(point.clone());
            }
        }
        let mut stale = Vec::new();
        for (batch, points) in produced {
            let ledger = session.ledgers.entry(batch).or_default();
            ledger.clock.note_success(now.clone());
            ledger.last_points = points;
        }
        for batch in failed.keys() {
            let ledger = session.ledgers.entry(batch.clone()).or_default();
            ledger.clock.note_failure();
            // 两个需要披露的分支都问「最后成功于何时」，而「从未成功」那条根本不
            // 该出现在这里——先取时钟，取不到就跳过，就不必在两个分支里各写一次
            // 「为什么这里的 None 可以忽略」。
            let Some(last_success) = ledger.clock.last_success().cloned() else {
                continue;
            };
            let cut_off = match stale_reading_verdict(&ledger.clock, now, ttl_millis) {
                StaleVerdict::NoStaleData => continue,
                StaleVerdict::ReplayStale => false,
                StaleVerdict::CutOff => true,
            };
            if cut_off {
                // 断线也要上抛：不重发不等于不说——只少了曲线而没人知道为什么，
                // 与「这台 JVM 本来就没这个属性」在报告里长得一模一样。
                session.gaps.insert(
                    format!("{batch}#stale"),
                    format!("断线（最后成功于 {last_success}，超过 {ttl_millis} ms 可展示窗口）：本轮起不再重发旧值"),
                );
                continue;
            }
            for point in &ledger.last_points {
                let mut replay = point.clone();
                replay.point_id = MetricPointId::new();
                // 证据质量从「读过」降到「推断」：这正是 `SampleQuality::Stale` 在
                // `observed_quality()` 里的投影，不另建一套分级。
                replay.quality = SampleQuality::Stale.observed_quality();
                replay.attributes.insert(
                    "sample_quality".to_string(),
                    SampleQuality::Stale.label().to_string(),
                );
                replay
                    .attributes
                    .insert("last_success_at".to_string(), last_success.to_string());
                stale.push(replay);
            }
            session.gaps.insert(
                format!("{batch}#stale"),
                format!("STALE（最后成功于 {last_success}）"),
            );
        }
        stale
    }

    /// 本轮读到的 `Runtime#Uptime`（毫秒）；读不到返回 `None`。
    fn uptime_millis(round: &crate::bridge::Round) -> Option<i64> {
        round
            .snapshots
            .get("java.lang:type=Runtime")?
            .readings
            .get("Uptime")?
            .value()?
            .as_i64()
    }

    /// 用一次会话的数据组装结果。
    fn result_of(
        session: &Session,
        points: Vec<MetricPoint>,
        metadata: CollectionMetadata,
    ) -> CollectionResult {
        let mut result = CollectionResult::empty(metadata);
        result.points = points;
        result.dropped = session.dropped;
        // 一次都没成功的会话不能报 Complete；但也不能报「部分成功」——
        // 没有一份可用产物的「部分」会被读成“还有点可查”。
        let mut reasons: Vec<String> = session
            .failures
            .iter()
            .map(|(name, reason)| format!("{name}: {reason}"))
            .chain(
                session
                    .gaps
                    .iter()
                    .map(|(name, tag)| format!("{name}: {tag}")),
            )
            .collect();
        if session.dropped.any() {
            reasons.push(format!(
                "主动丢弃：点 {} / 事件 {} / 帧 {}（背压或预算触发）",
                session.dropped.points, session.dropped.events, session.dropped.frames
            ));
        }
        if session.stale_served > 0 {
            reasons.push(format!(
                "本轮 {} 个点是陈旧重发（时刻未刷新，带 sample_quality=STALE）",
                session.stale_served
            ));
        }
        // 不无条件补一句「存在未取到值的单元」当兜底：`reasons` 只在 `partial` 分支被读，
        // 正常情况下台账里已经至少有一条具体理由，每次都推一句无对象的兜底只会把
        // 那条真实理由混进噪声。下面那一行不是这种无条件的兜底：它只在「总账说丢了
        // 东西、明细里却指不出是哪一类」时成立，而那正是一次真实错配（丢弃没披露）。
        let mut failed_units: Vec<String> = session
            .failures
            .keys()
            .chain(session.gaps.keys())
            .cloned()
            .collect();
        // 兜底：总账非零却没有任何一条明细能对上它，说明有一类丢弃没被登记到具体
        // 对象上（新增丢弃路径最容易漏的正是这一步）。这时宁可多一个单元名，也不能
        // 让一臂有主动丢点的数据读成 `Complete`——只看完整度的报告会把它当全量。
        if session.dropped.any()
            && !failed_units
                .iter()
                .any(|unit| unit.ends_with("#backpressure"))
        {
            failed_units.push("session#dropped".to_owned());
        }
        result.completeness = if failed_units.is_empty() && !session.produced {
            // 一轮都没成功：那是「空结果」而不是「完整结果」。
            PartialResult::empty("本轮会话没有产生任何成功轮次")
        } else if failed_units.is_empty() {
            PartialResult::complete()
        } else {
            PartialResult::partial(failed_units, None, reasons)
        };
        result
    }
}

impl Collector for JmxAdapter {
    fn adapter(&self) -> AdapterId {
        ADAPTER
    }

    fn capabilities(&self) -> Vec<CapabilityKind> {
        CAPABILITIES.to_vec()
    }

    fn support(&self, kind: CapabilityKind) -> SupportGrade {
        if !CAPABILITIES.contains(&kind) {
            // 不在白名单里 ≠ 不支持：那是「本适配器没探过这一行」。
            return SupportGrade::NotDetected;
        }
        if kind == CapabilityKind::InstanceStartTimePrecision {
            return self.identity_grade();
        }
        // 有证据才算 Supported：成功握手留下的桥版本就是那条例外证据。
        if self.lock_bridge_version().is_some() {
            SupportGrade::Supported
        } else {
            SupportGrade::NotDetected
        }
    }

    fn preflight(&self, request: &CollectionRequest) -> Result<Preflight, JpaError> {
        // 零副作用是硬要求：这一步不起桥、不碰目标。
        if request.adapter != ADAPTER {
            return Err(JpaError::invalid_input(format!(
                "请求指向适配器 {}，本适配器是 {ADAPTER}",
                request.adapter
            )));
        }
        if !request.preflight_ok() {
            return Ok(Preflight::Unavailable(
                SupportGrade::NotDetected,
                format!(
                    "目标身份未过二次校验（grade={:?}）：JMX 只能采一台身份已确认的 JVM",
                    request.target.identity_grade()
                ),
            ));
        }
        if let Err(error) = self.config.validate() {
            return Ok(Preflight::Unavailable(
                SupportGrade::Unsupported,
                format!("适配器配置不合法：{error}"),
            ));
        }
        // 每目标频率上限（`§8.2` 第 3 条落在预算上，不落在调用方自觉上）。
        if let Some(policy) = &request.sampling {
            if !request.budget.sampling_within_ceiling(policy) {
                return Ok(Preflight::OverBudget {
                    limit: "sampling_millihertz".to_owned(),
                    requested: policy.requested_millihertz(),
                    available: request.budget.max_sampling_millihertz,
                });
            }
        }
        match &request.scope {
            CollectionScope::Artifact(kind) => Ok(Preflight::Unavailable(
                SupportGrade::Unsupported,
                format!("JMX 适配器不产 {kind:?} 类产物（计划 §Stage 4 只交实时指标）"),
            )),
            CollectionScope::Metrics(_) => {
                let check = request.budget.admit_session(None)?;
                match check.refusal() {
                    // 预算拒绝要给数字，也不能只给数字。`Preflight::OverBudget` 没有
                    // 自由文本槽位，而 `BudgetCheck::detail` 的四个数字之外还写着
                    // 「命中 §8.4 哪一步」——丢掉它就只剩「磁盘不够」四个字。故把
                    // 原文并进 `limit`：CLI 与报告打的是同一个串，不留第二套理由。
                    Some(reason) => Ok(Preflight::OverBudget {
                        limit: format!("session_budget: {reason}"),
                        requested: request.budget.session_disk_bytes,
                        available: check.granted_quota.disk_bytes,
                    }),
                    None => Ok(Preflight::Proceed),
                }
            }
        }
    }

    fn start(&self, request: &CollectionRequest) -> Result<CollectionHandle, JpaError> {
        // `preflight` 的结论不在这里重算，但**门槛**必须再过一遍：跳过 preflight
        // 直接 start 是最常见的误用，而它的后果是采错一台 JVM。
        if !request.preflight_ok() {
            return Err(JpaError::permission_denied(
                "未过身份二次校验的目标不得启动采集（JPA-03-004 §5.5）",
            ));
        }
        // 幂等：同 request_id 再提交必须回同一个会话，不得起第二个桥。
        if let Some(existing) = self.lock_sessions().get(&request.request_id) {
            return Ok(existing.handle.clone());
        }
        let transport = self.factory.open(
            request.target.pid,
            std::time::Duration::from_secs(60),
            std::time::Duration::from_secs(600),
        )?;
        let normalizer = crate::normalizer::Normalizer::new(
            request
                .target
                .identity
                .as_ref()
                .map(|identity| identity.to_string())
                .unwrap_or_default(),
            None,
        );
        let mut bridge = JmxBridge::new(
            DynTransport(transport),
            self.config.catalog.clone(),
            normalizer,
            self.config.merge,
            self.config.timeouts,
            self.config.reconnect,
            self.config.scheduler_for(request.budget.parallelism),
        );
        bridge.validate()?;
        let now = Timestamp::now();
        let info = bridge.handshake(now.clone())?;
        // 握手回读的 pid 与请求里的 pid 不符 ⇒ 目标被换过（PID 复用），不启动。
        if info.target_pid != request.target.pid {
            return Err(JpaError::permission_denied(format!(
                "桥回读的目标 PID {} 与请求的 {} 不符：PID 已被复用，不采",
                info.target_pid, request.target.pid
            )));
        }
        let mut metadata = CollectionMetadata::new(ADAPTER, SourceKind::Jmx, "jmx");
        // 范围限定先折算成采样组（空表 = 不限定，与 CLI 不写 `--metric` 同口径）。
        let uncovered: Vec<String> = match &request.scope {
            CollectionScope::Metrics(types) if !types.is_empty() => types
                .iter()
                .copied()
                .filter(|kind| !self.config.catalog.covers_semantic(*kind))
                .map(|kind| format!("{kind:?}"))
                .collect(),
            _ => Vec::new(),
        };
        let relevant = match &request.scope {
            CollectionScope::Metrics(types) if !types.is_empty() => {
                Some(self.config.catalog.groups_for_semantic(types))
            }
            _ => None,
        };
        metadata.bridge_protocol_version = Some(info.protocol_version.clone());
        metadata.bridge_version = Some(VersionInfo::new(
            VersionComponent::Producer,
            info.bridge_version.clone(),
        ));
        metadata.environment.jvm_version = Some(info.target_jvm_version.clone());
        *self.lock_bridge_version() = metadata.bridge_version.clone();
        let handle = CollectionHandle {
            session_id: request.session_id,
            request_id: request.request_id.clone(),
            adapter: ADAPTER,
            generation: generation_of(info.target_pid, info.target_started_at_ms),
        };
        let mut session = Session {
            bridge,
            handle: handle.clone(),
            metadata,
            pid: info.target_pid,
            started_at_ms: info.target_started_at_ms,
            points: Vec::new(),
            dropped: DroppedCounts::default(),
            unknown_fields: 0,
            failures: BTreeMap::new(),
            gaps: BTreeMap::new(),
            ledgers: BTreeMap::new(),
            stale_served: 0,
            rounds: 0,
            relevant,
            produced: false,
        };
        // 本目录根本没有该语义类型的规则 ⇒ 不静默交空表。这一条不是采集中失败，
        // 而是「请求本身采不到」，但只有 `Partial` 能把它带到报告里（`start` 的
        // 返回型是一个句柄，没有理由栏）。
        for kind in uncovered {
            session.failures.insert(
                format!("scope:{kind}"),
                "目录里没有该语义类型的 MBean 规则：本适配器采不到".to_owned(),
            );
        }
        self.lock_sessions()
            .insert(handle.request_id.clone(), session);
        Ok(handle)
    }

    fn poll(&self, handle: &CollectionHandle) -> Result<PollOutcome, JpaError> {
        // 锁粒度：整轮持有。桥传输是同步阻塞的，一轮本就串行；把锁拆细只会让
        // 两个线程同时往一条 stdin 写请求——那产的是交错帧，比排队难查。
        let mut sessions = self.lock_sessions();
        let Some(session) = sessions.get_mut(&handle.request_id) else {
            return Ok(PollOutcome::Pending);
        };
        if handle.generation != session.handle.generation {
            return Ok(PollOutcome::IdentityChanged {
                expected: session.handle.generation,
                observed: handle.generation,
            });
        }
        let now = Timestamp::now();
        let thread_detail = self.config.thread_detail;
        // 克隆一份组名单而不是 `session.relevant.as_deref()`：后者会与下面
        // `&mut session.bridge` 的可变借用冲突（同一结构体的两个字段）。
        let relevant = session.relevant.clone();
        let plan = Self::due_keys(
            &mut session.bridge,
            &now,
            thread_detail,
            relevant.as_deref(),
        );
        // 背压挡下的请求也必须进丢弃账，否则 §8.2 的「丢点并计数」就空了：
        // 挡下的组本轮**没发生**，下次仍会重试，但调用方从产物里只看得到
        // 「曲线比预期的稀」而看不出是背压还是 JVM 本来就没这个属性。
        // 记账放在「本轮无键」提前返回**之前**：一旦先返 Pending，这一笔丢弃就
        // 同时从会话台账和 thread-local 总账里消失了。
        if plan.denied_requests > 0 {
            session.dropped.points = session.dropped.points.saturating_add(plan.denied_requests);
            jpa_collector_core::budget::record_drops(
                jpa_collector_core::budget::DropKind::Point,
                plan.denied_requests,
            );
        }
        // 被挡的组还要逐个落到缺口台账：只有一个总数，报告就答不出「哪条曲线为什么
        // 稀」。真 JVM 冒烟实测到过相反的形状——`dropped.points=64` 而披露理由 0 条，
        // 因为丢弃只进了总账，而完整度只看台账（于是那一臂还被读成 complete）。
        let capacity = session.bridge.scheduler().capacity();
        for group in &plan.denied {
            session.gaps.insert(
                format!("group:{}#backpressure", group.label()),
                format!(
                    "本轮被背压挡下（在途上限 {capacity}，来自并发预算）：该组本轮无新点；本会话累计主动丢弃 {} 条请求（全部组合计）",
                    session.dropped.points
                ),
            );
        }
        if plan.keys.is_empty() {
            // 一个键都没排上也要归还：名额已经在 `plan` 里按组占了。
            session.bridge.scheduler_mut().release_round(plan.admitted);
            return Ok(PollOutcome::Pending);
        }
        session.rounds = session.rounds.saturating_add(1);
        let read = session
            .bridge
            .read_round(&plan.keys, session.rounds, now.clone());
        // 占用按组（`Scheduler::plan`），归还也就按组，并且**报错路径照还**：把它留在
        // `read_round` 的请求批循环里就是「归还多于占用」（一个组展开成多批），
        // `§8.2` 的并发上限会长期读成 0。
        session.bridge.scheduler_mut().release_round(plan.admitted);
        let round = read?;

        // 身份复核（`JPA-05-001 §7.6` 第 4 条）：本轮观测时刻 − Uptime ≈ 启动时刻。
        if let (Some(uptime), Some(observed_ms)) =
            (Self::uptime_millis(&round), round.observed_at.unix_millis())
        {
            let inferred = observed_ms.saturating_sub(uptime);
            let drift = inferred - session.started_at_ms;
            if drift.abs() > IDENTITY_DRIFT_TOLERANT_MILLIS {
                return Ok(PollOutcome::IdentityChanged {
                    expected: session.handle.generation,
                    observed: generation_of(session.pid, inferred),
                });
            }
        }

        let observed = Self::absorb(session, &round);
        // 按需面（`§8.1`「线程详细信息｜按需」）：状态计数与每线程 CPU 的唯一来源。
        // 它在 `absorb` **之后**、并且失败不外抛：一个 `read_thread_info` 超时会把已经
        // 拿到手的整轮属性点一起抹掉，而那一轮与线程详情是两个独立结论。
        let detail = if plan.thread_detail_due {
            Self::collect_thread_detail(session, session.rounds, &self.config)
        } else {
            Vec::new()
        };
        let observed: Vec<MetricPoint> = observed.into_iter().chain(detail).collect();
        // `§13.4`：本轮没读到的对象要按成功账判定「旧值还能不能展」，而不是让曲线
        // 直接断掉或默默拿旧值充当新值。
        let stale = Self::record_object_ledgers(
            session,
            &round,
            &observed,
            &now,
            self.config.stale_ttl_millis,
        );
        session.unknown_fields = session.unknown_fields.saturating_add(round.unknown_fields);
        for FailedObject {
            object_name,
            reason,
        } in &round.failures
        {
            session.failures.insert(object_name.clone(), reason.clone());
        }
        if !observed.is_empty() {
            session.produced = true;
        }
        if round.timeouts.is_empty() {
            session.bridge.note_success(now.clone())?;
        } else {
            session.bridge.note_degraded(now.clone())?;
            // 超时掉的请求等于这一轮这些对象没采到 ⇒ 进丢弃计数而不是静默。
            session.dropped.points = session
                .dropped
                .points
                .saturating_add(u64::try_from(round.timeouts.len()).unwrap_or(u64::MAX));
            jpa_collector_core::budget::record_drops(
                // `DropKind::Point` 的注释就是「采集慢于周期时的背压丢点」——超时掉的
                // 对象正是这一类；`Event`/`Frame` 是桥侧事件速率与解码护栏的账，
                // 挤进同一格会把三类丢弃的区分度洗掉。
                jpa_collector_core::budget::DropKind::Point,
                u64::try_from(round.timeouts.len()).unwrap_or(u64::MAX),
            );
        }
        let metadata = session.metadata.clone();
        // 累计的点与交回本轮的点是两份账：`stop` 交累计值、`poll` 交增量。
        // 先 extend 再按值交出本轮部分，否则第二次 poll 会把第一批点再交一遍，
        // 聚合端就会重复计数（那比漏计更难发现）。
        //
        // 累计台账**只收本轮实际读到的点**：陈旧重发是同一次历史观测的再一次展示，
        // 收进去就会与它自己那条并存，聚合与降采样层会把一个观测数两遍。
        session.points.extend(observed.iter().cloned());
        session.stale_served = stale.len();
        let mut batch_points = observed;
        batch_points.extend(stale);
        let batch = Self::result_of(session, batch_points, metadata);
        Ok(PollOutcome::Ready(Box::new(batch)))
    }

    fn cancel(&self, handle: &CollectionHandle, reason: CancelReason) -> Result<(), JpaError> {
        let mut sessions = self.lock_sessions();
        // 取消幂等：不在册（已停止、或这是第二次取消）不是错误，且**不得**再产一份产物。
        let Some(mut session) = sessions.remove(&handle.request_id) else {
            return Ok(());
        };
        // 取消与停止的分界在这里落定：**不交回产物**。已累积的点随会话一起丢弃——
        // 否则同一次采集会既在取消路径上被丢掉、又在某个缓冲区里被后续读到两份
        // （`JPA-05-001 §7.5` 幂等的另一半）。桥进程由 `Session` 离开作用域时的
        // `Drop` 收掉，不等它自己的 `--idle-ms`。
        let outcome = session.bridge.cancel(Timestamp::now());
        drop(session);
        match outcome {
            // `reason` 不进结果（取消没有结果），但必须进错误：一次预算截断与一次
            // 用户点击的取消不能在日志里长得一模一样（§7.6 六径的区分度是硬要求）。
            Ok(()) => Ok(()),
            Err(error) => Err(error.with_diagnostic("cancel_reason", reason.label())),
        }
    }

    fn stop(&self, handle: &CollectionHandle) -> Result<CollectionResult, JpaError> {
        let mut sessions = self.lock_sessions();
        let Some(mut session) = sessions.remove(&handle.request_id) else {
            return Err(JpaError::invalid_input(format!(
                "会话 {} 不在册：已停止或从未启动",
                handle.request_id
            )));
        };
        let now = Timestamp::now();
        // 先取结果再关桥：`close` 会走完 Drop，之后 transport 已不可用。
        let points = std::mem::take(&mut session.points);
        // `stale_served` 只描述「本轮」的重发量，而 `stop` 交的是累计台账（不含
        // 陈旧重发）。不归零就会在最终结果里留下一句「本轮 N 个点是陈旧重发」，
        // 而那个 N 来自最后一次 `poll`，与眼前这份累计产物不同轴。
        session.stale_served = 0;
        let mut metadata = session.metadata.clone();
        let mut result = Self::result_of(&session, points, metadata.clone());
        let outcome = session
            .bridge
            .close(handle.request_id.as_str(), now.clone());
        metadata.finished_at = Some(now);
        result.metadata = metadata;
        // 停止帧发不出去**不能把已采到的点一起丢掉**：`Result` 只有一个通道，而
        // 走 `Err` 那条等于让调用方什么也拿不到——比「桥没礼貌地退出」严重得多，
        // 何况进程已由 `Drop` 兜住。故把错误降级成结果里的一条部分完成理由。
        if let Err(error) = outcome {
            result.completeness.merge(PartialResult::partial(
                vec!["bridge:shutdown".to_owned()],
                None,
                vec![format!("停止帧未确认：{}", error.summary())],
            ));
        }
        Ok(result)
    }
}

/// 会话身份代号（`pid` + 握手回读的目标启动时刻）。
///
/// 只用 pid 会让 PID 复用被读成「同一台 JVM」，而 §7.6 第 4 条要的正是抓住它。
#[must_use]
pub fn generation_of(pid: u32, started_at_ms: i64) -> u64 {
    let mixed = i64::from(pid).wrapping_mul(1_000_003) ^ started_at_ms.wrapping_add(0x5af0_3400);
    // 本 workspace 的 MSRV 是 1.85，`i64::cast_unsigned` 要 1.87。代号是哈希型
    // 标识而不是数值，符号位不参与比较，故取绝对值降到无符号域。
    mixed.unsigned_abs()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bridge::operation;
    use jpa_collector_core::budget::OnlineBudget;
    use jpa_collector_core::contract::CollectionTarget;
    use jpa_collector_core::json::json;
    use jpa_collector_core::protocol::{self, BridgeResponse};
    use jpa_domain::metric::MetricSemanticType;
    use jpa_kernel::JvmInstanceId;
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex;

    /// 握手回读的固定身份（与 [`target()`] 的 PID 一致，`start` 才不会被 PID 复用挡下）。
    const TARGET_PID: u32 = 4242;
    const STARTED_AT_MS: i64 = 1_700_000_000_000;

    fn info_payload() -> jpa_collector_core::json::Value {
        json!({
            "bridge_major": 21,
            "bridge_version": env!("CARGO_PKG_VERSION"),
            "protocol_version": protocol::PROTOCOL_VERSION,
            "target_jvm_version": "21.0.13+11",
            "target_pid": TARGET_PID,
            "target_started_at_ms": STARTED_AT_MS
        })
    }

    /// 一个 `Runtime` 快照：`Uptime` 决定身份复核能不能过。
    fn runtime_payload(uptime_ms: i64) -> jpa_collector_core::json::Value {
        json!({
            "object_name": "java.lang:type=Runtime",
            "attributes": {
                "Uptime": {"state": "value", "value": uptime_ms},
                "Name": {"state": "value", "value": "4242@host"},
                "VmVersion": {"state": "value", "value": "21.0.13+11"}
            }
        })
    }

    /// 一个 `Memory` 快照（够产 Heap 族的点即可，形状逐字照 `§15.5`）。
    fn memory_payload() -> jpa_collector_core::json::Value {
        json!({
            "object_name": "java.lang:type=Memory",
            "attributes": {
                "HeapMemoryUsage": {
                    "state": "value",
                    "value": {"init": 1_024, "used": 2_048, "committed": 4_096, "max": 8_192}
                },
                "NonHeapMemoryUsage": {
                    "state": "value",
                    "value": {"init": 0, "used": 512, "committed": 1_024, "max": -1}
                },
                "ObjectPendingFinalizationCount": {"state": "value", "value": 0}
            }
        })
    }

    fn target() -> CollectionTarget {
        CollectionTarget::verified(TARGET_PID, JvmInstanceId::new())
    }

    fn metrics_request() -> CollectionRequest {
        CollectionRequest::new(
            "req-1",
            ADAPTER,
            target(),
            CollectionScope::Metrics(Vec::new()),
            OnlineBudget::default(),
        )
        .expect("非空 request_id")
    }

    /// 假桥的一档应答：`None` = 没有录制（transport 直接报错），`Err` = 桥回了**失败帧**。
    ///
    /// 两档必须分开：`Err(JpaError)` 是「桥进程没了」，失败帧是「桥答了，但这一项
    /// 采不到」。按需面的「线程详情失败不得抹掉整轮属性点」只能走后者测得到。
    type ScriptResult = Result<jpa_collector_core::json::Value, (&'static str, &'static str)>;

    /// 按 `operation` 分派的假桥：它模拟的是**桥的应答形状**，不是桥的进程。
    ///
    /// 与 `bridge.rs` 的 `scripted` 不同，这里必须能应答一整轮的多条请求，
    /// 且 `request_id` 要回显——`JmxBridge::gate` 第一步就校验回显。
    fn scripted_bridge<F>(opens: Arc<AtomicUsize>, responder: F) -> Arc<dyn BridgeFactory>
    where
        F: Fn(&BridgeRequest) -> Option<ScriptResult> + Send + Sync + 'static,
    {
        // `responder` 包一层 `Arc`：直接 move 进内层闭包会让外层只实现 `FnOnce`，
        // 于是「一个工厂开两条桥」在类型上就装不出来——而幂等重放的用例正需要
        // 工厂可被反复调用（哪怕它第二次不该真的再开）。
        let responder = Arc::new(responder);
        Arc::new(FnFactory(move |_pid: u32| {
            opens.fetch_add(1, Ordering::SeqCst);
            let responder = Arc::clone(&responder);
            Ok(Box::new(
                move |request: &BridgeRequest| -> Result<BridgeResponse, JpaError> {
                    let result = responder(request).ok_or_else(|| {
                        JpaError::internal_failure(format!("假桥没有 {} 的录制", request.operation))
                    })?;
                    Ok(match result {
                        Ok(value) => protocol::ok_response(request, value),
                        Err((code, message)) => protocol::error_response(request, code, message),
                    })
                },
            ) as Box<dyn BridgeTransport + Send>)
        }))
    }

    /// 只录成功帧的简写（绝大多数用例走这条，不必多写一层 `Ok`）。
    fn scripted_factory(
        opens: Arc<AtomicUsize>,
        responder: impl Fn(&BridgeRequest) -> Option<jpa_collector_core::json::Value>
            + Send
            + Sync
            + 'static,
    ) -> Arc<dyn BridgeFactory> {
        scripted_bridge(opens, move |request| responder(request).map(Ok))
    }

    /// 录制：握手给 info、`Runtime` 给 uptime、其余对象给空 attributes（缺口照常披露）。
    fn well_behaved() -> (Arc<AtomicUsize>, Arc<dyn BridgeFactory>) {
        let opens = Arc::new(AtomicUsize::new(0));
        let factory = scripted_factory(Arc::clone(&opens), |request| {
            match request.operation.as_str() {
                operation::GET_INFO => Some(info_payload()),
                operation::READ_ATTRIBUTES => {
                    let name = request
                        .payload
                        .get("object_name")
                        .and_then(jpa_collector_core::json::Value::as_str)
                        .unwrap_or_default();
                    if name == "java.lang:type=Runtime" {
                        // uptime 与握手值自洽：now − uptime ≈ started_at，取整秒余量足够宽。
                        let uptime = Timestamp::now()
                            .unix_millis()
                            .unwrap_or(0)
                            .saturating_sub(STARTED_AT_MS);
                        Some(runtime_payload(uptime.max(1)))
                    } else if name == "java.lang:type=Memory" {
                        Some(memory_payload())
                    } else {
                        Some(json!({"object_name": name, "attributes": {}}))
                    }
                }
                operation::SHUTDOWN => Some(json!({"closed": true})),
                _ => None,
            }
        });
        (opens, factory)
    }

    fn adapter() -> (Arc<AtomicUsize>, JmxAdapter) {
        let (opens, factory) = well_behaved();
        (opens, JmxAdapter::new(factory, JmxConfig::default()))
    }

    /// 一个会记下「桥实际被请求过哪些 ObjectName」的假桥。
    ///
    /// 范围限定只能从这个面断言：它在内部体现为「少发了几条请求」，而从外部
    /// 看一个少发的请求与一个失败的请求都只会表现为「没有点」——前者必须能被
    /// 区别开，否则「没采」与「采不到」在报告里同形。
    fn recording(seen: Arc<Mutex<BTreeSet<String>>>) -> (Arc<AtomicUsize>, Arc<dyn BridgeFactory>) {
        let opens = Arc::new(AtomicUsize::new(0));
        let factory = scripted_factory(Arc::clone(&opens), move |request| {
            match request.operation.as_str() {
                operation::GET_INFO => Some(info_payload()),
                operation::READ_ATTRIBUTES => {
                    let name = request
                        .payload
                        .get("object_name")
                        .and_then(jpa_collector_core::json::Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    seen.lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .insert(name.clone());
                    if name == "java.lang:type=Memory" {
                        Some(memory_payload())
                    } else {
                        Some(json!({"object_name": name, "attributes": {}}))
                    }
                }
                operation::SHUTDOWN => Some(json!({"closed": true})),
                _ => None,
            }
        });
        (opens, factory)
    }

    /// 指标范围必须真的限定到请求面（并且是在 `poll` 之前，而不是采完再筛）。
    #[test]
    fn a_metric_scope_reaches_only_the_groups_that_can_answer_it() {
        let seen = Arc::new(Mutex::new(BTreeSet::new()));
        let (_opens, factory) = recording(Arc::clone(&seen));
        // 故意开着按需面：它不得越范围把线程指标夹带进来。
        let config = JmxConfig {
            thread_detail: true,
            ..JmxConfig::default()
        };
        let adapter = JmxAdapter::new(factory, config);
        let mut request = metrics_request();
        request.scope = CollectionScope::Metrics(vec![MetricSemanticType::HeapUsage]);
        let handle = adapter.start(&request).expect("握手成功");
        for _ in 0..SamplingGroup::ALL.len() {
            if matches!(adapter.poll(&handle).expect("可读"), PollOutcome::Pending) {
                break;
            }
        }
        let stopped = adapter.stop(&handle).expect("停止交结果");
        let asked = seen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        assert!(
            asked.contains("java.lang:type=Memory"),
            "Heap 范围却没读 Memory：{asked:?}"
        );
        assert!(
            !stopped.points.is_empty(),
            "读了 Memory 却没产点：归一化链在 adapter 里断了"
        );
        // 与 Heap 无关的 MBean 一个都不许被请求（thread_detail 开着也不许漏进线程面）。
        for forbidden in [
            MBeanKey::Runtime,
            MBeanKey::OperatingSystem,
            MBeanKey::Threading,
            MBeanKey::ClassLoading,
            MBeanKey::Compilation,
            MBeanKey::GarbageCollector,
            MBeanKey::BufferPool,
        ] {
            assert!(
                !asked.contains(forbidden.pattern()),
                "范围只给了 HeapUsage，却请求了 {}：过滤没生效或发生在采之后",
                forbidden.pattern()
            );
        }
        // 并且无关组也没被当作背压丢弃：它们本轮根本没进入调度器。
        assert_eq!(
            stopped.dropped.points, 0,
            "只限定了一个组却记了丢弃 ⇒ 过滤发生在 poll 之后，无关组的轮次被白白烧掉了"
        );
    }

    /// 目录采不到的语义类型必须披露，而不是静默交一张空表。
    #[test]
    fn a_scope_nothing_can_answer_is_disclosed_not_silently_empty() {
        let (_opens, adapter) = adapter();
        let mut request = metrics_request();
        // `RequestRate` 是应类指标，不属 JMX 九器 MBean 的范围（§3.1）。
        request.scope = CollectionScope::Metrics(vec![MetricSemanticType::RequestRate]);
        let handle = adapter.start(&request).expect("握手本身可以成功");
        assert!(
            matches!(adapter.poll(&handle).expect("可读"), PollOutcome::Pending),
            "无可用组时不得凭空造一轮"
        );
        let stopped = adapter.stop(&handle).expect("停止交结果");
        assert!(stopped.points.is_empty());
        assert!(
            stopped
                .completeness
                .failed_units
                .iter()
                .any(|unit| unit == "scope:RequestRate"),
            "采不到的范围必须点名到 failed_units：{:?}",
            stopped.completeness
        );
    }

    #[test]
    fn preflight_proceeds_for_a_verified_metrics_target_and_touches_nothing() {
        let (opens, adapter) = adapter();
        let request = metrics_request();
        assert_eq!(
            adapter.preflight(&request).expect("无副作用"),
            Preflight::Proceed
        );
        // 零副作用是可断言的事实，不只是注释里的承诺。
        assert_eq!(opens.load(Ordering::SeqCst), 0, "preflight 不得起桥");
        assert_eq!(adapter.active_sessions(), 0);
    }

    #[test]
    fn preflight_refuses_an_unverified_target() {
        let (opens, adapter) = adapter();
        let mut request = metrics_request();
        request.target = CollectionTarget::unverified(TARGET_PID);
        let preflight = adapter.preflight(&request).expect("判定本身不失败");
        assert!(
            matches!(
                preflight,
                Preflight::Unavailable(SupportGrade::NotDetected, _)
            ),
            "未过二次校验要落 NotDetected 而不是 Unsupported：{preflight:?}"
        );
        assert_eq!(opens.load(Ordering::SeqCst), 0);
        // `start` 同一道门：跳过 preflight 直接 start 也必须被挡。
        let error = adapter.start(&request).expect_err("未校验目标不得启动");
        assert!(error.to_string().contains("身份"), "原因串要点门：{error}");
        assert_eq!(opens.load(Ordering::SeqCst), 0, "挡下时不得已经起了桥");
    }

    /// 预算拒绝必须带原文理由，而不是只带三个数字（模块头的承诺）。
    #[test]
    fn budget_refusal_keeps_the_reason() {
        let (_opens, adapter) = adapter();
        let mut request = metrics_request();
        request.budget.session_disk_bytes = u64::MAX / 2;
        let preflight = adapter.preflight(&request).expect("判定本身不失败");
        let Preflight::OverBudget { limit, .. } = preflight else {
            panic!("超配额会话必须判 OverBudget，实际 {preflight:?}");
        };
        assert!(
            limit.starts_with("session_budget: ") && limit.len() > "session_budget: ".len(),
            "`BudgetCheck::detail` 的原文必须并进 limit，实际 {limit:?}"
        );
    }

    #[test]
    fn starting_the_same_request_twice_opens_exactly_one_bridge() {
        let (opens, adapter) = adapter();
        let request = metrics_request();
        let first = adapter.start(&request).expect("握手成功");
        let second = adapter.start(&request).expect("重放不得报错");
        assert_eq!(first, second, "同 request_id 必须回同一个句柄");
        assert_eq!(opens.load(Ordering::SeqCst), 1, "重放不得起第二个桥");
        assert_eq!(adapter.active_sessions(), 1, "重放也不得多建会话");
    }

    /// 桥回读的 PID 与请求不符 ⇒ 这是另一台 JVM（PID 已复用），一个点都不许采。
    #[test]
    fn a_recycled_pid_stops_the_session_before_any_read() {
        let opens = Arc::new(AtomicUsize::new(0));
        let factory = scripted_factory(Arc::clone(&opens), |request| {
            match request.operation.as_str() {
                operation::GET_INFO => {
                    let mut info = info_payload();
                    info.as_object_mut().expect("object")["target_pid"] = json!(TARGET_PID + 1);
                    Some(info)
                }
                _ => Some(json!({"object_name": "x", "attributes": {}})),
            }
        });
        let adapter = JmxAdapter::new(factory, JmxConfig::default());
        let request = metrics_request();
        let error = adapter.start(&request).expect_err("PID 复用必须拒");
        assert!(
            error.to_string().contains("复用"),
            "原因串要点名 PID 复用：{error}"
        );
        assert_eq!(adapter.active_sessions(), 0, "拒了就不该留下会话");
        assert_eq!(opens.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_round_produces_points_and_the_scheduler_decides_the_next_one() {
        let (_opens, adapter) = adapter();
        let request = metrics_request();
        let handle = adapter.start(&request).expect("握手成功");
        let mut batches = Vec::new();
        // 把轮询跑到位：§8.2 的在途上限（默认 4）小于定时组数（8），因此首轮会
        // 挡下其余组。被挡的组**本轮从未发生**（`Tick::Skipped` 不推轮号），故下一次
        // `poll` 它们仍然到期——这是调度器的语义，不是 adapter 在自造节奏。
        for _ in 0..SamplingGroup::ALL.len() {
            if let PollOutcome::Ready(batch) = adapter.poll(&handle).expect("可读") {
                batches.push(*batch);
            }
        }
        assert!(
            batches.len() > 1,
            "在途上限小于组数时，首轮不应采完全部：实际只产了 {} 轮",
            batches.len()
        );
        assert!(
            batches.iter().any(|batch| !batch.points.is_empty()),
            "Memory 快照在场却没产点：归一化链在 adapter 里断了"
        );
        // 排空之后：所有定时组都已记上 cadence ⇒ 间隔内不再产轮。**到期判定只有
        // 调度器一处**，若 adapter 自己比时间戳，这里就会出现「第二轮立刻又采一次」。
        assert!(
            matches!(adapter.poll(&handle).expect("可读"), PollOutcome::Pending),
            "间隔内不得重复采"
        );
        let stopped = adapter.stop(&handle).expect("停止交结果");
        let drained: usize = batches.iter().map(|batch| batch.points.len()).sum();
        assert_eq!(
            stopped.points.len(),
            drained,
            "`stop` 交的是累计值，必须等于历次 `poll` 交回的增量之和"
        );
        assert_eq!(adapter.active_sessions(), 0, "停止后会话必须出册");
    }

    /// 背压丢弃不得静默（§8.2 第 4 条的「丢点并计数」）。
    ///
    /// 这是反证面：把 `Scheduler::plan` 里产 `Tick::Skipped` 的那一行删掉，本用例就红
    /// ——那正好是最容易被误删的一行（它不产生任何数据，只产生一个数字）。
    #[test]
    fn groups_denied_by_backpressure_are_counted_and_disclosed() {
        let (_opens, adapter) = adapter();
        let handle = adapter.start(&metrics_request()).expect("握手成功");
        let mut denied = false;
        for _ in 0..SamplingGroup::ALL.len() {
            if let PollOutcome::Ready(batch) = adapter.poll(&handle).expect("可读") {
                if batch.dropped.points > 0 {
                    denied = true;
                }
            }
        }
        let stopped = adapter.stop(&handle).expect("停止交结果");
        assert!(
            denied && stopped.dropped.points > 0,
            "在途上限小于组数却不记丢弃：dropped={:?}",
            stopped.dropped
        );
        assert!(
            !stopped.completeness.completeness.is_conclusive(),
            "有丢弃的结果不能读成完整：{:?}",
            stopped.completeness
        );
        assert!(
            stopped
                .completeness
                .reasons
                .iter()
                .any(|reason| reason.contains("主动丢弃")),
            "丢弃必须进理由清单，不能只住在数字里"
        );
    }

    /// 被挡的组要能指名道姓，不能只留一个总数（真 JVM 冒烟实测：丢弃 64 条而披露 0 条）。
    ///
    /// 与上一条用例的分工：那条数总账，这条查「报告能不能答出哪条曲线为什么稀」。
    /// 反证面：把 `poll` 里往 `session.gaps` 登记被挡组的那段删掉，本用例就红——
    /// 而剩下的 `session#dropped` 兜底只能证明「丢了」，证明不了「丢了哪一组」。
    #[test]
    fn a_starved_group_is_named_in_the_disclosure_not_only_counted() {
        let (_opens, adapter) = adapter();
        let handle = adapter.start(&metrics_request()).expect("握手成功");
        let PollOutcome::Ready(batch) = adapter.poll(&handle).expect("首轮可读") else {
            panic!("首轮必然到期");
        };
        assert!(
            batch.dropped.points > 0,
            "并发预算小于定时组数，首轮就该有背压丢弃：{:?}",
            batch.dropped
        );
        assert!(
            !batch.completeness.completeness.is_conclusive(),
            "有主动丢弃却读成完整：{:?}",
            batch.completeness
        );
        let named: Vec<&String> = batch
            .completeness
            .reasons
            .iter()
            .filter(|reason| reason.contains("group:"))
            .collect();
        // 8 个定时组里，预算放行 4 个（`DEFAULT_PARALLELISM`），剩下的必须逐个指名。
        assert_eq!(
            named.len(),
            4,
            "被挡的组必须逐个进披露，只有总数答不出哪条曲线稀了：{:?}",
            batch.completeness.reasons
        );
        assert!(
            named
                .iter()
                .all(|reason| reason.contains("#backpressure") && reason.contains("并发预算")),
            "披露文本要带上来源与可追溯的限额：{named:?}"
        );
        adapter.stop(&handle).expect("停止交结果");
    }

    #[test]
    fn an_answered_gap_is_disclosed_instead_of_swallowed() {
        // 桥对除 Runtime/Memory 之外的对象回空 attributes ⇒ 每个未答属性都要进台账。
        let (_opens, adapter) = adapter();
        let handle = adapter.start(&metrics_request()).expect("握手成功");
        let PollOutcome::Ready(batch) = adapter.poll(&handle).expect("一轮可读") else {
            panic!("首轮必然到期");
        };
        assert!(
            !batch.completeness.completeness.is_conclusive(),
            "有对象一个属性都没答，结果不能读成完整：{:?}",
            batch.completeness
        );
        assert!(
            batch
                .completeness
                .reasons
                .iter()
                .any(|reason| reason.contains('#')),
            "缺口理由要落到 `object#attribute` 粒度：{:?}",
            batch.completeness.reasons
        );
    }

    #[test]
    fn a_transport_failure_is_counted_as_a_drop_not_a_silent_round() {
        let opens = Arc::new(AtomicUsize::new(0));
        let factory = scripted_factory(Arc::clone(&opens), |request| {
            match request.operation.as_str() {
                operation::GET_INFO => Some(info_payload()),
                operation::SHUTDOWN => Some(json!({"closed": true})),
                _ => None, // 所有 read_attributes 都报错
            }
        });
        let adapter = JmxAdapter::new(factory, JmxConfig::default());
        let handle = adapter.start(&metrics_request()).expect("握手成功");
        let PollOutcome::Ready(batch) = adapter.poll(&handle).expect("失败轮仍要出结果")
        else {
            panic!("首轮必然到期");
        };
        assert!(batch.points.is_empty(), "全失败不该凭空产点");
        assert!(
            batch.dropped.points > 0,
            "超时掉的对象必须进丢弃计数，不得静默：{:?}",
            batch.dropped
        );
        assert_eq!(
            batch.completeness.failed_units.len(),
            batch.completeness.failed_count()
        );
        // 丢弃记账走 thread-local：同线程读得到，别的线程不受本次影响。
        assert!(jpa_collector_core::budget::dropped_snapshot().points > 0);
    }

    /// 身份复核（§7.6 第 4 条）：本轮推算的启动时刻与握手值差太远 ⇒ 换了一台 JVM。
    #[test]
    fn an_identity_drift_is_reported_instead_of_collected() {
        let opens = Arc::new(AtomicUsize::new(0));
        let factory = scripted_factory(Arc::clone(&opens), |request| {
            match request.operation.as_str() {
                operation::GET_INFO => Some(info_payload()),
                operation::READ_ATTRIBUTES => {
                    let name = request
                        .payload
                        .get("object_name")
                        .and_then(jpa_collector_core::json::Value::as_str)
                        .unwrap_or_default();
                    if name == "java.lang:type=Runtime" {
                        // uptime 只有 1 s ⇒ 推算启动时刻 = now − 1 s，与握手值差好几分钟。
                        Some(runtime_payload(1_000))
                    } else {
                        Some(json!({"object_name": name, "attributes": {}}))
                    }
                }
                operation::SHUTDOWN => Some(json!({"closed": true})),
                _ => None,
            }
        });
        let adapter = JmxAdapter::new(factory, JmxConfig::default());
        let handle = adapter.start(&metrics_request()).expect("握手成功");
        let outcome = adapter.poll(&handle).expect("一轮可读");
        assert!(
            matches!(outcome, PollOutcome::IdentityChanged { .. }),
            "推算启动时刻与握手值差数分钟必须判身份变化，实际 {outcome:?}"
        );
    }

    #[test]
    fn cancelling_twice_is_fine_and_a_cancelled_session_yields_no_result() {
        let (_opens, adapter) = adapter();
        let handle = adapter.start(&metrics_request()).expect("握手成功");
        adapter
            .cancel(&handle, CancelReason::UserRequested)
            .expect("首次取消");
        adapter
            .cancel(&handle, CancelReason::UserRequested)
            .expect("二次取消幂等");
        assert_eq!(adapter.active_sessions(), 0, "取消后不得留会话");
        // 取消不是停止：再 stop 必须明确报「不在册」，而不是交回一份半截产物。
        assert!(
            adapter.stop(&handle).is_err(),
            "取消后再 stop 不得产第二份产物"
        );
    }

    #[test]
    fn a_shutdown_frame_failure_keeps_the_collected_points() {
        let opens = Arc::new(AtomicUsize::new(0));
        let factory = scripted_factory(Arc::clone(&opens), |request| {
            match request.operation.as_str() {
                operation::GET_INFO => Some(info_payload()),
                operation::READ_ATTRIBUTES => {
                    let name = request
                        .payload
                        .get("object_name")
                        .and_then(jpa_collector_core::json::Value::as_str)
                        .unwrap_or_default();
                    if name == "java.lang:type=Memory" {
                        Some(memory_payload())
                    } else {
                        Some(json!({"object_name": name, "attributes": {}}))
                    }
                }
                // 桥死了，停止帧发不出去。
                operation::SHUTDOWN => None,
                _ => None,
            }
        });
        let adapter = JmxAdapter::new(factory, JmxConfig::default());
        let handle = adapter.start(&metrics_request()).expect("握手成功");
        let PollOutcome::Ready(batch) = adapter.poll(&handle).expect("一轮可读") else {
            panic!("首轮必然到期");
        };
        let stopped = adapter.stop(&handle).expect("停止帧失败不得丢掉已采的点");
        assert_eq!(
            stopped.points.len(),
            batch.points.len(),
            "点必须原样交回，错误只降级成一条披露"
        );
        assert!(
            stopped
                .completeness
                .reasons
                .iter()
                .any(|reason| reason.contains("停止帧未确认")),
            "停止帧失败必须留在理由里：{:?}",
            stopped.completeness.reasons
        );
        assert_eq!(adapter.active_sessions(), 0);
    }

    #[test]
    fn the_adapter_declares_only_the_mbean_backed_capabilities() {
        let (_opens, adapter) = adapter();
        assert_eq!(adapter.adapter(), ADAPTER);
        let declared = adapter.capabilities();
        assert_eq!(declared.len(), CAPABILITIES.len());
        for kind in CAPABILITIES {
            assert!(declared.contains(&kind));
        }
        // 身份复核是推断出来的，因此这一行永远不能读成 SUPPORTED（模块头）。
        assert_eq!(
            adapter.support(CapabilityKind::InstanceStartTimePrecision),
            SupportGrade::PartiallySupported
        );
        // 没探过的行 ≠ 不支持：Attach 属于 collector-attach（Stage 5 的兄弟 crate）。
        assert_eq!(
            adapter.support(CapabilityKind::Attach),
            SupportGrade::NotDetected
        );
        // 成功握手前，白名单里的其余项也只能是 NotDetected——「有证据才算 Supported」。
        assert_eq!(
            adapter.support(CapabilityKind::GcMBean),
            SupportGrade::NotDetected
        );
        adapter.start(&metrics_request()).expect("握手成功");
        assert_eq!(
            adapter.support(CapabilityKind::GcMBean),
            SupportGrade::Supported,
            "握手成功后才有那条例外证据"
        );
    }

    #[test]
    fn a_mismatched_adapter_id_is_rejected_not_silently_ignored() {
        let (opens, adapter) = adapter();
        let mut request = metrics_request();
        request.adapter = AdapterId::JFR;
        let error = adapter
            .preflight(&request)
            .expect_err("别的适配器的请求必须拒");
        assert!(
            error.to_string().contains("适配器"),
            "原因串要点名适配器：{error}"
        );
        assert_eq!(opens.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_generation_code_separates_a_restarted_jvm_from_the_same_pid() {
        let same = generation_of(TARGET_PID, STARTED_AT_MS);
        assert_eq!(
            same,
            generation_of(TARGET_PID, STARTED_AT_MS),
            "代号必须是纯函数"
        );
        assert_ne!(
            same,
            generation_of(TARGET_PID, STARTED_AT_MS + 1),
            "同 PID 不同启动时刻（重启）必须换代号"
        );
        assert_ne!(
            same,
            generation_of(TARGET_PID + 1, STARTED_AT_MS),
            "同启动时刻不同 PID 必须换代号"
        );
    }

    /// 能整份定制响应的假桥：`scripted_factory` 只会发 `ok_response`（`partial` 恒
    /// `None`），而本组用例要断言的正是「桥自报」这一位能不能穿过编排进到披露里。
    fn raw_factory(
        opens: Arc<AtomicUsize>,
        responder: impl Fn(&BridgeRequest) -> Option<BridgeResponse> + Send + Sync + 'static,
    ) -> Arc<dyn BridgeFactory> {
        let responder = Arc::new(responder);
        Arc::new(FnFactory(move |_pid: u32| {
            opens.fetch_add(1, Ordering::SeqCst);
            let responder = Arc::clone(&responder);
            Ok(Box::new(
                move |request: &BridgeRequest| -> Result<BridgeResponse, JpaError> {
                    responder(request).ok_or_else(|| {
                        JpaError::internal_failure(format!("假桥没有 {} 的录制", request.operation))
                    })
                },
            ) as Box<dyn BridgeTransport + Send>)
        }))
    }

    /// 只在 `Memory` 的响应上挂一个桥自报位，其余对象保持正常应答。
    fn factory_self_reporting(
        partial: protocol::BridgePartial,
    ) -> (Arc<AtomicUsize>, Arc<dyn BridgeFactory>) {
        let opens = Arc::new(AtomicUsize::new(0));
        let uptime = Timestamp::now()
            .unix_millis()
            .unwrap_or(0)
            .saturating_sub(STARTED_AT_MS);
        let factory = raw_factory(Arc::clone(&opens), move |request| {
            let target = request
                .payload
                .get("object_name")
                .and_then(jpa_collector_core::json::Value::as_str)
                .unwrap_or_default();
            let result = match request.operation.as_str() {
                operation::GET_INFO => info_payload(),
                operation::SHUTDOWN => json!({"closed": true}),
                operation::READ_ATTRIBUTES => match target {
                    "java.lang:type=Runtime" => runtime_payload(uptime.max(1)),
                    "java.lang:type=Memory" => memory_payload(),
                    _ => json!({"object_name": target, "attributes": {}}),
                },
                _ => return None,
            };
            let mut response = protocol::ok_response(request, result);
            if request.operation == operation::READ_ATTRIBUTES && target == "java.lang:type=Memory"
            {
                response.partial = Some(partial.clone());
            }
            Some(response)
        });
        (opens, factory)
    }

    /// 桥自报的 `partial` 必须被听到：`collected > 0` 读成部分成功，`collected == 0`
    /// 读成完全失败。此前 `BridgeResponse::partial` 只用于矛盾检查，它自带的数字
    /// 从不披露——于是「桥明确告知只给了一半」与「桥没告知」在报告里同形。
    #[test]
    fn the_bridge_self_report_is_heard_and_a_zero_collected_reads_as_failure() {
        // (collected, missing, 期望的措辞)
        let cases = [
            (2_u64, 1_u64, "桥自报部分成功"),
            (0_u64, 3_u64, "桥自报全缺"),
        ];
        for (collected, missing, phrase) in cases {
            let (_opens, factory) = factory_self_reporting(protocol::BridgePartial {
                collected,
                missing,
                reason: Some("NonHeapMemoryUsage 读失败".to_string()),
            });
            let adapter = JmxAdapter::new(factory, JmxConfig::default());
            let handle = adapter.start(&metrics_request()).expect("握手成功");
            // 首轮只读得完容量内的几个组，Memory 可能落在后面的轮次——这不是缺陷，
            // 所以逐轮拍到所有组都轮过一次（组数是上界），而不是假定首轮包含一切。
            let mut found = None;
            for _ in 0..SamplingGroup::ALL.len() + 2 {
                let PollOutcome::Ready(batch) = adapter.poll(&handle).expect("一轮可读") else {
                    break;
                };
                if batch
                    .completeness
                    .reasons
                    .iter()
                    .any(|reason| reason.contains("java.lang:type=Memory#bridge-partial"))
                {
                    found = Some(batch.completeness);
                    break;
                }
            }
            let completeness = found.unwrap_or_else(|| {
                panic!("{} 个组的轮次上界内没读到 Memory", SamplingGroup::ALL.len())
            });
            assert!(
                completeness
                    .reasons
                    .iter()
                    .any(|reason| reason.contains(phrase)
                        && reason.contains(&format!("collected={collected}"))),
                "桥自报 {collected}/{missing} 要落到披露里（{phrase}）：{:?}",
                completeness.reasons
            );
            assert!(
                !completeness.completeness.is_conclusive(),
                "桥自报了缺口就不能读成完整：{:?}",
                completeness
            );
        }
    }

    /// 反证：桥**没有**自报时不得凭空编一个 `#bridge-partial` 台账。
    ///
    /// 只测正例的门禁等于没门禁（PD-25 族纪律）：上一轮的 `Memory` 三个属性齐，
    /// 若披露面把「属性台账的缺席」也算成桥自报，两条理由就会互相项。
    #[test]
    fn a_silent_bridge_is_not_read_as_a_self_reported_gap() {
        let (_opens, adapter) = adapter();
        let handle = adapter.start(&metrics_request()).expect("握手成功");
        let PollOutcome::Ready(batch) = adapter.poll(&handle).expect("一轮可读") else {
            panic!("首轮必然到期");
        };
        assert!(
            !batch
                .completeness
                .reasons
                .iter()
                .any(|reason| reason.contains("bridge-partial")),
            "桥没自报就没有部分成功可披露：{:?}",
            batch.completeness.reasons
        );
    }

    /// 「首轮成功、次轮失败」的 Heap 组跑法（`§13.4` 三条用例共用）。
    ///
    /// 两处必须显式配置，否则用例测不到它要测的东西：
    /// 间隔覆盖成 1 ms 且抖动归零（`§8.1` 默认 5 s 会让第二次 `poll` 直接 `Pending`，
    /// 用例就退化成只跑了首轮）；范围限定 `HeapUsage`（否则其余组每轮回空 attributes，
    /// 一堆 `ABSENT` 披露与 `#stale` 混在一起，`second.points` 也不再只由 Memory 决定）。
    fn heap_rounds_across_a_failure(
        stale_ttl_millis: i64,
    ) -> (CollectionResult, CollectionResult, CollectionResult) {
        let opens = Arc::new(AtomicUsize::new(0));
        let poisoned = Arc::new(AtomicBool::new(false));
        let fails = Arc::clone(&poisoned);
        let factory = scripted_factory(opens, move |request| {
            match request.operation.as_str() {
                operation::GET_INFO => Some(info_payload()),
                operation::READ_ATTRIBUTES => {
                    let name = request
                        .payload
                        .get("object_name")
                        .and_then(jpa_collector_core::json::Value::as_str)
                        .unwrap_or_default();
                    match name {
                        // 报 `None` = 假桥没有该录制 = 传输层报错，走 `§8.4` 的失败路径。
                        "java.lang:type=Memory" if fails.load(Ordering::SeqCst) => None,
                        "java.lang:type=Memory" => Some(memory_payload()),
                        other => Some(json!({"object_name": other, "attributes": {}})),
                    }
                }
                operation::SHUTDOWN => Some(json!({"closed": true})),
                _ => None,
            }
        });
        let config = JmxConfig {
            stale_ttl_millis,
            jitter: Jitter::with_cap(Duration::ZERO),
            interval_overrides: vec![(
                SamplingGroup::Heap,
                Duration::from_millis(1).expect("1 ms 是正间隔"),
            )],
            ..JmxConfig::default()
        };
        let adapter = JmxAdapter::new(factory, config);
        let mut request = metrics_request();
        request.scope = CollectionScope::Metrics(vec![MetricSemanticType::HeapUsage]);
        let handle = adapter.start(&request).expect("握手成功");
        let PollOutcome::Ready(first) = adapter.poll(&handle).expect("首轮可读") else {
            panic!("首轮必然到期");
        };
        poisoned.store(true, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(5));
        let PollOutcome::Ready(second) = adapter.poll(&handle).expect("失败轮仍要出结果")
        else {
            panic!("间隔 1 ms、已睡过 5 ms，第二轮必须到期");
        };
        let stopped = adapter.stop(&handle).expect("停止交结果");
        (*first, *second, stopped)
    }

    /// `§13.4` 正例：失败轮以 STALE 重发上一轮的值，且**时刻不被刷新**。
    ///
    /// 三件事缺一件语义就不对：时刻等于成功轮的时刻（否则曲线在假装还活着）、
    /// `point_id` 是新的（一次新的展示事件，不是历史那条的副本）、累计台账不含它
    /// （否则聚合与降采样层会把同一个观测数两遍）。
    #[test]
    fn a_failed_round_replays_the_last_value_without_refreshing_its_timestamp() {
        let (first, second, stopped) = heap_rounds_across_a_failure(600_000);
        assert!(
            !first.points.is_empty(),
            "首轮读不到 Heap 点就没有可重发的旧值"
        );
        // 反证「无失败轮」也顺手钉住：首轮一个 STALE 都不许出现，否则旧值会在
        // 一切正常时被提前打标，报告里就成了「一直在断线」。
        assert!(
            first
                .completeness
                .reasons
                .iter()
                .all(|reason| !reason.contains("#stale") && !reason.contains("STALE")),
            "成功轮不该有陈旧披露：{:?}",
            first.completeness.reasons
        );
        let replays: Vec<&MetricPoint> = second
            .points
            .iter()
            .filter(|point| {
                point.attributes.get("sample_quality").map(String::as_str)
                    == Some(SampleQuality::Stale.label())
            })
            .collect();
        assert_eq!(
            replays.len(),
            second.points.len(),
            "次轮 Memory 全失败，交回的点必须逐个带 STALE 标记——混进未标记的点就是拿旧值当新值"
        );
        let fresh_at = &first.points[0].timestamp;
        for replay in &replays {
            assert_eq!(
                &replay.timestamp, fresh_at,
                "`§13.4` 第一句：断线期间不得持续刷新旧值的时间戳"
            );
            assert!(
                replay.attributes.contains_key("last_success_at"),
                "`§13.4` 第二句除了标 STALE 还要「显示最后成功采集时间」，它得落在数据上而不只是披露里"
            );
            assert_eq!(
                replay.quality,
                jpa_kernel::QualityState::Inferred,
                "陈旧点的证据质量必须从 Observed 降到 Inferred（走 `observed_quality()` 投影，不是自造分级）"
            );
            assert!(
                first
                    .points
                    .iter()
                    .all(|fresh| fresh.point_id != replay.point_id),
                "重发是一次新的展示事件，沿用原 point_id 会让去重逻辑把它当已收过而丢掉"
            );
        }
        assert_eq!(
            stopped.points.len(),
            first.points.len(),
            "累计台账只收实读点：陈旧重发进去就会被聚合层数两遍"
        );
        assert!(
            !second.completeness.completeness.is_conclusive(),
            "有陈旧重发的轮次不能读成完整：{:?}",
            second.completeness
        );
        assert!(
            second
                .completeness
                .reasons
                .iter()
                .any(|reason| reason.contains("STALE（最后成功于")),
            "重发必须同时进披露，只在点属性上打标会让调用方以为数据还是新的：{:?}",
            second.completeness.reasons
        );
    }

    /// `§13.4` 断线面：超过可展示窗口后**不再重发**，但必须说清为什么这条线没了。
    ///
    /// 只测「重发」而不测「停止重发」等于把窗口配成无穷大——一条三十分钟前的曲线
    /// 与一条正在采的曲线在图上完全同形，那正是 §13.4 要挡的作弊法。
    #[test]
    fn past_the_window_the_old_value_is_cut_off_but_still_disclosed() {
        let (first, second, stopped) = heap_rounds_across_a_failure(0);
        assert!(
            second.points.is_empty(),
            "窗口为 0 时次轮不得再重发旧值，实际交了 {} 个点",
            second.points.len()
        );
        assert!(
            second.completeness.reasons.iter().any(
                |reason| reason.contains("断线（最后成功于") && reason.contains("不再重发旧值")
            ),
            "断线必须上抛：只少曲线而没人知道原因，与「这台 JVM 本来就没这个属性」同形：{:?}",
            second.completeness.reasons
        );
        assert!(
            !second.completeness.completeness.is_conclusive(),
            "断线轮绝不能读成完整：{:?}",
            second.completeness
        );
        assert_eq!(
            stopped.points.len(),
            first.points.len(),
            "断线不影响累计台账的口径"
        );
        // `stale_served` 只描述「本轮」，`stop` 交累计时必须归零——否则累计结果会
        // 带上一句「本轮 N 个点是陈旧重发」，而那个 N 是很久之前某一轮的数字。
        assert!(
            stopped
                .completeness
                .reasons
                .iter()
                .all(|reason| !reason.contains("陈旧重发")),
            "累计产物不得沿用某一轮的陈旧重发计数：{:?}",
            stopped.completeness.reasons
        );
    }

    /// 真进程工厂的参数**位置**必须钉住（首次真 JVM 冒烟踩出来的缺陷）。
    ///
    /// `collector-core::bridge::build_command` 把 `spec.args` 拼在主类**之前**（那是
    /// JVM 选项位，core 自己有用例钉这个顺序），而上一版 `ProcessFactory::open` 把
    /// `--pid=` 填进了 `spec.args` ⇒ java 回 `Unrecognized option: --pid=…` 后直接退出。
    /// 假桥用例永远不走 `ProcessFactory`，所以 CI 全绿而真链路一个字节都没发出去——
    /// 本用例不启动进程，只断言拼出的 argv 形状与程序参数不泄露到 JVM 选项位。
    #[test]
    fn the_bridge_program_args_follow_the_main_class() {
        let facts = jpa_collector_core::bridge::parse_version_output(
            "openjdk version \"21.0.13.1\" 2026-11-17 LTS",
        )
        .expect("版本行可解析");
        let installation = jpa_collector_core::bridge::JavaInstallation::probe(
            std::path::PathBuf::from("/tmp/jdk-21"),
            std::path::PathBuf::from("/tmp/jdk-21/bin/java"),
            facts,
        );
        let factory = ProcessFactory {
            spec: BridgeSpec::pipes_only(installation, MAIN_CLASS),
            classpath: vec![std::path::PathBuf::from("/tmp/jmx-classes")],
            read_timeout: std::time::Duration::from_secs(1),
        };
        let argv = jpa_collector_core::bridge::build_command(&factory.spec, &factory.classpath)
            .expect("合法规格必须拼得出命令");
        assert_eq!(
            argv.last().expect("argv 非空").as_str(),
            MAIN_CLASS,
            "主类必须是 argv 末项（程序参数只能接在它后面）：{argv:?}"
        );
        let args = ProcessFactory::program_args(
            TARGET_PID,
            std::time::Duration::from_secs(3),
            std::time::Duration::from_secs(9),
        );
        assert_eq!(
            args,
            vec![
                format!("--pid={TARGET_PID}"),
                "--idle-ms=3000".to_string(),
                "--max-runtime-ms=9000".to_string(),
            ],
            "参数名与形式必须逐字对上 JmxBridge$Options 的解析口径"
        );
        for arg in &args {
            assert!(
                !argv.iter().any(|item| item == arg),
                "程序参数 {arg} 泄进了 JVM 选项位（java 会报 Unrecognized option）：{argv:?}"
            );
        }
    }

    /// 会数 `read_thread_info` 被发几次、并把每次请求带出的 payload 记下来的假桥。
    ///
    /// 按需面只能从这个面断言：从外部看「没发请求」与「发了但一个线程也没回」
    /// 都只会表现成「没有状态点」，而前者是 `§8.1` 的节奏、后者是目标的实情。
    /// 属性请求与详情请求都记：两者的**条数关系**才是「跟着 Threading 组走」的可断言形式。
    fn thread_recording(
        calls: Arc<AtomicUsize>,
        asked: Arc<Mutex<Vec<(&'static str, jpa_collector_core::json::Value)>>>,
        fail: bool,
    ) -> (Arc<AtomicUsize>, Arc<dyn BridgeFactory>) {
        let opens = Arc::new(AtomicUsize::new(0));
        let script = move |request: &BridgeRequest| {
            let name = request
                .payload
                .get("object_name")
                .and_then(jpa_collector_core::json::Value::as_str)
                .unwrap_or_default();
            match request.operation.as_str() {
                operation::GET_INFO => Some(Ok(info_payload())),
                operation::READ_ATTRIBUTES => {
                    asked
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push((operation::READ_ATTRIBUTES, request.payload.clone()));
                    if name == "java.lang:type=Runtime" {
                        let uptime = Timestamp::now()
                            .unix_millis()
                            .unwrap_or(0)
                            .saturating_sub(STARTED_AT_MS);
                        Some(Ok(runtime_payload(uptime.max(1))))
                    } else if name == "java.lang:type=Memory" {
                        Some(Ok(memory_payload()))
                    } else {
                        Some(Ok(json!({"object_name": name, "attributes": {}})))
                    }
                }
                operation::READ_THREAD_INFO => {
                    calls.fetch_add(1, Ordering::SeqCst);
                    asked
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .push((operation::READ_THREAD_INFO, request.payload.clone()));
                    if fail {
                        // 失败帧而不是 `Err(JpaError)`：那才是「桥答了但采不到」。
                        return Some(Err(("BRIDGE_TIMEOUT", "read_thread_info 超时")));
                    }
                    // 按请求里的授权位回话：假桥必须照真桥那样「没请求就不得自行
                    // 测量」，否则用例测不出授权位有没有真的传下去。
                    let cpu = request
                        .payload
                        .get("thread_cpu_time")
                        .and_then(jpa_collector_core::json::Value::as_bool)
                        .unwrap_or(false);
                    let rows: Vec<jpa_collector_core::json::Value> = [
                        (1_i64, "RUNNABLE", 1000_i64, 700_i64),
                        (2, "RUNNABLE", 2000, 900),
                        (3, "BLOCKED", 0, 0),
                    ]
                    .into_iter()
                    .map(|(id, state, cpu_ns, user_ns)| {
                        if cpu {
                            json!({"id": id, "state": state, "cpu_ns": cpu_ns, "user_ns": user_ns})
                        } else {
                            json!({"id": id, "state": state})
                        }
                    })
                    .collect();
                    let mut result = json!({
                        "object_name": "java.lang:type=Threading",
                        "threads": rows,
                        "thread_count": 3,
                        "returned": 3,
                        "exited_before_dump": 0,
                        "thread_cpu_time_requested": cpu
                    });
                    if cpu {
                        result["thread_cpu_time_supported"] = json!(true);
                        result["thread_cpu_time_enabled"] = json!(true);
                    }
                    Some(Ok(result))
                }
                operation::SHUTDOWN => Some(Ok(json!({"closed": true}))),
                _ => None,
            }
        };
        (Arc::clone(&opens), scripted_bridge(opens, script))
    }

    /// 反复 `poll` 到排不出新组为止，收回每轮的产物。
    ///
    /// 首轮只会放行 `capacity`（并发预算默认 4）个组，`ThreadCount` 排在第 6 个，
    /// 因此**首轮没有 Threading 是正常形状**——按需面的节奏必须跨轮断言，写成
    /// 「第一次 poll 就该发详情」会是红的（首版正是这么写的用例）。
    fn drain(adapter: &JmxAdapter, handle: &CollectionHandle) -> Vec<CollectionResult> {
        let mut out = Vec::new();
        for _ in 0..SamplingGroup::ALL.len() {
            match adapter.poll(handle).expect("poll 不得外抛") {
                PollOutcome::Ready(batch) => out.push(*batch),
                PollOutcome::Pending => break,
                PollOutcome::IdentityChanged { expected, observed } => {
                    panic!("假桥的身份自洽，不该判成换实例 {expected}->{observed}")
                }
                PollOutcome::Failed { code, message } => {
                    panic!("假桥全程应答，不该判成失败 {code}: {message}")
                }
            }
        }
        out
    }

    /// 本轮请求里读没读 Threading 属性面（`thread_detail_due` 的判据就是这个）。
    fn asked_threading(asked: &[(&'static str, jpa_collector_core::json::Value)]) -> usize {
        asked
            .iter()
            .filter(|(op, payload)| {
                *op == operation::READ_ATTRIBUTES
                    && payload
                        .get("object_name")
                        .and_then(jpa_collector_core::json::Value::as_str)
                        == Some("java.lang:type=Threading")
            })
            .count()
    }

    /// 按需面跟着 Threading 组的节奏走，而不是每 `poll` 都发（缺陷 12c）。
    ///
    /// 首版把 `Scheduler::on_demand_keys()` 无条件并进本轮键表，于是每次 `poll` 都对
    /// 全部线程调一次 `getThreadInfo`——那比 `§8.1` 给的间隔密，而且绕过了背压与
    /// 公平序（这两样只在 `Scheduler::plan` 里算）。上千线程的进程里这是可观测停顿。
    #[test]
    fn the_thread_detail_request_follows_the_threading_group() {
        let calls = Arc::new(AtomicUsize::new(0));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (_opens, factory) = thread_recording(Arc::clone(&calls), Arc::clone(&asked), false);
        let config = JmxConfig {
            thread_detail: true,
            ..JmxConfig::default()
        };
        let adapter = JmxAdapter::new(factory, config);
        let handle = adapter.start(&metrics_request()).expect("握手成功");
        let batches = drain(&adapter, &handle);
        let snapshot = asked
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let threading = asked_threading(&snapshot);
        let details = snapshot
            .iter()
            .filter(|(op, _)| *op == operation::READ_THREAD_INFO)
            .count();
        assert!(threading >= 1, "整个 drain 没读过 Threading 属性面");
        assert_eq!(
            details, threading,
            "详情请求数必须等于 Threading 到期的轮数：多发就是绕过 §8.1 的间隔与背压"
        );
        assert_eq!(calls.load(Ordering::SeqCst), details);
        // 状态计数点确实进了产物（这是缺陷 12 的主症状：census 是断头路）。
        let census: Vec<_> = batches
            .iter()
            .flat_map(|batch| batch.points.iter())
            .filter(|point| {
                point.attributes.contains_key("state")
                    && !point.attributes.contains_key("thread_id")
            })
            .collect();
        assert_eq!(
            census.len(),
            2 * details,
            "每轮一次枚举出 RUNNABLE/BLOCKED 两条，一条都不能少"
        );
        let blocked = census
            .iter()
            .find(|point| point.attributes.get("state").map(String::as_str) == Some("BLOCKED"))
            .expect("有 BLOCKED");
        assert_eq!(
            blocked.value,
            jpa_domain::metric::MetricValue::Unsigned(1),
            "状态计数得是真聚合，不是行数"
        );
        // §3.7 的五条限制里「每次请求返回数量」与「栈深度」必须真的上到线上。
        let payload = &snapshot
            .iter()
            .find(|(op, _)| *op == operation::READ_THREAD_INFO)
            .expect("发过详情请求")
            .1;
        for key in ["max_threads", "max_depth", "thread_cpu_time"] {
            assert!(
                payload.get(key).is_some(),
                "请求没带 {key}：§3.7 的采集上限被静默丢弃"
            );
        }
        assert_eq!(
            payload
                .get("thread_cpu_time")
                .and_then(jpa_collector_core::json::Value::as_bool),
            Some(false),
            "未授权时不得替用户开启线程 CPU 测量"
        );
        // 全部组都采过一轮之后再 poll：一条也不许多发。
        assert!(
            matches!(adapter.poll(&handle).expect("可读"), PollOutcome::Pending),
            "第二轮不应排上任何组"
        );
        assert_eq!(calls.load(Ordering::SeqCst), details, "没到期就不许发");
    }

    /// 线程详情失败不得抹掉本轮已拿到的属性点，但必须点名到披露里。
    ///
    /// 那是两个独立结论：heap 曲线断了与线程详情采不到不能相互抵消。把它们
    /// 绑成一个 `Err` 会让一次 `getThreadInfo` 停顿看起来像整个采集挂了。
    #[test]
    fn a_thread_detail_failure_keeps_the_round_and_is_disclosed() {
        let calls = Arc::new(AtomicUsize::new(0));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (_opens, factory) = thread_recording(Arc::clone(&calls), asked, true);
        let config = JmxConfig {
            thread_detail: true,
            ..JmxConfig::default()
        };
        let adapter = JmxAdapter::new(factory, config);
        let heap_used = adapter
            .config()
            .catalog
            .metric_id(crate::metrics::name::HEAP_USED)
            .expect("默认目录在册 heap used");
        let handle = adapter.start(&metrics_request()).expect("握手成功");
        let batches = drain(&adapter, &handle);
        assert_eq!(calls.load(Ordering::SeqCst), 1, "失败也不许重试成洪泛");
        assert!(
            batches.iter().any(|batch| batch
                .points
                .iter()
                .any(|point| point.metric_id == heap_used)),
            "一次 read_thread_info 失败就把整轮属性点抹掉了"
        );
        let stopped = adapter.stop(&handle).expect("停止仍交结果");
        assert!(
            stopped
                .completeness
                .failed_units
                .iter()
                .any(|unit| unit == "java.lang:type=Threading#thread-detail"),
            "按需面的失败必须点名：{:?}",
            stopped.completeness.failed_units
        );
        assert!(
            stopped
                .points
                .iter()
                .all(|point| !point.attributes.contains_key("state")),
            "详情全失败却产了状态点 ⇒ 有值被凭空造出来了"
        );
    }

    /// 开了按需面的目录必须能把每线程 CPU 一路带到产物里（缺陷 12 的主链）。
    ///
    /// 全仓曾没有任何生产者调用 `read_thread_info`：census 与每线程 CPU 都是断头
    /// 路，而单测只测了「给定一帧 json 能解出点」——那种用例对断链是全绿的。
    #[test]
    fn the_opted_in_catalog_pushes_per_thread_points_through_the_adapter() {
        let calls = Arc::new(AtomicUsize::new(0));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (_opens, factory) = thread_recording(Arc::clone(&calls), Arc::clone(&asked), false);
        let config = JmxConfig {
            catalog: MetricCatalog::with_thread_detail(),
            thread_detail: true,
            thread_cpu_time: true,
            ..JmxConfig::default()
        };
        let adapter = JmxAdapter::new(factory, config);
        let handle = adapter.start(&metrics_request()).expect("握手成功");
        let batches = drain(&adapter, &handle);
        let snapshot = asked
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        assert_eq!(
            snapshot
                .iter()
                .find(|(op, _)| *op == operation::READ_THREAD_INFO)
                .expect("发过详情请求")
                .1
                .get("thread_cpu_time")
                .and_then(jpa_collector_core::json::Value::as_bool),
            Some(true),
            "授权位必须上到线上，否则 §3.7 的「需授权」只是注释"
        );
        let per_thread: Vec<_> = batches
            .iter()
            .flat_map(|batch| batch.points.iter())
            .filter(|point| point.attributes.contains_key("thread_id"))
            .collect();
        assert_eq!(
            per_thread.len(),
            6,
            "三行 × (cpu + user) 两条规则都得穿过 adapter"
        );
        let cpu_id = adapter
            .config()
            .catalog
            .metric_id(crate::metrics::name::THREADS_CPU_TIME)
            .expect("按需目录在册");
        assert_eq!(
            per_thread
                .iter()
                .filter(|point| point.metric_id == cpu_id)
                .count(),
            3,
            "cpu 与 user 分流，不能全部算成同一条指标"
        );
        // 零值不能被洗成缺：线程 3 确实只跑了 0 ns，那是一个能下结论的事实。
        assert!(
            per_thread.iter().any(
                |point| point.attributes.get("thread_id").map(String::as_str) == Some("3")
                    && point.value == jpa_domain::metric::MetricValue::Unsigned(0)
            ),
            "合法的 0 被当成缺值丢了"
        );
        // 方法驱动的两条规则绝不能同时出现在属性读里（缺陷 12b 的正面）。
        assert!(
            snapshot.iter().all(|(op, payload)| {
                *op != operation::READ_ATTRIBUTES
                    || payload
                        .get("attributes")
                        .and_then(jpa_collector_core::json::Value::as_array)
                        .map(|names| {
                            !names.iter().any(|name| {
                                name.as_str() == Some("ThreadCpuTime")
                                    || name.as_str() == Some("ThreadUserTime")
                            })
                        })
                        .unwrap_or(true)
            }),
            "ThreadCpuTime 被当成属性发出去了：那只会拿到 AttributeNotFound"
        );
    }
}
