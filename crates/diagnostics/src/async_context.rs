//! `async_context` —— 异步上下文关联模型（`JPA-05-002 §19.1` 的 `async_context/`）。
//!
//! 本目录只有一个文件（`context.rs`），这不是偷懒而是规范原文：§19.1 的树里
//! `async_context/` 下**只列了 `context.rs`**。异步场景、上下文模型、Trace 关联
//! 三件事在 §11 与 §12 是连在一起写的（§12.3 的关联方式优先级直接服务于 §11.3 的
//! `Trace Context` 字段），拆成两个文件就会把同一张判据表复制两遍。

pub mod context;

pub use context::{
    async_link_quality, correlate, AsyncContextId, AsyncExecutionContext, AsyncScenario,
    CorrelationEvidence, CorrelationQuality, CorrelationRoute, PropagationStatus, TraceContext,
    SCENARIO_COUNT,
};
