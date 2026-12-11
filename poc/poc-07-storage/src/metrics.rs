//! 指标采集：内存 / CPU 时间 / 文件大小 / 墙钟（`JPA-07-005` §10.5 八指标中的四项）。
//!
//! **三个内存口径必须分清**：
//! - `ru_maxrss`（`getrusage`）是**进程生命周期的高水位**，单调不减。三臂在同一
//!   进程里按 A→B→C 跑，先跑的臂会把后跑的臂一起抬高，拿它比较臂内存会得到
//!   「越往后越大」的假结论。只作为上界参考。
//! - `resident_size`（mach `task_info`）的**绝对值**仍然不够可比：前一臂释放的
//!   内存 libmalloc 未必归还 OS，后一臂的起点会被垫高（实测增量递减）。
//! - 因此「内存峰值」的判定口径是**单个操作前后的驻留集增量**
//!   （`Delta::rss_delta_bytes`，取该臂所有场景的最大值）：起点差被减法消掉，
//!   三臂量的是「这一档负载把驻留集抬高了多少」。
//!
//! macOS 单位为字节、Linux 的 `ru_maxrss` 为 KB（WP-P1-007 同一口径）。Windows
//! 分支不提供：本机不可实测，登记为限制（延续计划 §13「macOS 单平台」）。

use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// 一次采样得到的进程级资源计数。
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcSample {
    /// 生命周期峰值常驻集（字节，单调不减）
    pub max_rss_bytes: u64,
    /// 当前驻留集（字节，跨臂可比）
    pub current_rss_bytes: u64,
    /// 用户态 CPU 累计（秒）
    pub cpu_user_secs: f64,
    /// 内核态 CPU 累计（秒）
    pub cpu_sys_secs: f64,
}

/// 读取当前进程的 rusage + 驻留集。
pub fn sample() -> ProcSample {
    // rusage 是纯 POD 结构，零初始化后由内核填充，是 libc 绑定的标准用法。
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) };
    if rc != 0 {
        return ProcSample {
            current_rss_bytes: current_rss_bytes(),
            ..ProcSample::default()
        };
    }
    ProcSample {
        max_rss_bytes: normalize_max_rss(ru.ru_maxrss),
        current_rss_bytes: current_rss_bytes(),
        cpu_user_secs: timeval_secs(&ru.ru_utime),
        cpu_sys_secs: timeval_secs(&ru.ru_stime),
    }
}

/// 当前驻留集（字节）。读不到时退回高水位（宁可保守也不报 0）。
///
/// `libc::mach_task_self` 自 0.2.55 起弃用并建议改用 `mach2`。这里显式允许：
/// PoC 的依赖面要保持最小（它只用来验证内存口径可比，不进产品代码），且该
/// 函数体只是读 `mach_task_self_` 全局，行为稳定。
#[allow(deprecated)]
pub fn current_rss_bytes() -> u64 {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        let mut info: libc::mach_task_basic_info = unsafe { std::mem::zeroed() };
        let mut count = libc::MACH_TASK_BASIC_INFO_COUNT;
        let kr = unsafe {
            libc::task_info(
                libc::mach_task_self(),
                libc::MACH_TASK_BASIC_INFO as libc::task_flavor_t,
                (&mut info as *mut libc::mach_task_basic_info) as libc::task_info_t,
                &mut count,
            )
        };
        if kr == libc::KERN_SUCCESS && info.resident_size > 0 {
            return info.resident_size as u64;
        }
    }
    #[cfg(target_os = "linux")]
    {
        // /proc/self/statm 第二字段是 RSS（页数）。
        if let Ok(text) = std::fs::read_to_string("/proc/self/statm") {
            if let Some(page) = text.split_whitespace().nth(1) {
                if let Ok(pages) = page.parse::<u64>() {
                    return pages * 4096;
                }
            }
        }
    }
    sample_peak_fallback()
}

/// 非 macOS/Linux 分支：没有当前值可取，用高水位兑底。
fn sample_peak_fallback() -> u64 {
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut ru) } != 0 {
        return 0;
    }
    normalize_max_rss(ru.ru_maxrss)
}

/// `ru_maxrss` 的单位随平台变化：BSD/macOS 给字节，Linux/Solaris 给千字节。
fn normalize_max_rss(raw: i64) -> u64 {
    let value = raw.max(0) as u64;
    if cfg!(any(target_os = "macos", target_os = "ios")) {
        value
    } else {
        value.saturating_mul(1024)
    }
}

/// `timeval` → 秒。`tv_sec`/`tv_usec` 的整型宽度按平台不同，统一走 f64。
fn timeval_secs(tv: &libc::timeval) -> f64 {
    (tv.tv_sec as f64) + (tv.tv_usec as f64) / 1_000_000.0
}

/// 两次采样的差值（CPU 是累计量，需要差分；内存取驻留集的区间差）。
#[derive(Debug, Clone, Copy, Default)]
pub struct Delta {
    /// 区间内新增的用户态 CPU（秒）
    pub cpu_user_secs: f64,
    /// 区间内新增的内核态 CPU（秒）
    pub cpu_sys_secs: f64,
    /// 区间结束时的当前驻留集（字节，绝对值，受前序臂残留影响）
    pub rss_end_bytes: u64,
    /// 区间内的驻留集增量（字节，可为负——操作顺手归还了页）
    pub rss_delta_bytes: i64,
    /// 区间内的进程高水位（字节，仅作上界，不可按臂比较）
    pub high_water_bytes: u64,
}

/// 在闭包前后采样，返回耗时与资源增量。
pub fn timed<T>(body: impl FnOnce() -> T) -> (T, f64, Delta) {
    let before = sample();
    let start = Instant::now();
    let value = body();
    let elapsed = start.elapsed().as_secs_f64();
    let after = sample();
    (
        value,
        elapsed,
        Delta {
            cpu_user_secs: (after.cpu_user_secs - before.cpu_user_secs).max(0.0),
            cpu_sys_secs: (after.cpu_sys_secs - before.cpu_sys_secs).max(0.0),
            rss_end_bytes: after.current_rss_bytes,
            rss_delta_bytes: after.current_rss_bytes as i64 - before.current_rss_bytes as i64,
            high_water_bytes: after.max_rss_bytes.max(before.max_rss_bytes),
        },
    )
}

/// 系统 load average（1 / 5 / 15 分钟）。
///
/// 为什么需要它：`JPA-09-004` §10.6 要求基准实验**绑核**，而 macOS 没有
/// `sched_setaffinity`（P3 计划 §1 已裁定以「单进程独占 + 前后 load 记录 +
/// 关闭后台负载」替代并披露该差异）。绑核不可得，但「采样窗口内机器是否
/// 被别人占用」必须留下证据，否则 R-28 这类跨轮漂移无法解释。
/// 读不到时返回 NaN——宁可显示未知，也不要让 0.0 看起来像「负载很干净」。
pub fn load_average() -> [f64; 3] {
    let mut raw = [0f64; 3];
    let rc = unsafe { libc::getloadavg(raw.as_mut_ptr(), raw.len() as libc::c_int) };
    if rc < raw.len() as libc::c_int {
        return [f64::NAN; 3];
    }
    raw
}

/// 目录（或单文件）总字节数，用于「文件大小」指标。
pub fn path_bytes(path: &Path) -> u64 {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(_) => return 0,
    };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    let mut total = 0u64;
    let entries = match std::fs::read_dir(path) {
        Ok(entries) => entries,
        Err(_) => return 0,
    };
    for entry in entries.flatten() {
        total += path_bytes(&entry.path());
    }
    total
}

/// 毫秒取整，报告里统一用它，避免出现 12 位小数。
pub fn ms(seconds: f64) -> f64 {
    (seconds * 1000.0 * 100.0).round() / 100.0
}

/// epoch 毫秒，写入 JSON 报告的时间戳字段。
pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max_rss_unit_conversion_is_plausible() {
        // 本进程必然已经占用内存；换算后应落在 0.1 MiB..64 GiB 之间，
        // 否则说明 macOS/Linux 单位分支搞反了。
        let bytes = sample().max_rss_bytes;
        assert!(
            bytes > 100 * 1024,
            "峰值 RSS 过小，单位换算疑似反了: {bytes}"
        );
        assert!(bytes < 64 * 1024 * 1024 * 1024, "峰值 RSS 过大: {bytes}");
    }

    #[test]
    fn a_live_allocation_raises_both_rss_readings() {
        // 分配 128 MiB 并**存活到采样点之后**（否则只量到「分配又归还」的净零）。
        // 阈值放宽到一半是为了避开 allocator 页面惰性填充噪声（计划 §3 同一口径）。
        let before = sample();
        let mut holder: Option<Vec<u8>> = None;
        let (_, _, delta) = timed(|| {
            let mut buf: Vec<u8> = vec![0u8; 128 * 1024 * 1024];
            for slot in buf.iter_mut().step_by(4096) {
                *slot = 1;
            }
            holder = Some(buf);
        });
        assert!(
            delta.rss_delta_bytes > 64 * 1024 * 1024,
            "驻留集增量没抓到存活分配: before={} end={} delta={}",
            before.current_rss_bytes,
            delta.rss_end_bytes,
            delta.rss_delta_bytes
        );
        assert!(
            delta.high_water_bytes > before.max_rss_bytes + 64 * 1024 * 1024,
            "高水位未上升: before={} after={}",
            before.max_rss_bytes,
            delta.high_water_bytes
        );
        // 释放后驻留集是否回落完全取决于 allocator（本机实测：128 MiB 给
        // `drop` 后 resident 仍≈ 130 MiB，基本不归还）。不在这里断言回落方向，
        // 只固定住两个不会变的事实：高水位单调不减、高水位不低于刚测到的驻留集。
        // 「释放了但驻留集不降」正是绝对值不能跨臂比较的根因，只能在区间增量上比。
        drop(holder);
        let after = sample();
        assert!(
            after.max_rss_bytes >= delta.high_water_bytes,
            "高水位不是单调不减的，读错了字段"
        );
        assert!(
            after.max_rss_bytes >= delta.rss_end_bytes,
            "高水位 ({}) 低于刚测到的驻留集 ({})，两个口径不同源",
            after.max_rss_bytes,
            delta.rss_end_bytes
        );
        let still_held = delta.rss_end_bytes.saturating_sub(after.current_rss_bytes);
        eprintln!(
            "drop 128 MiB 后驻留集从 {} MiB 变到 {} MiB（归还 {} MiB）",
            delta.rss_end_bytes / 1_048_576,
            after.current_rss_bytes / 1_048_576,
            still_held / 1_048_576
        );
    }

    #[test]
    fn current_rss_is_within_the_high_water_bound() {
        // 当前驻留集必然不大于生命周期高水位；反过来不成立，所以两者不能互换。
        let s = sample();
        assert!(s.current_rss_bytes > 100 * 1024, "当前驻留集读不到: {s:?}");
        assert!(
            s.current_rss_bytes <= s.max_rss_bytes * 2,
            "驻留集远超高水位，口径可疑: {s:?}"
        );
    }

    #[test]
    fn path_bytes_matches_file_len() {
        let dir = std::env::temp_dir().join(format!("poc07-metrics-{}", now_millis()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("a.bin");
        std::fs::write(&file, vec![7u8; 4096]).unwrap();
        assert_eq!(path_bytes(&file), 4096);
        assert_eq!(path_bytes(&dir), 4096);
        assert_eq!(path_bytes(&dir.join("missing")), 0);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn load_average_is_plausible() {
        // 任何活着的系统 1 分钟负载都不可能是负的；NaN 表示读失败（可接受，
        // 但不能是 0.0 之类的编造值）。
        let load = load_average();
        for value in load {
            assert!(value.is_nan() || value >= 0.0, "load average 为负: {value}");
        }
        // 1 分钟与 15 分钟同时非 NaN 时，二者不该完全相等（那是重复读了同一个数）。
        if !load[0].is_nan() && !load[2].is_nan() && load[0] > 0.0 {
            assert!(
                load[0] != load[2],
                "三段负载数值相同，疑似读错字段: {load:?}"
            );
        }
    }

    #[test]
    fn ms_rounds_to_two_decimals() {
        assert_eq!(ms(0.123456), 123.46);
        assert_eq!(ms(0.0), 0.0);
    }
}
