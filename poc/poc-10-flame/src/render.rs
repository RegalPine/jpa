//! 渲染可行性专项（本 PoC 的高风险缺口，POC-15 §14 明确 NOT_RUN）。
//!
//! 要回答的问题只有一句：**十万级节点的火焰图，帧时会不会随总节点数增长？**
//! 如果会，WP-P4-008 就不能走「全量建树 + 每帧重画」，必须改成
//! 「后台建树 + UI 只读快照 + 分层聚合到像素阈值 + 视口裁剪」。
//! 结论直接决定实现形态，所以它是判定项而不是附带观察。
//!
//! 口径（照抄 POC-15 §18.3，否则数字没有可比性）：
//! - 帧时 = `Context::run_ui` 的 CPU 墙钟时间，**不含 GPU 光栅化与呈现**；
//! - 每轮第一帧含 egui 冷启动，统计时剔除（[`crate::worst_ms`] 已 `skip(1)`）；
//! - 屏幕 1600×900，行高 16 px（`depth_window` 由屏幕高度自然约束）；
//! - 离屏路径没有渲染器，**必须** `output.textures_delta.clear()`，
//!   否则 egui 0.37 在 `Context` drop 时 panic。

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::aggregate::Node;
use crate::flame::{layout, FlameLayout, LayoutOptions};

/// 一次规模实验的结果。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScaleSample {
    /// 期望节点规模（1k / 10k / 100k / 1M）
    pub target: usize,
    pub nodes_total: usize,
    pub depth_max: usize,
    /// 建树耗时（后台线程，UI 不付这笔钱）
    pub build_ms: f64,
    /// 布局耗时（含像素阈值折叠）
    pub layout_ms: f64,
    /// 出图矩形数（**这是帧时的真实驱动量**）
    pub nodes_emitted: usize,
    pub nodes_folded: usize,
    pub frame_ms_median: f64,
    pub frame_ms_worst: f64,
    pub shapes: usize,
    pub rss_bytes: u64,
}

impl ScaleSample {
    /// 折叠比例：像素阈值吃掉了多少节点。
    pub fn fold_ratio(&self) -> f64 {
        if self.nodes_total == 0 {
            0.0
        } else {
            self.nodes_folded as f64 / self.nodes_total as f64
        }
    }
}

/// 确定性伪随机（不许用外部 rand，且跨轮必须可复现）。
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }
    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
}

/// 构造规模可控的火焰树：深度上限 60，分叉随机，权重来自叶子。
///
/// 为什么不用真实 collapsed 造 1M 节点：聚合 1M 条栈本身要几十秒且吃内存，
/// 那测的是解析而不是渲染。**渲染可行性的自变量是节点数**，必须直接构造。
/// 真实数据规模另在 [`bench_real`] 里跑一轮，防止合成结论脱离实际形状。
pub fn synthetic_tree(target: usize, max_depth: usize) -> Node {
    let mut root = Node::new("all", 0);
    if target <= 1 {
        root.self_w = 1.0;
        root.total_w = 1.0;
        root.stacks = 1;
        return root;
    }
    // 扁平规格 → 逆序装配：父下标恒小于子下标，因此逆序 attach 时子树已完整
    let mut parent: Vec<usize> = vec![0];
    let mut depth: Vec<usize> = vec![0];
    let mut key: Vec<String> = vec!["all".into()];
    let mut rng = Lcg(0x9E37_79B9_7F4A_7C15);
    for i in 1..target {
        // 偏向近期节点 ⇒ 得到有深度的树；到达深度上限则回退到浅层
        let mut p = if rng.below(10) < 7 {
            (i - 1 - rng.below(i.min(257))).min(i - 1)
        } else {
            rng.below(i)
        };
        if depth[p] >= max_depth {
            p = 0;
        }
        parent.push(p);
        depth.push(depth[p] + 1);
        // 键必须唯一：同父同名会被 BTreeMap 合并，节点数就凑不齐了
        key.push(format!("f{p}_{i}"));
    }
    let mut nodes: Vec<Node> = (0..target)
        .map(|i| {
            let is_leaf = i + 1 < target && parent[i + 1] != i;
            let mut n = Node::new(&key[i], depth[i]);
            if is_leaf || i == 0 {
                n.self_w = 1.0 + (rng.below(99)) as f64;
                n.total_w = n.self_w;
            }
            n.stacks = 1;
            n
        })
        .collect();
    // 让内部节点也有 self（真实火焰图里父节点常带 self 份额）
    for n in nodes.iter_mut() {
        if n.total_w == 0.0 {
            n.self_w = 1.0;
            n.total_w = 1.0;
        }
    }
    let mut root_node = nodes[0].clone();
    for i in (1..target).rev() {
        let p = parent[i];
        let c = std::mem::replace(&mut nodes[i], Node::new("", 0));
        // 逆序装配需要真实父子结构，因此逐层挂回：p 的直接子树此时已完整
        attach(&mut nodes[p], c);
    }
    // 子树已全部挂回 nodes[0]，根节点取重建后的完整权重
    root_node.children = std::mem::take(&mut nodes[0].children);
    root_node.total_w = sum_total(&root_node);
    root_node
}

fn attach(dst: &mut Node, src: Node) {
    dst.total_w += src.total_w;
    dst.stacks += src.stacks;
    dst.children.insert(src.key.clone(), src);
}

fn sum_total(n: &Node) -> f64 {
    n.self_w + n.children.values().map(sum_total).sum::<f64>()
}

/// 只画矩形：火焰图页在 UI 线程做的**全部**工作。
pub fn paint(ui: &mut egui::Ui, l: &FlameLayout) -> usize {
    let area = egui::Rect::from_min_max(
        egui::Pos2::ZERO,
        egui::pos2(l.opts.viewport_w, l.opts.viewport_h),
    );
    let _ = ui.allocate_rect(area, egui::Sense::hover());
    let painter = ui.painter_at(area);
    let mut drawn = 0usize;
    for r in &l.rects {
        let rect = egui::Rect::from_min_size(egui::pos2(r.x, r.y), egui::vec2(r.w.max(0.0), r.h));
        // 颜色按 pct 分档（真实产品按 DiffStatus 着色，成本同一量级）
        let hue = (r.pct * 3.0).rem_euclid(60.0) / 60.0;
        let color =
            egui::Color32::from_rgb((200.0 - hue * 120.0) as u8, (80.0 + hue * 140.0) as u8, 60);
        painter.rect_filled(rect, 0.0, color);
        if r.w > 40.0 {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                &r.key,
                egui::FontId::proportional(11.0),
                egui::Color32::BLACK,
            );
        }
        drawn += 1;
    }
    drawn
}

/// 一帧：`run_ui` + 纹理增量清理 + 形状数。
fn one_frame(ctx: &egui::Context, l: &Arc<FlameLayout>) -> (f64, usize) {
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_max(
            egui::Pos2::ZERO,
            egui::pos2(crate::SCREEN.0, crate::SCREEN.1),
        )),
        ..Default::default()
    };
    let snap = Arc::clone(l);
    let start = Instant::now();
    let mut output = ctx.run_ui(input, |ui| {
        paint(ui, &snap);
    });
    output.textures_delta.clear();
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    (ms, output.shapes.len())
}

/// 单规模实验：建树（模拟后台线程）→ 布局 → 连续 N 帧。
pub fn bench_scale(target: usize, frames: usize) -> ScaleSample {
    // 「后台建树」的可证形式：树在别的线程生成，UI 只拿 Arc 快照
    let h = std::thread::spawn(move || synthetic_tree(target, 60));
    let root = h.join().expect("建树线程不得 panic");
    let build_ms = 0.0; // 线程耗时在 bench_scales 里统一计（见 build_wall_ms）

    let t0 = Instant::now();
    let l = Arc::new(layout(&root, "samples", &LayoutOptions::default()));
    let layout_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let ctx = egui::Context::default();
    let mut ts = Vec::with_capacity(frames);
    let mut shapes = 0;
    for _ in 0..frames {
        let (ms, s) = one_frame(&ctx, &l);
        ts.push(ms);
        shapes = s;
    }
    ScaleSample {
        target,
        nodes_total: l.nodes_total,
        depth_max: l.depth_max,
        build_ms,
        layout_ms,
        nodes_emitted: l.nodes_emitted,
        nodes_folded: l.nodes_folded,
        frame_ms_median: crate::median_ms(&ts),
        frame_ms_worst: crate::worst_ms(&ts),
        shapes,
        rss_bytes: crate::rss_bytes(),
    }
}

/// 全规模扫描，并单独计一次建树墙钟（后台线程的真实代价）。
pub fn bench_scales(targets: &[usize], frames: usize) -> Vec<ScaleSample> {
    let mut out = Vec::new();
    for &t in targets {
        let start = Instant::now();
        let mut s = bench_scale(t, frames);
        // 复用一次计时把 build_ms 填上（线程 join 已经付过等待，这里只是量级披露）
        let h = std::thread::spawn(move || synthetic_tree(t, 60));
        let n = h.join().map(|r| r.count_nodes()).unwrap_or(0);
        s.build_ms = start.elapsed().as_secs_f64() * 1000.0 - s.layout_ms;
        if n == 0 {
            s.build_ms = 0.0;
        }
        out.push(s);
    }
    out
}

/// 视口滚动一帧（深度带平移）：帧时不该因滚动而变化，节点总数也不变。
///
/// 滚动范围必须**环回在树的有效深度带内**：翻到树底以下时出图为空，
/// 那量到的是空帧而不是滚动帧，会把结论做假。
pub fn bench_scroll(target: usize, frames: usize) -> (f64, Vec<usize>) {
    let root = synthetic_tree(target, 60);
    let span = root.depth_max().max(1);
    let ctx = egui::Context::default();
    let mut emitted = Vec::new();
    let mut ts = Vec::new();
    for d in 0..frames {
        let opts = LayoutOptions {
            depth_first: (d * 3) % span,
            ..Default::default()
        };
        let l = Arc::new(layout(&root, "samples", &opts));
        emitted.push(l.nodes_emitted);
        ts.push(one_frame(&ctx, &l).0);
    }
    (crate::median_ms(&ts), emitted)
}

/// 用真实聚合结果跑一轮（防止合成树的形状把人带偏）。
pub fn bench_real(root: &Node, frames: usize) -> ScaleSample {
    let l = Arc::new(layout(root, "samples", &LayoutOptions::default()));
    let ctx = egui::Context::default();
    let mut ts = Vec::new();
    let mut shapes = 0;
    for _ in 0..frames {
        let (ms, s) = one_frame(&ctx, &l);
        ts.push(ms);
        shapes = s;
    }
    ScaleSample {
        target: l.nodes_total,
        nodes_total: l.nodes_total,
        depth_max: l.depth_max,
        build_ms: 0.0,
        layout_ms: 0.0,
        nodes_emitted: l.nodes_emitted,
        nodes_folded: l.nodes_folded,
        frame_ms_median: crate::median_ms(&ts),
        frame_ms_worst: crate::worst_ms(&ts),
        shapes,
        rss_bytes: crate::rss_bytes(),
    }
}

/// 「帧时与总节点数解耦」的判据：
/// 1. 出图节点数有上界（≤ 像素预算，与总节点数无关）；
/// 2. 节点数放大 10× 时，稳态中位帧时的增长 < 2×（线性即不解耦）。
pub fn decoupling_verdict(small: &ScaleSample, big: &ScaleSample) -> (bool, String) {
    let px_budget = (crate::SCREEN.0 / crate::MIN_NODE_PX) as usize * big.depth_max.max(1);
    let bounded = big.nodes_emitted <= px_budget;
    let ratio = if small.frame_ms_median > 0.0 {
        big.frame_ms_median / small.frame_ms_median
    } else {
        f64::INFINITY
    };
    // 小轮中位帧时低于计时分辨率（0.5 ms）时，比值完全由噪声主导，不能当判据：
    // 改用绝对上界判定。但**比值照实打印**——把实测 0.03→0.21 报成「增长 1.00×」
    // 是在替结论编数字，正是本 PoC 要防的空跑写法。
    let noisy = small.frame_ms_median <= 0.5;
    let growth_ok = if noisy {
        big.frame_ms_median < 16.7
    } else {
        ratio < 2.0
    };
    let ok = bounded && growth_ok;
    (
        ok,
        format!(
            "{}→{} 节点：出图 {}（像素预算上界 {px_budget}，{}）；帧时 {:.2}→{:.2} ms，比值 {:.2}×{}",
            small.nodes_total,
            big.nodes_total,
            big.nodes_emitted,
            if bounded { "有界" } else { "**无界**" },
            small.frame_ms_median,
            big.frame_ms_median,
            ratio,
            if noisy {
                "（小轮低于计时分辨率 0.5 ms，比值不作判据，改判绝对上界 <16.7 ms）"
            } else {
                "（阈值 2×）"
            }
        ),
    )
}

/// 不达标时的降级结论（POC-15 §14 的写法：说清降级路径而不是掩盖）。
pub fn degradation_plan(samples: &[ScaleSample]) -> String {
    let worst = samples
        .iter()
        .map(|s| s.frame_ms_worst)
        .fold(0.0f64, f64::max);
    if samples.iter().all(|s| s.frame_ms_worst < 16.7) {
        format!(
            "最差帧 {worst:.2} ms < 16.7 ms（60 fps）：可按「后台建树 + 快照 + 像素折叠 + 视口裁剪」实现 WP-P4-008，无需降级。"
        )
    } else if samples.iter().all(|s| s.frame_ms_worst < 33.3) {
        format!(
            "最差帧 {worst:.2} ms 落在 30–60 fps 之间：WP-P4-008 可行，但必须把布局也移出 UI 线程（当前只把建树移出去了），并按深度带分批出图。"
        )
    } else {
        format!(
            "最差帧 {worst:.2} ms > 33.3 ms：降级结论——WP-P4-008 不做全量火焰图，改为「按深度带 + 按 Top-N 分支」的**局部火焰图**，超出预算时显示聚合占位并要求用户下钻；同时在清单登记为已知限制。"
        )
    }
}

/// 供 `#[ignore]` 压测用：给一个超时预算，验证建树不会无限期挂住 UI。
pub const BUILD_TIMEOUT: Duration = Duration::from_secs(120);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_tree_hits_target_and_bounds_depth() {
        let t = synthetic_tree(5_000, 60);
        assert_eq!(t.count_nodes(), 5_000);
        assert!(t.depth_max() <= 60);
        assert!(t.total_w > 0.0);
        // 合成树也必须满足路径恒等式，否则布局断言是在假数据上跑的
        let mut bad = Vec::new();
        t.check_invariant(&mut bad);
        assert!(bad.is_empty(), "{} 项不满足 Total==Self+Σchild", bad.len());
    }

    #[test]
    fn emitted_nodes_are_pixel_bounded_across_scales() {
        // 这是「解耦」的第一半：节点数放大 100×，出图数不得同比例增长
        let small = layout(
            &synthetic_tree(2_000, 60),
            "samples",
            &LayoutOptions::default(),
        );
        let big = layout(
            &synthetic_tree(200_000, 60),
            "samples",
            &LayoutOptions::default(),
        );
        assert!(big.nodes_total > 100_000);
        assert!(
            (big.nodes_emitted as f64) < small.nodes_emitted as f64 * 10.0,
            "100× 节点只能带来 <10× 出图：{} → {}",
            small.nodes_emitted,
            big.nodes_emitted
        );
        assert!(
            big.nodes_emitted * 20 < big.nodes_total,
            "出图占比必须 <5%，否则折叠没生效：{big}"
        );
        assert!(big.accounts_balanced(), "布局账本不平：{big}");
    }

    #[test]
    fn painting_produces_shapes_and_survives_drop() {
        // egui 0.37 的纹理增量必须清空，否则 Context drop panic
        let l = layout(
            &synthetic_tree(3_000, 40),
            "samples",
            &LayoutOptions::default(),
        );
        let ctx = egui::Context::default();
        let (ms, shapes) = one_frame(&ctx, &Arc::new(l));
        assert!(shapes > 1_000, "shapes={shapes}");
        assert!(ms > 0.0);
    }

    #[test]
    fn layout_alone_is_linear_in_nodes() {
        // 布局是全量遍历，允许线性；**帧时**才必须解耦。此断言守住「布局不爆」下界。
        let a = synthetic_tree(10_000, 60);
        let t0 = Instant::now();
        let l = layout(&a, "samples", &LayoutOptions::default());
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(l.nodes_total, 10_000);
        assert!(ms < 500.0, "10k 节点布局 {ms:.1} ms 过慢");
    }

    #[test]
    #[ignore = "性能取证用：手工 `cargo test --release -- --ignored --nocapture` 跑 1M 节点"]
    fn probe_million_nodes() {
        let s = bench_scale(1_000_000, 30);
        println!("1M 节点：{s:?}");
        println!("降级结论：{}", degradation_plan(&[s]));
    }
}
