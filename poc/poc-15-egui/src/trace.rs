//! 运行期调用图探针（§18.5 第 2/3 条的证明手段）。
//!
//! 为什么不用静态检查：Rust 里「页面函数没有直接调用分析函数」可以靠拆模块勉强保证，
//! 但**间接调用**（页面 → 格式化 → 聚合）一眼看不出来，而且改一版就失效。
//! 这里改成运行时探针：分析函数与数据源各自打点，一帧结束时看计数器动了多少。
//!
//! ## 为什么行数是线程局部而不是全局
//!
//! 第一版把计数器做成全局原子量，结果同一测试二进制里**并发运行的其它测试**
//! （也在渲染、也在跑后台 worker）把计数混了进来，Timeline 一帧「读了 2428 行」
//! 其中 28 行是别的测试读的——断言红得毫无道理，更糟的是这种污染会**双向**发生：
//! 真超限也可能被别人掩盖成通过。
//!
//! 因此帧内口径（行数 / UI 分析 / 阻塞）一律用 **thread-local**：谁渲染谁计数。
//! 只保留一个全局原子量 [`ANALYSIS_CALLS`] 用于披露「整个进程一共做了多少重分析」，
//! 那个数字本来就跨线程，不需要归属。

use std::cell::Cell;

thread_local! {
    static ROWS: Cell<u64> = const { Cell::new(0) };
    static ANALYSIS_UI: Cell<u64> = const { Cell::new(0) };
    static FRAMES: Cell<u64> = const { Cell::new(0) };
    static BLOCKING: Cell<u64> = const { Cell::new(0) };
}

use std::sync::atomic::{AtomicU64, Ordering};

/// 全进程的重分析调用总数（跨线程，仅作负载披露）。
static ANALYSIS_CALLS: AtomicU64 = AtomicU64::new(0);

/// 记录一次「重分析」调用。分析函数**必须**在第一行调用它。
///
/// UI 计数只在**本线程**累加：后台 worker 调用同一个函数时不会污染帧内断言，
/// 这正是 §18.5 第 2 条要区分的两件事（UI 现算 = 缺陷，后台算 = 要求）。
pub fn note_analysis(name: &str) {
    let _ = name;
    ANALYSIS_CALLS.fetch_add(1, Ordering::Relaxed);
    ANALYSIS_UI.with(|c| c.set(c.get() + 1));
}

/// 记录一次取行。
pub fn note_rows(n: u64) {
    ROWS.with(|c| c.set(c.get() + n));
}

/// 记录一次帧渲染。
pub fn note_frame() {
    FRAMES.with(|c| c.set(c.get() + 1));
}

/// 记录一次「UI 线程同步等待后台结果」。
pub fn note_blocking_wait() {
    BLOCKING.with(|c| c.set(c.get() + 1));
}

/// 本线程当前的计数快照。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    /// 本线程的分析调用（渲染线程上 = 帧内现算；后台线程上 = 正常负载）
    pub analysis: u64,
    pub rows: u64,
    pub frames: u64,
    pub blocking: u64,
}

pub fn snapshot() -> Counts {
    Counts {
        analysis: ANALYSIS_UI.with(|c| c.get()),
        rows: ROWS.with(|c| c.get()),
        frames: FRAMES.with(|c| c.get()),
        blocking: BLOCKING.with(|c| c.get()),
    }
}

/// 全进程分析调用总数。
pub fn total_analysis_calls() -> u64 {
    ANALYSIS_CALLS.load(Ordering::Relaxed)
}

impl Counts {
    /// 本线程两次快照之差。
    pub fn delta(&self, before: &Counts) -> Counts {
        Counts {
            analysis: self.analysis.saturating_sub(before.analysis),
            rows: self.rows.saturating_sub(before.rows),
            frames: self.frames.saturating_sub(before.frames),
            blocking: self.blocking.saturating_sub(before.blocking),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_are_monotonic_and_delta_works() {
        let a = snapshot();
        note_analysis("aggregate");
        note_rows(7);
        note_frame();
        let d = snapshot().delta(&a);
        assert_eq!(d.analysis, 1);
        assert_eq!(d.rows, 7);
        assert_eq!(d.frames, 1);
        assert_eq!(d.blocking, 0);
        // 增量不可能为负（saturating）
        assert_eq!(a.delta(&snapshot()).analysis, 0);
    }

    #[test]
    fn blocking_wait_is_counted_separately() {
        let a = snapshot();
        note_blocking_wait();
        let d = snapshot().delta(&a);
        assert_eq!(d.blocking, 1);
        assert_eq!(d.analysis, 0, "阻塞计数不能污染分析计数");
    }

    /// 关键性质：**别的线程读数不会进到本线程的计数里**。
    ///
    /// 没有这条，帧内断言会因为并发测试互相污染（本轮真实踩过：
    /// Timeline 一帧报 2428 行，其中 28 行是另一个测试读的）。
    #[test]
    fn counters_are_thread_local() {
        let a = snapshot();
        note_rows(100);
        let h = std::thread::spawn(|| {
            // 另一线程大量读数，不应影响主线程
            for _ in 0..50 {
                note_rows(999);
                note_analysis("other");
            }
            snapshot().rows
        });
        let theirs = h.join().unwrap();
        let d = snapshot().delta(&a);
        assert_eq!(d.rows, 100, "本线程读数被并发污染：{d:?}");
        assert_eq!(theirs, 50 * 999);
        assert!(
            total_analysis_calls() >= 50,
            "全局计数应当反映所有线程的分析调用"
        );
    }
}
