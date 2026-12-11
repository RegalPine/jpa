//! 输入可靠性与判定许可（JPA-04-011 §21 可靠性要求、§16.2 回归前提、WP-P8-007 硬门）。
//!
//! ## 本模块是「能不能下结论」的唯一出口
//!
//! lib.rs 护栏 1 把 `NOT_COMPARABLE` 定为硬门，而硬门必须有**单一**消费点，否则会出现
//! 「A 检器拦了、B 检器忘了」的漏拦（R-80 的真实形态不是没人写这条规则，而是规则写了
//! 五份、有一份没覆盖到吞吐类）。因此 [`permits_regression`] 与
//! [`permits_latency_verdict`] 是本 crate 里唯一读 [`ComparableState`] 做放行判断的函数，
//! [`crate::pipeline::DetectionPipeline`] 与各域检测器都只能经由它们。
//!
//! ## 与 `domain` 的分工
//!
//! 可比性**类型**在 `domain::temporal::ComparableState`（P2 既有资产，含
//! `IndeterminateReason`），本模块不新建 `Comparability` 枚举 —— 那正是 P8 入口文档
//! **D-261** 记下的第一版实现错误（写了个三变体布尔壳，导致 `NoClockMapping` 与
//! `UncertaintyOverlap` 两种不可比在报告里长得一样，无法给出补采建议）。

use serde::{Deserialize, Serialize};

use jpa_domain::anomaly::CoverageRatio;
use jpa_domain::quality::{AbsentReason, Presence};
use jpa_domain::temporal::ComparableState;
use jpa_kernel::QualityState;

use crate::error::{AnomalyError, AnomalyResult};

/// `JPA-08-005 §17` 说明 3 的零样本口径在库层的承载码（CLI 与报告按此字符串分派）。
pub const NOT_ENOUGH_SAMPLES: &str = "NOT_ENOUGH_SAMPLES";

/// 样本充分性（§21.1、§9.3）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Sufficiency {
    /// 样本达到该检测器下界。
    Enough,
    /// 样本不足：这是「不知道」，**不得**折算成「未检出」。
    TooFew {
        /// 实得样本数。
        got: usize,
        /// 下界。
        required: usize,
    },
    /// 完全没有样本（采集失败或窗口为空）。
    Empty,
}

impl Sufficiency {
    /// 按序列长度与下界判定充分性。
    pub fn evaluate(got: usize, required: usize) -> Self {
        match got {
            0 => Sufficiency::Empty,
            n if n < required => Sufficiency::TooFew { got: n, required },
            _ => Sufficiency::Enough,
        }
    }

    /// 是否足以支撑判定。
    pub const fn is_sufficient(self) -> bool {
        matches!(self, Sufficiency::Enough)
    }

    /// 转成检测错误（`Enough` 时返回 `Ok`）。
    pub fn ensure(self) -> AnomalyResult<()> {
        match self {
            Sufficiency::Enough => Ok(()),
            Sufficiency::TooFew { got, required } => {
                Err(AnomalyError::InsufficientSamples { got, required })
            }
            Sufficiency::Empty => Err(AnomalyError::InsufficientSamples {
                got: 0,
                required: 1,
            }),
        }
    }
}

/// 数据新鲜度（§21.3：过期数据可以出「历史异常」但不得出「当前异常」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Freshness {
    /// 在预算内。
    Current,
    /// 超预算但仍可用于历史比较。
    Stale,
    /// 新鲜度无法确定（末点时间未知）。
    Unknown,
}

impl Freshness {
    /// 按「末点距今毫秒」与预算判定。预算非正一律 `Unknown`（不假设「一定新鲜」）。
    pub fn evaluate(age_ms: Presence<i64>, budget_ms: i64) -> Self {
        if budget_ms <= 0 {
            return Freshness::Unknown;
        }
        match age_ms {
            Presence::Measured(age) if age <= budget_ms => Freshness::Current,
            Presence::Measured(_) => Freshness::Stale,
            Presence::Absent(_) => Freshness::Unknown,
        }
    }

    /// 是否可用于「当前状态」类结论。
    pub const fn supports_current_verdict(self) -> bool {
        matches!(self, Freshness::Current)
    }
}

/// 单次检测的输入可靠性评估（§21.2 的七项在此收敛为可判定的四项 + 说明）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reliability {
    /// 1/4 完整率。
    pub coverage: CoverageRatio,
    /// 2/4 样本充分性。
    pub sufficiency: Sufficiency,
    /// 3/4 新鲜度。
    pub freshness: Freshness,
    /// 4/4 时间对齐质量（复用 kernel 七态，不新建枚举）。
    pub time_alignment: QualityState,
}

impl Reliability {
    /// §21.2 四项字段清单。
    pub const FIELD_NAMES: [&'static str; 4] =
        ["coverage", "sufficiency", "freshness", "time_alignment"];

    /// 是否足以出「异常存在」的判定（不完整只降置信、不必然禁止，但零样本必须禁止）。
    pub fn permits_detection(&self) -> bool {
        self.sufficiency.is_sufficient() && self.coverage.got > 0
    }

    /// 阻止判定的原因清单（空表示可判）。报告必须逐条显示，不得只显示「置信度较低」。
    pub fn blockers(&self) -> Vec<&'static str> {
        let mut blockers = Vec::new();
        if !self.sufficiency.is_sufficient() {
            blockers.push(NOT_ENOUGH_SAMPLES);
        }
        if !self.coverage.is_complete() {
            blockers.push("INCOMPLETE_COVERAGE");
        }
        if !self.freshness.supports_current_verdict() {
            blockers.push("STALE_OR_UNKNOWN_INPUT");
        }
        if matches!(
            self.time_alignment,
            QualityState::Unknown | QualityState::Unavailable | QualityState::Conflicted
        ) {
            blockers.push("TIME_ALIGNMENT_UNRELIABLE");
        }
        blockers
    }
}

/// **硬门 1**：是否允许判定「性能回归」（§16.2、WP-P8-007）。
///
/// 三个条件必须同时成立：两个窗口可比（`Direct`/`Mapped`）、环境/负载指纹无参与字段
/// 冲突、基线质量不是 `UNRELIABLE` 级。任一不成立返回 `Err(NotComparable)`，
/// **不得**降级成「低置信度回归」—— 后者会让一次跨环境比较在报告里看起来像一次
/// 略弱的真结论（R-80 + R-75 的合流点）。
pub fn permits_regression(
    comparability: ComparableState,
    fingerprint_conflicts: &[&str],
    baseline_quality: QualityState,
) -> AnomalyResult<()> {
    if !comparability.is_comparable() {
        return Err(AnomalyError::NotComparable);
    }
    if !fingerprint_conflicts.is_empty() {
        return Err(AnomalyError::NotComparable);
    }
    if matches!(
        baseline_quality,
        QualityState::Unknown | QualityState::Unavailable | QualityState::Conflicted
    ) {
        return Err(AnomalyError::BaselineUnreliable);
    }
    Ok(())
}

/// **硬门 2**：是否允许给出延迟类结论（§15.3、R-80）。
///
/// 延迟是跨源指标（客户端观测 vs 服务端 JFR），时钟映射缺失时先后关系都可能颠倒，
/// 因此这里比 [`permits_regression`] 更严：`Mapped` 也只允许「量级」结论，不允许
/// 「A 导致了 B」的时间先后（该区分由 [`latency_verdict_is_causal`] 表达）。
pub fn permits_latency_verdict(comparability: ComparableState) -> AnomalyResult<()> {
    match comparability {
        ComparableState::Direct | ComparableState::Mapped => Ok(()),
        ComparableState::Indeterminate(_) => Err(AnomalyError::NotComparable),
    }
}

/// 延迟结论是否可写成因果表述（`Mapped` 只可写相关性）。
pub const fn latency_verdict_is_causal(comparability: ComparableState) -> bool {
    matches!(comparability, ComparableState::Direct)
}

/// 把不可比原因翻译成补采建议（§21.4「降级必须给出可执行的下一步」）。
pub fn recovery_advice(reason: jpa_kernel::IndeterminateReason) -> &'static str {
    match reason {
        jpa_kernel::IndeterminateReason::NoClockMapping => {
            "补采两端时钟映射（NTP offset 或 JFR clockStatistics）后重跑"
        }
        jpa_kernel::IndeterminateReason::MappingNotVerified => {
            "映射存在但未验证，需用第二条来源交叉核对偏移量"
        }
        jpa_kernel::IndeterminateReason::UncertaintyOverlap => {
            "缩小不确定区间（提高时间戳精度或改用单调钟）后重跑"
        }
        jpa_kernel::IndeterminateReason::RelativeWithoutAnchor => {
            "缺少共同起点，需补采同一次采集的绝对时间锚点"
        }
        jpa_kernel::IndeterminateReason::NotNormalizable => {
            "存在无法归一化的时间值，检查原始数据的单位与尺度声明"
        }
        jpa_kernel::IndeterminateReason::UnknownScale => {
            "尺度未知，需声明该时间戳是绝对时间还是相对时长"
        }
    }
}

/// 组装 [`Presence::Absent`] 的短路径（避免每个调用点重复写变体选择）。
pub fn unknown<T>(reason: AbsentReason) -> Presence<T> {
    Presence::Absent(reason)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_kernel::IndeterminateReason;

    fn reliability(got: usize, want: usize) -> Reliability {
        Reliability {
            coverage: CoverageRatio { got, want },
            sufficiency: Sufficiency::evaluate(got, 8),
            freshness: Freshness::Current,
            time_alignment: QualityState::Verified,
        }
    }

    #[test]
    fn not_comparable_blocks_regression_and_latency_verdicts() {
        // lib.rs 护栏 1 的用例本体（与 P8 台账 WP-P8-007 的验收句逐字同名）。
        let indeterminate = ComparableState::Indeterminate(IndeterminateReason::NoClockMapping);
        assert_eq!(
            permits_regression(indeterminate, &[], QualityState::Verified),
            Err(AnomalyError::NotComparable)
        );
        assert_eq!(
            permits_latency_verdict(indeterminate),
            Err(AnomalyError::NotComparable)
        );
        // 指纹参与字段有冲突时，即便同钟域也不得判回归（§6.5 七条隔离条件）。
        assert_eq!(
            permits_regression(
                ComparableState::Direct,
                &["jdk_feature"],
                QualityState::Verified
            ),
            Err(AnomalyError::NotComparable)
        );
        // 基线不可靠也不放行，但错误码要能区分「不可比」与「基线烂」。
        assert_eq!(
            permits_regression(ComparableState::Direct, &[], QualityState::Unavailable),
            Err(AnomalyError::BaselineUnreliable)
        );
        assert!(permits_regression(ComparableState::Mapped, &[], QualityState::Observed).is_ok());
        assert!(permits_latency_verdict(ComparableState::Direct).is_ok());
        // `Mapped` 可判量级但不可判因果。
        assert!(!latency_verdict_is_causal(ComparableState::Mapped));
        assert!(latency_verdict_is_causal(ComparableState::Direct));
    }

    #[test]
    fn zero_samples_is_unknown_and_not_a_clean_result() {
        // §21.1 + JPA-08-005 §17 说明 3：0 样本不得折算成「未检出」。
        assert_eq!(Sufficiency::evaluate(0, 12), Sufficiency::Empty);
        assert_eq!(
            Sufficiency::evaluate(0, 12).ensure(),
            Err(AnomalyError::InsufficientSamples {
                got: 0,
                required: 1
            })
        );
        assert_eq!(
            Sufficiency::evaluate(3, 12).ensure(),
            Err(AnomalyError::InsufficientSamples {
                got: 3,
                required: 12
            })
        );
        let blocked = reliability(0, 12);
        assert!(!blocked.permits_detection());
        assert!(
            blocked.blockers().contains(&NOT_ENOUGH_SAMPLES),
            "零样本必须出现在 blockers 里：{:?}",
            blocked.blockers()
        );
    }

    #[test]
    fn staleness_and_alignment_degrade_visible_in_the_report() {
        // §21.4：降级必须给出可执行下一步，而不是只降置信度。
        let stale = Reliability {
            coverage: CoverageRatio { got: 10, want: 12 },
            sufficiency: Sufficiency::Enough,
            freshness: Freshness::Stale,
            time_alignment: QualityState::Inferred,
        };
        let blockers = stale.blockers();
        assert!(blockers.contains(&"STALE_OR_UNKNOWN_INPUT"));
        assert!(blockers.contains(&"INCOMPLETE_COVERAGE"));
        assert_eq!(blockers.len(), 2, "不应把可用项也列成阻塞：{blockers:?}");
        assert_eq!(
            Freshness::evaluate(Presence::absent(AbsentReason::CapabilityMissing), 60_000),
            Freshness::Unknown
        );
        // 预算非正不得默认「新鲜」。
        assert_eq!(
            Freshness::evaluate(Presence::measured(1), 0),
            Freshness::Unknown
        );
        assert!(recovery_advice(IndeterminateReason::NoClockMapping).contains("时钟映射"));
    }
}
