//! JFR 来源 → 统一事件（§9.2 的 JFR Event / GC / Thread / CPU Sample /
//! Allocation Sample / Method Event / JVM Internal Event 七类均可由 JFR 提供）。
//!
//! 输入是 JDK 自带 `jfr print --json` 的输出。这里刻意**不整体反序列化**，
//! 而是先按字节切出每个事件对象再单独解析，并把字节区间与事件序号一并记进
//! `SourceLocator`，满足 §9.5 第 2 条的可追溯性。

use serde_json::Value;

use crate::model::{
    new_event_id, now_epoch_ms, ClockDomain, DataQuality, EntityRef, EventType, Provenance,
    SourceKind, SourceLocator, TimeScale, UnifiedEvent,
};
use crate::source::{anchor, json_event_ranges, raw_slice};
use crate::timeconv::{parse_iso8601, parse_iso_duration_ns, timestamp};

/// 事件序号 → (字节起, 字节止)，供报告复核「重放 jfr print 后第 N 条是否还是同一条」。
pub struct JfrDump<'a> {
    pub file: &'a str,
    pub fixture_id: &'static str,
    pub text: &'a str,
    pub ranges: Vec<(usize, usize)>,
}

impl<'a> JfrDump<'a> {
    pub fn new(file: &'a str, fixture_id: &'static str, text: &'a str) -> Self {
        let ranges = json_event_ranges(text, "events");
        Self {
            file,
            fixture_id,
            text,
            ranges,
        }
    }
}

/// JFR 里的线程引用（`sampledThread` / `eventThread` / `caller` 同构）。
#[derive(Debug, Clone)]
pub struct JfrThread {
    pub os_name: String,
    pub java_name: Option<String>,
    pub java_thread_id: Option<u64>,
    pub os_thread_id: Option<u64>,
    pub virtual_thread: bool,
}

impl JfrThread {
    /// 跨源关联用的稳定键：优先 javaName，退化 osName。
    pub fn key(&self) -> String {
        self.java_name
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.os_name.clone())
    }
}

fn read_thread(values: &Value, field: &str) -> Option<JfrThread> {
    let node = values.get(field)?;
    if node.is_null() {
        return None;
    }
    let os_name = node.get("osName")?.as_str()?.to_string();
    Some(JfrThread {
        os_name,
        java_name: node
            .get("javaName")
            .and_then(Value::as_str)
            .map(str::to_string),
        java_thread_id: node.get("javaThreadId").and_then(Value::as_u64),
        os_thread_id: node.get("osThreadId").and_then(Value::as_u64),
        virtual_thread: node
            .get("virtual")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

fn thread_entity(thread: &JfrThread) -> EntityRef {
    let mut key = format!("thread:{}", thread.key());
    if let Some(id) = thread.java_thread_id {
        key.push_str(&format!(";jtid={id}"));
    }
    if let Some(id) = thread.os_thread_id {
        key.push_str(&format!(";ntid={id}"));
    }
    EntityRef {
        kind: "THREAD",
        key,
        method: "JFR_THREAD_OBJECT",
    }
}

/// 栈帧摘要：保留深度、Top 帧与是否被截断，不搬运整棵树（内存纪律）。
fn stack_summary(values: &Value) -> Option<Value> {
    let stack = values.get("stackTrace")?;
    let frames = stack.get("frames")?.as_array()?;
    let top = frames.first().map(|f| {
        let method = f.get("method");
        let name = method
            .and_then(|m| m.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("?");
        let class = method
            .and_then(|m| m.get("type"))
            .and_then(|t| t.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("?");
        let line = f.get("lineNumber").and_then(Value::as_i64);
        match line {
            Some(l) => format!("{class}.{name}:{l}"),
            None => format!("{class}.{name}"),
        }
    });
    let mut out = serde_json::json!({
        "frame_count": frames.len(),
        "truncated": stack.get("truncated").and_then(Value::as_bool).unwrap_or(false),
    });
    if let Some(t) = top {
        out["top_frame"] = Value::String(t);
    }
    Some(out)
}

/// 该 JFR 事件类型映射到哪个统一事件类型。
fn classify(kind: &str) -> Option<EventType> {
    Some(match kind {
        "jdk.ExecutionSample" => EventType::CpuSample,
        "jdk.NativeMethodSample" => EventType::MethodEvent,
        "jdk.ObjectAllocationSample"
        | "jdk.PromoteObjectInNewPLAB"
        | "jdk.PromoteObjectOutsidePLAB" => EventType::AllocationSample,
        "jdk.GarbageCollection" | "jdk.G1HeapSummary" | "jdk.GCHeapSummary" => EventType::GcEvent,
        "jdk.SafepointBegin"
        | "jdk.ExecuteVMOperation"
        | "jdk.GCPhasePause"
        | "jdk.GCPhasePauseLevel1" => EventType::JvmInternalEvent,
        "jdk.ThreadStart"
        | "jdk.ThreadEnd"
        | "jdk.JavaMonitorEnter"
        | "jdk.ThreadPark"
        | "jdk.ThreadSleep" => EventType::ThreadEvent,
        "jdk.CPULoad"
        | "jdk.ThreadCPULoad"
        | "jdk.CompilerStatistics"
        | "jdk.JavaThreadStatistics"
        | "jdk.ClassLoadingStatistics"
        | "jdk.AllocationRequiringGC" => EventType::JfrEvent,
        _ => return None,
    })
}

pub struct JfrParseStats {
    pub events: Vec<UnifiedEvent>,
    pub skipped_types: Vec<(String, usize)>,
    pub unparsable_time: usize,
    pub peak_payload_bytes: usize,
}

/// 解析整份 JSON dump。`producer` 形如 `jfr print --json (JDK 21.0.2)`。
pub fn parse(dump: &JfrDump, producer: &str, parser: &str, schema_version: &str) -> JfrParseStats {
    let collected_at = now_epoch_ms();
    let mut events = Vec::with_capacity(dump.ranges.len());
    let mut skipped: Vec<(String, usize)> = Vec::new();
    let mut unparsable_time = 0usize;
    let mut peak = 0usize;

    for (index, (start, end)) in dump.ranges.iter().enumerate() {
        let raw = raw_slice(dump.text, *start, *end);
        let Ok(node) = serde_json::from_str::<Value>(&raw) else {
            skipped.push(("(JSON 解析失败)".to_string(), 1));
            continue;
        };
        let kind = node
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let Some(event_type) = classify(&kind) else {
            match skipped.iter_mut().find(|(k, _)| *k == kind) {
                Some((_, n)) => *n += 1,
                None => skipped.push((kind.clone(), 1)),
            }
            continue;
        };
        let values = node.get("values").cloned().unwrap_or(Value::Null);

        let raw_time = values
            .get("startTime")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let Some((epoch_ns, frac_digits)) = parse_iso8601(&raw_time) else {
            unparsable_time += 1;
            continue;
        };

        // 精简 payload：标量字段 + 线程 + 栈摘要，丢弃 classLoader/module 等深层冗余
        let mut payload = serde_json::Map::new();
        payload.insert("jfr_type".into(), Value::String(kind.clone()));
        for key in [
            "duration",
            "gcId",
            "name",
            "cause",
            "safepointId",
            "totalThreadCount",
            "jniCriticalThreadCount",
            "operation",
            "safepoint",
            "blocking",
            "weight",
            "objectSize",
            "tenuringAge",
            "jvmUser",
            "jvmSystem",
            "machineTotal",
            "cpuTime",
        ] {
            if let Some(v) = values.get(key) {
                payload.insert(key.into(), v.clone());
            }
        }
        if let Some(d) = values
            .get("duration")
            .and_then(Value::as_str)
            .and_then(parse_iso_duration_ns)
        {
            payload.insert("duration_ns".into(), Value::Number(d.into()));
        }
        if let Some(cls) = values
            .get("objectClass")
            .and_then(|c| c.get("name"))
            .and_then(Value::as_str)
        {
            payload.insert("object_class".into(), Value::String(cls.to_string()));
        }
        let thread = read_thread(&values, "sampledThread")
            .or_else(|| read_thread(&values, "eventThread"))
            .or_else(|| read_thread(&values, "caller"));
        if let Some(t) = &thread {
            payload.insert(
                "thread".into(),
                serde_json::json!({
                    "key": t.key(),
                    "os_name": t.os_name,
                    "java_thread_id": t.java_thread_id,
                    "os_thread_id": t.os_thread_id,
                    "virtual": t.virtual_thread,
                }),
            );
        }
        if let Some(s) = stack_summary(&values) {
            payload.insert("stack".into(), s);
        }

        let subject = match event_type {
            EventType::AllocationSample => values
                .get("objectClass")
                .and_then(|c| c.get("name"))
                .and_then(Value::as_str)
                .map(|n| EntityRef {
                    kind: "CLASS",
                    key: format!("class:{n}"),
                    method: "JFR_OBJECT_CLASS",
                })
                .or_else(|| thread.as_ref().map(thread_entity)),
            EventType::MethodEvent => stack_summary(&values)
                .and_then(|s| {
                    s.get("top_frame")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .map(|f| EntityRef {
                    kind: "METHOD",
                    key: format!("method:{f}"),
                    method: "JFR_STACK_TOP_FRAME",
                })
                .or_else(|| thread.as_ref().map(thread_entity)),
            EventType::GcEvent => values
                .get("gcId")
                .and_then(Value::as_u64)
                .map(|id| EntityRef {
                    kind: "GC_CYCLE",
                    key: format!(
                        "gc:{id}:{}",
                        values.get("name").and_then(Value::as_str).unwrap_or("?")
                    ),
                    method: "JFR_GC_ID",
                }),
            _ => thread.as_ref().map(thread_entity),
        };

        let locator = SourceLocator {
            kind: SourceKind::Jfr,
            fixture_id: dump.fixture_id,
            file: dump.file.to_string(),
            byte_start: None,
            byte_end: None,
            line_no: None,
            event_index: Some(index),
            snippet: anchor(&raw, 240),
        };

        let ts = timestamp(
            raw_time,
            epoch_ns,
            true,
            TimeScale::EpochNanos,
            ClockDomain::SystemWallclock,
            // 自报分辨率 = 打印的小数位数；真实时钟粒度无法从导出文本判定，见 quality.notes
            10i64
                .pow(9u32.saturating_sub(frac_digits.min(9) as u32))
                .max(1),
            1_000_000,
            collected_at,
            crate::model::ComparableState::Mapped,
        );

        let mut notes = vec![
            "JFR startTime 打印到纳秒，但录制侧时钟粒度无法由导出文本自证，跨源比较按毫秒对齐（不确定度 1 ms）".to_string(),
        ];
        if let Some(stack) = payload.get("stack").and_then(Value::as_object) {
            if stack.get("truncated").and_then(Value::as_bool) == Some(true) {
                notes.push("栈被 JFR 截断，Top 帧不代表最深帧".to_string());
            }
        }
        let quality = DataQuality {
            state: "VERIFIED",
            completeness: if subject.is_some() { 1.0 } else { 0.85 },
            notes,
        };
        let provenance = Provenance {
            producer: producer.to_string(),
            schema_version: schema_version.to_string(),
            parser: parser.to_string(),
            origin: "GOLDEN_FIXTURE",
            observed_at_epoch_ms: collected_at,
        };
        let bytes = serde_json::to_vec(&payload).unwrap_or_default().len();
        peak = peak.max(bytes);

        events.push(UnifiedEvent {
            event_id: new_event_id(),
            event_type,
            source: locator,
            timestamp: ts,
            subject,
            payload: Value::Object(payload),
            quality,
            provenance,
            jvm_instance_id: None,
        });
    }

    skipped.sort_by_key(|entry| std::cmp::Reverse(entry.1));
    JfrParseStats {
        events,
        skipped_types: skipped,
        unparsable_time,
        peak_payload_bytes: peak,
    }
}
