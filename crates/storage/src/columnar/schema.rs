//! 列式 Schema（JPA-07-005 §7.4 Schema 管理、§7.5 演进、§8.3 块规模）。
//!
//! ## 为什么列必须带名字
//!
//! §7.4 末句「Schema 演进不得依赖隐式字段顺序」在本格式里是**结构性**满足的：
//! 文件头写的是 `(列名, 类型)` 序列，块目录与统计也按列名索引，读取端按名字取列。
//! PoC 用的是固定列号（`COL_TS = 1`），加一列就会让历史文件整体错位，正式实现
//! 不能继承这个假设。
//!
//! ## 类型的权威来源
//!
//! [`ColumnSchema::from_catalog`] 直接读 SQLite 的建表目录（§6.1 通用字段 +
//! 各表专有列），因此「列式文件的 schema」与「元数据表的 schema」同源——
//! 不会因为两边各写一份而漂移。[`ColumnSchema::infer`] 用于导入器临时构造的
//! 观测行（表名不在目录内时），它只在观察到的类型一致时成功，冲突即报错。
//!
//! ## 块规模
//!
//! §8.3 明确「不允许所有数据集统一采用未经验证的固定 Row Group 大小」。
//! [`DEFAULT_BLOCK_ROWS`] 取 ADR-004 实测口径（65 536 行/块，POC-07 B 臂），
//! 调用方可以按数据集覆写，但必须显式给值而不是静默兜底。

use std::collections::BTreeSet;

use crate::error::{IntegrityTarget, StorageFailure, StorageResult};
use crate::hash::sha256_tagged;
use crate::metadata::{EntityRow, FieldValue};
use crate::sqlite::migration::{Column, COMMON_COLUMNS};
use crate::sqlite::transaction::lookup_table;

/// ADR-004 第 5 节 B 臂实测块规模（POC-07：65 536 行/块）。
pub const DEFAULT_BLOCK_ROWS: u32 = 65_536;

/// 块行数下限：低于此值目录开销占比失控（§8.2「分区粒度应避免过细」）。
pub const MIN_BLOCK_ROWS: u32 = 64;

/// 文本列 min/max 的保留长度，超出即截断并标记「不精确」。
///
/// 截断只影响跳块判定的**保守性**（可能命中的块不跳过），不影响结果正确性，
/// 因此可以安全地给上限；反过来若不截断，一条 1 MB 的错误文本就能把统计区
/// 撑爆（§8.4 压缩条目本身就该有界）。
pub const STATS_TEXT_LIMIT: usize = 128;

/// 列的存储类型。与 DDL 类型一一对应，`Null` 不是类型而是「本行缺值」。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ColumnKind {
    /// 整数（含布尔与 Unix 毫秒时间戳，§25.3 单位口径）
    Integer,
    /// 浮点
    Real,
    /// 文本
    Text,
    /// 二进制
    Blob,
}

impl ColumnKind {
    /// 文件内类型标签（稳定，不得随定义顺序变化）。
    pub const fn tag(self) -> u8 {
        match self {
            ColumnKind::Integer => 1,
            ColumnKind::Real => 2,
            ColumnKind::Text => 3,
            ColumnKind::Blob => 4,
        }
    }

    /// 由标签还原；未知标签返回 `None` 让读取端报格式错误。
    pub const fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            1 => Some(ColumnKind::Integer),
            2 => Some(ColumnKind::Real),
            3 => Some(ColumnKind::Text),
            4 => Some(ColumnKind::Blob),
            _ => None,
        }
    }

    /// DDL 类型名 → 存储类型。
    pub fn from_ddl(ty: &str) -> Option<Self> {
        match ty.trim().to_ascii_uppercase().as_str() {
            "INTEGER" | "INT" | "BIGINT" => Some(ColumnKind::Integer),
            "REAL" | "DOUBLE" | "FLOAT" => Some(ColumnKind::Real),
            "TEXT" | "VARCHAR" | "CHAR" => Some(ColumnKind::Text),
            "BLOB" => Some(ColumnKind::Blob),
            _ => None,
        }
    }

    /// 该值属于哪种类型（`Null` 无类型）。
    pub fn of_value(value: &FieldValue) -> Option<Self> {
        match value {
            FieldValue::Null => None,
            FieldValue::Integer(_) => Some(ColumnKind::Integer),
            FieldValue::Real(_) => Some(ColumnKind::Real),
            FieldValue::Text(_) => Some(ColumnKind::Text),
            FieldValue::Blob(_) => Some(ColumnKind::Blob),
        }
    }

    /// 该列是否接受这个值。
    pub fn accepts(self, value: &FieldValue) -> bool {
        matches!(value, FieldValue::Null) || ColumnKind::of_value(value) == Some(self)
    }

    /// 类型名（错误信息用）。
    pub const fn label(self) -> &'static str {
        match self {
            ColumnKind::Integer => "INTEGER",
            ColumnKind::Real => "REAL",
            ColumnKind::Text => "TEXT",
            ColumnKind::Blob => "BLOB",
        }
    }
}

/// 一列的声明。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnSpec {
    /// 列名
    pub name: String,
    /// 存储类型
    pub kind: ColumnKind,
    /// 是否允许缺值（§7.4 第五项）
    pub nullable: bool,
}

impl ColumnSpec {
    /// 构造列声明。
    pub fn new(name: impl Into<String>, kind: ColumnKind, nullable: bool) -> Self {
        Self {
            name: name.into(),
            kind,
            nullable,
        }
    }

    /// 由 DDL 列构造：`id` 是主键不可空，其余按 §0 裁定允许 NULL。
    pub fn from_ddl(column: &Column) -> Option<Self> {
        let kind = ColumnKind::from_ddl(column.ty)?;
        Some(Self {
            name: column.name.to_string(),
            kind,
            nullable: column.name != "id",
        })
    }
}

/// 一个可写入列式文件的 schema。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnSchema {
    /// Schema 标识（§7.4 第一项）
    pub schema_id: String,
    /// 归属表名（读回时还原 [`EntityRow::table`]）
    pub table: String,
    /// 列声明，按列名排序（顺序稳定，但不参与寻义）
    pub columns: Vec<ColumnSpec>,
}

impl ColumnSchema {
    /// 构造并规范化列顺序（按名排序，去重）。
    pub fn new(
        schema_id: impl Into<String>,
        table: impl Into<String>,
        mut columns: Vec<ColumnSpec>,
    ) -> Self {
        columns.sort_by(|a, b| a.name.cmp(&b.name));
        columns.dedup_by(|a, b| a.name == b.name);
        Self {
            schema_id: schema_id.into(),
            table: table.into(),
            columns,
        }
    }

    /// 列数。
    pub fn len(&self) -> usize {
        self.columns.len()
    }

    /// 是否没有任何列。
    pub fn is_empty(&self) -> bool {
        self.columns.is_empty()
    }

    /// 按名取列。
    pub fn column(&self, name: &str) -> Option<&ColumnSpec> {
        self.columns.iter().find(|c| c.name == name)
    }

    /// 按名取列序号。
    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.name == name)
    }

    /// 以 SQLite 建表目录为权威构造（§6.1 通用字段 + 专有字段）。
    ///
    /// 表名不在目录内时返回 `None`——调用方要么改用 [`ColumnSchema::infer`]，
    /// 要么说明为什么往一个不存在的表写数据；静默造一份新 schema 会让
    /// §17.1 的「Schema 校验」失去意义。
    pub fn from_catalog(table: &str) -> Option<Self> {
        let spec = lookup_table(table)?;
        let mut columns: Vec<ColumnSpec> =
            Vec::with_capacity(COMMON_COLUMNS.len() + spec.columns.len());
        for column in COMMON_COLUMNS.iter().chain(spec.columns.iter()) {
            columns.push(ColumnSpec::from_ddl(column)?);
        }
        Some(Self::new(format!("catalog:{table}"), table, columns))
    }

    /// 从观察值推断 schema（导入器临时路径）。
    ///
    /// 类型冲突直接报错而不是「取更宽的类型」：把 `Integer` 静默升成 `Real`
    /// 会让 ID 类列丢精度，而 §17.1 的 Schema 校验要的是**能发现**而不是能忍。
    pub fn infer(table: &str, rows: &[EntityRow]) -> StorageResult<Self> {
        let mut observed: Vec<(String, ColumnKind, bool)> = Vec::new();
        for row in rows {
            for (name, value) in &row.fields {
                let Some(kind) = ColumnKind::of_value(value) else {
                    // NULL 只说明该列可空，不提供类型信息
                    if let Some(entry) = observed.iter_mut().find(|(n, _, _)| n == name) {
                        entry.2 = true;
                    }
                    continue;
                };
                match observed.iter_mut().find(|(n, _, _)| n == name) {
                    Some(entry) => {
                        if entry.1 != kind {
                            return Err(StorageFailure::Integrity(
                                IntegrityTarget::Schema,
                                format!(
                                    "列 {name} 同时出现 {} 与 {} 类型的值",
                                    entry.1.label(),
                                    kind.label()
                                ),
                            )
                            .into_storage("columnar.schema.infer"));
                        }
                    }
                    None => observed.push((name.clone(), kind, false)),
                }
            }
        }
        if observed.is_empty() {
            return Err(StorageFailure::Integrity(
                IntegrityTarget::Schema,
                format!("表 {table} 的输入行没有任何非空列，无法推断 schema"),
            )
            .into_storage("columnar.schema.infer"));
        }
        let columns = observed
            .into_iter()
            .map(|(name, kind, nullable)| ColumnSpec {
                name,
                kind,
                nullable,
            })
            .collect::<Vec<_>>();
        let mut schema = Self::new(format!("inferred:{table}"), table, columns);
        mark_missing_as_nullable(rows, &mut schema);
        Ok(schema)
    }

    /// 校验一批行是否符合本 schema。
    ///
    /// 三类违例全部拒绝：未声明的列名（拼写错误）、类型不符、非空列缺值。
    /// 未声明列不能「忽略后继续写」——那会让调用方以为数据已落盘而实际丢失。
    pub fn validate_rows(&self, rows: &[EntityRow]) -> StorageResult<()> {
        if self.is_empty() {
            return Err(StorageFailure::Integrity(
                IntegrityTarget::Schema,
                "schema 没有任何列".to_string(),
            )
            .into_storage("columnar.schema.validate"));
        }
        for (position, row) in rows.iter().enumerate() {
            for (name, value) in &row.fields {
                let Some(spec) = self.column(name) else {
                    return Err(StorageFailure::Integrity(
                        IntegrityTarget::Schema,
                        format!("第 {position} 行的列 {name} 不在 schema {}", self.schema_id),
                    )
                    .into_storage("columnar.schema.validate"));
                };
                if !spec.kind.accepts(value) {
                    return Err(StorageFailure::Integrity(
                        IntegrityTarget::Schema,
                        format!(
                            "第 {position} 行的列 {name} 期望 {}，实际 {}",
                            spec.kind.label(),
                            ColumnKind::of_value(value)
                                .map(ColumnKind::label)
                                .unwrap_or("NULL")
                        ),
                    )
                    .into_storage("columnar.schema.validate"));
                }
                if !spec.nullable && value.is_null() {
                    return Err(StorageFailure::Integrity(
                        IntegrityTarget::Schema,
                        format!("第 {position} 行的非空列 {name} 缺值"),
                    )
                    .into_storage("columnar.schema.validate"));
                }
            }
            // 非空列**整体缺席**也必须拒：上面的循环只看已有的键，
            // 而 `build_block` 会把缺席写成 NULL——不拒就等于静默违反 NOT NULL，
            // 到读取端才炸（或者直接查不出主键）。
            for spec in self.columns.iter().filter(|spec| !spec.nullable) {
                let present = row
                    .fields
                    .get(&spec.name)
                    .is_some_and(|value| !value.is_null());
                if !present {
                    return Err(StorageFailure::Integrity(
                        IntegrityTarget::Schema,
                        format!(
                            "第 {position} 行缺少非空列 {}（schema {}）",
                            spec.name, self.schema_id
                        ),
                    )
                    .into_storage("columnar.schema.validate"));
                }
            }
        }
        Ok(())
    }

    /// schema 指纹：列名与类型的稳定摘要（§7.4 兼容性判定的输入）。
    ///
    /// 刻意不含列顺序以外的信息，因此「同名列 + 同类型」在两个表里得到同一个
    /// 指纹——这正是跨数据集复用解码器的依据。
    pub fn fingerprint(&self) -> String {
        let mut joined = self.schema_id.clone();
        joined.push('\n');
        for column in &self.columns {
            joined.push_str(&column.name);
            joined.push(':');
            joined.push_str(column.kind.label());
            if !column.nullable {
                joined.push('!');
            }
            joined.push('\n');
        }
        sha256_tagged(joined.as_bytes())
    }

    /// 与另一份 schema 比较（§7.5 演进）。
    pub fn compatibility(&self, other: &ColumnSchema) -> Compatibility {
        if self.columns == other.columns && self.schema_id == other.schema_id {
            return Compatibility::Same;
        }
        let mine: BTreeSet<&str> = self.columns.iter().map(|c| c.name.as_str()).collect();
        let theirs: BTreeSet<&str> = other.columns.iter().map(|c| c.name.as_str()).collect();
        let removed: Vec<String> = mine.difference(&theirs).map(|s| (*s).to_string()).collect();
        if !removed.is_empty() {
            // 删列是不兼容演进：§7.5 末段要求此时必须升级 Schema Version
            return Compatibility::Conflicting {
                reason: format!("新 schema 删除了列：{}", removed.join(", ")),
            };
        }
        for column in &other.columns {
            if let Some(existing) = self.column(&column.name) {
                if existing.kind != column.kind {
                    return Compatibility::Conflicting {
                        reason: format!(
                            "列 {} 的类型从 {} 变成 {}",
                            column.name,
                            existing.kind.label(),
                            column.kind.label()
                        ),
                    };
                }
                if !existing.nullable && column.nullable {
                    return Compatibility::Conflicting {
                        reason: format!("列 {} 从非空变为可空，属于语义变更", column.name),
                    };
                }
            }
        }
        let added: Vec<String> = theirs.difference(&mine).map(|s| (*s).to_string()).collect();
        Compatibility::Additive { added }
    }
}

/// 两份 schema 的演进关系（§7.5 五种演进里的三类可判定项）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Compatibility {
    /// 完全一致
    Same,
    /// 只新增列（新增可选字段是安全演进）
    Additive {
        /// 新增的列名
        added: Vec<String>,
    },
    /// 需要升级 Schema Version 的不兼容变化
    Conflicting {
        /// 不兼容的原因
        reason: String,
    },
}

/// 把「某些行整体缺列」回写为可空。
fn mark_missing_as_nullable(rows: &[EntityRow], schema: &mut ColumnSchema) {
    for column in &mut schema.columns {
        let has_null = rows
            .iter()
            .any(|row| matches!(row.fields.get(&column.name), Some(FieldValue::Null)));
        // 列在某些行整体缺失也算「可空」：列式文件不要求每行都有每个键
        let missing = rows
            .iter()
            .any(|row| !row.fields.contains_key(&column.name));
        column.nullable |= has_null || missing;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_kernel::DatasetId;

    fn row(table: &str, id: &str, values: &[(&str, FieldValue)]) -> EntityRow {
        let mut row = EntityRow::new(table, id);
        for (name, value) in values {
            row.set(name, value.clone());
        }
        row
    }

    #[test]
    fn kind_tags_are_stable_and_ddl_maps_all_types() {
        for kind in [
            ColumnKind::Integer,
            ColumnKind::Real,
            ColumnKind::Text,
            ColumnKind::Blob,
        ] {
            assert_eq!(ColumnKind::from_tag(kind.tag()), Some(kind));
        }
        assert_eq!(ColumnKind::from_tag(0), None, "0 是保留位，不得当成类型");
        assert_eq!(ColumnKind::from_ddl("INTEGER"), Some(ColumnKind::Integer));
        assert_eq!(ColumnKind::from_ddl("text"), Some(ColumnKind::Text));
        assert_eq!(ColumnKind::from_ddl("BLOB"), Some(ColumnKind::Blob));
        assert_eq!(
            ColumnKind::from_ddl("DATE"),
            None,
            "未支持的 DDL 类型必须拒绝而不是猜"
        );
    }

    #[test]
    fn catalog_schema_follows_the_ddl_authority() {
        let schema = ColumnSchema::from_catalog("dataset").expect("dataset 在目录内");
        assert_eq!(schema.table, "dataset");
        // 通用列 + 专有列全部可寻
        assert_eq!(schema.column("id").map(|c| c.nullable), Some(false));
        assert_eq!(
            schema.column("schema_version").map(|c| c.kind),
            Some(ColumnKind::Integer)
        );
        assert!(schema.column("dataset_type").is_some());
        assert!(ColumnSchema::from_catalog("no_such_table").is_none());
        // 列名排序稳定，因此指纹可复现
        let again = ColumnSchema::from_catalog("dataset").unwrap();
        assert_eq!(schema.fingerprint(), again.fingerprint());
    }

    #[test]
    fn columns_are_sorted_and_deduplicated_by_name() {
        let schema = ColumnSchema::new(
            "s",
            "t",
            vec![
                ColumnSpec::new("zeta", ColumnKind::Text, true),
                ColumnSpec::new("alpha", ColumnKind::Integer, true),
                ColumnSpec::new("zeta", ColumnKind::Blob, true),
            ],
        );
        assert_eq!(
            schema
                .columns
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            vec!["alpha", "zeta"],
            "列名有序且去重，读取端不依赖写入顺序"
        );
    }

    #[test]
    fn infer_rejects_type_conflicts_and_empty_input() {
        let good = vec![
            row(
                "event",
                "e1",
                &[
                    ("ts", FieldValue::Integer(1)),
                    ("name", FieldValue::Text("a".into())),
                ],
            ),
            row("event", "e2", &[("ts", FieldValue::Integer(2))]),
        ];
        let schema = ColumnSchema::infer("event", &good).unwrap();
        assert_eq!(schema.column("ts").unwrap().kind, ColumnKind::Integer);
        assert!(
            schema.column("name").unwrap().nullable,
            "缺失该列的行让列变可空"
        );

        let conflicting = vec![
            row("event", "e1", &[("ts", FieldValue::Integer(1))]),
            row("event", "e2", &[("ts", FieldValue::Text("x".into()))]),
        ];
        let error = ColumnSchema::infer("event", &conflicting)
            .expect_err("同列出现两种类型必须报错，不得静默加宽");
        assert!(matches!(
            error.failure,
            StorageFailure::Integrity(IntegrityTarget::Schema, _)
        ));

        // 必须是**没有任何非空值**的一行：`EntityRow::new` 会自带 id，用它做夹具
        // 就等于测了另一件事（推断成功）
        let mut blank = EntityRow::empty("event");
        blank.set("x", FieldValue::Null);
        assert!(
            ColumnSchema::infer("event", &[blank]).is_err(),
            "全 NULL 推不出类型"
        );
    }

    #[test]
    fn validate_rejects_unknown_column_and_type_mismatch() {
        let schema = ColumnSchema::from_catalog("dataset").unwrap();
        let mut good = EntityRow::new("dataset", DatasetId::new().to_string());
        good.set("record_count", FieldValue::Integer(3));
        assert!(schema.validate_rows(std::slice::from_ref(&good)).is_ok());

        // 非空列整体缺席必须拒：目录里 `id` 是主键不可空，写进去只会得到 NULL
        let missing_id = EntityRow::empty("dataset");
        let error = schema
            .validate_rows(std::slice::from_ref(&missing_id))
            .expect_err("缺主键的行不得写入");
        assert!(
            matches!(
                error.failure,
                StorageFailure::Integrity(IntegrityTarget::Schema, _)
            ),
            "{error}"
        );

        let typo = row("dataset", "d1", &[("record_coun", FieldValue::Integer(3))]);
        let error = schema
            .validate_rows(std::slice::from_ref(&typo))
            .expect_err("拼错的列名不得被静默忽略");
        assert!(
            format!("{:?}", error.failure).contains("record_coun"),
            "{error}"
        );

        let wrong_type = row("dataset", "d2", &[("record_count", FieldValue::Real(1.5))]);
        assert!(schema
            .validate_rows(std::slice::from_ref(&wrong_type))
            .is_err());
    }

    #[test]
    fn evolution_classifies_additive_and_conflicting_changes() {
        let base = ColumnSchema::new(
            "s:1",
            "t",
            vec![
                ColumnSpec::new("id", ColumnKind::Text, false),
                ColumnSpec::new("ts", ColumnKind::Integer, true),
            ],
        );
        let same = base.clone();
        assert_eq!(base.compatibility(&same), Compatibility::Same);
        assert_eq!(
            base.fingerprint(),
            same.fingerprint(),
            "等价 schema 的指纹必须相等，否则拒绝信息会骗人"
        );

        let mut widened = base.clone();
        widened
            .columns
            .push(ColumnSpec::new("extra", ColumnKind::Text, true));
        assert_eq!(
            base.compatibility(&widened),
            Compatibility::Additive {
                added: vec!["extra".to_string()]
            },
            "新增可选字段是安全演进（§7.5）"
        );

        let mut dropped = base.clone();
        dropped.columns.retain(|c| c.name != "ts");
        assert!(matches!(
            base.compatibility(&dropped),
            Compatibility::Conflicting { .. }
        ));

        let mut retyped = base.clone();
        retyped.columns[1].kind = ColumnKind::Text;
        assert!(matches!(
            base.compatibility(&retyped),
            Compatibility::Conflicting { .. }
        ));

        let mut relaxed = base.clone();
        relaxed.columns[0].nullable = true;
        assert!(
            matches!(
                base.compatibility(&relaxed),
                Compatibility::Conflicting { .. }
            ),
            "非空变可空是语义变更，必须升级 Schema Version"
        );
    }

    #[test]
    fn block_size_defaults_match_adr_004() {
        // 断言的是「生效规则」而不是两个常数：常数写错也能绿，规则接错线就没人发现
        assert_eq!(
            super::super::writer::effective_block_rows(0),
            DEFAULT_BLOCK_ROWS,
            "0 = 不关心 → 取 ADR-004 实测块规模"
        );
        assert_eq!(
            super::super::writer::effective_block_rows(1),
            MIN_BLOCK_ROWS,
            "细于下限必须抬起来"
        );
        assert_eq!(super::super::writer::effective_block_rows(1_000), 1_000);
    }
}
