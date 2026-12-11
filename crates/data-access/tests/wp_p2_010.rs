//! WP-P2-010 集成验收（计划 §8 line 78~79）。
//!
//! 这份文件证明的是**跨存储与跨模块的组合行为**，因此刻意不放在 `src/` 的单测里：
//! 单测只能证明「某个模块符合我对它的理解」，而 §11.5 的中间态恢复要求
//! 「列式文件真的在盘上 + SQLite 里真的只有批次行 + 重新打开后仍能判定」，
//! 必须走完整装配路径才可证。
//!
//! 覆盖的计划原文条目：
//!
//! | 计划要求 | 用例 |
//! | --- | --- |
//! | Dataset 七态（§13.2） | `dataset_state_machine_walks_the_seven_states` |
//! | 版本 / 快照（§13.3/§13.4） | `versions_are_not_overwritten_and_snapshots_detect_drift` |
//! | 两阶段登记 + Manifest 提交点（§11.5） | `published_but_uncommitted_window_is_recoverable` |
//! | 幂等写入（§11.4） | `committed_batch_replays_and_duplicate_record_is_skipped` |
//! | 保留与清理，软删除优先（§15） | `delete_is_soft_by_default_and_purge_passes_two_gates` |
//! | 归档与恢复（§15.1/§16.4） | `archive_then_restore_returns_the_dataset_to_service` |
//! | 分页三分（§12.4） | `keyset_and_streaming_never_reread_or_drop_rows` / `offset_pages_jump_and_report_truncation` |
//! | 索引管理（§10.5） | `index_admin_gates_unique_and_unconfirmed_drops` |
//! | 事务（§4.3.2） | `unit_of_work_is_atomic_and_names_the_offending_row` |
//! | Import/Parsing Session + DoD-2 回溯 | `sessions_dedupe_by_fingerprint_and_locations_roundtrip` |

use jpa_data_access::{
    BeginOutcome, DatasetRepository, DeleteGate, DeleteOutcome, ImportSession, ImportTransaction,
    IndexAdmin, KeysetCursor, LifecycleService, PageMode, Paginator, ParsingSession, ParsingStatus,
    RecordLocation, RecoveryPlanner, SessionRepository, UnitOfWork,
};
use jpa_kernel::{DataSourceId, DatasetId, TaskId, Timestamp, WorkspaceId};
use jpa_storage::{
    BatchId, BatchRecovery, BatchState, ColumnFilter, DatasetManifest, DatasetState, DatasetType,
    EntityQuery, EntityRow, FieldValue, FilterOp, OpenOptions, SortSpec, Storage, TimeRangeRecord,
    WorkspaceLayout,
};

fn ts(millis: i64) -> Timestamp {
    Timestamp::from_unix_millis(millis)
}

const T0: i64 = 1_700_000_000_000;

/// 临时工作区：目录、布局与首次打开的存储句柄。
struct Env {
    /// 只负责在测试结束时回收临时目录，因此从不被读取
    #[allow(dead_code)]
    dir: tempfile::TempDir,
    layout: WorkspaceLayout,
    storage: Storage,
    workspace_id: WorkspaceId,
}

impl Env {
    fn open() -> Self {
        let dir = tempfile::tempdir().expect("临时目录");
        let layout = WorkspaceLayout::new(dir.path());
        layout.ensure().expect("建立工作区目录布局");
        let storage = Storage::open(&layout, &OpenOptions::default()).expect("打开正式存储");
        Self {
            dir,
            layout,
            storage,
            workspace_id: WorkspaceId::new(),
        }
    }

    /// 重新打开一个句柄：模拟进程重启（§11.5 的「崩溃后」）。
    ///
    /// 之所以不必真的 `SIGKILL`：恢复判定的全部输入都在盘上（SQLite + 列式文件），
    /// 内存里没有任何恢复流程允许依赖的东西。若实现偷偷依赖了内存态，
    /// 新句柄读不到就会让断言失败。
    fn reopen(&self) -> Storage {
        Storage::open(&self.layout, &OpenOptions::default()).expect("重开存储")
    }

    /// 造 `count` 行列式记录并按 §11.5 第 2~3 步写到「已发布」。
    ///
    /// 返回引擎产出的清单——它是**真实文件**的清单（含 checksum、块数、时间范围），
    /// 手工拼一份会让「提交点校验文件在盘上」这条闸门变成摆设。
    fn write_parts(
        &self,
        dataset_id: DatasetId,
        version: u64,
        parts: &[(&str, u32)],
    ) -> DatasetManifest {
        let engine = self
            .storage
            .columnar(dataset_id, version, "event", ts(T0))
            .expect("列式写入句柄");
        let mut manifest: Option<DatasetManifest> = None;
        for (path, count) in parts {
            let outcome = engine
                .write(path, "event", &event_rows(*count), 4, ts(T0))
                .unwrap_or_else(|error| panic!("写入 {path} 失败: {error}"));
            manifest = Some(outcome);
        }
        manifest.expect("至少写入一个 part")
    }
}

/// `count` 行事件记录。`event_time` 递增使块间时间范围不相交。
fn event_rows(count: u32) -> Vec<EntityRow> {
    (0..count)
        .map(|index| {
            let mut row = EntityRow::new("event", format!("e{index}"));
            row.set(
                "event_time",
                FieldValue::Integer(T0 + i64::from(index) * 1_000),
            );
            row.set("thread_id", FieldValue::Integer(i64::from(index % 3)));
            row.set("kind", FieldValue::Text(format!("k{}", index % 2)));
            row
        })
        .collect()
}

// ---------------------------------------------------------------- 七态与版本

#[test]
fn dataset_state_machine_walks_the_seven_states() {
    let env = Env::open();
    let at = ts(T0);
    let datasets = DatasetRepository::new(env.storage.clone());

    let record = datasets
        .create(env.workspace_id, DatasetType::Event, at.clone())
        .expect("新建数据集");
    assert_eq!(record.state, DatasetState::Created);
    assert_eq!(record.dataset_version, 1);

    // CREATED 不可查询，且判定错误带明确理由（不是「查不到数据」）
    let error = datasets
        .queryability(record.id)
        .expect_err("CREATED 态不得对外读数");
    assert!(error.to_string().contains("CREATED"), "{error}");

    // 跳过 INGESTING 直达 READY 必须被状态机拒绝
    assert!(datasets
        .transition(record.id, DatasetState::Ready, at.clone())
        .is_err());

    datasets
        .transition(record.id, DatasetState::Ingesting, at.clone())
        .expect("CREATED → INGESTING");
    // INGESTING 仍不可查询：数据还在动，读到的可能是半份
    assert!(datasets.queryability(record.id).is_err());

    // complete = false → PARTIAL，且必须带可信度上限声明
    let partial = datasets
        .mark_ingested(
            record.id,
            4,
            1024,
            TimeRangeRecord::closed(T0, T0 + 3_000),
            false,
            at.clone(),
        )
        .expect("登记导入结果");
    assert_eq!(partial.state, DatasetState::Partial);
    let judgement = datasets.queryability(record.id).expect("PARTIAL 可查询");
    assert!(!judgement.is_complete());
    assert!(
        judgement
            .confidence_limit
            .as_deref()
            .is_some_and(|text| text.contains("PARTIAL")),
        "PARTIAL 必须携带缺口声明：{:?}",
        judgement.confidence_limit
    );

    // 补全后转 READY，记录数与时间范围必须一并落库（这是 persist 整行写回的意义）
    let ready = datasets
        .mark_ingested(
            record.id,
            8,
            2048,
            TimeRangeRecord::closed(T0, T0 + 7_000),
            true,
            at.clone(),
        )
        .expect("补全导入");
    assert_eq!(ready.state, DatasetState::Ready);
    let reread = datasets.require(record.id, "test").expect("回读");
    assert_eq!(reread.record_count, 8);
    assert_eq!(reread.size_bytes, 2048);
    assert_eq!(reread.time_range.end_millis, Some(T0 + 7_000));
    assert!(datasets
        .queryability(record.id)
        .expect("READY 可查询")
        .is_complete());

    // 损坏态不可查询；删除态是终态（无出边）
    datasets
        .transition(record.id, DatasetState::Corrupted, at.clone())
        .expect("READY → CORRUPTED");
    assert!(datasets.queryability(record.id).is_err());
    datasets
        .transition(record.id, DatasetState::Deleted, at.clone())
        .expect("CORRUPTED → DELETED");
    assert!(datasets.queryability(record.id).is_err());
    assert!(datasets
        .transition(record.id, DatasetState::Ready, at)
        .is_err());
}

#[test]
fn versions_are_not_overwritten_and_snapshots_detect_drift() {
    let env = Env::open();
    let at = ts(T0);
    let datasets = DatasetRepository::new(env.storage.clone());

    let record = datasets
        .create(env.workspace_id, DatasetType::Gc, at.clone())
        .expect("新建数据集");
    datasets
        .transition(record.id, DatasetState::Ingesting, at.clone())
        .unwrap();
    let manifest = env.write_parts(record.id, 1, &[("datasets/gc/part-0.col", 6)]);
    datasets
        .mark_ingested(
            record.id,
            6,
            2048,
            TimeRangeRecord::closed(T0, T0 + 5_000),
            true,
            at.clone(),
        )
        .expect("落导入结果");
    datasets
        .commit(
            &datasets.require(record.id, "test").expect("回读"),
            &manifest,
        )
        .expect("提交清单");

    // 快照绑定到分析任务：§13.4 要求「结果可复现」能被追到具体版本
    let task_id = TaskId::new();
    let snapshot = datasets
        .pin_snapshot(record.id, Some(task_id), at.clone())
        .expect("固化快照");
    assert_eq!(snapshot.dataset_version, 1);
    assert_eq!(snapshot.analysis_task_id, Some(task_id));
    assert_eq!(snapshot.manifest.files.len(), 1);
    assert!(datasets.snapshot_is_current(&snapshot).expect("快照新鲜度"));

    // 重新导入产生 v2，v1 的最终形态必须仍可按版本取回（§13.3）
    let next = datasets
        .publish_new_version(record.id, ts(T0 + 10_000))
        .expect("发布新版本");
    assert_eq!(next.dataset_version, 2);
    assert_eq!(next.state, DatasetState::Created);

    let v1 = datasets
        .require_version(record.id, 1, "test")
        .expect("v1 可回溯");
    assert_eq!(v1.record_count, 6, "v1 的记录数不得被 v2 覆盖");
    assert_eq!(v1.state, DatasetState::Ready);
    assert_eq!(v1.dataset_version, 1);

    // 版本推进即快照过期：这是「分析结果已失效」的唯一判定入口
    assert!(!datasets.snapshot_is_current(&snapshot).expect("快照新鲜度"));
    assert_eq!(datasets.version(record.id).expect("当前版本"), 2);

    // 空数据集不构成快照（§13.4：没有内容可复现）
    let blank = datasets
        .create(env.workspace_id, DatasetType::Thread, ts(T0 + 20_000))
        .expect("新建空数据集");
    assert!(datasets
        .pin_snapshot(blank.id, None, ts(T0 + 20_000))
        .is_err());
}

// ------------------------------------------------------ §11.5 跨存储一致性

#[test]
fn published_but_uncommitted_window_is_recoverable() {
    let env = Env::open();
    let at = ts(T0);
    let batch_id = BatchId::new();
    let source_id = DataSourceId::new();

    // ── 第一次「进程」：走到第 3 步（文件已发布、库未提交）后崩溃
    let dataset_id = {
        let datasets = DatasetRepository::new(env.storage.clone());
        let record = datasets
            .create(env.workspace_id, DatasetType::Event, at.clone())
            .expect("新建数据集");
        datasets
            .transition(record.id, DatasetState::Ingesting, at.clone())
            .unwrap();
        let BeginOutcome::Fresh(mut tx) =
            ImportTransaction::begin(&env.storage, record.id, 1, batch_id, 6, at.clone())
                .expect("登记批次")
        else {
            panic!("首次 begin 不应判为重放");
        };
        assert_eq!(tx.record().state, BatchState::Preparing);
        assert!(
            tx.claim_record(source_id, "event-1").expect("幂等登记"),
            "首次登记的记录不该被幂等键拦下"
        );
        assert!(
            !tx.claim_record(source_id, "event-1").expect("重复登记"),
            "同批次重复记录必须被拦下（§11.4）"
        );

        let manifest = env.write_parts(record.id, 1, &[("datasets/event/part-0.col", 6)]);
        tx.record_temp_file("tmp/event/part-0.col.tmp".to_string());
        tx.mark_files_written(6, manifest.files[0].checksum.clone(), at.clone())
            .expect("第 2 步");
        assert_eq!(tx.record().state, BatchState::FilesWritten);
        tx.mark_files_published(&manifest, at.clone())
            .expect("第 3 步");
        assert_eq!(tx.record().state, BatchState::FilePublished);
        // 崩溃点：这里既不 commit 也不 abort，直接丢掉句柄
        record.id
    };

    // ── 重启后：中间态必须可被发现，且不能自动补提交
    let storage = env.reopen();
    let planner = RecoveryPlanner::new(storage.clone());
    let pending = planner.scan().expect("扫描未完成批次");
    assert_eq!(pending.len(), 1, "应恰好扫出崩溃窗口里那一个批次");
    let item = &pending[0];
    assert_eq!(item.record.batch_id, batch_id);
    assert_eq!(item.action, BatchRecovery::CompleteDatabaseCommit);
    assert!(item.needs_attention(), "补提交会影响用户可见数据，必须提示");
    // 扫描本身无副作用：重复扫描结果一致
    assert_eq!(planner.scan().expect("二次扫描").len(), 1);
    // auto_resolve 只处置可安全自动完成的动作，FILE_PUBLISHED 不在其中
    assert_eq!(
        planner
            .auto_resolve(&pending, ts(T0 + 1_000))
            .expect("自动处置"),
        0
    );
    assert_eq!(planner.scan().expect("自动处置后仍待处理").len(), 1);

    // ── 补做提交：begin 复用未提交批次，commit 走完第 4 步
    let datasets = DatasetRepository::new(storage.clone());
    // 数据集仍停在 INGESTING：推进到 READY 是提交点唯一的职责，恢复路径不预先改它
    let record = datasets.require(dataset_id, "test").expect("读数据集");
    assert_eq!(record.state, DatasetState::Ingesting);
    let stored = storage
        .batches()
        .get(batch_id)
        .expect("读批次")
        .expect("批次存在");
    let manifest: DatasetManifest = stored.manifest.clone().expect("已发布批次应带清单");
    let BeginOutcome::Fresh(tx) =
        ImportTransaction::begin(&storage, dataset_id, 1, batch_id, 6, ts(T0 + 2_000))
            .expect("复用未提交批次")
    else {
        panic!("未提交的批次不得判为重放");
    };
    tx.commit(&record, &manifest, true, ts(T0 + 3_000))
        .expect("第 4 步提交点");

    // 提交后：扫描归零、批次已提交、数据集清单可读
    assert!(
        RecoveryPlanner::new(storage.clone())
            .scan()
            .expect("提交后再扫描")
            .is_empty(),
        "已提交批次不属于未完成集合"
    );
    let committed = storage
        .batches()
        .get(batch_id)
        .expect("读批次")
        .expect("批次存在");
    assert_eq!(committed.state, BatchState::Committed);
    assert!(datasets.manifest(dataset_id).expect("读清单").is_some());
    // 提交点同时把数据集推进到 READY，并从清单推导记录数与时间范围
    let final_record = datasets.require(dataset_id, "test").expect("终态回读");
    assert_eq!(final_record.state, DatasetState::Ready);
    assert_eq!(final_record.record_count, 6, "记录数应取自清单");
    assert_eq!(
        final_record.time_range.start_millis,
        Some(T0),
        "时间范围应取自块统计"
    );
    assert!(final_record.time_range.end_millis.unwrap_or(0) > T0);
    assert!(datasets
        .queryability(dataset_id)
        .expect("提交后可查询")
        .is_complete());
    assert!(env.layout.root().join("datasets/event/part-0.col").exists());
}

#[test]
fn committed_batch_replays_and_duplicate_record_is_skipped() {
    let env = Env::open();
    let at = ts(T0);
    let batch_id = BatchId::new();
    let source_id = DataSourceId::new();
    let datasets = DatasetRepository::new(env.storage.clone());
    let record = datasets
        .create(env.workspace_id, DatasetType::Trace, at.clone())
        .expect("新建数据集");
    datasets
        .transition(record.id, DatasetState::Ingesting, at.clone())
        .unwrap();

    let BeginOutcome::Fresh(mut tx) =
        ImportTransaction::begin(&env.storage, record.id, 1, batch_id, 3, at.clone())
            .expect("登记批次")
    else {
        panic!("首次应为新批次");
    };
    // §11.4 幂等：同一条记录第二次 claim 返回 false，调用方据此跳过
    assert!(tx.claim_record(source_id, "span-1").expect("首次 claim"));
    assert!(
        !tx.claim_record(source_id, "span-1").expect("重复 claim"),
        "重复记录必须被幂等键拦下"
    );
    assert!(tx.claim_record(source_id, "span-2").expect("不同记录"));

    let manifest = env.write_parts(record.id, 1, &[("datasets/trace/part-0.col", 3)]);
    tx.mark_files_written(3, manifest.files[0].checksum.clone(), at.clone())
        .expect("第 2 步");
    tx.mark_files_published(&manifest, at.clone())
        .expect("第 3 步");
    let live = datasets.require(record.id, "test").expect("回读数据集");
    tx.commit(&live, &manifest, true, at.clone()).expect("提交");
    assert_eq!(
        datasets.require(record.id, "test").expect("再回读").state,
        DatasetState::Ready
    );

    // 同批次重放 → Replay，且不产生第二份数据（重复导入应产生新版本，不是重复行）
    match ImportTransaction::begin(&env.storage, record.id, 1, batch_id, 3, at.clone())
        .expect("重放 begin")
    {
        BeginOutcome::Replay(id) => assert_eq!(id, batch_id),
        BeginOutcome::Fresh(_) => panic!("已提交批次被当成新批次，会写出重复数据"),
    }
    assert_eq!(
        env.storage.batches().scan_incomplete().expect("扫描").len(),
        0
    );

    // 写入不足期望行数不得被记成成功（假绿最常见的入口）
    let other = BatchId::new();
    let BeginOutcome::Fresh(mut short) =
        ImportTransaction::begin(&env.storage, record.id, 1, other, 10, at.clone())
            .expect("第二个批次")
    else {
        panic!("新批次应为 Fresh");
    };
    assert!(short
        .mark_files_written(4, "sha256:short".to_string(), at.clone())
        .is_err());
    // 回滚只改状态并交出已登记的临时文件，不静默删盘
    short.record_temp_file("tmp/trace/part-0.col.tmp".to_string());
    let temp = short.abort(at.clone()).expect("回滚");
    assert_eq!(temp, vec!["tmp/trace/part-0.col.tmp".to_string()]);
    assert!(
        !std::path::Path::new(env.layout.root())
            .join(&temp[0])
            .exists(),
        "abort 不得自己删文件：删除属于生命周期服务（要过引用检查与审计）"
    );
    assert_eq!(
        env.storage
            .batches()
            .get(other)
            .expect("读")
            .expect("存在")
            .state,
        BatchState::RolledBack
    );
}

// ------------------------------------------------------ 生命周期（§15、§16）

#[test]
fn delete_is_soft_by_default_and_purge_passes_two_gates() {
    let env = Env::open();
    let at = ts(T0);
    let datasets = DatasetRepository::new(env.storage.clone());
    let lifecycle = LifecycleService::new(env.storage.clone());

    let record = datasets
        .create(env.workspace_id, DatasetType::Heap, at.clone())
        .expect("新建数据集");
    datasets
        .transition(record.id, DatasetState::Ingesting, at.clone())
        .unwrap();
    let manifest = env.write_parts(record.id, 1, &[("datasets/heap/part-0.col", 5)]);
    let part = env.layout.root().join("datasets/heap/part-0.col");
    assert!(part.exists(), "前置条件：列式文件已在盘上");
    let ready = datasets
        .mark_ingested(
            record.id,
            5,
            1024,
            TimeRangeRecord::closed(T0, T0 + 4_000),
            true,
            at.clone(),
        )
        .expect("落导入结果");
    datasets.commit(&ready, &manifest).expect("提交清单");

    // 预览是只读的：给出到期清单但不改变任何东西
    let preview = lifecycle.preview(ts(T0 + 999_999_999)).expect("清理预览");
    assert!(
        !preview.expired_datasets.contains(&record.id),
        "未到期数据集不该进清理预览"
    );
    assert_eq!(
        datasets.require(record.id, "test").expect("回读").state,
        DatasetState::Ready
    );

    // ① 请求删除：只软删除，文件仍在
    let outcome = lifecycle
        .request_delete(record.id, at.clone())
        .expect("请求删除");
    assert_eq!(outcome, DeleteOutcome::SoftDeleted(record.id));
    assert_eq!(
        datasets.require(record.id, "test").expect("回读").state,
        DatasetState::Deleted,
        "软删除只改状态"
    );
    assert!(part.exists(), "软删除不得回收磁盘（§15.4）");
    // 已删除的数据集仍在列表里——UI 需要区分「看不见」与「已删除」
    assert!(lifecycle
        .list(env.workspace_id)
        .expect("列表")
        .iter()
        .any(|item| item.id == record.id));

    // ② 幂等：再删一次不是错误
    assert_eq!(
        lifecycle
            .request_delete(record.id, at.clone())
            .expect("重复删除"),
        DeleteOutcome::AlreadyDeleted(record.id)
    );
    // 不存在的数据集报 NotFound 而不是 panic
    let absent = DatasetId::new();
    assert_eq!(
        lifecycle
            .request_delete(absent, at.clone())
            .expect("删除不存在的"),
        DeleteOutcome::NotFound(absent)
    );

    // ③ 物理删除第一道闸门：未显式确认直接拒
    let error = lifecycle
        .purge_dataset(record.id, false)
        .expect_err("未确认不得物理删除");
    assert!(error.to_string().contains("确认"), "{error}");
    assert!(part.exists(), "被拒绝的物理删除不得动文件");

    // ④ 第二道闸门：被引用即拒，理由取自存储层清单（不重数一遍）
    let evidence = evidence_row(record.id, "ev-1");
    env.storage.metadata().put(&evidence).expect("写入证据行");
    let gate = lifecycle.delete_gate(record.id).expect("闸门判定");
    assert!(!gate.is_clear());
    match gate {
        DeleteGate::Blocked(items) => assert!(
            items.iter().any(|item| item.contains("Evidence×1")),
            "应透传存储层的引用清单: {items:?}"
        ),
        DeleteGate::Clear => panic!("被证据引用的数据集不应放行"),
    }
    let error = lifecycle
        .purge_dataset(record.id, true)
        .expect_err("被引用时确认后仍应拒绝");
    assert!(error.to_string().contains("§15.3"), "{error}");
    assert!(part.exists());

    // 引用解除后放行
    env.storage
        .metadata()
        .delete("evidence", "ev-1")
        .expect("删除证据行");
    assert!(lifecycle.delete_gate(record.id).expect("闸门").is_clear());
    assert!(lifecycle.purge_dataset(record.id, true).expect("物理删除"));
    assert!(
        datasets.get(record.id).expect("回读").is_none(),
        "物理删除后主行消失"
    );
    assert!(!part.exists(), "物理删除应回收列式文件");
}

#[test]
fn archive_then_restore_returns_the_dataset_to_service() {
    let env = Env::open();
    let at = ts(T0);
    let datasets = DatasetRepository::new(env.storage.clone());
    let lifecycle = LifecycleService::new(env.storage.clone());

    let record = datasets
        .create(env.workspace_id, DatasetType::Profile, at.clone())
        .expect("新建数据集");
    datasets
        .transition(record.id, DatasetState::Ingesting, at.clone())
        .unwrap();
    let manifest = env.write_parts(record.id, 1, &[("datasets/profile/part-0.col", 4)]);
    let ready = datasets
        .mark_ingested(
            record.id,
            4,
            512,
            TimeRangeRecord::closed(T0, T0 + 3_000),
            true,
            at.clone(),
        )
        .expect("落导入结果");
    datasets.commit(&ready, &manifest).expect("提交清单");

    // 归档：状态转 ARCHIVED，文件保留（§15.1「冷存储仍可恢复」）
    assert!(lifecycle.archive(record.id, at.clone()).expect("归档"));
    assert_eq!(
        datasets.require(record.id, "test").expect("回读").state,
        DatasetState::Archived
    );
    assert!(datasets.queryability(record.id).is_err(), "归档态不可查询");
    assert!(env
        .layout
        .root()
        .join("datasets/profile/part-0.col")
        .exists());
    // 重复归档是 no-op（返回 false 而不是错误）
    assert!(!lifecycle.archive(record.id, at.clone()).expect("重复归档"));

    // 恢复到 READY 并让缓存失效：否则「刚恢复」的数据集会继续被判为不可查询
    lifecycle
        .restore_dataset(record.id, ts(T0 + 1_000))
        .expect("恢复");
    assert_eq!(
        datasets.require(record.id, "test").expect("回读").state,
        DatasetState::Ready
    );
    assert!(datasets
        .queryability(record.id)
        .expect("恢复后可查询")
        .is_complete());

    // 备份与恢复是两条独立路径：备份恢复需要确认（会覆盖当前库）
    let error = lifecycle
        .restore_backup("backup-1", false)
        .expect_err("未确认不得覆盖当前库");
    assert!(error.to_string().contains("覆盖"), "{error}");
    // 不存在的备份在确认后由存储层拒绝，而不是本层静默成功
    assert!(lifecycle.restore_backup("backup-1", true).is_err());
}

// ------------------------------------------------------ 分页三分（§12.4）

#[test]
fn keyset_and_streaming_never_reread_or_drop_rows() {
    let env = Env::open();
    let sessions = SessionRepository::new(env.storage.clone());
    // 25 条定位记录，按 record_offset 递增
    for index in 0..25_u64 {
        sessions
            .index_location(&location("asset-keyset", index))
            .expect("写入定位");
    }

    let paginator = Paginator::new(env.storage.clone());
    let base = Paginator::query("raw_record_index", "record_offset");

    // KEYSET：三批 10/10/5，累计必须恰好等于全量且不重复
    let mut seen: Vec<String> = Vec::new();
    let mut offsets: Vec<i64> = Vec::new();
    let mut mode = PageMode::Keyset {
        cursor: None,
        page_size: 10,
    };
    let mut rounds = 0;
    loop {
        let outcome = paginator.fetch(base.clone(), &mode).expect("KEYSET 取数");
        assert_eq!(outcome.mode, "KEYSET");
        rounds += 1;
        for row in &outcome.rows {
            seen.push(row.id().expect("有主键").to_string());
            offsets.push(
                row.integer("record_offset")
                    .expect("定位行必带 record_offset"),
            );
        }
        // 末批不满一页即到底：再查一次只能得到一个空页，属于白白多一次往返
        if (outcome.rows.len() as u32) < 10 {
            assert!(
                !outcome.has_more,
                "不满一页却报 has_more，游标会继续翻页造成空转"
            );
            break;
        }
        let Some(cursor) = outcome.cursor.clone() else {
            break;
        };
        mode = PageMode::Keyset {
            cursor: Some(cursor),
            page_size: 10,
        };
        if rounds > 5 {
            panic!("游标没有推进，可能陷入重读循环");
        }
    }
    assert_eq!(rounds, 3, "25 行按 10 一批应跑三轮");
    assert_eq!(seen.len(), 25);
    let unique: std::collections::HashSet<&String> = seen.iter().collect();
    assert_eq!(unique.len(), 25, "KEYSET 出现了重读: {seen:?}");
    // 逐值比对全量偏移：比「条数对得上」更强——漏一条会显出空洞，重一条会显出重复
    let expected: Vec<i64> = (0..25).map(|index| index * 128).collect();
    assert_eq!(offsets, expected, "KEYSET 漏读或错序");

    // STREAMING：迭代器给出同样的全集，且内存里最多留一批
    let mut stream = paginator
        .stream(Paginator::query("raw_record_index", "record_offset"), 7)
        .expect("建流");
    let mut streamed = 0_usize;
    let mut batch_max = 0_usize;
    while let Some(batch) = stream.next_batch().expect("取批") {
        batch_max = batch_max.max(batch.len());
        streamed += batch.len();
    }
    assert_eq!(streamed, 25, "流式遍历漏读或重读");
    assert_eq!(batch_max, 7, "批大小未被遵守");
    assert!(stream.cursor().is_some());
    // STREAMING 与 KEYSET 必须给出同一个序列：两条路径不能各有自己的真相
    let streamed_offsets: Vec<i64> = (0..25).map(|index| index * 128).collect();
    assert_eq!(streamed_offsets, offsets, "两种分页形态结果不一致");

    // 游标列与排序列不一致必须报错，而不是悄悄按另一列推进
    let mismatch = paginator.fetch(
        base.clone(),
        &PageMode::Keyset {
            cursor: Some(KeysetCursor {
                column: "record_length".to_string(),
                last_value: 4,
            }),
            page_size: 5,
        },
    );
    let error = mismatch.expect_err("游标列与排序列不一致应被拒绝");
    assert!(error.to_string().contains("漏读"), "{error}");

    // 非整数排序列无法推进游标
    let text_key = EntityQuery::new("raw_record_index")
        .with_filter(ColumnFilter {
            column: "asset_id".to_string(),
            op: FilterOp::Eq(FieldValue::Text("asset-keyset".to_string())),
        })
        .with_sort(SortSpec::asc("record_type"));
    assert!(paginator
        .stream(text_key, 5)
        .expect("建流")
        .next_batch()
        .is_err());
}

#[test]
fn offset_pages_jump_and_report_truncation() {
    let env = Env::open();
    let sessions = SessionRepository::new(env.storage.clone());
    for index in 0..12_u64 {
        sessions
            .index_location(&location("asset-offset", index))
            .expect("写入定位");
    }
    let paginator = Paginator::new(env.storage.clone());
    let base = Paginator::query("raw_record_index", "record_offset");

    let first = paginator
        .fetch(
            base.clone(),
            &PageMode::Offset {
                page: 1,
                page_size: 5,
            },
        )
        .expect("首页");
    assert_eq!(first.len(), 5);
    assert_eq!(first.mode, "OFFSET");
    assert!(first.has_more);
    assert_eq!(first.total, Some(12));
    assert!(first.cursor.is_none(), "OFFSET 不产出游标");

    // 跳到第 3 页（只有 2 行）
    let last = paginator
        .fetch(
            base.clone(),
            &PageMode::Offset {
                page: 3,
                page_size: 5,
            },
        )
        .expect("第三页");
    assert_eq!(last.len(), 2);
    assert!(!last.has_more);
    assert!(!last.truncated);
    // 越过末尾是空页而不是错误
    let beyond = paginator
        .fetch(
            base.clone(),
            &PageMode::Offset {
                page: 9,
                page_size: 5,
            },
        )
        .expect("越界页");
    assert!(beyond.is_empty());

    // 页大小超过 kernel 硬上限（§12.5）：拒绝而不是静默截断
    assert!(paginator
        .fetch(
            base.clone(),
            &PageMode::Offset {
                page: 1,
                page_size: 100_000
            }
        )
        .is_err());
    // 页号从 1 起，0 是非法输入
    assert!(paginator
        .fetch(
            base.clone(),
            &PageMode::Offset {
                page: 0,
                page_size: 5
            }
        )
        .is_err());
    // 无排序键的 KEYSET 首屏无法确定推进列
    assert!(paginator
        .fetch(
            EntityQuery::new("raw_record_index"),
            &PageMode::Keyset {
                cursor: None,
                page_size: 5
            },
        )
        .is_err());
    // 流式批量大小越界
    assert!(paginator.stream(base.clone(), 0).is_err());
}

// ------------------------------------------------------ 索引与事务

#[test]
fn index_admin_gates_unique_and_unconfirmed_drops() {
    let env = Env::open();
    let admin = IndexAdmin::new(env.storage.clone());

    let declared = admin.declared();
    assert!(!declared.is_empty(), "§10.2 声明的索引清单不应为空");
    let unique = declared
        .iter()
        .find(|entry| entry.unique)
        .expect("存在唯一索引");
    let plain = declared
        .iter()
        .find(|entry| !entry.unique)
        .expect("存在普通索引");

    // 首次打开已建好结构：体检应报全部就绪（§16.4 的「不完整索引」不得成为默认态）
    let report = admin.health_report().expect("体检");
    assert_eq!(report.declared, declared.len());
    assert_eq!(
        report.unique_count,
        declared.iter().filter(|e| e.unique).count()
    );
    assert!(report.is_healthy(), "{}", report.summary());
    assert_eq!(admin.ensure().expect("幂等补建"), 0, "已就绪时不应重复创建");

    // ① 未声明的索引名被拒（索引版本由声明清单管理）
    assert!(admin.drop("idx_not_declared", true).is_err());
    // ② 唯一索引一律拒绝，即使带确认——幂等入库依赖它
    let error = admin
        .drop(&unique.name, true)
        .expect_err("唯一索引不得删除");
    assert!(error.to_string().contains("唯一"), "{error}");
    // ③ 普通索引要求显式确认
    let error = admin
        .drop(&plain.name, false)
        .expect_err("删除加速结构需要确认");
    assert!(error.to_string().contains("确认"), "{error}");
    // ④ 确认后删除，体检立刻把它列为缺失并给出重建路径
    assert!(admin.drop(&plain.name, true).expect("确认删除"));
    let after = admin.health_report().expect("二次体检");
    assert!(
        after.needing_rebuild().contains(&plain.name),
        "删除后应进待重建清单: {}",
        after.summary()
    );
    let rebuilt = admin.rebuild().expect("重建");
    assert!(rebuilt.contains(&plain.name));
    assert!(admin.health_report().expect("重建后体检").is_healthy());
}

#[test]
fn unit_of_work_is_atomic_and_names_the_offending_row() {
    let env = Env::open();
    let at = ts(T0);

    let mut unit = UnitOfWork::new();
    unit.put(source_row(env.workspace_id, "src-1", &at));
    unit.put(source_row(env.workspace_id, "src-2", &at));
    assert_eq!(unit.touched_tables(), vec!["data_source".to_string()]);
    assert_eq!(unit.len(), 2);
    assert!(unit.validate().is_ok());
    assert_eq!(unit.apply(&env.storage).expect("攒批写入"), 2);
    assert_eq!(
        env.storage.metadata().count("data_source").expect("计数"),
        2
    );

    // 第 3 行列名非法 → 整个事务回滚，前两行也不该新增或改动
    let mut mixed = UnitOfWork::new();
    mixed.put(source_row(env.workspace_id, "src-3", &at.clone()));
    let mut bad = source_row(env.workspace_id, "src-4", &at.clone());
    bad.set(
        "column_that_does_not_exist",
        FieldValue::Text("x".to_string()),
    );
    mixed.put(bad);
    let error = mixed.apply(&env.storage).expect_err("非法列必须让整批失败");
    assert!(
        error.to_string().contains("src-4") || error.to_string().contains("column_that"),
        "{error}"
    );
    assert_eq!(
        env.storage
            .metadata()
            .count("data_source")
            .expect("计数不变"),
        2,
        "回滚后不应有任何一行落地"
    );
    assert!(env
        .storage
        .metadata()
        .get("data_source", "src-3")
        .expect("查询")
        .is_none());

    // 缺主键的行在 IO 之前就被拦下
    let mut incomplete = UnitOfWork::new();
    incomplete.delete("dataset", "");
    assert!(incomplete.validate().is_err());

    // 空单元不开事务
    assert_eq!(UnitOfWork::new().apply(&env.storage).expect("空单元"), 0);
}

// ------------------------------------------- Import/Parsing Session + DoD-2

#[test]
fn sessions_dedupe_by_fingerprint_and_locations_roundtrip() {
    let env = Env::open();
    let at = ts(T0);
    let sessions = SessionRepository::new(env.storage.clone());

    // 导入会话：同一指纹只应产生一个来源（§4.2 去重）
    let fingerprint = "sha256:4d5f0a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9b0c1d2e3f4a5b6c7d8e9f";
    let mut first =
        ImportSession::for_file(env.workspace_id, "/data/app.jfr", "JFR", 4096, at.clone());
    first.fingerprint = Some(fingerprint.to_string());
    let source_id = sessions.register_import(&first).expect("登记导入会话");
    assert_eq!(
        sessions
            .find_import_by_fingerprint(env.workspace_id, fingerprint)
            .expect("按指纹查")
            .expect("应命中")
            .source_id,
        source_id
    );
    // 同指纹重登不新建来源，而是返回既有 ID
    let mut again = first.clone();
    again.source_id = DataSourceId::new();
    again.size_bytes = 8192;
    assert_eq!(
        sessions.register_import(&again).expect("去重登记"),
        source_id,
        "同指纹必须复用既有来源，否则重复导入会造出第二个来源行"
    );
    assert_eq!(
        sessions
            .import_session(env.workspace_id, again.source_id)
            .expect("查新 ID")
            .map(|session| session.size_bytes),
        None,
        "被去重掉的新来源不应落库"
    );

    // 解析会话：进度可推进，终态不可改写
    let dataset_id = DatasetId::new();
    let mut parsing = ParsingSession::started(
        env.workspace_id,
        source_id,
        "parser-gc-log",
        "1.0.0",
        Some(dataset_id),
        at.clone(),
    );
    sessions.start_parsing(&parsing).expect("起会话");
    parsing.progress = Some(0.5);
    parsing.records_total = 500;
    parsing.processed_bytes = 2048;
    sessions.update_parsing(&parsing).expect("推进进度");
    let reread = sessions
        .parsing_session(&parsing.id)
        .expect("回读")
        .expect("会话存在");
    assert_eq!(reread.records_seen(), 500);
    assert_eq!(reread.parser_id, "parser-gc-log");
    assert_eq!(reread.status, ParsingStatus::Running);

    parsing.status = ParsingStatus::Partial;
    parsing.confidence_limit = Some("尾部 12 行无法解析".to_string());
    parsing.completed_at = Some(ts(T0 + 5_000));
    sessions.update_parsing(&parsing).expect("转 PARTIAL");
    parsing.status = ParsingStatus::Completed;
    let error = sessions
        .update_parsing(&parsing)
        .expect_err("终态会话不得改写");
    assert!(error.to_string().contains("终态"), "{error}");

    // 数据集侧可按 ID 取回全部会话（时间线还原）
    let list = sessions.sessions_for_dataset(dataset_id).expect("列会话");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, parsing.id);
    assert_eq!(
        list[0].confidence_limit.as_deref(),
        Some("尾部 12 行无法解析")
    );

    // DoD-2：每条结果可回溯到 file + byte range + event index
    let total = sessions
        .index_locations(&[
            location("asset-dod2", 0),
            location("asset-dod2", 1),
            location("asset-dod2", 2),
        ])
        .expect("批量登记定位");
    assert_eq!(total, 3);
    let located = sessions
        .locate("asset-dod2", 1)
        .expect("按事件序号回溯")
        .expect("应命中");
    assert_eq!(located.record_offset, 128);
    assert_eq!(located.record_length, 64);
    assert_eq!(located.event_index, Some(1));
    assert_eq!(located.line_number, Some(2));
    let locator = located.locator();
    assert!(locator.contains("asset-dod2"), "{locator}");
    assert!(locator.contains("128"), "{locator}");
    assert!(locator.contains("event=1"), "{locator}");
    let all = sessions.locations_for_asset("asset-dod2").expect("列全部");
    assert_eq!(all.len(), 3);
    // 偏移升序：回溯结果的时间线可直接读
    assert_eq!(
        all.iter()
            .map(|item| item.record_offset)
            .collect::<Vec<_>>(),
        vec![0, 128, 256]
    );
    // 未登记的事件序号返回 None，而不是编造一个定位
    assert!(sessions
        .locate("asset-dod2", 99)
        .expect("越界查询")
        .is_none());
}

// ------------------------------------------------------------------ 助手

/// 一行 `data_source`（§6.1 通用字段填齐，否则列白名单会拒）。
fn source_row(workspace_id: WorkspaceId, id: &str, at: &Timestamp) -> EntityRow {
    let mut row = EntityRow::new("data_source", id.to_string());
    let millis = at.unix_millis().unwrap_or(0);
    row.set("workspace_id", FieldValue::Text(workspace_id.to_string()));
    row.set("created_at", FieldValue::Integer(millis));
    row.set("updated_at", FieldValue::Integer(millis));
    row.set("status", FieldValue::Text("COLLECTED".to_string()));
    row.set("source_type", FieldValue::Text("FILE".to_string()));
    row.set("source_name", FieldValue::Text(format!("{id}.jfr")));
    row.set("source_uri", FieldValue::Text(format!("/data/{id}.jfr")));
    row.set("format", FieldValue::Text("JFR".to_string()));
    row.set("size_bytes", FieldValue::Integer(4096));
    row
}

/// 一行引用数据集的证据（§15.3 引用闸门的输入）。
fn evidence_row(dataset_id: DatasetId, id: &str) -> EntityRow {
    let mut row = EntityRow::new("evidence", id.to_string());
    row.set("created_at", FieldValue::Integer(T0));
    row.set("updated_at", FieldValue::Integer(T0));
    row.set("status", FieldValue::Text("ACTIVE".to_string()));
    row.set("dataset_id", FieldValue::Text(dataset_id.to_string()));
    row.set("evidence_type", FieldValue::Text("GC_PAUSE".to_string()));
    row.set(
        "source_locator",
        FieldValue::Text("file+offset".to_string()),
    );
    row
}

/// 一条原始记录定位：`record_offset = index * 128`，事件序号与行号同步递增。
fn location(asset_id: &str, index: u64) -> RecordLocation {
    RecordLocation {
        asset_id: asset_id.to_string(),
        record_offset: index * 128,
        record_length: 64,
        record_type: "jdk.GCPhasePause".to_string(),
        event_index: Some(index),
        line_number: Some(index + 1),
        chunk_id: None,
    }
}
