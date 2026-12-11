//! 列式按需导出与逐行对账验收（计划 §8 WP-P2-009 末条 + WP-P2-010；ADR-004 D1/N3；
//! `JPA-09-005` §4.3 关键约束「SQLite 不承担高频原始事件唯一存储」；§13.3；§11.5；§8.5）。
//!
//! 这份文件证明的是**「列式 part 真的会被产品路径写出来，并且写出来的东西逐行等于
//! 关系层」**。`storage` 侧的 `tests/columnar_roundtrip.rs` 只证明格式本身写读无损，
//! `data-format` 侧只证明 trait 定位——两者都不证明**有人在用**。而 D-10 的实质正是
//! 「格式齐全却没有调用方」：约束写在纸上，盘上一个列式文件都不会多出来。
//!
//! | 规范/计划原文 | 用例 |
//! | --- | --- |
//! | §4.3「SQLite 不得是高频事件的唯一存储」+ ADR-004 D1「按需产物」 | `exporting_events_produces_columnar_parts_that_reconcile_row_by_row` |
//! | §12.4 大数据不用 OFFSET 深翻（导出走 KEYSET 流） | 同上（150 行分 2 part，行数与摘要全对） |
//! | §13.3 版本不覆盖 | 同上（v1 无清单仍可取，v2 指向列式文件） |
//! | §8.5 小文件合并不破坏正在执行的查询 | `merged_parts_still_reconcile_row_by_row` |
//! | §11.5「列式已写、SQLite 未提交」的中间态可恢复 | `a_published_but_uncommitted_export_is_recoverable` / `a_vanished_part_after_publication_is_flagged` |
//! | §11.5 第 3 步「文件在盘上」闸门 | `a_write_failure_aborts_the_batch_and_lands_no_version` |
//! | 对账器不得对篡改沉默 | `a_tampered_part_fails_the_independent_recheck` |
//! | §13.2 空数据集不得提交空清单版本 | `the_export_refuses_an_empty_dataset` |
//! | ADR-004 N3 归档即转列式 + §15.1 归档证据 | `archive_to_columnar_lands_parts_and_writes_the_sidecar` |

use jpa_data_access::{
    merged_path, part_path, BeginOutcome, ColumnarExporter, DatasetRepository, ImportTransaction,
    LifecycleService, RecoveryPlanner, SOURCE_TABLE,
};
use jpa_kernel::{DataSourceId, DatasetId, Timestamp, WorkspaceId};
use jpa_storage::{
    ArchiveSidecar, BatchId, BatchRecovery, BatchState, ColumnFilter, DatasetManifest,
    DatasetState, DatasetType, EntityRow, FieldValue, OpenOptions, Storage, TimeRangeRecord,
    WorkspaceLayout,
};

const T0: i64 = 1_700_000_000_000;

fn ts(millis: i64) -> Timestamp {
    Timestamp::from_unix_millis(millis)
}

struct Env {
    /// 仅在 drop 时回收临时目录，从不被读取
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
        layout.ensure().expect("建立工作区布局");
        let storage = Storage::open(&layout, &OpenOptions::default()).expect("打开正式存储");
        Self {
            dir,
            layout,
            storage,
            workspace_id: WorkspaceId::new(),
        }
    }

    /// 重开句柄：模拟进程重启。恢复判定只能依赖盘上事实，内存态一律不算证据。
    fn reopen(&self) -> Storage {
        Storage::open(&self.layout, &OpenOptions::default()).expect("重开存储")
    }

    fn datasets(&self) -> DatasetRepository {
        DatasetRepository::new(self.storage.clone())
    }

    /// 建数据集 + 关联来源 + 落 `count` 行 `event_record`。
    fn dataset_with_events(&self, count: u32) -> (DatasetId, DataSourceId) {
        let source = DataSourceId::new();
        let record = self
            .datasets()
            .create(self.workspace_id, DatasetType::Event, ts(T0))
            .expect("新建数据集");
        self.datasets()
            .attach_sources(record.id, &[source], ts(T0))
            .expect("关联来源");
        self.insert_events(record.id, source, 0, count);
        (record.id, source)
    }

    /// 落一批事件行。列类型严格对齐 DDL：`event_record.thread_id` 是 TEXT，
    /// `quality_score` 是 REAL——SQLite 是动态类型，写错 class 会在列式校验那一步
    /// 报「期望 TEXT 实际 INTEGER」，那属于夹具错而不是被测行为错。
    fn insert_events(&self, dataset_id: DatasetId, source: DataSourceId, start: u32, count: u32) {
        let store = self.storage.metadata();
        for index in start..start + count {
            let mut row = EntityRow::new(SOURCE_TABLE, format!("{dataset_id}:{index}"));
            row.set("source_id", FieldValue::Text(source.to_string()));
            row.set(
                "event_type",
                FieldValue::Text(if index % 2 == 0 {
                    "GC_PAUSE".to_string()
                } else {
                    "METHOD_SAMPLE".to_string()
                }),
            );
            row.set(
                "event_time",
                FieldValue::Integer(T0 + i64::from(index) * 1_000),
            );
            row.set("duration_ns", FieldValue::Integer(i64::from(index) * 7));
            row.set("quality_score", FieldValue::Real(f64::from(index) / 7.0));
            // 一半的行刻意不写 thread_id：关系层读回来是 `FieldValue::Null`，列式读
            // 回来是「键缺席」。二者必须归一，否则对账器会把每一行都报成差异。
            if index % 2 == 0 {
                row.set("thread_id", FieldValue::Text(format!("th-{index}")));
            }
            if index % 5 == 0 {
                row.set(
                    "attributes_json",
                    FieldValue::Text(format!("{{\"i\":{index}}}")),
                );
            }
            store
                .put(&row)
                .unwrap_or_else(|error| panic!("落事件行 {index} 失败: {error}"));
        }
    }

    /// 手工构造 `count` 行（不经 SQLite），用于手工驱动两阶段登记的用例。
    fn raw_rows(count: u32) -> Vec<EntityRow> {
        (0..count)
            .map(|index| {
                let mut row = EntityRow::new(SOURCE_TABLE, format!("hand-{index}"));
                row.set(
                    "event_time",
                    FieldValue::Integer(T0 + i64::from(index) * 1_000),
                );
                row.set("event_type", FieldValue::Text("GC_PAUSE".to_string()));
                row
            })
            .collect()
    }

    fn exists(&self, relative: &str) -> bool {
        self.layout.root().join(relative).exists()
    }
}

/// 断言两条对账结论都成立（行数 + 逐行摘要）。
fn assert_reconciled(reconciliation: &jpa_data_access::Reconciliation) {
    assert!(
        reconciliation.matches(),
        "对账失败: {}",
        reconciliation
            .describe()
            .unwrap_or_else(|| "（无理由）".to_string())
    );
    assert!(
        reconciliation.relational_rows > 0,
        "对账两侧都必须是实数行数"
    );
    assert_eq!(
        reconciliation.relational_rows, reconciliation.columnar_rows,
        "行数必须相等"
    );
}

// ---------------------------------------------------------------- 导出主路径

#[test]
fn exporting_events_produces_columnar_parts_that_reconcile_row_by_row() {
    let env = Env::open();
    let (dataset_id, _source) = env.dataset_with_events(150);
    let exporter = ColumnarExporter::new(env.storage.clone()).with_part_shape(100, 64);

    // 只读预演必须先说清规模：`begin` 要在写文件之前给出 expected_records
    let plan = exporter.plan(dataset_id).expect("预演");
    assert_eq!(plan.rows, 150);
    assert_eq!(plan.parts, 2, "150 行按 100/part 切成 2 个 part");
    assert_eq!(plan.target_version, 2, "§13.3 导出落到新版本");

    let outcome = exporter.export(dataset_id, ts(T0 + 5_000)).expect("导出");
    assert_eq!(outcome.rows_exported, 150);
    assert_eq!(outcome.parts.len(), 2);
    assert_eq!(outcome.parts[0], part_path(dataset_id, 2, 0));
    assert_eq!(outcome.parts[1], part_path(dataset_id, 2, 1));
    assert!(
        outcome.parts.iter().all(|part| env.exists(part)),
        "清单里的每个 part 都必须真的在盘上"
    );
    assert!(outcome.size_bytes > 0);
    assert_reconciled(&outcome.reconciliation);

    // §13.3：旧版本仍是独立的一行，且它没有列式清单（纯关系层）
    let record = env.datasets().require(dataset_id, "test").expect("回读");
    assert_eq!(record.dataset_version, 2);
    assert_eq!(record.state, DatasetState::Ready);
    assert_eq!(record.record_count, 150);
    let manifest = record.manifest.clone().expect("v2 有清单");
    assert_eq!(manifest.record_count, 150);
    assert_eq!(manifest.files.len(), 2);
    let v1 = env
        .storage
        .datasets()
        .get_version(dataset_id, 1)
        .expect("查 v1")
        .expect("v1 行必须保留，不能被覆盖");
    assert_eq!(v1.dataset_version, 1);
    assert!(v1.manifest.is_none(), "§13.3 v1 不得被改写");

    // 两阶段登记走完：批次 COMMITTED（不是停在 FILE_PUBLISHED）
    let batch = env
        .storage
        .batch(outcome.batch_id)
        .expect("查批次")
        .expect("批次行存在");
    assert_eq!(batch.state, BatchState::Committed);
    assert_eq!(batch.written_records, 150);
    assert!(
        RecoveryPlanner::new(env.storage.clone())
            .scan()
            .expect("扫待处置批次")
            .is_empty(),
        "已提交的批次不得留在待处置清单里"
    );

    // 列式 part 不是「写完就完」：换个句柄重开也要能按下推读回子集
    let reopened = env.reopen();
    let recheck = ColumnarExporter::new(reopened.clone())
        .reconcile(dataset_id, 2, ts(T0 + 6_000))
        .expect("重开后复查");
    assert_reconciled(&recheck);
    let engine = reopened
        .columnar(dataset_id, 2, SOURCE_TABLE, ts(T0 + 6_000))
        .expect("列式读句柄");
    let gc_only = engine
        .scan(
            &manifest,
            &[ColumnFilter::text("event_type", "GC_PAUSE")],
            &[],
        )
        .expect("按下推扫描");
    assert_eq!(
        gc_only.len(),
        75,
        "偶数下标才是 GC_PAUSE，谓词下推必须读回这一半"
    );
}

#[test]
fn the_export_refuses_an_empty_dataset() {
    let env = Env::open();
    let record = env
        .datasets()
        .create(env.workspace_id, DatasetType::Event, ts(T0))
        .expect("新建数据集");
    let exporter = ColumnarExporter::new(env.storage.clone());

    let plan = exporter.plan(record.id).expect("预演");
    assert_eq!(plan.rows, 0);
    assert!(!plan.is_exportable());

    let error = exporter
        .export(record.id, ts(T0 + 1_000))
        .expect_err("0 行不得导出");
    assert!(
        error.to_string().contains("拒绝产出空列式版本"),
        "失败必须给出可行动的理由: {error}"
    );

    // 拒绝必须干净：不推进版本、不提交清单、不留待处置批次
    let after = env.datasets().require(record.id, "test").expect("回读");
    assert_eq!(after.dataset_version, 1);
    assert!(after.manifest.is_none());
    assert!(RecoveryPlanner::new(env.storage.clone())
        .scan()
        .expect("扫描")
        .is_empty());
}

// ---------------------------------------------------------------- §8.5 合并

#[test]
fn merged_parts_still_reconcile_row_by_row() {
    let env = Env::open();
    let (dataset_id, _source) = env.dataset_with_events(60);
    let originals: Vec<String> = vec![part_path(dataset_id, 2, 0), part_path(dataset_id, 2, 1)];

    let outcome = ColumnarExporter::new(env.storage.clone())
        .with_part_shape(30, 64)
        .with_merge(true)
        .export(dataset_id, ts(T0 + 2_000))
        .expect("导出并合并");

    assert_eq!(outcome.parts, vec![merged_path(dataset_id, 2)]);
    assert!(env.exists(&merged_path(dataset_id, 2)));
    assert_eq!(outcome.manifest.files.len(), 1);
    assert_eq!(outcome.manifest.record_count, 60, "合并不得改变行数");
    assert_reconciled(&outcome.reconciliation);

    // §8.5「compaction 不能破坏正在执行的查询」：被顶替的旧 part 仍在盘上，
    // 删除属于 lifecycle 的保留期回收，不属于合并
    for original in &originals {
        assert!(env.exists(original), "{original} 应保留待回收");
    }
    let merged = ColumnarExporter::new(env.storage.clone())
        .reconcile(dataset_id, 2, ts(T0 + 2_500))
        .expect("合并后复查");
    assert_reconciled(&merged);
}

// ---------------------------------------------------------------- 负例：篡改与中断

#[test]
fn a_tampered_part_fails_the_independent_recheck() {
    let env = Env::open();
    let (dataset_id, _source) = env.dataset_with_events(60);
    let exporter = ColumnarExporter::new(env.storage.clone()).with_part_shape(30, 64);
    let outcome = exporter.export(dataset_id, ts(T0 + 3_000)).expect("导出");
    assert_reconciled(&outcome.reconciliation);

    // 改写第一个 part 的中间字节（落在数据块内部）
    let path = env.layout.root().join(&outcome.parts[0]);
    let mut bytes = std::fs::read(&path).expect("读 part");
    let target = bytes.len() / 2;
    bytes[target] ^= 0xFF;
    bytes[target + 1] ^= 0x5A;
    std::fs::write(&path, &bytes).expect("写回篡改内容");

    // 结论必须是「发现」而不是「一致」：块级 CRC 先报错是最理想的形态，
    // 万一篡改落在未被校验的位置，也至少要被逐行摘要抓住。
    match exporter.reconcile(dataset_id, 2, ts(T0 + 3_500)) {
        Err(error) => {
            let text = error.to_string();
            assert!(
                text.contains("不匹配")
                    || text.contains("CRC")
                    || text.contains("校验")
                    || text.contains("损坏"),
                "篡改被拒但理由不可读: {text}"
            );
        }
        Ok(reconciliation) => assert!(
            !reconciliation.matches(),
            "篡改后仍报一致，说明对账器是摆设: {reconciliation:?}"
        ),
    }
}

#[test]
fn a_write_failure_aborts_the_batch_and_lands_no_version() {
    let env = Env::open();
    let (dataset_id, _source) = env.dataset_with_events(60);

    // 把第一个 part 的目标位置占成目录：写入端最后的原子 rename 必然失败
    let blocked = env.layout.root().join(part_path(dataset_id, 2, 0));
    std::fs::create_dir_all(&blocked).expect("占位目录");

    let exporter = ColumnarExporter::new(env.storage.clone()).with_part_shape(30, 64);
    let error = exporter
        .export(dataset_id, ts(T0 + 4_000))
        .expect_err("写入失败必须上抛而不是静默少一个 part");
    assert!(!error.to_string().is_empty());

    // 批次不能停在中间态：abort 已把它推到 ROLLED_BACK，因此恢复扫描看不到它
    let pending = RecoveryPlanner::new(env.storage.clone())
        .scan()
        .expect("扫描待处置批次");
    assert!(
        pending.is_empty(),
        "失败后仍留待处置批次: {:?}",
        pending
            .iter()
            .map(|item| item.action.label())
            .collect::<Vec<_>>()
    );
    let batches = env
        .storage
        .batches()
        .list_for_dataset(dataset_id, None)
        .expect("列出批次");
    assert_eq!(batches.len(), 1, "预演→登记→回滚应留下一条批次记录");
    assert_eq!(batches[0].state, BatchState::RolledBack);

    // 版本没被推进，也没有一份指向缺失文件的清单
    let record = env.datasets().require(dataset_id, "test").expect("回读");
    assert_eq!(record.dataset_version, 1);
    assert!(record.manifest.is_none());
    assert!(env
        .storage
        .datasets()
        .get_version(dataset_id, 2)
        .expect("查 v2")
        .is_none());
}

#[test]
fn a_published_but_uncommitted_export_is_recoverable() {
    let env = Env::open();
    let (dataset_id, _source) = env.dataset_with_events(0);
    let batch_id = BatchId::new();
    let at = ts(T0 + 7_000);

    // 手工驱动到 §11.5 第 3 步为止：文件已发布，库未提交——这正是断电点
    let mut txn =
        match ImportTransaction::begin(&env.storage, dataset_id, 2, batch_id, 8, at.clone())
            .expect("登记批次")
        {
            BeginOutcome::Fresh(transaction) => *transaction,
            BeginOutcome::Replay(_) => panic!("新批次不该判成重放"),
        };
    let engine = env
        .storage
        .columnar(dataset_id, 2, SOURCE_TABLE, at.clone())
        .expect("列式句柄");
    let manifest: DatasetManifest = engine
        .write(
            &part_path(dataset_id, 2, 0),
            SOURCE_TABLE,
            &Env::raw_rows(8),
            64,
            at.clone(),
        )
        .expect("写 part");
    txn.mark_files_written(8, manifest.fingerprint(), at.clone())
        .expect("第 2 步");
    txn.mark_files_published(&manifest, at.clone())
        .expect("第 3 步");
    drop(txn); // 进程在这里没了

    // 重启后仅凭盘上事实就能判定「差最后一步提交」
    let pending = RecoveryPlanner::new(env.reopen()).scan().expect("恢复扫描");
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].record.batch_id, batch_id);
    assert_eq!(pending[0].action, BatchRecovery::CompleteDatabaseCommit);
    assert!(
        pending[0].needs_attention(),
        "补提交会影响可见数据，必须报人工"
    );

    // 数据集侧确实没被推进——恢复流程要补的正是这一步
    let record = env.datasets().require(dataset_id, "test").expect("回读");
    assert_eq!(record.dataset_version, 1);
    assert!(record.manifest.is_none());
    assert!(env.exists(&part_path(dataset_id, 2, 0)));

    // `auto_resolve` 不能擅自补提交（它拿不到数据集记录），必须原样留着
    let resolved = RecoveryPlanner::new(env.storage.clone())
        .auto_resolve(&pending, at.clone())
        .expect("自动处置");
    assert_eq!(resolved, 0, "补提交不属于自动处置范围");
    assert_eq!(
        env.storage
            .batch(batch_id)
            .expect("查批次")
            .expect("批次仍在")
            .state,
        BatchState::FilePublished
    );
}

#[test]
fn a_vanished_part_after_publication_is_flagged() {
    let env = Env::open();
    let (dataset_id, _source) = env.dataset_with_events(0);
    let batch_id = BatchId::new();
    let at = ts(T0 + 8_000);

    let mut txn =
        match ImportTransaction::begin(&env.storage, dataset_id, 2, batch_id, 4, at.clone())
            .expect("登记批次")
        {
            BeginOutcome::Fresh(transaction) => *transaction,
            BeginOutcome::Replay(_) => panic!("新批次不该判成重放"),
        };
    let engine = env
        .storage
        .columnar(dataset_id, 2, SOURCE_TABLE, at.clone())
        .expect("列式句柄");
    let manifest = engine
        .write(
            &part_path(dataset_id, 2, 0),
            SOURCE_TABLE,
            &Env::raw_rows(4),
            64,
            at.clone(),
        )
        .expect("写 part");
    txn.mark_files_written(4, manifest.fingerprint(), at.clone())
        .expect("第 2 步");
    txn.mark_files_published(&manifest, at.clone())
        .expect("第 3 步");

    // 发布之后文件被外力删掉（磁盘清理、误删、NFS 掉挂载）
    std::fs::remove_file(env.layout.root().join(part_path(dataset_id, 2, 0)))
        .expect("删除已发布 part");

    let pending = RecoveryPlanner::new(env.reopen()).scan().expect("恢复扫描");
    assert_eq!(pending.len(), 1);
    match &pending[0].action {
        BatchRecovery::MarkMissingFile(id) => {
            // 载荷是批次号而不是文件路径：恢复动作的粒度是「这一批不可信」，
            // 具体缺哪个文件已经在 `PendingBatch.record.manifest` 里可查
            assert_eq!(id.as_str(), batch_id.as_str());
        }
        other => panic!("清单引用的文件已不在盘上，结论必须是标记损坏，实际 {other:?}"),
    }
    assert!(pending[0].needs_attention());
}

// ---------------------------------------------------------------- ADR-004 N3 归档

#[test]
fn archive_to_columnar_lands_parts_and_writes_the_sidecar() {
    let env = Env::open();
    let (dataset_id, _source) = env.dataset_with_events(50);
    let lifecycle = LifecycleService::new(env.storage.clone());
    let at = ts(T0 + 9_000);

    let outcome = lifecycle
        .archive_to_columnar(dataset_id, at.clone())
        .expect("归档即转列式");
    assert_eq!(outcome.rows_exported, 50);
    assert_reconciled(&outcome.reconciliation);

    let record = env.datasets().require(dataset_id, "test").expect("回读");
    assert_eq!(record.dataset_version, 2, "列式版本先提交，再转归档态");
    assert_eq!(record.state, DatasetState::Archived);
    let manifest = record.manifest.clone().expect("归档数据集必须带清单");
    assert!(env.exists(&manifest.files[0].relative_path));

    // 归档侧车是元数据行消失后唯一的出处凭据（§15.1）：必须落盘并指向真的文件
    let sidecar_path = env
        .layout
        .archive()
        .join(format!("{dataset_id}-v{}.json", manifest.version));
    assert!(sidecar_path.exists(), "归档必须留下侧车清单");
    let sidecar_text = std::fs::read_to_string(&sidecar_path).expect("侧车可读");
    assert!(
        sidecar_text.contains(&manifest.files[0].relative_path),
        "侧车必须逐条记下列式 part 路径"
    );
    assert!(
        ArchiveSidecar::of(&manifest, at.clone())
            .verify(env.layout.root())
            .is_intact(),
        "侧车声明的文件必须全部在盘上"
    );

    // 归档态不对外读数，但列式内容仍可复查——归档不该改动一个字节
    assert!(
        env.datasets().queryability(dataset_id).is_err(),
        "归档态不可查询"
    );
    let recheck = ColumnarExporter::new(env.storage.clone())
        .reconcile(dataset_id, 2, ts(T0 + 9_500))
        .expect("归档后复查");
    assert_reconciled(&recheck);

    // 归档之后不得再导出：终态不接新写（否则一个后台动作就把归档态拽回 READY）
    let error = ColumnarExporter::new(env.storage.clone())
        .export(dataset_id, ts(T0 + 10_000))
        .expect_err("归档态不得再提交新版本");
    assert!(
        error.to_string().contains("不接受列式导出"),
        "拒绝理由要可行动: {error}"
    );
    assert_eq!(
        env.datasets()
            .require(dataset_id, "test")
            .expect("回读")
            .dataset_version,
        2,
        "被拒的导出不得留下 v3"
    );
}

#[test]
fn a_second_export_appends_and_keeps_the_previous_version_queryable() {
    let env = Env::open();
    let (dataset_id, source) = env.dataset_with_events(40);
    let exporter = ColumnarExporter::new(env.storage.clone()).with_part_shape(30, 64);

    let first = exporter
        .export(dataset_id, ts(T0 + 11_000))
        .expect("第一次导出");
    assert_eq!(first.version, 2);
    assert_eq!(first.rows_exported, 40);

    // 追加 20 行再导：新版本必须含 60 行，而 v2 的清单与文件都还在原处
    env.insert_events(dataset_id, source, 40, 20);
    let second = exporter
        .export(dataset_id, ts(T0 + 12_000))
        .expect("第二次导出");
    assert_eq!(second.version, 3);
    assert_eq!(second.rows_exported, 60);
    assert_reconciled(&second.reconciliation);
    assert_ne!(
        second.parts[0], first.parts[0],
        "§13.3 新版本落在自己的目录里，不得覆盖"
    );

    let v2 = env
        .storage
        .datasets()
        .get_version(dataset_id, 2)
        .expect("查 v2")
        .expect("v2 必须留在版本历史里");
    assert_eq!(v2.manifest.expect("v2 清单").record_count, 40);
    assert!(env.exists(&first.parts[0]));

    // 时间范围由清单推导（块级 min/max 的并集），不是拍上来的
    let record = env.datasets().require(dataset_id, "test").expect("回读");
    assert_eq!(
        record.time_range,
        TimeRangeRecord::closed(T0, T0 + 59_000),
        "60 行跨度应恰好覆盖首批到追加批的 event_time"
    );
}
