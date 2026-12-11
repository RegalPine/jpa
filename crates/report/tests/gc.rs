//! gc 域渲染器用例（C10 / D-338 自 `src/gc.rs` 随码搬来）
//!
//! C10 / **D-338** 的位置说明：用例名与断言与拆分前逐字一致（「测试随码走」按 crate
//! 计，不按文件计），但从 `src/gc.rs` 的 `#[cfg(test)]` 搬到了本文件——因为
//! `jpa-application → jpa-report` 是正向边，`gc.rs` 的用例又要用真 service 现算输入
//! （PD-107：手搓 DTO 会让「取数层与渲染层口径漂移」重新变成隐形项），而 dev 反向边
//! 会让 `cargo test -p jpa-report` 同时出现两份 `jpa_report` 元数据，把本 crate 自己的
//! DTO 判成另一个类型（E0308）。集成测试目标里只有一份，故类型对得上。

// C10 / D-338：拆分前由 `use super::*` 继承的口径面，现在显式点名——渲染器公开面
// + 本域 DTO（同一份类型，见文件头的位置说明）。
use jpa_analysis_gc::efficiency;
use jpa_application::gc_service::{CollectorArmSummary, GcAnalyzeOptions, GcService};
use jpa_kernel::ExitCode;
use jpa_report::model::gc::*;
use jpa_report::*;

#[test]
fn empty_events_markdown_declares_no_data_and_carries_disclaimer() {
    let svc = GcService::default();
    let r = svc
        .analyze(&[], &GcAnalyzeOptions::default())
        .expect("空集是合法答复");
    let text = GcReport::new(&r).markdown();
    // DISCLAIMER 必须进 caveats 且渲染到 Markdown。
    assert!(text.contains(efficiency::CrossDomainCorrelation::DISCLAIMER));
    // 空集的 arm 段用斜体提示，不出现"表格空行"。
    assert!(text.contains("无 GC 事件"));
}

#[test]
fn json_envelope_uses_gc_report_kind() {
    let svc = GcService::default();
    let r = svc
        .analyze(&[], &GcAnalyzeOptions::default())
        .expect("空集是合法答复");
    let text = GcReport::new(&r).json();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["kind"], "jpa-gc-report");
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["conclusion"]["code"], 12);
    assert_eq!(value["conclusion"]["label"], "DATA_INCOMPLETE");
}

#[test]
fn none_metrics_render_as_na_not_zero() {
    let arm = CollectorArmSummary {
        family: "Serial".into(),
        event_count: 3,
        allocation_rate_bps: None,
        promotion_rate_bps: None,
        occupancy_avg: None,
        occupancy_max: None,
        occupancy_p95: None,
        cause_counts: Vec::new(),
        stw_total_ms: 0.0,
        stw_events: 0,
        gc_cycles: 0,
        avg_pause_ms: None,
        max_pause_ms: None,
        overhead: None,
        frequency_per_sec: None,
        reclaimed_total_bytes: 0,
        avg_reclaimed_bytes: None,
        avg_reclaim_ratio: None,
    };
    let r = GcAnalysisReport {
        input_events: 3,
        analyzed_events: 3,
        window_start_ms: None,
        window_end_ms: None,
        observed_start_ms: None,
        observed_end_ms: None,
        arms: vec![arm],
        caveats: Vec::new(),
        exit_code: ExitCode::PartialSuccess,
    };
    let text = GcReport::new(&r).markdown();
    assert!(text.contains(
        "| Serial | 3 | 0 | 0 | N/A | N/A | N/A | N/A | N/A | 0.000 | N/A | N/A | N/A | N/A | N/A | N/A |"
    ));
    // 跨度未知时写 N/A，不写 0（与“没数据 ≠ 数据为 0”同一条纪律）。
    assert!(text.contains("- observed_span_ms = N/A"));
}
