//! 列式后端契约（JPA-07-005 §7；WP-P2-009 的「Arrow 定位以 trait 保留」）。
//!
//! # 为什么这一层必须存在
//!
//! `JPA-ADR-004` 已核实：本机 cargo 缓存内没有 `arrow` / `parquet`，离线约束下
//! 无法与两者做同口径对比（记 `NOT_COMPARABLE`，风险 **R-22**）。§7.1 给 Arrow 的
//! 定位是「内存列式数据结构 + Parquet 写入前的批处理」，§7.2 给 Parquet 的定位是
//! 「大规模结构化数据的持久化」。既然持久化格式已改为自研分块列式，§7 的**契约**
//! 仍然成立、只是**载体**换了——所以这里把 §7 的四个抽象逐字段实装成 trait 与
//! 数据类型，把「换成 Arrow」变成一次实现替换而不是一次语义重谈：
//!
//! - §7.3 批次抽象 → [`DataBatch`]（7 个规范字段 + 「批次应具备」的数据来源/提交状态/文件位置）
//! - §7.4 Schema 管理 → [`TableSchema`] / [`SchemaField`]（含单位与语义定义，指纹**不依赖字段顺序**）
//! - §7.5 Schema 演进 → [`Evolution`]（新增可选字段/新增枚举值兼容；删除、语义变更、
//!   **单位变更**、不兼容类型变化必须升版本）
//! - §7.1/§7.2 后端定位 → [`ColumnarBackend`] + [`BackendAvailability`]
//!
//! # 一条不可协商的纪律
//!
//! **未实装的后端必须报错，不得静默成功。** [`ArrowBackend`] 的 `write` 返回
//! [`BackendFailure::BackendUnavailable`]，`availability()` 返回 `NotComparable`——
//! 若它悄悄接受写入，调用方就会以为数据已经落在 Arrow 上，那是比崩溃更坏的故障。

use std::collections::BTreeSet;

use jpa_kernel::{DatasetId, Timestamp};
use jpa_storage::{
    ColumnFilter, ColumnarStore, DatasetManifest, EntityRow, ScanReport, StorageError,
};
use serde::{Deserialize, Serialize};

const TIME_COLUMN: &str = "event_time";

/// 后端失败。
#[derive(Debug, thiserror::Error)]
pub enum BackendFailure {
    /// 后端在本构建中不可用（含离线 `NOT_COMPARABLE`）
    #[error("后端 {backend} 不可用（{reason}）: {detail}")]
    BackendUnavailable {
        /// 后端名
        ///
        /// （写成三段是为了让错误文本自证「哪个后端、为什么、影响什么」）
        backend: String,
        /// 原因标签（`NOT_COMPARABLE` / `DISABLED`）
        reason: String,
        /// 说明
        detail: String,
    },
    /// 批次 schema 与后端登记的 schema 不符
    #[error("批次 schema 不符: 批次声明 {declared}，后端登记 {expected}")]
    SchemaMismatch {
        /// 批次声明
        declared: String,
        /// 后端登记
        expected: String,
    },
    /// Schema 演进违规（§7.5：需要升版本却没升）
    #[error("Schema 演进不兼容: {detail}（必须先升 schema_version）")]
    SchemaEvolution {
        /// 违规说明
        detail: String,
    },
    /// 行数与文件声明不符（静默丢数的唯一硬证据）
    #[error("记录数不符: 批次 {batch_rows} 行，文件写入 {file_rows} 行")]
    RowCountMismatch {
        /// 批次声称
        batch_rows: u64,
        /// 实际落盘
        file_rows: u64,
    },
    /// 批次被拒绝（空批、载荷形态不符）
    #[error("批次被拒绝: {0}")]
    Rejected(String),
    /// 下游存储失败
    #[error("列式存储失败: {0}")]
    Storage(String),
}

impl BackendFailure {
    /// 稳定错误码。
    pub const fn code(&self) -> &'static str {
        match self {
            BackendFailure::BackendUnavailable { .. } => "BACKEND_UNAVAILABLE",
            BackendFailure::SchemaMismatch { .. } => "SCHEMA_MISMATCH",
            BackendFailure::SchemaEvolution { .. } => "SCHEMA_EVOLUTION_VIOLATION",
            BackendFailure::RowCountMismatch { .. } => "ROW_COUNT_MISMATCH",
            BackendFailure::Rejected(_) => "BATCH_REJECTED",
            BackendFailure::Storage(_) => "STORAGE_FAILURE",
        }
    }
}

impl From<StorageError> for BackendFailure {
    fn from(error: StorageError) -> Self {
        // StorageError 的 Display 已脱敏（JPA-07-001 §13.2），直接传递而不自己拼路径
        BackendFailure::Storage(error.to_string())
    }
}

/// 后端结果别名。
pub type BackendResult<T> = Result<T, BackendFailure>;

/// 后端标识（§7.1/§7.2/§8）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum BackendKind {
    /// 自研分块列式文件（P2 实装，ADR-004 决策）
    ChunkedNative,
    /// Arrow 内存列式（§7.1 定位，替换点）
    Arrow,
    /// Parquet 持久化（§7.2 定位，替换点）
    Parquet,
}

impl BackendKind {
    /// 全部取值。
    pub const ALL: [BackendKind; 3] = [
        BackendKind::ChunkedNative,
        BackendKind::Arrow,
        BackendKind::Parquet,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            BackendKind::ChunkedNative => "CHUNKED_NATIVE",
            BackendKind::Arrow => "ARROW",
            BackendKind::Parquet => "PARQUET",
        }
    }

    /// P2 是否已实装。
    pub const fn implemented_in_p2(self) -> bool {
        matches!(self, BackendKind::ChunkedNative)
    }
}

/// 后端可用性（§7 结论的可观测形式）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendAvailability {
    /// 可用
    Available,
    /// 本机不可得，无法做同口径对比（ADR-004 / R-22）
    NotComparable {
        /// 缺什么
        missing: String,
        /// 影响与替换条件
        impact: String,
    },
    /// 可用但被配置关闭
    Disabled {
        /// 原因
        reason: String,
    },
}

impl BackendAvailability {
    /// 是否可用（不可用的分支必须被调用方观测到）。
    pub const fn is_available(&self) -> bool {
        matches!(self, BackendAvailability::Available)
    }

    /// 稳定标签（报告与 `doctor` 输出用）。
    pub const fn label(&self) -> &'static str {
        match self {
            BackendAvailability::Available => "AVAILABLE",
            BackendAvailability::NotComparable { .. } => "NOT_COMPARABLE",
            BackendAvailability::Disabled { .. } => "DISABLED",
        }
    }

    /// ADR-004 口径的「离线不可得」。
    pub fn not_comparable(backend: BackendKind) -> Self {
        BackendAvailability::NotComparable {
            missing: format!(
                "{} crate 不在本机 cargo 缓存内（离线约束，见 JPA-ADR-004 / 风险 R-22）",
                backend.label().to_lowercase()
            ),
            impact: format!(
                "{} 后端保留为 trait 替换点：切换时不得改动 storage 的 Manifest 与批次语义",
                backend.label()
            ),
        }
    }
}

/// 列类型（§7.4「字段类型」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ColumnType {
    /// 32 位整数
    Int32,
    /// 64 位整数
    Int64,
    /// 无界非负计数
    UInt64,
    /// 浮点
    Double,
    /// 布尔
    Boolean,
    /// 文本
    Utf8,
    /// 二进制
    Binary,
    /// JSON 文本（扩展属性）
    Json,
    /// 时刻，单位纳秒（§7.5 末点名的就是它）
    TimestampNanos,
    /// 时刻，单位毫秒
    TimestampMillis,
    /// 时长，单位纳秒
    DurationNanos,
    /// 时长，单位毫秒
    DurationMillis,
}

impl ColumnType {
    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            ColumnType::Int32 => "INT32",
            ColumnType::Int64 => "INT64",
            ColumnType::UInt64 => "UINT64",
            ColumnType::Double => "DOUBLE",
            ColumnType::Boolean => "BOOLEAN",
            ColumnType::Utf8 => "UTF8",
            ColumnType::Binary => "BINARY",
            ColumnType::Json => "JSON",
            ColumnType::TimestampNanos => "TIMESTAMP_NANOS",
            ColumnType::TimestampMillis => "TIMESTAMP_MILLIS",
            ColumnType::DurationNanos => "DURATION_NANOS",
            ColumnType::DurationMillis => "DURATION_MILLIS",
        }
    }

    /// 时间/时长列的自报单位（§7.5「不得把 ns 变成 ms 而不升版本」的判据）。
    pub const fn temporal_unit(self) -> Option<&'static str> {
        match self {
            ColumnType::TimestampNanos | ColumnType::DurationNanos => Some("ns"),
            ColumnType::TimestampMillis | ColumnType::DurationMillis => Some("ms"),
            _ => None,
        }
    }

    /// 类型变更性质。
    ///
    /// 不是 `const`：需要比较枚举值与局部闭包，强行 const 只会把标准库未稳定的
    /// const trait 报错拉进来。
    pub fn change_from(self, previous: ColumnType) -> TypeChange {
        if self == previous {
            return TypeChange::Identical;
        }
        // 时间族内部换单位即使「底层都是整数」也算不兼容：数值含义变了
        let temporal_family = |t: ColumnType| match t {
            ColumnType::TimestampNanos | ColumnType::TimestampMillis => Some("timestamp"),
            ColumnType::DurationNanos | ColumnType::DurationMillis => Some("duration"),
            _ => None,
        };
        if let (Some(a), Some(b)) = (temporal_family(previous), temporal_family(self)) {
            return if a == b {
                TypeChange::UnitChanged
            } else {
                TypeChange::Incompatible
            };
        }
        match (previous, self) {
            (ColumnType::Int32, ColumnType::Int64) | (ColumnType::Int32, ColumnType::Double) => {
                TypeChange::Widening
            }
            (ColumnType::Int64, ColumnType::UInt64) => TypeChange::Incompatible,
            (ColumnType::Utf8, ColumnType::Json) | (ColumnType::Json, ColumnType::Utf8) => {
                TypeChange::Widening
            }
            _ => TypeChange::Incompatible,
        }
    }
}

/// 类型变更性质（§7.5「类型安全迁移」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeChange {
    /// 未变
    Identical,
    /// 加宽（不丢信息）
    Widening,
    /// 单位变更（数值语义变了，必须升版本）
    UnitChanged,
    /// 不兼容
    Incompatible,
}

impl TypeChange {
    /// 是否要求升级 schema 版本。
    pub const fn requires_version_bump(self) -> bool {
        matches!(self, TypeChange::UnitChanged | TypeChange::Incompatible)
    }
}

/// 字段定义（§7.4 六要素 + §7.5 的弃用与枚举域）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaField {
    /// 字段名称
    pub name: String,
    /// 字段类型
    pub ty: ColumnType,
    /// 是否可空
    pub nullable: bool,
    /// 单位（时间/字节/比率等必须显式，§7.4「单位」）
    #[serde(default)]
    pub unit: Option<String>,
    /// 语义定义（这个字段到底表示什么，§7.4「语义定义」）
    #[serde(default)]
    pub semantic: Option<String>,
    /// 枚举取值域（有域时才能判定「新增枚举值」是否兼容）
    #[serde(default)]
    pub enum_values: Option<Vec<String>>,
    /// 是否已弃用（§7.5「字段弃用」是兼容变更，删除不是）
    #[serde(default)]
    pub deprecated: bool,
}

impl SchemaField {
    /// 构造必填字段。
    pub fn required(name: impl Into<String>, ty: ColumnType) -> Self {
        Self {
            name: name.into(),
            ty,
            nullable: false,
            unit: None,
            semantic: None,
            enum_values: None,
            deprecated: false,
        }
    }

    /// 构造可空字段。
    pub fn optional(name: impl Into<String>, ty: ColumnType) -> Self {
        Self {
            nullable: true,
            ..Self::required(name, ty)
        }
    }

    /// 补单位。
    pub fn with_unit(mut self, unit: impl Into<String>) -> Self {
        self.unit = Some(unit.into());
        self
    }

    /// 补语义定义。
    pub fn with_semantic(mut self, semantic: impl Into<String>) -> Self {
        self.semantic = Some(semantic.into());
        self
    }

    /// 补枚举域。
    pub fn with_enum_values(mut self, values: Vec<String>) -> Self {
        self.enum_values = Some(values);
        self
    }

    /// 标记弃用。
    pub fn deprecated(mut self) -> Self {
        self.deprecated = true;
        self
    }
}

/// 单字段变更（§7.5 分类）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FieldChange {
    /// 新增字段（附带是否可空）
    FieldAdded {
        /// 字段名
        name: String,
        /// 是否可空（不可空的新增字段无法回填旧数据）
        nullable: bool,
    },
    /// 删除字段
    FieldRemoved(String),
    /// 类型变更
    TypeChanged {
        /// 字段名
        name: String,
        /// 变更性质
        change: TypeChange,
    },
    /// 单位变更（§7.5 末句点名的情形）
    UnitChanged {
        /// 字段名
        name: String,
        /// 原单位
        from: String,
        /// 新单位
        to: String,
    },
    /// 语义定义变更
    SemanticChanged(String),
    /// 枚举域变更（新增为兼容，删除为不兼容）
    EnumDomainChanged {
        /// 字段名
        name: String,
        /// 被删除的取值
        removed: Vec<String>,
        /// 新增的取值
        added: Vec<String>,
    },
    /// 弃用状态变更（兼容）
    DeprecationChanged {
        /// 字段名
        name: String,
        /// 是否新弃用
        now_deprecated: bool,
    },
    /// 可空性变更（非空→可空兼容，反向不兼容）
    NullabilityChanged {
        /// 字段名
        name: String,
        /// 是否放宽为可空
        relaxed: bool,
    },
}

impl FieldChange {
    /// 是否要求升级 schema 版本。
    pub fn requires_version_bump(&self) -> bool {
        match self {
            FieldChange::FieldAdded { nullable, .. } => !nullable,
            FieldChange::FieldRemoved(_) => true,
            FieldChange::TypeChanged { change, .. } => change.requires_version_bump(),
            FieldChange::UnitChanged { .. } => true,
            FieldChange::SemanticChanged(_) => true,
            FieldChange::EnumDomainChanged { removed, .. } => !removed.is_empty(),
            FieldChange::DeprecationChanged { .. } => false,
            FieldChange::NullabilityChanged { relaxed, .. } => !relaxed,
        }
    }

    /// 规范标签。
    pub const fn label(&self) -> &'static str {
        match self {
            FieldChange::FieldAdded { .. } => "FIELD_ADDED",
            FieldChange::FieldRemoved(_) => "FIELD_REMOVED",
            FieldChange::TypeChanged { .. } => "TYPE_CHANGED",
            FieldChange::UnitChanged { .. } => "UNIT_CHANGED",
            FieldChange::SemanticChanged(_) => "SEMANTIC_CHANGED",
            FieldChange::EnumDomainChanged { .. } => "ENUM_DOMAIN_CHANGED",
            FieldChange::DeprecationChanged { .. } => "DEPRECATION",
            FieldChange::NullabilityChanged { .. } => "NULLABILITY_CHANGED",
        }
    }
}

/// Schema 演进结论（§7.5）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Evolution {
    /// 逐字段变更清单
    pub changes: Vec<FieldChange>,
    /// 是否兼容读取旧文件
    pub backward_compatible: bool,
    /// 是否必须升级 schema 版本
    pub requires_version_bump: bool,
}

impl Evolution {
    /// 无变更。
    pub fn identical() -> Self {
        Self {
            changes: Vec::new(),
            backward_compatible: true,
            requires_version_bump: false,
        }
    }

    /// 必须升版本的不兼容变更清单（用于错误消息）。
    pub fn blocking(&self) -> Vec<&FieldChange> {
        self.changes
            .iter()
            .filter(|change| change.requires_version_bump())
            .collect()
    }
}

/// 表 schema（§7.4）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TableSchema {
    /// Schema 标识（入库字段，列式文件头写入此 id）
    pub schema_id: String,
    /// Schema 版本（§7.4「Schema Version」）
    pub version: u32,
    /// 表名
    pub table: String,
    /// 字段（书写顺序无意义：指纹与演进判定都按名称对齐）
    pub fields: Vec<SchemaField>,
}

impl TableSchema {
    /// 构造 schema 并自检（重名/空表名一律拒绝）。
    pub fn new(
        schema_id: impl Into<String>,
        table: impl Into<String>,
        version: u32,
        fields: Vec<SchemaField>,
    ) -> BackendResult<Self> {
        let mut names = BTreeSet::new();
        for field in &fields {
            if !names.insert(field.name.as_str()) {
                return Err(BackendFailure::Rejected(format!(
                    "字段 {} 重复定义",
                    field.name
                )));
            }
        }
        Ok(Self {
            schema_id: schema_id.into(),
            version,
            table: table.into(),
            fields,
        })
    }

    /// 按名称取字段。
    pub fn field(&self, name: &str) -> Option<&SchemaField> {
        self.fields.iter().find(|field| field.name == name)
    }

    /// 必填列名（写入前的完整性检查用）。
    pub fn required_fields(&self) -> Vec<&str> {
        self.fields
            .iter()
            .filter(|field| !field.nullable)
            .map(|field| field.name.as_str())
            .collect()
    }

    /// 顺序无关指纹（§7.4 末句「Schema 演进不得依赖隐式字段顺序」）。
    ///
    /// 逐字段渲染成定长文本、按名称排序后取 SHA-256：这样「调整字段书写顺序」
    /// 不会改变指纹，而「单位从 ns 改成 ms」一定会改变。
    pub fn fingerprint(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut lines: Vec<String> = self
            .fields
            .iter()
            .map(|field| {
                format!(
                    "{}|{}|{}|{}|{}|{}|{}",
                    field.name,
                    field.ty.label(),
                    field.nullable,
                    field.unit.as_deref().unwrap_or("-"),
                    field.semantic.as_deref().unwrap_or("-"),
                    field
                        .enum_values
                        .as_deref()
                        .map(|values| values.join(","))
                        .unwrap_or_default(),
                    field.deprecated,
                )
            })
            .collect();
        lines.sort();
        let mut hasher = Sha256::new();
        hasher.update(format!("v{};{};", self.version, self.table));
        for line in lines {
            hasher.update(line);
        }
        hasher
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// 与前一版对比（§7.5）。
    pub fn evolve_from(previous: &TableSchema, current: &TableSchema) -> Evolution {
        let mut changes = Vec::new();
        for field in &current.fields {
            let Some(old) = previous.field(&field.name) else {
                changes.push(FieldChange::FieldAdded {
                    name: field.name.clone(),
                    nullable: field.nullable,
                });
                continue;
            };
            let change = old.ty.change_from(field.ty);
            if change != TypeChange::Identical {
                changes.push(FieldChange::TypeChanged {
                    name: field.name.clone(),
                    change,
                });
            }
            if old.unit != field.unit {
                changes.push(FieldChange::UnitChanged {
                    name: field.name.clone(),
                    from: old.unit.clone().unwrap_or_else(|| "-".to_string()),
                    to: field.unit.clone().unwrap_or_else(|| "-".to_string()),
                });
            }
            if old.semantic != field.semantic {
                changes.push(FieldChange::SemanticChanged(field.name.clone()));
            }
            if old.enum_values != field.enum_values {
                let old_values: BTreeSet<&str> = old
                    .enum_values
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .map(String::as_str)
                    .collect();
                let new_values: BTreeSet<&str> = field
                    .enum_values
                    .as_deref()
                    .unwrap_or_default()
                    .iter()
                    .map(String::as_str)
                    .collect();
                changes.push(FieldChange::EnumDomainChanged {
                    name: field.name.clone(),
                    removed: old_values
                        .difference(&new_values)
                        .map(|s| (*s).to_string())
                        .collect(),
                    added: new_values
                        .difference(&old_values)
                        .map(|s| (*s).to_string())
                        .collect(),
                });
            }
            if old.nullable != field.nullable {
                changes.push(FieldChange::NullabilityChanged {
                    name: field.name.clone(),
                    relaxed: field.nullable,
                });
            }
            if old.deprecated != field.deprecated {
                changes.push(FieldChange::DeprecationChanged {
                    name: field.name.clone(),
                    now_deprecated: field.deprecated,
                });
            }
        }
        for field in &previous.fields {
            if current.field(&field.name).is_none() {
                changes.push(FieldChange::FieldRemoved(field.name.clone()));
            }
        }
        let requires_version_bump = changes.iter().any(FieldChange::requires_version_bump);
        let backward_compatible = !requires_version_bump;
        Evolution {
            changes,
            backward_compatible,
            requires_version_bump,
        }
    }

    /// 演进守卫：需要升版本却没升时拒绝（§7.5 的「必须」）。
    pub fn guard_evolution(
        previous: &TableSchema,
        current: &TableSchema,
    ) -> BackendResult<Evolution> {
        let evolution = Self::evolve_from(previous, current);
        if evolution.requires_version_bump && current.version <= previous.version {
            let blocking: Vec<String> = evolution
                .blocking()
                .iter()
                .map(|change| change.label().to_string())
                .collect();
            return Err(BackendFailure::SchemaEvolution {
                detail: format!(
                    "版本仍为 {}，但不兼容变更: {}",
                    current.version,
                    blocking.join(", ")
                ),
            });
        }
        Ok(evolution)
    }
}

/// 载荷载体（§7.3 的 `payload: ArrowBatch` 在 P2 的可落地形态）。
#[derive(Debug, Clone, PartialEq)]
pub enum ColumnPayload {
    /// 行式载荷：自研分块后端的输入（后端内部按列切块并压缩）
    Rows(Vec<EntityRow>),
    /// 后端原生批句柄：Arrow `RecordBatch` / Parquet row group 的接入位。
    ///
    /// 保留这个变体是为了让「换成 Arrow」不需要改 [`DataBatch`] 的其余六个字段，
    /// 也不必把行式数据先物化成 `Vec`（§7.1 的零拷贝价值正在这里）。
    Opaque(Vec<u8>),
}

impl ColumnPayload {
    /// 记录条数（`Opaque` 由后端自证，故返回 `None`）。
    pub fn row_count(&self) -> Option<u64> {
        match self {
            ColumnPayload::Rows(rows) => Some(rows.len() as u64),
            ColumnPayload::Opaque(_) => None,
        }
    }
}

/// 批次提交状态（§7.3「批次应具备…提交状态」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum BatchCommit {
    /// 尚未交给后端
    Pending,
    /// 已写入文件但未提交清单（§11.5 的中间态）
    Written,
    /// 已提交并可被查询发现
    Committed,
    /// 被后端拒绝
    Rejected,
    /// 写入中途失败，内容不可信
    Failed,
}

impl BatchCommit {
    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            BatchCommit::Pending => "PENDING",
            BatchCommit::Written => "WRITTEN",
            BatchCommit::Committed => "COMMITTED",
            BatchCommit::Rejected => "REJECTED",
            BatchCommit::Failed => "FAILED",
        }
    }

    /// 是否已可对外可见。
    pub const fn is_visible(self) -> bool {
        matches!(self, BatchCommit::Committed)
    }
}

/// 数据批次（JPA-07-005 §7.3 七个字段 + 「批次应具备」的三项补充）。
#[derive(Debug, Clone, PartialEq)]
pub struct DataBatch {
    /// 所属数据集标识
    pub dataset_id: String,
    /// 批次标识（唯一）
    pub batch_id: String,
    /// Schema 标识
    pub schema_id: String,
    /// 记录数量
    pub record_count: u64,
    /// 时间范围下界（epoch 毫秒；无时间列的批为 `None`，不得用 0 冒充）
    pub min_timestamp: Option<i64>,
    /// 时间范围上界
    pub max_timestamp: Option<i64>,
    /// 载荷（§7.3 的 `payload`）
    pub payload: ColumnPayload,
    /// 数据来源（§7.3「数据来源」）
    pub source_id: String,
    /// 提交状态（§7.3「提交状态」）
    pub commit: BatchCommit,
    /// 文件位置（§7.3「文件位置」；未落盘为 `None`）
    pub file_location: Option<String>,
}

impl DataBatch {
    /// 从行式载荷构造（自动数行数、扫时间范围）。
    pub fn from_rows(
        dataset_id: impl Into<String>,
        batch_id: impl Into<String>,
        schema: &TableSchema,
        source_id: impl Into<String>,
        rows: Vec<EntityRow>,
    ) -> Self {
        let time_range = time_range_of(&rows, TIME_COLUMN);
        let record_count = rows.len() as u64;
        Self {
            dataset_id: dataset_id.into(),
            batch_id: batch_id.into(),
            schema_id: schema.schema_id.clone(),
            record_count,
            min_timestamp: time_range.0,
            max_timestamp: time_range.1,
            payload: ColumnPayload::Rows(rows),
            source_id: source_id.into(),
            commit: BatchCommit::Pending,
            file_location: None,
        }
    }

    /// 行数与载荷是否自洽（写入前必查，防止 `record_count` 说谎）。
    pub fn is_consistent(&self) -> bool {
        match self.payload.row_count() {
            Some(actual) => actual == self.record_count,
            None => true,
        }
    }

    /// 时间范围是否覆盖住边界（上界小于下界即为伪造）。
    pub fn time_range(&self) -> Option<(i64, i64)> {
        match (self.min_timestamp, self.max_timestamp) {
            (Some(start), Some(end)) if start <= end => Some((start, end)),
            _ => None,
        }
    }
}

/// 从行式载荷扫出某整数列的 min/max（§7.3「时间范围」的派生方式）。
///
/// 只能从实际行数据派生，不能信任调用方报上的边界：批次边界写错会
/// 直接让 §10.2 的文件级时间范围元数据说谎，而它是谓词下推的依据。
fn time_range_of(rows: &[EntityRow], column: &str) -> (Option<i64>, Option<i64>) {
    let mut min: Option<i64> = None;
    let mut max: Option<i64> = None;
    for row in rows {
        let Some(jpa_storage::FieldValue::Integer(value)) = row.fields.get(column) else {
            continue;
        };
        min = Some(min.map_or(*value, |current| current.min(*value)));
        max = Some(max.map_or(*value, |current| current.max(*value)));
    }
    (min, max)
}

/// 谓词下推证据（§12.3；下推不能只靠「结果变少了」来自证）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PushdownEvidence {
    /// 文件总块数
    pub blocks_total: u32,
    /// 实际解码块数
    pub blocks_decoded: u32,
}

impl PushdownEvidence {
    /// 被跳过的块数。
    pub fn blocks_skipped(&self) -> u32 {
        self.blocks_total.saturating_sub(self.blocks_decoded)
    }

    /// 后端是否真给了证据（全 0 表示该后端未实装下推统计）。
    pub const fn reported(&self) -> bool {
        self.blocks_total > 0
    }
}

/// 扫描计划（后端无关，字段与 `ColumnarStore::scan` 对齐）。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ScanPlan {
    /// 目标清单
    pub manifest: Option<DatasetManifest>,
    /// 谓词
    pub filters: Vec<ColumnFilter>,
    /// 投影列（空 = 全列）
    pub projection: Vec<String>,
    /// 行数上限（§17.3 资源可控）
    pub limit: Option<usize>,
}

impl ScanPlan {
    /// 以清单开始一个计划。
    pub fn new(manifest: DatasetManifest) -> Self {
        Self {
            manifest: Some(manifest),
            ..Self::default()
        }
    }

    /// 加谓词。
    pub fn with_filter(mut self, filter: ColumnFilter) -> Self {
        self.filters.push(filter);
        self
    }

    /// 加投影。
    pub fn with_projection(mut self, columns: &[&str]) -> Self {
        self.projection = columns.iter().map(|column| (*column).to_string()).collect();
        self
    }

    /// 设上限。
    pub fn with_limit(mut self, limit: usize) -> Self {
        self.limit = Some(limit);
        self
    }
}

/// 扫描产出。
#[derive(Debug, Clone, PartialEq)]
pub struct ScanOutcome {
    /// 命中行
    pub rows: Vec<EntityRow>,
    /// 下推证据
    pub evidence: PushdownEvidence,
    /// 是否因 limit 被截断
    pub truncated: bool,
}

/// 列式后端（§7.1/§7.2 的定位落为可替换接口）。
pub trait ColumnarBackend: Send {
    /// 后端标识。
    fn kind(&self) -> BackendKind;

    /// 可用性（调用方据此选择降级路径，而不是靠 try/err 猜）。
    fn availability(&self) -> BackendAvailability;

    /// 写入一个批次；成功时后端必须回填 [`BatchCommit`] 与文件位置。
    fn write(&mut self, batch: &mut DataBatch, at: Timestamp) -> BackendResult<()>;

    /// 收尾并返回全部已写清单（Manifest 语义由 `storage` 负责，此处不重复实现）。
    fn finish(&mut self) -> BackendResult<Vec<DatasetManifest>>;

    /// 扫描（谓词下推必须可观测）。
    fn scan(&self, plan: &ScanPlan) -> BackendResult<ScanOutcome>;
}

/// Arrow 后端接入位：**P2 不实装**（ADR-004 离线不可得，记 NOT_COMPARABLE）。
///
/// 保留类型而不是删掉它，是为了让「Arrow 被替换进来」这件事在代码里有一个
/// 明确的、可被 grep 到的位置；同时它的存在让「未实装必须报错」这条纪律有被测对象。
/// 实装时的契约：接 [`DataBatch`] 的 `ColumnPayload::Rows` 并转为 RecordBatch，
/// 不得要求调用方改变其余六个字段的语义。
#[derive(Debug)]
pub struct ArrowBackend;

impl ArrowBackend {
    /// 新建接入位。
    pub const fn new() -> Self {
        Self
    }

    fn unavailable() -> BackendFailure {
        BackendFailure::BackendUnavailable {
            backend: BackendKind::Arrow.label().to_string(),
            reason: BackendAvailability::NotComparable {
                missing: String::new(),
                impact: String::new(),
            }
            .label()
            .to_string(),
            detail: "JPA-ADR-004：本机无 arrow crate，P2 采用自研分块列式；\
                     需要 Arrow 时请在联网环境加入依赖并实装本类型"
                .to_string(),
        }
    }
}

impl Default for ArrowBackend {
    /// 等价于 [`ArrowBackend::new`]——接入位无配置项，两者都必须给出。
    fn default() -> Self {
        Self::new()
    }
}

impl ColumnarBackend for ArrowBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::Arrow
    }

    fn availability(&self) -> BackendAvailability {
        BackendAvailability::not_comparable(BackendKind::Arrow)
    }

    fn write(&mut self, _batch: &mut DataBatch, _at: Timestamp) -> BackendResult<()> {
        Err(Self::unavailable())
    }

    fn finish(&mut self) -> BackendResult<Vec<DatasetManifest>> {
        Err(Self::unavailable())
    }

    fn scan(&self, _plan: &ScanPlan) -> BackendResult<ScanOutcome> {
        Err(Self::unavailable())
    }
}

/// 自研分块列式后端（§8；委托 `storage` 的 [`ColumnarStore`]）。
///
/// 刻意**不自己实现文件布局**：分块、压缩、块统计、Manifest 归属 `storage`
/// （JPA-09-003 §5.3 的依赖方向），本类型的职责是「把 §7 的批次契约翻译成
/// §8 的块读写」，并在翻译处补齐 §7.4 的 schema 校验与 §12.3 的下推证据。
///
/// # 与 `ColumnarStore` 的两个语义差（写错就会静默丢数）
///
/// 1. [`ColumnarStore::write`] 返回的是**数据集级累积清单**（`ColumnarEngine::manifest()`），
///    不是本批次的清单。所以行数守卫必须去清单里找**本批次那个文件条目**再比，
///    直接拿 `manifest.record_count` 与批次行数比会在第二批起必然误报。
/// 2. `storage` 对**未登记进 schema 目录**的 `schema_id` 会重命名为
///    `inferred:<原 id>`（见 `columnar/schema.rs`）。这不是冲突，但意味着
///    「列布局是从首批数据推断的」——本后端接受它但用
///    [`ChunkedBackend::schema_inferred`] 显式记录，绝不静默当成已登记。
pub struct ChunkedBackend<'a> {
    store: &'a dyn ColumnarStore,
    dataset_id: DatasetId,
    version: u64,
    schema: TableSchema,
    target_block_rows: u32,
    path_prefix: String,
    /// 最近一次写入后 store 给出的数据集级清单（§11.5 的提交对象）
    latest: Option<DatasetManifest>,
    /// 已提交批次的文件相对路径，按写入顺序
    files: Vec<String>,
    rows_written: u64,
    schema_inferred: bool,
}

/// `storage` 对未登记 schema 的前缀（口径见模块文档第 2 条）。
const INFERRED_PREFIX: &str = "inferred:";

impl<'a> ChunkedBackend<'a> {
    /// 默认块行数（§8.3：row-group 等价物的目标规模，128 MiB 预算下约十万行级）。
    pub const DEFAULT_TARGET_BLOCK_ROWS: u32 = 65_536;

    /// 绑定后端。
    ///
    /// `path_prefix` 必须相对数据集目录（§11.6 清单要求相对路径），例如
    /// `datasets/gc/part-`。
    pub fn new(
        store: &'a dyn ColumnarStore,
        dataset_id: DatasetId,
        version: u64,
        schema: TableSchema,
        path_prefix: impl Into<String>,
    ) -> Self {
        Self {
            store,
            dataset_id,
            version,
            schema,
            target_block_rows: Self::DEFAULT_TARGET_BLOCK_ROWS,
            path_prefix: path_prefix.into(),
            latest: None,
            files: Vec::new(),
            rows_written: 0,
            schema_inferred: false,
        }
    }

    /// 调整块规模（§8.3）。
    pub fn with_target_block_rows(mut self, rows: u32) -> Self {
        self.target_block_rows = rows.max(1);
        self
    }

    /// 最近一次写入后的数据集级清单（未写入为 `None`）。
    pub fn manifest(&self) -> Option<&DatasetManifest> {
        self.latest.as_ref()
    }

    /// 已提交批次写出的文件（相对路径，写入顺序）。
    pub fn files(&self) -> &[String] {
        &self.files
    }

    /// schema 是否由首批数据推断（未登记进目录）。
    pub const fn schema_inferred(&self) -> bool {
        self.schema_inferred
    }

    /// 已写行数。
    pub const fn rows_written(&self) -> u64 {
        self.rows_written
    }

    /// 归属数据集。
    pub const fn dataset_id(&self) -> DatasetId {
        self.dataset_id
    }

    /// 归属数据集版本。
    pub const fn version(&self) -> u64 {
        self.version
    }

    /// 判定后端登记的 schema 与 store 回读的 schema 标识是否等价。
    ///
    /// 等价只有两种形态：完全相同，或 store 给未登记 schema 加的
    /// `inferred:` 前缀。第三种 id 必须判为不符——否则「读错表」会伪装成成功。
    fn schema_matches(&self, declared: &str) -> bool {
        declared == self.schema.schema_id
            || declared
                .strip_prefix(INFERRED_PREFIX)
                .is_some_and(|rest| rest == self.schema.schema_id)
    }

    /// 写入前的批次合法性检查（schema 对齐 + 必填列 + 行数自洽）。
    pub fn check_batch(&self, batch: &DataBatch) -> BackendResult<()> {
        if batch.schema_id != self.schema.schema_id {
            return Err(BackendFailure::SchemaMismatch {
                declared: batch.schema_id.clone(),
                expected: self.schema.schema_id.clone(),
            });
        }
        if !batch.is_consistent() {
            return Err(BackendFailure::Rejected(format!(
                "批次 {} 声明 {} 行，载荷实际 {} 行",
                batch.batch_id,
                batch.record_count,
                batch.payload.row_count().unwrap_or(0)
            )));
        }
        let rows = match &batch.payload {
            ColumnPayload::Rows(rows) => rows,
            ColumnPayload::Opaque(_) => {
                return Err(BackendFailure::Rejected(
                    "本后端只接受行式载荷；Opaque 留给 Arrow/Parquet 后端".to_string(),
                ))
            }
        };
        if rows.is_empty() {
            return Err(BackendFailure::Rejected(
                "空批次会让清单记录数与实际不符".to_string(),
            ));
        }
        let required = self.schema.required_fields();
        for (index, row) in rows.iter().enumerate() {
            for column in &required {
                if !row.fields.contains_key(*column) {
                    return Err(BackendFailure::Rejected(format!(
                        "批次第 {index} 行缺少必填列 {column}"
                    )));
                }
            }
        }
        Ok(())
    }

    /// 登记 schema（与 trait 分离：未实装的后端拿不出合法 schema）。
    pub fn schema(&self) -> &TableSchema {
        &self.schema
    }
}

impl ColumnarBackend for ChunkedBackend<'_> {
    fn kind(&self) -> BackendKind {
        BackendKind::ChunkedNative
    }

    fn availability(&self) -> BackendAvailability {
        BackendAvailability::Available
    }

    fn write(&mut self, batch: &mut DataBatch, at: Timestamp) -> BackendResult<()> {
        self.check_batch(batch)?;
        let rows = match &batch.payload {
            ColumnPayload::Rows(rows) => rows.clone(),
            ColumnPayload::Opaque(_) => unreachable!("check_batch 已拦截"),
        };
        batch.commit = BatchCommit::Written;
        let relative_path = format!("{}{}.col", self.path_prefix, batch.batch_id);
        let manifest = match self.store.write(
            &relative_path,
            &self.schema.schema_id,
            &rows,
            self.target_block_rows,
            at,
        ) {
            Ok(manifest) => manifest,
            Err(error) => {
                // 停在 `Written` 会让调用方以为数据已落盘，而下层明明失败了；
                // §7.3 的 `Failed` 语义（写入中途失败，内容不可信）就是给这里用的。
                batch.commit = BatchCommit::Failed;
                return Err(error.into());
            }
        };
        // 静默丢数的唯一硬证据：清单里**本批次那个文件条目**声明的行数必须等于批次行数。
        // 不能比 `manifest.record_count`——那是数据集级的累计值（见模块文档）。
        let entry = manifest
            .files
            .iter()
            .find(|entry| entry.relative_path == relative_path)
            .ok_or_else(|| {
                batch.commit = BatchCommit::Failed;
                BackendFailure::Rejected(format!(
                    "清单未收录刚写入的 {relative_path}，无法证明落盘"
                ))
            })?;
        if entry.record_count != batch.record_count {
            batch.commit = BatchCommit::Failed;
            return Err(BackendFailure::RowCountMismatch {
                batch_rows: batch.record_count,
                file_rows: entry.record_count,
            });
        }
        // 清单必须仍归属本后端绑定的数据集/版本：拿错句柄写出的文件会变成孤儿
        if manifest.dataset_id != self.dataset_id || manifest.version != self.version {
            batch.commit = BatchCommit::Failed;
            return Err(BackendFailure::Rejected(format!(
                "清单归属不符: 期望 {}/v{}，实际 {}/v{}",
                self.dataset_id, self.version, manifest.dataset_id, manifest.version
            )));
        }
        // schema 标识只允许「相同」或「store 推断前缀」两种形态
        if !self.schema_matches(&manifest.schema_id) {
            batch.commit = BatchCommit::Failed;
            return Err(BackendFailure::SchemaMismatch {
                declared: manifest.schema_id.clone(),
                expected: self.schema.schema_id.clone(),
            });
        }
        self.schema_inferred = manifest.schema_id != self.schema.schema_id;
        batch.commit = BatchCommit::Committed;
        batch.file_location = Some(relative_path);
        self.rows_written += entry.record_count;
        self.files.push(entry.relative_path.clone());
        self.latest = Some(manifest);
        Ok(())
    }

    fn finish(&mut self) -> BackendResult<Vec<DatasetManifest>> {
        let Some(manifest) = self.latest.clone() else {
            return Ok(Vec::new());
        };
        // 累计清单的行数必须等于各批次行数之和：这是「提交后发现丢数」的唯一代价
        if manifest.record_count != self.rows_written {
            return Err(BackendFailure::RowCountMismatch {
                batch_rows: self.rows_written,
                file_rows: manifest.record_count,
            });
        }
        for path in &self.files {
            if !manifest
                .files
                .iter()
                .any(|entry| &entry.relative_path == path)
            {
                return Err(BackendFailure::Rejected(format!(
                    "已提交文件 {path} 不在清单里（被覆盖或丢失）"
                )));
            }
        }
        Ok(vec![manifest])
    }

    fn scan(&self, plan: &ScanPlan) -> BackendResult<ScanOutcome> {
        let manifest = plan
            .manifest
            .as_ref()
            .ok_or_else(|| BackendFailure::Rejected("扫描计划缺少目标清单".to_string()))?;
        if !self.schema_matches(&manifest.schema_id) {
            // 不报错只降级会让「读错 schema」变成静默的数据污染，因此必须拒绝
            return Err(BackendFailure::SchemaMismatch {
                declared: manifest.schema_id.clone(),
                expected: self.schema.schema_id.clone(),
            });
        }
        let report: ScanReport =
            self.store
                .scan_report(manifest, &plan.filters, &plan.projection)?;
        let truncated = plan.limit.is_some_and(|limit| report.rows.len() > limit);
        let mut rows = report.rows;
        if let Some(limit) = plan.limit {
            rows.truncate(limit);
        }
        Ok(ScanOutcome {
            rows,
            evidence: PushdownEvidence {
                blocks_total: report.blocks_total,
                blocks_decoded: report.blocks_decoded,
            },
            truncated,
        })
    }
}

impl std::fmt::Debug for ChunkedBackend<'_> {
    /// `dyn ColumnarStore` 不要求 `Debug`，故只打印可诊断的结构位。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChunkedBackend")
            .field("dataset_id", &self.dataset_id)
            .field("version", &self.version)
            .field("schema_id", &self.schema.schema_id)
            .field("schema_inferred", &self.schema_inferred)
            .field("target_block_rows", &self.target_block_rows)
            .field("path_prefix", &self.path_prefix)
            .field("files", &self.files.len())
            .field("rows_written", &self.rows_written)
            .finish_non_exhaustive()
    }
}

/// §7.3 把 `dataset_id` 定成 `String`，而 `storage` 用类型化的 [`DatasetId`]。
/// 这里显式转换而不是改字段类型，同时避开为外部类型添 inherent impl（违反孤儿规则）。
fn dataset_spec_id(dataset_id: &DatasetId) -> String {
    dataset_id.to_string()
}

impl DataBatch {
    /// 以 `storage` 的类型化数据集标识填充 `dataset_id`（§7.3 字段是 `String`）。
    pub fn with_dataset(mut self, dataset_id: &DatasetId) -> Self {
        self.dataset_id = dataset_spec_id(dataset_id);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_storage::FieldValue;

    fn base_fields() -> Vec<SchemaField> {
        vec![
            SchemaField::required("id", ColumnType::Utf8),
            SchemaField::required("event_time", ColumnType::TimestampMillis)
                .with_unit("ms")
                .with_semantic("事件发生的墙钟时刻"),
            SchemaField::optional("pause", ColumnType::DurationNanos).with_unit("ns"),
            SchemaField::optional("kind", ColumnType::Utf8)
                .with_enum_values(vec!["MINOR".to_string(), "MAJOR".to_string()]),
        ]
    }

    fn schema(version: u32, fields: Vec<SchemaField>) -> TableSchema {
        TableSchema::new("event.v1", "event", version, fields).unwrap()
    }

    #[test]
    fn fingerprint_is_independent_of_field_order() {
        let a = schema(1, base_fields());
        let mut shuffled = base_fields();
        shuffled.reverse();
        let b = schema(1, shuffled);
        assert_eq!(
            a.fingerprint(),
            b.fingerprint(),
            "§7.4：Schema 演进不得依赖隐式字段顺序"
        );
    }

    #[test]
    fn unit_change_moves_the_fingerprint_and_demands_a_bump() {
        let before = schema(1, base_fields());
        // §7.5 末句：把 ns 改成 ms 必须升语义版本
        let mut changed = base_fields();
        changed[2].ty = ColumnType::DurationMillis;
        changed[2].unit = Some("ms".to_string());
        let after = schema(1, changed);
        assert_ne!(before.fingerprint(), after.fingerprint());
        let evolution = TableSchema::evolve_from(&before, &after);
        assert!(evolution.requires_version_bump);
        assert!(evolution
            .changes
            .iter()
            .any(|change| change.label() == "UNIT_CHANGED"));
        let error = TableSchema::guard_evolution(&before, &after).unwrap_err();
        assert_eq!(error.code(), "SCHEMA_EVOLUTION_VIOLATION");
    }

    #[test]
    fn bumping_the_version_allows_the_same_change() {
        let before = schema(1, base_fields());
        let mut changed = base_fields();
        changed[2].ty = ColumnType::DurationMillis;
        changed[2].unit = Some("ms".to_string());
        let after = schema(2, changed);
        let evolution = TableSchema::guard_evolution(&before, &after).unwrap();
        assert!(!evolution.backward_compatible, "单位变更对旧文件不兼容");
    }

    #[test]
    fn adding_optional_field_and_enum_value_are_compatible() {
        let before = schema(1, base_fields());
        let mut fields = base_fields();
        fields.push(SchemaField::optional("note", ColumnType::Utf8));
        fields[3].enum_values = Some(vec![
            "MINOR".to_string(),
            "MAJOR".to_string(),
            "FULL".to_string(),
        ]);
        let after = schema(1, fields);
        let evolution = TableSchema::guard_evolution(&before, &after).unwrap();
        assert!(
            evolution.backward_compatible,
            "§7.5：新增可选字段与新增兼容枚举值不要求升版本"
        );
        assert!(!evolution.requires_version_bump);
    }

    #[test]
    fn removing_field_or_making_it_required_demands_a_bump() {
        let before = schema(1, base_fields());
        let mut narrowed = base_fields();
        narrowed.remove(2);
        let after = schema(1, narrowed.clone());
        assert!(
            TableSchema::guard_evolution(&before, &after).is_err(),
            "§7.5：字段删除必须升版本"
        );
        let mut stricter = base_fields();
        stricter[2].nullable = false;
        let after = schema(1, stricter);
        assert!(TableSchema::guard_evolution(&before, &after).is_err());
    }

    #[test]
    fn deprecation_is_a_compatible_change() {
        let before = schema(1, base_fields());
        let mut fields = base_fields();
        fields[2].deprecated = true;
        let after = schema(1, fields);
        let evolution = TableSchema::guard_evolution(&before, &after).unwrap();
        assert!(evolution.backward_compatible);
        assert!(evolution
            .changes
            .iter()
            .any(|change| change.label() == "DEPRECATION"));
    }

    #[test]
    fn duplicate_field_name_is_refused() {
        let mut fields = base_fields();
        fields.push(SchemaField::optional("id", ColumnType::Utf8));
        let error = TableSchema::new("event.v1", "event", 1, fields).unwrap_err();
        assert!(matches!(error, BackendFailure::Rejected(text) if text.contains("重复")));
    }

    #[test]
    fn unimplemented_arrow_backend_refuses_every_entry_point() {
        let mut backend = ArrowBackend::new();
        let availability = backend.availability();
        assert_eq!(availability.label(), "NOT_COMPARABLE");
        assert!(!availability.is_available());
        assert!(!BackendKind::Arrow.implemented_in_p2());
        let mut batch = DataBatch::from_rows(
            "ds-1",
            "b-1",
            &schema(1, base_fields()),
            "src-1",
            vec![row(0)],
        );
        let write_error = backend
            .write(&mut batch, Timestamp::now())
            .expect_err("未实装后端不得接受写入");
        let finish_error = backend
            .finish()
            .expect_err("未实装后端不得返回空清单冒充成功");
        let scan_error = backend
            .scan(&ScanPlan::default())
            .expect_err("未实装后端不得返回空结果冒充扫完");
        for error in [write_error, finish_error, scan_error] {
            assert_eq!(
                error.code(),
                "BACKEND_UNAVAILABLE",
                "未实装后端不得静默成功（§7.1/ADR-004）"
            );
            assert!(error.to_string().contains("JPA-ADR-004"));
        }
        assert_eq!(batch.commit, BatchCommit::Pending, "失败的写入不能改状态");
    }

    #[test]
    fn batch_time_range_and_consistency_are_derived_not_claimed() {
        let table = schema(1, base_fields());
        let rows = vec![row(10), row(20), row(30)];
        let batch = DataBatch::from_rows("ds-1", "b-1", &table, "src-1", rows);
        assert_eq!(batch.record_count, 3);
        assert_eq!(batch.time_range(), Some((10, 30)));
        assert!(batch.is_consistent());
        assert_eq!(batch.commit, BatchCommit::Pending);
        assert!(batch.file_location.is_none());
        // 手工谎报行数必须被 is_consistent 抓住
        let mut lying = batch.clone();
        lying.record_count = 99;
        assert!(!lying.is_consistent());
        // 上下界颠倒也算「无有效范围」
        let mut inverted = batch;
        inverted.min_timestamp = Some(30);
        inverted.max_timestamp = Some(10);
        assert_eq!(inverted.time_range(), None);
    }

    #[test]
    fn type_change_classification() {
        assert_eq!(
            ColumnType::Int32.change_from(ColumnType::Int32),
            TypeChange::Identical
        );
        assert_eq!(
            ColumnType::Int64.change_from(ColumnType::Int32),
            TypeChange::Widening
        );
        assert!(ColumnType::TimestampNanos
            .change_from(ColumnType::TimestampMillis)
            .requires_version_bump());
        assert!(matches!(
            ColumnType::Utf8.change_from(ColumnType::Int64),
            TypeChange::Incompatible
        ));
    }

    fn row(value: i64) -> EntityRow {
        let mut row = EntityRow::new("event", format!("e{value}"));
        row.set("event_time", FieldValue::Integer(value));
        row.set("kind", FieldValue::Text("MINOR".to_string()));
        row
    }
}
