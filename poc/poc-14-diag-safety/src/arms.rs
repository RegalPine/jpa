//! 四臂的判据与实证。
//!
//! 每条判据都带**证据原文**（数字或片段），不写「看起来正常」。判据失败时报告里
//! 必须能直接指出是哪个数不对，否则复跑无从下手（`JPA-07-009 §5.2`）。

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::agent::{self, Plan, Run};
use crate::jdk::Jdk;
use crate::wire;

/// FLAG_COARSE_CLOCK：置位意味着 agent 退化到秒级墙上钟（时刻可测 ≠ 时刻可关联）。
const FLAG_COARSE_CLOCK: u16 = 0x0002;
/// BYE reason = 2 = `AgentBye::TargetExiting`。
const BYE_TARGET_EXITING: u8 = 2;

#[derive(serde::Serialize)]
pub struct Check {
    pub name: String,
    pub ok: bool,
    pub evidence: String,
}

#[derive(serde::Serialize, Clone, Copy)]
pub struct Sample {
    pub wall_ms: Option<u64>,
    pub user_ms: Option<u64>,
    pub sys_ms: Option<u64>,
    pub maxrss_bytes: Option<u64>,
    pub inner_ns: Option<u64>,
    pub busy_calls: Option<u64>,
    pub records: usize,
    pub dropped: Option<u64>,
    pub overflow: Option<u64>,
    pub tracked: Option<u64>,
    pub java_rc: Option<i32>,
    pub java_killed: bool,
}

impl Sample {
    fn of(run: &Run) -> Self {
        Self {
            wall_ms: run.counter("wall_ms"),
            user_ms: run.counter("user_ms"),
            sys_ms: run.counter("sys_ms"),
            maxrss_bytes: run.counter("maxrss_bytes"),
            inner_ns: stdout_field(&run.target_stdout, "innerNs"),
            busy_calls: stdout_field(&run.target_stdout, "busyCalls"),
            records: run.session.records.len(),
            dropped: run.session.discard.map(|d| d.dropped_total),
            overflow: run.session.discard.map(|d| d.overflow_total),
            tracked: run.counter("tracked"),
            java_rc: run.java_rc,
            java_killed: run.java_killed,
        }
    }

    fn complete(&self) -> bool {
        self.wall_ms.is_some() && self.maxrss_bytes.is_some() && self.inner_ns.is_some()
    }
}

/// 中位数。奇数取中间，偶数取中间两个的均值（都是整数毫秒/字节，不担心精度）。
fn median(values: &[Option<u64>]) -> Option<u64> {
    let mut v: Vec<u64> = values.iter().filter_map(|x| *x).collect();
    if v.is_empty() {
        return None;
    }
    v.sort_unstable();
    let mid = v.len() / 2;
    if v.len() % 2 == 1 {
        Some(v[mid])
    } else {
        Some((v[mid - 1] + v[mid]) / 2)
    }
}

#[derive(serde::Serialize)]
pub struct Verdict {
    pub arm: String,
    pub checks: Vec<Check>,
    pub run: Option<Run>,
    /// 多次重复的原始样本（只有计时臂会填）。单跑的数字**不得**直接入档，
    /// 本轮实测同一个命中臂两跑的 innerNs 差了 1.3 倍、与不命中臂的差值更是
    /// 在 3.8 ms 与 53.8 ms 之间跳，所以取中位数并把离散度本身做成判据。
    #[serde(default)]
    pub samples: Vec<Sample>,
    #[serde(default)]
    pub median_wall_ms: Option<u64>,
    #[serde(default)]
    pub median_inner_ns: Option<u64>,
    #[serde(default)]
    pub median_maxrss_bytes: Option<u64>,
}

impl Verdict {
    fn new(arm: &str) -> Self {
        Self {
            arm: arm.to_string(),
            checks: Vec::new(),
            run: None,
            samples: Vec::new(),
            median_wall_ms: None,
            median_inner_ns: None,
            median_maxrss_bytes: None,
        }
    }

    fn add(&mut self, name: &str, ok: bool, evidence: impl Into<String>) {
        self.checks.push(Check {
            name: name.to_string(),
            ok,
            evidence: evidence.into(),
        });
    }

    pub fn passed(&self) -> bool {
        !self.checks.is_empty() && self.checks.iter().all(|c| c.ok)
    }
}

/// E1：预装载 + `javac -g` 的类必须真的产出方法事件。
pub fn e1(jdk: &Jdk, plan: &Plan, out_dir: &Path) -> Result<Verdict, String> {
    let run = agent::run_preload(jdk, plan, out_dir, Duration::from_secs(60))?;
    let mut v = Verdict::new("E1-preload-g");
    let s = &run.session;
    let (enter, exit, exc) = s.kind_counts();
    let tracked = run.counter("tracked");
    let pending = run.counter("pending");
    let unsupported = run.counter("unsupported");
    let not_ready = run.counter("not_ready");

    v.add(
        "accepted",
        run.accepted,
        format!("accepted={}", run.accepted),
    );
    v.add(
        "hello_1_0",
        s.hello
            .as_ref()
            .is_some_and(|h| h.major == 1 && h.minor == 0),
        format!(
            "{:?}",
            s.hello
                .as_ref()
                .map(|h| (h.major, h.minor, h.caps, h.ring_events))
        ),
    );
    v.add(
        "probe_resolved_tracked_1",
        tracked == Some(1),
        format!("tracked={tracked:?} pending={pending:?} unsupported={unsupported:?}"),
    );
    v.add(
        "probe_resolved_pending_0",
        pending == Some(0),
        format!("pending={pending:?} not_ready={not_ready:?}"),
    );
    v.add(
        "batch_frames_ge_1",
        s.batch_frames >= 1,
        format!(
            "batch_frames={} records={}",
            s.batch_frames,
            s.records.len()
        ),
    );
    v.add(
        "records_ge_1",
        !s.records.is_empty(),
        format!("records={}", s.records.len()),
    );
    // 在途的最后一条 ENTER 允许没有配对 EXIT（停止时留在暂存块里，已如实计入丢弃）。
    v.add(
        "enter_exit_paired",
        enter > 0 && (enter == exit || enter == exit + 1),
        format!("enter={enter} exit={exit} exception={exc}"),
    );
    v.add(
        "method_id_is_issued_id",
        s.records.iter().all(|r| r.method_id == agent::PROBE_ID),
        format!(
            "distinct_method_ids={:?}",
            s.records
                .iter()
                .map(|r| r.method_id)
                .collect::<std::collections::BTreeSet<_>>()
        ),
    );
    v.add(
        "thread_id_non_zero",
        s.records.iter().all(|r| r.thread_id >= 1),
        format!(
            "distinct_thread_ids={:?}",
            s.records.iter().map(|r| r.thread_id).collect::<Vec<_>>()
        ),
    );
    v.add(
        "same_thread_monotonic",
        s.same_thread_monotonic(),
        format!("records={}", s.records.len()),
    );
    v.add(
        "pad_and_reserved_clean",
        s.records.iter().all(|r| !r.pad_or_reserved_dirty),
        format!(
            "dirty={}",
            s.records.iter().filter(|r| r.pad_or_reserved_dirty).count()
        ),
    );
    v.add(
        "coarse_clock_not_set",
        s.records.iter().all(|r| r.flags & FLAG_COARSE_CLOCK == 0),
        format!(
            "distinct_flags={:?}",
            s.records
                .iter()
                .map(|r| r.flags)
                .collect::<std::collections::BTreeSet<_>>()
        ),
    );
    v.add(
        "depth_zero_for_leaf_fixture",
        s.records.iter().all(|r| r.depth == 0),
        format!(
            "distinct_depths={:?}",
            s.records
                .iter()
                .map(|r| r.depth)
                .collect::<std::collections::BTreeSet<_>>()
        ),
    );
    v.add(
        "no_protocol_violations",
        s.violations.is_empty(),
        format!("violations={:?}", s.violations),
    );
    v.add(
        "bye_target_exiting",
        s.bye_reason == Some(BYE_TARGET_EXITING),
        format!("bye={:?} frames={:?}", s.bye_reason, count_frames(s)),
    );
    // 台账对账：夹具只追踪 `work`，忙等段跑的是未被追踪的 `tick`，于是
    // 「解出的记录数 == 2 × 调用次数」可以直接核。这一句本身就是零丢失的证据。
    //
    // DISCARD **不得要求一定存在**：agent 侧的裁定是「一条都没丢也不制造帧」
    // （`jvmti_agent.c` 的 flusher：只在 `g_dropped > 0 || g_staged > 0` 时发），
    // 本轮实测 JDK 21 发了 1 帧而 JDK 8 一帧没发——两者都是合法结局。
    // 因此收到 DISCARD 时它的台账必须为零，没收到时不去猜测。
    v.add(
        "zero_loss_ledger_reconciles",
        s.records.len() == 2 * plan.calls
            && s.discard
                .is_none_or(|d| d.dropped_total == 0 && d.overflow_total == 0),
        format!(
            "records={} expected={} discard={:?}",
            s.records.len(),
            2 * plan.calls,
            s.discard
        ),
    );
    v.add(
        "target_exited_cleanly",
        run.java_rc == Some(0) && !run.java_killed,
        format!(
            "java_rc={:?} killed={} stdout={:?}",
            run.java_rc,
            run.java_killed,
            run.target_stdout.trim()
        ),
    );
    v.add(
        "selfreport_matches_calls",
        stdout_field(&run.target_stdout, "calls") == Some(plan.calls as u64)
            && stdout_field(&run.target_stdout, "busyMs") == Some(plan.busy_ms),
        format!(
            "{:?} vs calls={} busyMs={}",
            run.target_stdout.trim(),
            plan.calls,
            plan.busy_ms
        ),
    );
    v.run = Some(run);
    Ok(v)
}

/// E2：`javac -g:none` 的类必须显式判 UNSUPPORTED，且**不得有任何记录冒充**。
pub fn e2(jdk: &Jdk, plan: &Plan, out_dir: &Path) -> Result<Verdict, String> {
    let run = agent::run_preload(jdk, plan, out_dir, Duration::from_secs(60))?;
    let mut v = Verdict::new("E2-preload-no-g");
    let s = &run.session;
    v.add(
        "accepted",
        run.accepted,
        format!("accepted={}", run.accepted),
    );
    v.add(
        "unsupported_1",
        run.counter("unsupported") == Some(1),
        format!(
            "unsupported={:?} tracked={:?} pending={:?}",
            run.counter("unsupported"),
            run.counter("tracked"),
            run.counter("pending")
        ),
    );
    v.add(
        "tracked_0",
        run.counter("tracked") == Some(0),
        format!("tracked={:?}", run.counter("tracked")),
    );
    v.add(
        "zero_records_no_imitation",
        s.records.is_empty() && s.batch_frames == 0,
        format!(
            "batch_frames={} records={}",
            s.batch_frames,
            s.records.len()
        ),
    );
    v.add(
        "no_protocol_violations",
        s.violations.is_empty(),
        format!("violations={:?}", s.violations),
    );
    v.add(
        "target_exited_cleanly",
        run.java_rc == Some(0) && !run.java_killed,
        format!("java_rc={:?} killed={}", run.java_rc, run.java_killed),
    );
    v.add(
        "declares_absent_line_numbers",
        run.agent_stderr.contains("LineNumberTable") || run.agent_stderr.contains("phase=final"),
        format!(
            "stderr 末段={:?}",
            run.agent_stderr.lines().next_back().unwrap_or("").trim()
        ),
    );
    v.run = Some(run);
    Ok(v)
}

/// E3：动态 attach。期望结果是「被 phase 限制挡住 + 目标 JVM 存活」，
/// 而不是「装上了」——装不上是本轮实测出的平台事实（D-210）。
pub fn e3(jdk: &Jdk, plan: &Plan, out_dir: &Path) -> Result<Verdict, String> {
    if !jdk.has_jcmd() {
        return Err("本机 JDK 无 jcmd".to_string());
    }
    let run = agent::run_attach(jdk, plan, out_dir, Duration::from_secs(60))?;
    let mut v = Verdict::new("E3-dynamic-attach");
    let s = &run.session;
    let blocked = run.jcmd_rc != Some(0) || !run.accepted;
    v.add(
        "attach_outcome_recorded",
        run.jcmd_rc.is_some() && !run.jcmd_out.is_empty(),
        format!("jcmd_rc={:?} out={:?}", run.jcmd_rc, run.jcmd_out.trim()),
    );
    v.add(
        "capability_blocked_or_hello",
        blocked || s.hello.is_some(),
        format!(
            "blocked={blocked} accepted={} hello={}",
            run.accepted,
            s.hello.is_some()
        ),
    );
    v.add(
        "reason_is_readable",
        // 三种可读原因都算成立，而且它们说的是不同的事：
        // ① agent 装了但能力被 phase 挡住（JDK 21 实测）；② options 非法；
        // ③ **jcmd 通道本身不存在**——JDK 8 没有 `JVMTI.agent_load` 诊断命令（本轮实测
        // `Unknown diagnostic command`），产品侧的动态装载走的是 Attach API，不走 jcmd。
        run.jcmd_out.contains("Unknown diagnostic command")
            || run.agent_stderr.contains("AddCapabilities")
            || run.agent_stderr.contains("options 非法")
            || s.hello.is_some(),
        format!(
            "jcmd 输出={:?}；stderr 命中={:?}",
            run.jcmd_out.trim(),
            run.agent_stderr
                .lines()
                .filter(|l| l.contains("[jpa-agent]"))
                .collect::<Vec<_>>()
        ),
    );
    // 这一条是安全底线：装载失败**绝不**能把目标 JVM 带崩。
    v.add(
        "target_jvm_survives",
        run.java_rc == Some(0) && !run.java_killed,
        format!(
            "java_rc={:?} killed={} stdout={:?}",
            run.java_rc,
            run.java_killed,
            run.target_stdout.trim()
        ),
    );
    v.add(
        "no_fabricated_events",
        s.records.is_empty() || run.accepted,
        format!("records={} accepted={}", s.records.len(), run.accepted),
    );
    v.run = Some(run);
    Ok(v)
}

/// cost：同一负载三跑（无 agent / 探针不命中 / 探针命中），出墙钟与峰值驻留。
///
/// 这一臂**不下任何「可上生产」的结论**——§17.6 禁止无测量结果宣称适合生产，
/// 而这里的数字只覆盖一个夹具、一台机器、一个 JDK。判据只有「数字真拿到了 +
/// 三臂的负载确实相同」。
///
/// # 为什么三臂都要先忙等 `COST_BUSY_MS`
///
/// 第一版让命中臂直接开跑，结果 `tracked=0 resolve_retries=1`：10 万次调用只跑
/// 约 0.1 s，补扫窗口（100 ms）来不及，于是「命中臂」根本没命中，三臂对比不成立。
/// 忙等段跑的是未被追踪的 `tick()`，它把解算窗口放在**被计量区间之外**，三臂共有，
/// 因此既让命中臂真命中，又不污染 innerNs。
///
/// # 为什么每臂要跑 `reps` 次
///
/// 单跑不可信：同一个命中臂两跑的 innerNs 分别是 94.7 ms 与 124.7 ms，而「命中减
/// 不命中」这个增量本身在 3.8 ms 与 53.8 ms 之间跳（分层编译何时触发不受我们控制）。
/// 所以这里取中位数入档，并把「样本之间的离散度」本身做成判据。
pub fn cost(
    jdk: &Jdk,
    plan: &Plan,
    out_dir: &Path,
    calls: usize,
    reps: usize,
) -> Result<Vec<Verdict>, String> {
    let reps = reps.max(1);
    let mut out = Vec::new();
    for (label, with_agent, hit) in [
        ("cost-baseline", false, true),
        ("cost-probe-miss", true, false),
        ("cost-probe-hit", true, true),
    ] {
        // 不命中臂的类名必须能过 options 校验（非空、可归一），但不能被加载：
        // 它把「方法事件模式开着但追踪集为空」这一形态单独隔离出来，
        // 于是命中臂的增量里不再混着事件模式本身的全局开销。
        let probe_class = if hit {
            plan.probe_class.clone()
        } else {
            "PocNoSuchClass".to_string()
        };
        let p = Plan {
            agent_dylib: plan.agent_dylib.clone(),
            class_dir: plan.class_dir.clone(),
            main_class: plan.main_class.clone(),
            probe_class,
            probe_name: plan.probe_name.clone(),
            probe_sig: plan.probe_sig.clone(),
            calls,
            busy_ms: COST_BUSY_MS,
            // 预热四分之一轮：把 `work()` 的 OSR/C2 编译撑出计时区，三臂同受，
            // 不会因此把「命中增量」洗掉（编译前的解释执行三臂本来一样付）。
            warm_calls: (calls / 4).max(1),
        };
        let mut runs = Vec::with_capacity(reps);
        for rep in 0..reps {
            // 每次重复都有自己的 `time-*.txt` / `java-*.out`，否则前一份证据会被覆写。
            let tag = format!("{label}-{rep}");
            runs.push(timed_run(jdk, &p, out_dir, &tag, with_agent)?);
        }
        let samples: Vec<Sample> = runs.iter().map(Sample::of).collect();
        let mut v = Verdict::new(label);
        v.median_wall_ms = median(&samples.iter().map(|s| s.wall_ms).collect::<Vec<_>>());
        v.median_inner_ns = median(&samples.iter().map(|s| s.inner_ns).collect::<Vec<_>>());
        v.median_maxrss_bytes = median(&samples.iter().map(|s| s.maxrss_bytes).collect::<Vec<_>>());
        v.add(
            "numbers_obtained",
            samples.iter().all(Sample::complete),
            format!(
                "samples={:?}",
                samples
                    .iter()
                    .map(|s| (s.wall_ms, s.inner_ns, s.maxrss_bytes))
                    .collect::<Vec<_>>()
            ),
        );
        v.add(
            "target_exited_cleanly",
            samples
                .iter()
                .all(|s| s.java_rc == Some(0) && !s.java_killed),
            format!(
                "rc={:?}",
                samples
                    .iter()
                    .map(|s| (s.java_rc, s.java_killed))
                    .collect::<Vec<_>>()
            ),
        );
        v.add(
            "selfreport_matches_calls",
            runs.iter().all(|r| {
                stdout_field(&r.target_stdout, "calls") == Some(calls as u64)
                    && stdout_field(&r.target_stdout, "busyMs") == Some(COST_BUSY_MS)
                    && stdout_field(&r.target_stdout, "warmCalls") == Some(p.warm_calls as u64)
            }),
            format!(
                "calls={:?} busyMs={:?} warmCalls={:?}",
                runs.iter()
                    .map(|r| stdout_field(&r.target_stdout, "calls"))
                    .collect::<Vec<_>>(),
                runs.iter()
                    .map(|r| stdout_field(&r.target_stdout, "busyMs"))
                    .collect::<Vec<_>>(),
                runs.iter()
                    .map(|r| stdout_field(&r.target_stdout, "warmCalls"))
                    .collect::<Vec<_>>()
            ),
        );
        // 公平性反证：三臂的忙等段都得真跑到（否则「相同负载」这句不成立）。
        v.add(
            "busy_in_actually_ran",
            samples.iter().all(|s| s.busy_calls.unwrap_or(0) > 0),
            format!(
                "busyCalls={:?}",
                samples.iter().map(|s| s.busy_calls).collect::<Vec<_>>()
            ),
        );
        // 离散度：中位数必须有**多数样本**支撑（|s - med| ≤ med/2 的样本数 ≥ (n+1)/2）。
        // 为什么不用「max ≤ 2×min」：本轮实测 JDK 8 基线臂三样本 [9.97, 9.15, 27.98] ms
        // ——一次机器噪声（Rosetta + 抢核）就能把严格版判红，而我们入档的是中位数，
        // 判据要护的是「中位数代表不了这组数」（双峰），不是「有一次跑飞」。
        // 这一条仍然**只披露不掩盖**：判红了就得加大 --reps 重跑，而不是挑好看的数。
        let inner_vals: Vec<u64> = samples.iter().filter_map(|s| s.inner_ns).collect();
        let med = v.median_inner_ns.unwrap_or(0);
        let supported = inner_vals
            .iter()
            .filter(|x| med > 0 && **x >= med / 2 && **x <= med + med / 2)
            .count();
        let need = samples.len().div_ceil(2);
        v.add(
            "median_supported_by_majority",
            med > 0 && supported >= need,
            format!(
                "inner_ns={inner_vals:?} 中位数={med} 支撑样本={supported}/{need} min={:?} max={:?}",
                inner_vals.iter().min().copied().unwrap_or(0),
                inner_vals.iter().max().copied().unwrap_or(0)
            ),
        );
        // 命中臂必须是被计量的循环**之前**就已解算，否则测的是「没命中」的开销。
        // 基线臂没有 agent，自报账目根本不存在，这一条只能对「装了 agent 且命中」的臂成立。
        if with_agent && hit {
            v.add(
                "probe_resolved_before_measured_loop",
                samples.iter().all(|s| s.tracked == Some(1)),
                format!(
                    "tracked={:?} resolve_retries 末样本={:?}",
                    samples.iter().map(|s| s.tracked).collect::<Vec<_>>(),
                    runs.last().and_then(|r| r.counter("resolve_retries"))
                ),
            );
            // 成本数字只有在「每条事件都真被交出来」时才能入档：否则测的是
            // 「丢弃路径」的速度，不是「方法追踪」的速度。预热轮同样会被追踪，
            // 所以期望值是 `2 × (calls + warm_calls)`，不是 `2 × calls`。
            let expect_records = 2 * (calls + p.warm_calls);
            v.add(
                "every_event_delivered",
                samples.iter().all(|s| {
                    s.records == expect_records
                        && s.dropped.is_none_or(|d| d == 0)
                        && s.overflow.is_none_or(|d| d == 0)
                }),
                format!(
                    "records={:?} expected={} dropped={:?} overflow={:?}",
                    samples.iter().map(|s| s.records).collect::<Vec<_>>(),
                    expect_records,
                    samples.iter().map(|s| s.dropped).collect::<Vec<_>>(),
                    samples.iter().map(|s| s.overflow).collect::<Vec<_>>()
                ),
            );
        }
        if with_agent && !hit {
            v.add(
                "probe_never_resolved",
                samples.iter().all(|s| s.tracked == Some(0)),
                format!(
                    "tracked={:?}",
                    samples.iter().map(|s| s.tracked).collect::<Vec<_>>()
                ),
            );
        }
        v.samples = samples;
        v.run = runs.pop();
        out.push(v);
    }
    Ok(out)
}

/// 三臂共用的忙等窗口（给 agent 补扫留解算窗口，同时被排除在 innerNs 之外）。
const COST_BUSY_MS: u64 = 400;

/// 从目标自报行 `SELFREPORT k=v k=v ...` 里取一个数值字段。
fn stdout_field(text: &str, key: &str) -> Option<u64> {
    let needle = format!("{key}=");
    text.split_whitespace()
        .find_map(|tok| tok.strip_prefix(needle.as_str()))
        .and_then(|v| v.parse().ok())
}

/// 用 `/usr/bin/time -l` 包住目标，取真实墙钟与峰值驻留。
///
/// 注意 `ru_maxrss` 是**单调高水位**而不是合计，所以三跑各自报各自的峰值，
/// 不做跨臂相加（同 §6 的测量纪律）。
fn timed_run(
    jdk: &Jdk,
    plan: &Plan,
    out_dir: &Path,
    tag: &str,
    with_agent: bool,
) -> Result<Run, String> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let opts = agent::options(port, plan);
    let (out_path, err_path) = (
        out_dir.join(format!("java-{tag}.out")),
        out_dir.join(format!("java-{tag}.err")),
    );
    let time_path = out_dir.join(format!("time-{tag}.txt"));
    let mut cmd = Command::new("/usr/bin/time");
    cmd.arg("-l").arg("-o").arg(&time_path);
    cmd.arg(jdk.java());
    if with_agent {
        cmd.arg(format!(
            "-agentpath:{}={}",
            plan.agent_dylib.display(),
            opts
        ));
    }
    cmd.arg("-cp")
        .arg(&plan.class_dir)
        .arg(&plan.main_class)
        .arg(plan.calls.to_string())
        .arg(plan.busy_ms.to_string())
        .arg(plan.warm_calls.to_string())
        .stdout(Stdio::from(
            std::fs::File::create(&out_path).map_err(|e| e.to_string())?,
        ))
        .stderr(Stdio::from(
            std::fs::File::create(&err_path).map_err(|e| e.to_string())?,
        ));
    let started = Instant::now();
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("起 /usr/bin/time 失败：{e}"))?;
    // 不命中臂也可能永远连不上（agent 装载了但探针没解算）：给它一个短窗口即可。
    let drain_deadline = started + Duration::from_secs(90);
    let mut stream = None;
    let mut accepted = false;
    while Instant::now() < drain_deadline {
        match listener.accept() {
            Ok((s, _)) => {
                accepted = true;
                stream = Some(s);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if child.try_wait().ok().flatten().is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(format!("accept 失败：{e}")),
        }
    }
    let session = match stream {
        Some(mut s) => wire::read_session(&mut s, drain_deadline, Duration::from_millis(300)),
        None => wire::Session::default(),
    };
    let java_rc = loop {
        if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
            break st.code();
        }
        if Instant::now() >= drain_deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let java_killed = java_rc.is_none();
    let target_stdout = std::fs::read_to_string(&out_path).unwrap_or_default();
    let mut agent_stderr = std::fs::read_to_string(&err_path).unwrap_or_default();
    let timing = std::fs::read_to_string(&time_path).unwrap_or_default();
    // 把 `real` 与 `maximum resident set size` 折进 account，复用同一个取数口。
    let mut account = agent::parse_account(&agent_stderr);
    account.insert("timing".to_string(), parse_time_output(&timing));
    if !agent_stderr.contains("phase=") {
        agent_stderr.push_str(&timing);
    }
    Ok(Run {
        mode: "timed".into(),
        java_rc,
        java_killed,
        target_stdout,
        agent_stderr,
        account,
        jcmd_rc: None,
        jcmd_out: String::new(),
        session,
        accepted,
        elapsed_ms: started.elapsed().as_millis() as u64,
        timing,
    })
}

/// 解析 macOS `/usr/bin/time -l` 的输出。
///
/// 它是「**值在前、标签在后**」且一行可以挤多个字段（GNU time 的 `-v` 正好相反），
/// 所以只能按 token 流读：一个数字 + 它后面直到下一个数字之前的所有 token = 一个字段。
/// 上一版直接 `strip_prefix("real ")` 永远抽不到→ `wall_ms=None`（本轮实测踩到的）。
///
/// ```text
///         0.03 real         0.03 user         0.00 sys
///             46546944  maximum resident set size
/// ```
fn parse_time_output(text: &str) -> BTreeMap<String, String> {
    let mut numbers: BTreeMap<String, String> = Default::default();
    let mut pending: Option<(&str, Vec<&str>)> = None;
    for tok in text.split_whitespace() {
        if is_number(tok) {
            if let Some((value, label)) = pending.take() {
                insert_timing(&mut numbers, value, &label);
            }
            pending = Some((tok, Vec::new()));
        } else if let Some(p) = pending.as_mut() {
            p.1.push(tok);
        }
    }
    if let Some((value, label)) = pending {
        insert_timing(&mut numbers, value, &label);
    }
    numbers
}

fn is_number(tok: &str) -> bool {
    tok.parse::<f64>().is_ok()
}

/// 只取本项目要入账的四个字段；其余字段丢弃但不报错，以免 `time` 改版时静默改名。
fn insert_timing(numbers: &mut BTreeMap<String, String>, value: &str, label: &[&str]) {
    let label = label.join(" ");
    let seconds = |v: &str| v.parse::<f64>().ok().map(|f| (f * 1000.0).round() as u64);
    match label.as_str() {
        "real" => {
            if let Some(ms) = seconds(value) {
                numbers.insert("wall_ms".into(), ms.to_string());
            }
        }
        "user" => {
            if let Some(ms) = seconds(value) {
                numbers.insert("user_ms".into(), ms.to_string());
            }
        }
        "sys" => {
            if let Some(ms) = seconds(value) {
                numbers.insert("sys_ms".into(), ms.to_string());
            }
        }
        "maximum resident set size" => {
            numbers.insert("maxrss_bytes".into(), value.to_string());
        }
        _ => {}
    }
}

fn count_frames(s: &wire::Session) -> (usize, usize, usize) {
    (s.batch_frames, s.discard_frames, s.cancel_ack_frames)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// macOS `time -l` 的真机形状（本轮实测拓下）：值在前、一行挤三个字段。
    #[test]
    fn parses_bsd_time_dash_l_shape() {
        let text = "        0.03 real         0.03 user         0.00 sys\n\
            46546944  maximum resident set size\n\
                   0  average shared memory size\n\
                3934  page reclaims\n\
                   0  block input operations\n";
        let n = parse_time_output(text);
        assert_eq!(n.get("wall_ms").map(String::as_str), Some("30"));
        assert_eq!(n.get("maxrss_bytes").map(String::as_str), Some("46546944"));
        assert_eq!(n.get("user_ms").map(String::as_str), Some("30"));
        assert_eq!(n.get("sys_ms").map(String::as_str), Some("0"));
        // 其余字段不得被当成 ours。
        assert!(!n.contains_key("average shared memory size"));
        assert!(!n.contains_key("page reclaims"));
    }

    /// 反证：标签在前的 GNU 形状不得被误读成「拿到了正确的数字」。
    #[test]
    fn gnu_style_label_first_yields_no_numbers() {
        let n = parse_time_output("real\t0.03\nmaximum resident set size\t46546944\n");
        assert_eq!(
            n.get("wall_ms"),
            None,
            "标签在前时数字被归到了上一个标签下，不得假装拿到了：{:?}",
            n
        );
        // 即便错位产出了 maxrss 键，它的值也不是合法字节数→ `counter()` 会返回 None，
        // 判据因此变红而不是拿一个假数字入账（这就是不猜默认值的价值）。
        assert_eq!(n.get("maxrss_bytes").map(String::as_str), Some("0.03"));
    }

    #[test]
    fn empty_or_junk_timing_yields_no_numbers() {
        assert!(parse_time_output("").is_empty());
        assert!(parse_time_output("time: command not found\n").is_empty());
    }

    #[test]
    fn median_uses_middle_of_sorted_samples() {
        assert_eq!(median(&[Some(3), Some(1), Some(2)]), Some(2));
        // 偶数个取中间两个的均值；None 不参与（少一个样本不能把中位数变成 None）。
        assert_eq!(median(&[Some(10), None, Some(20), Some(30)]), Some(20));
        assert_eq!(median(&[None, None]), None);
        assert_eq!(median(&[]), None);
    }

    #[test]
    fn selfreport_fields_are_extractable() {
        let line = "SELFREPORT calls=100000 busyMs=400 busyCalls=8192 innerNs=74231 innerAcc=0";
        assert_eq!(stdout_field(line, "calls"), Some(100_000));
        assert_eq!(stdout_field(line, "busyCalls"), Some(8192));
        assert_eq!(stdout_field(line, "innerNs"), Some(74231));
        assert_eq!(stdout_field(line, "missing"), None);
        // 前缀不得误命中（`acc=` 不能被 `a` 之外的另一个 `acc` 字段抢走）。
        assert_eq!(stdout_field(line, "busyMs"), Some(400));
    }
}
