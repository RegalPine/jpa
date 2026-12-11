//! POC-01 共享 Application Service：混合负载执行模型实验。
//!
//! Desktop 与 CLI 通过同一 `run()` 入口调用，仅注入不同的 `ProgressSink`
//! （JPA-09-004 §4.3 第 9 项、§4.6 第 5 条）。

use crate::cancel::CancellationToken;
use crate::cpu_pool::CpuPool;
use crate::metrics;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::task::{AbortHandle, JoinSet};

/// CPU 密集任务的执行位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecMode {
    /// 直接在 Tokio 运行时线程上执行 CPU 密集工作（对照组）。
    Naive,
    /// 交由独立 CPU Worker Pool 执行（假设方案）。
    Isolated,
}

impl ExecMode {
    pub fn label(self) -> &'static str {
        match self {
            ExecMode::Naive => "naive-runtime",
            ExecMode::Isolated => "isolated-pool",
        }
    }
}

/// 单次实验的负载参数（JPA-09-004 §4.4）。
#[derive(Debug, Clone)]
pub struct LoadProfile {
    pub name: &'static str,
    pub async_io_tasks: usize,
    pub cpu_tasks: usize,
    pub blocking_tasks: usize,
    pub batches: usize,
    pub batch_bytes: usize,
    pub channel_cap: usize,
    pub memory_budget_bytes: usize,
    pub long_tasks: usize,
    pub token_cancels: usize,
    pub abort_cancels: usize,
    pub timeout_tasks: usize,
    pub runtime_workers: usize,
    pub cpu_pool_threads: usize,
    pub cpu_queue_cap: usize,
    pub probe_interval: Duration,
    pub cancel_after: Duration,
    pub timeout_after: Duration,
    pub long_task_duration: Duration,
    pub chunk_iters: u64,
    pub async_io_file_bytes: usize,
    pub blocking_file_bytes: usize,
    pub starvation_threshold_ms: f64,
}

impl LoadProfile {
    /// §4.4 初始实验参数：100 异步 I/O + 10 CPU + 5 阻塞 I/O + 分批大数据 + 随机取消/超时。
    pub fn standard() -> LoadProfile {
        LoadProfile {
            name: "standard",
            async_io_tasks: 100,
            cpu_tasks: 10,
            blocking_tasks: 5,
            batches: 200,
            batch_bytes: 256 * 1024,
            channel_cap: 8,
            // 预算低于队列理论占用（cap × batch = 2 MB），用于验证护栏先于队列极限生效。
            memory_budget_bytes: 1280 * 1024,
            long_tasks: 20,
            token_cancels: 8,
            abort_cancels: 4,
            timeout_tasks: 4,
            runtime_workers: 4,
            cpu_pool_threads: 4,
            cpu_queue_cap: 32,
            probe_interval: Duration::from_millis(25),
            cancel_after: Duration::from_millis(1500),
            timeout_after: Duration::from_millis(2000),
            long_task_duration: Duration::from_millis(8000),
            chunk_iters: 1_000_000,
            async_io_file_bytes: 128 * 1024,
            blocking_file_bytes: 1024 * 1024,
            starvation_threshold_ms: 100.0,
        }
    }

    /// 用于 Desktop/CLI 共用服务验证的轻量负载。
    pub fn minimal() -> LoadProfile {
        LoadProfile {
            name: "minimal",
            async_io_tasks: 20,
            cpu_tasks: 2,
            blocking_tasks: 1,
            batches: 40,
            channel_cap: 4,
            memory_budget_bytes: 512 * 1024,
            long_tasks: 4,
            token_cancels: 1,
            abort_cancels: 1,
            timeout_tasks: 1,
            ..Self::standard()
        }
    }

    pub fn total_units(&self) -> usize {
        self.async_io_tasks
            + self.cpu_tasks
            + self.blocking_tasks
            // 流水线分为背压阶段与预算护栏阶段，各 `batches` 批次。
            + self.batches * 2
            + self.long_tasks
    }
}

/// 进度快照，供两种前端消费。
#[derive(Debug, Clone)]
pub struct ProgressSnapshot {
    pub stage: &'static str,
    pub done: usize,
    pub total: usize,
    pub ratio: f64,
    pub held_bytes: usize,
    pub elapsed_ms: u64,
}

/// 前端进度接收器：CLI 打印，Desktop 走事件通道。
pub trait ProgressSink: Send + Sync {
    fn on_progress(&self, snapshot: &ProgressSnapshot);
}

/// CLI 前端：最多每秒打印一行进度。
#[derive(Default)]
pub struct CliSink {
    last_emit_ms: AtomicU64,
    lines: AtomicUsize,
}

impl CliSink {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn emitted(&self) -> usize {
        self.lines.load(Ordering::Relaxed)
    }
}

impl ProgressSink for CliSink {
    fn on_progress(&self, snapshot: &ProgressSnapshot) {
        let last = self.last_emit_ms.load(Ordering::Relaxed);
        if last != 0 && snapshot.elapsed_ms.saturating_sub(last) < 1000 {
            return;
        }
        self.last_emit_ms
            .store(snapshot.elapsed_ms, Ordering::Relaxed);
        self.lines.fetch_add(1, Ordering::Relaxed);
        println!(
            "[cli] {:>6} ms  stage={:<10} progress={}/{} ({:.1}%)  held={}",
            snapshot.elapsed_ms,
            snapshot.stage,
            snapshot.done,
            snapshot.total,
            snapshot.ratio * 100.0,
            metrics::human_bytes(snapshot.held_bytes)
        );
    }
}

/// Desktop 前端：把进度事件推入通道，模拟 UI 订阅。
pub struct DesktopSink {
    tx: tokio::sync::mpsc::UnboundedSender<ProgressSnapshot>,
}

impl DesktopSink {
    pub fn channel() -> (Self, tokio::sync::mpsc::UnboundedReceiver<ProgressSnapshot>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        (Self { tx }, rx)
    }
}

impl ProgressSink for DesktopSink {
    fn on_progress(&self, snapshot: &ProgressSnapshot) {
        let _ = self.tx.send(snapshot.clone());
    }
}

struct Progress {
    done: AtomicUsize,
    total: usize,
    stage: Mutex<&'static str>,
}

impl Progress {
    fn new(total: usize) -> Self {
        Self {
            done: AtomicUsize::new(0),
            total,
            stage: Mutex::new("init"),
        }
    }

    fn bump(&self) {
        self.done.fetch_add(1, Ordering::Relaxed);
    }

    fn set_stage(&self, stage: &'static str) {
        *self.stage.lock().expect("stage 锁中毒") = stage;
    }

    fn snapshot(&self, started: Instant, held_bytes: usize) -> ProgressSnapshot {
        let done = self.done.load(Ordering::Relaxed);
        let stage = *self.stage.lock().expect("stage 锁中毒");
        ProgressSnapshot {
            stage,
            done,
            total: self.total,
            ratio: if self.total == 0 {
                0.0
            } else {
                done as f64 / self.total as f64
            },
            held_bytes,
            elapsed_ms: started.elapsed().as_millis() as u64,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LongKind {
    Token,
    Abort,
    Timeout,
    Normal,
}

struct Counters {
    probe_latency_ms: Mutex<Vec<f64>>,
    overshoot_ms: Mutex<Vec<f64>>,
    cancel_latency_ms: Mutex<Vec<f64>>,
    queue_wait_ms: Mutex<Vec<f64>>,
    stage_seq: Mutex<Vec<&'static str>>,
    pipelines: Mutex<Vec<PipelineOutcome>>,
    async_io_completed: AtomicUsize,
    async_io_bytes: AtomicUsize,
    io_checksum: AtomicU64,
    blocking_completed: AtomicUsize,
    blocking_bytes: AtomicUsize,
    cpu_completed: AtomicUsize,
    cpu_checksum: AtomicU64,
    cpu_run_ms: AtomicU64,
    long_completed: AtomicUsize,
    long_cancelled: AtomicUsize,
    long_aborted: AtomicUsize,
    long_timed_out: AtomicUsize,
    progress_updates: AtomicUsize,
    progress_non_monotonic: AtomicUsize,
    task_failures: AtomicUsize,
}

impl Counters {
    fn new() -> Self {
        Self {
            probe_latency_ms: Mutex::new(Vec::new()),
            overshoot_ms: Mutex::new(Vec::new()),
            cancel_latency_ms: Mutex::new(Vec::new()),
            queue_wait_ms: Mutex::new(Vec::new()),
            stage_seq: Mutex::new(Vec::new()),
            pipelines: Mutex::new(Vec::new()),
            async_io_completed: AtomicUsize::new(0),
            async_io_bytes: AtomicUsize::new(0),
            io_checksum: AtomicU64::new(0),
            blocking_completed: AtomicUsize::new(0),
            blocking_bytes: AtomicUsize::new(0),
            cpu_completed: AtomicUsize::new(0),
            cpu_checksum: AtomicU64::new(0),
            cpu_run_ms: AtomicU64::new(0),
            long_completed: AtomicUsize::new(0),
            long_cancelled: AtomicUsize::new(0),
            long_aborted: AtomicUsize::new(0),
            long_timed_out: AtomicUsize::new(0),
            progress_updates: AtomicUsize::new(0),
            progress_non_monotonic: AtomicUsize::new(0),
            task_failures: AtomicUsize::new(0),
        }
    }
}

/// 单段流水线的结果。
#[derive(Debug, Clone)]
pub struct PipelineOutcome {
    pub label: &'static str,
    pub batches_requested: usize,
    pub produced: usize,
    pub consumed: usize,
    pub backpressure: usize,
    pub budget_breaches: usize,
    pub held_peak_bytes: usize,
    pub held_end_bytes: usize,
    pub checksum: u64,
}

impl Default for PipelineOutcome {
    fn default() -> Self {
        Self {
            label: "n/a",
            batches_requested: 0,
            produced: 0,
            consumed: 0,
            backpressure: 0,
            budget_breaches: 0,
            held_peak_bytes: 0,
            held_end_bytes: 0,
            checksum: 0,
        }
    }
}

impl PipelineOutcome {
    fn raw_lines(&self) -> Vec<String> {
        vec![
            format!(
                "{}_batches_requested={}",
                self.label, self.batches_requested
            ),
            format!("{}_produced={}", self.label, self.produced),
            format!("{}_consumed={}", self.label, self.consumed),
            format!("{}_backpressure={}", self.label, self.backpressure),
            format!("{}_budget_breaches={}", self.label, self.budget_breaches),
            format!(
                "{}_held_peak_mb={:.3}",
                self.label,
                self.held_peak_bytes as f64 / (1024.0 * 1024.0)
            ),
            format!("{}_held_end_bytes={}", self.label, self.held_end_bytes),
            format!("{}_checksum={}", self.label, self.checksum),
        ]
    }
}

/// 单次实验的结构化结果。
#[derive(Debug, Clone, Default)]
pub struct RunReport {
    pub run_name: String,
    pub mode: String,
    pub wall_ms: u64,
    pub probe_count: usize,
    pub probe_p50_ms: f64,
    pub probe_p95_ms: f64,
    pub probe_p99_ms: f64,
    pub probe_max_ms: f64,
    pub probe_starved: usize,
    pub overshoot_count: usize,
    pub overshoot_p50_ms: f64,
    pub overshoot_p95_ms: f64,
    pub overshoot_p99_ms: f64,
    pub overshoot_max_ms: f64,
    pub overshoot_starved: usize,
    pub pipeline1: PipelineOutcome,
    pub pipeline2: PipelineOutcome,
    pub cancel_count: usize,
    pub cancel_p50_ms: f64,
    pub cancel_p95_ms: f64,
    pub cancel_max_ms: f64,
    pub cpu_queue_wait_p95_ms: f64,
    pub async_io_completed: usize,
    pub async_io_expected: usize,
    pub async_io_mb: f64,
    pub io_checksum: u64,
    pub blocking_completed: usize,
    pub blocking_mb: f64,
    pub cpu_completed: usize,
    pub cpu_run_ms: u64,
    pub cpu_checksum: u64,
    pub long_completed: usize,
    pub long_cancelled: usize,
    pub long_aborted: usize,
    pub long_timed_out: usize,
    pub progress_updates: usize,
    pub progress_non_monotonic: usize,
    pub task_failures: usize,
    pub pool_pending: usize,
    pub pool_running: usize,
    pub pool_completed: usize,
    pub pool_cancelled_in_queue: usize,
    pub pool_cancelled_running: usize,
    pub pool_rejected: usize,
    pub user_ms: f64,
    pub sys_ms: f64,
    pub cpu_core_avg: f64,
    pub peak_rss_mb: f64,
    pub stage_seq: Vec<String>,
    pub probe_samples: Vec<f64>,
    pub overshoot_samples: Vec<f64>,
    pub cancel_samples: Vec<f64>,
}

impl RunReport {
    /// 输出可归档的原始指标行（JPA-09-004 §22.3 证据要求）。
    pub fn raw_lines(&self) -> Vec<String> {
        let mut rows: Vec<(String, String)> = Vec::new();
        let mut push = |key: &str, value: String| rows.push((key.to_string(), value));
        push("run_name", self.run_name.clone());
        push("mode", self.mode.clone());
        push("wall_ms", self.wall_ms.to_string());
        push("probe_count", self.probe_count.to_string());
        push("probe_p50_ms", format!("{:.3}", self.probe_p50_ms));
        push("probe_p95_ms", format!("{:.3}", self.probe_p95_ms));
        push("probe_p99_ms", format!("{:.3}", self.probe_p99_ms));
        push("probe_max_ms", format!("{:.3}", self.probe_max_ms));
        push("probe_starved", self.probe_starved.to_string());
        push("overshoot_count", self.overshoot_count.to_string());
        push("overshoot_p50_ms", format!("{:.3}", self.overshoot_p50_ms));
        push("overshoot_p95_ms", format!("{:.3}", self.overshoot_p95_ms));
        push("overshoot_p99_ms", format!("{:.3}", self.overshoot_p99_ms));
        push("overshoot_max_ms", format!("{:.3}", self.overshoot_max_ms));
        push("overshoot_starved", self.overshoot_starved.to_string());
        for line in self
            .pipeline1
            .raw_lines()
            .into_iter()
            .chain(self.pipeline2.raw_lines())
        {
            if let Some((key, value)) = line.split_once('=') {
                push(key, value.to_string());
            }
        }
        push("cancel_count", self.cancel_count.to_string());
        push("cancel_p50_ms", format!("{:.3}", self.cancel_p50_ms));
        push("cancel_p95_ms", format!("{:.3}", self.cancel_p95_ms));
        push("cancel_max_ms", format!("{:.3}", self.cancel_max_ms));
        push(
            "cpu_queue_wait_p95_ms",
            format!("{:.3}", self.cpu_queue_wait_p95_ms),
        );
        push("async_io_completed", self.async_io_completed.to_string());
        push("async_io_expected", self.async_io_expected.to_string());
        push("async_io_mb", format!("{:.3}", self.async_io_mb));
        push("io_checksum", self.io_checksum.to_string());
        push("blocking_completed", self.blocking_completed.to_string());
        push("blocking_mb", format!("{:.3}", self.blocking_mb));
        push("cpu_completed", self.cpu_completed.to_string());
        push("cpu_run_ms", self.cpu_run_ms.to_string());
        push("cpu_checksum", self.cpu_checksum.to_string());
        push("long_completed", self.long_completed.to_string());
        push("long_cancelled", self.long_cancelled.to_string());
        push("long_aborted", self.long_aborted.to_string());
        push("long_timed_out", self.long_timed_out.to_string());
        push("progress_updates", self.progress_updates.to_string());
        push(
            "progress_non_monotonic",
            self.progress_non_monotonic.to_string(),
        );
        push("task_failures", self.task_failures.to_string());
        push("pool_pending", self.pool_pending.to_string());
        push("pool_running", self.pool_running.to_string());
        push("pool_completed", self.pool_completed.to_string());
        push(
            "pool_cancelled_in_queue",
            self.pool_cancelled_in_queue.to_string(),
        );
        push(
            "pool_cancelled_running",
            self.pool_cancelled_running.to_string(),
        );
        push("pool_rejected", self.pool_rejected.to_string());
        push("user_ms", format!("{:.1}", self.user_ms));
        push("sys_ms", format!("{:.1}", self.sys_ms));
        push("cpu_core_avg", format!("{:.3}", self.cpu_core_avg));
        push("peak_rss_mb", format!("{:.3}", self.peak_rss_mb));
        push("stage_seq", self.stage_seq.join(">"));
        push(
            "probe_samples_ms",
            self.probe_samples
                .iter()
                .map(|value| format!("{value:.3}"))
                .collect::<Vec<_>>()
                .join(","),
        );
        push(
            "overshoot_samples_ms",
            self.overshoot_samples
                .iter()
                .map(|value| format!("{value:.3}"))
                .collect::<Vec<_>>()
                .join(","),
        );
        push(
            "cancel_samples_ms",
            self.cancel_samples
                .iter()
                .map(|value| format!("{value:.3}"))
                .collect::<Vec<_>>()
                .join(","),
        );
        rows.into_iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect()
    }

    fn field(&self, key: &str) -> String {
        self.raw_lines()
            .into_iter()
            .find(|line| line.starts_with(&format!("{key}=")))
            .map(|line| {
                line.split_once('=')
                    .map(|(_, v)| v.to_string())
                    .unwrap_or_default()
            })
            .unwrap_or_default()
    }
}

/// 执行一次混合负载实验。
pub async fn run(load: &LoadProfile, mode: ExecMode, sink: Arc<dyn ProgressSink>) -> RunReport {
    let load = Arc::new(load.clone());
    let started = Instant::now();
    let r0 = metrics::sample_resources();
    let counters = Arc::new(Counters::new());
    let stop = Arc::new(AtomicBool::new(false));
    let progress = Arc::new(Progress::new(load.total_units()));
    let held_bytes = Arc::new(AtomicUsize::new(0));
    let pool = Arc::new(CpuPool::new(load.cpu_pool_threads, load.cpu_queue_cap));
    let temp_dir = temp_dir_for(&load, mode);

    let _ = std::fs::remove_dir_all(&temp_dir);
    tokio::fs::create_dir_all(&temp_dir)
        .await
        .expect("临时目录创建失败");

    // 观测类任务独立管理：业务阶段全部结束后再关闭，避免无限循环阻塞收敛。
    let probe_handle = tokio::spawn(probe_loop(
        Arc::clone(&counters),
        Arc::clone(&stop),
        load.probe_interval,
    ));
    let reporter_handle = tokio::spawn(reporter_loop(
        Arc::clone(&progress),
        sink,
        Arc::clone(&counters),
        Arc::clone(&stop),
        Arc::clone(&held_bytes),
        started,
    ));

    let mut tasks = JoinSet::new();

    // 阶段启动顺序固定，保证两种模式的调度压力形态可比。
    progress.set_stage("cpu");
    spawn_cpu_phase(
        &pool,
        &load,
        mode,
        Arc::clone(&counters),
        Arc::clone(&progress),
        &mut tasks,
    );

    progress.set_stage("async-io");
    for index in 0..load.async_io_tasks {
        tasks.spawn(async_io_task(
            index,
            temp_dir.clone(),
            Arc::clone(&load),
            Arc::clone(&counters),
            Arc::clone(&progress),
        ));
    }

    progress.set_stage("blocking-io");
    for index in 0..load.blocking_tasks {
        tasks.spawn(blocking_io_task(
            index,
            temp_dir.clone(),
            Arc::clone(&load),
            Arc::clone(&counters),
            Arc::clone(&progress),
            CancellationToken::new(),
        ));
    }

    progress.set_stage("pipeline");
    tasks.spawn(pipeline_task(
        Arc::clone(&load),
        Arc::clone(&counters),
        Arc::clone(&progress),
        Arc::clone(&held_bytes),
    ));

    progress.set_stage("cancel");
    tasks.spawn(cancel_phase_supervisor(
        Arc::clone(&load),
        Arc::clone(&counters),
        Arc::clone(&progress),
    ));

    while let Some(result) = tasks.join_next().await {
        if result.is_err() {
            counters.task_failures.fetch_add(1, Ordering::Relaxed);
        }
    }

    progress.set_stage("finish");
    stop.store(true, Ordering::Release);
    let _ = probe_handle.await;
    let _ = reporter_handle.await;

    pool.shutdown();
    let pool_stats = pool.stats();
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;

    let r1 = metrics::sample_resources();
    let wall_ms = started.elapsed().as_millis() as u64;
    let mut probes = counters
        .probe_latency_ms
        .lock()
        .expect("样本锁中毒")
        .clone();
    let mut overshoots = counters.overshoot_ms.lock().expect("样本锁中毒").clone();
    let mut cancels = counters
        .cancel_latency_ms
        .lock()
        .expect("样本锁中毒")
        .clone();
    let mut queue_waits = pool.queue_wait_samples();
    if let Ok(guard) = counters.queue_wait_ms.lock() {
        queue_waits.extend(guard.iter().copied());
    }
    let probe_starved = probes
        .iter()
        .filter(|value| **value > load.starvation_threshold_ms)
        .count();
    let overshoot_starved = overshoots
        .iter()
        .filter(|value| **value > load.starvation_threshold_ms)
        .count();
    let pipelines = counters.pipelines.lock().expect("流水线锁中毒").clone();
    let pipeline1 = pipelines
        .iter()
        .find(|outcome| outcome.label == "p1")
        .cloned()
        .unwrap_or_default();
    let pipeline2 = pipelines
        .iter()
        .find(|outcome| outcome.label == "p2")
        .cloned()
        .unwrap_or_default();
    let stage_seq: Vec<String> = counters
        .stage_seq
        .lock()
        .expect("阶段锁中毒")
        .iter()
        .map(|value| (*value).to_string())
        .collect();

    RunReport {
        run_name: load.name.to_string(),
        mode: mode.label().to_string(),
        wall_ms,
        probe_count: probes.len(),
        probe_p50_ms: metrics::percentile(&mut probes, 50.0),
        probe_p95_ms: metrics::percentile(&mut probes, 95.0),
        probe_p99_ms: metrics::percentile(&mut probes, 99.0),
        probe_max_ms: metrics::percentile(&mut probes, 100.0),
        probe_starved,
        overshoot_count: overshoots.len(),
        overshoot_p50_ms: metrics::percentile(&mut overshoots, 50.0),
        overshoot_p95_ms: metrics::percentile(&mut overshoots, 95.0),
        overshoot_p99_ms: metrics::percentile(&mut overshoots, 99.0),
        overshoot_max_ms: metrics::percentile(&mut overshoots, 100.0),
        overshoot_starved,
        pipeline1,
        pipeline2,
        cancel_count: cancels.len(),
        cancel_p50_ms: metrics::percentile(&mut cancels, 50.0),
        cancel_p95_ms: metrics::percentile(&mut cancels, 95.0),
        cancel_max_ms: metrics::percentile(&mut cancels, 100.0),
        cpu_queue_wait_p95_ms: metrics::percentile(&mut queue_waits, 95.0),
        async_io_completed: counters.async_io_completed.load(Ordering::Relaxed),
        async_io_expected: load.async_io_tasks,
        async_io_mb: counters.async_io_bytes.load(Ordering::Relaxed) as f64 / (1024.0 * 1024.0),
        io_checksum: counters.io_checksum.load(Ordering::Relaxed),
        blocking_completed: counters.blocking_completed.load(Ordering::Relaxed),
        blocking_mb: counters.blocking_bytes.load(Ordering::Relaxed) as f64 / (1024.0 * 1024.0),
        cpu_completed: counters.cpu_completed.load(Ordering::Relaxed),
        cpu_run_ms: if mode == ExecMode::Isolated {
            pool_stats.run_ms_total
        } else {
            counters.cpu_run_ms.load(Ordering::Relaxed)
        },
        cpu_checksum: counters.cpu_checksum.load(Ordering::Relaxed),
        long_completed: counters.long_completed.load(Ordering::Relaxed),
        long_cancelled: counters.long_cancelled.load(Ordering::Relaxed),
        long_aborted: counters.long_aborted.load(Ordering::Relaxed),
        long_timed_out: counters.long_timed_out.load(Ordering::Relaxed),
        progress_updates: counters.progress_updates.load(Ordering::Relaxed),
        progress_non_monotonic: counters.progress_non_monotonic.load(Ordering::Relaxed),
        task_failures: counters.task_failures.load(Ordering::Relaxed),
        pool_pending: pool_stats.pending,
        pool_running: pool_stats.running,
        pool_completed: pool_stats.completed,
        pool_cancelled_in_queue: pool_stats.cancelled_in_queue,
        pool_cancelled_running: pool_stats.cancelled_running,
        pool_rejected: pool_stats.rejected,
        user_ms: r1.user_ms - r0.user_ms,
        sys_ms: r1.sys_ms - r0.sys_ms,
        cpu_core_avg: if wall_ms == 0 {
            0.0
        } else {
            (r1.user_ms - r0.user_ms + (r1.sys_ms - r0.sys_ms)) / wall_ms as f64
        },
        peak_rss_mb: r1.maxrss_bytes as f64 / (1024.0 * 1024.0),
        probe_samples: probes.clone(),
        overshoot_samples: overshoots.clone(),
        cancel_samples: cancels.clone(),
        stage_seq,
    }
}

fn temp_dir_for(load: &LoadProfile, mode: ExecMode) -> PathBuf {
    std::env::temp_dir().join(format!(
        "jpa-poc-01-{}-{}-{}",
        load.name,
        mode.label(),
        std::process::id()
    ))
}

/// 饥饿探针：同时度量定时唤醒超出量与 spawn-to-poll 延迟。
///
/// 定时超出量是主指标：核心 Worker 被 CPU 作业占满时，sleep 的实际唤醒
/// 会晚于预定时刻，直接反映运行时调度延迟。
async fn probe_loop(counters: Arc<Counters>, stop: Arc<AtomicBool>, interval: Duration) {
    while !stop.load(Ordering::Acquire) {
        let began = Instant::now();
        let submitted = Instant::now();
        let poll_ns = Arc::new(AtomicU64::new(0));
        let observed = Arc::clone(&poll_ns);
        let child = tokio::spawn(async move {
            observed.store(submitted.elapsed().as_nanos() as u64, Ordering::Relaxed);
        });
        tokio::time::sleep(interval).await;
        let overshoot_ms = began.elapsed().as_secs_f64() * 1000.0 - interval.as_secs_f64() * 1000.0;
        if child.await.is_ok() {
            let poll_ms = poll_ns.load(Ordering::Relaxed) as f64 / 1_000_000.0;
            counters
                .probe_latency_ms
                .lock()
                .expect("样本锁中毒")
                .push(poll_ms);
            counters
                .overshoot_ms
                .lock()
                .expect("样本锁中毒")
                .push(overshoot_ms.max(0.0));
        }
    }
    // 让最后一批探针完成落账。
    tokio::time::sleep(Duration::from_millis(100)).await;
}

/// 进度上报循环：每 100ms 向前端推送一次快照。
async fn reporter_loop(
    progress: Arc<Progress>,
    sink: Arc<dyn ProgressSink>,
    counters: Arc<Counters>,
    stop: Arc<AtomicBool>,
    held_bytes: Arc<AtomicUsize>,
    started: Instant,
) {
    let mut last_done = 0usize;
    while !stop.load(Ordering::Acquire) {
        let snapshot = progress.snapshot(started, held_bytes.load(Ordering::Relaxed));
        if snapshot.done < last_done {
            counters
                .progress_non_monotonic
                .fetch_add(1, Ordering::Relaxed);
        }
        last_done = snapshot.done;
        counters
            .stage_seq
            .lock()
            .expect("阶段锁中毒")
            .push(snapshot.stage);
        counters.progress_updates.fetch_add(1, Ordering::Relaxed);
        sink.on_progress(&snapshot);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// CPU 阶段：按模式选择 Tokio 直接执行或独立线程池执行。
fn spawn_cpu_phase(
    pool: &Arc<CpuPool>,
    load: &Arc<LoadProfile>,
    mode: ExecMode,
    counters: Arc<Counters>,
    progress: Arc<Progress>,
    tasks: &mut JoinSet<()>,
) {
    // 末尾两个作业用于观测"运行中取消"的响应时延。
    let cancel_from = load.cpu_tasks.saturating_sub(2);
    for index in 0..load.cpu_tasks {
        let iters = load.chunk_iters;
        let cancel_after = load.cancel_after;
        match mode {
            ExecMode::Naive => {
                let token = CancellationToken::new();
                let flag = token.flag();
                let finished = Arc::new(AtomicBool::new(false));
                let watch_finished = Arc::clone(&finished);
                let task_counters = Arc::clone(&counters);
                let task_progress = Arc::clone(&progress);
                tasks.spawn(async move {
                    let began = Instant::now();
                    let value = metrics::heavy_work(iters, &flag);
                    record_cpu_result(task_counters, task_progress, value, began);
                    finished.store(true, Ordering::Release);
                });
                if index >= cancel_from {
                    let watch_counters = Arc::clone(&counters);
                    tasks.spawn(async move {
                        tokio::time::sleep(cancel_after).await;
                        let t0 = Instant::now();
                        token.cancel();
                        while !watch_finished.load(Ordering::Acquire)
                            && t0.elapsed() < Duration::from_secs(5)
                        {
                            tokio::time::sleep(Duration::from_millis(1)).await;
                        }
                        watch_counters
                            .cancel_latency_ms
                            .lock()
                            .expect("样本锁中毒")
                            .push(t0.elapsed().as_secs_f64() * 1000.0);
                    });
                }
            }
            ExecMode::Isolated => {
                let Some(handle) = pool.submit(move |cancel: Arc<AtomicBool>| -> u64 {
                    metrics::heavy_work(iters, &cancel)
                }) else {
                    counters.task_failures.fetch_add(1, Ordering::Relaxed);
                    continue;
                };
                let job_counters = Arc::clone(&counters);
                let job_progress = Arc::clone(&progress);
                let watch_handle = handle.clone();
                tasks.spawn(async move {
                    let deadline = Instant::now() + Duration::from_secs(60);
                    while !handle.is_finished() && Instant::now() < deadline {
                        tokio::time::sleep(Duration::from_millis(2)).await;
                    }
                    // 已完成，此处非阻塞读取结果。
                    if let Some(value) = handle.wait(Duration::ZERO) {
                        job_counters
                            .cpu_checksum
                            .fetch_xor(value, Ordering::Relaxed);
                        job_counters.cpu_completed.fetch_add(1, Ordering::Relaxed);
                        job_progress.bump();
                    }
                });
                if index >= cancel_from {
                    let watch_counters = Arc::clone(&counters);
                    tasks.spawn(async move {
                        tokio::time::sleep(cancel_after).await;
                        let t0 = Instant::now();
                        watch_handle.cancel();
                        while !watch_handle.is_finished() && t0.elapsed() < Duration::from_secs(5) {
                            tokio::time::sleep(Duration::from_millis(1)).await;
                        }
                        watch_counters
                            .cancel_latency_ms
                            .lock()
                            .expect("样本锁中毒")
                            .push(t0.elapsed().as_secs_f64() * 1000.0);
                    });
                }
            }
        }
    }
}

fn record_cpu_result(counters: Arc<Counters>, progress: Arc<Progress>, value: u64, began: Instant) {
    counters.cpu_checksum.fetch_xor(value, Ordering::Relaxed);
    counters
        .cpu_run_ms
        .fetch_add(began.elapsed().as_millis() as u64, Ordering::Relaxed);
    counters.cpu_completed.fetch_add(1, Ordering::Relaxed);
    progress.bump();
}

/// 异步 I/O 任务：写入 -> 抖动等待 -> 读取校验 -> 删除。
async fn async_io_task(
    index: usize,
    dir: PathBuf,
    load: Arc<LoadProfile>,
    counters: Arc<Counters>,
    progress: Arc<Progress>,
) {
    let mut rng = metrics::Lcg::new(0xA5A5_0000 + index as u64);
    let path = dir.join(format!("async-io-{index:03}.bin"));
    let words = load.async_io_file_bytes / 8;
    let payload: Vec<u8> = (0..words)
        .flat_map(|_| rng.next_u64().to_le_bytes())
        .collect();

    if tokio::fs::write(&path, &payload).await.is_err() {
        return;
    }
    let jitter = Duration::from_millis(5 + (rng.next_f64() * 35.0) as u64);
    tokio::time::sleep(jitter).await;
    match tokio::fs::read(&path).await {
        Ok(data) => {
            let sum = checksum(&data);
            counters
                .async_io_bytes
                .fetch_add(data.len(), Ordering::Relaxed);
            counters.io_checksum.fetch_xor(sum, Ordering::Relaxed);
            counters.async_io_completed.fetch_add(1, Ordering::Relaxed);
        }
        Err(_) => return,
    }
    let _ = tokio::fs::remove_file(&path).await;
    progress.bump();
}

/// 阻塞 I/O 任务：通过 `spawn_blocking` 隔离到专用线程。
async fn blocking_io_task(
    index: usize,
    dir: PathBuf,
    load: Arc<LoadProfile>,
    counters: Arc<Counters>,
    progress: Arc<Progress>,
    cancel: CancellationToken,
) {
    let mut total = 0usize;
    let mut checksum_value: u64 = 0;
    for round in 0..3usize {
        if cancel.is_cancelled() {
            return;
        }
        let path = dir.join(format!("blocking-io-{index:03}-{round}.bin"));
        let size = load.blocking_file_bytes;
        let result = tokio::task::spawn_blocking(move || -> std::io::Result<(usize, u64)> {
            let mut rng = metrics::Lcg::new(0xB10C_0000 + index as u64 * 100 + round as u64);
            let payload: Vec<u8> = (0..size / 8)
                .flat_map(|_| rng.next_u64().to_le_bytes())
                .collect();
            std::fs::write(&path, &payload)?;
            // 模拟不可 await 的同步阻塞调用。
            std::thread::sleep(Duration::from_millis(30));
            let data = std::fs::read(&path)?;
            let sum = checksum(&data);
            std::fs::remove_file(&path)?;
            Ok((data.len(), sum))
        })
        .await;

        match result {
            Ok(Ok((len, sum))) => {
                total += len;
                checksum_value ^= sum;
            }
            _ => return,
        }
    }
    counters.blocking_bytes.fetch_add(total, Ordering::Relaxed);
    counters
        .io_checksum
        .fetch_xor(checksum_value, Ordering::Relaxed);
    counters.blocking_completed.fetch_add(1, Ordering::Relaxed);
    progress.bump();
}

fn checksum(data: &[u8]) -> u64 {
    let mut sum: u64 = 0;
    for word in data.chunks_exact(8) {
        let mut buf = [0u8; 8];
        buf.copy_from_slice(word);
        sum = sum.wrapping_add(u64::from_le_bytes(buf));
    }
    sum
}

/// 一段流水线的参数。
#[derive(Clone, Copy)]
struct PipelineSpec {
    label: &'static str,
    batches: usize,
    cap: usize,
    budget_bytes: usize,
    seed: u64,
}

/// 有界 Channel 流水线：分为背压阶段（P1）与内存预算阶段（P2）。
async fn pipeline_task(
    load: Arc<LoadProfile>,
    counters: Arc<Counters>,
    progress: Arc<Progress>,
    held_bytes: Arc<AtomicUsize>,
) {
    // P1：预算宽松（覆盖全部批次在途占用），只受有界队列约束。
    let p1 = run_pipeline(
        &load,
        &progress,
        &held_bytes,
        PipelineSpec {
            label: "p1",
            batches: load.batches,
            cap: load.channel_cap,
            budget_bytes: load.batch_bytes * load.batches,
            seed: 0xDA7A_0001,
        },
    )
    .await;
    // P2：预算低于队列理论占用，验证护栏能提前停下。
    let p2 = run_pipeline(
        &load,
        &progress,
        &held_bytes,
        PipelineSpec {
            label: "p2",
            batches: load.batches,
            cap: load.channel_cap,
            budget_bytes: load.memory_budget_bytes,
            seed: 0xDA7A_0002,
        },
    )
    .await;
    counters
        .pipelines
        .lock()
        .expect("流水线锁中毒")
        .extend([p1, p2]);
}

struct PipelineStats {
    produced: AtomicUsize,
    consumed: AtomicUsize,
    backpressure: AtomicUsize,
    breaches: AtomicUsize,
    peak_bytes: AtomicUsize,
    checksum: AtomicU64,
}

/// 执行一段生产者/消费者流水线，返回该段结果。
async fn run_pipeline(
    load: &Arc<LoadProfile>,
    progress: &Arc<Progress>,
    held_bytes: &Arc<AtomicUsize>,
    spec: PipelineSpec,
) -> PipelineOutcome {
    let PipelineSpec {
        label,
        batches,
        cap,
        budget_bytes,
        seed,
    } = spec;
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(cap);
    // 共用前端的实时占用仪表，因此两段流水线复用同一个计数源。
    let held = Arc::clone(held_bytes);
    let stats = Arc::new(PipelineStats {
        produced: AtomicUsize::new(0),
        consumed: AtomicUsize::new(0),
        backpressure: AtomicUsize::new(0),
        breaches: AtomicUsize::new(0),
        peak_bytes: AtomicUsize::new(0),
        checksum: AtomicU64::new(0),
    });

    let producer = {
        let held = Arc::clone(&held);
        let stats = Arc::clone(&stats);
        let load = Arc::clone(load);
        tokio::spawn(async move {
            let mut rng = metrics::Lcg::new(seed);
            for _ in 0..batches {
                if held.load(Ordering::Acquire) + load.batch_bytes > budget_bytes {
                    // 内存预算护栏：超限即停止投递新批次（安全降级）。
                    stats.breaches.fetch_add(1, Ordering::Relaxed);
                    break;
                }
                let mut batch: Vec<u8> = (0..load.batch_bytes / 8)
                    .flat_map(|_| rng.next_u64().to_le_bytes())
                    .collect();
                held.fetch_add(load.batch_bytes, Ordering::AcqRel);
                stats
                    .peak_bytes
                    .fetch_max(held.load(Ordering::Acquire), Ordering::Relaxed);
                loop {
                    match tx.try_send(std::mem::take(&mut batch)) {
                        Ok(()) => {
                            stats.produced.fetch_add(1, Ordering::Relaxed);
                            break;
                        }
                        Err(tokio::sync::mpsc::error::TrySendError::Full(payload)) => {
                            // 队列满：记录背压并退避重试。
                            stats.backpressure.fetch_add(1, Ordering::Relaxed);
                            batch = payload;
                            tokio::time::sleep(Duration::from_millis(2)).await;
                        }
                        Err(tokio::sync::mpsc::error::TrySendError::Closed(payload)) => {
                            release(&held, payload.len());
                            break;
                        }
                    }
                }
            }
        })
    };

    let consumer = {
        let held = Arc::clone(&held);
        let stats = Arc::clone(&stats);
        let progress = Arc::clone(progress);
        tokio::spawn(async move {
            let mut rng = metrics::Lcg::new(seed ^ 0x5EED);
            while let Some(batch) = rx.recv().await {
                let len = batch.len();
                stats
                    .checksum
                    .fetch_xor(checksum(&batch), Ordering::Relaxed);
                // 模拟反序列化/归一化处理耗时（带抖动）。
                let work = Duration::from_millis(rng.next_range(2, 7));
                tokio::time::sleep(work).await;
                stats.consumed.fetch_add(1, Ordering::Relaxed);
                release(&held, len);
                progress.bump();
            }
        })
    };

    let _ = producer.await;
    let _ = consumer.await;
    let held_end_bytes = held.load(Ordering::Acquire);
    held.store(0, Ordering::Release);
    PipelineOutcome {
        label,
        batches_requested: batches,
        produced: stats.produced.load(Ordering::Relaxed),
        consumed: stats.consumed.load(Ordering::Relaxed),
        backpressure: stats.backpressure.load(Ordering::Relaxed),
        budget_breaches: stats.breaches.load(Ordering::Relaxed),
        held_peak_bytes: stats.peak_bytes.load(Ordering::Relaxed),
        held_end_bytes,
        checksum: stats.checksum.load(Ordering::Relaxed),
    }
}

fn release(held: &AtomicUsize, bytes: usize) {
    held.fetch_sub(bytes, Ordering::AcqRel);
}

/// 取消/超时监督者：按类别发起取消并测量响应时延。
async fn cancel_phase_supervisor(
    load: Arc<LoadProfile>,
    counters: Arc<Counters>,
    progress: Arc<Progress>,
) {
    let mut handles: Vec<AbortHandle> = Vec::new();
    let mut jobs = Vec::new();
    for index in 0..load.long_tasks {
        let kind = if index < load.token_cancels {
            LongKind::Token
        } else if index < load.token_cancels + load.abort_cancels {
            LongKind::Abort
        } else if index < load.token_cancels + load.abort_cancels + load.timeout_tasks {
            LongKind::Timeout
        } else {
            LongKind::Normal
        };
        let token = CancellationToken::new();
        let finished = Arc::new(AtomicBool::new(false));
        let duration = if kind == LongKind::Normal {
            Duration::from_millis(800)
        } else {
            load.long_task_duration
        };
        let apply_timeout = kind == LongKind::Timeout;
        let task_counters = Arc::clone(&counters);
        let task_progress = Arc::clone(&progress);
        let observed_token = token.clone();
        let observed_finished = Arc::clone(&finished);
        let timeout_after = load.timeout_after;
        let handle = tokio::spawn(async move {
            let body = async {
                let mut elapsed = Duration::ZERO;
                let chunk = Duration::from_millis(50);
                while elapsed < duration {
                    tokio::select! {
                        _ = observed_token.cancelled() => {
                            task_counters.long_cancelled.fetch_add(1, Ordering::Relaxed);
                            return true;
                        }
                        _ = tokio::time::sleep(chunk) => {}
                    }
                    elapsed += chunk;
                }
                task_counters.long_completed.fetch_add(1, Ordering::Relaxed);
                false
            };
            let _outcome = if apply_timeout {
                match tokio::time::timeout(timeout_after, body).await {
                    Ok(_) => false,
                    Err(_) => {
                        task_counters.long_timed_out.fetch_add(1, Ordering::Relaxed);
                        true
                    }
                }
            } else {
                body.await
            };
            observed_finished.store(true, Ordering::Release);
            task_progress.bump();
        });
        handles.push(handle.abort_handle());
        jobs.push((kind, token, finished));
    }

    let mut watchers = Vec::new();
    for (index, (kind, token, finished)) in jobs.into_iter().enumerate() {
        let counters = Arc::clone(&counters);
        let cancel_after = load.cancel_after;
        match kind {
            LongKind::Token => {
                watchers.push(tokio::spawn(async move {
                    let t0 = Instant::now();
                    token.cancel();
                    while !finished.load(Ordering::Acquire) && t0.elapsed() < Duration::from_secs(5)
                    {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                    counters
                        .cancel_latency_ms
                        .lock()
                        .expect("样本锁中毒")
                        .push(t0.elapsed().as_secs_f64() * 1000.0);
                }));
            }
            LongKind::Abort => {
                let handle = handles[index].clone();
                watchers.push(tokio::spawn(async move {
                    tokio::time::sleep(cancel_after).await;
                    let t0 = Instant::now();
                    handle.abort();
                    while !handle.is_finished() && t0.elapsed() < Duration::from_secs(5) {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                    counters.long_aborted.fetch_add(1, Ordering::Relaxed);
                    counters
                        .cancel_latency_ms
                        .lock()
                        .expect("样本锁中毒")
                        .push(t0.elapsed().as_secs_f64() * 1000.0);
                }));
            }
            _ => {}
        }
    }
    for watcher in watchers {
        let _ = watcher.await;
    }
    for handle in handles {
        // 等待长任务收敛；abort 后的任务属预期路径，不计入失败。
        let deadline = Instant::now() + Duration::from_secs(10);
        while !handle.is_finished() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        if !handle.is_finished() {
            counters.task_failures.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Desktop/CLI 共用服务的可比性摘要。
#[derive(Debug, Clone, Default)]
pub struct ServiceParity {
    pub cli: RunReport,
    pub desktop: RunReport,
    pub business_counters_match: bool,
    pub desktop_events: usize,
    pub cli_updates: usize,
    /// 前端侧（展示策略）差异说明，不影响业务计数。
    pub frontend_notes: Vec<String>,
}

pub fn parity_summary(cli: RunReport, desktop: RunReport) -> ServiceParity {
    let business_counters_match = cli.io_checksum == desktop.io_checksum
        && cli.pipeline1.checksum == desktop.pipeline1.checksum
        && cli.async_io_completed == desktop.async_io_completed
        && cli.async_io_expected == desktop.async_io_expected
        && cli.pipeline1.produced == desktop.pipeline1.produced
        && cli.pipeline1.consumed == desktop.pipeline1.consumed
        && cli.long_completed == desktop.long_completed
        && cli.long_cancelled == desktop.long_cancelled
        && cli.long_aborted == desktop.long_aborted
        && cli.long_timed_out == desktop.long_timed_out
        && cli.progress_non_monotonic == 0
        && desktop.progress_non_monotonic == 0
        && cli.task_failures == 0
        && desktop.task_failures == 0;
    ServiceParity {
        desktop_events: desktop.progress_updates,
        cli_updates: cli.progress_updates,
        business_counters_match,
        frontend_notes: Vec::new(),
        cli,
        desktop,
    }
}

impl ServiceParity {
    /// 关键业务字段对照，用于报告呈现。
    pub fn compare_lines(&self) -> Vec<String> {
        [
            "io_checksum",
            "p1_checksum",
            "p1_produced",
            "p1_consumed",
            "async_io_completed",
            "async_io_expected",
            "long_completed",
            "long_cancelled",
            "long_aborted",
            "long_timed_out",
            "task_failures",
        ]
        .into_iter()
        .map(|key| {
            format!(
                "{key}: cli={} desktop={}",
                self.cli.field(key),
                self.desktop.field(key)
            )
        })
        .collect()
    }
}
