//! 在线诊断报告的交付形态（计划 §Stage 9.2 剩余节）。
//!
//! 与 [`crate::report::monitoring`] 同范式：JSON 与 Markdown 共享同一份 service 报告，
//! 本层只排版、**不做判定、不补数据**——准入结论、拒因、审计引用 ID 全部来自
//! [`crate::model::diagnostic::DiagnoseReport`]，在这里比较字段得出结论就等于开第二个真相。
//!
//! # 三件必交付的内容（§Stage 9.1 / §9.2 原文）
//!
//! | 要求 | 落点 | 为什么必须在报告里 |
//! | --- | --- | --- |
//! | 三条免责段前置 | `## 免责声明` 段（排在任何计数之前） | 与 monitor 同源一份真相（[`MonitorService::disclaimers`]） |
//! | 未授权/超预算非零退出码 + 审计引用 ID | `conclusion.code` + `## 安全闸门` 段的 `audit_ref` | 计划硬要求：拒绝也必须可回查，不是抛错逃逸 |
//! | Partial Result 与 `confidence_limit` | `## 安全闸门` 段 + `conclusion.partial` | 放行但未跑真机采集臂、拒绝未下发任何动作，都不得伪装完整 |

use serde::Serialize;
use serde_json::Value;

use crate::cpu::ReportFormat;
use crate::model::diagnostic::DiagnoseReport;
use jpa_kernel::ExitCode;

/// JSON 报告外层信封（六命令共用一种 `kind`）。
#[derive(Debug, Serialize)]
struct Envelope {
    kind: &'static str,
    schema_version: u8,
    analysis_version: &'static str,
    generated_at_unix_ms: Option<i64>,
    /// 触发本报告的诊断子命令：`thread-dump` / `heap-dump` / `jfr-start` / `jfr-stop` /
    /// `method-trace` / `cancel`。
    command: &'static str,
    conclusion: Conclusion,
    /// 具体报告体（已自带 disclaimers / pid / refusals / audit_ref 等全部字段）。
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

/// 在线诊断报告渲染入口。
#[derive(Debug)]
pub struct DiagnosticReport<'a> {
    report: &'a DiagnoseReport,
    generated_at_unix_ms: Option<i64>,
}

impl<'a> DiagnosticReport<'a> {
    /// 由 `jpa diagnose *` 产物构造。
    #[must_use]
    pub const fn new(report: &'a DiagnoseReport) -> Self {
        Self {
            report,
            generated_at_unix_ms: None,
        }
    }

    /// 注入生成时刻（CLI 落盘时用；测试不注入，保证同输入同输出逐字节可复现）。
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
            kind: "jpa-diagnostic-report",
            schema_version: 1,
            analysis_version: env!("CARGO_PKG_VERSION"),
            generated_at_unix_ms: self.generated_at_unix_ms,
            command: self.report.operation,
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
        let conclusion = self.conclusion();
        let report = self.report;
        let mut out = String::new();
        out.push_str("# JPA 在线诊断报告\n\n");
        out.push_str(&format!("- 子命令：`{}`\n", report.operation));
        out.push_str(&format!(
            "- 结论：**{}** (exit_code = {}, {})\n",
            conclusion.label,
            conclusion.code,
            if conclusion.partial {
                "部分成功"
            } else {
                "完全"
            },
        ));
        out.push_str("\n## 免责声明\n\n");
        // 三条免责段：顺序由 service 报告给出，这里逐条前置到任何计数之前。
        for line in &report.disclaimers {
            out.push_str(&format!("- {line}\n"));
        }
        out.push_str("\n## 安全闸门\n\n");
        out.push_str(&format!("- 目标 PID = {}\n", report.pid));
        out.push_str(&format!("- 能力 = {}\n", report.capability));
        out.push_str(&format!("- 影响档 = {}\n", report.impact_severity));
        out.push_str(&format!(
            "- 准入：{}\n",
            if report.admitted {
                "八要素全过"
            } else {
                "被拦下（未下发任何诊断动作）"
            },
        ));
        if report.refusals.is_empty() {
            out.push_str("- 判红要素：（无）\n");
        } else {
            out.push_str(&format!("- 判红要素：{}\n", report.refusals.join(" / ")));
        }
        out.push_str(&format!(
            "- 审计引用 ID：{}\n",
            report
                .audit_ref
                .clone()
                .unwrap_or_else(|| "（无）".to_string()),
        ));
        out.push_str(&format!(
            "- 决策链引用 ID：{}\n",
            report
                .decision_ref
                .clone()
                .unwrap_or_else(|| "（无）".to_string()),
        ));
        out.push_str(&format!(
            "- 审计序号：{}\n",
            report
                .audit_sequence
                .map_or_else(|| "（无）".to_string(), |seq| seq.to_string()),
        ));
        out.push_str(&format!("- 置信度上限：{}\n", report.confidence_limit));
        out
    }

    fn conclusion(&self) -> Conclusion {
        let code: ExitCode = self.report.exit_code;
        Conclusion {
            code: code.as_i32(),
            label: code.label(),
            partial: self.report.partial,
        }
    }
}
