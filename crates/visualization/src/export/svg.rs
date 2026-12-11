//! SVG 导出（JPA-04-003 §14.1/§14.2，配合 §13.3/§13.4 的信息分级）。
//!
//! # 为什么 SVG 也在 visualization 而不是 app-desktop
//!
//! §14.5 的 CLI 例子要求 `--format svg` 直接产出可交给报告与浏览器的图。只要
//! SVG 生成依赖 widget 层，CLI 就得为出一张图拉起窗口。这里全部是 `<rect>` +
//! `<text>` 的字符串拼接（§13.5「批量绘制矩形，避免逐节点创建高成本 UI 元素」在
//! 静态导出这一侧的自然形态），因此 CLI 与桌面端可以共用同一份产物字节。
//!
//! # 图上必须自带口径与披露
//!
//! §7.3 要「必须显示单位」，§12.4 要图形说明能读出六项统计，§9.7 末句要「颜色
//! 只表达权重变化方向，不表达根因确定性」。这三条在界面上可以由面板补齐，在一张
//! 会被转发出去的 SVG 里没有第二次机会——所以 [`to_svg`] 无条件写页脚：单位、
//! Profile 类型、质量等级、被隐藏权重的账、caveat。
//!
//! # 隐藏节点仍要留账
//!
//! [`Layout`] 里 `visible == false` 的矩形不进 `<g>`（§8.7 视口裁剪/像素聚合），
//! 但它们的 Self 已经进了 [`crate::layout::WeightAccounting`]，页脚把这笔账原样
//! 写出。于是「图上少了多少块」与「总权重变了没有」在一张静态图里也是两件事。

use crate::diff::{DiffBand, DiffOutcome};
use crate::flame::{FlameGraphDataset, FrameIdentity};
use crate::layout::{Layout, NodeRect};

/// 每行文本前的水平留白（像素）。
const LABEL_PADDING: f32 = 2.0;

/// 判定「这个宽度够不够写出 4 个字符」时使用的平均字宽（像素）。
///
/// 与 [`crate::layout::NodeRect::can_show_label`] 共用同一个数，是为了让
/// app-desktop 的界面与静态 SVG 在同一宽度下给出同样的文本，不出现「屏幕上
/// 有名字、导出的图里没有」这种看起来像 bug 的差异。
pub const AVG_CHAR_PX: f32 = 6.5;

/// 普通火焰图的按帧形态配色。
///
/// §9.7 末句限定颜色只表达权重变化方向；非差分视图因此**不**用颜色编码任何
/// 性能结论，只用它区分「这段宽度是 Java 代码还是 JVM/native 开销」。
#[must_use]
pub const fn kind_color(identity: &FrameIdentity) -> &'static str {
    match identity {
        FrameIdentity::Java { .. } => "#e8a33d",
        FrameIdentity::Native { .. } => "#7fb3d5",
        FrameIdentity::JvmInternal { .. } => "#bfc0c0",
        FrameIdentity::Kernel { .. } => "#9a9aa8",
        FrameIdentity::Unknown { .. } => "#d98880",
        FrameIdentity::Container { .. } => "#ffffff",
    }
}

/// 差分状态配色（§9.7：增长红系、下降绿系、无明显变化中性灰、无法比较中性色）。
#[must_use]
pub const fn band_color(band: DiffBand) -> &'static str {
    match band {
        DiffBand::Added => "#a50f15",
        DiffBand::Increased => "#de2d26",
        DiffBand::Removed => "#006d2c",
        DiffBand::Decreased => "#31a354",
        DiffBand::Unchanged => "#969696",
        // 「没配上」不是「没变化」，中性色但区别于 Unchanged 的深灰
        DiffBand::Unmatched => "#d9d9d9",
    }
}

/// 普通火焰图 SVG（按帧形态上色）。
#[must_use]
pub fn to_svg(dataset: &FlameGraphDataset, layout: &Layout) -> String {
    render(dataset, layout, None, None)
}

/// 差分火焰图 SVG（按 §9.7 上色）。
///
/// `dataset` 必须是**候选侧**的树：差分图的宽度语义是「候选的权重」，基线只贡献
/// 颜色。把基线树传进来会得到一张宽度与颜色口径相反的图。
#[must_use]
pub fn to_diff_svg(outcome: &DiffOutcome, dataset: &FlameGraphDataset, layout: &Layout) -> String {
    let bands = outcome.band_lookup(dataset);
    render(dataset, layout, Some(&bands), Some(outcome))
}

fn render(
    dataset: &FlameGraphDataset,
    layout: &Layout,
    bands: Option<&[Option<DiffBand>]>,
    outcome: Option<&DiffOutcome>,
) -> String {
    let tree = &dataset.tree;
    let footer_rows = footer(dataset, layout, outcome);
    let footer_px = 16.0 * footer_rows.len() as f32 + 12.0;
    let width = layout.options.width_px.max(320.0);
    let height = layout.height_px + footer_px;

    let mut out = String::with_capacity(layout.rects.len() * 140 + footer_rows.len() * 96 + 512);
    out.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{}\" height=\"{}\" viewBox=\"0 0 {} {}\" font-family=\"sans-serif\" font-size=\"{}\">\n",
        trim(width),
        trim(height),
        trim(width),
        trim(height),
        trim(layout.options.row_height_px - 4.0),
    ));
    out.push_str(&format!(
        "<title>{}</title>\n<desc>{}单位 {} | 质量 {} | analysis_version {} | 布局由 JPA visualization 生成</desc>\n",
        xml_escape(&format!("JPA 火焰图 · {}", dataset.dataset_id)),
        xml_escape(&format!(
            "Profile 类型 {} | ",
            crate::flame::profile_type_tag(dataset.profile_type)
        )),
        xml_escape(&layout.unit_label),
        dataset.grade().tag(),
        xml_escape(&dataset.analysis_version),
    ));
    out.push_str(&format!(
        "<rect x=\"0\" y=\"0\" width=\"{}\" height=\"{}\" fill=\"#ffffff\"/>\n",
        trim(width),
        trim(height)
    ));

    // §13.5：批量矩形，一个节点一个 <rect>，不生成额外 UI 结构。
    for rect in &layout.rects {
        if !rect.visible {
            continue;
        }
        let Some(node) = crate::layout::node_at(tree, rect) else {
            continue;
        };
        let fill = match bands.and_then(|bands| bands.get(rect.node_id)).copied() {
            Some(Some(band)) => band_color(band),
            _ => kind_color(&node.identity),
        };
        out.push_str(&format!(
            "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"{fill}\" stroke=\"#ffffff\" stroke-width=\"0.4\"><title>{}</title></rect>\n",
            trim(rect.x),
            trim(rect.y),
            trim(rect.width),
            trim(rect.height),
            xml_escape(&tooltip(dataset, node, rect)),
        ));
        // §13.3/§13.4：宽度不足以显示文本时只丢文本，节点本身仍在图里、仍进统计。
        if rect.can_show_label(AVG_CHAR_PX) {
            out.push_str(&format!(
                "<text x=\"{}\" y=\"{}\" fill=\"#1a1a1a\" xml:space=\"preserve\">{}</text>\n",
                trim(rect.x + LABEL_PADDING),
                trim(rect.y + layout.options.row_height_px * 0.72),
                xml_escape(&truncate_label(&node.display_name, rect.width)),
            ));
        }
    }

    out.push_str(&format!(
        "<g><rect x=\"0\" y=\"{}\" width=\"{}\" height=\"{}\" fill=\"#f4f4f4\"/>\n",
        trim(layout.height_px),
        trim(width),
        trim(footer_px)
    ));
    for (index, (key, value)) in footer_rows.iter().enumerate() {
        out.push_str(&format!(
            "<text x=\"6\" y=\"{}\">{}</text>\n",
            trim(layout.height_px + 14.0 + 16.0 * index as f32),
            xml_escape(&format!("{key}: {value}")),
        ));
    }
    out.push_str("</g>\n</svg>\n");
    out
}

/// 页脚披露行（§7.3 单位 + §12.4 统计解释 + §8.7 权重账 + caveat）。
fn footer(
    dataset: &FlameGraphDataset,
    layout: &Layout,
    outcome: Option<&DiffOutcome>,
) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = dataset.legend().into_iter().take(6).collect();
    rows.push((
        "LAYOUT".to_string(),
        layout.options.orientation.tag().to_string(),
    ));
    for (key, value) in layout.accounting.disclosure() {
        rows.push((key.to_string(), value));
    }
    if dataset.quality.has_disclosure() {
        rows.push((
            "QUALITY_HINTS".to_string(),
            dataset.quality.hint_count().to_string(),
        ));
    }
    if let Some(outcome) = outcome {
        rows.push((
            "METRIC".to_string(),
            crate::diff::metric_tag(outcome.metric).to_string(),
        ));
        rows.push((
            "CONFIDENCE".to_string(),
            outcome.confidence.tag().to_string(),
        ));
        rows.push((
            "UNMATCHED".to_string(),
            outcome.count_of(DiffBand::Unmatched).to_string(),
        ));
        rows.push(("CAVEAT".to_string(), outcome.caveat.to_string()));
    } else {
        rows.push((
            "SAMPLE_COUNT_MEANING".to_string(),
            jpa_domain::profile::ProfileMetric::SampleCount
                .caveat()
                .to_string(),
        ));
    }
    rows
}

/// `<title>` 里的悬停信息（§13.4 要求小节点仍保留 Hover 信息，静态图里就是 title）。
fn tooltip(dataset: &FlameGraphDataset, node: &crate::flame::FlameNode, rect: &NodeRect) -> String {
    format!(
        "{} | self {} / total {} | {} samples | {:.2}% | {}{}",
        node.identity.key(),
        crate::flame::format_weight(node.self_weight),
        crate::flame::format_weight(node.total_weight),
        node.total_samples,
        node.percentage_of(dataset.root_total()).unwrap_or(0.0),
        if node.incomplete { "incomplete " } else { "" },
        if rect.can_show_label(AVG_CHAR_PX) {
            ""
        } else {
            "label-hidden"
        }
    )
}

/// 按可用宽度截断标签（省略号是 ASCII，避免宽字符占位算错）。
fn truncate_label(text: &str, width_px: f32) -> String {
    let capacity = (width_px / AVG_CHAR_PX).floor().max(0.0) as usize;
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= capacity {
        return text.to_string();
    }
    if capacity <= 1 {
        return String::new();
    }
    let mut kept: String = chars[..capacity - 1].iter().collect();
    kept.push('.');
    kept
}

/// 去掉整数值的多余 `.0`，让坐标稳定且可读。
fn trim(value: f32) -> String {
    if value == value.trunc() {
        format!("{}", value as i64)
    } else {
        format!("{value:.2}")
    }
}

/// XML 文本转义。
#[must_use]
pub fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other if (other as u32) < 0x20 => out.push(' '),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flame::{FlameTreeBuilder, SortOrder, WeightBasis};
    use crate::layout::LayoutOptions;
    use jpa_domain::ids::{RecordingId, StackId};
    use jpa_domain::profile::{
        Frame, FrameType, JavaFrameIdentity, ProfileType, SampleWeight, Stack, SymbolizationStatus,
        WeightSemantics, WeightUnit,
    };

    fn frame(name: &str) -> Frame {
        let mut frame = Frame::new(name.to_string(), 0, FrameType::MethodFrame);
        frame.java_identity = Some(JavaFrameIdentity {
            class_identity: Some(name.to_string()),
            class_loader_identity: None,
            class_name: Some(name.to_string()),
            method_name: Some("run".to_string()),
            method_descriptor: Some("()V".to_string()),
            class_version: None,
            code_location: None,
            symbolization: SymbolizationStatus::Resolved,
        });
        frame
    }

    fn dataset(weights: &[(&[&str], f64)]) -> FlameGraphDataset {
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
        for (path, weight) in weights {
            let mut stack = Stack::new(StackId::new(), recording, path.len() as u32);
            for (index, name) in path.iter().enumerate() {
                let mut entry = frame(name);
                entry.frame_index = index as u32;
                stack.push_frame(entry);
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
        FlameGraphDataset::from_builder(builder, "ds-svg")
    }

    #[test]
    fn svg_is_well_formed_and_carries_the_unit() {
        let data = dataset(&[(&["a", "b"], 7.0), (&["a", "c"], 3.0)]);
        let layout =
            Layout::compute(&data.tree, &data.basis, LayoutOptions::new(800.0)).expect("可布局");
        let text = to_svg(&data, &layout);
        assert!(text.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\""));
        assert!(text.trim_end().ends_with("</svg>"));
        assert_eq!(text.matches("<svg").count(), 1);
        // 每个可见矩形一个 <rect>（外加背景与页底两块）
        let visible = layout.visible_rects().len();
        assert_eq!(
            text.matches("<rect").count(),
            visible + 2,
            "矩形数必须与可见节点一一对应"
        );
        assert!(text.contains("NANOSECONDS"), "§7.3 单位上图");
        assert!(text.contains("CONSERVED: true"), "§8.7 权重账上图");
    }

    #[test]
    fn svg_is_byte_identical_across_runs() {
        let data = dataset(&[(&["a", "b"], 7.0), (&["a", "c"], 3.0), (&["d"], 1.0)]);
        let layout =
            Layout::compute(&data.tree, &data.basis, LayoutOptions::new(640.0)).expect("可布局");
        assert_eq!(to_svg(&data, &layout), to_svg(&data, &layout));
    }

    #[test]
    fn narrow_nodes_keep_geometry_but_drop_text() {
        let data = dataset(&[(&["root"], 1.0), (&["root", "tiny"], 1.0)]);
        let mut options = LayoutOptions::new(40.0);
        options.order = SortOrder::SourceOrder;
        let layout = Layout::compute(&data.tree, &data.basis, options).expect("可布局");
        let text = to_svg(&data, &layout);
        let tiny = layout
            .rects
            .iter()
            .find(|rect| {
                crate::layout::node_at(&data.tree, rect)
                    .is_some_and(|node| node.display_name.starts_with("tiny"))
            })
            .expect("有 tiny 节点");
        let shown = tiny.can_show_label(AVG_CHAR_PX);
        assert!(
            text.contains("tiny#run()V"),
            "无论是否有文本，身份键都要能从 <title> 里读到（§13.4）"
        );
        assert_eq!(
            text.contains(">tiny#run()V<"),
            shown,
            "文本可显示性与宽度判据必须一致"
        );
    }

    #[test]
    fn uncomparable_width_is_never_silently_redrawn() {
        // 根是容器（§6.5）：它不进可见矩形集合，也就不会画一条占满全宽的白条。
        let data = dataset(&[(&["a"], 5.0)]);
        let layout =
            Layout::compute(&data.tree, &data.basis, LayoutOptions::new(500.0)).expect("可布局");
        assert!(!layout.rects[data.tree.root].visible);
        let text = to_svg(&data, &layout);
        assert!(!text.contains("profile-root"), "容器节点不作为数据块出现");
    }

    #[test]
    fn diff_colors_follow_the_six_states_with_neutral_unmatched() {
        assert_eq!(band_color(DiffBand::Increased), "#de2d26");
        assert_eq!(band_color(DiffBand::Decreased), "#31a354");
        assert_eq!(band_color(DiffBand::Unchanged), "#969696");
        assert_ne!(
            band_color(DiffBand::Unmatched),
            band_color(DiffBand::Unchanged),
            "「没配上」与「没变化」在图上必须可分（§9.5 末句）"
        );
        assert!(band_color(DiffBand::Added).starts_with('#'));
    }

    #[test]
    fn xml_special_characters_cannot_break_the_document() {
        let data = dataset(&[(&["a<b>&c\"d"], 4.0)]);
        let layout =
            Layout::compute(&data.tree, &data.basis, LayoutOptions::new(600.0)).expect("可布局");
        let text = to_svg(&data, &layout);
        assert!(!text.contains("a<b>"), "裸的 < > 会破坏文档");
        assert!(text.contains("&lt;") && text.contains("&gt;") && text.contains("&amp;"));
        assert_eq!(text.matches("<svg").count(), 1);
    }

    #[test]
    fn label_truncation_never_loses_the_identity() {
        assert_eq!(truncate_label("short", 100.0), "short");
        let cut = truncate_label("averylongmethodname", 20.0);
        assert!(cut.chars().count() <= (20.0 / AVG_CHAR_PX).floor() as usize);
        assert!(cut.ends_with('.'));
        assert_eq!(
            truncate_label("abcdef", 6.0),
            "",
            "放不下就整体不显示，不截一个字母"
        );
    }
}
