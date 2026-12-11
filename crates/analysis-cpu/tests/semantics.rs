//! 采样语义硬约束的负例集（计划 Stage 3.5 / JPA-02-003 §9.5、§13.4）。
//!
//! # 为什么这个文件只写「被拒」而不写「算对」
//!
//! 正向数字由 `tests/golden_aggregation.rs` 逐条对账，那才是正确性来源。本文件
//! 守的是另一半：§13.4 的禁令一旦能在类型层被绕过，golden 表就只是「今天没写错」
//! 而不是「写不出错」。因此这里每条断言都形如「这样做必须报错」，而**报错的具体
//! 档位**也要断言——只断言 `is_err()` 等于允许实现退化成「一律拒绝」，那既掩盖
//! 真 bug，也让报告说不出原因（`Refusal` 的话术就是为报告写的）。
//!
//! # 五条硬禁令 → 用例映射（JPA-02-003 §13.4）
//!
//! | 禁令 | 用例 |
//! |---|---|
//! | CPU 与 wall-clock 分开统计 | `cpu_and_wall_aggregations_cannot_be_merged`、`wall_samples_are_refused_inside_a_cpu_aggregation` |
//! | 不同 Weight 语义不得无条件相加 | `same_unit_different_semantics_is_refused`、`different_units_are_refused` |
//! | 不同采样周期不得比较原始 count | `different_sampling_periods_do_not_compare_raw_counts` |
//! | 跨 Recording 不得相加 | `cross_recording_summing_is_refused` |
//! | 累计计数器不得累加 | `cumulative_counters_never_sum` |
//!
//! 另加三条「不得伪装」：§18.3-5 语义/类型相容
//! （`non_cpu_profile_carrying_cpu_semantics_is_not_admissible`、
//! `undeclared_weight_is_refused_rather_than_guessed`）、§18.3-4 的
//! Sample Count ≠ Invocation Count（`sample_counts_are_never_reported_as_time`、
//! `time_semantics_are_named_by_semantics_not_by_the_unit`）、§3.6 数值诚实
//! （`nan_and_negative_weights_never_reach_a_total`）。
//!
//! # 判据唯一入口
//!
//! 本文件**不复述任何谓词**。所有期望要么是「调 domain 的 `may_sum_with` /
//! `is_consistent_with` 得到的结论」，要么是 §9.5 明文规定的档位；两者的一致性
//! 由 `analysis_layer_refusals_agree_with_domain_verdict` 对账——那正是
//! `Refusal::DomainRefused` 存在的意义（防 §5.3 禁止的判据分叉）。

use jpa_analysis_cpu::aggregate::{AbsorbError, Aggregation, Aggregator, FrameKey, IdentityKind};
use jpa_analysis_cpu::context::{context_of, cumulative_scope, Refusal, Scope, Sum};
use jpa_analysis_cpu::metric::weight_metrics_for;
use jpa_domain::ids::{RecordingId, SampleId, StackId};
use jpa_domain::profile::{
    Frame, FrameType, JavaFrameIdentity, ProfileMetric, ProfileType, Sample, SampleWeight, Stack,
    StackStatus, SymbolizationStatus, ThreadAttribution, WeightSemantics, WeightUnit,
};
use jpa_kernel::Timestamp;

// ---------------------------------------------------------------------------
// 构造 helper
// ---------------------------------------------------------------------------

fn weight(value: f64, unit: WeightUnit, semantics: WeightSemantics) -> SampleWeight {
    SampleWeight::raw(value, unit, semantics)
}

fn sample_with(
    recording: RecordingId,
    value: f64,
    unit: WeightUnit,
    semantics: WeightSemantics,
) -> Sample {
    Sample::new(
        SampleId::new(),
        recording,
        Timestamp::from_unix_millis(1_700_000_000_000),
        weight(value, unit, semantics),
        "jdk.ExecutionSample",
    )
    .expect("original_event_type 非空")
}

/// 一条 CPU 时间样本（纳秒 + CpuTimeEstimate）。
fn cpu_sample(value: f64) -> Sample {
    sample_with(
        RecordingId::nil(),
        value,
        WeightUnit::Nanosecond,
        WeightSemantics::CpuTimeEstimate,
    )
}

/// 一条墙上时间样本（毫秒 + WallTimeEstimate）——GD-P13 的口径。
fn wall_sample(value: f64) -> Sample {
    sample_with(
        RecordingId::nil(),
        value,
        WeightUnit::Millisecond,
        WeightSemantics::WallTimeEstimate,
    )
}

/// 一条纯计数样本（Count + SampleCount）——collapsed 导出物的口径。
fn counted_sample(value: f64) -> Sample {
    sample_with(
        RecordingId::nil(),
        value,
        WeightUnit::Count,
        WeightSemantics::SampleCount,
    )
}

/// 把样本挂到栈上（归属关系是 absorb 的前置判定，不该占测试正文）。
fn pair(stack: &Stack, sample: &mut Sample) {
    sample.stack_reference = Some(stack.stack_id);
    sample.attribution = ThreadAttribution::Direct;
}

fn stack_of(recording: RecordingId, names: &[&str]) -> Stack {
    let mut stack = Stack::new(StackId::new(), recording, names.len() as u32);
    stack.stack_status = StackStatus::Complete;
    for (index, name) in names.iter().enumerate() {
        let mut frame = Frame::new(*name, index as u32, FrameType::MethodFrame);
        frame.symbol_name = Some((*name).to_string());
        stack.push_frame(frame);
    }
    stack
}

/// 同口径但属于另一个 Recording 的副本。
fn in_recording(sample: &Sample, recording: RecordingId) -> Sample {
    let mut clone = sample.clone();
    clone.recording_id = recording;
    clone.sample_id = SampleId::new();
    clone
}

fn scope_of(sample: &Sample, profile_type: ProfileType) -> Scope {
    Scope::of(sample, profile_type).expect("用例造的权重语义都自洽")
}

/// 只吸收了一条样本的聚合结果（够用来触发 merge 的口径判定）。
fn aggregation_of(profile_type: ProfileType, sample: &Sample, names: &[&str]) -> Aggregation {
    let stack = stack_of(sample.recording_id, names);
    let mut sample = sample.clone();
    pair(&stack, &mut sample);
    let mut aggregator = Aggregator::new(profile_type, 0);
    aggregator
        .absorb(&stack, &sample)
        .expect("首条合格样本建立口径");
    aggregator.finish().expect("有数据就能出结果")
}

fn symbol_only(name: &str) -> Frame {
    let mut frame = Frame::new(name.to_string(), 0, FrameType::MethodFrame);
    frame.symbol_name = Some(name.to_string());
    frame
}

fn with_identity(class: &str, method: &str, descriptor: &str, loader: &str) -> FrameKey {
    let mut frame = Frame::new(format!("{class}.{method}"), 0, FrameType::MethodFrame);
    frame.symbol_name = Some(format!("{class}.{method}"));
    frame.java_identity = Some(JavaFrameIdentity {
        class_identity: Some(format!("{class}@{loader}")),
        class_loader_identity: Some(loader.to_string()),
        class_name: Some(class.to_string()),
        method_name: Some(method.to_string()),
        method_descriptor: Some(descriptor.to_string()),
        class_version: None,
        code_location: None,
        symbolization: SymbolizationStatus::Resolved,
    });
    FrameKey::of(&frame)
}

// ---------------------------------------------------------------------------
// 禁令 1：CPU 与 wall-clock 分开统计
// ---------------------------------------------------------------------------

#[test]
fn cpu_and_wall_aggregations_cannot_be_merged() {
    let cpu = aggregation_of(
        ProfileType::CpuSampling,
        &cpu_sample(1_000.0),
        &["main", "hot"],
    );
    let wall = aggregation_of(
        ProfileType::WallClockSampling,
        &wall_sample(5.0),
        &["main", "sleep"],
    );

    // 单位也不同（纳秒 vs 毫秒），但 `Aggregation::merge_checked` 第一道就判
    // Profile 类型，所以报出的档位必须是 ProfileTypeMismatch——报告要照着它写话术。
    assert_eq!(
        cpu.clone().merge_checked(wall.clone()).err(),
        Some(Refusal::ProfileTypeMismatch)
    );
    assert_eq!(
        wall.clone().merge_checked(cpu.clone()).err(),
        Some(Refusal::ProfileTypeMismatch),
        "拒绝必须双向成立，否则会存在「先并 CPU 就行、先并 wall 就不行」的顺序依赖"
    );
    assert!(cpu.clone().merge(wall.clone()).is_none());

    // 被拒之后两侧数字原封不动——拒绝不是就地改写。
    assert_eq!(cpu.total_weight(), 1_000.0);
    assert_eq!(wall.total_weight(), 5.0);
}

#[test]
fn wall_samples_are_refused_inside_a_cpu_aggregation() {
    let mut aggregator = Aggregator::new(ProfileType::CpuSampling, 0);
    let stack = stack_of(RecordingId::nil(), &["main", "hot"]);
    let mut first = counted_sample(10.0);
    pair(&stack, &mut first);
    aggregator.absorb(&stack, &first).expect("首条建立口径");

    let wall_stack = stack_of(RecordingId::nil(), &["main", "sleep"]);
    let mut intruder = wall_sample(1_000.0);
    pair(&wall_stack, &mut intruder);

    assert_eq!(
        aggregator.absorb(&wall_stack, &intruder),
        Err(AbsorbError::Refused(Refusal::SemanticsMismatch))
    );
    // 被拒样本不进合计、不进条数，但「看到了」必须留痕。
    let aggregation = aggregator.finish().expect("口径已建立");
    assert_eq!(aggregation.total_weight(), 10.0);
    assert_eq!(aggregation.absorbed(), 1);
    assert_eq!(aggregation.observed(), 2);
    assert_eq!(aggregation.refusals().of(Refusal::SemanticsMismatch), 1);
    assert_eq!(
        aggregation.scope().context.semantics,
        WeightSemantics::SampleCount,
        "被拒样本不得反过来改写已建立的口径"
    );
}

#[test]
fn same_profile_type_is_not_a_blanket_pass() {
    // 反向上限：Profile 类型相同**不代表**可以相加，单位/语义还得各自过关。
    // 若实现把 profile_type 当成唯一守卫，这条会失败。
    let cpu_ns = scope_of(&cpu_sample(1.0), ProfileType::CpuSampling);
    let cpu_count = scope_of(&counted_sample(1.0), ProfileType::CpuSampling);
    assert_eq!(
        cpu_ns.merge_refusal(&cpu_count),
        Some(Refusal::UnitMismatch),
        "同为 CpuSampling 也不可把纳秒与条数相加"
    );
}

// ---------------------------------------------------------------------------
// 禁令 2：不同 Weight 语义不得无条件相加
// ---------------------------------------------------------------------------

#[test]
fn same_unit_different_semantics_is_refused() {
    // §13.4 最阴的一种：单位同为纳秒，语义一个是 CPU 时间一个是墙上时间。
    // 只看字段名或只看 `is_time()` 的实现会放行，这里必须拦住。
    let ns_cpu = weight(
        1_000.0,
        WeightUnit::Nanosecond,
        WeightSemantics::CpuTimeEstimate,
    );
    let ns_wall = weight(
        1_000.0,
        WeightUnit::Nanosecond,
        WeightSemantics::WallTimeEstimate,
    );
    let ns_contend = weight(
        1_000.0,
        WeightUnit::Nanosecond,
        WeightSemantics::ContentionTimeEstimate,
    );

    assert!(!ns_cpu.summable_with(&ns_wall));
    assert!(!ns_cpu.summable_with(&ns_contend));
    assert!(!ns_wall.summable_with(&ns_contend));

    // 本层逐条拆判的结论必须与 domain 一致，且停在 semantics 而不是往下漏。
    let left = context_of(&ns_cpu, ProfileType::CpuSampling).expect("CPU 观测带 CPU 语义，合法");
    let right =
        context_of(&ns_wall, ProfileType::MixedProfiling).expect("混合观测带墙上语义，合法");
    assert!(!left.may_sum_with(&right));
    assert_eq!(
        Scope {
            context: left,
            period_nanos: None,
        }
        .merge_refusal(&Scope {
            context: right,
            period_nanos: None,
        }),
        Some(Refusal::SemanticsMismatch)
    );
}

#[test]
fn different_units_are_refused() {
    let ns = scope_of(&cpu_sample(1.0), ProfileType::CpuSampling);
    let ms = scope_of(&wall_sample(1.0), ProfileType::MixedProfiling);
    assert_eq!(ns.merge_refusal(&ms), Some(Refusal::UnitMismatch));

    // 字节与条数也绝不互加（分配类 Profile 的常见误读）。
    let bytes = sample_with(
        RecordingId::nil(),
        4_096.0,
        WeightUnit::Byte,
        WeightSemantics::AllocationBytesEstimate,
    );
    let byte_scope = scope_of(&bytes, ProfileType::AllocationSampling);
    let count_scope = scope_of(&counted_sample(4_096.0), ProfileType::AllocationSampling);
    assert_eq!(
        byte_scope.merge_refusal(&count_scope),
        Some(Refusal::UnitMismatch),
        "「4096 字节」与「4096 条」数值相等但不是同一个量"
    );
}

#[test]
fn refused_merge_keeps_both_sides_intact() {
    // 被拒的合并不能吃掉任何一侧：一次失败合并若静默丢样本，分片 fold 就会
    // 「看起来跑通了但数字偏小」，那比直接报错难查得多。
    let left = Sum::starting(&counted_sample(10.0), ProfileType::CpuSampling).expect("合法口径");
    let right = Sum::starting(&wall_sample(5.0), ProfileType::WallClockSampling).expect("合法口径");
    assert!(!left.may_sum_with(&right), "用例前提：两者口径不同");

    let before_left = left.weight();
    let before_right = right.weight();
    let reason = left
        .clone()
        .merged(right.clone())
        .expect_err("不同口径的 Sum 不得合并");
    assert!(
        matches!(
            reason,
            Refusal::UnitMismatch | Refusal::SemanticsMismatch | Refusal::ProfileTypeMismatch
        ),
        "报了个不相干的档位：{reason:?}"
    );
    assert_eq!(left.weight(), before_left);
    assert_eq!(right.weight(), before_right);
    assert_eq!(left.count(), 1);
    assert_eq!(right.count(), 1);
}

// ---------------------------------------------------------------------------
// 禁令 3：不同采样周期不得比较原始 count
// ---------------------------------------------------------------------------

#[test]
fn different_sampling_periods_do_not_compare_raw_counts() {
    // 10 Hz vs 500 Hz：同样「100 条样本」代表的东西完全不同。
    let slow = scope_of(&counted_sample(100.0), ProfileType::CpuSampling).with_period(100_000_000);
    let fast = scope_of(&counted_sample(100.0), ProfileType::CpuSampling).with_period(2_000_000);
    assert!(slow.period_is_declared() && fast.period_is_declared());
    assert_eq!(slow.merge_refusal(&fast), Some(Refusal::PeriodMismatch));
    assert_eq!(fast.merge_refusal(&slow), Some(Refusal::PeriodMismatch));

    // 周期相同则放行——禁令不是「一律不许」。
    let same = scope_of(&counted_sample(100.0), ProfileType::CpuSampling).with_period(2_000_000);
    assert_eq!(fast.merge_refusal(&same), None);

    // 一侧未声明周期：collapsed 导出物就是这种。此时**不禁止**合并，
    // 但 `period_is_declared()` 为假，报告侧必须把「周期未知」披露出去。
    let undeclared = scope_of(&counted_sample(100.0), ProfileType::CpuSampling);
    assert!(!undeclared.period_is_declared());
    assert_eq!(
        fast.merge_refusal(&undeclared),
        None,
        "未声明 ≠ 声明为不同值：把它当拒绝会误伤 collapsed 的分片合并"
    );

    // 时间语义不受此禁令约束：纳秒权重与采样频率无关（§13.4 第 3 条只辖计数）。
    let slow_cpu =
        scope_of(&cpu_sample(1_000.0), ProfileType::CpuSampling).with_period(100_000_000);
    let fast_cpu = scope_of(&cpu_sample(1_000.0), ProfileType::CpuSampling).with_period(2_000_000);
    assert_eq!(
        slow_cpu.merge_refusal(&fast_cpu),
        None,
        "对时间权重施加 count 禁令会造成无谓拒绝"
    );
}

// ---------------------------------------------------------------------------
// 禁令 4：跨 Recording 不得相加
// ---------------------------------------------------------------------------

#[test]
fn cross_recording_summing_is_refused() {
    let left_rec = RecordingId::new();
    let right_rec = RecordingId::new();

    let mut left = scope_of(&counted_sample(10.0), ProfileType::CpuSampling);
    let mut right = scope_of(&counted_sample(10.0), ProfileType::CpuSampling);
    left.context.recording_id = left_rec;
    right.context.recording_id = right_rec;
    assert_eq!(left.merge_refusal(&right), Some(Refusal::RecordingMismatch));
    assert!(!left.context.may_sum_with(&right.context));

    // 同一 Recording 必须放行，否则禁令成了「什么都合不了」的摆设。
    let mut twin = left.clone();
    twin.context.recording_id = left_rec;
    assert_eq!(left.merge_refusal(&twin), None);

    // 样本级：把 A 的栈配 B 的样本一起 absorb，同样是拒绝。
    let stack = stack_of(left_rec, &["main", "hot"]);
    let mut foreign = in_recording(&counted_sample(10.0), right_rec);
    pair(&stack, &mut foreign);
    let mut aggregator = Aggregator::new(ProfileType::CpuSampling, 0);
    assert_eq!(
        aggregator.absorb(&stack, &foreign),
        Err(AbsorbError::RecordingMismatch)
    );
    assert_eq!(
        aggregator.refusals().of(Refusal::RecordingMismatch),
        1,
        "§9.5-4 的拒绝要在账面留痕，不能只是静默丢弃"
    );
}

// ---------------------------------------------------------------------------
// 禁令 5：累计计数器不得累加
// ---------------------------------------------------------------------------

#[test]
fn cumulative_counters_never_sum() {
    // 唯一能造出 `is_cumulative_counter` 的入口是 `cumulative_scope`，
    // 于是「谁把样本当成了计数器」在代码里可 grep，而不是散落在各处赋值。
    let plain = scope_of(&counted_sample(10.0), ProfileType::CpuSampling);
    let counter = cumulative_scope(&counted_sample(10.0).weight, ProfileType::CpuSampling)
        .expect("计数口径合法");
    assert!(counter.context.is_cumulative_counter);

    assert_eq!(
        plain.merge_refusal(&counter),
        Some(Refusal::CumulativeCounter)
    );
    assert_eq!(
        counter.merge_refusal(&plain),
        Some(Refusal::CumulativeCounter),
        "单向拒绝会留下「先加谁谁赢」的顺序依赖"
    );
    assert_eq!(
        counter.merge_refusal(&counter.clone()),
        Some(Refusal::CumulativeCounter),
        "两个计数器相加同样错——缺区间信息就无从判断是否重叠"
    );
    assert!(!counter.context.may_sum_with(&plain.context));
}

// ---------------------------------------------------------------------------
// §18.3-5：语义与 Profile 类型相容（不得按字段名判定）
// ---------------------------------------------------------------------------

#[test]
fn non_cpu_profile_carrying_cpu_semantics_is_not_admissible() {
    // wall-clock 观测携带 CPU 时间语义 = 采集器语义冲突，整条不可参与求和。
    let conflicting = weight(
        1_000.0,
        WeightUnit::Nanosecond,
        WeightSemantics::CpuTimeEstimate,
    );
    assert!(
        !conflicting.is_consistent_with(ProfileType::WallClockSampling),
        "domain 判据本身必须为假，否则后面的断言没有意义"
    );
    assert!(
        context_of(&conflicting, ProfileType::WallClockSampling).is_none(),
        "本层不得替样本猜一个能过的口径"
    );
    // 同一权重放到 CPU 观测下就合法——拒绝的理由是「类型不相容」而非「数值可疑」。
    assert!(context_of(&conflicting, ProfileType::CpuSampling).is_some());
    assert!(context_of(&conflicting, ProfileType::MixedProfiling).is_some());

    let stack = stack_of(RecordingId::nil(), &["main"]);
    let mut sample = conflicting_sample();
    pair(&stack, &mut sample);
    let mut aggregator = Aggregator::new(ProfileType::WallClockSampling, 0);
    assert_eq!(
        aggregator.absorb(&stack, &sample),
        Err(AbsorbError::Refused(Refusal::WeightInconsistent))
    );
    assert!(aggregator.scope().is_none(), "全拒时不得有口径");
    assert_eq!(aggregator.observed(), 1);
    assert_eq!(aggregator.absorbed(), 0);
    assert_eq!(aggregator.refusals().of(Refusal::WeightInconsistent), 1);
    assert!(aggregator.finish().is_none(), "全拒时不得出聚合结果");
}

fn conflicting_sample() -> Sample {
    sample_with(
        RecordingId::nil(),
        1_000.0,
        WeightUnit::Nanosecond,
        WeightSemantics::CpuTimeEstimate,
    )
}

#[test]
fn undeclared_weight_is_refused_rather_than_guessed() {
    // §18.3-5：单位/语义未声明的权重不可参与任何求和，也不得被补一个默认值。
    let unknown = weight(1.0, WeightUnit::Unknown, WeightSemantics::Unknown);
    assert!(!unknown.is_valid());
    assert!(context_of(&unknown, ProfileType::CpuSampling).is_none());

    // 单位合法但语义 Unknown：`semantics.unit_is_compatible(Count)` 为假 → 仍不合法。
    let stack = stack_of(RecordingId::nil(), &["main"]);
    let mut sample = sample_with(
        RecordingId::nil(),
        1.0,
        WeightUnit::Count,
        WeightSemantics::Unknown,
    );
    pair(&stack, &mut sample);
    let mut aggregator = Aggregator::new(ProfileType::CpuSampling, 0);
    assert_eq!(
        aggregator.absorb(&stack, &sample),
        Err(AbsorbError::Refused(Refusal::WeightNotDeclared))
    );
    assert_eq!(aggregator.refusals().of(Refusal::WeightNotDeclared), 1);
    assert!(aggregator.finish().is_none());
}

// ---------------------------------------------------------------------------
// §18.3-4：Sample Count 永不冒充时间 / 调用次数
// ---------------------------------------------------------------------------

#[test]
fn sample_counts_are_never_reported_as_time() {
    let (self_metric, total_metric) =
        weight_metrics_for(WeightUnit::Count, WeightSemantics::SampleCount);
    assert_eq!(self_metric, ProfileMetric::SelfWeight);
    assert_eq!(total_metric, ProfileMetric::TotalWeight);
    for metric in [self_metric, total_metric] {
        assert!(
            !metric.counts_as_time(),
            "计数口径被标成时间指标就是 §18.3-4 的违例"
        );
    }
    // 计数权重换算不出时长，且这不是「换算失败」而是「压根不该换算」。
    assert_eq!(
        weight(5.0, WeightUnit::Count, WeightSemantics::SampleCount).as_duration(),
        None
    );
    // 十个 §9.4 指标里「算时间」与「是计数」必须互斥——出现交集说明口径表自相矛盾。
    assert_eq!(ProfileMetric::ALL.len(), 10);
    for metric in ProfileMetric::ALL {
        let is_count_like = matches!(
            metric,
            ProfileMetric::SampleCount
                | ProfileMetric::SelfSampleCount
                | ProfileMetric::TotalSampleCount
                | ProfileMetric::InvocationCount
        );
        assert!(
            !(metric.counts_as_time() && is_count_like),
            "{metric:?} 既算时间又是计数"
        );
    }
    // 事件计数同理。
    let events = weight(3.0, WeightUnit::Count, WeightSemantics::EventCount);
    assert_eq!(events.as_duration(), None);
    assert!(
        !weight_metrics_for(WeightUnit::Count, WeightSemantics::EventCount)
            .0
            .counts_as_time()
    );
}

#[test]
fn time_semantics_are_named_by_semantics_not_by_the_unit() {
    // 同样是纳秒：CPU 语义出 CPU 时间，墙上语义出墙上时间。
    // 若实现按「单位是纳秒」判定，两者会撞成同一个指标名。
    assert_eq!(
        weight_metrics_for(WeightUnit::Nanosecond, WeightSemantics::CpuTimeEstimate),
        (ProfileMetric::SelfCpuTime, ProfileMetric::TotalCpuTime)
    );
    assert_eq!(
        weight_metrics_for(WeightUnit::Nanosecond, WeightSemantics::WallTimeEstimate),
        (ProfileMetric::SelfWallTime, ProfileMetric::TotalWallTime)
    );
    // 争用时间有 time 语义但 §9.4 没有对应指标：宁可退回通用的 Weight，
    // 也不许凭空造一个 `SelfContentionTime`（那会悄悄扩指标表）。
    assert_eq!(
        weight_metrics_for(
            WeightUnit::Microsecond,
            WeightSemantics::ContentionTimeEstimate
        ),
        (ProfileMetric::SelfWeight, ProfileMetric::TotalWeight)
    );
    // 字节数即使数值再像也不得进时间指标。
    assert_eq!(
        weight_metrics_for(WeightUnit::Byte, WeightSemantics::AllocationBytesEstimate),
        (ProfileMetric::SelfWeight, ProfileMetric::TotalWeight)
    );
    for metric in [ProfileMetric::SelfCpuTime, ProfileMetric::SelfWallTime] {
        assert!(metric.counts_as_time());
    }
}

// ---------------------------------------------------------------------------
// §3.6：数值诚实——NaN / 负值不得污染合计
// ---------------------------------------------------------------------------

#[test]
fn nan_and_negative_weights_never_reach_a_total() {
    let mut aggregator = Aggregator::new(ProfileType::CpuSampling, 0);
    let stack = stack_of(RecordingId::nil(), &["main", "hot"]);

    let mut ok = counted_sample(10.0);
    pair(&stack, &mut ok);
    aggregator.absorb(&stack, &ok).expect("首条建立口径");

    let mut nan = counted_sample(f64::NAN);
    pair(&stack, &mut nan);
    assert_eq!(
        aggregator.absorb(&stack, &nan),
        Err(AbsorbError::Refused(Refusal::NotFinite)),
        "`NaN < 0.0` 为假，判定顺序必须是「非有限」在前，否则 NaN 漏网"
    );

    let mut inf = counted_sample(f64::INFINITY);
    pair(&stack, &mut inf);
    assert_eq!(
        aggregator.absorb(&stack, &inf),
        Err(AbsorbError::Refused(Refusal::NotFinite))
    );

    let mut negative = counted_sample(-1.0);
    pair(&stack, &mut negative);
    assert_eq!(
        aggregator.absorb(&stack, &negative),
        Err(AbsorbError::Refused(Refusal::Negative))
    );

    let aggregation = aggregator.finish().expect("已有合格样本");
    assert_eq!(aggregation.total_weight(), 10.0, "合计不得被 NaN 毒化");
    assert!(aggregation.total_weight().is_finite());
    assert_eq!(aggregation.absorbed(), 1);
    assert_eq!(aggregation.observed(), 4);
    assert_eq!(aggregation.refusals().of(Refusal::NotFinite), 2);
    assert_eq!(aggregation.refusals().of(Refusal::Negative), 1);
    assert!(aggregation.weight_is_exact());

    // 已汇总的中间量走同一道闸。
    let mut sum = Sum::starting(&counted_sample(1.0), ProfileType::CpuSampling).expect("合法");
    assert_eq!(
        sum.absorb_aggregate(f64::NAN, false, 3),
        Err(Refusal::NotFinite)
    );
    assert_eq!(sum.absorb_aggregate(-2.0, true, 1), Err(Refusal::Negative));
    assert_eq!(sum.weight(), 1.0, "被拒的聚合量一分都不能进");
    assert_eq!(sum.rejected(), 2);

    // 溢出成 inf 的合计同样不可入表（报告里出现 inf 与出现 NaN 一样是废数）。
    let big = Sum::starting(&counted_sample(f64::MAX), ProfileType::CpuSampling).expect("合法");
    assert_eq!(
        big.clone().merged(big.clone()).err(),
        Some(Refusal::NotFinite)
    );
    assert!(big.weight().is_finite());
}

// ---------------------------------------------------------------------------
// 穷举与两层判据一致性
// ---------------------------------------------------------------------------

#[test]
fn refusal_variants_are_exhaustive_and_each_explains_itself() {
    assert_eq!(
        Refusal::ALL.len(),
        11,
        "拒绝原因集合变化要同步报告模板与 §9.5 的六条口径"
    );
    let mut texts: Vec<&str> = Vec::new();
    for reason in Refusal::ALL {
        assert!(Refusal::ALL.contains(&reason), "{reason:?} 漏登记");
        let text = reason.explanation();
        assert!(!text.is_empty(), "{reason:?} 缺话术");
        assert!(
            text.chars().count() >= 10,
            "{reason:?} 的话术短到无法独立读懂：{text}"
        );
        assert!(
            !text.contains("TODO") && !text.contains('{'),
            "{reason:?} 的话术含占位符：{text}"
        );
        texts.push(text);
    }
    texts.sort_unstable();
    let before = texts.len();
    texts.dedup();
    assert_eq!(before, texts.len(), "两条拒绝原因说了同一句话");
}

#[test]
fn analysis_layer_refusals_agree_with_domain_verdict() {
    // 两层判据的关系是**单向包含**而不是相等，这条必须写准：
    //
    // 1. domain 拒绝 ⇒ 本层也必须拒绝，且报出的档位要指到具体那一条禁令
    //    （报 `DomainRefused` 就意味着本层的逐条拆分漏了 domain 的一项）。
    // 2. 本层放行 ⇒ domain 也必须放行（本层不得比 domain 更宽）。
    // 3. 本层可以多拒的**只有一档**：`PeriodMismatch`。采样周期不在
    //    `AggregationContext` 里（`context.rs` 头注已声明 domain 侧无此字段），
    //    §13.4 第 3 条只能在这一层兜住——这是加性职责，不是判据分叉。
    let base = scope_of(&counted_sample(1.0), ProfileType::CpuSampling);
    let mut other_recording = base.clone();
    other_recording.context.recording_id = RecordingId::new();
    let mut ns = base.clone();
    ns.context.unit = WeightUnit::Nanosecond;
    ns.context.semantics = WeightSemantics::CpuTimeEstimate;
    let scenarios: Vec<(&str, Scope, Scope)> = vec![
        ("同一口径", base.clone(), base.clone()),
        (
            "Profile 类型不同",
            base.clone(),
            scope_of(&counted_sample(1.0), ProfileType::WallClockSampling),
        ),
        (
            "单位不同",
            base.clone(),
            scope_of(&cpu_sample(1.0), ProfileType::CpuSampling),
        ),
        (
            "单位与语义都不同",
            base.clone(),
            scope_of(&wall_sample(1.0), ProfileType::MixedProfiling),
        ),
        ("语义相同但单位是时间", ns.clone(), base.clone()),
        (
            "累计计数器",
            base.clone(),
            cumulative_scope(&counted_sample(1.0).weight, ProfileType::CpuSampling)
                .expect("合法计数口径"),
        ),
        ("跨 Recording", base.clone(), other_recording),
        (
            "周期不同的计数",
            base.clone().with_period(1_000_000),
            base.clone().with_period(2_000_000),
        ),
        (
            "周期相同的计数",
            base.clone().with_period(1_000_000),
            base.clone().with_period(1_000_000),
        ),
        (
            "一侧未声明周期",
            base.clone().with_period(1_000_000),
            base.clone(),
        ),
    ];

    for (label, left, right) in scenarios {
        let ours = left.merge_refusal(&right);
        let theirs = left.context.may_sum_with(&right.context);
        if !theirs {
            assert!(ours.is_some(), "{label}：domain 已拒绝而本层未拒绝，属漏判");
        }
        if ours.is_none() {
            assert!(
                theirs,
                "{label}：本层放行而 domain 拒绝，本层比 domain 更宽"
            );
        }
        if let Some(reason) = ours {
            assert_ne!(
                reason,
                Refusal::DomainRefused,
                "{label}：走到了 DomainRefused，说明逐条拆分漏了 domain 的某一项"
            );
            if theirs {
                assert_eq!(
                    reason,
                    Refusal::PeriodMismatch,
                    "{label}：domain 说可加而本层额外拒绝，只允许是周期禁令"
                );
            }
        }
    }
}

#[test]
fn sum_may_sum_with_delegates_to_the_scope_verdict() {
    // [`Sum::may_sum_with`] 不许自己另写判据。
    let cpu = Sum::starting(&cpu_sample(1.0), ProfileType::CpuSampling).expect("合法");
    let wall = Sum::starting(&wall_sample(1.0), ProfileType::WallClockSampling).expect("合法");
    assert!(!cpu.may_sum_with(&wall));
    let cpu_again = Sum::starting(&cpu_sample(2.0), ProfileType::CpuSampling).expect("合法");
    assert!(cpu.may_sum_with(&cpu_again), "同口径必须可加，否则禁令过头");
    assert_eq!(cpu.unit(), WeightUnit::Nanosecond);
    assert_eq!(cpu.semantics(), WeightSemantics::CpuTimeEstimate);
    assert_eq!(cpu.count(), 1);
    assert_eq!(cpu.rejected(), 0);
}

// ---------------------------------------------------------------------------
// §18.1-5：身份档位——同名合并不等于同一方法
// ---------------------------------------------------------------------------

#[test]
fn name_only_keys_merge_but_cannot_claim_one_method() {
    // collapsed 没有 ClassLoader/描述符，键必然落在 NameOnly：允许合并，
    // 但**不许**对外声称「同一个方法」。
    assert_eq!(IdentityKind::ALL.len(), 3);
    assert!(!IdentityKind::NameOnly.may_claim_same_method());
    assert!(IdentityKind::Admissible.may_claim_same_method());
    assert!(!IdentityKind::Anonymous.may_claim_same_method());
    for kind in IdentityKind::ALL {
        assert!(!kind.explanation().is_empty(), "{kind:?} 缺话术");
    }

    let overload = with_identity("com.foo.Bar", "run", "()V", "cl-1");
    let other_loader = with_identity("com.foo.Bar", "run", "(I)V", "cl-2");
    assert_eq!(overload.identity(), IdentityKind::Admissible);
    assert_ne!(
        overload, other_loader,
        "重载 + 多 ClassLoader 在可归属身份下必须分成两个键"
    );

    // 同一批数据退化成只有符号名时会被并成一个键——这是允许的行为（否则同名帧
    // 根本无法聚合），但必须能被识别出来，报告才敢说「可能误合并」。
    let keys: Vec<FrameKey> = ["com.foo.Bar.run", "com.foo.Bar.run"]
        .iter()
        .map(|name| FrameKey::of(&symbol_only(name)))
        .collect();
    assert_eq!(keys[0], keys[1], "同名即同键（NameOnly 的既定语义）");
    assert_eq!(keys[0].identity(), IdentityKind::NameOnly);
    assert!(!keys[0].identity().may_claim_same_method());
    assert_eq!(keys[0].derived_class(), Some("com.foo.Bar"));
}

#[test]
fn empty_stack_and_orphan_sample_are_structurally_refused() {
    // 与语义无关、但同属「不能算」的负例：空栈既无 Self 也无 Total，
    // 聚合它等于造数；样本指向别的栈则归属关系本身就是假的。
    let empty = Stack::new(StackId::new(), RecordingId::nil(), 0);
    let mut sample = counted_sample(10.0);
    pair(&empty, &mut sample);
    let mut aggregator = Aggregator::new(ProfileType::CpuSampling, 0);
    assert_eq!(
        aggregator.absorb(&empty, &sample),
        Err(AbsorbError::EmptyStack)
    );

    let stack = stack_of(RecordingId::nil(), &["main"]);
    let mut orphan = counted_sample(10.0);
    orphan.stack_reference = Some(StackId::new());
    assert_eq!(
        aggregator.absorb(&stack, &orphan),
        Err(AbsorbError::StackMismatch)
    );
    assert_eq!(aggregator.observed(), 2);
    assert_eq!(aggregator.absorbed(), 0);
    assert!(aggregator.finish().is_none(), "全拒之后不该有产物");
}

#[test]
fn every_refusal_but_the_drift_guard_is_reachable() {
    // 反向穷举：`Refusal::ALL` 里不许躺着「写出来但永远报不出」的档位——
    // 那意味着报告模板永久缺一格，或某条 §9.5 禁令形同虚设。
    // `DomainRefused` 例外：它只在两层判据漂移时出现，正常输入必须报不到
    // （由 `analysis_layer_refusals_agree_with_domain_verdict` 守）。
    let base = scope_of(&counted_sample(1.0), ProfileType::CpuSampling);
    let mut other_recording = base.clone();
    other_recording.context.recording_id = RecordingId::new();
    let mut ns = base.clone();
    ns.context.unit = WeightUnit::Nanosecond;
    ns.context.semantics = WeightSemantics::CpuTimeEstimate;

    let mut reached: Vec<Refusal> = Vec::new();
    reached.extend(base.merge_refusal(&scope_of(&cpu_sample(1.0), ProfileType::CpuSampling)));
    reached.extend(base.merge_refusal(&scope_of(
        &counted_sample(1.0),
        ProfileType::WallClockSampling,
    )));
    // 语义档位必须「同单位」才轮得到——`merge_refusal` 是 unit → semantics 的顺序。
    let mut ns_wall = ns.clone();
    ns_wall.context.semantics = WeightSemantics::WallTimeEstimate;
    reached.extend(ns.merge_refusal(&ns_wall));
    reached.extend(base.merge_refusal(&other_recording));
    reached.extend(
        cumulative_scope(&counted_sample(1.0).weight, ProfileType::CpuSampling)
            .expect("合法")
            .merge_refusal(&base),
    );
    reached.extend(
        base.clone()
            .with_period(1_000)
            .merge_refusal(&base.clone().with_period(2_000)),
    );
    reached.extend(Sum::starting(&unknown_sample(), ProfileType::CpuSampling).err());
    reached.extend(Sum::starting(&conflicting_sample(), ProfileType::WallClockSampling).err());
    reached.extend(
        Sum::zero(base.clone())
            .absorb(&counted_sample(f64::NAN))
            .err(),
    );
    reached.extend(Sum::zero(base.clone()).absorb(&counted_sample(-1.0)).err());

    reached.sort();
    reached.dedup();
    for reason in Refusal::ALL {
        assert!(
            reached.contains(&reason) || reason == Refusal::DomainRefused,
            "{reason:?} 无法由任何真实输入触发：要么是实现里的死代码，要么是 §9.5 该条禁令落了空"
        );
    }
    assert!(!reached.contains(&Refusal::DomainRefused));
}

fn unknown_sample() -> Sample {
    sample_with(
        RecordingId::nil(),
        1.0,
        WeightUnit::Unknown,
        WeightSemantics::Unknown,
    )
}
