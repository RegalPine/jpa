//! 执行体层（JPA-07-006 §20.1 `async_worker` / `cpu_worker` / `blocking_worker`）。
//!
//! 移植自 ADR-001 / POC-01 的实测模型：Tokio 异步层 + 独立 CPU Worker Pool +
//! `spawn_blocking` 阻塞层，配 `Mutex<VecDeque> + Condvar` 有界队列做背压。
//! 移植约束（计划 WP-P1-006）：POC-01 的三个 `cpu_pool` 单测与三个 `cancel` 单测必须
//! 原样保留为回归门禁（ADR-001 N4）。
//!
//! 新增能力（关闭 R-14）：`JobHandle::cancel()` 对**仍在队列中**的作业做主动出队，
//! 并即时计入 `cancelled_in_queue`，不再等到工作线程取到才发现取消。

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::{Duration as StdDuration, Instant};

use tokio::sync::Notify;

/// CPU 密集循环的低成本取消检查工作量函数，移植 POC-01 `metrics::heavy_work`。
///
/// 每 4096 次迭代检查一次取消位，保证取消响应粒度与算力开销可控。
pub fn heavy_work(iters: u64, cancel: &AtomicBool) -> u64 {
    let mut acc: u64 = 0x2545_F491_4F6C_DD1D;
    for i in 0..iters {
        if i & 0xFFF == 0 && cancel.load(Ordering::Relaxed) {
            return acc;
        }
        acc = acc.wrapping_mul(1099511628211).wrapping_add(i) ^ (acc >> 17);
    }
    acc
}

/// 一次性、可克隆、跨线程共享的取消令牌（移植 POC-01 `cancel.rs`）。
#[derive(Clone)]
pub struct CancellationToken {
    flag: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl CancellationToken {
    /// 新建未触发令牌。
    pub fn new() -> Self {
        Self {
            flag: Arc::new(AtomicBool::new(false)),
            notify: Arc::new(Notify::new()),
        }
    }

    /// 发出取消信号；返回 `true` 表示本次调用完成了状态翻转。
    pub fn cancel(&self) -> bool {
        if self.flag.swap(true, Ordering::AcqRel) {
            false
        } else {
            self.notify.notify_waiters();
            true
        }
    }

    /// 是否已取消。
    pub fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Acquire)
    }

    /// 暴露底层原子标志，供 CPU 密集循环做低成本轮询检查。
    pub fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.flag)
    }

    /// 异步等待取消信号；已取消时立即返回。
    pub async fn cancelled(&self) {
        loop {
            // 先注册 waiter 再检查标志，避免与 cancel() 竞争丢唤醒。
            let notified = self.notify.notified();
            if self.is_cancelled() {
                return;
            }
            notified.await;
            if self.is_cancelled() {
                return;
            }
        }
    }
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self::new()
    }
}

/// 执行体结果：要么产出值，要么被取消，要么超时。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cancelable<T> {
    /// 正常完成
    Done(T),
    /// 因取消而放弃
    Cancelled,
}

impl<T> Cancelable<T> {
    /// 是否完成。
    pub fn is_done(&self) -> bool {
        matches!(self, Cancelable::Done(_))
    }

    /// 取出值，被取消时返回 `None`。
    pub fn value(self) -> Option<T> {
        match self {
            Cancelable::Done(v) => Some(v),
            Cancelable::Cancelled => None,
        }
    }
}

/// 让 future 与取消信号竞速；取消优先。
pub async fn with_cancel<F: std::future::Future>(
    token: &CancellationToken,
    fut: F,
) -> Cancelable<F::Output> {
    tokio::select! {
        biased;
        () = token.cancelled() => Cancelable::Cancelled,
        value = fut => Cancelable::Done(value),
    }
}

type JobFn = Box<dyn FnOnce(Arc<AtomicBool>) -> u64 + Send + 'static>;

struct Job {
    id: u64,
    submitted_at: Instant,
    started_at: Arc<Mutex<Option<Instant>>>,
    finished_at: Arc<Mutex<Option<Instant>>>,
    cancel: Arc<AtomicBool>,
    result: Arc<Mutex<Option<u64>>>,
    run: JobFn,
}

/// 已提交作业的控制句柄。
#[derive(Clone)]
pub struct JobHandle {
    id: u64,
    pool: Weak<Inner>,
    finished_at: Arc<Mutex<Option<Instant>>>,
    cancel: Arc<AtomicBool>,
    result: Arc<Mutex<Option<u64>>>,
}

impl JobHandle {
    /// 作业序号，可用于日志与转换记录关联。
    pub fn job_id(&self) -> u64 {
        self.id
    }

    /// 请求取消；返回 `true` 表示信号由本次调用发出。
    ///
    /// R-14 关闭点：作业若仍在队列中，立即主动出队并计入 `cancelled_in_queue`，
    /// 不占用队列容量、也不会再消耗 CPU。
    pub fn cancel(&self) -> bool {
        if let Some(pool) = self.pool.upgrade() {
            pool.remove_queued(self.id);
        }
        if self.is_finished() {
            // 已结束的作业仍允许置位，但语义上不再产生效果
            self.cancel.store(true, Ordering::Release);
            return false;
        }
        !self.cancel.swap(true, Ordering::AcqRel)
    }

    /// 是否已结束（执行完毕或确认取消）。
    pub fn is_finished(&self) -> bool {
        self.finished_at
            .lock()
            .expect("finished_at 锁中毒")
            .is_some()
    }

    /// 等待作业结束，最多 `timeout`；返回作业校验和。
    pub fn wait(&self, timeout: StdDuration) -> Option<u64> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline && !self.is_finished() {
            std::thread::sleep(StdDuration::from_millis(2));
        }
        *self.result.lock().expect("result 锁中毒")
    }
}

struct Inner {
    queue: Mutex<VecDeque<Job>>,
    not_empty: Condvar,
    shutdown: AtomicBool,
    next_id: AtomicU64,
    pending: AtomicUsize,
    running: AtomicUsize,
    completed: AtomicUsize,
    cancelled_in_queue: AtomicUsize,
    cancelled_running: AtomicUsize,
    rejected: AtomicUsize,
    dropped_on_shutdown: AtomicUsize,
    run_ms_total: AtomicU64,
    queue_wait_samples: Mutex<Vec<f64>>,
}

impl Inner {
    fn new() -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            not_empty: Condvar::new(),
            shutdown: AtomicBool::new(false),
            next_id: AtomicU64::new(1),
            pending: AtomicUsize::new(0),
            running: AtomicUsize::new(0),
            completed: AtomicUsize::new(0),
            cancelled_in_queue: AtomicUsize::new(0),
            cancelled_running: AtomicUsize::new(0),
            rejected: AtomicUsize::new(0),
            dropped_on_shutdown: AtomicUsize::new(0),
            run_ms_total: AtomicU64::new(0),
            queue_wait_samples: Mutex::new(Vec::new()),
        }
    }

    fn pop(&self) -> Option<Job> {
        let mut guard = self.queue.lock().expect("队列锁中毒");
        loop {
            if let Some(job) = guard.pop_front() {
                return Some(job);
            }
            if self.shutdown.load(Ordering::Acquire) {
                return None;
            }
            guard = self.not_empty.wait(guard).expect("条件变量锁中毒");
        }
    }

    /// 按句柄主动出队；只有真正摘除该作业的那一次调用递增计数。
    fn remove_queued(&self, id: u64) -> bool {
        let mut guard = self.queue.lock().expect("队列锁中毒");
        if let Some(index) = guard.iter().position(|job| job.id == id) {
            guard.remove(index);
            drop(guard);
            self.pending.fetch_sub(1, Ordering::SeqCst);
            self.cancelled_in_queue.fetch_add(1, Ordering::Relaxed);
            return true;
        }
        false
    }

    fn run_job(&self, job: Job) {
        self.running.fetch_add(1, Ordering::SeqCst);
        self.pending.fetch_sub(1, Ordering::SeqCst);
        let started = Instant::now();
        *job.started_at.lock().expect("started_at 锁中毒") = Some(started);
        self.queue_wait_samples
            .lock()
            .expect("样本锁中毒")
            .push((started - job.submitted_at).as_secs_f64() * 1000.0);

        let outcome = if job.cancel.load(Ordering::Acquire) {
            // 出队前已被取消：直接丢弃，不消耗 CPU。
            self.cancelled_in_queue.fetch_add(1, Ordering::Relaxed);
            None
        } else {
            let work_start = Instant::now();
            let value = (job.run)(Arc::clone(&job.cancel));
            self.run_ms_total
                .fetch_add(work_start.elapsed().as_millis() as u64, Ordering::Relaxed);
            if job.cancel.load(Ordering::Acquire) {
                self.cancelled_running.fetch_add(1, Ordering::Relaxed);
            } else {
                self.completed.fetch_add(1, Ordering::Relaxed);
            }
            Some(value)
        };

        if let Some(value) = outcome {
            *job.result.lock().expect("result 锁中毒") = Some(value);
        }
        *job.finished_at.lock().expect("finished_at 锁中毒") = Some(Instant::now());
        self.running.fetch_sub(1, Ordering::SeqCst);
    }

    /// 关停时清空队列，避免 pending 计数悬空。
    fn drain(&self) {
        let mut guard = self.queue.lock().expect("队列锁中毒");
        let count = guard.len();
        guard.clear();
        drop(guard);
        if count > 0 {
            self.pending.fetch_sub(count, Ordering::SeqCst);
            self.dropped_on_shutdown.fetch_add(count, Ordering::Relaxed);
        }
    }
}

/// 池状态快照。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PoolStats {
    /// 队列中等待的作业数
    pub pending: usize,
    /// 正在执行的作业数
    pub running: usize,
    /// 成功完成数
    pub completed: usize,
    /// 在队列内被取消数（含主动出队即时计数）
    pub cancelled_in_queue: usize,
    /// 已开始执行后被取消数
    pub cancelled_running: usize,
    /// 因队列满或已关停被拒绝数
    pub rejected: usize,
    /// 关停时未执行即丢弃的作业数
    pub dropped_on_shutdown: usize,
    /// 累计 CPU 执行毫秒
    pub run_ms_total: u64,
}

/// 专用 CPU 线程池，与 Tokio 运行时 worker 完全隔离（ADR-001 S2）。
pub struct CpuPool {
    inner: Arc<Inner>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    max_queue: usize,
}

impl CpuPool {
    /// 创建 `threads` 个工作线程、队列容量上限 `max_queue` 的专用线程池。
    pub fn new(threads: usize, max_queue: usize) -> Self {
        let inner = Arc::new(Inner::new());
        let mut handles = Vec::with_capacity(threads);
        for index in 0..threads {
            let worker_inner = Arc::clone(&inner);
            let handle = std::thread::Builder::new()
                .name(format!("cpu-worker-{index}"))
                .spawn(move || {
                    while let Some(job) = worker_inner.pop() {
                        worker_inner.run_job(job);
                    }
                })
                .expect("CPU worker 线程创建失败");
            handles.push(handle);
        }
        Self {
            inner,
            threads: Mutex::new(handles),
            max_queue,
        }
    }

    /// 提交作业；队列超限时拒绝并计数（背压传导给提交方）。
    pub fn submit<F>(&self, run: F) -> Option<JobHandle>
    where
        F: FnOnce(Arc<AtomicBool>) -> u64 + Send + 'static,
    {
        if self.inner.shutdown.load(Ordering::Acquire) {
            self.inner.rejected.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let finished_at = Arc::new(Mutex::new(None));
        let result = Arc::new(Mutex::new(None));
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let job = Job {
            id,
            submitted_at: Instant::now(),
            started_at: Arc::new(Mutex::new(None)),
            finished_at: Arc::clone(&finished_at),
            cancel: Arc::clone(&cancel),
            result: Arc::clone(&result),
            run: Box::new(run),
        };
        let mut guard = self.inner.queue.lock().expect("队列锁中毒");
        if guard.len() >= self.max_queue {
            drop(guard);
            self.inner.rejected.fetch_add(1, Ordering::Relaxed);
            return None;
        }
        guard.push_back(job);
        self.inner.pending.fetch_add(1, Ordering::SeqCst);
        drop(guard);
        self.inner.not_empty.notify_one();
        Some(JobHandle {
            id,
            pool: Arc::downgrade(&self.inner),
            finished_at,
            cancel,
            result,
        })
    }

    /// 当前状态快照。
    pub fn stats(&self) -> PoolStats {
        PoolStats {
            pending: self.inner.pending.load(Ordering::SeqCst),
            running: self.inner.running.load(Ordering::SeqCst),
            completed: self.inner.completed.load(Ordering::Relaxed),
            cancelled_in_queue: self.inner.cancelled_in_queue.load(Ordering::Relaxed),
            cancelled_running: self.inner.cancelled_running.load(Ordering::Relaxed),
            rejected: self.inner.rejected.load(Ordering::Relaxed),
            dropped_on_shutdown: self.inner.dropped_on_shutdown.load(Ordering::Relaxed),
            run_ms_total: self.inner.run_ms_total.load(Ordering::Relaxed),
        }
    }

    /// 已执行作业的入队等待样本（毫秒）。
    pub fn queue_wait_samples(&self) -> Vec<f64> {
        self.inner
            .queue_wait_samples
            .lock()
            .expect("样本锁中毒")
            .clone()
    }

    /// 队列等待时间分位数，`q ∈ [0,1]`；无样本时返回 0。
    pub fn queue_wait_percentile(&self, q: f64) -> f64 {
        let mut samples = self.queue_wait_samples();
        if samples.is_empty() {
            return 0.0;
        }
        samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let index = ((samples.len() - 1) as f64 * q.clamp(0.0, 1.0)).round() as usize;
        samples[index]
    }

    /// 停止接收新作业、丢弃排队作业并等待存量作业执行完毕。
    pub fn shutdown(&self) {
        self.inner.shutdown.store(true, Ordering::Release);
        self.inner.drain();
        self.inner.not_empty.notify_all();
        let mut threads = self.threads.lock().expect("线程锁中毒");
        while let Some(handle) = threads.pop() {
            let _ = handle.join();
        }
    }
}

impl Drop for CpuPool {
    fn drop(&mut self) {
        // 兜底唤醒：正常路径应先调用 `shutdown()` 完成 join。
        self.inner.shutdown.store(true, Ordering::Release);
        self.inner.drain();
        self.inner.not_empty.notify_all();
        if let Ok(mut threads) = self.threads.lock() {
            threads.clear();
        }
    }
}

/// 阻塞 I/O 执行体：`spawn_blocking` + 并发许可上限（JPA-07-006 §9.2）。
///
/// 不占用 Tokio worker，也不与 CPU 池混用，避免阻塞调用拖垮定时器。
pub struct BlockingPool {
    permits: Arc<tokio::sync::Semaphore>,
    running: Arc<AtomicUsize>,
    completed: Arc<AtomicUsize>,
}

impl BlockingPool {
    /// 以最大并发 `max_concurrency` 构造。
    pub fn new(max_concurrency: usize) -> Self {
        Self {
            permits: Arc::new(tokio::sync::Semaphore::new(max_concurrency.max(1))),
            running: Arc::new(AtomicUsize::new(0)),
            completed: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// 当前在跑数量。
    pub fn running(&self) -> usize {
        self.running.load(Ordering::SeqCst)
    }

    /// 累计完成数量。
    pub fn completed(&self) -> usize {
        self.completed.load(Ordering::Relaxed)
    }

    /// 提交阻塞闭包；取消信号在取得许可后仍会被检查一次，已取消则不再执行。
    pub fn spawn<T, F>(&self, token: CancellationToken, f: F) -> tokio::task::JoinHandle<Option<T>>
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        let permits = Arc::clone(&self.permits);
        let running = Arc::clone(&self.running);
        let completed = Arc::clone(&self.completed);
        tokio::task::spawn_blocking(move || {
            let Ok(_guard) = permits.try_acquire_owned() else {
                return None;
            };
            if token.is_cancelled() {
                return None;
            }
            running.fetch_add(1, Ordering::SeqCst);
            let value = f();
            running.fetch_sub(1, Ordering::SeqCst);
            completed.fetch_add(1, Ordering::Relaxed);
            Some(value)
        })
    }
}

/// 调度侧的作业路由表：按执行类别决定投往哪个池。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WorkerRouting {
    /// CPU 密集是否使用专用池；`false` 表示由调用方降级处理
    pub cpu_to_pool: bool,
}

/// 路由决策：执行类别 → 目标池。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkerKind {
    /// Tokio 异步任务
    Async,
    /// 专用 CPU 线程池
    Cpu,
    /// spawn_blocking 池
    Blocking,
    /// 外部进程
    External,
}

impl WorkerKind {
    /// 规范标签。
    pub fn label(self) -> &'static str {
        match self {
            WorkerKind::Async => "ASYNC",
            WorkerKind::Cpu => "CPU_POOL",
            WorkerKind::Blocking => "BLOCKING_POOL",
            WorkerKind::External => "EXTERNAL_PROCESS",
        }
    }
}

/// 由执行类别推导目标工作池（§5.3 + §9）。
pub fn route(class: crate::core::definition::ExecutionClass) -> WorkerKind {
    use crate::core::definition::ExecutionClass as C;
    match class {
        C::AsyncIo | C::Mixed => WorkerKind::Async,
        C::CpuIntensive => WorkerKind::Cpu,
        C::BlockingIo | C::LongRunning => WorkerKind::Blocking,
        C::ExternalProcess => WorkerKind::External,
    }
}

/// 池与路由的组合视图，供 `TaskManager` 持有。
pub struct WorkerHost {
    /// CPU 专用池
    pub cpu: CpuPool,
    /// 阻塞池
    pub blocking: BlockingPool,
    /// 路由开关
    pub routing: WorkerRouting,
    /// 已登记的作业句柄
    handles: Mutex<HashMap<crate::kernel::TaskId, JobHandle>>,
}

impl WorkerHost {
    /// 以 CPU 线程数与队列上限构造。
    pub fn new(cpu_threads: usize, cpu_queue: usize, blocking_permits: usize) -> Self {
        Self {
            cpu: CpuPool::new(cpu_threads, cpu_queue),
            blocking: BlockingPool::new(blocking_permits),
            routing: WorkerRouting { cpu_to_pool: true },
            handles: Mutex::new(HashMap::new()),
        }
    }

    /// 登记句柄，便于按任务取消。
    pub fn register(&self, task_id: crate::kernel::TaskId, handle: JobHandle) {
        self.handles
            .lock()
            .expect("句柄表锁中毒")
            .insert(task_id, handle);
    }

    /// 按任务取消，返回是否命中句柄。
    pub fn cancel(&self, task_id: crate::kernel::TaskId) -> bool {
        let handle = self.handles.lock().expect("句柄表锁中毒").remove(&task_id);
        match handle {
            Some(handle) => handle.cancel(),
            None => false,
        }
    }

    /// 句柄表当前规模，用于测试与 `doctor` 自检。
    pub fn tracked(&self) -> usize {
        self.handles.lock().expect("句柄表锁中毒").len()
    }

    /// 关停底层 CPU 池。
    pub fn shutdown(&self) {
        self.cpu.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // —— POC-01 回归门禁（ADR-001 N4）：以下三条与 poc/poc-01-execution-model 逐字对应 ——

    #[test]
    fn executes_and_returns_checksums() {
        let pool = CpuPool::new(2, 16);
        let mut handles = Vec::new();
        for _ in 0..6 {
            handles.push(pool.submit(|cancel| heavy_work(50_000, &cancel)).unwrap());
        }
        for handle in &handles {
            assert!(handle.wait(StdDuration::from_secs(10)).is_some());
        }
        let stats = pool.stats();
        pool.shutdown();
        assert_eq!(stats.completed, 6);
        assert_eq!(stats.pending, 0);
        assert_eq!(stats.running, 0);
    }

    #[test]
    fn queued_jobs_are_dropped_when_cancelled() {
        let pool = CpuPool::new(1, 32);
        let blocker = pool
            .submit(|_cancel| heavy_work(3_000_000, &AtomicBool::new(false)))
            .unwrap();
        let victim = pool
            .submit(|cancel| heavy_work(3_000_000, &cancel))
            .unwrap();
        assert!(victim.cancel());
        blocker.cancel();
        pool.shutdown();
        let final_stats = pool.stats();
        assert_eq!(final_stats.pending, 0);
        assert_eq!(final_stats.running, 0);
        assert!(
            final_stats.cancelled_in_queue + final_stats.cancelled_running >= 1,
            "至少一个作业应体现取消效果: {final_stats:?}"
        );
    }

    #[test]
    fn rejects_when_queue_is_full() {
        let pool = CpuPool::new(1, 1);
        let first = pool.submit(|cancel| heavy_work(1_000_000, &cancel));
        let second = pool.submit(|cancel| heavy_work(10, &cancel));
        assert!(first.is_some());
        // 队列容量 1：第二条要么入队成功，要么被拒绝，不允许无界增长。
        if second.is_none() {
            assert!(pool.stats().rejected >= 1);
        }
        if let Some(handle) = second {
            assert!(handle.wait(StdDuration::from_secs(30)).is_some());
        }
        if let Some(handle) = first {
            handle.cancel();
        }
        pool.shutdown();
    }

    // —— POC-01 cancel.rs 回归 ——

    #[test]
    fn cancel_flips_once_and_is_visible_in_clones() {
        let token = CancellationToken::new();
        assert!(!token.is_cancelled());
        assert!(token.cancel());
        assert!(!token.cancel(), "重复取消不应再次翻转状态");
        let clone = token.clone();
        assert!(clone.is_cancelled());
        assert!(clone.flag().load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn cancelled_completes_when_signalled() {
        let token = CancellationToken::new();
        let waiter = {
            let token = token.clone();
            tokio::spawn(async move {
                token.cancelled().await;
                true
            })
        };
        tokio::time::sleep(StdDuration::from_millis(20)).await;
        token.cancel();
        let observed = tokio::time::timeout(StdDuration::from_secs(2), waiter)
            .await
            .expect("取消信号未被观察到的等待超时")
            .expect("等待任务不应 panic");
        assert!(observed);
    }

    #[tokio::test]
    async fn cancelled_returns_immediately_when_already_cancelled() {
        let token = CancellationToken::new();
        token.cancel();
        tokio::time::timeout(StdDuration::from_millis(200), token.cancelled())
            .await
            .expect("已取消的令牌应立即完成等待");
    }

    // —— R-14 关闭证据：队列内取消即时出队并计数 ——

    #[test]
    fn cancel_dequeues_and_counts_immediately() {
        let pool = CpuPool::new(1, 8);
        // 先占满唯一工作线程，后续作业只会在队列里等待
        let blocker = pool
            .submit(|cancel| heavy_work(100_000_000, &cancel))
            .unwrap();
        let mut queued = Vec::new();
        for _ in 0..4 {
            queued.push(pool.submit(|cancel| heavy_work(64, &cancel)).unwrap());
        }
        // blocker 可能已被唯一工作线程取走，因此只断言排队作业仍在队列内
        let before_pending = pool.stats().pending;
        assert!(
            before_pending >= 4,
            "被 blocker 压住的 4 个作业必须仍在队列中: {before_pending}"
        );
        let before = pool.stats().cancelled_in_queue;
        assert!(queued[0].cancel());
        // 取消瞬间即计数，无需等待工作线程取到该作业
        let after = pool.stats();
        assert_eq!(after.cancelled_in_queue, before + 1, "取消必须即时计数");
        // 队列容量必须在取消瞬间释放。这里用区间而非相等：当 blocker 尚未被
        // 唯一工作线程取走时，两次 stats() 之间工作线程可能又取走一个瞬时作业，
        // pending 因此可能下降多于 1；这不否定「同步出队」这一被验性质。
        assert!(
            after.pending < before_pending,
            "取消必须立即释放队列容量: {before_pending} → {}",
            after.pending
        );
        for handle in &queued[1..] {
            handle.cancel();
        }
        blocker.cancel();
        pool.shutdown();
        let final_stats = pool.stats();
        assert_eq!(final_stats.pending, 0);
        assert_eq!(final_stats.running, 0);
        // blocker 既可能已被唯一工作线程取走（不计入队列取消），
        // 也可能仍在队列中（计入），因此这里断言计数落在可解释的区间内。
        assert!(
            final_stats.cancelled_in_queue >= before + 4
                && final_stats.cancelled_in_queue <= before + 5,
            "队列取消计数必须与提交数吻合: {}",
            final_stats.cancelled_in_queue
        );
    }

    #[test]
    fn shutdown_leaves_no_pending_accounting() {
        let pool = CpuPool::new(1, 8);
        let handles: Vec<_> = (0..4)
            .map(|_| pool.submit(|cancel| heavy_work(1_000, &cancel)).unwrap())
            .collect();
        // 不逐个取消，直接关停：队列残留必须被记账清零
        drop(handles);
        pool.shutdown();
        let stats = pool.stats();
        assert_eq!(stats.pending, 0, "关停后不得残留 pending");
        assert_eq!(stats.running, 0);
        assert!(stats.dropped_on_shutdown + stats.completed >= 1);
    }

    #[tokio::test]
    async fn blocking_pool_caps_concurrency() {
        let pool = BlockingPool::new(2);
        let mut tasks = Vec::new();
        for _ in 0..6 {
            tasks.push(pool.spawn(CancellationToken::new(), || 1u32));
        }
        let mut done = 0;
        for task in tasks {
            if task.await.unwrap().is_some() {
                done += 1;
            }
        }
        // 许可 2、同一批内未等待释放：允许部分被拒，但计数必须自洽
        assert_eq!(pool.completed(), done);
        assert_eq!(pool.running(), 0);
    }

    #[tokio::test]
    async fn with_cancel_pre_over_completion() {
        let token = CancellationToken::new();
        token.cancel();
        let outcome = with_cancel(&token, async { 42u32 }).await;
        assert_eq!(outcome, Cancelable::Cancelled);
        let fresh = CancellationToken::new();
        assert_eq!(with_cancel(&fresh, async { 7u32 }).await.value(), Some(7));
    }

    #[test]
    fn routes_execution_classes() {
        use crate::core::definition::ExecutionClass as C;
        assert_eq!(route(C::CpuIntensive), WorkerKind::Cpu);
        assert_eq!(route(C::AsyncIo), WorkerKind::Async);
        assert_eq!(route(C::BlockingIo), WorkerKind::Blocking);
        assert_eq!(route(C::ExternalProcess), WorkerKind::External);
    }

    #[test]
    fn worker_host_cancels_by_task() {
        // D-24（⇒ R-29 第四例）：原写法向 **1 线程**的池提交 `heavy_work(1_000)`（微秒量级）
        // 后立刻取消。工作线程常在主线程走到 `host.cancel()` 之前就把作业跑完，而
        // `JobHandle::cancel()` 对已结束作业按设计返回 `false`（只置位、不再产生效果）
        // ⇒ 断言变成赌调度，门禁全量并行下已两次红（ABORTED-20261130T230505Z、
        // ABORTED-20261201T004220Z）。改成作业自己「报告已开始并轮询取消信号」，
        // 于是 cancel 时 `is_finished()` 必为 false——断言与调度无关，不再依赖墙钟运气。
        let host = WorkerHost::new(1, 4, 2);
        let task_id = crate::kernel::TaskId::new();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let handle = host
            .cpu
            .submit(move |cancel| {
                let _ = tx.send(());
                let started = Instant::now();
                while !cancel.load(Ordering::Acquire)
                    && started.elapsed() < StdDuration::from_secs(5)
                {
                    std::thread::sleep(StdDuration::from_millis(2));
                }
                0
            })
            .unwrap();
        rx.recv().expect("作业未进入运行态");
        host.register(task_id, handle);
        assert_eq!(host.tracked(), 1);
        assert!(
            host.cancel(task_id),
            "运行中的作业必须由本次调用发出取消信号"
        );
        assert_eq!(host.tracked(), 0);
        assert!(!host.cancel(task_id), "未登记的句柄不得误报成功");
        host.shutdown();
    }
}
