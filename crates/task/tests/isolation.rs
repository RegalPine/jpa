//! DoD3 证据（JPA-09-002 §5 DoD3、ADR-001 S2/S3、JPA-07-006 §9）：
//! CPU 密集作业被隔离在专用线程池内，不得拖垮 Tokio 的定时器与事件循环。
//!
//! 这是 POC-01 结论在正式 Crate 上的复测：POC-01 是在实验工程里证明的，
//! DoD3 要求的是**产品代码**里那条真实路径（`jpa-task` 的 `CpuPool`）依然成立。
//!
//! Desktop 侧的离屏帧间隔断言位于 `crates/app-desktop/tests/isolation.rs`：
//! `jpa-task` 不可能反向依赖入口 Crate（JPA-09-003 §5.3 禁止边），
//! 因此该断言只能落在入口 Crate 的测试里，差异已登记。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use jpa_task::{CpuPool, WorkerHost};

/// 采样窗口：够长以覆盖线程调度抖动，又不至于让测试跑几十秒。
const PROBE_TICK: Duration = Duration::from_millis(10);
const PROBE_WINDOW: Duration = Duration::from_millis(700);
/// DoD3 门槛（JPA-09-002 §5 DoD3）。
const OVERSHOOT_P99_LIMIT_MS: f64 = 100.0;

fn percentile(samples: &[f64], quantile: f64) -> f64 {
    assert!(!samples.is_empty(), "必须有样本才能算分位数");
    let mut sorted = samples.to_vec();
    sorted.sort_by(f64::total_cmp);
    let index = ((sorted.len() - 1) as f64 * quantile).round() as usize;
    sorted[index]
}

/// 让一个 CPU 核心持续忙碌约 `millis` 毫秒，并在期间响应取消位。
fn busy_for(millis: u64) -> impl Fn(Arc<AtomicBool>) -> u64 + Send + 'static {
    move |cancel: Arc<AtomicBool>| {
        let begin = Instant::now();
        let mut acc = 0u64;
        while begin.elapsed() < Duration::from_millis(millis) {
            acc = acc.wrapping_add(jpa_task::heavy_work(200_000, &cancel));
            if cancel.load(Ordering::Relaxed) {
                break;
            }
        }
        acc
    }
}

#[test]
fn cpu_pool_saturation_keeps_tokio_timer_overshoot_under_100ms() {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let host = Arc::new(WorkerHost::new(cores, cores * 8 + 8, 4));

    // 把专用 CPU 池彻底打满：线程数的 3 倍作业，每条约 250ms。
    let mut jobs = Vec::new();
    for _ in 0..cores * 3 {
        jobs.push(
            host.cpu
                .submit(busy_for(250))
                .expect("队列上限已按 3 倍线程数放大，必须接收"),
        );
    }
    // 必须**等**到饱和状态再断言。`submit()` 只是入队，worker 线程取走作业需要
    // 时间；直接读 stats 会偶发拿到 `running: 0`（门禁轮实测复现过），那是测试的
    // 竞态而不是隔离失效。等待有上限，超时后仍按原语义失败并报出最后一次快照。
    let deadline = Instant::now() + Duration::from_millis(2_000);
    let mut stats = host.cpu.stats();
    while Instant::now() < deadline && !(stats.running >= 1 && stats.pending >= 1) {
        std::thread::sleep(PROBE_TICK);
        stats = host.cpu.stats();
    }
    assert!(
        stats.running >= 1 && stats.pending >= 1,
        "2s 内没有出现「在跑 + 排队」的饱和状态，CPU 池隔离前提不成立：{stats:?}"
    );

    // 只给 Tokio 2 个 worker：若 CPU 作业误入 Tokio，定时器必然被拖长。
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("jpa-timer-probe")
        .enable_time()
        .build()
        .expect("Tokio 运行时必须可建");

    let samples: Arc<Mutex<Vec<f64>>> = Arc::new(Mutex::new(Vec::new()));
    let stop = Arc::new(AtomicBool::new(false));

    runtime.block_on(async {
        let (probe_samples, probe_stop) = (Arc::clone(&samples), Arc::clone(&stop));
        let probe = tokio::spawn(async move {
            while !probe_stop.load(Ordering::Acquire) {
                let begin = Instant::now();
                tokio::time::sleep(PROBE_TICK).await;
                let overshoot =
                    begin.elapsed().as_secs_f64() * 1_000.0 - PROBE_TICK.as_secs_f64() * 1_000.0;
                probe_samples
                    .lock()
                    .expect("样本锁中毒")
                    .push(overshoot.max(0.0));
            }
        });
        tokio::time::sleep(PROBE_WINDOW).await;
        stop.store(true, Ordering::Release);
        probe.await.expect("探针任务不得 panic");
    });

    let values = samples.lock().expect("样本锁中毒").clone();
    let p50 = percentile(&values, 0.50);
    let p95 = percentile(&values, 0.95);
    let p99 = percentile(&values, 0.99);
    let max = percentile(&values, 1.0);
    eprintln!(
        "DoD3 定时器 overshoot（ms）：样本 {}，p50 {p50:.3}，p95 {p95:.3}，p99 {p99:.3}，max {max:.3}；CPU 池 {:?}",
        values.len(),
        host.cpu.stats()
    );

    assert!(
        values.len() >= 20,
        "采样窗口内至少要有 20 个 tick 才有统计意义，实际 {}",
        values.len()
    );
    assert!(
        p99 < OVERSHOOT_P99_LIMIT_MS,
        "CPU 池满载期间 Tokio 定时器 p99 overshoot 必须 < {OVERSHOOT_P99_LIMIT_MS} ms，实际 {p99:.3} ms（max {max:.3} ms）"
    );
    // 反向确认探针真的在被抢占有压环境下工作：CPU 池确实跑过作业
    let after = host.cpu.stats();
    assert!(
        after.completed >= 1 || after.run_ms_total >= 1,
        "满载窗口内 CPU 池必须真的执行过作业：{after:?}"
    );

    for job in jobs {
        job.wait(Duration::from_secs(10)).expect("作业必须收尾");
    }
    host.shutdown();
}

#[test]
fn queued_job_cancellation_frees_the_pool_without_blocking_the_caller() {
    // R-14 的关闭口径：排队中的作业按句柄取消后，队列深度与计数必须**立即**变化，
    // 而不是等到工作线程真的取到它才发现被取消。
    let pool = CpuPool::new(1, 16);
    let occupying = pool.submit(busy_for(400)).expect("首条作业必须入队");
    // 等工作线程真的取走它，保证后续 4 条确实停在队列里
    let deadline = Instant::now() + Duration::from_secs(5);
    while pool.stats().running == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut queued = Vec::new();
    for _ in 0..4 {
        queued.push(pool.submit(busy_for(50)).expect("队列容量 16，必须接收"));
    }
    let before = pool.stats();
    assert_eq!(before.pending, 4, "四条作业应全部停在队列里：{before:?}");
    assert_eq!(before.cancelled_in_queue, 0);

    let begin = Instant::now();
    assert!(queued.remove(1).cancel(), "排队中的作业必须可取消");
    let elapsed = begin.elapsed();

    let after = pool.stats();
    assert_eq!(after.pending, 3, "取消必须立刻把作业移出队列：{after:?}");
    assert_eq!(
        after.cancelled_in_queue, 1,
        "cancelled_in_queue 必须即时计数"
    );
    assert!(
        elapsed < Duration::from_millis(50),
        "取消不得等工作线程取到才发现，实际耗时 {elapsed:?}"
    );

    drop(queued);
    occupying
        .wait(Duration::from_secs(10))
        .expect("占用作业必须收尾");
    pool.shutdown();
    let final_stats = pool.stats();
    assert_eq!(final_stats.pending, 0, "关停后不得残留排队作业");
}

#[test]
fn blocking_and_cpu_pools_do_not_share_slots() {
    // §9.2：阻塞 I/O 走 spawn_blocking 且受许可上限约束，不占用 CPU 专用线程。
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("Tokio 运行时必须可建");
    let host = WorkerHost::new(2, 16, 2);
    let gate = Arc::new(AtomicBool::new(false));

    runtime.block_on(async {
        let mut blocking = Vec::new();
        for _ in 0..6 {
            let gate = Arc::clone(&gate);
            blocking.push(
                host.blocking
                    .spawn(jpa_task::CancellationToken::new(), move || {
                        while !gate.load(Ordering::Acquire) {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                    }),
            );
        }
        let cpu = host.cpu.submit(busy_for(120)).expect("CPU 作业必须入池");

        // 阻塞池许可只有 2：6 条长阻塞作业在跑，CPU 作业不受影响。
        let begin = Instant::now();
        let value = cpu.wait(Duration::from_secs(10)).expect("CPU 作业必须完成");
        let cpu_elapsed = begin.elapsed();
        assert!(value > 0, "演示作业必须返回校验和");
        assert!(
            cpu_elapsed < Duration::from_millis(4_000),
            "阻塞作业不得拖住 CPU 池，实际 {cpu_elapsed:?}"
        );
        assert_eq!(host.blocking.running(), 2, "阻塞池并发必须被许可上限卡住");

        gate.store(true, Ordering::Release);
        for task in blocking {
            let _ = task.await;
        }
        assert_eq!(host.blocking.running(), 0, "许可必须全部归还");
        assert_eq!(host.blocking.completed(), 2, "只有拿到许可的两条会执行");
    });

    host.shutdown();
}
