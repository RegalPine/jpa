//! 证据图谱的守护用例（WP-P8-012，`JPA-04-012 §24.2` + `§24.5`，台账第 97 行）。
//!
//! 用例名一律带 `wp_p8_012_` 前缀：追溯矩阵 §3.9 与文档用例名对账（P8-G）都按这个
//! 前缀 grep，改名等于让门禁空转。

use super::*;
use jpa_domain::anomaly::{
    AnomalyCandidate, AnomalyLifecycle, AnomalyType, CoverageRatio, DetectionQuality,
    ExpectedRange, ExpectedSource, PerformanceAnomaly,
};
use jpa_domain::ids::MetricId;
use jpa_domain::quality::Presence;
use jpa_domain::relation::{EntityRef, EntityType};
use jpa_domain::root_cause::{
    ConclusionStatus, HypothesisFamily, HypothesisOrigin, RootCauseConclusion, ValidityScope,
};
use jpa_domain::temporal::{BoundaryType, ComparableState, ObservationWindow};
use jpa_kernel::{Confidence, EvidenceId, Severity, Timestamp};

const T0: i64 = 1_700_000_000_000;

fn ts(millis: i64) -> Timestamp {
    Timestamp::from_unix_millis(millis)
}

fn target(id: &str) -> EntityRef {
    EntityRef {
        entity_type: EntityType::JvmInstance,
        entity_id: id.to_string(),
        scope: None,
    }
}

fn window() -> ObservationWindow {
    ObservationWindow {
        start: ts(T0),
        end: ts(T0 + 60_000),
        boundaries: BoundaryType::ClosedClosed,
        alignment_reference: None,
    }
}

fn quality() -> DetectionQuality {
    DetectionQuality {
        input_coverage: CoverageRatio { got: 6, want: 8 },
        sample_count: 120,
        missing_permille: 63,
        baseline_quality: QualityState::Verified,
        time_alignment: QualityState::Observed,
        model_confidence: Confidence::ZERO,
        limitation: "只在 60 s 观测窗上成立".into(),
    }
}

fn anomaly(id: &str, target_id: &str) -> AnomalyCandidate {
    let anomaly = PerformanceAnomaly {
        id: id.to_string(),
        anomaly_type: AnomalyType::Metric,
        target: target(target_id),
        metrics: vec![MetricId::new()],
        window: window(),
        comparability: ComparableState::Direct,
        observed: 60.0,
        expected: ExpectedRange {
            low: Presence::measured(10.0),
            high: Presence::measured(50.0),
            source: ExpectedSource::RollingBaseline,
        },
        deviation_permille: 200,
        severity: Severity::High,
        confidence: Confidence::ZERO,
        evidence: Vec::new(),
        lifecycle: AnomalyLifecycle::just_detected(T0),
        detector_version: "detector/v1".into(),
        quality: quality(),
    };
    // `AnomalyCandidate` 在 domain 侧没有构造函数（§18.2 由流水线产出），测试自己包一层。
    AnomalyCandidate {
        detector: "static-threshold".into(),
        rule: "gc.time-ratio.high".into(),
        anomaly,
        strength_permille: 1_000,
        finding_ref: None,
    }
}

fn evidence(title: &str, polarity: EvidencePolarity) -> Evidence {
    let mut item = Evidence::new(
        EvidenceId::new(),
        jpa_domain::finding::EvidenceType::GcEvidence,
        title,
        "gc.log:1-200",
    )
    .expect("标题与定位非空");
    item.polarity = polarity;
    item.observation_time = Some(window());
    item
}

fn hypothesis(id: &str, target_id: &str) -> RootCauseHypothesis {
    RootCauseHypothesis::new(
        id,
        HypothesisFamily::Jvm,
        "GC Pressure",
        "老年代占用持续上升导致 GC 频次上升",
        target(target_id),
        "Full GC 每次回收量递减",
        vec!["GC 日志出现连续 Full GC".into()],
        vec!["堆谷底不回升则否定本假设".into()],
        "对比 GC 日志与堆直方图",
        HypothesisOrigin::Rule,
    )
    .expect("§6.6 五条必备约束必须满足")
}

fn conclusion(id: &str, cause: &RootCauseHypothesis) -> RootCauseConclusion {
    RootCauseConclusion {
        id: id.to_string(),
        session_id: "session-1".into(),
        problem_statement: "p99 在 14:00 之后翻倍".into(),
        primary_cause: Some(cause.clone()),
        contributing: Vec::new(),
        affected_scope: vec![target("jvm-p8-1")],
        causal_mechanism: "堆容量不足 → Full GC 频繁 → 停顿叠加".into(),
        supporting: Vec::new(),
        contradicting: Vec::new(),
        verification_result_ids: vec!["verify-1".into()],
        confidence: Confidence::ZERO,
        status: ConclusionStatus::Probable,
        limitations: Vec::new(),
        validity: ValidityScope {
            jvm_instance: jpa_domain::root_cause::ScopeSlot::Stated("jvm-p8-1".into()),
            application_version: jpa_domain::root_cause::ScopeSlot::Unstated,
            jdk_version: jpa_domain::root_cause::ScopeSlot::Unstated,
            environment: jpa_domain::root_cause::ScopeSlot::Unstated,
            workload: jpa_domain::root_cause::ScopeSlot::Unstated,
            time_range: Some(window()),
        },
        concluded_at: ts(T0 + 90_000),
        inconclusive_reason: None,
        coverage: CoverageRatio { got: 6, want: 8 },
        weakest_evidence_quality: QualityState::Observed,
    }
}

fn relation(
    hypothesis_id: &str,
    evidence_id: &str,
    kind: EvidenceRelationKind,
) -> EvidenceRelation {
    EvidenceRelation {
        id: EvidenceRelation::derived_id(hypothesis_id, evidence_id, kind),
        hypothesis_id: hypothesis_id.to_string(),
        evidence_id: evidence_id.to_string(),
        kind,
        quality: QualityState::Verified,
        explanation: "GC 日志里 Full GC 频次与 p99 拐点重合".into(),
    }
}

/// 一份覆盖七类节点的完整输入。
fn full_input<'a>(
    hypotheses: &'a [RootCauseHypothesis],
    anomalies: &'a [AnomalyCandidate],
    relations: &'a [EvidenceRelation],
    conclusions: &'a [RootCauseConclusion],
    verifications: &'a [VerificationOutcome<'a>],
) -> DiagnosisGraphInput<'a> {
    DiagnosisGraphInput {
        problem: Some(("p1", "14:00 后 p99 翻倍")),
        anomalies,
        hypotheses,
        relations,
        conclusions,
        verifications,
    }
}

#[test]
fn wp_p8_012_seven_node_kinds_and_five_edge_kinds_match_the_spec_listing() {
    // §24.2 的列举顺序与中文项逐字钉住：改顺序或改名会让「报告与规范逐条对账」失效。
    let node_names: Vec<&str> = EvidenceNodeKind::ALL
        .iter()
        .map(|k| k.spec_name())
        .collect();
    assert_eq!(
        node_names,
        [
            "问题症状",
            "异常事件",
            "假设",
            "证据",
            "因果候选",
            "验证结果",
            "结论"
        ]
    );
    let edge_names: Vec<&str> = EvidenceEdgeKind::ALL
        .iter()
        .map(|k| k.spec_name())
        .collect();
    assert_eq!(edge_names, ["支持", "反驳", "相关", "派生", "验证"]);
    // 标签与前缀各自唯一：前缀撞号会让两类节点在图上合并成一个。
    let mut prefixes: Vec<&str> = EvidenceNodeKind::ALL
        .iter()
        .map(|k| k.id_prefix())
        .collect();
    prefixes.sort_unstable();
    prefixes.dedup();
    assert_eq!(
        prefixes.len(),
        EvidenceNodeKind::ALL.len(),
        "节点 ID 前缀必须互不相同"
    );
    let mut labels: Vec<&str> = EvidenceEdgeKind::ALL.iter().map(|k| k.label()).collect();
    labels.sort_unstable();
    labels.dedup();
    assert_eq!(labels.len(), 5, "边型标签不得重复");
}

#[test]
fn wp_p8_012_all_seven_relation_kinds_have_a_place_on_the_graph() {
    // D-290 的核心断言：§7.7 七类关系每一类要么成边、要么成注记，**没有第三条出路**。
    assert_eq!(EvidenceRelationKind::ALL.len(), 7);
    assert_eq!(EvidenceEdgeKind::RELATIONS_WITHOUT_EDGE.len(), 3);
    let mut edge_slots = 0;
    for kind in EvidenceRelationKind::ALL {
        match EvidenceEdgeKind::placement_of(kind) {
            RelationPlacement::Edge(_) => edge_slots += 1,
            RelationPlacement::Annotation => {
                assert!(
                    EvidenceEdgeKind::RELATIONS_WITHOUT_EDGE.contains(&kind),
                    "{kind:?} 被判为注记却不在承认清单里：它会静默消失"
                );
            }
        }
    }
    assert_eq!(
        edge_slots, 4,
        "五型边里由关系表落成的是四类（验证边另有来源）"
    );
}

#[test]
fn wp_p8_012_every_edge_kind_has_allowed_pairs_and_pairs_are_unambiguous() {
    // 全覆盖：每种边型至少有一个合法端点对，否则该型在图上永不可见（装饰）。
    for kind in EvidenceEdgeKind::ALL {
        assert!(
            allowed_pairs().iter().any(|(k, _, _)| *k == kind),
            "{} 没有任何合法端点，等于 §24.2 的五型少了一型",
            kind.spec_name()
        );
    }
    // 表身无重复三元组：重复行本身没有信息，却会让 `validate()` 的判据变成「命中任意
    // 一行」这种数得清但说不明的形式。
    let mut triples: Vec<(u8, u8, u8)> = allowed_pairs()
        .iter()
        .map(|(k, f, t)| (kind_index(*k), node_index(*f), node_index(*t)))
        .collect();
    let n = triples.len();
    triples.sort_unstable();
    triples.dedup();
    assert_eq!(triples.len(), n, "端点表出现重复行");
    // 方向无歧义：**同型**边的 A→B 与 B→A 不能同时合法，否则箭头不再承载语义
    // （对称型除外——§24.2 里只有「相关」是对称关系，它按端点字典序归一化存储）。
    for (kind, from, to) in allowed_pairs() {
        if kind.is_symmetric() {
            continue;
        }
        assert!(
            !allowed_pairs()
                .iter()
                .any(|(k, f, t)| *k == *kind && *f == *to && *t == *from),
            "{kind:?} 同时允许 {from:?}→{to:?} 与 {to:?}→{from:?}：箭头方向不再说明任何事"
        );
    }
}

fn kind_index(kind: EvidenceEdgeKind) -> u8 {
    EvidenceEdgeKind::ALL
        .iter()
        .position(|k| *k == kind)
        .expect("五型清单必须覆盖自身") as u8
}

fn node_index(kind: EvidenceNodeKind) -> u8 {
    EvidenceNodeKind::ALL
        .iter()
        .position(|k| *k == kind)
        .expect("七类清单必须覆盖自身") as u8
}

#[test]
fn wp_p8_012_field_evidence_is_filtered_by_polarity_before_it_becomes_an_edge() {
    // §8.3 的极性判定优先于「它躺在哪个字段里」：中性证据混进 supporting 只能成为注记，
    // 不能成为一条支持边——否则图谱会比比较表乐观，而 §24.1 把两块并列就是为了让读者互查。
    let neutral = evidence("GC 频次", EvidencePolarity::Neutral);
    let raw = neutral.evidence_id.to_string();
    let mut h = hypothesis("hyp-1", "jvm-p8-1");
    h.supporting = vec![neutral.clone()];
    h.contradicting = vec![neutral];
    let graph = EvidenceGraph::build(&full_input(std::slice::from_ref(&h), &[], &[], &[], &[]));
    assert_eq!(graph.edge_count_of(EvidenceEdgeKind::Supports), 0);
    assert_eq!(graph.edge_count_of(EvidenceEdgeKind::Refutes), 0);
    // 节点仍在图上：「这条证据被声明过」是事实，不许因为不算数就抹掉。
    assert!(graph
        .node(&node_id(EvidenceNodeKind::Evidence, &raw))
        .is_some());
    let off: Vec<&RelationAnnotation> = graph
        .annotations()
        .iter()
        .filter(|a| {
            matches!(
                a.source,
                AnnotationSource::OffPolarity(EvidencePolarity::Neutral)
            )
        })
        .collect();
    // 两条而不是合并成一条：同一条证据被**分别**声明进了支持清单与反驳清单，两次声明
    // 都是事实。合并会丢掉「它出现在两个互斥清单里」这一层，而那正是要暴露的东西。
    assert_eq!(off.len(), 2, "{:?}", graph.annotations());
    assert_ne!(off[0].explanation, off[1].explanation);
    let ev_node = node_id(EvidenceNodeKind::Evidence, &raw);
    assert!(off.iter().all(|a| a.counterpart == ev_node));
    // 极性相符时照旧成边：证明判的是组合而不是一律不画。
    let mut with_support = hypothesis("hyp-2", "jvm-p8-1");
    with_support.supporting = vec![evidence("GC 频次", EvidencePolarity::Supporting)];
    let drawn = EvidenceGraph::build(&full_input(
        std::slice::from_ref(&with_support),
        &[],
        &[],
        &[],
        &[],
    ));
    assert_eq!(drawn.edge_count_of(EvidenceEdgeKind::Supports), 1);
    assert!(drawn
        .annotations()
        .iter()
        .all(|a| !matches!(a.source, AnnotationSource::OffPolarity(_))));
}

#[test]
fn wp_p8_012_two_sources_must_not_disagree_about_one_evidence_polarity() {
    // 字段清单与 §7.7 关系表是两个独立来源。同一对 (证据, 假设) 被两边分别判成支持与
    // 反驳时必须点名：图上并排两条相反的线，读者会读成「证据冲突」（§16.2 的
    // INCONCLUSIVE），而事实是数据自相矛盾，要回 §8.3 重判。本层只点名、不替读者择一。
    let supporting = evidence("GC 频次", EvidencePolarity::Supporting);
    let raw = supporting.evidence_id.to_string();
    let mut h = hypothesis("hyp-1", "jvm-p8-1");
    h.supporting = vec![supporting];
    let relations = [relation("hyp-1", &raw, EvidenceRelationKind::Contradicts)];
    let graph = EvidenceGraph::build(&full_input(
        std::slice::from_ref(&h),
        &[],
        &relations,
        &[],
        &[],
    ));
    assert_eq!(graph.edge_count_of(EvidenceEdgeKind::Supports), 1);
    assert_eq!(graph.edge_count_of(EvidenceEdgeKind::Refutes), 1);
    assert_eq!(
        graph.contradictory_pairs(),
        vec![(
            node_id(EvidenceNodeKind::Evidence, &raw),
            node_id(EvidenceNodeKind::Hypothesis, "hyp-1")
        )],
        "两个来源对同一条证据打了相反极性却不被点出来，等于把矛盾藏进图里"
    );
    // 只有单一来源时不得误报。
    let clean = EvidenceGraph::build(&full_input(std::slice::from_ref(&h), &[], &[], &[], &[]));
    assert!(
        clean.contradictory_pairs().is_empty(),
        "{:?}",
        clean.contradictory_pairs()
    );
}

#[test]
fn wp_p8_012_neutral_and_unrecorded_polarity_never_count_as_support() {
    // 反证：图上给「中性/未记录」的证据连了支持边，必须被 `polarity_conflicts` 点名。
    let mut supporting = evidence("GC 频次", EvidencePolarity::Supporting);
    supporting.polarity = EvidencePolarity::Supporting;
    let hyp = hypothesis("hyp-1", "jvm-p8-1");
    let mut with_support = hyp.clone();
    with_support.supporting = vec![supporting.clone()];
    let graph = EvidenceGraph::build(&full_input(
        std::slice::from_ref(&with_support),
        &[],
        &[],
        &[],
        &[],
    ));
    let raw = supporting.evidence_id.to_string();
    assert_eq!(graph.edge_count_of(EvidenceEdgeKind::Supports), 1);
    // 声明为中性 ⇒ 与图上「支持」打架
    assert_eq!(
        graph.polarity_conflicts(&[(&raw, EvidencePolarity::Neutral)]),
        vec![format!("ev:{raw}: 声明为 NEUTRAL 却与图上边型不符")],
        "中性证据被画成支持边却不被点出来，等于把 §8.3 的极性词表废掉"
    );
    assert!(
        graph
            .polarity_conflicts(&[(&raw, EvidencePolarity::Unknown)])
            .len()
            == 1
    );
    // 声明与支持边一致 ⇒ 不该有红灯
    assert!(graph
        .polarity_conflicts(&[(&raw, EvidencePolarity::Supporting)])
        .is_empty());
}

#[test]
fn wp_p8_012_edge_with_illegal_endpoint_pair_is_rejected() {
    // 「支持」的起点必须是证据：把异常事件画成支持假设，是把统计判定当事实（§24.5）。
    let mut graph = EvidenceGraph::empty();
    graph.inject_node_for_test(EvidenceNode {
        id: node_id(EvidenceNodeKind::AnomalyEvent, "a1"),
        kind: EvidenceNodeKind::AnomalyEvent,
        title: "GC 频次越界".into(),
        quality: QualityState::Inferred,
        epistemic: EpistemicStatus::for_node_kind(EvidenceNodeKind::AnomalyEvent)
            .expect("异常事件有静态落点"),
    });
    graph.inject_node_for_test(EvidenceNode {
        id: node_id(EvidenceNodeKind::Hypothesis, "hyp-1"),
        kind: EvidenceNodeKind::Hypothesis,
        title: "GC 压力".into(),
        quality: QualityState::Inferred,
        epistemic: EpistemicStatus::for_node_kind(EvidenceNodeKind::Hypothesis)
            .expect("假设有静态落点"),
    });
    graph.inject_edge_for_test(EvidenceEdge {
        from: node_id(EvidenceNodeKind::AnomalyEvent, "a1"),
        to: node_id(EvidenceNodeKind::Hypothesis, "hyp-1"),
        kind: EvidenceEdgeKind::Supports,
        basis: "hand-built".into(),
    });
    assert_eq!(
        graph.validate(),
        vec![GraphDefect::DisallowedPair {
            edge: EvidenceEdge {
                from: node_id(EvidenceNodeKind::AnomalyEvent, "a1"),
                to: node_id(EvidenceNodeKind::Hypothesis, "hyp-1"),
                kind: EvidenceEdgeKind::Supports,
                basis: "hand-built".into(),
            },
            from: EvidenceNodeKind::AnomalyEvent,
            to: EvidenceNodeKind::Hypothesis,
        }],
        "非法端点组合不判红，五型边的区分就只是注释"
    );
    // 同一条边改成「派生」就合法：说明判的是组合而不是节点本身。
    let mut fixed = graph.clone();
    let mut derives = fixed.edges()[0].clone();
    derives.kind = EvidenceEdgeKind::Derives;
    fixed.edges.clear();
    fixed.inject_edge_for_test(derives);
    assert!(fixed.validate().is_empty(), "{:?}", fixed.validate());
}

#[test]
fn wp_p8_012_dangling_edge_and_blank_title_are_defects() {
    let mut graph = EvidenceGraph::empty();
    graph.inject_node_for_test(EvidenceNode {
        id: node_id(EvidenceNodeKind::Evidence, "e1"),
        kind: EvidenceNodeKind::Evidence,
        title: String::new(),
        quality: QualityState::Observed,
        epistemic: EpistemicStatus::ObservedFact,
    });
    graph.inject_edge_for_test(EvidenceEdge {
        from: node_id(EvidenceNodeKind::Evidence, "e1"),
        to: node_id(EvidenceNodeKind::Hypothesis, "missing"),
        kind: EvidenceEdgeKind::Supports,
        basis: "relation:r1".into(),
    });
    let defects = graph.validate();
    assert!(defects
        .iter()
        .any(|d| matches!(d, GraphDefect::UntitledNode { .. })));
    assert!(
        defects
            .iter()
            .any(|d| matches!(d, GraphDefect::DanglingEdge { side, .. } if *side == "to")),
        "{defects:?}"
    );
}

#[test]
fn wp_p8_012_hypothesis_without_any_evidence_edge_is_named_not_hidden() {
    // 图上孤立的假设节点是最坏的误导：读者默认它已被支撑。必须能被点出来。
    let bare = hypothesis("hyp-bare", "jvm-p8-1");
    let with_evidence = {
        let mut h = hypothesis("hyp-backed", "jvm-p8-1");
        h.supporting = vec![evidence("GC 频次", EvidencePolarity::Supporting)];
        h
    };
    let graph = EvidenceGraph::build(&full_input(
        &[bare.clone(), with_evidence],
        &[],
        &[],
        &[],
        &[],
    ));
    assert_eq!(
        graph.hypotheses_without_evidence_edge(),
        vec![node_id(EvidenceNodeKind::Hypothesis, "hyp-bare")],
        "无证据假设必须逐个点名，不能整图判红也不能沉默"
    );
}

#[test]
fn wp_p8_012_graph_is_identical_under_reordered_input() {
    // 归档要求：同一份数据的两次渲染逐字节一致，所以节点与边都不能按输入顺序落表。
    let mut h1 = hypothesis("hyp-1", "jvm-p8-1");
    h1.supporting = vec![evidence("GC 频次", EvidencePolarity::Supporting)];
    let h2 = hypothesis("hyp-2", "jvm-p8-2");
    let anomalies = [anomaly("a1", "jvm-p8-1"), anomaly("a2", "jvm-p8-2")];
    let relations = [
        relation("hyp-1", "evidence-1", EvidenceRelationKind::Supports),
        relation("hyp-1", "evidence-2", EvidenceRelationKind::Qualifies),
    ];
    let forward = EvidenceGraph::build(&full_input(
        &[h1.clone(), h2.clone()],
        &anomalies,
        &relations,
        &[],
        &[],
    ));
    let mut reversed_anomalies = anomalies.to_vec();
    reversed_anomalies.reverse();
    let mut reversed_relations = relations.to_vec();
    reversed_relations.reverse();
    let backward = EvidenceGraph::build(&full_input(
        &[h2, h1],
        &reversed_anomalies,
        &reversed_relations,
        &[],
        &[],
    ));
    assert_eq!(forward.node_count(), backward.node_count());
    assert_eq!(
        forward.edges(),
        backward.edges(),
        "边集合随输入顺序变化 ⇒ 两次运行画出不同的图"
    );
    let ids = |g: &EvidenceGraph| g.nodes().map(|n| n.id.clone()).collect::<Vec<_>>();
    assert_eq!(ids(&forward), ids(&backward));
}

#[test]
fn wp_p8_012_all_seven_node_kinds_appear_and_bands_follow_spec_order() {
    let mut h = hypothesis("hyp-1", "jvm-p8-1");
    h.supporting = vec![evidence("GC 频次", EvidencePolarity::Supporting)];
    let c = conclusion("concl-1", &h);
    let verification = VerificationOutcome {
        result_id: "verify-1",
        target_hypothesis_id: "hyp-1",
        verdict: "SUPPORTED",
    };
    let anomalies = [anomaly("a1", "jvm-p8-1")];
    let graph = EvidenceGraph::build(&full_input(
        &[h],
        &anomalies,
        &[relation(
            "hyp-1",
            "evidence-9",
            EvidenceRelationKind::Contradicts,
        )],
        &[c],
        &[verification],
    ));
    assert!(graph.validate().is_empty(), "{:?}", graph.validate());
    assert_eq!(
        graph.distinct_kinds(),
        EvidenceNodeKind::ALL.len(),
        "七类节点里有任何一类画不出来，§24.2 就是部分交付"
    );
    let bands = graph.bands();
    assert_eq!(bands.len(), 7);
    assert_eq!(bands[0].0, "问题症状");
    assert_eq!(bands[6].0, "结论");
    for (_, ids) in &bands {
        assert!(!ids.is_empty(), "§24.2 的某一类在图上完全缺席");
    }
}

#[test]
fn wp_p8_012_static_epistemic_slots_are_three_of_the_five_spec_items() {
    // §24.5 的前三项能从节点类型判出，后两项不能：把结论一律标成统计推断，
    // 会让 CONFIRMED 与 INCONCLUSIVE 在图上同形（D-291）。
    assert_eq!(
        EpistemicStatus::for_node_kind(EvidenceNodeKind::Conclusion),
        None,
        "结论类没有静态落点，必须读 §16.2 的状态"
    );
    assert_eq!(
        EpistemicStatus::for_node_kind(EvidenceNodeKind::Evidence),
        Some(EpistemicStatus::ObservedFact)
    );
    assert_eq!(
        EpistemicStatus::for_node_kind(EvidenceNodeKind::VerificationResult),
        Some(EpistemicStatus::ObservedFact),
        "验证结果是对既定动作与其结果的记录，不是推断"
    );
    assert_eq!(
        EpistemicStatus::for_node_kind(EvidenceNodeKind::Hypothesis),
        Some(EpistemicStatus::CandidateHypothesis)
    );
    assert_eq!(
        EpistemicStatus::for_node_kind(EvidenceNodeKind::AnomalyEvent),
        Some(EpistemicStatus::StatisticalInference),
        "异常事件是检测器的统计判定，不是事实"
    );
    let mut seen: Vec<EpistemicStatus> = EvidenceNodeKind::ALL
        .iter()
        .filter_map(|k| EpistemicStatus::for_node_kind(*k))
        .collect();
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(
        seen.len(),
        3,
        "七类节点里只有六类有静态落点，且恰好用满 §24.5 的前三项"
    );
}

#[test]
fn wp_p8_012_epistemic_model_lists_the_five_spec_items_verbatim() {
    // 规范原文五项逐字钉住，且机器标签互不相同：报告与守护用例都按这张表对账。
    let names: Vec<&str> = EpistemicStatus::SPEC_ITEMS
        .iter()
        .map(|status| status.spec_name())
        .collect();
    assert_eq!(
        names,
        [
            "已观测事实",
            "统计推断",
            "候选假设",
            "已验证结论",
            "未解决问题"
        ]
    );
    assert_eq!(EpistemicStatus::ALL.len(), 6, "五项 + 未记录兜底");
    let mut labels: Vec<&str> = EpistemicStatus::ALL.iter().map(|s| s.label()).collect();
    labels.sort_unstable();
    labels.dedup();
    assert_eq!(labels.len(), 6, "机器标签不得重复");
}

#[test]
fn wp_p8_012_conclusion_status_decides_verified_conclusion_versus_unresolved_issue() {
    // §16.2 六态逐个派生，且派生结果都落在结论允许的地位集合里。
    assert_eq!(
        EpistemicStatus::for_conclusion(ConclusionStatus::Confirmed),
        EpistemicStatus::VerifiedConclusion,
        "CONFIRMED 是 §16.5 七条全过，图上必须是另一种框"
    );
    for status in [
        ConclusionStatus::StronglySupported,
        ConclusionStatus::Probable,
        ConclusionStatus::Possible,
    ] {
        assert_eq!(
            EpistemicStatus::for_conclusion(status),
            EpistemicStatus::StatisticalInference,
            "{status:?} 未过 §16.5 的验证条，仍是推断"
        );
    }
    for status in [
        ConclusionStatus::Inconclusive,
        ConclusionStatus::Undetermined,
    ] {
        assert_eq!(
            EpistemicStatus::for_conclusion(status),
            EpistemicStatus::UnresolvedIssue,
            "{status:?} 是 §24.5 要求单独列出的未解决问题"
        );
    }
    assert_eq!(
        EpistemicStatus::for_conclusion(ConclusionStatus::Unknown),
        EpistemicStatus::NotRecorded,
        "未记录不得谎报成「记了但没收口」"
    );
    assert_eq!(
        ConclusionStatus::ALL.len(),
        6,
        "C1：§16.2 六态是结论态唯一出处"
    );
    for status in ConclusionStatus::ALL {
        let derived = EpistemicStatus::for_conclusion(status);
        assert!(
            derived.is_permitted_on(EvidenceNodeKind::Conclusion),
            "{status:?} 派生出 {derived:?}，不在结论允许的地位里"
        );
    }
}

#[test]
fn wp_p8_012_two_conclusions_of_different_status_do_not_share_a_box() {
    // 派生要在真图上生效，并且六行计数恒在（零也写出来，免得「没写」被读成「没评估」）。
    let cause = hypothesis("hyp-1", "jvm-p8-1");
    let mut confirmed = conclusion("concl-ok", &cause);
    confirmed.status = ConclusionStatus::Confirmed;
    let mut unresolved = conclusion("concl-no", &cause);
    unresolved.status = ConclusionStatus::Inconclusive;
    unresolved.problem_statement = "堆增长原因未收口".into();
    let graph = EvidenceGraph::build(&full_input(
        &[cause],
        &[],
        &[],
        &[confirmed, unresolved],
        &[],
    ));
    assert_eq!(
        graph
            .nodes_of_epistemic(EpistemicStatus::VerifiedConclusion)
            .len(),
        1
    );
    assert_eq!(
        graph
            .nodes_of_epistemic(EpistemicStatus::UnresolvedIssue)
            .len(),
        1
    );
    let counts = graph.epistemic_counts();
    assert_eq!(counts.len(), 6, "{counts:?}");
    assert_eq!(counts[0].0, "已观测事实");
    assert_eq!(counts[4].0, "未解决问题");
    assert_eq!(counts[4].1, 1);
    assert_eq!(
        counts[5],
        ("未记录", 0),
        "未出现的项目必须留零行，不能整段省略"
    );
    assert!(graph.validate().is_empty(), "{:?}", graph.validate());
}

#[test]
fn wp_p8_012_a_conclusion_mislabelled_as_fact_is_a_defect() {
    // 反向守护：validate() 真的在看认识论地位，而不是恒真。
    let mut graph = EvidenceGraph::empty();
    graph.inject_node_for_test(EvidenceNode {
        id: node_id(EvidenceNodeKind::Conclusion, "concl-1"),
        kind: EvidenceNodeKind::Conclusion,
        title: "GC 压力导致停顿".into(),
        quality: QualityState::Inferred,
        epistemic: EpistemicStatus::ObservedFact,
    });
    assert_eq!(
        graph.validate(),
        vec![GraphDefect::EpistemicMismatch {
            id: node_id(EvidenceNodeKind::Conclusion, "concl-1"),
            kind: EvidenceNodeKind::Conclusion,
            found: EpistemicStatus::ObservedFact,
        }],
        "把结论标成已观测事实不判红，§24.5 的区分就只是注释"
    );
}

#[test]
fn wp_p8_012_symmetric_edges_are_normalised_and_deduplicated() {
    // 「相关」是无向语义：A↔B 与 B↔A 必须归一化成同一条边，否则同一对异常画两条线。
    let mut graph = EvidenceGraph::empty();
    for id in ["a1", "a2"] {
        graph.inject_node_for_test(EvidenceNode {
            id: node_id(EvidenceNodeKind::AnomalyEvent, id),
            kind: EvidenceNodeKind::AnomalyEvent,
            title: id.into(),
            quality: QualityState::Inferred,
            epistemic: EpistemicStatus::StatisticalInference,
        });
    }
    graph.push_edge(
        EvidenceEdgeKind::Correlates,
        &node_id(EvidenceNodeKind::AnomalyEvent, "a2"),
        &node_id(EvidenceNodeKind::AnomalyEvent, "a1"),
        "co-window".into(),
    );
    graph.push_edge(
        EvidenceEdgeKind::Correlates,
        &node_id(EvidenceNodeKind::AnomalyEvent, "a1"),
        &node_id(EvidenceNodeKind::AnomalyEvent, "a2"),
        "co-window".into(),
    );
    graph.edges.sort();
    graph.edges.dedup();
    let only = graph.edges();
    assert_eq!(only.len(), 1, "{only:?}");
    assert!(only[0].from < only[0].to);
    assert!(graph.validate().is_empty());
}
