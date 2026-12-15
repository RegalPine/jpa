//! 基线引擎（JPA-04-011 §7：基线种类、滚动统计、质量、污染隔离、比较）。
//!
//! ## 本轮交付到哪一步（P8 入口文档 **C8 / D-262**）
//!
//! `JPA-04-011 §30` 把季节性基线与在线增量检测划在 V1.1+，本轮 V1.0 只做**滚动统计**与
//! **历史/参考基线的复用校验**。两者的入口在这里都是**存在但返回 `Unsupported`**，
//! 不是不写 —— 不写会让调用方拿到 `Ok(默认基线)`，那是 R-75 的假绿形态。钉住用例：
//! [`seasonal_baseline`]、[`online_update`]，见 lib.rs 的显式 `Unsupported` 表。
//!
//! ## 基线侧的 domain / crate 分界（P8 Stage 3 收口）
//!
//! domain 侧放**可被查询的登记对象**：[`jpa_domain::anomaly::PerformanceBaseline`]
//! （§24.1 冻结快照）、[`jpa_domain::anomaly::BaselineKind`]（§7.3 种类词汇表，本模块
//! 只再导出）、`ExpectedRange`、`ThresholdPolicy`。落库只能经 `data-access`，而
//! `data-access` 不得依赖 analysis crate（`JPA-09-003 §4.4`），所以凡是要进
//! `performance_baseline` 表的类型都必须在 domain——P7 的 `collection_session` 挂账
//! **D-119** 正是把类型建在了写侧 crate 里。
//!
//! 本模块留的是**过程状态** [`RollingBaseline`]：累加器、窗口容量、被隔离的窗口清单，
//! 它有内部不变量（`count` 与样本环容量一致、方差不得为负），把带不变量的东西放进
//! 只允许「数据 + 构造期不变量」的 domain 会逼出一堆 `pub` mut 后门。
//! 两者的接缝是 [`RollingBaseline::freeze`]：过程状态**冻结**为登记对象才入库，
//! [`RollingBaseline::to_expected_range`] 产出的也仍是 domain 类型——跨层的只有值。
//!
//! ## 统计核自研（P8 入口文档 **O4**）
//!
//! 不引 `ndarray`/`statrs`：均值方差走 Welford（数值稳定、单遍、可增量），
//! 分位走 `crate::normalizer::percentile` 的同一口径（两处口径必须一致，否则
//! §8 阈值带与 §9 统计带会对同一份数据给出不同上界）。

use serde::{Deserialize, Serialize};

use jpa_domain::anomaly::ExpectedRange;
use jpa_domain::quality::{AbsentReason, Presence};
use jpa_kernel::QualityState;

use crate::error::{AnomalyError, AnomalyResult};
use crate::model::MetricUnit;
use crate::normalizer::percentile;

/// 基线种类（JPA-04-011 §7.3 六类）。
///
/// **唯一出处在 `jpa_domain::anomaly::BaselineKind`**，本模块只做再导出：§24.1
/// `performance_baseline.baseline_type` 列由 domain 侧的 [`jpa_domain::anomaly::PerformanceBaseline`]
/// 携带，若本 crate 再定义一份同名枚举，落库标签与运行时标签就是两套事实（**C2** 的
/// 「跨层只走 domain」在本模块的具体形态）。再导出而不是删除，是为了让
/// `crate::baseline::BaselineKind` 这条既有路径不被破坏（调用点遍布检测器与测试）。
pub use jpa_domain::anomaly::BaselineKind;

/// 基线更新方式（§7.6）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum UpdateMode {
    /// 批式：一次检测运行结束后重算（本轮唯一支持）。
    Batch,
    /// 在线增量：随数据流持续更新 —— **V1.1+，本轮 `Unsupported`**。
    Online,
}

impl UpdateMode {
    /// §7.6 两种。
    pub const ALL: [UpdateMode; 2] = [UpdateMode::Batch, UpdateMode::Online];

    /// 本轮是否交付。
    pub const fn is_supported(self) -> bool {
        matches!(self, UpdateMode::Batch)
    }
}

/// 滚动基线（§7.4 的 `Rolling` 实装体）。
///
/// 累加器用 Welford：`mean += delta / n`、`m2 += delta * (x - mean_new)`。
/// 之所以不用「先求和再平方」的两遍法：单次遍历下大数值（分配字节）会溢出精度，
/// 而 S03 场景的 `allocation_bytes_per_second` 量级在 1e8 以上。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RollingBaseline {
    /// 种类标记（历史基线复用同一累加器，只是来源不同）。
    pub kind: BaselineKind,
    /// 基线绑定的单位（§5.2 同基线前提）。
    pub unit: MetricUnit,
    /// 参与统计的样本数（**含被隔离项**，用于审计；见 [`Self::effective_count`]）。
    pub observed_count: usize,
    /// 均值。
    pub mean: f64,
    /// Welford 二阶中心矩累加器。
    pub m2: f64,
    /// 样本下界。
    pub min: Presence<f64>,
    /// 样本上界。
    pub max: Presence<f64>,
    /// 保留用于分位的样本（容量有界，避免无界内存；§28.2 资源预算）。
    ///
    /// **语义写明**：满额后**丢弃后续样本**，即保留的是**最早的 N 个**，不是随机抽样
    /// （蓄水池）也不是滚动环。这样换来确定性（同一输入必得同一基线，§24.5 可重算），
    /// 代价是超长序列的分位只反映序列开头。需要反映近期分布时应分窗口重建基线。
    pub reservoir: Vec<f64>,
    /// 被污染隔离的窗口标识（§7.7：异常窗口不得回流基线）。
    pub isolated_windows: Vec<String>,
    /// 基线质量（§7.5，进 `DetectionQuality::baseline_quality`）。
    pub quality: QualityState,
}

/// 基线侧统一的缺测原因（§21.1：未采到 ≠ 值为 0，必须携带可审计的原因）。
const fn absent_reason() -> AbsentReason {
    AbsentReason::NotRequested
}

impl RollingBaseline {
    /// §7.4 字段清单（对账用）。
    pub const FIELD_NAMES: [&'static str; 9] = [
        "kind",
        "unit",
        "observed_count",
        "mean",
        "m2",
        "min",
        "max",
        "isolated_windows",
        "quality",
    ];

    /// 空基线（首次运行，§7.3「无基线时不得判定」由 [`Self::ensure_usable`] 承载）。
    pub fn new(unit: MetricUnit) -> Self {
        RollingBaseline {
            kind: BaselineKind::Rolling,
            unit,
            observed_count: 0,
            mean: 0.0,
            m2: 0.0,
            min: Presence::Absent(absent_reason()),
            max: Presence::Absent(absent_reason()),
            reservoir: Vec::new(),
            isolated_windows: Vec::new(),
            quality: QualityState::Unknown,
        }
    }

    /// 从一批观测构造（批式，[`UpdateMode::Batch`]）。
    pub fn from_samples(unit: MetricUnit, samples: &[f64], reservoir_capacity: usize) -> Self {
        let mut baseline = RollingBaseline::new(unit);
        for sample in samples {
            baseline.push(*sample, reservoir_capacity);
        }
        baseline
    }

    /// 追加一个观测（Welford 单遍更新）。
    pub fn push(&mut self, value: f64, reservoir_capacity: usize) {
        if !value.is_finite() {
            // §5.4：非有限值不进基线，也不得被静默计入 count。
            return;
        }
        self.observed_count += 1;
        let delta = value - self.mean;
        self.mean += delta / self.observed_count as f64;
        self.m2 += delta * (value - self.mean);
        self.min = match self.min {
            Presence::Measured(current) => Presence::Measured(current.min(value)),
            Presence::Absent(_) => Presence::Measured(value),
        };
        self.max = match self.max {
            Presence::Measured(current) => Presence::Measured(current.max(value)),
            Presence::Absent(_) => Presence::Measured(value),
        };
        if self.reservoir.len() < reservoir_capacity.max(1) {
            self.reservoir.push(value);
        }
        self.refresh_quality();
    }

    /// 剔除一个窗口（§7.7 污染隔离）：记名 + 质量降级为 `Inferred`（不再是直接观测）。
    ///
    /// 刻意不重算累加器：Welford 不支持精确回退，假装能回退会让「隔离了 3 个窗口的基线」
    /// 与「从来没这些窗口的基线」得到同一个 mean。隔离后必须重跑一次
    /// [`Self::from_samples`] 才能恢复 `Observed` 质量 —— 这是 §7.7「隔离窗口需人工确认」
    /// 在库层的体现。
    pub fn isolate_window(&mut self, window_id: impl Into<String>) {
        let window_id = window_id.into();
        if !self.isolated_windows.contains(&window_id) {
            self.isolated_windows.push(window_id);
        }
        if self.quality == QualityState::Observed || self.quality == QualityState::Verified {
            self.quality = QualityState::Inferred;
        }
    }

    /// 是否已隔离过任何窗口（进报告的「基线可能不干净」提示）。
    pub fn is_polluted(&self) -> bool {
        !self.isolated_windows.is_empty()
    }

    /// 有效样本数（扣除被隔离窗口后未知，因此等于观测数；见 [`Self::is_polluted`]）。
    pub const fn effective_count(&self) -> usize {
        self.observed_count
    }

    /// 总体标准差（样本数 < 2 时无定义，返回 `None` 而不是 0）。
    pub fn stddev(&self) -> Option<f64> {
        if self.observed_count < 2 || self.m2 < 0.0 {
            return None;
        }
        Some((self.m2 / (self.observed_count - 1) as f64).sqrt())
    }

    /// 稳健标准差估计：`1.4826 · MAD`（§9.2）。
    ///
    /// 用 MAD 而不是只报 `stddev`：基线里只要混进一次故障窗口，`stddev` 就会被自身
    /// 抬高从而「解释掉」下一次异常（漏报的直接成因，R-75 的对偶）。
    pub fn robust_stddev(&self) -> Option<f64> {
        if self.reservoir.len() < 3 {
            return None;
        }
        let median = percentile(&self.reservoir, 50.0);
        let deviations: Vec<f64> = self
            .reservoir
            .iter()
            .map(|value| (value - median).abs())
            .collect();
        Some(1.4826 * percentile(&deviations, 50.0))
    }

    /// 中位数（分位口径与 §5.5 一致）。
    pub fn median(&self) -> Option<f64> {
        match self.reservoir.len() {
            0 => None,
            _ => Some(percentile(&self.reservoir, 50.0)),
        }
    }

    /// 标准分（§9.1）。无定义时返回 `None`，由调用方出 `BaselineUnreliable`。
    pub fn zscore(&self, value: f64) -> Option<f64> {
        self.stddev()
            .filter(|sigma| *sigma > f64::EPSILON)
            .map(|sigma| (value - self.mean) / sigma)
    }

    /// 期望带（§7.4 第 3 条：上下界必须同时给出产生口径）。
    ///
    /// 带形为 `[median - k·robust_stddev, p95]`：下界用稳健尺度，上界用观测分位 ——
    /// 与 §9.3 一致，避免阈值带与统计带对同一数据给出不同上界。
    pub fn to_expected_range(&self, k: f64) -> AnomalyResult<ExpectedRange> {
        self.ensure_usable()?;
        let lower = match (self.median(), self.robust_stddev()) {
            (Some(median), Some(sigma)) => Presence::Measured(median - k * sigma),
            _ => Presence::Absent(absent_reason()),
        };
        Ok(ExpectedRange {
            low: lower,
            high: match self.reservoir.len() {
                0 => Presence::Absent(absent_reason()),
                _ => Presence::Measured(percentile(&self.reservoir, 95.0)),
            },
            source: self.kind.expected_source(),
        })
    }

    /// 将过程状态**冻结为登记对象**（§24.1 `performance_baseline` 的行，Stage 3 入库入口）。
    ///
    /// 为何需要一个显式 `freeze` 而不是「直接存 `RollingBaseline`」：
    /// 1. `m2` / `reservoir` 是累加器内部量，写进 `metadata_json` 就等于把
    ///    「一个基线」绑到「一段内存布局」上，将来换统计核就得改库；
    /// 2. 五个统计量列（median/mean/mad/p95/p99）只在冻结点一次性算定，于是
    ///    「查到的值」与「当时参与判定的值」严格相等（§24.5「检测结果必须可重算」）；
    /// 3. 未达样本下界时本函数**仍产出行**（带 `Presence::Absent`）而不报错——
    ///    基线版本历史需要「那一次就是不够样本」这个事实本身（§7.3）。
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn freeze(
        &self,
        id: impl Into<String>,
        metric_id: jpa_domain::ids::MetricId,
        target: jpa_domain::relation::EntityRef,
        workload_class: jpa_domain::fingerprint::WorkloadClass,
        environment_fingerprint: impl Into<String>,
        workload_fingerprint: impl Into<String>,
        version: u32,
        window: jpa_domain::temporal::ObservationWindow,
    ) -> jpa_domain::anomaly::PerformanceBaseline {
        let quantile = |rank: f64| match self.reservoir.len() {
            0 => Presence::Absent(absent_reason()),
            _ => Presence::Measured(percentile(&self.reservoir, rank)),
        };
        jpa_domain::anomaly::PerformanceBaseline {
            id: id.into(),
            metric_id,
            target,
            kind: self.kind,
            workload_class,
            environment_fingerprint: environment_fingerprint.into(),
            workload_fingerprint: workload_fingerprint.into(),
            version,
            sample_count: self.effective_count(),
            median: self
                .median()
                .map_or(Presence::Absent(absent_reason()), Presence::Measured),
            // 均值在零样本时是累加器初值 `0.0`而不是「真的测到 0」，因此也得走 Presence：
            // §21.1「未采到 ≠ 值为 0」在本行同样适用。
            mean: match self.effective_count() {
                0 => Presence::Absent(absent_reason()),
                _ => Presence::Measured(self.mean),
            },
            mad: self
                .robust_stddev()
                .map_or(Presence::Absent(absent_reason()), Presence::Measured),
            p95: quantile(95.0),
            p99: quantile(99.0),
            quality: self.quality,
            isolated_windows: self.isolated_windows.clone(),
            recipe: jpa_domain::anomaly::PerformanceBaseline::RECIPE.to_string(),
            window,
        }
    }

    /// 基线是否可用于判定（§7.3 无基线 / §7.5 质量不可靠 / §7.7 已隔离但未重算）。
    pub fn ensure_usable(&self) -> AnomalyResult<()> {
        if self.observed_count == 0 {
            return Err(AnomalyError::NoBaseline);
        }
        if matches!(
            self.quality,
            QualityState::Unknown | QualityState::Unavailable | QualityState::Conflicted
        ) {
            return Err(AnomalyError::BaselineUnreliable);
        }
        Ok(())
    }

    /// 复用校验（§7.5 三条前提：同单位、同目标种类、无指纹冲突）。
    ///
    /// `workload_conflicts` 由 [`jpa_domain::fingerprint::WorkloadFingerprint::baseline_isolation_conflicts`]
    /// 提供 —— 本模块**不**自己解释七条隔离条件，避免隔离规则出现第二份实现。
    pub fn may_be_used_for(
        &self,
        unit: MetricUnit,
        workload_conflicts: &[&str],
    ) -> AnomalyResult<()> {
        self.ensure_usable()?;
        if !self.unit.same_basis(unit) {
            return Err(AnomalyError::NotComparable);
        }
        if !workload_conflicts.is_empty() {
            return Err(AnomalyError::NotComparable);
        }
        Ok(())
    }

    fn refresh_quality(&mut self) {
        self.quality = match self.observed_count {
            0 => QualityState::Unknown,
            1..=4 => QualityState::Inferred,
            _ => QualityState::Observed,
        };
    }
}

/// 季节性基线入口（§7.4 `SEASONAL`）—— **本轮显式 `Unsupported`**。
///
/// 保留函数而不是删掉种类，是为了让上层「想建季节性基线」这件事能编译并且必然失败：
/// 若根本没有这个入口，调用方会用 `Rolling` 凑，季节项就被静默当成噪声（漏报）。
pub fn seasonal_baseline(_unit: MetricUnit, _period: usize) -> AnomalyResult<RollingBaseline> {
    Err(AnomalyError::Unsupported(
        "seasonal baseline (JPA-04-011 §30 V1.1)",
    ))
}

/// 在线增量更新入口（§7.6 `ONLINE`）—— **本轮显式 `Unsupported`**。
pub fn online_update(
    baseline: &RollingBaseline,
    _stream: &[f64],
) -> AnomalyResult<RollingBaseline> {
    // 先让「基线本身就不干净」这条路也能在这里被发现，而不是等到离线重算才报。
    baseline.ensure_usable()?;
    Err(AnomalyError::Unsupported(
        "online incremental baseline (JPA-04-011 §30 V1.1)",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::anomaly::ExpectedSource;
    use jpa_domain::quality::AbsentReason;

    fn baseline_from(values: &[f64]) -> RollingBaseline {
        RollingBaseline::from_samples(MetricUnit::Millis, values, 1_000)
    }

    #[test]
    fn welford_matches_the_two_pass_variance_and_never_goes_negative() {
        // 数值核必须可信：均值/方差与两遍法一致（§9.1 的 z-score 全依赖它）。
        let values = [10.0, 12.0, 23.0, 23.0, 16.0, 23.0, 21.0, 16.0];
        let baseline = baseline_from(&values);
        let mean = values.iter().sum::<f64>() / values.len() as f64;
        let variance =
            values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (values.len() - 1) as f64;
        assert!((baseline.mean - mean).abs() < 1e-12);
        // 容差取 1e-12：Welford 与两遍法在 f64 尾数上必然有差异，1e-9 会把真实的
        // 浮点次序差判成算法错误（反过来，容差再大就掩盖了 m2 记账错误）。
        assert!((baseline.stddev().unwrap() - variance.sqrt()).abs() < 1e-12);
        assert!(baseline.m2 >= 0.0);
        assert_eq!(baseline.min, Presence::Measured(10.0));
        assert_eq!(baseline.max, Presence::Measured(23.0));
        // 浮点：z-score 只能用相对容差比对（精确相等会把合法的尾数差判成算法错误）。
        let expected_z = (30.0 - mean) / variance.sqrt();
        assert!((baseline.zscore(30.0).unwrap() - expected_z).abs() < 1e-12);
    }

    #[test]
    fn a_single_sample_baseline_has_no_dispersion_and_is_not_usable_as_confidence() {
        let baseline = baseline_from(&[5.0]);
        assert_eq!(baseline.observed_count, 1);
        assert!(baseline.stddev().is_none(), "单样本无方差，不得给 0");
        assert!(baseline.robust_stddev().is_none());
        // 1~4 个样本的基线质量是 Inferred，够用来算数但不够支撑对外结论。
        assert_eq!(baseline.quality, QualityState::Inferred);
        assert!(baseline.ensure_usable().is_ok());
    }

    #[test]
    fn non_finite_samples_are_not_counted_into_the_baseline() {
        let mut baseline = RollingBaseline::new(MetricUnit::Count);
        baseline.push(f64::NAN, 8);
        baseline.push(f64::INFINITY, 8);
        assert_eq!(baseline.observed_count, 0);
        assert_eq!(baseline.ensure_usable(), Err(AnomalyError::NoBaseline));
        baseline.push(1.0, 8);
        assert_eq!(baseline.observed_count, 1);
    }

    #[test]
    fn isolating_a_window_degrades_quality_and_is_visible() {
        // §7.7：故障窗口的数据一旦回流基线，下次同类故障会被自己的基线「解释掉」。
        let mut baseline = baseline_from(&[1.0, 1.1, 0.9, 1.0, 50.0]);
        assert_eq!(baseline.quality, QualityState::Observed);
        baseline.isolate_window("w-fault-1");
        assert!(baseline.is_polluted());
        assert_eq!(baseline.quality, QualityState::Inferred);
        // 名单不得出现重复记录（同一名隔离两次仍是「一处污染」）。
        baseline.isolate_window("w-fault-1");
        assert_eq!(baseline.isolated_windows.len(), 1);
        // 隔离不影响已算出的 mean —— 这是文档里写明的限制，用例钉住防「悄悄重算」。
        assert!((baseline.mean - 10.8).abs() < 1e-9);
    }

    #[test]
    fn baseline_cannot_cross_unit_or_workload_boundaries() {
        let baseline = baseline_from(&[1.0, 2.0, 3.0, 4.0, 5.0]);
        assert!(baseline.may_be_used_for(MetricUnit::Millis, &[]).is_ok());
        // 单位不同基 ⇒ 不可比（把 p99 毫秒基线套到纳秒序列上会低估三个数量级）。
        assert_eq!(
            baseline.may_be_used_for(MetricUnit::Nanos, &[]),
            Err(AnomalyError::NotComparable)
        );
        // 负载指纹隔离条件冲突 ⇒ 不可复用（§6.5 七条）。
        assert_eq!(
            baseline.may_be_used_for(MetricUnit::Millis, &["container_cpu_quota"]),
            Err(AnomalyError::NotComparable)
        );
        assert_eq!(
            baseline.may_be_used_for(MetricUnit::Millis, &["request_type", "workload_phase"]),
            Err(AnomalyError::NotComparable)
        );
    }

    #[test]
    fn seasonal_and_multivariate_models_are_explicitly_unsupported() {
        // lib.rs 显式 Unsupported 表的用例本体（PD-90：无对应用例的条目不得写进文档）。
        let seasonal = seasonal_baseline(MetricUnit::Millis, 144);
        assert_eq!(
            seasonal.err().map(|e| e.code()),
            Some("UNSUPPORTED"),
            "季节性基线必须显式失败而不是返回一个滚动基线"
        );
        assert!(!BaselineKind::Seasonal.is_supported());
        assert!(
            BaselineKind::ALL
                .iter()
                .filter(|k| k.is_supported())
                .count()
                == 5
        );
        assert!(!UpdateMode::Online.is_supported());
        let healthy = baseline_from(&[1.0, 2.0, 3.0, 4.0]);
        assert_eq!(
            online_update(&healthy, &[5.0]).err().map(|e| e.code()),
            Some("UNSUPPORTED")
        );
        // 映射出口不得留下第二套语义：六种基线里只有 Seasonal 落到统计分位带。
        assert_eq!(
            BaselineKind::Seasonal.expected_source(),
            ExpectedSource::StatisticalQuantile
        );
        assert_eq!(
            BaselineKind::Golden.expected_source(),
            ExpectedSource::GoldenBaseline
        );
    }

    #[test]
    fn expected_range_reports_its_own_source_and_survives_an_empty_reservoir() {
        let baseline = baseline_from(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
        let range = baseline.to_expected_range(3.0).expect("基线可用");
        assert_eq!(range.source, ExpectedSource::RollingBaseline);
        assert!(range.low.is_measured());
        assert!(range.high.is_measured());
        // 样本不足以估计稳健尺度时下界必须未知，不得给 0。
        let mut thin = RollingBaseline::new(MetricUnit::Count);
        thin.push(1.0, 1);
        let range = thin.to_expected_range(3.0).expect("已 ensure");
        assert!(range.low.is_absent());
        assert_eq!(range.low.reason(), Some(AbsentReason::NotRequested));
    }
}
