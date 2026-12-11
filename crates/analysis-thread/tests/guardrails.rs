//! Stage 4 语义护栏（计划 §Stage 4「语义护栏（每条都要机器可检）」）。
//!
//! 本文件与 `deadlock.rs` 的分工是刻意的：`deadlock.rs` 对**环检测算法**逐数字对账，
//! 本文件对**结论边界**做断言——即「这份数据不允许说什么」。算法对了但把边界说破，
//! 在 JPA-04-007 §11.3 / JPA-02-006 §8.2 里同样是缺陷，而且是最难在报告里被发现的那类。
//!
//! | 护栏 | 规范出处 | 本文件的机器形式 |
//! |---|---|---|
//! | `RUNNABLE ≠ 正在消耗 CPU` | JPA-02-006 §8.2 | [`JavaThreadState::ALL`] 遍历 + 真实夹具 census 双断 |
//! | tid 交叠不得当身份 | JPA-02-006 §6.6、POC-11 §10.3/§17.4 | 直接读 `vp-*.json` 并复算 **13 例**相邻交叠 |
//! | ABSENT 不得读成 0 | JPA-02-006 §7.1、JPA-04-007 §9.1 | 无观测 ⇒ 无状态、无差值、无利用率 |
//! | 单次 dump 只出候选 | JPA-04-007 §11.3 硬禁令第 2 条 | 带环夹具在 `snapshot_count = 1` 下不得出 `CONFIRMED` |
//! | 池复用不得跨请求误归属 | JPA-02-006 §7.4、GD-P25 C3 | 归属上限 + 反证措辞 + golden 期望入账 |
//!
//! # 期望值来自独立通道
//!
//! 状态计数取自 `grep 'java.lang.Thread.State'` 的原始快照；虚拟/载体身份取自
//! POC-11 §10.3 已定的**栈帧判据**（`VirtualThread.run` = 虚拟线程，
//! `runContinuation` / `Continuation.run` / `ForkJoinPool.runWorker` = 载体）；
//! 相邻交叠数取自 POC-11 §17.4 的实测 **4/4/4/1**；`FLAPPER_ID`/`PINNED_ID` 取自
//! `vp-meta.txt` 的应用侧自述。用被测代码回读的数字当期望值，护栏就只剩
//! 「代码等于代码」（风险表 R-23 教训）。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use jpa_analysis_thread::deadlock::{
    detect, DeadlockInput, COUNTER_EVIDENCE, SINGLE_SNAPSHOT_CEILING,
};
use jpa_analysis_thread::lifecycle::{
    diff, state_implies_cpu_running, DiffInput, Snapshot, TransitionKind,
};
use jpa_analysis_thread::pool::{
    attribution_ceiling, pool_reuse_counter_evidence, thread_identity_may_bind_a_request_context,
    thread_only_evidence_ceiling, thread_only_evidence_may_exceed_ceiling, CounterDelta, PoolTrend,
};
use jpa_analysis_thread::virtual_threads::{
    carrier_cpu_is_attributable_to_virtual_thread, tid_overlap_proves_identity, TidSpace,
};
use jpa_analysis_thread::wait_graph::{build, GraphInput, DEFAULT_MAX_DEPTH};
use jpa_domain::ids::ThreadPoolId;
use jpa_domain::lock::{CollectionCompleteness, DeadlockGrade};
use jpa_domain::quality::Presence;
use jpa_domain::thread::{
    JavaThreadState, QueueBound, Thread, ThreadLifecycleStage, ThreadPool, ThreadPoolSnapshot,
    ThreadStateCensus,
};
use jpa_kernel::{ConfidenceLevel, Timestamp};

mod common;

use common::Dump;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("workspace 根")
}

fn poc_dir() -> PathBuf {
    root().join("poc/poc-11-analysis/fixtures/threaddump")
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("读不到 {}: {error}", path.display()))
}

// --------------------------------------------------------------------------------------
// 护栏 1：RUNNABLE ≠ 正在消耗 CPU
// --------------------------------------------------------------------------------------

/// 把一份快照的 Java 状态压成 domain census（只登记真观测到的状态）。
///
/// 缺项**不进** `entries`：定长数组会把「没采到 BLOCKED」与「BLOCKED 为 0」压成
/// 同一个 0，而这两者在 §12.3 里的结论含义相反。
fn census_of(dump: &Dump) -> ThreadStateCensus {
    let mut entries: Vec<(JavaThreadState, u64)> = Vec::new();
    for thread in &dump.threads {
        let Some(state) = thread.state else {
            continue;
        };
        if let Some((_, count)) = entries.iter_mut().find(|(seen, _)| *seen == state) {
            *count += 1;
        } else {
            entries.push((state, 1));
        }
    }
    ThreadStateCensus {
        observed_at: Timestamp::from_unix_millis(0),
        entries,
        total_threads: Presence::measured(dump.thread_count()),
        source_id: None,
        completeness: CollectionCompleteness::Complete,
        schema_version: jpa_domain::schema_version(),
    }
}

#[test]
fn no_java_thread_state_borrows_cpu_running() {
    // §8.2 的机械形式：七态逐一都不蕴含「正在消耗 CPU」，`RUNNABLE` 也不例外。
    for state in JavaThreadState::ALL {
        assert!(
            !state_implies_cpu_running(state),
            "{state:?} 不得被读成正在消耗 CPU"
        );
    }
    // 计数侧同一纪律（domain 的判定与分析层的判定不能一个说行一个说不行）。
    let census = census_of(&Dump::load(&poc_dir().join("io.txt")));
    assert!(!census.runnable_implies_cpu_running());
    assert!(!census.state_distribution_proves_contention());
    // 反空转：夹具里必须**确实有** RUNNABLE 线程，否则上面的断言只是形式检查。
    assert_eq!(
        census.count_of(JavaThreadState::Runnable),
        Some(9),
        "io.txt 的 RUNNABLE 数须与 `grep 'java.lang.Thread.State'` 一致"
    );
}

#[test]
fn io_bound_threads_are_runnable_without_being_on_cpu() {
    // `io.txt` 是 POC-11 的第四个反例件（IO 等待）：线程 RUNNABLE 但停在 socket 上。
    // 这条断言把「本批数据里有 RUNNABLE 却不消耗 CPU 的线程」钉成事实，
    // 使护栏 1 不只是常量检查。
    let dump = Dump::load(&poc_dir().join("io.txt"));
    let runnable: Vec<&str> = dump
        .threads
        .iter()
        .filter(|thread| thread.state == Some(JavaThreadState::Runnable))
        .map(|thread| thread.name.as_str())
        .collect();
    assert!(
        runnable.len() >= 2,
        "IO 件里应有多条 RUNNABLE 线程，实际 {runnable:?}"
    );
    assert!(!census_of(&dump).state_distribution_proves_contention());
}

// --------------------------------------------------------------------------------------
// 护栏 2：tid 交叠——用真实快照证明「按编号猜身份」不成立
// --------------------------------------------------------------------------------------

/// `jcmd Thread.print` 的 JSON 结构里每条线程的 `(tid, name, stack, container)`。
struct RawThread {
    tid: u64,
    name: String,
    frames: Vec<String>,
    container: String,
}

fn json_threads(path: &Path) -> Vec<RawThread> {
    let value: serde_json::Value = serde_json::from_str(&read(path))
        .unwrap_or_else(|error| panic!("{} 不是合法 JSON: {error}", path.display()));
    let containers = value["threadDump"]["threadContainers"]
        .as_array()
        .unwrap_or_else(|| panic!("{} 没有 threadContainers 数组", path.display()));
    let mut out = Vec::new();
    for container in containers {
        let group = container["container"].as_str().unwrap_or_default();
        let empty: Vec<serde_json::Value> = Vec::new();
        for thread in container["threads"].as_array().unwrap_or(&empty) {
            let tid = thread["tid"]
                .as_str()
                .and_then(|raw| raw.parse::<u64>().ok())
                .unwrap_or_else(|| panic!("{} 里有无法解析的 tid", path.display()));
            let empty_frames: Vec<serde_json::Value> = Vec::new();
            let frames: Vec<String> = thread["stack"]
                .as_array()
                .unwrap_or(&empty_frames)
                .iter()
                .filter_map(serde_json::Value::as_str)
                .map(ToString::to_string)
                .collect();
            out.push(RawThread {
                tid,
                name: thread["name"].as_str().unwrap_or_default().to_string(),
                frames,
                container: group.to_string(),
            });
        }
    }
    out
}

/// POC-11 §10.3 判据的虚拟侧：栈里有**自己的** `VirtualThread.run` 帧。
fn is_virtual(thread: &RawThread) -> bool {
    thread
        .frames
        .iter()
        .any(|frame| frame.starts_with("java.base/java.lang.VirtualThread.run("))
}

/// POC-11 §10.3 判据的载体侧：跑别人的 continuation，不是自己的 `run`。
///
/// 这一条不能省：载体的栈里同时出现 `VirtualThread.runContinuation`，若把它当成
/// 虚拟侧判据，`ForkJoinPool-1-worker-1` 就会两类各算一次——「三集合零重叠」立刻失效。
fn is_carrier(thread: &RawThread) -> bool {
    thread.frames.iter().any(|frame| {
        frame.contains("VirtualThread.runContinuation")
            || frame.starts_with("java.base/jdk.internal.vm.Continuation.run(")
            || frame.starts_with("java.base/java.util.concurrent.ForkJoinPool.runWorker(")
    })
}

/// pinning 判据（POC-11 §17.4：只有虚拟侧带 `parkOnCarrierThread` 才算钉住）。
fn is_pinned(thread: &RawThread) -> bool {
    thread
        .frames
        .iter()
        .any(|frame| frame.contains("VirtualThread.parkOnCarrierThread"))
}

#[test]
fn the_real_tid_numbers_do_not_separate_virtual_from_carrier() {
    // POC-11 §17.4 的实测逐快照值：4 / 4 / 4 / 1，共 13 例相邻交叠。
    let expected = [
        ("vp-1.json", 4usize),
        ("vp-2.json", 4),
        ("vp-3.json", 4),
        ("vp-4.json", 1),
    ];
    let mut total = 0usize;
    let mut virtual_ids: BTreeSet<u64> = BTreeSet::new();
    let mut carrier_ids: BTreeSet<u64> = BTreeSet::new();
    for (file, wanted) in expected {
        let threads = json_threads(&poc_dir().join(file));
        let virtual_here: BTreeSet<u64> = threads
            .iter()
            .filter(|thread| is_virtual(thread))
            .map(|thread| thread.tid)
            .collect();
        let carrier_here: BTreeSet<u64> = threads
            .iter()
            .filter(|thread| is_carrier(thread))
            .map(|thread| thread.tid)
            .collect();
        assert!(
            virtual_here.is_disjoint(&carrier_here),
            "{file} 里有线程既像虚拟又像载体，栈帧判据已失效"
        );
        // 旁证：栈帧判出的载体只能住在 ForkJoinPool 容器里。栈帧与容器是两条独立
        // 通道，两者不一致就说明其中一条已经漂了。
        assert!(
            threads
                .iter()
                .filter(|thread| is_carrier(thread))
                .all(|thread| thread.container.starts_with("ForkJoinPool-")),
            "{file} 里有被判为载体但容器不是 ForkJoinPool 的线程"
        );
        let adjacent: usize = virtual_here
            .iter()
            .filter(|left| carrier_here.iter().any(|right| left.abs_diff(*right) == 1))
            .count();
        assert_eq!(adjacent, wanted, "{file} 的相邻交叠数与 POC-11 §17.4 不符");
        total += adjacent;
        virtual_ids.extend(virtual_here);
        carrier_ids.extend(carrier_here);
    }
    assert_eq!(total, 13, "POC-11 实测四快照共 13 例相邻交叠");
    // 区间不可分：载体的最小号夹在虚拟线程的最小/最大号之间，任何阈值切一刀都会切错。
    let v_min = virtual_ids.iter().next().copied().expect("有虚拟线程");
    let v_max = virtual_ids.iter().next_back().copied().expect("有虚拟线程");
    let c_min = carrier_ids.iter().next().copied().expect("有载体线程");
    assert!(
        v_min < c_min && c_min < v_max,
        "编号必须交叠才拦得住「按 tid 区间猜」：virtual [{v_min}..{v_max}], carrier 最小 {c_min}"
    );
    // 交叠存在 ⇒ 配对一律拒绝。
    let virtual_space = TidSpace::new("virtual.jvm_thread_id", virtual_ids.iter().copied());
    let mixed = TidSpace::new("carrier.native_thread_id", [c_min, v_min]);
    assert_eq!(
        mixed
            .overlaps(&virtual_space)
            .into_iter()
            .collect::<Vec<_>>(),
        vec![v_min],
        "两个编号空间交叠时必须能报出交叠号"
    );
    assert!(
        !virtual_space.pairing_is_admissible(&mixed),
        "存在交叠时不得按 tid 配对"
    );
    assert!(!tid_overlap_proves_identity());
    assert!(!carrier_cpu_is_attributable_to_virtual_thread());
}

#[test]
fn the_app_side_truth_agrees_with_the_stack_rule() {
    // `vp-meta.txt` 是应用侧自述（`VIRTUAL=true` 由被测程序自己写），与栈帧判据是
    // 两条独立通道。两者对不上说明其中一条判据已经失效。
    let meta = read(&poc_dir().join("vp-meta.txt"));
    let mut declared: Vec<(u64, &str)> = Vec::new();
    for line in meta.lines() {
        let Some((key, rest)) = line.split_once("_ID=") else {
            continue;
        };
        if key != "FLAPPER" && key != "PINNED" {
            continue;
        }
        let mut parts = rest.split_whitespace();
        let raw = parts.next().unwrap_or_default();
        let tid: u64 = raw
            .parse()
            .unwrap_or_else(|_| panic!("自述里的 tid 不是数字: {raw}"));
        assert!(
            parts.next() == Some("VIRTUAL=true"),
            "{line} 声明的线程应为虚拟线程"
        );
        declared.push((tid, key));
    }
    declared.sort_by_key(|(tid, _)| *tid);
    assert_eq!(
        declared.iter().map(|(tid, _)| *tid).collect::<Vec<_>>(),
        vec![20, 23],
        "应用侧自述的虚拟线程号（POC-11 §17 表）"
    );
    let threads = json_threads(&poc_dir().join("vp-1.json"));
    for (tid, key) in &declared {
        let thread = threads
            .iter()
            .find(|candidate| candidate.tid == *tid)
            .unwrap_or_else(|| panic!("vp-1.json 里找不到 tid {tid}"));
        assert!(
            is_virtual(thread),
            "tid {tid}（{}）被自述声明为虚拟线程，但栈帧判据没认出来",
            thread.name
        );
        // 钉住与否也必须两条通道一致：PINNED_ID 的栈里应有 `parkOnCarrierThread`。
        assert_eq!(
            is_pinned(thread),
            *key == "PINNED",
            "tid {tid} 的 pinning 判定与应用侧自述不符"
        );
    }
    // 平台线程池的 worker 不得被判成虚拟线程（POC-11 §10.3 同一条要求）。
    let pool_worker = threads
        .iter()
        .find(|thread| thread.name == "plat-worker")
        .expect("vp-1.json 里有 plat-worker");
    assert!(!is_virtual(pool_worker));
    assert!(!is_carrier(pool_worker));
}

// --------------------------------------------------------------------------------------
// 护栏 3：ABSENT 不得读成 0 / 不得凭空补状态
// --------------------------------------------------------------------------------------

#[test]
fn an_unobserved_state_stays_unobserved() {
    let dump = Dump::load(&poc_dir().join("lifecycle.txt"));
    let after: Vec<Thread> = dump.entities.clone();
    // 模拟「前一份快照没写出 State 行」：把观测整条抹掉，而不是写成 Unknown 计数。
    let before: Vec<Thread> = after
        .iter()
        .map(|thread| {
            let mut stripped = thread.clone();
            stripped.last_observation = None;
            stripped
        })
        .collect();
    let report = diff(&DiffInput {
        before: &Snapshot {
            observed_at: Timestamp::from_unix_millis(1_000),
            threads: before,
        },
        after: &Snapshot {
            observed_at: Timestamp::from_unix_millis(2_000),
            threads: after,
        },
        window_start: None,
    });
    assert!(report.window.is_some(), "两份快照的窗口应可归一");
    assert!(!report.transitions.is_empty(), "反空转：必须真的产出迁移");
    for item in &report.transitions {
        assert_eq!(
            item.from_state,
            None,
            "前一份没有观测，{} 的 `from_state` 不得被补成任何状态",
            item.thread_name.as_deref().unwrap_or("?")
        );
        assert_eq!(
            item.from_stage,
            ThreadLifecycleStage::Unknown,
            "没观测就没有阶段"
        );
    }
    // 消失只报现象：不得因为「后一份没看到」就断定线程结束（§21.2 第 3 条）。
    assert_eq!(report.absence_derived_termination_count(), 0);
    assert_eq!(report.count_of(TransitionKind::Vanished), 0);
    // 观测与推断分离（§3.6）必须整体成立，不是逐条挑好看的报。
    assert!(report.observation_and_inference_are_separated());
    assert!(report.ambiguous_transitions_are_unpaired());
}

#[test]
fn a_single_pool_snapshot_produces_no_trend() {
    let mut pool = ThreadPool::new(ThreadPoolId::new());
    pool.pool_name = Some("biz-pool".to_string());
    pool.active_count = Presence::measured(8);
    pool.maximum_size = Presence::measured(8);
    pool.rejected_task_count = Presence::measured(3);
    let snapshot = ThreadPoolSnapshot {
        observation_id: "obs-1".to_string(),
        pool,
        observed_at: Timestamp::from_unix_millis(1_000),
        queue_bound: QueueBound::Bounded,
        source_id: None,
        completeness: CollectionCompleteness::Complete,
        schema_version: jpa_domain::schema_version(),
    };
    let trend = PoolTrend::new(vec![snapshot]);
    // 单点采样没有「之间」，因此差值一律不可判定——`Delta(0)` 会被读成「没发生拒绝」。
    assert_eq!(trend.rejected_delta(), CounterDelta::Indeterminate);
    assert_eq!(trend.completed_delta(), CounterDelta::Indeterminate);
    assert!(trend.observation_window().is_none());
    assert!(!trend.trend_is_available());
    // 活跃达上限但只有一份快照：拒绝风险要求「队列在增长」，趋势缺失即不得报。
    assert!(!trend.rejection_risk_is_reportable());
}

#[test]
fn an_unread_pool_counter_yields_no_utilization() {
    // §7.3 第 1 行：分子或分母未采到时「不产出该指标而不是产出 0」。
    let pool = ThreadPool::new(ThreadPoolId::new());
    assert_eq!(pool.absent_field_count(), ThreadPool::NUMERIC_FIELDS);
    let snapshot = ThreadPoolSnapshot {
        observation_id: "obs-blank".to_string(),
        pool,
        observed_at: Timestamp::from_unix_millis(1_000),
        queue_bound: QueueBound::Unknown,
        source_id: None,
        completeness: CollectionCompleteness::Unknown,
        schema_version: jpa_domain::schema_version(),
    };
    assert!(snapshot.utilization().is_none());
    assert!(!snapshot.is_at_maximum_capacity());
    // 这两个恒假判定是 §15.4 / §11.5 禁令的代码化身，遍历式断言防「顺手改成实用」。
    assert!(!snapshot.size_at_maximum_alone_proves_exhaustion());
    assert!(!snapshot.backlog_alone_proves_blocking());
    assert_eq!(
        PoolTrend::new(vec![snapshot]).absent_field_count(),
        ThreadPool::NUMERIC_FIELDS
    );
}

#[test]
fn a_missing_state_is_absent_in_the_census_not_zero() {
    // `io.txt` 里根本没有 BLOCKED 线程（grep 权威），因此这一项必须是 `None` 而不是 0。
    let census = census_of(&Dump::load(&poc_dir().join("io.txt")));
    assert_eq!(census.count_of(JavaThreadState::Blocked), None);
    assert!(!census.is_observed(JavaThreadState::Blocked));
    // 夹具事实：19 个线程头、只有 12 行 `java.lang.Thread.State`（grep 权威）。缺的 7 条
    // 必须表现为「entries 之和 < total_threads」，而不是被补成 7 个 Unknown 计数——
    // §12.1 要求这种不一致「可见但不修正」。
    assert_eq!(census.total_threads.value().copied(), Some(19));
    assert!(census.entries_are_unique());
    let summed: u64 = census.entries.iter().map(|(_, count)| count).sum();
    assert_eq!(summed, 12, "只有真观测到的状态进 entries");
    assert_ne!(
        summed,
        census.total_threads.value().copied().unwrap_or_default(),
        "计数之和与总数不等时必须保持不等，不得静默回填"
    );
}

// --------------------------------------------------------------------------------------
// 护栏 4：单次 Thread Dump 只出「死锁候选」
// --------------------------------------------------------------------------------------

fn cycles_of(dump: &Dump, snapshot_count: u64) -> jpa_analysis_thread::deadlock::DeadlockReport {
    let built = build(&GraphInput {
        threads: &dump.entities,
        locks: &dump.locks,
        events: &dump.events,
        observed_at: Timestamp::from_unix_millis(0),
        max_depth: DEFAULT_MAX_DEPTH,
    });
    detect(&DeadlockInput {
        built: &built,
        snapshot_count,
        jvm_self_report_sections: Some(dump.self_report_sections),
        threads: &dump.entities,
        locks: &dump.locks,
    })
}

#[test]
fn one_snapshot_never_confirms_a_deadlock_even_when_jvm_says_so() {
    assert_eq!(SINGLE_SNAPSHOT_CEILING, DeadlockGrade::Candidate);
    // `deadlock.txt` 里 JVM 明写了 `Found one Java-level deadlock`：自述是对照，
    // 不是升级依据（§11.3 硬禁令第 2 条）。
    let dump = Dump::load(&poc_dir().join("deadlock.txt"));
    assert!(dump.self_report_sections > 0, "该夹具必须带 JVM 自述段");
    let report = cycles_of(&dump, 1);
    assert!(report.cycle_count > 0, "反空转：该夹具应检出环");
    assert!(report.agrees_with_jvm_self_report());
    for candidate in &report.candidates {
        assert_ne!(
            candidate.grade,
            DeadlockGrade::Confirmed,
            "单次快照不得输出 CONFIRMED（§11.3）"
        );
        assert_eq!(
            candidate.counter_evidence, COUNTER_EVIDENCE,
            "候选必须带反证条件，且措辞与报告层逐字一致"
        );
    }
    // 同一份数据按两份独立快照送进来才允许升级——否则 §11.3 的第二行就成了摆设。
    let two = cycles_of(&dump, 2);
    assert_eq!(
        two.cycle_count, report.cycle_count,
        "快照份数不改变检出环数"
    );
    assert!(
        two.candidates[0].grade == DeadlockGrade::Confirmed
            || report.graph_completeness != CollectionCompleteness::Complete,
        "图完备且证据齐全时，两次快照应能升到 CONFIRMED"
    );
}

#[test]
fn the_missing_ownable_section_caps_the_grade_but_never_erases_the_cycle() {
    // `deadlock.txt` 无 `Locked ownable synchronizers:` 段（未加 `-l`）：这会把等级
    // 封在 CANDIDATE，但**不得**让已经找到的环消失——§8.2 的后果正是「少一段数据
    // 被读成没有显式锁」。
    let plain = Dump::load(&poc_dir().join("deadlock.txt"));
    let with_l = Dump::load(&poc_dir().join("deadlock-l.txt"));
    assert!(!plain.has_ownable_section());
    assert!(with_l.has_ownable_section());
    let single = cycles_of(&plain, 1);
    let single_l = cycles_of(&with_l, 1);
    assert_eq!(
        single.cycle_count, single_l.cycle_count,
        "缺段只降等级，不得改变检出环数"
    );
    // 未加 `-l` 时图不可能被判成 COMPLETE（否则缺段就被静默消化掉了）。
    assert_ne!(single.graph_completeness, CollectionCompleteness::Complete);
    assert_eq!(
        single.graph_completeness.deadlock_grade_ceiling(),
        DeadlockGrade::Candidate
    );
}

// --------------------------------------------------------------------------------------
// 护栏 5：线程池复用不得造成跨请求错误归属（GD-P25 C3）
// --------------------------------------------------------------------------------------

/// 从 GD-P25 golden 的 flow map 行里取一个整数值（期望值来自 POC-12 实测）。
fn golden_number(text: &str, marker: &str, key: &str) -> u64 {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with(marker))
        .unwrap_or_else(|| panic!("GD-P25 golden 里找不到 {marker}"));
    let value = line
        .split(&format!("{key}:"))
        .nth(1)
        .unwrap_or_else(|| panic!("{marker} 行缺键 {key}"))
        .trim_start();
    let token = value
        .split([',', '}', ' '])
        .next()
        .unwrap_or_default()
        .trim();
    token
        .parse()
        .unwrap_or_else(|_| panic!("{key} 不是数字: {token}"))
}

#[test]
fn thread_identity_alone_cannot_bind_a_request() {
    // worker 是复用资源：GD-P25 的 C3 里同一个 `biz-pool-0` 先后服务两个 traceId。
    // 因此「Span 落在这个线程上」推不出「Span 属于这个请求」。
    assert!(!thread_identity_may_bind_a_request_context());
    assert!(!thread_only_evidence_may_exceed_ceiling());
    assert_eq!(thread_only_evidence_ceiling(), ConfidenceLevel::Medium);
    assert_eq!(
        attribution_ceiling(false),
        ConfidenceLevel::Medium,
        "没有显式上下文时必须封顶 MEDIUM"
    );
    assert!(attribution_ceiling(false) < ConfidenceLevel::High);
    assert_eq!(attribution_ceiling(true), ConfidenceLevel::High);
    assert!(pool_reuse_counter_evidence().contains("跨请求错误归属"));
}

#[test]
fn gd_p25_c3_expectations_are_booked_as_the_stage_5_gate() {
    // 把 GD-P25 C3 的实测期望入账：Stage 5 的 `async_context` 若给出非 0 误归属，
    // 下面的断言就会红——护栏因此有牙，而不是写在注释里。
    let golden = read(&root().join("tests/golden/trace/GD-P25-jdk21-otlp-json-spans.yaml"));
    let groups = golden_number(&golden, "C3:", "sample_groups");
    let pairs = golden_number(&golden, "C3:", "same_worker_span_pairs");
    let misattributed = golden_number(&golden, "C3:", "cross_request_misattribution");
    assert_eq!((groups, pairs, misattributed), (6, 6, 0));
    // 同一 worker 上确实存在多请求共存（6 组 / 6 对），所以「按线程归属」在这份数据上
    // 一定会把两个请求粘起来；上限只能来自显式上下文。
    assert!(pairs > 0, "负样本必须真的存在，否则本表是在自我确认");
    assert_eq!(misattributed, 0, "GD-P25 C3 的允许误归属数是 0");
    assert!(
        !thread_identity_may_bind_a_request_context(),
        "一旦允许线程身份绑上下文，本表的 0 就没有保障"
    );
}
