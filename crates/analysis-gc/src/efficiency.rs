//! WP-P5-011 GC 效率与跨域关联（JPA-04-006 §8、P5 计划 §6.2）。
//!
//! ## 三条硬纪律
//!
//! 1. **相关性 ≠ 因果**。跨域读 CPU / 线程 / 延迟数据只能以 **domain 对象为参数**，
//!    **绝不 `use jpa_analysis_memory::` 或 `use jpa_analysis_cpu::`**
//!    （`JPA-09-003` §5.3 禁 Analysis A→B）。本模块给出的 [`CrossDomainCorrelation`]
//!    只披露"同时窗共现 + 证据引用"，因果断言一律拒答。
//! 2. **Overhead 的分母必须显式**：STW 时间占比 = `Σ pause_duration / window_duration`。
//!    `window_duration ≤ 0` 或 `pause_duration` 缺失时返回 `None`，绝不返回 0。
//! 3. **回收效果** `(before - after) / before`：只在 before > 0 时出数；负值（分配
//!    比回收快）不算"效果为负"，标注 `Reclaimed: 0, Net: 增长量` 交 caller 解读。

use std::collections::HashMap;

use jpa_domain::gc::{CollectorFamily, GcEvent, GcEventType};
use jpa_domain::profile::ComparabilityVerdict;
use jpa_kernel::Timestamp;

/// GC 效率聚合。
#[derive(Debug, Clone, PartialEq)]
pub struct EfficiencyBundle {
    /// 分臂结果（每 family 一份）
    pub arms: Vec<CollectorArm>,
    /// 全窗口时长（毫秒）；无时间戳或样本 < 2 → `None`
    pub window_ms: Option<i64>,
    /// 可比性 verdict
    pub comparability: ComparabilityVerdict,
}

/// 单个收集器臂的效率指标。
#[derive(Debug, Clone, PartialEq)]
pub struct CollectorArm {
    /// 家族
    pub family: CollectorFamily,
    /// STW 总时长（毫秒，**亚毫秒精度**）
    ///
    /// 口径：逐事件取纳秒累加、出数时一次换算，**不逐事件截断**。逐事件
    /// `as_millis()` 会把 12.5ms 记成 12ms，四事件序列累计少报 1.5ms——这是
    /// POC-11 实测口径（`poc/reports/data/POC-11-analysis.json` 的
    /// `stw_total_ms: 456.352`）与生产曾不一致的那处，POC-16 正式臂把它对齐回来。
    pub stw_total_ms: f64,
    /// 进 STW 统计的**停顿记录数**（口径见 [`CollectorArm::stw_total_ms`]）
    ///
    /// 与 `frequency_per_sec` 的分母（[`CollectorArm::gc_cycles`]）不是同一个数：
    /// 并发收集器一轮周期可包含多个阶段停顿（ZGC 3 个），两个数都得给。
    pub stw_events: u64,
    /// GC 周期数（`GcEventType::Cycle` 记录数）= 冻结口径的「GC 次数」
    ///
    /// 不用「全部记录数」（含相位/并发阶段，会胖几倍）也不用停顿数（并发收集器
    /// 一轮周期多个停顿）——POC-16 冻结夹具的 `count = 4` 就是周期数。
    pub gc_cycles: u64,
    /// 平均单次停顿（毫秒）= `stw_total_ms / stw_events`；无停顿记录 → `None`
    pub avg_pause_ms: Option<f64>,
    /// 单次最长停顿（毫秒）；该臂没有任何带时长的停顿记录 → `None`
    pub max_pause_ms: Option<f64>,
    /// Overhead = STW / 窗口，0.0~1.0；窗口不可用 → `None`
    pub overhead: Option<f64>,
    /// GC 频率（周期/秒）= `gc_cycles / 窗口秒`；窗口不可用或无周期 → `None`
    pub frequency_per_sec: Option<f64>,
    /// 该臂回收字节总量（Σ before − after，只计 before ≥ after 的观测）
    pub reclaimed_total_bytes: u64,
    /// 平均单次回收字节
    pub avg_reclaimed_bytes: Option<f64>,
    /// 回收效果均值（(before - after) / before）
    pub avg_reclaim_ratio: Option<f64>,
    /// Caveat 列表
    pub caveats: Vec<String>,
}

/// 跨域共现（只报"同时窗"，不报因果）。
#[derive(Debug, Clone, PartialEq)]
pub struct CrossDomainCorrelation {
    /// 时间窗起点
    pub window_start: Timestamp,
    /// 时间窗终点
    pub window_end: Timestamp,
    /// 窗内 GC 事件数
    pub gc_events_in_window: u64,
    /// 窗内 STW 毫秒数（亚毫秒精度，口径同 [`CollectorArm::stw_total_ms`]）
    pub stw_ms_in_window: f64,
    /// 关联到的 domain 对象引用（caller 传入，本模块**不解释**语义）；
    /// 键 = 事实来源（如 "cpu_hotspot_snapshot_id"），值 = 该事实的身份字符串。
    pub referenced_facts: HashMap<String, String>,
    /// 免责声明（"仅共现、不构成因果"）
    pub disclaimer: &'static str,
}

impl CrossDomainCorrelation {
    /// 共现结论的固定免责文案（供报告侧一次性引用）。
    pub const DISCLAIMER: &'static str =
        "本记录只披露 GC 事件与所引用事实在同一时间窗内的共现关系，不构成因果判定。";
}

/// 从 `GcEvent` 迭代器构建 [`EfficiencyBundle`]。
///
/// # STW 口径（单一出处）
///
/// **STW 只累加 `GcEventType::Pause`**——一条 `Pause` 就是一次独立的应用停死单位。
/// `Cycle` / `Phase` / `ConcurrentPhase` 一律不进 STW 分子：GC 周期记录的时长可能是
/// 并发跨度，相位记录可能是同一次停顿的分量，两者加进来都会虚报停死时长。
/// 「哪条源记录算一次 `Pause`」由取数侧（`application::gc_service` 的 `pause_source`
/// 投影）决定，本层不再看原文标签——否则口径会在两处漂移。
///
/// 回收效果仍取 `Pause | Cycle`：heap before/after 只在周期级观测点上出现，
/// 但任何一侧带上堆状态都应计入（JFR 通道的停顿记录自带堆状态）。
/// 其他事件计入 `frequency_per_sec` 的分母但不进分子（避免并发阶段被算作停顿）。
pub fn compute<'a>(events: impl Iterator<Item = &'a GcEvent>) -> EfficiencyBundle {
    let mut per_family: HashMap<CollectorFamily, FamilyAcc> = HashMap::new();
    let mut min_t: Option<i64> = None;
    let mut max_t: Option<i64> = None;
    for ev in events {
        let t = match ev.timestamp.unix_millis() {
            Some(v) => v,
            None => continue,
        };
        min_t = Some(min_t.map_or(t, |m| m.min(t)));
        max_t = Some(max_t.map_or(t, |m| m.max(t)));
        let fam = crate::metric::classify_collector(ev.collector.as_deref());
        let acc = per_family.entry(fam).or_default();
        match ev.event_type {
            // STW 只取停顿单位（口径见 `compute` 的文档注释）。
            GcEventType::Pause => {
                if let Some(d) = ev.duration.as_ref() {
                    let nanos = d.as_nanos() as u64;
                    acc.stw_ns += nanos;
                    acc.stw_events += 1;
                    acc.max_pause_ns = Some(acc.max_pause_ns.map_or(nanos, |m| m.max(nanos)));
                }
                accumulate_reclaim(acc, ev);
            }
            GcEventType::Cycle => {
                acc.cycles += 1;
                accumulate_reclaim(acc, ev);
            }
            _ => {}
        }
    }
    let window_ms = match (min_t, max_t) {
        (Some(a), Some(b)) if b > a => Some(b - a),
        _ => None,
    };
    let arms = CollectorFamily::ALL
        .iter()
        .filter_map(|f| per_family.remove(f).map(|acc| acc.into_arm(*f, window_ms)))
        .collect();
    EfficiencyBundle {
        arms,
        window_ms,
        comparability: ComparabilityVerdict::Comparable,
    }
}

/// 跨域共现查询（caller 提供 domain 侧时间窗与引用事实）。
///
/// **不解释** `referenced_facts` 的语义，只做时间窗对齐与 GC 侧计数。因果断言
/// 在 caller 层拒答（P5 计划 Stage 6.2 硬纪律）。
#[must_use]
pub fn correlate_with_window<'a>(
    events: impl Iterator<Item = &'a GcEvent>,
    window_start: Timestamp,
    window_end: Timestamp,
    referenced_facts: HashMap<String, String>,
) -> CrossDomainCorrelation {
    let start_ms = match window_start.unix_millis() {
        Some(v) => v,
        None => {
            return CrossDomainCorrelation {
                window_start,
                window_end,
                gc_events_in_window: 0,
                stw_ms_in_window: 0.0,
                referenced_facts,
                disclaimer: CrossDomainCorrelation::DISCLAIMER,
            }
        }
    };
    let end_ms = match window_end.unix_millis() {
        Some(v) => v,
        None => {
            return CrossDomainCorrelation {
                window_start,
                window_end,
                gc_events_in_window: 0,
                stw_ms_in_window: 0.0,
                referenced_facts,
                disclaimer: CrossDomainCorrelation::DISCLAIMER,
            }
        }
    };
    let mut gc_in_window = 0u64;
    let mut stw_ns_in_window = 0u64;
    for ev in events {
        let t = match ev.timestamp.unix_millis() {
            Some(v) => v,
            None => continue,
        };
        if t < start_ms || t > end_ms {
            continue;
        }
        gc_in_window += 1;
        if matches!(ev.event_type, GcEventType::Pause) {
            if let Some(d) = ev.duration.as_ref() {
                stw_ns_in_window += d.as_nanos() as u64;
            }
        }
    }
    CrossDomainCorrelation {
        window_start,
        window_end,
        gc_events_in_window: gc_in_window,
        stw_ms_in_window: stw_ns_in_window as f64 / 1_000_000.0,
        referenced_facts,
        disclaimer: CrossDomainCorrelation::DISCLAIMER,
    }
}

/// 回收效果累计：只在 before > 0 且 before ≥ after 时计入（硬纪律 3）。
fn accumulate_reclaim(acc: &mut FamilyAcc, ev: &GcEvent) {
    let Some(hs) = ev.heap_state.as_ref() else {
        return;
    };
    let (Some(b), Some(a)) = (hs.heap_used_before, hs.heap_used_after) else {
        return;
    };
    let bb = b.as_bytes();
    let aa = a.as_bytes();
    if bb > 0 && bb >= aa {
        acc.reclaimed_sum += bb - aa;
        acc.ratio_sum += (bb - aa) as f64 / bb as f64;
        acc.ratio_count += 1;
    }
}

/// 内部累计器。
#[derive(Debug, Default)]
struct FamilyAcc {
    /// GC 周期记录数（`frequency_per_sec` 的分母）
    cycles: u64,
    /// STW 纳秒和（不在累加处换算毫秒，见 [`CollectorArm::stw_total_ms`] 的口径注释）
    stw_ns: u64,
    /// 带时长的停顿记录计数
    stw_events: u64,
    /// 单次最长停顿（纳秒）
    max_pause_ns: Option<u64>,
    reclaimed_sum: u64,
    ratio_sum: f64,
    ratio_count: u64,
}

impl FamilyAcc {
    fn into_arm(self, family: CollectorFamily, window_ms: Option<i64>) -> CollectorArm {
        let mut caveats = Vec::new();
        // 一次换算，不在累加处逐事件取整（口径注释见 `CollectorArm::stw_total_ms`）。
        let stw_total_ms = self.stw_ns as f64 / 1_000_000.0;
        let max_pause_ms = self.max_pause_ns.map(|nanos| nanos as f64 / 1_000_000.0);
        let avg_pause_ms = (self.stw_events > 0).then(|| stw_total_ms / self.stw_events as f64);
        let overhead = window_ms
            .filter(|w| *w > 0)
            .map(|w| stw_total_ms / w as f64);
        let freq = window_ms
            .filter(|w| *w > 0)
            .filter(|_| self.cycles > 0)
            .map(|w| self.cycles as f64 / (w as f64 / 1000.0));
        let avg_reclaimed = if self.ratio_count > 0 {
            Some(self.reclaimed_sum as f64 / self.ratio_count as f64)
        } else {
            None
        };
        let avg_ratio = if self.ratio_count > 0 {
            Some(self.ratio_sum / self.ratio_count as f64)
        } else {
            None
        };
        if window_ms.is_none() {
            caveats.push("窗口时长不可用（样本 < 2 或时间戳全部相同）".to_string());
        }
        if self.ratio_count == 0 {
            caveats.push("无 heap before/after 观测，回收效果为 None".to_string());
        }
        if self.stw_events == 0 {
            // 0.000ms 有两种成因：确实没停顿，还是日志根本没给耗时。不披露
            // 这一层就会把「没观测到」当成「观测到零」（§5.3 第 8 项）。
            caveats.push(
                "无带时长的停顿记录，STW 总时长 0.000ms 是「未观测」而非「无停顿」".to_string(),
            );
        }
        CollectorArm {
            family,
            stw_total_ms,
            stw_events: self.stw_events,
            gc_cycles: self.cycles,
            avg_pause_ms,
            max_pause_ms,
            overhead,
            frequency_per_sec: freq,
            reclaimed_total_bytes: self.reclaimed_sum,
            avg_reclaimed_bytes: avg_reclaimed,
            avg_reclaim_ratio: avg_ratio,
            caveats,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_events_returns_zero_window() {
        let b = compute(std::iter::empty());
        assert!(b.arms.is_empty());
        assert_eq!(b.window_ms, None);
    }

    #[test]
    fn cross_domain_correlation_carries_disclaimer() {
        let t = Timestamp::from_unix_millis(1000);
        let c = correlate_with_window(
            std::iter::empty(),
            t.clone(),
            Timestamp::from_unix_millis(2000),
            HashMap::new(),
        );
        assert!(c.disclaimer.contains("不构成因果"));
        assert_eq!(c.gc_events_in_window, 0);
    }

    #[test]
    fn family_acc_none_when_window_missing() {
        let acc = FamilyAcc::default();
        let arm = acc.into_arm(CollectorFamily::G1, None);
        assert_eq!(arm.overhead, None);
        assert_eq!(arm.frequency_per_sec, None);
    }
}
