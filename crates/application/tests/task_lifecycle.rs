//! DoD2 证据（JPA-09-002 §5 DoD2、JPA-09-005 §4.2 WP-P1-006）：
//! 任务全生命周期 + SQLite 持久化 + 进程内重启恢复。
//!
//! 覆盖链路：创建 → 后台执行 → 进度回调 → 取消 → 落盘 → 丢弃服务实例（等价于进程退出，
//! 因为整个服务与其持有的线程/仓储句柄一起消失）→ 用同一 DB 路径重建服务 → 恢复 → 跑完。
//!
//! 这里刻意走 `ApplicationService` 而不是直接操作 `TaskManager`：DoD2 验收的是产品入口
//! 真实可用的那条路径（JPA-09-003 §5.3 单向依赖），不是内部件的可拼接性。

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;

use jpa_application::{load_config, AppConfig, ApplicationService, ServiceOptions, TaskEvent};
use jpa_contracts::{ProgressSink, TaskOutcome};
use jpa_data_access::StorageTaskRepository;
use jpa_kernel::TaskId;
use jpa_storage::{OpenOptions, WorkspaceLayout};
use jpa_task::{SqliteTaskRepository, TaskRepository, TaskState};

/// 把后台回调收集起来，用于断言「进度确实发生了」。
#[derive(Default)]
struct Recorder {
    events: Mutex<Vec<TaskEvent>>,
}

impl Recorder {
    fn snapshot(&self) -> Vec<TaskEvent> {
        self.events.lock().expect("recorder 锁中毒").clone()
    }

    fn count(&self, matches: impl Fn(&TaskEvent) -> bool) -> usize {
        self.snapshot().iter().filter(|e| matches(e)).count()
    }
}

impl ProgressSink for Recorder {
    fn on_progress(&self, task_id: TaskId, progress: &jpa_contracts::TaskProgress) {
        self.events
            .lock()
            .expect("recorder 锁中毒")
            .push(TaskEvent::Progress(task_id, progress.clone()));
    }

    fn on_message(&self, task_id: TaskId, level: jpa_kernel::Severity, message: &str) {
        self.events
            .lock()
            .expect("recorder 锁中毒")
            .push(TaskEvent::Message(task_id, level, message.to_string()));
    }

    fn on_finish(&self, task_id: TaskId, outcome: TaskOutcome) {
        self.events
            .lock()
            .expect("recorder 锁中毒")
            .push(TaskEvent::Finished(task_id, outcome));
    }
}

/// 内存模式服务（WP-P1-011 的默认形态）。
fn ephemeral_service(entry: &str) -> ApplicationService {
    let mut loaded = load_config(&[]).expect("内置默认层必须可装载");
    loaded.config = AppConfig::default();
    ApplicationService::bootstrap(&loaded, ServiceOptions::new("dod2", entry).ephemeral())
        .expect("内存模式服务必须可构建")
}

/// 指向 `dir` 的 SQLite 持久化服务。
fn persistent_service(dir: &Path, entry: &str) -> ApplicationService {
    let dir_text = dir.display().to_string();
    let borrowed: Vec<(&str, &str)> = vec![("data_dir", dir_text.as_str())];
    let mut loaded = load_config(&borrowed).expect("CLI 覆盖层必须可装载");
    // 与 CLI/Desktop 同一规则：data_dir 派生 task_db_path / audit_path / log_dir。
    loaded.config = AppConfig::with_data_dir(dir);
    ApplicationService::bootstrap(&loaded, ServiceOptions::new("dod2", entry))
        .expect("SQLite 模式服务必须可构建")
}

/// WP-P2-010 之后任务表住在工作区库里，不再住着 `data_dir` 旁的第二个 SQLite 文件。
/// 这里刻意用 [`WorkspaceLayout`] 推导路径而不是写死文件名：布局变了本用例要跟着失败，
/// 否则「任务已落盘」的断言会退化成对着一个空文件自说自话。
fn workspace_db(dir: &Path) -> PathBuf {
    WorkspaceLayout::new(dir).database()
}

/// 用工作区存储再开一个只读用途的任务仓储。
fn open_task_repo(dir: &Path) -> StorageTaskRepository {
    StorageTaskRepository::open(&WorkspaceLayout::new(dir), &OpenOptions::default())
        .expect("工作区存储必须可再开")
}

/// 轮询直到任务进入期望状态，超时即失败（不 sleep 固定时长，避免 flaky）。
fn wait_for_state(service: &ApplicationService, id: TaskId, want: &str) -> String {
    let deadline = std::time::Instant::now() + StdDuration::from_secs(10);
    loop {
        let state = service.task_status(id).expect("任务必须可查").state;
        if state == want {
            return state;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "等待状态 {want} 超时，当前 {state}"
        );
        std::thread::sleep(StdDuration::from_millis(2));
    }
}

/// 轮询**盘上行**直到进入期望状态。
///
/// 为什么不能拿 [`wait_for_state`] 的结果直接当「已落盘」：`TaskManager` 的写序是
/// 「持锁改内存 → 克隆快照 → 放锁 → `persist()`」（`crates/task/src/manager.rs`
/// 的 `persist` 全部落在 `drop(guard)` 之后，为的是不在锁内做 SQLite 写）。于是
/// 内存能看到 RUNNING 时，落盘可能还在路上——单次读库在机器忙时会读到上一态。
/// 本用例要证的恰恰是「RUNNING 已经写进 SQLite」，所以等待对象必须是库而不是内存；
/// 超时仍判红，断言强度不降（D-287）。
fn wait_for_persisted_state(repo: &StorageTaskRepository, id: TaskId, want: &str) {
    let deadline = std::time::Instant::now() + StdDuration::from_secs(10);
    loop {
        let loaded = repo.load(id).expect("仓储读取失败");
        if loaded
            .as_ref()
            .is_some_and(|record| record.state.label() == want)
        {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "等待盘上状态 {want} 超时，当前 {:?}",
            loaded.map(|record| record.state.label().to_string())
        );
        std::thread::sleep(StdDuration::from_millis(2));
    }
}

#[test]
fn submitted_task_runs_in_background_and_reports_progress() {
    let service = ephemeral_service("cli");
    let recorder = Arc::new(Recorder::default());
    service.subscribe(Arc::clone(&recorder) as Arc<dyn ProgressSink>);
    service.start();

    let id = service.submit_demo(250).expect("演示任务必须提交成功");
    // 提交后立刻可查，说明记录是先落盘再返回句柄的
    let receipt_state = service.task_status(id).expect("提交后必须可查").state;
    assert!(
        matches!(receipt_state.as_str(), "PENDING" | "QUEUED" | "RUNNING"),
        "提交回执状态应为未终结态，实际 {receipt_state}"
    );

    let record = service
        .await_task(id, StdDuration::from_secs(30))
        .expect("任务必须在超时前落终态");
    assert_eq!(record.state.label(), "COMPLETED");

    // 后台线程真的跑过：进度回调与终态回调都必须到达订阅者
    let finished =
        recorder.count(|event| matches!(event, TaskEvent::Finished(_, TaskOutcome::Succeeded)));
    assert_eq!(finished, 1, "终态回调必须恰好一次");
    let progress = recorder.count(|event| matches!(event, TaskEvent::Progress(_, _)));
    assert!(
        progress >= 1,
        "后台执行必须至少产生一次进度回调，实际 {progress}"
    );
    // 并且这些回调同时反映在 DoD1 的 11 项计数里
    let counters = service.snapshot_counters(Some(id));
    assert_eq!(counters.submitted, 1);
    assert_eq!(counters.admitted, 1);
    assert_eq!(counters.dispatched, 1);
    assert_eq!(counters.completions, 1);
    assert_eq!(counters.cancellations, 0);
    assert!(counters.progress_events >= 1);
    assert!(counters.transitions >= 5, "至少走完 5 条受控状态边");
}

#[test]
fn cancellation_stops_a_running_task_and_finishes_exactly_once() {
    let service = ephemeral_service("cli");
    let recorder = Arc::new(Recorder::default());
    service.subscribe(Arc::clone(&recorder) as Arc<dyn ProgressSink>);
    service.start();

    // 6 秒 CPU 占用，远大于取消延时，确保取消发生在执行中而非排队中
    let id = service.submit_demo(6_000).expect("长任务必须提交成功");
    wait_for_state(&service, id, "RUNNING");

    let effect = service
        .cancel_task(id, "DoD2 用例主动取消")
        .expect("运行中的任务必须可取消");
    assert!(
        matches!(effect, jpa_task::CancelEffect::Signalled),
        "RUNNING 任务的取消必须走协作式信号分支，实际 {:?}",
        effect
    );

    let record = service
        .await_task(id, StdDuration::from_secs(30))
        .expect("取消后必须落终态");
    assert_eq!(record.state.label(), "CANCELLED");

    let cancelled =
        recorder.count(|event| matches!(event, TaskEvent::Finished(_, TaskOutcome::Cancelled)));
    assert_eq!(
        cancelled, 1,
        "同一次取消只能外发一次终态回调（JPA-07-006 §6.1 终态唯一）"
    );
    let counters = service.snapshot_counters(Some(id));
    assert_eq!(counters.cancellations, 1, "取消计数不得翻倍");
    assert_eq!(counters.completions, 0);
    // 总量未知的 CPU 作业不得伪造百分比（§6.4）
    assert_eq!(record.progress.total_units, None);
    assert_eq!(
        jpa_application::TaskDto::from_record(&record).percentage,
        None,
        "取消任务的百分比必须为 None"
    );
}

#[test]
fn running_task_is_persisted_and_recovers_after_the_service_is_rebuilt() {
    let dir = tempfile::tempdir().expect("临时目录必须可建");
    let db = workspace_db(dir.path());

    // —— 第一个「进程」：提交一个足够长的任务，跑到 RUNNING 后整体丢弃服务 ——
    let interrupted_id = {
        let service = persistent_service(dir.path(), "cli");
        service.start();
        let id = service.submit_demo(4_000).expect("持久化任务必须提交成功");
        wait_for_state(&service, id, "RUNNING");
        // 断言已经写进 SQLite：换一个只读句柄直接从库里读，能读到 RUNNING。
        // 读的是库，等待的对象也必须是库（`wait_for_persisted_state` 的说明，D-287）。
        let repo = open_task_repo(dir.path());
        wait_for_persisted_state(&repo, id, "RUNNING");
        assert_eq!(repo.unfinished().expect("未终结集合读取失败").len(), 1);
        // 模拟进程被杀：停泵，丢弃服务（Arc/Mutex/文件句柄随之释放）
        service.shutdown();
        drop(service);
        id
    };

    assert!(db.is_file(), "SQLite 任务库必须留在磁盘上");
    assert!(
        std::fs::metadata(&db).expect("任务库必须可读").len() > 0,
        "任务库不得是空文件"
    );

    // —— 第二个「进程」：同一 DB 路径重建服务，走 §18.3 七步恢复 ——
    let service = persistent_service(dir.path(), "cli");
    let report = service.recover().expect("恢复流程必须跑通");
    assert_eq!(report.scanned, 1, "必须扫到那条被中断的任务");
    assert_eq!(
        report.restarted,
        vec![interrupted_id],
        "可续跑的解析类任务必须走重跑分支：{report:?}"
    );
    assert!(report.is_clean(), "不得出现需人工介入的阻塞项：{report:?}");
    for step in [
        jpa_task::RecoveryStep::LoadUnfinished,
        jpa_task::RecoveryStep::ClassifyInterrupt,
        jpa_task::RecoveryStep::ValidateCheckpoint,
        jpa_task::RecoveryStep::ValidateDependencies,
        jpa_task::RecoveryStep::ChoosePolicy,
        jpa_task::RecoveryStep::Requeue,
        jpa_task::RecoveryStep::EmitReport,
    ] {
        assert!(
            report.steps.contains(&step),
            "§18.3 第 {} 步「{step:?}」必须被执行：{:?}",
            step.index(),
            report.steps
        );
    }

    let restored = service
        .task_status(interrupted_id)
        .expect("恢复后任务必须可查");
    assert_eq!(
        restored.state, "QUEUED",
        "恢复后必须重新入队而不是停在 RUNNING"
    );

    service.start();
    let record = service
        .await_task(interrupted_id, StdDuration::from_secs(30))
        .expect("恢复后的任务必须能跑到终态");
    assert_eq!(record.state.label(), "COMPLETED");

    // 恢复后的终态同样必须回写 SQLite
    let repo = open_task_repo(dir.path());
    let final_record = repo
        .load(interrupted_id)
        .expect("仓储读取失败")
        .expect("任务记录必须存在");
    assert_eq!(final_record.state.label(), "COMPLETED");
    assert!(repo.unfinished().expect("未终结集合读取失败").is_empty());

    // 转换历史必须可回查，且覆盖「中断 → 恢复 → 重跑 → 完成」整条链
    let transitions = repo.transitions(interrupted_id).expect("转换历史读取失败");
    let labels: Vec<&str> = transitions.iter().map(|t| t.to.label()).collect();
    assert!(
        labels.contains(&"INTERRUPTED"),
        "必须留下非预期中断的痕迹：{labels:?}"
    );
    assert!(
        labels.contains(&"RECOVERABLE"),
        "必须经过恢复判定态：{labels:?}"
    );
    assert_eq!(
        labels.last().copied(),
        Some("COMPLETED"),
        "终点必须是完成：{labels:?}"
    );

    service.shutdown();
}

/// WP-P2-010 的兼容路径：升级前数据目录里的 `tasks.sqlite3` 必须被 `bootstrap` 搬进
/// 工作区库。漏了这一步不会有任何报错——§18.3 的启动恢复只是扫到零个任务，
/// 用户视角是「升级后正在跑的任务凭空消失」。
#[test]
fn p1_task_database_is_imported_when_the_service_boots() {
    use jpa_kernel::WorkspaceId;
    use jpa_task::{OperationSource, TaskContext, TaskDefinition, TaskRecord, TaskType};

    let dir = tempfile::tempdir().expect("临时目录必须可建");
    let config = AppConfig::with_data_dir(dir.path());
    let legacy_path = config.task_db_path.clone();
    assert_ne!(
        legacy_path,
        workspace_db(dir.path()),
        "遗留路径与工作区库必须是两个文件，否则本用例证明不了「搬过」"
    );

    let legacy_id = {
        let definition = TaskDefinition::new(TaskType::Parsing, "遗留解析任务");
        let context = TaskContext::new(definition.task_id, WorkspaceId::new());
        let mut record = TaskRecord::new(definition, context);
        record
            .transition_to(TaskState::Validating, "校验", OperationSource::System, None)
            .expect("CREATED → VALIDATING");
        record
            .transition_to(TaskState::Queued, "准入", OperationSource::Scheduler, None)
            .expect("VALIDATING → QUEUED");
        let legacy = SqliteTaskRepository::open(&legacy_path).expect("遗留库必须可建");
        legacy.save(&record).expect("遗留库写入失败");
        legacy
            .save_checkpoint(&jpa_task::TaskCheckpoint {
                id: 0,
                task_id: record.task_id(),
                stage: "PARSING".to_string(),
                partition_id: Some("segment-1".to_string()),
                checkpoint_data: r#"{"byte_offset":4096}"#.to_string(),
                created_at: jpa_kernel::Timestamp::now(),
            })
            .expect("遗留检查点写入失败");
        record.task_id()
    };

    // bootstrap 里完成导入；服务本身不需要 start()
    let service = persistent_service(dir.path(), "cli");
    let repo = open_task_repo(dir.path());
    let loaded = repo
        .load(legacy_id)
        .expect("仓储读取失败")
        .expect("P1 任务库的记录必须已导入工作区库");
    assert_eq!(loaded.definition.name, "遗留解析任务");
    assert_eq!(loaded.state.label(), "QUEUED");
    assert_eq!(
        repo.transitions(legacy_id).expect("转换历史读取失败").len(),
        2,
        "转换历史必须一并搬过来，否则恢复无从判断任务停在哪一步"
    );
    assert!(
        repo.latest_checkpoint(legacy_id)
            .expect("检查点读取失败")
            .is_some(),
        "§18.3 第 4 步要用最新检查点，导入时必须一并搬"
    );
    assert_eq!(
        repo.unfinished().expect("未终结集合读取失败").len(),
        1,
        "导入的任务要能被恢复入口扫到"
    );

    // 幂等：再重建一次服务不得把任务搬第二遍（否则转换历史翻倍）
    drop(service);
    let service = persistent_service(dir.path(), "cli");
    let again = open_task_repo(dir.path());
    assert_eq!(again.count().expect("计数失败"), 1, "重复启动不得导入两遍");
    assert_eq!(
        again
            .transitions(legacy_id)
            .expect("转换历史读取失败")
            .len(),
        2
    );

    // 遗留库保留在原地：导入是复制而非搬移，回滚到 P1 版本时数据仍在
    assert!(legacy_path.is_file(), "导入不得删除遗留任务库");
    service.shutdown();
}

#[test]
fn completed_tasks_are_not_rescanned_on_the_next_startup() {
    let dir = tempfile::tempdir().expect("临时目录必须可建");
    {
        let service = persistent_service(dir.path(), "cli");
        service.start();
        let id = service.submit_demo(120).expect("演示任务必须提交成功");
        service
            .await_task(id, StdDuration::from_secs(30))
            .expect("任务必须完成");
        service.shutdown();
    }
    let service = persistent_service(dir.path(), "cli");
    let report = service.recover().expect("空恢复也必须成功");
    assert_eq!(report.scanned, 0, "已终结任务不得被重复恢复：{report:?}");
    assert!(report.is_clean());
    // 但记录本身仍在库里，`jpa task list` 才查得到历史
    assert_eq!(service.list_tasks(false).expect("列表查询失败").len(), 1);
    assert_eq!(service.list_tasks(true).expect("活跃列表查询失败").len(), 0);
}
