//! JPA-07-004 §7.5 栈帧与线程身份（含 §7.7 内联帧来源缺口）。

use crate::error::ParseIssue;
use crate::*;
use serde_json::Value;

/// 读 `stackTrace`：`{"truncated":false,"frames":[{"method":…}, …]}` 或帧为字符串。
pub(crate) fn read_stack(stack: &Value, event: &mut ExternalEvent) {
    event.stack_truncated = stack
        .get("truncated")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let Some(frames) = stack.get("frames").and_then(Value::as_array) else {
        return;
    };
    for frame in frames.iter().take(256) {
        let text = match frame {
            Value::String(text) => text.clone(),
            Value::Object(_) => ["method", "frame", "name", "descriptor"]
                .iter()
                .find_map(|key| frame.get(*key).and_then(Value::as_str))
                .unwrap_or("native frame")
                .to_string(),
            other => other.to_string(),
        };
        event.frames.push(clamp_chars(&text, MAX_FIELD_CHARS));
    }
}

/// 读线程对象：`{"javaName":…,"javaThreadId":…,"osThreadId":…}`。
pub(crate) fn read_thread(thread: &Value, event: &mut ExternalEvent) {
    if event.thread_name.is_none() {
        event.thread_name = thread
            .get("javaName")
            .or_else(|| thread.get("osName"))
            .and_then(Value::as_str)
            .map(str::to_string);
    }
    if event.thread_id.is_none() {
        event.thread_id = thread
            .get("javaThreadId")
            .and_then(Value::as_u64)
            .or_else(|| thread.get("osThreadId").and_then(Value::as_u64));
    }
}

/// 把一条 [`ExternalEvent`] 的栈转为 `JFR_STACK_TRACE` 记录（§7.7）。
pub(crate) fn stack_record(
    event: &ExternalEvent,
    source: &SourceReference,
    record_id: &str,
) -> ParsedRecord {
    let payload = ThreadSnapshotPayload {
        thread_name: event.thread_name.clone().unwrap_or_default(),
        java_thread_id: event.thread_id,
        native_thread_id: None,
        java_state: None,
        daemon: None,
        priority: None,
        frames: event.frames.clone(),
        stack_truncated: event.stack_truncated,
        lock_lines: Vec::new(),
        thread_kind: None,
        snapshot_index: None,
    };
    // §7.7 的缺口：外部工具输出不区分 JIT 内联帧，必须打标而不是假装分得清。
    // `warning` 不自动置 partial（只有 blocking 会），所以这里显式降级。
    let gap = format!(
        "{} 的 {} 帧来自 `jfr print --json` 扁平 frames 数组，无法区分 JIT 内联帧与物理栈帧（§7.7）",
        event.event_type,
        event.frames.len()
    );
    let quality = RecordQuality::verified()
        .partial(&gap)
        .with_issue(ParseIssue::warning(
            jfr_issue::INLINE_FRAME_ORIGIN_UNKNOWN,
            gap,
        ));
    let mut record = ParsedRecord::new(
        record_id,
        source.clone().with_record(record_index_of(record_id)),
        record_type::STACK_TRACE,
        ParsedPayload::ThreadSnapshot(payload),
        quality,
    );
    record.timestamp = event
        .start_time_raw
        .as_deref()
        .and_then(parse_event_timestamp);
    record
}
