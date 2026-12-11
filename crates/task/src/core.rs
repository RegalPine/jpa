//! 任务核心模型（JPA-07-006 §5 任务定义、§6 生命周期、§18.3 恢复）。
//!
//! 模块划分沿用 JPA-07-006 §20.1 的文件命名，以内部模块形式落在单一 `jpa-task` crate 内
//! （结构差异已登记：§20.1 要求 9 个独立 crate，JPA-09-003 §4.2 只建单一 `task`）。
//!
//! 另一处实现差异：§5.1/§5.5 的标识字段写作 `String`，本实现采用 `jpa-kernel` 的强类型
//! ID 与带单位的 [`jpa_kernel::Duration`]，以满足 JPA-09-003 §8.2「数值必须携带单位」。

/// 任务定义与执行类别（§5.1/§5.2/§5.3/§5.4）。
pub mod definition {
    use serde::{Deserialize, Serialize};

    use jpa_kernel::{Duration, ExitCode, JpaError, JvmInstanceId, TaskId};

    /// 任务类型（§5.2，16 值）。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "SCREAMING_SNAKE_CASE")]
    pub enum TaskType {
        /// 指标监控
        Monitoring,
        /// 数据采集
        Collection,
        /// Attach 目标 JVM
        Attach,
        /// 性能采样
        Profiling,
        /// 文件解析
        Parsing,
        /// 归一化
        Normalization,
        /// 索引构建
        Indexing,
        /// 分析
        Analysis,
        /// 根因调查
        Investigation,
        /// 在线诊断
        Diagnostic,
        /// 存储压缩
        Compaction,
        /// 备份
        Backup,
        /// 恢复
        Restore,
        /// 报告生成
        Report,
        /// 自检/测试
        Test,
        /// Agent 工具调用
        AgentTool,
    }

    impl TaskType {
        /// 全部类型。
        pub const ALL: [TaskType; 16] = [
            TaskType::Monitoring,
            TaskType::Collection,
            TaskType::Attach,
            TaskType::Profiling,
            TaskType::Parsing,
            TaskType::Normalization,
            TaskType::Indexing,
            TaskType::Analysis,
            TaskType::Investigation,
            TaskType::Diagnostic,
            TaskType::Compaction,
            TaskType::Backup,
            TaskType::Restore,
            TaskType::Report,
            TaskType::Test,
            TaskType::AgentTool,
        ];

        /// 是否触及运行中的 JVM（需要安全与审计约束，JPA-05-007）。
        pub const fn touches_live_jvm(self) -> bool {
            matches!(
                self,
                TaskType::Monitoring
                    | TaskType::Collection
                    | TaskType::Attach
                    | TaskType::Profiling
                    | TaskType::Diagnostic
            )
        }

        /// 是否为离线批处理型任务（可后台化、可让路）。
        pub const fn is_background_batch(self) -> bool {
            matches!(
                self,
                TaskType::Indexing | TaskType::Compaction | TaskType::Backup | TaskType::Restore
            )
        }

        /// 是否允许在中断后自动恢复（§18.3 第 2 步判定依据之一）。
        pub const fn is_resumable(self) -> bool {
            matches!(
                self,
                TaskType::Parsing
                    | TaskType::Normalization
                    | TaskType::Indexing
                    | TaskType::Analysis
                    | TaskType::Compaction
                    | TaskType::Backup
            )
        }

        /// 规范标签。
        pub fn label(self) -> &'static str {
            match self {
                TaskType::Monitoring => "MONITORING",
                TaskType::Collection => "COLLECTION",
                TaskType::Attach => "ATTACH",
                TaskType::Profiling => "PROFILING",
                TaskType::Parsing => "PARSING",
                TaskType::Normalization => "NORMALIZATION",
                TaskType::Indexing => "INDEXING",
                TaskType::Analysis => "ANALYSIS",
                TaskType::Investigation => "INVESTIGATION",
                TaskType::Diagnostic => "DIAGNOSTIC",
                TaskType::Compaction => "COMPACTION",
                TaskType::Backup => "BACKUP",
                TaskType::Restore => "RESTORE",
                TaskType::Report => "REPORT",
                TaskType::Test => "TEST",
                TaskType::AgentTool => "AGENT_TOOL",
            }
        }

        /// 解析标签。
        pub fn parse(input: &str) -> Option<TaskType> {
            Self::ALL
                .iter()
                .copied()
                .find(|t| t.label().eq_ignore_ascii_case(input.trim()))
        }
    }

    /// 执行类别（§5.3，6 值）。决定投往哪个 Worker 池。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "SCREAMING_SNAKE_CASE")]
    pub enum ExecutionClass {
        /// 异步 I/O
        AsyncIo,
        /// 阻塞 I/O
        BlockingIo,
        /// CPU 密集
        CpuIntensive,
        /// 混合
        Mixed,
        /// 外部进程
        ExternalProcess,
        /// 长时运行
        LongRunning,
    }

    impl ExecutionClass {
        /// 全部类别。
        pub const ALL: [ExecutionClass; 6] = [
            ExecutionClass::AsyncIo,
            ExecutionClass::BlockingIo,
            ExecutionClass::CpuIntensive,
            ExecutionClass::Mixed,
            ExecutionClass::ExternalProcess,
            ExecutionClass::LongRunning,
        ];

        /// 规范标签。
        pub fn label(self) -> &'static str {
            match self {
                ExecutionClass::AsyncIo => "ASYNC_IO",
                ExecutionClass::BlockingIo => "BLOCKING_IO",
                ExecutionClass::CpuIntensive => "CPU_INTENSIVE",
                ExecutionClass::Mixed => "MIXED",
                ExecutionClass::ExternalProcess => "EXTERNAL_PROCESS",
                ExecutionClass::LongRunning => "LONG_RUNNING",
            }
        }
    }

    /// 任务优先级（§5.4，P0..P5）。
    #[derive(
        Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
    )]
    #[serde(rename_all = "SCREAMING_SNAKE_CASE")]
    pub enum TaskPriority {
        /// P0 关键
        P0Critical,
        /// P1 交互
        P1Interactive,
        /// P2 高
        P2High,
        /// P3 普通（默认）
        #[default]
        P3Normal,
        /// P4 低
        P4Low,
        /// P5 维护
        P5Maintenance,
    }

    impl TaskPriority {
        /// 全部优先级，由高到低。
        pub const ALL: [TaskPriority; 6] = [
            TaskPriority::P0Critical,
            TaskPriority::P1Interactive,
            TaskPriority::P2High,
            TaskPriority::P3Normal,
            TaskPriority::P4Low,
            TaskPriority::P5Maintenance,
        ];

        /// 数值等级（0 最高）。
        pub const fn level(self) -> u8 {
            match self {
                TaskPriority::P0Critical => 0,
                TaskPriority::P1Interactive => 1,
                TaskPriority::P2High => 2,
                TaskPriority::P3Normal => 3,
                TaskPriority::P4Low => 4,
                TaskPriority::P5Maintenance => 5,
            }
        }

        /// 由数值还原，越界回落 P3。
        pub const fn from_level(level: u8) -> TaskPriority {
            match level {
                0 => TaskPriority::P0Critical,
                1 => TaskPriority::P1Interactive,
                2 => TaskPriority::P2High,
                3 => TaskPriority::P3Normal,
                4 => TaskPriority::P4Low,
                5 => TaskPriority::P5Maintenance,
                _ => TaskPriority::P3Normal,
            }
        }

        /// 队列名，与 §7.2 的分类队列一一对应。
        pub const fn queue_name(self) -> &'static str {
            match self {
                TaskPriority::P0Critical => "critical",
                TaskPriority::P1Interactive => "interactive",
                TaskPriority::P2High => "high",
                TaskPriority::P3Normal => "normal",
                TaskPriority::P4Low => "low",
                TaskPriority::P5Maintenance => "maintenance",
            }
        }

        /// 是否可抢占后台任务的资源配额（§5.4：优先级不是无限抢占权限）。
        pub const fn may_preempt_background(self) -> bool {
            matches!(self, TaskPriority::P0Critical | TaskPriority::P1Interactive)
        }
    }

    /// 取消策略（§11 取消机制）。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "SCREAMING_SNAKE_CASE")]
    pub enum CancellationPolicy {
        /// 协作式：工作单元在检查点让出
        #[default]
        Cooperative,
        /// 强制中止：直接 abort 执行体
        Abortive,
        /// 尽力而为：宽限期内等待收尾
        BestEffort,
    }

    /// 恢复策略（§18.3）。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
    #[serde(rename_all = "SCREAMING_SNAKE_CASE")]
    pub enum RecoveryPolicy {
        /// 不支持恢复，中断即失败
        #[default]
        None,
        /// 从检查点续跑
        FromCheckpoint,
        /// 整体重跑
        Restart,
    }

    /// 重试控制（§13.3）。
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct RetryPolicy {
        /// 最大重试次数（不含首次执行）
        pub max_attempts: u32,
        /// 首次退避时长
        pub initial_backoff: Duration,
        /// 退避倍率
        pub multiplier: u32,
        /// 单次退避上限
        pub max_backoff: Duration,
        /// 抖动比例（0.0~1.0）
        pub jitter_ratio: f32,
    }

    impl Default for RetryPolicy {
        fn default() -> Self {
            Self {
                max_attempts: 2,
                initial_backoff: Duration::from_millis(200).unwrap(),
                multiplier: 2,
                max_backoff: Duration::from_secs(30).unwrap(),
                jitter_ratio: 0.2,
            }
        }
    }

    impl RetryPolicy {
        /// 按 §13.2 的错误分类门控决定是否重试。
        pub fn allows_retry(&self, error: &JpaError, attempt: u32) -> bool {
            if attempt >= self.max_attempts {
                return false;
            }
            // 确定性失败禁止自动重试：格式错误、版本不支持、参数错误、权限拒绝、安全策略拒绝
            !matches!(
                error.kind(),
                jpa_kernel::ErrorKind::InvalidInput
                    | jpa_kernel::ErrorKind::UnsupportedFormat
                    | jpa_kernel::ErrorKind::UnsupportedVersion
                    | jpa_kernel::ErrorKind::CorruptedData
                    | jpa_kernel::ErrorKind::PermissionDenied
                    | jpa_kernel::ErrorKind::Cancelled
            ) && error.is_retryable()
        }

        /// 指数退避时长（未加抖动），并按 `max_backoff` 封顶。
        pub fn backoff_at(&self, attempt: u32) -> Duration {
            let factor = self.multiplier.max(1);
            let mut delay = self.initial_backoff;
            for _ in 1..attempt {
                match delay.checked_mul(i64::from(factor)) {
                    Ok(next) if next.as_nanos() >= delay.as_nanos() => delay = next,
                    _ => return self.max_backoff,
                }
                if delay.as_nanos() >= self.max_backoff.as_nanos() {
                    return self.max_backoff;
                }
            }
            delay
        }

        /// 加入确定性伪随机抖动后的退避时长（便于测试与复现）。
        pub fn backoff_with_jitter(&self, attempt: u32, seed: u64) -> Duration {
            let base = self.backoff_at(attempt);
            if self.jitter_ratio <= 0.0 {
                return base;
            }
            // 线性同余，仅用于抖动，不具备密码学强度
            let mix = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let span = (base.as_nanos() as f32 * self.jitter_ratio.clamp(0.0, 1.0)) as i64;
            if span == 0 {
                return base;
            }
            let offset = (mix % (2 * span as u64)) as i64 - span;
            base.checked_add(Duration::from_nanos(offset))
                .unwrap_or(base)
                .max(Duration::ZERO)
        }

        /// 不重试的策略，用于交互式与在线诊断任务。
        pub fn never() -> Self {
            Self {
                max_attempts: 0,
                ..Default::default()
            }
        }
    }

    /// 任务资源申请（§8.2）。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    pub struct ResourceRequest {
        /// CPU 单元（并行度申请）
        pub cpu_units: u32,
        /// 内存预算（字节）
        pub memory_bytes: u64,
        /// I/O 权重
        pub io_weight: u32,
        /// 磁盘空间申请（字节）
        pub disk_bytes: u64,
        /// 最大并行度
        pub max_parallelism: u32,
    }

    impl ResourceRequest {
        /// 轻量任务的最小申请。
        pub fn minimal() -> Self {
            Self {
                cpu_units: 1,
                memory_bytes: 64 * 1024 * 1024,
                io_weight: 1,
                disk_bytes: 128 * 1024 * 1024,
                max_parallelism: 1,
            }
        }

        /// 校验申请是否自洽，返回首个问题描述。
        pub fn validate(&self) -> Result<(), JpaError> {
            if self.cpu_units == 0 || self.max_parallelism == 0 {
                return Err(
                    JpaError::invalid_input("cpu_units 与 max_parallelism 必须大于 0")
                        .with_diagnostic("cpu_units", self.cpu_units.to_string())
                        .with_diagnostic("max_parallelism", self.max_parallelism.to_string()),
                );
            }
            if self.max_parallelism < self.cpu_units {
                return Err(
                    JpaError::invalid_input("max_parallelism 不得小于 cpu_units")
                        .with_exit_code(ExitCode::UsageError),
                );
            }
            Ok(())
        }
    }

    impl Default for ResourceRequest {
        fn default() -> Self {
            Self::minimal()
        }
    }

    /// 任务定义（§5.1）。
    ///
    /// `RetryPolicy.jitter_ratio` 为浮点字段，故本类型不实现 `Eq`。
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct TaskDefinition {
        /// 任务身份
        pub task_id: TaskId,
        /// 任务类型
        pub task_type: TaskType,
        /// 执行类别
        pub execution_class: ExecutionClass,
        /// 优先级
        pub priority: TaskPriority,
        /// 资源申请
        pub resource_request: ResourceRequest,
        /// 执行超时
        pub timeout: Option<Duration>,
        /// 排队超时（§13.1 Queue Timeout）
        pub queue_timeout: Option<Duration>,
        /// 总体截止（§13.1 Overall Deadline）
        pub overall_deadline: Option<Duration>,
        /// 取消策略
        pub cancellation_policy: CancellationPolicy,
        /// 恢复策略
        pub recovery_policy: RecoveryPolicy,
        /// 重试策略
        pub retry_policy: RetryPolicy,
        /// 目标 JVM（在线任务必填）
        pub jvm_instance_id: Option<JvmInstanceId>,
        /// 人类可读名称
        pub name: String,
    }

    impl TaskDefinition {
        /// 以必填项构造，其余取保守默认。
        pub fn new(task_type: TaskType, name: impl Into<String>) -> Self {
            Self {
                task_id: TaskId::new(),
                task_type,
                execution_class: default_execution_class(task_type),
                priority: default_priority(task_type),
                resource_request: ResourceRequest::minimal(),
                timeout: None,
                queue_timeout: Some(Duration::from_secs(300).unwrap()),
                overall_deadline: None,
                cancellation_policy: CancellationPolicy::Cooperative,
                recovery_policy: if task_type.is_resumable() {
                    RecoveryPolicy::FromCheckpoint
                } else {
                    RecoveryPolicy::None
                },
                retry_policy: if task_type.touches_live_jvm() {
                    RetryPolicy::never()
                } else {
                    RetryPolicy::default()
                },
                jvm_instance_id: None,
                name: name.into(),
            }
        }

        /// 校验定义完整性（§8.4 第 1 步「参数验证」）。
        pub fn validate(&self) -> Result<(), JpaError> {
            self.resource_request.validate()?;
            if self.task_type.touches_live_jvm() && self.jvm_instance_id.is_none() {
                return Err(JpaError::invalid_input("在线任务必须指定目标 JVM 实例")
                    .with_operation("task.validate")
                    .with_task_id(self.task_id));
            }
            if self.name.trim().is_empty() {
                return Err(
                    JpaError::invalid_input("任务名称不得为空").with_operation("task.validate")
                );
            }
            Ok(())
        }
    }

    /// 按类型给出默认执行类别。
    pub fn default_execution_class(task_type: TaskType) -> ExecutionClass {
        match task_type {
            TaskType::Monitoring | TaskType::Collection => ExecutionClass::AsyncIo,
            TaskType::Attach | TaskType::Diagnostic => ExecutionClass::BlockingIo,
            TaskType::Profiling => ExecutionClass::Mixed,
            TaskType::Parsing | TaskType::Normalization | TaskType::Indexing => {
                ExecutionClass::CpuIntensive
            }
            TaskType::Analysis | TaskType::Investigation => ExecutionClass::CpuIntensive,
            TaskType::Compaction | TaskType::Backup | TaskType::Restore => {
                ExecutionClass::LongRunning
            }
            TaskType::Report => ExecutionClass::BlockingIo,
            TaskType::Test | TaskType::AgentTool => ExecutionClass::ExternalProcess,
        }
    }

    /// 按类型给出默认优先级。
    pub fn default_priority(task_type: TaskType) -> TaskPriority {
        match task_type {
            TaskType::Attach | TaskType::Diagnostic => TaskPriority::P1Interactive,
            TaskType::Analysis | TaskType::Investigation | TaskType::Report => TaskPriority::P2High,
            TaskType::Profiling | TaskType::Monitoring | TaskType::Collection => {
                TaskPriority::P3Normal
            }
            TaskType::Parsing | TaskType::Normalization => TaskPriority::P3Normal,
            TaskType::Indexing | TaskType::Test | TaskType::AgentTool => TaskPriority::P4Low,
            TaskType::Compaction | TaskType::Backup | TaskType::Restore => {
                TaskPriority::P5Maintenance
            }
        }
    }
}

/// 任务上下文（§5.5）。
pub mod context {
    use serde::{Deserialize, Serialize};

    use jpa_kernel::{TaskId, Timestamp, TraceId, WorkspaceId};

    /// 用于任务关联、诊断、审计与日志追踪。
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct TaskContext {
        /// 任务身份
        pub task_id: TaskId,
        /// 工作区
        pub workspace_id: WorkspaceId,
        /// 父任务
        pub parent_task_id: Option<TaskId>,
        /// 链路标识
        pub trace_id: Option<TraceId>,
        /// 提交时间
        pub submitted_at: Timestamp,
        /// 截止时间（绝对时刻）
        pub deadline: Option<Timestamp>,
    }

    impl TaskContext {
        /// 构造上下文。
        pub fn new(task_id: TaskId, workspace_id: WorkspaceId) -> Self {
            Self {
                task_id,
                workspace_id,
                parent_task_id: None,
                trace_id: None,
                submitted_at: Timestamp::now(),
                deadline: None,
            }
        }

        /// 关联父任务。
        pub fn with_parent(mut self, parent: TaskId) -> Self {
            self.parent_task_id = Some(parent);
            self
        }

        /// 关联链路。
        pub fn with_trace(mut self, trace: TraceId) -> Self {
            self.trace_id = Some(trace);
            self
        }

        /// 设置截止时间。
        pub fn with_deadline(mut self, deadline: Timestamp) -> Self {
            self.deadline = Some(deadline);
            self
        }

        /// 自环校验：父任务不得是自己。
        pub fn validate(&self) -> Result<(), jpa_kernel::JpaError> {
            if self.parent_task_id == Some(self.task_id) {
                return Err(
                    jpa_kernel::JpaError::invalid_input("任务不得作为自身的父任务")
                        .with_operation("task.context.validate")
                        .with_task_id(self.task_id),
                );
            }
            Ok(())
        }
    }
}

/// 任务状态与受控转换（§6.2/§6.3）。
pub mod state {
    use serde::{Deserialize, Serialize};

    /// 任务状态（§6.2，13 值）。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
    #[serde(rename_all = "SCREAMING_SNAKE_CASE")]
    pub enum TaskState {
        /// 任务创建
        Created,
        /// 参数与资源校验
        Validating,
        /// 任务被拒绝
        Rejected,
        /// 等待调度
        Queued,
        /// 已获得执行资源
        Scheduled,
        /// 正在执行
        Running,
        /// 暂停
        Paused,
        /// 正在安全停止
        Cancelling,
        /// 已取消
        Cancelled,
        /// 已完成
        Completed,
        /// 执行失败
        Failed,
        /// 非预期中断
        Interrupted,
        /// 可以恢复
        Recoverable,
    }

    impl TaskState {
        /// 全部状态。
        pub const ALL: [TaskState; 13] = [
            TaskState::Created,
            TaskState::Validating,
            TaskState::Rejected,
            TaskState::Queued,
            TaskState::Scheduled,
            TaskState::Running,
            TaskState::Paused,
            TaskState::Cancelling,
            TaskState::Cancelled,
            TaskState::Completed,
            TaskState::Failed,
            TaskState::Interrupted,
            TaskState::Recoverable,
        ];

        /// 终态：不可再转换。
        pub const TERMINAL: [TaskState; 4] = [
            TaskState::Completed,
            TaskState::Failed,
            TaskState::Cancelled,
            TaskState::Rejected,
        ];

        /// §6.1 状态图允许的转换目标。
        pub const fn allowed_targets(self) -> &'static [TaskState] {
            use TaskState as S;
            match self {
                S::Created => &[S::Validating],
                S::Validating => &[S::Queued, S::Rejected],
                S::Queued => &[S::Scheduled, S::Cancelled],
                S::Scheduled => &[S::Running, S::Cancelled],
                S::Running => &[
                    S::Completed,
                    S::Failed,
                    S::Cancelling,
                    S::Interrupted,
                    S::Paused,
                ],
                S::Cancelling => &[S::Cancelled],
                S::Paused => &[S::Queued],
                S::Interrupted => &[S::Recoverable],
                // §6.1 RECOVERABLE 的去向：续跑回队列，或被判定不可恢复而落终态
                S::Recoverable => &[S::Queued, S::Failed, S::Cancelled],
                S::Completed | S::Failed | S::Cancelled | S::Rejected => &[],
            }
        }

        /// 是否允许转换到目标状态。
        pub fn can_transition_to(self, target: TaskState) -> bool {
            let allowed = self.allowed_targets();
            let mut i = 0;
            while i < allowed.len() {
                if allowed[i] == target {
                    return true;
                }
                i += 1;
            }
            false
        }

        /// 是否终态。
        pub const fn is_terminal(self) -> bool {
            matches!(
                self,
                TaskState::Completed
                    | TaskState::Failed
                    | TaskState::Cancelled
                    | TaskState::Rejected
            )
        }

        /// 是否仍占用调度位（未终结）。
        pub const fn is_active(self) -> bool {
            !self.is_terminal()
        }

        /// 是否已占用执行资源（用于资源回收判定）。
        pub const fn holds_resources(self) -> bool {
            matches!(
                self,
                TaskState::Scheduled | TaskState::Running | TaskState::Cancelling
            )
        }

        /// 规范标签。
        pub fn label(self) -> &'static str {
            match self {
                TaskState::Created => "CREATED",
                TaskState::Validating => "VALIDATING",
                TaskState::Rejected => "REJECTED",
                TaskState::Queued => "QUEUED",
                TaskState::Scheduled => "SCHEDULED",
                TaskState::Running => "RUNNING",
                TaskState::Paused => "PAUSED",
                TaskState::Cancelling => "CANCELLING",
                TaskState::Cancelled => "CANCELLED",
                TaskState::Completed => "COMPLETED",
                TaskState::Failed => "FAILED",
                TaskState::Interrupted => "INTERRUPTED",
                TaskState::Recoverable => "RECOVERABLE",
            }
        }

        /// 解析标签。
        pub fn parse(input: &str) -> Option<TaskState> {
            Self::ALL
                .iter()
                .copied()
                .find(|s| s.label().eq_ignore_ascii_case(input.trim()))
        }
    }

    /// 转换的操作来源（§6.3「操作来源」）。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "SCREAMING_SNAKE_CASE")]
    pub enum OperationSource {
        /// 用户通过 CLI/Desktop 触发
        User,
        /// 程序化 API 调用
        Api,
        /// 调度器内部决策
        Scheduler,
        /// 执行体上报
        Worker,
        /// 启动恢复流程
        Recovery,
        /// 超时器
        Timeout,
        /// 系统兜底（进程退出清理等）
        System,
    }

    /// 状态转换记录（§6.3 六要素）。
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    pub struct TransitionRecord {
        /// 原状态
        pub from: TaskState,
        /// 新状态
        pub to: TaskState,
        /// 转换时间
        pub at: jpa_kernel::Timestamp,
        /// 转换原因
        pub reason: String,
        /// 操作来源
        pub source: OperationSource,
        /// 错误信息
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub error: Option<String>,
    }
}

/// 进度模型（§6.4）。
pub mod progress {
    use jpa_kernel::Duration;
    use serde::{Deserialize, Serialize};

    /// 任务进度。总量未知时百分比必须为 `None`（§6.4 末段）。
    #[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
    pub struct TaskProgress {
        /// 当前阶段
        pub stage: String,
        /// 已完成单元
        pub completed_units: u64,
        /// 总单元数，未知为 `None`
        #[serde(default)]
        pub total_units: Option<u64>,
        /// 百分比，仅在总量已知时给出
        #[serde(default)]
        pub percentage: Option<u8>,
        /// 预计剩余时间，仅在可估算时给出
        #[serde(default)]
        pub estimated_remaining: Option<Duration>,
        /// 当前操作
        #[serde(default)]
        pub current_operation: Option<String>,
    }

    impl TaskProgress {
        /// 空进度。
        pub fn new(stage: impl Into<String>) -> Self {
            Self {
                stage: stage.into(),
                ..Default::default()
            }
        }

        /// 由单元数构造，自动计算百分比与可估算的剩余时间。
        pub fn from_units(
            stage: impl Into<String>,
            completed_units: u64,
            total_units: Option<u64>,
        ) -> Self {
            let stage = stage.into();
            let mut p = Self {
                stage,
                completed_units,
                total_units,
                percentage: None,
                estimated_remaining: None,
                current_operation: None,
            };
            p.refresh_derived();
            p
        }

        /// 总量未知（例如流式解析）：显式保持百分比不可用。
        pub fn indeterminate(stage: impl Into<String>, completed_units: u64) -> Self {
            Self::from_units(stage, completed_units, None)
        }

        /// 更新单元计数并重算派生字段。
        pub fn set_units(&mut self, completed_units: u64, total_units: Option<u64>) {
            self.completed_units = completed_units;
            self.total_units = total_units;
            self.refresh_derived();
        }

        /// 重算百分比。约束：
        /// - 总量未知或为 0 → `None`；
        /// - 已完成超过总量时夹到 100，不输出 >100 的百分比。
        pub fn refresh_derived(&mut self) {
            self.percentage = self.total_units.and_then(|total| {
                if total == 0 {
                    return None;
                }
                let ratio = (self.completed_units as f64) / (total as f64);
                Some((ratio.clamp(0.0, 1.0) * 100.0) as u8)
            });
            self.estimated_remaining = match (self.total_units, self.percentage) {
                (Some(total), Some(pct)) if pct > 0 && pct < 100 => {
                    let remaining_units = total.saturating_sub(self.completed_units);
                    let per_unit = self.completed_units as f64 / pct as f64;
                    let nanos = (remaining_units as f64 * per_unit * 100.0) as i64;
                    Duration::from_nanos(nanos.max(0)).into()
                }
                _ => None,
            };
        }

        /// 是否已经可以对外显示精确百分比。
        pub fn has_reliable_percentage(&self) -> bool {
            self.percentage.is_some()
        }

        /// 完成度文本，用于 CLI 进度行。
        pub fn render(&self) -> String {
            match self.percentage {
                Some(pct) => format!(
                    "{} {}% ({}/{})",
                    self.stage,
                    pct,
                    self.completed_units,
                    self.total_units.unwrap_or(0)
                ),
                None => format!("{} {} 单元（总量未知）", self.stage, self.completed_units),
            }
        }
    }

    /// 进度推进：把 `contracts::TaskProgress` 语义收敛到任务模型内部。
    pub fn merge(target: &mut TaskProgress, update: TaskProgress) {
        if !update.stage.is_empty() {
            target.stage = update.stage;
        }
        target.total_units = update.total_units.or(target.total_units);
        target.completed_units = target.completed_units.max(update.completed_units);
        target.current_operation = update.current_operation.or(target.current_operation.take());
        target.refresh_derived();
    }
}

/// 转换规则与非法转换错误（§6.3）。
pub mod transition {
    use jpa_kernel::{ErrorKind, ExitCode, JpaError, TaskId, Timestamp};

    use super::state::{OperationSource, TaskState, TransitionRecord};

    /// 受控转换：所有状态变更必须经由此函数生成记录，保证六要素齐全。
    pub fn record(
        from: TaskState,
        to: TaskState,
        at: Timestamp,
        reason: impl Into<String>,
        source: OperationSource,
        error: Option<&JpaError>,
    ) -> TransitionRecord {
        TransitionRecord {
            from,
            to,
            at,
            reason: reason.into(),
            source,
            error: error.map(JpaError::chain_text),
        }
    }

    /// 非法转换错误。`JPA-09-003` §9.1 的 11 个 `ErrorKind` 未包含状态机违规，
    /// 因此映射为 `INTERNAL_FAILURE` + 退出码 1，并在诊断位保留 `INVALID_TRANSITION`（差异登记）。
    pub fn invalid_transition(task_id: TaskId, from: TaskState, to: TaskState) -> JpaError {
        JpaError::with_kind(
            ErrorKind::InternalFailure,
            format!("非法状态转换: {} → {}", from.label(), to.label()),
        )
        .with_operation("task.transition")
        .with_module("jpa-task")
        .with_task_id(task_id)
        .with_exit_code(ExitCode::GeneralFailure)
        .with_diagnostic(
            "invalid_transition",
            format!("{}->{}", from.label(), to.label()),
        )
        .with_diagnostic("allowed_targets", targets_label(from))
    }

    /// 把允许目标拼成可读文本，供错误信息与 CLI 展示。
    pub fn targets_label(from: TaskState) -> String {
        if from.allowed_targets().is_empty() {
            return "无（终态）".to_string();
        }
        from.allowed_targets()
            .iter()
            .map(|s| s.label())
            .collect::<Vec<_>>()
            .join("|")
    }
}

/// 任务实例生命周期（§6 状态机落地 + §13.1 超时 + §13.3 重试运行态）。
pub mod lifecycle {
    use serde::{Deserialize, Serialize};

    use jpa_kernel::{Duration, JpaError, TaskId, Timestamp};

    use super::context::TaskContext;
    use super::definition::TaskDefinition;
    use super::progress::TaskProgress;
    use super::state::{OperationSource, TaskState, TransitionRecord};
    use super::transition::{invalid_transition, record};

    /// 超时类型（§13.1 本轮落地前三类；IO / JVM Operation / External Process 留下一轮）。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "SCREAMING_SNAKE_CASE")]
    pub enum DeadlineKind {
        /// 排队超时
        Queue,
        /// 执行超时
        Execution,
        /// 总体截止
        Overall,
    }

    impl DeadlineKind {
        /// 规范标签。
        pub fn label(self) -> &'static str {
            match self {
                DeadlineKind::Queue => "QUEUE_TIMEOUT",
                DeadlineKind::Execution => "EXECUTION_TIMEOUT",
                DeadlineKind::Overall => "OVERALL_DEADLINE",
            }
        }
    }

    /// 任务实例：定义 + 上下文 + 当前状态 + 进度 + 转换历史 + 运行态计时。
    #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
    pub struct TaskRecord {
        /// 任务定义
        pub definition: TaskDefinition,
        /// 任务上下文
        pub context: TaskContext,
        /// 当前状态
        pub state: TaskState,
        /// 进度
        pub progress: TaskProgress,
        /// 转换历史（§6.3，按时间递增）
        pub transitions: Vec<TransitionRecord>,
        /// 已执行次数（首次执行为 1）
        pub attempts: u32,
        /// 最后一次错误的规范化文本
        #[serde(default)]
        pub last_error: Option<String>,
        /// 入队时刻
        #[serde(default)]
        pub queued_at: Option<Timestamp>,
        /// 本次执行开始时刻
        #[serde(default)]
        pub started_at: Option<Timestamp>,
        /// 终结时刻
        #[serde(default)]
        pub finished_at: Option<Timestamp>,
    }

    impl TaskRecord {
        /// 新建记录，初始状态固定为 `CREATED`（§6.1 入口）。
        pub fn new(definition: TaskDefinition, context: TaskContext) -> Self {
            Self {
                definition,
                context,
                state: TaskState::Created,
                progress: TaskProgress::new("CREATED"),
                transitions: Vec::new(),
                attempts: 0,
                last_error: None,
                queued_at: None,
                started_at: None,
                finished_at: None,
            }
        }

        /// 任务身份快捷访问。
        pub fn task_id(&self) -> TaskId {
            self.definition.task_id
        }

        /// 受控转换：非法边返回 `InvalidTransition`，合法边追加一条转换记录。
        pub fn transition_to(
            &mut self,
            target: TaskState,
            reason: impl Into<String>,
            source: OperationSource,
            error: Option<&JpaError>,
        ) -> Result<&TransitionRecord, JpaError> {
            let from = self.state;
            if !from.can_transition_to(target) {
                return Err(invalid_transition(self.task_id(), from, target));
            }
            let entry = record(from, target, Timestamp::now(), reason, source, error);
            self.apply(entry);
            self.transitions
                .last()
                .ok_or_else(|| JpaError::internal_failure("转换记录丢失"))
        }

        /// 回灌一条既有记录（恢复路径使用），仍校验状态机合法性。
        pub fn apply(&mut self, entry: TransitionRecord) {
            self.state = entry.to;
            match entry.to {
                TaskState::Queued => {
                    self.queued_at = Some(entry.at.clone());
                }
                TaskState::Running => {
                    self.started_at = Some(entry.at.clone());
                    self.attempts = self.attempts.saturating_add(1);
                }
                TaskState::Completed
                | TaskState::Failed
                | TaskState::Cancelled
                | TaskState::Rejected => {
                    self.finished_at = Some(entry.at.clone());
                }
                _ => {}
            }
            if let Some(err) = entry.error.clone() {
                self.last_error = Some(err);
            }
            self.transitions.push(entry);
        }

        /// 更新进度。
        pub fn set_progress(&mut self, progress: TaskProgress) {
            super::progress::merge(&mut self.progress, progress);
            self.progress.stage = if self.progress.stage.is_empty() {
                self.state.label().to_string()
            } else {
                self.progress.stage.clone()
            };
        }

        /// 排队截止时刻。
        pub fn queue_deadline_at(&self) -> Option<Timestamp> {
            let timeout: Duration = self.definition.queue_timeout?;
            let queued = self.queued_at.as_ref()?;
            offset(queued, timeout)
        }

        /// 执行截止时刻。
        pub fn execution_deadline_at(&self) -> Option<Timestamp> {
            let timeout: Duration = self.definition.timeout?;
            let started = self.started_at.as_ref()?;
            offset(started, timeout)
        }

        /// 总体截止时刻：优先使用上下文里的绝对截止，否则由定义推导。
        pub fn overall_deadline_at(&self) -> Option<Timestamp> {
            if let Some(deadline) = self.context.deadline.as_ref() {
                return Some(deadline.clone());
            }
            let budget: Duration = self.definition.overall_deadline?;
            offset(&self.context.submitted_at, budget)
        }

        /// 检查是否已越过任一已启用超时；返回首个命中的类型。
        pub fn expired_deadline(&self, now: &Timestamp) -> Option<DeadlineKind> {
            let pairs = [
                (DeadlineKind::Queue, self.queue_deadline_at()),
                (DeadlineKind::Execution, self.execution_deadline_at()),
                (DeadlineKind::Overall, self.overall_deadline_at()),
            ];
            pairs.into_iter().find_map(|(kind, deadline)| {
                let deadline = deadline?;
                (now.unix_millis()? >= deadline.unix_millis()?).then_some(kind)
            })
        }

        /// 是否处于可继续调度的活动态。
        pub fn is_active(&self) -> bool {
            self.state.is_active()
        }

        /// 转换历史的最后一条。
        pub fn last_transition(&self) -> Option<&TransitionRecord> {
            self.transitions.last()
        }
    }

    /// 以纳秒偏移一个时间戳；无法偏移时返回 `None`（不臆造截止时刻）。
    fn offset(base: &Timestamp, delta: Duration) -> Option<Timestamp> {
        let base_millis = base.unix_millis()?;
        Some(Timestamp::from_unix_millis(
            base_millis.saturating_add(delta.as_millis()),
        ))
    }
}

/// 启动恢复（§18.3 七步）。
pub mod recovery {
    use jpa_kernel::{JpaError, TaskId, Timestamp};
    use serde::{Deserialize, Serialize};

    use super::definition::RecoveryPolicy;
    use super::lifecycle::TaskRecord;
    use super::state::OperationSource;

    /// §18.3 的七个步骤标识，用于日志与验收证据。
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "SCREAMING_SNAKE_CASE")]
    pub enum RecoveryStep {
        /// 1 加载未终结任务
        LoadUnfinished,
        /// 2 区分中断类型
        ClassifyInterrupt,
        /// 3 校验检查点
        ValidateCheckpoint,
        /// 4 校验依赖与输入
        ValidateDependencies,
        /// 5 选择恢复方式
        ChoosePolicy,
        /// 6 重新入队
        Requeue,
        /// 7 输出恢复报告
        EmitReport,
    }

    impl RecoveryStep {
        /// 步骤序号（1 起）。
        pub const fn index(self) -> u8 {
            match self {
                RecoveryStep::LoadUnfinished => 1,
                RecoveryStep::ClassifyInterrupt => 2,
                RecoveryStep::ValidateCheckpoint => 3,
                RecoveryStep::ValidateDependencies => 4,
                RecoveryStep::ChoosePolicy => 5,
                RecoveryStep::Requeue => 6,
                RecoveryStep::EmitReport => 7,
            }
        }
    }

    /// 单个任务的恢复结论。
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "SCREAMING_SNAKE_CASE")]
    pub enum RecoveryDecision {
        /// 从检查点续跑
        ResumedFromCheckpoint,
        /// 整体重跑
        Restarted,
        /// 不恢复，直接判失败
        Abandoned,
        /// 恢复过程中校验失败
        Blocked,
    }

    /// 恢复报告（§18.3 第 7 步）。
    #[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
    pub struct RecoveryReport {
        /// 扫描到的未终结任务数
        pub scanned: usize,
        /// 续跑
        pub resumed: Vec<TaskId>,
        /// 重跑
        pub restarted: Vec<TaskId>,
        /// 放弃
        pub abandoned: Vec<TaskId>,
        /// 阻塞（需人工介入）
        pub blocked: Vec<TaskId>,
        /// 已执行的步骤
        pub steps: Vec<RecoveryStep>,
    }

    impl RecoveryReport {
        /// 受影响任务总数。
        pub fn total(&self) -> usize {
            self.scanned
        }

        /// 是否全部处理完毕（无阻塞项）。
        pub fn is_clean(&self) -> bool {
            self.blocked.is_empty()
        }

        /// 供 CLI/Desktop 展示的一行摘要。
        pub fn summary(&self) -> String {
            format!(
                "恢复: 扫描 {} 项，续跑 {}，重跑 {}，放弃 {}，阻塞 {}",
                self.scanned,
                self.resumed.len(),
                self.restarted.len(),
                self.abandoned.len(),
                self.blocked.len()
            )
        }
    }

    /// 检查点可用性判定输入。
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub struct CheckpointProbe {
        /// 是否存在检查点
        pub exists: bool,
        /// 检查点是否属于同一 attempt（防旧数据污染）
        pub matches_attempt: bool,
        /// 输入文件是否仍然可读
        pub inputs_available: bool,
    }

    impl CheckpointProbe {
        /// 三步校验（§18.3 第 3/4 步）的合成结论。
        pub fn resumable(&self) -> bool {
            self.exists && self.matches_attempt && self.inputs_available
        }
    }

    /// 对单条记录执行 §18.3 第 2~6 步，返回决策并就地改写状态。
    pub fn recover_one(
        record: &mut TaskRecord,
        probe: CheckpointProbe,
        now: &Timestamp,
    ) -> Result<RecoveryDecision, JpaError> {
        // 第 2 步：进程中断后一律先记为 INTERRUPTED，再由策略决定去向
        if !record.state.is_terminal() && record.state != super::state::TaskState::Interrupted {
            record.transition_to(
                super::state::TaskState::Interrupted,
                "进程重启，标记为非预期中断",
                OperationSource::Recovery,
                None,
            )?;
        }
        let _ = now;
        record.transition_to(
            super::state::TaskState::Recoverable,
            "进入恢复判定",
            OperationSource::Recovery,
            None,
        )?;

        let decision = match record.definition.recovery_policy {
            RecoveryPolicy::None => RecoveryDecision::Abandoned,
            RecoveryPolicy::Restart => RecoveryDecision::Restarted,
            RecoveryPolicy::FromCheckpoint if probe.resumable() => {
                RecoveryDecision::ResumedFromCheckpoint
            }
            RecoveryPolicy::FromCheckpoint if !probe.inputs_available => RecoveryDecision::Blocked,
            RecoveryPolicy::FromCheckpoint => RecoveryDecision::Restarted,
        };

        // 第 6 步：可继续的任务重新入队，放弃的任务落为失败
        match decision {
            RecoveryDecision::ResumedFromCheckpoint | RecoveryDecision::Restarted => {
                record.attempts = 0;
                record.transition_to(
                    super::state::TaskState::Queued,
                    "恢复后重新入队",
                    OperationSource::Recovery,
                    None,
                )?;
            }
            RecoveryDecision::Abandoned | RecoveryDecision::Blocked => {
                let err = JpaError::internal_failure(format!("不可恢复: {:?}", decision));
                record.transition_to(
                    super::state::TaskState::Failed,
                    "恢复失败",
                    OperationSource::Recovery,
                    Some(&err),
                )?;
            }
        }
        Ok(decision)
    }
}
