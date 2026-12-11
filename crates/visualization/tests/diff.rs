//! 差分火焰图的集成验收（WP-P4-009 计算部分，JPA-04-003 §9 + JPA-02-003 §12）。
//!
//! 这一层最重要的一条不是「Δ 算得对」，而是 **§9.1「可比性校验前置」**：没做过
//! 判定就拿不出差分图。所以本文件把 golden 的 `differential_verdicts` 当成期望
//! 出处（`tests/golden/profile/GD-P13.yaml`），验证
//!
//! 1. `NOT_COMPARABLE` 走到 [`compare`] 的第一道闸就返回 `Err`，一个 Δ 都产不出；
//! 2. `COMPARABLE` 的自身对照，golden 声明 `delta_total: 0` 就必须逐节点 Δ 全 0；
//! 3. §9.4~§9.9 的匹配/新增消失/归一化/着色/基线为零/置信度六件事各自有落点。

mod common;

use std::collections::BTreeMap;

use jpa_domain::profile::{
    ComparabilityAssessment, ComparabilityVerdict, ComparisonBlock, ComparisonDimension,
    Normalization, NormalizationStrategy, ProfileMetric, ProfileType, SampleWeight,
    WeightSemantics, WeightUnit,
};
use jpa_visualization::diff::{
    band_index, compare, DiffBand, DiffConfidence, DiffRejection, MatchPolicy,
};
use jpa_visualization::flame::FlameGraphDataset;
use jpa_visualization::model::DIFF_BANDS;

/// 按指定口径灌入若干条栈。
///
/// 差分两侧必须是「同一口径才能差」，所以口径由参数写死在调用点，helper 不默认
/// 任何一项——默认的口径正是最容易被忽略的那条约束。
fn weighted(
    unit: WeightUnit,
    semantics: WeightSemantics,
    profile_type: ProfileType,
    paths: &[(&[&str], f64)],
) -> FlameGraphDataset {
    let mut b = common::builder(unit, semantics, profile_type);
    let recording = b.context().recording_id;
    for (names, weight) in paths {
        let mut stack = common::java_stack(names);
        stack.recording_id = recording;
        b.absorb_stack(&stack, Some(&SampleWeight::raw(*weight, unit, semantics)))
            .expect("调用点给的口径必须与自己一致");
    }
    FlameGraphDataset::from_builder(b, "ds")
}

/// 默认口径：CPU 采样的纳秒估计值（两侧相同时才可差分）。
fn cpu(paths: &[(&[&str], f64)]) -> FlameGraphDataset {
    weighted(
        WeightUnit::Nanosecond,
        WeightSemantics::CpuTimeEstimate,
        ProfileType::CpuSampling,
        paths,
    )
}

fn comparable() -> ComparabilityAssessment {
    ComparabilityAssessment::verified_comparable()
}

/// golden 声明的一条差分判定。
#[derive(Debug)]
struct Verdict {
    baseline: String,
    target: String,
    verdict: String,
    reasons: Vec<String>,
    delta_total: Option<f64>,
}

/// 读 `tests/golden/profile/GD-P13.yaml` 的 `differential_verdicts`。
///
/// 期望值只从 golden 取，测试里不另写一份四态结论——那份会先过时。
fn golden_verdicts() -> Vec<Verdict> {
    let text = std::fs::read_to_string(
        common::root()
            .join("tests/golden/profile")
            .join("GD-P13.yaml"),
    )
    .expect("golden 期望表存在");
    let mut out: Vec<Verdict> = Vec::new();
    let mut section = false;
    for line in text.lines() {
        if !line.starts_with(' ') && !line.starts_with('#') {
            section = line.trim_end() == "differential_verdicts:";
            continue;
        }
        if !section || line.trim_start().starts_with('#') {
            continue;
        }
        let body = line.trim_start();
        // `- baseline: GD-P13` 既是列表项的开头，也是它的一个字段：
        // 先建项再统一走下面的字段解析，不能只当分隔符丢掉。
        let payload = if let Some(entry) = body.strip_prefix("- ") {
            out.push(Verdict {
                baseline: String::new(),
                target: String::new(),
                verdict: String::new(),
                reasons: Vec::new(),
                delta_total: None,
            });
            entry
        } else if out.is_empty() {
            continue;
        } else {
            body
        };
        let Some((key, value)) = payload.split_once(':') else {
            continue;
        };
        let last = out.last_mut().expect("列表项先于其字段出现");
        let value = value.trim();
        match key {
            "baseline" => last.baseline = value.to_string(),
            "target" => last.target = value.to_string(),
            "verdict" => last.verdict = value.to_string(),
            "delta_total" => last.delta_total = Some(value.parse().expect("delta_total 是数字")),
            "reasons" => {
                last.reasons = value
                    .trim_start_matches('[')
                    .trim_end_matches(']')
                    .split(',')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
                    .map(str::to_string)
                    .collect();
            }
            _ => {}
        }
    }
    assert_eq!(out.len(), 2, "golden 声明了两条判定，实测 {out:?}");
    out
}

/// golden 的差异轴名 → domain 的差异轴。
///
/// `weight_unit` 在 §12.3 的 11 轴里没有对应项：它是**权重口径**问题，由
/// [`compare`] 的第二道闸（两侧 basis 比对）处理。这个映射表本身就是「两条理由
/// 各走哪道闸」的登记处。
fn axis_of(reason: &str) -> Option<ComparisonDimension> {
    match reason {
        "profile_type" => Some(ComparisonDimension::ProfileType),
        "cpu_arch" | "cpu_architecture" => Some(ComparisonDimension::CpuArchitecture),
        "sampling_frequency" => Some(ComparisonDimension::SamplingFrequency),
        "sampling_window" => Some(ComparisonDimension::SamplingWindow),
        "collector" => Some(ComparisonDimension::Collector),
        "workload" => Some(ComparisonDimension::Workload),
        "jdk_version" => Some(ComparisonDimension::JdkVersion),
        "weight_unit" => None,
        other => panic!("golden 声明了未登记的差异轴 {other}"),
    }
}

fn dataset_for(id: &str) -> FlameGraphDataset {
    let (dir, file) = match id {
        "GD-P12" => ("GD-P12-jdk21-macos-aarch64-cpu", "cpu.collapsed"),
        "GD-P13" => ("GD-P13-jdk21-macos-aarch64-wall", "wallclock.collapsed"),
        other => panic!("未登记的 golden id {other}"),
    };
    let rows = common::read_collapsed(&common::collapsed_path(dir, file));
    let owned: Vec<Vec<&str>> = rows
        .iter()
        .map(|row| row.frames.iter().map(String::as_str).collect())
        .collect();
    let pairs: Vec<(&[&str], f64)> = owned
        .iter()
        .zip(&rows)
        .map(|(names, row)| (names.as_slice(), row.weight))
        .collect();
    if id == "GD-P12" {
        // GD-P12 的 collapsed 权重是采样命中数（unit samples → Count + SampleCount）
        common::dataset_of(&pairs)
    } else {
        // GD-P13 是墙钟毫秒（unit ms → Millisecond + WallTimeEstimate）
        weighted(
            WeightUnit::Millisecond,
            WeightSemantics::WallTimeEstimate,
            ProfileType::WallClockSampling,
            &pairs,
        )
    }
}

#[test]
fn golden_not_comparable_pair_yields_no_numbers_at_all() {
    // §9.1 + golden 第一条判定：GD-P13 ↔ GD-P12 = NOT_COMPARABLE。
    let verdict = golden_verdicts()
        .into_iter()
        .find(|item| item.verdict == "NOT_COMPARABLE")
        .expect("golden 有一条 NOT_COMPARABLE");
    assert_eq!(
        (verdict.baseline.as_str(), verdict.target.as_str()),
        ("GD-P13", "GD-P12")
    );
    let axes: Vec<ComparisonDimension> = verdict
        .reasons
        .iter()
        .map(String::as_str)
        .filter_map(axis_of)
        .collect();
    assert_eq!(
        axes,
        vec![ComparisonDimension::ProfileType],
        "golden 的两条理由里只有 profile_type 是 §12.3 差异轴，weight_unit 走口径闸"
    );
    let assessment = ComparabilityAssessment::from_differences(&axes);
    assert_eq!(
        assessment.verdict,
        ComparabilityVerdict::NotComparable,
        "该轴的下限就该是 NOT_COMPARABLE，不由调用方调节"
    );

    let baseline = dataset_for("GD-P13");
    let candidate = dataset_for("GD-P12");
    let refused = compare(
        assessment,
        None,
        &baseline,
        &candidate,
        ProfileMetric::TotalWeight,
        MatchPolicy::ExactStack,
    );
    let Err(rejection) = refused else {
        panic!("跨 Profile Type 竟然出了差分图，§9.1 的前置形同虚设");
    };
    assert!(
        matches!(
            rejection,
            DiffRejection::Blocked(ComparisonBlock::NotComparable(_))
        ),
        "拒绝理由必须是可比性闸而不是碰巧的口径不符，实测 {rejection:?}"
    );
    let explanation = rejection.explanation();
    let verdict_name = verdict.verdict.clone();
    assert!(
        explanation.contains(verdict_name.as_str()),
        "报告话术要逐字带出 golden 用的判定名 {verdict_name}，实测 {explanation}"
    );
    assert!(
        explanation.contains("只输出结论"),
        "必须说清「只出结论不出数字」，实测 {explanation}"
    );
}

#[test]
fn the_second_gate_catches_a_different_weight_basis() {
    // 同一份栈数据换个单位：可比性判定通过也没用，口径闸必须拦下。
    let paths: [(&[&str], f64); 1] = [(&["main", "work"], 10.0)];
    let baseline = cpu(&paths);
    let candidate = weighted(
        WeightUnit::Millisecond,
        WeightSemantics::WallTimeEstimate,
        ProfileType::CpuSampling,
        &paths,
    );
    let refused = compare(
        comparable(),
        None,
        &baseline,
        &candidate,
        ProfileMetric::TotalWeight,
        MatchPolicy::ExactStack,
    );
    assert!(
        matches!(refused, Err(DiffRejection::IncompatibleWeightBasis { .. })),
        "实测 {refused:?}"
    );
    let explanation = refused.expect_err("刚确认是 Err").explanation();
    assert!(
        explanation.contains("NANOSECONDS") && explanation.contains("MILLISECONDS"),
        "拒绝理由要点名两侧口径，实测 {explanation}"
    );
}

#[test]
fn golden_comparable_self_comparison_has_zero_delta_everywhere() {
    // golden 第二条判定：GD-P13 对自己 COMPARABLE 且 delta_total = 0。
    let verdict = golden_verdicts()
        .into_iter()
        .find(|item| item.verdict == "COMPARABLE")
        .expect("golden 有一条 COMPARABLE");
    let baseline = dataset_for(&verdict.baseline);
    let candidate = dataset_for(&verdict.target);
    let outcome = compare(
        comparable(),
        None,
        &baseline,
        &candidate,
        ProfileMetric::TotalWeight,
        MatchPolicy::ExactStack,
    )
    .expect("自身对照当然可比");
    assert!(
        !outcome.nodes.is_empty(),
        "GD-P13 有 7 条栈，配对结果不该是空图"
    );
    let total_delta: f64 = outcome
        .nodes
        .iter()
        .map(|node| node.delta().unwrap_or(0.0))
        .sum();
    assert_eq!(
        total_delta,
        verdict.delta_total.expect("golden 声明了 delta_total"),
        "golden 说 Δ 合计是 0"
    );
    assert_eq!(
        outcome.count_of(DiffBand::Unchanged),
        outcome.nodes.len() as u32,
        "自身对照只剩 Unchanged 一档"
    );
    assert_eq!(outcome.confidence, DiffConfidence::Grounded);
}

#[test]
fn added_removed_increased_decreased_unchanged_each_get_a_band() {
    // §9.5 六态里的五态在同一张图上同时出现。四个案例各挂一个顶级帧，否则
    // 「共享前缀帧自身的 Δ」会叠到同一档上，计数就不再是唯一对应的了。
    let baseline = cpu(&[
        (&["a", "same"], 10.0),
        (&["b", "down"], 10.0),
        (&["c", "up"], 3.0),
        (&["d", "gone"], 5.0),
    ]);
    let candidate = cpu(&[
        (&["a", "same"], 10.0),
        (&["b", "down"], 4.0),
        (&["c", "up"], 8.0),
        (&["d", "fresh"], 8.0),
    ]);
    let outcome = compare(
        comparable(),
        None,
        &baseline,
        &candidate,
        ProfileMetric::TotalWeight,
        MatchPolicy::ExactStack,
    )
    .expect("同口径可比");
    assert_eq!(outcome.count_of(DiffBand::Added), 1, "只有 d;fresh 是新增");
    assert_eq!(outcome.count_of(DiffBand::Removed), 1, "只有 d;gone 是消失");
    for band in [
        DiffBand::Increased,
        DiffBand::Decreased,
        DiffBand::Unchanged,
    ] {
        assert!(outcome.count_of(band) >= 1, "{band:?} 应当至少出现一次");
    }
    assert_eq!(outcome.count_of(DiffBand::Unmatched), 0);
    let sum: u32 = DiffBand::ALL
        .iter()
        .map(|band| outcome.count_of(*band))
        .sum();
    assert_eq!(sum as usize, outcome.nodes.len(), "六个计数之和就是节点数");
    // §9.5 末句：新增/消失不能被读成回归或改善
    assert!(outcome
        .nodes
        .iter()
        .filter(|node| matches!(node.band, DiffBand::Added | DiffBand::Removed))
        .all(|node| node.note.is_some()));
}

#[test]
fn increased_direction_follows_the_domain_not_the_caller() {
    // §9.2：方向由 DifferenceValue 定，两侧互换即互换结论。
    let low = cpu(&[(&["m", "x"], 4.0)]);
    let high = cpu(&[(&["m", "x"], 9.0)]);
    let up = compare(
        comparable(),
        None,
        &low,
        &high,
        ProfileMetric::TotalWeight,
        MatchPolicy::ExactStack,
    )
    .expect("可比");
    let down = compare(
        comparable(),
        None,
        &high,
        &low,
        ProfileMetric::TotalWeight,
        MatchPolicy::ExactStack,
    )
    .expect("可比");
    assert_eq!(up.nodes[0].band, DiffBand::Increased);
    assert_eq!(down.nodes[0].band, DiffBand::Decreased);
    assert_eq!(up.nodes[0].delta(), Some(5.0), "Δ = candidate − baseline");
    assert_eq!(down.nodes[0].delta(), Some(-5.0));
    assert_eq!(up.nodes[0].growth_ratio(), Some(9.0 / 4.0));
}

#[test]
fn a_zero_baseline_is_shown_as_added_without_a_percentage() {
    // §9.8：基线为零只单独展示候选权重，不计算百分比增长。
    let baseline = cpu(&[(&["m", "old"], 6.0)]);
    let candidate = cpu(&[(&["m", "old"], 6.0), (&["m", "new"], 12.0)]);
    let outcome = compare(
        comparable(),
        None,
        &baseline,
        &candidate,
        ProfileMetric::TotalWeight,
        MatchPolicy::ExactStack,
    )
    .expect("可比");
    let added = outcome
        .nodes
        .iter()
        .find(|node| node.band == DiffBand::Added)
        .expect("有新增节点");
    assert_eq!(added.baseline, None, "缺失的一侧不补零成 0.0，那是伪造观测");
    assert_eq!(added.candidate, Some(12.0));
    assert_eq!(added.growth_ratio(), None, "§9.8：基线为零时百分比没有定义");
    assert!(
        added.note.as_deref().is_some_and(|note| note.contains('§')),
        "单边缺失必须留下可读的理由，实测 {:?}",
        added.note
    );
    assert_eq!(added.confidence, DiffConfidence::Limited);
}

#[test]
fn normalization_scales_the_delta_and_keeps_its_denominator() {
    // §9.6 + §12.4：采样窗口不同 ⇒ 必须带已声明分母才能出数字。
    let assessment =
        ComparabilityAssessment::from_differences(&[ComparisonDimension::SamplingWindow]);
    assert_eq!(
        assessment.verdict,
        ComparabilityVerdict::NormalizationRequired,
        "该轴只靠换分母吸收"
    );
    let baseline = cpu(&[(&["m", "hot"], 40.0), (&["m", "cool"], 10.0)]);
    let candidate = cpu(&[(&["m", "hot"], 60.0), (&["m", "cool"], 10.0)]);
    let refused = compare(
        assessment.clone(),
        None,
        &baseline,
        &candidate,
        ProfileMetric::TotalWeight,
        MatchPolicy::ExactStack,
    );
    assert!(
        matches!(
            refused,
            Err(DiffRejection::Blocked(
                ComparisonBlock::NormalizationMissing
            ))
        ),
        "没声明分母就不许出差分数，实测 {refused:?}"
    );

    let outcome = compare(
        assessment,
        Some(Normalization::declared(
            NormalizationStrategy::SamplingDuration,
            10.0,
            "采集窗口 10 s（两侧各自的窗口长度）",
        )),
        &baseline,
        &candidate,
        ProfileMetric::TotalWeight,
        MatchPolicy::ExactStack,
    )
    .expect("声明了分母就该放行");
    let hot = outcome
        .nodes
        .iter()
        .find(|node| node.band == DiffBand::Increased)
        .expect("hot 变大了");
    assert_eq!(hot.delta(), Some(20.0), "绝对差不折算（§9.6）");
    assert_eq!(hot.normalized_delta, Some(2.0), "除以分母 10 后的归一化差");
    assert_eq!(
        outcome
            .nodes
            .iter()
            .filter(|node| node.normalized_delta.is_some())
            .count(),
        outcome
            .nodes
            .iter()
            .filter(|node| node.difference.is_some())
            .count(),
        "有差值的行都要有归一化列，否则表里会缺一截"
    );
    assert_eq!(
        outcome.normalization.map(|item| item.strategy),
        Some(NormalizationStrategy::SamplingDuration),
        "生效的归一化要原样带回报告"
    );
}

#[test]
fn a_denominator_without_provenance_is_not_a_denominator() {
    // §12.4「明确的分母及其来源」：来源空串等于没声明。
    let assessment =
        ComparabilityAssessment::from_differences(&[ComparisonDimension::SamplingWindow]);
    let baseline = cpu(&[(&["m"], 4.0)]);
    let candidate = cpu(&[(&["m"], 9.0)]);
    let smuggled = Normalization {
        strategy: NormalizationStrategy::SamplingDuration,
        denominator: Some(3.0),
        source: "   ".to_string(),
    };
    assert!(!smuggled.is_declared(), "没有来源的分母不成立");
    let refused = compare(
        assessment,
        Some(smuggled),
        &baseline,
        &candidate,
        ProfileMetric::TotalWeight,
        MatchPolicy::ExactStack,
    );
    assert!(
        matches!(
            refused,
            Err(DiffRejection::Blocked(
                ComparisonBlock::NormalizationMissing
            ))
        ),
        "实测 {refused:?}"
    );
}

#[test]
fn scaling_away_a_workload_difference_is_refused() {
    // §12.4 末条：时长分母不能用来抹平负载差异。
    let assessment = ComparabilityAssessment::from_differences(&[ComparisonDimension::Workload]);
    let baseline = cpu(&[(&["m"], 4.0)]);
    let candidate = cpu(&[(&["m"], 9.0)]);
    let refused = compare(
        assessment,
        Some(Normalization::declared(
            NormalizationStrategy::SamplingDuration,
            2.0,
            "窗口 2 s",
        )),
        &baseline,
        &candidate,
        ProfileMetric::TotalWeight,
        MatchPolicy::ExactStack,
    );
    assert!(
        matches!(
            refused,
            Err(DiffRejection::Blocked(ComparisonBlock::WorkloadMasked))
        ),
        "用不含负载量的分母掩盖负载差必须被抓到，实测 {refused:?}"
    );
    // 换成负载量分母就放行——这条对照证明上面那条不是无条件拒绝。
    let allowed = compare(
        ComparabilityAssessment::from_differences(&[ComparisonDimension::Workload]),
        Some(Normalization::declared(
            NormalizationStrategy::RequestCount,
            1000.0,
            "服务端访问日志请求数",
        )),
        &baseline,
        &candidate,
        ProfileMetric::TotalWeight,
        MatchPolicy::ExactStack,
    );
    assert!(allowed.is_ok(), "负载量分母正是为这一轴准备的");
}

#[test]
fn a_contradicted_verdict_is_refused_even_when_it_says_comparable() {
    // 手搭 assessment 想蒙混（写了差异轴却给 COMPARABLE）由 domain 的第四道闸兜住。
    let mut assessment = comparable();
    assessment.differing = vec![ComparisonDimension::ProfileType];
    assessment.verdict = ComparabilityVerdict::Comparable;
    assert!(assessment.contradicted_axis().is_some(), "自检必须抓到");
    let baseline = cpu(&[(&["m"], 4.0)]);
    let candidate = cpu(&[(&["m"], 9.0)]);
    let refused = compare(
        assessment,
        None,
        &baseline,
        &candidate,
        ProfileMetric::TotalWeight,
        MatchPolicy::ExactStack,
    );
    assert!(
        matches!(
            refused,
            Err(DiffRejection::Blocked(
                ComparisonBlock::FloorContradicted { .. }
            ))
        ),
        "实测 {refused:?}"
    );
}

#[test]
fn matching_policy_decides_whether_a_path_counts_twice() {
    // §9.4：ExactMethod 跨路径合并，ExactStack 保留路径。
    let baseline = cpu(&[(&["x", "a", "b"], 6.0), (&["y", "a", "b"], 4.0)]);
    let candidate = cpu(&[(&["x", "a", "b"], 4.0), (&["y", "a", "c"], 3.0)]);
    let by_method = compare(
        comparable(),
        None,
        &baseline,
        &candidate,
        ProfileMetric::TotalWeight,
        MatchPolicy::ExactMethod,
    )
    .expect("可比");
    let a_rows: Vec<&str> = by_method
        .nodes
        .iter()
        .filter(|node| node.label == "a#run()V")
        .map(|node| node.baseline.map_or("-", |_| "有值"))
        .collect();
    assert_eq!(
        a_rows.len(),
        1,
        "§9.4：方法级匹配把两条路径上的 a 并成一个结论"
    );
    let row = by_method
        .nodes
        .iter()
        .find(|node| node.label == "a#run()V")
        .expect("刚数过");
    assert_eq!(
        row.baseline,
        Some(10.0),
        "同一身份跨路径的权重相加（6 + 4），实测 {a_rows:?}"
    );

    let by_stack = compare(
        comparable(),
        None,
        &baseline,
        &candidate,
        ProfileMetric::TotalWeight,
        MatchPolicy::ExactStack,
    )
    .expect("可比");
    assert!(
        by_stack
            .nodes
            .iter()
            .filter(|node| node.label == "a#run()V")
            .count()
            >= 2,
        "§9.3：栈级匹配保留调用路径，同一个 a 在不同路径下各算一条"
    );
}

#[test]
fn symbol_text_matching_lowers_confidence_and_says_why() {
    // §9.3 末句 + §9.9：只凭符号文本配对 ⇒ 置信度降级并留说明。
    let baseline = cpu(&[(&["m", "dup"], 6.0)]);
    let candidate = cpu(&[(&["m", "dup"], 9.0)]);
    let outcome = compare(
        comparable(),
        None,
        &baseline,
        &candidate,
        ProfileMetric::TotalWeight,
        MatchPolicy::SymbolText {
            normalization: "去掉包名前缀".to_string(),
        },
    )
    .expect("可比");
    assert_eq!(outcome.confidence, DiffConfidence::Limited);
    assert_eq!(
        outcome
            .nodes
            .iter()
            .filter(|node| node.band == DiffBand::Increased)
            .count(),
        outcome.nodes.len(),
        "两侧同一条栈变重，每个配上的节点都该是 Increased"
    );
    assert!(
        outcome
            .notes
            .iter()
            .any(|note| note.contains("符号文本") || note.contains("ClassLoader")),
        "削弱理由要能被报告直接引用，实测 {:?}",
        outcome.notes
    );
    assert!(
        MatchPolicy::ALL.len() == MatchPolicy::SPEC_LEN
            && MatchPolicy::ALL
                .iter()
                .any(|policy| policy.is_identity_based())
    );
}

#[test]
fn unmatched_nodes_are_never_colored_and_never_read_as_a_regression() {
    // §9.5 末句 + §9.7：六个状态只配五档颜色，没配上的那档不得着色。
    let uncolored: Vec<DiffBand> = DiffBand::ALL
        .iter()
        .copied()
        .filter(|band| band.band_tag().is_none())
        .collect();
    assert_eq!(
        uncolored,
        vec![DiffBand::Unmatched],
        "只有 Unmatched 不着色，否则差分图上会出现没有语义的颜色"
    );
    let tags: Vec<&'static str> = DiffBand::ALL
        .iter()
        .filter_map(|band| band.band_tag())
        .collect();
    assert_eq!(
        tags.len(),
        DIFF_BANDS.len(),
        "五档着色与 model 的枚举一一对应"
    );
    assert!(
        tags.iter().all(|tag| DIFF_BANDS.contains(tag)),
        "差分层不得自创第六档颜色，实测 {tags:?}"
    );
    for band in [DiffBand::Added, DiffBand::Removed, DiffBand::Unmatched] {
        assert!(
            band.refuses_causal_reading(),
            "§9.5：{band:?} 可能来自代码/环境/采样范围/符号解析，不能自动读成回归"
        );
    }
    for band in [
        DiffBand::Increased,
        DiffBand::Decreased,
        DiffBand::Unchanged,
    ] {
        assert!(
            !band.refuses_causal_reading(),
            "两侧都在的配对结果才允许被解释成变化，{band:?} 不是"
        );
    }

    // 配对得上时不会落进 Unmatched：这张图的一档都对得上。
    let baseline = cpu(&[(&["m", "kept"], 5.0)]);
    let candidate = cpu(&[(&["m", "kept"], 5.0)]);
    let outcome = compare(
        comparable(),
        None,
        &baseline,
        &candidate,
        ProfileMetric::TotalWeight,
        MatchPolicy::ExactStack,
    )
    .expect("可比");
    assert_eq!(outcome.count_of(DiffBand::Unmatched), 0);
    assert!(
        outcome
            .nodes
            .iter()
            .all(|node| outcome.color_band(node).is_some()),
        "全配对图里每个节点都要有颜色档"
    );
    assert_eq!(outcome.confidence, DiffConfidence::Grounded);
}

#[test]
fn band_lookup_maps_the_verdict_back_onto_the_tree() {
    // §9.7 上色要用：状态要能按节点下标取回，且根不着色。
    let baseline = cpu(&[(&["m", "hot"], 4.0)]);
    let candidate = cpu(&[(&["m", "hot"], 9.0)]);
    let outcome = compare(
        comparable(),
        None,
        &baseline,
        &candidate,
        ProfileMetric::SelfWeight,
        MatchPolicy::ExactStack,
    )
    .expect("可比");
    let bands = outcome.band_lookup(&candidate);
    assert_eq!(bands.len(), candidate.tree.node_count());
    assert_eq!(
        bands[candidate.tree.root], None,
        "§6.5：根是容器，给它上「未变」的色会被读成结论"
    );
    let hot = common::nodes_named(&candidate.tree, "hot#run()V");
    assert_eq!(hot.len(), 1);
    assert_eq!(bands[hot[0]], Some(DiffBand::Increased));
    assert_eq!(
        outcome.metric,
        ProfileMetric::SelfWeight,
        "指标要原样带回，报告才知道差的是什么"
    );
    assert!(
        !outcome.caveat.is_empty() && outcome.caveat == outcome.metric.caveat(),
        "§12.4：口径文案直接引用 domain 的 caveat()，本层不重写话术，实测 {}",
        outcome.caveat
    );
}

#[test]
fn the_same_pair_diffes_byte_identically_and_in_a_stable_order() {
    // 跨轮可复现：同输入两次 `DiffOutcome` 相等，且行序是 (深度升序, |Δ| 降序, 键升序)。
    let baseline = cpu(&[(&["m", "a"], 10.0), (&["m", "b"], 2.0), (&["m", "c"], 7.0)]);
    let candidate = cpu(&[(&["m", "a"], 4.0), (&["m", "b"], 9.0), (&["m", "c"], 7.0)]);
    let run = || {
        compare(
            comparable(),
            None,
            &baseline,
            &candidate,
            ProfileMetric::TotalWeight,
            MatchPolicy::ExactStack,
        )
        .expect("可比")
    };
    let first = run();
    let second = run();
    assert_eq!(first, second, "两次差分逐字段相同");

    let shaped: Vec<(u32, f64, &str)> = first
        .nodes
        .iter()
        .map(|node| {
            (
                node.depth,
                node.delta().unwrap_or(0.0).abs(),
                node.match_key.as_str(),
            )
        })
        .collect();
    let mut by_depth = shaped.clone();
    by_depth.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| b.1.partial_cmp(&a.1).unwrap_or(core::cmp::Ordering::Equal))
    });
    assert_eq!(shaped, by_depth, "§9.2 行序必须可复算，实测 {shaped:?}");
    let disclosure: BTreeMap<&str, String> = first.disclosure().into_iter().collect();
    assert_eq!(
        disclosure["COMPARABILITY"],
        ComparabilityVerdict::Comparable.tag()
    );
    assert_eq!(
        disclosure["BAND_UNCHANGED"],
        first.count_of(DiffBand::Unchanged).to_string()
    );
    assert_eq!(disclosure["MATCH_POLICY"], "EXACT_STACK");
    assert_eq!(
        first.band_counts[band_index(DiffBand::Unchanged)],
        first.count_of(DiffBand::Unchanged)
    );
}

#[test]
fn a_metric_without_values_is_refused_rather_than_zero_filled() {
    // §9.2：Invocation Count 不由火焰图承载，宁可拒绝也不能补 0。
    let baseline = cpu(&[(&["m", "hot"], 4.0)]);
    let candidate = cpu(&[(&["m", "hot"], 9.0)]);
    let refused = compare(
        comparable(),
        None,
        &baseline,
        &candidate,
        ProfileMetric::InvocationCount,
        MatchPolicy::ExactStack,
    );
    assert!(
        matches!(refused, Err(DiffRejection::MetricHasNoValues(metric)) if metric == ProfileMetric::InvocationCount),
        "实测 {refused:?}"
    );
    let explanation = refused.expect_err("刚确认是 Err").explanation();
    assert!(
        explanation.contains("INVOCATION_COUNT") && explanation.contains("拒绝"),
        "拒绝理由要说清是哪个指标，实测 {explanation}"
    );
}

#[test]
fn an_empty_pair_produces_an_empty_outcome_not_a_crash() {
    // 两侧都只有根：`is_empty` 要能被调用方检出，而不是拿空表算比例。
    let baseline = cpu(&[]);
    let candidate = cpu(&[]);
    let outcome = compare(
        comparable(),
        None,
        &baseline,
        &candidate,
        ProfileMetric::TotalWeight,
        MatchPolicy::ExactStack,
    );
    match outcome {
        Ok(outcome) => {
            assert!(outcome.is_empty(), "没有节点就该说没有节点");
            assert_eq!(outcome.nodes.len(), 0);
        }
        // 空图连宽度都没有，拒绝同样是正确答案（§7.1）
        Err(rejection) => assert!(
            matches!(
                rejection,
                DiffRejection::MetricHasNoValues(_) | DiffRejection::NoWidthOnSide(_)
            ),
            "实测 {rejection:?}"
        ),
    }
}
