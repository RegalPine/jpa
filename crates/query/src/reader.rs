//! §12.1 统一读取接口（WP-P2-011）。
//!
//! ## 为什么查询层要再造一个读取抽象
//!
//! `jpa-storage` 已经有 [`jpa_storage::ColumnarStore`] 与 [`jpa_storage::MetadataStore`]，
//! 但它们是**存储原语**：一个只认「某份清单 + 谓词」，一个只认「某张表 + 列条件」。
//! §12.1 要求的是「统一读取接口」，其含义是三件事必须同时成立：
//!
//! 1. 调用方拿到的是**数据集**级别的入口，而不是自己去拼清单；
//! 2. 产出的记录流是可以**中途停止**的（§12.5 的取消与预算都依赖这一点）；
//! 3. 一次扫描必须附带**下推证据**（读了多少块、跳了多少块），否则 §12.3 无法验收。
//!
//! 因此本层定义 [`DataReader`]，由 [`StorageReader`] 桥接到存储原语上。查询服务只依赖
//! 这个 trait，便于后续把「本地工作区」与「远端数据集」放在同一套查询语义下。
//!
//! ## 当前的内存边界（如实登记）
//!
//! 自研列式后端一次解码**单个文件**的全部命中行，所以扫描的内存峰值是「最大单文件的
//! 命中行」而不是「一个固定批」。[`RecordStream`] 因此以文件为迭代单位：调用方能在
//! 任一文件之间停止并被回收，但单个超大文件仍可能一次占用较多内存——这一点由
//! §8.3 的分块与 §8.5 的小文件合并（决定单文件规模）共同约束，不在读取层解决。

use jpa_kernel::{DatasetId, JpaError};
use jpa_storage::{
    ColumnFilter, DatasetFileEntry, DatasetManifest, DatasetRecord, DatasetState, EntityRow,
    Storage, TimeRangeRecord,
};

/// SQLite 隐式行号在本层的名字。
///
/// 与 `jpa-storage` 读取侧白名单里的伪列同名；它唯一且单调，因此是本层
/// KEYSET / STREAMING 唯一的合法推进键。
pub const ROWID: &str = "rowid";

/// 数据集读取元信息（§12.1 `metadata`）。
///
/// 刻意不复用 [`DatasetRecord`]：查询层对外承诺的是「能不能读、读的是哪一版、
/// 覆盖哪段时间」，把状态机与清单结构整个透传出去会让上层以为可以自己推进状态。
#[derive(Debug, Clone, PartialEq)]
pub struct DatasetReadMetadata {
    /// 数据集标识
    pub dataset_id: DatasetId,
    /// 版本（§13.3）
    pub version: u64,
    /// 类型标签
    pub dataset_type: String,
    /// 状态标签（§13.2 七态之一）
    pub state: String,
    /// 是否可对外读数
    pub queryable: bool,
    /// 不可读原因（可读时为 `None`）
    pub blocked_reason: Option<String>,
    /// 记录数
    pub record_count: u64,
    /// 占用字节
    pub size_bytes: u64,
    /// 时间跨度（起, 止）；未知为 `None`
    pub time_span: Option<(i64, i64)>,
    /// 该数据集登记的全部来源标识（§13.1「一次导入常同时产生多个来源」）。
    ///
    /// 跨源窗口查询必须有它才能把某个数据集的事件与同一工作区里其它数据集的事件
    /// 分开——`event_record` 上没有 `dataset_id` 列，来源是唯一的归属线索。
    /// 空清单不是「没有过滤条件」，而是「这个数据集无法被界定」，调用方必须报错。
    pub source_references: Vec<String>,
    /// 数据文件个数
    pub data_files: usize,
    /// 清单指纹（结果可复现的锚点）
    pub manifest_fingerprint: Option<String>,
}

impl DatasetReadMetadata {
    /// 由数据集记录推导。
    #[must_use]
    pub fn from_record(record: &DatasetRecord, queryable: bool, blocked: Option<String>) -> Self {
        Self {
            dataset_id: record.id,
            version: record.dataset_version,
            dataset_type: record.dataset_type.label().to_string(),
            state: record.state.label().to_string(),
            queryable,
            blocked_reason: blocked,
            record_count: record.record_count,
            size_bytes: record.size_bytes,
            time_span: span_of(&record.time_range),
            source_references: record
                .source_references
                .iter()
                .map(|id| id.to_string())
                .collect(),
            data_files: record
                .manifest
                .as_ref()
                .map_or(0, |manifest| manifest.data_files().count()),
            manifest_fingerprint: record
                .manifest
                .as_ref()
                .map(|manifest| manifest.fingerprint()),
        }
    }

    /// 时间跨度是否覆盖了给定窗口（用于判定「这个窗口里根本没有数据」与
    /// 「有数据但不在这个窗口」这两种完全不同的结论）。
    #[must_use]
    pub fn covers(&self, start: i64, end: i64) -> bool {
        match self.time_span {
            Some((low, high)) => high >= start && low <= end,
            // 时间范围未知时不能断言「不覆盖」——那会把未知当成否定。
            None => true,
        }
    }
}

/// 时间范围记录 → 可选闭区间。
fn span_of(range: &TimeRangeRecord) -> Option<(i64, i64)> {
    match (range.start_millis, range.end_millis) {
        (Some(start), Some(end)) => Some((start, end)),
        (Some(start), None) => Some((start, start)),
        (None, Some(end)) => Some((end, end)),
        (None, None) => None,
    }
}

/// 一次列式扫描请求（§12.1 `scan`）。
#[derive(Debug, Clone)]
pub struct ScanRequest {
    /// 目标数据集
    pub dataset_id: DatasetId,
    /// 指定版本；`None` 表示当前版本
    pub version: Option<u64>,
    /// 下推谓词
    pub filters: Vec<ColumnFilter>,
    /// 投影列；空表示全部
    pub projection: Vec<String>,
    /// 写入时的 schema 标识（读侧只用于打开引擎句柄）
    pub schema_id: String,
}

impl ScanRequest {
    /// 新建扫描请求。
    #[must_use]
    pub fn new(dataset_id: DatasetId) -> Self {
        Self {
            dataset_id,
            version: None,
            filters: Vec::new(),
            projection: Vec::new(),
            schema_id: "event".to_string(),
        }
    }

    /// 加谓词。
    #[must_use]
    pub fn with_filter(mut self, filter: ColumnFilter) -> Self {
        self.filters.push(filter);
        self
    }

    /// 指定版本。
    #[must_use]
    pub fn at_version(mut self, version: u64) -> Self {
        self.version = Some(version);
        self
    }

    /// 指定投影。
    #[must_use]
    pub fn with_projection(mut self, columns: &[&str]) -> Self {
        self.projection
            .extend(columns.iter().map(|c| (*c).to_string()));
        self
    }
}

/// 一批扫描产出（一个数据文件一批）。
#[derive(Debug, Clone, PartialEq)]
pub struct ScanBatch {
    /// 来源文件（相对路径，可回溯到磁盘实体）
    pub file: String,
    /// 命中行
    pub rows: Vec<EntityRow>,
    /// 该文件的总块数
    pub blocks_total: u32,
    /// 实际解码块数
    pub blocks_decoded: u32,
    /// 被跳过的块数
    pub blocks_skipped: u32,
    /// 文件自身声明的记录数
    pub records_in_file: u64,
    /// 该文件的压缩字节（§12.5 的扫描量按它记账）
    pub scanned_bytes: u64,
}

impl ScanBatch {
    /// 命中行数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// 是否空批。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// 下推是否真的起作用（有块可跳且确实跳了）。
    #[must_use]
    pub fn pushdown_active(&self) -> bool {
        self.blocks_total > 0 && self.blocks_skipped > 0
    }
}

/// 可中途停止的记录流。
///
/// `next_batch` 而不是 `Iterator`：迭代器的 `Item` 无法同时表达「这批数据」与
/// 「这批因为预算被截断」，而 §12.5 要求后者必须可区分。
#[derive(Debug)]
pub struct RecordStream {
    storage: Storage,
    dataset_id: DatasetId,
    version: u64,
    schema_id: String,
    filters: Vec<ColumnFilter>,
    projection: Vec<String>,
    pending: Vec<DatasetFileEntry>,
    emitted: usize,
    finished: bool,
}

impl RecordStream {
    /// 剩余待读文件数。
    #[must_use]
    pub fn pending_files(&self) -> usize {
        self.pending.len()
    }

    /// 已产出的批数。
    #[must_use]
    pub fn batches_emitted(&self) -> usize {
        self.emitted
    }

    /// 取下一批；`None` 表示流已自然结束。
    ///
    /// 报错时不推进游标，因此调用方可以安全地放弃本流——不会留下「半批已计入统计
    /// 但没交出去」的错位。
    pub fn next_batch(&mut self) -> Option<Result<ScanBatch, JpaError>> {
        if self.finished {
            return None;
        }
        let Some(entry) = self.pending.first().cloned() else {
            self.finished = true;
            return None;
        };
        self.pending.remove(0);
        match self.read_file(&entry) {
            Ok(batch) => {
                self.emitted += 1;
                Some(Ok(batch))
            }
            Err(error) => {
                // 读失败即终止本流：继续读下一个文件会得到「缺了中间一个文件的部分
                // 结果」，而部分结果只能由预算截断产生，不能由 IO 错误冒充。
                self.finished = true;
                Some(Err(error))
            }
        }
    }

    fn read_file(&self, entry: &DatasetFileEntry) -> Result<ScanBatch, JpaError> {
        let engine = self
            .storage
            .columnar(
                self.dataset_id,
                self.version,
                self.schema_id.clone(),
                jpa_kernel::Timestamp::from_unix_millis(
                    entry.time_range.map_or(0, |(start, _)| start),
                ),
            )
            .map_err(|error| JpaError::storage_failure(error.to_string()))?;
        // 单文件清单：让下推证据与扫描量都能归到具体文件上。
        let single = DatasetManifest {
            dataset_id: self.dataset_id,
            version: self.version,
            schema_id: self.schema_id.clone(),
            files: vec![entry.clone()],
            record_count: entry.record_count,
            created_at: jpa_kernel::Timestamp::from_unix_millis(0),
        };
        let report = engine
            .scan_report(&single, &self.filters, &self.projection)
            .map_err(|error| JpaError::storage_failure(error.to_string()))?;
        Ok(ScanBatch {
            scanned_bytes: entry.size_bytes,
            blocks_skipped: report.blocks_skipped(),
            file: entry.relative_path.clone(),
            rows: report.rows,
            blocks_total: report.blocks_total,
            blocks_decoded: report.blocks_decoded,
            records_in_file: report.records_in_file,
        })
    }
}

/// 按主键或按物理定位的单条取回（§12.1 `lookup`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LookupRequest {
    /// 按表 + 主键
    ById {
        /// 表名
        table: String,
        /// 主键
        id: String,
    },
    /// 按原始定位：给定字节偏移取覆盖该偏移的记录（DoD-2 的反向查询）
    ByLocation {
        /// 数据资产标识
        asset_id: String,
        /// 字节偏移
        byte_offset: u64,
    },
}

/// 取回的单条记录。
#[derive(Debug, Clone, PartialEq)]
pub struct FoundRecord {
    /// 记录本体
    pub row: EntityRow,
    /// 可回溯定位（§12.1 的 lookup 必须能把结果指回文件字节）
    pub locators: Vec<String>,
}

/// 统一读取接口（§12.1）。
///
/// 要求 `Debug` 是为了让 [`crate::service::QueryService`] 可观测：查询编排是
/// 「预算 × 分页 × 下推」三者交叉的地方，出问题时需要能看到当前绑的是哪个读取器。
pub trait DataReader: Send + Sync + std::fmt::Debug {
    /// 数据集元信息。
    fn metadata(&self, dataset_id: DatasetId) -> Result<DatasetReadMetadata, JpaError>;

    /// 流式扫描。
    fn scan(&self, request: &ScanRequest) -> Result<RecordStream, JpaError>;

    /// 单条取回。
    fn lookup(&self, request: &LookupRequest) -> Result<Option<FoundRecord>, JpaError>;
}

/// 桥接到 `jpa-storage` 的读取实装。
#[derive(Debug, Clone)]
pub struct StorageReader {
    storage: Storage,
}

impl StorageReader {
    /// 复用已打开的工作区。
    #[must_use]
    pub fn new(storage: Storage) -> Self {
        Self { storage }
    }

    /// 底层句柄（生命周期与索引管理需要）。
    #[must_use]
    pub fn storage(&self) -> &Storage {
        &self.storage
    }

    /// 取数据集记录，可指定版本。
    fn record(
        &self,
        dataset_id: DatasetId,
        version: Option<u64>,
    ) -> Result<DatasetRecord, JpaError> {
        let store = self.storage.datasets();
        let record = match version {
            Some(wanted) => store
                .get_version(dataset_id, wanted)
                .map_err(|error| JpaError::storage_failure(error.to_string()))?,
            None => store
                .get(dataset_id)
                .map_err(|error| JpaError::storage_failure(error.to_string()))?,
        };
        record.ok_or_else(|| {
            JpaError::invalid_input(match version {
                Some(wanted) => format!(
                    "数据集 {dataset_id} 没有版本 v{wanted}（版本不会被覆盖，缺行即从未产生）"
                ),
                None => format!("数据集 {dataset_id} 不存在"),
            })
            .with_operation("query.reader.record")
            .with_module("jpa-query")
        })
    }

    /// 可查询性判定（§13.2 + §17.3）：只有 `READY` / `PARTIAL` / `ARCHIVED` 可读数。
    fn queryability(state: DatasetState) -> (bool, Option<String>) {
        match state {
            DatasetState::Ready => (true, None),
            DatasetState::Partial => (
                true,
                Some("PARTIAL：存在已知缺口，结论必须带缺口声明".to_string()),
            ),
            DatasetState::Archived => (
                true,
                Some("ARCHIVED：数据在归档介质上，首次读取需要解冻".to_string()),
            ),
            other => (false, Some(format!("{} 态数据集不对外读数", other.label()))),
        }
    }
}

impl DataReader for StorageReader {
    fn metadata(&self, dataset_id: DatasetId) -> Result<DatasetReadMetadata, JpaError> {
        let record = self.record(dataset_id, None)?;
        let (queryable, blocked) = Self::queryability(record.state);
        Ok(DatasetReadMetadata::from_record(
            &record, queryable, blocked,
        ))
    }

    fn scan(&self, request: &ScanRequest) -> Result<RecordStream, JpaError> {
        let record = self.record(request.dataset_id, request.version)?;
        let (queryable, blocked) = Self::queryability(record.state);
        if !queryable {
            return Err(JpaError::invalid_input(format!(
                "无法扫描数据集 {}:{}",
                record.id,
                blocked.unwrap_or_else(|| record.state.label().to_string())
            ))
            .with_operation("query.reader.scan")
            .with_module("jpa-query"));
        }
        let manifest = record.manifest.as_ref().ok_or_else(|| {
            JpaError::invalid_input(format!(
                "数据集 {} 状态为 {} 但没有已提交清单，扫描无输入",
                record.id,
                record.state.label()
            ))
            .with_operation("query.reader.scan")
            .with_module("jpa-query")
        })?;
        Ok(RecordStream {
            storage: self.storage.clone(),
            dataset_id: record.id,
            version: record.dataset_version,
            schema_id: request.schema_id.clone(),
            filters: request.filters.clone(),
            projection: request.projection.clone(),
            pending: manifest.data_files().cloned().collect(),
            emitted: 0,
            finished: false,
        })
    }

    fn lookup(&self, request: &LookupRequest) -> Result<Option<FoundRecord>, JpaError> {
        match request {
            LookupRequest::ById { table, id } => {
                let row = self
                    .storage
                    .metadata()
                    .get(table, id)
                    .map_err(|error| JpaError::storage_failure(error.to_string()))?;
                let Some(row) = row else { return Ok(None) };
                let locators = row
                    .text("raw_record_id")
                    .map(|raw_id| vec![raw_id.to_string()])
                    .unwrap_or_default();
                Ok(Some(FoundRecord { row, locators }))
            }
            LookupRequest::ByLocation {
                asset_id,
                byte_offset,
            } => {
                // 定位是半开区间 `[offset, offset+length)`，因此「覆盖该偏移」的条件是
                // record_offset <= offset 且 record_offset + length > offset。
                // 用 Gte/Lte 两个谓词表达不了这个严格不等式，故取回该资产的全部定位
                // 后在结果侧收敛——但必须显式声明这是一次**无下推**的取回。
                let mut candidates = Vec::new();
                let mut page =
                    jpa_kernel::PageRequest::new(1, jpa_kernel::MAX_PAGE_SIZE).unwrap_or_default();
                loop {
                    let result = self
                        .storage
                        .metadata()
                        .query(&jpa_storage::EntityQuery {
                            table: "raw_record_index".to_string(),
                            filters: vec![ColumnFilter::text("asset_id", asset_id.clone())],
                            order: vec![jpa_storage::SortSpec::asc(ROWID)],
                            page,
                            projection: Vec::new(),
                        })
                        .map_err(|error| JpaError::storage_failure(error.to_string()))?;
                    candidates.extend(
                        result
                            .items
                            .into_iter()
                            .filter(|row| covers(row, *byte_offset)),
                    );
                    if !result.has_more {
                        break;
                    }
                    page = jpa_kernel::PageRequest::new(page.page + 1, page.page_size)
                        .unwrap_or_default();
                }
                Ok(candidates.into_iter().next().map(|row| FoundRecord {
                    locators: vec![row.text("id").unwrap_or_default().to_string()],
                    row,
                }))
            }
        }
    }
}

/// 该定位行是否覆盖给定字节偏移。
fn covers(row: &EntityRow, offset: u64) -> bool {
    let Some(start) = row
        .integer("record_offset")
        .map(|value| value.max(0) as u64)
    else {
        return false;
    };
    let length = row
        .integer("record_length")
        .map_or(0, |value| value.max(0) as u64);
    offset >= start && offset < start.saturating_add(length)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_storage::{DatasetType, OpenOptions, WorkspaceLayout};

    fn storage() -> (tempfile::TempDir, Storage) {
        let dir = tempfile::tempdir().expect("临时目录");
        let layout = WorkspaceLayout::new(dir.path());
        layout.ensure().expect("布局");
        let storage = Storage::open(&layout, &OpenOptions::default()).expect("打开");
        (dir, storage)
    }

    #[test]
    fn uncommitted_dataset_reports_no_input_instead_of_empty_result() {
        let (_dir, storage) = storage();
        let reader = StorageReader::new(storage.clone());
        let record = DatasetRecord::created(
            DatasetId::new(),
            jpa_kernel::WorkspaceId::new(),
            DatasetType::Event,
            1,
            jpa_kernel::Timestamp::from_unix_millis(1),
        );
        storage.datasets().create(&record).expect("建集");

        let meta = reader.metadata(record.id).expect("元信息");
        assert_eq!(meta.state, "CREATED");
        assert!(!meta.queryable, "CREATED 不可读数");
        assert!(meta.blocked_reason.unwrap().contains("CREATED"));

        let error = reader
            .scan(&ScanRequest::new(record.id))
            .expect_err("CREATED 不得扫描");
        assert!(error.to_string().contains("不对外读数"), "{error}");
    }

    #[test]
    fn unknown_dataset_is_named_not_silently_empty() {
        let (_dir, storage) = storage();
        let reader = StorageReader::new(storage);
        let error = reader
            .metadata(DatasetId::new())
            .expect_err("不存在的数据集必须报错");
        assert!(error.to_string().contains("不存在"), "{error}");
    }

    #[test]
    fn time_span_distinguishes_unknown_from_outside() {
        let (_dir, storage) = storage();
        let reader = StorageReader::new(storage.clone());
        let mut record = DatasetRecord::created(
            DatasetId::new(),
            jpa_kernel::WorkspaceId::new(),
            DatasetType::Gc,
            1,
            jpa_kernel::Timestamp::from_unix_millis(1),
        );
        record.state = DatasetState::Ready;
        record.time_range = TimeRangeRecord::closed(1_000, 2_000);
        storage.datasets().create(&record).expect("建集");
        let meta = reader.metadata(record.id).expect("元信息");
        assert_eq!(meta.time_span, Some((1_000, 2_000)));
        assert!(meta.covers(1_500, 1_600));
        assert!(!meta.covers(3_000, 4_000), "窗口完全在外");
        // 未知时间范围不得断言「在外」
        let mut blank = DatasetRecord::created(
            DatasetId::new(),
            jpa_kernel::WorkspaceId::new(),
            DatasetType::Gc,
            1,
            jpa_kernel::Timestamp::from_unix_millis(1),
        );
        blank.state = DatasetState::Ready;
        storage.datasets().create(&blank).expect("建空集");
        assert!(reader.metadata(blank.id).expect("元信息").covers(0, 1));
    }

    #[test]
    fn location_lookup_needs_a_covering_byte_range() {
        let row = {
            let mut row = EntityRow::new("raw_record_index", "asset:100+50:GC");
            row.set("record_offset", jpa_storage::FieldValue::Integer(100));
            row.set("record_length", jpa_storage::FieldValue::Integer(50));
            row
        };
        assert!(covers(&row, 100), "区间起点自身应命中");
        assert!(covers(&row, 149), "末字节应命中");
        assert!(!covers(&row, 150), "半开区间不含右端点");
        assert!(!covers(&row, 99));
    }
}
