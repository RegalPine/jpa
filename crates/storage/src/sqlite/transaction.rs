//! 事务解释器（JPA-07-005 §11.1 原子性、§20.3「不暴露连接」）。
//!
//! [`crate::traits::WriteTx`] 只给四个动作，本文件负责把这四个动作翻译成参数化 SQL。
//! 两条不可让的规矩在这里实现而不是靠约定：
//!
//! 1. **表名与列名必须来自 schema 目录**。UI 与上层拿到的是 [`EntityQuery`](crate::traits::EntityQuery)
//!    这类结构，SQL 文本永远在本层拼装；把用户提供的字符串直接写进语句就等于允许
//!    任意 SQL（§20.3「不允许 UI 直接执行任意 SQL」）。
//! 2. **未知列报错而非忽略**。静默丢弃字段会让「Finding 的 severity 没存进去」这种
//!    问题在数月后的查询里才暴露，而那时已经没有现场可查。

use std::collections::BTreeMap;

use rusqlite::Connection;

use crate::error::{StorageFailure, StorageResult};
use crate::metadata::{EntityRow, FieldValue, COMMON_FIELDS};
use crate::sqlite::migration::{DOMAIN_TABLES, INFRA_TABLES};
use crate::traits::WriteTx;

/// 按表名查 schema 目录。
pub fn lookup_table(name: &str) -> Option<&'static crate::sqlite::migration::TableSpec> {
    DOMAIN_TABLES
        .iter()
        .chain(INFRA_TABLES.iter())
        .find(|table| table.name == name)
}

/// 该表允许的列集合（通用列 + 专有列）。
pub fn allowed_columns(table: &str) -> Option<Vec<&'static str>> {
    lookup_table(table).map(|spec| spec.all_column_names())
}

/// 把 [`FieldValue`] 绑到 rusqlite 参数位。
///
/// `Null` 必须是真正的 SQL NULL：写成空串会让「时间未知」变成「时间为 0」，
/// 违反 JPA-02-012 §24.10 第 6 条「不允许将未知值默认转换成零」。
fn bind(value: &FieldValue) -> rusqlite::types::Value {
    match value {
        FieldValue::Null => rusqlite::types::Value::Null,
        FieldValue::Integer(v) => rusqlite::types::Value::Integer(*v),
        FieldValue::Real(v) => rusqlite::types::Value::Real(*v),
        FieldValue::Text(v) => rusqlite::types::Value::Text(v.clone()),
        FieldValue::Blob(v) => rusqlite::types::Value::Blob(v.clone()),
    }
}

/// 生成 `INSERT OR REPLACE` 语句。列顺序取自 `BTreeMap`（已按名排序），因此
/// 同一行两次写入产生的语句完全一致。
fn build_upsert(table: &str, columns: &[&str]) -> String {
    let placeholders = (1..=columns.len())
        .map(|index| format!("?{index}"))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "INSERT OR REPLACE INTO {} ({}) VALUES ({})",
        table,
        columns.join(","),
        placeholders
    )
}

/// 需要值域校验的（表, 列）→ 合法标签集合。
///
/// SQLite 的动态类型意味着 `INTEGER` 声明的列也能塞进 `'NOPE'`，而状态列的取值
/// 直接决定状态机与查询语义。JPA-02-012 §25.3「数据模型必须有 Schema Version」
/// 的意图是**元数据自证一致性**，因此在这里把关键状态列的枚举域钉住：
/// 枚举列的合法取值域。
///
/// **与类型定义的 `label()` 同源**：手写清单必然漂移（本文件初版把 `dataset_type`
/// 写成小写，而落库标签是大写，结果所有合法写入都被自己的守护拒掉）。因此域一律
/// 从枚举推导——新增枚举值会自动进入校验，删掉也自动生效。
const DATASET_TYPE_DOMAIN: [&str; 10] = {
    let mut domain = [""; 10];
    let mut index = 0;
    while index < 10 {
        domain[index] = crate::dataset::DatasetType::ALL[index].label();
        index += 1;
    }
    domain
};

const DATASET_STATE_DOMAIN: [&str; 7] = {
    let mut domain = [""; 7];
    let mut index = 0;
    while index < 7 {
        domain[index] = crate::dataset::DatasetState::ALL[index].label();
        index += 1;
    }
    domain
};

const INTEGRITY_STATE_DOMAIN: [&str; 4] = {
    let mut domain = [""; 4];
    let mut index = 0;
    while index < 4 {
        domain[index] = crate::metadata::IntegrityState::ALL[index].label();
        index += 1;
    }
    domain
};

const BATCH_STATE_DOMAIN: [&str; 5] = {
    let mut domain = [""; 5];
    let mut index = 0;
    while index < 5 {
        domain[index] = crate::batch::BatchState::ALL[index].label();
        index += 1;
    }
    domain
};

pub const VALUE_DOMAINS: [(&str, &str, &[&str]); 6] = [
    ("dataset", "dataset_type", &DATASET_TYPE_DOMAIN),
    ("dataset", "status", &DATASET_STATE_DOMAIN),
    ("dataset", "integrity_state", &INTEGRITY_STATE_DOMAIN),
    ("write_batch", "batch_state", &BATCH_STATE_DOMAIN),
    // dataset_version.state 复用同一七态（§13.3 的版本行状态与数据集状态同语义）
    ("dataset_version", "state", &DATASET_STATE_DOMAIN),
    (
        "consistency_check",
        "integrity_state",
        &INTEGRITY_STATE_DOMAIN,
    ),
];

/// 校验值是否落在该列的枚举域内。无域定义的列直接通过。
fn check_domain(table: &str, column: &str, value: &FieldValue) -> StorageResult<()> {
    let Some((_, _, allowed)) = VALUE_DOMAINS
        .iter()
        .find(|(t, c, _)| *t == table && *c == column)
    else {
        return Ok(());
    };
    let FieldValue::Text(text) = value else {
        // NULL 允许（§0 裁定「允许 NULL」）；非文本类型说明写入方搞错了列语义
        if value.is_null() {
            return Ok(());
        }
        return Err(StorageFailure::Integrity(
            crate::error::IntegrityTarget::Schema,
            format!("表 {table} 的 {column} 必须是文本标签，收到 {value:?}"),
        )
        .into_storage("tx.domain"));
    };
    if !allowed.contains(&text.as_str()) {
        return Err(StorageFailure::Integrity(
            crate::error::IntegrityTarget::Schema,
            format!("表 {table} 的 {column} 取值 `{text}` 不在枚举域 {allowed:?} 内"),
        )
        .into_storage("tx.domain"));
    }
    Ok(())
}

/// 在已开启的事务（或连接）上执行的写原语。
#[derive(Debug)]
pub struct SqliteTx<'a> {
    conn: &'a mut Connection,
    /// 本事务内实际写入的表与行数，用于提交前的一致性小结
    pub(crate) touched: BTreeMap<String, u64>,
}

impl<'a> SqliteTx<'a> {
    /// 包装一个连接或事务。
    pub fn new(conn: &'a mut Connection) -> Self {
        Self {
            conn,
            touched: BTreeMap::new(),
        }
    }

    /// 校验表存在并返回列白名单。
    fn validate(&self, table: &str) -> StorageResult<Vec<&'static str>> {
        let allowed = allowed_columns(table).ok_or_else(|| {
            StorageFailure::NotFound(format!("表 {table} 不在 schema 目录中"))
                .into_storage("tx.validate")
        })?;
        Ok(allowed)
    }

    /// 主键点查（内部复用）。
    fn row_by_id(&mut self, table: &str, id: &str) -> StorageResult<Option<EntityRow>> {
        let columns = self.validate(table)?;
        let sql = format!("SELECT {} FROM {} WHERE id = ?1", columns.join(","), table);
        let mut statement = self
            .conn
            .prepare(&sql)
            .map_err(|e| StorageFailure::Database(e.to_string()).into_storage("tx.get"))?;
        let mut rows = statement
            .query_map([id], |row| {
                let mut fields = BTreeMap::new();
                for (index, column) in columns.iter().enumerate() {
                    let value = row_to_field(row, index)?;
                    fields.insert((*column).to_string(), value);
                }
                Ok(EntityRow {
                    table: table.to_string(),
                    fields,
                })
            })
            .map_err(|e| StorageFailure::Database(e.to_string()).into_storage("tx.get"))?;
        match rows.next() {
            Some(row) => row
                .map(Some)
                .map_err(|e| StorageFailure::Database(e.to_string()).into_storage("tx.get")),
            None => Ok(None),
        }
    }
}

/// 按列声明类型无关地读回值：先试 INTEGER，再 REAL/TEXT/BLOB，最后 NULL。
///
/// SQLite 是动态类型（`INTEGER` 声明的列可存 TEXT），因此用 `typeof()` 之外的
/// 保守读法比按 schema 断言更不容易在迁移后炸掉。
fn row_to_field(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<FieldValue> {
    match row.get::<_, rusqlite::types::Value>(index)? {
        rusqlite::types::Value::Null => Ok(FieldValue::Null),
        rusqlite::types::Value::Integer(v) => Ok(FieldValue::Integer(v)),
        rusqlite::types::Value::Real(v) => Ok(FieldValue::Real(v)),
        rusqlite::types::Value::Text(v) => Ok(FieldValue::Text(v)),
        rusqlite::types::Value::Blob(v) => Ok(FieldValue::Blob(v)),
    }
}

impl WriteTx for SqliteTx<'_> {
    fn put(&mut self, table: &str, fields: &BTreeMap<String, FieldValue>) -> StorageResult<()> {
        let allowed = check_fields(table, fields)?;
        for (name, value) in fields {
            check_domain(table, name, value)?;
        }
        let columns: Vec<&'static str> = allowed
            .iter()
            .copied()
            .filter(|name| fields.contains_key(*name))
            .collect();
        let sql = build_upsert(table, &columns);
        let mut statement = self
            .conn
            .prepare(&sql)
            .map_err(|e| StorageFailure::Database(e.to_string()).into_storage("tx.put"))?;
        // 绑定的是 owned `rusqlite::types::Value`：`ValueRef` 没有实现 `ToSql`，
        // 而 `params_from_iter` 要求 `ToSql`。多一次克隆换来的是列类型不受限。
        let values: Vec<rusqlite::types::Value> =
            columns.iter().map(|name| bind(&fields[*name])).collect();
        statement
            .execute(rusqlite::params_from_iter(values.iter()))
            .map_err(|e| StorageFailure::Database(e.to_string()).into_storage("tx.put"))?;
        *self.touched.entry(table.to_string()).or_insert(0) += 1;
        Ok(())
    }

    fn delete(&mut self, table: &str, id: &str) -> StorageResult<bool> {
        self.validate(table)?;
        let affected = self
            .conn
            .execute(&format!("DELETE FROM {table} WHERE id = ?1"), [id])
            .map_err(|e| StorageFailure::Database(e.to_string()).into_storage("tx.delete"))?;
        Ok(affected > 0)
    }

    fn get(&mut self, table: &str, id: &str) -> StorageResult<Option<EntityRow>> {
        self.row_by_id(table, id)
    }

    fn count(&mut self, table: &str) -> StorageResult<u64> {
        self.validate(table)?;
        let count: i64 = self
            .conn
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .map_err(|e| StorageFailure::Database(e.to_string()).into_storage("tx.count"))?;
        Ok(count.max(0) as u64)
    }
}

/// 校验「表存在 + 主键存在 + 列都在白名单内」，返回列白名单。
///
/// 这是写入路径的**唯一**校验口径：事务内的 `put` 与事务外的
/// [`precheck`] 必须给出完全相同的判定，否则「提前检查」就成了第二份真相。
fn check_fields(
    table: &str,
    fields: &BTreeMap<String, FieldValue>,
) -> StorageResult<Vec<&'static str>> {
    let allowed = allowed_columns(table).ok_or_else(|| {
        StorageFailure::NotFound(format!("表 {table} 不在 schema 目录中"))
            .into_storage("tx.validate")
    })?;
    if !fields.contains_key("id") {
        return Err(StorageFailure::Integrity(
            crate::error::IntegrityTarget::Schema,
            format!("{table} 缺少主键 id"),
        )
        .into_storage("tx.validate"));
    }
    if let Some(unknown) = fields.keys().find(|key| !allowed.contains(&key.as_str())) {
        return Err(StorageFailure::NotFound(format!(
            "表 {table} 没有列 {unknown}（通用列见 §6.1：{}）",
            COMMON_FIELDS.join("/")
        ))
        .into_storage("tx.validate"));
    }
    Ok(allowed)
}

/// 校验一批字段是否都能落进目标表（写事务前置检查，避免半批成功后回滚才报第一个错）。
pub fn precheck(table: &str, fields: &BTreeMap<String, FieldValue>) -> StorageResult<()> {
    check_fields(table, fields).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sqlite::connection::{OpenOptions, SqliteHandles};

    fn handles() -> SqliteHandles {
        SqliteHandles::in_memory(&OpenOptions::default()).unwrap()
    }

    fn fields(id: &str, extras: &[(&str, FieldValue)]) -> BTreeMap<String, FieldValue> {
        let mut map = BTreeMap::new();
        map.insert("id".to_string(), FieldValue::Text(id.to_string()));
        for (name, value) in extras {
            map.insert((*name).to_string(), value.clone());
        }
        map
    }

    #[test]
    fn unknown_table_and_unknown_column_are_rejected_not_ignored() {
        let handles = handles();
        let mut conn = handles.lock_writer().unwrap();
        let mut tx = SqliteTx::new(&mut conn);

        let error = tx
            .put("not_a_table", &fields("x", &[]))
            .expect_err("未知表必须报错");
        assert!(matches!(error.failure, StorageFailure::NotFound(_)));

        let error = tx
            .put(
                "finding",
                &fields("f", &[("definitely_not_a_column", FieldValue::Integer(1))]),
            )
            .expect_err("未知列不得被静默丢弃");
        assert!(matches!(error.failure, StorageFailure::NotFound(_)));
    }

    #[test]
    fn missing_primary_key_is_an_integrity_failure() {
        let handles = handles();
        let mut conn = handles.lock_writer().unwrap();
        let mut tx = SqliteTx::new(&mut conn);
        let mut no_id = BTreeMap::new();
        no_id.insert("summary".to_string(), FieldValue::Text("s".into()));
        let error = tx.put("finding", &no_id).expect_err("无主键不得写入");
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::CorruptedData);
    }

    #[test]
    fn put_then_get_round_trips_every_field_type() {
        let handles = handles();
        let mut conn = handles.lock_writer().unwrap();
        let mut tx = SqliteTx::new(&mut conn);
        let row = fields(
            "e-1",
            &[
                ("event_type", FieldValue::Text("GC_PAUSE".into())),
                ("start_time", FieldValue::Integer(1_700)),
                ("duration_ns", FieldValue::Integer(42)),
                ("quality_score", FieldValue::Real(0.5)),
                ("attributes_json", FieldValue::Text("{}".into())),
                ("metadata_json", FieldValue::Blob(vec![1, 2, 3])),
                ("status", FieldValue::Null),
            ],
        );
        tx.put("event_record", &row).unwrap();
        let back = tx
            .get("event_record", "e-1")
            .unwrap()
            .expect("刚写入应可读回");
        assert_eq!(
            back.get("event_type"),
            Some(&FieldValue::Text("GC_PAUSE".into()))
        );
        assert_eq!(back.get("start_time"), Some(&FieldValue::Integer(1_700)));
        assert_eq!(back.get("quality_score"), Some(&FieldValue::Real(0.5)));
        assert_eq!(
            back.get("metadata_json"),
            Some(&FieldValue::Blob(vec![1, 2, 3]))
        );
        // NULL 必须读回 NULL，不能是空串或 0
        assert_eq!(back.get("status"), Some(&FieldValue::Null));
    }

    #[test]
    fn replace_on_same_id_does_not_duplicate_rows() {
        let handles = handles();
        let mut conn = handles.lock_writer().unwrap();
        let mut tx = SqliteTx::new(&mut conn);
        tx.put(
            "finding",
            &fields("f-1", &[("summary", FieldValue::Text("旧".into()))]),
        )
        .unwrap();
        tx.put(
            "finding",
            &fields("f-1", &[("summary", FieldValue::Text("新".into()))]),
        )
        .unwrap();
        assert_eq!(tx.count("finding").unwrap(), 1, "同主键二次写入应替换");
        let row = tx.get("finding", "f-1").unwrap().unwrap();
        assert_eq!(row.get("summary"), Some(&FieldValue::Text("新".into())));
    }

    #[test]
    fn delete_reports_whether_a_row_was_actually_removed() {
        let handles = handles();
        let mut conn = handles.lock_writer().unwrap();
        let mut tx = SqliteTx::new(&mut conn);
        assert!(
            !tx.delete("report", "nope").unwrap(),
            "删不存在的行不能谎报成功"
        );
        tx.put(
            "report",
            &fields("r-1", &[("title", FieldValue::Text("t".into()))]),
        )
        .unwrap();
        assert!(tx.delete("report", "r-1").unwrap());
        assert_eq!(tx.count("report").unwrap(), 0);
    }

    #[test]
    fn catalog_lookup_covers_both_table_groups() {
        assert!(lookup_table("dataset").is_some(), "§6.2 独有表应可写");
        assert!(lookup_table("write_batch").is_some(), "基础设施表应可写");
        assert!(lookup_table("event_record").unwrap().columns.len() >= COMMON_FIELDS.len());
        assert!(allowed_columns("nope").is_none());
    }

    #[test]
    fn precheck_catches_the_same_errors_as_put() {
        // 前置检查与执行必须同口径，否则「预检通过、执行失败」会让批量写入白白回滚
        let ok = fields("x", &[("title", FieldValue::Text("t".into()))]);
        precheck("report", &ok).unwrap();
        assert!(precheck("report", &fields("x", &[("nope", FieldValue::Integer(1))])).is_err());
        let mut no_id = BTreeMap::new();
        no_id.insert("title".to_string(), FieldValue::Text("t".into()));
        assert!(precheck("report", &no_id).is_err());
    }

    #[test]
    fn upsert_sql_is_stable_and_parameterized() {
        let sql = build_upsert("report", &["id", "title", "version"]);
        assert_eq!(
            sql,
            "INSERT OR REPLACE INTO report (id,title,version) VALUES (?1,?2,?3)"
        );
        // 值一律走绑定，SQL 文本里不得出现用户数据
        assert!(!sql.contains("'"));
    }
}
