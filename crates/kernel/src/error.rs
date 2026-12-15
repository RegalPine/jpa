//! 统一错误体系与退出码映射（JPA-09-003 §9.1/§9.2/§9.3、JPA-06-002 §23.1）。
//!
//! 设计要点：
//! - [`ErrorKind`] 11 值锁定，新增分类必须先改规范再改代码；
//! - [`ErrorContext`] 只允许 §9.2 的六个要素，并且**禁止携带完整命令行与环境变量**
//!   （JPA-02-002 §21.2），由 [`is_forbidden_diagnostic_key`] 与
//!   [`sanitize_diagnostic_value`] 在写入时强制执行；
//! - [`ExitCode`] 覆盖 JPA-06-002 §23.1 的 0..=18 共 19 个码值，每个码值有且仅有一个归属；
//! - [`PartialResult`] 表达 §9.3 的部分成功五要素，使「有损结果」不会被当成完整结果。
//!
//! 实现差异（登记入 JPA-P1 交付物清单）：`JpaError` 在 §9 列出的
//! `kind/code/context/source/partial` 之外增加 `summary` 字段，用于承载人读消息；
//! 若不保留该字段，错误消息只能塞进 `diagnostics`，会破坏 §9.2 的要素定义。

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::id::{DataSourceId, TaskId};
use crate::paging::U64Range;

/// 错误类别（JPA-09-003 §9.1，11 值）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorKind {
    /// 输入非法（参数、路径、表达式）
    InvalidInput,
    /// 格式不支持
    UnsupportedFormat,
    /// 版本不支持
    UnsupportedVersion,
    /// 数据损坏
    CorruptedData,
    /// 权限不足
    PermissionDenied,
    /// 资源耗尽
    ResourceExhausted,
    /// 超时
    Timeout,
    /// 已取消
    Cancelled,
    /// 存储故障
    StorageFailure,
    /// 分析失败
    AnalysisFailure,
    /// 内部故障
    InternalFailure,
}

impl ErrorKind {
    /// 全部类别。
    pub const ALL: [ErrorKind; 11] = [
        ErrorKind::InvalidInput,
        ErrorKind::UnsupportedFormat,
        ErrorKind::UnsupportedVersion,
        ErrorKind::CorruptedData,
        ErrorKind::PermissionDenied,
        ErrorKind::ResourceExhausted,
        ErrorKind::Timeout,
        ErrorKind::Cancelled,
        ErrorKind::StorageFailure,
        ErrorKind::AnalysisFailure,
        ErrorKind::InternalFailure,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            ErrorKind::InvalidInput => "INVALID_INPUT",
            ErrorKind::UnsupportedFormat => "UNSUPPORTED_FORMAT",
            ErrorKind::UnsupportedVersion => "UNSUPPORTED_VERSION",
            ErrorKind::CorruptedData => "CORRUPTED_DATA",
            ErrorKind::PermissionDenied => "PERMISSION_DENIED",
            ErrorKind::ResourceExhausted => "RESOURCE_EXHAUSTED",
            ErrorKind::Timeout => "TIMEOUT",
            ErrorKind::Cancelled => "CANCELLED",
            ErrorKind::StorageFailure => "STORAGE_FAILURE",
            ErrorKind::AnalysisFailure => "ANALYSIS_FAILURE",
            ErrorKind::InternalFailure => "INTERNAL_FAILURE",
        }
    }

    /// 该类别的默认退出码。跨域细化码（配置/目标/审批/策略/审计）由构造处显式指定。
    pub const fn default_exit_code(self) -> ExitCode {
        match self {
            ErrorKind::InvalidInput => ExitCode::UsageError,
            ErrorKind::UnsupportedFormat => ExitCode::ParseFailure,
            ErrorKind::UnsupportedVersion => ExitCode::CapabilityUnsupported,
            ErrorKind::CorruptedData => ExitCode::DataIncomplete,
            ErrorKind::PermissionDenied => ExitCode::PermissionDenied,
            ErrorKind::ResourceExhausted => ExitCode::ResourceLimit,
            ErrorKind::Timeout => ExitCode::Timeout,
            ErrorKind::Cancelled => ExitCode::Cancelled,
            ErrorKind::StorageFailure => ExitCode::StorageFailure,
            ErrorKind::AnalysisFailure => ExitCode::UnknownState,
            ErrorKind::InternalFailure => ExitCode::GeneralFailure,
        }
    }

    /// 是否允许自动重试（JPA-07-006 §13.2/§13.3 错误分类门控）。
    ///
    /// 格式错误、版本不支持、数据损坏、权限拒绝、用户取消属确定性失败，重试只会放大开销。
    pub const fn is_retryable(self) -> bool {
        matches!(
            self,
            ErrorKind::Timeout | ErrorKind::ResourceExhausted | ErrorKind::StorageFailure
        )
    }

    /// 是否属于「需要用户行动」的错误（而非工具缺陷）。
    pub const fn needs_user_action(self) -> bool {
        matches!(
            self,
            ErrorKind::InvalidInput
                | ErrorKind::UnsupportedFormat
                | ErrorKind::UnsupportedVersion
                | ErrorKind::PermissionDenied
                | ErrorKind::ResourceExhausted
        )
    }

    /// 解析标签。
    pub fn parse(input: &str) -> Option<ErrorKind> {
        Self::ALL
            .iter()
            .copied()
            .find(|k| k.label().eq_ignore_ascii_case(input.trim()))
    }
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// 码值归属：每个退出码有且仅有一个 owner（JPA-06-002 §23.1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CodeOwner {
    /// 命令成功
    Success,
    /// 由统一错误类别产生
    Error(ErrorKind),
    /// 配置无效（配置层专用，独立于一般输入非法）
    ConfigInvalid,
    /// 目标不存在
    TargetNotFound,
    /// 目标不可达
    TargetUnreachable,
    /// 缺少审批
    ApprovalRequired,
    /// 安全策略拒绝
    PolicyDenied,
    /// 审计写入失败
    AuditFailure,
    /// 部分成功
    PartialSuccess,
}

/// CLI 退出码（JPA-06-002 §23.1，0..=18）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ExitCode {
    /// 0 成功
    Success,
    /// 1 通用失败
    GeneralFailure,
    /// 2 参数/用法错误
    UsageError,
    /// 3 配置错误
    ConfigError,
    /// 4 目标不存在
    TargetNotFound,
    /// 5 目标不可达
    TargetUnreachable,
    /// 6 能力不支持
    CapabilityUnsupported,
    /// 7 权限不足
    PermissionDenied,
    /// 8 缺少审批
    ApprovalRequired,
    /// 9 安全策略拒绝
    PolicyDenied,
    /// 10 资源限制
    ResourceLimit,
    /// 11 数据解析失败
    ParseFailure,
    /// 12 数据不完整
    DataIncomplete,
    /// 13 超时
    Timeout,
    /// 14 已取消
    Cancelled,
    /// 15 存储错误
    StorageFailure,
    /// 16 审计错误
    AuditFailure,
    /// 17 部分成功
    PartialSuccess,
    /// 18 结果状态未知
    UnknownState,
}

impl ExitCode {
    /// 全部码值，按数值升序。
    pub const ALL: [ExitCode; 19] = [
        ExitCode::Success,
        ExitCode::GeneralFailure,
        ExitCode::UsageError,
        ExitCode::ConfigError,
        ExitCode::TargetNotFound,
        ExitCode::TargetUnreachable,
        ExitCode::CapabilityUnsupported,
        ExitCode::PermissionDenied,
        ExitCode::ApprovalRequired,
        ExitCode::PolicyDenied,
        ExitCode::ResourceLimit,
        ExitCode::ParseFailure,
        ExitCode::DataIncomplete,
        ExitCode::Timeout,
        ExitCode::Cancelled,
        ExitCode::StorageFailure,
        ExitCode::AuditFailure,
        ExitCode::PartialSuccess,
        ExitCode::UnknownState,
    ];

    /// 进程退出码数值。
    pub const fn as_i32(self) -> i32 {
        match self {
            ExitCode::Success => 0,
            ExitCode::GeneralFailure => 1,
            ExitCode::UsageError => 2,
            ExitCode::ConfigError => 3,
            ExitCode::TargetNotFound => 4,
            ExitCode::TargetUnreachable => 5,
            ExitCode::CapabilityUnsupported => 6,
            ExitCode::PermissionDenied => 7,
            ExitCode::ApprovalRequired => 8,
            ExitCode::PolicyDenied => 9,
            ExitCode::ResourceLimit => 10,
            ExitCode::ParseFailure => 11,
            ExitCode::DataIncomplete => 12,
            ExitCode::Timeout => 13,
            ExitCode::Cancelled => 14,
            ExitCode::StorageFailure => 15,
            ExitCode::AuditFailure => 16,
            ExitCode::PartialSuccess => 17,
            ExitCode::UnknownState => 18,
        }
    }

    /// 由数值还原码值，越界返回 `None`。
    pub const fn from_i32(value: i32) -> Option<ExitCode> {
        match value {
            0 => Some(ExitCode::Success),
            1 => Some(ExitCode::GeneralFailure),
            2 => Some(ExitCode::UsageError),
            3 => Some(ExitCode::ConfigError),
            4 => Some(ExitCode::TargetNotFound),
            5 => Some(ExitCode::TargetUnreachable),
            6 => Some(ExitCode::CapabilityUnsupported),
            7 => Some(ExitCode::PermissionDenied),
            8 => Some(ExitCode::ApprovalRequired),
            9 => Some(ExitCode::PolicyDenied),
            10 => Some(ExitCode::ResourceLimit),
            11 => Some(ExitCode::ParseFailure),
            12 => Some(ExitCode::DataIncomplete),
            13 => Some(ExitCode::Timeout),
            14 => Some(ExitCode::Cancelled),
            15 => Some(ExitCode::StorageFailure),
            16 => Some(ExitCode::AuditFailure),
            17 => Some(ExitCode::PartialSuccess),
            18 => Some(ExitCode::UnknownState),
            _ => None,
        }
    }

    /// 该码值的唯一归属，用于门禁校验「19 个码值均有唯一归属」。
    pub const fn owner(self) -> CodeOwner {
        match self {
            ExitCode::Success => CodeOwner::Success,
            ExitCode::GeneralFailure => CodeOwner::Error(ErrorKind::InternalFailure),
            ExitCode::UsageError => CodeOwner::Error(ErrorKind::InvalidInput),
            ExitCode::ConfigError => CodeOwner::ConfigInvalid,
            ExitCode::TargetNotFound => CodeOwner::TargetNotFound,
            ExitCode::TargetUnreachable => CodeOwner::TargetUnreachable,
            ExitCode::CapabilityUnsupported => CodeOwner::Error(ErrorKind::UnsupportedVersion),
            ExitCode::PermissionDenied => CodeOwner::Error(ErrorKind::PermissionDenied),
            ExitCode::ApprovalRequired => CodeOwner::ApprovalRequired,
            ExitCode::PolicyDenied => CodeOwner::PolicyDenied,
            ExitCode::ResourceLimit => CodeOwner::Error(ErrorKind::ResourceExhausted),
            ExitCode::ParseFailure => CodeOwner::Error(ErrorKind::UnsupportedFormat),
            ExitCode::DataIncomplete => CodeOwner::Error(ErrorKind::CorruptedData),
            ExitCode::Timeout => CodeOwner::Error(ErrorKind::Timeout),
            ExitCode::Cancelled => CodeOwner::Error(ErrorKind::Cancelled),
            ExitCode::StorageFailure => CodeOwner::Error(ErrorKind::StorageFailure),
            ExitCode::AuditFailure => CodeOwner::AuditFailure,
            ExitCode::PartialSuccess => CodeOwner::PartialSuccess,
            ExitCode::UnknownState => CodeOwner::Error(ErrorKind::AnalysisFailure),
        }
    }

    /// 码值标签，用于 `--json` 输出的 `error_code` 字段。
    pub const fn label(self) -> &'static str {
        match self {
            ExitCode::Success => "SUCCESS",
            ExitCode::GeneralFailure => "GENERAL_FAILURE",
            ExitCode::UsageError => "USAGE_ERROR",
            ExitCode::ConfigError => "CONFIG_ERROR",
            ExitCode::TargetNotFound => "TARGET_NOT_FOUND",
            ExitCode::TargetUnreachable => "TARGET_UNREACHABLE",
            ExitCode::CapabilityUnsupported => "CAPABILITY_UNSUPPORTED",
            ExitCode::PermissionDenied => "PERMISSION_DENIED",
            ExitCode::ApprovalRequired => "APPROVAL_REQUIRED",
            ExitCode::PolicyDenied => "POLICY_DENIED",
            ExitCode::ResourceLimit => "RESOURCE_LIMIT",
            ExitCode::ParseFailure => "PARSE_FAILURE",
            ExitCode::DataIncomplete => "DATA_INCOMPLETE",
            ExitCode::Timeout => "TIMEOUT",
            ExitCode::Cancelled => "CANCELLED",
            ExitCode::StorageFailure => "STORAGE_FAILURE",
            ExitCode::AuditFailure => "AUDIT_FAILURE",
            ExitCode::PartialSuccess => "PARTIAL_SUCCESS",
            ExitCode::UnknownState => "UNKNOWN_STATE",
        }
    }

    /// 面向用户的说明（CLI `--help` 与错误尾部提示）。
    pub const fn guidance(self) -> &'static str {
        match self {
            ExitCode::Success => "命令成功完成",
            ExitCode::GeneralFailure => "命令因内部故障失败，请查看日志与 --json 输出",
            ExitCode::UsageError => "参数或用法错误，运行 `jpa <命令> --help` 查看正确形式",
            ExitCode::ConfigError => "配置文件或环境变量非法，可用 `jpa config validate` 定位",
            ExitCode::TargetNotFound => "指定的 JVM 实例、文件或数据集不存在",
            ExitCode::TargetUnreachable => "目标存在但不可达，可能已退出或网络不可用",
            ExitCode::CapabilityUnsupported => "当前版本或平台不支持该能力",
            ExitCode::PermissionDenied => "权限不足，需要更高权限或属主账号",
            ExitCode::ApprovalRequired => "该操作需要审批，先执行 `jpa approve` 或改用离线分析",
            ExitCode::PolicyDenied => "安全策略拒绝该操作（生产环境保护）",
            ExitCode::ResourceLimit => "触发资源预算限制，可缩小范围或调整预算",
            ExitCode::ParseFailure => "数据解析失败，格式不受支持",
            ExitCode::DataIncomplete => "数据不完整或损坏，结果仅部分可用",
            ExitCode::Timeout => "操作超时，可延长超时或拆分为更小任务",
            ExitCode::Cancelled => "操作被用户或系统取消",
            ExitCode::StorageFailure => "存储读写失败",
            ExitCode::AuditFailure => "审计记录写入失败，操作已被阻断",
            ExitCode::PartialSuccess => "部分成功，结果可用但不完整",
            ExitCode::UnknownState => "结果状态未知，请勿盲目重试，先核对目标侧副作用",
        }
    }

    /// 是否为成功语义（0 或 17）。
    pub const fn is_success_like(self) -> bool {
        matches!(self, ExitCode::Success | ExitCode::PartialSuccess)
    }
}

impl fmt::Display for ExitCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}({})", self.label(), self.as_i32())
    }
}

impl From<ErrorKind> for ExitCode {
    fn from(kind: ErrorKind) -> Self {
        kind.default_exit_code()
    }
}

/// JPA 禁止在错误上下文/日志中携带的字段（JPA-02-002 §21.2）。
pub const FORBIDDEN_DIAGNOSTIC_KEYS: [&str; 12] = [
    "command_line",
    "cmdline",
    "argv",
    "args",
    "arguments",
    "env",
    "environment",
    "environ",
    "java_command",
    "agent_args",
    "system_properties",
    "credentials",
];

/// 上表的**去分隔符形态**（编译期落定，不参与对外契约）。
///
/// 为什么单独存一份：`is_forbidden_diagnostic_key` 原先的四个判定条件里，
/// `normalized == forbidden`、`normalized.ends_with("_" + forbidden)`、
/// `compact == compact_forbidden` 都被 `compact.ends_with(compact_forbidden)`
/// 完全覆盖（前缀取空串即得等式），因此整条判定等价于一次后缀匹配。
/// 若在循环里现算 `compact_forbidden`，每次插诊断都要为 12 个键各分配一个
/// `String`，再加 `format!` 的临时串 —— 实测让一次带诊断的 `JpaError` 构造
/// 花掉 18 µs（`crates/kernel/tests/bench_types.rs` 首轮 release 实测），
/// 而解析失败批量上报时错误对象就在热路径上。改成常量表后这部分开销归零。
/// 两表一致性由 `the_compact_forbidden_table_stays_in_sync` 单测钉住。
const FORBIDDEN_DIAGNOSTIC_KEYS_COMPACT: [&str; 12] = [
    "commandline",
    "cmdline",
    "argv",
    "args",
    "arguments",
    "env",
    "environment",
    "environ",
    "javacommand",
    "agentargs",
    "systemproperties",
    "credentials",
];

/// 判断诊断键名是否被禁止（大小写与分隔符不敏感）。
pub fn is_forbidden_diagnostic_key(key: &str) -> bool {
    let normalized: String = key
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let normalized = normalized.trim_matches('_');
    // 驼峰 / 点号 / 连字符混写归一：commandLine、COMMAND-LINE、jvm.command.line 归入同一形态
    let compact: String = normalized.chars().filter(|c| *c != '_').collect();
    FORBIDDEN_DIAGNOSTIC_KEYS_COMPACT
        .iter()
        .any(|forbidden| compact.ends_with(forbidden))
}

/// 对诊断值做脱敏：屏蔽用户主目录与疑似凭据，并限制长度。
///
/// 两个屏蔽步骤都是「没命中就不分配」：绝大多数诊断值既不含主目录前缀也不含凭据赋值，
/// 这条路径在每条错误、每个日志字段上都会走一遍。
pub fn sanitize_diagnostic_value(value: &str) -> String {
    const MAX_LEN: usize = 200;
    // 主目录前缀屏蔽：保留前缀，用户名替换为 <user>
    let home_masked = mask_home_paths(value);
    let after_home = home_masked.as_deref().unwrap_or(value);
    // 疑似凭据：key=value 形态中 key 含 secret/token/password 关键字时打码
    let secret_masked = mask_secret_assignments(after_home);
    let masked: String = match (secret_masked, home_masked) {
        (Some(done), _) => done,
        (None, Some(done)) => done,
        (None, None) => value.to_owned(),
    };
    // `nth(MAX_LEN)` 存在 ⇔ 字符数 > MAX_LEN；只需走到第 201 个字符，不必数完整串。
    match masked.char_indices().nth(MAX_LEN) {
        Some((cut, _)) => {
            let mut out = String::with_capacity(cut + "…(truncated)".len());
            out.push_str(&masked[..cut]);
            out.push_str("…(truncated)");
            out
        }
        None => masked,
    }
}

/// 把 `/Users/alice/...`、`/home/bob/...` 中的用户名替换为 `<user>`。
///
/// 无命中返回 `None`（调用方沿用原串，不分配）。所有前缀都以 `/` 开头，因此只在
/// `/` 处试探前缀，整体线性。
fn mask_home_paths(value: &str) -> Option<String> {
    const PREFIXES: [&str; 3] = ["/Users/", "/home/", "/var/folders/"];
    let bytes = value.as_bytes();
    let mut out: Option<String> = None;
    let mut copied = 0usize;
    let mut i = 0usize;
    while let Some(offset) = bytes[i..].iter().position(|byte| *byte == b'/') {
        let at = i + offset;
        let Some(prefix) = PREFIXES.iter().find(|p| value[at..].starts_with(**p)) else {
            i = at + 1;
            continue;
        };
        let after = at + prefix.len();
        let end = value[after..]
            .find('/')
            .map(|p| after + p)
            .unwrap_or(value.len());
        let buffer = out.get_or_insert_with(|| String::with_capacity(value.len()));
        buffer.push_str(&value[copied..at]);
        buffer.push_str(prefix);
        buffer.push_str("<user>");
        copied = end;
        i = end;
    }
    out.map(|mut buffer| {
        buffer.push_str(&value[copied..]);
        buffer
    })
}

/// 凭据关键字（小写形态；匹配时按 ASCII 大小写不敏感处理）。
const SECRET_HINTS: [&str; 8] = [
    "token",
    "secret",
    "password",
    "passwd",
    "apikey",
    "api_key",
    "authorization",
    "credential",
];

/// 对 `token=abc`、`password: x`、`Authorization: Bearer …` 之类赋值打码。
///
/// 逐字节比较，不做逐位置 `to_ascii_lowercase()`、也不 `format!` 拼 needle。
/// 原实现在**每一个字节位置**上都把剩余串整体小写一次，再为 8×2 个
/// 「关键字+分隔符」各 `format!` 一个临时串 —— 复杂度 O(n²) 且每步都在分配。
/// 实测一次带诊断的 `JpaError` 构造因此花掉 14 µs
/// （`crates/kernel/tests/bench_types.rs`，release 档）。脱敏发生在每条错误、
/// 每条日志字段上，解析批量失败时就是热路径，这种成本不可接受。
///
/// 语义保持不变：关键字必须紧跟 `=` 或 `:` 才算命中；命中后只替换值部分，
/// 关键字本身按原文保留（比原先的小写回写更少改写用户消息）。
fn mask_secret_assignments(value: &str) -> Option<String> {
    const VALUE_TERMINATORS: [char; 7] = [' ', ',', ';', '\n', '\t', '"', '\''];
    let bytes = value.as_bytes();
    let mut out: Option<String> = None;
    // `copied`：`value[..copied]` 已写入 `out`（或尚未需要写入）。命中的关键字不会跨越
    // 一个 `=`/`:`（关键字本身不含分隔符），所以按分隔符逐个处理与「逐位置试探」等价。
    let mut copied = 0usize;
    let mut i = 0usize;
    while let Some(offset) = bytes[i..]
        .iter()
        .position(|byte| *byte == b'=' || *byte == b':')
    {
        let separator = i + offset;
        // 关键字必须整段落在 `copied` 之后（已被上一次命中消费的部分不能再参与）。
        let hit = SECRET_HINTS.iter().any(|hint| {
            let needle = hint.as_bytes();
            separator >= copied + needle.len()
                && bytes[separator - needle.len()..separator].eq_ignore_ascii_case(needle)
        });
        i = separator + 1;
        if !hit {
            continue;
        }
        let rest = &value[i..];
        let value_end = i + rest.find(VALUE_TERMINATORS).unwrap_or(rest.len());
        let buffer = out.get_or_insert_with(|| String::with_capacity(value.len()));
        buffer.push_str(&value[copied..i]);
        buffer.push_str("<redacted>");
        copied = value_end;
        i = value_end;
    }
    out.map(|mut buffer| {
        buffer.push_str(&value[copied..]);
        buffer
    })
}

/// 错误上下文（JPA-09-003 §9.2，六要素）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorContext {
    /// 正在执行的操作
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation: Option<String>,
    /// 涉及的数据源
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub datasource: Option<DataSourceId>,
    /// 目标（JVM 实例、文件、数据集）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// 关联任务
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<TaskId>,
    /// 产生错误的模块
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    /// 诊断键值；写入时强制脱敏与禁用键过滤
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub diagnostics: BTreeMap<String, String>,
}

impl ErrorContext {
    /// 空上下文。
    pub fn new() -> Self {
        Self::default()
    }

    /// 写入一条诊断信息。禁止键（完整命令行、环境变量等）不会落库，
    /// 而是记录占位符，使「被过滤」这一事实本身可见。
    pub fn insert_diagnostic(&mut self, key: &str, value: &str) {
        if is_forbidden_diagnostic_key(key) {
            self.diagnostics.insert(
                format!("{key}#redacted"),
                "已按 JPA-02-002 §21.2 过滤".to_string(),
            );
        } else {
            self.diagnostics
                .insert(key.to_string(), sanitize_diagnostic_value(value));
        }
    }

    /// 读取诊断信息。
    pub fn diagnostic(&self, key: &str) -> Option<&str> {
        self.diagnostics.get(key).map(String::as_str)
    }

    /// 是否存在任何被过滤的键，用于 `doctor` 自检。
    pub fn has_redacted_entries(&self) -> bool {
        self.diagnostics.keys().any(|k| k.ends_with("#redacted"))
    }
}

/// 结果完整性（JPA-09-003 §9.3）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ResultCompliance {
    /// 无有效结果
    Empty,
    /// 部分可用
    Partial,
    /// 完全符合预期
    Complete,
    /// 无法判定
    Unknown,
}

impl ResultCompliance {
    /// 是否可作为结论主体。
    pub const fn is_conclusive(self) -> bool {
        matches!(self, ResultCompliance::Complete)
    }
}

impl fmt::Display for ResultCompliance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ResultCompliance::Empty => "EMPTY",
            ResultCompliance::Partial => "PARTIAL",
            ResultCompliance::Complete => "COMPLETE",
            ResultCompliance::Unknown => "UNKNOWN",
        })
    }
}

/// 部分结果说明（JPA-09-003 §9.3 五要素）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartialResult {
    /// 完整性
    pub completeness: ResultCompliance,
    /// 失败的单元（文件名、chunk 序号、时间段）
    pub failed_units: Vec<String>,
    /// 受影响的范围
    pub affected_range: Option<U64Range>,
    /// 失败原因
    pub reasons: Vec<String>,
    /// 结果是否仍可用
    pub usable: bool,
}

impl PartialResult {
    /// 完全成功。
    pub fn complete() -> Self {
        Self {
            completeness: ResultCompliance::Complete,
            failed_units: Vec::new(),
            affected_range: None,
            reasons: Vec::new(),
            usable: true,
        }
    }

    /// 部分成功：至少有一个单元失败但整体仍可用。
    pub fn partial(
        failed_units: Vec<String>,
        affected_range: Option<U64Range>,
        reasons: Vec<String>,
    ) -> Self {
        let usable = !failed_units.is_empty();
        Self {
            completeness: if usable {
                ResultCompliance::Partial
            } else {
                ResultCompliance::Empty
            },
            failed_units,
            affected_range,
            reasons,
            usable,
        }
    }

    /// 完全无可用结果。
    pub fn empty(reason: impl Into<String>) -> Self {
        Self {
            completeness: ResultCompliance::Empty,
            failed_units: Vec::new(),
            affected_range: None,
            reasons: vec![reason.into()],
            usable: false,
        }
    }

    /// 失败单元数量。
    pub fn failed_count(&self) -> usize {
        self.failed_units.len()
    }

    /// 合并另一个部分结果，完整性取较差的一方。
    pub fn merge(&mut self, other: PartialResult) {
        self.failed_units.extend(other.failed_units);
        self.reasons.extend(other.reasons);
        self.affected_range = match (self.affected_range, other.affected_range) {
            (Some(a), Some(b)) => Some(U64Range {
                start: a.start.min(b.start),
                end: a.end.max(b.end),
            }),
            (a, b) => a.or(b),
        };
        self.completeness = self.completeness.min(other.completeness);
        self.usable = self.usable || other.usable;
    }

    /// 对应的退出码：可用但不完整时返回 17。
    pub fn exit_code(&self) -> ExitCode {
        match (self.completeness, self.usable) {
            (ResultCompliance::Complete, true) => ExitCode::Success,
            (_, true) => ExitCode::PartialSuccess,
            (_, false) => ExitCode::DataIncomplete,
        }
    }
}

impl Default for PartialResult {
    fn default() -> Self {
        Self::complete()
    }
}

/// JPA 统一错误（JPA-09-003 §9）。
#[derive(Debug)]
pub struct JpaError {
    kind: ErrorKind,
    code: ExitCode,
    summary: String,
    context: ErrorContext,
    source: Option<Box<dyn Error + Send + Sync + 'static>>,
    partial: Option<PartialResult>,
}

impl JpaError {
    /// 构造错误：类别 + 人读摘要，退出码取该类别默认值。
    fn build(kind: ErrorKind, summary: impl Into<String>) -> Self {
        Self {
            kind,
            code: kind.default_exit_code(),
            summary: summary.into(),
            context: ErrorContext::new(),
            source: None,
            partial: None,
        }
    }

    /// 输入非法。
    pub fn invalid_input(summary: impl Into<String>) -> Self {
        Self::build(ErrorKind::InvalidInput, summary)
    }

    /// 格式不支持。
    pub fn unsupported_format(summary: impl Into<String>) -> Self {
        Self::build(ErrorKind::UnsupportedFormat, summary)
    }

    /// 版本不支持。
    pub fn unsupported_version(summary: impl Into<String>) -> Self {
        Self::build(ErrorKind::UnsupportedVersion, summary)
    }

    /// 数据损坏。
    pub fn corrupted_data(summary: impl Into<String>) -> Self {
        Self::build(ErrorKind::CorruptedData, summary)
    }

    /// 权限不足。
    pub fn permission_denied(summary: impl Into<String>) -> Self {
        Self::build(ErrorKind::PermissionDenied, summary)
    }

    /// 资源耗尽。
    pub fn resource_exhausted(summary: impl Into<String>) -> Self {
        Self::build(ErrorKind::ResourceExhausted, summary)
    }

    /// 超时。
    pub fn timeout(summary: impl Into<String>) -> Self {
        Self::build(ErrorKind::Timeout, summary)
    }

    /// 已取消。
    pub fn cancelled(summary: impl Into<String>) -> Self {
        Self::build(ErrorKind::Cancelled, summary)
    }

    /// 存储故障。
    pub fn storage_failure(summary: impl Into<String>) -> Self {
        Self::build(ErrorKind::StorageFailure, summary)
    }

    /// 分析失败。
    pub fn analysis_failure(summary: impl Into<String>) -> Self {
        Self::build(ErrorKind::AnalysisFailure, summary)
    }

    /// 内部故障。
    pub fn internal_failure(summary: impl Into<String>) -> Self {
        Self::build(ErrorKind::InternalFailure, summary)
    }

    /// 由安全/审计等子系统构造，允许显式指定退出码归属（如 8 审批 / 9 策略 / 16 审计）。
    pub fn with_kind(kind: ErrorKind, summary: impl Into<String>) -> Self {
        Self::build(kind, summary)
    }

    /// 错误类别。
    pub const fn kind(&self) -> ErrorKind {
        self.kind
    }

    /// 退出码。
    pub const fn exit_code(&self) -> ExitCode {
        self.code
    }

    /// 人读摘要。
    pub fn summary(&self) -> &str {
        &self.summary
    }

    /// 错误上下文。
    pub const fn context(&self) -> &ErrorContext {
        &self.context
    }

    /// 部分结果说明（若有）。
    pub const fn partial(&self) -> Option<&PartialResult> {
        self.partial.as_ref()
    }

    /// 是否可自动重试。
    pub fn is_retryable(&self) -> bool {
        self.kind.is_retryable()
    }

    /// 显式覆盖退出码，用于同一类别下的细分语义（如 PermissionDenied → ApprovalRequired）。
    pub fn with_exit_code(mut self, code: ExitCode) -> Self {
        self.code = code;
        self
    }

    /// 设置操作名。
    pub fn with_operation(mut self, operation: impl Into<String>) -> Self {
        self.context.operation = Some(operation.into());
        self
    }

    /// 设置模块名。
    pub fn with_module(mut self, module: impl Into<String>) -> Self {
        self.context.module = Some(module.into());
        self
    }

    /// 设置目标。
    pub fn with_target(mut self, target: impl Into<String>) -> Self {
        self.context.target = Some(target.into());
        self
    }

    /// 设置数据源。
    pub fn with_datasource(mut self, id: DataSourceId) -> Self {
        self.context.datasource = Some(id);
        self
    }

    /// 设置关联任务。
    pub fn with_task_id(mut self, id: TaskId) -> Self {
        self.context.task_id = Some(id);
        self
    }

    /// 追加一条诊断信息（自动脱敏与禁用键过滤）。
    pub fn with_diagnostic(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        let key = key.into();
        let value = value.into();
        self.context.insert_diagnostic(&key, &value);
        self
    }

    /// 记录被拒绝的输入值（脱敏后写入诊断）。
    pub fn with_input(self, input: &str) -> Self {
        self.with_diagnostic("rejected_input", input)
    }

    /// 链接底层原因。
    pub fn with_cause<E: Error + Send + Sync + 'static>(mut self, cause: E) -> Self {
        self.source = Some(Box::new(cause));
        self
    }

    /// 附带部分结果说明，并按 §9.3 升级退出码。
    pub fn with_partial(mut self, partial: PartialResult) -> Self {
        self.code = partial.exit_code();
        self.partial = Some(partial);
        self
    }

    /// 面向 `--json` 的稳定结构由 [`Serialize`] 实现直接产出。
    pub fn error_code_label(&self) -> &'static str {
        self.code.label()
    }

    /// 完整原因链文本，用于日志与 `--verbose`。
    pub fn chain_text(&self) -> String {
        let mut out = self.summary.clone();
        let mut current = self.source.as_deref().map(|e| e as &(dyn Error + 'static));
        while let Some(cause) = current {
            out.push_str(": ");
            out.push_str(&cause.to_string());
            current = cause.source();
        }
        out
    }
}

impl fmt::Display for JpaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind.label(), self.summary)?;
        if let Some(op) = &self.context.operation {
            write!(f, " [operation={op}]")?;
        }
        if let Some(target) = &self.context.target {
            write!(f, " [target={}]", sanitize_diagnostic_value(target))?;
        }
        if let Some(partial) = &self.partial {
            write!(
                f,
                " [completeness={} failed={}]",
                partial.completeness,
                partial.failed_count()
            )?;
        }
        Ok(())
    }
}

impl Error for JpaError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.source
            .as_ref()
            .map(|b| b.as_ref() as &(dyn Error + 'static))
    }
}

impl From<std::io::Error> for JpaError {
    fn from(err: std::io::Error) -> Self {
        let (kind, detail) = match err.kind() {
            std::io::ErrorKind::PermissionDenied => {
                (ErrorKind::PermissionDenied, "操作系统拒绝访问该路径或端口")
            }
            std::io::ErrorKind::NotFound => (ErrorKind::InvalidInput, "路径不存在"),
            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => {
                (ErrorKind::Timeout, "操作超时")
            }
            _ => (ErrorKind::StorageFailure, "读写失败"),
        };
        let mut e = Self::build(kind, format!("{detail}: {err}"));
        e.source = Some(Box::new(err));
        e
    }
}

/// 统一结果别名。
pub type JpaResult<T> = Result<T, JpaError>;

/// CLI `--json` 输出的稳定错误结构（字段顺序即输出顺序）。
#[derive(Serialize)]
struct ErrorJson<'a> {
    error_code: ExitCode,
    error_kind: ErrorKind,
    message: &'a str,
    context: &'a ErrorContext,
    #[serde(skip_serializing_if = "Option::is_none")]
    partial: Option<&'a PartialResult>,
}

impl Serialize for JpaError {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        ErrorJson {
            error_code: self.code,
            error_kind: self.kind,
            message: &self.summary,
            context: &self.context,
            partial: self.partial.as_ref(),
        }
        .serialize(serializer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 守护两张禁键表不漂移：去分隔符表必须由权威表推导得出。
    ///
    /// 两张表手写重复，一旦有人只改了 `FORBIDDEN_DIAGNOSTIC_KEYS` 忘了下面那份，
    /// 过滤器会静默放过新增的禁键 —— 那是安全缺陷，不是性能问题。
    #[test]
    fn the_compact_forbidden_table_stays_in_sync() {
        assert_eq!(
            FORBIDDEN_DIAGNOSTIC_KEYS.len(),
            FORBIDDEN_DIAGNOSTIC_KEYS_COMPACT.len()
        );
        for (authoritative, compact) in FORBIDDEN_DIAGNOSTIC_KEYS
            .iter()
            .zip(FORBIDDEN_DIAGNOSTIC_KEYS_COMPACT.iter())
        {
            let derived: String = authoritative.chars().filter(|c| *c != '_').collect();
            assert_eq!(
                derived.as_str(),
                *compact,
                "禁键表与其去分隔符形态不一致：{authoritative}"
            );
        }
    }

    #[test]
    fn error_kind_has_eleven_values() {
        assert_eq!(ErrorKind::ALL.len(), 11, "JPA-09-003 §9.1 要求 11 个错误类");
        let mut labels: Vec<&str> = ErrorKind::ALL.iter().map(|k| k.label()).collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), 11, "错误类标签必须唯一");
        for k in ErrorKind::ALL {
            assert_eq!(ErrorKind::parse(k.label()), Some(k));
        }
        assert_eq!(ErrorKind::parse("NOPE"), None);
    }

    #[test]
    fn exit_codes_cover_zero_to_eighteen_without_gaps() {
        assert_eq!(ExitCode::ALL.len(), 19);
        for (idx, code) in ExitCode::ALL.iter().enumerate() {
            assert_eq!(code.as_i32() as usize, idx, "码值必须连续升序 0..=18");
            assert_eq!(ExitCode::from_i32(code.as_i32()), Some(*code));
        }
        assert_eq!(ExitCode::from_i32(-1), None);
        assert_eq!(ExitCode::from_i32(19), None);
        assert_eq!(ExitCode::Success.as_i32(), 0);
        assert_eq!(ExitCode::UnknownState.as_i32(), 18);
    }

    /// 门禁断言：19 个码值均有唯一归属。
    #[test]
    fn every_exit_code_has_exactly_one_owner() {
        let owners: Vec<CodeOwner> = ExitCode::ALL.iter().map(|c| c.owner()).collect();
        for (i, a) in owners.iter().enumerate() {
            for (j, b) in owners.iter().enumerate() {
                if i == j {
                    continue;
                }
                assert_ne!(
                    a,
                    b,
                    "码值 {} 与 {} 共享归属 {:?}，违反「每个码值唯一归属」",
                    ExitCode::ALL[i].as_i32(),
                    ExitCode::ALL[j].as_i32(),
                    a
                );
            }
        }
        // 每个码值都能归属，且归属为 11 个错误类 + 8 个非错误类结果
        let kind_owners: Vec<CodeOwner> = ErrorKind::ALL
            .iter()
            .map(|k| CodeOwner::Error(*k))
            .collect();
        for owner in kind_owners {
            assert!(
                owners.contains(&owner),
                "错误类 {owner:?} 未映射到任何退出码"
            );
        }
        for extra in [
            CodeOwner::Success,
            CodeOwner::ConfigInvalid,
            CodeOwner::TargetNotFound,
            CodeOwner::TargetUnreachable,
            CodeOwner::ApprovalRequired,
            CodeOwner::PolicyDenied,
            CodeOwner::AuditFailure,
            CodeOwner::PartialSuccess,
        ] {
            assert!(owners.contains(&extra), "非错误类归属缺失: {extra:?}");
        }
        assert_eq!(
            owners
                .iter()
                .filter(|o| matches!(o, CodeOwner::Error(_)))
                .count(),
            11
        );
    }

    #[test]
    fn error_kind_maps_to_distinct_codes() {
        let codes: Vec<ExitCode> = ErrorKind::ALL
            .iter()
            .map(|k| k.default_exit_code())
            .collect();
        let mut unique = codes.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(
            unique.len(),
            11,
            "11 个错误类必须映射到 11 个不同码值: {codes:?}"
        );
        for (kind, code) in ErrorKind::ALL.iter().zip(&codes) {
            assert_eq!(code.owner(), CodeOwner::Error(*kind), "{kind} 归属自洽");
        }
        assert_eq!(ExitCode::from(ErrorKind::Timeout), ExitCode::Timeout);
    }

    #[test]
    fn retry_gating_blocks_deterministic_failures() {
        assert!(!ErrorKind::UnsupportedFormat.is_retryable());
        assert!(!ErrorKind::PermissionDenied.is_retryable());
        assert!(!ErrorKind::InvalidInput.is_retryable());
        assert!(!ErrorKind::CorruptedData.is_retryable());
        assert!(!ErrorKind::Cancelled.is_retryable());
        assert!(ErrorKind::Timeout.is_retryable());
        assert!(ErrorKind::ResourceExhausted.is_retryable());
        assert!(!JpaError::unsupported_format("bad magic").is_retryable());
        assert!(JpaError::timeout("jcmd 无响应").is_retryable());
        assert!(ErrorKind::UnsupportedVersion.needs_user_action());
        assert!(!ErrorKind::InternalFailure.needs_user_action());
    }

    #[test]
    fn context_rejects_command_line_and_environment() {
        assert!(is_forbidden_diagnostic_key("command_line"));
        assert!(is_forbidden_diagnostic_key("CommandLine"));
        assert!(is_forbidden_diagnostic_key("JVM.command.line"));
        assert!(is_forbidden_diagnostic_key("env"));
        assert!(is_forbidden_diagnostic_key("system_properties"));
        assert!(!is_forbidden_diagnostic_key("jvm_version"));
        assert!(!is_forbidden_diagnostic_key("chunk_index"));

        let err = JpaError::invalid_input("目标不可用")
            .with_diagnostic("command_line", "java -cp /Users/bob/secret App -Dpwd=1")
            .with_diagnostic("java_command", "com.example.Main");
        assert!(err.context().has_redacted_entries());
        let rendered = err.to_string();
        assert!(!rendered.contains("java -cp"), "完整命令行不得进入错误消息");
        assert!(!rendered.contains("com.example.Main"));
        for (k, v) in &err.context().diagnostics {
            assert!(k.ends_with("#redacted"), "禁止键只保留占位: {k}");
            assert!(!v.contains("secret"));
        }
    }

    #[test]
    fn values_are_masked_and_truncated() {
        let masked = sanitize_diagnostic_value("/Users/alice/work/gc.log");
        assert_eq!(masked, "/Users/<user>/work/gc.log");
        assert_eq!(
            sanitize_diagnostic_value("/home/bob/tmp/x"),
            "/home/<user>/tmp/x"
        );
        assert!(sanitize_diagnostic_value("token=abc123").contains("<redacted>"));
        assert!(sanitize_diagnostic_value("Authorization: Bearer xyz").contains("<redacted>"));
        let long = "x".repeat(500);
        let out = sanitize_diagnostic_value(&long);
        assert!(
            out.chars().count() <= 220,
            "必须截断，实际 {}",
            out.chars().count()
        );
        assert!(out.ends_with("…(truncated)"));
        assert_eq!(
            sanitize_diagnostic_value("gc.log"),
            "gc.log",
            "普通值保持不变"
        );
    }

    /// 线性扫描版脱敏必须与原先「逐位置试探」的实现逐字一致（参照实现原样保留在此）。
    #[test]
    fn sanitize_matches_the_per_position_reference() {
        fn reference_home(value: &str) -> String {
            const PREFIXES: [&str; 3] = ["/Users/", "/home/", "/var/folders/"];
            let mut out = String::with_capacity(value.len());
            let bytes = value.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                if let Some(prefix) = PREFIXES.iter().find(|p| value[i..].starts_with(**p)) {
                    let after = i + prefix.len();
                    let end = value[after..]
                        .find('/')
                        .map(|p| after + p)
                        .unwrap_or(value.len());
                    out.push_str(prefix);
                    out.push_str("<user>");
                    i = end;
                } else {
                    let ch = value[i..].chars().next().unwrap_or('\0');
                    out.push(ch);
                    i += ch.len_utf8();
                }
            }
            out
        }
        fn reference_secret(value: &str) -> String {
            const VALUE_TERMINATORS: [char; 7] = [' ', ',', ';', '\n', '\t', '"', '\''];
            let mut out = String::with_capacity(value.len());
            let bytes = value.as_bytes();
            let mut i = 0usize;
            while i < bytes.len() {
                let hit = SECRET_HINTS.iter().find_map(|hint| {
                    let needle = hint.as_bytes();
                    let end = i + needle.len();
                    if end < bytes.len()
                        && (bytes[end] == b'=' || bytes[end] == b':')
                        && bytes[i..end].eq_ignore_ascii_case(needle)
                    {
                        Some(end + 1)
                    } else {
                        None
                    }
                });
                match hit {
                    Some(value_start) => {
                        out.push_str(&value[i..value_start]);
                        let rest = &value[value_start..];
                        let value_end =
                            value_start + rest.find(VALUE_TERMINATORS).unwrap_or(rest.len());
                        out.push_str("<redacted>");
                        i = value_end;
                    }
                    None => {
                        let ch = value[i..].chars().next().unwrap_or('\0');
                        out.push(ch);
                        i += ch.len_utf8();
                    }
                }
            }
            out
        }
        fn reference(value: &str) -> String {
            let masked = reference_secret(&reference_home(value));
            if masked.chars().count() > 200 {
                let mut out = masked.chars().take(200).collect::<String>();
                out.push_str("…(truncated)");
                out
            } else {
                masked
            }
        }
        let fixed = [
            "",
            "plain",
            "/",
            "//Users//",
            "/Users/",
            "/Users/alice",
            "/Users/alice/home/bob/var/folders/x/y",
            "/var/folders/ab/cd/T/jpa-123/x.log",
            "token=",
            "token=abc token=def,password:xyz;Secret=1",
            "xtoken=1 apikey:k api_key=k2 AUTHORIZATION: Bearer z",
            "tokentoken=a",
            "token==a=b c=d",
            "credential:'quoted' passwd=\"p\"",
            "路径/Users/张三/日志 token=密码 结束",
            "a=b:c token:",
            "password=/Users/alice/x",
        ];
        for value in fixed {
            assert_eq!(
                sanitize_diagnostic_value(value),
                reference(value),
                "{value:?}"
            );
        }
        // 确定性伪随机拼接：片段取自会触发各分支的词表。
        let pieces = [
            "/Users/",
            "/home/",
            "/var/folders/",
            "alice",
            "/",
            "token",
            "secret",
            "Password",
            "apikey",
            "api_key",
            "=",
            ":",
            " ",
            ",",
            "\"",
            "x",
            "值",
            "é",
            "Authorization",
            "credential",
            "\n",
            "\t",
            "'",
        ];
        let mut state = 0x9E37_79B9_7F4A_7C15_u64;
        for _ in 0..3000 {
            let mut value = String::new();
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let count = 1 + (state >> 59) as usize * 3;
            for _ in 0..count {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                value.push_str(pieces[(state >> 33) as usize % pieces.len()]);
            }
            assert_eq!(
                sanitize_diagnostic_value(&value),
                reference(&value),
                "{value:?}"
            );
        }
    }
    #[test]
    fn error_carries_context_and_exit_code() {
        let task = TaskId::new();
        let source = DataSourceId::new();
        let err = JpaError::permission_denied("无法读取目标进程")
            .with_operation("jcmd.attach")
            .with_module("collector")
            .with_target("/Users/bob/app")
            .with_task_id(task)
            .with_datasource(source)
            .with_diagnostic("euid", "502");
        assert_eq!(err.kind(), ErrorKind::PermissionDenied);
        assert_eq!(err.exit_code(), ExitCode::PermissionDenied);
        assert_eq!(err.exit_code().as_i32(), 7);
        assert_eq!(err.context().task_id, Some(task));
        assert_eq!(err.context().datasource, Some(source));
        assert_eq!(err.context().operation.as_deref(), Some("jcmd.attach"));
        assert_eq!(err.context().diagnostic("euid"), Some("502"));
        assert!(err.to_string().contains("/Users/<user>/app"), "{err}");
    }

    #[test]
    fn cause_chain_is_preserved() {
        let io = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "eacces");
        let wrapped = JpaError::storage_failure("写入审计日志失败").with_cause(io);
        assert_eq!(wrapped.exit_code(), ExitCode::StorageFailure);
        let text = wrapped.chain_text();
        assert!(text.contains("eacces"), "{text}");
        assert!(std::error::Error::source(&wrapped).is_some());
        let from_io = JpaError::from(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "no such file",
        ));
        assert_eq!(from_io.kind(), ErrorKind::InvalidInput);
        assert_eq!(from_io.exit_code(), ExitCode::UsageError);
        assert!(
            JpaError::from(std::io::Error::other("disk full")).kind() == ErrorKind::StorageFailure
        );
    }

    #[test]
    fn partial_result_five_elements_and_code_upgrade() {
        let p = PartialResult::partial(
            vec!["chunk-3".to_string(), "chunk-7".to_string()],
            Some(U64Range::new(3, 7).unwrap()),
            vec!["事件体截断".to_string()],
        );
        assert_eq!(p.completeness, ResultCompliance::Partial);
        assert_eq!(p.failed_count(), 2);
        assert!(p.usable);
        assert_eq!(p.exit_code(), ExitCode::PartialSuccess);
        assert_eq!(p.exit_code().as_i32(), 17);

        let empty = PartialResult::empty("无可用记录");
        assert!(!empty.usable);
        assert_eq!(empty.exit_code(), ExitCode::DataIncomplete);
        assert!(PartialResult::complete().exit_code().is_success_like());

        let mut merged = p.clone();
        merged.merge(PartialResult::partial(
            vec!["chunk-9".to_string()],
            Some(U64Range::point(9)),
            vec!["时间戳缺失".to_string()],
        ));
        assert_eq!(merged.failed_count(), 3);
        assert_eq!(
            merged.affected_range,
            Some(U64Range { start: 3, end: 9 }),
            "合并后受影响范围取并集"
        );
        assert_eq!(merged.completeness, ResultCompliance::Partial);
        assert!(!ResultCompliance::Partial.is_conclusive());
        assert!(ResultCompliance::Complete.is_conclusive());
    }

    #[test]
    fn error_json_shape_is_stable() {
        let err = JpaError::corrupted_data("JFR chunk 头部损坏")
            .with_operation("parse.jfr")
            .with_partial(PartialResult::partial(
                vec!["chunk-1".to_string()],
                None,
                vec!["magic 不匹配".to_string()],
            ));
        let json = serde_json::to_string(&err).unwrap();
        assert!(
            json.contains("\"error_code\":\"PARTIAL_SUCCESS\""),
            "{json}"
        );
        assert!(json.contains("\"error_kind\":\"CORRUPTED_DATA\""), "{json}");
        assert!(json.contains("\"completeness\":\"PARTIAL\""), "{json}");
        assert!(json.contains("\"operation\":\"parse.jfr\""), "{json}");
        // with_partial 已把退出码升级为 17
        assert_eq!(err.exit_code(), ExitCode::PartialSuccess);
        let back: ErrorKind = serde_json::from_str("\"CORRUPTED_DATA\"").unwrap();
        assert_eq!(back, ErrorKind::CorruptedData);
        let code: ExitCode = serde_json::from_str("\"PARTIAL_SUCCESS\"").unwrap();
        assert_eq!(code, ExitCode::PartialSuccess);
    }

    #[test]
    fn guidance_is_present_for_all_codes() {
        for c in ExitCode::ALL {
            assert!(!c.guidance().is_empty(), "{c} 缺少用户提示");
            assert!(!c.label().is_empty());
            assert_eq!(c.to_string(), format!("{}({})", c.label(), c.as_i32()));
        }
    }
}
