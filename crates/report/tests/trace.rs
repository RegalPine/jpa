//! trace 域渲染器用例（C10 / D-338 自 `src/trace.rs` 随码搬来）
//!
//! C10 / **D-338** 的位置说明：用例名与断言与拆分前逐字一致（「测试随码走」按 crate
//! 计，不按文件计），但从 `src/trace.rs` 的 `#[cfg(test)]` 搬到了本文件——因为
//! `jpa-application → jpa-report` 是正向边，`trace.rs` 的用例又要用真 service 现算输入
//! （PD-107：手搓 DTO 会让「取数层与渲染层口径漂移」重新变成隐形项），而 dev 反向边
//! 会让 `cargo test -p jpa-report` 同时出现两份 `jpa_report` 元数据，把本 crate 自己的
//! DTO 判成另一个类型（E0308）。集成测试目标里只有一份，故类型对得上。

// C10 / D-338：拆分前由 `use super::*` 继承的口径面，现在显式点名——渲染器公开面
// + 本域 DTO（同一份类型，见文件头的位置说明）。
use jpa_application::trace_service::{TraceAnalyzeOptions, TraceService};
use jpa_report::model::trace::*;
use jpa_report::*;
use std::path::{Path, PathBuf};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crate 的上两级就是仓库根")
        .to_path_buf()
}

fn analyze(second: Option<PathBuf>, focus: Option<&str>) -> TraceAnalysisReport {
    TraceService::default()
        .analyze(&TraceAnalyzeOptions {
            file: repo_root()
                .join("tests/fixtures/trace/GD-P25-jdk21-otlp-json-spans/raw/otlp-trace.json"),
            thread_dump: second,
            focus: focus.map(str::to_string),
            max_hops: None,
        })
        .expect("GD-P25 是合法输入")
}

#[test]
fn markdown_puts_the_three_disclaimers_before_any_number() {
    let report = analyze(None, None);
    let text = TraceReport::new(&report).markdown();
    let header = text.find("# JPA 调用链分析报告").expect("有标题");
    let disclaimer = text.find("## 免责声明").expect("有免责段");
    let numbers = text.find("归出 Span").expect("有来源行");
    assert!(header < numbers && disclaimer < numbers);
    assert_eq!(report.disclaimers.len(), 3);
    for line in &report.disclaimers {
        assert!(text.contains(line.as_str()), "免责段必须原文出现：{line}");
    }
}

#[test]
fn gd_p25_otlp_only_arm_reconciles_the_line_level_facts() {
    // 重叠枚举需要一个对照组（GD-P25 的 `housekeeping` Span）；不给就不枚举。
    let report = analyze(None, Some("housekeeping"));
    // GD-P25 golden：180 Span、base64 标识 180、孤儿父 6、重叠 242（全跨 trace）。
    assert_eq!(report.source.domain_spans, 180);
    assert_eq!(
        report.source.id_style_counts,
        vec![("base64".to_string(), 180)]
    );
    assert_eq!(report.source.orphan_parent_spans, 6);
    assert_eq!(report.tree.orphan_pairs.len(), 6);
    assert_eq!(report.critical_path.overlap_pairs, 242);
    assert_eq!(report.critical_path.cross_trace_overlap, 242);
}

#[test]
fn the_four_guardrail_counters_are_zero_not_absent() {
    let report = analyze(None, None);
    assert_eq!(report.tree.filled_parent_count, 0);
    assert_eq!(report.tree.synthesized_root_count, 0);
    assert_eq!(report.critical_path.edges_from_overlap, 0);
    assert_eq!(report.logical_call.overlap_derived_relations, 0);
    assert_eq!(report.jvm_link.asserted_absent, 0);
    assert_eq!(report.jvm_link.causal_claims, 0);
    let text = TraceReport::new(&report).markdown();
    assert!(text.contains("由重叠生成的边：0（恒 0）"));
}

#[test]
fn json_envelope_uses_trace_report_kind() {
    let report = analyze(None, None);
    let value: serde_json::Value = serde_json::from_str(&TraceReport::new(&report).json()).unwrap();
    assert_eq!(value["kind"], "jpa-trace-report");
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["tree"]["span_total"], 180);
}

#[test]
fn without_a_thread_dump_the_link_arms_are_declared_unsupplied() {
    let report = analyze(None, None);
    assert!(report
        .jvm_link
        .arms_that_were_supplied
        .contains(&"otlp-spans".to_string()));
    assert!(!report
        .jvm_link
        .arms_that_were_supplied
        .contains(&"thread-dump-threads".to_string()));
    assert!(report.partial, "没给线程快照时本段必须是部分成功");
    assert!(report
        .notes
        .iter()
        .any(|note| note.contains("没有提供 Thread Dump")));
}
