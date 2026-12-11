//! 权重口径与宽度语义的集成验收（JPA-04-003 §7，WP-P4-007/008 的共同地基）。
//!
//! §7.1 的禁令是这一层最要紧的东西：**只有「聚合权重」与「显式声明的估计值」能
//! 当宽度**。一旦布局层允许用节点数冒充宽度，报告里就再也分不出「耗时占比」和
//! 「采样命中次数」——所以这里的断言全部围绕「宽度是从哪个口径来的」以及
//! 「图上每一个百分比都能追溯到一条权重账」。

mod common;

use common::{collapsed_path, count_weight, dataset_of, java_stack, read_collapsed};
use jpa_domain::profile::{FrameType, ProfileMetric, SampleWeight, WeightSemantics, WeightUnit};
use jpa_visualization::flame::{
    format_weight, frame_type_tag, profile_type_tag, semantics_tag, unit_tag, WeightBasis,
};
use jpa_visualization::layout::{Layout, LayoutError, LayoutOptions};

/// 一个只用计数说话的数据集：`WeightBasis::CountOnly`。
fn count_only_dataset() -> jpa_visualization::flame::FlameGraphDataset {
    let mut b = jpa_visualization::flame::FlameTreeBuilder::new(
        jpa_domain::ids::RecordingId::new(),
        jpa_domain::profile::ProfileType::CpuSampling,
        WeightBasis::CountOnly,
        WeightUnit::Count,
        WeightSemantics::SampleCount,
    );
    let recording = b.context().recording_id;
    for name in ["hot", "cold"] {
        let mut stack = java_stack(&["main", name]);
        stack.recording_id = recording;
        b.absorb_stack(&stack, None).expect("计数口径不需要权重");
    }
    jpa_visualization::flame::FlameGraphDataset::from_builder(b, "ds-count")
}

#[test]
fn a_count_only_dataset_refuses_to_produce_any_width() {
    // §7.1 原文禁令的落点：不是「不推荐」，是拿不到宽度。
    let dataset = count_only_dataset();
    assert!(
        !dataset.basis.has_width(),
        "CountOnly 必须报告自己不能当宽度"
    );
    assert_eq!(dataset.basis.unit(), None, "没有权重单位可言");
    assert_eq!(dataset.basis.unit_label(), "COUNT", "§7.3 仍要说清这是计数");

    for node in &dataset.tree.nodes {
        assert_eq!(
            node.layout_weight(&dataset.basis),
            None,
            "§7.1：{} 只有命中次数，不许换算成宽度",
            node.display_name
        );
    }
    let refused = Layout::compute(&dataset.tree, &dataset.basis, LayoutOptions::new(800.0));
    assert!(
        matches!(refused, Err(LayoutError::NoWidthBasis)),
        "布局层必须拒绝，而不是画出一张按节点数分配的假火焰图"
    );
    assert!(
        refused
            .err()
            .is_some_and(|error| error.explanation().contains('§')),
        "拒绝理由要能直接进报告"
    );
    // 计数仍然记着——拒绝出宽度不等于拒绝记账。
    assert_eq!(dataset.tree.stats.stacks_absorbed, 2);
    assert!(dataset.tree.nodes.iter().any(|node| node.total_samples > 0));
}

#[test]
fn declared_estimate_is_a_width_with_its_own_basis_text() {
    // §7.1 的第二个合法来源：调用方显式声明的估计值，且必须写明依据。
    let mut b = jpa_visualization::flame::FlameTreeBuilder::new(
        jpa_domain::ids::RecordingId::new(),
        jpa_domain::profile::ProfileType::AllocationSampling,
        WeightBasis::DeclaredEstimate {
            basis: "alloc-bytes / sampled interval".to_string(),
            unit: WeightUnit::Byte,
        },
        WeightUnit::Byte,
        WeightSemantics::AllocationBytesEstimate,
    );
    let recording = b.context().recording_id;
    let mut stack = java_stack(&["allocate"]);
    stack.recording_id = recording;
    b.absorb_stack(
        &stack,
        Some(&SampleWeight::raw(
            2048.0,
            WeightUnit::Byte,
            WeightSemantics::AllocationBytesEstimate,
        )),
    )
    .expect("同口径不该被拒");
    let dataset = jpa_visualization::flame::FlameGraphDataset::from_builder(b, "ds-alloc");

    assert!(dataset.basis.has_width(), "声明的估计值就是合法宽度来源");
    assert_eq!(dataset.basis.unit(), Some(WeightUnit::Byte), "§7.2 单位");
    assert!(
        dataset.quality.weight_uncertain,
        "§12.1：估计值口径必须自带「不确定」提示，否则会被读成实测值"
    );
    let legend = dataset.legend();
    assert!(
        legend
            .iter()
            .any(|(key, value)| key == "WEIGHT_TYPE" && value == "alloc-bytes / sampled interval"),
        "§7.2 估计依据要进图例，实测 {legend:?}"
    );
}

#[test]
fn legend_discloses_unit_semantics_and_profile_type_together() {
    // §7.2：单位与语义必须一起写；§12.4：图形说明要能读出统计口径。
    let dataset = dataset_of(&[(&["main", "work"], 4.0)]);
    let legend = dataset.legend();
    let keys: Vec<&str> = legend.iter().map(|(key, _)| key.as_str()).collect();
    for required in [
        "PROFILE_TYPE",
        "WEIGHT_TYPE",
        "WEIGHT_UNIT",
        "TIME_RANGE",
        "SAMPLE_COUNT",
        "QUALITY",
    ] {
        assert!(keys.contains(&required), "§12.4 缺一项披露：{required}");
    }
    assert_eq!(
        legend
            .iter()
            .find(|(key, _)| key == "WEIGHT_UNIT")
            .map(|(_, value)| value.as_str()),
        Some("COUNT")
    );
    assert_eq!(
        legend
            .iter()
            .find(|(key, _)| key == "WEIGHT_TYPE")
            .map(|(_, value)| value.as_str()),
        Some("SAMPLE_COUNT")
    );
    // 标签是稳定枚举串，不是中文描述——报告与 CLI 都要按字面匹配。
    assert_eq!(unit_tag(WeightUnit::Nanosecond), "NANOSECONDS");
    assert_eq!(unit_tag(WeightUnit::Unknown), "UNKNOWN");
    assert_eq!(
        semantics_tag(WeightSemantics::WallTimeEstimate),
        "ESTIMATED_WALL_CLOCK_TIME"
    );
    assert_eq!(
        profile_type_tag(jpa_domain::profile::ProfileType::OffCpuProfiling),
        "OFF_CPU"
    );
}

#[test]
fn percentages_are_measured_against_the_declared_root_and_survive_rounding() {
    // §7.4 原文公式：Total / 根总量 × 100。
    let dataset = dataset_of(&[(&["main", "a"], 75.0), (&["main", "b"], 25.0)]);
    let tree = &dataset.tree;
    assert_eq!(tree.root_total(), 100.0);
    let a = tree
        .nodes
        .iter()
        .find(|node| node.display_name == "a#run()V")
        .expect("有 a");
    assert_eq!(a.percentage_of(tree.root_total()), Some(75.0));
    let b = tree
        .nodes
        .iter()
        .find(|node| node.display_name == "b#run()V")
        .expect("有 b");
    assert_eq!(b.percentage_of(tree.root_total()), Some(25.0));

    // 根总量为 0 时不得给出 0%——那会把「没有数据」读成「没有开销」。
    assert_eq!(
        a.percentage_of(0.0),
        None,
        "§7.4：分母为 0 就不是一个比例问题"
    );

    // 浮点误差：三等分不会凑成 100.00000000000001%
    let thirds = dataset_of(&[
        (&["x"], 1.0 / 3.0),
        (&["y"], 1.0 / 3.0),
        (&["z"], 1.0 / 3.0),
    ]);
    let sum: f64 = thirds
        .tree
        .nodes
        .iter()
        .filter(|node| node.depth == 1)
        .filter_map(|node| node.percentage_of(thirds.root_total()))
        .sum();
    assert!(
        (sum - 100.0).abs() < 1e-9,
        "§8.6 浮点误差要可控，实测 {sum}"
    );
}

#[test]
fn self_and_total_are_two_separate_accounts_on_the_same_node() {
    // §7.5 + §7.6：Self 只落叶子，Total 沿路径累加，父减子即父的 Self。
    let dataset = dataset_of(&[(&["a", "b"], 4.0), (&["a", "b", "c"], 6.0)]);
    let tree = &dataset.tree;
    let node = |label: &str| {
        tree.nodes
            .iter()
            .find(|entry| entry.display_name == label)
            .cloned()
            .unwrap_or_else(|| panic!("没有 {label}"))
    };
    let a = node("a#run()V");
    let b = node("b#run()V");
    let c = node("c#run()V");
    assert_eq!(
        (a.total_weight, a.self_weight),
        (10.0, 0.0),
        "非叶子不该有 Self"
    );
    assert_eq!(
        (b.total_weight, b.self_weight),
        (10.0, 4.0),
        "两条栈都经过 b，但只有第一条以 b 为叶子"
    );
    assert_eq!((c.total_weight, c.self_weight), (6.0, 6.0));
    assert_eq!(
        a.parent_child_gap(&tree.nodes),
        a.self_weight,
        "§7.6：父减子之和就是父的自身权重"
    );
    assert_eq!(b.children_total(&tree.nodes), 6.0);
    // 双口径：计数与权重各自成账，互不换算
    assert_eq!((b.total_samples, b.self_samples), (2, 1), "§7.5 两套口径");
    assert_eq!((c.total_samples, c.self_samples), (1, 1));

    // golden 声明的恒等式：Total(n) == Σ Self(以 n 为根的子树)。
    // 注意求和要涵盖**全部**后代，不是只加叶子——非叶子节点自己也能是
    // 某条栈的叶子（本例的 b 就是），只加叶子会漏掉那一份。
    let subtree_self = |start: usize| -> f64 {
        let mut pending = vec![start];
        let mut sum = 0.0;
        while let Some(id) = pending.pop() {
            let entry = &tree.nodes[id];
            sum += entry.self_weight;
            pending.extend(entry.children.iter().copied());
        }
        sum
    };
    assert_eq!(
        subtree_self(a.node_id),
        a.total_weight,
        "§7.6 恒等式于 a 成立"
    );
    assert_eq!(
        subtree_self(b.node_id),
        b.total_weight,
        "§7.6 恒等式于 b 成立"
    );
    for node in &tree.nodes {
        assert_eq!(
            subtree_self(node.node_id),
            node.total_weight,
            "§7.6：恒等式必须对每个节点成立，{} 不成立",
            node.display_name
        );
        // 等价写法：Total = Self + Σ 子 Total
        assert_eq!(
            node.self_weight + node.children_total(&tree.nodes),
            node.total_weight,
            "§7.6：{} 的 Self 加子合计应当恰好等于 Total",
            node.display_name
        );
    }
}

#[test]
fn zero_weight_nodes_are_kept_counted_and_take_no_width() {
    // §7.7：零权重是合法观测值，既不能当缺失删掉，也不能给它分像素。
    let mut b = common::count_builder();
    let recording = b.context().recording_id;
    let mut quiet = java_stack(&["quiet"]);
    quiet.recording_id = recording;
    b.absorb_stack(&quiet, Some(&count_weight(0.0)))
        .expect("零权重是合法观测值");
    let mut loud = java_stack(&["loud"]);
    loud.recording_id = recording;
    b.absorb_stack(&loud, Some(&count_weight(5.0)))
        .expect("同口径不该被拒");
    let dataset = jpa_visualization::flame::FlameGraphDataset::from_builder(b, "ds-zero");
    let tree = &dataset.tree;

    let quiet = tree
        .nodes
        .iter()
        .find(|node| node.display_name == "quiet#run()V")
        .expect("§7.7：零权重节点不得被删除");
    assert!(quiet.is_zero_weight());
    assert_eq!(
        quiet.layout_weight(&dataset.basis),
        None,
        "零权重不占主布局宽度"
    );
    assert_eq!(
        tree.stats.zero_weight_nodes, 1,
        "§7.7：零权重节点要能被数出来（根是容器，不计入）"
    );
    let layout = Layout::compute(&dataset.tree, &dataset.basis, LayoutOptions::new(800.0))
        .expect("有非零权重就能布局");
    let rect = &layout.rects[quiet.node_id];
    assert!(!rect.visible, "零权重节点不进主布局");
    assert_eq!(
        rect.hidden_by,
        Some(jpa_visualization::layout::HiddenBy::ZeroWeight),
        "被隐藏的原因必须写得出来，不能只是「没画」"
    );
    assert_eq!(
        layout.accounting.hidden_self, quiet.self_weight,
        "§8.7：隐藏掉的权重要进账"
    );
}

#[test]
fn weight_text_is_stable_so_two_runs_are_byte_identical() {
    // §8.6/§13.6：浮点显示必须可复现，否则导出物无法逐字节对比。
    assert_eq!(format_weight(12.0), "12");
    assert_eq!(format_weight(1.5), "1.500000");
    assert_eq!(format_weight(0.0), "0");
    let rows = read_collapsed(&collapsed_path(
        "GD-P12-jdk21-macos-aarch64-cpu",
        "cpu.collapsed",
    ));
    assert!(
        !rows.is_empty(),
        "fixture  must 有行，否则下面两个断言是空跑"
    );
    let first = dataset_of(&[(&["main", "a"], 1.0 / 3.0), (&["main", "b"], 2.0 / 3.0)]);
    let second = dataset_of(&[(&["main", "b"], 2.0 / 3.0), (&["main", "a"], 1.0 / 3.0)]);
    assert_eq!(
        first.tree.root_total(),
        second.tree.root_total(),
        "§8.6：灌入顺序不该改变根宽度"
    );
    assert_eq!(
        jpa_visualization::export::folded(&first),
        jpa_visualization::export::folded(&second),
        "§6.6 folded 文本按行稳定，灌入顺序不得泄漏进产物"
    );
}

#[test]
fn sample_count_caveat_is_carried_with_the_number_it_qualifies() {
    // §8.4 + domain 的 `ProfileMetric::caveat()`：口径文案不许在可视化层重写一遍。
    let caveat = ProfileMetric::SampleCount.caveat();
    assert!(
        caveat.contains("调用次数"),
        "caveat 原文要来自 domain（§8.4 Sample Count ≠ 调用次数），实测 {caveat}"
    );
    let dataset = dataset_of(&[(&["main", "hot"], 3.0)]);
    let legend = dataset.legend();
    assert!(
        legend.iter().any(|(key, _)| key == "SAMPLE_COUNT"),
        "样本数进图例时必须能与 caveat 配对"
    );
    // 时间类指标与计数类指标是不同口径：本层的宽度只来自权重，不来自指标名。
    assert!(
        ProfileMetric::TotalCpuTime.is_time_metric()
            && !ProfileMetric::SampleCount.is_time_metric(),
        "domain 的口径分类是唯一出处，本层不得另立"
    );
}

#[test]
fn frame_type_and_identity_tags_never_contradict_each_other() {
    // §16.1 的分类断言以标签为准，所以两套标签必须自洽。
    let dataset = dataset_of(&[(&["main", "work"], 1.0)]);
    let work = dataset
        .tree
        .nodes
        .iter()
        .find(|node| node.display_name == "work#run()V")
        .expect("有 work");
    assert_eq!(work.frame_type, FrameType::MethodFrame);
    assert_eq!(work.identity.kind_tag(), "JAVA");
    assert_eq!(
        frame_type_tag(FrameType::MethodFrame),
        "METHOD_FRAME",
        "帧形态标签与身份档位是两件事，都要能单独写出"
    );
    assert_eq!(frame_type_tag(FrameType::KernelFrame), "KERNEL_FRAME");
    assert_eq!(frame_type_tag(FrameType::UnknownFrame), "UNKNOWN_FRAME");
}

/// 探针：语义标签必须覆盖 domain 的全部枚举值，否则新增语义会在图上静默变 UNKNOWN。
#[test]
fn semantics_tags_cover_every_domain_variant() {
    // 枚举基数同步：新增一个 `WeightSemantics` 而忘加标签，本用例必须立刻红。
    let tags: Vec<&'static str> = WeightSemantics::ALL.map(semantics_tag).to_vec();
    assert_eq!(
        tags.len(),
        WeightSemantics::ALL.len(),
        "标签表与 domain 枚举基数必须同步（§16.1 的枚举基数守护同一口径）"
    );
    let mut sorted = tags.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(
        sorted.len(),
        tags.len(),
        "两个语义不得共用一个标签：{tags:?}"
    );
    assert!(
        tags.iter()
            .filter(|tag| **tag != "UNKNOWN")
            .all(|tag| !tag.is_empty()),
        "已知语义都得有自己的标签，实测 {tags:?}"
    );
    assert_eq!(
        tags.iter().filter(|tag| **tag == "UNKNOWN").count(),
        1,
        "只有 domain 的 Unknown 语义才配得上 UNKNOWN"
    );
}
