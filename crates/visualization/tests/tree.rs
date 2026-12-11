//! 栈归并建树的集成验收（WP-P4-007，JPA-04-003 §5/§6）。
//!
//! 与 `src/flame.rs` 的单元测试分工：单元测的是「一条规则怎么写」，本文件测的是
//! 「拿真实 fixture 与真实 domain 对象走完整入口，树是不是仍然自洽」——并且与
//! `crates/analysis-cpu/tests/golden_aggregation.rs` **共用同一份 golden 声明**：
//! 火焰图与热点表各算一遍 Self/Total 时，两份数字必须能互相对上，否则差异会被
//! 读成 bug 而不是口径。

mod common;

use std::collections::BTreeMap;

use common::{
    collapsed_path, count_builder, count_weight, dataset_of, inline_frame, java_stack,
    native_frame, nodes_named, read_collapsed, stack_of, symbol_only_frame, truncated_stack,
};
use jpa_domain::profile::{SampleWeight, WeightSemantics, WeightUnit};
use jpa_visualization::flame::{
    FlameGraphDataset, FlameNode, FlameTree, FrameIdentity, RootMode, StackDirection,
    UNATTRIBUTED_THREAD,
};

/// golden 目录名与 collapsed 文件名。
fn fixture_of(id: &str) -> (&'static str, &'static str) {
    match id {
        "GD-P12" => ("GD-P12-jdk21-macos-aarch64-cpu", "cpu.collapsed"),
        "GD-P13" => ("GD-P13-jdk21-macos-aarch64-wall", "wallclock.collapsed"),
        other => panic!("未登记的 golden id {other}"),
    }
}

/// 原始 golden 文本（所有解析器共用一次读取逻辑）。
fn golden_yaml(id: &str) -> String {
    std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("tests/golden/profile")
            .join(format!("{id}.yaml")),
    )
    .expect("golden 期望表存在")
}

/// golden 头部声明的三个聚合口径数字（与 analysis-cpu 同一份出处，不另写一套）。
#[derive(Debug)]
struct Declared {
    total_weight: f64,
    stack_count: u64,
    depth_max: u64,
}

fn golden(id: &str) -> (Declared, Vec<common::Collapsed>) {
    let fixture = fixture_of(id);
    let text = golden_yaml(id);
    let mut out = Declared {
        total_weight: f64::NAN,
        stack_count: 0,
        depth_max: 0,
    };
    for line in text.lines() {
        // 只取顶层三行标量声明；`frames:` 之后的缩进行里没有这三个键。
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        if key.starts_with(' ') || key.is_empty() {
            continue;
        }
        let value = value.trim();
        match key {
            "total_weight" => out.total_weight = value.parse().expect("total_weight 是数字"),
            "stack_count" => out.stack_count = value.parse().expect("stack_count 是数字"),
            "depth_max" => out.depth_max = value.parse().expect("depth_max 是数字"),
            _ => {}
        }
    }
    (out, read_collapsed(&collapsed_path(fixture.0, fixture.1)))
}

/// collapsed 行 → `dataset_of` 需要的借用切片。
fn borrowed(rows: &[common::Collapsed]) -> Vec<(Vec<&str>, f64)> {
    rows.iter()
        .map(|row| (row.frames.iter().map(String::as_str).collect(), row.weight))
        .collect()
}

#[test]
fn golden_tree_neither_invents_nor_drops_weight() {
    // §6.2 归并 + §7.4 根宽度：树形怎么变，权重账不能变。
    let (expected, rows) = golden("GD-P12");
    let pairs = borrowed(&rows);
    let refs: Vec<(&[&str], f64)> = pairs
        .iter()
        .map(|(names, weight)| (names.as_slice(), *weight))
        .collect();
    let dataset = dataset_of(&refs);
    let tree = &dataset.tree;

    assert_eq!(
        tree.stats.stacks_absorbed, expected.stack_count,
        "§6.2：一条 collapsed 行是一条栈，17 行不得被并成更少的栈"
    );
    assert_eq!(
        dataset.root_total(),
        expected.total_weight,
        "§7.4：根宽度就是 golden 声明的 total_weight，多一帧少一帧都算错"
    );
    let self_sum: f64 = tree.nodes.iter().map(|node| node.self_weight).sum();
    assert_eq!(
        self_sum, expected.total_weight,
        "ΣSelf == 总权重（不吞不造）"
    );
    assert_eq!(
        u64::from(tree.max_depth),
        expected.depth_max,
        "§8.3：最深一条栈 50 帧，根占深度 0，故节点深度上界就是帧数"
    );
    assert!(
        tree.stats.frames_merged > 0,
        "§6.2 的共用前缀必须真的发生归并，否则这条规则没被检验"
    );
}

#[test]
fn parent_total_always_covers_its_children_and_deep_chains_stay_deep() {
    // §7.6 父子校验是树自己的不变量，与布局无关。
    let (_, rows) = golden("GD-P12");
    let pairs = borrowed(&rows);
    let refs: Vec<(&[&str], f64)> = pairs
        .iter()
        .map(|(names, weight)| (names.as_slice(), *weight))
        .collect();
    let dataset = dataset_of(&refs);
    let tree = &dataset.tree;

    for node in &tree.nodes {
        let children = node.children_total(&tree.nodes);
        assert!(
            children - node.total_weight <= 1e-9,
            "§7.6：{} 的子节点合计 {} 超过了它的 Total {}",
            node.display_name,
            children,
            node.total_weight
        );
    }
    let deep = tree
        .nodes
        .iter()
        .filter(|node| node.display_name.starts_with("deep.d"))
        .count();
    assert!(
        deep >= 49,
        "§8.3 深栈不得被压平：deep 链应有 49 层节点，实测 {deep}"
    );
    assert_eq!(
        nodes_within(tree, 1).len(),
        tree.nodes.iter().filter(|node| node.depth <= 1).count(),
        "§8.7 深度受限遍历恰好覆盖 ≤ 1 的节点（含根）"
    );
    assert!(nodes_within(tree, 1).contains(&tree.root), "根深度为 0");
    assert!(
        !nodes_within(tree, 1).contains(
            &tree
                .nodes
                .iter()
                .find(|node| node.depth == 2)
                .expect("有第二层")
                .node_id
        ),
        "§8.7：限深必须把更深的节点排除在外，否则深度约束只是说说"
    );
}

fn nodes_within(tree: &FlameTree, depth: u32) -> Vec<usize> {
    tree.nodes_within_depth(depth)
}

#[test]
fn folded_output_round_trips_back_to_the_same_weights() {
    // §6.6 Folded 是中间表示：它必须能被重新读回得到同一批数字。
    let dataset = dataset_of(&[
        (&["main", "a;1", "leaf"], 3.0),
        (&["main", "a;1", "other"], 2.0),
        (&["main"], 1.0),
    ]);
    let folded = dataset.tree.folded_stacks();
    assert_eq!(folded.len(), 3, "三个有 Self 的节点三行");

    let reparsed: Vec<(Vec<String>, f64)> = folded
        .iter()
        .map(|line| {
            let (chain, weight) = line.rsplit_once(' ').expect("folded 行带权重");
            (
                // 必须用层的 `split_frames`：按字面 `;` 切分会把转义过的
                // 帧名内部劈成两半，那个用例就根本不是在测往返。
                jpa_visualization::flame::split_frames(chain),
                weight.parse().expect("权重是数字"),
            )
        })
        .collect();
    let total: f64 = reparsed.iter().map(|(_, weight)| weight).sum();
    assert_eq!(total, 6.0, "含分隔符的帧名走完一圈后权重账不变");
    assert!(
        reparsed.iter().any(
            |(chain, weight)| *weight == 3.0 && chain.iter().any(|frame| frame == "a;1#run()V")
        ),
        "帧名里的分号必须能原样回来，实测 {reparsed:?}"
    );
}

#[test]
fn inline_and_native_frames_keep_their_own_evidence_in_the_tree() {
    // §6.3 Inline 参与身份 + §18.4-6 推断帧不得伪装直接采集。
    let mut b = count_builder();
    let recording = b.context().recording_id;
    let mut stack = java_stack(&["caller"]);
    stack.recording_id = recording;
    stack.push_frame(inline_frame(1, "inlined"));
    stack.push_frame(native_frame(2, "libjvm.so", "JVM_Run"));
    stack.frame_count = stack.frames.len() as u32;
    stack.stack_depth = Some(stack.frames.len() as u32);
    b.absorb_stack(&stack, Some(&count_weight(4.0)))
        .expect("同口径不该被拒");
    let dataset = FlameGraphDataset::from_builder(b, "ds-kinds");
    let tree = &dataset.tree;

    let inline = tree
        .nodes
        .iter()
        .find(|node| node.display_name == "inlined#run()V")
        .expect("内联帧仍要成节点");
    assert!(inline.inline, "§6.3：内联标记是身份的一部分，丢了就分不开");
    let native = tree
        .nodes
        .iter()
        .find(|node| node.identity.kind_tag() == "NATIVE")
        .expect("native 帧仍要成节点");
    assert_eq!(
        native.identity.key(),
        "N|1|libjvm.so|JVM_Run@B:build-libjvm.so",
        "可定位的 native 帧身份键带 admissible 标志与 Build ID，与只有符号名的区分开"
    );
    assert!(
        !native.incomplete,
        "带 Build ID 的 native 帧不该被标成证据不完整"
    );
    assert_eq!(
        native.frame_type,
        jpa_domain::profile::FrameType::NativeFrame,
        "§18.4-2 帧形态是必填字段，不能只活在展示名里"
    );
}

#[test]
fn truncated_and_unresolved_stacks_are_kept_not_deleted() {
    // §6.4 末句「归一化不删帧」+ §12.1 质量提示：删掉会让调用路径看起来完整。
    let mut b = count_builder();
    let recording = b.context().recording_id;
    let mut cut = truncated_stack(&["unwind", "deep"]);
    cut.recording_id = recording;
    b.absorb_stack(&cut, Some(&count_weight(5.0)))
        .expect("截断栈照旧建树");
    let mut unknown = stack_of(vec![symbol_only_frame(0, "com.Foo.mystery")]);
    unknown.recording_id = recording;
    b.absorb_stack(&unknown, Some(&count_weight(2.0)))
        .expect("只有符号名的栈也要建树");
    let dataset = FlameGraphDataset::from_builder(b, "ds-kept");
    let tree = &dataset.tree;

    assert_eq!(
        tree.nodes.len(),
        1 + 2 + 1,
        "截断栈两个节点 + 无身份栈一个节点 + 根，一个都不能少"
    );
    assert_eq!(
        dataset.quality.truncated_stacks, 1,
        "§12.1：一条截断栈记一条，不能被展开成路径上的两个节点"
    );
    assert_eq!(
        tree.stats.incomplete_nodes, 3,
        "§12.3：截断栈的 2 个节点 + 无身份帧的 1 个节点都是不完整节点"
    );
    assert!(
        !tree.nodes[tree.root].incomplete,
        "根是容器（§6.5），不该被标成证据不完整"
    );
    assert_eq!(
        dataset.quality.unknown_frames, 1,
        "只剩符号名的帧要计入 Unknown 档（§18.1-5）"
    );
    assert!(dataset.quality.has_disclosure(), "§12.1 有提示就必须能展示");
}

#[test]
fn thread_root_separates_branches_and_marks_unattributed_ones() {
    // §6.5 根节点形态 + §11.1 线程分支。
    let mut b = count_builder().root_mode(RootMode::ThreadRoot);
    let recording = b.context().recording_id;
    for thread in [7u64, 8] {
        let mut stack = java_stack(&["worker"]);
        stack.recording_id = recording;
        stack.thread_id = Some(jpa_domain::thread::ThreadId {
            jvm_instance_id: jpa_domain::kernel::JvmInstanceId::new(),
            jvm_thread_id: thread,
            thread_type: jpa_domain::thread::ThreadType::Platform,
            native_thread_id: None,
        });
        b.absorb_stack(&stack, Some(&count_weight(1.0)))
            .expect("同口径不该被拒");
    }
    let mut orphan = java_stack(&["worker"]);
    orphan.recording_id = recording;
    b.absorb_stack(&orphan, Some(&count_weight(1.0)))
        .expect("无归属样本也要建树");
    let dataset = FlameGraphDataset::from_builder(b, "ds-threads");

    let branches = &dataset.tree.nodes[dataset.tree.root].children;
    assert_eq!(branches.len(), 3, "两个线程 + 一个无归属，三条分支");
    assert_eq!(
        dataset.quality.threads_incomplete, 1,
        "无归属线程必须被数出来，否则「线程维度完整」是假的"
    );
    let roles: Vec<String> = branches
        .iter()
        .map(|id| match &dataset.tree.nodes[*id].identity {
            FrameIdentity::Container { role } => role.clone(),
            other => other.kind_tag().to_string(),
        })
        .collect();
    assert!(
        roles.iter().any(|role| role.contains(UNATTRIBUTED_THREAD)),
        "无归属分支要能被认出来，实测 {roles:?}"
    );
    assert_eq!(
        dataset.root_mode,
        RootMode::ThreadRoot,
        "§5.1 根形态要进数据集，否则两张图无法区分"
    );
    assert_eq!(dataset.root_total(), 3.0, "线程分支的合计仍是根宽度");
}

#[test]
fn a_refused_weight_leaves_no_trace_in_the_tree() {
    // §18.3-5 / §9.5：口径不符即拒收，而且不能留下半成品节点。
    let mut b = count_builder();
    let recording = b.context().recording_id;
    let mut good = java_stack(&["ok"]);
    good.recording_id = recording;
    b.absorb_stack(&good, Some(&count_weight(1.0)))
        .expect("正常");

    let mut foreign = java_stack(&["foreign"]);
    foreign.recording_id = jpa_domain::ids::RecordingId::new();
    assert!(
        b.absorb_stack(&foreign, Some(&count_weight(9.0))).is_err(),
        "跨 Recording 必须被拒，否则图上出现两个 Recording 混合的占比"
    );

    let mut cpu = java_stack(&["ok"]);
    cpu.recording_id = recording;
    assert!(
        b.absorb_stack(
            &cpu,
            Some(&SampleWeight::raw(
                3.0,
                WeightUnit::Millisecond,
                WeightSemantics::WallTimeEstimate,
            )),
        )
        .is_err(),
        "§18.3-5：CPU 数据集不接受 wall-clock 权重"
    );

    let tree = b.build();
    assert_eq!(tree.root_total(), 1.0, "被拒的权重一分都不能进树");
    assert_eq!(tree.stats.refused_stacks, 2);
    assert!(nodes_named(&tree, "foreign#run()V").is_empty());
    assert_eq!(nodes_named(&tree, "ok#run()V").len(), 1);
}

#[test]
fn declared_direction_changes_hierarchy_but_never_the_weight_account() {
    // §6.4 方向由采集侧声明：翻转只改层级，不改任何数字。
    let (expected, rows) = golden("GD-P13");
    let pairs = borrowed(&rows);
    let refs: Vec<(&[&str], f64)> = pairs
        .iter()
        .map(|(names, weight)| (names.as_slice(), *weight))
        .collect();
    let down = dataset_of(&refs);
    let mut b = count_builder().direction(StackDirection::LeafFirst);
    let recording = b.context().recording_id;
    for (names, weight) in &pairs {
        let mut stack = java_stack(names);
        stack.recording_id = recording;
        b.absorb_stack(
            &stack,
            Some(&SampleWeight::raw(
                *weight,
                WeightUnit::Count,
                WeightSemantics::SampleCount,
            )),
        )
        .expect("同一口径不该被拒");
    }
    let up = FlameGraphDataset::from_builder(b, "ds-upward");

    assert!(
        (down.root_total() - expected.total_weight).abs() < 1e-9,
        "GD-P13 的根宽度就是 golden 声明的 {}",
        expected.total_weight
    );
    assert_eq!(
        up.root_total(),
        down.root_total(),
        "§6.4：方向只决定层级，不该动权重账"
    );
    let self_sum =
        |tree: &FlameTree| -> f64 { tree.nodes.iter().map(|node| node.self_weight).sum() };
    assert_eq!(self_sum(&up.tree), self_sum(&down.tree), "ΣSelf 与方向无关");
    assert_eq!(down.direction, StackDirection::RootFirst);
    assert_eq!(up.direction, StackDirection::LeafFirst);
}

#[test]
fn recursion_keeps_one_node_per_call_site_and_counts_total_once() {
    // §8.3 + §13.3：递归的同一身份在同一栈里只计一次 Total。
    let mut b = count_builder();
    let recording = b.context().recording_id;
    let mut stack = java_stack(&["rec", "fib", "fib", "fib", "base"]);
    stack.recording_id = recording;
    b.absorb_stack(&stack, Some(&count_weight(11.0)))
        .expect("同口径不该被拒");
    let tree = b.build();

    let fibs = nodes_named(&tree, "fib#run()V");
    assert_eq!(fibs.len(), 3, "三个 fib 帧父节点各不相同，必须留三个节点");
    for id in &fibs {
        assert_eq!(
            tree.nodes[*id].total_weight, 11.0,
            "同一条栈只计一次 Total，不然深度会被读成耗时"
        );
        assert_eq!(tree.nodes[*id].self_weight, 0.0, "中间层没有 Self");
    }
    assert_eq!(
        nodes_named(&tree, "base#run()V")
            .into_iter()
            .map(|id| tree.nodes[id].self_weight)
            .sum::<f64>(),
        11.0,
        "Self 只落叶子"
    );
}

#[test]
fn same_frame_under_different_parents_stays_two_nodes() {
    // §6.3 合并规则的前半句：路径不同就不并，否则调用关系被抹平。
    let dataset = dataset_of(&[
        (&["x", "shared"], 4.0),
        (&["y", "shared"], 6.0),
        (&["x", "shared"], 1.0),
    ]);
    let tree = &dataset.tree;
    let shared = nodes_named(tree, "shared#run()V");
    assert_eq!(shared.len(), 2, "两个父节点下的 shared 不得并成一个");
    let total: f64 = shared.iter().map(|id| tree.nodes[*id].total_weight).sum();
    assert_eq!(total, 11.0, "同一路径的重复栈累加，不同路径各自记账");
    assert_eq!(tree.stats.stacks_absorbed, 3);
}

#[test]
fn profile_and_thread_roots_do_not_share_folded_identity() {
    // §6.5：两种根的图不能被 folded 误合并成一张。
    let plain = dataset_of(&[(&["worker", "task"], 2.0)]);
    let mut b = count_builder().root_mode(RootMode::ThreadRoot);
    let recording = b.context().recording_id;
    let mut stack = java_stack(&["worker", "task"]);
    stack.recording_id = recording;
    b.absorb_stack(&stack, Some(&count_weight(2.0)))
        .expect("同口径不该被拒");
    let threaded = FlameGraphDataset::from_builder(b, "ds-threaded");

    assert_eq!(
        plain.tree.nodes[plain.tree.root].identity.key(),
        "C|profile-root:PROFILE_ROOT",
        "根身份带根形态，否则两张图的根会被当成同一个节点"
    );
    assert_ne!(
        plain.tree.nodes[plain.tree.root].identity.key(),
        threaded.tree.nodes[threaded.tree.root].identity.key()
    );
    assert_eq!(
        threaded.tree.root_total(),
        plain.tree.root_total(),
        "根形态只改层级结构，不改宽度口径"
    );
}

/// golden 的逐帧期望表（§7.5/§7.6 的唯一数字出处）+ `deep_chain` 规则。
#[derive(Debug)]
struct GoldenTable {
    /// 帧名 → (Self, Total)
    frames: BTreeMap<String, (f64, f64)>,
    /// 深栈中间帧的公共前缀（由 `deep_chain.leaf` 去掉尾部数字得到）
    deep_prefix: String,
    /// 每个深栈中间帧的 Total（Self 一律 0）
    deep_each: f64,
    /// 深栈链长度
    deep_depth: u32,
}

/// 解析 `frames:` 表与 `deep_chain:` 规则。
///
/// 只认块内缩进行，且 `key: { self: N, total: M }` 必须能拆出两个数字——否则会
/// 把 `notes:` 里的散文当成一帧读进来，断言就变成了解析器自己的形状测试。
fn golden_table(id: &str) -> GoldenTable {
    let mut frames: BTreeMap<String, (f64, f64)> = BTreeMap::new();
    let mut deep = (String::new(), 0.0f64, 0u32);
    let mut section = "";
    for line in golden_yaml(id).lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !line.starts_with(' ') {
            section = trimmed.split(':').next().unwrap_or("");
            continue;
        }
        if trimmed.starts_with('#') {
            continue;
        }
        let Some((key, value)) = trimmed.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        match section {
            "frames" => {
                // 先剖掉行尾 `# 注释`（如 `{ … }   # 递归：每条 rec 栈计一次`），
                // 否则 `total` 会带着注释文本解析不出来。
                let row = value.split_once('}').map_or(value, |(head, _)| head);
                let body = row.trim().trim_start_matches('{');
                let mut self_weight = None;
                let mut total = None;
                for pair in body.split(',') {
                    if let Some((field, number)) = pair.split_once(':') {
                        let parsed: f64 = match number.trim().parse() {
                            Ok(value) => value,
                            Err(_) => continue,
                        };
                        match field.trim() {
                            "self" => self_weight = Some(parsed),
                            "total" => total = Some(parsed),
                            _ => {}
                        }
                    }
                }
                match (self_weight, total) {
                    (Some(self_weight), Some(total)) => {
                        frames.insert(key.to_string(), (self_weight, total));
                    }
                    // `deep_chain:` 块里的 `total_each: 15` 之类不是帧行，静默跳过
                    _ => assert!(
                        !row.contains("self"),
                        "帧行 {trimmed} 缺 self/total 之一，解析器要报错而不是吞掉"
                    ),
                }
            }
            "deep_chain" => match key {
                "total_each" => deep.1 = value.parse().expect("total_each 是数字"),
                "depth" => deep.2 = value.parse().expect("depth 是数字"),
                "leaf" => {
                    deep.0 = value
                        .trim_end_matches(|c: char| c.is_ascii_digit())
                        .to_string()
                }
                _ => {}
            },
            _ => {}
        }
    }
    assert!(!frames.is_empty(), "golden {id} 没解析出任何帧行");
    GoldenTable {
        frames,
        deep_prefix: deep.0,
        deep_each: deep.1,
        deep_depth: deep.2,
    }
}

/// 展示名去掉 `#run()V` 后缀：fixture 的帧名就是 golden 表里的键。
fn base_name(node: &FlameNode) -> &str {
    node.display_name
        .split_once('#')
        .map_or(node.display_name.as_str(), |(class, _)| class)
}

/// 按帧名聚合整棵树：Self 直接相加，Total 只算「同名祖先链上第一次出现」的那些节点。
///
/// 这一步是必须的：递归帧在树里按调用点展开成多个**嵌套**节点，把所有同名节点的
/// Total 相加会把同一条栈数好几次；而不同父节点下的同名节点是**分支**，必须相加。
/// golden 的口径是「每条栈计一次」，两种情况都得落到同一个数字上。
fn aggregate_by_name(tree: &FlameTree) -> (BTreeMap<String, f64>, BTreeMap<String, f64>) {
    let mut selfs: BTreeMap<String, f64> = BTreeMap::new();
    let mut totals: BTreeMap<String, f64> = BTreeMap::new();
    for node in tree.nodes.iter().filter(|node| node.node_id != tree.root) {
        let name = base_name(node).to_string();
        *selfs.entry(name.clone()).or_insert(0.0) += node.self_weight;
        let nested = {
            let mut ancestor = node.parent;
            let mut found = false;
            while let Some(id) = ancestor {
                if id != tree.root && base_name(&tree.nodes[id]) == name {
                    found = true;
                    break;
                }
                ancestor = tree.nodes[id].parent;
            }
            found
        };
        if !nested {
            *totals.entry(name).or_insert(0.0) += node.total_weight;
        }
    }
    (selfs, totals)
}

#[test]
fn every_golden_frame_number_is_reproduced_by_the_tree() {
    // §7.5/§7.6 逐数字对账：不是「总量对得上」，是**每一帧**都对得上。
    let table = golden_table("GD-P12");
    let (_, rows) = golden("GD-P12");
    let pairs = borrowed(&rows);
    let refs: Vec<(&[&str], f64)> = pairs
        .iter()
        .map(|(names, weight)| (names.as_slice(), *weight))
        .collect();
    let dataset = dataset_of(&refs);
    let (selfs, totals) = aggregate_by_name(&dataset.tree);

    for (name, (want_self, want_total)) in &table.frames {
        assert_eq!(
            selfs.get(name).copied(),
            Some(*want_self),
            "§7.5：{name} 的 Self 与 golden 表不符"
        );
        assert_eq!(
            totals.get(name).copied(),
            Some(*want_total),
            "§7.6：{name} 的 Total 与 golden 表不符"
        );
    }

    // 深栈中间帧由 `deep_chain` 规则整体描述，逐个核对而不是略过。
    let intermediates: Vec<&String> = selfs
        .keys()
        .filter(|name| {
            name.starts_with(&table.deep_prefix) && !table.frames.contains_key(name.as_str())
        })
        .collect();
    let leaf = format!("{}{}", table.deep_prefix, table.deep_depth - 1);
    let listed = table
        .frames
        .keys()
        .filter(|name| name.starts_with(&table.deep_prefix) && *name != &leaf)
        .count();
    assert_eq!(
        intermediates.len(),
        table.deep_depth as usize - 1 - listed,
        "§8.3：深度 {} 的链应当有 {} 个未列入表中的中间帧（叶子 {leaf} 在表里）",
        table.deep_depth,
        table.deep_depth as usize - 1 - listed
    );
    for name in &intermediates {
        assert_eq!(selfs[name.as_str()], 0.0, "§7.5：中间帧 {name} 不该有 Self");
        assert_eq!(
            totals[name.as_str()],
            table.deep_each,
            "deep_chain 规则：{name} 的 Total 应是 {}",
            table.deep_each
        );
    }

    // 反向：树里不得出现 golden 没声明的帧名（凭空造帧比丢帧更难发现）。
    let invented: Vec<&String> = selfs
        .keys()
        .filter(|name| !table.frames.contains_key(name.as_str()) && !intermediates.contains(name))
        .collect();
    assert!(
        invented.is_empty(),
        "树里出现了 golden 未声明的帧：{invented:?}"
    );
}
