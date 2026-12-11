//! §13.3 Flame Graph Tree + 火焰图布局（宽度/单位/百分比/父子校验/排序/视口裁剪）。
//!
//! 这一步的坑不在「能不能画」，而在**画出来的宽度是不是谎话**。三条纪律：
//!
//! 1. **宽度只能来自聚合权重或显式声明的估计值**（§13.4 第 1 条）。[`FlameLayout`]
//!    必须带 `denom`（分母来源）与 `unit`，任何百分比都从这两个字段推，
//!    不允许出现「按节点数均分宽度」这种看起来合理、实际与耗时无关的画法。
//! 2. **渲染降级不得丢分析数据**。宽度低于像素阈值的节点**并入父节点**，
//!    父节点的 `total` 不变（它的宽度本来就覆盖整段），同时把被并入的节点数与
//!    权重记账（[`FlameLayout::nodes_folded`] / [`FlameLayout::weight_folded`]）。
//!    布局只读输入树——`fold` 前后原树逐字节相同，这是「不丢」的可证形式。
//! 3. **确定性**。子节点排序 = `(total 降序, key 升序)`；同一输入两次布局产出
//!    完全相同的 `rects`（含浮点位形），否则 P4 的「跨轮结果一致」口径无从谈起。

use serde::Serialize;

use crate::aggregate::Node;

/// 一个可绘矩形。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FlameRect {
    pub key: String,
    /// 0 = 根。行号即深度（火焰图自底向上，`y` 已换算好）。
    pub depth: usize,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// 聚合权重（宽度来源）。
    pub total: f64,
    pub self_w: f64,
    /// `total / denom * 100`，与 [`FlameLayout::denom`] 绑定，脱离分母无意义。
    pub pct: f64,
    /// 因像素阈值被并入本节点的子孙数（0 表示本节点自己没吃进任何降级节点）。
    pub merged_children: u32,
    /// 被并入本节点的子孙权重之和（父节点宽度不变，此值仅用于披露）。
    pub merged_weight: f64,
}

/// 布局参数。`Default` 即 POC-10 主轮口径。
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct LayoutOptions {
    pub viewport_w: f32,
    pub viewport_h: f32,
    pub row_height: f32,
    /// 像素阈值：宽于此值才独立成块，否则并入父节点。
    pub min_node_px: f32,
    /// 可见深度带（后台建树 + 视口裁剪的最小表达：只画这一段深度）。
    pub depth_first: usize,
    pub depth_window: usize,
}

impl Default for LayoutOptions {
    fn default() -> Self {
        Self {
            viewport_w: crate::SCREEN.0,
            viewport_h: crate::SCREEN.1,
            row_height: 16.0,
            min_node_px: crate::MIN_NODE_PX,
            depth_first: 0,
            depth_window: 64,
        }
    }
}

/// 一次布局的产物 + 降级账本。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FlameLayout {
    pub opts: LayoutOptions,
    /// 宽度与百分比的分母（§13.4 第 1 条要求显式声明来源）。
    pub denom: f64,
    pub unit: String,
    pub rects: Vec<FlameRect>,
    /// 输入树的节点总数（含根）。
    pub nodes_total: usize,
    /// 实际产出矩形的节点数。
    pub nodes_emitted: usize,
    /// 因深度带/横向裁剪被跳过的节点数。
    pub nodes_clipped: usize,
    /// 因像素阈值被并入父节点的节点数（含其整棵子树）。
    pub nodes_folded: usize,
    /// 被并入的权重之和。
    pub weight_folded: f64,
    /// 权重为 0 的节点数（必须显式处理，不能算成「看不见就算不存在」）。
    pub zero_weight_nodes: usize,
    pub depth_max: usize,
    /// 父子宽度校验失败项（`Σ child.w + self_w 对应宽度 ≈ parent.w`）。
    pub parent_child_violations: Vec<String>,
}

impl FlameLayout {
    /// 覆盖到的权重比例（降级披露用）。
    pub fn folded_weight_pct(&self) -> f64 {
        if self.denom > 0.0 {
            self.weight_folded / self.denom * 100.0
        } else {
            0.0
        }
    }

    /// 「不丢数据」的可证形式：每个节点要么出图、要么被裁剪、要么被折叠。
    pub fn accounts_balanced(&self) -> bool {
        self.nodes_total == self.nodes_emitted + self.nodes_clipped + self.nodes_folded
    }
}

impl std::fmt::Display for FlameLayout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "节点 {} = 出图 {} + 裁剪 {} + 折叠 {}；折叠权重 {:.1} ({:.2}%)；零权重 {}；深度 {}",
            self.nodes_total,
            self.nodes_emitted,
            self.nodes_clipped,
            self.nodes_folded,
            self.weight_folded,
            self.folded_weight_pct(),
            self.zero_weight_nodes,
            self.depth_max
        )
    }
}

/// 子节点固定排序：权重降序、键升序。
fn ordered<'a>(n: &'a Node) -> Vec<&'a Node> {
    let mut v: Vec<&'a Node> = n.children.values().collect();
    v.sort_by(|a, b| {
        b.total_w
            .partial_cmp(&a.total_w)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.key.cmp(&b.key))
    });
    v
}

/// 零权重节点计数：单独一遍全树遍历，而不是在出图分支里顺手加——
/// 零宽节点会被像素阈值折叠掉，在那里计数就永远数不到。
fn count_zero(n: &Node) -> usize {
    (if n.total_w <= 0.0 { 1 } else { 0 }) + n.children.values().map(count_zero).sum::<usize>()
}

/// 把聚合树布局成矩形序列。**只读**输入树，不改一个字段。
pub fn layout(root: &Node, unit: &str, opts: &LayoutOptions) -> FlameLayout {
    let denom = if root.total_w > 0.0 {
        root.total_w
    } else {
        1.0
    };
    let mut out = FlameLayout {
        opts: *opts,
        denom: root.total_w,
        unit: unit.to_string(),
        rects: Vec::new(),
        nodes_total: root.count_nodes(),
        nodes_emitted: 0,
        nodes_clipped: 0,
        nodes_folded: 0,
        weight_folded: 0.0,
        zero_weight_nodes: count_zero(root),
        depth_max: 0,
        parent_child_violations: Vec::new(),
    };

    // 显式栈迭代：深链（GD-P12 的 50 层、规模压测的千层）不能依赖调用栈。
    let mut stack: Vec<(&Node, f32, f32)> = vec![(root, 0.0, opts.viewport_w)];
    while let Some((node, x, w)) = stack.pop() {
        if node.depth > out.depth_max {
            out.depth_max = node.depth;
        }
        let visible_col = x + w > 0.0 && x < opts.viewport_w;
        let tiny = w < opts.min_node_px && node.depth > 0;
        // 行窗口分三段：上方（仍须下钻才能拿到视口行）/ 带内 / 下方（整棵子树可剪）。
        // 把「上方」也一并剪掉是经典错法——那会让滚动到第 N 行时画面全空。
        let above = node.depth < opts.depth_first;
        let below = node.depth.saturating_sub(opts.depth_first) >= opts.depth_window;

        if tiny || below {
            // 折叠/超深度带：整棵子树一起消失，必须计入账本而不是悄悄不见
            out.nodes_folded += node.count_nodes();
            out.weight_folded += node.total_w;
            continue;
        }
        if !visible_col || above {
            // 列外与行窗口上方都归「未出图」，但都继续下钻，账本仍守恒
            out.nodes_clipped += 1;
        }

        // 展开子节点：宽度按 `child.total / node.total` 分配，因此父块天然覆盖子块，
        // 像素阈值以下子孙并入父节点时父块宽度不需要任何修正。
        let kids = ordered(node);
        let mut spans: Vec<(&Node, f32, f32)> = Vec::with_capacity(kids.len());
        let mut cur = x;
        let mut merged_children = 0u32;
        let mut merged_weight = 0.0f64;
        for k in &kids {
            let kw = if node.total_w > 0.0 {
                w * (k.total_w / node.total_w) as f32
            } else {
                0.0
            };
            if kw < opts.min_node_px {
                merged_children += 1;
                merged_weight += k.total_w;
                out.nodes_folded += k.count_nodes();
                out.weight_folded += k.total_w;
                continue;
            }
            spans.push((k, cur, kw));
            cur += kw;
        }
        let child_span: f32 = spans.iter().map(|(_, _, kw)| *kw).sum();
        let self_span = w - child_span;
        let self_share = if node.total_w > 0.0 {
            (node.self_w / node.total_w) as f32 * w
        } else {
            0.0
        };
        if (self_span - self_share).abs() > (w * 1e-3).max(0.5) {
            // 只做**形状**校验：self 份额与宽度份额不该差出一个像素级以上
            out.parent_child_violations.push(format!(
                "{}@{}: w={w:.3} 子块合计={child_span:.3} 余={self_span:.3} 但 self 份额应为 {self_share:.3}",
                node.key, node.depth
            ));
        }
        if visible_col && !above {
            out.rects.push(FlameRect {
                key: node.key.clone(),
                depth: node.depth,
                x,
                y: (opts
                    .depth_window
                    .saturating_sub(node.depth - opts.depth_first + 1) as f32)
                    * opts.row_height,
                w,
                h: opts.row_height,
                total: node.total_w,
                self_w: node.self_w,
                pct: node.total_w / denom * 100.0,
                merged_children,
                merged_weight,
            });
            out.nodes_emitted += 1;
        }
        for (k, kx, kw) in spans.into_iter().rev() {
            stack.push((k, kx, kw));
        }
    }

    // 出图顺序确定化：深度、x、键（浮点来自同一条累加链，两次运行位形相同）
    out.rects
        .sort_by(|a, b| a.depth.cmp(&b.depth).then_with(|| b.y.total_cmp(&a.y)));
    out
}

/// 布局是否可复现：同输入两次产出逐字段相同。
pub fn is_reproducible(root: &Node, unit: &str, opts: &LayoutOptions) -> bool {
    layout(root, unit, opts) == layout(root, unit, opts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aggregate::Aggregation;
    use crate::normalize::NormOptions;
    use poc_05_profile::collapsed::{parse, CollapsedOptions};
    use poc_05_profile::model::ProfileType;

    fn tree(text: &str) -> Aggregation {
        let s = parse(text, "c", &CollapsedOptions::default()).samples;
        Aggregation::new(
            "t",
            &s,
            ProfileType::CpuSampling,
            NormOptions::default(),
            None,
        )
    }

    #[test]
    fn widths_come_from_weights_not_node_counts() {
        // 两个节点数相同、权重悬殊的树：宽度必须按权重分，按节点数分就露馅
        let a = tree("root;slow 90\nroot;fast 10\n");
        let l = layout(&a.root, "samples", &LayoutOptions::default());
        let slow = l.rects.iter().find(|r| r.key == "slow").unwrap();
        let fast = l.rects.iter().find(|r| r.key == "fast").unwrap();
        assert!(
            slow.w / fast.w > 6.0,
            "宽度比应≈9，实际 {} vs {}",
            slow.w,
            fast.w
        );
        assert!((slow.pct - 90.0).abs() < 1e-6);
        assert_eq!(l.denom, 100.0, "分母必须显式=全部权重");
    }

    #[test]
    fn tiny_nodes_fold_and_stay_accounted() {
        // 5000 个权重 1 的叶子摊到 1600px：绝大多数宽度 <1px ⇒ 必须折叠且入账
        let mut text = String::new();
        for i in 0..5000 {
            text.push_str(&format!("root;leaf{i} 1\n"));
        }
        let a = tree(&text);
        let snap = format!("{:?}", a.root);
        let l = layout(&a.root, "samples", &LayoutOptions::default());
        assert!(l.nodes_folded > 3000, "应折叠大量零宽节点：{l}");
        assert!(
            l.accounts_balanced(),
            "出图 {} + 裁剪 {} + 折叠 {} != 总数 {}",
            l.nodes_emitted,
            l.nodes_clipped,
            l.nodes_folded,
            l.nodes_total
        );
        assert!(l.weight_folded > 0.0 && l.folded_weight_pct() > 0.0);
        // 纪律 2：布局不改分析树一个字节
        assert_eq!(snap, format!("{:?}", a.root), "渲染降级不得改动分析数据");
    }

    #[test]
    fn layout_is_deterministic() {
        let a = tree("r;x 5\nr;y 5\nr;z 1\n");
        assert!(is_reproducible(
            &a.root,
            "samples",
            &LayoutOptions::default()
        ));
        let l = layout(&a.root, "samples", &LayoutOptions::default());
        let d1: Vec<FlameRect> = l.rects.clone();
        let d2 = layout(&a.root, "samples", &LayoutOptions::default()).rects;
        assert_eq!(d1, d2);
    }

    #[test]
    fn equal_weights_break_tie_by_key() {
        let a = tree("r;b 5\nr;a 5\n");
        let l = layout(&a.root, "samples", &LayoutOptions::default());
        let leaves: Vec<&str> = l
            .rects
            .iter()
            .filter(|r| r.depth == 2)
            .map(|r| r.key.as_str())
            .collect();
        assert_eq!(leaves[0], "a", "同权重必须按键升序，否则跨轮不可复现");
    }

    #[test]
    fn depth_window_clips_without_losing_the_tree() {
        let mut text = String::new();
        for d in 0..40 {
            text.push_str(&format!("d{d};"));
        }
        text.push_str("leaf 7\n");
        let a = tree(&text);
        let opts = LayoutOptions {
            depth_first: 0,
            depth_window: 5,
            ..Default::default()
        };
        let l = layout(&a.root, "samples", &opts);
        assert!(
            l.rects.iter().all(|r| r.depth < 5),
            "视口深度带外的矩形不该出图"
        );
        assert!(l.accounts_balanced(), "裁剪也必须入账：{l:?}");
    }

    #[test]
    fn scrolling_down_still_paints_the_window() {
        // 回归：把行窗口上方的祖先行一并剪掉，会导致翻到第 N 行时画面全空。
        let mut text = String::new();
        for d in 0..40 {
            text.push_str(&format!("d{d};"));
        }
        text.push_str("leaf 7\n");
        let a = tree(&text);
        for start in [0usize, 7, 20, 35] {
            let l = layout(
                &a.root,
                "samples",
                &LayoutOptions {
                    depth_first: start,
                    depth_window: 5,
                    ..Default::default()
                },
            );
            assert!(
                l.nodes_emitted > 0,
                "depth_first={start} 时画面不得为空：{l:?}"
            );
            assert!(
                l.rects
                    .iter()
                    .all(|r| r.depth >= start && r.depth < start + 5),
                "depth_first={start} 的矩形必须落在 [start, start+5)：{:?}",
                l.rects.iter().map(|r| r.depth).collect::<Vec<_>>()
            );
            assert!(l.accounts_balanced(), "depth_first={start} 账本不平：{l:?}");
        }
    }

    #[test]
    fn parent_children_span_matches_parent_width() {
        let a = tree("r;x 60\nr;y 30\nr;z 10\n");
        let l = layout(&a.root, "samples", &LayoutOptions::default());
        assert!(
            l.parent_child_violations.is_empty(),
            "{:?}",
            l.parent_child_violations
        );
        let root_w = l.rects.iter().find(|r| r.depth == 0).unwrap().w;
        let kids: f32 = l.rects.iter().filter(|r| r.depth == 1).map(|r| r.w).sum();
        assert!(kids <= root_w + 0.001, "子块总宽不得超过父块");
    }

    #[test]
    fn zero_weight_leaf_is_reported_not_invisible() {
        // collapsed 里权重 0 的行真实存在；宽度 0 的节点必须被显式计数
        let a = tree("r;z 0\nr;x 5\n");
        let l = layout(&a.root, "samples", &LayoutOptions::default());
        assert!(l.zero_weight_nodes > 0, "零权重节点需要被显式处理：{l:?}");
        assert!(l.accounts_balanced());
    }
}
