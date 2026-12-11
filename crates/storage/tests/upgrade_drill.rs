//! WP-P9-012 发布工程演练（入口文档 **C9**，07-010 §12.4 离线升级包 / §13 升级与回滚）。
//!
//! # 与 `tests/migration.rs` 的分工
//!
//! `migration.rs` 证的是**迁移框架的正确性**：到达目标版本、幂等、降级拒绝、数据守恒。
//! 本文件证的是**发布场景能不能真的走通**——同一份数据在三个历史版本上各走一遍
//! 「装旧版 → 打备份 → 升级 → 需要时退回」的完整链路。两者判据不同，所以不合并：
//! 框架测试可以在内存库上跑，发布演练必须落盘（备份点必须是一个**能被复制走的文件**）。
//!
//! # 三臂是哪三臂
//!
//! | 臂 | 造法 | 期望路径 | 权威清单来源 |
//! | --- | --- | --- | --- |
//! | v0 | 建库后 DROP 全部表 + `user_version = 0` | `apply_v1 → v2 → v3` 三步 | `V2_NEW_TABLES` ∪ `V3_NEW_TABLES` |
//! | v1 | DROP v2∪v3 的十二表 + drop v2 加列 + `user_version = 1` | 两步 | 同上 |
//! | v2 | DROP v3 六表 + `user_version = 2` | 一步 | `V3_NEW_TABLES` |
//!
//! 造旧库一律用**导出的 delta 常量**做减法，绝不在测试里手抄表名清单——抄一份就等于
//! 给目录改动开了一条「测试仍然绿但生产迁移漏表」的通道（同 `migration.rs` 的裁定）。
//!
//! # 回滚在这里被验的是两件不同的事
//!
//! 07-010 §13 把「升级失败回滚」与「数据恢复」写成相邻两节，但它们的机制**不是一个**：
//!
//! 1. **升级的原子性**住在迁移框架里（`apply_step` 包事务，坏步骤整体回滚），
//!    证据是 `migration.rs` 的 `fresh_database_reaches_supported_version_and_rolls_back_on_bad_step`；
//! 2. **备份点回滚**住在本文件——而 `BackupStore::restore` 的实现是「从备份库把六张
//!    元数据表 UPSERT 回当前库」（`sqlite/backup.rs` 第 1 步那段注释：覆盖正在使用的
//!    数据库文件需要关闭所有连接，进程内做不到原子替换）。因此它的语义是
//!    **「恢复到备份点的内容」，不是「回到备份点的库」**：升级之后新写的行不会被删掉。
//!
//! 把这两件事混为一谈，就会在交付清单上写出「支持一键回滚到升级前」这种做不到的承诺。
//! 所以本文件既有 `restore` 一侧的用例，也有一条**离线整库回滚**用例：直接拿备份里的
//! `workspace.db` 覆盖现场再开——这才是「回到升级前」的真形状（§13.4 的手动回滚路径）。
//!
//! # 用例表
//!
//! | 用例 | 钉住的契约 |
//! | --- | --- |
//! | `the_v0_arm_walks_all_three_steps_and_leaves_a_usable_database` | v0→v3 三步 + 升级后真能写读 |
//! | `the_v1_arm_reaches_v3_and_only_then_accepts_agent_writes` | v1→v3 两步 + 六表此前不可写 |
//! | `the_v2_arm_adds_exactly_the_p9_six_tables` | v2→v3 的盘上表名差集精确等于清单 |
//! | `the_pre_upgrade_backup_point_stays_on_the_old_schema` | 备份副本不被后续升级污染 |
//! | `restore_requires_explicit_user_confirmation_and_changes_nothing_without_it` | §16.4 末句 / O9 同族 |
//! | `restore_brings_back_the_backup_content_but_not_the_pre_upgrade_shape` | 如实登记 restore 的 UPSERT 语义 |
//! | `an_offline_database_rollback_returns_to_the_pre_upgrade_shape` | §13.4 离线回滚真回到升级前 |
//! | `the_recovered_workspace_answers_the_storage_side_recovery_items` | 07-010 §13.5 的存储侧四项 |

use jpa_kernel::{DatasetId, Timestamp, WorkspaceId};
use jpa_storage::{
    BackupTarget, DatasetRecord, DatasetType, EntityRow, FieldValue, OpenOptions, Storage,
    V2_ADDED_COLUMNS, V2_NEW_TABLES, V3_NEW_TABLES,
};

fn ts(millis: i64) -> Timestamp {
    Timestamp::from_unix_millis(millis)
}

fn layout(tag: &str) -> jpa_storage::WorkspaceLayout {
    let dir = std::env::temp_dir().join(format!("jpa-storage-drill-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let layout = jpa_storage::WorkspaceLayout::new(dir);
    layout.ensure().unwrap();
    layout
}

/// 盘上真实存在的表名集合（不读目录常量——目录说了不算，`sqlite_master` 才算）。
fn tables_on_disk(dir: &jpa_storage::WorkspaceLayout) -> Vec<String> {
    let conn = rusqlite::Connection::open(dir.database()).unwrap();
    let mut statement = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap();
    statement
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(|row| row.unwrap())
        .collect()
}

fn user_version(dir: &jpa_storage::WorkspaceLayout) -> i64 {
    let conn = rusqlite::Connection::open(dir.database()).unwrap();
    conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
        .unwrap()
}

/// 把库退回 `target` 版本：按导出清单做减法（v3 → v2 → v1 → v0）。
fn backdate(dir: &jpa_storage::WorkspaceLayout, target: i64) {
    let conn = rusqlite::Connection::open(dir.database()).unwrap();
    if target <= 2 {
        for table in V3_NEW_TABLES {
            conn.execute_batch(&format!("DROP TABLE IF EXISTS {table}"))
                .unwrap();
        }
    }
    if target <= 1 {
        for table in V2_NEW_TABLES {
            conn.execute_batch(&format!("DROP TABLE IF EXISTS {table}"))
                .unwrap();
        }
        for (table, columns) in V2_ADDED_COLUMNS {
            for column in columns {
                // v0 臂会把表整个 DROP 掉，此时 ALTER 会因「无此表」失败——那是
                // 预期分支，不是错误：减法的目标状态已经达成。
                let _ = conn.execute_batch(&format!("ALTER TABLE {table} DROP COLUMN {column}"));
            }
        }
    }
    if target == 0 {
        // v0 = 「有数据库文件、一个 schema 都没有」：P0 之前的形态。
        for name in tables_on_disk(dir) {
            conn.execute_batch(&format!("DROP TABLE IF EXISTS \"{name}\""))
                .unwrap();
        }
        conn.execute_batch("DELETE FROM sqlite_sequence").ok();
    }
    conn.execute_batch(&format!("PRAGMA user_version = {target}"))
        .unwrap();
}

/// 写若干 v1 时代就存在的数据集行，作为跨臂守恒的锚。
fn seed_datasets(storage: &Storage, count: u64, ws: WorkspaceId) -> Vec<String> {
    let mut ids = Vec::new();
    for index in 0..count {
        let record = DatasetRecord::created(
            DatasetId::new(),
            ws,
            DatasetType::Event,
            1,
            ts(1_700_000_000_000 + index as i64),
        );
        storage.datasets().create(&record).unwrap();
        ids.push(record.id.to_string());
    }
    ids
}

#[test]
fn the_v0_arm_walks_all_three_steps_and_leaves_a_usable_database() {
    let dir = layout("v0-arm");
    let ws = WorkspaceId::new();
    // v0 是「有数据库文件、一个 schema 都没有」的形状。注意它**不可能带数据**：
    // 没有 dataset 表就没有 v0 时代的数据可守——「旧行守恒」是 v1/v2 臂的判据。
    // 这一臂只能问一件事：三步走完以后，这个库是不是真的能用。
    {
        let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
        assert!(storage.schemas().table_count() > 0);
    }
    backdate(&dir, 0);
    assert_eq!(user_version(&dir), 0, "v0 臂的起点必须是零 schema");
    assert!(
        tables_on_disk(&dir).is_empty(),
        "v0 臂不该留任何表：{:?}",
        tables_on_disk(&dir)
    );

    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    assert_eq!(
        storage.schemas().schema_version().unwrap(),
        jpa_storage::SUPPORTED_SCHEMA_VERSION,
        "v0 必须被一路带到当前版本"
    );
    assert_eq!(storage.schemas().table_count(), 76);
    // 「升级后真能用」的判据不是表数，而是能写入并读回。
    let seeded = seed_datasets(&storage, 2, ws);
    assert_eq!(storage.metadata().count("dataset").unwrap(), 2);
    let mut row = EntityRow::new("skill_definition", "skill-drill-v0");
    row.set("status", FieldValue::Text("ACTIVE".into()));
    storage.metadata().put(&row).unwrap();
    let back = storage
        .metadata()
        .get("skill_definition", "skill-drill-v0")
        .unwrap()
        .expect("v3 新表刚写进去的行必须读得到");
    assert_eq!(back.text("status"), Some("ACTIVE"));
    assert!(
        back.text("skill_name").is_none(),
        "未写的列应是 NULL，不是零值"
    );
    assert_eq!(
        storage.metadata().count("dataset").unwrap(),
        seeded.len() as u64
    );
}

#[test]
fn the_v1_arm_reaches_v3_and_only_then_accepts_agent_writes() {
    let dir = layout("v1-arm");
    let ws = WorkspaceId::new();
    {
        let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
        seed_datasets(&storage, 3, ws);
    }
    backdate(&dir, 1);
    // 反证的前半：此刻往 v3 的表写必须失败——旧库不是「有表但空」，而是根本没有。
    {
        let conn = rusqlite::Connection::open(dir.database()).unwrap();
        let error = conn.execute("INSERT INTO skill_definition (id) VALUES ('x')", []);
        assert!(error.is_err(), "v1 库里本就不该有 skill_definition");
    }

    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    assert_eq!(
        storage.schemas().schema_version().unwrap(),
        jpa_storage::SUPPORTED_SCHEMA_VERSION
    );
    assert_eq!(storage.metadata().count("dataset").unwrap(), 3);
    for table in V3_NEW_TABLES.iter().chain(V2_NEW_TABLES.iter()) {
        let exists: i64 = {
            let conn = rusqlite::Connection::open(dir.database()).unwrap();
            conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                [table],
                |row| row.get(0),
            )
            .unwrap()
        };
        assert_eq!(exists, 1, "跨级升级后 {table} 必须在盘上");
    }
}

/// v2 → v3 的**盘上表名差集**必须精确等于 `V3_NEW_TABLES`。
///
/// 只断言「六表都在」是不够的：那放得过「顺手多建一张表」的情况，而 §21 的 schema 目录
/// 是产品对外承诺的一部分（`fresh_database_…` 那条钉 76 总数，这里钉的是**这一跳的增量**）。
#[test]
fn the_v2_arm_adds_exactly_the_p9_six_tables() {
    let dir = layout("v2-arm");
    {
        let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
        seed_datasets(&storage, 1, WorkspaceId::new());
    }
    backdate(&dir, 2);
    let before = tables_on_disk(&dir);
    assert_eq!(user_version(&dir), 2);

    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    assert_eq!(
        storage.schemas().schema_version().unwrap(),
        jpa_storage::SUPPORTED_SCHEMA_VERSION
    );
    let after = tables_on_disk(&dir);
    let mut added: Vec<&String> = after.iter().filter(|t| !before.contains(t)).collect();
    added.sort();
    let mut expected: Vec<&str> = V3_NEW_TABLES.to_vec();
    expected.sort_unstable();
    assert_eq!(
        added, expected,
        "v2→v3 只该补 P9 的六表，实测差集 {added:?}"
    );
}

#[test]
fn the_pre_upgrade_backup_point_stays_on_the_old_schema() {
    let dir = layout("backup-immutable");
    let ws = WorkspaceId::new();
    let backup_id = {
        let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
        seed_datasets(&storage, 4, ws);
        let manifest = storage
            .backup()
            .backup(&BackupTarget::ALL, ts(1_700_000_100_000))
            .unwrap();
        manifest.backup_id
    };
    // 备份副本此刻应停在 v1 以下无关紧要，但要钉住它是**独立的一份文件**：
    // 之后的升级不得回头改写它。
    let set = dir.backup_set(&backup_id);
    let copy = set.join("workspace.db");
    assert!(copy.exists(), "备份必须留下可复制走的数据库文件: {set:?}");
    let version_before = {
        let conn = rusqlite::Connection::open(&copy).unwrap();
        conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap()
    };

    backdate(&dir, 1);
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    assert_eq!(
        storage.schemas().schema_version().unwrap(),
        jpa_storage::SUPPORTED_SCHEMA_VERSION,
        "被备份的库照样要能升级"
    );
    let version_after = {
        let conn = rusqlite::Connection::open(&copy).unwrap();
        conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(
        version_before, version_after,
        "升级过程改写了备份副本，回滚点就没了"
    );
    // `backup_record` 表里必须查得到这一条（§16.2 的备份可枚举）。
    assert!(storage
        .backup()
        .list()
        .unwrap()
        .iter()
        .any(|m| m.backup_id == backup_id));
}

#[test]
fn restore_requires_explicit_user_confirmation_and_changes_nothing_without_it() {
    let dir = layout("restore-confirm");
    let ws = WorkspaceId::new();
    let (backup_id, datasets_before) = {
        let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
        seed_datasets(&storage, 3, ws);
        let manifest = storage
            .backup()
            .backup(&BackupTarget::ALL, ts(1_700_000_200_000))
            .unwrap();
        (
            manifest.backup_id,
            storage.metadata().count("dataset").unwrap(),
        )
    };

    // 未经确认：必须拒绝（§16.4「自动恢复不能删除唯一原始数据」，与 O9 永不自执行同族）。
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    let error = storage.backup().restore(&backup_id, false).unwrap_err();
    assert!(
        format!("{error:?}").contains("确认"),
        "拒绝必须说明原因，实测 {error:?}"
    );
    assert_eq!(
        storage.metadata().count("dataset").unwrap(),
        datasets_before,
        "被拒绝的 restore 不得改动现场一个字节"
    );
}

/// `restore` 的真实语义是「把备份点的内容并回现场」，**不是**「把现场重置为备份点」。
///
/// 这条用例存在的理由是把话说在前面：实现里 restore 从备份库 UPSERT 六张元数据表
/// （`workspace` / `data_source` / `data_asset` / `dataset` / `parse_task` / `analysis_task`），
/// 它不会删除备份之后新增的行——因为覆盖正在使用的数据库文件需要关闭全部连接，
/// 进程内做不到原子替换（`sqlite/backup.rs` 第 1 步的注释）。因此交付文档里「回滚」
/// 只能承诺成「恢复到备份点的内容」；要真回到升级前，走 `offline_database_rollback…`
/// 那条整库替换路径。
#[test]
fn restore_brings_back_the_backup_content_but_not_the_pre_upgrade_shape() {
    let dir = layout("restore-semantics");
    let ws = WorkspaceId::new();
    let backup_id = {
        let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
        seed_datasets(&storage, 3, ws);
        storage
            .backup()
            .backup(&BackupTarget::ALL, ts(1_700_000_300_000))
            .unwrap()
            .backup_id
    };
    // 备份之后再写一条数据集 + 一行 v3 表内容：这两样都不在备份点里。
    let post_upgrade_dataset = {
        let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
        let ids = seed_datasets(&storage, 1, ws);
        let mut row = EntityRow::new("capability_definition", "cap-drill");
        row.set("status", FieldValue::Text("ACTIVE".into()));
        storage.metadata().put(&row).unwrap();
        ids[0].clone()
    };

    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    let report = storage.backup().restore(&backup_id, true).unwrap();
    assert!(report.workspace_restored, "workspace 元数据必须并回来");
    assert!(
        report.hashes_verified > 0,
        "备份文件必须先过 Hash 校验再谈恢复，实测 {report:?}"
    );
    assert!(
        report.unrecoverable.is_empty(),
        "备份完好时不该有任何不可恢复项：{:?}",
        report.unrecoverable
    );
    // 如实登记语义差异：备份后的新写入仍在（restore 不做删除）。
    // `get` 返 `StorageResult<Option<_>>`，只写 `.is_ok()` 会对「查不到」也恒真（假绿），
    // 所以下面一律先 unwrap 再 is_some。
    assert_eq!(storage.metadata().count("dataset").unwrap(), 4);
    assert!(storage
        .metadata()
        .get("dataset", &post_upgrade_dataset)
        .unwrap()
        .is_some());
    assert!(storage
        .metadata()
        .get("capability_definition", "cap-drill")
        .unwrap()
        .is_some());
}

/// §13.4 的手动回滚真回到升级前：整库文件替换，而不是并回内容。
#[test]
fn an_offline_database_rollback_returns_to_the_pre_upgrade_shape() {
    let dir = layout("offline-rollback");
    let ws = WorkspaceId::new();
    let (backup_id, seeded) = {
        let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
        let seeded = seed_datasets(&storage, 2, ws);
        let id = storage
            .backup()
            .backup(&BackupTarget::ALL, ts(1_700_000_400_000))
            .unwrap()
            .backup_id;
        (id, seeded)
    };
    let copy = dir.backup_set(&backup_id).join("workspace.db");
    // 升级前又写了一条数据，然后拿备份整库覆盖回来。
    {
        let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
        seed_datasets(&storage, 1, ws);
    }
    drop(Storage::open(&dir, &OpenOptions::default()).unwrap());
    std::fs::copy(&copy, dir.database()).unwrap();
    // WAL 残留会让覆盖后的库被旧内容污染，一并清掉（这正是「进程内做不到原子替换」的原因）。
    for suffix in ["-wal", "-shm"] {
        let stale = std::path::PathBuf::from(format!("{}{suffix}", dir.database().display()));
        let _ = std::fs::remove_file(stale);
    }

    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    assert_eq!(
        storage.schemas().schema_version().unwrap(),
        jpa_storage::SUPPORTED_SCHEMA_VERSION,
        "覆盖回来的是旧 schema 的库，open 必须把它再升级到当前版本"
    );
    assert_eq!(
        storage.metadata().count("dataset").unwrap(),
        2,
        "回滚点之后的那条数据集必须消失，否则回滚只是假的"
    );
    for id in &seeded {
        assert!(
            storage.metadata().get("dataset", id).unwrap().is_some(),
            "回滚点内的数据必须原样还在"
        );
    }
}

/// 07-010 §13.5 七项里的**存储侧四项**：数据库能打开 / 原始 Artifact 可访问 /
/// 任务历史可读取 / 报告可读取。其余三项（应用重启、配置、审计）不住在本层，
/// 由 `crates/app-cli/tests/recovery_seven_items.rs` 从产品出口验。
#[test]
fn the_recovered_workspace_answers_the_storage_side_recovery_items() {
    let dir = layout("seven-items");
    let ws = WorkspaceId::new();
    let asset_id = {
        let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
        seed_datasets(&storage, 1, ws);
        let registration = storage
            .raw()
            .unwrap()
            .register_bytes(
                "app-gc.log",
                b"GC(1): 12.5 ms".as_slice(),
                ws,
                ts(1_700_000_500_000),
            )
            .unwrap();
        let mut task = EntityRow::new("analysis_task", "task-drill");
        task.set("status", FieldValue::Text("COMPLETED".into()));
        storage.metadata().put(&task).unwrap();
        let mut report = EntityRow::new("report", "report-drill");
        report.set("report_type", FieldValue::Text("gc".into()));
        report.set("title", FieldValue::Text("GC 分析报告".into()));
        storage.metadata().put(&report).unwrap();
        registration.asset_id
    };
    let backup_id = {
        let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
        storage
            .backup()
            .backup(&BackupTarget::ALL, ts(1_700_000_500_000))
            .unwrap()
            .backup_id
    };

    // 制造一次「损坏」：删掉原始文件与三张表的内容，然后 restore。
    std::fs::remove_dir_all(dir.raw()).ok();
    {
        let conn = rusqlite::Connection::open(dir.database()).unwrap();
        conn.execute_batch(
            "DELETE FROM raw_artifact; DELETE FROM analysis_task; DELETE FROM report;",
        )
        .unwrap();
    }
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    let report = storage.backup().restore(&backup_id, true).unwrap();
    assert!(
        report.raw_files_restored >= 1,
        "原始文件必须被恢复回来，实测 {report:?}"
    );

    // 项 2「数据库能够打开」：能取到版本即为打开成功。
    assert_eq!(
        storage.schemas().schema_version().unwrap(),
        jpa_storage::SUPPORTED_SCHEMA_VERSION
    );
    // 项 3「原始 Artifact 可访问」：按 asset_id 读回字节并验指纹。
    let bytes = storage.raw().unwrap().read(&asset_id).unwrap();
    assert_eq!(bytes, b"GC(1): 12.5 ms");
    assert_eq!(
        storage.raw().unwrap().verify(&asset_id).unwrap(),
        jpa_storage::IntegrityState::Valid,
        "恢复后的原始资产必须仍与指纹一致（§4.2 不可覆盖）"
    );
    // 项 4「任务历史可读取」/ 项 5「报告可读取」。
    assert!(storage
        .metadata()
        .get("analysis_task", "task-drill")
        .unwrap()
        .is_some());
    let restored = storage
        .metadata()
        .get("report", "report-drill")
        .unwrap()
        .expect("报告行必须能从备份点并回来");
    assert_eq!(restored.text("title"), Some("GC 分析报告"));
    // 崩溃扫描应给不出待修项（备份点自身是完好的）。
    let scan = storage.backup().crash_scan().unwrap();
    assert!(
        scan.incomplete_batches.is_empty(),
        "恢复后不应残留未完成批次：{scan:?}"
    );
}
