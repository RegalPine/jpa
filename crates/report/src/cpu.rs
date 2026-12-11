//! CPU 分析报告的最小交付形态（计划 §6.2）。
//!
//! 两种格式共享同一份 [`CpuAnalysisReport`]，因此**不可能**出现「JSON 里有差分而 Markdown
//! 里没有」这类分叉：Markdown 只是把同一批字段排给人看。
//!
//! # 四件必交付的内容（计划 §6.2 逐条对应）
//!
//! | 要求 | 落点 | 为什么必须在报告里 |
//! | --- | --- | --- |
//! | §9.4 口径注意事项原文 | `## 口径注意事项`，逐字取 [`ProfileMetric::caveat()`] | 转引而不是重写，才不会被后来的编辑改掉语义 |
//! | 来源追溯 | `## 来源追溯` | 读者要能追到「哪张表、哪个数据集、有没有推断」 |
//! | Partial Result 声明 | `## 完整性与置信度` | 部分结果伪装成完整结果是 §4.3 禁止的能力虚报 |
//! | 质量摘要 | `## 质量摘要` | 数字可信度是报告的一部分，不是另一个命令的产物 |
//!
//! [`ProfileMetric::caveat()`]: jpa_domain::profile::ProfileMetric::caveat

use serde::Serialize;

use crate::model::cpu::{CpuAnalysisReport, FlameSummary, QualityBlock};

/// 报告格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportFormat {
    /// 机器可读：与 `--json` 同一份字段口径，供下游脚本与 P5 的报告聚合复用
    Json,
    /// 人读：Markdown，可直接进评审记录与交付附件
    Markdown,
}

impl ReportFormat {
    /// 全部取值（CLI 的错误提示与测试共用，避免两处清单漂移）。
    pub const ALL: [ReportFormat; 2] = [ReportFormat::Json, ReportFormat::Markdown];

    /// 解析用户写法。`markdown` 与 `md` 都收，因为交付场景两种都有人打。
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "json" => Some(Self::Json),
            "md" | "markdown" => Some(Self::Markdown),
            _ => None,
        }
    }

    /// 落盘用的扩展名（`--out` 未给目录时由格式派生，不让调用方猜）。
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Markdown => "md",
        }
    }

    /// 错误提示里的取值清单。
    #[must_use]
    pub const fn admitted_labels() -> &'static str {
        "json|md|markdown"
    }
}

/// JSON 报告的外层信封。
///
/// 只加信封字段，正文整体就是 `CpuAnalysisReport` 本身——把字段抄一遍就会有两份真相。
#[derive(Debug, Serialize)]
struct Envelope<'a> {
    /// 文档类型标签（下游据此分派，而不是靠猜字段名）
    kind: &'static str,
    /// 信封结构版本；字段增删才递增
    schema_version: u8,
    /// 产出本报告的 crate 版本（与火焰图导出物里的 `analysis_version` 同源）
    analysis_version: &'static str,
    /// 生成时刻（epoch 毫秒）；`None` = 调用方未注入时钟（测试与可复现导出走这条）
    generated_at_unix_ms: Option<i64>,
    /// 结论三件套：退出码 + 标签 + 是否部分成功
    conclusion: Conclusion,
    /// 完整分析产物
    #[serde(flatten)]
    report: &'a CpuAnalysisReport,
}

/// 结论段（人读与机器读同一判据：都来自 [`CpuAnalysisReport::exit_code`]）。
#[derive(Debug, Serialize)]
struct Conclusion {
    /// 进程退出码数值
    code: i32,
    /// 退出码标签
    label: &'static str,
    /// 下一步建议（kernel 侧 `guidance()`，不在这里复写）
    guidance: &'static str,
    /// 是否部分成功
    partial: bool,
}

/// 一份 CPU 报告的渲染入口（不持有状态，只做排版）。
#[derive(Debug, Clone, Copy)]
pub struct CpuReport<'a> {
    report: &'a CpuAnalysisReport,
    /// 生成时刻；`None` 时 JSON 里也是 `null`，不拿假时间冒充
    generated_at_unix_ms: Option<i64>,
}

impl<'a> CpuReport<'a> {
    /// 由分析产物构造（默认不带时间戳，保证同输入同输出逐字节可复现）。
    #[must_use]
    pub const fn new(report: &'a CpuAnalysisReport) -> Self {
        Self {
            report,
            generated_at_unix_ms: None,
        }
    }

    /// 注入生成时刻（CLI 落盘时用；测试不注入，因此断言不受时钟影响）。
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
            kind: "jpa-cpu-report",
            schema_version: 1,
            analysis_version: env!("CARGO_PKG_VERSION"),
            generated_at_unix_ms: self.generated_at_unix_ms,
            conclusion: self.conclusion(),
            report: self.report,
        };
        let value = serde_json::to_value(&envelope).expect("报告字段都可序列化");
        // 2 空格缩进 + 结尾换行：与 `flame.json` 同一风格，diff 友好。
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
        out.push_str(&format!(
            "# JPA CPU 分析报告 · 数据集 {}\n\n",
            code(&report.dataset_id)
        ));
        out.push_str(&format!(
            "- Profile 类型：{}（{}）\n",
            report.profile_type,
            if report.profile_type_declared {
                "已声明口径"
            } else {
                "未声明：按落库事件类型推断，推断结果不等同于采集器声明"
            }
        ));
        out.push_str(&format!(
            "- 权重单位 / 语义：{} / {}\n",
            report.weight_unit, report.weight_semantics
        ));
        out.push_str(&format!(
            "- 合计权重：{} · 合计样本：{} · 入账 {}/{} 条\n",
            number(report.total_weight),
            report.total_count,
            report.absorbed,
            report.observed
        ));
        out.push_str(&format!(
            "- 结论：**{}**（退出码 {}，{}）\n",
            conclusion.label, conclusion.code, conclusion.guidance
        ));
        if let Some(millis) = self.generated_at_unix_ms {
            out.push_str(&format!("- 生成时刻：epoch 毫秒 {millis}\n"));
        }
        out.push('\n');

        self.markdown_completeness(&mut out);
        self.markdown_traceability(&mut out);
        self.markdown_hotspots(&mut out);
        self.markdown_frames(&mut out);
        self.markdown_flame(&mut out);
        self.markdown_diff(&mut out);
        self.markdown_quality(&mut out);
        self.markdown_caveats(&mut out);
        out
    }

    /// 结论段：判定不在本层比较字段，直接取 `exit_code()`。
    fn conclusion(&self) -> Conclusion {
        let code = self.report.exit_code();
        Conclusion {
            code: code.as_i32(),
            label: code.label(),
            guidance: code.guidance(),
            partial: code == jpa_kernel::ExitCode::PartialSuccess,
        }
    }

    /// 完整性与置信度：Partial Result 必须自成一段，而不是藏在脚注里。
    fn markdown_completeness(&self, out: &mut String) {
        let report = self.report;
        out.push_str("## 完整性与置信度\n\n");
        out.push_str(&format!(
            "- 权重守恒（ΣSelf == 合计）：{}\n",
            yes_no(report.weight_is_conserved)
        ));
        out.push_str(&format!(
            "- 权重逐位可复现：{}（采样周期已声明：{}）\n",
            yes_no(report.weight_is_exact),
            yes_no(report.period_is_declared)
        ));
        out.push_str(&format!(
            "- 分母：{} = {}\n",
            report.denominator,
            number(report.denominator_value)
        ));
        out.push_str(&format!(
            "- 树形恒等式：核对 {} 项，成立 {} 项，违反 {} 项（子树级 {} 项）\n",
            report.identity_check.checked,
            report.identity_check.held,
            report.identity_check.violated,
            report.identity_check.subtree_violated
        ));
        if let Some(limit) = &report.confidence_limit {
            out.push_str(&format!(
                "- **置信度上限**：{}（Partial Result）\n",
                esc(limit)
            ));
        }
        if let Some(note) = &report.completeness_note {
            out.push_str(&format!("- **完整性缺口**：{}\n", esc(note)));
        }
        if report.refusals.is_empty() {
            out.push_str("- 吸收拒绝：无\n");
        } else {
            out.push_str("- 吸收拒绝：\n\n");
            out.push_str("  | 原因 | 说明 | 条数 |\n| --- | --- | --- |\n");
            for (reason, detail, count) in &report.refusals {
                out.push_str(&format!(
                    "  | {} | {} | {count} |\n",
                    code(reason),
                    esc(detail)
                ));
            }
        }
        out.push('\n');
    }

    /// 来源追溯：报告里的数字从哪张表来、涉及哪些 Recording。
    fn markdown_traceability(&self, out: &mut String) {
        let report = self.report;
        out.push_str("## 来源追溯\n\n");
        if report.provenance.is_empty() {
            out.push_str("- 本报告未记录来源行（异常，请核对分析入口）\n");
        }
        for line in &report.provenance {
            out.push_str(&format!("- {}\n", esc(line)));
        }
        out.push_str(&format!(
            "- 工作区 {} · Recording {}\n",
            code(&report.workspace_id),
            if report.recordings.is_empty() {
                "无".to_string()
            } else {
                report
                    .recordings
                    .iter()
                    .map(|id| code(id))
                    .collect::<Vec<_>>()
                    .join("、")
            }
        ));
        out.push_str(&format!(
            "- 读回样本 {} 条 / 栈 {} 条；取不到栈 {} 条；口径由调用方声明补齐 {} 条\n\n",
            report.samples,
            report.stacks,
            report.samples_without_stack,
            report.semantics_from_caller
        ));
    }

    /// 四轴热点。
    fn markdown_hotspots(&self, out: &mut String) {
        out.push_str("## 热点（Top-N）\n\n");
        if self.report.hotspots.is_empty() {
            out.push_str("无可入账的样本，四轴均为空。\n\n");
            return;
        }
        for axis in &self.report.hotspots {
            out.push_str(&format!(
                "### {}（{} · 分母 {}）\n\n",
                axis.title,
                code(&axis.rank),
                number(axis.denominator)
            ));
            out.push_str(&format!("- {}\n", esc(&axis.disclosure)));
            if axis.truncated {
                out.push_str(&format!(
                    "- 本轴候选 {} 条，仅列前 {} 条（`--top`）\n",
                    axis.candidates,
                    axis.entries.len()
                ));
            }
            if axis.entries.is_empty() {
                out.push_str("\n该轴没有可归属的条目。\n");
            } else {
                out.push_str("\n| # | 对象 | 取值 | Self | Total | 占比 | inclusive | 身份 |\n| ---: | --- | ---: | ---: | ---: | --- | --- | --- |\n");
                for row in &axis.entries {
                    out.push_str(&format!(
                        "| {} | {} | {} | {} | {} | {} | {} | {} |\n",
                        row.ordinal,
                        esc(&row.label),
                        number(row.value),
                        number(row.self_weight),
                        number(row.total_weight),
                        esc(&row.share),
                        esc(&row.inclusive_share),
                        row.identity
                            .as_deref()
                            .map(code)
                            .unwrap_or_else(|| "—".to_string())
                    ));
                }
            }
            out.push('\n');
        }
    }

    /// Self/Total 明细（截断时说明还剩多少）。
    fn markdown_frames(&self, out: &mut String) {
        let report = self.report;
        out.push_str(&format!(
            "## Self / Total 明细（{} 行，共 {} 行）\n\n",
            report.frames.len(),
            report.frame_rows_total
        ));
        if report.frames.is_empty() {
            out.push_str("没有建立可加性口径，故无逐帧数字。\n\n");
            return;
        }
        out.push_str("| 帧 | Self | Total | Self% | Total% | Self 计数 | Total 计数 | 身份 |\n| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |\n");
        for row in &report.frames {
            out.push_str(&format!(
                "| {} | {} | {} | {} | {} | {} | {} | {} |\n",
                esc(&row.frame),
                number(row.self_weight),
                number(row.total_weight),
                esc(&row.self_share),
                esc(&row.total_share),
                row.self_count,
                row.total_count,
                code(&row.identity)
            ));
        }
        if report.frames.len() < report.frame_rows_total {
            out.push_str(&format!(
                "\n另有 {} 行未列出（提高 `--top` 可展开）。\n",
                report.frame_rows_total - report.frames.len()
            ));
        }
        out.push('\n');
    }

    /// 火焰图摘要与导出文件。
    fn markdown_flame(&self, out: &mut String) {
        let Some(flame) = &self.report.flame else {
            return;
        };
        out.push_str("## 火焰图\n\n");
        out.push_str(&flame_lines(flame));
        out.push('\n');
    }

    /// 差分段（被拒时只出结论，与 §12.3 一致）。
    fn markdown_diff(&self, out: &mut String) {
        let Some(diff) = &self.report.diff else {
            return;
        };
        out.push_str("## 差分\n\n");
        out.push_str(&format!(
            "- 模式 {} · 可比性 **{}** · 需归一化：{}\n",
            code(&diff.mode),
            diff.verdict,
            yes_no(diff.requires_normalization)
        ));
        out.push_str(&format!("- 判定：{}\n", esc(&diff.explanation)));
        if !diff.differing.is_empty() {
            out.push_str(&format!("- 差异轴：{}\n", list(&diff.differing)));
        }
        if let Some(rejected) = &diff.rejected {
            out.push_str(&format!("- **不出数字**：{}\n", esc(rejected)));
        }
        out.push_str(&format!(
            "- 差分节点 {} 个；置信度 {}\n",
            diff.nodes,
            diff.confidence.as_deref().unwrap_or("无")
        ));
        if !diff.bands.is_empty() {
            let bands: Vec<String> = diff
                .bands
                .iter()
                .map(|(band, count)| format!("{band}={count}"))
                .collect();
            out.push_str(&format!("- 六态分布：{}\n", bands.join("、")));
        }
        if !diff.top.is_empty() {
            out.push_str("\n变化幅度最大的条目：\n\n");
            for line in &diff.top {
                out.push_str(&format!("- {}\n", esc(line)));
            }
        }
        for note in &diff.notes {
            out.push_str(&format!("- 说明：{}\n", esc(note)));
        }
        for path in &diff.exported {
            out.push_str(&format!("- 已写出：{}\n", code(path)));
        }
        out.push('\n');
    }

    /// 质量摘要（只报观测值，报告层不得发明分数）。
    fn markdown_quality(&self, out: &mut String) {
        let quality = &self.report.quality;
        out.push_str("## 质量摘要\n\n");
        out.push_str(&quality_lines(quality));
        out.push('\n');
    }

    /// §9.4 注意事项原文（逐字转引 domain，二次撰写必然漂移）。
    fn markdown_caveats(&self, out: &mut String) {
        out.push_str("## 口径注意事项（JPA-02-003 §9.4 原文转引）\n\n");
        if self.report.caveats.is_empty() {
            out.push_str("本次未引用到任何口径注意事项。\n");
        }
        for (metric, caveat) in &self.report.caveats {
            out.push_str(&format!("- **{}**：{}\n", code(metric), esc(caveat)));
        }
        out.push_str(&format!(
            "\n报告由 jpa-application {} 生成 · 口径判定全部来自 jpa-domain，本层只排版。\n",
            env!("CARGO_PKG_VERSION")
        ));
    }
}

/// 火焰图摘要的行渲染（Markdown 与 CLI 人读输出同一份措辞，避免两处各写一遍）。
fn flame_lines(flame: &FlameSummary) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "- 节点 {} 个 · 深度 {} · 根 Total {}\n",
        flame.node_count,
        flame.max_depth,
        number(flame.root_total)
    ));
    out.push_str(&format!(
        "- 吸收栈 {} 条 · 合并帧 {} 次 · 拒收 {} 条 · 非法权重 {} 次\n",
        flame.stacks_absorbed, flame.frames_merged, flame.refused_stacks, flame.invalid_weights
    ));
    out.push_str(&format!(
        "- 零宽度节点 {} 个 · 不完整节点 {} 个 · 截断栈 {} 条\n",
        flame.zero_weight_nodes, flame.incomplete_nodes, flame.truncated_stacks
    ));
    out.push_str(&format!(
        "- 宽度口径 {} · 单位 {}\n",
        code(&flame.basis_kind),
        flame.unit_label
    ));
    out.push_str(&format!(
        "- 会绘制 {} 个矩形，未绘制 {} 个（权重守恒：{}）· 视口可见 {} 个 · 导出 {} 个\n",
        flame.drawn,
        flame.undrawn,
        yes_no(flame.weight_conserved),
        flame.viewport_visible,
        flame.exported_nodes
    ));
    if !flame.geometry_violations.is_empty() {
        out.push_str(&format!(
            "- **几何自检违规**：{}\n",
            list(&flame.geometry_violations)
        ));
    }
    for (key, value) in &flame.disclosure {
        out.push_str(&format!("  - {key}: {value}\n"));
    }
    for path in &flame.exported {
        out.push_str(&format!("- 已写出：{}\n", code(path)));
    }
    out
}

/// 质量摘要的行渲染。
fn quality_lines(quality: &QualityBlock) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "- 检测器 {} · 四维判定完成：{} · 最严重档位 **{}**\n",
        code(&quality.detector_version),
        yes_no(quality.complete),
        quality.max_severity
    ));
    if quality.findings.is_empty() {
        out.push_str("- 无质量发现。\n");
    } else {
        out.push_str("\n| 维度 | 类别 | 档位 | 受影响 | 总数 | 观测 |\n| --- | --- | --- | ---: | ---: | --- |\n");
        for finding in &quality.findings {
            out.push_str(&format!(
                "| {} | {} | {} | {} | {} | {} |\n",
                finding.dimension,
                finding.category,
                finding.severity,
                finding
                    .affected
                    .map(|count| count.to_string())
                    .unwrap_or_else(|| "采集器未报告".to_string()),
                finding.total,
                esc(&finding.detail)
            ));
        }
    }
    out.push_str(&format!(
        "\n- 原始观测量：{}\n",
        quality
            .observations
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("、")
    ));
    if quality.unmappable > 0 {
        out.push_str(&format!(
            "- {} 条发现无法映射到 JPA-02-003 §21.2 统一质量模型，只在本报告披露（P4 清单已登记偏差）\n",
            quality.unmappable
        ));
    }
    out
}

fn code(text: &str) -> String {
    format!("`{text}`")
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "是"
    } else {
        "否"
    }
}

fn list(items: &[String]) -> String {
    items.join("、")
}

/// 整数值不带小数点（与 `analysis-cpu` 的展示口径一致）。
fn number(value: f64) -> String {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{}", value as i64)
    } else {
        format!("{value}")
    }
}

/// Markdown 表格里的 `|` 与换行必须转义，否则一帧数据能拆散整张表。
fn esc(text: &str) -> String {
    text.replace('|', "\\|").replace('\n', " ")
}

#[cfg(test)]
mod tests {
    // C10 / D-338：本文件的顶层 use 就是渲染器的口径面（DTO 走
    // `crate::model::<域>`），用例继承它才等于「测的是同一个出口」。
    use super::*;
    use crate::model::cpu::{
        AxisTable, CpuAnalysisReport, DiffSummary, FlameSummary, FrameRow, HotspotRow,
        IdentityCheckRow, QualityBlock, QualityFindingRow,
    };
    use jpa_domain::profile::{ProfileMetric, QualitySummary};
    // 指标机器名复用 visualization 那一份映射（`metric_name` 在 cpu_service 里是私有的，
    // 而本层绝不能再写第三张名字表）。
    use jpa_visualization::diff::metric_tag;

    fn hotspot_row(ordinal: usize, label: &str, total: f64) -> HotspotRow {
        HotspotRow {
            ordinal,
            label: label.to_string(),
            value: total,
            self_weight: total / 2.0,
            total_weight: total,
            self_count: 1,
            total_count: 2,
            share: format!("{total} / 385 = 100%（分母：合计权重）"),
            inclusive_share: "inclusive 100%".to_string(),
            cross_share: "跨口径不可比：采样周期未声明".to_string(),
            identity: Some("ADMISSIBLE".to_string()),
            is_attributable: Some(true),
            folded_keys: 1,
            depth: None,
            weight_is_exact: true,
            caveat: ProfileMetric::TotalWeight.caveat().to_string(),
        }
    }

    fn frame_row(frame: &str, self_weight: f64, total_weight: f64) -> FrameRow {
        FrameRow {
            frame: frame.to_string(),
            identity: "ADMISSIBLE".to_string(),
            derived_class: Some(format!("com.example.{frame}")),
            self_weight,
            total_weight,
            self_count: 1,
            total_count: 3,
            self_share: format!("{self_weight} / 385（分母：合计权重）"),
            total_share: format!("{total_weight} / 385（分母：合计权重）"),
            metrics: [
                metric_tag(ProfileMetric::SelfWeight).to_string(),
                metric_tag(ProfileMetric::TotalWeight).to_string(),
            ],
            caveats: [
                ProfileMetric::SelfWeight.caveat().to_string(),
                ProfileMetric::TotalWeight.caveat().to_string(),
            ],
            weight_is_exact: true,
            contradictory: false,
        }
    }

    fn axis_table(axis: &str, title: &str) -> AxisTable {
        AxisTable {
            axis: axis.to_string(),
            title: title.to_string(),
            rank: "TOTAL_WEIGHT".to_string(),
            metric: metric_tag(ProfileMetric::TotalWeight).to_string(),
            denominator: 385.0,
            basis: "GRAND_TOTAL_WEIGHT".to_string(),
            candidates: 4,
            truncated: true,
            partial: false,
            entries: vec![hotspot_row(1, "com.example.hot", 200.0)],
            refusals: vec![(
                "WEIGHT_NOT_DECLARED".to_string(),
                "权重口径未声明".to_string(),
                3,
            )],
            lines: vec![format!("{title} · 1 行")],
            disclosure: "分母取合计权重 385；Sample Count ≠ 调用次数".to_string(),
        }
    }

    fn flame_summary() -> FlameSummary {
        FlameSummary {
            node_count: 85,
            max_depth: 50,
            root_total: 385.0,
            stacks_absorbed: 17,
            frames_merged: 41,
            refused_stacks: 0,
            invalid_weights: 0,
            zero_weight_nodes: 1,
            incomplete_nodes: 0,
            truncated_stacks: 2,
            basis_kind: "WIDTH_FROM_AGGREGATED_WEIGHT".to_string(),
            unit_label: "COUNT".to_string(),
            drawn: 84,
            undrawn: 1,
            weight_conserved: true,
            viewport_visible: 60,
            geometry_violations: Vec::new(),
            disclosure: vec![("零宽度节点".to_string(), "并入父节点计数".to_string())],
            exported_nodes: 84,
            exported: vec!["/tmp/flame.json".to_string()],
        }
    }

    fn diff_summary() -> DiffSummary {
        DiffSummary {
            mode: "baseline".to_string(),
            verdict: "NOT_COMPARABLE".to_string(),
            differing: vec!["Profile Type".to_string(), "JDK Version".to_string()],
            explanation: "基线与候选的 Profile 类型不同，权重口径不可混算".to_string(),
            requires_normalization: true,
            rejected: Some("可比性判定为 NOT_COMPARABLE：只输出结论与差异轴清单".to_string()),
            nodes: 0,
            bands: Vec::new(),
            confidence: None,
            caveat: ProfileMetric::TotalWeight.caveat().to_string(),
            top: vec!["com.example.hot Δ=+120".to_string()],
            notes: vec!["归一化分母未声明，故不出数字".to_string()],
            exported: vec!["/tmp/diff.svg".to_string()],
        }
    }

    fn quality_block() -> QualityBlock {
        QualityBlock {
            detector_version: "p4-wp-p4-003-r1".to_string(),
            complete: true,
            max_severity: "WARNING".to_string(),
            findings: vec![
                QualityFindingRow {
                    category: "SAMPLING_LOSS".to_string(),
                    dimension: "SAMPLING_LOSS".to_string(),
                    severity: "WARNING".to_string(),
                    // 采集器没报过丢样数：留 `None`，报告不得填 0 冒充「无影响」。
                    affected: None,
                    total: 17,
                    detail: "栈含 | 竖线\n换行".to_string(),
                },
                QualityFindingRow {
                    category: "WEIGHT".to_string(),
                    dimension: "WEIGHT_RELIABILITY".to_string(),
                    severity: "INFO".to_string(),
                    affected: Some(3),
                    total: 17,
                    detail: "3 条权重为非正数".to_string(),
                },
            ],
            observations: vec![("SAMPLES".to_string(), 17), ("STACKS".to_string(), 17)],
            unmappable: 3,
            summary: QualitySummary::unknown(),
        }
    }

    /// 手写一份最小报告。不给 `CpuAnalysisReport` 加 `Deserialize`：那等于为了测试给
    /// 交付物另开一张回放接口，而计划 §6.2 只要求「出 JSON + Markdown」。
    fn minimal_report() -> CpuAnalysisReport {
        CpuAnalysisReport {
            dataset_id: "01CPU0000000000000000000".to_string(),
            workspace_id: "01WS0000000000000000000".to_string(),
            profile_type: "CPU_SAMPLING".to_string(),
            profile_type_declared: true,
            semantics_from_caller: 17,
            recordings: vec!["01REC000000000000000000".to_string()],
            samples: 17,
            stacks: 17,
            samples_without_stack: 0,
            observed: 20,
            absorbed: 17,
            total_weight: 385.0,
            total_count: 17,
            weight_unit: "COUNT".to_string(),
            weight_semantics: "SAMPLE_COUNT".to_string(),
            weight_is_exact: true,
            period_is_declared: false,
            denominator: "GRAND_TOTAL_WEIGHT".to_string(),
            denominator_value: 385.0,
            weight_is_conserved: true,
            completeness_note: Some("键预算溢出，已按降级出表".to_string()),
            refusals: vec![(
                "WEIGHT_NOT_DECLARED".to_string(),
                "导入侧未声明权重口径".to_string(),
                3,
            )],
            hotspots: vec![axis_table("METHOD", "热点方法")],
            frames: vec![
                frame_row("com.example.hot", 100.0, 200.0),
                frame_row("com.example.other", 50.0, 120.0),
            ],
            frame_rows_total: 75,
            identity_check: IdentityCheckRow {
                checked: 78,
                held: 78,
                violated: 0,
                subtree_violated: 0,
            },
            flame: Some(flame_summary()),
            diff: Some(diff_summary()),
            quality: quality_block(),
            caveats: ProfileMetric::ALL
                .iter()
                .map(|metric| (metric_tag(*metric).to_string(), metric.caveat().to_string()))
                .collect(),
            confidence_limit: Some("PARTIAL：3 条样本未建立可加性口径".to_string()),
            provenance: vec![
                "样本行来自 profile_sample_index（按 dataset_id 过滤）".to_string(),
                "栈行来自 stack_trace（帧序原样读回，不重建）".to_string(),
            ],
        }
    }

    #[test]
    fn formats_parse_their_documented_spellings() {
        assert_eq!(ReportFormat::parse("JSON"), Some(ReportFormat::Json));
        assert_eq!(ReportFormat::parse(" md "), Some(ReportFormat::Markdown));
        assert_eq!(
            ReportFormat::parse("markdown"),
            Some(ReportFormat::Markdown)
        );
        assert_eq!(ReportFormat::parse("html"), None);
        assert_eq!(ReportFormat::Json.extension(), "json");
        assert_eq!(ReportFormat::Markdown.extension(), "md");
        assert_eq!(
            ReportFormat::ALL,
            [ReportFormat::Json, ReportFormat::Markdown]
        );
        assert_eq!(ReportFormat::admitted_labels(), "json|md|markdown");
    }

    #[test]
    fn the_json_envelope_carries_the_whole_report_without_repeating_fields() {
        let report = minimal_report();
        let rendered = CpuReport::new(&report).json();
        let value: serde_json::Value = serde_json::from_str(&rendered).expect("合法 JSON");
        assert_eq!(value["kind"], "jpa-cpu-report");
        assert_eq!(value["schema_version"], 1);
        assert!(value["analysis_version"].is_string());
        assert_eq!(value["generated_at_unix_ms"], serde_json::Value::Null);
        // 结论只有一处真相：退出码取自 `exit_code()`，本层不得自己比字段。
        let code = report.exit_code();
        assert_eq!(value["conclusion"]["code"], code.as_i32());
        assert_eq!(value["conclusion"]["label"], code.label());
        assert_eq!(value["conclusion"]["guidance"], code.guidance());
        assert_eq!(code, jpa_kernel::ExitCode::PartialSuccess);
        assert_eq!(value["conclusion"]["partial"], true);
        // 正文字段与分析产物同一份结构：`#[serde(flatten)]` 抄不出第二套数字。
        assert_eq!(value["total_weight"], report.total_weight);
        assert_eq!(value["frames"].as_array().map(Vec::len), Some(2));
        assert_eq!(
            value["hotspots"][0]["entries"][0]["label"],
            "com.example.hot"
        );
        assert!(
            value.as_object().expect("对象").contains_key("dataset_id"),
            "信封字段不得覆盖正文同名字段"
        );
    }

    #[test]
    fn the_markdown_carries_caveats_provenance_partial_result_and_quality() {
        let report = minimal_report();
        let text = CpuReport::new(&report).markdown();
        // §9.4 原文转引：逐字对比 domain 的 `caveat()`，不接受「大概提过」。
        for metric in [
            ProfileMetric::SampleCount,
            ProfileMetric::SelfWeight,
            ProfileMetric::TotalWeight,
            ProfileMetric::InvocationCount,
        ] {
            assert!(
                text.contains(metric.caveat()),
                "缺 §9.4 原文「{}」",
                metric.caveat()
            );
        }
        for section in [
            "## 完整性与置信度",
            "## 来源追溯",
            "## 热点（Top-N）",
            "## Self / Total 明细（2 行，共 75 行）",
            "## 火焰图",
            "## 差分",
            "## 质量摘要",
            "## 口径注意事项",
        ] {
            assert!(text.contains(section), "缺章节 {section}：{text}");
        }
        // Partial Result 声明必须出现在正文，而不是只在 JSON 里。
        let limit = report
            .confidence_limit
            .as_ref()
            .expect("夹具必须带置信度上限");
        assert!(
            text.contains("Partial Result"),
            "未声明 Partial Result：{text}"
        );
        assert!(text.contains(limit));
        assert!(text.contains(report.completeness_note.as_ref().expect("夹具带完整性缺口")));
        assert!(text.contains(&report.dataset_id));
        assert!(text.contains("profile_sample_index"));
        assert!(text.contains("stack_trace"));
        // 质量段：`None` 受影响数不得渲染成 0，`unmappable` 偏差必须披露。
        assert!(
            text.contains("采集器未报告"),
            "质量表把 None 写成 0 了：{text}"
        );
        assert!(text.contains("3 条发现无法映射"));
        // 差分段：被拒时只出结论、不出节点数字。
        assert!(text.contains("NOT_COMPARABLE"));
        assert!(text.contains("Profile Type"));
        assert!(text.contains(
            report
                .diff
                .as_ref()
                .expect("夹具带差分")
                .rejected
                .as_ref()
                .expect("被拒原因")
        ));
    }

    #[test]
    fn rendering_is_deterministic_and_escapes_table_cells() {
        let report = minimal_report();
        let once = CpuReport::new(&report).render(ReportFormat::Markdown);
        let twice = CpuReport::new(&report).render(ReportFormat::Markdown);
        assert_eq!(once, twice, "同一份产物两次渲染必须逐字节相同");
        assert_eq!(
            CpuReport::new(&report).json(),
            CpuReport::new(&report).json()
        );
        // 含 `|` 与换行的观测文案不得拆散表格：转义后的 `\|` 不算分隔符，
        // 因此按「剔除 `\|` 后数竖线」判定，表头与两行数据的列分隔必须同为 7。
        let columns: Vec<usize> = once
            .lines()
            .filter(|line| {
                line.starts_with("| 维度 ")
                    || line.starts_with("| SAMPLING_LOSS")
                    || line.starts_with("| WEIGHT_RELIABILITY")
            })
            .map(|line| line.replace("\\|", "").matches('|').count())
            .collect();
        assert_eq!(
            columns,
            vec![7, 7, 7],
            "质量表行列数与表头不符：{columns:?}"
        );
        // 并且转义是真发生了：原文里的竖线与换行不会直接出现在行里。
        assert!(
            once.contains("栈含 \\| 竖线 换行"),
            "未转义表格字符：{once}"
        );
        assert_eq!(esc("a|b\nc"), "a\\|b c");
        assert_eq!(number(385.0), "385");
        assert_eq!(number(12.5), "12.5");
    }

    #[test]
    fn the_timestamp_only_appears_when_the_caller_injects_it() {
        let report = minimal_report();
        // 不注入时钟 ⇒ 可复现：交付物归档后要能逐字节比对。
        assert!(!CpuReport::new(&report).markdown().contains("生成时刻"));
        let with = CpuReport::new(&report).generated_at(Some(1_700_000_000_000));
        assert!(with.markdown().contains("1700000000000"));
        let json: serde_json::Value = serde_json::from_str(&with.json()).expect("合法 JSON");
        assert_eq!(json["generated_at_unix_ms"], 1_700_000_000_000_i64);
    }

    #[test]
    fn sections_a_requested_absent_block_is_not_invented() {
        let mut report = minimal_report();
        report.flame = None;
        report.diff = None;
        let text = CpuReport::new(&report).markdown();
        // 没做差分就不该出现差分段；出现空段会让读者以为「查过了，没问题」。
        assert!(!text.contains("## 火焰图"), "flame 为 None 却出了火焰图段");
        assert!(!text.contains("## 差分"), "diff 为 None 却出了差分段");
        assert!(text.contains("## 质量摘要"), "其余段不得连带丢失");
    }
}
