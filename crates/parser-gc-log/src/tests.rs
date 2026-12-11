// 搬迁自 P2 的同名单元用例模块（断言与夹具未改）。
// 本文件被 lib.rs 以 `include!` 拼到 crate 根，因此不得写 `//!` 内部文档。

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::IssueSeverity;
    use crate::sink::MemorySink;

    /// JDK 21 统一日志的最小样本（结构与 GD-002 一致：`gc,start` 开、`gc` 闭）。
    const UNIFIED: &str = "[2026-11-28T22:28:54.610+0800][0.003s][info ][gc,init] Version: 21.0.2+13 (release)\n\
[2026-11-28T22:28:54.610+0800][0.003s][info ][gc,init] CPUs: 8 total, 8 available\n\
[2026-11-28T22:28:54.610+0800][0.003s][info ][gc,init] Using G1\n\
[2026-11-28T22:28:55.100+0800][0.493s][info ][gc,start] GC(0) Pause Young (Normal) (G1 Evacuation Pause)\n\
[2026-11-28T22:28:55.101+0800][0.494s][info ][gc,task ] GC(0) Using 8 workers of 8 for evacuation\n\
[2026-11-28T22:28:55.102+0800][0.495s][info ][gc,heap ] GC(0) Eden regions: 10->0(10)\n\
[2026-11-28T22:28:55.103+0800][0.496s][info ][gc      ] GC(0) Pause Young (Normal) (G1 Evacuation Pause) 10M->2M(192M) 1.556ms\n\
[2026-11-28T22:28:56.100+0800][1.493s][info ][gc,start] GC(1) Pause Young (Concurrent Start) (G1 Humongous Allocation)\n\
[2026-11-28T22:28:56.110+0800][1.503s][info ][gc      ] GC(1) Pause Young (Concurrent Start) (G1 Humongous Allocation) 20M->5M(192M) 9.875ms\n\
[2026-11-28T22:28:56.200+0800][1.593s][info ][gc      ] GC(2) Concurrent Mark Cycle\n\
[2026-11-28T22:28:56.300+0800][1.693s][info ][gc      ] GC(2) Concurrent Mark From Roots 12.345ms\n\
[2026-11-28T22:28:56.400+0800][1.793s][info ][safepoint] Safepoint \"G1CollectForAllocation\", Time since last: 100000 ns, Reaching safepoint: 100 ns, At safepoint: 1556000 ns, Total: 37833 ns\n";

    /// JDK 8 传统格式最小样本。
    const LEGACY: &str = "2.236: [GC (Allocation Failure) [PSYoungGen: 65536K->6416K(76288K)] 65536K->6424K(251392K), 0.0026296 secs] [Times: user=0.01 sys=0.00, real=0.00 secs]\n\
[1.068s][info][gc,metaspace] GC(0) Metaspace: 2360K->2360K(1056768K)\n\
3.100: [Full GC (Ergonomics) [PSYoungGen: 6416K->0K(76288K)] [ParOldGen: 4096K->5120K(175104K)] 10512K->5120K(251392K), [Metaspace: 2360K->2360K(1056768K)], 0.0512000 secs] [Times: user=0.40 sys=0.00, real=0.05 secs]\n";

    fn parse_text(text: &str) -> (ParseReport, MemorySink) {
        let parser = GcLogParser::new();
        let mut sink = MemorySink::new();
        let report = parser
            .parse(
                ParserInput::memory(text.to_string()),
                ParseOptions::default(),
                &mut sink,
            )
            .expect("GC 日志必须可解析");
        (report, sink)
    }

    fn typed<'a>(sink: &'a MemorySink, kind: &str) -> Vec<&'a ParsedRecord> {
        sink.records()
            .into_iter()
            .filter(|record| record.record_type == kind)
            .collect()
    }

    #[test]
    fn classify_separates_unified_and_legacy_and_rejects_other_text() {
        assert_eq!(
            GcLogParser::classify(UNIFIED),
            Some(GcLogGeneration::Unified)
        );
        assert_eq!(GcLogParser::classify(LEGACY), Some(GcLogGeneration::Legacy));
        // 只出现「GC」字样的普通文本不得判为 GC 日志（§6.1 不得凭内容特征单判）
        assert_eq!(
            GcLogParser::classify("2026-11-28 app started, gc thread idle"),
            None
        );
    }

    #[test]
    fn version_matrix_follows_spec_declared_tiers() {
        // §6.3：GC Log 的版本识别重点是 JDK 版本 / Unified Logging / Legacy
        assert_eq!(GcLogParser::jdk_major(UNIFIED), Some(21));
        assert_eq!(GcLogParser::jdk_major(LEGACY), Some(8));
        assert_eq!(
            GcLogParser::version_support(Some(GcLogGeneration::Unified), Some(21)),
            VersionSupport::Full
        );
        // 未实测的新版本结构兼容，但不得声明为完全支持
        assert_eq!(
            GcLogParser::version_support(Some(GcLogGeneration::Unified), Some(27)),
            VersionSupport::Compatible
        );
        assert_eq!(
            GcLogParser::version_support(None, None),
            VersionSupport::Unsupported
        );
    }

    #[test]
    fn jdk8_g1_legacy_lines_still_read_as_legacy_jdk8() {
        // GD-V2（JDK 8 + G1）实采样本揭示的缺口：它的回收行写
        // `0.256: [GC pause (G1 Evacuation Pause) (young), 0.0054560 secs]`，
        // 既没有 `[GC (`（Parallel/CMS 字样）也没有 `PSYoungGen`。
        // 只按 Parallel 一族判版本会得到「格式是 LEGACY、主版未知」的自相矛盾。
        let text = "0.256: [GC pause (G1 Evacuation Pause) (young), 0.0054560 secs]\n\
             [Eden space: 4.0M->0.0M(8.0M), 0.0054217 secs]\n\
             [Other: 0.0000343 secs]\n   [User: 0.0001970 secs, System: 0.0000220 secs, Real: 0.0002740 secs]\n";
        assert_eq!(GcLogParser::classify(text), Some(GcLogGeneration::Legacy));
        assert_eq!(GcLogParser::jdk_major(text), Some(8));
    }

    #[test]
    fn collector_detection_uses_the_jvm_own_words() {
        // §9.4：判定依据只能是 JVM 自己写出的名字。GD-V4 实测：JDK 21 的非分代
        // ZGC 只写 `Using The Z Garbage Collector`，全文件没有 `ZGC` 这个缩写
        // ——只认缩写会把整整一个矩阵臂判成 UNKNOWN。
        assert_eq!(
            Collector::detect("[info][gc] Using The Z Garbage Collector"),
            Collector::Zgc
        );
        assert_eq!(
            Collector::detect("[info][gc] Using The Shenandoah GC"),
            Collector::Shenandoah
        );
        assert_eq!(
            Collector::detect("[info][gc] Using Serial GC"),
            Collector::Serial
        );
        assert_eq!(
            Collector::detect("[info][gc] Using G1"),
            Collector::G1
        );
        // 没有收集器字样就是 UNKNOWN，不得由停顿形状反推
        assert_eq!(
            Collector::detect("[info][gc] Pause Young 1.0ms"),
            Collector::Unknown
        );
    }

    #[test]
    fn usage_expressions_keep_units_and_labels() {
        // 三段式 + 单位 + 归属名，都不能靠猜
        let usages = collect_usages("Eden regions: 10->0(10)", SizeUnit::Regions);
        assert_eq!(usages.len(), 1);
        assert_eq!(usages[0].0, "eden_regions");
        assert_eq!(usages[0].1.before.unit, SizeUnit::Regions);
        assert_eq!(
            usages[0].1.after.as_bytes(),
            None,
            "区域计数不得当成字节换算"
        );

        let usages = collect_usages("Heap: 10M->2M(192M) 1.556ms", SizeUnit::Unknown);
        assert_eq!(usages[0].0, "heap");
        assert_eq!(usages[0].1.after.value, "2");
        assert_eq!(usages[0].1.capacity.as_ref().unwrap().value, "192");
        assert_eq!(
            usages[0].1.after.as_bytes(),
            Some(2 * 1024 * 1024),
            "2M 必须无损换算为 2 MiB 字节数"
        );

        // 多表达式一行的标签不得互相继承
        let usages = collect_usages(
            "Eden: 5.0M(5.0M)->0.0B(48.0M) Survivors: 0.0B->1024.0K(0.0B) Heap: 10M->2M(192M)",
            SizeUnit::Unknown,
        );
        let labels: Vec<&str> = usages.iter().map(|(label, _)| label.as_str()).collect();
        assert_eq!(labels, vec!["eden", "survivors", "heap"]);
        assert_eq!(usages[1].1.after.unit, SizeUnit::Kibibytes);
    }

    #[test]
    fn usage_scan_never_stops_inside_a_multibyte_char() {
        // P3 fuzz 在 parse_gc_log 上找到的第二个崩溃（首轮它被 timeconv 那个崩溃
        // 挡住没跑到）：箭头与数值之间夹非 ASCII 字节时，旧的消耗口径把 cursor
        // 少推了几个字节，正好落在一个三字字符内部，`&text[cursor..]` 直接
        // panic “start byte index 29 is not a char boundary”。
        let usages = collect_usages("Heap: 1M-> \u{4e2d}2M", SizeUnit::Unknown);
        assert_eq!(usages.len(), 1, "残缺字节之后的表达式仍须被认出");
        assert_eq!(usages[0].1.before.as_bytes(), Some(1024 * 1024));
        assert_eq!(usages[0].1.after.as_bytes(), Some(2 * 1024 * 1024));

        // 把崩溃输入的最短等价物按形态列进来：不同宽度/位置的非法字节都不得
        // 让扫描越界或重复计入同一个表达式。
        for junk in ["\u{4e2d}", "\u{4e2d}\u{6587}", "\u{1f600}", "a\u{4e2d}b", "\u{a0}"] {
            let line = format!("Heap: 1M-> {junk}2M");
            let usages = collect_usages(&line, SizeUnit::Unknown);
            assert_eq!(usages.len(), 1, "{junk:?} 形态下应只解出一个表达式");
            assert_eq!(
                usages[0].1.after.as_bytes(),
                Some(2 * 1024 * 1024),
                "{junk:?} 形态下右侧数值不得被截错"
            );
        }
    }

    #[test]
    fn a_full_line_with_junk_after_the_arrow_still_parses_end_to_end() {
        // 同一缺陷在公开入口上的形态：箭头后跟非 ASCII 杂项且数值就在行尾
        // （有容量括号时消耗量是从 `)` 量出的真偏移，碰不到这个坑），走
        // GcLogParser::parse 不得 panic——fuzz 现场走的就是这条路。
        let text = concat!(
            "[0.010s][info][gc] GC(0) Pause Young (Normal) (G1 Evacuation Pause) 1M-> \u{4e2d}2M\n",
            "[0.020s][info][gc] GC(1) Pause Full (Allocation Failure) 3M-> 1M(4M) 9.875ms\n",
        );
        let (_report, sink) = parse_text(text);
        let events = typed(&sink, record_type::GC_EVENT);
        assert_eq!(events.len(), 2, "两行都是完整 GC 轮，不得因为一行脏而多进一行");
    }

    #[test]
    fn unified_cycle_merges_start_and_close_by_gc_id() {
        // §9.4：一条 GC 跨 4 行日志，只能出 1 条 GC_EVENT
        let (report, sink) = parse_text(UNIFIED);
        let events = typed(&sink, record_type::GC_EVENT);
        assert_eq!(
            events.len(),
            2,
            "GC(0) 与 GC(1) 各一轮，GC(2) 只有并发行不得成轮"
        );
        for event in &events {
            let ParsedPayload::JvmEvent(payload) = &event.payload else {
                panic!("GC 事件必须是 JvmEvent 载荷");
            };
            assert!(
                payload.duration.is_some(),
                "收尾行给出了 1.556ms / 9.875ms，必须落到事件上"
            );
            assert!(
                payload.fields.iter().any(|(name, _)| name == "heap_after"),
                "堆使用量必须并入周期字段"
            );
        }
        assert_eq!(typed(&sink, record_type::GC_PAUSE).len(), 2);
        assert_eq!(typed(&sink, record_type::SAFEPOINT).len(), 1);
        assert_eq!(typed(&sink, record_type::GC_DIAGNOSTIC_METADATA).len(), 3);
        assert_eq!(
            report.metadata.format_version.as_deref(),
            Some("UNIFIED-jdk-21")
        );
        assert_eq!(report.support, VersionSupport::Full);
    }

    /// JDK 21 实测把收集器声明打在 `[gc]`（而不是 `[gc,init]`）：GD-S03/S04 的
    /// `Using G1` 行就是这种形态。它没有 GC ID、没有时长、没有使用量，也不是一
    /// 次回收动作——算成 `GC_PHASE` 会让启动横幅进停顿序列，而且收集器原文会失去
    /// 落库位置（WP-P3-007 的 Collector 归一化要能引用原文措辞）。
    #[test]
    fn bare_tag_declaration_line_is_metadata_not_phase() {
        let text = "[2026-12-01T10:41:05.778+0800][0.004s][info][gc     ] Using G1\n\
[2026-12-01T10:41:05.890+0800][0.116s][info][gc,start] GC(0) Pause Young (Normal) (G1 Evacuation Pause)\n\
[2026-12-01T10:41:05.892+0800][0.118s][info][gc      ] GC(0) Pause Young (Normal) (G1 Evacuation Pause) 10M->2M(192M) 1.933ms\n";
        let (_, sink) = parse_text(text);
        let meta = typed(&sink, record_type::GC_DIAGNOSTIC_METADATA);
        assert_eq!(meta.len(), 1, "`Using G1` 必须归诊断元数据而不是阶段");
        assert!(
            meta.iter().any(|record| {
                record
                    .payload
                    .fields()
                    .is_some_and(|fields| fields.iter().any(|(name, value)| {
                        name == "collector_raw" && value == "G1"
                    }))
            }),
            "收集器原文措辞必须留在记录里，不得只剩我们推算的枚举值"
        );
        let phases = typed(&sink, record_type::GC_PHASE);
        assert_eq!(
            phases.len(),
            1,
            "剩下的那一条阶段记录只能来自 `gc,start` 行，不能来自主横幅"
        );
        assert!(
            phases[0]
                .payload
                .field("action")
                .is_some_and(|action| action.starts_with("Pause")),
            "声明行被算成了阶段：{:?}",
            phases[0].payload.field("action")
        );
        assert_eq!(typed(&sink, record_type::GC_EVENT).len(), 1, "周期仍只算一次");
    }

    /// 反向护栏：真正的阶段行即使丢了 GC ID 也不得被当成声明行吞掉。
    #[test]
    fn phase_line_without_gc_id_is_not_retyped_as_declaration() {
        let text = "[2026-12-01T10:41:06.000+0800][0.200s][info][gc      ] Concurrent Mark Root Scanning completed\n";
        let (_, sink) = parse_text(text);
        assert_eq!(
            typed(&sink, record_type::GC_DIAGNOSTIC_METADATA).len(),
            0,
            "并发阶段行不是配置声明"
        );
        assert_eq!(
            typed(&sink, record_type::CONCURRENT_PHASE).len(),
            1,
            "`Concurrent …` 措辞必须继续走并发阶段分类"
        );
    }

    #[test]
    fn gc_init_lines_are_diagnostic_metadata_and_detect_collector() {
        let (_, sink) = parse_text(UNIFIED);
        let init = typed(&sink, record_type::GC_DIAGNOSTIC_METADATA);
        assert!(init.iter().any(|record| {
            record.payload.fields().is_some_and(|fields| {
                fields
                    .iter()
                    .any(|(name, value)| name == "jdk_version" && value == "21.0.2+13")
            })
        }));
    }

    #[test]
    fn concurrent_phase_is_not_counted_as_pause() {
        // §9.2 Concurrent Phase 必须独立成类，不能混进停顿序列
        let (_, sink) = parse_text(UNIFIED);
        let concurrent = typed(&sink, record_type::CONCURRENT_PHASE);
        assert!(
            concurrent
                .iter()
                .any(|record| record.record_type == record_type::CONCURRENT_PHASE),
            "GC(2) Concurrent Mark From Roots 12.345ms 应出并发阶段记录"
        );
        for record in concurrent {
            assert!(!record.is_partial(), "并发阶段有自报时长，不该被判残缺");
        }
    }

    #[test]
    fn truncated_log_marks_partial_and_never_fabricates_duration() {
        // §9.6 第一类 + 末句：只有开始行就截断 → PARTIAL，时长必须为 None
        let cut = UNIFIED.lines().take(6).collect::<Vec<_>>().join("\n"); // 停在 gc,heap 行，GC(0) 没有收尾
        let (report, sink) = parse_text(&format!("{cut}\n"));
        let events = typed(&sink, record_type::GC_EVENT);
        assert_eq!(events.len(), 1);
        let event = events[0];
        assert!(event.is_partial(), "未收尾周期必须标 PARTIAL");
        let ParsedPayload::JvmEvent(payload) = &event.payload else {
            panic!("GC 事件必须是 JvmEvent 载荷");
        };
        assert_eq!(
            payload.duration, None,
            "禁止由首尾时间补造暂停时长（§9.6 末句）"
        );
        assert!(event.quality.issues.iter().any(|issue| {
            issue.code == gc_issue::CYCLE_UNCLOSED || issue.code == gc_issue::LOG_ROTATION
        }));
        assert!(report.is_partial(), "存在未收尾周期时报告必须降级");
        assert!(report.affected_range.is_some(), "必须给出受影响字节范围");
    }

    #[test]
    fn rotation_starts_new_segment_and_does_not_merge_across_segments() {
        // §9.6 第二类：单调轴大幅回退 → 新段，第一段的未收尾周期就地关闭
        let rotated = "[2026-11-28T22:28:55.100+0800][0.493s][info][gc,start] GC(0) Pause Young (Normal) (G1 Evacuation Pause)\n\
[2026-11-28T22:28:56.100+0800][1.493s][info][gc,start] GC(0) Pause Young (Normal) (G1 Evacuation Pause)\n\
[2026-11-28T22:28:57.100+0800][0.100s][info][gc      ] GC(1) Pause Young (Normal) (G1 Evacuation Pause) 20M->5M(192M) 2.000ms\n";
        let (report, sink) = parse_text(rotated);
        assert!(report
            .issues
            .iter()
            .any(|issue| issue.code == gc_issue::LOG_ROTATION));
        assert_eq!(
            report.confidence_limit.as_deref(),
            Some("检测到 1 次日志轮转/拼接，跨段记录未合并")
        );
        // 第二段自己收尾的 GC(1) 必须正常闭合，不被轮转判定牵连
        let closed = typed(&sink, record_type::GC_PAUSE);
        assert_eq!(closed.len(), 1);
        assert!(!closed[0].is_partial());
    }

    #[test]
    fn missing_wall_clock_is_derived_from_anchor_with_uncertainty() {
        // §9.6 第三类：开始行缺时间戳 → 用双时间轴锚点换算，且必须带不确定度
        let text = "[2026-11-28T22:28:54.610+0800][0.003s][info][gc,init] Using G1\n\
[0.493s][info][gc,start] GC(0) Pause Young (Normal) (G1 Evacuation Pause)\n\
[2026-11-28T22:28:55.103+0800][0.496s][info][gc] GC(0) Pause Young (Normal) (G1 Evacuation Pause) 20M->5M(192M) 2.000ms\n";
        let (report, sink) = parse_text(text);
        let event = typed(&sink, record_type::GC_EVENT)
            .into_iter()
            .find(|record| record.source.record_index == Some(1))
            .expect("GC(0) 周期记录必须存在且锤定在开始行");
        let timestamp = event.timestamp.clone().expect("有锚点就必须有事件时间");
        assert!(
            timestamp.normalized.is_some(),
            "缺墙钟时仍应由锚点换算出绝对时间：{:?}",
            report
                .issues
                .iter()
                .map(|issue| &issue.code)
                .collect::<Vec<_>>()
        );
        assert!(timestamp
            .conversion_note
            .as_deref()
            .is_some_and(|note| note.contains(gc_issue::TIME_ANCHOR_DRIFT)));
        // 单调轴本身就是相对时间，不得丢掉
        assert_eq!(timestamp.monotonic_nanos, Some(493_000_000));
    }

    #[test]
    fn naive_wall_clock_without_assumption_yields_no_absolute_time() {
        // 无时区且不假定偏移：宁可只留相对时间，也不写死 +08:00
        let text = "[2026-11-28T22:28:55.100][0.493s][info][gc,start] GC(0) Pause Young (Normal) (G1 Evacuation Pause)\n\
[2026-11-28T22:28:56.100][1.493s][info][gc] GC(0) Pause Young (Normal) (G1 Evacuation Pause) 20M->5M(192M) 2.000ms\n";
        let (_, sink) = parse_text(text);
        let event = typed(&sink, record_type::GC_EVENT)[0];
        let timestamp = event.timestamp.clone().expect("时间结构仍在");
        assert!(
            timestamp.normalized.is_none(),
            "未假定偏移时不得凭空造出 epoch 时间"
        );
        assert_eq!(timestamp.monotonic_nanos, Some(493_000_000));
        // 显式假定后即可归一（调用方自行对时区负责）
        let parser = GcLogParser::new().with_naive_offset(8 * 3600);
        let mut sink = MemorySink::new();
        parser
            .parse(
                ParserInput::memory(text.to_string()),
                ParseOptions::default(),
                &mut sink,
            )
            .unwrap();
        let event = typed(&sink, record_type::GC_EVENT)
            .into_iter()
            .next()
            .unwrap();
        assert!(event
            .timestamp
            .as_ref()
            .is_some_and(|value| value.normalized.is_some()));
    }

    #[test]
    fn legacy_single_line_cycle_keeps_missing_gc_id_visible() {
        // §9.6 第四类：传统格式确实没有 GC ID，必须留痕而不是臆造归属
        let (report, sink) = parse_text(LEGACY);
        let events = typed(&sink, record_type::GC_EVENT);
        assert_eq!(events.len(), 2);
        for event in &events {
            assert!(event
                .quality
                .issues
                .iter()
                .any(|issue| { issue.code == issue_codes::MISSING_REQUIRED_FIELD }));
            assert!(event.payload.fields().is_some_and(|fields| fields
                .iter()
                .any(|(name, value)| name == "gc_id_source" && value == "LINE_POSITION")));
        }
        // `[PSYoungGen: …]` 与顶层 `Heap` 必须都落成 GENERATION_USAGE / HEAP 记录
        assert!(!typed(&sink, record_type::HEAP_USAGE_SNAPSHOT).is_empty());
        assert!(!typed(&sink, record_type::GENERATION_USAGE).is_empty());
        assert_eq!(
            report.metadata.format_version.as_deref(),
            Some("LEGACY-jdk-8")
        );
    }

    #[test]
    fn undecorated_lines_are_kept_not_dropped() {
        // §13.3：无法映射的行必须原文保留
        let text = format!("{UNIFIED}这是运维手工插入的一行注释\n");
        let (report, sink) = parse_text(&text);
        let lines = typed(&sink, record_type::UNPARSED_LINE);
        assert!(lines.iter().any(|record| matches!(
            &record.payload,
            ParsedPayload::Log(log) if log.message.contains("运维手工插入")
        )));
        assert!(report
            .issues
            .iter()
            .any(|issue| issue.code == gc_issue::UNPARSED_LINE));
        assert!(report.confidence_limit.is_some() || report.is_partial());
    }

    #[test]
    fn unparsed_line_records_carry_their_own_quality_issue() {
        // WP-P3-006：每一行未映射都要留下一条可查的质量记录，不能只有
        // 报告末尾那一句汇总——否则 `data_quality` 里只能看到总数，回溯不到是哪一行。
        // 两类未映射行（带装饰器但与 GC 无关 / 无装饰器也不合传统语法）共用
        // `UNPARSED_LINE` 码，差异写在各行的 reason 里。
        let text = format!(
            "{UNIFIED}[2026-11-28T22:28:55.100+0800][0.494s][info][os,thread] Thread started\n\
             这是一行不带装饰器的备注\n"
        );
        let (report, sink) = parse_text(&text);
        let lines = typed(&sink, record_type::UNPARSED_LINE);
        assert_eq!(lines.len(), 2, "两行都不得被丢弃");
        for record in &lines {
            assert_eq!(
                record
                    .quality
                    .issues
                    .iter()
                    .filter(|issue| issue.code == gc_issue::UNPARSED_LINE)
                    .count(),
                1,
                "每条 UNPARSED_LINE 必须自带一条同码问题"
            );
            assert_eq!(
                record.quality.state,
                jpa_kernel::QualityState::Observed,
                "未映射的行不算「解析成功」"
            );
        }
        let summary = report
            .issues
            .iter()
            .find(|issue| {
                issue.code == gc_issue::UNPARSED_LINE && issue.message.contains("行未映射为")
            })
            .expect("收尾应有一条按行数汇总的说明");
        assert!(
            summary.message.contains("1 行带完整装饰器") && summary.message.contains("1 行无装饰器"),
            "汇总应区分两类未映射行，实际: {}",
            summary.message
        );
    }

    #[test]
    fn detect_uses_header_evidence_and_rejects_foreign_input() {
        let parser = GcLogParser::new();
        let mut unified = std::io::Cursor::new(UNIFIED.as_bytes());
        let detection = parser.detect(&mut unified).unwrap();
        assert_eq!(detection.format, DataFormat::GcLog);
        assert_eq!(detection.evidence, DetectEvidence::Header);
        assert!(detection.should_parse());
        let mut foreign = std::io::Cursor::new(b"hello world".to_vec());
        assert!(matches!(
            parser.detect(&mut foreign),
            Err(ParserError::InvalidFormat(_))
        ));
        // 只有内容特征时不得给出决定性证据
        let mut content = std::io::Cursor::new(b"Pause Young (Normal) took a while".to_vec());
        let detection = parser.detect(&mut content).unwrap();
        assert_eq!(detection.evidence, DetectEvidence::Content);
        assert!(!detection.evidence.is_decisive());
    }

    #[test]
    fn validate_flags_suspected_multi_line_or_truncated_input() {
        let parser = GcLogParser::new();
        let mut ok = std::io::Cursor::new(UNIFIED.as_bytes().to_vec());
        assert!(
            parser
                .validate(&mut ok, &ParseOptions::default())
                .unwrap()
                .ok
        );
        let noisy = format!(
            "{}\n",
            (0..20)
                .map(|_| "普通的业务日志行，没有装饰器")
                .collect::<Vec<_>>()
                .join("\n")
                + "\n[2026-11-28T22:28:55.100+0800][0.493s][info][gc] GC(0) Pause Young (Normal) (G1 Evacuation Pause) 10M->2M(192M) 1.000ms"
        );
        let mut cursor = std::io::Cursor::new(noisy.into_bytes());
        let result = parser
            .validate(&mut cursor, &ParseOptions::default())
            .unwrap();
        assert!(result.ok, "确有 GC 语法就允许解析");
        assert!(result
            .issues
            .iter()
            .any(|issue| issue.code == gc_issue::UNDECORATED_LINE));
    }

    #[test]
    fn gc_issue_never_collides_with_spec_codes() {
        // §15.3 是「常见问题」不是封闭集，但补充码不得侵占规范枚举
        for code in gc_issue::ALL {
            assert!(
                !issue_codes::ALL.contains(&code),
                "{code} 不得与 §15.3 的规范码重名"
            );
            assert_eq!(code, code.to_ascii_uppercase());
        }
    }

    #[test]
    fn unknown_paren_positions_are_reported_not_silently_mapped() {
        // §6.2 第三条：未知字段必须记录，不得静默丢弃
        let text = "[2026-11-28T22:28:55.100+0800][0.493s][info][gc,start] GC(0) Pause Young (Normal) (G1 Evacuation Pause) (BrandNewQualifier)\n\
[2026-11-28T22:28:56.100+0800][1.493s][info][gc] GC(0) Pause Young (Normal) (G1 Evacuation Pause) 20M->5M(192M) 2.000ms\n";
        let (_, sink) = parse_text(text);
        let phase = typed(&sink, record_type::GC_PHASE);
        assert_eq!(phase.len(), 1, "开始行出阶段记录，收尾行不再重复出阶段");
        let record = phase[0];
        assert!(record.quality.issues.iter().any(|issue| {
            issue.code == issue_codes::UNKNOWN_SEMANTIC_FIELD
                && issue.message.contains("BrandNewQualifier")
        }));
        assert!(record.payload.fields().is_some_and(|fields| fields
            .iter()
            .any(|(name, value)| name == "extra_qualifiers" && value == "BrandNewQualifier")));
    }

    #[test]
    fn unitless_duration_is_flagged_and_never_guessed() {
        // §14.3 + §15.4：原文给了数字但没给单位时，既要「明确标记不确定」也不能猜一个单位。
        let text = "[2026-11-28T22:28:55.100+0800][0.493s][info][gc,phases] GC(0)   Evacuate Collection Set: 2.5\n";
        let (_, sink) = parse_text(text);
        let phase = typed(&sink, record_type::GC_PHASE);
        assert_eq!(phase.len(), 1);
        let record = phase[0];
        assert!(
            record.quality.issues.iter().any(|issue| {
                issue.code == gc_issue::UNIT_UNKNOWN && issue.severity == IssueSeverity::Warning
            }),
            "无单位耗时必须报 UNIT_UNKNOWN，而不是当作「没给耗时」静默处理"
        );
        assert_eq!(
            UnifiedLine::parse("GC(0)   Evacuate Collection Set: 2.5").duration_ns,
            None,
            "不得把 2.5 猜成 ms/ns/s 中的任何一个"
        );
        assert!(UnifiedLine::parse("GC(0)   Evacuate Collection Set: 2.5").duration_unit_missing);
    }

    #[test]
    fn every_record_carries_position_and_parser_identity() {
        // §13.2 溯源：任一记录都要能回溯到文件 + 字节区间 + 解析器
        let (_, sink) = parse_text(UNIFIED);
        assert!(!sink.records().is_empty());
        for record in sink.records() {
            assert_eq!(record.source.parser_id, GC_LOG_PARSER_ID);
            assert_eq!(record.source.parser_version, GC_LOG_PARSER_VERSION);
            assert!(record.source.is_positioned());
            assert!(record.source.byte_range().is_some());
            assert!(record.source.format_version.as_deref() == Some("UNIFIED-jdk-21"));
        }
        let mut ids: Vec<&str> = sink
            .records()
            .iter()
            .map(|r| r.record_id.as_str())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), sink.records().len(), "record_id 必须批内唯一");
    }

    #[test]
    fn cancel_stops_early_and_reports_cancellation() {
        let parser = GcLogParser::new();
        let options = ParseOptions::default();
        options
            .cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let mut sink = MemorySink::new();
        let error = parser
            .parse(ParserInput::memory(UNIFIED.to_string()), options, &mut sink)
            .expect_err("取消必须报错而不是伪装成功");
        assert!(matches!(error, ParserError::Cancelled));
    }

    #[test]
    fn batch_size_controls_flush_count() {
        let parser = GcLogParser::new();
        let options = ParseOptions {
            batch_size: 4,
            ..Default::default()
        };
        let mut sink = MemorySink::new();
        let report = parser
            .parse(ParserInput::memory(UNIFIED.to_string()), options, &mut sink)
            .unwrap();
        assert!(report.batches_written >= sink.records().len() as u64 / 4);
        assert_eq!(report.metadata.records_total, report.counts.total());
    }

    #[test]
    fn non_utf8_bytes_keep_offsets_and_do_not_abort() {
        let mut raw = b"[2026-11-28T22:28:55.100+0800][0.493s][info][gc,start] GC(0) Pause Young (Normal) (G1 Evacuation Pause)\n".to_vec();
        raw.extend_from_slice(&[b'[', 0xff, 0xfe, b']', b'\n']);
        let parser = GcLogParser::new();
        let mut sink = MemorySink::new();
        let report = parser
            .parse(ParserInput::memory(raw), options_default(), &mut sink)
            .unwrap();
        // 坏字节只影响那一行，且必须留下可定位的原文记录
        assert!(sink
            .records()
            .iter()
            .any(|record| record.record_type == record_type::UNPARSED_LINE));
        assert!(report.counts.total() > 0);
    }

    fn options_default() -> ParseOptions {
        ParseOptions::default()
    }
}
