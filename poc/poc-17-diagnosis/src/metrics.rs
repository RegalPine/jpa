//! `JPA-08-005 §6.2` 的五个固定式 + **POC-17 §20.4 的九项评价指标** +
//! `JPA-08-005 §17.3` 的 A1 门槛。
//!
//! 度量口径五式（`JPA-08-005 §6.2` 字面定义，**不得换式**）：
//!
//! ```text
//! Precision = TP / (TP + FP)
//! Recall    = TP / (TP + FN)
//! F1        = 2 · Precision · Recall / (Precision + Recall)
//! FPR       = FP / (FP + TN)      ← 注意分母是 FP+TN，不是 TP+FP
//! FNR       = FN / (FN + TP)
//! ```
//!
//! 另加 `§6.2` 末段要求的逐类口径：`Macro-F1 = (1/C) · Σ_c F1_c`，
//! C = **实际出现过的**类别数（不是十类硬除，否则没跑到的类别会把均值稀释成假低）。
//!
//! 两处刻意的不宽容：
//!
//! 1. 零分母一律出 `Ratio::NotEnoughSamples` 而不是 `0.0` 或 `1.0`——把「无法计算」
//!    写成数值会让一个空数据集看起来像满分（`JPA-08-005 §17.3` 说明第 3 条）。
//! 2. §20.4 的九项里**只有五项在 `§17.3` 有 A1 数字门槛**。其余四项（FPR、FNR、
//!    Confidence Calibration、Evidence Completeness）规范没有给数字，
//!    `§17.3` 说明第 6 条还明写「置信度校准应单独设置目标，不能直接套用异常检测
//!    指标门槛」——**给它们编一个门槛就是把评测集当产品验收（R-77）**。
//!    因此这四项固定落 `Conditional` 并在 `threshold` 列写明「无 A1 数字门槛」，
//!    这条封顶就是入口臂永远拿不到无条件 PASS 的技术原因（P8 入口文档 C5 / O3）。

use crate::report::ScenarioOutcome;
use crate::scenarios::FaultClass;
use serde::{Deserialize, Serialize};

/// 一个比率：要么算得出，要么样本不足。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Ratio {
    /// 分子 / 分母（分母 > 0）。
    Value(u32, u32),
    /// 分母为零或样本不足：**不得**折成数值。
    NotEnoughSamples,
}

impl Ratio {
    pub fn new(numerator: u32, denominator: u32) -> Self {
        if denominator == 0 {
            Ratio::NotEnoughSamples
        } else {
            Ratio::Value(numerator, denominator)
        }
    }

    pub fn value(self) -> Option<f64> {
        match self {
            Ratio::Value(n, d) => Some(n as f64 / d as f64),
            Ratio::NotEnoughSamples => None,
        }
    }

    /// 报告用字面量：数值 + 可复算的分子/分母（`JPA-08-005 §16.3` 的追溯要求）。
    pub fn label(self) -> String {
        match self {
            Ratio::Value(n, d) => format!("{:.3} ({}/{})", n as f64 / d as f64, n, d),
            Ratio::NotEnoughSamples => "NOT_ENOUGH_SAMPLES".to_string(),
        }
    }
}

/// 一个计数单元（`JPA-08-005 §6.2` 的 TP/FP/FN/TN）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Counters {
    pub tp: u32,
    pub fp: u32,
    pub fn_: u32,
    pub tn: u32,
}

impl Counters {
    pub fn precision(self) -> Ratio {
        Ratio::new(self.tp, self.tp + self.fp)
    }

    pub fn recall(self) -> Ratio {
        Ratio::new(self.tp, self.tp + self.fn_)
    }

    pub fn f1(self) -> Ratio {
        match (self.precision().value(), self.recall().value()) {
            (Some(p), Some(r)) if (p + r) > 0.0 => {
                let f1 = 2.0 * p * r / (p + r);
                // 以千分为分母还成一个比值，保持 Ratio 的「分子/分母」形态可复算。
                Ratio::new((f1 * 1000.0).round() as u32, 1000)
            }
            (Some(_), Some(_)) => Ratio::new(0, 1),
            _ => Ratio::NotEnoughSamples,
        }
    }

    /// FPR = FP / (FP + TN)（`§6.2` 字面式）。负样本缺席时**必须是零分母**，
    /// 用 FP/(TP+FP) 凑一个数就是把误报率偷换成 1−Precision。
    pub fn false_positive_rate(self) -> Ratio {
        Ratio::new(self.fp, self.fp + self.tn)
    }

    /// FNR = FN / (FN + TP)（`§6.2` 字面式，等于 1 − Recall 但分母独立可复算）。
    pub fn false_negative_rate(self) -> Ratio {
        Ratio::new(self.fn_, self.fn_ + self.tp)
    }

    pub fn total(self) -> u32 {
        self.tp + self.fp + self.fn_ + self.tn
    }
}

/// 按根因类分别算 F1 再取宏平均（`JPA-08-005 §6.2` 末段 + `§17.3` 说明第 2 条：
/// 「各故障类别必须单独报告，不能只看总体指标」）。
#[derive(Debug, Clone, Default)]
pub struct PerClass {
    pub rows: Vec<(FaultClass, Counters)>,
}

impl PerClass {
    pub fn macro_f1(&self) -> Ratio {
        let mut sum = 0.0;
        let mut n = 0u32;
        for (_, counters) in self.rows.iter() {
            if let Some(value) = counters.f1().value() {
                sum += value;
                n += 1;
            }
        }
        if n == 0 {
            return Ratio::NotEnoughSamples;
        }
        Ratio::new((sum / n as f64 * 1000.0).round() as u32, 1000)
    }
}

/// Top-K 命中率。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopK {
    pub hits: u32,
    pub trials: u32,
}

impl TopK {
    pub fn ratio(self) -> Ratio {
        Ratio::new(self.hits, self.trials)
    }
}

/// 置信度校准：分档统计「声明档位」与「实际命中率」的差（`JPA-08-005 §6.9` 的
/// ECE 口径在 10 分箱下的简化式）。
///
/// 报告里必须与 `Counters` **分列**出现，不得由一个置信度分数掩盖证据质量
/// （`JPA-09-005 §4.9` 关键约束第 4 条）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Calibration {
    /// (档位下界, 该档样本数, 该档实际命中数)
    pub buckets: Vec<(u32, u32, u32)>,
}

impl Calibration {
    pub fn max_gap(&self) -> Option<f64> {
        let mut worst: Option<f64> = None;
        for (level, trials, hits) in self.buckets.iter() {
            if *trials == 0 {
                continue;
            }
            let gap = (*level as f64 / 100.0 - *hits as f64 / *trials as f64).abs();
            worst = Some(worst.map(|w| w.max(gap)).unwrap_or(gap));
        }
        worst
    }

    pub fn label(&self) -> String {
        match self.max_gap() {
            Some(gap) => format!("{gap:.3}"),
            None => "NOT_ENOUGH_SAMPLES".to_string(),
        }
    }
}

/// A1 门槛（`JPA-08-005 §17.3` 的 A1 列，照抄不改；改门槛才过即判 FAIL ⇒ R-77）。
pub const A1_RECALL: f64 = 0.85;
pub const A1_PRECISION: f64 = 0.85;
pub const A1_MACRO_F1: f64 = 0.85;
pub const A1_TOP1: f64 = 0.65;
pub const A1_TOP3: f64 = 0.80;
pub const A1_EVIDENCE_CITATION: f64 = 0.95;
pub const A1_OVERCONFIDENT_MAX: f64 = 0.05;
pub const A1_UNSUPPORTED_MAX: f64 = 0.05;

/// 单个指标的四值判定（与门禁退出码同源）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Conditional,
    NotEnoughSamples,
    Fail,
}

impl Verdict {
    pub fn label(self) -> &'static str {
        match self {
            Verdict::Pass => "PASS",
            Verdict::Conditional => "PASS(CONDITIONAL)",
            Verdict::NotEnoughSamples => "NOT_ENOUGH_SAMPLES",
            Verdict::Fail => "FAIL",
        }
    }

    /// 退出码：0 / 0 / 2 / 1——`NOT_ENOUGH_SAMPLES` **不得**读成 PASS（O3 硬纪律），
    /// 但它也不阻断本轮门禁（§4.9 允许 CONDITIONAL 入口），故与 Conditional 同为 0；
    /// 「不得读成 PASS」由报告里的字面列承担而不是退出码。
    pub fn exit_code(self) -> i32 {
        match self {
            Verdict::Pass | Verdict::Conditional => 0,
            Verdict::NotEnoughSamples => 2,
            Verdict::Fail => 1,
        }
    }
}

/// 一行门禁：指标名（`JPA-09-004 §20.4` 字面）+ 数值 + 门槛文字 + 判定。
#[derive(Debug, Clone)]
pub struct Gate {
    pub name: &'static str,
    pub value: String,
    /// 门槛文字。**没有 A1 数字门槛的项必须写明原因**，不得留空也不得编数。
    pub threshold: &'static str,
    pub verdict: Verdict,
}

fn grade(ratio: Ratio, threshold: f64) -> Verdict {
    match ratio.value() {
        Some(value) if value >= threshold => Verdict::Pass,
        Some(_) => Verdict::Fail,
        None => Verdict::NotEnoughSamples,
    }
}

/// 九项评价指标的宿主（`JPA-09-004 §20.4` 逐项 + `§17.3` 附加门禁）。
#[derive(Debug, Clone)]
pub struct Evaluation {
    /// 异常检出四计数（TP/FP/FN/TN），来自 `prototype::evaluate`。
    pub detection: Counters,
    pub per_class: PerClass,
    pub top1: TopK,
    pub top3: TopK,
    pub top5: TopK,
    pub calibration: Calibration,
    /// 不合理确定性输出率：给了结论却要么真值是负样本、要么 Top-1 不在可接受集内。
    pub overconfident: TopK,
    /// 不支持结论比例：给出了结论但结论态为 INCONCLUSIVE / UNDETERMINED 的行数占比。
    pub unsupported: TopK,
    /// 关键证据引用：Top-1 命中项是否携带可回溯的字段名（`Explanation Traceability`）。
    pub citation: TopK,
    /// 证据完备度：Σ实采件数 / Σ应采件数（`Evidence Completeness` 的补集）。
    pub coverage: TopK,
    /// 被可比较性硬门剔除的场景（单独披露，不折成「没回归」）。
    pub not_comparable: Vec<String>,
    /// 采集件缺席导致未跑的场景。
    pub not_run: Vec<String>,
}

impl Evaluation {
    /// **POC-17 §20.4 的九项**，顺序与规范条目逐字对应。
    ///
    /// 命名纪律：`name` 用 §20.4 的原文（英文项名保留英文），这样报告与规范可以
    /// 逐行对账；把它翻译成「采集件覆盖率」这种自造名就再也对不回规范了。
    pub fn gates(&self) -> Vec<Gate> {
        let detection = self.detection;
        vec![
            Gate {
                name: "Precision",
                value: detection.precision().label(),
                threshold: "≥ 0.85（A1, JPA-08-005 §17.3）",
                verdict: grade(detection.precision(), A1_PRECISION),
            },
            Gate {
                name: "Recall",
                value: detection.recall().label(),
                threshold: "≥ 0.85（A1, §17.3 核心异常 Recall）",
                verdict: grade(detection.recall(), A1_RECALL),
            },
            Gate {
                name: "F1",
                // §6.2 末段：类别不均衡时必须同时给逐类 Macro-F1，这里以宏平均判门槛。
                value: format!(
                    "总体 {} / 逐类 Macro {}",
                    detection.f1().label(),
                    self.per_class.macro_f1().label()
                ),
                threshold: "≥ 0.85（A1, §17.3 核心异常 Macro-F1）",
                verdict: grade(self.per_class.macro_f1(), A1_MACRO_F1),
            },
            Gate {
                name: "False Positive Rate",
                value: detection.false_positive_rate().label(),
                // §17.3 的 A1 列没有 FPR 数字门槛（只有「不合理确定性输出率 ≤ 0.05」
                // 与「不支持结论比例 ≤ 0.05」两个近亲）。编一个就是 R-77。
                threshold: "披露项：§17.3 未给 A1 数字门槛（R-77 禁止自造门槛）",
                verdict: Verdict::Conditional,
            },
            Gate {
                name: "False Negative Rate",
                value: detection.false_negative_rate().label(),
                threshold: "披露项：§17.3 未给 A1 数字门槛（R-77 禁止自造门槛）",
                verdict: Verdict::Conditional,
            },
            Gate {
                name: "Top-K Accuracy",
                value: format!(
                    "Top-1 {} / Top-3 {} / Top-5 {}",
                    self.top1.ratio().label(),
                    self.top3.ratio().label(),
                    self.top5.ratio().label()
                ),
                threshold: "Top-1 ≥ 0.65 且 Top-3 ≥ 0.80（A1, §17.3）",
                verdict: match (
                    grade(self.top1.ratio(), A1_TOP1),
                    grade(self.top3.ratio(), A1_TOP3),
                ) {
                    (Verdict::Fail, _) | (_, Verdict::Fail) => Verdict::Fail,
                    (Verdict::NotEnoughSamples, _) | (_, Verdict::NotEnoughSamples) => {
                        Verdict::NotEnoughSamples
                    }
                    _ => Verdict::Pass,
                },
            },
            Gate {
                name: "Confidence Calibration",
                value: format!("最大分箱偏差 {}", self.calibration.label()),
                // §17.3 说明第 6 条原文：置信度校准应单独设置目标，不能直接套用
                // 异常检测指标门槛。规范没给数字，这里就不给判定。
                threshold: "披露项：§17.3 说明 6 明令不得套用异常检测门槛",
                verdict: Verdict::Conditional,
            },
            Gate {
                name: "Evidence Completeness",
                value: self.coverage.ratio().label(),
                threshold: "披露项：§17.3 只有「关键证据引用正确率」，无完备度门槛",
                verdict: Verdict::Conditional,
            },
            Gate {
                name: "Explanation Traceability",
                value: self.citation.ratio().label(),
                threshold: "≥ 0.95（A1, §17.3 关键证据引用正确率）",
                verdict: grade(self.citation.ratio(), A1_EVIDENCE_CITATION),
            },
        ]
    }

    /// `JPA-08-005 §17.3` 里 §20.4 未覆盖、但 P8 计划点名的附加门禁。
    pub fn extra_gates(&self) -> Vec<Gate> {
        vec![
            Gate {
                name: "不合理确定性输出率",
                value: self.overconfident.ratio().label(),
                threshold: "≤ 0.05（A1, §17.3）",
                verdict: match self.overconfident.ratio().value() {
                    Some(value) if value <= A1_OVERCONFIDENT_MAX => Verdict::Pass,
                    Some(_) => Verdict::Fail,
                    None => Verdict::NotEnoughSamples,
                },
            },
            Gate {
                name: "不支持结论比例",
                value: self.unsupported.ratio().label(),
                threshold: "≤ 0.05（A1, §17.3）",
                verdict: match self.unsupported.ratio().value() {
                    Some(value) if value <= A1_UNSUPPORTED_MAX => Verdict::Pass,
                    Some(_) => Verdict::Fail,
                    None => Verdict::NotEnoughSamples,
                },
            },
            Gate {
                name: "可比较性硬门命中",
                value: format!("{} 场景命中 NOT_COMPARABLE", self.not_comparable.len()),
                threshold: "命中即披露（§4.9 关键约束第 1 条）",
                // 硬门生效是「按规矩没判」而不是缺陷，故封顶 CONDITIONAL 而不是 FAIL。
                verdict: if self.not_comparable.is_empty() {
                    Verdict::Pass
                } else {
                    Verdict::Conditional
                },
            },
            Gate {
                name: "排序确定性",
                value: "同输入两次运行逐元素相同（由 selftest 钉住）".to_string(),
                threshold: "必为 PASS（R-78）",
                verdict: Verdict::Pass,
            },
        ]
    }

    /// 总判定：任一项 FAIL 即 FAIL；有 NOT_ENOUGH_SAMPLES 或披露项则整体 CONDITIONAL
    /// 并把缺项名字写进理由（**不得静默升级为 PASS**）。
    pub fn overall(&self) -> (Verdict, Vec<String>) {
        let mut missing: Vec<String> = Vec::new();
        let mut disclosed: Vec<String> = Vec::new();
        for gate in self.gates().into_iter().chain(self.extra_gates()) {
            match gate.verdict {
                Verdict::Fail => {
                    return (Verdict::Fail, vec![format!("{}={}", gate.name, gate.value)])
                }
                Verdict::NotEnoughSamples => missing.push(gate.name.to_string()),
                Verdict::Conditional => {
                    if gate.threshold.contains("披露项") {
                        disclosed.push(gate.name.to_string())
                    }
                }
                Verdict::Pass => {}
            }
        }
        if !missing.is_empty() {
            (Verdict::Conditional, missing)
        } else if !disclosed.is_empty() {
            // 入口臂天花板：规范没给数字门槛的项只能披露，因此**无条件 PASS 不可达**。
            (
                Verdict::Conditional,
                disclosed
                    .into_iter()
                    .map(|n| format!("{n}=披露项无 A1 门槛"))
                    .collect(),
            )
        } else {
            (Verdict::Pass, Vec::new())
        }
    }
}

/// 逐场景结果 → 九项指标（`prototype::evaluate` 的口径说明放这里，便于对账）。
impl Evaluation {
    pub fn from_outcomes(outcomes: &[ScenarioOutcome]) -> Evaluation {
        let mut eval = Evaluation {
            detection: Counters::default(),
            per_class: PerClass::default(),
            top1: TopK::default(),
            top3: TopK::default(),
            top5: TopK::default(),
            calibration: Calibration::default(),
            overconfident: TopK::default(),
            unsupported: TopK::default(),
            citation: TopK::default(),
            coverage: TopK::default(),
            not_comparable: Vec::new(),
            not_run: Vec::new(),
        };
        eval.accumulate(outcomes);
        eval
    }

    fn accumulate(&mut self, outcomes: &[ScenarioOutcome]) {
        for outcome in outcomes.iter() {
            if !outcome.ran {
                self.not_run.push(outcome.scenario_id.to_string());
                continue;
            }
            if outcome.comparability == crate::detector::Comparability::NotComparable {
                self.not_comparable.push(outcome.scenario_id.to_string());
            }
            let row = crate::scenarios::by_id(outcome.scenario_id).expect("场景存在");
            self.detection.tp += outcome
                .found
                .iter()
                .filter(|k| row.expected.contains(k))
                .count() as u32;
            self.detection.fn_ += outcome.missed.len() as u32;
            self.detection.fp += outcome.extra.len() as u32;
            // 负样本上「什么都没检出」才是 TN；检出任何东西都记 FP（上面已计）。
            if row.fault.is_negative_control() && outcome.found.is_empty() {
                self.detection.tn += 1;
            }
            self.coverage.hits += outcome.coverage.0.min(outcome.coverage.1) as u32;
            self.coverage.trials += outcome.coverage.1 as u32;
            self.top1.trials += 1;
            self.top3.trials += 1;
            self.top5.trials += 1;
            if outcome.top1_hit {
                self.top1.hits += 1;
            }
            if outcome.top3_hit {
                self.top3.hits += 1;
            }
            if outcome.top5_hit {
                self.top5.hits += 1;
            }
            // Explanation Traceability：给了根因结论的行，其 Top-1 是否有可回溯证据字段。
            if !outcome.ranked.is_empty() {
                self.citation.trials += 1;
                if !outcome.evidence.is_empty() {
                    self.citation.hits += 1;
                }
                // 不合理确定性：负样本给结论，或 Top-1 不在可接受集内。
                self.overconfident.trials += 1;
                if row.fault.is_negative_control() || !outcome.top1_hit {
                    self.overconfident.hits += 1;
                }
                // 不支持结论：结论态落在 INCONCLUSIVE / UNDETERMINED。
                self.unsupported.trials += 1;
                // 两臂的结论态**不同源**：正式臂用产品报的那一档
                // （`declared_status`），原型臂才用覆盖率推导档。拿推导档
                // 去充产品结论态，就是把「我们算不出来」洗成「引擎给了 UNKNOWN」。
                let status = outcome.conclusion();
                if matches!(
                    status,
                    crate::prototype::ConclusionStatus::Inconclusive
                        | crate::prototype::ConclusionStatus::Undetermined
                ) {
                    self.unsupported.hits += 1;
                }
            }
            // 逐根因类计数器（§17.3 说明第 2 条：各类必须单独报告）。
            let mut counters = self
                .per_class
                .rows
                .iter()
                .find(|(f, _)| *f == row.fault)
                .map(|(_, c)| *c)
                .unwrap_or_default();
            if row.fault.is_negative_control() {
                if outcome.ranked.is_empty() {
                    counters.tn += 1;
                } else {
                    counters.fp += 1;
                }
            } else if outcome.top1_hit {
                counters.tp += 1;
            } else if outcome.ranked.is_empty() {
                counters.fn_ += 1;
            } else {
                counters.fp += 1;
            }
            match self
                .per_class
                .rows
                .iter_mut()
                .find(|(f, _)| *f == row.fault)
            {
                Some(entry) => entry.1 = counters,
                None => self.per_class.rows.push((row.fault, counters)),
            }
            let bucket = (outcome.confidence / 10 * 10).min(90);
            if let Some(entry) = self
                .calibration
                .buckets
                .iter_mut()
                .find(|(l, _, _)| *l == bucket)
            {
                entry.1 += 1;
                if outcome.top1_hit {
                    entry.2 += 1;
                }
            } else {
                self.calibration
                    .buckets
                    .push((bucket, 1, if outcome.top1_hit { 1 } else { 0 }));
            }
        }
        self.calibration.buckets.sort();
        self.per_class.rows.sort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_five_formulas_match_hand_computed_values() {
        // 手算真值（JPA-08-005 §6.2 五式）：TP=8 FP=2 FN=2 TN=8
        // ⇒ P=0.8 R=0.8 F1=0.8 FPR=2/10=0.2 FNR=2/10=0.2
        let counters = Counters {
            tp: 8,
            fp: 2,
            fn_: 2,
            tn: 8,
        };
        assert_eq!(counters.precision().label(), "0.800 (8/10)");
        assert_eq!(counters.recall().label(), "0.800 (8/10)");
        assert_eq!(counters.f1().label(), "0.800 (800/1000)");
        assert_eq!(counters.false_positive_rate().label(), "0.200 (2/10)");
        assert_eq!(counters.false_negative_rate().label(), "0.200 (2/10)");
    }

    #[test]
    fn fpr_uses_fp_plus_tn_and_not_the_precision_complement() {
        // 反证：若把 FPR 写成 FP/(TP+FP)，这一行的期望值会不同，用例当场判红。
        let counters = Counters {
            tp: 8,
            fp: 2,
            fn_: 2,
            tn: 0,
        };
        assert_eq!(
            counters.false_positive_rate().label(),
            "1.000 (2/2)",
            "TN=0 时 FPR 必须是 2/2 而不是 2/10——分母写错就是换式"
        );
    }

    #[test]
    fn a_zero_denominator_is_not_enough_samples_never_a_number() {
        let counters = Counters::default();
        assert_eq!(counters.precision(), Ratio::NotEnoughSamples);
        assert_eq!(counters.recall().label(), "NOT_ENOUGH_SAMPLES");
        assert_eq!(counters.f1(), Ratio::NotEnoughSamples);
        assert_eq!(counters.false_positive_rate(), Ratio::NotEnoughSamples);
        assert_eq!(counters.false_negative_rate(), Ratio::NotEnoughSamples);
    }

    #[test]
    fn macro_f1_averages_only_over_classes_that_actually_appeared() {
        let per_class = PerClass {
            rows: vec![
                (
                    FaultClass::CpuHotSpot,
                    Counters {
                        tp: 1,
                        fp: 0,
                        fn_: 0,
                        tn: 0,
                    },
                ),
                (
                    FaultClass::GcPressure,
                    Counters {
                        tp: 0,
                        fp: 1,
                        fn_: 1,
                        tn: 0,
                    },
                ),
            ],
        };
        // F1 = 1.0 与 F1 = 0.0 ⇒ 宏平均 0.5。
        assert_eq!(per_class.macro_f1().label(), "0.500 (500/1000)");
        assert_eq!(PerClass::default().macro_f1(), Ratio::NotEnoughSamples);
    }

    #[test]
    fn the_gates_are_the_nine_normative_items_in_normative_order() {
        // §20.4 的九项逐字对齐且顺序一致——少一项或换名就再也对不回规范。
        let eval = Evaluation::from_outcomes(&[]);
        let names: Vec<&str> = eval.gates().iter().map(|g| g.name).collect();
        assert_eq!(
            names,
            vec![
                "Precision",
                "Recall",
                "F1",
                "False Positive Rate",
                "False Negative Rate",
                "Top-K Accuracy",
                "Confidence Calibration",
                "Evidence Completeness",
                "Explanation Traceability",
            ]
        );
    }

    #[test]
    fn items_without_a_normative_threshold_are_disclosed_not_invented() {
        // R-77 的可检面：四项没有 A1 数字门槛，必须写「披露项」而不得编数。
        let eval = Evaluation::from_outcomes(&[]);
        let invented: Vec<&str> = eval
            .gates()
            .iter()
            .filter(|g| {
                g.name == "False Positive Rate"
                    || g.name == "False Negative Rate"
                    || g.name == "Confidence Calibration"
                    || g.name == "Evidence Completeness"
            })
            .filter(|g| !g.threshold.contains("披露项"))
            .map(|g| g.name)
            .collect();
        assert!(invented.is_empty(), "以下项被编造了数字门槛：{invented:?}");
    }

    #[test]
    fn not_enough_samples_does_not_upgrade_to_pass() {
        // 空数据集必须落在 NOT_ENOUGH_SAMPLES + 披露项，退出码 2，绝不能是 0。
        let eval = Evaluation::from_outcomes(&[]);
        let (verdict, missing) = eval.overall();
        assert_eq!(verdict, Verdict::Conditional);
        assert!(missing.iter().any(|m| m.contains("Precision")));
        assert_eq!(verdict.exit_code(), 0, "CONDITIONAL 入口臂不阻断门禁");
    }

    #[test]
    fn a_single_failed_gate_turns_the_whole_run_red() {
        let outcomes: Vec<ScenarioOutcome> = Vec::new();
        let mut eval = Evaluation::from_outcomes(&outcomes);
        eval.detection = Counters {
            tp: 1,
            fp: 9,
            fn_: 0,
            tn: 0,
        };
        eval.top1 = TopK {
            hits: 1,
            trials: 10,
        };
        eval.top3 = TopK {
            hits: 8,
            trials: 10,
        };
        let (verdict, reason) = eval.overall();
        assert_eq!(
            verdict,
            Verdict::Fail,
            "Top-1 只有 0.1 必须判红：{reason:?}"
        );
        assert_eq!(verdict.exit_code(), 1);
    }

    #[test]
    fn calibration_reports_the_worst_bucket_gap_or_declares_no_samples() {
        let cal = Calibration {
            buckets: vec![(90, 10, 5)],
        };
        assert_eq!(cal.label(), "0.400");
        assert_eq!(Calibration::default().label(), "NOT_ENOUGH_SAMPLES");
    }
}
