//! WP-P2-009 集成测试：列式后端**抽象层**本身（JPA-07-005 §7/§8、ADR-004、计划 §8 line 77）。
//!
//! 与 `crates/storage/tests/columnar_roundtrip.rs` 的分工是刻意的：那个文件证
//! 「自研分块文件格式写读无损 + 下推生效」，属 §8 的文件布局层；本文件证 **§7 的
//! 后端契约**——即「Arrow 的定位以 trait 保留」这句话是否真的成立：
//!
//! 1. 后端经 `dyn ColumnarBackend` 分派可用（对象安全，没漏方法）；
//! 2. 未实装的 Arrow 接入位**每个入口都报错**，不返回空清单/空结果冒充成功；
//! 3. 换后端不改批次语义（[`DataBatch`] 的七个字段与 [`BatchCommit`] 状态机一致）；
//! 4. 行数/归属/schema 三处冲突必须显式失败——它们是「静默丢数」仅有的入口。
//!
//! ④ 里的行数与归属冲突在真实 `ColumnarEngine` 上无法触发（它本来就正确），
//! 因此本文件自带一个**说谎的 store**：守护测试若不覆盖故障注入，那些 guard
//! 分支就是永远不会执行的死代码，看着像防护实际无效。

use jpa_data_format::{
    ArrowBackend, BackendAvailability, BackendFailure, BackendKind, BatchCommit, ChunkedBackend,
    ColumnPayload, ColumnType, ColumnarBackend, DataBatch, PushdownEvidence, ScanOutcome, ScanPlan,
    SchemaField, TableSchema,
};
use jpa_kernel::{DatasetId, Timestamp};
use jpa_storage::{
    BlockSummary, ColumnFilter, ColumnarStore, CompactionOutcome, DatasetManifest, EntityRow,
    FieldValue, FilterOp, OpenOptions, ScanReport, Storage, StorageResult, WorkspaceLayout,
};

fn ts(millis: i64) -> Timestamp {
    Timestamp::from_unix_millis(millis)
}

fn layout(tag: &str) -> WorkspaceLayout {
    let dir =
        std::env::temp_dir().join(format!("jpa-format-columnar-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let layout = WorkspaceLayout::new(dir);
    layout.ensure().unwrap();
    layout
}

/// 与 `storage` 侧同构的六列 schema（`event_time` 必填，供下推与必填列校验）。
///
/// 「低基数」列用 `Utf8` + 枚举域表达（`ColumnType` 没有 Arrow 的 LowCardinality
/// 变体，靠值域声明才能判定「新增枚举值」是否兼容）。
fn schema(version: u32, id: &str) -> TableSchema {
    TableSchema::new(
        id,
        "event",
        version,
        vec![
            SchemaField::required("event_time", ColumnType::TimestampNanos),
            SchemaField::required("entity_kind", ColumnType::Utf8),
            SchemaField::optional("thread_id", ColumnType::Int64),
            SchemaField::optional("kind", ColumnType::Utf8).with_enum_values(vec![
                "k0".into(),
                "k1".into(),
                "k2".into(),
            ]),
            SchemaField::optional("ratio", ColumnType::Double),
            SchemaField::optional("note", ColumnType::Utf8).with_unit("1"),
        ],
    )
    .expect("schema 构造应成功")
}

/// `>=` 条件（`ColumnFilter` 只提供 eq/text/integer/time_range/is_null 五个
/// 便捷构造器，`Gte` 得手工组 —— 下推证据断言离不开它）。
fn gte(column: &str, value: i64) -> ColumnFilter {
    ColumnFilter {
        column: column.to_string(),
        op: FilterOp::Gte(FieldValue::Integer(value)),
    }
}

fn row(index: u32) -> EntityRow {
    let mut row = EntityRow::new("event", format!("e{index}"));
    row.set("event_time", FieldValue::Integer(i64::from(index) * 1_000));
    row.set("entity_kind", FieldValue::Text("event".to_string()));
    row.set("thread_id", FieldValue::Integer(i64::from(index % 4)));
    row.set("kind", FieldValue::Text(format!("k{}", index % 3)));
    row.set("ratio", FieldValue::Real(f64::from(index) / 4.0));
    if index % 2 == 0 {
        row.set("note", FieldValue::Text(format!("n{index}")));
    }
    row
}

fn batch(table: &TableSchema, id: &str, from: u32, to: u32) -> DataBatch {
    DataBatch::from_rows(
        "ds-1",
        id,
        table,
        "src-1",
        (from..to).map(row).collect::<Vec<_>>(),
    )
}

/// 一个**会说谎**的列式 store：把行数或数据集归属改掉，用来验证 guard 分支。
///
/// 带生命周期参数而不是 `'static`：`Storage::columnar()` 返回的是借用句柄
/// `Box<dyn ColumnarStore + '_>`，写死 `'static` 会逼着测试把 storage 泄露出去。
struct LyingStore<'a> {
    inner: Box<dyn ColumnarStore + 'a>,
    /// 报出的行数偏移（0 = 不篡改）
    row_shift: u64,
    /// 报出的数据集归属偏移（true = 换成另一个 id）
    swap_dataset: bool,
}

impl ColumnarStore for LyingStore<'_> {
    fn write(
        &self,
        relative_path: &str,
        schema_id: &str,
        rows: &[EntityRow],
        target_block_rows: u32,
        at: Timestamp,
    ) -> StorageResult<DatasetManifest> {
        let mut manifest =
            self.inner
                .write(relative_path, schema_id, rows, target_block_rows, at)?;
        // 篡改**文件条目**的行数：`ColumnarEngine::write` 返回的是数据集级
        // 累计清单，只改 `manifest.record_count` 测不到后端的逐文件守卫。
        if self.row_shift > 0 {
            if let Some(entry) = manifest
                .files
                .iter_mut()
                .find(|entry| entry.relative_path == relative_path)
            {
                entry.record_count += self.row_shift;
            }
            manifest.record_count += self.row_shift;
        }
        if self.swap_dataset {
            manifest.dataset_id = DatasetId::new();
        }
        Ok(manifest)
    }

    fn scan(
        &self,
        manifest: &DatasetManifest,
        filters: &[ColumnFilter],
        projection: &[String],
    ) -> StorageResult<Vec<EntityRow>> {
        self.inner.scan(manifest, filters, projection)
    }

    fn scan_report(
        &self,
        manifest: &DatasetManifest,
        filters: &[ColumnFilter],
        projection: &[String],
    ) -> StorageResult<ScanReport> {
        self.inner.scan_report(manifest, filters, projection)
    }

    fn inspect(&self, relative_path: &str) -> StorageResult<Vec<BlockSummary>> {
        self.inner.inspect(relative_path)
    }

    fn compact(
        &self,
        inputs: &[String],
        output: &str,
        target_block_rows: u32,
        at: Timestamp,
    ) -> StorageResult<CompactionOutcome> {
        self.inner.compact(inputs, output, target_block_rows, at)
    }
}

/// 一个直接拒绝一切的 store（证明后端把下层错误如实上传，不吞）。
struct BrokenStore;

impl ColumnarStore for BrokenStore {
    fn write(
        &self,
        _relative_path: &str,
        _schema_id: &str,
        _rows: &[EntityRow],
        _target_block_rows: u32,
        _at: Timestamp,
    ) -> StorageResult<DatasetManifest> {
        Err(
            jpa_storage::StorageFailure::Unsupported("磁盘满了（测试注入）".to_string())
                .into_storage("test.write"),
        )
    }

    fn scan(
        &self,
        _manifest: &DatasetManifest,
        _filters: &[ColumnFilter],
        _projection: &[String],
    ) -> StorageResult<Vec<EntityRow>> {
        Ok(Vec::new())
    }

    fn inspect(&self, _relative_path: &str) -> StorageResult<Vec<BlockSummary>> {
        Ok(Vec::new())
    }

    fn compact(
        &self,
        _inputs: &[String],
        _output: &str,
        _target_block_rows: u32,
        _at: Timestamp,
    ) -> StorageResult<CompactionOutcome> {
        Err(
            jpa_storage::StorageFailure::Unsupported("未实装（测试注入）".to_string())
                .into_storage("test.compact"),
        )
    }
}

#[test]
fn backend_trait_is_object_safe_and_both_kinds_are_reachable() {
    // 「Arrow 定位以 trait 保留」的最低要求：两者能在同一集合里被同等对待
    let dir = layout("object-safe");
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    let dataset_id = DatasetId::new();
    let store = storage
        .columnar(dataset_id, 1, "event.v1", ts(1_795_876_134_000))
        .unwrap();
    let chunked = ChunkedBackend::new(
        &*store,
        dataset_id,
        1,
        schema(1, "event.v1"),
        "datasets/events/part-",
    );
    let backends: Vec<Box<dyn ColumnarBackend>> =
        vec![Box::new(ArrowBackend::new()), Box::new(chunked)];
    let kinds: Vec<BackendKind> = backends.iter().map(|backend| backend.kind()).collect();
    assert_eq!(kinds, vec![BackendKind::Arrow, BackendKind::ChunkedNative]);
    let availability: Vec<&str> = backends
        .iter()
        .map(|backend| backend.availability().label())
        .collect();
    assert_eq!(availability, vec!["NOT_COMPARABLE", "AVAILABLE"]);
    assert!(!backends[0].availability().is_available());
    assert!(backends[1].availability().is_available());
    let _ = std::fs::remove_dir_all(dir.root());
}

#[test]
fn unimplemented_arrow_never_fakes_success_through_the_trait() {
    // 计划 §0/R-22：离线拿不到 Arrow，接入位必须**报错**而不是空成功
    let mut backend: Box<dyn ColumnarBackend> = Box::new(ArrowBackend::new());
    let table = schema(1, "event.v1");
    let mut pending = batch(&table, "b-1", 0, 10);
    let write = backend.write(&mut pending, ts(1_795_876_134_000));
    let finish = backend.finish();
    let scan = backend.scan(&ScanPlan::default());
    assert!(matches!(
        write,
        Err(BackendFailure::BackendUnavailable { .. })
    ));
    assert!(matches!(
        finish,
        Err(BackendFailure::BackendUnavailable { .. })
    ));
    assert!(matches!(
        scan,
        Err(BackendFailure::BackendUnavailable { .. })
    ));
    assert_eq!(
        pending.commit,
        BatchCommit::Pending,
        "失败写入不得改批次状态"
    );
    assert!(pending.file_location.is_none());
    let availability = backend.availability();
    assert!(
        matches!(availability, BackendAvailability::NotComparable { .. }),
        "不可用原因必须是可判定的枚举而不是布尔"
    );
    assert!(!BackendKind::Arrow.implemented_in_p2());
}

#[test]
fn chunked_backend_writes_and_scans_through_the_trait() {
    let dir = layout("roundtrip");
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    let dataset_id = DatasetId::new();
    let store = storage
        .columnar(dataset_id, 1, "event.v1", ts(1_795_876_134_000))
        .unwrap();
    let table = schema(1, "event.v1");
    let mut backend = ChunkedBackend::new(
        &*store,
        dataset_id,
        1,
        table.clone(),
        "datasets/events/part-",
    )
    .with_target_block_rows(4);
    // 分两批写，验证清单累加与 file_location 回填
    let mut first = batch(&table, "b-1", 0, 8);
    let mut second = batch(&table, "b-2", 8, 20);
    backend.write(&mut first, ts(1_795_876_134_000)).unwrap();
    backend.write(&mut second, ts(1_795_876_135_000)).unwrap();
    for record in [&first, &second] {
        assert_eq!(record.commit, BatchCommit::Committed);
        let path = record
            .file_location
            .as_deref()
            .expect("写入成功必须给出文件位置");
        assert!(
            path.starts_with("datasets/events/part-"),
            "位置须是相对路径: {path}"
        );
        assert!(path.ends_with(".col"), "列式文件后缀: {path}");
    }
    assert_eq!(backend.rows_written(), 20);
    assert_eq!(backend.files().len(), 2, "两批各出一个文件");
    let manifests = backend.finish().unwrap();
    assert_eq!(
        manifests.len(),
        1,
        "store 给出的是数据集级累计清单，后端不得把它当逐批次清单累加"
    );
    let written = &manifests[0];
    assert_eq!(written.record_count, 20, "清单行数必须等于两批之和");
    assert_eq!(written.files.len(), 2);
    assert_eq!(written.dataset_id, dataset_id);
    assert_eq!(written.version, 1);
    // `storage` 对未登记进目录的 schema 会重命名为 `inferred:<id>`；
    // 后端必须识别这种形态（否则读不回自己写的东西），同时要能被调用方查到。
    assert_eq!(written.schema_id, "inferred:event.v1");
    assert!(backend.schema_inferred(), "推断布局这件事必须可观测");
    // 全量读回：逐行比对，防「跳过逻辑静默丢行」
    let all = backend
        .scan(&ScanPlan::new(written.clone()))
        .expect("扫描应成功");
    assert_eq!(all.rows.len(), 20, "跨文件读回必须拿到两批全部行");
    let times: Vec<i64> = all
        .rows
        .iter()
        .map(|row| match row.fields.get("event_time") {
            Some(FieldValue::Integer(value)) => *value,
            other => panic!("event_time 缺失或类型不对: {other:?}"),
        })
        .collect();
    assert_eq!(
        times,
        (0..20)
            .map(|index| i64::from(index) * 1_000)
            .collect::<Vec<_>>()
    );
    let _ = std::fs::remove_dir_all(dir.root());
}

#[test]
fn pushdown_is_observable_through_the_backend_and_matches_brute_force() {
    let dir = layout("pushdown");
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    let dataset_id = DatasetId::new();
    let store = storage
        .columnar(dataset_id, 1, "event.v1", ts(1_795_876_134_000))
        .unwrap();
    let table = schema(1, "event.v1");
    // 块下限：`storage` 会把低于 `MIN_BLOCK_ROWS`(64) 的目标抬到 64（§8.2
    // 「分区粒度应避免过细」），所以要多块就必须写足够多的行——40 行只能得到 1 块，
    // 那种场景下「跳块」根本无从证明。这里写 320 行→5 块。
    let mut backend = ChunkedBackend::new(
        &*store,
        dataset_id,
        1,
        table.clone(),
        "datasets/events/part-",
    )
    .with_target_block_rows(64);
    let mut payload = batch(&table, "b-1", 0, 320);
    let expected: Vec<i64> = (0..320i64).map(|index| index * 1_000).collect();
    let manifests = {
        backend.write(&mut payload, ts(1_795_876_134_000)).unwrap();
        backend.finish().unwrap()
    };
    let manifest = manifests[0].clone();
    // 只要 event_time >= 160_000：前两个块（0..63、64..127）应整块跳过
    let plan = ScanPlan::new(manifest.clone()).with_filter(gte("event_time", 160_000));
    let outcome: ScanOutcome = backend.scan(&plan).unwrap();
    let got: Vec<i64> = outcome
        .rows
        .iter()
        .map(|row| match row.fields.get("event_time") {
            Some(FieldValue::Integer(value)) => *value,
            other => panic!("event_time 缺失: {other:?}"),
        })
        .collect();
    assert_eq!(
        got,
        expected
            .iter()
            .copied()
            .filter(|value| *value >= 160_000)
            .collect::<Vec<_>>(),
        "下推结果必须与逐行暴力过滤完全一致"
    );
    let evidence: PushdownEvidence = outcome.evidence;
    assert!(evidence.reported(), "后端必须给出块统计，否则下推不可证");
    assert_eq!(evidence.blocks_total, 5, "320 行 / 64 行块 = 5 块");
    assert_eq!(evidence.blocks_decoded, 3, "只该读相交的 3 块");
    assert!(
        evidence.blocks_skipped() > 0,
        "有块被跳过才算下推生效: {evidence:?}"
    );
    assert!(evidence.blocks_decoded < evidence.blocks_total);
    // 反向断言：命中所有块时不得少读（否则「跳过」是坏逻辑）
    let all = backend
        .scan(&ScanPlan::new(manifest.clone()).with_filter(gte("event_time", i64::MIN)))
        .unwrap();
    assert_eq!(all.rows.len(), 320);
    assert_eq!(all.evidence.blocks_decoded, all.evidence.blocks_total);
    assert_eq!(all.evidence.blocks_skipped(), 0);
    // 投影 + limit：截断必须显式报告，不能让调用方以为读完了
    let limited = backend
        .scan(
            &ScanPlan::new(manifest)
                .with_projection(&["event_time"])
                .with_limit(3),
        )
        .unwrap();
    assert_eq!(limited.rows.len(), 3);
    assert!(limited.truncated, "limit 生效必须被标记");
    let _ = std::fs::remove_dir_all(dir.root());
}

#[test]
fn row_count_and_dataset_conflicts_fail_loudly() {
    let dir = layout("guard");
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    let dataset_id = DatasetId::new();
    let table = schema(1, "event.v1");
    // ① 行数撒谎 → RowCountMismatch，且批次必须落到 Failed
    let lying_rows = LyingStore {
        inner: storage
            .columnar(dataset_id, 1, "event.v1", ts(1_795_876_134_000))
            .unwrap(),
        row_shift: 3,
        swap_dataset: false,
    };
    let mut backend = ChunkedBackend::new(
        &lying_rows,
        dataset_id,
        1,
        table.clone(),
        "datasets/events/part-",
    );
    let mut payload = batch(&table, "b-1", 0, 8);
    let error = backend
        .write(&mut payload, ts(1_795_876_134_000))
        .expect_err("清单行数与批次不符必须报错");
    assert!(
        matches!(error, BackendFailure::RowCountMismatch { .. }),
        "要落在行数冲突上: {error:?}"
    );
    assert_eq!(payload.commit, BatchCommit::Failed);
    assert_eq!(backend.rows_written(), 0, "失败批次不得计入已写");
    assert!(backend.files().is_empty(), "失败批次不进已提交文件列表");
    assert!(backend.manifest().is_none(), "失败批次不得污染数据集清单");
    assert!(backend.finish().unwrap().is_empty(), "失败批次不进清单");

    // ② 归属撒谎 → 拒绝（拿错句柄写出的文件会变孤儿）
    let lying_owner = LyingStore {
        inner: storage
            .columnar(dataset_id, 1, "event.v1", ts(1_795_876_134_000))
            .unwrap(),
        row_shift: 0,
        swap_dataset: true,
    };
    let mut owner_backend = ChunkedBackend::new(
        &lying_owner,
        dataset_id,
        1,
        table.clone(),
        "datasets/events/part-",
    );
    let mut payload = batch(&table, "b-2", 0, 8);
    let error = owner_backend
        .write(&mut payload, ts(1_795_876_134_000))
        .expect_err("清单归属不符必须报错");
    assert!(
        matches!(error, BackendFailure::Rejected(ref text) if text.contains("归属")),
        "{error:?}"
    );
    let _ = std::fs::remove_dir_all(dir.root());
}

#[test]
fn schema_and_payload_mismatches_are_refused_before_io() {
    let broken = BrokenStore;
    let dataset_id = DatasetId::new();
    let table = schema(1, "event.v1");
    let mut backend =
        ChunkedBackend::new(&broken, dataset_id, 1, table.clone(), "datasets/x/part-");
    // 空批次：会让清单记录数与实际不符
    let mut empty = DataBatch::from_rows("ds-1", "b-0", &table, "src-1", Vec::new());
    let error = backend
        .write(&mut empty, ts(1_795_876_134_000))
        .expect_err("空批次必须拒绝");
    assert!(matches!(error, BackendFailure::Rejected(text) if text.contains("空批次")));
    assert_eq!(
        empty.commit,
        BatchCommit::Pending,
        "拒绝在写入之前，状态不动"
    );
    // schema id 不符
    let other = schema(1, "event.v9");
    let mut mismatched = DataBatch::from_rows("ds-1", "b-1", &other, "src-1", vec![row(0)]);
    let error = backend
        .write(&mut mismatched, ts(1_795_876_134_000))
        .expect_err("schema 不符必须拒绝而不是写坏文件");
    assert!(
        matches!(error, BackendFailure::SchemaMismatch { declared: ref d, expected: ref e }
            if d == "event.v9" && e == "event.v1"),
        "{error:?}"
    );
    // Opaque 载荷是 Arrow/Parquet 的接入形态，本后端不接受
    let mut opaque = batch(&table, "b-2", 0, 4);
    opaque.payload = ColumnPayload::Opaque(vec![0u8; 16]);
    opaque.record_count = 4;
    let error = backend
        .write(&mut opaque, ts(1_795_876_134_000))
        .expect_err("Opaque 载荷应留给 Arrow 后端");
    assert!(matches!(error, BackendFailure::Rejected(text) if text.contains("Opaque")));
    // 缺必填列
    let mut missing = EntityRow::new("event", "e-x");
    missing.set("entity_kind", FieldValue::Text("event".to_string()));
    let mut holey = DataBatch::from_rows("ds-1", "b-3", &table, "src-1", vec![missing]);
    holey.record_count = 1;
    let error = backend
        .write(&mut holey, ts(1_795_876_134_000))
        .expect_err("缺必填列必须拒绝");
    assert!(
        matches!(error, BackendFailure::Rejected(ref text) if text.contains("event_time")),
        "要指名缺哪一列: {error:?}"
    );
    // 扫描缺清单 / 清单 schema 不符
    let error = backend
        .scan(&ScanPlan::default())
        .expect_err("没有目标清单无法扫描");
    assert!(matches!(error, BackendFailure::Rejected(text) if text.contains("清单")));
    let foreign = DatasetManifest::new(dataset_id, 1, "event.v9", ts(1_795_876_134_000));
    let error = backend
        .scan(&ScanPlan::new(foreign))
        .expect_err("读错 schema 等于数据污染，必须拒绝");
    assert!(matches!(error, BackendFailure::SchemaMismatch { .. }));
}

#[test]
fn store_errors_propagate_instead_of_becoming_silent_success() {
    let broken = BrokenStore;
    let dataset_id = DatasetId::new();
    let table = schema(1, "event.v1");
    let mut backend =
        ChunkedBackend::new(&broken, dataset_id, 1, table.clone(), "datasets/x/part-");
    let mut payload = batch(&table, "b-1", 0, 8);
    let error = backend
        .write(&mut payload, ts(1_795_876_134_000))
        .expect_err("下层报错必须上传");
    assert!(matches!(error, BackendFailure::Storage(_)), "{error:?}");
    assert_eq!(
        payload.commit,
        BatchCommit::Failed,
        "写入失败要落在 Failed 而非 Pending"
    );
    assert!(backend.files().is_empty());
    assert_eq!(backend.rows_written(), 0);
}

#[test]
fn backend_identity_defaults_stay_consistent() {
    // `ChunkedBackend::new` 的默认块规模与版本/数据集绑定关系是对外契约的一部分
    let dir = layout("identity");
    let storage = Storage::open(&dir, &OpenOptions::default()).unwrap();
    let dataset_id = DatasetId::new();
    let store = storage
        .columnar(dataset_id, 7, "event.v1", ts(1_795_876_134_000))
        .unwrap();
    let backend = ChunkedBackend::new(
        &*store,
        dataset_id,
        7,
        schema(7, "event.v1"),
        "datasets/events/part-",
    );
    assert_eq!(backend.dataset_id(), dataset_id);
    assert_eq!(backend.version(), 7);
    assert_eq!(backend.schema().version, 7);
    assert_eq!(
        backend.schema().schema_id,
        "event.v1",
        "后端持有的 schema 必须与入参一致"
    );
    // Debug 实现要能定位到数据集而不泄露绝对路径
    let text = format!("{backend:?}");
    assert!(text.contains("ChunkedBackend"), "{text}");
    assert!(
        !text.contains("var/folders"),
        "Debug 不得带出临时目录绝对路径: {text}"
    );
    let _ = std::fs::remove_dir_all(dir.root());
}
