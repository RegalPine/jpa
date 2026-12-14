//! 根因侧的报告节（计划 §Stage 8，WP-P8-012 综合诊断报告的交付面）。
//!
//! 同 [`crate::report::anomaly`] 范式：本层只排版，**不做判定、不补数据**——结论态、
//! 排序、假设计数、计划准入全部来自 [`crate::model::diagnosis::AnalysisReport`]。
//!
//! # 五件必交付的内容（`JPA-04-012 §27` + 计划 §Stage 8）
//!
//! | 要求 | 落点 | 为什么必须在报告里 |
//! | --- | --- | --- |
//! | 三条免责段前置 | `## 免责声明` | 与监控侧同一份出处 |
//! | 结论态取 §16.2 六态（**C1**） | `## 诊断结论` 的 `status` | 唯一词表出处；`JPA-09-005` 的 `UNKNOWN`/`REJECTED` 不在此复制 |
//! | 分数只用于排序（§11.5） | `## 假设排序` 段尾的固定声明 | 把 0.72 读成「72% 是它」就是误报的源头 |
//! | 验证计划**未被执行** | `## 验证计划` 的授权列 + 段首声明 | **O5**：本节交的是待授权计划对象，不是已做的验证 |
//! | 不确定性与缺口可见 | `## 缺口与局限` + `## 置信度上限` | INCONCLUSIVE 也必须给出「缺什么才能定」 |

use serde::Serialize;
use serde_json::Value;

use crate::cpu::ReportFormat;
use crate::model::diagnosis::AnalysisReport;

/// JSON 报告外层信封。
#[derive(Debug, Serialize)]
struct Envelope {
    kind: &'static str,
    schema_version: u8,
    analysis_version: &'static str,
    generated_at_unix_ms: Option<i64>,
    command: &'static str,
    conclusion: Conclusion,
    report: Value,
}

/// 结论段（与其余报告节同一形状）。
#[derive(Debug, Serialize)]
struct Conclusion {
    /// 进程退出码数值（JPA-06-002 §23.1）
    code: i32,
    /// 退出码标签（与 code 一一对应）
    label: &'static str,
    /// 是否部分结果
    partial: bool,
}

/// 「分数只用于排序」的成文声明（§11.5，随排序表一起交付）。
const SCORE_IS_ORDINAL: &str =
    "上表的 score 是**序数**（只用于排序），不是概率：§11.5 明令分数不得被读成\
     「该原因是真的可能性」。置信度取 §16.2 的六态词表，而不是一个百分数。";

/// 「计划未被执行」的成文声明（**O5**，随验证计划表一起交付）。
const PLANS_ARE_NOT_EXECUTED: &str =
    "本节交的是**待授权的验证计划对象**：本层不采集、不注入、不部署（**O5**）。\
     任何一行都要回到 `jpa diagnose` 的八要素闸门过一遍才可能执行，\
     「admitted = true」只表示闸门放行，不表示已经做过。";

/// 综合诊断报告渲染入口。
#[derive(Debug)]
pub struct RootCauseReport<'a> {
    report: &'a AnalysisReport,
    generated_at_unix_ms: Option<i64>,
}

impl<'a> RootCauseReport<'a> {
    /// 由 `jpa root-cause analyze` 产物构造。
    #[must_use]
    pub const fn new(report: &'a AnalysisReport) -> Self {
        Self {
            report,
            generated_at_unix_ms: None,
        }
    }

    /// 注入生成时刻（CLI 落盘时用；测试不注入，保证逐字节可复现）。
    #[must_use]
    pub const fn generated_at(mut self, millis: Option<i64>) -> Self {
        self.generated_at_unix_ms = millis;
        self
    }

    /// 按格式渲染。
    #[must_use]
    pub fn render(&self, format: ReportFormat) -> String {
        match format {
            ReportFormat::Json => self.json(),
            ReportFormat::Markdown => self.markdown(),
        }
    }

    /// JSON 形态。
    #[must_use]
    pub fn json(&self) -> String {
        let envelope = Envelope {
            kind: "jpa-root-cause-report",
            schema_version: 1,
            analysis_version: env!("CARGO_PKG_VERSION"),
            generated_at_unix_ms: self.generated_at_unix_ms,
            command: "analyze",
            conclusion: self.conclusion(),
            report: serde_json::to_value(self.report).expect("诊断报告字段都可序列化"),
        };
        let value = serde_json::to_value(&envelope).expect("报告字段都可序列化");
        let mut text = serde_json::to_string_pretty(&value).expect("序列化不落盘失败");
        text.push('\n');
        text
    }

    /// Markdown 形态。
    #[must_use]
    pub fn markdown(&self) -> String {
        let report = self.report;
        let conclusion = self.conclusion();
        let mut out = String::new();
        out.push_str("# JPA 根因分析综合报告\n\n");
        out.push_str(&format!("- 会话：`{}`\n", report.session_id));
        out.push_str(&format!(
            "- 进程退出码：**{}** (exit_code = {}, {})\n",
            conclusion.label,
            conclusion.code,
            if conclusion.partial {
                "部分结果"
            } else {
                "完整"
            },
        ));
        out.push_str("\n## 免责声明\n\n");
        for line in &report.disclaimers {
            out.push_str(&format!("- {line}\n"));
        }

        out.push_str("\n## 诊断结论\n\n");
        out.push_str(&format!(
            "- 结论态（§16.2 六态）：`{}`\n",
            cell(&report.status)
        ));
        out.push_str(&format!(
            "- 主因：{}\n",
            report
                .primary_cause
                .as_deref()
                .map_or("（未确定）".to_string(), |id| format!("`{id}`"))
        ));
        out.push_str(&format!(
            "- 共因：{}\n",
            if report.contributing.is_empty() {
                "（无）".to_string()
            } else {
                report
                    .contributing
                    .iter()
                    .map(|id| format!("`{id}`"))
                    .collect::<Vec<_>>()
                    .join(" / ")
            }
        ));
        out.push_str(&format!(
            "- 结论置信度：{}（序数，非概率）\n",
            report.conclusion_confidence
        ));
        out.push_str(&format!(
            "- 不定论原因：{}\n",
            report
                .inconclusive_reason
                .as_deref()
                .map(cell)
                .unwrap_or_else(|| "（无：本轮给出了结论态）".to_string())
        ));
        out.push_str(&format!(
            "- 是否可据此行动：{}\n",
            if report.actionable {
                "是（结论态允许采取行动）"
            } else {
                "**否**（先补证据，别先动配置）"
            }
        ));

        out.push_str("\n## 上下文完整度\n\n");
        out.push_str(&format!(
            "- 完整度：`{}`\n",
            cell(&report.context_completeness)
        ));
        out.push_str(&format!(
            "- 调用方交出的上下文字段数：{}\n",
            report.context_stated_fields
        ));
        out.push_str(&format!("- 假设总数：{}\n", report.hypotheses));

        out.push_str("\n## 证据装载与结论闸门\n\n");
        let evidence = &report.evidence;
        out.push_str("| 计数项 | 值 | 含义 |\n| --- | --- | --- |\n");
        for (item, value, meaning) in [
            (
                "relations",
                evidence.relations,
                "读到的 `evidence_relation` 行数",
            ),
            ("resolved", evidence.resolved, "回查到证据对象的条数"),
            ("unavailable", evidence.unavailable, "§7.4 引用在、原件不在"),
            (
                "incoherent",
                evidence.incoherent,
                "§7.7 × §8.3 打架而被整条拒接",
            ),
            (
                "contextual",
                evidence.contextual,
                "非极性关系（不抬档，见下）",
            ),
            (
                "attached",
                evidence.attached,
                "真正进 supporting/contradicting 的条数",
            ),
            (
                "uncommitted",
                evidence.uncommitted,
                "极性为中性/未记录而两侧都不计",
            ),
            ("duplicate", evidence.duplicate, "§7.6 同源去重跳过"),
            ("anomalies", evidence.anomalies, "参与装载的异常行"),
        ] {
            out.push_str(&format!("| `{item}` | {value} | {meaning} |\n"));
        }
        out.push_str(&format!("\n{POLAR_EDGES_ONLY}\n"));
        out.push_str(&format!(
            "\n- §4.4 目标身份一致：{}\n",
            if evidence.target_identity_matches {
                "是"
            } else {
                "**否**"
            }
        ));
        out.push_str(&format!(
            "- 身份判定依据：{}\n",
            cell(&evidence.identity_note)
        ));
        out.push_str("\n§16.5 三条跨模块判据（任一条为否即压档，降档在引擎 `ceiling`）：\n\n");
        for (name, held) in [
            ("时间关系兼容", report.gate.temporal_is_compatible),
            ("目标身份一致", report.gate.target_identity_matches),
            ("关键竞争假设已评估", report.gate.competitors_are_assessed),
        ] {
            out.push_str(&format!(
                "- {name}：{}\n",
                if held { "过" } else { "**未过**" }
            ));
        }
        if report.gate.unmet.is_empty() {
            out.push_str("- 未过条目：（无）\n");
        } else {
            for criterion in &report.gate.unmet {
                out.push_str(&format!("- 未过条目：{}\n", cell(criterion)));
            }
        }

        // **M2**：症状是工具推断时，这一段必须排在假设排序之前——读者对整份报告的
        // 全部判定都建立在一个「谁给出的症状」之上，把它放到文末等于没放。
        if let Some(sniffing) = &report.symptom_sniffing {
            out.push_str("\n## 症状来源（工具嗅探，非用户申报）\n\n");
            out.push_str(&format!(
                "- 采用症状：`{}`（来源 = {}）\n",
                sniffing.selected, sniffing.source
            ));
            out.push_str(&format!("- {}\n", sniffing.cap_note));
            out.push_str("\n| 输入 | 域 | 读出 | 参与判定 | 说明 |\n");
            out.push_str("| --- | --- | --- | --- | --- |\n");
            for row in &sniffing.inputs {
                out.push_str(&format!(
                    "| {} | {} | {} | {} | {} |\n",
                    row.path,
                    row.domain,
                    yes_no(row.ok),
                    yes_no(row.used),
                    cell(&row.detail)
                ));
            }
            out.push_str(
                "\n| # | 症状 | 命中规则 | 主要指标 | 观测 | 阈值 | 质量档 | 依据产物 |\n",
            );
            out.push_str("| --- | --- | --- | --- | --- | --- | --- | --- |\n");
            for (ordinal, candidate) in sniffing.candidates.iter().enumerate() {
                out.push_str(&format!(
                    "| {} | {} | {} | {} | {:.4} | {:.4} | {} | {} |\n",
                    ordinal + 1,
                    candidate.symptom,
                    candidate.rules.join(" + "),
                    candidate.metric,
                    candidate.observed,
                    candidate.threshold,
                    candidate.confidence,
                    if candidate.sources.is_empty() {
                        "-".to_string()
                    } else {
                        candidate.sources.join("、")
                    },
                ));
            }
            out.push_str(
                "\n逐条命中依据（口径即「这个数是怎么算出来的」，没有它数字不可复核）：\n\n",
            );
            for candidate in &sniffing.candidates {
                for line in &candidate.basis {
                    out.push_str(&format!("- {}\n", line));
                }
            }
            out.push_str(
                "\n不嗅探的症状类（没报 ≠ 没有，它们需要的分母在快照产物里根本不存在）：\n\n",
            );
            for (label, why) in &sniffing.not_sniffable {
                out.push_str(&format!("- `{label}`：{why}\n"));
            }
        }

        out.push_str("\n## 假设排序\n\n");
        if report.ranking.is_empty() {
            out.push_str(
                "本轮**没有产出任何假设**：这通常意味着上下文不足或异常集合为空，\n\
                 而不是「已排除全部候选原因」。\n",
            );
        } else {
            out.push_str(
                "| 名次 | 假设 | 族 | 陈述 | 分数 | 置信 | 支持 | 反驳 | 缺失 | 验证成本 |\n",
            );
            out.push_str("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |\n");
            for line in &report.ranking {
                out.push_str(&format!(
                    "| {} | {} | {} | {} | {:.4} | {:.2} | {} | {} | {} | {} |\n",
                    line.rank,
                    cell(&line.id),
                    cell(&line.family),
                    cell(&line.statement),
                    line.score,
                    line.confidence,
                    line.supporting,
                    line.contradicting,
                    cell(&line.missing.join(" / ")),
                    line.verification_cost,
                ));
            }
            out.push_str(&format!("\n{SCORE_IS_ORDINAL}\n"));
        }

        out.push_str("\n## 验证计划\n\n");
        if report.plans.is_empty() {
            out.push_str("本轮没有可交付的验证计划（无假设，或计划构造被跳过）。\n");
        } else {
            out.push_str("| 计划 | 假设 | 方法 | 需特别授权 | 改变目标 | 授权结论 | 准入 | 判红要素 | 审计引用 |\n");
            out.push_str("| --- | --- | --- | --- | --- | --- | --- | --- | --- |\n");
            for plan in &report.plans {
                let refusals = if plan.refusals.is_empty() {
                    "（无）".to_string()
                } else {
                    plan.refusals.join(" / ")
                };
                // 三态而不是两态：「闸门没跑」既不是放行也不是拦下。把它折叠成
                // 「拦下」会让离线臂那轮从未被准入判定的计划被读成「判过且不通过」，
                // 反过来则会让一份未过闸的计划看起来与一份没判过的没区别（§21.4）。
                let verdict = match &plan.gate_note {
                    Some(note) => format!("**未运行**（{note}）"),
                    None if plan.admitted => "放行".to_string(),
                    None => "**拦下**".to_string(),
                };
                out.push_str(&format!(
                    "| {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
                    cell(&plan.id),
                    cell(&plan.hypothesis_id),
                    cell(plan.method),
                    plan.requires_special_authorization,
                    plan.mutates_target,
                    cell(plan.authorization),
                    cell(&verdict),
                    cell(&refusals),
                    plan.audit_ref
                        .as_deref()
                        .map_or("（无）".to_string(), |id| format!("`{id}`")),
                ));
                if !plan.refusals.is_empty() {
                    // 判红要素同时单独成行：表里是拼接串，成行后才能 `grep` 出
                    // 「哪个计划的哪一项拦下了」。
                    out.push_str(&format!(
                        "\n  - `{}` 判红要素：{}\n",
                        plan.id,
                        plan.refusals
                            .iter()
                            .map(|reason| format!("`{reason}`"))
                            .collect::<Vec<_>>()
                            .join(" / ")
                    ));
                }
            }
        }
        out.push_str(&format!("\n{PLANS_ARE_NOT_EXECUTED}\n"));

        out.push_str("\n## 缺口与局限\n\n");
        if report.gaps.is_empty() {
            out.push_str("（无记录缺口）\n");
        } else {
            for gap in &report.gaps {
                out.push_str(&format!("- 缺口：{gap}\n"));
            }
        }
        for limitation in &report.limitations {
            out.push_str(&format!("- 局限：{limitation}\n"));
        }

        // L4（痛点 14）：不可行动时把「缺什么才能升档」从既有字段派生成清单。
        // 纯排版投影：不新增数据、不改判定，`--json` 输出不受影响。
        // 派生逻辑与 CLI 终端摘要共用同一函数，两面措辞不可能漂移。
        let items = next_collection_checklist(report);
        if !items.is_empty() {
            out.push_str("\n## 下次采集清单\n\n");
            for item in &items {
                out.push_str(&format!("- {item}\n"));
            }
            out.push_str(&format!("\n{}\n", CHECKLIST_PROVENANCE));
        }

        out.push_str("\n## 落库\n\n");
        out.push_str(&format!("- 写入行数：{}\n", report.rows_written));

        out.push_str("\n## 置信度上限\n\n");
        out.push_str(&format!("{}\n", report.confidence_limit));
        out
    }

    fn conclusion(&self) -> Conclusion {
        let code = self.report.exit_code;
        Conclusion {
            code: code.as_i32(),
            label: code.label(),
            partial: self.report.partial,
        }
    }
}

/// L4（痛点 14）：不可行动时的「下次采集清单」派生。
///
/// 只从既有字段（`gate` 三判据 / `evidence.relations` / `plans[].gate_note` /
/// `actionable`）派生，**不新增数据、不改判定**。可行动时返回空 Vec——
/// 调用方两面（报告 markdown / CLI 终端摘要）共用本函数，措辞不可能漂移。
#[must_use]
pub fn next_collection_checklist(report: &AnalysisReport) -> Vec<String> {
    if report.actionable {
        return Vec::new();
    }
    let mut items: Vec<String> = Vec::new();
    if !report.gate.temporal_is_compatible {
        items.push(
            "**时间关系兼容未过闸**：需带时刻的连续观测——GC 日志 / JFR，或间隔 \
             ≥ 5 分钟的多份 heap dump / thread dump（单次快照只给瞬时值，无法排序因果）。"
                .to_string(),
        );
    }
    if !report.gate.target_identity_matches {
        items.push(
            "**目标身份一致未过闸**：在线侧带 `--pid <pid>` 重跑；离线侧需数据集携带 \
             JVM 身份事实（VM_METADATA 的 jvm_instance / pid / vm_version），否则结论 \
             无法钉到具体 JVM 实例"
                .to_string(),
        );
    }
    if !report.gate.competitors_are_assessed {
        items.push(
            "**关键竞争假设未评估完**：补齐「假设排序」中 `缺失` 列逐项对应的观测。".to_string(),
        );
    }
    if report.evidence.relations == 0 {
        items.push(
            "**证据关系为空**：先用 `jpa root-cause relate` 把已登记的异常/发现关联进 \
             会话；没有极性边（SUPPORTS / CONTRADICTS）就永远到不了 CONFIRMED。"
                .to_string(),
        );
    }
    if report.plans.iter().any(|plan| plan.gate_note.is_some()) {
        items.push(
            "**验证计划闸门未运行**：本轮没有目标句柄（`--pid`）；确认句柄后重跑 \
             `root-cause analyze`，闸门才会对 PASSIVE_OBSERVATION 之外的方法给出准入。"
                .to_string(),
        );
    }
    if items.is_empty() {
        items.push(
            "闸门判据均已过而结论仍不可行动：缺口在证据极性本身，需补充 \
             SUPPORTS / CONTRADICTS 关系的原始观测。"
                .to_string(),
        );
    }
    items
}

/// 清单出处免责句：与清单实体同页交付，防止被读成「工具已代为采集」。
pub const CHECKLIST_PROVENANCE: &str =
    "_清单由本轮报告的 `gate` 判据 / `evidence` 计数 / `plans.gate_note` 既有字段派生，\
     不代表工具已执行任何采集。升档判据见 JPA-04-012 §16.5。_";

/// 只有 §7.7 的极性边能抬档——这行必须与计数表同页出现，否则「contextual = 7」
/// 会被读成「有七条支持」。
const POLAR_EDGES_ONLY: &str = "上表的 `attached` 只来自 `evidence_relation` 的 **SUPPORTS / CONTRADICTS** 边（§7.7 `is_polar()`）；\
`QUALIFIES` / `CORRELATED_WITH` / `INDEPENDENT_OF` / `DUPLICATES` 计入 `contextual` 而**不计入支持**——\
把症状（异常带的证据）读成因果支持就是 §18.3 禁止的事，也是风险 **R-75** 的成因。";

/// Markdown 表格里的布尔列：「否」加粗，与本文件其余闸门表同一读法。
fn yes_no(flag: bool) -> &'static str {
    if flag {
        "是"
    } else {
        "**否**"
    }
}

/// Markdown 表格单元转义：竖线与换行会破坏表格结构。
fn cell(text: &str) -> String {
    text.replace('|', "\\|").replace('\n', " ")
}
