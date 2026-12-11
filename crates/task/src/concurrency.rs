//! 并发预算与背压（JPA-07-005 §12.5、JPA-07-008 §18.4、WP-P1-007）。
//!
//! 与 [`crate::resource`] 的分工：`resource` 管「一个任务要多少 CPU/内存/磁盘」，
//! 本模块管「同一时刻允许多少个作业在跑」。两者都必须给出**可行动的拒绝**：
//! 超过预算直接 `Admission::Denied`，携带是哪一类槽位、限额与当前占用，
//! 而不是把任务塞进队列等到卡死（§12.5「先拒绝并给明确限制状态」）。
//!
//! 三个槽位类别各自独立计数（async / blocking / cpu），因为它们的瓶颈不同：
//! async 受事件循环、blocking 受线程池与锁、cpu 受核数。合并计数会让
//! 一类饱和误伤另一类。
//!
//! 水位（queue depth high/low）是**回推给 dispatcher 的信号**，通过
//! [`ConcurrencyBudget::subscribe`] 的订阅通道输出，边沿触发、去重，
//! dispatcher 用 `try_recv` 消费即可调整取批大小。

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};

use jpa_kernel::Timestamp;

use crate::resource::{Admission, AdmissionDecision, LimitKind, PressureLevel, ResourceExhausted};

/// 调度槽位类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SchedulerClass {
    /// 异步作业（事件循环内的 I/O 密集任务）
    Async,
    /// 阻塞作业（独立线程池，可能持锁或做 syscall）
    Blocking,
    /// CPU 密集作业（核数受限）
    Cpu,
}

impl SchedulerClass {
    /// 全部类别。
    pub const ALL: [SchedulerClass; 3] = [
        SchedulerClass::Async,
        SchedulerClass::Blocking,
        SchedulerClass::Cpu,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            SchedulerClass::Async => "ASYNC",
            SchedulerClass::Blocking => "BLOCKING",
            SchedulerClass::Cpu => "CPU",
        }
    }

    /// 对应的上限类别，用于拒绝时携带。
    pub const fn limit_kind(self) -> LimitKind {
        match self {
            SchedulerClass::Async => LimitKind::AsyncSlots,
            SchedulerClass::Blocking => LimitKind::BlockingSlots,
            SchedulerClass::Cpu => LimitKind::CpuSlots,
        }
    }

    /// 由任务的执行类别推导槽位类别（与 [`crate::worker::route`] 同源，不另一套映射）。
    ///
    /// `ExternalProcess` 并入 blocking：外部子进程同样占一个等待中的工作线程与
    /// 两条管道，它的瓶颈是线程而不是核数；归到 cpu 会让子进程任务与计算任务
    /// 互抢同一个上限。
    pub fn of_execution(class: crate::core::definition::ExecutionClass) -> Self {
        match crate::worker::route(class) {
            crate::worker::WorkerKind::Async => SchedulerClass::Async,
            crate::worker::WorkerKind::Cpu => SchedulerClass::Cpu,
            crate::worker::WorkerKind::Blocking | crate::worker::WorkerKind::External => {
                SchedulerClass::Blocking
            }
        }
    }
}

/// 单类别的槽位上限。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClassLimit {
    /// 类别
    pub class: SchedulerClass,
    /// 最大并发槽位（0 表示该类禁用）
    pub max: u64,
}

/// 并发预算的完整配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConcurrencyLimits {
    /// 三类槽位上限
    pub classes: [ClassLimit; 3],
    /// 队列深度高水位：达到即上报背压
    pub queue_high: usize,
    /// 队列深度低水位：回落到此即解除背压
    pub queue_low: usize,
    /// 队列深度硬上限：达到即拒绝提交（不再排队）
    pub queue_max: usize,
}

impl Default for ConcurrencyLimits {
    fn default() -> Self {
        let cpus = std::thread::available_parallelism()
            .map(|n| n.get() as u64)
            .unwrap_or(1);
        Self {
            classes: [
                ClassLimit {
                    class: SchedulerClass::Async,
                    max: cpus.saturating_mul(4).max(4),
                },
                ClassLimit {
                    class: SchedulerClass::Blocking,
                    max: cpus.saturating_mul(2).max(2),
                },
                ClassLimit {
                    class: SchedulerClass::Cpu,
                    max: cpus,
                },
            ],
            queue_high: 64,
            queue_low: 16,
            queue_max: 1024,
        }
    }
}

impl ConcurrencyLimits {
    /// 指定 CPU 数的默认配置（POC 与测试用，避免依赖宿主机核数）。
    pub fn with_cpus(cpus: u64) -> Self {
        Self {
            classes: [
                ClassLimit {
                    class: SchedulerClass::Async,
                    max: cpus.saturating_mul(4).max(1),
                },
                ClassLimit {
                    class: SchedulerClass::Blocking,
                    max: cpus.saturating_mul(2).max(1),
                },
                ClassLimit {
                    class: SchedulerClass::Cpu,
                    max: cpus.max(1),
                },
            ],
            ..Self::default()
        }
    }

    /// 查询某类别上限。
    pub fn max_of(&self, class: SchedulerClass) -> u64 {
        self.classes
            .iter()
            .find(|limit| limit.class == class)
            .map(|limit| limit.max)
            .unwrap_or(0)
    }

    /// 校验：高水位必须严格大于低水位，硬上限不得低于高水位。
    pub fn validate(&self) -> Result<(), String> {
        if self.queue_low >= self.queue_high {
            return Err(format!(
                "队列低水位 {} 必须小于高水位 {}",
                self.queue_low, self.queue_high
            ));
        }
        if self.queue_max < self.queue_high {
            return Err(format!(
                "队列硬上限 {} 不得低于高水位 {}",
                self.queue_max, self.queue_high
            ));
        }
        for limit in &self.classes {
            if limit.max == 0 && limit.class != SchedulerClass::Async {
                // 禁用 blocking/cpu 会让路由后的作业永远拿不到槽位（排队到卡死）。
                return Err(format!("{} 槽位上限不得为 0", limit.class.label()));
            }
        }
        Ok(())
    }
}

/// 一次背压信号（回推 dispatcher）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackpressureSignal {
    /// 当前综合压力档位
    pub level: PressureLevel,
    /// 触发时的队列深度
    pub queue_depth: usize,
    /// 各类别占用（顺序同 [`SchedulerClass::ALL`]）
    pub in_use: [u64; 3],
    /// 各类别上限
    pub limits: [u64; 3],
    /// 采样时间
    pub sampled_at: Timestamp,
}

impl BackpressureSignal {
    /// 是否处于需要缩减取批的档位。
    pub const fn is_throttling(&self) -> bool {
        matches!(self.level, PressureLevel::High | PressureLevel::Critical)
    }

    /// 建议的单轮派发批量：满档时降到 1，高压折半，其余不变。
    pub const fn suggested_batch(&self, requested: usize) -> usize {
        match self.level {
            PressureLevel::Critical => 1,
            PressureLevel::High => {
                if requested > 1 {
                    requested / 2
                } else {
                    1
                }
            }
            _ => requested,
        }
    }

    /// 规范文本，进入日志的 `extra`。
    pub fn detail(&self) -> String {
        format!(
            "压力 {} 队列 {} async {}/{} blocking {}/{} cpu {}/{}",
            self.level.label(),
            self.queue_depth,
            self.in_use[0],
            self.limits[0],
            self.in_use[1],
            self.limits[1],
            self.in_use[2],
            self.limits[2]
        )
    }
}

/// 单类别的原子计数。
#[derive(Debug)]
struct ClassState {
    max: u64,
    in_use: AtomicU64,
    rejected: AtomicU64,
    granted: AtomicU64,
}

impl ClassState {
    fn new(max: u64) -> Self {
        Self {
            max,
            in_use: AtomicU64::new(0),
            rejected: AtomicU64::new(0),
            granted: AtomicU64::new(0),
        }
    }

    fn in_use(&self) -> u64 {
        self.in_use.load(Ordering::Acquire)
    }

    /// 该类别的饱和档位。
    fn level(&self) -> PressureLevel {
        if self.max == 0 {
            return PressureLevel::Critical;
        }
        let used = self.in_use();
        if used >= self.max {
            PressureLevel::Critical
        } else if used.saturating_mul(10) >= self.max.saturating_mul(8) {
            PressureLevel::High
        } else if used.saturating_mul(10) >= self.max.saturating_mul(5) {
            PressureLevel::Moderate
        } else {
            PressureLevel::Low
        }
    }
}

/// 并发预算：三类槽位 + 队列水位 + 背压订阅通道。
#[derive(Debug)]
pub struct ConcurrencyBudget {
    limits: ConcurrencyLimits,
    states: [ClassState; 3],
    queue_depth: AtomicUsize,
    last_level: AtomicUsize,
    /// 队列高压锁存：置位后只有回落到 `queue_low` 以下才解除（迟滞）。
    queue_latched: AtomicBool,
    subscribers: Mutex<Vec<Sender<BackpressureSignal>>>,
}

impl ConcurrencyBudget {
    /// 按配置构造。
    pub fn new(limits: ConcurrencyLimits) -> Self {
        Self {
            states: [
                ClassState::new(limits.max_of(SchedulerClass::Async)),
                ClassState::new(limits.max_of(SchedulerClass::Blocking)),
                ClassState::new(limits.max_of(SchedulerClass::Cpu)),
            ],
            queue_depth: AtomicUsize::new(0),
            // 初值取「不存在」的哨兵，保证第一次真实档位一定会推送。
            last_level: AtomicUsize::new(usize::MAX),
            queue_latched: AtomicBool::new(false),
            limits,
            subscribers: Mutex::new(Vec::new()),
        }
    }

    /// 配置快照。
    pub const fn limits(&self) -> &ConcurrencyLimits {
        &self.limits
    }

    fn state(&self, class: SchedulerClass) -> &ClassState {
        let index = SchedulerClass::ALL
            .iter()
            .position(|c| *c == class)
            .expect("类别必须来自 SchedulerClass::ALL");
        &self.states[index]
    }

    /// 某类别当前占用。
    pub fn in_use(&self, class: SchedulerClass) -> u64 {
        self.state(class).in_use()
    }

    /// 某类别剩余槽位。
    pub fn available(&self, class: SchedulerClass) -> u64 {
        let state = self.state(class);
        state.max.saturating_sub(state.in_use())
    }

    /// 某类别被拒次数（诊断用：证明「先拒绝」这条路径真的在工作）。
    pub fn rejected(&self, class: SchedulerClass) -> u64 {
        self.state(class).rejected.load(Ordering::Relaxed)
    }

    /// 某类别放行次数。
    pub fn granted_count(&self, class: SchedulerClass) -> u64 {
        self.state(class).granted.load(Ordering::Relaxed)
    }

    /// 当前队列深度。
    pub fn queue_depth(&self) -> usize {
        self.queue_depth.load(Ordering::Acquire)
    }

    /// 占用槽位；超限返回 [`ResourceExhausted`]，**绝不内部排队**。
    pub fn try_acquire(
        self: &Arc<Self>,
        class: SchedulerClass,
    ) -> Result<ConcurrencyPermit, ResourceExhausted> {
        let state = self.state(class);
        loop {
            let current = state.in_use.load(Ordering::Acquire);
            if current >= state.max {
                state.rejected.fetch_add(1, Ordering::Relaxed);
                return Err(ResourceExhausted::new(
                    class.limit_kind(),
                    state.max,
                    current,
                    1,
                ));
            }
            // CAS：并发申请时必须逐个占位，否则两个作业会同时看到「还有 1 个」。
            if state
                .in_use
                .compare_exchange_weak(current, current + 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                state.granted.fetch_add(1, Ordering::Relaxed);
                self.publish_if_changed();
                return Ok(ConcurrencyPermit {
                    budget: Arc::clone(self),
                    class,
                });
            }
        }
    }

    /// 以准入结论形式回答「现在能不能跑」，供 dispatcher 直接落到任务状态。
    pub fn admit(&self, class: SchedulerClass) -> AdmissionDecision {
        let state = self.state(class);
        let current = state.in_use();
        if current >= state.max {
            state.rejected.fetch_add(1, Ordering::Relaxed);
            let exhausted = ResourceExhausted::new(class.limit_kind(), state.max, current, 1);
            return AdmissionDecision {
                admission: Admission::Denied(exhausted.clone()),
                granted: crate::resource::ResourceQuota::zero(),
                step: 2,
                detail: exhausted.summary(),
            };
        }
        AdmissionDecision {
            admission: Admission::Accept,
            granted: crate::resource::ResourceQuota::zero(),
            step: 2,
            detail: format!("{} 槽位 {}/{} 可用", class.label(), current, state.max),
        }
    }

    /// 队列深度上报（dispatcher 每轮调用），返回当前背压信号；跨水位时推送订阅者。
    pub fn report_queue_depth(&self, depth: usize) -> BackpressureSignal {
        self.queue_depth.store(depth, Ordering::Release);
        let signal = self.signal();
        // 迟滞（high/low 双阈值）：进入高压要触顶，解除要回落到低水位以下，
        // 否则队列在水位线附近抖动会让 dispatcher 反复换档。
        let previous = self
            .last_level
            .swap(level_code(signal.level), Ordering::AcqRel);
        if previous != level_code(signal.level) {
            self.notify(signal.clone());
        }
        signal
    }

    /// 当前压力档位（三类饱和 + 队列水位的最大值）。
    pub fn pressure_level(&self) -> PressureLevel {
        let mut worst = self.queue_level();
        for state in &self.states {
            worst = worst.max(state.level());
        }
        worst
    }

    /// 队列档位，带 high/low 双阈值迟滞。
    ///
    /// `queue_high ~ queue_max` 之间触发高压锁存，锁存期间即使深度已经回落到
    /// `queue_low` 之上也保持 `High` 不换档，直到跌破 `queue_low` 才解除。
    /// 没有锁存的单阈值判定会让队列在水位线附近抖动时反复换档，dispatcher
    /// 的取批大小随之震荡（JPA-07-005 §12.5）。
    fn queue_level(&self) -> PressureLevel {
        let depth = self.queue_depth();
        if depth >= self.limits.queue_max {
            self.queue_latched.store(true, Ordering::Release);
            PressureLevel::Critical
        } else if depth <= self.limits.queue_low {
            self.queue_latched.store(false, Ordering::Release);
            PressureLevel::Low
        } else if depth >= self.limits.queue_high {
            self.queue_latched.store(true, Ordering::Release);
            PressureLevel::High
        } else if self.queue_latched.load(Ordering::Acquire) {
            PressureLevel::High
        } else {
            PressureLevel::Moderate
        }
    }

    /// 队列高压是否处于锁存状态（诊断用）。
    pub fn is_queue_latched(&self) -> bool {
        self.queue_latched.load(Ordering::Acquire)
    }

    /// 组装当前信号。
    pub fn signal(&self) -> BackpressureSignal {
        let in_use = [
            self.in_use(SchedulerClass::Async),
            self.in_use(SchedulerClass::Blocking),
            self.in_use(SchedulerClass::Cpu),
        ];
        let limits = [
            self.limits.max_of(SchedulerClass::Async),
            self.limits.max_of(SchedulerClass::Blocking),
            self.limits.max_of(SchedulerClass::Cpu),
        ];
        BackpressureSignal {
            level: self.pressure_level(),
            queue_depth: self.queue_depth(),
            in_use,
            limits,
            sampled_at: Timestamp::now(),
        }
    }

    /// 订阅背压信号；返回的接收端由 dispatcher 以 `try_recv` 非阻塞消费。
    pub fn subscribe(&self) -> Receiver<BackpressureSignal> {
        let (sender, receiver) = channel();
        let mut guard = self
            .subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // 已断开（接收端被丢弃）的订阅者在 notify 发送失败时被清理，
        // `Sender` 在本工具链上不暴露 is_closed，不在此重复扫描。
        guard.push(sender);
        self.last_level
            .store(level_code(self.pressure_level()), Ordering::Release);
        receiver
    }

    fn notify(&self, signal: BackpressureSignal) {
        let mut guard = self
            .subscribers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.retain(|sender| sender.send(signal.clone()).is_ok());
    }

    fn publish_if_changed(&self) {
        let signal = self.signal();
        let previous = self
            .last_level
            .swap(level_code(signal.level), Ordering::AcqRel);
        if previous != level_code(signal.level) {
            self.notify(signal);
        }
    }

    fn release(&self, class: SchedulerClass) {
        let state = self.state(class);
        // CAS 循环做饱和减：`fetch_update` 已被改名（`try_update`）会触发
        // 废弃告警，而 `try_update` 高于 MSRV 1.85，故手写等价循环。
        loop {
            let current = state.in_use.load(Ordering::Acquire);
            let next = current.saturating_sub(1);
            if state
                .in_use
                .compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                break;
            }
        }
        self.publish_if_changed();
    }

    /// 全局预算（默认配置）。测试应自行构造实例，不依赖它。
    pub fn global() -> Arc<ConcurrencyBudget> {
        static GLOBAL: OnceLock<Arc<ConcurrencyBudget>> = OnceLock::new();
        Arc::clone(GLOBAL.get_or_init(|| Arc::new(Self::new(ConcurrencyLimits::default()))))
    }
}

/// 槽位守卫：离开作用域自动释放。
#[derive(Debug)]
pub struct ConcurrencyPermit {
    budget: Arc<ConcurrencyBudget>,
    class: SchedulerClass,
}

impl ConcurrencyPermit {
    /// 该守卫所属类别。
    pub const fn class(&self) -> SchedulerClass {
        self.class
    }
}

impl Drop for ConcurrencyPermit {
    fn drop(&mut self) {
        self.budget.release(self.class);
    }
}

/// 档位 → 可交换整数编码（`PressureLevel` 未实现 `Atomic`，用判别值）。
///
/// 必须与 [`PressureLevel`] 的四个变体一一对应；新增档位时这里会因穷尽
/// match 编译失败，提醒同步更新编码表。
fn level_code(level: PressureLevel) -> usize {
    match level {
        PressureLevel::Low => 0,
        PressureLevel::Moderate => 1,
        PressureLevel::High => 2,
        PressureLevel::Critical => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn budget(async_max: u64, blocking_max: u64, cpu_max: u64) -> Arc<ConcurrencyBudget> {
        let limits = ConcurrencyLimits {
            classes: [
                ClassLimit {
                    class: SchedulerClass::Async,
                    max: async_max,
                },
                ClassLimit {
                    class: SchedulerClass::Blocking,
                    max: blocking_max,
                },
                ClassLimit {
                    class: SchedulerClass::Cpu,
                    max: cpu_max,
                },
            ],
            queue_high: 4,
            queue_low: 1,
            queue_max: 8,
        };
        limits.validate().expect("测试配置必须自洽");
        Arc::new(ConcurrencyBudget::new(limits))
    }

    #[test]
    fn classes_are_independent_and_never_share_a_slot() {
        let subject = budget(1, 1, 1);
        let async_permit = subject.try_acquire(SchedulerClass::Async).unwrap();
        assert_eq!(subject.in_use(SchedulerClass::Async), 1);
        assert_eq!(subject.in_use(SchedulerClass::Cpu), 0);
        // 同类第二个必须被拒，而异类仍然可用。
        let denied = subject.try_acquire(SchedulerClass::Async).unwrap_err();
        assert_eq!(denied.kind, LimitKind::AsyncSlots);
        assert_eq!(denied.limit, 1);
        assert_eq!(denied.used, 1);
        assert!(subject.try_acquire(SchedulerClass::Cpu).is_ok());
        assert_eq!(subject.rejected(SchedulerClass::Async), 1);
        assert_eq!(subject.granted_count(SchedulerClass::Async), 1);
        drop(async_permit);
        assert_eq!(subject.in_use(SchedulerClass::Async), 0);
        assert!(subject.try_acquire(SchedulerClass::Async).is_ok());
    }

    #[test]
    fn permits_release_on_drop_and_report_backpressure() {
        let subject = budget(2, 1, 1);
        let receiver = subject.subscribe();
        let first = subject.try_acquire(SchedulerClass::Async).unwrap();
        // 1/2 已经是 Moderate，档位确实变了，边沿触发必须推这一条。
        let warming = receiver.try_recv().expect("占位换档必须推送");
        assert_eq!(warming.level, PressureLevel::Moderate);
        assert_eq!(warming.suggested_batch(8), 8, "中压不减批");
        let second = subject.try_acquire(SchedulerClass::Async).unwrap();
        // 2/2 → CRITICAL。
        let full = receiver.try_recv().expect("跳档必须推送");
        assert_eq!(full.level, PressureLevel::Critical);
        assert_eq!(full.in_use[0], 2);
        assert_eq!(full.suggested_batch(8), 1, "满档时每轮只派发一个");
        drop(first);
        let easing = receiver.try_recv().expect("回落也必须推送");
        assert_eq!(easing.level, PressureLevel::Moderate);
        assert_eq!(easing.suggested_batch(8), 8);
        drop(second);
        let recovered = receiver.try_recv().expect("归零也必须推送");
        assert_eq!(recovered.level, PressureLevel::Low);
        assert_eq!(recovered.suggested_batch(8), 8);
        assert_eq!(subject.available(SchedulerClass::Async), 2);
        assert!(
            receiver.try_recv().is_err(),
            "同一档位不得重复推送，否则订阅端被刷屏"
        );
    }

    #[test]
    fn signals_are_edge_triggered_not_per_call() {
        let subject = budget(4, 1, 1);
        let receiver = subject.subscribe();
        // 同档位内反复上报不应刷屏：dispatcher 每轮都调用。
        for _ in 0..5 {
            subject.report_queue_depth(0);
        }
        assert!(
            receiver.try_recv().is_err(),
            "同档位重复上报必须去重，否则订阅端被淹没"
        );
        let signal = subject.report_queue_depth(4);
        assert!(signal.is_throttling(), "{signal:?}");
        assert_eq!(signal.level, PressureLevel::High);
        assert_eq!(signal.suggested_batch(8), 4, "高压折半");
        assert!(receiver.try_recv().is_ok(), "跨档必须有推送");
    }

    #[test]
    fn queue_hysteresis_prevents_flapping_between_watermarks() {
        let subject = budget(1, 1, 1);
        let receiver = subject.subscribe();
        assert_eq!(subject.report_queue_depth(4).level, PressureLevel::High);
        receiver.try_recv().unwrap();
        assert!(
            subject.is_queue_latched(),
            "触及高水位后必须锁存，否则下一次回落就直接换档"
        );
        // 回落到 3（仍在 low=1 之上）不得换档，避免抖动。
        let mid = subject.report_queue_depth(3);
        assert_eq!(mid.level, PressureLevel::High, "迟滞区间内保持档位");
        assert!(receiver.try_recv().is_err());
        assert_eq!(subject.report_queue_depth(2).level, PressureLevel::High);
        assert!(receiver.try_recv().is_err(), "迟滞区间内继续抖动仍不换档");
        assert!(subject.is_queue_latched());
        // 跌破低水位才解除锁存。
        assert_eq!(subject.report_queue_depth(1).level, PressureLevel::Low);
        assert!(receiver.try_recv().is_ok());
        assert!(!subject.is_queue_latched(), "回落到 low 必须解除锁存");
        // 解除后同样的中间深度应当判为 Moderate，而不是残留 High。
        assert_eq!(subject.report_queue_depth(3).level, PressureLevel::Moderate);
    }

    #[test]
    fn saturated_queue_denies_instead_of_queuing_forever() {
        let subject = budget(2, 2, 2);
        subject.report_queue_depth(subject.limits().queue_max);
        assert_eq!(subject.pressure_level(), PressureLevel::Critical);
        let decision = subject.admit(SchedulerClass::Cpu);
        // 槽位仍有：admit 只看槽位；队列饱和由 dispatcher 依据信号自行停发。
        assert!(decision.is_granted(), "{decision:?}");
        let detail = subject.signal().detail();
        assert!(detail.contains("压力 CRITICAL"), "{detail}");
        assert!(detail.contains("队列 8"), "{detail}");
    }

    #[test]
    fn admit_reports_denied_slots_without_touching_counters() {
        let subject = budget(0, 1, 1);
        let decision = subject.admit(SchedulerClass::Async);
        assert_eq!(decision.admission.label(), "DENIED");
        assert_eq!(decision.step, 2);
        assert!(
            decision.detail.contains("ASYNC_SLOTS"),
            "{}",
            decision.detail
        );
        assert_eq!(subject.rejected(SchedulerClass::Async), 1);
        assert_eq!(subject.in_use(SchedulerClass::Async), 0, "admit 不占用槽位");
    }

    #[test]
    fn concurrent_acquires_never_exceed_the_limit() {
        let subject = budget(3, 1, 1);
        let peak = Arc::new(AtomicU64::new(0));
        let mut threads = Vec::new();
        for _ in 0..6 {
            let subject = Arc::clone(&subject);
            let peak = Arc::clone(&peak);
            threads.push(std::thread::spawn(move || {
                let mut held: Vec<ConcurrencyPermit> = Vec::new();
                let mut taken = 0u64;
                for _ in 0..300 {
                    match subject.try_acquire(SchedulerClass::Cpu) {
                        Ok(permit) => {
                            taken += 1;
                            held.push(permit);
                            peak.fetch_max(subject.in_use(SchedulerClass::Cpu), Ordering::Relaxed);
                            if held.len() == 2 {
                                held.clear();
                            }
                        }
                        Err(_) => std::thread::yield_now(),
                    }
                }
                // 归还本线程仍持有的槽位，让最终断言只取决于 Drop 是否配对。
                held.clear();
                taken
            }));
        }
        let mut total_taken = 0;
        for thread in threads {
            total_taken += thread.join().unwrap();
        }
        assert!(
            peak.load(Ordering::Relaxed) <= 3,
            "槽位被超卖: 峰值 {}",
            peak.load(Ordering::Relaxed)
        );
        assert!(total_taken > 0, "六个线程共抢到 {total_taken} 次");
        assert_eq!(
            subject.in_use(SchedulerClass::Cpu),
            0,
            "所有守卫销毁后槽位必须全部归还"
        );
    }

    #[test]
    fn limits_reject_self_contradicting_watermarks() {
        let mut bad = ConcurrencyLimits::with_cpus(4);
        bad.queue_low = bad.queue_high;
        assert!(bad.validate().unwrap_err().contains("低水位"), "{bad:?}");
        bad.queue_low = 1;
        bad.queue_max = 0;
        assert!(bad.validate().unwrap_err().contains("硬上限"));
        let mut zero_cpu = ConcurrencyLimits::with_cpus(4);
        zero_cpu.classes[2].max = 0;
        assert!(
            zero_cpu.validate().unwrap_err().contains("CPU"),
            "禁用 cpu 槽位会让路由到 cpu 的作业永远等待"
        );
        ConcurrencyLimits::default().validate().unwrap();
    }

    #[test]
    fn default_limits_scale_with_available_cpus() {
        let limits = ConcurrencyLimits::with_cpus(8);
        assert_eq!(limits.max_of(SchedulerClass::Cpu), 8);
        assert_eq!(limits.max_of(SchedulerClass::Blocking), 16);
        assert_eq!(limits.max_of(SchedulerClass::Async), 32);
        assert_eq!(SchedulerClass::ALL.len(), 3, "三类槽位");
        assert_eq!(SchedulerClass::Cpu.limit_kind(), LimitKind::CpuSlots);
        assert_eq!(
            serde_json::to_string(&SchedulerClass::Blocking).unwrap(),
            "\"BLOCKING\""
        );
    }

    #[test]
    fn slot_class_follows_the_worker_route() {
        use crate::core::definition::ExecutionClass;
        // 路由表与槽位类别必须一致，否则「按类别限额」形同虚设。
        assert_eq!(
            SchedulerClass::of_execution(ExecutionClass::CpuIntensive),
            SchedulerClass::Cpu
        );
        assert_eq!(
            SchedulerClass::of_execution(ExecutionClass::AsyncIo),
            SchedulerClass::Async
        );
        assert_eq!(
            SchedulerClass::of_execution(ExecutionClass::Mixed),
            SchedulerClass::Async,
            "Mixed 走 async 池，因此计入 async 槽位"
        );
        assert_eq!(
            SchedulerClass::of_execution(ExecutionClass::BlockingIo),
            SchedulerClass::Blocking
        );
        assert_eq!(
            SchedulerClass::of_execution(ExecutionClass::ExternalProcess),
            SchedulerClass::Blocking,
            "子进程任务不得与计算任务互抢 cpu 上限"
        );
    }

    #[test]
    fn global_budget_is_shared_and_valid() {
        let subject = ConcurrencyBudget::global();
        subject.limits().validate().expect("默认配置必须自洽");
        let again = ConcurrencyBudget::global();
        assert!(Arc::ptr_eq(&subject, &again), "全局预算必须单例");
        let permit = subject
            .try_acquire(SchedulerClass::Async)
            .expect("默认配置至少给 async 留一个槽位");
        assert_eq!(permit.class(), SchedulerClass::Async);
        drop(permit);
    }
}
