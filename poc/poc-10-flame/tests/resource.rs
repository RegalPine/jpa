//! 集成层：资源上界（默认 `#[ignore]`，由性能轮显式调起：
//! `cargo test --release --offline -p poc-10-flame -- --ignored --nocapture`）。
//!
//! 要证的是三件事，它们决定 P4 的内存模型是不是可交付的：
//! 1. **聚合输出规模**只随键基数增长，不随样本数增长（同键重复样本应当 O(1)）；
//! 2. 本 PoC 是**非流式**的，RSS 确实随样本数线性涨——这条不是缺陷演示，
//!    而是给 Stage 3 `analysis-cpu` 立「必须边收 batch 边 absorb、不留全量样本」的
//!    硬约束留证据；
//! 3. 火焰图出图节点数受像素预算约束，与总节点数解耦（渲染可行性）。

use poc_05_profile::collapsed::{parse, CollapsedOptions};
use poc_05_profile::model::ProfileType;
use poc_10_flame::aggregate::Aggregation;
use poc_10_flame::flame::{layout, LayoutOptions};
use poc_10_flame::normalize::NormOptions;
use poc_10_flame::render::{decoupling_verdict, degradation_plan, synthetic_tree, ScaleSample};

fn rss() -> u64 {
    poc_10_flame::rss_bytes()
}

/// `keys` 个不同帧名（`main` + `m{k}` + `leaf{k}`），整份文本原样重复 `replays` 轮。
/// 重复必须逐字节相同，否则键集会跟着轮数涨，第 1 条就测不出来了。
fn text(keys: usize, replays: usize) -> String {
    let mut one = String::new();
    for k in 0..keys {
        one.push_str(&format!("main;m{k};leaf{k} 1\n"));
    }
    one.repeat(replays)
}

/// 键基数 10× ⇒ 帧数 10×；样本数 100× 而键数不变 ⇒ 帧数一字不动。
#[test]
#[ignore = "资源取证：`cargo test --release --offline -p poc-10-flame -- --ignored --nocapture`"]
fn aggregation_output_is_bounded_by_key_cardinality() {
    let mut rows: Vec<(usize, usize, usize, usize, u64)> = Vec::new();
    for (keys, replays) in [(100usize, 1usize), (100, 100), (1000, 1), (1000, 100)] {
        let t = text(keys, replays);
        let samples = parse(&t, "perf", &CollapsedOptions::default()).samples;
        let a = Aggregation::new(
            "perf",
            &samples,
            ProfileType::CpuSampling,
            NormOptions::default(),
            None,
        );
        rows.push((
            keys,
            samples.len(),
            a.frames.len(),
            a.root.count_nodes(),
            rss(),
        ));
        println!(
            "keys={keys} samples={} frames={} pathnodes={} rss={} MB",
            samples.len(),
            a.frames.len(),
            a.root.count_nodes(),
            rows.last().unwrap().4 / 1_048_576
        );
        // 帧数必须恰等于键数（main + m{k} + leaf{k} 去重后 = 2*keys+1）
        assert_eq!(
            a.frames.len(),
            2 * keys + 1,
            "帧键集合必须只由键基数决定（keys={keys}）"
        );
    }
    // 同键基数、样本数 ×100：结构一字不动
    assert_eq!(rows[0].2, rows[1].2, "样本数 ×100 不得改变帧键数");
    assert_eq!(rows[0].3, rows[1].3, "样本数 ×100 不得改变路径树节点数");
    assert_eq!(
        rows[2].2, rows[3].2,
        "样本数 ×100 不得改变帧键数（1000 键）"
    );
    // 键基数 ×10：帧数也×10（减掉共用的 `main` 根）
    assert_eq!(
        rows[2].2 - 1,
        (rows[0].2 - 1) * 10,
        "帧数应随键基数线性：{} → {}",
        rows[0].2,
        rows[2].2
    );

    // 第 2 件事：本 PoC 非流式，RSS 确实随样本数涨——登记为 Stage 3 的硬约束证据
    let (_, _, _, _, r_base) = rows[0];
    let (_, _, _, _, r_x100) = rows[1];
    if r_base > 0 && r_x100 > 0 {
        println!(
            "RSS 随样本数增长：{} MB → {} MB（键数不变，样本 ×100）⇒ 正式实现必须流式 absorb",
            r_base / 1_048_576,
            r_x100 / 1_048_576
        );
        assert!(
            r_x100 > r_base,
            "若哪天 RSS 不再随样本数涨，说明已流式化，本断言与结论需同步改写"
        );
    }
}

/// 渲染可行性主判据：1k → 100k 节点，出图数有界、稳态帧时增长 < 2×。
#[test]
#[ignore = "渲染取证：`cargo test --release --offline -p poc-10-flame -- --ignored --nocapture`"]
fn frame_time_decouples_from_total_node_count() {
    let small: ScaleSample = poc_10_flame::render::bench_scale(1_000, 30);
    let big: ScaleSample = poc_10_flame::render::bench_scale(100_000, 30);
    let (ok, evidence) = decoupling_verdict(&small, &big);
    println!("解耦判据：{evidence}");
    println!("小轮 {small:?}");
    println!("大轮 {big:?}");
    assert!(ok, "帧时与节点数未解耦：{evidence}");
    assert!(
        big.nodes_emitted * 20 < big.nodes_total,
        "出图占比须 <5%：{big:?}"
    );
    let plan = degradation_plan(&[small, big]);
    println!("降级结论：{plan}");
    assert!(!plan.is_empty());
}

/// 真实规模上限探查：1M 节点必须能在像素预算内出图（建树在后台线程）。
/// 顺带把「每节点常驻成本」量出来——这是 WP-P4-007 节点表示要不要紧凑化的依据。
#[test]
#[ignore = "1M 节点压测：`cargo test --release --offline -p poc-10-flame -- --ignored --nocapture`"]
fn million_node_tree_fits_the_pixel_budget() {
    let base = rss();
    let root = synthetic_tree(1_000_000, 60);
    let t = std::time::Instant::now();
    let l = layout(&root, "samples", &LayoutOptions::default());
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    let budget = (poc_10_flame::SCREEN.0 / poc_10_flame::MIN_NODE_PX) as usize * l.depth_max;
    let after = rss();
    println!(
        "1M 节点：布局 {ms:.1} ms，出图 {}（预算 {budget}），折叠 {}",
        l.nodes_emitted, l.nodes_folded
    );
    if base > 0 && after > base {
        println!(
            "常驻增量 {} MB ⇒ ≈ {} B/节点",
            (after - base) / 1_048_576,
            (after - base) / 1_000_000
        );
    }
    assert!(l.accounts_balanced(), "布局账本必须守恒：{l}");
    assert!(
        l.nodes_emitted <= budget,
        "出图节点数须受像素预算约束：{} > {budget}",
        l.nodes_emitted
    );
    assert!(
        ms < poc_10_flame::render::BUILD_TIMEOUT.as_secs_f64() * 1000.0,
        "1M 节点布局耗时 {ms:.0} ms 超出预算"
    );
}
