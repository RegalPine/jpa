//! 导入 / 解析会话仓储与原始记录定位（JPA-07-004 §19、JPA-07-005 §4.2/§10.4；WP-P2-010、DoD-2）。
//!
//! ## 两类会话为什么分开
//!
//! `JPA-07-004` §19 要求「解析元数据与审计」独立留痕，`JPA-02-012` §25.2 则给了两张
//! 不同的表。二者不是一回事：
//!
//! - **导入会话**（`data_source` + `data_asset`）回答「这份数据从哪来、什么时候取的、
//!   内容指纹是什么」。它在解析之前就必须存在——先登记来源再解析，否则解析失败时
//!   连「试过哪个文件」都查不到。
//! - **解析会话**（`parse_task`）回答「哪个解析器、哪个版本、处理了多少字节、
//!   成功/失败各多少、起止时刻」。同一份来源可以被不同解析器重跑（换版本、
//!   换严格度），因此会话与来源是一对多。
//!
//! ## 记录定位（DoD-2 的落点）
//!
//! `JPA-07-005` §10.4 与 `JPA-02-012` §25.2 的 `raw_record_index` 给了七个字段，
//! 其中一个查询服务必须能回答的问题是：**任意一条结果能不能回溯到
//! `文件 + 字节区间 + 事件序号`**。 [`RecordLocation`] 就是这张表的领域形状，
//! [`SessionRepository::index_location`] / [`SessionRepository::locate`] 负责写入与回读。
//!
//! 行号与 chunk 是**可空**的：GC Log 有行号没有 chunk，JFR 有 chunk 没有行号。
//! 用 `0` 表示「没有」会把「第 0 行」与「无行号」混成一件事，因此这里一律用 `Option`。

use jpa_kernel::{DataSourceId, DatasetId, JpaError, Timestamp, WorkspaceId};
use jpa_storage::{ColumnFilter, EntityQuery, EntityRow, FieldValue, SortSpec, Storage};

use crate::dataset_repository::storage_error;

/// 导入会话：一次「从某处取回一份原始数据」的登记（`data_source` 行）。
#[derive(Debug, Clone, PartialEq)]
pub struct ImportSession {
    /// 工作区
    pub workspace_id: WorkspaceId,
    /// 来源 ID（UUIDv7）
    pub source_id: DataSourceId,
    /// 来源类型（`FILE` / `ATTACH` / `AGENT` / `IMPORT`）
    pub source_type: String,
    /// 人类可读名
    pub source_name: String,
    /// 原始 URI 或本地路径
    pub source_uri: String,
    /// 格式标签（`JFR` / `GCLOG` / `THREAD_DUMP` …）
    pub format: String,
    /// 格式版本（解析器识别结果，未识别则 `None`）
    pub format_version: Option<String>,
    /// 内容指纹（`sha256:<hex>`）
    pub fingerprint: Option<String>,
    /// 字节数
    pub size_bytes: u64,
    /// 采集时刻
    pub collected_at: Timestamp,
    /// 采集耗时（毫秒）
    pub duration_ms: Option<i64>,
    /// 归属数据集（导入完成后回填）
    pub dataset_id: Option<DatasetId>,
}

impl ImportSession {
    /// 以一次本地文件读取起一个会话。
    pub fn for_file(
        workspace_id: WorkspaceId,
        path: &str,
        format: impl Into<String>,
        size_bytes: u64,
        at: Timestamp,
    ) -> Self {
        Self {
            workspace_id,
            source_id: DataSourceId::new(),
            source_type: "FILE".to_string(),
            source_name: path
                .rsplit('/')
                .next()
                .filter(|name| !name.is_empty())
                .unwrap_or(path)
                .to_string(),
            source_uri: path.to_string(),
            format: format.into(),
            format_version: None,
            fingerprint: None,
            size_bytes,
            collected_at: at.clone(),
            duration_ms: None,
            dataset_id: None,
        }
    }

    /// 落库用的行形状（§6.1 通用字段全部填齐，缺列会被 schema 白名单拒绝）。
    fn to_row(&self) -> EntityRow {
        let mut row = EntityRow::new("data_source", self.source_id.to_string());
        row.set(
            "workspace_id",
            FieldValue::Text(self.workspace_id.to_string()),
        );
        row.set("status", FieldValue::Text("COLLECTED".to_string()));
        let collected = self.collected_at.unix_millis().unwrap_or(0);
        // §6.1 通用字段：来源行没有「创建后再修改」的语义，`updated_at` 取采集时刻
        row.set("created_at", FieldValue::Integer(collected));
        row.set("updated_at", FieldValue::Integer(collected));
        row.set("source_type", FieldValue::Text(self.source_type.clone()));
        row.set("source_name", FieldValue::Text(self.source_name.clone()));
        row.set("source_uri", FieldValue::Text(self.source_uri.clone()));
        row.set("format", FieldValue::Text(self.format.clone()));
        row.set(
            "format_version",
            self.format_version
                .as_deref()
                .map_or(FieldValue::Null, |v| FieldValue::Text(v.to_string())),
        );
        row.set(
            "fingerprint",
            self.fingerprint
                .as_deref()
                .map_or(FieldValue::Null, |v| FieldValue::Text(v.to_string())),
        );
        row.set("size_bytes", FieldValue::Integer(self.size_bytes as i64));
        row.set("collected_at", FieldValue::Integer(collected));
        row.set(
            "duration_ms",
            self.duration_ms
                .map_or(FieldValue::Null, FieldValue::Integer),
        );
        if let Some(dataset) = self.dataset_id {
            row.set_extension("dataset_id", serde_json::Value::String(dataset.to_string()));
        }
        row
    }

    /// 从行还原。
    fn from_row(workspace_id: WorkspaceId, row: &EntityRow) -> Option<Self> {
        let source_id = row
            .text("id")
            .and_then(|id| id.parse::<DataSourceId>().ok())?;
        let text = |column: &str| row.text(column).map(str::to_string);
        Some(Self {
            workspace_id,
            source_id,
            source_type: text("source_type")?,
            source_name: text("source_name")?,
            source_uri: text("source_uri")?,
            format: text("format")?,
            format_version: text("format_version"),
            fingerprint: text("fingerprint"),
            size_bytes: row.integer("size_bytes").unwrap_or(0).max(0) as u64,
            collected_at: row
                .integer("collected_at")
                .map(Timestamp::from_unix_millis)
                .unwrap_or_else(Timestamp::now),
            duration_ms: row.integer("duration_ms"),
            dataset_id: row
                .extension("dataset_id")
                .and_then(|v| v.as_str().map(str::to_string))
                .and_then(|v| v.parse::<DatasetId>().ok()),
        })
    }
}

/// 解析会话（`parse_task` 行）。
#[derive(Debug, Clone, PartialEq)]
pub struct ParsingSession {
    /// 会话主键
    pub id: String,
    /// 工作区
    pub workspace_id: WorkspaceId,
    /// 被解析的来源
    pub source_id: DataSourceId,
    /// 解析器 ID（如 `jfr` / `gclog` / `thread-dump`）
    pub parser_id: String,
    /// 解析器版本
    pub parser_version: String,
    /// 进度 0.0~1.0（`None` 表示未知，不用 0 冒充未开始）
    pub progress: Option<f64>,
    /// 已处理字节
    pub processed_bytes: u64,
    /// 成功记录数
    pub records_total: u64,
    /// 失败记录数
    pub records_failed: u64,
    /// 状态（`RUNNING` / `COMPLETED` / `PARTIAL` / `FAILED` / `CANCELLED`）
    pub status: ParsingStatus,
    /// 开始时刻
    pub started_at: Timestamp,
    /// 结束时刻（进行中为 `None`）
    pub completed_at: Option<Timestamp>,
    /// 产出数据集
    pub dataset_id: Option<DatasetId>,
    /// 可信度上限说明（§8：降级必须可查）
    pub confidence_limit: Option<String>,
}

/// 解析会话状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParsingStatus {
    /// 正在解析
    Running,
    /// 全部完成
    Completed,
    /// 部分完成（有已知缺口）
    Partial,
    /// 失败
    Failed,
    /// 已取消
    Cancelled,
}

impl ParsingStatus {
    /// 数据库标签。
    pub const fn label(self) -> &'static str {
        match self {
            ParsingStatus::Running => "RUNNING",
            ParsingStatus::Completed => "COMPLETED",
            ParsingStatus::Partial => "PARTIAL",
            ParsingStatus::Failed => "FAILED",
            ParsingStatus::Cancelled => "CANCELLED",
        }
    }

    /// 解析标签。
    pub fn parse(label: &str) -> Option<Self> {
        match label {
            "RUNNING" => Some(Self::Running),
            "COMPLETED" => Some(Self::Completed),
            "PARTIAL" => Some(Self::Partial),
            "FAILED" => Some(Self::Failed),
            "CANCELLED" => Some(Self::Cancelled),
            _ => None,
        }
    }

    /// 是否为终态（终态会话不得再被推进，否则历史会被后写覆盖）。
    pub const fn is_terminal(self) -> bool {
        !matches!(self, ParsingStatus::Running)
    }
}

impl ParsingSession {
    /// 起一个 RUNNING 会话。
    pub fn started(
        workspace_id: WorkspaceId,
        source_id: DataSourceId,
        parser_id: impl Into<String>,
        parser_version: impl Into<String>,
        dataset_id: Option<DatasetId>,
        at: Timestamp,
    ) -> Self {
        Self {
            id: jpa_kernel::Uuid::now_v7().to_string(),
            workspace_id,
            source_id,
            parser_id: parser_id.into(),
            parser_version: parser_version.into(),
            progress: Some(0.0),
            processed_bytes: 0,
            records_total: 0,
            records_failed: 0,
            status: ParsingStatus::Running,
            started_at: at.clone(),
            completed_at: None,
            dataset_id,
            confidence_limit: None,
        }
    }

    /// 已处理记录总数（成功 + 失败）。
    #[must_use]
    pub fn records_seen(&self) -> u64 {
        self.records_total + self.records_failed
    }

    fn to_row(&self) -> EntityRow {
        let mut row = EntityRow::new("parse_task", self.id.clone());
        row.set(
            "workspace_id",
            FieldValue::Text(self.workspace_id.to_string()),
        );
        row.set("status", FieldValue::Text(self.status.label().to_string()));
        row.set(
            "created_at",
            FieldValue::Integer(self.started_at.unix_millis().unwrap_or(0)),
        );
        row.set(
            "updated_at",
            FieldValue::Integer(
                self.completed_at
                    .as_ref()
                    .or(Some(&self.started_at))
                    .and_then(|t| t.unix_millis())
                    .unwrap_or(0),
            ),
        );
        row.set("source_id", FieldValue::Text(self.source_id.to_string()));
        row.set("parser_id", FieldValue::Text(self.parser_id.clone()));
        row.set(
            "parser_version",
            FieldValue::Text(self.parser_version.clone()),
        );
        row.set(
            "progress",
            self.progress.map_or(FieldValue::Null, FieldValue::Real),
        );
        row.set(
            "processed_bytes",
            FieldValue::Integer(self.processed_bytes as i64),
        );
        row.set(
            "records_total",
            FieldValue::Integer(self.records_total as i64),
        );
        row.set(
            "records_failed",
            FieldValue::Integer(self.records_failed as i64),
        );
        row.set(
            "started_at",
            FieldValue::Integer(self.started_at.unix_millis().unwrap_or(0)),
        );
        row.set(
            "completed_at",
            self.completed_at
                .as_ref()
                .and_then(Timestamp::unix_millis)
                .map_or(FieldValue::Null, FieldValue::Integer),
        );
        row.set(
            "dataset_id",
            self.dataset_id
                .map(|id| FieldValue::Text(id.to_string()))
                .unwrap_or(FieldValue::Null),
        );
        if let Some(limit) = &self.confidence_limit {
            row.set_extension("confidence_limit", serde_json::Value::String(limit.clone()));
        }
        row
    }

    fn from_row(workspace_id: WorkspaceId, row: &EntityRow) -> Option<Self> {
        let status = ParsingStatus::parse(row.text("status")?)?;
        let unsigned = |column: &str| row.integer(column).unwrap_or(0).max(0) as u64;
        Some(Self {
            id: row.text("id")?.to_string(),
            workspace_id,
            source_id: row.text("source_id")?.parse::<DataSourceId>().ok()?,
            parser_id: row.text("parser_id")?.to_string(),
            parser_version: row.text("parser_version")?.to_string(),
            progress: row.real("progress"),
            processed_bytes: unsigned("processed_bytes"),
            records_total: unsigned("records_total"),
            records_failed: unsigned("records_failed"),
            status,
            started_at: row
                .integer("started_at")
                .map(Timestamp::from_unix_millis)
                .unwrap_or_else(Timestamp::now),
            completed_at: row.integer("completed_at").map(Timestamp::from_unix_millis),
            dataset_id: row
                .text("dataset_id")
                .and_then(|v| v.parse::<DatasetId>().ok()),
            confidence_limit: row
                .extension("confidence_limit")
                .and_then(|v| v.as_str().map(str::to_string)),
        })
    }
}

/// 一条原始记录在来源文件里的位置（`raw_record_index` 行，DoD-2 的回溯单元）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordLocation {
    /// 所属数据资产
    pub asset_id: String,
    /// 记录起始字节偏移
    pub record_offset: u64,
    /// 记录字节长度
    pub record_length: u64,
    /// 记录类型（解析器给出的记录类型标签）
    pub record_type: String,
    /// 事件序号（同一文件内的第几个事件）
    pub event_index: Option<u64>,
    /// 行号（文本格式才有）
    pub line_number: Option<u64>,
    /// chunk 标识（JFR 才有）
    pub chunk_id: Option<String>,
}

impl RecordLocation {
    /// 组装定位串（报告与 UI 直接引用，形如 `asset:offset+len#event`）。
    #[must_use]
    pub fn locator(&self) -> String {
        let mut text = format!(
            "{}@{}+{}",
            self.asset_id, self.record_offset, self.record_length
        );
        if let Some(index) = self.event_index {
            text.push_str(&format!("#event={index}"));
        }
        if let Some(line) = self.line_number {
            text.push_str(&format!(":line={line}"));
        }
        if let Some(chunk) = &self.chunk_id {
            text.push_str(&format!(":chunk={chunk}"));
        }
        text
    }

    fn to_row(&self) -> EntityRow {
        let mut row = EntityRow::empty("raw_record_index");
        row.set(
            "id",
            FieldValue::Text(format!(
                "{}:{}:{}",
                self.asset_id, self.record_offset, self.record_type
            )),
        );
        row.set("asset_id", FieldValue::Text(self.asset_id.clone()));
        row.set(
            "record_offset",
            FieldValue::Integer(self.record_offset as i64),
        );
        row.set(
            "record_length",
            FieldValue::Integer(self.record_length as i64),
        );
        row.set("record_type", FieldValue::Text(self.record_type.clone()));
        row.set(
            "event_index",
            self.event_index
                .map(|v| FieldValue::Integer(v as i64))
                .unwrap_or(FieldValue::Null),
        );
        row.set(
            "line_number",
            self.line_number
                .map(|v| FieldValue::Integer(v as i64))
                .unwrap_or(FieldValue::Null),
        );
        row.set(
            "chunk_id",
            self.chunk_id
                .as_deref()
                .map_or(FieldValue::Null, |v| FieldValue::Text(v.to_string())),
        );
        row
    }

    fn from_row(row: &EntityRow) -> Option<Self> {
        let unsigned = |column: &str| row.integer(column).filter(|v| *v >= 0).map(|v| v as u64);
        Some(Self {
            asset_id: row.text("asset_id")?.to_string(),
            record_offset: unsigned("record_offset")?,
            record_length: unsigned("record_length")?,
            record_type: row.text("record_type")?.to_string(),
            event_index: unsigned("event_index"),
            line_number: unsigned("line_number"),
            chunk_id: row.text("chunk_id").map(str::to_string),
        })
    }
}

/// 会话与记录定位的仓储。
#[derive(Debug, Clone)]
pub struct SessionRepository {
    storage: Storage,
}

impl SessionRepository {
    /// 复用已打开的工作区存储。
    #[must_use]
    pub fn new(storage: Storage) -> Self {
        Self { storage }
    }

    /// 登记导入会话。同指纹已存在时**不新建来源**，返回既有 ID（§4.2 去重）。
    ///
    /// 去重键是内容指纹而不是路径：同一个文件被搬到别的目录、或同一份 GC Log
    /// 被两次采集，都不该在工作区里造出两个来源——否则「这份数据从哪来」会出现
    /// 两个互相矛盾的答案，而 §19 的溯源链正是靠来源唯一性成立的。
    pub fn register_import(&self, session: &ImportSession) -> Result<DataSourceId, JpaError> {
        if let Some(fingerprint) = session
            .fingerprint
            .as_deref()
            .filter(|text| !text.is_empty())
        {
            if let Some(existing) =
                self.find_import_by_fingerprint(session.workspace_id, fingerprint)?
            {
                return Ok(existing.source_id);
            }
        }
        self.storage
            .metadata()
            .put(&session.to_row())
            .map_err(|error| storage_error("session.register_import", &error))?;
        Ok(session.source_id)
    }

    /// 按指纹查已登记的来源。
    pub fn find_import_by_fingerprint(
        &self,
        workspace_id: WorkspaceId,
        fingerprint: &str,
    ) -> Result<Option<ImportSession>, JpaError> {
        let query = EntityQuery::new("data_source")
            .with_filter(ColumnFilter::text("workspace_id", workspace_id.to_string()))
            .with_filter(ColumnFilter::text("fingerprint", fingerprint))
            .with_page(jpa_kernel::PageRequest::first());
        let page = self
            .storage
            .metadata()
            .query(&query)
            .map_err(|error| storage_error("session.find_import", &error))?;
        Ok(page
            .items
            .iter()
            .find_map(|row| ImportSession::from_row(workspace_id, row)))
    }

    /// 读取导入会话。
    pub fn import_session(
        &self,
        workspace_id: WorkspaceId,
        source_id: DataSourceId,
    ) -> Result<Option<ImportSession>, JpaError> {
        let row = self
            .storage
            .metadata()
            .get("data_source", &source_id.to_string())
            .map_err(|error| storage_error("session.import_session", &error))?;
        Ok(row
            .as_ref()
            .and_then(|row| ImportSession::from_row(workspace_id, row)))
    }

    /// 起一个解析会话。
    pub fn start_parsing(&self, session: &ParsingSession) -> Result<(), JpaError> {
        self.storage
            .metadata()
            .put(&session.to_row())
            .map_err(|error| storage_error("session.start_parsing", &error))
    }

    /// 推进会话进度（终态会话拒绝再写，避免历史被后写覆盖）。
    pub fn update_parsing(&self, session: &ParsingSession) -> Result<(), JpaError> {
        let existing = self.parsing_session(&session.id)?;
        if let Some(found) = existing {
            if found.status.is_terminal() && session.status != found.status {
                return Err(JpaError::invalid_input(format!(
                    "解析会话 {} 已处于终态 {}，不得改写为 {}",
                    found.id,
                    found.status.label(),
                    session.status.label()
                ))
                .with_operation("data-access.session.update_parsing")
                .with_module("jpa-data-access"));
            }
        }
        self.storage
            .metadata()
            .put(&session.to_row())
            .map_err(|error| storage_error("session.update_parsing", &error))
    }

    /// 读取解析会话。
    pub fn parsing_session(&self, id: &str) -> Result<Option<ParsingSession>, JpaError> {
        let row = self
            .storage
            .metadata()
            .get("parse_task", id)
            .map_err(|error| storage_error("session.parsing_session", &error))?;
        // 工作区从行里读，`from_row` 需要它，因此这里取 `workspace_id` 列回填
        let workspace = row
            .as_ref()
            .and_then(|row| row.text("workspace_id"))
            .and_then(|v| v.parse::<WorkspaceId>().ok());
        let Some(row) = row else { return Ok(None) };
        let Some(workspace) = workspace else {
            return Err(JpaError::corrupted_data(format!(
                "解析会话 {id} 的 workspace_id 缺失或非法，无法归属工作区"
            ))
            .with_operation("data-access.session.parsing_session")
            .with_module("jpa-data-access"));
        };
        Ok(ParsingSession::from_row(workspace, &row))
    }

    /// 列出某数据集的解析会话（按开始时刻升序，便于还原导入时间线）。
    pub fn sessions_for_dataset(
        &self,
        dataset_id: DatasetId,
    ) -> Result<Vec<ParsingSession>, JpaError> {
        let mut out = Vec::new();
        let mut page = jpa_kernel::PageRequest::first();
        loop {
            let query = EntityQuery::new("parse_task")
                .with_filter(ColumnFilter::text("dataset_id", dataset_id.to_string()))
                .with_sort(SortSpec::asc("started_at"))
                .with_page(page);
            let result = self
                .storage
                .metadata()
                .query(&query)
                .map_err(|error| storage_error("session.list_for_dataset", &error))?;
            for row in &result.items {
                let workspace = row
                    .text("workspace_id")
                    .and_then(|v| v.parse::<WorkspaceId>().ok());
                let Some(workspace) = workspace else { continue };
                if let Some(session) = ParsingSession::from_row(workspace, row) {
                    out.push(session);
                }
            }
            if !result.has_more {
                break;
            }
            page = jpa_kernel::PageRequest::new(page.page + 1, jpa_kernel::DEFAULT_PAGE_SIZE)
                .map_err(|error| {
                    JpaError::invalid_input(format!("分页推进失败: {error}"))
                        .with_operation("data-access.session.list_for_dataset")
                        .with_module("jpa-data-access")
                })?;
        }
        Ok(out)
    }

    /// 写入一条记录定位。
    pub fn index_location(&self, location: &RecordLocation) -> Result<(), JpaError> {
        self.storage
            .metadata()
            .put(&location.to_row())
            .map_err(|error| storage_error("session.index_location", &error))
    }

    /// 批量写入记录定位（一次解析产出成百上千条，逐行 `put` 会绕过事务）。
    pub fn index_locations(&self, locations: &[RecordLocation]) -> Result<u64, JpaError> {
        let rows: Vec<EntityRow> = locations.iter().map(RecordLocation::to_row).collect();
        self.storage
            .metadata()
            .put_many(&rows)
            .map_err(|error| storage_error("session.index_locations", &error))
    }

    /// 按事件序号回溯定位。
    pub fn locate(
        &self,
        asset_id: &str,
        event_index: u64,
    ) -> Result<Option<RecordLocation>, JpaError> {
        let query = EntityQuery::new("raw_record_index")
            .with_filter(ColumnFilter::text("asset_id", asset_id))
            .with_filter(ColumnFilter::integer("event_index", event_index as i64))
            .with_page(jpa_kernel::PageRequest::first());
        let page = self
            .storage
            .metadata()
            .query(&query)
            .map_err(|error| storage_error("session.locate", &error))?;
        Ok(page.items.iter().find_map(RecordLocation::from_row))
    }

    /// 列出某个资产的全部定位（按偏移升序）。
    pub fn locations_for_asset(&self, asset_id: &str) -> Result<Vec<RecordLocation>, JpaError> {
        let query = EntityQuery::new("raw_record_index")
            .with_filter(ColumnFilter::text("asset_id", asset_id))
            .with_sort(SortSpec::asc("record_offset"))
            .with_page(jpa_kernel::PageRequest::new(1, jpa_kernel::MAX_PAGE_SIZE).unwrap());
        let page = self
            .storage
            .metadata()
            .query(&query)
            .map_err(|error| storage_error("session.locations_for_asset", &error))?;
        Ok(page
            .items
            .iter()
            .filter_map(RecordLocation::from_row)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_labels_round_trip_and_terminality_is_explicit() {
        for status in [
            ParsingStatus::Running,
            ParsingStatus::Completed,
            ParsingStatus::Partial,
            ParsingStatus::Failed,
            ParsingStatus::Cancelled,
        ] {
            assert_eq!(ParsingStatus::parse(status.label()), Some(status));
        }
        assert!(!ParsingStatus::Running.is_terminal());
        assert!(ParsingStatus::Partial.is_terminal());
        assert_eq!(
            ParsingStatus::parse("PARTIAL"),
            Some(ParsingStatus::Partial)
        );
        assert_eq!(ParsingStatus::parse("DONE"), None);
    }

    #[test]
    fn locator_keeps_optional_parts_distinguishable_from_zero() {
        let base = RecordLocation {
            asset_id: "asset-1".to_string(),
            record_offset: 4_096,
            record_length: 128,
            record_type: "jdk.GarbageCollection".to_string(),
            event_index: Some(0),
            line_number: None,
            chunk_id: None,
        };
        let text = base.locator();
        assert!(text.contains("asset-1@4096+128"), "{text}");
        assert!(text.contains("#event=0"), "{text}");
        assert!(!text.contains("line="), "{text}");
        assert!(!text.contains("chunk="), "{text}");
    }

    #[test]
    fn records_seen_adds_failures() {
        let workspace = WorkspaceId::new();
        let mut session = ParsingSession::started(
            workspace,
            DataSourceId::new(),
            "gclog",
            "1.0.0",
            None,
            Timestamp::now(),
        );
        assert_eq!(session.records_seen(), 0);
        session.records_total = 7;
        session.records_failed = 2;
        assert_eq!(session.records_seen(), 9);
        assert_eq!(session.progress, Some(0.0));
    }
}
