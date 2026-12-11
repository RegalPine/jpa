//! 解析任务接入 `jpa-task` 状态机的回归（JPA-09-002 WP-P3-002、计划 §7）。
//!
//! ## 这份文件证明的是「解析任务在调度器里 behaved 正确」
//!
//! `crates/data-access/tests/import_pipeline.rs` 证的是解析本身，
//! `crates/application/tests/import_service.rs` 证的是导入门禁；本文件证的是
//! 中间那段——一次解析被当成任务以后：
//!
//! | 计划/规范原文 | 用例 |
//! | --- | --- |
//! | 「解析任务接入 jpa-task 状态机」（§18.3 可恢复类型） | `a_parse_task_is_resumable_and_defaults_to_checkpoint_recovery` |
//! | 「要求进度上报（`ProgressSink`）」 | `progress_of_a_parse_task_reaches_the_sink_in_order` |
//! | 总量未知时不得伪报百分比（JPA-06-004 §6.4） | `a_parse_task_with_unknown_total_does_not_fabricate_a_percentage` |
//! | 「取消」——取消必须能被解析循环观察到 | `cancelling_reaches_the_worker_through_the_shared_flag` |
//! | 「取消」——终态之后不得再改写进度 | `a_cancelled_parse_task_refuses_late_progress` |
//! | 「崩溃后恢复语义复用 crash_recovery 口径」 | `recovery_requeues_from_checkpoint_and_records_the_interrupt_chain`、`a_task_without_a_checkpoint_is_restarted_not_fabricated`、`an_unrecoverable_task_is_abandoned_and_marked_failed`（转成 `FAILED` 而不是默默消失） |
//! | 「Partial Result 显式登记」（§16.3 禁止的完成判定） | `partial_results_are_reported_as_partial_and_survive_persistence`、`a_partial_task_does_not_enter_the_retry_pool` |
//! | 终态唯一（§6.1） | `a_terminal_parse_task_is_not_rescanned_by_recovery`，以及取消用例里的重复确认幂等断言 |
//!
//! ## 为什么断言都落在「痕迹」上而不是「返回值」上
//!
//! 取消与恢复的正确性不看函数返回了什么，而看**留下了什么**：转换链、检查点、
//! 持久进度字段、外发回调的次数。返回值可以对内自洽而对外是错的（例如任务悄悄
//! 被当成 `Succeeded`），只有痕迹能证明缺口没有被藏起来。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use jpa_contracts::{ProgressSink, TaskOutcome};
use jpa_kernel::{Severity, TaskId, Timestamp, WorkspaceId};
use jpa_task::{
    CancelEffect, FairnessPolicy, InMemoryTaskRepository, OperationSource, RecoveryPolicy,
    RecoveryStep, ResourceBudget, ResourceQuota, TaskCheckpoint, TaskContext, TaskDefinition,
    TaskManager, TaskProgress, TaskRecord, TaskRepository, TaskState, TaskType, WorkerHost,
};

/// 记录回调的测试替身：进度、消息、终态分开存，才能断言「只发了一次终态」。
#[derive(Default)]
struct Recorder {
    stages: Mutex<Vec<String>>,
    done: Mutex<Vec<u64>>,
    messages: Mutex<Vec<(Severity, String)>>,
    finished: Mutex<Vec<TaskOutcome>>,
}

impl Recorder {
    fn stages(&self) -> Vec<String> {
        self.stages.lock().expect("锁中毒").clone()
    }
    fn done(&self) -> Vec<u64> {
        self.done.lock().expect("锁中毒").clone()
    }
    fn finished(&self) -> Vec<TaskOutcome> {
        self.finished.lock().expect("锁中毒").clone()
    }
}

impl ProgressSink for Recorder {
    fn on_progress(&self, _task_id: TaskId, progress: &jpa_contracts::TaskProgress) {
        self.stages
            .lock()
            .expect("锁中毒")
            .push(progress.stage.clone());
        self.done.lock().expect("锁中毒").push(progress.done);
    }
    fn on_message(&self, _task_id: TaskId, level: Severity, message: &str) {
        self.messages
            .lock()
            .expect("锁中毒")
            .push((level, message.to_string()));
    }
    fn on_finish(&self, _task_id: TaskId, outcome: TaskOutcome) {
        self.finished.lock().expect("锁中毒").push(outcome);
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

/// 预算只占 CPU 维度，避免内存/磁盘保留额把解析任务挡在门外（那是
/// `resource_budget.rs` 的用例主题，不是本文件要证的）。
fn reserved_cpu(cpu: u32) -> ResourceQuota {
    ResourceQuota {
        cpu_units: cpu,
        ..ResourceQuota::zero()
    }
}

struct Fixture {
    manager: TaskManager,
    repo: Arc<InMemoryTaskRepository>,
    sink: Arc<Recorder>,
}

impl Fixture {
    fn new() -> Self {
        Self::with_repo(Arc::new(InMemoryTaskRepository::new()))
    }

    /// 复用既有仓储：恢复用例要的就是「新进程读旧库」。
    fn with_repo(repo: Arc<InMemoryTaskRepository>) -> Self {
        let host = Arc::new(WorkerHost::new(1, 4, 2));
        let sink = Arc::new(Recorder::default());
        let manager = TaskManager::new(
            repo.clone(),
            sink.clone(),
            host,
            ResourceBudget::new(quota(4, 4096), reserved_cpu(1)),
            FairnessPolicy::default(),
        );
        Self {
            manager,
            repo,
            sink,
        }
    }

    /// 提交并派发到 `RUNNING`，返回任务身份。
    fn running(definition: TaskDefinition) -> (Self, TaskId) {
        let fixture = Self::new();
        let task_id = definition.task_id;
        let context = TaskContext::new(task_id, WorkspaceId::new());
        fixture
            .manager
            .submit(definition, context)
            .expect("解析任务应通过准入");
        let dispatched = fixture
            .manager
            .dispatch_next(&Timestamp::now())
            .expect("队列非空必须派发");
        assert_eq!(dispatched, task_id);
        assert_eq!(
            fixture.manager.status(task_id).unwrap().state,
            TaskState::Running
        );
        (fixture, task_id)
    }
}

fn parse_definition() -> TaskDefinition {
    TaskDefinition::new(TaskType::Parsing, "解析 recording.jfr")
}

/// 造一条已经跑到 `RUNNING` 的记录，用于「进程重启」场景。
fn interrupted_record(definition: TaskDefinition) -> TaskRecord {
    let task_id = definition.task_id;
    let context = TaskContext::new(task_id, WorkspaceId::new());
    let mut record = TaskRecord::new(definition, context);
    for (state, reason) in [
        (TaskState::Validating, "校验"),
        (TaskState::Queued, "入队"),
        (TaskState::Scheduled, "派发"),
        (TaskState::Running, "开始执行"),
    ] {
        record
            .transition_to(state, reason, OperationSource::System, None)
            .expect("状态边合法");
    }
    record
}

fn checkpoint_of(task_id: TaskId, data: &str) -> TaskCheckpoint {
    TaskCheckpoint {
        id: 0,
        task_id,
        stage: "PARSING".to_string(),
        partition_id: Some("chunk-3".to_string()),
        checkpoint_data: data.to_string(),
        created_at: Timestamp::now(),
    }
}

// --------------------------------------------------------------------------------------
// 类型与恢复策略
// --------------------------------------------------------------------------------------

#[test]
fn a_parse_task_is_resumable_and_defaults_to_checkpoint_recovery() {
    assert!(
        TaskType::Parsing.is_resumable(),
        "解析是 §18.3 列出的可恢复类型：一份 JFR 动辄数十秒，中断重跑不可接受"
    );
    let definition = parse_definition();
    assert_eq!(
        definition.recovery_policy,
        RecoveryPolicy::FromCheckpoint,
        "解析任务的默认恢复策略必须是按检查点续跑，而不是整体重来"
    );
    assert_eq!(TaskType::Parsing.label(), "PARSING");
    // 序列化标签必须稳定：它是入库值，改名会让历史行读不出来。
    let json = serde_json::to_string(&TaskType::Parsing).expect("序列化");
    assert_eq!(json, "\"PARSING\"", "实得 {json}");
}

// --------------------------------------------------------------------------------------
// 进度上报
// --------------------------------------------------------------------------------------

#[test]
fn progress_of_a_parse_task_reaches_the_sink_in_order() {
    let (fixture, task_id) = Fixture::running(parse_definition());

    // 解析进度是「已处理记录数 / 预估记录数」，三段递增。
    for (done, total) in [(100_u64, 1_000_u64), (600, 1_000), (1_000, 1_000)] {
        fixture
            .manager
            .report_progress(
                task_id,
                TaskProgress::from_units("PARSING", done, Some(total)),
            )
            .expect("运行中可上报进度");
    }

    let done = fixture.sink.done();
    // 外发序列是 `[0, 100, 600, 1000]`：首位的 0 不是多余的一次，而是
    // `dispatch_next()` 在任务转 RUNNING 时主动补的一次快照。缺了它，UI 只能在
    // 工作侧上报第一个百分点之后才第一次看到这条任务（长解析会表现为“没启动”）。
    assert_eq!(
        done.first(),
        Some(&0),
        "派发时必须先外发一次零进度快照，实得 {done:?}"
    );
    assert_eq!(
        &done[1..],
        [100, 600, 1_000],
        "随后的进度必须按上报顺序、按完成的**量**外发（UI 画的是这条曲线）"
    );
    assert!(
        done.windows(2).all(|pair| pair[0] <= pair[1]),
        "进度不得回退，实得 {done:?}"
    );
    // 首条快照带的是快照产生时的阶段（`CREATED`），从第二条起才是工作侧上报的阶段。
    // 调度器不得把 `PARSING` 改写成自己的词表——报告与审计读的是解析阶段名。
    assert_eq!(
        fixture.sink.stages()[0],
        "CREATED",
        "零进度快照必须照实带当时的阶段，不得伪报成已在解析"
    );
    assert!(
        fixture
            .sink
            .stages()
            .iter()
            .skip(1)
            .all(|stage| stage == "PARSING"),
        "阶段名不得被调度器改写：{:?}",
        fixture.sink.stages()
    );
    // 进度同时要落库：重启后还得能接着显示，而不是只活在回调里。
    let persisted = fixture.repo.load(task_id).expect("读库").expect("记录在册");
    assert_eq!(persisted.progress.completed_units, 1_000);
    assert_eq!(persisted.progress.total_units, Some(1_000));

    fixture.manager.complete(task_id).expect("正常终结");
    assert_eq!(
        fixture.sink.finished(),
        vec![TaskOutcome::Succeeded],
        "一次终结只允许发一次终态回调"
    );
}

#[test]
fn a_parse_task_with_unknown_total_does_not_fabricate_a_percentage() {
    let (fixture, task_id) = Fixture::running(parse_definition());
    // 大文件解析前拿不到总记录数——此时伪造百分比会让进度条说谎（§6.4）。
    fixture
        .manager
        .report_progress(task_id, TaskProgress::from_units("PARSING", 4_096, None))
        .expect("上报成功");
    let record = fixture.manager.status(task_id).expect("状态");
    assert_eq!(record.progress.total_units, None);
    assert_eq!(
        record.progress.percentage, None,
        "总量未知时百分比必须为 None，实得 {:?}",
        record.progress.percentage
    );
}

// --------------------------------------------------------------------------------------
// 取消
// --------------------------------------------------------------------------------------

#[test]
fn cancelling_reaches_the_worker_through_the_shared_flag() {
    let (fixture, task_id) = Fixture::running(parse_definition());
    // 解析器拿的是 `ParseOptions::cancel: Arc<AtomicBool>`；调度器发取消时必须
    // 让同一个标志翻起来，否则「取消」只改了数据库状态，解析还在跑完整份文件。
    let flag: Arc<AtomicBool> = fixture.manager.cancel_flag(task_id).expect("运行中有令牌");
    assert!(!flag.load(Ordering::Acquire), "刚派发时不得是已取消");
    assert!(!fixture.manager.is_cancelled(task_id));

    let effect = fixture
        .manager
        .cancel(task_id, "用户取消")
        .expect("取消成功");
    assert_eq!(
        effect,
        CancelEffect::Signalled,
        "RUNNING 任务只能走协作式取消"
    );
    assert!(
        flag.load(Ordering::Acquire),
        "取消信号必须透过共享标志到达工作侧（同一 Arc，不是复制品）"
    );
    assert!(fixture.manager.is_cancelled(task_id));
    // 状态机观察不到 `CANCELLING`：`cancel()` 发出信号后就在同一个调用里
    // `confirm_cancelled` 收敛到终态（§6.1 的既有口径，P2 用例钉住）。工作侧真正
    // 需要看的不是这个中间态，而是上面那个 `Arc<AtomicBool>`——它在解析循环里生效。
    assert_eq!(
        fixture.manager.status(task_id).expect("状态").state,
        TaskState::Cancelled,
        "取消必须在一次调用内落终态，否则崩溃恢复会把已取消的任务当成中断重跑"
    );
    assert_eq!(
        fixture.sink.finished(),
        vec![TaskOutcome::Cancelled],
        "取消也是一次终态，且只发一次"
    );
    // 执行体事后真正让出时再确认一次：必须被容忍且不重复外发终态，否则 UI 会看到
    // 同一任务“结束两次”，报表会把取消数翻倍。
    fixture
        .manager
        .confirm_cancelled(task_id)
        .expect("重复确认必须幂等");
    assert_eq!(
        fixture.sink.finished(),
        vec![TaskOutcome::Cancelled],
        "终态回调只允许一次，实得 {:?}",
        fixture.sink.finished()
    );
}

#[test]
fn a_cancelled_parse_task_refuses_late_progress() {
    let (fixture, task_id) = Fixture::running(parse_definition());
    fixture.manager.cancel(task_id, "用户取消").expect("取消");
    fixture.manager.confirm_cancelled(task_id).expect("确认");

    // 收尾线程晚于取消到达是常态：此时进度必须被拒，否则已落的 CANCELLED
    // 会被事后刷成带百分比的样子（曾导致 UI 显示「取消但 100%」）。
    let error = fixture
        .manager
        .report_progress(
            task_id,
            TaskProgress::from_units("PARSING", 500, Some(1_000)),
        )
        .expect_err("终态后不得改写进度");
    assert_eq!(error.kind(), jpa_kernel::ErrorKind::InvalidInput);
    let record = fixture.manager.status(task_id).expect("状态");
    assert_eq!(record.state, TaskState::Cancelled, "终态不得被改写");
    assert_ne!(
        record.progress.stage, "PARSING",
        "迟到进度不得落库，实得 {:?}",
        record.progress.stage
    );
}

// --------------------------------------------------------------------------------------
// 崩溃后恢复（口径复用 crates/storage/tests/crash_recovery.rs：中断必须留痕、
// 恢复结论必须由策略推出、不可恢复的必须显式失败）
// --------------------------------------------------------------------------------------

#[test]
fn recovery_requeues_from_checkpoint_and_records_the_interrupt_chain() {
    let repo = Arc::new(InMemoryTaskRepository::new());
    let definition = parse_definition();
    let task_id = definition.task_id;
    let record = interrupted_record(definition);
    repo.save(&record).expect("旧进程留下的 RUNNING 行");
    repo.save_checkpoint(&checkpoint_of(task_id, r#"{"offset":4096}"#))
        .expect("写检查点");

    // 新进程：同一个仓储、空的内存表。
    let fixture = Fixture::with_repo(repo.clone());
    let report = fixture.manager.recover().expect("恢复");

    assert_eq!(report.scanned, 1, "只有一条未终结任务");
    assert_eq!(
        report.resumed,
        vec![task_id],
        "有检查点的解析任务必须续跑而不是重来"
    );
    assert!(report.restarted.is_empty() && report.abandoned.is_empty());
    let record = fixture.manager.status(task_id).expect("状态");
    assert_eq!(record.state, TaskState::Queued, "续跑的任务要重新入队");
    assert_eq!(
        record.attempts, 0,
        "恢复后重新计数，否则重试预算被上一轮吃掉"
    );
    let chain: Vec<&'static str> = record
        .transitions
        .iter()
        .map(|entry| entry.to.label())
        .collect();
    assert_eq!(
        chain,
        vec![
            "VALIDATING",
            "QUEUED",
            "SCHEDULED",
            "RUNNING",
            "INTERRUPTED",
            "RECOVERABLE",
            "QUEUED"
        ],
        "中断-恢复的整条痕迹必须可回查（§6.3），实得 {chain:?}"
    );
    assert_eq!(
        fixture.sink.messages.lock().expect("锁中毒").len(),
        0,
        "成功恢复不该产生 High 级消息"
    );
    // 步骤序列也要成序：恢复报告是排障时的第一现场。
    assert!(
        report
            .steps
            .windows(2)
            .all(|pair| pair[0].index() <= pair[1].index()),
        "恢复步骤必须单调推进，实得 {:?}",
        report.steps
    );
    assert!(report.steps.contains(&RecoveryStep::Requeue));
    assert!(report
        .steps
        .last()
        .is_some_and(|last| *last == RecoveryStep::EmitReport));
}

#[test]
fn a_task_without_a_checkpoint_is_restarted_not_fabricated() {
    let repo = Arc::new(InMemoryTaskRepository::new());
    let definition = parse_definition();
    let task_id = definition.task_id;
    repo.save(&interrupted_record(definition))
        .expect("存 RUNNING");
    // 没有检查点：声称「从检查点续跑」就是伪造。策略必须退到整体重跑。
    let fixture = Fixture::with_repo(repo);
    let report = fixture.manager.recover().expect("恢复");
    assert_eq!(
        report.restarted,
        vec![task_id],
        "无检查点 ⇒ 重跑，实得 {report:?}"
    );
    assert!(report.resumed.is_empty());
    assert_eq!(
        fixture.manager.status(task_id).expect("状态").state,
        TaskState::Queued
    );
}

#[test]
fn an_unrecoverable_task_is_abandoned_and_marked_failed() {
    let repo = Arc::new(InMemoryTaskRepository::new());
    let mut definition = parse_definition();
    definition.recovery_policy = RecoveryPolicy::None;
    let task_id = definition.task_id;
    repo.save(&interrupted_record(definition))
        .expect("存 RUNNING");
    repo.save_checkpoint(&checkpoint_of(task_id, r#"{"offset":1}"#))
        .expect("写检查点——但策略不允许恢复");

    let fixture = Fixture::with_repo(repo);
    let report = fixture.manager.recover().expect("恢复");
    assert_eq!(report.abandoned, vec![task_id], "策略为 None 时必须放弃");
    assert!(report.resumed.is_empty() && report.restarted.is_empty());
    let record = fixture.manager.status(task_id).expect("状态");
    assert_eq!(
        record.state,
        TaskState::Failed,
        "放弃的任务要落失败终态，不能悄悄留在队列外当作没发生"
    );
    assert!(
        record
            .transitions
            .iter()
            .any(|entry| entry.to == TaskState::Interrupted),
        "中断痕迹必须留在转换史里"
    );
}

#[test]
fn a_terminal_parse_task_is_not_rescanned_by_recovery() {
    let repo = Arc::new(InMemoryTaskRepository::new());
    let definition = parse_definition();
    let task_id = definition.task_id;
    let mut record = interrupted_record(definition);
    record
        .transition_to(
            TaskState::Completed,
            "上一轮已完成",
            OperationSource::Worker,
            None,
        )
        .expect("转终态");
    repo.save(&record).expect("存 COMPLETED");

    let fixture = Fixture::with_repo(repo);
    let report = fixture.manager.recover().expect("恢复");
    assert_eq!(report.scanned, 0, "已终结的任务不得被恢复扫描捞回来");
    assert_eq!(
        fixture.manager.status(task_id).expect("状态").state,
        TaskState::Completed
    );
}

// --------------------------------------------------------------------------------------
// Partial Result 显式登记
// --------------------------------------------------------------------------------------

#[test]
fn partial_results_are_reported_as_partial_and_survive_persistence() {
    let (fixture, task_id) = Fixture::running(parse_definition());
    fixture
        .manager
        .report_progress(
            task_id,
            TaskProgress::from_units("PARSING", 9_800, Some(10_000)),
        )
        .expect("上报进度");

    // 缺口来自解析本身：120 条未知事件类型 + 80 条超限跳过。
    fixture
        .manager
        .complete_partial(
            task_id,
            "120 条未知事件类型未映射，80 条记录超 16 MiB 被跳过",
        )
        .expect("部分完成");

    let finished = fixture.sink.finished();
    assert_eq!(finished.len(), 1, "终态回调只发一次");
    match &finished[0] {
        TaskOutcome::PartiallySucceeded(gap) => assert!(
            gap.contains("120") && gap.contains("80"),
            "缺口说明必须原样到达订阅者，实得 {gap}"
        ),
        other => panic!("部分结果不得报成 {other:?}——那等于把缺口藏起来"),
    }

    let record = fixture.manager.status(task_id).expect("状态");
    assert_eq!(
        record.state,
        TaskState::Completed,
        "任务确实结束了：部分成功不是失败，重试策略不该再碰它"
    );
    // 关键：缺口还得能在库里被读出来，否则重启后「部分」这个事实就丢了。
    let persisted = fixture.repo.load(task_id).expect("读库").expect("记录在册");
    let note = persisted
        .progress
        .current_operation
        .unwrap_or_else(|| panic!("持久进度里必须留下缺口说明"));
    assert!(note.contains("部分完成"), "实得 {note}");
    assert!(note.contains("120"), "缺口数字要能被事后审计，实得 {note}");
    assert_eq!(
        persisted.progress.percentage,
        Some(100),
        "终结后百分比按总量给满，但阶段说明仍写着部分完成"
    );
}

#[test]
fn a_partial_task_does_not_enter_the_retry_pool() {
    // 部分完成是终态：若被当成可重试，同一个缺口会被反复重跑并覆盖已有记录。
    let (fixture, task_id) = Fixture::running(parse_definition());
    fixture
        .manager
        .complete_partial(task_id, "尾部 chunk 缺失")
        .expect("部分完成");
    assert!(
        fixture.manager.due_retries(&Timestamp::now()).is_empty(),
        "已终结的任务不得出现在重试队列里"
    );
    let snapshot = fixture.manager.snapshot();
    assert_eq!(
        (
            snapshot.allocated.cpu_units,
            snapshot.allocated.memory_bytes
        ),
        (0, 0),
        "终结必须归还配额，实得 cpu={} mem={}B",
        snapshot.allocated.cpu_units,
        snapshot.allocated.memory_bytes
    );
    assert_eq!(snapshot.queued, 0, "部分完成的任务不得回到队列");
}
