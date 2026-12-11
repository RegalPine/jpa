//! 解析器错误与解析问题（JPA-07-004 §15.2/§15.3/§18）。
//!
//! 这里刻意区分两种「不对」：
//!
//! - [`ParserError`]：**流程**失败，解析器无法继续或结果不可交付（§18.1）。
//! - [`ParseIssue`]：**数据**有问题但流程可继续，随记录一起下发使下游可见
//!   （§15.2、§18.3 的「部分成功」正是靠它而不是靠 panic）。
//!
//! 二者不可互相顶替：把 issue 升级成 error 会让一个损坏事件毁掉整份记录；
//! 把 error 降级成 issue 则会让「解析器压根不认识这个格式」看起来像成功。

use jpa_kernel::{ErrorKind, JpaError};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::ir::SourceReference;

/// 问题严重度（JPA-07-004 §15.2，4 值）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum IssueSeverity {
    /// 仅供说明，不影响可用性
    Info,
    /// 有信息缺失或不确定性，结果仍可用
    Warning,
    /// 该记录不可用，但任务可继续
    Error,
    /// 输入整体不可信，任务必须终止
    Fatal,
}

impl IssueSeverity {
    /// 全部取值，由轻到重。
    pub const ALL: [IssueSeverity; 4] = [
        IssueSeverity::Info,
        IssueSeverity::Warning,
        IssueSeverity::Error,
        IssueSeverity::Fatal,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            IssueSeverity::Info => "INFO",
            IssueSeverity::Warning => "WARNING",
            IssueSeverity::Error => "ERROR",
            IssueSeverity::Fatal => "FATAL",
        }
    }

    /// 是否阻断交付：`ERROR` 及以上记录不得计入「成功」。
    pub const fn is_blocking(self) -> bool {
        matches!(self, IssueSeverity::Error | IssueSeverity::Fatal)
    }
}

/// §15.3 列出的常见问题码，逐个固化为常量。
///
/// 用常量而不是自由字符串：问题码是「哪种数据坏了」的唯一可枚举口径，
/// 散落的字符串会让质量框架（WP-P2-012）无法按码归类。
pub mod issue_codes {
    /// 文件在预期结束前截断
    pub const FILE_TRUNCATED: &str = "FILE_TRUNCATED";
    /// 文件头非法
    pub const INVALID_HEADER: &str = "INVALID_HEADER";
    /// 版本不受支持
    pub const UNSUPPORTED_VERSION: &str = "UNSUPPORTED_VERSION";
    /// 记录长度非法
    pub const INVALID_RECORD_LENGTH: &str = "INVALID_RECORD_LENGTH";
    /// 未知记录类型
    pub const UNKNOWN_RECORD_TYPE: &str = "UNKNOWN_RECORD_TYPE";
    /// 时间戳非法
    pub const INVALID_TIMESTAMP: &str = "INVALID_TIMESTAMP";
    /// 引用无法解析
    pub const INVALID_REFERENCE: &str = "INVALID_REFERENCE";
    /// 重复记录
    pub const DUPLICATE_RECORD: &str = "DUPLICATE_RECORD";
    /// 必填字段缺失
    pub const MISSING_REQUIRED_FIELD: &str = "MISSING_REQUIRED_FIELD";
    /// 编码非法
    pub const INVALID_ENCODING: &str = "INVALID_ENCODING";
    /// 校验和不匹配
    pub const CHECKSUM_MISMATCH: &str = "CHECKSUM_MISMATCH";
    /// 超出资源限制
    pub const RESOURCE_LIMIT_EXCEEDED: &str = "RESOURCE_LIMIT_EXCEEDED";
    /// 栈不完整
    pub const PARTIAL_STACK: &str = "PARTIAL_STACK";
    /// 语义未知的字段
    pub const UNKNOWN_SEMANTIC_FIELD: &str = "UNKNOWN_SEMANTIC_FIELD";

    /// 全部问题码（§15.3 共 14 项）。
    pub const ALL: [&str; 14] = [
        FILE_TRUNCATED,
        INVALID_HEADER,
        UNSUPPORTED_VERSION,
        INVALID_RECORD_LENGTH,
        UNKNOWN_RECORD_TYPE,
        INVALID_TIMESTAMP,
        INVALID_REFERENCE,
        DUPLICATE_RECORD,
        MISSING_REQUIRED_FIELD,
        INVALID_ENCODING,
        CHECKSUM_MISMATCH,
        RESOURCE_LIMIT_EXCEEDED,
        PARTIAL_STACK,
        UNKNOWN_SEMANTIC_FIELD,
    ];
}

/// 解析问题（JPA-07-004 §15.2）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParseIssue {
    /// 问题标识（同一批内唯一，供报告与去重使用）
    pub issue_id: String,
    /// 严重度
    pub severity: IssueSeverity,
    /// 问题码，取值见 [`issue_codes`]
    pub code: String,
    /// 人类可读说明；不得包含敏感原文（JPA-07-001 §13.2）
    pub message: String,
    /// 问题所在位置（能定位就必须定位）
    pub source: Option<SourceReference>,
    /// 是否可恢复（§18.2「提供可恢复标记」）
    pub recoverable: bool,
}

impl ParseIssue {
    /// 构造一条问题。
    pub fn new(
        severity: IssueSeverity,
        code: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            issue_id: format!("iss-{}", jpa_kernel::Uuid::now_v7()),
            severity,
            code: code.into(),
            message: message.into(),
            source: None,
            // 默认不可恢复：把「乐观地认为能续」留给调用方显式声明
            recoverable: false,
        }
    }

    /// `INFO` 级快捷构造（仅说明，不影响可用性）。
    ///
    /// [`IssueSeverity::Info`] 一直缺少快捷入口，导致解析器只能写全 `new(Info, ..)`
    /// 或直接误用 `warning`。死锁证据范围、载体线程不得外推这类「须知」属于
    /// Info 而不是 Warning：数据本身是完整的，只是结论边界需要说明。
    pub fn info(code: impl Into<String>, message: impl Into<String>) -> Self {
        let mut issue = Self::new(IssueSeverity::Info, code, message);
        issue.recoverable = true;
        issue
    }

    /// `WARNING` 级快捷构造（可恢复）。
    pub fn warning(code: impl Into<String>, message: impl Into<String>) -> Self {
        let mut issue = Self::new(IssueSeverity::Warning, code, message);
        issue.recoverable = true;
        issue
    }

    /// `ERROR` 级快捷构造（该记录不可用）。
    pub fn error(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(IssueSeverity::Error, code, message)
    }

    /// `FATAL` 级快捷构造（任务必须终止）。
    pub fn fatal(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(IssueSeverity::Fatal, code, message)
    }

    /// 附上来源定位。
    pub fn at(mut self, source: SourceReference) -> Self {
        self.source = Some(source);
        self
    }

    /// 标记为可恢复。
    pub fn recoverable(mut self, yes: bool) -> Self {
        self.recoverable = yes;
        self
    }
}

/// 解析器错误（JPA-07-004 §18.1，9 变体）。
#[derive(Debug, Error)]
pub enum ParserError {
    /// 底层 IO 错误（保留原始错误，§18.2 第 1 条）
    #[error("输入读写失败: {0}")]
    Io(#[from] std::io::Error),
    /// 输入不是该格式
    #[error("格式非法: {0}")]
    InvalidFormat(String),
    /// 格式版本不受支持
    #[error("版本不受支持: {0}")]
    UnsupportedVersion(String),
    /// 数据损坏
    #[error("数据损坏: {0}")]
    CorruptedData(String),
    /// 单条记录非法
    #[error("记录非法: {0}")]
    InvalidRecord(String),
    /// 超出资源限制（§17.3 防御性上限）
    #[error("超出资源限制: {0}")]
    ResourceLimitExceeded(String),
    /// 语义规范化失败
    #[error("规范化失败: {0}")]
    Normalization(String),
    /// 下游 Sink 失败
    #[error("写出失败: {0}")]
    Sink(String),
    /// 任务被取消
    #[error("已取消")]
    Cancelled,
}

impl ParserError {
    /// 输入文件打不开：保留原始错误类别与消息，但把路径脱敏后写进消息。
    ///
    /// §18.2 第 1 条要求「保留原始错误」，第 7 条要求「不泄露敏感数据」，
    /// 两者同时满足只能靠改写消息而不是丢弃错误：用原错误的 kind 重建一个。
    pub fn unreadable(path: &std::path::Path, error: &std::io::Error) -> Self {
        ParserError::Io(std::io::Error::new(
            error.kind(),
            format!(
                "输入不可读: {} ({error})",
                jpa_kernel::sanitize_diagnostic_value(&path.display().to_string())
            ),
        ))
    }

    /// 是否可恢复：可恢复意味着「换输入或重试」有意义，而不是「格式根本不对」。
    pub fn is_recoverable(&self) -> bool {
        matches!(
            self,
            ParserError::Io(_) | ParserError::Sink(_) | ParserError::CorruptedData(_)
        )
    }

    /// 错误分类标签（供日志与指标，§22.1）。
    pub fn code(&self) -> &'static str {
        match self {
            ParserError::Io(_) => "IO",
            ParserError::InvalidFormat(_) => "INVALID_FORMAT",
            ParserError::UnsupportedVersion(_) => "UNSUPPORTED_VERSION",
            ParserError::CorruptedData(_) => "CORRUPTED_DATA",
            ParserError::InvalidRecord(_) => "INVALID_RECORD",
            ParserError::ResourceLimitExceeded(_) => "RESOURCE_LIMIT_EXCEEDED",
            ParserError::Normalization(_) => "NORMALIZATION",
            ParserError::Sink(_) => "SINK",
            ParserError::Cancelled => "CANCELLED",
        }
    }

    /// 附上「文件偏移或记录编号」上下文（§18.2 第 3 条）。
    ///
    /// 不新增变体而是改写消息：错误分类必须保持 §18.1 的 9 值，
    /// 而定位信息属于描述而非类型。
    pub fn with_location(self, byte_offset: Option<u64>, record_index: Option<u64>) -> Self {
        let suffix = match (byte_offset, record_index) {
            (Some(offset), Some(index)) => format!("（字节偏移 {offset}，记录序号 {index}）"),
            (Some(offset), None) => format!("（字节偏移 {offset}）"),
            (None, Some(index)) => format!("（记录序号 {index}）"),
            (None, None) => String::new(),
        };
        if suffix.is_empty() {
            return self;
        }
        match self {
            ParserError::InvalidFormat(text) => ParserError::InvalidFormat(text + &suffix),
            ParserError::CorruptedData(text) => ParserError::CorruptedData(text + &suffix),
            ParserError::InvalidRecord(text) => ParserError::InvalidRecord(text + &suffix),
            other => other,
        }
    }
}

// §18.2 第 7 条「不在错误信息中泄露敏感数据」：路径可能含用户名，统一在映射到
// 项目错误体系时用 kernel 的脱敏口径处理诊断值，摘要本身由解析器负责不含原文。
impl From<ParserError> for JpaError {
    fn from(error: ParserError) -> Self {
        let summary = error.to_string();
        let base = match &error {
            ParserError::Io(_) => JpaError::internal_failure(summary),
            ParserError::InvalidFormat(_) => JpaError::unsupported_format(summary),
            ParserError::UnsupportedVersion(_) => JpaError::unsupported_version(summary),
            ParserError::CorruptedData(_) | ParserError::InvalidRecord(_) => {
                JpaError::corrupted_data(summary)
            }
            ParserError::ResourceLimitExceeded(_) => JpaError::resource_exhausted(summary),
            ParserError::Normalization(_) => JpaError::analysis_failure(summary),
            ParserError::Sink(_) => JpaError::storage_failure(summary),
            ParserError::Cancelled => JpaError::cancelled(summary),
        };
        base.with_operation("parse")
            .with_module("data-format")
            .with_diagnostic("parser_error_code", error.code())
            .with_cause(error)
    }
}

/// 解析结果别名。
pub type ParserResult<T> = Result<T, ParserError>;

/// 把 [`ParserError`] 映射到 kernel 的 [`ErrorKind`]（供只关心分类的调用方）。
pub fn error_kind_of(error: &ParserError) -> ErrorKind {
    match error {
        ParserError::InvalidFormat(_) => ErrorKind::UnsupportedFormat,
        ParserError::UnsupportedVersion(_) => ErrorKind::UnsupportedVersion,
        ParserError::CorruptedData(_) | ParserError::InvalidRecord(_) => ErrorKind::CorruptedData,
        ParserError::ResourceLimitExceeded(_) => ErrorKind::ResourceExhausted,
        ParserError::Normalization(_) => ErrorKind::AnalysisFailure,
        ParserError::Sink(_) => ErrorKind::StorageFailure,
        ParserError::Cancelled => ErrorKind::Cancelled,
        ParserError::Io(_) => ErrorKind::InternalFailure,
    }
}

/// 打开输入文件失败时的统一构造：路径进诊断位（脱敏），摘要不含绝对路径。
pub fn input_unreadable(path: &std::path::Path, error: &std::io::Error) -> JpaError {
    JpaError::from(ParserError::unreadable(path, error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn severity_has_four_values_and_orders_light_to_heavy() {
        assert_eq!(IssueSeverity::ALL.len(), 4);
        assert!(IssueSeverity::Fatal > IssueSeverity::Error);
        assert!(IssueSeverity::Error.is_blocking());
        assert!(!IssueSeverity::Warning.is_blocking(), "警告不得阻断交付");
    }

    #[test]
    fn issue_codes_cover_the_fourteen_spec_entries() {
        assert_eq!(issue_codes::ALL.len(), 14);
        for code in issue_codes::ALL {
            assert_eq!(code.to_uppercase(), code, "问题码必须是大写下划线形态");
            assert!(code.is_ascii(), "问题码不得含非 ASCII: {code}");
        }
    }

    #[test]
    fn location_context_is_appended_only_to_positionable_variants() {
        let error =
            ParserError::CorruptedData("长度越界".to_string()).with_location(Some(4096), Some(7));
        assert!(
            matches!(error, ParserError::CorruptedData(text) if text.contains("4096") && text.contains('7'))
        );
        // 取消没有「位置」概念，塑进去只会产出误导性的日志
        let cancelled = ParserError::Cancelled.with_location(Some(1), Some(2));
        assert!(matches!(cancelled, ParserError::Cancelled));
    }

    #[test]
    fn unreadable_sanitizes_path_but_keeps_io_kind() {
        let error = std::io::Error::new(std::io::ErrorKind::NotFound, "No such file");
        let mapped =
            ParserError::unreadable(std::path::Path::new("/Users/vip/secret/x.jfr"), &error);
        match &mapped {
            ParserError::Io(inner) => {
                assert_eq!(inner.kind(), std::io::ErrorKind::NotFound);
                let text = inner.to_string();
                assert!(!text.contains("vip"), "用户名必须被替换");
                assert!(
                    text.contains("/Users/<user>"),
                    "屏蔽后仍保留路径形态: {text}"
                );
            }
            other => panic!("应当仍是 IO 分类: {other}"),
        }
        assert_eq!(error_kind_of(&mapped), ErrorKind::InternalFailure);
    }

    #[test]
    fn error_mapping_keeps_classification() {
        assert_eq!(
            error_kind_of(&ParserError::UnsupportedVersion("3.0".into())),
            ErrorKind::UnsupportedVersion
        );
        assert_eq!(error_kind_of(&ParserError::Cancelled), ErrorKind::Cancelled);
        let mapped = JpaError::from(ParserError::InvalidFormat("不是 JFR".into()));
        // `kind()` 是错误分类，`error_code_label()` 是退出码标签——两者不同轴，
        // 搞混会让调用方拿 exit code 去判格式问题。
        assert_eq!(mapped.kind().label(), "UNSUPPORTED_FORMAT");
        assert_eq!(mapped.error_code_label(), "PARSE_FAILURE");
        assert_eq!(mapped.summary(), "格式非法: 不是 JFR");
        assert_eq!(
            JpaError::from(ParserError::Cancelled).kind(),
            ErrorKind::Cancelled
        );
        assert_eq!(
            JpaError::from(ParserError::UnsupportedVersion("3.0".into())).kind(),
            ErrorKind::UnsupportedVersion
        );
        assert_eq!(
            JpaError::from(ParserError::ResourceLimitExceeded("超限".into())).kind(),
            ErrorKind::ResourceExhausted
        );
    }
}
