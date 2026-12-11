//! 07-010 §13.5 恢复验证七项的**产品出口**臂（WP-P9-012 / 入口文档 **C9**、**D-344**）。
//!
//! # 为什么这一半必须住在 app-cli
//!
//! 七项里有四项（原始 Artifact、任务历史、报告、配置）是**用户视角**的可读性，只有真入口
//! 能证明：`crates/storage/tests/upgrade_drill.rs` 验的是存储侧的四项，它拿不到
//! 「应用能不能重新启动」，也拿不到「配置在下一次进程里还在不在」。两侧合起来才是七项，
//! 缺任何一侧都只是形式通过。
//!
//! # 演练链（每一步都是真进程、真盘）
//!
//! ```text
//! ① jpa data import <GC 夹具>     → workspace.db 落 raw_artifact + dataset，raw/ 落只读文件
//! ② jpa task submit --type demo   → tasks.sqlite3 落任务历史
//! ③ jpa report snapshot / doctor  → 出报告、写审计
//! ④ Storage::backup(ALL)          → 取得可复制走的备份点（备份副本必须停在备份那一刻）
//! ⑤ 再 import 一份                → 制造「回滚点之后写入」的东西
//! ⑥ cp 备份库覆盖 live 库 + 清 WAL → §13.4 的手动回滚
//! ⑦ 重新起进程逐项验              → 七项
//! ```
//!
//! # 一个必须说出口的边界（不是本文件的失败，是产品的边界）
//!
//! `BackupTarget::Database` 覆盖的是 `WorkspaceLayout::database()`，即 `workspace.db`；
//! 任务历史住在**另一个文件** `tasks.sqlite3`（`config.task_db_path`），它**不在七类备份
//! 对象之内**（JPA-07-005 §16.1 的七类里没有它）。因此本演练给出的回滚**不给跨库一致点**：
//! 回滚后任务历史会比数据集新。测试对此不断言「任务数也回到备份点」——那会是一个产品
//! 做不到的承诺；它断言的是「任务历史仍然可读取且不报错」，并把差异登记在
//! `docs/reports/JPA-P9-入口门禁判定与合规偏差.md` 的 **D-344**。
//!
//! # 用例表
//!
//! | 用例 | §13.5 项 | 真出口 |
//! | --- | --- | --- |
//! | `config_written_by_one_process_is_read_back_by_the_next` | 6 配置可恢复 | `jpa config set` → 新进程 `config get` |
//! | `the_offline_rollback_leaves_the_original_artifacts_readable` | 3 原始 Artifact 可访问 | `data import` 的 asset_id + `data inspect` |
//! | `the_rolled_back_workspace_still_serves_history_and_reports` | 2/4/5 库可开、任务史可读、报告可读 | `version` + `task list` + `report snapshot` |
//! | `the_application_restarts_after_rollback_with_an_intact_audit_trail` | 1/7 应用能重启、审计完整 | `doctor` 退出码 + `audit.jsonl` 逐行解析 |

use std::path::{Path, PathBuf};

use assert_cmd::Command;
use jpa_storage::{BackupTarget, OpenOptions, Storage, WorkspaceLayout};
use serde_json::Value;

fn jpa(dir: &Path) -> Command {
    let mut cmd = Command::cargo_bin("jpa").expect("jpa 二进制必须存在");
    cmd.arg("--data-dir").arg(dir).arg("--json").arg("--quiet");
    cmd
}

/// 跑一条命令并把 `data` 取出来（envelope 形态）。
fn data_of(args: &[&str], dir: &Path) -> Value {
    let mut cmd = jpa(dir);
    cmd.args(args);
    let assertion = cmd.assert().success();
    let stdout = assertion.get_output().stdout.clone();
    let envelope: Value = serde_json::from_slice(&stdout)
        .unwrap_or_else(|err| panic!("`jpa {args:?}` 的 stdout 必须是 JSON: {err}"));
    assert!(
        envelope["ok"].as_bool().unwrap_or(false),
        "`jpa {args:?}` 必须成功: {envelope}"
    );
    envelope["data"].clone()
}

/// 备份点的数据库副本（§13.4 手动回滚要复制的就是这一份）。
fn backup_database(layout: &WorkspaceLayout, backup_id: &str) -> PathBuf {
    let copy = layout.backup_set(backup_id).join("workspace.db");
    assert!(copy.exists(), "备份必须留下可复制走的库文件: {copy:?}");
    copy
}

/// 建现场并打备份，返回 `(工作目录, 备份 id, 导入拿到的 asset_id)`。
fn build_scene_and_back_up(dir: &Path) -> (String, PathBuf) {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace 根必须可定位")
        .join("tests/fixtures/gclog/GD-P30-synthetic-poc16-case-gc/raw/gc.log");
    assert!(fixture.exists(), "GC 夹具必须在位: {fixture:?}");
    let imported = data_of(&["data", "import", &fixture.to_string_lossy()], dir);
    let asset_id = imported["asset_id"]
        .as_str()
        .expect("import 必须回报 asset_id")
        .to_string();
    data_of(
        &[
            "task",
            "submit",
            "--type",
            "demo",
            "--cpu-busy",
            "20",
            "--wait",
            "30",
        ],
        dir,
    );
    data_of(&["doctor"], dir);

    let layout = WorkspaceLayout::new(dir);
    let storage = Storage::open(&layout, &OpenOptions::default()).unwrap();
    let manifest = storage
        .backup()
        .backup(&BackupTarget::ALL, jpa_kernel::Timestamp::now())
        .unwrap();
    let copy = backup_database(&layout, &manifest.backup_id);
    (asset_id, copy)
}

/// **项 6 配置可恢复**。
///
/// 这条用例是入口文档 **D-344** 的正面证据。修之前它是红的：`set_config` 在装载未命中
/// 文件时把配置写到 `<data_dir>/config.json`，而读侧候选只看 `~/.jpa` 与项目目录，且
/// 入口层随后用 `AppConfig::with_data_dir(..)`（带 `..Self::default()`）整体替换已装载的
/// 配置——于是「写进去成功、读回来是内置默认」。这里同时钉两件事：值能跨进程读回，
/// 以及 `--data-dir` 不得把**其它**键抹回默认。
#[test]
fn config_written_by_one_process_is_read_back_by_the_next() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    // 先记一个内置默认值，作为「不许被抹掉」的对照。
    let before = data_of(&["config", "get", "budget.cpu_units"], root);
    let cpu_units = before["value"].to_string();
    assert_eq!(
        cpu_units, "\"8\"",
        "内置默认 budget.cpu_units 应是 8，实测 {cpu_units}"
    );

    data_of(&["config", "set", "log_level", "debug"], root);
    data_of(&["config", "set", "budget.max_concurrent_tasks", "2"], root);

    // 新进程（不是同一 service 实例）读回——这才是「可恢复」的判据。
    assert_eq!(
        data_of(&["config", "get", "log_level"], root)["value"].as_str(),
        Some("debug"),
        "配置写进去了但下一个进程读不到（D-344 的写读不对称）"
    );
    assert_eq!(
        data_of(&["config", "get", "budget.max_concurrent_tasks"], root)["value"].as_str(),
        Some("2"),
        "嵌套键的持久化必须与顶层键同样可恢复"
    );
    // 未被改动的键不许因为 `--data-dir` 而回到默认。
    assert_eq!(
        data_of(&["config", "get", "budget.cpu_units"], root)["value"].to_string(),
        cpu_units,
        "--data-dir 不得顺带把用户层的其它配置抹回内置默认"
    );
    // 生效层必须真的记为用户文件层，且指向的就是本实例的 `<data_dir>/config.json`——
    // 「写了但从不读」会在这里暴露（layers 是人读 summary 数组，不是对象数组）。
    let show = data_of(&["config", "show"], root);
    let layers: Vec<&str> = show["layers"]
        .as_array()
        .map(|rows| rows.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let user_layer = layers
        .iter()
        .find(|row| row.starts_with("user [生效]"))
        .copied()
        .unwrap_or_default();
    assert!(
        user_layer.contains("config.json"),
        "用户层必须命中的数据目录里那份配置，实测层记录 {layers:?}"
    );
}

/// **项 3 原始 Artifact 可访问**（回滚之后）。
#[test]
fn the_offline_rollback_leaves_the_original_artifacts_readable() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (asset_id, backup_db) = build_scene_and_back_up(root);
    let raw_dir = root.join("raw");
    let before = std::fs::read_dir(&raw_dir)
        .map(|it| it.count())
        .unwrap_or(0);
    assert!(before >= 1, "import 必须把原始文件收进 raw/: {raw_dir:?}");

    // 回滚点之后再导一份，然后把库整个换回备份点。
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace 根")
        .join("tests/fixtures/gclog/GD-S03-jdk21-darwin-arm64-young-gc/raw");
    let extra = std::fs::read_dir(&fixture).ok().and_then(|it| {
        it.filter_map(|e| e.ok())
            .map(|e| e.path())
            .find(|p| p.is_file())
    });
    if let Some(path) = &extra {
        let mut cmd = jpa(root);
        // 第二份导入允许因格式识别失败而非零退出：本用例只关心「回滚点之后的写入存在」。
        let _ = cmd.arg("data").arg("import").arg(path).assert();
    }
    std::fs::copy(&backup_db, root.join("workspace.db")).unwrap();
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(PathBuf::from(format!(
            "{}{suffix}",
            root.join("workspace.db").display()
        )));
    }

    // 回滚后：按 import 当时回报的 asset_id 再走一次产品出口，原始数据必须仍寻得到。
    let layout = WorkspaceLayout::new(root);
    let storage = Storage::open(&layout, &OpenOptions::default()).unwrap();
    let bytes = storage
        .raw()
        .and_then(|raw| raw.read(&asset_id))
        .unwrap_or_else(|err| panic!("回滚后按 asset_id 读原始资产必须成功: {err:?}"));
    assert!(!bytes.is_empty(), "原始 Artifact 不得是空字节");
    assert_eq!(
        storage.raw().unwrap().verify(&asset_id).unwrap(),
        jpa_storage::IntegrityState::Valid,
        "回滚后的原始资产必须指纹一致**且仍带只读保护**（restore 少置只读会退化成 PARTIAL，D-344）"
    );
    // 文件仍在盘上（§4.2 不可覆盖在回滚路径上也成立）：字节非空已由 read 的指纹校验保证。
    let on_disk = std::fs::read_dir(&raw_dir)
        .map(|it| it.count())
        .unwrap_or(0);
    assert!(
        on_disk >= before,
        "回滚不得把 raw/ 里的文件弄丢：回滚前 {before} 项，现在 {on_disk} 项"
    );
}

/// **项 2 数据库能打开 / 项 4 任务历史可读取 / 项 5 报告可读取**。
#[test]
fn the_rolled_back_workspace_still_serves_history_and_reports() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (_asset_id, backup_db) = build_scene_and_back_up(root);
    std::fs::copy(&backup_db, root.join("workspace.db")).unwrap();
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(PathBuf::from(format!(
            "{}{suffix}",
            root.join("workspace.db").display()
        )));
    }

    // 项 2：回滚后第一次开库必须成功，并且被自动带到当前 schema（升级是幂等的）。
    let version = data_of(&["version"], root);
    assert_eq!(
        version["database_schema_version"].as_u64(),
        Some(jpa_storage::SUPPORTED_SCHEMA_VERSION as u64),
        "回滚带回来的旧库必须能被重新升级到位"
    );
    // 项 4：任务历史可读取。这里只断言「可读且不报错」——任务库不在备份对象内（见文件头）。
    let tasks = data_of(&["task", "list"], root);
    assert!(
        tasks["tasks"].is_array() && tasks["count"].as_u64().is_some(),
        "task list 必须给出可数的历史，实测 {tasks}"
    );
    assert!(
        tasks["tasks"]
            .as_array()
            .map(|v| !v.is_empty())
            .unwrap_or(false),
        "刚提交过 demo 任务，历史里不该是空表"
    );
    // 项 5：报告可读取。`report snapshot` 是 json_only 出口（无 envelope），按顶层取。
    let assertion = jpa(root).arg("report").arg("snapshot").assert().success();
    let report: Value = serde_json::from_slice(&assertion.get_output().stdout)
        .expect("report snapshot 必须产出 JSON 报告");
    assert!(
        report.as_object().map(|m| !m.is_empty()).unwrap_or(false),
        "报告不得是空对象"
    );
}

/// **项 1 应用能重新启动 / 项 7 审计记录完整**。
#[test]
fn the_application_restarts_after_rollback_with_an_intact_audit_trail() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let (_asset_id, backup_db) = build_scene_and_back_up(root);
    let audit = root.join("audit.jsonl");
    let lines_before = std::fs::read_to_string(&audit)
        .map(|text| text.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0);
    assert!(
        lines_before > 0,
        "doctor / import / submit 都要留审计痕迹: {audit:?}"
    );

    std::fs::copy(&backup_db, root.join("workspace.db")).unwrap();
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(PathBuf::from(format!(
            "{}{suffix}",
            root.join("workspace.db").display()
        )));
    }

    // 项 1：回滚之后应用必须能重新启动，且自检不再报「打不开」。
    let doctor = data_of(&["doctor"], root);
    let failed: Vec<&str> = doctor["checks"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter(|r| r["status"].as_str() == Some("FAIL"))
                .filter_map(|r| r["name"].as_str())
                .collect()
        })
        .unwrap_or_default();
    assert!(failed.is_empty(), "回滚后自检出现硬失败项: {failed:?}");
    assert_eq!(
        doctor["checks"]
            .as_array()
            .map(|rows| rows.len())
            .unwrap_or(0),
        17,
        "自检项必须齐全（17 项），回滚不该让某一项消失"
    );

    // 项 7：审计记录完整——每行都必须是合法 JSON，且回滚后的新进程继续往里写。
    let text = std::fs::read_to_string(&audit).unwrap();
    let mut lines = 0_usize;
    for (index, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let parsed: Value = serde_json::from_str(line)
            .unwrap_or_else(|err| panic!("审计第 {} 行不是合法 JSON: {err}\n{line}", index + 1));
        assert!(
            parsed.get("action").is_some() && parsed.get("outcome").is_some(),
            "审计事件必须带动作与结论: {parsed}"
        );
        lines += 1;
    }
    assert!(
        lines >= lines_before,
        "审计是只增记录，回滚不得截断它：回滚前 {lines_before} 条，现在 {lines} 条"
    );
}
