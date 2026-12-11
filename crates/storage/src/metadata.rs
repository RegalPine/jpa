//! 元数据模型：通用字段、字段值与实体行（JPA-07-005 §6.1、JPA-02-012 §25.3）。
//!
//! ## 为什么是「值 + 列名」而不是每表一个结构体
//!
//! 43 张表各写一个 Rust 结构体会产生约 1500 行纯样板，且**每次 schema 演进都要
//! 双侧同步**——这正是规范警告的「文档说改了、代码没改」的裂缝来源。本层改为：
//!
//! - schema 定义是**数据**（[`crate::sqlite::migration::TABLES`]），DDL 由它生成；
//! - 行的形状由 schema 在写入时校验（列名不存在即报错，类型不符即报错）；
//! - 真正被上层消费的少数对象（Dataset / Batch / Manifest / RawArtifact）
//!   另有强类型记录，避免业务层拿到裸 map 自己猜字段。
//!
//! 于是「加一列」只改一处，且旧代码立刻因校验表变化而失败，不会静默丢字段。
//!
//! ## §6.1 的取舍
//!
//! 规范建议七个通用字段，但同时要求「核心查询字段应使用明确列定义，不应全部塞入
//! JSON」。因此：七字段**齐全声明**，但 `metadata_json` 只承载非核心扩展属性——
//! 本层提供 [`EntityRow::set_extension`] 与 [`EntityRow::set_core`] 两个入口，
//! 把这条纪律写进 API 而不是注释里。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// §6.1 建议的七个通用字段。
///
/// 基数由 `tests/schema_surface.rs` 断言：每张业务表都必须声明其中适用的字段。
pub const COMMON_FIELDS: [&str; 7] = [
    "id",
    "workspace_id",
    "created_at",
    "updated_at",
    "status",
    "version",
    "metadata_json",
];

/// 字段值域。与 SQLite 的四类存储 class 一一对应，另加 NULL。
///
/// 刻意不提供「字符串转整数」的隐式 coercion：§25.3 要求「时间字段使用明确的整数
/// 单位」，隐式转换会让毫秒时间戳被写成字符串而索引失效。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FieldValue {
    /// SQL NULL（未知，区别于空串）
    Null,
    /// 整数（时间戳、计数、布尔均落在此）
    Integer(i64),
    /// 浮点（置信度、进度）
    Real(f64),
    /// 文本（ID、名称、枚举标签）
    Text(String),
    /// 二进制（指纹、校验和原文）
    Blob(Vec<u8>),
}

impl FieldValue {
    /// 布尔按 SQLite 惯例存 0/1。
    pub fn boolean(value: bool) -> Self {
        FieldValue::Integer(i64::from(value))
    }

    /// 时间戳（Unix 毫秒，§25.3「明确的整数单位」）。
    pub fn timestamp(millis: i64) -> Self {
        FieldValue::Integer(millis)
    }

    /// 是否为 NULL。
    pub const fn is_null(&self) -> bool {
        matches!(self, FieldValue::Null)
    }

    /// 类型名，用于校验失败信息。
    pub const fn type_name(&self) -> &'static str {
        match self {
            FieldValue::Null => "NULL",
            FieldValue::Integer(_) => "INTEGER",
            FieldValue::Real(_) => "REAL",
            FieldValue::Text(_) => "TEXT",
            FieldValue::Blob(_) => "BLOB",
        }
    }

    /// 取整数。
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            FieldValue::Integer(v) => Some(*v),
            FieldValue::Real(v) if v.fract() == 0.0 => Some(*v as i64),
            _ => None,
        }
    }

    /// 取浮点。
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            FieldValue::Real(v) => Some(*v),
            FieldValue::Integer(v) => Some(*v as f64),
            _ => None,
        }
    }

    /// 取文本。
    pub fn as_str(&self) -> Option<&str> {
        match self {
            FieldValue::Text(v) => Some(v.as_str()),
            _ => None,
        }
    }

    /// 取二进制。
    pub fn as_blob(&self) -> Option<&[u8]> {
        match self {
            FieldValue::Blob(v) => Some(v.as_slice()),
            _ => None,
        }
    }

    /// 按 0/1 取布尔。
    pub fn as_bool(&self) -> Option<bool> {
        self.as_i64().map(|v| v != 0)
    }

    /// 从数据库读回的值构造。
    pub fn from_sql(value: rusqlite::types::Value) -> Self {
        match value {
            rusqlite::types::Value::Null => FieldValue::Null,
            rusqlite::types::Value::Integer(v) => FieldValue::Integer(v),
            rusqlite::types::Value::Real(v) => FieldValue::Real(v),
            rusqlite::types::Value::Text(v) => FieldValue::Text(v),
            rusqlite::types::Value::Blob(v) => FieldValue::Blob(v),
        }
    }
}

impl From<i64> for FieldValue {
    fn from(value: i64) -> Self {
        FieldValue::Integer(value)
    }
}

impl From<bool> for FieldValue {
    fn from(value: bool) -> Self {
        FieldValue::boolean(value)
    }
}

impl From<String> for FieldValue {
    fn from(value: String) -> Self {
        FieldValue::Text(value)
    }
}

impl From<&str> for FieldValue {
    fn from(value: &str) -> Self {
        FieldValue::Text(value.to_string())
    }
}

impl From<Vec<u8>> for FieldValue {
    fn from(value: Vec<u8>) -> Self {
        FieldValue::Blob(value)
    }
}

/// 一行实体：表名 + 列名有序的字段映射。
///
/// 用 [`BTreeMap`] 而非 `HashMap`：写入 SQL 的列顺序必须稳定，否则同一行两次
/// 写入产生的 `rowid` 顺序不同，`tests/crash_recovery.rs` 的行级对账会出现假撕裂。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntityRow {
    /// 目标表名
    pub table: String,
    /// 列名 → 值（按列名排序）
    pub fields: BTreeMap<String, FieldValue>,
}

impl EntityRow {
    /// 以表名与主键开始一行。
    pub fn new(table: impl Into<String>, id: impl Into<String>) -> Self {
        let mut fields = BTreeMap::new();
        fields.insert("id".to_string(), FieldValue::Text(id.into()));
        Self {
            table: table.into(),
            fields,
        }
    }

    /// 以表名开始一行（主键稍后填）。
    pub fn empty(table: impl Into<String>) -> Self {
        Self {
            table: table.into(),
            fields: BTreeMap::new(),
        }
    }

    /// 写入核心列。列名必须存在于 schema，否则 [`crate::error::StorageFailure::Database`]。
    pub fn set(&mut self, column: &str, value: FieldValue) -> &mut Self {
        self.fields.insert(column.to_string(), value);
        self
    }

    /// 写入非核心扩展属性：序列化进 `metadata_json`，不占列。
    ///
    /// 提供这个入口是为了让「先塞 JSON 图省事」在 code review 时一眼可辨。
    pub fn set_extension(&mut self, key: &str, value: serde_json::Value) -> &mut Self {
        let mut object = match self.fields.get("metadata_json") {
            Some(FieldValue::Text(raw)) => {
                serde_json::from_str(raw).unwrap_or_else(|_| serde_json::json!({}))
            }
            _ => serde_json::json!({}),
        };
        if !object.is_object() {
            object = serde_json::json!({});
        }
        object[key] = value;
        self.fields.insert(
            "metadata_json".to_string(),
            FieldValue::Text(object.to_string()),
        );
        self
    }

    /// 读列。
    pub fn get(&self, column: &str) -> Option<&FieldValue> {
        self.fields.get(column)
    }

    /// 读文本列。
    pub fn text(&self, column: &str) -> Option<&str> {
        self.get(column).and_then(FieldValue::as_str)
    }

    /// 读整数列。
    pub fn integer(&self, column: &str) -> Option<i64> {
        self.get(column).and_then(FieldValue::as_i64)
    }

    /// 读浮点列。
    pub fn real(&self, column: &str) -> Option<f64> {
        self.get(column).and_then(FieldValue::as_f64)
    }

    /// 读扩展属性。
    pub fn extension(&self, key: &str) -> Option<serde_json::Value> {
        let raw = self.text("metadata_json")?;
        let object: serde_json::Value = serde_json::from_str(raw).ok()?;
        object.get(key).cloned()
    }

    /// 主键（§25.3「所有主实体具有内部稳定 ID」）。
    pub fn id(&self) -> Option<&str> {
        self.text("id")
    }

    /// 已填充的列名清单（校验与错误信息用）。
    pub fn columns(&self) -> Vec<&str> {
        self.fields.keys().map(String::as_str).collect()
    }
}

impl Default for EntityRow {
    fn default() -> Self {
        Self::empty("")
    }
}

/// §13.1 要求的 Dataset 时间范围。
///
/// 两端都可选：只知起点的进行中数据集必须能表达「终点未知」，
/// 用哨兵整数（如 `i64::MAX`）会让范围查询把未完结数据集全部命中。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TimeRangeRecord {
    /// 起点（Unix 毫秒）
    pub start_millis: Option<i64>,
    /// 终点（Unix 毫秒）
    pub end_millis: Option<i64>,
}

impl TimeRangeRecord {
    /// 两端已知。
    pub fn closed(start_millis: i64, end_millis: i64) -> Self {
        Self {
            start_millis: Some(start_millis),
            end_millis: Some(end_millis),
        }
    }

    /// 仅有起点。
    pub fn open_ended(start_millis: i64) -> Self {
        Self {
            start_millis: Some(start_millis),
            end_millis: None,
        }
    }

    /// 完全未知（尚未导入任何记录）。
    pub const fn unknown() -> Self {
        Self {
            start_millis: None,
            end_millis: None,
        }
    }

    /// 区间是否自洽。未知端点不参与判定（三态里的一致侧）。
    pub fn is_coherent(&self) -> bool {
        match (self.start_millis, self.end_millis) {
            (Some(start), Some(end)) => start <= end,
            _ => true,
        }
    }

    /// 是否与另一区间重叠。任一端未知时返回 `None`（不可判定，JPA-02-011 §5.4）。
    pub fn overlaps(&self, other: &Self) -> Option<bool> {
        let (Some(a0), Some(a1), Some(b0), Some(b1)) = (
            self.start_millis,
            self.end_millis,
            other.start_millis,
            other.end_millis,
        ) else {
            return None;
        };
        Some(a0 <= b1 && b0 <= a1)
    }

    /// 并入一条记录的时间点（导入过程单调收紧区间）。
    pub fn extend(&mut self, millis: i64) {
        self.start_millis = Some(self.start_millis.map_or(millis, |v| v.min(millis)));
        self.end_millis = Some(self.end_millis.map_or(millis, |v| v.max(millis)));
    }
}

/// 完整性状态（JPA-07-005 §17.2 四类）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum IntegrityState {
    /// 全部校验通过
    Valid,
    /// 部分通过（有已知缺失但不影响已存数据可信度）
    Partial,
    /// 校验失败
    Invalid,
    /// 尚未校验
    #[default]
    Unknown,
}

impl IntegrityState {
    /// 全部取值（§17.2 四类）。
    pub const ALL: [IntegrityState; 4] = [
        IntegrityState::Valid,
        IntegrityState::Partial,
        IntegrityState::Invalid,
        IntegrityState::Unknown,
    ];

    /// 是否允许当作完整数据参与分析（§17.3「禁止将损坏数据当成完整数据分析」）。
    pub const fn is_analyzable(self) -> bool {
        matches!(self, IntegrityState::Valid)
    }

    /// 数据库存储标签。
    pub const fn label(self) -> &'static str {
        match self {
            IntegrityState::Valid => "VALID",
            IntegrityState::Partial => "PARTIAL",
            IntegrityState::Invalid => "INVALID",
            IntegrityState::Unknown => "UNKNOWN",
        }
    }

    /// 从数据库标签还原。
    ///
    /// 读回时无法区分「列是 NULL」与「列写了未知标签」，因此两者都落回
    /// [`IntegrityState::Unknown`] 而不是 `Valid`：把未校验的数据当成已校验
    /// 通过，等于让 §17.3 的禁令失效。
    pub fn parse(label: &str) -> Self {
        match label {
            "VALID" => IntegrityState::Valid,
            "PARTIAL" => IntegrityState::Partial,
            "INVALID" => IntegrityState::Invalid,
            _ => IntegrityState::Unknown,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_fields_cover_seven_items() {
        assert_eq!(COMMON_FIELDS.len(), 7);
        assert_eq!(COMMON_FIELDS[0], "id");
        assert_eq!(COMMON_FIELDS[6], "metadata_json");
    }

    #[test]
    fn field_values_do_not_coerce_strings() {
        assert_eq!(FieldValue::Text("123".into()).as_i64(), None);
        assert_eq!(FieldValue::Integer(123).as_str(), None);
        assert_eq!(FieldValue::Real(4.0).as_i64(), Some(4));
        assert_eq!(
            FieldValue::Real(4.5).as_i64(),
            None,
            "带小数的时间戳必须显式失败"
        );
        assert_eq!(FieldValue::boolean(true).as_bool(), Some(true));
        assert!(FieldValue::Null.is_null());
    }

    #[test]
    fn extension_values_land_only_in_metadata_json() {
        let mut row = EntityRow::new("application", "a-1");
        row.set("name", FieldValue::Text("order-service".into()));
        row.set_extension("collector_host_group", serde_json::json!("shard-3"));
        assert_eq!(row.text("name"), Some("order-service"));
        assert_eq!(
            row.extension("collector_host_group"),
            Some(serde_json::json!("shard-3"))
        );
        // 扩展属性第二次写入不得覆盖第一次（合并而非替换）
        row.set_extension("operator_note", serde_json::json!(7));
        assert_eq!(
            row.extension("collector_host_group"),
            Some(serde_json::json!("shard-3"))
        );
        assert_eq!(row.extension("operator_note"), Some(serde_json::json!(7)));
        assert!(row.columns().contains(&"metadata_json"));
    }

    #[test]
    fn row_columns_are_ordered_by_name() {
        let mut row = EntityRow::empty("finding");
        row.set("severity", FieldValue::Text("HIGH".into()))
            .set("created_at", FieldValue::timestamp(1))
            .set("analysis_task_id", FieldValue::Text("t".into()));
        let columns = row.columns();
        let mut sorted = columns.clone();
        sorted.sort_unstable();
        assert_eq!(columns, sorted, "列顺序必须稳定，否则行级对账出现假差异");
    }

    #[test]
    fn time_range_keeps_unknown_endpoints_unknown() {
        let open = TimeRangeRecord::open_ended(100);
        assert!(open.is_coherent());
        assert_eq!(open.overlaps(&TimeRangeRecord::closed(0, 50)), None);
        assert_eq!(
            TimeRangeRecord::closed(0, 10).overlaps(&TimeRangeRecord::closed(5, 20)),
            Some(true)
        );
        assert_eq!(
            TimeRangeRecord::closed(0, 4).overlaps(&TimeRangeRecord::closed(5, 20)),
            Some(false)
        );
        let mut range = TimeRangeRecord::unknown();
        range.extend(50);
        range.extend(10);
        range.extend(80);
        assert_eq!(range, TimeRangeRecord::closed(10, 80));
        assert!(!TimeRangeRecord::closed(9, 1).is_coherent());
    }

    #[test]
    fn integrity_state_is_four_valued_and_conservative() {
        assert_eq!(IntegrityState::ALL.len(), 4);
        assert!(!IntegrityState::Partial.is_analyzable());
        assert!(!IntegrityState::Unknown.is_analyzable());
        assert!(IntegrityState::Valid.is_analyzable());
        assert_eq!(IntegrityState::default(), IntegrityState::Unknown);
    }
}
