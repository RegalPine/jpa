//! 集成层：已知构造数据的 Self/Total **逐数字**对账（§13.5 通过条件）。
//!
//! 期望值一律来自 Stage 0.1 人工构造的 `tests/golden/profile/*.yaml`，
//! 本文件不许自带任何"看起来对"的常数——裁判只有一个。
//!
//! 跑法：`cargo test --offline -p poc-10-flame --test golden`

use std::collections::BTreeMap;

use poc_05_profile::collapsed::CollapsedOptions;
use poc_05_profile::model::{ProfileType, WeightSemantics, WeightUnit};
use poc_10_flame::aggregate::Aggregation;
use poc_10_flame::golden;
use poc_10_flame::report::{self, reconcile, reconcile_verdicts};

fn root() -> std::path::PathBuf {
    poc_10_flame::repo_root()
}

fn load(
    id: &'static str,
    sub: &'static str,
    file: &'static str,
    opts: CollapsedOptions,
) -> report::Source {
    let f = report::find(&root().join("tests/fixtures/profile").join(sub), file)
        .expect("夹具必须存在（Stage 0.1 产物）");
    let g = root()
        .join("tests/golden/profile")
        .join(format!("{id}.yaml"));
    report::load_source(id, &f, &g, opts).expect("夹具 + 期望表必须能加载")
}

fn cpu() -> report::Source {
    load(
        "GD-P12",
        "GD-P12-jdk21-macos-aarch64-cpu",
        "cpu.collapsed",
        CollapsedOptions::default(),
    )
}

fn wall() -> report::Source {
    load(
        "GD-P13",
        "GD-P13-jdk21-macos-aarch64-wall",
        "wallclock.collapsed",
        CollapsedOptions {
            profile_type: ProfileType::WallClockSampling,
            unit: WeightUnit::Millisecond,
            semantics: WeightSemantics::WallTimeEstimate,
            ..Default::default()
        },
    )
}

/// 期望表能解析，且必需字段齐备——否则下面的对账是在空表上自娱自乐。
#[test]
fn golden_tables_parse_with_every_required_field() {
    for id in ["GD-P12", "GD-P13"] {
        let text = poc_05_profile::read(
            &root()
                .join("tests/golden/profile")
                .join(format!("{id}.yaml")),
        )
        .expect("期望表可读");
        let g = golden::parse(&text).unwrap_or_else(|| panic!("{id} 必需字段缺失"));
        assert_eq!(g.id, id);
        assert!(!g.profile_type.is_empty(), "{id} 未声明 profile_type");
        assert!(!g.unit.is_empty(), "{id} 未声明 unit");
        assert!(g.total_weight > 0.0, "{id} total_weight 必须为正");
        assert!(g.stack_count > 0, "{id} stack_count 必须为正");
        assert!(!g.frames.is_empty(), "{id} 帧表不能为空");
        // 期望表自身必须自洽：Σ Self == total_weight，否则对账没有意义
        let sum_self: f64 = g.frames.iter().map(|f| f.self_w).sum();
        assert!(
            (sum_self - g.total_weight).abs() < 1e-9,
            "{id} 期望表 ΣSelf={sum_self} != total_weight={}",
            g.total_weight
        );
    }
}

/// §13.5 主断言：两份夹具的**每一帧** Self/Total 全命中期望表，一条不许差。
#[test]
fn every_frame_matches_the_expected_table() {
    for s in [cpu(), wall()] {
        let r = reconcile(&s.golden, &s.agg);
        assert_eq!(
            r.expected_frames, r.observed_frames,
            "{}：期望 {} 帧，实测 {} 帧\n差异：{:#?}",
            s.id, r.expected_frames, r.observed_frames, r.mismatches
        );
        assert!(
            r.mismatches.is_empty(),
            "{}：逐帧对账失败 {}\n{:#?}",
            s.id,
            r.mismatches.len(),
            r.mismatches
        );
        assert!(r.ok(), "{}：golden 对账总体判定为不过", s.id);
    }
}

/// 恒等式必须**双口径**同时成立：按名聚合与按路径建树各算一遍都能闭合。
/// 只在一套口径上凑对数字，换一棵树就会崩——这正是本条存在的理由。
#[test]
fn both_aggregation_conventions_close_the_same_identity() {
    for s in [cpu(), wall()] {
        let r = reconcile(&s.golden, &s.agg);
        for (name, detail, ok) in &r.identities {
            assert!(ok, "{id}：恒等式 {name} 不成立（{detail}）", id = s.id);
        }
        assert!(
            r.identities.len() >= 4,
            "{}：恒等式清单不足 4 条（实际 {}）",
            s.id,
            r.identities.len()
        );
        // Σ Self（按名） == Σ Self（路径树） == total_weight
        let by_name = s.agg.self_sum();
        let by_tree = s.agg.tree_self_sum();
        assert!(
            (by_name - s.agg.total_weight).abs() < 1e-9,
            "{}：ΣSelf(按名)={by_name} != total={}",
            s.id,
            s.agg.total_weight
        );
        assert!(
            (by_tree - s.agg.total_weight).abs() < 1e-9,
            "{}：ΣSelf(路径树)={by_tree} != total={}",
            s.id,
            s.agg.total_weight
        );
    }
}

/// 路径树的节点级不变量：`Total(node) == Self(node) + Σ Total(child)`，逐节点验。
#[test]
fn path_tree_invariant_holds_node_by_node() {
    for s in [cpu(), wall()] {
        let mut bad = Vec::new();
        s.agg.root.check_invariant(&mut bad);
        assert!(
            bad.is_empty(),
            "{}：{} 个节点不满足 Total==Self+Σchild\n{}",
            s.id,
            bad.len(),
            bad.join("\n")
        );
    }
}

/// 深栈场景（GD-P12 的 50 层链）必须把**每个中间帧**都算出来，
/// 而不是只报叶子——否则火焰图展开到第 20 层时是空的。
#[test]
fn deep_chain_expands_every_intermediate_total() {
    let s = cpu();
    let g = s
        .golden
        .deep_chain
        .as_ref()
        .expect("GD-P12 必须声明 deep_chain");
    for f in s.golden.all_frames() {
        if !f.name.starts_with("deep.d") {
            continue;
        }
        let m = s
            .agg
            .frames
            .get(&f.name)
            .unwrap_or_else(|| panic!("深栈中间帧 {} 未进聚合", f.name));
        assert_eq!(m.total_w, g.total_each, "{} Total 应为链总量", f.name);
        assert!(
            (m.total_w - f.total_w).abs() < 1e-9,
            "{} 与期望表不一致：{} vs {}",
            f.name,
            m.total_w,
            f.total_w
        );
    }
    assert_eq!(s.agg.depth_max, g.depth, "深度上限必须与期望表一致");
    assert!(
        s.agg.root.count_nodes() > usize::try_from(g.depth).unwrap(),
        "路径树节点数应随深度累积，不能只有叶子"
    );
}

/// 折叠递归与不折叠必须产出**两种都成立**的树——递归 vs 数据环路可区分。
/// 期望表是在默认（折叠）口径下登记的，所以不折叠口径只断言权重守恒。
#[test]
fn recursion_fold_and_unfold_both_conserve_weight() {
    let s = cpu();
    let text = poc_05_profile::read(
        &report::find(
            &root()
                .join("tests/fixtures/profile")
                .join("GD-P12-jdk21-macos-aarch64-cpu"),
            "cpu.collapsed",
        )
        .expect("夹具存在"),
    )
    .expect("夹具可读");
    let outcome =
        poc_05_profile::collapsed::parse(&text, "cpu.collapsed", &CollapsedOptions::default());
    let folded = Aggregation::new(
        "folded",
        &outcome.samples,
        ProfileType::CpuSampling,
        Default::default(),
        None,
    );
    let open = Aggregation::new(
        "unfold",
        &outcome.samples,
        ProfileType::CpuSampling,
        poc_10_flame::normalize::NormOptions {
            fold_recursion: false,
            ..Default::default()
        },
        None,
    );
    assert_eq!(
        folded.total_weight, open.total_weight,
        "折叠只改形状，不改权重"
    );
    assert_eq!(folded.total_weight, s.agg.total_weight);
    assert_eq!(
        folded.frames.get("fib").map(|m| m.total_w),
        open.frames.get("fib").map(|m| m.total_w),
        "按名口径对递归不敏感（每栈只计一次），两种形状必须给同一个 Total"
    );
    assert!(open.depth_max >= folded.depth_max, "不折叠后深度不应变浅");
    let mut bad = Vec::new();
    open.root.check_invariant(&mut bad);
    assert!(bad.is_empty(), "不折叠的树也必须闭合：{bad:?}");
}

/// 期望表的四态判定必须一致，且判不过时**拿不到数字**（§13.3 Differential 前置）。
#[test]
fn differential_verdicts_match_the_table_and_refuse_numbers() {
    let c = cpu();
    let w = wall();
    let sides: BTreeMap<String, (poc_10_flame::diff::ProfileContext, &Aggregation)> =
        BTreeMap::from([
            ("GD-P12".to_string(), (c.ctx.clone(), &c.agg)),
            ("GD-P13".to_string(), (w.ctx.clone(), &w.agg)),
        ]);
    // 四态期望登记在 GD-P13 表里（基线=wall，目标=cpu / 自身）
    let rows = reconcile_verdicts(&w.golden, &sides);
    assert!(
        !rows.is_empty(),
        "GD-P13 期望表必须登记 differential_verdicts"
    );
    for (pair, got, ok, detail) in &rows {
        assert!(ok, "{pair}：判定不符，实测 {got}；{detail}");
    }
}

/// 不同 unit 的两份数据不得被同一份聚合吞掉（约束第 3 条的正面对偶）。
#[test]
fn cpu_and_wall_never_share_one_aggregate() {
    let c = cpu();
    let w = wall();
    let merged = Aggregation::merge(&c.agg, &w.agg);
    let errs = merged.expect_err("CPU 与 wall-clock 必须拒绝相加");
    let joined = errs.join("|");
    assert!(
        joined.contains("profile_type"),
        "拒绝理由必须点名 profile_type，实际：{joined}"
    );
    assert!(
        joined.contains("单位") || joined.contains("unit"),
        "拒绝理由必须点名权重单位，实际：{joined}"
    );
}
