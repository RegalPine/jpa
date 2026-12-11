//! JPA-07-004 §7.4 事件字段模型与时间/周期换算。

use crate::timeconv::{parse_iso8601_with, parse_iso_duration_ns, to_parsed_timestamp};
use crate::*;
use jpa_kernel::{ClockDomainId, Duration, TimeScale};
use serde_json::Value;

/// 一条从 `jfr print --json` 解出的事件。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExternalEvent {
    /// JFR 原始事件类型（§7.8 末句要求保留）
    pub event_type: String,
    /// `startTime` 原文
    pub start_time_raw: Option<String>,
    /// `duration` 原文（ISO-8601 period，如 `PT0.001182042S`）
    pub duration_raw: Option<String>,
    /// 展平后的标量/嵌套字段（键带层级点号，值截断）
    pub fields: Vec<(String, String)>,
    /// 栈帧（自上而下）
    pub frames: Vec<String>,
    /// 栈是否被 JFR 标记截断
    pub stack_truncated: bool,
    /// 事件关联线程名（`eventThread.javaName` / `sampledThread.javaName`）
    pub thread_name: Option<String>,
    /// 事件关联线程的 Java 线程 ID
    pub thread_id: Option<u64>,
}

impl ExternalEvent {
    /// §7.8 分类结果；未命中时调用方仍按 [`EventClass::JvmEvent`] 交付但打标。
    pub fn class_of(&self) -> EventClass {
        classify_event(&self.event_type).unwrap_or(EventClass::JvmEvent)
    }

    /// 是否带栈（决定是否额外产出 [`record_type::STACK_TRACE`]）。
    pub fn has_stack(&self) -> bool {
        !self.frames.is_empty()
    }
}

/// 把 `values` 对象转成 [`ExternalEvent`]。
pub(crate) fn event_from_values(event_type: &str, values: &Value) -> ExternalEvent {
    let mut event = ExternalEvent {
        event_type: event_type.to_string(),
        ..ExternalEvent::default()
    };
    event.start_time_raw = values
        .get("startTime")
        .and_then(Value::as_str)
        .map(str::to_string);
    event.duration_raw = values
        .get("duration")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut skip = vec!["startTime".to_string(), "duration".to_string()];
    if let Some(stack) = values.get("stackTrace") {
        read_stack(stack, &mut event);
        skip.push("stackTrace".to_string());
    }
    for key in ["eventThread", "sampledThread", "thread"] {
        if let Some(thread) = values.get(key) {
            read_thread(thread, &mut event);
            skip.push(key.to_string());
        }
    }
    flatten(values, "", &skip, &mut event.fields);
    event
}

/// ISO-8601 period（`PT0.001182042S`）→ [`Duration`]。
pub fn parse_period_duration(text: &str) -> Option<Duration> {
    parse_iso_duration_ns(text).map(Duration::from_nanos)
}

/// `jfr print --json` 的 `startTime` → [`ParsedTimestamp`]（墙钟轴）。
pub fn parse_event_timestamp(text: &str) -> Option<ParsedTimestamp> {
    let instant = parse_iso8601_with(text, None)?;
    // 时区推不出来时 `epoch_ns` 为 None，直接让整条换算失败（不拿 0 冒充）
    instant.epoch_ns?;
    Some(to_parsed_timestamp(
        text,
        instant,
        ClockDomainId::host_wall_clock(),
        TimeScale::UnixTime,
        Some(
            "JFR event startTime parsed as ISO-8601 wall clock from `jfr print --json`; \
             the raw in-file value is ticks and is not converted here (external adapter)"
                .to_string(),
        ),
    ))
}
