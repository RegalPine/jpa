// CPU Profile 解析器单元用例（§8.5 六条通过条件的 crate 内版本）。
//
// 期望数字的唯一出处是 `tests/golden/profile/GD-P12.yaml` 与
// `tests/fixtures/profile/GD-P12-*/meta.yaml`（Stage 0.1 建立），本文件**不另写
// 一套期望值**——只在解析器内部锁住「结构事实」：行数、唯一栈数、权重合计、
// 记录类型顺序、降级可见性。跨层数字对账在
// `crates/analysis-cpu/tests/golden_aggregation.rs`。
// 本文件被 lib.rs 以 `include!` 拼到 crate 根，因此不得写 `//!` 内部文档。

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_parser_core::detector::detect_issue;
    use jpa_parser_core::MemorySink;

    /// 与 GD-P12 同形状的迷你 collapsed（四臂：单线程 / 多线程 / 深栈 / 递归）。
    const MINI: &str = "main;a;b;c 10\nmain;a;b;d 5\nmain;a;e 3\nmain 1\n";

    fn parse_text(text: &str, parser: ProfileParser) -> (ParseReport, MemorySink) {
        let mut sink = MemorySink::new();
        let report = parser
            .parse(
                ParserInput::memory(text.to_string()),
                ParseOptions::default(),
                &mut sink,
            )
            .expect("合法 collapsed 必须解析成功");
        (report, sink)
    }

    fn cpu_parser() -> ProfileParser {
        ProfileParser::new()
            .with_profile_type(DeclaredProfileType::Cpu)
            .with_weight_unit(DeclaredWeightUnit::Samples)
    }

    // ── §4.3 能力属实 ──────────────────────────────────────────────

    #[test]
    fn descriptor_declares_only_capabilities_the_implementation_has() {
        let descriptor = ProfileParser::new().descriptor();
        assert_eq!(descriptor.id, PROFILE_PARSER_ID);
        assert_eq!(descriptor.format, DataFormat::CpuProfile);
        assert_eq!(descriptor.version, PROFILE_PARSER_VERSION);
        let caps = descriptor.capabilities;
        assert!(caps.streaming && caps.incremental && caps.partial_result);
        // 无索引、无随机访问、不自称并行、不自称可续读：四项都必须为 false
        assert!(
            !caps.random_access && !caps.parallel && !caps.resumable && !caps.requires_index,
            "§4.3 能力不得虚报"
        );
        assert_eq!(
            caps.declared(),
            vec!["STREAMING", "INCREMENTAL", "PARTIAL_RESULT"]
        );
    }

    #[test]
    fn unsupported_variants_are_declared_in_the_version_matrix() {
        let descriptor = ProfileParser::new().descriptor();
        assert_eq!(descriptor.supported_versions.len(), 3, "collapsed + stack + html");
        let unsupported: Vec<&str> = descriptor
            .supported_versions
            .iter()
            .filter(|entry| entry.support == VersionSupport::Unsupported)
            .map(|entry| entry.version.raw.as_str())
            .collect();
        assert_eq!(
            unsupported,
            vec!["async-profiler/stack", "async-profiler/html"],
            "§8.3 登记的三个变体里，未实装的两个必须写成 Unsupported（能力属实）"
        );
        assert!(ProfileParser::support_for("collapsed").allows_parsing());
        assert!(!ProfileParser::support_for("html").allows_parsing());
        assert!(!ProfileParser::support_for("stack").allows_parsing());
    }

    // ── §8.5 第 1 条：结构识别 ─────────────────────────────────────

    #[test]
    fn detect_accepts_collapsed_and_rejects_foreign_text() {
        let parser = ProfileParser::new();
        let mut ok = std::io::Cursor::new(MINI.as_bytes().to_vec());
        let verdict = parser.detect(&mut ok).unwrap();
        assert_eq!(verdict.format, DataFormat::CpuProfile);
        assert_eq!(verdict.evidence, DetectEvidence::Structure);
        assert!(verdict.should_parse());
        assert!(probe(MINI, 256).is_decisive(), "detect 只看结构，文件名不参与");
        let mut csv = std::io::Cursor::new(b"a,b,c\n1,2,3\n4,5,6\n7,8,9\n".to_vec());
        assert!(matches!(
            parser.detect(&mut csv),
            Err(ParserError::InvalidFormat(_))
        ));
    }

    #[test]
    fn html_variant_is_refused_instead_of_being_misparsed_as_collapsed() {
        let parser = ProfileParser::new();
        let html = b"<!DOCTYPE html>\n<html><head><title>Flame Graph</title></head>\n";
        let mut cursor = std::io::Cursor::new(html.to_vec());
        let error = parser.detect(&mut cursor).unwrap_err();
        assert!(
            matches!(error, ParserError::UnsupportedVersion(_)),
            "html 必须走「已知但未支持」而不是「不认识」：{error:?}"
        );
        assert!(error.to_string().contains("html"));
    }

    #[test]
    fn non_utf8_head_is_refused_without_lossy_claim() {
        let parser = ProfileParser::new();
        let mut cursor = std::io::Cursor::new(vec![0xff, 0xfe, b';', b'x', b' ', b'1']);
        assert!(matches!(
            parser.detect(&mut cursor),
            Err(ParserError::InvalidFormat(_))
        ));
    }

    // ── §8.5 第 2 条：样本与权重入账 ───────────────────────────────

    #[test]
    fn parse_records_every_structural_fact_of_the_mini_profile() {
        let (report, sink) = parse_text(MINI, cpu_parser());
        let samples = sink.records_of_type(record_type::PROFILE_SAMPLE);
        assert_eq!(samples.len(), 4);
        let stacks = sink.records_of_type(record_type::PROFILE_STACK_TRACE);
        // 四条链互不相同 → 四个栈记录
        assert_eq!(stacks.len(), 4);
        assert_eq!(report.counts.failed, 0);
        assert_eq!(report.counts.unknown, 0, "干净输入不该有降级记录");
        assert_eq!(report.counts.success, 4 + 4 + 2, "样本 + 栈 + 会话 + Recording");
        assert_eq!(report.counts.total(), sink.record_count() as u64);
        assert_eq!(report.metadata.records_total, report.counts.total());
        // Recording 记录里的三个事实必须与 golden 口径一致
        let recording = &sink.records_of_type(record_type::PROFILE_RECORDING)[0];
        let fields = event_fields(recording);
        assert_eq!(field(&fields, "sample_count"), "4");
        assert_eq!(field(&fields, "unique_stack_count"), "4");
        assert_eq!(field(&fields, "weight_total"), "19");
        assert_eq!(field(&fields, "depth_max"), "4");
    }

    #[test]
    fn repeated_chain_reuses_one_stack_record() {
        // 同一链出现两次（不同权重）：栈必须只登记一次，样本各记一条
        let text = "main;a;b 10\nmain;a;b 7\nmain;a;c 1\n";
        let (_, sink) = parse_text(text, cpu_parser());
        assert_eq!(sink.records_of_type(record_type::PROFILE_SAMPLE).len(), 3);
        let stacks = sink.records_of_type(record_type::PROFILE_STACK_TRACE);
        assert_eq!(stacks.len(), 2, "重复链不得重复建树（§13.3 Stack Aggregation）");
        let ids: Vec<String> = stacks
            .iter()
            .map(|record| {
                let fields = event_fields(record);
                field(&fields, "stack_id")
            })
            .collect();
        assert_eq!(ids, vec!["stk-1", "stk-2"]);
    }

    #[test]
    fn zero_and_illegal_weights_are_visible_not_silently_repaired() {
        let text = "main;a 0\nmain;b -3\nmain;c 4\nmain;d 1.5\nmain;e 2\n";
        let (report, sink) = parse_text(text, cpu_parser());
        let samples = sink.records_of_type(record_type::PROFILE_SAMPLE);
        assert_eq!(samples.len(), 5, "非法权重仍是一条样本，只是不入合计");
        assert!(report.counts.failed >= 2, "负数/小数权重必须计 failed: {:?}", report.counts);
        assert_eq!(
            report.counts.failed, 2,
            "-3 与 1.5 各计一次；权重 0 是合法值只报 info，不得挤进 failed"
        );
        let recording = &sink.records_of_type(record_type::PROFILE_RECORDING)[0];
        let fields = event_fields(recording);
        assert_eq!(
            field(&fields, "weight_total"),
            "6",
            "只有 0 + 4 + 2 可入账"
        );
        let codes: Vec<&str> = report.issues.iter().map(|issue| issue.code.as_str()).collect();
        assert!(codes.contains(&pp_issue::WEIGHT_NOT_SUMMABLE), "{codes:?}");
        assert!(codes.contains(&pp_issue::ZERO_WEIGHT_SAMPLE), "{codes:?}");
    }

    // ── §8.4：采样语义不得按字段名判定 ─────────────────────────────

    #[test]
    fn undeclared_profile_type_degrades_the_report_and_never_becomes_cpu() {
        // 文件名和帧名里都有 cpu，但调用方没声明——解析器不得据此填 CPU
        let text = "cpu.main;a 1\ncpu.main;b 2\ncpu.main;c 3\n";
        let mut sink = MemorySink::new();
        let report = ProfileParser::new()
            .parse(
            ParserInput::memory(text.to_string()),
                ParseOptions::default(),
                &mut sink,
            )
            .unwrap();
        let samples = sink.records_of_type(record_type::PROFILE_SAMPLE);
        for sample in &samples {
            if let ParsedPayload::ProfileSample(payload) = &sample.payload {
                assert_eq!(payload.sample_type, "UNDECLARED", "§8.4 不得猜语义");
                assert_eq!(payload.weight_unit.as_deref(), Some("UNKNOWN"));
            } else {
                panic!("样本必须走 ProfileSample 载荷");
            }
        }
        // 降级经 `confidence_limit` + 专用问题码上传（§4.1 末句）：本例每条记录
        // 都解析成功，counts 是干净的，`is_partial()` 只覆盖「记录级」失败，
        // 不能拿它当「语义级降级」的判据——那正是 confidence_limit 的职责。
        assert!(report
            .issues
            .iter()
            .any(|issue| issue.code == pp_issue::PROFILE_TYPE_UNDECLARED));
        assert_eq!(
            report.confidence_limit.as_deref(),
            Some("采样事件类型未声明，跨来源聚合不可相加")
        );
    }

    #[test]
    fn declared_thread_prefix_moves_the_head_out_of_the_stack() {
        let text = "worker-1;task;compute 20\nworker-2;task;compute 20\n";
        let parser = cpu_parser().with_thread_prefix(true);
        let (_, sink) = parse_text(text, parser);
        let stacks = sink.records_of_type(record_type::PROFILE_STACK_TRACE);
        assert_eq!(stacks.len(), 1, "两个线程的同一调用链必须收敛成一条栈");
        let frames = event_fields(stacks[0]);
        assert_eq!(field(&frames, "depth"), "2");
        assert_eq!(field(&frames, "frame[0]"), "task");
        let samples = sink.records_of_type(record_type::PROFILE_SAMPLE);
        for sample in &samples {
            let fields = event_fields(sample);
            assert_eq!(field(&fields, "thread_attribution"), "DECLARED_PREFIX");
        }
    }

    #[test]
    fn without_a_declaration_the_head_stays_a_frame_and_attribution_is_undecided() {
        let text = "worker-1;task;compute 20\nworker-2;task;compute 20\n";
        let (_, sink) = parse_text(text, cpu_parser());
        let stacks = sink.records_of_type(record_type::PROFILE_STACK_TRACE);
        assert_eq!(stacks.len(), 2, "未声明时首段是帧，两条链自然不同");
        assert_eq!(field(&event_fields(stacks[0]), "depth"), "3");
        let sample = &sink.records_of_type(record_type::PROFILE_SAMPLE)[0];
        assert_eq!(
            field(&event_fields(sample), "thread_attribution"),
            "UNDECIDED",
            "§18.4 第 6 条：推断不得伪装直接采集"
        );
    }

    // ── §8.3 第 9~12 项：帧形态证据 ────────────────────────────────

    #[test]
    fn frame_kind_counts_reach_the_stack_record() {
        let text = "main;jni;native.Java_java_lang_System_arraycopy 4\n\
                    main;a;inline.java.util.HashMap_get 6\n\
                    main;k;kernel.schedule 2\n";
        let (_, sink) = parse_text(text, cpu_parser());
        let stacks = sink.records_of_type(record_type::PROFILE_STACK_TRACE);
        assert_eq!(stacks.len(), 3);
        let native = event_fields(stacks[0]);
        assert_eq!(field(&native, "frame_native"), "1");
        assert_eq!(field(&native, "frame_java"), "0");
        assert_eq!(field(&native, "frame_direct"), "true");
        // `main` / `jni` / `a` 都是裸词：UNKNOWN，不得判 Java
        assert_eq!(field(&native, "frame_unknown"), "2");
        let inline = event_fields(stacks[1]);
        assert_eq!(field(&inline, "frame_inline"), "1");
        let kernel = event_fields(stacks[2]);
        assert_eq!(field(&kernel, "frame_kernel"), "1");
    }

    // ── §13.3：不静默丢弃 ─────────────────────────────────────────

    #[test]
    fn malformed_and_comment_lines_survive_as_raw_text() {
        let text = "# Event type: cpu\n\nmain;a 1\nthis is not a profile line\nmain;b 2\n";
        let (report, sink) = parse_text(text, cpu_parser());
        let raw = sink.records_of_type(record_type::LOG_LINE);
        assert_eq!(raw.len(), 2, "注释与坏行都要留原文");
        assert!(report
            .issues
            .iter()
            .any(|issue| issue.code == issue_codes::UNKNOWN_RECORD_TYPE));
        assert_eq!(sink.records_of_type(record_type::PROFILE_SAMPLE).len(), 2);
    }

    #[test]
    fn structurally_empty_stack_after_declared_prefix_is_kept_raw() {
        let text = "main 5\nother;a 2\nthird;b 3\n";
        let parser = cpu_parser().with_thread_prefix(true);
        let (_, sink) = parse_text(text, parser);
        assert_eq!(sink.records_of_type(record_type::LOG_LINE).len(), 1, "只剩线程名的行不成栈");
        assert_eq!(sink.records_of_type(record_type::PROFILE_SAMPLE).len(), 2);
    }

    // ── §4.1 末句：降级必须进报告 ─────────────────────────────────

    #[test]
    fn report_confidence_limit_follows_a_fixed_precedence() {
        // 同时存在「未声明类型」与「非法权重」时，先报类型（跨源可比性优先）
        let text = "main;a -1\nmain;b 2\nmain;c 3\n";
        let mut sink = MemorySink::new();
        let report = ProfileParser::new()
            .parse(ParserInput::memory(text.to_string()), ParseOptions::default(), &mut sink)
            .unwrap();
        assert!(report
            .confidence_limit
            .as_deref()
            .unwrap()
            .contains("事件类型未声明"));
        // 声明类型后，同一份输入的降级原因应换成权重
        let (second, _) = parse_text(text, cpu_parser());
        assert!(second
            .confidence_limit
            .as_deref()
            .unwrap()
            .contains("权重非法"));
    }

    #[test]
    fn validate_reports_not_ok_for_empty_and_unshaped_input() {
        let parser = cpu_parser();
        let mut empty = std::io::Cursor::new(Vec::new());
        let verdict = parser.validate(&mut empty, &ParseOptions::default()).unwrap();
        assert!(!verdict.ok);
        assert!(verdict
            .issues
            .iter()
            .any(|issue| issue.code == detect_issue::NO_PARSER));
        let mut good = std::io::Cursor::new(MINI.as_bytes().to_vec());
        let verdict = parser.validate(&mut good, &ParseOptions::default()).unwrap();
        assert!(verdict.ok);
        assert_eq!(verdict.estimated_records, None, "只读头部不得编造记录数估计");
    }

    #[test]
    fn garbage_input_is_refused_by_parse_not_returned_as_empty_success() {
        let mut sink = MemorySink::new();
        let error = cpu_parser()
            .parse(
                ParserInput::memory("hello world\nsecond line\n"),
                ParseOptions::default(),
                &mut sink,
            )
            .unwrap_err();
        assert!(matches!(error, ParserError::InvalidFormat(_)));
        assert!(!sink.finished(), "被拒的输入不该把 Sink 提交掉");
    }

    // ── 深栈 / 递归（§13.2 九类栈里的两类）─────────────────────────

    #[test]
    fn deep_and_recursive_chains_are_distinguished() {
        let deep = format!("{} 15", (0..50).map(|i| format!("deep.d{i}")).collect::<Vec<_>>().join(";"));
        let recursive = "rec;fib;fib;fib;fib;fib;fib;base 25\nrec;fib;fib;fib;base 8\n";
        let text = format!("{deep}\n{recursive}");
        let (_, sink) = parse_text(&text, cpu_parser());
        let stacks = sink.records_of_type(record_type::PROFILE_STACK_TRACE);
        assert_eq!(stacks.len(), 3, "深栈 1 条 + 递归 2 条不同深度");
        let depths: Vec<usize> = stacks
            .iter()
            .map(|record| field(&event_fields(record), "depth").parse().unwrap())
            .collect();
        assert_eq!(depths, vec![50, 8, 5]);
        let recording = event_fields(sink.records_of_type(record_type::PROFILE_RECORDING)[0]);
        assert_eq!(field(&recording, "depth_max"), "50");
    }

    #[test]
    fn recording_is_the_last_record_and_the_session_the_first() {
        let (_, sink) = parse_text(MINI, cpu_parser());
        let all = sink.records();
        assert_eq!(all.first().unwrap().record_type, record_type::PROFILE_SESSION);
        assert_eq!(
            all.last().unwrap().record_type,
            record_type::PROFILE_RECORDING,
            "Recording 汇总必须在流末尾，否则下游拿不到最终计数"
        );
    }

    #[test]
    fn every_sample_references_a_stack_that_was_emitted_before_it() {
        let text = "a;b;c 1\nx;y 2\na;b;c 3\np;q;r;s;t 4\n";
        let (_, sink) = parse_text(text, cpu_parser());
        let all = sink.records();
        let mut seen: std::collections::HashSet<String> = Default::default();
        for record in all.iter() {
            match record.record_type.as_str() {
                record_type::PROFILE_STACK_TRACE => {
                    let _ = seen.insert(field(&event_fields(record), "stack_id"));
                }
                record_type::PROFILE_SAMPLE => {
                    let id = field(&event_fields(record), "stack_id");
                    assert!(seen.contains(&id), "样本引用了尚未落流的栈 {id}");
                }
                _ => {}
            }
        }
    }

    #[test]
    fn payload_weights_are_carried_as_i64_and_absent_when_illegal() {
        let text = "main;a 9\nmain;b nope\nmain;c 4\nmain;d 5\n";
        let (_, sink) = parse_text(text, cpu_parser());
        let samples = sink.records_of_type(record_type::PROFILE_SAMPLE);
        let weights: Vec<Option<i64>> = samples
            .iter()
            .map(|record| match &record.payload {
                ParsedPayload::ProfileSample(payload) => payload.weight,
                other => panic!("unexpected payload {other:?}"),
            })
            .collect();
        assert_eq!(weights[0], Some(9));
        assert_eq!(weights[1], None, "解不出的权重必须是 None，不能是 0");
        assert_eq!(weights[2], Some(4));
    }

    // ── 码位与记录类型守护 ─────────────────────────────────────────

    #[test]
    fn pp_issue_never_collides_with_spec_codes() {
        for code in pp_issue::ALL {
            assert!(
                !issue_codes::ALL.contains(&code),
                "专用码 {code} 侵占了 §15.3 通用码位"
            );
        }
        assert_eq!(pp_issue::ALL.len(), 6);
        assert_eq!(record_type::ALL.len(), 5);
        assert_eq!(FrameKind::ALL.len(), 5);
        assert_eq!(DeclaredProfileType::ALL.len(), 5);
        assert_eq!(DeclaredWeightUnit::ALL.len(), 4);
    }

    #[test]
    fn parser_is_registry_shaped_and_send_sync() {
        fn assert_parser<P: Parser + Send + Sync + 'static>(_: &P) {}
        assert_parser(&ProfileParser::new());
        let mut registry = ParserRegistry::new();
        assert!(registry.register(std::sync::Arc::new(ProfileParser::new())).is_ok());
        assert_eq!(registry.for_format(DataFormat::CpuProfile).len(), 1);
        assert_eq!(registry.len(), 1);
        // 同一个解析器注册两次必须被拒（builtin.rs 的组合根依赖这一条）
        assert!(registry
            .register(std::sync::Arc::new(ProfileParser::new()))
            .is_err());
    }

    #[test]
    fn format_registration_matches_the_descriptor() {
        assert_eq!(ProfileParser::new().format(), DataFormat::CpuProfile);
        assert_eq!(ProfileParser::new().id(), PROFILE_PARSER_ID);
        assert!(DataFormat::CpuProfile.extensions().contains(&"collapsed"));
    }

    #[test]
    fn debug_counts_agrees_with_the_sink_bound_path() {
        let (samples, stacks, total) = debug_counts(MINI);
        assert_eq!((samples, stacks, total), (4, 4, 19));
        let (_, sink) = parse_text(MINI, cpu_parser());
        assert_eq!(samples as usize, sink.records_of_type(record_type::PROFILE_SAMPLE).len());
    }

    fn event_fields(record: &ParsedRecord) -> Vec<(String, String)> {
        match &record.payload {
            ParsedPayload::JvmEvent(event) => event.fields.clone(),
            ParsedPayload::ProfileSample(payload) => {
                // 样本走 ProfileSample 载荷，字段镜像在 fields 里没有，因此这里
                // 只把四个可判定项还原成键值对供断言使用
                vec![
                    ("stack_id".to_string(), payload.stack_id.clone().unwrap_or_default()),
                    (
                        "weight".to_string(),
                        payload
                            .weight
                            .map(|value| value.to_string())
                            .unwrap_or_default(),
                    ),
                    (
                        "weight_unit".to_string(),
                        payload.weight_unit.clone().unwrap_or_default(),
                    ),
                    ("sample_type".to_string(), payload.sample_type.clone()),
                    (
                        "thread_attribution".to_string(),
                        payload.thread_attribution.clone().unwrap_or_default(),
                    ),
                    (
                        "thread_hint".to_string(),
                        payload.thread_hint.clone().unwrap_or_default(),
                    ),
                ]
            }
            other => panic!("expected an event or profile-sample payload, got {other:?}"),
        }
    }

    fn field(fields: &[(String, String)], key: &str) -> String {
        fields
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
            .unwrap_or_default()
    }
}
