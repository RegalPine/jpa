//! JPA-07-004 §7.8 事件分类与规范化记录产出（八类输出的映射点）。

use crate::error::{issue_codes, ParseIssue, ParserResult};
use crate::options::ParseOptions;
use crate::sink::{BatchWriter, ParseSink};
use crate::*;
use jpa_kernel::{Duration, Timestamp};

/// 整份 recording 的聚合视图（§7.6 的 Recording Start / End 由此产生）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecordingSummary {
    /// chunk 数量
    pub chunk_count: usize,
    /// 最早 chunk 起始（epoch ns）
    pub recording_start_ns: Option<u64>,
    /// 最晚 chunk 结束（epoch ns）
    pub recording_end_ns: Option<u64>,
    /// 声明总字节
    pub declared_bytes: u64,
    /// 格式版本原文（如 `2.1`）
    pub format_version: Option<String>,
}

impl RecordingSummary {
    /// 从扫描结果聚合。多 chunk 时取并集范围，而不是首个 chunk 的范围。
    pub fn aggregate(scan: &ChunkScan) -> Self {
        let mut out = Self {
            chunk_count: scan.chunks.len(),
            ..Self::default()
        };
        for chunk in &scan.chunks {
            out.recording_start_ns = Some(match out.recording_start_ns {
                Some(existing) => existing.min(chunk.header.start_nanos),
                None => chunk.header.start_nanos,
            });
            out.recording_end_ns = Some(match out.recording_end_ns {
                Some(existing) => existing.max(chunk.header.end_time_ns()),
                None => chunk.header.end_time_ns(),
            });
            out.declared_bytes = out.declared_bytes.saturating_add(chunk.header.chunk_size);
        }
        out.format_version = scan
            .chunks
            .first()
            .map(|chunk| chunk.header.format_version().raw);
        out
    }

    /// recording 总时长（无法确定时 `None`，不用 0 冒充）。
    pub fn duration(&self) -> Option<Duration> {
        match (self.recording_start_ns, self.recording_end_ns) {
            (Some(start), Some(end)) if end >= start => Some(Duration::from_nanos(
                i64::try_from(end - start).unwrap_or(i64::MAX),
            )),
            _ => None,
        }
    }
}

/// §7.8 要求的十类输出之一（JPA 统一模型侧的事件分类）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EventClass {
    /// JVM 事件（§7.8 第 1 项，兜底类）
    JvmEvent,
    /// GC 事件
    GcEvent,
    /// 分配事件
    AllocationEvent,
    /// CPU 采样
    CpuSample,
    /// 线程事件
    ThreadEvent,
    /// 锁事件
    LockEvent,
    /// 安全点事件
    SafepointEvent,
    /// 编译事件
    CompilationEvent,
    /// 类加载事件
    ClassLoadingEvent,
    /// Metadata 实体
    MetadataEntity,
}

impl EventClass {
    /// 分类标签（写入记录的 `event_name` 辅助字段与报告）。
    pub const fn label(self) -> &'static str {
        match self {
            EventClass::JvmEvent => "jvm-event",
            EventClass::GcEvent => "gc-event",
            EventClass::AllocationEvent => "allocation-event",
            EventClass::CpuSample => "cpu-sample",
            EventClass::ThreadEvent => "thread-event",
            EventClass::LockEvent => "lock-event",
            EventClass::SafepointEvent => "safepoint-event",
            EventClass::CompilationEvent => "compilation-event",
            EventClass::ClassLoadingEvent => "class-loading-event",
            EventClass::MetadataEntity => "metadata-entity",
        }
    }

    /// §7.8 十类清单（顺序与规范原文一致）。
    pub const ALL: [EventClass; 10] = [
        EventClass::JvmEvent,
        EventClass::GcEvent,
        EventClass::AllocationEvent,
        EventClass::CpuSample,
        EventClass::ThreadEvent,
        EventClass::LockEvent,
        EventClass::SafepointEvent,
        EventClass::CompilationEvent,
        EventClass::ClassLoadingEvent,
        EventClass::MetadataEntity,
    ];
}

/// JFR 事件类型前缀 → [`EventClass`] 的映射表。
///
/// 表的**顺序有意义**：先匹配长前缀/特例，`jdk.GC*` 必须早于宽泛的 `jdk.`。
/// 这张表只服务 §7.8 的输出分类，**不是**事件结构定义——§7.4 明令
/// 「不得将所有未知事件强制映射到固定事件结构」，因此未命中表的事件仍按
/// [`EventClass::JvmEvent`] 交付并附 [`jfr_issue::EVENT_TYPE_UNMAPPED`]，
/// 原始类型名与全部可见字段原样保留（[`classify_event`] 文档）。
pub(crate) const EVENT_PREFIXES: &[(&str, EventClass)] = &[
    ("jdk.GarbageCollection", EventClass::GcEvent),
    ("jdk.GCPhase", EventClass::GcEvent),
    ("jdk.GCHeap", EventClass::GcEvent),
    ("jdk.G1", EventClass::GcEvent),
    ("jdk.ZGC", EventClass::GcEvent),
    ("jdk.Shenandoah", EventClass::GcEvent),
    ("jdk.Serial", EventClass::GcEvent),
    ("jdk.Parallel", EventClass::GcEvent),
    ("jdk.ObjectAllocation", EventClass::AllocationEvent),
    ("jdk.ObjectCount", EventClass::AllocationEvent),
    ("jdk.ExecutionSample", EventClass::CpuSample),
    ("jdk.NativeExecutionSample", EventClass::CpuSample),
    ("jdk.CPULoad", EventClass::CpuSample),
    ("jdk.Thread", EventClass::ThreadEvent),
    ("jdk.JavaMonitor", EventClass::LockEvent),
    ("jdk.SocketRead", EventClass::LockEvent),
    ("jdk.SocketWrite", EventClass::LockEvent),
    ("jdk.Safepoint", EventClass::SafepointEvent),
    ("jdk.Compiler", EventClass::CompilationEvent),
    ("jdk.Compilation", EventClass::CompilationEvent),
    ("jdk.ClassLoad", EventClass::ClassLoadingEvent),
    ("jdk.Class", EventClass::ClassLoadingEvent),
    ("jdk.Module", EventClass::MetadataEntity),
    ("jdk.MetadataEvent", EventClass::MetadataEntity),
];

/// 按 §7.8 分类；未命中返回 `None`（调用方据此打 `EVENT_TYPE_UNMAPPED`）。
pub fn classify_event(event_type: &str) -> Option<EventClass> {
    EVENT_PREFIXES
        .iter()
        .find(|(prefix, _)| event_type.starts_with(prefix))
        .map(|(_, class)| *class)
}

/// 把 [`Chunk`] 转为一条统一模型记录。
///
/// `decode` 是自研解码器对**同一个 chunk** 的处置报告（按 index 对齐）。严格视图
/// 仍是 chunk 身份与边界的唯一权威（P2 已验收），因此不另开一条 `JFR_CHUNK`，
/// 而是把解码摘要作为字段合入同一条记录；两个视图 chunk 数不一致时调用方会传
/// `None` 并上报 `CHUNK_VIEW_MISMATCH`。
pub(crate) fn chunk_record(
    chunk: &Chunk,
    source: &SourceReference,
    record_id: &str,
    decode: Option<&crate::native::decode::ChunkReport>,
) -> ParsedRecord {
    let header = &chunk.header;
    let mut fields: Vec<(String, String)> = vec![
        ("chunk_index".to_string(), chunk.index.to_string()),
        ("chunk_offset_bytes".to_string(), chunk.offset.to_string()),
        (
            "chunk_declared_size_bytes".to_string(),
            header.chunk_size.to_string(),
        ),
        (
            "constant_pool_offset".to_string(),
            header.constant_pool_offset.to_string(),
        ),
        (
            "chunk_duration_ns".to_string(),
            header.duration_nanos.to_string(),
        ),
        ("format_major".to_string(), header.major.to_string()),
        ("format_minor".to_string(), header.minor.to_string()),
        // POC-03 已对照 JDK 21 `ChunkHeader` 确证这三个字段（旧名 content_size /
        // opaque_u64_at_24/48/56 已被推翻），因此这里直接用语义名。
        (
            "metadata_offset".to_string(),
            header.metadata_offset.to_string(),
        ),
        ("start_ticks".to_string(), header.start_ticks.to_string()),
        (
            "ticks_per_second".to_string(),
            header.ticks_per_second.to_string(),
        ),
        ("file_state".to_string(), header.file_state.to_string()),
        ("flag_byte".to_string(), header.flag_byte.to_string()),
    ];
    if chunk.truncated {
        fields.push(("truncated".to_string(), "true".to_string()));
    }
    if let Some(report) = decode {
        // 解码摘要：只能代表示「本解码器看到了什么」，不当作 JVM 事实
        fields.push((
            "decode_status".to_string(),
            report.status.label().to_string(),
        ));
        fields.push(("decoded_events".to_string(), report.events.to_string()));
        fields.push((
            "decoded_event_bytes".to_string(),
            report.event_bytes.to_string(),
        ));
        fields.push(("decoded_types".to_string(), report.types.to_string()));
        fields.push((
            "decoded_event_types".to_string(),
            report.event_types.to_string(),
        ));
        fields.push(("pool_blocks".to_string(), report.pool_blocks.to_string()));
        fields.push((
            "metadata_id".to_string(),
            report
                .metadata_id
                .map(|id| id.to_string())
                .unwrap_or_else(|| "unknown".to_string()),
        ));
        fields.push((
            "metadata_reused".to_string(),
            report.metadata_reused.to_string(),
        ));
        if let Some(reason) = (!report.status.is_ok()).then(|| report.status.reason()) {
            fields.push(("decode_status_reason".to_string(), reason.to_string()));
        }
    }
    let payload = JvmEventPayload {
        event_name: format!("jfr.Chunk#{}", chunk.index),
        type_id: None,
        jvm_instance_id: None,
        duration: (header.duration_nanos > 0)
            .then(|| Duration::from_nanos(header.duration_nanos as i64)),
        timestamp: Some(header.start_timestamp()),
        fields,
    };
    // 定位长度只拿「本 chunk 实际覆盖的字节」：`chunk_size` 是从头里读的原始
    // 声明值，`truncated` 为真时它越过文件尾（fuzz 能把 `u64::MAX` 递到这里）。
    // 拿它当 byte_length 会让下游按越界区间取数，所以范围未知时宁可为 `None`。
    let mut source = source.clone();
    source.byte_offset = Some(chunk.offset);
    source.byte_length = (!chunk.truncated).then_some(header.chunk_size);
    let quality = if chunk.truncated {
        RecordQuality::verified().partial(format!(
            "chunk #{} 声明 {} 字节但文件更短，末尾数据缺失",
            chunk.index, header.chunk_size
        ))
    } else {
        RecordQuality::verified()
    };
    ParsedRecord::new(
        record_id,
        source,
        record_type::CHUNK,
        ParsedPayload::JvmEvent(payload),
        quality,
    )
}

/// 把 [`RecordingSummary`] 转为一条记录（§7.6 的 Recording Start/End 落点）。
pub(crate) fn recording_record(
    summary: &RecordingSummary,
    scan: &ChunkScan,
    source: &SourceReference,
    record_id: &str,
    file_len: u64,
) -> ParsedRecord {
    let mut fields: Vec<(String, String)> = vec![
        ("chunk_count".to_string(), summary.chunk_count.to_string()),
        (
            "recording_start_epoch_ns".to_string(),
            summary.recording_start_ns.unwrap_or(0).to_string(),
        ),
        (
            "recording_end_epoch_ns".to_string(),
            summary.recording_end_ns.unwrap_or(0).to_string(),
        ),
        (
            "declared_chunk_bytes".to_string(),
            summary.declared_bytes.to_string(),
        ),
        ("input_bytes".to_string(), file_len.to_string()),
        ("magic_occurrences".to_string(), scan.magic_hits.to_string()),
        (
            "spurious_magic_count".to_string(),
            scan.spurious_magic_count.to_string(),
        ),
        // POC-03 结论：多余命中里被确认为 flush 头快照的份额（GD-001 = 30/30）
        (
            "header_snapshot_count".to_string(),
            scan.snapshot_count.to_string(),
        ),
    ];
    if let Some(version) = &summary.format_version {
        fields.push(("chunk_format_version".to_string(), version.clone()));
    }
    if scan.version_mixed() {
        fields.push(("mixed_chunk_versions".to_string(), "true".to_string()));
    }
    let timestamp = scan
        .chunks
        .first()
        .map(|chunk| chunk.header.start_timestamp())
        .or_else(|| {
            scan.chunks
                .last()
                .map(|chunk| chunk.header.start_timestamp())
        });
    let payload = JvmEventPayload {
        event_name: "jfr.Recording".to_string(),
        type_id: None,
        jvm_instance_id: None,
        duration: summary.duration(),
        timestamp,
        fields,
    };
    let quality = if scan.has_truncation() {
        RecordQuality::verified().partial("chunk 链未走到文件末尾或末 chunk 被截断")
    } else {
        RecordQuality::verified()
    };
    ParsedRecord::new(
        record_id,
        source.clone(),
        record_type::RECORDING,
        ParsedPayload::JvmEvent(payload),
        quality,
    )
}

/// 把一条 [`ExternalEvent`] 转为 `JFR_EVENT` 记录。
pub(crate) fn event_record(
    event: &ExternalEvent,
    source: &SourceReference,
    record_id: &str,
    format_version: Option<&str>,
) -> ParsedRecord {
    let mut fields = event.fields.clone();
    fields.push(("provenance".to_string(), source.producer.describe()));
    if let Some(name) = &event.thread_name {
        fields.push(("thread_name".to_string(), clamp_chars(name, 128)));
    }
    if let Some(id) = event.thread_id {
        fields.push(("thread_java_id".to_string(), id.to_string()));
    }
    fields.push((
        "event_class".to_string(),
        event.class_of().label().to_string(),
    ));
    fields.push(("frame_count".to_string(), event.frames.len().to_string()));
    let timestamp = event
        .start_time_raw
        .as_deref()
        .and_then(parse_event_timestamp);
    if timestamp.is_none() {
        fields.push(("start_time_unresolved".to_string(), "true".to_string()));
    }
    let duration = event
        .duration_raw
        .as_deref()
        .and_then(parse_period_duration);
    let payload = JvmEventPayload {
        // §7.8 末句：原始 Event Type 必须保留，这里就是它的位置
        event_name: event.event_type.clone(),
        type_id: None,
        jvm_instance_id: None,
        duration,
        timestamp: timestamp.clone(),
        fields,
    };
    let mut quality = RecordQuality::verified();
    if event.start_time_raw.is_some() && !field_has_time_resolved(&payload) {
        quality = quality.with_issue(ParseIssue::warning(
            jfr_issue::EVENT_TIME_UNRESOLVED,
            format!("事件 {} 的 startTime 无法换算为 epoch", event.event_type),
        ));
    }
    if classify_event(&event.event_type).is_none() {
        quality = quality.with_issue(ParseIssue::info(
            jfr_issue::EVENT_TYPE_UNMAPPED,
            format!(
                "事件类型 {} 不在 §7.8 输出清单的映射表内，按 jvm-event 交付并保留原文（§7.4 不强制映射）",
                event.event_type
            ),
        ));
    }
    if let Some(version) = format_version {
        quality = quality.with_issue(ParseIssue::info(
            issue_codes::UNKNOWN_SEMANTIC_FIELD,
            format!("record 由外部工具按 chunk 格式 {version} 解码"),
        ));
    }
    // §13.2：`ParsedRecord::new` 已从 JvmEvent 载荷里取时间，这里不再手工回填
    ParsedRecord::new(
        record_id,
        source.clone().with_record(record_index_of(record_id)),
        record_type::EVENT,
        ParsedPayload::JvmEvent(payload),
        quality,
    )
}

/// 事件时间是否真的换算出来了。
fn field_has_time_resolved(payload: &JvmEventPayload) -> bool {
    payload
        .timestamp
        .as_ref()
        .and_then(|value| value.normalized.as_ref())
        .is_some()
}

/// 从 `jfr-event-7` 这样的 record id 里取回事件序号。
pub(crate) fn record_index_of(record_id: &str) -> u64 {
    record_id
        .rsplit('-')
        .next()
        .and_then(|tail| tail.parse::<u64>().ok())
        .unwrap_or(0)
}

/// 交付一条记录并按口径计数。
///
/// 降级记录（partial）与 `Unknown` 载荷都计入 `unknown` 而不是 `success`：
/// §18.3 要区分「成功/失败/跳过/未知」，把 partial 算成功会让
/// [`ParseReport::is_partial`] 失真，§10 要求的「降级必须可观测」就落空了。
pub(crate) fn emit_record(
    writer: &mut BatchWriter<'_, dyn ParseSink + '_>,
    counts: &mut OutcomeCounts,
    record: ParsedRecord,
) -> ParserResult<()> {
    let degraded = record.is_partial() || matches!(record.payload, ParsedPayload::Unknown(_));
    writer.push(record, Timestamp::now())?;
    if degraded {
        counts.unknown += 1;
    } else {
        counts.success += 1;
    }
    Ok(())
}

/// 描述 record 级解码的来源引用（producer 必须是
/// [`Producer::ExternalTool`]，与原生记录在数据上可区分）。
pub(crate) fn external_source(
    source_id: &str,
    tool: &JfrTool,
    version: &str,
    options: &ParseOptions,
) -> SourceReference {
    let mut reference = SourceReference::external(
        source_id,
        JFR_PARSER_ID,
        JFR_PARSER_VERSION,
        tool.label(),
        tool.version.clone(),
        None,
    );
    reference.format_version = Some(version.to_string());
    reference.options_fingerprint = Some(options.fingerprint());
    reference
}

/// 工具缺失时为 §7.8 某一类输出生成的显式「不支持」记录（不静默丢弃）。
pub(crate) fn unsupported_record(
    class: EventClass,
    source: &SourceReference,
    record_id: &str,
    reason: &str,
) -> ParsedRecord {
    let representatives: Vec<&str> = EVENT_PREFIXES
        .iter()
        .filter(|(_, mapped)| *mapped == class)
        .map(|(prefix, _)| *prefix)
        .collect();
    let payload = ParsedPayload::Unknown(RawPayloadReference {
        byte_offset: None,
        byte_length: None,
        type_tag: Some(if representatives.is_empty() {
            class.label().to_string()
        } else {
            representatives.join(",")
        }),
        unknown_fields: vec![format!("external jfr tool unavailable: {reason}")],
        digest: None,
    });
    let quality = RecordQuality::verified().partial(format!(
        "{class:#?} 类事件的 record 级解码需要外部 `jfr` 工具；当前不可用（{reason}）"
    ));
    ParsedRecord::new(
        record_id,
        source.clone(),
        record_type::UNSUPPORTED_EVENT_TYPE,
        payload,
        quality,
    )
}
