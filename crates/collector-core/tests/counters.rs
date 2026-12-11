//! 计数必须 thread-local 的**跨线程反证**（P7 计划 §Stage 3 原文第 114 行）。
//!
//! ## 这份文件唯一要证明的事
//!
//! 计划原文：「所有「单次采集 / 单帧 / 单会话内」的计数用 `thread_local! { Cell<u64> }`，
//! 只保留总量走原子（POC-15 踩坑：全局原子量会被并发测试污染，既造假红又造假绿），
//! 并补反证用例 `bridge_counters_are_thread_local`。」
//!
//! 「造假红」与「造假绿」是两个方向都得挡住的东西，所以本文件的断言全是**双向**的：
//!
//! | 方向 | 症状 | 本文件的挡法 |
//! |---|---|---|
//! | 假绿 | 本线程该报的泄漏被别的线程的清理抵消 ⇒ 断言通过 | 每线程只看自己的 `(spawned, reaped)` 差值 |
//! | 假红 | 别的线程起了桥 ⇒ 本线程的泄漏断言莫名变红 | 子线程 spawn 数量与主线程读数互不影响 |
//!
//! ## 本地量随线程死 ⇒ 披露必须发生在跑会话的那个线程上
//!
//! `an_unreaped_bridge_stays_visible_on_its_own_thread` 与
//! `bridge_counters_are_thread_local` 里那处「先 `drop` 再读」不是写法差，是一个
//! 必须被写明的约束：桥监督住在专用阻塞线程里（见 `bridge.rs`），而 thread-local
//! 计数随那个线程一起消失。因此 Stage 4~7 的 collector 取丢弃/帧/桥快照时，
//! **必须在其监督线程内取完再交给调用线程**，否则会话收尾拿到的是零——
//! 而零会被读成「没有丢弃」，正好是计划风险表里「不得静默」要防的形状。
//!
//! ## 为什么必须放在 `tests/` 而不是 `src/` 的单测里
//!
//! 单元内的 thread-local 断言只能证明「读的是本地量」，证明不了「另一个线程看不见它」——
//! 后者要求**真的有两个线程同时活着**。而这里的每一项都只走公开 API，等于顺带钉住
//! 「这套计数对外部 collector 是可用的」：Stage 4~7 的四个兄弟 crate 只能从这里拿计数，
//! 拿不到内部字段（`BRIDGE_SPAWNED` 等都是私有的 `thread_local!`）。
//!
//! ## 为什么这里可以安全地断言进程总量
//!
//! `process_totals` / `budget::totals` / `protocol::totals` 是**故意**共享的，且本二进制里
//! 没有任何用例去清零它们（没有清零 API，这是刻意的——见各模块注释「只提供清零本地量」）。
//! 故对总量只做**单调不减**与「至少增加了这么多」的断言，绝不做相等断言。相等断言在
//! 并行测试下必然偶发红灯，而偶发红灯的门禁等于没有门禁（PD-25 族纪律）。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use jpa_collector_core::bridge::{
    self, BridgeProcess, BridgeSpec, JavaFacts, JavaInstallation, Supervised,
};
use jpa_collector_core::budget::{self, DropKind};
use jpa_collector_core::protocol;

// ───────────────────────────── 假桥 ─────────────────────────────

/// 一个只走内存剧本的桥宿主。
///
/// 与 `bridge.rs` 内部用例的替身不同，这里必须是**公开 API 造得出来**的替身：
/// 集成测试拿不到私有项，能造出来本身就说明「四个 collector 用同一套监督」成立。
struct FakeChild {
    pid: u32,
    alive: Arc<AtomicBool>,
    signals: Arc<Mutex<Vec<&'static str>>>,
}

impl Supervised for FakeChild {
    fn pid(&self) -> Option<u32> {
        Some(self.pid)
    }

    fn try_exit_code(&mut self) -> Option<i64> {
        // 与 SystemChild 同形：还在跑就返回 None，「kill 前先看退出码」才有对象可看。
        self.alive
            .load(Ordering::SeqCst)
            .then_some(())
            .map_or_else(|| Some(0), |_| None)
    }

    fn request_stop(&mut self) {
        self.signals.lock().unwrap().push("stop");
        self.alive.store(false, Ordering::SeqCst);
    }

    fn force_kill(&mut self) {
        self.signals.lock().unwrap().push("kill");
        self.alive.store(false, Ordering::SeqCst);
    }
}

/// 一台足以承载桥的假 JDK 21（`attach_module` 给 `Some` 才过 `has_attach_support`）。
fn installation() -> JavaInstallation {
    let home = std::path::PathBuf::from("/fake/temurin-21");
    JavaInstallation {
        tools_jar: None,
        attach_module: Some(home.join("jmods/jdk.attach.jmod")),
        home: home.clone(),
        java: home.join("bin/java"),
        facts: JavaFacts {
            major: 21,
            raw_version: "21.0.13.1".to_owned(),
            runtime_line: None,
            vm_line: None,
        },
    }
}

fn spec() -> BridgeSpec {
    BridgeSpec::pipes_only(installation(), "com.jpa.bridge.JmxBridge")
}

/// 起一个假桥，返回（监督者, 存活开关, 信号剧本）。
fn spawn_bridge(
    next_pid: &AtomicUsize,
) -> (
    BridgeProcess<FakeChild>,
    Arc<AtomicBool>,
    Arc<Mutex<Vec<&'static str>>>,
) {
    let alive = Arc::new(AtomicBool::new(true));
    let signals = Arc::new(Mutex::new(Vec::new()));
    let pid = u32::try_from(next_pid.fetch_add(1, Ordering::SeqCst)).unwrap_or(1);
    let child = FakeChild {
        pid,
        alive: Arc::clone(&alive),
        signals: Arc::clone(&signals),
    };
    (BridgeProcess::new(spec(), child, 1_000), alive, signals)
}

fn next_pid() -> AtomicUsize {
    AtomicUsize::new(40_000)
}

// ───────────────────────────── 计划点名的那条 ─────────────────────────────

/// 计划 §Stage 3 原文点名的用例名，逐字保留。
#[test]
fn bridge_counters_are_thread_local() {
    let counter = next_pid();

    // 主线程：起一个桥并干净回收。
    bridge::reset_thread_bridge_counters();
    let baseline_total = bridge::process_totals::snapshot();
    assert_eq!(
        bridge::thread_bridge_counters(),
        (0, 0),
        "清零必须真的清到零"
    );
    {
        let (mut process, alive, _signals) = spawn_bridge(&counter);
        alive.store(false, Ordering::SeqCst);
        assert!(process.reap(false).is_reclaimed());
    }
    assert_eq!(
        bridge::thread_bridge_counters(),
        (1, 1),
        "本线程起了一个、收了一个"
    );

    // 另一个线程：起三个桥，一个都不收。
    let leaked = std::thread::spawn(|| {
        bridge::reset_thread_bridge_counters();
        let counter = next_pid();
        let mut held = Vec::new();
        for _ in 0..3 {
            held.push(spawn_bridge(&counter).0);
        }
        assert_eq!(
            bridge::thread_bridge_counters(),
            (3, 0),
            "还没收的时候就得当场看到泄漏——等线程结束再读已读不到（本地量随线程死）"
        );
        // 必须显式 drop 后再读：`return` 表达式先于局部变量析构求值，
        // 直接把 `thread_bridge_counters()` 写成尾表达式量到的是未回收的中间态。
        drop(held);
        bridge::thread_bridge_counters()
    })
    .join()
    .unwrap();
    // Drop 兜底（§15.6 第 8 条）必须把三个都记成已回收，否则「会话 Drop 必杀」是空话。
    assert_eq!(leaked, (3, 3), "离开作用域的桥必须被 Drop 兜底回收并计数");

    // 关键反证：上面那三个桥**没有**改变主线程的读数。
    assert_eq!(
        bridge::thread_bridge_counters(),
        (1, 1),
        "别的线程起了三个桥，本线程的读数必须一格不动（挡假红）"
    );

    // 而进程总量确实前进了 4 次启动 —— 总量是唯一可以跨线程看的面。
    let after_total = bridge::process_totals::snapshot();
    assert!(
        after_total.0.saturating_sub(baseline_total.0) >= 4,
        "总量要能反映全部四次启动：{baseline_total:?} → {after_total:?}"
    );
    assert!(after_total.1.saturating_sub(baseline_total.1) >= 4);
}

/// 泄漏只在**造它的那个线程**上可见，且不会因别的线程清理而消失（挡假绿）。
#[test]
fn an_unreaped_bridge_stays_visible_on_its_own_thread() {
    let counter = next_pid();

    // 别的线程起两个并正常回收。
    std::thread::spawn(|| {
        bridge::reset_thread_bridge_counters();
        let counter = next_pid();
        for _ in 0..2 {
            let (mut process, alive, _signals) = spawn_bridge(&counter);
            alive.store(false, Ordering::SeqCst);
            let _ = process.reap(false);
        }
    })
    .join()
    .unwrap();

    bridge::reset_thread_bridge_counters();
    let (leaked, _alive, _signals) = spawn_bridge(&counter);
    let (mut tidy, alive, _signals) = spawn_bridge(&counter);
    alive.store(false, Ordering::SeqCst);
    let _ = tidy.reap(false);
    // 故意让 leaked 不被回收：`mem::forget` 是这里唯一的「模拟忘了收」手段，
    // 假桥不持有任何真实资源，forget 它不会泄漏进程或句柄。
    std::mem::forget(leaked);

    assert_eq!(
        bridge::thread_bridge_counters(),
        (2, 1),
        "差一格就是漏了一个桥，且这个差必须在漏它的线程上读得到"
    );
}

// ───────────────────────────── 预算丢弃计数 ─────────────────────────────

/// 丢弃量的「会话内」语义：同一进程里两个会话不得互相把对方的丢弃读进自己的报告。
#[test]
fn budget_drop_counters_do_not_leak_across_threads() {
    let baseline = budget::totals::snapshot();

    budget::reset_drops();
    budget::record_drops(DropKind::Point, 5);
    assert_eq!(budget::dropped_snapshot().points, 5);
    assert!(budget::has_undisclosed_drops(), "有丢弃却没披露就是静默");

    let other = std::thread::spawn(|| {
        budget::reset_drops();
        // 新线程的本地量必须从零开始——它没有参与上一个会话。
        let fresh = budget::dropped_snapshot();
        assert_eq!(fresh.points, 0, "线程本地量不得继承别人的会话");
        budget::record_drop(DropKind::Event);
        budget::dropped_snapshot()
    })
    .join()
    .unwrap();
    assert_eq!((other.points, other.events, other.frames), (0, 1, 0));

    assert_eq!(
        budget::dropped_snapshot().points,
        5,
        "子线程的丢弃不得改写主线程的丢弃台账（挡假红）"
    );
    assert_eq!(budget::dropped_snapshot().events, 0);

    let after = budget::totals::snapshot();
    assert!(after.0.saturating_sub(baseline.0) >= 5 && after.1.saturating_sub(baseline.1) >= 1);

    // 收尾纪律：披露并清零之后，本线程必须回到「没有未披露丢弃」。
    budget::reset_drops();
    assert!(!budget::has_undisclosed_drops());
}

// ───────────────────────────── 协议帧计数 ─────────────────────────────

/// 一帧一帧的解码量也是会话内量：并发读两个桥的 stdout 时不得互相污染。
#[test]
fn protocol_frame_counters_do_not_leak_across_threads() {
    let baseline = protocol::totals::snapshot();

    protocol::reset_frame_counters();
    // 一条合法请求行（协议自造，不依赖别的用例）。
    let request = protocol::request("req-1", "listMBeans", jpa_collector_core::json::Value::Null);
    let line = protocol::encode_line(&request).unwrap();
    let decoded_ok = protocol::decode_line(&line).is_ok();
    assert!(decoded_ok);
    // 一条护栏必然拒绝的行：不是 JSON。
    let decoded_bad = protocol::decode_line(b"not json at all").is_err();
    assert!(decoded_bad);
    let local = protocol::frame_counters();
    assert_eq!((local.0, local.1), (1, 1), "本线程解成一帧、拒一帧");

    let other = std::thread::spawn(|| {
        protocol::reset_frame_counters();
        assert_eq!(protocol::frame_counters(), (0, 0, 0), "新线程从零点起算");
        for _ in 0..7 {
            let _ = protocol::decode_line(b"{");
        }
        protocol::frame_counters()
    })
    .join()
    .unwrap();
    assert_eq!(other.1, 7, "子线程自己那七次拒绝要记在它名下");

    assert_eq!(
        protocol::frame_counters(),
        local,
        "子线程的七次拒绝不能改本线程的读数（挡假红）"
    );

    let after = protocol::totals::snapshot();
    assert!(
        after.0.saturating_sub(baseline.0) >= 1 && after.1.saturating_sub(baseline.1) >= 8,
        "总量要能反映跨线程的全部帧：{baseline:?} → {after:?}"
    );
}

// ───────────────────────────── 台账的跨线程形状 ─────────────────────────────

/// 幂等台账是**唯一允许跨线程共享**的那一面（它是实体而不是本地量）。
///
/// 两个事实一起钉：
///
/// 1. **重放保护在多 producer 下仍然成立**。如果 `SessionLedger` 哪天退化成
///    `thread_local!`，下面的 `spawn` 会直接编译不过（`Send` 不满足），于是
///    「重放保护只在单线程成立」这种缺陷会在门禁里亮红灯而不是在客户机上出现。
/// 2. **`check` 与 `commit` 不提供两步间的原子性**，调用方必须自己持锁跨这两步。
///    拆两步是为了 `Collector::preflight` 的零副作用要求（见 `lifecycle.rs`），不是
///    一个可以裸用的组合——本用例正是在锁内完成这两步，故只启动一次。
#[test]
fn the_ledger_is_the_shared_side_and_counts_collisions_across_threads() {
    use jpa_collector_core::contract::{
        AdapterId, CollectionRequest, CollectionScope, CollectionTarget,
    };
    use jpa_collector_core::lifecycle::{LedgerDecision, SessionLedger};

    let ledger = Arc::new(Mutex::new(SessionLedger::default()));
    let started = Arc::new(AtomicUsize::new(0));
    let deferred = Arc::new(AtomicUsize::new(0));
    let collided = Arc::new(AtomicUsize::new(0));

    let mut threads = Vec::new();
    for _ in 0..8 {
        let ledger = Arc::clone(&ledger);
        let started = Arc::clone(&started);
        let deferred = Arc::clone(&deferred);
        let collided = Arc::clone(&collided);
        threads.push(std::thread::spawn(move || {
            // 指纹四项完全相同 ⇒ 这是同一个请求的八次提交（§7.5 的反面场景）。
            let request = CollectionRequest::new(
                "req-shared",
                AdapterId::JMX,
                CollectionTarget::unverified(30_000),
                CollectionScope::Metrics(Vec::new()),
                budget::OnlineBudget::online_default(1024),
            )
            .unwrap();
            let mut guard = ledger.lock().unwrap();
            match guard.check(&request) {
                LedgerDecision::New => {
                    guard.commit(&request).unwrap();
                    started.fetch_add(1, Ordering::SeqCst);
                }
                LedgerDecision::InFlight(_) | LedgerDecision::Replay { .. } => {
                    deferred.fetch_add(1, Ordering::SeqCst);
                }
                // 不用 `unreachable!()`：线程内 panic 会把 Mutex 打污，后续断言
                // 就只能报 PoisonError 而不是报真正错的那件事。
                LedgerDecision::Conflict { .. } => {
                    collided.fetch_add(1, Ordering::SeqCst);
                }
            }
        }));
    }
    for thread in threads {
        thread.join().unwrap();
    }

    assert_eq!(collided.load(Ordering::SeqCst), 0, "同键同内容不是碰撞");
    assert_eq!(
        started.load(Ordering::SeqCst),
        1,
        "同 request_id 的八次并发提交只能有一次真的启动（§7.5）"
    );
    assert_eq!(deferred.load(Ordering::SeqCst), 7);
    let first_session = {
        let guard = ledger.lock().unwrap();
        assert_eq!(guard.len(), 1, "台账里只该有一条");
        assert_eq!(guard.conflicts(), 0, "重放不产碰撞计数");
        guard
            .check(
                &CollectionRequest::new(
                    "req-shared",
                    AdapterId::JMX,
                    CollectionTarget::unverified(30_000),
                    CollectionScope::Metrics(Vec::new()),
                    budget::OnlineBudget::online_default(1024),
                )
                .unwrap(),
            )
            .existing()
            .expect("已提交的键必须答回原会话身份")
    };

    // 同一个键换一个目标 PID：这不是重放，是碰撞，必须拒且必须计数。
    let hijack = CollectionRequest::new(
        "req-shared",
        AdapterId::JMX,
        CollectionTarget::unverified(31_000),
        CollectionScope::Metrics(Vec::new()),
        budget::OnlineBudget::online_default(1024),
    )
    .unwrap();
    let guard = ledger.lock().unwrap();
    assert!(matches!(
        guard.check(&hijack),
        LedgerDecision::Conflict { .. }
    ));
    assert_eq!(guard.conflicts(), 1, "跨线程的碰撞同样要计入共享面");
    assert_eq!(guard.len(), 1, "被拒的提交不得往台账里添东西");
    assert_eq!(
        guard.check(&hijack).existing(),
        Some(first_session),
        "碰撞答复里的必须是原会话，而不是入侵者的新会话"
    );
}
