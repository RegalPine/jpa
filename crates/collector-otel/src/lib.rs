//! `jpa-collector-otel` —— OTLP/HTTP 接收侧 collector（JPA-03-009 §17/§18；P7 计划
//! §Stage 1 建档、§Stage 8 落地实现；接 P6 挂账 **D-92**「不建 `collector-otel`」）。
//!
//! # 本 crate 当前的交付状态
//!
//! **Stage 1 脚手架**：不交付任何类型。Stage 8 的交付面被计划 §Stage 8 逐条限定：
//!
//! | 面 | 交付 | 明确不做 |
//! |---|---|---|
//! | 传输 | **只做 OTLP/HTTP 接收**：`std::net::TcpListener` + 独立 OS 线程 + 有界 `sync_channel` | gRPC receiver（需 HTTP/2 + protobuf 代码生成，与口径 O4 冲突） |
//! | 请求 | 解析 `POST /v1/traces` 的头部；`Content-Type: application/x-protobuf \| application/json`、`Content-Length` | **分块传输明确拒绝**；TLS 不做 |
//! | 产物 | 请求体原样落 `raw_artifact`，交 `application` 调 `parser-otel` 解码 | **collector 不解码** |
//! | 信号 | Metrics / Logs 计数显式 `Unsupported`（沿用 P6 **D-94** 口径） | — |
//! | 绑定 | 只监听 `127.0.0.1`，端口 0 起 + 实际端口回读；监听失败给 `UNAVAILABLE` | 不静默、不自动换端口重试 |
//!
//! # 两条纪律
//!
//! 1. **不给 tokio 开 `net` feature**（计划 §Stage 1 原文「不赌 socket2 闭包」）：
//!    本 crate 里出现 `tokio::net` 就是把「零新增外部依赖」变成「赌传递依赖恰好可用」。
//! 2. **网络暴露面按未交付披露**（`JPA-05-001 §12` 之外）：只监听回环不等于已具备
//!    生产可用的传输安全，报告里不得写成「支持 OTLP 接入」而不带这三条限制。
//!
//! # 依赖纪律
//!
//! 只允许 `jpa-collector-core` + `jpa-kernel` + `jpa-domain` + tokio；
//! **不得依赖 `jpa-parser-otel`**（只收字节不解码），不得引 tonic/prost/
//! opentelemetry-proto/hyper/axum（口径 **O4**）。
//!
//! # 模块表（Stage 8 交付面）
//!
//! | 模块 | 职责 | 规范锚点 |
//! |---|---|---|
//! | [`config`] | §14.1 十条上限的所有者标注与校验（四条落本层、六条点名交 parser-otel，另有两条自加护栏单列） | JPA-03-009 §14.1 |
//! | [`http`] | 请求行与头部解析、拒绝码表、响应构造（先拒后读、不可重试面） | §14.1/§14.2 |
//! | [`signals`] | 三类信号的交付状态与计数（Metrics/Logs 显式 `Unsupported`） | §13、P6 D-94 |
//! | [`receiver`] | 回环 `TcpListener` + 独立线程 + 有界 `sync_channel` 的接收面 | §17.1/§19.1 |
//! | [`artifact`] | 原始载荷落盘与 `raw_artifact` 十列投影（§4.4 四项必录） | §17.4/§4.4 |
//! | [`adapter`] | `impl Collector for OtelCollector`：拉/推落差、幂等台账、关停结果 | JPA-09-003 §4.4.1 |

#![forbid(unsafe_code)]

pub mod adapter;
pub mod artifact;
pub mod config;
pub mod http;
pub mod receiver;
pub mod signals;

pub use adapter::{OtelCollector, ADAPTER, DISPLAY_NAME, MAX_RECEIVERS};
pub use artifact::{OtelArtifact, ProtocolCompat, RawArtifactRow};
pub use config::{LimitOwner, ReceiverConfig, LIMIT_TABLE};
pub use receiver::{BoundReceiver, Incoming, OtelHttpReceiver, ReceiverState, ReceiverStats};
pub use signals::{SignalCounts, SignalKind};
