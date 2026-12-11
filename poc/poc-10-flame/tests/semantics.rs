//! 集成层：§13.4 五条语义约束**必须是负例可证的**，不是写在注释里的纪律。
//!
//! 每条约束给出：① 守卫落点（哪个函数会拒）；② 真被执行过的负例；
//! ③ 断言"拒了之后拿不到数字"。若某天守卫被删，本文件立刻红。
//!
//! 跑法：`cargo test --offline -p poc-10-flame --test semantics`

use poc_05_profile::collapsed::{parse, CollapsedOptions};
use poc_05_profile::model::{ProfileType, SampleWeight, WeightSemantics, WeightUnit};
use poc_10_flame::aggregate::Aggregation;
use poc_10_flame::diff::{compare, diff_tree, NormalizationStrategy, ProfileContext};
use poc_10_flame::flame::{layout, LayoutOptions};
use poc_10_flame::normalize::{normalize, NormOptions};

/// 约束 1：火焰图宽度只能来自**聚合权重**或显式声明的估计值。
/// 负例：把宽度改成"子节点个数"，父子形状账必须立刻不平。
#[test]
fn c1_width_comes_from_weight_not_node_count() {
    let text = "a;hot 1\na;p;q;u;v;w;x;y;z 39\n";
    let samples = parse(text, "w", &CollapsedOptions::default()).samples;
    let agg = Aggregation::new(
        "w",
        &samples,
        ProfileType::CpuSampling,
        NormOptions::default(),
        None,
    );
    let l = layout(&agg.root, "samples", &LayoutOptions::default());

    // 同一层的两个子节点：权重 1 : 39 ⇒ 宽度比也必须是 1 : 39
    let hot = l
        .rects
        .iter()
        .find(|r| r.key == "hot")
        .expect("hot 必须出图（宽度 1/40 * 1600 = 40px > 1px）");
    let p = l.rects.iter().find(|r| r.key == "p").expect("p 必须出图");
    let ratio = p.w / hot.w;
    assert!(
        (ratio - 39.0).abs() < 0.5,
        "宽度比须等于权重比 39:1，实测 {ratio:.2}（若等于 1 说明按节点数分了宽度）"
    );
    // 分母必须是声明过的 total_weight，不能是"节点数"
    assert!(
        (l.denom - agg.total_weight).abs() < 1e-9,
        "布局分母 {} 应等于聚合权重 {}",
        l.denom,
        agg.total_weight
    );
    assert!(
        l.parent_child_violations.is_empty(),
        "宽度按权重时父子账必须平：{:?}",
        l.parent_child_violations
    );
}

/// 约束 2：不同 Weight 语义不得无条件相加。
/// 负例：往 CPU 聚合里塞一条 wall-clock 语义的权重，必须被拒且不计入总权重。
#[test]
fn c2_different_weight_semantics_are_not_summed() {
    let text = "main;a 10\n";
    let samples = parse(text, "s", &CollapsedOptions::default()).samples;
    let mut agg = Aggregation::new(
        "cpu",
        &samples,
        ProfileType::CpuSampling,
        NormOptions::default(),
        None,
    );
    let before = agg.total_weight;
    let (mut pool, _) = normalize(&samples, ProfileType::CpuSampling, &NormOptions::default());
    let mut foreign = pool.pop().expect("归一化必须产出至少一条栈");
    foreign.weight = SampleWeight::raw(
        5.0,
        WeightUnit::Millisecond,
        WeightSemantics::WallTimeEstimate,
        "5ms",
    );
    let err = agg
        .absorb(&foreign)
        .expect_err("CPU 聚合吞下 wall-clock 权重必须被拒");
    assert!(
        err.contains("相加被拒") || err.contains("不相容"),
        "拒绝理由必须点名守卫条款，实际：{err}"
    );
    assert_eq!(agg.total_weight, before, "被拒的权重不得进账");
    assert!(
        agg.rejected.values().sum::<u64>() >= 1,
        "拒收必须留计数，不能静默丢弃"
    );

    // 负例二：非法权重（NaN / 负值）同样进不了账
    let mut bad = pool;
    if let Some(s) = bad.first_mut() {
        s.weight = SampleWeight::raw(
            f64::NAN,
            WeightUnit::Count,
            WeightSemantics::SampleCount,
            "nan",
        );
    }
    for s in bad {
        if !s.weight.is_valid() {
            assert!(agg.absorb(&s).is_err(), "NaN 权重必须被拒");
        }
    }
}

/// 约束 3：不同采样周期不得比较原始 count。
/// 负例：两份周期不同的聚合 merge 后，`count_claim()` 必须闭嘴。
#[test]
fn c3_different_periods_kill_the_count_claim_not_the_weights() {
    let samples = parse("a;b 3\na;c 4\n", "x", &CollapsedOptions::default()).samples;
    let p100 = Aggregation::new(
        "100Hz",
        &samples,
        ProfileType::CpuSampling,
        NormOptions::default(),
        Some(10_000_000),
    );
    let p1 = Aggregation::new(
        "1Hz",
        &samples,
        ProfileType::CpuSampling,
        NormOptions::default(),
        Some(1_000_000_000),
    );
    assert!(p100.count_claim().is_some(), "单份、周期一致时可比");
    let merged = Aggregation::merge(&p100, &p1).expect("同类型同语义可相加");
    assert!(merged.period_conflict, "周期冲突必须被记下");
    assert!(
        merged.count_claim().is_none(),
        "周期冲突后仍给出可比 count 数字 = 违反 §13.4 第 3 条：{:?}",
        merged.count_claim()
    );
    assert!(
        merged.total_weight > p100.total_weight,
        "权重仍应可加（单位/语义一致），被禁的只是原始 count"
    );
}

/// 约束 4：CPU 与 wall-clock 必须分开——聚合侧拒收，差分侧判 NOT_COMPARABLE。
#[test]
fn c4_cpu_and_wall_clock_stay_separate_end_to_end() {
    // 聚合侧
    let cpu_samples = parse("a;b 3\n", "cpu", &CollapsedOptions::default()).samples;
    let wall_opts = CollapsedOptions {
        profile_type: ProfileType::WallClockSampling,
        unit: WeightUnit::Millisecond,
        semantics: WeightSemantics::WallTimeEstimate,
        ..Default::default()
    };
    let wall_samples = parse("a;b 300\n", "wall", &wall_opts).samples;
    let cpu = Aggregation::new(
        "cpu",
        &cpu_samples,
        ProfileType::CpuSampling,
        NormOptions::default(),
        None,
    );
    let wall = Aggregation::new(
        "wall",
        &wall_samples,
        ProfileType::WallClockSampling,
        NormOptions::default(),
        None,
    );
    assert!(
        Aggregation::merge(&cpu, &wall).is_err(),
        "CPU 与 wall 混聚必须被拒（§13.4 第 4 条）"
    );

    // 差分侧：verdict 是入口第一参数，不过就构造不出 DiffTree
    let base = ProfileContext {
        id: "wall-base".into(),
        profile_type: Some(ProfileType::WallClockSampling),
        unit: Some(WeightUnit::Millisecond),
        semantics: Some(WeightSemantics::WallTimeEstimate),
        period_ns: Some(1_000_000),
        window_ms: Some(1000),
        cpu_arch: Some("aarch64".into()),
        cpu_capacity: Some("8".into()),
        jdk_version: Some("21".into()),
        jvm_args_digest: Some("d".into()),
        app_version: Some("v1".into()),
        load_label: Some("l".into()),
        collector: Some("c".into()),
        unwind_capability: Some("full".into()),
    };
    let mut target = base.clone();
    target.id = "cpu-target".into();
    target.profile_type = Some(ProfileType::CpuSampling);
    target.unit = Some(WeightUnit::Count);
    target.semantics = Some(WeightSemantics::SampleCount);
    let cmp = compare(&base, &target);
    assert_eq!(
        cmp.verdict,
        poc_10_flame::diff::ComparabilityVerdict::NotComparable,
        "profile_type 不同必须直接判不可比"
    );
    let e = diff_tree(
        &cmp,
        &cpu.root,
        &wall.root,
        Some(NormalizationStrategy::BySamplingDuration),
        1.0,
        1.0,
    )
    .expect_err("NOT_COMPARABLE 时不得产出差分数字");
    assert!(
        !e.contains("delta")
            && !e
                .chars()
                .any(|c| c.is_ascii_digit() && c != '2' && c != '1' && c != '0'),
        "拒绝文案里不许夹带任何差分数值，实际：{e}"
    );
}

/// 约束 5：差分必须先判可比性；NORMALIZATION_REQUIRED 且未声明分母时同样拒出数字。
#[test]
fn c5_diff_requires_a_declared_denominator() {
    let samples = parse("a;b 3\na;c 4\n", "x", &CollapsedOptions::default()).samples;
    let agg = Aggregation::new(
        "x",
        &samples,
        ProfileType::CpuSampling,
        NormOptions::default(),
        None,
    );
    let base = ProfileContext {
        id: "b".into(),
        profile_type: Some(ProfileType::CpuSampling),
        unit: Some(WeightUnit::Count),
        semantics: Some(WeightSemantics::SampleCount),
        period_ns: Some(10_000_000),
        window_ms: Some(1000),
        cpu_arch: Some("aarch64".into()),
        cpu_capacity: Some("8".into()),
        jdk_version: Some("21".into()),
        jvm_args_digest: Some("d".into()),
        app_version: Some("v1".into()),
        load_label: Some("l".into()),
        collector: Some("c".into()),
        unwind_capability: Some("full".into()),
    };
    let mut target = base.clone();
    target.period_ns = Some(20_000_000);
    let cmp = compare(&base, &target);
    assert_eq!(
        cmp.verdict,
        poc_10_flame::diff::ComparabilityVerdict::NormalizationRequired,
        "仅采样周期不同 ⇒ 需归一化而不是直接可比"
    );
    assert!(
        diff_tree(&cmp, &agg.root, &agg.root, None, 1.0, 1.0).is_err(),
        "未声明归一化策略时必须拒"
    );
    assert!(
        diff_tree(
            &cmp,
            &agg.root,
            &agg.root,
            Some(NormalizationStrategy::BySamplingDuration),
            1.0,
            0.0
        )
        .is_err(),
        "分母为 0 时必须拒（§12.4「必须有明确的分母及其来源」）"
    );
    let ok = diff_tree(
        &cmp,
        &agg.root,
        &agg.root,
        Some(NormalizationStrategy::BySamplingDuration),
        1.0,
        0.5,
    )
    .expect("声明了策略与分母后应可出树");
    assert_eq!(
        ok.normalization,
        Some("BY_SAMPLING_DURATION"),
        "出树必须回显所用策略，否则报告里无从追溯"
    );
    assert!(ok.norm_denom.is_some(), "分母及其来源必须随树输出");
}

/// 五条约束的守卫都必须有**唯一实现**：`guard_reason` 与 `absorb` 同源。
/// 若有人另写一份判据，这条会指出分歧。
#[test]
fn guards_have_a_single_implementation() {
    let samples = parse("a;b 3\n", "s", &CollapsedOptions::default()).samples;
    let agg = Aggregation::new(
        "s",
        &samples,
        ProfileType::CpuSampling,
        NormOptions::default(),
        None,
    );
    let (mut pool, _) = normalize(&samples, ProfileType::CpuSampling, &NormOptions::default());
    let s = pool.pop().expect("有栈");
    assert_eq!(agg.guard_reason(&s), None, "同型栈的守卫结论必须是可加");
    let mut foreign = s.clone();
    foreign.weight = SampleWeight::raw(
        1.0,
        WeightUnit::Byte,
        WeightSemantics::AllocationBytesEstimate,
        "1B",
    );
    let reason = agg.guard_reason(&foreign).expect("跨语义必须给出拒绝理由");
    let mut probe = agg.clone();
    let absorbed = probe.absorb(&foreign).err().unwrap_or_default();
    assert_eq!(reason, absorbed, "guard_reason 与 absorb 的判据出现分叉");
}
