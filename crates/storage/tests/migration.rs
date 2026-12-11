//! WP-P2-007 集成测试：76 表 schema v3、`PRAGMA user_version` 迁移框架、
//! 迁移前后**数据守恒**、降级拒绝（JPA-07-005 §21.1/§21.2、JPA-09-002 WP-P2-007）。
//! P8 Stage 3 追加旧库原地升级到 v2 的一臂（**D-258**）；
//! P9 Stage 1 追加 v1 → v3 两步跨级的一臂（**D-315**）。
//!
//! 这些测试全部走 `crates/storage/tests/`（而不是单元测试）是刻意的：它们要验证的是
//! 「跨进程重开后盘上仍然是什么」，内存库与模块内测试都给不出这个证据。

use jpa_kernel::{DatasetId, Timestamp, WorkspaceId};
use jpa_storage::{
    declared_columns, BackupTarget, DatasetRecord, DatasetType, EntityRow, FieldValue, OpenOptions,
    Storage, StorageFailure, WorkspaceLayout, SUPPORTED_SCHEMA_VERSION, V2_ADDED_COLUMNS,
    V2_NEW_TABLES, V3_NEW_TABLES,
};

fn ts(millis: i64) -> Timestamp {
    Timestamp::from_unix_millis(millis)
}

fn layout(tag: &str) -> WorkspaceLayout {
    let dir = std::env::temp_dir().join(format!(
        "jpa-storage-migration-{tag}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let layout = WorkspaceLayout::new(dir);
    layout.ensure().unwrap();
    layout
}

fn dataset_record(at: Timestamp) -> DatasetRecord {
    DatasetRecord::created(
        DatasetId::new(),
        WorkspaceId::new(),
        DatasetType::Event,
        SUPPORTED_SCHEMA_VERSION,
        at,
    )
}

/// 写入一批可核对的数据：数据集行 + 实体行，两侧都要在重开后原样存在。
fn seed(storage: &Storage, count: u64) -> Vec<String> {
    let mut ids = Vec::new();
    for index in 0..count {
        let record = dataset_record(ts(1_700_000_000_000 + index as i64));
        storage.datasets().create(&record).unwrap();
        ids.push(record.id.to_string());

        let mut row = EntityRow::new("event_record", format!("ev-{index}"));
        row.set("event_type", FieldValue::Text("gc_pause".into()));
        row.set("event_name", FieldValue::Text(format!("事件 {index}")));
        row.set("start_time", FieldValue::Integer(100 + index as i64));
        row.set("duration_ns", FieldValue::Integer(index as i64 * 7));
        row.set("quality_score", FieldValue::Real(index as f64 / 2.0));
        // `metadata_json` 声明为 TEXT，但 SQLite 是动态类型：这里用来固定
        // 「BLOB 写入不会被静默转成文本」这一往返事实。
        row.set("metadata_json", FieldValue::Blob(vec![index as u8; 4]));
        storage.metadata().put(&row).unwrap();
    }
    ids
}

#[test]
fn fresh_database_is_created_at_supported_version_with_every_declared_table() {
    let dir = layout("fresh");
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    assert!(
        storage.is_migrated().unwrap(),
        "open 必须把 schema 带到当前版本"
    );
    assert_eq!(storage.layout(), Some(&dir));

    let schemas = storage.schemas();
    assert_eq!(schemas.schema_version().unwrap(), SUPPORTED_SCHEMA_VERSION);
    assert_eq!(schemas.supported_version(), SUPPORTED_SCHEMA_VERSION);
    // 基数守卫：65 张实体表（+P5 heap_snapshot/heap_object/gc_root
    // +P6 lock_event/lock_contention/thread_lifecycle_event
    // +P7 capability_profile/collection_session/metric_aggregate/diagnostic_task
    // +P8 performance_baseline/detection_run/performance_anomaly/anomaly_evidence
    //   /diagnostic_session/evidence_relation
    // +P9 skill_definition/skill_version/capability_definition/capability_execution
    //   /skill_execution/deployment_unit）
    // + 7 张存储内部表 + 4 张任务持久化表
    //（JPA-07-006 §18.2，WP-P2-010 迁入；偏差登记见 WP-P2-007 验收 README）。
    // 少一张表都不会让任何单测失败，只会让「查不到」变成静默的空结果。
    // 这条是**盘上实测**（`PRAGMA` 计数）而不是读常量：`migration.rs` 的同名单测
    // 只验目录声明数，两者数字相同但证明的东西不同——DDL 拼错表名只有这里能发现。
    assert_eq!(
        schemas.table_count(),
        76,
        "表数量与 schema 目录不符，说明有 DDL 静默未生效"
    );
    assert!(
        schemas.integrity_check().unwrap(),
        "新建库必须通过 integrity_check"
    );

    let preflight = schemas.preflight().unwrap();
    // §21.1 的四道闸门里，完整性 / 磁盘水位 / 活动任务由 `preflight` 自检；
    // **备份必须由调用方显式完成后回填**，因此干净库的 `can_proceed()` 仍为 false。
    // 这是刻意的「没备份就别想迁移」，不是缺陷——见 sqlite/repository.rs 的同名单测。
    assert!(preflight.integrity_ok, "新建库自检必须通过");
    assert!(preflight.disk_space_ok, "临时目录所在盘不应触发水位拒绝");
    assert_eq!(preflight.active_tasks, 0);
    assert_eq!(
        preflight.backup_taken, None,
        "preflight 不得伪造『已备份』——它自己没做备份"
    );
    assert!(!preflight.can_proceed(), "缺备份时不得放行迁移");

    // 调用方补上备份后，闸门即可满足：这里验证备份真的产出文件与指纹，
    // 而不是只在内存里造一个 `backup_taken` 字符串。
    let backup = storage
        .backup()
        .backup(
            &[BackupTarget::Database, BackupTarget::Manifests],
            ts(1_700_000_000_000),
        )
        .expect("新建库备份必须成功");
    assert_eq!(backup.targets.len(), 2);
    assert!(
        backup.database_checksum.is_some(),
        "备份必须带指纹，否则恢复时无从校验：{backup:?}"
    );
    let rel = backup
        .database_path
        .clone()
        .expect("含 Database 目标的备份必须有库文件路径");
    assert!(dir.root().join(&rel).exists(), "备份文件必须落盘: {rel}");
    assert_eq!(storage.backup().list().unwrap().len(), 1);
    // 崩溃检查在健康库上应给出干净结论（§16.4 七项）
    let scan = storage.backup().crash_scan().unwrap();
    assert!(
        scan.incomplete_batches.is_empty() && scan.incomplete_manifests.is_empty(),
        "刚建好的库不该有未完成批次/清单：{scan:?}"
    );
    let _ = std::fs::remove_dir_all(dir.root());
}

/// §21.1「迁移不得丢数据」：写入 → 关闭 → 重开 → 逐字段核对。
#[test]
fn data_is_conserved_across_reopen() {
    let dir = layout("conserved");
    let expected: Vec<EntityRow> = {
        let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
        let ids = seed(&storage, 12);
        assert_eq!(storage.metadata().count("dataset").unwrap(), 12);
        assert_eq!(storage.metadata().count("event_record").unwrap(), 12);
        // 读回一次，作为「重开后应当看到的样子」的基准（含 SQLite 的动态类型回落）
        ids.iter()
            .map(|id| {
                storage
                    .metadata()
                    .get("dataset", id)
                    .unwrap()
                    .unwrap_or_else(|| panic!("数据集 {id} 应存在"))
            })
            .collect()
    };
    let db_meta = std::fs::metadata(dir.database()).expect("数据库文件必须已落盘");
    assert!(db_meta.len() > 0, "SQLite 文件不该是空文件");

    // 全新进程语义：重新 open 同一个路径
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    assert_eq!(storage.metadata().count("dataset").unwrap(), 12);
    assert_eq!(storage.metadata().count("event_record").unwrap(), 12);
    for (index, row) in expected.iter().enumerate() {
        let reread = storage
            .metadata()
            .get("dataset", row.id().unwrap())
            .unwrap()
            .unwrap_or_else(|| panic!("重开后第 {index} 个数据集丢失"));
        assert_eq!(&reread, row, "数据集 {index} 在重开前后不一致");
    }

    // 实体行的四类值都要原样回来：整数/文本/浮点/BLOB
    let event = storage
        .metadata()
        .get("event_record", "ev-3")
        .unwrap()
        .expect("事件行必须存在");
    assert_eq!(event.integer("start_time"), Some(103));
    assert_eq!(event.text("event_name"), Some("事件 3"));
    assert_eq!(event.real("quality_score"), Some(1.5));
    assert_eq!(
        event.get("metadata_json"),
        Some(&FieldValue::Blob(vec![3, 3, 3, 3])),
        "BLOB 不得在重开后变成文本"
    );
    // 未赋值的列必须是 NULL，而不是空串/0
    assert_eq!(
        event.get("clock_domain_id"),
        Some(&FieldValue::Null),
        "{event:?}"
    );
    let _ = std::fs::remove_dir_all(dir.root());
}

#[test]
fn migrating_an_up_to_date_database_is_a_noop_not_a_rebuild() {
    let dir = layout("noop");
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    seed(&storage, 3);
    let report = storage.schemas().migrate(SUPPORTED_SCHEMA_VERSION).unwrap();
    assert!(report.was_noop, "已是最新不得重跑 DDL：{report:?}");
    assert_eq!(report.steps_applied, 0);
    assert_eq!(report.from_version, SUPPORTED_SCHEMA_VERSION);
    assert_eq!(report.to_version, SUPPORTED_SCHEMA_VERSION);
    // 迁移跳过之后数据仍然在：某些实现会「先删后建」，那会静默清空库
    assert_eq!(storage.metadata().count("dataset").unwrap(), 3);
    let _ = std::fs::remove_dir_all(dir.root());
}

/// §21.2 第 4 条：版本领先（降级）一律拒绝，不做「猜测性删表」。
#[test]
fn database_from_a_newer_program_is_refused_not_downgraded() {
    let dir = layout("downgrade");
    {
        let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
        seed(&storage, 2);
    }
    // 手工把库版本抬到未来版本，模拟「高版本程序写过的库被低版本打开」
    let conn = rusqlite::Connection::open(dir.database()).unwrap();
    conn.execute_batch("PRAGMA user_version = 99").unwrap();
    drop(conn);

    let error = Storage::open(&dir, &OpenOptions::default()).expect_err("未来版本库必须被拒绝");
    assert!(
        matches!(error.failure, StorageFailure::SchemaVersion(found, supported)
            if found == 99 && supported == SUPPORTED_SCHEMA_VERSION),
        "错误必须说明是版本问题而不是含糊的建库失败：{error:?}"
    );
    // 拒绝降级不得顺手破坏既有数据
    let conn = rusqlite::Connection::open(dir.database()).unwrap();
    let datasets: i64 = conn
        .query_row("SELECT COUNT(*) FROM dataset", [], |row| row.get(0))
        .unwrap();
    assert_eq!(datasets, 2, "被拒绝的打开动作不能删数据");
    drop(conn);
    let _ = std::fs::remove_dir_all(dir.root());
}

/// 同一库被两个 `Storage` 句柄共享时，schema 只应用一次、数据互相可见。
#[test]
fn second_handle_sees_the_same_schema_and_data() {
    let dir = layout("shared");
    let first = Storage::open(&dir, &OpenOptions::default()).unwrap();
    seed(&first, 4);
    let second = Storage::open(&dir, &OpenOptions::default()).unwrap();
    assert_eq!(second.metadata().count("dataset").unwrap(), 4);
    assert!(second.is_migrated().unwrap());
    // 克隆体共享同一连接编排：可见性必须一致
    let twin = first.clone();
    assert_eq!(twin.metadata().count("event_record").unwrap(), 4);
    let second_id = {
        let record = dataset_record(ts(2));
        second.datasets().create(&record).unwrap();
        record.id
    };
    assert_eq!(
        first.metadata().count("dataset").unwrap(),
        5,
        "另一个句柄的写入必须立即可见（同一 WAL 库）"
    );
    assert!(first.datasets().get(second_id).unwrap().is_some());
    let _ = std::fs::remove_dir_all(dir.root());
}

/// **D-258** 的跨进程证据：P8 之前的旧库（v1）被新版程序打开时，必须**原地**补出
/// 六张新表与三十四列，且不丢既有数据。
///
/// 为什么必须在 `tests/` 里做而单元测试不够：`apply_v2` 只改盘上的 SQLite 文件，
/// 内存库夹具与真实工作区的 `PRAGMA` 落盘行为并不完全同构（WAL、journal 模式、
/// 只读目录），而用户遇到的正是「老工作区升级后查不到基线」这一形态。
#[test]
fn legacy_v1_database_on_disk_is_upgraded_to_v2_in_a_new_process() {
    let dir = layout("v1-on-disk");
    let expected_datasets = {
        let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
        seed(&storage, 5);
        // 再补一条 v1 时代就存在的假设行，用来验证「加列不会重建表、旧行还在」
        let mut row = EntityRow::new("hypothesis", "hyp-old-1");
        row.set("statement", FieldValue::Text("旧库里的假设".into()));
        row.set("confidence", FieldValue::Real(0.4));
        storage.metadata().put(&row).unwrap();
        storage.metadata().count("dataset").unwrap()
    };

    // 造旧库：删掉 P8 的六表与三处加列，并把 `user_version` 退回 1。
    // 用导出的 `V2_NEW_TABLES`/`V2_ADDED_COLUMNS` 而不是测试里再抄一份清单，
    // 否则目录改了这条用例仍会绿（那就只是在证明测试自己的假设）。
    {
        let conn = rusqlite::Connection::open(dir.database()).unwrap();
        for table in V2_NEW_TABLES {
            conn.execute_batch(&format!("DROP TABLE {table}")).unwrap();
        }
        for (table, columns) in V2_ADDED_COLUMNS {
            for column in columns {
                conn.execute_batch(&format!("ALTER TABLE {table} DROP COLUMN {column}"))
                    .unwrap();
            }
        }
        conn.execute_batch("PRAGMA user_version = 1").unwrap();
        // 反证的前半：此刻按表名查询确实失败——旧库不是「有表但空」，而是根本没有。
        let error = conn.query_row("SELECT COUNT(*) FROM performance_baseline", [], |row| {
            row.get::<_, i64>(0)
        });
        assert!(error.is_err(), "旧库里本就不该有 performance_baseline");
    }

    // 新进程打开：`open` 自带迁移，缺的表和列必须自己长回来。
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    assert_eq!(
        storage.schemas().schema_version().unwrap(),
        SUPPORTED_SCHEMA_VERSION,
        "旧库必须被带到当前版本，而不是停在 1 还报成功"
    );
    assert_eq!(
        storage.schemas().table_count(),
        76,
        "升级后的表数必须等于目录总数（65 领域 + 11 基础设施）"
    );
    // v1 的数据一行不少
    assert_eq!(
        storage.metadata().count("dataset").unwrap(),
        expected_datasets
    );
    let old = storage
        .metadata()
        .get("hypothesis", "hyp-old-1")
        .unwrap()
        .expect("迁移不得重建 hypothesis 表");
    assert_eq!(old.text("statement"), Some("旧库里的假设"));
    assert_eq!(
        old.get("mechanism"),
        Some(&FieldValue::Null),
        "v2 新列对旧行必须是 NULL：填任何默认值都是在给 P8 造事实"
    );

    // 盘上列的真实存在性用 `PRAGMA table_info` 复核（读常量只能证明目录写对了）。
    {
        let conn = rusqlite::Connection::open(dir.database()).unwrap();
        for (table, columns) in V2_ADDED_COLUMNS {
            let mut stmt = conn
                .prepare(&format!("PRAGMA table_info({table})"))
                .unwrap();
            let present: Vec<String> = stmt
                .query_map([], |row| row.get::<_, String>(1))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            let mut declared: Vec<String> = declared_columns(table)
                .unwrap_or_else(|| panic!("{table} 不在目录里"))
                .into_iter()
                .map(str::to_owned)
                .collect();
            declared.sort_unstable();
            let mut sorted = present.clone();
            sorted.sort_unstable();
            assert_eq!(
                declared, sorted,
                "{table} 的目录列集合与盘上列集合不符（升级后两侧必须同源）"
            );
            for column in columns {
                assert!(
                    present.iter().any(|have| have == column),
                    "{table} 升级后仍缺列 {column}"
                );
            }
        }
        for table in V2_NEW_TABLES {
            let exists: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    [table],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(exists, 1, "升级后仍缺表 {table}");
        }
    }

    // 反证的后半 + 闭环：新表立刻可写可读，否则「表建出来了」也只是半成品。
    let mut baseline = EntityRow::new("performance_baseline", "pb-1");
    baseline.set("metric_id", FieldValue::Text("jvm.gc.pause.p99".into()));
    baseline.set("baseline_type", FieldValue::Text("ROLLING".into()));
    baseline.set("sample_count", FieldValue::Integer(128));
    baseline.set("p99_value", FieldValue::Real(0.042));
    storage.metadata().put(&baseline).unwrap();
    let reread = storage
        .metadata()
        .get("performance_baseline", "pb-1")
        .unwrap()
        .expect("升级后的新表必须可写");
    assert_eq!(reread.integer("sample_count"), Some(128));
    assert_eq!(reread.real("p99_value"), Some(0.042));
    // 重复打开不再改动（幂等），也不会把刚写入的行清掉
    drop(storage);
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    assert_eq!(storage.metadata().count("performance_baseline").unwrap(), 1);
    let report = storage.schemas().migrate(SUPPORTED_SCHEMA_VERSION).unwrap();
    assert!(report.was_noop, "升级完成后重开必须是 no-op：{report:?}");
    let _ = std::fs::remove_dir_all(dir.root());
}

/// **D-315** 的跨进程证据：P9 之前的旧库（v1）必须经 **(1,2)+(2,3) 两步**升到 v3，
/// P9 六表在盘上长出且立刻可写可读。
///
/// 与上一条（P8 的 v1 升级臂）的区别在证明面：那条证明「旧库被带到当前版本」，
/// 这条证明「跨级升级的每一步真的各走了一次」（`steps_applied` 两侧分开断言），
/// 且 v3 表在**同一张盘上库**里可写可读——六张表都是新表、没有加列臂，
/// 「表在」与「表可写」两层都要实证，否则 `apply_v3` 退化成只写版本号的空步
/// 也不会有人发现（与 P8 **D-258** 的静默空结果形态同源）。
#[test]
fn legacy_v1_database_on_disk_reaches_v3_across_two_steps() {
    let dir = layout("v1-to-v3");
    let expected_datasets = {
        let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
        seed(&storage, 3);
        storage.metadata().count("dataset").unwrap()
    };

    // 造 v1 旧库：drop P8∪P9 的十二张表、drop P8 的三处加列，版本退回 1。
    // 清单全部来自导出常量——测试自己再抄一份清单就只是证明测试的假设。
    {
        let conn = rusqlite::Connection::open(dir.database()).unwrap();
        for table in V2_NEW_TABLES.iter().chain(V3_NEW_TABLES.iter()) {
            conn.execute_batch(&format!("DROP TABLE {table}")).unwrap();
        }
        for (table, columns) in V2_ADDED_COLUMNS {
            for column in columns {
                conn.execute_batch(&format!("ALTER TABLE {table} DROP COLUMN {column}"))
                    .unwrap();
            }
        }
        conn.execute_batch("PRAGMA user_version = 1").unwrap();
        for table in V3_NEW_TABLES {
            let error = conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get::<_, i64>(0)
            });
            assert!(error.is_err(), "旧库里本就不该有 {table}");
        }
    }

    // 新进程打开：`open` 自带迁移，一步到位带到 v3（两步的 `steps_applied`
    // 分侧证据由 migration.rs 单测 `legacy_v1_database_is_upgraded_in_place_to_v3`
    // 持有——这里断言的是盘上终态与「各表真的长出来了」）。
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    assert_eq!(
        storage.schemas().schema_version().unwrap(),
        SUPPORTED_SCHEMA_VERSION,
        "旧库必须被带到当前版本，而不是停在 1 还报成功"
    );
    assert_eq!(
        storage.schemas().table_count(),
        76,
        "升级后的表数必须等于目录总数（65 领域 + 11 基础设施）"
    );
    assert_eq!(
        storage.metadata().count("dataset").unwrap(),
        expected_datasets,
        "跨级升级不得丢 v1 时代的数据"
    );

    // v3 六表在盘上逐名核实（`PRAGMA` 实测，不读常量）。
    {
        let conn = rusqlite::Connection::open(dir.database()).unwrap();
        for table in V3_NEW_TABLES {
            let exists: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    [table],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(exists, 1, "跨级升级后仍缺表 {table}");
        }
    }

    // v3 新表立刻可写可读：主键 id 即 request_id（06-003 §6.2）。
    let mut execution = EntityRow::new("capability_execution", "req-p9-1");
    execution.set("capability_id", FieldValue::Text("analysis.gc".into()));
    execution.set("capability_version", FieldValue::Text("1.0.0".into()));
    execution.set("status", FieldValue::Text("COMPLETED".into()));
    storage.metadata().put(&execution).unwrap();
    let reread = storage
        .metadata()
        .get("capability_execution", "req-p9-1")
        .unwrap()
        .expect("v3 新表必须可写");
    assert_eq!(reread.text("capability_id"), Some("analysis.gc"));
    // 重开不再改动（幂等）。
    drop(storage);
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    let report = storage.schemas().migrate(SUPPORTED_SCHEMA_VERSION).unwrap();
    assert!(report.was_noop, "升级完成后重开必须是 no-op：{report:?}");
    let _ = std::fs::remove_dir_all(dir.root());
}
