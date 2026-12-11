//! 自研解码结果 → 统一模型 [`ParsedRecord`] 的适配器（WP-P3-003 第 3 项）。
//!
//! # 为什么单独成模块
//!
//! `decode.rs` 只管字节到结构，`normalizer.rs` 只管外部工具输出到统一模型；
//! 原生路径的记录构造放这里，三条产出链的 provenance 才能各自单测：
//!
//! | 记录 | producer | 说明 |
//! |---|---|---|
//! | `JFR_CHUNK`（原生） | `native-parser` | 头 + 解码摘要（池/metadata/事件计数） |
//! | `JFR_EVENT_TYPE` | `native-parser` | 来自本 chunk metadata 类型表 |
//! | `JFR_EVENT` | `native-parser` | record 级解码的主产出 |
//! | `JFR_STACK_TRACE` | `native-parser` | 事件携带的栈（仍不区分内联帧） |
//! | `JFR_UNSUPPORTED_EVENT_TYPE` | `native-parser` | 未知/非事件/失败三类，**逐条可见** |
//! | `JFR_CROSS_CHECK` | `cross-check` | 与 `jfr summary` 的计数对照结论 |
//!
//! # 三条硬约束
//!
//! 1. **时间必须带回换算依据**：事件的 epoch 纳秒是 `startTicks` 经
//!    `TimeConverter`（整数除法）换算来的，因此 [`ParsedTimestamp::raw`] 存的是
//!    **原始 tick**，[`ParsedTimestamp::raw_unit`] 是 [`RawUnit::Tick`]，
//!    [`ParsedTimestamp::normalized`] 才是 epoch 纳秒——与 `JPA-02-011` 的
//!    「保留原始值 + 换算依据」一致，不能只给换算结果。
//! 2. **不支持的事件不得静默丢弃**（§7.4 / 计划 §8）：未知 type id、非事件类型、
//!    解码失败三类各自产出显式记录，计数与偏移都进字段。
//! 3. **未解析引用必须降级质量**：`ref(t,k)` 形式的值保留原文，但记录标 `partial`，
//!    下游据此知道这条记录的字段不完整，而不是把占位文本当成真值。

use crate::ir::{
    JvmEventPayload, ParsedPayload, ParsedRecord, ParsedTimestamp, Producer, RecordQuality,
    SourceReference,
};
use crate::native::decode::{ChunkReport, DecodedFile, IssueKind};
use crate::native::event::{Event, Frame};
use crate::native::metadata::TypeDef;
use crate::native::timestamp::TimestampQuality;
use crate::*;
use jpa_kernel::{ClockDomainId, Duration, RawUnit, TimeScale, Timestamp};

/// 原生 record 解码的来源引用（producer 固定 [`Producer::NativeParser`]）。
pub fn native_source(
    source_id: &str,
    format_version: &str,
    options_fingerprint: Option<String>,
) -> SourceReference {
    let mut source = SourceReference::native(source_id, JFR_PARSER_ID, JFR_PARSER_VERSION);
    source.format_version = Some(format_version.to_string());
    source.options_fingerprint = options_fingerprint;
    source
}

/// 交叉校验来源引用（producer 固定 [`Producer::CrossCheck`]，不作为交付数据来源）。
pub fn cross_check_source(
    source_id: &str,
    format_version: &str,
    program: &str,
    version: Option<String>,
) -> SourceReference {
    let mut source = SourceReference::native(source_id, JFR_PARSER_ID, JFR_PARSER_VERSION);
    source.format_version = Some(format_version.to_string());
    source.producer = Producer::CrossCheck {
        program: program.to_string(),
        version,
    };
    source
}

/// 把 [`ChunkReport`] 转为 `JFR_CHUNK` 记录（原生路径的头 + 解码摘要）。
pub fn chunk_record(
    report: &ChunkReport,
    source: &SourceReference,
    record_id: &str,
) -> ParsedRecord {
    let mut fields: Vec<(String, String)> = vec![
        ("chunk_index".to_string(), report.index.to_string()),
        (
            "chunk_offset_bytes".to_string(),
            report.absolute_start.to_string(),
        ),
        (
            "chunk_declared_size_bytes".to_string(),
            report.chunk_size.to_string(),
        ),
        // §7.1 确证字段：@16/@24 不是「未命名常数」，它们是常量池与 metadata 的定位依据
        (
            "constant_pool_offset".to_string(),
            report.constant_pool_offset.to_string(),
        ),
        (
            "metadata_offset".to_string(),
            report.metadata_offset.to_string(),
        ),
        ("start_nanos".to_string(), report.start_nanos.to_string()),
        (
            "duration_nanos".to_string(),
            report.duration_nanos.to_string(),
        ),
        ("start_ticks".to_string(), report.start_ticks.to_string()),
        (
            "ticks_per_second".to_string(),
            report.ticks_per_second.to_string(),
        ),
        ("file_state".to_string(), report.file_state.to_string()),
        ("flag_byte".to_string(), report.flag_byte.to_string()),
        ("finished".to_string(), report.finished.to_string()),
        ("final_chunk".to_string(), report.final_chunk.to_string()),
        ("updating_header".to_string(), report.updating.to_string()),
        ("format_major".to_string(), report.major.to_string()),
        ("format_minor".to_string(), report.minor.to_string()),
        (
            "metadata_reused".to_string(),
            report.metadata_reused.to_string(),
        ),
        (
            "decode_status".to_string(),
            report.status.label().to_string(),
        ),
        ("types".to_string(), report.types.to_string()),
        ("event_types".to_string(), report.event_types.to_string()),
        ("pool_blocks".to_string(), report.pool_blocks.to_string()),
        ("events".to_string(), report.events.to_string()),
        ("event_bytes".to_string(), report.event_bytes.to_string()),
    ];
    if let Some(id) = report.metadata_id {
        fields.push(("metadata_id".to_string(), id.to_string()));
    }
    if !report.status.reason().is_empty() {
        fields.push((
            "decode_reason".to_string(),
            report.status.reason().to_string(),
        ));
    }
    if report.truncated {
        fields.push(("truncated".to_string(), "true".to_string()));
    }
    let timestamp = epoch_timestamp(
        report.start_nanos,
        "JFR chunk header @32 u64 (big-endian) = epoch nanoseconds; layout verified against \
         JDK 21 `jdk.jfr.internal.consumer.ChunkHeader` and cross-calibrated with `jfr summary` \
         on GD-001",
    );
    let mut quality = RecordQuality::verified();
    if report.truncated {
        quality = quality.partial(format!(
            "chunk #{} 声明 {} 字节但文件更短，末尾数据缺失",
            report.index, report.chunk_size
        ));
    }
    if report.updating {
        quality = quality.partial("byte 64 = 255（UPDATING_CHUNK_HEADER）：头字段不可信");
    }
    if !report.finished {
        quality = quality.partial(format!(
            "fileState={} ≠ 0：非终态文件，事件区可能仍在追加",
            report.file_state
        ));
    }
    if !report.status.is_ok() {
        quality = quality.partial(format!(
            "该 chunk 的 record 解码降级为 {}：{}",
            report.status.label(),
            report.status.reason()
        ));
    }
    let payload = JvmEventPayload {
        event_name: format!("jfr.Chunk#{}", report.index),
        type_id: None,
        jvm_instance_id: None,
        duration: (report.duration_nanos > 0)
            .then(|| Duration::from_nanos(report.duration_nanos as i64)),
        timestamp: Some(timestamp),
        fields,
    };
    // 与 `normalizer::chunk_record` 同口径：声明大小越过文件尾时不写长度，
    // 因为「本记录覆盖多少字节」此时确实未知，填声明值等于伪造一个越界区间。
    let mut source = source.clone();
    source.byte_offset = Some(report.absolute_start as u64);
    source.byte_length = (!report.truncated).then_some(report.chunk_size);
    ParsedRecord::new(
        record_id,
        source,
        record_type::CHUNK,
        ParsedPayload::JvmEvent(payload),
        quality,
    )
}

/// 把一条原生解码事件转为 `JFR_EVENT` 记录。
pub fn event_record(
    event: &Event,
    source: &SourceReference,
    record_id: &str,
    divisor: i64,
) -> ParsedRecord {
    let class = classify_event(&event.type_name);
    let mut fields: Vec<(String, String)> = event
        .values
        .iter()
        .map(|(name, value)| (name.clone(), value.compact()))
        .collect();
    fields.push((
        "event_class".to_string(),
        class.map(|c| c.label()).unwrap_or("unmapped").to_string(),
    ));
    fields.push(("chunk_index".to_string(), event.chunk.to_string()));
    fields.push((
        "event_position_bytes".to_string(),
        event.position.to_string(),
    ));
    fields.push((
        "declared_size_bytes".to_string(),
        event.declared_size.to_string(),
    ));
    fields.push(("consumed_bytes".to_string(), event.consumed.to_string()));
    fields.push((
        "size_self_consistent".to_string(),
        event.size_ok.to_string(),
    ));
    if let Some(name) = event.thread_name() {
        fields.push(("thread_name".to_string(), name.to_string()));
    }
    if let Some(id) = event.thread_id() {
        fields.push(("thread_id".to_string(), id.to_string()));
    }
    let frames = event.frames();
    if !frames.is_empty() {
        fields.push(("stack_frame_count".to_string(), frames.len().to_string()));
    }
    if event.has_unresolved() {
        fields.push(("unresolved_refs".to_string(), "true".to_string()));
    }
    // §6.2 诚实性：provenance 进字段，下游不必回头查 metadata 也能判定来源档位
    fields.push(("provenance".to_string(), source.producer.describe()));

    let (ts_quality, span_quality) = event.time_quality;
    let timestamp = tick_timestamp(event, divisor);
    let mut quality = RecordQuality::verified();
    if !event.size_ok {
        quality = quality.partial(format!(
            "声明 size={} 但实际消费 {} 字节，字段边界与头声明不一致",
            event.declared_size, event.consumed
        ));
    }
    if event.has_unresolved() {
        quality = quality.partial("存在未解析的常量池引用，字段值不完整（ref(t,k) 为占位文本）");
    }
    if ts_quality != TimestampQuality::Ok || span_quality != TimestampQuality::Ok {
        quality = quality.partial(format!(
            "时间换算质量：timestamp={ts_quality:?} / duration={span_quality:?}",
            ts_quality = ts_quality,
            span_quality = span_quality
        ));
    }
    if class.is_none() {
        quality = quality.partial(format!(
            "事件类型 {} 未命中 §7.8 分类表，按原文交付（不代表已理解其语义）",
            event.type_name
        ));
    }
    let payload = JvmEventPayload {
        event_name: event.type_name.clone(),
        type_id: Some(event.type_id as i64),
        // JVM 实例身份属数据集层（WP-P3-004 的 entity_store 映射），解析层不臆造
        jvm_instance_id: None,
        duration: (event.duration_nanos != 0 && span_quality == TimestampQuality::Ok)
            .then(|| Duration::from_nanos(event.duration_nanos)),
        timestamp: Some(timestamp),
        fields,
    };
    let source = source
        .clone()
        .with_bytes(event.position as u64, event.declared_size.max(0) as u64);
    ParsedRecord::new(
        record_id,
        source,
        record_type::EVENT,
        ParsedPayload::JvmEvent(payload),
        quality,
    )
}

/// 把事件携带的栈转为 `JFR_STACK_TRACE` 记录（§7.7）。
pub fn stack_record(
    event: &Event,
    source: &SourceReference,
    record_id: &str,
) -> Option<ParsedRecord> {
    let frames = event.frames();
    if frames.is_empty() {
        return None;
    }
    let mut fields: Vec<(String, String)> = frames
        .iter()
        .enumerate()
        .map(|(depth, frame)| (format!("frame_{depth:03}"), frame_text(frame)))
        .collect();
    fields.push(("frame_count".to_string(), frames.len().to_string()));
    fields.push(("event_name".to_string(), event.type_name.clone()));
    fields.push(("event_type_id".to_string(), event.type_id.to_string()));
    fields.push(("chunk_index".to_string(), event.chunk.to_string()));
    if let Some(truncated) = event.stack_trace_truncated() {
        fields.push(("truncated".to_string(), truncated.to_string()));
    }
    let unresolved = frames.iter().filter(|f| f.unresolved).count();
    if unresolved > 0 {
        fields.push(("unresolved_frames".to_string(), unresolved.to_string()));
    }
    let malformed = frames.iter().filter(|f| f.malformed).count();
    if malformed > 0 {
        fields.push(("malformed_frames".to_string(), malformed.to_string()));
    }
    let mut quality = RecordQuality::verified();
    // §7.7 缺口不因走原生路径而关闭：原生栈同样没有内联标记，必须显式承认。
    // 与 `stack_trace.rs::stack_record`（外部通道）保持同一口径：`warning`
    // 不会自动置 partial（只有 blocking 会），所以降级必须显式写。
    quality = quality.partial(format!(
        "{} 帧均无内联标记，无法区分 JIT 内联帧与物理栈帧（§7.7）",
        frames.len()
    ));
    quality = quality.with_issue(ParseIssue::warning(
        jfr_issue::INLINE_FRAME_ORIGIN_UNKNOWN,
        format!(
            "栈轨迹来自原生解码的 jdk.types.StackTrace，{} 帧均无内联标记，\
             无法区分 JIT 内联帧与物理栈帧（§7.7 缺口不因自研解码而关闭）",
            frames.len()
        ),
    ));
    if unresolved > 0 || malformed > 0 {
        quality = quality.partial("存在未解析或结构异常的栈帧");
    }
    let payload = JvmEventPayload {
        event_name: format!("jfr.StackTrace#{}", event.position),
        type_id: None,
        jvm_instance_id: None,
        duration: None,
        timestamp: Some(ParsedTimestamp {
            raw: Some(event.start_ticks.to_string()),
            raw_unit: RawUnit::Tick,
            normalized: None,
            precision: None,
            clock_domain: None,
            monotonic_nanos: Some(event.start_nanos),
            conversion_note: Some(
                "栈记录跟随其事件的时间基准（startTicks），换算见同事件号的 JFR_EVENT 记录"
                    .to_string(),
            ),
        }),
        fields,
    };
    Some(ParsedRecord::new(
        record_id,
        source.clone(),
        record_type::STACK_TRACE,
        ParsedPayload::JvmEvent(payload),
        quality,
    ))
}

/// metadata 类型表里的一个类型 → `JFR_EVENT_TYPE` 记录（§7.4）。
pub fn event_type_record(
    ty: &TypeDef,
    chunk_index: usize,
    source: &SourceReference,
    record_id: &str,
    event_count: Option<u64>,
) -> ParsedRecord {
    let mut fields: Vec<(String, String)> = vec![
        ("type_name".to_string(), ty.name.clone()),
        ("type_id".to_string(), ty.id.to_string()),
        ("chunk_index".to_string(), chunk_index.to_string()),
        ("is_event".to_string(), ty.is_event().to_string()),
        ("simple_type".to_string(), ty.simple_type.to_string()),
        ("has_duration".to_string(), ty.has_duration.to_string()),
        ("field_count".to_string(), ty.fields.len().to_string()),
        (
            "annotation_count".to_string(),
            ty.annotations.len().to_string(),
        ),
    ];
    if let Some(super_type) = &ty.super_type {
        fields.push(("super_type".to_string(), super_type.clone()));
    }
    for (index, field) in ty.fields.iter().enumerate() {
        fields.push((
            format!("field_{index:03}"),
            format!(
                "{}:type={}{}{}",
                field.name,
                field.type_id,
                if field.dimension > 0 {
                    format!("[]x{}", field.dimension)
                } else {
                    String::new()
                },
                if field.constant_pool {
                    "(constantPool)"
                } else {
                    ""
                }
            ),
        ));
    }
    if let Some(count) = event_count {
        fields.push(("event_count".to_string(), count.to_string()));
    }
    fields.push(("provenance".to_string(), source.producer.describe()));
    let payload = JvmEventPayload {
        event_name: ty.name.clone(),
        type_id: Some(ty.id as i64),
        jvm_instance_id: None,
        duration: None,
        timestamp: None,
        fields,
    };
    ParsedRecord::new(
        record_id,
        source.clone(),
        record_type::EVENT_TYPE,
        ParsedPayload::JvmEvent(payload),
        RecordQuality::verified(),
    )
}

/// 一类「解不出来但必须可见」的处置 → `JFR_UNSUPPORTED_EVENT_TYPE` 记录。
///
/// `detail` 必须写明**为什么**没解出来（未知 id / 非事件类型 / 解码失败），
/// 否则这条记录与静默丢弃在下游看来没有区别。
pub fn unsupported_record(
    source: &SourceReference,
    record_id: &str,
    kind: &str,
    type_id: Option<u64>,
    type_name: Option<&str>,
    count: u64,
    detail: &str,
) -> ParsedRecord {
    let mut fields: Vec<(String, String)> = vec![
        ("unsupported_kind".to_string(), kind.to_string()),
        ("count".to_string(), count.to_string()),
        ("provenance".to_string(), source.producer.describe()),
        ("reason".to_string(), detail.to_string()),
    ];
    if let Some(id) = type_id {
        fields.push(("type_id".to_string(), id.to_string()));
    }
    if let Some(name) = type_name {
        fields.push(("type_name".to_string(), name.to_string()));
    }
    let payload = JvmEventPayload {
        event_name: format!("jfr.Unsupported#{kind}"),
        type_id: type_id.map(|id| id as i64),
        jvm_instance_id: None,
        duration: None,
        timestamp: None,
        fields,
    };
    let quality = RecordQuality::verified()
        .partial(format!("{kind}：{detail}"))
        .with_issue(ParseIssue::warning(
            jfr_issue::EVENT_TYPE_UNMAPPED,
            format!("{kind} 共 {count} 条已显式记录，未静默丢弃（§7.4）"),
        ));
    ParsedRecord::new(
        record_id,
        source.clone(),
        record_type::UNSUPPORTED_EVENT_TYPE,
        ParsedPayload::JvmEvent(payload),
        quality,
    )
}

/// 与 `jfr summary` 的计数对照结论 → `JFR_CROSS_CHECK` 记录。
///
/// `summary_counts` 是 `(事件名, 条数, 字节数)` 三元组（取自 `jfr summary` 表格）。
/// 对照结果必须**逐类可查**：相等的只给总数，不等的必须逐条列出两侧读数，
/// 否则下游看到一句“基本一致”就无从判断差在哪。
///
/// 记录本身是**原生解码产出的证据**加上外部工具的读数，producer 必须是
/// `cross-check`，让它与 `external-tool` 交付的事件在数据上可区分
/// （计划 §8：provenance 必须区分，关闭 R-23 的前提）。
pub fn cross_check_record(
    decoded: &DecodedFile,
    summary_counts: &[(String, u64, u64)],
    tool_program: &str,
    tool_version: Option<&str>,
    source: &SourceReference,
    record_id: &str,
) -> ParsedRecord {
    let mut fields: Vec<(String, String)> = vec![
        (
            "native_chunks".to_string(),
            decoded.chunk_count().to_string(),
        ),
        ("native_events".to_string(), decoded.stats.total.to_string()),
        (
            "native_unsupported".to_string(),
            decoded.unsupported_total().to_string(),
        ),
        (
            "size_self_consistency".to_string(),
            format!("{:.6}", decoded.size_self_consistency()),
        ),
        (
            "walk_completed".to_string(),
            decoded.walk_completed().to_string(),
        ),
        (
            "distinct_event_names".to_string(),
            decoded.event_names.len().to_string(),
        ),
        (
            "scan_issue_count".to_string(),
            decoded
                .issues
                .iter()
                .filter(|i| !i.kind.is_informational())
                .count()
                .to_string(),
        ),
        (
            "informational_issue_count".to_string(),
            decoded
                .issues
                .iter()
                .filter(|i| i.kind.is_informational())
                .count()
                .to_string(),
        ),
        (
            "cancelled".to_string(),
            decoded.issue_count(IssueKind::Cancelled).to_string(),
        ),
        ("reference_program".to_string(), tool_program.to_string()),
    ];
    if let Some(version) = tool_version {
        fields.push(("reference_version".to_string(), version.to_string()));
    }
    for (id, name, count, _) in decoded.top_types(16) {
        fields.push((format!("top_{name}"), format!("type_id={id} count={count}")));
    }
    // 逐类对照：相等只计数，不等/单侧缺失必须逐条列出两侧读数
    let mut matched = 0usize;
    let mut mismatched = 0usize;
    let mut summary_only = 0usize;
    for (name, count, _) in summary_counts {
        match decoded.event_names.get(name) {
            Some(ours) if ours == count => matched += 1,
            Some(ours) => {
                mismatched += 1;
                fields.push((
                    format!("diff_{name}"),
                    format!("native={ours} jfr_summary={count}"),
                ));
            }
            None => {
                summary_only += 1;
                fields.push((format!("summary_only_{name}"), count.to_string()));
            }
        }
    }
    let native_only = decoded
        .event_names
        .iter()
        .filter(|(name, _)| !summary_counts.iter().any(|(n, _, _)| n == *name))
        .count();
    for (name, ours) in decoded
        .event_names
        .iter()
        .filter(|(name, _)| !summary_counts.iter().any(|(n, _, _)| n == *name))
        .take(32)
    {
        fields.push((format!("native_only_{name}"), ours.to_string()));
    }
    fields.push(("types_matched".to_string(), matched.to_string()));
    fields.push(("types_mismatched".to_string(), mismatched.to_string()));
    fields.push(("types_summary_only".to_string(), summary_only.to_string()));
    fields.push(("types_native_only".to_string(), native_only.to_string()));
    let payload = JvmEventPayload {
        event_name: "jfr.CrossCheck".to_string(),
        type_id: None,
        jvm_instance_id: None,
        duration: None,
        timestamp: None,
        fields,
    };
    let mut quality = RecordQuality::verified();
    if mismatched > 0 || summary_only > 0 {
        quality = quality.partial(format!(
            "与 `jfr summary` 的计数不一致：{mismatched} 类两侧不等、{summary_only} 类仅外部工具报出、{native_only} 类仅自研解出（差异逐条列在 diff_* / summary_only_* / native_only_* 字段，不得汇总成一句“基本一致”）"
        ));
    }
    ParsedRecord::new(
        record_id,
        source.clone(),
        record_type::CROSS_CHECK,
        ParsedPayload::JvmEvent(payload),
        quality,
    )
}

/// 事件 tick → 带换算依据的时间戳（`RawUnit::Tick` + epoch 纳秒双留）。
fn tick_timestamp(event: &Event, divisor: i64) -> ParsedTimestamp {
    ParsedTimestamp {
        raw: Some(event.start_ticks.to_string()),
        raw_unit: RawUnit::Tick,
        normalized: Some(Box::new(Timestamp::from_raw(
            event.start_nanos,
            RawUnit::Nanosecond,
            ClockDomainId::host_wall_clock(),
            TimeScale::UnixTime,
        ))),
        precision: (divisor > 0).then(|| Duration::from_nanos(divisor)),
        clock_domain: Some(ClockDomainId::host_wall_clock()),
        monotonic_nanos: Some(event.start_ticks),
        conversion_note: Some(format!(
            "epoch_ns = chunkHeader.startNanos + (event.startTicks - chunkHeader.startTicks) / divisor, \
             divisor = ticksPerSecond / 1e9 = {divisor}（JDK 21 `TimeConverter` 整数除法，逐行同型）"
        )),
    }
}

/// 已经是 epoch 纳秒的量 → 时间戳（chunk 头 @32 用）。
fn epoch_timestamp(epoch_nanos: u64, note: &str) -> ParsedTimestamp {
    ParsedTimestamp {
        raw: Some(epoch_nanos.to_string()),
        raw_unit: RawUnit::Nanosecond,
        normalized: Some(Box::new(Timestamp::from_raw(
            epoch_nanos as i64,
            RawUnit::Nanosecond,
            ClockDomainId::host_wall_clock(),
            TimeScale::UnixTime,
        ))),
        precision: Some(Duration::from_nanos(1)),
        clock_domain: Some(ClockDomainId::host_wall_clock()),
        monotonic_nanos: None,
        conversion_note: Some(note.to_string()),
    }
}

/// 一帧的可读文本（`类.方法(源文件:行)`，与 `jfr print` 的观感可比对）。
fn frame_text(frame: &Frame) -> String {
    let mut text = frame.qualified();
    if !frame.file.is_empty() || frame.line >= 0 {
        text.push_str(&format!(
            "({}{})",
            frame.file,
            if frame.line >= 0 {
                format!(":{}", frame.line)
            } else {
                String::new()
            }
        ));
    }
    if frame.unresolved {
        text.push_str(" [unresolved]");
    }
    if frame.malformed {
        text.push_str(" [malformed]");
    }
    text
}
