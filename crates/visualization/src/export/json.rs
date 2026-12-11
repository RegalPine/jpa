//! JSON 导出（JPA-04-003 §14.4）。
//!
//! # 七要素一个都不能少
//!
//! §14.4 要求 JSON 保留「节点身份 / 权重 / 层级 / 布局 / Profile 元数据 / 数据质量 /
//! 来源信息」。前四者容易写全，后三者最常被省——而省掉的后果是下游把一份降级数据
//! 当成可信结论转发出去。所以 [`to_json`] 无条件写入 `profile`、`quality`、
//! `provenance` 三段，并把 [`crate::flame::FlameGraphDataset::legend`] 的口径行与
//! [`crate::layout::WeightAccounting`] 的权重账一起落盘：读取方不需要拿到原数据集
//! 就能判断这张图能说什么。
//!
//! # 手写而不是 `serde_json::to_string`
//!
//! `serde_json` 只在 `[dev-dependencies]` 里（零新增外部依赖是本阶段硬约束，生产
//! 依赖表由架构守护读 cargo metadata 真实图守住）。因此这里做纯字符串生成，代价是
//! 必须自己处理转义与非有限数：[`json_string`] 处理引号、反斜杠与控制字符，
//! [`json_number`] 把 NaN/inf 写成 `null`——JSON 没有 NaN 字面量，直接写会产出
//! 一份非法文件。

use crate::flame::{
    format_weight, frame_type_tag, FlameGraphDataset, FlameNode, FrameIdentity, WeightBasis,
};
use crate::layout::{Layout, LayoutWarning, WeightAccounting};

/// 导出结构版本（与 `analysis_version` 一起构成读取方的兼容判据）。
///
/// 只在整个文档的**字段增删**时递增；口径变化由 `analysis_version` 承担。
pub const EXPORT_SCHEMA: &str = "jpa-flame-json/1";

/// 数据集 → JSON 文本。
///
/// `layout` 为 `None` 时 `layout` 段是 `null`（而不是缺键），但 `nodes` 仍覆盖
/// 全部节点——§13.4 末条禁止因为画不出来就把节点从统计里删掉。
#[must_use]
pub fn to_json(dataset: &FlameGraphDataset, layout: Option<&Layout>) -> String {
    let tree = &dataset.tree;
    let root_total = tree.root_total();
    let nodes: Vec<&FlameNode> = tree
        .nodes
        .iter()
        .filter(|node| node.node_id != tree.root)
        .collect();
    let mut out = String::with_capacity(nodes.len() * 260 + 2048);
    out.push_str("{\n");
    out.push_str(&line(1, "export_schema", &json_string(EXPORT_SCHEMA)));
    out.push_str(&line(
        1,
        "analysis_version",
        &json_string(&dataset.analysis_version),
    ));
    out.push_str(&line(1, "unit", &json_string(&dataset.basis.unit_label())));

    // ---- Profile 元数据（§14.4 第五项）----
    out.push_str(&format!("{}\"profile\": {{\n", indent(1)));
    out.push_str(&line(2, "dataset_id", &json_string(&dataset.dataset_id)));
    out.push_str(&line(
        2,
        "recording_id",
        &json_string(&dataset.recording_id.to_string()),
    ));
    out.push_str(&line(
        2,
        "profile_type",
        &json_string(crate::flame::profile_type_tag(dataset.profile_type)),
    ));
    out.push_str(&line(2, "basis", &basis_json(&dataset.basis)));
    out.push_str(&line(
        2,
        "time_range",
        &dataset
            .time_range
            .map_or("null".to_string(), |(start, end)| {
                format!("{{ \"start\": {start}, \"end\": {end} }}")
            }),
    ));
    out.push_str(&line(
        2,
        "thread_scope",
        &json_string(&dataset.thread_scope),
    ));
    out.push_str(&line(
        2,
        "filter_scope",
        &json_string(&dataset.filter_scope),
    ));
    out.push_str(&line(
        2,
        "stack_direction",
        &json_string(dataset.direction.tag()),
    ));
    out.push_str(&last(2, "root_mode", &json_string(dataset.root_mode.tag())));
    out.push_str("\n},\n");

    // ---- 图形说明（§12.4 六项统计解释，键序由 legend() 固定）----
    out.push_str(&format!("{}\"legend\": {{\n", indent(1)));
    let legend = dataset.legend();
    for (index, (key, value)) in legend.iter().enumerate() {
        if index + 1 == legend.len() {
            out.push_str(&last(2, key, &json_string(value)));
        } else {
            out.push_str(&line(2, key, &json_string(value)));
        }
    }
    out.push_str("\n},\n");

    // ---- 数据质量（§14.4 第六项 + §12.1 七提示）----
    let quality = &dataset.quality;
    out.push_str(&format!("{}\"quality\": {{\n", indent(1)));
    out.push_str(&line(2, "grade", &json_string(dataset.grade().tag())));
    out.push_str(&line(
        2,
        "missing_samples",
        &quality.missing_samples.to_string(),
    ));
    out.push_str(&line(
        2,
        "truncated_stacks",
        &quality.truncated_stacks.to_string(),
    ));
    out.push_str(&line(
        2,
        "unresolved_frames",
        &quality.unresolved_frames.to_string(),
    ));
    out.push_str(&line(
        2,
        "unknown_frames",
        &quality.unknown_frames.to_string(),
    ));
    out.push_str(&line(
        2,
        "threads_incomplete",
        &quality.threads_incomplete.to_string(),
    ));
    out.push_str(&line(
        2,
        "time_range_incomplete",
        &quality.time_range_incomplete.to_string(),
    ));
    out.push_str(&line(
        2,
        "weight_uncertain",
        &quality.weight_uncertain.to_string(),
    ));
    out.push_str(&line(2, "disclosure", &json_array(&quality.notes)));
    out.push_str(&last(2, "hints", &dataset.quality.hint_count().to_string()));
    out.push_str("\n},\n");

    // ---- 来源信息（§14.4 第七项）----
    out.push_str(&line(1, "provenance", &json_array(&dataset.provenance)));

    // ---- 建树事实（§12.1 的可解释性证据）----
    let stats = &tree.stats;
    out.push_str(&format!("{}\"totals\": {{\n", indent(1)));
    out.push_str(&line(2, "root_total", &json_number(root_total)));
    out.push_str(&line(2, "node_count", &tree.node_count().to_string()));
    out.push_str(&line(2, "max_depth", &tree.max_depth.to_string()));
    out.push_str(&line(2, "frames_seen", &stats.frames_seen.to_string()));
    out.push_str(&line(2, "frames_merged", &stats.frames_merged.to_string()));
    out.push_str(&line(
        2,
        "zero_weight_nodes",
        &stats.zero_weight_nodes.to_string(),
    ));
    out.push_str(&line(
        2,
        "incomplete_nodes",
        &stats.incomplete_nodes.to_string(),
    ));
    out.push_str(&line(
        2,
        "truncated_stacks",
        &stats.truncated_stacks.to_string(),
    ));
    out.push_str(&line(
        2,
        "refused_stacks",
        &stats.refused_stacks.to_string(),
    ));
    out.push_str(&line(
        2,
        "invalid_weights",
        &stats.invalid_weights.to_string(),
    ));
    out.push_str(&last(
        2,
        "stacks_absorbed",
        &stats.stacks_absorbed.to_string(),
    ));
    out.push_str("\n},\n");

    // ---- 布局（§14.4 第四项）----
    out.push_str(&line(
        1,
        "layout",
        &layout
            .map(layout_json)
            .unwrap_or_else(|| "null".to_string()),
    ));

    // ---- 节点：身份 + 权重 + 层级（§14.4 第一~三项）----
    out.push_str(&format!("{}\"nodes\": [\n", indent(1)));
    for (index, node) in nodes.iter().enumerate() {
        out.push_str(&node_json(
            node,
            root_total,
            layout,
            index + 1 == nodes.len(),
        ));
    }
    out.push_str("\n  ]\n}\n");
    out
}

/// 节点身份对象的 JSON（§5.3 的稳定身份，不是展示名）。
#[must_use]
pub fn identity_json(identity: &FrameIdentity) -> String {
    format!(
        "{{ \"kind\": {}, \"key\": {}, \"label\": {}, \"resolved\": {} }}",
        json_string(identity.kind_tag()),
        json_string(&identity.key()),
        json_string(&identity.label()),
        identity.is_resolved()
    )
}

/// 权重口径对象的 JSON（§7.2：单位与语义必须一起写，否则数值没有意义）。
#[must_use]
pub fn basis_json(basis: &WeightBasis) -> String {
    match basis {
        WeightBasis::Aggregated { unit, semantics } => format!(
            "{{ \"kind\": \"AGGREGATED\", \"unit\": {}, \"semantics\": {}, \"usable_as_width\": true }}",
            json_string(crate::flame::unit_tag(*unit)),
            json_string(crate::flame::semantics_tag(*semantics))
        ),
        WeightBasis::DeclaredEstimate { basis, unit } => format!(
            "{{ \"kind\": \"DECLARED_ESTIMATE\", \"estimate_basis\": {}, \"unit\": {}, \"usable_as_width\": true }}",
            json_string(basis),
            json_string(crate::flame::unit_tag(*unit))
        ),
        WeightBasis::CountOnly => format!(
            "{{ \"kind\": {}, \"usable_as_width\": false }}",
            json_string("COUNT_ONLY")
        ),
    }
}

/// 权重账对象（§8.7 末句：降级后必须能说出去了多少 Self）。
#[must_use]
pub fn accounting_json(accounting: &WeightAccounting) -> String {
    format!(
        "{{ \"laid_out_self\": {}, \"aggregated_self\": {}, \"hidden_self\": {}, \"root_total\": {}, \"drawn\": {}, \"undrawn\": {}, \"conserved\": {} }}",
        json_number(accounting.laid_out_self),
        json_number(accounting.aggregated_self),
        json_number(accounting.hidden_self),
        json_number(accounting.root_total),
        accounting.drawn,
        accounting.undrawn,
        accounting.is_conserved()
    )
}

/// 字符串的 JSON 字面量。
#[must_use]
pub fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            // 控制字符必须转义，否则产出的是非法 JSON
            other if (other as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", other as u32));
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// 数值的 JSON 字面量；非有限值写成 `null`（JSON 无 NaN/inf 字面量）。
#[must_use]
pub fn json_number(value: f64) -> String {
    if value.is_finite() {
        format_weight(value)
    } else {
        "null".to_string()
    }
}

fn json_array(items: &[String]) -> String {
    if items.is_empty() {
        return "[]".to_string();
    }
    let inner: Vec<String> = items.iter().map(|item| json_string(item)).collect();
    format!("[{}]", inner.join(", "))
}

fn indent(level: usize) -> String {
    " ".repeat(level * 2)
}

/// 一行「键: 值,」
fn line(level: usize, key: &str, value: &str) -> String {
    format!("{}\"{key}\": {value},\n", indent(level))
}

/// 对象里最后一行「键: 值」（不带逗号）
fn last(level: usize, key: &str, value: &str) -> String {
    format!("{}\"{key}\": {value}\n", indent(level))
}

fn layout_json(layout: &Layout) -> String {
    let options = &layout.options;
    let mut warnings: Vec<String> = layout
        .warnings
        .iter()
        .map(|warning| match warning {
            LayoutWarning::ChildrenExceedParent { node_id, .. } => {
                format!("CHILDREN_EXCEED_PARENT:{node_id}")
            }
            LayoutWarning::NormalizedFractionalWeight { count } => {
                format!("FRACTIONAL_WEIGHT:{count}")
            }
            LayoutWarning::SubPixelWeight { count } => format!("SUB_PIXEL:{count}"),
        })
        .collect();
    // 警告本身也要稳定序，否则同一份数据两次导出只差在行序上。
    warnings.sort_unstable();
    format!(
        "{{ \"width_px\": {}, \"height_px\": {}, \"row_height_px\": {}, \"orientation\": {}, \"view\": {}, \"order\": {}, \"min_node_px\": {}, \"depth_limit\": {}, \"collapsed\": {}, \"unit\": {}, \"accounting\": {}, \"warnings\": {} }}",
        json_number(f64::from(options.width_px)),
        json_number(f64::from(layout.height_px)),
        json_number(f64::from(options.row_height_px)),
        json_string(options.orientation.tag()),
        json_string(match options.view {
            crate::layout::View::Total => "TOTAL",
            crate::layout::View::SelfOverlay => "SELF_OVERLAY",
        }),
        json_string(options.order.tag()),
        json_number(f64::from(options.min_node_px)),
        options
            .depth_limit
            .map_or("null".to_string(), |limit| limit.to_string()),
        options.collapsed.len(),
        json_string(&layout.unit_label),
        accounting_json(&layout.accounting),
        json_array(&warnings),
    )
}

fn node_json(node: &FlameNode, root_total: f64, layout: Option<&Layout>, is_final: bool) -> String {
    let total_percentage = node.percentage_of(root_total);
    let self_percentage = total_percentage
        .filter(|_| node.total_weight > 0.0 && node.self_weight.is_finite())
        .map(|percent| percent * node.self_weight / node.total_weight);
    let rect = layout.and_then(|layout| layout.rects.get(node.node_id));
    let mut out = format!("{}{{\n", indent(2));
    out.push_str(&line(3, "node_id", &node.node_id.to_string()));
    out.push_str(&line(3, "identity", &identity_json(&node.identity)));
    out.push_str(&line(
        3,
        "parent",
        &node
            .parent
            .map_or("null".to_string(), |parent| parent.to_string()),
    ));
    out.push_str(&line(3, "depth", &node.depth.to_string()));
    out.push_str(&line(
        3,
        "children",
        &format!(
            "[{}]",
            node.children
                .iter()
                .map(|child| child.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    ));
    out.push_str(&line(
        3,
        "frame_type",
        &json_string(frame_type_tag(node.frame_type)),
    ));
    out.push_str(&line(3, "inline", &node.inline.to_string()));
    out.push_str(&line(3, "incomplete", &node.incomplete.to_string()));
    out.push_str(&format!("{}\"weight\": {{\n", indent(3)));
    out.push_str(&line(4, "self", &json_number(node.self_weight)));
    out.push_str(&line(4, "total", &json_number(node.total_weight)));
    out.push_str(&line(4, "self_samples", &node.self_samples.to_string()));
    out.push_str(&line(4, "total_samples", &node.total_samples.to_string()));
    out.push_str(&line(
        4,
        "unit",
        &json_string(&layout.map_or_else(
            || "UNAVAILABLE".to_string(),
            |layout| layout.unit_label.clone(),
        )),
    ));
    out.push_str(&line(
        4,
        "total_percentage",
        &total_percentage.map_or("null".to_string(), |value| format!("{value:.4}")),
    ));
    out.push_str(&line(
        4,
        "self_percentage",
        &self_percentage.map_or("null".to_string(), |value| format!("{value:.4}")),
    ));
    out.push_str(&last(
        4,
        "self_ratio",
        &json_number(if node.total_weight > 0.0 {
            node.self_weight / node.total_weight
        } else {
            0.0
        }),
    ));
    out.push_str(&format!("{}}},\n", indent(3)));
    out.push_str(&format!(
        "{}\"layout\": {}",
        indent(3),
        rect.map_or("null".to_string(), |rect| {
            format!(
                "{{ \"x\": {}, \"y\": {}, \"width\": {}, \"height\": {}, \"visible\": {}, \"hidden_by\": {}, \"self_ratio\": {} }}",
                json_number(f64::from(rect.x)),
                json_number(f64::from(rect.y)),
                json_number(f64::from(rect.width)),
                json_number(f64::from(rect.height)),
                rect.visible,
                rect.hidden_by
                    .map_or("null".to_string(), |hidden| json_string(hidden.tag())),
                json_number(f64::from(rect.inner_ratio))
            )
        })
    ));
    out.push('\n');
    out.push_str(&indent(2));
    out.push('}');
    if !is_final {
        out.push(',');
    }
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flame::{FlameTreeBuilder, RootMode};
    use crate::layout::LayoutOptions;
    use jpa_domain::ids::{RecordingId, StackId};
    use jpa_domain::profile::{
        Frame, FrameType, JavaFrameIdentity, ProfileType, SampleWeight, Stack, SymbolizationStatus,
        WeightSemantics, WeightUnit,
    };

    fn frame(name: &str, descriptor: Option<&str>) -> Frame {
        let mut frame = Frame::new(name.to_string(), 0, FrameType::MethodFrame);
        frame.java_identity = Some(JavaFrameIdentity {
            class_identity: Some(name.to_string()),
            class_loader_identity: None,
            class_name: Some(name.to_string()),
            method_name: Some("run".to_string()),
            method_descriptor: descriptor.map(str::to_string),
            class_version: None,
            code_location: None,
            symbolization: SymbolizationStatus::Resolved,
        });
        frame
    }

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
        )
        .root_mode(RootMode::ProfileRoot);
        for (path, weight) in [(&["a", "b"][..], 7.0f64), (&["a", "c", "d"][..], 3.0)].iter() {
            let mut stack = Stack::new(StackId::new(), recording, path.len() as u32);
            for (index, name) in path.iter().enumerate() {
                let mut entry = frame(name, Some("(I)V"));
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
        let mut out = FlameGraphDataset::from_builder(builder, "ds-json");
        out.provenance = vec!["tests/fixtures/profile/GD-P12".to_string()];
        out
    }

    /// §14.4 逐项落地：七个要素必须能被读回来。
    #[test]
    fn json_preserves_the_seven_declared_elements() {
        let data = dataset();
        let layout = Layout::compute(&data.tree, &data.basis, LayoutOptions::new(1200.0))
            .expect("有宽度口径就能布局");
        let text = to_json(&data, Some(&layout));
        let value: serde_json::Value = serde_json::from_str(&text).expect("必须是合法 JSON");
        assert_eq!(value["export_schema"], EXPORT_SCHEMA);
        assert!(value["analysis_version"].is_string(), "口径版本");
        assert_eq!(value["unit"], "NANOSECONDS", "§7.3 单位");
        // 1 节点身份
        let nodes = value["nodes"].as_array().expect("nodes 是数组");
        assert_eq!(nodes.len(), data.tree.node_count() - 1);
        for node in nodes {
            assert!(node["identity"]["key"].is_string(), "节点身份");
            assert!(node["identity"]["kind"].is_string());
            // 2 权重
            assert!(node["weight"]["self"].is_number(), "权重");
            assert!(node["weight"]["total"].is_number());
            assert_eq!(node["weight"]["unit"], "NANOSECONDS");
            // 3 层级
            assert!(node["depth"].is_number(), "层级");
            assert!(node["children"].is_array());
            // 4 布局
            assert!(node["layout"].is_object(), "布局");
        }
        // 5 Profile 元数据
        assert_eq!(value["profile"]["basis"]["kind"], "AGGREGATED");
        assert!(value["profile"]["recording_id"].is_string());
        assert_eq!(value["profile"]["profile_type"], "CPU");
        // 6 数据质量
        assert!(value["quality"]["grade"].is_string(), "数据质量");
        assert!(value["quality"]["hints"].is_number());
        // 7 来源信息
        assert_eq!(
            value["provenance"][0], "tests/fixtures/profile/GD-P12",
            "来源"
        );
        assert!(value["layout"]["accounting"]["conserved"].is_boolean());
        assert_eq!(value["legend"]["WEIGHT_UNIT"], "NANOSECONDS");
    }

    #[test]
    fn json_without_layout_still_lists_every_node() {
        let data = dataset();
        let value: serde_json::Value =
            serde_json::from_str(&to_json(&data, None)).expect("合法 JSON");
        assert!(value["layout"].is_null());
        assert_eq!(
            value["nodes"].as_array().expect("nodes").len(),
            data.tree.node_count() - 1,
            "§13.4：没有布局也不减统计"
        );
        assert!(value["nodes"]
            .as_array()
            .expect("nodes")
            .iter()
            .all(|node| node["layout"].is_null()));
    }

    #[test]
    fn json_is_byte_identical_across_runs() {
        let data = dataset();
        let layout =
            Layout::compute(&data.tree, &data.basis, LayoutOptions::new(900.0)).expect("可布局");
        assert_eq!(to_json(&data, Some(&layout)), to_json(&data, Some(&layout)));
    }

    #[test]
    fn escaping_never_produces_invalid_json() {
        // collapsed 文件里确实会出现引号/反斜杠/分号：转义失败会让整份导出不可读。
        let recording = RecordingId::new();
        let basis = WeightBasis::Aggregated {
            unit: WeightUnit::Count,
            semantics: WeightSemantics::SampleCount,
        };
        let mut builder = FlameTreeBuilder::new(
            recording,
            ProfileType::CpuSampling,
            basis,
            WeightUnit::Count,
            WeightSemantics::SampleCount,
        );
        let mut stack = Stack::new(StackId::new(), recording, 1);
        // 只给符号名、不给 Java 身份：这才是 §18.1-5 意义上的「只剩名字」，
        // 它必须落 UNKNOWN 档并让 `resolved` 为假，否则导出会把猜测当结论。
        let mut noisy = Frame::new("f-esc".to_string(), 0, FrameType::MethodFrame);
        noisy.symbol_name = Some("a\"b\\c;d\u{1}e".to_string());
        stack.push_frame(noisy);
        builder
            .absorb_stack(
                &stack,
                Some(&SampleWeight::raw(
                    2.0,
                    WeightUnit::Count,
                    WeightSemantics::SampleCount,
                )),
            )
            .expect("可吸收");
        let data = FlameGraphDataset::from_builder(builder, "ds-esc");
        let text = to_json(&data, None);
        let value: serde_json::Value = serde_json::from_str(&text).expect("转义后仍合法");
        let label = value["nodes"][0]["identity"]["label"]
            .as_str()
            .unwrap_or("");
        assert!(
            label.contains(';') && label.contains('"') && label.contains('\\'),
            "身份键与标签原样保留，实测 {label}"
        );
        // 只剩名字的帧不得冒充身份（§18.1-5）
        assert_eq!(value["nodes"][0]["identity"]["resolved"], false);
    }

    #[test]
    fn json_number_refuses_to_emit_nan() {
        assert_eq!(json_number(f64::NAN), "null");
        assert_eq!(json_number(f64::INFINITY), "null");
        assert_eq!(json_number(3.0), "3");
        assert_eq!(json_number(2.5), "2.500000");
    }

    #[test]
    fn json_string_escapes_the_json_significant_characters() {
        assert_eq!(json_string("a\"b"), "\"a\\\"b\"");
        assert_eq!(json_string("a\\b"), "\"a\\\\b\"");
        assert_eq!(json_string("a\u{1}b"), "\"a\\u0001b\"");
        assert_eq!(json_string("a\nb"), "\"a\\nb\"");
    }

    #[test]
    fn count_only_basis_is_marked_unusable_as_width() {
        // §7.1 的禁止读法必须在导出里也看得见，否则下游会把计数图当耗时图。
        let json = basis_json(&WeightBasis::CountOnly);
        let value: serde_json::Value = serde_json::from_str(&json).expect("合法片段");
        assert_eq!(value["kind"], "COUNT_ONLY");
        assert_eq!(value["usable_as_width"], false);
    }
}
