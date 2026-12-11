//! 异常模型装配与解释（JPA-04-011 §4.3 实体清单、§5.4 输入约束、§20 异常解释）。
//!
//! ## 本模块的定位：把「检测器的原始输出」装配成 domain 对象
//!
//! [`jpa_domain::anomaly::PerformanceAnomaly`] 的字段语义由 domain 单方面决定（P8 入口
//! 文档 **C2**：两 crate 只认 kernel + domain）。本模块提供的是**装配路径**与**装配期
//! 校验**，而不是第二套异常模型 —— 因此这里没有 `struct Anomaly`，只有输入侧
//! [`MetricSeries`]、[`MetricPoint`] 与解释侧 [`AnomalyExplanation`]。
//!
//! ## 三条装配期硬约束
//!
//! 1. **非有限值必须拒收**（§5.4）：[`MetricSeries::validate`] 遇到 `NaN`/`Inf` 返回
//!    [`AnomalyError::InvalidInput`]，**不得**静默丢弃这些点后继续出结论 —— 丢掉一个
//!    `NaN` 就等于宣称「那段区间是好的」（R-75 的假绿形态）。
//! 2. **偏差方向不丢符号**（§4.4）：[`deviation_permille`] 返回**有符号**千分比，越下界
//!    为负、越上界为正、区间内为 0。丢掉符号会让「GC 时间占比过低」这种异常（同样是
//!    事实，但方向相反）与过高混为一谈。
//! 3. **推断必须带依据**（§20.2、lib.rs 护栏 4）：[`AnomalyDraft::build`] 不接受空
//!    `detector`/`rule`，装配不出「只带一个分数」的候选。

use serde::{Deserialize, Serialize};

use jpa_domain::anomaly::{
    AnomalyCandidate, CoverageRatio, DetectionQuality, ExpectedRange, PerformanceAnomaly,
};
use jpa_domain::finding::Evidence;
use jpa_domain::ids::MetricId;
use jpa_domain::quality::{AbsentReason, Presence};
use jpa_domain::relation::EntityRef;
use jpa_domain::temporal::{ComparableState, ObservationWindow};
use jpa_kernel::{Confidence, QualityState, Severity};

use crate::error::{AnomalyError, AnomalyResult};
use crate::DETECTOR_VERSION;

/// 单个观测点（§5.1 时间序列元素）。
///
/// `collected_at` 用 epoch 毫秒而不是 [`jpa_kernel::Timestamp`]：本 crate 的输入来自
/// `jpa-query` 已归一化的序列（归一化是 P1/P2 的职责），这里再造一个带时钟域的时间戳
/// 类型会把 §13 的跨源对齐逻辑复制一份。跨源是否可比由 [`ComparableState`] 在**装配时**
/// 传入，不在点上携带。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MetricPoint {
    /// 采集时刻（epoch 毫秒，已归一化）。
    pub collected_at: i64,
    /// 观测值。
    pub value: f64,
}

/// 单位类别（§5.2 单位标准化：同单位才能同基线）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MetricUnit {
    /// 无量纲比值（0~1 或千分比）。
    Ratio,
    /// 计数（个、次）。
    Count,
    /// 字节。
    Bytes,
    /// 毫秒。
    Millis,
    /// 纳秒。
    Nanos,
    /// 每秒速率（已按 §5.3 由计数换算）。
    PerSecond,
    /// 百分比（0~100，与 `Ratio` 不同基，混用即错）。
    Percent,
}

impl MetricUnit {
    /// §5.2 已定义单位全集。
    pub const ALL: [MetricUnit; 7] = [
        MetricUnit::Ratio,
        MetricUnit::Count,
        MetricUnit::Bytes,
        MetricUnit::Millis,
        MetricUnit::Nanos,
        MetricUnit::PerSecond,
        MetricUnit::Percent,
    ];

    /// 落库字面值（`performance_anomaly` 侧的单位列与报告展示一致）。
    pub const fn label(self) -> &'static str {
        match self {
            MetricUnit::Ratio => "RATIO",
            MetricUnit::Count => "COUNT",
            MetricUnit::Bytes => "BYTES",
            MetricUnit::Millis => "MILLIS",
            MetricUnit::Nanos => "NANOS",
            MetricUnit::PerSecond => "PER_SECOND",
            MetricUnit::Percent => "PERCENT",
        }
    }

    /// 两个单位能否直接同基线（§5.2：单位不同的序列不得进同一条基线）。
    pub const fn same_basis(self, other: MetricUnit) -> bool {
        matches!(
            (self, other),
            (MetricUnit::Ratio, MetricUnit::Ratio)
                | (MetricUnit::Count, MetricUnit::Count)
                | (MetricUnit::Bytes, MetricUnit::Bytes)
                | (MetricUnit::Millis, MetricUnit::Millis)
                | (MetricUnit::Nanos, MetricUnit::Nanos)
                | (MetricUnit::PerSecond, MetricUnit::PerSecond)
                | (MetricUnit::Percent, MetricUnit::Percent)
        )
    }
}

/// 待检测的指标序列（§5 标准化输入）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetricSeries {
    /// 指标身份。
    pub metric: MetricId,
    /// 归属目标（§4.3 异常必须挂在实体上，不能挂在裸指标上）。
    pub target: EntityRef,
    /// 单位。
    pub unit: MetricUnit,
    /// 观测点（按 `collected_at` 升序；乱序在 [`Self::validate`] 里判错）。
    pub points: Vec<MetricPoint>,
    /// 覆盖窗口。
    pub window: ObservationWindow,
    /// 采集完整率（§21.1：分母是「应采点数」，缺失不得当成 0）。
    pub coverage: CoverageRatio,
}

impl MetricSeries {
    /// §4.3/§5 输入字段清单（供追溯矩阵与报告表头对账）。
    pub const FIELD_NAMES: [&'static str; 6] =
        ["metric", "target", "unit", "points", "window", "coverage"];

    /// 校验输入是否满足检测前提。
    ///
    /// 三项都是「不满足就不能出结论」级别，因此返回 `Err` 而不是修正后放行：
    /// 非有限值（§5.4）、空序列（§21.1）、时间乱序（§13 的窗口计算依赖有序点）。
    pub fn validate(&self) -> AnomalyResult<()> {
        if self.points.is_empty() {
            return Err(AnomalyError::InvalidInput);
        }
        if !self.points.iter().all(|point| point.value.is_finite()) {
            return Err(AnomalyError::InvalidInput);
        }
        if self
            .points
            .windows(2)
            .any(|pair| pair[0].collected_at > pair[1].collected_at)
        {
            return Err(AnomalyError::InvalidInput);
        }
        Ok(())
    }

    /// 观测值列表（已假定 [`Self::validate`] 通过）。
    pub fn values(&self) -> Vec<f64> {
        self.points.iter().map(|point| point.value).collect()
    }

    /// 有限值计数 —— 用于把「样本不足」与「样本里有洞」区分开（§21.1）。
    pub fn finite_count(&self) -> usize {
        self.points
            .iter()
            .filter(|point| point.value.is_finite())
            .count()
    }
}

/// 相对预期区间的**有符号**偏差（千分比）。
///
/// 定义（§4.4 偏差幅度）：
/// - 落在 `[low, high]` 内 ⇒ `0`（区间内就是符合预期，不得为了给报告凑数字而造出偏差）；
/// - 越上界 ⇒ `(observed - high) / |high| * 1000`（`high` 为 0 时退化为绝对千分比，
///   避免除零得到 `Inf`）；
/// - 越下界 ⇒ 负号同式，下界为 0 时取 `-1000 * observed`。
///
/// 用千分比而不是浮点倍数是刻意的：`§24.3` 的 `deviation_permille` 是 `INTEGER` 列，
/// 浮点进 SQLite 会引入不可重算的尾数差异（违反 §24.5 第 4 条「结果可重算」）。
pub fn deviation_permille(observed: f64, low: f64, high: f64) -> i64 {
    if observed <= high && observed >= low {
        return 0;
    }
    let (delta, basis) = if observed > high {
        (observed - high, high)
    } else {
        (low - observed, low)
    };
    let permille = if basis.abs() < f64::EPSILON {
        // 基准为 0：比值无定义，退回「以 1 为单位」的千分比并让调用方看见量级。
        (delta * 1000.0) as i64
    } else {
        ((delta / basis.abs()) * 1000.0) as i64
    };
    if observed > high {
        permille
    } else {
        -permille
    }
}

/// 解释一个偏差：预期来源、区间与观测值（§20.1「异常说明必须给出预期值及其来源」）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnomalyExplanation {
    /// 1/5 现象（ WHAT）：一句话说清哪个指标在哪个窗口偏了多少。
    pub what: String,
    /// 2/5 依据（WHY）：预期值来源 + 阈值/统计口径。
    pub why: String,
    /// 3/5 范围（WHERE）：目标与窗口。
    pub scope: String,
    /// 4/5 不确定性（§20.1 第 4 条，必填不得省略）。
    pub uncertainty: String,
    /// 5/5 局限与下一步（§20.1 第 5 条）。
    pub limitation: String,
}

impl AnomalyExplanation {
    /// §20.1 五项字段清单。
    pub const FIELD_NAMES: [&'static str; 5] =
        ["what", "why", "scope", "uncertainty", "limitation"];

    /// 五项是否齐备（§20.1 末句「缺任一项不得进报告」的机器可检形式）。
    pub fn is_complete(&self) -> bool {
        [
            &self.what,
            &self.why,
            &self.scope,
            &self.uncertainty,
            &self.limitation,
        ]
        .iter()
        .all(|field| !field.trim().is_empty())
    }

    /// 从已装配的异常生成解释文本（不新增事实：所有数字都取自异常对象本身）。
    pub fn from_anomaly(anomaly: &PerformanceAnomaly) -> Self {
        let ExpectedRange { low, high, source } = &anomaly.expected;
        let low_text = match low {
            Presence::Measured(value) => value.to_string(),
            Presence::Absent(reason) => format!("UNKNOWN({reason:?})"),
        };
        let high_text = match high {
            Presence::Measured(value) => value.to_string(),
            Presence::Absent(reason) => format!("UNKNOWN({reason:?})"),
        };
        AnomalyExplanation {
            what: format!(
                "{} 在窗口内观测到 {:.3}，预期区间 [{}, {}]，偏差 {}‰",
                anomaly.anomaly_type.label(),
                anomaly.observed,
                low_text,
                high_text,
                anomaly.deviation_permille
            ),
            why: format!(
                "预期值来源 {:?}，检测器版本 {}",
                source, anomaly.detector_version
            ),
            scope: format!(
                "目标 {:?}，窗口 {}~{}",
                anomaly.target.entity_type, anomaly.window.start, anomaly.window.end
            ),
            uncertainty: format!(
                "可比性 {}，基线质量 {:?}，时间对齐 {:?}，模型置信 {:.2}",
                anomaly.comparability.label(),
                anomaly.quality.baseline_quality,
                anomaly.quality.time_alignment,
                anomaly.quality.model_confidence.value()
            ),
            limitation: anomaly.quality.limitation.clone(),
        }
    }
}

/// 候选异常的装配入参（§4.3 + §20.2 的必填集）。
///
/// 之所以要一个 draft 而不是直接构造 [`PerformanceAnomaly`]：`domain` 侧的结构是
/// 全 `pub` 字段的**数据**（domain 硬约束 1 禁判定），而 §4.3/§20.2 的必填校验属于
/// **判定**，必须发生在本 crate。
#[derive(Debug, Clone)]
pub struct AnomalyDraft {
    /// 异常标识（同一次检测运行内唯一）。
    pub id: String,
    /// 检测器名（§20.2 的 basis 第一项）。
    pub detector: String,
    /// 命中的规则标识（§20.2 的 basis 第二项）。
    pub rule: String,
    /// 异常类型。
    pub anomaly: PerformanceAnomaly,
    /// 触发强度（千分比，§12 突发与 §11 变化点用它做同类型内的次级排序）。
    pub strength_permille: u32,
}

impl AnomalyDraft {
    /// 装配成 [`AnomalyCandidate`]。
    ///
    /// 拒绝条件：检测器名或规则名为空（§20.2 无依据的推断不得成为结果）；
    /// `detector_version` 与本 crate 常量不一致（§22.2 版本可追溯 —— 由上层塞进
    /// 一个旧版本号会让同一份输入产出无法归因的结果）。
    pub fn build(self) -> AnomalyResult<AnomalyCandidate> {
        if self.detector.trim().is_empty() || self.rule.trim().is_empty() {
            return Err(AnomalyError::InvalidInput);
        }
        if self.anomaly.detector_version != DETECTOR_VERSION {
            return Err(AnomalyError::UnknownRuleVersion);
        }
        Ok(AnomalyCandidate {
            detector: self.detector,
            rule: self.rule,
            anomaly: self.anomaly,
            strength_permille: self.strength_permille,
            finding_ref: None,
        })
    }
}

/// 组装 domain 侧 [`PerformanceAnomaly`] 的便捷构造器。
///
/// 两个刻意的设计：
/// - **`lifecycle` 由本函数造**（[`jpa_domain::anomaly::AnomalyLifecycle::just_detected`]）：
///   新检出的异常七个时刻只有 `first_detected` 有值，其余一律 `Absent`（§19.3 七时刻）。让
///   调用方自己填时刻是 §24.10 第 6 条「未知不得记成 0」最容易失守的地方。
/// - **预期区间一侧未知 ⇒ 偏差未知**（返回 0 并在 `limitation` 里可见），不得用已知的那
///   侧算出一个看似合法的千分比进报告。
#[allow(clippy::too_many_arguments)]
pub fn assemble(
    id: impl Into<String>,
    anomaly: jpa_domain::anomaly::AnomalyType,
    target: EntityRef,
    metrics: Vec<MetricId>,
    window: ObservationWindow,
    comparability: ComparableState,
    observed: f64,
    expected: ExpectedRange,
    severity: Severity,
    confidence: Confidence,
    evidence: Vec<Evidence>,
    coverage: CoverageRatio,
    sample_count: usize,
    baseline_quality: QualityState,
    time_alignment: QualityState,
    limitation: impl Into<String>,
) -> PerformanceAnomaly {
    let limitation = limitation.into();
    let first_detected = window.start.unix_millis().unwrap_or(0);
    let both_bounds_known = matches!(
        (&expected.low, &expected.high),
        (Presence::Measured(_), Presence::Measured(_))
    );
    PerformanceAnomaly {
        id: id.into(),
        anomaly_type: anomaly,
        target,
        metrics,
        window,
        comparability,
        observed,
        expected: expected.clone(),
        deviation_permille: if both_bounds_known {
            deviation_permille(
                observed,
                *expected.low.value().unwrap_or(&0.0),
                *expected.high.value().unwrap_or(&0.0),
            )
        } else {
            0
        },
        severity,
        confidence,
        evidence,
        lifecycle: jpa_domain::anomaly::AnomalyLifecycle::just_detected(first_detected),
        detector_version: DETECTOR_VERSION.to_string(),
        quality: DetectionQuality {
            input_coverage: coverage,
            sample_count,
            missing_permille: if coverage.is_complete() {
                0
            } else {
                (1_000 - coverage.permille()).clamp(0, 1_000) as u16
            },
            baseline_quality,
            time_alignment,
            model_confidence: confidence,
            limitation: if !both_bounds_known {
                match limitation.trim().is_empty() {
                    true => "预期区间有一侧未观测到，偏差按未知处理".to_string(),
                    false => limitation,
                }
            } else {
                limitation
            },
        },
    }
}

/// 缺测原因的便捷出口（避免每个调用点各写一遍 `AbsentReason` 变体选择）。
pub fn not_observed<T>(reason: AbsentReason) -> Presence<T> {
    Presence::Absent(reason)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::anomaly::ExpectedSource;
    use jpa_domain::relation::EntityType;
    use jpa_domain::temporal::BoundaryType;
    use jpa_kernel::Timestamp;

    fn window() -> ObservationWindow {
        ObservationWindow::new(
            Timestamp::from_unix_millis(1_000),
            Timestamp::from_unix_millis(2_000),
            BoundaryType::ClosedOpen,
        )
    }

    fn series(values: &[f64]) -> MetricSeries {
        MetricSeries {
            metric: MetricId::new(),
            target: EntityRef::new(EntityType::JvmInstance, "jvm-1").expect("非空身份"),
            unit: MetricUnit::Millis,
            points: values
                .iter()
                .enumerate()
                .map(|(index, value)| MetricPoint {
                    collected_at: 1_000 + index as i64 * 10,
                    value: *value,
                })
                .collect(),
            window: window(),
            coverage: CoverageRatio { got: 3, want: 3 },
        }
    }

    fn range(low: Presence<f64>, high: Presence<f64>) -> ExpectedRange {
        ExpectedRange {
            low,
            high,
            source: ExpectedSource::RollingBaseline,
        }
    }

    #[test]
    fn non_finite_and_out_of_order_points_are_rejected_not_dropped() {
        // 反证面：若这里放行，「丢掉一个 NaN」在报告里就表现为「那段区间正常」。
        assert_eq!(
            series(&[1.0, f64::NAN, 2.0]).validate(),
            Err(AnomalyError::InvalidInput)
        );
        assert_eq!(
            series(&[1.0, f64::INFINITY]).validate(),
            Err(AnomalyError::InvalidInput)
        );
        // 时间乱序（不是「数值乱序」）：窗口计算与差分都依赖单调时间。
        let out_of_order = MetricSeries {
            points: vec![
                MetricPoint {
                    collected_at: 3_000,
                    value: 3.0,
                },
                MetricPoint {
                    collected_at: 1_000,
                    value: 1.0,
                },
                MetricPoint {
                    collected_at: 2_000,
                    value: 2.0,
                },
            ],
            ..series(&[1.0])
        };
        assert_eq!(out_of_order.validate(), Err(AnomalyError::InvalidInput));
        assert_eq!(series(&[]).validate(), Err(AnomalyError::InvalidInput));
        assert!(series(&[1.0, 2.0, 3.0]).validate().is_ok());
        // 有限值计数不得溢出 i64 可表示范围（偏差用的是千分比整数）。
        let big = deviation_permille(1.0e9, 0.0, 1.0);
        assert!(big > 0 && big < i64::MAX / 2);
        // finite_count 让上层能把「样本里有洞」与「样本就是少」分开报（§21.1）。
        assert_eq!(series(&[1.0, f64::NAN]).finite_count(), 1);
    }

    #[test]
    fn deviation_keeps_its_sign_and_is_zero_inside_the_range() {
        assert_eq!(deviation_permille(100.0, 10.0, 20.0), 4_000);
        assert_eq!(deviation_permille(5.0, 10.0, 20.0), -500);
        assert_eq!(deviation_permille(15.0, 10.0, 20.0), 0);
        // 基线为 0 是常见情形（「GC 次数期望 0 次」），不得因此得到 NaN/Inf。
        assert!(deviation_permille(3.0, 0.0, 0.0) > 0);
    }

    #[test]
    fn a_candidate_without_a_stated_basis_cannot_be_assembled() {
        // lib.rs 护栏 4：§20.2 观测与推断分离。
        let anomaly = assemble(
            "an-1",
            jpa_domain::anomaly::AnomalyType::Runtime,
            EntityRef::new(EntityType::JvmInstance, "jvm-1").expect("非空身份"),
            Vec::new(),
            window(),
            ComparableState::Direct,
            30.0,
            range(Presence::measured(0.0), Presence::measured(20.0)),
            Severity::High,
            Confidence::ZERO,
            Vec::new(),
            CoverageRatio { got: 12, want: 12 },
            12,
            QualityState::Observed,
            QualityState::Observed,
            "无",
        );
        let draft = AnomalyDraft {
            id: "an-1".into(),
            detector: String::new(),
            rule: "gc-time-ratio".into(),
            anomaly: anomaly.clone(),
            strength_permille: 500,
        };
        assert_eq!(draft.build().err(), Some(AnomalyError::InvalidInput));

        let stale_version = PerformanceAnomaly {
            detector_version: "p7-0.9".into(),
            ..anomaly
        };
        let draft = AnomalyDraft {
            id: "an-1".into(),
            detector: "threshold".into(),
            rule: "gc-time-ratio".into(),
            anomaly: stale_version,
            strength_permille: 500,
        };
        assert_eq!(draft.build().err(), Some(AnomalyError::UnknownRuleVersion));
    }

    #[test]
    fn an_explanation_missing_any_of_the_five_sections_is_not_reportable() {
        // §20.1 末句的机器可检形式。
        let anomaly = assemble(
            "an-2",
            jpa_domain::anomaly::AnomalyType::Latency,
            EntityRef::new(EntityType::Trace, "trace-1").expect("非空身份"),
            Vec::new(),
            window(),
            ComparableState::Indeterminate(jpa_kernel::IndeterminateReason::NoClockMapping),
            1_200.0,
            range(
                Presence::absent(AbsentReason::NotRequested),
                Presence::measured(1_000.0),
            ),
            Severity::Medium,
            Confidence::ZERO,
            Vec::new(),
            CoverageRatio { got: 6, want: 12 },
            6,
            QualityState::Inferred,
            QualityState::Unavailable,
            "",
        );
        let explanation = AnomalyExplanation::from_anomaly(&anomaly);
        // 预期区间一侧未知 ⇒ 偏差未知（不得用已知那侧算出一个看似合法的数），
        // 且 assemble 必须把这件事写进 limitation（不能只留一个 0 让人以为「无偏差」）。
        assert_eq!(anomaly.deviation_permille, 0);
        assert!(
            anomaly.quality.limitation.contains("未观测到"),
            "{:?}",
            anomaly.quality.limitation
        );
        assert!(
            explanation.is_complete(),
            "assemble 补齐了 limitation 后应可报告"
        );
        assert!(explanation.uncertainty.contains("INDETERMINATE"));
        // 而双侧界已知、limitation 留空的情形必须判「不可报告」（§20.1 末句）。
        let silent = assemble(
            "an-3",
            jpa_domain::anomaly::AnomalyType::Latency,
            EntityRef::new(EntityType::Trace, "trace-2").expect("非空身份"),
            Vec::new(),
            window(),
            ComparableState::Direct,
            1_200.0,
            range(Presence::measured(0.0), Presence::measured(1_000.0)),
            Severity::Medium,
            Confidence::ZERO,
            Vec::new(),
            CoverageRatio { got: 6, want: 12 },
            6,
            QualityState::Observed,
            QualityState::Observed,
            "",
        );
        assert!(!AnomalyExplanation::from_anomaly(&silent).is_complete());
        // 双侧界已知时偏差正常算出（1200 对 [0,1000] ⇒ +200‰）。
        assert_eq!(silent.deviation_permille, 200);
    }

    #[test]
    fn units_with_different_basis_cannot_share_a_baseline() {
        assert!(MetricUnit::Millis.same_basis(MetricUnit::Millis));
        assert!(!MetricUnit::Millis.same_basis(MetricUnit::Nanos));
        // Ratio 与 Percent 数值上可能相等，但基不同（0.1 vs 10），必须判不同基。
        assert!(!MetricUnit::Ratio.same_basis(MetricUnit::Percent));
        assert_eq!(MetricUnit::ALL.len(), 7);
    }
}
