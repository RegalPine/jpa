//! WP-P4-010 / 011 的**真实格式**验收（`JPA-09-002` §16.3 第 4/6 条）。
//!
//! 其余三个集成文件构造的是「规则正反例」——身份裁决要讨论的证据组合在真实样本里
//! 拿不到。本文件反过来：输入是真实 JDK 21 JFR `jdk.ExecutionSample` 的栈链
//! （`poc/reports/data/POC-05-real-chains.txt`，POC-05 原始件，根帧在前）。
//! 期望值 `total=10371` / `distinct=3` 由 **JDK 官方 `jfr` 工具**独立给出并复核过
//! （转写件 `docs/reports/acceptance/WP-P4-010/evidence/jfr-tool-crosscheck.txt`：
//! `jfr summary` 报 10371 条 `jdk.ExecutionSample`，`jfr print` 聚合出 10369/1/1）——
//! 因此它不是「拿被测代码的返回值当期望值」。
//!
//! 结论本身就是验收点：真实导出物只有 `类.方法` 文本，没有 JVM 描述符、没有
//! ClassLoader 标识、没有类定义版本，因此身份裁决必须**全部拒绝**并把拒绝计入
//! 质量摘要——任何一帧在这里被「放行」都说明 §7.2 的冒充禁令漏了。
//!
//! 计划 §Stage 0 的纪律「PoC 与产品代码共享数据、不共享代码」：本文件只读 PoC 的
//! 取证**数据**，不 path 依赖任何 PoC crate。

mod common;

use std::path::{Path, PathBuf};

use common::{context_for, cpu_weight, java_frame, jvm, stack_of};
use jpa_analysis_method::callgraph::CallAnalyzer;
use jpa_analysis_method::diff::{DiffKind, DiffRow, Differ, NodeState};
use jpa_analysis_method::identity::{
    internal_form, resolve, IdentityLedger, SymbolContext, UnresolvedReason,
};
use jpa_domain::ids::ProfileId;
use jpa_domain::profile::{
    ComparabilityVerdict, Frame, ProfileBaseline, ProfileMetric, ProfileType,
};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/analysis-method 的祖父目录是 workspace 根")
        .to_path_buf()
}

/// 一条真实栈链：出现次数 + 帧文本序列。
struct RealChain {
    count: u64,
    frames: Vec<String>,
}

/// 读 POC-05 取证件。行形态是 `<count>\t<f1>;<f2>;…`，注释行与统计行跳过。
///
/// 期望值 `total=` 由 `jfr` 工具独立给出，不来自被测代码——这是本文件能用作
/// 真实数据对账的前提（§16.3 第 4 条的反面）。
fn real_chains() -> (Vec<RealChain>, u64) {
    let path = root().join("poc/reports/data/POC-05-real-chains.txt");
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("真实栈链取证文件不可读：{}（{error}）", path.display()));
    let mut declared_total = 0u64;
    let mut chains = Vec::new();
    for line in raw.lines() {
        let line = line.trim_end();
        if let Some(rest) = line.strip_prefix("distinct=") {
            let total = rest
                .split("total=")
                .nth(1)
                .expect("`distinct=` 行同时带 total=")
                .trim();
            declared_total = total.parse().expect("`total=` 必须是数字");
            continue;
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split_whitespace();
        let (Some(count), Some(chain)) = (fields.next(), fields.next()) else {
            continue;
        };
        let Ok(count) = count.parse::<u64>() else {
            continue;
        };
        if !chain.contains(';') || fields.next().is_some() {
            continue;
        }
        chains.push(RealChain {
            count,
            frames: chain.split(';').map(str::to_string).collect(),
        });
    }
    assert!(
        chains.len() >= 3 && declared_total > 0,
        "取证文件应至少给出 3 条真实链与一个总样本数，实得 {} 条 / total={declared_total}",
        chains.len()
    );
    (chains, declared_total)
}

/// 帧文本 `java/lang/Thread.run` → `(类, 方法)`。
///
/// 这一步本身就是被审的对象：真实导出物里最后一个 `.` 之后是方法名，但**没有
/// 描述符**，所以拆出来的只能算「类名 + 方法名」——§7.2 明令不得据此定身份。
fn split_frame(text: &str) -> (&str, &str) {
    let (class, method) = text.rsplit_once('.').expect("真实帧文本含类名与方法名");
    (class, method)
}

/// 按真实导出物的信息量建帧：有类名方法名，**无描述符、无 ClassLoader 标识**。
fn real_frame(index: u32, text: &str) -> Frame {
    let (class, method) = split_frame(text);
    java_frame(index, class, method, None, "")
}

/// 真实帧文本一律拿不到身份，且拒绝被逐帧记账。
#[test]
fn real_exported_frame_text_never_yields_an_admissible_identity() {
    let (chains, _) = real_chains();
    let context = SymbolContext::new(jvm());
    let mut ledger = IdentityLedger::new();
    let mut frames = 0u64;
    for chain in &chains {
        for (index, text) in chain.frames.iter().enumerate() {
            let verdict = resolve(&real_frame(index as u32, text), &context);
            frames += 1;
            ledger.record(verdict, None);
        }
    }
    assert_eq!(ledger.frames(), frames, "每一帧都要进账，不许静默跳过");
    assert_eq!(
        ledger.resolved(),
        0,
        "真实导出物没有描述符，一帧都不该可采信"
    );
    assert_eq!(
        ledger.impersonation_refusals(),
        frames,
        "全部拒绝都必须记成「冒充企图」而不是「字段缺失」——报告要说的是前者"
    );
    assert_eq!(
        ledger.refusals(),
        vec![(UnresolvedReason::ClassNamePlusMethodNameOnly, frames)],
        "真实格式上的拒绝原因必须只有一种，混进 NoClassBinding 说明判定顺序被改动"
    );
    assert!(!ledger.is_complete());
    assert_eq!(ledger.coverage(), 0.0);
    let rows = ledger.quality_rows();
    assert_eq!(
        rows.len(),
        1,
        "身份缺口必须在质量摘要里可见，而不是只存在于返回值"
    );
    assert_eq!(rows[0].observed, frames);
    assert_eq!(
        rows[0].detail,
        UnresolvedReason::ClassNamePlusMethodNameOnly.label()
    );
}

/// 同一个裁决器在真实帧上仍然只认 `is_admissible()`：补齐声明证据后才放行，
/// 且证据档位如实记为「声明」而非「内容寻址」。
#[test]
fn the_same_real_frames_resolve_once_evidence_is_declared_and_bound() {
    let (chains, _) = real_chains();
    let mut bindings: Vec<(&str, u64)> = Vec::new();
    for chain in &chains {
        for (index, text) in chain.frames.iter().enumerate() {
            let (class, _) = split_frame(text);
            bindings.push((class, index as u64 + 1));
        }
    }
    let owned: Vec<(String, u64)> = bindings
        .iter()
        .map(|(class, version)| ((*class).to_string(), *version))
        .collect();
    let pairs: Vec<(&str, &str, u64)> = owned
        .iter()
        .map(|(class, version)| ("app", class.as_str(), *version))
        .collect();
    let context = context_for(&pairs);
    let mut ledger = IdentityLedger::new();
    let mut frames = 0u64;
    let mut resolved = 0u64;
    for chain in &chains {
        for (index, text) in chain.frames.iter().enumerate() {
            let (class, method) = split_frame(text);
            let frame = java_frame(index as u32, class, method, Some("()V"), "app");
            let verdict = resolve(&frame, &context);
            frames += 1;
            // 证据档位从 context 里查回来，而不是测试自己造一份——否则记进账本的
            // 是测试的意图而不是裁决实际依据的证据。
            let evidence = context
                .binding_for(
                    frame.java_identity.as_ref().expect("Java 帧带身份字段"),
                    &internal_form(class),
                )
                .map(|binding| &binding.evidence);
            resolved += u64::from(ledger.record(verdict, evidence).is_some());
        }
    }
    assert_eq!(frames, resolved, "证据齐备后真实帧应全部可采信");
    assert_eq!(ledger.resolved(), resolved);
    assert_eq!(ledger.unresolved_count(), 0);
    assert!(ledger.is_complete());
    assert_eq!(
        ledger.declared_only(),
        resolved,
        "绑定来自 bind_class（声明的类版本），必须逐帧计入 declared_only"
    );
    assert_eq!(
        ledger.content_addressed(),
        0,
        "本轮没有 CodeArtifact 摘要证据，一律不得记为内容寻址（JPA-02-007 §9）"
    );
}

/// 真实链建出的树与图既不造权重也不丢权重，且调用次数仍为未知。
#[test]
fn real_chains_build_a_tree_whose_weight_matches_the_independent_jfr_total() {
    let (chains, declared_total) = real_chains();
    let owned: Vec<String> = chains
        .iter()
        .flat_map(|chain| {
            chain
                .frames
                .iter()
                .map(|text| split_frame(text).0.to_string())
        })
        .collect();
    let pairs: Vec<(&str, &str, u64)> = owned
        .iter()
        .enumerate()
        .map(|(index, class)| ("app", class.as_str(), index as u64 + 1))
        .collect();
    let mut analyzer = CallAnalyzer::new(context_for(&pairs));
    let weight_total = chains.iter().map(|chain| chain.count).sum::<u64>();
    for chain in &chains {
        let frames: Vec<Frame> = chain
            .frames
            .iter()
            .enumerate()
            .map(|(index, text)| {
                let (class, method) = split_frame(text);
                java_frame(index as u32, class, method, Some("()V"), "app")
            })
            .collect();
        analyzer.absorb_stack(&stack_of(frames), Some(&cpu_weight(chain.count as f64)));
    }
    // 树根 Total 之和 = `jfr` 工具独立报出的样本权重总额。
    let roots: f64 = analyzer
        .tree()
        .roots
        .iter()
        .filter_map(|id| analyzer.tree().node(*id))
        .filter_map(|node| node.metrics.total_weight.value())
        .sum();
    assert!(
        (roots - declared_total as f64).abs() < 1e-9,
        "树根 Total 之和 {roots} 必须等于 jfr 工具独立报出的 {declared_total}"
    );
    assert_eq!(
        weight_total, declared_total,
        "本文件解析的权重和要与取证行一致"
    );
    let graph = analyzer.graph();
    assert!(
        graph
            .keys()
            .iter()
            .filter_map(|key| graph.node(key))
            .any(|node| node.self_weight.value().is_none()),
        "从不作为叶子的方法，其 Self 必须是 None 而不是 0.0（§8.5 不得用零代替未知）"
    );
    assert!(
        graph.keys().iter().all(|key| graph
            .node(key)
            .is_some_and(|node| node.invocations.is_none())),
        "真实 Profile 不含调用计数证据，invocations 必须全为 None（§18.3-4）"
    );
    assert!(
        graph
            .keys()
            .iter()
            .all(|key| key.is_method_key() && key.label().ends_with("()V")),
        "能进图的节点必须是可采信身份，标签带描述符"
    );
    // 确定性：同输入两遍建树的键序列逐元素相同。
    let first: Vec<String> = graph.keys().iter().map(|key| key.label()).collect();
    let mut again = CallAnalyzer::new(context_for(&pairs));
    for chain in &chains {
        let frames: Vec<Frame> = chain
            .frames
            .iter()
            .enumerate()
            .map(|(index, text)| {
                let (class, method) = split_frame(text);
                java_frame(index as u32, class, method, Some("()V"), "app")
            })
            .collect();
        again.absorb_stack(&stack_of(frames), Some(&cpu_weight(chain.count as f64)));
    }
    let second: Vec<String> = again.graph().keys().iter().map(|key| key.label()).collect();
    assert_eq!(first, second, "真实输入上的节点序必须跨轮稳定");
}

/// 从**全部**真实链建一份身份上下文：两侧共用它。`SymbolContext::new(jvm())` 里的
/// `JvmInstanceId::new()` 是 UUIDv7，而 `jvm_instance_id` 与 `definition_version` 都是
/// `ClassIdentity` 的分量——各建一份会让两侧同一个类归到不同身份上，身份键不相交。
/// 那正是 §4.4「不同版本不得无证据合并」要拦的事，在这里反过来会变成差分自己
/// 报出的假「全部消失」。
fn shared_context(chains: &[&RealChain]) -> SymbolContext {
    // 类名去重 + 按稳定下标给版本，使同一类在两侧拿到同一个 (JVM, 版本) 绑定。
    let mut owned: Vec<String> = Vec::new();
    for chain in chains {
        for text in &chain.frames {
            let class = split_frame(text).0.to_string();
            if !owned.contains(&class) {
                owned.push(class);
            }
        }
    }
    let pairs: Vec<(&str, &str, u64)> = owned
        .iter()
        .enumerate()
        .map(|(index, class)| ("app", class.as_str(), index as u64 + 1))
        .collect();
    context_for(&pairs)
}

/// 用真实链建一张聚合调用图（差分两侧复用同一套构造，不各写一份）。
fn graph_of(
    context: &SymbolContext,
    chains: &[&RealChain],
) -> jpa_analysis_method::callgraph::CallGraph {
    analyzer_of(context, chains).graph().clone()
}

/// 把真实链灌进分析器。帧文本按真实导出物的形式拆类名 / 方法名。
fn analyzer_of(context: &SymbolContext, chains: &[&RealChain]) -> CallAnalyzer {
    let mut analyzer = CallAnalyzer::new(context.clone());
    for chain in chains {
        let frames: Vec<Frame> = chain
            .frames
            .iter()
            .enumerate()
            .map(|(index, text)| {
                let (class, method) = split_frame(text);
                java_frame(index as u32, class, method, Some("()V"), "app")
            })
            .collect();
        analyzer.absorb_stack(&stack_of(frames), Some(&cpu_weight(chain.count as f64)));
    }
    analyzer
}

/// 真实链之间的差：消失能报出来、Δ 能对回样本账，而调用次数口径**一个数字都不出**。
#[test]
fn a_real_chain_difference_reports_a_removal_without_inventing_numbers() {
    let (chains, _) = real_chains();
    // 基线 = 全部真实链；候选 = 丢掉唯一含 `hotMid` 的那条（按下标切，
    // 不给 `RealChain` 造 `PartialEq`——两条相等链应该是两个样本而不是一个）。
    let dropped: Vec<usize> = (0..chains.len())
        .filter(|index| {
            chains[*index]
                .frames
                .iter()
                .any(|text| text.ends_with("hotMid"))
        })
        .collect();
    let kept: Vec<usize> = (0..chains.len())
        .filter(|index| !dropped.contains(index))
        .collect();
    assert!(
        !dropped.is_empty() && kept.len() < chains.len(),
        "真实链里必须至少有一条只在基线侧出现，否则本用例什么也没验"
    );
    let referenced: Vec<&RealChain> = chains.iter().collect();
    let candidate: Vec<&RealChain> = kept.iter().map(|index| &chains[*index]).collect();
    let dropped_samples: u64 = dropped.iter().map(|index| chains[*index].count).sum();
    // 被丢链上的不同身份（真实链无递归，但按集合算才能不依赖样本里是否出现重名）。
    let frames_of = |indexes: &[usize]| -> std::collections::HashSet<String> {
        indexes
            .iter()
            .flat_map(|index| chains[*index].frames.iter().cloned())
            .collect()
    };
    let moved = frames_of(&dropped);
    let survivors = frames_of(&kept);

    let base = ProfileBaseline::new(ProfileId::new(), ProfileType::CpuSampling);
    let mut other = ProfileBaseline::new(ProfileId::new(), ProfileType::CpuSampling);
    other.workload_description = base.workload_description.clone();
    let context = shared_context(&referenced);
    let baseline_graph = graph_of(&context, &referenced);
    let candidate_graph = graph_of(&context, &candidate);

    // 口径有值的差：消失的那个身份必须报 Removed，Δ 等于它的真实样本数取负。
    let diff = Differ::compare(
        DiffKind::Baseline,
        &base,
        &other,
        ProfileMetric::SampleCount,
    )
    .diff_graphs(&baseline_graph, &candidate_graph);
    assert_eq!(diff.verdict(), ComparabilityVerdict::Comparable);
    let rows = diff.rows();
    assert!(!rows.is_empty(), "同一口径的真实图之间应有逐身份明细");
    let removed: Vec<&DiffRow> = rows
        .iter()
        .filter(|row| row.state == NodeState::Removed)
        .collect();
    assert_eq!(
        removed.len(),
        moved.len() - survivors.intersection(&moved).count(),
        "消失的身份数必须等于「只在被丢链上出现过」的身份数"
    );
    for row in &removed {
        assert_eq!(row.candidate, None, "消失侧的取值必须是未知而不是 0");
        let baseline = row.baseline.expect("消失行的基线侧必有值");
        assert!(baseline > 0.0);
        assert_eq!(
            row.value
                .as_ref()
                .map(jpa_domain::profile::DifferenceValue::delta),
            Some(-baseline),
            "消失的 Δ 必须等于「取负的真实样本数」，而非补零后的假差"
        );
    }
    // 丢样本只会让值变小，且变小的行数恰等于被丢链上的不同身份数。
    assert!(
        rows.iter()
            .all(|row| row.value.as_ref().is_none_or(|value| value.delta() <= 0.0)),
        "从基线去掉真实链不可能让某个身份的样本数变大"
    );
    let moved_rows = rows
        .iter()
        .filter(|row| row.value.as_ref().is_some_and(|value| value.delta() < 0.0))
        .count();
    assert_eq!(
        moved_rows,
        moved.len(),
        "被丢链上的每个不同身份都应反映该链的样本数（实得 {moved_rows} / 期望 {}）",
        moved.len()
    );
    for row in rows
        .iter()
        .filter(|row| row.state == NodeState::PresentOnBoth)
    {
        if let Some(value) = row.value.as_ref() {
            assert!(
                value.delta().abs() <= dropped_samples as f64,
                "逐身份 Δ 不得超过被丢样本总数 {dropped_samples}"
            );
        }
    }

    // 调用次数口径：真实 Profile 没有计数证据 ⇒ 一行都不该产出，而不是补 0。
    let counts = Differ::compare(
        DiffKind::Baseline,
        &base,
        &other,
        ProfileMetric::InvocationCount,
    )
    .diff_graphs(&baseline_graph, &candidate_graph);
    assert!(
        counts.rows().is_empty(),
        "无计数证据时差分不得凭空造出行（§18.3-4 + §8.5）"
    );
    assert_eq!(counts.metric(), ProfileMetric::InvocationCount);
}
