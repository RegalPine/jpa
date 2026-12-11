//! OTLP Trace（JSON 编码）→ 统一事件。
//!
//! 输入是 `tests/fixtures/trace/GD-P20-synthetic-otlp-spans.json`，
//! **self-generated / synthetic**：仅用于检验模型能否承载 Span 语义，
//! 不作为 Golden 数据集验收（已在 fixture 头部与 `INDEX.csv` 声明）。
//!
//! 复用 `source::json_event_ranges` 拿每个 span 对象的字节区间，
//! 因此 Trace 这一路同样满足 §9.5 第 2 条的可追溯性。

use serde_json::Value;

use crate::model::{
    new_event_id, now_epoch_ms, ClockDomain, DataQuality, EntityRef, EventType, Provenance,
    SourceKind, SourceLocator, TimeScale, UnifiedEvent,
};
use crate::source::{anchor, json_event_ranges, raw_slice, TextSource};
use crate::timeconv::timestamp;

pub const FIXTURE: &str = "GD-P20";

fn attr_string(attrs: &Value, key: &str) -> Option<String> {
    let list = attrs.as_array()?;
    for item in list {
        if item.get("key").and_then(Value::as_str) == Some(key) {
            let v = item.get("value")?;
            if let Some(s) = v.get("stringValue").and_then(Value::as_str) {
                return Some(s.to_string());
            }
            if let Some(i) = v.get("intValue").and_then(Value::as_str) {
                return Some(i.to_string());
            }
            if let Some(b) = v.get("boolValue") {
                return Some(b.to_string());
            }
        }
    }
    None
}

fn flatten_attrs(attrs: &Value) -> Value {
    let mut out = serde_json::Map::new();
    if let Some(list) = attrs.as_array() {
        for item in list {
            let Some(k) = item.get("key").and_then(Value::as_str) else {
                continue;
            };
            let v = item.get("value").cloned().unwrap_or(Value::Null);
            let scalar = v
                .get("stringValue")
                .or_else(|| v.get("intValue"))
                .or_else(|| v.get("boolValue"))
                .cloned()
                .unwrap_or(v);
            out.insert(k.to_string(), scalar);
        }
    }
    Value::Object(out)
}

fn line_of(text: &str, byte: usize) -> usize {
    text.as_bytes()[..byte.min(text.len())]
        .iter()
        .filter(|b| **b == b'\n')
        .count()
        + 1
}

pub struct OtlpParse {
    pub events: Vec<UnifiedEvent>,
    pub span_total: usize,
    pub without_thread_attr: usize,
}

pub fn parse(source: &TextSource) -> OtlpParse {
    let collected_at = now_epoch_ms();
    let text = String::from_utf8_lossy(&source.bytes).to_string();
    let ranges = json_event_ranges(&text, "spans");
    let mut events = Vec::new();
    let mut without_thread = 0usize;

    for &(start, end) in &ranges {
        let raw = raw_slice(&text, start, end);
        let Ok(span) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let trace_id = span
            .get("traceId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let span_id = span
            .get("spanId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let parent = span
            .get("parentSpanId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let raw_start = span
            .get("startTimeUnixNano")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let Some(start_ns) = raw_start.parse::<i64>().ok() else {
            continue;
        };
        let end_ns = span
            .get("endTimeUnixNano")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<i64>().ok());

        let thread = attr_string(
            span.get("attributes").unwrap_or(&Value::Null),
            "thread.name",
        );
        let subject = thread.as_ref().map(|t| EntityRef {
            kind: "THREAD",
            key: format!("thread:{t}"),
            method: "OTLP_ATTRIBUTE_THREAD_NAME",
        });
        if thread.is_none() {
            without_thread += 1;
        }

        let mut payload = serde_json::json!({
            "trace_id": trace_id,
            "span_id": span_id,
            "parent_span_id": parent,
            "name": span.get("name").and_then(Value::as_str).unwrap_or_default(),
            "kind": span.get("kind").and_then(Value::as_u64),
            "attributes": flatten_attrs(span.get("attributes").unwrap_or(&Value::Null)),
            "links": span.get("links").cloned().unwrap_or_else(|| Value::Array(Vec::new())),
            "status": span.get("status").cloned().unwrap_or(Value::Null),
        });
        if let Some(e) = end_ns {
            payload["duration_ns"] = Value::Number((e - start_ns).into());
        }

        events.push(UnifiedEvent {
            event_id: new_event_id(),
            event_type: EventType::TraceSpan,
            source: SourceLocator {
                kind: SourceKind::OtlpTrace,
                fixture_id: FIXTURE,
                file: source.path.clone(),
                byte_start: Some(start),
                byte_end: Some(end),
                line_no: Some(line_of(&text, start)),
                event_index: None,
                snippet: anchor(&raw, 240),
            },
            timestamp: timestamp(
                raw_start,
                start_ns,
                true,
                TimeScale::EpochNanos,
                ClockDomain::CollectorWallclock,
                1_000,
                1_000,
                collected_at,
                crate::model::ComparableState::Mapped,
            ),
            subject,
            payload,
            quality: DataQuality {
                state: "USER_PROVIDED",
                completeness: if thread.is_some() { 1.0 } else { 0.8 },
                notes: vec![
                    "synthetic fixture：值由本项目手写，非真实采集，仅作模型可行性验证".to_string(),
                    "声明精度 1 µs（写入时刻按微秒对齐），不代表真实导出器时钟粒度".to_string(),
                ],
            },
            provenance: Provenance {
                producer: "synthetic-instrumentation 0.1.0 (self-generated)".to_string(),
                schema_version: "OTLP-JSON-1.1".to_string(),
                parser: "poc-06/otlp.rs 字节区间 + serde_json 逐 span 解析".to_string(),
                origin: "SYNTHETIC",
                observed_at_epoch_ms: collected_at,
            },
            jvm_instance_id: None,
        });
    }

    OtlpParse {
        events,
        span_total: ranges.len(),
        without_thread_attr: without_thread,
    }
}
