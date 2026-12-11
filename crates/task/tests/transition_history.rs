//! 转换历史落库回归（JPA-07-006 §6.3）。
//!
//! 钉住三个曾经的失败点：
//! 1. 用更短的旧快照覆盖落盘记录，不得把已入库的转换抹掉；
//! 2. 转换的身份是「序号」而不是「库行数」——曾经按行数切片补尾，一旦表行数与
//!    记录历史错位（本文件第 1 条那种覆盖），就会整条跳过中间的 `INTERRUPTED`，
//!    恢复链路的痕迹静默消失；
//! 3. 首轮遗留库没有 `ordinal` 列，打开时必须补列 + 按写入顺序回填编号，
//!    否则唯一索引建不起来、对账也无从对齐。

use std::sync::Arc;

use jpa_kernel::{TaskId, Timestamp, WorkspaceId};
use jpa_task::{
    InMemoryTaskRepository, OperationSource, TaskDefinition, TaskRecord, TaskRepository, TaskState,
    TaskType,
};

/// 造一条按给定状态边推进的记录。返回的记录带的是**新任务身份**，
/// 需要复用既有身份时用 [`retag`] 改写。
fn record_with(edges: &[(TaskState, &str)]) -> TaskRecord {
    let definition = TaskDefinition::new(TaskType::Parsing, "转换历史回归");
    let task_id = definition.task_id;
    let context = jpa_task::TaskContext::new(task_id, WorkspaceId::new());
    let mut record = TaskRecord::new(definition, context);
    for (target, reason) in edges {
        record
            .transition_to(*target, *reason, OperationSource::System, None)
            .expect("状态边必须合法");
    }
    record
}

/// 把记录改写为既有任务身份。
fn retag(mut record: TaskRecord, task_id: TaskId) -> TaskRecord {
    record.definition.task_id = task_id;
    record.context.task_id = task_id;
    record
}

/// 真实的中断-恢复链路：`QUEUED/SCHEDULED/RUNNING` 各出现两次，
/// 用来证明「重复的边」不会被当成重复行丢掉（身份是序号，不是内容）。
const CHAIN: [(TaskState, &str); 10] = [
    (TaskState::Validating, "校验"),
    (TaskState::Queued, "入队"),
    (TaskState::Scheduled, "派发"),
    (TaskState::Running, "执行"),
    (TaskState::Interrupted, "进程重启，标记为非预期中断"),
    (TaskState::Recoverable, "进入恢复判定"),
    (TaskState::Queued, "恢复后重新入队"),
    (TaskState::Scheduled, "派发"),
    (TaskState::Running, "开始执行"),
    (TaskState::Completed, "重跑完成"),
];
fn labels(entries: &[jpa_task::TransitionRecord]) -> Vec<&'static str> {
    entries.iter().map(|entry| entry.to.label()).collect()
}

fn assert_full_chain(entries: &[jpa_task::TransitionRecord]) {
    let got = labels(entries);
    let want: Vec<&'static str> = CHAIN.iter().map(|(state, _)| state.label()).collect();
    assert_eq!(got, want, "十条受控转换必须一条不少、顺序不变");
}

/// 第 1 + 2 条：旧快照覆盖 + 中间态丢失，两种仓储都必须挡住。
fn exercise_stale_snapshot(repo: &dyn TaskRepository) {
    let full = record_with(&CHAIN);
    let task_id = full.task_id();
    repo.save(&full).unwrap();
    assert_full_chain(&repo.transitions(task_id).unwrap());

    // 只落前 4 条的旧快照（模拟另一线程持有更早的 clone 后写回）
    let stale = retag(record_with(&CHAIN[..4]), task_id);
    repo.save(&stale).unwrap();

    let stored = repo.transitions(task_id).unwrap();
    assert_full_chain(&stored);
    assert!(
        stored
            .iter()
            .any(|entry| entry.to == TaskState::Interrupted),
        "旧快照落盘后 INTERRUPTED 仍在历史里（§6.3 可回查）"
    );

    // 读回来的记录同样不得被截短
    let loaded = repo.load(task_id).unwrap().expect("记录必须存在");
    assert_full_chain(&loaded.transitions);
}

#[test]
fn in_memory_history_survives_a_stale_snapshot() {
    exercise_stale_snapshot(&InMemoryTaskRepository::new());
}

#[test]
fn history_does_not_shrink_when_a_stale_snapshot_is_saved() {
    // 只增不减的最坏情形：库里已有 7 条，落盘的记录一条都没有
    let repo = InMemoryTaskRepository::new();
    let full = record_with(&CHAIN);
    let task_id = full.task_id();
    repo.save(&full).unwrap();
    let empty = retag(record_with(&[]), task_id);
    repo.save(&empty).unwrap();
    assert_eq!(
        repo.transitions(task_id).unwrap().len(),
        CHAIN.len(),
        "转换历史表不得被更短的快照回退"
    );
}

#[test]
fn repeated_saves_do_not_duplicate_transition_rows() {
    let repo = InMemoryTaskRepository::new();
    let record = record_with(&CHAIN);
    let task_id = record.task_id();
    for _ in 0..5 {
        repo.save(&record).unwrap();
    }
    assert_eq!(
        repo.transitions(task_id).unwrap().len(),
        CHAIN.len(),
        "同一记录重复落盘必须幂等（序号是身份）"
    );
}

#[cfg(feature = "sqlite")]
#[test]
fn sqlite_history_survives_a_stale_snapshot() {
    let repo = jpa_task::SqliteTaskRepository::open_in_memory().unwrap();
    exercise_stale_snapshot(&repo);
    assert_eq!(
        repo.row_count("task_transition").unwrap(),
        CHAIN.len() as i64
    );
}

/// 并发落盘：两个线程各持同一任务的不同快照，历史仍须完整且不重复。
#[cfg(feature = "sqlite")]
#[test]
fn concurrent_saves_keep_one_contiguous_history() {
    let repo = Arc::new(jpa_task::SqliteTaskRepository::open_in_memory().unwrap());
    let full = record_with(&CHAIN);
    let task_id = full.task_id();
    repo.save(&full).unwrap();

    let mut threads = Vec::new();
    for count in [1usize, 3, 5, 7, 2, 6, 4] {
        let repo = Arc::clone(&repo);
        let record = retag(record_with(&CHAIN[..count]), task_id);
        threads.push(std::thread::spawn(move || {
            for _ in 0..4 {
                repo.save(&record).unwrap();
            }
        }));
    }
    for thread in threads {
        thread.join().expect("落盘线程不得 panic");
    }

    let stored = repo.transitions(task_id).unwrap();
    assert_full_chain(&stored);
    assert_eq!(
        repo.row_count("task_transition").unwrap(),
        CHAIN.len() as i64,
        "并发写既不得丢行也不得写重"
    );
}

/// 首轮遗留库：`task_transition` 没有 `ordinal` 列，打开时必须迁移。
#[cfg(feature = "sqlite")]
#[test]
fn legacy_transition_table_gets_ordinals_backfilled() {
    let dir = tempfile::tempdir().expect("临时目录必须可建");
    let path = dir.path().join("legacy-task.db");
    let seed = retag(record_with(&[]), TaskId::new());
    let task_id = seed.task_id();
    {
        let conn = rusqlite::Connection::open(&path).expect("遗留库必须可建");
        conn.execute_batch(
            r#"CREATE TABLE task (
                   id TEXT PRIMARY KEY, workspace_id TEXT, parent_task_id TEXT,
                   task_type TEXT, execution_class TEXT, priority TEXT,
                   status TEXT, progress TEXT, created_at INTEGER,
                   started_at INTEGER, completed_at INTEGER, payload TEXT);
               CREATE TABLE task_transition (
                   id INTEGER PRIMARY KEY AUTOINCREMENT,
                   task_id TEXT NOT NULL, from_s TEXT NOT NULL, to_s TEXT NOT NULL,
                   at INTEGER NOT NULL, reason TEXT NOT NULL, source TEXT NOT NULL,
                   error TEXT);"#,
        )
        .unwrap();
        let edges = [
            (TaskState::Created, TaskState::Validating),
            (TaskState::Validating, TaskState::Queued),
            (TaskState::Queued, TaskState::Scheduled),
            (TaskState::Scheduled, TaskState::Running),
            (TaskState::Running, TaskState::Interrupted),
        ];
        for (from, to) in edges {
            conn.execute(
                r#"INSERT INTO task_transition (task_id, from_s, to_s, at, reason, source, error)
                   VALUES (?1,?2,?3,?4,'遗留行','SYSTEM',NULL)"#,
                rusqlite::params![
                    task_id.to_string(),
                    from.label(),
                    to.label(),
                    Timestamp::now().unix_millis().unwrap_or(0)
                ],
            )
            .unwrap();
        }
        drop(conn);
    }

    let repo = jpa_task::SqliteTaskRepository::open(&path).expect("遗留库必须可打开");
    let stored = repo.transitions(task_id).unwrap();
    let migrated = labels(&stored);
    assert_eq!(stored.len(), 5, "遗留行必须原样保留：{migrated:?}");
    assert_eq!(
        migrated,
        vec![
            "VALIDATING",
            "QUEUED",
            "SCHEDULED",
            "RUNNING",
            "INTERRUPTED"
        ],
        "回填的序号必须沿用写入顺序"
    );

    // 续写取下一个空号：既不覆盖遗留行，也不把已有位置写重
    repo.append_transition(task_id, &stored.last().expect("已有遗留行").clone())
        .unwrap();
    let after = repo.transitions(task_id).unwrap();
    assert_eq!(after.len(), 6, "迁移后的续写必须落在新序号上");
    repo.save(&seed).unwrap();
    assert_eq!(
        repo.transitions(task_id).unwrap().len(),
        6,
        "空历史记录的落盘不得回退或删除既有转换"
    );
}
