//! 判定表与报告渲染（`JPA-09-004 §20` 的五节里 POC-17 需要的部分）。
//!
//! 规范节号（实测取自 `docs/JPA-09-004《技术验证与 PoC 计划》.md` 第 1118 行起）：
//!
//! - §20.1 验证目标；**§20.2 故障场景**（十一场景字面清单）；
//! - **§20.3 诊断流程**（十步管线）；**§20.4 评价指标**（九项）；
//! - **§20.5 通过条件**（六条）。
//!
//! 节号写错会让「与规范逐节对账」这件事失效，所以每张表的抬头都带真实节号，
//! 并由 `tests/normative_shape.rs` 断言三张表齐备（首轮实测把 §20.1/§20.2/§20.3
//! 误当成场景/指标/通过条件，即本条注释的由来）。
//!
//! 免责段**先于任何指标数字**（`JPA-09-005 §4.9` + R-82 的落点）：读者从第一屏
//! 就得知道这些数字只在「11 场景 / 本机 Temurin 21 arm64 主臂 / 原型臂」上成立。

use crate::detector::{Comparability, Observation};
use crate::groundtruth::Split;
use crate::metrics::{Gate, Ratio, Verdict};
use crate::prototype::ConclusionStatus;
use crate::scenarios::{AnomalyKind, FaultClass};

/// 一个场景在判定表里的一行。
#[derive(Debug, Clone)]
pub struct ScenarioOutcome {
    pub scenario_id: &'static str,
    pub name: &'static str,
    pub fault: FaultClass,
    pub acceptable: Vec<FaultClass>,
    pub split: Split,
    /// 观测来源：`fixtures` / `absent` / `not-collected` / `synthetic`。
    pub source: &'static str,
    pub ran: bool,
    pub comparability: Comparability,
    pub found: Vec<AnomalyKind>,
    pub ranked: Vec<FaultClass>,
    pub strengths: Vec<f64>,
    pub evidence: Vec<String>,
    pub missed: Vec<&'static str>,
    pub extra: Vec<String>,
    pub coverage: (usize, usize),
    pub confidence: u32,
    /// 结论态。
    ///
    /// `None` = 由本臂自行推导（`ConclusionStatus::of`，原型臂走这条）；
    /// `Some` = **产品报出来的那一档**（正式臂走这条）。两者不得混用：
    /// 拿推导档去充产品的结论态就是把「我们算不出来」洗成「引擎给了 UNKNOWN」
    /// （`JPA-04-012 §16.4` 要求不确定原因逐字可见）。
    pub declared_status: Option<ConclusionStatus>,
    pub top1_hit: bool,
    pub top3_hit: bool,
    pub top5_hit: bool,
    pub observation: Observation,
}

impl ScenarioOutcome {
    /// 结论态取用入口：正式臂用产品报的那一档，原型臂回落到覆盖率推导档。
    ///
    /// 所有展示与判定的地方都必须走这个入口而不是直接调 `ConclusionStatus::of`，
    /// 否则正式臂的产品结论态会在某一列里被悄悄换成推导档。
    pub fn conclusion(&self) -> ConclusionStatus {
        self.declared_status
            .unwrap_or_else(|| ConclusionStatus::of(self))
    }

    pub fn status(&self) -> &'static str {
        if !self.ran {
            return "NOT_RUN";
        }
        if !self.missed.is_empty() && !self.extra.is_empty() {
            return "PARTIAL";
        }
        if !self.missed.is_empty() {
            return "MISSED";
        }
        if !self.extra.is_empty() {
            return "FALSE_POSITIVE";
        }
        if self.fault.is_negative_control() && self.found.is_empty() {
            return "CLEAN";
        }
        "HIT"
    }
}

fn kinds(list: &[AnomalyKind]) -> String {
    if list.is_empty() {
        "—".to_string()
    } else {
        list.iter().map(|k| k.label()).collect::<Vec<_>>().join(",")
    }
}

fn faults(list: &[FaultClass]) -> String {
    if list.is_empty() {
        "—".to_string()
    } else {
        list.iter().map(|f| f.label()).collect::<Vec<_>>().join(">")
    }
}

/// 渲染整份报告正文。
pub fn render(
    outcomes: &[ScenarioOutcome],
    evaluation: &crate::metrics::Evaluation,
    overall: (Verdict, Vec<String>),
    notes: &[String],
) -> String {
    let mut out = String::new();
    out.push_str("# POC-17 实验报告：综合诊断与证据分析（原型臂）\n\n");
    out.push_str("- **规范依据**：JPA-09-004 §20（§20.2 故障场景 / §20.3 诊断流程 / §20.4 评价指标 / §20.5 通过条件）\n");
    out.push_str("- **臂别**：原型臂（静态阈值 + 既有各域可观察量）。正式引擎臂见 P8 Stage 9 复跑**同一冻结数据集**\n");
    out.push_str(&format!(
        "- **数据集**：{}\n",
        crate::prototype::dataset_header()
    ));
    out.push_str(&format!(
        "- **判定**：{}{}\n",
        overall.0.label(),
        if overall.1.is_empty() {
            String::new()
        } else {
            format!("（原因：{}）", overall.1.join("、"))
        }
    ));

    // ── 免责段：先于任何数字 ──
    out.push_str("\n## 免责声明（先于任何指标数字）\n\n");
    out.push_str("1. 本报告的全部数字只在**本机 Temurin 21 arm64 主臂 + JDK 8 x86_64 可控子集**上成立；JDK 11 / 17 / 25 与容器臂未采集（⇒ R-81），不得读成跨版本兼容。\n");
    out.push_str("2. 本报告是**原型臂**基线，不是产品验收结论；正式引擎的准确率需 Stage 9 复跑同一冻结数据集后才可用（⇒ P8 入口文档 C5）。\n");
    out.push_str("3. 真值表由**单专家**标注、无第二复核人（⇒ R-76），因此验收分级封顶 **A1**；本报告不构成 A2 及以上的承诺。\n");
    out.push_str("4. 内存类结论只在 `-Xmx256m` 小堆档上取得（⇒ R-79）；跨源时间关系只在单机时钟域上取得（⇒ R-80）。\n");
    out.push_str("5. 阈值先于结果确定并带规范节号出处（⇒ R-77）；任何「改阈值才过」的后续变化都应判 FAIL 而不是重跑本报告。\n");
    out.push_str("6. §20.4 九项里有四项在 JPA-08-005 §17.3 没有 A1 数字门槛，它们固定为**披露项**，因此本报告的无条件 PASS 不可达——这是规范边界而不是测量缺陷。\n");

    // ── §20.2 场景判定表 ──
    out.push_str("\n## §20.2 十一故障场景判定表\n\n");
    out.push_str("| 场景 | 名称 | 分片 | 真值根因 | 可接受集 | 期望异常 | 检出异常 | 漏检 | 误检 | 证据覆盖 | 可比较性 | 置信档 | 结论态 | 判定 |\n");
    out.push_str("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for o in outcomes {
        let expected: Vec<AnomalyKind> = crate::scenarios::by_id(o.scenario_id)
            .map(|s| s.expected.to_vec())
            .unwrap_or_default();
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {}/{} | {} | {} | {} | {} |\n",
            o.scenario_id,
            o.name,
            o.split.label(),
            o.fault.label(),
            faults(&o.acceptable),
            kinds(&expected),
            kinds(&o.found),
            if o.missed.is_empty() {
                "—".to_string()
            } else {
                o.missed.join(",")
            },
            if o.extra.is_empty() {
                "—".to_string()
            } else {
                o.extra.join(",")
            },
            o.coverage.0,
            o.coverage.1,
            match o.comparability {
                Comparability::Comparable => "COMPARABLE",
                Comparability::NotComparable => "NOT_COMPARABLE",
            },
            o.confidence,
            o.conclusion().label(),
            o.status(),
        ));
    }

    // ── §20.3 诊断流程对照 ──
    out.push_str("\n## §20.3 诊断流程十步对照（规范管线 vs 本轮实装）\n\n");
    out.push_str("| # | JPA-09-004 §20.3 步骤 | 原型臂落点 | 状态 |\n|---|---|---|---|\n");
    for (index, step, landing, status) in &pipeline(outcomes) {
        out.push_str(&format!("| {index} | {step} | {landing} | {status} |\n"));
    }

    // ── §20.4 九项指标 ──
    out.push_str("\n## §20.4 九项评价指标（JPA-09-004 字面清单）\n\n");
    out.push_str("| # | 指标 | 数值 | 门槛 | 判定 |\n|---|---|---|---|---|\n");
    for (index, gate) in evaluation.gates().iter().enumerate() {
        push_gate(&mut out, index + 1, gate);
    }
    out.push_str("\n### 附加门禁（JPA-08-005 §17.3 里 §20.4 未覆盖、P8 计划点名的四项）\n\n");
    out.push_str("| # | 指标 | 数值 | 门槛 | 判定 |\n|---|---|---|---|---|\n");
    for (index, gate) in evaluation.extra_gates().iter().enumerate() {
        push_gate(&mut out, index + 1, gate);
    }

    // 逐类明细（§17.3 说明第 2 条：各故障类别必须单独报告）。
    out.push_str("\n### 逐根因类明细（F1 的宏平均来自这张表）\n\n");
    out.push_str("| 根因类 | TP | FP | FN | TN | Precision | Recall | F1 |\n|---|---|---|---|---|---|---|---|\n");
    if evaluation.per_class.rows.is_empty() {
        out.push_str("| —（无已跑场景） | | | | | | | |\n");
    }
    for (fault, c) in evaluation.per_class.rows.iter() {
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} |\n",
            fault.label(),
            c.tp,
            c.fp,
            c.fn_,
            c.tn,
            c.precision().label(),
            c.recall().label(),
            c.f1().label(),
        ));
    }

    // 置信校准（与检出计数分列，不用一个分数掩盖证据质量）。
    out.push_str("\n### 置信校准（声明档位 vs 实际命中）\n\n");
    out.push_str("| 档位下界 | 样本 | 命中 | 实际率 |\n|---|---|---|---|\n");
    if evaluation.calibration.buckets.is_empty() {
        out.push_str("| NOT_ENOUGH_SAMPLES | 0 | 0 | NOT_ENOUGH_SAMPLES |\n");
    }
    for (level, trials, hits) in evaluation.calibration.buckets.iter() {
        let rate = if *trials == 0 {
            Ratio::NotEnoughSamples
        } else {
            Ratio::new(*hits, *trials)
        };
        out.push_str(&format!(
            "| {level} | {trials} | {hits} | {} |\n",
            rate.label()
        ));
    }
    out.push_str(&format!(
        "\n- 最大校准偏差：**{}**\n",
        evaluation.calibration.label()
    ));

    // ── §20.5 六条通过条件 ──
    out.push_str("\n## §20.5 六条通过条件\n\n");
    out.push_str("| # | 条件（JPA-09-004 §20.5 原文） | 判定 | 依据 |\n|---|---|---|---|\n");
    for (index, (condition, verdict, basis)) in conditions(outcomes, evaluation).iter().enumerate()
    {
        out.push_str(&format!(
            "| {} | {condition} | {} | {basis} |\n",
            index + 1,
            verdict.label()
        ));
    }

    // ── 限制与不可得 ──
    out.push_str("\n## 限制（不得被读成已达成）\n\n");
    out.push_str(
        "1. **JDK 矩阵 2/5 臂**：只有 Temurin 21.0.13.1 arm64 与 Oracle 1.8.0_202 x86_64；JDK 11/17/25 与容器臂未跑（⇒ R-81）。\n",
    );
    out.push_str(
        "2. **规模档上限**：本机内存实测 16.0 GiB，HPROF 只做小堆档（直方图代替）（⇒ R-79）。\n",
    );
    if !evaluation.not_run.is_empty() {
        out.push_str(&format!(
            "3. **未跑场景 {} 个**：{}（采集件缺席，按 NOT_RUN 计，不计入「无异常」）。\n",
            evaluation.not_run.len(),
            evaluation.not_run.join(",")
        ));
    } else {
        out.push_str("3. **未跑场景 0 个**：十一场景均有采集件。\n");
    }
    if !evaluation.not_comparable.is_empty() {
        out.push_str(&format!(
            "4. **可比较性硬门命中 {} 个**：{}——这些场景的延迟类结论被抑制而不是判成「没回归」（§4.9 第 1 条）。\n",
            evaluation.not_comparable.len(),
            evaluation.not_comparable.join(",")
        ));
    } else {
        out.push_str("4. **可比较性硬门命中 0 个**：全部场景与 S11 基线同环境。\n");
    }
    let unranked = crate::prototype::never_ranked_first(outcomes);
    if !unranked.is_empty() {
        out.push_str(&format!(
            "5. **从未被排到首位的根因类**：{}——这些类在正式引擎里必须有专门的候选生成路径，不得声称已覆盖。\n",
            unranked.join(",")
        ));
    }
    out.push_str("6. **无 Agent 参与**：§20.5 第 5 条的边界在本轮只能以「不适用 + 已声明」满足，Agent 侧验证在 P9（WP-P9-\\*）。\n");
    out.push_str("\n## 逐场景备注\n\n");
    if notes.is_empty() {
        out.push_str("- 无\n");
    }
    for note in notes {
        out.push_str(&format!("- {note}\n"));
    }

    // 判定行必须可 grep（门禁 `31-poc-17` 的必需探针串）。
    out.push_str(&format!(
        "\n## POC-17 判定\n\nPOC-17 {} / checksum {}\n",
        overall.0.label(),
        crate::groundtruth::checksum()
    ));
    out
}

fn push_gate(out: &mut String, index: usize, gate: &Gate) {
    out.push_str(&format!(
        "| {} | {} | {} | {} | {} |\n",
        index,
        gate.name,
        gate.value,
        gate.threshold,
        gate.verdict.label()
    ));
}

/// §20.3 十步管线的实装对照（编号从 1 起，与规范条目逐行对应）。
///
/// 状态取 `PASS` / `CONDITIONAL` / `NOT_ENOUGH_SAMPLES`：**没有**“拿近似步骤顶替
/// 未实装的步”这一档，因此反证与验证计划两步固定 CONDITIONAL（→ P8 入口文档 C5）。
fn pipeline(
    outcomes: &[ScenarioOutcome],
) -> Vec<(usize, &'static str, &'static str, &'static str)> {
    let ran = outcomes.iter().any(|o| o.ran);
    let executed = if ran { "PASS" } else { "NOT_ENOUGH_SAMPLES" };
    let rows: [(&str, &str, &str); 10] = [
        (
            "输入数据",
            "detector::observe_* 五件解析（gc.log / threaddump / jfr.txt / histogram / otlp.json）",
            "PASS",
        ),
        (
            "数据质量检查",
            "Comparability 硬门 + coverage 分列（缺席落 None 而不是 0）",
            executed,
        ),
        (
            "异常检测",
            "detector::detect 静态阈值臂（JPA-04-011 §8）",
            executed,
        ),
        (
            "Finding 汇总",
            "ScenarioOutcome.found（逐场景异常类集合）",
            executed,
        ),
        (
            "Evidence 关联",
            "Hit.evidence 字段名清单 + 逐件 present 列表",
            executed,
        ),
        (
            "Hypothesis 生成",
            "detector::ranked_faults（异常 → 根因候选映射）",
            executed,
        ),
        (
            "支持证据 / 反证",
            "**原型臂无反证面**：只有支持侧；反证在 Stage 6 的 analysis-root-cause",
            "CONDITIONAL",
        ),
        (
            "根因候选排序",
            "detect 的全序排序键（强度降序 → kind → fault）",
            executed,
        ),
        (
            "诊断结论",
            "prototype::ConclusionStatus（六态，逐字 = JPA-04-012 §16.2）",
            executed,
        ),
        (
            "验证计划",
            "**原型臂不产验证计划**：Stage 6/7 才有 VerificationPlan 对象",
            "CONDITIONAL",
        ),
    ];
    rows.into_iter()
        .enumerate()
        .map(|(index, (step, landing, status))| (index + 1, step, landing, status))
        .collect()
}

/// §20.5 的六条通过条件，**逐字**取规范原文，判定由本轮数据导出。
fn conditions(
    outcomes: &[ScenarioOutcome],
    evaluation: &crate::metrics::Evaluation,
) -> Vec<(String, Verdict, String)> {
    let concluded: Vec<&ScenarioOutcome> = outcomes
        .iter()
        .filter(|o| o.ran && !o.ranked.is_empty())
        .collect();
    let traced = concluded.iter().all(|o| !o.evidence.is_empty());
    let negative = outcomes.iter().find(|o| o.fault.is_negative_control());
    let multi = outcomes
        .iter()
        .find(|o| o.fault == FaultClass::MixedFactors);
    let citation = evaluation.citation.ratio();

    vec![
        (
            "诊断结论有可追溯证据。".to_string(),
            if concluded.is_empty() {
                Verdict::NotEnoughSamples
            } else if traced {
                Verdict::Pass
            } else {
                Verdict::Fail
            },
            format!("Explanation Traceability = {}", citation.label()),
        ),
        (
            "反证和替代解释能够表达。".to_string(),
            // 替代解释有面（acceptable 集 + Top-K 并列），反证无面（Stage 6）。
            Verdict::Conditional,
            "替代解释＝可接受集与 Top-K 并列已表达；**反证面本轮缺失**（JPA-04-012 §8/§13 在 Stage 6 实装）".to_string(),
        ),
        (
            "不确定时允许 UNKNOWN。".to_string(),
            match negative {
                Some(o) if o.ran && o.ranked.is_empty() => Verdict::Pass,
                Some(o) if o.ran => Verdict::Fail,
                _ => Verdict::NotEnoughSamples,
            },
            "负样本 S11 无结论时落 UNDETERMINED / INCONCLUSIVE，不折成「已排除」".to_string(),
        ),
        (
            "多根因场景能够表达多个候选。".to_string(),
            match multi {
                Some(o) if o.ran => {
                    if o.ranked.len() > 1 {
                        Verdict::Pass
                    } else {
                        Verdict::Fail
                    }
                }
                _ => Verdict::NotEnoughSamples,
            },
            format!(
                "S10 ranked 长度 {}",
                multi.map(|o| o.ranked.len()).unwrap_or(0)
            ),
        ),
        (
            "Agent 不能代替确定性分析结果。".to_string(),
            Verdict::Conditional,
            "本轮无 Agent 参与（PoC 阶段不引 LLM，JPA-09-005 §4.1）；边界由报告与 CLI 的确定性输出承担，Agent 侧在 P9".to_string(),
        ),
        (
            "根因排序能够说明主要依据。".to_string(),
            if concluded.is_empty() {
                Verdict::NotEnoughSamples
            } else if concluded.iter().all(|o| !o.strengths.is_empty()) && traced {
                Verdict::Pass
            } else {
                Verdict::Fail
            },
            "每条命中带 strength（相对阈值的超出倍数）与 evidence 字段名清单".to_string(),
        ),
    ]
}

/// `JPA-09-004 §20.5` 的六条通过条件原文（逐字）。抽出来是为了让单测能直接
/// 拿它与规范文本对账，而不是只断言「表里有六行」。
pub const NORMATIVE_CONDITIONS: [&str; 6] = [
    "诊断结论有可追溯证据。",
    "反证和替代解释能够表达。",
    "不确定时允许 UNKNOWN。",
    "多根因场景能够表达多个候选。",
    "Agent 不能代替确定性分析结果。",
    "根因排序能够说明主要依据。",
];

/// `JPA-09-004 §20.3` 的十步名称（逐字）。
pub const NORMATIVE_PIPELINE_STEPS: [&str; 10] = [
    "输入数据",
    "数据质量检查",
    "异常检测",
    "Finding 汇总",
    "Evidence 关联",
    "Hypothesis 生成",
    "支持证据 / 反证",
    "根因候选排序",
    "诊断结论",
    "验证计划",
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::Evaluation;

    fn empty_render(outcomes: &[ScenarioOutcome]) -> String {
        let evaluation = Evaluation::from_outcomes(outcomes);
        let overall = evaluation.overall();
        render(outcomes, &evaluation, overall, &[])
    }

    #[test]
    fn the_disclaimer_precedes_every_metric_number() {
        // R-82 的落点：读者从第一屏就得知道数字只在哪个臂上成立。
        // 断言的不是「免责段存在」而是「免责段在第一个指标数值之前」。
        let text = empty_render(&[]);
        let disclaimer = text.find("## 免责声明").expect("缺免责段");
        let first_number = text.find("| Precision |").expect("缺 §20.4 指标表");
        assert!(
            disclaimer < first_number,
            "免责段必须在指标数字之前，否则读者先看到分数再看到限制"
        );
        assert!(text.matches("不得").count() >= 3, "免责段过于模棱");
    }

    #[test]
    fn the_four_normative_tables_are_present_even_with_no_data() {
        // 空数据也不能少表：缺表就是把「没跑」渲染成「不适用」（PD-25 族）。
        let text = empty_render(&[]);
        for section in ["§20.2", "§20.3", "§20.4", "§20.5"] {
            assert!(text.contains(section), "报告缺少 {section} 节");
        }
        // 探针串格式就是门禁要 grep 的那一行，写成别的字面等于门禁静失配。
        let probe = text.rfind("POC-17 ").expect("报告缺少可 grep 的判定行");
        let tail = &text[probe..];
        assert!(
            ["PASS", "PASS(CONDITIONAL)", "FAIL", "NOT_ENOUGH_SAMPLES"]
                .iter()
                .any(|v| tail.starts_with(&format!("POC-17 {v} / checksum "))),
            "判定行格式不对：{}",
            tail.lines().next().unwrap_or("")
        );
        assert!(
            text.contains("NOT_ENOUGH_SAMPLES"),
            "空数据必须落 NOT_ENOUGH_SAMPLES 而不是 0"
        );
    }

    #[test]
    fn the_pipeline_table_lists_all_ten_normative_steps_verbatim() {
        let text = empty_render(&[]);
        for step in NORMATIVE_PIPELINE_STEPS {
            assert!(text.contains(step), "§20.3 对照表缺步骤「{step}」");
        }
        // 反证面与验证计划两步不得被伪造成已实装。
        assert!(
            text.contains("**原型臂无反证面**"),
            "§20.3 第 7 步被写成了已交付"
        );
        assert!(
            text.contains("**原型臂不产验证计划**"),
            "§20.3 第 10 步被写成了已交付"
        );
    }

    #[test]
    fn the_conditions_table_carries_exactly_the_six_pass_conditions_in_order() {
        let text = empty_render(&[]);
        let mut cursor = 0usize;
        for condition in NORMATIVE_CONDITIONS {
            let at = text[cursor..]
                .find(condition)
                .unwrap_or_else(|| panic!("§20.5 缺条件或顺序错了：{condition}"));
            cursor += at + condition.len();
        }
    }

    #[test]
    fn the_gate_names_in_the_report_are_the_same_nine_items_as_the_metric_layer() {
        // 报告与指标层必须同源：两处各写一份名字表就会漂移（本节号错位的根源）。
        let evaluation = Evaluation::from_outcomes(&[]);
        let gates = evaluation.gates();
        assert_eq!(gates.len(), 9, "§20.4 是九项评价指标");
        let text = empty_render(&[]);
        for gate in gates.iter() {
            assert!(
                text.contains(&format!("| {} |", gate.name)),
                "报告里没有渲染指标 {}",
                gate.name
            );
        }
    }
}
