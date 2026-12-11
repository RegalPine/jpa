//! 布局语义与算法（JPA-04-003 §7/§8/§13.4，WP-P4-007 的布局半边）。
//!
//! # 为什么布局是一等可单测对象而不是绘制细节
//!
//! §4.4「分析与渲染分离」在这里的具体形状是：本模块只吃 [`FlameTree`] + [`LayoutOptions`]，
//! 吐 [`Layout`]（一组矩形 + 一份权重账）。绘制方（`app-desktop::flame`）只负责把矩形
//! 变成填充块，因此「宽度对不对、有没有重叠、Y 轴方向、像素取整误差」全都是
//! 纯输入输出断言，不需要截图肉眼判断。
//!
//! # 三条硬约束
//!
//! 1. **宽度只来自权重**（§7.1）：`Node Width = Parent Width × Node Total / Parent Total`。
//!    [`WeightBasis::CountOnly`] 直接返回 [`LayoutError::NoWidthBasis`]——不给图，
//!    而不是给一张「节点数冒充耗时」的图。
//! 2. **不修改分析层权重**（§8.6 末句）：布局内部用 f32 像素，但节点权重一个字节
//!    都不动；像素归一化只发生在坐标上。
//! 3. **降级不丢数据**（§8.7 末句 + §13.4 末句）：低于 [`model::MIN_NODE_PX`] 的节点
//!    并入父节点、被过滤/折叠的节点权重进 [`Layout::accounting`]，
//!    于是「画面上少了多少个块」与「总权重变了没有」是两个独立可断言的事实。
//!    [`WeightAccounting::is_conserved`] 就是这条的机器判据。
//!
//! # 像素取整的做法
//!
//! 兄弟宽度不是各自四舍五入后相加（那样必然出现「子宽之和 > 父宽」的 §8.6 违规），
//! 而是每个矩形**独立按根总量折算**：`width = canvas × node.total / root.total`，
//! 起点由父节点给出的游标决定。于是舍入误差只发一次、不沿深度累积，
//! 而「父比子宽」那段留白正好是父节点自身的 Self（§7.6）。

use crate::flame::{FlameNode, FlameTree, WeightBasis};
use crate::model::MIN_NODE_PX;

/// 视图方向（§8.2 两种）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Orientation {
    /// 火焰图：根在下、叶子在上
    #[default]
    Flame,
    /// 冰柱图：根在上、叶子在下
    Icicle,
}

impl Orientation {
    /// 全部取值。
    pub const ALL: [Orientation; 2] = [Orientation::Flame, Orientation::Icicle];

    /// 报告用标签。
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Flame => "FLAME",
            Self::Icicle => "ICICLE",
        }
    }

    /// §7.5：Self 口径不参与宽度计算。
    ///
    /// Self 模式**不是**把每个节点宽度换成 Self 后沿用普通调用树布局（§7.5 明说
    /// 那样不成立，因为 Self 不再构成可分割的父子区间），而是把 Self 占比画成
    /// 节点条带内的一个子矩形——[`NodeRect::inner_ratio`] 就是那个比例。
    #[must_use]
    pub const fn uses_total_width(self) -> bool {
        true
    }
}

/// 宽度口径（§7.5 两种视图）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum View {
    /// 累计权重决定宽度（默认）
    #[default]
    Total,
    /// 自身权重以节点条带内的子矩形表达（不破坏父子区间）
    SelfOverlay,
}

/// 一个矩形的布局结果（§5.4 FlameNodeLayout）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NodeRect {
    /// 节点下标
    pub node_id: usize,
    /// 左边缘（像素，浮点，未取整）
    pub x: f32,
    /// 上边缘（像素）
    pub y: f32,
    /// 宽度（像素）
    pub width: f32,
    /// 高度（像素）
    pub height: f32,
    /// 是否可见（§5.4 Visible）
    pub visible: bool,
    /// 不可见的原因；`Some` 时该节点的自身权重已计入 [`Layout::accounting`]
    pub hidden_by: Option<HiddenBy>,
    /// Self 占比（§7.5 Self 视图的子矩形比例，0.0~1.0）
    pub inner_ratio: f32,
    /// 深度（供 §13.3 的 Level of Detail 判档）
    pub depth: u32,
}

impl NodeRect {
    /// 右边缘。
    #[must_use]
    pub fn right(&self) -> f32 {
        self.x + self.width
    }

    /// 下边缘。
    #[must_use]
    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }

    /// 是否落在给定像素点内（§10.1 Hover/Click 的定位判据）。
    #[must_use]
    pub fn contains(&self, px: f32, py: f32) -> bool {
        self.visible && px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }

    /// 文本可显示性（§13.3/§13.4：太窄不显示文本，但节点本身仍在树里可 Hover）。
    #[must_use]
    pub fn can_show_label(&self, avg_char_px: f32) -> bool {
        self.visible && self.width >= avg_char_px * 4.0
    }
}

/// 节点被移出主布局的原因（§8.7 五种可见区域控制）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HiddenBy {
    /// 宽度低于像素阈值，已并入父节点（§13.4）
    SubPixel,
    /// 超过深度限制（§8.7「深度限制」）
    DepthLimit,
    /// 被折叠/过滤（§8.7「节点折叠」「按权重隐藏小节点」）
    Filtered,
    /// 零权重（§7.7）
    ZeroWeight,
    /// 容器节点（根，§6.5）：它不是采集到的帧，不画自身矩形
    Container,
}

impl HiddenBy {
    /// 报告用标签。
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::SubPixel => "SUB_PIXEL",
            Self::DepthLimit => "DEPTH_LIMIT",
            Self::Filtered => "FILTERED",
            Self::ZeroWeight => "ZERO_WEIGHT",
            Self::Container => "CONTAINER",
        }
    }

    /// 是否属于「连带隐藏」——父节点困住了整个子树。
    #[must_use]
    pub const fn propagates(self) -> bool {
        matches!(self, Self::Filtered | Self::DepthLimit)
    }
}

/// 布局输入（§8.1）。
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutOptions {
    /// 可用宽度（像素）
    pub width_px: f32,
    /// 每层高度（像素，§8.3）
    pub row_height_px: f32,
    /// 视图方向
    pub orientation: Orientation,
    /// 宽度口径
    pub view: View,
    /// 同级排序
    pub order: crate::flame::SortOrder,
    /// 最小可绘制宽度；低于它并入父节点（默认 [`MIN_NODE_PX`]）
    pub min_node_px: f32,
    /// 深度限制（`None` = 不限）
    pub depth_limit: Option<u32>,
    /// 被折叠的节点（§8.7）
    pub collapsed: Vec<usize>,
}

impl LayoutOptions {
    /// 给定像素宽度的默认布局（阈值取crate级常量，保证所有聚合点同判据）。
    #[must_use]
    pub fn new(width_px: f32) -> Self {
        Self {
            width_px,
            row_height_px: 16.0,
            orientation: Orientation::default(),
            view: View::default(),
            order: crate::flame::SortOrder::default(),
            min_node_px: f64::from(MIN_NODE_PX) as f32,
            depth_limit: None,
            collapsed: Vec::new(),
        }
    }

    /// 关掉像素聚合（用于导出 SVG 这类「不丢任何节点」的场合）。
    #[must_use]
    pub fn without_pixel_aggregation(mut self) -> Self {
        self.min_node_px = 0.0;
        self
    }
}

/// 权重守恒账（§8.7 末句、§13.4 末句）。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct WeightAccounting {
    /// 参与主布局的节点自身权重之和
    pub laid_out_self: f64,
    /// 因像素阈值并入父节点的自身权重之和
    pub aggregated_self: f64,
    /// 因深度限制/折叠/零权重隐藏的自身权重之和
    pub hidden_self: f64,
    /// 根总量（比对基准）
    pub root_total: f64,
    /// 主布局里画出的矩形数
    pub drawn: usize,
    /// 未画出的节点数
    pub undrawn: usize,
}

impl WeightAccounting {
    /// 容差：像素级布局用 f32，但权重账始终在 f64 上算，所以容差只需覆盖
    /// 浮点加法本身的末位误差（不是像素误差）。
    pub const TOLERANCE: f64 = 1e-9;

    /// 总权重有没有因为降级而改变（§8.7「避免图表总权重无故变化」）。
    #[must_use]
    pub fn is_conserved(&self) -> bool {
        let parts = self.laid_out_self + self.aggregated_self + self.hidden_self;
        (parts - self.root_total).abs() <= Self::TOLERANCE.max(self.root_total.abs() * 1e-12)
    }

    /// §8.7 要求的披露行（UI 必须能说出「藏了多少」）。
    #[must_use]
    pub fn disclosure(&self) -> Vec<(&'static str, String)> {
        vec![
            ("DRAWN_RECTS", self.drawn.to_string()),
            ("UNDRAWN_NODES", self.undrawn.to_string()),
            (
                "AGGREGATED_SELF",
                crate::flame::format_weight(self.aggregated_self),
            ),
            ("HIDDEN_SELF", crate::flame::format_weight(self.hidden_self)),
            ("ROOT_TOTAL", crate::flame::format_weight(self.root_total)),
            ("CONSERVED", self.is_conserved().to_string()),
        ]
    }
}

/// 布局的警告（§7.6 父子校验、§8.6 浮点问题的显式表态）。
///
/// 不 derive `Eq`：[`LayoutWarning::ChildrenExceedParent`] 携带权重浮点。
#[derive(Debug, Clone, PartialEq)]
pub enum LayoutWarning {
    /// 子节点权重之和超过父节点（数据有问题，本层只报告不修正）
    ChildrenExceedParent {
        /// 节点
        node_id: usize,
        /// 父节点总量
        parent_total: f64,
        /// 子节点之和
        children_total: f64,
    },
    /// 权重非整数导致的末位误差（§8.6「布局宽度可以采用数值归一化」）
    NormalizedFractionalWeight {
        /// 出现次数
        count: u64,
    },
    /// 极小权重被强制给到 0 宽度
    SubPixelWeight {
        /// 数量
        count: u64,
    },
}

impl LayoutWarning {
    /// 报告用说明。
    #[must_use]
    pub fn explanation(&self) -> String {
        match self {
            Self::ChildrenExceedParent { node_id, .. } => {
                format!("节点 {node_id} 的子权重之和大于自身权重，按 §7.6 只标记不静默修正")
            }
            Self::NormalizedFractionalWeight { count } => {
                format!("{count} 个节点权重为小数，宽度按比例归一化后末位可能位移")
            }
            Self::SubPixelWeight { count } => {
                format!("{count} 个节点权重折算后不足 1 像素，已并入父节点（§13.4）")
            }
        }
    }
}

/// 布局失败。
///
/// 不 derive `Eq`：[`LayoutError::InvalidCanvasWidth`] 携带 f32。
#[derive(Debug, Clone, PartialEq)]
pub enum LayoutError {
    /// 口径只有样本计数，不允许当作宽度（§7.1）
    NoWidthBasis,
    /// 根总量为 0 或不可用，无法按比例分宽
    RootTotalIsZero,
    /// 树里存在非有限权重
    NonFiniteWeight,
    /// 可用宽度非正
    InvalidCanvasWidth(f32),
}

impl LayoutError {
    /// 可直接写进报告的说明。
    #[must_use]
    pub fn explanation(&self) -> String {
        match self {
            Self::NoWidthBasis => {
                "当前数据集只有样本计数，用它冒充宽度会得到一张看不出耗时的图（§7.1）".to_string()
            }
            Self::RootTotalIsZero => "总权重为 0，没有可分配的宽度".to_string(),
            Self::NonFiniteWeight => "存在非有限权重，布局结果不可信".to_string(),
            Self::InvalidCanvasWidth(value) => format!("可用宽度非法（{value}）"),
        }
    }
}

/// 一次布局的完整产物。
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    /// 矩形（按节点下标对齐，长度与树一致）
    pub rects: Vec<NodeRect>,
    /// 生效的输入（便于 §13.6 缓存键与报告复现）
    pub options: LayoutOptions,
    /// 权重账
    pub accounting: WeightAccounting,
    /// 警告
    pub warnings: Vec<LayoutWarning>,
    /// 总高度（像素）
    pub height_px: f32,
    /// 数据集声明的单位标签（§7.3「必须显示单位」）
    pub unit_label: String,
}

impl Layout {
    /// 对一棵树做布局（§7.1 + §8.3 + §8.4 + §8.5）。
    pub fn compute(
        tree: &FlameTree,
        basis: &WeightBasis,
        options: LayoutOptions,
    ) -> Result<Self, LayoutError> {
        if !basis.has_width() {
            return Err(LayoutError::NoWidthBasis);
        }
        if options.width_px <= 0.0 || !options.width_px.is_finite() {
            return Err(LayoutError::InvalidCanvasWidth(options.width_px));
        }
        if !tree
            .nodes
            .iter()
            .all(|node| node.total_weight.is_finite() && node.self_weight.is_finite())
        {
            return Err(LayoutError::NonFiniteWeight);
        }
        let root_total = tree.root_total();
        if root_total <= 0.0 {
            return Err(LayoutError::RootTotalIsZero);
        }

        let mut rects = vec![
            NodeRect {
                node_id: 0,
                x: 0.0,
                y: 0.0,
                width: 0.0,
                height: 0.0,
                visible: false,
                hidden_by: Some(HiddenBy::ZeroWeight),
                inner_ratio: 0.0,
                depth: 0,
            };
            tree.nodes.len()
        ];
        let mut accounting = WeightAccounting {
            root_total,
            ..WeightAccounting::default()
        };
        let mut warnings = Vec::new();

        // §8.4 + §8.6：每个矩形的宽度独立按**根总量**折算，父宽只决定起点。
        // 选这个而不是「父宽 × 子/父」的原因很具体：后者的舍入误差沿深度累积，
        // 深栈图里第 20 层的宽度已经带着 20 次舍入；独立折算则每个矩形只错一次。
        // 副作用是兄弟宽度之和 ≤ 父宽，那段留白正是父节点自身的 Self——
        // 这与 §7.1 的公式在数学上等价，只是不累积误差。
        let collapsed: Vec<usize> = options.collapsed.clone();
        let mut fractional = 0u64;
        let mut subpixel = 0u64;
        let mut children_exceed: Vec<usize> = Vec::new();
        {
            let mut placer = Placer {
                tree,
                options: &options,
                root_total,
                collapsed: &collapsed,
                rects: &mut rects,
                accounting: &mut accounting,
                fractional: &mut fractional,
                subpixel: &mut subpixel,
                children_exceed: &mut children_exceed,
            };
            placer.visit(tree.root, 0.0, None);
        }

        if fractional > 0 {
            warnings.push(LayoutWarning::NormalizedFractionalWeight { count: fractional });
        }
        if subpixel > 0 {
            warnings.push(LayoutWarning::SubPixelWeight { count: subpixel });
        }
        for node_id in children_exceed {
            let node = &tree.nodes[node_id];
            warnings.push(LayoutWarning::ChildrenExceedParent {
                node_id,
                parent_total: node.total_weight,
                children_total: node.children_total(&tree.nodes),
            });
        }

        let height_px = (f64::from(tree.max_depth.min(u16::MAX as u32) + 1)
            * f64::from(options.row_height_px)) as f32;
        let unit_label = basis.unit_label();
        Ok(Self {
            rects,
            options,
            accounting,
            warnings,
            height_px,
            unit_label,
        })
    }
}

/// 递归放置状态。
///
/// 把五个可变累加器收进一个结构体而不是摊成十个参数：`clippy::too_many_arguments`
/// 只是表面原因，真正的问题是这些计数器一旦散在签名里，加一条降级路径就会有人
/// 忘记记账——而「忘记记账」在这层等于违反 §8.7 末句的权重守恒。
struct Placer<'a> {
    tree: &'a FlameTree,
    options: &'a LayoutOptions,
    root_total: f64,
    collapsed: &'a [usize],
    rects: &'a mut [NodeRect],
    accounting: &'a mut WeightAccounting,
    fractional: &'a mut u64,
    subpixel: &'a mut u64,
    children_exceed: &'a mut Vec<usize>,
}

impl Placer<'_> {
    /// 放置一个节点并递归其子树，返回该节点的宽度（像素）。
    ///
    /// `inherited` 是祖先被折叠/限深带来的连带隐藏原因；子节点必须继承它，
    /// 否则会出现「父没画、子画在半空」的图形。
    fn visit(&mut self, node_id: usize, x: f32, inherited: Option<HiddenBy>) -> f32 {
        // 先把共享引用抄成局部量：`node` 若经由 `&mut self` 取，就会与下面
        // `self.rects[..]` 的写冲突，而树数据本身在这一步是只读的。
        let tree = self.tree;
        let options = self.options;
        let collapsed = self.collapsed;
        let node = &tree.nodes[node_id];
        let is_root = node_id == tree.root;
        if node.total_weight.fract() != 0.0 || node.self_weight.fract() != 0.0 {
            *self.fractional += 1;
        }
        let width = if is_root {
            options.width_px
        } else {
            (f64::from(options.width_px) * node.total_weight / self.root_total) as f32
        };
        let depth = node.depth.min(u16::MAX as u32) as f32;
        let max_depth = tree.max_depth.min(u16::MAX as u32) as f32;
        let y = match options.orientation {
            // §8.3：Y = Depth × FrameHeight；Flame 模式下根在底部，故按最大深度翻转
            Orientation::Flame => (max_depth - depth) * options.row_height_px,
            Orientation::Icicle => depth * options.row_height_px,
        };
        let own = if !is_root && collapsed.contains(&node_id) {
            Some(HiddenBy::Filtered)
        } else if options.depth_limit.is_some_and(|limit| node.depth > limit) {
            Some(HiddenBy::DepthLimit)
        } else if node.is_zero_weight() {
            Some(HiddenBy::ZeroWeight)
        } else if !is_root && width < options.min_node_px {
            Some(HiddenBy::SubPixel)
        } else {
            None
        };
        let hidden_by = if is_root {
            // 根是容器而不是数据（§6.5），它占满画布宽度但不画自身矩形
            Some(HiddenBy::Container)
        } else {
            own.or(inherited)
        };

        match hidden_by {
            None => {
                self.accounting.laid_out_self += node.self_weight;
                self.accounting.drawn += 1;
            }
            Some(HiddenBy::SubPixel) => {
                self.accounting.aggregated_self += node.self_weight;
                self.accounting.undrawn += 1;
                *self.subpixel += 1;
            }
            Some(_) => {
                self.accounting.hidden_self += node.self_weight;
                self.accounting.undrawn += 1;
            }
        }

        let inner_ratio = if node.total_weight > 0.0 {
            (node.self_weight / node.total_weight) as f32
        } else {
            0.0
        };
        self.rects[node_id] = NodeRect {
            node_id,
            x,
            y,
            width: if is_root { options.width_px } else { width },
            height: options.row_height_px,
            visible: hidden_by.is_none(),
            hidden_by,
            inner_ratio,
            depth: node.depth,
        };

        // §7.6 父子校验：只报告，绝不静默把子权重压回父区间
        let children_total = node.children_total(&tree.nodes);
        if children_total - node.total_weight > WeightAccounting::TOLERANCE {
            self.children_exceed.push(node_id);
        }

        // 连带隐藏只传折叠与限深两种：像素阈值与零权重是按节点自身宽度判的，
        // 传下去会把本来画得出来的子节点一起抹掉。
        let pass_down = if hidden_by.is_some_and(HiddenBy::propagates) {
            hidden_by
        } else {
            inherited
        };
        let children = tree.sorted_children(node_id, options.order);
        let mut cursor = x;
        for child_id in children {
            let child_width = self.visit(child_id, cursor, pass_down);
            cursor += child_width;
        }
        width
    }
}

impl Layout {
    /// 可见矩形（§5.4 Visible=true）。
    #[must_use]
    pub fn visible_rects(&self) -> Vec<&NodeRect> {
        self.rects.iter().filter(|rect| rect.visible).collect()
    }

    /// 视口裁剪（§8.7「局部放大」+ POC-10 渲染结论的第三条前提）。
    ///
    /// 只返回与视口有交的可见矩形；顺序保持节点下标升序，因此同一输入两次
    /// 调用逐字节相同（帧间稳定，不会因为裁剪集合抖动引起重绘闪烁）。
    #[must_use]
    pub fn in_viewport(&self, viewport: (f32, f32)) -> Vec<&NodeRect> {
        let (start, end) = (viewport.0.min(viewport.1), viewport.0.max(viewport.1));
        self.rects
            .iter()
            .filter(|rect| rect.visible && rect.right() >= start && rect.x <= end)
            .collect()
    }

    /// 命中的最深节点（§10.1 Hover/Click：子节点覆盖父节点时必须取最上层）。
    #[must_use]
    pub fn hit_test(&self, px: f32, py: f32) -> Option<usize> {
        self.rects
            .iter()
            .filter(|rect| rect.contains(px, py))
            .max_by_key(|rect| rect.depth)
            .map(|rect| rect.node_id)
    }
}

/// 校验一棵树在给定布局下是否满足 §8.1 的六条「需要」中的几何三条。
///
/// 独立成函数是因为 `app-desktop` 的离屏测试也要用同一判据，而不是各写一套。
#[must_use]
pub fn check_geometry(tree: &FlameTree, layout: &Layout) -> Vec<String> {
    let mut problems = Vec::new();
    for node in &tree.nodes {
        let Some(rect) = layout.rects.get(node.node_id) else {
            problems.push(format!("节点 {} 没有矩形", node.node_id));
            continue;
        };
        // 不出现负宽度
        if rect.width < 0.0 || !rect.width.is_finite() {
            problems.push(format!("节点 {} 宽度非法（{}）", node.node_id, rect.width));
        }
        // 父包含子
        if let Some(parent_id) = node.parent {
            let parent = &layout.rects[parent_id];
            if rect.right() > parent.right() + 0.01 && node.total_weight > 0.0 {
                problems.push(format!(
                    "节点 {} 越过父节点右边界（{} > {}）",
                    node.node_id,
                    rect.right(),
                    parent.right()
                ));
            }
        }
    }
    // 不出现重叠（同父兄弟之间）
    for node in &tree.nodes {
        let siblings = tree.sorted_children(node.node_id, crate::flame::SortOrder::SourceOrder);
        let mut laid: Vec<&NodeRect> = siblings
            .iter()
            .filter_map(|id| layout.rects.get(*id))
            .filter(|rect| rect.visible)
            .collect();
        // 相邻关系必须按实际横坐标判定：摆放顺序由 `options.order` 决定，若拿插入
        // 顺序比对，Weight Descending 下就会把本不相邻的两个矩形当成兄弟对误报重叠。
        laid.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.node_id.cmp(&b.node_id)));
        for pair in laid.windows(2) {
            if pair[1].x < pair[0].right() - 0.01 {
                problems.push(format!(
                    "兄弟矩形重叠：{} 与 {}",
                    pair[0].node_id, pair[1].node_id
                ));
            }
        }
    }
    problems
}

/// 从布局矩形里取节点（借用而非克隆，绘制热路径要用）。
#[must_use]
pub fn node_at<'a>(tree: &'a FlameTree, rect: &NodeRect) -> Option<&'a FlameNode> {
    tree.nodes.get(rect.node_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flame::{FlameTreeBuilder, StackDirection};
    use jpa_domain::ids::{RecordingId, StackId};
    use jpa_domain::profile::{
        Frame, FrameType, JavaFrameIdentity, ProfileType, SampleWeight, Stack, SymbolizationStatus,
        WeightSemantics, WeightUnit,
    };

    fn java(class: &str, method: &str) -> Frame {
        let mut frame = Frame::new(format!("{class}.{method}"), 0, FrameType::MethodFrame);
        frame.java_identity = Some(JavaFrameIdentity {
            class_identity: Some(class.to_string()),
            class_loader_identity: None,
            class_name: Some(class.to_string()),
            method_name: Some(method.to_string()),
            method_descriptor: Some("()V".to_string()),
            class_version: None,
            code_location: None,
            symbolization: SymbolizationStatus::Resolved,
        });
        frame
    }

    fn stack(recording: RecordingId, names: &[&str]) -> Stack {
        let mut stack = Stack::new(StackId::new(), recording, names.len() as u32);
        for (index, name) in names.iter().enumerate() {
            let mut frame = java(name, "run");
            frame.frame_index = index as u32;
            stack.push_frame(frame);
        }
        stack
    }

    fn tree_of(paths: &[Vec<&str>], weights: &[f64]) -> (FlameTree, WeightBasis) {
        let recording = RecordingId::new();
        let basis = WeightBasis::Aggregated {
            unit: WeightUnit::Nanosecond,
            semantics: WeightSemantics::CpuTimeEstimate,
        };
        let mut builder = FlameTreeBuilder::new(
            recording,
            ProfileType::CpuSampling,
            basis.clone(),
            WeightUnit::Nanosecond,
            WeightSemantics::CpuTimeEstimate,
        )
        .direction(StackDirection::RootFirst);
        for (path, weight) in paths.iter().zip(weights) {
            builder
                .absorb_stack(
                    &stack(recording, path),
                    Some(&SampleWeight::raw(
                        *weight,
                        WeightUnit::Nanosecond,
                        WeightSemantics::CpuTimeEstimate,
                    )),
                )
                .expect("同口径不该被拒");
        }
        (builder.build(), basis)
    }

    #[test]
    fn count_only_basis_refuses_to_produce_a_layout() {
        let (tree, _) = tree_of(&[vec!["a", "b"]], &[1.0]);
        let refused = Layout::compute(&tree, &WeightBasis::CountOnly, LayoutOptions::new(1000.0));
        assert_eq!(refused.err(), Some(LayoutError::NoWidthBasis));
    }

    #[test]
    fn widths_are_proportional_to_total_weight() {
        // a:120 拆成 b:80 / c:40，画在 1000px 上应当是 800 / 400……不对，
        // 根宽 1000，a 占全部 → 1000；b 占 a 的 2/3 → 666.7，c 占 1/3 → 333.3
        let (tree, basis) = tree_of(&[vec!["a", "b"], vec!["a", "c"]], &[80.0, 40.0]);
        let layout = Layout::compute(&tree, &basis, LayoutOptions::new(1000.0)).expect("可布局");
        let a = layout
            .rects
            .iter()
            .find(|rect| rect.visible && layout.rects[rect.node_id].depth == 1)
            .expect("深度 1 有节点");
        assert!((a.width - 1000.0).abs() < 0.5, "唯一的一级节点占满宽度");
        let kids = tree.nodes[a.node_id].children.clone();
        let widths: Vec<f32> = kids.iter().map(|id| layout.rects[*id].width).collect();
        assert!(
            (widths.iter().sum::<f32>() - 1000.0).abs() < 0.5,
            "兄弟宽度之和等于父宽（§7.1），实测 {widths:?}"
        );
    }

    #[test]
    fn orientation_puts_the_root_at_the_expected_side() {
        let (tree, basis) = tree_of(&[vec!["a", "b"]], &[10.0]);
        let flame = Layout::compute(&tree, &basis, LayoutOptions::new(500.0)).expect("可布局");
        let icicle = Layout::compute(
            &tree,
            &basis,
            LayoutOptions {
                orientation: Orientation::Icicle,
                ..LayoutOptions::new(500.0)
            },
        )
        .expect("可布局");
        let leaf_depth = 2;
        let leaf = flame
            .rects
            .iter()
            .find(|rect| rect.depth == leaf_depth)
            .expect("有叶子");
        let flame_leaf_y = leaf.y;
        let icicle_leaf_y = icicle
            .rects
            .iter()
            .find(|rect| rect.depth == leaf_depth)
            .expect("有叶子")
            .y;
        assert!(
            flame_leaf_y < icicle_leaf_y,
            "§8.2：Flame 叶子在上、Icicle 在下"
        );
    }

    #[test]
    fn pixel_aggregation_never_loses_weight() {
        // 40px 画布放 30 个等宽兄弟：每个 ≈1.33px，全部低于 2px 阈值，必须被并入
        // 父节点（不画出来），但权重一分不少——这正是 §8.7 末句要的守恒。
        let recording = RecordingId::new();
        let basis = WeightBasis::Aggregated {
            unit: WeightUnit::Nanosecond,
            semantics: WeightSemantics::CpuTimeEstimate,
        };
        let mut builder = FlameTreeBuilder::new(
            recording,
            ProfileType::CpuSampling,
            basis.clone(),
            WeightUnit::Nanosecond,
            WeightSemantics::CpuTimeEstimate,
        );
        let leaves: Vec<String> = (0..30).map(|index| format!("leaf{index:02}")).collect();
        for leaf in &leaves {
            builder
                .absorb_stack(
                    &stack(recording, &["a", leaf.as_str()]),
                    Some(&SampleWeight::raw(
                        1.0,
                        WeightUnit::Nanosecond,
                        WeightSemantics::CpuTimeEstimate,
                    )),
                )
                .expect("同口径不该被拒");
        }
        let tree = builder.build();
        let tight = LayoutOptions {
            width_px: 40.0,
            min_node_px: 2.0,
            ..LayoutOptions::new(40.0)
        };
        let layout = Layout::compute(&tree, &basis, tight).expect("可布局");
        assert!(
            layout.accounting.is_conserved(),
            "§8.7/§13.4：降级后总权重必须不变，账目 {:?}",
            layout.accounting
        );
        assert_eq!(layout.accounting.root_total, 30.0);
        assert_eq!(
            layout.accounting.aggregated_self, 30.0,
            "30 个叶子各自的 Self 全部进了像素聚合账，一分不得少"
        );
        assert_eq!(
            layout.accounting.laid_out_self, 0.0,
            "中间层 a 本身没有 Self"
        );
        assert_eq!(layout.accounting.drawn, 1, "只画得出 a 一个块");
        assert!(
            layout
                .rects
                .iter()
                .filter(|rect| rect.hidden_by == Some(HiddenBy::SubPixel))
                .count()
                == 30,
            "30 个叶子都要被记为 SUB_PIXEL 而不是凭空消失"
        );
        assert_eq!(
            tree.node_count(),
            32,
            "降级不影响树本身（§13.4：不能因节点太小就删）"
        );
        assert!(layout
            .warnings
            .iter()
            .any(|warning| matches!(warning, LayoutWarning::SubPixelWeight { .. })));
    }

    #[test]
    fn depth_limit_hides_deeper_nodes_and_accounts_for_them() {
        let (tree, basis) = tree_of(&[vec!["a", "b", "c"]], &[10.0]);
        let options = LayoutOptions {
            depth_limit: Some(1),
            ..LayoutOptions::new(600.0)
        };
        let layout = Layout::compute(&tree, &basis, options).expect("可布局");
        let c = layout
            .rects
            .iter()
            .find(|rect| rect.depth == 3)
            .expect("有第三层");
        assert!(!c.visible);
        assert_eq!(c.hidden_by, Some(HiddenBy::DepthLimit));
        assert!(layout.accounting.is_conserved());
    }

    #[test]
    fn zero_weight_nodes_keep_metadata_but_take_no_width() {
        // 一条 0 权重 + 一条 10 权重，同前缀：叶子合并后 0 权重不产生额外宽度
        let recording = RecordingId::new();
        let basis = WeightBasis::Aggregated {
            unit: WeightUnit::Nanosecond,
            semantics: WeightSemantics::CpuTimeEstimate,
        };
        let mut builder = FlameTreeBuilder::new(
            recording,
            ProfileType::CpuSampling,
            basis.clone(),
            WeightUnit::Nanosecond,
            WeightSemantics::CpuTimeEstimate,
        );
        for weight in [0.0, 10.0] {
            builder
                .absorb_stack(
                    &stack(recording, &["a", "b"]),
                    Some(&SampleWeight::raw(
                        weight,
                        WeightUnit::Nanosecond,
                        WeightSemantics::CpuTimeEstimate,
                    )),
                )
                .expect("同口径不该被拒");
        }
        let tree = builder.build();
        let layout = Layout::compute(&tree, &basis, LayoutOptions::new(600.0)).expect("可布局");
        assert!(layout.accounting.is_conserved());
        assert!(
            layout.rects.iter().all(|rect| rect.width >= 0.0),
            "§8.1：不出现负宽度"
        );
    }

    #[test]
    fn layout_is_byte_identical_for_the_same_input() {
        let (tree, basis) = tree_of(
            &[
                vec!["a", "b", "c"],
                vec!["a", "b", "d"],
                vec!["a", "e"],
                vec!["f", "g"],
            ],
            &[5.0, 3.0, 2.0, 4.0],
        );
        let first = Layout::compute(&tree, &basis, LayoutOptions::new(800.0)).expect("可布局");
        let second = Layout::compute(&tree, &basis, LayoutOptions::new(800.0)).expect("可布局");
        assert_eq!(first.rects, second.rects, "同一输入两次布局必须逐矩形相同");
        assert_eq!(first.accounting, second.accounting);
        assert_eq!(first.warnings, second.warnings);
    }

    #[test]
    fn weight_descending_order_is_stable_for_tied_weights() {
        let (tree, basis) = tree_of(
            &[vec!["a", "z"], vec!["a", "y"], vec!["a", "x"]],
            &[3.0, 3.0, 3.0],
        );
        let layout = Layout::compute(&tree, &basis, LayoutOptions::new(900.0)).expect("可布局");
        let a = tree.nodes[tree.root]
            .children
            .first()
            .copied()
            .expect("有 a");
        let order = tree.sorted_children(a, crate::flame::SortOrder::WeightDescending);
        let labels: Vec<&str> = order
            .iter()
            .map(|id| tree.nodes[*id].display_name.as_str())
            .collect();
        let mut expected = labels.clone();
        expected.sort_unstable();
        assert_eq!(
            labels, expected,
            "并列权重必须落到身份键升序，否则顺序随哈希迭代变化"
        );
        assert_eq!(layout.accounting.root_total, 9.0);
    }

    #[test]
    fn hit_test_returns_the_deepest_covering_rect() {
        let (tree, basis) = tree_of(&[vec!["a", "b"]], &[10.0]);
        let layout = Layout::compute(&tree, &basis, LayoutOptions::new(600.0)).expect("可布局");
        let leaf = layout
            .rects
            .iter()
            .find(|rect| rect.depth == 2 && rect.visible)
            .expect("叶子可见");
        assert_eq!(
            layout.hit_test(leaf.x + 1.0, leaf.y + 1.0),
            Some(leaf.node_id)
        );
    }

    #[test]
    fn viewport_culling_returns_a_stable_subset() {
        let (tree, basis) = tree_of(
            &[vec!["a", "b"], vec!["a", "c"], vec!["a", "d"]],
            &[6.0, 3.0, 1.0],
        );
        let layout = Layout::compute(&tree, &basis, LayoutOptions::new(900.0)).expect("可布局");
        let all = layout.in_viewport((0.0, 900.0));
        assert_eq!(all.len(), layout.visible_rects().len());
        let slice = layout.in_viewport((0.0, 100.0));
        assert!(slice.len() < all.len(), "裁剪后应更少");
        assert!(slice.iter().all(|rect| rect.visible));
    }

    #[test]
    fn geometry_checks_reject_a_hand_broken_rect() {
        let (tree, basis) = tree_of(&[vec!["a", "b"]], &[10.0]);
        let mut layout = Layout::compute(&tree, &basis, LayoutOptions::new(600.0)).expect("可布局");
        assert!(check_geometry(&tree, &layout).is_empty());
        let leaf_depth = 2;
        if let Some(rect) = layout
            .rects
            .iter_mut()
            .find(|rect| rect.depth == leaf_depth)
        {
            rect.width = -1.0;
        }
        assert!(
            !check_geometry(&tree, &layout).is_empty(),
            "负宽度必须被几何校验抓到"
        );
    }

    #[test]
    fn invalid_canvas_and_zero_root_are_refused() {
        let (tree, basis) = tree_of(&[vec!["a"]], &[1.0]);
        assert_eq!(
            Layout::compute(&tree, &basis, LayoutOptions::new(0.0)).err(),
            Some(LayoutError::InvalidCanvasWidth(0.0))
        );
        let empty = FlameTreeBuilder::new(
            RecordingId::new(),
            ProfileType::CpuSampling,
            basis.clone(),
            WeightUnit::Nanosecond,
            WeightSemantics::CpuTimeEstimate,
        )
        .build();
        assert_eq!(
            Layout::compute(&empty, &basis, LayoutOptions::new(600.0)).err(),
            Some(LayoutError::RootTotalIsZero)
        );
    }

    #[test]
    fn disclosure_rows_explain_how_much_was_hidden() {
        let (tree, basis) = tree_of(&[vec!["a", "b", "c"]], &[10.0]);
        let layout = Layout::compute(&tree, &basis, LayoutOptions::new(600.0)).expect("可布局");
        let rows = layout.accounting.disclosure();
        assert!(rows.iter().any(|(key, _)| *key == "AGGREGATED_SELF"));
        assert!(rows
            .iter()
            .any(|(key, value)| *key == "CONSERVED" && value == "true"));
    }
}
