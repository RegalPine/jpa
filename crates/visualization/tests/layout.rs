//! 布局的集成验收（JPA-04-003 §8，WP-P4-008 的可单测部分）。
//!
//! 本文件守三条最容易被改坏的性质：
//!
//! 1. **确定性**（§8.5/§8.6）：同输入两次逐字节相同，并列权重不随哈希迭代抖动；
//! 2. **降级不丢分析数据**（§8.7 末句 + §13.4 末句）：像素聚合/限深/折叠只动矩形，
//!    不动树本身，也不动权重账——被抹掉的 Self 必须能在账上找到；
//! 3. **几何自洽**（§8.1）：父包含子、兄弟不重叠、无负宽度，`app-desktop` 的离屏
//!    测试与这里共用 [`check_geometry`]，不各写一套判据。

mod common;

use common::{collapsed_path, dataset_of, read_collapsed};
use jpa_visualization::export::json::to_json;
use jpa_visualization::export::svg::to_svg;
use jpa_visualization::flame::{FlameGraphDataset, SortOrder, WeightBasis};
use jpa_visualization::layout::{
    check_geometry, node_at, HiddenBy, Layout, LayoutOptions, Orientation, View,
};

/// 一棵五个并列兄弟的树：专门用来暴露「排序不稳定」。
///
/// 五个名字必须都在第一层——挂在同一个前缀下只会得出一个子节点，
/// 「并列项的顺序」就根本没有被检验。
fn tied_dataset() -> FlameGraphDataset {
    dataset_of(&[
        (&["b"], 5.0),
        (&["a"], 5.0),
        (&["e"], 5.0),
        (&["c"], 5.0),
        (&["d"], 5.0),
    ])
}

fn wide(dataset: &FlameGraphDataset) -> Layout {
    Layout::compute(
        &dataset.tree,
        &dataset.basis,
        LayoutOptions::new(1200.0).without_pixel_aggregation(),
    )
    .expect("可布局")
}

#[test]
fn the_same_input_layouts_byte_for_byte_twice() {
    // §8.6：确定性不是「差不多」，是逐字节。
    let dataset = dataset_of(&[
        (&["main", "alpha"], 1.0 / 3.0),
        (&["main", "beta"], 2.0 / 7.0),
        (&["main", "gamma"], 1.0 / 11.0),
    ]);
    let first =
        Layout::compute(&dataset.tree, &dataset.basis, LayoutOptions::new(640.0)).expect("可布局");
    let second =
        Layout::compute(&dataset.tree, &dataset.basis, LayoutOptions::new(640.0)).expect("可布局");

    let bits = |layout: &Layout| -> Vec<(usize, u32, u32, u32, u32, bool)> {
        layout
            .rects
            .iter()
            .map(|rect| {
                (
                    rect.node_id,
                    rect.x.to_bits(),
                    rect.y.to_bits(),
                    rect.width.to_bits(),
                    rect.height.to_bits(),
                    rect.visible,
                )
            })
            .collect()
    };
    assert_eq!(
        bits(&first),
        bits(&second),
        "§8.6：两次布局的浮点位模式必须完全一致"
    );
    assert_eq!(
        to_json(&dataset, Some(&first)),
        to_json(&dataset, Some(&second)),
        "导出的 JSON 也要逐字节相同，否则 golden 无法比对"
    );
    assert_eq!(
        to_svg(&dataset, &first),
        to_svg(&dataset, &second),
        "SVG 同理"
    );
    assert_eq!(first.accounting, second.accounting);
}

#[test]
fn tied_weights_stay_in_the_same_order_across_rebuilds() {
    // §8.5：Weight Descending 的并列项以身份键升序为次键。
    let a = tied_dataset();
    let mut b = common::count_builder();
    let recording = b.context().recording_id;
    // 换一种灌入顺序，构造出同一棵树
    for (name, weight) in [("e", 5.0), ("c", 5.0), ("a", 5.0), ("d", 5.0), ("b", 5.0)] {
        let mut stack = common::java_stack(&[name]);
        stack.recording_id = recording;
        b.absorb_stack(&stack, Some(&common::count_weight(weight)))
            .expect("同口径");
    }
    let b = FlameGraphDataset::from_builder(b, "ds");

    let names = |dataset: &FlameGraphDataset| -> Vec<String> {
        dataset.tree.nodes[dataset.tree.root]
            .children
            .iter()
            .map(|id| dataset.tree.nodes[*id].display_name.clone())
            .collect()
    };
    assert_ne!(
        names(&a),
        names(&b),
        "两个数据集的插入顺序确实不同，否则下面两条断言是空转（实测 {:?} vs {:?}）",
        names(&a),
        names(&b)
    );
    let order = |dataset: &FlameGraphDataset| -> Vec<String> {
        let ids = dataset
            .tree
            .sorted_children(dataset.tree.root, SortOrder::WeightDescending);
        ids.iter()
            .map(|id| dataset.tree.nodes[*id].display_name.clone())
            .collect()
    };
    assert_eq!(
        order(&a),
        order(&b),
        "§8.5：五个并列权重的子节点顺序不该取决于谁先被灌进来"
    );
    // 两个数据集的节点下标不同（插入顺序不同），所以按「显示名 → 横坐标」比对；
    // 按 rects 数组序比对只会拿节点 id 顺序的不同当作布局不一致。
    let positions = |dataset: &FlameGraphDataset| -> std::collections::BTreeMap<String, u32> {
        wide(dataset)
            .rects
            .iter()
            .filter(|rect| rect.depth == 1 && rect.visible)
            .map(|rect| {
                (
                    dataset.tree.nodes[rect.node_id].display_name.clone(),
                    rect.x.to_bits(),
                )
            })
            .collect()
    };
    assert_eq!(
        positions(&a),
        positions(&b),
        "并列权重下算出的横坐标也必须一致"
    );
    // 真正要证的是「从左到右的绘制顺序」，所以按 x 排序后读名字；
    // 拿 BTreeMap 的键序做这件事只会永远得到字母序，等于没断言。
    let mut left_to_right: Vec<(u32, String)> = wide(&a)
        .rects
        .iter()
        .filter(|rect| rect.depth == 1 && rect.visible)
        .map(|rect| (rect.x.to_bits(), dataset_name(&a, rect.node_id)))
        .collect();
    left_to_right.sort();
    assert_eq!(
        left_to_right
            .iter()
            .map(|(_, name)| name.clone())
            .collect::<Vec<_>>(),
        vec!["a#run()V", "b#run()V", "c#run()V", "d#run()V", "e#run()V"],
        "§8.5：并列项从左到右就是身份键升序"
    );
}

fn dataset_name(dataset: &FlameGraphDataset, node_id: usize) -> String {
    dataset.tree.nodes[node_id].display_name.clone()
}

#[test]
fn source_order_is_a_different_and_also_stable_choice() {
    // §8.5 保留了采集顺序这一档，它必须真的与降序不同。
    let dataset = tied_dataset();
    let descending = dataset
        .tree
        .sorted_children(dataset.tree.root, SortOrder::WeightDescending);
    let source = dataset
        .tree
        .sorted_children(dataset.tree.root, SortOrder::SourceOrder);
    assert_ne!(
        descending, source,
        "并列权重时两档排序应当给出不同结果，否则这一档没有意义"
    );
    assert_eq!(
        source, dataset.tree.nodes[dataset.tree.root].children,
        "Source Order 就是插入顺序"
    );
}

#[test]
fn pixel_aggregation_hides_rects_but_never_touches_the_analysis() {
    // §8.7 末句 + §13.4 末句：渲染降级不丢分析数据。
    let dataset = dataset_of(&[
        (&["main", "big"], 900.0),
        (&["main", "dust"], 1.0),
        (&["main", "grain"], 1.0),
    ]);
    let folded_before = jpa_visualization::export::folded(&dataset);
    let nodes_before = dataset.tree.node_count();
    let root_before = dataset.tree.root_total();

    let squeezed =
        Layout::compute(&dataset.tree, &dataset.basis, LayoutOptions::new(60.0)).expect("可布局");
    let dust = squeezed
        .rects
        .iter()
        .find(|rect| {
            node_at(&dataset.tree, rect).is_some_and(|node| node.display_name == "dust#run()V")
        })
        .expect("有 dust 矩形");
    assert!(!dust.visible, "1/902 的权重在 60px 画布上不足阈值");
    assert_eq!(
        dust.hidden_by,
        Some(HiddenBy::SubPixel),
        "隐藏原因必须写成「并入父节点」而不是留空"
    );
    assert!(
        squeezed.accounting.is_conserved(),
        "§8.7：降级后必须仍能说出去了多少 Self，实测 {:?}",
        squeezed.accounting
    );
    assert!(squeezed.accounting.aggregated_self > 0.0);
    // 最关键的一条：布局是只读消费者。
    assert_eq!(
        dataset.tree.node_count(),
        nodes_before,
        "树本身一个节点没少"
    );
    assert_eq!(
        dataset.tree.root_total(),
        root_before,
        "根宽度没被布局改写过"
    );
    assert_eq!(
        jpa_visualization::export::folded(&dataset),
        folded_before,
        "§13.4：渲染降级后导出的分析数据必须逐字节不变"
    );
    assert_eq!(
        to_json(&dataset, Some(&squeezed))
            .matches("\"node_id\"")
            .count(),
        nodes_before - 1,
        "被隐藏的节点仍要出现在导出里（只有根是容器不导）"
    );
    // 最关键的一条：布局是只读消费者，导出里的权重段不能因降级而变。
    let weight_lines = |text: &str| -> Vec<String> {
        text.lines()
            .filter(|line| {
                let t = line.trim_start();
                [
                    "\"self\":",
                    "\"total\":",
                    "\"self_samples\":",
                    "\"total_samples\":",
                ]
                .iter()
                .any(|key| t.starts_with(key))
            })
            .map(str::to_string)
            .collect()
    };
    assert_eq!(
        weight_lines(&to_json(&dataset, Some(&squeezed))),
        weight_lines(&to_json(&dataset, None)),
        "§13.4：布局只改矩形，不改任何一个节点的权重行"
    );
}

#[test]
fn depth_limit_and_collapse_hide_their_whole_subtree() {
    // §8.7：限深与折叠是「连带隐藏」，像素阈值不是。
    let dataset = dataset_of(&[(&["l1", "l2", "l3", "l4"], 10.0)]);
    let mut options = LayoutOptions::new(800.0).without_pixel_aggregation();
    options.depth_limit = Some(2);
    let laid = Layout::compute(&dataset.tree, &dataset.basis, options).expect("可布局");
    let hidden = laid
        .rects
        .iter()
        .filter(|rect| !rect.visible && rect.hidden_by == Some(HiddenBy::DepthLimit))
        .count();
    assert!(hidden >= 2, "深度 3 与 4 都应被限深挡掉，实测 {hidden}");
    assert!(
        laid.accounting.hidden_self > 0.0,
        "限深隐藏的 Self 必须进账，否则占比会凭空变大"
    );
    assert!(laid.accounting.is_conserved());

    let mut options = LayoutOptions::new(800.0).without_pixel_aggregation();
    let l2 = dataset
        .tree
        .nodes
        .iter()
        .find(|node| node.display_name == "l2#run()V")
        .expect("有 l2")
        .node_id;
    options.collapsed = vec![l2];
    let folded = Layout::compute(&dataset.tree, &dataset.basis, options).expect("可布局");
    let l3 = dataset
        .tree
        .nodes
        .iter()
        .find(|node| node.display_name == "l3#run()V")
        .expect("有 l3")
        .node_id;
    assert_eq!(
        folded.rects[l3].hidden_by,
        Some(HiddenBy::Filtered),
        "§8.7：折叠父节点要连带隐藏子树"
    );
    assert!(HiddenBy::Filtered.propagates() && !HiddenBy::SubPixel.propagates());
}

#[test]
fn viewport_culling_returns_a_stable_ordered_subset() {
    // §8.7「局部放大」+ POC-10 渲染结论第三条：帧时与总节点数解耦的前提。
    let rows = read_collapsed(&collapsed_path(
        "GD-P12-jdk21-macos-aarch64-cpu",
        "cpu.collapsed",
    ));
    // 行数据借自 `rows`，先把借用好的名字向量存住再喂给 `dataset_of`。
    let owned: Vec<Vec<&str>> = rows
        .iter()
        .map(|row| row.frames.iter().map(String::as_str).collect())
        .collect();
    let pairs: Vec<(&[&str], f64)> = owned
        .iter()
        .zip(&rows)
        .map(|(names, row)| (names.as_slice(), row.weight))
        .collect();
    let dataset = dataset_of(&pairs);
    let laid =
        Layout::compute(&dataset.tree, &dataset.basis, LayoutOptions::new(1600.0)).expect("可布局");
    let all = laid.visible_rects();
    let slice = laid.in_viewport((200.0, 400.0));
    assert!(
        slice.len() < all.len(),
        "裁剪必须真的少东西，否则 POC-10 的第三条前提没落地"
    );
    let again = laid.in_viewport((400.0, 200.0));
    assert_eq!(
        slice.iter().map(|rect| rect.node_id).collect::<Vec<_>>(),
        again.iter().map(|rect| rect.node_id).collect::<Vec<_>>(),
        "视口两端写反不该改变裁剪结果（内部取 min/max）"
    );
    assert!(
        slice
            .windows(2)
            .all(|pair| pair[0].node_id < pair[1].node_id),
        "§8.7：裁剪集合按节点下标升序，帧间稳定才不会引起重绘闪烁"
    );
    assert!(slice.iter().all(|rect| rect.visible));
}

#[test]
fn hit_test_prefers_the_deepest_covering_rect() {
    // §10.1 Hover/Click：子节点覆盖父节点时必须取最上层。
    let dataset = dataset_of(&[(&["parent", "child"], 10.0)]);
    let laid =
        Layout::compute(&dataset.tree, &dataset.basis, LayoutOptions::new(800.0)).expect("可布局");
    let parent = dataset
        .tree
        .nodes
        .iter()
        .find(|node| node.display_name == "parent#run()V")
        .expect("有 parent");
    let child = dataset
        .tree
        .nodes
        .iter()
        .find(|node| node.display_name == "child#run()V")
        .expect("有 child");
    let rect = &laid.rects[child.node_id];
    assert_eq!(
        laid.hit_test(rect.x + 1.0, rect.y + 1.0),
        Some(child.node_id),
        "命中点在子上必须返回子而不是盖住同一区域的父"
    );
    let parent_rect = &laid.rects[parent.node_id];
    let outside_child = parent_rect.x + parent_rect.width - 0.5;
    assert_eq!(
        laid.hit_test(outside_child, parent_rect.y + 1.0),
        Some(parent.node_id)
    );
    assert_eq!(
        laid.hit_test(-50.0, -50.0),
        None,
        "画布外不该命中任何东西，否则 UI 会出现幽灵高亮"
    );
}

#[test]
fn geometry_checks_pass_a_real_layout_and_flag_a_broken_one() {
    // §8.1 三条几何判据。
    let dataset = dataset_of(&[
        (&["main", "a"], 7.0),
        (&["main", "b"], 3.0),
        (&["main", "b", "c"], 3.0),
    ]);
    let laid =
        Layout::compute(&dataset.tree, &dataset.basis, LayoutOptions::new(900.0)).expect("可布局");
    assert_eq!(
        check_geometry(&dataset.tree, &laid),
        Vec::<String>::new(),
        "正常树不该报任何几何问题"
    );

    let mut broken = laid.clone();
    if let Some(rect) = broken
        .rects
        .iter_mut()
        .find(|rect| rect.visible && rect.depth == 1)
    {
        rect.width = -4.0;
    }
    let problems = check_geometry(&dataset.tree, &broken);
    assert!(
        problems.iter().any(|problem| problem.contains("宽度非法")),
        "负宽度必须被抓到，实测 {problems:?}"
    );

    let mut overflowing = laid;
    if let Some(rect) = overflowing
        .rects
        .iter_mut()
        .find(|rect| rect.visible && rect.depth == 2)
    {
        rect.x += 500.0;
    }
    assert!(
        check_geometry(&dataset.tree, &overflowing)
            .iter()
            .any(|problem| problem.contains("越过父节点")),
        "子越过父右边界必须被抓到"
    );
}

#[test]
fn orientation_and_view_are_both_reported_back() {
    // §8.2 两种方向 + §7.5 Self 以条带内子矩形表达，不改变宽度口径。
    let dataset = dataset_of(&[(&["main", "leaf"], 8.0), (&["main"], 2.0)]);
    for orientation in Orientation::ALL {
        let laid = Layout::compute(
            &dataset.tree,
            &dataset.basis,
            LayoutOptions {
                orientation,
                ..LayoutOptions::new(800.0)
            },
        )
        .expect("可布局");
        assert_eq!(laid.options.orientation, orientation);
        assert!(
            orientation.uses_total_width(),
            "§7.5：宽度始终是 Total 口径"
        );
        let depths: Vec<(u32, f32)> = laid
            .rects
            .iter()
            .filter(|rect| rect.visible)
            .map(|rect| (rect.depth, rect.y))
            .collect();
        let deepest = depths
            .iter()
            .max_by_key(|(depth, _)| *depth)
            .expect("有最深一层");
        let shallowest = depths
            .iter()
            .min_by_key(|(depth, _)| *depth)
            .expect("有最浅一层");
        match orientation {
            Orientation::Flame => assert!(deepest.1 < shallowest.1, "火焰图叶子应在更靠上的位置"),
            Orientation::Icicle => assert!(deepest.1 > shallowest.1, "冰柱图叶子应在更靠下的位置"),
        }
    }

    let overlay = Layout::compute(
        &dataset.tree,
        &dataset.basis,
        LayoutOptions {
            view: View::SelfOverlay,
            ..LayoutOptions::new(800.0)
        },
    )
    .expect("可布局");
    let leaf = overlay
        .rects
        .iter()
        .find(|rect| {
            node_at(&dataset.tree, rect).is_some_and(|node| node.display_name == "leaf#run()V")
        })
        .expect("有 leaf");
    let main = overlay
        .rects
        .iter()
        .find(|rect| {
            node_at(&dataset.tree, rect).is_some_and(|node| node.display_name == "main#run()V")
        })
        .expect("有 main");
    assert!(
        (leaf.inner_ratio - 1.0).abs() < 1e-6,
        "纯叶子节点的 Self 占比就是 100%"
    );
    assert!(
        main.inner_ratio > 0.0 && main.inner_ratio < 1.0,
        "Self 用条带内比例表达，实测 {}",
        main.inner_ratio
    );
}

#[test]
fn layout_refuses_an_unusable_canvas_or_root() {
    // §8.1 前置校验：拿不到合法输入就直接失败，不画一张误导的图。
    let dataset = dataset_of(&[(&["a"], 1.0)]);
    for width in [0.0f32, -1.0, f32::NAN, f32::INFINITY] {
        assert!(
            Layout::compute(&dataset.tree, &dataset.basis, LayoutOptions::new(width)).is_err(),
            "宽度 {width} 不该被接受"
        );
    }
    let count_only = WeightBasis::CountOnly;
    assert!(
        Layout::compute(&dataset.tree, &count_only, LayoutOptions::new(800.0)).is_err(),
        "§7.1：计数口径没有宽度可言"
    );
}

#[test]
fn golden_fixture_lays_out_without_geometry_violations() {
    // 整条链路：真实 fixture → 树 → 布局 → 几何校验 → 权重守恒。
    let rows = read_collapsed(&collapsed_path(
        "GD-P12-jdk21-macos-aarch64-cpu",
        "cpu.collapsed",
    ));
    let owned: Vec<Vec<&str>> = rows
        .iter()
        .map(|row| row.frames.iter().map(String::as_str).collect())
        .collect();
    let pairs: Vec<(&[&str], f64)> = owned
        .iter()
        .zip(&rows)
        .map(|(names, row)| (names.as_slice(), row.weight))
        .collect();
    let dataset = dataset_of(&pairs);
    let laid =
        Layout::compute(&dataset.tree, &dataset.basis, LayoutOptions::new(1280.0)).expect("可布局");
    assert_eq!(check_geometry(&dataset.tree, &laid), Vec::<String>::new());
    assert!(laid.accounting.is_conserved(), "§8.7 权重守恒");
    assert_eq!(
        laid.rects.len(),
        dataset.tree.node_count(),
        "矩形与节点一一对应"
    );
    assert_eq!(
        laid.unit_label,
        jpa_visualization::flame::unit_tag(jpa_domain::profile::WeightUnit::Count),
        "§7.3 单位要随布局带出去"
    );
    let disclosed: Vec<&str> = laid
        .accounting
        .disclosure()
        .into_iter()
        .map(|(key, _)| key)
        .collect();
    for key in ["DRAWN_RECTS", "UNDRAWN_NODES", "ROOT_TOTAL", "CONSERVED"] {
        assert!(disclosed.contains(&key), "§8.7 披露缺 {key}");
    }
}
