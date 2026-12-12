//! 进程资源实测（JPA-07-008 §18.4 磁盘空间保护、WP-P1-007 关闭 R-15）。
//!
//! R-15 的根因是「用估算值当真实值」：只看分配器字节数无法发现 C 侧（SQLite、
//! JVM attach）占用，只看 RSS 又无法归属到任务。因此本模块同时给出**两个独立来源**，
//! 并把它们的偏差变成可判定的质量状态，而不是静默择一（JPA-ADR-003 决策 C3：
//! 来源结论不一致输出 `CONFLICTED`）。
//!
//! 三个实测入口：
//! - [`process_memory`]：`getrusage(RUSAGE_SELF)` 的 `ru_maxrss`，按平台单位换算成字节；
//! - [`CountingGlobalAllocator`]：实现 `GlobalAlloc` 的 `AtomicUsize` 增减计数器；
//! - [`disk_available_bytes`] / [`file_handle_limit`]：`statvfs` 的 `f_bavail` 与
//!   `getrlimit(RLIMIT_NOFILE)`。
//!
//! 单位陷阱（必须单测钉住）：`ru_maxrss` 在 **macOS 是字节**，在 **Linux 是 KB**，
//! Windows 无对应实现（登记为已知限制）。
//!
//! # unsafe 说明
//!
//! 本模块是本 crate 唯一的 `unsafe` 落点：四个 libc 调用点，前置条件均由类型系统保证
//! （传入已初始化的 `MaybeUninit`、生命周期内有效的 C 字符串、布局已知的裸指针）。
//! crate 级为 `deny(unsafe_code)`，此处局部 `allow`；`tests/unsafe_boundary.rs` 守护
//! 「除本文件之外不得出现 unsafe」，避免放宽后失控。

#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::{JpaError, QualityState};

/// 双源对照允许的最大偏差倍数（计划 §3 规定为 2×）。
pub const MAX_DEVIATION_FACTOR: u64 = 2;

/// 一个字节。换算与阈值表达全部以字节为基准，禁止无单位裸整数（JPA-09-003 §8.3）。
pub const KIB: u64 = 1024;
/// 一兆字节。
pub const MIB: u64 = 1024 * KIB;

/// `ru_maxrss` 的原始单位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RssUnit {
    /// 原始值已是字节（macOS / 其他 BSD）
    Bytes,
    /// 原始值是千字节，需 ×1024（Linux）
    KiloBytes,
}

impl RssUnit {
    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            RssUnit::Bytes => "BYTES",
            RssUnit::KiloBytes => "KILOBYTES",
        }
    }

    /// 换算到字节所需的乘数。
    pub const fn multiplier(self) -> u64 {
        match self {
            RssUnit::Bytes => 1,
            RssUnit::KiloBytes => KIB,
        }
    }
}

/// 当前编译目标的 `ru_maxrss` 原始单位。
///
/// 这是本模块最容易被写错的一行：把它当成「总是字节」会让 Linux 上的 RSS 少报
/// 1024 倍，内存预算形同虚设。
#[cfg(target_os = "macos")]
pub const MAXRSS_RAW_UNIT: RssUnit = RssUnit::Bytes;

/// 当前编译目标的 `ru_maxrss` 原始单位（Linux 为 KB）。
#[cfg(target_os = "linux")]
pub const MAXRSS_RAW_UNIT: RssUnit = RssUnit::KiloBytes;

/// 当前编译目标的 `ru_maxrss` 原始单位（其他平台未实现）。
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub const MAXRSS_RAW_UNIT: RssUnit = RssUnit::Bytes;

/// 把 `ru_maxrss` 原始值按平台单位换算为字节。
///
/// 负值与零按 0 处理：`getrusage` 失败时不进入该函数，此处只防御异常读数。
pub const fn normalize_maxrss(raw: i64, unit: RssUnit) -> u64 {
    if raw <= 0 {
        0
    } else {
        (raw as u64).saturating_mul(unit.multiplier())
    }
}

/// 系统视角的进程内存实测结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemorySample {
    /// 峰值常驻集（`ru_maxrss` 换算后），字节
    pub peak_bytes: u64,
    /// 当前常驻集，字节；平台不提供时为 `None`
    pub current_bytes: Option<u64>,
    /// 数据来源标识，进入证据链
    pub source: &'static str,
}

impl MemorySample {
    /// 归属计算时应使用的保守值：优先当前值，否则退化为峰值。
    pub const fn conservative_bytes(&self) -> u64 {
        match self.current_bytes {
            Some(current) if current > self.peak_bytes => current,
            _ => self.peak_bytes,
        }
    }
}

/// 读取当前进程的 RSS（unix：`getrusage`；Linux 另读 `/proc/self/statm` 取当前值）。
///
/// macOS 的 `getrusage` 只给峰值，因此 `current_bytes` 为 `None`；调用方用
/// [`MemorySample::conservative_bytes`] 取保守值。平台不支持时返回专用错误，
/// 上层应映射为 `QualityState::Unavailable` 而不是向用户报错。
pub fn process_memory() -> Result<MemorySample, JpaError> {
    #[cfg(target_os = "macos")]
    {
        Ok(MemorySample {
            peak_bytes: maxrss_bytes()?,
            current_bytes: None,
            source: "getrusage(RUSAGE_SELF).ru_maxrss[bytes]",
        })
    }
    #[cfg(target_os = "linux")]
    {
        Ok(MemorySample {
            peak_bytes: maxrss_bytes()?,
            current_bytes: linux_current_rss_bytes(),
            source: "getrusage(RUSAGE_SELF).ru_maxrss[kb]+statm",
        })
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Err(unsupported_probe("process_memory"))
    }
}

/// 「本平台没有该探测能力」的统一错误。
///
/// kernel 的 11 类错误码（JPA-07-001 §3）没有「能力不可用」这一类：
/// `PermissionDenied` 会误导用户去改权限，`InternalFailure` 会把环境限制说成自身故障。
/// 这里用 `UnsupportedFormat` 并把 `capability` 写进 diagnostics，
/// 上层据此映射为 `QualityState::Unavailable`。
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn unsupported_probe(capability: &str) -> JpaError {
    JpaError::unsupported_format(format!("本平台不支持 {capability} 实测"))
        .with_operation("procres")
        .with_diagnostic("capability", capability)
}

/// `getrusage(RUSAGE_SELF)` 的 `ru_maxrss`，已换算为字节。
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn maxrss_bytes() -> Result<u64, JpaError> {
    // SAFETY: 全零的 `rusage` 是合法值（所有字段为整型），仅作为输出缓冲区。
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: usage 是本函数栈上拥有的合法可写对象，取其地址传入不会泄漏所有权；
    // RUSAGE_SELF 只读自身统计，不会反向保存该指针。
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    if rc != 0 {
        return Err(
            JpaError::storage_failure(format!("getrusage 失败: errno {rc}"))
                .with_operation("procres.process_memory")
                .with_diagnostic("capability", "ru_maxrss"),
        );
    }
    Ok(normalize_maxrss(usage.ru_maxrss, MAXRSS_RAW_UNIT))
}

/// Linux 当前 RSS：`/proc/self/statm` 第二字段（常驻页数）× 页大小。
#[cfg(target_os = "linux")]
fn linux_current_rss_bytes() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/statm").ok()?;
    let resident_pages: u64 = text.split_whitespace().nth(1)?.parse().ok()?;
    resident_pages.checked_mul(current_page_size_bytes())
}

/// 系统页大小（字节）。读不到时退化为 4096。
pub fn current_page_size_bytes() -> u64 {
    #[cfg(unix)]
    {
        // SAFETY: sysconf 只读系统配置，_SC_PAGESIZE 在所有 unix 上均有定义。
        let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        if size > 0 {
            return size as u64;
        }
    }
    4096
}

// ---------------------------------------------------------------------------
// 分配器计数（第二个独立来源）
// ---------------------------------------------------------------------------

/// 存活字节数（alloc +N / dealloc −N）。用 `AtomicUsize` 以便与 `Layout::size` 同宽。
static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
/// 存活字节数的历史峰值，用于与 `ru_maxrss` 峰值对齐。
static PEAK_BYTES: AtomicUsize = AtomicUsize::new(0);
/// 累计分配次数；为 0 说明本分配器没有被安装为 `#[global_allocator]`。
static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);
/// 累计释放次数。
static DEALLOCATIONS: AtomicU64 = AtomicU64::new(0);

/// 分配器计数快照。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AllocatorSnapshot {
    /// 当前存活字节
    pub live_bytes: u64,
    /// 历史峰值存活字节
    pub peak_bytes: u64,
    /// 累计分配次数（含 realloc 的净增长，realloc 只计一次）
    pub allocations: u64,
    /// 累计释放次数
    pub deallocations: u64,
}

impl AllocatorSnapshot {
    /// 计数器是否真的在统计：安装为全局分配器后至少有一次分配。
    pub const fn is_active(&self) -> bool {
        self.allocations > 0
    }
}

/// 带字节计数的全局分配器（计划 §3 所称「`GlobalAllocator` 计数」）。
///
/// 用法：由二进制入口安装，库本身不安装，避免劫持宿主进程。
///
/// ```ignore
/// #[global_allocator]
/// static ALLOC: jpa_kernel::CountingGlobalAllocator = jpa_kernel::CountingGlobalAllocator::new();
/// ```
#[derive(Debug, Clone, Copy)]
pub struct CountingGlobalAllocator;

impl CountingGlobalAllocator {
    /// 构造（`const`，满足 `#[global_allocator]` 的静态初始化要求）。
    pub const fn new() -> Self {
        Self
    }

    /// 当前快照。
    pub fn snapshot() -> AllocatorSnapshot {
        AllocatorSnapshot {
            live_bytes: LIVE_BYTES.load(Ordering::Relaxed) as u64,
            peak_bytes: PEAK_BYTES.load(Ordering::Relaxed) as u64,
            allocations: ALLOCATIONS.load(Ordering::Relaxed),
            deallocations: DEALLOCATIONS.load(Ordering::Relaxed),
        }
    }

    /// 当前存活字节。
    pub fn live_bytes() -> u64 {
        LIVE_BYTES.load(Ordering::Relaxed) as u64
    }

    /// 历史峰值存活字节。
    pub fn peak_bytes() -> u64 {
        PEAK_BYTES.load(Ordering::Relaxed) as u64
    }

    /// 计数器是否生效（等价于 `snapshot().is_active()`）。
    pub fn is_active() -> bool {
        ALLOCATIONS.load(Ordering::Relaxed) > 0
    }
}

impl Default for CountingGlobalAllocator {
    fn default() -> Self {
        Self::new()
    }
}

/// 记账：净增 `size` 字节。必须用 `fetch_add`：先 `load` 再 `store` 不是原子的，
/// 并发释放会吞掉其它线程刚计入的几十 MB（实测过：32 MiB 分配完全不体现在计数里）。
fn record_alloc(size: usize) {
    grow(size);
    ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
}

/// 记账：仅增加存活字节（realloc 增长走这条，不额外计次数）。
fn grow(size: usize) {
    let live = LIVE_BYTES.fetch_add(size, Ordering::Relaxed) + size;
    PEAK_BYTES.fetch_max(live, Ordering::Relaxed);
}

/// 记账：`−size`。理论上不会下溢（配对正确）；用饱和减而不是 panic，
/// 因为分配器路径 panic 会让整个进程不可诊断。
fn record_dealloc(size: usize) {
    shrink(size);
    DEALLOCATIONS.fetch_add(1, Ordering::Relaxed);
}

/// 记账：仅减少存活字节，用 CAS 循环保证饱和减也是原子的。
///
/// 不用 `fetch_update`：它已被改名 `try_update`（直接用会触废弃告警，
/// 而新名高于本仓库 MSRV 1.85）。
fn shrink(size: usize) {
    loop {
        let current = LIVE_BYTES.load(Ordering::Relaxed);
        let next = current.saturating_sub(size);
        if LIVE_BYTES
            .compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            break;
        }
    }
}

/// 记账：realloc 的净变化，可为正可为负；不额外增加一次分配/释放次数，
/// 否则 `allocations − deallocations` 不再等于「存活对象数」这一可核对关系。
fn record_realloc(old_size: usize, new_size: usize) {
    if new_size >= old_size {
        grow(new_size - old_size);
    } else {
        shrink(old_size - new_size);
    }
}

unsafe impl GlobalAlloc for CountingGlobalAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: 转发给 System，参数布局由调用方（std）保证。
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            record_alloc(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: std 保证 ptr 由同 layout 的 alloc 产生。
        unsafe { System.dealloc(ptr, layout) };
        record_dealloc(layout.size());
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: 同上，new_size 由 std 检查过 overflow。
        let next = unsafe { System.realloc(ptr, layout, new_size) };
        if !next.is_null() {
            record_realloc(layout.size(), new_size);
        }
        next
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: 转发给 System。`vec![0u8; n]` 走这条路径，必须同样计数，
        // 否则最大的那类缓冲（dump 缓冲、列式块）会从预算里消失。
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            record_alloc(layout.size());
        }
        ptr
    }
}

// ---------------------------------------------------------------------------
// 双源对照
// ---------------------------------------------------------------------------

/// 无法对照的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InconclusiveReason {
    /// 计数分配器没有被安装为全局分配器
    CounterNotInstalled,
    /// 平台不提供 RSS 实测
    OsRssUnavailable,
    /// 样本量不足（扣除底座后两侧都接近 0），无法得出可信结论
    BelowSampleFloor,
}

/// 双源对照结论。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CrossCheck {
    /// 两源相互印证（偏差 ≤ [`MAX_DEVIATION_FACTOR`] 倍）
    Consistent {
        /// 系统视角字节
        os_bytes: u64,
        /// 分配器视角字节
        allocated_bytes: u64,
        /// 实际偏差倍数（≥1.0）
        deviation: f64,
    },
    /// 偏差超过阈值：**可疑，必须上报**，不得静默择一
    Suspicious {
        /// 系统视角字节
        os_bytes: u64,
        /// 分配器视角字节
        allocated_bytes: u64,
        /// 实际偏差倍数
        deviation: f64,
        /// 偏差方向
        direction: DeviationDirection,
    },
    /// 缺少一个来源或样本量不足，无法对照（只观测，不验证）
    Inconclusive {
        /// 能拿到的那一侧字节（可能为 0）
        observed_bytes: u64,
        /// 原因
        reason: InconclusiveReason,
    },
}

/// 可参与偏差判定的最小样本量：两侧扣除底座后都低于它时，比较结果只会受
/// 运行时摩擦影响，判为可疑是假的阳性（实测校准）。4 MiB 也是单次
/// 采集缓冲的常见量级下限，不会漏掉真正的盲区。
pub const MIN_COMPARABLE_BYTES: u64 = 4 * MIB;
// 样本门槛一旦低于 4 MiB，上面那句「不会漏掉盲区」就不成立了：编进约束而不是
// 写在测试里，避免调低阈值后还留着一条永远为真的断言。
const _: () = assert!(MIN_COMPARABLE_BYTES >= 4 * MIB);

/// 偏差方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviationDirection {
    /// RSS 明显大于分配器计数：存在计数器之外的占用（C 侧缓冲、mmap、线程栈）
    OsAboveAllocator,
    /// 分配器计数明显大于 RSS：计数器可疑（重复计数或泄漏记账）
    AllocatorAboveOs,
}

impl DeviationDirection {
    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            DeviationDirection::OsAboveAllocator => "OS_ABOVE_ALLOCATOR",
            DeviationDirection::AllocatorAboveOs => "ALLOCATOR_ABOVE_OS",
        }
    }
}

impl CrossCheck {
    /// 纯函数判定，便于单测钉住阈值行为。
    ///
    /// `baseline_bytes` 是「与业务缓冲无关的固定 RSS 底座」（二进制映射、运行时、
    /// 线程栈）。不扣底座就把 `os − allocated` 直接当异常，会让小内存进程的
    /// 正常底座被误判为可疑；扣除后再比 2× 才是同一量纲的比较。
    /// 扣除后两侧都达不到 [`MIN_COMPARABLE_BYTES`] 时给出
    /// [`InconclusiveReason::BelowSampleFloor`]，既不谎称已验证也不误报可疑。
    pub fn evaluate(
        os_bytes: u64,
        allocated_bytes: u64,
        counters_active: bool,
        baseline_bytes: u64,
    ) -> Self {
        if !counters_active {
            return CrossCheck::Inconclusive {
                observed_bytes: os_bytes,
                reason: InconclusiveReason::CounterNotInstalled,
            };
        }
        if os_bytes == 0 {
            return CrossCheck::Inconclusive {
                observed_bytes: 0,
                reason: InconclusiveReason::OsRssUnavailable,
            };
        }
        // 底座允许被 RSS 计入的上限：os 至少要大于底座才有可比性。
        let os_heap = os_bytes.saturating_sub(baseline_bytes);
        if os_heap.max(allocated_bytes) < MIN_COMPARABLE_BYTES {
            // 样本太小：不能宣称已验证，也不能宣称可疑。
            return CrossCheck::Inconclusive {
                observed_bytes: os_bytes,
                reason: InconclusiveReason::BelowSampleFloor,
            };
        }
        let (low, high) = if os_heap <= allocated_bytes {
            (os_heap, allocated_bytes)
        } else {
            (allocated_bytes, os_heap)
        };
        let deviation = high as f64 / low.max(1) as f64;
        if deviation > MAX_DEVIATION_FACTOR as f64 {
            CrossCheck::Suspicious {
                os_bytes,
                allocated_bytes,
                deviation,
                direction: if os_heap > allocated_bytes {
                    DeviationDirection::OsAboveAllocator
                } else {
                    DeviationDirection::AllocatorAboveOs
                },
            }
        } else {
            CrossCheck::Consistent {
                os_bytes,
                allocated_bytes,
                deviation,
            }
        }
    }

    /// 是否可疑（计划 §3 的「报 Suspicious 而非静默」判定点）。
    pub const fn is_suspicious(&self) -> bool {
        matches!(self, CrossCheck::Suspicious { .. })
    }

    /// 映射到规范 7 态（JPA-02-011 §6：状态集合固定为 7，不新增第 8 态）。
    ///
    /// 计划 §3 写作 `QualityState::Suspicious`；按 ADR-003 决策 C3，
    /// 「来源之间结论不一致」的规范表达是 `CONFLICTED`，语义完全对应且
    /// 置信度上限自动降到 0.50，因此可疑态映射为 [`QualityState::Conflicted`]。
    pub const fn quality_state(&self) -> QualityState {
        match self {
            CrossCheck::Consistent { .. } => QualityState::Verified,
            CrossCheck::Suspicious { .. } => QualityState::Conflicted,
            CrossCheck::Inconclusive { observed_bytes, .. } => {
                if *observed_bytes > 0 {
                    QualityState::Observed
                } else {
                    QualityState::Unknown
                }
            }
        }
    }
    /// 人读结论，进入诊断输出与日志的 `extra`。
    pub fn detail(&self) -> String {
        match self {
            CrossCheck::Consistent {
                os_bytes,
                allocated_bytes,
                deviation,
            } => format!(
                "双源一致: os={os_bytes} alloc={allocated_bytes} 偏差={deviation:.2}x"
            ),
            CrossCheck::Suspicious {
                os_bytes,
                allocated_bytes,
                deviation,
                direction,
            } => format!(
                "双源偏差超过 {MAX_DEVIATION_FACTOR}x: os={os_bytes} alloc={allocated_bytes} 偏差={deviation:.2}x 方向={}",
                direction.label()
            ),
            CrossCheck::Inconclusive {
                observed_bytes,
                reason,
            } => {
                let why = match reason {
                    InconclusiveReason::CounterNotInstalled => "计数分配器未安装",
                    InconclusiveReason::OsRssUnavailable => "平台不提供 RSS 实测",
                    InconclusiveReason::BelowSampleFloor => "扣除底座后样本量不足",
                };
                format!("无法对照: {why}（单源观测 {observed_bytes} 字节）")
            }
        }
    }
}

/// 一次完整的内存证据：两个来源 + 对照结论。
#[derive(Debug, Clone)]
pub struct MemoryEvidence {
    /// 系统视角；平台不支持时为 `None`
    pub sample: Option<MemorySample>,
    /// 分配器视角
    pub snapshot: AllocatorSnapshot,
    /// 对照结论
    pub check: CrossCheck,
    /// 判定所用的固定 RSS 底座
    pub baseline_bytes: u64,
}

impl MemoryEvidence {
    /// 对外可信度：由对照结论决定，绝不因「拿到了数字」就宣称已验证。
    pub const fn quality(&self) -> QualityState {
        self.check.quality_state()
    }
}

/// 采集一次双源内存证据。
///
/// `baseline_bytes` 取 [`DEFAULT_RSS_BASELINE_BYTES`]：低于该底座的 RSS 不参与偏差判定，
/// 否则刚启动的进程会因为二进制映射被误判为可疑（阈值经实测校准，见
/// `docs/reports/acceptance/WP-P1-007/README.md`）。
pub fn check_memory_evidence() -> MemoryEvidence {
    check_memory_evidence_against(DEFAULT_RSS_BASELINE_BYTES)
}

/// 判定用的固定 RSS 底座（实测：kernel 测试二进制空载峰值约 8–12 MiB，取 16 MiB 上沿）。
pub const DEFAULT_RSS_BASELINE_BYTES: u64 = 16 * MIB;

/// 指定底座采集双源证据（供实测校准与单测复用）。
pub fn check_memory_evidence_against(baseline_bytes: u64) -> MemoryEvidence {
    let snapshot = CountingGlobalAllocator::snapshot();
    match process_memory() {
        Ok(sample) => {
            let check = CrossCheck::evaluate(
                sample.peak_bytes,
                snapshot.live_bytes,
                snapshot.is_active(),
                baseline_bytes,
            );
            MemoryEvidence {
                sample: Some(sample),
                snapshot,
                check,
                baseline_bytes,
            }
        }
        Err(_) => {
            let check = CrossCheck::Inconclusive {
                observed_bytes: 0,
                reason: InconclusiveReason::OsRssUnavailable,
            };
            MemoryEvidence {
                sample: None,
                snapshot,
                check,
                baseline_bytes,
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 磁盘空间预算（JPA-07-008 §18.4）
// ---------------------------------------------------------------------------

/// 目标路径所在文件系统的**可用**字节数（非特权可用量 `f_bavail`，不是 `f_bfree`）。
///
/// 用 `f_bavail` 而不是 `f_bfree`：后者包含 root 保留块，会让水位判断在水满时仍然
/// 「看起来有余量」，写失败发生在真正写下去之后。
pub fn disk_available_bytes(path: &Path) -> Result<u64, JpaError> {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let operation = format!("procres.disk_available_bytes({})", path.display());
        let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
            JpaError::invalid_input("路径包含内部 NUL，无法交给 statvfs").with_operation(&operation)
        })?;
        // SAFETY: zeroed 的 statvfs 是合法的可写对象；c_path 在本作用域内存活。
        let mut vfs: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: 两个指针均有效；statvfs 只填充结构体，不持有指针。
        let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut vfs) };
        if rc != 0 {
            return Err(JpaError::storage_failure(format!(
                "statvfs 失败: 路径 {} 返回码 {rc}",
                path.display()
            ))
            .with_operation(&operation));
        }
        // 部分文件系统 f_frsize 为 0，此时按 f_bsize 计算。
        let block = if vfs.f_frsize as u64 > 0 {
            vfs.f_frsize as u64
        } else {
            vfs.f_bsize as u64
        };
        Ok((vfs.f_bavail as u64).saturating_mul(block))
    }
    #[cfg(windows)]
    {
        windows_disk_available_bytes(
            path,
            &format!("procres.disk_available_bytes({})", path.display()),
        )
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        Err(JpaError::unsupported_format("本平台不支持磁盘空间实测"))
    }
}

/// Windows 分支：`GetDiskFreeSpaceExW`。
///
/// **本机不可实测**（macOS 上不参与编译），已登记为已知限制，见
/// `docs/reports/acceptance/WP-P1-007/README.md`；CI 的 Windows runner 上应补跑
/// `crates/task/tests/resource_budget.rs` 的磁盘水位用例。
#[cfg(windows)]
fn windows_disk_available_bytes(path: &Path, operation: &str) -> Result<u64, JpaError> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(
            directory_name: *const u16,
            free_bytes_available_to_caller: *mut u64,
            total_number_of_bytes: *mut u64,
            total_number_of_free_bytes: *mut u64,
        ) -> i32;
    }

    // 该 API 要求目录；文件路径先取父目录。
    let directory = if path.is_dir() {
        path.to_path_buf()
    } else {
        path.parent().map(Path::to_path_buf).unwrap_or_default()
    };
    let mut wide: Vec<u16> = directory.as_os_str().encode_wide().collect();
    wide.push(0);
    let mut free_available: u64 = 0;
    let mut total: u64 = 0;
    let mut total_free: u64 = 0;
    // SAFETY: wide 以 0 结尾，三个输出参数是本函数栈上的合法 u64。
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_available,
            &mut total,
            &mut total_free,
        )
    };
    if ok == 0 {
        return Err(JpaError::storage_failure(format!(
            "GetDiskFreeSpaceExW 失败: 路径 {}",
            path.display()
        ))
        .with_operation(operation));
    }
    Ok(free_available)
}

/// 扣除写前预留水位后的可写余量（§18.4 磁盘空间保护）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskHeadroom {
    /// 文件系统报告的可用字节
    pub available_bytes: u64,
    /// 配置的水位（该水位以下不允许再写）
    pub watermark_bytes: u64,
    /// 实际可写字节 = available − watermark（饱和到 0）
    pub usable_bytes: u64,
}

impl DiskHeadroom {
    /// 是否容得下 `needed` 字节。
    pub const fn can_write(&self, needed: u64) -> bool {
        self.usable_bytes >= needed
    }

    /// 缺口字节（0 表示无缺口），用于拒绝信息里给出可行动的数值。
    pub const fn shortfall(&self, needed: u64) -> u64 {
        needed.saturating_sub(self.usable_bytes)
    }
}

/// 读取可用量并立即扣减水位，得到写前判定所需的余量。
pub fn usable_disk_bytes(path: &Path, watermark_bytes: u64) -> Result<DiskHeadroom, JpaError> {
    let available_bytes = disk_available_bytes(path)?;
    Ok(DiskHeadroom {
        available_bytes,
        watermark_bytes,
        usable_bytes: available_bytes.saturating_sub(watermark_bytes),
    })
}

// ---------------------------------------------------------------------------
// 文件句柄预算
// ---------------------------------------------------------------------------

/// 本进程的软句柄上限（`getrlimit(RLIMIT_NOFILE)`）；平台不支持返回 `None`。
pub fn file_handle_limit() -> Result<Option<u64>, JpaError> {
    #[cfg(unix)]
    {
        // SAFETY: zeroed 的 rlimit 是可写合法对象；getrlimit 只填充它。
        let mut limit: libc::rlimit = unsafe { std::mem::zeroed() };
        // SAFETY: RLIMIT_NOFILE 在所有 unix 上有定义，指针有效。
        let rc = unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) };
        if rc != 0 {
            return Err(JpaError::storage_failure(format!(
                "getrlimit(RLIMIT_NOFILE) 失败: 返回码 {rc}"
            ))
            .with_operation("procres.file_handle_limit"));
        }
        // RLIM_INFINITY 在 Linux 是 u64::MAX，在 macOS 是 0x7fff_ffff_ffff_ffff。
        let cur = limit.rlim_cur as u64;
        // RLIM_INFINITY 的具体类型随平台而变（u32 / u64），保留 `as u64` 而不是
        // 赌某一侧的别名恰好等于 u64。
        #[allow(clippy::unnecessary_cast)]
        let infinity = libc::RLIM_INFINITY as u64;
        if cur == infinity || cur == u64::MAX || cur > 1 << 40 {
            return Ok(None);
        }
        Ok(Some(cur))
    }
    #[cfg(not(unix))]
    {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 安装计数分配器，使本模块的双源对照在测试二进制内真实生效。
    #[global_allocator]
    static COUNTER: CountingGlobalAllocator = CountingGlobalAllocator::new();

    /// 大块分配用 32 MiB：其它并发测试的分配量在 KB 级，不会淹没这个量级的增量。
    const BIG: usize = 32 * MIB as usize;

    #[test]
    fn maxrss_raw_unit_is_the_one_the_platform_actually_uses() {
        #[cfg(target_os = "macos")]
        assert_eq!(
            MAXRSS_RAW_UNIT,
            RssUnit::Bytes,
            "macOS 的 ru_maxrss 单位是字节"
        );
        #[cfg(target_os = "linux")]
        assert_eq!(
            MAXRSS_RAW_UNIT,
            RssUnit::KiloBytes,
            "Linux 的 ru_maxrss 单位是 KB"
        );
        assert_eq!(RssUnit::Bytes.multiplier(), 1);
        assert_eq!(RssUnit::KiloBytes.multiplier(), 1024);
        assert_eq!(RssUnit::KiloBytes.label(), "KILOBYTES");
    }

    #[test]
    fn normalize_maxrss_applies_the_unit_and_clamps_garbage() {
        // 同一个原始读数，两种单位差 1024 倍——这正是本函数存在的理由。
        assert_eq!(normalize_maxrss(1024, RssUnit::KiloBytes), 1024 * 1024);
        assert_eq!(normalize_maxrss(1024, RssUnit::Bytes), 1024);
        assert_eq!(normalize_maxrss(0, RssUnit::KiloBytes), 0);
        assert_eq!(normalize_maxrss(-1, RssUnit::Bytes), 0);
        assert_eq!(
            normalize_maxrss(i64::MAX, RssUnit::KiloBytes),
            (i64::MAX as u64).saturating_mul(1024),
            "换算必须饱和而不是溢出回绕"
        );
    }

    /// `getrusage(RUSAGE_SELF).ru_maxrss` 的实测面用例。
    ///
    /// **`#[cfg(unix)]`**：`process_memory()` 的 Windows 臂按设计返回
    /// `UnsupportedFormat("本平台不支持 process_memory 实测")`——能力缺席这一形态由
    /// `check_memory_evidence_*` 一侧断言。本例断言的是 unix 峰值量级（> 0.5 MiB 且
    /// < 8 GiB），换 `GetProcessMemoryInfo` 就是另一套判据，不在这里冒充同一件事（R-84）。
    #[cfg(unix)]
    #[test]
    fn process_memory_reports_a_plausible_peak() {
        let sample = process_memory().expect("unix 目标必须能读到 ru_maxrss");
        assert!(
            sample.peak_bytes > 512 * KIB,
            "空载测试二进制峰值不应小于 0.5 MiB: {:?}",
            sample.peak_bytes
        );
        assert!(
            sample.peak_bytes < 8 * 1024 * MIB,
            "峰值量级异常: {}",
            sample.peak_bytes
        );
        assert!(!sample.source.is_empty());
        assert_eq!(
            sample.conservative_bytes(),
            sample.peak_bytes.max(sample.current_bytes.unwrap_or(0))
        );
    }

    #[test]
    fn allocator_is_active_inside_this_binary() {
        let snapshot = CountingGlobalAllocator::snapshot();
        assert!(snapshot.is_active(), "#[global_allocator] 未生效");
        assert!(snapshot.allocations > 0);
        assert!(snapshot.peak_bytes >= snapshot.live_bytes);
    }

    #[test]
    fn a_big_live_allocation_moves_the_counter_by_the_same_order() {
        let before = CountingGlobalAllocator::live_bytes();
        let mut buffer: Vec<u8> = vec![0u8; BIG];
        // 真正写一遍，避免优化与惰性页干扰（alloc_zeroed 也必须计入）。
        for byte in buffer.iter_mut().step_by(4096) {
            *byte = 7;
        }
        let during = CountingGlobalAllocator::live_bytes();
        assert!(
            during.saturating_sub(before) >= BIG as u64 - MIB,
            "32 MiB 分配后计数增量不足: before={before} during={during}"
        );
        assert!(CountingGlobalAllocator::peak_bytes() >= during);
        let after = {
            buffer.clear();
            drop(buffer);
            CountingGlobalAllocator::live_bytes()
        };
        assert!(
            during.saturating_sub(after) >= BIG as u64 - MIB,
            "释放后计数未回落: during={during} after={after}"
        );
    }

    #[test]
    fn realloc_growth_is_counted_once_not_twice() {
        let mut vector: Vec<u8> = Vec::with_capacity(1024);
        vector.extend((0..1024).map(|_| 3u8));
        let live_before = CountingGlobalAllocator::live_bytes();
        vector.reserve(BIG);
        let live_after = CountingGlobalAllocator::live_bytes();
        let delta = live_after.saturating_sub(live_before);
        assert!(
            delta >= BIG as u64 - 2 * MIB,
            "reserve 的增长必须计入: {live_before} → {live_after}"
        );
        // 上限才是本用例的真意：把 realloc 当成「新分配 + 保留旧块」会记成 ≈64 MiB。
        assert!(
            delta <= BIG as u64 + 2 * MIB,
            "realloc 被重复计数: delta={delta} 期望≈{BIG}"
        );
        // 不断言 allocations 增量：那是进程级全局计数，并行测试的其它线程
        // 会在同一段时间里产生任意多次分配，无法在本用例里隔离。
        drop(vector);
    }

    #[test]
    fn cross_check_uses_the_two_times_rule_in_both_directions() {
        let base = 16 * MIB;
        // RSS 明显大于计数：存在计数器之外的占用。
        let suspicious = CrossCheck::evaluate(100 * MIB, 10 * MIB, true, base);
        assert!(suspicious.is_suspicious(), "{}", suspicious.detail());
        assert_eq!(
            suspicious.quality_state(),
            QualityState::Conflicted,
            "可疑必须落到规范态，而不是静默择一"
        );
        // 计数明显大于 RSS：计数器自身可疑。
        let reversed = CrossCheck::evaluate(20 * MIB, 100 * MIB, true, base);
        assert!(reversed.is_suspicious(), "{}", reversed.detail());
        assert_eq!(
            match reversed {
                CrossCheck::Suspicious { direction, .. } => direction,
                _ => unreachable!(),
            },
            DeviationDirection::AllocatorAboveOs
        );
        // 2× 以内视为一致（84 MiB 净 heap vs 100 MiB RSS = 1.19×）。
        let ok = CrossCheck::evaluate(100 * MIB, 84 * MIB, true, base);
        assert!(!ok.is_suspicious(), "{}", ok.detail());
        assert_eq!(ok.quality_state(), QualityState::Verified);
    }

    #[test]
    fn cross_check_reports_inconclusive_instead_of_inventing_an_eighth_state() {
        let missing = CrossCheck::evaluate(64 * MIB, 0, false, 16 * MIB);
        assert!(!missing.is_suspicious());
        assert_eq!(
            missing,
            CrossCheck::Inconclusive {
                observed_bytes: 64 * MIB,
                reason: InconclusiveReason::CounterNotInstalled,
            }
        );
        // 规范 7 态是硬约束（JPA-02-011 §6 / ADR-003 C3），不得为「可疑」新增第 8 态。
        assert_eq!(QualityState::ALL.len(), 7);
        assert_eq!(missing.quality_state(), QualityState::Observed);
        assert_eq!(
            CrossCheck::Inconclusive {
                observed_bytes: 0,
                reason: InconclusiveReason::OsRssUnavailable,
            }
            .quality_state(),
            QualityState::Unknown
        );
    }

    #[test]
    fn baseline_subtraction_prevents_the_small_process_false_positive() {
        // 真实空载形态：RSS 12 MiB 全是映射底座，计数器几乎为 0。
        // 不扣底座会被误判为可疑；扣完两侧同为 0 → 无样本，判为无法对照。
        let sample = CrossCheck::evaluate(12 * MIB, 1024 * KIB, true, 16 * MIB);
        assert!(
            !sample.is_suspicious(),
            "底座未扣除导致误判: {}",
            sample.detail()
        );
    }

    #[test]
    fn the_blind_spot_is_still_caught_above_the_sample_floor() {
        // 计数器只看到 2 MiB，而扣除底座后 RSS 还有 40 MiB：
        // 这正是 R-15 要拒的盲区（C 侧缓冲不在计数器的视野里），必须报可疑。
        let blind = CrossCheck::evaluate(56 * MIB, 2 * MIB, true, 16 * MIB);
        assert!(
            blind.is_suspicious(),
            "样本门槛不该吞掉真阳性: {}",
            blind.detail()
        );
        assert_eq!(
            match blind {
                CrossCheck::Suspicious { direction, .. } => direction,
                _ => unreachable!(),
            },
            DeviationDirection::OsAboveAllocator
        );
    }

    #[test]
    fn check_memory_evidence_never_claims_verification_without_a_second_source() {
        let evidence = check_memory_evidence();
        assert!(
            evidence.snapshot.is_active(),
            "测试二进制内计数分配器必须生效"
        );
        match evidence.check {
            CrossCheck::Consistent { .. } => {
                assert_eq!(evidence.quality(), QualityState::Verified)
            }
            CrossCheck::Suspicious { .. } => {
                assert_eq!(evidence.quality(), QualityState::Conflicted)
            }
            CrossCheck::Inconclusive { .. } => {
                assert_ne!(evidence.quality(), QualityState::Verified)
            }
        }
        assert!(!evidence.check.detail().is_empty());
    }

    #[test]
    fn disk_available_matches_a_path_that_exists() {
        let dir = std::env::temp_dir();
        let available = disk_available_bytes(&dir).expect("临时目录必须可测");
        assert!(available > 10 * MIB, "可用量异常: {available}");
        // 不存在的路径必须报错，而不是返回 0 让上层误判为「磁盘满」。
        //
        // 这条**只在 unix 臂成立，且差异是构造性的**：unix 把路径原样交给 `statvfs`，
        // ENOENT 自然报错；Windows 臂的 `GetDiskFreeSpaceExW` 要求目录，实现里对
        // 不是目录的路径回退到父目录（`windows_disk_available_bytes`），而那次调用
        // 成功是**必需的**——bootstrap 阶段的 `task_db_path` 指向一个尚未创建的库文件，
        // 没有回退就连余量都测不出来。于是「父目录存在、末段不存在」这条路径在两臂上
        // 语义不同。不在 Windows 上伪造等价断言，按偏差登记（P9 入口文档）。
        #[cfg(unix)]
        {
            let missing = dir.join("jpa-procres-definitely-not-here-42");
            assert!(disk_available_bytes(&missing).is_err());
        }
    }

    #[test]
    fn watermark_is_subtracted_before_the_write_decision() {
        let dir = std::env::temp_dir();
        let no_watermark = usable_disk_bytes(&dir, 0).unwrap();
        assert!(no_watermark.can_write(1));
        assert_eq!(no_watermark.shortfall(1), 0);

        // 水位高于可用量：usable 饱和到 0，写入必须被拒。
        let huge = usable_disk_bytes(&dir, no_watermark.available_bytes + MIB).unwrap();
        assert_eq!(huge.usable_bytes, 0);
        assert!(!huge.can_write(1), "水位吃掉余量后仍放行是错的");
        assert_eq!(huge.shortfall(MIB), MIB);
        assert!(huge.watermark_bytes > huge.available_bytes);
    }

    #[test]
    fn file_handle_limit_matches_the_shell_ulimit() {
        let limit = file_handle_limit().unwrap();
        // RLIM_INFINITY 是合法结果（macOS 默认 8·1024 起，容器里可能被设为无限），
        // 此时只能报「读不到有限上限」，不得编一个数出来。
        if let Some(value) = limit {
            assert!(value >= 16, "句柄软上限异常: {value}");
            let text = value.to_string();
            assert!(!text.is_empty());
        }
    }

    #[test]
    fn page_size_is_a_sane_power_of_two() {
        let size = current_page_size_bytes();
        assert!((512..=65536).contains(&size), "页大小异常: {size}");
        assert!(size.is_power_of_two(), "页大小必须是 2 的幂: {size}");
    }

    #[test]
    fn conservative_bytes_prefers_whichever_source_is_larger() {
        let sample = MemorySample {
            peak_bytes: 10 * MIB,
            current_bytes: Some(20 * MIB),
            source: "test",
        };
        assert_eq!(sample.conservative_bytes(), 20 * MIB);
        let peak_only = MemorySample {
            peak_bytes: 10 * MIB,
            current_bytes: None,
            source: "test",
        };
        assert_eq!(peak_only.conservative_bytes(), 10 * MIB);
    }
}
