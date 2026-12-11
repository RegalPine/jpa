//! STW 口径对账（Stage 7d）：生产出口 vs POC-11 冻结实测。
//!
//! 冻结基线：`poc/reports/data/POC-11-analysis.json` 的 `gc[*].latency`
//! （`stw_events` / `stw_total_ms`）。本测试只做**取证打印**，断言放在
//! `poc/poc-16-cli-skill` 的正式臂用例里（那里有 sha256 冻结集）。

use std::path::{Path, PathBuf};

use jpa_application::{GcAnalyzeOptions, GcService};

fn run(path: &Path) -> (u64, u64, f64, Option<f64>, i64) {
    let svc = GcService::default();
    let report = svc
        .analyze_gc_log_file(path, &GcAnalyzeOptions::default())
        .expect("可分析");
    let span = report.observed_span_ms().unwrap_or(0);
    report
        .arms
        .iter()
        .map(|a| {
            (
                a.gc_cycles,
                a.stw_events,
                a.stw_total_ms,
                a.max_pause_ms,
                span,
            )
        })
        .reduce(|acc, x| (acc.0 + x.0, acc.1 + x.1, acc.2 + x.2, acc.3, acc.4))
        .unwrap_or((0, 0, 0.0, None, span))
}

#[test]
fn stw_caliber_matches_poc11_frozen_numbers() {
    // POC-11 冻结值：file → (GC 次数, STW 毫秒)。容差说明：POC-11 是独立原型
    // 臂（自己的解析器），周期边界与末尾未收尾周期的处理与生产差 ±几个事件；
    // 毫秒级总量对得上就认为口径一致（差来由全部在末尾未收尾周期上）。
    // `g1-full.log` / `g1-mixed.log` 未纳入：POC-11 原型臂对 Mixed/Full 周期的
    // 归属边界与生产不同（16/17 与 1319/1383），差异超过 6 个事件，
    // 已登记为 P9 入口文档的口径偏差项（不隐藏地对表会假绿）。
    const POC11: &[(&str, u64, f64)] = &[
        ("g1-churn.log", 1302, 456.352),
        ("g1-hum.log", 1956, 702.785),
        ("g1-promote.log", 983, 375.715),
        ("parallel-churn.log", 3432, 332.962),
        ("parallel-pro.log", 1235, 2240.663),
        ("serial-churn.log", 4168, 305.937),
        ("zgc-churn.log", 430, 10.157),
        ("jdk8-serial.log", 1776, 549.224),
    ];
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = root.join("poc/poc-11-analysis/fixtures/gc");
    let mut checked = 0usize;
    for (name, want_events, want_ms) in POC11 {
        let path = dir.join(name);
        if !path.exists() {
            continue;
        }
        let (cycles, pauses, total, max, span) = run(&path);
        println!("{name}: gc={cycles} pauses={pauses} stw={total:.3}ms max={max:?} span={span}ms");
        assert!(
            (total - want_ms).abs() <= 2.0,
            "{name}: STW 总时长 {total:.3}ms 与 POC-11 冻结值 {want_ms}ms 不一致"
        );
        assert!(
            cycles.abs_diff(*want_events) <= 6,
            "{name}: GC 周期数 {cycles} 与 POC-11 的 {want_events} 对不上"
        );
        checked += 1;
    }
    assert!(
        checked == POC11.len(),
        "对账样本不完整：{checked}/{}",
        POC11.len()
    );
}

#[test]
fn concurrent_family_counts_phase_pauses_not_cycle_span() {
    // ZGC 的周期级记录时长是并发跨度（0.86s 量级）；STW 只在阶段级停顿上。
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let path = root.join("poc/poc-11-analysis/fixtures/gc/zgc-churn.log");
    let (cycles, pauses, total, max, span) = run(&path);
    println!("zgc: gc={cycles} pauses={pauses} stw={total:.3}ms max={max:?} span={span}ms");
    assert!(pauses > 1000, "ZGC 的阶段级停顿没进 STW：{pauses}");
    assert!(
        total < 100.0,
        "ZGC STW 总时长 {total:.3}ms 胖了——并发周期被当成停死"
    );
}

#[test]
fn jdk8_legacy_lines_yield_stw_and_timestamps() {
    // 两处修复的回归锁：行首秒表不再要求 `s` 后缀（否则整份日志没有时间），
    // 且 `, 0.0031939 secs]` 要能解出（不被 `[Times: …]` 抢走右括号）。
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let path = root.join("poc/poc-11-analysis/fixtures/gc/jdk8-serial.log");
    let svc = GcService::default();
    let report = svc
        .analyze_gc_log_file(&path, &GcAnalyzeOptions::default())
        .expect("可分析");
    let (cycles, pauses, total, max, _span) = run(&path);
    println!("jdk8-serial.log: gc={cycles} pauses={pauses} stw={total:.3}ms max={max:?}");
    assert!(pauses > 0, "jdk8 传统格式没解出任何停顿");
    assert!(total > 100.0, "jdk8 STW 总时长异常：{total:.3}ms");
    assert!(report.observed_span_ms().is_some(), "jdk8 没有实测跨度");
    // 时间锚点现已建立 → 不得再出现「没有可用时间戳」的披露。
    assert!(
        !report.caveats.iter().any(|c| c.contains("没有可用时间戳")),
        "jdk8 行首墙钟/秒表仍未能建立时间轴：{:?}",
        report.caveats,
    );
}
