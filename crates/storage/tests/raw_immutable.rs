//! WP-P2-008 的 **DoD-3 证据文件**（JPA-09-005 §4.2 DoD-3、JPA-07-005 §4.2/§13.3/§19.1）。
//!
//! DoD-3 要求用可复跑的测试证明「原始层真的不可变」，四判据逐条对应下面的测试：
//!
//! 1. 解析写入不得改动 raw —— [`parsing_writes_never_change_the_raw_bytes`]
//! 2. 覆写尝试必须被拒 —— [`direct_overwrite_and_truncate_attempts_are_rejected`]
//! 3. 只读权限位必须生效 —— [`registered_files_are_read_only_on_disk_and_in_metadata`]
//! 4. 重复导入产生新版本而非覆盖 —— [`reimporting_the_same_name_creates_a_new_version`]
//!
//! 放在 `tests/` 而不是单元测试里是刻意的：权限位、`rename` 竞争、符号链接逃逸
//! 只有对真实文件系统取证才算证据，内存仓储会把这些全部假通过。

use jpa_kernel::{DatasetId, Timestamp, WorkspaceId};
use jpa_storage::{
    EntityRow, FieldValue, Fingerprint, IntegrityState, OpenOptions, RawArtifact, Storage,
    WorkspaceLayout, READONLY_MODE,
};

fn ts(millis: i64) -> Timestamp {
    Timestamp::from_unix_millis(millis)
}

fn layout(tag: &str) -> WorkspaceLayout {
    let dir = std::env::temp_dir().join(format!("jpa-storage-raw-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let layout = WorkspaceLayout::new(dir);
    layout.ensure().unwrap();
    layout
}

fn workspace() -> WorkspaceId {
    WorkspaceId::new()
}

/// 一份足够真实的 GC 日志正文（DoD-3 与被测行为无关，内容只要非空且可复算）。
fn gc_log_body(marker: u8, lines: usize) -> Vec<u8> {
    let mut body = String::new();
    body.push_str("[gc,gc,info]\n");
    for index in 0..lines {
        body.push_str(&format!(
            "[{:.6}s][info][gc] GC({}) Pause Young (Normal) (G1 Evacuation Pause) {}M->{}M->{}M {:.3}ms\n",
            (index as f64) / 100.0,
            index,
            index * 3 + usize::from(marker),
            index * 2,
            index,
            (index as f64) / 7.0,
        ));
    }
    body.into_bytes()
}

/// 把「解析产物」写进受派层：元数据行 + 列式 part。这两条是解析阶段唯一会落盘的写入。
fn run_parse_side_effects(storage: &Storage, raw_asset_id: &str, rows: usize) {
    let dataset_id = DatasetId::new();
    for index in 0..rows {
        let mut row = EntityRow::new("event_record", format!("ev-{index}"));
        row.set("event_type", FieldValue::Text("gc_pause".into()));
        row.set("start_time", FieldValue::Integer(1_000 + index as i64));
        row.set("duration_ns", FieldValue::Integer(index as i64 * 1_000));
        // 来源回溯链：解析结果必须能指回 raw 资产（§17.1 第 4 项）
        row.set("raw_record_id", FieldValue::Text(raw_asset_id.into()));
        storage.metadata().put(&row).unwrap();
    }
    let engine = storage
        .columnar(dataset_id, 1, "event_record", ts(1_700_000_000_000))
        .expect("磁盘工作区必须提供列式引擎");
    let rows: Vec<EntityRow> = (0..rows as u32)
        .map(|index| {
            let mut row = EntityRow::new("event_record", format!("col-{index}"));
            row.set("event_type", FieldValue::Text("gc_pause".into()));
            row.set("start_time", FieldValue::Integer(i64::from(index) * 1_000));
            row.set("raw_record_id", FieldValue::Text(raw_asset_id.into()));
            row
        })
        .collect();
    engine
        .write(
            &format!("datasets/event/{dataset_id}/v1/part-0.jcol"),
            "event_record",
            &rows,
            64,
            ts(1_700_000_000_000),
        )
        .expect("解析产物写入列式必须成功");
}

/// DoD-3 第 1 项：登记 → 跑一遍解析写入 → raw 的 SHA-256 与长度逐字节不变。
#[test]
fn parsing_writes_never_change_the_raw_bytes() {
    let dir = layout("parse-immutable");
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    let raw = storage.raw().unwrap();
    let ws = workspace();
    let payload = gc_log_body(7, 400);

    let registration = raw
        .register_bytes("app-gc.log", &payload, ws, ts(1_700_000_000_000))
        .unwrap();
    let path = dir.root().join(&registration.relative_path);
    let before = Fingerprint::of_file(&path).unwrap();
    assert_eq!(
        before.sha256, registration.fingerprint,
        "登记指纹必须等于实算值"
    );
    assert_eq!(before.size_bytes, payload.len() as u64);

    run_parse_side_effects(&storage, &registration.asset_id, 120);

    let after = Fingerprint::of_file(&path).unwrap();
    assert_eq!(after, before, "解析写入改动了原始文件，DoD-3 直接失效");
    assert_eq!(raw.read(&registration.asset_id).unwrap(), payload);
    assert_eq!(
        raw.verify(&registration.asset_id).unwrap(),
        IntegrityState::Valid,
        "跑过解析之后 raw 仍应判定为可信"
    );
    // 派生层确实写了东西：否则上面的「raw 没变」只是因为什么都没干
    assert_eq!(storage.metadata().count("event_record").unwrap(), 120);
    assert!(path.exists());
    let _ = std::fs::remove_dir_all(dir.root());
}

/// DoD-3 第 2 项：任何直接改写手段（覆盖写 / 打开通道追加 / rename 替换）都必须失败。
#[test]
fn direct_overwrite_and_truncate_attempts_are_rejected() {
    let dir = layout("overwrite-refused");
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    let raw = storage.raw().unwrap();
    let ws = workspace();
    let payload = gc_log_body(1, 60);
    let registration = raw
        .register_bytes("app-gc.log", &payload, ws, ts(1_700_000_000_000))
        .unwrap();
    let path = dir.root().join(&registration.relative_path);

    #[cfg(unix)]
    {
        // root 可以无视 POSIX 位，此时改判「内容仍然一致」而不是假装拒绝成功
        let privileged = std::process::Command::new("id")
            .args(["-u"])
            .output()
            .map(|out| String::from_utf8_lossy(&out.stdout).trim() == "0")
            .unwrap_or(false);
        if !privileged {
            let write_err = std::fs::write(&path, b"tampered").expect_err("覆盖写必须被拒");
            assert_eq!(
                write_err.kind(),
                std::io::ErrorKind::PermissionDenied,
                "拒绝原因必须是权限而不是碰巧的其它错误: {write_err}"
            );
            let open_err = std::fs::OpenOptions::new()
                .write(true)
                .open(&path)
                .expect_err("以写方式打开必须被拒");
            assert_eq!(open_err.kind(), std::io::ErrorKind::PermissionDenied);
            // truncate 走的是同一条权限判定，单独列出以证明不是「只挡了 create」
            let truncate_err = std::fs::File::options()
                .write(true)
                .truncate(true)
                .open(&path)
                .expect_err("截断打开必须被拒");
            assert_eq!(truncate_err.kind(), std::io::ErrorKind::PermissionDenied);
        }
    }

    // 即便绕过了权限位（例如手工 chmod），登记侧也不接受同名替换：
    // 目标已存在且非空时 `publish_to` 走 `ImmutableReject`，绝不 `rename` 覆盖。
    let intruder = gc_log_body(9, 5);
    let second = raw
        .register_bytes("app-gc.log", &intruder, ws, ts(1_700_000_001_000))
        .unwrap();
    assert_ne!(
        second.relative_path, registration.relative_path,
        "同名不同内容必须避让成新版本，而不是撞回原路径"
    );
    assert_eq!(
        Fingerprint::of_file(&path).unwrap(),
        Fingerprint::of_bytes(&payload),
        "原文件内容必须一字未动"
    );
    assert_eq!(
        raw.verify(&registration.asset_id).unwrap(),
        IntegrityState::Valid
    );
    let _ = std::fs::remove_dir_all(dir.root());
}

/// DoD-3 第 3 项：权限位真正落到 0444 量级（无任何写位），且库里存的是实测值。
#[test]
fn registered_files_are_read_only_on_disk_and_in_metadata() {
    let dir = layout("readonly");
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    let raw = storage.raw().unwrap();
    let ws = workspace();
    let payload = gc_log_body(3, 20);
    let registration = raw
        .register_bytes("heap.hprof", &payload, ws, ts(1_700_000_000_000))
        .unwrap();
    let path = dir.root().join(&registration.relative_path);

    // 常量本身就不该含写位：否则「等于常量」这个断言毫无意义
    assert_eq!(READONLY_MODE & 0o222, 0, "只读模板自带写位");
    assert_eq!(
        registration.mode,
        jpa_storage::mode_of(&path).unwrap(),
        "登记里的权限位必须来自实测而不是声明"
    );

    let actual = u32::from_str_radix(&registration.mode, 8).expect("权限位必须是八进制文本");
    assert_eq!(
        actual & 0o222,
        0,
        "{} 仍有写位（{:o}），§19.1 未生效",
        path.display(),
        actual
    );

    let row = storage
        .metadata()
        .get("raw_artifact", &registration.asset_id)
        .unwrap()
        .expect("登记必须落 raw_artifact 表");
    let artifact = RawArtifact::from_row(&row).unwrap();
    assert!(artifact.is_read_only(), "{artifact:?}");
    assert_eq!(artifact.fingerprint, registration.fingerprint);
    assert_eq!(artifact.size_bytes, payload.len() as u64);
    // 分类落位：.hprof → raw/collected（§4.2 目录布局）
    assert!(
        registration.relative_path.starts_with("raw/collected/"),
        "落位分类不符: {}",
        registration.relative_path
    );
    // 登记同时写进 data_asset，供 §17.1 的来源校验使用
    assert!(storage
        .metadata()
        .get("data_asset", &registration.asset_id)
        .unwrap()
        .is_some());
    let _ = std::fs::remove_dir_all(dir.root());
}

/// DoD-3 第 4 项（§13.3）：同名重复导入产生 `xxx-v2.ext`，旧版本原样保留。
#[test]
fn reimporting_the_same_name_creates_a_new_version() {
    let dir = layout("new-version");
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    let raw = storage.raw().unwrap();
    let ws = workspace();

    let first_bytes = gc_log_body(1, 40);
    let second_bytes = gc_log_body(2, 40);
    assert_ne!(first_bytes, second_bytes, "两次导入内容必须不同");

    let first = raw
        .register_bytes("app-gc.log", &first_bytes, ws, ts(1_700_000_000_000))
        .unwrap();
    let second = raw
        .register_bytes("app-gc.log", &second_bytes, ws, ts(1_700_000_060_000))
        .unwrap();
    let third = raw
        .register_bytes("app-gc.log", &gc_log_body(3, 40), ws, ts(1_700_000_120_000))
        .unwrap();

    assert!(!first.deduplicated && !second.deduplicated && !third.deduplicated);
    // 首份保留原名，后续同名导入逐次追加版本号，且都落在同一分类目录下
    assert!(
        first.relative_path.ends_with("/app-gc.log"),
        "首次导入应保持原文件名: {}",
        first.relative_path
    );
    assert!(
        first.relative_path.starts_with("raw/stream/"),
        ".log 必须落 stream 分类: {}",
        first.relative_path
    );
    assert!(
        second.relative_path.ends_with("/app-gc-v2.log"),
        "重复导入应产生 -v2 版本名: {}",
        second.relative_path
    );
    assert!(
        third.relative_path.ends_with("/app-gc-v3.log"),
        "第三次导入应是 -v3: {}",
        third.relative_path
    );
    assert_eq!(
        second
            .relative_path
            .rsplit('/')
            .nth(1)
            .expect("路径必须带工作区目录段"),
        first
            .relative_path
            .rsplit('/')
            .nth(1)
            .expect("路径必须带工作区目录段"),
        "同一工作区的版本必须并排放，不能散到别的目录去"
    );
    assert_ne!(first.asset_id, second.asset_id);
    assert_ne!(first.fingerprint, second.fingerprint);

    // 三份物理副本互不覆盖，内容各自成立
    for (registration, expected) in [(&first, &first_bytes), (&second, &second_bytes)] {
        assert_eq!(
            &raw.read(&registration.asset_id).unwrap(),
            expected,
            "{} 的内容被后续导入影响",
            registration.relative_path
        );
    }
    assert_eq!(raw.list(ws).unwrap().len(), 3, "必须看到三个版本");
    assert_eq!(
        raw.exists_with_fingerprint(&second.fingerprint)
            .unwrap()
            .as_deref(),
        Some(second.asset_id.as_str()),
        "按指纹反查必须命中新版本"
    );
    assert_eq!(storage.metadata().count("raw_artifact").unwrap(), 3);
    let _ = std::fs::remove_dir_all(dir.root());
}

/// 同内容重复导入必须命中去重：不产生第二份副本，也不新建登记。
#[test]
fn identical_content_is_deduplicated_without_a_second_copy() {
    let dir = layout("dedup");
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    let raw = storage.raw().unwrap();
    let ws = workspace();
    let payload = gc_log_body(5, 30);

    let first = raw
        .register_bytes("dup.log", &payload, ws, ts(1_700_000_000_000))
        .unwrap();
    let second = raw
        .register_bytes("dup.log", &payload, ws, ts(1_700_000_001_000))
        .unwrap();

    assert!(!first.deduplicated, "首次导入不算去重命中");
    assert!(second.deduplicated, "同内容必须命中去重: {second:?}");
    assert_eq!(first.asset_id, second.asset_id);
    assert_eq!(first.relative_path, second.relative_path);
    assert_eq!(raw.list(ws).unwrap().len(), 1, "去重不得留下第二份文件");
    assert_eq!(storage.metadata().count("raw_artifact").unwrap(), 1);
    let _ = std::fs::remove_dir_all(dir.root());
}

/// 删除是唯一允许的「变更」，但它必须过证据链闸门（§4.2/§25.3）。
#[test]
fn removal_requires_an_empty_evidence_chain() {
    let dir = layout("remove");
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    let raw = storage.raw().unwrap();
    let ws = workspace();
    let payload = gc_log_body(2, 12);
    let registration = raw
        .register_bytes("evidence.log", &payload, ws, ts(1_700_000_000_000))
        .unwrap();
    let path = dir.root().join(&registration.relative_path);

    let error = raw
        .remove(&registration.asset_id, false)
        .expect_err("证据链非空时必须拒绝删除");
    assert!(
        matches!(error.failure, jpa_storage::StorageFailure::Conflict(_)),
        "必须是明确的冲突而不是含糊失败: {error:?}"
    );
    assert!(path.exists(), "被拒的删除不能顺手删掉文件");

    assert!(raw.remove(&registration.asset_id, true).unwrap());
    assert!(!path.exists(), "授权删除必须带走物理文件");
    assert!(storage
        .metadata()
        .get("raw_artifact", &registration.asset_id)
        .unwrap()
        .is_none());
    assert!(storage
        .metadata()
        .get("data_asset", &registration.asset_id)
        .unwrap()
        .is_none());
    // 资产已不存在时不得凭空造出一个「校验通过」
    raw.verify(&registration.asset_id)
        .expect_err("未登记的资产必须报错而不是返回 Valid");
    let _ = std::fs::remove_dir_all(dir.root());
}

/// 登记的相对路径不得被符号链接劫持到工作区之外（§4.2 路径约束）。
#[test]
#[cfg(unix)]
fn symlinked_raw_path_refuses_to_hand_out_bytes() {
    use std::os::unix::fs::symlink;

    let dir = layout("symlink");
    let outside =
        std::env::temp_dir().join(format!("jpa-storage-raw-outside-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&outside);
    std::fs::create_dir_all(&outside).unwrap();
    let secret = outside.join("secret.log");
    std::fs::write(&secret, b"outside the workspace").unwrap();

    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    let raw = storage.raw().unwrap();
    let registration = raw
        .register_bytes("ok.log", b"inside", workspace(), ts(1_700_000_000_000))
        .unwrap();
    let path = dir.root().join(&registration.relative_path);

    // 只读位挡的是写，不挡 unlink：替换成指向工作区外的符号链接后，
    // 读取入口必须靠路径归属判定拦下来（否则 raw 层成了任意文件读取的原语）。
    let _ = std::fs::remove_file(&path);
    symlink(&secret, &path).unwrap();

    let error = raw
        .read(&registration.asset_id)
        .expect_err("符号链接逃逸必须被拒");
    assert!(
        matches!(error.failure, jpa_storage::StorageFailure::Integrity(..)),
        "必须报完整性问题: {error:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&secret).unwrap(),
        "outside the workspace",
        "拒绝不得顺手读走外部内容"
    );

    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_dir_all(&outside);
    let _ = std::fs::remove_dir_all(dir.root());
}
