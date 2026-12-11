//! WP-P2-009 集成测试：自研分块列式文件的**写读无损**与**谓词下推生效**
//! （JPA-07-005 §8/§11.6/§12.3、ADR-004 D1/D3、计划 §8 line 77）。
//!
//! 下推断言为什么必须拿 [`jpa_storage::ScanReport`] 的块计数：`rows` 变少了只能
//! 证明「过滤器生效」，证明不了「没把整块读进来」。而 `blocks_decoded < blocks_total`
//! 若只写在实现里就永远只是 review 时的口头承诺，所以它是对外契约字段。
//!
//! 每个「下推生效」的断言都配一条**反向**断言（谓词命中所有块时不得少读），
//! 再加一条与全量读出的逐行暴力比对——跳过逻辑最危险的故障是静默丢行，
//! 只断言「跳了多少块」是检不出「跳错了」的。

use jpa_kernel::{DatasetId, Timestamp, WorkspaceId};
use jpa_storage::{
    ColumnFilter, DatasetFileEntry, DatasetManifest, DatasetRecord, DatasetType, EntityRow,
    FieldValue, FilterOp, IntegrityTarget, OpenOptions, Storage, StorageFailure, WorkspaceLayout,
    SUPPORTED_SCHEMA_VERSION,
};

fn ts(millis: i64) -> Timestamp {
    Timestamp::from_unix_millis(millis)
}

fn layout(tag: &str) -> WorkspaceLayout {
    let dir =
        std::env::temp_dir().join(format!("jpa-storage-columnar-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let layout = WorkspaceLayout::new(dir);
    layout.ensure().unwrap();
    layout
}

/// 打开一个磁盘工作区（列式句柄绑数据集，由调用方按需取）。
fn engine(tag: &str) -> (WorkspaceLayout, Storage, DatasetId) {
    let dir = layout(tag);
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    let dataset_id = DatasetId::new();
    (dir, storage, dataset_id)
}

/// 六类列一次覆盖：主键 / 单调整数 / 循环整数 / 文本 / 浮点 / BLOB / 可空文本。
///
/// `event_time` 单调递增是刻意设计的：块级 min/max 因此互不相交，下推才有可判定的
/// 跳过证据。`thread_id` 与 `kind` 每块都出现，用来证明「不该跳的块没被跳掉」。
fn rows(count: u32) -> Vec<EntityRow> {
    (0..count)
        .map(|index| {
            let mut row = EntityRow::new("event", format!("e{index}"));
            row.set("event_time", FieldValue::Integer(i64::from(index) * 1_000));
            row.set("thread_id", FieldValue::Integer(i64::from(index % 4)));
            row.set("kind", FieldValue::Text(format!("k{}", index % 3)));
            row.set("ratio", FieldValue::Real(f64::from(index) / 4.0));
            row.set("digest", FieldValue::Blob(vec![index as u8, 7, 9]));
            if index % 2 == 0 {
                row.set("note", FieldValue::Text(format!("n{index}")));
            }
            row
        })
        .collect()
}

/// 逐行比对用的稳定键。
fn ids(rows: &[EntityRow]) -> Vec<String> {
    rows.iter()
        .map(|row| row.id().unwrap().to_string())
        .collect()
}

/// 写入 `count` 行到 `relative_path`，返回累积清单。
fn write_part(
    storage: &Storage,
    dataset_id: DatasetId,
    relative_path: &str,
    count: u32,
) -> DatasetManifest {
    let engine = storage
        .columnar(dataset_id, 1, "event", ts(0))
        .expect("列式句柄");
    engine
        .write(relative_path, "event", &rows(count), 64, ts(1))
        .unwrap_or_else(|error| panic!("写入 {relative_path} 失败: {error}"))
}

#[test]
fn every_field_value_survives_the_write_read_round_trip() {
    let (dir, storage, dataset_id) = engine("lossless");
    let path = "datasets/event/ds/v1/part-0.jcol";
    let written = rows(640);
    let manifest = write_part(&storage, dataset_id, path, 640);

    assert_eq!(manifest.record_count, 640, "清单必须记满 640 行");
    assert_eq!(manifest.files.len(), 1);
    assert!(manifest.verify().is_consistent(), "{manifest:?}");
    assert_eq!(
        manifest.files[0].block_count, 10,
        "640 行 / 64 行一块 = 10 块"
    );

    let engine = storage.columnar(dataset_id, 1, "event", ts(0)).unwrap();
    let read = engine.scan(&manifest, &[], &[]).unwrap();
    assert_eq!(read.len(), 640);
    for (index, (before, after)) in written.iter().zip(read.iter()).enumerate() {
        assert_eq!(&before.fields, &after.fields, "第 {index} 行写读不无损");
    }
    // 单点抽查四类值：整数 / 文本 / 浮点 / BLOB / 可空列的缺席
    assert_eq!(read[5].integer("event_time"), Some(5_000));
    assert_eq!(read[5].text("kind"), Some("k2"));
    assert_eq!(read[5].real("ratio"), Some(1.25));
    assert_eq!(
        read[5].get("digest"),
        Some(&FieldValue::Blob(vec![5, 7, 9])),
        "BLOB 不得在往返中被当成文本"
    );
    assert_eq!(
        read[5].get("note"),
        None,
        "奇数行没有 note：读回来必须仍然缺席，而不是补一个 NULL"
    );
    assert_eq!(read[4].text("note"), Some("n4"));
    // 清单与实际不符必须拒读，而不是返回少一半的结果（§11.6）
    let mut lying = manifest.clone();
    lying.files[0].record_count = 999;
    let error = engine
        .scan(&lying, &[], &[])
        .expect_err("清单谎报行数必须被拒");
    assert!(
        matches!(
            error.failure,
            StorageFailure::Integrity(jpa_storage::IntegrityTarget::RecordCount, _)
        ),
        "{error}"
    );
    let _ = std::fs::remove_dir_all(dir.root());
}

/// §12.3 谓词下推：正向证明「跳了块」，反向证明「没跳错」。
#[test]
fn predicate_pushdown_skips_blocks_without_losing_rows() {
    let (dir, storage, dataset_id) = engine("pushdown");
    let path = "datasets/event/ds/v1/part-0.jcol";
    let manifest = write_part(&storage, dataset_id, path, 640);
    let engine = storage.columnar(dataset_id, 1, "event", ts(0)).unwrap();

    // 基准：全量读出的行数与内容
    let baseline = engine.scan_report(&manifest, &[], &[]).unwrap();
    assert_eq!(baseline.blocks_total, 10);
    assert_eq!(baseline.blocks_decoded, 10, "无谓词时必须全读");
    assert_eq!(baseline.rows.len(), 640);
    assert_eq!(baseline.records_in_file, 640);
    // 目录未命中的 schema 会被标成 `inferred:` 前缀：文件必须自证「这份列定义是推出来的」
    assert_eq!(baseline.schema_id, "inferred:event");

    // ① 时间窗只落在第 0 块（第 0 块覆盖 0..63_000ms，其余块起点都 > 5_000）
    let narrow = engine
        .scan_report(
            &manifest,
            &[ColumnFilter::time_range("event_time", 0, 5_000)],
            &[],
        )
        .unwrap();
    assert_eq!(narrow.rows.len(), 6, "0..=5000ms 共 6 个事件");
    assert_eq!(narrow.blocks_total, 10);
    assert_eq!(
        narrow.blocks_decoded, 1,
        "只该解码 1 块，实际 {} —— 下推没生效",
        narrow.blocks_decoded
    );
    assert_eq!(narrow.blocks_skipped(), 9);
    assert_eq!(narrow.skip_permille(), 900, "跳过比例应按千分比可断言");

    // ② 完全不相交的时间窗：一块都不许解码，而且必须确实返回空
    let empty = engine
        .scan_report(
            &manifest,
            &[ColumnFilter::time_range(
                "event_time",
                10_000_000,
                20_000_000,
            )],
            &[],
        )
        .unwrap();
    assert!(empty.rows.is_empty());
    assert_eq!(empty.blocks_decoded, 0, "不相交谓词必须整文件跳过");
    assert_eq!(empty.blocks_skipped(), 10);

    // ③ 反向证据：命中散布在每一块的谓词，一块都不许被跳掉
    let spread = engine
        .scan_report(&manifest, &[ColumnFilter::integer("thread_id", 2)], &[])
        .unwrap();
    assert_eq!(spread.blocks_decoded, 10, "每块都含 thread_id=2，不得跳块");
    let brute: Vec<String> = baseline
        .rows
        .iter()
        .filter(|row| row.integer("thread_id") == Some(2))
        .map(|row| row.id().unwrap().to_string())
        .collect();
    assert_eq!(ids(&spread.rows), brute, "下推结果必须等于全量暴力过滤");
    assert_eq!(spread.rows.len(), 160);

    // ④ Ne 的跳过方向与 Eq 相反（区间不含该值说明整块都满足 Ne）
    let ne = engine
        .scan_report(
            &manifest,
            &[ColumnFilter {
                column: "kind".to_string(),
                op: FilterOp::Ne(FieldValue::Text("k0".into())),
            }],
            &[],
        )
        .unwrap();
    let brute_ne: Vec<String> = baseline
        .rows
        .iter()
        .filter(|row| row.text("kind") != Some("k0"))
        .map(|row| row.id().unwrap().to_string())
        .collect();
    assert_eq!(ids(&ne.rows), brute_ne, "Ne 不得静默丢行");

    // ⑤ IS NULL 只看可空列：缺席行等于 SQL 里的 NULL
    let nulls = engine
        .scan_report(&manifest, &[ColumnFilter::is_null("note")], &[])
        .unwrap();
    assert_eq!(nulls.rows.len(), 320, "奇数行 320 条没有 note");
    assert!(nulls.rows.iter().all(|row| row.get("note").is_none()));

    // ⑥ 多个谓词是合取，且下推取交集
    let both = engine
        .scan_report(
            &manifest,
            &[
                ColumnFilter::time_range("event_time", 0, 200_000),
                ColumnFilter::text("kind", "k1"),
            ],
            &[],
        )
        .unwrap();
    let brute_both: Vec<String> = baseline
        .rows
        .iter()
        .filter(|row| {
            row.integer("event_time").unwrap_or(0) <= 200_000 && row.text("kind") == Some("k1")
        })
        .map(|row| row.id().unwrap().to_string())
        .collect();
    assert_eq!(ids(&both.rows), brute_both);
    assert!(
        both.blocks_decoded < both.blocks_total,
        "200_000ms 只覆盖前 4 块，必须体现为跳块: {both:?}"
    );
    let _ = std::fs::remove_dir_all(dir.root());
}

/// 列裁剪：投影只回要的列；写错列名必须报错而不是静默返回全量。
#[test]
fn projection_narrows_columns_and_unknown_columns_are_rejected() {
    let (dir, storage, dataset_id) = engine("projection");
    let path = "datasets/event/ds/v1/part-0.jcol";
    let manifest = write_part(&storage, dataset_id, path, 128);
    let engine = storage.columnar(dataset_id, 1, "event", ts(0)).unwrap();

    let projection = vec!["event_time".to_string()];
    let read = engine.scan(&manifest, &[], &projection).unwrap();
    assert_eq!(read.len(), 128);
    assert!(
        read.iter().all(|row| row.columns().len() == 1),
        "投影后每行只该剩一列: {:?}",
        read[0]
    );
    assert_eq!(read[7].integer("event_time"), Some(7_000));

    // 投影 + 谓词：谓词列不在投影里也必须能判定（否则下推会静默放行）
    let mixed = engine
        .scan(
            &manifest,
            &[ColumnFilter::integer("thread_id", 1)],
            &projection,
        )
        .unwrap();
    assert_eq!(mixed.len(), 32, "128 行里 thread_id=1 占四分之一");
    assert!(mixed.iter().all(|row| row.columns().len() == 1));

    let bad_filter = engine
        .scan(&manifest, &[ColumnFilter::integer("nope", 1)], &[])
        .expect_err("不存在的谓词列必须报错");
    assert!(
        matches!(
            bad_filter.failure,
            StorageFailure::Integrity(jpa_storage::IntegrityTarget::Schema, _)
        ),
        "{bad_filter}"
    );
    assert!(
        engine.scan(&manifest, &[], &["nope".to_string()]).is_err(),
        "不存在的投影列同样必须报错"
    );
    let _ = std::fs::remove_dir_all(dir.root());
}

/// `inspect` 只读块尾与头区就要给出块数与统计（`doctor` 用它报规模，不解析负载）。
#[test]
fn inspect_reports_blocks_and_zone_map_stats_without_decoding() {
    let (dir, storage, dataset_id) = engine("inspect");
    let path = "datasets/event/ds/v1/part-0.jcol";
    write_part(&storage, dataset_id, path, 320);
    let engine = storage.columnar(dataset_id, 1, "event", ts(0)).unwrap();

    let blocks = engine.inspect(path).unwrap();
    assert_eq!(blocks.len(), 5, "320 行 / 64 = 5 块");
    assert!(blocks.iter().all(|block| block.record_count == 64));
    assert!(blocks.iter().all(|block| block.raw_bytes > 0));
    // 压缩必须真的省了字节，否则 §8.4 的 deflate 只是形式
    assert!(
        blocks
            .iter()
            .all(|block| block.compressed_bytes <= block.raw_bytes),
        "存在膨胀块: {blocks:?}"
    );
    assert!(blocks.iter().all(|block| block.crc32 != 0));
    let first = &blocks[0];
    let time_stats = first
        .stats
        .iter()
        .find(|(column, _, _)| column == "event_time")
        .expect("必须带 event_time 的 min/max，否则无法下推");
    assert_eq!(time_stats.1, FieldValue::Integer(0));
    assert_eq!(time_stats.2, FieldValue::Integer(63_000));
    let _ = std::fs::remove_dir_all(dir.root());
}

/// §8.5 小文件合并：行数守恒、行序守恒、旧文件不删、清单原子切换。
#[test]
fn compaction_merges_parts_without_losing_rows_or_order() {
    let dir = layout("compact");
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    let dataset_id = DatasetId::new();
    // 同一个句柄连续写三份，模拟「小文件堆积」（每句都新建句柄就测不到累积语义）
    let engine = storage.columnar(dataset_id, 1, "event", ts(0)).unwrap();
    let mut manifest = DatasetManifest::new(dataset_id, 1, "event", ts(0));
    for (index, path) in [
        "datasets/event/ds/v1/small-a.jcol",
        "datasets/event/ds/v1/small-b.jcol",
        "datasets/event/ds/v1/small-c.jcol",
    ]
    .iter()
    .enumerate()
    {
        manifest = engine
            .write(path, "event", &rows(64), 64, ts(10 + index as i64))
            .unwrap();
    }
    assert_eq!(manifest.files.len(), 3, "三次写入必须累积进同一份清单");
    assert_eq!(manifest.record_count, 192);

    let outcome = engine
        .compact(
            &[
                "datasets/event/ds/v1/small-a.jcol".to_string(),
                "datasets/event/ds/v1/small-b.jcol".to_string(),
            ],
            "datasets/event/ds/v1/merged.jcol",
            128,
            ts(20),
        )
        .unwrap();
    assert_eq!(outcome.rows_read, 128, "两个 64 行文件合并应读入 128 行");
    assert_eq!(outcome.blocks, 1, "合并后块数必须下降");
    assert_eq!(outcome.superseded.len(), 2);
    assert_eq!(outcome.output.record_count, 128);

    let merged = &outcome.manifest;
    assert_eq!(merged.files.len(), 2, "两个输入被一个输出顶替");
    assert_eq!(merged.record_count, 192, "合并不得改变总行数");
    assert!(merged.verify().is_consistent(), "{merged:?}");
    assert!(!merged
        .files
        .iter()
        .any(|file| file.relative_path.ends_with("small-a.jcol")));
    assert!(merged
        .files
        .iter()
        .any(|file| file.relative_path.ends_with("merged.jcol")));
    // 旧文件仍在盘上：§8.5 要求合并不能打断正在跑的查询
    for superseded in &outcome.superseded {
        assert!(
            dir.root().join(superseded).exists(),
            "{superseded} 不该被删"
        );
    }

    // 合并后内容逐行等于「a 全部 + b 全部」的原始顺序
    let read = engine.scan(merged, &[], &[]).unwrap();
    assert_eq!(read.len(), 192);
    let expected: Vec<String> = (0..64)
        .chain(0..64)
        .chain(0..64)
        .map(|index| format!("e{index}"))
        .collect();
    assert_eq!(ids(&read), expected, "合并必须保持输入顺序");
    let merged_only = engine
        .scan(merged, &[], &["event_time".to_string(), "kind".to_string()])
        .unwrap();
    assert!(merged_only.iter().all(|row| row.columns().len() == 2));

    // 合并且换清单后，旧句柄的累积器已同步：再写不会把被顶替的 part 加回去
    let after = engine
        .write(
            "datasets/event/ds/v1/part-late.jcol",
            "event",
            &rows(64),
            64,
            ts(30),
        )
        .unwrap();
    assert_eq!(after.record_count, 256);
    assert!(!after
        .files
        .iter()
        .any(|file| file.relative_path.ends_with("small-a.jcol")));
    let _ = std::fs::remove_dir_all(dir.root());
}

/// 合并的输入必须受约束：空集合、越清单的文件、覆盖既有 part 都要被拒。
#[test]
fn compaction_refuses_invalid_selection() {
    let (dir, storage, dataset_id) = engine("compact-guard");
    let path = "datasets/event/ds/v1/small-a.jcol";
    let manifest = write_part(&storage, dataset_id, path, 64);
    let engine = storage.columnar(dataset_id, 1, "event", ts(0)).unwrap();
    assert_eq!(manifest.files.len(), 1);

    let empty = engine
        .compact(&[], "datasets/event/ds/v1/out.jcol", 64, ts(5))
        .expect_err("空输入不构成合并");
    assert!(
        matches!(empty.failure, StorageFailure::Policy(_)),
        "{empty}"
    );

    let alien = engine
        .compact(
            &[path.to_string(), "datasets/never-listened.jcol".to_string()],
            "datasets/event/ds/v1/out.jcol",
            64,
            ts(5),
        )
        .expect_err("清单外的文件不得被合并");
    assert!(
        matches!(alien.failure, StorageFailure::NotFound(_)),
        "{alien}"
    );

    let self_overlap = engine
        .compact(&[path.to_string()], path, 64, ts(5))
        .expect_err("输出同时是输入等于要求覆盖自身");
    assert!(
        matches!(self_overlap.failure, StorageFailure::ImmutableReject(_)),
        "{self_overlap}"
    );

    // 已发布的 part 不可覆盖：这是 §4.2 禁令在列式层的等价物
    let overwrite = engine
        .write(path, "event", &rows(64), 64, ts(6))
        .expect_err("同名 part 不得覆盖");
    assert!(
        matches!(overwrite.failure, StorageFailure::ImmutableReject(_)),
        "{overwrite}"
    );
    assert_eq!(
        engine.scan(&manifest, &[], &[]).unwrap().len(),
        64,
        "被拒的写入不得污染已发布文件"
    );
    let _ = std::fs::remove_dir_all(dir.root());
}

/// 损坏与截断的列式文件必须报错，绝不能被当成「读到的行少了但也算数」。
#[test]
fn corrupted_and_truncated_files_are_refused() {
    let (dir, storage, dataset_id) = engine("corrupt");
    let path = "datasets/event/ds/v1/part-0.jcol";
    let manifest = write_part(&storage, dataset_id, path, 640);
    let engine = storage.columnar(dataset_id, 1, "event", ts(0)).unwrap();
    let file = dir.root().join(path);
    let original = std::fs::read(&file).unwrap();

    // ① 截断尾部：连文件尾都读不出来
    std::fs::write(&file, &original[..original.len() - 6]).unwrap();
    let error = engine
        .scan(&manifest, &[], &[])
        .expect_err("截断的文件不得当成合法文件返回空结果");
    drop(error);
    // ② 文件尾魔数被换：结构校验必须发现
    let mut mutated = original.clone();
    let magic_at = mutated.len() - 4;
    mutated[magic_at..].copy_from_slice(b"XXXX");
    std::fs::write(&file, &mutated).unwrap();
    assert!(
        engine.scan(&manifest, &[], &[]).is_err(),
        "尾魔数错误必须报错"
    );
    // ③ 块负载位翻转：整块 CRC 罩住负载，读到时必须炸
    let mut flipped = original.clone();
    let target = flipped.len() / 2;
    flipped[target] ^= 0xFF;
    std::fs::write(&file, &flipped).unwrap();
    let error = engine
        .scan(&manifest, &[], &[])
        .expect_err("块 CRC 必须捕获位翻转");
    assert!(
        matches!(
            error.failure,
            StorageFailure::Integrity(jpa_storage::IntegrityTarget::FileHash, _)
        ),
        "{error}"
    );
    // ④ 清单指向盘上不存在的文件：要一次性列出全部缺失项
    let mut missing = manifest.clone();
    missing.files[0].relative_path = "datasets/event/ds/v1/gone.jcol".to_string();
    let error = engine
        .scan_report(&missing, &[], &[])
        .expect_err("缺文件必须报错");
    assert!(
        matches!(
            error.failure,
            StorageFailure::Integrity(jpa_storage::IntegrityTarget::FileHash, _)
        ),
        "{error}"
    );
    assert!(format!("{error}").contains("gone.jcol"), "{error}");

    // 恢复原文件后仍能正常读出，证明上面的失败是文件问题而非句柄被写坏
    std::fs::write(&file, &original).unwrap();
    assert_eq!(engine.scan(&manifest, &[], &[]).unwrap().len(), 640);
    let _ = std::fs::remove_dir_all(dir.root());
}

/// §11.5 提交点：句柄绑定的数据集版本与清单不符时必须拒绝扫描与提交。
#[test]
fn manifests_are_bound_to_one_dataset_version() {
    let (dir, storage, dataset_id) = engine("identity");
    let path = "datasets/event/ds/v1/part-0.jcol";
    let manifest = write_part(&storage, dataset_id, path, 64);

    // 另一个数据集版本的句柄拿去扫别人的清单 → 身份校验拦下
    let other = DatasetId::new();
    let intruder = storage.columnar(other, 1, "event", ts(0)).unwrap();
    let error = intruder
        .scan(&manifest, &[], &[])
        .expect_err("跨数据集使用清单必须被拒");
    assert!(
        matches!(
            error.failure,
            StorageFailure::Integrity(jpa_storage::IntegrityTarget::DatasetVersion, _)
        ),
        "{error}"
    );

    // 空清单（导入没匹配到任何记录）是合法事实，不得当成存储故障；
    // 但「清单说有文件、盘上没有」必须拦住——这才叫提交点（§11.5）。
    let blank = DatasetManifest::new(dataset_id, 1, "event", ts(0));
    assert!(
        blank.ensure_ready_to_commit().is_ok(),
        "0 行是数据事实而不是存储错误"
    );
    let empty_record = DatasetRecord::created(
        dataset_id,
        WorkspaceId::new(),
        DatasetType::Event,
        SUPPORTED_SCHEMA_VERSION,
        ts(0),
    );
    storage
        .commit_manifest(&empty_record, &blank)
        .expect("空结果版本应当可以提交");
    assert_eq!(
        storage
            .datasets()
            .get(dataset_id)
            .unwrap()
            .map(|record| record.record_count),
        Some(0)
    );

    let phantom_id = DatasetId::new();
    let entry = DatasetFileEntry::columnar("datasets/event/ds/v1/nope.jcol", 1, 1, "sha256:aa");
    let mut phantom = DatasetManifest::new(phantom_id, 1, "event", ts(0));
    phantom.push_file(entry);
    let record = DatasetRecord::created(
        phantom_id,
        WorkspaceId::new(),
        DatasetType::Event,
        SUPPORTED_SCHEMA_VERSION,
        ts(0),
    );
    assert!(
        phantom.ensure_ready_to_commit().is_ok(),
        "纯内存自检看不缺文件"
    );
    let error = storage
        .commit_manifest(&record, &phantom)
        .expect_err("盘上没有的文件不能被提交成已就绪");
    assert!(
        matches!(
            error.failure,
            StorageFailure::Integrity(IntegrityTarget::FileHash, _)
        ),
        "{error}"
    );
    assert!(format!("{error}").contains("nope.jcol"), "{error}");
    assert_eq!(
        storage.datasets().get(phantom_id).unwrap(),
        None,
        "提交失败不得留下半成品版本"
    );

    // 版本号不对同样拦住：清单说 v7，要提交的记录还是 v1
    let mut mismatch = manifest.clone();
    mismatch.version = 7;
    let error = storage
        .commit_manifest(&empty_record, &mismatch)
        .expect_err("清单版本与记录版本不符必须被拒");
    assert!(
        matches!(
            error.failure,
            StorageFailure::Integrity(IntegrityTarget::Manifest, _)
        ),
        "{error}"
    );
    let _ = std::fs::remove_dir_all(dir.root());
}
