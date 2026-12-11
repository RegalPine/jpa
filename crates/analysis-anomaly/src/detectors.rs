//! 检测器族（JPA-04-011 §8 静态阈值、§9 统计、§10 趋势、§11 变化点、§12 突发、§13 多指标关联）。
//!
//! ## 六类一个模块的依据（P8 入口文档 **D-267**）
//!
//! §25.1 给的是六个目录组、十四个文件。合成一个模块是因为它们共享同一份输出类型
//! [`Detection`]，而六个模块会需要六份同构的 `pub use` 边界与六份重复的文档头。
//! 模块内按节号分节，函数名带节号后缀可 grep。
//!
//! ## 输出为什么是 [`Detection`] 而不是 `PerformanceAnomaly`
//!
//! §4.3 的异常对象需要目标、窗口、可比性、质量四类上下文，而单个检测器只知道自己那段
//! 序列。让检测器直接造异常会逼它去猜窗口与可比性（`comparability` 被默认成 `Direct`
//! 就是 R-80 的入口）。因此检测器只产出「哪个规则、多强、预期带」，装配由
//! [`crate::pipeline`] 完成，那里才持有可比性。
//!
//! ## 每个检测器都必须先过充分性门（§9.3、§21.1）
//!
//! 见 [`Detection`] 的构造点：所有入口都以 `min_samples` 为首个校验，返回
//! `Err(InsufficientSamples)` 而不是 `Ok(None)`。

use serde::{Deserialize, Serialize};

use jpa_domain::anomaly::{AnomalyType, ExpectedRange, ExpectedSource};
use jpa_domain::quality::AbsentReason;
use jpa_domain::quality::Presence;
use jpa_kernel::Severity;

use crate::baseline::RollingBaseline;
use crate::error::{AnomalyError, AnomalyResult};
use crate::model::{deviation_permille, MetricSeries};
use crate::normalizer::{aggregate, percentile, Aggregation};
use crate::quality::Sufficiency;

/// 检测器族标识（§22.2 规则版本管理的键）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DetectorFamily {
    /// §8 静态阈值。
    Threshold,
    /// §9 统计（z-score / 稳健分位）。
    Statistical,
    /// §10 趋势。
    Trend,
    /// §11 变化点。
    ChangePoint,
    /// §12 突发。
    Burst,
    /// §13 多指标关联（规则式）。
    Correlation,
}

impl DetectorFamily {
    /// 本轮交付的六族。
    pub const ALL: [DetectorFamily; 6] = [
        DetectorFamily::Threshold,
        DetectorFamily::Statistical,
        DetectorFamily::Trend,
        DetectorFamily::ChangePoint,
        DetectorFamily::Burst,
        DetectorFamily::Correlation,
    ];

    /// 落库字面值（`detection_run.detector`）。
    pub const fn label(self) -> &'static str {
        match self {
            DetectorFamily::Threshold => "THRESHOLD",
            DetectorFamily::Statistical => "STATISTICAL",
            DetectorFamily::Trend => "TREND",
            DetectorFamily::ChangePoint => "CHANGE_POINT",
            DetectorFamily::Burst => "BURST",
            DetectorFamily::Correlation => "CORRELATION",
        }
    }
}

/// 多变量方法（§13.4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MultivariateMethod {
    /// 规则式组合（§13 的 AND/OR/时序共现规则）—— 本轮唯一交付。
    RuleBased,
    /// 统计模型（PCA / 马氏距离）—— **V1.1+，本轮 `Unsupported`**。
    Model,
}

impl MultivariateMethod {
    /// §13.4 两种。
    pub const ALL: [MultivariateMethod; 2] =
        [MultivariateMethod::RuleBased, MultivariateMethod::Model];

    /// 本轮是否交付。
    pub const fn is_supported(self) -> bool {
        matches!(self, MultivariateMethod::RuleBased)
    }
}

/// 单条检测结果（§4.3 的半成品，等待 [`crate::pipeline`] 装配）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Detection {
    /// 产出该结果的检测器族。
    pub family: DetectorFamily,
    /// 命中的规则标识（§20.2 basis 的第二项，进 `anomaly.rule`）。
    pub rule: String,
    /// 异常类型。
    pub anomaly_type: AnomalyType,
    /// 观测值（用于偏差计算与报告展示）。
    pub observed: f64,
    /// 期望带（含来源）。
    pub expected: ExpectedRange,
    /// 偏差千分比（有符号，口径见 [`crate::model::deviation_permille`]）。
    pub deviation_permille: i64,
    /// 触发强度千分比（同类型内的次级排序键，§12）。
    pub strength_permille: u32,
    /// 建议严重度（§17 分级会再按影响面调整，这里只是检测器视角的下界）。
    pub severity_floor: Severity,
    /// 命中的目标窗口起点（§19.3 生命周期时刻的来源）。
    pub detected_at: i64,
}

impl Detection {
    /// §4.3 字段清单（检测侧子集）。
    pub const FIELD_NAMES: [&'static str; 8] = [
        "family",
        "rule",
        "anomaly_type",
        "observed",
        "expected",
        "deviation_permille",
        "strength_permille",
        "severity_floor",
    ];

    /// 构造检测结果并同步算出偏差（避免各调用点各写一遍区间判断）。
    pub fn new(
        family: DetectorFamily,
        rule: impl Into<String>,
        anomaly_type: AnomalyType,
        observed: f64,
        expected: ExpectedRange,
        severity_floor: Severity,
        detected_at: i64,
    ) -> Self {
        // 单侧界（下界型阈值只有 low、上界型只有 high）必须也能算出**带符号**偏差：
        // 用「上下界同值」的退化区间调用，越界方向即符号方向。
        let deviation = match (expected.low.value(), expected.high.value()) {
            (Some(low), Some(high)) => deviation_permille(observed, *low, *high),
            (Some(bound), None) if observed < *bound => {
                deviation_permille(observed, *bound, *bound)
            }
            (None, Some(bound)) if observed > *bound => {
                deviation_permille(observed, *bound, *bound)
            }
            _ => 0,
        };
        let strength = deviation.unsigned_abs().min(u32::MAX as u64) as u32;
        Detection {
            family,
            rule: rule.into(),
            anomaly_type,
            observed,
            expected,
            deviation_permille: deviation,
            strength_permille: strength,
            severity_floor,
            detected_at,
        }
    }

    /// 是否越界（区间内 ⇒ false；用于 §17 的「无异常」早退）。
    pub fn is_breach(&self) -> bool {
        self.deviation_permille != 0
    }
}

/// §8 静态阈值检测：单点越界即检出。
///
/// `upper` 必给（吞吐类用 [`threshold_below`]），`lower` 可为 `Absent` 表示无下界约束。
/// 空序列按 `InsufficientSamples` 处理（§8.4「阈值判定同样要求最小样本」）。
pub fn threshold(
    series: &MetricSeries,
    rule: &str,
    upper: f64,
    lower: Presence<f64>,
    anomaly_type: AnomalyType,
    min_samples: usize,
) -> AnomalyResult<Option<Detection>> {
    series.validate()?;
    Sufficiency::evaluate(series.points.len(), min_samples).ensure()?;
    let observed = aggregate(&series.values(), Aggregation::Max)?;
    let expected = ExpectedRange {
        low: lower,
        high: Presence::Measured(upper),
        source: ExpectedSource::StaticRule,
    };
    Ok(if observed > upper {
        Some(Detection::new(
            DetectorFamily::Threshold,
            rule,
            anomaly_type,
            observed,
            expected,
            Severity::Medium,
            series.points.last().map(|p| p.collected_at).unwrap_or(0),
        ))
    } else {
        None
    })
}

/// §8 下界型阈值（吞吐、命中率类：过低才是异常）。
pub fn threshold_below(
    series: &MetricSeries,
    rule: &str,
    lower: f64,
    anomaly_type: AnomalyType,
    min_samples: usize,
) -> AnomalyResult<Option<Detection>> {
    series.validate()?;
    Sufficiency::evaluate(series.points.len(), min_samples).ensure()?;
    let observed = aggregate(&series.values(), Aggregation::Min)?;
    let expected = ExpectedRange {
        low: Presence::Measured(lower),
        high: Presence::Absent(AbsentReason::NotRequested),
        source: ExpectedSource::StaticRule,
    };
    Ok(if observed < lower {
        Some(Detection::new(
            DetectorFamily::Threshold,
            rule,
            anomaly_type,
            observed,
            expected,
            Severity::Medium,
            series.points.last().map(|p| p.collected_at).unwrap_or(0),
        ))
    } else {
        None
    })
}

/// §9 统计检测：z-score 越界（基线不可用时报错而非静默跳过）。
///
/// `k` 是 sigma 倍数（§9.1 默认 3.0）。用稳健尺度 `1.4826·MAD` 代替 `stddev`：
/// 基线里混进一次故障后，`stddev` 会自我放大从而吞掉下一次异常（漏报的直接机制）。
pub fn statistical(
    baseline: &RollingBaseline,
    observed: f64,
    detected_at: i64,
    rule: &str,
    k: f64,
    min_samples: usize,
) -> AnomalyResult<Option<Detection>> {
    baseline.ensure_usable()?;
    Sufficiency::evaluate(baseline.effective_count(), min_samples).ensure()?;
    let scale = baseline
        .robust_stddev()
        .or_else(|| baseline.stddev())
        .ok_or(AnomalyError::BaselineUnreliable)?;
    let center = baseline.median().unwrap_or(baseline.mean);
    let expected = ExpectedRange {
        low: Presence::Measured(center - k * scale),
        high: Presence::Measured(center + k * scale),
        source: ExpectedSource::StatisticalQuantile,
    };
    let deviation = deviation_permille(observed, center - k * scale, center + k * scale);
    Ok(if deviation != 0 {
        let zscore = ((observed - center) / scale).abs();
        Some(Detection {
            severity_floor: if zscore >= 2.0 * k {
                Severity::High
            } else {
                Severity::Medium
            },
            strength_permille: ((zscore / k) * 1_000.0) as u32,
            ..Detection::new(
                DetectorFamily::Statistical,
                rule,
                AnomalyType::Metric,
                observed,
                expected,
                Severity::Medium,
                detected_at,
            )
        })
    } else {
        None
    })
}

/// §10 趋势检测：最小二乘斜率（千分比/秒）越界。
///
/// 返回值带斜率本身，供报告写「每小时上升 X%」而不是只写「趋势异常」。
/// `points < 3` 时斜率无意义 ⇒ `InsufficientSamples`。
pub fn trend(
    series: &MetricSeries,
    rule: &str,
    slope_permille_per_second_bound: f64,
    min_samples: usize,
) -> AnomalyResult<Option<Detection>> {
    series.validate()?;
    Sufficiency::evaluate(series.points.len(), min_samples.max(3)).ensure()?;
    let slope = least_squares_slope(&series.points)?;
    let base = series
        .points
        .first()
        .map(|point| point.value)
        .unwrap_or(0.0);
    // 斜率归一到「相对基线的千分比每秒」，绝对斜率在不同量级的指标间不可比。
    let normalized = if base.abs() > f64::EPSILON {
        slope / base.abs() * 1_000.0
    } else {
        slope * 1_000.0
    };
    let expected = ExpectedRange {
        low: Presence::Measured(-slope_permille_per_second_bound),
        high: Presence::Measured(slope_permille_per_second_bound),
        source: ExpectedSource::StatisticalQuantile,
    };
    Ok(if normalized.abs() > slope_permille_per_second_bound {
        Some(Detection {
            anomaly_type: AnomalyType::Trend,
            observed: normalized,
            severity_floor: Severity::Low,
            strength_permille: ((normalized.abs() / slope_permille_per_second_bound) * 1_000.0)
                as u32,
            ..Detection::new(
                DetectorFamily::Trend,
                rule,
                AnomalyType::Trend,
                normalized,
                expected,
                Severity::Low,
                series.points.last().map(|p| p.collected_at).unwrap_or(0),
            )
        })
    } else {
        None
    })
}

/// 最小二乘斜率（单位：值/秒）。自研而非引 crate（**O4**）：一元线性回归只需一次求和。
pub fn least_squares_slope(points: &[crate::model::MetricPoint]) -> AnomalyResult<f64> {
    if points.len() < 2 {
        return Err(AnomalyError::InvalidInput);
    }
    let n = points.len() as f64;
    let t0 = points.first().map(|p| p.collected_at).unwrap_or(0) as f64;
    let mean_x = points
        .iter()
        .map(|p| (p.collected_at as f64 - t0) / 1_000.0)
        .sum::<f64>()
        / n;
    let mean_y = points.iter().map(|p| p.value).sum::<f64>() / n;
    let sxx: f64 = points
        .iter()
        .map(|p| {
            let x = (p.collected_at as f64 - t0) / 1_000.0 - mean_x;
            x * x
        })
        .sum();
    if sxx.abs() < f64::EPSILON {
        // 所有点同一时刻：斜率无定义，不得返回 0 冒充「平稳」。
        return Err(AnomalyError::InvalidInput);
    }
    let sxy: f64 = points
        .iter()
        .map(|p| {
            let x = (p.collected_at as f64 - t0) / 1_000.0 - mean_x;
            x * (p.value - mean_y)
        })
        .sum();
    Ok(sxy / sxx)
}

/// §11 变化点检测（CUSUM，返回首个越限下标）。
///
/// 刻意不用现成的贝叶斯/PELT 类实现（§11.5 的贝叶斯模型在 §30 属 V1.1+）：CUSUM 单遍、
/// 可解释（累计偏离超阈值），且参数量只有一个 `threshold_sigma`，符合 R-77「阈值先定后测」。
pub fn change_point(
    series: &MetricSeries,
    rule: &str,
    threshold_sigma: f64,
    min_samples: usize,
) -> AnomalyResult<Option<Detection>> {
    series.validate()?;
    Sufficiency::evaluate(series.points.len(), min_samples.max(4)).ensure()?;
    let values = series.values();
    // 参考段取**前 1/4（至少 2 点）**，尺度取该段的稳健 MAD。
    //
    // 为什么不能用整体均值：阶跃会把整体均值拉到两段中间，`σ` 同时被抬高到接近半个
    // 跳变幅度 —— 真机复算 S03 时第一版就是这么把一个明显的前后差异判成「无变化点」。
    // 变化点检测的语义是「相对初始状态发生持续偏移」，参考必须来自初始段。
    let reference_length = (values.len() / 4).clamp(2, values.len().min(4));
    let reference_window = &values[..reference_length];
    let reference = percentile(reference_window, 50.0);
    let deviations: Vec<f64> = reference_window
        .iter()
        .map(|value| (value - reference).abs())
        .collect();
    let sigma = 1.4826 * percentile(&deviations, 50.0);
    if sigma < f64::EPSILON {
        // 初始段本身就是常量：任何偏离都是无穷大倍数，明确报「基线不可靠」
        // 而不是给一个「无变化点」（§21.1）。
        return Err(AnomalyError::BaselineUnreliable);
    }
    // 双侧 Page CUSUM：`S± = max(0, S± ± (x - reference) - allowance)`。
    // 允许量取 `0.5σ` 是 CUSUM 的标准做法（把正常抖动扣掉再累计），不是可调阈值；
    // 单侧累加会被阶跃前的低段先触发（那是假变化点），双侧减允许量后只有
    // 持续同向的偏移才能累积过限。
    let allowance = 0.5 * sigma;
    let mut positive = 0.0;
    let mut negative = 0.0;
    let mut statistic_at_hit = 0.0;
    let mut index = None;
    for (position, value) in values.iter().enumerate() {
        positive = (positive + (value - reference) - allowance).max(0.0);
        negative = (negative - (value - reference) - allowance).max(0.0);
        let statistic = positive.max(negative) / sigma;
        if statistic > threshold_sigma {
            statistic_at_hit = statistic;
            index = Some(position);
            break;
        }
    }
    Ok(index.map(|position| {
        let observed = values[position];
        let expected = ExpectedRange {
            low: Presence::Measured(reference - threshold_sigma * sigma),
            high: Presence::Measured(reference + threshold_sigma * sigma),
            source: ExpectedSource::StatisticalQuantile,
        };
        Detection {
            anomaly_type: AnomalyType::ChangePoint,
            strength_permille: ((statistic_at_hit / threshold_sigma) * 1_000.0) as u32,
            ..Detection::new(
                DetectorFamily::ChangePoint,
                rule,
                AnomalyType::ChangePoint,
                observed,
                expected,
                Severity::Medium,
                series
                    .points
                    .get(position)
                    .map(|point| point.collected_at)
                    .unwrap_or(0),
            )
        }
    }))
}

/// §12 突发检测：单位时间事件数越上界。
///
/// 输入是**已分桶的计数**（[`crate::normalizer::resample`] 的输出经 `flatten` 后计数），
/// 空格子不计入分子但计入分母 —— 否则「采集变稀」会被读成「突发结束」。
pub fn burst(
    buckets: &[Option<f64>],
    rule: &str,
    upper: f64,
    anomaly_type: AnomalyType,
) -> AnomalyResult<Option<Detection>> {
    if buckets.is_empty() || upper <= 0.0 {
        return Err(AnomalyError::InvalidInput);
    }
    let peak = buckets
        .iter()
        .filter_map(|bucket| *bucket)
        .fold(0.0f64, |acc, value| acc.max(value));
    let expected = ExpectedRange {
        low: Presence::Measured(0.0),
        high: Presence::Measured(upper),
        source: ExpectedSource::StaticRule,
    };
    Ok(if peak > upper {
        Some(Detection {
            anomaly_type,
            ..Detection::new(
                DetectorFamily::Burst,
                rule,
                anomaly_type,
                peak,
                expected,
                Severity::High,
                0,
            )
        })
    } else {
        None
    })
}

/// §13 多指标关联（**规则式**，本轮唯一交付形态）。
///
/// 语义：两条已检出的异常若落在同一窗口且规则要求同向，则合并成一条关联异常并提升强度；
/// 不满足则原样返回两条。这里**不做**任何统计耦合度量（皮尔逊/互信息属 §13.4 模型法，
/// 见 [`MultivariateMethod::Model`] → `Unsupported`）。
pub fn correlate(
    left: &Detection,
    right: &Detection,
    co_window_tolerance_ms: i64,
    rule: &str,
) -> AnomalyResult<Option<Detection>> {
    if !MultivariateMethod::RuleBased.is_supported() {
        return Err(AnomalyError::Unsupported("correlation"));
    }
    let close = (left.detected_at - right.detected_at).abs() <= co_window_tolerance_ms;
    if !close {
        return Ok(None);
    }
    let same_direction = (left.deviation_permille >= 0) == (right.deviation_permille >= 0);
    if !same_direction {
        // 反向共现不构成关联证据（GC 时间上升 + 分配速率下降是两件事，硬合并会造出假机制链）。
        return Ok(None);
    }
    let stronger = if left.strength_permille >= right.strength_permille {
        left
    } else {
        right
    };
    Ok(Some(Detection {
        family: DetectorFamily::Correlation,
        rule: rule.into(),
        anomaly_type: AnomalyType::Correlation,
        observed: stronger.observed,
        expected: stronger.expected.clone(),
        deviation_permille: stronger.deviation_permille,
        // 共现增强：两路同向取较大强度并加 20%（§13.2「组合证据可提升置信，不得凭空造强度」
        // 的下界形式，系数写死为常量以免被当成可调参）。
        strength_permille: (stronger.strength_permille as u64 * 120 / 100).min(u32::MAX as u64)
            as u32,
        severity_floor: stronger.severity_floor,
        detected_at: stronger.detected_at,
    }))
}

/// §13.4 模型法入口 —— **本轮显式 `Unsupported`**（与 lib.rs 表里的钉住用例同名）。
pub fn multivariate_model(_series: &[MetricSeries]) -> AnomalyResult<Vec<Detection>> {
    Err(AnomalyError::Unsupported(
        "multivariate statistical model (JPA-04-011 §13.4, §30 V1.1)",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{MetricPoint, MetricSeries, MetricUnit};
    use crate::normalizer::{empty_buckets, resample};
    use jpa_domain::anomaly::CoverageRatio;
    use jpa_domain::ids::MetricId;
    use jpa_domain::quality::AbsentReason;
    use jpa_domain::relation::{EntityRef, EntityType};
    use jpa_domain::temporal::{BoundaryType, ObservationWindow};
    use jpa_kernel::Timestamp;

    fn unit() -> MetricUnit {
        MetricUnit::Millis
    }

    fn series(values: &[f64]) -> MetricSeries {
        MetricSeries {
            metric: MetricId::new(),
            target: EntityRef::new(EntityType::JvmInstance, "jvm-1").expect("身份非空"),
            unit: unit(),
            points: values
                .iter()
                .enumerate()
                .map(|(index, value)| MetricPoint {
                    collected_at: 1_000 + index as i64 * 1_000,
                    value: *value,
                })
                .collect(),
            window: ObservationWindow::new(
                Timestamp::from_unix_millis(1_000),
                Timestamp::from_unix_millis(2_000 + values.len() as i64 * 1_000),
                BoundaryType::ClosedOpen,
            ),
            coverage: CoverageRatio {
                got: values.len(),
                want: values.len(),
            },
        }
    }

    // 测试夹具里的单位占位（避免为测试再引一次 model 的全路径）。

    fn baseline(values: &[f64]) -> RollingBaseline {
        RollingBaseline::from_samples(MetricUnit::Millis, values, 1_000)
    }

    #[test]
    fn every_detector_refuses_an_insufficient_window_instead_of_saying_all_clear() {
        let thin = series(&[1.0, 2.0]);
        // §8/§9/§10/§11 全部走同一个充分性门。
        let cases = [
            (
                "threshold",
                threshold(
                    &thin,
                    "r",
                    1e9,
                    Presence::measured(0.0),
                    AnomalyType::Runtime,
                    12,
                ),
            ),
            (
                "threshold_below",
                threshold_below(&thin, "r", 0.0, AnomalyType::Throughput, 12),
            ),
            ("trend", trend(&thin, "r", 10.0, 12)),
            ("change_point", change_point(&thin, "r", 3.0, 12)),
        ];
        for (name, result) in cases {
            assert!(
                matches!(result, Err(AnomalyError::InsufficientSamples { .. })),
                "样本不足必须显式失败（{name}）：{result:?}"
            );
        }
    }

    #[test]
    fn threshold_reports_direction_and_zero_inside_the_band() {
        let hot = series(&[10.0, 30.0, 12.0]);
        let hit = threshold(
            &hot,
            "gc-time-ratio",
            20.0,
            Presence::measured(0.0),
            AnomalyType::Runtime,
            2,
        )
        .expect("输入合法")
        .expect("30 越上界");
        assert_eq!(hit.family, DetectorFamily::Threshold);
        assert!(hit.deviation_permille > 0, "越上界必须是正偏差");
        assert!(hit.is_breach());
        // 区间内不得凑数。
        let calm = threshold(
            &series(&[10.0, 12.0]),
            "r",
            20.0,
            Presence::measured(0.0),
            AnomalyType::Runtime,
            2,
        )
        .expect("输入合法");
        assert!(calm.is_none());
        // 吞吐类过低才是异常（上界型阈值对它是反的）。
        let starved = threshold_below(
            &series(&[5.0, 8.0]),
            "throughput-low",
            10.0,
            AnomalyType::Throughput,
            2,
        )
        .expect("输入合法")
        .expect("5 低于下界");
        assert!(starved.deviation_permille < 0);
    }

    #[test]
    fn robust_scale_does_not_swallow_the_next_fault_after_one_burst_in_the_baseline() {
        // 漏报机制：基线含一次故障时 stddev 被抬高，z-score 就再也打不着同类异常。
        let contaminated = baseline(&[1.0, 1.1, 0.9, 1.0, 1.05, 60.0]);
        let k = 3.0;
        let via_stddev = contaminated.stddev().expect("有方差");
        let via_mad = contaminated.robust_stddev().expect("有稳健尺度");
        assert!(
            via_stddev > via_mad * 3.0,
            "稳健尺度必须显著小于被污染的 stddev"
        );
        let detection = statistical(&contaminated, 3.0, 1_000, "zscore", k, 4)
            .expect("基线可用")
            .expect("60 抬高了 stddev 但没抬高 MAD，3.0 仍在带外");
        assert_eq!(detection.family, DetectorFamily::Statistical);
        assert!(detection.deviation_permille != 0);
    }

    #[test]
    fn trend_slope_is_relative_and_a_flat_series_is_not_a_trend() {
        let rising = series(&[100.0, 110.0, 121.0, 133.0, 146.0]);
        let detection = trend(&rising, "monotonic-heap", 5.0, 4)
            .expect("输入合法")
            .expect("每 9% 每秒量级的上升必然越过 5‰/s");
        assert_eq!(detection.anomaly_type, AnomalyType::Trend);
        assert!(detection.observed > 5.0);
        let flat = series(&[7.0, 7.0, 7.0, 7.0]);
        assert!(trend(&flat, "monotonic-heap", 5.0, 4)
            .expect("输入合法")
            .is_none());
        // 同一时刻堆积：斜率无定义，不得返回 0 当「平稳」。
        let same_instant = MetricSeries {
            points: vec![
                MetricPoint {
                    collected_at: 1_000,
                    value: 1.0,
                },
                MetricPoint {
                    collected_at: 1_000,
                    value: 5.0,
                },
                MetricPoint {
                    collected_at: 1_000,
                    value: 9.0,
                },
            ],
            ..series(&[1.0])
        };
        assert_eq!(
            trend(&same_instant, "r", 5.0, 2).err(),
            Some(AnomalyError::InvalidInput)
        );
    }

    #[test]
    fn change_point_finds_the_step_and_a_constant_series_is_not_evidence() {
        let stepped = series(&[1.0, 1.02, 0.98, 1.01, 9.0, 9.2, 8.8, 9.1]);
        let detection = change_point(&stepped, "cusum", 2.0, 4)
            .expect("输入合法")
            .expect("阶跃必须触发 CUSUM");
        assert_eq!(detection.anomaly_type, AnomalyType::ChangePoint);
        assert!(
            detection.observed > 5.0,
            "命中点必须落在阶跃之后：{}",
            detection.observed
        );
        // 常量序列：sigma=0，任何偏离都是无穷大 ⇒ 明确报「基线不可靠」。
        assert_eq!(
            change_point(&series(&[3.0, 3.0, 3.0, 3.0, 3.0]), "cusum", 2.0, 4),
            Err(AnomalyError::BaselineUnreliable)
        );
    }

    #[test]
    fn burst_ignores_empty_buckets_in_the_numerator_but_keeps_them_as_denominator() {
        // 稀疏到达：1 s / 2 s / 7 s / 8 s ⇒ 中间四个格子是空的（采集缺口 ≠ 突发结束）。
        let sparse = vec![
            MetricPoint {
                collected_at: 1_000,
                value: 1.0,
            },
            MetricPoint {
                collected_at: 2_000,
                value: 2.0,
            },
            MetricPoint {
                collected_at: 7_000,
                value: 40.0,
            },
            MetricPoint {
                collected_at: 8_000,
                value: 41.0,
            },
        ];
        let buckets = resample(&sparse, 1_000, Aggregation::Sum).expect("输入合法");
        assert_eq!(buckets.len(), 8);
        assert_eq!(empty_buckets(&buckets), 4, "空格子必须可见");
        let detection = burst(&buckets, "gc-frequency", 20.0, AnomalyType::Runtime)
            .expect("输入合法")
            .expect("40 > 20");
        assert_eq!(
            detection.severity_floor,
            Severity::High,
            "突发默认高危（§12.3）"
        );
        assert!(burst(&buckets, "gc-frequency", 100.0, AnomalyType::Runtime)
            .expect("合法")
            .is_none());
        // 上界为 0 的配置是无意义配置，不得当成「一切皆突发」。
        assert_eq!(
            burst(&buckets, "gc-frequency", 0.0, AnomalyType::Runtime),
            Err(AnomalyError::InvalidInput)
        );
    }

    #[test]
    fn correlation_requires_co_occurrence_and_same_direction() {
        let left = Detection::new(
            DetectorFamily::Threshold,
            "a",
            AnomalyType::Resource,
            90.0,
            ExpectedRange {
                low: Presence::measured(0.0),
                high: Presence::measured(50.0),
                source: ExpectedSource::StaticRule,
            },
            Severity::Medium,
            1_000,
        );
        let right_up = Detection::new(
            DetectorFamily::Threshold,
            "b",
            AnomalyType::Runtime,
            80.0,
            ExpectedRange {
                low: Presence::measured(0.0),
                high: Presence::measured(40.0),
                source: ExpectedSource::StaticRule,
            },
            Severity::Medium,
            1_500,
        );
        let combined = correlate(&left, &right_up, 1_000, "cpu+gc")
            .expect("规则式已交付")
            .expect("同窗口同向应合并");
        assert_eq!(combined.family, DetectorFamily::Correlation);
        assert_eq!(combined.anomaly_type, AnomalyType::Correlation);
        // 强度增强但有界：合并不得把 1000‰ 放大成「无穷」。
        assert!(combined.strength_permille >= left.strength_permille);
        // 时间上不相邻 ⇒ 不合并（§13.3）。
        assert!(correlate(&left, &right_up, 100, "cpu+gc")
            .expect("合法")
            .is_none());
        // 反向共现 ⇒ 不合并（§13.3 的机制链要求同向）。
        let right_down = Detection {
            deviation_permille: -100,
            ..right_up.clone()
        };
        assert!(correlate(&left, &right_down, 1_000, "cpu+gc")
            .expect("合法")
            .is_none());
        // 模型法显式不支持。
        assert_eq!(
            multivariate_model(&[]).err().map(|e| e.code()),
            Some("UNSUPPORTED")
        );
        assert!(!MultivariateMethod::Model.is_supported());
        assert_eq!(MultivariateMethod::ALL.len(), 2);
    }

    #[test]
    fn every_detector_family_is_reportable_and_has_a_rule_name() {
        assert_eq!(DetectorFamily::ALL.len(), 6);
        let codes: Vec<&str> = DetectorFamily::ALL.iter().map(|f| f.label()).collect();
        let mut sorted = codes.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), 6, "检测器族标签重复：{codes:?}");
        assert_eq!(Detection::FIELD_NAMES.len(), 8);
        // 缺测原因不得静默变成 0（§21.1）——下界型阈值的上界必须是 Absent 而非 f64::MAX。
        let below = ExpectedRange {
            low: Presence::measured(1.0),
            high: Presence::absent(AbsentReason::NotRequested),
            source: ExpectedSource::StaticRule,
        };
        assert!(below.high.is_absent());
    }
}
