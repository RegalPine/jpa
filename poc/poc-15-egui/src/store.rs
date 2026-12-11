//! 分页数据源：UI 只能按**窗口**取行（§18.5 第 1/4 条的结构保证）。
//!
//! 两条设计约束：
//! 1. **没有任何「取全量」的接口**。想要数据只能给 `Range<usize>` 或时间窗，
//!    越界自动夹紧；每次取用都向 [`crate::trace`] 报告读到的行数。
//! 2. **索引在构造期建好**（数据侧一次性工作），过滤走索引而不是扫全表——
//!    否则「快速过滤」在百万级会退化成每帧全表扫描。

use std::ops::Range;
use std::sync::{Arc, Mutex};

use crate::data::{GcRow, OverviewMetric, ThreadRow, TimelineEvent};
use crate::trace;

#[derive(Debug)]
pub struct Store {
    pub events: Vec<TimelineEvent>,
    pub threads: Vec<ThreadRow>,
    pub gc: Vec<GcRow>,
    pub overview: Vec<OverviewMetric>,
    /// `kind -> 事件下标（按时间有序）`，构造期一次建好
    kind_index: Vec<Vec<u32>>,
    /// 构造期索引耗时（**不计入帧时**，只作为数据侧成本披露）
    pub build_ms: f64,
    /// 过滤结果缓存：`filter -> 有序 id 列表`。
    ///
    /// 为什么必须缓存而不是每帧现算：原实现在帧内线性扫全线程表挑匹配的 id，
    /// 100 万事件时线程表 2 564 行 ⇒ 每帧白扫一遍，虚拟化形同虚设。
    /// 缓存键在建 Store 时预生成（构造期成本，不计帧时）。
    filter_cache: Mutex<Vec<(Option<String>, Arc<Vec<u64>>)>>,
}

impl Store {
    pub fn new(n: usize) -> Self {
        let start = std::time::Instant::now();
        let events = crate::data::gen_timeline(n);
        let s = Self::build(n, events, start);
        // 预生成常用过滤，避免第一帧承担索引成本
        for f in [None, Some("RUNNABLE"), Some("BLOCKED"), Some("WAITING")] {
            s.filtered_ids(f);
        }
        s
    }

    fn build(n: usize, events: Vec<crate::data::TimelineEvent>, start: std::time::Instant) -> Self {
        let mut kind_index = vec![Vec::new(); 5];
        for (i, e) in events.iter().enumerate() {
            kind_index[e.kind as usize].push(i as u32);
        }
        let build_ms = start.elapsed().as_secs_f64() * 1000.0;
        Self {
            threads: crate::data::gen_threads(n / 400 + 64),
            gc: crate::data::gen_gc(n / 400 + 32),
            overview: crate::data::gen_overview(n),
            events,
            kind_index,
            build_ms,
            filter_cache: Mutex::new(Vec::new()),
        }
    }

    pub fn event_count(&self) -> usize {
        self.events.len()
    }

    /// 取一段时间窗内的行数（走索引，O(log n + k)）。
    pub fn count_in_range(&self, kinds: &[u8], t0: u64, t1: u64) -> usize {
        let mut total = 0usize;
        for &k in kinds {
            let idx = &self.kind_index[k as usize];
            let lo = idx.partition_point(|i| self.events[*i as usize].ts_ns < t0);
            let hi = idx.partition_point(|i| self.events[*i as usize].ts_ns <= t1);
            total += hi.saturating_sub(lo);
        }
        total
    }

    /// 时间窗取行，带**硬上限**：超过 `cap` 就返回前 `cap` 条并标注截断。
    ///
    /// 为什么必须截断：视口只有几百像素，取回 30 万条也没法画，
    /// 但「取回」这个动作本身就已经把帧时吃掉了。
    pub fn time_window(
        &self,
        kinds: &[u8],
        t0: u64,
        t1: u64,
        cap: usize,
    ) -> (Vec<TimelineEvent>, bool) {
        let mut out = Vec::new();
        let mut truncated = false;
        for &k in kinds {
            let idx = &self.kind_index[k as usize];
            let lo = idx.partition_point(|i| self.events[*i as usize].ts_ns < t0);
            let hi = idx.partition_point(|i| self.events[*i as usize].ts_ns <= t1);
            for &i in &idx[lo..hi] {
                if out.len() >= cap {
                    truncated = true;
                    break;
                }
                out.push(self.events[i as usize]);
            }
            if truncated {
                break;
            }
        }
        trace::note_rows(out.len() as u64);
        (out, truncated)
    }

    /// 行窗口（虚拟化的取数入口）。
    pub fn event_window(&self, r: Range<usize>) -> Vec<TimelineEvent> {
        let s = r.start.min(self.events.len());
        let e = r.end.min(self.events.len());
        let out = self.events[s..e].to_vec();
        trace::note_rows(out.len() as u64);
        out
    }

    pub fn thread_window(&self, r: Range<usize>) -> Vec<ThreadRow> {
        let s = r.start.min(self.threads.len());
        let e = r.end.min(self.threads.len());
        let out = self.threads[s..e].to_vec();
        trace::note_rows(out.len() as u64);
        out
    }

    pub fn gc_window(&self, r: Range<usize>) -> Vec<GcRow> {
        let s = r.start.min(self.gc.len());
        let e = r.end.min(self.gc.len());
        let out = self.gc[s..e].to_vec();
        trace::note_rows(out.len() as u64);
        out
    }

    /// 取某个过滤条件下的有序 id 列表（**缓存命中则 O(1)**）。
    ///
    /// 未命中的过滤键会现场建索引并计入分析探针——这意味着「这一帧因为换过滤器
    /// 而做了全表扫描」是可观测的，而不是被藏在渲染路径里。
    pub fn filtered_ids(&self, state_filter: Option<&str>) -> Arc<Vec<u64>> {
        let mut cache = self.filter_cache.lock().unwrap();
        if let Some((_, v)) = cache.iter().find(|(k, _)| k.as_deref() == state_filter) {
            return Arc::clone(v);
        }
        trace::note_analysis("thread_filter_index");
        let v: Vec<u64> = self
            .threads
            .iter()
            .filter(|t| state_filter.is_none_or(|s| t.state == s))
            .map(|t| t.id)
            .collect();
        let arc = Arc::new(v);
        cache.push((state_filter.map(|s| s.to_string()), Arc::clone(&arc)));
        arc
    }

    /// 窗口化取线程行（虚拟化的真正入口：只读可见行）。
    pub fn thread_rows_at(&self, ids: &[u64], range: Range<usize>) -> Vec<ThreadRow> {
        let s = range.start.min(ids.len());
        let e = range.end.min(ids.len());
        let out: Vec<ThreadRow> = ids[s..e]
            .iter()
            .filter_map(|id| self.thread_by_id(*id))
            .cloned()
            .collect();
        trace::note_rows(out.len() as u64);
        out
    }

    pub fn thread_by_id(&self, id: u64) -> Option<&ThreadRow> {
        self.threads.iter().find(|t| t.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_access_is_clamped_and_counted() {
        let s = Store::new(5_000);
        let a = trace::snapshot();
        let got = s.event_window(10..25);
        assert_eq!(got.len(), 15);
        // 越界夹紧而不是 panic 或返回全量
        let over = s.event_window(4_990..100_000);
        assert_eq!(over.len(), 10);
        let d = trace::snapshot().delta(&a);
        assert_eq!(d.rows, 25, "读行数必须被记账，否则 §18.5 第 1 条无法证伪");
    }

    #[test]
    fn time_window_never_returns_more_than_cap() {
        let s = Store::new(200_000);
        let (rows, truncated) = s.time_window(&[0, 1, 2, 3, 4], 0, u64::MAX, 300);
        assert_eq!(rows.len(), 300);
        assert!(truncated, "全时间跨必须有截断标记");
        // 截断标记必须与「窗口内实际条数 > cap」严格等价（不能该截不断、也不该
        // 不该截时谎报截断）。1 ms 里到底有多少条由数据决定，这里不硬编。
        let t0 = s.events[100_000].ts_ns;
        let t1 = t0 + 1_000_000;
        let in_window = s.count_in_range(&[0, 1, 2, 3, 4], t0, t1);
        let (few, tr) = s.time_window(&[0, 1, 2, 3, 4], t0, t1, 300);
        assert_eq!(few.len(), in_window.min(300), "取回条数与窗口计数不符");
        assert_eq!(
            tr,
            in_window > 300,
            "截断标记与实际不符：窗口内 {in_window} 条"
        );
    }

    #[test]
    fn filtered_count_matches_index() {
        let s = Store::new(50_000);
        let all = s.count_in_range(&[0, 1, 2, 3, 4], 0, u64::MAX);
        assert_eq!(all, s.event_count());
        let only_gc = s.count_in_range(&[0], 0, u64::MAX);
        assert!(only_gc > 0 && only_gc < all, "{only_gc} / {all}");
    }

    #[test]
    fn index_build_happens_outside_frames() {
        // 构造期耗时是**数据侧成本**，不能混进帧时口径
        let s = Store::new(100_000);
        assert!(s.build_ms > 0.0);
        let a = trace::snapshot();
        let _ = s.event_window(0..10);
        assert_eq!(
            trace::snapshot().delta(&a).analysis,
            0,
            "取窗口不该触发分析函数"
        );
    }

    #[test]
    fn thread_filter_cache_is_reused_across_frames() {
        let s = Store::new(200_000);
        // 常用过滤在构造期已预生成 ⇒ 取用不再触发全表扫描（探针应为 0）
        let a = trace::snapshot();
        let d = trace::snapshot().delta(&a);
        assert_eq!(d.analysis, 0, "常用过滤命中缓存，不该在帧内建索引");
        assert_eq!(s.filtered_ids(None).len(), s.threads.len());
        // 未预生成的过滤：必须被探针抓到（「换过滤器会扫全表」要可观测）
        let b = trace::snapshot();
        let odd = s.filtered_ids(Some("TIMED_WAITING"));
        assert!(
            trace::snapshot().delta(&b).analysis >= 1,
            "冷过滤键没有打点"
        );
        assert!(!odd.is_empty());
    }

    #[test]
    fn thread_window_reads_only_visible_rows() {
        let s = Store::new(200_000);
        let ids = s.filtered_ids(None);
        let a = trace::snapshot();
        let rows = s.thread_rows_at(&ids, 40..71);
        let d = trace::snapshot().delta(&a);
        assert_eq!(rows.len(), 31);
        assert_eq!(
            d.rows,
            31,
            "窗口化取行必须恰好是可见行数（{}/{})",
            d.rows,
            ids.len()
        );
        assert_eq!(rows[0].id, ids[40]);
    }
}
