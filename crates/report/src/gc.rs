//! GC 分析报告的最小交付形态（P5 计划 §Stage 7.2）。
//!
//! 与 [`crate::report::memory`] 同范式：JSON 与 Markdown 共享同一份
//! [`GcAnalysisReport`]，Markdown 只负责排版。
//!
//! # 三件必交付的内容
//!
//! | 要求 | 落点 | 为什么必须在报告里 |
//! | --- | --- | --- |
//! | 不做因果断言（P5 Stage 6.2） | `## 免责声明` + `caveats` 转引 | `CrossDomainCorrelation::DISCLAIMER` 原文必须出现 |
//! | 分臂不合并（JPA-08-002） | `## 分臂指标` 段 | Serial/Parallel/G1/ZGC 词汇差异不能混着说 |
//! | 分母与统计窗口显式声明 | `## 统计窗口` 段 | 跨窗口不可直接比较；None 要写 "N/A" 不写 0 |

use serde::Serialize;

use crate::cpu::ReportFormat;
use crate::model::gc::GcAnalysisReport;
use jpa_kernel::ExitCode;

/// JSON 报告外层信封。
#[derive(Debug, Serialize)]
struct Envelope<'a> {
    kind: &'static str,
    schema_version: u8,
    analysis_version: &'static str,
    generated_at_unix_ms: Option<i64>,
    conclusion: Conclusion,
    #[serde(flatten)]
    report: &'a GcAnalysisReport,
}

/// 结论段。
#[derive(Debug, Serialize)]
struct Conclusion {
    /// 进程退出码数值（JPA-06-002 §23.1 的 0..=18）
    code: i32,
    /// 退出码标签（与 code 一一对应）
    label: &'static str,
    /// 是否部分成功
    partial: bool,
}

/// GC 报告渲染入口。
#[derive(Debug, Clone, Copy)]
pub struct GcReport<'a> {
    report: &'a GcAnalysisReport,
    generated_at_unix_ms: Option<i64>,
}

impl<'a> GcReport<'a> {
    /// 由分析产物构造（默认不带时间戳，保证同输入同输出逐字节可复现）。
    #[must_use]
    pub const fn new(report: &'a GcAnalysisReport) -> Self {
        Self {
            report,
            generated_at_unix_ms: None,
        }
    }

    /// 注入生成时刻（CLI 落盘时用；测试不注入）。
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
            kind: "jpa-gc-report",
            schema_version: 1,
            analysis_version: env!("CARGO_PKG_VERSION"),
            generated_at_unix_ms: self.generated_at_unix_ms,
            conclusion: self.conclusion(),
            report: self.report,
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
        out.push_str("# JPA GC 分析报告\n\n");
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
        out.push_str(&format!(
            "- 事件样本：{}（过滤前 {}）\n",
            report.analyzed_events, report.input_events,
        ));
        out.push_str("\n## 免责声明\n\n");
        out.push_str("- **不做因果断言**：跨域指标（同时窗 CPU / 延迟）只披露共现次数，不推断因果（P5 Stage 6.2）。\n");
        out.push_str("- **分臂不合并**：Serial/Parallel/G1/ZGC 词汇差异，任一 family 的数字只在该 family 内自洽（JPA-08-002）。\n");
        out.push_str("\n## 统计窗口\n\n");
        out.push_str(&format!(
            "- window_start_ms = {}\n",
            fmt_opt_i64(report.window_start_ms),
        ));
        out.push_str(&format!(
            "- window_end_ms = {}\n",
            fmt_opt_i64(report.window_end_ms),
        ));
        // 实际观测跨度与过滤条件是两件事：`--window-*` 未给时上面两项是 N/A，
        // 但分母仍然存在（报告不能只写一屏 N/A 就说“没有窗口”）。
        out.push_str(&format!(
            "- observed_start_ms = {}\n",
            fmt_opt_i64(report.observed_start_ms),
        ));
        out.push_str(&format!(
            "- observed_end_ms = {}\n",
            fmt_opt_i64(report.observed_end_ms),
        ));
        out.push_str(&format!(
            "- observed_span_ms = {}\n",
            fmt_opt_i64(report.observed_span_ms()),
        ));
        out.push_str("\n## 分臂指标\n\n");
        if report.arms.is_empty() {
            out.push_str("_（无 GC 事件 / 全部落在窗外）_\n");
        } else {
            out.push_str("| family | events | gc | pauses | alloc B/s | promote B/s | occ avg | occ p95 | occ max | STW ms | avg pause ms | max pause ms | overhead | freq /s | reclaim MB | reclaim ratio |\n");
            out.push_str("| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n");
            for a in &report.arms {
                // 回收总量只在有堆观测点时出数：`ratio_count == 0` 时 0 字节的
                // 含义是「没观测到」，不能当成「回收为零」。
                let reclaim_total_mb = a
                    .avg_reclaimed_bytes
                    .map(|_| a.reclaimed_total_bytes as f64 / 1_048_576.0);
                out.push_str(&format!(
                    "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {:.3} | {} | {} | {} | {} | {} | {} |\n",
                    a.family,
                    a.event_count,
                    a.gc_cycles,
                    a.stw_events,
                    fmt_opt_f64(a.allocation_rate_bps),
                    fmt_opt_f64(a.promotion_rate_bps),
                    fmt_opt_f64(a.occupancy_avg),
                    fmt_opt_f64(a.occupancy_p95),
                    fmt_opt_f64(a.occupancy_max),
                    // STW 两个数固定三位小数：与回收量/频率同口径，也为三入口
                    // 对账提供一个可稳定解析的文本形式。
                    a.stw_total_ms,
                    fmt_opt_f64(a.avg_pause_ms),
                    fmt_opt_f64(a.max_pause_ms),
                    fmt_opt_f64(a.overhead),
                    fmt_opt_f64(a.frequency_per_sec),
                    fmt_opt_f64(reclaim_total_mb),
                    fmt_opt_f64(a.avg_reclaim_ratio),
                ));
            }
            out.push_str("\n### Cause 分布（按 family）\n\n");
            for a in &report.arms {
                if a.cause_counts.is_empty() {
                    continue;
                }
                out.push_str(&format!("- **{}**：", a.family));
                let parts: Vec<String> = a
                    .cause_counts
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect();
                out.push_str(&parts.join(", "));
                out.push('\n');
            }
        }
        out.push_str("\n## 口径注意事项\n\n");
        for c in &report.caveats {
            out.push_str(&format!("- {c}\n"));
        }
        out
    }

    fn conclusion(&self) -> Conclusion {
        let code = self.report.exit_code;
        Conclusion {
            code: code.as_i32(),
            label: code.label(),
            partial: code == ExitCode::PartialSuccess,
        }
    }
}

fn fmt_opt_i64(v: Option<i64>) -> String {
    v.map_or_else(|| "N/A".to_string(), |x| x.to_string())
}

fn fmt_opt_f64(v: Option<f64>) -> String {
    v.map_or_else(|| "N/A".to_string(), |x| format!("{:.3}", x))
}
