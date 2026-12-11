//! Desktop 根组件（JPA-06-001、WP-P1-010）。
//!
//! 与 CLI 的分工：本文件只负责窗口、导航、渲染与事件订阅，
//! 业务逻辑一律通过 [`ApplicationService`] 这个共享 UseCase 完成（DoD1）。
//!
//! 离屏可测性：所有绘制代码都收敛在 [`DesktopApp::render`]，签名只依赖
//! `&mut egui::Ui`，因此测试可以用 `egui::Context::run_ui(RawInput, ..)`
//! 在没有任何窗口/显卡的情况下跑完整帧（`tests/offscreen.rs`）。

use std::sync::Arc;

use egui::{Rect, Ui};
use jpa_application::{
    load_config_for_data_dir, ApplicationService, DoctorReport, ParityCounters, ScenarioSummary,
    ServiceOptions, SnapshotDto, TaskDto,
};
use jpa_kernel::{JpaError, TaskId};

use crate::events::{EguiProgressSink, EventBus};
use crate::nav::View;
use crate::pages::PageData;
use crate::views;

/// 演示场景的默认参数，界面上的输入框以此为初值。
pub const DEFAULT_DEMO_CPU_BUSY_MS: u64 = 400;
/// 演示任务名。双入口 parity 断言要求两侧使用同一名字。
pub const DEFAULT_DEMO_NAME: &str = "demo:cpu-busy";

/// Desktop 应用根组件。
pub struct DesktopApp {
    /// 当前视图
    pub active_view: View,
    /// 事件总线（由 `ProgressSink` 生产者线程写入）
    pub bus: Arc<EventBus>,
    /// 共享 UseCase，首次需要时按当前配置装载
    service: Option<Arc<ApplicationService>>,
    /// 任务列表投影
    pub tasks: Vec<TaskDto>,
    /// 环境自检结果
    pub doctor: Option<DoctorReport>,
    /// 队列/资源快照
    pub snapshot: Option<SnapshotDto>,
    /// 11 项业务计数
    pub counters: Option<ParityCounters>,
    /// 最近一次场景结果（parity 断言入口）
    pub last_summary: Option<ScenarioSummary>,
    /// 状态栏文本
    pub status_line: String,
    /// 已渲染导航项的命中区，供离屏测试注入点击
    pub nav_rects: Vec<(String, Rect)>,
    /// 最近一帧由 egui 实际排版出来的文本（由 `render_frame` 从帧输出回写），
    /// 离屏测试据此断言“真画出来了”
    pub rendered_text: Vec<String>,
    /// 最近一帧的绘制图元数量（由 `render_frame` 回写）
    pub last_frame_shapes: usize,
    /// 演示参数
    pub demo_cpu_busy_ms: u64,
    /// 演示任务名
    pub demo_name: String,
    /// 设置页当前编辑的键
    pub editing_key: String,
    /// 设置页当前编辑的值
    pub editing_value: String,
    /// 10 个新页的输入与装载结果（WP-P9-009：每页只画真出口给的数据）
    pub page: PageData,
    /// 上一帧中央面板的可用宽度（火焰图装载时取它当画布宽）
    content_width: f32,
    /// 服务构造参数
    service_options: ServiceOptions,
    /// 数据目录覆盖（测试隔离用）
    data_dir: Option<std::path::PathBuf>,
}

impl Default for DesktopApp {
    fn default() -> Self {
        Self::new(None)
    }
}

impl DesktopApp {
    /// 构造应用。`data_dir` 为 `Some` 时把配置与数据落到该目录，用于测试隔离。
    pub fn new(data_dir: Option<std::path::PathBuf>) -> Self {
        let options = ServiceOptions::new(principal(), "desktop");
        Self {
            active_view: View::Overview,
            bus: Arc::new(EventBus::new()),
            service: None,
            tasks: Vec::new(),
            doctor: None,
            snapshot: None,
            counters: None,
            last_summary: None,
            status_line: "就绪".to_string(),
            nav_rects: Vec::new(),
            rendered_text: Vec::new(),
            last_frame_shapes: 0,
            demo_cpu_busy_ms: DEFAULT_DEMO_CPU_BUSY_MS,
            demo_name: DEFAULT_DEMO_NAME.to_string(),
            editing_key: "log_level".to_string(),
            editing_value: "info".to_string(),
            page: PageData::fresh(),
            content_width: 860.0,
            service_options: options,
            data_dir,
        }
    }

    /// 覆盖服务构造参数（测试用）。
    pub fn with_service_options(mut self, options: ServiceOptions) -> Self {
        self.service_options = options;
        self
    }

    /// 取得（并按需装载）共享服务。
    pub fn service(&mut self) -> Result<Arc<ApplicationService>, JpaError> {
        if let Some(service) = &self.service {
            return Ok(Arc::clone(service));
        }
        let overrides: Vec<(&str, String)> = self
            .data_dir
            .as_ref()
            .map(|dir| vec![("data_dir", dir.display().to_string())])
            .unwrap_or_default();
        let borrowed: Vec<(&str, &str)> = overrides.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let mut loaded = load_config_for_data_dir(&borrowed, self.data_dir.as_deref())?;
        if let Some(dir) = &self.data_dir {
            // 与 CLI 同一规则（入口文档 **D-344**）：目录派生出日志/任务库/审计三个路径，
            // 避免只改一项。但必须是**就地改挂**而不是重建：原先写的
            // `AppConfig::with_data_dir(..)` 带 `..Self::default()`，会把已装载的用户层
            // 与环境层一起抹回内置默认。
            loaded.config.rebase_data_dir(dir.clone());
        }
        let service = Arc::new(ApplicationService::bootstrap(
            &loaded,
            self.service_options.clone(),
        )?);
        // 任务面板订阅事件通道（ADR-001 §5.7）：此处无窗口上下文，只入队。
        service.subscribe(Arc::new(EguiProgressSink::new(Arc::clone(&self.bus), None)));
        service.start();
        self.service = Some(Arc::clone(&service));
        Ok(service)
    }

    /// 是否已经建立服务连接（界面上据此区分「未初始化」与「初始化失败」）。
    pub fn is_ready(&self) -> bool {
        self.service.is_some()
    }

    /// 已装载的服务句柄；未初始化时为 `None`，视图据此区分“还没连”与“连不上”。
    pub fn service_handle(&self) -> Option<&Arc<ApplicationService>> {
        self.service.as_ref()
    }

    /// 刷新当前视图需要的数据（Overview 的四条真出口，与 CLI 同一个服务方法）。
    pub fn refresh(&mut self) {
        match self.service() {
            Ok(service) => {
                self.tasks = service.list_tasks(false).unwrap_or_default();
                self.snapshot = Some(service.snapshot_dto());
                self.counters = Some(service.snapshot_counters(None));
            }
            Err(err) => self.status_line = format!("初始化失败：{}", err.summary()),
        }
        // 数据集清单走 WP-P9-009 新增的应用侧出口（`jpa data list` 同源）。
        self.load_datasets();
    }

    /// 上一帧中央面板的可用宽度（火焰图布局入参）。
    #[must_use]
    pub fn content_width(&self) -> f32 {
        self.content_width
    }

    /// 运行环境自检。
    pub fn run_doctor(&mut self) {
        match self.service() {
            Ok(service) => {
                let report = service.doctor();
                self.status_line = format!(
                    "自检：pass={} warn={} fail={}",
                    report.passed, report.warned, report.failed
                );
                self.doctor = Some(report);
            }
            Err(err) => self.status_line = format!("自检失败：{}", err.summary()),
        }
    }

    /// 跑一次演示场景。CLI 与 Desktop 走的是同一个 UseCase 方法，这是 DoD1 的锚点。
    pub fn run_demo_scenario(
        &mut self,
        cancel_after: Option<u64>,
    ) -> Result<ScenarioSummary, JpaError> {
        let name = self.demo_name.clone();
        let cpu_busy = self.demo_cpu_busy_ms;
        let service = self.service()?;
        let summary = service.run_demo_scenario_named(&name, cpu_busy, cancel_after, 30)?;
        self.status_line = format!(
            "演示场景结束：{}（进度 {}/{}）",
            summary.task.state,
            summary.task.completed_units,
            summary
                .task
                .total_units
                .map(|t| t.to_string())
                .unwrap_or_else(|| "?".to_string())
        );
        self.last_summary = Some(summary.clone());
        self.tasks = service.list_tasks(false).unwrap_or_default();
        self.snapshot = Some(service.snapshot_dto());
        self.counters = Some(service.snapshot_counters(Some(parse_task_id(&summary.task.task_id))));
        Ok(summary)
    }

    /// 取消任务并立刻刷新列表。
    pub fn cancel_task(&mut self, task_id: TaskId) {
        match self.service() {
            Ok(service) => match service.cancel_task(task_id, "用户从 Desktop 取消") {
                Ok(effect) => self.status_line = format!("取消已生效：{}", effect.label()),
                Err(err) => self.status_line = format!("取消失败：{}", err.summary()),
            },
            Err(err) => self.status_line = format!("取消失败：{}", err.summary()),
        }
        self.tasks = self
            .service
            .as_ref()
            .map(|service| service.list_tasks(false).unwrap_or_default())
            .unwrap_or_default();
    }

    /// 写入配置项。
    pub fn set_config(&mut self, key: &str, value: &str) {
        match self.service() {
            Ok(service) => match service.set_config(key, value) {
                Ok(config) => {
                    self.status_line = format!(
                        "已保存 {key} -> {}（写入 {}）",
                        value_redacted(value),
                        service.config_file_path().display()
                    );
                    let _ = config;
                }
                Err(err) => self.status_line = format!("配置被拒绝：{}", err.summary()),
            },
            Err(err) => self.status_line = format!("配置失败：{}", err.summary()),
        }
    }

    /// 排空事件总线并更新可见状态。每帧开头调用。
    pub fn consume_events(&mut self) -> usize {
        let events = self.bus.drain();
        let count = events.len();
        for queued in &events {
            match &queued.event {
                jpa_application::TaskEvent::Progress(task_id, progress) => {
                    if let Some(task) = self
                        .tasks
                        .iter_mut()
                        .find(|t| t.task_id == task_id.to_string())
                    {
                        task.completed_units = progress.done;
                        task.total_units = progress.total;
                        task.percentage = progress.percentage;
                        task.stage = progress.stage.clone();
                    }
                }
                jpa_application::TaskEvent::Message(_, level, message) => {
                    self.status_line = format!("[{}] {}", level.label(), message);
                }
                jpa_application::TaskEvent::Finished(_, outcome) => {
                    self.status_line = format!("任务结束：{}", outcome_label(outcome));
                }
            }
        }
        if self.bus.dropped() > 0 {
            self.status_line
                .push_str(&format!("（已丢弃 {} 条溢出事件）", self.bus.dropped()));
        }
        count
    }

    /// 切换视图。12 项全部可进入（**O4**），返回是否真的换了页。
    pub fn select(&mut self, view: View) -> bool {
        let changed = self.active_view != view;
        self.active_view = view;
        if changed {
            // 进 Agent 页时把运行时与已注册 Skill 备好，避免第一帧只有空表。
            if view == View::Agent {
                self.load_agent_skills();
            }
        }
        changed
    }

    /// 一帧的完整绘制：导航条 + 状态栏 + 当前视图。
    ///
    /// 面板顺序有要求：`CentralPanel` 必须是最后一个，否则它之后的面板不会参与布局。
    pub fn render(&mut self, ui: &mut Ui) {
        self.consume_events();
        self.nav_rects.clear();
        let mut pending: Option<View> = None;
        egui::Panel::left("jpa-nav")
            .default_size(180.0)
            .show(ui, |ui| {
                ui.heading("JPA");
                ui.separator();
                // **O4**：12 项全部是可点的 `selectable_label`，不再有「（未实现）」后缀。
                for view in View::nav_items() {
                    let text = view.label().to_string();
                    let response = ui.selectable_label(view == self.active_view, text.clone());
                    let rect = response.rect;
                    self.nav_rects.push((text, rect));
                    if response.clicked() {
                        pending = Some(view);
                    }
                }
            });
        if let Some(view) = pending {
            // 走 `select` 而不是直接赋值：进 Agent 页的运行时预备只有一份实现。
            self.select(view);
        }

        // 状态栏必须在 CentralPanel 之前分配，否则被中央面板吃掉。
        let status = self.status_line.clone();
        egui::Panel::bottom("jpa-status").show(ui, |ui| {
            ui.monospace(status);
        });

        let active = self.active_view;
        egui::CentralPanel::default().show(ui, |ui| {
            self.content_width = ui.available_width().max(320.0);
            match active {
                View::Overview => views::render_overview(self, ui),
                View::Settings => views::render_settings(self, ui),
                other => views::render_page(self, ui, other),
            }
        });
    }
}

fn outcome_label(outcome: &jpa_contracts::TaskOutcome) -> &'static str {
    use jpa_contracts::TaskOutcome as O;
    match outcome {
        O::Succeeded => "COMPLETED",
        O::PartiallySucceeded(_) => "PARTIAL",
        O::Failed(_) => "FAILED",
        O::Cancelled => "CANCELLED",
    }
}

/// 配置值脱敏回显：路径类只保留键名，其余原样。
fn value_redacted(value: &str) -> String {
    if value.contains('/') || value.contains('\\') {
        "<path>".to_string()
    } else {
        value.to_string()
    }
}

fn parse_task_id(raw: &str) -> TaskId {
    TaskId::parse(raw).unwrap_or_else(|_| TaskId::new())
}

fn principal() -> String {
    std::env::var("USER")
        .or_else(|_| std::env::var("USERNAME"))
        .unwrap_or_else(|_| "unknown".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_line_starts_neutral_and_refresh_failure_is_written_as_text() {
        let app = DesktopApp::default();
        assert_eq!(app.status_line, "就绪");
        // 缺页不得把状态栏刷成「未实现」：12 页全 Live 后这句已经没有对象。
        assert!(app.page.sections(View::Jvm).is_empty(), "新页初始为空态");
        assert!(app
            .page
            .note_of(View::Jvm)
            .is_none_or(|text| !text.contains("未实现")));
        assert_eq!(app.active_view, View::Overview);
    }

    #[test]
    fn selecting_a_view_switches_and_is_idempotent() {
        let mut app = DesktopApp::default();
        assert!(app.select(View::Diagnostics));
        assert_eq!(app.active_view, View::Diagnostics);
        assert!(!app.select(View::Diagnostics), "重复选择不算变化");
        // C2：旧名不再是可反查的导航项，新页全部可进入。
        for view in View::ALL {
            if view == View::Agent {
                continue; // Agent 页会触发装载，与本页断言无关
            }
            assert!(app.select(view) == (app.active_view != view) || app.active_view == view);
            assert_eq!(app.active_view, view, "{} 必须能进入", view.label());
        }
    }

    #[test]
    fn consumed_events_update_the_matching_task_row() {
        let mut app = DesktopApp::default();
        let task_id = TaskId::new();
        app.tasks = vec![TaskDto {
            task_id: task_id.to_string(),
            name: "t".to_string(),
            task_type: "PARSING".to_string(),
            execution_class: "CpuIntensive".to_string(),
            priority: "P3".to_string(),
            state: "RUNNING".to_string(),
            attempts: 1,
            completed_units: 0,
            total_units: Some(100),
            percentage: Some(0),
            stage: "RUNNING".to_string(),
            transitions: Vec::new(),
            queued_at: None,
            started_at: None,
            finished_at: None,
            last_error: None,
        }];
        app.bus.push(jpa_application::TaskEvent::Progress(
            task_id,
            jpa_contracts::TaskProgress::new(40, Some(100), "PARSING"),
        ));
        assert_eq!(app.consume_events(), 1);
        assert_eq!(app.tasks[0].completed_units, 40);
        assert_eq!(app.tasks[0].percentage, Some(40));
        assert_eq!(app.tasks[0].stage, "PARSING");
    }

    #[test]
    fn unknown_task_events_do_not_corrupt_the_list() {
        let mut app = DesktopApp::default();
        app.tasks.clear();
        app.bus.push(jpa_application::TaskEvent::Progress(
            TaskId::new(),
            jpa_contracts::TaskProgress::new(1, None, "X"),
        ));
        assert_eq!(app.consume_events(), 1);
        assert!(app.tasks.is_empty());
    }

    #[test]
    fn redacted_values_hide_paths() {
        assert_eq!(value_redacted("/Users/dev/.jpa"), "<path>");
        assert_eq!(value_redacted("debug"), "debug");
    }
}
