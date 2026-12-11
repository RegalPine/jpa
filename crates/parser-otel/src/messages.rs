//! OTLP Trace 的消息层：字段号表 + protobuf 解码（WP-P6-009 / P6 计划 §Stage 3.1）。
//!
//! ## 本模块是全仓库**唯一**的 OTLP 字段号定义处
//!
//! 号码来源：`opentelemetry-proto` 的 `trace.proto` / `common.proto`（v1），
//! **不是**本仓库自产导出器。这条纪律是 POC-12 踩出来的：首轮导出器与解码器共用
//! 一张错表（`attributes` 写 14、`events` 写 9、`links` 写 11、`status` 写 13），
//! 由于错表在两侧一致，`protoc --decode_raw`（无 schema，只按号码转写）也接不住，
//! 结果 span 数 / trace 数 / 父子链**全部仍对得上**，只有属性整片为空。
//! 详见 `poc/reports/POC-12-实验报告.md` 的口径更正与
//! `docs/reports/JPA-P6-入口门禁判定与合规偏差.md` 的 **D-98 / PD-24 / R-63**。
//!
//! 因此本表的每个号码都带来源注释，且由 `tests/real_dump.rs::
//! field_table_matches_the_golden_authority_table` 与夹具侧
//! `tests/fixtures/scripts/otlp-census.py` 的 `F_*` 字典双向对账
//! （两表**分开书写、互不回读**，不一致即由 DS-TRACE 逐数对账翻红）。
//! 跨臂 golden 的号码表落点：
//! `tests/golden/trace/GD-P26-GD-P28-GD-P29-cross-arm.yaml` 的 `field_table`。

use std::collections::BTreeMap;

use crate::wire::{hex, DecodeError, Reader, WireVal};

// ============================================================ 字段号表（权威）

/// `Span`（`trace.proto` `opentelemetry.Proto.Span`）。
///
/// 注意 9/11/13/15 是**跳号**的：`repeated KeyValue attributes = 9` 与
/// `uint32 dropped_attributes_count = 10` 交替出现，写成连续号段即首轮缺陷。
pub mod span_field {
    /// `bytes trace_id = 1`（`trace.proto`，16 字节）
    pub const TRACE_ID: u32 = 1;
    /// `bytes span_id = 2`（8 字节）
    pub const SPAN_ID: u32 = 2;
    /// `string trace_state = 3`
    pub const TRACE_STATE: u32 = 3;
    /// `bytes parent_span_id = 4`
    pub const PARENT_SPAN_ID: u32 = 4;
    /// `string name = 5`
    pub const NAME: u32 = 5;
    /// `SpanKind kind = 6`（varint）
    pub const KIND: u32 = 6;
    /// `fixed64 start_time_unix_nano = 7`
    pub const START_TIME_UNIX_NANO: u32 = 7;
    /// `fixed64 end_time_unix_nano = 8`
    pub const END_TIME_UNIX_NANO: u32 = 8;
    /// `repeated KeyValue attributes = 9`
    pub const ATTRIBUTES: u32 = 9;
    /// `uint32 dropped_attributes_count = 10`
    pub const DROPPED_ATTRIBUTES_COUNT: u32 = 10;
    /// `repeated Event events = 11`
    pub const EVENTS: u32 = 11;
    /// `uint32 dropped_events_count = 12`
    pub const DROPPED_EVENTS_COUNT: u32 = 12;
    /// `repeated Link links = 13`
    pub const LINKS: u32 = 13;
    /// `uint32 dropped_links_count = 14`
    pub const DROPPED_LINKS_COUNT: u32 = 14;
    /// `Status status = 15`
    pub const STATUS: u32 = 15;
    /// `SpanFlags flags = 16`（OTLP 1.9+ 新增；旧文档无此号，遇到必须计未知还是接受见 `read_span`）
    pub const FLAGS: u32 = 16;

    /// 号码 → 规范字段名（顺序即号码升序，16 项）。
    pub const NAMES: [(u32, &str); 16] = [
        (TRACE_ID, "traceId"),
        (SPAN_ID, "spanId"),
        (TRACE_STATE, "traceState"),
        (PARENT_SPAN_ID, "parentSpanId"),
        (NAME, "name"),
        (KIND, "kind"),
        (START_TIME_UNIX_NANO, "startTimeUnixNano"),
        (END_TIME_UNIX_NANO, "endTimeUnixNano"),
        (ATTRIBUTES, "attributes"),
        (DROPPED_ATTRIBUTES_COUNT, "droppedAttributesCount"),
        (EVENTS, "events"),
        (DROPPED_EVENTS_COUNT, "droppedEventsCount"),
        (LINKS, "links"),
        (DROPPED_LINKS_COUNT, "droppedLinksCount"),
        (STATUS, "status"),
        (FLAGS, "flags"),
    ];
}

/// `Span.Event`（`trace.proto`）。
///
/// 顺序极易记反：`time_unix_nano = 1`、`name = 2`。反了会让 `name` 被当成
/// fixed64 读，整条 Event 的线型即自相矛盾（census 的同名注释也写了这条）。
pub mod span_event_field {
    /// `fixed64 time_unix_nano = 1`
    pub const TIME_UNIX_NANO: u32 = 1;
    /// `string name = 2`
    pub const NAME: u32 = 2;
    /// `repeated KeyValue attributes = 3`
    pub const ATTRIBUTES: u32 = 3;
    /// `uint32 dropped_attributes_count = 4`
    pub const DROPPED_ATTRIBUTES_COUNT: u32 = 4;
}

/// `Span.Link`（`trace.proto`）。
pub mod span_link_field {
    /// `bytes trace_id = 1`
    pub const TRACE_ID: u32 = 1;
    /// `bytes span_id = 2`
    pub const SPAN_ID: u32 = 2;
    /// `string trace_state = 3`
    pub const TRACE_STATE: u32 = 3;
    /// `repeated KeyValue attributes = 4`
    pub const ATTRIBUTES: u32 = 4;
    /// `uint32 dropped_attributes_count = 5`
    pub const DROPPED_ATTRIBUTES_COUNT: u32 = 5;
    /// `SpanFlags flags = 6`
    pub const FLAGS: u32 = 6;
}

/// `Status`（`trace.proto`）。
///
/// **没有字段号 1**：`code = 3`、`message = 2`。首轮曾把 `code` 写成 2。
pub mod status_field {
    /// `string message = 2`
    pub const MESSAGE: u32 = 2;
    /// `StatusCode code = 3`（varint）
    pub const CODE: u32 = 3;
}

/// `ExportTraceServiceRequest`（`trace.proto`）。
pub mod request_field {
    /// `repeated ResourceSpans resource_spans = 1`
    pub const RESOURCE_SPANS: u32 = 1;
}

/// `ResourceSpans`（`trace.proto`）。
pub mod resource_spans_field {
    /// `Resource resource = 1`
    pub const RESOURCE: u32 = 1;
    /// `repeated ScopeSpans scope_spans = 2`
    pub const SCOPE_SPANS: u32 = 2;
    /// `string schema_url = 3`
    pub const SCHEMA_URL: u32 = 3;
}

/// `Resource`（`common.proto`）。
pub mod resource_field {
    /// `repeated KeyValue attributes = 1`
    pub const ATTRIBUTES: u32 = 1;
    /// `uint32 dropped_attributes_count = 2`
    pub const DROPPED_ATTRIBUTES_COUNT: u32 = 2;
}

/// `ScopeSpans`（`trace.proto`）。
pub mod scope_spans_field {
    /// `InstrumentationScope scope = 1`
    pub const SCOPE: u32 = 1;
    /// `repeated Span spans = 2`
    pub const SPANS: u32 = 2;
    /// `string schema_url = 3`
    pub const SCHEMA_URL: u32 = 3;
}

/// `InstrumentationScope`（`common.proto`）。
pub mod scope_field {
    /// `string name = 1`
    pub const NAME: u32 = 1;
    /// `string version = 2`
    pub const VERSION: u32 = 2;
    /// `repeated KeyValue attributes = 3`
    pub const ATTRIBUTES: u32 = 3;
    /// `uint32 dropped_attributes_count = 4`
    pub const DROPPED_ATTRIBUTES_COUNT: u32 = 4;
}

/// `KeyValue`（`common.proto`）。
pub mod key_value_field {
    /// `string key = 1`
    pub const KEY: u32 = 1;
    /// `AnyValue value = 2`
    pub const VALUE: u32 = 2;
}

/// `AnyValue`（`common.proto`）。七个分支即 §18.2「类型分支齐全」的完整集合。
pub mod any_value_field {
    /// `string string_value = 1`
    pub const STRING: u32 = 1;
    /// `bool bool_value = 2`
    pub const BOOL: u32 = 2;
    /// `int64 int_value = 3`
    pub const INT: u32 = 3;
    /// `double double_value = 4`
    pub const DOUBLE: u32 = 4;
    /// `ArrayValue array_value = 5`
    pub const ARRAY: u32 = 5;
    /// `KeyValueList kvlist_value = 6`
    pub const KVLIST: u32 = 6;
    /// `bytes bytes_value = 7`
    pub const BYTES: u32 = 7;
}

/// `ArrayValue` / `KeyValueList`（`common.proto`，两者都是 `values = 1`）。
pub mod values_field {
    /// `repeated ... values = 1`
    pub const VALUES: u32 = 1;
}

// ============================================================ 领域值类型

/// `AnyValue` 的分支。
///
/// 七个规范分支全部落地（`Str`/`Bool`/`Int`/`Double`/`Array`/`KvList`/`Bytes`），
/// [`AttrValue::Unsupported`] 只用于**真不认识**的情形：未知字段号、空
/// `AnyValue`、JSON 里 `intValue` 写成不可解析的字符串。
/// 这不是兜底零值——把它当零值用就违反 `JPA-03-009 §18.2` 第 3 条。
#[derive(Debug, Clone, PartialEq)]
pub enum AttrValue {
    /// `string_value`
    Str(String),
    /// `bool_value`
    Bool(bool),
    /// `int_value`
    Int(i64),
    /// `double_value`
    Double(f64),
    /// `array_value`
    Array(Vec<AttrValue>),
    /// `kvlist_value`（嵌套键值表）
    KvList(Vec<(String, AttrValue)>),
    /// `bytes_value`：**不**折算成字符串，否则二进制与文本无法区分
    Bytes(Vec<u8>),
    /// 未识别分支（携带原因，供 `unsupported_value_count` 上报）
    Unsupported(String),
}

impl AttrValue {
    /// 字符串视图（仅 `Str` 有值）。
    pub fn as_str(&self) -> Option<&str> {
        match self {
            AttrValue::Str(s) => Some(s),
            _ => None,
        }
    }

    /// 整数值（仅 `Int` 有值）。
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            AttrValue::Int(i) => Some(*i),
            _ => None,
        }
    }

    /// 是否未识别分支。
    pub fn is_unsupported(&self) -> bool {
        matches!(self, AttrValue::Unsupported(_))
    }

    /// 落进统一事件模型 `attributes` 的文本形式。
    ///
    /// 刻意不用 `Display`：`Bytes` 必须带类型前缀，否则 `<bytes 00ff>` 与
    /// 真字符串 `"00ff"` 在 TEXT 列里不可区分（§6.4「保留原始二进制语义」）。
    pub fn to_attribute_text(&self) -> String {
        match self {
            AttrValue::Str(s) => s.clone(),
            AttrValue::Bool(b) => b.to_string(),
            AttrValue::Int(i) => i.to_string(),
            // 双精度按最短可复原形式给出：`{:?}` 保证 round-trip
            AttrValue::Double(d) => format!("{d:?}"),
            AttrValue::Array(items) => format!(
                "[{}]",
                items
                    .iter()
                    .map(AttrValue::to_attribute_text)
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            AttrValue::KvList(pairs) => format!(
                "{{{}}}",
                pairs
                    .iter()
                    .map(|(k, v)| format!("{k}={}", v.to_attribute_text()))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            AttrValue::Bytes(b) => format!("<bytes {}>", hex(b)),
            AttrValue::Unsupported(reason) => format!("<unsupported {reason}>"),
        }
    }
}

/// `Span.Kind`（`trace.proto` `enum SpanKind`）。
///
/// [`SpanKind::Unknown`] 与 [`SpanKind::Unspecified`] 是**两个事实**：前者是
/// 「出现了 0..=5 之外的编号」，后者是「显式声明未指定」（或键缺席）。
/// 把前者回落成后者就是把「不认识」读成「零值」，正是 `JPA-03-009 §16.4`
/// 与风险表禁止的。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum SpanKind {
    /// `SPAN_KIND_UNSPECIFIED = 0`
    #[default]
    Unspecified,
    /// `SPAN_KIND_INTERNAL = 1`
    Internal,
    /// `SPAN_KIND_SERVER = 2`
    Server,
    /// `SPAN_KIND_CLIENT = 3`
    Client,
    /// `SPAN_KIND_PRODUCER = 4`
    Producer,
    /// `SPAN_KIND_CONSUMER = 5`
    Consumer,
    /// 规范之外的编号（不回落零值）
    Unknown,
}

impl SpanKind {
    /// 全部取值（升序，基数测试用）。
    pub const ALL: [SpanKind; 7] = [
        SpanKind::Unspecified,
        SpanKind::Internal,
        SpanKind::Server,
        SpanKind::Client,
        SpanKind::Producer,
        SpanKind::Consumer,
        SpanKind::Unknown,
    ];

    /// 编号 → 档位。
    pub fn from_num(n: u64) -> Self {
        match n {
            0 => SpanKind::Unspecified,
            1 => SpanKind::Internal,
            2 => SpanKind::Server,
            3 => SpanKind::Client,
            4 => SpanKind::Producer,
            5 => SpanKind::Consumer,
            _ => SpanKind::Unknown,
        }
    }

    /// 规范枚举名 → 档位（proto3 JSON 允许写名字）。
    pub fn from_name(name: &str) -> Self {
        match name {
            "SPAN_KIND_UNSPECIFIED" | "UNSPECIFIED" => SpanKind::Unspecified,
            "SPAN_KIND_INTERNAL" | "INTERNAL" => SpanKind::Internal,
            "SPAN_KIND_SERVER" | "SERVER" => SpanKind::Server,
            "SPAN_KIND_CLIENT" | "CLIENT" => SpanKind::Client,
            "SPAN_KIND_PRODUCER" | "PRODUCER" => SpanKind::Producer,
            "SPAN_KIND_CONSUMER" | "CONSUMER" => SpanKind::Consumer,
            _ => SpanKind::Unknown,
        }
    }

    /// 稳定标签（落库与报告用，不受 `Debug` 派生影响）。
    pub const fn as_str(&self) -> &'static str {
        match self {
            SpanKind::Unspecified => "UNSPECIFIED",
            SpanKind::Internal => "INTERNAL",
            SpanKind::Server => "SERVER",
            SpanKind::Client => "CLIENT",
            SpanKind::Producer => "PRODUCER",
            SpanKind::Consumer => "CONSUMER",
            SpanKind::Unknown => "UNKNOWN",
        }
    }

    /// 是否属于规范声明的五种角色（`JPA-03-009 §6.3`：INTERNAL/SERVER/CLIENT/PRODUCER/CONSUMER）。
    pub const fn is_supported_role(&self) -> bool {
        matches!(
            self,
            SpanKind::Internal
                | SpanKind::Server
                | SpanKind::Client
                | SpanKind::Producer
                | SpanKind::Consumer
        )
    }
}

/// `Status.StatusCode`（`trace.proto`）。同样区分「未给」与「规范外编号」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusCode {
    /// `STATUS_CODE_UNSET = 0`
    Unset,
    /// `STATUS_CODE_OK = 1`
    Ok,
    /// `STATUS_CODE_ERROR = 2`
    Error,
    /// 规范之外的编号
    Unknown(u8),
}

impl StatusCode {
    /// 编号 → 档位。
    pub const fn from_code(code: u8) -> Self {
        match code {
            0 => StatusCode::Unset,
            1 => StatusCode::Ok,
            2 => StatusCode::Error,
            other => StatusCode::Unknown(other),
        }
    }

    /// 稳定标签。
    pub fn label(&self) -> String {
        match self {
            StatusCode::Unset => "UNSET".to_string(),
            StatusCode::Ok => "OK".to_string(),
            StatusCode::Error => "ERROR".to_string(),
            StatusCode::Unknown(code) => format!("UNKNOWN({code})"),
        }
    }
}

/// `Span.Event`（`trace.proto`）。
#[derive(Debug, Clone, Default)]
pub struct SpanEvent {
    /// 事件时间（缺失为 `None`，不读 0）
    pub time_unix_ns: Option<u64>,
    /// 事件名
    pub name: String,
    /// 事件属性
    pub attributes: BTreeMap<String, AttrValue>,
}

/// `Span.Link`（`trace.proto`）。
///
/// `JPA-03-009 §6.8`：Link 表示非父子关系，**不得**被强行转换成 parent-child，
/// 因此这里保留 linked trace/span 的原始字节，不合并进父链字段。
#[derive(Debug, Clone, Default)]
pub struct SpanLink {
    /// 被链接的 traceId（原始字节）
    pub trace_id: Vec<u8>,
    /// 被链接的 spanId（原始字节）
    pub span_id: Vec<u8>,
    /// Link 属性
    pub attributes: BTreeMap<String, AttrValue>,
}

/// 标识的**书写风格**。
///
/// 这不是装饰：`JPA-03-009 §6.4` 只规定 OTLP/JSON 用 base64，而本仓库的
/// GD-P20 合成夹具用的是 hex。两种都必须能解，但必须**分开计数**——
/// golden 的 `id_style` 逐项就是这一计数（GD-P25 `{base64: 180}`、
/// GD-P20 `{hex: 8}`）。把 hex 当成 base64 猜解会得到长度不符的字节，
/// 恰好证明「能解」不等于「解对了」。
///
/// 判序必须 **hex 先于 base64**：32 位 hex 串同时是合法的 base64 字母表，
/// 先猜 base64 会把风格判错（`otlp-census.py::_json_id` 同源口径）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IdStyle {
    /// 键缺席或空串（不等于零值）
    #[default]
    Absent,
    /// protobuf 臂的原始 bytes 字段（长度已校验）
    Bytes,
    /// base64（OTLP/JSON 规范写法）
    Base64,
    /// 十六进制（本仓库 GD-P20 的写法，也是 W3C trace-context 的展示形式）
    Hex,
    /// 给了但解不出来（非字符串、长度不符、base64 非法字符）
    Invalid,
}

impl IdStyle {
    /// 全部取值（升序，基数测试用）。
    pub const ALL: [IdStyle; 5] = [
        IdStyle::Absent,
        IdStyle::Bytes,
        IdStyle::Base64,
        IdStyle::Hex,
        IdStyle::Invalid,
    ];

    /// 稳定标签（落库 / 报告 / 与 census 字面对账）。
    pub const fn as_str(&self) -> &'static str {
        match self {
            IdStyle::Absent => "absent",
            IdStyle::Bytes => "bytes",
            IdStyle::Base64 => "base64",
            IdStyle::Hex => "hex",
            IdStyle::Invalid => "invalid",
        }
    }
}

/// 一个 `Span`。
#[derive(Debug, Clone, Default)]
pub struct Span {
    /// traceId 原始字节（§6.4 要求保留二进制语义）
    pub trace_id: Vec<u8>,
    /// spanId 原始字节
    pub span_id: Vec<u8>,
    /// `None` = 根 Span 或父未给出；「父存在但不在本批数据里」由调用方按集合判定
    /// （`orphan_parent_span_count`），本类型**不**伪造父、也**不**补虚拟根。
    pub parent_span_id: Option<Vec<u8>>,
    /// Span 名
    pub name: String,
    /// 角色
    pub kind: SpanKind,
    /// 开始时间；缺失就是缺失（`JPA-03-009 §6.5`）
    pub start_unix_ns: Option<u64>,
    /// 结束时间
    pub end_unix_ns: Option<u64>,
    /// 属性（键原文保留，未知值显式 `Unsupported`）
    pub attributes: BTreeMap<String, AttrValue>,
    /// 事件
    pub events: Vec<SpanEvent>,
    /// 显式链接
    pub links: Vec<SpanLink>,
    /// Status 码（未给为 `None`）
    pub status_code: Option<u8>,
    /// `dropped_attributes_count` 等「来源自报丢失数」（`JPA-03-009 §12.4`）
    pub dropped_attributes_count: Option<u64>,
    /// 自报丢失的事件数
    pub dropped_events_count: Option<u64>,
    /// 自报丢失的链接数
    pub dropped_links_count: Option<u64>,
    /// 规范里未出现的字段号个数（含子消息内部的未知字段）
    pub unknown_field_count: usize,
    /// `AnyValue` 落进 `Unsupported` 的个数
    pub unsupported_value_count: usize,
    /// traceId 的书写风格（由解码臂赋值，census 的 `id_style` 同源）
    pub id_style: IdStyle,
}

impl Span {
    /// 取属性。
    pub fn attr(&self, key: &str) -> Option<&AttrValue> {
        self.attributes.get(key)
    }

    /// 线程名属性。
    ///
    /// 两条键并列查：`thread.name` 是 OTel 语义约定名（GD-P20 用），
    /// `jpa.thread` 是 POC-12 自产导出器用的私有名。只认一条会让同一份清单器
    /// 对两批夹具给出不可比的数（census 的 `THREAD_NAME_KEYS` 同源）。
    pub fn thread_name(&self) -> Option<&str> {
        ["thread.name", "jpa.thread"]
            .iter()
            .find_map(|key| self.attr(key).and_then(AttrValue::as_str))
    }

    /// 线程 ID 属性（与 `thread_name` 同一并列口径）。
    pub fn thread_id(&self) -> Option<i64> {
        ["thread.id", "jpa.tid"]
            .iter()
            .find_map(|key| self.attr(key).and_then(AttrValue::as_i64))
    }

    /// 上下文传播方式（POC-12 私有属性，S1/S6 判定的输入）。
    pub fn propagation(&self) -> Option<&str> {
        self.attr("jpa.propagation").and_then(AttrValue::as_str)
    }

    /// traceId 的十六进制展示形式。
    pub fn trace_hex(&self) -> String {
        hex(&self.trace_id)
    }

    /// spanId 的十六进制展示形式。
    pub fn span_hex(&self) -> String {
        hex(&self.span_id)
    }

    /// 父 spanId 的十六进制；无父为 `None`。
    pub fn parent_hex(&self) -> Option<String> {
        self.parent_span_id.as_deref().map(hex)
    }

    /// 是否声明为根 Span（无父字段）。
    pub fn is_root(&self) -> bool {
        self.parent_span_id.is_none()
    }

    /// 结束时间早于开始时间（§6.5 要求标异常、**不得静默修正**）。
    ///
    /// 任一缺失时返回 `false`：那不是「倒置」，是「不知道」。
    pub fn ends_before_start(&self) -> bool {
        match (self.start_unix_ns, self.end_unix_ns) {
            (Some(start), Some(end)) => end < start,
            _ => false,
        }
    }

    /// 必需字段是否齐备（`§6.4` 校验面：长度 16 / 8）。
    pub fn required_fields_ok(&self) -> bool {
        self.trace_id.len() == TRACE_ID_LEN && self.span_id.len() == SPAN_ID_LEN
    }
}

/// 规范要求的 traceId 字节数（`JPA-03-009 §6.4`）。
pub const TRACE_ID_LEN: usize = 16;

/// 规范要求的 spanId 字节数。
pub const SPAN_ID_LEN: usize = 8;

/// `Resource`（`common.proto`）。
#[derive(Debug, Clone, Default)]
pub struct Resource {
    /// Resource 属性（§5.4 必须全部保留，未知属性不得静默删除）
    pub attributes: BTreeMap<String, AttrValue>,
    /// 来源自报的 `dropped_attributes_count`（§12.4）；缺省为 `None`，不读 0
    pub dropped_attributes_count: Option<u64>,
    /// 未知字段数
    pub unknown_field_count: usize,
}

/// `ScopeSpans`（`trace.proto`）。
#[derive(Debug, Clone, Default)]
pub struct ScopeSpans {
    /// `InstrumentationScope.name`
    pub scope_name: String,
    /// `InstrumentationScope.version`
    pub scope_version: String,
    /// 本 scope 下的 Span
    pub spans: Vec<Span>,
    /// 未知字段数
    pub unknown_field_count: usize,
}

/// 一份 `ExportTraceServiceRequest`（顶层可重复，故解码结果是 `Vec`）。
#[derive(Debug, Clone, Default)]
pub struct ExportTrace {
    /// Resource
    pub resource: Resource,
    /// scopeSpans（可多个）
    pub scopes: Vec<ScopeSpans>,
    /// schemaUrl
    pub schema_url: String,
    /// 未知字段数
    pub unknown_field_count: usize,
}

impl ExportTrace {
    /// 扁平化取全部 Span。
    pub fn spans(&self) -> Vec<&Span> {
        self.scopes.iter().flat_map(|s| s.spans.iter()).collect()
    }

    /// Span 总数。
    pub fn span_count(&self) -> usize {
        self.scopes.iter().map(|s| s.spans.len()).sum()
    }

    /// 文档级 + 各层的未知字段合计。
    pub fn unknown_total(&self) -> usize {
        self.unknown_field_count
            + self.resource.unknown_field_count
            + self
                .scopes
                .iter()
                .map(|s| s.unknown_field_count)
                .sum::<usize>()
            + self
                .spans()
                .iter()
                .map(|s| s.unknown_field_count)
                .sum::<usize>()
    }

    /// 未识别 `AnyValue` 合计。
    pub fn unsupported_total(&self) -> usize {
        self.spans().iter().map(|s| s.unsupported_value_count).sum()
    }
}

// ============================================================ protobuf 解码

fn as_string(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// `startTimeUnixNano` / `endTimeUnixNano` 的规范线型是 `fixed64`，
/// 但 proto3 解析器**允许** varint 编码（非 packed 的老导出器就这么写）。
/// 因此两种都接受，其它线型视为读不通。
fn as_time(v: &WireVal) -> Option<u64> {
    match v {
        WireVal::Fixed64(a) => Some(u64::from_le_bytes(*a)),
        WireVal::Varint(x) => Some(*x),
        _ => None,
    }
}

fn need_id(v: &WireVal, field: &'static str, want: usize) -> Result<Vec<u8>, DecodeError> {
    let WireVal::Len(b) = v else {
        return Err(DecodeError::UnsupportedValue(field));
    };
    if b.len() != want {
        return Err(DecodeError::BadIdLength {
            field,
            got: b.len(),
        });
    }
    Ok(b.clone())
}

/// `AnyValue`：七个规范分支齐全（`common.proto`），其余落 `Unsupported` 并计上。
fn read_any_value(r: &Reader<'_>, buf: &[u8]) -> Result<(AttrValue, usize), DecodeError> {
    let mut sub = r.sub(buf)?;
    let mut out = AttrValue::Unsupported("empty-any-value".into());
    let mut unknown = 0usize;
    while let Some(f) = sub.next_field()? {
        match (f.num, f.val) {
            (any_value_field::STRING, WireVal::Len(b)) => out = AttrValue::Str(as_string(&b)),
            (any_value_field::BOOL, WireVal::Varint(v)) => out = AttrValue::Bool(v != 0),
            (any_value_field::INT, WireVal::Varint(v)) => out = AttrValue::Int(v as i64),
            (any_value_field::DOUBLE, WireVal::Fixed64(a)) => {
                out = AttrValue::Double(f64::from_le_bytes(a));
            }
            (any_value_field::ARRAY, WireVal::Len(inner)) => {
                // ArrayValue.values = 1（可重复）
                let mut arr = Vec::new();
                let mut ar = sub.sub(&inner)?;
                while let Some(af) = ar.next_field()? {
                    if let (values_field::VALUES, WireVal::Len(ib)) = (af.num, af.val) {
                        let (v, u) = read_any_value(&ar, &ib)?;
                        unknown += u;
                        arr.push(v);
                    } else {
                        unknown += 1;
                    }
                }
                out = AttrValue::Array(arr);
            }
            (any_value_field::KVLIST, WireVal::Len(inner)) => {
                // KeyValueList.values = 1，元素是 KeyValue
                let mut pairs = Vec::new();
                let mut kr = sub.sub(&inner)?;
                while let Some(kf) = kr.next_field()? {
                    if let (values_field::VALUES, WireVal::Len(kb)) = (kf.num, kf.val) {
                        let (k, v, u) = read_key_value(&kr, &kb)?;
                        unknown += u;
                        pairs.push((k, v));
                    } else {
                        unknown += 1;
                    }
                }
                out = AttrValue::KvList(pairs);
            }
            (any_value_field::BYTES, WireVal::Len(b)) => out = AttrValue::Bytes(b),
            // 未知线型（3/4/6/7）与未知字段号一律计上，不静默丢弃
            (_, WireVal::Invalid { .. }) => unknown += 1,
            _ => unknown += 1,
        }
    }
    Ok((out, unknown))
}

/// `KeyValue`：`key = 1`，`value = 2`。
///
/// OTLP 的 `repeated KeyValue attributes` 是**内联重复**（同一个字段号出现多次），
/// 不是容器包裹——把它当容器会整片丢属性（census 的同名注释也写了这条）。
fn read_key_value(r: &Reader<'_>, buf: &[u8]) -> Result<(String, AttrValue, usize), DecodeError> {
    let mut sub = r.sub(buf)?;
    let mut key = String::new();
    let mut val = AttrValue::Unsupported("missing-value".into());
    let mut unknown = 0usize;
    while let Some(f) = sub.next_field()? {
        match (f.num, f.val) {
            (key_value_field::KEY, WireVal::Len(b)) => key = as_string(&b),
            (key_value_field::VALUE, WireVal::Len(inner)) => {
                let (v, u) = read_any_value(&sub, &inner)?;
                unknown += u;
                val = v;
            }
            _ => unknown += 1,
        }
    }
    Ok((key, val, unknown))
}

fn read_attributes(
    r: &Reader<'_>,
    holder: &mut Span,
    bodies: Vec<Vec<u8>>,
) -> Result<(), DecodeError> {
    for b in bodies {
        let (k, v, u) = read_key_value(r, &b)?;
        holder.unknown_field_count += u;
        if v.is_unsupported() {
            holder.unsupported_value_count += 1;
        }
        holder.attributes.insert(k, v);
    }
    Ok(())
}

/// `Span`（`trace.proto`）。
///
/// 字段号一律引用 [`span_field`] 常量，不在 match 里写裸数字——裸数字是首轮
/// 错表能「自洽地全错」的土壤。
fn read_span(r: &Reader<'_>, buf: &[u8]) -> Result<Span, DecodeError> {
    let mut sub = r.sub(buf)?;
    let mut s = Span::default();
    // 属性/事件/链接的体先收集：`repeated` 的出现顺序与嵌套 reader 的借用期
    // 无必然关系，二次解析才能把子消息里的未知字段归到正确的 Span 上。
    let mut pending_attrs = Vec::new();
    let mut pending_events = Vec::new();
    let mut pending_links = Vec::new();
    while let Some(f) = sub.next_field()? {
        let num = f.num;
        match (num, f.val) {
            (n, v) if n == span_field::TRACE_ID => {
                s.trace_id = need_id(&v, "trace_id", TRACE_ID_LEN)?
            }
            (n, v) if n == span_field::SPAN_ID => s.span_id = need_id(&v, "span_id", SPAN_ID_LEN)?,
            (n, WireVal::Len(b)) if n == span_field::PARENT_SPAN_ID => {
                // proto3 的空 bytes == 未给出：按 `JPA-03-009 §6.4`「空值与无效
                // 标识」口径，空父不等于「父是 0000…」。
                if !b.is_empty() {
                    s.parent_span_id = Some(b);
                }
            }
            (n, WireVal::Len(b)) if n == span_field::NAME => s.name = as_string(&b),
            (n, WireVal::Varint(_)) if n == span_field::TRACE_STATE => {} // 接受但不使用
            (n, WireVal::Varint(n2)) if n == span_field::KIND => s.kind = SpanKind::from_num(n2),
            (n, v) if n == span_field::START_TIME_UNIX_NANO => s.start_unix_ns = as_time(&v),
            (n, v) if n == span_field::END_TIME_UNIX_NANO => s.end_unix_ns = as_time(&v),
            (n, WireVal::Len(b)) if n == span_field::ATTRIBUTES => pending_attrs.push(b),
            (n, WireVal::Varint(v)) if n == span_field::DROPPED_ATTRIBUTES_COUNT => {
                s.dropped_attributes_count = Some(v);
            }
            (n, WireVal::Len(b)) if n == span_field::EVENTS => pending_events.push(b),
            (n, WireVal::Varint(v)) if n == span_field::DROPPED_EVENTS_COUNT => {
                s.dropped_events_count = Some(v);
            }
            (n, WireVal::Len(b)) if n == span_field::LINKS => pending_links.push(b),
            (n, WireVal::Varint(v)) if n == span_field::DROPPED_LINKS_COUNT => {
                s.dropped_links_count = Some(v);
            }
            (n, WireVal::Len(b)) if n == span_field::STATUS => {
                // Status：`message = 2`，`code = 3`（无字段号 1）
                let mut sr = sub.sub(&b)?;
                while let Some(sf) = sr.next_field()? {
                    match sf.num {
                        status_field::CODE => {
                            if let WireVal::Varint(c) = sf.val {
                                s.status_code = Some(c as u8);
                            } else {
                                s.unknown_field_count += 1;
                            }
                        }
                        // status.message 本轮不进统一事件模型，但**不得**计成未知：
                        // 它是规范字段，丢了它是实现取舍而不是数据事实。
                        status_field::MESSAGE => {}
                        _ => s.unknown_field_count += 1,
                    }
                }
            }
            (n, WireVal::Varint(_)) if n == span_field::FLAGS => {} // flags（OTLP 1.9+）
            // 兜底：既包含未知字段号，也包含**号对但线型不符**的情况。
            // 后者按 §18.2 第 3 条同样计未知——它比「字段不存在」更危险，
            // 因为误读会产出看起来合理的零值。
            _ => s.unknown_field_count += 1,
        }
    }
    read_attributes(&sub, &mut s, pending_attrs)?;
    for b in pending_events {
        let mut er = sub.sub(&b)?;
        let mut ev = SpanEvent::default();
        let mut ea = Vec::new();
        while let Some(f) = er.next_field()? {
            match (f.num, f.val) {
                (n, WireVal::Fixed64(a)) if n == span_event_field::TIME_UNIX_NANO => {
                    ev.time_unix_ns = Some(u64::from_le_bytes(a));
                }
                (n, WireVal::Varint(v)) if n == span_event_field::TIME_UNIX_NANO => {
                    ev.time_unix_ns = Some(v);
                }
                (n, WireVal::Len(x)) if n == span_event_field::NAME => ev.name = as_string(&x),
                (n, WireVal::Len(x)) if n == span_event_field::ATTRIBUTES => ea.push(x),
                (n, WireVal::Varint(_)) if n == span_event_field::DROPPED_ATTRIBUTES_COUNT => {}
                _ => s.unknown_field_count += 1,
            }
        }
        for x in ea {
            let (k, v, u) = read_key_value(&er, &x)?;
            s.unknown_field_count += u;
            ev.attributes.insert(k, v);
        }
        s.events.push(ev);
    }
    for b in pending_links {
        let mut lr = sub.sub(&b)?;
        let mut lk = SpanLink::default();
        let mut la = Vec::new();
        while let Some(f) = lr.next_field()? {
            match (f.num, f.val) {
                (n, WireVal::Len(x)) if n == span_link_field::TRACE_ID => lk.trace_id = x,
                (n, WireVal::Len(x)) if n == span_link_field::SPAN_ID => lk.span_id = x,
                (n, WireVal::Len(_)) if n == span_link_field::TRACE_STATE => {}
                (n, WireVal::Len(x)) if n == span_link_field::ATTRIBUTES => la.push(x),
                (n, WireVal::Varint(_))
                    if n == span_link_field::DROPPED_ATTRIBUTES_COUNT
                        || n == span_link_field::FLAGS => {}
                _ => s.unknown_field_count += 1,
            }
        }
        for x in la {
            let (k, v, u) = read_key_value(&lr, &x)?;
            s.unknown_field_count += u;
            lk.attributes.insert(k, v);
        }
        s.links.push(lk);
    }
    // 两臂都能走到这里说明 id 长度已校验：protobuf 臂的原始 bytes 就是 `Bytes` 风格。
    s.id_style = IdStyle::Bytes;
    Ok(s)
}

/// 解 `ExportTraceServiceRequest`（OTLP/Protobuf 臂）。
///
/// 顶层可重复出现多个 `resourceSpans`，每个产出一个 [`ExportTrace`]。
/// 返回 `Err` 的只有「线型层面读不通」；单条 Span 的必需字段缺失也在 `Err` 之列，
/// 因为 protobuf 臂无法像 JSON 那样把一条畸形 Span 从字节流里干净地摘出去
/// （长度前缀坏了就不知道下一条从哪开始）——这与 JSON 臂的逐条拒收是两种事实，
/// 两侧口径各自写在 `json.rs` 与本函数上。
pub fn decode_protobuf(bytes: &[u8]) -> Result<Vec<ExportTrace>, DecodeError> {
    let mut r = Reader::new(bytes);
    let mut out = Vec::new();
    let mut top_unknown = 0usize;
    let mut rs_bodies = Vec::new();
    while let Some(f) = r.next_field()? {
        match (f.num, f.val) {
            (n, WireVal::Len(b)) if n == request_field::RESOURCE_SPANS => rs_bodies.push(b),
            _ => top_unknown += 1,
        }
    }
    for b in rs_bodies {
        let mut er = r.sub(&b)?;
        let mut e = ExportTrace {
            unknown_field_count: top_unknown,
            ..Default::default()
        };
        let mut scope_bodies = Vec::new();
        while let Some(f) = er.next_field()? {
            match (f.num, f.val) {
                (n, WireVal::Len(x)) if n == resource_spans_field::RESOURCE => {
                    // Resource.attributes = 1（repeated KeyValue）
                    let mut rr = er.sub(&x)?;
                    let mut attrs = Vec::new();
                    while let Some(rf) = rr.next_field()? {
                        match (rf.num, rf.val) {
                            (k, WireVal::Len(ab)) if k == resource_field::ATTRIBUTES => {
                                attrs.push(ab);
                            }
                            (k, WireVal::Varint(v))
                                if k == resource_field::DROPPED_ATTRIBUTES_COUNT =>
                            {
                                e.resource.dropped_attributes_count = Some(v);
                            }
                            _ => e.resource.unknown_field_count += 1,
                        }
                    }
                    for ab in attrs {
                        let (k, v, u) = read_key_value(&rr, &ab)?;
                        e.resource.unknown_field_count += u;
                        e.resource.attributes.insert(k, v);
                    }
                }
                (n, WireVal::Len(x)) if n == resource_spans_field::SCOPE_SPANS => {
                    scope_bodies.push(x);
                }
                (n, WireVal::Len(x)) if n == resource_spans_field::SCHEMA_URL => {
                    e.schema_url = as_string(&x);
                }
                _ => e.unknown_field_count += 1,
            }
        }
        for sb in scope_bodies {
            let mut sr = er.sub(&sb)?;
            let mut sc = ScopeSpans::default();
            let mut span_bodies = Vec::new();
            while let Some(f) = sr.next_field()? {
                match (f.num, f.val) {
                    (n, WireVal::Len(x)) if n == scope_spans_field::SCOPE => {
                        // InstrumentationScope：name = 1，version = 2
                        let mut ir = sr.sub(&x)?;
                        while let Some(ift) = ir.next_field()? {
                            match (ift.num, ift.val) {
                                (k, WireVal::Len(nb)) if k == scope_field::NAME => {
                                    sc.scope_name = as_string(&nb);
                                }
                                (k, WireVal::Len(vb)) if k == scope_field::VERSION => {
                                    sc.scope_version = as_string(&vb);
                                }
                                // scope 的 attributes / droppedAttributesCount 本轮不使用，
                                // 但它们是规范字段：接受而非计未知。
                                (k, WireVal::Len(_)) if k == scope_field::ATTRIBUTES => {}
                                (k, WireVal::Varint(_))
                                    if k == scope_field::DROPPED_ATTRIBUTES_COUNT => {}
                                _ => sc.unknown_field_count += 1,
                            }
                        }
                    }
                    (n, WireVal::Len(x)) if n == scope_spans_field::SPANS => span_bodies.push(x),
                    (n, WireVal::Len(_)) if n == scope_spans_field::SCHEMA_URL => {}
                    _ => sc.unknown_field_count += 1,
                }
            }
            for x in span_bodies {
                sc.spans.push(read_span(&sr, &x)?);
            }
            e.scopes.push(sc);
        }
        out.push(e);
    }
    Ok(out)
}

/// 测试侧的 protobuf 写入器（号码表的**独立**构造面）。
///
/// 刻意**不**复用 `Reader` 的任何读码，也不复用 `poc` 侧的拼装函数：写码与
/// 读码同源会让号码表测试变成自证（首轮缺陷 D-98 正是这么躲过检查的）。
///
/// 单独成 `pub(crate)` 模块而不是留在 `tests` 里，是为了让 `detector.rs` 的
/// 负样本共用同一份「合法帧」定义——两处各拼一遍会让两处的合法输入长得不一样，
/// 而识别门槛的对照恰恰依赖「同一个字节序列在号码表侧合法、在检测侧必须认领」。
#[cfg(test)]
pub(crate) mod testmsg {
    use super::*;

    /// varint 编码（与 `Reader::varint` 对称）。
    pub fn varint(mut v: u64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let byte = (v & 0x7F) as u8;
            v >>= 7;
            out.push(if v == 0 { byte } else { byte | 0x80 });
            if v == 0 {
                return out;
            }
        }
    }

    /// tag = (字段号 << 3) | 线型。
    pub fn tag(num: u32, wire: u8) -> Vec<u8> {
        varint((u64::from(num) << 3) | u64::from(wire))
    }

    /// length-delimited 字段（线型 2）。
    pub fn lened(num: u32, body: &[u8]) -> Vec<u8> {
        let mut out = tag(num, 2);
        out.extend(varint(body.len() as u64));
        out.extend_from_slice(body);
        out
    }

    /// varint 字段（线型 0）。
    pub fn num(num: u32, v: u64) -> Vec<u8> {
        let mut out = tag(num, 0);
        out.extend(varint(v));
        out
    }

    /// fixed64 字段（线型 1）。
    pub fn fixed64(num: u32, v: u64) -> Vec<u8> {
        let mut out = tag(num, 1);
        out.extend(v.to_le_bytes());
        out
    }

    /// 把一条 Span 体逐层包成合法的 `ExportTraceServiceRequest`：
    /// `Span` → `ScopeSpans.spans = 2` → `ResourceSpans.scope_spans = 2` →
    /// `ExportTraceServiceRequest.resource_spans = 1`。每层都必须带自己的长度前缀。
    pub fn export_of(span_body: &[u8]) -> Vec<u8> {
        let scope_spans = lened(scope_spans_field::SPANS, span_body);
        let resource_spans = lened(resource_spans_field::SCOPE_SPANS, &scope_spans);
        lened(request_field::RESOURCE_SPANS, &resource_spans)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::testmsg::{export_of, fixed64, lened, num, tag};

    /// 手工拼一条 Span：`traceId = 16×0xAB`、`spanId = 8×0xCD`、`name = "s"`、
    /// `kind = SERVER`、`attributes = 1`（`k`/`v=42`）、`events = 1`、`links = 1`、
    /// `status.code = 2`、`droppedLinksCount = 7`（规范号 14）。
    fn tagged_span() -> Vec<u8> {
        // AnyValue{ intValue = 3 }: varint 42
        let any_int = num(any_value_field::INT, 42);
        // KeyValue{ key = 1, value = 2 }
        let kv = {
            let mut body = lened(key_value_field::KEY, b"k");
            body.extend(lened(key_value_field::VALUE, &any_int));
            body
        };
        // Event{ time_unix_nano = 1 (fixed64), name = 2 }
        let ev = {
            let mut body = fixed64(span_event_field::TIME_UNIX_NANO, 1);
            body.extend(lened(span_event_field::NAME, b"exception"));
            body
        };
        // Link{ trace_id = 1, span_id = 2 }
        let lk = {
            let mut body = lened(span_link_field::TRACE_ID, &[0xAB; 16]);
            body.extend(lened(span_link_field::SPAN_ID, &[0xCD; 8]));
            body
        };
        // Status{ message = 2, code = 3 }
        let st = {
            let mut body = lened(status_field::MESSAGE, b"boom");
            body.extend(num(status_field::CODE, 2));
            body
        };
        let mut span = lened(span_field::TRACE_ID, &[0xAB; 16]);
        span.extend(lened(span_field::SPAN_ID, &[0xCD; 8]));
        span.extend(lened(span_field::NAME, b"s"));
        span.extend(num(span_field::KIND, 2)); // SERVER
        span.extend(lened(span_field::ATTRIBUTES, &kv));
        span.extend(lened(span_field::EVENTS, &ev));
        span.extend(lened(span_field::LINKS, &lk));
        span.extend(lened(span_field::STATUS, &st));
        span.extend(num(span_field::DROPPED_LINKS_COUNT, 7));
        span
    }

    /// **号码表锚点**：9/11/13/15 必须各归其位，规范字段一个都不许落进未知。
    /// 这条测试是 D-98 的直接反证面。
    #[test]
    fn field_numbers_land_attributes_events_links_status() {
        let doc = export_of(&tagged_span());
        let traces = decode_protobuf(&doc).expect("解码应成功");
        assert_eq!(traces.len(), 1);
        let got = &traces[0].spans()[0];
        assert_eq!(got.name, "s");
        assert_eq!(got.kind, SpanKind::Server);
        assert_eq!(got.attributes.len(), 1, "attributes = 9 必须被读到");
        assert_eq!(got.attr("k"), Some(&AttrValue::Int(42)));
        assert_eq!(got.events.len(), 1, "events = 11");
        assert_eq!(got.events[0].name, "exception");
        assert_eq!(got.events[0].time_unix_ns, Some(1));
        assert_eq!(got.links.len(), 1, "links = 13");
        assert_eq!(got.status_code, Some(2), "status = 15 且 code = 3");
        assert_eq!(got.dropped_links_count, Some(7), "droppedLinksCount = 14");
        assert_eq!(got.unknown_field_count, 0, "规范字段一个都不许落进未知");
        assert_eq!(got.unsupported_value_count, 0);
        assert_eq!(traces[0].unknown_total(), 0, "逐层都不许有未知");
    }

    /// 与上例同形，但把 `attributes` 写成首轮缺陷号 14 —— 该号在规范里是
    /// `dropped_links_count`（varint），因此这是「号对但线型不符」：属性必须为空、
    /// 且该字段必须被计成未知（**不得**回落成「没有属性」）。
    #[test]
    fn first_round_defect_number_surfaces_as_unknown_not_empty_attrs() {
        let any_int = num(any_value_field::INT, 42);
        let mut kv = lened(key_value_field::KEY, b"k");
        kv.extend(lened(key_value_field::VALUE, &any_int));

        let mut span = lened(span_field::TRACE_ID, &[0xAB; 16]);
        span.extend(lened(span_field::SPAN_ID, &[0xCD; 8]));
        // 缺陷写法：attributes 写成 14（线型 2，与规范号 14 的 varint 不符）
        span.extend(lened(14, &kv));

        let doc = export_of(&span);
        let traces = decode_protobuf(&doc).expect("线型自洽，不应整份判废");
        let got = &traces[0].spans()[0];
        assert!(
            got.attributes.is_empty(),
            "缺陷号不得被当成 attributes 读出来"
        );
        assert_eq!(
            got.unknown_field_count, 1,
            "缺陷号必须留下「这里有我不认识的东西」的证据"
        );
    }

    /// 真正的未知字段号（规范表里没有的 100）同样计未知，不判废整份文档。
    #[test]
    fn numbers_outside_the_table_are_kept_as_unknown_not_rejected() {
        let mut span = lened(span_field::TRACE_ID, &[0xAB; 16]);
        span.extend(lened(span_field::SPAN_ID, &[0xCD; 8]));
        span.extend(lened(100, b"future-field"));
        let traces = decode_protobuf(&export_of(&span)).expect("未知字段不判废");
        let got = &traces[0].spans()[0];
        assert_eq!(got.unknown_field_count, 1);
        assert!(got.required_fields_ok());
    }

    /// 容器层（ResourceSpans / ScopeSpans）的未知字段号也要进合计——
    /// GD-P29 的 `unknown_fields.container_level == 2` 就是这个面。
    #[test]
    fn container_level_unknown_fields_roll_up() {
        // ResourceSpans 里塞一个未来字段号 9
        let rs = {
            let mut body = lened(
                resource_spans_field::SCOPE_SPANS,
                &lened(scope_spans_field::SPANS, &{
                    let mut s = lened(span_field::TRACE_ID, &[0xAB; 16]);
                    s.extend(lened(span_field::SPAN_ID, &[0xCD; 8]));
                    s
                }),
            );
            body.extend(lened(9, b"future-container"));
            body
        };
        let doc = lened(request_field::RESOURCE_SPANS, &rs);
        let traces = decode_protobuf(&doc).expect("容器层未知不判废");
        assert_eq!(traces[0].unknown_field_count, 1);
        assert_eq!(traces[0].span_count(), 1);
        assert_eq!(traces[0].unknown_total(), 1);
    }

    /// 空 `parentSpanId` 是「未给出」，不是「父 = 0000…」。census 的 `_pb_ids`
    /// 同样把空值当 absent，因此两侧对根 Span 的计数才可比（GD-P25 root=90）。
    #[test]
    fn empty_parent_span_id_is_root_not_zero_id() {
        let mut span = lened(span_field::TRACE_ID, &[0xAB; 16]);
        span.extend(lened(span_field::SPAN_ID, &[0xCD; 8]));
        span.extend(lened(span_field::PARENT_SPAN_ID, b""));
        let traces = decode_protobuf(&export_of(&span)).expect("空父是合法 proto3 缺省");
        let got = &traces[0].spans()[0];
        assert!(got.is_root(), "空 parent 必须按根处理");
        assert_eq!(got.parent_hex(), None);
    }

    /// 时间戳两种线型都接受（规范 fixed64 / 老导出器 varint），
    /// 但长度不符的 fixed 值不得被当成时间。
    #[test]
    fn times_accept_fixed64_and_varint() {
        let fixed = {
            let mut s = lened(span_field::TRACE_ID, &[0xAB; 16]);
            s.extend(lened(span_field::SPAN_ID, &[0xCD; 8]));
            s.extend(fixed64(span_field::START_TIME_UNIX_NANO, 1_700));
            s.extend(num(span_field::END_TIME_UNIX_NANO, 1_900)); // varint 臂
            s
        };
        let traces = decode_protobuf(&export_of(&fixed)).expect("两种线型都要接受");
        let got = &traces[0].spans()[0];
        assert_eq!(got.start_unix_ns, Some(1_700));
        assert_eq!(got.end_unix_ns, Some(1_900));
        assert!(!got.ends_before_start());

        // 结束早于开始：只标异常，不静默修正（§6.5）
        let swapped = {
            let mut s = lened(span_field::TRACE_ID, &[0xAB; 16]);
            s.extend(lened(span_field::SPAN_ID, &[0xCD; 8]));
            s.extend(fixed64(span_field::START_TIME_UNIX_NANO, 2_000));
            s.extend(fixed64(span_field::END_TIME_UNIX_NANO, 1_000));
            s
        };
        let bad_doc = decode_protobuf(&export_of(&swapped)).expect("倒置不是解码错误");
        let bad_spans = bad_doc[0].spans();
        let bad = bad_spans[0];
        assert!(bad.ends_before_start(), "倒置必须可检");
        assert_eq!(bad.start_unix_ns, Some(2_000), "原始值必须原样保留");
    }

    /// `AnyValue` 七分支齐全；未识别字段号落 `Unsupported` 且计上数，
    /// 不伪装成零值（§18.2 第 3 条）。
    #[test]
    fn any_value_branches_are_complete() {
        // 每个用例的体都是 **AnyValue 本身的字节**（所以下面还要再包一层分支号）。
        //
        // ArrayValue.values = 1 是**内联重复**（每个元素一个 field 1），不是
        // 一个包含若干元素的容器——写成后者会把第一个 AnyValue 的字节
        // 当成 string 读出来（看上去合理但完全错）。
        let mut array_body = lened(values_field::VALUES, &lened(any_value_field::STRING, b"a"));
        array_body.extend(lened(values_field::VALUES, &num(any_value_field::BOOL, 1)));
        let arr = lened(any_value_field::ARRAY, &array_body);
        // KeyValueList.values = 1，元素是 KeyValue
        let mut kv = lened(key_value_field::KEY, b"n");
        kv.extend(lened(key_value_field::VALUE, &num(any_value_field::INT, 5)));
        let kvlist = lened(any_value_field::KVLIST, &lened(values_field::VALUES, &kv));

        let cases: Vec<(u32, Vec<u8>, AttrValue)> = vec![
            (
                any_value_field::STRING,
                lened(any_value_field::STRING, b"s"),
                AttrValue::Str("s".into()),
            ),
            (
                any_value_field::BOOL,
                num(any_value_field::BOOL, 1),
                AttrValue::Bool(true),
            ),
            (
                any_value_field::DOUBLE,
                {
                    let mut out = tag(any_value_field::DOUBLE, 1);
                    out.extend(2.0f64.to_le_bytes());
                    out
                },
                AttrValue::Double(2.0),
            ),
            (
                any_value_field::ARRAY,
                arr,
                AttrValue::Array(vec![AttrValue::Str("a".into()), AttrValue::Bool(true)]),
            ),
            (
                any_value_field::KVLIST,
                kvlist,
                AttrValue::KvList(vec![("n".into(), AttrValue::Int(5))]),
            ),
            (
                any_value_field::BYTES,
                lened(any_value_field::BYTES, &[0x00, 0xFF]),
                AttrValue::Bytes(vec![0x00, 0xFF]),
            ),
        ];
        for (number, body, want) in cases {
            let (got, unknown) = read_any_value(&Reader::new(&[]), &body)
                .unwrap_or_else(|error| panic!("分支 {number} 必须可解: {error}"));
            assert_eq!(got, want, "分支 {number} 落点不符");
            assert_eq!(unknown, 0, "规范分支不得计未知");
        }
        // 未识别分支号 → Unsupported + 计上
        let (got, unknown) = read_any_value(&Reader::new(&[]), &num(99, 1)).expect("可解");
        assert!(got.is_unsupported(), "未识别分支必须显式 Unsupported");
        assert_eq!(unknown, 1);
        // 空 AnyValue → Unsupported（不是 Str("")）
        let (empty, _) = read_any_value(&Reader::new(&[]), &[]).expect("可解");
        assert_eq!(empty, AttrValue::Unsupported("empty-any-value".into()));
    }

    /// `bytes` 值不折算成字符串：`<bytes 00ff>` 与文本 `"00ff"` 必须可区分。
    #[test]
    fn bytes_value_keeps_binary_identity_in_text() {
        assert_eq!(
            AttrValue::Bytes(vec![0x00, 0xFF]).to_attribute_text(),
            "<bytes 00ff>"
        );
        assert_eq!(AttrValue::Str("00ff".into()).to_attribute_text(), "00ff");
    }

    /// traceId 长度不符：报 `BadIdLength` 带字段名与实际长度，不回落零值。
    #[test]
    fn bad_trace_id_length_is_error_naming_the_field() {
        let mut span = lened(span_field::TRACE_ID, &[0xAB; 8]);
        span.extend(lened(span_field::SPAN_ID, &[0xCD; 8]));
        let error = decode_protobuf(&export_of(&span)).expect_err("长度 8 必须判废");
        assert_eq!(error.to_string(), "trace_id has invalid length 8");
    }

    /// 保留线型（3/4/6/7）在 Span 层计未知而不是让整份文档判废。
    #[test]
    fn reserved_wire_type_at_span_level_counts_unknown() {
        let mut span = lened(span_field::TRACE_ID, &[0xAB; 16]);
        span.extend(lened(span_field::SPAN_ID, &[0xCD; 8]));
        span.extend(tag(200, 3)); // group-start：本 reader 不承载数据
        let traces = decode_protobuf(&export_of(&span)).expect("保留线型不判废");
        assert_eq!(traces[0].spans()[0].unknown_field_count, 1);
    }

    /// 号码表自身的基数：16 项、升序、无重复（写错号码表最容易先在这里露馅）。
    #[test]
    fn span_field_name_table_is_complete_and_ascending() {
        assert_eq!(span_field::NAMES.len(), 16);
        let mut last = 0u32;
        for (number, _) in span_field::NAMES {
            assert!(number > last, "号码必须严格升序：{number} 跟在 {last} 之后");
            last = number;
        }
        // 首轮写错的那四位，逐字钉住
        assert_eq!(span_field::NAMES[8], (9, "attributes"));
        assert_eq!(span_field::NAMES[10], (11, "events"));
        assert_eq!(span_field::NAMES[12], (13, "links"));
        assert_eq!(span_field::NAMES[14], (15, "status"));
    }

    /// `SpanKind` 基数 7，且规范外编号不回落 `Unspecified`。
    #[test]
    fn span_kind_distinguishes_unknown_from_unspecified() {
        assert_eq!(SpanKind::ALL.len(), 7);
        assert_eq!(SpanKind::from_num(9), SpanKind::Unknown);
        assert_eq!(SpanKind::from_num(0), SpanKind::Unspecified);
        assert_eq!(SpanKind::from_name("SPAN_KIND_CLIENT"), SpanKind::Client);
        assert_eq!(SpanKind::from_name("nonsense"), SpanKind::Unknown);
        assert!(!SpanKind::Unknown.is_supported_role());
        assert!(!SpanKind::Unspecified.is_supported_role());
    }
}
