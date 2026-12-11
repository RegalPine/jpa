//! 任务管理器：把状态机、准入、队列、执行体、超时/重试与持久化串成一条纵向链路。
//!
//! 设计约束：
//! - 仓储写入先于内存状态对外可见，保证进程崩溃后恢复入口能看到一致快照；
//! - 锁内只做状态计算，`ProgressSink` 回调一律在锁外派发，避免订阅者反压拖死调度；
//! - 所有状态变更必须经 [`crate::core::lifecycle::TaskRecord::transition_to`]，
//!   杜绝绕过状态机的赋值。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use jpa_contracts::{ProgressSink, TaskOutcome};
use jpa_kernel::{ExitCode, JpaError, TaskId, Timestamp};

use crate::concurrency::{ConcurrencyBudget, SchedulerClass};
use crate::core::context::TaskContext;
use crate::core::definition::{RecoveryPolicy, TaskDefinition, TaskType};
use crate::core::lifecycle::{DeadlineKind, TaskRecord};
use crate::core::progress::TaskProgress;
use crate::core::recovery::{recover_one, CheckpointProbe, RecoveryReport, RecoveryStep};
use crate::core::state::{OperationSource, TaskState};
use crate::persistence::{TaskExecution, TaskFilter, TaskRepository};
use crate::resource::{
    Admission, AdmissionDecision, EnvironmentProbe, HandleBudget, ResourceBudget, ResourceLedger,
    ResourceQuota,
};
use crate::scheduler::{FairnessPolicy, SchedulerStats, TaskQueue};
use crate::worker::{CancellationToken, JobHandle, WorkerHost};

/// 提交结果：任务身份 + 准入结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubmitReceipt {
    /// 任务身份
    pub task_id: TaskId,
    /// 提交后的状态
    pub state: TaskState,
    /// 准入结论标签
    pub admission: &'static str,
    /// 实际授予的配额
    pub granted: ResourceQuota,
}

/// 取消结果，用于区分「立即出队」与「等待执行体让出」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelEffect {
    /// 仍在队列中，已主动出队并即时终结
    Dequeued,
    /// 正在执行，已发出协作式取消信号
    Signalled,
    /// 尚未派发，直接终结
    Immediate,
}

impl CancelEffect {
    /// 规范标签。
    pub fn label(self) -> &'static str {
        match self {
            CancelEffect::Dequeued => "CANCELLED_IN_QUEUE",
            CancelEffect::Signalled => "CANCELLING",
            CancelEffect::Immediate => "CANCELLED",
        }
    }
}

/// 管理器内部状态。
struct Inner {
    records: HashMap<TaskId, TaskRecord>,
    queue: TaskQueue,
    ledger: ResourceLedger,
    tokens: HashMap<TaskId, CancellationToken>,
    handles: HashMap<TaskId, JobHandle>,
    /// 退避到期时刻：到点后才允许重新出队
    retry_at: HashMap<TaskId, Timestamp>,
    /// 在飞作业的并发槽位守卫（WP-P1-007）：持有到终态/重新排队为止，
    /// 靠 `Drop` 归还，因此不存在「忘了 release」这条泄漏路径。
    permits: HashMap<TaskId, crate::concurrency::ConcurrencyPermit>,
    /// 因槽位耗尽而未能派发的次数（证明「先拒绝」路径真的在工作）。
    slot_denials: u64,
    /// 已发出终态回调的任务。`CANCELLING → CANCELLED` 存在两条收敛路径，
    /// 缺了这层哨兵会把同一次取消计成两次（JPA-07-006 §6.1 终态唯一）。
    finished: HashSet<TaskId>,
}

/// 真实环境准入的接线（WP-P1-007）。
///
/// 由应用层（知道数据目录与配置水位）注入；不注入时 `TaskManager` 保持
/// 纯算术准入（单测与库使用者不受平台影响）。
#[derive(Debug, Clone)]
pub struct AdmissionEnvironment {
    /// 句柄预算（`getrlimit` 上限 + RAII 自计）
    pub handles: Arc<HandleBudget>,
    /// 写入目标目录；`None` 表示不做磁盘判定（不伪造余量）
    pub disk_path: Option<PathBuf>,
    /// 写前水位字节（§18.4）
    pub watermark_bytes: u64,
}

/// 任务管理器。
///
/// 内部字段均为 `Arc`，因此 `clone()` 得到的是同一实例的另一个句柄，
/// 供执行体回调与 Application Service 共享。
#[derive(Clone)]
pub struct TaskManager {
    inner: Arc<Mutex<Inner>>,
    repository: Arc<dyn TaskRepository>,
    sink: Arc<dyn ProgressSink>,
    host: Arc<WorkerHost>,
    budget: Arc<ResourceBudget>,
    admission_env: Arc<Mutex<Option<AdmissionEnvironment>>>,
    concurrency: Arc<Mutex<Option<Arc<ConcurrencyBudget>>>>,
}

impl TaskManager {
    /// 构造管理器。
    pub fn new(
        repository: Arc<dyn TaskRepository>,
        sink: Arc<dyn ProgressSink>,
        host: Arc<WorkerHost>,
        budget: ResourceBudget,
        fairness: FairnessPolicy,
    ) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                records: HashMap::new(),
                queue: TaskQueue::new(fairness),
                ledger: ResourceLedger::new(),
                tokens: HashMap::new(),
                handles: HashMap::new(),
                retry_at: HashMap::new(),
                permits: HashMap::new(),
                slot_denials: 0,
                finished: HashSet::new(),
            })),
            repository,
            sink,
            host,
            budget: Arc::new(budget),
            admission_env: Arc::new(Mutex::new(None)),
            concurrency: Arc::new(Mutex::new(None)),
        }
    }

    /// 接入真实环境上限（内存双源 / 磁盘水位 / 句柄表）。
    ///
    /// `clone()` 共享同一份设置，所以上层在启动时接线一次即可。
    pub fn attach_admission_environment(&self, env: AdmissionEnvironment) {
        *self
            .admission_env
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(env);
    }

    /// 当前是否已接入真实环境准入。
    pub fn has_admission_environment(&self) -> bool {
        self.admission_env
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
    }

    /// 接入并发预算（三类槽位）。未接入时派发不受槽位约束（库使用者不受影响）。
    pub fn attach_concurrency_budget(&self, budget: Arc<ConcurrencyBudget>) {
        *self
            .concurrency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(budget);
    }

    /// 当前并发预算（未接入为 `None`）。
    pub fn concurrency_budget(&self) -> Option<Arc<ConcurrencyBudget>> {
        self.concurrency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// 因槽位耗尽而被拦下的派发次数。
    pub fn slot_denials(&self) -> u64 {
        self.inner.lock().expect("管理器锁中毒").slot_denials
    }

    /// 当前排队深度（供 dispatcher 每轮上报背压水位）。
    ///
    /// 比 [`TaskManager::snapshot`] 便宜得多：不拷队列分类、不读账本。
    pub fn queue_depth(&self) -> usize {
        self.inner.lock().expect("管理器锁中毒").queue.len()
    }

    /// 在册槽位数（在飞作业数）。
    pub fn held_slots(&self) -> usize {
        self.inner.lock().expect("管理器锁中毒").permits.len()
    }

    /// 准入入口：已接入环境则走真实计量，否则回到纯算术七步。
    ///
    /// 环境读数取不到时**不静默降级**：写一条 warn 日志后再走纯算术，
    /// 避免「实测失败 = 无限制」这一 R-15 变体。
    fn admit_under_budget(&self, inner: &Inner, record: &TaskRecord) -> AdmissionDecision {
        let request = &record.definition.resource_request;
        let env = self
            .admission_env
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let Some(env) = env else {
            return inner
                .ledger
                .admit(request, record.definition.priority, &self.budget);
        };
        match EnvironmentProbe::capture(
            env.disk_path.as_deref(),
            request.disk_bytes,
            env.watermark_bytes,
            &env.handles,
        ) {
            Ok(probe) => {
                inner
                    .ledger
                    .admit_real(request, record.definition.priority, &self.budget, &probe)
            }
            Err(err) => {
                tracing::warn!(
                    task_id = %record.definition.task_id,
                    error = %err.summary(),
                    "环境实测不可用，本轮退回纯算术准入"
                );
                inner
                    .ledger
                    .admit(request, record.definition.priority, &self.budget)
            }
        }
    }

    /// 提交任务：校验 → 准入 → 入队 → 落盘。
    pub fn submit(
        &self,
        definition: TaskDefinition,
        context: TaskContext,
    ) -> Result<SubmitReceipt, JpaError> {
        let now = Timestamp::now();
        // 第 1 步：参数验证（§8.4）
        definition.validate()?;
        context.validate()?;
        if context.task_id != definition.task_id {
            return Err(JpaError::invalid_input("上下文任务身份与定义不一致")
                .with_operation("task.submit")
                .with_module("jpa-task")
                .with_task_id(definition.task_id));
        }

        let mut record = TaskRecord::new(definition, context);
        let task_id = record.task_id();
        record
            .transition_to(
                TaskState::Validating,
                "开始校验",
                OperationSource::Api,
                None,
            )
            .map_err(|err| err.with_operation("task.submit"))?;
        self.persist(&record)?;

        let mut guard = self.inner.lock().expect("管理器锁中毒");
        if guard.records.contains_key(&task_id) {
            return Err(JpaError::invalid_input("任务身份已存在，拒绝重复提交")
                .with_operation("task.submit")
                .with_module("jpa-task")
                .with_task_id(task_id));
        }
        // 第 2~6 步：准入判定（环境上限已接入时走真实计量）
        let decision = self.admit_under_budget(&guard, &record);
        // 拒绝原因：`Denied` 携带上限证据，`Reject` 携带纯算术原因，
        // 两者退出码同为 RESOURCE_LIMIT（§8.4）。
        let denial = match &decision.admission {
            Admission::Reject(detail) => {
                Some(JpaError::resource_exhausted(detail).with_exit_code(ExitCode::ResourceLimit))
            }
            Admission::Denied(exhausted) => Some(exhausted.to_error()),
            _ => None,
        };
        if let Some(err) = denial {
            let err = err
                .with_operation("task.submit")
                .with_module("jpa-task")
                .with_task_id(task_id);
            // 第 4 态：Validating → Rejected（§6.1 唯一合法出口）
            record
                .transition_to(
                    TaskState::Rejected,
                    "准入拒绝",
                    OperationSource::Scheduler,
                    Some(&err),
                )
                .map_err(|e| e.with_operation("task.submit"))?;
            drop(guard);
            self.persist(&record)?;
            self.emit_finish(task_id, TaskOutcome::Failed(err.summary().to_string()));
            return Err(err);
        }
        let (target, reason) = match &decision.admission {
            Admission::Accept => (TaskState::Queued, "准入通过"),
            Admission::AcceptWithLimit(_) => (TaskState::Queued, "降级准入"),
            // 上面已把 Reject/Denied 提前返回，剩下的只有放行与排队。
            _ => (TaskState::Queued, "准入排队"),
        };
        record
            .transition_to(target, reason, OperationSource::Scheduler, None)
            .map_err(|err| err.with_operation("task.submit"))?;
        if let Admission::AcceptWithLimit(granted) = &decision.admission {
            record.definition.resource_request =
                request_of(*granted, &record.definition.resource_request);
        }
        guard
            .queue
            .push_checked(task_id, record.definition.priority, &now)
            .map_err(|err| err.with_operation("task.submit"))?;
        guard.tokens.insert(task_id, CancellationToken::new());
        guard.records.insert(task_id, record.clone());
        drop(guard);

        // 队列状态先落盘，再做派发，保证崩溃窗口内可恢复
        // （转换历史由 `persist` 统一同步，不再在此处重复追加）
        self.persist(&record)?;
        let granted_quota = decision
            .admission
            .granted(ResourceQuota::from_request(
                &record.definition.resource_request,
            ))
            .unwrap_or_default();
        Ok(SubmitReceipt {
            task_id,
            state: record.state,
            admission: decision.admission.label(),
            granted: granted_quota,
        })
    }

    /// 派发一个已排队任务：出队 → 取槽位 → 记账 → Queued→Scheduled→Running。
    ///
    /// 返回 `None` 表示队列为空、退避未到，或**并发槽位已耗尽**。
    /// 槽位耗尽时任务原样放回队列（保留入队时刻，不丢资格），由队列超时
    /// 巡检给出最终结论（JPA-07-005 §12.5：先拒绝并给明确限制状态，不排队到卡死）。
    pub fn dispatch_next(&self, now: &Timestamp) -> Option<TaskId> {
        let mut guard = self.inner.lock().expect("管理器锁中毒");
        let inner = &mut *guard;
        // 退避未到的任务先跳过（§13.3 指数退避 + 抖动）
        let mut skipped: Vec<crate::scheduler::QueueEntry> = Vec::new();
        let picked = loop {
            let Some(dispatch) = inner.queue.pop_next(now) else {
                for entry in skipped {
                    inner
                        .queue
                        .push(entry.task_id, entry.priority, &entry.enqueued_at);
                }
                break None;
            };
            let due = inner
                .retry_at
                .get(&dispatch.entry.task_id)
                .map(|until| until.unix_millis().unwrap_or(0) <= now.unix_millis().unwrap_or(0))
                .unwrap_or(true);
            if due {
                break Some(dispatch);
            }
            skipped.push(dispatch.entry);
        };
        let dispatch = picked?;
        let task_id = dispatch.entry.task_id;
        let class = match inner.records.get(&task_id) {
            Some(record) => SchedulerClass::of_execution(record.definition.execution_class),
            None => {
                let entry = dispatch.entry;
                inner
                    .queue
                    .push(entry.task_id, entry.priority, &entry.enqueued_at);
                return None;
            }
        };
        // 并发预算闸门：拿不到槽位就**不出队**。先转 RUNNING 再发现无处可跑
        // 会伪造出执行中状态，所以这一步必须在状态机之前。
        let permit = match self
            .concurrency
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            None => None,
            Some(budget) => match budget.try_acquire(class) {
                Ok(permit) => Some(permit),
                Err(exhausted) => {
                    let entry = dispatch.entry;
                    let detail = exhausted.summary();
                    inner.slot_denials += 1;
                    inner
                        .queue
                        .push(entry.task_id, entry.priority, &entry.enqueued_at);
                    drop(guard);
                    tracing::warn!(
                        task_id = %task_id,
                        slot_class = class.label(),
                        limit = %detail,
                        "并发槽位耗尽，本轮不派发（任务保留在队列中）"
                    );
                    return None;
                }
            },
        };
        let record = inner.records.get_mut(&task_id)?;
        record
            .transition_to(
                TaskState::Scheduled,
                "派发",
                OperationSource::Scheduler,
                None,
            )
            .ok()?;
        let granted = ResourceQuota::from_request(&record.definition.resource_request);
        inner.ledger.grant(task_id, granted);
        if let Some(permit) = permit {
            inner.permits.insert(task_id, permit);
        }
        record
            .transition_to(
                TaskState::Running,
                "开始执行",
                OperationSource::Worker,
                None,
            )
            .ok()?;
        let attempt = record.attempts;
        let snapshot = record.clone();
        drop(guard);

        self.persist(&snapshot).ok()?;
        self.repository
            .record_execution(&TaskExecution {
                id: 0,
                task_id,
                worker_type: worker_kind_label(&snapshot.definition).to_string(),
                attempt,
                started_at: snapshot.started_at.clone().unwrap_or_else(Timestamp::now),
                ended_at: None,
                exit_status: "RUNNING".to_string(),
            })
            .ok()?;
        self.emit_progress(&snapshot);
        Some(task_id)
    }

    /// 报告进度：更新模型并通过 `ProgressSink` 外发。
    pub fn report_progress(&self, task_id: TaskId, progress: TaskProgress) -> Result<(), JpaError> {
        let (snapshot, contract) = {
            let mut guard = self.inner.lock().expect("管理器锁中毒");
            let record = guard
                .records
                .get_mut(&task_id)
                .ok_or_else(|| unknown_task(task_id))?;
            // 终态记录的进度不得再被改写（JPA-07-006 §6.1 终态唯一）：CPU 作业的收尾线程
            // 可能晚于取消到达，若继续合并进度，已落 CANCELLED 的记录会被事后刷出百分比，
            // UI 与 CLI 读到的终态就不是当时那个终态。
            if record.state.is_terminal() {
                return Err(JpaError::invalid_input("任务已处于终态，拒绝改写进度")
                    .with_operation("task.report_progress")
                    .with_module("jpa-task")
                    .with_task_id(task_id)
                    .with_exit_code(ExitCode::UnknownState));
            }
            record.set_progress(progress);
            let contract = jpa_contracts::TaskProgress::new(
                record.progress.completed_units,
                record.progress.total_units,
                record.progress.stage.clone(),
            );
            (record.clone(), contract)
        };
        self.persist(&snapshot)?;
        self.sink.on_progress(task_id, &contract);
        Ok(())
    }

    /// 记录一条任务日志（经 `ProgressSink` 透出，UI 与 CLI 共用）。
    pub fn log(&self, task_id: TaskId, level: jpa_kernel::Severity, message: &str) {
        self.sink.on_message(task_id, level, message);
    }

    /// 正常完成。
    pub fn complete(&self, task_id: TaskId) -> Result<(), JpaError> {
        let (record, released) = {
            let mut guard = self.inner.lock().expect("管理器锁中毒");
            let inner = &mut *guard;
            let record = inner
                .records
                .get_mut(&task_id)
                .ok_or_else(|| unknown_task(task_id))?;
            // 必须先过状态机校验再写进度。早期版本先 set_progress 再 transition_to：
            // 对已进入终态（并发取消后变 CANCELLED）的任务调用 complete() 时，转换被拒
            // 但进度已被改写，凭空多出 total_units=Some(1) 与 stage="COMPLETED"，
            // 既违反 §6.1 终态唯一，也违反 §6.4「总量未知时不得伪造百分比」。
            // 这条副作用正是 task_lifecycle 取消用例偶发失败的根因。
            record
                .transition_to(
                    TaskState::Completed,
                    "执行完成",
                    OperationSource::Worker,
                    None,
                )
                .map_err(|err| err.with_task_id(task_id))?;
            let total = record
                .progress
                .total_units
                .unwrap_or(record.progress.completed_units.max(1));
            record.set_progress(TaskProgress::from_units("COMPLETED", total, Some(total)));
            let released = inner.ledger.release(task_id);
            inner.tokens.remove(&task_id);
            inner.handles.remove(&task_id);
            inner.retry_at.remove(&task_id);
            inner.permits.remove(&task_id);
            (record.clone(), released)
        };
        self.finish(record, TaskOutcome::Succeeded, "COMPLETED")?;
        let _ = released;
        Ok(())
    }

    /// 以「部分成功」终结（JPA-07-006 §6.4、JPA-09-002 WP-P3-002）。
    ///
    /// ## 为什么需要一个与 [`Self::complete`] 并列的入口
    ///
    /// 解析类任务经常是「拿到了能拿的，但留了缺口」：不认识的记录被跳过、
    /// 字节超限被截断、预算命中提前收尾。此时报 `Succeeded` 等于把缺口藏起来—
    /// —下游会把部分数据当成全量，而这正是 JPA-09-002 §16.3 禁止的完成判定。
    ///
    /// 状态机仍走 `RUNNING → COMPLETED`（任务确实结束了，不是失败），但：
    ///
    /// 1. 外发给订阅者的 outcome 是 `PartiallySucceeded(gap)`，UI/CLI 看得见缺口；
    /// 2. 缺口文本同时写进 `progress.current_operation`——它是记录里的持久字段，
    ///    重启后仍能从 `task` 行回答「这次为什么只是部分成功」，而不是只活在一回调里。
    pub fn complete_partial(
        &self,
        task_id: TaskId,
        gap: impl Into<String>,
    ) -> Result<(), JpaError> {
        let gap = gap.into();
        let (record, released) = {
            let mut guard = self.inner.lock().expect("管理器锁中毒");
            let inner = &mut *guard;
            let record = inner
                .records
                .get_mut(&task_id)
                .ok_or_else(|| unknown_task(task_id))?;
            // 与 complete() 同序：先过状态机再写进度，否则对已取消的任务会
            // 凭空刷出终态进度（曾经就是取消用例偶发红的根因）。
            record
                .transition_to(
                    TaskState::Completed,
                    "部分完成",
                    OperationSource::Worker,
                    None,
                )
                .map_err(|err| err.with_task_id(task_id))?;
            let total = record
                .progress
                .total_units
                .unwrap_or(record.progress.completed_units.max(1));
            let mut progress = TaskProgress::from_units("COMPLETED", total, Some(total));
            progress.current_operation = Some(format!("部分完成：{gap}"));
            record.set_progress(progress);
            let released = inner.ledger.release(task_id);
            inner.tokens.remove(&task_id);
            inner.handles.remove(&task_id);
            inner.retry_at.remove(&task_id);
            inner.permits.remove(&task_id);
            (record.clone(), released)
        };
        self.finish(record, TaskOutcome::PartiallySucceeded(gap), "COMPLETED")?;
        let _ = released;
        Ok(())
    }

    /// 执行失败，按 §13.2/§13.3 判定是否进入重试。
    ///
    /// 返回 `true` 表示已重新排队等待重试，`false` 表示已落为终态 `FAILED`。
    pub fn fail(&self, task_id: TaskId, error: &JpaError) -> Result<bool, JpaError> {
        let mut guard = self.inner.lock().expect("管理器锁中毒");
        let inner = &mut *guard;
        let record = inner
            .records
            .get_mut(&task_id)
            .ok_or_else(|| unknown_task(task_id))?;
        let attempt = record.attempts.max(1);
        let policy = record.definition.retry_policy.clone();
        if policy.allows_retry(error, attempt - 1) {
            let delay = policy.backoff_with_jitter(attempt, attempt as u64 ^ task_id_hash(task_id));
            record
                .transition_to(
                    TaskState::Interrupted,
                    format!("第 {attempt} 次尝试失败，进入重试"),
                    OperationSource::Worker,
                    Some(error),
                )
                .map_err(|err| err.with_task_id(task_id))?;
            record
                .transition_to(
                    TaskState::Recoverable,
                    "可重试中断",
                    OperationSource::Recovery,
                    None,
                )
                .map_err(|err| err.with_task_id(task_id))?;
            record
                .transition_to(
                    TaskState::Queued,
                    format!("退避 {} ms 后重新入队", delay.as_millis()),
                    OperationSource::Scheduler,
                    Some(error),
                )
                .map_err(|err| err.with_task_id(task_id))?;
            let until = Timestamp::from_unix_millis(
                Timestamp::now().unix_millis().unwrap_or(0) + delay.as_millis().max(0),
            );
            inner.retry_at.insert(task_id, until.clone());
            // 回到队列等重试：必须先交回槽位，否则一次失败会永久吃掉一个并发名额。
            inner.permits.remove(&task_id);
            inner
                .queue
                .push(task_id, record.definition.priority, &until);
            let snapshot = record.clone();
            drop(guard);
            self.persist(&snapshot)?;
            self.sink
                .on_message(task_id, jpa_kernel::Severity::High, error.summary());
            return Ok(true);
        }
        record
            .transition_to(
                TaskState::Failed,
                "执行失败",
                OperationSource::Worker,
                Some(error),
            )
            .map_err(|err| err.with_task_id(task_id))?;
        inner.ledger.release(task_id);
        inner.tokens.remove(&task_id);
        inner.handles.remove(&task_id);
        inner.permits.remove(&task_id);
        let snapshot = record.clone();
        drop(guard);
        self.persist(&snapshot)?;
        self.repository
            .record_execution(&TaskExecution {
                id: 0,
                task_id,
                worker_type: worker_kind_label(&snapshot.definition).to_string(),
                attempt,
                started_at: snapshot.started_at.clone().unwrap_or_else(Timestamp::now),
                ended_at: snapshot.finished_at.clone(),
                exit_status: "FAILED".to_string(),
            })
            .ok();
        self.emit_finish(task_id, TaskOutcome::Failed(error.summary().to_string()));
        Ok(false)
    }

    /// 取消任务（三层取消：队列 / 执行体 / 句柄）。
    pub fn cancel(&self, task_id: TaskId, reason: &str) -> Result<CancelEffect, JpaError> {
        let (effect, record, token) = {
            let mut guard = self.inner.lock().expect("管理器锁中毒");
            let inner = &mut *guard;
            let record = inner
                .records
                .get_mut(&task_id)
                .ok_or_else(|| unknown_task(task_id))?;
            let state = record.state;
            let effect = if state == TaskState::Running || state == TaskState::Scheduled {
                record
                    .transition_to(TaskState::Cancelling, reason, OperationSource::User, None)
                    .map_err(|err| err.with_task_id(task_id))?;
                CancelEffect::Signalled
            } else if state == TaskState::Queued {
                // R-14：队列中的任务立刻摘除并终结，不占队列容量
                inner.queue.remove(task_id);
                record
                    .transition_to(TaskState::Cancelled, reason, OperationSource::User, None)
                    .map_err(|err| err.with_task_id(task_id))?;
                CancelEffect::Dequeued
            } else if state == TaskState::Paused || state == TaskState::Created {
                inner.queue.remove(task_id);
                record
                    .transition_to(TaskState::Cancelled, reason, OperationSource::User, None)
                    .map_err(|err| err.with_task_id(task_id))?;
                CancelEffect::Immediate
            } else {
                return Err(
                    JpaError::invalid_input(format!("状态 {} 不可取消", state.label()))
                        .with_operation("task.cancel")
                        .with_module("jpa-task")
                        .with_task_id(task_id)
                        .with_diagnostic("state", state.label()),
                );
            };
            inner.ledger.release(task_id);
            let token = inner.tokens.get(&task_id).cloned();
            if effect != CancelEffect::Signalled {
                inner.tokens.remove(&task_id);
                inner.permits.remove(&task_id);
            }
            if let Some(handle) = inner.handles.remove(&task_id) {
                handle.cancel();
            }
            (effect, record.clone(), token)
        };
        self.persist(&record)?;
        // 终结态才落 finish；CANCELLING 由本方法内部统一收敛为 CANCELLED 后再发
        if record.state == TaskState::Cancelled {
            self.finish(record, TaskOutcome::Cancelled, "CANCELLED")?;
        } else {
            if let Some(token) = token {
                token.cancel();
            }
            self.confirm_cancelled(task_id)?;
        }
        Ok(effect)
    }

    /// 取消信号是否已对该任务发出（「已取消或正在取消」）。
    ///
    /// 不能只查 `tokens`：`cancel()` 在发出信号后会立即 `confirm_cancelled` 落终态
    /// 并释放令牌，于是最需要问这个问题的时刻（取消已完成）会返回 false。补上状态
    /// 判定后，本方法对工作侧的含义与它先前交出的 `cancel_flag()` 保持一致——Arc
    /// 一旦翻起就永久为真，不随令牌回收而失效。
    #[must_use]
    pub fn is_cancelled(&self, task_id: TaskId) -> bool {
        let guard = self.inner.lock().expect("管理器锁中毒");
        if guard
            .tokens
            .get(&task_id)
            .is_some_and(CancellationToken::is_cancelled)
        {
            return true;
        }
        matches!(
            guard.records.get(&task_id).map(|record| record.state),
            Some(TaskState::Cancelled) | Some(TaskState::Cancelling)
        )
    }

    /// 取任务的取消标志，供长作业自己轮询（WP-P3-002 的接线点）。
    ///
    /// 解析器要的是 `Arc<AtomicBool>`（`ParseOptions::cancel`），而令牌内部就是
    /// 同一个 `Arc`。把这一层暴露出来，才能做到「调度器一发取消，解析循环在
    /// 下一个检查点就停」；否则应用层得自己再养一份标志，两份标志早晚不同步。
    #[must_use]
    pub fn cancel_flag(&self, task_id: TaskId) -> Option<std::sync::Arc<AtomicBool>> {
        self.inner
            .lock()
            .expect("管理器锁中毒")
            .tokens
            .get(&task_id)
            .map(CancellationToken::flag)
    }

    /// 执行体确认取消后落终态。
    pub fn confirm_cancelled(&self, task_id: TaskId) -> Result<(), JpaError> {
        let record = {
            let mut guard = self.inner.lock().expect("管理器锁中毒");
            let inner = &mut *guard;
            let record = inner
                .records
                .get_mut(&task_id)
                .ok_or_else(|| unknown_task(task_id))?;
            if record.state == TaskState::Cancelled {
                return Ok(());
            }
            record
                .transition_to(
                    TaskState::Cancelled,
                    "执行体已让出",
                    OperationSource::Worker,
                    None,
                )
                .map_err(|err| err.with_task_id(task_id))?;
            // 完成度 100% 与 CANCELLED 互斥：执行体可能在「报完最后一段进度」与
            // 「取消落地」之间只有一线之隔，赢家必须是取消。留着 100% 会让界面显示
            // 「已取消（100%）」，而 `complete()` 已被状态机拒绝，这条记录再也等不到
            // 100% 的合法终态。部分进度（<100%）如实保留，不做改写。
            if record.progress.percentage == Some(100) {
                record.progress.percentage = None;
                record.progress.estimated_remaining = None;
            }
            inner.ledger.release(task_id);
            inner.tokens.remove(&task_id);
            inner.handles.remove(&task_id);
            inner.permits.remove(&task_id);
            record.clone()
        };
        self.persist(&record)?;
        self.emit_finish(task_id, TaskOutcome::Cancelled);
        Ok(())
    }

    /// 暂停 / 恢复（§6.1 Running↔Paused→Queued）。
    pub fn pause(&self, task_id: TaskId, reason: &str) -> Result<(), JpaError> {
        let mut guard = self.inner.lock().expect("管理器锁中毒");
        let inner = &mut *guard;
        let record = inner
            .records
            .get_mut(&task_id)
            .ok_or_else(|| unknown_task(task_id))?;
        record
            .transition_to(TaskState::Paused, reason, OperationSource::User, None)
            .map_err(|err| err.with_task_id(task_id))?;
        if let Some(token) = inner.tokens.get(&task_id) {
            token.cancel();
        }
        inner.tokens.remove(&task_id);
        inner.permits.remove(&task_id);
        inner.ledger.release(task_id);
        let snapshot = record.clone();
        drop(guard);
        self.persist(&snapshot)
    }

    /// 恢复暂停任务：Paused → Queued。
    pub fn resume(&self, task_id: TaskId) -> Result<(), JpaError> {
        let now = Timestamp::now();
        let snapshot = {
            let mut guard = self.inner.lock().expect("管理器锁中毒");
            let inner = &mut *guard;
            let record = inner
                .records
                .get_mut(&task_id)
                .ok_or_else(|| unknown_task(task_id))?;
            record
                .transition_to(TaskState::Queued, "用户恢复", OperationSource::User, None)
                .map_err(|err| err.with_task_id(task_id))?;
            inner.queue.push(task_id, record.definition.priority, &now);
            inner.tokens.insert(task_id, CancellationToken::new());
            record.clone()
        };
        self.persist(&snapshot)
    }

    /// 超时巡检：处理排队超时、执行超时与总体截止（§13.1 三类）。
    ///
    /// 返回本轮命中的 (任务, 超时类型) 列表。
    pub fn sweep_deadlines(&self, now: &Timestamp) -> Vec<(TaskId, DeadlineKind)> {
        let mut hits = Vec::new();
        let ids: Vec<TaskId> = self
            .inner
            .lock()
            .expect("管理器锁中毒")
            .records
            .keys()
            .copied()
            .collect();
        for task_id in ids {
            let kind = {
                let guard = self.inner.lock().expect("管理器锁中毒");
                match guard.records.get(&task_id) {
                    Some(record) if record.is_active() => record.expired_deadline(now),
                    _ => None,
                }
            };
            let Some(kind) = kind else { continue };
            let error = JpaError::timeout(format!("{} 命中", kind.label()))
                .with_operation("task.deadline")
                .with_module("jpa-task")
                .with_task_id(task_id)
                .with_exit_code(ExitCode::Timeout)
                .with_diagnostic("deadline", kind.label());
            // 排队超时直接取消；执行/总体超时走失败路径（可能被重试吸收）
            if kind == DeadlineKind::Queue {
                let _ = self.cancel(task_id, "排队超时");
            } else {
                let _ = self.fail(task_id, &error);
            }
            hits.push((task_id, kind));
        }
        hits
    }

    /// 把到期的重试任务提前排队（退避窗口结束后由 `dispatch_next` 消费）。
    pub fn due_retries(&self, now: &Timestamp) -> Vec<TaskId> {
        let mut guard = self.inner.lock().expect("管理器锁中毒");
        let mut out = Vec::new();
        let due: Vec<TaskId> = guard
            .retry_at
            .iter()
            .filter(|(_, until)| until.unix_millis().unwrap_or(0) <= now.unix_millis().unwrap_or(0))
            .map(|(task_id, _)| *task_id)
            .collect();
        for task_id in due {
            guard.retry_at.remove(&task_id);
            out.push(task_id);
        }
        out
    }

    /// 提交一个 CPU 演示作业：真实走「专用池 + 取消 + 进度 + 落库」全链路。
    ///
    /// 作业在专用 CPU 池执行，本函数立即返回；后台线程负责收尾。
    /// CLI 与测试可用 [`TaskManager::wait_until_settled`] 等待终态。
    pub fn run_cpu_demo(&self, task_id: TaskId, iterations: u64) -> Result<(), JpaError> {
        let (token, record) = {
            let guard = self.inner.lock().expect("管理器锁中毒");
            let token = guard
                .tokens
                .get(&task_id)
                .cloned()
                .ok_or_else(|| unknown_task(task_id))?;
            let record = guard
                .records
                .get(&task_id)
                .cloned()
                .ok_or_else(|| unknown_task(task_id))?;
            (token, record)
        };
        if record.state != TaskState::Running {
            return Err(
                JpaError::internal_failure("演示作业必须在 RUNNING 状态启动")
                    .with_operation("task.run_cpu_demo")
                    .with_module("jpa-task")
                    .with_task_id(task_id)
                    .with_exit_code(ExitCode::UnknownState),
            );
        }
        let total = iterations.max(1);
        let chunk = (total / 10).max(1);
        let handle = self
            .host
            .cpu
            .submit(move |cancel| {
                let mut done = 0u64;
                let mut acc = 0u64;
                while done < total {
                    if cancel.load(std::sync::atomic::Ordering::Acquire) {
                        return acc;
                    }
                    let step = chunk.min(total - done);
                    acc = crate::worker::heavy_work(step, &cancel).wrapping_add(acc);
                    done += step;
                }
                acc
            })
            .ok_or_else(|| {
                JpaError::resource_exhausted("CPU 池队列已满，拒绝新作业")
                    .with_operation("task.run_cpu_demo")
                    .with_module("jpa-task")
                    .with_task_id(task_id)
                    .with_exit_code(ExitCode::ResourceLimit)
            })?;
        self.inner
            .lock()
            .expect("管理器锁中毒")
            .handles
            .insert(task_id, handle.clone());
        let manager = self.clone();
        std::thread::spawn(move || {
            let outcome = handle.wait(std::time::Duration::from_secs(120));
            match outcome {
                Some(_) if token.is_cancelled() => {
                    let _ = manager.confirm_cancelled(task_id);
                }
                Some(_) => {
                    let _ = manager.report_progress(
                        task_id,
                        TaskProgress::from_units("DEMO", total, Some(total)),
                    );
                    let _ = manager.complete(task_id);
                }
                None => {
                    let err = JpaError::timeout("演示作业等待超时")
                        .with_operation("task.run_cpu_demo")
                        .with_module("jpa-task")
                        .with_task_id(task_id);
                    let _ = manager.fail(task_id, &err);
                }
            }
        });
        Ok(())
    }

    /// 等待任务落终态，最多 `timeout`；返回是否已终结。
    pub fn wait_until_settled(&self, task_id: TaskId, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            if let Ok(record) = self.status(task_id) {
                if record.state.is_terminal() {
                    return true;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        false
    }

    /// 任务状态：内存工作集优先，未命中时回读仓储。
    ///
    /// 进程重启后内存工作集为空，`jpa task status <id>` 仍必须能查到历史任务，
    /// 否则持久化就只对恢复流程有意义了（JPA-07-006 §18.2）。
    pub fn status(&self, task_id: TaskId) -> Result<TaskRecord, JpaError> {
        if let Some(record) = self
            .inner
            .lock()
            .expect("管理器锁中毒")
            .records
            .get(&task_id)
        {
            return Ok(record.clone());
        }
        self.repository
            .load(task_id)?
            .ok_or_else(|| unknown_task(task_id))
    }

    /// 任务快照：以仓储为准，内存工作集覆盖同 ID 的记录。
    ///
    /// 两者必须合并：内存是实时态（可能领先未落库的毫秒级窗口），
    /// 仓储是历史全集（重启后唯一可见的来源）。
    pub fn list(&self, filter: &TaskFilter) -> Result<Vec<TaskRecord>, JpaError> {
        // 上限留到合并后再裁，否则仓储那一例会先把内存里没有的历史切掉。
        let mut probe = filter.clone();
        probe.limit = None;
        let mut merged: HashMap<TaskId, TaskRecord> = HashMap::new();
        for record in self.repository.list(&probe)? {
            merged.insert(record.task_id(), record);
        }
        {
            let guard = self.inner.lock().expect("管理器锁中毒");
            for record in guard.records.values() {
                merged.insert(record.task_id(), record.clone());
            }
        }
        let mut out: Vec<TaskRecord> = merged
            .into_values()
            .filter(|record| filter.matches(record))
            .collect();
        out.sort_by_key(|record| record.context.submitted_at.unix_millis().unwrap_or(0));
        if let Some(limit) = filter.limit {
            out.truncate(limit);
        }
        Ok(out)
    }

    /// 队列与资源快照，供 `doctor` 与 Desktop 概览页使用。
    pub fn snapshot(&self) -> ManagerSnapshot {
        let guard = self.inner.lock().expect("管理器锁中毒");
        ManagerSnapshot {
            queued: guard.queue.len(),
            queue_depths: guard
                .queue
                .depth_by_queue()
                .iter()
                .map(|(name, depth)| (*name, *depth))
                .collect(),
            scheduler: guard.queue.stats(),
            allocated: guard.ledger.allocated(),
            held_bytes: guard.ledger.held_bytes_total(),
            tracked: guard.handles.len(),
            records: guard.records.len(),
            held_slots: guard.permits.len(),
            slot_denials: guard.slot_denials,
        }
    }

    /// 启动恢复（§18.3 七步）。
    pub fn recover(&self) -> Result<RecoveryReport, JpaError> {
        let mut report = RecoveryReport::default();
        report.steps.push(RecoveryStep::LoadUnfinished);
        // 第 1 步：读未终结任务。冷启动时内存表为空，一切以仓储为准。
        let unfinished = self.repository.unfinished()?;
        report.scanned = unfinished.len();
        let now = Timestamp::now();
        for mut record in unfinished {
            let task_id = record.task_id();
            report.steps.push(RecoveryStep::ClassifyInterrupt);
            // 第 3/4 步：检查点与依赖探测
            let checkpoint = self.repository.latest_checkpoint(task_id)?;
            let probe = CheckpointProbe {
                exists: checkpoint.is_some(),
                matches_attempt: checkpoint
                    .as_ref()
                    .map(|c| !c.checkpoint_data.is_empty())
                    .unwrap_or(false),
                inputs_available: record.definition.recovery_policy != RecoveryPolicy::None,
            };
            report.steps.push(RecoveryStep::ValidateCheckpoint);
            report.steps.push(RecoveryStep::ValidateDependencies);
            report.steps.push(RecoveryStep::ChoosePolicy);
            match recover_one(&mut record, probe, &now) {
                Ok(decision) => {
                    use crate::core::recovery::RecoveryDecision as D;
                    match decision {
                        D::ResumedFromCheckpoint => report.resumed.push(task_id),
                        D::Restarted => report.restarted.push(task_id),
                        D::Abandoned => report.abandoned.push(task_id),
                        D::Blocked => report.blocked.push(task_id),
                    }
                    self.persist(&record)?;
                    let mut guard = self.inner.lock().expect("管理器锁中毒");
                    if record.state == TaskState::Queued {
                        guard.queue.push(task_id, record.definition.priority, &now);
                        guard.tokens.insert(task_id, CancellationToken::new());
                        report.steps.push(RecoveryStep::Requeue);
                    }
                    guard.records.insert(task_id, record.clone());
                }
                Err(err) => {
                    report.blocked.push(task_id);
                    self.sink.on_message(
                        task_id,
                        jpa_kernel::Severity::High,
                        &format!("恢复失败: {}", err.summary()),
                    );
                }
            }
        }
        report.steps.push(RecoveryStep::EmitReport);
        Ok(report)
    }

    /// 内部：把记录写仓储，转换历史由仓储层对账补写。
    ///
    /// 这里曾经按「库内行数」做位置切片去重（`record.transitions[already..]`）。
    /// 一旦 payload 被更早的快照覆盖过 —— 表行数与记录历史不再对齐 —— 就会整条
    /// 跳过中间的 `INTERRUPTED`，恢复链路的痕迹静默消失，§6.3「每条受控转换都可
    /// 回查」被破坏。对账改到仓储层：同一临界区内读已有行、按内容身份补尾部。
    fn persist(&self, record: &TaskRecord) -> Result<(), JpaError> {
        let task_id = record.task_id();
        self.repository
            .save(record)
            .map_err(|err| err.with_task_id(task_id))
    }

    /// 内部：终态落库 + 外发。
    fn finish(
        &self,
        record: TaskRecord,
        outcome: TaskOutcome,
        exit_status: &str,
    ) -> Result<(), JpaError> {
        self.persist(&record)?;
        self.repository
            .record_execution(&TaskExecution {
                id: 0,
                task_id: record.task_id(),
                worker_type: worker_kind_label(&record.definition).to_string(),
                attempt: record.attempts.max(1),
                started_at: record.started_at.clone().unwrap_or_else(Timestamp::now),
                ended_at: record.finished_at.clone(),
                exit_status: exit_status.to_string(),
            })
            .ok();
        self.emit_finish(record.task_id(), outcome);
        Ok(())
    }

    /// 内部：外发进度。
    fn emit_progress(&self, record: &TaskRecord) {
        let progress = jpa_contracts::TaskProgress::new(
            record.progress.completed_units,
            record.progress.total_units,
            record.progress.stage.clone(),
        );
        self.sink.on_progress(record.task_id(), &progress);
    }

    /// 内部：外发终态。同一任务只允许发出一次，重复调用被丢弃。
    fn emit_finish(&self, task_id: TaskId, outcome: TaskOutcome) {
        let first = self
            .inner
            .lock()
            .expect("管理器锁中毒")
            .finished
            .insert(task_id);
        if !first {
            return;
        }
        self.sink.on_finish(task_id, outcome);
    }
}

/// 管理器外部快照。
#[derive(Debug, Clone, PartialEq)]
pub struct ManagerSnapshot {
    /// 排队总数
    pub queued: usize,
    /// 六个分类队列深度
    pub queue_depths: Vec<(&'static str, usize)>,
    /// 调度器计数
    pub scheduler: SchedulerStats,
    /// 已分配配额
    pub allocated: ResourceQuota,
    /// held 字节合计
    pub held_bytes: u64,
    /// 在册作业句柄数
    pub tracked: usize,
    /// 内存中任务数
    pub records: usize,
    /// 当前占用的并发槽位数（在飞作业）
    pub held_slots: usize,
    /// 因槽位耗尽而被拦下的派发次数
    pub slot_denials: u64,
}

/// 把授予配额写回资源申请（保持 `max_parallelism >= cpu_units`）。
fn request_of(
    granted: ResourceQuota,
    original: &crate::core::definition::ResourceRequest,
) -> crate::core::definition::ResourceRequest {
    crate::core::definition::ResourceRequest {
        cpu_units: granted.cpu_units,
        memory_bytes: granted.memory_bytes,
        io_weight: granted.io_weight,
        disk_bytes: granted.disk_bytes,
        max_parallelism: granted
            .cpu_units
            .max(1)
            .min(original.max_parallelism.max(1)),
    }
}

/// 执行类别对应的池标签。
fn worker_kind_label(definition: &TaskDefinition) -> String {
    crate::worker::route(definition.execution_class)
        .label()
        .to_string()
}

/// 以任务身份派生退避抖动种子，保证同任务序列可复现。
fn task_id_hash(task_id: TaskId) -> u64 {
    let text = task_id.to_string();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x1000_0000_01b3);
    }
    hash
}

/// 未知任务的统一错误。
fn unknown_task(task_id: TaskId) -> JpaError {
    JpaError::invalid_input("未知任务标识")
        .with_operation("task.manager")
        .with_module("jpa-task")
        .with_task_id(task_id)
        .with_exit_code(ExitCode::TargetNotFound)
}

#[allow(dead_code)]
/// 演示任务类型到迭代次数的换算，供 CLI `--type demo` 使用。
pub fn demo_iterations(millis: u64) -> u64 {
    // 经验值：约 1e5 次/毫秒，够用于演示且可控
    millis.saturating_mul(100_000)
}

#[allow(dead_code)]
/// 该任务类型是否允许走演示作业。
pub fn is_demo_type(task_type: TaskType) -> bool {
    matches!(task_type, TaskType::Test | TaskType::Analysis)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::definition::TaskType;
    use crate::persistence::InMemoryTaskRepository;
    use crate::worker::WorkerHost;
    use jpa_kernel::WorkspaceId;

    /// 测试预算：`memory_mib` 以 MiB 计，磁盘统一给 1 GiB，
    /// 使 §8.2 的最小申请（64 MiB / 128 MiB）在正常预算下必然可容纳。
    /// 仅占用 CPU 维度的保留额，避免保留额吃满内存/磁盘导致降级准入。
    fn reserved_cpu(cpu: u32) -> ResourceQuota {
        ResourceQuota {
            cpu_units: cpu,
            ..ResourceQuota::zero()
        }
    }

    fn quota(cpu: u32, memory_mib: u64) -> ResourceQuota {
        ResourceQuota {
            cpu_units: cpu,
            memory_bytes: memory_mib * 1024 * 1024,
            io_weight: 4,
            disk_bytes: 1024 * 1024 * 1024,
        }
    }

    fn manager() -> (
        TaskManager,
        Arc<InMemoryTaskRepository>,
        Arc<crate::worker::WorkerHost>,
    ) {
        let repo = Arc::new(InMemoryTaskRepository::new());
        let host = Arc::new(WorkerHost::new(1, 4, 2));
        let manager = TaskManager::new(
            repo.clone(),
            Arc::new(jpa_contracts::NullProgressSink),
            host.clone(),
            ResourceBudget::new(quota(4, 4096), reserved_cpu(1)),
            FairnessPolicy::default(),
        );
        (manager, repo, host)
    }

    fn offline_definition() -> TaskDefinition {
        TaskDefinition::new(TaskType::Parsing, "解析 JFR")
    }

    #[test]
    fn submit_queues_and_persists() {
        let (manager, repo, _host) = manager();
        let definition = offline_definition();
        let task_id = definition.task_id;
        let context = TaskContext::new(task_id, WorkspaceId::new());
        let receipt = manager.submit(definition, context).unwrap();
        assert_eq!(receipt.task_id, task_id);
        assert_eq!(receipt.state, TaskState::Queued);
        assert_eq!(receipt.admission, "ACCEPT");
        assert_eq!(repo.count().unwrap(), 1);
        let status = manager.status(task_id).unwrap();
        assert_eq!(
            status.transitions.len(),
            2,
            "CREATED→VALIDATING→QUEUED 必须留痕"
        );
        assert_eq!(manager.snapshot().queued, 1);
    }

    #[test]
    fn invalid_definition_is_rejected_before_any_mutation() {
        let (manager, repo, _host) = manager();
        let mut definition = offline_definition();
        definition.name = "  ".to_string();
        let context = TaskContext::new(definition.task_id, WorkspaceId::new());
        let err = manager.submit(definition, context).unwrap_err();
        assert_eq!(err.kind(), jpa_kernel::ErrorKind::InvalidInput);
        assert_eq!(repo.count().unwrap(), 0, "校验失败不得留脏数据");
    }

    #[test]
    fn duplicate_submit_is_rejected() {
        let (manager, _repo, _host) = manager();
        let definition = offline_definition();
        let context = TaskContext::new(definition.task_id, WorkspaceId::new());
        manager.submit(definition.clone(), context.clone()).unwrap();
        let err = manager.submit(definition, context).unwrap_err();
        assert_eq!(err.kind(), jpa_kernel::ErrorKind::InvalidInput);
    }

    #[test]
    fn dispatch_moves_through_states() {
        let (manager, _repo, _host) = manager();
        let definition = offline_definition();
        let task_id = definition.task_id;
        manager
            .submit(definition, TaskContext::new(task_id, WorkspaceId::new()))
            .unwrap();
        let now = Timestamp::now();
        let dispatched = manager.dispatch_next(&now).expect("必须派发");
        assert_eq!(dispatched, task_id);
        let status = manager.status(task_id).unwrap();
        assert_eq!(status.state, TaskState::Running);
        assert_eq!(status.attempts, 1);
        assert!(manager.snapshot().allocated.cpu_units >= 1);
        // 队列已空
        assert!(manager.dispatch_next(&now).is_none());
    }

    #[test]
    fn progress_keeps_percentage_absent_without_total() {
        let (manager, _repo, _host) = manager();
        let definition = offline_definition();
        let task_id = definition.task_id;
        manager
            .submit(definition, TaskContext::new(task_id, WorkspaceId::new()))
            .unwrap();
        manager.dispatch_next(&Timestamp::now()).unwrap();
        manager
            .report_progress(task_id, TaskProgress::indeterminate("PARSING", 7))
            .unwrap();
        let status = manager.status(task_id).unwrap();
        assert_eq!(status.progress.completed_units, 7);
        assert_eq!(status.progress.percentage, None, "总量未知时不得给出百分比");
        manager
            .report_progress(task_id, TaskProgress::from_units("PARSING", 5, Some(10)))
            .unwrap();
        let status = manager.status(task_id).unwrap();
        assert_eq!(status.progress.completed_units, 7, "进度不得回退");
        assert_eq!(status.progress.total_units, Some(10));
    }

    #[test]
    fn terminal_record_rejects_late_progress_and_completion() {
        // 回归用例：取消与执行体收尾的竞态。早期 `complete()` 先写进度再校验状态边，
        // 取消后的任务被收尾线程补一句 complete() 就会在 CANCELLED 记录上长出
        // total_units=Some(1)（§6.4 不得伪造百分比）；`report_progress` 同样会事后重写终态。
        let (manager, _repo, _host) = manager();
        let definition = offline_definition();
        let task_id = definition.task_id;
        manager
            .submit(definition, TaskContext::new(task_id, WorkspaceId::new()))
            .unwrap();
        manager.dispatch_next(&Timestamp::now()).unwrap();
        manager.cancel(task_id, "竞态取消").unwrap();
        let cancelled = manager.status(task_id).unwrap();
        assert_eq!(cancelled.state, TaskState::Cancelled);
        assert_eq!(cancelled.progress.total_units, None);

        // 两条事后写入口必须同时拒绝，且留下逐字未动的终态
        assert!(
            manager
                .report_progress(task_id, TaskProgress::from_units("DEMO", 1, Some(1)))
                .is_err(),
            "终态任务的进度报告必须被拒绝"
        );
        assert!(
            manager.complete(task_id).is_err(),
            "终态任务不得再被转为完成"
        );
        let after = manager.status(task_id).unwrap();
        assert_eq!(after.state, TaskState::Cancelled, "终态不得被改写");
        assert_eq!(
            after.progress.total_units, None,
            "终态进度不得被事后补写（§6.1 终态唯一）"
        );
        assert_eq!(after.progress.percentage, None, "总量未知时不得出现百分比");
        assert_eq!(
            after.transitions.len(),
            cancelled.transitions.len(),
            "被拒的转换不得往转换日志里追加记录"
        );
    }

    /// 上一个用例的反向竞态：**进度先跑到 100%，取消后落地**。
    ///
    /// 这是 `crates/app-cli/tests/parity.rs` 的取消场景在全量并行下偶发变红的根因：
    /// 演示作业在「报完最后一段进度」与「取消落地」之间只有一线之隔，赢家必须是
    /// 取消，但取消发生时 `complete()` 还没被调用，于是留下一条「已取消却是 100%」
    /// 的记录——而该记录此后再也等不到 100% 的合法终态（§6.4 不得伪造完成度）。
    /// 这里不靠线程调度，直接用两次同步调用把那个交错顺序钉死。
    #[test]
    fn a_cancel_after_the_final_progress_report_does_not_keep_100_percent() {
        let (manager, repo, _host) = manager();
        let definition = offline_definition();
        let task_id = definition.task_id;
        manager
            .submit(definition, TaskContext::new(task_id, WorkspaceId::new()))
            .unwrap();
        manager.dispatch_next(&Timestamp::now()).unwrap();

        // 执行体先把进度报满（这一步在真实链路里紧挨着 complete()）
        manager
            .report_progress(task_id, TaskProgress::from_units("DEMO", 8, Some(8)))
            .unwrap();
        assert_eq!(
            manager.status(task_id).unwrap().progress.percentage,
            Some(100),
            "运行中的任务报满进度就该是 100%，否则下面那条断言是空的"
        );

        // 取消才落地
        manager.cancel(task_id, "收尾与取消竞态").unwrap();
        let status = manager.status(task_id).unwrap();
        assert_eq!(status.state, TaskState::Cancelled);
        assert_eq!(
            status.progress.percentage, None,
            "CANCELLED 与 100% 互斥：已取消的任务不得显示跑满"
        );
        assert_eq!(
            status.progress.estimated_remaining, None,
            "剥离终态百分比时派生的剩余时间必须一起走"
        );
        assert_eq!(
            status.progress.completed_units, 8,
            "已完成的单元数是事实，不得改写"
        );
        assert_eq!(
            repo.load(task_id).unwrap().unwrap().progress.percentage,
            None,
            "落盘快照必须与内存终态一致"
        );
    }

    /// 部分进度（<100%）是如实事实，取消时必须保留，不得被上面那条规则误伤。
    #[test]
    fn a_cancel_keeps_partial_progress_as_reported() {
        let (manager, _repo, _host) = manager();
        let definition = offline_definition();
        let task_id = definition.task_id;
        manager
            .submit(definition, TaskContext::new(task_id, WorkspaceId::new()))
            .unwrap();
        manager.dispatch_next(&Timestamp::now()).unwrap();
        manager
            .report_progress(task_id, TaskProgress::from_units("DEMO", 2, Some(8)))
            .unwrap();
        manager.cancel(task_id, "中途取消").unwrap();
        let status = manager.status(task_id).unwrap();
        assert_eq!(status.state, TaskState::Cancelled);
        assert_eq!(
            status.progress.percentage,
            Some(25),
            "取消时已完成 25% 就该报 25%，抹掉等于谎报作业白跑了"
        );
    }

    #[test]
    fn cancel_in_queue_is_immediate() {
        let (manager, repo, _host) = manager();
        let definition = offline_definition();
        let task_id = definition.task_id;
        manager
            .submit(definition, TaskContext::new(task_id, WorkspaceId::new()))
            .unwrap();
        let effect = manager.cancel(task_id, "用户取消").unwrap();
        assert_eq!(effect, CancelEffect::Dequeued);
        assert_eq!(manager.status(task_id).unwrap().state, TaskState::Cancelled);
        assert_eq!(manager.snapshot().queued, 0, "取消必须立即释放队列");
        assert_eq!(
            repo.load(task_id).unwrap().unwrap().state,
            TaskState::Cancelled
        );
        let err = manager.cancel(task_id, "再次取消").unwrap_err();
        assert_eq!(
            err.kind(),
            jpa_kernel::ErrorKind::InvalidInput,
            "终态不可再取消"
        );
    }

    #[test]
    fn cancel_running_signals_worker() {
        let (manager, _repo, _host) = manager();
        let definition = offline_definition();
        let task_id = definition.task_id;
        manager
            .submit(definition, TaskContext::new(task_id, WorkspaceId::new()))
            .unwrap();
        manager.dispatch_next(&Timestamp::now()).unwrap();
        let effect = manager.cancel(task_id, "用户取消").unwrap();
        assert_eq!(effect, CancelEffect::Signalled);
        // 信号已发出，管理器随即确认让出
        assert_eq!(manager.status(task_id).unwrap().state, TaskState::Cancelled);
    }

    #[test]
    fn illegal_transitions_are_blocked() {
        let (manager, _repo, _host) = manager();
        let definition = offline_definition();
        let task_id = definition.task_id;
        manager
            .submit(definition, TaskContext::new(task_id, WorkspaceId::new()))
            .unwrap();
        // Queued → Completed 不在 §6.1 转换表内
        let mut record = manager.status(task_id).unwrap();
        let err = record
            .transition_to(TaskState::Completed, "跳过执行", OperationSource::Api, None)
            .unwrap_err();
        assert_eq!(err.kind(), jpa_kernel::ErrorKind::InternalFailure);
        assert_eq!(err.exit_code(), ExitCode::GeneralFailure);
        assert_eq!(record.state, TaskState::Queued, "非法转换不得改写状态");
    }

    #[test]
    fn deterministic_errors_are_not_retried() {
        let (manager, _repo, _host) = manager();
        let definition = offline_definition();
        let task_id = definition.task_id;
        manager
            .submit(definition, TaskContext::new(task_id, WorkspaceId::new()))
            .unwrap();
        manager.dispatch_next(&Timestamp::now()).unwrap();
        // §13.2：格式错误禁止自动重试
        let err = JpaError::unsupported_format("未知 JFR 版本");
        let retried = manager.fail(task_id, &err).unwrap();
        assert!(!retried);
        assert_eq!(manager.status(task_id).unwrap().state, TaskState::Failed);

        // 传输类错误可重试 → 回到 QUEUED 并带退避
        let second = offline_definition();
        let second_id = second.task_id;
        manager
            .submit(second, TaskContext::new(second_id, WorkspaceId::new()))
            .unwrap();
        manager.dispatch_next(&Timestamp::now()).unwrap();
        let retryable = JpaError::timeout("读取超时");
        assert!(manager.fail(second_id, &retryable).unwrap());
        let status = manager.status(second_id).unwrap();
        assert_eq!(status.state, TaskState::Queued);
        assert_eq!(status.attempts, 1, "重试排队不应提前累加尝试次数");
    }

    #[test]
    fn deadline_sweep_marks_queue_timeout() {
        let repo = Arc::new(InMemoryTaskRepository::new());
        let host = Arc::new(WorkerHost::new(1, 4, 2));
        let manager = TaskManager::new(
            repo.clone(),
            Arc::new(jpa_contracts::NullProgressSink),
            host,
            ResourceBudget::new(quota(4, 4096), reserved_cpu(1)),
            FairnessPolicy::default(),
        );
        let mut definition = offline_definition();
        definition.queue_timeout = jpa_kernel::Duration::from_millis(0).ok();
        let task_id = definition.task_id;
        manager
            .submit(definition, TaskContext::new(task_id, WorkspaceId::new()))
            .unwrap();
        let later = Timestamp::from_unix_millis(Timestamp::now().unix_millis().unwrap() + 1_000);
        let hits = manager.sweep_deadlines(&later);
        assert!(
            hits.iter().any(|(id, kind)| *id == task_id
                && matches!(kind, DeadlineKind::Queue | DeadlineKind::Execution)),
            "{hits:?}"
        );
    }

    #[test]
    fn recovery_classifies_and_requeues() {
        let repo = Arc::new(InMemoryTaskRepository::new());
        // 预置一条 RUNNING 的脏数据，模拟进程被杀
        let definition = TaskDefinition::new(TaskType::Indexing, "重建索引");
        let task_id = definition.task_id;
        let context = TaskContext::new(task_id, WorkspaceId::new());
        let mut record = TaskRecord::new(definition, context);
        record
            .transition_to(TaskState::Validating, "校验", OperationSource::System, None)
            .unwrap();
        record
            .transition_to(TaskState::Queued, "入队", OperationSource::Scheduler, None)
            .unwrap();
        record
            .transition_to(
                TaskState::Scheduled,
                "派发",
                OperationSource::Scheduler,
                None,
            )
            .unwrap();
        record
            .transition_to(TaskState::Running, "执行", OperationSource::Worker, None)
            .unwrap();
        repo.save(&record).unwrap();
        repo.save_checkpoint(&crate::persistence::TaskCheckpoint {
            id: 0,
            task_id,
            stage: "INDEXING".to_string(),
            partition_id: None,
            checkpoint_data: r#"{"offset":128}"#.to_string(),
            created_at: Timestamp::now(),
        })
        .unwrap();

        let host = Arc::new(WorkerHost::new(1, 4, 2));
        let manager = TaskManager::new(
            repo.clone(),
            Arc::new(jpa_contracts::NullProgressSink),
            host,
            ResourceBudget::new(quota(4, 4096), reserved_cpu(1)),
            FairnessPolicy::default(),
        );
        let report = manager.recover().unwrap();
        assert_eq!(report.scanned, 1);
        assert_eq!(
            report.resumed.len(),
            1,
            "INDEXING 支持检查点续跑: {report:?}"
        );
        assert!(report.is_clean());
        assert_eq!(manager.status(task_id).unwrap().state, TaskState::Queued);
        assert_eq!(
            manager.status(task_id).unwrap().attempts,
            0,
            "恢复后尝试次数归零"
        );
        assert_eq!(manager.snapshot().queued, 1);
        assert!(report.summary().contains("恢复"));
    }

    #[test]
    fn recovery_abandons_unsupported_policy() {
        let repo = Arc::new(InMemoryTaskRepository::new());
        let definition = TaskDefinition::new(TaskType::Attach, "attach 目标");
        let task_id = definition.task_id;
        let mut record = TaskRecord::new(definition, TaskContext::new(task_id, WorkspaceId::new()));
        record
            .transition_to(TaskState::Validating, "校验", OperationSource::System, None)
            .unwrap();
        record
            .transition_to(TaskState::Queued, "入队", OperationSource::Scheduler, None)
            .unwrap();
        record
            .transition_to(
                TaskState::Scheduled,
                "派发",
                OperationSource::Scheduler,
                None,
            )
            .unwrap();
        record
            .transition_to(TaskState::Running, "执行", OperationSource::Worker, None)
            .unwrap();
        repo.save(&record).unwrap();

        let host = Arc::new(WorkerHost::new(1, 4, 2));
        let manager = TaskManager::new(
            repo,
            Arc::new(jpa_contracts::NullProgressSink),
            host,
            ResourceBudget::new(quota(4, 4096), reserved_cpu(1)),
            FairnessPolicy::default(),
        );
        let report = manager.recover().unwrap();
        assert_eq!(report.abandoned.len(), 1, "ATTACH 不支持恢复");
        assert_eq!(manager.status(task_id).unwrap().state, TaskState::Failed);
    }

    #[test]
    fn admission_reject_lands_in_rejected_state() {
        let repo = Arc::new(InMemoryTaskRepository::new());
        let host = Arc::new(WorkerHost::new(1, 4, 2));
        let manager = TaskManager::new(
            repo.clone(),
            Arc::new(jpa_contracts::NullProgressSink),
            host,
            ResourceBudget::new(quota(1, 10), quota(0, 0)),
            FairnessPolicy::default(),
        );
        let mut definition = offline_definition();
        definition.resource_request.cpu_units = 8;
        definition.resource_request.max_parallelism = 8;
        let task_id = definition.task_id;
        let err = manager
            .submit(definition, TaskContext::new(task_id, WorkspaceId::new()))
            .unwrap_err();
        assert_eq!(err.exit_code(), ExitCode::ResourceLimit);
        assert_eq!(
            repo.load(task_id).unwrap().unwrap().state,
            TaskState::Rejected
        );
    }

    // --- 并发预算闸门（WP-P1-007）-------------------------------------------------

    /// 指定槽位上限的预算（三类都给同样大小，由测试自己用满其中一类）。
    fn slots(max: u64) -> Arc<ConcurrencyBudget> {
        let limits = crate::concurrency::ConcurrencyLimits {
            classes: [
                crate::concurrency::ClassLimit {
                    class: SchedulerClass::Async,
                    max,
                },
                crate::concurrency::ClassLimit {
                    class: SchedulerClass::Blocking,
                    max,
                },
                crate::concurrency::ClassLimit {
                    class: SchedulerClass::Cpu,
                    max,
                },
            ],
            queue_high: 8,
            queue_low: 2,
            queue_max: 16,
        };
        limits.validate().expect("测试配置必须自洽");
        Arc::new(ConcurrencyBudget::new(limits))
    }

    fn submitted(manager: &TaskManager) -> TaskId {
        let definition = offline_definition();
        let task_id = definition.task_id;
        manager
            .submit(definition, TaskContext::new(task_id, WorkspaceId::new()))
            .unwrap();
        task_id
    }

    #[test]
    fn dispatch_is_gated_by_the_concurrency_budget() {
        let (manager, _repo, _host) = manager();
        let class = SchedulerClass::of_execution(offline_definition().execution_class);
        let budget = slots(1);
        manager.attach_concurrency_budget(budget.clone());
        let first = submitted(&manager);
        let second = submitted(&manager);
        let now = Timestamp::now();

        assert_eq!(manager.dispatch_next(&now), Some(first));
        assert_eq!(budget.in_use(class), 1);
        assert_eq!(manager.held_slots(), 1);

        // 第 2 个任务：槽位已满 → 不派发，且必须仍完整留在队列里。
        assert_eq!(manager.dispatch_next(&now), None);
        assert_eq!(manager.slot_denials(), 1);
        assert_eq!(manager.queue_depth(), 1);
        assert_eq!(
            manager.status(second).unwrap().state,
            TaskState::Queued,
            "被拦下时不得伪造成 SCHEDULED/RUNNING"
        );
        assert_eq!(manager.snapshot().held_slots, 1);

        // 终态必须自动归还槽位（靠 ConcurrencyPermit 的 Drop，不靠调用方自觉）。
        manager.complete(first).unwrap();
        assert_eq!(budget.in_use(class), 0, "complete 未释放槽位");
        assert_eq!(manager.held_slots(), 0);
        assert_eq!(manager.dispatch_next(&now), Some(second));
        assert_eq!(budget.in_use(class), 1);
    }

    #[test]
    fn without_a_budget_dispatch_stays_unbounded() {
        // 未接入预算的库使用者不得行为改变（也不能被默默卡住）。
        let (manager, _repo, _host) = manager();
        assert!(manager.concurrency_budget().is_none());
        let first = submitted(&manager);
        let second = submitted(&manager);
        let now = Timestamp::now();
        assert_eq!(manager.dispatch_next(&now), Some(first));
        assert_eq!(manager.dispatch_next(&now), Some(second));
        assert_eq!(manager.slot_denials(), 0);
        assert_eq!(manager.held_slots(), 0, "未接入预算时不应记账");
    }

    #[test]
    fn cancelling_a_dispatched_task_returns_the_slot() {
        let (manager, _repo, _host) = manager();
        let class = SchedulerClass::of_execution(offline_definition().execution_class);
        let budget = slots(1);
        manager.attach_concurrency_budget(budget.clone());
        let task_id = submitted(&manager);
        assert_eq!(manager.dispatch_next(&Timestamp::now()), Some(task_id));
        assert_eq!(budget.in_use(class), 1);
        manager.cancel(task_id, "用户取消").unwrap();
        assert_eq!(budget.in_use(class), 0, "取消必须交回槽位");
        assert_eq!(manager.held_slots(), 0);
        assert_eq!(manager.status(task_id).unwrap().state, TaskState::Cancelled);
    }

    #[test]
    fn pausing_and_retrying_release_the_slot() {
        let (manager, _repo, _host) = manager();
        let class = SchedulerClass::of_execution(offline_definition().execution_class);
        let budget = slots(1);
        manager.attach_concurrency_budget(budget.clone());
        let now = Timestamp::now();

        // 路径 1：暂停。Paused 不占执行资源，必须交回名额。
        let paused = submitted(&manager);
        assert_eq!(manager.dispatch_next(&now), Some(paused));
        manager.pause(paused, "用户暂停").unwrap();
        assert_eq!(budget.in_use(class), 0, "pause 未释放槽位");

        // 路径 2：失败转重试。重新入队后还会再次取槽位，不交回就是泄漏。
        let retried = submitted(&manager);
        assert_eq!(manager.dispatch_next(&now), Some(retried));
        assert_eq!(budget.in_use(class), 1);
        let error = jpa_kernel::JpaError::timeout("执行体超时");
        assert!(
            manager.fail(retried, &error).unwrap(),
            "默认重试策略应当进入重试而不是终态"
        );
        assert_eq!(budget.in_use(class), 0, "重试回队必须交回槽位");
        assert_eq!(manager.queue_depth(), 1);
    }
}
