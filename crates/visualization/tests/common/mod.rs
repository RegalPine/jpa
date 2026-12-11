//! 四个集成测试文件共用的构造 helper（§5.1 的输入只有 domain 对象，所以 helper
//! 也只造 domain 对象——不在测试里伪造可视化层的类型来「配合」被测代码）。
//!
//! 放在 `tests/common/` 子目录里是为了让 cargo 不把它当成第 5 个测试二进制。
//! `#![allow(dead_code)]` 是必需的：每个测试二进制都会链接整个模块，用不到的
//! helper 会在 `-D warnings` 下变成死码告警。

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use jpa_domain::ids::{RecordingId, StackId};
use jpa_domain::profile::{
    Frame, FrameProvenance, FrameType, JavaFrameIdentity, NativeFrameIdentity, ProfileType,
    SampleWeight, Stack, StackStatus, SymbolizationStatus, WeightSemantics, WeightUnit,
};
use jpa_visualization::flame::{
    FlameGraphDataset, FlameTreeBuilder, RootMode, StackDirection, WeightBasis,
};

/// workspace 根（本文件在 `crates/visualization/tests/`）。
pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("workspace 根")
}

pub fn collapsed_path(dir: &str, file: &str) -> PathBuf {
    root()
        .join("tests/fixtures/profile")
        .join(dir)
        .join("raw")
        .join(file)
}

/// 一条 collapsed 记录：帧链 + 权重。
#[derive(Debug, Clone)]
pub struct Collapsed {
    pub frames: Vec<String>,
    pub weight: f64,
}

/// 读 collapsed 文本。与 `crates/analysis-cpu/tests/golden_aggregation.rs` 同一
/// 最小形状（`f1;f2;…;fn weight`），刻意不共用代码——PoC/分析/可视化三层若都依赖
/// 同一个读取器，读取器的 bug 就再也暴露不出来。
pub fn read_collapsed(path: &Path) -> Vec<Collapsed> {
    let raw = std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("读不到 {}: {error}", path.display()));
    let mut out = Vec::new();
    for (number, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (chain, weight) = trimmed
            .rsplit_once(' ')
            .unwrap_or_else(|| panic!("第 {} 行缺权重列: {trimmed}", number + 1));
        let weight: f64 = weight
            .parse()
            .unwrap_or_else(|error| panic!("第 {} 行权重不是数字 {weight}: {error}", number + 1));
        out.push(Collapsed {
            frames: chain.split(';').map(str::to_string).collect(),
            weight,
        });
    }
    out
}

/// 只给类名/方法名的 Java 帧：够上 §18.1-5 的身份门槛（带 class_identity 与
/// 描述符），因此建树时会落成 `Java` 档而不是 `Unknown`。
pub fn java_frame(index: usize, name: &str) -> Frame {
    let mut frame = Frame::new(
        format!("{name}#{index}"),
        index as u32,
        FrameType::MethodFrame,
    );
    frame.symbolization_status = SymbolizationStatus::Resolved;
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

/// 只有符号名的帧：§18.1-5 意义上「不足以当身份」，必须落成 `Unknown`。
pub fn symbol_only_frame(index: usize, symbol: &str) -> Frame {
    let mut frame = Frame::new(
        format!("{symbol}#{index}"),
        index as u32,
        FrameType::MethodFrame,
    );
    frame.symbol_name = Some(symbol.to_string());
    frame
}

/// 带 Build ID 的 native 帧（domain 认为这样才可定位，§7.4 第 1/3 项）。
pub fn native_frame(index: usize, module: &str, symbol: &str) -> Frame {
    let mut frame = Frame::new(
        format!("{symbol}#{index}"),
        index as u32,
        FrameType::NativeFrame,
    );
    frame.symbol_name = Some(symbol.to_string());
    frame.native_identity = Some(NativeFrameIdentity {
        module: Some(module.to_string()),
        symbol_name: Some(symbol.to_string()),
        build_id: Some(format!("build-{module}")),
        instruction_offset: None,
        symbol_file: None,
        symbolization: SymbolizationStatus::Resolved,
    });
    frame
}

///  recovered inline 帧：§18.4-6 要求推断帧与直接观测帧在图上可区分。
pub fn inline_frame(index: usize, name: &str) -> Frame {
    let mut frame = java_frame(index, name);
    frame.inline_status = FrameProvenance::RecoveredInlineFrame;
    frame
}

/// 一条被截断的栈：§6.4 要求它照旧建树但带 `incomplete`。
pub fn truncated_stack(names: &[&str]) -> Stack {
    let mut stack = stack_of(
        names
            .iter()
            .enumerate()
            .map(|(index, name)| java_frame(index, name))
            .collect(),
    );
    stack.stack_status = StackStatus::Truncated;
    stack.truncation_reason = Some("unwind depth limit".to_string());
    stack
}

pub fn stack_of(frames: Vec<Frame>) -> Stack {
    let mut stack = Stack::new(StackId::new(), RecordingId::new(), 0);
    for frame in frames {
        stack.push_frame(frame);
    }
    assert!(stack.counts_are_consistent(), "helper 自己就得满足 §18.4-1");
    stack
}

pub fn java_stack(names: &[&str]) -> Stack {
    stack_of(
        names
            .iter()
            .enumerate()
            .map(|(index, name)| java_frame(index, name))
            .collect(),
    )
}

/// 建一套（recording, builder）：口径三件套由调用方给，helper 不猜。
pub fn builder(
    unit: WeightUnit,
    semantics: WeightSemantics,
    profile_type: ProfileType,
) -> FlameTreeBuilder {
    FlameTreeBuilder::new(
        RecordingId::new(),
        profile_type,
        WeightBasis::Aggregated { unit, semantics },
        unit,
        semantics,
    )
}

pub fn count_builder() -> FlameTreeBuilder {
    builder(
        WeightUnit::Count,
        WeightSemantics::SampleCount,
        ProfileType::CpuSampling,
    )
}

pub fn count_weight(value: f64) -> SampleWeight {
    SampleWeight::raw(value, WeightUnit::Count, WeightSemantics::SampleCount)
}

/// 灌入若干条 `(帧链, 权重)` 并产出数据集（默认根形态 + 根在前）。
pub fn dataset_of(paths: &[(&[&str], f64)]) -> FlameGraphDataset {
    let mut b = count_builder();
    let recording = b.context().recording_id;
    for (names, weight) in paths {
        let mut stack = java_stack(names);
        stack.recording_id = recording;
        b.absorb_stack(&stack, Some(&count_weight(*weight)))
            .expect("同口径不该被拒");
    }
    FlameGraphDataset::from_builder(b, "ds")
}

/// 把 collapsed 行灌成一棵火焰树（供 fixture 对账用例复用）。
///
/// 根形态与方向由调用方指定：同一批数据在 `ProfileRoot` 与 `ThreadRoot` 下得到的
/// 节点数不同，对账用例必须能说清自己用的是哪一种。
pub fn dataset_from_collapsed(
    rows: &[Collapsed],
    root_mode: RootMode,
    direction: StackDirection,
) -> FlameGraphDataset {
    let mut out = count_builder().root_mode(root_mode).direction(direction);
    let recording = out.context().recording_id;
    for row in rows {
        let mut stack = Stack::new(StackId::new(), recording, row.frames.len() as u32);
        for (index, name) in row.frames.iter().enumerate() {
            let mut frame = java_frame(index, name);
            frame.frame_index = index as u32;
            stack.push_frame(frame);
        }
        stack.recording_id = recording;
        out.absorb_stack(&stack, Some(&count_weight(row.weight)))
            .expect("fixture 的权重口径必须与建树器一致");
    }
    FlameGraphDataset::from_builder(out, "ds-golden")
}

/// 按展示名找节点（可能多个：同名不同路径）。
pub fn nodes_named(tree: &jpa_visualization::flame::FlameTree, label: &str) -> Vec<usize> {
    tree.nodes
        .iter()
        .filter(|node| node.display_name == label)
        .map(|node| node.node_id)
        .collect()
}
