//! JFR 事件的规范化映射（WP-P3-004，计划 §8「八类事件规范化」）。
//!
//! # 为什么映射住在 `entity_store` 而不是解析器
//!
//! `JPA-07-004` §5.1 明令「解析层不得依赖 `domain`」，解析器只交 IR 批次；而
//! `JPA-02-012` §8 的统一事件模型是领域侧契约。两侧的唯一交集就是本层——它已经
//! 负责「领域对象 ↔ 元数据表行」，再加一段「IR 记录 → 领域对象」才能让**八类
//! 事件的口径只有一份**。放在 `crates/query` 会让写路径与读路径各建一套分类，
//! 放在 `parser-jfr` 会直接违反 §5.1。
//!
//! # 八类的落位（计划 §8 原文顺序）
//!
//! | JFR 分类（`EventClass`） | 领域落位 | 说明 |
//! |---|---|---|
//! | GC | [`UnifiedEvent`] + `EventCategory::GcEvent` | |
//! | CPU 采样 | [`Sample`] + `SampleType::CpuSample` | 样本不是事件，见下 |
//! | 线程 | `EventCategory::ThreadEvent` | |
//! | 锁 | `EventCategory::LockEvent` | |
//! | 类加载 | `EventCategory::ClassLoadingEvent` | |
//! | 分配 | [`Sample`] + `SampleType::AllocationSample` | |
//! | Safepoint | `EventCategory::SafepointEvent` | |
//! | JIT | `EventCategory::JitEvent` | JFR 侧叫 Compiler/Compilation |
//!
//! CPU 采样与分配落 [`Sample`] 是因为 `JPA-02-003` §5.5/§18.3 要求样本自带
//! **权重与单位语义**，而 [`UnifiedEvent`] 的载荷没有该契约；把它们塞进事件表会
//! 让「按权重聚合火焰图」拿不到单位，属于用方便的类型替代正确的类型。
//!
//! # 未命中必须显式表态（§7.4 / 计划 §8）
//!
//! 三类情况产出 [`UnsupportedJfr`] 而不是被丢掉：解析器已判定解不出
//! （`JFR_UNSUPPORTED_EVENT_TYPE`）、类型不在 §7.8 分类表内、以及
//! `jdk.Checkpoint` / `jdk.Metadata` 这类**结构性 record**（它们不属于事件区，
//! 但仍要在数据质量里可见）。`UnsupportedJfr` 落 `data_quality`（
//! `QualityIssue::UnsupportedEvent` / 维度 COVERAGE），计数与原因逐条带出。
//!
//! # 落库形态（接线裁定）
//!
//! 三个桶各自只有一个归宿，避免同一事件在库里出现两行：
//!
//! - **事件**：`event_record` 的行形态已由导入落库（WP-P3-001，`event_type` =
//!   载体记录类型、`category` = 数据类别）确立并被 GD 对账依赖，故本层**不再
//!   写第二行**，而是把 [`UnifiedEvent`] 无损写进同一行的
//!   `metadata_json.normalized_event`（[`NORMALIZED_KEY`]），并在
//!   `transformation_version` 记下映射版本；读回走 [`stored_event`]，写与读
//!   共用本模块，不会再长出第二套分类口径。
//! - **样本**：落 `profile_sample_index`（`EntityMapping for Sample` 已存在，
//!   IR 行不写这张表，无冲突）；回指原始行靠 `Sample::source_sample_id`。
//! - **不支持**：落 `data_quality`，与解析器 issue 同表不同 code。
//!
//! # 不臆造身份
//!
//! `jvm_instance_id` 与 `recording_id` 由调用方（数据集层）给出；本层**不**从
//! 事件内容推断 JVM 身份——同一份录制里 `jdk.JavaErrorThrow` 的字符串一旦含
//! 主机名就会造出第二个实例。给不到时 `jvm_instance_id` 为 `None`，线程引用则
//! 用带作用域前缀的 `jfr-java-thread:<id>` 文本身份（[`EntityRef`] 的 `scope`
//! 正是为此存在），不去伪造一个查不到的 `ThreadId` UUID。

use jpa_data_format::{classify_event, jfr_record_type, EventClass, ParsedPayload, ParsedRecord};
use jpa_domain::event::{DataSourceRef, EventPayload, TraceableRef, UnifiedEvent};
use jpa_domain::ids::{RecordingId, SampleId};
use jpa_domain::profile::{Sample, SampleInterval, SampleWeight, ThreadReference};
use jpa_domain::quality::QualityIssue;
use jpa_domain::relation::{EntityRef, EntityType};
use jpa_domain::temporal::{EventTimeline, TimeOriginKind};
use jpa_kernel::{
    ClockDomainId, DataLocation, DataSourceId, Duration, EventId, JvmInstanceId, Provenance,
    QualityState, RawUnit, SourceKind, SourceMetadata, TimeScale, Timestamp, U64Range, WorkspaceId,
};
use sha2::{Digest, Sha256};

use super::UnsupportedRecord;

/// 内容派生的命名空间盐：不同用途（事件 / 样本 / 录制）不得撞出同一个 UUID。
const SALT_EVENT: &str = "jpa:jfr:event";
const SALT_SAMPLE: &str = "jpa:jfr:sample";
const SALT_RECORDING: &str = "jpa:jfr:recording";

/// 规范化映射自身的版本（写进 `event_record.transformation_version`）。
///
/// 它与 `parser_version` 是两件事：换分类表不换解析器，反之亦然。改动
/// [`category_of`] 或 [`normalize`] 的落位时必须同步递增，否则旧行会被当成
/// 新口径的结果参与对账。
pub const MAPPING_VERSION: &str = "jfr-normalize/1";

/// 规范化事件在 `metadata_json` 里的键（写入与读回共用，不允许多个名字）。
pub const NORMALIZED_KEY: &str = "normalized_event";

/// 结构性 record 的名称集合（它们不属于 §7.8 的事件区）。
pub const STRUCTURAL_EVENTS: [&str; 2] = ["jdk.Checkpoint", "jdk.Metadata"];

/// 未规范化行写进 `data_quality` 的 code（与解析器的 `UNKNOWN_RECORD_TYPE` 区分：
/// 前者是「解出来了但没归类」，后者是「根本解不了」）。
pub const UNSUPPORTED_CODE: &str = "JFR_EVENT_NOT_NORMALIZED";

/// 本层分类表在审计里的身份（写进 `data_quality.detection_method`）。
///
/// 必须带 WP 号：「这行为什么没归类」的下游追问要能查到是哪张表判的，
/// 而 GC Log 的未命中行共用同一张 `data_quality`（[`UnsupportedRecord`]）。
pub const DETECTOR: &str = "WP-P3-004 entity_store::jfr 分类表";

/// 一次规范化所需的上下文（同一份资产复用一份）。
#[derive(Debug, Clone)]
pub struct JfrContext {
    /// 工作区
    pub workspace_id: WorkspaceId,
    /// 数据源身份
    pub source_id: DataSourceId,
    /// 原始载体的定位 URI（`raw` 层相对路径，追溯用）
    pub asset_uri: String,
    /// 所属 Recording（`Sample` 必填，故不能没有）
    pub recording_id: RecordingId,
    /// 归属的 JVM 实例；数据集层未确认时保持 `None`
    pub jvm_instance_id: Option<JvmInstanceId>,
}

impl JfrContext {
    /// 构造上下文（无 JVM 实例归属）。
    #[must_use]
    pub fn new(
        workspace_id: WorkspaceId,
        source_id: DataSourceId,
        asset_uri: impl Into<String>,
        recording_id: RecordingId,
    ) -> Self {
        Self {
            workspace_id,
            source_id,
            asset_uri: asset_uri.into(),
            recording_id,
            jvm_instance_id: None,
        }
    }

    /// 补上 JVM 实例归属（身份确认后调用，不传就不会自己猜）。
    #[must_use]
    pub fn with_jvm(mut self, jvm_instance_id: JvmInstanceId) -> Self {
        self.jvm_instance_id = Some(jvm_instance_id);
        self
    }

    /// 以一次导入的资产身份构造上下文。
    ///
    /// Recording 身份由资产号内容派生：同一份文件重导入必须落回同一个
    /// Recording，否则样本表会长出一堆只差一次的录制。不拿文件路径派生，
    /// 因为资产可能被改名后重新登记（内容相同）。
    #[must_use]
    pub fn for_asset(
        workspace_id: WorkspaceId,
        source_id: DataSourceId,
        asset_uri: impl Into<String>,
        asset_id: &str,
    ) -> Self {
        Self {
            workspace_id,
            source_id,
            asset_uri: asset_uri.into(),
            recording_id: RecordingId::from_uuid(derived_uuid(SALT_RECORDING, asset_id)),
            jvm_instance_id: None,
        }
    }
}

/// 一条 JFR 记录的规范化结果。
///
/// 变体都不装箱：理由同 `NormalizedGc` / `NormalizedProfile`——调用方拿到后立刻落库并丢弃，
/// 装箱只会往每条记录的主路径里多塞一次分配。
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum NormalizedJfr {
    /// 落 `event_record` 的统一事件（GC / 线程 / 锁 / 类加载 / Safepoint / JIT / JVM）
    Event(UnifiedEvent),
    /// 落 `profile_sample_index` 的样本（CPU 采样 / 分配）
    Sample(Sample),
    /// 落 `data_quality` 的显式不支持记录
    Unsupported(UnsupportedRecord),
}

/// 规范化一条 JFR IR 记录；非 JFR 载体产出的记录返回 `None`（调用方不必过滤）。
#[must_use]
pub fn normalize(record: &ParsedRecord, ctx: &JfrContext) -> Option<NormalizedJfr> {
    match record.record_type.as_str() {
        jfr_record_type::UNSUPPORTED_EVENT_TYPE => {
            Some(NormalizedJfr::Unsupported(unsupported_record(record)))
        }
        jfr_record_type::EVENT => Some(normalize_event(record, ctx)),
        _ => None,
    }
}

/// `JFR_EVENT` 记录的规范化分派。
fn normalize_event(record: &ParsedRecord, ctx: &JfrContext) -> NormalizedJfr {
    let ParsedPayload::JvmEvent(payload) = &record.payload else {
        return NormalizedJfr::Unsupported(unsupported(
            record,
            "non-event",
            format!(
                "JFR_EVENT 记录的载荷不是 JvmEvent（实际 {:?}），无法取字段",
                payload_kind(&record.payload)
            ),
            1,
        ));
    };
    let name = payload.event_name.clone();
    // 结构 record 先拦：`jdk.Checkpoint` / `jdk.Metadata` 本来就不在 §7.8 分类表
    // 内，把分类检查放在前面会让它们落进 `unmapped`，而真正的原因是「不属于事件区」。
    if STRUCTURAL_EVENTS.contains(&name.as_str()) {
        return NormalizedJfr::Unsupported(unsupported(
            record,
            "structural",
            format!("{name} 是 chunk 内部结构，不属于 §7.8 事件区，按 JFR_CHUNK 摘要交付"),
            1,
        ));
    }
    let Some(class) = classify_event(&name) else {
        return NormalizedJfr::Unsupported(unsupported(
            record,
            "unmapped",
            format!(
                "事件类型 {name} 不在 JPA-07-004 §7.8 分类表内，未规范化（原文已随 IR 行落库）"
            ),
            1,
        ));
    };
    // 解析器自带的 `event_class` 与本层重算必须一致，否则说明两侧表漂移了
    if let Some(declared) = record.payload.field("event_class") {
        if declared != class.label() {
            return NormalizedJfr::Unsupported(unsupported(
                record,
                class.label(),
                format!(
                    "分类漂移：解析器标 {declared}，本层按 {name} 重算得 {}（两份表必须合成一份）",
                    class.label()
                ),
                1,
            ));
        }
    }
    match class {
        EventClass::CpuSample | EventClass::AllocationEvent => sample(record, ctx, class, name),
        EventClass::MetadataEntity => NormalizedJfr::Unsupported(unsupported(
            record,
            class.label(),
            format!("{name} 属 metadata 实体，不是运行时事件（身份映射属数据集层）"),
            1,
        )),
        other => NormalizedJfr::Event(unified_event(record, ctx, name, other)),
    }
}

/// 事件类 → [`UnifiedEvent`]。
fn unified_event(
    record: &ParsedRecord,
    ctx: &JfrContext,
    name: String,
    class: EventClass,
) -> UnifiedEvent {
    let location = location_of(record);
    let (attributes, unknown_keys) = typed_attributes(record);
    let event_time = event_time_of(record);
    UnifiedEvent {
        event_id: derived_event_id(record),
        event_type: category_of(class),
        event_name: Some(name),
        source: DataSourceRef {
            source_id: ctx.source_id,
            kind: SourceKind::Jfr,
            fixture: record.source.file_id.clone(),
            collection_session: None,
        },
        timestamp: EventTimeline::event_only(event_time
                .clone()
                // 没有事件时间就无法进时间线；此处不拿入库时刻冒充（ADR-002 D3），
                // 而是显式造一个「单位未知 + 尺度未知」的时间，配合
                // `time_origin = Unknown` + quality 降级把缺口留给下游。
                .unwrap_or_else(unknown_timestamp)),
        time_origin: if event_time.is_some() {
            TimeOriginKind::OriginalEventTime
        } else {
            TimeOriginKind::Unknown
        },
        subject: subject_of(record, ctx),
        jvm_instance_id: ctx.jvm_instance_id,
        payload: EventPayload {
            attributes,
            unknown_keys,
            summary: None,
        },
        quality: quality_of(record),
        provenance: provenance_of(record, ctx, location.clone()),
        traceability: TraceableRef {
            location,
            snippet: None,
        },
        schema_version: jpa_domain::schema_version(),
    }
}

/// 采样类 → [`Sample`]。
fn sample(
    record: &ParsedRecord,
    ctx: &JfrContext,
    class: EventClass,
    name: String,
) -> NormalizedJfr {
    let Some(at) = event_time_of(record) else {
        return NormalizedJfr::Unsupported(unsupported(
            record,
            class.label(),
            format!("{name} 的 startTime 未换算出 epoch，样本时刻未知即不能进采样序列"),
            1,
        ));
    };
    let cpu = class == EventClass::CpuSample;
    let weight = sample_weight(record, &name, cpu);
    let thread = thread_reference_of(record, ctx);
    // 区间要在 `at` 被样本构造拿走之前算（本层不重复构造时间）
    let interval = payload_duration(record)
        .map(|value| value.as_nanos())
        .filter(|nanos| *nanos > 0)
        .and_then(|nanos| sample_interval(&at, nanos));
    // P4 WP-P4-001：`Sample` 的构造不再在本函数里逐字段手搭，改走两条来源
    // **共用**的 [`super::profile::sample_from_parts`]。原先的写法（先 `Sample::new`
    // 再赋 `attribution`）只靠「人不写错」来保证 §18.5-4；收进一个入口后，
    // 归属与线程引用不一致会被直接拒绝，collapsed 那一路也不可能绕过同一道门。
    let built = super::profile::sample_from_parts(
        SampleId::from_uuid(derived_uuid(SALT_SAMPLE, &identity_seed(record))),
        ctx.recording_id,
        at,
        weight,
        name,
        if cpu {
            jpa_domain::profile::SampleType::CpuSample
        } else {
            jpa_domain::profile::SampleType::AllocationSample
        },
        if thread.is_some() {
            jpa_domain::profile::ThreadAttribution::Direct
        } else {
            jpa_domain::profile::ThreadAttribution::Unattributed
        },
        thread,
        // 栈关联走 `stack_trace` 批量通道（P2 已登记限制）；JFR 侧没有采集器
        // 给出的栈标识原文，因此不借用 collapsed 的 `StackId` 派生式
        None,
        interval,
        record.record_id.clone(),
        quality_of(record),
    );
    match built {
        Some(sample) => NormalizedJfr::Sample(sample),
        None => NormalizedJfr::Unsupported(unsupported(
            record,
            class.label(),
            "Sample 构造守门拒绝（原事件类型为空、来源身份为空，或归属与线程引用不一致）"
                .to_string(),
            1,
        )),
    }
}

/// 八类 → 领域事件类别（采样类不走这里，见 [`sample`]）。
#[must_use]
pub fn category_of(class: EventClass) -> jpa_domain::event::EventCategory {
    use jpa_domain::event::EventCategory as C;
    match class {
        EventClass::GcEvent => C::GcEvent,
        EventClass::ThreadEvent => C::ThreadEvent,
        EventClass::LockEvent => C::LockEvent,
        EventClass::ClassLoadingEvent => C::ClassLoadingEvent,
        EventClass::SafepointEvent => C::SafepointEvent,
        EventClass::CompilationEvent => C::JitEvent,
        EventClass::AllocationEvent | EventClass::CpuSample => C::CustomEvent,
        EventClass::MetadataEntity | EventClass::JvmEvent => C::JvmEvent,
    }
}

/// 计划 §8 的八类清单（供验收断言「每类都有落位」逐条覆盖）。
#[must_use]
pub const fn planned_categories() -> [(&'static str, &'static str); 8] {
    [
        ("GC", "GC_EVENT"),
        ("CPU 采样", "profile_sample_index/CPU_SAMPLE"),
        ("线程", "THREAD_EVENT"),
        ("锁", "LOCK_EVENT"),
        ("类加载", "CLASS_LOADING_EVENT"),
        ("分配", "profile_sample_index/ALLOCATION_SAMPLE"),
        ("Safepoint", "SAFEPOINT_EVENT"),
        ("JIT", "JIT_EVENT"),
    ]
}

/// 从已落库的 `event_record` 行取回规范化事件。
///
/// 写与读必须共用本模块：否则查询侧会再写一套 `JFR_EVENT → EventCategory` 的
/// 判断，两边漂移时时间线会默默错分类。行里没有 `metadata_json.normalized_event`
/// 时返回 `None`（非事件行、或规范化未命中），调用方自己决定降级方式。
#[must_use]
pub fn stored_event(row: &jpa_storage::EntityRow) -> Option<UnifiedEvent> {
    row.extension(NORMALIZED_KEY)
        .and_then(|value| serde_json::from_value(value).ok())
}

/// 内容派生的 UUID 计算暴露给单测（幂等重导入断言用）。
#[must_use]
pub fn derived_event_id(record: &ParsedRecord) -> EventId {
    EventId::from_uuid(derived_uuid(SALT_EVENT, &identity_seed(record)))
}

// --------------------------------------------------------------------------------------
// 内部：字段、时间、身份、溯源
// --------------------------------------------------------------------------------------

/// 取字段：兼容两条通道的拼写。
///
/// 自研解码路径把线程字段归一成了 snake_case（`native/records.rs`），而外部
/// `jfr print --json` 保留的是 JFR 原始成员名（`threadId`）。两条通道都可能
/// 是事件来源，只认一种拼写会让兜底路径静默丢线程归属。
pub(crate) fn field_of<'a>(record: &'a ParsedRecord, keys: &[&'a str]) -> Option<&'a str> {
    keys.iter().find_map(|key| record.payload.field(key))
}

/// 事件载荷自带的时长（只有 `JvmEvent` 有，且规范禁止由首尾时间推算）。
pub(crate) fn payload_duration(record: &ParsedRecord) -> Option<Duration> {
    match &record.payload {
        ParsedPayload::JvmEvent(event) => event.duration,
        _ => None,
    }
}

/// 「事件时间未知」的显式形态：不是 1970 年，也不是入库时刻。
///
/// `EventTimeline.event_time` 是不可空字段，故必须给一个值；把它构造成
/// `RawUnit::Unknown` + `TimeScale::Unknown` 且 `normalized_value == None`，
/// 下游的 `is_normalized()` 就能识别出「这里没有时间」而不是读到假时间。
pub(crate) fn unknown_timestamp() -> Timestamp {
    Timestamp::from_raw(
        0,
        RawUnit::Unknown,
        ClockDomainId::new(""),
        TimeScale::Unknown,
    )
}

/// 采样区间（JPA-02-003 §14.1 的 start/end）。
///
/// 终点只用 kernel 已有的构造路径生成：`Timestamp` 上没有 `checked_add`，
/// 因为跨钟域的时间加法必须走映射（JPA-02-011 §5.4）；同一钟域内用
/// 归一化纳秒相加是安全的，故先取 `normalized_nanos()`。
fn sample_interval(start: &Timestamp, nanos: i64) -> Option<SampleInterval> {
    let base = start.normalized_nanos()?;
    let end = Timestamp::from_raw(
        base.saturating_add(nanos),
        RawUnit::Nanosecond,
        start.clock_domain.clone(),
        start.time_scale,
    );
    let interval = SampleInterval::new(start.clone(), end);
    // 终点早于起点说明 duration 与 startTime 至少一处不可信，宁可不填
    interval.is_valid().then_some(interval)
}

/// 字段名 → 单位标签（`JPA-09-003` §24.10 第 1 条禁止无语义裸整数）。
///
/// 表**顺序有意义**：`allocationSize` 既要认 `Size` 后缀也不能被 `count` 抢走。
pub(crate) fn unit_for(key: &str) -> Option<&'static str> {
    let lower = key.to_ascii_lowercase();
    const BYTES: &[&str] = &["bytes", "size", "capacity", "threshold", "occupancy"];
    const NANOS: &[&str] = &["nanos", "duration", "pause", "time", "deadline"];
    const COUNTS: &[&str] = &["count", "total", "number", "age", "generation"];
    if lower.ends_with("percent") || lower.contains("ratio") || lower.ends_with("fraction") {
        return Some("%");
    }
    if BYTES.iter().any(|suffix| lower.ends_with(suffix)) {
        return Some("bytes");
    }
    if lower.ends_with("ms") {
        return Some("ms");
    }
    if NANOS.iter().any(|suffix| lower.ends_with(suffix)) {
        return Some("ns");
    }
    if lower.ends_with("hertz") || lower.ends_with("_hz") {
        return Some("Hz");
    }
    if COUNTS.iter().any(|suffix| lower.ends_with(suffix)) {
        return Some("count");
    }
    if lower.ends_with("id") {
        return Some("none");
    }
    None
}

/// IR 的字符串字段 → 带类型标签的载荷。
///
/// 解析层给的是 `Vec<(String, String)>`（JPA-07-004 §13.2），本层负责判型：
/// 能判的判成整数/浮点/布尔并带单位，判不了的**保留原文**而不是丢掉，
/// 未解析的常量池占位（`ref(t,k)`）额外进 `unknown_keys` 让「不认识」可查。
pub(crate) fn typed_attributes(
    record: &ParsedRecord,
) -> (
    Vec<(String, jpa_domain::event::AttributeValue)>,
    Vec<String>,
) {
    use jpa_domain::event::AttributeValue as V;
    let mut attributes = Vec::new();
    let mut unknown = Vec::new();
    let Some(fields) = record.payload.fields() else {
        return (attributes, unknown);
    };
    for (key, raw) in fields {
        if key == "provenance" {
            continue; // 已在 provenance 字段里，不在载荷里重复一份（两份真相）
        }
        if raw.starts_with("ref(") {
            unknown.push(key.clone());
        }
        let value = match raw.parse::<i64>() {
            Ok(number) => V::Integer {
                value: number,
                unit: unit_for(key).unwrap_or("none").to_string(),
            },
            Err(_) => match raw.parse::<f64>() {
                Ok(number) => V::Float {
                    value: number,
                    unit: unit_for(key).unwrap_or("none").to_string(),
                },
                Err(_) => match raw.as_str() {
                    "true" => V::Boolean(true),
                    "false" => V::Boolean(false),
                    other => V::Text(other.to_string()),
                },
            },
        };
        attributes.push((key.clone(), value));
    }
    if let Some(duration) = payload_duration(record).map(|value| value.as_nanos()) {
        attributes.push((
            "duration".to_string(),
            V::Duration {
                nanos: duration,
                unit: "ns".to_string(),
            },
        ));
    }
    (attributes, unknown)
}

/// 事件的 epoch 时间（只有真正换算到 Unix 时刻的才算「已知」）。
pub(crate) fn event_time_of(record: &ParsedRecord) -> Option<Timestamp> {
    let value = record.timestamp.as_ref()?.normalized.as_deref()?;
    // kernel 的 `Timestamp` 自带尺度与钟域，本层**不**重算也不取毫秒副本：
    // `normalized_value` 为 `None` 的 tick/counter 形态不能冒充墙钟毫秒。
    value.is_normalized().then(|| value.clone())
}

/// 记录自身的字节定位；无字节信息时退回记录序号形态（不得伪造 byte range）。
pub(crate) fn location_of(record: &ParsedRecord) -> DataLocation {
    let uri = record
        .source
        .file_id
        .clone()
        .unwrap_or_else(|| record.source.source_id.clone());
    match (record.source.byte_offset, record.source.byte_length) {
        (Some(start), Some(length)) => {
            // `U64Range` 的 end 含端点，故零长度记录会得到 `start == end`，
            // 这是「长度未知」而不是「占了 1 字节」以外的假象——仍比 record_index 强。
            let end = start.saturating_add(length);
            U64Range::new(start, end)
                .map(|range| DataLocation::byte_range(uri.clone(), range))
                .unwrap_or_else(|_| DataLocation::file(uri))
        }
        _ => match record.source.record_index {
            Some(index) => DataLocation::record_index(uri, index),
            None => DataLocation::file(uri),
        },
    }
}

/// IR 记录质量 → 领域对象质量（只能降级，不能升级）。
///
/// 两个关键点：
/// 1. `partial` 表明该记录有字段是推出来/默认值补的，故不能继续算 Verified；
/// 2. 单源直读只到 `Observed`——`Verified` 在 kernel 里要求「经规范流程或第二
///    来源确认」，而第 2 来源是交叉校验记录（`JFR_CROSS_CHECK`），它不针对单条
///    事件下结论，所以事件本身不能借用它的强度。
#[must_use]
pub(crate) fn quality_of(record: &ParsedRecord) -> QualityState {
    match (record.quality.state, record.quality.partial) {
        (QualityState::Verified, true) => QualityState::Inferred,
        (QualityState::Verified, false) => QualityState::Observed,
        (QualityState::Observed, true) => QualityState::Inferred,
        (state, _) => state,
    }
}

fn provenance_of(record: &ParsedRecord, ctx: &JfrContext, location: DataLocation) -> Provenance {
    let mut metadata = SourceMetadata::new(SourceKind::Jfr, ctx.asset_uri.clone())
        .with_id(ctx.source_id)
        .with_parser_version(record.source.parser_version.clone())
        .with_quality(quality_of(record));
    // 格式版本是 JFR 文件自带的 major/minor，对应「产出方」而非「解析器」
    if let Some(version) = record
        .source
        .format_version
        .as_deref()
        .filter(|text| !text.trim().is_empty())
    {
        metadata = metadata.with_producer_version(version);
    }
    let mut provenance = Provenance::captured(metadata, location);
    provenance.note = Some(record.source.producer.provenance_note());
    provenance
}

/// 主体实体：优先线程，其次类。取不到就给 `None`（§8 的「无主体必须为 None」）。
fn subject_of(record: &ParsedRecord, ctx: &JfrContext) -> Option<EntityRef> {
    let scope = format!("jfr:{}", ctx.asset_uri);
    if let Some(id) = field_of(record, &["thread_id", "threadId", "thread_java_id"])
        .and_then(|text| text.parse::<i64>().ok())
    {
        let mut reference = EntityRef::new(EntityType::Thread, format!("jfr-java-thread:{id}"))?;
        reference.scope = Some(scope);
        if let Some(jvm) = ctx.jvm_instance_id {
            reference.scope = Some(format!("jvm:{jvm}"));
        }
        return Some(reference);
    }
    let class = field_of(record, &["class", "objectClass", "newClass"])?;
    let mut reference = EntityRef::new(EntityType::Class, class.to_string())?;
    reference.scope = Some(scope);
    Some(reference)
}

/// 线程引用：JFR 只给 javaThreadId，因此身份必须带 Recording 作用域。
///
/// §18.1-6 的硬约束是「Thread ID 会被复用，必须与生命周期同现」，而
/// [`ThreadReference::identity_is_stable`] 正是那条约束的机器判据。JFR 事件体里
/// 没有线程起止时间，能给的生命周期就是本次 Recording —— JVM 的 javaThreadId 在
/// 一个 JVM 生命周期内单调分配、不回收，跨 JVM 重启才会重置，而 Recording 恰以
/// JVM 运行为界。因此作用域限定后的身份是稳定引用，不是拿复用号冒充永久 ID。
fn thread_reference_of(record: &ParsedRecord, ctx: &JfrContext) -> Option<ThreadReference> {
    let id = field_of(record, &["thread_id", "threadId", "thread_java_id"])
        .and_then(|text| text.parse::<u64>().ok())?;
    Some(ThreadReference {
        jvm_thread_identity: Some(format!("jfr-java-thread:{}:{id}", ctx.recording_id)),
        os_thread_identity: None,
        thread_name: field_of(record, &["thread_name", "threadName"]).map(str::to_string),
        thread_id: Some(id),
        thread_lifecycle: Some(format!("recording:{}", ctx.recording_id)),
        thread_type: None,
    })
}

/// 样本权重：有字段用字段，没有就按「一次命中」计权并写明不确定性。
///
/// P4 起 `Sample` 的**构造**收敛到 [`super::profile::sample_from_parts`]，但
/// **权重语义**仍各自一份：JFR 给的是 `duration` 字段（tick 换算），
/// collapsed 给的是尾列整数 + 调用方声明的单位，两者没有共同的输入形态，
/// 强行合并只会造出一个参数爆炸的函数。
fn sample_weight(record: &ParsedRecord, name: &str, cpu: bool) -> SampleWeight {
    use jpa_domain::profile::{WeightSemantics as S, WeightUnit as U};
    let allocation_bytes = ["allocationSize", "allocation_size", "weight", "size"];
    if !cpu {
        for key in allocation_bytes {
            if let Some(value) = record
                .payload
                .field(key)
                .and_then(|text| text.parse::<f64>().ok())
            {
                if value > 0.0 {
                    return SampleWeight::raw(value, U::Byte, S::AllocationBytesEstimate);
                }
            }
        }
    }
    if let Some(nanos) = payload_duration(record)
        .map(|value| value.as_nanos())
        .filter(|value| *value > 0)
    {
        let semantics = if cpu {
            S::CpuTimeEstimate
        } else {
            S::WallTimeEstimate
        };
        let mut weight = SampleWeight::raw(nanos as f64, U::Nanosecond, semantics);
        weight.uncertainty = Some(format!(
            "{name} 的 duration 字段由 JFR chunk 头给出的 tick 差换算，非采样器自报权重"
        ));
        return weight;
    }
    let mut weight = SampleWeight::raw(1.0, U::Count, S::SampleCount);
    weight.uncertainty = Some(format!(
        "{name} 未自带权重字段，按一次命中计权 1；换算 CPU 时间需要采样周期，本层不猜"
    ));
    weight
}

/// `JFR_UNSUPPORTED_EVENT_TYPE` 记录 → 显式 Unsupported（解析器已给了原因与条数）。
fn unsupported_record(record: &ParsedRecord) -> UnsupportedRecord {
    let category = record
        .payload
        .field("unsupported_kind")
        .unwrap_or("unknown")
        .to_string();
    let reason = record
        .payload
        .field("reason")
        .unwrap_or("解析器未给出原因")
        .to_string();
    let count = record
        .payload
        .field("count")
        .and_then(|text| text.parse::<u64>().ok())
        .unwrap_or(1);
    let name = record
        .payload
        .field("type_name")
        .map(str::to_string)
        .or_else(|| {
            record
                .payload
                .field("type_id")
                .map(|id| format!("type#{id}"))
        })
        .unwrap_or_else(|| record.record_type.clone());
    UnsupportedRecord {
        record_id: record.record_id.clone(),
        event_name: name,
        category,
        reason,
        count,
        location: location_of(record),
        issue: QualityIssue::UnsupportedEvent,
        detector: DETECTOR,
        code: UNSUPPORTED_CODE,
        mapping_version: MAPPING_VERSION,
    }
}

fn unsupported(
    record: &ParsedRecord,
    category: &str,
    reason: String,
    count: u64,
) -> UnsupportedRecord {
    UnsupportedRecord {
        record_id: record.record_id.clone(),
        event_name: event_name_of(record),
        category: category.to_string(),
        reason,
        count,
        location: location_of(record),
        issue: QualityIssue::UnsupportedEvent,
        detector: DETECTOR,
        code: UNSUPPORTED_CODE,
        mapping_version: MAPPING_VERSION,
    }
}

fn event_name_of(record: &ParsedRecord) -> String {
    match &record.payload {
        ParsedPayload::JvmEvent(payload) => payload.event_name.clone(),
        other => format!("<{}>", payload_kind(other)),
    }
}

fn payload_kind(payload: &ParsedPayload) -> &'static str {
    match payload {
        ParsedPayload::JvmEvent(_) => "JvmEvent",
        ParsedPayload::ThreadSnapshot(_) => "ThreadSnapshot",
        ParsedPayload::TraceSpan(_) => "TraceSpan",
        ParsedPayload::HeapRecord(_) => "HeapRecord",
        ParsedPayload::ProfileSample(_) => "ProfileSample",
        ParsedPayload::Metric(_) => "Metric",
        ParsedPayload::Log(_) => "Log",
        ParsedPayload::Unknown(_) => "Unknown",
    }
}

/// 记录的稳定身份串（同一份数据重导后派生出同一个 ID）。
pub(crate) fn identity_seed(record: &ParsedRecord) -> String {
    match (record.source.file_id.as_deref(), record.source.byte_offset) {
        (Some(file), Some(offset)) => format!("{file}:{offset}:{}", record.record_id),
        _ => record.record_id.clone(),
    }
}

/// 由文本派生 RFC 4122 v4 形态的 UUID。
///
/// 不用 `Uuid::new_v4()`：随机值会让同一份数据重导后身份漂移，幂等重导入
/// （WP-P2-010 §13.3）立刻失效。这里取 sha256 前 16 字节并置版本/变体位，
/// 因此 `is_v7()` 为 `false` 是**有意**的——它不是时间生成，而是内容派生。
pub(crate) fn derived_uuid(salt: &str, seed: &str) -> jpa_kernel::Uuid {
    let digest = Sha256::digest(format!("{salt}\u{1}{seed}").as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    jpa_kernel::Uuid::from_bytes(bytes)
}
