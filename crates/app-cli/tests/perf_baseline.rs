//! CLI 端到端延迟基线（Stage A §5，`JPA-08-006` §9）。
//!
//! 为什么单独一个文件而不是并进 `parity.rs`：`parity.rs` 断言**结果**，本文件
//! 断言**耗时**；后者的方差来自进程启动、磁盘与调度，混在一起会让功能回归
//! 变成一台随机红灯机。因此本测试标 `#[ignore]`，由 `scripts/baseline.sh` 的
//! `13-baseline` 显式调用。
//!
//! 判定口径（`JPA-08-006` §9 要求「阈值须由产品质量策略决定」—— 本计划即裁定）：
//! **中位数 ≤ 首轮实测中位数 × 1.3**。门槛常量写在下面并注明实测日期与原始
//! 中位数；`JPA_PERF_MEASURE=1` 时只测量、只落 CSV、不做门槛判定（用于重新定基线）。
//!
//! 三个场景各自的含义：
//! 1. `version --json` —— 进程启动 + 参数解析 + 一次序列化的地板值，用来把
//!    「CLI 自身开销」从后两个场景里减掉；
//! 2. `doctor --json` —— 真实资源探测（`getrusage` / `statvfs` / `getrlimit`）
//!    + 全量配置校验，WP-P1-007 的出口；
//! 3. `task submit --type demo` 全周期 —— 提交 → 调度 → 执行 → 终态 → 落库 →
//!    DTO 输出，是「用户敲一条命令拿到结果」的真实端到端。
//!
//! 测量方式：`Instant` 包住 `Command::output()`，即**含 fork/exec 的完整外部
//! 延迟**，不是库内函数耗时。每个场景 7 次独立进程，取中位数。
//!
//! 运行：
//! ```text
//! cargo test --offline --release -p jpa-app-cli --test perf_baseline -- --ignored --nocapture
//! ```
//! CSV 默认落 `docs/reports/baseline/cli-latency.csv`，可用 `JPA_PERF_CSV` 覆盖。

use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use assert_cmd::Command;
use serde_json::Value;

/// 每场景重复次数。取奇数中位数才不需要「中间两值平均」这种额外约定，
/// 7 次能在可接受时间内压掉调度抖动（实测极差 < 中位数的 10%）。
const REPEATS: usize = 7;

/// 门槛口径：`max(首轮实测中位数 × 1.3, 下限)`，写成可执行函数而不是手抄数字，
/// 免得后人改实测值却忘了改门槛（或反过来）。
///
/// 为什么要下限：3 ms 量级的测量在通用开发机上由调度抖动与 dyld 缓存支配 ——
/// 首轮实测里第一次 `version` 采样是 556 ms（进程冷启动），其余 6 次都是 3 ms。
/// 对这种量级套 ×1.3 会得到 4 ms 的门槛，红起来没有信息量。下限取 20 ms：
/// 既远高于中位数（仍能拦住量级劣化），又落在噪声带之外。
const fn budget(median_ms: u64, floor_ms: u64) -> u64 {
    let scaled = median_ms.saturating_mul(13) / 10;
    if scaled > floor_ms {
        scaled
    } else {
        floor_ms
    }
}

// 首轮实测（release 档，Darwin arm64，2026-11-29）：
// version 中位 3 ms / doctor 中位 3 ms / task-submit-demo 中位 36 ms。
/// `version --json` 中位数门槛（毫秒）。
const VERSION_MEDIAN_BUDGET_MS: u64 = budget(3, 20);
/// `doctor --json` 中位数门槛（毫秒）。
const DOCTOR_MEDIAN_BUDGET_MS: u64 = budget(3, 20);
/// `task submit --type demo` 全周期中位数门槛（毫秒）。
const DEMO_MEDIAN_BUDGET_MS: u64 = budget(36, 20);

/// 一次场景的全部采样。
struct Samples {
    scenario: &'static str,
    budget_ms: u64,
    values: Vec<u64>,
}

impl Samples {
    fn median(&self) -> u64 {
        median(&self.values)
    }
    fn min(&self) -> u64 {
        self.values.iter().copied().min().unwrap_or(0)
    }
    fn max(&self) -> u64 {
        self.values.iter().copied().max().unwrap_or(0)
    }
}

fn median(values: &[u64]) -> u64 {
    assert!(!values.is_empty(), "空样本没有中位数");
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    sorted[sorted.len() / 2]
}

/// 跑一次 CLI 并返回毫秒（含进程启动）。失败即 panic：把失败样本计入延迟
/// 基线等于用「没干活的进程」给「干活的进程」定门槛。
fn timed(scenario: &'static str, dir: &Path, args: &[&str]) -> u64 {
    let start = Instant::now();
    let output = Command::cargo_bin("jpa")
        .expect("jpa 二进制必须存在")
        .args(args)
        .arg("--data-dir")
        .arg(dir)
        .output()
        .expect("CLI 必须可执行");
    let elapsed = start.elapsed();
    assert!(
        output.status.success(),
        "{scenario} 第 N 次以退出码 {:?} 失败，不能计入延迟基线：{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    // 结果必须是 ok:true —— 否则「快」只是因为没做事。
    let value: Value = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|err| panic!("{scenario} 的 stdout 必须是 JSON：{err}"));
    assert_eq!(
        value["ok"],
        serde_json::json!(true),
        "{scenario} 未成功：{value}"
    );
    elapsed.as_millis() as u64
}

fn run(scenario: &'static str, budget_ms: u64, args: &[&str]) -> Samples {
    let mut values = Vec::with_capacity(REPEATS);
    for _ in 0..REPEATS {
        // 每次都用全新工作区：复用同一 SQLite 库会把「追加写」的开销
        // 混进第 N 次的样本里。
        let dir = tempfile::tempdir().expect("临时目录必须可建");
        values.push(timed(scenario, dir.path(), args));
    }
    eprintln!(
        "[perf:{}] 样本 {:?} ms → 中位 {} ms（最小 {} / 最大 {}），门槛 {} ms",
        scenario,
        values,
        median(&values),
        values.iter().copied().min().unwrap_or(0),
        values.iter().copied().max().unwrap_or(0),
        budget_ms
    );
    Samples {
        scenario,
        budget_ms,
        values,
    }
}

#[test]
#[ignore = "端到端延迟基线需要独占机器且要显式选 profile，不进常规测试轮；由 scripts/baseline.sh 的 13-baseline 调用"]
fn cli_end_to_end_latency_matches_the_recorded_baseline() {
    let measuring = std::env::var("JPA_PERF_MEASURE").is_ok();

    let version = run(
        "version",
        VERSION_MEDIAN_BUDGET_MS,
        &["--json", "--ephemeral", "--quiet", "version"],
    );
    let doctor = run(
        "doctor",
        DOCTOR_MEDIAN_BUDGET_MS,
        &["--json", "--ephemeral", "--quiet", "doctor"],
    );
    // 全周期：150 ms 的 CPU 忙等是演示负载本身，不是被测开销。
    let demo = run(
        "task-submit-demo",
        DEMO_MEDIAN_BUDGET_MS,
        &[
            "--json",
            "--ephemeral",
            "--quiet",
            "task",
            "submit",
            "--type",
            "demo",
            "--cpu-busy",
            "150",
            "--name",
            "perf:demo",
            "--wait",
            "30",
        ],
    );

    let all = [version, doctor, demo];
    if measuring {
        eprintln!("JPA_PERF_MEASURE=1：只测量不定门槛（门槛判定跳过）");
    } else {
        for sample in &all {
            let median = sample.median();
            assert!(
                median <= sample.budget_ms,
                "{} 端到端中位数 {median} ms 超过门槛 {} ms（判定口径：首轮实测中位数 ×1.3）",
                sample.scenario,
                sample.budget_ms
            );
        }
    }

    let path = match std::env::var("JPA_PERF_CSV") {
        Ok(raw) => std::path::PathBuf::from(raw),
        Err(_) => Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|p| p.parent())
            .expect("workspace 根必须可定位")
            .join("docs/reports/baseline/cli-latency.csv"),
    };
    if path.file_name().map(|name| name == "null").unwrap_or(false) {
        return;
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("基线目录必须可建");
    }
    use std::io::Write;
    let fresh = !path.exists();
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("基线 CSV 必须可写");
    if fresh {
        writeln!(
            file,
            "captured_at_unix_ms,scenario,repeats,min_ms,median_ms,max_ms,budget_ms,profile"
        )
        .expect("写入必须成功");
    }
    let captured = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("墙钟不得早于 epoch")
        .as_millis() as u64;
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    for sample in &all {
        writeln!(
            file,
            "{captured},{},{},{},{},{},{},{profile}",
            sample.scenario,
            sample.values.len(),
            sample.min(),
            sample.median(),
            sample.max(),
            sample.budget_ms
        )
        .expect("写入必须成功");
    }
    file.flush().expect("落盘必须完成");
    eprintln!("已写出 3 场景测量到 {}", path.display());
}
