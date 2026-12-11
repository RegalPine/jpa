//! 真 JVM 在线冒烟（计划 §Stage 4 的实证面；§9.5 门禁步 `30-live-smoke` 的雏形）。
//!
//! # 为什么需要它
//!
//! crate 内的用例跑的是**假桥录制**——它们能钉住编排语义，但钉不住一件事：
//! `JmxBridge.java` 收到 `java.lang:type=MemoryPool,name=*` 这类通配名时到底会不会
//! 展开成多个实例。这个缺陷只有在真 JVM 上才暴露：假桥永远回一份扁平快照，于是
//! 「MemoryPool / GarbageCollector / BufferPool 三族采不到」在 CI 里可以是全绿的。
//! 本件就是把那条断言搬到真 JVM 上跑一遍。
//!
//! # 用法
//!
//! ```text
//! crates/collector-jmx/java/smoke.sh
//! ```
//!
//! 或手工（先编译桥、再起一台目标 JVM）：
//!
//! ```text
//! cargo run --offline -p jpa-collector-jmx --example live_smoke -- \
//!     --java-home "$JAVA_HOME" --classes target/jmx-bridge/classes --pid 12345
//! ```
//!
//! # 两个测量用的开关
//!
//! - `--defaults`：**不**压间隔、**不**关抖动，完全按 `§8.1` 的默认建议频率跑。
//!   POC-14 的 B 臂要测的是「低开销监控」画像，默认间隔压到 200 ms 测出来的是
//!   最坏情况而不是产品默认状态（那属于 C 臂「高频监控」，随 Stage 6 补）。用
//!   本开关时必须把 `--rounds` 拉到能覆盖最慢那一组（`§8.1` 的 10 s 档 ⇒ 至少
//!   `--pause-ms 1000 --rounds 25`），否则慢组根本没到期，读出来是「采不到」。
//! - `--json <path>`：把同一份事实再写一遍机器可读格式，给 POC-13/POC-14 的
//!   数据档使用。打印与判定本来就走 [`Report`]，故 JSON 不是第二份事实，只是
//!   第二个出口（两份数对不上时，门禁第一步就该红）。
//!
//! # 判定
//!
//! 五族（Heap / GC / Thread / ClassLoading / CPU）任一族读不到点 ⇒ 退出 1。
//! 只判「有没有点」，不判值——「读不到」与「读到 0」的区分正是本件的立论。

use jpa_collector_core::bridge::{
    probe_version, select_installation, BridgeSpec, JavaInstallation, MIN_BRIDGE_JDK_MAJOR,
};
use jpa_collector_core::budget::OnlineBudget;
use jpa_collector_core::contract::{
    CollectionRequest, CollectionScope, CollectionTarget, Collector, PollOutcome,
};
// 本 crate 不声明 serde_json 直依赖（见 Cargo.toml 依赖面注释），汇总走 core 的复导出。
use jpa_collector_core::json;
use jpa_domain::metric::MetricPoint;
use jpa_kernel::JvmInstanceId;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use jpa_collector_jmx::adapter::{JmxAdapter, JmxConfig, ProcessFactory, ADAPTER, MAIN_CLASS};
use jpa_collector_jmx::metrics::MBeanKey;
use jpa_collector_jmx::sampling::{Jitter, SamplingGroup};

/// 一条冒烟运行的参数。
struct Options {
    /// 桥宿主候选（可重复 `--java-home`；顺序即优先级，`select_installation` 不排序）
    java_homes: Vec<PathBuf>,
    /// 已编译的桥 class 目录
    classes: PathBuf,
    /// 目标 JVM 的 pid
    pid: u32,
    /// 最多跑几轮（每轮之间睡 `--pause-ms`）
    rounds: usize,
    /// 每轮之间的间隔（毫秒）
    pause_ms: u64,
    /// 按 `§8.1` 默认间隔跑（POC-14 B 臂口径），见文件头
    defaults: bool,
    /// 机器可读汇总的落盘路径（POC-13/POC-14 数据档）
    json_out: Option<PathBuf>,
    /// 是否开按需面（`§8.1`「线程详细信息｜按需」）：本臂要验的就是
    /// 「状态计数与每线程 CPU 真能从一台活 JVM 上采回来」
    thread_detail: bool,
    /// 是否请求每线程 CPU（`§3.7` 尾句的授权面，同时要求目录含按需面）
    thread_cpu: bool,
}

fn main() {
    let opts = match parse_args() {
        Ok(opts) => opts,
        Err(message) => {
            eprintln!("参数错误：{message}");
            eprintln!(
                "用法：live_smoke --java-home <dir> --classes <dir> --pid <pid> \
                 [--rounds N] [--pause-ms N] [--defaults] [--json <path>] \
                 [--thread-detail] [--thread-cpu]"
            );
            std::process::exit(2);
        }
    };
    match run(&opts) {
        Ok(report) => {
            print(&report);
            emit_json(&opts, &report);
            if report.missing_families.is_empty() {
                println!("\n结论：PASS（五族全部读到点）");
            } else {
                println!("\n结论：FAIL（缺族：{:?}）", report.missing_families);
                std::process::exit(1);
            }
        }
        Err(error) => {
            eprintln!("\n结论：FAIL（{error}）");
            std::process::exit(1);
        }
    }
}

/// JSON 出口与打印出口共用同一份 [`Report`]（两份事实必然同源）。
fn emit_json(opts: &Options, report: &Report) {
    let Some(path) = &opts.json_out else { return };
    let body = match json::to_vec_pretty(&report.value()) {
        Ok(body) => body,
        Err(error) => {
            println!("\n汇总序列化失败（{error}），不影响判定");
            return;
        }
    };
    match std::fs::write(path, body) {
        Ok(()) => println!("\n机器可读汇总：{}", path.display()),
        Err(error) => println!("\n汇总落盘失败（{error}），不影响判定"),
    }
}

fn parse_args() -> Result<Options, String> {
    let mut java_homes = Vec::new();
    let mut classes = None;
    let mut pid = None;
    let mut rounds = 16_usize;
    let mut pause_ms = 300_u64;
    let mut defaults = false;
    let mut thread_detail = false;
    let mut thread_cpu = false;
    let mut json_out = None;
    let mut argv = std::env::args().skip(1);
    while let Some(flag) = argv.next() {
        // 每个需要值的参数名都是 `&str`，借用不能同时存在两次，故逐个取。
        let mut next = |name: &str| argv.next().ok_or_else(|| format!("{name} 缺参数值"));
        match flag.as_str() {
            "--java-home" => java_homes.push(PathBuf::from(next("--java-home")?)),
            "--classes" => classes = Some(PathBuf::from(next("--classes")?)),
            "--pid" => {
                let raw = next("--pid")?;
                pid = Some(
                    raw.parse::<u32>()
                        .map_err(|err| format!("--pid 不是无符号整数：{err}"))?,
                );
            }
            "--rounds" => {
                let raw = next("--rounds")?;
                rounds = raw
                    .parse::<usize>()
                    .map_err(|err| format!("--rounds 不是整数：{err}"))?;
            }
            "--pause-ms" => {
                let raw = next("--pause-ms")?;
                pause_ms = raw
                    .parse::<u64>()
                    .map_err(|err| format!("--pause-ms 不是整数：{err}"))?;
            }
            "--defaults" => defaults = true,
            "--thread-detail" => thread_detail = true,
            "--thread-cpu" => thread_cpu = true,
            "--json" => json_out = Some(PathBuf::from(next("--json")?)),
            other => return Err(format!("未知参数 {other}")),
        }
    }
    Ok(Options {
        java_homes,
        classes: classes.ok_or_else(|| "缺 --classes".to_string())?,
        pid: pid.ok_or_else(|| "缺 --pid".to_string())?,
        rounds,
        pause_ms,
        defaults,
        thread_detail,
        thread_cpu,
        json_out,
    })
}

/// 一族有没有被采到，用「哪些 MBean 族贡献了点」表达——计划 §Stage 4 的五族
/// 口径里 CPU 由 `OperatingSystem`（+ `Runtime`）承载，Heap 由 `Memory` 与
/// `MemoryPool` 承载。用 MBean 族而不是自造一套族名，是为了让这张表与
/// `mbeans.rs` 的请求表同一口径，冒烟报告不必再翻第二份定义。
const FAMILIES: [(&str, &[MBeanKey]); 5] = [
    ("Heap", &[MBeanKey::Memory, MBeanKey::MemoryPool]),
    ("GC", &[MBeanKey::GarbageCollector]),
    ("Thread", &[MBeanKey::Threading]),
    ("ClassLoading", &[MBeanKey::ClassLoading]),
    ("CPU", &[MBeanKey::OperatingSystem, MBeanKey::Runtime]),
];

/// 一次冒烟的产出（打印与判定共用同一份事实，不各算一遍）。
struct Report {
    /// 宿主 JDK 实校版本串
    host: String,
    /// 宿主 major
    major: u32,
    /// 实际跑了多少轮
    rounds: usize,
    /// MBean 族（`pattern()`）→ (点数, 不同实例数)
    families: BTreeMap<&'static str, (usize, usize)>,
    /// 语义标签 → 点数
    semantic: BTreeMap<String, usize>,
    /// 五族里没读到点的
    missing_families: Vec<&'static str>,
    /// 停止产物里的披露理由
    reasons: Vec<String>,
    /// 丢弃点数
    dropped_points: u64,
    /// 是否走的 `§8.1` 默认间隔（POC-14 B 臂口径开关）
    defaults: bool,
    /// 轮询循环的实际挂表时长
    wall_ms: u64,
    /// `poll` 交回的点数累加（逐轮看到的）
    polled_points: usize,
    /// `stop` 交回的累计台账条数（可与上行不相等：`§8.3` 合并与陈旧重发不入台账）
    ledger_points: usize,
    /// `poll` 调用次数（含返回 Pending 的那些）
    poll_count: u64,
    /// `poll` 总耗时（毫秒）——监视器侧的采集开销面
    poll_total_ms: u64,
    /// 单次 `poll` 最长耗时（毫秒）—— `§17.3`「诊断操作持续时间」的代理
    poll_max_ms: u64,
    /// 按需面是否被请求（不请求时下面两项注定为 0，不是「采不到」）
    thread_detail: bool,
    /// 线程状态分布：状态标签 → 点数（来自 `read_thread_info` 的枚举）
    thread_states: BTreeMap<String, usize>,
    /// 带 `thread_id` 维度的点数（每线程 CPU / 用户态 CPU）
    thread_cpu_points: usize,
}

impl Report {
    /// 把同一份事实交给机器可读出口（不是第二份计算，只是第二个出口）。
    #[must_use]
    fn value(&self) -> json::Value {
        let mut families = json::Map::new();
        for (label, (points, instances)) in &self.families {
            families.insert(
                (*label).to_string(),
                json::json!({ "points": points, "instances": instances }),
            );
        }
        let mut semantic = json::Map::new();
        for (name, count) in &self.semantic {
            semantic.insert(name.clone(), json::json!(count));
        }
        let mut states = json::Map::new();
        for (state, count) in &self.thread_states {
            states.insert(state.clone(), json::json!(count));
        }
        json::json!({
            "host_version": self.host,
            "host_major": self.major,
            "defaults": self.defaults,
            "rounds": self.rounds,
            "wall_ms": self.wall_ms,
            "polled_points": self.polled_points,
            "ledger_points": self.ledger_points,
            "dropped_points": self.dropped_points,
            "poll": {
                "count": self.poll_count,
                "total_ms": self.poll_total_ms,
                "max_ms": self.poll_max_ms,
            },
            "families": families,
            "semantic_types": semantic,
            "thread_detail": {
                "requested": self.thread_detail,
                "states": states,
                "per_thread_points": self.thread_cpu_points,
            },
            "missing_families": self.missing_families,
            "reasons": self.reasons,
            "verdict": if self.missing_families.is_empty() { "PASS" } else { "FAIL" },
        })
    }
}

/// 挂表时长降到 `u64` 毫秒（单次 `poll` 不可能跑到 `u128` 上限，取饱和值而不 panic）。
#[must_use]
fn ms(elapsed: std::time::Duration) -> u64 {
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}

fn run(opts: &Options) -> Result<Report, String> {
    // 候选必须由 `java -version` 实校：本机实测 `/usr/libexec/java_home -v 1.8` 会回
    // 一台 JRE（Applet Plugin），major 确实是 8 却没有 tools.jar——只看 major 就选错了宿主。
    let mut candidates = Vec::new();
    for home in &opts.java_homes {
        let java = home.join("bin").join("java");
        match probe_version(&java) {
            Ok(facts) => candidates.push(JavaInstallation::probe(home.clone(), java, facts)),
            Err(error) => eprintln!("候选 {} 实校失败（跳过）：{error}", home.display()),
        }
    }
    if candidates.is_empty() {
        return Err("没有一台候选 JDK 通过了 `java -version` 实校".to_string());
    }
    let installation = select_installation(&candidates, MIN_BRIDGE_JDK_MAJOR, true)
        .map_err(|error| format!("选不出可 attach 的桥宿主：{error}"))?;

    let mut classpath = vec![opts.classes.clone()];
    if let Some(tools) = &installation.tools_jar {
        classpath.push(tools.clone());
    }
    let spec = BridgeSpec::pipes_only(installation.clone(), MAIN_CLASS);
    let factory = ProcessFactory {
        spec,
        classpath,
        read_timeout: std::time::Duration::from_secs(10),
    };

    // 默认（冒烟）臂：六个定时组的间隔全压到 200 ms、抖动归零——默认 5 s/10 s 会让
    // 「十几轮」这个上界根本跑不完，慢组（MemoryPool / ClassLoading / BufferPool）就
    // 永远轮不到。这不是绕开 `§8.1`——生产默认间隔由 `sampling.rs` 的用例钉住，本件
    // 只求把九族在真 JVM 上各轮一遍。
    //
    // `--defaults` 臂反过来：一个覆盖都不加，连抖动都保留 `Jitter::default()`。POC-14
    // 的 B 臂要测的是「默认监控频率下的开销」（§17.2 B 臂、§17.3 指标项），那一臂的
    // 目标侧 CPU/GC/吞吐才是结论依据，这里只负责保证采集中断不会假装成采不到。
    let mut overrides = Vec::new();
    if !opts.defaults {
        for group in SamplingGroup::ALL {
            if !group.is_on_demand() {
                if let Ok(interval) = jpa_kernel::Duration::from_millis(200) {
                    overrides.push((group, interval));
                }
            }
        }
    }
    let config = JmxConfig {
        interval_overrides: overrides,
        jitter: if opts.defaults {
            Jitter::default()
        } else {
            Jitter::with_cap(jpa_kernel::Duration::ZERO)
        },
        // 按需面（缺陷 12 的实证臂）：不开这两个开关，本件永远测不到
        // `read_thread_info`——而计划 §Stage 4 对「状态计数」与「每线程 CPU」写明了产出。
        thread_detail: opts.thread_detail,
        thread_cpu_time: opts.thread_cpu,
        catalog: if opts.thread_cpu {
            jpa_collector_jmx::metrics::MetricCatalog::with_thread_detail()
        } else {
            jpa_collector_jmx::metrics::MetricCatalog::default()
        },
        // 冒烟只跑十几轮，陈旧窗口取默认即可：这里要验的是通配展开，不是断线语义
        //（断线语义在 `adapter.rs` 的 §13.4 用例里钉）。
        ..JmxConfig::default()
    };
    let adapter = JmxAdapter::new(std::sync::Arc::new(factory), config);
    let request = CollectionRequest::new(
        "live-smoke-1",
        ADAPTER,
        CollectionTarget::verified(opts.pid, JvmInstanceId::new()),
        CollectionScope::Metrics(Vec::new()),
        OnlineBudget::default(),
    )
    .map_err(|error| format!("请求构造失败：{error}"))?;

    let handle = adapter
        .start(&request)
        .map_err(|error| format!("start 失败：{error}"))?;
    let mut points: Vec<MetricPoint> = Vec::new();
    let mut rounds = 0_usize;
    let mut aborted: Option<String> = None;
    let began = std::time::Instant::now();
    let mut poll_count = 0_u64;
    let mut poll_total_ms = 0_u64;
    let mut poll_max_ms = 0_u64;
    for _ in 0..opts.rounds {
        std::thread::sleep(std::time::Duration::from_millis(opts.pause_ms));
        let at = std::time::Instant::now();
        let outcome = adapter.poll(&handle);
        let spent = ms(at.elapsed());
        poll_count = poll_count.saturating_add(1);
        poll_total_ms = poll_total_ms.saturating_add(spent);
        poll_max_ms = poll_max_ms.max(spent);
        match outcome {
            Ok(PollOutcome::Ready(batch)) => {
                rounds += 1;
                points.extend(batch.points.iter().cloned());
            }
            Ok(PollOutcome::Pending) => {}
            Ok(other) => {
                aborted = Some(format!("出现了非预期轮次结果：{other:?}"));
                break;
            }
            Err(error) => {
                aborted = Some(format!("poll 失败：{error}"));
                break;
            }
        }
    }
    let wall_ms = ms(began.elapsed());
    let polled_points = points.len();
    let stopped = adapter
        .stop(&handle)
        .map_err(|error| format!("stop 失败：{error}"))?;
    if let Some(error) = aborted {
        return Err(error);
    }

    // `mbean` 属性是归一器写进去的真实 ObjectName；`classify` 与请求侧同源，
    // 所以这里数出来的实例数就是桥真的展开出来的实例数（不是 Rust 侧猜的）。
    let mut families: BTreeMap<&'static str, (usize, usize)> = BTreeMap::new();
    let mut seen: BTreeMap<&'static str, BTreeSet<String>> = BTreeMap::new();
    let mut semantic: BTreeMap<String, usize> = BTreeMap::new();
    let mut thread_states: BTreeMap<String, usize> = BTreeMap::new();
    let mut thread_cpu_points = 0_usize;
    for point in &points {
        let Some(name) = point.attributes.get("mbean") else {
            continue;
        };
        let Some(key) = MBeanKey::classify(name) else {
            continue;
        };
        let label = key.pattern();
        families.entry(label).or_default().0 += 1;
        seen.entry(label).or_default().insert(name.clone());
        *semantic
            .entry(
                point
                    .attributes
                    .get("semantic_type")
                    .cloned()
                    .unwrap_or_default(),
            )
            .or_default() += 1;
        // 按需面的两个出口都靠维度属性识别，且**互斥**：每线程点也带 `state`（同一次
        // 枚举既给了 CPU 值也给了状态），两边都计会把状态分布数成大于线程总数的量。
        if point.attributes.contains_key("thread_id") {
            thread_cpu_points += 1;
        } else if let Some(state) = point.attributes.get("state") {
            *thread_states.entry(state.clone()).or_default() += 1;
        }
    }
    for (label, names) in &seen {
        if let Some(cell) = families.get_mut(label) {
            cell.1 = names.len();
        }
    }
    let missing_families = FAMILIES
        .iter()
        .filter(|(_, keys)| !keys.iter().any(|key| families.contains_key(key.pattern())))
        .map(|(name, _)| *name)
        .collect();

    Ok(Report {
        host: installation.facts.raw_version.clone(),
        major: installation.facts.major,
        rounds,
        families,
        semantic,
        missing_families,
        reasons: stopped.completeness.reasons.clone(),
        dropped_points: stopped.dropped.points,
        defaults: opts.defaults,
        wall_ms,
        polled_points,
        ledger_points: stopped.points.len(),
        poll_count,
        poll_total_ms,
        poll_max_ms,
        thread_detail: opts.thread_detail || opts.thread_cpu,
        thread_states,
        thread_cpu_points,
    })
}

fn print(report: &Report) {
    println!("桥宿主：{}（major {}）", report.host, report.major);
    println!(
        "轮次：{} 轮（{}，挂表 {} ms）",
        report.rounds,
        if report.defaults {
            "§8.1 默认间隔"
        } else {
            "200 ms 压间隔"
        },
        report.wall_ms
    );
    println!(
        "poll 开销：{} 次 / 合计 {} ms / 单次最长 {} ms",
        report.poll_count, report.poll_total_ms, report.poll_max_ms
    );
    println!(
        "点数：逐轮交回 {}，累计台账 {}",
        report.polled_points, report.ledger_points
    );
    println!("\n九族实采（族 → 点数 / 不同实例数）：");
    for key in MBeanKey::ALL {
        let label = key.pattern();
        match report.families.get(label) {
            Some((points, instances)) => {
                println!("  {label:<40} {points:>4} 点 / {instances:>3} 实例");
            }
            None => println!("  {label:<40}    0 点 /   0 实例  ← 未采到"),
        }
    }
    println!("\n语义标签 → 点数：");
    for (name, count) in &report.semantic {
        println!("  {name:<22} {count:>4}");
    }
    println!(
        "\n按需面（thread_detail={}）：状态分布 {:?}，每线程点 {} 个",
        report.thread_detail, report.thread_states, report.thread_cpu_points
    );
    if report.thread_detail && report.thread_states.is_empty() {
        // 开了关而一个状态点也没有，就不能让报告把「线程详情」当成一个已交付项：
        // 要么链断了，要么目标禁了枚举——两者都是 FAIL 而不是 0。
        println!("  ⚠ 开了按需面却没拿到任何状态点：查披露理由里的 #thread-detail 条目");
    }
    println!("\n丢弃点数：{}", report.dropped_points);
    println!("披露理由（{} 条）：", report.reasons.len());
    for reason in &report.reasons {
        println!("  - {reason}");
    }
}
