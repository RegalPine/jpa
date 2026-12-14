//! 日志系统（`JPA-07-001` §13.2 字段规范、§13.3 链路命名空间、WP-P1-005）。
//!
//! 本模块解决三件事，缺一不可，否则日志无法用于诊断：
//!
//! 1. **字段规范化** —— 落到磁盘的每一行都是 §13.2 的十字段，由 [`LogFields`]
//!    构造并以 [`LogField`] 穷尽匹配渲染，取代此前自由 `serde_json::json!` 拼字段；
//! 2. **脱敏规则表驱动** —— 键名黑名单 / 路径形态 / 正则三类规则集中在 [`RedactRules`]，
//!    可由 `log.redact_extra_keys` / `log.redact_patterns` / `log.redact_paths` 扩展，
//!    并额外强制「不得默认写入完整 JVM 业务数据与敏感 Trace 属性」（[`RedactRules::is_payload_key`]）；
//! 3. **轮转** —— `tracing-appender` 只提供按天，按大小 + 数量上限由 [`SizeRotation`] 自实现。
//!
//! 注意：本节的按大小轮转是**应用自身日志**的存储治理，与 `JPA-07-005` §14.3
//! 定义的数据集分片/段文件轮转无关，两者不得互相引用对方的参数。

use std::collections::BTreeSet;
use std::fmt;
use std::fmt::Write as _;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use jpa_kernel::{DatasetId, ErrorKind, ExitCode, JpaError, TaskId, Timestamp, TraceId};
use regex::Regex;
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Layer, SubscriberExt};
use tracing_subscriber::registry::Registry;
use tracing_subscriber::EnvFilter;

use crate::config::{AppConfig, LogConfig};

// ============================================================================
// 1. 十字段（JPA-07-001 §13.2）
// ============================================================================

/// §13.2 规定的十个日志字段。
///
/// 该枚举同时是渲染循环的唯一驱动源：新增变体必须同时补 [`LogField::name`] 与
/// [`LogFields::value`] 的穷尽 `match`，否则编译失败 —— 这就是计划要求的
/// 「编译期缺字段防呆」，比运行时断言更早暴露漏字段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogField {
    /// 事件时刻（ISO-8601 UTC）
    Timestamp,
    /// 级别（trace/debug/info/warn/error）
    Level,
    /// 产生日志的组件
    Component,
    /// 业务操作名
    Operation,
    /// 关联任务
    TaskId,
    /// 关联数据集
    DatasetId,
    /// 链路标识（含命名空间，见 [`CorrelationId`]）
    CorrelationId,
    /// 耗时（毫秒，JSON 数字）
    Duration,
    /// 操作状态
    Status,
    /// 错误码（`ErrorKind` 标签，见 [`LogFields::from_error`]）
    ErrorCode,
}

impl LogField {
    /// §13.2 的规定顺序。显式写出 `[LogField; 10]`：增删变体时此处即编译失败。
    pub const ALL: [LogField; 10] = [
        LogField::Timestamp,
        LogField::Level,
        LogField::Component,
        LogField::Operation,
        LogField::TaskId,
        LogField::DatasetId,
        LogField::CorrelationId,
        LogField::Duration,
        LogField::Status,
        LogField::ErrorCode,
    ];

    /// JSON 键名。
    pub const fn name(self) -> &'static str {
        match self {
            LogField::Timestamp => "timestamp",
            LogField::Level => "level",
            LogField::Component => "component",
            LogField::Operation => "operation",
            LogField::TaskId => "task_id",
            LogField::DatasetId => "dataset_id",
            LogField::CorrelationId => "correlation_id",
            LogField::Duration => "duration",
            LogField::Status => "status",
            LogField::ErrorCode => "error_code",
        }
    }

    /// 是否按 JSON 数字渲染（仅 `duration`，其余为字符串或 `null`）。
    pub const fn is_numeric(self) -> bool {
        matches!(self, LogField::Duration)
    }
}

/// 字段数量锚点：规范若变动必须显式改这里，而不是让渲染悄悄少一个键。
const _: [(); 10] = [(); LogField::ALL.len()];

/// 十字段中 `LogFields` 实际会赋值的子集（其余键渲染为 `null`）。
/// 与 `LogField::ALL` 独立声明，二者不一致即编译失败。
const RENDERED_FIELDS: [LogField; 10] = LogField::ALL;
const _: [(); LogField::ALL.len()] = [(); RENDERED_FIELDS.len()];

/// `status` 字段的取值域。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogStatus {
    /// 已开始
    Started,
    /// 进行中
    Running,
    /// 全部成功
    Success,
    /// 部分成功
    Partial,
    /// 失败
    Failed,
    /// 已取消
    Cancelled,
    /// 被拒绝（准入/策略/预算）
    Rejected,
}

impl LogStatus {
    /// 规范文本。
    pub const fn as_str(self) -> &'static str {
        match self {
            LogStatus::Started => "started",
            LogStatus::Running => "running",
            LogStatus::Success => "success",
            LogStatus::Partial => "partial",
            LogStatus::Failed => "failed",
            LogStatus::Cancelled => "cancelled",
            LogStatus::Rejected => "rejected",
        }
    }

    /// 宽松解析（`tracing` 宏里的自由文本只有命中取值域才升格为规范字段）。
    /// 同时接受任务状态标签（JPA-07-006 §6.1），使 `status` 与任务库里的状态不漂移。
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text.trim().to_ascii_lowercase().as_str() {
            "started" | "submit" | "submitted" => LogStatus::Started,
            "created" | "validating" | "queued" => LogStatus::Started,
            "running" | "dispatched" | "executing" => LogStatus::Running,
            "scheduled" | "paused" | "cancelling" | "recoverable" => LogStatus::Running,
            "success" | "succeeded" | "completed" | "ok" => LogStatus::Success,
            "partial" | "partially_succeeded" | "partial_success" => LogStatus::Partial,
            "failed" | "failure" | "error" | "interrupted" => LogStatus::Failed,
            "cancelled" | "canceled" => LogStatus::Cancelled,
            "rejected" | "denied" => LogStatus::Rejected,
            _ => return None,
        })
    }
}

/// 一行日志的十字段载荷（§13.2）。
///
/// 构造器只收 `level / component / operation` 三个**必填**项，其余按链路推进逐步补齐；
/// 字段私有 ⇒ 无法用结构体字面量绕过构造器留下空的操作名。
#[derive(Debug, Clone)]
pub struct LogFields {
    timestamp: String,
    level: tracing::Level,
    component: String,
    operation: String,
    task_id: Option<String>,
    dataset_id: Option<String>,
    correlation_id: Option<CorrelationId>,
    duration_ms: Option<u64>,
    status: Option<LogStatus>,
    error_code: Option<String>,
}

impl LogFields {
    /// 必填三项由参数强制；时间戳在构造瞬间采集。
    pub fn new(
        level: tracing::Level,
        component: impl Into<String>,
        operation: impl Into<String>,
    ) -> Self {
        Self {
            timestamp: iso8601_utc(Timestamp::now().unix_millis()),
            level,
            component: component.into(),
            operation: operation.into(),
            task_id: None,
            dataset_id: None,
            correlation_id: None,
            duration_ms: None,
            status: None,
            error_code: None,
        }
    }

    /// `info` 级别的常用入口。
    pub fn info(component: impl Into<String>, operation: impl Into<String>) -> Self {
        Self::new(tracing::Level::INFO, component, operation)
    }

    /// 由错误构造：`error_code` 直接取 [`ErrorKind::label`]，即 P1 §3 的映射表，
    /// 不另立一套码，避免日志码与 `--json` 输出的 `error_code` 漂移。
    pub fn from_error(component: impl Into<String>, err: &JpaError) -> Self {
        let context = err.context();
        let mut fields = Self::new(
            tracing::Level::ERROR,
            component,
            context
                .operation
                .clone()
                .unwrap_or_else(|| "unknown".to_string()),
        )
        .error_code(err.kind().label())
        .status(if err.kind() == ErrorKind::Cancelled {
            LogStatus::Cancelled
        } else {
            LogStatus::Failed
        });
        if let Some(task_id) = context.task_id {
            fields = fields.task(task_id);
        }
        if let Some(datasource) = context.datasource {
            fields = fields.dataset_id_text(datasource.to_string());
        }
        fields
    }

    /// 关联任务（同时给出 `task_id ↔ correlation_id` 的正向锚点）。
    pub fn task(mut self, task_id: TaskId) -> Self {
        self.task_id = Some(task_id.to_string());
        self
    }

    /// 关联数据集。
    pub fn dataset(mut self, dataset_id: DatasetId) -> Self {
        self.dataset_id = Some(dataset_id.to_string());
        self
    }

    /// 关联数据集（文本形态，供尚未类型化的调用方使用）。
    pub fn dataset_id_text(mut self, dataset_id: impl Into<String>) -> Self {
        self.dataset_id = Some(dataset_id.into());
        self
    }

    /// 关联链路。命名空间隔离由 [`CorrelationId`] 保证。
    pub fn correlation(mut self, correlation: CorrelationId) -> Self {
        self.correlation_id = Some(correlation);
        self
    }

    /// 耗时（毫秒）。
    pub const fn duration_ms(mut self, millis: u64) -> Self {
        self.duration_ms = Some(millis);
        self
    }

    /// 操作状态。
    pub const fn status(mut self, status: LogStatus) -> Self {
        self.status = Some(status);
        self
    }

    /// 错误码。调用方给 [`ErrorKind::label`] 或跨域码，本方法只做形态校验。
    pub fn error_code(mut self, code: impl Into<String>) -> Self {
        self.error_code = Some(code.into().to_ascii_uppercase());
        self
    }

    /// 级别。
    pub const fn level(&self) -> tracing::Level {
        self.level
    }

    /// 链路标识（若已设置）。
    pub const fn correlation_id(&self) -> Option<CorrelationId> {
        self.correlation_id
    }

    /// 取某字段的文本值；`None` 表示未设置，渲染为 JSON `null`。
    /// `match` 覆盖 [`LogField`] 全部变体，是第二个编译期防呆点。
    pub fn value(&self, field: LogField) -> Option<String> {
        match field {
            LogField::Timestamp => Some(self.timestamp.clone()),
            LogField::Level => Some(self.level.as_str().to_string()),
            LogField::Component => Some(self.component.clone()),
            LogField::Operation => Some(self.operation.clone()),
            LogField::TaskId => self.task_id.clone(),
            LogField::DatasetId => self.dataset_id.clone(),
            LogField::CorrelationId => self.correlation_id.map(|c| c.render()),
            LogField::Duration => self.duration_ms.map(|ms| ms.to_string()),
            LogField::Status => self.status.map(|s| s.as_str().to_string()),
            LogField::ErrorCode => self.error_code.clone(),
        }
    }

    /// 渲染成单行 JSON：十字段恒在（未设置即 `null`），`message` 收尾，
    /// 非规范字段收进嵌套 `extra`，避免污染顶层键集。
    pub fn to_json_line(&self, message: &str, rules: &RedactRules) -> String {
        self.to_json_line_with_extra(message, rules, &[])
    }

    /// [`Self::to_json_line`] 的带附加字段版本（`tracing` 宏的自由键走这里）。
    pub fn to_json_line_with_extra(
        &self,
        message: &str,
        rules: &RedactRules,
        extra: &[(String, String)],
    ) -> String {
        let mut line = String::with_capacity(160 + message.len());
        line.push('{');
        for (index, field) in LogField::ALL.iter().enumerate() {
            if index > 0 {
                line.push(',');
            }
            let _ = write!(line, "{}:", json_escape(field.name()));
            match self.value(*field) {
                // 规范字段自身不得被正则规则改写（时间戳、级别、UUID 都是结构文本），
                // 但组件名/操作名可能带路径，故仍走键名维度脱敏。
                Some(raw) if field.is_numeric() => line.push_str(&raw),
                Some(raw) => {
                    let _ = write!(
                        line,
                        "{}",
                        json_string(&rules.apply_field(field.name(), &raw))
                    );
                }
                None => line.push_str("null"),
            }
        }
        if !extra.is_empty() {
            line.push_str(",\"extra\":{");
            for (index, (key, value)) in extra.iter().enumerate() {
                if index > 0 {
                    line.push(',');
                }
                let _ = write!(
                    line,
                    "{}:{}",
                    json_escape(key),
                    json_string(&rules.apply_field(key, value))
                );
            }
            line.push('}');
        }
        let _ = write!(line, ",\"message\":{}", json_string(&rules.apply(message)));
        line.push('}');
        line
    }

    /// 从 `tracing` 事件的字段集合补齐十字段，剩余自由键作为 `extra` 返回。
    ///
    /// 这样既保留 `tracing::info!(...)` 的写法，又保证每一行的顶层键都是 §13.2 的十个。
    pub fn from_tracing(
        target: &str,
        name: &str,
        level: tracing::Level,
        fields: &[(String, String)],
    ) -> (Self, Vec<(String, String)>) {
        let mut base = Self::new(level, target, name);
        let mut extras: Vec<(String, String)> = Vec::new();
        for (key, value) in fields {
            let text = unquote(value);
            match key.as_str() {
                "operation" | "op" => base.operation = text,
                "component" => base.component = text,
                "task_id" | "task" => base.task_id = Some(text),
                "dataset_id" | "dataset" => base.dataset_id = Some(text),
                "correlation_id" | "correlation" => {
                    if let Ok(parsed) = CorrelationId::parse(&text) {
                        base.correlation_id = Some(parsed);
                    } else {
                        extras.push((key.clone(), text));
                    }
                }
                "duration_ms" | "duration" | "elapsed_ms" => {
                    base.duration_ms = text.trim_end_matches("ms").trim().parse().ok()
                }
                "status" => {
                    if let Some(status) = LogStatus::parse(&text) {
                        base.status = Some(status);
                    } else {
                        extras.push((key.clone(), text));
                    }
                }
                "error_code" | "err_code" => base.error_code = Some(text.to_ascii_uppercase()),
                _ => extras.push((key.clone(), text)),
            }
        }
        (base, extras)
    }
}

/// 把 Unix 毫秒渲染成 ISO-8601 UTC。时钟不可读时给出显式 `unknown`，不伪造时间。
pub fn iso8601_utc(millis: Option<i64>) -> String {
    let Some(millis) = millis else {
        return "unknown".to_string();
    };
    let secs = millis.div_euclid(1000);
    let frac = millis.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rest = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{frac:03}Z",
        rest / 3600,
        (rest % 3600) / 60,
        rest % 60
    )
}

/// 同一时刻的本机时区渲染（ISO-8601 带 `±HH:MM` 偏移）。
///
/// 偏移经 [`jpa_data_format::local_offset_sec`] 从系统 TZif 数据求得；**求不到就返回
/// `None`**，由调用方把「不知道」如实传下去。写死 `+08:00` 会让整个本地列随部署环境
/// 偏移而无人察觉（与 `parser-core/src/timeconv.rs` 模块头纪律 2 同一口径）。
#[must_use]
pub fn iso8601_local(millis: i64) -> Option<String> {
    let offset = jpa_data_format::local_offset_sec(millis.checked_mul(1_000_000)?)?;
    Some(render_local(millis, offset))
}

/// 偏移由调用方给定的纯渲染档：时区数据拿不到的机器上也能把算法钉死。
fn render_local(millis: i64, offset_sec: i32) -> String {
    let local = millis + i64::from(offset_sec) * 1_000;
    let secs = local.div_euclid(1000);
    let frac = local.rem_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rest = secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let offset = i64::from(offset_sec);
    let (sign, abs) = if offset < 0 {
        ('-', -offset)
    } else {
        ('+', offset)
    };
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{frac:03}{sign}{:02}:{:02}",
        rest / 3600,
        (rest % 3600) / 60,
        rest % 60,
        abs / 3600,
        (abs % 3600) / 60,
    )
}

/// Howard Hinnant 的 `civil_from_days`：避免为日志再引入 chrono/time 依赖。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (
        if month <= 2 { year + 1 } else { year },
        month as u32,
        day as u32,
    )
}

// ============================================================================
// 2. 链路命名空间隔离（JPA-07-001 §13.3）
// ============================================================================

/// 链路命名空间。
///
/// §13.3 要求 JPA 自身产生的诊断链路（内部 Trace）与被分析 JVM 携带的分布式
/// Trace 分属两个 ID 空间：前者可以进审计与任务上下文，后者只能在关联数据集时
/// 使用。混用会让一次内部重试被误读成业务链路的一部分。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TraceNamespace {
    /// JPA 内部诊断链路
    Internal,
    /// 被分析 JVM 的分布式 Trace
    TargetJvm,
}

impl TraceNamespace {
    /// 字符串形态的命名空间标签（渲染时前置，构成 ID 空间的一部分）。
    pub const fn tag(self) -> &'static str {
        match self {
            TraceNamespace::Internal => "int",
            TraceNamespace::TargetJvm => "jvm",
        }
    }

    /// 人类可读名。
    pub const fn label(self) -> &'static str {
        match self {
            TraceNamespace::Internal => "internal",
            TraceNamespace::TargetJvm => "target-jvm",
        }
    }

    /// 由标签反查。
    pub fn from_tag(text: &str) -> Option<Self> {
        Some(match text {
            "int" | "internal" => TraceNamespace::Internal,
            "jvm" | "target-jvm" => TraceNamespace::TargetJvm,
            _ => return None,
        })
    }
}

/// 一次用户操作 / 任务生命周期的链路标识（§13.2 `correlation_id`）。
///
/// 渲染形如 `int:<uuid>` / `jvm:<uuid>`：**同一条 UUID 在不同命名空间下是两个不同
/// 的链路标识**，[`CorrelationId::same_chain`] 永不相等。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CorrelationId {
    namespace: TraceNamespace,
    id: TraceId,
    task: Option<TaskId>,
}

impl CorrelationId {
    /// 新建内部链路。
    pub fn new_internal() -> Self {
        Self {
            namespace: TraceNamespace::Internal,
            id: TraceId::new(),
            task: None,
        }
    }

    /// 为任务建立内部链路（`task_id → correlation_id` 正向锚点）。
    pub fn for_task(task_id: TaskId) -> Self {
        Self {
            task: Some(task_id),
            ..Self::new_internal()
        }
    }

    /// 包装被分析 JVM 的分布式 Trace（`JPA-02-008`）。该实例**不会**进入内部审计链。
    pub const fn from_target_trace(trace_id: TraceId) -> Self {
        Self {
            namespace: TraceNamespace::TargetJvm,
            id: trace_id,
            task: None,
        }
    }

    /// 命名空间。
    pub const fn namespace(&self) -> TraceNamespace {
        self.namespace
    }

    /// 是否内部链路。
    pub const fn is_internal(&self) -> bool {
        matches!(self.namespace, TraceNamespace::Internal)
    }

    /// 原始 UUID 形态的标识（不含命名空间标签）。
    pub const fn trace_id(&self) -> TraceId {
        self.id
    }

    /// 关联任务（反向 `correlation_id → task_id` 锚点）。
    pub const fn task(&self) -> Option<TaskId> {
        self.task
    }

    /// 内部审计链可使用的 trace：只有内部命名空间才返回 `Some`。
    /// 这是 §13.3 隔离的**唯一**出口，被分析 JVM 的 Trace 由此不可能写进审计/任务上下文。
    pub const fn audit_trace(&self) -> Option<TraceId> {
        match self.namespace {
            TraceNamespace::Internal => Some(self.id),
            TraceNamespace::TargetJvm => None,
        }
    }

    /// 数据集/调用链关联可使用的 trace：只有目标命名空间才返回 `Some`。
    /// 内部链路由此不可能被当成被分析 JVM 的分布式 Trace 落进关联表。
    pub const fn target_trace(&self) -> Option<TraceId> {
        match self.namespace {
            TraceNamespace::TargetJvm => Some(self.id),
            TraceNamespace::Internal => None,
        }
    }

    /// 是否同一条链路：命名空间与 ID 都必须相同。
    pub fn same_chain(&self, other: &Self) -> bool {
        self.namespace == other.namespace && self.id == other.id
    }

    /// 断言两条链路同命名空间，否则给出可诊断的错误（跨命名空间串链必须显式失败）。
    pub fn assert_same_namespace(&self, other: &Self) -> Result<(), JpaError> {
        if self.namespace == other.namespace {
            return Ok(());
        }
        Err(JpaError::with_kind(
            ErrorKind::InvalidInput,
            format!(
                "链路命名空间不一致：{} 与 {} 不得混用同一 ID 空间",
                self.namespace.label(),
                other.namespace.label()
            ),
        )
        .with_operation("telemetry.correlation.assert")
        .with_exit_code(ExitCode::UsageError)
        .with_diagnostic("attempted", other.render())
        .with_diagnostic("expected_namespace", self.namespace.label()))
    }

    /// 渲染为带命名空间标签的文本。
    pub fn render(&self) -> String {
        format!("{}:{}", self.namespace.tag(), self.id)
    }

    /// 反解析：缺标签即拒绝，避免调用方把裸 UUID 当成内部链路塞进来。
    pub fn parse(text: &str) -> Result<Self, JpaError> {
        let (tag, rest) = text.split_once(':').ok_or_else(|| {
            JpaError::invalid_input("correlation_id 必须带命名空间标签（int: / jvm:）")
                .with_operation("telemetry.correlation.parse")
                .with_input(text)
        })?;
        let namespace = TraceNamespace::from_tag(tag).ok_or_else(|| {
            JpaError::invalid_input(format!("未知的链路命名空间: {tag}"))
                .with_operation("telemetry.correlation.parse")
                .with_input(text)
        })?;
        let id = TraceId::parse(rest)?;
        Ok(Self {
            namespace,
            id,
            task: None,
        })
    }
}

impl fmt::Display for CorrelationId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.render())
    }
}

// ============================================================================
// 3. 脱敏规则表（三类 + 业务数据过滤器）
// ============================================================================

/// 内置键名黑名单。
const BUILTIN_SENSITIVE_KEYS: [&str; 9] = [
    "token",
    "access_token",
    "refresh_token",
    "password",
    "passwd",
    "secret",
    "authorization",
    "api_key",
    "apikey",
];

/// 内置路径形态前缀（第一段用户名替换为 `<user>`）。
const USER_PATH_PREFIXES: [&str; 4] = ["/Users/", "/home/", "/export/home/", "C:\\Users\\"];

/// 裸用户名形态的键（值即身份）。
const IDENTITY_KEYS: [&str; 4] = ["user", "principal", "owner", "uid_name"];

/// 「完整 JVM 业务数据」形态的键：默认不得写入日志（§13.2 末句）。
const JVM_PAYLOAD_KEYS: [&str; 10] = [
    "command_line",
    "cmdline",
    "jvm_args",
    "agent_args",
    "heap_dump",
    "object_graph",
    "dominator_tree",
    "retained_set",
    "thread_dump",
    "jfr_chunk",
];

/// 「敏感 Trace 属性」形态的键：HTTP 报文、对端地址、请求头等。
const TRACE_ATTR_KEYS: [&str; 8] = [
    "attributes",
    "metadata",
    "payload",
    "body",
    "http_request",
    "http_response",
    "http_headers",
    "peer",
];

/// 单字段取值的长度硬上限。完整堆对象/调用栈这类取值先截断再脱敏，
/// 保证「默认不整段写入被分析进程数据」即便规则表未命中也成立。
pub const MAX_VALUE_LEN: usize = 512;

/// 规则表驱动的脱敏集合：键名黑名单 / 路径形态 / 正则三类。
///
/// 非法正则不静默丢弃，而是进 [`RedactRules::rejected_patterns`]，由初始化报告
/// 暴露——「配了但没生效」比「没配」更危险。
#[derive(Clone)]
pub struct RedactRules {
    keys: BTreeSet<String>,
    payload_keys: BTreeSet<String>,
    patterns: Vec<(String, Regex)>,
    rejected_patterns: Vec<String>,
    redact_paths: bool,
    redact_payload: bool,
    max_value_len: usize,
}

impl fmt::Debug for RedactRules {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RedactRules")
            .field("keys", &self.keys.len())
            .field("payload_keys", &self.payload_keys.len())
            .field(
                "patterns",
                &self.patterns.iter().map(|(p, _)| p).collect::<Vec<_>>(),
            )
            .field("rejected_patterns", &self.rejected_patterns)
            .field("redact_paths", &self.redact_paths)
            .field("redact_payload", &self.redact_payload)
            .field("max_value_len", &self.max_value_len)
            .finish_non_exhaustive()
    }
}

impl RedactRules {
    /// 内置规则集（无配置时的缺省，也是 [`redact`] 的实现基座）。
    pub fn builtin() -> Self {
        Self {
            keys: BUILTIN_SENSITIVE_KEYS.iter().map(|k| compact(k)).collect(),
            payload_keys: JVM_PAYLOAD_KEYS
                .iter()
                .chain(TRACE_ATTR_KEYS.iter())
                .map(|k| compact(k))
                .collect(),
            patterns: Vec::new(),
            rejected_patterns: Vec::new(),
            redact_paths: true,
            redact_payload: true,
            max_value_len: MAX_VALUE_LEN,
        }
    }

    /// 由 `log.*` 配置扩展规则集（内置规则不可被配置移除，只能追加/收紧）。
    pub fn from_config(log: &LogConfig) -> Self {
        let mut rules = Self::builtin();
        for key in &log.redact_extra_keys {
            rules.keys.insert(compact(key));
        }
        let (compiled, rejected) = compile_patterns(&log.redact_patterns);
        rules.patterns = compiled;
        rules.rejected_patterns = rejected;
        // 关闭路径形态脱敏只影响「路径」这一类，键名与正则类不受影响。
        rules.redact_paths = log.redact_paths;
        rules.redact_payload = log.redact_payload;
        rules
    }

    /// 编译失败的正则（不生效的规则，必须可见）。
    pub fn rejected_patterns(&self) -> &[String] {
        &self.rejected_patterns
    }

    /// 生效的正则规则文本。
    pub fn patterns(&self) -> Vec<&str> {
        self.patterns.iter().map(|(p, _)| p.as_str()).collect()
    }

    /// 是否路径形态脱敏开启。
    pub const fn redact_paths(&self) -> bool {
        self.redact_paths
    }

    /// 是否业务数据过滤器开启。
    pub const fn redact_payload(&self) -> bool {
        self.redact_payload
    }

    /// 单字段取值长度上限。
    pub const fn max_value_len(&self) -> usize {
        self.max_value_len
    }

    /// 键名是否命中黑名单（去下划线/连字符并小写后比对）。
    pub fn is_sensitive_key(&self, key: &str) -> bool {
        self.keys.contains(&compact(key))
    }

    /// 键名是否属于「完整 JVM 业务数据 / 敏感 Trace 属性」。
    pub fn is_payload_key(&self, key: &str) -> bool {
        self.payload_keys.contains(&compact(key))
    }

    /// 键名维度：黑名单整值屏蔽 → 业务数据过滤 → 长度截断 → 文本形态脱敏。
    pub fn apply_field(&self, key: &str, value: &str) -> String {
        if self.is_sensitive_key(key) {
            return MASK.to_string();
        }
        if self.redact_payload && self.is_payload_key(key) {
            return format!("<redacted:{key}>");
        }
        let clipped = clip(value, self.max_value_len);
        self.apply(&clipped)
    }

    /// 文本形态：路径 → 身份键 → 敏感键值 → JSON 键值 → 正则。
    pub fn apply(&self, text: &str) -> String {
        let mut out = text.to_string();
        if self.redact_paths {
            for prefix in USER_PATH_PREFIXES {
                out = redact_user_segments(&out, prefix);
            }
        }
        for key in IDENTITY_KEYS {
            out = redact_kv(&out, key, false);
        }
        for key in &self.keys {
            // 黑名单以压缩形态存储，此处还原为原始拼写做 `k=v` 匹配。
            out = redact_kv(&out, key, true);
        }
        out = mask_json_secrets(&out, self);
        for (_, pattern) in &self.patterns {
            out = pattern.replace_all(&out, MASK).into_owned();
        }
        out
    }
}

/// 屏蔽占位符。
const MASK: &str = "***";

/// 压缩键名：去下划线/连字符并小写，使 `access_token` / `accessToken` 命中同一规则。
fn compact(key: &str) -> String {
    key.chars()
        .filter(|c| *c != '_' && *c != '-' && *c != '.')
        .collect::<String>()
        .to_ascii_lowercase()
}

/// 超长取值截断，保留长度信息以便诊断「为什么这里被截了」。
fn clip(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value.to_string();
    }
    let head: String = value.chars().take(limit).collect();
    let total = value.chars().count();
    format!("{head}…<truncated:{total}>")
}

/// 编译正则规则，非法者进拒绝清单。
fn compile_patterns(patterns: &[String]) -> (Vec<(String, Regex)>, Vec<String>) {
    let mut compiled = Vec::with_capacity(patterns.len());
    let mut rejected = Vec::new();
    for text in patterns {
        match Regex::new(text) {
            Ok(regex) => compiled.push((text.clone(), regex)),
            Err(_) => rejected.push(text.clone()),
        }
    }
    (compiled, rejected)
}

/// 去掉 `tracing` 以 `{:?}` 记录时附加的引号。
fn unquote(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        trimmed[1..trimmed.len() - 1].to_string()
    } else {
        trimmed.to_string()
    }
}

/// 内置规则集缓存：`redact` 是热路径，不能每次重新编译规则。
fn builtin_rules() -> &'static RedactRules {
    static RULES: OnceLock<RedactRules> = OnceLock::new();
    RULES.get_or_init(RedactRules::builtin)
}

/// 对任意文本做脱敏（内置规则）。这是历史 API 的唯一出口，禁止绕过。
pub fn redact(input: &str) -> String {
    builtin_rules().apply(input)
}

/// 屏蔽 JSON 形态的 `"key":"value"`，键名按压缩形态比对规则表。
fn mask_json_secrets(input: &str, rules: &RedactRules) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open) = rest.find('"') {
        out.push_str(&rest[..open + 1]);
        let after_key = &rest[open + 1..];
        let Some(close) = after_key.find('"') else {
            out.push_str(after_key);
            return out;
        };
        let key = &after_key[..close];
        out.push_str(key);
        out.push('"');
        let tail = &after_key[close + 1..];
        let skewed = tail.trim_start();
        if !skewed.starts_with(':') {
            out.push_str(tail);
            return out;
        }
        let colon = tail.len() - skewed.len();
        out.push_str(&tail[..colon + 1]);
        let after_colon = &skewed[1..];
        let lead = after_colon.len() - after_colon.trim_start().len();
        out.push_str(&after_colon[..lead]);
        let body = &after_colon[lead..];
        let hit =
            rules.is_sensitive_key(key) || (rules.redact_payload && rules.is_payload_key(key));
        if let Some(inner) = body.strip_prefix('"') {
            if let Some(end) = inner.find('"') {
                if hit {
                    out.push_str("\"***\"");
                } else {
                    out.push('"');
                    out.push_str(&inner[..end]);
                    out.push('"');
                }
                rest = &inner[end + 1..];
                continue;
            }
        }
        out.push_str(body);
        return out;
    }
    out.push_str(rest);
    out
}

/// 把 `prefix` 后紧跟的第一段路径替换为 `<user>`。
fn redact_user_segments(input: &str, prefix: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find(prefix) {
        let (before, after) = rest.split_at(idx + prefix.len());
        out.push_str(before);
        let end = after
            .find(['/', '\\', '"', '\'', ' ', ',', ']'])
            .unwrap_or(after.len());
        if end > 0 {
            out.push_str("<user>");
        }
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

/// 屏蔽 `key=value` 形态的取值。`loose` 为真时忽略大小写与下划线。
fn redact_kv(input: &str, key: &str, loose: bool) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    let needles = if loose {
        vec![key.to_string(), format!("{key}_"), key.to_uppercase()]
    } else {
        vec![key.to_string()]
    };
    while let Some(idx) = needles.iter().filter_map(|n| rest.find(n)).min() {
        let matched_len = needles
            .iter()
            .filter(|n| rest.find(n.as_str()) == Some(idx))
            .map(|needle| needle.len())
            .max()
            .unwrap_or(key.len());
        let after_eq = idx + matched_len;
        let Some(sep) = rest[after_eq..].chars().next() else {
            break;
        };
        if sep != '=' && sep != ':' {
            // 不是键值形态，原样保留后继续扫描
            let cut = idx + matched_len;
            out.push_str(&rest[..cut]);
            rest = &rest[cut..];
            continue;
        }
        let value_start = after_eq + 1;
        let end = rest[value_start..]
            .find([' ', ',', ';', '"', '\'', '}'])
            .map(|rel| value_start + rel)
            .unwrap_or(rest.len());
        out.push_str(&rest[..value_start]);
        out.push_str("\"***\"");
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// 把一次 `tracing` 事件渲染成 JSON 行（十字段 + extra + message）。
fn render_line(
    meta: &tracing::Metadata<'_>,
    visitor: &EventVisitor,
    rules: &RedactRules,
) -> String {
    let (fields, extra) =
        LogFields::from_tracing(meta.target(), meta.name(), *meta.level(), &visitor.fields);
    fields.to_json_line_with_extra(visitor.message.as_deref().unwrap_or(""), rules, &extra)
}

#[derive(Default)]
struct EventVisitor {
    message: Option<String>,
    fields: Vec<(String, String)>,
}

impl Visit for EventVisitor {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        match field.name() {
            "message" => self.message = Some(format!("{value:?}")),
            "time" | "timestamp" => {}
            other => self.fields.push((other.to_string(), format!("{value:?}"))),
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "message" => self.message = Some(value.to_string()),
            other => self.fields.push((other.to_string(), value.to_string())),
        }
    }
}

fn json_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 2);
    out.push('"');
    for ch in raw.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_string(raw: &str) -> String {
    json_escape(raw)
}

// ============================================================================
// 4. 轮转：按大小 + 按数量上限（tracing-appender 只有按天，故自实现）
// ============================================================================

/// 轮转策略。`tracing-appender` 只提供按天，按大小/数量上限必须自实现。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RotationMode {
    /// 单文件超过 `max_bytes` 即切换，历史文件不超过 `keep_files` 个
    Size {
        /// 单文件字节上限
        max_bytes: u64,
        /// 保留的历史文件数
        keep_files: usize,
    },
    /// 按天切换（保留旧行为，`log.rotate_by_size = false` 时启用）
    Daily,
}

/// 按大小轮转 + 数量上限的日志写入器。
///
/// 命名：`jpa.log` 为当前文件，轮转时依次 `jpa.log.1 → .2 → …`，超出
/// `keep_files` 的最老文件在轮转前删除。数量上限因此天然成立，无需后台清理线程。
pub struct SizeRotation {
    dir: PathBuf,
    prefix: String,
    max_bytes: u64,
    keep_files: usize,
    file: std::fs::File,
    written: u64,
    rotations: u64,
}

impl fmt::Debug for SizeRotation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SizeRotation")
            .field("dir", &self.dir)
            .field("prefix", &self.prefix)
            .field("max_bytes", &self.max_bytes)
            .field("keep_files", &self.keep_files)
            .field("written", &self.written)
            .field("rotations", &self.rotations)
            .finish_non_exhaustive()
    }
}

impl SizeRotation {
    /// 打开（或创建）当前日志文件。已存在时以追加方式接管，并按磁盘实况初始化计数。
    pub fn new(
        dir: &Path,
        prefix: &str,
        max_bytes: u64,
        keep_files: usize,
    ) -> Result<Self, JpaError> {
        std::fs::create_dir_all(dir).map_err(storage_error("telemetry.rotation.new"))?;
        let path = dir.join(prefix);
        let file = open_append(&path)?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self {
            dir: dir.to_path_buf(),
            prefix: prefix.to_string(),
            max_bytes: max_bytes.max(1),
            // keep_files = 0 会让轮转无历史可留，退化为 1（配置校验已要求 > 0）
            keep_files: keep_files.max(1),
            file,
            written,
            rotations: 0,
        })
    }

    /// 当前写入文件。
    pub fn current_path(&self) -> PathBuf {
        self.dir.join(&self.prefix)
    }

    /// 第 `index` 个历史文件（1 起）。
    pub fn history_path(&self, index: usize) -> PathBuf {
        self.dir.join(format!("{}.{}", self.prefix, index))
    }

    /// 已写入当前文件的字节数。
    pub const fn written(&self) -> u64 {
        self.written
    }

    /// 已发生轮转次数。
    pub const fn rotations(&self) -> u64 {
        self.rotations
    }

    /// 现存历史文件（按序号升序）。
    pub fn history_files(&self) -> Vec<PathBuf> {
        (1..=self.keep_files)
            .map(|index| self.history_path(index))
            .filter(|path| path.exists())
            .collect()
    }

    /// 本条写入是否会突破上限。
    pub const fn needs_rotation(&self, incoming: usize) -> bool {
        self.written.saturating_add(incoming as u64) > self.max_bytes
    }

    /// 立即轮转，返回归档后的文件名。
    pub fn rotate(&mut self) -> io::Result<PathBuf> {
        // 先腾出最老一格：删掉第 keep_files 个，再把 .n 逐个后移。
        let oldest = self.history_path(self.keep_files);
        if oldest.exists() {
            std::fs::remove_file(&oldest)?;
        }
        for index in (1..self.keep_files).rev() {
            let from = self.history_path(index);
            if from.exists() {
                std::fs::rename(&from, self.history_path(index + 1))?;
            }
        }
        self.file.flush()?;
        let current = self.current_path();
        let archive = self.history_path(1);
        if current.exists() {
            std::fs::rename(&current, &archive)?;
        }
        self.file = open_append(&current)?;
        self.written = 0;
        self.rotations += 1;
        Ok(archive)
    }
}

impl Write for SizeRotation {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.needs_rotation(buf.len()) {
            self.rotate()?;
        }
        let sent = self.file.write(buf)?;
        self.written = self.written.saturating_add(sent as u64);
        Ok(sent)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// 以追加方式打开文件，失败统一包装为存储故障。
fn open_append(path: &Path) -> io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
}

/// 创建目录一类的失败包装。
fn storage_error(operation: &'static str) -> impl Fn(std::io::Error) -> JpaError {
    move |err| {
        JpaError::with_kind(ErrorKind::StorageFailure, "无法准备日志文件")
            .with_operation(operation)
            .with_exit_code(ExitCode::StorageFailure)
            .with_cause(err)
    }
}

/// 写入器后端。
enum Writer {
    Size(SizeRotation),
    Daily(tracing_appender::rolling::RollingFileAppender),
}

impl Writer {
    fn stats(&self, fallback: &Path) -> WriterStats {
        match self {
            Writer::Size(rotation) => WriterStats {
                written_bytes: rotation.written(),
                rotations: rotation.rotations(),
                history_files: rotation.history_files(),
                log_file: rotation.current_path(),
            },
            Writer::Daily(_) => WriterStats {
                written_bytes: 0,
                rotations: 0,
                history_files: Vec::new(),
                log_file: newest_matching(fallback, log_file_prefix())
                    .unwrap_or_else(|| fallback.join(log_file_prefix())),
            },
        }
    }
}

impl Write for Writer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Writer::Size(rotation) => rotation.write(buf),
            Writer::Daily(appender) => appender.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Writer::Size(rotation) => rotation.flush(),
            Writer::Daily(appender) => appender.flush(),
        }
    }
}

/// 目录内匹配前缀的最新文件（按天轮转时当前文件名含日期，需实扫）。
fn newest_matching(dir: &Path, prefix: &str) -> Option<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().starts_with(prefix))
                .unwrap_or(false)
        })
        .collect();
    found.sort();
    found.pop()
}

/// 写入端实况。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriterStats {
    /// 当前文件已写字节
    pub written_bytes: u64,
    /// 轮转次数
    pub rotations: u64,
    /// 现存历史文件
    pub history_files: Vec<PathBuf>,
    /// 当前文件路径
    pub log_file: PathBuf,
}

// ============================================================================
// 5. 落地端、Layer 与初始化
// ============================================================================

/// 落地端：写入器 + 规则表 + 可选 stderr 副本。
struct Sink {
    writer: Writer,
    stderr: bool,
    rules: RedactRules,
    rotation: RotationMode,
    log_dir: PathBuf,
}

impl Sink {
    fn write_line(&mut self, line: &str) {
        let _ = writeln!(self.writer, "{line}");
        let _ = self.writer.flush();
        if self.stderr {
            let _ = writeln!(std::io::stderr(), "{line}");
        }
    }
}

/// 显式结构化日志出口。测试与需要指定落点的调用方用它；全局版本见 [`emit`]。
#[derive(Clone)]
pub struct LogWriter {
    sink: Arc<Mutex<Sink>>,
}

impl LogWriter {
    /// 按配置创建落地端（不安装为全局）。
    pub fn new(config: &AppConfig, stderr: bool) -> Result<Self, JpaError> {
        std::fs::create_dir_all(&config.log_dir).map_err(storage_error("telemetry.init"))?;
        let rules = RedactRules::from_config(&config.log);
        let (writer, rotation) = if config.log.rotate_by_size {
            (
                Writer::Size(SizeRotation::new(
                    &config.log_dir,
                    log_file_prefix(),
                    config.log.max_bytes,
                    config.log.keep_files,
                )?),
                RotationMode::Size {
                    max_bytes: config.log.max_bytes,
                    keep_files: config.log.keep_files,
                },
            )
        } else {
            (
                Writer::Daily(tracing_appender::rolling::daily(
                    &config.log_dir,
                    log_file_prefix(),
                )),
                RotationMode::Daily,
            )
        };
        Ok(Self {
            sink: Arc::new(Mutex::new(Sink {
                writer,
                stderr,
                rules,
                rotation,
                log_dir: config.log_dir.clone(),
            })),
        })
    }

    /// 写一行十字段日志，返回实际落盘的 JSON 文本。
    pub fn emit(&self, fields: &LogFields, message: &str) -> String {
        let mut guard = self.lock();
        let line = fields.to_json_line(message, &guard.rules);
        guard.write_line(&line);
        line
    }

    /// 写入实况。
    pub fn stats(&self) -> WriterStats {
        let guard = self.lock();
        guard.writer.stats(&guard.log_dir)
    }

    /// 轮转策略。
    pub fn rotation(&self) -> RotationMode {
        self.lock().rotation
    }

    /// 规则表摘要（非法正则等在此可见）。
    pub fn rejected_patterns(&self) -> Vec<String> {
        self.lock().rules.rejected_patterns().to_vec()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Sink> {
        self.sink
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// `tracing` 事件的轮转 + 脱敏 Layer。
struct RedactingLayer {
    writer: LogWriter,
}

impl<S> Layer<S> for RedactingLayer
where
    S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
{
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut visitor = EventVisitor::default();
        event.record(&mut visitor);
        let mut guard = self.writer.lock();
        let line = render_line(event.metadata(), &visitor, &guard.rules);
        guard.write_line(&line);
    }
}

impl LogWriter {
    /// 字段取值长度上限（规则表实况）。
    pub fn max_value_len(&self) -> usize {
        self.lock().rules.max_value_len()
    }

    /// 生效的正则规则文本。
    pub fn patterns(&self) -> Vec<String> {
        self.lock()
            .rules
            .patterns()
            .iter()
            .map(|p| p.to_string())
            .collect()
    }
}

/// 全局落地端。后一次 [`init`] 会替换前一次，`emit` 始终写到最新初始化的落点。
static SINK: OnceLock<Mutex<Option<LogWriter>>> = OnceLock::new();

fn global_sink() -> &'static Mutex<Option<LogWriter>> {
    SINK.get_or_init(|| Mutex::new(None))
}

/// 用全局落地端写一行十字段日志；未初始化返回 `false`。
pub fn emit(fields: &LogFields, message: &str) -> bool {
    let guard = global_sink().lock().unwrap_or_else(|p| p.into_inner());
    match guard.as_ref() {
        Some(writer) => {
            writer.emit(fields, message);
            true
        }
        None => false,
    }
}

/// 当前全局落地端（未初始化则 `None`）。
pub fn global_writer() -> Option<LogWriter> {
    global_sink()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// 已知组件名（crate 名）。`log.components.<name>` 即取此名，
/// 实际匹配的 tracing target 由 [`target_prefix`] 转换（`-` → `_`）。
pub const COMPONENT_TARGETS: [&str; 9] = [
    "jpa-kernel",
    "jpa-domain",
    "jpa-contracts",
    "jpa-task",
    "jpa-security",
    "jpa-audit",
    "jpa-application",
    "jpa-app-cli",
    "jpa-app-desktop",
];

/// 组件名 → tracing target 前缀。
pub fn target_prefix(component: &str) -> String {
    component.replace('-', "_")
}

/// 组件名是否已知（允许 `jpa-task::scheduler` 这类子模块写法）。
pub fn is_known_component(component: &str) -> bool {
    let head = component.split([':', '.']).next().unwrap_or(component);
    COMPONENT_TARGETS.contains(&head)
}

/// 级别策略的生成结果，供 `doctor`/测试观察「配了什么、生效了什么」。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogFilterPlan {
    /// 最终交给 EnvFilter 的指令串
    pub directives: Vec<String>,
    /// 命中已知组件清单的项
    pub applied: Vec<String>,
    /// 未命中已知组件清单的项（仍会生效为自由 target 指令，但要可见）
    pub unknown: Vec<String>,
}

/// 由 `log_level` + `log.components` 生成 EnvFilter 指令集（`JPA-07-001` §13.1）。
///
/// 首项是全局默认级别，后面按组件覆盖；`EnvFilter` 自身按 target 前缀长度优先，
/// 所以 `jpa_task=trace` 会盖住 `info`，不需要额外排序。
pub fn component_directives(config: &AppConfig) -> LogFilterPlan {
    let mut plan = LogFilterPlan {
        directives: vec![config.log_level.clone()],
        ..LogFilterPlan::default()
    };
    for (component, level) in &config.log.components {
        let directive = format!("{}={level}", target_prefix(component));
        if is_known_component(component) {
            plan.applied.push(component.clone());
        } else {
            plan.unknown.push(component.clone());
        }
        plan.directives.push(directive);
    }
    plan
}

/// 用配置构造过滤器。
pub fn build_filter(config: &AppConfig) -> Result<(EnvFilter, LogFilterPlan), JpaError> {
    let plan = component_directives(config);
    let filter = EnvFilter::try_new(plan.directives.join(",")).map_err(|err| {
        JpaError::with_kind(ErrorKind::InvalidInput, format!("日志级别非法: {err}"))
            .with_operation("telemetry.init")
            .with_exit_code(ExitCode::ConfigError)
    })?;
    Ok((filter, plan))
}

/// 初始化诊断报告（§13.1/§13.2 的所有可观察项都在这）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogInitReport {
    /// 落地文件
    pub log_file: PathBuf,
    /// 轮转策略
    pub rotation: RotationMode,
    /// 生效的 EnvFilter 指令
    pub directives: Vec<String>,
    /// 命中已知组件的级别覆盖
    pub applied_components: Vec<String>,
    /// 未命中已知组件的级别覆盖
    pub unknown_components: Vec<String>,
    /// 编译失败因而未生效的脱敏正则
    pub rejected_patterns: Vec<String>,
    /// 单字段取值长度上限
    pub max_value_len: usize,
    /// 是否同时输出到 stderr
    pub stderr: bool,
}

/// 日志初始化句柄。
#[derive(Debug, Clone)]
pub struct TelemetryGuard {
    report: LogInitReport,
    subscriber_installed: bool,
}

impl TelemetryGuard {
    /// 幂等标记：重复初始化时全局订阅者已存在。
    pub const ALREADY_INSTALLED: &'static str = "already-installed";

    /// 初始化报告。
    pub fn report(&self) -> &LogInitReport {
        &self.report
    }

    /// 全局订阅者是否由本次调用安装（`false` 表示沿用既有订阅者）。
    pub const fn subscriber_installed(&self) -> bool {
        self.subscriber_installed
    }
}

/// 不安装全局订阅者的前提下给出日志配置生效预览（`doctor` 用）。
///
/// 诊断与初始化必须走同一条代码路径，否则「自检说正常」与「实际生效」会各自演进。
pub fn preview(config: &AppConfig) -> Result<LogInitReport, JpaError> {
    // 刻意构造一次 EnvFilter：能构造成功才说明指令集合法（过滤器本身随即丢弃）。
    let (_filter, plan) = build_filter(config)?;
    let rules = RedactRules::from_config(&config.log);
    let rotation = if config.log.rotate_by_size {
        RotationMode::Size {
            max_bytes: config.log.max_bytes,
            keep_files: config.log.keep_files,
        }
    } else {
        RotationMode::Daily
    };
    Ok(LogInitReport {
        // 按天模式的当前文件名含日期，取目录里实况最新的。
        log_file: match &rotation {
            RotationMode::Size { .. } => config.log_dir.join(log_file_prefix()),
            RotationMode::Daily => newest_matching(&config.log_dir, log_file_prefix())
                .unwrap_or_else(|| config.log_dir.join(log_file_prefix())),
        },
        rotation,
        directives: plan.directives,
        applied_components: plan.applied,
        unknown_components: plan.unknown,
        rejected_patterns: rules.rejected_patterns().to_vec(),
        max_value_len: rules.max_value_len(),
        stderr: false,
    })
}

/// 安装全局订阅者与全局落地端，返回句柄与报告。
pub fn init_report(config: &AppConfig, stderr: bool) -> Result<TelemetryGuard, JpaError> {
    let (filter, plan) = build_filter(config)?;
    let writer = LogWriter::new(config, stderr)?;
    let stats = writer.stats();
    let report = LogInitReport {
        log_file: stats.log_file,
        rotation: writer.rotation(),
        directives: plan.directives,
        applied_components: plan.applied,
        unknown_components: plan.unknown,
        rejected_patterns: writer.rejected_patterns(),
        max_value_len: writer.max_value_len(),
        stderr,
    };
    *global_sink()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(writer.clone());
    let subscriber = Registry::default()
        .with(filter)
        .with(RedactingLayer { writer });
    let installed = tracing::subscriber::set_global_default(subscriber).is_ok();
    Ok(TelemetryGuard {
        report,
        subscriber_installed: installed,
    })
}

/// 安装全局订阅者。重复调用视为成功（CLI 与测试可能多次初始化）。
pub fn init(config: &AppConfig, stderr: bool) -> Result<TelemetryGuard, JpaError> {
    init_report(config, stderr)
}

/// 供测试与自检使用：返回轮转文件名前缀。
pub fn log_file_prefix() -> &'static str {
    "jpa.log"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> RedactRules {
        RedactRules::builtin()
    }

    fn text(value: &serde_json::Value, key: &str) -> String {
        value[key].as_str().unwrap_or_default().to_string()
    }

    #[test]
    fn user_paths_are_masked() {
        assert_eq!(redact("/Users/alice/app.jar"), "/Users/<user>/app.jar");
        assert_eq!(redact("/home/bob/.jpa/x"), "/home/<user>/.jpa/x");
        assert_eq!(redact("C:\\Users\\bob\\a"), "C:\\Users\\<user>\\a");
        assert!(redact("no secrets here").contains("no secrets here"));
    }

    #[test]
    fn token_shaped_fields_are_masked() {
        let masked = redact("token=ghp_0123456789ABCDEF");
        assert!(!masked.contains("ghp_0123456789"), "{masked}");
        let json = redact(r#"{"access_token":"abcdef","keep":"yes"}"#);
        assert!(!json.contains("abcdef"), "{json}");
        assert!(json.contains("\"keep\":\"yes\""), "{json}");
    }

    #[test]
    fn json_line_has_exactly_the_ten_spec_fields() {
        // §13.2：每行顶层键 = 十字段 + message，未设置的字段是 null 而不是缺键。
        let line = LogFields::info("jpa-task", "task.submit").to_json_line("已提交", &rules());
        let value: serde_json::Value = serde_json::from_str(&line).expect("必须是合法 JSON");
        let mut got: Vec<String> = value.as_object().expect("对象").keys().cloned().collect();
        let mut want: Vec<String> = LogField::ALL
            .iter()
            .map(|field| field.name().to_string())
            .collect();
        want.push("message".to_string());
        got.sort();
        want.sort();
        assert_eq!(got, want, "顶层键集合必须与规范一致");
        for field in LogField::ALL {
            match field {
                LogField::Timestamp
                | LogField::Level
                | LogField::Component
                | LogField::Operation => assert!(
                    value[field.name()].is_string(),
                    "必填字段 {} 不得为 null",
                    field.name()
                ),
                other => assert!(value[other.name()].is_null(), "{:?} 未设置应为 null", other),
            }
        }
        assert_eq!(text(&value, "level"), "INFO");
    }

    #[test]
    fn iso8601_utc_renders_known_instants() {
        assert_eq!(
            iso8601_utc(Some(1_609_459_200_000)),
            "2021-01-01T00:00:00.000Z"
        );
        assert_eq!(
            iso8601_utc(Some(1_700_000_000_500)),
            "2023-11-14T22:13:20.500Z"
        );
        assert_eq!(
            iso8601_utc(Some(1_000_000_000_000)),
            "2001-09-09T01:46:40.000Z"
        );
        assert_eq!(iso8601_utc(None), "unknown", "时钟不可读必须显式承认");
    }

    #[test]
    fn the_local_rendering_shifts_the_wall_clock_and_labels_the_offset() {
        // 偏移走入参，因此在没有任何时区数据的机器上也能把算法钉死
        assert_eq!(
            render_local(1_609_459_200_000, 8 * 3600),
            "2021-01-01T08:00:00.000+08:00"
        );
        assert_eq!(
            render_local(1_609_459_200_000, 0),
            "2021-01-01T00:00:00.000+00:00"
        );
        // 负偏移且半小时档：墙钟必须回退到前一天
        assert_eq!(
            render_local(1_609_459_200_000, -(5 * 3600 + 1800)),
            "2020-12-31T18:30:00.000-05:30"
        );
        // +14:00 是现实最东档，正好压住跨日进位
        assert_eq!(
            render_local(1_609_459_200_000, 14 * 3600),
            "2021-01-01T14:00:00.000+14:00"
        );
    }

    #[test]
    fn a_local_column_either_absents_or_agrees_with_the_utc_instant() {
        // 本机有无时区数据都不得红：有就要形态合法，且不得抄 UTC 墙钟贴个假偏移
        let Some(text) = iso8601_local(1_609_459_200_000) else {
            return;
        };
        assert!(!text.ends_with('Z'), "本地列不得沿用 Z 后缀：{text}");
        let (wall, offset) = text.split_at(text.len() - 6);
        assert!(
            matches!(offset.as_bytes(), [b'+' | b'-', h1, h2, b':', m1, m2]
                if h1.is_ascii_digit() && h2.is_ascii_digit() && m1.is_ascii_digit() && m2.is_ascii_digit()),
            "偏移形态不合法：{offset}"
        );
        assert!(
            offset[1..3].parse::<u32>().unwrap_or(99) <= 14
                && offset[4..6].parse::<u32>().unwrap_or(99) < 60,
            "偏移越界：{offset}"
        );
        if &offset[1..5] != "00:00" {
            assert_ne!(
                &wall[11..19],
                "00:00:00",
                "非零偏移下墙钟不得仍等于 UTC：{text}"
            );
        }
    }

    #[test]
    fn status_field_covers_task_state_labels() {
        // `status` 必须能从任务库的状态标签直接得到，否则两边会各自演进。
        let cases = [
            ("CREATED", LogStatus::Started),
            ("QUEUED", LogStatus::Started),
            ("SCHEDULED", LogStatus::Running),
            ("CANCELLING", LogStatus::Running),
            ("COMPLETED", LogStatus::Success),
            ("INTERRUPTED", LogStatus::Failed),
            ("CANCELLED", LogStatus::Cancelled),
            ("REJECTED", LogStatus::Rejected),
        ];
        for (label, expected) in cases {
            assert_eq!(LogStatus::parse(label), Some(expected), "{label}");
        }
        assert_eq!(
            LogStatus::parse("whatever"),
            None,
            "未命中取值域不得强行升格"
        );
    }

    #[test]
    fn error_code_is_injected_from_error_kind() {
        let err = JpaError::resource_exhausted("内存预算耗尽")
            .with_operation("storage.write")
            .with_task_id(TaskId::new());
        let fields = LogFields::from_error("jpa-application", &err);
        assert_eq!(fields.error_code.as_deref(), Some("RESOURCE_EXHAUSTED"));
        assert_eq!(fields.operation, "storage.write");
        assert_eq!(fields.status, Some(LogStatus::Failed));
        assert!(fields.task_id.is_some(), "错误上下文里的任务必须进字段");
    }

    #[test]
    fn every_error_kind_maps_to_a_distinct_error_code() {
        // 复用 kernel 的映射表，不允许出现两个类别渲染成同一个码。
        let mut seen = std::collections::BTreeSet::new();
        for kind in ErrorKind::ALL {
            let fields = LogFields::from_error("jpa-kernel", &JpaError::with_kind(kind, "x"));
            let code = fields.error_code.expect("错误必须有 error_code");
            assert_eq!(code, kind.label());
            assert!(seen.insert(code.clone()), "{kind:?} 与既有码重复: {code}");
        }
        assert_eq!(seen.len(), ErrorKind::ALL.len());
        let cancelled = LogFields::from_error("jpa-task", &JpaError::cancelled("用户取消"));
        assert_eq!(cancelled.status, Some(LogStatus::Cancelled));
    }

    #[test]
    fn config_extra_keys_extend_the_blacklist() {
        let log = LogConfig {
            redact_extra_keys: vec!["invoice_no".to_string()],
            ..LogConfig::default()
        };
        let rules = RedactRules::from_config(&log);
        assert_eq!(rules.apply_field("invoice_no", "INV-2026-0001"), "***");
        // 内置规则不可被配置移除
        assert_eq!(rules.apply_field("access_token", "abc"), "***");
        assert_eq!(rules.apply_field("job_name", "nightly"), "nightly");
    }

    #[test]
    fn regex_rules_mask_matching_values() {
        let log = LogConfig {
            redact_patterns: vec![r"AKIA[0-9A-Z]{16}".to_string()],
            ..LogConfig::default()
        };
        let rules = RedactRules::from_config(&log);
        let out = rules.apply("发现泄露的密钥 AKIAIOSFODNN7EXAMPLE 于配置");
        assert!(!out.contains("AKIAIOSFODNN7EXAMPLE"), "{out}");
        assert!(out.contains("***"), "{out}");
    }

    #[test]
    fn invalid_regex_is_reported_not_silently_dropped() {
        let log = LogConfig {
            redact_patterns: vec!["[".to_string(), "ok+".to_string()],
            ..LogConfig::default()
        };
        let rules = RedactRules::from_config(&log);
        assert_eq!(rules.rejected_patterns(), vec!["[".to_string()]);
        assert_eq!(rules.patterns(), vec!["ok+"]);
    }

    #[test]
    fn path_redaction_can_be_disabled_but_key_rules_stay() {
        let log = LogConfig {
            redact_paths: false,
            ..LogConfig::default()
        };
        let rules = RedactRules::from_config(&log);
        assert_eq!(rules.apply("/Users/alice/app.jar"), "/Users/alice/app.jar");
        assert!(!rules.redact_paths());
        assert_eq!(rules.apply_field("password", "p@ss"), "***");
        assert!(rules.apply("token=abc123").contains("***"));
    }

    #[test]
    fn jvm_payload_and_trace_attributes_are_not_written_in_full() {
        let rules = rules();
        assert_eq!(
            rules.apply_field("command_line", "java -Ddb.password=secret -jar app.jar"),
            "<redacted:command_line>"
        );
        assert!(rules
            .apply_field("heap_dump", "{}")
            .starts_with("<redacted:"));
        assert!(rules.is_payload_key("attributes"));
        assert!(rules.is_payload_key("http_headers"));
        // 即便显式关掉业务数据过滤，长度上限仍然挡住整段数据
        let log = LogConfig {
            redact_payload: false,
            ..LogConfig::default()
        };
        let off = RedactRules::from_config(&log);
        let kept = off.apply_field("attributes", &"x".repeat(4096));
        assert!(kept.chars().count() < 1000, "关闭过滤后仍必须截断");
        assert!(kept.contains("truncated:4096"), "{kept}");
    }

    #[test]
    fn oversized_values_are_clipped_with_visible_length() {
        let rules = rules();
        let clipped = rules.apply_field("note", &"y".repeat(600));
        assert!(clipped.contains("<truncated:600>"), "{clipped}");
        assert!(clipped.chars().count() < MAX_VALUE_LEN + 32);
        assert_eq!(rules.apply_field("note", "ok"), "ok");
        assert_eq!(rules.max_value_len(), MAX_VALUE_LEN);
    }

    #[test]
    fn size_rotation_caps_current_file_and_history() {
        let dir = tempfile::tempdir().unwrap();
        let mut rotation = SizeRotation::new(dir.path(), "jpa.log", 512, 3).unwrap();
        for index in 0..40 {
            let line = format!("line {index} {}\n", "z".repeat(40));
            rotation.write_all(line.as_bytes()).unwrap();
        }
        rotation.flush().unwrap();
        assert!(rotation.rotations() >= 2, "多次超限必须轮转");
        assert!(rotation.written() <= 512, "当前文件不得超限");
        let history = rotation.history_files();
        assert_eq!(history.len(), 3, "历史文件数不得超过 keep_files");
        assert!(!dir.path().join("jpa.log.4").exists());
        for path in history
            .iter()
            .chain(std::iter::once(&rotation.current_path()))
        {
            let size = std::fs::metadata(path).unwrap().len();
            assert!(size <= 512 + 64, "{path:?} 实际 {size} 字节");
        }
    }

    #[test]
    fn rotation_shifts_history_names_by_one() {
        let dir = tempfile::tempdir().unwrap();
        let mut rotation = SizeRotation::new(dir.path(), "jpa.log", 100, 2).unwrap();
        rotation.write_all(b"0123456789").unwrap();
        assert_eq!(rotation.rotations(), 0, "未超限不得轮转");
        assert!(rotation.needs_rotation(95), "10 + 95 > 100 必须轮转");
        rotation.write_all(&[b'x'; 95]).unwrap();
        assert_eq!(rotation.rotations(), 1);
        let archived = std::fs::read(dir.path().join("jpa.log.1")).unwrap();
        assert_eq!(archived, b"0123456789", "上一段必须整份落到 .1");
        rotation.write_all(&[b'y'; 95]).unwrap();
        assert_eq!(rotation.rotations(), 2);
        assert_eq!(
            std::fs::read(dir.path().join("jpa.log.2")).unwrap(),
            b"0123456789"
        );
        assert!(
            !dir.path().join("jpa.log.3").exists(),
            "超出上限的旧文件必须删除"
        );
    }

    #[test]
    fn correlation_namespaces_are_isolated() {
        // §13.3：内部 Trace 与被分析 JVM 的分布式 Trace 不得混用同一 ID 空间。
        let internal = CorrelationId::for_task(TaskId::new());
        let trace = TraceId::new();
        let target = CorrelationId::from_target_trace(trace);
        assert!(internal.is_internal());
        assert_eq!(internal.audit_trace(), Some(internal.trace_id()));
        assert_eq!(
            target.audit_trace(),
            None,
            "被分析 JVM 的 Trace 不得进入内部审计链"
        );
        assert_eq!(
            internal.target_trace(),
            None,
            "内部链路不得冒充数据集 Trace"
        );
        assert_eq!(target.target_trace(), Some(trace));
        assert_ne!(internal.render(), target.render());
        // 同一条 UUID 换个命名空间即成为另一条链路
        let reused = CorrelationId::from_target_trace(internal.trace_id());
        assert!(!internal.same_chain(&reused));
        assert!(internal.assert_same_namespace(&reused).is_err());
        assert!(internal
            .assert_same_namespace(&CorrelationId::new_internal())
            .is_ok());
        assert!(internal.task().is_some(), "correlation 必须能反查 task");
    }

    #[test]
    fn correlation_text_carries_and_validates_the_namespace() {
        let id = CorrelationId::new_internal();
        let round = CorrelationId::parse(&id.render()).unwrap();
        assert!(round.same_chain(&id));
        assert!(round.render().starts_with("int:"));
        // 裸 UUID 与未知标签都必须拒绝
        assert!(CorrelationId::parse(&TraceId::new().to_string()).is_err());
        assert!(CorrelationId::parse(&format!("xx:{}", TraceId::new())).is_err());
        assert_eq!(
            TraceNamespace::from_tag("jvm"),
            Some(TraceNamespace::TargetJvm)
        );
        assert_eq!(TraceNamespace::from_tag("nope"), None);
    }

    #[test]
    fn component_levels_become_target_directives() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = AppConfig::with_all_dirs(dir.path());
        config.log_level = "warn".to_string();
        config
            .log
            .components
            .insert("jpa-task".to_string(), "trace".to_string());
        let plan = component_directives(&config);
        assert_eq!(plan.directives[0], "warn", "首项必须是全局级别");
        assert!(
            plan.directives.contains(&"jpa_task=trace".to_string()),
            "{:?}",
            plan.directives
        );
        assert_eq!(plan.applied, vec!["jpa-task".to_string()]);
        assert!(plan.unknown.is_empty());
        assert!(build_filter(&config).is_ok());
        assert!(is_known_component("jpa-app-cli"));
        assert!(is_known_component("jpa-task::scheduler"));
        assert_eq!(
            target_prefix("jpa-application::service"),
            "jpa_application::service"
        );
    }

    #[test]
    fn unknown_component_stays_visible_in_plan() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = AppConfig::with_all_dirs(dir.path());
        config
            .log
            .components
            .insert("my-module".to_string(), "debug".to_string());
        let plan = component_directives(&config);
        assert_eq!(plan.unknown, vec!["my-module".to_string()]);
        assert!(plan.directives.iter().any(|d| d == "my_module=debug"));
        assert!(plan.applied.is_empty());
    }

    #[test]
    fn emitted_line_reaches_file_with_canonical_fields() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = AppConfig::with_all_dirs(dir.path());
        config.log.max_bytes = 4096;
        let writer = LogWriter::new(&config, false).unwrap();
        let task = TaskId::new();
        let correlation = CorrelationId::for_task(task);
        let fields = LogFields::info("jpa-application", "task.submit")
            .task(task)
            .dataset(DatasetId::new())
            .correlation(correlation)
            .status(LogStatus::Started)
            .duration_ms(12);
        let line = writer.emit(&fields, "读取 /Users/alice/app.jar 完成");
        assert!(line.contains("\"correlation_id\":\"int:"), "{line}");
        let file = writer.stats().log_file;
        let content = std::fs::read_to_string(&file).expect("日志文件必须已生成");
        let value: serde_json::Value = serde_json::from_str(content.trim()).unwrap();
        assert_eq!(text(&value, "task_id"), task.to_string());
        assert_eq!(value["duration"], 12, "duration 必须是 JSON 数字");
        assert_eq!(text(&value, "status"), "started");
        assert!(
            text(&value, "message").contains("/Users/<user>/app.jar"),
            "{content}"
        );
        assert!(text(&value, "timestamp").ends_with('Z'));
    }

    #[test]
    fn tracing_macro_events_get_canonical_fields() {
        let dir = tempfile::tempdir().unwrap();
        let config = AppConfig::with_all_dirs(dir.path());
        let writer = LogWriter::new(&config, false).unwrap();
        let subscriber = Registry::default()
            .with(EnvFilter::try_new("debug").unwrap())
            .with(RedactingLayer {
                writer: writer.clone(),
            });
        let task = TaskId::new();
        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(
                operation = "jfr.parse",
                task_id = %task,
                duration_ms = 250,
                chunk_count = 4u32,
                "解析 /Users/alice/x.jfr 完成"
            );
        });
        let content = std::fs::read_to_string(writer.stats().log_file).unwrap();
        let value: serde_json::Value = serde_json::from_str(content.trim()).unwrap();
        assert_eq!(text(&value, "operation"), "jfr.parse");
        assert_eq!(text(&value, "task_id"), task.to_string());
        assert_eq!(value["duration"], 250);
        assert!(
            text(&value, "component").starts_with("jpa_application"),
            "{value}"
        );
        assert!(
            text(&value, "message").contains("/Users/<user>/x.jfr"),
            "{content}"
        );
        // 非规范字段进 extra，不污染顶层键集
        assert_eq!(value["extra"]["chunk_count"], "4");
    }

    #[test]
    fn init_installs_global_sink_and_is_repeatable() {
        // 全局订阅者只有一个，串行化本测试以免与其它用例争抢落点。
        static INIT_LOCK: Mutex<()> = Mutex::new(());
        let _serial = INIT_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let config = AppConfig::with_all_dirs(dir.path());
        let guard = init(&config, false).unwrap();
        assert_eq!(
            guard.report().rotation,
            RotationMode::Size {
                max_bytes: config.log.max_bytes,
                keep_files: config.log.keep_files
            }
        );
        assert_eq!(guard.report().directives[0], config.log_level);
        assert!(config.log_dir.is_dir());
        // 二次调用不得报错，且全局落点必须换成新目录
        let second = init(&config, false).unwrap();
        assert_eq!(second.report().log_file, guard.report().log_file);
        assert!(emit(
            &LogFields::info("jpa-application", "task.complete").status(LogStatus::Success),
            "全局链路可见"
        ));
        let content = std::fs::read_to_string(second.report().log_file.clone())
            .expect("全局 sink 必须已写出");
        assert!(
            content.contains("\"operation\":\"task.complete\""),
            "{content}"
        );
        assert!(content.contains("\"status\":\"success\""), "{content}");
    }

    #[test]
    fn preview_exposes_rotation_and_unapplied_rules() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = AppConfig::with_all_dirs(dir.path());
        config
            .log
            .components
            .insert("jpa-audit".to_string(), "debug".to_string());
        config
            .log
            .components
            .insert("mystery".to_string(), "debug".to_string());
        config.log.redact_patterns = vec!["[".to_string()];
        let report = preview(&config).unwrap();
        assert_eq!(report.applied_components, vec!["jpa-audit".to_string()]);
        assert_eq!(report.unknown_components, vec!["mystery".to_string()]);
        assert_eq!(
            report.rejected_patterns,
            vec!["[".to_string()],
            "未生效必须可见"
        );
        assert!(matches!(report.rotation, RotationMode::Size { .. }));
        assert_eq!(report.max_value_len, MAX_VALUE_LEN);
    }

    #[test]
    fn daily_appender_is_used_when_size_rotation_off() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = AppConfig::with_all_dirs(dir.path());
        config.log.rotate_by_size = false;
        let writer = LogWriter::new(&config, false).unwrap();
        assert_eq!(writer.rotation(), RotationMode::Daily);
        writer.emit(&LogFields::info("jpa-task", "demo"), "按天轮转");
        let files: Vec<String> = std::fs::read_dir(&config.log_dir)
            .unwrap()
            .filter_map(|entry| {
                entry
                    .ok()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
            })
            .filter(|name| name.starts_with(log_file_prefix()))
            .collect();
        assert_eq!(files.len(), 1, "按天模式应只有当天一个文件: {files:?}");
        assert_ne!(files[0], log_file_prefix(), "按天文件名应含日期");
    }
}
