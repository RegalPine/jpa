//! 真实离屏帧断言（§18.5 第 1/2/3/5 条的可证伪部分）。
//!
//! 放在 `tests/` 是因为这里要跑足够大的数据量（百万级），
//! 单元测试里跑会让 `cargo test -p` 的基本反馈变慢。

use std::sync::Arc;

use poc_15_egui::{
    harness, pages,
    state::{LoadState, Page, ViewState},
    store::Store,
    trace, ROW_HEIGHT, SCREEN,
};

/// 关键断言：100 万行数据下，**一帧**读的行数与总量无关。
///
/// 这条一旦红，说明有人把 `ScrollArea::show_rows` 换成了 `for r in all_rows`，
/// 那正是 §18.5 第 1 条要拦的事。
#[test]
fn frame_reads_bounded_rows_at_one_million() {
    let store = Arc::new(Store::new(1_000_000));
    let budget = poc_15_egui::row_budget();
    for page in [Page::Threads, Page::Gc, Page::Timeline, Page::Overview] {
        let samples = harness::bench(Arc::clone(&store), page, 8);
        for s in samples.iter().skip(1) {
            assert_eq!(
                s.analysis_calls,
                0,
                "{} 页在帧内触发了分析函数（§18.5 第 2 条）",
                page.label()
            );
            // Overview 只读固定卡片；列表页受 show_rows 约束；时间线受 cap 约束
            let limit = if matches!(page, Page::Timeline) {
                (poc_15_egui::VIEWPORT_H * 4.0) as u64 + 8
            } else {
                budget as u64 + 8
            };
            assert!(
                s.rows_read <= limit,
                "{} 页一帧读了 {} 行，超过预算 {limit}",
                page.label(),
                s.rows_read
            );
            assert!(
                s.ms < 60.0,
                "{} 页帧时 {:.2} ms 超过 60 ms 红线",
                page.label(),
                s.ms
            );
        }
    }
}

/// 帧时与图元数不随数据规模增长（虚拟化 + 视口过滤的净效果）。
#[test]
fn shapes_and_frame_time_are_size_independent() {
    let small = harness::bench(Arc::new(Store::new(100_000)), Page::Threads, 10);
    let big = harness::bench(Arc::new(Store::new(1_000_000)), Page::Threads, 10);
    let s_shapes = harness::max_shapes(&small);
    let b_shapes = harness::max_shapes(&big);
    // 数据量 ×10，图元数应当基本不变（同一视口）
    assert!(
        (b_shapes as f64) <= (s_shapes as f64 * 1.25 + 20.0),
        "图元数随数据规模增长：{s_shapes} → {b_shapes}"
    );
    let ratio = harness::median_ms(&big) / harness::median_ms(&small).max(0.001);
    assert!(ratio < 3.0, "帧时随数据规模明显增长：{:.2}×", ratio);
}

/// 后台重分析运行时，UI 帧既不阻塞也不塌陷。
#[test]
fn background_load_does_not_stall_frames() {
    let store = Arc::new(Store::new(500_000));
    let (idle, busy) = harness::bench_with_background(Arc::clone(&store), Page::Timeline, 10, 5);
    let blocking: u64 = busy.iter().map(|f| f.blocking_waits).sum();
    assert_eq!(blocking, 0, "帧内出现同步等待后台结果的调用");
    let im = harness::median_ms(&idle);
    let bm = harness::median_ms(&busy);
    assert!(
        bm < im * 3.0 + 5.0,
        "后台负载把帧时拖垮：{im:.3} → {bm:.3} ms"
    );
    assert!(bm < 60.0, "并发下帧时 {bm:.3} ms 超红线");
}

/// 反面用例：**同步等待**确实会被探针抓到。
///
/// 没有这条，`blocking_waits == 0` 可能只是探针根本没生效。
#[test]
fn blocking_recv_is_traced() {
    let store = Arc::new(Store::new(5_000));
    let bg = harness::Background::spawn(Arc::clone(&store), 1, 0);
    let before = trace::snapshot();
    let got = bg.blocking_recv();
    let d = trace::snapshot().delta(&before);
    assert!(got.is_some(), "同步取结果应当能拿到");
    assert_eq!(d.blocking, 1, "同步等待必须计入 blocking 探针");
    let poll_before = trace::snapshot();
    let _ = bg.poll();
    assert_eq!(
        trace::snapshot().delta(&poll_before).blocking,
        0,
        "poll 不该计为阻塞"
    );
    bg.shutdown();
}

/// 部分结果与失败状态必须**渲染出内容**（不白屏）。
#[test]
fn partial_and_failed_states_still_render() {
    let store = Arc::new(Store::new(50_000));
    for load in [
        LoadState::Loading,
        LoadState::Partial {
            got: 1_200,
            expected: 50_000,
        },
        LoadState::Failed {
            got: 900,
            reason: "第 4096 行解析失败".into(),
        },
    ] {
        let label = format!("{load:?}");
        let ctx = egui::Context::default();
        let mut st = ViewState {
            page: Page::Threads,
            load: load.clone(),
            ..Default::default()
        };
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_max(
                egui::Pos2::ZERO,
                egui::pos2(SCREEN.0, SCREEN.1),
            )),
            ..Default::default()
        };
        let s = Arc::clone(&store);
        let mut outcome = pages::PageOutcome::default();
        let mut output = ctx.run_ui(input, |ui| {
            outcome = pages::render(ui, &s, &mut st);
        });
        output.textures_delta.clear();
        let mut texts = Vec::new();
        for c in &output.shapes {
            collect_text(&c.shape, &mut texts);
        }
        let joined = texts.join("\n");
        assert!(
            !output.shapes.is_empty(),
            "{label} 状态下没有任何图元（白屏）"
        );
        assert!(
            joined.contains("部分结果") || joined.contains("加载失败") || joined.contains("加载中"),
            "{label} 状态下没有可见的状态标注"
        );
        // 失败时已到手的数据仍然呈现
        if matches!(load, LoadState::Failed { .. }) {
            assert!(
                joined.contains("pool-worker"),
                "失败状态丢掉了已有数据：{joined}"
            );
        }
    }
}

/// 递归收集一帧里真正排版出来的文本（与 app-desktop 同一口径）。
fn collect_text(shape: &egui::Shape, out: &mut Vec<String>) {
    match shape {
        egui::Shape::Text(t) => out.push(t.galley.text().to_string()),
        egui::Shape::Vec(children) => {
            for c in children {
                collect_text(c, out);
            }
        }
        _ => {}
    }
}

/// 选择模型在过滤后仍然指向同一实体（渲染层验证）。
#[test]
fn selection_is_stable_across_filter() {
    let store = Arc::new(Store::new(200_000));
    let mut st = ViewState {
        page: Page::Threads,
        ..Default::default()
    };
    let ids = store.filtered_ids(None);
    // 取视口内一定可见的行（首帧未滚动，可见约 31 行）
    let target = ids[2];
    st.selection.select(target);
    let ctx = egui::Context::default();
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_max(
            egui::Pos2::ZERO,
            egui::pos2(SCREEN.0, SCREEN.1),
        )),
        ..Default::default()
    };
    let s = Arc::clone(&store);
    let mut outcome = pages::PageOutcome::default();
    let mut out1 = ctx.run_ui(input.clone(), |ui| {
        outcome = pages::render(ui, &s, &mut st);
    });
    out1.textures_delta.clear();
    assert!(outcome.selection_visible, "视口内选中行没有画出选中标记");

    // 换过滤：行号会整体前移，但选择身份不变；不在结果集里时不得显示「已选」
    st.thread_filter = Some("BLOCKED".to_string());
    let filtered = store.filtered_ids(Some("BLOCKED"));
    let s2 = Arc::clone(&store);
    let mut o2 = pages::PageOutcome::default();
    let ctx2 = egui::Context::default();
    let mut out2 = ctx2.run_ui(input.clone(), |ui| {
        o2 = pages::render(ui, &s2, &mut st);
    });
    out2.textures_delta.clear();
    assert_eq!(st.selection.primary, Some(target), "过滤改变了选择身份");
    if !filtered.contains(&target) {
        assert!(
            !o2.selection_visible,
            "选中实体已被过滤掉，却仍显示选中标记（说明实现按行号而非 id 判定）"
        );
    }
}

/// 滚动位置改变可见窗口（虚拟化确实在工作，而不是固定渲染前 N 行）。
#[test]
fn scrolling_changes_the_visible_window() {
    let store = Arc::new(Store::new(200_000));
    let st0 = ViewState {
        page: Page::Threads,
        scroll_y: 0.0,
        ..Default::default()
    };
    // 滚动量必须落在数据范围内，否则窗口会被夹紧到最后一行（长度自然变 1）
    let st1 = ViewState {
        page: Page::Threads,
        scroll_y: 800.0,
        ..Default::default()
    };
    let w0 = st0.visible_rows(store.threads.len(), ROW_HEIGHT, poc_15_egui::VIEWPORT_H);
    let w1 = st1.visible_rows(store.threads.len(), ROW_HEIGHT, poc_15_egui::VIEWPORT_H);
    assert_eq!(w1.start, 40, "800px / 20px 应当从第 40 行开始：{w1:?}");
    assert_eq!(w0.len(), w1.len(), "窗口长度不该随滚动位置变化");
}
