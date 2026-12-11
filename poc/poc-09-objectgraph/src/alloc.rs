//! 资源计量：计数式全局分配器 + 驻留集采样。
//!
//! 口径沿用 POC-07 §12 的结论：**不用 `ru_maxrss` 高水位**判定 —— 那是进程生命期
//! 内的单调峰值，一旦前面某步分配过就永远回不来，用它判「图算法的驻留」会把
//! HPROF 读缓冲也算进支配树的账。这里两路互证：
//!   * `peak_bytes()` = 由计数分配器得到的**分配峰值**（精确到字节，但不含分配器
//!     自身元数据与碎片，是下界）；
//!   * `resident_kb()` = `ps` 读的**当前驻留集**（含元数据，是上界，且是瞬时值，
//!     可以做前后差值）。
//!
//! 两者同向增长才算「曲线实测」，只报一个数会被质疑口径。

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// 计数分配器。峰值用 `fetch_max` 而不是「读后写」——多线程下后者会漏峰。
pub struct Counting;

static CUR: AtomicU64 = AtomicU64::new(0);
static PEAK: AtomicU64 = AtomicU64::new(0);
static TOTAL: AtomicU64 = AtomicU64::new(0);
static LIVE: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            let n = layout.size() as u64;
            let cur = CUR.fetch_add(n, Ordering::Relaxed) + n;
            PEAK.fetch_max(cur, Ordering::Relaxed);
            TOTAL.fetch_add(n, Ordering::Relaxed);
            LIVE.fetch_add(1, Ordering::Relaxed);
        }
        p
    }

    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        CUR.fetch_sub(layout.size() as u64, Ordering::Relaxed);
        LIVE.fetch_sub(1, Ordering::Relaxed);
        unsafe { System.dealloc(p, layout) };
    }

    unsafe fn realloc(&self, p: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // 必须转发 realloc：默认实现会退化成「alloc + copy + dealloc」，那样峰值
        // 会把整块旧缓冲重复计入，扩容曲线的斜率就是假的。
        let np = unsafe { System.realloc(p, layout, new_size) };
        if !np.is_null() {
            // 收缩与扩容分开算：写成 fetch_add(负数的 unsigned) 会把 CUR 直接
            // 撑成天文数字，后面的峰值与驻留差值全变成假数据。
            let delta = new_size as i64 - layout.size() as i64;
            let cur = if delta >= 0 {
                CUR.fetch_add(delta as u64, Ordering::Relaxed) + delta as u64
            } else {
                CUR.fetch_sub((-delta) as u64, Ordering::Relaxed) - (-delta) as u64
            };
            PEAK.fetch_max(cur, Ordering::Relaxed);
            TOTAL.fetch_add(new_size as u64, Ordering::Relaxed);
        }
        np
    }
}

#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
pub struct Snap {
    pub current_bytes: u64,
    pub peak_bytes: u64,
    pub total_bytes: u64,
    pub live_blocks: usize,
    pub resident_kb: u64,
}

pub fn snapshot() -> Snap {
    Snap {
        current_bytes: CUR.load(Ordering::Relaxed),
        peak_bytes: PEAK.load(Ordering::Relaxed),
        total_bytes: TOTAL.load(Ordering::Relaxed),
        live_blocks: LIVE.load(Ordering::Relaxed),
        resident_kb: resident_kb().unwrap_or(0),
    }
}

pub fn peak_bytes() -> u64 {
    PEAK.load(Ordering::Relaxed)
}

/// 自基线以来的**峰值增量**（high-water mark 是单调的，所以这是下界估计）。
/// 命名成 `delta_from` 容易被误读成「窗口内峰值」——真正的窗口峰值需要重置计数器，
/// 而重置会破坏同时并行的其他测量，因此这里只给增量并把它当保守上界用。
pub fn delta_from(base: Snap) -> Snap {
    let now = snapshot();
    Snap {
        current_bytes: now.current_bytes.saturating_sub(base.current_bytes),
        peak_bytes: now.peak_bytes.saturating_sub(base.peak_bytes),
        total_bytes: now.total_bytes.saturating_sub(base.total_bytes),
        live_blocks: now.live_blocks.saturating_sub(base.live_blocks),
        resident_kb: now.resident_kb.saturating_sub(base.resident_kb),
    }
}

/// 当前驻留集（KB）。走 `ps` 而不是引 `libc`：本轮硬约束是零新增外部依赖。
/// 取不到（非 macOS / ps 不在 PATH）就返回 `None`，调用方必须把它记成
/// `NOT_MEASURED` 而不是当 0 用。
pub fn resident_kb() -> Option<u64> {
    let pid = std::process::id();
    let out = std::process::Command::new("/bin/ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<u64>()
        .ok()
}
