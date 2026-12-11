//! JPA-07-004 §7.6 外部工具 `jfr print --json` 输出的解码与防御性上限。

use crate::*;
use serde_json::Value;

/// 单条事件的字段上限（§17.3：无上限内存增长是禁止项）。
const MAX_EVENT_FIELDS: usize = 64;

/// 单个字段值的字符上限。
pub(crate) const MAX_FIELD_CHARS: usize = 256;

/// 解析 `jfr print --json` 的完整输出。
///
/// 实测形状：`{"recording":{"events":[{"type":"jdk.X","values":{…}}, …]}}`。
/// 多 chunk 时 `jfr` 可能输出**多个顶层 JSON 对象**（每个 chunk 一个），因此用
/// `Deserializer::into_iter` 流式取对象而不是 `from_str` 单次解析。
///
/// 返回 `Err` 只在「完全无法作为 JSON 读取」时发生；单个事件缺字段不算错误，
/// 缺的那项留 `None`（§14.1 第 8 条：不确定不得伪装为确定）。
pub fn parse_print_json(text: &str) -> Result<Vec<ExternalEvent>, String> {
    let mut out = Vec::new();
    let mut parsed_any = false;
    for value in serde_json::Deserializer::from_str(text).into_iter::<Value>() {
        let root = value.map_err(|error| format!("jfr print --json 输出不是合法 JSON: {error}"))?;
        parsed_any = true;
        collect_events(&root, &mut out);
    }
    if !parsed_any && !text.trim().is_empty() {
        return Err("jfr print --json 未产出任何 JSON 值".to_string());
    }
    Ok(out)
}

/// 从一棵 `jfr print --json` 的对象树里收集事件。
fn collect_events(root: &Value, out: &mut Vec<ExternalEvent>) {
    let Some(events) = root
        .get("recording")
        .and_then(|recording| recording.get("events"))
        .and_then(Value::as_array)
    else {
        return;
    };
    for entry in events {
        let Some(values) = entry.get("values") else {
            continue;
        };
        let event_type = entry
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        out.push(event_from_values(&event_type, values));
    }
}

/// 递归展平 JSON 为 `Vec<(键, 值)>`，跳过已单独处理的键。
pub(crate) fn flatten(
    value: &Value,
    prefix: &str,
    skip: &[String],
    out: &mut Vec<(String, String)>,
) {
    let Value::Object(map) = value else {
        return;
    };
    for (key, child) in map {
        if out.len() >= MAX_EVENT_FIELDS {
            return;
        }
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        if skip
            .iter()
            .any(|skipped| skipped == key || path.starts_with(&format!("{skipped}.")))
        {
            continue;
        }
        match child {
            Value::Object(_) => flatten(child, &path, skip, out),
            Value::Array(items) => {
                push_field(out, &path, &format!("[{} item]", items.len()));
                for (index, item) in items.iter().enumerate().take(8) {
                    if item.is_object() {
                        flatten(item, &format!("{path}[{index}]"), skip, out);
                    } else {
                        push_field(out, &format!("{path}[{index}]"), &scalar_text(item));
                    }
                }
            }
            other => push_field(out, &path, &scalar_text(other)),
        }
    }
}

/// 追加一个截断后的字段。
pub(crate) fn push_field(out: &mut Vec<(String, String)>, key: &str, value: &str) {
    if out.len() < MAX_EVENT_FIELDS {
        out.push((key.to_string(), clamp_chars(value, MAX_FIELD_CHARS)));
    }
}

/// JSON 标量转文本（`Value::String` 不带引号）。
fn scalar_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "null".to_string(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::Array(_) | Value::Object(_) => String::new(),
    }
}

/// 按字符数截断（不按字节，避免切断多字节序列）。
pub(crate) fn clamp_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let mut out: String = text.chars().take(limit).collect();
    out.push_str("…[truncated]");
    out
}
