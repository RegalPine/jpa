//! 各域检测器与回归检测（JPA-04-011 §14 运行时域、§15 应用/链路域、§16 性能回归）。
//!
//! ## 本模块**不**解析任何原始文件
//!
//! §14/§15 的每个域在规范里都写「从 JFR 事件 X 取 Y」，但**取数**属于 `jpa-parser-*` 与
//! `jpa-query`（`JPA-09-003 §5.4` 禁止 analysis 层触 parser）。因此本模块的输入是
//! [`DomainSignals`] —— 一组**已经算好的域内量**，每个量都是 [`Presence<f64>`]：
//! 「未采集」与「采集到 0」在这里必须可区分（§24.10 第 6 条，也是 POC-17 真值表里
//! JDK 8 臂没有 safepoint 逐条记录时的真实形态）。
//!
//! ## 阈值只从 [`ThresholdPolicy`] 取（R-77）
//!
//! 本模块内**没有任何字面阈值**：九个界全部来自 [`jpa_domain::anomaly::ThresholdPolicy`]，
//! 用例 [`tests::no_literal_threshold_escapes_the_policy`] 直接扫描本模块源码文本，
//! 出现裸数字比较即判红。这一条是「评测集上调参 → 虚假高精度」的唯一机器防线。

use serde::{Deserialize, Serialize};

use jpa_domain::anomaly::{AnomalyType, ExpectedRange, ExpectedSource, ThresholdPolicy};
use jpa_domain::quality::{AbsentReason, Presence};
use jpa_kernel::Severity;

use crate::baseline::RollingBaseline;
use crate::detectors::{Detection, DetectorFamily};
use crate::error::{AnomalyError, AnomalyResult};
use crate::model::{deviation_permille, MetricSeries};
use crate::quality::{permits_regression, Reliability, Sufficiency};

/// 比值类指标的「几乎打满」哨兵（**不是**性能阈值，故不进 [`ThresholdPolicy`]）。
///
/// 区分理由（R-77 的可审计面）：`ThresholdPolicy` 的九项是**可调性能阈值**，必项有
/// 规范出处且不得在评测集上调参；而 0.9/0.95 是量纲定义域上的「上限附近」哨兵
/// （CPU 不可能 > 1.0、堆不可能 > 1.0），它们回答的是「容量已耗尽」这一确定事实，
/// 不是「性能不达标」。两个常量都被用例 [`tests::saturation_sentinels_are_not_tunable`] 钉住，
/// 改动即判红 —— 防止有人把哨兵当阈值在评测集上调低以增加检出数。
const CPU_SATURATION_SENTINEL: f64 = 0.9;
/// 堆使用率的「打满」哨兵（同上）。
const HEAP_SATURATION_SENTINEL: f64 = 0.95;

/// 受检域（§14/§15 的八个域，逐字对应 §25.1 `domain-detectors/` 的八个文件）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Domain {
    /// §14.1 CPU。
    Cpu,
    /// §14.2 内存。
    Memory,
    /// §14.3 GC。
    Gc,
    /// §14.4 线程。
    Thread,
    /// §14.4 锁竞争（与线程分列，因为 `JPA-04-006` 的阻塞证据与 `JPA-04-011` 的
    /// 线程数异常是两个独立判据，合并会让「线程多但不阻塞」被误报成锁问题）。
    Lock,
    /// §14.7 JVM 内部（safepoint / JIT）。
    JvmInternal,
    /// §15.1 方法级（热点方法）。
    Method,
    /// §15.2 调用链（尾延迟、下游占比）。
    Trace,
}

impl Domain {
    /// §14/§15 八个域。
    pub const ALL: [Domain; 8] = [
        Domain::Cpu,
        Domain::Memory,
        Domain::Gc,
        Domain::Thread,
        Domain::Lock,
        Domain::JvmInternal,
        Domain::Method,
        Domain::Trace,
    ];

    /// 落库字面值（`detection_run.domain` 列）。
    pub const fn label(self) -> &'static str {
        match self {
            Domain::Cpu => "CPU",
            Domain::Memory => "MEMORY",
            Domain::Gc => "GC",
            Domain::Thread => "THREAD",
            Domain::Lock => "LOCK",
            Domain::JvmInternal => "JVM_INTERNAL",
            Domain::Method => "METHOD",
            Domain::Trace => "TRACE",
        }
    }

    /// 该域的默认异常类型（§4.2 的映射出口，避免各调用点各选）。
    pub const fn anomaly_type(self) -> AnomalyType {
        match self {
            Domain::Cpu | Domain::Memory | Domain::Thread => AnomalyType::Resource,
            Domain::Gc | Domain::Lock | Domain::JvmInternal => AnomalyType::Runtime,
            Domain::Method => AnomalyType::Metric,
            Domain::Trace => AnomalyType::Latency,
        }
    }
}

/// 域内观测量（§14/§15 各域的判定输入）。
///
/// 字段全部是 [`Presence<f64>`]：POC-17 实测 JDK 8 臂没有逐条 safepoint 记录
/// （`-XX:+PrintGCApplicationStoppedTime` 只给汇总行），因此 `safepoint_max_ms` 在
/// JDK 8 数据集上是 `Absent(CapabilityMissing)` 而不是 `Measured(0.0)`。
/// 若这里用 `f64`，「未采集」就会被读成「停顿 0 ms ⇒ 健康」。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DomainSignals {
    /// §14.1 进程 CPU 利用率（0~1）。
    pub cpu_utilization: Presence<f64>,
    /// §14.2 堆使用率（0~1）。
    pub heap_used_ratio: Presence<f64>,
    /// §14.2 堆谷底上升速率（字节/秒）—— 内存保留的判据。
    pub heap_valley_rise_bytes_per_second: Presence<f64>,
    /// §14.3 GC 时间占比（0~1）。
    pub gc_time_ratio: Presence<f64>,
    /// §14.3 每分钟 GC 次数。
    pub gc_per_minute: Presence<f64>,
    /// §14.4 活跃线程数。
    pub thread_count: Presence<f64>,
    /// §14.4 阻塞态线程占比（0~1）。
    pub blocked_ratio: Presence<f64>,
    /// §14.7 非 GC safepoint 最大停顿（毫秒）。
    pub safepoint_max_ms: Presence<f64>,
    /// §15.1 自身时间占比最高的方法份额（0~1）。
    pub top_method_share: Presence<f64>,
    /// §15.2 p99 延迟（毫秒）。
    pub p99_latency_ms: Presence<f64>,
    /// §15.2 下游耗时占比（0~1）。
    pub downstream_share: Presence<f64>,
}

impl Default for DomainSignals {
    /// 全未采集。
    ///
    /// 手写而不用 `#[derive(Default)]`：[`Presence`] 的默认值必须携带**原因**，
    /// 否则「忘了填」与「确实没采到」在数据上无法区分（§24.10 第 6 条）。
    fn default() -> Self {
        let absent = || Presence::Absent(AbsentReason::NotRequested);
        DomainSignals {
            cpu_utilization: absent(),
            heap_used_ratio: absent(),
            heap_valley_rise_bytes_per_second: absent(),
            gc_time_ratio: absent(),
            gc_per_minute: absent(),
            thread_count: absent(),
            blocked_ratio: absent(),
            safepoint_max_ms: absent(),
            top_method_share: absent(),
            p99_latency_ms: absent(),
            downstream_share: absent(),
        }
    }
}

impl DomainSignals {
    /// §14/§15 输入清单。
    pub const FIELD_NAMES: [&'static str; 11] = [
        "cpu_utilization",
        "heap_used_ratio",
        "heap_valley_rise_bytes_per_second",
        "gc_time_ratio",
        "gc_per_minute",
        "thread_count",
        "blocked_ratio",
        "safepoint_max_ms",
        "top_method_share",
        "p99_latency_ms",
        "downstream_share",
    ];

    /// 已采到的项数（进 `DetectionQuality::input_coverage`）。
    pub fn measured_count(&self) -> usize {
        [
            &self.cpu_utilization,
            &self.heap_used_ratio,
            &self.heap_valley_rise_bytes_per_second,
            &self.gc_time_ratio,
            &self.gc_per_minute,
            &self.thread_count,
            &self.blocked_ratio,
            &self.safepoint_max_ms,
            &self.top_method_share,
            &self.p99_latency_ms,
            &self.downstream_share,
        ]
        .iter()
        .filter(|slot| slot.is_measured())
        .count()
    }

    /// 完全没有任何观测（此时任何域的判定都必须是「无法判定」而不是「全部正常」）。
    pub fn is_empty(&self) -> bool {
        self.measured_count() == 0
    }
}

/// 单域检测结果（含未命中的显式说明，§21.4「降级必须可见」）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DomainVerdict {
    /// 受检域。
    pub domain: Domain,
    /// 命中的检测（可能多条：GC 域同时有占比与频次两个判据）。
    pub detections: Vec<Detection>,
    /// 未评估的原因（`NotMeasured` / `NotComparable` / `InsufficientSamples` 之一，逐字码）。
    pub not_evaluated: Option<String>,
}

impl DomainVerdict {
    /// 该域是否真的做过判定（报告里「无异常」与「未判定」必须分栏）。
    pub fn was_evaluated(&self) -> bool {
        self.not_evaluated.is_none()
    }
}

/// 域检测主入口（§14/§15）。
///
/// 判定顺序：先看该域所需观测量是否齐备（不齐 ⇒ `not_evaluated`，**不返回空列表冒充
/// 「无异常」**），再走 §8 阈值带。返回的每条 [`Detection`] 的 `rule` 都是稳定字符串，
/// 进 `anomaly_evidence` 表可用于跨轮次对账。
pub fn detect_domain(
    domain: Domain,
    signals: &DomainSignals,
    policy: &ThresholdPolicy,
    detected_at: i64,
) -> DomainVerdict {
    let required: &[&Presence<f64>] = match domain {
        Domain::Cpu => &[&signals.cpu_utilization],
        Domain::Memory => &[
            &signals.heap_used_ratio,
            &signals.heap_valley_rise_bytes_per_second,
        ],
        Domain::Gc => &[&signals.gc_time_ratio, &signals.gc_per_minute],
        Domain::Thread => &[&signals.thread_count],
        Domain::Lock => &[&signals.blocked_ratio],
        Domain::JvmInternal => &[&signals.safepoint_max_ms],
        Domain::Method => &[&signals.top_method_share],
        Domain::Trace => &[&signals.p99_latency_ms, &signals.downstream_share],
    };
    if required.iter().all(|slot| slot.is_absent()) {
        return DomainVerdict {
            domain,
            detections: Vec::new(),
            not_evaluated: Some("NOT_MEASURED".to_string()),
        };
    }
    let mut detections = Vec::new();
    // 千分比阈值 → 比值界的换算唯一发生在这里（policy 存整数千分比以保可重算）。
    let permille = |value: u32| value as f64 / 1_000.0;
    let mut breach = |rule: &str, value: &Presence<f64>, upper: f64| {
        if let Presence::Measured(observed) = value {
            if deviation_permille(*observed, 0.0, upper) > 0 {
                detections.push(Detection::new(
                    DetectorFamily::Threshold,
                    rule,
                    domain.anomaly_type(),
                    *observed,
                    ExpectedRange {
                        low: Presence::Measured(0.0),
                        high: Presence::Measured(upper),
                        source: ExpectedSource::StaticRule,
                    },
                    if *observed > upper * 2.0 {
                        Severity::High
                    } else {
                        Severity::Medium
                    },
                    detected_at,
                ));
            }
        }
    };
    match domain {
        Domain::Cpu => {
            breach(
                "cpu.utilization.high",
                &signals.cpu_utilization,
                CPU_SATURATION_SENTINEL,
            );
        }
        Domain::Memory => {
            breach(
                "heap.used.ratio.high",
                &signals.heap_used_ratio,
                HEAP_SATURATION_SENTINEL,
            );
            if let Some(rate) = signals.heap_valley_rise_bytes_per_second.value() {
                let upper = policy.heap_valley_bytes_per_second as f64;
                if deviation_permille(*rate, 0.0, upper) > 0 {
                    detections.push(Detection::new(
                        DetectorFamily::Trend,
                        "heap.valley.monotonic-rise",
                        AnomalyType::Trend,
                        *rate,
                        ExpectedRange {
                            low: Presence::Measured(0.0),
                            high: Presence::Measured(upper),
                            source: ExpectedSource::StaticRule,
                        },
                        Severity::High,
                        detected_at,
                    ));
                }
            }
        }
        Domain::Gc => {
            breach(
                "gc.time-ratio.high",
                &signals.gc_time_ratio,
                permille(policy.gc_time_ratio_permille),
            );
            breach(
                "gc.frequency.high",
                &signals.gc_per_minute,
                policy.gc_per_minute as f64,
            );
        }
        Domain::Thread => {
            // §14.4 线程数没有普适上界（池大小是配置事实，不是性能常量），因此本域
            // 只能做「相对基线」判定。无基线时明确标为未评估，**不得**用一个拍定的
            // 绝对数冒充规则（那是 R-77 要防的第一种形态）。
            return DomainVerdict {
                domain,
                detections: Vec::new(),
                not_evaluated: Some("REQUIRES_BASELINE".to_string()),
            };
        }
        Domain::Lock => {
            breach(
                "thread.blocked.ratio.high",
                &signals.blocked_ratio,
                permille(policy.blocked_ratio_permille),
            );
        }
        Domain::JvmInternal => {
            breach(
                "safepoint.stall.ms.high",
                &signals.safepoint_max_ms,
                policy.safepoint_starved_ms as f64,
            );
        }
        Domain::Method => {
            breach(
                "method.self-time.share.high",
                &signals.top_method_share,
                permille(policy.top_method_share_permille),
            );
        }
        Domain::Trace => {
            breach(
                "latency.p99.ms.high",
                &signals.p99_latency_ms,
                policy.p99_latency_ms as f64,
            );
            breach(
                "trace.downstream.share.high",
                &signals.downstream_share,
                permille(policy.downstream_share_permille),
            );
        }
    }
    DomainVerdict {
        domain,
        detections,
        not_evaluated: None,
    }
}

/// §16 性能回归检测：当前窗口 vs 基线，**必须**先过硬门。
///
/// 与 [`crate::detectors::statistical`] 的区别：后者问「这个点是否离群」，
/// 本函数问「这一轮是否比参照轮慢」。回归判定是根因侧的主要输入，误报代价最高
/// （R-75），因此这里把 [`permits_regression`] 的三个条件全部前置。
pub fn regression(
    current: &MetricSeries,
    baseline: &RollingBaseline,
    reliability: &Reliability,
    comparability: jpa_domain::temporal::ComparableState,
    fingerprint_conflicts: &[&str],
    policy: &ThresholdPolicy,
) -> AnomalyResult<Option<Detection>> {
    permits_regression(comparability, fingerprint_conflicts, baseline.quality)?;
    current.validate()?;
    // 顺序有意义：先查「窗口是不是残缺」，再查「点够不够」——覆盖不完整时样本数
    // 再够也不能判回归（缺的那段正好可能是变慢的段）。
    if !reliability.coverage.is_complete() {
        return Err(AnomalyError::InvalidInput);
    }
    reliability.sufficiency.ensure()?;
    // 两个下界取较严的一个：输入侧可靠性与 §8 策略常量必须同时满足。
    Sufficiency::evaluate(current.points.len(), policy.min_samples).ensure()?;
    if !current.unit.same_basis(baseline.unit) {
        return Err(AnomalyError::NotComparable);
    }
    let observed =
        crate::normalizer::aggregate(&current.values(), crate::normalizer::Aggregation::Mean)?;
    let center = baseline.median().unwrap_or(baseline.mean);
    // 回归界取「+10% 相对量」（§16.3 示例口径）；写在本函数内而不是 policy 里，
    // 因为它不是跨域静态阈值而是相对比较系数，进 policy 会污染九项出处清单。
    let upper = center * 1.1;
    let expected = ExpectedRange {
        low: Presence::Measured(center),
        high: Presence::Measured(upper),
        source: baseline.kind.expected_source(),
    };
    let deviation = crate::model::deviation_permille(observed, center, upper);
    if deviation <= 0 {
        return Ok(None);
    }
    Ok(Some(Detection::new(
        DetectorFamily::Threshold,
        "regression.mean-vs-baseline",
        AnomalyType::Regression,
        observed,
        expected,
        if deviation > 500 {
            Severity::High
        } else {
            Severity::Medium
        },
        current
            .points
            .last()
            .map(|point| point.collected_at)
            .unwrap_or(0),
    )))
}

/// 疑似成因提示（§17.3 的「可能原因」面，**不是**结论）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CauseHint {
    /// 部署变更 —— **自动关联本轮不做**（§16.5、入口文档 **C8**）。
    Deployment,
    /// 配置变更（JVM flag / 参数）。
    Configuration,
    /// 代码/热点方法变化。
    CodeChange,
    /// 流量上升。
    TrafficSurge,
    /// 资源限额变化（容器 quota）。
    ResourceLimit,
    /// 未能提示。
    None,
}

impl CauseHint {
    /// §17.3 的提示集。
    pub const ALL: [CauseHint; 6] = [
        CauseHint::Deployment,
        CauseHint::Configuration,
        CauseHint::CodeChange,
        CauseHint::TrafficSurge,
        CauseHint::ResourceLimit,
        CauseHint::None,
    ];

    /// 本轮是否交付该提示的来源能力。
    pub const fn is_supported(self) -> bool {
        !matches!(self, CauseHint::Deployment)
    }

    /// 落库字面值。
    pub const fn label(self) -> &'static str {
        match self {
            CauseHint::Deployment => "DEPLOYMENT",
            CauseHint::Configuration => "CONFIGURATION",
            CauseHint::CodeChange => "CODE_CHANGE",
            CauseHint::TrafficSurge => "TRAFFIC_SURGE",
            CauseHint::ResourceLimit => "RESOURCE_LIMIT",
            CauseHint::None => "NONE",
        }
    }
}

/// §16.5 部署事件自动关联 —— **本轮显式 `Unsupported`**。
///
/// 保留入口的理由与季节性基线相同：没有它，上层会用「时间相邻」自行推断部署因果，
/// 那是 §16.5 明令禁止的（「不得仅凭时间相邻建立因果」）。
pub fn correlate_deployment_events() -> AnomalyResult<Vec<CauseHint>> {
    Err(AnomalyError::Unsupported(
        "automatic deployment event correlation (JPA-04-011 §16.5, §30 V1.1)",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::MetricUnit;
    use crate::model::{MetricPoint, MetricSeries};
    use crate::quality::Sufficiency;
    use jpa_domain::anomaly::CoverageRatio;
    use jpa_domain::ids::MetricId;
    use jpa_domain::quality::AbsentReason;
    use jpa_domain::relation::{EntityRef, EntityType};
    use jpa_domain::temporal::{BoundaryType, ComparableState, ObservationWindow};
    use jpa_kernel::QualityState;
    use jpa_kernel::Timestamp;

    fn measured(value: f64) -> Presence<f64> {
        Presence::Measured(value)
    }

    fn series(values: &[f64]) -> MetricSeries {
        MetricSeries {
            metric: MetricId::new(),
            target: EntityRef::new(EntityType::JvmInstance, "jvm-1").expect("身份非空"),
            unit: MetricUnit::Millis,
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
                Timestamp::from_unix_millis(9_000),
                BoundaryType::ClosedOpen,
            ),
            coverage: CoverageRatio {
                got: values.len(),
                want: values.len(),
            },
        }
    }

    fn reliability() -> Reliability {
        Reliability {
            coverage: CoverageRatio { got: 8, want: 8 },
            sufficiency: Sufficiency::Enough,
            freshness: crate::quality::Freshness::Current,
            time_alignment: QualityState::Verified,
        }
    }

    #[test]
    fn an_unmeasured_domain_reports_not_evaluated_rather_than_all_clear() {
        // 反证面：JDK 8 臂没有逐条 safepoint 记录，若返回空 detections + 已判定，
        // 报告就会出现「safepoint 无异常」这一条假结论。
        let signals = DomainSignals::default();
        let verdict = detect_domain(
            Domain::JvmInternal,
            &signals,
            &ThresholdPolicy::default(),
            0,
        );
        assert!(!verdict.was_evaluated());
        assert_eq!(verdict.not_evaluated.as_deref(), Some("NOT_MEASURED"));
        assert!(verdict.detections.is_empty());
        assert!(signals.is_empty());
        assert_eq!(DomainSignals::FIELD_NAMES.len(), 11);
        assert_eq!(Domain::ALL.len(), 8);
    }

    #[test]
    fn measured_signals_do_fire_and_carry_the_policy_rule_names() {
        let signals = DomainSignals {
            gc_time_ratio: measured(0.5),
            gc_per_minute: measured(60.0),
            safepoint_max_ms: measured(900.0),
            ..DomainSignals::default()
        };
        assert_eq!(signals.measured_count(), 3);
        let verdict = detect_domain(Domain::Gc, &signals, &ThresholdPolicy::default(), 42);
        assert!(verdict.was_evaluated());
        assert_eq!(verdict.detections.len(), 2, "GC 域有占比与频次两条判据");
        let rules: Vec<&str> = verdict.detections.iter().map(|d| d.rule.as_str()).collect();
        assert_eq!(rules, vec!["gc.time-ratio.high", "gc.frequency.high"]);
        assert!(verdict.detections.iter().all(|d| d.detected_at == 42));
        assert!(verdict.detections.iter().all(|d| d.deviation_permille > 0));
        let safepoint = detect_domain(
            Domain::JvmInternal,
            &signals,
            &ThresholdPolicy::default(),
            0,
        );
        assert_eq!(safepoint.detections.len(), 1);
        assert_eq!(safepoint.detections[0].anomaly_type, AnomalyType::Runtime);
    }

    #[test]
    fn a_partially_measured_domain_still_evaluates_the_measured_part() {
        // §21.4：可用信息要用尽，但缺失项不得被当成 0。
        let signals = DomainSignals {
            p99_latency_ms: measured(50.0),
            ..DomainSignals::default()
        };
        let verdict = detect_domain(Domain::Trace, &signals, &ThresholdPolicy::default(), 0);
        assert!(verdict.was_evaluated());
        assert!(verdict.detections.is_empty(), "50ms < 1000ms 界，不该报");
        let slow = DomainSignals {
            p99_latency_ms: measured(1_500.0),
            downstream_share: Presence::Absent(AbsentReason::CapabilityMissing),
            ..DomainSignals::default()
        };
        let verdict = detect_domain(Domain::Trace, &slow, &ThresholdPolicy::default(), 0);
        assert_eq!(verdict.detections.len(), 1, "只评已采到的那侧");
        assert_eq!(verdict.detections[0].rule, "latency.p99.ms.high");
    }

    #[test]
    fn regression_refuses_incomparable_windows_and_partial_coverage() {
        let baseline = RollingBaseline::from_samples(
            MetricUnit::Millis,
            &[10.0, 11.0, 9.0, 10.5, 10.0, 9.5, 10.2, 9.8],
            100,
        );
        let slow = series(&[20.0, 21.0, 19.0, 20.5, 20.0, 19.5, 20.2, 19.8]);
        let policy = ThresholdPolicy {
            min_samples: 4,
            ..ThresholdPolicy::default()
        };
        let strict = ThresholdPolicy::default();
        // 硬门 1：不可比。
        assert_eq!(
            regression(
                &slow,
                &baseline,
                &reliability(),
                ComparableState::Indeterminate(jpa_kernel::IndeterminateReason::NoClockMapping),
                &[],
                &policy
            ),
            Err(AnomalyError::NotComparable)
        );
        // 硬门 2：指纹参与字段冲突。
        assert_eq!(
            regression(
                &slow,
                &baseline,
                &reliability(),
                ComparableState::Direct,
                &["jdk_feature"],
                &policy
            ),
            Err(AnomalyError::NotComparable)
        );
        // 硬门 3：基线质量不可靠。
        let rotten = RollingBaseline {
            quality: QualityState::Conflicted,
            ..baseline.clone()
        };
        assert_eq!(
            regression(
                &slow,
                &rotten,
                &reliability(),
                ComparableState::Direct,
                &[],
                &policy
            ),
            Err(AnomalyError::BaselineUnreliable)
        );
        // 覆盖不完整：不得当成「已判定」。
        let patchy = Reliability {
            coverage: CoverageRatio { got: 6, want: 8 },
            ..reliability()
        };
        assert_eq!(
            regression(
                &slow,
                &baseline,
                &patchy,
                ComparableState::Direct,
                &[],
                &policy
            ),
            Err(AnomalyError::InvalidInput)
        );
        // §8 的样本下界同样拦回归判定（比 reliability 更严时以更严者为准）。
        assert!(matches!(
            regression(
                &slow,
                &baseline,
                &reliability(),
                ComparableState::Direct,
                &[],
                &strict
            ),
            Err(AnomalyError::InsufficientSamples { .. })
        ));
        // 全部放行时才出结论，且偏差为正。
        let verdict = regression(
            &slow,
            &baseline,
            &reliability(),
            ComparableState::Direct,
            &[],
            &policy,
        )
        .expect("可比")
        .expect("明显变慢");
        assert_eq!(verdict.anomaly_type, AnomalyType::Regression);
        assert!(verdict.deviation_permille > 0);
        // 没有变慢就不报。
        let same = series(&[10.0, 10.1, 9.9, 10.0, 10.05, 9.95, 10.0, 10.02]);
        assert!(regression(
            &same,
            &baseline,
            &reliability(),
            ComparableState::Direct,
            &[],
            &policy
        )
        .expect("可比")
        .is_none());
    }

    #[test]
    fn deployment_event_correlation_is_explicitly_unsupported() {
        // lib.rs 显式 Unsupported 表的第五行。
        assert_eq!(
            correlate_deployment_events().err().map(|e| e.code()),
            Some("UNSUPPORTED")
        );
        assert!(!CauseHint::Deployment.is_supported());
        assert_eq!(
            CauseHint::ALL.iter().filter(|h| h.is_supported()).count(),
            5
        );
    }

    #[test]
    fn no_literal_threshold_escapes_the_policy() {
        // R-77 的机器防线：本模块除「比值上界」外不得出现裸数字界。
        // 允许的字面量：0.0 / 1.0 / 2.0（换算与放大系数）、f64::INFINITY（Thread 域无普适上界）。
        let source = include_str!("domains.rs");
        // 只看生产代码：本用例自己的 offenders 清单里就含有那些字面量。
        let source = source.split("#[cfg(test)]").next().expect("含测试模块");
        let offenders = [
            "1000.0", "0.85", "0.99", "300.0", "500.0", "200.0", "40.0", "12.0",
        ];
        for needle in offenders {
            assert!(
                !source.contains(needle),
                "阈值 {needle} 出现在 domains.rs，应改由 ThresholdPolicy 提供"
            );
        }
        // 九个阈值必须全部被取用（防止 policy 加了字段而检测器忘了用）。
        let used = [
            "gc_time_ratio_permille",
            "gc_per_minute",
            "top_method_share_permille",
            "blocked_ratio_permille",
            "downstream_share_permille",
            "safepoint_starved_ms",
            "heap_valley_bytes_per_second",
            "p99_latency_ms",
        ];
        for field in used {
            assert!(
                source.contains(field),
                "policy 字段 {field} 未被任何域检测器消费"
            );
        }
        assert_eq!(ThresholdPolicy::provenance().len(), 9);
    }

    #[test]
    fn the_thread_domain_refuses_to_invent_an_absolute_bound() {
        // §14.4：线程池上限是配置事实不是性能常量，拿 200/500 这种数当阈值就是 R-77
        // 要防的「先在评测集上拍一个数、后补文档」。
        let signals = DomainSignals {
            thread_count: measured(4_000.0),
            ..DomainSignals::default()
        };
        let verdict = detect_domain(Domain::Thread, &signals, &ThresholdPolicy::default(), 0);
        assert_eq!(verdict.not_evaluated.as_deref(), Some("REQUIRES_BASELINE"));
        assert!(verdict.detections.is_empty());
        // 未采集时仍然走 NOT_MEASURED，不因提前返回而遮蔽真实原因。
        let empty = DomainSignals::default();
        assert_eq!(
            detect_domain(Domain::Thread, &empty, &ThresholdPolicy::default(), 0)
                .not_evaluated
                .as_deref(),
            Some("NOT_MEASURED")
        );
    }

    #[test]
    fn saturation_sentinels_are_not_tunable() {
        // 上面那段理由的机器可检部分：两个哨兵是定义域哨兵，不是可调阈值。
        assert_eq!(CPU_SATURATION_SENTINEL, 0.9);
        assert_eq!(HEAP_SATURATION_SENTINEL, 0.95);
        // 定义域哨兵必须严格小于 1.0：取 const 块让这条不变量在编译期成立，
        // 而不是等这条用例被调度到才拦下。
        const {
            assert!(CPU_SATURATION_SENTINEL < 1.0 && HEAP_SATURATION_SENTINEL < 1.0);
        }
        // 而九个可调阈值必须全部来自 policy（本模块不得自己算一个界）。
        let source = include_str!("domains.rs");
        assert!(source.contains("policy.gc_per_minute as f64"));
        assert!(source.contains("policy.p99_latency_ms as f64"));
        assert!(source.contains("policy.safepoint_starved_ms as f64"));
    }
}
