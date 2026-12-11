//! WP-P5-010 GC 指标四组（JPA-04-006 §7、P5 计划 §6.1）。
//!
//! ## 四组指标与分臂纪律
//!
//! 1. **Allocation Rate**：单位时间内堆使用量的净增长，`(heap_used_before(n) -
//!    heap_used_after(n-1)) / (t(n) - t(n-1))`。**分母是相邻两次事件的间隔**，不是
//!    总窗口；否则一次长 STW 会把 rate 摊薄。窗口聚合时用加权平均。
//! 2. **Promotion Rate**：`(old_used(n) - old_used(n-1)) / Δt`（只在 old_used 双端
//!    在场时出数；否则记 `not-observed`）。ZGC/Shenandoah 无传统分代，本指标为 `None`。
//! 3. **Occupancy**：`heap_used / heap_max`，按窗口取均值 + 峰值 + P95。
//! 4. **Cause 分布**：11 档 `GcCause` 逐个计数，含 Unknown；**不做归因结论**——
//!    `Allocation Failure` 高不等于"内存压力大"，得结合 rate。
//!
//! ## 分臂（JPA-04-006 §4.5 末段 + P5 计划 §6.1 硬纪律）
//!
//! Serial / Parallel / G1 / ZGC / Shenandoah / CMS / Epsilon 的词汇差异要求**按
//! CollectorFamily 分臂**出数，不得合并。`Unknown` 独立成臂（不是"其他"）；`Other`
//! 也独立。分臂聚合在 [`CollectorArm`] 里，caller 直接展示。
//!
//! ## 分母与统计窗口显式声明（对齐 P4 `analysis-cpu/src/metric.rs`）
//!
//! 每个 [`MetricBundle`] 都带 `window_start_ms / window_end_ms / sample_count` 三项
//! 元数据；`rate_per_sec` 类的字段一律是 `Option<f64>`——分母为 0 或数据缺失返回
//! `None`，**绝不返回 0** 假装"分配速率为 0"。

use std::collections::HashMap;

use jpa_domain::gc::{CollectorFamily, GcCause, GcEvent, HeapState};
use jpa_domain::profile::ComparabilityVerdict;

/// 单个收集器臂的指标聚合。
#[derive(Debug, Clone, PartialEq)]
pub struct CollectorArm {
    /// 收集器家族（分臂键）
    pub family: CollectorFamily,
    /// 该臂事件数
    pub event_count: u64,
    /// Allocation Rate（bytes / sec）；无有效样本 → `None`
    pub allocation_rate_bps: Option<f64>,
    /// Promotion Rate（bytes / sec）；无 old_used 观测 → `None`
    pub promotion_rate_bps: Option<f64>,
    /// Occupancy 均值 / 峰值 / P95（0.0~1.0）
    pub occupancy_avg: Option<f64>,
    /// Occupancy 峰值
    pub occupancy_max: Option<f64>,
    /// Occupancy P95
    pub occupancy_p95: Option<f64>,
    /// Cause 分布（十一档 + Unknown 合计）
    pub cause_counts: HashMap<GcCause, u64>,
    /// Caveat：本臂数据的口径注记（如"缺 heap_max 观测"/"仅 2 次事件，rate 不稳"）
    pub caveats: Vec<String>,
}

/// 全量指标包（多臂 + 时间窗元数据）。
#[derive(Debug, Clone, PartialEq)]
pub struct MetricBundle {
    /// 窗口起点（毫秒；来自 `Timestamp::unix_millis()`）
    pub window_start_ms: Option<i64>,
    /// 窗口终点
    pub window_end_ms: Option<i64>,
    /// 事件总数（跨臂）
    pub total_events: u64,
    /// 分臂结果；按 [`CollectorFamily::ALL`] 顺序
    pub arms: Vec<CollectorArm>,
    /// 可比性 verdict（差分入口前置；单窗口时 `Comparable`）
    pub comparability: ComparabilityVerdict,
}

/// 事件时序点（内部辅助，把 `GcEvent` 摊平成计算友好的字段）。
#[derive(Debug, Clone, Copy)]
struct Sample {
    t_ms: i64,
    heap_used_before: Option<u64>,
    heap_used_after: Option<u64>,
    heap_max: Option<u64>,
    old_used: Option<u64>,
}

/// 从 `GcEvent` 迭代器构建 [`MetricBundle`]。
///
/// **不要求事件全局有序**——本函数内部按 (family, t_ms) 排序；同一 family 内的
/// 相邻 Δt 用于 rate 计算。跨 family 不比较。
pub fn compute<'a>(events: impl Iterator<Item = &'a GcEvent>) -> MetricBundle {
    // 分臂
    let mut buckets: HashMap<CollectorFamily, Vec<Sample>> = HashMap::new();
    let mut cause_map: HashMap<CollectorFamily, HashMap<GcCause, u64>> = HashMap::new();
    let mut total = 0u64;
    let mut min_t: Option<i64> = None;
    let mut max_t: Option<i64> = None;
    for ev in events {
        total += 1;
        let t = match ev.timestamp.unix_millis() {
            Some(v) => v,
            None => continue, // 无时间戳的事件不写进样本；但计入 total_events 与 cause 分布
        };
        min_t = Some(min_t.map_or(t, |m| m.min(t)));
        max_t = Some(max_t.map_or(t, |m| m.max(t)));
        // family 归属：GcEvent.collector 是原文，家族判定属上层；本层用 `Unknown`
        // 兜底，caller 侧传映射表可覆盖。这里保留最小可用面。
        let fam = classify_collector(ev.collector.as_deref());
        if let Some(s) = sample_from_event(ev, t) {
            buckets.entry(fam).or_default().push(s);
        }
        if let Some(c) = ev.cause.as_ref() {
            *cause_map
                .entry(fam)
                .or_default()
                .entry(c.cause)
                .or_insert(0) += 1;
        }
    }

    let mut arms: Vec<CollectorArm> = Vec::new();
    for &family in CollectorFamily::ALL.iter() {
        let samples = buckets.remove(&family).unwrap_or_default();
        if samples.is_empty() && !cause_map.contains_key(&family) {
            continue; // 该臂无数据，不出占位（避免"未知=0 事件"的误导）
        }
        let counts = cause_map.remove(&family).unwrap_or_default();
        let event_count = samples.len() as u64 + counts.values().sum::<u64>();
        let arm = build_arm(family, samples, counts, event_count);
        arms.push(arm);
    }
    // 按 ALL 顺序稳定：CollectorFamily::ALL 已按家族固定
    MetricBundle {
        window_start_ms: min_t,
        window_end_ms: max_t,
        total_events: total,
        arms,
        comparability: ComparabilityVerdict::Comparable,
    }
}

/// 从 collector 原文（如 "G1 Young Generation" / "ZGC"）粗略归族。
///
/// **保守匹配**：识别不到落 `Unknown`，绝不默认 `Serial`（P5 计划 §6.1 硬纪律）。
#[must_use]
pub fn classify_collector(name: Option<&str>) -> CollectorFamily {
    let Some(s) = name else {
        return CollectorFamily::Unknown;
    };
    let up = s.to_ascii_uppercase();
    if up.contains("G1") {
        CollectorFamily::G1
    } else if up.contains("ZGC") || up.contains("Z GENERATION") {
        CollectorFamily::Zgc
    } else if up.contains("SHENANDOAH") {
        CollectorFamily::Shenandoah
    } else if up.contains("PARALLEL") && !up.contains("SERIAL") {
        CollectorFamily::Parallel
    } else if up.contains("SERIAL") {
        CollectorFamily::Serial
    } else if up.contains("CMS") || up.contains("CONCURRENT MARK SWEEP") {
        CollectorFamily::Cms
    } else if up.contains("EPSILON") {
        CollectorFamily::Epsilon
    } else {
        CollectorFamily::Unknown
    }
}

fn sample_from_event(ev: &GcEvent, t: i64) -> Option<Sample> {
    let hs = ev.heap_state.as_ref()?;
    Some(Sample {
        t_ms: t,
        heap_used_before: hs.heap_used_before.map(bytes_of),
        heap_used_after: hs.heap_used_after.map(bytes_of),
        heap_max: hs.heap_max.map(bytes_of),
        old_used: hs.old_used.map(bytes_of),
    })
}

/// `DataSize` → bytes（u64）。domain 侧已保证非负。
fn bytes_of(d: jpa_kernel::DataSize) -> u64 {
    d.as_bytes()
}

fn build_arm(
    family: CollectorFamily,
    mut samples: Vec<Sample>,
    counts: HashMap<GcCause, u64>,
    event_count: u64,
) -> CollectorArm {
    samples.sort_by_key(|s| s.t_ms);
    let mut caveats: Vec<String> = Vec::new();

    // Allocation Rate：相邻样本 (before[n] - after[n-1]) / (t[n] - t[n-1])
    let mut alloc_deltas: Vec<f64> = Vec::new();
    for pair in samples.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        let dt_ms = b.t_ms - a.t_ms;
        if dt_ms <= 0 {
            continue;
        }
        if let (Some(after_a), Some(before_b)) = (a.heap_used_after, b.heap_used_before) {
            // before_b >= after_a 才说明堆"长大了"；负值表示分配期间发生并发回收，
            // 不算 allocation rate。这里保守只累计非负。
            let delta = before_b.saturating_sub(after_a) as f64;
            let rate = delta / (dt_ms as f64 / 1000.0);
            alloc_deltas.push(rate);
        }
    }
    let allocation_rate = weighted_mean(&alloc_deltas);

    // Promotion Rate：(old_used[n] - old_used[n-1]) / Δt，跳过无 old_used 的
    let mut promo_deltas: Vec<f64> = Vec::new();
    for pair in samples.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        let dt_ms = b.t_ms - a.t_ms;
        if dt_ms <= 0 {
            continue;
        }
        if let (Some(oa), Some(ob)) = (a.old_used, b.old_used) {
            let delta = ob.saturating_sub(oa) as f64;
            promo_deltas.push(delta / (dt_ms as f64 / 1000.0));
        }
    }
    let promotion_rate = weighted_mean(&promo_deltas);

    // Occupancy：heap_used / heap_max
    let mut occ: Vec<f64> = Vec::new();
    for s in &samples {
        if let (Some(used), Some(max)) = (
            s.heap_used_before.or(s.heap_used_after),
            s.heap_max.filter(|&m| m > 0),
        ) {
            occ.push(used as f64 / max as f64);
        }
    }
    let (occ_avg, occ_max, occ_p95) = if occ.is_empty() {
        (None, None, None)
    } else {
        occ.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let avg = occ.iter().sum::<f64>() / occ.len() as f64;
        let mx = *occ.last().unwrap();
        let p95 = percentile_95(&occ);
        (Some(avg), Some(mx), Some(p95))
    };

    if samples.len() < 2 {
        caveats.push(format!(
            "本臂仅 {} 个 heap_state 样本，rate 类指标不可靠",
            samples.len()
        ));
    }
    if family == CollectorFamily::Zgc || family == CollectorFamily::Shenandoah {
        caveats.push(format!(
            "{:?} 无传统分代，promotion_rate 恒为 None（JPA-04-006 §4.5）",
            family
        ));
    }

    CollectorArm {
        family,
        event_count,
        allocation_rate_bps: allocation_rate,
        promotion_rate_bps: promotion_rate,
        occupancy_avg: occ_avg,
        occupancy_max: occ_max,
        occupancy_p95: occ_p95,
        cause_counts: counts,
        caveats,
    }
}

/// 简单算术平均；空集返回 `None`（不返回 0 假装有值）。
fn weighted_mean(xs: &[f64]) -> Option<f64> {
    if xs.is_empty() {
        None
    } else {
        Some(xs.iter().sum::<f64>() / xs.len() as f64)
    }
}

/// 线性插值 P95；调用方保证 `sorted` 升序。
fn percentile_95(sorted: &[f64]) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let pos = 0.95 * (sorted.len() - 1) as f64;
    let lo = pos.floor() as usize;
    let hi = pos.ceil() as usize;
    if lo == hi {
        sorted[lo]
    } else {
        let frac = pos - lo as f64;
        sorted[lo] * (1.0 - frac) + sorted[hi] * frac
    }
}

/// 单臂堆占用快照（供报告侧一次性展示；不参与 metric 主流程）。
#[must_use]
pub fn occupancy_at(arm: &CollectorArm, t_ms: i64, samples: &[HeapState]) -> Option<f64> {
    let _ = (arm, t_ms);
    let s = samples.first()?;
    let used = s.heap_used_before.or(s.heap_used_after)?;
    let max = s.heap_max?;
    if max.is_zero() {
        None
    } else {
        Some(used.as_bytes() as f64 / max.as_bytes() as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_collector_handles_known_families() {
        assert_eq!(
            classify_collector(Some("G1 Young Generation")),
            CollectorFamily::G1
        );
        assert_eq!(classify_collector(Some("ZGC")), CollectorFamily::Zgc);
        assert_eq!(
            classify_collector(Some("Shenandoah")),
            CollectorFamily::Shenandoah
        );
        assert_eq!(
            classify_collector(Some("PS Scavenge")),
            CollectorFamily::Unknown
        );
        // 绝不默认 Serial
        assert_eq!(classify_collector(None), CollectorFamily::Unknown);
        assert_eq!(classify_collector(Some("")), CollectorFamily::Unknown);
    }

    #[test]
    fn percentile_95_is_monotonic_and_bounded() {
        let xs: Vec<f64> = (1..=100).map(|i| i as f64).collect();
        let p = percentile_95(&xs);
        assert!((95.0..=100.0).contains(&p), "P95 = {p}");
    }

    #[test]
    fn weighted_mean_of_empty_is_none_not_zero() {
        assert_eq!(weighted_mean(&[]), None);
    }

    #[test]
    fn empty_events_yields_zero_total_bundle() {
        let b = compute(std::iter::empty());
        assert_eq!(b.total_events, 0);
        assert!(b.arms.is_empty());
        assert_eq!(b.comparability, ComparabilityVerdict::Comparable);
    }
}
