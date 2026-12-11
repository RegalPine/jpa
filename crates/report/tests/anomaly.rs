//! anomaly 域渲染器用例（C10 / D-338 自 `src/anomaly.rs` 随码搬来）
//!
//! C10 / **D-338** 的位置说明：用例名与断言与拆分前逐字一致（「测试随码走」按 crate
//! 计，不按文件计），但从 `src/anomaly.rs` 的 `#[cfg(test)]` 搬到了本文件——因为
//! `jpa-application → jpa-report` 是正向边，`anomaly.rs` 的用例又要用真 service 现算输入
//! （PD-107：手搓 DTO 会让「取数层与渲染层口径漂移」重新变成隐形项），而 dev 反向边
//! 会让 `cargo test -p jpa-report` 同时出现两份 `jpa_report` 元数据，把本 crate 自己的
//! DTO 判成另一个类型（E0308）。集成测试目标里只有一份，故类型对得上。

// C10 / D-338：拆分前由 `use super::*` 继承的口径面，现在显式点名——渲染器公开面
// + 本域 DTO（同一份类型，见文件头的位置说明）。
use jpa_application::diagnosis_service::ThresholdPolicy;
use jpa_application::monitor_service::MonitorService;
use jpa_kernel::ExitCode;
use jpa_report::model::diagnosis::*;
use jpa_report::*;
use serde_json::Value;

fn detect_body() -> DetectReport {
    DetectReport {
        disclaimers: MonitorService::disclaimers(),
        run_id: "run-1".to_string(),
        dataset_id: "ds-1".to_string(),
        comparability: "MAPPED",
        blocked: false,
        detections: 2,
        not_evaluated: vec![(
            "MEMORY".to_string(),
            "NOT_MEASURED：未绑定堆利用率".to_string(),
        )],
        unwired_slots: vec!["gc_time_ratio", "heap_valley_slope"],
        sample_count: 120,
        rows_written: 5,
        reads_as_clean: false,
        confidence_limit: "2 个信号位未绑定指标".to_string(),
        partial: true,
        exit_code: ExitCode::PartialSuccess,
    }
}

#[test]
fn json_and_markdown_share_the_same_report_body() {
    let report = detect_body();
    let rendered = AnomalyReport::for_detect(&report);
    let json: Value = serde_json::from_str(&rendered.json()).expect("JSON 必须可解析");
    assert_eq!(json["kind"], "jpa-anomaly-report");
    assert_eq!(json["command"], "detect");
    assert_eq!(
        json["conclusion"]["code"],
        ExitCode::PartialSuccess.as_i32()
    );
    assert_eq!(json["conclusion"]["partial"], true);
    // 信封里的 report 体必须与服务报告逐字段一致（不是排版本另算一份）。
    let body = serde_json::to_value(&report).expect("可序列化");
    assert_eq!(json["report"], body);
}

#[test]
fn degradation_is_visible_and_escapes_table_cells() {
    let report = detect_body();
    let markdown = AnomalyReport::for_detect(&report).markdown();
    // 降级可见：未评估域与未接线槽都必须成节。
    assert!(markdown.contains("## 未评估的域"));
    assert!(markdown.contains("NOT_MEASURED"));
    assert!(markdown.contains("`gc_time_ratio`"));
    // 免责段前置于任何计数。
    let disclaimer = markdown.find("## 免责声明").expect("有免责段");
    let counts = markdown.find("检出异常").expect("有计数段");
    assert!(disclaimer < counts);
    // 单元里的竖线不得破坏表格。
    let mut poisoned = detect_body();
    poisoned.not_evaluated = vec![("CPU".to_string(), "a|b\nc".to_string())];
    let text = AnomalyReport::for_detect(&poisoned).markdown();
    assert!(text.contains("a\\|b c"), "{text}");
    assert!(!text.contains("a|b\nc"));
}

#[test]
fn empty_baseline_board_says_no_baseline_not_all_clean() {
    let board = BaselineBoard {
        disclaimers: MonitorService::disclaimers(),
        target_id: "app-1".to_string(),
        rows: Vec::new(),
        provenance: ThresholdPolicy::provenance().into_iter().collect(),
        partial: true,
        exit_code: ExitCode::PartialSuccess,
        confidence_limit: "没有任何基线行".to_string(),
    };
    let markdown = AnomalyReport::for_baselines(&board).markdown();
    assert!(markdown.contains("没有任何基线行"));
    // 出处节必须在（九个阈值逐项），且不得因为零基线被省略。
    assert!(markdown.contains("## 静态阈值出处"));
    assert!(markdown.match_indices("| ").count() >= 9);
    assert!(markdown.contains("不在评测集上调参"));
}

#[test]
fn a_missing_run_row_downgrades_the_explanation_to_partial_success() {
    // 本层唯一的成文口径：缺运行行 = 不可重算 = 部分结果（exit 3）。
    let explanation = AnomalyExplanation {
        anomaly: todo_anomaly(),
        evidence: Vec::new(),
        run: None,
    };
    let rendered = AnomalyReport::for_explanation(&explanation);
    let json: Value = serde_json::from_str(&rendered.json()).expect("JSON 可解析");
    assert_eq!(json["command"], "explain");
    assert_eq!(
        json["conclusion"]["code"],
        ExitCode::PartialSuccess.as_i32()
    );
    assert_eq!(json["conclusion"]["partial"], true);
    assert!(rendered.markdown().contains("当场不成立"));
}

/// 只用于排版用例的最小异常构造：字段值本身不是被验对象。
fn todo_anomaly() -> jpa_domain::anomaly::PerformanceAnomaly {
    use jpa_domain::anomaly::{
        AnomalyLifecycle, AnomalyType, CoverageRatio, DetectionQuality, ExpectedRange,
        ExpectedSource, PerformanceAnomaly,
    };
    use jpa_domain::relation::{EntityRef, EntityType};
    use jpa_domain::temporal::{BoundaryType, ComparableState, ObservationWindow};
    use jpa_kernel::{QualityState, Severity, Timestamp};
    PerformanceAnomaly {
        id: "an-1".to_string(),
        anomaly_type: AnomalyType::Resource,
        target: EntityRef::new(EntityType::JvmInstance, "jvm-1").expect("身份非空"),
        metrics: Vec::new(),
        window: ObservationWindow::new(
            Timestamp::from_unix_millis(0),
            Timestamp::from_unix_millis(60_000),
            BoundaryType::ClosedClosed,
        ),
        comparability: ComparableState::Direct,
        observed: 0.92,
        expected: ExpectedRange {
            low: jpa_domain::quality::Presence::Measured(0.1),
            high: jpa_domain::quality::Presence::Measured(0.7),
            source: ExpectedSource::StaticRule,
        },
        deviation_permille: 2_200,
        severity: Severity::High,
        confidence: jpa_kernel::Confidence::new(0.8).expect("0.8 在定义域内"),
        evidence: Vec::new(),
        lifecycle: AnomalyLifecycle::just_detected(60_000),
        detector_version: "detector/v1".to_string(),
        quality: DetectionQuality {
            input_coverage: CoverageRatio { got: 9, want: 11 },
            sample_count: 120,
            missing_permille: 182,
            baseline_quality: QualityState::Inferred,
            time_alignment: QualityState::Observed,
            model_confidence: jpa_kernel::Confidence::new(0.0).expect("0.0 在定义域内"),
            limitation: "排版用例占位".to_string(),
        },
    }
}
