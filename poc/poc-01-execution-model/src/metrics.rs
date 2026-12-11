//! POC-01 测量基础设施：资源采样、分位数、确定性随机、环境指纹。
//!
//! 对应 JPA-09-004 §4.5 测量指标与 §2.3 可复现性要求。

use std::cmp::Ordering;
use std::process::Command;

/// 进程级资源采样快照（`getrusage(RUSAGE_SELF)`）。
#[derive(Debug, Clone, Copy, Default)]
pub struct ResourceSample {
    /// 累计用户态 CPU 时间，毫秒。
    pub user_ms: f64,
    /// 累计内核态 CPU 时间，毫秒。
    pub sys_ms: f64,
    /// 进程峰值常驻集（macOS 为字节，Linux 为 KB，此处统一为字节）。
    pub maxrss_bytes: u64,
}

/// 采样当前进程资源使用情况。
pub fn sample_resources() -> ResourceSample {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    if rc != 0 {
        return ResourceSample::default();
    }
    let user_ms = time_value_ms(&usage.ru_utime);
    let sys_ms = time_value_ms(&usage.ru_stime);
    let raw = usage.ru_maxrss.max(0) as u64;
    // macOS: ru_maxrss 单位为字节；Linux: 单位为 KB。
    let maxrss_bytes = if cfg!(target_os = "macos") {
        raw
    } else {
        raw * 1024
    };
    ResourceSample {
        user_ms,
        sys_ms,
        maxrss_bytes,
    }
}

fn time_value_ms(tv: &libc::timeval) -> f64 {
    tv.tv_sec as f64 * 1000.0 + tv.tv_usec as f64 / 1000.0
}

/// 线性插值分位数（p 取 0~100）。空集合返回 `NaN`。
pub fn percentile(values: &mut [f64], p: f64) -> f64 {
    if values.is_empty() {
        return f64::NAN;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(Ordering::Equal));
    if values.len() == 1 {
        return values[0];
    }
    let rank = (p.clamp(0.0, 100.0) / 100.0) * (values.len() - 1) as f64;
    let lo = rank.floor() as usize;
    let hi = rank.ceil() as usize;
    let frac = rank - lo as f64;
    values[lo] * (1.0 - frac) + values[hi] * frac
}

/// 均值；空集合返回 `NaN`。
pub fn mean(values: &[f64]) -> f64 {
    if values.is_empty() {
        return f64::NAN;
    }
    values.iter().sum::<f64>() / values.len() as f64
}

/// 确定性线性同余 + XORShift 混合随机源，保证实验可复现（JPA-09-004 §2.3）。
pub struct Lcg {
    state: u64,
}

impl Lcg {
    pub fn new(seed: u64) -> Self {
        Self {
            state: seed ^ 0x9E37_79B9_7F4A_7C15,
        }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self
            .state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let mut x = self.state;
        x ^= x >> 31;
        x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x ^= x >> 29;
        x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ (x >> 32)
    }

    /// [0, 1) 区间浮点数。
    pub fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// [lo, hi) 区间整数；`hi <= lo` 时返回 `lo`。
    pub fn next_range(&mut self, lo: u64, hi: u64) -> u64 {
        if hi <= lo {
            lo
        } else {
            lo + self.next_u64() % (hi - lo)
        }
    }
}

/// CPU 密集工作：可协作式取消的确定性算术负载。
///
/// 每 4096 次迭代检查一次取消标志，返回校验和防止编译器消除循环。
pub fn heavy_work(iters: u64, cancel: &std::sync::atomic::AtomicBool) -> u64 {
    use std::sync::atomic::Ordering as AtomicOrdering;
    let mut acc: u64 = 0x2545_F491_4F6C_DD1D;
    for i in 0..iters {
        if i & 0xFFF == 0 && cancel.load(AtomicOrdering::Relaxed) {
            return acc;
        }
        acc = acc.wrapping_mul(1099511628211).wrapping_add(i) ^ (acc >> 17);
    }
    acc
}

/// 校准：测量执行 `probe_iters` 次 `heavy_work` 的耗时，推算目标毫秒数所需迭代次数。
pub fn calibrate_iters(probe_iters: u64, target_ms: u64) -> u64 {
    let cancel = std::sync::atomic::AtomicBool::new(false);
    let start = std::time::Instant::now();
    let sink = heavy_work(probe_iters, &cancel);
    let elapsed = start.elapsed();
    std::hint::black_box(sink);
    let ms = elapsed.as_millis().max(1) as u64;
    (probe_iters as f64 * target_ms as f64 / ms as f64).max(1.0) as u64
}

/// 人类可读字节数。
pub fn human_bytes(bytes: usize) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[0])
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

/// 采集环境指纹（JPA-09-004 §22.3 证据要求）。
pub fn env_fingerprint() -> Vec<(String, String)> {
    let mut rows = Vec::new();
    rows.push(("os".into(), std::env::consts::OS.into()));
    rows.push(("arch".into(), std::env::consts::ARCH.into()));
    rows.push(("family".into(), std::env::consts::FAMILY.into()));
    rows.push((
        "logical_cpus".into(),
        std::thread::available_parallelism()
            .map(|v| v.get().to_string())
            .unwrap_or_else(|_| "unknown".into()),
    ));
    rows.push((
        "macos_product_version".into(),
        command_output("sw_vers", &["-product-version"]),
    ));
    rows.push((
        "cpu_brand".into(),
        command_output("sysctl", &["-n", "machdep.cpu.brand_string"]),
    ));
    rows.push(("rustc".into(), command_output("rustc", &["-V"])));
    rows.push(("cargo".into(), command_output("cargo", &["-V"])));
    rows.push((
        "git_commit".into(),
        command_output("git", &["rev-parse", "--short", "HEAD"]),
    ));
    rows.push((
        "build_profile".into(),
        if cfg!(debug_assertions) {
            "debug".into()
        } else {
            "release".into()
        },
    ));
    rows
}

/// 执行外部命令并取首行输出；失败时返回 `unavailable`。
pub fn command_output(program: &str, args: &[&str]) -> String {
    match Command::new(program).args(args).output() {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).trim().to_string(),
        _ => "unavailable".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn percentile_matches_known_dataset() {
        let mut values = vec![1.0, 2.0, 3.0, 4.0, 5.0];
        assert!((percentile(&mut values, 0.0) - 1.0).abs() < 1e-9);
        assert!((percentile(&mut values, 50.0) - 3.0).abs() < 1e-9);
        assert!((percentile(&mut values, 100.0) - 5.0).abs() < 1e-9);
        // 线性插值：p75 落在 4 与 5 之间。
        assert!((percentile(&mut values, 75.0) - 4.0).abs() < 1e-9);
    }

    #[test]
    fn percentile_handles_unsorted_and_empty() {
        let mut empty: Vec<f64> = Vec::new();
        assert!(percentile(&mut empty, 50.0).is_nan());
        let mut shuffled = vec![5.0, 1.0, 4.0, 2.0, 3.0];
        assert!((percentile(&mut shuffled, 50.0) - 3.0).abs() < 1e-9);
    }

    #[test]
    fn lcg_is_deterministic_for_same_seed() {
        let mut a = Lcg::new(42);
        let mut b = Lcg::new(42);
        let seq_a: Vec<u64> = (0..16).map(|_| a.next_u64()).collect();
        let seq_b: Vec<u64> = (0..16).map(|_| b.next_u64()).collect();
        assert_eq!(seq_a, seq_b);
        assert_ne!(
            seq_a,
            (0..16).map(|_| Lcg::new(7).next_u64()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn lcg_float_stays_in_unit_range() {
        let mut rng = Lcg::new(2026);
        for _ in 0..5000 {
            let v = rng.next_f64();
            assert!((0.0..1.0).contains(&v));
        }
    }

    #[test]
    fn lcg_range_respects_bounds() {
        let mut rng = Lcg::new(9);
        for _ in 0..2000 {
            let v = rng.next_range(3, 7);
            assert!((3..7).contains(&v));
        }
        assert_eq!(rng.next_range(5, 5), 5);
    }

    #[test]
    fn heavy_work_is_reproducible_and_cancellable() {
        let cancel = AtomicBool::new(false);
        let left = heavy_work(200_000, &cancel);
        let right = heavy_work(200_000, &cancel);
        assert_eq!(left, right);

        let cancelled = AtomicBool::new(true);
        // 首次迭代即命中取消分支，因此返回值等于初始累加器。
        assert_eq!(heavy_work(1_000_000, &cancelled), 0x2545_F491_4F6C_DD1D);
    }

    #[test]
    fn human_bytes_formats_expected_units() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(256 * 1024), "256.00 KB");
        assert_eq!(human_bytes(16 * 1024 * 1024), "16.00 MB");
    }

    #[test]
    fn resource_sample_is_plausible() {
        let sample = sample_resources();
        assert!(sample.user_ms >= 0.0);
        assert!(sample.maxrss_bytes > 0);
    }
}
