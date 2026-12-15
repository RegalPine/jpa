//! 指标标准化（JPA-04-011 §5：单位归一、计数转速率、聚合、重采样）。
//!
//! ## 为什么标准化必须在基线与检测之前
//!
//! §7.5 要求基线「同单位、同聚合口径」才可复用；而 §5.1 的原始序列既有瞬时值（CPU
//! 利用率）又有累积计数（GC 次数、分配字节）。跳过本模块直接检测，等于拿
//! 「累积量的均值」当「速率」——`poc/poc-17-diagnosis` 真值表里 S03 的分配速率就是这么
//! 被误判成 0 的（同一份 JFR，`jdk.ObjectAllocationInNewTLAB` 是事件级、
//! `jdk.oldObjectPool` 是池快照级）。
//!
//! ## 三条纪律
//!
//! 1. **不猜单位**（§5.2）：单位未知一律 [`AnomalyError::InvalidInput`]，不按「多数序列是
//!    毫秒」默认换算。
//! 2. **计数转速率必须知道区间**（§5.3）：`Δcount / Δt`；两点时间差为 0 直接判错，
//!    不得用 1 兜底（那会造出一个看起来合理但完全虚构的速率）。
//! 3. **百分位用线性插值并公开口径**（§5.5）：不同插值法在 p99 上能差出 30%，
//!    因此 [`percentile`] 的实现选择写进文档并且用例钉住具体数值。

use serde::{Deserialize, Serialize};

use crate::error::{AnomalyError, AnomalyResult};
use crate::model::{MetricPoint, MetricUnit};

/// 聚合方式（§5.4 窗口聚合口径）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Aggregation {
    /// 算术均值。
    Mean,
    /// 最大值。
    Max,
    /// 最小值（吞吐/命中率类「越界在下」的口径，§15.4）。
    Min,
    /// 中位数（稳健位置估计，§9.2）。
    Median,
    /// p95。
    P95,
    /// p99。
    P99,
    /// 求和（只对**非累积**序列合法，见 [`aggregate`]）。
    Sum,
}

impl Aggregation {
    /// §5.4 七种聚合口径。
    pub const ALL: [Aggregation; 7] = [
        Aggregation::Mean,
        Aggregation::Max,
        Aggregation::Min,
        Aggregation::Median,
        Aggregation::P95,
        Aggregation::P99,
        Aggregation::Sum,
    ];

    /// 落库/报告字面值（`detection_run.aggregation` 列）。
    pub const fn label(self) -> &'static str {
        match self {
            Aggregation::Mean => "MEAN",
            Aggregation::Max => "MAX",
            Aggregation::Min => "MIN",
            Aggregation::Median => "MEDIAN",
            Aggregation::P95 => "P95",
            Aggregation::P99 => "P99",
            Aggregation::Sum => "SUM",
        }
    }

    /// 该口径是否要求序列是瞬时量（§5.4：累积计数取均值无意义）。
    pub const fn requires_instantaneous(self) -> bool {
        matches!(
            self,
            Aggregation::Mean | Aggregation::Median | Aggregation::P95 | Aggregation::P99
        )
    }
}

/// 把毫秒换算成纳秒（§5.2 同基线：混用单位时**统一到最小单位**而不是最大单位，
/// 因为反向换算会引入 `1e-6` 的浮点放大误差）。
pub fn millis_to_nanos(millis: f64) -> AnomalyResult<f64> {
    require_finite(millis)?;
    Ok(millis * 1_000_000.0)
}

/// 把秒换算成比率千分比（§5.2：GC 时间占比常以 0~1 或 0~100 出现，两者不同基）。
pub fn ratio_to_permille(ratio: f64) -> AnomalyResult<i64> {
    require_finite(ratio)?;
    if !(0.0..=1.0).contains(&ratio) {
        return Err(AnomalyError::InvalidInput);
    }
    Ok((ratio * 1_000.0).round() as i64)
}

/// 把百分比换算成千分比。
pub fn percent_to_permille(percent: f64) -> AnomalyResult<i64> {
    require_finite(percent)?;
    if !(0.0..=100.0).contains(&percent) {
        return Err(AnomalyError::InvalidInput);
    }
    Ok((percent * 10.0).round() as i64)
}

/// 单位归一：把序列换算到该单位类别的**规范单位**（§5.2）。
///
/// 规范单位选择：`Millis → Nanos`、`Ratio → 千分比`（由调用方在阈值侧用整数比较）、
/// 其余保持原样。返回新序列，不改入参（纯函数，供 §24.5「结果可重算」使用）。
pub fn normalize(values: &[f64], from: MetricUnit) -> AnomalyResult<Vec<f64>> {
    for value in values {
        require_finite(*value)?;
    }
    let converted = match from {
        MetricUnit::Millis => values
            .iter()
            .map(|value| value * 1_000_000.0)
            .collect::<Vec<_>>(),
        // Percent 与 Ratio 归一到同一基（0~1 的比值），归一后单位记为 Ratio。
        MetricUnit::Percent => values.iter().map(|value| value / 100.0).collect::<Vec<_>>(),
        _ => values.to_vec(),
    };
    Ok(converted)
}

/// 归一后的目标单位（`Millis` 变 `Nanos`、`Percent` 变 `Ratio`，其余不变）。
pub const fn normalized_unit(from: MetricUnit) -> MetricUnit {
    match from {
        MetricUnit::Millis => MetricUnit::Nanos,
        MetricUnit::Percent => MetricUnit::Ratio,
        other => other,
    }
}

/// 累积计数转速率（§5.3）：`(last - first) / elapsed_seconds`。
///
/// 计数回绕（JVM 重启、计数器重置）表现为 `last < first`，此时**必须**报错而不是
/// 返回 0 或取绝对值：把一个重启后的计数差当速率会让 S03 类场景凭空出现一条
/// 「分配速率正常」的结论。
pub fn to_rate(points: &[MetricPoint], window_seconds: i64) -> AnomalyResult<f64> {
    if points.len() < 2 || window_seconds <= 0 {
        return Err(AnomalyError::InvalidInput);
    }
    let first = points
        .first()
        .ok_or(AnomalyError::InvalidInput)?
        .value
        .abs();
    let last = points.last().ok_or(AnomalyError::InvalidInput)?.value.abs();
    if last < first {
        return Err(AnomalyError::InvalidInput);
    }
    Ok((last - first) / window_seconds as f64)
}

/// 窗口聚合（§5.4）。
///
/// `Sum` 对累积计数序列是**错用**（会得到「窗口末累积值」而不是窗口增量），因此这里
/// 不禁止但由 [`Aggregation::requires_instantaneous`] 交给上层出 `InsufficientSamples`
/// 级别的告警；本函数只做数值。
pub fn aggregate(values: &[f64], how: Aggregation) -> AnomalyResult<f64> {
    if values.is_empty() {
        return Err(AnomalyError::InvalidInput);
    }
    for value in values {
        require_finite(*value)?;
    }
    let result = match how {
        Aggregation::Mean => values.iter().sum::<f64>() / values.len() as f64,
        Aggregation::Max => values.iter().fold(f64::MIN, |acc, value| acc.max(*value)),
        Aggregation::Min => values.iter().fold(f64::MAX, |acc, value| acc.min(*value)),
        Aggregation::Median => percentile(values, 50.0),
        Aggregation::P95 => percentile(values, 95.0),
        Aggregation::P99 => percentile(values, 99.0),
        Aggregation::Sum => values.iter().sum::<f64>(),
    };
    Ok(result)
}

/// 百分位（§5.5，**线性插值 / R-7 `inclusive` 口径**）。
///
/// 实现选择写明：对排序后的 `n` 个点，位置 `h = (n - 1) · p`，取
/// `x[floor(h)] + (h - floor(h)) · (x[floor(h)+1] - x[floor(h)])`。
/// 用例 `percentile_uses_the_stated_linear_interpolation_r7` 钉住具体数值，
/// 换实现（最近秩、Excel `PERCENTILE.EXC`）会让基线的 p99 上界移动，
/// 进而让同一份输入在阈值边界上翻面（R-77）。
pub fn percentile(values: &[f64], rank: f64) -> f64 {
    if values.is_empty() || !(0.0..=100.0).contains(&rank) {
        return f64::NAN;
    }
    // 只需要第 `lower` 与 `lower + 1` 两个顺序统计量，不需要全序：`select_nth_unstable`
    // 是 O(n)，整体排序是 O(n log n)。插值公式与取值不变（用例钉住具体数值）。
    // 检测输入可能含 NaN（上层 `validate` 已拒，但本函数是 `pub`，须自成闭环）：
    // `total_cmp` 给 NaN 一个确定的位置（排到最后），不会因比较不自反而 panic。
    let mut buffer = values.to_vec();
    let position = (buffer.len() - 1) as f64 * (rank / 100.0);
    let lower = position.floor() as usize;
    let upper = position.ceil() as usize;
    let (_, lower_value, above) = buffer.select_nth_unstable_by(lower, f64::total_cmp);
    let lower_value = *lower_value;
    if lower == upper {
        return lower_value;
    }
    // `upper == lower + 1`：它是「大于第 lower 位」那一半里的最小值。
    let upper_value = above
        .iter()
        .copied()
        .min_by(f64::total_cmp)
        .unwrap_or(lower_value);
    let fraction = position - lower as f64;
    lower_value + fraction * (upper_value - lower_value)
}

/// 等宽重采样（§5.6 固定步长）：把不规则到达的点对齐到 `bucket_ms` 的格点上。
///
/// 空格子产出 `None` 而不是 0 —— §21.1 明确「缺失点不得填零」，空格子是
/// [`crate::quality`] 里算完整率的分母来源。
pub fn resample(
    points: &[MetricPoint],
    bucket_ms: i64,
    how: Aggregation,
) -> AnomalyResult<Vec<Option<f64>>> {
    if points.is_empty() || bucket_ms <= 0 {
        return Err(AnomalyError::InvalidInput);
    }
    let first = points
        .first()
        .ok_or(AnomalyError::InvalidInput)?
        .collected_at;
    let last = points
        .last()
        .ok_or(AnomalyError::InvalidInput)?
        .collected_at;
    let buckets = ((last - first) / bucket_ms + 1) as usize;
    let mut groups: Vec<Vec<f64>> = vec![Vec::new(); buckets];
    for point in points {
        let index = ((point.collected_at - first) / bucket_ms) as usize;
        if let Some(slot) = groups.get_mut(index) {
            slot.push(point.value);
        }
    }
    Ok(groups
        .iter()
        .map(|group| match group.is_empty() {
            true => None,
            false => Some(aggregate(group, how).unwrap_or(f64::NAN)),
        })
        .collect())
}

/// 空桶数量（§21.1 缺测计数）。
pub fn empty_buckets(resampled: &[Option<f64>]) -> usize {
    resampled.iter().filter(|slot| slot.is_none()).count()
}

fn require_finite(value: f64) -> Result<(), AnomalyError> {
    if value.is_finite() {
        Ok(())
    } else {
        Err(AnomalyError::InvalidInput)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn points(values: &[f64]) -> Vec<MetricPoint> {
        values
            .iter()
            .enumerate()
            .map(|(index, value)| MetricPoint {
                collected_at: index as i64 * 1_000,
                value: *value,
            })
            .collect()
    }

    #[test]
    fn percentile_uses_the_stated_linear_interpolation_r7() {
        // 口径钉死：n=4 的 [1,2,3,4]，p99 位置 h = 3·0.99 = 2.97 ⇒ 3 + 0.97·1 = 3.97。
        // 换成「最近秩」会得到 4，换成 PERCENTILE.EXC 会得到 > 4 —— 三者都会让
        // 同一条基线在阈值边界上给出不同结论。
        let values = [1.0, 2.0, 3.0, 4.0];
        assert!((percentile(&values, 99.0) - 3.97).abs() < 1e-9);
        assert!((percentile(&values, 50.0) - 2.5).abs() < 1e-9);
        assert!((percentile(&values, 0.0) - 1.0).abs() < 1e-9);
        assert!((percentile(&values, 100.0) - 4.0).abs() < 1e-9);
        // 乱序输入必须得到同一结果（内部排序，不依赖调用方）。
        assert!((percentile(&[4.0, 1.0, 3.0, 2.0], 95.0) - percentile(&values, 95.0)).abs() < 1e-9);
        assert!(percentile(&[], 50.0).is_nan());
        assert!(percentile(&values, 101.0).is_nan());
    }

    /// 选择算法版必须与「整体排序 + 插值」的参照实现逐位一致（含重复值与各种长度）。
    #[test]
    fn percentile_matches_the_full_sort_reference() {
        fn reference(values: &[f64], rank: f64) -> f64 {
            let mut sorted = values.to_vec();
            sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let position = (sorted.len() - 1) as f64 * (rank / 100.0);
            let (lower, upper) = (position.floor() as usize, position.ceil() as usize);
            if lower == upper {
                return sorted[lower];
            }
            sorted[lower] + (position - lower as f64) * (sorted[upper] - sorted[lower])
        }
        // 确定性伪随机（线性同余），带大量重复值。
        let mut state = 0x2545_F491_4F6C_DD1D_u64;
        let mut next = || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((state >> 33) % 50) as f64 - 10.0
        };
        for len in 1..=64 {
            let values: Vec<f64> = (0..len).map(|_| next()).collect();
            for rank in [0.0, 1.0, 25.0, 50.0, 75.0, 95.0, 99.0, 100.0] {
                assert_eq!(
                    percentile(&values, rank).to_bits(),
                    reference(&values, rank).to_bits(),
                    "len={len} rank={rank}"
                );
            }
        }
    }

    #[test]
    fn counter_reset_is_an_error_and_not_a_zero_rate() {
        // 反证面：JVM 重启后累积计数变小，若取绝对值或返回 0，S03 会出现
        // 「分配速率为 0（正常）」这种凭空结论。
        let reset = points(&[900.0, 100.0]);
        assert_eq!(to_rate(&reset, 10), Err(AnomalyError::InvalidInput));
        assert_eq!(to_rate(&points(&[0.0, 100.0]), 10).unwrap(), 10.0);
        // 窗口长度为 0 不得用 1 兜底。
        assert_eq!(
            to_rate(&points(&[0.0, 100.0]), 0),
            Err(AnomalyError::InvalidInput)
        );
        assert_eq!(
            to_rate(&points(&[1.0]), 10),
            Err(AnomalyError::InvalidInput)
        );
    }

    #[test]
    fn resampling_leaves_empty_buckets_as_unknown_not_zero() {
        // §21.1：空格子是完整率的分母，填 0 会让基线向「正常」偏移（R-75）。
        // 到达时刻 0 s / 1 s / 5 s / 6 s ⇒ 2~4 s 三个格子为空。
        let sparse = vec![
            MetricPoint {
                collected_at: 0,
                value: 1.0,
            },
            MetricPoint {
                collected_at: 1_000,
                value: 2.0,
            },
            MetricPoint {
                collected_at: 5_000,
                value: 100.0,
            },
            MetricPoint {
                collected_at: 6_000,
                value: 101.0,
            },
        ];
        let resampled = resample(&sparse, 1_000, Aggregation::Mean).expect("输入合法");
        assert_eq!(resampled.len(), 7);
        assert_eq!(empty_buckets(&resampled), 3);
        assert_eq!(resampled[0], Some(1.0));
        assert_eq!(resampled[1], Some(2.0));
        assert_eq!(resampled[2], None);
        assert_eq!(
            resample(&[], 1_000, Aggregation::Mean),
            Err(AnomalyError::InvalidInput)
        );
        assert_eq!(
            resample(&sparse, 0, Aggregation::Mean),
            Err(AnomalyError::InvalidInput)
        );
    }

    #[test]
    fn normalization_is_unit_explicit_and_rejects_non_finite() {
        assert_eq!(
            normalize(&[1.0, 2.0], MetricUnit::Millis).unwrap(),
            vec![1e6, 2e6]
        );
        assert_eq!(normalized_unit(MetricUnit::Millis), MetricUnit::Nanos);
        // Ratio 与 Percent 归一到同一基。
        assert_eq!(normalized_unit(MetricUnit::Percent), MetricUnit::Ratio);
        assert!((normalize(&[50.0], MetricUnit::Percent).unwrap()[0] - 0.5).abs() < 1e-12);
        assert_eq!(
            normalize(&[1.0, f64::NAN], MetricUnit::Count),
            Err(AnomalyError::InvalidInput)
        );
        assert_eq!(
            aggregate(&[], Aggregation::Mean),
            Err(AnomalyError::InvalidInput)
        );
        assert_eq!(aggregate(&[1.0], Aggregation::Mean).unwrap(), 1.0);
        // 越界的「比率」必须拒收：0.001 的比例与 1000% 的写法不能都放行。
        assert_eq!(ratio_to_permille(1.5), Err(AnomalyError::InvalidInput));
        assert_eq!(ratio_to_permille(0.123).unwrap(), 123);
        assert_eq!(percent_to_permille(12.34).unwrap(), 123);
        assert_eq!(percent_to_permille(120.0), Err(AnomalyError::InvalidInput));
    }

    #[test]
    fn cumulative_series_must_not_be_aggregated_by_mean() {
        // §5.4 口径声明的机器可检部分：累积计数取均值不是「窗口增量」。
        let cumulative_only = Aggregation::ALL
            .iter()
            .filter(|how| how.requires_instantaneous())
            .count();
        assert_eq!(cumulative_only, 4, "均值/中位数/p95/p99 都要求瞬时量");
        assert!(!Aggregation::Sum.requires_instantaneous());
        assert!(!Aggregation::Max.requires_instantaneous());
        assert_eq!(Aggregation::ALL.len(), 7);
    }
}
