//! 三入口语义一致（JPA-09-004 §19.5，原型臂形态）。
//!
//! 同一冻结业务输入（`cases/case-*/input.json`）算出同一份平台结果
//! `PlatformFields`，再渲染成三种入口形态：
//!
//! 1. **cli_json** —— CLI JSON 出口（平铺 fields，`--format json`）；
//! 2. **skill_output** —— Skill 输出模型（`result_status` + payload，
//!    Stage 3 的 `contracts::tool.rs` ResultStatus 规范化的前身）；
//! 3. **desktop_view** —— Desktop 视图模型（面板 + 区块分组）。
//!
//! 对账规则（冻结在 `consistency-fields.json`）：三种形态投影出
//! fields 后**逐字段相等**，且与 `expected.json` 的**手工核算值**相等
//! （期望值由冻结集生成器手工核算，不是实现算出来的——防自证循环）。
//!
//! 浮点口径：`freq_per_min` 按 4 位十进制舍入冻结（2.666666…→2.6667），
//! 与根仓 `serde_json float_roundtrip`（D-283）同口径，差分不含表示误差。

use crate::Reject;
use serde::Deserialize;
use std::collections::BTreeMap;

/// `consistency-fields.json`：case → 冻结对账字段清单。
pub type FrozenFields = BTreeMap<String, Vec<String>>;

pub fn load_frozen_fields() -> Result<FrozenFields, String> {
    let path = crate::fixtures_dir().join("consistency-fields.json");
    let text =
        std::fs::read_to_string(&path).map_err(|e| format!("读 {} 失败: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("对账字段清单解析失败: {e}"))
}

// ---- case-gc 输入模型 ----

/// GC 事件（时间 ms、暂停 ms、堆前后 MB、原因）。
#[derive(Debug, Clone, Deserialize)]
pub struct GcEvent {
    /// 事件时间（ms）
    pub t_ms: f64,
    /// 暂停时长（ms）
    pub pause_ms: f64,
    /// 堆前（MB）
    pub heap_before_mb: f64,
    /// 堆后（MB）
    pub heap_after_mb: f64,
    /// 原因
    pub cause: String,
}

/// case-gc 冻结输入。
#[derive(Debug, Clone, Deserialize)]
pub struct GcInput {
    /// 用例名
    pub case: String,
    /// 数据来源标记
    pub source: String,
    /// 事件序列
    pub events: Vec<GcEvent>,
}

// ---- case-anomaly 输入模型 ----

/// 异常策略（原型臂只冻结 static_threshold）。
#[derive(Debug, Clone, Deserialize)]
pub struct AnomalyPolicy {
    /// 检测方法
    pub method: String,
    /// 阈值（ms）
    pub threshold_ms: f64,
    /// critical 比例阈值
    pub critical_ratio: f64,
}

/// 单个观测点。
#[derive(Debug, Clone, Deserialize)]
pub struct AnomalyPoint {
    /// 时间（ms）
    pub t_ms: f64,
    /// 观测值
    pub value: f64,
}

/// case-anomaly 冻结输入。
#[derive(Debug, Clone, Deserialize)]
pub struct AnomalyInput {
    /// 用例名
    pub case: String,
    /// 数据来源标记
    pub source: String,
    /// 指标名
    pub metric: String,
    /// 检测策略
    pub policy: AnomalyPolicy,
    /// 观测点序列
    pub points: Vec<AnomalyPoint>,
}

// ---- case-diagnosis 输入模型 ----

/// 根因候选。
#[derive(Debug, Clone, Deserialize)]
pub struct DiagCandidate {
    /// 候选 ID
    pub id: String,
    /// 支持证据
    pub supporting_evidence: Vec<String>,
    /// 反证
    pub contradicting: Vec<String>,
}

/// case-diagnosis 冻结输入。
#[derive(Debug, Clone, Deserialize)]
pub struct DiagInput {
    /// 用例名
    pub case: String,
    /// 数据来源标记
    pub source: String,
    /// 候选集
    pub candidates: Vec<DiagCandidate>,
}

// ---- 平台结果（三入口共享的同一份语义） ----

/// 平台结果字段（同一份语义，三种渲染）。
pub type PlatformFields = BTreeMap<String, serde_json::Value>;

/// 统计 GC 用例（手工核算口径：count/total/max/avg/reclaimed/window/freq）。
pub fn compute_gc(input: &GcInput) -> Result<PlatformFields, Reject> {
    if input.events.is_empty() {
        return Err(Reject {
            rule: "empty_event_sequence",
            subject: input.case.clone(),
        });
    }
    let count = input.events.len() as f64;
    let total = input.events.iter().map(|e| e.pause_ms).sum::<f64>();
    let max = input
        .events
        .iter()
        .map(|e| e.pause_ms)
        .fold(f64::NEG_INFINITY, f64::max);
    let reclaimed: f64 = input
        .events
        .iter()
        .map(|e| e.heap_before_mb - e.heap_after_mb)
        .sum();
    let first = input.events.first().unwrap().t_ms;
    let last = input.events.last().unwrap().t_ms;
    let window = (last - first) / 60_000.0;
    if window <= 0.0 {
        return Err(Reject {
            rule: "nonpositive_window",
            subject: input.case.clone(),
        });
    }
    let freq = round4(count / window);
    let mut f = PlatformFields::new();
    f.insert("count".into(), json_num(count));
    f.insert("total_pause_ms".into(), json_num(total));
    f.insert("max_pause_ms".into(), json_num(max));
    f.insert("avg_pause_ms".into(), json_num(total / count));
    f.insert("reclaimed_total_mb".into(), json_num(reclaimed));
    f.insert("window_minutes".into(), json_num(window));
    f.insert("freq_per_min".into(), json_num(freq));
    Ok(f)
}

/// 统计异常用例（> 阈值为异常；value/threshold ≥ critical_ratio 为 critical）。
pub fn compute_anomaly(input: &AnomalyInput) -> Result<PlatformFields, Reject> {
    let mut f = PlatformFields::new();
    f.insert(
        "metric".into(),
        serde_json::Value::String(input.metric.clone()),
    );
    let aboves: Vec<&AnomalyPoint> = input
        .points
        .iter()
        .filter(|p| p.value > input.policy.threshold_ms)
        .collect();
    f.insert("anomaly_count".into(), serde_json::json!(aboves.len()));
    f.insert(
        "first_anomaly_ms".into(),
        aboves
            .first()
            .map(|p| json_num(p.t_ms))
            .unwrap_or(serde_json::Value::Null),
    );
    let critical = aboves
        .iter()
        .filter(|p| p.value / input.policy.threshold_ms >= input.policy.critical_ratio)
        .count();
    f.insert("critical_count".into(), serde_json::json!(critical));
    Ok(f)
}

/// 候选状态（冻结规则）：0 支持且有反证 → REJECTED；0 支持无反证 →
/// UNDETERMINED；≥3 支持且无反证 → PROBABLE；否则 POSSIBLE。
pub fn candidate_status(c: &DiagCandidate) -> &'static str {
    let s = c.supporting_evidence.len();
    let k = c.contradicting.len();
    if s == 0 && k > 0 {
        "REJECTED"
    } else if s == 0 {
        "UNDETERMINED"
    } else if s >= 3 && k == 0 {
        "PROBABLE"
    } else {
        "POSSIBLE"
    }
}

/// 状态等级（top 排序用；REJECTED 不参与 top）。
fn status_rank(status: &str) -> u8 {
    match status {
        "PROBABLE" => 3,
        "POSSIBLE" => 2,
        "UNDETERMINED" => 1,
        _ => 0,
    }
}

/// 统计诊断用例（top = 非 REJECTED 中等级最高者，并列取字典序最小 id）。
pub fn compute_diagnosis(input: &DiagInput) -> Result<PlatformFields, Reject> {
    if input.candidates.is_empty() {
        return Err(Reject {
            rule: "empty_candidates",
            subject: input.case.clone(),
        });
    }
    let mut f = PlatformFields::new();
    let mut statuses: Vec<(&DiagCandidate, &'static str)> = input
        .candidates
        .iter()
        .map(|c| (c, candidate_status(c)))
        .collect();
    let top = statuses
        .iter()
        .filter(|(_, st)| *st != "REJECTED")
        .max_by(|a, b| {
            // max_by：比较器输出 Greater ⇒ 选 a。等级高者胜；并列取字典序最小 id
            //（a.id < b.id 时 b.0.id.cmp(&a.0.id) = Greater ⇒ 选 a）。
            status_rank(a.1)
                .cmp(&status_rank(b.1))
                .then_with(|| b.0.id.cmp(&a.0.id))
        });
    f.insert(
        "top_candidate".into(),
        serde_json::Value::String(top.map(|(c, _)| c.id.clone()).unwrap_or_default()),
    );
    f.insert(
        "top_status".into(),
        serde_json::Value::String(top.map(|(_, st)| st.to_string()).unwrap_or_default()),
    );
    let rejected = statuses.iter().filter(|(_, st)| *st == "REJECTED").count();
    let undetermined = statuses
        .iter()
        .filter(|(_, st)| *st == "UNDETERMINED")
        .count();
    f.insert("rejected_count".into(), serde_json::json!(rejected));
    f.insert("undetermined_count".into(), serde_json::json!(undetermined));
    let _ = &mut statuses; // statuses 仅用于统计与 top
    Ok(f)
}

/// 4 位十进制舍入（与冻结期望值同口径：2.666666…→2.6667）。
pub fn round4(v: f64) -> f64 {
    format!("{v:.4}").parse::<f64>().expect("f64 解析")
}

/// JSON 数字统一为 f64 Number（整数语义字段也走同一投影口径）。
fn json_num(v: f64) -> serde_json::Value {
    serde_json::json!(v)
}

// ---- 三入口渲染 ----

/// 入口一：CLI JSON（平铺 fields；`jpa gc analyze --format json` 出口形态）。
pub fn render_cli_json(case: &str, fields: &PlatformFields) -> serde_json::Value {
    serde_json::json!({ "case": case, "fields": fields })
}

/// 入口二：Skill 输出模型（ResultStatus 规范化 + payload；Stage 3 前身）。
pub fn render_skill_output(skill_id: &str, fields: &PlatformFields) -> serde_json::Value {
    serde_json::json!({
        "skill_id": skill_id,
        "result_status": "COMPLETED",
        "payload": fields,
    })
}

/// 入口三：Desktop 视图模型（面板 + 区块分组）。
pub fn render_desktop_view(panel: &str, title: &str, fields: &PlatformFields) -> serde_json::Value {
    serde_json::json!({
        "panel": panel,
        "sections": [ { "title": title, "fields": fields } ],
    })
}

/// 从任一入口形态投影出 fields（三种形态各自的取数路径）。
pub fn project_fields(form: &serde_json::Value, case: &str) -> Result<PlatformFields, Reject> {
    // cli_json: {case, fields}；skill_output: {payload}；desktop_view: {sections[0].fields}
    let value = if form.get("fields").is_some() {
        form.get("fields")
    } else if form.get("payload").is_some() {
        form.get("payload")
    } else if let Some(sections) = form.get("sections").and_then(|s| s.as_array()) {
        sections.first().and_then(|s| s.get("fields"))
    } else {
        None
    };
    let value = value.ok_or(Reject {
        rule: "fields_projection_failed",
        subject: case.to_string(),
    })?;
    serde_json::from_value(value.clone()).map_err(|e| Reject {
        rule: "fields_projection_failed",
        subject: format!("{case}: {e}"),
    })
}

/// 逐字段对账：投影 fields == 期望 fields。检查序：缺字段 → 值不等 →
/// 多余字段（len 不等被三者隐含，不单列）。
pub fn verify_against_expected(
    case: &str,
    fields: &PlatformFields,
    expected_fields: &PlatformFields,
) -> crate::Verdict {
    let need = |cond: bool, rule: &'static str, subject: String| {
        if cond {
            Ok(())
        } else {
            Err(Reject { rule, subject })
        }
    };
    for (k, expected) in expected_fields {
        let actual = fields.get(k).ok_or(Reject {
            rule: "field_missing",
            subject: format!("{case}:{k}"),
        })?;
        if !values_equal(actual, expected) {
            return Err(Reject {
                rule: "field_value_mismatch",
                subject: format!("{case}:{k}: {actual} != {expected}"),
            });
        }
    }
    for k in fields.keys() {
        need(
            expected_fields.contains_key(k),
            "undeclared_field",
            format!("{case}:{k}"),
        )?;
    }
    Ok(())
}

/// 值语义相等：两边都是 Number 时按 f64 数值比较（expected.json 的整数
/// `4` 与计算器产出的 `4.0` 是同一语义——对账口径是语义一致，不是字节一致）；
/// 其余类型严格相等。
pub fn values_equal(a: &serde_json::Value, b: &serde_json::Value) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => x == y,
        _ => a == b,
    }
}

/// 读取冻结期望值。
pub fn load_expected(case: &str) -> Result<PlatformFields, String> {
    let path = crate::fixtures_dir()
        .join("cases")
        .join(case)
        .join("expected.json");
    let text =
        std::fs::read_to_string(&path).map_err(|e| format!("读 {} 失败: {e}", path.display()))?;
    #[derive(Deserialize)]
    struct Expected {
        #[allow(dead_code)]
        case: String,
        fields: PlatformFields,
    }
    let e: Expected = serde_json::from_str(&text).map_err(|e| format!("期望值解析失败: {e}"))?;
    Ok(e.fields)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assert_json_eq;

    fn read_case_input(case: &str) -> serde_json::Value {
        let path = crate::fixtures_dir()
            .join("cases")
            .join(case)
            .join("input.json");
        let text = std::fs::read_to_string(&path).expect("input.json 可读");
        serde_json::from_str(&text).expect("input.json 可解析")
    }

    fn expected(case: &str) -> PlatformFields {
        load_expected(case).expect("期望值可读")
    }

    #[test]
    fn case_gc_matches_hand_computed_expected() {
        let input: GcInput = serde_json::from_value(read_case_input("case-gc")).expect("解析");
        let f = compute_gc(&input).expect("计算成功");
        verify_against_expected("case-gc", &f, &expected("case-gc")).expect("逐字段相等");
    }

    #[test]
    fn case_anomaly_matches_hand_computed_expected() {
        let input: AnomalyInput =
            serde_json::from_value(read_case_input("case-anomaly")).expect("解析");
        let f = compute_anomaly(&input).expect("计算成功");
        verify_against_expected("case-anomaly", &f, &expected("case-anomaly")).expect("逐字段相等");
    }

    #[test]
    fn case_diagnosis_matches_hand_computed_expected() {
        let input: DiagInput =
            serde_json::from_value(read_case_input("case-diagnosis")).expect("解析");
        let f = compute_diagnosis(&input).expect("计算成功");
        verify_against_expected("case-diagnosis", &f, &expected("case-diagnosis"))
            .expect("逐字段相等");
    }

    #[test]
    fn three_entry_forms_project_identical_fields() {
        let fields = expected("case-gc"); // 三入口共享同一份平台语义
        let cli = render_cli_json("case-gc", &fields);
        let skill = render_skill_output("jpa.gc-analysis", &fields);
        let desktop = render_desktop_view("Reports", "GC Analysis", &fields);
        for (name, form) in [
            ("cli_json", &cli),
            ("skill_output", &skill),
            ("desktop_view", &desktop),
        ] {
            let projected = project_fields(form, "case-gc").expect("投影成功");
            verify_against_expected(name, &projected, &fields).expect("三入口逐字段一致");
        }
    }

    #[test]
    fn frozen_fields_lists_cover_exactly_expected_keys() {
        let lists = load_frozen_fields().expect("对账清单可读");
        for (case, keys) in &lists {
            let exp = expected(case);
            let mut exp_keys: Vec<&String> = exp.keys().collect();
            exp_keys.sort();
            let mut frozen: Vec<&String> = keys.iter().collect();
            frozen.sort();
            assert_eq!(
                exp_keys, frozen,
                "{case} 的冻结清单与期望键集合必须精确一致"
            );
        }
        assert_eq!(lists.len(), 3, "三个冻结用例");
    }

    #[test]
    fn tampered_expected_breaks_consistency() {
        let input: GcInput = serde_json::from_value(read_case_input("case-gc")).expect("解析");
        let f = compute_gc(&input).expect("计算成功");
        let mut bad = expected("case-gc");
        bad.insert("count".into(), serde_json::json!(5.0));
        let r = verify_against_expected("case-gc", &f, &bad).unwrap_err();
        assert_eq!(r.rule, "field_value_mismatch");
    }

    #[test]
    fn extra_field_is_rejected() {
        let mut f = expected("case-gc");
        f.insert("extra".into(), serde_json::json!(1.0));
        let exp = expected("case-gc");
        let r = verify_against_expected("case-gc", &f, &exp).unwrap_err();
        assert_eq!(r.rule, "undeclared_field");
    }

    #[test]
    fn round4_matches_frozen_freq() {
        assert_eq!(
            round4(4.0 / 1.5),
            2.6667,
            "手工核算：4/1.5 → 4 位舍入 2.6667"
        );
    }

    #[test]
    fn candidate_status_rules_are_frozen() {
        let c = |s: usize, k: usize| DiagCandidate {
            id: "x".into(),
            supporting_evidence: (0..s).map(|i| format!("e{i}")).collect(),
            contradicting: (0..k).map(|i| format!("c{i}")).collect(),
        };
        assert_eq!(candidate_status(&c(0, 1)), "REJECTED");
        assert_eq!(candidate_status(&c(0, 0)), "UNDETERMINED");
        assert_eq!(candidate_status(&c(3, 0)), "PROBABLE");
        assert_eq!(candidate_status(&c(2, 0)), "POSSIBLE");
        assert_eq!(
            candidate_status(&c(3, 1)),
            "POSSIBLE",
            "有反证不得 PROBABLE"
        );
    }

    #[test]
    fn top_tie_breaks_by_lexicographic_min_id() {
        let input = DiagInput {
            case: "tie".into(),
            source: "test".into(),
            candidates: vec![
                DiagCandidate {
                    id: "h-b".into(),
                    supporting_evidence: vec!["e1".into(), "e2".into(), "e3".into()],
                    contradicting: vec![],
                },
                DiagCandidate {
                    id: "h-a".into(),
                    supporting_evidence: vec!["e1".into(), "e2".into(), "e3".into()],
                    contradicting: vec![],
                },
            ],
        };
        let f = compute_diagnosis(&input).expect("计算成功");
        assert_json_eq(&f["top_candidate"], &serde_json::json!("h-a")).expect("并列取字典序最小");
    }

    #[test]
    fn empty_events_rejected() {
        let input = GcInput {
            case: "e".into(),
            source: "test".into(),
            events: vec![],
        };
        assert_eq!(compute_gc(&input).unwrap_err().rule, "empty_event_sequence");
    }
}
