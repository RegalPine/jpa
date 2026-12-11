//! WP-P2-007 / WP-P2-010 集成测试：断电点注入与崩溃恢复
//! （JPA-07-005 §11.4/§11.5/§16.4、JPA-09-002 WP-P2-007 验收）。
//!
//! 「注入断电」的方式是**真的中途丢弃句柄并按全新进程语义重开**，而不是在内存里
//! 造一个中间态对象：恢复逻辑要对抗的是「文件系统已经走完、数据库还停在前面」这种
//! 跨介质错位，只有落盘再重开才能复现它。
//!
//! 每个断电点都固定三件事：
//!
//! 1. 恢复扫描必须**看见**这个中间态（`crash_scan` 七项）；
//! 2. 计划必须给出 §11.5 规定的那一条结论（补提交 / 回滚 / 降级 / 只报告）；
//! 3. 执行后必须满足硬约束：**已发布文件不被回滚删掉、唯一原始数据绝不被自动删除**。

use jpa_kernel::{DataSourceId, DatasetId, Timestamp, WorkspaceId};
use jpa_storage::{
    BatchId, BatchRecord, BatchState, CrashScan, DatasetManifest, DatasetRecord, DatasetState,
    DatasetType, EntityRow, FieldValue, Fingerprint, IdempotencyKey, OpenOptions, RecoveryAction,
    Storage, StorageFailure, TimeRangeRecord, WorkspaceLayout, SUPPORTED_SCHEMA_VERSION,
};

fn ts(millis: i64) -> Timestamp {
    Timestamp::from_unix_millis(millis)
}

fn layout(tag: &str) -> WorkspaceLayout {
    let dir = std::env::temp_dir().join(format!("jpa-storage-crash-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let layout = WorkspaceLayout::new(dir);
    layout.ensure().unwrap();
    layout
}

fn dataset_record(dataset_id: DatasetId, workspace: WorkspaceId, at: Timestamp) -> DatasetRecord {
    DatasetRecord::created(
        dataset_id,
        workspace,
        DatasetType::Event,
        SUPPORTED_SCHEMA_VERSION,
        at,
    )
}

fn event_rows(count: u32) -> Vec<EntityRow> {
    (0..count)
        .map(|index| {
            let mut row = EntityRow::new("event", format!("e{index}"));
            row.set("event_time", FieldValue::Integer(i64::from(index) * 1_000));
            row.set("thread_id", FieldValue::Integer(i64::from(index % 3)));
            row
        })
        .collect()
}

/// 写一个真实列式 part 并返回其清单（模拟「列式已写」这一半）。
fn write_published_part(
    storage: &Storage,
    dataset_id: DatasetId,
    relative_path: &str,
    count: u32,
    at: Timestamp,
) -> DatasetManifest {
    let engine = storage
        .columnar(dataset_id, 1, "event", at.clone())
        .expect("磁盘工作区必须提供列式引擎");
    engine
        .write(relative_path, "event", &event_rows(count), 64, at)
        .expect("列式写入必须成功")
}

#[test]
fn a_healthy_workspace_needs_no_recovery() {
    let dir = layout("healthy");
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    let dataset_id = DatasetId::new();
    storage
        .datasets()
        .create(&dataset_record(dataset_id, WorkspaceId::new(), ts(1)))
        .unwrap();
    let manifest = write_published_part(
        &storage,
        dataset_id,
        "datasets/event/ds/v1/p.jcol",
        64,
        ts(2),
    );
    let mut record = storage.datasets().get(dataset_id).unwrap().unwrap();
    // 正常提交：清单与记录数一致，不留中间态
    storage.commit_manifest(&record, &manifest).unwrap();
    record = storage.datasets().get(dataset_id).unwrap().unwrap();
    assert_eq!(record.record_count, 64);

    let scan = storage.recovery().scan().unwrap();
    assert!(
        scan.incomplete_batches.is_empty() && scan.incomplete_manifests.is_empty(),
        "健康工作区不该有未完成批次/清单：{scan:?}"
    );
    assert_eq!(scan.missing_files, 0, "{scan:?}");
    assert_eq!(scan.orphan_files, 0, "已提交的文件不算孤儿：{scan:?}");
    let (scan, plan) = storage.recovery().plan().unwrap();
    assert!(scan.is_clean() || plan.is_empty(), "{scan:?} / {plan:?}");
    let _ = std::fs::remove_dir_all(dir.root());
}

/// 断电点 ①：批次停在 PREPARING，临时文件留在 `temp/`。
#[test]
fn crash_while_preparing_rolls_back_and_purges_temp_files() {
    let dir = layout("preparing");
    let dataset_id = DatasetId::new();
    let batch_id = BatchId::new();
    let temp_rel = "temp/batch-part.part";

    let raw_path = {
        let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
        storage
            .datasets()
            .create(&dataset_record(dataset_id, WorkspaceId::new(), ts(1)))
            .unwrap();
        // 同时登记一份原始文件：恢复动作绝不能碰它（§16.4 末句）
        let raw = storage.raw().unwrap();
        let registration = raw
            .register_bytes("crash.log", b"unique raw bytes", WorkspaceId::new(), ts(1))
            .unwrap();
        std::fs::write(dir.temp().join("batch-part.part"), b"half written").unwrap();
        let batch = BatchRecord::preparing(batch_id, dataset_id, 1, 10, ts(2));
        let mut batch = storage.batches().register(&batch).unwrap();
        batch.record_temp_file(temp_rel);
        storage.batches().advance(&batch, ts(3)).unwrap();
        dir.root().join(&registration.relative_path)
    }; // ← 掉电：句柄丢弃，全新进程重开
    let raw_before = Fingerprint::of_file(&raw_path).unwrap();

    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    let scan = storage.recovery().scan().unwrap();
    assert!(
        scan.incomplete_batches.contains(&batch_id),
        "PREPARING 批次必须被扫出：{scan:?}"
    );
    assert!(scan.temp_files >= 1, "temp/ 残留必须被计入：{scan:?}");

    let (_, plan) = storage.recovery().plan().unwrap();
    assert!(
        plan.iter().any(|action| matches!(
            action,
            RecoveryAction::RollbackBatch(id, _) if *id == batch_id
        )),
        "PREPARING 的结论必须是回滚：{plan:?}"
    );
    assert!(
        plan.iter().any(|action| matches!(
            action,
            RecoveryAction::RollbackBatch(_, jpa_storage::BatchRecovery::CleanOrResumeTemp)
        )),
        "{plan:?}"
    );
    assert!(
        plan.iter().all(RecoveryAction::is_auto),
        "本场景所有动作都可自动执行：{plan:?}"
    );

    let outcome = storage.recovery().run(&ts(100)).unwrap();
    assert_eq!(outcome.batches_rolled_back, vec![batch_id]);
    assert!(outcome.temp_removed >= 1, "{outcome:?}");
    assert!(
        !dir.temp().join("batch-part.part").exists(),
        "临时文件必须清掉"
    );
    let batch = storage.batch(batch_id).unwrap().expect("批次记录必须还在");
    assert_eq!(batch.state, BatchState::RolledBack);
    assert!(outcome.is_resolved(), "{outcome:?}");
    assert!(
        outcome.recovered_at.is_some(),
        "恢复动作必须带执行时刻以便追溯"
    );
    // 原始文件一个字节都没被动过
    assert_eq!(
        Fingerprint::of_file(&raw_path).unwrap(),
        raw_before,
        "自动恢复不得改写或删除唯一原始数据（§16.4）"
    );
    let _ = std::fs::remove_dir_all(dir.root());
}

/// 断电点 ②（§11.5 核心）：列式文件已发布、SQLite 未提交 → **补做提交**而不是回滚。
#[test]
fn published_but_uncommitted_batch_is_completed_after_restart() {
    let dir = layout("published");
    let dataset_id = DatasetId::new();
    let batch_id = BatchId::new();
    let part = "datasets/event/ds/v1/part-0.jcol";

    let manifest = {
        let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
        storage
            .datasets()
            .create(&dataset_record(dataset_id, WorkspaceId::new(), ts(1)))
            .unwrap();
        let manifest = write_published_part(&storage, dataset_id, part, 64, ts(2));
        let mut batch = BatchRecord::preparing(batch_id, dataset_id, 1, 64, ts(3));
        batch = storage.batches().register(&batch).unwrap();
        batch
            .files_are_written(64, manifest.fingerprint(), ts(4))
            .unwrap();
        batch.files_are_published(manifest.clone(), ts(5)).unwrap();
        storage.batches().advance(&batch, ts(5)).unwrap();
        manifest
    }; // ← 掉电点在「rename 完成、BEGIN IMMEDIATE 之前」

    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    let scan = storage.recovery().scan().unwrap();
    assert!(scan.incomplete_batches.contains(&batch_id), "{scan:?}");
    let (_, plan) = storage.recovery().plan().unwrap();
    assert!(
        plan.contains(&RecoveryAction::CompleteCommit(batch_id)),
        "FILE_PUBLISHED 的唯一正确结论是补做提交：{plan:?}"
    );
    assert!(
        !plan.iter().any(
            |action| matches!(action, RecoveryAction::RollbackBatch(id, _) if *id == batch_id)
        ),
        "补提交与回滚不得同时出现（那会把成功写成失败）：{plan:?}"
    );

    let outcome = storage.recovery().run(&ts(100)).unwrap();
    assert_eq!(outcome.batches_committed, vec![batch_id], "{outcome:?}");
    assert!(dir.root().join(part).exists(), "已发布文件绝不能被回滚删掉");
    let batch = storage.batch(batch_id).unwrap().expect("批次必须存在");
    assert_eq!(batch.state, BatchState::Committed);
    let record = storage
        .datasets()
        .get(dataset_id)
        .unwrap()
        .expect("数据集必须存在");
    assert_eq!(record.record_count, 64, "补提交必须把记录数写进数据集行");
    assert_eq!(
        record.manifest.as_ref().map(|m| m.fingerprint()),
        Some(manifest.fingerprint()),
        "补提交必须落同一份清单"
    );
    // 补做提交后重扫必须干净：恢复必须收敛，不能每轮启动都重复同一动作
    let after = storage.recovery().scan().unwrap();
    assert!(
        !after.incomplete_batches.contains(&batch_id),
        "已补提交的批次不该再次出现在扫描里：{after:?}"
    );
    let _ = std::fs::remove_dir_all(dir.root());
}

/// 断电点 ②的另一半：补提交**不得重新判定完整性**（JPA-02-012 §3.6、§15.2）。
///
/// 上一个用例证明「崩在提交点之前、数据集还没被判过」会补成 READY。这里只换前置
/// 状态——导入器已经把数据集判成 PARTIAL（已知有缺口），批次同样停在 FILE_PUBLISHED。
/// 恢复只知道文件在盘上且清单自洽，它没有任何新证据说明缺口被补齐过，因此结论必须
/// 停在 PARTIAL：把一次数据事故洗成一次成功，正是 §15.2 禁止的静默升级。
#[test]
fn completing_a_commit_does_not_upgrade_a_partial_dataset() {
    let dir = layout("published-partial");
    let dataset_id = DatasetId::new();
    let batch_id = BatchId::new();
    let part = "datasets/event/ds/v1/part-0.jcol";

    {
        let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
        let mut record = dataset_record(dataset_id, WorkspaceId::new(), ts(1));
        // 导入器声明：这批数据有已知缺口（落 PARTIAL 而不是 READY）
        record
            .mark_ingested(40, 1_024, TimeRangeRecord::closed(0, 39), false, ts(1))
            .unwrap();
        assert_eq!(
            record.state,
            DatasetState::Partial,
            "前置状态得是自己先立住"
        );
        storage.datasets().create(&record).unwrap();
        let manifest = write_published_part(&storage, dataset_id, part, 64, ts(2));
        let mut batch = BatchRecord::preparing(batch_id, dataset_id, 1, 64, ts(3));
        batch = storage.batches().register(&batch).unwrap();
        batch
            .files_are_written(64, manifest.fingerprint(), ts(4))
            .unwrap();
        batch.files_are_published(manifest, ts(5)).unwrap();
        storage.batches().advance(&batch, ts(5)).unwrap();
    } // ← 掉电点同样在「文件已发布、提交未做」

    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    let outcome = storage.recovery().run(&ts(100)).unwrap();
    assert_eq!(outcome.batches_committed, vec![batch_id], "{outcome:?}");
    let batch = storage.batch(batch_id).unwrap().expect("批次必须存在");
    assert_eq!(batch.state, BatchState::Committed, "提交本身得走完");
    let record = storage
        .datasets()
        .get(dataset_id)
        .unwrap()
        .expect("数据集存在");
    assert_eq!(
        record.state,
        DatasetState::Partial,
        "补提交只能补写「没来得及落库的提交」，不得把 PARTIAL 抬成 READY"
    );
    assert_eq!(
        record.record_count, 64,
        "数字按清单更新是可以的，不能动的是完整性声明"
    );
    assert!(
        record.manifest.is_some(),
        "清单必须落库，否则下次启动又会重跑一次补提交"
    );
    let _ = std::fs::remove_dir_all(dir.root());
}

/// 断电点 ③：清单说有三个文件、盘上少一个 → 数据集必须脱离可查询状态。
#[test]
fn missing_published_file_demotes_the_dataset_and_needs_attention() {
    let dir = layout("missing");
    let dataset_id = DatasetId::new();
    let part = "datasets/event/ds/v1/part-0.jcol";
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    storage
        .datasets()
        .create(&dataset_record(dataset_id, WorkspaceId::new(), ts(1)))
        .unwrap();
    let manifest = write_published_part(&storage, dataset_id, part, 64, ts(2));
    let mut record = storage.datasets().get(dataset_id).unwrap().unwrap();
    record.dataset_version = manifest.version;
    storage.commit_manifest(&record, &manifest).unwrap();
    drop(storage);

    // 手工制造「库里有清单、盘上没文件」：模拟外部误删或只同步了一半的目录
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    std::fs::remove_file(dir.root().join(part)).unwrap();

    let scan = storage.recovery().scan().unwrap();
    assert!(scan.missing_files >= 1, "缺失文件必须被发现：{scan:?}");
    let outcome = storage.recovery().run(&ts(100)).unwrap();
    assert!(
        outcome
            .datasets_marked
            .contains(&(dataset_id, DatasetState::Corrupted)),
        "数据文件缺失必须降到 CORRUPTED：{outcome:?}"
    );
    let record = storage.datasets().get(dataset_id).unwrap().unwrap();
    assert_eq!(record.state, DatasetState::Corrupted);
    assert!(
        !record.state.is_queryable(),
        "CORRUPTED 不得仍被当成可查询（§17.3）"
    );
    // 再跑一轮必须收敛：同一故障不该反复降级
    let second = storage.recovery().run(&ts(200)).unwrap();
    assert!(
        second.datasets_marked.is_empty(),
        "已降级的数据集不该再次产生动作：{second:?}"
    );
    let _ = std::fs::remove_dir_all(dir.root());
}

/// 断电点 ④：`datasets/` 下有个没人引用的文件——**只报告，不自动删**。
#[test]
fn orphan_files_are_preserved_and_reported_for_a_human() {
    let dir = layout("orphan");
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    let dataset_dir = dir.root().join("datasets/event/ds/v1");
    std::fs::create_dir_all(&dataset_dir).unwrap();
    let orphan = dataset_dir.join("leftover.jcol");
    std::fs::write(&orphan, b"nobody references me").unwrap();

    let scan = storage.recovery().scan().unwrap();
    assert!(scan.orphan_files >= 1, "孤立文件必须被计入：{scan:?}");
    let (_, plan) = storage.recovery().plan().unwrap();
    let preserved = plan
        .iter()
        .find(|action| matches!(action, RecoveryAction::PreserveOrphans(_)))
        .expect("孤立文件必须进计划");
    assert!(!preserved.is_auto(), "孤立文件禁止自动处置（§16.4 末句）");
    assert!(!preserved.deletes_data());

    let outcome = storage.recovery().run(&ts(100)).unwrap();
    assert!(orphan.exists(), "恢复流程不得删除孤立文件");
    assert!(outcome.orphans_preserved >= 1, "{outcome:?}");
    assert!(!outcome.is_resolved(), "仍有需人工处置项时不得报告已解决");
    assert!(
        outcome
            .needs_attention
            .iter()
            .any(|item| item.contains("孤立文件")),
        "{outcome:?}"
    );
    let _ = std::fs::remove_dir_all(dir.root());
}

/// §11.4 幂等：崩溃后重放同一批次不得产生重复记录。
#[test]
fn replaying_a_crashed_batch_is_idempotent() {
    let dir = layout("idempotent");
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    let dataset_id = DatasetId::new();
    let batch_id = BatchId::new();
    let key = IdempotencyKey::new(dataset_id, batch_id, DataSourceId::new(), "record-1");

    assert!(
        !storage.batches().idempotency_seen(&key).unwrap(),
        "首轮没见过该键"
    );
    assert!(
        storage.batches().mark_idempotency(&key, batch_id).unwrap(),
        "首次登记必须返回 true"
    );
    assert!(storage.batches().idempotency_seen(&key).unwrap());
    assert!(
        !storage.batches().mark_idempotency(&key, batch_id).unwrap(),
        "重放时同一键必须被判为已存在"
    );

    // 同 ID 重复登记批次必须可重入：拿回既有记录而不是报错或产生第二行
    let first = storage
        .batches()
        .register(&BatchRecord::preparing(batch_id, dataset_id, 1, 4, ts(1)))
        .unwrap();
    let again = storage
        .batches()
        .register(&BatchRecord::preparing(batch_id, dataset_id, 1, 99, ts(2)))
        .unwrap();
    assert_eq!(first.batch_id, again.batch_id);
    assert_eq!(
        again.expected_records, 4,
        "重入不得覆盖首轮登记的计划量：{again:?}"
    );
    assert_eq!(storage.batches().scan_incomplete().unwrap().len(), 1);

    // 重开一次，幂等键与批次都必须还在盘上（这正是恢复重放所依赖的事实）
    drop(storage);
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    assert!(storage.batches().idempotency_seen(&key).unwrap());
    let reopened = storage.batch(batch_id).unwrap().expect("批次必须持久化");
    assert_eq!(reopened.state, BatchState::Preparing);
    assert_eq!(reopened.created_at, first.created_at);
    let _ = std::fs::remove_dir_all(dir.root());
}

/// 批次状态机不能被跳过：没有清单就宣告 FILE_PUBLISHED / COMMITTED 必须失败。
#[test]
fn batch_state_machine_cannot_be_short_circuited() {
    let dir = layout("state-machine");
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    let dataset_id = DatasetId::new();
    let batch = BatchRecord::preparing(BatchId::new(), dataset_id, 1, 2, ts(1));
    storage.batches().register(&batch).unwrap();

    let error = {
        let mut jumped = batch.clone();
        jumped
            .advance_to(BatchState::FilePublished, ts(2))
            .expect_err("必须经 files_are_published 进入 FILE_PUBLISHED")
    };
    assert!(
        matches!(error.failure, StorageFailure::IllegalTransition { .. }),
        "{error}"
    );
    let error = {
        let mut eager = batch.clone();
        eager.committed(ts(3)).expect_err("没有清单不能宣告提交")
    };
    assert!(
        matches!(
            error.failure,
            StorageFailure::Integrity(jpa_storage::IntegrityTarget::Manifest, _)
        ),
        "{error}"
    );

    // 写不满期望记录数也不能宣告「写完」——否则解析器提前退出会被当成成功批次
    let mut short = batch;
    let error = short
        .files_are_written(1, "sha256:x", ts(4))
        .expect_err("只写 1 条但期望 2 条必须被拒");
    assert!(
        matches!(
            error.failure,
            StorageFailure::Integrity(jpa_storage::IntegrityTarget::RecordCount, _)
        ),
        "{error}"
    );
    assert_eq!(short.state, BatchState::Preparing, "失败不得改状态");
    // 三次被拒的推进都没落库：非法中间态不该因为「先写后校」而留在盘上
    let stored = storage
        .batch(short.batch_id)
        .unwrap()
        .expect("批次记录必须还在");
    assert_eq!(stored.state, BatchState::Preparing, "{stored:?}");
    let _ = std::fs::remove_dir_all(dir.root());
}

/// `crash_scan` 的七项必须各自独立可判定（`jpa doctor` 直接展示这张表）。
#[test]
fn crash_scan_reports_each_of_the_seven_checks() {
    let dir = layout("seven");
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    // 造两类残留：未完成批次 + 临时文件
    let dataset_id = DatasetId::new();
    storage
        .datasets()
        .create(&dataset_record(dataset_id, WorkspaceId::new(), ts(1)))
        .unwrap();
    let batch = BatchRecord::preparing(BatchId::new(), dataset_id, 1, 8, ts(2));
    let mut batch = storage.batches().register(&batch).unwrap();
    std::fs::write(dir.temp().join("x.part"), b"x").unwrap();
    batch.record_temp_file("temp/x.part");
    storage.batches().advance(&batch, ts(3)).unwrap();

    let scan = storage.backup().crash_scan().unwrap();
    assert_eq!(scan.incomplete_batches, vec![batch.batch_id]);
    assert!(scan.temp_files >= 1);
    // 七项各自独立填充，缺省值必须是「没问题」而不是「没查」
    let empty = CrashScan::default();
    assert!(empty.is_clean() && empty.action_count() == 0);
    assert!(!scan.is_clean(), "有中间态时不得报告干净：{scan:?}");
    assert!(scan.incomplete_manifests.is_empty(), "{scan:?}");
    // 索引项在 schema v1 建库后应齐全
    assert!(
        scan.incomplete_indexes.is_empty(),
        "刚建好的库不该缺索引：{:?}",
        scan.incomplete_indexes
    );
    let _ = std::fs::remove_dir_all(dir.root());
}
