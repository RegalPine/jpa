//! DoD1 证据（CLI 侧）：`jpa` 二进制跑演示场景产出的业务计数与 DTO 摘要，
//! 必须与 Desktop 侧、以及与基线文件逐项一致（JPA-09-002 §5 DoD1、JPA-09-005 §4.2 WP-P1-009/010）。
//!
//! 断言分三层：
//! 1. 同一进程外两次独立运行的结果，抹去身份与时刻后必须完全相同（可复现性）；
//! 2. 该结果必须等于 `tests/fixtures/parity/scenario-demo.json` 基线（跨入口对齐锚点）；
//! 3. 11 项计数必须齐全，stdout 必须是单一 JSON 文档，诊断必须走 stderr。
//!
//! 基线再生成：`JPA_BLESS_PARITY=1 cargo test -p jpa-app-cli --test parity`。

use std::path::Path;

use assert_cmd::Command;
use jpa_application::ScenarioSummary;
use predicates::prelude::*;
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Deserialize)]
struct Envelope {
    ok: bool,
    data: Option<Value>,
    #[allow(dead_code)]
    error: Option<Value>,
}

const SCENARIO_NAME: &str = "demo:cpu-busy";
const CPU_BUSY_MS: &str = "150";

fn golden_path() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace 根必须可定位")
        .join("tests/fixtures/parity/scenario-demo.json")
}

/// 跑一次 CLI，返回抹去身份与时刻后的场景摘要。
fn run_once(dir: &Path) -> ScenarioSummary {
    let mut cmd = Command::cargo_bin("jpa").expect("jpa 二进制必须存在");
    cmd.arg("--json")
        .arg("--ephemeral")
        .arg("--quiet")
        .arg("--data-dir")
        .arg(dir)
        .args(["task", "submit"])
        .args(["--type", "demo"])
        .args(["--cpu-busy", CPU_BUSY_MS])
        .args(["--name", SCENARIO_NAME])
        .args(["--wait", "30"]);

    let output = cmd.output().expect("CLI 必须可执行");
    assert!(
        output.status.success(),
        "演示场景应以退出码 0 结束，实际 {:?}",
        output.status.code()
    );
    assert!(
        output.stderr.is_empty(),
        "结果诊断不得混入 stderr：{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("stdout 必须是 UTF-8");
    // stdout 只能是单一 JSON 文档：不能有第二行日志混进来。
    let envelope: Envelope = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|err| panic!("stdout 必须是单一 JSON 文档：{err}\n{stdout}"));
    assert!(envelope.ok, "`ok` 必须为 true：{envelope:?}");
    let data = envelope.data.expect("成功时必须携带 data");
    let summary: ScenarioSummary =
        serde_json::from_value(data).expect("data 必须能反序列化为 ScenarioSummary");
    summary.comparable()
}

#[test]
fn cli_scenario_is_reproducible_and_matches_the_shared_baseline() {
    let dir_a = tempfile::tempdir().expect("临时目录必须可建");
    let dir_b = tempfile::tempdir().expect("临时目录必须可建");

    let first = run_once(dir_a.path());
    let second = run_once(dir_b.path());

    // 1) 可复现性
    let diff = first.counters.diff(&second.counters);
    assert!(
        diff.is_empty(),
        "两次独立运行的 11 项计数出现漂移：{diff:?}"
    );
    assert_eq!(first, second, "两次独立运行的 DTO 摘要必须逐项相等");

    // 2) 与基线对齐（Desktop 侧的 parity.rs 断言同一文件）
    let golden = golden_path();
    if std::env::var("JPA_BLESS_PARITY").is_ok() {
        std::fs::create_dir_all(golden.parent().expect("基线目录必须存在")).unwrap();
        std::fs::write(
            &golden,
            format!("{}\n", serde_json::to_string_pretty(&first).unwrap()),
        )
        .unwrap();
        eprintln!("已写出基线 {}", golden.display());
        return;
    }
    let text = std::fs::read_to_string(&golden)
        .unwrap_or_else(|err| panic!("缺少基线 {}：{err}", golden.display()));
    let baseline: ScenarioSummary = serde_json::from_str(&text).expect("基线必须是合法 JSON");
    assert_eq!(
        first.counters.entries().to_vec(),
        baseline.counters.entries().to_vec(),
        "CLI 与基线的业务计数不一致"
    );
    assert_eq!(first, baseline, "CLI 与基线的 DTO 摘要不一致");

    // 3) 计数口径本身
    assert_eq!(first.counters.entries().len(), 11);
    assert_eq!(first.task.state, "COMPLETED");
    assert_eq!(first.task.percentage, Some(100));
    assert_eq!(first.counters.submitted, 1);
    // 并发预算接线（WP-P1-007）：单任务场景既不能漏还槽位，也不该被拦。
    assert_eq!(first.snapshot.held_slots, 0, "终态后不得仍占用并发槽位");
    assert_eq!(
        first.snapshot.slot_denials, 0,
        "默认预算下单个演示任务不该被拦下"
    );
    assert_eq!(first.counters.admitted, 1);
    assert_eq!(first.counters.completions, 1);
    assert_eq!(first.counters.cancellations, 0);
    assert_eq!(first.counters.failures, 0);
    assert!(first.counters.transitions >= 5, "至少走完 5 条状态边");
}

#[test]
fn cli_cancellation_scenario_is_deterministic_and_exits_14() {
    let dir = tempfile::tempdir().expect("临时目录必须可建");
    let mut cmd = Command::cargo_bin("jpa").expect("jpa 二进制必须存在");
    let output = cmd
        .arg("--json")
        .arg("--ephemeral")
        .arg("--quiet")
        .arg("--data-dir")
        .arg(dir.path())
        .args(["task", "submit"])
        .args(["--type", "demo"])
        .args(["--cpu-busy", "6000"])
        .args(["--cancel-after", "400"])
        .args(["--name", "demo:cancel"])
        .output()
        .expect("CLI 必须可执行");

    // 14 = 已取消（JPA-06-002 §23.1）
    assert_eq!(output.status.code(), Some(14));
    let envelope: Envelope = serde_json::from_slice(&output.stdout).expect("stdout 必须是 JSON");
    assert!(!envelope.ok, "取消不是成功");
    let summary: ScenarioSummary = serde_json::from_value(envelope.data.unwrap()).unwrap();
    assert_eq!(summary.task.state, "CANCELLED");
    assert_eq!(summary.counters.cancellations, 1, "取消计数不得重复");
    assert_eq!(summary.counters.completions, 0);
    assert_eq!(summary.counters.submitted, 1);
    assert!(
        summary.task.percentage.is_none(),
        "总量未知时不得伪造百分比"
    );
}

#[test]
fn usage_and_capability_failures_use_the_mapped_exit_codes() {
    let dir = tempfile::tempdir().expect("临时目录必须可建");

    // 2：用法错误（clap 解析失败）
    Command::cargo_bin("jpa")
        .expect("jpa 二进制必须存在")
        .args([
            "--ephemeral",
            "task",
            "submit",
            "--type",
            "not-a-type",
            "ghost",
        ])
        .assert()
        .code(2);

    // 6：能力不支持（P1 未实装的任务类型）
    let mut unsupported = Command::cargo_bin("jpa").expect("jpa 二进制必须存在");
    unsupported
        .arg("--ephemeral")
        .arg("--data-dir")
        .arg(dir.path())
        .args(["task", "submit"])
        .args(["--type", "heap-dump"])
        .assert()
        .code(6)
        .stderr(predicate::str::contains("退出码 6"))
        .stderr(predicate::str::contains("CAPABILITY_UNSUPPORTED"));

    // 2：非法任务 ID（usage 层先拦）
    Command::cargo_bin("jpa")
        .expect("jpa 二进制必须存在")
        .args(["--ephemeral", "task", "status", "not-a-uuid"])
        .assert()
        .code(2);

    // 3：未知配置键 -> 配置错误
    Command::cargo_bin("jpa")
        .expect("jpa 二进制必须存在")
        .args(["--ephemeral", "config", "get", "no.such.key"])
        .assert()
        .code(3);
}

#[test]
fn version_and_json_flag_keep_stdout_and_stderr_separated() {
    let mut cmd = Command::cargo_bin("jpa").expect("jpa 二进制必须存在");
    let output = cmd
        .args(["--json", "--ephemeral", "version"])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty(), "version 不应向 stderr 写东西");
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["data"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(value["ok"], serde_json::json!(true));
    let modules = value["data"]["modules"].as_array().unwrap();
    assert_eq!(modules.len(), 6, "task 的 6 个模块必须全部列出");
}
