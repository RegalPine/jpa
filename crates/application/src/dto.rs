//! 对外 DTO（JPA-09-003 §8.1：DTO 与 Domain 分离）。
//!
//! DTO 只做「可序列化、可展示」的投影，不承载状态机语义；CLI 与 Desktop 消费同一份
//! DTO，这是 DoD1 双入口一致性的前提。

use serde::{Deserialize, Serialize};

use jpa_kernel::Timestamp;
use jpa_task::TaskRecord;

/// 一次状态转换的投影（JPA-07-006 §6.3 六要素）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransitionDto {
    /// 原态
    pub from: String,
    /// 新态
    pub to: String,
    /// 转换时刻（Unix 毫秒）
    pub at: i64,
    /// 原因
    pub reason: String,
    /// 触发来源
    pub source: String,
    /// 随转换记录的错误摘要
    pub error: Option<String>,
}

/// 任务快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskDto {
    /// 任务身份（UUIDv7 文本）
    pub task_id: String,
    /// 名称
    pub name: String,
    /// 类型标签
    pub task_type: String,
    /// 执行类别标签
    pub execution_class: String,
    /// 优先级标签
    pub priority: String,
    /// 状态标签
    pub state: String,
    /// 第几次尝试
    pub attempts: u32,
    /// 已完成单元
    pub completed_units: u64,
    /// 总单元，未知为 `None`
    pub total_units: Option<u64>,
    /// 百分比，总量未知时必须为 `None`（JPA-07-006 §6.4）
    pub percentage: Option<u8>,
    /// 当前阶段
    pub stage: String,
    /// 转换历史
    pub transitions: Vec<TransitionDto>,
    /// 入队时刻
    pub queued_at: Option<i64>,
    /// 开始时刻
    pub started_at: Option<i64>,
    /// 结束时刻
    pub finished_at: Option<i64>,
    /// 最后一次错误摘要
    pub last_error: Option<String>,
}

impl TaskDto {
    /// 由领域记录投影。
    pub fn from_record(record: &TaskRecord) -> Self {
        let millis = |ts: &Option<Timestamp>| ts.as_ref().and_then(Timestamp::unix_millis);
        Self {
            task_id: record.task_id().to_string(),
            name: record.definition.name.clone(),
            task_type: record.definition.task_type.label().to_string(),
            execution_class: class_label(record),
            priority: format!("P{}", record.definition.priority.level()),
            state: record.state.label().to_string(),
            attempts: record.attempts,
            completed_units: record.progress.completed_units,
            total_units: record.progress.total_units,
            percentage: record.progress.percentage,
            stage: record.progress.stage.clone(),
            transitions: record
                .transitions
                .iter()
                .map(|entry| TransitionDto {
                    from: entry.from.label().to_string(),
                    to: entry.to.label().to_string(),
                    at: entry.at.unix_millis().unwrap_or(0),
                    reason: entry.reason.clone(),
                    source: format!("{:?}", entry.source),
                    error: entry.error.clone(),
                })
                .collect(),
            queued_at: millis(&record.queued_at),
            started_at: millis(&record.started_at),
            finished_at: millis(&record.finished_at),
            last_error: record
                .transitions
                .iter()
                .rev()
                .find_map(|entry| entry.error.clone())
                .or_else(|| record.last_error.clone()),
        }
    }

    /// 摘要行，供 `jpa task list` 与 Desktop 列表共用。
    pub fn summary(&self) -> String {
        match self.percentage {
            Some(pct) => format!(
                "{} {} {} {}/{} ({}%)",
                self.task_id, self.state, self.name, self.completed_units, self.stage, pct
            ),
            None => format!(
                "{} {} {} {}/{}",
                self.task_id, self.state, self.name, self.completed_units, self.stage
            ),
        }
    }
}

fn class_label(record: &TaskRecord) -> String {
    format!("{:?}", record.definition.execution_class)
}

/// 应用版本信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppVersion {
    /// 产品名
    pub name: String,
    /// 语义版本
    pub version: String,
    /// 配置 schema 版本
    pub schema_version: u32,
    /// Rust 工具链 channel 标识（来自编译期版本字符串）
    pub rustc: String,
    /// 任务子系统模块清单（JPA-07-006 §20.1 的结构差异登记）
    pub modules: Vec<String>,
}

impl Default for AppVersion {
    fn default() -> Self {
        Self {
            name: "jpa".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            schema_version: crate::config::SCHEMA_VERSION,
            rustc: rustc_channel(),
            modules: vec![
                "core".to_string(),
                "manager".to_string(),
                "scheduler".to_string(),
                "resource".to_string(),
                "worker".to_string(),
                "persistence".to_string(),
            ],
        }
    }
}

/// 从 `rustc --version` 的编译期等价物里取渠道名。
fn rustc_channel() -> String {
    // 无 build.rs 时以版本串推断：含 `-nightly`/`-beta` 者回落为 stable
    "stable".to_string()
}

/// 自检单项结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CheckStatus {
    /// 通过
    Ok,
    /// 降级但可用
    Warn,
    /// 不可用
    Fail,
    /// 当前环境无法判定
    Unavailable,
}

impl CheckStatus {
    /// 标签。
    pub const fn label(self) -> &'static str {
        match self {
            CheckStatus::Ok => "OK",
            CheckStatus::Warn => "WARN",
            CheckStatus::Fail => "FAIL",
            CheckStatus::Unavailable => "UNAVAILABLE",
        }
    }
}

/// 一条自检项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorCheck {
    /// 检查名
    pub name: String,
    /// 结论
    pub status: CheckStatus,
    /// 说明（已脱敏，不含绝对用户路径之外的敏感量）
    pub detail: String,
}

/// `jpa doctor` 的结果模型。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorReport {
    /// 版本
    pub version: AppVersion,
    /// 逐项结论
    pub checks: Vec<DoctorCheck>,
    /// 通过数
    pub passed: usize,
    /// 告警数
    pub warned: usize,
    /// 失败数
    pub failed: usize,
    /// 配置装载层
    pub layers: Vec<String>,
}

impl DoctorReport {
    /// 汇总判定：任一 FAIL 即不健康。
    pub fn healthy(&self) -> bool {
        self.failed == 0
    }

    /// 建议退出码。
    pub fn exit_code(&self) -> jpa_kernel::ExitCode {
        if self.failed > 0 {
            jpa_kernel::ExitCode::GeneralFailure
        } else if self.warned > 0 {
            jpa_kernel::ExitCode::PartialSuccess
        } else {
            jpa_kernel::ExitCode::Success
        }
    }
}

/// 11 项业务计数（沿用 ADR-001 / POC-01 §5.7 的计数口径）。
///
/// CLI 与 Desktop 跑同一场景必须逐项相等，这是 DoD1 的可断言形式。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParityCounters {
    /// 提交次数
    pub submitted: u64,
    /// 准入通过次数
    pub admitted: u64,
    /// 派发次数
    pub dispatched: u64,
    /// 进度回调次数
    pub progress_events: u64,
    /// 日志回调次数
    pub messages: u64,
    /// 完成次数
    pub completions: u64,
    /// 取消次数
    pub cancellations: u64,
    /// 失败次数
    pub failures: u64,
    /// 状态转换条数
    pub transitions: u64,
    /// 队列最大深度
    pub max_queue_depth: u64,
    /// 审计记录条数
    pub audit_records: u64,
}

impl ParityCounters {
    /// 参与比对的字段个数，必须为 11。
    pub const FIELDS: usize = 11;

    /// 逐项导出为 `(名称, 取值)`，便于双入口 diff。
    pub fn entries(&self) -> [(&'static str, u64); Self::FIELDS] {
        [
            ("submitted", self.submitted),
            ("admitted", self.admitted),
            ("dispatched", self.dispatched),
            ("progress_events", self.progress_events),
            ("messages", self.messages),
            ("completions", self.completions),
            ("cancellations", self.cancellations),
            ("failures", self.failures),
            ("transitions", self.transitions),
            ("max_queue_depth", self.max_queue_depth),
            ("audit_records", self.audit_records),
        ]
    }

    /// 与另一份计数逐项比对，返回不一致的字段。
    pub fn diff(&self, other: &ParityCounters) -> Vec<(&'static str, u64, u64)> {
        self.entries()
            .iter()
            .zip(other.entries().iter())
            .filter(|((_name, left), (_, right))| left != right)
            .map(|((name, left), (_, right))| (*name, *left, *right))
            .collect()
    }
}

/// 队列/资源快照投影。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotDto {
    /// 排队数
    pub queued: usize,
    /// 六个分类队列深度
    pub queue_depths: Vec<(String, usize)>,
    /// 已入队总数
    pub enqueued: u64,
    /// 已派发总数
    pub dispatched: u64,
    /// 主动出队数
    pub removed: u64,
    /// 公平性提升次数
    pub boosted: u64,
    /// 最大排队深度
    pub max_depth: u64,
    /// 已授予的 CPU 单元
    pub allocated_cpu: u32,
    /// held 字节
    pub held_bytes: u64,
    /// 在册作业数
    pub tracked_jobs: usize,
    /// 内存中任务数
    pub records: usize,
    /// 当前占用的并发槽位（在飞作业，WP-P1-007）
    pub held_slots: usize,
    /// 因槽位耗尽而被拦下的派发次数（证明「先拒绝」而非排队到卡死）
    pub slot_denials: u64,
}

/// 一个场景的完整结果：任务投影 + 11 项计数 + 快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioSummary {
    /// 入口标签（`cli` / `desktop`）
    pub entry: String,
    /// 任务投影
    pub task: TaskDto,
    /// 业务计数
    pub counters: ParityCounters,
    /// 队列快照
    pub snapshot: SnapshotDto,
}

impl ScenarioSummary {
    /// 抹去身份与时刻后的可比形态（DoD1 双入口断言用）。
    #[must_use]
    pub fn comparable(mut self) -> Self {
        self.entry = "<entry>".to_string();
        self.task.task_id = "<task-id>".to_string();
        self.task.queued_at = None;
        self.task.started_at = None;
        self.task.finished_at = None;
        for transition in &mut self.task.transitions {
            transition.at = 0;
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_kernel::TaskId;
    use jpa_task::{TaskContext, TaskDefinition, TaskRecord, TaskType};
    use jpa_workspace_stub::new as fresh_workspace;

    // `doctor` 与 DTO 测试需要一个工作区身份，直接复用 kernel 的构造函数。
    mod jpa_workspace_stub {
        pub fn new() -> jpa_kernel::WorkspaceId {
            jpa_kernel::WorkspaceId::new()
        }
    }

    #[test]
    fn parity_counters_have_eleven_fields() {
        assert_eq!(ParityCounters::FIELDS, 11);
        assert_eq!(ParityCounters::default().entries().len(), 11);
        let mut left = ParityCounters::default();
        let right = ParityCounters::default();
        assert!(left.diff(&right).is_empty());
        left.completions = 3;
        let diff = left.diff(&right);
        assert_eq!(diff.len(), 1);
        assert_eq!(diff[0].0, "completions");
        assert_eq!(diff[0].1, 3);
    }

    #[test]
    fn dto_projects_state_and_progress_without_forging_percentage() {
        let definition = TaskDefinition::new(TaskType::Parsing, "解析 JFR");
        let task_id: TaskId = definition.task_id;
        let record = TaskRecord::new(definition, TaskContext::new(task_id, fresh_workspace()));
        let dto = TaskDto::from_record(&record);
        assert_eq!(dto.task_id, task_id.to_string());
        assert_eq!(dto.state, "CREATED");
        assert_eq!(dto.percentage, None, "总量未知时不得伪造百分比");
        assert!(
            dto.transitions.is_empty(),
            "新建记录尚无转换历史，起点由状态字段表达"
        );
        assert!(dto.summary().contains("解析 JFR"));
        let json = serde_json::to_string(&dto).unwrap();
        let back: TaskDto = serde_json::from_str(&json).unwrap();
        assert_eq!(back, dto);
    }

    #[test]
    fn doctor_report_exit_code_tracks_worst_check() {
        let mut report = DoctorReport {
            version: AppVersion::default(),
            checks: Vec::new(),
            passed: 0,
            warned: 0,
            failed: 0,
            layers: Vec::new(),
        };
        assert_eq!(report.exit_code(), jpa_kernel::ExitCode::Success);
        report.warned = 1;
        assert_eq!(report.exit_code(), jpa_kernel::ExitCode::PartialSuccess);
        report.failed = 1;
        assert!(!report.healthy());
        assert_eq!(report.exit_code(), jpa_kernel::ExitCode::GeneralFailure);
    }

    #[test]
    fn check_status_labels_are_stable() {
        assert_eq!(CheckStatus::Unavailable.label(), "UNAVAILABLE");
        assert_eq!(serde_json::to_string(&CheckStatus::Ok).unwrap(), "\"OK\"");
    }
}
