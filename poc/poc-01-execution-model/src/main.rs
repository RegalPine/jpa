//! POC-01：Rust 工程与执行模型验证（JPA-09-004 §4）。
//!
//! 运行：`cargo run --release -p poc-01-execution-model`
//! 快速冒烟：`cargo run --release -p poc-01-execution-model -- --quick`

mod app_service;
mod cancel;
mod cpu_pool;
mod metrics;

use app_service::{
    CliSink, DesktopSink, ExecMode, LoadProfile, ProgressSink, RunReport, ServiceParity,
};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

/// 单次实验附带的前端事件观测。
struct RunOutcome {
    report: RunReport,
    frontend_events: usize,
    frontend_final_done: usize,
}

fn main() -> ExitCode {
    let quick = std::env::args().any(|arg| arg == "--quick");
    let fingerprint = metrics::env_fingerprint();
    print_header(&fingerprint);

    let mut standard = LoadProfile::standard();
    let mut minimal = LoadProfile::minimal();
    // Tokio 核心 Worker 限定为 4，与 CPU 作业数形成明显的资源争抢，符合 §4.4 隔离验证意图。
    standard.runtime_workers = 4;
    minimal.runtime_workers = standard.runtime_workers;
    let cores = command_cores();
    // 先以 20M 迭代测基线，再折算到单作业 ≈ 1000 ms（10 个作业 / 4 worker 约 2.5 s 饱和）。
    let mut calibrated = metrics::calibrate_iters(20_000_000, 100) * 10;
    if quick {
        // 冒烟模式：降低异步 I/O 规模，保留足量 CPU 作业以触发饥饿。
        calibrated /= 4;
        standard = LoadProfile {
            name: "standard-quick",
            async_io_tasks: 60,
            batches: 120,
            chunk_iters: calibrated,
            ..standard.clone()
        };
    } else {
        standard.chunk_iters = calibrated;
    }
    minimal.chunk_iters = calibrated;
    println!("CPU 负载校准：每作业 {calibrated} 迭代（单作业目标 ~1000 ms，物理核心 {cores}）");
    println!(
        "运行时配置：Tokio worker_threads={}，CPU Pool threads={}，有界队列容量={}，内存预算={}",
        standard.runtime_workers,
        standard.cpu_pool_threads,
        standard.channel_cap,
        metrics::human_bytes(standard.memory_budget_bytes)
    );
    println!();

    let runtime = build_runtime(standard.runtime_workers);

    println!("== 对照组 A：CPU 密集任务直接跑在 Tokio 运行时 ==");
    let naive = runtime.block_on(run_with_desktop_sink(&standard, ExecMode::Naive));
    print_run(&naive);

    println!("== 实验组 B：CPU 密集任务跑在独立 CPU Worker Pool ==");
    let isolated = runtime.block_on(run_with_desktop_sink(&standard, ExecMode::Isolated));
    print_run(&isolated);

    println!("== 共用服务验证：同一 Application Service 的 CLI / Desktop 前端 ==");
    let cli_sink = Arc::new(CliSink::new());
    let cli_report = runtime.block_on(app_service::run(
        &minimal,
        ExecMode::Isolated,
        Arc::clone(&cli_sink) as Arc<dyn ProgressSink>,
    ));
    let desktop = runtime.block_on(run_with_desktop_sink(&minimal, ExecMode::Isolated));
    let desktop_events = desktop.frontend_events;
    let mut parity = app_service::parity_summary(cli_report, desktop.report);
    parity.cli_updates = cli_sink.emitted();
    parity.desktop_events = desktop_events;
    println!(
        "CLI 进度行数={}，Desktop 事件数={}",
        parity.cli_updates, parity.desktop_events
    );
    for line in parity.compare_lines() {
        println!("  {line}");
    }
    println!("业务计数一致：{}", yes_no(parity.business_counters_match));
    parity.frontend_notes = vec![
        format!(
            "CLI 采每秒节流（运行 {} ms，打印 {} 行），Desktop 逐事件推送（收到 {} 个），两者共用同一上报循环",
            parity.cli.wall_ms, parity.cli_updates, parity.desktop_events
        ),
        format!(
            "100 ms 采样窗口内可见阶段序列不同：cli={} / desktop={}（展示差异，非业务差异）",
            dedup_seq(&parity.cli.stage_seq).join(">"),
            dedup_seq(&parity.desktop.stage_seq).join(">")
        ),
    ];
    for note in &parity.frontend_notes {
        println!("  说明：{note}");
    }

    runtime.shutdown_timeout(std::time::Duration::from_secs(5));

    let verdicts = evaluate(&naive.report, &isolated.report, &parity, &standard);
    let data_dir = write_evidence(&fingerprint, &naive, &isolated, &parity, &verdicts);

    println!();
    println!("== POC-01 通过条件判定（JPA-09-004 §4.6）==");
    for verdict in &verdicts {
        println!(
            "  [{}] {} —— {}",
            if verdict.passed { "PASS" } else { "FAIL" },
            verdict.name,
            verdict.detail
        );
    }
    let all_passed = verdicts.iter().all(|verdict| verdict.passed);
    let limitations = !parity.business_counters_match
        || naive.report.task_failures > 0
        || isolated.report.task_failures > 0;
    let conclusion = match (all_passed, limitations) {
        (true, false) => "PASS",
        (true, true) => "PASS_WITH_LIMITATIONS",
        _ => "FAIL",
    };
    println!();
    println!("原始证据目录：{}", data_dir.display());
    println!("POC-01 结论：{conclusion}");
    if all_passed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// 用 Desktop 前端跑一次实验，同时统计实际送达的进度事件。
async fn run_with_desktop_sink(load: &LoadProfile, mode: ExecMode) -> RunOutcome {
    let (sink, mut rx) = DesktopSink::channel();
    let drain = tokio::spawn(async move {
        let mut events = 0usize;
        let mut final_done = 0usize;
        while let Some(snapshot) = rx.recv().await {
            events += 1;
            final_done = final_done.max(snapshot.done);
        }
        (events, final_done)
    });
    let report = app_service::run(load, mode, Arc::new(sink) as Arc<dyn ProgressSink>).await;
    let (frontend_events, frontend_final_done) = drain.await.unwrap_or((0, 0));
    RunOutcome {
        report,
        frontend_events,
        frontend_final_done,
    }
}

fn build_runtime(workers: usize) -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .thread_name("jpa-core")
        .enable_all()
        .build()
        .expect("Tokio 多线程运行时创建失败")
}

/// 物理核心数（用于按机器能力折算 CPU 负载）。
fn command_cores() -> u64 {
    let text = metrics::command_output("sysctl", &["-n", "hw.physicalcpu"]);
    text.trim().parse::<u64>().unwrap_or(4).max(1)
}

fn print_header(fingerprint: &[(String, String)]) {
    println!("# POC-01 Rust 工程与执行模型验证");
    println!("# 环境指纹：");
    for (key, value) in fingerprint {
        println!("#   {key} = {value}");
    }
    println!();
}

fn print_run(outcome: &RunOutcome) {
    let report = &outcome.report;
    println!(
        "  时长={} ms  探针 p50/p95/p99/max = {:.2}/{:.2}/{:.2}/{:.2} ms  饥饿样本={}",
        report.wall_ms,
        report.probe_p50_ms,
        report.probe_p95_ms,
        report.probe_p99_ms,
        report.probe_max_ms,
        report.probe_starved
    );
    println!(
        "  平均探针延迟={:.2} ms  定时唤醒超出 p50/p95/p99/max = {:.2}/{:.2}/{:.2}/{:.2} ms（超出阈值样本={}）",
        metrics::mean(&report.probe_samples),
        report.overshoot_p50_ms,
        report.overshoot_p95_ms,
        report.overshoot_p99_ms,
        report.overshoot_max_ms,
        report.overshoot_starved
    );
    println!(
        "  取消响应 p50/p95/max = {:.2}/{:.2}/{:.2} ms（样本 {}）",
        report.cancel_p50_ms, report.cancel_p95_ms, report.cancel_max_ms, report.cancel_count
    );
    println!(
        "  异步 I/O={}/{}（{:.2} MB）  阻塞 I/O={}（{:.2} MB）  CPU 作业={}（{} ms，入队等待 p95={:.2} ms）",
        report.async_io_completed,
        report.async_io_expected,
        report.async_io_mb,
        report.blocking_completed,
        report.blocking_mb,
        report.cpu_completed,
        report.cpu_run_ms,
        report.cpu_queue_wait_p95_ms
    );
    println!(
        "  流水线 P1（背压）生产/消费={}/{} 背压={} 峰值={} 收尾={} B",
        report.pipeline1.produced,
        report.pipeline1.consumed,
        report.pipeline1.backpressure,
        metrics::human_bytes(report.pipeline1.held_peak_bytes),
        report.pipeline1.held_end_bytes
    );
    println!(
        "  流水线 P2（预算）生产/消费={}/{} 拦截={} 峰值={} 收尾={} B",
        report.pipeline2.produced,
        report.pipeline2.consumed,
        report.pipeline2.budget_breaches,
        metrics::human_bytes(report.pipeline2.held_peak_bytes),
        report.pipeline2.held_end_bytes
    );
    println!(
        "  长任务 完成/取消/中止/超时={}/{}/{}/{}  池 待处理/运行中/拒绝={}/{}/{}",
        report.long_completed,
        report.long_cancelled,
        report.long_aborted,
        report.long_timed_out,
        report.pool_pending,
        report.pool_running,
        report.pool_rejected
    );
    println!(
        "  资源 用户态={:.0} ms  内核态={:.0} ms  平均占用核数={:.2}  峰值 RSS={:.2} MB",
        report.user_ms, report.sys_ms, report.cpu_core_avg, report.peak_rss_mb
    );
    println!(
        "  进度事件 上报={}  实际送达={}  非单调={}  任务异常={}",
        report.progress_updates,
        outcome.frontend_events,
        report.progress_non_monotonic,
        report.task_failures
    );
    println!(
        "  阶段序列：{}",
        if report.stage_seq.is_empty() {
            "无".to_string()
        } else {
            dedup_seq(&report.stage_seq).join(" -> ")
        }
    );
    println!();
}

fn dedup_seq(seq: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in seq {
        if out.last().map(String::as_str) != Some(item.as_str()) {
            out.push(item.clone());
        }
    }
    out
}

struct Verdict {
    name: &'static str,
    passed: bool,
    detail: String,
}

/// §4.6 通过条件判定。
fn evaluate(
    naive: &RunReport,
    isolated: &RunReport,
    parity: &ServiceParity,
    load: &LoadProfile,
) -> Vec<Verdict> {
    let isolation_ok = isolated.overshoot_p99_ms <= 100.0
        && isolated.overshoot_starved == 0
        && naive.overshoot_starved > 0
        && (isolated.overshoot_p99_ms + 1.0) * 3.0 < naive.overshoot_p99_ms + 1.0
        && isolated.overshoot_max_ms < naive.overshoot_max_ms;
    let backpressure_ok = isolated.pipeline1.backpressure > 0
        && isolated.pipeline1.produced == isolated.pipeline1.consumed
        && isolated.pipeline1.produced == isolated.pipeline1.batches_requested
        && isolated.pipeline1.held_end_bytes == 0;
    let cancel_ok = isolated.pool_pending == 0
        && isolated.pool_running == 0
        && isolated.task_failures == 0
        && isolated.long_completed
            + isolated.long_cancelled
            + isolated.long_aborted
            + isolated.long_timed_out
            == load.long_tasks
        && isolated.cancel_max_ms.is_finite()
        && isolated.cancel_max_ms <= 2000.0
        && isolated.pipeline1.held_end_bytes == 0
        && isolated.pipeline2.held_end_bytes == 0;
    let budget_ok = isolated.pipeline2.budget_breaches >= 1
        && isolated.pipeline2.produced < isolated.pipeline2.batches_requested
        && isolated.pipeline2.produced == isolated.pipeline2.consumed
        && isolated.pipeline2.held_peak_bytes <= load.memory_budget_bytes + load.batch_bytes;
    let shared_service_ok = parity.business_counters_match
        && parity.desktop_events > 0
        && parity.cli_updates > 0
        && parity.cli.progress_non_monotonic == 0
        && parity.desktop.progress_non_monotonic == 0;

    vec![
        Verdict {
            name: "CPU 密集任务不持续阻塞 Tokio 核心 Worker",
            passed: isolation_ok,
            detail: format!(
                "隔离组超出 p50/p99/max = {:.1}/{:.1}/{:.1} ms，对照组 p50/p99/max = {:.1}/{:.1}/{:.1} ms（超阈值样本 {} vs {}）",
                isolated.overshoot_p50_ms,
                isolated.overshoot_p99_ms,
                isolated.overshoot_max_ms,
                naive.overshoot_p50_ms,
                naive.overshoot_p99_ms,
                naive.overshoot_max_ms,
                isolated.overshoot_starved,
                naive.overshoot_starved
            ),
        },
        Verdict {
            name: "有界 Channel 形成有效背压",
            passed: backpressure_ok,
            detail: format!(
                "P1 背压 {} 次，生产/消费 {}/{}（请求 {}），峰值 {}，收尾 {} B",
                isolated.pipeline1.backpressure,
                isolated.pipeline1.produced,
                isolated.pipeline1.consumed,
                isolated.pipeline1.batches_requested,
                metrics::human_bytes(isolated.pipeline1.held_peak_bytes),
                isolated.pipeline1.held_end_bytes
            ),
        },
        Verdict {
            name: "任务取消不造成资源泄漏",
            passed: cancel_ok,
            detail: format!(
                "池残留 {}/{}，取消响应 max={:.2} ms，长任务收敛 {}/{}/{}/{}，异常任务 {}",
                isolated.pool_pending,
                isolated.pool_running,
                isolated.cancel_max_ms,
                isolated.long_completed,
                isolated.long_cancelled,
                isolated.long_aborted,
                isolated.long_timed_out,
                isolated.task_failures
            ),
        },
        Verdict {
            name: "内存预算超限时安全停止或降级",
            passed: budget_ok,
            detail: format!(
                "P2 拦截 {} 次，生产/消费 {}/{}（请求 {}），峰值 {}（预算 {}）",
                isolated.pipeline2.budget_breaches,
                isolated.pipeline2.produced,
                isolated.pipeline2.consumed,
                isolated.pipeline2.batches_requested,
                metrics::human_bytes(isolated.pipeline2.held_peak_bytes),
                metrics::human_bytes(load.memory_budget_bytes)
            ),
        },
        Verdict {
            name: "Desktop 与 CLI 调用同一 Application Service",
            passed: shared_service_ok,
            detail: format!(
                "业务计数一致={}，CLI 进度行={}，Desktop 事件={}",
                parity.business_counters_match, parity.cli_updates, parity.desktop_events
            ),
        },
    ]
}

/// 写出原始证据（JPA-09-004 §22.3）。
fn write_evidence(
    fingerprint: &[(String, String)],
    naive: &RunOutcome,
    isolated: &RunOutcome,
    parity: &ServiceParity,
    verdicts: &[Verdict],
) -> PathBuf {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../reports/data");
    if std::fs::create_dir_all(&dir).is_err() {
        return dir;
    }
    let mut summary = Vec::new();
    summary.push("# POC-01 环境指纹".to_string());
    for (key, value) in fingerprint {
        summary.push(format!("{key}={value}"));
    }
    summary.push(String::new());
    summary.push("# 通过条件判定".to_string());
    for verdict in verdicts {
        summary.push(format!(
            "[{}] {} :: {}",
            if verdict.passed { "PASS" } else { "FAIL" },
            verdict.name,
            verdict.detail
        ));
    }
    summary.push(String::new());
    summary.push("# Desktop 事件送达".to_string());
    summary.push(format!(
        "naive_delivered_events={} isolated_delivered_events={} minimal_desktop_events={} minimal_cli_lines={}",
        naive.frontend_events,
        isolated.frontend_events,
        parity.desktop_events,
        parity.cli_updates
    ));
    summary.push(format!(
        "frontend_final_done: naive={} isolated={}",
        naive.frontend_final_done, isolated.frontend_final_done
    ));
    let _ = std::fs::write(dir.join("POC-01-summary.txt"), summary.join("\n") + "\n");

    for (name, body) in [
        ("POC-01-naive-runtime.txt", naive.report.raw_lines()),
        ("POC-01-isolated-pool.txt", isolated.report.raw_lines()),
        ("POC-01-minimal-desktop.txt", parity.desktop.raw_lines()),
        ("POC-01-minimal-cli.txt", parity.cli.raw_lines()),
    ] {
        let _ = std::fs::write(dir.join(name), body.join("\n") + "\n");
    }
    dir
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "是"
    } else {
        "否"
    }
}
