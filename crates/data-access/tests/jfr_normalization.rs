//! WP-P3-004 八类事件规范化的验收（计划 §8「004：八类事件规范化」）。
//!
//! 本文件只回答三个问题，缺一个都算没做完：
//!
//! 1. **八类是否都有领域落位**——GC / CPU 采样 / 线程 / 锁 / 类加载 / 分配 /
//!    Safepoint / JIT 逐条覆盖，且不允许多类挤进同一个 `EventCategory`
//!    （挤进去就等于分类没做）。
//! 2. **不支持是否显式表态**——未映射类型、结构性 record、载荷形态不符、采样
//!    缺时间四类都必须产出 [`UnsupportedJfr`] 并带上可追的原因，不得静默丢。
//! 3. **口径只有一份**——分类由解析器与 `entity_store` 各算一遍时必须互检；
//!    ID 由内容派生，重导入不漂移。
//!
//! GD-001 的真实录制用来证明「不是只测了手搓夹具」：全量事件的分类 + 未命中
//! 记账必须闭合（每一条记录都能说出它去了哪个桶）。

use std::path::{Path, PathBuf};

use jpa_data_access::entity_store::jfr::{
    category_of, normalize, planned_categories, stored_event, JfrContext, MAPPING_VERSION,
    NORMALIZED_KEY, STRUCTURAL_EVENTS,
};
use jpa_data_format::{
    classify_event, jfr_record_type, parse_iso8601, to_parsed_timestamp, EventClass, JfrParser,
    JvmEventPayload, MemorySink, ParseOptions, ParsedPayload, ParsedRecord, Parser, RecordQuality,
    SourceReference,
};
use jpa_domain::event::{EventCategory, UnifiedEvent};
use jpa_domain::profile::{Sample, SampleType, ThreadAttribution, WeightSemantics, WeightUnit};
use jpa_kernel::{ClockDomainId, Duration, TimeScale, WorkspaceId};
use jpa_storage::EntityRow;

/// INDEX.csv 全文内嵌：路径以清单为准，抄进代码就会与清单漂移。
const INDEX_CSV: &str = include_str!("../../../tests/fixtures/INDEX.csv");

/// 仓库根目录（`CARGO_MANIFEST_DIR` 是 `crates/data-access`）。
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/data-access 的上两级必须是仓库根")
        .to_path_buf()
}

/// 引号感知的 CSV 拆分（`expected_summary` 列含逗号，按 `,` 直拆会错位）。
fn fields(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for ch in line.chars() {
        match ch {
            '"' => quoted = !quoted,
            ',' if !quoted => {
                out.push(std::mem::take(&mut current));
            }
            other => current.push(other),
        }
    }
    out.push(current);
    out
}

/// 取某条 fixture 的相对路径（清单第 4 列 `file`，相对 `tests/fixtures`）。
fn fixture_file(id: &str) -> PathBuf {
    let header = INDEX_CSV.lines().next().expect("INDEX.csv 必须有表头");
    let column = fields(header)
        .into_iter()
        .position(|name| name == "file")
        .expect("INDEX.csv 必须有 file 列");
    let line = INDEX_CSV
        .lines()
        .find(|line| fields(line).first().map(String::as_str) == Some(id))
        .unwrap_or_else(|| panic!("INDEX.csv 里没有 {id}"));
    let relative = fields(line)
        .get(column)
        .cloned()
        .unwrap_or_else(|| panic!("{id} 的 file 列为空"));
    repo_root().join("tests/fixtures").join(relative)
}

/// 一份固定的规范化上下文（身份由外部给定，本层不猜）。
fn context() -> JfrContext {
    JfrContext::for_asset(
        WorkspaceId::new(),
        jpa_kernel::DataSourceId::new(),
        "raw/GD-TEST.jfr",
        "asset-gd-test",
    )
}

/// 手工构造一条 JFR 事件记录（`byte_offset` 有值，与自研解码路径同形态）。
fn event_record(
    name: &str,
    fields: &[(&str, &str)],
    at: Option<&str>,
    duration_nanos: Option<i64>,
) -> ParsedRecord {
    let mut source =
        SourceReference::native("src-1", "jpa-parser-jfr", "0.3.0").with_bytes(4096, 128);
    source.file_id = Some("GD-TEST".to_string());
    let timestamp = at.and_then(|text| {
        let instant = parse_iso8601(text)?;
        Some(to_parsed_timestamp(
            text,
            instant,
            ClockDomainId::host_wall_clock(),
            TimeScale::UnixTime,
            None,
        ))
    });
    let payload = JvmEventPayload {
        event_name: name.to_string(),
        type_id: Some(1),
        jvm_instance_id: None,
        duration: duration_nanos.map(Duration::from_nanos),
        timestamp,
        fields: fields
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect(),
    };
    ParsedRecord::new(
        format!("rec-{name}"),
        source,
        jfr_record_type::EVENT,
        ParsedPayload::JvmEvent(payload),
        RecordQuality::verified(),
    )
}

/// 断言「这条记录落到了事件桶」并交出对象。
fn as_event(record: &ParsedRecord) -> UnifiedEvent {
    let ctx = context();
    match normalize(record, &ctx) {
        Some(jpa_data_access::NormalizedJfr::Event(event)) => event,
        other => panic!("{} 应落事件桶，实际 {other:?}", record.record_id),
    }
}

/// 断言「这条记录落到了样本桶」并交出对象。
fn as_sample(record: &ParsedRecord) -> Sample {
    let ctx = context();
    match normalize(record, &ctx) {
        Some(jpa_data_access::NormalizedJfr::Sample(sample)) => sample,
        other => panic!("{} 应落样本桶，实际 {other:?}", record.record_id),
    }
}

#[test]
fn each_planned_category_has_its_own_domain_home() {
    // 计划 §8 的八类，逐类给出真实 JFR 类型名（不是随手编的名字）
    let cases: [(&str, &str, Option<EventCategory>); 8] = [
        ("GC", "jdk.GarbageCollection", Some(EventCategory::GcEvent)),
        ("CPU 采样", "jdk.ExecutionSample", None),
        ("线程", "jdk.ThreadStart", Some(EventCategory::ThreadEvent)),
        ("锁", "jdk.JavaMonitorEnter", Some(EventCategory::LockEvent)),
        (
            "类加载",
            "jdk.ClassLoad",
            Some(EventCategory::ClassLoadingEvent),
        ),
        ("分配", "jdk.ObjectAllocationInNewTLAB", None),
        (
            "Safepoint",
            "jdk.SafepointBegin",
            Some(EventCategory::SafepointEvent),
        ),
        ("JIT", "jdk.CompilerPhase", Some(EventCategory::JitEvent)),
    ];
    assert_eq!(
        planned_categories().len(),
        cases.len(),
        "计划 §8 的八类必须逐条在册，少一类就是少一份落位声明"
    );
    let mut categories = Vec::new();
    for (label, name, expected) in cases {
        let record = event_record(
            name,
            &[("threadId", "42"), ("duration", "1000000")],
            Some("2026-11-28T10:00:00.000Z"),
            Some(1_000_000),
        );
        match expected {
            Some(want) => {
                let event = as_event(&record);
                assert_eq!(
                    event.event_type, want,
                    "{label}（{name}）应落 {want:?}，实际 {:?}",
                    event.event_type
                );
                assert_eq!(
                    event.event_name.as_deref(),
                    Some(name),
                    "{label} 必须保留原始事件类型名（JPA-02-012 §8）"
                );
                categories.push(event.event_type);
            }
            None => {
                let sample = as_sample(&record);
                assert!(
                    matches!(
                        sample.sample_type,
                        SampleType::CpuSample | SampleType::AllocationSample
                    ),
                    "{label} 是采样类，必须落 Sample 而不是事件：{:?}",
                    sample.sample_type
                );
                assert_eq!(
                    sample.original_event_type, name,
                    "{label} 的样本必须自带原始采集器事件类型（JPA-02-003 §5.5）"
                );
            }
        }
    }
    // 六类事件必须是六个不同的类别，否则「规范化」只是换了个名字
    categories.sort();
    let distinct: Vec<_> = categories.iter().collect::<Vec<_>>();
    let mut deduped = distinct.clone();
    deduped.dedup();
    assert_eq!(
        deduped.len(),
        distinct.len(),
        "六类事件挤进了同一个类别：{distinct:?}"
    );
}

#[test]
fn unmapped_structural_and_broken_records_become_explicit_unsupported() {
    let ctx = context();
    // 1) 不在 §7.8 分类表内
    let unmapped = event_record(
        "jdk.JavaErrorThrow",
        &[("exceptionClass", "java.lang.OutOfMemoryError")],
        Some("2026-11-28T10:00:01.000Z"),
        None,
    );
    let item = match normalize(&unmapped, &ctx) {
        Some(jpa_data_access::NormalizedJfr::Unsupported(item)) => item,
        other => panic!("未映射类型必须显式产出 Unsupported，实际 {other:?}"),
    };
    assert_eq!(item.category, "unmapped");
    assert!(
        item.reason.contains("§7.8"),
        "原因要写明缺的是哪张表：{}",
        item.reason
    );
    assert_eq!(item.event_name, "jdk.JavaErrorThrow", "原文类型名要保留");
    // 2) 结构性 record：属于 chunk 内部，不属于事件区
    for name in STRUCTURAL_EVENTS {
        let record = event_record(name, &[], Some("2026-11-28T10:00:02.000Z"), None);
        let item = match normalize(&record, &ctx) {
            Some(jpa_data_access::NormalizedJfr::Unsupported(item)) => item,
            other => panic!("{name} 是结构 record，应落 Unsupported，实际 {other:?}"),
        };
        assert_eq!(item.category, "structural", "{name} 的归类不是一次性表述");
    }
    // 3) 采样缺时间：不拿入库时刻冒充样本时刻
    let no_time = event_record("jdk.ExecutionSample", &[("threadId", "7")], None, None);
    let item = match normalize(&no_time, &ctx) {
        Some(jpa_data_access::NormalizedJfr::Unsupported(item)) => item,
        other => panic!("无时刻的样本必须被拒，实际 {other:?}"),
    };
    assert!(
        item.reason.contains("startTime") || item.reason.contains("时刻"),
        "拒绝理由要能指回缺的那一项：{}",
        item.reason
    );
    // 4) metadata 实体不是运行时事件
    let metadata = event_record("jdk.Module", &[], Some("2026-11-28T10:00:03.000Z"), None);
    let item = match normalize(&metadata, &ctx) {
        Some(jpa_data_access::NormalizedJfr::Unsupported(item)) => item,
        other => panic!("metadata 实体不应进事件表，实际 {other:?}"),
    };
    assert_eq!(item.category, "metadata-entity");
    // 每条 Unsupported 都带质量类与可追主键（`data_quality` 行的凭据）
    let key = item.quality_key("session-1");
    assert!(
        key.starts_with("session-1:metadata-entity:"),
        "质量行主键要含会话与分类，重导才能落同一行：{key}"
    );
    assert_eq!(
        jpa_domain::quality::QualityIssue::UnsupportedEvent,
        item.issue,
        "未归类的维度是覆盖率，不是准确性"
    );
}

#[test]
fn parser_and_entity_store_classifications_must_agree() {
    let ctx = context();
    // 解析器给 `event_class`，本层按事件名重算；不一致说明两张表分家了
    let drifting = event_record(
        "jdk.GarbageCollection",
        &[("event_class", "thread-event")],
        Some("2026-11-28T10:00:04.000Z"),
        None,
    );
    let item = match normalize(&drifting, &ctx) {
        Some(jpa_data_access::NormalizedJfr::Unsupported(item)) => item,
        other => panic!("分类漂移必须被拦住而不是就近归类，实际 {other:?}"),
    };
    assert!(
        item.reason.contains("分类漂移"),
        "要说清是哪两份表在漂：{}",
        item.reason
    );
    // 反证：正确标签时不会触发漂移分支
    let honest = event_record(
        "jdk.GarbageCollection",
        &[(
            "event_class",
            classify_event("jdk.GarbageCollection").unwrap().label(),
        )],
        Some("2026-11-28T10:00:04.000Z"),
        None,
    );
    assert!(matches!(
        normalize(&honest, &ctx),
        Some(jpa_data_access::NormalizedJfr::Event(_))
    ));
}

#[test]
fn identities_are_derived_from_content_not_randomness() {
    let record = event_record(
        "jdk.GarbageCollection",
        &[("pauseMs", "12"), ("heapAfterGC", "1048576")],
        Some("2026-11-28T10:00:05.000Z"),
        None,
    );
    let first = as_event(&record);
    let second = as_event(&record);
    assert_eq!(
        first.event_id, second.event_id,
        "同一条记录规范化两次必须得到同一个身份，否则重导入会造出重复事件"
    );
    // 换一个字节位置（不同记录）就必须是不同身份
    let mut other = record.clone();
    if let ParsedPayload::JvmEvent(payload) = &mut other.payload {
        payload.event_name = "jdk.GCHeapSummary".to_string();
    }
    other.record_id = "rec-other".to_string();
    assert_ne!(first.event_id, as_event(&other).event_id);

    let sample = event_record(
        "jdk.ExecutionSample",
        &[("threadId", "9"), ("state", "RUNNABLE")],
        Some("2026-11-28T10:00:06.000Z"),
        None,
    );
    let first = as_sample(&sample);
    assert_eq!(first.sample_id, as_sample(&sample).sample_id);
    // 事件与样本共用一条记录的定位，靠盐分命名空间；撞了就说明两张表在同一
    // `event_record` / `profile_sample_index` 里互相覆盖
    let collision_guard = jpa_data_access::derived_event_id(&sample);
    assert_ne!(
        collision_guard.to_string(),
        first.sample_id.to_string(),
        "同一记录的事件身份与样本身份不得共用 UUID"
    );
}

#[test]
fn samples_carry_units_and_do_not_invent_attribution() {
    let cpu = event_record(
        "jdk.ExecutionSample",
        &[("thread_id", "42"), ("thread_name", "main")],
        Some("2026-11-28T10:00:07.000Z"),
        None,
    );
    let sample = as_sample(&cpu);
    assert_eq!(sample.weight.unit, WeightUnit::Count);
    assert_eq!(sample.weight.semantics, WeightSemantics::SampleCount);
    assert!(
        sample.weight.uncertainty.is_some(),
        "按一次命中计权必须写明不确定性，不能留个裸数字让下游猜"
    );
    assert_eq!(sample.attribution, ThreadAttribution::Direct);
    let reference = sample
        .thread_reference
        .clone()
        .expect("有 threadId 就该有线程引用");
    assert!(
        reference.jvm_thread_identity.is_some(),
        "线程引用要带 JVM 侧身份，只留数字 ID 会被复用（JPA-02-003 §18.1-6）"
    );
    // §18.1-6 的机器判据：带了 `thread_id` 就必须同时带生命周期作用域，
    // 否则这份样本的线程归属在下游任何一次跨录制对账里都会错线程。
    assert!(
        reference.identity_is_stable(),
        "线程引用未通过 §18.1-6 稳定性判据：{:?}",
        reference
    );
    assert!(reference.is_attributable());
    assert!(
        reference
            .thread_lifecycle
            .as_deref()
            .unwrap_or_default()
            .contains(&context().recording_id.to_string()),
        "生命周期作用域必须是本次 Recording，实测 {:?}",
        reference.thread_lifecycle
    );
    assert!(sample.attribution_is_honest());
    // 样本必须挂到上下文给的 Recording，而不是自己造一个
    assert_eq!(sample.recording_id, context().recording_id);

    // 带 duration 时按时间计权（采样周期未知 → 写明不是采样器自报权重）
    let with_duration = event_record(
        "jdk.ExecutionSample",
        &[("thread_id", "42")],
        Some("2026-11-28T10:00:08.000Z"),
        Some(5_000_000),
    );
    let timed = as_sample(&with_duration);
    assert_eq!(timed.weight.unit, WeightUnit::Nanosecond);
    assert_eq!(timed.weight.value, 5_000_000.0);
    let interval = timed.sample_interval.expect("有 duration 就该给出采样区间");
    assert_ne!(interval.start, interval.end);

    // 分配权重取字节数，不取事件数
    let allocation = event_record(
        "jdk.ObjectAllocationInNewTLAB",
        &[("threadId", "8"), ("allocationSize", "4096")],
        Some("2026-11-28T10:00:09.000Z"),
        None,
    );
    let allocated = as_sample(&allocation);
    assert_eq!(allocated.sample_type, SampleType::AllocationSample);
    assert_eq!(allocated.weight.unit, WeightUnit::Byte);
    assert_eq!(allocated.weight.value, 4096.0);
    assert_eq!(
        allocated.weight.semantics,
        WeightSemantics::AllocationBytesEstimate
    );

    // 无线程字段 → 归属显式留空，不塞一个「未知线程」
    let orphan = event_record(
        "jdk.ExecutionSample",
        &[("stackDepth", "12")],
        Some("2026-11-28T10:00:10.000Z"),
        None,
    );
    let orphan = as_sample(&orphan);
    assert!(orphan.thread_reference.is_none());
    assert_eq!(orphan.attribution, ThreadAttribution::Unattributed);

    // 外部 `jfr print --json` 保留的是 JFR 原始成员名，兜底路径不能丢归属
    let external_spelling = event_record(
        "jdk.ExecutionSample",
        &[("threadId", "43"), ("threadName", "worker")],
        Some("2026-11-28T10:00:10.500Z"),
        None,
    );
    let attributed = as_sample(&external_spelling);
    assert_eq!(attributed.attribution, ThreadAttribution::Direct);
    assert_eq!(
        attributed
            .thread_reference
            .as_ref()
            .and_then(|reference| reference.thread_name.as_deref()),
        Some("worker"),
        "两种拼写都要能取到线程名"
    );
}

#[test]
fn events_keep_their_own_time_semantics_and_traceability() {
    // 有事件时间
    let timed = event_record(
        "jdk.GarbageCollection",
        &[("pauseMs", "12"), ("event_class", "gc-event")],
        Some("2026-11-28T10:00:11.000Z"),
        Some(12_000_000),
    );
    let event = as_event(&timed);
    assert_eq!(
        event.time_origin,
        jpa_domain::temporal::TimeOriginKind::OriginalEventTime
    );
    assert!(
        event.timestamp.event_time.is_normalized(),
        "换算成功的事件时间必须可比较"
    );
    // duration 既进属性也带单位，不留无语义裸整数（JPA-09-003 §24.10 第 1 条）
    let duration = event
        .payload
        .attributes
        .iter()
        .find(|(key, _)| key == "duration")
        .map(|(_, value)| value)
        .expect("载荷里有 duration 就该规范化出 duration 属性");
    assert!(
        matches!(duration, jpa_domain::event::AttributeValue::Duration { .. }),
        "时长必须是 Duration 形态而不是整数：{duration:?}"
    );
    // 追溯位置带 byte range（自研解码路径的形态）
    let location = &event.traceability.location;
    assert_eq!(
        location.byte_range.as_ref().map(|range| range.start),
        Some(4096)
    );
    // 单源解码不给 Verified：第二来源是交叉校验，不针对单条事件
    assert_eq!(event.quality, jpa_kernel::QualityState::Observed);
    assert_eq!(
        event.provenance.note.as_deref(),
        Some(
            jpa_data_format::Producer::NativeParser
                .provenance_note()
                .as_str()
        ),
        "溯源说明必须由 `Producer` 给出，本层不另写一份"
    );

    // 没有事件时间：不拿入库时刻冒充，也不丢记录
    let timeless = event_record("jdk.GarbageCollection", &[("pauseMs", "3")], None, None);
    let timeless = as_event(&timeless);
    assert_eq!(
        timeless.time_origin,
        jpa_domain::temporal::TimeOriginKind::Unknown
    );
    assert!(
        !timeless.timestamp.event_time.is_normalized(),
        "「没有时间」必须是一个可检出的状态，而不是 1970-01-01"
    );
}

#[test]
fn stored_events_roundtrip_through_the_import_row() {
    // 接线裁定：规范化对象随 IR 行进 `metadata_json`，读回必须拿回同一个对象
    let record = event_record(
        "jdk.JavaMonitorWait",
        &[("threadId", "5"), ("monitor", "ref(t,9)")],
        Some("2026-11-28T10:00:12.000Z"),
        None,
    );
    let event = as_event(&record);
    let mut row = EntityRow::new("event_record", format!("session-1:{}", record.record_id));
    row.set(
        "transformation_version",
        jpa_storage::FieldValue::Text(MAPPING_VERSION.to_string()),
    );
    row.set_extension(
        NORMALIZED_KEY,
        serde_json::to_value(&event).expect("领域对象必须可序列化"),
    );
    let read_back = stored_event(&row).expect("写进去的规范化事件必须能原样读回");
    assert_eq!(read_back, event);
    // 常量池未解析的引用要进 `unknown_keys`，不能当成普通字符串值
    assert!(
        read_back
            .payload
            .unknown_keys
            .contains(&"monitor".to_string()),
        "未解析引用必须可查：{:?}",
        read_back.payload.unknown_keys
    );
    // 没有该键的行（非 JFR 载体、未命中）返回 None 而不是报错
    let bare = EntityRow::new("event_record", "session-1:other");
    assert!(stored_event(&bare).is_none());
}

#[test]
fn gd001_normalization_closes_the_ledger() {
    let path = fixture_file("GD-001");
    assert!(path.exists(), "GD-001 录制缺失：{}", path.display());
    let mut sink = MemorySink::new();
    JfrParser::new()
        .parse(
            jpa_data_format::ParserInput::file(&path),
            ParseOptions::default(),
            &mut sink,
        )
        .expect("GD-001 解析必须成功");
    let ctx = context();
    let mut events = 0_u64;
    let mut samples = 0_u64;
    let mut unsupported = 0_u64;
    let mut by_category: std::collections::BTreeMap<String, u64> =
        std::collections::BTreeMap::new();
    let mut unmapped_names: Vec<String> = Vec::new();
    let mut normalized: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for record in sink.records() {
        let Some(outcome) = normalize(record, &ctx) else {
            continue; // 非事件 record（chunk / 类型表 / 交叉校验）不归本层管
        };
        match outcome {
            jpa_data_access::NormalizedJfr::Event(event) => {
                events += 1;
                normalized.insert(format!("{:?}", event.event_type));
            }
            jpa_data_access::NormalizedJfr::Sample(sample) => {
                samples += 1;
                normalized.insert(format!("{:?}", sample.sample_type));
            }
            jpa_data_access::NormalizedJfr::Unsupported(item) => {
                unsupported += 1;
                *by_category.entry(item.category.clone()).or_insert(0) += 1;
                if item.category == "unmapped" {
                    unmapped_names.push(item.event_name);
                }
            }
        }
    }
    let jfr_rows = sink
        .records()
        .iter()
        .filter(|record| {
            matches!(
                record.record_type.as_str(),
                jfr_record_type::EVENT | jfr_record_type::UNSUPPORTED_EVENT_TYPE
            )
        })
        .count() as u64;
    assert!(events > 0 && samples > 0, "真实录制里两类桶都该有数据");
    assert_eq!(
        events + samples + unsupported,
        jfr_rows,
        "每一条事件记录都要说出它去了哪个桶（不得静默丢弃）"
    );
    // 未命中的必须是「有名字的少数」，而不是分类表整体没生效
    assert!(
        unsupported < events + samples,
        "未归类 {unsupported} 条多于已归类，分类表等于没起作用"
    );
    for structural in STRUCTURAL_EVENTS {
        if unmapped_names.iter().any(|name| name == structural) {
            panic!("{structural} 是结构 record，不该被判成 unmapped");
        }
    }
    // 八类落位里事件侧至少要出现四类（baseline 录制的真实覆盖面）
    assert!(
        normalized.len() >= 4,
        "GD-001 只落进 {:?}，规范化覆盖面不足",
        normalized
    );
    eprintln!(
        "GD-001 规范化：事件 {events} / 样本 {samples} / 未命中 {unsupported}（{}），落位 {:?}",
        by_category
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(", "),
        normalized.iter().collect::<Vec<_>>()
    );
}

/// 该测试不需要 `classify_event` 的全部十个分支，但 `EventClass::label` 必须
/// 与 `category_of` 的入参同集合——用一个穷尽 match 把这一点钉住。
#[test]
fn every_event_class_has_a_declared_destination() {
    for class in EventClass::ALL {
        // `category_of` 对每类都给得出类别（不 panic、不落 `Unknown` 兜底）
        assert_ne!(
            category_of(class),
            EventCategory::Unknown,
            "{} 落到了 Unknown，等于没分类",
            class.label()
        );
    }
    assert_eq!(
        EventClass::ALL.len(),
        10,
        "JFR §7.8 的十个分类必须逐条有去处"
    );
}
