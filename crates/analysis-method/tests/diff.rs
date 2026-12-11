//! WP-P4-012 集成测试：三类差分与「不可比只出结论」（JPA-02-003 §12）。
//!
//! 本文件的重心是**负例**：`NOT_COMPARABLE` 与「分母没声明」两种形态下，
//! 报告拿不到任何数字。只测「能算出差值」是测不到这条规矩的。

mod common;

use common::{absorb_all, context_for, cpu_weight, java_stack, wall_weight};
use jpa_analysis_method::callgraph::CallGraph;
use jpa_analysis_method::diff::{Denominators, DiffKind, Differ, NodeState};
use jpa_analysis_method::identity::SymbolContext;
use jpa_domain::ids::{ProfileId, RuntimeEnvironmentId};
use jpa_domain::kernel::{VersionComponent, VersionInfo};
use jpa_domain::profile::{
    ComparabilityVerdict, ComparisonDimension, NormalizationStrategy, ProfileBaseline,
    ProfileMetric, ProfileType,
};

fn baseline_cpu() -> ProfileBaseline {
    let mut base = ProfileBaseline::new(ProfileId::new(), ProfileType::CpuSampling);
    base.cpu_architecture = Some("aarch64".to_string());
    base.cpu_capacity = Some(8);
    base.jdk_version = Some(VersionInfo::new(VersionComponent::Producer, "21.0.2"));
    base.workload_description = Some("1000 rps 恒定负载".to_string());
    base
}

fn same_environment() -> ProfileBaseline {
    let mut other = baseline_cpu();
    other.profile_id = ProfileId::new();
    other
}

/// 负例一：CPU 与 wall-clock 不是同一个量，差分只出结论。
#[test]
fn a_cpu_profile_never_diffs_against_a_wall_clock_profile() {
    let base = baseline_cpu();
    let mut candidate = same_environment();
    candidate.profile_type = ProfileType::WallClockSampling;
    let context = context_for(&[("app", SVC, 1)]);
    let graph_a = graph(&context, &[(SVC, "run"), (SVC, "work")], 10.0);
    let graph_b = graph(&context, &[(SVC, "run"), (SVC, "work")], 30.0);

    let diff = Differ::compare(
        DiffKind::Baseline,
        &base,
        &candidate,
        ProfileMetric::TotalWeight,
    )
    .diff_graphs(&graph_a, &graph_b);

    assert_eq!(diff.verdict(), ComparabilityVerdict::NotComparable);
    assert!(
        diff.assessment()
            .differing
            .contains(&ComparisonDimension::ProfileType),
        "结论要说得出是哪一轴把它否掉的"
    );
    assert!(!diff.may_publish_numbers());
    assert!(
        diff.rows().is_empty(),
        "明细也是数字，NOT_COMPARABLE 下不得外流"
    );
    assert!(diff.comparison().is_none());
    assert!(diff.added().is_empty() && diff.removed().is_empty());
    assert!(diff.conclusion().contains("NOT_COMPARABLE"));
    assert!(
        diff.block_reason()
            .is_some_and(|text| text.contains("只输出结论")),
        "拒绝理由要指回报告口径：{:?}",
        diff.block_reason()
    );
}

/// 负例二：时间窗差分两侧窗口不同，没有声明分母就不出数字。
#[test]
fn a_time_window_diff_needs_a_declared_denominator() {
    let base = baseline_cpu();
    let candidate = same_environment();
    let context = context_for(&[("app", SVC, 1)]);
    let graph_a = graph(&context, &[(SVC, "run"), (SVC, "work")], 10.0);
    let graph_b = graph(&context, &[(SVC, "run"), (SVC, "work")], 40.0);

    let bare = Differ::compare(
        DiffKind::TimeWindow,
        &base,
        &candidate,
        ProfileMetric::SelfWeight,
    )
    .diff_graphs(&graph_a, &graph_b);
    assert_eq!(
        bare.verdict(),
        ComparabilityVerdict::NormalizationRequired,
        "窗口长度不同靠分母吸收，不是不可比"
    );
    assert!(
        !bare.may_publish_numbers(),
        "没声明分母就不许出数，否则正是 §12.4 禁止的裸缩放"
    );
    assert!(bare.rows().is_empty());
    assert_eq!(bare.comparison(), None);
    assert!(bare
        .block_reason()
        .is_some_and(|text| text.contains("归一化")));

    let declared = Differ::compare(
        DiffKind::TimeWindow,
        &base,
        &candidate,
        ProfileMetric::SelfWeight,
    )
    .with_denominators(Denominators::new(
        NormalizationStrategy::SamplingDuration,
        60.0,
        180.0,
        "剖析墙钟时长",
    ))
    .diff_graphs(&graph_a, &graph_b);
    assert!(declared.may_publish_numbers());
    assert!(declared.comparison().is_some());
    assert_eq!(
        declared.normalization().map(|n| n.strategy),
        Some(NormalizationStrategy::SamplingDuration)
    );
    let row = &declared.rows()[0];
    let scaled = row.normalized.expect("两侧分母都声明了就必须给出缩放值");
    assert!(
        (scaled.baseline - 10.0 / 60.0).abs() < 1e-9,
        "基线要按自己的分母缩放：{}",
        scaled.baseline
    );
    assert!(
        (scaled.candidate - 40.0 / 180.0).abs() < 1e-9,
        "候选要按自己的分母缩放：{}",
        scaled.candidate
    );
}

/// 负例三：负载不同却用「时长」当分母，就是把负载差压成看起来相等。
#[test]
fn a_workload_difference_cannot_be_masked_by_a_duration_denominator() {
    let base = baseline_cpu();
    let mut candidate = same_environment();
    candidate.workload_description = Some("5000 rps 突发".to_string());
    let context = context_for(&[("app", SVC, 1)]);
    let graph_a = graph(&context, &[(SVC, "run"), (SVC, "work")], 10.0);
    let graph_b = graph(&context, &[(SVC, "run"), (SVC, "work")], 20.0);

    let masked = Differ::compare(
        DiffKind::Baseline,
        &base,
        &candidate,
        ProfileMetric::SelfWeight,
    )
    .with_denominators(Denominators::new(
        NormalizationStrategy::SamplingDuration,
        60.0,
        60.0,
        "剖析墙钟时长",
    ))
    .diff_graphs(&graph_a, &graph_b);
    assert!(
        !masked.may_publish_numbers(),
        "§12.4 末条：不得用不含负载量的分母掩盖负载差异"
    );
    assert!(masked.rows().is_empty());
    assert!(masked
        .block_reason()
        .is_some_and(|text| text.contains("负载")));

    let honest = Differ::compare(
        DiffKind::Baseline,
        &base,
        &candidate,
        ProfileMetric::SelfWeight,
    )
    .with_denominators(Denominators::new(
        NormalizationStrategy::RequestCount,
        60_000.0,
        300_000.0,
        "服务端访问日志 req",
    ))
    .diff_graphs(&graph_a, &graph_b);
    assert!(
        honest.may_publish_numbers(),
        "以请求数为分母才是真的把两侧拉到同一个工量上"
    );
    let row = &honest.rows()[0];
    let scaled = row.normalized.expect("已声明两侧分母");
    assert_eq!(scaled.baseline, 10.0 / 60_000.0);
    assert_eq!(scaled.candidate, 20.0 / 300_000.0);
}

/// 版本差分必须能出数字，否则 §12.2 的差分本身被禁掉了。
#[test]
fn a_version_diff_warns_but_still_produces_numbers() {
    let mut base = baseline_cpu();
    base.application_version = Some(VersionInfo::new(VersionComponent::Dataset, "1.4.0"));
    let mut candidate = same_environment();
    candidate.application_version = Some(VersionInfo::new(VersionComponent::Dataset, "1.5.0"));
    let context = context_for(&[("app", SVC, 1), ("app", JOB, 1)]);
    let graph_a = graph(&context, &[(SVC, "run"), (SVC, "work")], 10.0);
    let graph_b = graph(
        &context,
        &[(SVC, "run"), (SVC, "work"), (JOB, "extra")],
        12.0,
    );

    let diff = Differ::compare(
        DiffKind::Version,
        &base,
        &candidate,
        ProfileMetric::SelfWeight,
    )
    .diff_graphs(&graph_a, &graph_b);

    assert_eq!(
        diff.verdict(),
        ComparabilityVerdict::ComparableWithWarning,
        "应用版本是警告档：差异必须随数字同现，但不否决比较"
    );
    assert!(diff.may_publish_numbers());
    assert!(diff
        .assessment()
        .differing
        .contains(&ComparisonDimension::ApplicationVersion));
    let added = diff.added();
    assert_eq!(added.len(), 1, "新热点必须被报成新增");
    assert_eq!(added[0].label(), "com/foo/Job.extra:()V");
    assert_eq!(
        diff.rows()
            .iter()
            .filter(|row| row.state == NodeState::Added)
            .count(),
        1
    );
    assert_eq!(diff.caveat(), "必须保留权重单位");
}

/// 消失与新增不能对称地伪装成「下降了 100%」——基线为零时倍数不可表达。
#[test]
fn emergence_from_zero_gives_a_direction_but_no_multiplier() {
    let base = baseline_cpu();
    let candidate = same_environment();
    let context = context_for(&[("app", SVC, 1)]);
    let graph_a = graph(&context, &[(SVC, "run"), (SVC, "work")], 10.0);
    let graph_b = graph(&context, &[(SVC, "run")], 0.0);
    let diff = Differ::compare(
        DiffKind::Baseline,
        &base,
        &candidate,
        ProfileMetric::SelfWeight,
    )
    .diff_graphs(&graph_a, &graph_b);
    let removed = diff.removed();
    let gone = *removed.first().expect("work 的 self 归到 0，应报成消失");
    let row = diff
        .rows()
        .iter()
        .find(|row| &row.key == gone)
        .expect("行存在");
    assert_eq!(row.state, NodeState::Removed);
    assert_eq!(
        row.candidate, None,
        "候选侧没有这个值——字段得诚实，补零只发生在差值里"
    );
    assert_eq!(
        row.value.map(|value| value.candidate),
        Some(0.0),
        "图穷尽时的消失可以写实为 0，这与「没测到」是两回事"
    );
    assert_eq!(row.ratio(), Some(0.0), "从 10 到 0 的倍数是 0，可以表达");

    // 反向：从无到有，基线为零 ⇒ 倍数不可用
    let reversed = Differ::compare(
        DiffKind::Baseline,
        &base,
        &candidate,
        ProfileMetric::SelfWeight,
    )
    .diff_graphs(&graph_b, &graph_a);
    let emerged = &reversed.rows()[reversed
        .rows()
        .iter()
        .position(|row| row.emerged_from_zero())
        .expect("必须有从无到有的一行")];
    assert_eq!(
        emerged.ratio(),
        None,
        "0 作分母的增幅是无穷，不得写成百分数"
    );
    assert_eq!(
        emerged.direction,
        Some(jpa_domain::profile::DifferenceDirection::Increased)
    );
}

/// 某一侧不穷尽（上游按 max_keys 溢写过）⇒ 缺失是未知，不是消失。
#[test]
fn an_incomplete_side_reports_absence_not_disappearance() {
    let base = baseline_cpu();
    let candidate = same_environment();
    let context = context_for(&[("app", SVC, 1)]);
    let full = graph(&context, &[(SVC, "run"), (SVC, "work")], 10.0);
    let truncated = graph(&context, &[(SVC, "run")], 10.0);
    let diff = Differ::compare(
        DiffKind::Baseline,
        &base,
        &candidate,
        ProfileMetric::SelfWeight,
    )
    .with_exhaustive(true, false)
    .diff_graphs(&full, &truncated);
    assert!(
        diff.removed().is_empty(),
        "候选侧不穷尽时不得报「消失」，那是把丢数据说成优化"
    );
    assert!(diff
        .rows()
        .iter()
        .any(|row| row.state == NodeState::Absent && row.value.is_none()));
    assert!(
        diff.assessment()
            .notes
            .iter()
            .any(|note| note.contains("不穷尽") && note.contains("候选")),
        "降级声明本身要进质量说明，否则报告看不出这是丢数据还是优化"
    );
}

/// 权重口径本身不同（毫秒 CPU vs 纳秒 wall）⇒ 两侧量的不是同一对象。
#[test]
fn conflicting_weight_semantics_downgrade_to_not_comparable() {
    let base = baseline_cpu();
    let candidate = same_environment();
    let context = context_for(&[("app", SVC, 1)]);
    let stack = java_stack(&[(SVC, "run", "()V"), (SVC, "work", "()V")], "app");
    let cpu = absorb_all(
        context.clone(),
        std::slice::from_ref(&stack),
        &cpu_weight(10.0),
    );
    let wall = absorb_all(context, std::slice::from_ref(&stack), &wall_weight(10.0));
    let diff = Differ::compare(
        DiffKind::Baseline,
        &base,
        &candidate,
        ProfileMetric::SelfWeight,
    )
    .diff_graphs(cpu.graph(), wall.graph());
    assert_eq!(diff.verdict(), ComparabilityVerdict::NotComparable);
    assert!(diff.rows().is_empty());
    assert!(diff
        .assessment()
        .notes
        .iter()
        .any(|note| note.contains("§18.3-6")));
}

/// 「拿不到 JDK 版本」不等于「JDK 版本不同」：信源不足只记不确定性。
#[test]
fn an_undeclared_axis_is_disclosed_as_uncertainty_not_as_a_difference() {
    let base = baseline_cpu();
    let mut candidate = same_environment();
    candidate.jdk_version = None;
    let diff = Differ::compare(
        DiffKind::Baseline,
        &base,
        &candidate,
        ProfileMetric::SelfWeight,
    )
    .diff_values(&[]);
    assert!(
        !diff
            .assessment()
            .differing
            .contains(&ComparisonDimension::JdkVersion),
        "一侧没声明不得判成差异，否则两份缺数据的数据被误判为不可比"
    );
    assert!(diff
        .assessment()
        .notes
        .iter()
        .any(|note| note.contains("JDK 版本") && note.contains("仅一侧声明")));
}

/// 运行时不同要记 `JvmParameters` 轴——参数表不住在 `ProfileBaseline` 里。
#[test]
fn a_different_runtime_environment_flags_the_jvm_parameter_axis() {
    let mut base = baseline_cpu();
    base.runtime_environment_id = Some(RuntimeEnvironmentId::new());
    let mut candidate = same_environment();
    candidate.runtime_environment_id = Some(RuntimeEnvironmentId::new());
    let diff = Differ::compare(
        DiffKind::Baseline,
        &base,
        &candidate,
        ProfileMetric::SelfWeight,
    )
    .diff_values(&[]);
    assert!(diff
        .assessment()
        .differing
        .contains(&ComparisonDimension::JvmParameters));
    assert_eq!(
        diff.verdict(),
        ComparabilityVerdict::ComparableWithWarning,
        "JVM 参数差是警告档：出数但必须同现差异轴"
    );
}

/// Profile Type 有一侧说不清时，不能声称「类型不同」，也不能声称可比。
#[test]
fn an_unstated_profile_type_never_proves_comparability() {
    let base = baseline_cpu();
    let mut candidate = same_environment();
    candidate.profile_type = ProfileType::Unknown;
    let diff = Differ::compare(
        DiffKind::Baseline,
        &base,
        &candidate,
        ProfileMetric::SelfWeight,
    )
    .diff_values(&[]);
    assert!(
        !diff
            .assessment()
            .differing
            .contains(&ComparisonDimension::ProfileType),
        "一侧是 Unknown ⇒ 这是未知，不是差异"
    );
    assert_eq!(
        diff.verdict(),
        ComparabilityVerdict::NormalizationRequired,
        "连在测什么都没讲清，至少要一个有来源的分母才许出数"
    );
}

const SVC: &str = "com/foo/Service";
const JOB: &str = "com/foo/Job";

/// 造一张聚合调用图：一条栈 `root;…;leaf`，权重全部落在末帧。
///
/// 只给一条栈是为了让 Self 归属唯一（叶子），差分要的是逐身份的确定数字。
/// `context` 由调用方传入且两侧共用：JVM 实例与 ClassLoader 标识都是身份分量，
/// 各建一份上下文会让本可对齐的身份变成「新增 + 消失」。
fn graph(context: &SymbolContext, frames: &[(&str, &str)], weight: f64) -> CallGraph {
    let names: Vec<(&str, &str, &str)> = frames
        .iter()
        .map(|(class, method)| (*class, *method, "()V"))
        .collect();
    let stacks = [java_stack(&names, "app")];
    absorb_all(context.clone(), &stacks, &cpu_weight(weight))
        .graph()
        .clone()
}
