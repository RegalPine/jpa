//! 假设比较视图的守护用例（WP-P8-012，`JPA-04-012 §24.3`，台账第 97 行）。
//!
//! 用例名带 `wp_p8_012_` 前缀，供追溯矩阵 §3.9 与文档用例名对账（P8-G）按前缀 grep。

use super::*;
use jpa_domain::finding::{Evidence, EvidenceType};
use jpa_domain::relation::{EntityRef, EntityType};
use jpa_domain::root_cause::{HypothesisFamily, HypothesisOrigin, RootCauseHypothesis};
use jpa_kernel::{EvidenceId, QualityState};

fn target(id: &str) -> EntityRef {
    EntityRef {
        entity_type: EntityType::JvmInstance,
        entity_id: id.to_string(),
        scope: None,
    }
}

fn hypothesis(id: &str, session: Option<&str>, target_id: &str) -> RootCauseHypothesis {
    let mut item = RootCauseHypothesis::new(
        id,
        HypothesisFamily::Jvm,
        "GC Pressure",
        "老年代占用持续上升导致 GC 频次上升",
        target(target_id),
        "堆容量不足 → Full GC 频繁",
        vec!["GC 日志出现连续 Full GC".into()],
        vec!["堆谷底不回升则否定本假设".into()],
        "对比 GC 日志与堆直方图",
        HypothesisOrigin::Rule,
    )
    .expect("§6.6 五条必备约束必须满足");
    item.session_id = session.map(str::to_string);
    item
}

fn evidence(polarity: EvidencePolarity, quality: QualityState) -> Evidence {
    let mut item = Evidence::new(
        EvidenceId::new(),
        EvidenceType::GcEvidence,
        "GC 频次",
        "gc.log:1-200",
    )
    .expect("标题与定位非空");
    item.polarity = polarity;
    item.quality = quality;
    item
}

fn plan(hypothesis_id: &str, cost: &str) -> VerificationPlanRecord {
    VerificationPlanRecord {
        id: VerificationPlanRecord::derived_id(hypothesis_id),
        session_id: "session-1".into(),
        hypothesis_id: hypothesis_id.into(),
        objective: "确认 Full GC 频次与 p99 拐点的对应关系".into(),
        verification_method: "LOG_CORRELATION".into(),
        risk_level: "LOW".into(),
        authorization_status: "PENDING".into(),
        steps: vec!["导出 GC 日志".into(), "对齐 p99 时序".into()],
        expected_observations: vec!["拐点重合".into()],
        rollback: "无副作用".into(),
        cost_estimate: cost.into(),
        plan_status: "DRAFT".into(),
    }
}

/// 一条「什么都没评估」的行（Stage 6 之前的假设就是这个样子）。
fn unassessed(h: &RootCauseHypothesis) -> HypothesisInput<'_> {
    HypothesisInput {
        hypothesis: h,
        temporal: Assessment::NotRecorded,
        mechanism: Assessment::NotRecorded,
        gap_assessed: false,
        plan: None,
    }
}

/// 一条「评估已完成但无计划」的行。
fn assessed(h: &RootCauseHypothesis) -> HypothesisInput<'_> {
    HypothesisInput {
        hypothesis: h,
        temporal: Assessment::Evaluated(1.0),
        mechanism: Assessment::Evaluated(0.5),
        gap_assessed: true,
        plan: None,
    }
}

/// 评估已完成且带计划行的入口（成本列三态由它驱动）。
///
/// 写成 `fn` 而非闭包：闭包不能带显式生命周期参数，而 `HypothesisInput<'a>` 的
/// `hypothesis` 与 `plan` 必须同出一个生命周期。
fn assessed_with<'a>(
    h: &'a RootCauseHypothesis,
    plan: Option<&'a VerificationPlanRecord>,
) -> HypothesisInput<'a> {
    HypothesisInput {
        hypothesis: h,
        temporal: Assessment::Evaluated(1.0),
        mechanism: Assessment::Evaluated(0.5),
        gap_assessed: true,
        plan,
    }
}

fn input<'a>(rows: &'a [HypothesisInput<'a>]) -> ComparisonInput<'a> {
    ComparisonInput { rows }
}

#[test]
fn wp_p8_012_seven_comparison_dimensions_match_the_spec_table_order() {
    // §24.3 表格的行顺序与中文行名逐字钉住：换序等于让报告与规范各行对不上号。
    let names: Vec<&str> = HypothesisDimension::ALL
        .iter()
        .map(|d| d.spec_name())
        .collect();
    assert_eq!(
        names,
        [
            "支持证据",
            "反驳证据",
            "时间兼容性",
            "机制合理性",
            "缺失证据",
            "验证成本",
            "当前状态"
        ]
    );
    let kinds: Vec<&str> = HypothesisDimension::ALL
        .iter()
        .map(|d| d.value_kind())
        .collect();
    assert_eq!(
        kinds,
        [
            "数量与质量",
            "数量与质量",
            "评估结果",
            "评估结果",
            "具体内容",
            "预计成本",
            "状态"
        ],
        "值列种类抄错，表就会用错的判据去核对"
    );
    // 表头 = 行标识 + 七维，顺序一致。
    assert_eq!(
        HypothesisComparisonTable::header(),
        vec![
            "假设",
            "支持证据",
            "反驳证据",
            "时间兼容性",
            "机制合理性",
            "缺失证据",
            "验证成本",
            "当前状态"
        ]
    );
    // 标签互不重复且与 domain 的差异轴不撞名（两套「维度」混用是本模块最容易的错报路径）。
    let mut labels: Vec<&str> = HypothesisDimension::ALL.iter().map(|d| d.label()).collect();
    labels.sort_unstable();
    labels.dedup();
    assert_eq!(labels.len(), 7);
    for label in labels {
        assert!(
            !jpa_domain::profile::ComparisonDimension::ALL
                .iter()
                .any(|axis| axis.label() == label),
            "{label} 与可比性差异轴撞名，两个概念会在报告里混淆"
        );
    }
}

#[test]
fn wp_p8_012_unassessed_dimension_never_renders_as_zero() {
    // 本模块的核心硬门：未评估 ≠ 评估为 0。写成 0 会让读者读成「时间上完全不相容」。
    assert_eq!(Assessment::NotRecorded.render(), "UNKNOWN");
    assert_eq!(Assessment::Evaluated(0.0).render(), "0.00");
    assert_eq!(Assessment::Evaluated(0.83).render(), "0.83");
    assert_eq!(Assessment::NotRecorded.score(), None);
    assert!(Assessment::Evaluated(0.0).is_recorded());
    // 越界分值不静默夹进渲染串以外的通道：score 保留原值，只有渲染做显示钳制。
    assert_eq!(Assessment::Evaluated(1.5).render(), "1.00");
    assert_eq!(Assessment::Evaluated(1.5).score(), Some(1.5));

    let mut h1 = hypothesis("hyp-1", Some("session-1"), "jvm-a");
    let mut h2 = hypothesis("hyp-2", Some("session-1"), "jvm-a");
    h1.status = HypothesisStatus::Generated;
    h2.status = HypothesisStatus::UnderEvaluation;
    let rows = [
        unassessed(&h1),
        HypothesisInput {
            hypothesis: &h2,
            temporal: Assessment::Evaluated(0.0),
            mechanism: Assessment::Evaluated(0.0),
            gap_assessed: false,
            plan: None,
        },
    ];
    let table = build_comparison(&input(&rows))
        .table()
        .expect("同会话应出表")
        .clone();
    let unrecorded = table.find("hyp-1").unwrap().unrecorded_dimensions();
    assert_eq!(
        unrecorded,
        vec![
            HypothesisDimension::TemporalCompatibility,
            HypothesisDimension::MechanismPlausibility,
            HypothesisDimension::MissingEvidence,
        ],
        "未评估的维度必须逐个点名，否则整表看起来是填满的"
    );
    // 已评估为 0.0 的那一行不能出现在未填清单里。
    assert!(table
        .find("hyp-2")
        .unwrap()
        .unrecorded_dimensions()
        .iter()
        .all(|d| *d != HypothesisDimension::TemporalCompatibility));
    assert_eq!(
        table
            .find("hyp-2")
            .unwrap()
            .cell(HypothesisDimension::TemporalCompatibility),
        "0.00"
    );
    assert_eq!(
        table
            .find("hyp-1")
            .unwrap()
            .cell(HypothesisDimension::TemporalCompatibility),
        "UNKNOWN"
    );
}

#[test]
fn wp_p8_012_missing_evidence_distinguishes_none_from_unassessed() {
    // 「已评估且无缺口」与「没评估过」在 §24.3 的同一列里，撞成同一个字符串就废了这列。
    assert_eq!(MissingEvidence::NoneRecorded.render(), "无（已评估）");
    assert_eq!(MissingEvidence::NotAssessed.render(), "UNKNOWN");
    assert_eq!(MissingEvidence::NoneRecorded.len(), Some(0));
    assert_eq!(MissingEvidence::NotAssessed.len(), None);
    assert!(MissingEvidence::NoneRecorded.is_empty());
    assert!(!MissingEvidence::NotAssessed.is_empty());
    assert!(!MissingEvidence::NotAssessed.is_assessed());
    // 未评估时即使字段里有内容也不当作缺口清单渲染？——不，未评估优先，因为缺口分析
    // 的结论才是这一列的语义；裸字段可能来自假设生成期的初稿。
    let raw = vec!["缺少 safepoint 日志".to_string()];
    assert_eq!(
        MissingEvidence::from_hypothesis(&raw, false),
        MissingEvidence::NotAssessed
    );
    assert_eq!(
        MissingEvidence::from_hypothesis(&raw, true),
        MissingEvidence::Listed(raw.clone())
    );
    assert_eq!(
        MissingEvidence::from_hypothesis(&[], true),
        MissingEvidence::NoneRecorded
    );
    assert_eq!(
        MissingEvidence::Listed(vec!["a".into(), "b".into()]).render(),
        "a；b"
    );
}

#[test]
fn wp_p8_012_neutral_evidence_does_not_inflate_the_support_count() {
    // §8.3 已判定中性证据「不支持本假设」，渲染层按数组长度计数就是替它升格成背书。
    let support = EvidenceTally::tally(
        &[
            evidence(EvidencePolarity::Supporting, QualityState::Verified),
            evidence(EvidencePolarity::Supporting, QualityState::Observed),
            evidence(EvidencePolarity::Neutral, QualityState::Verified),
            evidence(EvidencePolarity::Unknown, QualityState::Observed),
        ],
        EvidencePolarity::Supporting,
    );
    assert_eq!(support.count(), 2, "中性与未记录极性不得计入支持数量");
    assert_eq!(support.off_polarity(), 2);
    assert_eq!(support.of_quality(QualityState::Verified), 1);
    assert_eq!(support.of_quality(QualityState::Observed), 1);
    assert_eq!(support.best_quality(), QualityState::Verified);
    assert_eq!(support.unrecorded_quality(), 0);
    // 极性不符的条数必须跟着渲染：数量列只显示「2 条」会抹掉「清单里还有 2 条不算数」
    // 这一层信息，而那一层正是 §8.3 极性判定的落点。
    assert_eq!(support.render(), "2 条（OBSERVED×1 VERIFIED×1 极性不符×2）");

    let empty = EvidenceTally::tally(&[], EvidencePolarity::Supporting);
    assert_eq!(empty.count(), 0);
    assert_eq!(empty.render(), "0");
    assert_eq!(empty.best_quality(), QualityState::Unknown);

    let all_neutral = EvidenceTally::tally(
        &[evidence(EvidencePolarity::Neutral, QualityState::Verified)],
        EvidencePolarity::Supporting,
    );
    assert_eq!(all_neutral.count(), 0);
    assert_eq!(
        all_neutral.render(),
        "0（另有 1 条极性不符，未计入）",
        "全清单都是中性时必须仍可读出，否则等于把矛盾藏起来"
    );

    // 质量未记录要单列：它是数据缺口，不是质量差。
    let sloppy = EvidenceTally::tally(
        &[evidence(
            EvidencePolarity::Supporting,
            QualityState::Unknown,
        )],
        EvidencePolarity::Supporting,
    );
    assert_eq!(sloppy.count(), 1);
    assert_eq!(sloppy.unrecorded_quality(), 1);
    assert_eq!(sloppy.render(), "1 条（UNKNOWN×1）");
}

#[test]
fn wp_p8_012_cross_session_comparison_is_refused_not_merged() {
    let a = hypothesis("hyp-1", Some("session-1"), "jvm-a");
    let b = hypothesis("hyp-2", Some("session-2"), "jvm-a");
    let rows = [
        HypothesisInput {
            hypothesis: &a,
            temporal: Assessment::NotRecorded,
            mechanism: Assessment::NotRecorded,
            gap_assessed: false,
            plan: None,
        },
        HypothesisInput {
            hypothesis: &b,
            temporal: Assessment::NotRecorded,
            mechanism: Assessment::NotRecorded,
            gap_assessed: false,
            plan: None,
        },
    ];
    let outcome = build_comparison(&input(&rows));
    assert_eq!(
        outcome,
        ComparisonOutcome::Refused(ComparisonRefusal::CrossSession {
            sessions: vec!["session-1".to_string(), "session-2".to_string()]
        }),
        "跨会话合并成同表 = 把两次诊断的证据算成同一次的支持强度"
    );
    assert_eq!(outcome.table().err().unwrap().tag(), "CROSS_SESSION");
    assert_eq!(
        outcome.table().err().unwrap().explain(),
        "假设分属不同诊断会话（session-1 / session-2），比较表拒绝合并"
    );
    // 会话号乱序输入也要得到有序清单，否则拒绝原因本身不可 diff。
    let rows_swapped = [rows[1], rows[0]];
    match build_comparison(&input(&rows_swapped)) {
        ComparisonOutcome::Refused(ComparisonRefusal::CrossSession { sessions }) => {
            assert_eq!(
                sessions,
                vec!["session-1".to_string(), "session-2".to_string()]
            );
        }
        other => panic!("乱序输入得到 {other:?}"),
    }
}

#[test]
fn wp_p8_012_unrecorded_session_is_reported_as_unrecorded_not_cross_session() {
    // 「无法判断是否同会话」与「已知跨会话」是两种处置：前者要去补 session_id。
    let a = hypothesis("hyp-1", Some("session-1"), "jvm-a");
    let b = hypothesis("hyp-2", None, "jvm-a");
    let outcome = build_comparison(&input(&[unassessed(&a), unassessed(&b)]));
    assert_eq!(
        outcome,
        ComparisonOutcome::Refused(ComparisonRefusal::SessionUnrecorded {
            hypothesis_id: "hyp-2".into()
        })
    );
    assert_eq!(
        outcome.table().err().unwrap().explain(),
        "假设 hyp-2 未记录所属诊断会话，无法确认比较语境"
    );
}

#[test]
fn wp_p8_012_cross_target_and_single_hypothesis_are_refused() {
    let a = hypothesis("hyp-1", Some("session-1"), "jvm-a");
    let b = hypothesis("hyp-2", Some("session-1"), "jvm-b");
    assert_eq!(
        build_comparison(&input(&[assessed(&a), assessed(&b)])),
        ComparisonOutcome::Refused(ComparisonRefusal::CrossTarget {
            targets: vec!["jvm-a".into(), "jvm-b".into()]
        }),
        "§12 的竞争性假设针对同一观测对象，跨目标比较没有竞争关系"
    );
    // 单条不构成比较；空输入同样拒绝而不是出一张空表。
    assert_eq!(
        build_comparison(&input(&[assessed(&a)])),
        ComparisonOutcome::Refused(ComparisonRefusal::FewerThanTwo(1))
    );
    assert_eq!(
        build_comparison(&input(&[])),
        ComparisonOutcome::Refused(ComparisonRefusal::FewerThanTwo(0))
    );
}

#[test]
fn wp_p8_012_row_order_is_independent_of_input_order() {
    // 归档要求：同一份数据的两次渲染逐字节一致。
    let c = hypothesis("hyp-c", Some("session-1"), "jvm-a");
    let a = hypothesis("hyp-a", Some("session-1"), "jvm-a");
    let b = hypothesis("hyp-b", Some("session-1"), "jvm-a");
    let forward = build_comparison(&input(&[assessed(&c), assessed(&a), assessed(&b)]))
        .table()
        .expect("同会话同目标应出表")
        .clone();
    let backward = build_comparison(&input(&[assessed(&b), assessed(&c), assessed(&a)]))
        .table()
        .expect("同会话同目标应出表")
        .clone();
    assert_eq!(forward, backward, "行序随输入变化 ⇒ 两次运行画出不同的表");
    let ids: Vec<&str> = forward
        .rows()
        .iter()
        .map(|r| r.hypothesis_id.as_str())
        .collect();
    assert_eq!(ids, ["hyp-a", "hyp-b", "hyp-c"]);
    assert_eq!(forward.session_id(), "session-1");
    // 每行七格与维度顺序一致，且状态取 domain 词表而不是本模块另建一套。
    let row = forward.find("hyp-a").unwrap();
    assert_eq!(row.cells().len(), 7);
    assert_eq!(row.cells()[6], "GENERATED");
    assert_eq!(row.cells()[5], "计划未生成");
}

#[test]
fn wp_p8_012_absent_plan_and_absent_cost_are_different_states() {
    // 「还没生成计划」是流程阶段，「计划有但成本没填」是数据缺口，二者补救动作相反。
    let a = hypothesis("hyp-a", Some("session-1"), "jvm-a");
    let b = hypothesis("hyp-b", Some("session-1"), "jvm-a");
    let blank = plan("hyp-b", "   ");
    let table = build_comparison(&input(&[
        assessed_with(&a, None),
        assessed_with(&b, Some(&blank)),
    ]))
    .table()
    .expect("同会话应出表")
    .clone();
    assert_eq!(
        table
            .find("hyp-a")
            .unwrap()
            .cell(HypothesisDimension::VerificationCost),
        "计划未生成"
    );
    assert_eq!(
        table
            .find("hyp-b")
            .unwrap()
            .cell(HypothesisDimension::VerificationCost),
        "UNKNOWN"
    );
    assert!(table
        .find("hyp-b")
        .unwrap()
        .unrecorded_dimensions()
        .contains(&HypothesisDimension::VerificationCost));
    assert!(!table
        .find("hyp-a")
        .unwrap()
        .unrecorded_dimensions()
        .contains(&HypothesisDimension::VerificationCost));
    // 成本已填时三维齐全出列，供 §14 授权判断直接引用。
    let filled = plan("hyp-b", "约 5 分钟，需 heap dump 授权");
    assert_eq!(
        VerificationCost::from_plan(Some(&filled)),
        VerificationCost::Planned(VerificationCostView {
            plan_id: filled.id.clone(),
            method: "LOG_CORRELATION".into(),
            risk_level: "LOW".into(),
            cost_estimate: "约 5 分钟，需 heap dump 授权".into(),
        })
    );
    assert_eq!(
        VerificationCost::from_plan(Some(&filled)).render(),
        "LOG_CORRELATION｜风险 LOW｜约 5 分钟，需 heap dump 授权"
    );
    assert_eq!(
        VerificationCost::from_plan(None),
        VerificationCost::Unplanned
    );
}

#[test]
fn wp_p8_012_unrecorded_histogram_exposes_an_all_empty_column() {
    // 一列全 UNKNOWN 的表和满的表在视觉上一整齐，必须有个机器可查的披露面。
    let a = hypothesis("hyp-a", Some("session-1"), "jvm-a");
    let b = hypothesis("hyp-b", Some("session-1"), "jvm-a");
    let table = build_comparison(&input(&[unassessed(&a), unassessed(&b)]))
        .table()
        .expect("同会话应出表")
        .clone();
    let hist = table.unrecorded_histogram();
    assert_eq!(hist.get("TEMPORAL_COMPATIBILITY"), Some(&2));
    assert_eq!(hist.get("MECHANISM_PLAUSIBILITY"), Some(&2));
    assert_eq!(hist.get("MISSING_EVIDENCE"), Some(&2));
    // 计划未生成属阶段而非未记录，不进这张表——否则会混淆两种补救动作。
    assert_eq!(hist.get("VERIFICATION_COST"), None);
    assert_eq!(hist.len(), 3);
}

#[test]
fn wp_p8_012_quality_distribution_is_taken_from_the_kernel_vocabulary() {
    // 不建第二套分级：质量档取值域必须与 `kernel::QualityState::ALL` 逐字一致。
    assert_eq!(QualityState::ALL.len(), 7);
    for state in QualityState::ALL {
        let tally = EvidenceTally::tally(
            &[evidence(EvidencePolarity::Supporting, state)],
            EvidencePolarity::Supporting,
        );
        assert_eq!(tally.of_quality(state), 1, "{} 没落到分布里", state.label());
        assert_eq!(tally.count(), 1);
    }
    // 反驳清单按 CONTRADICTING 计，Supporting 条目反向落进 off_polarity。
    let refute = EvidenceTally::tally(
        &[
            evidence(EvidencePolarity::Contradicting, QualityState::Observed),
            evidence(EvidencePolarity::Supporting, QualityState::Verified),
        ],
        EvidencePolarity::Contradicting,
    );
    assert_eq!(refute.count(), 1);
    assert_eq!(refute.off_polarity(), 1);
    assert_eq!(refute.best_quality(), QualityState::Observed);
}
