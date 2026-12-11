//! 三个集成测试文件共用的构造 helper。
//!
//! 放在 `tests/common/` 子目录里是为了让 cargo 不把它当成第 4 个测试二进制。
//! `#![allow(dead_code)]` 是必需的：每个测试二进制都会链接整个模块，用不到的
//! helper 会在 `-D warnings` 下变成死代码告警。

#![allow(dead_code)]

use std::collections::HashMap;

use jpa_analysis_method::callgraph::{CallAnalyzer, CallGraph, NodeKey};
use jpa_analysis_method::identity::SymbolContext;
use jpa_domain::ids::{ClassLoaderId, RecordingId, StackId};
use jpa_domain::kernel::JvmInstanceId;
use jpa_domain::profile::{
    Frame, FrameType, JavaFrameIdentity, SampleWeight, Stack, SymbolizationStatus, WeightSemantics,
    WeightUnit,
};

pub fn jvm() -> JvmInstanceId {
    JvmInstanceId::new()
}

pub fn loader() -> ClassLoaderId {
    ClassLoaderId::new()
}

/// 一个 Java 方法帧：`class` 用点分名（`internal_form` 会转成斜杠形式）。
pub fn java_frame(
    index: u32,
    class: &str,
    method: &str,
    descriptor: Option<&str>,
    loader_text: &str,
) -> Frame {
    let mut frame = Frame::new(
        format!("{class}.{method}#{index}"),
        index,
        FrameType::MethodFrame,
    );
    frame.symbol_name = Some(format!("{}.{}", class.replace('/', "."), method));
    frame.symbolization_status = SymbolizationStatus::Resolved;
    frame.java_identity = Some(JavaFrameIdentity {
        class_identity: Some(format!("0x{}", index + 1)),
        class_loader_identity: Some(loader_text.to_string()),
        class_name: Some(class.replace('/', ".")),
        method_name: Some(method.to_string()),
        method_descriptor: descriptor.map(str::to_string),
        class_version: Some("65.0".to_string()),
        code_location: None,
        symbolization: SymbolizationStatus::Resolved,
    });
    frame
}

/// 一个 native 帧：不带任何 Java 身份，因此只会得到匿名节点，不冒充方法。
pub fn native_frame(index: u32, symbol: &str) -> Frame {
    let mut frame = Frame::new(format!("{symbol}#{index}"), index, FrameType::NativeFrame);
    frame.symbol_name = Some(symbol.to_string());
    frame.instruction_pointer = Some(0x1000 + u64::from(index));
    frame
}

/// 为一批 `(ClassLoader 文本, 内部名, 类定义版本)` 建立绑定上下文。
///
/// 同一个 ClassLoader 文本在本上下文里永远映射到同一个 `ClassLoaderId`——否则
/// 「多 ClassLoader 同名类」这一维就被 helper 自己抹平了。
///
/// 需要跨两份图对齐身份的用例（差分）必须共用**同一个**上下文并 `clone`：
/// 重建上下文会换掉 JVM 实例与 ClassLoader 标识，而两者都是身份分量
/// （JPA-04-008 §4.2），逐身份就对不上了。
pub fn context_for(bindings: &[(&str, &str, u64)]) -> SymbolContext {
    let mut context = SymbolContext::new(jvm());
    let mut loaders: HashMap<String, ClassLoaderId> = HashMap::new();
    for (loader_text, internal_name, version) in bindings {
        let id = *loaders.entry((*loader_text).to_string()).or_default();
        context.register_loader(loader_text, id);
        context.bind_class(loader_text, internal_name, id, *version, "65.0");
    }
    context
}

/// 只登记 ClassLoader、不做任何类绑定：用来验「没有映射证据就不给身份」。
pub fn loader_only_context(loader_text: &str) -> SymbolContext {
    let mut context = SymbolContext::new(jvm());
    context.register_loader(loader_text, loader());
    context
}

pub fn stack_of(frames: Vec<Frame>) -> Stack {
    let mut stack = Stack::new(StackId::new(), RecordingId::new(), 0);
    for frame in frames {
        stack.push_frame(frame);
    }
    assert!(stack.counts_are_consistent(), "helper 自己就得满足 §18.4-1");
    stack
}

/// 以 Java 帧序列建栈（全部绑到同一个 ClassLoader 文本）。
pub fn java_stack(names: &[(&str, &str, &str)], loader_text: &str) -> Stack {
    stack_of(
        names
            .iter()
            .enumerate()
            .map(|(index, (class, method, descriptor))| {
                java_frame(index as u32, class, method, Some(descriptor), loader_text)
            })
            .collect(),
    )
}

pub fn cpu_weight(value: f64) -> SampleWeight {
    SampleWeight::raw(
        value,
        WeightUnit::Millisecond,
        WeightSemantics::CpuTimeEstimate,
    )
}

pub fn wall_weight(value: f64) -> SampleWeight {
    SampleWeight::raw(
        value,
        WeightUnit::Nanosecond,
        WeightSemantics::WallTimeEstimate,
    )
}

/// 把若干条栈灌进分析器（统一权重），返回分析器本身。
pub fn absorb_all(context: SymbolContext, stacks: &[Stack], weight: &SampleWeight) -> CallAnalyzer {
    let mut analyzer = CallAnalyzer::new(context);
    for stack in stacks {
        analyzer.absorb_stack(stack, Some(weight));
    }
    analyzer
}

/// 某个图节点键的展示名（断言消息用）。
pub fn key_label(graph: &CallGraph, label: &str) -> Option<NodeKey> {
    graph
        .keys()
        .into_iter()
        .find(|key| key.label() == label)
        .cloned()
}
