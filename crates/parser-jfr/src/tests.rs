// 搬迁自 P2 的同名单元用例模块（断言与夹具未改）。
// 本文件被 lib.rs 以 `include!` 拼到 crate 根，因此不得写 `//!` 内部文档。

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use jpa_kernel::{ClockDomainId, RawUnit};
    // 只有下面两个 `#[cfg(unix)]` 用例（跑真 `jfr` 外部工具）会解构它，导入须同臂门控。
    #[cfg(unix)]
    use crate::ir::Producer;
    use crate::sink::MemorySink;

    /// **真实样本**编译期内联：路径写错或样本被删都会直接编译失败。
    const GD001: &[u8] = include_bytes!(
        "../../../tests/fixtures/jfr/GD-001-jdk21-darwin-arm64-baseline/raw/recording.jfr"
    );

    /// 构造一个合成的多 chunk JFR（每个 chunk 恰好 `size` 字节，头 68 字节大端）。
    fn synthetic(chunks: &[(u64, u64, u64)]) -> Vec<u8> {
        let mut out = Vec::new();
        for (size, start_ns, duration_ns) in chunks {
            let size = *size as usize;
            let mut head = vec![0u8; CHUNK_HEADER_BYTES];
            head[..4].copy_from_slice(&JFR_MAGIC);
            head[4..6].copy_from_slice(&2u16.to_be_bytes());
            head[6..8].copy_from_slice(&1u16.to_be_bytes());
            head[8..16].copy_from_slice(&size.to_be_bytes());
            head[16..24].copy_from_slice(&(size.saturating_sub(95)).to_be_bytes());
            head[24..32].copy_from_slice(&8261u64.to_be_bytes());
            head[32..40].copy_from_slice(&start_ns.to_be_bytes());
            head[40..48].copy_from_slice(&duration_ns.to_be_bytes());
            head[48..56].copy_from_slice(&277_916_667u64.to_be_bytes());
            head[56..64].copy_from_slice(&1_000_000_000u64.to_be_bytes());
            out.extend_from_slice(&head);
            // 数据区：故意塞一个假 FLR magic，验证「扫 magic 会切出假 chunk」
            out.extend_from_slice(b"FLR\x00\x00\x02\x00\x01");
            out.resize(
                out.len() + size.saturating_sub(CHUNK_HEADER_BYTES + 8),
                0xAB,
            );
        }
        out
    }

    fn parse_bytes(bytes: &[u8], parser: JfrParser) -> (ParseReport, MemorySink) {
        let mut sink = MemorySink::new();
        let report = parser
            .parse(
                ParserInput::memory(bytes.to_vec()),
                ParseOptions::default(),
                &mut sink,
            )
            .expect("JFR 应可解析");
        (report, sink)
    }

    #[test]
    fn measured_gd001_header_layout_is_encoded() {
        // 断言的是「模块文档里那张实测表」真的落进了代码，而不是只写在注释里
        let header = ChunkHeader::parse(GD001, 0, 0).expect("GD-001 首个 chunk 头应可读");
        assert_eq!(header.major, 2);
        assert_eq!(header.minor, 1);
        assert_eq!(header.chunk_size, GD001.len() as u64, "@8 = 文件长度");
        // P2 曾把 @16 误读为 content_size、把 @24/@48/@56 当作 opaque 字段；
        // POC-03 对 JDK 21 消费端源码 + 实测已推翻该结论（偏差 D-33）。
        assert_eq!(header.constant_pool_offset, 651_538, "@16 = 常量池位置");
        assert_eq!(header.metadata_offset, 8261, "@24 = metadata 事件位置");
        assert_eq!(header.start_nanos, 1_795_876_134_884_637_000);
        assert_eq!(header.duration_nanos, 30_011_085_000);
        assert_eq!(header.start_ticks, 277_916_667, "@48 = 计时基准 tick");
        assert_eq!(header.ticks_per_second, 1_000_000_000, "@56 = 计时频率");
        assert_eq!(header.format_version().raw, "2.1");
        assert!(header.start_time_is_plausible());
        // byte 64 = fileState（0 = FINISHED）、byte 67 = flagByte；@64 是 4 字节字，
        // GD-001 实测为 00 00 00 01 → flagByte=1，未置 MASK_FINAL_CHUNK(0x02)。
        assert_eq!(header.file_state, 0);
        assert!(header.is_finished());
        assert!(!header.is_updating());
        assert_eq!(header.flag_byte, 1);
        assert!(
            !header.is_final_chunk(),
            "实测值必须照实断言，不得为了「末块应有 final 标志」而改位定义"
        );
    }

    /// §7.3 的核心证据：链式推进得 1 个 chunk，朴素扫 magic 得 31 处。
    #[test]
    fn real_file_chunks_come_from_size_chain_not_magic_scan() {
        let scan = scan_chunks(GD001);
        assert_eq!(scan.chunks.len(), 1, "`jfr summary` 报 Chunks: 1");
        assert_eq!(
            scan.magic_hits, 31,
            "GD-001 里 FLR+00 02 00 01 实测出现 31 次"
        );
        assert_eq!(
            scan.spurious_magic_count, 30,
            "差值必须被显式记为假阳性，否则等于承认可以按 magic 切块"
        );
        assert!(scan.reached_end, "chunk 链应走到文件末尾");
        assert!(!scan.has_truncation());
        assert!(scan
            .issues
            .iter()
            .any(|issue| issue.code == jfr_issue::SPURIOUS_CHUNK_MAGIC));
    }

    #[test]
    fn chain_advances_across_multiple_chunks() {
        // 「不能假设整个 JFR 文件只有一个 Chunk」——两个 chunk 必须都找到
        let bytes = synthetic(&[
            (4096, 1_800_000_000_000_000_000, 1_000_000_000),
            (2048, 1_800_000_001_000_000_000, 500_000_000),
        ]);
        let scan = scan_chunks(&bytes);
        assert_eq!(scan.chunks.len(), 2);
        assert_eq!(scan.chunks[1].offset, 4096);
        assert!(scan.reached_end);
        let summary = RecordingSummary::aggregate(&scan);
        assert_eq!(summary.chunk_count, 2);
        assert_eq!(summary.recording_start_ns, Some(1_800_000_000_000_000_000));
        assert_eq!(summary.recording_end_ns, Some(1_800_000_001_500_000_000));
        assert_eq!(
            summary.duration().map(|d| d.as_nanos()),
            Some(1_500_000_000)
        );
    }

    #[test]
    fn truncated_final_chunk_is_reported_not_silently_accepted() {
        let mut bytes = synthetic(&[(4096, 1_800_000_000_000_000_000, 1_000_000_000)]);
        bytes.truncate(3000);
        let scan = scan_chunks(&bytes);
        assert_eq!(scan.chunks.len(), 1, "头仍可读，chunk 要保留");
        assert!(scan.chunks[0].truncated);
        assert!(scan.has_truncation());
        assert!(!scan.reached_end);
        assert!(scan
            .issues
            .iter()
            .any(|issue| issue.code == jfr_issue::CHUNK_TRUNCATED));
    }

    #[test]
    fn incomplete_header_is_file_truncation() {
        let mut bytes = vec![0u8; 40];
        bytes[..4].copy_from_slice(&JFR_MAGIC);
        let scan = scan_chunks(&bytes);
        assert!(scan.chunks.is_empty());
        assert!(scan
            .issues
            .iter()
            .any(|issue| issue.code == issue_codes::FILE_TRUNCATED));
    }

    /// 声明大小为 0 时必须停下并报错，绝不退化成「继续搜下一个 magic」。
    #[test]
    fn unusable_chunk_size_stops_the_chain_instead_of_guessing() {
        let mut bytes = synthetic(&[(4096, 1_800_000_000_000_000_000, 1_000_000_000)]);
        // 把第一个 chunk 的 @8 声明大小改成 8（小于头长）
        bytes[8..16].copy_from_slice(&8u64.to_be_bytes());
        let scan = scan_chunks(&bytes);
        assert!(scan.chunks.is_empty(), "不可用的大小不能产生 chunk");
        assert!(scan
            .issues
            .iter()
            .any(|issue| issue.code == jfr_issue::CHUNK_SIZE_OUT_OF_RANGE));
    }

    #[test]
    fn implausible_start_time_is_flagged_but_chunk_survives() {
        // @32 落着小常数量级 → 明显不是 epoch ns，但边界仍可用（时间降级≠丢弃）
        let bytes = synthetic(&[(4096, 8261, 1_000_000_000)]);
        let scan = scan_chunks(&bytes);
        assert_eq!(scan.chunks.len(), 1);
        assert!(scan
            .issues
            .iter()
            .any(|issue| issue.code == jfr_issue::CHUNK_TIME_IMPLAUSIBLE));
    }

    #[test]
    fn misaligned_magic_inside_data_is_not_a_chunk_boundary() {
        // 第二个 FLR 出现在数据区中间（不是 chain 点）→ 只能得 1 个 chunk
        let mut bytes = synthetic(&[(4096, 1_800_000_000_000_000_000, 1_000_000_000)]);
        let insert = 1200;
        bytes[insert..insert + 4].copy_from_slice(&JFR_MAGIC);
        let scan = scan_chunks(&bytes);
        assert_eq!(scan.chunks.len(), 1);
        assert!(scan.spurious_magic_count >= 1);
    }

    #[test]
    fn naive_magic_scan_counts_every_occurrence() {
        let naive = scan_magic(GD001);
        assert_eq!(naive.magic_hits, 31);
        assert!(naive.plausible_hits >= 1);
        // 短输入不越界
        assert_eq!(scan_magic(b"FLR").magic_hits, 0);
    }

    #[test]
    fn chunk_records_keep_raw_values_and_conversion_basis() {
        // §7.6：转换必须保留原始时间值与依据
        let (report, sink) = parse_bytes(GD001, JfrParser::native_only());
        let chunks = sink.records_of_type(record_type::CHUNK);
        assert_eq!(chunks.len(), 1);
        let timestamp = chunks[0].timestamp.as_ref().expect("chunk 记录应带时间");
        assert_eq!(timestamp.raw.as_deref(), Some("1795876134884637000"));
        assert_eq!(
            timestamp.clock_domain,
            Some(ClockDomainId::host_wall_clock())
        );
        let note = timestamp.conversion_note.clone().expect("必须写明换算依据");
        assert!(note.contains("@32"), "要指出字段位置: {note}");
        assert!(
            note.contains("calibrated") || note.contains("实测"),
            "要说明布局来源不是公开规范: {note}"
        );
        assert_eq!(field(chunks[0], "format_major"), Some("2"));
        assert_eq!(
            field(chunks[0], "metadata_offset"),
            Some("8261"),
            "POC-03 已确证 @24 是 metadata 位置，必须用 JDK 语义名而不是位置原名"
        );
        // 解码摘要必须落在同一条 chunk 记录上（不另开一条冒充第二个 chunk）
        assert_eq!(field(chunks[0], "decode_status"), Some("ok"));
        assert!(
            field(chunks[0], "decoded_events")
                .unwrap_or_default()
                .parse::<u64>()
                .map(|v| v > 0)
                .unwrap_or(false),
            "自研解码的事件数要进 chunk 记录: {:?}",
            field(chunks[0], "decoded_events")
        );
        assert_eq!(report.counts.total(), sink.record_count() as u64);
    }

    #[test]
    fn recording_record_aggregates_across_chunks() {
        let bytes = synthetic(&[
            (4096, 1_800_000_000_000_000_000, 1_000_000_000),
            (2048, 1_800_000_002_000_000_000, 1_000_000_000),
        ]);
        let (_report, sink) = parse_bytes(&bytes, JfrParser::native_only());
        let recordings = sink.records_of_type(record_type::RECORDING);
        assert_eq!(recordings.len(), 1);
        assert_eq!(field(recordings[0], "chunk_count"), Some("2"));
        assert_eq!(
            field(recordings[0], "recording_end_epoch_ns"),
            Some("1800000003000000000")
        );
        assert_eq!(
            field(recordings[0], "spurious_magic_count"),
            Some("2"),
            "两个数据区假 FLR 都要被记账"
        );
    }

    #[test]
    fn mixed_chunk_versions_are_reported() {
        let mut bytes = synthetic(&[
            (4096, 1_800_000_000_000_000_000, 1_000_000_000),
            (2048, 1_800_000_002_000_000_000, 1_000_000_000),
        ]);
        // 把第二个 chunk 的主版本改成 3
        let second = 4096 + 4;
        bytes[second..second + 2].copy_from_slice(&3u16.to_be_bytes());
        let scan = scan_chunks(&bytes);
        assert!(scan.version_mixed());
        assert!(!scan.format_version().is_none());
    }

    #[test]
    fn every_non_fallback_output_class_has_a_representative_type() {
        // §7.8 十类必须全部可达；JvmEvent 是兜底类（未命中时归它），
        // MetadataEntity 走 `jfr metadata` 而非事件流，故不要求前缀映射。
        for class in EventClass::ALL {
            assert!(!class.label().is_empty());
            if matches!(class, EventClass::JvmEvent | EventClass::MetadataEntity) {
                continue;
            }
            assert!(
                EVENT_PREFIXES.iter().any(|(_, mapped)| *mapped == class),
                "{class:?} 没有任何 JFR 类型前缀映射到它"
            );
        }
        assert_eq!(EventClass::ALL.len(), 10);
        // 抽查真实类型名（GD-001 `jfr summary` 里出现过的）
        assert_eq!(
            classify_event("jdk.GarbageCollection"),
            Some(EventClass::GcEvent)
        );
        assert_eq!(
            classify_event("jdk.ObjectAllocationSample"),
            Some(EventClass::AllocationEvent)
        );
        assert_eq!(
            classify_event("jdk.ExecutionSample"),
            Some(EventClass::CpuSample)
        );
        assert_eq!(
            classify_event("jdk.JavaMonitorEnter"),
            Some(EventClass::LockEvent)
        );
        assert_eq!(
            classify_event("jdk.SafepointBegin"),
            Some(EventClass::SafepointEvent)
        );
        assert_eq!(
            classify_event("jdk.ThreadPark"),
            Some(EventClass::ThreadEvent)
        );
        assert_eq!(
            classify_event("jdk.ClassLoad"),
            Some(EventClass::ClassLoadingEvent)
        );
    }

    /// §7.4：未知事件不得被强制映射；未命中要显式打标。
    #[test]
    fn unmapped_event_type_keeps_original_name_and_is_flagged() {
        let event = ExternalEvent {
            event_type: "com.acme.CustomBusinessMetric".to_string(),
            start_time_raw: Some("2026-11-28T22:28:55.123456789+08:00".to_string()),
            duration_raw: None,
            fields: vec![("orderId".to_string(), "A-7".to_string())],
            frames: Vec::new(),
            stack_truncated: false,
            thread_name: Some("worker-1".to_string()),
            thread_id: Some(42),
        };
        assert_eq!(classify_event(&event.event_type), None);
        // 但仍能交付，且分类退化到 jvm-event 而不是丢弃
        assert_eq!(event.class_of(), EventClass::JvmEvent);
        let source = SourceReference::external(
            "src-1",
            JFR_PARSER_ID,
            JFR_PARSER_VERSION,
            "jfr print --json",
            Some("21.0.13.1".to_string()),
            None,
        );
        let record = event_record(&event, &source, "jfr-event-3", Some("2.1"));
        assert_eq!(record.record_type, record_type::EVENT);
        let ParsedPayload::JvmEvent(payload) = &record.payload else {
            panic!("未映射事件仍应以 JvmEvent 交付，不得丢弃");
        };
        assert_eq!(
            payload.event_name, "com.acme.CustomBusinessMetric",
            "§7.8 末句：原始 Event Type 必须保留"
        );
        assert_eq!(record.payload.field("orderId"), Some("A-7"));
        assert!(record
            .quality
            .issues
            .iter()
            .any(|issue| issue.code == jfr_issue::EVENT_TYPE_UNMAPPED));
        assert_eq!(
            record.quality.label(),
            "VERIFIED",
            "未映射是可标注的降级不是失败"
        );
        assert!(record.event_nanos().is_some(), "事件时间应换算出 epoch");
    }

    #[test]
    fn external_producer_is_marked_on_every_decoded_record() {
        let source = SourceReference::external(
            "recording.jfr",
            JFR_PARSER_ID,
            JFR_PARSER_VERSION,
            "jfr print --json / jfr summary / jfr metadata",
            Some("21.0.13.1".to_string()),
            None,
        );
        let event = ExternalEvent {
            event_type: "jdk.GarbageCollection".to_string(),
            start_time_raw: Some("2026-11-28T22:28:55.100000000+08:00".to_string()),
            duration_raw: Some("PT0.001182042S".to_string()),
            fields: vec![("gcId".to_string(), "1".to_string())],
            frames: Vec::new(),
            stack_truncated: false,
            thread_name: None,
            thread_id: None,
        };
        let record = event_record(&event, &source, "jfr-event-0", None);
        assert_eq!(record.source.producer.label(), "external-tool");
        assert!(record.source.producer.is_external());
        assert_eq!(record.source.record_index, Some(0));
        // 时长只取原始 duration，不由首尾时间推算
        let ParsedPayload::JvmEvent(payload) = &record.payload else {
            panic!("事件记录应是 JvmEvent 载荷");
        };
        assert_eq!(payload.duration.map(|d| d.as_nanos()), Some(1_182_042));
    }

    #[test]
    fn stack_record_flags_the_inline_frame_gap() {
        let event = ExternalEvent {
            event_type: "jdk.ExecutionSample".to_string(),
            start_time_raw: None,
            duration_raw: None,
            fields: Vec::new(),
            frames: vec![
                "java.lang.Thread.sleep Ljava/lang/Thread;.sleep J".to_string(),
                "com.acme.Worker.run".to_string(),
            ],
            stack_truncated: true,
            thread_name: Some("main".to_string()),
            thread_id: Some(1),
        };
        assert!(event.has_stack());
        let source = SourceReference::native("src-1", JFR_PARSER_ID, JFR_PARSER_VERSION);
        let record = stack_record(&event, &source, "jfr-stack-0");
        assert_eq!(record.record_type, record_type::STACK_TRACE);
        let ParsedPayload::ThreadSnapshot(snapshot) = &record.payload else {
            panic!("栈记录应是 ThreadSnapshot 载荷");
        };
        assert_eq!(snapshot.frames.len(), 2);
        assert!(snapshot.stack_truncated, "JFR 自报的截断标记要透传");
        assert!(record
            .quality
            .issues
            .iter()
            .any(|issue| issue.code == jfr_issue::INLINE_FRAME_ORIGIN_UNKNOWN));
        assert!(record.quality.partial, "§7.7 缺口必须体现为降级");
    }

    #[test]
    fn print_json_parser_handles_two_object_stream() {
        // 多 chunk 时 `jfr` 可能连印多个顶层对象，必须都能吃下
        let text = r#"{"recording":{"events":[{"type":"jdk.GarbageCollection","values":{"startTime":"2026-11-28T22:28:55.100+0800","duration":"PT0.002S","gcId":1,"name":"young","eventThread":{"javaName":"main","javaThreadId":1}}}]}}
{"recording":{"events":[{"type":"jdk.ExecutionSample","values":{"startTime":"2026-11-28T22:28:56.100+0800","sampledThread":{"javaName":"worker-1","javaThreadId":22},"stackTrace":{"truncated":false,"frames":[{"method":"com.acme.Worker.run"},{"method":"java.lang.Thread.sleep"}]}}}]}}"#;
        let events = parse_print_json(text).expect("两段 JSON 都应解出");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].event_type, "jdk.GarbageCollection");
        assert_eq!(events[0].duration_raw.as_deref(), Some("PT0.002S"));
        assert_eq!(events[0].thread_name.as_deref(), Some("main"));
        assert_eq!(events[0].thread_id, Some(1));
        assert_eq!(events[0].payload_field("gcId"), Some("1"));
        assert_eq!(events[1].frames.len(), 2);
        assert!(!events[1].stack_truncated);
        assert_eq!(events[1].frames[0], "com.acme.Worker.run");
        // 已单独处理的键不得重复出现在展平字段里
        assert!(events[1]
            .fields
            .iter()
            .all(|(key, _)| !key.starts_with("stackTrace") && key != "startTime"));
    }

    #[test]
    fn print_json_rejects_garbage_and_caps_arrays() {
        let bad = parse_print_json("{not json");
        assert!(bad.is_err(), "非法 JSON 必须报错而不是当成 0 条事件");
        // 超长值被截断（§17.3）
        let long = "x".repeat(5_000);
        let text = format!(
            "{{\"recording\":{{\"events\":[{{\"type\":\"jdk.X\",\"values\":{{\"msg\":\"{long}\"}}}}]}}}}"
        );
        let events = parse_print_json(&text).unwrap();
        let value = &events[0].fields[0].1;
        assert!(value.len() < long.len(), "字段值必须截断");
        assert!(value.ends_with("…[truncated]"));
    }

    #[test]
    fn metadata_text_is_parsed_into_type_definitions() {
        // 形状取自 Temurin 21 `jfr metadata` 实测输出
        let text = r#"@Name("jdk.ExecutionSample")
@Category({"Java Virtual Machine", "Profiling"})
@Label("Method Profiling Sample")
class ExecutionSample extends jdk.jfr.Event {
  @Label("Start Time")
  @Timestamp("TICKS")
  long startTime;

  @Label("Thread")
  Thread sampledThread;

  @Label("Stack Trace")
  StackTrace stackTrace;
}
"#;
        let definitions = parse_metadata(text);
        assert_eq!(definitions.len(), 1);
        let definition = &definitions[0];
        assert_eq!(definition.event_name(), Some("jdk.ExecutionSample"));
        assert_eq!(definition.class_name.as_deref(), Some("ExecutionSample"));
        assert_eq!(definition.super_class.as_deref(), Some("jdk.jfr.Event"));
        assert_eq!(definition.type_annotations.len(), 3);
        assert_eq!(definition.fields.len(), 3);
        assert_eq!(definition.fields[0].0, "startTime");
        assert_eq!(definition.fields[0].1, "long");
        assert!(definition.fields[0]
            .2
            .iter()
            .any(|a| a.contains("@Timestamp")));
        assert_eq!(
            definition.fields[1].1, "Thread",
            "§7.4 的 Thread 字段类型要保留"
        );
        assert_eq!(definition.fields[2].1, "StackTrace");
    }

    #[test]
    fn metadata_without_name_annotation_falls_back_to_class_name() {
        let definitions = parse_metadata("class Anonymous {\n  int value;\n}\n");
        assert_eq!(definitions.len(), 1);
        assert_eq!(definitions[0].name, None);
        assert_eq!(definitions[0].event_name(), Some("Anonymous"));
    }

    #[test]
    fn event_type_record_keeps_field_types_and_flags_missing_type_id() {
        let definition = EventTypeDefinition {
            name: Some("jdk.GarbageCollection".to_string()),
            class_name: Some("GarbageCollection".to_string()),
            super_class: Some("jdk.jfr.Event".to_string()),
            type_annotations: vec!["@Name(\"jdk.GarbageCollection\")".to_string()],
            fields: vec![
                (
                    "startTime".to_string(),
                    "long".to_string(),
                    vec!["@Timestamp(\"TICKS\")".to_string()],
                ),
                (
                    "gcId".to_string(),
                    "int".to_string(),
                    vec!["@Unsigned".to_string()],
                ),
            ],
        };
        let source = SourceReference::native("src-1", JFR_PARSER_ID, JFR_PARSER_VERSION);
        let record = event_type_record(&definition, &source, "jfr-event-type-0", Some(11))
            .expect("有名字即可产出");
        assert_eq!(record.record_type, record_type::EVENT_TYPE);
        assert_eq!(
            record
                .payload
                .field("field.gcid.type")
                .or(record.payload.field("field.gcId.type")),
            Some("int")
        );
        assert_eq!(record.payload.field("record_count_in_file"), Some("11"));
        assert_eq!(record.payload.field("field_count"), Some("2"));
        match &record.payload {
            ParsedPayload::JvmEvent(payload) => {
                assert!(
                    payload.type_id.is_none(),
                    "§7.4 的 Type ID 取不到时必须留空"
                );
                assert_eq!(payload.event_name, "jfr.EventType.jdk.GarbageCollection");
            }
            other => panic!("载荷类型不对: {other:?}"),
        }
        assert!(
            record
                .quality
                .uncertainty
                .iter()
                .any(|note| note.contains("Event Type ID")),
            "缺口要写成不确定性说明"
        );
    }

    #[test]
    fn summary_text_is_parsed_for_cross_check() {
        let text = "
 Version: 2.1
 Chunks: 1
 Start: 2026-11-28 14:28:54 (UTC)
 Duration: 30 s

 Event Type                              Count  Size (bytes)
=============================================================
 jdk.ThreadSleep                          4824         88739
 jdk.GarbageCollection                      11           220
 jdk.ExecutionSample                       284          2841
";
        let info = parse_summary(text);
        assert_eq!(info.version.as_deref(), Some("2.1"));
        assert_eq!(info.chunks, Some(1));
        assert_eq!(info.duration.as_deref(), Some("30 s"));
        assert_eq!(info.event_counts.len(), 3);
        assert_eq!(
            info.event_counts[1],
            ("jdk.GarbageCollection".to_string(), 11, 220)
        );
        // GD-001 的 INDEX 期望（gc_pause_count>=3、jdk_execution_sample_count>=20）
        let gc = info.event_counts[1].1;
        let samples = info.event_counts[2].1;
        assert!(gc >= 3 && samples >= 20);
    }

    #[test]
    fn period_and_timestamp_helpers_reject_unparseable_input() {
        assert_eq!(
            parse_period_duration("PT0.001S").map(|d| d.as_micros()),
            Some(1000)
        );
        assert!(parse_period_duration("1ms").is_none());
        assert!(parse_period_duration("PT").is_none());
        assert!(parse_event_timestamp("not-a-time").is_none());
        // 无时区且无法确定偏移的串不得造数
        assert!(parse_event_timestamp("2026-11-28 22:28:55").is_none());
        let parsed = parse_event_timestamp("2026-11-28T22:28:55.123456789+08:00")
            .expect("带显式时区应可换算");
        assert!(parsed.normalized.is_some());
        assert_eq!(parsed.raw_unit, RawUnit::Nanosecond);
        assert!(parsed.conversion_note.unwrap().contains("jfr print --json"));
    }

    /// §10 的降级要求：工具缺失**且**自研路径也没解出事件时，逐类显式 Unsupported。
    ///
    /// WP-P3-003 后触发条件变了：自研解码已能从 GD-001 解出 18,530 条事件，
    /// 因此「工具缺失」不再等于「十类全不支持」——若仍然那样报，就是假降级。
    /// 本用例把主版本改成不认识的 99，让解码入口（带版本门禁）拒解，
    /// 才能验到真正的全量降级路径。
    #[test]
    fn missing_tool_degrades_explicitly_and_never_silently() {
        let mut bytes = GD001.to_vec();
        bytes[4..6].copy_from_slice(&99u16.to_be_bytes());
        let (report, sink) = parse_bytes(&bytes, JfrParser::native_only());
        let unsupported = sink.records_of_type(record_type::UNSUPPORTED_EVENT_TYPE);
        assert_eq!(
            unsupported.len(),
            EventClass::ALL.len(),
            "§7.8 十类要逐类留下不支持证据"
        );
        assert!(report
            .issues
            .iter()
            .any(|issue| issue.code == jfr_issue::NATIVE_DECODE_FAILED));
        assert!(report.is_partial(), "降级必须体现在报告上");
        let partial = report.to_partial_result();
        assert_ne!(
            partial.completeness,
            jpa_kernel::ResultCompliance::Complete,
            "PartialResult 不得被判为完整: {partial:?}"
        );
        assert!(
            !partial.reasons.is_empty(),
            "降级原因要能上传到调用链: {partial:?}"
        );
        assert!(report
            .issues
            .iter()
            .any(|issue| issue.code == jfr_issue::EXTERNAL_TOOL_MISSING));
        let limit = report.confidence_limit.as_deref().unwrap_or_default();
        assert!(limit.contains("jfr"), "{limit}");
        assert!(
            limit.contains("十类 record 全部标记"),
            "全量降级必须说清影响范围: {limit}"
        );
        assert_eq!(
            report.counts.unknown,
            unsupported.len() as u64,
            "不支持记录逐类计入 unknown"
        );
        assert_eq!(
            report.counts.success, 2,
            "完整 chunk 下的 recording/chunk 仍算成功"
        );
        for record in unsupported {
            let ParsedPayload::Unknown(reference) = &record.payload else {
                panic!("不支持记录必须保留原始类型引用");
            };
            assert!(reference.type_tag.is_some(), "要能说清是哪一类没解出来");
        }
    }

    /// 降级不得误报：自研已解出事件时，工具缺失只影响交叉校验。
    #[test]
    fn native_output_prevents_false_full_degradation() {
        let (report, sink) = parse_bytes(GD001, JfrParser::native_only());
        assert!(
            sink.records_of_type(record_type::UNSUPPORTED_EVENT_TYPE)
                .is_empty(),
            "自研解出事件时不得再声称十类全不支持"
        );
        assert!(
            !sink.records_of_type(record_type::EVENT).is_empty(),
            "GD-001 必须能靠自研路径解出事件"
        );
        assert!(report
            .confidence_limit
            .as_deref()
            .unwrap_or_default()
            .contains("交叉校验"));
        assert_eq!(
            report.metadata.producer_label.as_deref(),
            Some("native-record-decode (external jfr unavailable)"),
            "主路径换成自研后，producer 标签不能再写 native-chunk-scan"
        );
    }

    #[test]
    fn native_chunk_records_stay_provenance_native() {
        let (_report, sink) = parse_bytes(GD001, JfrParser::native_only());
        for record in sink
            .records()
            .into_iter()
            .filter(|record| record.record_type != record_type::UNSUPPORTED_EVENT_TYPE)
        {
            assert_eq!(
                record.source.producer.label(),
                "native-parser",
                "原生记录不得冒充外部工具产出: {}",
                record.record_id
            );
        }
    }

    #[test]
    fn real_gd001_parse_produces_chunk_and_recording_records() {
        let (report, sink) = parse_bytes(GD001, JfrParser::native_only());
        assert_eq!(report.metadata.parser_id, JFR_PARSER_ID);
        assert_eq!(report.metadata.format_version.as_deref(), Some("2.1"));
        assert_eq!(report.metadata.records_total, report.counts.total());
        assert!(report.metadata.consumed_everything(), "整份输入都要走完");
        assert_eq!(sink.records_of_type(record_type::CHUNK).len(), 1);
        let recording = &sink.records_of_type(record_type::RECORDING)[0];
        assert_eq!(field(recording, "chunk_count"), Some("1"));
        assert_eq!(field(recording, "magic_occurrences"), Some("31"));
        assert_eq!(field(recording, "input_bytes"), Some("651633"));
    }

    #[test]
    fn detect_accepts_flr_magic_and_rejects_foreign_input() {
        let parser = JfrParser::native_only();
        let mut cursor = std::io::Cursor::new(GD001[..256].to_vec());
        let detection = parser.detect(&mut cursor).expect("GD-001 头部应被判定");
        assert_eq!(detection.format, DataFormat::Jfr);
        assert!(detection.evidence.is_decisive());
        assert_eq!(detection.support, VersionSupport::Full);
        assert_eq!(
            detection.version.map(|value| value.raw),
            Some("2.1".to_string())
        );
        let mut foreign = std::io::Cursor::new(b"heap dump text".to_vec());
        assert!(parser.detect(&mut foreign).is_err());
    }

    #[test]
    fn unknown_chunk_version_is_experimental_not_supported() {
        let bytes = {
            let mut value = synthetic(&[(4096, 1_800_000_000_000_000_000, 1_000_000)]);
            value[4..6].copy_from_slice(&9u16.to_be_bytes());
            value
        };
        let mut cursor = std::io::Cursor::new(bytes[..CHUNK_HEADER_BYTES].to_vec());
        let detection = JfrParser::native_only()
            .detect(&mut cursor)
            .expect("结构命中即可判定");
        assert_eq!(
            detection.support,
            VersionSupport::Experimental,
            "未登记的次/主版本要按实验性并标注风险"
        );
        assert!(detection
            .issues
            .iter()
            .any(|issue| issue.code == jfr_issue::CHUNK_HEADER_INVALID
                || issue.severity == crate::error::IssueSeverity::Warning));
    }

    #[test]
    fn validate_reports_resource_limit_and_truncation() {
        let parser = JfrParser::native_only();
        let dir = std::env::temp_dir().join(format!("jpa-jfr-{}", jpa_kernel::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rec.jfr");
        std::fs::write(&path, GD001).unwrap();
        let tight = ParseOptions {
            // 单记录上限必须 ≤ 内存上限（`ParseOptions::validate` 的自洽约束），
            // 所以两个值一起调小，而不是只调 memory_limit_bytes。
            memory_limit_bytes: 600_000,
            max_record_size: 512_000,
            ..ParseOptions::default()
        };
        let mut file = std::fs::File::open(&path).unwrap();
        let outcome = parser
            .validate(&mut file, &tight)
            .expect("校验本身不应失败");
        assert!(!outcome.ok, "超限输入必须校验不通过");
        assert_eq!(outcome.input_size, Some(GD001.len() as u64));
        assert!(outcome
            .issues
            .iter()
            .any(|issue| issue.code == issue_codes::RESOURCE_LIMIT_EXCEEDED));
        let roomy = ParseOptions::default();
        let ok = parser.validate(&mut file, &roomy).unwrap();
        assert!(ok.ok);
        assert!(
            ok.estimated_records.unwrap_or(0) >= 2,
            "至少 recording + chunk"
        );
        // 截断样本
        let cut = dir.join("cut.jfr");
        std::fs::write(&cut, &GD001[..2000]).unwrap();
        let mut cut_file = std::fs::File::open(&cut).unwrap();
        let outcome = parser.validate(&mut cut_file, &roomy).unwrap();
        assert!(outcome
            .issues
            .iter()
            .any(|issue| issue.code == jfr_issue::CHUNK_TRUNCATED));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn parsing_rejects_non_jfr_input() {
        let mut sink = MemorySink::new();
        let error = JfrParser::native_only()
            .parse(
                ParserInput::memory(b"PGZ hprof garbage".to_vec()),
                ParseOptions::default(),
                &mut sink,
            )
            .expect_err("结构不兼容必须拒绝（§6.2）");
        assert!(matches!(error, ParserError::InvalidFormat(_)), "{error}");
    }

    #[test]
    fn jfr_issue_codes_are_unique_and_all_documented() {
        let mut seen: Vec<&str> = jfr_issue::ALL.to_vec();
        let original = seen.len();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), original, "错误码不得重复");
        for code in jfr_issue::ALL {
            assert!(
                code.chars().all(|ch| ch.is_ascii_uppercase() || ch == '_'),
                "错误码统一大写: {code}"
            );
        }
        assert_eq!(record_type::ALL.len(), 8);
        for kind in record_type::ALL {
            assert!(kind.starts_with("JFR_"), "记录类型统一前缀: {kind}");
        }
    }

    #[test]
    fn default_events_cover_every_output_class_source() {
        // DEFAULT_EVENTS 是 `jfr print --events` 的参数；缺类就等于该类永远解不出
        let mut covered: Vec<EventClass> = Vec::new();
        for name in DEFAULT_EVENTS {
            match classify_event(name) {
                Some(class) => covered.push(class),
                None => panic!("{name} 不在映射表内，请求它没有意义"),
            }
        }
        for class in EventClass::ALL {
            if matches!(class, EventClass::JvmEvent | EventClass::MetadataEntity) {
                // 兜底类与 metadata 走 `jfr metadata` 而非 `print --events`
                continue;
            }
            assert!(
                covered.contains(&class),
                "{class:?} 没有任何默认请求事件覆盖"
            );
        }
    }

    /// 写一个假 `jfr` 脚本（不依赖本机 JDK，门禁可离线跑），返回可执行文件路径。
    ///
    /// summary 里的 `jdk.GarbageCollection 11` / `jdk.ExecutionSample 284` 不是随手填的，
    /// 而是 GD-001 的实测值（见 `poc/poc-03-jfr/golden/gd-001.expected.yaml`）——
    /// 这样交叉校验的「一致」分支才真的被走到。
    #[cfg(unix)]
    fn fake_jfr_script(dir: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join("jfr");
        std::fs::write(
            &script,
            r#"#!/bin/sh
case "$1" in
  --version) echo "21.0.13.1" ;;
  summary)
    printf ' Version: 2.1\n Chunks: 1\n Start: 2026-11-28 14:28:54 (UTC)\n Duration: 30 s\n'
    printf ' jdk.GarbageCollection                      11           220\n'
    printf ' jdk.ExecutionSample                       284          2841\n'
    ;;
  metadata)
    printf '@Name("jdk.GarbageCollection")\nclass GarbageCollection extends jdk.jfr.Event {\n  @Label("GC Identifier")\n  int gcId;\n}\n'
    ;;
  print)
    printf '{"recording":{"events":[{"type":"jdk.GarbageCollection","values":{"startTime":"2026-11-28T22:28:55.100+0800","duration":"PT0.002S","gcId":1}},{"type":"jdk.ExecutionSample","values":{"startTime":"2026-11-28T22:28:56.100+0800","stackTrace":{"truncated":true,"frames":[{"method":"com.acme.Worker.run"}]}}}]}}'
    ;;
esac
exit 0
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    /// WP-P3-003 后的外部通道职责：只做交叉校验，不重复产出交付数据。
    ///
    /// 断言的是「外部工具在场时自研仍是唯一数据来源」——旧口径（外部 print 产 2 条事件）
    /// 会把同一条数据以两种 provenance 灌两遍，破坏下游去重与溯源。
    #[cfg(unix)]
    #[test]
    fn fake_tool_path_emits_external_records_and_cross_checks_chunks() {
        let dir = std::env::temp_dir().join(format!("jpa-jfr-fake-{}", jpa_kernel::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = fake_jfr_script(&dir);
        let recording = dir.join("recording.jfr");
        std::fs::write(&recording, GD001).unwrap();

        let mut sink = MemorySink::new();
        let parser = JfrParser {
            tool_override: Some(script.clone()),
            events: vec![
                "jdk.GarbageCollection".to_string(),
                "jdk.ExecutionSample".to_string(),
            ],
            ..JfrParser::default()
        };
        let report = parser
            .parse(
                ParserInput::file(&recording),
                ParseOptions::default(),
                &mut sink,
            )
            .expect("带假工具应可解析");

        // ① 事件全部来自自研解码，外部 print 不得重复产出
        let events = sink.records_of_type(record_type::EVENT);
        assert!(
            events.len() > 1_000,
            "GD-001 自研解码应产出上万条事件，实得 {}",
            events.len()
        );
        assert!(
            events
                .iter()
                .all(|r| r.source.producer.label() == "native-parser"),
            "主路径产出必须全部标 native-parser"
        );
        assert!(
            !events.iter().any(|r| r.source.producer.is_external()),
            "自研已交付事件时不得再有 external-tool 来源的事件"
        );
        assert!(report
            .issues
            .iter()
            .any(|issue| issue.code == jfr_issue::EXTERNAL_FALLBACK_SKIPPED));

        // ② 交叉校验记录：producer 必须是第三种 `cross-check`，与上面两者互不冒充
        let crosses = sink.records_of_type(record_type::CROSS_CHECK);
        assert_eq!(crosses.len(), 1, "一次解析产出一条计数对照记录");
        assert_eq!(crosses[0].source.producer.label(), "cross-check");
        let Producer::CrossCheck { program, version } = &crosses[0].source.producer else {
            panic!("交叉校验必须是 Producer::CrossCheck");
        };
        assert!(program.contains("jfr"), "{program}");
        assert_eq!(version.as_deref(), Some("21.0.13.1"), "对照基准版本要进溯源");
        assert_eq!(crosses[0].payload.field("native_chunks"), Some("1"));
        assert_eq!(
            crosses[0]
                .payload
                .field("native_events")
                .and_then(|v| v.parse::<u64>().ok()),
            Some(18_530),
            "自研总事件数要与 POC-03 golden 一致"
        );
        assert_eq!(crosses[0].payload.field("types_matched"), Some("2"));
        assert_eq!(crosses[0].payload.field("types_mismatched"), Some("0"));
        assert_eq!(crosses[0].payload.field("types_summary_only"), Some("0"));
        assert!(
            crosses[0]
                .payload
                .field("types_native_only")
                .and_then(|v| v.parse::<u64>().ok())
                .is_some_and(|v| v > 0),
            "仅自研解出的类型要计出来，不能当没发生"
        );
        assert_eq!(
            crosses[0].payload.field("reference_program"),
            Some("jfr"),
            "对照基准要写明是哪个程序"
        );

        // ③ 类型表走原生，不再调 metadata（原生已有类型记录）
        let types = sink.records_of_type(record_type::EVENT_TYPE);
        assert!(types.len() > 100, "原生类型表应远多于假工具的 1 条");
        assert!(
            types
                .iter()
                .all(|r| r.source.producer.label() == "native-parser")
        );
        assert!(
            sink.records_of_type(record_type::UNSUPPORTED_EVENT_TYPE)
                .is_empty(),
            "GD-001 解码无缺口时不得产出 Unsupported 记录"
        );
        // chunk 数交叉校验通过（假工具报 1 个 chunk，原生扫描也是 1）
        assert!(report
            .issues
            .iter()
            .any(|issue| issue.message.contains("一致")));
        assert!(
            report.confidence_limit.as_deref().unwrap_or_default().contains("内联"),
            "§7.7 缺口不因交叉校验可用而关闭"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 反向用例：自研解不出来时，外部 print/metadata 仍必须作为兜底产出数据，
    /// 且带着 `external-tool` provenance 与工具版本（§10 降级通道不能因为换主路径而断）。
    #[cfg(unix)]
    #[test]
    fn external_tool_still_fills_the_gap_when_native_decodes_nothing() {
        let dir =
            std::env::temp_dir().join(format!("jpa-jfr-fallback-{}", jpa_kernel::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = fake_jfr_script(&dir);
        let recording = dir.join("recording.jfr");
        // 主版本改成 99：chunk 头仍可探测（§6.2 可解析但标风险），但解码入口有版本门禁，
        // 自研路径因此一条事件都拿不到 → 必须回落到外部工具。
        let mut bytes = GD001.to_vec();
        bytes[4..6].copy_from_slice(&99u16.to_be_bytes());
        std::fs::write(&recording, &bytes).unwrap();

        let mut sink = MemorySink::new();
        let report = JfrParser::with_tool_path(&script)
            .parse(
                ParserInput::file(&recording),
                ParseOptions::default(),
                &mut sink,
            )
            .expect("兜底通道应可交付");

        let events = sink.records_of_type(record_type::EVENT);
        assert_eq!(events.len(), 2, "兜底时事件来自假工具");
        for record in events.clone() {
            assert_eq!(record.source.producer.label(), "external-tool");
            let Producer::ExternalTool { program, version } = &record.source.producer else {
                panic!("必须是外部工具产出");
            };
            assert!(program.contains("jfr print --json"), "{program}");
            assert_eq!(version.as_deref(), Some("21.0.13.1"), "工具版本要进溯源");
        }
        assert_eq!(events[0].payload.field("gcId"), Some("1"));
        assert_eq!(
            events[0].payload.field("event_class"),
            Some("gc-event"),
            "§7.8 分类要落在字段上"
        );
        assert_eq!(sink.records_of_type(record_type::STACK_TRACE).len(), 1);
        assert_eq!(sink.records_of_type(record_type::EVENT_TYPE).len(), 1);
        assert_eq!(
            sink.records_of_type(record_type::EVENT_TYPE)[0]
                .source
                .producer
                .label(),
            "external-tool",
            "兜底产出的类型表同样是外部来源，不能标成原生"
        );
        assert_eq!(
            sink.records_of_type(record_type::EVENT_TYPE)[0]
                .payload
                .field("record_count_in_file"),
            Some("11"),
            "summary 的逐类型计数要挂到事件类型定义上"
        );
        assert!(sink.records_of_type(record_type::CROSS_CHECK).is_empty(),
            "自研无解码结果时不得伪造计数对照");
        assert!(report
            .issues
            .iter()
            .any(|issue| issue.code == jfr_issue::NATIVE_DECODE_FAILED));
        assert!(report.is_partial());
        let limit = report.confidence_limit.as_deref().unwrap_or_default();
        assert!(
            limit.contains("外部工具兜底"),
            "兜底路径要说清事件来源换了: {limit}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 假工具报的 chunk 数与原生扫描不一致 → 必须报错而不是各说各话。
    #[cfg(unix)]
    #[test]
    fn chunk_count_conflict_between_native_and_tool_is_reported() {
        use std::os::unix::fs::PermissionsExt;

        let dir =
            std::env::temp_dir().join(format!("jpa-jfr-conflict-{}", jpa_kernel::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("jfr");
        std::fs::write(
            &script,
            "#!/bin/sh\ncase \"$1\" in\n  --version) echo 21.0.13.1 ;;\n  summary) printf ' Chunks: 7\\n' ;;\n  metadata) ;;\n  print) ;;\nesac\nexit 0\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let recording = dir.join("recording.jfr");
        std::fs::write(&recording, GD001).unwrap();
        let mut sink = MemorySink::new();
        let report = JfrParser::with_tool_path(&script)
            .parse(
                ParserInput::file(&recording),
                ParseOptions::default(),
                &mut sink,
            )
            .unwrap();
        assert!(report
            .issues
            .iter()
            .any(|issue| issue.code == jfr_issue::CHUNK_SIZE_OUT_OF_RANGE
                && issue.message.contains('7')));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn tool_discovery_prefers_environment_override() {
        // 四级顺序是可断言的：JPA_JFR_BIN 必须排在 PATH 查找之前
        std::env::set_var("JPA_JFR_BIN", "/tmp/definitely-not-a-jfr-binary");
        std::env::set_var("JAVA_HOME", "/tmp/definitely-not-a-jdk");
        let candidates = JfrTool::candidate_paths();
        assert_eq!(
            candidates.first(),
            Some(&PathBuf::from("/tmp/definitely-not-a-jfr-binary"))
        );
        assert!(candidates.contains(&PathBuf::from("jfr")));
        assert!(candidates.contains(&PathBuf::from("/tmp/definitely-not-a-jdk/bin/jfr")));
        assert!(JfrTool::probe(Path::new("/tmp/definitely-not-a-jfr-binary")).is_none());
        std::env::remove_var("JPA_JFR_BIN");
        std::env::remove_var("JAVA_HOME");
    }

    #[test]
    fn descriptor_declares_honest_capabilities_and_versions() {
        let descriptor = JfrParser::new().descriptor();
        assert_eq!(descriptor.id, JFR_PARSER_ID);
        assert_eq!(descriptor.format, DataFormat::Jfr);
        // 能力必须属实：record 解码靠子进程，不能虚报 streaming/parallel
        let caps = descriptor.capabilities;
        assert!(!caps.streaming && !caps.parallel && !caps.incremental);
        assert!(caps.random_access && caps.resumable && caps.partial_result);
        assert_eq!(
            caps.declared(),
            vec!["RANDOM_ACCESS", "RESUMABLE", "PARTIAL_RESULT"]
        );
        assert_eq!(
            descriptor.support_of(&FormatVersion::numeric(2, 1)),
            VersionSupport::Full
        );
        assert_eq!(
            descriptor.support_of(&FormatVersion::numeric(2, 0)),
            VersionSupport::Compatible
        );
        for entry in &descriptor.supported_versions {
            assert!(!entry.basis.is_empty(), "每条版本声明都要写依据（§6.2）");
        }
    }

    #[test]
    fn registry_can_dispatch_jfr_by_magic_and_carries_producer_label() {
        use jpa_parser_core::registry::ParserRegistry;
        use std::sync::Arc;
        let mut registry = ParserRegistry::new();
        registry
            .register(Arc::new(JfrParser::native_only()))
            .expect("注册应成功");
        let dir =
            std::env::temp_dir().join(format!("jpa-jfr-registry-{}", jpa_kernel::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rec.jfr");
        std::fs::write(&path, &GD001[..8192]).unwrap();
        let mut sink = MemorySink::new();
        let report = registry
            .parse(ParserInput::file(&path), ParseOptions::default(), &mut sink)
            .expect("按 magic 应能自动分派");
        assert_eq!(report.metadata.parser_id, JFR_PARSER_ID);
        assert_eq!(sink.records_of_type(record_type::CHUNK).len(), 1);
        assert_eq!(
            report.metadata.producer_label.as_deref(),
            Some("native-chunk-scan (external jfr unavailable)")
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    fn field<'a>(record: &'a ParsedRecord, key: &str) -> Option<&'a str> {
        record.payload.field(key)
    }

    trait PayloadProbe {
        fn payload_field(&self, key: &str) -> Option<&str>;
    }

    impl PayloadProbe for ExternalEvent {
        fn payload_field(&self, key: &str) -> Option<&str> {
            self.fields
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.as_str())
        }
    }

    #[test]
    fn confidence_limit_accumulates_every_applicable_gap() {
        // 真实 GD-001：既有 30 处 flush 头快照，又存在 §7.7 的栈缺口。
        // 早退式写法只会报第一个，下游就看到「降级了但不知道影响哪类结论」。
        let scan = scan_chunks(GD001);
        let summary = RecordingSummary::aggregate(&scan);
        let tool = Some(JfrTool {
            program: PathBuf::from("/fake/jfr"),
            version: None,
        });
        // 自研路径已交付事件的情形（WP-P3-003 后的主路径）
        let native = NativeOutcome {
            event_records: 4_000,
            event_names: vec![("jdk.ExecutionSample".to_string(), 12)],
            ..Default::default()
        };
        let limit = build_confidence_limit(&scan, &summary, &tool, &native)
            .expect("有降级就必须有置信度说明");
        assert!(limit.contains("快照"), "POC-03 已推翻「伪 magic」口径: {limit}");
        assert!(
            limit.contains("内联"),
            "§7.7 缺口不得被头快照说明挤掉: {limit}"
        );
        assert!(
            !limit.contains("全部标记为 JFR_UNSUPPORTED"),
            "自研已解出事件时不能再声称十类全不支持: {limit}"
        );
        // 工具不在场 + 自研也没解出事件：才是 §10 的全量降级
        let without = build_confidence_limit(&scan, &summary, &None, &NativeOutcome::default())
            .expect("工具缺失同样要写置信度上限");
        assert!(without.contains("jfr") && without.contains("UNSUPPORTED"));
        // 缺口与通道无关：原生路径同样带不出 inline 标志
        assert!(without.contains("内联"), "{without}");
        // 工具不在场但自研有产出：缺的是交叉校验，不是事件
        let cross_missing = build_confidence_limit(&scan, &summary, &None, &native)
            .expect("只有交叉校验缺失也要写上限");
        assert!(cross_missing.contains("交叉校验"), "{cross_missing}");
        assert!(
            !cross_missing.contains("十类 record 全部标记"),
            "不能把交叉校验缺失写成事件全量降级: {cross_missing}"
        );
    }

    /// GD-001 的 golden `topTypes`（与 `poc/poc-03-jfr/golden/gd-001.expected.yaml` 同源）。
    ///
    /// 写在这里而不是只写在用例里：两份真相靠
    /// [`gd001_golden_and_test_constants_do_not_drift`] 强制相等（D-34 的缓解手段）。
    const GD001_GOLDEN_TOP_TYPES: [(u64, u64); 10] = [
        (1598, 4824),
        (73, 3729),
        (93, 3512),
        (10, 1628),
        (121, 1046),
        (123, 505),
        (133, 489),
        (1585, 359),
        (60, 342),
        (118, 284),
    ];

    /// 计划 §8 用例：自研解码的逐类计数必须与**独立手算 golden** 对上。
    ///
    /// 数字来自 `poc/poc-03-jfr/golden/gd-001.expected.yaml`——POC-03 报告 §4 四层交叉
    /// 验证里的第 (4) 层，由一份只实现「size varint 平铺 + typeId varint 分类」两条规则的
    /// 独立脚本手算，与 `jfr summary`（第 (2) 层，与参考实现同源）无关。因此本用例不是
    /// 「拿解码器核对解码器」：varint / 字段宽度 / checkpoint 链任何一处改错都会红。
    #[test]
    fn jfr_record_decoding_matches_summary_counts() {
        let (report, sink) = parse_bytes(GD001, JfrParser::native_only());
        let decoded = crate::native::decode::decode_file(GD001, &Default::default())
            .expect("GD-001 必须能自研解码");

        // golden.walk：18 666 条记录 = 1 metadata + 135 checkpoint + 18 530 事件
        assert_eq!(decoded.chunk_count(), 1, "golden chunks=1");
        assert_eq!(decoded.ok_chunks(), 1);
        assert_eq!(
            decoded.event_names.values().sum::<u64>(),
            18_530,
            "golden events=18530"
        );
        assert_eq!(decoded.event_names.len(), 81, "golden distinctEventTypes=81");
        assert_eq!(decoded.stats.skipped_metadata, 1, "golden metadata=1");
        assert_eq!(decoded.stats.skipped_checkpoint, 135, "golden checkpoints=135");
        assert_eq!(
            decoded.stats.skipped_metadata
                + decoded.stats.skipped_checkpoint
                + decoded.event_names.values().sum::<u64>(),
            18_666,
            "golden records=18666（平铺恰好在 chunk_size 处收尾）"
        );
        assert!(
            decoded.walk_completed(),
            "golden endsExactlyAtFileSize=true"
        );
        assert_eq!(
            (decoded.size_self_consistency() * 1_000.0).round() as i64,
            1_000,
            "golden sizeSelfConsistency=1000‰：每条记录消费 == 声明 size"
        );
        assert_eq!(decoded.stats.failed, 0);
        assert_eq!(decoded.stats.zero_size_events, 0);
        assert_eq!(decoded.stats.overrun, 0);
        assert!(
            decoded.stats.unknown_type_ids.is_empty(),
            "GD-001 的每条 record 都要能在类型表里查到"
        );

        // golden.topTypes：十个 (type id, 条数) 逐项对，最大的 4824 排在首位
        let top: Vec<(u64, u64)> = decoded
            .top_types(10)
            .into_iter()
            .map(|(id, _name, count, _bytes)| (id, count))
            .collect();
        assert_eq!(
            top,
            GD001_GOLDEN_TOP_TYPES.to_vec(),
            "逐类计数必须与 golden 一致，不是总数目对得上就算过"
        );
        // POC-03 层 (2) 的旁证（`jfr summary` 实测值）也写进来：两侧不一致就是漂移
        assert_eq!(decoded.event_names.get("jdk.GarbageCollection").copied(), Some(11));
        assert_eq!(decoded.event_names.get("jdk.ExecutionSample").copied(), Some(284));
        assert_eq!(decoded.event_names.get("jdk.ThreadSleep").copied(), Some(4824));

        // 记录层必须与解码层同数（适配层不得丢记录）
        assert_eq!(sink.records_of_type(record_type::EVENT).len(), 18_530);
        assert_eq!(sink.records_of_type(record_type::STACK_TRACE).len(), 10_345);
        assert_eq!(sink.records_of_type(record_type::EVENT_TYPE).len(), 183);
        assert_eq!(sink.records_of_type(record_type::CHUNK).len(), 1);
        assert_eq!(sink.records_of_type(record_type::RECORDING).len(), 1);
        assert!(sink
            .records_of_type(record_type::UNSUPPORTED_EVENT_TYPE)
            .is_empty());
        assert_eq!(sink.record_count(), 18_530 + 10_345 + 183 + 1 + 1);
        assert_eq!(report.counts.total(), sink.record_count() as u64);

        // POC-03 A4 的事实：栈帧全解、无未解析、无截断
        assert_eq!(decoded.stats.frames_total, 72_810, "POC-03 §A4 栈帧总数");
        assert_eq!(decoded.stats.frames_unresolved, 0);
        assert_eq!(decoded.stats.stack_traces_truncated, 0);
        assert_eq!(decoded.stats.with_stack_trace, 10_345);
    }

    /// golden 漂移探测：用例里写死的数字必须与 POC-03 的 golden 文件逐项相等。
    ///
    /// 为何要这条：产品侧测试与 PoC golden 各存一份期望值就是两份真相，golden 改了
    /// 测试不会红，于是「四层交叉验证」退化成自说自话。本用例把两边绑死（D-34）。
    #[test]
    fn gd001_golden_and_test_constants_do_not_drift() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../poc/poc-03-jfr/golden/gd-001.expected.yaml"
        );
        let text = std::fs::read_to_string(path)
            .unwrap_or_else(|e| panic!("golden 文件必须随仓库提供（{path}）: {e}"));
        let num = |key: &str| -> u64 {
            text.lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(k, _)| k.trim() == key)
                .and_then(|(_, v)| v.trim().parse::<u64>().ok())
                .unwrap_or_else(|| panic!("golden 里缺数值字段 {key}"))
        };
        assert_eq!(num("chunks"), 1);
        assert_eq!(num("records"), 18_666);
        assert_eq!(num("metadata"), 1);
        assert_eq!(num("checkpoints"), 135);
        assert_eq!(num("events"), 18_530);
        assert_eq!(num("distinctEventTypes"), 81);
        assert_eq!(num("sizeSelfConsistency"), 1_000);
        let pairs: Vec<(u64, u64)> = text
            .lines()
            .filter_map(|line| line.trim().strip_prefix("- ["))
            .filter_map(|rest| rest.trim_end_matches(']').split_once(','))
            .map(|(a, b)| {
                (
                    a.trim().parse().expect("topTypes id"),
                    b.trim().parse().expect("topTypes count"),
                )
            })
            .collect();
        assert_eq!(
            pairs,
            GD001_GOLDEN_TOP_TYPES.to_vec(),
            "golden 的 topTypes 与用例常量已经漂移"
        );
        // 夹具字节本身也要可定位：golden 里写的 file 路径就是 include_bytes! 的那一份
        let fixture = text
            .lines()
            .filter_map(|line| line.split_once(":"))
            .find(|(k, _)| k.trim() == "file")
            .map(|(_, v)| v.trim().to_string())
            .expect("golden 必须写明它对应哪个样本");
        assert_eq!(
            fixture,
            "tests/fixtures/jfr/GD-001-jdk21-darwin-arm64-baseline/raw/recording.jfr",
            "golden 声称的样本与编译期内联的夹具不是同一份"
        );
    }

    /// §7.4：类型表里查不到的 record 必须逐条留下证据，且不能连累后续平铺。
    #[test]
    fn unsupported_event_schema_is_recorded_not_dropped() {
        let file = crate::native::synth::file_of(&[
            crate::native::synth::event_with_type(77, 1_000, 10, 5),
            crate::native::synth::event_100(2_000, 20, 5),
            crate::native::synth::event_with_type(77, 3_000, 30, 5),
        ]);
        let (report, sink) = parse_bytes(&file, JfrParser::native_only());

        let uns = sink.records_of_type(record_type::UNSUPPORTED_EVENT_TYPE);
        assert_eq!(uns.len(), 1, "同一个未知 type id 聚合为一条证据");
        assert_eq!(
            uns[0].payload.field("unsupported_kind"),
            Some("unknown-type-id"),
            "要写清是哪一类缺口"
        );
        assert_eq!(uns[0].payload.field("type_id"), Some("77"));
        assert_eq!(uns[0].payload.field("count"), Some("2"), "两条都要计进去");
        assert!(
            uns[0]
                .payload
                .field("reason")
                .unwrap_or_default()
                .contains("metadata"),
            "必须说明为什么解不出来，否则与静默丢弃无法区分"
        );
        assert_eq!(
            uns[0].source.producer.label(),
            "native-parser",
            "降级证据也是自研产出，不得伪装成外部工具"
        );
        // 「不丢弃」的另一半：合法事件照常交付，时间转换照常做
        let events = sink.records_of_type(record_type::EVENT);
        assert_eq!(events.len(), 1, "未知类型不能带崩后续记录");
        let ParsedPayload::JvmEvent(payload) = &events[0].payload else {
            panic!("事件记录必须带 JvmEvent 载荷");
        };
        assert_eq!(payload.event_name, "jdk.TestEvent");
        assert_eq!(payload.type_id, Some(100), "合法那条的类型 id 要留住");
        assert!(report.is_partial(), "存在不支持项时报告不得声称完整");
        assert!(
            report.counts.unknown >= 1,
            "不支持记录要计入 unknown: {:?}",
            report.counts
        );
    }

    /// 计划 §8 用例：三种 provenance 必须在数据上互不冒充。
    ///
    /// 这是关闭 R-23 的前提：下游要能仅凭记录字段区分
    /// 「自研解出来的」/「外部工具兜底交付的」/「只用来对照的」。
    #[cfg(unix)]
    #[test]
    fn provenance_distinguishes_native_from_cross_check() {
        use std::collections::BTreeSet;

        let dir = std::env::temp_dir().join(format!(
            "jpa-jfr-prov-{}",
            jpa_kernel::Uuid::now_v7()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let script = fake_jfr_script(&dir);

        // ① 主路径：native-parser 与 cross-check 共存，external-tool 必须不出现
        let clean = dir.join("clean.jfr");
        std::fs::write(&clean, GD001).unwrap();
        let mut sink = MemorySink::new();
        JfrParser::with_tool_path(&script)
            .parse(
                ParserInput::file(&clean),
                ParseOptions::default(),
                &mut sink,
            )
            .unwrap();
        let mut labels: BTreeSet<&str> = BTreeSet::new();
        for record in sink.records() {
            labels.insert(record.source.producer.label());
            // 反向约束：对照记录只能是对照 producer，交付记录不得标对照
            if record.record_type == record_type::CROSS_CHECK {
                assert!(
                    record.source.producer.is_cross_check(),
                    "JFR_CROSS_CHECK 必须是 cross-check: {:?}",
                    record.record_id
                );
            } else {
                assert!(
                    !record.source.producer.is_cross_check(),
                    "交付记录不得携带对照 producer: {}",
                    record.record_id
                );
            }
        }
        assert_eq!(
            labels,
            BTreeSet::from(["native-parser", "cross-check"]),
            "主路径只应出现这两种 provenance"
        );
        assert_eq!(
            sink.records_of_type(record_type::EVENT)
                .iter()
                .filter(|r| r.source.producer.label() != "native-parser")
                .count(),
            0,
            "事件不得被对照 producer 重复产出"
        );

        // ② 兜底路径：external-tool 出现，cross-check 反而必须消失
        //    （没有自研解码结果就没有可对照的东西，伪造对照是假证据）
        let mut bytes = GD001.to_vec();
        bytes[4..6].copy_from_slice(&99u16.to_be_bytes());
        let broken = dir.join("broken.jfr");
        std::fs::write(&broken, &bytes).unwrap();
        let mut fallback_sink = MemorySink::new();
        let fallback = JfrParser::with_tool_path(&script)
            .parse(
                ParserInput::file(&broken),
                ParseOptions::default(),
                &mut fallback_sink,
            )
            .unwrap();
        let fallback_labels: BTreeSet<&str> = fallback_sink
            .records()
            .iter()
            .map(|r| r.source.producer.label())
            .collect();
        assert!(
            fallback_labels.contains("external-tool"),
            "兜底时必须有 external-tool 痕迹: {fallback_labels:?}"
        );
        assert!(
            !fallback_labels.contains("cross-check"),
            "自研无结果时不得出现对照记录: {fallback_labels:?}"
        );

        // ③ 报告级的 producer_label 也要能区分两条主链路
        let mut native_sink = MemorySink::new();
        let native_only = JfrParser::native_only()
            .parse(
                ParserInput::memory(GD001.to_vec()),
                ParseOptions::default(),
                &mut native_sink,
            )
            .unwrap();
        assert_ne!(
            native_only.metadata.producer_label,
            fallback.metadata.producer_label,
            "工具在场/不在场、自研有/无产出四种组合必须可区分"
        );
        assert!(native_only
            .metadata
            .producer_label
            .as_deref()
            .unwrap_or_default()
            .contains("external jfr unavailable"));
        std::fs::remove_dir_all(&dir).ok();
    }
}
