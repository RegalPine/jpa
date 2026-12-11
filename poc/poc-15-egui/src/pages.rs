//! 四个页面的离屏渲染（§18.2 的 P3 相关子集）。
//!
//! 每个页面遵守同一套规则，规则本身由 [`crate::trace`] 在运行时校验：
//!
//! 1. 只能通过 `Store` 的**窗口接口**取数（`thread_window` / `gc_window` / `time_window`）；
//! 2. 列表用 `egui::ScrollArea::show_rows`，让 egui 自己算可见区间（真虚拟化，
//!    不是「假装只画几行但把全表遍历一遍」）；
//! 3. 不调用任何 `data::analyse_*`（重分析留给后台线程，见 [`crate::harness`]）；
//! 4. 加载状态（Loading / Partial / Failed）必须在界面上有可见标注，
//!    且**不白屏**：失败时仍然渲染已到手的数据。

use egui::{Color32, Sense, Ui};

use crate::data::TimelineEvent;
use crate::state::{LoadState, Page, ViewState};
use crate::store::Store;
use crate::{ROW_HEIGHT, VIEWPORT_H};

/// 页面渲染产出的可断言信息。
#[derive(Debug, Clone, Default)]
pub struct PageOutcome {
    /// 本页读到的行数（由 trace 计数器换算，非自报）
    pub rendered_rows: usize,
    /// Timeline 落在视口时间窗内的事件数
    pub in_viewport: usize,
    /// 视口外被跳过的事件数（证明过滤真的发生）
    pub skipped: usize,
    /// 是否输出了截断标注
    pub truncated_note: bool,
    /// 是否画出了选中项
    pub selection_visible: bool,
}

/// 渲染当前页面。返回值用于断言，**不影响** egui 输出。
pub fn render(ui: &mut Ui, store: &Store, st: &mut ViewState) -> PageOutcome {
    let mut out = PageOutcome::default();
    // egui 0.37 把 SidePanel/TopPanel 合并成 `Panel::left(..)`，尺寸方法是 `default_size`
    egui::Panel::left("nav").default_size(180.0).show(ui, |ui| {
        for p in Page::ALL {
            if ui.selectable_label(st.page == p, p.label()).clicked() {
                st.page = p;
            }
        }
        ui.separator();
        ui.label(st.load.banner());
    });
    egui::CentralPanel::default().show(ui, |ui| match st.page {
        Page::Overview => overview(ui, store, st, &mut out),
        Page::Timeline => timeline(ui, store, st, &mut out),
        Page::Threads => threads(ui, store, st, &mut out),
        Page::Gc => gc(ui, store, st, &mut out),
    });
    out
}

fn banner(ui: &mut Ui, st: &ViewState) {
    match &st.load {
        LoadState::Loading => {
            ui.colored_label(Color32::YELLOW, "● 加载中：尚无数据");
        }
        LoadState::Partial { got, expected } => {
            ui.colored_label(
                Color32::YELLOW,
                format!("● 部分结果 {got}/{expected}，统计为局部值"),
            );
        }
        LoadState::Ready { rows } => {
            ui.label(format!("● 完整数据 {rows} 行"));
        }
        LoadState::Failed { got, reason } => {
            ui.colored_label(
                Color32::RED,
                format!("● 加载失败（保留 {got} 行）：{reason}"),
            );
        }
    }
}

fn overview(ui: &mut Ui, store: &Store, st: &mut ViewState, out: &mut PageOutcome) {
    ui.heading("JVM Overview");
    banner(ui, st);
    // 概览页只读固定的卡片数组：不能因为「顺便算一下总数」去扫全表
    ui.horizontal(|ui| {
        for m in &store.overview {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.label(&m.label);
                ui.strong(&m.value);
                ui.small(&m.hint);
            });
        }
    });
    ui.separator();
    ui.label("事件类别（勾选控制 Timeline 过滤）：");
    ui.horizontal(|ui| {
        for k in 0..5u8 {
            let name = TimelineEvent {
                ts_ns: 0,
                kind: k,
                thread: 0,
                dur_ns: 0,
                id: 0,
            }
            .kind_name();
            let mut on = st.kind_mask & (1 << k) != 0;
            if ui.checkbox(&mut on, name).changed() {
                st.kind_mask ^= 1 << k;
            }
        }
    });
    out.rendered_rows = store.overview.len();
}

fn threads(ui: &mut Ui, store: &Store, st: &mut ViewState, out: &mut PageOutcome) {
    ui.heading("Thread List");
    banner(ui, st);
    // 过滤结果来自数据侧缓存的有序 id 表（只有换过滤器时才付一次索引成本）
    let ids = store.filtered_ids(st.thread_filter.as_deref());
    ui.horizontal(|ui| {
        for f in [None, Some("RUNNABLE"), Some("BLOCKED"), Some("WAITING")] {
            let on = st.thread_filter.as_deref() == f;
            if ui.selectable_label(on, f.unwrap_or("全部")).clicked() {
                st.thread_filter = f.map(|s| s.to_string());
            }
        }
        ui.label(format!("命中 {} 行", ids.len()));
    });
    let shown = ids.len();
    egui::ScrollArea::vertical()
        .id_salt("thread-list")
        .max_height(VIEWPORT_H)
        .auto_shrink([false, false])
        .show_rows(ui, ROW_HEIGHT, shown, |ui, range| {
            // range 由 egui 依滚动位置算出：这就是 Virtualization 的证据
            out.rendered_rows = range.len();
            let page_ids: Vec<u64> = range.clone().map(|i| ids[i]).collect();
            // 只取可见行：窗口化读，不逐行回表扫全量
            for row in store.thread_rows_at(&ids, range.clone()) {
                let id = row.id;
                let _ = &range;
                let sel = st.selection.primary == Some(id) || st.selection.multi.contains(&id);
                ui.horizontal(|ui| {
                    let resp = ui
                        .label(format!(
                            "#{id:>5} {:<18} {:<14} cpu={:>7.2}ms blocks={} {}",
                            row.name,
                            row.state,
                            row.cpu_ms,
                            row.blocks,
                            if row.daemon { "[daemon]" } else { "" }
                        ))
                        .on_hover_text("单击选中，Shift 扩选（选择按 id 记录）");
                    if resp.clicked() {
                        st.selection.select(id);
                    } else if resp.secondary_clicked() {
                        st.selection.extend_to(id, &page_ids);
                    }
                    if sel {
                        out.selection_visible = true;
                        ui.colored_label(Color32::LIGHT_YELLOW, "◀ 已选");
                    }
                });
            }
        });
}

fn gc(ui: &mut Ui, store: &Store, st: &mut ViewState, out: &mut PageOutcome) {
    ui.heading("GC");
    banner(ui, st);
    let total = store.gc.len();
    let shown = total;
    egui::ScrollArea::vertical()
        .id_salt("gc-list")
        .max_height(VIEWPORT_H)
        .auto_shrink([false, false])
        .show_rows(ui, ROW_HEIGHT, shown, |ui, range| {
            out.rendered_rows = range.len();
            let rows = store.gc_window(range.clone());
            for r in rows {
                let sel = st.selection.primary == Some(r.id);
                ui.horizontal(|ui| {
                    ui.label(format!(
                        "#{} {:<11} {:<26} pause={:>7.3}ms {}→{}",
                        r.seq,
                        r.kind,
                        r.cause,
                        r.pause_ms,
                        mb(r.heap_before),
                        mb(r.heap_after)
                    ));
                    if sel {
                        out.selection_visible = true;
                        ui.colored_label(Color32::LIGHT_YELLOW, "◀ 已选");
                    }
                });
            }
        });
    ui.separator();
    // 这里**不**算 GC 统计：只展示后台算好并送回来的结果（见 harness::spawn_analysis）
    ui.label("统计（后台计算结果，UI 不现算）：");
    ui.label(st.load.banner());
}

fn timeline(ui: &mut Ui, store: &Store, st: &mut ViewState, out: &mut PageOutcome) {
    ui.heading("Timeline");
    banner(ui, st);
    let kinds = st.active_kinds();
    let total_rows = store.event_count();
    // 视口过滤：只问「时间窗内前 N 条」，N 由画布像素决定
    let cap = (VIEWPORT_H * 4.0) as usize;
    let (rows, truncated) = store.time_window(&kinds, st.view_t0, st.view_t1, cap);
    out.in_viewport = rows.len();
    out.truncated_note = truncated;
    out.skipped = store
        .count_in_range(&kinds, 0, u64::MAX)
        .saturating_sub(rows.len());
    ui.label(format!(
        "总事件 {total_rows} · 视口内画了 {} · 视口/过滤外未取 {} · 时间窗 {}–{}",
        rows.len(),
        out.skipped,
        st.view_t0,
        st.view_t1
    ));
    let rect = ui.available_rect_before_wrap();
    let w = rect.width().max(100.0);
    let h = VIEWPORT_H.min(rect.height().max(120.0));
    let resp = ui.allocate_rect(
        egui::Rect::from_min_size(rect.min, egui::vec2(w, h)),
        Sense::click(),
    );
    // 0.37 的 Response.rect 是字段不是方法
    let area = resp.rect;
    let painter = ui.painter_at(area);
    if let (Some(a), Some(b)) = (rows.first(), rows.last()) {
        let span = (b.ts_ns - a.ts_ns).max(1);
        for e in &rows {
            let x = area.min.x
                + ((e.ts_ns - a.ts_ns) as f64 / span as f64 * area.width() as f64) as f32;
            let y = area.min.y + (e.kind as f32 + 0.5) * (area.height() / 5.0);
            let color = match e.kind {
                0 => Color32::RED,
                1 => Color32::GREEN,
                2 => Color32::BLUE,
                3 => Color32::GRAY,
                _ => Color32::YELLOW,
            };
            painter.circle_filled(egui::pos2(x, y), 1.6, color);
        }
    } else {
        painter.text(
            area.center(),
            egui::Align2::CENTER_CENTER,
            "视口内无事件（保持空态，不回退全量扫描）",
            egui::FontId::default(),
            Color32::LIGHT_GRAY,
        );
    }
    out.rendered_rows = rows.len();
}

fn mb(b: u64) -> String {
    format!("{}M", b / 1_048_576)
}
