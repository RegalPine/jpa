//! 真值表（**冻结数据集**，`JPA-04-012 §11.5` / P8 入口 C5）。
//!
//! 冻结含义是硬约束而不是口号：
//!
//! 1. 原型臂（本 crate）与 Stage 9 的验收臂**必须吃同一份** `rows()`；
//!    任何一方回改真值，两臂差分就不再是回归证据而变成口径漂移。
//! 2. 每条真值带 `basis`（为什么必然如此）与 `source_line`（`FaultApp.java`
//!    的注入方法名），这是 R-76「无第二复核人」下唯一能让结论被代码复核的途径。
//! 3. `Split` 把场景分成标定片与评测片（R-77）：**阈值只在标定片上动过，
//!    评测片只跑一次**。若一个场景两片都出现，本模块直接判红而不是择一。

use crate::detector::Observation;
use crate::scenarios::{by_id, AnomalyKind, FaultClass, Scenario, ALL};
use serde::{Deserialize, Serialize};

/// 数据集分片（先定后测的执行面）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Split {
    /// 允许看结果并调阈值。
    Calibration,
    /// 只允许跑一次并如实记录。
    Evaluation,
}

impl Split {
    pub fn label(self) -> &'static str {
        match self {
            Split::Calibration => "CALIBRATION",
            Split::Evaluation => "EVALUATION",
        }
    }
}

/// 一行真值。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroundTruthRow {
    pub scenario_id: &'static str,
    pub fault: FaultClass,
    pub expected: Vec<AnomalyKind>,
    pub acceptable: Vec<FaultClass>,
    pub split: Split,
    pub basis: &'static str,
    pub source_line: &'static str,
}

/// 冻结时点（取建档当轮实测，不是「上一轮 +1」）。
pub const FROZEN_AT: &str = "2026-12-05T08:41Z";

/// 场景 → 分片。**划分规则先于结果确定**（R-77）：
///
/// - 标定片取「单一故障、方向明确、最容易调歪」的四例（S01/S02/S04/S11），
///   其中 **S11 负样本必须在标定片**——不然调阈值时就把它当免费分母了；
/// - 其余七例进评测片，只跑一次。
pub fn split_of(scenario_id: &str) -> Split {
    match scenario_id {
        "S01" | "S02" | "S04" | "S11" => Split::Calibration,
        _ => Split::Evaluation,
    }
}

/// 全表（十一行，顺序与 `scenarios::ALL` 同）。
pub fn rows() -> Vec<GroundTruthRow> {
    ALL.iter()
        .map(|s: &Scenario| GroundTruthRow {
            scenario_id: s.id,
            fault: s.fault,
            expected: s.expected.to_vec(),
            acceptable: s.acceptable.to_vec(),
            split: split_of(s.id),
            basis: s.basis,
            source_line: s.source_line,
        })
        .collect()
}

/// 真值表内容指纹：把行序与关键字段拼成稳定字符串后取 FNV-1a。
/// 采集件与结论都记这个值，任何一行被改动都会在两臂差分里显形。
pub fn checksum() -> String {
    let mut digest: u64 = 0xcbf2_9ce4_8422_2325;
    for row in rows() {
        let line = format!(
            "{}|{}|{}|{}|{}|{}",
            row.scenario_id,
            row.fault.label(),
            row.split.label(),
            row.expected
                .iter()
                .map(|k| k.label())
                .collect::<Vec<_>>()
                .join("+"),
            row.acceptable
                .iter()
                .map(|f| f.label())
                .collect::<Vec<_>>()
                .join("+"),
            row.source_line,
        );
        for byte in line.as_bytes() {
            digest ^= *byte as u64;
            digest = digest.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    format!("{digest:016x}")
}

/// 判定一行真值是否被观测支撑（TP 的定义，逐条写明而不是靠一个分数）。
pub fn expected_kinds_hit(row: &GroundTruthRow, found: &[AnomalyKind]) -> Vec<&'static str> {
    row.expected
        .iter()
        .filter(|kind| !found.contains(kind))
        .map(|kind| kind.label())
        .collect()
}

/// 根因是否命中可接受集（Top-K 用）。
pub fn fault_acceptable(row: &GroundTruthRow, ranked: &[FaultClass], k: usize) -> bool {
    ranked
        .iter()
        .take(k)
        .any(|fault| row.acceptable.contains(fault))
}

/// 该场景的观测覆盖率（证据面，进报告的分列而不是折进置信度）。
pub fn coverage_of(row: &GroundTruthRow, obs: &Observation) -> (usize, usize) {
    let scenario = ALL.iter().find(|s| s.id == row.scenario_id);
    match scenario {
        Some(s) => obs.coverage(s),
        None => (0, 0),
    }
}

/// 导出件的行形状。
///
/// 标签一律取 `label()` 字面而**不是** serde derive 生成的变体名：正式臂在
/// `crates/application` 里，而 `poc/` 是独立 workspace（`JPA-09-005 §4.1` 的
/// 「PoC 不引 jpa-*」是单向纪律，产品侧反向依赖 PoC crate 更不可接受），
/// 两臂只能靠**数据契约**而不是类型共享对齐。用变体名会把 Rust 标识符
/// 变成契约的一部分，重命名一个 variant 就静默改变评测口径。
#[derive(Serialize)]
struct RowDump {
    scenario_id: &'static str,
    fault: &'static str,
    expected: Vec<&'static str>,
    acceptable: Vec<&'static str>,
    split: &'static str,
    /// 本场景要求哪几件采集件（正式臂算 Evidence Completeness 的分母必须与
    /// 原型臂同源，否则两臂的覆盖率是两个口径）。
    artifacts: Vec<&'static str>,
    basis: &'static str,
    source_line: &'static str,
}

#[derive(Serialize)]
struct DatasetDump {
    frozen_at: &'static str,
    checksum: String,
    scenario_count: usize,
    rows: Vec<RowDump>,
}

/// 把冻结真值表导出成 JSON（正式臂 `poc17_engine_eval` 的唯一真值入参）。
///
/// **真值的唯一出处仍是本文件的 `rows()`**——导出件是派生物，每次现取现写，
/// 不作为第二份事实被人工编辑（C5「数据集冻结后不得回改」的可执行形态）。
/// `checksum` 一起写出去，正式臂必须校它，否则「导出后被人改过」无法发现。
pub fn dump_json() -> String {
    let dataset = DatasetDump {
        frozen_at: FROZEN_AT,
        checksum: checksum(),
        scenario_count: rows().len(),
        rows: rows()
            .iter()
            .map(|row| RowDump {
                scenario_id: row.scenario_id,
                fault: row.fault.label(),
                expected: row.expected.iter().map(|k| k.label()).collect(),
                acceptable: row.acceptable.iter().map(|f| f.label()).collect(),
                split: row.split.label(),
                // 按 id 反查而不是按下标取：`rows()` 哪天加了过滤，下标会静默
                // 错位到别的场景，覆盖率分母就悄悄换了口径。
                artifacts: by_id(row.scenario_id)
                    .expect("真值行必须指向存在的场景")
                    .artifacts
                    .iter()
                    .map(|a| a.label())
                    .collect(),
                basis: row.basis,
                source_line: row.source_line,
            })
            .collect(),
    };
    serde_json::to_string_pretty(&dataset).expect("真值表序列化不会失败")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scenarios::SCENARIO_COUNT;

    /// 采集件名的字面集（正式臂要靠这些字符串判断本场景应采哪几件）。
    const ARTIFACT_LABELS: &[&str] = &[
        crate::artifact::GC_LOG,
        crate::artifact::THREAD_DIR,
        crate::artifact::JFR_TEXT,
        crate::artifact::HISTOGRAM,
        crate::artifact::OTLP,
    ];

    #[test]
    fn the_truth_table_has_exactly_eleven_frozen_rows() {
        let rows = rows();
        assert_eq!(rows.len(), SCENARIO_COUNT);
        // 逐行回指场景定义，防止真值表与场景表两处各写一份而悄悄分叉。
        for row in rows.iter() {
            let scenario = by_id(row.scenario_id).expect("真值行指向了不存在的场景");
            assert_eq!(row.fault, scenario.fault);
            assert_eq!(row.expected, scenario.expected.to_vec());
            assert_eq!(row.acceptable, scenario.acceptable.to_vec());
            assert_eq!(row.source_line, scenario.source_line);
            assert_eq!(row.split, split_of(row.scenario_id));
        }
    }

    #[test]
    fn both_splits_are_non_empty_and_the_negative_control_is_calibratable() {
        let rows = rows();
        let calibration: Vec<&str> = rows
            .iter()
            .filter(|r| r.split == Split::Calibration)
            .map(|r| r.scenario_id)
            .collect();
        let evaluation: Vec<&str> = rows
            .iter()
            .filter(|r| r.split == Split::Evaluation)
            .map(|r| r.scenario_id)
            .collect();
        assert_eq!(calibration, vec!["S01", "S02", "S04", "S11"]);
        assert_eq!(evaluation.len(), 7);
        assert!(
            calibration.contains(&"S11"),
            "负样本必须在标定片，否则调阈值时它成了免费分母（R-77）"
        );
    }

    #[test]
    fn every_row_carries_a_recheckable_basis_and_source_line() {
        // R-76：无第二复核人 ⇒ 真值必须能被代码与文字双重复核，缺一列就不算登记。
        for row in rows().into_iter() {
            let row = row.clone();
            assert!(
                row.basis.chars().count() >= 20,
                "{} 的判定依据过短，无法复核",
                row.scenario_id
            );
            assert!(
                by_id(row.scenario_id)
                    .unwrap()
                    .source_line
                    .starts_with(|c: char| c.is_ascii_lowercase()),
                "{} 的注入方法名不像方法名",
                row.scenario_id
            );
        }
        // 恰好十一行、逐行都不空。
        assert_eq!(rows().len(), SCENARIO_COUNT);
    }

    #[test]
    fn checksum_is_stable_and_changes_when_a_single_field_changes() {
        let before = checksum();
        assert_eq!(before, checksum(), "同一数据集两次指纹必须相同");
        assert_eq!(before.len(), 16);
        // 反证面：改一个字段的指纹必须变（否则冻结只是嘴上冻结）。
        let mut rows = rows();
        let target = rows
            .iter_mut()
            .find(|r| r.scenario_id == "S11")
            .expect("负样本行必须存在");
        target.expected.push(AnomalyKind::GcOverhead);
        let mut digest: u64 = 0xcbf2_9ce4_8422_2325;
        for row in rows.iter() {
            let line = format!(
                "{}|{}|{}|{}|{}|{}",
                row.scenario_id,
                row.fault.label(),
                row.split.label(),
                row.expected
                    .iter()
                    .map(|k| k.label())
                    .collect::<Vec<_>>()
                    .join("+"),
                row.acceptable
                    .iter()
                    .map(|f| f.label())
                    .collect::<Vec<_>>()
                    .join("+"),
                row.source_line,
            );
            for byte in line.as_bytes() {
                digest ^= *byte as u64;
                digest = digest.wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        assert_ne!(
            before,
            format!("{digest:016x}"),
            "改动真值后指纹未变，冻结形同虚设"
        );
    }

    /// 导出件是跨 workspace 边界的**数据契约**（正式臂在 `crates/application`，
    /// 拿不到本 crate 的类型），因此契约本身要被钉住，而不是等下游臂去发现。
    #[test]
    fn the_dump_is_a_label_contract_not_a_serde_variant_dump() {
        let text = dump_json();
        let value: serde_json::Value = serde_json::from_str(&text).expect("导出必须是合法 JSON");
        assert_eq!(value["frozen_at"], FROZEN_AT);
        assert_eq!(
            value["checksum"],
            checksum(),
            "导出必须自带指纹，否则下游无法校篡改"
        );
        assert_eq!(value["scenario_count"], SCENARIO_COUNT);
        assert_eq!(
            value["rows"].as_array().expect("rows 必须是数组").len(),
            SCENARIO_COUNT
        );
        // 标签维度：必须是 `label()` 字面，不得泄漏 Rust 变体名。
        assert!(
            text.contains("CPU_UTILIZATION"),
            "expected 标签未用 label() 字面"
        );
        assert!(
            !text.contains("CpuUtilization"),
            "导出泄漏了 serde 变体名，契约会被重命名静默改变"
        );
        assert!(text.contains("\"CALIBRATION\""), "split 未用 label() 字面");
        assert!(!text.contains("\"Calibration\""), "split 泄了变体名");

        // 完备性：导出里出现的每个异常类标签都必须能回查到 `AnomalyKind::ALL`。
        // 正式臂的 crosswalk 表以此表为定义域，出现表外标签就必须编译期/运行期都拒绝。
        let known: Vec<&str> = AnomalyKind::ALL.iter().map(|k| k.label()).collect();
        for row in value["rows"].as_array().unwrap() {
            for expected in row["expected"].as_array().unwrap() {
                let label = expected.as_str().expect("expected 必须是字符串");
                assert!(known.contains(&label), "导出含未知异常类标签 {label}");
            }
            let fault = row["fault"].as_str().expect("fault 必须是字符串");
            assert!(
                fault.chars().all(|c| c.is_uppercase() || c == '_'),
                "fault 标签 {fault} 不是 label() 形态"
            );
            // 覆盖率分母同源：artifacts 必须逐字等于场景定义的 Artifact::label()。
            let artifacts = row["artifacts"].as_array().expect("artifacts 必须是数组");
            assert!(
                !artifacts.is_empty(),
                "{} 未声明应采件，正式臂的 Evidence Completeness 会退成 0/0",
                row["scenario_id"].as_str().unwrap_or("?")
            );
            let scenario = by_id(row["scenario_id"].as_str().unwrap()).unwrap();
            assert_eq!(
                artifacts.len(),
                scenario.artifacts.len(),
                "导出的应采件数与场景定义不符"
            );
            for name in artifacts {
                let name = name.as_str().expect("artifacts 必须是字符串");
                assert!(
                    ARTIFACT_LABELS.contains(&name),
                    "未知采集件名 {name}：正式臂按名匹配，出现表外名会静默记缺件"
                );
            }
        }
    }
}
