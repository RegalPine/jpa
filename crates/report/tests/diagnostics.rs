//! diagnostics 域渲染器用例（C10 / D-338 自 `src/diagnostics.rs` 随码搬来）
//!
//! C10 / **D-338** 的位置说明：用例名与断言与拆分前逐字一致（「测试随码走」按 crate
//! 计，不按文件计），但从 `src/diagnostics.rs` 的 `#[cfg(test)]` 搬到了本文件——因为
//! `jpa-application → jpa-report` 是正向边，`diagnostics.rs` 的用例又要用真 service 现算输入
//! （PD-107：手搓 DTO 会让「取数层与渲染层口径漂移」重新变成隐形项），而 dev 反向边
//! 会让 `cargo test -p jpa-report` 同时出现两份 `jpa_report` 元数据，把本 crate 自己的
//! DTO 判成另一个类型（E0308）。集成测试目标里只有一份，故类型对得上。

// C10 / D-338：拆分前由 `use super::*` 继承的口径面，现在显式点名——渲染器公开面
// + 本域 DTO（同一份类型，见文件头的位置说明）。
use jpa_application::diagnostic_service::{
    DiagnoseOptions, DiagnosticOperation, DiagnosticService,
};
use jpa_audit::{MemoryAuditSink, SecuredAuditLog};
use jpa_report::model::diagnostic::*;
use jpa_report::*;
use jpa_security::{DenyAllAuthorization, MemoryApprovalStore};
use serde_json::Value;
use std::sync::Arc;

fn service() -> DiagnosticService {
    DiagnosticService::with_authorization(
        Arc::new(DenyAllAuthorization),
        Arc::new(MemoryApprovalStore::default()),
        Arc::new(SecuredAuditLog::new(Arc::new(MemoryAuditSink::new()))),
        "tester",
    )
}

fn refused() -> DiagnoseReport {
    service()
        .diagnose(
            DiagnosticOperation::HeapDump,
            4321,
            &DiagnoseOptions::default(),
        )
        .expect("拒绝是 Ok 报告")
}

#[test]
fn json_envelope_uses_diagnostic_report_kind_and_command() {
    let text = DiagnosticReport::new(&refused()).json();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["kind"], "jpa-diagnostic-report");
    assert_eq!(value["schema_version"], 1);
    assert_eq!(value["command"], "heap-dump");
    // `report.exit_code` 序列化为标签字符串，`conclusion.code` 是其 i32 数值投影。
    assert!(value["report"]["exit_code"].is_string());
    assert_ne!(
        value["conclusion"]["code"].as_i64().unwrap_or(0),
        0,
        "未授权必须非零退出码",
    );
    assert_eq!(value["conclusion"]["partial"], true);
}

#[test]
fn markdown_puts_disclaimers_before_the_gate_section() {
    let text = DiagnosticReport::new(&refused()).markdown();
    let head = text.find("## 免责声明").expect("Markdown 必须有免责声明段");
    let gate = text.find("## 安全闸门").expect("Markdown 必须有安全闸门段");
    assert!(head < gate, "免责段必须前置于闸门计数");
    for line in ["单次快照只给瞬时值", "未实测的 JDK 臂", "开销画像仅对本机"]
    {
        assert!(
            text.contains(line),
            "三条免责段应全部出现，缺「{line}」：\n{text}"
        );
    }
}

#[test]
fn a_refused_report_prints_a_nonempty_audit_ref() {
    // 计划硬要求：未授权也要打印审计引用 ID——既进 JSON 也进 Markdown。
    let report = refused();
    assert!(report.audit_ref.is_some(), "未授权报告必须带审计引用 ID");
    let markdown = DiagnosticReport::new(&report).markdown();
    let json = DiagnosticReport::new(&report).json();
    let value: Value = serde_json::from_str(&json).unwrap();
    assert!(value["report"]["audit_ref"].is_string());
    let ref_id = report.audit_ref.clone().unwrap();
    assert!(markdown.contains(&ref_id), "Markdown 应打印审计引用 ID");
}
