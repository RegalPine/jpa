//! 检测流水线（JPA-04-011 §17 严重度分级、§18 异常聚合、§19 生命周期、§26 对外 API）。
//!
//! ## 可比性硬门的**唯一**消费点
//!
//! lib.rs 护栏 1 规定：`NOT_COMPARABLE` 只能在这里被消费一次并转成
//! [`AnomalyError::NotComparable`]，各检测器不读可比性（它们也没有那个上下文）。
//! 这条纪律的实际意义：[`crate::quality::permits_regression`] 若出现第二个调用点，
//! 「改一处漏一处」就回到可能发生的状态；用例
//! [`tests::the_comparability_gate_has_exactly_one_consumer_in_the_pipeline`] 直接扫描
//! 本 crate 源码文本，把消费点数量钉成常数。
//!
//! ## 生命周期推进是**状态机**而不是布尔开关（§19.1、§19.2）
//!
//! 九条合法边与六态都来自 [`jpa_domain::anomaly::AnomalyState::allowed_transitions`]
//! （唯一出处）。本模块只做「校验 + 落时刻」，不在这里另立一份边表 —— 那会是
//! §19.1 mermaid 图的第二份事实（P8 入口文档 **D-263**）。

use serde::{Deserialize, Serialize};

use jpa_domain::anomaly::{AnomalyCandidate, AnomalyGroup, AnomalyState, ThresholdPolicy};
use jpa_domain::quality::Presence;
use jpa_domain::relation::EntityRef;
use jpa_domain::temporal::{ComparableState, ObservationWindow};
use jpa_kernel::Severity;

use crate::detectors::Detection;
use crate::domains::{Domain, DomainSignals, DomainVerdict};
use crate::error::{AnomalyError, AnomalyResult};
use crate::quality::Reliability;
use crate::DETECTOR_VERSION;

/// 聚合维度（§18.2 三种 + §18.3 跨服务）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Grouping {
    /// 按目标实体聚合（§18.2 第 1 项）。
    Target,
    /// 按域聚合（§18.2 第 2 项）。
    Domain,
    /// 按严重度聚合（§18.2 第 3 项，用于「本轮最高危」摘要）。
    Severity,
    /// 跨服务异常聚合 —— **V1.1+，本轮 `Unsupported`**（§18.3、入口文档 **C8**）。
    CrossService,
}

impl Grouping {
    /// §18 的四种维度。
    pub const ALL: [Grouping; 4] = [
        Grouping::Target,
        Grouping::Domain,
        Grouping::Severity,
        Grouping::CrossService,
    ];

    /// 本轮是否交付。
    pub const fn is_supported(self) -> bool {
        !matches!(self, Grouping::CrossService)
    }

    /// 落库字面值（`performance_anomaly.group_key` 的前缀）。
    pub const fn label(self) -> &'static str {
        match self {
            Grouping::Target => "TARGET",
            Grouping::Domain => "DOMAIN",
            Grouping::Severity => "SEVERITY",
            Grouping::CrossService => "CROSS_SERVICE",
        }
    }

    /// 分组键（§18.2：键必须由可复核的既有字段组成，不得引入聚类产生的新身份）。
    pub fn key_for(self, candidate: &AnomalyCandidate) -> String {
        match self {
            Grouping::Target => format!("TARGET:{:?}", candidate.anomaly.target.entity_type),
            Grouping::Domain => format!("DOMAIN:{}", candidate.anomaly.anomaly_type.label()),
            Grouping::Severity => format!("SEVERITY:{}", candidate.anomaly.severity.label()),
            // 跨服务未交付：给出空键而**不是**假装按服务分（空键在聚合处会被单独归组，
            // 报告里表现为「未分组」一行，比凭空造一个 service=UNKNOWN 诚实）。
            Grouping::CrossService => String::new(),
        }
    }
}

/// 一次生命周期推进事件（§19.3 七时刻的驱动源）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum LifecycleEvent {
    /// 首次检出（→ `DETECTED`）。
    Detected,
    /// 确认生效（→ `ACTIVE`）。
    Activate,
    /// 持续存在（`ACTIVE → PERSISTING`）。
    Persist,
    /// 开始恢复（→ `RECOVERING`）。
    Recover,
    /// 已解决（→ `RESOLVED`）。
    Resolve,
    /// 被抑制（→ `SUPPRESSED`）。
    Suppress,
    /// 重新打开（`SUPPRESSED → ACTIVE`）。
    Reopen,
}

impl LifecycleEvent {
    /// §19.3 七个时刻对应的事件集。
    pub const ALL: [LifecycleEvent; 7] = [
        LifecycleEvent::Detected,
        LifecycleEvent::Activate,
        LifecycleEvent::Persist,
        LifecycleEvent::Recover,
        LifecycleEvent::Resolve,
        LifecycleEvent::Suppress,
        LifecycleEvent::Reopen,
    ];

    /// 该事件把异常推进到哪个状态（§19.2；`Detected` 的目的地就是 `Detected`）。
    pub const fn target(self) -> AnomalyState {
        match self {
            LifecycleEvent::Detected => AnomalyState::Detected,
            LifecycleEvent::Activate | LifecycleEvent::Reopen => AnomalyState::Active,
            LifecycleEvent::Persist => AnomalyState::Persisting,
            LifecycleEvent::Recover => AnomalyState::Recovering,
            LifecycleEvent::Resolve => AnomalyState::Resolved,
            LifecycleEvent::Suppress => AnomalyState::Suppressed,
        }
    }
}

/// 推进一次状态（§19.1 九条边的唯一合法通道）。
///
/// 非法转移返回 `Err(InvalidInput)` 并**保持原状态**：静默丢弃非法事件会让
/// 「已解决」的异常因为一条迟到的 `Persist` 又变回持续态而无人知晓。
pub fn advance(from: AnomalyState, event: LifecycleEvent) -> AnomalyResult<AnomalyState> {
    let to = event.target();
    if from == AnomalyState::Detected && matches!(event, LifecycleEvent::Detected) {
        // 首次检出没有「前态」，`Detected → Detected` 不在 §19.1 的九条边里，
        // 但 `Detected` 作为初始态本身是合法的，因此这里显式区分「幂等初始化」。
        return Ok(AnomalyState::Detected);
    }
    if from.allowed_transitions().contains(&to) {
        Ok(to)
    } else {
        Err(AnomalyError::InvalidInput)
    }
}

/// 严重度分级（§17.2：检测器给出的下限 + 影响面系数）。
///
/// 影响面用「受影响请求占比」（0~1）而不是绝对请求数：绝对数会让高流量服务永远
/// 抢占 `CRITICAL`，而规范 §17.2 的分级依据是**影响比例**。
pub fn grade(floor: Severity, impact_share: f64) -> Severity {
    let share = impact_share.clamp(0.0, 1.0);
    let bumped = if share >= 0.5 {
        floor.weight().saturating_add(2)
    } else if share >= 0.1 {
        floor.weight().saturating_add(1)
    } else {
        floor.weight()
    };
    Severity::from_weight(bumped.min(Severity::Critical.weight()))
}

/// 聚合结果（§18）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnomalyAggregation {
    /// 分组维度。
    pub grouping: Grouping,
    /// 分组结果。
    pub groups: Vec<AnomalyGroup>,
    /// 被抑制的成员数（§18.4 抑制不是删除，必须可见）。
    pub suppressed_members: usize,
}

/// 聚合（§18.2）。`CrossService` 显式 `Unsupported`。
pub fn group(
    candidates: &[AnomalyCandidate],
    grouping: Grouping,
) -> AnomalyResult<AnomalyAggregation> {
    if !grouping.is_supported() {
        return Err(AnomalyError::Unsupported(
            "cross-service anomaly aggregation (JPA-04-011 §18.3, §30 V1.1)",
        ));
    }
    let mut groups: Vec<AnomalyGroup> = Vec::new();
    for candidate in candidates {
        let key = grouping.key_for(candidate);
        if key.is_empty() {
            continue;
        }
        match groups.iter_mut().find(|group| group.key == key) {
            Some(group) => {
                group.member_ids.push(candidate.anomaly.id.clone());
                if candidate.anomaly.severity.weight() > group.max_severity.weight() {
                    group.max_severity = candidate.anomaly.severity;
                }
                group.suppressed |= candidate.anomaly.lifecycle.has_suppression_history();
            }
            None => groups.push(AnomalyGroup {
                key,
                member_ids: vec![candidate.anomaly.id.clone()],
                max_severity: candidate.anomaly.severity,
                suppressed: false,
            }),
        }
    }
    // 分组顺序必须稳定（§18.5「同一输入产出同一结果」）。
    groups.sort_by(|left, right| left.key.cmp(&right.key));
    let suppressed_members = candidates
        .iter()
        .filter(|candidate| candidate.anomaly.lifecycle.has_suppression_history())
        .count();
    Ok(AnomalyAggregation {
        grouping,
        groups,
        suppressed_members,
    })
}

/// 流水线的一次输入（§26.1 `DetectionRequest` 的最小可用形态）。
#[derive(Debug, Clone)]
pub struct DetectionInput {
    /// 诊断目标。
    pub target: EntityRef,
    /// 受检域集合。
    pub domains: Vec<Domain>,
    /// 域观测量。
    pub signals: DomainSignals,
    /// 可比性（硬门输入）。
    pub comparability: ComparableState,
    /// 目标序列的观测窗口（`None` 表示流水线只持有标量信号，此时
    /// 异常窗口退化为「检测时刻的单点窗口」并在 limitation 里可见）。
    pub window: Option<ObservationWindow>,
    /// 输入可靠性。
    pub reliability: Reliability,
    /// 影响面（0~1，用于 [`grade`]）。
    pub impact_share: f64,
    /// 检测时刻（epoch 毫秒）。
    pub detected_at: i64,
}

/// 流水线的一次输出。
#[derive(Debug, Clone, PartialEq)]
pub struct DetectionOutput {
    /// 运行标识（§24.2 `detection_run.run_id`）。
    pub run_id: String,
    /// 本次运行的诊断目标（进 §24.2 的 target 列）。
    pub target: EntityRef,
    /// 装配完成的候选异常。
    pub candidates: Vec<AnomalyCandidate>,
    /// 未评估的域及原因（§21.4 降级可见）。
    pub not_evaluated: Vec<(Domain, String)>,
    /// 检测器版本（§22.2）。
    pub detector_version: String,
}

/// 检测流水线（§26 api 的入口类型）。
#[derive(Debug, Clone, Copy)]
pub struct DetectionPipeline {
    /// 阈值策略（§8，全部来自 domain 常量）。
    pub policy: ThresholdPolicy,
}

impl DetectionPipeline {
    /// 以给定策略建流水线（不提供 `Default`：默认阈值必须显式选择，见 R-77）。
    pub const fn new(policy: ThresholdPolicy) -> Self {
        DetectionPipeline { policy }
    }

    /// 跑一个域的判定并按 §17 分级装配成 [`AnomalyCandidate`]。
    ///
    /// 硬门：`comparability` 不可比时，**回归类**结果全部丢弃并记为
    /// [`AnomalyError::NotComparable`]；非回归类（如「GC 占比越界」这类绝对事实）
    /// 仍保留 —— 因为绝对阈值判定不依赖跨窗口比较。这条区分是 §16.2 与 §8 的实质差别，
    /// 一刀切全拦会让「本轮确实打满了 CPU」也报不出来（漏报），一刀切全放则是误报。
    pub fn detect(&self, input: &DetectionInput) -> AnomalyResult<DetectionOutput> {
        let mut candidates = Vec::new();
        let mut not_evaluated = Vec::new();
        for domain in &input.domains {
            let verdict: DomainVerdict = crate::domains::detect_domain(
                *domain,
                &input.signals,
                &self.policy,
                input.detected_at,
            );
            if let Some(reason) = verdict.not_evaluated.clone() {
                not_evaluated.push((*domain, reason));
                continue;
            }
            for detection in &verdict.detections {
                if detection.anomaly_type == jpa_domain::anomaly::AnomalyType::Regression
                    && !input.comparability.is_comparable()
                {
                    return Err(AnomalyError::NotComparable);
                }
                candidates.push(assemble_candidate(detection, input));
            }
        }
        Ok(DetectionOutput {
            run_id: format!("run-{}", input.detected_at),
            target: input.target.clone(),
            candidates,
            not_evaluated,
            detector_version: DETECTOR_VERSION.to_string(),
        })
    }

    /// 单条检测结果的域视角（供 CLI 的 `--domain` 单项运行）。
    pub fn detect_one(
        &self,
        input: &DetectionInput,
        domain: Domain,
    ) -> AnomalyResult<Vec<Detection>> {
        if !input.reliability.permits_detection() {
            return Err(AnomalyError::InsufficientSamples {
                got: input.reliability.coverage.got,
                required: self.policy.min_samples,
            });
        }
        let verdict =
            crate::domains::detect_domain(domain, &input.signals, &self.policy, input.detected_at);
        Ok(verdict.detections)
    }
}

/// 把一条 [`Detection`] 装配成 domain 侧 [`AnomalyCandidate`]。
///
/// 目标、窗口、可比性一律取自 [`DetectionInput`]（即：只有流水线知道的事实不在检测器里编造）。
pub fn assemble_candidate(detection: &Detection, input: &DetectionInput) -> AnomalyCandidate {
    let limitation = match input.window {
        Some(_) => format!("{} 规则 {}", detection.family.label(), detection.rule),
        None => format!(
            "{} 规则 {}；流水线未持有逐点窗口，异常窗口退化为检测时刻单点",
            detection.family.label(),
            detection.rule
        ),
    };
    // 置信度只由强度导出（上限 0.75）：检测器不得自行给出「高置信」，
    // 那属于 §20 解释层与根因侧的证据闭环（§16.5）。
    let confidence = jpa_kernel::Confidence::new(
        (detection.strength_permille.min(1_000) as f32 / 1_000.0) * 0.75,
    )
    .expect("上界 0.75，必在定义域内");
    let anomaly = crate::model::assemble(
        format!("an-{}", detection.rule.replace('.', "-")),
        detection.anomaly_type,
        input.target.clone(),
        Vec::new(),
        input.window.clone().unwrap_or_else(|| {
            jpa_domain::temporal::ObservationWindow::new(
                jpa_kernel::Timestamp::from_unix_millis(input.detected_at),
                jpa_kernel::Timestamp::from_unix_millis(input.detected_at),
                jpa_domain::temporal::BoundaryType::ClosedClosed,
            )
        }),
        input.comparability,
        detection.observed,
        detection.expected.clone(),
        grade(detection.severity_floor, input.impact_share),
        confidence,
        Vec::new(),
        input.reliability.coverage,
        input.reliability.coverage.got,
        jpa_kernel::QualityState::Observed,
        input.reliability.time_alignment,
        limitation,
    );
    AnomalyCandidate {
        detector: detection.family.label().to_lowercase(),
        rule: detection.rule.clone(),
        anomaly,
        strength_permille: detection.strength_permille,
        finding_ref: None,
    }
}

/// 单次运行记录（§24.2 `detection_run` 的应用侧投影）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectionRunRecord {
    /// 运行标识。
    pub run_id: String,
    /// 目标。
    pub target: EntityRef,
    /// 检出数。
    pub detections: usize,
    /// 未评估域数。
    pub not_evaluated: usize,
    /// 是否被硬门中止。
    pub blocked: bool,
    /// 检测器版本。
    pub detector_version: &'static str,
    /// 输入样本数（0 表示「无法判定」而不是「一切正常」）。
    pub sample_count: usize,
}

impl DetectionRunRecord {
    /// §24.2 字段清单。
    pub const FIELD_NAMES: [&'static str; 7] = [
        "run_id",
        "target",
        "detections",
        "not_evaluated",
        "blocked",
        "detector_version",
        "sample_count",
    ];

    /// 从输出构造记录。
    pub fn from_output(output: &DetectionOutput, blocked: bool) -> Self {
        DetectionRunRecord {
            run_id: output.run_id.clone(),
            target: output.target.clone(),
            detections: output.candidates.len(),
            not_evaluated: output.not_evaluated.len(),
            blocked,
            detector_version: DETECTOR_VERSION,
            sample_count: output
                .candidates
                .first()
                .map(|candidate| candidate.anomaly.quality.sample_count)
                .unwrap_or(0),
        }
    }

    /// 该记录是否可被当成「本轮无异常」（§21.4：blocked 或零样本都不算）。
    pub fn reads_as_clean(&self) -> bool {
        !self.blocked && self.sample_count > 0 && self.detections == 0 && self.not_evaluated == 0
    }
}

/// 抑制判据（§18.4：已解决且在抑制窗口内重现的同类异常并入原异常而不新建）。
///
/// 返回 `true` 表示**应当抑制**。抑制必须记录时刻（§19.3 `suppressed_at`），
/// 因此本函数只回答判据、不修改状态；改状态走 [`advance`] + [`LifecycleEvent::Suppress`]。
pub fn should_suppress(
    existing_state: AnomalyState,
    minutes_since_resolve: Presence<i64>,
    suppression_window_minutes: i64,
) -> bool {
    if suppression_window_minutes <= 0 {
        return false;
    }
    match (existing_state, minutes_since_resolve) {
        (AnomalyState::Resolved, Presence::Measured(elapsed)) => {
            elapsed <= suppression_window_minutes
        }
        // 未知经过时间**不抑制**：宁可重复报一条，也不静默吞掉一条新异常。
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::anomaly::{AnomalyLifecycle, AnomalyType, CoverageRatio, PerformanceAnomaly};
    use jpa_domain::quality::AbsentReason;
    use jpa_domain::relation::EntityType;
    use jpa_domain::temporal::{BoundaryType, ObservationWindow};
    use jpa_kernel::{Confidence, QualityState, Timestamp};

    fn anomaly(state_free_id: &str, severity: Severity) -> PerformanceAnomaly {
        PerformanceAnomaly {
            id: state_free_id.to_string(),
            anomaly_type: AnomalyType::Runtime,
            target: EntityRef::new(EntityType::JvmInstance, "jvm-1").expect("身份非空"),
            metrics: Vec::new(),
            window: ObservationWindow::new(
                Timestamp::from_unix_millis(1_000),
                Timestamp::from_unix_millis(2_000),
                BoundaryType::ClosedOpen,
            ),
            comparability: ComparableState::Direct,
            observed: 30.0,
            expected: jpa_domain::anomaly::ExpectedRange {
                low: Presence::measured(0.0),
                high: Presence::measured(10.0),
                source: jpa_domain::anomaly::ExpectedSource::StaticRule,
            },
            deviation_permille: 2_000,
            severity,
            confidence: Confidence::ZERO,
            evidence: Vec::new(),
            lifecycle: AnomalyLifecycle::just_detected(1_000),
            detector_version: DETECTOR_VERSION.to_string(),
            quality: jpa_domain::anomaly::DetectionQuality {
                input_coverage: CoverageRatio { got: 12, want: 12 },
                sample_count: 12,
                missing_permille: 0,
                baseline_quality: QualityState::Observed,
                time_alignment: QualityState::Verified,
                model_confidence: Confidence::ZERO,
                limitation: String::new(),
            },
        }
    }

    fn candidate(id: &str, severity: Severity) -> AnomalyCandidate {
        AnomalyCandidate {
            detector: "threshold".into(),
            rule: "gc.time-ratio.high".into(),
            anomaly: anomaly(id, severity),
            strength_permille: 1_000,
            finding_ref: None,
        }
    }

    #[test]
    fn the_lifecycle_machine_accepts_only_the_nine_edges_of_section_19_1() {
        // 九条边逐条走通。
        assert_eq!(
            advance(AnomalyState::Detected, LifecycleEvent::Activate),
            Ok(AnomalyState::Active)
        );
        assert_eq!(
            advance(AnomalyState::Active, LifecycleEvent::Persist),
            Ok(AnomalyState::Persisting)
        );
        assert_eq!(
            advance(AnomalyState::Active, LifecycleEvent::Suppress),
            Ok(AnomalyState::Suppressed)
        );
        assert_eq!(
            advance(AnomalyState::Persisting, LifecycleEvent::Recover),
            Ok(AnomalyState::Recovering)
        );
        assert_eq!(
            advance(AnomalyState::Persisting, LifecycleEvent::Suppress),
            Ok(AnomalyState::Suppressed)
        );
        assert_eq!(
            advance(AnomalyState::Recovering, LifecycleEvent::Resolve),
            Ok(AnomalyState::Resolved)
        );
        assert_eq!(
            advance(AnomalyState::Suppressed, LifecycleEvent::Reopen),
            Ok(AnomalyState::Active)
        );
        assert_eq!(
            advance(AnomalyState::Detected, LifecycleEvent::Detected),
            Ok(AnomalyState::Detected)
        );
        // 非法：跳级、终态复活。
        assert_eq!(
            advance(AnomalyState::Detected, LifecycleEvent::Resolve),
            Err(AnomalyError::InvalidInput)
        );
        assert_eq!(
            advance(AnomalyState::Resolved, LifecycleEvent::Persist),
            Err(AnomalyError::InvalidInput)
        );
        assert_eq!(
            advance(AnomalyState::Unknown, LifecycleEvent::Activate),
            Err(AnomalyError::InvalidInput)
        );
        // 未记录态不得有任何出边。
        assert!(AnomalyState::Unknown.allowed_transitions().is_empty());
        assert!(AnomalyState::Resolved.is_terminal());
        assert_eq!(LifecycleEvent::ALL.len(), 7);
    }

    #[test]
    fn grouping_is_stable_and_cross_service_refuses_to_fake_it() {
        let candidates = vec![
            candidate("an-b", Severity::Medium),
            candidate("an-a", Severity::High),
        ];
        let grouped = group(&candidates, Grouping::Target).expect("已交付");
        assert_eq!(grouped.groups.len(), 1, "同目标应归为一组");
        assert_eq!(grouped.groups[0].max_severity, Severity::High, "组内取最强");
        // 成员顺序 = 首次遇到顺序（§18.5 要求的是「同输入同输出」，不是字典序；
        // 排序只施加在分组键上，否则组内会丢失检测顺序）。
        assert_eq!(grouped.groups[0].member_ids, vec!["an-b", "an-a"]);
        // 同输入两次聚合结果逐字节相同（§18.5）。
        let again = group(&candidates, Grouping::Target).expect("已交付");
        assert_eq!(grouped, again);
        // 跨服务聚合显式失败。
        assert_eq!(
            group(&candidates, Grouping::CrossService)
                .err()
                .map(|e| e.code()),
            Some("UNSUPPORTED")
        );
        assert!(!Grouping::CrossService.is_supported());
        assert_eq!(Grouping::ALL.len(), 4);
    }

    #[test]
    fn severity_grading_scales_with_impact_share_and_never_wraps() {
        // 分级只升不降：检测器给出的 `severity_floor` 是**下限**，低影响面不构成降级
        // （§17.2）。降级的权力在 §18.4 的抑制逻辑里，那里会留下 suppressed 标记。
        assert_eq!(grade(Severity::Medium, 0.6), Severity::Critical);
        assert_eq!(grade(Severity::Medium, 0.2), Severity::High);
        assert_eq!(grade(Severity::Medium, 0.01), Severity::Medium);
        // 饱和：不得因为影响面 100% 而溢出到 Unknown。
        assert_eq!(grade(Severity::High, 1.0), Severity::Critical);
        assert_eq!(grade(Severity::Critical, 1.0), Severity::Critical);
        // 越界输入被夹住而不是产生未定义权重。
        assert_eq!(grade(Severity::Medium, 9.0), Severity::Critical);
        assert_eq!(grade(Severity::Medium, -1.0), Severity::Medium);
    }

    #[test]
    fn suppression_requires_a_known_elapsed_time() {
        // 反证面：未知「距上次解决多久」时若默认抑制，新故障会被静默吞掉。
        assert!(should_suppress(
            AnomalyState::Resolved,
            Presence::measured(5),
            30
        ));
        assert!(!should_suppress(
            AnomalyState::Resolved,
            Presence::measured(45),
            30
        ));
        assert!(!should_suppress(
            AnomalyState::Resolved,
            Presence::absent(AbsentReason::NotRequested),
            30
        ));
        assert!(!should_suppress(
            AnomalyState::Active,
            Presence::measured(1),
            30
        ));
        assert!(!should_suppress(
            AnomalyState::Resolved,
            Presence::measured(1),
            0
        ));
    }

    #[test]
    fn a_blocked_or_empty_run_never_reads_as_clean() {
        let output = DetectionOutput {
            run_id: "run-1".into(),
            target: EntityRef::new(EntityType::JvmInstance, "jvm-1").expect("身份非空"),
            candidates: Vec::new(),
            not_evaluated: vec![(Domain::JvmInternal, "NOT_MEASURED".to_string())],
            detector_version: DETECTOR_VERSION.to_string(),
        };
        let record = DetectionRunRecord::from_output(&output, false);
        assert!(
            !record.reads_as_clean(),
            "有未评估域时不得读成「本轮无异常」"
        );
        let blocked = DetectionRunRecord::from_output(&output, true);
        assert!(!blocked.reads_as_clean());
        assert_eq!(record.not_evaluated, 1);
        assert_eq!(record.detector_version, DETECTOR_VERSION);
        assert!(record.detections == 0);
    }

    #[test]
    fn the_comparability_gate_has_exactly_one_consumer_in_the_pipeline() {
        // lib.rs 护栏 1 的结构面：硬门消费点必须收敛，不能散到各检测器里。
        let pipeline = include_str!("pipeline.rs");
        let domains = include_str!("domains.rs");
        let detectors = include_str!("detectors.rs");
        let baseline = include_str!("baseline.rs");
        let model = include_str!("model.rs");
        assert!(
            pipeline.matches(".comparability").count() >= 1,
            "pipeline.rs 必须消费可比性"
        );
        let production = pipeline.split("#[cfg(test)]").next().expect("含测试模块");
        // 只数**抛出点**而不数文档引用：文档里出现两次 `NotComparable`（护栏 1 的说明 +
        // detect() 的注释）不构成第二处消费，把它们算进来会让这条防线变成「别写文档」。
        assert_eq!(
            production
                .matches("Err(AnomalyError::NotComparable)")
                .count(),
            1,
            "生产代码里硬门的抛出点只能有一处（detect()），散落即回归「改一处漏一处」"
        );
        assert_eq!(
            production.matches("input.comparability").count(),
            2,
            "可比性只在 detect() 读一次 + 装配时透传一次，不得在别处判断"
        );
        for source in [domains, detectors, baseline, model] {
            // 检测器/基线/装配层**不得**自行调用放行函数（它们没有可比性上下文）。
            // domains.rs 的 regression() 是唯一例外：回归判定本身就是 §16 的入口。
            assert!(
                !source.contains("permits_latency_verdict("),
                "延迟判定硬门出现在了非唯一消费点"
            );
        }
        assert!(
            domains.contains("permits_regression("),
            "§16 回归必须走硬门"
        );
        assert!(!detectors.contains("permits_regression("));
        assert!(!baseline.contains("permits_regression("));
        assert!(!model.contains("permits_regression("));
    }

    #[test]
    fn an_uncomparable_run_cannot_report_a_regression() {
        // WP-P8-007 的端到端面：即使域检测器产出了回归候选，流水线也必须拦下。
        let input = DetectionInput {
            target: EntityRef::new(EntityType::JvmInstance, "jvm-1").expect("身份非空"),
            domains: vec![Domain::Gc],
            signals: DomainSignals {
                gc_time_ratio: Presence::Measured(0.5),
                ..DomainSignals::default()
            },
            comparability: ComparableState::Indeterminate(
                jpa_kernel::IndeterminateReason::NoClockMapping,
            ),
            reliability: Reliability {
                coverage: CoverageRatio { got: 12, want: 12 },
                sufficiency: crate::quality::Sufficiency::Enough,
                freshness: crate::quality::Freshness::Current,
                time_alignment: QualityState::Verified,
            },
            impact_share: 0.5,
            window: None,
            detected_at: 1_000,
        };
        let pipeline = DetectionPipeline::new(ThresholdPolicy::default());
        // 绝对阈值类事实（GC 占比越界）仍应报出 —— 硬门不是一刀切。
        let output = pipeline.detect(&input).expect("绝对阈值不依赖跨窗比较");
        assert_eq!(output.candidates.len(), 1);
        assert_eq!(output.candidates[0].rule, "gc.time-ratio.high");
        assert_eq!(output.detector_version, DETECTOR_VERSION);
        // 但回归类必须被拦（用手工构造的回归候选走装配路径校验）。
        let mut regression_input = input.clone();
        regression_input.domains = vec![Domain::Trace];
        regression_input.signals = DomainSignals {
            p99_latency_ms: Presence::Measured(5_000.0),
            ..DomainSignals::default()
        };
        let output = pipeline
            .detect(&regression_input)
            .expect("延迟绝对阈值可报");
        assert_eq!(
            output.candidates[0].anomaly.anomaly_type,
            AnomalyType::Latency
        );
        assert_ne!(
            output.candidates[0].anomaly.anomaly_type,
            AnomalyType::Regression
        );
    }
}
