//! `StorageTaskRepository` 的验收测试（WP-P2-010；计划 §8「`crates/task` 的 P1 最小
//! SQLite 实现迁移到正式 storage，原 4 个持久化测试保留为回归」）。
//!
//! 这里刻意**复用 `jpa-task` 导出的同一套契约断言**而不是另写一份：迁移的正确定义是
//! 「换存储不换语义」，只有跑逐条相同的断言才能证明这一点。自己新写一套更宽松的断言，
//! 结论只会是「新实现符合我对新实现的理解」。
//!
//! 契约之外的用例覆盖的是迁移真正带来的增量：任务行进了工作区库，于是重启恢复、
//! 迁移前置检查、备份范围都自动覆盖到任务；以及 `seq` 排序修掉了按毫秒时间戳取
//! 「最新检查点」的并列歧义。

use jpa_data_access::StorageTaskRepository;
use jpa_data_access::{import_legacy_tasks, LegacyImport};
use jpa_kernel::{ErrorKind, TaskId, Timestamp};
use jpa_storage::{
    EntityQuery, EntityRow, FieldValue, OpenOptions, SortSpec, Storage, WorkspaceLayout,
};
use jpa_task::core::state::{OperationSource, TaskState};
use jpa_task::persistence::testkit::{exercise_repository_contract, sample_record};
use jpa_task::{SqliteTaskRepository, TaskCheckpoint, TaskExecution, TaskFilter, TaskRepository};

/// 在临时工作区里打开正式存储并包装成任务仓储。
///
/// 返回 [`Storage`] 而不是直接丢弃：部分用例要绕过仓储直接放行脏数据。
fn open(dir: &std::path::Path) -> StorageTaskRepository {
    let layout = WorkspaceLayout::new(dir);
    StorageTaskRepository::open(&layout, &OpenOptions::default()).expect("打开工作区存储")
}

#[test]
fn formal_storage_satisfies_the_p1_repository_contract() {
    let dir = tempfile::tempdir().expect("临时目录");
    let repo = open(dir.path());

    // 与 `InMemoryTaskRepository` / `SqliteTaskRepository` 逐条相同的断言
    exercise_repository_contract(&repo);

    // 行级核对，口径同 P1 的 `sqlite_repository_roundtrip`：
    // 3 条来自两次 save（同序号去重不写重）+ 2 条显式 append_transition。
    let metadata = repo.storage().metadata();
    assert_eq!(metadata.count("task").unwrap(), 1);
    assert_eq!(metadata.count("task_transition").unwrap(), 5);
    assert_eq!(metadata.count("task_checkpoint").unwrap(), 1);
    assert_eq!(metadata.count("task_execution").unwrap(), 1);
}

#[test]
fn task_rows_live_in_the_workspace_database() {
    let dir = tempfile::tempdir().expect("临时目录");
    let layout = WorkspaceLayout::new(dir.path());
    let repo = StorageTaskRepository::open(&layout, &OpenOptions::default()).unwrap();

    // 迁移的核心收益：任务不再是「工作区旁边的第二个 SQLite 文件」。
    // 数据库路径就是工作区布局里的库文件，`backup`/`crash_scan` 按布局找文件时必然带上它。
    assert_eq!(repo.storage().database_path(), layout.database());
    assert!(layout.database().exists(), "任务表必须落在工作区数据库里");

    let record = sample_record();
    let task_id = record.task_id();
    repo.save(&record).unwrap();
    repo.save_checkpoint(&checkpoint(task_id, "第一段", 1_700_000_000_000))
        .unwrap();

    // 全新句柄（等价于进程重启）：任务、转换历史、检查点都要还在
    let reopened = open(dir.path());
    let loaded = reopened.load(task_id).unwrap().expect("重开后任务丢失");
    assert_eq!(loaded.state, TaskState::Queued);
    assert_eq!(loaded.definition.name, "解析 JFR");
    assert_eq!(reopened.transitions(task_id).unwrap().len(), 2);
    assert_eq!(
        reopened.unfinished().unwrap().len(),
        1,
        "恢复入口必须扫到未终结任务"
    );
    let latest = reopened
        .latest_checkpoint(task_id)
        .unwrap()
        .expect("重开后检查点丢失");
    assert_eq!(latest.stage, "第一段");
}

#[test]
fn preflight_counts_unfinished_tasks_after_the_migration() {
    let dir = tempfile::tempdir().expect("临时目录");
    let repo = open(dir.path());

    let record = sample_record();
    let task_id = record.task_id();
    repo.save(&record).unwrap();
    // §21.2 第 4 项「有活动任务则拒绝迁移」以前数不到任务（另一个库、另一个连接），
    // 迁移会在新旧 schema 之间撕裂一个正在写的任务。合库后必须数得着。
    assert_eq!(
        repo.storage().schemas().preflight().unwrap().active_tasks,
        1
    );

    // 落终态后不再阻塞迁移：QUEUED → CANCELLED 是 §6.1 允许的转换。
    let mut done = repo.load(task_id).unwrap().unwrap();
    done.transition_to(
        TaskState::Cancelled,
        "用户取消",
        OperationSource::User,
        None,
    )
    .unwrap();
    repo.save(&done).unwrap();
    assert_eq!(
        repo.storage().schemas().preflight().unwrap().active_tasks,
        0,
        "终态任务不得继续阻塞迁移"
    );
}

#[test]
fn checkpoints_are_ordered_by_sequence_not_by_clock() {
    let dir = tempfile::tempdir().expect("临时目录");
    let repo = open(dir.path());
    let task_id = TaskId::new();

    // 同一毫秒写两条检查点完全可能：P1 按 `created_at DESC` 取「最新」，这一毫秒里
    // 取到哪条取决于行的物理顺序。改按 `seq` 倒序后由写入顺序唯一决定。
    let same_millis = 1_700_000_000_000;
    repo.save_checkpoint(&checkpoint(task_id, "第一阶段", same_millis))
        .unwrap();
    repo.save_checkpoint(&checkpoint(task_id, "第二阶段", same_millis))
        .unwrap();

    let latest = repo.latest_checkpoint(task_id).unwrap().unwrap();
    assert_eq!(latest.stage, "第二阶段", "并列时刻必须取后写入的那条");
    assert_eq!(latest.id, 2, "对外暴露的 id 取承载顺序的 seq");

    // 序号从 1 起稠密，且与主键里的序号一致
    let rows = repo
        .storage()
        .metadata()
        .query(&EntityQuery::new("task_checkpoint").with_sort(SortSpec::asc("seq")))
        .unwrap();
    let ids: Vec<&str> = rows.items.iter().map(|row| row.id().unwrap()).collect();
    assert_eq!(ids, vec![format!("{task_id}:1"), format!("{task_id}:2")]);
}

#[test]
fn stale_snapshot_cannot_shrink_the_stored_transition_history() {
    let dir = tempfile::tempdir().expect("临时目录");
    let repo = open(dir.path());

    let record = sample_record();
    let task_id = record.task_id();
    repo.save(&record).unwrap();
    let entry = record.transitions.last().unwrap().clone();
    repo.append_transition(task_id, &entry).unwrap();
    assert_eq!(repo.transitions(task_id).unwrap().len(), 3);

    // 用一个更早的快照（只有 1 条转换）覆盖写：§6.3 的日志只增不减，
    // payload 里的快照不能抹掉已入库的转换，否则恢复会退回错误的前置状态。
    let mut stale = record.clone();
    stale.transitions.truncate(1);
    repo.save(&stale).unwrap();
    assert_eq!(
        repo.transitions(task_id).unwrap().len(),
        3,
        "旧快照不得缩短库内历史"
    );

    // 库内更长时以库内为准（`authoritative_history`），且按 ordinal 升序返回
    let loaded = repo.load(task_id).unwrap().unwrap();
    assert_eq!(loaded.transitions.len(), 3);
    assert_eq!(loaded.transitions[0].from, TaskState::Created);
    assert_eq!(loaded.transitions[0].to, TaskState::Validating);
    assert_eq!(loaded.transitions[1].from, TaskState::Validating);
    assert_eq!(loaded.transitions[1].to, TaskState::Queued);
    // 第 3 条是显式 append 的重复边：位置不同但内容相同，不得被去重吞掉
    assert_eq!(loaded.transitions[2], loaded.transitions[1]);
}

#[test]
fn unknown_status_labels_are_reported_as_corruption() {
    let dir = tempfile::tempdir().expect("临时目录");
    let storage =
        Storage::open(&WorkspaceLayout::new(dir.path()), &OpenOptions::default()).unwrap();
    let repo = StorageTaskRepository::new(storage.clone());
    let task_id = TaskId::new();

    // 直接放行一行脏数据（绕过仓储写入）。若这里回落成默认状态，恢复入口会以为
    // 任务停在某个合法状态继续派发；必须报损坏。
    let mut row = EntityRow::new("task_transition", format!("{task_id}:0"));
    row.set("task_id", FieldValue::Text(task_id.to_string()));
    row.set("ordinal", FieldValue::Integer(0));
    row.set("from_s", FieldValue::Text("NOT_A_STATE".to_string()));
    row.set("to_s", FieldValue::Text("RUNNING".to_string()));
    row.set("at", FieldValue::Integer(1_700_000_000_000));
    row.set("reason", FieldValue::Text(String::new()));
    row.set("source", FieldValue::Text("USER".to_string()));
    storage.metadata().put(&row).unwrap();

    let error = repo.transitions(task_id).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::CorruptedData, "{error:?}");
}

#[test]
fn empty_state_filter_is_a_false_predicate_rather_than_no_filter() {
    let dir = tempfile::tempdir().expect("临时目录");
    let repo = open(dir.path());
    repo.save(&sample_record()).unwrap();

    // `states: Some([])` 与 `states: None` 语义相反：前者是「筛掉所有」，后者是「不筛」。
    // 退化成本层不过滤会让调用方拿到全量任务，且无人报错。
    let none_states = repo
        .list(&TaskFilter {
            states: Some(Vec::new()),
            workspace_id: None,
            limit: None,
        })
        .unwrap();
    assert!(none_states.is_empty(), "空状态集合必须是恒假谓词");
    assert_eq!(repo.list(&TaskFilter::default()).unwrap().len(), 1);
}

#[test]
fn terminal_status_labels_match_the_domain_definition() {
    // 跨 crate 的双向守护：`preflight` 的活动任务判定靠这份清单，
    // 而依赖方向禁止 `storage → task`（JPA-09-003 §5.3），所以只能在这里对齐。
    // 领域侧新增终态却不改清单 → 迁移守卫会把已终结任务算成活动任务而永久拒绝迁移；
    // 清单多写终态 → 正在写的任务被放行迁移。
    let mut domain: Vec<&str> = TaskState::ALL
        .iter()
        .copied()
        .filter(|state| state.is_terminal())
        .map(TaskState::label)
        .collect();
    let mut storage = jpa_storage::TERMINAL_TASK_STATUSES.to_vec();
    domain.sort_unstable();
    storage.sort_unstable();
    assert_eq!(
        storage, domain,
        "storage 的终态清单与 jpa-task 的 is_terminal() 不一致"
    );
    assert_eq!(domain.len(), 4, "JPA-07-006 §6.1 定义了四个终态");
}

/// P1 的独立任务库必须被显式导入，否则合库后启动恢复扫到零个任务。
#[test]
fn legacy_task_database_is_imported_into_the_workspace() {
    let dir = tempfile::tempdir().expect("临时目录");
    let legacy_path = dir.path().join("tasks.sqlite3");
    let record = sample_record();
    let task_id = record.task_id();
    {
        let legacy = SqliteTaskRepository::open(&legacy_path).unwrap();
        legacy.save(&record).unwrap();
        legacy
            .save_checkpoint(&checkpoint(task_id, "已解析 3/10", 1_700_000_000_000))
            .unwrap();
        legacy.record_execution(&execution(task_id, 1)).unwrap();
    }

    let repo = open(dir.path());
    let report = import_legacy_tasks(&legacy_path, &repo)
        .unwrap()
        .expect("遗留库存在时必须返回导入报告");
    assert_eq!(
        report,
        LegacyImport {
            scanned: 1,
            imported: 1,
            skipped: 0
        }
    );

    let loaded = repo.load(task_id).unwrap().expect("导入后必须读回任务");
    assert_eq!(loaded.definition.name, "解析 JFR");
    assert_eq!(
        repo.transitions(task_id).unwrap().len(),
        2,
        "转换历史一并搬过来"
    );
    assert_eq!(
        repo.latest_checkpoint(task_id).unwrap().unwrap().stage,
        "已解析 3/10"
    );
    assert_eq!(repo.executions(task_id).unwrap().len(), 1);
    assert_eq!(
        repo.unfinished().unwrap().len(),
        1,
        "§18.3 的恢复入口必须扫到导入的任务"
    );

    // 幂等：再导一次只跳过不搬动，否则转换历史会被复制一份
    let again = import_legacy_tasks(&legacy_path, &repo).unwrap().unwrap();
    assert_eq!(
        again,
        LegacyImport {
            scanned: 1,
            imported: 0,
            skipped: 1
        }
    );
    assert_eq!(repo.count().unwrap(), 1);
    assert_eq!(repo.transitions(task_id).unwrap().len(), 2);

    // 新用户没有遗留库：返回 None，装配处不必为「文件不存在」再写一层特判
    assert_eq!(
        import_legacy_tasks(&dir.path().join("nope.sqlite3"), &repo).unwrap(),
        None
    );
}

/// 构造一条执行记录。
fn execution(task_id: TaskId, attempt: u32) -> TaskExecution {
    TaskExecution {
        id: 0,
        task_id,
        worker_type: "CPU_POOL".to_string(),
        attempt,
        started_at: Timestamp::from_unix_millis(1_700_000_000_000),
        ended_at: None,
        exit_status: "RUNNING".to_string(),
    }
}

/// 构造一条检查点（同毫秒并列用例需要固定时刻）。
fn checkpoint(task_id: TaskId, stage: &str, millis: i64) -> TaskCheckpoint {
    TaskCheckpoint {
        id: 0,
        task_id,
        stage: stage.to_string(),
        partition_id: Some("segment-1".to_string()),
        checkpoint_data: format!(r#"{{"stage":"{stage}"}}"#),
        created_at: Timestamp::from_unix_millis(millis),
    }
}
