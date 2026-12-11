//! `diagnostics::result` —— 采集结果与分析输入的交接面（`JPA-05-002 §19.1` 的 `result/`）。
//!
//! §19.1 在这一目录只放一个文件（`result/artifact`），本层不自行加第二个：
//! 「结果」在这里的含义是**采集侧交给分析侧的那一份证据**，而不是磁盘上的产物文件——
//! 产物落库与引用形状住在 Stage 9（`domain::diagnostic::DiagnosticTask::artifact_refs`）。
//!
//! [`artifact`] 同时承载 §18.4 与 §18.5 两条职责边界的机器可判形式：
//! 前者用 [`artifact::TraceMetric::owner`] 分区十二项指标，
//! 后者用 [`artifact::SpanMapping`] 拦住「把方法事件直接当 Span」。

pub mod artifact;

pub use artifact::{
    judge_health, span_mapping_census, AverageRequest, HealthVerdict, MetricOwner, ProbeArtifact,
    ProbeHealth, RunStats, SilencePolicy, SpanMapping, TraceMetric, METRIC_COUNT, TRACE_METRICS,
};
