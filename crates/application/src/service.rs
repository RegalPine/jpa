//! Application Service（JPA-09-003 §4.2.1、JPA-09-002 WP-P1-011）。
//!
//! 唯一业务入口：`submit_task / list_tasks / cancel_task / task_status / doctor /
//! version / config_*`。CLI 与 Desktop 只做输入输出适配（DoD1）。
//! 依赖禁令：本模块不得出现 `clap` / `eframe`，由 `tests/architecture_guard.rs` 守护。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;

use jpa_audit::event::{AuthorizationContext, OperationParameters, RiskRecord};
use jpa_audit::{
    event_from_decision, AuditAction, AuditEvent, AuditOutcome, AuditSink, FileAuditSink,
    MemoryAuditSink, SecuredAuditLog,
};
use jpa_contracts::version::ProductVersionInfo;
use jpa_contracts::{ProgressSink, TaskOutcome};
use jpa_kernel::{
    check_memory_evidence, usable_disk_bytes, CrossCheck, ErrorKind, ExitCode, JpaError, Severity,
    TaskId, Timestamp, TraceId, WorkspaceId, MIB,
};
use jpa_security::{
    check_approval, two_person_required, Approval, ApprovalCheck, ApprovalScope, ApprovalStore,
    Approver, Capability, Decision, EnvironmentLevel, EnvironmentProfile, FileApprovalStore,
    LayeredPolicyEngine, MemoryApprovalStore, Policy, PolicyRequest, RequestLimits,
};
use jpa_task::{
    demo_iterations, AdmissionEnvironment, BackpressureSignal, CancelEffect, ClassLimit,
    ConcurrencyBudget, ConcurrencyLimits, FairnessPolicy, HandleBudget, InMemoryTaskRepository,
    ManagerSnapshot, PressureLevel, ResourceBudget, ResourceQuota, SchedulerClass, SubmitReceipt,
    TaskContext, TaskDefinition, TaskFilter, TaskManager, TaskRecord, TaskType,
};

use crate::config::{AppConfig, ConfigLayer, LoadedConfig};
use crate::dto::{
    AppVersion, CheckStatus, DoctorCheck, DoctorReport, ParityCounters, SnapshotDto, TaskDto,
};
use crate::telemetry::{self, CorrelationId, LogFields, LogStatus};

#[cfg(feature = "sqlite")]
use jpa_data_access::{import_legacy_tasks, StorageTaskRepository};
#[cfg(feature = "sqlite")]
use jpa_storage::{OpenOptions, WorkspaceLayout};

/// 一个订阅者可见的任务事件。
#[derive(Debug, Clone, PartialEq)]
pub enum TaskEvent {
    /// 进度更新
    Progress(TaskId, jpa_contracts::TaskProgress),
    /// 日志/诊断
    Message(TaskId, Severity, String),
    /// 终态
    Finished(TaskId, TaskOutcome),
}

/// 服务构造参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceOptions {
    /// 审计主体
    pub principal: String,
    /// 入口标签：`cli` / `desktop`
    pub entry: String,
    /// 内存仓储 + 内存审计（测试与临时会话）
    pub ephemeral: bool,
    /// 目标进程是否同用户
    pub same_user_as_target: bool,
    /// 是否已获得高危操作审批（JPA-05-007）
    pub approval_granted: bool,
}

impl ServiceOptions {
    /// 默认参数。
    pub fn new(principal: impl Into<String>, entry: impl Into<String>) -> Self {
        Self {
            principal: principal.into(),
            entry: entry.into(),
            ephemeral: false,
            same_user_as_target: true,
            approval_granted: false,
        }
    }

    /// 切换为内存模式。
    #[must_use]
    pub fn ephemeral(mut self) -> Self {
        self.ephemeral = true;
        self
    }

    /// 授予审批。
    #[must_use]
    pub fn approved(mut self) -> Self {
        self.approval_granted = true;
        self
    }
}

/// 计数 + 扇出用的内部 sink。
struct DispatchSink {
    counters: Arc<Mutex<ParityCounters>>,
    subscribers: Mutex<Vec<Arc<dyn ProgressSink>>>,
    /// 已收到终态回调的任务。状态落库与回调派发之间存在毫秒级窗口，
    /// `await_task` 以此为准，避免读到「已终态但计数未落」的中间形态。
    finished: Mutex<std::collections::HashSet<TaskId>>,
}

impl ProgressSink for DispatchSink {
    fn on_progress(&self, task_id: TaskId, progress: &jpa_contracts::TaskProgress) {
        self.counters.lock().expect("计数锁中毒").progress_events += 1;
        for sink in self.subscribers.lock().expect("订阅锁中毒").iter() {
            sink.on_progress(task_id, progress);
        }
    }

    fn on_message(&self, task_id: TaskId, level: Severity, message: &str) {
        self.counters.lock().expect("计数锁中毒").messages += 1;
        for sink in self.subscribers.lock().expect("订阅锁中毒").iter() {
            sink.on_message(task_id, level, message);
        }
    }

    fn on_finish(&self, task_id: TaskId, outcome: TaskOutcome) {
        {
            let mut counters = self.counters.lock().expect("计数锁中毒");
            match &outcome {
                TaskOutcome::Succeeded => counters.completions += 1,
                TaskOutcome::PartiallySucceeded(_) => counters.completions += 1,
                TaskOutcome::Failed(_) => counters.failures += 1,
                TaskOutcome::Cancelled => counters.cancellations += 1,
            }
        }
        for sink in self.subscribers.lock().expect("订阅锁中毒").iter() {
            sink.on_finish(task_id, outcome.clone());
        }
        self.finished
            .lock()
            .expect("终态集合锁中毒")
            .insert(task_id);
    }
}

/// 应用服务。
pub struct ApplicationService {
    config: Arc<Mutex<AppConfig>>,
    layers: Vec<String>,
    /// 每个可写键最终由哪一层决定，供 `jpa config show --sources` 使用。
    key_origins: BTreeMap<String, &'static str>,
    /// `set_config` 的写入目标：装载命中的文件，否则落在数据目录。
    /// 不每次重新扫盘，避免测试与嵌入场景误写到真实 HOME。
    config_file: PathBuf,
    /// ephemeral 模式下保留具体内存 sink，供自检读取审计记录（不对外提供写入）。
    memory_audit: Option<Arc<MemoryAuditSink>>,
    manager: TaskManager,
    sink: Arc<DispatchSink>,
    /// JPA-05-007 §5.1 七层策略引擎（首轮只有 `DefaultPolicy` 兜底判定）。
    policy: Arc<LayeredPolicyEngine>,
    /// 审批记录存储（§21.3「授权与审批独立保存」）：批条必须能在进程重启后被追查。
    approvals: Arc<dyn ApprovalStore>,
    audit: Arc<dyn AuditSink>,
    counters: Arc<Mutex<ParityCounters>>,
    demo_millis: Arc<Mutex<HashMap<TaskId, u64>>>,
    /// `task_id → correlation_id` 映射（`JPA-07-001` §13.2）：同一次提交建立的链路，
    /// 在 cancel / 终态 / 任务记录持久化上必须复用，否则无法把日志与审计串成一条链。
    correlations: Arc<Mutex<HashMap<TaskId, CorrelationId>>>,
    options: ServiceOptions,
    pump: Mutex<Option<std::thread::JoinHandle<()>>>,
    stop: Arc<AtomicBool>,
    approval: Arc<AtomicBool>,
    /// 三类并发槽位预算（WP-P1-007）。接入 `manager` 后由派发链路强制生效，
    /// 本字段只用于对外可观测（`doctor` 读实时占用）。
    concurrency: Arc<ConcurrencyBudget>,
    /// 句柄预算（`getrlimit` 上限 + RAII 自计）。
    handles: Arc<HandleBudget>,
    /// 泵最近一次收到的背压信号（没有则为 `None`，不伪造）。
    pressure: Arc<Mutex<Option<BackpressureSignal>>>,
    /// 磁盘水位判定所用的路径（`data_dir` 最近的存在上级目录）。
    disk_probe_path: PathBuf,
    /// 写前水位字节（JPA-07-008 §18.4）。
    disk_watermark_bytes: u64,
    /// 导入服务（WP-P3-001）。**必须复用任务仓储那份 `Storage`**：一个工作区一套
    /// 「一写多读」连接（JPA-07-005 §5.1），再 `Storage::open` 一次会让 R-24 的单写者
    /// 撞锁变成自己和自己撞，`raw/` 的只读登记也就有了两个 owner。
    /// ephemeral / 无 sqlite 时为 `None`，`data` 命令据此给出明确拒绝理由。
    imports: Option<Arc<crate::import_service::ImportService>>,
    /// 本工作区身份（JPA-06-001 §6.1），与 `imports` 同步存在。
    workspace_id: Option<WorkspaceId>,
}

impl ApplicationService {
    /// 按已装载的配置构建服务。
    ///
    /// 非 `ephemeral` 时会创建数据/日志目录并打开工作区存储（任务表在其内，
    /// WP-P2-010），并把 P1 遗留的 `tasks.sqlite3` 导入。
    pub fn bootstrap(loaded: &LoadedConfig, options: ServiceOptions) -> Result<Self, JpaError> {
        let approval = Arc::new(AtomicBool::new(options.approval_granted));
        let config = loaded.config.clone();
        let runtime = config.runtime.clone();
        // 导入能力与身份只在真有盘时存在，故先声明后填充（见 `Self::imports` 注释）。
        let mut imports: Option<Arc<crate::import_service::ImportService>> = None;
        let mut workspace_id: Option<WorkspaceId> = None;
        let sink = Arc::new(DispatchSink {
            counters: Arc::new(Mutex::new(ParityCounters::default())),
            subscribers: Mutex::new(Vec::new()),
            finished: Mutex::new(std::collections::HashSet::new()),
        });
        // 批条与审计同源落盘：非 ephemeral 模式下写 `approvals.json`，
        // 否则「那次 Heap Dump 当时有没有批条」在重启后就无从回答。
        let approvals: Arc<dyn ApprovalStore> = if options.ephemeral {
            Arc::new(MemoryApprovalStore::default())
        } else {
            Arc::new(FileApprovalStore::new(
                config.data_dir.join("approvals.json"),
            )?)
        };
        let (audit, memory_audit): (Arc<dyn AuditSink>, Option<Arc<MemoryAuditSink>>) =
            if options.ephemeral {
                let sink = Arc::new(MemoryAuditSink::new());
                // 前者是 trait 视图、用于业务写入，后者保留具体类型、用于自检读取。
                (Arc::clone(&sink) as Arc<dyn AuditSink>, Some(sink))
            } else {
                (Arc::new(FileAuditSink::new(&config.audit_path)?), None)
            };
        let repository: Arc<TaskRepositoryAlias> = if options.ephemeral {
            Arc::new(InMemoryTaskRepository::new())
        } else {
            #[cfg(feature = "sqlite")]
            {
                // WP-P2-010：任务持久化从 `crates/task` 自带的独立 SQLite 文件迁到正式 storage。
                // 工作区根取 `data_dir`，于是任务表与工作区库同库——备份（§16）、
                // 「有活动任务拒绝迁移」（§21.2）、崩溃扫描（§25.5）才真覆盖到任务状态。
                // 目录创建由 `Storage::open` 里的 `layout.ensure()` 负责，不再手搓。
                let layout = WorkspaceLayout::new(&config.data_dir);
                let storage_repo = StorageTaskRepository::open(&layout, &OpenOptions::default())?;
                // 老用户数据目录里的 `tasks.sqlite3` 不再被读取，必须在此显式搬一次，
                // 否则 §18.3 的启动恢复会扫到零个未终结任务（按 ID 幂等，可重复启动）。
                import_legacy_tasks(&config.task_db_path, &storage_repo)?;
                let storage = storage_repo.storage().clone();
                workspace_id = Some(load_or_create_workspace_id(&config.data_dir)?);
                imports = Some(Arc::new(crate::import_service::ImportService::new(storage)));
                Arc::new(storage_repo)
            }
            #[cfg(not(feature = "sqlite"))]
            {
                Arc::new(InMemoryTaskRepository::new())
            }
        };
        let budget = ResourceBudget::new(
            quota_of(&config.budget),
            ResourceQuota {
                cpu_units: config.budget.reserved_cpu_units,
                ..ResourceQuota::zero()
            },
        );
        let host = Arc::new(jpa_task::WorkerHost::new(
            runtime.cpu_workers,
            runtime.cpu_queue,
            runtime.blocking_permits,
        ));
        let fairness = FairnessPolicy {
            boost_window_millis: config.queue.boost_window_ms,
            max_boost_levels: config.queue.max_boost_levels,
            pin_maintenance: config.queue.pin_maintenance,
        };
        let manager = TaskManager::new(repository, sink.clone(), host, budget, fairness);
        // 并发预算与真实环境上限必须在此接线（WP-P1-007）：`TaskManager` 自己不猜
        // 数据目录与水位，那些只有应用层知道。
        let concurrency = Arc::new(ConcurrencyBudget::new(concurrency_limits(
            config.budget.max_cpu_workers,
            config.runtime.blocking_permits,
            config.budget.max_concurrent_tasks,
            config.runtime.cpu_queue,
        )));
        manager.attach_concurrency_budget(Arc::clone(&concurrency));
        let handles = Arc::new(HandleBudget::from_process());
        let disk_probe_path = nearest_existing_dir(&config.data_dir);
        let disk_watermark_bytes = config.budget.disk.min_free_space_mb.saturating_mul(MIB);
        manager.attach_admission_environment(AdmissionEnvironment {
            handles: Arc::clone(&handles),
            disk_path: Some(disk_probe_path.clone()),
            watermark_bytes: disk_watermark_bytes,
        });
        // 写入目标在装载期一次定下：`config` 随后会被搬进 Arc，不能晚于此处取字段。
        let config_file = loaded
            .file
            .clone()
            .unwrap_or_else(|| config.data_dir.join("config.json"));
        // 装载期发生的 NonOverridable 降级同样必须留痕：静默收紧会让用户以为覆盖已生效。
        for record in &loaded.downgrades {
            audit.append(
                &AuditEvent::new(
                    &options.principal,
                    AuditAction::ConfigChange,
                    record.key.clone(),
                    AuditOutcome::PartiallyAllowed,
                )
                .with_policy("NonOverridable")
                .with_detail(format!(
                    "{} 层请求值 {} 会放宽该约束，已降级为 {}",
                    record.layer, record.attempted, record.effective
                )),
            )?;
        }
        // 必须复用 sink 内的计数 Arc，否则回调侧的计数无处可见
        let counters = Arc::clone(&sink.counters);
        Ok(Self {
            config: Arc::new(Mutex::new(config)),
            layers: loaded.layers.iter().map(|l| l.summary()).collect(),
            key_origins: loaded.origins.clone(),
            config_file,
            memory_audit,
            manager,
            sink,
            policy: Arc::new(LayeredPolicyEngine::with_defaults()),
            approvals,
            audit,
            counters,
            demo_millis: Arc::new(Mutex::new(HashMap::new())),
            correlations: Arc::new(Mutex::new(HashMap::new())),
            options,
            pump: Mutex::new(None),
            stop: Arc::new(AtomicBool::new(false)),
            approval,
            concurrency,
            handles,
            pressure: Arc::new(Mutex::new(None)),
            disk_probe_path,
            disk_watermark_bytes,
            imports,
            workspace_id,
        })
    }

    /// 导入服务（WP-P3-001）：CLI `jpa data` 与 Desktop 共用同一个入口。
    ///
    /// ephemeral 不返回一个「进内存的导入服务」而是直接报错：否则
    /// `jpa --ephemeral data import` 看起来成功，数据却在进程退出时蒸发，
    /// 而用户拿到的回执里含一个不存在的 dataset id。
    pub fn import_service(&self) -> Result<&crate::import_service::ImportService, JpaError> {
        self.imports.as_deref().ok_or_else(|| {
            JpaError::invalid_input(if self.options.ephemeral {
                // L6（痛点 15）：只说“不行”不够，要把可执行的两条出路都说出来。
                // 本函数被 `data` / `cpu` / `diagnose` 等多入口共用，文案不得写死具体命令名。
                "内存模式（--ephemeral）没有可写入的工作区存储，本命令需要正式数据目录；\
                 可去掉 `--ephemeral` 使用持久数据集，或显式传 `--data-dir <目录>`"
                    .to_string()
            } else {
                "本次构建未启用 sqlite 特性，导入能力不可用".to_string()
            })
            .with_operation("application.import_service")
            .with_module("jpa-application")
        })
    }

    /// 本工作区身份；与 [`Self::import_service`] 同生同死。
    pub fn workspace_id(&self) -> Result<WorkspaceId, JpaError> {
        self.workspace_id.ok_or_else(|| {
            JpaError::invalid_input("内存模式下没有持久化的工作区身份")
                .with_operation("application.workspace_id")
                .with_module("jpa-application")
        })
    }

    /// 本工作区的数据集清单（WP-P9-009，Desktop 12 页与 `jpa data list` 共用）。
    ///
    /// 为何在 `ApplicationService` 而不是让入口自己拿仓储：工作区身份与导入服务
    /// 在本层同生同死（`Self::workspace_id` / `Self::import_service`），入口分开取
    /// 就会各自决定「内存模式怎么办」。这里把两个拒绝合成一条可行动的错误。
    pub fn list_datasets(&self) -> Result<Vec<crate::import_service::DatasetRow>, JpaError> {
        let workspace_id = self.workspace_id()?;
        self.import_service()?.list_datasets(workspace_id)
    }

    /// 审计主体（`jpa diagnose *` 的 `Subject` 由此取，与其余审计链同源，不另填一个）。
    #[must_use]
    pub fn principal(&self) -> &str {
        &self.options.principal
    }

    /// 审批记录存储。`diagnostic_service` 复用同一份批条，绝不自建第二套审批台账。
    #[must_use]
    pub fn approval_store(&self) -> Arc<dyn ApprovalStore> {
        Arc::clone(&self.approvals)
    }

    /// 七层策略引擎（`Policy` 面）。诊断闸门与 P1 准入共用同一个引擎实例。
    #[must_use]
    pub fn policy_engine(&self) -> Arc<LayeredPolicyEngine> {
        Arc::clone(&self.policy)
    }

    /// 以本服务的审计 sink 包一层 `SecuredAuditLog`——八要素闸门的「审计落账」要素
    /// 写进的就是这条链，因此审计引用 ID 与其余操作审计同源（不另开一条哈希链）。
    #[must_use]
    pub fn secured_audit_log(&self) -> Arc<SecuredAuditLog> {
        Arc::new(SecuredAuditLog::new(Arc::clone(&self.audit)))
    }

    /// 声明「已获得人工审批」（CLI `--approve` / Desktop 确认框）。幂等。
    ///
    /// 这只是**入口声明**，不是审批本身：真正生效的动作发生在
    /// [`Self::acquire_approval`]——落一条 `Approval` 记录并签发一次性令牌，
    /// 令牌当场消费即失效，因此该声明最多只能用一次。
    pub fn grant_approval(&self) {
        self.approval.store(true, Ordering::Release);
    }

    /// 签发并当场消费一张一次性审批令牌，返回可直接入审计的授权上下文。
    ///
    /// 三条硬约束（JPA-05-008 §9、JPA-05-007 §3.5）：
    /// - `--approve` 的布尔声明**不能直接放行**，必须落成 `Approval` 记录并独立持久化；
    /// - 令牌消费即失效，同一批条第二次出示必然被拒（一次性令牌）；
    /// - 核心生产 + R4 要求双人审批，本进程的单人声明不足以放行（四眼原则）。
    fn acquire_approval(
        &self,
        capability: Capability,
        target: &str,
        scope: &ApprovalScope,
        assessment: &jpa_security::RiskAssessment,
        task_id: TaskId,
        now: &Timestamp,
    ) -> Result<AuthorizationContext, JpaError> {
        match check_approval(
            self.approvals.as_ref(),
            capability,
            target,
            scope,
            true,
            now,
        )? {
            // 本进程此前已消费过批条：不得复用，必须重新走审批（§9 一次性令牌）
            ApprovalCheck::Spent(status) => {
                return Err(JpaError::with_kind(
                    ErrorKind::PermissionDenied,
                    format!("审批令牌已{}，不得复用", status.label()),
                )
                .with_exit_code(ExitCode::ApprovalRequired)
                .with_target(capability.label().to_string())
                .with_diagnostic("approval_status", status.label().to_string()));
            }
            // 存在已签发未消费的批条：令牌明文只在签发瞬间返回一次、绝不落盘，
            // 因此跨进程无法出示——如实报错，不假装能凭批条记录放行。
            ApprovalCheck::Available => {
                return Err(JpaError::with_kind(
                    ErrorKind::PermissionDenied,
                    "存在可用批条但本进程不持有令牌明文",
                )
                .with_exit_code(ExitCode::ApprovalRequired)
                .with_target(capability.label().to_string()));
            }
            ApprovalCheck::NotRequired | ApprovalCheck::Missing => {}
        }
        // 声明只能用一次：`swap` 同时充当「本进程已消费的预授权」计数
        if !self.approval.swap(false, Ordering::AcqRel) {
            return Err(JpaError::with_kind(
                ErrorKind::PermissionDenied,
                format!("能力 {} 需要人工审批后才能执行", capability.label()),
            )
            .with_exit_code(ExitCode::ApprovalRequired)
            .with_target(target.to_string())
            .with_diagnostic(
                "how_to_grant",
                "CLI 用 --approve，或在 Desktop 审批面板确认后重试".to_string(),
            ));
        }
        let requester = Approver::human(self.options.principal.clone());
        let authority = Approver::human(APPROVAL_AUTHORITY);
        let mut record = Approval::request(
            requester,
            capability,
            target,
            scope.clone(),
            assessment.effective_risk,
            now,
        );
        record.request_ref = task_id.to_string();
        if two_person_required(assessment.environment, assessment.effective_risk) {
            record.require_two_person();
        }
        self.approvals.save(&record)?;
        let Some(token) = record.grant(
            &authority,
            format!(
                "{} 入口显式批准的 {}",
                self.options.entry,
                capability.label()
            ),
            APPROVAL_TTL_SECS,
            now,
        )?
        else {
            // 双人审批未集齐：记录留在存储里可追查，但本次必须被拒
            self.approvals.save(&record)?;
            return Err(JpaError::with_kind(
                ErrorKind::PermissionDenied,
                "该操作要求双人审批，单次声明不足以放行",
            )
            .with_exit_code(ExitCode::ApprovalRequired)
            .with_target(record.approval_id.to_string()));
        };
        let granted_at = record.granted_at_millis;
        let expires_at = record.expires_at_millis;
        let approval_id = record.approval_id;
        let reason = record.reason.clone();
        let scope_text = scope_text_of(scope);
        record.consume(
            &token.secret,
            scope,
            format!("{}:{}", self.options.entry, task_id),
            now,
        )?;
        self.approvals.save(&record)?;
        debug_assert_eq!(token.approval_id, approval_id, "令牌必须属于刚落盘的批条");
        Ok(AuthorizationContext {
            subject: authority.id,
            target: target.to_string(),
            operation: capability.label().to_string(),
            scope: scope_text,
            reason,
            granted_at_millis: granted_at,
            valid_until_millis: expires_at,
            revoked_at_millis: None,
            revoked_by: None,
            task_ref: Some(task_id.to_string()),
            approval_id: Some(approval_id.to_string()),
        })
    }

    /// 服务入口标签。
    pub fn entry(&self) -> &str {
        &self.options.entry
    }

    /// 平台侧的运行环境画像（§5.1 七层策略求值的第一手输入）。
    ///
    /// 刻意**不**由调用方自报：`same_user_as_target` 与 `production` 是服务构造时
    /// 落定的事实，谁能给它们赋值谁就能给自己放行（O9/O10 同源纪律）。`submit_task`
    /// 与 Agent/Skill 面（`jpa-agent-core::runtime`）都读这一个出口，画像不分两套。
    /// `elevated` 取 `false`：本层不做 root 探测，探测不住就声称未提权是既有口径
    /// （宁可少一项事实，也不伪造一项）。
    pub fn security_environment(&self) -> EnvironmentProfile {
        EnvironmentProfile {
            production: self.config().production,
            same_user_as_target: self.options.same_user_as_target,
            elevated: false,
        }
    }

    /// 当前配置副本。
    pub fn config(&self) -> AppConfig {
        self.config.lock().expect("配置锁中毒").clone()
    }

    /// 配置装载层摘要。
    pub fn config_layers(&self) -> &[String] {
        &self.layers
    }

    /// 键→生效层的映射（`JPA-07-001` §16.2 逐层来源可观测）。
    pub fn config_key_origins(&self) -> &BTreeMap<String, &'static str> {
        &self.key_origins
    }

    /// 注册一个进度订阅者（Desktop 面板 / CLI 进度条）。
    pub fn subscribe(&self, sink: Arc<dyn ProgressSink>) {
        self.sink.subscribers.lock().expect("订阅锁中毒").push(sink);
    }

    /// 版本信息。
    pub fn version(&self) -> AppVersion {
        AppVersion::default()
    }

    /// 产品版本对象（JPA-07-010 §4.3 九类 + §4.4；入口文档 **C5**）。
    ///
    /// 本函数只填 application 层**有资格知道**的两类：
    ///
    /// - `database_schema_version` 取 `jpa_storage::SUPPORTED_SCHEMA_VERSION`——C5 写的是
    ///   「由迁移代码权威输出，不手填」，而这个常量就是迁移框架自己的上界（
    ///   `error.rs` 里那句注释还声明它与 `TABLES` 总数同源）；负值不可能出现（
    ///   `read_user_version` 只接 `0..=`），真出现时给 0 而不是 `u32::MAX`：后者会把
    ///   「不知道」说成「一个非常新的 schema」，与 O9 / ADR-003 D6 同侧的错误。
    /// - `external_tool_compat` 取 `jpa_collector_core::bridge::MIN_BRIDGE_JDK_MAJOR`——
    ///   报的是 attach 路径**真拦的那条界**，不是发布说明里另写的数。
    ///
    /// Desktop / CLI / Skill / Native 四类留 `None`，因为它们不住在本层：`agent-jvmti` 是
    /// `crate-type = ["cdylib"]` 且 `[lib] test = false`，**没有可链接的 rlib 面**，其版本
    /// 只能从制品自身读回；Skill 版本在 `agent-skill`，而本层依架构守护不得依赖 `agent-*`。
    pub fn product_version(&self) -> ProductVersionInfo {
        let mut info = ProductVersionInfo::base(
            u32::try_from(jpa_storage::SUPPORTED_SCHEMA_VERSION).unwrap_or(0),
        );
        info.external_tool_compat = Some(format!(
            "JDK {}+",
            jpa_collector_core::bridge::MIN_BRIDGE_JDK_MAJOR
        ));
        info
    }

    /// 提交任务：安全判定 → 审计 → 状态机 → 落盘。
    pub fn submit_task(&self, mut definition: TaskDefinition) -> Result<SubmitReceipt, JpaError> {
        let config = self.config();
        if definition.queue_timeout.is_none() {
            definition.queue_timeout =
                jpa_kernel::Duration::from_secs(config.queue.timeout_secs as i64).ok();
        }
        definition
            .validate()
            .map_err(|err| err.with_operation("task.submit"))?;
        // 一次提交建立一条内部链路，后续 cancel / 终态 / 持久化共用同一 chain。
        let correlation = CorrelationId::for_task(definition.task_id);
        self.correlations
            .lock()
            .expect("链路锁中毒")
            .insert(definition.task_id, correlation);
        let capability = capability_of(definition.task_type);
        let now = Timestamp::now();
        let declared = self.approval.load(Ordering::Acquire);
        let request = PolicyRequest {
            capability,
            target: definition.name.clone(),
            environment: self.security_environment(),
            // 声明位：调用方「声称已获批」。它不参与放行判断，只进入审计与风险提示。
            approval_granted: declared,
            approvals: 0,
            // 环境等级只能由显式声明推导：production=false 不等于「这是开发环境」，
            // 留 None 让引擎按 §3.4 走保守分支。
            environment_level: config.production.then_some(EnvironmentLevel::Production),
            application: Some(definition.name.clone()),
            jvm_instance: definition.jvm_instance_id.map(|id| id.to_string()),
            // 申报预算取任务定义里的真实值；输出量提交时无法预知，留 None 而不是伪造。
            requested: Some(RequestLimits {
                duration_secs: definition.timeout.map(|d| d.as_secs().max(0) as u64),
                concurrency: Some(u64::from(
                    definition.resource_request.max_parallelism.max(1),
                )),
                output_bytes: Some(definition.resource_request.disk_bytes),
            }),
        };
        // §5.1 七层求值 + §5.2 冲突取更严：要拿到 Evaluation 而不只是结论，
        // 否则风险如何升降、哪一层禁止的，事后无从还原。
        let evaluation = self.policy.evaluate(&request, &now);
        let mut decision = evaluation.decision.clone();
        let policy_name = self.policy.name().to_string();
        let provenance = decision.provenance().clone();

        // 需要审批的能力：布尔声明不能放行，必须真正签发并消费一次性令牌。
        // 失败先记下来，等审计落痕之后再抛错——「拒绝也必须留痕」（§16.3）。
        let scope = ApprovalScope {
            jvm_instance: definition.jvm_instance_id.map(|id| id.to_string()),
            session_id: None,
            operation: Some(capability.label().to_string()),
            collection: None,
            budget_mb: Some(definition.resource_request.memory_bytes / MIB),
            window_secs: definition.timeout.map(|d| d.as_secs().max(0) as u64),
        };
        let mut authorization = None;
        let approval_failure = if capability.requires_approval() && decision.is_allowed() {
            match self.acquire_approval(
                capability,
                &request.target,
                &scope,
                &evaluation.assessment,
                definition.task_id,
                &now,
            ) {
                Ok(context) => {
                    authorization = Some(context);
                    None
                }
                Err(err) => Some(err),
            }
        } else {
            None
        };
        if let Some(err) = &approval_failure {
            decision = Decision::Denied {
                reason: err.summary().to_string(),
                code: err.exit_code(),
                kind: err.kind(),
                provenance: provenance.clone(),
            };
        }
        let mut event = event_from_decision(
            &self.options.principal,
            AuditAction::TaskSubmit,
            &request.target,
            &decision,
            &policy_name,
        )
        .with_task(definition.task_id)
        // §6.1 第 21 项：风险升降过程要落库，不能只留终值
        .with_risk(RiskRecord::from_assessment(
            &evaluation.assessment,
            provenance.risk_assessment_version.clone(),
        ))
        .with_parameters(submit_parameters(&definition, capability, &evaluation));
        if let Some(context) = &authorization {
            event = event.with_authorization(context.clone());
        }
        let event = with_chain(event, correlation);
        self.audit.append(&event)?;
        if let Some(err) = approval_failure {
            telemetry::emit(
                &LogFields::from_error("jpa-application", &err)
                    .task(definition.task_id)
                    .correlation(correlation)
                    .status(LogStatus::Rejected),
                "任务提交缺少可用审批令牌",
            );
            return Err(err);
        }
        if let Err(err) = decision.clone().into_result() {
            // 被拒的提交同样要带上 error_code 与同一链路，否则拒绝原因只能靠时间推测。
            telemetry::emit(
                &LogFields::from_error("jpa-application", &err)
                    .task(definition.task_id)
                    .correlation(correlation)
                    .status(LogStatus::Rejected),
                "任务提交被策略拒绝",
            );
            return Err(err);
        }

        self.counters.lock().expect("计数锁中毒").submitted += 1;
        let mut context = TaskContext::new(definition.task_id, WorkspaceId::new());
        // §13.3 隔离点：任务记录（随后走仓储持久化）只能挂内部链路，
        // 被分析 JVM 的分布式 Trace 由此不可能混进 JPA 的任务存储与审计链。
        if let Some(trace) = correlation.audit_trace() {
            context = context.with_trace(trace);
        }
        let task_id = definition.task_id;
        let receipt = self.manager.submit(definition, context)?;
        let mut counters = self.counters.lock().expect("计数锁中毒");
        counters.admitted += 1;
        drop(counters);
        self.audit.append(&with_chain(
            AuditEvent::new(
                &self.options.principal,
                AuditAction::TaskSubmit,
                receipt.admission,
                AuditOutcome::Allowed,
            )
            .with_task(task_id)
            .with_detail(format!("{:?}", receipt.state)),
            correlation,
        ))?;
        telemetry::emit(
            &LogFields::info("jpa-application", "task.submit")
                .task(task_id)
                .correlation(correlation)
                .status(LogStatus::Started),
            "任务已提交",
        );
        Ok(receipt)
    }

    /// 提交一个纯 CPU 演示任务（`jpa task submit --type demo` 的实现体）。
    pub fn submit_demo(&self, cpu_busy_millis: u64) -> Result<TaskId, JpaError> {
        self.submit_demo_named("demo:cpu-busy", cpu_busy_millis)
    }

    /// 同 [`Self::submit_demo`]，但由调用方指定任务名（CLI `--name`）。
    pub fn submit_demo_named(&self, name: &str, cpu_busy_millis: u64) -> Result<TaskId, JpaError> {
        self.start();
        let mut definition = TaskDefinition::new(TaskType::Parsing, name);
        definition.timeout = jpa_kernel::Duration::from_secs(300).ok();
        let task_id = definition.task_id;
        self.demo_millis
            .lock()
            .expect("演示表锁中毒")
            .insert(task_id, cpu_busy_millis);
        self.submit_task(definition)?;
        Ok(task_id)
    }

    /// 任务列表投影。
    pub fn list_tasks(&self, active_only: bool) -> Result<Vec<TaskDto>, JpaError> {
        let filter = if active_only {
            TaskFilter::active()
        } else {
            TaskFilter::default()
        };
        Ok(self
            .manager
            .list(&filter)?
            .iter()
            .map(TaskDto::from_record)
            .collect())
    }

    /// 单任务状态。
    pub fn task_status(&self, task_id: TaskId) -> Result<TaskDto, JpaError> {
        Ok(TaskDto::from_record(&self.manager.status(task_id)?))
    }

    /// 取消任务并留审计痕（与提交共用同一 `correlation_id`）。
    pub fn cancel_task(&self, task_id: TaskId, reason: &str) -> Result<CancelEffect, JpaError> {
        let correlation = self.chain_or_create(task_id);
        let effect = self.manager.cancel(task_id, reason)?;
        self.audit.append(&with_chain(
            AuditEvent::new(
                &self.options.principal,
                AuditAction::TaskCancel,
                effect.label(),
                AuditOutcome::Cancelled,
            )
            .with_task(task_id)
            .with_detail(reason),
            correlation,
        ))?;
        telemetry::emit(
            &LogFields::info("jpa-application", "task.cancel")
                .task(task_id)
                .correlation(correlation)
                .status(LogStatus::Cancelled),
            "任务取消请求已受理",
        );
        Ok(effect)
    }

    /// 正向查询：任务对应的链路（§13.2 `task_id ↔ correlation_id`）。
    pub fn correlation_of(&self, task_id: TaskId) -> Option<CorrelationId> {
        self.correlations
            .lock()
            .expect("链路锁中毒")
            .get(&task_id)
            .copied()
    }

    /// 反向查询：链路归属哪个任务。优先用链路自身携带的锚点，退回表内扫描。
    pub fn task_of_correlation(&self, correlation: &CorrelationId) -> Option<TaskId> {
        if let Some(task_id) = correlation.task() {
            return Some(task_id);
        }
        self.correlations
            .lock()
            .expect("链路锁中毒")
            .iter()
            .find(|(_, known)| known.same_chain(correlation))
            .map(|(task_id, _)| *task_id)
    }

    /// 任务记录里持久化的内部链路 trace（与日志的 `correlation_id` 同源）。
    pub fn task_trace(&self, task_id: TaskId) -> Option<TraceId> {
        self.correlation_of(task_id).and_then(|c| c.audit_trace())
    }

    /// 取已有链路，没有则补建（覆盖未经 `submit_task` 进入系统的任务）。
    fn chain_or_create(&self, task_id: TaskId) -> CorrelationId {
        if let Some(existing) = self.correlation_of(task_id) {
            return existing;
        }
        let created = CorrelationId::for_task(task_id);
        self.correlations
            .lock()
            .expect("链路锁中毒")
            .insert(task_id, created);
        created
    }

    /// 启动后台泵：派发、超时巡检、演示作业执行。
    pub fn start(&self) {
        let mut slot = self.pump.lock().expect("泵锁中毒");
        if slot.is_some() {
            return;
        }
        let manager = self.manager.clone();
        let stop = Arc::clone(&self.stop);
        let counters = Arc::clone(&self.counters);
        let demo = Arc::clone(&self.demo_millis);
        let correlations = Arc::clone(&self.correlations);
        let concurrency = Arc::clone(&self.concurrency);
        let pressure = Arc::clone(&self.pressure);
        // 背压订阅（JPA-07-005 §12.5）：槽位被其它线程（终态回调）释放/占满时
        // 会推新档位，泵在这里消费。单订阅者前提：`subscribe()` 会把当前档位
        // 记为已推送，因此不会收到重复状态。
        let receiver = concurrency.subscribe();
        let handle = std::thread::Builder::new()
            .name("jpa-task-pump".to_string())
            .spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    let now = Timestamp::now();
                    manager.sweep_deadlines(&now);
                    // 先把真实队深报给并发预算，换回本轮允许派发的批量；
                    // 再取订阅通道里最新的一条覆盖（背压是边沿触发的）。
                    let mut signal = concurrency.report_queue_depth(manager.queue_depth());
                    while let Ok(latest) = receiver.try_recv() {
                        signal = latest;
                    }
                    *pressure.lock().expect("压力锁中毒") = Some(signal.clone());
                    let mut allowance = signal.suggested_batch(DISPATCH_BATCH);
                    while allowance > 0 {
                        // 队列为空与「槽位耗尽被拦下」都体现在 `dispatch_next` 返回 None；
                        // 后者会计入 `slot_denials`，由 `doctor` 暴露而不是默默吐掉。
                        let Some(task_id) = manager.dispatch_next(&now) else {
                            break;
                        };
                        allowance -= 1;
                        counters.lock().expect("计数锁中毒").dispatched += 1;
                        log_pump(
                            &correlations,
                            &manager,
                            task_id,
                            "task.dispatch",
                            LogStatus::Running,
                            "任务已派发",
                        );
                        let millis = demo.lock().expect("演示表锁中毒").remove(&task_id);
                        match millis {
                            Some(value) => {
                                if manager
                                    .run_cpu_demo(task_id, demo_iterations(value))
                                    .is_err()
                                {
                                    let _ = manager.complete(task_id);
                                }
                            }
                            None => {
                                let _ = manager.complete(task_id);
                            }
                        }
                        log_terminal(&correlations, &manager, task_id);
                    }
                    std::thread::sleep(StdDuration::from_millis(2));
                }
            })
            .expect("泵线程必须可创建");
        *slot = Some(handle);
    }

    /// 停止后台泵。
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.pump.lock().expect("泵锁中毒").take() {
            let _ = handle.join();
        }
    }

    /// 等待任务落终态。
    pub fn await_task(
        &self,
        task_id: TaskId,
        timeout: StdDuration,
    ) -> Result<TaskRecord, JpaError> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let record = self.manager.status(task_id)?;
            if record.state.is_terminal() {
                // 等终态回调落地，保证「状态 + 11 项计数」对同一时刻一致
                let notified = std::time::Instant::now() + StdDuration::from_millis(500);
                while !self
                    .sink
                    .finished
                    .lock()
                    .expect("终态集合锁中毒")
                    .contains(&task_id)
                {
                    if std::time::Instant::now() >= notified {
                        break;
                    }
                    std::thread::sleep(StdDuration::from_millis(2));
                }
                return Ok(record);
            }
            if std::time::Instant::now() >= deadline {
                return Err(JpaError::with_kind(ErrorKind::Timeout, "等待任务终态超时")
                    .with_operation("task.await")
                    .with_task_id(task_id)
                    .with_exit_code(ExitCode::Timeout)
                    .with_diagnostic("state", record.state.label()));
            }
            std::thread::sleep(StdDuration::from_millis(2));
        }
    }

    /// 一次性跑完演示场景，返回可直接断言的汇总（DoD1 双入口共用）。
    pub fn run_demo_scenario(
        &self,
        cpu_busy_millis: u64,
        cancel_after_millis: Option<u64>,
    ) -> Result<crate::dto::ScenarioSummary, JpaError> {
        self.run_demo_scenario_named("demo:cpu-busy", cpu_busy_millis, cancel_after_millis, 30)
    }

    /// 同 [`Self::run_demo_scenario`]，但允许指定等待终态的上限（CLI `--wait`）。
    pub fn run_demo_scenario_with_timeout(
        &self,
        cpu_busy_millis: u64,
        cancel_after_millis: Option<u64>,
        wait_secs: u64,
    ) -> Result<crate::dto::ScenarioSummary, JpaError> {
        self.run_demo_scenario_named(
            "demo:cpu-busy",
            cpu_busy_millis,
            cancel_after_millis,
            wait_secs,
        )
    }

    /// 场景的最通用形态：任务名 / CPU 占用时长 / 取消时刻 / 等待上限均由调用方给定。
    ///
    /// 两个产品入口必须只通过本方法产生场景结果，否则 DoD1 无可比性。
    pub fn run_demo_scenario_named(
        &self,
        name: &str,
        cpu_busy_millis: u64,
        cancel_after_millis: Option<u64>,
        wait_secs: u64,
    ) -> Result<crate::dto::ScenarioSummary, JpaError> {
        self.start();
        let task_id = self.submit_demo_named(name, cpu_busy_millis)?;
        if let Some(delay) = cancel_after_millis {
            let manager = self.manager.clone();
            let audit = Arc::clone(&self.audit);
            let principal = self.options.principal.clone();
            std::thread::spawn(move || {
                std::thread::sleep(StdDuration::from_millis(delay));
                if let Ok(effect) = manager.cancel(task_id, "用户请求取消") {
                    let _ = audit.append(
                        &AuditEvent::new(
                            principal,
                            AuditAction::TaskCancel,
                            effect.label(),
                            AuditOutcome::Cancelled,
                        )
                        .with_task(task_id),
                    );
                }
            });
        }
        let record = self.await_task(task_id, StdDuration::from_secs(wait_secs))?;
        let counters = self.snapshot_counters(Some(task_id));
        let snapshot = self.snapshot_dto();
        Ok(crate::dto::ScenarioSummary {
            entry: self.options.entry.clone(),
            task: TaskDto::from_record(&record),
            counters,
            snapshot,
        })
    }

    /// 11 项计数（含派生项）。
    pub fn snapshot_counters(&self, task_id: Option<TaskId>) -> ParityCounters {
        let mut counters = *self.counters.lock().expect("计数锁中毒");
        let snapshot = self.manager.snapshot();
        counters.max_queue_depth = u64::try_from(snapshot.scheduler.max_depth).unwrap_or(u64::MAX);
        counters.audit_records = self.audit.count() as u64;
        counters.transitions = task_id
            .and_then(|id| self.manager.status(id).ok())
            .map(|record| record.transitions.len() as u64)
            .unwrap_or_default();
        counters
    }

    /// 队列与资源快照投影。
    pub fn snapshot_dto(&self) -> SnapshotDto {
        let snapshot: ManagerSnapshot = self.manager.snapshot();
        SnapshotDto {
            queued: snapshot.queued,
            queue_depths: snapshot
                .queue_depths
                .iter()
                .map(|(name, depth)| ((*name).to_string(), *depth))
                .collect(),
            enqueued: snapshot.scheduler.enqueued,
            dispatched: snapshot.scheduler.dispatched,
            removed: snapshot.scheduler.removed,
            boosted: snapshot.scheduler.boosted,
            max_depth: snapshot.scheduler.max_depth as u64,
            allocated_cpu: snapshot.allocated.cpu_units,
            held_bytes: snapshot.held_bytes,
            tracked_jobs: snapshot.tracked,
            records: snapshot.records,
            held_slots: snapshot.held_slots,
            slot_denials: snapshot.slot_denials,
        }
    }

    /// 启动恢复（JPA-07-006 §18.3 七步）。
    pub fn recover(&self) -> Result<jpa_task::RecoveryReport, JpaError> {
        let report = self.manager.recover()?;
        self.audit.append(
            &AuditEvent::new(
                &self.options.principal,
                AuditAction::TaskFinish,
                "startup-recovery",
                if report.is_clean() {
                    AuditOutcome::Allowed
                } else {
                    AuditOutcome::PartiallyAllowed
                },
            )
            .with_detail(report.summary()),
        )?;
        Ok(report)
    }

    /// 修改并持久化配置。
    pub fn set_config(&self, key: &str, value: &str) -> Result<AppConfig, JpaError> {
        let path = self.config_file_path();
        let (next, downgraded) = {
            let mut guard = self.config.lock().expect("配置锁中毒");
            let outcome = guard.set_from(ConfigLayer::UserFile, key, value)?;
            (guard.clone(), outcome.downgraded)
        };
        next.save(&path)?;
        // 被 NonOverridable 拦下的覆盖必须进审计（JPA-07-001 §16.2 末句），
        // 否则用户会以为放宽已生效；这里记 PartiallyAllowed 而不是 Allowed。
        let (outcome, policy, detail) = match &downgraded {
            Some(record) => (
                AuditOutcome::PartiallyAllowed,
                "NonOverridable",
                format!(
                    "{} 层请求值 {} 会放宽该约束，已降级为 {}",
                    record.layer, record.attempted, record.effective
                ),
            ),
            None => (AuditOutcome::Allowed, "user", "value-redacted".to_string()),
        };
        self.audit.append(
            &AuditEvent::new(
                &self.options.principal,
                AuditAction::ConfigChange,
                key,
                outcome,
            )
            .with_policy(policy)
            .with_detail(detail),
        )?;
        tracing::info!(key, path = %path.display(), "配置已更新");
        Ok(next)
    }

    /// 配置文件写入位置：装载期命中的文件优先，否则落在数据目录。
    pub fn config_file_path(&self) -> PathBuf {
        self.config_file.clone()
    }

    /// 已记录的审计事件（仅 ephemeral 模式可见，用于自检与测试）。
    pub fn audit_events(&self) -> Vec<jpa_audit::AuditEvent> {
        self.memory_audit
            .as_ref()
            .map(|sink| sink.events())
            .unwrap_or_default()
    }

    /// 环境自检。逐项给出结论，任一 FAIL 直接反映到退出码。
    pub fn doctor(&self) -> DoctorReport {
        let config = self.config();
        let mut checks: Vec<DoctorCheck> = Vec::new();
        let mut push = |name: &str, status: CheckStatus, detail: String| {
            checks.push(DoctorCheck {
                name: name.to_string(),
                status,
                detail,
            });
        };

        push(
            "version",
            CheckStatus::Ok,
            format!("{} {}", self.version().name, self.version().version),
        );
        match config.validate() {
            Ok(()) => push("config", CheckStatus::Ok, self.layers.join(" | ")),
            Err(err) => push("config", CheckStatus::Fail, err.summary().to_string()),
        }
        for (name, dir) in [("log_dir", &config.log_dir), ("data_dir", &config.data_dir)] {
            match std::fs::create_dir_all(dir).and_then(|_| std::fs::metadata(dir)) {
                Ok(_) => push(
                    name,
                    CheckStatus::Ok,
                    crate::telemetry::redact(&dir.display().to_string()),
                ),
                Err(err) => push(name, CheckStatus::Fail, format!("无法准备目录: {err}")),
            }
        }
        let audit_ok = self
            .audit
            .append(
                &AuditEvent::new(
                    &self.options.principal,
                    AuditAction::Doctor,
                    "self-check",
                    AuditOutcome::Allowed,
                )
                .with_detail("probe"),
            )
            .is_ok();
        push(
            "audit",
            if audit_ok {
                CheckStatus::Ok
            } else {
                CheckStatus::Fail
            },
            format!("已写入 {} 条", self.audit.count()),
        );
        push(
            "task_store",
            match self.manager.list(&TaskFilter::default()) {
                Ok(_) => CheckStatus::Ok,
                Err(_) => CheckStatus::Fail,
            },
            match self.manager.list(&TaskFilter::default()) {
                Ok(records) => format!("在册任务 {} 个", records.len()),
                Err(err) => err.summary().to_string(),
            },
        );
        let snapshot = self.manager.snapshot();
        push(
            "queue",
            CheckStatus::Ok,
            format!(
                "排队 {} / 派发 {} / 最大深度 {}",
                snapshot.queued, snapshot.scheduler.dispatched, snapshot.scheduler.max_depth
            ),
        );
        push(
            "cpu_pool",
            if config.runtime.cpu_workers > 0 {
                CheckStatus::Ok
            } else {
                CheckStatus::Fail
            },
            format!(
                "workers={} queue={} blocking={}",
                config.runtime.cpu_workers,
                config.runtime.cpu_queue,
                config.runtime.blocking_permits
            ),
        );
        push(
            "budget",
            if config.budget.reserved_cpu_units <= config.budget.cpu_units {
                CheckStatus::Ok
            } else {
                CheckStatus::Warn
            },
            format!(
                "cpu {}/{} mem {}MiB",
                snapshot.allocated.cpu_units,
                config.budget.cpu_units,
                config.budget.memory.max_process_memory_mb
            ),
        );
        push(
            "policy",
            CheckStatus::Ok,
            format!("引擎={} 生产环境={}", self.policy.name(), config.production),
        );
        // --- 真实资源计量（WP-P1-007，关闭 R-15）-------------------------------
        // 双源对照的结果必须原样暴露：可疑就是可疑，不允许因为「拿到了数字」
        // 就报 Ok（ADR-003 决策 C3：来源不一致不静默择一）。
        let evidence = check_memory_evidence();
        let (memory_status, memory_detail) = match &evidence.check {
            CrossCheck::Consistent {
                os_bytes,
                allocated_bytes,
                deviation,
            } => (
                CheckStatus::Ok,
                format!(
                    "rss {} MiB / 计数 {} MiB / 偏差 {deviation:.2}x",
                    os_bytes / MIB,
                    allocated_bytes / MIB
                ),
            ),
            CrossCheck::Suspicious { .. } => (CheckStatus::Warn, evidence.check.detail()),
            // 「无法对照」不等于「可疑」：只有一个来源、或样本扣掉底座后不足以比较时，
            // 自检要如实标成不可判定，而不是把观测局限升级成告警——那会让
            // `jpa doctor` 在一切正常时返回 PARTIAL_SUCCESS。
            CrossCheck::Inconclusive { .. } => (CheckStatus::Unavailable, evidence.check.detail()),
        };
        push("memory_rss", memory_status, memory_detail);
        match usable_disk_bytes(&self.disk_probe_path, self.disk_watermark_bytes) {
            Ok(headroom) => push(
                "disk_space",
                if headroom.usable_bytes > 0 {
                    CheckStatus::Ok
                } else {
                    CheckStatus::Warn
                },
                format!(
                    "{} 可用 {} MiB，水位 {} MiB 后仍可写 {} MiB",
                    crate::telemetry::redact(&self.disk_probe_path.display().to_string()),
                    headroom.available_bytes / MIB,
                    headroom.watermark_bytes / MIB,
                    headroom.usable_bytes / MIB
                ),
            ),
            Err(err) => push(
                "disk_space",
                CheckStatus::Unavailable,
                err.summary().to_string(),
            ),
        }
        push(
            "handles",
            if self.handles.limit() > 0 {
                CheckStatus::Ok
            } else {
                CheckStatus::Fail
            },
            format!(
                "上限 {} 在册 {} 来源 {}",
                self.handles.limit(),
                self.handles.in_use(),
                self.handles.source()
            ),
        );
        let signal: BackpressureSignal = self.concurrency.signal();
        let denials = self.manager.slot_denials();
        push(
            "concurrency",
            if signal.level == PressureLevel::Critical {
                CheckStatus::Warn
            } else {
                CheckStatus::Ok
            },
            format!(
                "{} · async {}/{} blocking {}/{} cpu {}/{} · 在册 {} · 拦下 {} 次",
                signal.level.label(),
                signal.in_use[0],
                signal.limits[0],
                signal.in_use[1],
                signal.limits[1],
                signal.in_use[2],
                signal.limits[2],
                self.manager.held_slots(),
                denials
            ),
        );
        push(
            "clock",
            match Timestamp::now().unix_millis() {
                Some(_) => CheckStatus::Ok,
                None => CheckStatus::Unavailable,
            },
            "系统时钟可读".to_string(),
        );
        push(
            "containers",
            CheckStatus::Unavailable,
            "Docker daemon 未运行，容器维度本轮不可判定（POC-02 限制）".to_string(),
        );
        // 日志子系统必须可被自检看到（JPA-07-001 §13.1/§13.2）：级别指令、
        // 轮转策略、以及「配了但未生效」的脱敏规则与未知组件都不得默默吞掉。
        match crate::telemetry::preview(&config) {
            Ok(report) => {
                let rotation = match report.rotation {
                    crate::telemetry::RotationMode::Size {
                        max_bytes,
                        keep_files,
                    } => format!("按大小 {max_bytes}B×{keep_files}"),
                    crate::telemetry::RotationMode::Daily => "按天".to_string(),
                };
                push(
                    "logging",
                    if report.rejected_patterns.is_empty() && report.unknown_components.is_empty() {
                        CheckStatus::Ok
                    } else {
                        CheckStatus::Warn
                    },
                    format!(
                        "{rotation} / 指令 {} 条 / 非法正则 {} / 未知组件 {}",
                        report.directives.len(),
                        report.rejected_patterns.len(),
                        report.unknown_components.len()
                    ),
                );
            }
            Err(err) => push("logging", CheckStatus::Fail, err.summary().to_string()),
        }

        let passed = checks
            .iter()
            .filter(|c| c.status == CheckStatus::Ok)
            .count();
        let warned = checks
            .iter()
            .filter(|c| c.status == CheckStatus::Warn)
            .count();
        let failed = checks
            .iter()
            .filter(|c| c.status == CheckStatus::Fail)
            .count();
        DoctorReport {
            version: self.version(),
            checks,
            passed,
            warned,
            failed,
            layers: self.layers.clone(),
        }
    }
}

/// 给审计事件挂上内部链路。§13.3：只有内部命名空间才会真的挂上 trace。
fn with_chain(event: AuditEvent, correlation: CorrelationId) -> AuditEvent {
    match correlation.audit_trace() {
        Some(trace) => event.with_trace(trace),
        None => event,
    }
}

/// 任务状态 → 日志 `status`（未命中取值域时按进行中处理，不伪造终态）。
fn log_status_of(state: jpa_task::TaskState) -> LogStatus {
    LogStatus::parse(state.label()).unwrap_or(LogStatus::Running)
}

/// 两个时刻之间的毫秒间隔；任一缺失或倒序则不给耗时。
fn elapsed_millis(start: Option<&Timestamp>, end: Option<&Timestamp>) -> Option<u64> {
    let start = start?.unix_millis()?;
    let end = end?.unix_millis()?;
    u64::try_from(end.checked_sub(start)?).ok()
}

/// 记录一个任务生命周期节点（非终态）。
fn log_pump(
    correlations: &Arc<Mutex<HashMap<TaskId, CorrelationId>>>,
    manager: &TaskManager,
    task_id: TaskId,
    operation: &str,
    status: LogStatus,
    message: &str,
) {
    if let Ok(record) = manager.status(task_id) {
        emit_task_log(correlations, &record, operation, status, message);
    }
}

/// 记录终态节点：状态与耗时均取自实际落库的记录，不靠调用方口述。
fn log_terminal(
    correlations: &Arc<Mutex<HashMap<TaskId, CorrelationId>>>,
    manager: &TaskManager,
    task_id: TaskId,
) {
    if let Ok(record) = manager.status(task_id) {
        let status = log_status_of(record.state);
        emit_task_log(
            correlations,
            &record,
            "task.complete",
            status,
            "任务进入终态",
        );
    }
}

/// 组装并输出一条带 `correlation_id`（必要时带 `duration`）的任务日志。
fn emit_task_log(
    correlations: &Arc<Mutex<HashMap<TaskId, CorrelationId>>>,
    record: &TaskRecord,
    operation: &str,
    status: LogStatus,
    message: &str,
) {
    let task_id = record.definition.task_id;
    let mut fields = LogFields::info("jpa-application", operation)
        .task(task_id)
        .status(status);
    if let Some(correlation) = correlations
        .lock()
        .expect("链路锁中毒")
        .get(&task_id)
        .copied()
    {
        fields = fields.correlation(correlation);
    }
    if let Some(millis) = elapsed_millis(record.started_at.as_ref(), record.finished_at.as_ref()) {
        fields = fields.duration_ms(millis);
    }
    telemetry::emit(&fields, message);
}

/// 由任务类型推断所需能力（JPA-05-007 的粗粒度映射）。
fn capability_of(task_type: TaskType) -> Capability {
    if task_type.touches_live_jvm() {
        Capability::AttachToJvm
    } else {
        Capability::ReadOfflineFile
    }
}

fn quota_of(budget: &crate::config::BudgetConfig) -> ResourceQuota {
    ResourceQuota {
        cpu_units: budget.cpu_units,
        memory_bytes: budget.memory.max_process_memory_mb * 1024 * 1024,
        io_weight: 4,
        disk_bytes: budget.disk.max_temp_space_mb * 1024 * 1024,
    }
}

/// 审批令牌有效期（秒）。批条不该长期悬空，过期后必须重新申请（§9.4）。
const APPROVAL_TTL_SECS: u64 = 300;

/// 人工审批 authority 的身份标识。
///
/// 自动化身份不能签发批条（§15「Agent 无法自行审批」），这里代表的是
/// 在入口之外完成审批的**人类** authority；若本机用户恰好同名，
/// `grant` 会因申请人=审批人而拒绝，属于四眼原则的正确行为。
const APPROVAL_AUTHORITY: &str = "local-approval-authority";

/// 作用域的文字化描述（审计里要能读出「批的是哪一维」）。
fn scope_text_of(scope: &ApprovalScope) -> String {
    let mut parts = Vec::new();
    if let Some(value) = &scope.jvm_instance {
        parts.push(format!("jvm={value}"));
    }
    if let Some(value) = &scope.operation {
        parts.push(format!("operation={value}"));
    }
    if let Some(value) = &scope.collection {
        parts.push(format!("collection={value}"));
    }
    if let Some(value) = scope.budget_mb {
        parts.push(format!("budget_mb={value}"));
    }
    if let Some(value) = scope.window_secs {
        parts.push(format!("window_secs={value}"));
    }
    if parts.is_empty() {
        "未限定（该批条对本能力的任意作用域生效）".to_string()
    } else {
        parts.join(",")
    }
}

/// 提交请求的参数摘要（§6.1 第 18 项）。只记申报值与预算，不记命令行。
fn submit_parameters(
    definition: &TaskDefinition,
    capability: Capability,
    evaluation: &jpa_security::Evaluation,
) -> OperationParameters {
    let mut params = OperationParameters::new();
    params
        .insert("task_type", format!("{:?}", definition.task_type))
        .insert("capability", capability.label())
        .insert("environment", evaluation.assessment.environment.label())
        .insert(
            "effective_risk",
            evaluation.assessment.effective_risk.label(),
        )
        .insert(
            "requested_cpu_units",
            definition.resource_request.cpu_units.to_string(),
        )
        .insert(
            "requested_memory_bytes",
            definition.resource_request.memory_bytes.to_string(),
        )
        .insert(
            "requested_disk_bytes",
            definition.resource_request.disk_bytes.to_string(),
        )
        .insert(
            "timeout_secs",
            definition
                .timeout
                .map(|d| d.as_secs().to_string())
                .unwrap_or_else(|| "unbounded".to_string()),
        );
    for limit in &evaluation.assessment.restrictions {
        // 限制条款逐条落库，事后才知道「当时被什么框住了」
        params.insert("restriction", limit.clone());
    }
    params
}

/// 每轮默认派发批量（处于高压/满档时被背压信号收缩）。
const DISPATCH_BATCH: usize = 8;

/// 仓储别名，便于 feature 门控下统一装箱。
type TaskRepositoryAlias = dyn jpa_task::TaskRepository;

/// 由配置推导三类槽位上限与队列水位（不发明新配置项，JPA-07-001 §16.1 已定义这些）。
///
/// 映射关系：`cpu` 受 `budget.max_cpu_workers`、`blocking` 受 `runtime.blocking_permits`、
/// `async` 受 `budget.max_concurrent_tasks`；队列水位以 `runtime.cpu_queue`（池的
/// 真实排队上限）为硬上限，高水位取其一半、低水位取八分之一（至少 1），
/// 保证 `low < high ≤ max` 成立（`ConcurrencyLimits::validate` 会拒绝自相矛盾的配置）。
fn concurrency_limits(
    cpu_workers: usize,
    blocking_permits: usize,
    max_concurrent_tasks: usize,
    cpu_queue: usize,
) -> ConcurrencyLimits {
    // `usize → u64` 不会溢出；下限 1 是硬要求：槽位为 0 意味着永远派发不出去。
    let class = |value: usize| u64::try_from(value).unwrap_or(u64::MAX).max(1);
    let queue_max = cpu_queue.max(4);
    ConcurrencyLimits {
        classes: [
            ClassLimit {
                class: SchedulerClass::Async,
                max: class(max_concurrent_tasks),
            },
            ClassLimit {
                class: SchedulerClass::Blocking,
                max: class(blocking_permits),
            },
            ClassLimit {
                class: SchedulerClass::Cpu,
                max: class(cpu_workers),
            },
        ],
        queue_high: queue_max / 2,
        queue_low: (queue_max / 8).max(1),
        queue_max,
    }
}

/// 读取或首次建定工作区身份（`<data_dir>/workspace.id`）。
///
/// 三个设计选择都是刻意的：
///
/// 1. **不用数据目录路径派生身份**（哪怕 UUIDv5 可以做得很干净）：目录会被重命名
///    或搬家，一旦身份随路径变，历史 `dataset` 行的 `workspace_id` 就全成孤儿，而
///    JPA-07-005 §13.3 的「旧版本可回溯」恰好依赖它。
/// 2. **不从已登记数据集反查身份**：`DatasetStore::list` 本身就按 `workspace_id` 过
///    滤，身份未知时一行也列不出来——循环依赖。
/// 3. **文件内容不可解析时报错而不是重新 mint**：静默换身份会把旧数据变成看不见的
///    孤儿，那比「命令跑不起来」严重得多。
///
/// 写入用 `create_new`，两个 CLI 进程同时首次启动时输的一方必须改用赢的一方的
/// 身份（last-writer-wins 会凭空造出两个工作区）。
fn load_or_create_workspace_id(data_dir: &Path) -> Result<WorkspaceId, JpaError> {
    let file = data_dir.join("workspace.id");
    let fail = |err: std::io::Error, action: &str| {
        JpaError::storage_failure(format!(
            "{}工作区身份文件失败: {}（{}）",
            action,
            file.display(),
            err
        ))
        .with_operation("application.workspace_id")
        .with_module("jpa-application")
        .with_cause(err)
    };
    if let Ok(text) = std::fs::read_to_string(&file) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return WorkspaceId::parse(trimmed).map_err(|error| {
                JpaError::invalid_input(format!(
                    "工作区身份文件内容不是合法 UUID: {}（实得 {trimmed}）",
                    file.display()
                ))
                .with_operation("application.workspace_id")
                .with_module("jpa-application")
                .with_diagnostic(
                    "consequence",
                    "该文件丢失或改写后旧数据集将无法按工作区取回",
                )
                .with_cause(error)
            });
        }
    }
    let minted = WorkspaceId::new();
    let created = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&file)
        .map(|mut handle| {
            use std::io::Write as _;
            handle
                .write_all(format!("{minted}\n").as_bytes())
                .map(|()| minted)
        });
    match created {
        Ok(Ok(id)) => Ok(id),
        Ok(Err(err)) => Err(fail(err, "写入")),
        Err(exists) if exists.kind() == std::io::ErrorKind::AlreadyExists => {
            // 另一个进程抢先定了身份：复用它，否则同一目录会被劈成两个工作区。
            let text = std::fs::read_to_string(&file).map_err(|err| fail(err, "读取"))?;
            WorkspaceId::parse(text.trim()).map_err(|error| {
                JpaError::invalid_input(format!(
                    "并发创建的工作区身份文件不可解析: {}",
                    file.display()
                ))
                .with_operation("application.workspace_id")
                .with_module("jpa-application")
                .with_cause(error)
            })
        }
        Err(err) => Err(fail(err, "创建")),
    }
}

/// 往回找第一个真实存在的目录，用于 `statvfs`。
///
/// `data_dir` 可能尚未创建（ephemeral 模式、首次启动），而 `statvfs` 对不存在的路径
/// 会直接失败。取最近的存在上级目录，判定的仍是同一个文件系统，不是伪造读数。
fn nearest_existing_dir(path: &Path) -> PathBuf {
    let mut cursor = path;
    loop {
        if cursor.is_dir() {
            return cursor.to_path_buf();
        }
        match cursor.parent() {
            Some(parent) => cursor = parent,
            None => return std::env::temp_dir(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_contracts::NullProgressSink;
    use jpa_task::TaskState;

    fn service(ephemeral: bool) -> ApplicationService {
        let dir = tempfile::tempdir().unwrap();
        let mut config = AppConfig::with_data_dir(dir.path());
        config.budget.cpu_units = 4;
        config.budget.reserved_cpu_units = 1;
        config.runtime.cpu_workers = 2;
        let loaded = LoadedConfig {
            config,
            layers: vec![],
            file: None,
            files: vec![],
            downgrades: vec![],
            origins: BTreeMap::new(),
        };
        let options =
            ServiceOptions::new("test", if ephemeral { "unit" } else { "unit2" }).ephemeral();
        let service = ApplicationService::bootstrap(&loaded, options).unwrap();
        // 目录由 bootstrap 创建，`dir` 需在此处保持存活
        std::mem::forget(dir);
        service
    }

    #[test]
    fn non_overridable_relax_attempt_is_audited_as_partial() {
        // 计划 §1：安全策略不得被任务参数无条件覆盖，而且覆盖尝试必须进审计。
        let service = service(true);
        service.set_config("production", "true").unwrap();
        service.set_config("production", "false").unwrap();
        assert!(service.config().production, "降级后生产保护必须仍为 true");
        let event = service
            .audit_events()
            .into_iter()
            .rev()
            .find(|e| e.action == AuditAction::ConfigChange)
            .expect("配置写入必须留痕");
        assert_eq!(event.outcome, AuditOutcome::PartiallyAllowed);
        assert_eq!(event.policy.as_deref(), Some("NonOverridable"));
    }

    #[test]
    fn correlation_chain_spans_submit_and_cancel() {
        // 计划 §2：task_id ↔ correlation_id 在 submit / cancel 上必须是同一条链。
        let service = service(true);
        let tasks: Vec<TaskId> = (0..3).map(|_| service.submit_demo(500).unwrap()).collect();
        let target = tasks[0];
        let correlation = service.correlation_of(target).expect("提交必须建立链路");
        assert_eq!(correlation.task(), Some(target), "链路自身必须携带任务锚点");
        assert_eq!(service.task_of_correlation(&correlation), Some(target));
        service.cancel_task(target, "链路测试").unwrap();
        let expected = correlation.audit_trace();
        let traces: Vec<Option<jpa_kernel::TraceId>> = service
            .audit_events()
            .iter()
            .filter(|event| event.task_id == Some(target))
            .map(|event| event.trace_id)
            .collect();
        assert!(
            traces.len() >= 3,
            "提交两次 + 取消一次都应在链上: {traces:?}"
        );
        assert!(
            traces.iter().all(|trace| *trace == expected),
            "同一任务的审计记录必须共享同一 trace: {traces:?} vs {expected:?}"
        );
        // 不同任务不得落在同一条链上
        assert_ne!(
            service.correlation_of(tasks[1]).unwrap().audit_trace(),
            expected
        );
        for id in &tasks[1..] {
            service.cancel_task(*id, "清理").ok();
        }
        service.shutdown();
    }

    #[test]
    fn persisted_task_record_shares_the_log_correlation() {
        // 存储侧（任务记录随仓储落库）与日志侧必须同源，否则关联链断开。
        let service = service(true);
        let task_id = service.submit_demo(1).unwrap();
        let correlation = service.correlation_of(task_id).unwrap();
        let record = service
            .await_task(task_id, StdDuration::from_secs(10))
            .unwrap();
        assert_eq!(record.state, TaskState::Completed);
        assert_eq!(record.context.trace_id, correlation.audit_trace());
        assert_eq!(service.task_trace(task_id), record.context.trace_id);
        assert_eq!(log_status_of(record.state), LogStatus::Success);
        // §13.3：被分析 JVM 的 Trace 永远拿不到内部审计 trace
        let external = CorrelationId::from_target_trace(jpa_kernel::TraceId::new());
        assert!(external.audit_trace().is_none());
        assert!(with_chain(
            AuditEvent::new(
                "test",
                AuditAction::TaskSubmit,
                "target",
                AuditOutcome::Allowed
            ),
            external
        )
        .trace_id
        .is_none());
        service.shutdown();
    }

    #[test]
    fn submit_and_complete_updates_counters_and_audit() {
        let service = service(true);
        let task_id = service.submit_demo(5).unwrap();
        let record = service
            .await_task(task_id, StdDuration::from_secs(10))
            .unwrap();
        assert_eq!(record.state, TaskState::Completed);
        let counters = service.snapshot_counters(Some(task_id));
        assert_eq!(counters.submitted, 1);
        assert_eq!(counters.admitted, 1);
        assert_eq!(counters.completions, 1);
        assert_eq!(counters.failures, 0);
        assert!(counters.audit_records >= 2, "提交路径必须留审计");
        assert!(counters.progress_events >= 1);
        assert!(counters.transitions >= 4);
        service.shutdown();
    }

    #[test]
    fn cancel_in_queue_is_terminal_and_audited() {
        let service = service(true);
        // 先占满派发，再提交一个排队任务，取消应即时生效
        let busy: Vec<TaskId> = (0..6).map(|_| service.submit_demo(400).unwrap()).collect();
        let last = busy[busy.len() - 1];
        let effect = service.cancel_task(last, "测试取消").unwrap();
        assert!(matches!(
            effect,
            CancelEffect::Dequeued | CancelEffect::Signalled | CancelEffect::Immediate
        ));
        let record = service.manager.status(last).unwrap();
        assert!(
            record.state == TaskState::Cancelled || record.state == TaskState::Cancelling,
            "取消后必须离开排队/执行态，实际 {}",
            record.state.label()
        );
        for id in &busy[..busy.len() - 1] {
            service.cancel_task(*id, "清理").ok();
        }
        service.shutdown();
    }

    /// 三类槽位一律收紧到 `slots`，用来验证派发真的受预算约束。
    fn service_with_slots(slots: usize) -> ApplicationService {
        let dir = tempfile::tempdir().unwrap();
        let mut config = AppConfig::with_data_dir(dir.path());
        config.budget.cpu_units = 4;
        config.budget.reserved_cpu_units = 1;
        config.runtime.cpu_workers = slots;
        config.runtime.cpu_queue = 4;
        config.runtime.blocking_permits = slots;
        config.budget.max_cpu_workers = slots;
        config.budget.max_concurrent_tasks = slots;
        let loaded = LoadedConfig {
            config,
            layers: vec![],
            file: None,
            files: vec![],
            downgrades: vec![],
            origins: BTreeMap::new(),
        };
        let service =
            ApplicationService::bootstrap(&loaded, ServiceOptions::new("test", "unit").ephemeral())
                .unwrap();
        std::mem::forget(dir);
        service
    }

    #[test]
    fn real_resource_limits_are_wired_and_visible_in_doctor() {
        // 计划 §3：真实预算必须接在派发链路上，而且能从自检读回来——
        // 只在 `jpa-task` 的单测里构造预算，等于没有接线。
        let service = service(true);
        let budget = service
            .manager
            .concurrency_budget()
            .expect("bootstrap 必须把并发预算接给 TaskManager");
        assert!(
            service.manager.has_admission_environment(),
            "准入必须能看到真实的句柄/磁盘环境，否则只能退回纯算术账本"
        );
        let config = service.config();
        let max = |class: SchedulerClass| budget.limits().max_of(class);
        assert_eq!(
            max(SchedulerClass::Cpu),
            u64::try_from(config.budget.max_cpu_workers).unwrap(),
            "CPU 槽位必须等于配置的硬上限，不是拍脑袋的常量"
        );
        assert_eq!(
            max(SchedulerClass::Async),
            u64::try_from(config.budget.max_concurrent_tasks).unwrap()
        );
        assert_eq!(
            max(SchedulerClass::Blocking),
            u64::try_from(config.runtime.blocking_permits).unwrap()
        );
        if let Err(err) = budget.limits().validate() {
            panic!("由配置推导的并发限额必须自洽: {err}");
        }
        // 句柄上限来自 `getrlimit`，读不到就是缺陷（不允许伪造）。
        assert!(service.handles.limit() > 0, "句柄上限必须实测得到");
        assert!(!service.handles.source().is_empty());

        let report = service.doctor();
        for name in ["memory_rss", "disk_space", "handles", "concurrency"] {
            let check = report
                .checks
                .iter()
                .find(|check| check.name == name)
                .unwrap_or_else(|| panic!("资源自检项 {name} 必须存在"));
            assert_ne!(
                check.status,
                CheckStatus::Fail,
                "{name}: {:?}",
                check.detail
            );
            assert!(!check.detail.is_empty(), "{name} 必须给出实测依据");
        }
        service.shutdown();
    }

    #[test]
    fn dispatch_stops_when_the_slot_budget_is_exhausted() {
        // 计划 §3：槽位耗尽时不得再派发，也不得先把任务伪造成执行中再说。
        let service = service_with_slots(1);
        // 占满唯一的 CPU 槽位：这模拟的是另一个持有者（第二个入口 / 并发会话）
        // 已经把名额用掉，泵必须能看到并让路。
        let held = service
            .concurrency
            .try_acquire(SchedulerClass::Cpu)
            .expect("第一枚槽位必须能拿到");
        assert_eq!(service.concurrency.in_use(SchedulerClass::Cpu), 1);
        let task_id = service.submit_demo_named("gated:cpu-busy", 20).unwrap();
        let mut denied = false;
        for _ in 0..400 {
            if service.manager.slot_denials() > 0 {
                denied = true;
                break;
            }
            std::thread::sleep(StdDuration::from_millis(5));
        }
        assert!(denied, "槽位耗尽后泵必须计入 slot_denials，而不是静默跳过");
        let record = service.manager.status(task_id).unwrap();
        assert!(
            !matches!(record.state, TaskState::Scheduled | TaskState::Running),
            "被拦下时不得伪造成已派发/执行中，实际 {}",
            record.state.label()
        );
        assert_eq!(
            service.manager.held_slots(),
            0,
            "拦下的一轮不得占用槽位（测试线程自己那一枚除外）"
        );
        assert!(
            service.snapshot_dto().queued >= 1,
            "任务必须原样留在队列里，不丢排队资格"
        );
        drop(held);
        let record = service
            .await_task(task_id, StdDuration::from_secs(20))
            .expect("槽位释放后必须能派发并完成");
        assert_eq!(record.state, TaskState::Completed, "{:?}", record.state);
        assert_eq!(service.manager.held_slots(), 0, "终态后槽位必须自动归还");
        assert_eq!(service.concurrency.in_use(SchedulerClass::Cpu), 0);
        service.shutdown();
    }

    #[test]
    fn doctor_reports_all_checks() {
        let service = service(true);
        let report = service.doctor();
        assert_eq!(report.checks.len(), 17, "自检项必须齐全");
        assert!(report.healthy(), "{:?}", report.checks);
        assert_eq!(report.exit_code(), ExitCode::Success);
        assert!(report.layers.is_empty() || !report.layers[0].is_empty());
        service.shutdown();
    }

    #[test]
    fn version_and_snapshot_are_serializable() {
        let service = service(true);
        let version = service.version();
        assert_eq!(version.modules.len(), 6);
        let json = serde_json::to_string(&version).unwrap();
        // 版本锚点跟着 `[workspace.package] version` 走：P2/M2 起为 0.3.0。
        // 断言取 `env!` 而不是写死数字——否则每次升版本都要改测试，而漏改的测试
        // 会一直绿着并给出一个假的产品版本。
        assert!(json.contains(env!("CARGO_PKG_VERSION")), "{json}");
        let snapshot = service.snapshot_dto();
        assert_eq!(snapshot.queue_depths.len(), 6);
        service.shutdown();
    }

    #[test]
    fn null_sink_can_be_subscribed() {
        let service = service(true);
        service.subscribe(Arc::new(NullProgressSink));
        let task_id = service.submit_demo(1).unwrap();
        service
            .await_task(task_id, StdDuration::from_secs(10))
            .unwrap();
        service.shutdown();
    }
}
