//! 并行分析与资源竞争（§11.3 第 9/10 项）。
//!
//! 两件事必须分开量：
//! - **加速比**：同一份数据按字节区间切给 N 个 worker，墙钟随 N 下降多少。
//!   只看「8 线程比 1 线程快」是不够的，还要看 **CPU 秒是否同步上升**——
//!   若墙钟降了但 CPU 秒不变，那是真并行；若 CPU 秒也翻倍，说明在做重复功。
//! - **资源竞争**：一个长扫描与一次交互查询同时跑，查询延迟劣化多少。
//!   这是 §11.4 第 3 条「长任务不阻塞交互」的唯一可信证据。
//!
//! 本机 8 核但 macOS 无 `sched_setaffinity`，与 POC-07 同一处理：不绑核，
//! 改为记录采样窗口内的 load average（[`poc_07_storage::metrics::load_average`]），
//! 把「被别人占用」这件事留下证据而不是假装不存在。

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use poc_07_storage::metrics::sample;

use crate::data::{Record, REC_BYTES};

/// 一次并行运行的结论。
#[derive(Debug, Clone, serde::Serialize)]
pub struct ParRun {
    pub workers: usize,
    pub secs: f64,
    pub cpu_secs: f64,
    pub records: u64,
    /// 驻留集差值（字节）。并行不该让内存随 worker 数线性涨。
    pub rss_delta_bytes: i64,
    /// 各 worker 的 (线程, 记录数) 明细——负载不均在这里暴露。
    pub per_worker: Vec<(u32, u64)>,
    pub load1_before: f64,
    pub load1_after: f64,
}

/// 把文件按记录边界切成 `workers` 份（对齐 48 B 边界，绝不跨记录切）。
fn split(raw: &Path, workers: usize) -> Result<Vec<(u64, u64)>, String> {
    let len = crate::file_bytes(raw);
    let whole = len / REC_BYTES as u64 * REC_BYTES as u64;
    if whole == 0 {
        return Err("文件里没有完整记录".into());
    }
    let per = (whole / workers as u64).max(REC_BYTES as u64);
    let per = per / REC_BYTES as u64 * REC_BYTES as u64;
    let mut ranges = Vec::new();
    let mut at = 0u64;
    while at < whole {
        let end = (at + per).min(whole);
        ranges.push((at, end));
        at = end;
    }
    Ok(ranges)
}

/// 每个 worker：扫自己的区间，聚合成局部 `HashMap<method, count>`，最后合并。
///
/// 局部聚合 + 一次性合并（而不是共享一个加锁的表）是刻意的：共享锁会把
/// 「并行」变成「排队」，加速比会难看且原因被掩盖。
pub fn scan_parallel(raw: &Path, workers: usize) -> Result<ParRun, String> {
    let workers = workers.max(1);
    let ranges = split(raw, workers)?;
    let path = Arc::new(raw.to_path_buf());
    let load1_before = poc_07_storage::metrics::load_average()[0];
    let start = std::time::Instant::now();
    // 这里的 CPU / 驻留采样只能代表整个并行区间：rusage 与 task_info 都是**进程级**
    // 累计量，多 worker 并发时无法按阶段或按线程归因（POC-07 §12 同一口径），
    // 因此 ParRun 的 cpu_secs 是区间总量，不当作单 worker 成本使用。
    let before = sample();
    let total_keys = Arc::new(Mutex::new(std::collections::HashMap::<u32, u64>::new()));
    let counter = Arc::new(AtomicU64::new(0));
    let mut handles = Vec::new();
    for (i, (lo, hi)) in ranges.iter().enumerate() {
        let path = Arc::clone(&path);
        let total = Arc::clone(&total_keys);
        let counter = Arc::clone(&counter);
        let (lo, hi) = (*lo, *hi);
        let h = thread::Builder::new()
            .name(format!("w{i}"))
            .spawn(move || -> u64 {
                let mut f = File::open(&*path).expect("open");
                use std::io::Seek;
                f.seek(std::io::SeekFrom::Start(lo)).expect("seek");
                let mut local: std::collections::HashMap<u32, u64> =
                    std::collections::HashMap::new();
                let mut buf = [0u8; REC_BYTES];
                let mut pos = lo;
                let mut n = 0u64;
                while pos + REC_BYTES as u64 <= hi {
                    if !crate::read_exact_or_eof(&mut f, &mut buf).expect("读区间失败") {
                        break;
                    }
                    if let Some(r) = Record::decode(&buf) {
                        *local.entry(r.method).or_insert(0) += 1;
                        n += 1;
                    } else {
                        break;
                    }
                    pos += REC_BYTES as u64;
                }
                let mut g = total.lock().expect("锁中毒不应发生");
                for (k, v) in local {
                    *g.entry(k).or_insert(0) += v;
                }
                drop(g);
                counter.fetch_add(n, Ordering::Relaxed);
                n
            })
            .map_err(|e| format!("起线程失败：{e}"))?;
        handles.push((i, h));
    }
    let mut per_worker = Vec::new();
    for (i, h) in handles {
        let n = h.join().map_err(|_| format!("worker {i} panic"))?;
        per_worker.push((i as u32, n));
    }
    let secs = start.elapsed().as_secs_f64();
    let after = sample();
    let load1_after = poc_07_storage::metrics::load_average()[0];
    // 合并后的键数只作日志参考（它必须等于单线程的键数，但不进结构体以免
    // 与 records 混淆）。真要对账请用 agg 层的单元测试。
    let merged_keys = total_keys.lock().expect("锁中毒").len();
    debug_assert!(merged_keys > 0 || ranges.is_empty());
    let _ = counter.load(Ordering::Relaxed); // 与 per_worker 求和等价，不另设指标
    Ok(ParRun {
        workers,
        secs,
        cpu_secs: (after.cpu_user_secs - before.cpu_user_secs).max(0.0)
            + (after.cpu_sys_secs - before.cpu_sys_secs).max(0.0),
        records: per_worker.iter().map(|(_, n)| *n).sum(),
        rss_delta_bytes: after.current_rss_bytes as i64 - before.current_rss_bytes as i64,
        per_worker,
        load1_before,
        load1_after,
    })
}

/// 一次「长扫描 vs 交互查询」的竞争实验结论。
#[derive(Debug, Clone, serde::Serialize)]
pub struct Contention {
    /// 独占时的查询中位延迟（ms）。
    pub isolated_ms: f64,
    /// 与一个持续扫描并发时的查询中位延迟（ms）。
    pub contended_ms: f64,
    /// 劣化倍数。
    pub ratio: f64,
    /// 扫描是否始终在推进（证明查询没有被扫描饿死，反之亦然）。
    pub scan_progressed: bool,
    pub queries_ok: usize,
    pub queries_total: usize,
}

/// 并发运行：后台一个线程反复全文件扫描，前台跑 N 次范围查询并记录延迟。
pub fn contention(
    raw: &Path,
    idx: &crate::index::Index,
    repeats: usize,
) -> Result<Contention, String> {
    let lo_hi = {
        let (lo, hi, _) = crate::partition::time_bounds(raw, crate::STREAM_BLOCK_BYTES)?;
        (lo, hi)
    };
    // 先测独占基线
    let mut iso = Vec::new();
    for _ in 0..repeats {
        let t = std::time::Instant::now();
        idx.range(raw, lo_hi.0, lo_hi.1)?;
        iso.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    iso.sort_by(|a, b| a.partial_cmp(b).unwrap());

    let stop = Arc::new(AtomicU64::new(0));
    let raw_bg = PathBuf::from(raw);
    let stop_bg = Arc::clone(&stop);
    let bg = thread::spawn(move || -> u64 {
        let mut done = 0u64;
        loop {
            if stop_bg.load(Ordering::Relaxed) != 0 {
                return done;
            }
            let mut f = match File::open(&raw_bg) {
                Ok(f) => f,
                Err(_) => return done,
            };
            let mut buf = vec![0u8; 1 << 20];
            let mut n = 0u64;
            loop {
                match f.read(&mut buf) {
                    Ok(0) => break,
                    Ok(k) => n += k as u64,
                    Err(_) => break,
                }
                if stop_bg.load(Ordering::Relaxed) != 0 {
                    stop_bg.store(2, Ordering::Relaxed);
                    return n;
                }
            }
            done += n;
        }
    });
    let mut con = Vec::new();
    let mut ok = 0usize;
    for _ in 0..repeats {
        let t = std::time::Instant::now();
        if idx.range(raw, lo_hi.0, lo_hi.1).is_ok() {
            ok += 1;
        }
        con.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    stop.store(1, Ordering::Relaxed);
    let scanned = bg.join().map_err(|_| "后台线程 panic")?;
    con.sort_by(|a, b| a.partial_cmp(b).unwrap());
    Ok(Contention {
        isolated_ms: median(&iso),
        contended_ms: median(&con),
        ratio: if median(&iso) > 0.0 {
            median(&con) / median(&iso)
        } else {
            f64::NAN
        },
        scan_progressed: scanned > 0,
        queries_ok: ok,
        queries_total: repeats,
    })
}

fn median(v: &[f64]) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    v[v.len() / 2]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::generate;

    /// 每个用例一个目录，避免并行测试互删临时文件。
    fn fixture(tag: &str, records: u64) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("poc08-par-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ds = generate(&root, "S0", records, 8, 300, 500, |_| {}).unwrap();
        (root, ds.raw)
    }

    #[test]
    fn split_never_cuts_a_record() {
        let (root, raw) = fixture("split", 5_000);
        for w in [1usize, 2, 3, 7, 8, 64] {
            let rs = split(&raw, w).unwrap();
            assert!(!rs.is_empty());
            let covered: u64 = rs.iter().map(|(a, b)| b - a).sum();
            assert_eq!(covered % REC_BYTES as u64, 0, "区间总长必须整除记录宽度");
            for (a, b) in &rs {
                assert_eq!(a % REC_BYTES as u64, 0, "起点未对齐");
                assert_eq!(b % REC_BYTES as u64, 0, "终点未对齐");
                assert!(b > a);
            }
            // 区间必须不重叠且覆盖全部完整记录
            let mut sorted = rs.clone();
            sorted.sort();
            for w2 in sorted.windows(2) {
                assert_eq!(w2[0].1, w2[1].0, "区间之间有洞或重叠");
            }
        }
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn parallel_scan_reads_every_record_exactly_once() {
        // 核心正确性断言：并行分片不得重复或漏读。records 必须精确等于总数。
        let (root, raw) = fixture("once", 30_000);
        let one = scan_parallel(&raw, 1).unwrap();
        let many = scan_parallel(&raw, 4).unwrap();
        assert_eq!(one.records, 30_000);
        assert_eq!(many.records, 30_000, "分片读重复或漏读");
        assert_eq!(
            one.per_worker.iter().map(|(_, n)| *n).sum::<u64>(),
            many.per_worker.iter().map(|(_, n)| *n).sum::<u64>()
        );
        assert_eq!(many.workers, 4);
        std::fs::remove_dir_all(root).ok();
    }

    #[test]
    fn contention_measures_both_sides() {
        let (root, raw) = fixture("contend", 40_000);
        let idx = crate::index::Index::build(&raw, 512, 4_096).unwrap();
        let c = contention(&raw, &idx, 5).unwrap();
        assert!(c.isolated_ms > 0.0, "{c:?}");
        assert!(c.contended_ms > 0.0, "{c:?}");
        assert!(c.scan_progressed, "后台扫描没推进说明实验没跑起来");
        assert_eq!(c.queries_ok, c.queries_total, "并发下查询不得失败");
        assert!(c.ratio.is_finite());
        std::fs::remove_dir_all(root).ok();
    }
}
