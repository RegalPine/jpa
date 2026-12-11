//! GC Log 记录的规范化映射（WP-P3-007，计划 §9「GC 周期 / Pause / Heap
//! Before-After / Collector 归一化」）。
//!
//! # 与 [`super::jfr`] 的关系
//!
//! 同一件事（IR 记录 → 领域对象）的两个来源，各自一份分类表。合并成一张表会把
//! 判断写成 `if source == …` 的迷宫，而两个来源**根本没有相同的字段**：JFR 给
//! 常量池引用与结构化 record，GC Log 给装饰器 + `10M->2M(192M)` 三段式。真正
//! 必须共用的是落库形态（[`UnsupportedRecord`]）与三条纪律：
//!
//! 1. 未命中显式表态并进 `data_quality`，不许静默丢；
//! 2. 单位缺失时保留原单位并报未知，**禁止猜**（JPA-07-004 §14.3）；
//! 3. 不臆造身份（`jvm_instance_id` 给不到就是 `None`）。
//!
//! # 四类输出的落位（计划 §9 原文顺序）
//!
//! | GC Log 记录类型 | 领域落位 | 归一化字段 |
//! |---|---|---|
//! | `GC_EVENT` | [`UnifiedEvent`] + `EventCategory::GcEvent` | `gc_kind=CYCLE`、`cycle_type`、`collector`、堆字节三元组 |
//! | `GC_PAUSE` | `EventCategory::GcEvent` | `gc_kind=PAUSE`、`pause_type`、`duration_ns` |
//! | `GC_PHASE` / `CONCURRENT_PHASE` | `EventCategory::GcEvent` | `gc_kind=PHASE`/`CONCURRENT_PHASE`、`execution_mode` |
//! | `HEAP_USAGE_SNAPSHOT` / `GENERATION_USAGE` / `METASPACE_USAGE` | `EventCategory::JvmEvent` | `heap_*_bytes`、`measurement_semantics` |
//! | `SAFEPOINT` | `EventCategory::SafepointEvent` | `safepoint_op`、`safepoint_total_ns` |
//! | `GC_DIAGNOSTIC_METADATA` | `EventCategory::JvmEvent` | `jdk_version`、`collector_raw`（GC 配置声明，不是回收动作） |
//! | `UNPARSED_LINE` | **不规范化**（返回 `None`） | 见下 |
//!
//! `UNPARSED_LINE` 不在本层表态是有意而非遗漏：那些行的质量记录已由解析器 issue
//! 落成 `data_quality`（WP-P3-006，逐行一条同码 WARNING）。本层若再写一行，同一
//! 条原文会被计两次，而「未解析行数」正是要与外部文本口径对账的数字（见
//! `data-format/tests/fixtures_real.rs` 的 `gc_log_text_metrics`），双计会直接
//! 破坏对账。
//!
//! # 为什么堆使用量落 `JvmEvent` 而不是 `GcEvent`
//!
//! `EventCategory` 没有内存类（JPA-02-012 §8.8 十类里没有 MEMORY）。把
//! `heap.before` 这类指标行塞进 `GcEvent` 会让「GC 次数」这个被 GD 样本
//! `expected.yaml` 直接对账的计数凭空膨胀（一次 GC 会带出 2~3 条使用量行）。
//! 落 `JvmEvent` 的含义是「JVM 在某一时刻的自身观测」，与 GC 周期的「一次回收
//! 动作」在语义上确实不同；两者靠记录自带的 `gc_id` 属性关联。
//!
//! # 单位：只换算 JVM 自己写了单位的数字
//!
//! 解析器交来的堆字段是 `{prefix}_before` / `{prefix}_after` /
//! `{prefix}_capacity` 三条数值原文 + 同名 `_unit` 标签（
//! `parser-gc-log/src/normalizer.rs` 的 `push_usage_fields`）。本层按标签换算：
//! `bytes` / `KiB` / `MiB` / `GiB` 乘系数；`regions`（G1 的区域计数，根本不是
//! 字节）与 `UNKNOWN`（原文没给单位）**不换算也不填 0**，只保留原值与原单位标签。
//! 换算结果一律带 `bytes` 单位标签，以满足 `JPA-09-003` §24.10 第 1 条
//! 「禁止无语义裸整数」。

use jpa_data_format::{gc_record_type, ParsedPayload, ParsedRecord};
use jpa_domain::event::{DataSourceRef, EventPayload, TraceableRef, UnifiedEvent};
use jpa_domain::quality::QualityIssue;
use jpa_domain::temporal::{EventTimeline, TimeOriginKind};
use jpa_kernel::{
    DataLocation, DataSourceId, Provenance, QualityState, SourceKind, SourceMetadata, WorkspaceId,
};

use super::jfr::{
    derived_uuid, event_time_of, identity_seed, location_of, payload_duration, quality_of,
    unknown_timestamp, NORMALIZED_KEY,
};
use super::UnsupportedRecord;

/// 内容派生的命名空间盐：与 JFR 侧不同名，避免同一 seed 撞出同一 UUID。
const SALT_EVENT: &str = "jpa:gc-log:event";

/// 本层映射版本（写进 `event_record.transformation_version`）。
pub const MAPPING_VERSION: &str = "gc-log-normalize/1";

/// 本层分类表在审计里的身份（写进 `data_quality.detection_method`）。
pub const DETECTOR: &str = "WP-P3-007 entity_store::gc_log 归一化";

/// 未规范化行写进 `data_quality` 的 code。
///
/// 与 JFR 的 `JFR_EVENT_NOT_NORMALIZED` 刻意不同：一份 GC 日志「解出来了但没
/// 归类」与一份 JFR「解出来了但没归类」是两个互不相干的覆盖率缺口，共用一个
/// code 会让按 code 统计的验收口径把两者加成一个数。
pub const UNSUPPORTED_CODE: &str = "GC_RECORD_NOT_NORMALIZED";

/// GC 周期的归一化档位（JPA-02-005 §19.2 `GcCycleType`）。
pub mod cycle_type {
    /// 年轻代回收（`Pause Young`、传统 `[GC `）
    pub const YOUNG: &str = "YOUNG";
    /// 老年代回收
    pub const OLD: &str = "OLD";
    /// 混合回收（G1 Mixed、Shenandoah Mixed Mark Cycle）
    pub const MIXED: &str = "MIXED";
    /// 整堆回收（`Pause Full`、传统 `[Full GC`）
    pub const FULL: &str = "FULL";
    /// 并发回收周期（ZGC `Garbage Collection`、Shenandoah `Concurrent Mark Cycle`）
    pub const CONCURRENT: &str = "CONCURRENT";
    /// 元数据回收
    pub const METADATA: &str = "METADATA";
    /// JVM 自己的措辞不在已知档位里——显式未知，不并入他类
    pub const UNKNOWN: &str = "UNKNOWN";
    /// 全部取值。
    pub const ALL: [&str; 7] = [YOUNG, OLD, MIXED, FULL, CONCURRENT, METADATA, UNKNOWN];
}

/// 停顿类型（JPA-02-005 §6.3 的建议分类，原文照录）。
pub mod pause_type {
    /// 初始标记停顿
    pub const INITIAL_MARK: &str = "INITIAL_MARK_PAUSE";
    /// 重新标记停顿
    pub const REMARK: &str = "REMARK_PAUSE";
    ///  evacuation / 年轻代搬移停顿
    pub const EVACUATION: &str = "EVACUATION_PAUSE";
    /// 整堆停顿
    pub const FULL_GC: &str = "FULL_GC_PAUSE";
    /// 最终标记停顿
    pub const FINAL_MARK: &str = "FINAL_MARK_PAUSE";
    /// 已知但不属于以上任何一类
    pub const OTHER: &str = "OTHER_GC_PAUSE";
    /// 原文没有可判定的措辞
    pub const UNKNOWN: &str = "UNKNOWN_PAUSE";
    /// 全部取值。
    pub const ALL: [&str; 7] = [
        INITIAL_MARK,
        REMARK,
        EVACUATION,
        FULL_GC,
        FINAL_MARK,
        OTHER,
        UNKNOWN,
    ];
}

/// 阶段的执行方式（JPA-02-005 §19.4 `GcExecutionMode`，五档全录）。
///
/// 本层只可能产出 `STOP_THE_WORLD` / `CONCURRENT` / `UNKNOWN` 三档：GC 日志的
/// 措辞区分不出「串行后台」与「并行后台」（那是收集器线程内部安排，JVM 没写）。
/// 两个空档**留在枚举里而不是删掉**——删了就等于用本层的观测能力重定义本体，
/// 而别的来源（JFR 的 `jdk.GCPhaseParallel`）是能填上它们的。
pub mod execution_mode {
    /// 停顿期应用线程被挂起
    pub const STOP_THE_WORLD: &str = "STOP_THE_WORLD";
    /// 与应用线程并发
    pub const CONCURRENT: &str = "CONCURRENT";
    /// 后台串行执行（本层不产出，GC 日志无可判定的措辞）
    pub const SERIAL_BACKGROUND: &str = "SERIAL_BACKGROUND";
    /// 后台并行执行（本层不产出，同上）
    pub const PARALLEL_BACKGROUND: &str = "PARALLEL_BACKGROUND";
    /// 执行方式无法从原文判定
    pub const UNKNOWN: &str = "UNKNOWN";
    /// 全部取值。
    pub const ALL: [&str; 5] = [
        STOP_THE_WORLD,
        CONCURRENT,
        SERIAL_BACKGROUND,
        PARALLEL_BACKGROUND,
        UNKNOWN,
    ];
}

/// 回收量的度量语义（JPA-02-005 §19.6 `ReclamationSemantics`）。
///
/// GC 日志的 before/after 是**收集器自己打印**的数字，不是我们去读堆算出来的，
/// 因此落 `COLLECTOR_REPORTED`。这一标注决定了下游能不能拿它当观测真值——
/// 收集器虚报（如 ZGC 的容量口径）时，责任在来源而不是分析层。
pub mod measurement {
    /// 收集器自报
    pub const COLLECTOR_REPORTED: &str = "COLLECTOR_REPORTED";
    /// 由堆快照差分得到（本层不产出）
    pub const OBSERVED_HEAP_DELTA: &str = "OBSERVED_HEAP_DELTA";
    /// 估算值（本层不产出）
    pub const ESTIMATED: &str = "ESTIMATED";
}

/// 一次 GC Log 规范化所需的上下文。
#[derive(Debug, Clone)]
pub struct GcLogContext {
    /// 工作区
    pub workspace_id: WorkspaceId,
    /// 数据源身份
    pub source_id: DataSourceId,
    /// 原始载体的定位 URI（追溯用）
    pub asset_uri: String,
    /// 归属的 JVM 实例；数据集层未确认时保持 `None`
    pub jvm_instance_id: Option<jpa_kernel::JvmInstanceId>,
}

impl GcLogContext {
    /// 构造上下文（无 JVM 实例归属）。
    #[must_use]
    pub fn new(
        workspace_id: WorkspaceId,
        source_id: DataSourceId,
        asset_uri: impl Into<String>,
    ) -> Self {
        Self {
            workspace_id,
            source_id,
            asset_uri: asset_uri.into(),
            jvm_instance_id: None,
        }
    }

    /// 补上 JVM 实例归属。
    #[must_use]
    pub fn with_jvm(mut self, jvm_instance_id: jpa_kernel::JvmInstanceId) -> Self {
        self.jvm_instance_id = Some(jvm_instance_id);
        self
    }

    /// 以一次导入的资产身份构造上下文。
    ///
    /// 与 JFR 侧同理：不拿文件路径派生身份，因为资产可能被改名后重新登记。
    /// GC Log 没有 Recording 概念（一次日志文件就是一次运行的全部记录），
    /// 所以这里不需要 `recording_id`——伪造一个反而是无来源的身份。
    #[must_use]
    pub fn for_asset(
        workspace_id: WorkspaceId,
        source_id: DataSourceId,
        asset_uri: impl Into<String>,
    ) -> Self {
        Self::new(workspace_id, source_id, asset_uri)
    }
}

/// 一条 GC Log IR 记录的规范化结果。
///
/// 尺寸说明：`UnifiedEvent` 本身带属性向量，最大变体明显大于另一个变体，这里
/// **两个变体都不装箱**——与同层的 `NormalizedJfr` 保持同一形态（那侧也不装箱）。装箱
/// 事件体只会把一次内存分配塞进每一条记录的主路径，而调用方 `import_pipeline` 拿到
/// 它后马上序列化落库并丢弃，装箱只会多一层解引用而无收益。
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum NormalizedGc {
    /// 落 `event_record` 的统一事件
    Event(UnifiedEvent),
    /// 落 `data_quality` 的显式不支持记录
    Unsupported(UnsupportedRecord),
}

/// 规范化一条 GC Log IR 记录。
///
/// 返回 `None` 的两种情况都必须可解释：
/// 1. 该记录不是 GC Log 产出的（其它载体的行）；
/// 2. 它是 `UNPARSED_LINE`——质量行已由解析器落库，本层重复表态会造成双计
///    （模块头有完整理由）。
#[must_use]
pub fn normalize(record: &ParsedRecord, ctx: &GcLogContext) -> Option<NormalizedGc> {
    let expects = payload_contract(record.record_type.as_str())?;
    let actual = payload_kind(&record.payload);
    if expects != actual {
        // 记录类型说它是一轮 GC，载荷却不是事件体：这不是「归不了类」而是
        // 「上游与下游对同一行的形态理解不一致」，必须落质量行而不是拼一个
        // 缺字段的事件（那会把一个假事件送进时间线）。
        return Some(NormalizedGc::Unsupported(unsupported(
            record,
            "payload-mismatch",
            format!(
                "{} 记录的载荷不是 {expects}（实际 {actual}），无法取字段",
                record.record_type
            ),
        )));
    }
    Some(NormalizedGc::Event(normalized_event(record, ctx)))
}

/// 每种记录类型要求的载荷变体名；`None` 表示不归本层管。
///
/// `UNPARSED_LINE` 故意返回 `None`：它的质量行已由解析器落库（模块头有理由）。
#[must_use]
fn payload_contract(record_type: &str) -> Option<&'static str> {
    Some(match record_type {
        gc_record_type::GC_EVENT
        | gc_record_type::GC_PAUSE
        | gc_record_type::GC_PHASE
        | gc_record_type::CONCURRENT_PHASE
        | gc_record_type::SAFEPOINT
        | gc_record_type::GC_DIAGNOSTIC_METADATA => "JvmEvent",
        gc_record_type::HEAP_USAGE_SNAPSHOT
        | gc_record_type::GENERATION_USAGE
        | gc_record_type::METASPACE_USAGE => "Metric",
        _ => return None,
    })
}

/// 载荷变体名（与 [`payload_contract`] 的字符串同一口径）。
#[must_use]
fn payload_kind(payload: &ParsedPayload) -> &'static str {
    match payload {
        ParsedPayload::JvmEvent(_) => "JvmEvent",
        ParsedPayload::Metric(_) => "Metric",
        ParsedPayload::ThreadSnapshot(_) => "ThreadSnapshot",
        ParsedPayload::TraceSpan(_) => "TraceSpan",
        ParsedPayload::HeapRecord(_) => "HeapRecord",
        ParsedPayload::ProfileSample(_) => "ProfileSample",
        ParsedPayload::Log(_) => "Log",
        ParsedPayload::Unknown(_) => "Unknown",
    }
}

/// 计划 §9 点名的四类归一化清单（供验收断言「每类都有落位」逐条覆盖）。
#[must_use]
pub const fn planned_gc_categories() -> [(&'static str, &'static str); 4] {
    [
        ("GC 周期", "GC_EVENT → GC_EVENT/gc_kind=CYCLE"),
        ("Pause", "GC_PAUSE → GC_EVENT/gc_kind=PAUSE"),
        ("Heap Before-After", "heap_*_bytes（带 bytes 单位）"),
        (
            "Collector",
            "collector 属性 + gc,init 的 GC_DIAGNOSTIC_METADATA",
        ),
    ]
}

/// 从已落库的 `event_record` 行取回规范化的 GC 事件。
///
/// 与 `jfr::stored_event` 共用 [`NORMALIZED_KEY`]：读侧只需要一个键名，来源
/// 差异已经由 `event_type` 表达。两处各起一个键名会让查询层写两遍取回逻辑。
#[must_use]
pub fn stored_event(row: &jpa_storage::EntityRow) -> Option<UnifiedEvent> {
    row.extension(NORMALIZED_KEY)
        .and_then(|value| serde_json::from_value(value).ok())
}

/// 事件 ID：内容派生，保证幂等重导入（同一份日志重导落同一行而不是翻倍）。
#[must_use]
pub fn derived_event_id(record: &ParsedRecord) -> jpa_kernel::EventId {
    jpa_kernel::EventId::from_uuid(derived_uuid(SALT_EVENT, &identity_seed(record)))
}

// --------------------------------------------------------------------------------------
// 内部：事件构造
// --------------------------------------------------------------------------------------

/// 记录 → [`UnifiedEvent`]（十类 GC Log 记录共用一条构造路径）。
fn normalized_event(record: &ParsedRecord, ctx: &GcLogContext) -> UnifiedEvent {
    let location = location_of(record);
    let (attributes, unknown_keys) = gc_attributes(record);
    let event_time = event_time_of(record);
    UnifiedEvent {
        event_id: derived_event_id(record),
        event_type: category_of(record),
        event_name: Some(event_name_of(record)),
        source: DataSourceRef {
            source_id: ctx.source_id,
            kind: SourceKind::GcLog,
            fixture: record.source.file_id.clone(),
            collection_session: None,
        },
        timestamp: EventTimeline::event_only(event_time.clone().unwrap_or_else(unknown_timestamp)),
        time_origin: if event_time.is_some() {
            TimeOriginKind::OriginalEventTime
        } else {
            TimeOriginKind::Unknown
        },
        subject: None,
        jvm_instance_id: ctx.jvm_instance_id,
        payload: EventPayload {
            attributes,
            unknown_keys,
            summary: summary_of(record),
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

/// 记录类型 → 领域事件类别（模块头表格的代码形态，唯一一份）。
#[must_use]
pub fn category_of(record: &ParsedRecord) -> jpa_domain::event::EventCategory {
    use jpa_domain::event::EventCategory as C;
    match record.record_type.as_str() {
        gc_record_type::SAFEPOINT => C::SafepointEvent,
        gc_record_type::HEAP_USAGE_SNAPSHOT
        | gc_record_type::GENERATION_USAGE
        | gc_record_type::METASPACE_USAGE
        | gc_record_type::GC_DIAGNOSTIC_METADATA => C::JvmEvent,
        _ => C::GcEvent,
    }
}

/// 事件名：优先载荷里的动作原文，保留 JVM 自己的措辞（不翻译成中文也不改名）。
fn event_name_of(record: &ParsedRecord) -> String {
    match &record.payload {
        ParsedPayload::JvmEvent(event) if !event.event_name.is_empty() => event.event_name.clone(),
        ParsedPayload::Metric(metric) => metric.name.clone(),
        _ => record.record_type.clone(),
    }
}

/// 人类可读摘要（报告用，不作为计算输入）。
fn summary_of(record: &ParsedRecord) -> Option<String> {
    let action = record
        .payload
        .field("action")
        .filter(|text| !text.is_empty())?;
    let cause = record.payload.field("cause").unwrap_or("");
    let gc_id = record.payload.field("gc_id").unwrap_or("");
    Some(if cause.is_empty() {
        format!("GC({gc_id}) {action}")
    } else {
        format!("GC({gc_id}) {action} ({cause})")
    })
}

fn provenance_of(record: &ParsedRecord, ctx: &GcLogContext, location: DataLocation) -> Provenance {
    let mut metadata = SourceMetadata::new(SourceKind::GcLog, ctx.asset_uri.clone())
        .with_id(ctx.source_id)
        .with_parser_version(record.source.parser_version.clone())
        .with_quality(quality_of(record));
    // GC Log 的 `format_version` 是解析器给出的「代际-jdk」串（如
    // `UNIFIED-jdk-21`），它描述的是**日志格式来源**，与解析器版本不是一件事。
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

/// GC Log 字段 → 带类型与单位的载荷属性。
///
/// 与 JFR 侧的 `typed_attributes` 分写而不是复用，原因有二：
///
/// 1. 堆字段的单位**不在字段名里而在配套的 `*_unit` 字段里**（`heap_before=10`
///    的单位是 `heap_before_unit=MiB`），JFR 的 `unit_for(key)` 后缀表认不出
///    这类动态单位，硬套会造出无单位裸整数——直接违反 §24.10 第 1 条；
/// 2. GC Log 的数值原文可能是小数（`0.256`）也可能是区域计数，判型口径与 JFR
///    常量池引用（`ref(t,k)`）毫无重叠，共用一张表只会让两边的规则互相绕。
fn gc_attributes(
    record: &ParsedRecord,
) -> (
    Vec<(String, jpa_domain::event::AttributeValue)>,
    Vec<String>,
) {
    use jpa_domain::event::AttributeValue as V;
    let mut attributes: Vec<(String, V)> = Vec::new();
    let mut unknown = Vec::new();
    let push = |attributes: &mut Vec<(String, V)>, key: &str, raw: &str| {
        let value = match raw.parse::<i64>() {
            Ok(number) => V::Integer {
                value: number,
                unit: gc_unit_for(key, None).unwrap_or("none").to_string(),
            },
            Err(_) => match raw.parse::<f64>() {
                Ok(number) => V::Float {
                    value: number,
                    unit: gc_unit_for(key, None).unwrap_or("none").to_string(),
                },
                Err(_) => match raw {
                    "true" => V::Boolean(true),
                    "false" => V::Boolean(false),
                    other => V::Text(other.to_string()),
                },
            },
        };
        attributes.push((key.to_string(), value));
    };

    match &record.payload {
        ParsedPayload::JvmEvent(event) => {
            // 使用量的「值 + 单位」必须成对读取，故值处直接合并，单位处跳过。
            for (key, raw) in &event.fields {
                if let Some(prefix) = usage_value_prefix(key) {
                    push_usage_pair(&mut attributes, &event.fields, prefix);
                    continue;
                }
                if key.ends_with("_unit") {
                    continue; // 已在 `_before`/`_after`/`_capacity` 里合并
                }
                push(&mut attributes, key, raw);
            }
            if let Some(nanos) = payload_duration(record)
                .map(|value| value.as_nanos())
                .filter(|value| *value >= 0)
            {
                attributes.push((
                    "duration_ns".to_string(),
                    V::Duration {
                        nanos,
                        unit: "ns".to_string(),
                    },
                ));
            }
            for extra in derived_labels(record) {
                attributes.push(extra);
            }
        }
        ParsedPayload::Metric(metric) => {
            let unit = metric.unit.clone().unwrap_or_else(|| "UNKNOWN".to_string());
            let numeric = metric
                .value
                .parse::<i64>()
                .map(|value| V::Integer {
                    value,
                    unit: unit.clone(),
                })
                .or_else(|_| {
                    metric.value.parse::<f64>().map(|value| V::Float {
                        value,
                        unit: unit.clone(),
                    })
                })
                .unwrap_or_else(|_| V::Text(metric.value.clone()));
            attributes.push(("metric_name".to_string(), V::Text(metric.name.clone())));
            attributes.push(("metric_value".to_string(), numeric));
            attributes.push(("metric_unit".to_string(), V::Text(unit)));
            if let Some(bytes) = size_to_bytes(&metric.value, metric.unit.as_deref()) {
                attributes.push((
                    "metric_bytes".to_string(),
                    V::Integer {
                        value: bytes as i64,
                        unit: "bytes".to_string(),
                    },
                ));
            }
            attributes.push((
                "measurement_semantics".to_string(),
                V::Text(measurement::COLLECTOR_REPORTED.to_string()),
            ));
            if let Some(gc_id) = record.payload.field("gc_id") {
                attributes.push(("gc_id".to_string(), V::Text(gc_id.to_string())));
            }
        }
        _ => {
            unknown.push(record.record_type.clone());
        }
    }
    (attributes, unknown)
}

/// 该键是不是「使用量数值」槽位（返回归属前缀，如 `heap`）。
fn usage_value_prefix(key: &str) -> Option<&str> {
    for slot in ["_before", "_after", "_capacity"] {
        if let Some(prefix) = key.strip_suffix(slot) {
            if !prefix.is_empty() && !prefix.ends_with('_') {
                return Some(prefix);
            }
        }
    }
    None
}

/// 把 `{prefix}_before|after|capacity` 与它们的 `_unit` 合成带单位的属性 + 字节换算。
fn push_usage_pair(
    attributes: &mut Vec<(String, jpa_domain::event::AttributeValue)>,
    fields: &[(String, String)],
    prefix: &str,
) {
    use jpa_domain::event::AttributeValue as V;
    let lookup = |slot: &str| {
        fields
            .iter()
            .find(|(key, _)| key == slot)
            .map(|(_, value)| value.clone())
    };
    for slot in ["before", "after", "capacity"] {
        let Some(value) = lookup(&format!("{prefix}_{slot}")) else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        let unit = lookup(&format!("{prefix}_{slot}_unit"))
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| "UNKNOWN".to_string());
        let numeric = value
            .parse::<i64>()
            .map(|number| V::Integer {
                value: number,
                unit: unit.clone(),
            })
            .or_else(|_| {
                value.parse::<f64>().map(|number| V::Float {
                    value: number,
                    unit: unit.clone(),
                })
            })
            .unwrap_or_else(|_| V::Text(value.clone()));
        attributes.push((format!("{prefix}_{slot}"), numeric));
        attributes.push((format!("{prefix}_{slot}_unit"), V::Text(unit.clone())));
        // `regions` / `UNKNOWN` 换不出字节：这里省略属性而不是填 0，
        // 「没有字节口径」与「占用 0 字节」是两件事（§14.3）。
        if let Some(bytes) = size_to_bytes(&value, Some(&unit)) {
            attributes.push((
                format!("{prefix}_{slot}_bytes"),
                V::Integer {
                    value: bytes as i64,
                    unit: "bytes".to_string(),
                },
            ));
        }
    }
    // 回收量：只有 before/after 都能换算成字节时才有意义
    if let (Some(before), Some(after)) = (
        lookup(&format!("{prefix}_before")).and_then(|value| {
            let unit = lookup(&format!("{prefix}_before_unit"))?;
            size_to_bytes(&value, Some(&unit))
        }),
        lookup(&format!("{prefix}_after")).and_then(|value| {
            let unit = lookup(&format!("{prefix}_after_unit"))?;
            size_to_bytes(&value, Some(&unit))
        }),
    ) {
        let reclaimed = before.saturating_sub(after);
        attributes.push((
            format!("{prefix}_reclaimed_bytes"),
            V::Integer {
                value: reclaimed as i64,
                unit: "bytes".to_string(),
            },
        ));
        attributes.push((
            "measurement_semantics".to_string(),
            V::Text(measurement::COLLECTOR_REPORTED.to_string()),
        ));
    }
}

/// 派生语义标签：`gc_kind` / `cycle_type` / `pause_type` / `execution_mode`。
fn derived_labels(record: &ParsedRecord) -> Vec<(String, jpa_domain::event::AttributeValue)> {
    use jpa_domain::event::AttributeValue as V;
    let action = record
        .payload
        .field("action")
        .filter(|text| !text.is_empty())
        .or_else(|| record.payload.field("pause"))
        .unwrap_or("");
    let mut out = Vec::new();
    let kind = match record.record_type.as_str() {
        gc_record_type::GC_EVENT => "CYCLE",
        gc_record_type::GC_PAUSE => "PAUSE",
        gc_record_type::GC_PHASE => "PHASE",
        gc_record_type::CONCURRENT_PHASE => "CONCURRENT_PHASE",
        gc_record_type::SAFEPOINT => "SAFEPOINT",
        _ => "METADATA",
    };
    out.push(("gc_kind".to_string(), V::Text(kind.to_string())));
    // 传统格式的记录没有 `action`，只有 `pause`（`GC` / `Full GC`）与
    // `format=LEGACY`；cycle_type 仍要从 JVM 写出的那两个字判定。
    if matches!(
        record.record_type.as_str(),
        gc_record_type::GC_EVENT | gc_record_type::GC_PAUSE
    ) {
        out.push((
            "cycle_type".to_string(),
            V::Text(
                cycle_type_of(action, record.payload.field("pause_level").unwrap_or(""))
                    .to_string(),
            ),
        ));
    }
    if matches!(
        record.record_type.as_str(),
        gc_record_type::GC_PAUSE | gc_record_type::GC_PHASE
    ) {
        out.push((
            "pause_type".to_string(),
            V::Text(pause_type_of(action).to_string()),
        ));
    }
    // 停顿来源（`CYCLE` = 一次真停顿；`PHASE` = 一个带实测时长的阶段）。
    // 没有这个标签，一轮 G1 Young 会交 1 条周期停顿 + 5 条阶段停顿，
    // 「停顿次数」这种对账数字会直接胖 6 倍。
    if let Some(source) = record.payload.field("pause_source") {
        out.push(("pause_source".to_string(), V::Text(source.to_string())));
    }
    if matches!(
        record.record_type.as_str(),
        gc_record_type::GC_PHASE | gc_record_type::CONCURRENT_PHASE | gc_record_type::GC_PAUSE
    ) {
        out.push((
            "execution_mode".to_string(),
            V::Text(execution_mode_of(record).to_string()),
        ));
    }
    out
}

/// 周期档位：只看 JVM 自己写出的动作名与停顿档位。
///
/// 三个必须同时看的原因（都是实测结果）：
///
/// - **Mixed 不在动作名里**：JDK 21 G1 写 `Pause Young (Mixed)`，解析器把
///   `Pause Young` 当成动作、`Mixed` 当成 `pause_level`（`grammar.rs` 的括号
///   位置规则），只看动作名会把混合回收全数算成年轻代回收；
/// - **但 `pause_level` 必须整词相等**：JDK 21 还有 `Pause Young (Prepare Mixed)`
///   （GD-S04 实测 81 次）。那是 JVM 用来**为下一次混合回收做准备**的年轻代停顿，
///   动作名仍是 `Pause Young`；子串匹配会把它算成混合回收，使本层计数与文本口径
///   对不上（同一份日志里 `Pause Young (Mixed)` 只有 80 次）；
/// - **传统格式行的 `pause` 只有 `GC` / `Full GC` 两种**（`LegacyLine::parse`
///   写死），所以 `== "gc"` 那条分支是「传统 young 侧回收」而不是猜未知措辞；
/// - **Remark / Cleanup 只存在于并发标记周期里**（§6.3 把它们与 Evacuation /
///   Full 并列），JDK 21 G1 又把这几次停顿与 `Concurrent Mark Cycle` 共用同一个
///   GC ID，所以周期合并后的动作名就是 `Pause Remark`——它属于并发周期。
#[must_use]
pub fn cycle_type_of(action: &str, pause_level: &str) -> &'static str {
    let lower = action.to_ascii_lowercase();
    let level = pause_level.trim().to_ascii_lowercase();
    // 档位整词相等才算混合回收：`Prepare Mixed` 是「下一次才是 Mixed」的年轻代停顿
    if level == "mixed" || lower.contains("mixed") {
        return cycle_type::MIXED;
    }
    if lower.contains("pause full") || lower.contains("full gc") {
        return cycle_type::FULL;
    }
    if lower.contains("metadata") {
        return cycle_type::METADATA;
    }
    if lower.contains("pause young") || lower == "gc" {
        return cycle_type::YOUNG;
    }
    if lower.contains("concurrent")
        || lower.contains("garbage collection")
        || lower.contains("remark")
        || lower.contains("cleanup")
        || lower.contains("mark")
    {
        return cycle_type::CONCURRENT;
    }
    if lower.contains("old") || lower.contains("mark sweep") || lower.contains("cms") {
        return cycle_type::OLD;
    }
    cycle_type::UNKNOWN
}

/// 停顿类型（JPA-02-005 §6.3）。
///
/// `OTHER_GC_PAUSE` 与 `UNKNOWN_PAUSE` 的分工按原文有没有措辞来定：**JVM 写了名字
/// 但我们没有对应档位**才是 OTHER（如 G1 的 `Merge Heap Roots:`），**原文根本没有
/// 可判定的动作名**才是 UNKNOWN。两者混用会让「档位不全」与「数据缺失」这两个
/// 完全不同的问题在统计里长得一样。
#[must_use]
pub fn pause_type_of(action: &str) -> &'static str {
    let lower = action.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return pause_type::UNKNOWN;
    }
    if lower.contains("full") {
        return pause_type::FULL_GC;
    }
    if lower.contains("remark") {
        return pause_type::REMARK;
    }
    if lower.contains("final") {
        return pause_type::FINAL_MARK;
    }
    if lower.contains("init mark") || lower.contains("initial") {
        return pause_type::INITIAL_MARK;
    }
    // `Evacuate Collection Set:` / `Pre Evacuate Collection Set:` /
    // `Post Evacuate Collection Set:` 是同一搬移期的三段（词干匹配而不是整词，
    // JVM 在这里用的是动词 evacuate）。
    if lower.contains("young")
        || lower.contains("evacuat")
        || lower.contains("mark start")
        || lower.contains("mark end")
    {
        // ZGC 的 `Pause Mark Start` / `Pause Mark End` / `Pause Reloc Start`
        // 都是搬移期的短暂停，与 G1 Evacuation 同档（§6.3 未单列搬移停顿）。
        return pause_type::EVACUATION;
    }
    if lower.contains("cleanup") {
        return pause_type::FINAL_MARK;
    }
    pause_type::OTHER
}

/// 执行方式：`CONCURRENT_PHASE` 记录天然并发；`GC_PAUSE` 天然 STW；
/// `GC_PHASE` 看原文措辞（`Concurrent …`）判定，判不了就 UNKNOWN。
#[must_use]
pub fn execution_mode_of(record: &ParsedRecord) -> &'static str {
    match record.record_type.as_str() {
        gc_record_type::CONCURRENT_PHASE => execution_mode::CONCURRENT,
        gc_record_type::GC_PAUSE => execution_mode::STOP_THE_WORLD,
        _ => {
            let action = record
                .payload
                .field("action")
                .unwrap_or("")
                .to_ascii_lowercase();
            if action.contains("concurrent") {
                execution_mode::CONCURRENT
            } else if action.starts_with("pause") {
                execution_mode::STOP_THE_WORLD
            } else {
                execution_mode::UNKNOWN
            }
        }
    }
}

/// 字段名 → 单位标签（用于非使用量的普通数值字段）。
///
/// 使用量三件套不走这里——它们的单位在配套字段里。
fn gc_unit_for(key: &str, _hint: Option<&str>) -> Option<&'static str> {
    let lower = key.to_ascii_lowercase();
    if lower.ends_with("_ns") || lower == "duration" || lower.contains("deadline") {
        return Some("ns");
    }
    if lower.ends_with("_ms") {
        return Some("ms");
    }
    if lower.ends_with("_bytes") || lower.ends_with("size") {
        return Some("bytes");
    }
    if lower.ends_with("_lines")
        || lower.ends_with("_count")
        || lower.contains("segments")
        || lower.ends_with("lineno")
    {
        return Some("count");
    }
    if lower.ends_with("_id") || lower.ends_with("_unit") {
        return Some("none");
    }
    None
}

/// 单位标签 → 字节数。
///
/// 表与 `parser-gc-log` 的 `SizeValue::unit_label` 一一对应（六个标签），由
/// `unit_labels_match_the_parser_vocabulary` 用例钉住同步。`regions` 与
/// `UNKNOWN` 明确返回 `None`：G1 的区域数不是字节，猜一个 region size 会把
/// 一次真实回收量写成随机值。
fn size_to_bytes(value: &str, unit: Option<&str>) -> Option<u64> {
    let factor: u64 = match unit? {
        "bytes" => 1,
        "KiB" => 1024,
        "MiB" => 1024 * 1024,
        "GiB" => 1024 * 1024 * 1024,
        "regions" | "UNKNOWN" => return None,
        _ => return None,
    };
    let number: f64 = value.parse().ok()?;
    if !number.is_finite() || number < 0.0 {
        return None;
    }
    Some((number * factor as f64).round() as u64)
}

/// 质量行：载荷形态与记录类型不一致时的显式表态。
fn unsupported(record: &ParsedRecord, category: &str, reason: String) -> UnsupportedRecord {
    UnsupportedRecord {
        record_id: record.record_id.clone(),
        event_name: event_name_of(record),
        category: category.to_string(),
        reason,
        count: 1,
        location: location_of(record),
        issue: QualityIssue::UnsupportedEvent,
        detector: DETECTOR,
        code: UNSUPPORTED_CODE,
        mapping_version: MAPPING_VERSION,
    }
}

/// 便于调用方在 `Verified` 之外不再升级：本层与 JFR 侧同一规则。
#[must_use]
pub fn normalized_is_trusted(record: &ParsedRecord) -> bool {
    record.quality.state == QualityState::Verified && !record.quality.partial
}
