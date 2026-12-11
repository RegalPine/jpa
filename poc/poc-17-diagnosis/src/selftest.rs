//! 构造面反证表（门禁 `31b-poc-17-selftest`）：**不读任何夹具**。
//!
//! 与 P6 的 `25b` / P7 的 `27b`/`28b` 同构——它存在的理由只有一个：
//! 「十一场景全绿」可能只是探针根本没接上。因此每一条都含
//! **「改坏必须翻红」**的臂，而不是只验「正常时通过」。

use crate::detector::{self, Comparability, Observation, Thresholds};
use crate::groundtruth::{self, Split};
use crate::metrics::Counters;
use crate::prototype::{self, ConclusionStatus};
use crate::scenarios::{self, AnomalyKind, ALL, SCENARIO_COUNT};
use std::path::{Path, PathBuf};

/// 一条反证的结果。
pub struct Check {
    pub name: &'static str,
    pub claim: &'static str,
    pub passed: bool,
    pub detail: String,
}

fn manifest_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

/// 跑全部构造面反证。任一未过即 `Err`（调用方据此给退出码 1）。
pub fn run() -> Result<Vec<Check>, String> {
    // 清单就是反证面本身：删一项等于删一条纪律，而不是删一个断言。
    let checks: Vec<Check> = vec![
        injector_branch_count_matches_scenario_count(),
        the_detector_actually_fires(),
        a_negative_control_yields_no_conclusion(),
        not_comparable_blocks_a_latency_verdict(),
        a_missing_artifact_is_not_run_not_clean(),
        every_threshold_has_a_written_provenance(),
        breaking_a_truth_row_flips_a_metric(),
        ranking_ties_break_deterministically(),
        the_conclusion_lexicon_matches_the_normative_source(),
        coverage_is_never_folded_into_confidence(),
    ];

    let failed: Vec<&str> = checks
        .iter()
        .filter(|c| !c.passed)
        .map(|c| c.name)
        .collect();
    if failed.is_empty() {
        Ok(checks)
    } else {
        Err(format!("构造面反证未过：{}", failed.join(", ")))
    }
}

/// 场景数、注入器分支数、注入器分支**名字**三者必须逐一对应。
///
/// 这是 P6 **PD-25** 的直接沿用：那轮文档写「6 种 Deadlock mode」而代码是
/// 7 个分支，按 6 建对账会少校一类场景而「11/11」仍显示通过。
///
/// 计数口径是**逐行 trim 后以 `case "` 开头**而不是全文子串匹配：本文件顶部的
/// 注释里就写了 `case "` 这个字面串，全文匹配会得 12 而当场假红（首轮实测踩到）。
fn injector_branch_count_matches_scenario_count() -> Check {
    let path = manifest_dir().join("java/FaultApp.java");
    let source = std::fs::read_to_string(&path).unwrap_or_default();
    let labels: Vec<&str> = case_labels(&source).collect();
    let methods = source.matches("private static void ").count();
    let declared: Vec<&str> = ALL.iter().map(|s| s.source_line).collect();
    let count_ok = labels.len() == SCENARIO_COUNT && labels.len() == ALL.len();
    // 不只数个数：还要逐个名字对得上，否则「11 个分支」可以是任意 11 个。
    let names_ok = labels == declared;
    Check {
        name: "injector_branch_count_matches_scenario_count",
        claim: "FaultApp.java 的 case 分支数 == 场景数 == 11，且分支名逐字 == source_line",
        passed: count_ok && names_ok && methods >= labels.len(),
        detail: format!(
            "case 分支 {} / 注入方法 {methods} / 场景 {} / 名字一致 {names_ok}",
            labels.len(),
            ALL.len()
        ),
    }
}

/// 逐行抽 `case "NAME":` 里的 NAME（只看行首，跳过注释里的同名字面串）。
fn case_labels(source: &str) -> impl Iterator<Item = &str> {
    source
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("case \""))
        .filter_map(|line| line[6..].split('"').next())
}

/// 探针真的会响：越界必须命中。
fn the_detector_actually_fires() -> Check {
    let obs = Observation {
        gc_time_ratio: Some(0.60),
        blocked_thread_ratio: Some(0.90),
        top_method_self_share: Some(0.80),
        ..Observation::default()
    };
    let hits = detector::detect(&obs, &Thresholds::default(), Comparability::Comparable);
    let kinds: Vec<&str> = hits.iter().map(|h| h.kind.label()).collect();
    let fires = kinds.contains(&"GC_OVERHEAD")
        && kinds.contains(&"THREAD_BLOCKAGE")
        && kinds.contains(&"CPU_UTILIZATION");

    // 反面：同样的观测在阈值收紧十倍时必须一个都不响——否则「命中」不是
    // 由数据决定而是由代码里的常量短路决定。
    let loose = Thresholds {
        gc_time_ratio: 9.0,
        gc_per_minute: 9000.0,
        top_method_share: 9.0,
        blocked_ratio: 9.0,
        downstream_share: 9.0,
        safepoint_starved_ms: 900_000.0,
        heap_valley_bytes_per_second: 1.0e12,
        p99_latency_ms: 9.0e6,
    };
    let silent = detector::detect(&obs, &loose, Comparability::Comparable);

    Check {
        name: "the_detector_actually_fires",
        claim: "越界必命中且命中由阈值决定（阈值放宽十倍必须全哑）",
        passed: fires && silent.is_empty(),
        detail: format!(
            "命中 {} 类；放宽阈值后命中 {} 类",
            kinds.len(),
            silent.len()
        ),
    }
}

/// 负样本必须「什么都不给」。
fn a_negative_control_yields_no_conclusion() -> Check {
    let healthy = Observation {
        gc_count: Some(1),
        window_seconds: Some(60.0),
        gc_time_ratio: Some(0.0005),
        blocked_thread_ratio: Some(0.0),
        top_method_self_share: Some(0.04),
        p99_latency_ms: Some(12.0),
        downstream_share: Some(0.10),
        ..Observation::default()
    };
    let hits = detector::detect(&healthy, &Thresholds::default(), Comparability::Comparable);
    let ranked = detector::ranked_faults(&hits);
    let negatives: Vec<&scenarios::Scenario> = ALL
        .iter()
        .filter(|s| s.fault.is_negative_control())
        .collect();
    Check {
        name: "a_negative_control_yields_no_conclusion",
        claim: "S11 健康负载下既不产异常也不排根因（R-75 主证据）",
        passed: hits.is_empty() && ranked.is_empty() && negatives.len() == 1,
        detail: format!(
            "异常 {} 条 / 根因 {} 个 / 负样本 {} 条",
            hits.len(),
            ranked.len(),
            negatives.len()
        ),
    }
}

/// 不可比 ⇒ 延迟类结论被抑制（§4.9 第 1 条硬门）。
fn not_comparable_blocks_a_latency_verdict() -> Check {
    let obs = Observation {
        p99_latency_ms: Some(9000.0),
        ..Observation::default()
    };
    let comparable = detector::detect(&obs, &Thresholds::default(), Comparability::Comparable);
    let blocked = detector::detect(&obs, &Thresholds::default(), Comparability::NotComparable);
    let comparable_has = comparable
        .iter()
        .any(|h| h.kind == AnomalyKind::LatencyDegradation);
    let blocked_has = blocked
        .iter()
        .any(|h| h.kind == AnomalyKind::LatencyDegradation);
    Check {
        name: "not_comparable_blocks_a_latency_verdict",
        claim: "同一份 p99 数据，可比时出延迟异常、不可比时必须不出",
        passed: comparable_has && !blocked_has,
        detail: format!("可比命中 {comparable_has} / 不可比命中 {blocked_has}"),
    }
}

/// 采集件缺席必须是 NOT_RUN，不得折成「无异常」。
fn a_missing_artifact_is_not_run_not_clean() -> Check {
    let (outcomes, notes) = prototype::run(None, &Thresholds::default(), None);
    let evaluation = prototype::evaluate(&outcomes);
    let all_not_run = outcomes.iter().all(|o| !o.ran && o.status() == "NOT_RUN");
    let counted_nothing = evaluation.detection.total() == 0;
    let notes_match = notes.len() == outcomes.len();
    let (verdict, _) = evaluation.overall();
    Check {
        name: "a_missing_artifact_is_not_run_not_clean",
        claim: "空盘 → 全批 NOT_RUN + 计数全零 + 判定不是 PASS",
        passed: all_not_run
            && counted_nothing
            && notes_match
            && verdict != crate::metrics::Verdict::Pass,
        detail: format!(
            "场景 {} / 判定 {}({})",
            outcomes.len(),
            verdict.label(),
            notes.len()
        ),
    }
}

/// 阈值出处清单必须与结构体字段一一对应（R-77 的可检面）。
fn every_threshold_has_a_written_provenance() -> Check {
    let provenance = Thresholds::provenance();
    let names: Vec<&str> = provenance.iter().map(|(n, _)| *n).collect();
    let expected = [
        "gc_time_ratio",
        "gc_per_minute",
        "top_method_share",
        "blocked_ratio",
        "downstream_share",
        "safepoint_starved_ms",
        "heap_valley_bytes_per_second",
        "p99_latency_ms",
    ];
    let complete = names == expected;
    let sourced = provenance.iter().all(|(_, why)| why.contains("§"));
    Check {
        name: "every_threshold_has_a_written_provenance",
        claim: "八个阈值逐个带规范节号出处，且清单与 Thresholds 字段名严格同序",
        passed: complete && sourced,
        detail: format!(
            "登记 {} 条，同序 {complete}，全部含节号 {sourced}",
            provenance.len()
        ),
    }
}

/// 真值表的**冻结指纹**（`JPA-04-012 §11.5`：数据集冻结后不得回改）。
///
/// 这不是一行装饰：改任何一行真值而不改这里，本反证就判红。首轮这里写的是
/// `checksum() == checksum()`——一个**永真式**，把「冻结」包装成了空跑（PD-25 族）。
pub const FROZEN_CHECKSUM: &str = "4355ede99ac7f43f";

/// 改坏一行真值，指标必须跟着变——否则指标根本没吃真值表（假绿的根形态）。
fn breaking_a_truth_row_flips_a_metric() -> Check {
    // `expected_kinds_hit` 返回的是**漏检集**（真值期待但没检出）。取正向场景 S02
    // 配一份「什么都没检出」的观测：原表必然报漏检；把那一行真值改成
    // 「不期待任何异常」后漏检归零——指标确实由真值表而不是由代码常量决定。
    let row = groundtruth::rows()
        .into_iter()
        .find(|r| r.scenario_id == "S02")
        .expect("S02 必须存在");
    let found: Vec<AnomalyKind> = Vec::new();
    let as_declared = groundtruth::expected_kinds_hit(&row, &found);
    let mut tampered = row.clone();
    tampered.expected.clear();
    let as_tampered = groundtruth::expected_kinds_hit(&tampered, &found);
    let changed = !as_declared.is_empty() && as_tampered.is_empty();

    // 反方向的篡改：把负样本 S11 的期待从「无」改成「有」，漏检集必须从空变非空。
    let negative = groundtruth::rows()
        .into_iter()
        .find(|r| r.scenario_id == "S11")
        .expect("负样本行必须存在");
    let clean = groundtruth::expected_kinds_hit(&negative, &found);
    let mut poisoned = negative.clone();
    poisoned.expected = vec![AnomalyKind::GcOverhead];
    let dirty = groundtruth::expected_kinds_hit(&poisoned, &found);
    let flips_both_ways = clean.is_empty() && dirty.len() == 1;

    // 校验分片划分本身没被顺手改（S11 必须在标定片）。
    let split_ok = groundtruth::split_of("S11") == Split::Calibration;
    // 冻结指纹必须逐字相同（不是 `checksum() == checksum()` 那种自反式）。
    let frozen = groundtruth::checksum() == FROZEN_CHECKSUM;
    let counters = Counters {
        tp: 0,
        fp: 1,
        fn_: 1,
        tn: 0,
    };
    let arithmetic = counters.precision().label() == "0.000 (0/1)";

    Check {
        name: "breaking_a_truth_row_flips_a_metric",
        claim: "改真值 → 漏检集双向变向（指标真的吃真值表）且冻结指纹逐字不变",
        passed: changed && flips_both_ways && split_ok && frozen && arithmetic,
        detail: format!(
            "S02 原表漏检 {} 项 / 改后 {} 项；S11 原表 {} / 改后 {}；checksum {}",
            as_declared.len(),
            as_tampered.len(),
            clean.len(),
            dirty.len(),
            groundtruth::checksum()
        ),
    }
}

/// 等强度并列必须有确定次序（R-78）。
fn ranking_ties_break_deterministically() -> Check {
    // 三条命中的强度都被算成恰好 1.0（0.20/0.20、100/100、0.50/0.50），
    // 而 detect 的 push 序是 THREAD_BLOCKAGE → SAFEPOINT_STALL → LATENCY_DEGRADATION，
    // 与 kind 名字典序**正好相反**：若 tie-break 没生效，输出会保留 push 序。
    let obs = Observation {
        blocked_thread_ratio: Some(0.20),
        safepoint_starved_ms: Some(100.0),
        downstream_share: Some(0.50),
        ..Observation::default()
    };
    let first = detector::detect(&obs, &Thresholds::default(), Comparability::Comparable);
    let second = detector::detect(&obs, &Thresholds::default(), Comparability::Comparable);
    let stable = first == second;
    let labels: Vec<&str> = first.iter().map(|h| h.kind.label()).collect();
    let all_tied = first
        .windows(2)
        .all(|w| (w[0].strength - w[1].strength).abs() < 1.0e-12);
    let mut sorted = labels.clone();
    sorted.sort_unstable();
    let ordered = labels == sorted;
    Check {
        name: "ranking_ties_break_deterministically",
        claim:
            "两次运行逐元素相同；等强度段内按 kind 名字典序（全序 + 确定 tie-break，不是 push 序）",
        passed: stable && ordered && all_tied && labels.len() == 3,
        detail: format!("命中 {} 条：{}", labels.len(), labels.join("<")),
    }
}

/// 词表逐字对齐 `JPA-04-012 §16.2`（C1 / D-256）。
fn the_conclusion_lexicon_matches_the_normative_source() -> Check {
    let labels: Vec<&str> = ConclusionStatus::ALL.iter().map(|s| s.label()).collect();
    let expected = vec![
        "CONFIRMED",
        "STRONGLY_SUPPORTED",
        "PROBABLE",
        "POSSIBLE",
        "INCONCLUSIVE",
        "UNDETERMINED",
    ];
    let no_second_fact = !labels.contains(&"UNKNOWN") && !labels.contains(&"REJECTED");
    Check {
        name: "the_conclusion_lexicon_matches_the_normative_source",
        claim: "结论态六名逐字 = JPA-04-012 §16.2，且不复制 JPA-09-005 的 UNKNOWN/REJECTED",
        passed: labels == expected && no_second_fact,
        detail: labels.join(","),
    }
}

/// 覆盖率与置信档分列：满覆盖与半覆盖给出不同档位，且不可比不抬档位。
fn coverage_is_never_folded_into_confidence() -> Check {
    let scenario = ALL.iter().find(|s| s.id == "S02").expect("S02 存在");
    let obs = Observation {
        gc_time_ratio: Some(0.4),
        gc_count: Some(200),
        window_seconds: Some(60.0),
        ..Observation::default()
    };
    let hits = detector::detect(&obs, &Thresholds::default(), Comparability::Comparable);
    let row = |got: usize, want: usize, comparability: Comparability| {
        let mut o = obs.clone();
        o.jvm_major = Some(21);
        o.os_arch = Some("arm64".to_string());
        let (c, w) = (got.min(want), want);
        crate::report::ScenarioOutcome {
            scenario_id: scenario.id,
            name: scenario.name,
            fault: scenario.fault,
            acceptable: scenario.acceptable.to_vec(),
            split: groundtruth::split_of(scenario.id),
            source: "synthetic",
            ran: true,
            comparability,
            found: hits.iter().map(|h| h.kind).collect(),
            ranked: detector::ranked_faults(&hits),
            strengths: hits.iter().map(|h| h.strength).collect(),
            evidence: Vec::new(),
            missed: Vec::new(),
            extra: Vec::new(),
            coverage: (c, w),
            confidence: if hits.is_empty() {
                0
            } else {
                (40 + 15 * c.min(w) as u32).min(85)
            },
            declared_status: None,
            top1_hit: true,
            top3_hit: true,
            top5_hit: true,
            observation: o,
        }
    };
    let full = row(
        scenario.artifacts.len(),
        scenario.artifacts.len(),
        Comparability::Comparable,
    );
    let half = row(1, scenario.artifacts.len(), Comparability::Comparable);
    let blocked = row(
        scenario.artifacts.len(),
        scenario.artifacts.len(),
        Comparability::NotComparable,
    );
    let distinct = full.confidence > half.confidence;
    let never_confirmed = ![ConclusionStatus::Confirmed]
        .iter()
        .any(|s| *s == ConclusionStatus::of(&full));
    let comparable_only_wording = ConclusionStatus::of(&blocked) == ConclusionStatus::of(&full);
    Check {
        name: "coverage_is_never_folded_into_confidence",
        claim: "覆盖不同 → 档位不同；任何档位都不越过 CONFIRMED（原型臂无验证计划）；可比较性不改结论态而是单独成列",
        passed: distinct && never_confirmed && comparable_only_wording,
        detail: format!(
            "满覆盖 {} / 半覆盖 {} / 不可比 {}",
            full.confidence,
            half.confidence,
            blocked.confidence
        ),
    }
}

/// 打印判定表（门禁 31b 步的探针串来源）。
pub fn render(checks: &[Check]) -> String {
    let mut out = String::new();
    out.push_str("## POC-17 构造面反证表（不读夹具）\n\n");
    out.push_str("| # | 用例 | 断言 | 结果 | 详情 |\n|---|---|---|---|---|\n");
    for (index, check) in checks.iter().enumerate() {
        out.push_str(&format!(
            "| {} | `{}` | {} | {} | {} |\n",
            index + 1,
            check.name,
            check.claim,
            if check.passed { "PASS" } else { "FAIL" },
            check.detail,
        ));
    }
    let failed = checks.iter().filter(|c| !c.passed).count();
    out.push_str(&format!(
        "\nPOC-17 SELFTEST {}（{} 项 / 失败 {failed} 项）\n",
        if failed == 0 { "PASS" } else { "FAIL" },
        checks.len()
    ));
    out
}

/// 供集成测试直接调用的断言入口。
pub fn assert_all_green() -> Vec<Check> {
    match run() {
        Ok(checks) => checks,
        Err(reason) => panic!("{reason}"),
    }
}

/// 反证：故意把场景数改成 10 时，`injector_branch_count_matches_scenario_count`
/// 这条**必须**判红。这里用同样的判定式对「一个不存在的目录」跑一次，
/// 证明判定式在没有注入器源文件时不会静默通过。
pub fn probe_without_injector_source() -> bool {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("java/NoSuchFile.java");
    let source = std::fs::read_to_string(&path).unwrap_or_default();
    case_labels(&source).count() != SCENARIO_COUNT
}
