//! POC-07 运行入口。
//!
//! ```text
//! # 全量实验（三臂 × 十场景 × 八指标）
//! cargo run --offline --release --manifest-path poc/poc-07-storage/Cargo.toml -- run --rows 1000000
//! # 单场景 ≥ 20 样本复测（R-28：B concurrent-read）
//! cargo run --offline --release --manifest-path poc/poc-07-storage/Cargo.toml -- \
//!     remeasure --arm B-hybrid --scenario concurrent-read --samples 24 --stem R28-forward
//! # 臂序反序控制实验（`--arm-order reverse` 等价于 --arms C-memory,B-hybrid,A-sqlite）
//! ... -- run --arm-order reverse --stem reverseorder
//! # 冒烟（门禁里的 12-poc-07 步用这个，秒级）
//! cargo run --offline --manifest-path poc/poc-07-storage/Cargo.toml -- selftest
//! # 崩溃恢复的子进程（由父进程 spawn 后 SIGKILL，不手动调）
//! ... -- crash-child --arm A-sqlite --dir /tmp/x --rows 200000 --block-rows 65536
//! ```
//!
//! 产物：`poc/reports/data/POC-07-<规模>.json` 与同名 `.txt`（同源两份，均已脱敏）。
//!
//! 退出码：`0` 成功／`1` 运行失败／`3` **§9.2 DoD-4 门槛未过**（D-11：以前
//! 门槛比对是报告层人工判定，退出码 0 不等于 DoD-4 通过；现在门禁直接判红）。

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use poc_07_storage::report::{self, Meta};
use poc_07_storage::scenarios::{self, ArmSummary, ARMS};
use poc_07_storage::{BLOCK_ROWS, MAIN_ROWS, REPEATS};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let code = match args.get(1).map(String::as_str) {
        Some("crash-child") => cmd_crash_child(&args[2..]),
        Some("run") => cmd_run(&args[2..]),
        Some("remeasure") => cmd_remeasure(&args[2..]),
        Some("selftest") => cmd_selftest(&args[2..]),
        Some("help") | None => {
            usage();
            0
        }
        Some(other) => {
            eprintln!("未知子命令: {other}");
            usage();
            64
        }
    };
    std::process::exit(code);
}

fn usage() {
    eprintln!(
        "用法：
  poc-07-storage run [--rows N] [--repeats N|--samples N] [--block-rows N] [--out DIR]
                     [--arms a,b,c] [--arm-order forward|reverse] [--kill-ms N] [--stem NAME]
  poc-07-storage remeasure --arm NAME --scenario NAME --samples N [--rows N] [--block-rows N]
                     [--out DIR] [--stem NAME] [--json]
  poc-07-storage selftest [--out DIR]
  poc-07-storage crash-child --arm NAME --dir PATH --rows N --block-rows N

退出码：0 成功 / 1 失败 / 2 参数错误 / 3 §9.2 DoD-4 门槛未过"
    );
}

/// 是否显式要求跳过门槛判红（控制实验只看不判时使用）。
fn no_gate(args: &[String]) -> bool {
    args.iter().any(|a| a == "--no-gate")
}

/// 解析 `--key value` 形式的参数。
fn flag(args: &[String], key: &str) -> Option<String> {
    args.iter()
        .position(|a| a == key)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn flag_usize(args: &[String], key: &str, default: usize) -> usize {
    match flag(args, key) {
        Some(raw) => raw.replace('_', "").parse().unwrap_or(default),
        None => default,
    }
}

fn cmd_crash_child(args: &[String]) -> i32 {
    let Some(arm) = flag(args, "--arm") else {
        eprintln!("crash-child 需要 --arm");
        return 64;
    };
    let Some(dir) = flag(args, "--dir") else {
        eprintln!("crash-child 需要 --dir");
        return 64;
    };
    let rows = flag_usize(args, "--rows", 200_000);
    let block_rows = flag_usize(args, "--block-rows", BLOCK_ROWS);
    match scenarios::crash_child(&arm, Path::new(&dir), rows, block_rows) {
        Ok(written) => {
            eprintln!("已写 {written} 行后仍在运行，等待被杀");
            // 停在这里等 SIGKILL：这就是「数据已交给 OS、提交点未到」的时刻。
            std::thread::sleep(Duration::from_secs(600));
            0
        }
        Err(err) => {
            eprintln!("子进程写入失败: {err}");
            1
        }
    }
}

fn cmd_selftest(args: &[String]) -> i32 {
    let out = flag(args, "--out").unwrap_or_else(default_out_dir);
    let rows = flag_usize(args, "--rows", 20_000);
    let root = PathBuf::from(&out).join("selftest");
    let _ = std::fs::remove_dir_all(&root);
    let mut failed = 0;
    for arm in ARMS {
        match scenarios::run_arm(arm, &root, rows, BLOCK_ROWS, 1) {
            Ok(summary) => {
                let bad: Vec<String> = summary
                    .outcomes
                    .iter()
                    .filter(|o| !o.ok)
                    .map(|o| format!("{}: {}", o.scenario, o.note))
                    .collect();
                if !summary.integrity_ok || !bad.is_empty() {
                    failed += 1;
                    eprintln!(
                        "[selftest] {arm} 完整性 {}，失败场景 {bad:?}",
                        if summary.integrity_ok { "OK" } else { "FAIL" }
                    );
                } else {
                    println!(
                        "[selftest] {arm} OK　{} 行　{} 字节　{} 场景全绿",
                        summary.rows,
                        summary.data_bytes,
                        summary.outcomes.len()
                    );
                }
            }
            Err(err) => {
                failed += 1;
                eprintln!("[selftest] {arm} 运行失败: {err}");
            }
        }
    }
    // 崩溃恢复单独跑一次（子进程 + SIGKILL），冒烟里也带上，否则这条链路从未被执行过。
    let exe = std::env::current_exe().unwrap_or_default();
    let verdict = scenarios::crash_recovery(
        "A-sqlite",
        &root,
        200_000,
        BLOCK_ROWS,
        Duration::from_millis(400),
        &exe,
    );
    println!(
        "[selftest] crash-recovery {} — {}",
        if verdict.ok { "OK" } else { "FAIL" },
        verdict.note
    );
    if !verdict.ok {
        failed += 1;
    }
    let _ = std::fs::remove_dir_all(&root);
    if failed == 0 {
        println!("[selftest] 全部通过");
        0
    } else {
        eprintln!("[selftest] 失败项 {failed}");
        1
    }
}

fn cmd_run(args: &[String]) -> i32 {
    let rows = flag_usize(args, "--rows", MAIN_ROWS);
    // `--samples` 是 `--repeats` 的同义别名（R-28 的口径是「≥ 20 样本」而不是
    // 「重复 20 次」，两者在此等价，但参数名跟报告对齐能少一层翻译）。
    // 两个都给时 `--samples` 优先：它更新、且出现意味着调用方要的是样本数。
    let repeats = flag_usize(args, "--samples", 0).max(flag_usize(args, "--repeats", REPEATS));
    let repeats = if repeats == 0 { REPEATS } else { repeats };
    let block_rows = flag_usize(args, "--block-rows", BLOCK_ROWS);
    let kill_ms = flag_usize(args, "--kill-ms", 1_500);
    let out = flag(args, "--out").unwrap_or_else(default_out_dir);
    // 臂序控制（P3 计划 §1）：`--arm-order reverse` 等价于把三臂倒过来跑。
    // 为什么需要它：POC-07 §9.1 实测「臂末高水位排序随臂序翻转」，而 R-28
    // 要判定「B concurrent-read 变慢」是回归还是假象——只有反序轮与正序轮
    // 方向一致，才能排除「同进程串行的后跑臂被前臂垫高」这一混淆因子。
    let arm_order = flag(args, "--arm-order").unwrap_or_else(|| "forward".to_string());
    // 臂名必须落在 [`ARMS`] 里：报告主键不接受自由文本（写错一个字母
    // 就会得到「某一臂凭空消失」的静默错误）。
    let mut arms: Vec<&'static str> = match flag(args, "--arms") {
        Some(raw) => {
            let mut picked: Vec<&'static str> = Vec::new();
            for name in raw.split(',') {
                let name = name.trim();
                match ARMS.iter().copied().find(|label| *label == name) {
                    Some(label) => picked.push(label),
                    None => {
                        eprintln!("未知臂名: {name}（可选 {ARMS:?}）");
                        return 64;
                    }
                }
            }
            picked
        }
        None => ARMS.to_vec(),
    };
    match arm_order.as_str() {
        "forward" => {}
        "reverse" => arms.reverse(),
        other => {
            eprintln!("未知 --arm-order: {other}（可选 forward / reverse）");
            return 64;
        }
    }
    let load_start = poc_07_storage::metrics::load_average();
    let root = PathBuf::from(&out).join(format!("{rows}rows"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("实验目录必须可建");

    let mut summaries: Vec<ArmSummary> = Vec::new();
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("poc-07-storage"));
    for arm in arms {
        eprintln!("▶ {arm}：{rows} 行 × {repeats} 次");
        match scenarios::run_arm(arm, &root, rows, block_rows, repeats) {
            Ok(mut summary) => {
                let crash = scenarios::crash_recovery(
                    arm,
                    &root,
                    rows.min(1_000_000),
                    block_rows,
                    Duration::from_millis(kill_ms as u64),
                    &exe,
                );
                summary.recovery_ms = crash.median_ms;
                summary.outcomes.push(crash);
                eprintln!(
                    "  完成：{} 行，{} 字节，索引 {} ms，完整性 {}",
                    summary.rows,
                    summary.data_bytes,
                    summary.index_ms,
                    if summary.integrity_ok {
                        "一致"
                    } else {
                        "不一致"
                    }
                );
                summaries.push(summary);
            }
            Err(err) => {
                eprintln!("  {arm} 失败: {err}");
                summaries.push(ArmSummary {
                    arm,
                    dir: root.join(arm).display().to_string(),
                    note: format!("运行失败: {err}"),
                    ..Default::default()
                });
            }
        }
    }

    let meta = Meta {
        generated_at_unix_ms: now_millis(),
        host: uname(),
        rustc: first_line("rustc --version"),
        cores: std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(0),
        mem_bytes: mem_bytes(),
        rows,
        repeats,
        block_rows,
        root: root.display().to_string(),
        arm_order: arm_order.clone(),
        load_avg_start: load_start,
        load_avg_end: poc_07_storage::metrics::load_average(),
    };
    let conclusions = conclusions::derive(&summaries);
    let report = report::build(meta, summaries, conclusions);
    // `--stem` 让控制实验（如反序重跑）不覆盖主产物。
    let stem = flag(args, "--stem").unwrap_or_else(|| format!("POC-07-{rows}rows"));
    let gate_code = if no_gate(args) {
        println!("门槛判定：已显式 --no-gate（控制实验只记录不判红）");
        0
    } else {
        report.gate_exit_code()
    };
    match report.write_to(Path::new(&out), &stem) {
        Ok((json, text)) => {
            println!("{}", report.console());
            println!("已写出：{json}\n已写出：{text}");
            if gate_code != 0 {
                eprintln!(
                    "§9.2 DoD-4 门槛未过：{} 项超门槛 → 退出码 {gate_code}",
                    report.gate.failed
                );
            }
            gate_code
        }
        Err(err) => {
            eprintln!("报告落盘失败: {err}");
            1
        }
    }
}

/// `remeasure`：单场景多样本复测（R-28）。
///
/// 只建一次主数据集，把同一个负载跑 `--samples` 次，产出一份独立的
/// `<stem>.json` / `<stem>.txt`。不给 `--stem` 会直接写到主基准同名文件上，
/// 所以这里强制要求带 stem（避免覆盖已归档证据）。
fn cmd_remeasure(args: &[String]) -> i32 {
    let Some(arm_raw) = flag(args, "--arm") else {
        eprintln!("remeasure 需要 --arm");
        return 64;
    };
    let Some(arm) = ARMS
        .iter()
        .copied()
        .find(|label| *label == arm_raw.as_str())
    else {
        eprintln!("未知臂名: {arm_raw}（可选 {ARMS:?}）");
        return 64;
    };
    let Some(scenario_raw) = flag(args, "--scenario") else {
        eprintln!("remeasure 需要 --scenario");
        return 64;
    };
    let Some(scenario) = scenarios::REMEASURABLE
        .iter()
        .copied()
        .find(|label| *label == scenario_raw.as_str())
    else {
        eprintln!(
            "未知场景: {scenario_raw}（可选 {:?}）",
            scenarios::REMEASURABLE
        );
        return 64;
    };
    let samples = flag_usize(args, "--samples", 0);
    if samples == 0 {
        eprintln!("remeasure 需要 --samples N（R-28 的门槛是 N ≥ 20）");
        return 64;
    }
    let rows = flag_usize(args, "--rows", MAIN_ROWS);
    let block_rows = flag_usize(args, "--block-rows", BLOCK_ROWS);
    let out = flag(args, "--out").unwrap_or_else(default_out_dir);
    let stem = match flag(args, "--stem") {
        Some(stem) => stem,
        None => {
            eprintln!("remeasure 必须带 --stem NAME：不带会覆写已归档的主基准产物");
            return 64;
        }
    };
    if samples < 20 {
        eprintln!("提醒：样本 {samples} < 20，算出的 p95 仍近似 max（POC-07 报告 §12 第 3 条）");
    }
    let root = PathBuf::from(&out).join(format!("{rows}rows-remeasure"));
    let _ = std::fs::remove_dir_all(&root);
    if let Err(err) = std::fs::create_dir_all(&root) {
        eprintln!("实验目录建不起来: {err}");
        return 1;
    }
    let load_start = poc_07_storage::metrics::load_average();
    eprintln!("▶ {arm} / {scenario}：{rows} 行 × {samples} 样本");
    let outcome = match scenarios::remeasure(arm, scenario, &root, rows, block_rows, samples) {
        Ok(outcome) => outcome,
        Err(err) => {
            eprintln!("复测失败: {err}");
            return 1;
        }
    };
    let meta = Meta {
        generated_at_unix_ms: now_millis(),
        host: uname(),
        rustc: first_line("rustc --version"),
        cores: std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(0),
        mem_bytes: mem_bytes(),
        rows,
        repeats: outcome.repeats,
        block_rows,
        root: root.display().to_string(),
        arm_order: flag(args, "--arm-order").unwrap_or_else(|| format!("remeasure:{arm}")),
        load_avg_start: load_start,
        load_avg_end: poc_07_storage::metrics::load_average(),
    };
    let summary = ArmSummary {
        arm,
        dir: root.join(arm).display().to_string(),
        rows: outcome.rows,
        integrity_ok: outcome.ok,
        checksum: 0,
        expected_checksum: 0,
        note: format!(
            "单场景复测：{} 样本；load {:.2} → {:.2}",
            outcome.repeats, meta.load_avg_start[0], meta.load_avg_end[0]
        ),
        outcomes: vec![outcome.clone()],
        ..Default::default()
    };
    let gate = report::evaluate_gate(std::slice::from_ref(&summary), rows);
    let mut lines = vec![format!(
        "{arm} / {scenario}：p50 {:.2} ms、p95 {:.2} ms、min {:.2}、max {:.2}（{} 样本）",
        outcome.median_ms, outcome.p95_ms, outcome.min_ms, outcome.max_ms, outcome.repeats
    )];
    for row in gate.rows.iter().filter(|r| r.arm == arm) {
        lines.push(format!(
            "门槛 {} / {} {}：实测 {:.2} → {:?}",
            row.arm, row.scenario, row.rule, row.observed, row.passed
        ));
    }
    lines.push(format!(
        "load average 1m：{:.2} → {:.2}（macOS 不可绑核的替代证据，P3 计划 §1）",
        meta.load_avg_start[0], meta.load_avg_end[0]
    ));
    let report = report::build(meta, vec![summary], lines);
    if let Err(err) = report.write_to(Path::new(&out), &stem) {
        eprintln!("报告落盘失败: {err}");
        return 1;
    }
    println!("{}", report.console());
    println!("已写出：{out}/{stem}.json 与 {out}/{stem}.txt");
    let _ = std::fs::remove_dir_all(&root);
    if args.iter().any(|a| a == "--json") {
        println!("{}", report.json());
    }
    if no_gate(args) {
        0
    } else {
        report.gate_exit_code()
    }
}

/// §10.6 六项分类结论的**自动草稿**：只根据实测给出「谁更快」，
/// 真正的选型判断写在 `poc/reports/POC-07-实验报告.md`（要人签字）。
mod conclusions {
    use crate::scenarios::ArmSummary;

    fn best<F: Fn(&ArmSummary) -> f64>(
        arms: &[ArmSummary],
        key: F,
        larger_is_better: bool,
    ) -> Option<String> {
        let mut pick: Option<(&ArmSummary, f64)> = None;
        for arm in arms {
            let value = key(arm);
            if value.is_nan() || value <= 0.0 {
                continue;
            }
            match pick {
                Some((_, best))
                    if if larger_is_better {
                        value <= best
                    } else {
                        value >= best
                    } => {}
                _ => pick = Some((arm, value)),
            }
        }
        pick.map(|(arm, value)| format!("{}（{value:.0}）", arm.arm))
    }

    pub fn derive(arms: &[ArmSummary]) -> Vec<String> {
        let throughput = |arm: &ArmSummary| -> f64 {
            arm.outcomes
                .iter()
                .find(|o| o.scenario == "bulk-write")
                .map(|o| o.rows_per_sec)
                .unwrap_or(f64::NAN)
        };
        let worst_query = |arm: &ArmSummary| -> f64 {
            arm.outcomes
                .iter()
                .filter(|o| {
                    matches!(
                        o.scenario,
                        "time-range"
                            | "thread-filter"
                            | "method-filter"
                            | "trace-lookup"
                            | "multi-condition"
                    )
                })
                .map(|o| o.median_ms)
                .fold(0.0f64, f64::max)
        };
        let scenario_ms = |arm: &ArmSummary, name: &str| -> f64 {
            arm.outcomes
                .iter()
                .find(|o| o.scenario == name)
                .map(|o| o.median_ms)
                .unwrap_or(f64::NAN)
        };
        let scenario_val = |arm: &ArmSummary, name: &str| -> f64 {
            arm.outcomes
                .iter()
                .find(|o| o.scenario == name)
                .map(|o| o.rows_per_sec)
                .unwrap_or(f64::NAN)
        };
        let find = |label: &str| arms.iter().find(|a| a.arm == label);
        let sqlite = find("A-sqlite");
        let hybrid = find("B-hybrid");
        let memory = find("C-memory");
        let fmt = |value: Option<f64>| {
            value
                .map(|v| format!("{v:.0} ms"))
                .unwrap_or_else(|| "未采集".to_string())
        };
        // 量值字段：NaN（场景未跑或跑失败）写成「未采集」而不是「nan」。
        let num = |value: f64| -> String {
            if value.is_nan() {
                "未采集".to_string()
            } else {
                format!("{value:.0}")
            }
        };
        let arm_num = |arm: Option<&ArmSummary>, name: &str| -> String {
            arm.map(|a| num(scenario_val(a, name)))
                .unwrap_or_else(|| "未采集".to_string())
        };
        let mut out = Vec::new();
        out.push(format!(
            "写入吞吐最优：{}",
            best(arms, throughput, true).unwrap_or_else(|| "未采集".to_string())
        ));
        out.push(format!(
            "查询延迟最优（最差场景 p50 最小）：{}",
            best(arms, worst_query, false).unwrap_or_else(|| "未采集".to_string())
        ));
        // —— §10.6 六项分类结论（自动草稿，最终以实验报告为准）——
        out.push(format!(
            "1) 入 SQLite：元数据与关系对象（Dataset/Part 清单/Provenance/Finding/Evidence/Task）。旁证：A 臂建索引 {}，而 B 臂提交点 {}——关系层的固定成本量级低且可接受。",
            fmt(sqlite.map(|a| a.index_ms)),
            fmt(hybrid.map(|a| a.index_ms))
        ));
        out.push(format!(
            "2) 入列式：高频观测（CPU 样本/GC 事件/分配事件）。旁证：B 臂批量写 {} 行/秒 vs A 臂 {} 行/秒。",
            arm_num(hybrid, "bulk-write"),
            arm_num(sqlite, "bulk-write")
        ));
        out.push("3) 入专用文件：原始 artifact（JFR/HPROF/GC log/Thread dump）不落任何数据库，只进 raw/ 存指纹与 checksum（WP-P2-008）。".to_string());
        out.push(format!(
            "4) 走 SQLite 的查询：点查与强关系查询（Trace 下钻、按 dataset/jvm 过滤、Finding 关联）。实测 Trace 查询：A {}，B {}。",
            fmt(sqlite.map(|a| scenario_ms(a, "trace-lookup"))),
            fmt(hybrid.map(|a| scenario_ms(a, "trace-lookup")))
        ));
        out.push(format!(
            "5) 走列式扫描的查询：时间范围/低基数过滤/聚合。实测时间范围：A {} vs B {}；method 过滤：A {} vs B {}。",
            fmt(sqlite.map(|a| scenario_ms(a, "time-range"))),
            fmt(hybrid.map(|a| scenario_ms(a, "time-range"))),
            fmt(sqlite.map(|a| scenario_ms(a, "method-filter"))),
            fmt(hybrid.map(|a| scenario_ms(a, "method-filter")))
        ));
        out.push(
            "6) 跨存储一致性：以 Manifest 为提交点，先写 part 后提交清单，元数据表只缓存已提交版本；未提交的 part 可重放或删除（§11.5）。"
                .to_string(),
        );
        // —— 每臂一行实测小结 ——
        for arm in arms {
            out.push(format!(
                "{}：{} 行 / {} 字节 / 索引 {} ms / 恢复 {} ms / 完整性 {}{}",
                arm.arm,
                arm.rows,
                arm.data_bytes,
                arm.index_ms,
                arm.recovery_ms,
                if arm.integrity_ok {
                    "一致"
                } else {
                    "不一致"
                },
                memory
                    .map(|m| format!(
                        "（内存下界写入 {} 行/秒）",
                        scenario_val(m, "bulk-write").round()
                    ))
                    .unwrap_or_default()
            ));
        }
        out
    }
}

fn default_out_dir() -> String {
    // 相对 manifest 目录定位，避免 `cargo run` 的 cwd 差异把报告写到别处。
    match Path::new(env!("CARGO_MANIFEST_DIR")).parent() {
        Some(parent) => parent.join("reports/data").display().to_string(),
        None => "poc/reports/data".to_string(),
    }
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn uname() -> String {
    let output = std::process::Command::new("uname")
        .args(["-srm"])
        .stderr(Stdio::null())
        .output();
    match output {
        Ok(out) => String::from_utf8_lossy(&out.stdout).trim().to_string(),
        Err(_) => "unknown".to_string(),
    }
}

fn first_line(command: &str) -> String {
    let mut parts = command.split(' ');
    let program = parts.next().unwrap_or("true");
    let output = std::process::Command::new(program)
        .args(parts.collect::<Vec<_>>())
        .stderr(Stdio::null())
        .output();
    match output {
        Ok(out) => String::from_utf8_lossy(&out.stdout)
            .lines()
            .next()
            .unwrap_or("")
            .to_string(),
        Err(_) => "unknown".to_string(),
    }
}

/// macOS 的 `hw.memsize`。读不到就返回 0（报告里显示为未知，不影响判定）。
fn mem_bytes() -> u64 {
    let output = std::process::Command::new("sysctl")
        .args(["-n", "hw.memsize"])
        .stderr(Stdio::null())
        .output();
    match output {
        Ok(out) => String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse()
            .unwrap_or(0),
        Err(_) => 0,
    }
}
