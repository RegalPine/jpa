//! 离屏帧循环与并发（§18.3 性能验证 + §18.5 第 3 条）。
//!
//! 帧时口径说明：本模块测的是 **`Context::run` 的 CPU 墙钟时间**，即
//! 「输入事件 → egui 排版 → 产出图元」这一段，不含 GPU 光栅化与呈现。
//! 这与 POC-07 的教训一致：必须先写清口径再报数字，否则「帧时 1.2 ms」
//! 会被读成「端到端 60 fps 有余」。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use crossbeam_channel::{bounded, Receiver};

use crate::data::{analyse_buckets, analyse_gc_stats, analyse_sort_threads, GcRow, TimelineEvent};
use crate::pages::{self, PageOutcome};
use crate::state::{Page, ViewState};
use crate::store::Store;
use crate::trace;
use crate::SCREEN;

/// 一帧的采样结果。
#[derive(Debug, Clone, Copy, Default)]
pub struct FrameSample {
    pub ms: f64,
    pub shapes: usize,
    pub rows_read: u64,
    /// 本线程（渲染线程）的分析调用——§18.5 第 2 条的断言对象
    pub analysis_calls: u64,
    /// 全进程分析调用增量（含后台 worker），只作负载披露
    pub analysis_all: u64,
    pub blocking_waits: u64,
    pub rendered_rows: usize,
}

/// 一帧的后台任务快照（页面渲染期间后台在算什么）。
pub struct Harness {
    pub store: Arc<Store>,
    pub state: ViewState,
}

impl Harness {
    pub fn new(rows: usize) -> Self {
        Self {
            store: Arc::new(Store::new(rows)),
            state: ViewState::default(),
        }
    }

    /// 渲染一帧并采样（每帧新建 Context，验证冷启动）。
    pub fn frame(&mut self) -> FrameSample {
        let ctx = egui::Context::default();
        self.frame_with(&ctx)
    }

    /// 用给定 Context 渲染（跨帧保留 egui 内部记忆时才需要）。
    pub fn frame_with(&mut self, ctx: &egui::Context) -> FrameSample {
        let before = trace::snapshot();
        let start = std::time::Instant::now();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_max(
                egui::Pos2::ZERO,
                egui::pos2(SCREEN.0, SCREEN.1),
            )),
            ..Default::default()
        };
        // 先克隆 Arc，避免同一个 self 的可变借用与不可变借用重叠
        let store = Arc::clone(&self.store);
        let mut outcome = PageOutcome::default();
        let st = &mut self.state;
        let mut output = ctx.run_ui(input, |ui| {
            outcome = pages::render(ui, &store, st);
        });
        // egui 0.37 要求每帧的纹理增量必须被消费，否则 drop 时 panic
        // （离屏路径没有渲染器，显式清空——app-desktop 同一处理）。
        output.textures_delta.clear();
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        let shapes = output.shapes.len();
        let d = trace::snapshot().delta(&before);
        trace::note_frame();
        FrameSample {
            ms,
            shapes,
            rows_read: d.rows,
            analysis_calls: d.analysis,
            analysis_all: d.analysis,
            blocking_waits: d.blocking,
            rendered_rows: outcome.rendered_rows,
        }
    }
}

/// 连续跑 `n` 帧，返回采样序列（第一帧含冷启动，统计时应剔除）。
pub fn bench(store: Arc<Store>, page: Page, n: usize) -> Vec<FrameSample> {
    let ctx = egui::Context::default();
    let mut st = ViewState {
        page,
        ..Default::default()
    };
    let mut out = Vec::new();
    for _i in 0..n {
        let before = trace::snapshot();
        let start = std::time::Instant::now();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_max(
                egui::Pos2::ZERO,
                egui::pos2(SCREEN.0, SCREEN.1),
            )),
            ..Default::default()
        };
        let mut outcome = PageOutcome::default();
        let mut output = ctx.run_ui(input, |ui| {
            outcome = pages::render(ui, &store, &mut st);
        });
        output.textures_delta.clear();
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        let d = trace::snapshot().delta(&before);
        trace::note_frame();
        out.push(FrameSample {
            ms,
            shapes: output.shapes.len(),
            rows_read: d.rows,
            analysis_calls: d.analysis,
            analysis_all: d.analysis,
            blocking_waits: d.blocking,
            rendered_rows: outcome.rendered_rows,
        });
        // 滚动一下，验证虚拟化窗口确实随位置变化
        st.scroll_y += 120.0;
    }
    out
}

/// 后台任务句柄：跑重分析并把结果送回。
pub struct Background {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
    rx: Receiver<BgResult>,
    pub spawned_ms: f64,
}

#[derive(Debug, Clone)]
pub enum BgResult {
    Buckets(Vec<(u64, u32)>),
    GcStats(f64, usize),
    ThreadsSorted(usize),
}

impl Background {
    /// 启动后台分析线程。`rounds` 控制重复次数，用于覆盖整段帧循环。
    pub fn spawn(store: Arc<Store>, rounds: usize, work_ms: u64) -> Self {
        let (tx, rx) = bounded::<BgResult>(8);
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let handle = std::thread::spawn(move || {
            for _ in 0..rounds {
                if stop2.load(Ordering::Relaxed) {
                    return;
                }
                let ev: Vec<TimelineEvent> = store.events.clone();
                let b = analyse_buckets(&ev, 1_000_000);
                let _ = tx.send(BgResult::Buckets(b));
                let mut th = store.threads.clone();
                analyse_sort_threads(&mut th);
                let _ = tx.send(BgResult::ThreadsSorted(th.len()));
                let gc: Vec<GcRow> = store.gc.clone();
                let (t, n) = analyse_gc_stats(&gc);
                let _ = tx.send(BgResult::GcStats(t, n));
                std::thread::sleep(std::time::Duration::from_millis(work_ms));
            }
        });
        Self {
            stop,
            handle: Some(handle),
            rx,
            spawned_ms: 0.0,
        }
    }

    /// **非阻塞**取结果：UI 侧只 `try_recv`，取不到就维持 Loading/Partial 状态。
    /// 这条是 §18.5 第 3 条的实现约束（不许 `recv()` 阻塞帧循环）。
    pub fn poll(&self) -> Vec<BgResult> {
        let mut out = Vec::new();
        while let Ok(r) = self.rx.try_recv() {
            out.push(r);
        }
        out
    }

    /// 反面样本：证明「如果用同步等待会阻塞」，供断言对比使用。
    pub fn blocking_recv(&self) -> Option<BgResult> {
        trace::note_blocking_wait();
        self.rx.recv().ok()
    }

    pub fn shutdown(self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle {
            let _ = h.join();
        }
    }
}

/// 并发实验：后台持续做重分析的同时渲染 N 帧。
pub fn bench_with_background(
    store: Arc<Store>,
    page: Page,
    n: usize,
    rounds: usize,
) -> (Vec<FrameSample>, Vec<FrameSample>) {
    let idle = bench(store.clone(), page, n);
    let bg = Background::spawn(store.clone(), rounds, 5);
    let busy = bench(store.clone(), page, n);
    // 帧循环期间必须只用非阻塞取数
    let _ = bg.poll();
    bg.shutdown();
    (idle, busy)
}

pub fn median_ms(v: &[FrameSample]) -> f64 {
    let mut s: Vec<f64> = v.iter().skip(1).map(|f| f.ms).collect();
    if s.is_empty() {
        return v.first().map(|f| f.ms).unwrap_or(0.0);
    }
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    s[s.len() / 2]
}

pub fn worst_ms(v: &[FrameSample]) -> f64 {
    v.iter().skip(1).map(|f| f.ms).fold(0.0_f64, f64::max)
}

pub fn total_rows_read(v: &[FrameSample]) -> u64 {
    v.iter().map(|f| f.rows_read).sum()
}

pub fn total_analysis(v: &[FrameSample]) -> u64 {
    v.iter().map(|f| f.analysis_calls).sum()
}

pub fn max_shapes(v: &[FrameSample]) -> usize {
    v.iter().map(|f| f.shapes).max().unwrap_or(0)
}

/// 当前驻留集（字节），复用 POC-07 已验证的口径。
pub fn rss_bytes() -> u64 {
    poc_07_storage::metrics::current_rss_bytes()
}
