//! DoD1 证据（Desktop 侧）：与 `crates/app-cli/tests/parity.rs` 断言同一基线
//! `tests/fixtures/parity/scenario-demo.json`（JPA-09-002 §5 DoD1）。
//!
//! Desktop 侧不创建窗口：直接复用 `DesktopApp::run_demo_scenario`，
//! 它内部调用的就是 CLI 使用的同一个 `ApplicationService::run_demo_scenario_named`。

use jpa_app_desktop::DesktopApp;
use jpa_application::ScenarioSummary;

const SCENARIO_NAME: &str = "demo:cpu-busy";
const CPU_BUSY_MS: u64 = 150;

fn golden_path() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace 根必须可定位")
        .join("tests/fixtures/parity/scenario-demo.json")
}

/// 用一个全新的 DesktopApp 跑一遍场景（每次都是干净的计数器与内存仓储）。
fn run_once() -> ScenarioSummary {
    let dir = tempfile::tempdir().expect("临时目录必须可建");
    let mut app = DesktopApp::new(Some(dir.path().to_path_buf())).with_service_options(
        jpa_application::ServiceOptions::new("tester", "desktop").ephemeral(),
    );
    app.demo_name = SCENARIO_NAME.to_string();
    app.demo_cpu_busy_ms = CPU_BUSY_MS;
    let summary = app
        .run_demo_scenario(None)
        .expect("Desktop 演示场景必须跑通");
    assert_eq!(summary.entry, "desktop", "入口标签必须来自 Desktop");
    // 场景结果同时被 UI 状态持有，确保 parity 断言的是「界面上真拿到的东西」
    assert_eq!(app.last_summary.as_ref(), Some(&summary));
    summary.comparable()
}

#[test]
fn desktop_scenario_matches_the_shared_baseline() {
    let first = run_once();
    let second = run_once();
    let diff = first.counters.diff(&second.counters);
    assert!(
        diff.is_empty(),
        "Desktop 两次独立运行的 11 项计数出现漂移：{diff:?}"
    );
    assert_eq!(first, second, "Desktop 两次独立运行的摘要必须逐项相等");

    let golden = golden_path();
    let text = std::fs::read_to_string(&golden).unwrap_or_else(|err| {
        panic!(
            "缺少基线 {}（先运行 `JPA_BLESS_PARITY=1 cargo test -p jpa-app-cli --test parity`）：{err}",
            golden.display()
        )
    });
    let baseline: ScenarioSummary = serde_json::from_str(&text).expect("基线必须是合法 JSON");

    // 这一行就是 DoD1 的正面证据：Desktop == CLI 基线，逐项相等。
    assert_eq!(
        first.counters.entries().to_vec(),
        baseline.counters.entries().to_vec(),
        "Desktop 与 CLI 基线的业务计数不一致"
    );
    assert_eq!(first, baseline, "Desktop 与 CLI 基线的 DTO 摘要不一致");

    // 反向确认：入口标签被抹平后才相等，说明两侧确实只有身份差异。
    let mut tagged = run_once();
    tagged.entry = "desktop".to_string();
    let mut golden_tagged = baseline.clone();
    golden_tagged.entry = "cli".to_string();
    assert_ne!(tagged.entry, golden_tagged.entry, "两侧入口标签本来就不同");
    assert_eq!(tagged.comparable(), golden_tagged.comparable());
}

#[test]
fn desktop_counters_cover_the_eleven_parity_fields() {
    let summary = run_once();
    assert_eq!(summary.counters.entries().len(), 11);
    for (name, value) in summary.counters.entries() {
        match name {
            "submitted" | "admitted" | "dispatched" | "completions" | "transitions"
            | "audit_records" => {
                assert!(value >= 1, "{name} 至少应为 1，实际 {value}");
            }
            _ => {}
        }
    }
    assert_eq!(summary.counters.cancellations, 0);
    assert_eq!(summary.counters.failures, 0);
    assert_eq!(summary.task.state, "COMPLETED");
    assert_eq!(summary.task.percentage, Some(100));
}
