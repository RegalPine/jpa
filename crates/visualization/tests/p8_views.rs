//! 证据图谱与假设比较的**跨视图一致性**守护（WP-P8-012，`JPA-04-012 §24.2` + `§24.3` +
//! `§24.5`）。
//!
//! 单元用例各管各的模块，本文件管的是两个模块**之间**：同一批 domain 对象经两个入口
//! 投影后，凡是对同一事实表态的地方都必须给同一个数。这条守护存在的理由很具体——
//! §24.1 把「证据图谱」与「假设比较」列成工作台里并列的两块（第 4 区与第 6 区），
//! 读者会拿两块互查；一旦图上某假设挂着 3 条支持边、比较表却写 2 条，得到的是
//! 「视图有 bug」而不是「证据不足」，而这恰好会污染 §16.2 的结论态判断。
//!
//! 另外本文件只走 **pub API**（单元用例用了 `pub(crate)` 注入口造非法图），因此它
//! 同时是「`app-desktop` 能否只靠公开面把这两块拼起来」的可用性证明。

use jpa_domain::anomaly::{
    AnomalyCandidate, AnomalyLifecycle, AnomalyType, CoverageRatio, DetectionQuality,
    ExpectedRange, ExpectedSource, PerformanceAnomaly,
};
use jpa_domain::finding::{Evidence, EvidencePolarity, EvidenceType, InconclusiveReason};
use jpa_domain::ids::MetricId;
use jpa_domain::quality::Presence;
use jpa_domain::relation::{EntityRef, EntityType};
use jpa_domain::root_cause::{
    ConclusionStatus, EvidenceRelation, EvidenceRelationKind, HypothesisFamily, HypothesisOrigin,
    RootCauseConclusion, RootCauseHypothesis, ScopeSlot, ValidityScope, VerificationPlanRecord,
};
use jpa_domain::temporal::{BoundaryType, ComparableState, ObservationWindow};
use jpa_kernel::{Confidence, EvidenceId, QualityState, Severity, Timestamp};
use jpa_visualization::compare::{
    self, Assessment, ComparisonOutcome, HypothesisInput, MissingEvidence, VerificationCost,
};
use jpa_visualization::evidence::{self, DiagnosisGraphInput, EvidenceGraph};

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
    AnomalyCandidate {
        detector: "static-threshold".into(),
        rule: "gc.time-ratio.high".into(),
        anomaly: PerformanceAnomaly {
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
        },
        strength_permille: 1_000,
        finding_ref: None,
    }
}

/// 一条证据 + 它的**真实 ID 串**。
///
/// 必须用 `evidence_id.to_string()` 而不是自造标签：`EvidenceGraph` 的证据节点 ID 由
/// `Evidence.evidence_id` 派生，而关系表里的 `evidence_id` 是调用方填的字符串。两者
/// 对不上时同一条证据会在图上变成两个节点——夹具若自造标签，就会把「两个视图对同一条
/// 证据分叉」这个真实缺陷读成两个独立对象，恰好把要测的东西测没了。
fn evidence(id_tag: &str, polarity: EvidencePolarity, quality: QualityState) -> (Evidence, String) {
    let mut item = Evidence::new(
        EvidenceId::new(),
        EvidenceType::GcEvidence,
        format!("{id_tag} 观测"),
        "gc.log:1-200",
    )
    .expect("标题与定位非空");
    item.polarity = polarity;
    item.quality = quality;
    item.observation_time = Some(window());
    let raw = item.evidence_id.to_string();
    (item, raw)
}

fn hypothesis(id: &str, session: &str, target_id: &str) -> RootCauseHypothesis {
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
    item.session_id = Some(session.to_string());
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
        steps: vec!["导出 GC 日志".into()],
        expected_observations: vec!["拐点重合".into()],
        rollback: "无副作用".into(),
        cost_estimate: cost.into(),
        plan_status: "DRAFT".into(),
    }
}

/// 一份让两个视图都必须表态的输入：混入极性不符的证据、空成本计划、缺标题关系。
fn fixture() -> (
    Vec<RootCauseHypothesis>,
    Vec<AnomalyCandidate>,
    Vec<EvidenceRelation>,
    Vec<VerificationPlanRecord>,
) {
    let (good_support, _) = evidence("s1", EvidencePolarity::Supporting, QualityState::Verified);
    // 关键夹具：一条 NEUTRAL 证据被塞进 supporting 清单（引擎侧不该出现，但视图
    // 必须自己站住，见 compare 模块头的硬门说明）。
    let (neutral, neutral_raw) = evidence("n1", EvidencePolarity::Neutral, QualityState::Observed);
    let (refute, refute_raw) = evidence(
        "c1",
        EvidencePolarity::Contradicting,
        QualityState::Conflicted,
    );
    let mut h1 = hypothesis("hyp-1", "session-1", "jvm-a");
    h1.supporting = vec![good_support, neutral];
    h1.contradicting = vec![refute];
    h1.missing_evidence = vec!["缺少 safepoint 日志".into()];
    let h2 = hypothesis("hyp-2", "session-1", "jvm-a");
    let relations = vec![
        EvidenceRelation {
            id: EvidenceRelation::derived_id(
                "hyp-1",
                &neutral_raw,
                EvidenceRelationKind::Qualifies,
            ),
            hypothesis_id: "hyp-1".into(),
            evidence_id: neutral_raw,
            kind: EvidenceRelationKind::Qualifies,
            quality: QualityState::Observed,
            explanation: "背景说明".into(),
        },
        EvidenceRelation {
            id: EvidenceRelation::derived_id(
                "hyp-1",
                &refute_raw,
                EvidenceRelationKind::Contradicts,
            ),
            hypothesis_id: "hyp-1".into(),
            evidence_id: refute_raw,
            kind: EvidenceRelationKind::Contradicts,
            quality: QualityState::Verified,
            explanation: "堆谷底仍在下降".into(),
        },
    ];
    let plans = vec![plan("hyp-1", "约 5 分钟"), plan("hyp-2", "   ")];
    (vec![h1, h2], vec![anomaly("a1", "jvm-a")], relations, plans)
}

#[test]
fn both_views_agree_on_how_many_evidence_items_back_a_hypothesis() {
    let (hypotheses, anomalies, relations, plans) = fixture();
    let graph = EvidenceGraph::build(&DiagnosisGraphInput {
        problem: Some(("p1", "14:00 后 p99 翻倍")),
        anomalies: &anomalies,
        hypotheses: &hypotheses,
        relations: &relations,
        conclusions: &[],
        verifications: &[],
    });
    let rows: Vec<HypothesisInput<'_>> = hypotheses
        .iter()
        .map(|h| HypothesisInput {
            hypothesis: h,
            temporal: Assessment::Evaluated(1.0),
            mechanism: Assessment::Evaluated(0.5),
            gap_assessed: true,
            plan: plans.iter().find(|p| p.hypothesis_id == h.id),
        })
        .collect();
    let ComparisonOutcome::Table(table) =
        compare::build_comparison(&compare::ComparisonInput { rows: &rows })
    else {
        panic!("同会话同目标必须出表");
    };

    // 支持/反驳两个方向都核：图上边数 == 表里数量，且都不等于清单原始长度。
    {
        let raw_id = "hyp-1";
        let line = table.find("hyp-1").unwrap();
        let node = evidence::node_id(evidence::EvidenceNodeKind::Hypothesis, raw_id);
        let hyp = hypotheses.iter().find(|h| h.id == raw_id).unwrap();
        let graph_support = graph
            .edges()
            .iter()
            .filter(|e| e.to == node && e.kind == evidence::EvidenceEdgeKind::Supports)
            .count();
        let graph_refute = graph
            .edges()
            .iter()
            .filter(|e| e.to == node && e.kind == evidence::EvidenceEdgeKind::Refutes)
            .count();
        assert_eq!(
            graph_support,
            line.support.count(),
            "图谱与比较表对「支持几条」给出了不同答案"
        );
        assert_eq!(graph_refute, line.refute.count(), "反驳条数两视图不一致");
        assert_eq!(
            graph_support,
            hyp.supporting
                .iter()
                .filter(|e| e.polarity == EvidencePolarity::Supporting)
                .count(),
            "两个视图都没有按 §8.3 极性过滤"
        );
        assert_ne!(
            graph_support,
            hyp.supporting.len(),
            "夹具失效：混入的中性证据必须让「清单长度」与「有效条数」不同"
        );
    }
}

#[test]
fn the_two_views_disclose_the_same_missing_pieces() {
    let (hypotheses, anomalies, relations, plans) = fixture();
    let graph = EvidenceGraph::build(&DiagnosisGraphInput {
        problem: None,
        anomalies: &anomalies,
        hypotheses: &hypotheses,
        relations: &relations,
        conclusions: &[],
        verifications: &[],
    });
    let rows: Vec<HypothesisInput<'_>> = hypotheses
        .iter()
        .map(|h| HypothesisInput {
            hypothesis: h,
            temporal: Assessment::NotRecorded,
            mechanism: Assessment::NotRecorded,
            gap_assessed: false,
            plan: plans.iter().find(|p| p.hypothesis_id == h.id),
        })
        .collect();
    let ComparisonOutcome::Table(table) =
        compare::build_comparison(&compare::ComparisonInput { rows: &rows })
    else {
        panic!("同会话同目标必须出表");
    };

    // 无证据边的假设 == 两列全空的行：两个视图必须点到同一批假设。
    let bare = graph.hypotheses_without_evidence_edge();
    let empty_rows: Vec<String> = table
        .rows()
        .iter()
        .filter(|r| r.support.count() == 0 && r.refute.count() == 0)
        .map(|r| evidence::node_id(evidence::EvidenceNodeKind::Hypothesis, &r.hypothesis_id))
        .collect();
    assert_eq!(
        bare, empty_rows,
        "「图上孤立」与「表里全空」必须指向同一批假设"
    );

    // 关系表的降级注记不得消失：三条不成边的关系类型必须在 annotations 里可见。
    assert_eq!(evidence::EvidenceEdgeKind::RELATIONS_WITHOUT_EDGE.len(), 3);
    assert!(
        !graph.annotations().is_empty(),
        "QUALIFIES 被静默丢掉，等于把 §7.7 的限定关系删了"
    );

    // 未评估时缺失证据列必须出 UNKNOWN 而不是「无」，同时假设字段里确实有内容。
    let row = table.find("hyp-1").unwrap();
    assert_eq!(row.missing, MissingEvidence::NotAssessed);
    assert_eq!(
        row.cell(compare::HypothesisDimension::MissingEvidence),
        "UNKNOWN"
    );
    // 成本列两态并存：有成本的行出文字，空成本的行出 UNKNOWN，两者不得同形。
    let costs: Vec<String> = table
        .rows()
        .iter()
        .map(|r| r.cell(compare::HypothesisDimension::VerificationCost))
        .collect();
    assert!(
        costs.contains(&"约 5 分钟".to_string()) || costs.iter().any(|c| c.contains("约 5 分钟"))
    );
    assert!(costs.contains(&"UNKNOWN".to_string()), "{costs:?}");
    assert_eq!(
        VerificationCost::from_plan(Some(&plan("hyp-2", " 0 "))).render(),
        "LOG_CORRELATION｜风险 LOW｜ 0 "
    );
}

#[test]
fn both_views_are_stable_under_repeated_construction() {
    // 归档判据：两块的字节输出在重跑后不变，否则 P8 报告无法 diff。
    let (hypotheses, anomalies, relations, plans) = fixture();
    let render = |_| {
        let graph = EvidenceGraph::build(&DiagnosisGraphInput {
            problem: Some(("p1", "14:00 后 p99 翻倍")),
            anomalies: &anomalies,
            hypotheses: &hypotheses,
            relations: &relations,
            conclusions: &[],
            verifications: &[],
        });
        let rows: Vec<HypothesisInput<'_>> = hypotheses
            .iter()
            .map(|h| HypothesisInput {
                hypothesis: h,
                temporal: Assessment::Evaluated(0.75),
                mechanism: Assessment::Evaluated(0.5),
                gap_assessed: true,
                plan: plans.iter().find(|p| p.hypothesis_id == h.id),
            })
            .collect();
        let table = match compare::build_comparison(&compare::ComparisonInput { rows: &rows }) {
            ComparisonOutcome::Table(t) => t,
            ComparisonOutcome::Refused(r) => panic!("被拒：{}", r.explain()),
        };
        let cells: Vec<Vec<String>> = table.rows().iter().map(|r| r.cells()).collect();
        (
            graph.edges().to_vec(),
            graph.annotations().to_vec(),
            cells,
            table.unrecorded_histogram(),
        )
    };
    assert_eq!(render(0), render(1), "同一份输入两次投影得到不同的视图");
}

/// 一条结论（§16.2 状态由调用方给，其余字段取夹具常量）。
fn conclusion(
    id: &str,
    cause: &RootCauseHypothesis,
    status: ConclusionStatus,
    reason: Option<InconclusiveReason>,
) -> RootCauseConclusion {
    RootCauseConclusion {
        id: id.to_string(),
        session_id: "session-1".into(),
        problem_statement: format!("{id}：p99 在 14:00 之后翻倍"),
        primary_cause: Some(cause.clone()),
        contributing: Vec::new(),
        affected_scope: vec![target("jvm-a")],
        causal_mechanism: "堆容量不足 → Full GC 频繁 → 停顿叠加".into(),
        supporting: Vec::new(),
        contradicting: Vec::new(),
        verification_result_ids: Vec::new(),
        confidence: Confidence::ZERO,
        status,
        limitations: Vec::new(),
        validity: ValidityScope {
            jvm_instance: ScopeSlot::Stated("jvm-a".into()),
            application_version: ScopeSlot::Unstated,
            jdk_version: ScopeSlot::Unstated,
            environment: ScopeSlot::Unstated,
            workload: ScopeSlot::Unstated,
            time_range: Some(window()),
        },
        concluded_at: ts(T0 + 90_000),
        inconclusive_reason: reason,
        coverage: CoverageRatio { got: 6, want: 8 },
        weakest_evidence_quality: QualityState::Observed,
    }
}

#[test]
fn the_graph_does_not_flatten_three_conclusions_into_one_box() {
    // §24.5 要求「已验证结论」与「未解决问题」在展示上分开（**D-291**）。比较表面向假设、
    // 图面向结论，所以这条跨视图守护判的是：三种 §16.2 状态必须落到三个不同的认识论地位，
    // 且六行计数按规范顺序齐备（零也留行——省略「未解决问题 0」会被读成「没评估」）。
    let (hypotheses, anomalies, relations, _plans) = fixture();
    let cause = &hypotheses[0];
    let conclusions = vec![
        conclusion("concl-verified", cause, ConclusionStatus::Confirmed, None),
        conclusion(
            "concl-open",
            cause,
            ConclusionStatus::Inconclusive,
            Some(InconclusiveReason::InsufficientEvidence),
        ),
        conclusion("concl-probable", cause, ConclusionStatus::Probable, None),
    ];
    let build = || {
        EvidenceGraph::build(&DiagnosisGraphInput {
            problem: Some(("p1", "14:00 后 p99 翻倍")),
            anomalies: &anomalies,
            hypotheses: &hypotheses,
            relations: &relations,
            conclusions: &conclusions,
            verifications: &[],
        })
    };
    let graph = build();
    assert!(graph.validate().is_empty(), "{:?}", graph.validate());

    let counts = graph.epistemic_counts();
    let names: Vec<&str> = counts.iter().map(|(name, _)| *name).collect();
    assert_eq!(
        names,
        [
            "已观测事实",
            "统计推断",
            "候选假设",
            "已验证结论",
            "未解决问题",
            "未记录"
        ],
        "{counts:?}"
    );
    let slot = |id: &str| {
        graph
            .node(&evidence::node_id(
                evidence::EvidenceNodeKind::Conclusion,
                id,
            ))
            .map(|node| node.epistemic)
    };
    assert_eq!(
        slot("concl-verified"),
        Some(evidence::EpistemicStatus::VerifiedConclusion)
    );
    assert_eq!(
        slot("concl-open"),
        Some(evidence::EpistemicStatus::UnresolvedIssue)
    );
    // PROBABLE 不许挤进「已验证结论」：§16.5 把「验证结果支持该机制」列为 CONFIRMED
    // 的必要条件，未过这条线的结论仍然只是推断。
    assert_eq!(
        slot("concl-probable"),
        Some(evidence::EpistemicStatus::StatisticalInference)
    );
    assert_eq!(counts[3].1, 1, "已验证结论只应有 CONFIRMED 那一条");
    assert_eq!(counts[4].1, 1, "未解决问题只应有 INCONCLUSIVE 那一条");

    // 归档判据：分档结果重跑不变（§24.5 的分节要能进 diff 友好的报告）。
    assert_eq!(build().epistemic_counts(), counts);
    let ids: Vec<String> = graph
        .nodes_of_epistemic(evidence::EpistemicStatus::UnresolvedIssue)
        .into_iter()
        .map(|node| node.id.clone())
        .collect();
    assert_eq!(
        ids,
        vec![evidence::node_id(
            evidence::EvidenceNodeKind::Conclusion,
            "concl-open"
        )]
    );
}
