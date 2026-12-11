//! Stage 6.3 GC 差分（复用 `domain::profile::ComparabilityVerdict`，P5 计划 §6.3）。
//!
//! ## 类型不可绕过范式（仿 P4 `visualization/src/diff.rs`）
//!
//! 差分入口 [`diff_metrics`] 的**第一参数**是 [`ComparabilityVerdict`]，返回类型
//! [`DiffOutcome`] 有两个变体：
//!
//! - [`DiffOutcome::Numbers`]：只有 verdict 允许比较（`Comparable` / `ComparableWithWarning`）
//!   时才出现，携带字段级 delta；
//! - [`DiffOutcome::NotComparable`]：verdict = `NormalizationRequired` / `NotComparable`
//!   时**只出结论不出数字**——调用方拿不到任何 `delta` 字段，写错也没编译通过的路径。
//!
//! 该范式让"跨收集器/跨窗口直接相减"这类假 delta 在类型层就被挡下（P5 计划 §6.3
//! 与 P4 已 ACCEPTED 的 P4 §6.3 同款）。

use jpa_domain::profile::ComparabilityVerdict;

use crate::efficiency::{CollectorArm as EffArm, EfficiencyBundle};
use crate::metric::{CollectorArm, MetricBundle};

/// 差分结论两态。
#[derive(Debug, Clone, PartialEq)]
pub enum DiffOutcome<T> {
    /// 可比：附字段级 delta
    Numbers(Vec<FieldDelta<T>>),
    /// 不可比：只出 verdict + 说明
    NotComparable {
        /// 拒绝比较的 verdict
        verdict: ComparabilityVerdict,
        /// 人类可读说明（caller 侧展示）
        reason: String,
    },
}

/// 单字段差值。
#[derive(Debug, Clone, PartialEq)]
pub struct FieldDelta<T> {
    /// 字段名（如 "allocation_rate_bps" / "stw_total_ms"）
    pub field: String,
    /// 收集器家族（分臂对账，跨 family 不合并）
    pub family: jpa_domain::gc::CollectorFamily,
    /// 左值
    pub before: Option<T>,
    /// 右值
    pub after: Option<T>,
    /// delta = after - before；任一 None → None
    pub delta: Option<T>,
}

/// 差分两份 [`MetricBundle`]。
#[must_use]
pub fn diff_metrics(
    verdict: ComparabilityVerdict,
    before: &MetricBundle,
    after: &MetricBundle,
) -> DiffOutcome<f64> {
    if !verdict.allows_numbers() {
        return DiffOutcome::NotComparable {
            verdict,
            reason: format!(
                "verdict = {label}，跳过数字比较（复用 domain 侧 ComparabilityVerdict 定档，本层不重算）",
                label = verdict.tag()
            ),
        };
    }
    let mut out = Vec::new();
    for arm_b in &before.arms {
        let arm_a = after.arms.iter().find(|a| a.family == arm_b.family);
        push_f64(
            &mut out,
            "allocation_rate_bps",
            arm_b.family,
            arm_b.allocation_rate_bps,
            arm_a.and_then(|a| a.allocation_rate_bps),
        );
        push_f64(
            &mut out,
            "promotion_rate_bps",
            arm_b.family,
            arm_b.promotion_rate_bps,
            arm_a.and_then(|a| a.promotion_rate_bps),
        );
        push_f64(
            &mut out,
            "occupancy_avg",
            arm_b.family,
            arm_b.occupancy_avg,
            arm_a.and_then(|a| a.occupancy_avg),
        );
        push_f64(
            &mut out,
            "occupancy_max",
            arm_b.family,
            arm_b.occupancy_max,
            arm_a.and_then(|a| a.occupancy_max),
        );
        push_f64(
            &mut out,
            "occupancy_p95",
            arm_b.family,
            arm_b.occupancy_p95,
            arm_a.and_then(|a| a.occupancy_p95),
        );
    }
    DiffOutcome::Numbers(out)
}

/// 差分两份 [`EfficiencyBundle`]。
#[must_use]
pub fn diff_efficiency(
    verdict: ComparabilityVerdict,
    before: &EfficiencyBundle,
    after: &EfficiencyBundle,
) -> DiffOutcome<f64> {
    if !verdict.allows_numbers() {
        return DiffOutcome::NotComparable {
            verdict,
            reason: format!(
                "verdict = {label}，效率指标不做数字对比",
                label = verdict.tag()
            ),
        };
    }
    let mut out = Vec::new();
    for arm_b in &before.arms {
        let arm_a = after.arms.iter().find(|a| a.family == arm_b.family);
        push_u64_as_f64(
            &mut out,
            "stw_events",
            arm_b.family,
            arm_b.stw_events,
            arm_a.map(|a| a.stw_events),
        );
        push_f64(
            &mut out,
            "stw_total_ms",
            arm_b.family,
            // 总量现在带亚毫秒精度，两侧同口径才能相减。
            Some(arm_b.stw_total_ms),
            arm_a.map(|a| a.stw_total_ms),
        );
        push_f64(
            &mut out,
            "max_pause_ms",
            arm_b.family,
            arm_b.max_pause_ms,
            arm_a.and_then(|a| a.max_pause_ms),
        );
        push_f64(
            &mut out,
            "overhead",
            arm_b.family,
            arm_b.overhead,
            arm_a.and_then(|a| a.overhead),
        );
        push_f64(
            &mut out,
            "frequency_per_sec",
            arm_b.family,
            arm_b.frequency_per_sec,
            arm_a.and_then(|a| a.frequency_per_sec),
        );
        push_f64(
            &mut out,
            "avg_reclaimed_bytes",
            arm_b.family,
            arm_b.avg_reclaimed_bytes,
            arm_a.and_then(|a| a.avg_reclaimed_bytes),
        );
        push_f64(
            &mut out,
            "avg_reclaim_ratio",
            arm_b.family,
            arm_b.avg_reclaim_ratio,
            arm_a.and_then(|a| a.avg_reclaim_ratio),
        );
    }
    DiffOutcome::Numbers(out)
}

fn push_f64(
    out: &mut Vec<FieldDelta<f64>>,
    field: &str,
    family: jpa_domain::gc::CollectorFamily,
    b: Option<f64>,
    a: Option<f64>,
) {
    out.push(FieldDelta {
        field: field.to_string(),
        family,
        before: b,
        after: a,
        delta: match (b, a) {
            (Some(x), Some(y)) => Some(y - x),
            _ => None,
        },
    });
}

fn push_u64_as_f64(
    out: &mut Vec<FieldDelta<f64>>,
    field: &str,
    family: jpa_domain::gc::CollectorFamily,
    b: u64,
    a: Option<u64>,
) {
    let bf = b as f64;
    let af = a.map(|v| v as f64);
    out.push(FieldDelta {
        field: field.to_string(),
        family,
        before: Some(bf),
        after: af,
        delta: af.map(|v| v - bf),
    });
}

/// 单臂摘要（供 diff 侧快速展示）。
#[must_use]
pub fn summarize_arm(arm: &CollectorArm) -> String {
    format!(
        "{:?}：events={} alloc_rate={} promotion_rate={} occ_avg={}",
        arm.family,
        arm.event_count,
        arm.allocation_rate_bps
            .map_or("N/A".to_string(), |v| format!("{v:.0} B/s")),
        arm.promotion_rate_bps
            .map_or("N/A".to_string(), |v| format!("{v:.0} B/s")),
        arm.occupancy_avg
            .map_or("N/A".to_string(), |v| format!("{:.2}", v)),
    )
}

/// 效率臂摘要。
#[must_use]
pub fn summarize_eff_arm(arm: &EffArm) -> String {
    format!(
        "{:?}：stw={}ms overhead={} freq={}",
        arm.family,
        arm.stw_total_ms,
        arm.overhead
            .map_or("N/A".to_string(), |v| format!("{:.2}%", v * 100.0)),
        arm.frequency_per_sec
            .map_or("N/A".to_string(), |v| format!("{v:.2}/s")),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::gc::CollectorFamily;

    fn bundle_with(arms: Vec<CollectorArm>) -> MetricBundle {
        MetricBundle {
            window_start_ms: Some(0),
            window_end_ms: Some(1000),
            total_events: arms.iter().map(|a| a.event_count).sum(),
            arms,
            comparability: ComparabilityVerdict::Comparable,
        }
    }

    fn arm_g1(alloc: Option<f64>, occ: Option<f64>) -> CollectorArm {
        CollectorArm {
            family: CollectorFamily::G1,
            event_count: 10,
            allocation_rate_bps: alloc,
            promotion_rate_bps: None,
            occupancy_avg: occ,
            occupancy_max: None,
            occupancy_p95: None,
            cause_counts: Default::default(),
            caveats: Vec::new(),
        }
    }

    #[test]
    fn not_comparable_verdict_returns_no_numbers() {
        let before = bundle_with(vec![arm_g1(Some(1000.0), Some(0.5))]);
        let after = bundle_with(vec![arm_g1(Some(2000.0), Some(0.6))]);
        let v = diff_metrics(ComparabilityVerdict::NotComparable, &before, &after);
        match v {
            DiffOutcome::NotComparable { verdict, reason } => {
                assert_eq!(verdict, ComparabilityVerdict::NotComparable);
                assert!(reason.contains("跳过数字比较"));
            }
            DiffOutcome::Numbers(_) => panic!("NotComparable 时不得返回数字"),
        }
    }

    #[test]
    fn normalization_required_still_allows_numbers_per_domain_semantics() {
        // P5 计划 §6.3：只有 `NotComparable` 下"只出结论不出数字"；
        // `NormalizationRequired` 侧 caller 附归一化分母后仍可取数。
        let before = bundle_with(vec![arm_g1(Some(1000.0), None)]);
        let after = bundle_with(vec![arm_g1(Some(2000.0), None)]);
        let v = diff_metrics(ComparabilityVerdict::NormalizationRequired, &before, &after);
        assert!(matches!(v, DiffOutcome::Numbers(_)));
    }

    #[test]
    fn comparable_yields_delta_per_field() {
        let before = bundle_with(vec![arm_g1(Some(1000.0), Some(0.5))]);
        let after = bundle_with(vec![arm_g1(Some(2000.0), Some(0.6))]);
        let v = diff_metrics(ComparabilityVerdict::Comparable, &before, &after);
        match v {
            DiffOutcome::Numbers(items) => {
                let alloc = items
                    .iter()
                    .find(|d| d.field == "allocation_rate_bps")
                    .unwrap();
                assert_eq!(alloc.before, Some(1000.0));
                assert_eq!(alloc.after, Some(2000.0));
                assert_eq!(alloc.delta, Some(1000.0));
            }
            DiffOutcome::NotComparable { .. } => panic!("Comparable 时应出数字"),
        }
    }

    #[test]
    fn missing_pair_yields_none_delta() {
        let before = bundle_with(vec![arm_g1(Some(1000.0), None)]);
        let after = bundle_with(vec![]);
        let v = diff_metrics(ComparabilityVerdict::Comparable, &before, &after);
        match v {
            DiffOutcome::Numbers(items) => {
                let alloc = items
                    .iter()
                    .find(|d| d.field == "allocation_rate_bps")
                    .unwrap();
                assert_eq!(alloc.after, None);
                assert_eq!(alloc.delta, None);
            }
            _ => panic!(),
        }
    }

    #[test]
    fn summarize_arm_has_readable_text() {
        let s = summarize_arm(&arm_g1(Some(500.0), Some(0.75)));
        assert!(s.contains("500 B/s"), "actual: {s}");
        assert!(s.contains("0.75"), "actual: {s}");
    }
}
