//! 视图数据模型与分析函数（**与 UI 无关**，UI 只能读 [`crate::store`] 的窗口）。
//!
//! 分代原则：本模块里的 `analyse_*` 函数代表「重分析」，全部经
//! [`crate::trace::note_analysis`] 打点。页面渲染路径**不允许**调用它们——
//! 这条规则不是写在文档里的，而是由 §18.5 第 2 条的帧内计数断言保证的。

use crate::trace;

/// 一条时间线事件（对应统一性能模型的观测点）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimelineEvent {
    /// 单调纳秒时间戳（已排序）
    pub ts_ns: u64,
    /// 类别：0=GC 1=样本 2=Span 3=状态变更 4=分配
    pub kind: u8,
    /// 线程序号
    pub thread: u32,
    /// 时长（ns），0 表示瞬时事件
    pub dur_ns: u64,
    /// 稳定身份：跨过滤/排序/滚动都不变（选择模型依赖它）
    pub id: u64,
}

impl TimelineEvent {
    pub fn kind_name(self) -> &'static str {
        match self.kind {
            0 => "GC",
            1 => "Sample",
            2 => "Span",
            3 => "State",
            _ => "Alloc",
        }
    }
}

/// 线程行（Thread List 页）。
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadRow {
    pub id: u64,
    pub name: String,
    pub state: &'static str,
    pub cpu_ms: f64,
    pub blocks: u32,
    pub daemon: bool,
}

/// GC 行（GC 页）。
#[derive(Debug, Clone, PartialEq)]
pub struct GcRow {
    pub id: u64,
    pub seq: u64,
    pub kind: &'static str,
    pub cause: String,
    pub pause_ms: f64,
    pub heap_before: u64,
    pub heap_after: u64,
    pub ts_ns: u64,
}

/// JVM 概览卡片的键值（Overview 页）。
#[derive(Debug, Clone, PartialEq)]
pub struct OverviewMetric {
    pub label: String,
    pub value: String,
    pub hint: String,
}

/// 生成 `n` 条**已按时间排序**的确定性事件。
///
/// 排序在数据侧完成（属于「一次性入库工作」），UI 侧不再排序——
/// 这是 §18.4 Incremental Rendering 与 §18.5 第 2 条的分界点。
pub fn gen_timeline(n: usize) -> Vec<TimelineEvent> {
    let mut out = Vec::with_capacity(n);
    let mut ts = 1_796_000_000_000_000_000u64;
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    for i in 0..n {
        // xorshift64：确定性且不需要外部依赖
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        ts += 200 + (x % 5_000);
        out.push(TimelineEvent {
            ts_ns: ts,
            kind: (i % 5) as u8,
            thread: (x % 256) as u32,
            dur_ns: if i % 3 == 0 { 0 } else { x % 2_000_000 },
            id: i as u64 + 1,
        });
    }
    out
}

pub fn gen_threads(n: usize) -> Vec<ThreadRow> {
    const STATES: [&str; 5] = ["RUNNABLE", "BLOCKED", "WAITING", "TIMED_WAITING", "NEW"];
    (0..n)
        .map(|i| ThreadRow {
            id: i as u64 + 1,
            name: format!("pool-worker-{}", i % 64),
            state: STATES[i % STATES.len()],
            cpu_ms: (i as f64 * 1.37) % 900.0,
            blocks: (i % 7) as u32,
            daemon: i % 4 == 0,
        })
        .collect()
}

pub fn gen_gc(n: usize) -> Vec<GcRow> {
    (0..n)
        .map(|i| GcRow {
            id: i as u64 + 1,
            seq: i as u64,
            kind: match i % 4 {
                0 => "Young",
                1 => "Mixed",
                2 => "Concurrent",
                _ => "Full",
            },
            cause: match i % 3 {
                0 => "G1 Evacuation Pause".into(),
                1 => "Allocation Failure".into(),
                _ => "G1 Humongous Allocation".into(),
            },
            pause_ms: 0.2 + (i as f64 * 0.017) % 12.0,
            heap_before: (120 - (i % 90) as u64) * 1_048_576,
            heap_after: (18 + (i % 20) as u64) * 1_048_576,
            ts_ns: 1_796_000_000_000_000_000 + (i as u64) * 3_000_000,
        })
        .collect()
}

pub fn gen_overview(rows: usize) -> Vec<OverviewMetric> {
    vec![
        OverviewMetric {
            label: "JDK".into(),
            value: "21.0.13.1".into(),
            hint: "Temurin".into(),
        },
        OverviewMetric {
            label: "收集器".into(),
            value: "G1".into(),
            hint: "-XX:+UseG1GC".into(),
        },
        OverviewMetric {
            label: "GC 事件".into(),
            value: rows.to_string(),
            hint: "本页只读概览字段，不扫全量".into(),
        },
        OverviewMetric {
            label: "线程数".into(),
            value: "256".into(),
            hint: "峰值".into(),
        },
        OverviewMetric {
            label: "堆使用".into(),
            value: "128 MiB / 192 MiB".into(),
            hint: "最后一次观测".into(),
        },
        OverviewMetric {
            label: "分配速率".into(),
            value: "≥ 1.2 GiB/s".into(),
            hint: "下界口径".into(),
        },
    ]
}

// ── 以下都是「重分析」：页面不得调用，只有后台任务或显式操作可以调用 ──

/// 全量排序（示例：按 CPU 时间排线程表）。
pub fn analyse_sort_threads(rows: &mut [ThreadRow]) {
    trace::note_analysis("sort_threads");
    rows.sort_by(|a, b| b.cpu_ms.total_cmp(&a.cpu_ms));
}

/// 全量聚合 GC 统计。
pub fn analyse_gc_stats(rows: &[GcRow]) -> (f64, usize) {
    trace::note_analysis("gc_stats");
    let total: f64 = rows.iter().map(|r| r.pause_ms).sum();
    (total, rows.len())
}

/// 时间线按 1 ms 桶聚合（渲染密集区域时的正确做法：后台算完再交给 UI）。
pub fn analyse_buckets(events: &[TimelineEvent], bucket_ns: u64) -> Vec<(u64, u32)> {
    trace::note_analysis("buckets");
    let mut out: Vec<(u64, u32)> = Vec::new();
    for e in events {
        let b = e.ts_ns / bucket_ns;
        if let Some(last) = out.last_mut() {
            if last.0 == b {
                last.1 += 1;
                continue;
            }
        }
        out.push((b, 1));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_events_are_sorted_and_identified() {
        let ev = crate::store::Store::new(20_000).events;
        assert!(
            ev.windows(2).all(|w| w[0].ts_ns <= w[1].ts_ns),
            "ts 必须单调"
        );
        let mut ids: Vec<u64> = ev.iter().map(|e| e.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), ev.len(), "id 必须唯一且稳定");
    }

    /// 逐个函数单独量增量。
    ///
    /// 计数器是**进程全局**的，而 `cargo test` 并行跑测试，因此不能断言
    /// 「三次调用 = 恰好 +3」（别的测试会并发打点）。这里只断言每次调用
    /// 至少 +1 —— 足够证明探针生效，且不受并发影响。
    #[test]
    fn analysis_functions_are_traced() {
        let mut th = gen_threads(500);
        let a = trace::snapshot();
        analyse_sort_threads(&mut th);
        assert!(
            trace::snapshot().delta(&a).analysis >= 1,
            "sort_threads 未打点"
        );

        let gc = gen_gc(300);
        let b = trace::snapshot();
        analyse_gc_stats(&gc);
        assert_eq!(
            trace::snapshot().delta(&b).analysis,
            1,
            "gc_stats 必须且只能打点一次"
        );

        let ev = crate::store::Store::new(5_000).events;
        let c = trace::snapshot();
        analyse_buckets(&ev, 1_000_000);
        assert_eq!(
            trace::snapshot().delta(&c).analysis,
            1,
            "buckets 必须且只能打点一次"
        );
    }

    #[test]
    fn buckets_aggregate_without_losing_events() {
        let ev = crate::store::Store::new(10_000).events;
        let b = analyse_buckets(&ev, 1_000_000);
        let sum: u32 = b.iter().map(|(_, c)| c).sum();
        assert_eq!(sum as usize, ev.len());
    }
}
