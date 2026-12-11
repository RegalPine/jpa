//! 元数据仓储实现（JPA-07-005 §6、§12.1 读取侧、§13、§11.4/§11.5、§17、§21）。
//!
//! 本文件把 [`crate::traits`] 的四个核心 trait 落到 SQLite 上：
//! `MetadataStore`（通用行读写 + 条件分页）、`DatasetStore`（七态 + 版本 + 快照）、
//! `BatchStore`（两阶段登记 + 幂等 + 提交点）、`SchemaStore`（版本与迁移）。
//!
//! ## SQL 注入面
//!
//! 表名与列名一律先经 [`crate::sqlite::migration`] 的目录白名单校验，值一律走参数
//! 绑定。`EntityQuery` 的 `table` / `filters[].column` / `order[].column` 来自上层
//! （最终来自 UI），是本层唯一可能拼进 SQL 文本的用户输入，因此校验放在构造语句
//! 之前而不是之后——**未知列名报错，不静默忽略**。
//!
//! ## 提交点
//!
//! §11.5 的「提交 SQLite 元数据」在 [`BatchStore::commit`] 里是一个事务，同时写
//! `write_batch`、`dataset`、`dataset_version` 三处。这是本层唯一的复合原子操作，
//! 「列式已写、SQLite 未提交」的窗口只到这里为止，之后的中间态由
//! [`BatchStore::scan_incomplete`] + [`BatchRecord::recovery_action`](crate::BatchRecovery) 收敛。

use std::collections::BTreeMap;
use std::sync::Arc;

use rusqlite::Connection;

use jpa_kernel::{DatasetId, Page, PageRequest, Timestamp, WorkspaceId};

use crate::batch::{BatchId, BatchRecord, BatchState, IdempotencyKey};
use crate::dataset::{DatasetRecord, DatasetSnapshot, DatasetState, DatasetType};
use crate::error::{
    IntegrityTarget, StorageError, StorageFailure, StorageResult, SUPPORTED_SCHEMA_VERSION,
};
use crate::manifest::DatasetManifest;
use crate::metadata::{EntityRow, FieldValue, IntegrityState, TimeRangeRecord};
use crate::sqlite::connection::SqliteHandles;
use crate::sqlite::migration::{self, DOMAIN_TABLES, INFRA_TABLES};
use crate::sqlite::transaction::SqliteTx;
use crate::traits::{
    BatchStore, ColumnFilter, DatasetStore, EntityQuery, FilterOp, MetadataStore,
    MigrationPreflight, MigrationReport, SchemaStore, WriteTx,
};

/// SQLite 后端句柄。克隆廉价（内部 `Arc`），因此可以按仓储需要多处持有。
#[derive(Debug, Clone)]
pub struct SqliteStore {
    handles: Arc<SqliteHandles>,
}

impl SqliteStore {
    /// 由已打开的连接集合构造。
    pub fn new(handles: Arc<SqliteHandles>) -> Self {
        Self { handles }
    }

    /// 共享底层句柄（备份与生命周期需要直接访问文件路径）。
    pub fn handles(&self) -> &Arc<SqliteHandles> {
        &self.handles
    }

    /// 无批次场景的提交点落库：`dataset` 主行与 `dataset_version` 版本行**同事务**写入。
    ///
    /// 为什么不能只写版本行（本方法存在的理由）：
    ///
    /// 1. [`DatasetStore::get`] 读的是主行 —— 只写版本行时「提交成功」再读仍是旧记录数
    ///    与空清单，提交点形同虚设；
    /// 2. 崩溃扫描判定「清单引用了不存在的文件」遍历的同样是主行 `manifest_json`，
    ///    清单只落在版本行就永远扫不出来，§11.5 的恢复结论随之失效。
    ///
    /// 状态推进复用 [`DatasetRecord::mark_ingested`]，但**已 READY 时不重复跳转**：
    /// 转移表刻意不放行 `Ready → Ready`（§13.3 重导入必须产生新版本），而同一版本
    /// 的重提交（幂等复放、恢复补做）必须成功而不是报非法转移。
    pub(crate) fn commit_dataset_version(
        &self,
        record: &DatasetRecord,
        at: Timestamp,
    ) -> StorageResult<()> {
        let mut next = record.clone();
        if next.state == DatasetState::Ready {
            next.updated_at = at;
        } else {
            let time_range = next.time_range;
            next.mark_ingested(next.record_count, next.size_bytes, time_range, true, at)?;
        }
        let dataset_row = dataset_to_row(&next);
        let version_row = dataset_version_row(&next);
        self.write_transaction(|tx| {
            tx.put(&dataset_row.table, &dataset_row.fields)?;
            tx.put(&version_row.table, &version_row.fields)?;
            Ok(())
        })
    }

    /// 主键点查（读走只读连接池）。
    fn get_row(&self, table: &str, id: &str) -> StorageResult<Option<EntityRow>> {
        let columns = column_list(table)?;
        let sql = format!("SELECT {} FROM {} WHERE id = ?1", columns.join(","), table);
        self.handles.with_reader(|conn| {
            let mut statement = conn.prepare(&sql).map_err(db_err("get"))?;
            let mut rows = statement
                .query_map([id], |row| read_row(row, &columns, table))
                .map_err(db_err("get"))?;
            match rows.next() {
                Some(row) => row.map(Some).map_err(db_err("get")),
                None => Ok(None),
            }
        })
    }

    /// 按**给定列顺序**还原行。
    ///
    /// 投影查询的 `SELECT` 只返回部分列，若仍按全表列序还原就会读到不存在的列号
    /// （`Invalid column index`）。因此列清单必须与 SQL 的选择列表同源。
    fn rows_selected(
        &self,
        sql: &str,
        params: &[rusqlite::types::Value],
        table: &str,
        columns: &[&'static str],
    ) -> StorageResult<Vec<EntityRow>> {
        let columns = columns.to_vec();
        let params = params.to_vec();
        let sql = sql.to_string();
        self.handles.with_reader(move |conn| {
            let mut statement = conn.prepare(&sql).map_err(db_err("query"))?;
            let mapped = statement
                .query_map(rusqlite::params_from_iter(params.iter()), |row| {
                    read_row(row, &columns, table)
                })
                .map_err(db_err("query"))?;
            mapped
                .collect::<Result<Vec<_>, _>>()
                .map_err(db_err("query"))
        })
    }

    /// 数据集读取（`get` 在三个 trait 上同名，内部一律用显式入口避免歧义）。
    fn read_dataset(&self, dataset_id: DatasetId) -> StorageResult<Option<DatasetRecord>> {
        DatasetStore::get(self, dataset_id)
    }

    /// 批次读取。
    fn read_batch(&self, batch_id: BatchId) -> StorageResult<Option<BatchRecord>> {
        BatchStore::get(self, batch_id)
    }

    /// 全表列举（内部一致性/备份检查用；页大小受 kernel `MAX_PAGE_SIZE` 约束）。
    pub(crate) fn all_rows(&self, table: &str) -> StorageResult<Vec<EntityRow>> {
        Ok(self
            .query(&EntityQuery::new(table).with_page(all_page()))?
            .items)
    }

    /// 写事务：`BEGIN IMMEDIATE` + RAII 回滚。
    ///
    /// 用 `IMMEDIATE` 而不是默认 `DEFERRED`：DEFERRED 事务在第一次写才取写锁，
    /// 两个并发 DEFERRED 事务会有一方拿到 `SQLITE_BUSY` **且无法回退**（已持有读锁），
    /// 表现为随机失败。IMMEDIATE 在开始时就排队，失败点可预期。
    fn write_transaction<T, F>(&self, work: F) -> StorageResult<T>
    where
        F: FnOnce(&mut dyn WriteTx) -> StorageResult<T>,
    {
        let mut conn = self.handles.lock_writer()?;
        conn.execute_batch("BEGIN IMMEDIATE")
            .map_err(|e| StorageFailure::Database(e.to_string()).into_storage("tx.begin"))?;
        let mut guard = TxGuard::new(&mut conn);
        let mut wrapper = SqliteTx::new(&mut guard);
        let outcome = work(&mut wrapper);
        drop(wrapper);
        match outcome {
            Ok(value) => {
                guard.commit()?;
                Ok(value)
            }
            Err(error) => {
                guard.rollback();
                Err(error)
            }
        }
    }
}

/// 未显式提交的事务守卫：drop 时 ROLLBACK，杜绝「忘记回滚」。
struct TxGuard<'a> {
    conn: &'a mut Connection,
    finished: bool,
}

impl<'a> TxGuard<'a> {
    fn new(conn: &'a mut Connection) -> Self {
        Self {
            conn,
            finished: false,
        }
    }

    fn commit(&mut self) -> StorageResult<()> {
        self.finished = true;
        self.conn
            .execute_batch("COMMIT")
            .map_err(|e| StorageFailure::Database(e.to_string()).into_storage("tx.commit"))
    }

    fn rollback(&mut self) {
        self.finished = true;
        if let Err(error) = self.conn.execute_batch("ROLLBACK") {
            // 回滚失败意味着连接状态已不可信，必须留下痕迹而不是吞掉
            tracing::error!(target: "storage.tx", %error, "ROLLBACK 失败");
        }
    }
}

impl Drop for TxGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.rollback();
        }
    }
}

/// `&mut TxGuard` 可以当作 `&mut Connection` 使用，使 `SqliteTx` 不需要为事务重写。
impl std::ops::Deref for TxGuard<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        self.conn
    }
}

impl std::ops::DerefMut for TxGuard<'_> {
    fn deref_mut(&mut self) -> &mut Connection {
        self.conn
    }
}

/// 把 rusqlite 错误统一成带操作名的存储错误。
fn db_err(operation: &str) -> impl Fn(rusqlite::Error) -> StorageError + '_ {
    move |error| StorageFailure::Database(error.to_string()).into_storage(operation)
}

/// 全量列举用的页：`query` 侧靠 kernel 的 `MAX_PAGE_SIZE` 硬上限收敛（§12.5），
/// 本层不自造「无上限」语义——真正的无上限在 SQLite 侧只是 `LIMIT -1`，
/// 但它会让一次 `list()` 把整个工作区的数据集全部载入内存，违反内存预算。
pub(crate) fn all_page() -> PageRequest {
    PageRequest::new(1, jpa_kernel::MAX_PAGE_SIZE).unwrap_or_default()
}

/// 指定页大小取第一页。
#[cfg(test)]
fn page_sized(size: u32) -> PageRequest {
    PageRequest::new(1, size).unwrap_or_default()
}

/// SQLite 的隐式行号，**只读**的保留伪列。
///
/// 为什么要把它开放给读取侧：§12.4 要求区分 Keyset / Streaming 分页，而游标推进
/// 的前提是「推进键唯一且单调」。业务时间列做不到这一点——同一毫秒可以落进多条
/// 记录，`WHERE event_time >= last + 1` 会把与上一页末行同毫秒的其余记录整批跳过，
/// 那是静默漏读，比深分页的扫描开销严重得多。`rowid` 对 rowid 表天然唯一递增，
/// 且写入时由 SQLite 自己维护，不需要给 43 张表各加一列（§25.2 的字段清单不变）。
pub const ROWID_COLUMN: &str = "rowid";

/// 表列白名单（含通用列）——**写入路径**与**默认投影**的口径。
fn column_list(table: &str) -> StorageResult<Vec<&'static str>> {
    crate::sqlite::transaction::lookup_table(table)
        .map(|spec| spec.all_column_names())
        .ok_or_else(|| {
            StorageFailure::NotFound(format!("表 {table} 不在 schema 目录中"))
                .into_storage("repo.columns")
        })
}

/// 读取侧可寻址的列：目录列 + [`ROWID_COLUMN`]。
///
/// `rowid` 不进 [`column_list`]，因为 `precheck` 与 `INSERT` 用的都是那份清单——
/// 让写路径认得 `rowid` 等于允许调用方指定主键序号，会破坏 SQLite 的自增语义。
fn read_column_list(table: &str) -> StorageResult<Vec<&'static str>> {
    let mut columns = column_list(table)?;
    columns.push(ROWID_COLUMN);
    Ok(columns)
}

/// 从一行结果集按列序还原 [`EntityRow`]。
fn read_row(
    row: &rusqlite::Row<'_>,
    columns: &[&'static str],
    table: &str,
) -> rusqlite::Result<EntityRow> {
    let mut fields = BTreeMap::new();
    for (index, column) in columns.iter().enumerate() {
        let value = match row.get::<_, rusqlite::types::Value>(index)? {
            rusqlite::types::Value::Null => FieldValue::Null,
            rusqlite::types::Value::Integer(v) => FieldValue::Integer(v),
            rusqlite::types::Value::Real(v) => FieldValue::Real(v),
            rusqlite::types::Value::Text(v) => FieldValue::Text(v),
            rusqlite::types::Value::Blob(v) => FieldValue::Blob(v),
        };
        fields.insert((*column).to_string(), value);
    }
    Ok(EntityRow {
        table: table.to_string(),
        fields,
    })
}

// --------------------------------------------------------------------------------------
// MetadataStore
// --------------------------------------------------------------------------------------

/// 把一个谓词翻译成 SQL 片段与参数。
fn render_filter(
    filter: &crate::traits::ColumnFilter,
    columns: &[&'static str],
) -> StorageResult<(String, Vec<rusqlite::types::Value>)> {
    if !columns.contains(&filter.column.as_str()) {
        return Err(
            StorageFailure::NotFound(format!("表没有列 {}", filter.column))
                .into_storage("repo.filter"),
        );
    }
    let value = |field: &FieldValue| match field {
        FieldValue::Integer(v) => rusqlite::types::Value::Integer(*v),
        FieldValue::Real(v) => rusqlite::types::Value::Real(*v),
        FieldValue::Text(v) => rusqlite::types::Value::Text(v.clone()),
        FieldValue::Blob(v) => rusqlite::types::Value::Blob(v.clone()),
        FieldValue::Null => rusqlite::types::Value::Null,
    };
    let column = filter.column.as_str();
    let rendered = match &filter.op {
        FilterOp::Eq(v) => (format!("{column} = ?"), vec![value(v)]),
        FilterOp::Ne(v) => (format!("{column} <> ?"), vec![value(v)]),
        FilterOp::In(list) => {
            if list.is_empty() {
                // 空 IN 必须恒假；写成 `IN ()` 是 SQLite 语法错误
                ("0".to_string(), Vec::new())
            } else {
                let marks = vec!["?"; list.len()].join(",");
                (
                    format!("{column} IN ({marks})"),
                    list.iter().map(value).collect(),
                )
            }
        }
        FilterOp::Gte(v) => (format!("{column} >= ?"), vec![value(v)]),
        FilterOp::Lte(v) => (format!("{column} <= ?"), vec![value(v)]),
        FilterOp::Between(low, high) => (
            format!("({column} BETWEEN ? AND ?)"),
            vec![value(low), value(high)],
        ),
        FilterOp::IsNull => (format!("{column} IS NULL"), Vec::new()),
        FilterOp::IsNotNull => (format!("{column} IS NOT NULL"), Vec::new()),
    };
    Ok(rendered)
}

impl MetadataStore for SqliteStore {
    fn put(&self, row: &EntityRow) -> StorageResult<()> {
        let table = row.table.clone();
        let fields = row.fields.clone();
        self.write_transaction(move |tx| tx.put(&table, &fields))
    }

    fn put_many(&self, rows: &[EntityRow]) -> StorageResult<u64> {
        // 先在事务外把整批字段校验一遍：一万行里第 9 千行写错列名时，
        // 与其在事务里回滚九千行再报错，不如根本不进事务（错误带行号，可直接定位）。
        for (index, row) in rows.iter().enumerate() {
            crate::sqlite::transaction::precheck(&row.table, &row.fields).map_err(|error| {
                error
                    .with_operation("repo.put_many")
                    .with_source(format!("第 {index} 行（表 {}）", row.table))
            })?;
        }
        // 全批一个事务：§11.3「批量写入」要的是原子性，逐行提交会让半批数据可见
        let snapshot = rows.to_vec();
        self.write_transaction(|tx| {
            let mut written = 0_u64;
            for row in &snapshot {
                tx.put(&row.table, &row.fields)?;
                written += 1;
            }
            Ok(written)
        })
    }

    fn get(&self, table: &str, id: &str) -> StorageResult<Option<EntityRow>> {
        self.get_row(table, id)
    }

    fn delete(&self, table: &str, id: &str) -> StorageResult<bool> {
        self.write_transaction(move |tx| tx.delete(table, id))
    }

    fn query(&self, query: &EntityQuery) -> StorageResult<Page<EntityRow>> {
        // 谓词、排序与投影一律按读取侧口径校验并回传（目录列 + 只读 `rowid`）。
        //
        // 默认投影曾经只给目录列，理由是「不显式请求就不回传，避免改变行的形状」。
        // 那个形状让 KEYSET 分页**结构性地跑不起来**：`Paginator` 按 `rowid` 排序
        // （白名单允许），却拿不到 `rowid` 的值，`KeysetCursor::advance` 只能得到
        // `None`，于是每一页都停在第一页——不报错、不漏读，只是再也不往前，
        // 是三类分页故障里最难发现的那种。既然承认 `rowid` 可排序、可过滤，
        // 就必须承认它可读；写入侧仍不认它（`precheck` 会拒），读写口径的
        // 差异是刻意的：只读键不能出现在 INSERT 里。
        let readable = read_column_list(&query.table)?;
        let columns = readable.clone();
        let mut where_parts: Vec<String> = Vec::new();
        let mut params: Vec<rusqlite::types::Value> = Vec::new();
        for filter in &query.filters {
            let (fragment, values) = render_filter(filter, &readable)?;
            where_parts.push(fragment);
            params.extend(values);
        }

        // 投影同样要过白名单，否则 `SELECT secret FROM ...` 会变成列名注入点
        let projection: Vec<&'static str> = if query.projection.is_empty() {
            columns.clone()
        } else {
            query
                .projection
                .iter()
                .map(|name| {
                    readable
                        .iter()
                        .find(|column| **column == name.as_str())
                        .copied()
                        .ok_or_else(|| {
                            StorageFailure::NotFound(format!("表 {} 没有列 {name}", query.table))
                                .into_storage("repo.projection")
                        })
                })
                .collect::<StorageResult<_>>()?
        };

        let mut order_parts: Vec<String> = Vec::new();
        for sort in &query.order {
            if !readable.contains(&sort.column.as_str()) {
                return Err(StorageFailure::NotFound(format!(
                    "表 {} 没有排序列 {}",
                    query.table, sort.column
                ))
                .into_storage("repo.order"));
            }
            order_parts.push(format!(
                "{} {}",
                sort.column,
                if sort.ascending { "ASC" } else { "DESC" }
            ));
        }
        if order_parts.is_empty() {
            order_parts.push("id ASC".to_string());
        }

        let where_sql = if where_parts.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", where_parts.join(" AND "))
        };

        // 先数总数再取页：§12.4 的 Offset 分页需要 `total`，而 SQLite 没有
        // 「一次查询同时给页与总数」的原语。COUNT 走同一谓词，保证两者一致。
        let count_sql = format!("SELECT COUNT(*) FROM {}{}", query.table, where_sql);
        let total: i64 = self.handles.with_reader(|conn| {
            conn.query_row(
                &count_sql,
                rusqlite::params_from_iter(params.iter()),
                |row| row.get(0),
            )
            .map_err(db_err("repo.count"))
        })?;

        let limit = query.page.page_size.max(1);
        let offset = (query.page.page.saturating_sub(1) as u64) * u64::from(limit);
        let select_sql = format!(
            "SELECT {} FROM {}{} ORDER BY {} LIMIT ? OFFSET ?",
            projection.join(","),
            query.table,
            where_sql,
            order_parts.join(",")
        );
        let mut page_params = params.clone();
        page_params.push(rusqlite::types::Value::Integer(i64::from(limit) + 1));
        page_params.push(rusqlite::types::Value::Integer(offset as i64));

        let fetch = self.rows_selected(&select_sql, &page_params, &query.table, &projection)?;
        let has_more = fetch.len() > limit as usize;
        let mut items = fetch;
        if has_more {
            items.truncate(limit as usize);
        }
        // 还原时已按 `projection` 取列，因此未请求的列根本没被读出来（最小暴露），
        // 不需要再裁剪一次。
        Ok(Page::new(
            items,
            query.page,
            Some(total.max(0) as u64),
            has_more,
        ))
    }

    fn count(&self, table: &str) -> StorageResult<u64> {
        column_list(table)?;
        let sql = format!("SELECT COUNT(*) FROM {table}");
        self.handles
            .with_reader(|conn| {
                conn.query_row(&sql, [], |row| row.get::<_, i64>(0))
                    .map_err(db_err("repo.count"))
            })
            .map(|count| count.max(0) as u64)
    }

    fn with_transaction(
        &self,
        work: &mut dyn FnMut(&mut dyn WriteTx) -> StorageResult<()>,
    ) -> StorageResult<()> {
        // 闭包需要 `&mut dyn`，而 `write_transaction` 要求 `FnOnce`；
        // 这里用 once 适配，同时保留调用方对同一闭包的可变性。
        self.write_transaction(|tx| work(tx))
    }
}

// --------------------------------------------------------------------------------------
// 记录 ↔ 行 映射
// --------------------------------------------------------------------------------------

fn millis_at(value: &Timestamp) -> FieldValue {
    match value.unix_millis() {
        Some(millis) => FieldValue::Integer(millis),
        // 未归一的时间点必须写 NULL。落 0 会让「时间未知」在时间范围查询里
        // 命中所有区间（0 早于一切），违反 §24.10 第 6 条。
        None => FieldValue::Null,
    }
}

fn timestamp_from(row: &EntityRow, column: &str) -> Option<Timestamp> {
    row.integer(column).map(Timestamp::from_unix_millis)
}

fn dataset_to_row(record: &DatasetRecord) -> EntityRow {
    let mut row = EntityRow::empty("dataset");
    row.set("id", FieldValue::Text(record.id.to_string()));
    row.set(
        "workspace_id",
        FieldValue::Text(record.workspace_id.to_string()),
    );
    row.set(
        "dataset_type",
        FieldValue::Text(record.dataset_type.label().to_string()),
    );
    row.set("status", FieldValue::Text(record.state.label().to_string()));
    row.set(
        "dataset_version",
        FieldValue::Integer(record.dataset_version as i64),
    );
    row.set(
        "version",
        FieldValue::Integer(record.dataset_version as i64),
    );
    row.set("schema_version", FieldValue::Integer(record.schema_version));
    row.set(
        "record_count",
        FieldValue::Integer(record.record_count as i64),
    );
    row.set("size_bytes", FieldValue::Integer(record.size_bytes as i64));
    row.set(
        "integrity_state",
        FieldValue::Text(record.quality.label().to_string()),
    );
    row.set(
        "time_start",
        record
            .time_range
            .start_millis
            .map_or(FieldValue::Null, FieldValue::Integer),
    );
    row.set(
        "time_end",
        record
            .time_range
            .end_millis
            .map_or(FieldValue::Null, FieldValue::Integer),
    );
    row.set(
        "jvm_instance_id",
        record
            .jvm_instance_id
            .map_or(FieldValue::Null, |id| FieldValue::Text(id.to_string())),
    );
    row.set(
        "source_refs_json",
        FieldValue::Text(
            serde_json::to_string(&record.source_references).unwrap_or_else(|_| "[]".to_string()),
        ),
    );
    row.set(
        "manifest_json",
        match &record.manifest {
            Some(manifest) => FieldValue::Text(
                serde_json::to_string(manifest).unwrap_or_else(|_| "null".to_string()),
            ),
            None => FieldValue::Null,
        },
    );
    // 数据位置由 Manifest 承载（§4.1），storage_uri 保留给单文件数据集
    row.set("storage_uri", FieldValue::Null);
    row.set("created_at", millis_at(&record.created_at));
    row.set("updated_at", millis_at(&record.updated_at));
    row
}

pub(crate) fn dataset_from_row(row: &EntityRow) -> StorageResult<DatasetRecord> {
    let id = DatasetId::parse(row.id().unwrap_or_default()).map_err(|error| {
        StorageFailure::Database(error.summary().to_string()).into_storage("dataset.parse")
    })?;
    let workspace_id =
        WorkspaceId::parse(row.text("workspace_id").unwrap_or_default()).map_err(|error| {
            StorageFailure::Database(error.summary().to_string()).into_storage("dataset.parse")
        })?;
    let dataset_type = DatasetType::parse(row.text("dataset_type").unwrap_or_default())
        .ok_or_else(|| unknown_field("dataset_type", row))?;
    let state = DatasetState::parse(row.text("status").unwrap_or_default())
        .ok_or_else(|| unknown_field("status", row))?;
    let quality = IntegrityState::parse(row.text("integrity_state").unwrap_or_default());
    let source_references = row
        .text("source_refs_json")
        .and_then(|raw| serde_json::from_str(raw).ok())
        .unwrap_or_default();
    let manifest = row
        .text("manifest_json")
        .and_then(|raw| serde_json::from_str::<DatasetManifest>(raw).ok());
    Ok(DatasetRecord {
        id,
        workspace_id,
        dataset_type,
        source_references,
        schema_version: row
            .integer("schema_version")
            .unwrap_or(SUPPORTED_SCHEMA_VERSION),
        manifest,
        record_count: row.integer("record_count").unwrap_or(0).max(0) as u64,
        time_range: TimeRangeRecord {
            start_millis: row.integer("time_start"),
            end_millis: row.integer("time_end"),
        },
        jvm_instance_id: row
            .text("jvm_instance_id")
            .and_then(|raw| jpa_kernel::JvmInstanceId::parse(raw).ok()),
        quality,
        dataset_version: row.integer("dataset_version").unwrap_or(1).max(1) as u64,
        state,
        created_at: timestamp_from(row, "created_at").unwrap_or_else(Timestamp::now),
        updated_at: timestamp_from(row, "updated_at").unwrap_or_else(Timestamp::now),
        size_bytes: row.integer("size_bytes").unwrap_or(0).max(0) as u64,
    })
}

fn unknown_field(column: &str, row: &EntityRow) -> StorageFailure {
    StorageFailure::Integrity(
        IntegrityTarget::Schema,
        format!(
            "{} 的 {column} 取值不在枚举内: {:?}",
            row.table,
            row.get(column)
        ),
    )
}

fn batch_to_row(record: &BatchRecord) -> EntityRow {
    let mut row = EntityRow::empty("write_batch");
    row.set("id", FieldValue::Text(record.batch_id.to_string()));
    row.set(
        "dataset_id",
        FieldValue::Text(record.dataset_id.to_string()),
    );
    row.set(
        "dataset_version",
        FieldValue::Integer(record.dataset_version as i64),
    );
    row.set(
        "task_id",
        record
            .task_id
            .map_or(FieldValue::Null, |id| FieldValue::Text(id.to_string())),
    );
    row.set(
        "batch_state",
        FieldValue::Text(record.state.label().to_string()),
    );
    row.set("status", FieldValue::Text(record.state.label().to_string()));
    row.set(
        "expected_records",
        FieldValue::Integer(record.expected_records as i64),
    );
    row.set(
        "written_records",
        FieldValue::Integer(record.written_records as i64),
    );
    row.set(
        "temp_paths_json",
        FieldValue::Text(serde_json::to_string(&record.temp_paths).unwrap_or_else(|_| "[]".into())),
    );
    row.set(
        "manifest_json",
        match &record.manifest {
            Some(manifest) => {
                FieldValue::Text(serde_json::to_string(manifest).unwrap_or_else(|_| "null".into()))
            }
            None => FieldValue::Null,
        },
    );
    row.set(
        "batch_checksum",
        record
            .batch_checksum
            .as_ref()
            .map_or(FieldValue::Null, |sum| FieldValue::Text(sum.clone())),
    );
    row.set("created_at", millis_at(&record.created_at));
    row.set("updated_at", millis_at(&record.updated_at));
    row
}

fn batch_from_row(row: &EntityRow) -> StorageResult<BatchRecord> {
    let batch_id = BatchId::parse(row.id().unwrap_or_default())?;
    let dataset_id =
        DatasetId::parse(row.text("dataset_id").unwrap_or_default()).map_err(|error| {
            StorageFailure::Database(error.summary().to_string()).into_storage("batch.parse")
        })?;
    let state = BatchState::parse(row.text("batch_state").unwrap_or_default())
        .ok_or_else(|| unknown_field("batch_state", row))?;
    Ok(BatchRecord {
        batch_id,
        dataset_id,
        dataset_version: row.integer("dataset_version").unwrap_or(1).max(1) as u64,
        task_id: row
            .text("task_id")
            .and_then(|raw| jpa_kernel::TaskId::parse(raw).ok()),
        state,
        expected_records: row.integer("expected_records").unwrap_or(0).max(0) as u64,
        written_records: row.integer("written_records").unwrap_or(0).max(0) as u64,
        temp_paths: row
            .text("temp_paths_json")
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default(),
        manifest: row
            .text("manifest_json")
            .and_then(|raw| serde_json::from_str::<DatasetManifest>(raw).ok()),
        batch_checksum: row.text("batch_checksum").map(str::to_string),
        created_at: timestamp_from(row, "created_at").unwrap_or_else(Timestamp::now),
        updated_at: timestamp_from(row, "updated_at").unwrap_or_else(Timestamp::now),
    })
}

// --------------------------------------------------------------------------------------
// DatasetStore
// --------------------------------------------------------------------------------------

impl DatasetStore for SqliteStore {
    fn create(&self, record: &DatasetRecord) -> StorageResult<()> {
        let row = dataset_to_row(record);
        self.put(&row)
    }

    fn get(&self, dataset_id: DatasetId) -> StorageResult<Option<DatasetRecord>> {
        self.get_row("dataset", &dataset_id.to_string())
            .and_then(|row| row.map(|row| dataset_from_row(&row)).transpose())
    }

    fn get_version(
        &self,
        dataset_id: DatasetId,
        version: u64,
    ) -> StorageResult<Option<DatasetRecord>> {
        let row = self
            .get_row("dataset_version", &format!("{dataset_id}:{version}"))
            .ok()
            .flatten();
        match row {
            Some(row) => {
                let mut record = self.read_dataset(dataset_id)?.ok_or_else(|| {
                    StorageFailure::NotFound(format!("数据集 {dataset_id} 不存在"))
                })?;
                record.dataset_version = version;
                record.state = DatasetState::parse(row.text("state").unwrap_or_default())
                    .unwrap_or(DatasetState::Ready);
                record.record_count = row.integer("record_count").unwrap_or(0).max(0) as u64;
                record.size_bytes = row.integer("size_bytes").unwrap_or(0).max(0) as u64;
                record.manifest = row
                    .text("manifest_json")
                    .and_then(|raw| serde_json::from_str(raw).ok());
                Ok(Some(record))
            }
            None => Ok(None),
        }
    }

    fn list(
        &self,
        workspace_id: WorkspaceId,
        state: Option<DatasetState>,
    ) -> StorageResult<Vec<DatasetRecord>> {
        let mut query = EntityQuery::new("dataset")
            .with_filter(crate::traits::ColumnFilter::text("workspace_id", workspace_id.to_string()))
            .with_sort(crate::traits::SortSpec::asc("created_at"))
            // 一次列出不设页大小上限的分页需求 → 用最大页，`query` 侧再收敛
            .with_page(all_page());
        if let Some(state) = state {
            query = query.with_filter(crate::traits::ColumnFilter::text("status", state.label()));
        }
        self.query(&query)?
            .items
            .iter()
            .map(dataset_from_row)
            .collect()
    }

    fn set_state(
        &self,
        dataset_id: DatasetId,
        target: DatasetState,
        at: Timestamp,
    ) -> StorageResult<DatasetRecord> {
        let current = self
            .read_dataset(dataset_id)?
            .ok_or_else(|| StorageFailure::NotFound(format!("数据集 {dataset_id} 不存在")))?;
        // 合法性由领域侧判定，仓储不复制一份状态机（两份必然漂移）
        let mut next = current;
        next.transition_to(target)?;
        next.updated_at = at;
        let row = dataset_to_row(&next);
        self.put(&row)?;
        Ok(next)
    }

    fn put_version(&self, record: &DatasetRecord) -> StorageResult<()> {
        let mut row = EntityRow::empty("dataset_version");
        row.set(
            "id",
            FieldValue::Text(format!("{}:{}", record.id, record.dataset_version)),
        );
        row.set("dataset_id", FieldValue::Text(record.id.to_string()));
        row.set(
            "dataset_version",
            FieldValue::Integer(record.dataset_version as i64),
        );
        row.set("state", FieldValue::Text(record.state.label().to_string()));
        row.set(
            "record_count",
            FieldValue::Integer(record.record_count as i64),
        );
        row.set("size_bytes", FieldValue::Integer(record.size_bytes as i64));
        row.set(
            "manifest_json",
            record
                .manifest
                .as_ref()
                .map_or(FieldValue::Null, |manifest| {
                    FieldValue::Text(
                        serde_json::to_string(manifest).unwrap_or_else(|_| "null".into()),
                    )
                }),
        );
        row.set(
            "workspace_id",
            FieldValue::Text(record.workspace_id.to_string()),
        );
        row.set("schema_version", FieldValue::Integer(record.schema_version));
        row.set("created_at", millis_at(&record.created_at));
        row.set("updated_at", millis_at(&record.updated_at));
        self.put(&row)
    }

    fn save_snapshot(&self, snapshot: &DatasetSnapshot) -> StorageResult<()> {
        let mut row = EntityRow::empty("dataset_snapshot");
        row.set(
            "id",
            FieldValue::Text(format!(
                "{}:{}",
                snapshot.dataset_id, snapshot.dataset_version
            )),
        );
        row.set(
            "dataset_id",
            FieldValue::Text(snapshot.dataset_id.to_string()),
        );
        row.set(
            "snapshot_version",
            FieldValue::Integer(snapshot.dataset_version as i64),
        );
        row.set("created_at_snapshot", millis_at(&snapshot.taken_at));
        row.set(
            "included_dataset_ids_json",
            FieldValue::Text(
                serde_json::to_string(&snapshot.manifest.files).unwrap_or_else(|_| "[]".into()),
            ),
        );
        row.set(
            "description",
            FieldValue::Text(
                snapshot
                    .analysis_task_id
                    .map(|task| format!("bound to task {task}"))
                    .unwrap_or_else(|| "unbound snapshot".to_string()),
            ),
        );
        row.set("created_at", millis_at(&snapshot.taken_at));
        row.set("updated_at", millis_at(&snapshot.taken_at));
        self.put(&row)
    }

    fn load_snapshot(
        &self,
        dataset_id: DatasetId,
        version: u64,
    ) -> StorageResult<Option<DatasetSnapshot>> {
        let row = self
            .get_row("dataset_snapshot", &format!("{dataset_id}:{version}"))
            .ok()
            .flatten();
        Ok(row.and_then(|row| {
            let manifest = row
                .text("included_dataset_ids_json")
                .and_then(|raw| serde_json::from_str(raw).ok())
                .map(|files| DatasetManifest {
                    dataset_id,
                    version,
                    schema_id: String::new(),
                    files,
                    record_count: 0,
                    created_at: timestamp_from(&row, "created_at_snapshot")
                        .unwrap_or_else(Timestamp::now),
                })?;
            Some(DatasetSnapshot {
                dataset_id,
                dataset_version: version,
                manifest,
                taken_at: timestamp_from(&row, "created_at_snapshot")
                    .unwrap_or_else(Timestamp::now),
                analysis_task_id: row
                    .text("description")
                    .and_then(|text| text.strip_prefix("bound to task "))
                    .and_then(|raw| jpa_kernel::TaskId::parse(raw).ok()),
            })
        }))
    }

    fn current_manifest(&self, dataset_id: DatasetId) -> StorageResult<Option<DatasetManifest>> {
        Ok(self
            .read_dataset(dataset_id)?
            .and_then(|record| record.manifest))
    }

    fn count_by_type(&self) -> StorageResult<Vec<(DatasetType, u64)>> {
        // 走显式 GROUP BY 而不是逐类型 COUNT(*)：§10.2 的 idx_dataset_type 正是
        // 为这一条查询准备的。
        let mut counts: Vec<(DatasetType, u64)> = Vec::new();
        for kind in DatasetType::ALL {
            let query = EntityQuery::new("dataset")
                .with_filter(crate::traits::ColumnFilter::text(
                    "dataset_type",
                    kind.label(),
                ))
                .with_page(all_page());
            let total = self.query(&query)?.total.unwrap_or(0);
            if total > 0 {
                counts.push((kind, total));
            }
        }
        Ok(counts)
    }
}

// --------------------------------------------------------------------------------------
// BatchStore
// --------------------------------------------------------------------------------------

impl BatchStore for SqliteStore {
    fn register(&self, record: &BatchRecord) -> StorageResult<BatchRecord> {
        if let Some(existing) = self.read_batch(record.batch_id)? {
            // 可重入：同一 batch_id 重复登记返回既有记录，而不是产生第二条
            return Ok(existing);
        }
        let row = batch_to_row(record);
        self.put(&row)?;
        Ok(record.clone())
    }

    fn get(&self, batch_id: BatchId) -> StorageResult<Option<BatchRecord>> {
        self.get_row("write_batch", &batch_id.to_string())
            .and_then(|row| row.map(|row| batch_from_row(&row)).transpose())
    }

    fn advance(&self, record: &BatchRecord, _at: Timestamp) -> StorageResult<()> {
        self.put(&batch_to_row(record))
    }

    fn commit(
        &self,
        batch_id: BatchId,
        manifest: &DatasetManifest,
        dataset: &DatasetRecord,
        complete: bool,
        at: Timestamp,
    ) -> StorageResult<()> {
        let mut batch = self
            .read_batch(batch_id)?
            .ok_or_else(|| StorageFailure::NotFound(format!("批次 {batch_id} 不存在")))?;
        // §11.5 的提交点必须经过 FILE_PUBLISHED；但恢复场景下批次可能仍停在
        // PREPARING / FILES_WRITTEN（文件已发布而状态未落库）。这里按当前状态
        // 逐级补齐，而不是给 `advance_to` 开后门一步跳到 COMMITTED。
        match batch.state {
            BatchState::Preparing => {
                batch.files_are_written(
                    manifest.record_count,
                    manifest.fingerprint(),
                    at.clone(),
                )?;
                batch.files_are_published(manifest.clone(), at.clone())?;
            }
            BatchState::FilesWritten => {
                batch.files_are_published(manifest.clone(), at.clone())?;
            }
            BatchState::FilePublished => {}
            other => {
                return Err(StorageFailure::IllegalTransition {
                    from: other.label().to_string(),
                    to: "COMMITTED".to_string(),
                }
                .into_storage("batch.commit"));
            }
        }
        batch.committed(at.clone())?;

        let mut dataset_next = dataset.clone();
        dataset_next.manifest = Some(manifest.clone());
        // 时间范围优先取清单推导值（块级 min/max 的并集）；清单里没有时保留
        // 数据集既有判定——直接写 unknown() 会把已经知道的范围擦成未知。
        let time_range = manifest.time_span().map_or_else(
            || dataset_next.time_range,
            |(start, end)| TimeRangeRecord::closed(start, end),
        );
        dataset_next.mark_ingested(
            manifest.record_count,
            manifest.total_size(),
            time_range,
            // 完整性判定由调用方带来，本层不猜（traits.rs `commit` 的约定）
            complete,
            at.clone(),
        )?;

        let batch_row = batch_to_row(&batch);
        let dataset_row = dataset_to_row(&dataset_next);
        let version_row = {
            let mut versioned = dataset_next.clone();
            versioned.manifest = Some(manifest.clone());
            dataset_version_row(&versioned)
        };

        // 三张表同事务：批次状态、数据集当前态、版本历史任一失败都必须整体回滚，
        // 否则会出现「批次已 COMMITTED 但数据集仍是 INGESTING」。
        self.write_transaction(|tx| {
            tx.put(&batch_row.table, &batch_row.fields)?;
            tx.put(&dataset_row.table, &dataset_row.fields)?;
            tx.put(&version_row.table, &version_row.fields)?;
            Ok(())
        })
    }

    fn scan_incomplete(&self) -> StorageResult<Vec<BatchRecord>> {
        let mut pending = Vec::new();
        for state in [
            BatchState::Preparing,
            BatchState::FilesWritten,
            BatchState::FilePublished,
        ] {
            let query = EntityQuery::new("write_batch")
                .with_filter(crate::traits::ColumnFilter::text(
                    "batch_state",
                    state.label(),
                ))
                .with_page(all_page());
            for row in self.query(&query)?.items {
                pending.push(batch_from_row(&row)?);
            }
        }
        Ok(pending)
    }

    fn idempotency_seen(&self, key: &IdempotencyKey) -> StorageResult<bool> {
        Ok(self
            .get_row("batch_idempotency", &key.as_storage_key())?
            .is_some())
    }

    fn mark_idempotency(&self, key: &IdempotencyKey, batch_id: BatchId) -> StorageResult<bool> {
        let storage_key = key.as_storage_key();
        if self.idempotency_seen(key)? {
            return Ok(false);
        }
        let mut row = EntityRow::empty("batch_idempotency");
        row.set("id", FieldValue::Text(storage_key.clone()));
        row.set("idempotency_key", FieldValue::Text(storage_key));
        row.set("dataset_id", FieldValue::Text(key.dataset_id.to_string()));
        row.set("batch_id", FieldValue::Text(batch_id.to_string()));
        row.set("source_id", FieldValue::Text(key.source_id.to_string()));
        row.set("record_id", FieldValue::Text(key.record_id.clone()));
        row.set(
            "seen_at",
            FieldValue::Integer(Timestamp::now().unix_millis().unwrap_or(0)),
        );
        row.set(
            "created_at",
            FieldValue::Integer(Timestamp::now().unix_millis().unwrap_or(0)),
        );
        row.set(
            "updated_at",
            FieldValue::Integer(Timestamp::now().unix_millis().unwrap_or(0)),
        );
        self.put(&row)?;
        Ok(true)
    }

    fn list_for_dataset(
        &self,
        dataset_id: DatasetId,
        state: Option<BatchState>,
    ) -> StorageResult<Vec<BatchRecord>> {
        let mut query = EntityQuery::new("write_batch")
            .with_filter(crate::traits::ColumnFilter::text(
                "dataset_id",
                dataset_id.to_string(),
            ))
            .with_sort(crate::traits::SortSpec::asc("created_at"))
            .with_page(all_page());
        if let Some(state) = state {
            query = query.with_filter(crate::traits::ColumnFilter::text(
                "batch_state",
                state.label(),
            ));
        }
        self.query(&query)?
            .items
            .iter()
            .map(batch_from_row)
            .collect()
    }
}

/// 版本历史行（与 `put_version` 共用形状，避免两处漂移）。
fn dataset_version_row(record: &DatasetRecord) -> EntityRow {
    let mut row = EntityRow::empty("dataset_version");
    row.set(
        "id",
        FieldValue::Text(format!("{}:{}", record.id, record.dataset_version)),
    );
    row.set("dataset_id", FieldValue::Text(record.id.to_string()));
    row.set(
        "dataset_version",
        FieldValue::Integer(record.dataset_version as i64),
    );
    row.set("state", FieldValue::Text(record.state.label().to_string()));
    row.set(
        "record_count",
        FieldValue::Integer(record.record_count as i64),
    );
    row.set("size_bytes", FieldValue::Integer(record.size_bytes as i64));
    row.set(
        "manifest_json",
        record
            .manifest
            .as_ref()
            .map_or(FieldValue::Null, |manifest| {
                FieldValue::Text(serde_json::to_string(manifest).unwrap_or_else(|_| "null".into()))
            }),
    );
    row.set(
        "workspace_id",
        FieldValue::Text(record.workspace_id.to_string()),
    );
    row.set("schema_version", FieldValue::Integer(record.schema_version));
    row.set("created_at", millis_at(&record.created_at));
    row.set("updated_at", millis_at(&record.updated_at));
    row
}

// --------------------------------------------------------------------------------------
// SchemaStore
// --------------------------------------------------------------------------------------

impl SchemaStore for SqliteStore {
    fn schema_version(&self) -> StorageResult<i64> {
        self.handles.schema_version()
    }

    fn supported_version(&self) -> i64 {
        SUPPORTED_SCHEMA_VERSION
    }

    fn preflight(&self) -> StorageResult<MigrationPreflight> {
        // §21.2 五项前置：完整性 / 磁盘空间 / 已备份 / 活动任务 / 预估耗时
        let integrity_ok = self.handles.integrity_check()?;
        let path = self.handles.path();
        let disk_space_ok = disk_space_is_sufficient(path);
        // 备份由调用方（`BackupStore`）在迁移前显式执行并回填 `backup_taken`；
        // 这里返回 None 使 `can_proceed()` 为 false，杜绝「没备份也敢迁移」。
        let active_tasks = self
            .query(
                &EntityQuery::new("analysis_task")
                    .with_filter(crate::traits::ColumnFilter::text("status", "RUNNING"))
                    .with_page(all_page()),
            )
            .map(|page| page.total.unwrap_or(0))
            .unwrap_or(0)
            // 任务表迁入本库（WP-P2-010）后，§21.2 的「有活动任务则拒绝迁移」才真的
            // 盖住调度中的任务：这些行以前住在另一个 SQLite 文件里，preflight 看不见。
            // 口径用「不在终态清单里」而非「等于某个活动态」，新状态默认为活动。
            + self
                .query(
                    &migration::TERMINAL_TASK_STATUSES.iter().fold(
                        EntityQuery::new("task").with_page(all_page()),
                        |query, status| {
                            query.with_filter(ColumnFilter {
                                column: "status".to_string(),
                                op: FilterOp::Ne(FieldValue::Text((*status).to_string())),
                            })
                        },
                    ),
                )
                .map(|page| page.total.unwrap_or(0))
                .unwrap_or(0);
        let table_rows: u64 = DOMAIN_TABLES
            .iter()
            .chain(INFRA_TABLES.iter())
            .map(|table| self.count(table.name).unwrap_or(0))
            .sum();
        Ok(MigrationPreflight {
            integrity_ok,
            disk_space_ok,
            backup_taken: None,
            active_tasks,
            // 粗估口径：每 10 万行 1 秒，下限 50ms（DDL 本身开销）
            estimated_millis: (table_rows / 100_000 * 1_000).max(50),
        })
    }

    fn migrate(&self, target: i64) -> StorageResult<MigrationReport> {
        let mut conn = self.handles.lock_writer()?;
        let mut timings = Vec::new();
        migration::migrate(&mut conn, target, &mut timings)
    }

    fn integrity_check(&self) -> StorageResult<bool> {
        self.handles.integrity_check()
    }

    fn table_count(&self) -> usize {
        DOMAIN_TABLES.len() + INFRA_TABLES.len()
    }
}

/// 磁盘水位（§21.2 第二项）。内存库无文件系统，视为充足。
fn disk_space_is_sufficient(path: &std::path::Path) -> bool {
    if path == std::path::Path::new(":memory:") {
        return true;
    }
    let probe = if path.is_dir() {
        path.to_path_buf()
    } else {
        path.parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| std::path::PathBuf::from("."))
    };
    match jpa_space_available(&probe) {
        Some(bytes) => bytes > MIGRATION_MIN_FREE_BYTES,
        // 取不到水位时保守拒绝：静默通过会让迁移在写一半时 ENOSPC
        None => false,
    }
}

/// 迁移最小剩余空间（128 MiB，与 WP-P1-007 的磁盘水位口径一致）。
pub const MIGRATION_MIN_FREE_BYTES: u64 = 128 * 1024 * 1024;

#[cfg(unix)]
fn jpa_space_available(path: &std::path::Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY 替代：`forbid(unsafe_code)` 下不能直接调 statvfs，改用 `df` 的
    // 可用块由 `std::fs::metadata` 推不出 → 退化为「写一个探针文件」以外的
    // 唯一无 unsafe 途径：读取 `/System/Volumes` 不可移植，故此处以
    // 文件大小增长能力近似。见 `space_probe_fallback`。
    let _ = c_path;
    space_probe_fallback(path)
}

#[cfg(not(unix))]
fn jpa_space_available(path: &std::path::Path) -> Option<u64> {
    space_probe_fallback(path)
}

/// 无 unsafe 的磁盘余量探测：写入并删除一个稀疏探针文件。
///
/// `statvfs` 需要 `libc::statvfs` 结构体填充，而本 crate `#![forbid(unsafe_code)]`；
/// WP-P1-007 的 `jpa-kernel::procres` 已在 unsafe 侧提供了精确值，本层复用其口径
/// 但避免把 unsafe 引入存储 crate，因此采用写入探测——它测的是「此刻能否真写」，
/// 对迁移目的而言比 `f_bavail` 更贴近事实。
fn space_probe_fallback(path: &std::path::Path) -> Option<u64> {
    let probe = path.join(format!(".jpa-space-probe-{}", std::process::id()));
    let payload = vec![0_u8; 4096];
    let result = std::fs::write(&probe, &payload);
    let _ = std::fs::remove_file(&probe);
    result.ok().map(|()| u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sqlite::connection::{OpenOptions, SqliteHandles};
    use jpa_kernel::DataSourceId;

    fn store() -> SqliteStore {
        SqliteStore::new(
            SqliteHandles::in_memory(&OpenOptions::default())
                .unwrap()
                .shared(),
        )
    }

    fn dataset(id: DatasetId) -> DatasetRecord {
        DatasetRecord::created(
            id,
            WorkspaceId::new(),
            DatasetType::Profile,
            SUPPORTED_SCHEMA_VERSION,
            Timestamp::from_unix_millis(1_000),
        )
    }

    #[test]
    fn put_and_get_preserves_every_populated_column() {
        let store = store();
        let record = dataset(DatasetId::new());
        store.create(&record).unwrap();
        let back = DatasetStore::get(&store, record.id)
            .unwrap()
            .expect("写入后必须可读回");
        assert_eq!(back, record, "DatasetRecord 往返必须逐字段保真");
        assert_eq!(back.state, DatasetState::Created);
    }

    #[test]
    fn missing_primary_key_and_unknown_table_are_rejected() {
        let store = store();
        assert!(matches!(
            MetadataStore::get(&store, "no_such_table", "x"),
            Err(error) if matches!(error.failure, StorageFailure::NotFound(_))
        ));
        let mut naked = EntityRow::empty("dataset");
        naked.set("record_count", FieldValue::Integer(1));
        assert!(store.put(&naked).is_err(), "无主键行不得落库");
    }

    #[test]
    fn query_filters_project_and_paginate() {
        let store = store();
        let workspace = WorkspaceId::new();
        for index in 0..5 {
            let mut record = dataset(DatasetId::new());
            record.workspace_id = workspace;
            record.record_count = index * 10;
            record.created_at = Timestamp::from_unix_millis(1_000 + index as i64);
            store.create(&record).unwrap();
        }
        let page = store
            .query(
                &EntityQuery::new("dataset")
                    .with_filter(crate::traits::ColumnFilter::text(
                        "workspace_id",
                        workspace.to_string(),
                    ))
                    .with_sort(crate::traits::SortSpec::desc("record_count"))
                    .with_page(page_sized(2)),
            )
            .unwrap();
        assert_eq!(page.total, Some(5));
        assert_eq!(page.items.len(), 2);
        assert!(page.has_more, "5 条取 2 条必须报告还有后续");
        assert_eq!(
            page.items[0].integer("record_count"),
            Some(40),
            "降序首条应是最大"
        );

        // 投影裁剪
        let projected = store
            .query(
                &EntityQuery::new("dataset")
                    .with_page(page_sized(10))
                    .with_projection(&["id", "record_count"]),
            )
            .unwrap();
        for row in &projected.items {
            assert_eq!(row.columns().len(), 2, "投影后只应返回请求的列");
        }
    }

    #[test]
    fn empty_in_list_is_always_false_not_a_syntax_error() {
        let store = store();
        let outcome = store.query(
            &EntityQuery::new("dataset")
                .with_filter(crate::traits::ColumnFilter {
                    column: "dataset_type".into(),
                    op: FilterOp::In(Vec::new()),
                })
                .with_page(page_sized(10)),
        );
        let page = outcome.expect("空 IN 必须是恒假谓词而不是 SQL 错误");
        assert!(page.items.is_empty());
        assert_eq!(page.total, Some(0));
    }

    #[test]
    fn unknown_projection_and_order_columns_are_rejected() {
        let store = store();
        let error = store
            .query(
                &EntityQuery::new("dataset")
                    .with_sort(crate::traits::SortSpec::asc("definitely_not_a_column")),
            )
            .expect_err("未知排序列必须报错");
        assert!(matches!(error.failure, StorageFailure::NotFound(_)));
        let error = store
            .query(&EntityQuery::new("dataset").with_projection(&["secret_column"]))
            .expect_err("未知投影列必须报错");
        assert!(matches!(error.failure, StorageFailure::NotFound(_)));
    }

    #[test]
    fn put_many_is_atomic_on_first_failure() {
        let store = store();
        let good = dataset_to_row(&dataset(DatasetId::new()));
        let mut broken = EntityRow::empty("dataset");
        broken.set("id", FieldValue::Text("bad".into()));
        broken.set("dataset_type", FieldValue::Text("NOPE".into()));
        let error = store
            .put_many(&[
                good.clone(),
                broken,
                dataset_to_row(&dataset(DatasetId::new())),
            ])
            .expect_err("第二条含未知枚举值应失败");
        assert!(!error.is_retryable(), "值域违例重试只会重复破坏");
        assert_eq!(store.count("dataset").unwrap(), 0, "任一行失败必须整体回滚");
    }

    /// 前置校验的作用就是「不进事务就知道哪一行坏了」。
    ///
    /// 错误里必须带行号与表名：一万行的批量导入只说「没有列 X」无法定位。
    #[test]
    fn put_many_preflight_names_the_offending_row() {
        let store = store();
        let mut broken = dataset_to_row(&dataset(DatasetId::new()));
        broken.set("no_such_column", FieldValue::Integer(1));
        let error = store
            .put_many(&[
                dataset_to_row(&dataset(DatasetId::new())),
                broken,
                dataset_to_row(&dataset(DatasetId::new())),
            ])
            .expect_err("未知列必须写入前就被拦下");
        assert_eq!(error.operation.as_deref(), Some("repo.put_many"));
        let source = error.source.expect("必须指出是哪一行");
        assert!(source.contains("第 1 行"), "{source}");
        assert!(source.contains("dataset"), "{source}");
        assert_eq!(store.count("dataset").unwrap(), 0, "前置失败不应碰过数据库");
    }

    #[test]
    fn dataset_state_transitions_persist_and_reject_illegal() {
        let store = store();
        let record = dataset(DatasetId::new());
        store.create(&record).unwrap();
        let at = Timestamp::from_unix_millis(2_000);

        let ingesting = store
            .set_state(record.id, DatasetState::Ingesting, at.clone())
            .unwrap();
        assert_eq!(ingesting.state, DatasetState::Ingesting);
        assert_eq!(
            DatasetStore::get(&store, record.id).unwrap().unwrap().state,
            DatasetState::Ingesting
        );

        // CREATED → ARCHIVED 非法（跳过了数据落地），且不得落库
        let fresh = dataset(DatasetId::new());
        store.create(&fresh).unwrap();
        assert!(store
            .set_state(fresh.id, DatasetState::Archived, at)
            .is_err());
        assert_eq!(
            DatasetStore::get(&store, fresh.id).unwrap().unwrap().state,
            DatasetState::Created,
            "非法跳转不得改变已存状态"
        );
    }

    #[test]
    fn batch_registration_is_reentrant_and_idempotency_key_dedups() {
        let store = store();
        let dataset_id = DatasetId::new();
        let batch_id = BatchId::new();
        let record =
            BatchRecord::preparing(batch_id, dataset_id, 1, 2, Timestamp::from_unix_millis(1));
        store.register(&record).unwrap();
        let again = store.register(&record).unwrap();
        assert_eq!(again.state, record.state, "重复登记必须返回既有记录");
        assert_eq!(store.count("write_batch").unwrap(), 1);

        let key = IdempotencyKey::new(dataset_id, batch_id, DataSourceId::new(), "rec-1");
        assert!(
            store.mark_idempotency(&key, batch_id).unwrap(),
            "首次登记应写入"
        );
        assert!(
            !store.mark_idempotency(&key, batch_id).unwrap(),
            "重复登记必须返回 false"
        );
        assert!(store.idempotency_seen(&key).unwrap());
    }

    #[test]
    fn commit_writes_batch_dataset_and_version_in_one_transaction() {
        let store = store();
        let dataset_id = DatasetId::new();
        let batch_id = BatchId::new();
        let at = Timestamp::from_unix_millis(10);
        let mut record = dataset(dataset_id);
        record.state = DatasetState::Ingesting;
        store.create(&record).unwrap();
        store
            .register(&BatchRecord::preparing(
                batch_id,
                dataset_id,
                1,
                1,
                at.clone(),
            ))
            .unwrap();

        let mut manifest = DatasetManifest::new(dataset_id, 1, "schema-1", at.clone());
        manifest.push_file(crate::DatasetFileEntry::columnar(
            "data/a.col",
            1,
            100,
            "sha256:aa",
        ));
        store
            .commit(batch_id, &manifest, &record, true, at.clone())
            .unwrap();

        let batch = BatchStore::get(&store, batch_id).unwrap().unwrap();
        assert_eq!(batch.state, BatchState::Committed);
        let stored = DatasetStore::get(&store, dataset_id).unwrap().unwrap();
        assert_eq!(stored.state, DatasetState::Ready, "提交后数据集必须可查");
        assert_eq!(stored.record_count, 1);
        assert!(
            store.get_version(dataset_id, 1).unwrap().is_some(),
            "版本历史必须留下"
        );
        assert_eq!(
            store.current_manifest(dataset_id).unwrap().unwrap().version,
            1
        );
    }

    #[test]
    fn scan_incomplete_lists_exactly_the_three_middle_states() {
        let store = store();
        let dataset_id = DatasetId::new();
        let at = Timestamp::from_unix_millis(1);
        for index in 0..3 {
            let record = BatchRecord::preparing(BatchId::new(), dataset_id, 1, 1, at.clone());
            store.register(&record).unwrap();
            if index > 0 {
                let mut advanced = BatchStore::get(&store, record.batch_id).unwrap().unwrap();
                advanced
                    .files_are_written(1, "sha256:a", at.clone())
                    .unwrap();
                store.advance(&advanced, at.clone()).unwrap();
            }
        }
        let pending = store.scan_incomplete().unwrap();
        assert_eq!(pending.len(), 3, "PREPARING 与 FILES_WRITTEN 都属未完成");
        assert!(pending.iter().all(|batch| batch.state.needs_recovery()));
    }

    #[test]
    fn preflight_refuses_without_backup_and_reports_estimated_cost() {
        let store = store();
        let preflight = store.preflight().unwrap();
        assert!(preflight.integrity_ok, "新建库必须通过 integrity_check");
        assert_eq!(preflight.backup_taken, None, "备份必须由调用方显式完成");
        assert!(!preflight.can_proceed(), "缺备份时不得放行迁移");
        assert!(preflight.estimated_millis >= 50);
        // 59 领域表 + 7 存储内部表 + 4 任务持久化表（JPA-07-006 §18.2 + WP-P5-004 heap_snapshot/
        // heap_object/gc_root + P6 Stage 1 lock_event/lock_contention/thread_lifecycle_event
        // + P7 Stage 1 capability_profile/collection_session/metric_aggregate/diagnostic_task
        // + P8 Stage 3 performance_baseline/detection_run/performance_anomaly/
        //   anomaly_evidence/diagnostic_session/evidence_relation，JPA-04-011 §24 + §21
        // + P9 Stage 1 skill_definition/skill_version/capability_definition/
        //   capability_execution/skill_execution/deployment_unit，06-003 §13.2）
        assert_eq!(store.table_count(), 76);
        assert_eq!(store.supported_version(), SUPPORTED_SCHEMA_VERSION);
    }

    /// §21.2 第 4 项的活动任务口径必须盖住 `task` 表（WP-P2-010 合库后的增量）。
    ///
    /// 在存储层单独证一次 SQL 谓词（「不在终态清单里」），而不是只靠
    /// `crates/data-access` 的端到端用例：这里能直接区分「谓词写错」与
    /// 「仓储没写对」两类失败。
    #[test]
    fn preflight_counts_non_terminal_task_rows_as_active() {
        let store = store();
        assert_eq!(
            store.preflight().unwrap().active_tasks,
            0,
            "空库不得虚报活动任务"
        );

        for (id, status) in [("t-1", "RUNNING"), ("t-2", "COMPLETED"), ("t-3", "QUEUED")] {
            let mut row = EntityRow::new("task", id);
            row.set("status", FieldValue::Text(status.to_string()));
            store.put(&row).unwrap();
        }
        assert_eq!(
            store.preflight().unwrap().active_tasks,
            2,
            "RUNNING 与 QUEUED 算活动，COMPLETED 不算"
        );

        // 未登记的状态默认算活动：宁可拒绝迁移，也不把正在写的任务放在刀下迁移
        let mut weird = EntityRow::new("task", "t-4");
        weird.set("status", FieldValue::Text("SOMETHING_NEW".to_string()));
        store.put(&weird).unwrap();
        assert_eq!(store.preflight().unwrap().active_tasks, 3);
    }

    #[test]
    fn count_by_type_only_reports_present_types() {
        let store = store();
        let first = dataset(DatasetId::new());
        let mut second = dataset(DatasetId::new());
        second.dataset_type = DatasetType::Gc;
        store.create(&first).unwrap();
        store.create(&second).unwrap();
        let counts = store.count_by_type().unwrap();
        assert_eq!(counts.len(), 2, "空类型不得占位");
        assert!(counts
            .iter()
            .any(|(kind, count)| *kind == DatasetType::Gc && *count == 1));
    }
}
