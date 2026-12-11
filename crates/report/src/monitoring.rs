//! 在线监控报告的交付形态（计划 §Stage 9.2）。
//!
//! 与 [`crate::report::gc`] 同范式：JSON 与 Markdown 共享同一份 service 报告，本层只排版、
//! **不做判定、不补数据**（数字全部来自
//! [`crate::monitor_service`] 的三个 `Monitor*Report`）。
//!
//! # 三件必交付的内容（§Stage 9.2 原文）
//!
//! | 要求 | 落点 | 为什么必须在报告里 |
//! | --- | --- | --- |
//! | 三条免责段前置 | `## 免责声明` 段（排在任何计数之前） | 单次快照不断言趋势 / 未测 JDK 臂不代表兼容 / 开销画像仅对本机本负载成立 |
//! | Partial Result 与 `confidence_limit` | `## 采集口径` 段 + `conclusion.partial` | 丢弃或轮次未采满必须显式降级，不伪装完整 |
//! | JSON 与 Markdown 语义一致 | 同一 `report` 体 flatten 进信封 | 两个出口读同一真相，不可能一个漏字段 |

use serde::Serialize;
use serde_json::Value;

use crate::cpu::ReportFormat;
use crate::model::monitor::{MonitorSampleReport, MonitorSeriesReport, MonitorWatchReport};
use jpa_kernel::ExitCode;

/// JSON 报告外层信封（三份监控报告共用一种 `kind`）。
#[derive(Debug, Serialize)]
struct Envelope {
    kind: &'static str,
    schema_version: u8,
    analysis_version: &'static str,
    generated_at_unix_ms: Option<i64>,
    /// 触发本报告的监控子命令：`sample` / `watch` / `series`。
    command: &'static str,
    conclusion: Conclusion,
    /// 具体报告体（已自带 disclaimers / pid / counts / exit_code 等全部字段）。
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

/// 被排版的监控报告体（三选一）。
#[derive(Debug)]
enum Body<'a> {
    Sample(&'a MonitorSampleReport),
    Watch(&'a MonitorWatchReport),
    Series(&'a MonitorSeriesReport),
}

/// 在线监控报告渲染入口。
#[derive(Debug)]
pub struct MonitorReport<'a> {
    body: Body<'a>,
    generated_at_unix_ms: Option<i64>,
}

impl<'a> MonitorReport<'a> {
    /// 由 `jpa monitor sample` 产物构造。
    #[must_use]
    pub const fn sample(report: &'a MonitorSampleReport) -> Self {
        Self {
            body: Body::Sample(report),
            generated_at_unix_ms: None,
        }
    }

    /// 由 `jpa monitor watch` 产物构造。
    #[must_use]
    pub const fn watch(report: &'a MonitorWatchReport) -> Self {
        Self {
            body: Body::Watch(report),
            generated_at_unix_ms: None,
        }
    }

    /// 由 `jpa monitor series` 产物构造。
    #[must_use]
    pub const fn series(report: &'a MonitorSeriesReport) -> Self {
        Self {
            body: Body::Series(report),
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
            kind: "jpa-monitor-report",
            schema_version: 1,
            analysis_version: env!("CARGO_PKG_VERSION"),
            generated_at_unix_ms: self.generated_at_unix_ms,
            command: self.command(),
            conclusion: self.conclusion(),
            report: self.report_value(),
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
        out.push_str("# JPA 在线监控报告\n\n");
        out.push_str(&format!("- 子命令：`{}`\n", self.command()));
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
        for line in self.disclaimers() {
            out.push_str(&format!("- {line}\n"));
        }
        out.push_str("\n## 采集口径\n\n");
        out.push_str(&format!("- 目标 PID = {}\n", self.pid()));
        out.push_str(&format!("- 完成轮次 = {}{}\n", self.rounds_polled(), {
            let requested = self.rounds_requested();
            if requested > 0 {
                format!("（请求 {requested}）")
            } else {
                String::new()
            }
        }));
        out.push_str(&format!("- 采到点数 = {}\n", self.point_count()));
        out.push_str(&format!(
            "- 丢弃：采样点 {} / 桥侧事件 {} / 拒绝帧 {}\n",
            self.dropped_points(),
            self.dropped_events(),
            self.dropped_frames(),
        ));
        out.push_str(&format!("- 置信度上限：{}\n", self.confidence_limit()));
        match &self.body {
            Body::Sample(report) => {
                out.push_str("\n## 采样点\n\n");
                if report.points.is_empty() {
                    out.push_str("_（本轮未产出任何点——快照不伪造数值）_\n");
                } else {
                    out.push_str("| 指标 | 时刻(ms) | 值 | 质量 |\n");
                    out.push_str("| :--- | ---: | :--- | :--- |\n");
                    for point in &report.points {
                        out.push_str(&format!(
                            "| {} | {} | {} | {:?} |\n",
                            serde_json::to_string(&point.metric_id).unwrap_or_default(),
                            point
                                .timestamp
                                .unix_millis()
                                .map_or_else(|| "N/A".to_string(), |ms| ms.to_string(),),
                            serde_json::to_string(&point.value).unwrap_or_default(),
                            point.quality,
                        ));
                    }
                }
            }
            Body::Watch(_) => {
                out.push_str("\n_（watch 只给汇总计数，不回抄全量点）_\n");
            }
            Body::Series(report) => {
                out.push_str("\n## 时间序列\n\n");
                if report.series.is_empty() {
                    out.push_str("_（本轮未聚出任何曲线）_\n");
                } else {
                    for row in &report.series {
                        out.push_str(&format!(
                            "\n### {}\n\n",
                            serde_json::to_string(&row.metric).unwrap_or_default()
                        ));
                        out.push_str("| 时刻(ms) | 值 | 质量 |\n");
                        out.push_str("| ---: | :--- | :--- |\n");
                        for sample in &row.samples {
                            out.push_str(&format!(
                                "| {} | {} | {} |\n",
                                sample
                                    .timestamp_ms
                                    .map_or_else(|| "N/A".to_string(), |ms| ms.to_string(),),
                                serde_json::to_string(&sample.value).unwrap_or_default(),
                                sample.quality,
                            ));
                        }
                    }
                }
            }
        }
        out
    }

    fn command(&self) -> &'static str {
        match &self.body {
            Body::Sample(_) => "sample",
            Body::Watch(_) => "watch",
            Body::Series(_) => "series",
        }
    }

    fn report_value(&self) -> Value {
        let value = match &self.body {
            Body::Sample(report) => serde_json::to_value(report),
            Body::Watch(report) => serde_json::to_value(report),
            Body::Series(report) => serde_json::to_value(report),
        };
        value.expect("监控报告字段都可序列化")
    }

    fn disclaimers(&self) -> &[String] {
        match &self.body {
            Body::Sample(report) => &report.disclaimers,
            Body::Watch(report) => &report.disclaimers,
            Body::Series(report) => &report.disclaimers,
        }
    }

    fn pid(&self) -> u32 {
        match &self.body {
            Body::Sample(report) => report.pid,
            Body::Watch(report) => report.pid,
            Body::Series(report) => report.pid,
        }
    }

    fn rounds_polled(&self) -> usize {
        match &self.body {
            Body::Sample(report) => report.rounds_polled,
            Body::Watch(report) => report.rounds_polled,
            Body::Series(report) => report.rounds_polled,
        }
    }

    /// `sample` 无「请求轮次」字段（恒为单轮），返回 0 让 Markdown 省略括号段。
    fn rounds_requested(&self) -> usize {
        match &self.body {
            Body::Sample(_) => 0,
            Body::Watch(report) => report.rounds_requested,
            Body::Series(report) => report.rounds_requested,
        }
    }

    fn point_count(&self) -> usize {
        match &self.body {
            Body::Sample(report) => report.point_count,
            Body::Watch(report) => report.point_count,
            Body::Series(report) => report.point_count,
        }
    }

    fn dropped_points(&self) -> u64 {
        match &self.body {
            Body::Sample(report) => report.dropped_points,
            Body::Watch(report) => report.dropped_points,
            Body::Series(report) => report.dropped_points,
        }
    }

    fn dropped_events(&self) -> u64 {
        match &self.body {
            Body::Sample(report) => report.dropped_events,
            Body::Watch(report) => report.dropped_events,
            Body::Series(report) => report.dropped_events,
        }
    }

    fn dropped_frames(&self) -> u64 {
        match &self.body {
            Body::Sample(report) => report.dropped_frames,
            Body::Watch(report) => report.dropped_frames,
            Body::Series(report) => report.dropped_frames,
        }
    }

    fn confidence_limit(&self) -> &str {
        match &self.body {
            Body::Sample(report) => &report.confidence_limit,
            Body::Watch(report) => &report.confidence_limit,
            Body::Series(report) => &report.confidence_limit,
        }
    }

    fn exit_code(&self) -> ExitCode {
        match &self.body {
            Body::Sample(report) => report.exit_code,
            Body::Watch(report) => report.exit_code,
            Body::Series(report) => report.exit_code,
        }
    }

    fn partial(&self) -> bool {
        match &self.body {
            Body::Sample(report) => report.partial,
            Body::Watch(report) => report.partial,
            Body::Series(report) => report.partial,
        }
    }

    fn conclusion(&self) -> Conclusion {
        let code = self.exit_code();
        Conclusion {
            code: code.as_i32(),
            label: code.label(),
            partial: self.partial(),
        }
    }
}
