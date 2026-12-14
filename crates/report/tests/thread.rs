//! thread 域渲染器用例（C10 / D-338 自 `src/thread.rs` 随码搬来）
//!
//! C10 / **D-338** 的位置说明：用例名与断言与拆分前逐字一致（「测试随码走」按 crate
//! 计，不按文件计），但从 `src/thread.rs` 的 `#[cfg(test)]` 搬到了本文件——因为
//! `jpa-application → jpa-report` 是正向边，`thread.rs` 的用例又要用真 service 现算输入
//! （PD-107：手搓 DTO 会让「取数层与渲染层口径漂移」重新变成隐形项），而 dev 反向边
//! 会让 `cargo test -p jpa-report` 同时出现两份 `jpa_report` 元数据，把本 crate 自己的
//! DTO 判成另一个类型（E0308）。集成测试目标里只有一份，故类型对得上。

// C10 / D-338：拆分前由 `use super::*` 继承的口径面，现在显式点名——渲染器公开面
// + 本域 DTO（同一份类型，见文件头的位置说明）。
use jpa_application::thread_service::{ThreadAnalyzeOptions, ThreadService};
use jpa_report::model::thread::*;
use jpa_report::*;

fn repo_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("crate 的上两级就是仓库根")
        .to_path_buf()
}

fn analyze(name: &str) -> ThreadAnalysisReport {
    let path = repo_root().join(name);
    ThreadService::default()
        .analyze(&ThreadAnalyzeOptions {
            file: path,
            second_file: None,
            extra_pool_prefix: Vec::new(),
        })
        .expect("GD-S07 是合法输入")
}

#[test]
fn markdown_puts_the_three_disclaimers_before_any_number() {
    let report =
        analyze("tests/fixtures/threaddump/GD-S07-jdk21-darwin-arm64-deadlock/raw/thread-dump.txt");
    let text = ThreadReport::new(&report).markdown();
    let header = text.find("# JPA 线程分析报告").expect("有标题");
    let disclaimer = text.find("## 免责声明").expect("有免责段");
    let first_count = text.find("线程块").expect("有来源行");
    assert!(header < disclaimer && disclaimer < first_count);
    assert_eq!(report.disclaimers.len(), 3);
    for line in &report.disclaimers {
        assert!(text.contains(line.as_str()), "免责段必须原文出现：{line}");
    }
}

#[test]
fn json_envelope_uses_thread_report_kind_and_partial_conclusion() {
    let report =
        analyze("tests/fixtures/threaddump/GD-S07-jdk21-darwin-arm64-deadlock/raw/thread-dump.txt");
    let text = ThreadReport::new(&report).json();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["kind"], "jpa-thread-report");
    // v2：`stacks`（M1）与 `cross_dump`（M3）两个可选段加入后的信封版本号。
    assert_eq!(value["schema_version"], 2);
    assert_eq!(value["conclusion"]["code"], 17);
    assert_eq!(value["conclusion"]["label"], "PARTIAL_SUCCESS");
}

#[test]
fn gd_s07_deadlock_numbers_survive_the_product_channel() {
    let report =
        analyze("tests/fixtures/threaddump/GD-S07-jdk21-darwin-arm64-deadlock/raw/thread-dump.txt");
    // GD-S07 golden：31 线程、4 等待边、2 个候选环、环上 4 线程、JVM 自述 4 对。
    assert_eq!(report.source.thread_blocks, 31);
    assert_eq!(report.deadlock.cycle_count, 2);
    assert_eq!(report.deadlock.cycle_thread_count, 4);
    assert_eq!(report.source.jvm_declared_deadlock_sections, 2);
    // 单次快照：等级封顶 CANDIDATE，且不得断言「无死锁」。
    assert_eq!(report.deadlock.grade, "CANDIDATE");
    assert!(!report.deadlock.negative_is_assertable);
}

#[test]
fn absent_ownable_section_is_reported_as_gap_not_zero() {
    let report =
        analyze("tests/fixtures/threaddump/GD-S07-jdk21-darwin-arm64-deadlock/raw/thread-dump.txt");
    // 该夹具带 `-l`，ownable 段存在；缺段的那件走 absent_reason 分支。
    assert!(
        report.source.ownable_sections > 0 || report.source.ownable_is_gap,
        "要么有段，要么显式报缺口，不能两者皆假"
    );
}
