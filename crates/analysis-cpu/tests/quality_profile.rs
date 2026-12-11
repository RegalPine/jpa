//! WP-P4-03 侧的 Profile 质量检测验收（计划 §Stage 2.3）。
//!
//! 四维各自的**正例 + 负例**都在这里：正例证明健康数据不会被误报，
//! 负例证明脏数据一定被抓出来并落到正确的维度上。测试不写「期望分数」——
//! 本层不打分（`profile.rs:1554`），只断言观测计数与维度归属。

use jpa_analysis_cpu::quality::{self, Assessment, Category, Input, Observations};
use jpa_domain::ids::{RecordingId, SampleId, StackId};
use jpa_domain::profile::{
    Frame, FrameOrigin, FrameType, ProfileType, Sample, SampleType, SamplingLoss, Stack,
    StackStatus, SymbolizationStatus, ThreadAttribution, ThreadReference,
};
use jpa_domain::quality::{ProfileQualityDimension, QualityIssue};
use jpa_kernel::{JvmInstanceId, QualityState, Severity, Timestamp};

// --------------------------------------------------------------------------------------
// 构造器
// --------------------------------------------------------------------------------------

fn at(millis: i64) -> Timestamp {
    Timestamp::from_unix_millis(millis)
}

fn cpu_weight(value: f64) -> jpa_domain::profile::SampleWeight {
    jpa_domain::profile::SampleWeight::raw(
        value,
        jpa_domain::profile::WeightUnit::Nanosecond,
        jpa_domain::profile::WeightSemantics::CpuTimeEstimate,
    )
}

/// 一条最小可用的健康样本。
fn healthy(stack: StackId, millis: i64) -> Sample {
    let mut sample = Sample::new(
        SampleId::new(),
        RecordingId::new(),
        at(millis),
        cpu_weight(10.0),
        "collapsed",
    )
    .expect("必填四项齐备");
    sample.sample_type = SampleType::CpuSample;
    sample.stack_reference = Some(stack);
    sample.attribution = ThreadAttribution::Direct;
    sample.thread_reference = Some(ThreadReference {
        jvm_thread_identity: Some("1".to_string()),
        os_thread_identity: None,
        thread_name: Some("main".to_string()),
        thread_id: None,
        thread_lifecycle: None,
        thread_type: None,
    });
    sample.source_sample_id = Some(format!("line-{millis}"));
    sample.sample_quality = QualityState::Observed;
    sample
}

fn frame(index: u32) -> Frame {
    let mut frame = Frame::new(format!("frame-{index}"), index, FrameType::JvmInternalFrame);
    frame.symbolization_status = SymbolizationStatus::Resolved;
    frame.frame_origin = FrameOrigin::Jvm;
    frame.symbol_name = Some(format!("com.example.A#m{index}"));
    frame
}

/// 一条完整自洽的栈。
fn complete_stack(recording: RecordingId) -> Stack {
    let mut stack = Stack::new(StackId::new(), recording, 0);
    stack.stack_status = StackStatus::Complete;
    stack.symbolization_status = SymbolizationStatus::Resolved;
    for index in 0..3 {
        stack.push_frame(frame(index));
    }
    stack
}

fn no_loss() -> SamplingLoss {
    SamplingLoss {
        lost_count: Some(0),
        lost_ratio: Some(0.0),
        reason: None,
        estimable: Some(true),
        estimation_method: None,
    }
}

/// 健康输入：一条栈 + 引用它的两条样本 + 采集器明确报了「无丢样」。
fn healthy_fixture() -> (Vec<Sample>, Stack) {
    let recording = RecordingId::new();
    let stack = complete_stack(recording);
    let samples = vec![
        healthy(stack.stack_id, 1_700_000_000_000),
        healthy(stack.stack_id, 1_700_000_000_100),
    ];
    (samples, stack)
}

fn assess(samples: &[Sample], stacks: &[Stack], loss: Option<&SamplingLoss>) -> Assessment {
    let mut input = Input::new("profile-under-test", samples, stacks)
        .with_profile_type(ProfileType::CpuSampling);
    if let Some(loss) = loss {
        input = input.with_sampling_loss(loss);
    }
    quality::assess(&input)
}

// --------------------------------------------------------------------------------------
// 类别 1：丢样
// --------------------------------------------------------------------------------------

#[test]
fn absent_sampling_loss_report_is_a_finding_not_a_pass() {
    let (samples, stack) = healthy_fixture();
    let outcome = assess(&samples, &[stack], None);
    let findings = outcome.findings_of(Category::SamplingLoss);
    assert_eq!(findings.len(), 1, "未报告必须成一条发现");
    assert_eq!(findings[0].issue, QualityIssue::DroppedSample);
    assert_eq!(findings[0].severity, Severity::Info, "未报告不等于有问题");
    assert_eq!(
        findings[0].affected, None,
        "不知道就是不知道，不得填 0 冒充无影响"
    );
    assert!(
        findings[0].detail.contains("不默认无丢样"),
        "{}",
        findings[0].detail
    );
}

#[test]
fn reported_loss_keeps_count_ratio_and_reason() {
    let (samples, stack) = healthy_fixture();
    let loss = SamplingLoss {
        lost_count: Some(120),
        lost_ratio: Some(0.4),
        reason: Some("buffer overflow".to_string()),
        estimable: Some(false),
        estimation_method: None,
    };
    let outcome = assess(&samples, &[stack], Some(&loss));
    let findings = outcome.findings_of(Category::SamplingLoss);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].affected, Some(120));
    assert_eq!(findings[0].severity, Severity::Medium, "40% 丢样是中等偏上");
    assert!(findings[0].detail.contains("buffer overflow"));
    assert!(
        findings[0].detail.contains("下界"),
        "声明不可估算时必须说明合计是下界：{}",
        findings[0].detail
    );
    // 「丢样统计：受影响样本数」字段取采集器确数，不反推
    assert_eq!(outcome.summary.affected_samples, Some(120));
}

#[test]
fn ratio_without_count_is_recorded_as_unknown_affected() {
    let (samples, stack) = healthy_fixture();
    let loss = SamplingLoss {
        lost_count: None,
        lost_ratio: Some(0.9),
        reason: Some("perf事件被丢弃".to_string()),
        estimable: Some(true),
        estimation_method: None,
    };
    let outcome = assess(&samples, &[stack], Some(&loss));
    let findings = outcome.findings_of(Category::SamplingLoss);
    assert_eq!(findings.len(), 1);
    assert_eq!(findings[0].affected, None, "有比例没数量时不得换算成条数");
    assert_eq!(outcome.summary.affected_samples, None);
}

#[test]
fn fully_silent_loss_record_is_equivalent_to_absent() {
    let (samples, stack) = healthy_fixture();
    let outcome = assess(&samples, &[stack], Some(&SamplingLoss::unknown()));
    let findings = outcome.findings_of(Category::SamplingLoss);
    assert_eq!(findings.len(), 1, "四项全空即未报告");
    assert!(
        findings[0].detail.contains("四项全空"),
        "{}",
        findings[0].detail
    );
}

// --------------------------------------------------------------------------------------
// 类别 2：时间异常
// --------------------------------------------------------------------------------------

#[test]
fn session_time_inversion_is_reported_as_invalid_timestamp() {
    use jpa_domain::ids::ProfileSessionId;
    use jpa_domain::profile::{ProfileSession, SessionStatus};
    let (samples, stack) = healthy_fixture();
    let mut session = ProfileSession::new(
        ProfileSessionId::new(),
        JvmInstanceId::new(),
        ProfileType::CpuSampling,
        at(1_700_000_000_000),
    );
    session.end_time = Some(at(1_699_999_999_000));
    session.session_status = SessionStatus::Completed;
    let stacks = [stack];
    let input = Input::new("profile-under-test", &samples, &stacks)
        .with_profile_type(ProfileType::CpuSampling)
        .with_session(&session);
    let outcome = quality::assess(&input);
    let findings = outcome.findings_of(Category::TimeAnomaly);
    assert!(
        findings
            .iter()
            .any(|finding| finding.issue == QualityIssue::InvalidTimestamp
                && finding.severity == Severity::High
                && finding.detail.contains("早于开始时间")),
        "§18.2-1 的违反必须被抓出：{findings:?}"
    );
}

#[test]
fn missing_session_is_a_finding_because_time_windows_cannot_be_declared() {
    let (samples, stack) = healthy_fixture();
    let outcome = assess(&samples, &[stack], Some(&no_loss()));
    let findings = outcome.findings_of(Category::TimeAnomaly);
    assert_eq!(
        findings.len(),
        1,
        "健康数据在无 Session 时只该报「缺元数据」这一条：{findings:?}"
    );
    assert!(findings[0].detail.contains("缺少 Session"));
}

#[test]
fn sample_interval_inversion_and_order_are_counted_not_guessed() {
    use jpa_domain::profile::SampleInterval;
    let (mut samples, stack) = healthy_fixture();
    // 人为把第一条放到第二条之后：一条倒挂对 + 一条自相矛盾的区间
    samples[0].sample_timestamp = at(1_700_000_000_200);
    samples[0].sample_interval = Some(SampleInterval::new(
        at(1_700_000_000_300),
        at(1_700_000_000_100),
    ));
    let seen: Observations = quality::observe(&Input::new("x", &samples, &[stack]));
    assert_eq!(seen.order_inversions, 1, "相邻对里只有一对是明确倒挂");
    assert_eq!(seen.invalid_sample_intervals, 1);
}

// --------------------------------------------------------------------------------------
// 类别 3：栈缺失与自洽性
// --------------------------------------------------------------------------------------

#[test]
fn sample_without_stack_blocks_aggregation_and_is_counted() {
    let (mut samples, stack) = healthy_fixture();
    samples[0].stack_reference = None;
    let outcome = assess(&samples, &[stack], Some(&no_loss()));
    assert_eq!(outcome.observations.samples_without_stack, 1);
    let hit = outcome
        .findings
        .iter()
        .find(|finding| finding.detail.contains("没有调用栈引用"))
        .expect("缺栈必须成一条发现");
    assert_eq!(hit.dimension, ProfileQualityDimension::Completeness);
    assert_eq!(hit.affected, Some(1));
}

#[test]
fn dangling_stack_reference_is_high_severity() {
    let (samples, _) = healthy_fixture();
    let outcome = assess(&samples, &[], Some(&no_loss()));
    let findings = outcome.findings_of(Category::StackGap);
    assert!(
        findings
            .iter()
            .any(|finding| finding.issue == QualityIssue::MissingData
                && finding.severity == Severity::High),
        "引用悬空比缺栈更严重（数据在但接不上）：{findings:?}"
    );
    // 没给栈集合时，摘要里的符号/截断项必须是 None 而不是 0
    assert_eq!(outcome.summary.unresolved_frames, None);
    assert_eq!(outcome.summary.truncated_stacks, None);
}

#[test]
fn count_drift_between_header_and_frames_is_caught() {
    let recording = RecordingId::new();
    let mut stack = complete_stack(recording);
    stack.frame_count = 9; // 手工制造与 frames.len() 不一致
    let samples = vec![healthy(stack.stack_id, 1_700_000_000_000)];
    let outcome = assess(&samples, &[stack], Some(&no_loss()));
    assert_eq!(outcome.observations.inconsistent_stack_counts, 1);
    assert!(outcome
        .findings_of(Category::StackGap)
        .iter()
        .any(|finding| finding.detail.contains("§18.4-1")));
}

#[test]
fn truncation_without_recorded_reason_is_flagged() {
    let recording = RecordingId::new();
    let mut stack = complete_stack(recording);
    stack.stack_status = StackStatus::Truncated; // requires_reason() 为真但原因为空
    let samples = vec![healthy(stack.stack_id, 1_700_000_000_000)];
    let outcome = assess(&samples, &[stack], Some(&no_loss()));
    let hit = outcome
        .findings
        .iter()
        .find(|finding| finding.detail.contains("截断原因"))
        .expect("§18.4-3 要求截断必须能表达原因");
    assert_eq!(hit.dimension, ProfileQualityDimension::StackCompleteness);
    // 同一栈同时被计入「截断数」摘要，两处口径必须一致
    assert_eq!(outcome.summary.truncated_stacks, Some(1));
}

#[test]
fn unresolved_symbols_are_counted_at_frame_granularity() {
    let recording = RecordingId::new();
    let mut stack = complete_stack(recording);
    for slot in &mut stack.frames {
        slot.symbolization_status = SymbolizationStatus::Failed;
        slot.symbol_name = None;
    }
    let samples = vec![healthy(stack.stack_id, 1_700_000_000_000)];
    let outcome = assess(&samples, &[stack], Some(&no_loss()));
    assert_eq!(outcome.observations.unresolved_frames, 3);
    assert_eq!(outcome.summary.unresolved_frames, Some(3));
    let hit = outcome
        .findings
        .iter()
        .find(|finding| finding.dimension == ProfileQualityDimension::SymbolizationQuality)
        .expect("符号解析问题必须有维度归属");
    assert_eq!(hit.issue, QualityIssue::UnresolvedSymbol);
    assert_eq!(
        hit.dimension.maps_to(),
        None,
        "§16.1 的符号解析在 §21.2 无同名轴，硬造映射会破坏九维基数"
    );
}

// --------------------------------------------------------------------------------------
// 类别 4：权重异常
// --------------------------------------------------------------------------------------

#[test]
fn non_finite_and_negative_weights_are_rejected_explicitly() {
    let recording = RecordingId::new();
    let stack = complete_stack(recording);
    let mut base = healthy(stack.stack_id, 1_700_000_000_000);
    base.weight = cpu_weight(f64::NAN);
    let mut negative = healthy(stack.stack_id, 1_700_000_000_100);
    negative.weight = cpu_weight(-5.0);
    let outcome = assess(&[base, negative], &[stack], Some(&no_loss()));
    assert_eq!(outcome.observations.non_finite_weights, 1);
    assert_eq!(outcome.observations.negative_weights, 1);
    let findings = outcome.findings_of(Category::WeightAnomaly);
    assert!(findings
        .iter()
        .any(|finding| finding.severity == Severity::Critical));
    assert!(findings
        .iter()
        .any(|finding| finding.severity == Severity::High));
    assert_eq!(
        outcome.summary.completeness,
        QualityState::Conflicted,
        "NaN 权重让本次摘要不可当作结论使用"
    );
}

#[test]
fn undeclared_weight_is_counted_as_invalid_not_as_zero() {
    let recording = RecordingId::new();
    let stack = complete_stack(recording);
    let mut sample = healthy(stack.stack_id, 1_700_000_000_000);
    sample.weight = jpa_domain::profile::SampleWeight::raw(
        10.0,
        jpa_domain::profile::WeightUnit::Unknown,
        jpa_domain::profile::WeightSemantics::Unknown,
    );
    let outcome = assess(&[sample], &[stack], Some(&no_loss()));
    assert_eq!(outcome.observations.invalid_weights, 1);
    let hit = outcome
        .findings_of(Category::WeightAnomaly)
        .into_iter()
        .find(|finding| finding.detail.contains("§18.3-1/2"))
        .expect("未声明单位必须表态");
    assert_eq!(hit.issue, QualityIssue::InvalidUnit, "扩展项要如实标出");
    assert_eq!(hit.dimension, ProfileQualityDimension::WeightReliability);
}

#[test]
fn mixed_weight_semantics_are_reported_as_unsummable_groups() {
    let recording = RecordingId::new();
    let stack = complete_stack(recording);
    let mut wall = healthy(stack.stack_id, 1_700_000_000_000);
    wall.weight = jpa_domain::profile::SampleWeight::raw(
        10.0,
        jpa_domain::profile::WeightUnit::Nanosecond,
        jpa_domain::profile::WeightSemantics::WallTimeEstimate,
    );
    let samples = vec![healthy(stack.stack_id, 1_700_000_000_100), wall];
    let stacks = [stack];
    let input = Input::new("profile-under-test", &samples, &stacks)
        // 声明为 CPU：wall 语义的权重就与声明类型不相容（§18.3-5）
        .with_profile_type(ProfileType::CpuSampling);
    let outcome = quality::assess(&input);
    assert_eq!(outcome.observations.summable_groups, 2);
    // 诚实记录一条 domain 语义：`SampleWeight::is_consistent_with` 只拦
    // 「非 CPU 类型携带 CPU 时间语义」与「分配语义只能在分配类型下」两个方向（profile.rs:600），
    // 所以「CPU profile 里混进 wall 权重」不靠它报错，而是靠上面的
    // 「不可加组数」发现拦下——两者共同构成 §18.3-5 的可判子集，不得只依赖其一。
    assert_eq!(outcome.observations.type_incompatible_weights, 0);
    let hit = outcome
        .findings_of(Category::WeightAnomaly)
        .into_iter()
        .find(|finding| finding.detail.contains("不可相加的"))
        .expect("分成两组就必须说清");
    assert!(
        hit.detail.contains("CpuTimeEstimate") && hit.detail.contains("WallTimeEstimate"),
        "文案要列出具体组合，否则报告无法复核：{}",
        hit.detail
    );
}

#[test]
fn healthy_profile_produces_no_findings_in_the_four_categories() {
    let (samples, stack) = healthy_fixture();
    let outcome = assess(&samples, &[stack], Some(&no_loss()));
    for category in quality::CATEGORIES {
        // 时间与元数据类记录在缺 Session/Recording 时仍会报「元数据缺失」，那是本 fixture 的
        // 真实状态；其余三类在健康输入下必须全空。
        if category == Category::TimeAnomaly {
            assert!(
                outcome
                    .findings_of(category)
                    .iter()
                    .all(|finding| finding.severity <= Severity::Medium),
                "健康数据不该出现高危时间问题：{:?}",
                outcome.findings_of(category)
            );
            continue;
        }
        assert!(
            outcome.findings_of(category).is_empty(),
            "{category:?} 不该对健康数据报警：{:?}",
            outcome.findings_of(category)
        );
    }
    assert_eq!(outcome.summary.completeness, QualityState::Observed);
    assert_eq!(outcome.summary.total_samples, Some(2));
    assert_eq!(outcome.summary.unattributed_samples, Some(0));
    assert_eq!(outcome.summary.unresolved_frames, Some(0));
    assert_eq!(outcome.summary.missing_environment_fields, None);
    assert!(outcome.complete);
}

// --------------------------------------------------------------------------------------
// 输出契约
// --------------------------------------------------------------------------------------

#[test]
fn same_input_yields_byte_identical_findings() {
    let recording = RecordingId::new();
    let stack = complete_stack(recording);
    let samples = vec![
        healthy(stack.stack_id, 1_700_000_000_000),
        healthy(stack.stack_id, 1_700_000_000_100),
    ];
    let first_stacks = [stack.clone()];
    let first = quality::assess(&Input::new("p", &samples, &first_stacks));
    let second_stacks = [stack];
    let second = quality::assess(&Input::new("p", &samples, &second_stacks));
    assert_eq!(first.findings, second.findings, "发现集合必须跨轮可复现");
    assert_eq!(first.summary, second.summary);
}

#[test]
fn only_mappable_dimensions_become_quality_assessments() {
    let (samples, stack) = healthy_fixture();
    let outcome = assess(&samples, &[stack], None);
    let assessed_at = samples[0].sample_timestamp.clone();
    let assessments = outcome.assessments("profile-under-test", &assessed_at);
    assert_eq!(
        assessments.len() + outcome.unmappable_findings(),
        outcome.findings.len(),
        "每条发现要么进统一模型，要么被显式计入「无法映射」"
    );
    for item in &assessments {
        assert!(
            item.is_complete(),
            "§21.4 七字段不齐的评价不可复核：{item:?}"
        );
        assert!(
            item.detection_method
                .starts_with("jpa-analysis-cpu::quality::")
                && item.detection_method.ends_with(quality::DETECTOR_VERSION),
            "检测方法必须带模块、类别与检测器版本：{}",
            item.detection_method
        );
        assert_eq!(item.algorithm_version.raw(), quality::DETECTOR_VERSION);
    }
    let report = outcome.report("profile-under-test", &assessed_at);
    assert_eq!(
        usize::try_from(report.assessment_count).unwrap_or(0),
        assessments.len(),
        "汇总只数得到的评价，不额外补条目"
    );
}

#[test]
fn assessment_time_is_derived_from_data_not_from_a_clock() {
    let (samples, stack) = healthy_fixture();
    let stacks = [stack];
    let input = Input::new("p", &samples, &stacks);
    let derived = input.derived_assessed_at().expect("样本自带时刻");
    assert_eq!(
        derived
            .compare(&samples[1].sample_timestamp, None)
            .ordering(),
        Some(core::cmp::Ordering::Equal),
        "评估时刻取数据自身的最大时刻，不得引入墙上时钟"
    );
    let empty = Input::new("p", &[], &[]);
    assert_eq!(
        empty.derived_assessed_at(),
        None,
        "无数据即无法确定，不编一个当前时间"
    );
}

#[test]
fn every_category_names_one_dimension() {
    for category in quality::CATEGORIES {
        let dimension = category.dimension();
        assert_ne!(dimension, ProfileQualityDimension::Unknown, "{category:?}");
        assert_ne!(category.dimension().typical_issue(), QualityIssue::Unknown);
    }
    assert_eq!(quality::CATEGORIES.len(), 4, "计划 §Stage 2.3 固定为四维");
}
