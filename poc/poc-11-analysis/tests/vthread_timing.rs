//! POC-11 §14.3 的 P6 三项补验断言（P6 计划 Stage 0.3）。
//!
//! 三条纪律贯穿全部用例：
//! - 时间换算的期望值由**独立算法**给出（Python `datetime` 手算，见各常数旁注释），
//!   不是抄实现的返回值；
//! - 单快照不得产生「时序」；
//! - 时长只能是**下界**，写点估计就判红。

use poc_11_analysis::vthread::{self, VIA_MARKER, VIA_STACK};
use poc_11_analysis::vthread_timing as vt;

/// 一条线程的 JSON 片段。`marker=Some(_)` 时写出 `"virtual": true/false` 键。
fn thread_json(tid: &str, name: &str, frames: &[&str], marker: Option<bool>) -> String {
    let st = frames
        .iter()
        .map(|f| format!("\"{f}\""))
        .collect::<Vec<_>>()
        .join(",");
    let m = match marker {
        Some(v) => format!("\"virtual\": {v},"),
        None => String::new(),
    };
    format!("{{ \"tid\": \"{tid}\", {m}\"name\": \"{name}\", \"stack\": [{st}] }}")
}

/// 造一份完整快照。
fn snap(time: Option<&str>, containers: &[(&str, Vec<String>)]) -> vthread::VThreadReport {
    let cs = containers
        .iter()
        .map(|(name, ths)| {
            format!(
                "{{ \"container\": \"{name}\", \"threads\": [{}], \"threadCount\": \"{}\" }}",
                ths.join(","),
                ths.len()
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let t = match time {
        Some(s) => format!("\"time\": \"{s}\","),
        None => String::new(),
    };
    let text = format!("{{\"threadDump\":{{ {t} \"threadContainers\": [{cs}] }}}}");
    vthread::parse_text("constructed.json", &text).unwrap()
}

fn s(file: &str, time_ns: Option<i64>, report: vthread::VThreadReport) -> vt::Snapshot {
    vt::Snapshot {
        file: file.to_string(),
        time_ns,
        time_raw: report.dump_time.clone(),
        report,
    }
}

const VT_RUN: &str = "java.base/java.lang.VirtualThread.run(VirtualThread.java:329)";
const VT_PARK: &str = "java.base/java.lang.VirtualThread.park(VirtualThread.java:596)";
const VT_PARK_NANOS: &str = "java.base/java.lang.VirtualThread.parkNanos(VirtualThread.java:633)";
const VT_PIN: &str =
    "java.base/java.lang.VirtualThread.parkOnCarrierThread(VirtualThread.java:677)";
const CARRIER_MOUNT: &str =
    "java.base/java.lang.VirtualThread.runContinuation(VirtualThread.java:245)";
const CARRIER_IDLE: &str =
    "java.base/java.util.concurrent.ForkJoinPool.awaitWork(ForkJoinPool.java:1893)";
const FJP_RUN: &str =
    "java.base/java.util.concurrent.ForkJoinPool.runWorker(ForkJoinPool.java:1809)";
const SCHED: &str = "ForkJoinPool-1/jdk.internal.vm.SharedThreadContainer@1";
const POOL: &str = "java.util.concurrent.ThreadPoolExecutor@2";
const PER_TASK: &str = "java.util.concurrent.ThreadPerTaskExecutor@3";

// ── 时间换算：期望值由 datetime 独立算出 ──────────────────────────────────────

#[test]
fn iso_time_matches_independently_computed_epoch() {
    // 右手边的数由 Python `datetime.fromisoformat` + timedelta 逐字段算，非本实现回读
    assert_eq!(vt_epoch("1970-01-01T00:00:00Z"), Some(0));
    assert_eq!(
        vt_epoch("2000-01-01T00:00:00Z"),
        Some(946_684_800_000_000_000)
    );
    assert_eq!(
        vt_epoch("2026-11-30T22:27:01.374758Z"),
        Some(1_796_077_621_374_758_000)
    );
    // 闰日 + 1 位小数（.5 必须是 5e8 ns，不是 5e7）
    assert_eq!(
        vt_epoch("2024-02-29T23:59:59.5Z"),
        Some(1_709_251_199_500_000_000)
    );
    // 闰日之后一天
    assert_eq!(
        vt_epoch("2024-03-01T00:00:00Z"),
        Some(1_709_251_200_000_000_000)
    );
    // 非闰世纪年
    assert_eq!(
        vt_epoch("2100-02-28T12:00:00Z"),
        Some(4_107_499_200_000_000_000)
    );
}

fn vt_epoch(s: &str) -> Option<i64> {
    vthread::iso_to_epoch_ns(s)
}

#[test]
fn unparsable_time_is_none_not_zero() {
    // 带偏移量（+08:00）本机不猜时区；无小数、字段缺失、非法日期都必须 None
    for bad in [
        "2026-11-30T22:27:01+08:00",
        "2026-11-30 22:27:01Z",
        "2026-11-30T22:27Z",
        "2026-13-01T00:00:00.0Z",
        "",
    ] {
        assert_eq!(vt_epoch(bad), None, "{bad} 不该被认成合法时间戳");
    }
}

#[test]
fn snapshot_carries_the_dump_time_and_none_is_not_defaulted() {
    let with = snap(
        Some("2026-12-03T03:58:47.795236Z"),
        &[(SCHED, vec![mounting("21")])],
    );
    assert_eq!(
        with.dump_time_ns,
        Some(1_796_270_327_795_236_000),
        "{:?}",
        with.dump_time
    );
    let without = snap(None, &[(SCHED, vec![mounting("21")])]);
    assert_eq!(without.dump_time, None);
    assert_eq!(without.dump_time_ns, None, "缺 time 键绝不能补 0");
}

fn mounting(tid: &str) -> String {
    thread_json(
        tid,
        &format!("ForkJoinPool-1-worker-{tid}"),
        &[CARRIER_MOUNT, FJP_RUN],
        None,
    )
}
fn idling(tid: &str) -> String {
    thread_json(
        tid,
        &format!("ForkJoinPool-1-worker-{tid}"),
        &[CARRIER_IDLE, FJP_RUN],
        None,
    )
}
fn parked(tid: &str, name: &str) -> String {
    thread_json(tid, name, &[VT_PARK, VT_RUN], None)
}
fn parked_timed(tid: &str, name: &str) -> String {
    thread_json(tid, name, &[VT_PARK_NANOS, VT_RUN], None)
}
fn pinned(tid: &str, name: &str) -> String {
    thread_json(tid, name, &[VT_PIN, VT_RUN], None)
}

#[test]
fn timed_park_is_unmounted_not_busy() {
    // 真实夹具 vp-1 里 `VirtualThread.parkNanos` 出现 6 次：只认 `park(`
    // 会把定时等待全读成「正在跑」，pinning 段又同样带 park 前缀，两者必须分开
    let r = snap(
        Some("T1"),
        &[
            (SCHED, vec![mounting("21")]),
            (
                "<root>",
                vec![parked_timed("20", "vt-sleep"), pinned("23", "vt-pin")],
            ),
        ],
    );
    let s = r.threads.iter().find(|t| t.tid == "20").unwrap();
    assert!(
        s.parked && !s.pinned && s.virtual_,
        "parkNanos 必须算已卸载：{s:?}"
    );
    assert_eq!(
        vt::state_of(&r, "20", "vt-sleep"),
        vt::State::Unmounted,
        "状态机不能把它落进 BUSY(推断)"
    );
    assert_eq!(
        vt::state_of(&r, "23", "vt-pin"),
        vt::State::Pinned,
        "parkOnCarrierThread 同样带 park 前缀，不能被当成已卸载"
    );
}

// ── 1) Mount/Unmount 事件时序 ─────────────────────────────────────────────────

#[test]
fn single_snapshot_yields_no_transitions() {
    // 一份快照说不出「什么时候挂载/卸载」，硬要出事件就是编造
    let one = s(
        "a.json",
        Some(1_000),
        snap(
            Some("T"),
            &[
                (SCHED, vec![mounting("21")]),
                ("<root>", vec![parked("20", "vt-a")]),
            ],
        ),
    );
    assert!(vt::transitions(&[one]).is_empty());
}

#[test]
fn carrier_mount_to_idle_is_one_interval_bounded_transition() {
    let a = s(
        "a",
        Some(1_000),
        snap(Some("T1"), &[(SCHED, vec![mounting("21")])]),
    );
    let b = s(
        "b",
        Some(2_500),
        snap(Some("T2"), &[(SCHED, vec![mounting("21")])]),
    );
    let c = s(
        "c",
        Some(6_000),
        snap(Some("T3"), &[(SCHED, vec![idling("21")])]),
    );
    let t = vt::transitions(&[a, b, c]);
    assert_eq!(t.len(), 1, "{t:?}");
    assert_eq!(t[0].from, vt::State::CarrierMounted);
    assert_eq!(t[0].to, vt::State::CarrierIdle);
    // 区间是 (末次挂载观测, 首次空闲观测]，只能给跨度不能给时刻
    assert_eq!(t[0].window_ns(), 3_500);
    assert_eq!(t[0].from_time_ns, 2_500);
    assert_eq!(t[0].to_time_ns, 6_000);
}

#[test]
fn thread_appearance_and_disappearance_are_transitions() {
    let a = s(
        "a",
        Some(1_000),
        snap(Some("T1"), &[(SCHED, vec![idling("21")])]),
    );
    let b = s(
        "b",
        Some(2_000),
        snap(Some("T2"), &[(SCHED, vec![idling("21"), mounting("22")])]),
    );
    let t = vt::transitions(&[a, b]);
    assert_eq!(t.len(), 1);
    assert_eq!(t[0].from, vt::State::Absent);
    assert_eq!(t[0].to, vt::State::CarrierMounted);
}

#[test]
fn load_sorted_refuses_to_guess_order_without_time() {
    // 时间拿不到时明确报错，不按文件名排序冒充时序
    let text = format!(
        "{{\"threadDump\":{{\"threadContainers\":[{{\"container\":\"{SCHED}\",\"threads\":[{}],\"threadCount\":\"1\"}}]}}}}",
        mounting("21")
    );
    let dir = std::env::temp_dir().join(format!("poc11-vt-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("no-time.json");
    std::fs::write(&p, &text).unwrap();
    let r = vt::load_sorted(std::slice::from_ref(&p));
    assert!(r.is_err(), "缺 time 必须报错，不能默认排序：{r:?}");
    std::fs::remove_dir_all(&dir).ok();
}

// ── 2) Pinning 持续时长 ───────────────────────────────────────────────────────

#[test]
fn pinning_is_a_lower_bound_with_separate_upper_bound_semantics() {
    let a = s(
        "a",
        Some(1_000),
        snap(
            Some("T1"),
            &[
                (SCHED, vec![mounting("21")]),
                ("<root>", vec![pinned("23", "vt-p")]),
            ],
        ),
    );
    let b = s(
        "b",
        Some(3_000),
        snap(
            Some("T2"),
            &[
                (SCHED, vec![mounting("21")]),
                ("<root>", vec![pinned("23", "vt-p")]),
            ],
        ),
    );
    // 情形一：下一份快照里它没了 ⇒ 上界只能标「无法区分解除与终止」
    let c = s(
        "c",
        Some(9_000),
        snap(Some("T3"), &[(SCHED, vec![idling("21")])]),
    );
    let p = vt::pin_spans(&[a.clone(), b.clone(), c]);
    assert_eq!(p.len(), 1, "{p:?}");
    assert_eq!(p[0].pinned_snapshots, 2);
    assert_eq!(p[0].lower_bound_ns, Some(2_000));
    assert_eq!(p[0].upper_bound_ns, Some(8_000));
    assert!(p[0].upper_by.contains("thread-vanished"));
    assert!(!p[0].still_pinned_at_last_snapshot);

    // 情形二：还在但不再 pinned ⇒ 上界语义是「解除钉住且仍存活」
    let d = s(
        "d",
        Some(7_000),
        snap(
            Some("T4"),
            &[
                (SCHED, vec![idling("21")]),
                ("<root>", vec![parked("23", "vt-p")]),
            ],
        ),
    );
    let p2 = vt::pin_spans(&[a.clone(), b, d]);
    assert_eq!(p2[0].upper_bound_ns, Some(6_000));
    assert_eq!(p2[0].upper_by, "unpinned-still-alive");
}

#[test]
fn still_pinned_at_last_snapshot_has_no_upper_bound() {
    let a = s(
        "a",
        Some(1_000),
        snap(
            Some("T1"),
            &[
                (SCHED, vec![mounting("21")]),
                ("<root>", vec![pinned("23", "vt-p")]),
            ],
        ),
    );
    let b = s(
        "b",
        Some(4_000),
        snap(
            Some("T2"),
            &[
                (SCHED, vec![mounting("21")]),
                ("<root>", vec![pinned("23", "vt-p")]),
            ],
        ),
    );
    let p = vt::pin_spans(&[a, b]);
    assert_eq!(p[0].lower_bound_ns, Some(3_000));
    assert_eq!(p[0].upper_bound_ns, None, "还在钉着就不能给上界");
    assert!(p[0].still_pinned_at_last_snapshot);
}

#[test]
fn single_pinned_snapshot_gives_no_duration() {
    let a = s(
        "a",
        Some(1_000),
        snap(
            Some("T1"),
            &[
                (SCHED, vec![mounting("21")]),
                ("<root>", vec![pinned("23", "vt-p")]),
            ],
        ),
    );
    let p = vt::pin_spans(&[a]);
    assert_eq!(p[0].pinned_snapshots, 1);
    assert_eq!(
        p[0].lower_bound_ns, None,
        "只有一份快照时「有 pinning」不等于「时长可测」"
    );
}

// ── 3) 虚拟线程 × 线程池组合语义 ──────────────────────────────────────────────

#[test]
fn virtual_thread_inside_platform_pool_container_is_a_violation() {
    // 把虚拟线程塞进 ThreadPoolExecutor 容器 —— 这正是「容器归属 = 提交者归属」的错法
    let bad = s(
        "bad",
        Some(1_000),
        snap(
            Some("T1"),
            &[
                (SCHED, vec![mounting("21")]),
                (POOL, vec![parked("32", "vt-born")]),
            ],
        ),
    );
    let r = vt::pool_semantics(&[bad]);
    assert_eq!(r.virtual_in_platform_pool, 1);
    assert!(!r.violations.is_empty(), "必须报违规：{:?}", r.violations);
    assert_eq!(r.rows.len(), 2);
}

#[test]
fn well_formed_mixture_passes_and_per_task_container_is_all_virtual() {
    let good = s(
        "good",
        Some(1_000),
        snap(
            Some("T1"),
            &[
                (SCHED, vec![mounting("21"), idling("22")]),
                (
                    POOL,
                    vec![thread_json("31", "plat-worker", &["x"], Some(false))],
                ),
                (PER_TASK, vec![parked("25", ""), parked("27", "")]),
            ],
        ),
    );
    let r = vt::pool_semantics(&[good]);
    assert!(r.violations.is_empty(), "{:?}", r.violations);
    assert_eq!(r.virtual_in_platform_pool, 0);
    assert!(r.mounted_only_in_scheduler);
    assert!(r.per_task_all_virtual);
    assert_eq!(r.per_task_members, 2);
    // 每任务一虚拟线程的容器成员默认匿名 —— 空名不能读成「解析失败」
    let row = r.rows.iter().find(|x| x.container == PER_TASK).unwrap();
    assert!(row.all_names_empty);
}

#[test]
fn pool_semantics_scans_every_snapshot_not_just_the_last() {
    // 早先快照里 virtual-per-task 容器有 3 个成员、末份已结束：
    // 只看末份会得到「0 个容器 / 0 成员」，把组合语义整块证据丢掉
    let a = s(
        "a",
        Some(1_000),
        snap(
            Some("T1"),
            &[
                (SCHED, vec![mounting("21")]),
                (
                    PER_TASK,
                    vec![parked("25", ""), parked("26", ""), parked("27", "")],
                ),
            ],
        ),
    );
    let b = s(
        "b",
        Some(2_000),
        snap(Some("T2"), &[(SCHED, vec![idling("21")])]),
    );
    let r = vt::pool_semantics(&[a, b.clone()]);
    assert_eq!(r.per_task_containers, 1, "末份已结束的容器也要计入");
    assert_eq!(r.per_task_members, 3, "成员数取峰值，不是取末份");
    let row = r.rows.iter().find(|x| x.container == PER_TASK).unwrap();
    assert_eq!(row.snapshots_seen, 1, "只在前一份可见");
    assert!(row.all_names_empty);
    // 违规只出现在中间某份也必须被抓到（不能被末份的干净状态洗掉）
    let bad_mid = s(
        "c",
        Some(3_000),
        snap(Some("T3"), &[(POOL, vec![parked("40", "vt-inside-pool")])]),
    );
    let d = s("d", Some(4_000), snap(Some("T4"), &[]));
    let r2 = vt::pool_semantics(&[b, bad_mid, d]);
    assert_eq!(
        r2.virtual_in_platform_pool, 1,
        "中间快照的违规不能被末份洗掉"
    );
    assert!(!r2.violations.is_empty(), "必须报违规");
}

#[test]
fn mounted_carrier_outside_scheduler_is_a_violation() {
    let bad = s(
        "bad",
        Some(1_000),
        snap(Some("T1"), &[(POOL, vec![mounting("21")])]),
    );
    let r = vt::pool_semantics(&[bad]);
    assert!(!r.mounted_only_in_scheduler);
    assert!(r.violations.iter().any(|v| v.contains("非 scheduler 容器")));
}

// ── 身份双路径（POC-11 §16 第 6 条的硬要求）────────────────────────────────────

#[test]
fn marker_path_is_preferred_when_the_jdk_emits_it() {
    // 构造件：栈里**没有** VirtualThread.run，但显式标了 `"virtual": true`
    // ⇒ 标记臂必须认它是虚拟线程（证明标记优先，而不是栈帧一票否决）
    let r = snap(
        Some("T1"),
        &[
            (
                SCHED,
                vec![thread_json(
                    "21",
                    "c21",
                    &[CARRIER_MOUNT, FJP_RUN],
                    Some(false),
                )],
            ),
            (
                "<root>",
                vec![thread_json("50", "marked-only", &["only.java"], Some(true))],
            ),
        ],
    );
    assert_eq!(
        r.via_marker,
        2,
        "两份标记都该走标记臂：{:?}",
        r.threads
            .iter()
            .map(|t| (t.tid.as_str(), t.identity_via))
            .collect::<Vec<_>>()
    );
    assert_eq!(r.via_stack, 0);
    let t = r.threads.iter().find(|x| x.tid == "50").unwrap();
    assert!(t.virtual_, "标记说 virtual=true 就必须是虚拟线程");
    assert_eq!(t.identity_via, VIA_MARKER);
    assert!(t.marker_seen);
    // 载体也有标记（false）→ 不冲突，且仍按载体分类
    assert!(!r.threads.iter().find(|x| x.tid == "21").unwrap().virtual_);
    assert!(r.anomalies.is_empty(), "{:?}", r.anomalies);
}

#[test]
fn marker_contradicting_stack_evidence_is_flagged_not_silently_chosen() {
    // 标记说 false、栈帧说 true ⇒ 必须进 anomalies，不能静默按标记或按栈帧吞掉
    let r = snap(
        Some("T1"),
        &[
            (
                SCHED,
                vec![thread_json(
                    "21",
                    "c21",
                    &[CARRIER_MOUNT, FJP_RUN],
                    Some(false),
                )],
            ),
            (
                "<root>",
                vec![thread_json("51", "liar", &[VT_RUN], Some(false))],
            ),
        ],
    );
    let t = r.threads.iter().find(|x| x.tid == "51").unwrap();
    assert!(!t.virtual_, "标记优先，所以结论跟标记走");
    assert!(
        r.anomalies.iter().any(|a| a.contains("矛盾")),
        "但冲突必须留痕：{:?}",
        r.anomalies
    );
}

#[test]
fn stack_path_is_used_when_the_marker_is_absent() {
    let r = snap(
        Some("T1"),
        &[
            (SCHED, vec![mounting("21")]),
            ("<root>", vec![parked("20", "vt-a")]),
        ],
    );
    assert_eq!(r.via_stack, 2);
    assert_eq!(r.via_marker, 0);
    for t in &r.threads {
        assert!(!t.marker_seen, "JDK 21 实测没有 virtual 键");
        assert_eq!(t.identity_via, VIA_STACK);
    }
}

#[test]
fn real_jdk21_fixture_takes_the_stack_path_only() {
    let p = fixture_path("fixtures/threaddump/virtual.json");
    if !p.exists() {
        return;
    }
    let r = vthread::parse(&p).unwrap();
    assert_eq!(r.via_marker, 0, "本机 JDK 21 不给 virtual 标记");
    assert_eq!(r.via_stack, r.total_threads);
    assert!(
        r.dump_time_ns.is_some(),
        "真实快照必须带 time：{:?}",
        r.dump_time
    );
}

fn fixture_path(s: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(s)
}

// ── 门槛与真实夹具 ────────────────────────────────────────────────────────────

#[test]
fn gate_is_red_when_transitions_are_empty() {
    let only = s(
        "a",
        Some(1_000),
        snap(
            Some("T1"),
            &[
                (SCHED, vec![mounting("21")]),
                ("<root>", vec![pinned("23", "vt-p")]),
            ],
        ),
    );
    let marker_arm = snap(Some("T"), &[(SCHED, vec![mounting("21")])]);
    let one = [only];
    let g = vt::evaluate(
        &one,
        &vt::transitions(&one),
        &vt::pin_spans(&one),
        &vt::pool_semantics(&one),
        &marker_arm_with_marks(),
        &marker_arm,
    );
    // V1 因只有一份快照判红；V2 因无迁移判红 —— 空跑不能白送绿
    assert!(!g[0].pass, "单快照不足以定序：{}", g[0].evidence);
    assert!(!g[1].pass, "零迁移不足以证明时序可观测：{}", g[1].evidence);
    assert!(!g[2].pass, "单快照给不出 pinning 时长：{}", g[2].evidence);
    assert_eq!(g.len(), 5);
}

fn marker_arm_with_marks() -> vthread::VThreadReport {
    snap(
        Some("T"),
        &[
            (
                SCHED,
                vec![thread_json(
                    "21",
                    "c21",
                    &[CARRIER_MOUNT, FJP_RUN],
                    Some(false),
                )],
            ),
            (
                "<root>",
                vec![thread_json("50", "m", &["only"], Some(true))],
            ),
        ],
    )
}

/// 真实补验夹具：四份快照跑通三项 + 门槛五条。夹具缺席时跳过（门禁另有构造面臂）。
#[test]
fn real_four_snapshot_fixture_passes_all_five_gates() {
    let paths: Vec<std::path::PathBuf> = [1u8, 2, 3, 4]
        .iter()
        .map(|n| fixture_path(&format!("fixtures/threaddump/vp-{n}.json")))
        .collect();
    if !paths.iter().all(|p| p.exists()) {
        return;
    }
    let snaps = vt::load_sorted(&paths).unwrap();
    assert_eq!(snaps.len(), 4);
    let trans = vt::transitions(&snaps);
    let pins = vt::pin_spans(&snaps);
    let pool = vt::pool_semantics(&snaps);
    let marker = marker_arm_with_marks();
    let stack = vthread::parse(&paths[0]).unwrap();
    let g = vt::evaluate(&snaps, &trans, &pins, &pool, &marker, &stack);
    let failed: Vec<(&str, &str)> = g
        .iter()
        .filter(|x| !x.pass)
        .map(|x| (x.id, x.evidence.as_str()))
        .collect();
    assert!(failed.is_empty(), "门槛未过 {failed:?}");

    // 应用侧真值 PIN_SECS=12 s：差分推断必须把它夹在 [下界, 上界] 里
    let p = pins
        .iter()
        .find(|x| x.name == "vt-pinned-window")
        .expect("夹具应含 vt-pinned-window");
    let lower = p.lower_bound_ns.expect("三份同窗快照应给出下界");
    let upper = p.upper_bound_ns.expect("第四份应给出上界");
    assert!(
        lower > 0 && lower < upper,
        "下界必须严格小于上界：{lower} {upper}"
    );
    let app_truth_ns = 12_i64 * 1_000_000_000;
    assert!(
        lower <= app_truth_ns && app_truth_ns <= upper,
        "应用自述 pinning {app_truth_ns} ns 必须落在差分区间 [{lower}, {upper}]"
    );

    // tid 交叠断言必须仍然成立（POC-11 纪律，防止改成按 tid 区间猜身份）
    let (n, ex) = vt::tid_interleave_kept(&snaps);
    assert!(n > 0, "tid 交叠证据丢失：{ex:?}");
    for t in &stack.threads {
        assert!(!(t.virtual_ && t.carrier), "tid={} 身份重叠", t.tid);
    }
}
