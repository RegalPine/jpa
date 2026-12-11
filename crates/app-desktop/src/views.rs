//! 页面绘制（JPA-06-001 §6/§7、WP-P1-010 / WP-P9-009）。
//!
//! 视图只读取 [`DesktopApp`] 已经取好的投影数据，不直接调用 Domain，
//! 保证「UI -> Application Service -> Domain」的单向依赖（JPA-09-003 §5.3）。
//!
//! 12 页的划分（**C2** 的落点）：
//! - Overview / Settings 有自己 bespoke 的布局（任务面板与数据集清单作为区块内嵌）；
//! - 其余 10 页走统一的 [`render_page`] 骨架：页头（职责句 + 取数出口）→ 输入 →
//!   动作→ 已装载区块→ 空态/失败披露。取数全部在 `crate::pages` 的装载方法里。

use egui::Ui;
use jpa_application::AppConfig;

use crate::app::DesktopApp;
use crate::nav::View;
use crate::pages::anchor;
use crate::pages::Section;

/// Overview：环境自检 + 队列/资源概览（JPA-06-001 §7.2）。
///
/// C2 把旧的 `Tasks` 一级页降级后，任务面板就落在本页（加上 Diagnostics 页的
/// 「Diagnostic Tasks」区块），而不是另建第 13 页。
pub fn render_overview(app: &mut DesktopApp, ui: &mut Ui) {
    // 页头走同一个 `page_header`：12 页统一回答「这一页的数据从哪来」，
    // bespoke 布局只豁免正文，不豁免取数出口声明。
    page_header(app, ui, View::Overview);

    let mut refresh = false;
    let mut doctor = false;
    ui.horizontal(|ui| {
        refresh = ui.button("刷新").clicked();
        doctor = ui.button("环境自检").clicked();
    });
    if refresh {
        app.refresh();
    }
    if doctor {
        app.run_doctor();
    }

    if let Some(report) = &app.doctor {
        ui.group(|ui| {
            ui.strong(format!(
                "自检：pass {} / warn {} / fail {}，退出码 {}",
                report.passed,
                report.warned,
                report.failed,
                report.exit_code().as_i32()
            ));
            egui::Grid::new("doctor-grid")
                .num_columns(3)
                .show(ui, |ui| {
                    ui.strong("检查项");
                    ui.strong("结论");
                    ui.strong("说明");
                    ui.end_row();
                    for check in &report.checks {
                        ui.label(check.name.clone());
                        ui.label(check.status.label().to_string());
                        ui.label(check.detail.clone());
                        ui.end_row();
                    }
                });
        });
    }

    if let Some(snapshot) = &app.snapshot {
        ui.group(|ui| {
            ui.strong("调度器与资源");
            egui::Grid::new("snapshot-grid")
                .num_columns(4)
                .show(ui, |ui| {
                    for (name, depth) in &snapshot.queue_depths {
                        ui.label(name.clone());
                        ui.label(depth.to_string());
                    }
                    ui.end_row();
                    ui.label("排队中");
                    ui.label(snapshot.queued.to_string());
                    ui.label("在册任务");
                    ui.label(snapshot.records.to_string());
                    ui.end_row();
                    ui.label("已派发");
                    ui.label(snapshot.dispatched.to_string());
                    ui.label("已出队");
                    ui.label(snapshot.removed.to_string());
                    ui.end_row();
                    ui.label("公平性提升");
                    ui.label(snapshot.boosted.to_string());
                    ui.label("最大队列深度");
                    ui.label(snapshot.max_depth.to_string());
                    ui.end_row();
                    ui.label("已授予 CPU");
                    ui.label(snapshot.allocated_cpu.to_string());
                    ui.label("held 字节");
                    ui.label(snapshot.held_bytes.to_string());
                    ui.end_row();
                    // 并发预算（WP-P1-007）：占用中的槽位与被拦下的次数，
                    // 与 CLI `jpa task snapshot` 的 JSON 同源，不另算一套。
                    ui.label("占用槽位");
                    ui.label(snapshot.held_slots.to_string());
                    ui.label("并发拦下");
                    ui.label(snapshot.slot_denials.to_string());
                    ui.end_row();
                });
        });
    }

    if let Some(counters) = &app.counters {
        ui.group(|ui| {
            ui.strong(format!(
                "业务计数（{} 项，DoD1 对齐口径）",
                counters.entries().len()
            ));
            egui::Grid::new("counter-grid")
                .num_columns(4)
                .show(ui, |ui| {
                    for chunk in counters.entries().chunks(2) {
                        for (name, value) in chunk {
                            ui.label(name.to_string());
                            ui.label(value.to_string());
                        }
                        ui.end_row();
                    }
                });
        });
    }

    if app.doctor.is_none() && app.snapshot.is_none() {
        ui.label("尚未加载数据：点击「刷新」或「环境自检」。");
    }

    // C2：旧 `Tasks` 页的任务面板落点（同一个 `task_panel`，不另写一份）。
    ui.separator();
    ui.strong("最近工作（任务面板）");
    task_panel(app, ui);

    // 数据集清单：Overview 的 context selector，与 `jpa data list` 同一个出口。
    ui.separator();
    if ui.button("装载数据集清单").clicked() {
        app.load_datasets();
    }
    if let Some(section) = app
        .page
        .sections(View::Overview)
        .iter()
        .find(|section| section.title == anchor::DATASETS)
    {
        ui.group(|ui| {
            ui.strong(anchor::DATASETS);
            section_lines(ui, section);
        });
    } else {
        ui.label("尚未装载数据集清单（点上面的按钮走 ApplicationService::list_datasets）。");
    }
}

/// 任务面板：列表、进度、取消（JPA-06-001 §7.3；C2 后作为 Overview 与
/// Diagnostics 两个页内区块复用，不再是一级页）。
pub fn task_panel(app: &mut DesktopApp, ui: &mut Ui) {
    let mut run: Option<Option<u64>> = None;
    let mut reload = false;
    ui.horizontal(|ui| {
        ui.label("CPU 占用(ms)");
        ui.add(egui::DragValue::new(&mut app.demo_cpu_busy_ms).range(10.0..=60_000.0));
        ui.label("任务名");
        ui.text_edit_singleline(&mut app.demo_name);
        if ui.button("运行演示场景").clicked() {
            run = Some(None);
        }
        if ui.button("运行并在 300ms 后取消").clicked() {
            run = Some(Some(300));
        }
        reload = ui.button("重新加载列表").clicked();
    });
    if let Some(cancel_after) = run {
        let _ = app.run_demo_scenario(cancel_after);
    } else if reload {
        app.refresh();
    }

    if let Some(summary) = &app.last_summary {
        ui.group(|ui| {
            ui.strong(format!(
                "最近场景：{} -> {}（入口 {}）",
                summary.task.name, summary.task.state, summary.entry
            ));
            ui.label(format!(
                "转换 {} 条 / 进度回调 {} 次 / 审计 {} 条",
                summary.task.transitions.len(),
                summary.counters.progress_events,
                summary.counters.audit_records
            ));
        });
    }

    ui.separator();
    if app.tasks.is_empty() {
        ui.label("当前没有任务。");
        return;
    }
    // 列表渲染期间不做副作用：先把要取消的 ID 收下来，出网格再执行，避免借用冲突。
    let mut cancel_requests: Vec<String> = Vec::new();
    egui::Grid::new("task-grid").num_columns(6).show(ui, |ui| {
        ui.strong("ID");
        ui.strong("名称");
        ui.strong("状态");
        ui.strong("进度");
        ui.strong("百分比");
        ui.strong("操作");
        ui.end_row();
        for task in &app.tasks {
            ui.label(short_id(&task.task_id));
            ui.label(task.name.clone());
            ui.label(task.state.clone());
            let shown = task.completed_units;
            let total = task.total_units.unwrap_or(0);
            ui.label(format!("{shown}/{total}"));
            // 总量未知时绝不伪造百分比（JPA-07-006 §6.4）
            match task.percentage {
                Some(percent) => {
                    ui.add(
                        egui::ProgressBar::new(percent as f32 / 100.0).text(format!("{percent}%")),
                    );
                }
                None => {
                    ui.label("未知");
                }
            }
            let active = is_active(&task.state);
            let button = ui.button(if active { "取消" } else { "已终态" });
            if active && button.clicked() {
                cancel_requests.push(task.task_id.clone());
            }
            ui.end_row();
        }
    });
    for id in cancel_requests {
        if let Ok(task_id) = jpa_kernel::TaskId::parse(&id) {
            app.cancel_task(task_id);
        }
    }
}

/// Settings：分层配置查看与写入（JPA-06-001 §7.5）。
pub fn render_settings(app: &mut DesktopApp, ui: &mut Ui) {
    page_header(app, ui, View::Settings);
    ui.label("配置来源优先级：内置默认 < 配置文件 < 环境变量 < 启动参数。");

    let layers = app
        .service_handle()
        .map(|service| service.config_layers().to_vec())
        .unwrap_or_default();
    if layers.is_empty() {
        ui.label("尚未装载配置层记录（先刷新或运行一次场景）。");
    } else {
        ui.group(|ui| {
            ui.strong("装载层");
            for layer in &layers {
                ui.label(layer.clone());
            }
        });
    }

    let config: Option<AppConfig> = app.service_handle().map(|service| service.config());
    let write_target = app
        .service_handle()
        .map(|service| service.config_file_path().display().to_string());
    if let Some(config) = config {
        ui.group(|ui| {
            ui.strong("生效配置");
            egui::Grid::new("config-grid")
                .num_columns(2)
                .show(ui, |ui| {
                    for key in AppConfig::WRITABLE_KEYS {
                        ui.label(key.to_string());
                        ui.label(describe(&config, key));
                        ui.end_row();
                    }
                });
        });
    }

    let mut save: Option<(String, String)> = None;
    ui.horizontal(|ui| {
        ui.label("键");
        ui.text_edit_singleline(&mut app.editing_key);
        ui.label("值");
        ui.text_edit_singleline(&mut app.editing_value);
        if ui.button("保存").clicked() {
            save = Some((app.editing_key.clone(), app.editing_value.clone()));
        }
    });
    if let Some((key, value)) = save {
        app.set_config(&key, &value);
    }
    ui.label(format!(
        "可写键共 {} 项，写入位置：{}",
        AppConfig::WRITABLE_KEYS.len(),
        write_target.unwrap_or_else(|| "未初始化".to_string())
    ));
}

// 占位视图的说明文案已随 **O4** 一同删除：12 页全 Live 后没有「未实现」可标，
// 空态由 `crate::pages::PageData::note` 逐页给出理由。

// ---------------------------------------------------------------------------
// 其余 10 页的统一骨架（WP-P9-009）
// ---------------------------------------------------------------------------

/// 一个普通页的完整绘制：页头→输入→动作→区块→火焰图。
///
/// 正文（区块 + 火焰图）整体收进**一个**外层 `ScrollArea`：不这样做时
/// `CentralPanel` 只给视口高度，第 3 个之后的区块会被面板直接剪掉而根本不参与
/// 排版（数据在 `PageData` 里，但界面上看不到）。外层只有一个滚动区也是
/// **R-86** 的「列表+详情」最低实现：同方向嵌套滚动区会互相抢高度。
/// 滚动区仍只画落在视口内的行，所以单块行数另有 [`MAX_RENDERED_LINES`] 上限。
pub fn render_page(app: &mut DesktopApp, ui: &mut Ui, view: View) {
    page_header(app, ui, view);
    page_inputs(app, ui, view);
    page_actions(app, ui, view);
    // 每一页一个独立 ID：不加盐时 12 页共用同一个 auto ID，切页后滚动位置
    // 会带着上一页的状态过来。
    egui::ScrollArea::vertical()
        .id_salt(format!("page-body-{}", view.label()))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            page_sections(app, ui, view);
            if view == View::Profiling {
                ui.separator();
                ui.strong(anchor::FLAME);
                let _ = app.page.flame.tick();
                if app.page.flame_dataset.is_none() {
                    ui.label("火焰图未装载：点上面的「装载火焰图」走 CpuService::flame_dataset。");
                } else {
                    crate::flame::render(ui, &mut app.page.flame);
                }
            }
        });
}

/// 页头：页名 + §6.3 职责句 + 取数出口清单 + 上一次的空态/失败披露。
///
/// 12 页共用（Overview / Settings 的 bespoke 正文也先过这个头），因此
/// 「界面伪装能力」在结构上没有落脚点：出口清单没写全，离屏测试当场就红。
fn page_header(app: &mut DesktopApp, ui: &mut Ui, view: View) {
    ui.heading(view.label());
    ui.label(view.duty());
    ui.label(format!("取数出口：{}", view.outlets().join(" · ")));
    if let Some(note) = app.page.note_of(view).map(str::to_string) {
        ui.colored_label(egui::Color32::from_gray(150), note);
    }
    ui.separator();
}

/// 输入区：只画本页用得到的框，不堆无用控件。
fn page_inputs(app: &mut DesktopApp, ui: &mut Ui, view: View) {
    let page = &mut app.page;
    ui.horizontal_wrapped(|ui| match view {
        View::Jvm => {
            ui.label("PID");
            ui.text_edit_singleline(&mut page.pid);
        }
        View::Monitoring => {
            ui.label("PID");
            ui.text_edit_singleline(&mut page.pid);
            ui.label("回放夹具(空=真桥)");
            ui.text_edit_singleline(&mut page.file_path);
            ui.label("轮次");
            ui.text_edit_singleline(&mut page.rounds);
            ui.label("间隔ms");
            ui.text_edit_singleline(&mut page.interval_ms);
        }
        View::Profiling => {
            ui.label("数据集");
            ui.text_edit_singleline(&mut page.dataset_id);
            ui.label("基线数据集");
            ui.text_edit_singleline(&mut page.baseline_id);
            ui.label("GC 日志");
            ui.text_edit_singleline(&mut page.file_path);
            ui.label("Top");
            ui.text_edit_singleline(&mut page.top);
            // 火焰图需要的两个口径声明与 CLI 的 `--profile-type` / `--weight-unit`
            // 一一对应：词表由 application 层单点提供，非法值在装载当场报错。
            ui.label("Profile 类型");
            ui.text_edit_singleline(&mut page.profile_type);
            ui.label("权重单位");
            ui.text_edit_singleline(&mut page.weight_unit);
        }
        View::Memory => {
            ui.label("HPROF");
            ui.text_edit_singleline(&mut page.file_path);
            ui.label("Top");
            ui.text_edit_singleline(&mut page.top);
        }
        View::Threads => {
            ui.label("Thread Dump");
            ui.text_edit_singleline(&mut page.file_path);
            ui.label("第二份快照");
            ui.text_edit_singleline(&mut page.second_file);
            ui.label("Top");
            ui.text_edit_singleline(&mut page.top);
        }
        View::Traces => {
            ui.label("OTLP 文件");
            ui.text_edit_singleline(&mut page.file_path);
            ui.label("同批 Thread Dump");
            ui.text_edit_singleline(&mut page.second_file);
        }
        View::Diagnostics => {
            ui.label("PID");
            ui.text_edit_singleline(&mut page.pid);
        }
        View::Investigations => {
            ui.label("数据集");
            ui.text_edit_singleline(&mut page.dataset_id);
            ui.label("目标类型");
            ui.text_edit_singleline(&mut page.target_type);
            ui.label("目标 ID");
            ui.text_edit_singleline(&mut page.target_id);
            ui.label("窗口ms");
            ui.text_edit_singleline(&mut page.window_from);
            ui.text_edit_singleline(&mut page.window_to);
            // 可比性不预填（与 CLI `--comparability` 缺省即报错同口径），
            // 因此合法取值必须写在标签上，否则用户只能猜。
            ui.label("可比性 direct|mapped|because:<原因>");
            ui.text_edit_singleline(&mut page.comparability);
            ui.label("会话");
            ui.text_edit_singleline(&mut page.session_id);
            ui.label("作用域");
            ui.text_edit_singleline(&mut page.scope);
        }
        View::Reports => {
            ui.label("格式");
            ui.text_edit_singleline(&mut page.report_format);
        }
        View::Agent => {
            ui.label("Skill");
            ui.text_edit_singleline(&mut page.skill_id);
            ui.label("参数 k=v");
            ui.text_edit_singleline(&mut page.skill_args);
            ui.label("会话");
            ui.text_edit_singleline(&mut page.session_id);
        }
        View::Overview | View::Settings => {
            ui.label("本页不需要额外输入");
        }
    });
    if matches!(view, View::Investigations) {
        let page = &mut app.page;
        ui.horizontal_wrapped(|ui| {
            ui.label("问题陈述");
            ui.text_edit_singleline(&mut page.problem);
            ui.label("症状(可空)");
            ui.text_edit_singleline(&mut page.symptom);
        });
    }
}

/// 动作区：每一个按钮背面都是一次真出口调用。
fn page_actions(app: &mut DesktopApp, ui: &mut Ui, view: View) {
    match view {
        View::Jvm => {
            ui.horizontal(|ui| {
                if ui.button("枚举 JVM").clicked() {
                    app.load_jvm_inventory();
                }
                if ui.button("能力档案").clicked() {
                    app.load_jvm_capabilities();
                }
                if ui.button("实例描述").clicked() {
                    app.load_jvm_describe();
                }
            });
        }
        View::Monitoring => {
            ui.horizontal(|ui| {
                if ui.button("采样一次").clicked() {
                    app.load_monitor_sample();
                }
                if ui.button("连续观察").clicked() {
                    app.load_monitor_watch();
                }
                if ui.button("趋势序列").clicked() {
                    app.load_monitor_series();
                }
            });
        }
        View::Profiling => {
            ui.horizontal(|ui| {
                if ui.button("CPU 分析").clicked() {
                    app.load_cpu();
                }
                if ui.button("Profile 质量").clicked() {
                    app.load_cpu_quality();
                }
                if ui.button("装载火焰图").clicked() {
                    app.load_flame();
                }
                if ui.button("GC 分析").clicked() {
                    app.load_gc();
                }
            });
        }
        View::Memory => {
            if ui.button("Heap 分析").clicked() {
                app.load_memory();
            }
        }
        View::Threads => {
            ui.horizontal(|ui| {
                if ui.button("线程分析").clicked() {
                    app.load_threads();
                }
                if ui.button("锁竞争分析").clicked() {
                    app.load_locks();
                }
            });
        }
        View::Traces => {
            if ui.button("调用链分析").clicked() {
                app.load_traces();
            }
        }
        View::Diagnostics => {
            ui.horizontal(|ui| {
                for operation in jpa_application::DiagnosticOperation::ALL {
                    if ui
                        .selectable_label(
                            app.page.operation == operation.label(),
                            operation.label(),
                        )
                        .clicked()
                    {
                        app.page.operation = operation.label().to_string();
                    }
                }
                ui.checkbox(&mut app.page.production, "生产档");
            });
            ui.horizontal(|ui| {
                if ui.button("跑八要素判定").clicked() {
                    app.load_diagnose();
                }
                if ui.button("刷新任务列表").clicked() {
                    app.refresh();
                }
            });
        }
        View::Investigations => {
            ui.horizontal_wrapped(|ui| {
                if ui.button("异常检测").clicked() {
                    app.load_detect();
                }
                if ui.button("根因调查").clicked() {
                    app.load_root_cause();
                }
                if ui.button("基线看板").clicked() {
                    app.load_baselines();
                }
                if ui.button("证据图").clicked() {
                    app.load_evidence_graph();
                }
                if ui.button("假设比较表").clicked() {
                    app.load_comparison();
                }
            });
        }
        View::Reports => {
            if ui.button("按选定格式渲染").clicked() {
                app.load_reports();
            }
        }
        View::Agent => {
            ui.horizontal(|ui| {
                if ui.button("列出 Skill").clicked() {
                    app.load_agent_skills();
                }
                if ui.button("运行 Skill").clicked() {
                    app.run_agent_skill();
                }
                if ui.button("刷新轨迹与审计").clicked() {
                    app.load_agent_trails();
                }
            });
            ui.label(
                "本入口不接自然语言（**O3**）；待授权凭证只报告、本入口不代为批准（**O9**），\
                 诊断类 Skill 的限制说明原样透传（**O6**）。",
            );
        }
        View::Overview | View::Settings => {}
    }
}

/// 单块上屏的行数上限（**R-86**：12 页体量与 egui 大数据渲染的降级口径）。
///
/// 它只裁「这一帧排多少行」，不裁数据：[`Section::lines`] 仍是出口给的全量，
/// Reports 页与导出走的都是它。上限以下的页逐行全画，不摘要、不重写。
/// 被裁掉多少行必须写在界面上——不说就是隐藏数据。
pub const MAX_RENDERED_LINES: usize = 60;

/// 已装载区块：逐块画标题与文本行；Diagnostics 页额外接上任务区块。
///
/// 本函数运行在 [`render_page`] 的外层 `ScrollArea` 里，因此这里**不再**逐块建
/// 滚动区：同方向嵌套 ScrollArea 会让内层拿到无限高度，反而把外层撑到不可用。
fn page_sections(app: &mut DesktopApp, ui: &mut Ui, view: View) {
    let sections = app.page.sections(view).to_vec();
    if sections.is_empty() {
        ui.label(format!(
            "{}：还没有装载结果。上面的动作会直接调用页头列出的 service 出口，\
             本入口不预填示例数据。",
            view.label()
        ));
    }
    for section in sections {
        ui.group(|ui| {
            ui.strong(section.title);
            section_lines(ui, &section);
        });
    }
    if view == View::Diagnostics {
        // §6.2 的 E2：Diagnostic Tasks 本来就挂在 Diagnostics 子树下（空态也要在）。
        ui.separator();
        ui.strong("Diagnostic Tasks");
        task_panel(app, ui);
    }
}

/// 一个区块的正文：逐行等宽画出，超出 [`MAX_RENDERED_LINES`] 的部分只裁上屏、
/// 不裁数据，并把裁了多少写在块底（Overview 与其余 11 页共用同一个口径）。
fn section_lines(ui: &mut Ui, section: &Section) {
    for line in section.lines.iter().take(MAX_RENDERED_LINES) {
        ui.monospace(line.clone());
    }
    let hidden = section.lines.len().saturating_sub(MAX_RENDERED_LINES);
    if hidden > 0 {
        ui.label(format!(
            "另有 {hidden} 行未上屏（共 {} 行，R-86 列表降级）；\
             完整清单走 Reports 页导出，本入口不在界面上截断数据本身。",
            section.lines.len()
        ));
    }
}

fn short_id(id: &str) -> String {
    if id.len() > 8 {
        format!("{}…", &id[..8])
    } else {
        id.to_string()
    }
}

fn is_active(state: &str) -> bool {
    !matches!(
        state,
        "COMPLETED" | "FAILED" | "CANCELLED" | "REJECTED" | "ABANDONED"
    )
}

fn describe(config: &AppConfig, key: &str) -> String {
    // 脱敏与渲染规则由 application 层单点决定（`describe_key` 对路径键返回 `<path>`），
    // Desktop 不再自己维护一份键表，避免与 CLI `config get` 漂移。
    config
        .describe_key(key)
        .unwrap_or_else(|| format!("{key}: 不可读"))
}
