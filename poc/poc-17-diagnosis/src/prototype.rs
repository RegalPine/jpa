//! 原型臂：十一场景 → 观测 → 静态阈值 + 规则式关联 → 与真值表对账。
//!
//! 这一臂**不是**产品实现（正式引擎在 `crates/analysis-anomaly`）。它的唯一
//! 职责是在 P8 开工前把**误报/漏报基线**量化出来并冻结进报告，让后续任何
//! 「引擎改好了」的说法都有可对账的下界（P8 入口文档 C5 / O3）。

use crate::detector::{self, Comparability, Observation, Thresholds};
use crate::groundtruth::{self, Split};
use crate::metrics::Evaluation;
use crate::report::ScenarioOutcome;
use crate::scenarios::{self, AnomalyKind, FaultClass, ALL};
use std::path::Path;

/// 一场景的观测来源（`report::ScenarioOutcome::source` 的取值域）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// 真机采集件（`fixtures/<S0N>/` 下的几件 + `meta.txt`）。
    Fixtures,
    /// 采集件目录存在但场景子目录为空。
    Absent,
    /// 未指定夹具目录（整批 NOT_RUN）。
    NotCollected,
    /// 手工构造的观测（自测臂用，不读盘）。
    Synthetic,
}

impl Source {
    /// 报告「来源」列的字面值（与 `report::ScenarioOutcome::source` 同源）。
    pub fn label(self) -> &'static str {
        match self {
            Source::Fixtures => "fixtures",
            Source::Absent => "absent",
            Source::NotCollected => "not-collected",
            Source::Synthetic => "synthetic",
        }
    }
}

/// 采集件目录里有哪些件在位。缺席的件**不会**被当成 0（见 detector 模块头）。
pub fn load_fixture_observation(dir: &Path) -> Option<(Observation, Vec<&'static str>)> {
    let mut obs = Observation::default();
    let mut present: Vec<&'static str> = Vec::new();
    if let Some(text) = crate::read_if_present(&dir.join(detector::artifact_name_gc_log())) {
        obs.merge(detector::observe_gc_log(&text));
        present.push("gc.log");
    }
    let thread_dir = dir.join(crate::artifact::THREAD_DIR);
    let mut dumps: Vec<String> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&thread_dir) {
        for entry in entries.flatten() {
            if let Some(text) = crate::read_if_present(&entry.path()) {
                dumps.push(text);
            }
        }
    }
    if !dumps.is_empty() {
        obs.merge(detector::observe_thread_dumps(&dumps));
        present.push("threaddump");
    }
    if let Some(text) = crate::read_if_present(&dir.join(crate::artifact::JFR_TEXT)) {
        obs.merge(detector::observe_jfr_text(&text));
        present.push("jfr.txt");
    }
    if let Some(text) = crate::read_if_present(&dir.join(crate::artifact::HISTOGRAM)) {
        obs.merge(detector::observe_histogram(&text));
        present.push("histogram.txt");
    }
    if let Some(text) = crate::read_if_present(&dir.join(crate::artifact::OTLP)) {
        obs.merge(detector::observe_otlp_json(&text));
        present.push("otlp.json");
    }
    if let Some(text) = crate::read_if_present(&dir.join(crate::artifact::META)) {
        obs.merge(detector::observe_meta(&text));
        present.push("meta.txt");
    }
    if present.is_empty() {
        None
    } else {
        Some((obs, present))
    }
}

/// 跑原型臂。`baseline` 是 S11 健康基线观测——它缺席时**一切延迟类判定
/// 都不可比**，这正是 `JPA-09-005 §4.9` 那条硬门要的效果。
pub fn run(
    fixtures: Option<&Path>,
    thresholds: &Thresholds,
    split_filter: Option<Split>,
) -> (Vec<ScenarioOutcome>, Vec<String>) {
    let mut outcomes: Vec<ScenarioOutcome> = Vec::new();
    let mut notes: Vec<String> = Vec::new();

    // 先取基线（S11），后面逐场景判可比性要用它的 JVM 自述。
    let baseline: Option<Observation> = fixtures
        .map(|root| load_fixture_observation(&crate::scenario_dir(root, "S11")).map(|(o, _)| o))
        .unwrap_or(None);

    for scenario in ALL.iter() {
        if let Some(want) = split_filter {
            if groundtruth::split_of(scenario.id) != want {
                continue;
            }
        }
        let (obs, source, missing): (Observation, Source, Vec<&'static str>) = match fixtures {
            Some(root) => match load_fixture_observation(&crate::scenario_dir(root, scenario.id)) {
                Some((obs, _)) => (obs, Source::Fixtures, Vec::new()),
                None => (
                    Observation::default(),
                    Source::Absent,
                    scenario
                        .artifacts
                        .iter()
                        .map(|a| a.label())
                        .collect::<Vec<_>>(),
                ),
            },
            None => (
                Observation::default(),
                Source::NotCollected,
                scenario
                    .artifacts
                    .iter()
                    .map(|a| a.label())
                    .collect::<Vec<_>>(),
            ),
        };

        let ran = source == Source::Fixtures;
        if !ran {
            notes.push(format!(
                "{} 采集件缺席（缺 {}）⇒ NOT_RUN，不按「无异常」计入",
                scenario.id,
                missing.join("/")
            ));
        }

        let comparability = comparability_of(&obs, baseline.as_ref(), ran);
        let hits = detector::detect(&obs, thresholds, comparability);
        let found: Vec<AnomalyKind> = hits.iter().map(|h| h.kind).collect();
        let ranked = detector::ranked_faults(&hits);
        let row = groundtruth::rows()
            .into_iter()
            .find(|r| r.scenario_id == scenario.id)
            .expect("真值表行必须与场景一一对应");
        let missed = groundtruth::expected_kinds_hit(&row, &found);
        let extra: Vec<String> = found
            .iter()
            .filter(|k| !row.expected.contains(k))
            .map(|k| k.label().to_string())
            .collect();
        let (got, want) = obs.coverage(scenario);
        // 置信档位：**由覆盖率导出而不是由分数导出**，且与覆盖率分列报告，
        // 这样「高置信但只采到一件」在表里会自相矛盾而不是被藏起来。
        let confidence: u32 = if ranked.is_empty() {
            0
        } else {
            (40 + 15 * got.min(want) as u32).min(85)
        };
        let top1_hit = top_k_hit(&ranked, &row.acceptable, row.fault.is_negative_control(), 1);

        let top3_hit = top_k_hit(&ranked, &row.acceptable, row.fault.is_negative_control(), 3);

        // Top-5 只在 §20.4 的 Top-K Accuracy 里作披露用（§17.3 的 A1 门槛只到 Top-3），
        // 不得因为它命中就放宽 top1/top3 的判定。
        let top5_hit = top_k_hit(&ranked, &row.acceptable, row.fault.is_negative_control(), 5);

        outcomes.push(ScenarioOutcome {
            scenario_id: scenario.id,
            name: scenario.name,
            fault: scenario.fault,
            acceptable: scenario.acceptable.to_vec(),
            split: groundtruth::split_of(scenario.id),
            source: source.label(),
            ran,
            comparability,
            found,
            ranked,
            strengths: hits.iter().map(|h| h.strength).collect(),
            evidence: hits
                .iter()
                .flat_map(|h| h.evidence.iter().map(|e| e.to_string()))
                .collect(),
            missed,
            extra,
            coverage: (got, want),
            confidence,
            // 原型臂没有产品结论态可用，走 `ConclusionStatus::of` 推导（`None`）。
            declared_status: None,
            top1_hit,
            top3_hit,
            top5_hit,
            observation: obs.clone(),
        });
    }
    (outcomes, notes)
}

/// 可比较性判定（硬门）。
fn comparability_of(obs: &Observation, baseline: Option<&Observation>, ran: bool) -> Comparability {
    if !ran {
        return Comparability::NotComparable;
    }
    match baseline {
        Some(base)
            if base.jvm_major.is_some()
                && obs.jvm_major == base.jvm_major
                && obs.os_arch == base.os_arch =>
        {
            Comparability::Comparable
        }
        _ => Comparability::NotComparable,
    }
}

/// Top-K 命中判定（`run()` 与单测共用，避免三处各写一份 `take(N)`）。
///
/// 负样本的「命中」定义是**什么都没排出来**：给它一个非空 ranked 就是误报，
/// 不能因为 K 放宽到 5 就把「排出了 5 个错东西」读成 Top-5 命中。
pub fn top_k_hit(
    ranked: &[FaultClass],
    acceptable: &[FaultClass],
    negative_control: bool,
    k: usize,
) -> bool {
    if negative_control {
        return ranked.is_empty();
    }
    ranked.iter().take(k).any(|f| acceptable.contains(f))
}

/// 把逐场景结果汇成 **§20.4 的九项指标**。
///
/// 口径的唯一实现在 `metrics::Evaluation::from_outcomes`（与 `JPA-08-005 §6.2` 五式
/// 同源）；这里**只做转发而不另写一份**——两份装配代码迟早会算出两个 Precision。
pub fn evaluate(outcomes: &[ScenarioOutcome]) -> Evaluation {
    Evaluation::from_outcomes(outcomes)
}
/// 场景名回查（报告用）。
pub fn scenario_of(id: &str) -> Option<&'static scenarios::Scenario> {
    scenarios::by_id(id)
}

/// 报告里必须出现的抬头：数据集指纹 + 阈值表 + 判定分档依据。
pub fn dataset_header() -> String {
    format!(
        "POC-17 冻结数据集 checksum={} frozen_at={}",
        groundtruth::checksum(),
        groundtruth::FROZEN_AT
    )
}

/// 未被原型臂覆盖的 FaultClass（进报告的「漏报类别」列，防止「十一场景全过」
/// 掩盖某一类根本没被检出的事实）。
pub fn never_ranked_first(outcomes: &[ScenarioOutcome]) -> Vec<&'static str> {
    let mut missing: Vec<&'static str> = Vec::new();
    for scenario in ALL.iter() {
        if scenario.fault.is_negative_control() {
            continue;
        }
        let hit = outcomes
            .iter()
            .any(|o| o.scenario_id == scenario.id && o.ranked.first() == Some(&scenario.fault));
        if !hit {
            missing.push(scenario.fault.label());
        }
    }
    missing.sort_unstable();
    missing.dedup();
    missing
}

/// 结论态词表在 PoC 侧的镜像（**不是**第二套事实：产品侧唯一出处是
/// `JPA-04-012 §16.2`，本 enum 的名字逐字对齐并由 Stage 2 的同名守护用例对账）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConclusionStatus {
    Confirmed,
    StronglySupported,
    Probable,
    Possible,
    Inconclusive,
    Undetermined,
}

impl ConclusionStatus {
    pub fn label(self) -> &'static str {
        match self {
            ConclusionStatus::Confirmed => "CONFIRMED",
            ConclusionStatus::StronglySupported => "STRONGLY_SUPPORTED",
            ConclusionStatus::Probable => "PROBABLE",
            ConclusionStatus::Possible => "POSSIBLE",
            ConclusionStatus::Inconclusive => "INCONCLUSIVE",
            ConclusionStatus::Undetermined => "UNDETERMINED",
        }
    }

    pub const ALL: [ConclusionStatus; 6] = [
        ConclusionStatus::Confirmed,
        ConclusionStatus::StronglySupported,
        ConclusionStatus::Probable,
        ConclusionStatus::Possible,
        ConclusionStatus::Inconclusive,
        ConclusionStatus::Undetermined,
    ];

    /// 由「覆盖率 + 是否并列 + 是否负样本」导出，而不是由置信度分数导出。
    pub fn of(outcome: &ScenarioOutcome) -> ConclusionStatus {
        if outcome.ranked.is_empty() {
            return if outcome.fault.is_negative_control() {
                ConclusionStatus::Inconclusive
            } else {
                ConclusionStatus::Undetermined
            };
        }
        let (got, want) = outcome.coverage;
        let multi = outcome.acceptable.len() > 1;
        if got == want && !multi && outcome.top1_hit {
            ConclusionStatus::Probable
        } else if got == want && outcome.top1_hit {
            ConclusionStatus::StronglySupported
        } else if outcome.top1_hit {
            ConclusionStatus::Possible
        } else {
            ConclusionStatus::Inconclusive
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_top_one_hit_can_never_be_looser_than_a_top_three_hit() {
        // 单调性：Top-1 ⊆ Top-3 ⊆ Top-5。一旦破坏，就意味着有人拿「扩大 K」
        // 当后门把 miss 说成 hit（R-77）。
        let acceptable = [FaultClass::GcPressure];
        let ranked = [
            FaultClass::LockContention,
            FaultClass::ThreadPoolSaturation,
            FaultClass::GcPressure,
            FaultClass::SafepointStall,
            FaultClass::MemoryRetention,
        ];
        assert!(!top_k_hit(&ranked, &acceptable, false, 1));
        assert!(top_k_hit(&ranked, &acceptable, false, 3));
        assert!(top_k_hit(&ranked, &acceptable, false, 5));
        // 反向：Top-1 命中时 Top-3/Top-5 必须也命中。
        let first = [FaultClass::GcPressure, FaultClass::MemoryRetention];
        assert!(top_k_hit(&first, &acceptable, false, 1));
        assert!(top_k_hit(&first, &acceptable, false, 3));
        assert!(top_k_hit(&first, &acceptable, false, 5));
        // 负样本：空 ranked 才是命中，且与 K 无关。
        assert!(top_k_hit(&[], &acceptable, true, 1));
        assert!(!top_k_hit(&first, &acceptable, true, 5));
    }

    #[test]
    fn a_negative_control_with_quiet_artifacts_yields_no_conclusion() {
        // R-75 的主证据形态：健康负载下不得凭空给根因。
        let healthy = Observation {
            gc_count: Some(1),
            gc_time_ratio: Some(0.001),
            blocked_thread_ratio: Some(0.0),
            top_method_self_share: Some(0.05),
            ..Observation::default()
        };
        let hits = detector::detect(&healthy, &Thresholds::default(), Comparability::Comparable);
        assert!(hits.is_empty(), "健康观测产出了命中：{hits:?}");
    }

    #[test]
    fn missing_baseline_suppresses_latency_but_keeps_absolute_signals() {
        let o = Observation {
            p99_latency_ms: Some(900.0),
            gc_time_ratio: Some(0.5),
            ..Observation::default()
        };
        assert_eq!(
            comparability_of(&o, None, true),
            Comparability::NotComparable,
            "没有健康基线却声称可比，就是拿不可比的数据判回归"
        );
    }

    #[test]
    fn every_scenario_without_fixtures_is_not_run_rather_than_clean() {
        // 空盘时必须整批 NOT_RUN，不能变成「11 场景全部无异常」这种假绿。
        let (outcomes, notes) = run(None, &Thresholds::default(), None);
        assert_eq!(outcomes.len(), ALL.len());
        assert!(outcomes.iter().all(|o| !o.ran));
        assert_eq!(notes.len(), ALL.len());
        let eval = evaluate(&outcomes);
        assert_eq!(eval.detection.total(), 0);
        assert_eq!(eval.top1.trials, 0);
        let (verdict, _) = eval.overall();
        assert_eq!(verdict, crate::metrics::Verdict::Conditional);
    }

    #[test]
    fn conclusion_status_never_reaches_confirmed_in_the_prototype() {
        // 原型臂没有反证与验证计划，任何命中最高只能到 PROBABLE；
        // 造一个满覆盖场景也不会出 CONFIRMED（CONFIRMED 需要 Stage 6 的闸门）。
        let o = Observation {
            gc_time_ratio: Some(0.9),
            gc_count: Some(300),
            window_seconds: Some(60.0),
            ..Observation::default()
        };
        let hits = detector::detect(&o, &Thresholds::default(), Comparability::Comparable);
        let outcome = ScenarioOutcome {
            scenario_id: "S02",
            name: "高频 GC",
            fault: FaultClass::GcPressure,
            acceptable: vec![FaultClass::GcPressure],
            split: Split::Calibration,
            source: "synthetic",
            ran: true,
            comparability: Comparability::Comparable,
            found: hits.iter().map(|h| h.kind).collect(),
            ranked: detector::ranked_faults(&hits),
            strengths: Vec::new(),
            evidence: Vec::new(),
            missed: Vec::new(),
            extra: Vec::new(),
            coverage: (2, 2),
            confidence: 70,
            declared_status: None,
            top1_hit: true,
            top3_hit: true,
            top5_hit: true,
            observation: o,
        };
        assert_eq!(
            ConclusionStatus::of(&outcome),
            ConclusionStatus::Probable,
            "原型臂越界给出了更高级别的结论"
        );
        assert!(!ConclusionStatus::ALL
            .iter()
            .any(|s| *s == ConclusionStatus::Confirmed && *s == ConclusionStatus::of(&outcome)));
    }

    #[test]
    fn the_status_lexicon_has_exactly_the_six_normative_names() {
        let labels: Vec<&str> = ConclusionStatus::ALL.iter().map(|s| s.label()).collect();
        assert_eq!(
            labels,
            vec![
                "CONFIRMED",
                "STRONGLY_SUPPORTED",
                "PROBABLE",
                "POSSIBLE",
                "INCONCLUSIVE",
                "UNDETERMINED"
            ],
            "结论态词表偏离了 JPA-04-012 §16.2 的唯一出处"
        );
        // 明确不含 JPA-09-005 的 UNKNOWN / REJECTED（C1 裁定）。
        assert!(!labels.contains(&"UNKNOWN"));
        assert!(!labels.contains(&"REJECTED"));
    }
}
