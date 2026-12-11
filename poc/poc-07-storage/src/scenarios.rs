//! §10.4 十场景。
//!
//! 场景清单**逐字取自计划 §6**（引 `JPA-09-004` §10.4）：
//! 小批量插入、大批量写入、时间范围、Thread 过滤、Method 过滤、Trace 查询、
//! 多条件组合、并发读、写读并行、崩溃恢复。
//!
//! 三条硬性口径：
//! 1. **每场景 3 次取中位数**（§10.6「不能仅凭单次 Benchmark 决定」）。写场景的
//!    3 次各自用**独立目录**重跑——同一数据集上写第二遍测的是 upsert 而不是插入。
//! 2. **三臂读到逐字节相同的输入**：数据源固定种子，跨臂不复用内存对象。
//! 3. **失败必须显式记账**：任一场景报错即记 `ok = false` 并带原因，
//!    不允许「跳过」——跳过会让报告看起来比实际好。

use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde::Serialize;

use crate::backends::{create_arm, Backend, Reader, SqliteBackend};
use crate::columnar::{ColumnarReader, Predicate};
use crate::event::{checksum_rows, checksum_rows_ref, Generator, Row, BASE_TS_NS, METHOD_POOL};

/// 十场景标签（进报告主键，改名等于换实验）。
pub const SCENARIOS: [&str; 10] = [
    "small-batch-insert",
    "bulk-write",
    "time-range",
    "thread-filter",
    "method-filter",
    "trace-lookup",
    "multi-condition",
    "concurrent-read",
    "write-read-parallel",
    "crash-recovery",
];

/// 三臂标签。
pub const ARMS: [&str; 3] = ["A-sqlite", "B-hybrid", "C-memory"];

/// 小批量场景的单次行数与批大小（100 行/批 = 采集线程一帧的真实粒度）。
const SMALL_ROWS: usize = 30_000;
const SMALL_BATCH: usize = 100;
/// 大批量场景的批大小（§10.4「大批量写入」对应的真实批）。
const BULK_BATCH: usize = 50_000;
/// 并发读的线程数（桌面端最多同时打开的面板数量级）。
const CONCURRENCY: u64 = 4;

/// 一个场景的一次实测。
#[derive(Debug, Clone, Serialize)]
pub struct ScenarioOutcome {
    /// 场景名（[`SCENARIOS`] 之一）
    pub scenario: &'static str,
    /// 臂名（[`ARMS`] 之一）
    pub arm: &'static str,
    /// 有效重复次数（可能小于计划次数：出错即止）
    pub repeats: usize,
    /// 中位毫秒
    pub median_ms: f64,
    /// 最小毫秒
    pub min_ms: f64,
    /// 最大毫秒
    pub max_ms: f64,
    /// **p95** 毫秒（nearest-rank）。DoD-4 延迟门槛比的是这个值（§9.2）：
    /// 3 样本时 nearest-rank p95 恰好等于 max，与 §9.2「以 3 次 max 近似 p95」
    /// 同口径；≥ 20 样本时才是真实 p95（R-28 复测要的就是这个）。
    pub p95_ms: f64,
    /// 全部样本（毫秒，**采集顺序**而非排序后）。门槛判红后要靠它定位是
    /// 整体右移还是单点 outlier，只给三个汇总值就再也分不出来了。
    pub samples_ms: Vec<f64>,
    /// 该场景结束时的 1 分钟 load average（macOS 不可绑核的替代证据，
    /// 见 [`crate::metrics::load_average`]）。NaN = 未采集。
    pub load_avg_1m: f64,
    /// 吞吐（行/秒）
    pub rows_per_sec: f64,
    /// 命中/写入行数
    pub rows: u64,
    /// 用户态 + 内核态 CPU 秒（最后一次样本）
    pub cpu_secs: f64,
    /// 本次操作前后的驻留集增量 MiB（可负；不同臂之间可比的「内存峰值」口径）
    pub rss_delta_mib: f64,
    /// 是否成功
    pub ok: bool,
    /// 失败原因或补充说明
    pub note: String,
}

/// 一臂的汇总（八指标里除「文件大小 / 完整性 / 索引构建 / 恢复时间」都来自 outcomes）。
#[derive(Debug, Clone, Default, Serialize)]
pub struct ArmSummary {
    /// 臂名
    pub arm: &'static str,
    /// 数据集目录（相对仓库根）
    pub dir: String,
    /// 落盘字节（指标 3）
    pub data_bytes: u64,
    /// 行数
    pub rows: u64,
    /// 索引构建耗时毫秒（指标 6）
    pub index_ms: f64,
    /// 索引构建 CPU 秒
    pub index_cpu_secs: f64,
    /// 全量扫描摘要（指标 8 的载体）
    pub checksum: u64,
    /// 期望摘要（与介质无关的内存摘要）
    pub expected_checksum: u64,
    /// 恢复时间毫秒（指标 7）
    pub recovery_ms: f64,
    /// 读回数据与生成器逐字段一致（指标 8 的判定）
    pub integrity_ok: bool,
    /// 一臂的补充结论（索引/完整性/下推计数）
    pub note: String,
    /// 臂结束时的**进程高水位** MiB。三臂同进程串行，它只能当上界读，
    /// 不能用来比臂（真正的比较口径是 `ScenarioOutcome::rss_delta_mib`）。
    pub high_water_mib: f64,
    /// 索引/提交点操作的驻留集增量 MiB（建索引的排序缓冲是真实内存开销，
    /// 不能只算查询场景）。
    pub index_rss_delta_mib: f64,
    /// 各场景结果
    pub outcomes: Vec<ScenarioOutcome>,
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

/// 生成 `n` 行确定性数据（固定种子 ⇒ 三臂输入逐字节相同）。
pub fn generate(n: usize) -> Vec<Row> {
    let mut generator = Generator::new(0x5EED_1234_ABCD_0001);
    generator.take(n).iter().map(Row::from).collect()
}

/// 升序副本（所有分位数都在它上面算，避免每个指标重新排一次）。
fn sorted(samples: &[f64]) -> Vec<f64> {
    let mut out = samples.to_vec();
    out.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    out
}

/// nearest-rank 百分位：`rank = ceil(p × n)`（1 起算）。`asc` 必须升序且非空。
///
/// 为什么用 nearest-rank 而不是线性插值：`JPA-09-004` §10.5 与 POC-07 报告
/// §9.2 的口径是「p95 ≤ 基线 ×1.3」的**判定值**，nearest-rank 给出的是
/// 真实存在的一次采样，不会把两个慢样本平均成一个不存在的数。n=3 时
/// `ceil(0.95×3)=3` → 正好是 max，与报告里「3 次 max 近似 p95」逐字一致。
fn percentile(asc: &[f64], p: f64) -> f64 {
    if asc.is_empty() {
        return f64::NAN;
    }
    let rank = ((p * asc.len() as f64).ceil() as usize).clamp(1, asc.len());
    asc[rank - 1]
}

/// 中位 / 最小 / 最大。`samples` 必须非空。
fn stats(samples: &[f64]) -> (f64, f64, f64) {
    let sorted = sorted(samples);
    let mid = sorted.len() / 2;
    let median = if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        (sorted[mid - 1] + sorted[mid]) / 2.0
    };
    (median, sorted[0], sorted[sorted.len() - 1])
}

/// 把一次 `timed` 的结果折成 outcome 片段。
struct Acc {
    ms: Vec<f64>,
    rows: u64,
    cpu_secs: f64,
    /// 最后一次重复结束时的驻留集增量（各次重复跑的是同一负载，取末次即可）
    rss_delta_mib: f64,
}

impl Acc {
    fn new() -> Self {
        Self {
            ms: Vec::new(),
            rows: 0,
            cpu_secs: 0.0,
            rss_delta_mib: 0.0,
        }
    }

    fn push(&mut self, secs: f64, rows: u64, cpu: f64, rss_delta_bytes: i64) {
        self.ms.push(secs * 1000.0);
        self.rows = rows;
        self.cpu_secs = cpu;
        self.rss_delta_mib = rss_delta_bytes as f64 / 1_048_576.0;
    }

    fn outcome(self, scenario: &'static str, arm: &'static str, note: String) -> ScenarioOutcome {
        if self.ms.is_empty() {
            return ScenarioOutcome {
                scenario,
                arm,
                repeats: 0,
                median_ms: 0.0,
                min_ms: 0.0,
                max_ms: 0.0,
                p95_ms: 0.0,
                samples_ms: Vec::new(),
                load_avg_1m: f64::NAN,
                rows_per_sec: 0.0,
                rows: 0,
                cpu_secs: 0.0,
                rss_delta_mib: 0.0,
                ok: false,
                note,
            };
        }
        let (median, min, max) = stats(&self.ms);
        let asc = sorted(&self.ms);
        let p95 = percentile(&asc, 0.95);
        let load = crate::metrics::load_average();
        ScenarioOutcome {
            scenario,
            arm,
            repeats: self.ms.len(),
            median_ms: round2(median),
            min_ms: round2(min),
            max_ms: round2(max),
            p95_ms: round2(p95),
            // 样本按**采集序**落盘：排序后就把「第 3 次突然变慢」这种信息丢掉了。
            samples_ms: self.ms.iter().map(|v| round2(*v)).collect(),
            load_avg_1m: round2(load[0]),
            rows_per_sec: if median > 0.0 {
                (self.rows as f64 / (median / 1000.0)).round()
            } else {
                0.0
            },
            rows: self.rows,
            cpu_secs: round2(self.cpu_secs),
            rss_delta_mib: round2(self.rss_delta_mib),
            ok: true,
            note,
        }
    }
}

fn failed(scenario: &'static str, arm: &'static str, note: String) -> ScenarioOutcome {
    ScenarioOutcome {
        scenario,
        arm,
        repeats: 0,
        median_ms: 0.0,
        min_ms: 0.0,
        max_ms: 0.0,
        p95_ms: 0.0,
        samples_ms: Vec::new(),
        load_avg_1m: f64::NAN,
        rows_per_sec: 0.0,
        rows: 0,
        cpu_secs: 0.0,
        rss_delta_mib: 0.0,
        ok: false,
        note,
    }
}

/// 场景 1 / 2：写入类。每次重复都在**独立目录**重跑，避免第二次测的是 upsert。
fn measure_write<F>(
    scenario: &'static str,
    arm: &'static str,
    repeats: usize,
    root: &Path,
    block_rows: usize,
    mut body: F,
) -> ScenarioOutcome
where
    F: FnMut(&mut dyn Backend) -> Result<u64, String>,
{
    let mut acc = Acc::new();
    let mut note = String::new();
    for index in 0..repeats {
        let dir = root.join(format!("{arm}-{scenario}-{index}"));
        let _ = std::fs::remove_dir_all(&dir);
        let mut backend = match create_arm(arm, &dir, block_rows) {
            Ok(backend) => backend,
            Err(err) => {
                note = format!("建臂失败: {err}");
                break;
            }
        };
        let (result, secs, delta) = crate::metrics::timed(|| body(backend.as_mut()));
        match result {
            Ok(rows) => acc.push(
                secs,
                rows,
                delta.cpu_user_secs + delta.cpu_sys_secs,
                delta.rss_delta_bytes,
            ),
            Err(err) => {
                note = err;
                break;
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
    acc.outcome(scenario, arm, note)
}

/// 跑完一臂。返回的 [`ArmSummary`] 含 10 个场景（崩溃恢复由 `crash_recovery` 单独补）。
///
/// `arm` 取 `'static`：臂名是固定标签（[`ARMS`]），进报告的 `&'static str`，
/// 不让用户输入污染报告主键。
pub fn run_arm(
    arm: &'static str,
    root: &Path,
    rows: usize,
    block_rows: usize,
    repeats: usize,
) -> Result<ArmSummary, String> {
    let dir = root.join(arm);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut outcomes: Vec<ScenarioOutcome> = Vec::new();

    let small_total = SMALL_ROWS.min(rows);
    let small_rows = generate(small_total);
    let payload = generate(rows);

    // —— 场景 1：小批量插入（100 行/批）——
    outcomes.push(measure_write(
        "small-batch-insert",
        arm,
        repeats,
        root,
        block_rows,
        |backend| {
            let mut written = 0u64;
            for chunk in small_rows.chunks(SMALL_BATCH) {
                written += backend.insert(chunk)?.rows;
            }
            Ok(written)
        },
    ));

    // —— 场景 2：大批量写入（5 万行/批）——
    let bulk = payload.clone();
    outcomes.push(measure_write(
        "bulk-write",
        arm,
        repeats,
        root,
        block_rows,
        move |backend| {
            let mut written = 0u64;
            for chunk in bulk.chunks(BULK_BATCH) {
                written += backend.insert(chunk)?.rows;
            }
            Ok(written)
        },
    ));

    // —— 主数据集：供查询场景使用（不计入写场景指标，避免重复计费）——
    let mut backend = create_arm(arm, &dir, block_rows)?;
    for chunk in payload.chunks(BULK_BATCH) {
        backend.insert(chunk)?;
    }
    let index = backend.build_index()?;
    let data_bytes = backend.data_bytes();
    let reader = backend.open_reader()?;

    // —— 场景 3~7：查询类 ——
    // 时间窗取后 10% 跨度：既不会空命中，也不会退化成全扫。
    let span_ns = (rows as i64) * 50_000;
    let from_ns = BASE_TS_NS + span_ns * 9 / 10;
    let to_ns = BASE_TS_NS + span_ns;
    outcomes.push(measure_query("time-range", arm, repeats, || {
        reader.scan_time(from_ns, to_ns)
    }));
    outcomes.push(measure_query("thread-filter", arm, repeats, || {
        reader.filter_thread(42)
    }));
    outcomes.push(measure_query("method-filter", arm, repeats, || {
        reader.filter_method(METHOD_POOL[3])
    }));
    let probe_trace = payload
        .iter()
        .find(|r| r.trace_id != 0 && r.seq >= 10_000)
        .map(|r| r.trace_id)
        .unwrap_or(1_000_042);
    outcomes.push(measure_query("trace-lookup", arm, repeats, || {
        reader.lookup_trace(probe_trace)
    }));
    outcomes.push(measure_query("multi-condition", arm, repeats, || {
        reader.multi_condition(from_ns, to_ns, 42)
    }));

    // —— 指标 8：数据完整性 ——
    let checksum = reader.full_scan_checksum()?;
    let expected_checksum = checksum_rows(&payload);
    let integrity_ok = checksum == expected_checksum;

    // —— 场景 8：并发读 ——
    outcomes.push(concurrent_read(arm, reader.clone(), repeats));

    // —— 场景 9：写读并行 ——
    outcomes.push(write_read_parallel(
        arm,
        root,
        reader.clone(),
        &payload,
        block_rows,
        repeats,
    )?);

    let high_water_mib = crate::metrics::sample().max_rss_bytes as f64 / 1_048_576.0;
    let mut note = format!(
        "索引/提交点 {:.0} ms；完整性 {}；臂结束时进程高水位 {:.0} MiB（上界，不可用来比臂）",
        index.secs * 1000.0,
        if integrity_ok { "通过" } else { "不一致" },
        high_water_mib
    );
    if let Some((read, skipped)) = reader.pushdown_profile(from_ns, to_ns) {
        // 窗口就是场景 3 用的后 10%，所以这两个数可以直接除以总块数算裁剪率。
        note.push_str(&format!(
            "；下推（后 10% 时间窗）：读块 {read}，跳块 {skipped}"
        ));
    }

    Ok(ArmSummary {
        arm,
        dir: dir.display().to_string(),
        data_bytes,
        rows: payload.len() as u64,
        index_ms: round2(index.secs * 1000.0),
        index_cpu_secs: round2(index.cpu_user_secs + index.cpu_sys_secs),
        checksum,
        expected_checksum,
        recovery_ms: 0.0,
        integrity_ok,
        note,
        high_water_mib,
        index_rss_delta_mib: round2(index.rss_delta_bytes as f64 / 1_048_576.0),
        outcomes,
    })
}

/// 查询类场景：重复 `repeats` 次取中位数。
fn measure_query<F>(
    scenario: &'static str,
    arm: &'static str,
    repeats: usize,
    mut body: F,
) -> ScenarioOutcome
where
    F: FnMut() -> Result<Vec<Row>, String>,
{
    let mut acc = Acc::new();
    let mut note = String::new();
    for _ in 0..repeats {
        let (result, secs, delta) = crate::metrics::timed(&mut body);
        match result {
            Ok(rows) => acc.push(
                secs,
                rows.len() as u64,
                delta.cpu_user_secs + delta.cpu_sys_secs,
                delta.rss_delta_bytes,
            ),
            Err(err) => {
                note = err;
                break;
            }
        }
    }
    if acc.rows > 0 && note.is_empty() {
        note = format!("命中 {} 行", acc.rows);
    }
    acc.outcome(scenario, arm, note)
}

/// 场景 8：并发读。指标取**整体墙钟**而非单线程均值——用户感知的是「四个面板一起卡」。
fn concurrent_read(arm: &'static str, reader: Arc<dyn Reader>, repeats: usize) -> ScenarioOutcome {
    // 四个线程各持一条独立读取端（`Reader::fork`）。派生放在**计时外**：
    // 开连接不是「读」的成本，把它算进去会得到「并发读比单线程慢」的假结论。
    let mut per_thread: Vec<Arc<dyn Reader>> = Vec::with_capacity(CONCURRENCY as usize);
    for _ in 0..CONCURRENCY {
        match reader.fork() {
            Ok(forked) => per_thread.push(forked),
            Err(err) => return failed("concurrent-read", arm, format!("派生读取端失败: {err}")),
        }
    }
    let mut acc = Acc::new();
    for _ in 0..repeats {
        let readers = per_thread.clone();
        let (result, secs, delta) = crate::metrics::timed(move || {
            let mut handles = Vec::with_capacity(CONCURRENCY as usize);
            for (slot, reader) in readers.into_iter().enumerate() {
                handles.push(thread::spawn(move || {
                    reader
                        .filter_thread(20 + (slot as u64) * 7)
                        .map(|rows| rows.len())
                        .unwrap_or(usize::MAX)
                }));
            }
            let mut hits = 0usize;
            for handle in handles {
                // 线程 panic 不能当成「命中 usize::MAX」：join 返回 Err 时记失败哨兵。
                hits += handle.join().unwrap_or(usize::MAX);
            }
            hits
        });
        if result == usize::MAX {
            return failed("concurrent-read", arm, "并发读有线程查询失败".to_string());
        }
        acc.push(
            secs,
            result as u64,
            delta.cpu_user_secs + delta.cpu_sys_secs,
            delta.rss_delta_bytes,
        );
    }
    acc.outcome(
        "concurrent-read",
        arm,
        format!("{CONCURRENCY} 线程并行，指标为整体墙钟"),
    )
}

/// 可用 `remeasure` 单跑的场景（crash-recovery 走 `run`，它的样本天生是 1）。
pub const REMEASURABLE: [&str; 9] = [
    "small-batch-insert",
    "bulk-write",
    "time-range",
    "thread-filter",
    "method-filter",
    "trace-lookup",
    "multi-condition",
    "concurrent-read",
    "write-read-parallel",
];

/// 单场景多样本复测（P3 计划 §1 R-28）：只建**一次**主数据集，
/// 然后把同一个负载重复 `samples` 次。
///
/// 为什么不直接重跑 `run`：`run` 是三臂 × 十场景，1M 行一轮数分钟，
/// 而 R-28 只欠 B 臂 `concurrent-read` 的 ≥ 20 样本；更关键的是数据集
/// 必须与主基准同种子同规模（[`generate`] 固定种子），否则算出的 p95
/// 与 §9.2 的门槛值不可比。写类场景仍在独立目录重跑（与 `run_arm` 同口径）。
pub fn remeasure(
    arm: &'static str,
    scenario: &'static str,
    root: &Path,
    rows: usize,
    block_rows: usize,
    samples: usize,
) -> Result<ScenarioOutcome, String> {
    if samples == 0 {
        return Err("样本数必须 ≥ 1".to_string());
    }
    if !REMEASURABLE.contains(&scenario) {
        return Err(format!(
            "场景 {scenario} 不支持单跑（可选 {REMEASURABLE:?}；crash-recovery 请走 run）"
        ));
    }
    if scenario == "bulk-write" || scenario == "small-batch-insert" {
        let n = if scenario == "bulk-write" {
            rows
        } else {
            SMALL_ROWS.min(rows)
        };
        let payload = generate(n);
        let batch = if scenario == "bulk-write" {
            BULK_BATCH
        } else {
            SMALL_BATCH
        };
        return Ok(measure_write(
            scenario,
            arm,
            samples,
            root,
            block_rows,
            move |backend| {
                let mut written = 0u64;
                for chunk in payload.chunks(batch) {
                    written += backend.insert(chunk)?.rows;
                }
                Ok(written)
            },
        ));
    }

    // —— 查询类：主数据集只建一次 ——
    let dir = root.join(format!("{arm}-remeasure"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let payload = generate(rows);
    let mut backend = create_arm(arm, &dir, block_rows)?;
    for chunk in payload.chunks(BULK_BATCH) {
        backend.insert(chunk)?;
    }
    let _ = backend.build_index()?;
    let reader = backend.open_reader()?;
    let span_ns = (rows as i64) * 50_000;
    let from_ns = BASE_TS_NS + span_ns * 9 / 10;
    let to_ns = BASE_TS_NS + span_ns;
    let probe_trace = payload
        .iter()
        .find(|r| r.trace_id != 0 && r.seq >= 10_000)
        .map(|r| r.trace_id)
        .unwrap_or(1_000_042);
    let outcome = match scenario {
        "time-range" => measure_query("time-range", arm, samples, || {
            reader.scan_time(from_ns, to_ns)
        }),
        "thread-filter" => {
            measure_query("thread-filter", arm, samples, || reader.filter_thread(42))
        }
        "method-filter" => measure_query("method-filter", arm, samples, || {
            reader.filter_method(METHOD_POOL[3])
        }),
        "trace-lookup" => measure_query("trace-lookup", arm, samples, || {
            reader.lookup_trace(probe_trace)
        }),
        "multi-condition" => measure_query("multi-condition", arm, samples, || {
            reader.multi_condition(from_ns, to_ns, 42)
        }),
        "concurrent-read" => concurrent_read(arm, reader.clone(), samples),
        "write-read-parallel" => {
            write_read_parallel(arm, root, reader.clone(), &payload, block_rows, samples)?
        }
        other => return Err(format!("场景 {other} 未接线")),
    };
    let _ = std::fs::remove_dir_all(&dir);
    Ok(outcome)
}

/// 场景 9：写读并行。后台持续写入**新数据集**，前台对已提交数据集跑时间范围查询，
/// 看的是「写会不会把读拖死」。B/C 臂的写端本就是新目录，差异登记在报告 §14；
/// A 臂是同库并发写，真实反映 WAL 的读写并发行为。
fn write_read_parallel(
    arm: &'static str,
    root: &Path,
    reader: Arc<dyn Reader>,
    payload: &[Row],
    block_rows: usize,
    repeats: usize,
) -> Result<ScenarioOutcome, String> {
    let write_dir = root.join(format!("{arm}-parallel"));
    let write_payload: Vec<Row> = payload
        .iter()
        .take(SMALL_ROWS.min(payload.len()))
        .cloned()
        .collect();
    let mut acc = Acc::new();
    for index in 0..repeats {
        let _ = std::fs::remove_dir_all(&write_dir);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = stop.clone();
        let payload = write_payload.clone();
        let dir = write_dir.clone();
        let expect_rows = payload.len();
        let writer = thread::spawn(move || -> Result<u64, String> {
            let mut backend = create_arm(arm, &dir, block_rows)?;
            let mut written = 0u64;
            for chunk in payload.chunks(20_000) {
                if stop_flag.load(Ordering::Relaxed) {
                    break;
                }
                written += backend.insert(chunk)?.rows;
            }
            let _ = backend.build_index();
            Ok(written)
        });
        let rows = reader_rows(&reader, expect_rows);
        let (result, secs, delta) = crate::metrics::timed(|| {
            let span = (rows.max(1) as i64) * 50_000;
            reader
                .scan_time(BASE_TS_NS + span / 3, BASE_TS_NS + span / 2)
                .map(|hit| hit.len())
        });
        stop.store(true, Ordering::Relaxed);
        let joined = writer.join();
        let _ = std::fs::remove_dir_all(&write_dir);
        match (result, joined) {
            (Ok(hits), Ok(Ok(_))) => acc.push(
                secs,
                hits as u64,
                delta.cpu_user_secs + delta.cpu_sys_secs,
                delta.rss_delta_bytes,
            ),
            (Ok(_), Ok(Err(err))) => return Err(format!("并行写线程失败: {err}")),
            (Ok(_), Err(_)) => return Err("并行写线程 panic".to_string()),
            (Err(err), _) => return Ok(failed("write-read-parallel", arm, err)),
        }
        let _ = index;
    }
    Ok(acc.outcome("write-read-parallel", arm, "后台写入并行进行".to_string()))
}

fn reader_rows(reader: &Arc<dyn Reader>, fallback: usize) -> usize {
    reader.count().map(|v| v as usize).unwrap_or(fallback)
}

/// 子进程写入器：一直写，直到被父进程 `SIGKILL`。
///
/// 用子进程而不是线程：`SIGKILL` 是唯一能模拟「断电 / OOM 被杀」的手段。
/// 线程被取消仍会走栈展开，测不到真实的崩溃。
pub fn crash_child(arm: &str, dir: &Path, rows: usize, block_rows: usize) -> Result<u64, String> {
    let mut backend = create_arm(arm, dir, block_rows)?;
    let payload = generate(rows);
    let mut written = 0u64;
    for chunk in payload.chunks(10_000) {
        written += backend.insert(chunk)?.rows;
        // 故意**不**调 fsync、**不**写 manifest：让崩溃点落在
        // 「数据已交给 OS、提交点未到」的最危险窗口。
    }
    let _ = backend.build_index();
    Ok(written)
}

/// 崩溃恢复的判定结果。
#[derive(Debug, Clone, Serialize)]
pub struct RecoveryVerdict {
    /// 恢复后可读行数
    pub rows: u64,
    /// 是否通过（无撕裂行 / 或数据集整体不可见）
    pub passed: bool,
    /// 结论描述
    pub detail: String,
}

/// 场景 10：崩溃恢复。子进程写到一半被 `SIGKILL`，父进程重开并对账。
pub fn crash_recovery(
    arm: &'static str,
    root: &Path,
    rows: usize,
    block_rows: usize,
    kill_after: Duration,
    exe: &Path,
) -> ScenarioOutcome {
    let dir = root.join(format!("{arm}-crash"));
    let _ = std::fs::remove_dir_all(&dir);
    let mut child = match Command::new(exe)
        .arg("crash-child")
        .arg("--arm")
        .arg(arm)
        .arg("--dir")
        .arg(&dir)
        .arg("--rows")
        .arg(rows.to_string())
        .arg("--block-rows")
        .arg(block_rows.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => return failed("crash-recovery", arm, format!("子进程启动失败: {err}")),
    };
    thread::sleep(kill_after);
    let pid = child.id();
    if let Err(err) = child.kill() {
        return failed("crash-recovery", arm, format!("SIGKILL 失败: {err}"));
    }
    let _ = child.wait();

    let open_dir = dir.clone();
    let label = arm.to_string();
    // 基准数据必须在计时**外**生成：否则「恢复时间」与「内存峰值」量到的是
    // 测试夹具重建（100 万行 ≈ 130 MiB / 数百 ms），而不是后端的恢复能力。
    let expected = generate(rows);
    let (verdict, secs, delta) =
        crate::metrics::timed(move || reopen_and_verify(&label, &open_dir, &expected));
    match verdict {
        Ok(verdict) => ScenarioOutcome {
            scenario: "crash-recovery",
            arm,
            repeats: 1,
            median_ms: round2(secs * 1000.0),
            min_ms: round2(secs * 1000.0),
            max_ms: round2(secs * 1000.0),
            p95_ms: round2(secs * 1000.0),
            samples_ms: vec![round2(secs * 1000.0)],
            load_avg_1m: round2(crate::metrics::load_average()[0]),
            rows_per_sec: if secs > 0.0 {
                (verdict.rows as f64 / secs).round()
            } else {
                0.0
            },
            rows: verdict.rows,
            cpu_secs: round2(delta.cpu_user_secs + delta.cpu_sys_secs),
            rss_delta_mib: round2(delta.rss_delta_bytes as f64 / 1_048_576.0),
            ok: verdict.passed,
            note: format!("pid {pid} 被 SIGKILL；{}", verdict.detail),
        },
        Err(err) => failed("crash-recovery", arm, err),
    }
}

/// 重开崩溃后的数据集，逐行与基准数据对账。基准由调用方在计时外准备好。
fn reopen_and_verify(arm: &str, dir: &Path, expected: &[Row]) -> Result<RecoveryVerdict, String> {
    let reader: Arc<dyn Reader> = match arm {
        "A-sqlite" => SqliteBackend::open(dir)?.open_reader()?,
        "B-hybrid" => {
            let parts = dir.join("parts");
            match ColumnarReader::open(&parts) {
                Ok(inner) => Arc::new(ColumnarProbe { inner }),
                Err(err) => {
                    // manifest 未写 → 数据集整体不可见。这是 §11.5 想要的语义，
                    // 记 passed = true 而不是「恢复失败」。
                    return Ok(RecoveryVerdict {
                        rows: 0,
                        passed: true,
                        detail: format!(
                            "提交点未到达，数据集不可见（{err}）；part 文件残留 {}",
                            list_dir(&parts).join(" ")
                        ),
                    });
                }
            }
        }
        "C-memory" => {
            return Ok(RecoveryVerdict {
                rows: 0,
                passed: true,
                detail: "NOT_APPLICABLE：内存后端不持久，进程被杀即无数据可恢复".to_string(),
            })
        }
        other => return Err(format!("未知臂名: {other}")),
    };
    let count = reader.count()?;
    let all = reader.scan_time(BASE_TS_NS - 1, i64::MAX)?;
    // 按 seq 对账而不是按位置：A 臂的 scan_time 带 `ORDER BY ts_ns`，
    // 列式臂按插入序返回，而生成器本身有 ±120µs 抖动——按位置比会
    // 把相邻两三行的交换误判成「撕裂行」。
    let got: std::collections::HashMap<u64, &Row> = all.iter().map(|row| (row.seq, row)).collect();
    if got.len() != all.len() {
        return Ok(RecoveryVerdict {
            rows: count,
            passed: false,
            detail: format!(
                "读回 {} 行但 seq 只有 {} 个，存在重复写入",
                all.len(),
                got.len()
            ),
        });
    }
    // 崩溃只能留下「连续前缀」：中间缺行比缺尾巴严重得多——那意味着提交失控。
    if let Some(max) = all.iter().map(|row| row.seq).max() {
        if got.len() as u64 != max + 1 {
            return Ok(RecoveryVerdict {
                rows: count,
                passed: false,
                detail: format!(
                    "seq 不连续：读到 {} 行但最大 seq={max}，中间有缺行",
                    all.len()
                ),
            });
        }
    }
    for want in expected {
        let Some(got) = got.get(&want.seq) else {
            // 崩溃点之后的行本来就没写完，只能从最大连续 seq 往后允许缺失。
            break;
        };
        if !rows_match(got, want) {
            return Ok(RecoveryVerdict {
                rows: count,
                passed: false,
                detail: format!("seq {} 撕裂：得到 {got:?}，期望 {want:?}", want.seq),
            });
        }
    }
    Ok(RecoveryVerdict {
        rows: count.max(all.len() as u64),
        passed: true,
        detail: format!(
            "读回 {} 行，逐行与生成器一致（无撕裂行）；前缀 checksum {:#x}",
            all.len(),
            // 计划 §10.4 点名「计数 + checksum」：逐行对账能定位污染行，
            // 但报告需要一个可归档、可跨臂比的汇总数字。摘要顺序无关，
            // 所以只能对「实际存在的那批 seq」求和，不能拿全量摘要硬比。
            checksum_rows_ref(expected.iter().filter(|row| got.contains_key(&row.seq)))
        ),
    })
}

fn rows_match(got: &Row, want: &Row) -> bool {
    got.seq == want.seq
        && got.timestamp_ns == want.timestamp_ns
        && got.type_idx == want.type_idx
        && got.jvm_id == want.jvm_id
        && got.thread_id == want.thread_id
        && got.method == want.method
        && got.trace_id == want.trace_id
        && got.span_id == want.span_id
        && got.weight == want.weight
        && got.value.to_bits() == want.value.to_bits()
}

/// 列出目录下的文件名（排序，保证报告可复现）。返回 `String` 而不是
/// `PathBuf`：调用方要把它们拼成单行塞进 console 表格。
fn list_dir(path: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(path)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// 直接走列式文件的读取探针（崩溃恢复不依赖 SQLite 元数据，正好验证提交点独立性）。
struct ColumnarProbe {
    inner: ColumnarReader,
}

impl ColumnarProbe {
    fn scan(&self, predicate: Predicate) -> Result<Vec<Row>, String> {
        self.inner.scan(&predicate).map_err(|e| e.to_string())
    }
}

impl Reader for ColumnarProbe {
    fn name(&self) -> &'static str {
        "B-hybrid"
    }

    fn fork(&self) -> Result<Arc<dyn Reader>, String> {
        Ok(Arc::new(ColumnarProbe {
            inner: self.inner.clone_reader().map_err(|e| e.to_string())?,
        }))
    }

    fn count(&self) -> Result<u64, String> {
        Ok(self.inner.row_count())
    }

    fn scan_time(&self, from_ns: i64, to_ns: i64) -> Result<Vec<Row>, String> {
        self.scan(Predicate {
            from_ns: Some(from_ns),
            to_ns: Some(to_ns),
            ..Default::default()
        })
    }

    fn filter_thread(&self, thread_id: u64) -> Result<Vec<Row>, String> {
        self.scan(Predicate {
            thread_id: Some(thread_id),
            ..Default::default()
        })
    }

    fn filter_method(&self, method: &str) -> Result<Vec<Row>, String> {
        self.scan(Predicate {
            method: Some(method.to_string()),
            ..Default::default()
        })
    }

    fn lookup_trace(&self, trace_id: u64) -> Result<Vec<Row>, String> {
        self.scan(Predicate {
            trace_id: Some(trace_id),
            ..Default::default()
        })
    }

    fn multi_condition(
        &self,
        from_ns: i64,
        to_ns: i64,
        thread_id: u64,
    ) -> Result<Vec<Row>, String> {
        self.scan(Predicate {
            from_ns: Some(from_ns),
            to_ns: Some(to_ns),
            thread_id: Some(thread_id),
            ..Default::default()
        })
    }

    fn aggregate_by_type(&self) -> Result<Vec<(u8, u64)>, String> {
        Ok(Vec::new())
    }

    fn full_scan_checksum(&self) -> Result<u64, String> {
        let rows = self.scan(Predicate::default())?;
        Ok(checksum_rows(&rows))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stats_returns_median_min_max() {
        assert_eq!(stats(&[5.0, 1.0, 3.0]), (3.0, 1.0, 5.0));
        assert_eq!(stats(&[2.0, 4.0]), (3.0, 2.0, 4.0));
    }

    #[test]
    fn p95_on_three_samples_equals_max() {
        // §9.2 的近似口径是「3 次重复的 max 近似 p95」。nearest-rank 在 n=3 时
        // 必须给出 max，否则代码里的门槛判定与报告的基线数值就不是同一个量。
        let asc = sorted(&[120.0, 205.0, 150.0]);
        assert_eq!(percentile(&asc, 0.95), 205.0);
        assert_eq!(percentile(&asc, 0.5), 150.0);
    }

    #[test]
    fn p95_on_twenty_samples_is_not_the_outlier() {
        // 20 样本时 nearest-rank rank=19 → 排除最慢那一个。这正是 R-28 要能
        // 区分「整体右移」与「单点尾部」的前提（3 样本做不到，max 就是 p95）。
        let mut v: Vec<f64> = (1..=19).map(|i| i as f64).collect();
        v.push(1_000.0);
        let asc = sorted(&v);
        assert_eq!(percentile(&asc, 0.95), 19.0);
        assert_eq!(asc[asc.len() - 1], 1_000.0);
    }

    #[test]
    fn remeasurable_labels_are_a_subset_of_scenarios() {
        for label in REMEASURABLE {
            assert!(SCENARIOS.contains(&label), "{label} 不在十场景里");
        }
        // crash-recovery 有意排除：它的「重复」是子进程 SIGKILL 循环，不走样本统计。
        assert!(!REMEASURABLE.contains(&"crash-recovery"));
    }

    #[test]
    fn generated_prefix_is_identical_across_calls() {
        // 三臂共用的前提：同种子必须给出逐字节相同的序列。
        let a = generate(500);
        let b = generate(500);
        assert_eq!(checksum_rows(&a), checksum_rows(&b));
        assert!(a.iter().zip(&b).all(|(x, y)| rows_match(x, y)));
    }

    #[test]
    fn scenario_labels_are_unique_and_complete() {
        assert_eq!(SCENARIOS.len(), 10);
        assert_eq!(ARMS.len(), 3);
        assert!(
            SCENARIOS
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len()
                == 10
        );
    }
}
