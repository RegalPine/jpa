//! 任务事件通道（ADR-001 §5.7、JPA-06-001 §7.3）。
//!
//! `ProgressSink` 回调发生在 worker / 泵线程上，绝不能直接改 UI 状态。
//! 本模块把回调转成一条有界队列，由 UI 线程在每帧开头排空，
//! 并请求重绘 —— 这样即使任务高频上报，界面也不会被反压拖住。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use jpa_application::TaskEvent;
use jpa_contracts::{ProgressSink, TaskOutcome};
use jpa_kernel::{Severity, TaskId};

/// 队列上限：超出后丢弃最旧的进度事件，保证内存有界（JPA-06-001 §7.3 反压要求）。
pub const EVENT_QUEUE_CAPACITY: usize = 512;

/// 带序号的事件，便于 UI 判断是否漏读。
#[derive(Debug, Clone, PartialEq)]
pub struct QueuedEvent {
    /// 单调递增序号
    pub seq: u64,
    /// 事件体
    pub event: TaskEvent,
}

/// 事件总线：生产者是 `ProgressSink` 回调，消费者是 UI 帧循环。
#[derive(Debug, Default)]
pub struct EventBus {
    inner: Mutex<Queue>,
}

#[derive(Debug, Default)]
struct Queue {
    pending: VecDeque<QueuedEvent>,
    seq: u64,
    dropped: u64,
    last_finish: Option<(String, TaskOutcome)>,
}

impl EventBus {
    /// 新建空总线。
    pub fn new() -> Self {
        Self::default()
    }

    /// 入队一个事件；队列满时挤掉最旧的一条并计数。
    pub fn push(&self, event: TaskEvent) {
        let mut guard = self.inner.lock().expect("事件队列锁中毒");
        guard.seq += 1;
        if let TaskEvent::Finished(task_id, outcome) = &event {
            guard.last_finish = Some((task_id.to_string(), outcome.clone()));
        }
        if guard.pending.len() >= EVENT_QUEUE_CAPACITY {
            guard.pending.pop_front();
            guard.dropped += 1;
        }
        let queued = QueuedEvent {
            seq: guard.seq,
            event,
        };
        guard.pending.push_back(queued);
    }

    /// 排空全部待处理事件（UI 线程每帧调用一次）。
    pub fn drain(&self) -> Vec<QueuedEvent> {
        let mut guard = self.inner.lock().expect("事件队列锁中毒");
        std::mem::take(&mut guard.pending).into_iter().collect()
    }

    /// 累计丢弃数，用于在界面上如实标注「事件有丢失」。
    pub fn dropped(&self) -> u64 {
        self.inner.lock().expect("事件队列锁中毒").dropped
    }

    /// 最近一次终态事件（若有）。
    pub fn last_finish(&self) -> Option<(String, TaskOutcome)> {
        self.inner
            .lock()
            .expect("事件队列锁中毒")
            .last_finish
            .clone()
    }
}

/// 把 `ProgressSink` 回调桥接到 [`EventBus`] 的适配器。
///
/// `egui::Context` 只在真实窗口存在时可用；离屏测试里没有上下文，
/// 因此字段为 `Option`，缺省时只入队不催帧。
pub struct EguiProgressSink {
    bus: Arc<EventBus>,
    ctx: Option<egui::Context>,
}

impl EguiProgressSink {
    /// 构造适配器。
    pub fn new(bus: Arc<EventBus>, ctx: Option<egui::Context>) -> Self {
        Self { bus, ctx }
    }

    fn repaint(&self) {
        if let Some(ctx) = &self.ctx {
            ctx.request_repaint();
        }
    }
}

impl ProgressSink for EguiProgressSink {
    fn on_progress(&self, task_id: TaskId, progress: &jpa_contracts::TaskProgress) {
        self.bus.push(TaskEvent::Progress(
            task_id,
            jpa_contracts::TaskProgress::new(progress.done, progress.total, progress.stage.clone()),
        ));
        self.repaint();
    }

    fn on_message(&self, task_id: TaskId, level: Severity, message: &str) {
        self.bus
            .push(TaskEvent::Message(task_id, level, message.to_string()));
        self.repaint();
    }

    fn on_finish(&self, task_id: TaskId, outcome: TaskOutcome) {
        self.bus.push(TaskEvent::Finished(task_id, outcome));
        self.repaint();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_kernel::TaskId;

    fn id() -> TaskId {
        TaskId::new()
    }

    #[test]
    fn events_are_queued_in_order_and_drained_once() {
        let bus = EventBus::new();
        bus.push(TaskEvent::Message(id(), Severity::Info, "a".to_string()));
        bus.push(TaskEvent::Message(id(), Severity::High, "b".to_string()));
        let drained = bus.drain();
        assert_eq!(drained.len(), 2);
        assert_eq!(drained[0].seq, 1);
        assert_eq!(drained[1].seq, 2);
        assert!(bus.drain().is_empty(), "排空后不得重复投递");
        assert_eq!(bus.dropped(), 0);
    }

    #[test]
    fn overflow_drops_oldest_and_counts() {
        let bus = EventBus::new();
        let task = id();
        for index in 0..(EVENT_QUEUE_CAPACITY + 25) {
            bus.push(TaskEvent::Progress(
                task,
                jpa_contracts::TaskProgress::new(
                    index as u64,
                    Some(1000),
                    format!("stage-{index}"),
                ),
            ));
        }
        let drained = bus.drain();
        assert_eq!(drained.len(), EVENT_QUEUE_CAPACITY);
        assert_eq!(bus.dropped(), 25);
        assert_eq!(drained.first().unwrap().seq, 26, "最旧的 25 条应被挤掉");
    }

    #[test]
    fn finish_is_captured_for_the_status_line() {
        let bus = EventBus::new();
        let task = id();
        bus.push(TaskEvent::Finished(task, TaskOutcome::Succeeded));
        let (recorded, outcome) = bus.last_finish().expect("终态必须可见");
        assert_eq!(recorded, task.to_string());
        assert_eq!(outcome, TaskOutcome::Succeeded);
    }

    #[test]
    fn headless_sink_works_without_a_context() {
        let bus = Arc::new(EventBus::new());
        let sink = EguiProgressSink::new(Arc::clone(&bus), None);
        sink.on_finish(id(), TaskOutcome::Cancelled);
        assert_eq!(bus.drain().len(), 1);
    }
}
