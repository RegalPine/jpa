//! 存储层错误（JPA-07-005 §23、JPA-07-001 §12 错误体系）。
//!
//! 本层不定义新的错误码体系：一切对外错误都以 [`JpaError`] 呈现，`ErrorKind`
//! 复用 kernel 的 11 类。这里只补充**存储层特有的结构化上下文**，让上层能区分
//! 「SQLite 坏了」与「raw 被改了」——后者的处置完全不同（前者可重试，后者必须
//! 把 Dataset 标为 `CORRUPTED` 并停止分析，JPA-07-005 §17.3）。

use std::fmt;

use jpa_kernel::{ErrorKind, ExitCode, JpaError, JpaResult};

/// 本实现可读写的最高 `schema_version`（与 `sqlite::migration` 的
/// `SUPPORTED_SCHEMA_VERSION` 同源，两者不等会在那一侧的单测里失败，而不是在
/// 运行时给出混乱的上界）。
///
/// v3（P9 Stage 1，**D-315**）：Agent/Skill 六表（06-003 §13.2）。
pub const SUPPORTED_SCHEMA_VERSION: i64 = 3;

/// 完整性校验失败的对象类别（JPA-07-005 §17.1 八类校验机制的失败归类）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IntegrityTarget {
    /// 原始文件 Hash
    FileHash,
    /// 批次 Hash
    BatchHash,
    /// Manifest 内容
    Manifest,
    /// 记录数对账
    RecordCount,
    /// Schema 一致性
    Schema,
    /// 时间范围合法性
    TimeRange,
    /// 引用完整性（外键/证据链）
    Reference,
    /// 数据集版本
    DatasetVersion,
}

impl IntegrityTarget {
    /// 全部八类（与 JPA-07-005 §17.1 逐条对齐，基数由 `tests/schema_surface.rs` 锁定）。
    pub const ALL: [IntegrityTarget; 8] = [
        IntegrityTarget::FileHash,
        IntegrityTarget::BatchHash,
        IntegrityTarget::Manifest,
        IntegrityTarget::RecordCount,
        IntegrityTarget::Schema,
        IntegrityTarget::TimeRange,
        IntegrityTarget::Reference,
        IntegrityTarget::DatasetVersion,
    ];

    /// 校验项名称，写入审计与诊断字段。
    pub const fn label(self) -> &'static str {
        match self {
            IntegrityTarget::FileHash => "file_hash",
            IntegrityTarget::BatchHash => "batch_hash",
            IntegrityTarget::Manifest => "manifest",
            IntegrityTarget::RecordCount => "record_count",
            IntegrityTarget::Schema => "schema",
            IntegrityTarget::TimeRange => "time_range",
            IntegrityTarget::Reference => "reference",
            IntegrityTarget::DatasetVersion => "dataset_version",
        }
    }

    /// 该失败是否必须把 Dataset 标记为损坏（§17.3「禁止将损坏数据当成完整数据分析」）。
    ///
    /// 引用完整性与时间范围属「可修复的元数据问题」，其余五项涉及数据本体，一旦
    /// 不符就无法靠重建索引挽回。
    pub const fn corrupts_dataset(self) -> bool {
        !matches!(
            self,
            IntegrityTarget::Reference | IntegrityTarget::TimeRange | IntegrityTarget::Schema
        )
    }
}

impl fmt::Display for IntegrityTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// 存储层失败的具体原因。
///
/// 之所以是枚举而不是若干布尔位：上层（`query` 的 `Limited`、`application` 的
/// doctor 检查）需要按原因选择「重试 / 降级 / 中止」，而不能靠解析错误文本。
#[derive(Debug, Clone)]
pub enum StorageFailure {
    /// 底层数据库返回错误
    Database(String),
    /// 文件系统操作失败
    Io(String),
    /// 完整性校验不通过（携带校验项与对象标识）
    Integrity(IntegrityTarget, String),
    /// Schema 版本不受支持（当前版本, 支持范围上界）
    SchemaVersion(i64, i64),
    /// 迁移失败（携带第几步）
    Migration(u32, String),
    /// 批次处于无法自动判定的中间态（§11.5 异常恢复）
    IndeterminateBatch(String),
    /// Raw 对象不可变约束被触碰（覆写尝试）
    ImmutableReject(String),
    /// 资源预算不足（磁盘水位 / 句柄 / 内存）
    ResourceExhausted(String),
    /// 实体不存在
    NotFound(String),
    /// 并发冲突（同一幂等键的不同内容）
    Conflict(String),
    /// 该后端不支持此能力（例如内存库没有文件层、未启用的存储轴）
    Unsupported(String),
    /// 安全/可靠性策略拒绝（例如 `synchronous=OFF` 不得承载元数据，§5.2）
    Policy(String),
    /// 状态机不允许的跳转
    IllegalTransition {
        /// 跳转发起方状态
        from: String,
        /// 期望目标状态
        to: String,
    },
}

impl StorageFailure {
    /// 映射到 kernel 错误类别（JPA-07-001 §12）。
    ///
    /// kernel 只有 11 类，存储层的细分靠退出码与诊断字段拉开：
    /// 「对象不存在」与「幂等冲突」都属输入问题，但前者退 4、后者退 1。
    pub const fn kind(&self) -> ErrorKind {
        match self {
            StorageFailure::Database(_) | StorageFailure::Migration(_, _) => {
                ErrorKind::StorageFailure
            }
            StorageFailure::Io(_) => ErrorKind::StorageFailure,
            StorageFailure::Integrity(_, _) => ErrorKind::CorruptedData,
            StorageFailure::SchemaVersion(_, _) => ErrorKind::UnsupportedVersion,
            StorageFailure::IndeterminateBatch(_) => ErrorKind::StorageFailure,
            StorageFailure::ImmutableReject(_) => ErrorKind::PermissionDenied,
            StorageFailure::ResourceExhausted(_) => ErrorKind::ResourceExhausted,
            StorageFailure::NotFound(_) => ErrorKind::InvalidInput,
            StorageFailure::Conflict(_) => ErrorKind::InvalidInput,
            StorageFailure::Unsupported(_) => ErrorKind::UnsupportedFormat,
            StorageFailure::Policy(_) => ErrorKind::PermissionDenied,
            StorageFailure::IllegalTransition { .. } => ErrorKind::InternalFailure,
        }
    }

    /// 该失败默认占用的退出码（JPA-06-002 §9）。
    pub const fn exit_code(&self) -> Option<ExitCode> {
        match self {
            StorageFailure::NotFound(_) => Some(ExitCode::TargetNotFound),
            StorageFailure::Unsupported(_) => Some(ExitCode::CapabilityUnsupported),
            StorageFailure::ImmutableReject(_) => Some(ExitCode::StorageFailure),
            StorageFailure::IllegalTransition { .. } => Some(ExitCode::UnknownState),
            // 其余取 ErrorKind 的默认码，不覆盖
            _ => None,
        }
    }

    /// 是否值得自动重试。
    ///
    /// 只有瞬时的数据库/IO 竞争可重试；完整性与不可变违例重试只会重复破坏。
    pub const fn is_retryable(&self) -> bool {
        matches!(self, StorageFailure::Database(_) | StorageFailure::Io(_))
    }

    /// 转成本层错误并记录操作名。
    ///
    /// 存储层内部一律用它：`StorageError` 带 `operation` 字段，最终由
    /// [`StorageError::into_error`] 落到 kernel 统一错误上，日志的
    /// `operation` 字段（JPA-07-001 §13.2）因此不需要每个返回点手写。
    pub fn into_storage(self, operation: &str) -> StorageError {
        StorageError::from(self).with_operation(operation)
    }

    /// 一行人类可读摘要（不含底层原文，路径类信息已由 kernel 脱敏）。
    ///
    /// `Display` 与 `into_error` 共用同一措辞，避免「日志里一套、错误对象里一套」。
    pub fn summary(&self) -> String {
        match self {
            StorageFailure::Unsupported(what) => {
                format!("该存储后端不支持的能力: {what}")
            }
            StorageFailure::Policy(rule) => format!("存储策略拒绝: {rule}"),
            StorageFailure::Database(msg) => format!("数据库操作失败: {msg}"),
            StorageFailure::Io(msg) => format!("文件操作失败: {msg}"),
            StorageFailure::Integrity(target, object) => {
                format!("完整性校验失败（{}）: {object}", target.label())
            }
            StorageFailure::SchemaVersion(found, supported) => {
                format!("schema 版本 {found} 超出本实现支持上界 {supported}")
            }
            StorageFailure::Migration(step, msg) => {
                format!("迁移第 {step} 步失败: {msg}（已回滚）")
            }
            StorageFailure::IndeterminateBatch(id) => {
                format!("批次 {id} 处于中间态，需人工或恢复流程判定")
            }
            StorageFailure::ImmutableReject(object) => {
                format!("拒绝改写不可变对象: {object}")
            }
            StorageFailure::ResourceExhausted(msg) => format!("存储资源预算不足: {msg}"),
            StorageFailure::NotFound(object) => format!("对象不存在: {object}"),
            StorageFailure::Conflict(msg) => format!("幂等冲突: {msg}"),
            StorageFailure::IllegalTransition { from, to } => {
                format!("非法状态跳转: {from} → {to}")
            }
        }
    }

    /// 转成统一错误。`operation` 由调用点给出，便于日志与审计定位。
    pub fn into_error(self, operation: &str) -> JpaError {
        let summary = self.summary();
        let error = JpaError::with_kind(self.kind(), summary).with_operation(operation);
        let error = match self.exit_code() {
            Some(code) => error.with_exit_code(code),
            None => error,
        };
        // 不可变违例与完整性失败必须能指名道姓，否则用户无法定位是哪个文件/批次
        match self {
            StorageFailure::ImmutableReject(object) => error.with_diagnostic("object", object),
            StorageFailure::Integrity(target, object) => error
                .with_diagnostic("check", target.label())
                .with_diagnostic("object", object),
            StorageFailure::Migration(step, _) => {
                error.with_diagnostic("migration_step", step.to_string())
            }
            _ => error,
        }
    }
}

/// 存储层统一 Result 别名。
pub type StorageResult<T> = Result<T, StorageError>;

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.summary())
    }
}

/// 携带来源的存储错误。
#[derive(Debug, Clone)]
pub struct StorageError {
    /// 具体失败原因
    pub failure: StorageFailure,
    /// 底层原因文本（rusqlite / io::Error 的 Display，已脱敏）
    pub source: Option<String>,
    /// 发生中的操作（由入口填充，JPA-07-001 §13.2 的 operation 字段）
    pub operation: Option<String>,
}

impl StorageError {
    /// 由失败原因构造。
    pub fn new(failure: StorageFailure) -> Self {
        Self {
            failure,
            source: None,
            operation: None,
        }
    }

    /// 记录发生操作（仅用于日志上下文，不改变分类）。
    pub fn with_operation(mut self, operation: &str) -> Self {
        self.operation = Some(jpa_kernel::sanitize_diagnostic_value(operation));
        self
    }

    /// 附带底层原因。
    pub fn with_source(mut self, source: impl fmt::Display) -> Self {
        self.source = Some(jpa_kernel::sanitize_diagnostic_value(&source.to_string()));
        self
    }

    /// 错误类别。
    pub const fn kind(&self) -> ErrorKind {
        self.failure.kind()
    }

    /// 一行摘要（含底层原因，不含调用栈）。
    ///
    /// doctor 与 `--json` 输出需要的是「可直接展示的一行」，而不是把
    /// `Debug` 结构体射出来；路径脱敏已由 [`jpa_kernel::sanitize_diagnostic_value`] 处理。
    pub fn summary(&self) -> String {
        match &self.source {
            Some(cause) => format!("{}（原因: {cause}）", self.failure.summary()),
            None => self.failure.summary(),
        }
    }

    /// 是否可重试。
    pub const fn is_retryable(&self) -> bool {
        self.failure.is_retryable()
    }

    /// 升级为统一错误。
    pub fn into_error(self, operation: &str) -> JpaError {
        match self.source {
            Some(cause) => self
                .failure
                .into_error(operation)
                .with_diagnostic("underlying", cause),
            None => self.failure.into_error(operation),
        }
    }
}

impl From<jpa_kernel::JpaError> for StorageError {
    fn from(error: JpaError) -> Self {
        // 已经是统一错误的（例如上层传入的 ID 解析失败）原样保留语义
        let failure = match error.kind() {
            ErrorKind::InvalidInput => StorageFailure::Database(error.summary().to_string()),
            ErrorKind::UnsupportedVersion => {
                StorageFailure::SchemaVersion(-1, SUPPORTED_SCHEMA_VERSION)
            }
            ErrorKind::ResourceExhausted => {
                StorageFailure::ResourceExhausted(error.summary().to_string())
            }
            ErrorKind::CorruptedData => {
                StorageFailure::Integrity(IntegrityTarget::Schema, error.summary().to_string())
            }
            ErrorKind::PermissionDenied => {
                StorageFailure::ImmutableReject(error.summary().to_string())
            }
            _ => StorageFailure::Database(error.summary().to_string()),
        };
        Self {
            failure,
            source: None,
            operation: None,
        }
    }
}

/// 让 `Err(StorageFailure::…)` 在返回 [`StorageResult`] 的函数里直接可用。
///
/// 存储层绝大多数失败是「本层自己判出来的」（状态机越界、指纹不符、覆写拒绝），
/// 没有这条转换会让每个判断点多写一层包装，反而诱导调用方用字符串错误码偷懒。
impl From<StorageFailure> for StorageError {
    fn from(failure: StorageFailure) -> Self {
        Self {
            failure,
            source: None,
            operation: None,
        }
    }
}

impl From<rusqlite::Error> for StorageError {
    fn from(error: rusqlite::Error) -> Self {
        let failure = match &error {
            rusqlite::Error::SqliteFailure(code, detail) => {
                // SQLITE_BUSY(5) / SQLITE_LOCKED(6) 属并发竞争，可重试；其余按数据库故障
                let detail = detail.clone().unwrap_or_else(|| code.to_string());
                if matches!(code.extended_code, 5 | 6) {
                    StorageFailure::Database(format!("并发冲突: {detail}"))
                } else {
                    StorageFailure::Database(format!("[{}] {detail}", code.extended_code))
                }
            }
            other => StorageFailure::Database(other.to_string()),
        };
        Self {
            failure,
            source: Some(jpa_kernel::sanitize_diagnostic_value(&error.to_string())),
            operation: None,
        }
    }
}

impl From<std::io::Error> for StorageError {
    fn from(error: std::io::Error) -> Self {
        let failure = if error.kind() == std::io::ErrorKind::NotFound {
            StorageFailure::NotFound(error.to_string())
        } else {
            StorageFailure::Io(error.to_string())
        };
        Self {
            failure,
            source: Some(jpa_kernel::sanitize_diagnostic_value(&error.to_string())),
            operation: None,
        }
    }
}

/// 让 `?` 能把 [`JpaResult`] 直接接进存储层。
pub fn expect_ok<T>(result: JpaResult<T>, operation: &str) -> StorageResult<T> {
    result.map_err(|error| StorageError::from(error).with_operation(operation))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integrity_targets_cover_all_eight_checks() {
        // §17.1 列举八类校验机制，逐类必须有对应值
        assert_eq!(IntegrityTarget::ALL.len(), 8);
        let mut labels: Vec<&str> = IntegrityTarget::ALL.iter().map(|t| t.label()).collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), 8, "校验项名称重复");
        let corrupting = IntegrityTarget::ALL
            .iter()
            .filter(|t| t.corrupts_dataset())
            .count();
        assert_eq!(corrupting, 5, "五项数据本体校验必须导致损坏标记");
    }

    #[test]
    fn failures_map_to_distinct_kinds_and_retryability() {
        assert!(StorageFailure::Database("busy".into()).is_retryable());
        assert!(!StorageFailure::ImmutableReject("raw/a".into()).is_retryable());
        assert!(!StorageFailure::Integrity(IntegrityTarget::FileHash, "x".into()).is_retryable());
        let error = StorageFailure::SchemaVersion(9, 1).into_error("migrate");
        assert_eq!(error.kind(), ErrorKind::UnsupportedVersion);
        let error = StorageFailure::IllegalTransition {
            from: "READY".into(),
            to: "INGESTING".into(),
        }
        .into_error("transition");
        assert_eq!(error.kind(), ErrorKind::InternalFailure);
    }

    #[test]
    fn io_error_not_found_is_distinguishable() {
        let error = StorageError::from(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no such file",
        ));
        assert!(matches!(error.failure, StorageFailure::NotFound(_)));
        // 分类必须落到 kernel 真实存在的 11 类之内
        assert_eq!(
            StorageFailure::NotFound("x".into()).kind(),
            ErrorKind::InvalidInput
        );
        assert!(matches!(
            StorageFailure::NotFound("x".into()).exit_code(),
            Some(ExitCode::TargetNotFound)
        ));
        assert!(matches!(
            StorageFailure::IllegalTransition {
                from: "A".into(),
                to: "B".into()
            }
            .exit_code(),
            Some(ExitCode::UnknownState)
        ));
    }
}
