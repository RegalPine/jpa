//! lock 域渲染器用例（C10 / D-338 自 `src/lock.rs` 随码搬来）
//!
//! C10 / **D-338** 的位置说明：用例名与断言与拆分前逐字一致（「测试随码走」按 crate
//! 计，不按文件计），但从 `src/lock.rs` 的 `#[cfg(test)]` 搬到了本文件——因为
//! `jpa-application → jpa-report` 是正向边，`lock.rs` 的用例又要用真 service 现算输入
//! （PD-107：手搓 DTO 会让「取数层与渲染层口径漂移」重新变成隐形项），而 dev 反向边
//! 会让 `cargo test -p jpa-report` 同时出现两份 `jpa_report` 元数据，把本 crate 自己的
//! DTO 判成另一个类型（E0308）。集成测试目标里只有一份，故类型对得上。

// C10 / D-338：拆分前由 `use super::*` 继承的口径面，现在显式点名——渲染器公开面
// + 本域 DTO（同一份类型，见文件头的位置说明）。
use jpa_application::lock_service::{LockAnalyzeOptions, LockService};
use jpa_application::thread_service::ThreadAnalyzeOptions;
use jpa_report::model::lock::*;
use jpa_report::*;

fn repo_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("crate 的上两级就是仓库根")
        .to_path_buf()
}

fn fixture(name: &str) -> std::path::PathBuf {
    repo_root().join(name)
}

const DEADLOCK: &str =
    "tests/fixtures/threaddump/GD-S07-jdk21-darwin-arm64-deadlock/raw/thread-dump.txt";

fn analyze(path: std::path::PathBuf, second: Option<std::path::PathBuf>) -> LockAnalysisReport {
    LockService::default()
        .analyze(&LockAnalyzeOptions {
            file: path,
            second_file: second,
            top: 10,
        })
        .expect("GD-S07 是合法输入")
}

#[test]
fn a_single_snapshot_publishes_no_aggregatable_contention() {
    let report = analyze(fixture(DEADLOCK), None);
    assert!(report.contention.snapshot_only);
    assert_eq!(
        report.contention.aggregatable, 0,
        "§9.4：单次快照一条都进不了统计"
    );
    assert!(report.contention.publishable_total_ns.is_none());
    let text = LockReport::new(&report).markdown();
    assert!(text.contains("## 免责声明"));
    assert!(text.contains("四口径不合并"));
    assert!(
        text.find("## 免责声明").expect("有免责段") < text.find("## 竞争").expect("有竞争段"),
        "免责段必须排在数字之前"
    );
}

#[test]
fn the_projection_keeps_the_same_edge_count_as_the_thread_side() {
    let lock = analyze(fixture(DEADLOCK), None);
    let thread = jpa_application::thread_service::ThreadService::default()
        .analyze(&ThreadAnalyzeOptions {
            file: fixture(DEADLOCK),
            second_file: None,
            extra_pool_prefix: Vec::new(),
        })
        .expect("同上");
    // 两个 service 共用同一份 DumpBundle，同一张图上的事实必须逐数相等。
    // `WaitForGraph.edges` 含悬挂边（`wait_graph` 用 `is_dangling()` 单独计数），
    // golden 的 `wait_for_edge_count: 4` 对应的是**持有者已知**的那一半。
    assert_eq!(lock.graph.edge_count, 8, "GD-S07：4 条实边 + 4 条悬挂边");
    assert_eq!(lock.graph.dangling_edge_count, 4);
    assert_eq!(
        lock.graph.resolved_edge_count, 4,
        "GD-S07 golden wait_for_edge_count"
    );
    assert!(lock.graph.covers_every_edge);
    assert_eq!(lock.event_count, thread.source.normalized_events);
    assert_eq!(lock.source_file, thread.source.file);
}

#[test]
fn json_envelope_uses_lock_report_kind() {
    let report = analyze(fixture(DEADLOCK), None);
    let value: serde_json::Value = serde_json::from_str(&LockReport::new(&report).json()).unwrap();
    assert_eq!(value["kind"], "jpa-lock-report");
    assert_eq!(value["graph"]["graph_completeness"], "PARTIAL");
    assert_eq!(value["conclusion"]["label"], "PARTIAL_SUCCESS");
    assert_eq!(value["conclusion"]["code"], 17);
}
