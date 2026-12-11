//! Desktop 产品入口的可见接口（JPA-06-001、WP-P1-010）。
//!
//! 拆成 lib + bin 的原因：`tests/parity.rs` 与 `tests/offscreen.rs` 需要在
//! 不创建真实窗口的前提下复用根组件与 UseCase 调用路径；`main.rs` 只保留
//! 一句 `eframe::run_native` 的启动代码，因此自动化测试永远不会弹出窗口。
//!
//! 依赖边界：本 Crate 允许 `eframe`，但业务判定必须留在 `jpa-application`
//! （JPA-09-003 §5.3），由 `architecture_guard.rs` 守护。

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod app;
pub mod events;
pub mod flame;
pub mod nav;
pub mod pages;
pub mod views;

pub use app::{DesktopApp, DEFAULT_DEMO_CPU_BUSY_MS, DEFAULT_DEMO_NAME};
pub use events::{EguiProgressSink, EventBus, QueuedEvent, EVENT_QUEUE_CAPACITY};
pub use nav::View;
pub use pages::{anchor, PageData, Section};

use eframe::NativeOptions;

/// 窗口标题。
pub const APP_TITLE: &str = "JPA";

/// 启动真实窗口。仅 `jpa-desktop` 二进制显式运行时调用。
pub fn run() -> eframe::Result<()> {
    let options = NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1080.0, 720.0])
            .with_min_inner_size([720.0, 480.0])
            .with_title(APP_TITLE),
        ..NativeOptions::default()
    };
    eframe::run_native(
        APP_TITLE,
        options,
        Box::new(|_cc| Ok(Box::new(DesktopApp::default()))),
    )
}

/// 离屏渲染一帧，返回 egui 的绘制图元数量。
///
/// 这是 `tests/offscreen.rs` 的断言入口：不需要窗口系统、不需要 GPU，
/// 也能证明视图代码在真实 egui 帧循环里可以完整跑通。
pub fn render_offscreen(app: &mut DesktopApp, input: egui::RawInput) -> OffscreenFrame {
    let ctx = egui::Context::default();
    render_frame(app, &ctx, input);
    OffscreenFrame {
        shapes: app.last_frame_shapes,
        rects: app.nav_rects.clone(),
        text: app.rendered_text.clone(),
    }
}

/// 用给定 `Context` 跑完整一帧，并把「egui 真正排版出来的文本」回写到 app。
///
/// 单独抽出是为了让 `render_offscreen`（每次新建 Context）与需要跨帧保留
/// 命中状态的测试（同一个 Context 连跑预热/按下/松开三帧）共用同一套收尾动作。
pub fn render_frame(app: &mut DesktopApp, ctx: &egui::Context, input: egui::RawInput) -> usize {
    let mut output = ctx.run_ui(input, |ui| app.render(ui));
    let shapes = output.shapes.len();
    app.last_frame_shapes = shapes;
    // 断言口径取自绘制结果而非自报清单：只有进入本帧 galley 的文本才算真画出来了。
    app.rendered_text = collect_frame_text(&output);
    // egui 0.37 要求每一帧的纹理增量必须被消费；离屏模式没有渲染器，显式清空。
    output.textures_delta.clear();
    shapes
}

/// 递归提取一帧输出里全部文本图元的实际排版内容。
pub fn collect_frame_text(output: &egui::FullOutput) -> Vec<String> {
    let mut texts = Vec::with_capacity(output.shapes.len());
    for clipped in &output.shapes {
        collect_shape_text(&clipped.shape, &mut texts);
    }
    texts
}

fn collect_shape_text(shape: &egui::Shape, out: &mut Vec<String>) {
    match shape {
        egui::Shape::Text(text) => out.push(text.galley.text().to_string()),
        egui::Shape::Vec(children) => {
            for child in children {
                collect_shape_text(child, out);
            }
        }
        _ => {}
    }
}

/// 一帧离屏渲染的可断言结果。
#[derive(Debug, Clone)]
pub struct OffscreenFrame {
    /// 生成的绘制图元数量
    pub shapes: usize,
    /// 导航项命中区（标签 -> 矩形）
    pub rects: Vec<(String, egui::Rect)>,
    /// 帧内提交给 egui 的全部文本（断言口径：每页职责句、取数出口清单、
    /// 区块标题与空态披露是否**真的被排版出来**，而不是只存在于代码里）
    pub text: Vec<String>,
}

impl eframe::App for DesktopApp {
    /// eframe 0.37 把原来的 `update(ctx, frame)` 改成了 `ui(&mut Ui, &mut Frame)`：
    /// 根 `Ui` 由框架提供，面板往 `Ui` 上挂。登记差异见交付物清单 §偏差。
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.render(ui);
    }
}

/// 构造一帧离屏输入：固定屏幕尺寸，便于断言布局稳定。
pub fn offscreen_input(width: f32, height: f32) -> egui::RawInput {
    egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_max(
            egui::Pos2::ZERO,
            egui::pos2(width, height),
        )),
        ..egui::RawInput::default()
    }
}
