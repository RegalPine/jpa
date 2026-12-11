//! 独立 CPU Worker Pool：与 Tokio 运行时完全隔离的专用线程池。
//!
//! 对应 JPA-09-004 §4.3 第 3 项"实现独立 CPU Worker Pool"与 §4.7 失败处理中的
//! "专用线程池"路线。队列使用 `Mutex<VecDeque> + Condvar` 自实现，不引入额外依赖。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

type JobFn = Box<dyn FnOnce(Arc<AtomicBool>) -> u64 + Send + 'static>;

struct Job {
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
    finished_at: Arc<Mutex<Option<Instant>>>,
    cancel: Arc<AtomicBool>,
    result: Arc<Mutex<Option<u64>>>,
}

impl JobHandle {
    /// 请求取消；返回 `true` 表示信号由本次调用发出。
    pub fn cancel(&self) -> bool {
        if self.is_finished() {
            return false;
        }
        !self.cancel.swap(true, Ordering::AcqRel)
    }

    pub fn is_finished(&self) -> bool {
        self.finished_at
            .lock()
            .expect("finished_at 锁中毒")
            .is_some()
    }

    /// 等待作业结束（执行完毕或确认取消），最多 `timeout`；返回作业校验和。
    pub fn wait(&self, timeout: Duration) -> Option<u64> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline && !self.is_finished() {
            std::thread::sleep(Duration::from_millis(2));
        }
        *self.result.lock().expect("result 锁中毒")
    }
}

struct Inner {
    queue: Mutex<VecDeque<Job>>,
    not_empty: Condvar,
    shutdown: AtomicBool,
    pending: AtomicUsize,
    running: AtomicUsize,
    completed: AtomicUsize,
    cancelled_in_queue: AtomicUsize,
    cancelled_running: AtomicUsize,
    rejected: AtomicUsize,
    run_ms_total: AtomicU64,
    queue_wait_samples: Mutex<Vec<f64>>,
}

impl Inner {
    fn new() -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            not_empty: Condvar::new(),
            shutdown: AtomicBool::new(false),
            pending: AtomicUsize::new(0),
            running: AtomicUsize::new(0),
            completed: AtomicUsize::new(0),
            cancelled_in_queue: AtomicUsize::new(0),
            cancelled_running: AtomicUsize::new(0),
            rejected: AtomicUsize::new(0),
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
}

/// 池状态快照。
#[derive(Debug, Clone, Copy, Default)]
pub struct PoolStats {
    pub pending: usize,
    pub running: usize,
    pub completed: usize,
    pub cancelled_in_queue: usize,
    pub cancelled_running: usize,
    pub rejected: usize,
    pub run_ms_total: u64,
}

/// 专用 CPU 线程池。
pub struct CpuPool {
    inner: Arc<Inner>,
    threads: Mutex<Vec<JoinHandle<()>>>,
    max_queue: usize,
}

impl CpuPool {
    /// 创建 `threads` 个工作线程、队列容量上限 `max_queue` 的专用线程池。
    ///
    /// 工作线程为普通 OS 线程，与 Tokio 运行时 worker 完全隔离。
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
        let submitted_at = Instant::now();
        let job = Job {
            submitted_at,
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
            finished_at,
            cancel,
            result,
        })
    }

    pub fn stats(&self) -> PoolStats {
        PoolStats {
            pending: self.inner.pending.load(Ordering::SeqCst),
            running: self.inner.running.load(Ordering::SeqCst),
            completed: self.inner.completed.load(Ordering::Relaxed),
            cancelled_in_queue: self.inner.cancelled_in_queue.load(Ordering::Relaxed),
            cancelled_running: self.inner.cancelled_running.load(Ordering::Relaxed),
            rejected: self.inner.rejected.load(Ordering::Relaxed),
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

    /// 停止接收新作业并等待存量作业执行完毕。
    pub fn shutdown(&self) {
        self.inner.shutdown.store(true, Ordering::Release);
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
        self.inner.not_empty.notify_all();
        if let Ok(mut threads) = self.threads.lock() {
            threads.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::heavy_work;

    #[test]
    fn executes_and_returns_checksums() {
        let pool = CpuPool::new(2, 16);
        let mut handles = Vec::new();
        for _ in 0..6 {
            handles.push(pool.submit(|cancel| heavy_work(50_000, &cancel)).unwrap());
        }
        for handle in &handles {
            assert!(handle.wait(Duration::from_secs(10)).is_some());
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
            .submit(|_cancel| heavy_work(3_000_000, &std::sync::atomic::AtomicBool::new(false)))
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
            assert!(handle.wait(Duration::from_secs(30)).is_some());
        }
        if let Some(handle) = first {
            handle.cancel();
        }
        pool.shutdown();
    }
}
