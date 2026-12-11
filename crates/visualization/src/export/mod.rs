//! 导出与外部集成（JPA-04-003 §14，WP-P4-007/008 的出口）。
//!
//! # 为什么导出放在这个 crate 而不是 `app-desktop`
//!
//! §14.5 的 CLI 例子（`jpa profile flamegraph --format svg`）要求**无 GUI 也能出
//! 火焰图**。只要导出依赖 widget 层，CLI 就得为了画一张图去拉起窗口。因此本模块
//! 全部是纯字符串生成：输入是 [`FlameGraphDataset`] + [`Layout`]，输出是文本，
//! 与渲染器无关。
//!
//! # 六种格式的支持状态必须说得出理由
//!
//! §14.1 列举 SVG / PNG / JSON / Folded Stack / CSV / HTML（可选）。本轮交付其中
//! 四种；[`ExportFormat::Png`] 需要位图栅格化（要 pixel buffer，属 widget 层能力，
//! 在零 egui 的本 crate 里做不出合法 PNG），[`ExportFormat::Html`] 规范本身标注
//! 「可选」且 SVG 已覆盖「浏览器查看」这一用途。两者都在 [`ExportFormat::status`]
//! 里返回明确理由而不是静默缺失——否则用户会以为已经支持却没输出。
//!
//! # 导出物必须自带口径
//!
//! §7.3「必须显示单位」与 §12.4「统计解释」不只约束界面：JSON 里没有单位的权重
//! 会被下游当成毫秒，SVG 图例里没有质量披露的图会被读成确定结论。所以两种导出都
//! 无条件写入单位、质量等级、布局权重账与 caveat。

pub mod json;
pub mod svg;

use crate::flame::{format_weight, FlameGraphDataset};
use crate::layout::Layout;

/// §14.1 列举的导出格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExportFormat {
    /// SVG（§14.2：报告、文档、浏览器、高质量缩放）
    Svg,
    /// JSON（§14.4：保留身份/权重/层级/布局/元数据/质量/来源）
    Json,
    /// Folded Stack（§6.6 中间表示，可回灌其它火焰图工具）
    FoldedStack,
    /// CSV（表格与电子表格消费）
    Csv,
    /// PNG（§14.3：截图、演示、报告插图）
    Png,
    /// HTML（§14.1 标注「可选」）
    Html,
}

impl ExportFormat {
    /// §14.1 原文六种。
    pub const SPEC_LEN: usize = 6;

    /// 全部取值。
    pub const ALL: [ExportFormat; 6] = [
        ExportFormat::Svg,
        ExportFormat::Json,
        ExportFormat::FoldedStack,
        ExportFormat::Csv,
        ExportFormat::Png,
        ExportFormat::Html,
    ];

    /// 报告用标签。
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Svg => "SVG",
            Self::Json => "JSON",
            Self::FoldedStack => "FOLDED_STACK",
            Self::Csv => "CSV",
            Self::Png => "PNG",
            Self::Html => "HTML",
        }
    }

    /// 本轮是否交付。
    #[must_use]
    pub const fn is_shipped(self) -> bool {
        matches!(self, Self::Svg | Self::Json | Self::FoldedStack | Self::Csv)
    }

    /// 未交付时的书面理由（§14.1 列了但本轮不做，必须可说出口）。
    #[must_use]
    pub const fn status(self) -> Option<&'static str> {
        match self {
            Self::Png => Some(
                "PNG 需要位图栅格化：像素缓冲由 widget/窗口层提供，零 egui 的本 crate 生不出合法位图；可在 app-desktop 侧由已有绘制结果截图（属下一轮）",
            ),
            Self::Html => Some(
                "HTML 在 §14.1 标注为可选，且 §14.2 列出的用途（浏览器查看、高质量缩放）SVG 已覆盖；本轮不重复实现",
            ),
            _ => None,
        }
    }
}

/// Folded Stack 文本（§6.6 + §14.1）。
///
/// 一行一栈、`;` 分隔、空格接权重。与 [`crate::flame::FlameTree::folded_stacks`]
/// 的差别只有两件事实：这里按 (路径键, 权重) 排序保证同输入逐字节相同，且文件末尾
/// 一定带一行注释说明权重单位——折叠文件被别的工具读走时，单位是唯一会丢的信息。
#[must_use]
pub fn folded(dataset: &FlameGraphDataset) -> String {
    let mut rows = dataset.tree.folded_stacks();
    rows.sort_unstable();
    let mut out = String::with_capacity(rows.len() * 48 + 96);
    out.push_str(&format!(
        "# JPA folded stack | dataset={} | profile_type={} | unit={} | analysis_version={}\n",
        dataset.dataset_id,
        crate::flame::profile_type_tag(dataset.profile_type),
        dataset.basis.unit_label(),
        dataset.analysis_version,
    ));
    for row in rows {
        out.push_str(&row);
        out.push('\n');
    }
    out
}

/// CSV 表头（§14.1）。导出与测试共用同一个常量，避免列序在两边各写一遍。
///
/// `drawn` 是布局事实而不是分析事实：不传 `layout` 时该列留空，但**列数不变**——
/// 列数随行变化的 CSV 会被下游表格软件读成碎片。
pub const CSV_HEADER: &str =
    "depth,identity_key,display_name,frame_kind,self_weight,total_weight,self_samples,total_samples,total_percentage,self_percentage,unit,incomplete,drawn";

/// CSV 导出（§14.1）。
///
/// 行序是 (深度升序, Total 降序, 身份键升序)——与布局排序同口径，因此 CSV 里的
/// 相邻两行就是图上相邻的两块，人工核对不需要重排。
///
/// `layout` 只用来补充「有没有被画出来」这一事实（§8.7 的隐藏节点仍必须在统计里
/// 出现，§13.4 末条），传 `None` 时该列留空。
#[must_use]
pub fn csv(dataset: &FlameGraphDataset, layout: Option<&Layout>) -> String {
    let tree = &dataset.tree;
    let root_total = tree.root_total();
    let mut rows: Vec<(u32, f64, String, usize)> = tree
        .nodes
        .iter()
        .filter(|node| node.node_id != tree.root)
        .map(|node| {
            (
                node.depth,
                node.total_weight,
                node.identity.key(),
                node.node_id,
            )
        })
        .collect();
    rows.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| b.1.partial_cmp(&a.1).unwrap_or(core::cmp::Ordering::Equal))
            .then_with(|| a.2.cmp(&b.2))
    });

    let mut out = String::with_capacity(rows.len() * 96 + 256);
    out.push_str(CSV_HEADER);
    out.push('\n');
    for (_, _, _, node_id) in rows {
        let node = &tree.nodes[node_id];
        let drawn = layout
            .and_then(|layout| layout.rects.get(node_id))
            .map_or_else(String::new, |rect| rect.visible.to_string());
        let total_percentage = node.percentage_of(root_total);
        out.push_str(&format!(
            "{},{},{},{},{},{},{},{},{},{},{},{},{}\n",
            node.depth,
            csv_field(&node.identity.key()),
            csv_field(&node.display_name),
            node.identity.kind_tag(),
            format_weight(node.self_weight),
            format_weight(node.total_weight),
            node.self_samples,
            node.total_samples,
            total_percentage.map_or_else(
                || "UNAVAILABLE".to_string(),
                |percent| format!("{percent:.4}")
            ),
            total_percentage
                .and_then(|percent| {
                    (node.total_weight > 0.0)
                        .then(|| percent * node.self_weight / node.total_weight)
                })
                .map_or_else(|| "UNAVAILABLE".to_string(), |share| format!("{share:.4}"),),
            csv_field(&dataset.basis.unit_label()),
            node.incomplete,
            drawn,
        ));
    }
    out
}

/// CSV 字段转义（含分隔符、引号、换行时加引号）。
#[must_use]
pub fn csv_field(text: &str) -> String {
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

/// 数出一行 CSV 的列数（引号内的逗号不算分隔符）。
#[must_use]
pub fn csv_column_count(line: &str) -> usize {
    let mut columns = 1;
    let mut quoted = false;
    for ch in line.chars() {
        match ch {
            '"' => quoted = !quoted,
            ',' if !quoted => columns += 1,
            _ => {}
        }
    }
    columns
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flame::{FlameTreeBuilder, WeightBasis};
    use crate::layout::LayoutOptions;
    use jpa_domain::ids::{RecordingId, StackId};
    use jpa_domain::profile::{
        Frame, FrameType, JavaFrameIdentity, ProfileType, SampleWeight, Stack, SymbolizationStatus,
        WeightSemantics, WeightUnit,
    };

    fn dataset() -> FlameGraphDataset {
        let recording = RecordingId::new();
        let basis = WeightBasis::Aggregated {
            unit: WeightUnit::Nanosecond,
            semantics: WeightSemantics::CpuTimeEstimate,
        };
        let mut builder = FlameTreeBuilder::new(
            recording,
            ProfileType::CpuSampling,
            basis,
            WeightUnit::Nanosecond,
            WeightSemantics::CpuTimeEstimate,
        );
        for (path, weight) in [(&["a", "b"][..], 7.0f64), (&["a", "c"][..], 3.0)].iter() {
            let mut stack = Stack::new(StackId::new(), recording, path.len() as u32);
            for (index, name) in path.iter().enumerate() {
                let mut frame = Frame::new(format!("{name}.run"), 0, FrameType::MethodFrame);
                frame.frame_index = index as u32;
                frame.java_identity = Some(JavaFrameIdentity {
                    class_identity: Some((*name).to_string()),
                    class_loader_identity: None,
                    class_name: Some((*name).to_string()),
                    method_name: Some("run".to_string()),
                    method_descriptor: Some("()V".to_string()),
                    class_version: None,
                    code_location: None,
                    symbolization: SymbolizationStatus::Resolved,
                });
                stack.push_frame(frame);
            }
            builder
                .absorb_stack(
                    &stack,
                    Some(&SampleWeight::raw(
                        *weight,
                        WeightUnit::Nanosecond,
                        WeightSemantics::CpuTimeEstimate,
                    )),
                )
                .expect("同口径不该被拒");
        }
        FlameGraphDataset::from_builder(builder, "ds-export")
    }

    #[test]
    fn every_declared_format_has_a_stated_status() {
        assert_eq!(ExportFormat::ALL.len(), ExportFormat::SPEC_LEN);
        for format in ExportFormat::ALL {
            if format.is_shipped() {
                assert!(format.status().is_none(), "{format:?} 已交付却带理由");
            } else {
                assert!(
                    format.status().is_some_and(|why| !why.is_empty()),
                    "{format:?} 未交付必须给出可读理由"
                );
            }
        }
    }

    #[test]
    fn folded_carries_the_unit_that_the_numbers_depend_on() {
        let text = folded(&dataset());
        let first = text.lines().next().expect("有头行");
        assert!(first.starts_with('#'));
        assert!(
            first.contains("unit=NANOSECONDS"),
            "§7.3：折叠文件离开本进程后没人再补单位，实测 {first}"
        );
        assert_eq!(
            text.lines().filter(|line| !line.starts_with('#')).count(),
            2
        );
        assert!(text.ends_with('\n'));
    }

    #[test]
    fn folded_and_csv_are_byte_identical_across_runs() {
        let one = dataset();
        let two = dataset();
        assert_eq!(folded(&one), folded(&two), "同输入必须同文本");
        assert_eq!(csv(&one, None), csv(&two, None));
    }

    #[test]
    fn csv_keeps_every_node_even_when_the_layout_hid_it() {
        let data = dataset();
        let layout = Layout::compute(
            &data.tree,
            &data.basis,
            LayoutOptions::new(12.0).without_pixel_aggregation(),
        )
        .expect("有宽度口径就能布局");
        let text = csv(&data, Some(&layout));
        let rows = text.lines().count() - 1;
        assert_eq!(
            rows,
            data.tree.node_count() - 1,
            "§13.4：节点再小也不得从统计里删除"
        );
        assert_eq!(text.lines().next(), Some(CSV_HEADER));
        let columns = CSV_HEADER.split(',').count();
        assert!(
            text.lines().all(|line| csv_column_count(line) == columns),
            "每行列数必须与表头一致（{columns}）"
        );
    }

    #[test]
    fn csv_column_count_survives_quoted_commas() {
        // 表头 13 列；身份键里的逗号被引号包住后不得再多算一列。
        assert_eq!(csv_column_count(&csv_field("a,b")), 1);
        assert_eq!(csv_column_count("a,\"b,c\",d"), 3);
    }

    #[test]
    fn csv_quotes_ambiguous_fields() {
        assert_eq!(csv_field("plain"), "plain");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("say \"hi\""), "\"say \"\"hi\"\"\"");
    }
}
