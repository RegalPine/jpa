//! 归一层：OTLP 解码结果 → 统一事件模型记录（WP-P6-009；`JPA-03-009 §18.1` 的
//! `normalizer/trace_normalizer.rs` + `resource/identity.rs` 两段在本 crate 的落点）。
//!
//! 规范依据：`JPA-03-009 §5.4`（Resource 属性不得静默删除）、§6.3～§6.8（Span 语义、
//! Link 不得转父子、缺字段不等于零值）、§12.4（来源自报的丢失数必须保留）、
//! §18.3（两个核心 Trait 的形状）、§14.1 第 8 条（不确定信息不得伪装成确定事实）；
//! `JPA-07-004 §13.2`（七段溯源）、§13.3（不静默丢弃）。
//!
//! ## 三件刻意的设计
//!
//! 1. **一等字段只放「会被查询的」**：`trace_id` / `span_id` / `parent_span_id` /
//!    `name` / `jvm_instance_id` / `kind` / 两个 `*_unix_ns` 是 IR 一等字段，因为
//!    `data-access::import_pipeline` 按它们落 `trace_id` / `span_id` /
//!    `jvm_instance_id` / `event_time` 列（§12.2 的维度过滤）。其余事实
//!    （事件数、链接数、自报丢失数、未知字段数、标识书写风格）全部进
//!    [`field`] 命名空间，经 [`crate::ir::ParsedPayload::fields`] 落
//!    `attributes_json`——**不新开 IR 字段**，否则每条解析记录的结构体尺寸都要
//!    为一种格式付钱（见 `ir_stays_compact_enough_for_batch_moves`）。
//! 2. **私有命名空间是 `jpa.otlp.` 而不是 `otel.`**：OTel 历史语义约定里
//!    `otel.status_code` 一类键是**用户可写**的属性，撞上就会污染属性计数
//!    （census 的 `unknown_field_count` 与 golden 的 `id_style` 全部按属性键算）。
//!    POC-12 自产导出器的私有键也走 `jpa.`（`jpa.thread` / `jpa.tid` /
//!    `jpa.propagation`），同一命名空间内已核实不冲突。
//!    真撞上时**用户数据优先**，冲突记成 issue（[`field`] 末尾的口径说明）。
//! 3. **`JvmInstance` 只给候选，不给结论**：[`instance_candidate`] 只在 Resource
//!    显式带 [`JVM_INSTANCE_KEY`] 时给出标识，否则 `None` + 一句稳定理由。
//!    拿 `service.name` 或主机名硬凑会造出第二个 JVM 实例（`entity_store/jfr.rs`
//!    的头注同一判据），GD-P20 / GD-P25 的
//!    `resource_has_jvm_instance_id == false` 断言的正是「不凑」这件事。
//!
//! ## 两编码的部分成功口径不同（不是遗漏）
//!
//! JSON 臂可以逐条摘掉畸形 Span（键值边界由 JSON 结构给出），protobuf 臂不行——
//! 长度前缀坏了就不知道下一条 Span 从哪开始（`messages::decode_protobuf` 的头注
//! 已写明）。因此 [`crate::json::SpanReject`] 在 JSON 宽松臂可能非空，在严格臂与
//! protobuf 臂恒为空。归一入口因此把「文档」与「拒收清单」一起收
//! （见 [`OtelNormalizer::Input`]），两种口径走同一条代码路径而不是两套。

use std::collections::BTreeMap;

use crate::detector::Encoding;
use crate::error::ParseIssue;
use crate::ir::{ParsedPayload, ParsedRecord, ParsedTimestamp, RecordQuality, SourceReference};
use crate::json::{self, SignalCounts, SpanReject};
use crate::messages::{ExportTrace, IdStyle, Resource, ScopeSpans, Span, StatusCode};
use crate::wire::DecodeError;
use crate::{otlp_issue, OTLP_PARSER_ID, OTLP_PARSER_VERSION};
use jpa_kernel::{ClockDomainId, Duration, RawUnit, TimeScale, Timestamp};

/// 记录类型原文（落 `parsed_record.record_type`）。
///
/// 只有一种：census 的 `record_count` 对 GD-P25 给的是 180 = `span_count`，
/// 即**一条 Span 一条记录**，不额外产 resource / scope 级汇总记录。
/// 加一条汇总记录会让 `record_count` 与夹具侧清单器差 1，而那正是 DS-TRACE
/// 逐数对账要抓的错。
pub mod record_type {
    /// 一条 OTLP Span（与 `data-access` 的 `event_type` 归类无关，那边按载荷分派）。
    pub const TRACE_SPAN: &str = "TRACE_SPAN";
}

/// 归一层写入 `fields` 的私有键（命名空间理由见模块头第 2 条）。
pub mod field {
    /// 标识书写风格（`absent` / `bytes` / `base64` / `hex` / `invalid`）
    pub const ID_STYLE: &str = "jpa.otlp.id_style";
    /// `Span.kind` 标签
    pub const KIND: &str = "jpa.otlp.kind";
    /// `Status.code` 标签
    pub const STATUS_CODE: &str = "jpa.otlp.status_code";
    /// `startTimeUnixNano` 原文（十进制）
    pub const START_NS: &str = "jpa.otlp.start_unix_ns";
    /// `endTimeUnixNano` 原文（十进制）
    pub const END_NS: &str = "jpa.otlp.end_unix_ns";
    /// 父 Span 标识 hex（与 IR 一等字段同值，留副本是为差分可读）
    pub const PARENT: &str = "jpa.otlp.parent_span_id";
    /// 本 Span 的事件数
    pub const EVENTS: &str = "jpa.otlp.event_count";
    /// 本 Span 的显式链接数
    pub const LINKS: &str = "jpa.otlp.link_count";
    /// 来源自报丢弃的属性数（`§12.4`，缺省不读 0）
    pub const DROPPED_ATTRIBUTES: &str = "jpa.otlp.dropped_attributes_count";
    /// 来源自报丢弃的事件数
    pub const DROPPED_EVENTS: &str = "jpa.otlp.dropped_events_count";
    /// 来源自报丢弃的链接数
    pub const DROPPED_LINKS: &str = "jpa.otlp.dropped_links_count";
    /// 规范外字段数（§18.2 第 3 条：保留而不计零）
    pub const UNKNOWN_FIELDS: &str = "jpa.otlp.unknown_field_count";
    /// `AnyValue` 落 `Unsupported` 的个数
    pub const UNSUPPORTED_VALUES: &str = "jpa.otlp.unsupported_value_count";
    /// `InstrumentationScope.name`
    pub const SCOPE_NAME: &str = "jpa.otlp.scope.name";
    /// `InstrumentationScope.version`
    pub const SCOPE_VERSION: &str = "jpa.otlp.scope.version";
    /// `ResourceSpans.schemaUrl`
    pub const SCHEMA_URL: &str = "jpa.otlp.schema_url";
    /// `Resource` 的 `service.name`（有则记，用于人工定位）
    pub const SERVICE_NAME: &str = "jpa.otlp.service.name";
    /// 编码臂（`json` / `protobuf`，跨轮 diff 时要能看出是哪一臂）
    pub const ENCODING: &str = "jpa.otlp.encoding";
    /// Resource 给出的 JVM 实例标识（**仅当对得上**；对不上时这个键不出现，
    /// 而不是出现一个空串冒充「有但为空」）
    pub const JVM_INSTANCE_ID: &str = "jpa.otlp.jvm_instance_id";
    /// 实例标识对不上的原因码（见 [`instance_candidate`]）
    pub const INSTANCE_REASON: &str = "jpa.otlp.instance_reason";
}

/// 判 `JvmInstance` 能否对上的键（与 `otlp-census.py` 的
/// `resource_has_jvm_instance_id` 同源——两处判定必须读同一个键，否则夹具侧
/// 与实现侧会给彼此矛盾的数）。
pub const JVM_INSTANCE_KEY: &str = "jvm.instance.id";

/// OTel 语义约定的服务名键。
pub const SERVICE_NAME_KEY: &str = "service.name";

/// OTel 语义约定的服务实例键。
///
/// **刻意不用它当 `JvmInstance` 标识**：`service.instance.id` 是「服务进程实例」，
/// 一个 JVM 里可以有多个，且它与本仓库 `jvm_instance` 表的主键不同源。
/// 记下来供 Stage 5 的关联作候选证据，不冒充已关联身份。
pub const SERVICE_INSTANCE_KEY: &str = "service.instance.id";

/// Resource → `JvmInstance` 的**候选**（不是结论）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceCandidate {
    /// 对得上的实例标识；对不上是 `None`（§14.1 第 8 条）
    pub jvm_instance_id: Option<String>,
    /// `service.name`（有则记）
    pub service_name: Option<String>,
    /// `service.instance.id`（有则记，**不**当实例标识用，理由见 [`SERVICE_INSTANCE_KEY`]）
    pub service_instance_id: Option<String>,
    /// 为什么给不出实例标识（稳定码，进 `fields` 与 issue）
    pub reason: &'static str,
}

/// 给不出实例标识的三种情形（逐条可 grep，报告文案与 `fields` 共用）。
pub mod instance_reason {
    /// Resource 带了规范键
    pub const MATCHED: &str = "matched";
    /// Resource 一个属性都没有（GD-P27 的负样本集就是这种）
    pub const NO_RESOURCE: &str = "no-resource-attributes";
    /// 有属性但没有规范键（GD-P25 / GD-P20：只有 `service.name` 等）
    pub const NO_INSTANCE_KEY: &str = "no-jvm-instance-key";
}

/// 从 Resource 取实例候选。
///
/// 判定只看 [`JVM_INSTANCE_KEY`]，**不**做「像不像实例名」的猜测：
/// `service.name` 与主机名都不足以区分同一台机器上的两个 JVM，
/// 拿它们凑身份会让 Stage 4/5 的跨来源关联整体失真（同 `entity_store/jfr.rs` 的
/// 「不从主机名造实例」裁定）。
pub fn instance_candidate(resource: &Resource) -> InstanceCandidate {
    let text = |key: &str| {
        resource
            .attributes
            .get(key)
            .and_then(|value| value.as_str())
            .map(str::to_string)
    };
    let service_name = text(SERVICE_NAME_KEY);
    let service_instance_id = text(SERVICE_INSTANCE_KEY);
    let reason = match resource.attributes.get(JVM_INSTANCE_KEY) {
        Some(value) if !value.as_str().unwrap_or_default().is_empty() => instance_reason::MATCHED,
        Some(_) => instance_reason::NO_INSTANCE_KEY,
        None if resource.attributes.is_empty() => instance_reason::NO_RESOURCE,
        None => instance_reason::NO_INSTANCE_KEY,
    };
    InstanceCandidate {
        jvm_instance_id: (reason == instance_reason::MATCHED)
            .then(|| text(JVM_INSTANCE_KEY))
            .flatten(),
        service_name,
        service_instance_id,
        reason,
    }
}

/// 一次归一的口径参数（`JPA-03-009 §18.3` 的 `NormalizeContext`）。
#[derive(Debug, Clone)]
pub struct NormalizeContext {
    /// 数据源标识（进七段溯源）
    pub source_id: String,
    /// 解析器 id（默认取本 crate 常量，留可改是为注册表别名）
    pub parser_id: String,
    /// 解析器版本
    pub parser_version: String,
    /// 格式版本标签（`v1-json` / `v1-protobuf`）
    pub format_version: String,
    /// 编码臂
    pub encoding: Encoding,
    /// 解析选项指纹（§5.3 可重复性）
    pub options_fingerprint: Option<String>,
    /// 顶层三信号出现次数。JSON 臂由调用方从原文算（`json::signal_counts`）；
    /// protobuf 臂恒为默认值——`ExportTraceServiceRequest` 里**不存在**
    /// Metrics/Logs 字段，含那些信号的文档在 `detector` 层就不认领。
    pub signals: SignalCounts,
}

impl NormalizeContext {
    /// 新建上下文（解析器身份取 crate 常量）。
    pub fn new(
        source_id: impl Into<String>,
        format_version: impl Into<String>,
        encoding: Encoding,
    ) -> Self {
        Self {
            source_id: source_id.into(),
            parser_id: OTLP_PARSER_ID.to_string(),
            parser_version: OTLP_PARSER_VERSION.to_string(),
            format_version: format_version.into(),
            encoding,
            options_fingerprint: None,
            signals: SignalCounts::default(),
        }
    }

    /// 补上选项指纹。
    pub fn with_fingerprint(mut self, fingerprint: impl Into<String>) -> Self {
        self.options_fingerprint = Some(fingerprint.into());
        self
    }

    /// 七段溯源引用（与其余五个解析器同一构造法）。
    fn reference(&self, record_index: u64) -> SourceReference {
        let mut reference =
            SourceReference::native(&self.source_id, &self.parser_id, &self.parser_version)
                .with_record(record_index)
                .with_format_version(&self.format_version);
        if let Some(fingerprint) = &self.options_fingerprint {
            reference = reference.with_options_fingerprint(fingerprint.clone());
        }
        reference
    }
}

/// 归一失败。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NormalizeError {
    /// 一批都没归出来：既没有可留 Span，也没有拒收清单可交代
    NoSpans,
}

impl NormalizeError {
    /// 面向调用方的完整理由（进 `ParserError::Normalization`）。
    pub fn message(&self) -> String {
        match self {
            NormalizeError::NoSpans => "OTLP 文档归一后没有任何可留 Span，也没有逐条拒收记录：\
                这既不是「文档里没有 Span」也不是「解析失败」，必须报错而不是产空报告\
                （空报告会被上游读成该文档内无 Span）"
                .to_string(),
        }
    }
}

/// 信号解码器（`JPA-03-009 §18.3` 第一个核心 Trait）。
///
/// `Self::Output` 是本 crate 的解码中间形状 [`ExportTrace`]，**不是** protobuf
/// 生成类型——§18.2 第 2 条「Protobuf 类型不直接作为持久化领域对象」，
/// 且裁定 O3 根本不产生成代码。
pub trait OtelSignalDecoder {
    /// 解码产物
    type Output;

    /// 解一份载荷。
    fn decode(&self, payload: &[u8]) -> Result<Self::Output, DecodeError>;
}

/// OTLP/JSON 严格臂（`validate` 用它回答「这份输入能不能当 OTLP 读」）。
#[derive(Debug, Clone, Copy, Default)]
pub struct JsonTraceDecoder;

/// OTLP/Protobuf 臂。
#[derive(Debug, Clone, Copy, Default)]
pub struct ProtobufTraceDecoder;

impl OtelSignalDecoder for JsonTraceDecoder {
    type Output = Vec<ExportTrace>;

    fn decode(&self, payload: &[u8]) -> Result<Self::Output, DecodeError> {
        let text = std::str::from_utf8(payload)
            .map_err(|_| DecodeError::UnsupportedValue("json-not-utf8"))?;
        json::decode_json(text)
    }
}

impl OtelSignalDecoder for ProtobufTraceDecoder {
    type Output = Vec<ExportTrace>;

    fn decode(&self, payload: &[u8]) -> Result<Self::Output, DecodeError> {
        crate::messages::decode_protobuf(payload)
    }
}

/// 归一器（`JPA-03-009 §18.3` 第二个核心 Trait）。
pub trait OtelNormalizer {
    /// 输入：解码结果 + 逐条拒收清单（两口径同进，理由见模块头）
    type Input;
    /// 输出：一批记录与全部质量事实
    type Output;

    /// 归一。
    fn normalize(
        &self,
        input: Self::Input,
        context: &NormalizeContext,
    ) -> Result<Self::Output, NormalizeError>;
}

/// Trace 信号的归一器（Metrics / Logs 本轮显式 Unsupported，无对应实现）。
#[derive(Debug, Clone, Copy, Default)]
pub struct TraceNormalizer;

/// 一次归一的产物。
#[derive(Debug, Clone, Default)]
pub struct Normalized {
    /// 一条 Span 一条记录
    pub records: Vec<ParsedRecord>,
    /// 顶层 `resourceSpans` 文档数
    pub resource_spans: usize,
    /// `scopeSpans` 容器数
    pub scope_spans: usize,
    /// 归出的记录数（= `records.len()`，留独立字段是为与 census 三口径并排读）
    pub spans_emitted: usize,
    /// 逐条拒收清单（JSON 宽松臂才有）
    pub rejected: Vec<SpanReject>,
    /// 各层未知字段合计
    pub unknown_fields: usize,
    /// `AnyValue` 落 `Unsupported` 合计
    pub unsupported_values: usize,
    /// 标识书写风格分档计数（键取 [`IdStyle::as_str`]）
    pub id_style_counts: BTreeMap<&'static str, usize>,
    /// 缺 `startTimeUnixNano` 的 Span 数（与「时间是 0」刻意分开的两个口径之一）
    pub zero_start_time_spans: usize,
    /// 必需字段缺失数（宽松臂的拒收 + 严格臂不可能出现）
    pub missing_required_spans: usize,
    /// 区间倒置（end < start）的 Span 数
    pub end_before_start_spans: usize,
    /// 缺 `thread.name` / `jpa.thread` 的 Span 数
    pub spans_without_thread_name: usize,
    /// 缺 `thread.id` / `jpa.tid` 的 Span 数
    pub spans_without_thread_id: usize,
    /// 无父字段的 Span 数（根 Span；**不**据此断言父子关系）
    pub root_spans: usize,
    /// `kind` 落 `UNKNOWN`（规范外编号）的 Span 数
    pub unsupported_kind_spans: usize,
    /// 父 id 存在但不在本批 spanId 集合内的 Span 数（golden `orphan_parent_span_count`）。
    /// **不**伪造虚拟根、**不**补齐父链——这一条正是 C5 的承重计数。
    pub orphan_parent_spans: usize,
    /// 父指向自身的 Span 数（golden `self_parent_span_count`；自环是数据缺陷事实，
    /// 既不当根也不静默丢弃）
    pub self_parent_spans: usize,
    /// `Span.events[]` 合计（golden `span_event_count`）
    pub span_events: usize,
    /// `Span.links[]` 合计（golden `span_link_count`；census 另给同值的
    /// `explicit_link_count` 别名，两名指同一事实）
    pub span_links: usize,
    /// `status.code == ERROR(2)` 的 Span 数（golden `status_error_span_count`）
    pub status_error_spans: usize,
    /// 至少带一个属性的 Span 数——跨编码一致性的**语义**锚点。
    /// 光比 span 数 / 集合摘要挡不住「属性整片丢失但父链正确」的解码器，
    /// 首轮 POC-12 就是这么假绿的（⇒ D-98 / PD-24 / R-63）。
    pub spans_with_attributes: usize,
    /// spanId 重复条数（同 id 出现 >1 的 id 个数）
    pub duplicate_span_ids: usize,
    /// 唯一的 spanId 个数
    pub unique_span_ids: usize,
    /// 去重后的 traceId 个数
    pub trace_ids: usize,
    /// 每个 Resource 的实例候选（与 `resource_spans` 同序）
    pub instances: Vec<InstanceCandidate>,
    /// 三信号计数（从上下文带出，便于调用方直接产 issue）
    pub signals: SignalCounts,
    /// 归一层攒下的问题
    pub issues: Vec<ParseIssue>,
}

impl Normalized {
    /// 某档标识风格的条数（缺档记 0，避免调用方写 `unwrap_or`）。
    pub fn id_style_count(&self, style: IdStyle) -> usize {
        self.id_style_counts
            .get(style.as_str())
            .copied()
            .unwrap_or(0)
    }

    /// 任一 Resource 对上了 `JvmInstance`（golden 的 `resource_has_jvm_instance_id`）。
    pub fn resource_has_jvm_instance_id(&self) -> bool {
        self.instances
            .iter()
            .any(|candidate| candidate.jvm_instance_id.is_some())
    }

    /// Metrics / Logs 的显式 Unsupported 上报（不静默丢弃，P6 计划「明确不做」第 2 条）。
    pub fn signal_issues(&self) -> Vec<ParseIssue> {
        let mut issues = Vec::new();
        if self.signals.metrics > 0 {
            issues.push(ParseIssue::warning(
                otlp_issue::SIGNAL_UNSUPPORTED,
                format!(
                    "文档含 {} 个 `resourceMetrics` 元素，本轮不解码（JPA-03-009 §18.3 的信号范围 \
                     只到 Trace；计数已上报而非丢弃）",
                    self.signals.metrics
                ),
            ));
        }
        if self.signals.logs > 0 {
            issues.push(ParseIssue::warning(
                otlp_issue::SIGNAL_UNSUPPORTED,
                format!(
                    "文档含 {} 个 `resourceLogs` 元素，本轮不解码（同上，Metrics / Logs 不在 WP-P6-009 范围）",
                    self.signals.logs
                ),
            ));
        }
        issues
    }
}

impl OtelNormalizer for TraceNormalizer {
    type Input = (Vec<ExportTrace>, Vec<SpanReject>);
    type Output = Normalized;

    fn normalize(
        &self,
        input: Self::Input,
        context: &NormalizeContext,
    ) -> Result<Self::Output, NormalizeError> {
        let (docs, rejected) = input;
        let mut out = Normalized {
            resource_spans: docs.len(),
            rejected,
            signals: context.signals,
            ..Normalized::default()
        };
        for doc in &docs {
            out.unknown_fields += doc.unknown_total();
            out.unsupported_values += doc.unsupported_total();
            out.scope_spans += doc.scopes.len();
            let candidate = instance_candidate(&doc.resource);
            if candidate.reason != instance_reason::MATCHED {
                out.issues.push(ParseIssue::info(
                    otlp_issue::NO_JVM_INSTANCE,
                    format!(
                        "Resource 未给出 `{JVM_INSTANCE_KEY}`（原因 {}），该文档的 Span 保持\
                         jvm_instance_id = None：跨域关联只能按来源键分组，不得据此断言实例身份",
                        candidate.reason
                    ),
                ));
            }
            // 候选本身要留着给「文档级」统计，而每条 Span 记录只借用它：
            // 存一份副本进 `instances`，不要让后面的 Span 拿不到身份。
            out.instances.push(candidate.clone());
            for scope in &doc.scopes {
                for span in &scope.spans {
                    out.spans_emitted += 1;
                    let record = span_record(span, doc, scope, &candidate, context, &mut out);
                    out.records.push(record);
                }
            }
        }
        out.missing_required_spans = out.rejected.len();
        tally_set_identity(&mut out);
        if out.records.is_empty() {
            return Err(NormalizeError::NoSpans);
        }
        Ok(out)
    }
}

/// 一条 Span → 一条记录。
///
/// 计数事实顺手累加进 `out`（而不是让调用方再遍历一遍）：GD-P25 的 golden 是
/// 「同一次解析产出的数」，两次遍历容易在两处对同一事实给出不同判定。
fn span_record(
    span: &Span,
    doc: &ExportTrace,
    scope: &ScopeSpans,
    candidate: &InstanceCandidate,
    context: &NormalizeContext,
    out: &mut Normalized,
) -> ParsedRecord {
    let index = out.spans_emitted.saturating_sub(1) as u64;
    *out.id_style_counts
        .entry(span.id_style.as_str())
        .or_default() += 1;
    if span.start_unix_ns.is_none() {
        out.zero_start_time_spans += 1;
    }
    if span.ends_before_start() {
        out.end_before_start_spans += 1;
    }
    if span.thread_name().is_none() {
        out.spans_without_thread_name += 1;
    }
    if span.thread_id().is_none() {
        out.spans_without_thread_id += 1;
    }
    if span.is_root() {
        out.root_spans += 1;
    }
    if span.kind == crate::messages::SpanKind::Unknown {
        out.unsupported_kind_spans += 1;
    }
    // 以下四条都是「成员数」口径：census 用 `sum(s["event_count"])` 一类求和，
    // 因此这里累加 len() 而不是「有没有」的条数（GD-P25 是 12 事件 / 6 链接，
    // 带事件的 Span 只有 6 条——两者混了就再也对不上数）。
    out.span_events += span.events.len();
    out.span_links += span.links.len();
    if matches!(
        crate::messages::StatusCode::from_code(span.status_code.unwrap_or(u8::MAX)),
        crate::messages::StatusCode::Error
    ) {
        out.status_error_spans += 1;
    }
    if !span.attributes.is_empty() {
        out.spans_with_attributes += 1;
    }

    let mut fields: BTreeMap<String, String> = BTreeMap::new();
    {
        // 闭包占用 `fields` 的可变借用，因此结构事实的写入全部圈在这个块里；
        // 块结束后才轮到属性原文写入（命名空间撞上的处理见模块头第 2 条）。
        let mut push = |key: &str, value: String| {
            fields.insert(key.to_string(), value);
        };
        push(field::ID_STYLE, span.id_style.as_str().to_string());
        push(field::KIND, span.kind.as_str().to_string());
        if let Some(code) = span.status_code {
            push(field::STATUS_CODE, StatusCode::from_code(code).label());
        }
        if let Some(start) = span.start_unix_ns {
            push(field::START_NS, start.to_string());
        }
        if let Some(end) = span.end_unix_ns {
            push(field::END_NS, end.to_string());
        }
        if let Some(parent) = span.parent_hex() {
            push(field::PARENT, parent);
        }
        push(field::EVENTS, span.events.len().to_string());
        push(field::LINKS, span.links.len().to_string());
        for (key, value) in [
            (field::DROPPED_ATTRIBUTES, span.dropped_attributes_count),
            (field::DROPPED_EVENTS, span.dropped_events_count),
            (field::DROPPED_LINKS, span.dropped_links_count),
        ] {
            // 自报丢失数：缺段就是不写，不写 0（§12.4 的 ABSENT 口径）
            if let Some(count) = value {
                push(key, count.to_string());
            }
        }
        push(field::UNKNOWN_FIELDS, span.unknown_field_count.to_string());
        push(
            field::UNSUPPORTED_VALUES,
            span.unsupported_value_count.to_string(),
        );
        push(field::SCOPE_NAME, scope.scope_name.clone());
        push(field::SCOPE_VERSION, scope.scope_version.clone());
        push(field::SCHEMA_URL, doc.schema_url.clone());
        push(field::ENCODING, context.encoding.label().to_string());
        if let Some(name) = &candidate.service_name {
            push(field::SERVICE_NAME, name.clone());
        }
        match &candidate.jvm_instance_id {
            Some(id) => push(field::JVM_INSTANCE_ID, id.clone()),
            None => push(field::INSTANCE_REASON, candidate.reason.to_string()),
        }
    }

    // 属性原文最后写入：命名空间撞上时用户数据胜出，冲突必须出声
    let mut clashed = Vec::new();
    for (key, value) in json::attribute_pairs(&span.attributes) {
        if fields.insert(key.clone(), value).is_some() && key.starts_with("jpa.otlp.") {
            clashed.push(key);
        }
    }

    let mut quality = RecordQuality::verified();
    if span.start_unix_ns.is_none() || span.end_unix_ns.is_none() {
        quality = quality.partial(format!(
            "缺 {}，未读成 epoch 0（§6.5：缺失与零值是两个事实）",
            match (span.start_unix_ns, span.end_unix_ns) {
                (None, None) => "起止时间",
                (None, _) => "startTimeUnixNano",
                _ => "endTimeUnixNano",
            }
        ));
    }
    if span.kind == crate::messages::SpanKind::Unknown {
        quality = quality
            .partial("SpanKind 是规范外的编号，落 UNKNOWN 而非回落 UNSPECIFIED（§6.3 禁零值回落）");
    }
    if span.ends_before_start() {
        quality = quality.partial(
            "endTimeUnixNano < startTimeUnixNano：已按原文保留并标异常，未静默修正（§6.5）",
        );
    }
    if let Some(dropped) = span
        .dropped_attributes_count
        .iter()
        .chain(span.dropped_events_count.iter())
        .chain(span.dropped_links_count.iter())
        .find(|count| **count > 0)
    {
        quality = quality.partial(format!(
            "来源自报丢弃了 {dropped} 个成员（§12.4：属性/事件/链接可能不完整）"
        ));
    }
    if span.unknown_field_count > 0 {
        quality = quality.with_issue(ParseIssue::info(
            otlp_issue::UNKNOWN_FIELD_KEPT,
            format!(
                "本 Span 有 {} 个规范外字段：已计数保留，未误读成零值（§18.2 第 3 条）",
                span.unknown_field_count
            ),
        ));
    }
    if span.unsupported_value_count > 0 {
        quality = quality.with_issue(ParseIssue::info(
            otlp_issue::ATTR_UNSUPPORTED,
            format!(
                "本 Span 有 {} 个 AnyValue 分支未识别，值为 `<unsupported …>` 而非零值",
                span.unsupported_value_count
            ),
        ));
    }
    if !clashed.is_empty() {
        quality = quality.with_issue(ParseIssue::warning(
            otlp_issue::NAMESPACE_CLASH,
            format!(
                "属性键占用了解析器的私有命名空间：{}（已保留属性原文，结构事实让位）",
                clashed.join(", ")
            ),
        ));
    }

    let mut record = ParsedRecord::new(
        format!("span-{index}"),
        context.reference(index),
        record_type::TRACE_SPAN,
        span_payload(span, fields, candidate),
        quality,
    );
    record.timestamp = span
        .start_unix_ns
        .map(|start| epoch_timestamp(start, context.encoding));
    // `ParsedRecord::new` 只在 JvmEvent 分支自动带时间，其余分支恒 None；
    // 这里显式补齐，`import_pipeline::time_of` 才读得到事件时间。
    record
}

/// Span 的一等字段 + 私有命名空间字段 → IR 载荷。
fn span_payload(
    span: &Span,
    fields: BTreeMap<String, String>,
    candidate: &InstanceCandidate,
) -> ParsedPayload {
    ParsedPayload::TraceSpan(crate::ir::TraceSpanPayload {
        trace_id: span.trace_hex(),
        span_id: span.span_hex(),
        parent_span_id: span.parent_hex(),
        name: (!span.name.is_empty()).then(|| span.name.clone()),
        jvm_instance_id: candidate.jvm_instance_id.clone(),
        kind: Some(span.kind.as_str().to_string()),
        start_unix_ns: span.start_unix_ns,
        end_unix_ns: span.end_unix_ns,
        fields: fields.into_iter().collect(),
    })
}

/// epoch 纳秒 → 时间戳。
///
/// 钟域刻意写 `host_wall_clock` 而**不**新建一个「exporter」钟域：OTLP 的
/// `*UnixNano` 按规范就是导出端墙上时钟，与本分析主机是否同步**未知**——
/// 这一条不确定放进 `conversion_note`，Stage 5 的时间窗口关联必须读它
/// （`JPA-02-011 §7`、POC-12 报告 §12 的限制条目）。
fn epoch_timestamp(unix_ns: u64, encoding: Encoding) -> ParsedTimestamp {
    ParsedTimestamp {
        raw: Some(unix_ns.to_string()),
        raw_unit: RawUnit::Nanosecond,
        normalized: Some(Box::new(Timestamp::from_raw(
            unix_ns as i64,
            RawUnit::Nanosecond,
            ClockDomainId::host_wall_clock(),
            TimeScale::UnixTime,
        ))),
        precision: Some(Duration::from_nanos(1)),
        clock_domain: Some(ClockDomainId::host_wall_clock()),
        monotonic_nanos: None,
        conversion_note: Some(format!(
            "OTLP/{} 的 startTimeUnixNano 原值，未做任何换算；该时间是导出端墙上时钟，\
             与本机是否同步未知（跨来源时间关联须按此不确定性降级）",
            encoding.label()
        )),
    }
}

/// 身份集合事实（traceId 去重数、spanId 唯一/重复数、孤儿父、自环）。
///
/// 这四个数**不能**在遍历里增量算：
/// - `duplicate_span_ids` 的定义是「出现 >1 次的 spanId 个数」（GD-P27 两条同 id
///   只算 1 个重复），与 census 的 `len(ids) - len(id_set)`（重复**条数**）在
///   同一条 id 重复多次时会分叉——两口径都必须留在注释里，不得互相顶替；
/// - `orphan_parent_spans` 要拿父 id 去比对**整批** spanId 集合，逐条遍历时集合
///   还没攒齐，先算必然漏判「父排在子后面」的正常嵌套（GD-P25 的 6 条孤儿是
///   真值侧故意丢弃父 Span 造成的，不是遍历顺序问题）。
fn tally_set_identity(out: &mut Normalized) {
    let mut trace_ids = BTreeMap::new();
    let mut span_ids = BTreeMap::new();
    let mut parents: Vec<(String, String)> = Vec::new();
    for record in &out.records {
        let ParsedPayload::TraceSpan(span) = &record.payload else {
            continue;
        };
        trace_ids.insert(span.trace_id.clone(), ());
        *span_ids.entry(span.span_id.clone()).or_insert(0usize) += 1;
        if let Some(parent) = &span.parent_span_id {
            parents.push((span.span_id.clone(), parent.clone()));
        }
    }
    out.trace_ids = trace_ids.len();
    out.unique_span_ids = span_ids.len();
    out.duplicate_span_ids = span_ids.values().filter(|count| **count > 1).count();
    out.orphan_parent_spans = parents
        .iter()
        .filter(|(_, parent)| !span_ids.contains_key(parent))
        .count();
    out.self_parent_spans = parents
        .iter()
        .filter(|(span_id, parent)| span_id == parent)
        .count();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::{ScopeSpans, Span, SpanEvent, SpanLink, TRACE_ID_LEN};

    /// 一条时间/标识齐备的 Span（**按 protobuf 臂解出的形状**：`id_style = BYTES`）。
    fn span(name: &str) -> Span {
        Span {
            trace_id: vec![0xAB; TRACE_ID_LEN],
            span_id: vec![0xCD; crate::messages::SPAN_ID_LEN],
            name: name.to_string(),
            kind: crate::messages::SpanKind::Server,
            start_unix_ns: Some(1_700_000_000_000_000_000),
            end_unix_ns: Some(1_700_000_000_000_500_000),
            id_style: IdStyle::Bytes,
            ..Span::default()
        }
    }

    /// 一条 Span 装进一份文档。
    fn doc(spans: Vec<Span>, resource_attrs: Vec<(&str, &str)>) -> ExportTrace {
        let mut resource = Resource::default();
        for (key, value) in resource_attrs {
            resource.attributes.insert(
                key.to_string(),
                crate::messages::AttrValue::Str(value.to_string()),
            );
        }
        ExportTrace {
            resource,
            scopes: vec![ScopeSpans {
                scope_name: "poc-12".to_string(),
                scope_version: "0.1".to_string(),
                spans,
                ..ScopeSpans::default()
            }],
            schema_url: "https://opentelemetry.io/schemas/1.21.0".to_string(),
            ..ExportTrace::default()
        }
    }

    fn normalized(spans: Vec<Span>, attrs: Vec<(&str, &str)>) -> Normalized {
        let context = NormalizeContext::new("src-1", "v1-json", Encoding::Json);
        TraceNormalizer
            .normalize((vec![doc(spans, attrs)], Vec::new()), &context)
            .expect("构造面必须能归出来")
    }

    #[test]
    fn one_record_per_span_with_traceable_reference() {
        let out = normalized(vec![span("a"), span("b")], Vec::new());
        assert_eq!(out.records.len(), 2);
        assert_eq!(out.spans_emitted, 2);
        assert_eq!(out.scope_spans, 1);
        assert_eq!(out.resource_spans, 1);
        for (index, record) in out.records.iter().enumerate() {
            assert_eq!(record.record_type, record_type::TRACE_SPAN);
            assert_eq!(record.source.record_index, Some(index as u64));
            assert_eq!(record.source.parser_id, OTLP_PARSER_ID);
            assert_eq!(record.source.format_version.as_deref(), Some("v1-json"));
            assert!(
                record.payload.fields().is_some(),
                "TraceSpan 的 fields() 必须放行，否则 attributes_json 恒空（D-98 的假绿形态）"
            );
        }
    }

    #[test]
    fn attributes_survive_verbatim_and_ids_are_hex() {
        let mut s = span("with-attrs");
        s.attributes.insert(
            "jpa.thread".to_string(),
            crate::messages::AttrValue::Str("http-worker-0".to_string()),
        );
        s.attributes
            .insert("jpa.tid".to_string(), crate::messages::AttrValue::Int(31));
        let out = normalized(vec![s], Vec::new());
        let record = &out.records[0];
        let ParsedPayload::TraceSpan(payload) = &record.payload else {
            panic!("必须是 TraceSpan 载荷");
        };
        assert_eq!(payload.trace_id.len(), TRACE_ID_LEN * 2, "hex 展示形式");
        assert_eq!(payload.span_id, "cdcdcdcdcdcdcdcd");
        let field = |key: &str| {
            payload
                .fields
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.clone())
        };
        assert_eq!(field("jpa.thread").as_deref(), Some("http-worker-0"));
        assert_eq!(field("jpa.tid").as_deref(), Some("31"));
        assert_eq!(
            field(field::SCOPE_NAME).as_deref(),
            Some("poc-12"),
            "Scope 身份要能进 attributes_json，否则 Stage 5 无从按插桩来源分区"
        );
        assert_eq!(out.spans_without_thread_name, 0);
        assert_eq!(out.spans_without_thread_id, 0);
    }

    #[test]
    fn missing_times_stay_absent_not_zero() {
        let mut s = span("no-times");
        s.start_unix_ns = None;
        s.end_unix_ns = None;
        let out = normalized(vec![s], Vec::new());
        let record = &out.records[0];
        let ParsedPayload::TraceSpan(payload) = &record.payload else {
            panic!("载荷类型");
        };
        assert_eq!(payload.start_unix_ns, None, "缺失不得读成 0");
        assert!(payload.fields.iter().all(|(key, _)| key != field::START_NS));
        assert!(record.timestamp.is_none(), "没有时间就不能有事件时间");
        assert!(record.quality.partial, "缺必需时间必须是 PARTIAL");
        assert_eq!(out.zero_start_time_spans, 1);
    }

    #[test]
    fn record_timestamp_is_exporter_wall_clock() {
        let out = normalized(vec![span("timed")], Vec::new());
        let stamp = out.records[0]
            .timestamp
            .clone()
            .expect("有 start 就要有事件时间");
        assert_eq!(stamp.raw_unit, RawUnit::Nanosecond);
        assert_eq!(stamp.clock_domain, Some(ClockDomainId::host_wall_clock()));
        let note = stamp.conversion_note.expect("钟域不确定性必须写进换算依据");
        assert!(note.contains("导出端墙上时钟"), "实际: {note}");
        assert_eq!(
            stamp.normalized.as_ref().unwrap().unix_millis(),
            Some(1_700_000_000_000)
        );
    }

    #[test]
    fn resource_without_instance_key_yields_none_candidate() {
        // GD-P25 / GD-P20 的真实形状：有 service.name，但没有 `jvm.instance.id`
        let out = normalized(
            vec![span("a")],
            vec![("service.name", "poc-12"), ("host.name", "arm64")],
        );
        assert!(!out.resource_has_jvm_instance_id());
        assert_eq!(out.instances[0].reason, instance_reason::NO_INSTANCE_KEY);
        assert_eq!(out.instances[0].service_name.as_deref(), Some("poc-12"));
        assert!(out
            .issues
            .iter()
            .any(|issue| issue.code == otlp_issue::NO_JVM_INSTANCE));
        let ParsedPayload::TraceSpan(payload) = &out.records[0].payload else {
            panic!("载荷类型");
        };
        assert_eq!(payload.jvm_instance_id, None, "对不上就是 None，不得硬凑");
        assert!(payload
            .fields
            .iter()
            .any(|(key, value)| key == field::INSTANCE_REASON
                && value == instance_reason::NO_INSTANCE_KEY));
    }

    #[test]
    fn service_instance_id_is_not_promoted_to_jvm_instance() {
        let out = normalized(
            vec![span("a")],
            vec![(SERVICE_INSTANCE_KEY, "svc-1"), (SERVICE_NAME_KEY, "svc")],
        );
        assert!(
            !out.resource_has_jvm_instance_id(),
            "service.instance.id 不是 JVM 实例身份"
        );
        assert_eq!(
            out.instances[0].service_instance_id.as_deref(),
            Some("svc-1")
        );
    }

    #[test]
    fn explicit_instance_key_is_carried_to_every_span_record() {
        let out = normalized(
            vec![span("a"), span("b")],
            vec![(JVM_INSTANCE_KEY, "jvm-7")],
        );
        assert!(out.resource_has_jvm_instance_id());
        for record in &out.records {
            let ParsedPayload::TraceSpan(payload) = &record.payload else {
                panic!("载荷类型");
            };
            assert_eq!(payload.jvm_instance_id.as_deref(), Some("jvm-7"));
        }
    }

    #[test]
    fn metrics_and_logs_are_counted_out_loud() {
        let context = NormalizeContext::new("src-1", "v1-json", Encoding::Json);
        let signals = SignalCounts {
            metrics: 3,
            logs: 1,
            ..Default::default()
        };
        let context = NormalizeContext { signals, ..context };
        let out = TraceNormalizer
            .normalize(
                (vec![doc(vec![span("a")], Vec::new())], Vec::new()),
                &context,
            )
            .expect("有 Trace 信号就能归一");
        let issues = out.signal_issues();
        assert_eq!(
            issues.len(),
            2,
            "Metrics / Logs 各出一条，不得合并也不得沉默"
        );
        for issue in &issues {
            assert_eq!(issue.code, otlp_issue::SIGNAL_UNSUPPORTED);
        }
        assert!(issues[0].message.contains("3 个"));
        assert!(issues[1].message.contains("1 个"));
    }

    #[test]
    fn set_identity_counts_follow_the_census_definition() {
        // 前两条共用 spanId（GD-P27 的重复情形），第三条换 id
        let second = span("b");
        let mut third = span("c");
        third.trace_id = vec![0xEE; TRACE_ID_LEN];
        third.span_id = vec![0xEF; crate::messages::SPAN_ID_LEN];
        let out = normalized(vec![span("a"), second, third], Vec::new());
        assert_eq!(out.unique_span_ids, 2, "两条同 spanId 只算 2 个唯一值");
        assert_eq!(
            out.duplicate_span_ids, 1,
            "重复的是「id 个数」而不是「条数」"
        );
        assert_eq!(out.trace_ids, 2);
        assert_eq!(out.root_spans, 3, "无父字段：三条都呈根，不得合成父子");
    }

    #[test]
    fn orphan_parent_is_not_rewritten_and_stays_visible() {
        let mut s = span("orphan");
        s.parent_span_id = Some(vec![0x11; crate::messages::SPAN_ID_LEN]);
        let out = normalized(vec![s], Vec::new());
        let ParsedPayload::TraceSpan(payload) = &out.records[0].payload else {
            panic!("载荷类型");
        };
        assert_eq!(payload.parent_span_id.as_deref(), Some("1111111111111111"));
        assert_eq!(
            out.root_spans, 0,
            "有父字段就不是根，父在不在本批数据里由调用方判"
        );
        // golden 的 C5 承重项：GD-P25 六条、GD-P20 一条，全部走这条判据
        assert_eq!(
            out.orphan_parent_spans, 1,
            "父不在本批 spanId 集合内 → 孤儿计数，且不伪造虚拟根、不补齐父链"
        );
        assert_eq!(out.self_parent_spans, 0);
    }

    #[test]
    fn parent_resolved_later_in_the_batch_is_not_an_orphan() {
        // 父排在子后面：孤儿判定必须看整批集合，增量遍历会漏判这一例
        let mut child = span("child");
        child.span_id = vec![0x22; crate::messages::SPAN_ID_LEN];
        child.parent_span_id = Some(vec![0x33; crate::messages::SPAN_ID_LEN]);
        let mut parent = span("parent");
        parent.span_id = vec![0x33; crate::messages::SPAN_ID_LEN];
        let out = normalized(vec![child, parent], Vec::new());
        assert_eq!(out.orphan_parent_spans, 0, "父在同一批里，只是顺序靠后");
        assert_eq!(out.root_spans, 1, "只有 parent 那条是根");
    }

    #[test]
    fn self_parent_is_counted_and_not_demoted_to_root() {
        let mut s = span("self-loop");
        s.parent_span_id = Some(vec![0xCD; crate::messages::SPAN_ID_LEN]);
        let out = normalized(vec![s], Vec::new());
        assert_eq!(
            out.self_parent_spans, 1,
            "父 == 自身：这是数据缺陷事实，必须显式计数"
        );
        assert_eq!(out.orphan_parent_spans, 0, "父 id 在集合内，不算孤儿");
        assert_eq!(out.root_spans, 0, "自环不得被读成根 Span");
    }

    #[test]
    fn member_counts_use_the_census_sum_definition() {
        // census: span_event_count = sum(event_count)，不是「带事件的 Span 条数」。
        // GD-P25 是 12 事件 / 6 链接落在 6 条 Span 上——两种口径必须分得开。
        let mut first = span("two-events");
        first.events.push(SpanEvent::default());
        first.events.push(SpanEvent::default());
        first.links.push(SpanLink::default());
        let mut second = span("status-error");
        second.status_code = Some(2);
        second.attributes.insert(
            "jpa.thread".to_string(),
            crate::messages::AttrValue::Str("http-worker-0".to_string()),
        );
        let out = normalized(vec![first, second], Vec::new());
        assert_eq!(out.span_events, 2, "两条事件落在同一条 Span 上也按成员数计");
        assert_eq!(out.span_links, 1);
        assert_eq!(out.status_error_spans, 1, "只认 ERROR(2)，未给 status 不算");
        assert_eq!(
            out.spans_with_attributes, 1,
            "语义锚点：属性整片丢失的解码器在这一条上必判红（D-98）"
        );
    }

    #[test]
    fn unknown_fields_and_unsupported_values_never_become_zero_loss() {
        let mut s = span("gd-p29-shape");
        s.unknown_field_count = 4;
        s.unsupported_value_count = 1;
        s.attributes.insert(
            "weird".to_string(),
            crate::messages::AttrValue::Unsupported("empty-any-value".to_string()),
        );
        let out = normalized(vec![s], Vec::new());
        let record = &out.records[0];
        assert_eq!(out.unknown_fields, 4);
        assert_eq!(out.unsupported_values, 1);
        assert!(!record.quality.partial, "保留住的事实不该降级成部分成功");
        assert!(record
            .quality
            .issues
            .iter()
            .any(|issue| issue.code == otlp_issue::UNKNOWN_FIELD_KEPT));
        let ParsedPayload::TraceSpan(payload) = &record.payload else {
            panic!("载荷类型");
        };
        assert!(payload
            .fields
            .iter()
            .any(|(key, value)| key == "weird" && value == "<unsupported empty-any-value>"));
    }

    #[test]
    fn user_attribute_wins_the_namespace_and_the_clash_is_reported() {
        let mut s = span("clash");
        s.attributes.insert(
            field::KIND.to_string(),
            crate::messages::AttrValue::Str("CLIENT".to_string()),
        );
        let out = normalized(vec![s], Vec::new());
        let ParsedPayload::TraceSpan(payload) = &out.records[0].payload else {
            panic!("载荷类型");
        };
        let kind = payload
            .fields
            .iter()
            .filter(|(key, _)| key == field::KIND)
            .count();
        assert_eq!(kind, 1, "同一个键不得出现两次（attributes_json 是对象）");
        let value = payload
            .fields
            .iter()
            .find(|(key, _)| key == field::KIND)
            .map(|(_, value)| value.clone())
            .expect("键必须在");
        assert_eq!(value, "CLIENT", "命名空间撞上时保留用户数据");
        assert!(out.records[0]
            .quality
            .issues
            .iter()
            .any(|issue| issue.code == otlp_issue::NAMESPACE_CLASH));
    }

    #[test]
    fn ends_before_start_is_flagged_not_fixed() {
        let mut s = span("inverted");
        s.end_unix_ns = Some(s.start_unix_ns.unwrap() - 1_000);
        let out = normalized(vec![s], Vec::new());
        assert_eq!(out.end_before_start_spans, 1);
        let ParsedPayload::TraceSpan(payload) = &out.records[0].payload else {
            panic!("载荷类型");
        };
        assert!(
            payload.end_unix_ns.unwrap() < payload.start_unix_ns.unwrap(),
            "原文必须保留，不得对调修正"
        );
        assert!(out.records[0].quality.partial);
    }

    #[test]
    fn dropped_counts_are_partial_but_absent_ones_write_nothing() {
        let mut with_drop = span("dropped");
        with_drop.dropped_attributes_count = Some(5);
        let out = normalized(vec![with_drop], Vec::new());
        assert!(out.records[0].quality.partial);
        let ParsedPayload::TraceSpan(payload) = &out.records[0].payload else {
            panic!("载荷类型");
        };
        assert!(payload
            .fields
            .iter()
            .any(|(key, value)| key == field::DROPPED_ATTRIBUTES && value == "5"));
        assert!(
            payload
                .fields
                .iter()
                .all(|(key, _)| key != field::DROPPED_EVENTS),
            "缺段不写 0"
        );
    }

    #[test]
    fn unknown_kind_lands_unknown_not_unspecified() {
        let mut s = span("kind-99");
        s.kind = crate::messages::SpanKind::Unknown;
        let out = normalized(vec![s], Vec::new());
        assert_eq!(out.unsupported_kind_spans, 1);
        let ParsedPayload::TraceSpan(payload) = &out.records[0].payload else {
            panic!("载荷类型");
        };
        assert_eq!(payload.kind.as_deref(), Some("UNKNOWN"));
        assert_eq!(
            payload
                .fields
                .iter()
                .find(|(key, _)| key == field::KIND)
                .map(|(_, value)| value.as_str()),
            Some("UNKNOWN")
        );
    }

    #[test]
    fn empty_document_is_an_error_not_an_empty_batch() {
        let context = NormalizeContext::new("src-1", "v1-json", Encoding::Json);
        let error = TraceNormalizer
            .normalize((Vec::new(), Vec::new()), &context)
            .expect_err("零记录必须报错，空报告等于让上游误读「文档内无 Span」");
        assert_eq!(error, NormalizeError::NoSpans);
        assert!(error.message().contains("空报告"));
    }

    #[test]
    fn rejects_are_carried_out_alongside_kept_records() {
        let context = NormalizeContext::new("src-1", "v1-json", Encoding::Json);
        let reject = SpanReject {
            index: 0,
            reason: "bad-trace-id",
        };
        let out = TraceNormalizer
            .normalize(
                (vec![doc(vec![span("kept")], Vec::new())], vec![reject]),
                &context,
            )
            .expect("保留 1 条就不算失败");
        assert_eq!(
            out.rejected
                .iter()
                .map(SpanReject::label)
                .collect::<Vec<_>>(),
            vec!["#0 bad-trace-id"],
            "GD-P27 golden 断言的正是这个字面量"
        );
        assert_eq!(out.missing_required_spans, 1);
    }

    #[test]
    fn id_style_is_counted_per_arm() {
        // 两臂分开计数是 GD-P25 `{base64: 180}` / GD-P26 `{bytes: 180}` 的机械形式
        let mut from_json = span("j");
        from_json.id_style = IdStyle::Base64;
        let mut broken = span("i");
        broken.id_style = IdStyle::Invalid;
        let out = normalized(vec![span("a"), from_json, broken], Vec::new());
        assert_eq!(
            out.id_style_count(IdStyle::Bytes),
            1,
            "protobuf 臂的原始 bytes 字段"
        );
        assert_eq!(out.id_style_count(IdStyle::Base64), 1, "OTLP/JSON 规范写法");
        assert_eq!(
            out.id_style_count(IdStyle::Invalid),
            1,
            "给了但解不出：不得并入前两类"
        );
        assert_eq!(out.id_style_count(IdStyle::Hex), 0);
        assert_eq!(out.id_style_count(IdStyle::Absent), 0);
        let styles = out
            .records
            .iter()
            .map(|record| {
                let ParsedPayload::TraceSpan(payload) = &record.payload else {
                    panic!("载荷类型");
                };
                payload
                    .fields
                    .iter()
                    .find(|(key, _)| key == field::ID_STYLE)
                    .map(|(_, value)| value.clone())
            })
            .collect::<Vec<_>>();
        assert_eq!(
            styles,
            vec![
                Some("bytes".to_string()),
                Some("base64".to_string()),
                Some("invalid".to_string())
            ],
            "风格逐条落进 fields，报告侧才能按臂分区"
        );
    }

    #[test]
    fn options_fingerprint_reaches_every_record() {
        let context = NormalizeContext::new("src-1", "v1-protobuf", Encoding::Protobuf)
            .with_fingerprint("fp-42");
        let out = TraceNormalizer
            .normalize(
                (vec![doc(vec![span("a")], Vec::new())], Vec::new()),
                &context,
            )
            .expect("归一成功");
        assert_eq!(
            out.records[0].source.options_fingerprint.as_deref(),
            Some("fp-42")
        );
        assert_eq!(
            out.records[0].source.format_version.as_deref(),
            Some("v1-protobuf")
        );
        let ParsedPayload::TraceSpan(payload) = &out.records[0].payload else {
            panic!("载荷类型");
        };
        assert!(payload
            .fields
            .iter()
            .any(|(key, value)| key == field::ENCODING && value == "protobuf"));
    }
}
