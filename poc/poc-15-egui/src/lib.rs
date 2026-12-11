//! POC-15：egui 大数据可视化验证（`JPA-09-004` §18）。
//!
//! **不弹真实窗口**：沿用 `crates/app-desktop` 已验证的离屏路径
//! `egui::Context::run_ui(RawInput, ..)`，因此这里既不需要窗口系统也不需要 GPU，
//! 但走的是与真实产品完全相同的帧循环（同一 egui 0.37 版本、同一排版与
//! 图元产出路径），所以「帧时 / 图元数 / 内存」三项数据是有意义的。
//!
//! 范围（按 P3 计划）：只验 §18.2 中与 P3 相关的**四页**——
//! JVM Overview / Timeline / Thread List / GC；Flame Graph、Trace Waterfall、
//! Object Graph、Dominator Tree、Performance Findings 属 P4/P5，本轮**标注未验**，
//! 不假装通过。技术项验 §18.4 九项里的四项：Virtualization、Viewport Filtering、
//! Background Computation、Selection Model；其余五项（Lazy Loading、
//! Incremental Rendering、Interaction State、Graph Layout、Cache）标 NOT_RUN。
//!
//! 模块划分：
//! - [`trace`]　运行期调用图探针：帧内是否触碰分析函数、读了多少行
//! - [`data`]　视图数据模型（纯数据，无 UI）与**分析函数**（被探针标记）
//! - [`store`]　分页数据源：只能按窗口取行，越界即计为全量读取
//! - [`state`]　视图状态（与数据分离）+ 选择模型（跨过滤/排序/滚动保持稳定）
//! - [`pages`]　四个页面的渲染函数（只读 store + 写 state）
//! - [`harness`]　离屏帧循环、帧时/图元/内存采样、后台任务并发
//! - [`report`]　§18.5 五条件的 JSON 与 console 同源输出

pub mod data;
pub mod harness;
pub mod pages;
pub mod report;
pub mod state;
pub mod store;
pub mod trace;

/// 剥掉用户主目录，证据文件不留个人路径。
pub fn redact(s: &str) -> String {
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() => s.replace(&home, "$HOME"),
        _ => s.to_string(),
    }
}

/// 实验规模档位（§18.3「数十万级时间线事件」是目标，这里取三档看趋势）。
pub const SIZES: [(&str, usize); 3] = [("10万", 100_000), ("50万", 500_000), ("100万", 1_000_000)];

/// 视口与布局常量（与页面实现共用，避免测试与实现各写一套）。
pub const ROW_HEIGHT: f32 = 20.0;
pub const VIEWPORT_H: f32 = 600.0;
pub const SCREEN: (f32, f32) = (1440.0, 900.0);

/// 单帧允许读取的最大行数上限（= 视口可见行 × 2 的余量）。
///
/// 这是 §18.5 第 1/2 条的**可证伪**判据：一旦页面改成全量遍历，
/// 读行数会跳到十万级，这里立刻红。
pub fn row_budget() -> usize {
    ((VIEWPORT_H / ROW_HEIGHT).ceil() as usize + 4) * 2
}
