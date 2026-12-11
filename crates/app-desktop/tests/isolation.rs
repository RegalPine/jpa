//! DoD3 证据（Desktop 侧，JPA-09-002 §5 DoD3）：
//! CPU 密集任务在专用池里满载运行时，UI 帧循环（离屏渲染，等价于 eframe 的一帧）
//! 不得被拖慢到肉眼可感知的程度。
//!
//! 断言口径：帧间隔 p99 < 100 ms、最差帧 < 250 ms。
//! 之所以放在本 Crate 而不是 `crates/task/tests/isolation.rs`：
//! `jpa-task` 不得反向依赖产品入口（JPA-09-003 §5.3 禁止边），差异已登记。

use std::sync::Arc;
use std::time::{Duration, Instant};

use jpa_app_desktop::{offscreen_input, render_frame, DesktopApp};
use jpa_application::ServiceOptions;

/// 单帧预算上限（ms）。骨架阶段没有真实渲染后端，取的是布局+绘制指令生成的耗时。
const FRAME_P99_LIMIT_MS: f64 = 100.0;
const FRAME_MAX_LIMIT_MS: f64 = 250.0;
const FRAMES: usize = 60;

#[test]
fn ui_frames_stay_responsive_while_the_cpu_pool_is_saturated() {
    let dir = tempfile::tempdir().expect("临时目录必须可建");
    let mut app = DesktopApp::new(Some(dir.path().to_path_buf()))
        .with_service_options(ServiceOptions::new("dod3", "desktop").ephemeral());
    let service = app.service().expect("服务必须可建立");

    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    // 用 3 倍线程数的 CPU 作业把专用池彻底压满，覆盖整个采样窗口
    for index in 0..cores * 3 {
        service
            .submit_demo_named(&format!("dod3:cpu-{index}"), 900)
            .expect("演示任务必须提交成功");
    }
    let snapshot = service.snapshot_dto();
    assert!(
        snapshot.queued >= 1 || snapshot.dispatched >= 1,
        "此时必须已有任务在排队或在跑：{snapshot:?}"
    );

    let ctx = egui::Context::default();
    let mut intervals: Vec<f64> = Vec::with_capacity(FRAMES);
    let mut shapes = 0usize;
    for _ in 0..FRAMES {
        let begin = Instant::now();
        shapes = render_frame(&mut app, &ctx, offscreen_input(1280.0, 800.0));
        intervals.push(begin.elapsed().as_secs_f64() * 1_000.0);
        // 模拟 60Hz 的帧间空闲；真实窗口里这段时间由事件等待填充
        std::thread::sleep(Duration::from_millis(8));
    }

    let mut sorted = intervals.clone();
    sorted.sort_by(f64::total_cmp);
    let p50 = sorted[sorted.len() / 2];
    let p99 = sorted[((sorted.len() - 1) as f64 * 0.99).round() as usize];
    let max = sorted[sorted.len() - 1];
    eprintln!(
        "DoD3 帧间隔（ms）：帧数 {}，p50 {p50:.3}，p99 {p99:.3}，max {max:.3}，末帧图元 {shapes}",
        sorted.len()
    );

    assert!(shapes > 0, "每帧都必须真实产出绘制图元");
    assert!(
        p99 < FRAME_P99_LIMIT_MS,
        "CPU 池满载期间帧间隔 p99 必须 < {FRAME_P99_LIMIT_MS} ms，实际 {p99:.3} ms"
    );
    assert!(
        max < FRAME_MAX_LIMIT_MS,
        "最差帧不得越过 {FRAME_MAX_LIMIT_MS} ms，实际 {max:.3} ms"
    );

    // 帧循环没把任务饿死：采样窗口结束时仍应有任务在推进
    let after = service.snapshot_dto();
    assert!(
        after.dispatched >= 1 || after.max_depth >= 1,
        "UI 持续刷新期间调度器必须仍在推进：{after:?}"
    );

    service.shutdown();
}

#[test]
fn event_driven_refresh_does_not_poll_the_service_from_the_render_path() {
    // 纯绘制路径不得有副作用：帧内没有刷新指令时，服务不应被重新装载。
    let dir = tempfile::tempdir().expect("临时目录必须可建");
    let mut app = DesktopApp::new(Some(dir.path().to_path_buf()))
        .with_service_options(ServiceOptions::new("dod3", "desktop").ephemeral());
    let ctx = egui::Context::default();
    for _ in 0..5 {
        render_frame(&mut app, &ctx, offscreen_input(1280.0, 800.0));
    }
    assert!(
        !app.is_ready(),
        "连续 5 帧纯绘制不应建立服务（副作用只能由显式刷新发起）"
    );
    app.refresh();
    assert!(app.is_ready(), "显式刷新才装载服务");
    let before = Arc::clone(app.service_handle().expect("服务必须已装载"));
    for _ in 0..5 {
        render_frame(&mut app, &ctx, offscreen_input(1280.0, 800.0));
    }
    let after = Arc::clone(app.service_handle().expect("服务必须仍在"));
    assert!(
        Arc::ptr_eq(&before, &after),
        "帧循环不得重建服务句柄（那意味着每帧重新读盘/开库）"
    );
    after.shutdown();
}
