//! 跨模块稳定契约（JPA-09-003 §4.1.3）。
//!
//! 这里放置「被多个 Crate 共享、且一旦发布就不能随意改动」的接口与数据结构：
//! 采集契约、解析契约、事件模型与进度回调。P1 阶段先落地与任务系统直接相关的契约，
//! 采集/解析契约随 P2 的 `parser-*`、`storage` 补齐。
//!
//! 依赖约束：只依赖 `kernel` 与 `domain`，不得依赖 `application` 或任何产品入口。

#![forbid(unsafe_code)]
#![warn(missing_docs)]

/// Tool Contract（JPA-06-003 §6 能力契约、§14 错误处理）：P9 Stage 2 落位
/// （入口文档 C4/**D-308**）。
///
/// 这里只有**契约数据**——`ToolDescriptor` / `CapabilityInput-Output` /
/// `ResultStatus` 八态 / `EvidenceRef` / 错误码全集，三个入口（CLI、Desktop、
/// Skill）共享同一份序列化面；`Capability` trait 与 router 住在 `agent-core`。
pub mod tool;

/// 产品版本对象（JPA-07-010 §4.3 九类 + §4.4 统一版本信息）：P9 Stage 8 落位
/// （入口文档 **C5** / **D-344**）。
///
/// 与下面的 `EventVersions`（数据侧五类版本，JPA-09-003 §8.4）是**两个轴**：
/// 那一套描述「这份数据是谁产出的」，本模块描述「这个安装制品里的每个构件是多少」。
pub mod version;

use jpa_kernel::{
    Confidence, DataSourceId, DatasetId, EventId, Severity, TaskId, Timestamp, VersionInfo,
};

/// 统一事件模型（JPA-09-004 §9.3 POC-06 结论、JPA-04-001 §5）。
///
/// 事件时间与采集时间必须分离，避免把「工具读到数据的时刻」当成「事情发生的时刻」。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct UnifiedEvent {
    /// 事件身份
    pub event_id: EventId,
    /// 事件类型（来源原生类型，保留可回溯性）
    pub event_type: String,
    /// 来源标识
    pub source: EventSource,
    /// 事件发生时间
    pub event_time: Timestamp,
    /// 采集/解析时间
    pub collected_at: Timestamp,
    /// 关联主体（JVM 实例、线程、方法等），无法关联时为 `None` 并保持 unlinked
    pub subject: Option<EntityRef>,
    /// 事件负载
    pub payload: serde_json::Value,
    /// 版本快照，用于复现
    pub versions: EventVersions,
}

/// 事件的来源描述。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EventSource {
    /// 数据源
    pub data_source_id: DataSourceId,
    /// 来源类别标签
    pub kind: String,
    /// 是否已回指原始载体（file + byte range / event index）
    pub traceable: bool,
}

/// 事件关联到的领域实体引用。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EntityRef {
    /// 实体类别（`jvm_instance` / `thread` / `method` / `dataset` …）
    pub kind: String,
    /// 实体标识文本
    pub key: String,
    /// 数据集归属
    pub dataset_id: DatasetId,
    /// 关联方法（`time-window` / `explicit-id` / `heuristic` …）
    pub method: String,
    /// 关联置信度
    pub confidence: Confidence,
}

/// 一条事件携带的版本上下文（JPA-09-003 §8.4）。
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct EventVersions {
    /// Schema 版本
    #[serde(default)]
    pub schema: Option<VersionInfo>,
    /// 产出方版本
    #[serde(default)]
    pub producer: Option<VersionInfo>,
    /// 解析器版本
    #[serde(default)]
    pub parser: Option<VersionInfo>,
}

/// 进度回调契约（ADR-001 §5.7）。
///
/// CLI 与 Desktop 各自实现本 trait，业务链路完全共用；
/// Application 层不得反向依赖任何 UI 框架。
pub trait ProgressSink: Send + Sync + 'static {
    /// 任务进度更新。
    fn on_progress(&self, task_id: TaskId, progress: &TaskProgress);

    /// 任务日志/诊断输出。
    fn on_message(&self, task_id: TaskId, level: Severity, message: &str);

    /// 任务结束（成功、失败或取消均会回调一次）。
    fn on_finish(&self, task_id: TaskId, outcome: TaskOutcome);
}

/// 进度快照。`percentage` 在总量未知时必须为 `None`（JPA-07-006 §6.4）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskProgress {
    /// 已完成量
    pub done: u64,
    /// 总量，未知为 `None`
    pub total: Option<u64>,
    /// 百分比，仅在总量已知时给出
    pub percentage: Option<u8>,
    /// 阶段说明
    pub stage: String,
}

impl TaskProgress {
    /// 构造进度并自动计算百分比；总量未知时百分比为 `None`。
    pub fn new(done: u64, total: Option<u64>, stage: impl Into<String>) -> Self {
        let percentage = total.filter(|t| *t > 0).map(|t| {
            let ratio = (done as f64) / (t as f64);
            (ratio.clamp(0.0, 1.0) * 100.0) as u8
        });
        Self {
            done,
            total,
            percentage,
            stage: stage.into(),
        }
    }

    /// 未知总量的进度（JPA-07-006 §6.4 要求百分比不可伪造）。
    pub fn indeterminate(done: u64, stage: impl Into<String>) -> Self {
        Self {
            done,
            total: None,
            percentage: None,
            stage: stage.into(),
        }
    }
}

/// 任务结束状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskOutcome {
    /// 成功完成
    Succeeded,
    /// 部分成功
    PartiallySucceeded(String),
    /// 失败
    Failed(String),
    /// 已取消
    Cancelled,
}

/// 空实现，用于不需要进度的场景（单元测试与后台批处理）。
#[derive(Debug, Default, Clone, Copy)]
pub struct NullProgressSink;

impl ProgressSink for NullProgressSink {
    fn on_progress(&self, _task_id: TaskId, _progress: &TaskProgress) {}
    fn on_message(&self, _task_id: TaskId, _level: Severity, _message: &str) {}
    fn on_finish(&self, _task_id: TaskId, _outcome: TaskOutcome) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentage_is_absent_when_total_unknown() {
        let p = TaskProgress::indeterminate(7, "parsing");
        assert_eq!(p.percentage, None);
        let q = TaskProgress::new(5, Some(10), "indexing");
        assert_eq!(q.percentage, Some(50));
        assert_eq!(TaskProgress::new(0, Some(0), "empty").percentage, None);
        assert_eq!(
            TaskProgress::new(30, Some(10), "overshoot").percentage,
            Some(100)
        );
    }

    #[test]
    fn event_keeps_event_time_and_collection_time_apart() {
        let event_time = Timestamp::from_unix_millis(1_700_000_000_000);
        let collected_at = Timestamp::from_unix_millis(1_700_000_005_000);
        let event = UnifiedEvent {
            event_id: EventId::new(),
            event_type: "jdk.ExecutionSample".to_string(),
            source: EventSource {
                data_source_id: DataSourceId::new(),
                kind: "JFR".to_string(),
                traceable: true,
            },
            event_time: event_time.clone(),
            collected_at: collected_at.clone(),
            subject: None,
            payload: serde_json::json!({"stackDepth": 12}),
            versions: EventVersions::default(),
        };
        assert_ne!(event.event_time, event.collected_at);
        assert!(event.subject.is_none(), "无法关联的事件必须保持 unlinked");
        let json = serde_json::to_string(&event).unwrap();
        assert!(
            json.contains("\"event_time\"") && json.contains("\"collected_at\""),
            "{json}"
        );
        let back: UnifiedEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(back, event);
    }

    #[test]
    fn null_sink_accepts_all_callbacks() {
        let sink = NullProgressSink;
        let id = TaskId::new();
        sink.on_progress(id, &TaskProgress::indeterminate(1, "x"));
        sink.on_message(id, Severity::Info, "hello");
        sink.on_finish(id, TaskOutcome::Succeeded);
    }
}
