//! 队列、优先级、公平性与派发（JPA-07-006 §7，模块名沿用 §20.1 的
//! `queue` / `priority` / `fairness` / `dispatcher`，合并落在单一 `scheduler` 文件内）。
//!
//! §7.2 要求六个分类队列：`critical / interactive / high / normal / low / maintenance`，
//! 与 [`TaskPriority`] 一一对应；高优先级优先，同级 FIFO，且必须防止低优先级饿死。

use std::collections::{HashMap, VecDeque};

use serde::{Deserialize, Serialize};

use jpa_kernel::{JpaError, TaskId, Timestamp};

use crate::core::definition::TaskPriority;

/// 队列项。`seq` 保证同优先级内的 FIFO 次序，不依赖时间戳精度。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueEntry {
    /// 任务身份
    pub task_id: TaskId,
    /// 入队时的优先级
    pub priority: TaskPriority,
    /// 入队时刻
    pub enqueued_at: Timestamp,
    /// 全局递增序号
    pub seq: u64,
}

impl QueueEntry {
    /// 已等待毫秒数（负值夹零）。
    pub fn waited_millis(&self, now: &Timestamp) -> u64 {
        match (self.enqueued_at.unix_millis(), now.unix_millis()) {
            (Some(from), Some(to)) if to > from => (to - from) as u64,
            _ => 0,
        }
    }
}

/// 派发结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dispatch {
    /// 被派发的队列项
    pub entry: QueueEntry,
    /// 是否因公平性被提升
    pub boosted: bool,
    /// 提升级数
    pub boost_levels: u8,
}

/// 公平性策略（§7.4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FairnessPolicy {
    /// 每等待该毫秒数提升一级
    pub boost_window_millis: u64,
    /// 最多提升几级
    pub max_boost_levels: u8,
    /// 是否禁止维护级任务被提升（保持 P5 让路语义）
    pub pin_maintenance: bool,
}

impl Default for FairnessPolicy {
    fn default() -> Self {
        Self {
            boost_window_millis: 5_000,
            max_boost_levels: 2,
            pin_maintenance: true,
        }
    }
}

impl FairnessPolicy {
    /// 计算某队列项的有效级别（数值越小越优先）。
    pub fn effective_level(&self, entry: &QueueEntry, now: &Timestamp) -> (u8, u8) {
        let base = entry.priority.level();
        let mut boost = entry
            .waited_millis(now)
            .checked_div(self.boost_window_millis)
            .map_or(0, |levels| levels as u8);
        boost = boost.min(self.max_boost_levels);
        if self.pin_maintenance && entry.priority == TaskPriority::P5Maintenance {
            boost = 0;
        }
        (base.saturating_sub(boost), boost)
    }
}

/// 调度器累计计数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SchedulerStats {
    /// 入队总数
    pub enqueued: u64,
    /// 派发总数
    pub dispatched: u64,
    /// 因取消主动出队数
    pub removed: u64,
    /// 公平性提升次数
    pub boosted: u64,
    /// 最大观测排队深度
    pub max_depth: usize,
}

/// 六个分类队列组成的派发队列。
#[derive(Debug, Default)]
pub struct TaskQueue {
    buckets: [VecDeque<QueueEntry>; 6],
    /// 入队序号发生器
    seq: u64,
    /// 记录每项入队时刻，供出队计数复原
    index: HashMap<TaskId, u64>,
    stats: SchedulerStats,
    fairness: FairnessPolicy,
}

impl TaskQueue {
    /// 以默认公平性策略构造。
    pub fn new(fairness: FairnessPolicy) -> Self {
        Self {
            buckets: Default::default(),
            seq: 0,
            index: HashMap::new(),
            stats: SchedulerStats::default(),
            fairness,
        }
    }

    /// 当前累计计数。
    pub fn stats(&self) -> SchedulerStats {
        self.stats
    }

    /// 队列总深度。
    pub fn len(&self) -> usize {
        self.buckets.iter().map(VecDeque::len).sum()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 各分类队列深度，顺序固定为 §7.2 的 critical→maintenance。
    pub fn depth_by_queue(&self) -> [(&'static str, usize); 6] {
        let mut out = [("critical", 0usize); 6];
        for (level, slot) in out.iter_mut().enumerate() {
            slot.0 = TaskPriority::from_level(level as u8).queue_name();
            slot.1 = self.buckets[level].len();
        }
        out
    }

    /// 入队。重复入队同一任务视为错误（§7.3 幂等约束）。
    pub fn push(&mut self, task_id: TaskId, priority: TaskPriority, now: &Timestamp) -> u64 {
        self.seq += 1;
        let entry = QueueEntry {
            task_id,
            priority,
            enqueued_at: now.clone(),
            seq: self.seq,
        };
        let bucket = priority.level() as usize;
        self.buckets[bucket].push_back(entry);
        self.index.insert(task_id, self.seq);
        self.stats.enqueued += 1;
        self.stats.max_depth = self.stats.max_depth.max(self.len());
        self.seq
    }

    /// 按有效级别取下一项；无可用项返回 `None`。
    pub fn pop_next(&mut self, now: &Timestamp) -> Option<Dispatch> {
        // 排序键字典序即优先级：有效级别 → 入队序号 → 原始级别。
        // 有效级别相同时按入队先后（§7.4 防饿死），原始级别仅用于打破同序号平局。
        let mut best: Option<(u8, u64, u8, usize, usize)> = None;
        for (bucket, queue) in self.buckets.iter().enumerate() {
            for (offset, entry) in queue.iter().enumerate() {
                let (effective, _) = self.fairness.effective_level(entry, now);
                let candidate = (effective, entry.seq, entry.priority.level(), bucket, offset);
                if best.is_none_or(|current| candidate < current) {
                    best = Some(candidate);
                }
            }
        }
        let (effective, _seq, base, bucket, offset) = best?;
        let entry = self.buckets[bucket].remove(offset)?;
        self.index.remove(&entry.task_id);
        self.stats.dispatched += 1;
        self.stats.boosted += u64::from(effective < base);
        Some(Dispatch {
            entry,
            boosted: effective < base,
            boost_levels: base.saturating_sub(effective),
        })
    }

    /// 按任务主动出队（取消路径，R-14 的调度侧对应物）。
    pub fn remove(&mut self, task_id: TaskId) -> Option<QueueEntry> {
        for bucket in self.buckets.iter_mut() {
            if let Some(offset) = bucket.iter().position(|e| e.task_id == task_id) {
                let entry = bucket.remove(offset)?;
                self.index.remove(&entry.task_id);
                self.stats.removed += 1;
                return Some(entry);
            }
        }
        None
    }

    /// 是否存在该任务。
    pub fn contains(&self, task_id: TaskId) -> bool {
        self.index.contains_key(&task_id)
    }

    /// 排队超时检查：返回所有等待超过 `limit_millis` 的任务（§13.1 Queue Timeout）。
    pub fn expired(&self, now: &Timestamp, limit_millis: i64) -> Vec<TaskId> {
        let mut out = Vec::new();
        for queue in self.buckets.iter() {
            for entry in queue.iter() {
                if entry.waited_millis(now) > limit_millis as u64 {
                    out.push(entry.task_id);
                }
            }
        }
        out
    }

    /// 校验入队序号是否为最新，供幂等测试使用。
    pub fn seq_of(&self, task_id: TaskId) -> Option<u64> {
        self.index.get(&task_id).copied()
    }

    /// 拒绝重复入队，返回可诊断错误。
    pub fn push_checked(
        &mut self,
        task_id: TaskId,
        priority: TaskPriority,
        now: &Timestamp,
    ) -> Result<u64, JpaError> {
        if self.contains(task_id) {
            return Err(JpaError::invalid_input("任务已在排队队列中")
                .with_operation("scheduler.push")
                .with_module("jpa-task")
                .with_task_id(task_id));
        }
        Ok(self.push(task_id, priority, now))
    }
}

/// 队列与公平性测试。
#[cfg(test)]
mod tests {
    use super::*;

    fn ts(millis: i64) -> Timestamp {
        Timestamp::from_unix_millis(millis)
    }

    #[test]
    fn higher_priority_wins_and_same_level_is_fifo() {
        let mut queue = TaskQueue::new(FairnessPolicy {
            boost_window_millis: u64::MAX,
            max_boost_levels: 0,
            pin_maintenance: true,
        });
        let now = ts(0);
        let a = TaskId::new();
        let b = TaskId::new();
        let c = TaskId::new();
        queue.push(a, TaskPriority::P3Normal, &now);
        queue.push(b, TaskPriority::P1Interactive, &now);
        queue.push(c, TaskPriority::P3Normal, &now);
        assert_eq!(queue.len(), 3);
        assert_eq!(queue.pop_next(&now).unwrap().entry.task_id, b);
        assert_eq!(queue.pop_next(&now).unwrap().entry.task_id, a);
        assert_eq!(queue.pop_next(&now).unwrap().entry.task_id, c);
        assert!(queue.pop_next(&now).is_none());
        let stats = queue.stats();
        assert_eq!((stats.enqueued, stats.dispatched), (3, 3));
    }

    #[test]
    fn six_named_queues_track_priorities() {
        let mut queue = TaskQueue::new(FairnessPolicy::default());
        let now = ts(0);
        for priority in TaskPriority::ALL {
            queue.push(TaskId::new(), priority, &now);
        }
        let names: Vec<&str> = queue
            .depth_by_queue()
            .iter()
            .map(|(name, _)| *name)
            .collect();
        assert_eq!(
            names,
            vec![
                "critical",
                "interactive",
                "high",
                "normal",
                "low",
                "maintenance"
            ]
        );
        assert!(queue.depth_by_queue().iter().all(|(_, depth)| *depth == 1));
    }

    #[test]
    fn starvation_boost_prompts_low_priority_forward() {
        let mut queue = TaskQueue::new(FairnessPolicy {
            boost_window_millis: 1_000,
            max_boost_levels: 3,
            pin_maintenance: false,
        });
        let old = ts(0);
        let now = ts(3_000); // 已等待 3s → 提升 3 级，与 P2 打平后按入队先后胜出
        let low = TaskId::new();
        let normal = TaskId::new();
        queue.push(low, TaskPriority::P5Maintenance, &old);
        queue.push(normal, TaskPriority::P2High, &now);
        let first = queue.pop_next(&now).unwrap();
        assert_eq!(first.entry.task_id, low, "长期等待者必须被提前");
        assert!(first.boosted);
        assert_eq!(first.boost_levels, 3);
        assert_eq!(queue.stats().boosted, 1);
    }

    #[test]
    fn maintenance_can_be_pinned() {
        let mut queue = TaskQueue::new(FairnessPolicy {
            boost_window_millis: 1_000,
            max_boost_levels: 2,
            pin_maintenance: true,
        });
        let low = TaskId::new();
        queue.push(low, TaskPriority::P5Maintenance, &ts(0));
        let dispatch = queue.pop_next(&ts(60_000)).unwrap();
        assert!(!dispatch.boosted, "P5 钉住后不得因等待而插队");
    }

    #[test]
    fn remove_is_immediate_and_counted() {
        let mut queue = TaskQueue::new(FairnessPolicy::default());
        let now = ts(0);
        let target = TaskId::new();
        queue.push(target, TaskPriority::P4Low, &now);
        assert!(queue.contains(target));
        let removed = queue.remove(target).expect("必须能按句柄主动出队");
        assert_eq!(removed.task_id, target);
        assert!(!queue.contains(target));
        assert!(queue.is_empty());
        assert_eq!(queue.stats().removed, 1);
        assert!(queue.remove(target).is_none(), "重复出队不得虚增计数");
    }

    #[test]
    fn duplicate_push_is_rejected() {
        let mut queue = TaskQueue::new(FairnessPolicy::default());
        let now = ts(0);
        let task = TaskId::new();
        queue
            .push_checked(task, TaskPriority::P3Normal, &now)
            .unwrap();
        let err = queue
            .push_checked(task, TaskPriority::P3Normal, &now)
            .unwrap_err();
        assert_eq!(err.kind(), jpa_kernel::ErrorKind::InvalidInput);
        assert_eq!(queue.len(), 1);
    }

    #[test]
    fn queue_timeout_reports_waiters() {
        let mut queue = TaskQueue::new(FairnessPolicy::default());
        let stale = TaskId::new();
        let fresh = TaskId::new();
        queue.push(stale, TaskPriority::P3Normal, &ts(0));
        queue.push(fresh, TaskPriority::P3Normal, &ts(9_000));
        let expired = queue.expired(&ts(10_000), 5_000);
        assert_eq!(expired, vec![stale]);
    }
}
