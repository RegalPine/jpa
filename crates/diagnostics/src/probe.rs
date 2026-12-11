//! `probe` —— 方法探针的数据模型、选择、台账与生命周期（`JPA-05-002 §19.1` 的
//! `probe/{probe,selector,registry,lifecycle}` 四文件）。
//!
//! 四个文件的分工（顺序即调用顺序）：
//!
//! 1. [`probe`]（同名内层文件）定义数据模型：[`probe::MethodProbe`]、
//!    [`probe::ProbeState`] 七态、[`probe::MethodEventKind`]（§20.1 的 `ENTRY/EXIT/EXCEPTION`）；
//! 2. [`selector`] 把「类名 + 方法名 + 描述符」解析成**可采信**的
//!    [`domain::method::MethodIdentity`] 清单，并在这里完成 `-g` 判定；
//! 3. [`registry`] 是唯一持有探针状态的台账（状态机 + 历史），别的模块只读它；
//! 4. [`lifecycle`] 持有 §19.3 的 `ProbeInstaller` / `ProbeController`，
//!    负责装载 / 激活 / 停止 / 移除 / 超时 / 失败恢复——计划原文：
//!    「装载/卸载/超时/失败恢复全走 `diagnostics::probe::lifecycle`」。
//!
//! # 为什么 `-g` 判定住在 selector 而不是 lifecycle
//!
//! 「这个类能不能追」是**选择**问题（选出来就不该把不能追的交给装载器），
//! 而「装上去之后发生了什么」才是生命周期问题。放反了会出现两种坏形状：
//! 装载器收到一堆注定 `UNSUPPORTED` 的请求（浪费一次 retransform），
//! 或者 `UNSUPPORTED` 只在错误消息里出现、台账上却记成 `Failed`（伪造了失败原因）。

pub mod lifecycle;
// `JPA-05-002 §19.1` 的树里这个文件就叫 `probe/probe.rs`，不因为撞名而改名：
// 「模块节序逐字取 §19.1」是计划 §Stage 7 的硬要求，改一处就等于把它判成可选项。
#[allow(clippy::module_inception)]
pub mod probe;
pub mod registry;
pub mod selector;

pub use lifecycle::{
    Deadline, ProbeController, ProbeInstaller, ProbeLifecycle, RemovalReport, SafeStopReport,
    StopOutcome, TimeoutLayer, TimeoutPolicy,
};
pub use probe::{
    MethodEventKind, MethodProbe, ProbeId, ProbeInstallResult, ProbeOperation, ProbeRemovalResult,
    ProbeState, SamplingStrategy,
};
pub use registry::{
    is_legal, reactivatable_states, DeclareOutcome, ProbeEntry, ProbeRegistry, StateChange,
};
pub use selector::{
    ClassInventory, ClassNamePatternSelector, KnownClass, KnownMethod, MethodSelector,
    SelectionReport,
};
