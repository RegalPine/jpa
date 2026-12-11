//! WP-P4-011 集成测试：调用树 / 聚合图 / 递归与环（JPA-04-008 §6 / §8 / §12）。
//!
//! 这里要钉住的是 §8.4 与 §12.4 两条最容易被合并掉的规矩：
//! **树和图必须分别提供**，**图上有环不等于运行时有递归**。

mod common;

use common::{
    absorb_all, context_for, cpu_weight, java_frame, java_stack, native_frame, stack_of,
    wall_weight,
};
use jpa_analysis_method::callgraph::{CallAnalyzer, NodeKey, RecursionKind};
use jpa_analysis_method::identity::resolve;
use jpa_domain::ids::MethodId;
use jpa_domain::method::Method;

const SVC: &str = "com/foo/Service";
const JOB: &str = "com/foo/Job";
const UTIL: &str = "com/foo/Util";

/// §8.3：同一条栈上重复的身份必须保留层级，压成单节点就再也算不出递归深度。
#[test]
fn a_repeated_identity_on_one_stack_keeps_its_levels() {
    let context = context_for(&[("app", SVC, 1)]);
    let stack = java_stack(
        &[
            (SVC, "a", "()V"),
            (SVC, "b", "()V"),
            (SVC, "a", "()V"),
            (SVC, "b", "()V"),
        ],
        "app",
    );
    let analyzer = absorb_all(context, std::slice::from_ref(&stack), &cpu_weight(1.0));
    let tree = analyzer.tree();
    assert_eq!(tree.len(), 4, "四条帧就是四个树节点，同名不合并");
    assert_eq!(tree.max_depth, 3);
    assert_eq!(tree.roots.len(), 1);
    // 两个 `a` 是两个不同节点，且后者是前者的后代
    let a_key = tree.nodes[0].key.clone();
    let occurrences = tree.occurrences(&a_key);
    assert_eq!(occurrences.len(), 2, "同一身份在不同层级就是不同节点");
    assert_ne!(occurrences[0], occurrences[1]);
    assert!(
        analyzer
            .graph()
            .runtime_recursions()
            .iter()
            .all(|site| site.depth > 0),
        "递归观测必须带深度"
    );
}

/// §12.1 第一类：父帧即同一身份 ⇒ Direct。
#[test]
fn direct_recursion_is_labelled_as_such() {
    let context = context_for(&[("app", SVC, 1)]);
    let stack = java_stack(
        &[
            (SVC, "loop", "()V"),
            (SVC, "loop", "()V"),
            (SVC, "loop", "()V"),
        ],
        "app",
    );
    let analyzer = absorb_all(context, std::slice::from_ref(&stack), &cpu_weight(1.0));
    let sites = analyzer.graph().runtime_recursions();
    assert_eq!(sites.len(), 2, "三次出现 = 两次重复");
    assert!(
        sites.iter().all(|site| site.kind == RecursionKind::Direct),
        "紧邻重复是直接递归：{:?}",
        sites.iter().map(|site| site.kind).collect::<Vec<_>>()
    );
    let deepest = analyzer.deepest_recursion().expect("必须有最深观测");
    assert_eq!(deepest.depth, 2);
}

/// §12.1 第三类：一条栈上 ≥2 个身份各自重复 ⇒ Mutual，而不是笼统报成 Indirect。
#[test]
fn two_identities_repeating_on_one_stack_are_mutual_recursion() {
    let context = context_for(&[("app", SVC, 1)]);
    let stack = java_stack(
        &[
            (SVC, "even", "()V"),
            (SVC, "odd", "()V"),
            (SVC, "even", "()V"),
        ],
        "app",
    );
    let analyzer = absorb_all(context, std::slice::from_ref(&stack), &cpu_weight(1.0));
    let sites = analyzer.graph().runtime_recursions();
    assert_eq!(sites.len(), 1);
    assert_eq!(sites[0].kind, RecursionKind::Mutual, "A→B→A 是相互递归");
}

/// §12.4 的关键负例：三条互不相干的栈凑出一个环，**不得**报成递归。
#[test]
fn an_aggregated_cycle_is_not_reported_as_recursion() {
    let context = context_for(&[("app", SVC, 1), ("app", JOB, 1), ("app", UTIL, 1)]);
    let stacks = [
        java_stack(&[(SVC, "run", "()V"), (JOB, "work", "()V")], "app"),
        java_stack(&[(JOB, "work", "()V"), (UTIL, "help", "()V")], "app"),
        java_stack(&[(UTIL, "help", "()V"), (SVC, "run", "()V")], "app"),
    ];
    let analyzer = absorb_all(context, &stacks, &cpu_weight(1.0));
    let cycles = analyzer.graph().cycles();
    assert_eq!(cycles.len(), 1, "a→b→c→a 应被识别为一个环：{cycles:?}");
    assert!(
        analyzer.graph().runtime_recursions().is_empty(),
        "没有任何一条栈出现过重复身份，就没有运行时递归路径"
    );
    assert_eq!(analyzer.graph().recursive_cycles().len(), 0);
    assert_eq!(
        analyzer.graph().cycles_without_recursion().len(),
        1,
        "这个环只能报成聚合图环路（数据环路）"
    );
}

/// §13.3：递归深度不得被当成耗时——同一条栈里同一身份只贡献一次 Total。
#[test]
fn total_is_not_inflated_by_recursion_depth() {
    let context = context_for(&[("app", SVC, 1)]);
    let stack = java_stack(&[(SVC, "loop", "()V"), (SVC, "loop", "()V")], "app");
    let analyzer = absorb_all(context, std::slice::from_ref(&stack), &cpu_weight(10.0));
    let graph = analyzer.graph();
    let key = graph
        .keys()
        .into_iter()
        .next()
        .expect("一条栈至少一个身份")
        .clone();
    let node = graph.node(&key).expect("节点存在");
    assert_eq!(node.sample_count, 1, "一条样本就是一次，与递归深度无关");
    assert_eq!(node.total_weight.value(), Some(10.0));
    assert_eq!(
        node.self_weight.value(),
        Some(10.0),
        "叶子即自身，Self == Total 而不是 20"
    );
    assert_eq!(node.self_samples, 1);
    // 树上两个层级各自被经过一次
    let tree = analyzer.tree();
    assert_eq!(tree.len(), 2);
    assert_eq!(tree.nodes[0].metrics.sample_count, 1);
    assert_eq!(tree.nodes[1].metrics.sample_count, 1);
}

/// §18.3-6：不同单位/语义的权重不得并进同一个节点。
#[test]
fn weights_never_add_across_units_or_semantics() {
    let context = context_for(&[("app", SVC, 1)]);
    let mut analyzer = CallAnalyzer::new(context);
    let cpu = java_stack(&[(SVC, "run", "()V")], "app");
    analyzer.absorb_stack(&cpu, Some(&cpu_weight(10.0)));
    let wall = java_stack(&[(SVC, "run", "()V")], "app");
    analyzer.absorb_stack(&wall, Some(&wall_weight(5.0)));
    let key = analyzer.graph().keys()[0].clone();
    let node = analyzer.graph().node(&key).expect("节点存在");
    assert_eq!(
        node.total_weight.value(),
        Some(10.0),
        "第二条不同语义的权重必须被拒收，不得污染累计值"
    );
    assert_eq!(node.total_weight.refusals(), 1);
    assert_eq!(node.sample_count, 2, "样本数与权重口径是两件事");
}

/// 折叠 synthetic / bridge：归因上移到调用方，而不是丢掉。
#[test]
fn collapsing_a_bridge_frame_moves_attribution_to_the_caller() {
    let context = context_for(&[("app", SVC, 1)]);
    let caller = java_frame(0, SVC, "run", Some("()V"), "app");
    let bridge = java_frame(1, SVC, "access$0", Some("()V"), "app");
    let bridge_identity = resolve(&bridge, &context)
        .clone()
        .admissible()
        .expect("桥接帧本身也要有身份才可折叠");
    let mut method = Method::new(MethodId::new(), bridge_identity.clone());
    method.is_bridge = true;
    assert!(method.should_collapse_in_attribution());

    let mut analyzer = CallAnalyzer::new(context.clone());
    assert_eq!(analyzer.collapse(std::slice::from_ref(&method)), 1);
    let stack = stack_of(vec![caller, bridge]);
    let outcome = analyzer.absorb_stack(&stack, Some(&cpu_weight(7.0)));
    assert_eq!(outcome.collapsed, 1);
    assert_eq!(outcome.nodes, 1, "折叠后只剩调用方一个节点");
    assert_eq!(analyzer.tree().collapsed_nodes, 1);

    let key = NodeKey::Method(bridge_identity);
    assert!(
        analyzer.graph().node(&key).is_none(),
        "被折叠的身份不该在图上留一个假节点"
    );
    let run = analyzer.graph().keys()[0].clone();
    let node = analyzer.graph().node(&run).expect("调用方存在");
    assert_eq!(
        node.self_weight.value(),
        Some(7.0),
        "§7.7：桥接帧的耗时折进调用方，不是丢掉"
    );
}

/// 只有 `should_collapse_in_attribution()` 为真才折叠；拿不到身份就不能凭方法名猜。
#[test]
fn a_method_without_an_admissible_identity_cannot_be_registered_for_collapsing() {
    let context = context_for(&[("app", SVC, 1)]);
    // 缺描述符 → 退化为「类名+方法名」→ 没有身份
    let holder = java_frame(0, SVC, "access$0", None, "app");
    assert!(
        resolve(&holder, &context).clone().admissible().is_none(),
        "本用例的前提：这帧拿不到身份"
    );
    let mut analyzer = CallAnalyzer::new(context);
    assert_eq!(analyzer.collapse(&[]), 0);
    let stack = java_stack(&[(SVC, "run", "()V")], "app");
    let outcome = analyzer.absorb_stack(&stack, Some(&cpu_weight(1.0)));
    assert_eq!(
        outcome.collapsed, 0,
        "没有身份就没有可折叠项，不能凭方法名猜"
    );
    assert_eq!(outcome.nodes, 1);
}

/// §8.4：同一份数据下树与图给出的是两个不同形状。
#[test]
fn tree_and_graph_are_two_distinct_views() {
    let context = context_for(&[("app", SVC, 1), ("app", JOB, 1)]);
    let stacks = [
        java_stack(&[(SVC, "run", "()V"), (JOB, "work", "()V")], "app"),
        java_stack(&[(JOB, "work", "()V"), (SVC, "run", "()V")], "app"),
    ];
    let analyzer = absorb_all(context, &stacks, &cpu_weight(1.0));
    // 身份只有 2 个，但树上有 4 个位置（同一身份在两个上下文各占一节点）
    assert_eq!(analyzer.graph().len(), 2);
    assert!(
        analyzer.tree().len() > analyzer.graph().len(),
        "树保留上下文，图按身份合并"
    );
    assert_eq!(analyzer.tree().roots.len(), 2, "两条栈两个根");
    let svc = analyzer.graph().keys()[0].clone();
    assert!(
        analyzer.context_count(&svc) >= 1,
        "上下文数取自树上不同节点数"
    );
    // 图不是树：同一个身份可以有多个调用方，而树只认一个父
    assert!(
        analyzer.graph().callers_of(&svc).len() <= 1 || analyzer.tree().occurrences(&svc).len() > 1,
        "多调用方与多上下文必须分开记账"
    );
}

/// 每条边都要带来源栈与可信度，否则报告说不出「这条边凭什么」。
#[test]
fn every_edge_carries_its_stack_evidence() {
    let context = context_for(&[("app", SVC, 1)]);
    let stacks = [
        java_stack(&[(SVC, "run", "()V"), (SVC, "work", "()V")], "app"),
        java_stack(&[(SVC, "run", "()V"), (SVC, "work", "()V")], "app"),
    ];
    let analyzer = absorb_all(context, &stacks, &cpu_weight(1.0));
    let caller = analyzer.graph().keys()[0].clone();
    let edges = analyzer.graph().callees_of(&caller);
    assert_eq!(edges.len(), 1);
    let edge = edges[0].1;
    assert!(edge.confidence.admits_edge());
    assert_eq!(edge.observed_in, 2, "两条栈各给出一次这条边");
    assert!(
        edge.confidence
            .source_event
            .as_deref()
            .is_some_and(|text| text.starts_with("stack ")),
        "边必须可回谈到来源栈：{:?}",
        edge.confidence.source_event
    );
    assert_eq!(edge.kind.tag(), "SYNCHRONOUS_CALL");
}

/// Java → native 相邻记为跨界；纯 Java 相邻不得被报成跨界。
#[test]
fn a_java_to_native_neighbour_is_a_native_transition() {
    let context = context_for(&[("app", SVC, 1)]);
    let stack = stack_of(vec![
        java_frame(0, SVC, "run", Some("()V"), "app"),
        native_frame(1, "libjvm.so!slow_call"),
    ]);
    let analyzer = absorb_all(context, std::slice::from_ref(&stack), &cpu_weight(1.0));
    let caller = analyzer
        .graph()
        .keys()
        .into_iter()
        .find(|key| key.is_method_key())
        .expect("Java 侧有身份")
        .clone();
    let edges = analyzer.graph().callees_of(&caller);
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].1.kind.tag(), "NATIVE_TRANSITION");
}

/// 没有权重时只出计数，Self/Total 权重都不出数（§8.5 不用零冒充未知）。
#[test]
fn a_stack_without_weight_stays_count_only() {
    let context = context_for(&[("app", SVC, 1)]);
    let stack = java_stack(&[(SVC, "run", "()V")], "app");
    let mut analyzer = CallAnalyzer::new(context);
    analyzer.absorb_stack(&stack, None);
    let key = analyzer.graph().keys()[0].clone();
    let node = analyzer.graph().node(&key).expect("节点存在");
    assert_eq!(node.sample_count, 1, "计数照常累加");
    assert!(
        node.total_weight.value().is_none(),
        "没给权重就是没测到，不得报 0"
    );
    assert!(node.self_weight.value().is_none());
    assert!(
        node.invocations.is_none(),
        "调用次数需要独立证据（§18.3-4）"
    );
}

/// §12.1 第二类：中间隔了两个不同身份再出现 ⇒ 间接递归，不与相互递归混为一谈。
#[test]
fn three_distinct_identities_between_repeats_are_indirect_recursion() {
    let context = context_for(&[("app", SVC, 1), ("app", JOB, 1), ("app", UTIL, 1)]);
    let stack = java_stack(
        &[
            (SVC, "alpha", "()V"),
            (JOB, "beta", "()V"),
            (UTIL, "gamma", "()V"),
            (SVC, "alpha", "()V"),
        ],
        "app",
    );
    let analyzer = absorb_all(context, std::slice::from_ref(&stack), &cpu_weight(1.0));
    let sites = analyzer.graph().runtime_recursions();
    assert_eq!(sites.len(), 1, "只有 alpha 重复了一次：{sites:?}");
    assert_eq!(
        sites[0].kind,
        RecursionKind::Indirect,
        "A→B→C→A 中间隔了两个身份，不是相互递归"
    );
    assert_eq!(sites[0].depth, 3, "重复发生在第四个深度");
}
