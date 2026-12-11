//! 真实数据导入管线（JPA-07-004 §4.6/§19、JPA-07-005 §4.2/§10.4；计划 §10，DoD-1/2/3）。
//!
//! ## 为什么写库的 Sink 在本层
//!
//! `data-format` 的 `sink.rs` 顶部写着**解析器不得依赖某一种具体存储实现**，IR
//! 只能经 [`ParseSink`] 出栈；而本 crate 的职责正是「Repository 实现 / 数据访问
//! 适配 / 数据库事务」（JPA-09-003 §4.3.2）。把写库放在 `data-format` 会让解析器
//! 直接背上 SQLite，放在 `query` 则是让读的一侧写自己——只有本层同时握得着
//! [`Storage`] 与两张会话仓储，且不产生任何反向边。
//!
//! ## 三类记录必须一起落库，缺一即断链
//!
//! 计划 §10 要求「元数据 / 解析结果 / 来源」统一入库。本管线的落点：
//!
//! | 类别 | 表 | 由谁写 |
//! |------|----|--------|
//! | 来源 | `data_asset` | `storage.raw()`（SHA-256 指纹 + 只读位） |
//! | 来源 | `data_source` | [`SessionRepository::register_import`] |
//! | 元数据 | `parse_task` | [`SessionRepository::start_parsing`] / `update_parsing` |
//! | 解析结果 | `event_record` | [`StorageSink`] 逐批写 |
//! | 回溯定位 | `raw_record_index` | [`StorageSink`] 逐批写（DoD-2 的凭据） |
//! | 质量问题 | `data_quality` | [`StorageSink::write_issue`]（§21.4 七字段） |
//! | 规范化样本 | `profile_sample_index` | [`StorageSink`] 逐批写（WP-P3-004） |
//!
//! 少任何一类，「这条结论来自哪个文件的哪一段字节」就答不上来，DoD-2 的链子断在
//! 中间——所以本模块没有「先只写事件表，定位以后补」的入口。
//!
//! ## 行号是从原始字节数出来的，不是解析器给的
//!
//! `raw_record_index` 的 `line_number` 必须由**同一个文件镜像**里 `offset` 之前的
//! `'\n'` 计数得出：解析器给的序号语义各不相同（GC Log 的 `record_index` 是行号，
//! Thread Dump 的是线程块序号），直接抄进 `line_number` 会让两个来源的同一列表示
//! 两件事。计数法对任何文本载体都成立且可逐字节复核；二进制载体不给行号。
//!
//! 镜像只在文本载体且大小不超过 [`LINE_IMAGE_LIMIT_BYTES`] 时读一次。超过上限就
//! 承认「算不了行号」并计入 [`SinkSummary::lines_skipped`]，而不是拿记录序号冒充
//! 行号——那是一条会在报告里被当成证据的假数据。

use std::collections::BTreeMap;
use std::path::Path;

use jpa_data_format::{
    BuiltinParsers, DataFormat, IssueSeverity, ParseIssue, ParseMetadata, ParseOptions, ParseSink,
    ParsedBatch, ParsedPayload, ParsedRecord, ParserInput, ParserRegistry, SinkError,
};
use jpa_domain::quality::{QualityDimension, QualityIssue};
use jpa_kernel::{DataSourceId, DatasetId, JpaError, Timestamp, WorkspaceId};
use jpa_storage::{
    DatasetRecord, DatasetState, DatasetType, EntityRow, FieldValue, Storage, TimeRangeRecord,
};

use crate::dataset_repository::{storage_error, DatasetRepository};
use crate::entity_store::gc_log::{self, GcLogContext, NormalizedGc};
use crate::entity_store::jfr::{self, JfrContext, NormalizedJfr};
use crate::entity_store::profile::{self, NormalizedProfile, ProfileContext};
use crate::entity_store::{EntityStore, UnsupportedRecord};
use crate::session_repository::{
    ImportSession, ParsingSession, ParsingStatus, RecordLocation, SessionRepository,
};

/// 超过此字节数的文本载体不再计算行号（读整份文件换一列行号不值得）。
pub const LINE_IMAGE_LIMIT_BYTES: u64 = 64 * 1024 * 1024;

/// 载体的定位形态：决定能否由字节偏移推出行号。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Carrier {
    /// 文本（GC Log、Thread Dump）：byte range 与行号同时可得
    Text,
    /// 二进制（JFR chunk）：只有 byte range 与 chunk 标识
    Binary,
}

impl Carrier {
    /// 按识别出的格式归类。
    #[must_use]
    pub const fn of_format(format: DataFormat) -> Self {
        match format {
            DataFormat::GcLog | DataFormat::ThreadDump | DataFormat::Otlp => Carrier::Text,
            _ => Carrier::Binary,
        }
    }

    /// 是否应计算行号。
    #[must_use]
    pub const fn is_text(self) -> bool {
        matches!(self, Carrier::Text)
    }
}

/// 一次落库的累计结论（全部是实测计数，不是估算）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SinkSummary {
    /// 收到的记录数
    pub records: u64,
    /// 收到的批次数
    pub batches: u64,
    /// 写入 `event_record` 的行数
    pub rows_written: u64,
    /// 写入 `raw_record_index` 的定位数（DoD-2 可回溯的行数）
    ///
    /// 这是**带定位的事件行数**，不是定位表里的行数：定位主键是物理的
    /// `{asset}:{offset}:{record_type}`，同一行里同类型的多条记录（GC Log 一行同时
    /// 给出 Young 与 Old 的 `GENERATION_USAGE`）必然共用一条定位。两者混用会让
    /// 「691 条事件落在 483 条定位上」这种真话看起来像丢了 208 条。
    pub located: u64,
    /// `raw_record_index` 里实际不同的定位条数（与表行数同口径）
    pub distinct_locations: u64,
    /// 无字节定位因而不可回溯的行数（必须显式暴露，不能当成 0）
    pub unlocated: u64,
    /// 解析器报出的问题数
    pub issues: u64,
    /// 写入 `data_quality` 的问题行数（与 `issues` 同数，除非写入被拒）
    pub quality_rows: u64,
    /// 因载体过大而跳过行号计算的记录数
    pub lines_skipped: u64,
    /// 时间不可归一的记录数（落库但不进时间范围）
    pub without_time: u64,
    /// 部分成功记录数（§18.3 的降级必须可见）
    pub partial: u64,
    /// INFO 级说明条数（§15.2：不影响可用性，故不占 `data_quality` 行，但必须计数）
    pub notes: u64,
    /// 规范化为统一事件的行数（WP-P3-004 的 JFR 八类 + WP-P3-007 的 GC Log 九类）
    ///
    /// 这些行**不额外占 `event_record` 行**：规范化对象随 IR 行的
    /// `metadata_json.normalized_event` 落库（见 `entity_store::jfr` 模块头的
    /// 接线裁定，GC Log 沿用同一形态），所以此计数只能与 `rows_written` 比对
    /// 大小，不能相加。
    pub normalized_events: u64,
    /// 规范化为样本的行数（落 `profile_sample_index`，CPU 采样 / 分配）
    pub normalized_samples: u64,
    /// 规范化为调用栈的行数（落 `stack_trace`，WP-P4-001）
    ///
    /// collapsed 的每一行是一条栈，栈与样本不是一对一（同栈多样本可共用一条栈记录），
    /// 因此不能拿 `normalized_samples` 推它。火焰图少了这一列就永远只能拿合成数据验收。
    pub normalized_stacks: u64,
    /// 规范化未命中因而转写进 `data_quality` 的行数
    pub unsupported_rows: u64,
    /// 未规范化按分类的条数（验收要求「每类不支持都显式可见」）
    pub unsupported_by_category: BTreeMap<String, u64>,
    /// 事件时间跨度（Unix 毫秒，含首尾）
    pub time_span: Option<(i64, i64)>,
    /// 按 `record_type` 的计数（`expected_summary` 对账的输入）
    pub by_type: BTreeMap<String, u64>,
}

impl SinkSummary {
    /// 是否所有行都能回溯（DoD-2 的口径：每条事件行都有自己的 `raw_record_id`，
    /// 而它指向的定位确实在表里）。`distinct_locations <= located` 是允许的——
    /// 见 [`SinkSummary::located`] 的说明。
    #[must_use]
    pub fn fully_traceable(&self) -> bool {
        self.unlocated == 0
            && self.located == self.rows_written
            && self.distinct_locations > 0
            && self.distinct_locations <= self.located
    }

    /// 某类记录的条数。
    #[must_use]
    pub fn count_of(&self, record_type: &str) -> u64 {
        self.by_type.get(record_type).copied().unwrap_or(0)
    }
}

/// 把解析结果逐批写进正式 storage 的 Sink（JPA-07-004 §4.6）。
///
/// 逐批写而不是攒到 `finish()`：攒批会让一次 GB 级导入的峰值内存等于全部记录，
/// 而 §17.3 要求解析开销可预算。每批一个 `put_many` 事务，批间断裂由
/// [`crate::ImportTransaction`] 的两阶段登记负责恢复。
#[derive(Debug)]
pub struct StorageSink {
    storage: Storage,
    sessions: SessionRepository,
    workspace_id: WorkspaceId,
    source_id: DataSourceId,
    dataset_id: DatasetId,
    /// 解析会话 ID：`event_record` 主键的前缀。用会话而不是资产，是为了让
    /// **重复导入产生新行而不是覆盖旧行**（§13.3 的新版本语义在行级同样成立）
    session_id: String,
    asset_id: String,
    /// `event_record.category` 的值——存放**数据类别**（格式标签，如 `GC_LOG`），
    /// 不是资产 ID：资产已经在 `asset_id` 列里，重复塞进 `category` 会让按类别
    /// 检索变成按 ID 检索
    category: String,
    carrier: Carrier,
    /// 行号计算用的文件镜像（文本载体且不超过上限时才有）
    image: Option<Vec<u8>>,
    /// 镜像内换行符的字节位置升序表（`image` 为 `None` 时为空）。
    /// 有它才能二分出行号；没有就只能每次从头数换行（见 `line_at`）。
    line_index: Vec<u64>,
    /// 已写过的定位主键，用于统计 [`SinkSummary::distinct_locations`]
    seen: std::collections::HashSet<String>,
    /// 本批的入库时刻（每批取一次，避免每行一次时钟调用）
    ingested_at: i64,
    summary: SinkSummary,
    finished: bool,
    metadata: Option<ParseMetadata>,
    /// JFR 规范化上下文；非 JFR 载体为 `None`（规范化只对 JFR record 有意义）
    jfr: Option<JfrContext>,
    /// GC Log 规范化上下文（WP-P3-007）；非 GC 日志载体为 `None`
    gc_log: Option<GcLogContext>,
    /// Profile 规范化上下文（WP-P4-001）；非 collapsed 载体为 `None`
    profile: Option<ProfileContext>,
}

impl StorageSink {
    /// 用已登记的数据资产起一个 Sink。
    ///
    /// `image` 由调用方决定是否提供：给了就用它数行号，没给且是文本载体时读一次
    /// raw 副本；两者都拿不到就只落 byte range 并把行号计入 `lines_skipped`。
    ///
    /// 参数多是有意的：这些字段就是一次落库需要知道的完整身份（工作区 / 来源 /
    /// 数据集 / 会话 / 资产 / 类别 / 载体形态），缺任何一个都会退化成「这行
    /// 数据不知道从哪来」。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        storage: Storage,
        workspace_id: WorkspaceId,
        source_id: DataSourceId,
        dataset_id: DatasetId,
        session_id: impl Into<String>,
        asset_id: impl Into<String>,
        carrier: Carrier,
        image: Option<Vec<u8>>,
        category: impl Into<String>,
    ) -> Self {
        let sessions = SessionRepository::new(storage.clone());
        let ingested_at = now_millis();
        // 换行索引在建 Sink 时一次算完（O(文件大小)）。若留到 `line_at` 里每次
        // 从头数，导入就退化成 O(记录数 × 文件大小)——4 MiB 的 GC 日志实测要跑
        // 十几分钟，64 MiB（上限）根本跑不完。
        let line_index = image.as_deref().map(newline_offsets).unwrap_or_default();
        Self {
            storage,
            sessions,
            workspace_id,
            source_id,
            dataset_id,
            session_id: session_id.into(),
            asset_id: asset_id.into(),
            category: category.into(),
            carrier,
            image,
            line_index,
            seen: std::collections::HashSet::new(),
            ingested_at,
            summary: SinkSummary::default(),
            finished: false,
            metadata: None,
            jfr: None,
            gc_log: None,
            profile: None,
        }
    }

    /// 挂上 JFR 规范化上下文（WP-P3-004 的写路径接线）。
    ///
    /// 没挂上的载体一律不规范化：`normalize` 对非 JFR record 返回 `None`，
    /// 但拿不到 Recording 身份时 CPU 采样无处可落，所以宁可由调用方显式给。
    #[must_use]
    pub fn with_jfr_context(mut self, context: JfrContext) -> Self {
        self.jfr = Some(context);
        self
    }

    /// 挂上 GC Log 规范化上下文（WP-P3-007 的写路径接线）。
    ///
    /// 与 [`Self::with_jfr_context`] 互斥地生效：一条记录的来源只可能是两者之一，
    /// `normalize` 对不属于自己的记录返回 `None`，因此同时挂上也不会串味。
    #[must_use]
    pub fn with_gc_log_context(mut self, context: GcLogContext) -> Self {
        self.gc_log = Some(context);
        self
    }

    /// 挂上 Profile 规范化上下文（WP-P4-001 的写路径接线）。
    ///
    /// 与 JFR 路同理：不在这里挂，`jpa data import x.collapsed` 就只落 IR 行，
    /// `profile_sample_index`/`stack_trace` 永远为空，而 WP-P4 的真实数据验收（
    /// `jpa cpu analyze --dataset`）全部依赖这两张表。上下文由资产号派生 Recording
    /// 身份但不声明 JVM 实例，所以 `ProfileSession` 不产出（见 `entity_store::profile`
    /// 模块头的「不臆造身份」裁定）。
    #[must_use]
    pub fn with_profile_context(mut self, context: ProfileContext) -> Self {
        self.profile = Some(context);
        self
    }

    /// 累计结论。
    #[must_use]
    pub fn summary(&self) -> &SinkSummary {
        &self.summary
    }

    /// 解析元数据（`finish` 后仍在，供管线回填 `parse_task`）。
    #[must_use]
    pub fn parse_metadata(&self) -> Option<&ParseMetadata> {
        self.metadata.as_ref()
    }

    /// 某偏移在文本载体里的行号（1 基）。镜像不可得时返回 `None`。
    ///
    /// 行号 = 该偏移**之前**的换行数 + 1，与「逐字节数 `image[..offset]`」逐位等价；
    /// 这里只是把数法换成对预建换行索引二分（O(log 行数)），否则会随记录数平方增长。
    fn line_at(&self, offset: u64) -> Option<u64> {
        let image = self.image.as_ref()?;
        let index = usize::try_from(offset).ok()?;
        if index > image.len() {
            return None;
        }
        Some(
            self.line_index
                .partition_point(|position| *position < offset) as u64
                + 1,
        )
    }

    /// 一条 IR 记录 → `event_record` 行 + 可选定位行。
    ///
    /// 定位缺失时**照样落数据行**、`raw_record_id` 留空：丢掉已解析出的记录，
    /// 和假装它们可回溯一样糟。自研解码（WP-P3-003 主路径）的事件带 chunk 内
    /// byte range 因此可回溯；只有回落外部 `jfr print --json` 的事件没有偏移，
    /// 它们的空 `raw_record_id` 就是「不可字节回溯」的如实记账。
    fn translate(&self, record: &ParsedRecord) -> (EntityRow, Option<RecordLocation>) {
        let mut row = EntityRow::new(
            "event_record",
            format!("{}:{}", self.session_id, record.record_id),
        );
        row.set(
            "workspace_id",
            FieldValue::Text(self.workspace_id.to_string()),
        );
        row.set("status", FieldValue::Text("ACTIVE".to_string()));
        row.set("version", FieldValue::Integer(1));
        row.set("event_type", FieldValue::Text(record.record_type.clone()));
        row.set("event_name", FieldValue::Text(event_name(record)));
        row.set("category", FieldValue::Text(self.category.clone()));
        row.set("source_id", FieldValue::Text(self.source_id.to_string()));
        row.set("asset_id", FieldValue::Text(self.asset_id.clone()));
        row.set(
            "parser_version",
            FieldValue::Text(record.source.parser_version.clone()),
        );
        row.set(
            "quality_state",
            FieldValue::Text(record.quality.state.label().to_string()),
        );

        let (event_time, end_time, duration_ns) = time_of(record);
        if let Some(millis) = event_time {
            row.set("event_time", FieldValue::timestamp(millis));
            row.set(
                "start_time",
                FieldValue::timestamp(end_time.unwrap_or(millis)),
            );
            row.set(
                "end_time",
                FieldValue::timestamp(end_time.unwrap_or(millis)),
            );
        }
        if let Some(nanos) = duration_ns {
            row.set("duration_ns", FieldValue::Integer(nanos));
        }
        if let Some(value) = record
            .timestamp
            .as_ref()
            .and_then(|v| v.normalized.as_deref())
        {
            // §24.4：写了 event_time 就必须写清时钟域。钟域未知时也要落 `UNKNOWN`
            // 而不是留 NULL——留 NULL 会让读的一侧分不清「没钟域」与「钟域未知」。
            row.set(
                "clock_domain_id",
                FieldValue::Text(value.clock_domain.as_str().to_string()),
            );
        }
        fill_entities(&mut row, record);
        if let Some(json) = attributes_json(record) {
            row.set("attributes_json", FieldValue::Text(json));
        } else {
            // 载荷的结构化字段只有 `JvmEvent` 走 `fields()` 口径——JPA-07-004 §13.2
            // 刻意让其余变体返回 `None`（「没有字段这一概念」≠「有零个字段」）。
            // 但导入落库不得把线程栈、锁行、堆对象引用悄悄丢掉：P3 的线程与锁分析
            // 要能直接从库里读到它们，而不是重新解析一遍原文件。这些不属于
            // `event_record` 的表结构，因此按 §6.1 走 `metadata_json.payload_json`。
            if let Ok(json) = serde_json::to_string(&record.payload) {
                row.set_extension("payload_json", serde_json::Value::String(json));
            }
        }
        // `created_at` / `updated_at` 是元数据列的通用语义（本行什么时候入库），
        // 不是事件时间——事件时间已在 `event_time` 里。拿事件时间填它们会让
        // 「这批数据什么时候进的我库」这一问题在库里永远没有答案。
        // `ingestion_time` 是 JPA-02-012 §11.4 双时间轴的入库侧，与 `collection_time`
        // （采集时刻，导入文件无法得知）不同——后者宁可留 NULL 也不拿入库时刻冒充。
        row.set("created_at", FieldValue::Integer(self.ingested_at));
        row.set("updated_at", FieldValue::Integer(self.ingested_at));
        row.set("ingestion_time", FieldValue::Integer(self.ingested_at));

        let location = record.source.byte_offset.map(|offset| RecordLocation {
            asset_id: self.asset_id.clone(),
            record_offset: offset,
            record_length: record.source.byte_length.unwrap_or(0),
            record_type: record.record_type.clone(),
            event_index: record.source.record_index,
            line_number: self
                .carrier
                .is_text()
                .then(|| self.line_at(offset))
                .flatten(),
            chunk_id: chunk_id_of(record),
        });
        row.set(
            "raw_record_id",
            match location.as_ref() {
                Some(found) => FieldValue::Text(format!(
                    "{}:{}:{}",
                    found.asset_id, found.record_offset, found.record_type
                )),
                None => FieldValue::Text(String::new()),
            },
        );
        // 定位表里没有 dataset 列，归属靠 dataset_id 扩展字段留住（§6.1 的
        // `metadata_json` 正是给这类「不能丢但不属于表结构」的信息准备的）
        row.set_extension(
            "dataset_id",
            serde_json::Value::String(self.dataset_id.to_string()),
        );
        (row, location)
    }

    /// 规范化未命中 → `data_quality` 行（§21.4 七字段）。
    ///
    /// 与 [`Self::write_issue`] 的区别：issue 是解析器报的「解不了」，这里是
    /// 本层分类表的「解出来了但没归类」。两者必须分开计数，否则「解析器覆盖
    /// 率」与「规范化覆盖率」两个完全不同的问题会被合一个数字。
    ///
    /// 严重度取 `WARNING` 而不是 `ERROR`：原文行已经落库，数据没丢，缺的是
    /// 分类；把它当阻断会让一份含未知类型的录制整体被判为不可用。
    fn write_unsupported(&mut self, item: &UnsupportedRecord) -> Result<(), SinkError> {
        let at = self.ingested_at;
        let dimension = quality_issue_dimension(item.issue);
        let mut row = EntityRow::new("data_quality", item.quality_key(&self.session_id));
        row.set(
            "workspace_id",
            FieldValue::Text(self.workspace_id.to_string()),
        );
        row.set("status", FieldValue::Text("ACTIVE".to_string()));
        row.set("created_at", FieldValue::Integer(at));
        row.set("updated_at", FieldValue::Integer(at));
        // 主体是资产而不是数据源：「哪类事件没被归类」必须能定位到具体文件
        row.set(
            "subject_entity_type",
            FieldValue::Text("DATA_ASSET".to_string()),
        );
        row.set("subject_entity_id", FieldValue::Text(self.asset_id.clone()));
        row.set("dimension", FieldValue::Text(tag(&dimension)));
        row.set("issue", FieldValue::Text(tag(&item.issue)));
        row.set(
            "severity",
            FieldValue::Text(IssueSeverity::Warning.label().to_string()),
        );
        row.set("detection_method", FieldValue::Text(item.detect_method()));
        row.set("evaluated_at", FieldValue::Integer(at));
        row.set(
            "algorithm_version",
            FieldValue::Text(item.mapping_version.to_string()),
        );
        let detail = serde_json::json!({
            "code": item.code,
            "event_name": item.event_name,
            "category": item.category,
            "count": item.count,
            "record_id": item.record_id,
            "message": item.reason,
        });
        row.set("detail_json", FieldValue::Text(detail.to_string()));
        self.storage
            .metadata()
            .put(&row)
            .map_err(|error| SinkError::Storage(format!("不支持记录落库失败: {error}")))?;
        self.summary.unsupported_rows += 1;
        *self
            .summary
            .unsupported_by_category
            .entry(item.category.clone())
            .or_insert(0) += item.count;
        Ok(())
    }
}

impl ParseSink for StorageSink {
    fn write_batch(&mut self, batch: ParsedBatch) -> Result<(), SinkError> {
        if self.finished {
            return Err(SinkError::Closed);
        }
        if batch.is_empty() {
            return Err(SinkError::Rejected(
                "空批次会让批次数与行数对不上".to_string(),
            ));
        }
        let mut rows = Vec::with_capacity(batch.records.len());
        let mut locations = Vec::with_capacity(batch.records.len());
        let mut samples = Vec::new();
        // `Stack` 与 `ProfileSession` 只在 Profile 载体下非空：栈是火焰图的唯一输入，
        // 会话只在调用方给了 JVM 实例身份时才产出（JFR 路不产出两者，保持空表）。
        let mut stacks = Vec::new();
        let mut profile_sessions = Vec::new();
        // 先把上下文取到局部变量：直接在循环里 `self.jfr.as_ref()` 会与下面的
        // `self.summary` 可变借用打架
        let context = self.jfr.clone();
        let gc_context = self.gc_log.clone();
        let profile_context = self.profile.clone();
        self.ingested_at = now_millis();
        for record in &batch.records {
            let (mut row, location) = self.translate(record);
            // WP-P3-004：JFR record 逐条走统一的八类归一化口径。三个桶都必须
            // 有去处：事件随 IR 行进 `metadata_json`，样本进 `profile_sample_index`，
            // 未命中进 `data_quality`——不允许出现「规完就丢」。规范化失败不阻断
            // 导入（原文行已经成立），但必须计入 `unsupported_*` 而不是静默。
            if let Some(context) = context.as_ref() {
                match jfr::normalize(record, context) {
                    Some(NormalizedJfr::Event(event)) => {
                        let value = serde_json::to_value(&event).map_err(|error| {
                            SinkError::Storage(format!("规范化事件无法序列化: {error}"))
                        })?;
                        row.set(
                            "transformation_version",
                            FieldValue::Text(jfr::MAPPING_VERSION.to_string()),
                        );
                        row.set_extension(jfr::NORMALIZED_KEY, value);
                        self.summary.normalized_events += 1;
                    }
                    Some(NormalizedJfr::Sample(sample)) => samples.push(sample),
                    Some(NormalizedJfr::Unsupported(item)) => self.write_unsupported(&item)?,
                    None => {}
                }
            }
            // WP-P3-007：GC Log 记录走同一套「三桶必有去处」纪律。GC 日志不产出
            // 样本（没有采样权重语义），所以只有事件与未命中两桶。
            if let Some(context) = gc_context.as_ref() {
                match gc_log::normalize(record, context) {
                    Some(NormalizedGc::Event(event)) => {
                        let value = serde_json::to_value(&event).map_err(|error| {
                            SinkError::Storage(format!("GC 规范化事件无法序列化: {error}"))
                        })?;
                        row.set(
                            "transformation_version",
                            FieldValue::Text(gc_log::MAPPING_VERSION.to_string()),
                        );
                        row.set_extension(jfr::NORMALIZED_KEY, value);
                        self.summary.normalized_events += 1;
                    }
                    Some(NormalizedGc::Unsupported(item)) => {
                        self.write_unsupported(&item)?;
                    }
                    None => {}
                }
            }
            // WP-P4-001：collapsed 的一行同时给栈与样本，两个都必须落表——火焰图拿栈、
            // 聚合拿样本，缺一个就只能拿合成数据验收。样本与 JFR 路共用同一个
            // `samples` 桶：`EntityMapping for Sample` 是 `profile_sample_index` 的唯一
            // 列口径（模块头的收敛裁定），多来源仍然只有一契约。
            if let Some(context) = profile_context.as_ref() {
                for projected in profile::normalize(record, context) {
                    match projected {
                        NormalizedProfile::Sample(sample) => samples.push(sample),
                        NormalizedProfile::Stack(stack) => stacks.push(stack),
                        NormalizedProfile::Session(session) => profile_sessions.push(session),
                        // Recording 在 43 张表里没有落库通道（`entity_store::profile`
                        // 模块头登记的已知限制）：不臆选一张表塞它，也不静默丢弃。
                        NormalizedProfile::Recording(_) => self.summary.notes += 1,
                        NormalizedProfile::Quality(item) => self.write_unsupported(&item)?,
                    }
                }
            }
            self.summary.records += 1;
            *self
                .summary
                .by_type
                .entry(record.record_type.clone())
                .or_insert(0) += 1;
            if record.is_partial() {
                self.summary.partial += 1;
            }
            // §15.2「问题必须独立留存」：解析器把问题挂在记录的 quality 上，
            // 而 `data_quality` 表才是可查的归宿。不在这里转写的话，一次导入
            // 的 `data_quality` 会是空的——质量维度变成只在内存里存在过的东西。
            //
            // 但只转写 INFO 以上的：`INFO` 按 §15.2 的定义是「仅供说明，不影响可用性」，
            // 而 JFR 外部工具路径给每条记录都挂了一条 provenance INFO——一条 30 秒
            // 录制就是 2 万行说明写进问题表，真问题会被吞没（实测 GD-001：
            // 20695 行中 20695 行是 INFO）。它们仍然随记录落库（`quality_state` /
            // `attributes_json`），并在 `SinkSummary::notes` 里计数，不隐藏。
            for issue in &record.quality.issues {
                if issue.severity == IssueSeverity::Info {
                    self.summary.notes += 1;
                    continue;
                }
                self.write_issue(issue.clone())
                    .map_err(|error| SinkError::Storage(format!("问题留存失败: {error}")))?;
            }
            match row.integer("event_time") {
                Some(millis) => {
                    let end = row.integer("end_time").unwrap_or(millis);
                    self.summary.time_span = Some(match self.summary.time_span {
                        Some((low, high)) => (low.min(millis), high.max(end)),
                        None => (millis, end),
                    });
                }
                None => self.summary.without_time += 1,
            }
            match location {
                Some(found) => {
                    if !self.carrier.is_text() || self.image.is_some() {
                        self.summary.located += 1;
                    } else {
                        self.summary.located += 1;
                        self.summary.lines_skipped += 1;
                    }
                    // 主键与 `RecordLocation::to_row` 同源，算错了会把去重统计变成假数
                    let key = format!(
                        "{}:{}:{}",
                        found.asset_id, found.record_offset, found.record_type
                    );
                    if self.seen.insert(key) {
                        self.summary.distinct_locations += 1;
                    }
                    locations.push(found);
                }
                None => self.summary.unlocated += 1,
            }
            rows.push(row);
        }
        self.summary.batches += 1;
        let written = self
            .storage
            .metadata()
            .put_many(&rows)
            .map_err(|error| SinkError::Storage(error.to_string()))?;
        self.summary.rows_written += written;
        // 样本走 `EntityStore` 而不是手拼行：`EntityMapping for Sample` 已经是
        // `profile_sample_index` 的唯一列口径（WP-P2-004），在这里重拼一套列
        // 就会造成「同一表两种写法」的漂移。
        //
        // 用 `put_many_for_dataset` 而不是 `put_many`：没有 `dataset_id` 列，
        // 「这个数据集的样本」就无处可查，`jpa cpu analyze --dataset` 只能拿到空集。
        // 归属是写路径参数而不是领域字段（见 `entity_store` 对该方法的说明）。
        if !samples.is_empty() {
            let entities = EntityStore::new(self.storage.clone());
            let stored = entities
                .put_many_for_dataset(
                    self.workspace_id,
                    Timestamp::now(),
                    self.dataset_id,
                    &samples,
                )
                .map_err(|error| SinkError::Storage(format!("样本落库失败: {error}")))?;
            self.summary.normalized_samples += stored;
        }
        // 栈与样本同一次导入内落库，但不合并成一步：一条栈可被多条样本引用，
        // 两者的行数天然不等，合并计数会让「1749 条样本只落了 812 条栈」这种真话
        // 看起来像丢数据。
        if !stacks.is_empty() || !profile_sessions.is_empty() {
            let entities = EntityStore::new(self.storage.clone());
            let at = Timestamp::now();
            if !stacks.is_empty() {
                let stored = entities
                    .put_many_for_dataset(self.workspace_id, at.clone(), self.dataset_id, &stacks)
                    .map_err(|error| SinkError::Storage(format!("调用栈落库失败: {error}")))?;
                self.summary.normalized_stacks += stored;
            }
            // 会话表没有 `dataset_id` 列（§25.2 的 `profile_session` 以 JVM 实例为
            // 归属轴），因此走不带归属的 `put_many`：拿 profile_sample_index 的列名
            // 往另一张表写会直接被 schema 目录拒掉。
            if !profile_sessions.is_empty() {
                entities
                    .put_many(self.workspace_id, at, &profile_sessions)
                    .map_err(|error| SinkError::Storage(format!("会话落库失败: {error}")))?;
            }
        }
        if !locations.is_empty() {
            let indexed = self.sessions.index_locations(&locations).map_err(|error| {
                SinkError::Storage(format!("raw_record_index 写入失败: {error}"))
            })?;
            if indexed != locations.len() as u64 {
                return Err(SinkError::Storage(format!(
                    "定位写入条数不符：提交 {} 条只落 {indexed} 条",
                    locations.len()
                )));
            }
        }
        Ok(())
    }

    fn write_metadata(&mut self, metadata: ParseMetadata) -> Result<(), SinkError> {
        if self.finished {
            return Err(SinkError::Closed);
        }
        self.metadata = Some(metadata);
        Ok(())
    }

    fn write_issue(&mut self, issue: ParseIssue) -> Result<(), SinkError> {
        if self.finished {
            return Err(SinkError::Closed);
        }
        self.summary.issues += 1;
        let row = quality_row(
            &self.workspace_id,
            &self.source_id,
            &self.session_id,
            &issue,
        );
        self.storage
            .metadata()
            .put(&row)
            .map_err(|error| SinkError::Storage(error.to_string()))?;
        self.summary.quality_rows += 1;
        Ok(())
    }

    fn finish(&mut self) -> Result<(), SinkError> {
        // 收尾不是幂等装饰：`finish()` 之后再写一批就会被静默丢弃的数据是真实丢失，
        // 因此本类型记录状态并让后续写入必然报错（§4.6）。
        self.finished = true;
        Ok(())
    }
}

/// 事件时间与持续时长（Unix 毫秒 / 纳秒）。
///
/// 只有归一成功的 `Timestamp` 才给出时间；`raw` 留在 IR 里由 `attributes_json`
/// 承载，不拿原文猜一个毫秒值——那会让时间窗查询返回一个来源不明的行。
fn time_of(record: &ParsedRecord) -> (Option<i64>, Option<i64>, Option<i64>) {
    let parsed = record.timestamp.as_ref();
    let start = parsed
        .and_then(|value| value.normalized.as_deref())
        .and_then(Timestamp::unix_millis);
    let duration_ns = match &record.payload {
        ParsedPayload::JvmEvent(event) => event.duration.map(|value| value.as_nanos()),
        _ => None,
    };
    let end = match (start, duration_ns) {
        (Some(millis), Some(nanos)) => Some(millis.saturating_add(nanos / 1_000_000)),
        _ => None,
    };
    (start, end, duration_ns)
}

/// 事件名：优先载荷自带的名字，其次记录类型 + 标识。
fn event_name(record: &ParsedRecord) -> String {
    match &record.payload {
        ParsedPayload::JvmEvent(event) => event.event_name.clone(),
        ParsedPayload::ThreadSnapshot(snapshot) => snapshot.thread_name.clone(),
        ParsedPayload::Log(line) => truncate(&line.message),
        ParsedPayload::Metric(metric) => metric.name.clone(),
        ParsedPayload::TraceSpan(span) => span
            .name
            .clone()
            .unwrap_or_else(|| format!("{}:{}", record.record_type, span.span_id)),
        ParsedPayload::HeapRecord(heap) => heap.object_id.clone(),
        ParsedPayload::ProfileSample(sample) => sample.sample_type.clone(),
        ParsedPayload::Unknown(_) => record.record_id.clone(),
    }
}

fn truncate(text: &str) -> String {
    const KEEP: usize = 200;
    let cut = text.chars().take(KEEP).collect::<String>();
    if text.chars().count() > KEEP {
        format!("{cut}…")
    } else {
        cut
    }
}

/// 结构化的实体列（线程 / 类 / 方法 / trace / span / JVM 实例）。
///
/// 这些列存在的意义是 §12.2 的十一类查询要能按维度过滤；填不上就留空而不是把
/// 它们塞进 `attributes_json` 里让查询去做字符串匹配。
fn fill_entities(row: &mut EntityRow, record: &ParsedRecord) {
    match &record.payload {
        ParsedPayload::JvmEvent(event) => {
            if let Some(instance) = &event.jvm_instance_id {
                row.set("jvm_instance_id", FieldValue::Text(instance.clone()));
            }
        }
        ParsedPayload::ThreadSnapshot(snapshot) => {
            if let Some(id) = snapshot.java_thread_id {
                row.set("thread_id", FieldValue::Text(id.to_string()));
            } else if let Some(native) = &snapshot.native_thread_id {
                row.set("thread_id", FieldValue::Text(native.clone()));
            }
        }
        ParsedPayload::TraceSpan(span) => {
            row.set("trace_id", FieldValue::Text(span.trace_id.clone()));
            row.set("span_id", FieldValue::Text(span.span_id.clone()));
            // P6 WP-P6-009：OTLP 的 Resource 能给到 JVM 实例标识时才落这一列，
            // 给不到就留空——与 `JvmEvent` 分支同一口径（§12.2 维度查询靠它过滤，
            // 伪造一个实例身份会让跨来源关联整体失真）。
            if let Some(instance) = &span.jvm_instance_id {
                row.set("jvm_instance_id", FieldValue::Text(instance.clone()));
            }
        }
        ParsedPayload::HeapRecord(heap) => {
            if let Some(class_id) = &heap.class_id {
                row.set("class_id", FieldValue::Text(class_id.clone()));
            }
        }
        ParsedPayload::ProfileSample(sample) => {
            if let Some(stack) = &sample.stack_id {
                row.set("method_id", FieldValue::Text(stack.clone()));
            }
        }
        ParsedPayload::Metric(_) | ParsedPayload::Log(_) | ParsedPayload::Unknown(_) => {}
    }
}

/// 载荷字段 → JSON 对象（无结构化字段的载荷返回 `None`，不写空对象冒充）。
fn attributes_json(record: &ParsedRecord) -> Option<String> {
    let fields = record.payload.fields()?;
    if fields.is_empty() {
        return None;
    }
    let mut map = serde_json::Map::new();
    for (key, value) in fields {
        map.insert(key.clone(), serde_json::Value::String(value.clone()));
    }
    if let Some(kind) = record
        .payload
        .field("thread_kind")
        .or_else(|| record.payload.field("java_state"))
    {
        map.insert(
            "state".to_string(),
            serde_json::Value::String(kind.to_string()),
        );
    }
    let value = serde_json::Value::Object(map);
    serde_json::to_string(&value).ok()
}

/// JFR 记录的 chunk 归属（非 JFR 载体没有 chunk 概念，返回 `None`）。
///
/// `chunk_index` 是自研解码路径逐条带出的字段（`native/records.rs`），把它换算成
/// chunk 记录的 `record_id`（`jfr-chunk-{n}`）才能让事件行指回父 chunk；外部
/// `jfr print --json` 的输出没有这个字段，返回 `None` 正是「父子链断裂」的如实
/// 记账而不是伪造。文本载体的记录同样没有 chunk 概念。
fn chunk_id_of(record: &ParsedRecord) -> Option<String> {
    let index = record.payload.field("chunk_index")?;
    (!index.is_empty() && index.chars().all(|c| c.is_ascii_digit()))
        .then(|| format!("jfr-chunk-{index}"))
}

/// §21.4 七字段质量问题行：对象 / 维度 / 问题 / 严重度 / 检测方法 / 评估时间 / 算法版本。
fn quality_row(
    workspace_id: &WorkspaceId,
    source_id: &DataSourceId,
    session_id: &str,
    issue: &ParseIssue,
) -> EntityRow {
    let quality_issue = quality_issue_of(&issue.code);
    let at = Timestamp::now().unix_millis().unwrap_or(0);
    let mut row = EntityRow::new("data_quality", issue.issue_id.clone());
    row.set("workspace_id", FieldValue::Text(workspace_id.to_string()));
    row.set("status", FieldValue::Text("ACTIVE".to_string()));
    row.set("created_at", FieldValue::Integer(at));
    row.set("updated_at", FieldValue::Integer(at));
    row.set(
        "subject_entity_type",
        FieldValue::Text("DATA_SOURCE".to_string()),
    );
    row.set(
        "subject_entity_id",
        FieldValue::Text(format!("{source_id}:{session_id}")),
    );
    row.set(
        "dimension",
        FieldValue::Text(tag(&quality_issue_dimension(quality_issue))),
    );
    row.set("issue", FieldValue::Text(tag(&quality_issue)));
    row.set(
        "severity",
        FieldValue::Text(issue.severity.label().to_string()),
    );
    row.set(
        "detection_method",
        FieldValue::Text(format!(
            "parser:{}",
            issue
                .source
                .as_ref()
                .map_or("unknown", |s| s.parser_id.as_str())
        )),
    );
    row.set("evaluated_at", FieldValue::Integer(at));
    row.set(
        "algorithm_version",
        FieldValue::Text(
            issue
                .source
                .as_ref()
                .map_or("unknown", |source| source.parser_version.as_str())
                .to_string(),
        ),
    );
    let detail = serde_json::json!({
        "code": issue.code,
        "message": issue.message,
        "recoverable": issue.recoverable,
        "record_index": issue.source.as_ref().and_then(|s| s.record_index),
        "byte_offset": issue.source.as_ref().and_then(|s| s.byte_offset),
    });
    row.set("detail_json", FieldValue::Text(detail.to_string()));
    row
}

/// 解析器 issue code → §21.3 质量问题类。
///
/// 逐码显式映射，未列出的码落 `Unknown` 而不是就近归类：§21.3 的类别语义与解析器
/// 的错误码语义不是一一同构的，猜一个映射会让质量统计出现「看起来有依据」的假数。
#[must_use]
pub fn quality_issue_of(code: &str) -> QualityIssue {
    match code {
        "FILE_TRUNCATED" => QualityIssue::PartialCapture,
        "INVALID_HEADER" | "INVALID_ENCODING" => QualityIssue::ParseError,
        "UNSUPPORTED_VERSION" | "FORMAT_UNRECOGNISED" => QualityIssue::SourceIncompatibility,
        "INVALID_RECORD_LENGTH" | "CHECKSUM_MISMATCH" => QualityIssue::CorruptedData,
        "UNKNOWN_RECORD_TYPE" => QualityIssue::UnsupportedEvent,
        "INVALID_TIMESTAMP" => QualityIssue::InvalidTimestamp,
        "INVALID_REFERENCE" => QualityIssue::IdentityAmbiguity,
        "DUPLICATE_RECORD" => QualityIssue::DuplicateData,
        "MISSING_REQUIRED_FIELD" => QualityIssue::MissingData,
        "RESOURCE_LIMIT_EXCEEDED" => QualityIssue::IncompleteData,
        "STACK_INCOMPLETE" | "TRUNCATED_STACK" => QualityIssue::TruncatedStack,
        "MISSING_TIME_DECOR" | "CLOCK_DOMAIN_UNKNOWN" => QualityIssue::UnknownClockDomain,
        "DROPPED_SAMPLE" => QualityIssue::DroppedSample,
        "UNRESOLVED_SYMBOL" => QualityIssue::UnresolvedSymbol,
        "INVALID_UNIT" => QualityIssue::InvalidUnit,
        _ => QualityIssue::Unknown,
    }
}

/// 问题类 → §21.2 维度（与 `QualityIssue::is_extension` 的口径同源）。
#[must_use]
pub fn quality_issue_dimension(issue: QualityIssue) -> QualityDimension {
    match issue {
        QualityIssue::MissingData
        | QualityIssue::PartialCapture
        | QualityIssue::IncompleteData
        | QualityIssue::TruncatedStack => QualityDimension::Completeness,
        QualityIssue::CorruptedData | QualityIssue::ParseError => QualityDimension::Accuracy,
        QualityIssue::DuplicateData
        | QualityIssue::IdentityAmbiguity
        | QualityIssue::UnknownClockDomain => QualityDimension::Consistency,
        QualityIssue::InvalidTimestamp => QualityDimension::Timeliness,
        QualityIssue::SourceIncompatibility => QualityDimension::Provenance,
        QualityIssue::UnsupportedEvent | QualityIssue::UnresolvedSymbol => {
            QualityDimension::Coverage
        }
        QualityIssue::InvalidUnit => QualityDimension::Parseability,
        QualityIssue::DroppedSample => QualityDimension::SamplingQuality,
        QualityIssue::Unknown => QualityDimension::Unknown,
    }
}

/// 枚举的 serde 标签（`data_quality` 两列存的是标签文本，与 §21.2/§21.3 原文一致）。
fn tag<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| "UNKNOWN".to_string())
}

fn now_millis() -> i64 {
    Timestamp::now().unix_millis().unwrap_or(0)
}

/// 镜像里每个换行符的字节位置（升序），供 [`StorageSink::line_at`] 二分出行号。
fn newline_offsets(image: &[u8]) -> Vec<u64> {
    image
        .iter()
        .enumerate()
        .filter(|(_, byte)| **byte == b'\n')
        .map(|(position, _)| position as u64)
        .collect()
}

/// 一次导入的结果（全部字段都能回查到具体表行）。
#[derive(Debug, Clone)]
pub struct ImportOutcome {
    /// 数据集
    pub dataset_id: DatasetId,
    /// 来源（`data_source.id`）
    pub source_id: DataSourceId,
    /// 解析会话（`parse_task.id`）
    pub parse_session_id: String,
    /// 数据资产（`data_asset.id`）
    pub asset_id: String,
    /// 内容指纹（`sha256:<hex>`）
    pub fingerprint: String,
    /// 去重命中（同内容已有资产副本，未产生第二份）
    pub deduplicated: bool,
    /// 载体字节数
    pub size_bytes: u64,
    /// 识别到的格式
    pub format: DataFormat,
    /// 解析器
    pub parser_id: String,
    /// 解析器版本
    pub parser_version: String,
    /// 数据集终态
    pub state: DatasetState,
    /// 落库累计
    pub summary: SinkSummary,
    /// 是否读到了原始文件（外部工具产出降级时为 `false`）
    pub image_available: bool,
}

impl ImportOutcome {
    /// 落库的 `event_record` 行数（不等于解析器收到的记录数，后者见
    /// [`SinkSummary::records`]）。
    #[must_use]
    pub fn rows_written(&self) -> u64 {
        self.summary.rows_written
    }
}

/// 导入管线：登记 → 解析 → 落库 → 回填数据集。
///
/// 注册表用 `Arc` 持有：`ParserRegistry` 本身不是 `Clone`（内部是
/// `Vec<Arc<dyn Parser>>` + 识别器），而管线需要被多个服务共享。
#[derive(Clone)]
pub struct ImportPipeline {
    storage: Storage,
    datasets: DatasetRepository,
    sessions: SessionRepository,
    registry: std::sync::Arc<ParserRegistry>,
}

impl std::fmt::Debug for ImportPipeline {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ImportPipeline")
            .field("parsers", &self.registry.ids())
            .finish_non_exhaustive()
    }
}

impl ImportPipeline {
    /// 用内置解析器装配（JFR / GC Log / Thread Dump）。
    #[must_use]
    pub fn new(storage: Storage) -> Self {
        Self::with_registry(storage, ParserRegistry::with_builtin_parsers())
    }

    /// 自定义解析器注册表（外部工具适配器、测试桩）。
    #[must_use]
    pub fn with_registry(storage: Storage, registry: ParserRegistry) -> Self {
        let datasets = DatasetRepository::new(storage.clone());
        let sessions = SessionRepository::new(storage.clone());
        Self {
            storage,
            datasets,
            sessions,
            registry: std::sync::Arc::new(registry),
        }
    }

    /// 底层句柄（e2e 断言要直接查表时用）。
    #[must_use]
    pub fn storage(&self) -> &Storage {
        &self.storage
    }

    /// 数据集仓储。
    #[must_use]
    pub fn datasets(&self) -> &DatasetRepository {
        &self.datasets
    }

    /// 会话仓储。
    #[must_use]
    pub fn sessions(&self) -> &SessionRepository {
        &self.sessions
    }

    /// 解析器注册表（WP-P3-001 的 `inspect` 入口）。
    ///
    /// 暴露这个访问器而不是让应用层自己 `ParserRegistry::with_builtin_parsers()`：
    /// 后者会让「识别用的解析器集合」与「导入用的解析器集合」成为两份真相，
    /// 一旦出现 `inspect 说支持、import 说没有解析器`，用户看到的拒绝理由就是假的。
    #[must_use]
    pub fn registry(&self) -> &ParserRegistry {
        self.registry.as_ref()
    }

    /// 导入一个真实文件，产出一个新数据集。
    pub fn import_file(
        &self,
        path: &Path,
        workspace_id: WorkspaceId,
        dataset_type: DatasetType,
        at: Timestamp,
    ) -> Result<ImportOutcome, JpaError> {
        let dataset = self
            .datasets
            .create(workspace_id, dataset_type, at.clone())?;
        self.import_into(&dataset, path, workspace_id, None, at)
    }

    /// 把一份文件追加进既有数据集（同一数据集的多来源场景，§13.1）。
    ///
    /// ## 失败时为什么必须自己推到终态
    ///
    /// 原实现只在**解析**失败时把数据集转 `Corrupted`，而登记 / 识别 / 建会话
    /// 这三步失败会直接 `?` 出去——于是数据集永远停在 `CREATED`。WP-P3-001 的
    /// 并发导入负例实测到这一点（SQLite 单写者撞锁正好落在 `start_parsing`）：
    /// `CREATED` 不是崩溃恢复的预期输入，`recovery.rs` 的 `pick_target` 对
    /// 「CREATED 降级」给出的结论就是 `Corrupted`（「不能直接 PARTIAL，退到损坏
    /// 而不是失败」）。所以这里把整个后置过程包起来，任何失败都走同一条终态
    /// 路径，与 `crates/storage/tests/crash_recovery.rs` 的口径保持一致。
    pub fn import_into(
        &self,
        dataset: &DatasetRecord,
        path: &Path,
        workspace_id: WorkspaceId,
        options: Option<ParseOptions>,
        at: Timestamp,
    ) -> Result<ImportOutcome, JpaError> {
        match self.import_into_inner(dataset, path, workspace_id, options, at.clone()) {
            Ok(outcome) => Ok(outcome),
            Err(error) => {
                if let Err(state_error) =
                    self.datasets
                        .transition(dataset.id, DatasetState::Corrupted, at)
                {
                    tracing::warn!(
                        operation = "data-access.import",
                        dataset = %dataset.id,
                        "导入失败后数据集状态推进也失败: {state_error}"
                    );
                }
                Err(error)
            }
        }
    }

    fn import_into_inner(
        &self,
        dataset: &DatasetRecord,
        path: &Path,
        workspace_id: WorkspaceId,
        options: Option<ParseOptions>,
        at: Timestamp,
    ) -> Result<ImportOutcome, JpaError> {
        let options = options.unwrap_or_default();
        let size_bytes = std::fs::metadata(path)
            .map(|meta| meta.len())
            .map_err(|error| {
                JpaError::invalid_input(format!("读不到输入文件: {error}"))
                    .with_operation("data-access.import")
                    .with_module("jpa-data-access")
            })?;

        // —— 1. 来源登记：先有资产再有解析，失败时才知道「试过哪个文件」 ——
        let raw = self
            .storage
            .raw()
            .map_err(|error| storage_error("import.raw_unavailable", &error))?;
        let registration = raw
            .register(&path.to_string_lossy(), workspace_id, at.clone())
            .map_err(|error| storage_error("import.register_asset", &error))?;

        let detection = self
            .registry
            .detect_file(path)
            .map_err(|error| JpaError::from(error).with_operation("data-access.detect"))?;
        let candidate = detection
            .clone()
            .require_decided()
            .map_err(|error| JpaError::from(error).with_operation("data-access.detect"))?;
        let parser = self.registry.get(&candidate.parser_id).ok_or_else(|| {
            JpaError::unsupported_format(format!("解析器未注册: {}", candidate.parser_id))
                .with_operation("data-access.import")
                .with_module("jpa-data-access")
        })?;
        let format = self
            .registry
            .descriptors()
            .into_iter()
            .find(|descriptor| descriptor.id == candidate.parser_id)
            .map(|descriptor| descriptor.format)
            .unwrap_or(DataFormat::External);
        let carrier = Carrier::of_format(format);

        let mut import = ImportSession::for_file(
            workspace_id,
            &registration.relative_path,
            tag(&format),
            size_bytes,
            at.clone(),
        );
        import.fingerprint = Some(registration.fingerprint.clone());
        import.format_version = candidate
            .version
            .as_ref()
            .map(|version| version.raw.clone());
        import.dataset_id = Some(dataset.id);
        let source_id = self.sessions.register_import(&import)?;

        // —— 2. 解析会话 ——
        let session = ParsingSession::started(
            workspace_id,
            source_id,
            parser.descriptor().id.clone(),
            parser.descriptor().version.clone(),
            Some(dataset.id),
            at.clone(),
        );
        self.sessions.start_parsing(&session)?;

        // —— 3. 行号镜像：只读文本载体且不超过上限 ——
        let image = match carrier {
            Carrier::Text if size_bytes <= LINE_IMAGE_LIMIT_BYTES => std::fs::read(path)
                .ok()
                .filter(|bytes| bytes.len() as u64 == size_bytes),
            _ => None,
        };
        let image_available = image.is_some();

        let mut sink = StorageSink::new(
            self.storage.clone(),
            workspace_id,
            source_id,
            dataset.id,
            session.id.clone(),
            registration.asset_id.clone(),
            carrier,
            image,
            tag(&format),
        );
        // JFR 载体自带规范化上下文（WP-P3-004）：这里不挂，导入就只会落 IR 行
        // 而永远不会有人调用规范化——「可选接线」在真实管线上等同没接。
        if format == DataFormat::Jfr {
            sink = sink.with_jfr_context(JfrContext::for_asset(
                workspace_id,
                source_id,
                registration.relative_path.clone(),
                &registration.asset_id.to_string(),
            ));
        }
        // GC Log 同理：不在这里挂上下文，导入就永远只会落 IR 行而不会产出
        // 归一化后的 GC 周期 / 停顿 / 堆字节属性（WP-P3-007 的验收对象）。
        if format == DataFormat::GcLog {
            sink = sink.with_gc_log_context(GcLogContext::for_asset(
                workspace_id,
                source_id,
                registration.relative_path.clone(),
            ));
        }
        // collapsed / stack 同理（WP-P4-001）：不挂上下文则样本与栈永远不落表，
        // 「多来源、一契约」就只在单元测试里成立。这里用
        // `for_unattributed_asset` 而不是 `for_asset`：文件形态的导出物里没有
        // JVM 实例身份证据，臆造就会让「哪个 JVM 的 CPU」变成一个无据断言。
        if format == DataFormat::CpuProfile {
            sink = sink.with_profile_context(ProfileContext::for_unattributed_asset(
                workspace_id,
                source_id,
                registration.relative_path.clone(),
                &registration.asset_id.to_string(),
            ));
        }

        // —— 4. 解析：Sink 逐批落库，识别结论由 `parse` 内部复用 ——
        let report = self
            .registry
            .parse(ParserInput::file(path), options, &mut sink)
            .map_err(|error| {
                let mapped = JpaError::from(error).with_operation("data-access.parse");
                // 解析失败也要把会话推进到终态，否则 `parse_task` 永远停在 RUNNING。
                // 数据集侧的降级由 [`ImportPipeline::import_into`] 统一负责，
                // 此处不再重复转状态（两处判定早晚不一致）。
                let mut failed = session.clone();
                failed.status = ParsingStatus::Failed;
                failed.completed_at = Some(Timestamp::now());
                let _ = self.sessions.update_parsing(&failed);
                mapped
            })?;

        // —— 5. 回填数据集与解析会话 ——
        let summary = std::mem::take(&mut sink.summary);
        let complete = report.counts.is_clean()
            && report.metadata.consumed_everything()
            && !matches!(
                report.support,
                jpa_data_format::VersionSupport::Experimental
            );
        let time_range = match summary.time_span {
            Some((start, end)) => TimeRangeRecord::closed(start, end),
            None => TimeRangeRecord::unknown(),
        };
        let updated = self.datasets.mark_ingested(
            dataset.id,
            summary.rows_written,
            size_bytes,
            time_range,
            complete,
            at.clone(),
        )?;
        self.datasets
            .attach_sources(dataset.id, &[source_id], at.clone())?;

        let mut finished = session.clone();
        finished.status = if complete {
            ParsingStatus::Completed
        } else {
            ParsingStatus::Partial
        };
        finished.records_total = report.counts.success;
        finished.records_failed = report.counts.failed;
        finished.processed_bytes = report.metadata.processed_bytes;
        finished.progress = Some(if complete { 1.0 } else { 0.0 });
        finished.completed_at = Some(Timestamp::now());
        finished.confidence_limit = report.confidence_limit.clone();
        self.sessions.update_parsing(&finished)?;

        Ok(ImportOutcome {
            dataset_id: updated.id,
            source_id,
            parse_session_id: session.id,
            asset_id: registration.asset_id,
            fingerprint: registration.fingerprint,
            deduplicated: registration.deduplicated,
            size_bytes,
            format,
            parser_id: parser.descriptor().id.clone(),
            parser_version: parser.descriptor().version.clone(),
            state: updated.state,
            summary,
            image_available,
        })
    }
}
