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
        // 申报路径（`--symptom`）不产出该段，旧产物的字节逐字不变。
        symptom_sniffing: None,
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

/// **M2**：嗅探段必须在「假设排序」之前，且申报路径不产出该键。
///
/// 排在前面不是排版偏好：整份报告的每条假设都建立在这个症状上，读者第一眼
/// 就该看见「症状是工具推断的」。把它放到文末等于没放。
#[test]
fn a_sniffed_symptom_is_announced_before_the_hypotheses() {
    let mut body = report();
    body.symptom_sniffing = Some(SymptomSniffing {
        source: "SNIFFED",
        selected: "MEMORY_RETENTION".to_string(),
        inputs: vec![
            SniffInputLine {
                path: "mem.json".to_string(),
                domain: "MEMORY",
                ok: true,
                used: true,
                detail: "已纳入：直方图 20 档 / 候选 4 条".to_string(),
            },
            SniffInputLine {
                path: "gc.json".to_string(),
                domain: "UNKNOWN",
                ok: false,
                used: false,
                detail: "这不是可嗅探的报告（kind = jpa-gc-report）".to_string(),
            },
        ],
        candidates: vec![SniffCandidateLine {
            symptom: "MEMORY_RETENTION".to_string(),
            rules: vec!["SN-01", "SN-02"],
            metric: "TOP_CLASS_SHARE",
            observed: 0.4,
            threshold: 0.2,
            confidence: "INFERRED",
            basis: vec![
                "SN-01 TOP_CLASS_SHARE=0.4000 ≥ 阈值 0.2000；口径：…；读数对象：com.synth.Session"
                    .to_string(),
            ],
            sources: vec!["mem.json".to_string()],
        }],
        not_sniffable: vec![(
            "THROUGHPUT_DEGRADATION",
            "吞吐是速率量，需要跨窗口的请求计数",
        )],
        cap_note: "症状来源 = SNIFFED ⇒ 结论态上限压到 POSSIBLE（上限来源：SYMPTOM_INFERRED）"
            .to_string(),
    });
    let rendered = RootCauseReport::new(&body);
    let markdown = rendered.markdown();
    let section = markdown.find("## 症状来源").expect("嗅探段必须进人读报告");
    let ranking = markdown.find("## 假设排序").expect("排序节必须存在");
    assert!(
        section < ranking,
        "症状来源必须排在假设排序之前，否则整份报告读起来像是用户申报的症状"
    );
    for key in [
        "非用户申报",
        "SNIFFED",
        "SN-01",
        "TOP_CLASS_SHARE",
        "INFERRED",
        "SYMPTOM_INFERRED",
        "com.synth.Session",
        "THROUGHPUT_DEGRADATION",
        "jpa-gc-report",
    ] {
        assert!(markdown.contains(key), "嗅探段缺 {key}");
    }
    // 未参与的输入也要能看出它未参与（否则三份产物只算一条看起来像都算过）。
    assert!(markdown.contains("| **否** | 这不是可嗅探的报告"));
    // JSON 侧同一批字段在位，不只存在于人读排版。
    let json: Value = serde_json::from_str(&rendered.json()).expect("JSON 可解析");
    let sniffing = &json["report"]["symptom_sniffing"];
    assert_eq!(sniffing["source"], "SNIFFED");
    assert_eq!(
        sniffing["candidates"][0]["rules"].as_array().map(Vec::len),
        Some(2)
    );
    assert_eq!(sniffing["inputs"][1]["used"], false);
}

/// **M2** 兼容红线：申报路径的产物里不得出现 `symptom_sniffing` 键。
#[test]
fn a_declared_symptom_report_does_not_grow_the_sniffing_key() {
    let json: Value =
        serde_json::from_str(&RootCauseReport::new(&report()).json()).expect("JSON 可解析");
    assert!(
        json["report"].get("symptom_sniffing").is_none(),
        "新字段一律 skip_serializing_if：旧版消耗方看不到未赋值的键"
    );
}
