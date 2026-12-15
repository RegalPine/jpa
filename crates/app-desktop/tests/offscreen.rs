//! WP-P1-010 离屏渲染断言（JPA-06-001 §6/§7）。
//!
//! 全程用 `egui::Context::run_ui(RawInput, ..)` 跑真实帧循环：
//! 不创建窗口、不需要 GPU，因此可以在 CI 的 head runner 上稳定执行。

use egui::{Event, Modifiers, PointerButton, Pos2};
use jpa_app_desktop::{nav::View, offscreen_input, render_frame, render_offscreen, DesktopApp};

/// eframe 0.37 的 `Context::run` 改名为 `run_ui` 并直接给出根 `Ui`，
/// 本文件按新 API 断言，差异登记在交付物清单 §偏差。
///
/// 必须跑满三帧：egui 的命中测试用的是**上一帧**的图元，
/// 缺了预热帧时按下帧找不到控件，点击不会成立。
fn click(app: &mut DesktopApp, pos: Pos2) -> usize {
    let ctx = egui::Context::default();
    // 帧 1：预热，让 egui 记下导航项的命中区
    render_frame(app, &ctx, offscreen_input(1280.0, 800.0));

    // 帧 2：按下
    let mut press = offscreen_input(1280.0, 800.0);
    press.events.push(Event::PointerMoved(pos));
    press.events.push(Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::default(),
    });
    render_frame(app, &ctx, press);

    // 帧 3：松开 -> 点击成立
    let mut release = offscreen_input(1280.0, 800.0);
    release.events.push(Event::PointerMoved(pos));
    release.events.push(Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::default(),
    });
    render_frame(app, &ctx, release)
}

fn nav_rect(app: &DesktopApp, label: &str) -> Pos2 {
    app.nav_rects
        .iter()
        .find(|(name, _)| name == label)
        .map(|(_, rect)| rect.center())
        .unwrap_or_else(|| panic!("导航项 {label} 未参与渲染"))
}

// ---------------------------------------------------------------------------
// WP-P9-009 / Stage 7b：12 页全 Live 的离屏验收
// ---------------------------------------------------------------------------
//
// 断言口径一律取自 egui 的帧输出（`OffscreenFrame.text`）而不是代码里写了什么：
// 只有真的被排版出来，才算「这一页有内容」。文本比对前先剥空白（`squash`），
// 因为 egui 会按可用宽度断行，逐字精确比对会因换行位置而假失败。

use std::path::{Path, PathBuf};

use jpa_app_desktop::{anchor, OffscreenFrame, Section};

/// 仓库根：夹具住在 `<root>/tests/fixtures`，与 app-cli 的集成测试同一份。
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/<crate> 之上必有仓库根")
        .to_path_buf()
}

fn fixture(relative: &str) -> PathBuf {
    let path = repo_root().join("tests/fixtures").join(relative);
    assert!(path.exists(), "夹具缺失: {}", path.display());
    path
}

/// 录制回放的 JMX 夹具（不依赖本机有没有起 Java 进程）。
const REPLAY: &str = "monitor/jdk21-fixture.json";
/// 可导入成 Profile 数据集的 collapsed 栈。
const PROFILE: &str = "profile/GD-P12-jdk21-macos-aarch64-cpu/raw/cpu.collapsed";
const GC_LOG: &str = "events/GD-P21-synthetic-gclog-columnar/raw/gc.log";
const HPROF: &str = "hprof/synthetic/synthetic-h0-id8.hprof";
const DUMP: &str = "threaddump/GD-S07-jdk21-darwin-arm64-deadlock/raw/thread-dump.txt";
const SECOND_DUMP: &str = "threaddump/GD-S07-jdk21-darwin-arm64-deadlock/raw/thread-dump-2.txt";
const OTLP: &str = "trace/GD-P25-jdk21-otlp-json-spans/raw/otlp-trace.json";

/// 剥掉全部空白，用于跨断行的包含判断。
fn squash(text: &str) -> String {
    text.chars().filter(|ch| !ch.is_whitespace()).collect()
}

/// 一帧里排版出来的全部文本（已剥空白）。
fn frame_text(frame: &OffscreenFrame) -> String {
    squash(&frame.text.join("\n"))
}

/// 数据目录落在临时目录、且**不是**内存态的应用：
/// `import_service()` / `workspace_id()` 在 ephemeral 下会直接拒绝（WP-P3-001），
/// 而 Profiling / Investigations 两页的取数必须先有在册数据集。
fn live_app() -> (tempfile::TempDir, DesktopApp) {
    let dir = tempfile::tempdir().expect("临时数据目录必须可建");
    let app = DesktopApp::new(Some(dir.path().to_path_buf()))
        .with_service_options(jpa_application::ServiceOptions::new("tester", "desktop"));
    (dir, app)
}

fn section<'a>(app: &'a DesktopApp, view: View, title: &str) -> Option<&'a Section> {
    app.page
        .sections(view)
        .iter()
        .find(|item| item.title == title)
}

/// 正文帧的视口高度。
///
/// egui 的 `ScrollArea` **只画落在视口内的行**（越界的行有数据但不进帧输出），
/// 而离屏测试要断言的恰好是「这一块真的被排版出来了」。因此正文类用例给一个
/// 足以含下全部区块的高度（单块上屏行有 `MAX_RENDERED_LINES` = 60 的上限），
/// 而导航/点击类用例仍用 900 高的常规视口。
const CONTENT_HEIGHT: f32 = 9_000.0;

/// 切到某页画一帧，返回帧文本（直接赋值而不点导航：本页测的是页体）。
fn show(app: &mut DesktopApp, view: View) -> String {
    app.active_view = view;
    let frame = render_offscreen(app, offscreen_input(1400.0, CONTENT_HEIGHT));
    assert!(frame.shapes > 0, "{} 页必须产出绘制图元", view.label());
    frame_text(&frame)
}

/// 已装载区块的联合断言：区块在 `PageData` 里，且标题真的进了这一帧。
fn show_loaded(app: &mut DesktopApp, view: View, title: &str) -> String {
    let text = show(app, view);
    assert!(
        section(app, view, title).is_some(),
        "{} 页应已产出「{title}」区块，实际区块：{:?}，页内披露：{:?}",
        view.label(),
        app.page
            .sections(view)
            .iter()
            .map(|item| item.title)
            .collect::<Vec<_>>(),
        app.page.note_of(view)
    );
    assert!(
        text.contains(&squash(title)),
        "「{title}」的标题必须真的排版出来，实际帧文本：{:?}",
        app.rendered_text
    );
    text
}

/// 把 collapsed 夹具导入成数据集，返回其身份（走 `ApplicationService::import_service`，
/// 与 `jpa data import` 同一个出口）。
fn import_dataset(app: &mut DesktopApp, relative: &str) -> String {
    let service = app.service().expect("服务必须可建");
    let workspace = service.workspace_id().expect("非内存模式必有工作区身份");
    let receipt = service
        .import_service()
        .expect("非内存模式必须有导入服务")
        .import(
            &fixture(relative),
            workspace,
            jpa_kernel::Timestamp::from_unix_millis(1_700_000_000_000),
        )
        .unwrap_or_else(|error| panic!("{relative} 必须导入成功: {}", error.summary()));
    receipt.outcome.dataset_id.to_string()
}

#[test]
fn a_frame_renders_headlessly_with_all_twelve_live_entries() {
    let (_dir, mut app) = live_app();
    let frame = render_offscreen(&mut app, offscreen_input(1400.0, 900.0));

    assert!(frame.shapes > 0, "离屏帧必须产出绘制图元");
    assert_eq!(frame.rects.len(), 12, "导航条必须完整列出 12 项");

    let text = frame_text(&frame);
    for view in View::ALL {
        assert!(
            frame.rects.iter().any(|(label, _)| label == view.label()),
            "{} 必须以可点击项渲染",
            view.label()
        );
        assert!(
            text.contains(&squash(view.label())),
            "{} 的标签必须真的被排版出来，实际帧文本：{:?}",
            view.label(),
            frame.text
        );
    }
    // **O4**：12 页全 Live 后「未实现」这句在整帧里不许再出现（伪装能力的反面）。
    assert!(
        !text.contains("未实现"),
        "导航帧仍含「未实现」：{:?}",
        frame.text
    );
    assert_eq!(app.active_view, View::Overview, "默认落在总览页");
    assert!(frame.text.contains(&"就绪".to_string()), "状态栏必须渲染");
}

#[test]
fn clicking_any_of_the_twelve_entries_switches_the_view() {
    let (_dir, mut app) = live_app();
    for view in View::ALL {
        // 先跑一帧拿到本页导航项的命中区，再真点（三帧：预热/按下/松开）。
        render_offscreen(&mut app, offscreen_input(1400.0, 900.0));
        let target = nav_rect(&app, view.label());
        let shapes = click(&mut app, target);
        assert!(shapes > 0, "点击后的帧仍需产出图元");
        assert_eq!(
            app.active_view,
            view,
            "点击 {} 必须切页（12 项全可进入）",
            view.label()
        );
    }
}

/// §6.3 的职责句与 `View::outlets()` 的取数清单必须逐页上屏：
/// 这两句是「这一页在回答什么问题、数据从哪来」的界内契约。
#[test]
fn every_page_prints_its_duty_and_its_outlet_list() {
    let (_dir, mut app) = live_app();
    for view in View::ALL {
        let text = show(&mut app, view);
        assert!(
            text.contains(&squash(view.duty())),
            "{} 页没渲染职责句 {}",
            view.label(),
            view.duty()
        );
        assert!(
            text.contains(&squash("取数出口")),
            "{} 页必须声明取数出口",
            view.label()
        );
        for outlet in view.outlets() {
            assert!(
                text.contains(&squash(outlet)),
                "{} 页的取数出口 {outlet} 必须出现在页头",
                view.label()
            );
        }
    }
}

/// 空态不等于假数据：未点动作前，10 个新页必须写「还没有装载结果」，
/// 而且页内不得出现任何预填的数字。
#[test]
fn every_data_page_declares_an_empty_load() {
    let (_dir, mut app) = live_app();
    for view in View::ALL {
        if matches!(view, View::Overview | View::Settings) {
            continue; // 这两页有自己的空态（下面的 the_retired_pages 用例覆盖）
        }
        let text = show(&mut app, view);
        assert!(
            text.contains(&squash("还没有装载结果")),
            "{} 页空态必须说明未装载",
            view.label()
        );
        assert!(
            text.contains(&squash("本入口不预填示例数据")),
            "{} 页必须把「不预填示例数据」说在界面上（O4）",
            view.label()
        );
    }
}

/// **C2** 的两处降级：任务面板与拓扑不再是二级页，但内容仍在。
#[test]
fn the_retired_pages_survive_as_sections() {
    let (_dir, mut app) = live_app();
    let overview = show(&mut app, View::Overview);
    assert!(
        overview.contains(&squash("最近工作（任务面板）")),
        "旧 Tasks 页必须作为 Overview 区块存在"
    );
    assert!(
        overview.contains(&squash("当前没有任务。")),
        "任务空态必须渲染"
    );

    app.load_datasets();
    let text = show(&mut app, View::Overview);
    assert!(
        text.contains(&squash(anchor::DATASETS)),
        "数据集清单区块必须上屏"
    );
    assert!(
        text.contains(&squash("在册数据集")),
        "清单行来自 ApplicationService::list_datasets"
    );

    // `Topology` 并入 JVM 页（枚举三臂命中区），在下面的 JVM 用例里逐行核对。
    let diagnostics = show(&mut app, View::Diagnostics);
    assert!(
        diagnostics.contains(&squash("Diagnostic Tasks")),
        "§6.2 E2 的任务区块必须在 Diagnostics 页内"
    );
}

/// 任务面板仍驱动真任务（C2 后它是区块而不是一级页）。
#[test]
fn the_task_panel_renders_empty_state_and_then_a_real_row() {
    let dir = tempfile::tempdir().expect("临时目录必须可建");
    let mut app = DesktopApp::new(Some(dir.path().to_path_buf())).with_service_options(
        jpa_application::ServiceOptions::new("tester", "desktop").ephemeral(),
    );
    let text = show(&mut app, View::Overview);
    assert!(text.contains(&squash("当前没有任务。")));

    app.demo_name = "demo:offscreen".to_string();
    app.demo_cpu_busy_ms = 80;
    let summary = app.run_demo_scenario(None).expect("演示场景必须跑通");
    assert_eq!(summary.task.state, "COMPLETED");

    let text = show(&mut app, View::Overview);
    assert!(
        text.contains(&squash("demo:offscreen")),
        "任务名必须渲染，实际：{:?}",
        app.rendered_text
    );
    // 下一帧排空事件总线后，状态栏被后台的结束事件改写（ADR-001 §5.7）。
    assert!(
        app.status_line.contains("任务结束") || app.status_line.contains("演示场景结束"),
        "实际：{}",
        app.status_line
    );
}

/// 缺参必须被当成错误披露，而不是静默退回默认值（O4「零假数据」的另一面）。
#[test]
fn a_missing_input_is_disclosed_instead_of_defaulted() {
    let (_dir, mut app) = live_app();
    app.page.pid.clear();
    app.load_jvm_capabilities();
    assert!(
        section(&app, View::Jvm, anchor::CAPABILITIES).is_none(),
        "缺 PID 时不得产出能力档案区块"
    );
    let text = show(&mut app, View::Jvm);
    assert!(
        text.contains(&squash("缺少输入：PID")),
        "页头必须写出为何没动，实际：{:?}",
        app.rendered_text
    );
    assert!(app.status_line.contains("装载失败"), "失败同时进状态栏");
}

#[test]
fn jvm_page_loads_inventory_capabilities_describe_and_topology() {
    let (_dir, mut app) = live_app();
    app.load_jvm_inventory();
    let text = show_loaded(&mut app, View::Jvm, anchor::JVM_TARGETS);
    show_loaded(&mut app, View::Jvm, anchor::TOPOLOGY);
    // 三臂来源的可用性是枚举报告的字段，不是入口编的（C2 里拓扑区块的内容）。
    assert!(text.contains(&squash("确认 JVM")), "枚举汇总行必须渲染");
    // **R-86**：界面只裁上屏不裁数据，裁了多少必须写在块底（不说就是隐藏数据）。
    // 期望值取自**区块自身的行数**，不取自「本机必然枚举出数百行候选」——后者是宿主
    // 耦合：Windows 上三臂皆不可得时拓扑区块实测只有 4 行，压根没越上限，
    // 凭空要求一条披露行等于要求一个不存在的分支（同族见 D-344 的过宽判据）。
    let topology = section(&app, View::Jvm, anchor::TOPOLOGY).expect("拓扑区块必须已装载");
    let total = topology.lines.len();
    let hidden = total.saturating_sub(jpa_app_desktop::views::MAX_RENDERED_LINES);
    if hidden > 0 {
        assert!(
            text.contains(&squash(&format!("另有 {hidden} 行未上屏（共 {total} 行"))),
            "超上限的区块必须按实际裁掉的行数披露，实得 total={total} hidden={hidden}，帧文本尾部：{:?}",
            &app.rendered_text[app.rendered_text.len().saturating_sub(4)..]
        );
    } else {
        // 上限以下逐行全画：末行是最先被误裁的那一行，它不上屏就是「数据在
        // `PageData` 里但界面上看不到」；同时不得凭空冒出一句未上屏披露。
        let last = topology.lines.last().expect("区块非空");
        assert!(
            text.contains(&squash(last)),
            "上限以下的区块末行必须上屏，缺: {last:?}"
        );
        // 帧文本是整页（含「本机枚举出的候选」区块，行数取决于宿主），所以「不得冒出
        // 披露句」只在本页**没有任何区块**越上限时才成立；否则那句披露属于别的区块。
        let any_section_over_cap = app
            .page
            .sections(View::Jvm)
            .iter()
            .any(|item| item.lines.len() > jpa_app_desktop::views::MAX_RENDERED_LINES);
        if !any_section_over_cap {
            assert!(
                !text.contains(&squash("行未上屏")),
                "没裁就不许说有行被裁：total={total}"
            );
        }
    }

    app.page.pid = "99999".to_string();
    app.load_jvm_capabilities();
    let caps = show_loaded(&mut app, View::Jvm, anchor::CAPABILITIES);
    assert!(
        caps.contains(&squash("档案条目")),
        "能力条数必须来自 JvmCapabilityReport"
    );

    app.load_jvm_describe();
    let describe = show_loaded(&mut app, View::Jvm, anchor::DESCRIBE);
    assert!(
        describe.contains(&squash("枚举命中")),
        "未命中也要给 TARGET_NOT_FOUND 而不是静默空档案"
    );
    assert!(
        app.page.artifacts.inventory.is_some(),
        "枚举报告入产物供 Reports 页复用"
    );
}

/// R-86 裁上屏分支的**确定性**用例：不依赖本机有多少进程。
///
/// 上一条用例的披露断言取决于宿主枚举结果（Windows 上三臂皆不可得时不足上限，
/// 那条分支根本不会被触发），因此这里造一个恰好越界 7 行的区块，把「裁多少 /
/// 报多少 / 被裁的行确实不上屏 / 数据本身没被改」四件事钉死在每个平台上。
#[test]
fn a_section_over_the_render_cap_is_clipped_and_discloses_the_exact_count() {
    use jpa_app_desktop::views::MAX_RENDERED_LINES;

    let (_dir, mut app) = live_app();
    let total = MAX_RENDERED_LINES + 7;
    let lines: Vec<String> = (0..total)
        .map(|index| format!("jpa-r86-row-{index:03}"))
        .collect();
    app.page
        .put(View::Jvm, Section::new(anchor::TOPOLOGY, lines));

    let text = show(&mut app, View::Jvm);
    let hidden = total - MAX_RENDERED_LINES;
    assert!(
        text.contains(&squash(&format!("另有 {hidden} 行未上屏（共 {total} 行"))),
        "披露必须给出精确的裁掉行数与总行数，帧文本尾部：{:?}",
        &app.rendered_text[app.rendered_text.len().saturating_sub(2)..]
    );
    // 上屏侧：上限内的末行必须在。
    assert!(
        text.contains(&squash(&format!(
            "jpa-r86-row-{:03}",
            MAX_RENDERED_LINES - 1
        ))),
        "上限内的末行不得被吃掉"
    );
    // 未上屏侧：越界首行确实没画（画了就说明上限形同虚设）。
    assert!(
        !text.contains(&squash(&format!("jpa-r86-row-{MAX_RENDERED_LINES:03}"))),
        "越界行必须被裁掉上屏"
    );
    // 裁上屏不等于裁数据：`Section::lines` 仍是全量，Reports 页走的是它。
    assert_eq!(
        section(&app, View::Jvm, anchor::TOPOLOGY)
            .expect("区块还在")
            .lines
            .len(),
        total,
        "渲染裁剪不得回写数据"
    );
}

#[test]
fn monitoring_page_loads_the_recorded_jmx_session() {
    let (_dir, mut app) = live_app();
    app.page.file_path = fixture(REPLAY).display().to_string();
    app.page.pid = "99999".to_string();
    app.page.rounds = "1".to_string();

    app.load_monitor_sample();
    show_loaded(&mut app, View::Monitoring, anchor::SAMPLE);
    // 采样来源与三条免责段由报告层给出，入口不重写。
    assert!(
        show(&mut app, View::Monitoring).contains(&squash("采样来源：录制回放")),
        "页头必须说明走的是回放臂"
    );

    app.load_monitor_watch();
    show_loaded(&mut app, View::Monitoring, anchor::WATCH);
    app.load_monitor_series();
    let series = show_loaded(&mut app, View::Monitoring, anchor::SERIES);
    assert!(
        series.contains(&squash("曲线")) && series.contains(&squash("采样点")),
        "趋势区块必须报曲线/点数"
    );
    assert!(
        app.page.artifacts.sample.is_some() && app.page.artifacts.series.is_some(),
        "采样与趋势产物必须入页，供 Reports 页再渲（不在入口重算）"
    );
}

#[test]
fn profiling_page_loads_cpu_quality_flame_and_gc() {
    let (_dir, mut app) = live_app();
    app.page.dataset_id = import_dataset(&mut app, PROFILE);
    // 口径声明是火焰图的硬门（collapsed 样本的权重单位是 Unknown），界面上它
    // 就是与 CLI 同名的两个输入框；不声明只能得到如实的失败，不得进默认值。
    app.page.profile_type = "cpu".to_string();
    app.page.weight_unit = "samples".to_string();

    app.load_cpu();
    let cpu = show_loaded(&mut app, View::Profiling, anchor::CPU);
    assert!(cpu.contains(&squash("Top")), "CPU 区块走 CpuReport::render");
    assert!(
        cpu.contains(&squash("Profile 类型")) && cpu.contains(&squash("权重单位")),
        "两个口径输入框必须上屏（O4：能调的口径都能在界面上调）"
    );

    app.load_cpu_quality();
    show_loaded(&mut app, View::Profiling, anchor::CPU_QUALITY);

    app.load_flame();
    show_loaded(&mut app, View::Profiling, anchor::FLAME);
    let dataset = app
        .page
        .flame_dataset
        .clone()
        .expect("火焰图数据集必须入页");
    assert!(dataset.tree.node_count() > 1, "建树必须真的吃到样本");

    // 非法口径得当场说清楚，而不是静默按「未声明」跑出一份用户没要的分析。
    app.page.profile_type = "disk".to_string();
    app.load_cpu();
    assert!(
        app.page
            .note_of(View::Profiling)
            .is_some_and(|note| note.contains("词表")),
        "非法 Profile 类型必须披露取值不在词表里，实际：{:?}",
        app.page.note_of(View::Profiling)
    );
    app.page.profile_type = "cpu".to_string();

    app.page.file_path = fixture(GC_LOG).display().to_string();
    app.load_gc();
    show_loaded(&mut app, View::Profiling, anchor::GC);
}

#[test]
fn memory_page_loads_the_hprof_fixture() {
    let (_dir, mut app) = live_app();
    app.page.file_path = fixture(HPROF).display().to_string();
    app.load_memory();
    let text = show_loaded(&mut app, View::Memory, anchor::MEMORY);
    assert!(
        text.contains(&squash("Heap")),
        "Heap 区块走 MemoryReport::render"
    );
}

#[test]
fn threads_page_loads_the_deadlock_dump_twice() {
    let (_dir, mut app) = live_app();
    app.page.file_path = fixture(DUMP).display().to_string();
    app.page.second_file = fixture(SECOND_DUMP).display().to_string();

    app.load_threads();
    show_loaded(&mut app, View::Threads, anchor::THREADS);
    app.load_locks();
    show_loaded(&mut app, View::Threads, anchor::LOCKS);
    assert_eq!(
        app.page.artifacts.loaded(),
        2,
        "两个出口各一份产物（Locks 归在 Threads 页下）"
    );
}

#[test]
fn traces_page_loads_the_otlp_fixture() {
    let (_dir, mut app) = live_app();
    app.page.file_path = fixture(OTLP).display().to_string();
    app.load_traces();
    show_loaded(&mut app, View::Traces, anchor::TRACES);
    assert!(app.page.artifacts.trace.is_some());
}

#[test]
fn diagnostics_page_runs_the_eight_factor_gate() {
    let (_dir, mut app) = live_app();
    app.page.pid = "99999".to_string();
    app.page.operation = jpa_application::DiagnosticOperation::ALL[0]
        .label()
        .to_string();
    app.load_diagnose();
    let text = show_loaded(&mut app, View::Diagnostics, anchor::GATE);
    assert!(
        text.contains(&squash("thread-dump")),
        "报告必须写明本次判的是哪个操作"
    );
    // 页头同时给出放行结论与退出码（**O9**：需要人工审批时也不代批）。
    let note = app
        .page
        .note_of(View::Diagnostics)
        .expect("判定后必须有披露");
    assert!(note.contains("退出码"), "实际：{note}");
    // 旧 Tasks 页的任务区块在本页也在（§6.2 E2）。
    assert!(text.contains(&squash("Diagnostic Tasks")));
}

#[test]
fn investigations_page_loads_baselines_and_discloses_an_unfilled_input() {
    let (_dir, mut app) = live_app();
    app.page.target_id = "jvm-99999".to_string();
    app.load_baselines();
    let board = show_loaded(&mut app, View::Investigations, anchor::BASELINES);
    assert!(
        board.contains(&squash("基线")),
        "基线看板走 AnomalyReport::for_baselines"
    );

    // 没给数据集时，检测必须如实报错而不是跑个空表。
    app.load_detect();
    let text = show(&mut app, View::Investigations);
    assert!(
        text.contains(&squash("缺少输入：数据集 ID")),
        "实际帧文本：{:?}",
        app.rendered_text
    );
}

#[test]
fn reports_page_re_renders_the_loaded_artifacts() {
    let (_dir, mut app) = live_app();
    // 未装载任何东西时，本页只说“自己不取数”。
    app.load_reports();
    let empty = show_loaded(&mut app, View::Reports, anchor::REPORTS);
    assert!(
        empty.contains(&squash("自己不取数")),
        "Reports 页必须把“只渲染不取数”说在界面上"
    );

    app.page.file_path = fixture(DUMP).display().to_string();
    app.load_threads();
    app.load_reports();
    let text = show_loaded(&mut app, View::Reports, anchor::REPORTS);
    assert!(
        text.contains(&squash("ThreadReport")),
        "已装载产物必须按选定格式再渲一遍"
    );
    assert!(text.contains(&squash("已装载产物 1 项")));

    // 不认识的格式不静默换：退回 Markdown 但界面必须知道。
    app.page.report_format = "pdf".to_string();
    app.load_reports();
    let text = show_loaded(&mut app, View::Reports, anchor::REPORTS);
    assert!(
        text.contains(&squash("不被接受")),
        "格式回退必须可见（报告层单点，入口不自建格式）"
    );
}

/// Agent 页：会话/计划/审批/证据引用四块都要上屏，而且 **O3 / O6 / O9**
/// 三句限制必须在界面里看得见。
#[test]
fn agent_page_lists_skills_runs_one_and_shows_trails_grants_audit() {
    let (_dir, mut app) = live_app();
    app.load_agent_skills();
    let listed = show_loaded(&mut app, View::Agent, anchor::SKILLS);
    assert!(
        listed.contains(&squash("已注册 Skill 10 个")),
        "十个随码 Skill 必须全部列出"
    );
    assert!(
        listed.contains(&squash("能力注册表")),
        "19 项能力描述同时可见"
    );

    app.page.skill_id = "jpa.jvm-inspection".to_string();
    app.run_agent_skill();
    let run = show_loaded(&mut app, View::Agent, anchor::SKILL_RUN);
    assert!(
        run.contains(&squash("限制与披露")),
        "**O6**：诊断类限制说明原样透传"
    );
    assert!(run.contains(&squash("幂等键")), "重放不造第二条执行记录");

    app.load_agent_trails();
    show_loaded(&mut app, View::Agent, anchor::TRAILS);
    show_loaded(&mut app, View::Agent, anchor::GRANTS);
    let audit = show_loaded(&mut app, View::Agent, anchor::AUDIT);
    assert!(
        audit.contains(&squash("审计链")),
        "审计链取 ApplicationService::audit_events"
    );

    // 三句纪律得在页面上，而不是只写在文档里。
    let text = show(&mut app, View::Agent);
    assert!(
        text.contains(&squash("不接自然语言")),
        "**O3** 必须界内可见"
    );
    assert!(
        text.contains(&squash("本入口不代为批准")),
        "**O9**：审批永不自执行"
    );
}

#[test]
fn progress_events_from_the_worker_thread_reach_the_ui_on_the_next_frame() {
    let dir = tempfile::tempdir().expect("临时目录必须可建");
    let mut app = DesktopApp::new(Some(dir.path().to_path_buf())).with_service_options(
        jpa_application::ServiceOptions::new("tester", "desktop").ephemeral(),
    );
    assert!(!app.is_ready(), "渲染前不应提前建立服务");

    app.active_view = View::Overview;
    render_offscreen(&mut app, offscreen_input(1280.0, 800.0));
    assert!(
        !app.is_ready(),
        "纯绘制不触发副作用：数据装载由刷新/自检显式发起"
    );

    app.refresh();
    assert!(app.is_ready(), "刷新必须完成服务装载");

    // 后台回调只入队，UI 在下一帧排空（ADR-001 §5.7）
    let task_id = jpa_kernel::TaskId::new();
    app.bus.push(jpa_application::TaskEvent::Message(
        task_id,
        jpa_kernel::Severity::High,
        "离线注入的诊断".to_string(),
    ));
    render_offscreen(&mut app, offscreen_input(1280.0, 800.0));
    assert!(
        app.status_line.contains("离线注入的诊断"),
        "状态栏应显示本帧排空的事件，实际：{}",
        app.status_line
    );
    assert_eq!(app.bus.drain().len(), 0, "事件不得重复投递");
}

#[test]
fn overview_refresh_populates_doctor_snapshot_and_counters() {
    let dir = tempfile::tempdir().expect("临时目录必须可建");
    let mut app = DesktopApp::new(Some(dir.path().to_path_buf())).with_service_options(
        jpa_application::ServiceOptions::new("tester", "desktop").ephemeral(),
    );
    app.refresh();
    app.run_doctor();
    assert!(app.doctor.is_some(), "自检结果必须可见");
    let report = app.doctor.clone().unwrap();
    assert_eq!(report.checks.len(), 17, "doctor 必须覆盖 17 项");
    // 资源计量（WP-P1-007）四项必须从桌面端也看得到，否则只有 CLI 能自证。
    for name in ["memory_rss", "disk_space", "handles", "concurrency"] {
        assert!(
            report.checks.iter().any(|check| check.name == name),
            "自检项 {name} 缺失: {:?}",
            report
                .checks
                .iter()
                .map(|check| check.name.clone())
                .collect::<Vec<_>>()
        );
    }
    let counters = app.counters.expect("计数快照必须可见");
    assert_eq!(counters.entries().len(), 11);

    app.active_view = View::Overview;
    let frame = render_offscreen(&mut app, offscreen_input(1280.0, 800.0));
    assert!(
        frame
            .text
            .iter()
            .any(|text| text.starts_with("业务计数（11 项")),
        "11 项计数区必须渲染"
    );
    assert!(
        frame.text.iter().any(|text| text == "占用槽位"),
        "并发预算必须在概览里可见"
    );
}

// ---------------------------------------------------------------------------
// WP-P4-008 火焰图离屏帧（JPA-04-003 §8/§10、POC-10 渲染结论）
// ---------------------------------------------------------------------------
//
// 这一段的分工：`crates/visualization/tests/layout.rs` 证明「布局算得对」，
// 本文件只证明「布局结果确实进了 egui 的真实帧循环」。断言口径取自 egui 的
// 绘制结果（`FullOutput.shapes`）与 `flame::paint` 回报的图元数，不靠截图。

use std::sync::Arc;

use jpa_app_desktop::flame::{self, FlameView, PaintReport, MAX_RECTS_PER_FRAME};
use jpa_domain::ids::{RecordingId, StackId};
use jpa_domain::profile::{
    Frame, FrameType, JavaFrameIdentity, ProfileType, SampleWeight, Stack, SymbolizationStatus,
    WeightSemantics, WeightUnit,
};
use jpa_visualization::flame::{FlameGraphDataset, FlameTreeBuilder, WeightBasis};

/// 造一棵有 `stacks × depth` 个节点的火焰树：每条栈的首帧互不相同，
/// 否则所有分支会在第一层合成一个节点，节点数就上不去了。
fn synthetic(stacks: usize, depth: usize) -> Arc<FlameGraphDataset> {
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
    for slot in 0..stacks {
        // 权重递减：让分层聚合真的有事可做（尾部栈会窄到阈值以下）。
        let weight = 1_000.0_f64 / (slot as f64 + 1.0);
        let mut stack = Stack::new(StackId::new(), recording, depth as u32);
        for level in 0..depth {
            let name = format!("c{slot}.m{level}");
            let mut frame = Frame::new(
                format!("{name}#{level}"),
                level as u32,
                FrameType::MethodFrame,
            );
            frame.java_identity = Some(JavaFrameIdentity {
                class_identity: Some(name.clone()),
                class_loader_identity: None,
                class_name: Some(name),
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
                    weight,
                    WeightUnit::Count,
                    WeightSemantics::SampleCount,
                )),
            )
            .expect("同口径");
    }
    Arc::new(FlameGraphDataset::from_builder(
        builder,
        format!("synthetic-{stacks}x{depth}"),
    ))
}

/// 等后台建树/布局就位。`FlameView::tick` 非阻塞，因此这里只是轮询。
fn settled(view: &mut FlameView) -> Arc<flame::FlameSnapshot> {
    for _ in 0..5_000 {
        if view.tick() == flame::Tick::Settled {
            if let Some(error) = view.error() {
                panic!("后台布局失败: {error}");
            }
            return Arc::clone(view.snapshot().expect("Settled 必有快照"));
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    panic!("后台建树未在期限内完成");
}

/// 用真实帧循环跑一帧，返回（图元数, 排版出的文本）。
///
/// `textures_delta` 必须显式清空：egui 0.37 在 `FullOutput` 被 drop 时会检查纹理
/// 增量是否已消费，离屏模式没有渲染器，不清就会 panic（`lib.rs::render_frame` 同理）。
fn one_frame(view: &mut FlameView, width: f32, height: f32) -> (usize, Vec<String>) {
    let ctx = egui::Context::default();
    let mut output = ctx.run_ui(offscreen_input(width, height), |ui| {
        flame::render(ui, view);
    });
    let shapes = output.shapes.len();
    let text = jpa_app_desktop::collect_frame_text(&output);
    output.textures_delta.clear();
    (shapes, text)
}

#[test]
fn a_thousand_node_flame_frame_paints_real_rectangles() {
    let mut view = FlameView::new();
    view.spawn(synthetic(50, 20), 1200.0);
    let snapshot = settled(&mut view);
    assert_eq!(
        snapshot.dataset.tree.node_count(),
        50 * 20 + 1,
        "树应有 1001 个节点"
    );

    let (shapes, text) = one_frame(&mut view, 1280.0, 900.0);
    assert!(shapes > 0, "火焰图帧必须产出绘制图元，实测 {shapes}");
    // 断言口径来自绘制结果而不是自报清单：单位与权重账必须真的排版出来（§7.3、§8.7）
    assert!(
        text.iter().any(|line| line == "COUNT"),
        "§7.3：单位标签必须渲染，实测 {text:?}"
    );
    assert!(
        text.iter().any(|line| line == "CONSERVED: true"),
        "§8.7 末句：权重守恒必须在这一帧里看得见，实测 {text:?}"
    );
    assert!(
        text.iter().any(|line| line.starts_with("绘制矩形")),
        "绘制回报必须渲染，实测 {text:?}"
    );
    assert!(
        snapshot.violations.is_empty(),
        "§8.1 几何三条未过：{:?}",
        snapshot.violations
    );
}

#[test]
fn a_ten_thousand_node_frame_stays_inside_the_pixel_bound() {
    // POC-10 的核心结论：帧内图元数与总节点数解耦，上界是「像素宽 / 阈值 × 深度带」。
    let mut view = FlameView::new();
    view.spawn(synthetic(500, 20), 1200.0);
    let snapshot = settled(&mut view);
    let nodes = snapshot.dataset.tree.node_count();
    assert!(nodes >= 10_000, "本例要真的到万级，实测 {nodes}");

    let mut report = PaintReport::default();
    let ctx = egui::Context::default();
    let mut output = ctx.run_ui(offscreen_input(1280.0, 900.0), |ui| {
        let area =
            egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1200.0, snapshot.height_px()));
        ui.allocate_rect(area, egui::Sense::hover());
        report = flame::paint(ui.painter(), area.min, area, &snapshot, None, None, 0.0);
    });
    output.textures_delta.clear();
    assert!(report.rects > 0, "万级节点也必须画出矩形");
    assert!(
        report.rects <= snapshot.bound,
        "矩形数 {} 越过上界 {}，POC-10 的解耦结论不成立",
        report.rects,
        snapshot.bound
    );
    assert!(
        report.rects < nodes / 2,
        "分层聚合没起作用：{} 矩形 / {nodes} 节点",
        report.rects
    );
    assert!(
        snapshot.layout.accounting.is_conserved(),
        "§8.7 末句：聚合掉的宽度必须记账，不能凭空消失"
    );
}

#[test]
fn the_same_input_paints_the_same_rectangles_twice() {
    // 帧间稳定性：同一快照连画两遍，图元计数必须逐字节一致（裁剪集合不抖动）。
    let mut view = FlameView::new();
    let dataset = synthetic(60, 12);
    view.spawn(Arc::clone(&dataset), 1200.0);
    let snapshot = settled(&mut view);
    let ctx = egui::Context::default();
    let mut first = PaintReport::default();
    let mut second = PaintReport::default();
    for report in [&mut first, &mut second] {
        let mut output = ctx.run_ui(offscreen_input(1280.0, 900.0), |ui| {
            let area = egui::Rect::from_min_max(
                egui::Pos2::ZERO,
                egui::pos2(1200.0, snapshot.height_px()),
            );
            ui.allocate_rect(area, egui::Sense::hover());
            *report = flame::paint(ui.painter(), area.min, area, &snapshot, None, None, 0.0);
        });
        output.textures_delta.clear();
    }
    assert_eq!(first, second, "两次绘制必须一致");
    let xs: Vec<u32> = snapshot
        .layout
        .visible_rects()
        .iter()
        .map(|rect| rect.x.to_bits())
        .collect();
    let repeated: Vec<u32> = snapshot
        .layout
        .visible_rects()
        .iter()
        .map(|rect| rect.x.to_bits())
        .collect();
    assert_eq!(xs, repeated, "布局本身也得稳定");
}

#[test]
fn a_narrow_viewport_clips_without_rearranging_the_layout() {
    // §8.7 视口裁剪：裁剪只减少绘制量，绝不改变任何矩形的坐标。
    let mut view = FlameView::new();
    view.spawn(synthetic(80, 15), 1200.0);
    let snapshot = settled(&mut view);
    let wide = snapshot.visible_rects();
    let narrow = snapshot.layout.in_viewport((300.0, 600.0));
    assert!(narrow.len() < wide, "窄视口必须真的裁掉东西");
    for rect in &narrow {
        let same = snapshot
            .layout
            .rects
            .iter()
            .find(|item| item.node_id == rect.node_id)
            .expect("裁剪不得改动集合");
        assert_eq!((same.x, same.width), (rect.x, rect.width), "裁剪不改几何");
    }
}

#[test]
fn collapsing_a_node_hides_its_subtree_and_still_conserves_weight() {
    let mut view = FlameView::new();
    view.spawn(synthetic(40, 10), 1200.0);
    let snapshot = settled(&mut view);
    // 找一个有子节点的普通帧（根是容器，不参与折叠）
    let target = snapshot
        .dataset
        .tree
        .nodes
        .iter()
        .find(|node| node.parent.is_some() && !node.children.is_empty())
        .expect("合成为多深度，必有带子节点的非根节点")
        .node_id;
    view.toggle_collapse(target);
    // 折叠重算必须走后台通道：本行之后视图里换成了新快照，旧快照仍可读。
    view.spawn_with(Arc::clone(&snapshot.dataset), view.options_for(1200.0));
    let after = settled(&mut view);
    let rect = &after.layout.rects[target];
    assert!(!rect.visible, "折叠后该节点必须不再参与绘制");
    assert_eq!(
        rect.hidden_by,
        Some(jpa_visualization::layout::HiddenBy::Filtered)
    );
    assert!(
        after.layout.accounting.is_conserved(),
        "折叠掉的 Self 必须进 hidden_self 账户，否则图上会静默丢数据"
    );
    assert!(
        after.violations.is_empty(),
        "折叠后几何仍须自洽：{:?}",
        after.violations
    );
}

#[test]
fn degrade_coarsens_the_threshold_off_the_frame_path() {
    // §8 风险表的降级路径：先翻倍像素阈值，且必须走后台而不是帧内。
    let mut view = FlameView::new();
    view.spawn(synthetic(40, 10), 1200.0);
    let before = settled(&mut view);
    assert!(!before.needs_degrade(), "40×10 的图不该触发降级");
    assert!(flame::degrade(&mut view), "仍应能显式降级");
    let after = settled(&mut view);
    assert!(
        after.layout.options.min_node_px > before.layout.options.min_node_px,
        "阈值必须变粗：{} -> {}",
        before.layout.options.min_node_px,
        after.layout.options.min_node_px
    );
    assert!(
        after.visible_rects() <= before.visible_rects(),
        "阈值变粗后矩形只许减少"
    );
    assert!(after.layout.accounting.is_conserved(), "降级不丢权重");
    assert!(
        before.visible_rects() < MAX_RECTS_PER_FRAME,
        "本例应当不触发降级：{} 个可见矩形 vs 上限 {MAX_RECTS_PER_FRAME}",
        before.visible_rects()
    );
}
