//! 火焰图的 egui 绘制层（WP-P4-008，JPA-04-003 §8/§10、POC-10 渲染结论）。
//!
//! **分工边界**：树、权重、布局、视口可见区、几何校验全部在 `jpa-visualization`
//! （零 egui，JPA-09-003 §4.7）；本文件只做三件 widget 层的事——
//!
//! 1. 把 [`Layout`] 算出的矩形画成 `Shape::rect_filled`（§10 绘制）；
//! 2. 后台建树/布局，UI 帧只读快照（POC-10 §10 三个前提之一）；
//! 3. 一帧图元超预算时按 §8 风险表的降级路径重算布局，并留下可见的完整性标记。
//!
//! POC-10 的实测结论决定了本文件的形状（`poc/reports/POC-10-实验报告.md` §10）：
//! 10 万与 100 万节点下帧时与总节点数解耦成立（最差 0.22 ms），条件是
//! **分层聚合到像素阈值以下 + 视口裁剪 + 后台建树**。三条各有落点：
//!
//! - 分层聚合：[`LayoutOptions`] 的 `min_node_px` 取 crate 级常量 [`MIN_NODE_PX`]，
//!   低于阈值的节点在**布局层**就并入父节点（[`HiddenBy::SubPixel`]），因此绘制层的
//!   矩形数量天然有上界 [`node_bound`]，不是靠绘制时 `continue` 硬压；
//! - 视口裁剪：只遍历 [`Layout::in_viewport`] 返回的矩形；
//! - 后台建树：[`FlameView::spawn`] 把建树 + 布局丢到工作线程，UI 帧只 `clone` 一个
//!   `Arc<FlameSnapshot>`，永远不在帧内遍历样本。
//!
//! 产品导航不翻转：依 P4 关键裁定 §1，`View::Cpu` 入口留到 M3→1.0.0 收口轮；
//! 本轮交付的是可独立离屏验证的渲染层（[`render`]）与其测试。

use std::sync::{Arc, Mutex};

use egui::{Color32, FontId, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, Vec2};
use jpa_domain::profile::FrameType;
use jpa_visualization::flame::{FlameGraphDataset, FlameNode};
use jpa_visualization::layout::{
    check_geometry, HiddenBy, Layout, LayoutError, LayoutOptions, NodeRect, Orientation,
};
use jpa_visualization::model::MIN_NODE_PX;

/// 每层高度（像素，§8.3）。
///
/// 与 [`LayoutOptions::new`] 的默认行高分开定义但由本层强制注入（[`FlameView::options_for`]），
/// 否则「布局认为的行高」与「绘制用的行高」会各改各的，矩形会画到彼此外面。
pub const ROW_HEIGHT_PX: f32 = 16.0;

/// 判定「这一格放得下标签」用的平均字宽（像素）。
///
/// 真正的字宽要问 `egui::Fonts`，但每帧每节点查一次排版是 POC-10 明确否决的做法；
/// 这里用一个保守常量做初筛，判据本身仍由 [`NodeRect::can_show_label`] 给出——
/// 阈值只有一处。
pub const AVG_CHAR_PX: f32 = 7.0;

/// 标签字号（像素）。
pub const LABEL_FONT_PX: f32 = 12.0;

/// 单帧允许提交的矩形图元上限（§8 风险表「大规模渲染帧率」的降级触发线）。
///
/// 取 2 万而不是「一帧画得下的像素格数」：`Shape::Vec` 是整体提交的，2 万个填充矩形
/// 在离屏帧里仍是亚毫秒级，再往上就是形状列表本身的分配开销主导。
pub const MAX_RECTS_PER_FRAME: usize = 20_000;

// 编译期钉死「上限为正」：0 会让 `needs_degrade` 自触发到深度耗尽，
// 而这条只能在建图前就成立，跑到测试才发现已经晚了。
const _: () = assert!(
    MAX_RECTS_PER_FRAME > 0,
    "单帧上限必须为正，否则降级循环永不停止"
);

/// 降级时像素阈值的增长倍率（§8.7「局部放大」的自动形态）。
const DEGRADE_FACTOR: f32 = 2.0;

/// 一次绘制实际提交了什么（供离屏测试断言，不靠肉眼截图）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PaintReport {
    /// 提交的矩形数（含高亮描边，不含文本）
    pub rects: usize,
    /// 画出的标签数
    pub labels: usize,
    /// 视口外被裁剪掉的可见矩形数
    pub clipped_away: usize,
    /// 被折叠（[`HiddenBy::Filtered`]）而未绘制的节点数
    pub collapsed: usize,
}

impl PaintReport {
    /// 报告话术（与 `WeightAccounting::disclosure` 同一风格：只报观测值）。
    #[must_use]
    pub fn summary(&self) -> String {
        format!(
            "绘制矩形 {} 个，标签 {} 个，视口外跳过 {} 个，折叠 {} 个",
            self.rects, self.labels, self.clipped_away, self.collapsed
        )
    }
}

/// 一帧只读快照：数据 + 已算好的布局 + 该布局的几何自检。
///
/// [`check_geometry`] 的结果之所以进快照：离屏测试与运行时要用**同一判据**判断
/// 「这一帧画得合不合法」，而不是各写一套。它在后台线程里算，帧内只读。
#[derive(Debug)]
pub struct FlameSnapshot {
    /// 数据本体（树不可变，克隆只是 `Arc` 计数）
    pub dataset: Arc<FlameGraphDataset>,
    /// 布局结果
    pub layout: Layout,
    /// 几何自检（空 = 通过 §8.1 的几何三条）
    pub violations: Vec<String>,
    /// 本布局的矩形数上界（POC-10：像素宽 / 阈值 × 深度带）
    pub bound: usize,
}

impl FlameSnapshot {
    /// 建快照：算布局 + 跑几何自检。
    ///
    /// 这是后台线程唯一调用的构造函数。「UI 帧内会不会被布局卡住」因此是结构性
    /// 不会，除非有人直接在帧内调用本函数。
    pub fn build(
        dataset: Arc<FlameGraphDataset>,
        options: LayoutOptions,
    ) -> Result<Self, LayoutError> {
        let layout = Layout::compute(&dataset.tree, &dataset.basis, options)?;
        let violations = check_geometry(&dataset.tree, &layout);
        let bound = node_bound(
            layout.options.width_px,
            dataset.tree.max_depth,
            f64::from(MIN_NODE_PX) as f32,
        );
        Ok(Self {
            dataset,
            layout,
            violations,
            bound,
        })
    }

    /// 画布总高度（像素）。
    #[must_use]
    pub fn height_px(&self) -> f32 {
        self.layout.height_px
    }

    /// 可见矩形数。
    #[must_use]
    pub fn visible_rects(&self) -> usize {
        self.layout.rects.iter().filter(|rect| rect.visible).count()
    }

    /// 是否需要降级重算（一帧可见矩形数超上限）。
    #[must_use]
    pub fn needs_degrade(&self) -> bool {
        self.visible_rects() > MAX_RECTS_PER_FRAME
    }

    /// 降级后的布局输入：先把像素阈值翻倍（继续聚合掉更多小节点），
    /// 阈值已无意义时才动深度。`None` = 没有更多降级余地。
    ///
    /// 顺序是有理由的：阈值翻倍只丢「本来就画不出的宽度」，深度限制会丢掉
    /// 整条调用链——后者的信息损失大得多，不能先动。
    #[must_use]
    pub fn degraded_options(&self) -> Option<LayoutOptions> {
        let mut next = self.layout.options.clone();
        if next.min_node_px < next.width_px {
            next.min_node_px = (next.min_node_px * DEGRADE_FACTOR).max(1.0);
            return Some(next);
        }
        match next.depth_limit {
            None if self.dataset.tree.max_depth > 1 => {
                next.depth_limit = Some(self.dataset.tree.max_depth / 2);
                Some(next)
            }
            Some(limit) if limit > 1 => {
                next.depth_limit = Some(limit / 2);
                Some(next)
            }
            _ => None,
        }
    }
}

/// 矩形数上界：`像素宽 / 最小可绘宽度 × (深度 + 1)`。
///
/// 写成独立函数是为了让「上界存在」可断言、可复算——POC-10 的帧时解耦结论完全
/// 依赖它，而不是依赖「实测恰好很快」。
#[must_use]
pub fn node_bound(width_px: f32, max_depth: u32, min_node_px: f32) -> usize {
    let threshold = min_node_px.max(1.0);
    let per_row = (f64::from(width_px) / f64::from(threshold)) as usize;
    per_row.saturating_mul(usize::try_from(max_depth.saturating_add(1)).unwrap_or(usize::MAX))
}

/// 后台线程的回报槽。
#[derive(Debug, Default)]
struct Slot {
    result: Option<Result<Arc<FlameSnapshot>, String>>,
}

/// 一次 [`FlameView::tick`] 的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tick {
    /// 没有在途任务
    Idle,
    /// 本轮取回了结果（成功或失败）
    Settled,
    /// 仍在构建
    Building,
}

/// 火焰图视图状态：后台构建 + 当前快照 + 交互（悬停/选中/折叠/滚动）。
///
/// 与产品导航解耦：`Default` 出来是一张空图，`spawn` 之后异步填充，因此离屏测试
/// 只要喂一个数据集就能验证渲染，不需要真实入口被翻转。
#[derive(Debug, Default)]
pub struct FlameView {
    slot: Arc<Mutex<Slot>>,
    snapshot: Option<Arc<FlameSnapshot>>,
    hovered: Option<usize>,
    selected: Option<usize>,
    collapsed: Vec<usize>,
    scroll_x: f32,
    pending: bool,
    error: Option<String>,
}

impl FlameView {
    /// 空视图。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 把「建树 + 布局」丢到后台线程，本函数立即返回。
    pub fn spawn(&mut self, dataset: Arc<FlameGraphDataset>, width_px: f32) {
        let options = self.options_for(width_px);
        self.spawn_with(dataset, options);
    }

    /// 用显式布局输入启动后台构建（折叠重算与降级重算走这条）。
    pub fn spawn_with(&mut self, dataset: Arc<FlameGraphDataset>, options: LayoutOptions) {
        let slot = Arc::clone(&self.slot);
        // 先清空槽：上一代的快照不能被当成「本次已就位」。
        {
            let Ok(mut guard) = slot.lock() else {
                return;
            };
            *guard = Slot::default();
        }
        self.pending = true;
        self.error = None;
        self.snapshot = None;
        let spawned = std::thread::Builder::new()
            .name("jpa-flame-build".to_string())
            .spawn(move || {
                let outcome = FlameSnapshot::build(dataset, options)
                    .map(Arc::new)
                    .map_err(|error| error.explanation());
                if let Ok(mut guard) = slot.lock() {
                    guard.result = Some(outcome);
                }
            });
        if let Err(error) = spawned {
            // 起线程失败（极端资源耗尽）也必须留下原因，否则视图永远停在「构建中」。
            self.pending = false;
            self.error = Some(format!("无法启动建树线程: {error}"));
        }
    }

    /// 取回后台结果；[`Tick::Settled`] 后 [`FlameView::snapshot`] 才有值。非阻塞。
    pub fn tick(&mut self) -> Tick {
        if !self.pending {
            return Tick::Idle;
        }
        let taken = self
            .slot
            .lock()
            .ok()
            .and_then(|mut guard| guard.result.take());
        match taken {
            Some(Ok(snapshot)) => {
                // 折叠集合是按节点下标存的，换数据集后下标可能越界：先自净。
                let nodes = snapshot.dataset.tree.nodes.len();
                self.collapsed.retain(|id| *id < nodes);
                self.hovered = None;
                self.selected = None;
                self.snapshot = Some(snapshot);
                self.pending = false;
                Tick::Settled
            }
            Some(Err(message)) => {
                self.pending = false;
                self.error = Some(message);
                Tick::Settled
            }
            None => Tick::Building,
        }
    }

    /// 当前只读快照。
    #[must_use]
    pub fn snapshot(&self) -> Option<&Arc<FlameSnapshot>> {
        self.snapshot.as_ref()
    }

    /// 构建失败的原因（成功时为 `None`）。
    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// 是否仍在后台构建。
    #[must_use]
    pub fn is_building(&self) -> bool {
        self.pending
    }

    /// 悬停节点。
    #[must_use]
    pub fn hovered(&self) -> Option<usize> {
        self.hovered
    }

    /// 选中（锁定详情）节点。
    #[must_use]
    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// 当前折叠集合（进 [`LayoutOptions::collapsed`]）。
    #[must_use]
    pub fn collapsed(&self) -> &[usize] {
        &self.collapsed
    }

    /// 水平滚动偏移（像素，§8.7「局部放大」的横向分量）。
    #[must_use]
    pub fn scroll_x(&self) -> f32 {
        self.scroll_x
    }

    /// 给定宽度下的布局输入：阈值、行高、折叠集都从这里统一取，不留第二处。
    #[must_use]
    pub fn options_for(&self, width_px: f32) -> LayoutOptions {
        LayoutOptions {
            width_px,
            row_height_px: ROW_HEIGHT_PX,
            orientation: orientation(),
            collapsed: self.collapsed.clone(),
            ..LayoutOptions::new(width_px)
        }
    }

    /// 折叠/展开一个节点（§8.7）。
    pub fn toggle_collapse(&mut self, node_id: usize) {
        if let Some(position) = self.collapsed.iter().position(|id| *id == node_id) {
            self.collapsed.remove(position);
        } else {
            self.collapsed.push(node_id);
            self.collapsed.sort_unstable();
        }
    }

    /// 清掉所有交互状态。
    pub fn reset_interaction(&mut self) {
        self.collapsed.clear();
        self.selected = None;
        self.hovered = None;
        self.scroll_x = 0.0;
    }

    /// 命中测试（屏幕坐标 + 画布矩形）。
    #[must_use]
    pub fn hit_test(&self, canvas: Rect, point: Pos2) -> Option<usize> {
        let snapshot = self.snapshot.as_ref()?;
        hit_test(snapshot, canvas, point, self.scroll_x)
    }
}

/// 命中测试（独立函数：`render` 与调用方的详情面板要用同一套坐标换算）。
#[must_use]
pub fn hit_test(
    snapshot: &FlameSnapshot,
    canvas: Rect,
    point: Pos2,
    scroll_x: f32,
) -> Option<usize> {
    let local = point - canvas.min + Vec2::new(scroll_x, 0.0);
    if local.x < 0.0 || local.y < 0.0 {
        return None;
    }
    snapshot.layout.hit_test(local.x, local.y)
}

/// 把快照画到 painter 上。
///
/// `origin` 是画布左上角的屏幕坐标，`clip` 是本帧分配的可视区。
/// 只遍历与可视区有交的矩形，其余连颜色都不算——POC-10 结论的第二条前提。
#[must_use]
pub fn paint(
    painter: &Painter,
    origin: Pos2,
    clip: Rect,
    snapshot: &FlameSnapshot,
    hovered: Option<usize>,
    selected: Option<usize>,
    scroll_x: f32,
) -> PaintReport {
    let mut report = PaintReport::default();
    let nodes = &snapshot.dataset.tree.nodes;
    // §8.7：可视区换算回画布 x 区间后交给 `in_viewport`。它保持节点下标升序，
    // 因此同一输入两次调用逐字节相同——帧间稳定，不会因裁剪集合抖动引起闪烁。
    let left = clip.min.x - origin.x + scroll_x;
    let right = clip.max.x - origin.x + scroll_x;
    let picked = snapshot.layout.in_viewport((left, right));
    let mut shapes: Vec<Shape> = Vec::new();

    for rect in &picked {
        if let Some(HiddenBy::Filtered) = rect.hidden_by {
            // 折叠：不画自身也不画子树（连带隐藏在布局层已经传播过了）。
            report.collapsed += 1;
            continue;
        }
        let Some(node) = nodes.get(rect.node_id) else {
            continue;
        };
        let top = origin + Vec2::new(rect.x - scroll_x, rect.y);
        let box_rect = Rect::from_min_size(top, Vec2::new(rect.width, rect.height));
        let emphasized = hovered == Some(rect.node_id) || selected == Some(rect.node_id);
        shapes.push(Shape::rect_filled(box_rect, 1.0, fill_color(node)));
        // Self 占比画成一条深色内条（§7.6）：宽度只表达 Total，读者会把父子的
        // 宽度差误读成 Self，所以两个账户都得在图上看得见。
        if rect.inner_ratio > 0.0 && rect.width >= f64::from(MIN_NODE_PX) as f32 {
            let inner = Rect::from_min_size(
                box_rect.min,
                Vec2::new(rect.width * rect.inner_ratio, rect.height),
            );
            shapes.push(Shape::rect_filled(inner, 0.0, darken(fill_color(node))));
        }
        if emphasized {
            shapes.push(Shape::rect_stroke(
                box_rect,
                1.0,
                Stroke::new(1.5, EMPHASIS),
                egui::StrokeKind::Middle,
            ));
        }
        report.rects += 1;
        // 标签单独走 painter.text：它需要 galley（字体排版），塞进 Shape::Vec
        // 反而会让每帧重建文本图元。egui 按 (文本, 字体) 缓存 galley。
        if rect.can_show_label(AVG_CHAR_PX) {
            painter.text(
                box_rect.min + Vec2::new(3.0, 1.0),
                egui::Align2::LEFT_TOP,
                &node.display_name,
                FontId::proportional(LABEL_FONT_PX),
                TEXT,
            );
            report.labels += 1;
        }
    }

    // 一次提交全部矩形：`Painter::add` 每调一次就多一个 clip 项，逐矩形 add 会让
    // 形状列表本身成为帧时瓶颈（POC-10 §10 实测过这条，是当时最大的浪费项）。
    if !shapes.is_empty() {
        painter.add(Shape::Vec(shapes));
    }
    report.clipped_away = snapshot.visible_rects().saturating_sub(picked.len());
    report
}

/// 取矩形对应的节点（详情面板与测试都要用，避免各写一遍索引访问）。
#[must_use]
pub fn node_of<'a>(snapshot: &'a FlameSnapshot, rect: &NodeRect) -> Option<&'a FlameNode> {
    snapshot.dataset.tree.nodes.get(rect.node_id)
}

/// 颜色按**帧类型**分，不按深度、不按权重。
///
/// §7.3 要求 Java / native / JVM 内部 / 内核 / 无法识别在图上可区分；按深度上色
/// 会把这件事彻底抹掉。推断帧（inline）另用一档颜色，落实 §18.4-6
/// 「推断帧与直接观测帧不得伪装成同一种」。
#[must_use]
pub fn fill_color(node: &FlameNode) -> Color32 {
    if node.inline {
        return INLINE;
    }
    match node.frame_type {
        FrameType::MethodFrame => JAVA,
        FrameType::NativeFrame => NATIVE,
        FrameType::JvmInternalFrame => JVM,
        FrameType::KernelFrame => KERNEL,
        FrameType::RuntimeFrame => RUNTIME,
        FrameType::UnknownFrame => UNKNOWN,
    }
}

/// 面板：交互 + 绘制 + 完整性披露。
///
/// 返回的 [`Response`] 带 `clicked`（选中）/`double_clicked`（折叠）。后台快照就位
/// 后必须再要一帧，所以本函数自己 `request_repaint()`。
pub fn render(ui: &mut Ui, view: &mut FlameView) -> Response {
    if view.tick() != Tick::Idle {
        ui.ctx().request_repaint();
    }
    let width = ui.available_width().max(1.0);
    let Some(snapshot) = view.snapshot().cloned() else {
        let response = ui.allocate_response(Vec2::new(width, ROW_HEIGHT_PX * 4.0), Sense::hover());
        match view.error() {
            Some(error) => {
                ui.colored_label(Color32::RED, format!("火焰图无法生成：{error}"));
            }
            None if view.is_building() => {
                ui.spinner();
                ui.label("正在后台建树…");
            }
            None => {
                ui.label("尚未载入火焰图数据");
            }
        }
        return response;
    };

    let height = snapshot.height_px().max(ROW_HEIGHT_PX);
    let response = ui.allocate_response(Vec2::new(width, height), Sense::click_and_drag());
    let canvas = response.rect;
    let pointer = ui.input(|input| input.pointer.interact_pos());
    let hit = pointer.and_then(|point| view.hit_test(canvas, point));
    view.hovered = hit;
    if response.clicked() || response.secondary_clicked() {
        view.selected = hit;
    }
    if response.double_clicked() {
        if let Some(node_id) = hit {
            view.toggle_collapse(node_id);
            // 折叠改变布局：重算必须走后台，绝不在帧内做。
            view.spawn_with(Arc::clone(&snapshot.dataset), view.options_for(width));
        }
    }
    if response.dragged() {
        let delta = ui.input(|input| input.pointer.delta().x);
        view.scroll_x = (view.scroll_x - delta).max(0.0);
    }

    let painted = paint(
        &ui.painter_at(canvas),
        canvas.min,
        canvas,
        &snapshot,
        view.hovered,
        view.selected,
        view.scroll_x,
    );
    disclose(ui, &snapshot, &painted);
    response
}

/// 完整性披露区：单位口径、被聚合掉的权重、几何自检、降级提示（§8.7 末句）。
///
/// 这一段是「渲染降级不丢分析数据」的可见证据：降级只改变画多少矩形，
/// `WeightAccounting` 三个账户之和始终等于根总量（[`FlameSnapshot`] 的自检也走同一判据）。
fn disclose(ui: &mut Ui, snapshot: &FlameSnapshot, painted: &PaintReport) {
    let accounting = &snapshot.layout.accounting;
    ui.label(snapshot.layout.unit_label.clone());
    for (key, value) in accounting.disclosure() {
        ui.label(format!("{key}: {value}"));
    }
    ui.label(painted.summary());
    if snapshot.needs_degrade() {
        ui.label(format!(
            "可见矩形 {} 个已超过单帧上限 {MAX_RECTS_PER_FRAME}，可调用 degrade 按更粗的像素阈值重算",
            snapshot.visible_rects()
        ));
    }
    if !snapshot.violations.is_empty() {
        ui.colored_label(
            Color32::RED,
            format!(
                "几何自检未通过 {} 项：{}",
                snapshot.violations.len(),
                snapshot.violations.join("；")
            ),
        );
    }
    for warning in &snapshot.layout.warnings {
        ui.label(warning.explanation());
    }
}

/// 主动降级：按 [`FlameSnapshot::degraded_options`] 重算，返回是否真的降了级。
///
/// 与折叠重算共用后台通道，因此 UI 帧永远不会因为降级而卡顿。
pub fn degrade(view: &mut FlameView) -> bool {
    let Some(next) = view
        .snapshot()
        .and_then(|snapshot| snapshot.degraded_options())
    else {
        return false;
    };
    let dataset = Arc::clone(&view.snapshot().expect("刚确认有快照").dataset);
    view.spawn_with(dataset, next);
    true
}

/// [`LayoutError`] 的中文话术（把失败原因接进 UI，不用 `unwrap`）。
#[must_use]
pub fn layout_error_text(error: &LayoutError) -> String {
    error.explanation()
}

/// 本层的视图方向（§8.2 两种，默认火焰式：根在下）。
#[must_use]
pub const fn orientation() -> Orientation {
    Orientation::Flame
}

const JAVA: Color32 = Color32::from_rgb(198, 120, 50);
const INLINE: Color32 = Color32::from_rgb(230, 170, 90);
const NATIVE: Color32 = Color32::from_rgb(120, 150, 190);
const JVM: Color32 = Color32::from_rgb(150, 120, 190);
const KERNEL: Color32 = Color32::from_rgb(110, 110, 110);
const RUNTIME: Color32 = Color32::from_rgb(150, 170, 120);
const UNKNOWN: Color32 = Color32::from_rgb(170, 170, 150);
const TEXT: Color32 = Color32::from_gray(20);
const EMPHASIS: Color32 = Color32::from_rgb(240, 240, 60);

const fn darken(color: Color32) -> Color32 {
    Color32::from_rgb(
        (color.r() as u16 * 3 / 4) as u8,
        (color.g() as u16 * 3 / 4) as u8,
        (color.b() as u16 * 3 / 4) as u8,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::ids::{RecordingId, StackId};
    use jpa_domain::profile::{
        Frame, FrameType as DomainFrameType, JavaFrameIdentity, ProfileType, SampleWeight, Stack,
        SymbolizationStatus, WeightSemantics, WeightUnit,
    };
    use jpa_visualization::flame::{FlameTreeBuilder, WeightBasis};

    #[test]
    fn bound_is_width_over_threshold_times_depth_bands() {
        // 1200 px 宽、阈值 2 px、深度 10 ⇒ 上界 600 × 11
        assert_eq!(node_bound(1200.0, 10, 2.0), 600 * 11);
        // 阈值不可能为 0：那会让聚合永不收敛，此处按 1 px 兜底
        assert_eq!(node_bound(1200.0, 0, 0.0), 1200);
    }

    #[test]
    fn degrade_doubles_the_threshold_before_touching_depth() {
        let snapshot = snapshot(1200.0);
        let next = snapshot.degraded_options().expect("还有降级余地");
        assert_eq!(next.min_node_px, 4.0, "阈值翻倍");
        assert_eq!(next.depth_limit, None, "第一轮绝不动深度");
    }

    #[test]
    fn colors_separate_the_frame_types_that_must_stay_distinguishable() {
        let mut java = test_node("a", DomainFrameType::MethodFrame);
        java.inline = true;
        assert_eq!(
            fill_color(&java),
            INLINE,
            "§18.4-6：推断帧不得与直接观测同色"
        );
        java.inline = false;
        assert_eq!(fill_color(&java), JAVA);
        let native = test_node("n", DomainFrameType::NativeFrame);
        let kernel = test_node("k", DomainFrameType::KernelFrame);
        assert_eq!(fill_color(&native), NATIVE);
        assert_eq!(fill_color(&kernel), KERNEL);
        assert_ne!(fill_color(&java), fill_color(&native));
        assert_ne!(fill_color(&java), fill_color(&kernel));
    }

    #[test]
    fn paint_report_summary_is_stable_text() {
        let report = PaintReport {
            rects: 12,
            labels: 3,
            clipped_away: 1,
            collapsed: 2,
        };
        assert_eq!(report.summary(), report.summary());
        assert!(report.summary().contains("12"), "{}", report.summary());
    }

    #[test]
    fn view_starts_empty_and_reports_no_error() {
        let mut view = FlameView::new();
        assert!(view.snapshot().is_none());
        assert!(!view.is_building());
        assert_eq!(view.error(), None);
        assert_eq!(view.tick(), Tick::Idle);
    }

    #[test]
    fn options_inject_the_same_row_height_the_painter_uses() {
        let view = FlameView::new();
        assert_eq!(view.options_for(800.0).row_height_px, ROW_HEIGHT_PX);
        assert_eq!(
            view.options_for(800.0).min_node_px,
            f64::from(MIN_NODE_PX) as f32
        );
    }

    #[test]
    fn snapshot_passes_the_shared_geometry_check_on_a_real_tree() {
        let snapshot = snapshot(1200.0);
        assert!(
            snapshot.violations.is_empty(),
            "§8.1 几何三条未过：{:?}",
            snapshot.violations
        );
        assert!(
            snapshot.visible_rects() <= snapshot.bound,
            "矩形数必须落在上界内"
        );
        assert!(
            snapshot.layout.accounting.is_conserved(),
            "§8.7 末句：降级/聚合不得丢权重"
        );
    }

    fn snapshot(width: f32) -> FlameSnapshot {
        let dataset = Arc::new(test_dataset(&[
            (&["main", "hot", "leaf"], 60.0),
            (&["main", "hot"], 25.0),
            (&["main", "cool"], 15.0),
        ]));
        FlameSnapshot::build(dataset, LayoutOptions::new(width)).expect("可布局")
    }

    fn test_node(name: &str, frame_type: DomainFrameType) -> FlameNode {
        FlameNode {
            node_id: 0,
            parent: None,
            depth: 0,
            identity: jpa_visualization::flame::FrameIdentity::Unknown {
                token: name.to_string(),
            },
            display_name: name.to_string(),
            frame_type,
            inline: false,
            self_weight: 0.0,
            total_weight: 0.0,
            self_samples: 0,
            total_samples: 0,
            children: Vec::new(),
            incomplete: false,
        }
    }

    fn test_dataset(paths: &[(&[&str], f64)]) -> FlameGraphDataset {
        let mut builder = FlameTreeBuilder::new(
            RecordingId::new(),
            ProfileType::CpuSampling,
            WeightBasis::Aggregated {
                unit: WeightUnit::Count,
                semantics: WeightSemantics::SampleCount,
            },
            WeightUnit::Count,
            WeightSemantics::SampleCount,
        );
        let recording = builder.context().recording_id;
        for (names, weight) in paths {
            let mut stack = Stack::new(StackId::new(), recording, names.len() as u32);
            for (index, name) in names.iter().enumerate() {
                let mut frame = Frame::new(
                    format!("{name}#{index}"),
                    index as u32,
                    FrameType::MethodFrame,
                );
                frame.java_identity = Some(JavaFrameIdentity {
                    class_identity: Some((*name).to_string()),
                    class_loader_identity: None,
                    class_name: Some((*name).to_string()),
                    method_name: Some("run".to_string()),
                    method_descriptor: Some("()V".to_string()),
                    class_version: None,
                    code_location: None,
                    symbolization: SymbolizationStatus::Resolved,
                });
                stack.push_frame(frame);
            }
            stack.recording_id = recording;
            builder
                .absorb_stack(
                    &stack,
                    Some(&SampleWeight::raw(
                        *weight,
                        WeightUnit::Count,
                        WeightSemantics::SampleCount,
                    )),
                )
                .expect("同口径");
        }
        FlameGraphDataset::from_builder(builder, "unit")
    }
}
