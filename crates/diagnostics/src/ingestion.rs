//! `diagnostics::ingestion` —— agent 事件的接收与规范化（`JPA-05-002 §19.1` 的 `ingestion/`）。
//!
//! 两个文件的分工照 §19.4 与 §13 的切分，**不按「谁解析哪几个字节」切**：
//!
//! - [`receiver`] —— §19.4 通信协议**七项**的落码处：版本协商、消息长度限制、
//!   身份校验、批量事件传输、背压、连接恢复、任务取消；同时是 §13.6 六项可靠性
//!   指标的第一现场（`Event Sequence` / `Dropped Event Count` / `Buffer Overflow Count`）；
//! - [`normalizer`] —— 把 [`receiver`] 交出的定长记录重建为 §8.1 的 14 字段
//!   `MethodEvent`，并执行 §13.4 的**五**条丢弃策略与 §13.6 剩余三项指标。
//!
//! # 为什么接收面不建在 collector 侧
//!
//! 依赖倒置（crate 头注释）禁止本 crate 认 `jpa-collector-*` 具体实现；agent 的
//! 事件通道属于「诊断语义」而不是「采集适配」——同一批事件既没有 JMX/JFR/Attach
//! 的任何形状，也不该被塞进 `BridgeResponse`（那是 JMX 桥的请求-应答语义）。
//! 复用只发生在**协议常量**层：帧上限与主版本号直接引用
//! `jpa_collector_core::protocol`，本模块不重复写数字。
//!
//! # §19.4 的「具体通信方式由 JPA-07 技术架构确定」如何落地
//!
//! JPA-07 没有为 agent 通道另立一份协议文档（已核实全仓 `JPA-07-*` 无 agent IPC 节），
//! 因此本层交付的是**与传输载体无关的帧语义**：`feed()` 收的是字节流切片，
//! 上层可以给它 socket、pipe 或文件（`crates/agent-jvmti/src/jvmti_agent.c` 的
//! `write_frame` 与这里逐字节同源，见偏差 **D-196**）。这样「换传输」不会连带改
//! 协议判定，而七项要求全部有用例钉住——缺任何一项的实现都只能红在测试里。

pub mod normalizer;
pub mod receiver;

pub use normalizer::{
    decode_batch, normalize_batch, BusinessThreadConstraint, DecodedBatch, DecodedRecord,
    DictionaryEntry, DropAction, DropDecision, DropPolicy, MethodDictionary, NormalizedBatch,
    Normalizer, NormalizerReport, RateWindow, RejectReason, Rejection, BUFFER_STRATEGIES,
    BUSINESS_THREAD_PROHIBITIONS, DROP_EVERYTHING, DROP_STRATEGIES, UNKNOWN_METHOD_DISCLOSES,
};
pub use receiver::{
    build_batch, build_bye, build_cancel_ack, build_discard, build_hello, build_record,
    encode_command, encode_frame, hello_cap, record_flag, record_kind, record_offset, AgentBatch,
    AgentBye, AgentCancelAck, AgentDiscard, AgentHello, CloseCause, CollectorStatus,
    CompletenessIndicator, CtlCommand, CtlKind, EventRecord, FrameKind, Ingested, Receiver,
    ReceiverPhase, ReceiverPolicy, ReliabilitySnapshot, ResumeVerdict, StopCause, TransportStatus,
    BUILD_MAX, FRAME_HEADER_BYTES, FRAME_MAGIC, HELLO_FIXED_BYTES, INSTANCE_BYTES,
    RECORD_FIELD_COUNT, STOP_GLOBAL_BYTES, STOP_PROBE_BYTES, TOKEN_BYTES,
};
