//! 性能异常侧的报告节（计划 §Stage 8，WP-P8-003~007 的交付面）。
//!
//! 与 [`crate::report::monitoring`] 同范式：JSON 与 Markdown 共享同一份 service 产物，
//! 本层只排版、**不做判定、不补数据**——检出数、未评估域、基线可用性、置信度上限
//! 全部来自 [`crate::diagnosis_service`]。在这里比较字段得出结论，就等于给同一份
//! 数据开第二个真相。
//!
//! # 四件必交付的内容（`JPA-04-011 §30` + 计划 §Stage 8）
//!
//! | 要求 | 落点 | 为什么必须在报告里 |
//! | --- | --- | --- |
//! | 三条免责段前置 | `## 免责声明`（排在任何计数之前） | 与监控侧同一份出处（`MonitorService::disclaimers`） |
//! | 降级可见（§21.4） | `## 未评估的域` + `## 未接线的信号位` | 「没报异常」与「压根没查」必须能被读成两件事 |
//! | 阈值出处可证伪（**R-77**） | `## 静态阈值出处` | 阈值若在评测集上调过，高精度就是假的；出处清单是唯一反证面 |
//! | 结论上限 | `## 置信度上限` + `conclusion.partial` | NOT_COMPARABLE 拦下、空样本、部分落库都不得伪装完整 |

use serde::Serialize;
use serde_json::Value;

use crate::cpu::ReportFormat;
use crate::model::diagnosis::{AnomalyExplanation, BaselineBoard, DetectReport};
use crate::model::monitor::MONITOR_DISCLAIMERS;
use jpa_kernel::ExitCode;

/// JSON 报告外层信封（三条异常侧子命令共用一种 `kind`）。
#[derive(Debug, Serialize)]
struct Envelope {
    kind: &'static str,
    schema_version: u8,
    analysis_version: &'static str,
    generated_at_unix_ms: Option<i64>,
    /// 触发本报告的子命令：`detect` / `baseline` / `explain`。
    command: &'static str,
    conclusion: Conclusion,
    /// 具体报告体（已自带 disclaimers / counts / confidence_limit 等全部字段）。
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

/// 被排版的报告体（三选一）。
#[derive(Debug)]
enum Body<'a> {
    Detect(&'a DetectReport),
    Baselines(&'a BaselineBoard),
    Explain(&'a AnomalyExplanation),
}

impl Body<'_> {
    fn command(&self) -> &'static str {
        match self {
            Body::Detect(_) => "detect",
            Body::Baselines(_) => "baseline",
            Body::Explain(_) => "explain",
        }
    }

    fn disclaimers(&self) -> Vec<String> {
        match self {
            Body::Detect(report) => report.disclaimers.clone(),
            Body::Baselines(board) => board.disclaimers.clone(),
            // 解释链体本身不带免责段：它是上两体的下钻，取同一份静态出处。
            Body::Explain(_) => MONITOR_DISCLAIMERS
                .iter()
                .map(|line| (*line).to_string())
                .collect(),
        }
    }

    fn confidence_limit(&self) -> &str {
        match self {
            Body::Detect(report) => &report.confidence_limit,
            Body::Baselines(board) => &board.confidence_limit,
            // 解释链不重新判定，因此上限是成文口径而不是数据派生量。
            Body::Explain(_) => EXPLAIN_LIMIT,
        }
    }

    fn partial(&self) -> bool {
        match self {
            Body::Detect(report) => report.partial,
            Body::Baselines(board) => board.partial,
            // 解释链缺运行行 = 不可重算 = 部分结果。
            Body::Explain(explanation) => explanation.run.is_none(),
        }
    }

    fn exit_code(&self) -> ExitCode {
        match self {
            Body::Detect(report) => report.exit_code,
            Body::Baselines(board) => board.exit_code,
            Body::Explain(explanation) => {
                if explanation.run.is_none() {
                    ExitCode::PartialSuccess
                } else {
                    ExitCode::Success
                }
            }
        }
    }
}

/// 解释链的结论上限（本层唯一的成文口径，随 `Explain` 体一起交付）。
const EXPLAIN_LIMIT: &str = "解释链只回查已落库的证据关系行与运行行：它不重新判定，\
                             因此不能把「证据齐全」读成「异常一定成立」——判定只在检测那一轮做过。";

/// 性能异常报告渲染入口。
#[derive(Debug)]
pub struct AnomalyReport<'a> {
    body: Body<'a>,
    generated_at_unix_ms: Option<i64>,
}

impl<'a> AnomalyReport<'a> {
    /// 由 `jpa anomaly detect` 产物构造。
    #[must_use]
    pub const fn for_detect(report: &'a DetectReport) -> Self {
        Self {
            body: Body::Detect(report),
            generated_at_unix_ms: None,
        }
    }

    /// 由 `jpa anomaly baseline` 产物构造。
    #[must_use]
    pub const fn for_baselines(board: &'a BaselineBoard) -> Self {
        Self {
            body: Body::Baselines(board),
            generated_at_unix_ms: None,
        }
    }

    /// 由 `jpa anomaly explain` 产物构造。
    #[must_use]
    pub const fn for_explanation(explanation: &'a AnomalyExplanation) -> Self {
        Self {
            body: Body::Explain(explanation),
            generated_at_unix_ms: None,
        }
    }

    /// 注入生成时刻（CLI 落盘时用；测试不注入，保证同输入同输出逐字节可复现）。
    #[must_use]
    pub const fn generated_at(mut self, millis: Option<i64>) -> Self {
        self.generated_at_unix_ms = millis;
        self
    }

    /// 本报告应导致的进程退出码（与 JSON 信封的 `conclusion.code` **同源**）。
    ///
    /// 不开这个口子，入口层就得自己比较「有没有运行行」/「看板是否 partial」来定码——
    /// 那是把判定搬出 service 层，两个入口会漂出两套码（DoD1 反例）。
    #[must_use]
    pub fn exit_code(&self) -> ExitCode {
        self.body.exit_code()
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
        let report = match &self.body {
            Body::Detect(report) => serde_json::to_value(report).expect("检测报告字段都可序列化"),
            Body::Baselines(board) => serde_json::to_value(board).expect("基线看板字段都可序列化"),
            Body::Explain(explanation) => {
                serde_json::to_value(explanation).expect("解释链字段都可序列化")
            }
        };
        let envelope = Envelope {
            kind: "jpa-anomaly-report",
            schema_version: 1,
            analysis_version: env!("CARGO_PKG_VERSION"),
            generated_at_unix_ms: self.generated_at_unix_ms,
            command: self.body.command(),
            conclusion: self.conclusion(),
            report,
        };
        let value = serde_json::to_value(&envelope).expect("报告字段都可序列化");
        let mut text = serde_json::to_string_pretty(&value).expect("序列化不落盘失败");
        text.push('\n');
        text
    }

    /// Markdown 形态。
    #[must_use]
    pub fn markdown(&self) -> String {
        let conclusion = self.conclusion();
        let mut out = String::new();
        out.push_str(&format!(
            "# JPA 性能异常报告（`{}`）\n\n",
            self.body.command()
        ));
        out.push_str(&format!(
            "- 结论：**{}** (exit_code = {}, {})\n",
            conclusion.label,
            conclusion.code,
            if conclusion.partial {
                "部分结果"
            } else {
                "完整"
            },
        ));
        out.push_str("\n## 免责声明\n\n");
        for line in self.body.disclaimers() {
            out.push_str(&format!("- {line}\n"));
        }
        match &self.body {
            Body::Detect(report) => self.detect_sections(&mut out, report),
            Body::Baselines(board) => self.baseline_sections(&mut out, board),
            Body::Explain(explanation) => self.explain_sections(&mut out, explanation),
        }
        out.push_str("\n## 置信度上限\n\n");
        out.push_str(&format!("{}\n", self.body.confidence_limit()));
        out
    }

    fn conclusion(&self) -> Conclusion {
        let code = self.body.exit_code();
        Conclusion {
            code: code.as_i32(),
            label: code.label(),
            partial: self.body.partial(),
        }
    }

    fn detect_sections(&self, out: &mut String, report: &DetectReport) {
        out.push_str("\n## 运行结论\n\n");
        out.push_str(&format!("- 运行 ID：`{}`\n", report.run_id));
        out.push_str(&format!("- 数据集：`{}`\n", report.dataset_id));
        out.push_str(&format!("- 可比性档：`{}`\n", report.comparability));
        out.push_str(&format!(
            "- 硬门：{}\n",
            if report.blocked {
                "**NOT_COMPARABLE 拦下**（未产出任何回归类结论）"
            } else {
                "未触发"
            },
        ));
        out.push_str(&format!("- 检出异常：{} 条\n", report.detections));
        out.push_str(&format!("- 参与判定的观测点：{} 个\n", report.sample_count));
        out.push_str(&format!("- 落库行数：{}\n", report.rows_written));
        out.push_str(&format!(
            "- 是否可读成「干净」：{}\n",
            if report.reads_as_clean {
                "可以（域齐、有样本、未被拦）"
            } else {
                "**不可以**"
            },
        ));

        out.push_str("\n## 未评估的域\n\n");
        if report.not_evaluated.is_empty() {
            out.push_str("（无：本轮所有受检域都完成了判定）\n");
        } else {
            out.push_str("| 域 | 未评估原因 |\n| --- | --- |\n");
            for (domain, reason) in &report.not_evaluated {
                out.push_str(&format!("| {} | {} |\n", cell(domain), cell(reason)));
            }
        }

        out.push_str("\n## 未接线的信号位\n\n");
        if report.unwired_slots.is_empty() {
            out.push_str("（无：11 个信号位全部绑定了指标）\n");
        } else {
            // 逐条成行而不是并成一句：这些槽名要能被 `grep` 出来当补采清单。
            for slot in &report.unwired_slots {
                out.push_str(&format!(
                    "- `{slot}`：未绑定指标，该域结论上限为「未评估」\n"
                ));
            }
        }
    }

    fn baseline_sections(&self, out: &mut String, board: &BaselineBoard) {
        out.push_str("\n## 基线清单\n\n");
        out.push_str(&format!("- 目标：`{}`\n", board.target_id));
        out.push_str(&format!(
            "- 最小样本数下界（策略出处）：{}\n",
            board.rows.first().map_or_else(
                || "（无基线行，取不到）".to_string(),
                |row| row.min_samples.to_string(),
            )
        ));
        if board.rows.is_empty() {
            out.push_str("\n本目标下**没有任何基线行**：统计臂与趋势臂因此不可用。\n");
        } else {
            out.push_str("\n| 基线 | 指标 | 种类 | 负载档 | 样本 | 中位数 | 质量 | 可定界 | 隔离窗 | 结论上限 |\n");
            out.push_str("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |\n");
            for row in &board.rows {
                out.push_str(&format!(
                    "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
                    cell(&row.id),
                    cell(&row.metric_id),
                    cell(row.kind),
                    cell(&row.workload_class),
                    row.sample_count,
                    cell(&row.median),
                    cell(row.quality),
                    row.can_bound,
                    row.isolated_windows,
                    cell(&row.limit),
                ));
            }
            out.push_str("\n| 基线 | 环境指纹 | 负载指纹 | 计算口径 |\n");
            out.push_str("| --- | --- | --- | --- |\n");
            for row in &board.rows {
                out.push_str(&format!(
                    "| {} | {} | {} | {} |\n",
                    cell(&row.id),
                    cell(&row.environment_fingerprint),
                    cell(&row.workload_fingerprint),
                    cell(&row.recipe),
                ));
            }
        }
        threshold_provenance_section(out, &board.provenance);
    }

    fn explain_sections(&self, out: &mut String, explanation: &AnomalyExplanation) {
        let anomaly = &explanation.anomaly;
        out.push_str("\n## 异常本体\n\n");
        out.push_str(&format!("- 异常 ID：`{}`\n", anomaly.id));
        out.push_str(&format!(
            "- 类型：`{}`\n",
            cell(anomaly.anomaly_type.label())
        ));
        out.push_str(&format!(
            // 实体类型无规范词表（`EntityType` 只有 Debug），取类型名而不是自造标签。
            "- 目标：`{:?}`/`{}`\n",
            anomaly.target.entity_type,
            cell(&anomaly.target.entity_id)
        ));
        out.push_str(&format!("- 观测值：{}\n", anomaly.observed));
        out.push_str(&format!(
            "- 期望区间：{}（来源 `{}`）\n",
            expected_range(anomaly),
            cell(anomaly.expected.source.label())
        ));
        out.push_str(&format!(
            "- 偏离：{} ‰，严重度 `{}`，置信度档 `{}`\n",
            anomaly.deviation_permille,
            cell(anomaly.severity.label()),
            cell(anomaly.comparability.label())
        ));
        out.push_str(&format!(
            "- 生命周期：`{}`，检测器版本 `{}`\n",
            cell(anomaly.lifecycle.state.label()),
            cell(&anomaly.detector_version)
        ));

        out.push_str("\n## 支撑证据\n\n");
        if explanation.evidence.is_empty() {
            out.push_str(
                "（无关系行）§20 要求「至少一条证据」，因此这一条要么来自未落 `--persist` \n\
                 的运行，要么是一次数据完整性事故——两者都不得被读成「该异常无据」。\n",
            );
        } else {
            out.push_str("| 证据行 | 类型 | 来源 | 原始引用 | 质量 |\n");
            out.push_str("| --- | --- | --- | --- | --- |\n");
            for evidence in &explanation.evidence {
                out.push_str(&format!(
                    "| {} | {} | {} | {} | {} |\n",
                    cell(&evidence.id),
                    cell(&evidence.evidence_type),
                    cell(&evidence.source_id),
                    cell(&evidence.evidence_ref),
                    cell(evidence.quality.label()),
                ));
            }
        }

        out.push_str("\n## 重算依据（检测运行行）\n\n");
        match &explanation.run {
            Some(run) => {
                out.push_str(&format!("- 运行 ID：`{}`\n", run.id));
                out.push_str(&format!("- 检测器：`{}`\n", cell(&run.detector_type)));
                out.push_str(&format!(
                    "- 规则版本：{}，模型版本：{}\n",
                    run.rule_version
                        .as_deref()
                        .map_or("（无）".to_string(), |value| format!("`{value}`")),
                    run.model_version
                        .as_deref()
                        .map_or("（无：本轮未用统计模型）".to_string(), |value| format!(
                            "`{value}`"
                        )),
                ));
                out.push_str(&format!(
                    "- 候选 {} / 定级 {} / 抑制 {}（抑制率 {} ‰）\n",
                    run.candidate_count,
                    run.anomaly_count,
                    run.suppressed_count,
                    run.suppression_permille()
                ));
            }
            None => out.push_str(
                "**找不到窗口能包住本异常的检测运行行**：§24.5「检测结果必须可重算」\n\
                 当场不成立，本报告因此是部分结果（exit_code = 17 / PARTIAL_SUCCESS）。\n",
            ),
        }
    }
}

/// 阈值出处小节（**R-77** 的反证面；基线节与检测报告共用）。
fn threshold_provenance_section(out: &mut String, provenance: &[(&'static str, &'static str)]) {
    out.push_str("\n## 静态阈值出处\n\n");
    out.push_str("| 阈值 | 出处 |\n| --- | --- |\n");
    for (name, source) in provenance {
        out.push_str(&format!("| {} | {} |\n", cell(name), cell(source)));
    }
    out.push_str(
        "\n上表逐项来自 `JPA-04-011 §8` 的常量出处清单（`ThresholdPolicy::provenance()`），\n\
         **不在评测集上调参**（**R-77**）：调过的阈值会让误报率被系统性低估。\n",
    );
}

/// 期望区间的文本形：两侧都可能无界，`Absent` 写成「无界」而不是 0。
fn expected_range(anomaly: &jpa_domain::anomaly::PerformanceAnomaly) -> String {
    let bound = |value: &jpa_domain::quality::Presence<f64>| match value {
        jpa_domain::quality::Presence::Measured(number) => number.to_string(),
        jpa_domain::quality::Presence::Absent(_) => "无界".to_string(),
    };
    format!(
        "{} ~ {}",
        bound(&anomaly.expected.low),
        bound(&anomaly.expected.high)
    )
}

/// Markdown 表格单元转义：竖线与换行会破坏表格结构。
fn cell(text: &str) -> String {
    text.replace('|', "\\|").replace('\n', " ")
}
