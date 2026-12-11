//! diagnosis 域渲染器用例（C10 / D-338 自 `src/diagnosis.rs` 随码搬来）
//!
//! C10 / **D-338** 的位置说明：用例名与断言与拆分前逐字一致（「测试随码走」按 crate
//! 计，不按文件计），但从 `src/diagnosis.rs` 的 `#[cfg(test)]` 搬到了本文件——因为
//! `jpa-application → jpa-report` 是正向边，`diagnosis.rs` 的用例又要用真 service 现算输入
//! （PD-107：手搓 DTO 会让「取数层与渲染层口径漂移」重新变成隐形项），而 dev 反向边
//! 会让 `cargo test -p jpa-report` 同时出现两份 `jpa_report` 元数据，把本 crate 自己的
//! DTO 判成另一个类型（E0308）。集成测试目标里只有一份，故类型对得上。

// C10 / D-338：拆分前由 `use super::*` 继承的口径面，现在显式点名——渲染器公开面
// + 本域 DTO（同一份类型，见文件头的位置说明）。
use jpa_application::diagnosis_service::{EvidenceLoad, GateState, HypothesisLine, PlanLine};
use jpa_application::monitor_service::MonitorService;
use jpa_kernel::ExitCode;
use jpa_report::model::diagnosis::*;
use jpa_report::*;
use serde_json::Value;

fn report() -> AnalysisReport {
    AnalysisReport {
        disclaimers: MonitorService::disclaimers(),
        session_id: "session:s-1".to_string(),
        context_completeness: "PARTIAL".to_string(),
        context_stated_fields: 4,
        hypotheses: 2,
        ranking: vec![
            HypothesisLine {
                id: "H-1".to_string(),
                family: "GC".to_string(),
                statement: "堆容量不足导致 GC 频率上升".to_string(),
                rank: 1,
                score: 0.72,
                confidence: 0.6,
                supporting: 3,
                contradicting: 0,
                missing: vec!["heap dump".to_string()],
                verification_cost: 2,
            },
            HypothesisLine {
                id: "H-2".to_string(),
                family: "CPU".to_string(),
                statement: "热点方法 a|b 占 40%".to_string(),
                rank: 2,
                score: 0.31,
                confidence: 0.4,
                supporting: 1,
                contradicting: 1,
                missing: Vec::new(),
                verification_cost: 1,
            },
        ],
        primary_cause: Some("H-1".to_string()),
        contributing: vec!["H-2".to_string()],
        status: "STRONGLY_SUPPORTED".to_string(),
        conclusion_confidence: 0.72,
        inconclusive_reason: None,
        limitations: vec!["真值来自单专家（R-76）".to_string()],
        gaps: vec!["缺 heap dump".to_string()],
        plans: vec![PlanLine {
            id: "plan-1".to_string(),
            hypothesis_id: "H-1".to_string(),
            method: "HEAP_ANALYSIS",
            requires_special_authorization: true,
            mutates_target: false,
            authorization: "DENIED",
            admitted: false,
            refusals: vec!["authorization", "impact"],
            audit_ref: Some("audit-9".to_string()),
            exit_code: ExitCode::PolicyDenied,
            gate_note: None,
        }],
        evidence: EvidenceLoad {
            relations: 7,
            resolved: 4,
            unavailable: 1,
            incoherent: 0,
            contextual: 2,
            attached: 3,
            uncommitted: 1,
            duplicate: 0,
            anomalies: 2,
            target_identity_matches: true,
            identity_note: "2 条异常的目标均等于诊断目标".to_string(),
        },
        gate: GateState {
            temporal_is_compatible: false,
            target_identity_matches: true,
            competitors_are_assessed: true,
            unmet: vec!["时间关系兼容需要已记录的时钟源"],
        },
        rows_written: 4,
        actionable: true,
        confidence_limit: "结论只在同指纹前提下成立".to_string(),
        partial: true,
        exit_code: ExitCode::PartialSuccess,
    }
}

#[test]
fn json_carries_the_service_report_verbatim() {
    let body = report();
    let rendered = RootCauseReport::new(&body);
    let json: Value = serde_json::from_str(&rendered.json()).expect("JSON 可解析");
    assert_eq!(json["kind"], "jpa-root-cause-report");
    assert_eq!(json["command"], "analyze");
    assert_eq!(
        json["conclusion"]["code"],
        ExitCode::PartialSuccess.as_i32()
    );
    assert_eq!(
        json["report"],
        serde_json::to_value(&body).expect("可序列化")
    );
}

#[test]
fn the_two_mandatory_disclaimers_are_printed_with_their_tables() {
    let markdown = RootCauseReport::new(&report()).markdown();
    // 排序表在场 → 「分数只用于排序」必须紧跟其后。
    assert!(markdown.contains("## 假设排序"));
    let table = markdown.find("验证成本").expect("有排序表头");
    let ordinal = markdown.find("只用于排序").expect("有序数声明");
    assert!(table < ordinal);
    // 计划表在场 → 「未被执行」必须成文。
    assert!(markdown.contains("## 验证计划"));
    assert!(markdown.contains("待授权的验证计划对象"));
    // 六态词表逐项出现（**C1**）。
    assert!(markdown.contains("STRONGLY_SUPPORTED"));
}

#[test]
fn table_cells_are_escaped_and_refusals_stay_greppable() {
    let markdown = RootCauseReport::new(&report()).markdown();
    // 假设陈述里的竖线不得破坏表格（H-2 的 `a|b`）。
    assert!(markdown.contains("a\\|b"));
    assert!(!markdown.contains("热点方法 a|b"));
    // 判红要素单独成行，便于 grep 出「哪一项拦下了计划」。
    assert!(markdown.contains("判红要素：`authorization` / `impact`"));
    assert!(markdown.contains("`plan-1` 判红要素"));
}

#[test]
fn an_empty_ranking_is_not_reported_as_all_causes_excluded() {
    let mut body = report();
    body.ranking.clear();
    body.plans.clear();
    let markdown = RootCauseReport::new(&body).markdown();
    assert!(markdown.contains("没有产出任何假设"));
    assert!(markdown.contains("而不是「已排除全部候选原因」"));
    assert!(markdown.contains("没有可交付的验证计划"));
}

#[test]
fn rendering_is_deterministic_without_a_generated_timestamp() {
    let body = report();
    let left = RootCauseReport::new(&body).markdown();
    let right = RootCauseReport::new(&body).markdown();
    assert_eq!(left, right);
    // 注入时刻后必须不同（否则说明该字段被排版忽略）。
    let stamped = RootCauseReport::new(&body).generated_at(Some(1_700_000_000_000));
    assert_ne!(stamped.json(), RootCauseReport::new(&body).json());
}

/// 证据台账与闸门必须同页，而且「非极性边不抬档」这行不得缺席（**D-276**）。
#[test]
fn the_evidence_ledger_and_gate_are_printed_next_to_each_other() {
    let markdown = RootCauseReport::new(&report()).markdown();
    let ledger = markdown
        .find("## 证据装载与结论闸门")
        .expect("证据节必须存在");
    let ranking = markdown.find("## 假设排序").expect("排序节必须存在");
    assert!(ledger < ranking, "证据装载排在排序之前：先看到支持从哪来");
    for key in [
        "`relations`",
        "`resolved`",
        "`unavailable`",
        "`incoherent`",
        "`contextual`",
        "`attached`",
        "`uncommitted`",
        "`duplicate`",
        "`anomalies`",
    ] {
        assert!(markdown.contains(key), "台账缺计数项 {key}");
    }
    assert!(
        markdown.contains("is_polar()"),
        "必须写清只有极性边能抬档（否则 contextual 会被读成支持数）"
    );
    assert!(markdown.contains("**未过**"), "未过的判据必须显眼");
    assert!(markdown.contains("时间关系兼容需要已记录的时钟源"));
}
