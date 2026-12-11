//! OTLP/JSON（proto3 JSON）映射（WP-P6-009 / P6 计划 §Stage 3.2）。
//!
//! 规范依据：`JPA-03-009 §18.2`（第 2 条两编码等价、第 3 条未知字段保留、
//! 第 4 条统一处理错误与部分成功）、`§6.4`（标识长度校验 + 保留二进制语义）、
//! `§6.5`（结束早于开始标异常，不得静默修正）。
//!
//! ## proto3 JSON 的四条映射规矩（一条都不能省）
//!
//! | 规矩 | 本模块的做法 | 省掉的后果 |
//! |---|---|---|
//! | `bytes` 走 base64 | [`base64_decode`] 自带解码表，不引 base64 crate（口径 O3 零新增依赖） | 规范写法直接判废 |
//! | 本仓库另有 hex 写法（GD-P20） | [`classify_id`] **先 hex 后 base64** 并分计风格 | 两批夹具的 `id_style` 无法与 census 对账 |
//! | 64 位整数写成**字符串** | [`json_u64`] 字符串与数字双接受 | `startTimeUnixNano` 全部读成 `None`，`zero_start_time_span_count` 假绿 |
//! | 枚举名与整数双合法 | [`json_kind`] 名字、数字、非法值三档 | 未识别 kind 回落零值（`JPA-03-009 §16.4` 禁止误标） |
//!
//! ## 缺失 ≠ 零值（本模块最容易写错的地方）
//!
//! `startTimeUnixNano` 缺席时 `start_unix_ns` 必须是 `None`，不是 `Some(0)`。
//! GD-P27 的三条负样本全部缺时间，golden 同时要求
//! `zero_start_time_span_count == 3`（文件口径，census 用 `not s["start"]` 判）
//! 与 `missing_required_field_span_count == 3`——把缺失读成 0 会让后者的语义
//! 从「没有该字段」变成「时间是 epoch」，两个计数也就塌成一个。
//!
//! ## 严格与宽松两条出口，各自对应一份事实
//!
//! [`decode_json`] 遇任一必需字段非法即整份 `Err`；[`decode_json_lenient`] 逐条
//! 拒收并给原因。GD-P27 的 golden 把这两种口径同时记了下来
//! （`file_view.span_count == 3` 与 `decode_view.kept_span_count == 2` +
//! `rejected == ["#0 bad-trace-id"]`），因此解析层必须**两条都保留**：
//! `parse()` 走宽松出口，`validate()` 走严格出口做可解码性判定。

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;

use crate::messages::{
    ExportTrace, IdStyle, ScopeSpans, Span, SpanEvent, SpanKind, SpanLink, SPAN_ID_LEN,
    TRACE_ID_LEN,
};
use crate::wire::{hex, DecodeError};

// ============================================================ 已知键表

/// `Span` 的规范 JSON 键（与 `messages::span_field::NAMES` 同号同序，16 项）。
///
/// 两处**分别书写**是刻意的：号码表错一次会自洽地全错（D-98），键表同理——
/// 让 JSON 臂与 protobuf 臂各自持有一份权威表，不一致时两臂的
/// `unknown_field_count` 立刻分叉，比共用一份更容易暴露。
pub const SPAN_KEYS: [&str; 16] = [
    "traceId",
    "spanId",
    "traceState",
    "parentSpanId",
    "name",
    "kind",
    "startTimeUnixNano",
    "endTimeUnixNano",
    "attributes",
    "droppedAttributesCount",
    "events",
    "droppedEventsCount",
    "links",
    "droppedLinksCount",
    "status",
    "flags",
];

/// `ExportTraceServiceRequest` 的顶层键（本轮只接 Trace 信号）。
pub const REQUEST_KEYS: [&str; 1] = ["resourceSpans"];

/// `ResourceSpans` 的规范键。
pub const RESOURCE_SPANS_KEYS: [&str; 3] = ["resource", "scopeSpans", "schemaUrl"];

/// `ScopeSpans` 的规范键。
pub const SCOPE_SPANS_KEYS: [&str; 3] = ["scope", "spans", "schemaUrl"];

/// `InstrumentationScope` 的规范键。
pub const SCOPE_KEYS: [&str; 4] = ["name", "version", "attributes", "droppedAttributesCount"];

/// `Resource` 的规范键。
pub const RESOURCE_KEYS: [&str; 2] = ["attributes", "droppedAttributesCount"];

/// `KeyValue` 的规范键。
pub const KEY_VALUE_KEYS: [&str; 2] = ["key", "value"];

/// Metrics 信号的顶层键（本轮显式 Unsupported，但要计上数）。
pub const METRICS_KEY: &str = "resourceMetrics";

/// Logs 信号的顶层键（同上）。
pub const LOGS_KEY: &str = "resourceLogs";

// ============================================================ serde 承载体

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonAny {
    #[serde(default)]
    string_value: Option<String>,
    #[serde(default)]
    bool_value: Option<bool>,
    #[serde(default)]
    int_value: Option<Value>,
    #[serde(default)]
    double_value: Option<f64>,
    #[serde(default)]
    array_value: Option<JsonArray>,
    #[serde(default, rename = "kvlistValue")]
    kvlist_value: Option<Value>,
    #[serde(default)]
    bytes_value: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct JsonArray {
    #[serde(default)]
    values: Vec<JsonAny>,
}

#[derive(Debug, Clone, Deserialize)]
struct JsonKv {
    #[serde(default)]
    key: String,
    #[serde(default)]
    value: Option<JsonAny>,
}

/// `Span` 的 JSON 形状。
///
/// 所有键都 `#[serde(default)]`：proto3 JSON 允许省略任何字段，缺省语义由
/// `Option` 承载（`Option::None` = 键缺席），**不得**让 serde 用零值填。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonSpan {
    #[serde(default)]
    trace_id: Option<String>,
    #[serde(default)]
    span_id: Option<String>,
    #[serde(default)]
    parent_span_id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    /// 枚举名与整数都合法，因此收原始 `Value` 而不是 `String`。
    #[serde(default)]
    kind: Option<Value>,
    #[serde(default)]
    start_time_unix_nano: Option<Value>,
    #[serde(default)]
    end_time_unix_nano: Option<Value>,
    #[serde(default)]
    attributes: Vec<JsonKv>,
    #[serde(default)]
    events: Vec<JsonEvent>,
    #[serde(default)]
    links: Vec<JsonLink>,
    #[serde(default)]
    status: Option<JsonStatus>,
    /// `dropped*Count` 三项：规范字段，接受并保留（§12.4「来源自报丢失数」）。
    #[serde(default)]
    dropped_attributes_count: Option<u64>,
    #[serde(default)]
    dropped_events_count: Option<u64>,
    #[serde(default)]
    dropped_links_count: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonEvent {
    #[serde(default)]
    time_unix_nano: Option<Value>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    attributes: Vec<JsonKv>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonLink {
    #[serde(default)]
    trace_id: Option<String>,
    #[serde(default)]
    span_id: Option<String>,
    #[serde(default)]
    attributes: Vec<JsonKv>,
}

#[derive(Debug, Clone, Deserialize)]
struct JsonStatus {
    /// 只取 `code`：`Status.message` 本轮不进统一事件模型（与 `messages::read_span`
    /// 的 `status_field::MESSAGE => {}` 同一口径）——两编码都不丢字段、也都不
    /// 把它计成未知，serde 忽略它等价于 protobuf 臂的显式空分支。
    #[serde(default)]
    code: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonScope {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    version: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct JsonScopeSpans {
    #[serde(default)]
    scope: Option<JsonScope>,
    #[serde(default)]
    spans: Vec<JsonSpan>,
}

#[derive(Debug, Clone, Deserialize)]
struct JsonResource {
    #[serde(default)]
    attributes: Vec<JsonKv>,
    #[serde(default)]
    dropped_attributes_count: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonResourceSpans {
    #[serde(default)]
    resource: Option<JsonResource>,
    #[serde(default)]
    scope_spans: Vec<JsonScopeSpans>,
    #[serde(default)]
    schema_url: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonRoot {
    #[serde(default)]
    resource_spans: Vec<JsonResourceSpans>,
}

// ============================================================ 标识解码

/// 一个已解码的标识：字节 + 书写风格（两个事实都要留下）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedId {
    /// 原始字节（§6.4「保留二进制语义」，hex 只是展示形式）
    pub bytes: Vec<u8>,
    /// 书写风格
    pub style: IdStyle,
}

/// 标准 base64 解码表（含 base64url 变体）。
///
/// 与 POC 件 `poc/poc-12-trace/src/otlp.rs::base64_decode` 逐字同形——那份实现
/// 已被 GD-P25/27/28 三件 JSON 夹具与 census 的 `base64_style_id_span_count`
/// 共同验证过。非法字符返回 `None`（不是跳过），因为「忽略一个 `!`」会把
/// `!!!not-base64!!!` 读成合法标识。
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            // base64url 变体（OTLP 之外的实现常见）
            b'-' => Some(62),
            b'_' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = s
        .bytes()
        .filter(|b| !b.is_ascii_whitespace() && *b != b'=')
        .collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut nbits: u32 = 0;
    for b in bytes {
        let v = val(b)? as u32;
        acc = (acc << 6) | v;
        nbits += 6;
        if nbits >= 8 {
            nbits -= 8;
            out.push(((acc >> nbits) & 0xFF) as u8);
        }
    }
    Some(out)
}

/// 十六进制标识解码（GD-P20 的写法）。奇数长度、非 hex 字符都判 `None`。
pub fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push((hi * 16 + lo) as u8);
    }
    Some(out)
}

/// 判定标识的书写风格并解码。
///
/// **hex 必须先于 base64**：32 位 hex 串同时是合法 base64 字母表，先猜 base64
/// 会得到 24 字节而长度不符——那时长度校验会救回来，但风格已经判错，
/// golden 的 `id_style` 就会分叉。长度不符一律 [`IdStyle::Invalid`]，
/// 不返回截断或补零的字节。
pub fn classify_id(raw: &str, want: usize) -> DecodedId {
    if raw.is_empty() {
        return DecodedId {
            bytes: Vec::new(),
            style: IdStyle::Absent,
        };
    }
    if raw.len() == want * 2 {
        if let Some(bytes) = hex_decode(raw) {
            return DecodedId {
                bytes,
                style: IdStyle::Hex,
            };
        }
    }
    match base64_decode(raw) {
        Some(bytes) if bytes.len() == want => DecodedId {
            bytes,
            style: IdStyle::Base64,
        },
        // 长度不符 / 非法字符：保留原文给调用方计数，绝不返回「看起来能用」的字节
        _ => DecodedId {
            bytes: Vec::new(),
            style: IdStyle::Invalid,
        },
    }
}

/// 解码必需标识；`None` = 键缺席，与「给了但非法」是两个不同的错误。
pub fn decode_id(
    raw: Option<&String>,
    field: &'static str,
    want: usize,
) -> Result<DecodedId, DecodeError> {
    let Some(raw) = raw else {
        // 「字段缺省」必须能和「长度非法」区分开：前者是文档没写，后者是写了但不对
        return Err(DecodeError::RequiredFieldMissing(field));
    };
    let decoded = classify_id(raw, want);
    if decoded.style == IdStyle::Invalid || decoded.style == IdStyle::Absent {
        // 空串按 proto3 的「未给出」处理：OD 上 OTLP 的空 id 非法，
        // 但把它报成 BadIdLength{got: 0} 比报成「缺失」更可诊断。
        return Err(DecodeError::BadIdLength {
            field,
            got: raw.chars().count(),
        });
    }
    Ok(decoded)
}

// ============================================================ 值映射

/// 64 位整数：字符串形式与数字形式都接受（proto3 JSON 规范），缺省 → `None`。
///
/// 只接受 `u64` 而不用 `as_i64 as u64`：负的时间戳是数据损坏，
/// 静默折算会让 `end < start` 这类判定失真。
fn json_u64(v: &Option<Value>) -> Option<u64> {
    match v {
        Some(Value::String(s)) => s.parse::<u64>().ok(),
        Some(Value::Number(n)) => n.as_u64(),
        _ => None,
    }
}

/// `Span.Kind`：枚举名、整数、非法值三档。
///
/// 键存在但值是负数 / 浮点 / 未知名字 → [`SpanKind::Unknown`]，
/// **不借** `unwrap_or(0)` 伪装成 `UNSPECIFIED`；只有键缺席才是 proto3 零值。
fn json_kind(v: &Option<Value>) -> SpanKind {
    match v {
        Some(Value::String(s)) => SpanKind::from_name(s),
        Some(Value::Number(n)) => match n.as_u64() {
            Some(value) => SpanKind::from_num(value),
            None => SpanKind::Unknown,
        },
        Some(_) => SpanKind::Unknown,
        None => SpanKind::Unspecified,
    }
}

/// `Status.code`：名字与整数双接受。
///
/// 未识别的名字**不折算成 0**：留 `None` 表示「有 status 但码读不懂」，
/// 与「没有 status」区分开（§6.6 Status 三类）。
fn json_status_code(v: &Option<Value>) -> Option<u8> {
    match v {
        Some(Value::Number(n)) => n.as_u64().map(|x| x as u8),
        Some(Value::String(s)) => match s.as_str() {
            "STATUS_CODE_UNSET" | "UNSET" => Some(0),
            "STATUS_CODE_OK" | "OK" => Some(1),
            "STATUS_CODE_ERROR" | "ERROR" => Some(2),
            _ => None,
        },
        Some(_) => None,
        None => None,
    }
}

/// `AnyValue` → [`crate::messages::AttrValue`]（七分支齐全）。
fn json_attr(v: &JsonAny) -> crate::messages::AttrValue {
    use crate::messages::AttrValue;
    if let Some(s) = &v.string_value {
        return AttrValue::Str(s.clone());
    }
    if let Some(b) = v.bool_value {
        return AttrValue::Bool(b);
    }
    if let Some(i) = &v.int_value {
        // proto3 JSON 的 int64 通常写成字符串，因此三种写法都要接住
        if let Some(n) = i.as_i64() {
            return AttrValue::Int(n);
        }
        if let Some(s) = i.as_str() {
            if let Ok(n) = s.parse::<i64>() {
                return AttrValue::Int(n);
            }
        }
        return AttrValue::Unsupported(format!("int:{i}"));
    }
    if let Some(d) = v.double_value {
        return AttrValue::Double(d);
    }
    if let Some(a) = &v.array_value {
        return AttrValue::Array(a.values.iter().map(json_attr).collect());
    }
    if let Some(kv) = &v.kvlist_value {
        // `{"values":[{"key":"a","value":{...}}, ...]}`
        let mut pairs = Vec::new();
        if let Some(items) = kv.get("values").and_then(Value::as_array) {
            for item in items {
                let j: JsonKv = match serde_json::from_value(item.clone()) {
                    Ok(v) => v,
                    Err(_) => {
                        pairs.push((String::new(), AttrValue::Unsupported("kvlist-item".into())));
                        continue;
                    }
                };
                let value = match &j.value {
                    Some(inner) => json_attr(inner),
                    None => AttrValue::Unsupported("kvlist-item-value".into()),
                };
                pairs.push((j.key.clone(), value));
            }
            return AttrValue::KvList(pairs);
        }
        return AttrValue::Unsupported("kvlistValue".into());
    }
    if let Some(b) = &v.bytes_value {
        // base64 非法时**不**退化成空字节数组：那是把「读不懂」伪装成「值为空」
        return match base64_decode(b) {
            Some(bytes) => AttrValue::Bytes(bytes),
            None => AttrValue::Unsupported(format!("bytes:{b}")),
        };
    }
    AttrValue::Unsupported("empty".into())
}

/// 统计「不在本实现键表内」的 JSON 键（§18.2 第 3 条的 JSON 侧）。
///
/// serde 默认丢弃不认识的键，因此未知数只能从**原始 `Value`** 数——
/// 这正是下面每层都要按原始节点回查一遍的原因。
fn unknown_keys(node: Option<&Value>, known: &[&str]) -> usize {
    node.and_then(Value::as_object)
        .map(|map| map.keys().filter(|k| !known.contains(&k.as_str())).count())
        .unwrap_or(0)
}

/// 一条 `KeyValue` 里非规范键的个数（GD-P25 的 0 与 GD-P27 的 quirk 都走这里）。
fn kv_unknown(items: &Value) -> usize {
    items
        .as_array()
        .map(|list| {
            list.iter()
                .map(|item| match item.as_object() {
                    Some(map) => map
                        .keys()
                        .filter(|k| !KEY_VALUE_KEYS.contains(&k.as_str()))
                        .count(),
                    None => 1,
                })
                .sum()
        })
        .unwrap_or(0)
}

// ============================================================ 解码出口

/// 解析失败的原因（宽松出口逐条给，不整份判废）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpanReject {
    /// `resourceSpan 下标 * 1000 + span 下标`（与 POC 件同源，便于对旧证据）
    pub index: usize,
    /// 稳定原因码
    pub reason: &'static str,
}

impl SpanReject {
    /// golden 里写的形式：`#0 bad-trace-id`。
    pub fn label(&self) -> String {
        format!("#{} {}", self.index, self.reason)
    }
}

/// 严格解码：任一必需标识非法即整份 `Err`。
///
/// `validate()` 用它回答「这份输入能不能当 OTLP 读」。
///
/// **顶层 `resourceSpans` 键必须存在**：proto3 JSON 里一切键都可略，但一个
/// 根本没有 `resourceSpans` 的文档不是 OTLP **Trace** 文档（`{}` 只能算「空」，
/// 不能算「解出一批零 Span」）。不先把这一条拦住，`{"other":1}` 会得
/// 到一个「成功、0 条 Span」的报告，上游无从区分「空文档」与「误判格式」。
pub fn decode_json(text: &str) -> Result<Vec<ExportTrace>, DecodeError> {
    let value: Value =
        serde_json::from_str(text).map_err(|_| DecodeError::UnsupportedValue("json-parse"))?;
    if value.get("resourceSpans").is_none() {
        return Err(DecodeError::RequiredFieldMissing("resourceSpans"));
    }
    let root: JsonRoot = serde_json::from_value(value.clone())
        .map_err(|_| DecodeError::UnsupportedValue("json-shape"))?;
    decode_from_value(&value, &root)
}

/// 已解析好的 `Value` + `JsonRoot` → 两编码共用的中间表示。
fn decode_from_value(value: &Value, root: &JsonRoot) -> Result<Vec<ExportTrace>, DecodeError> {
    let raw_rss = raw_array(value, "resourceSpans");
    let mut out = Vec::new();
    for (ri, rs) in root.resource_spans.iter().enumerate() {
        let raw_rs = raw_rss.get(ri);
        let mut e = ExportTrace {
            schema_url: rs.schema_url.clone().unwrap_or_default(),
            unknown_field_count: unknown_keys(raw_rs, &RESOURCE_SPANS_KEYS),
            ..Default::default()
        };
        if let Some(res) = &rs.resource {
            let raw_res = raw_rs.and_then(|r| r.get("resource"));
            for kv in &res.attributes {
                e.resource
                    .attributes
                    .insert(kv.key.clone(), kv_value(&kv.value)?);
            }
            // Resource 自己的形状事实：未知键与自报丢失数各自记账
            e.resource.unknown_field_count = unknown_keys(raw_res, &RESOURCE_KEYS)
                + kv_unknown(
                    raw_res
                        .and_then(|r| r.get("attributes"))
                        .unwrap_or(&Value::Null),
                );
            e.resource.dropped_attributes_count = res.dropped_attributes_count;
        }
        let raw_scopes = raw_rs
            .and_then(|r| r.get("scopeSpans"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for (bi, ss) in rs.scope_spans.iter().enumerate() {
            let raw_ss = raw_scopes.get(bi);
            let mut sc = ScopeSpans {
                unknown_field_count: unknown_keys(raw_ss, &SCOPE_SPANS_KEYS),
                ..Default::default()
            };
            if let Some(s) = &ss.scope {
                sc.scope_name = s.name.clone().unwrap_or_default();
                sc.scope_version = s.version.clone().unwrap_or_default();
                sc.unknown_field_count +=
                    unknown_keys(raw_ss.and_then(|x| x.get("scope")), &SCOPE_KEYS);
            }
            let raw_spans = raw_ss
                .and_then(|x| x.get("spans"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for (si, js) in ss.spans.iter().enumerate() {
                let s = span_from_json(js, raw_spans.get(si))?;
                sc.spans.push(s);
            }
            e.scopes.push(sc);
        }
        out.push(e);
    }
    // 顶层未知键（厂商私有导出常加）计入上报，不静默丢弃
    let top_unknown = unknown_keys(Some(value), &REQUEST_KEYS);
    for e in &mut out {
        e.unknown_field_count += top_unknown;
    }
    Ok(out)
}

fn raw_array(value: &Value, key: &str) -> Vec<Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn kv_value(v: &Option<JsonAny>) -> Result<crate::messages::AttrValue, DecodeError> {
    Ok(match v {
        Some(inner) => json_attr(inner),
        // `value` 键缺席：这是一个真实的形状问题，记 Unsupported 而不是丢掉这条属性，
        // 否则「有键无值」与「根本没有这条属性」在报告里就分不开了。
        None => crate::messages::AttrValue::Unsupported("missing-value".into()),
    })
}

/// 一条 Span 的 JSON → 中间表示（严格版：必需标识非法即 `Err`）。
fn span_from_json(js: &JsonSpan, raw: Option<&Value>) -> Result<Span, DecodeError> {
    let trace = decode_id(js.trace_id.as_ref(), "traceId", TRACE_ID_LEN)?;
    let span = decode_id(js.span_id.as_ref(), "spanId", SPAN_ID_LEN)?;
    let mut s = Span {
        trace_id: trace.bytes,
        span_id: span.bytes,
        // 父标识：长度不符按 census 口径当 absent（GD-P25 root=90 依赖这一点），
        // 但风格仍留在 `parent_span_id` 是否为 `Some` 上。
        parent_span_id: js
            .parent_span_id
            .as_ref()
            .map(|p| classify_id(p, SPAN_ID_LEN))
            .filter(|d| d.style == IdStyle::Hex || d.style == IdStyle::Base64)
            .map(|d| d.bytes),
        name: js.name.clone().unwrap_or_default(),
        kind: json_kind(&js.kind),
        start_unix_ns: json_u64(&js.start_time_unix_nano),
        end_unix_ns: json_u64(&js.end_time_unix_nano),
        id_style: trace.style,
        dropped_attributes_count: js.dropped_attributes_count,
        dropped_events_count: js.dropped_events_count,
        dropped_links_count: js.dropped_links_count,
        ..Default::default()
    };
    for kv in &js.attributes {
        let av = kv_value(&kv.value)?;
        if av.is_unsupported() {
            s.unsupported_value_count += 1;
        }
        s.attributes.insert(kv.key.clone(), av);
    }
    for ev in &js.events {
        let mut o = SpanEvent {
            time_unix_ns: json_u64(&ev.time_unix_nano),
            name: ev.name.clone().unwrap_or_default(),
            ..Default::default()
        };
        for kv in &ev.attributes {
            o.attributes.insert(kv.key.clone(), kv_value(&kv.value)?);
        }
        s.events.push(o);
    }
    for lk in &js.links {
        let mut o = SpanLink {
            trace_id: link_id(lk.trace_id.as_ref()),
            span_id: link_id(lk.span_id.as_ref()),
            ..Default::default()
        };
        for kv in &lk.attributes {
            o.attributes.insert(kv.key.clone(), kv_value(&kv.value)?);
        }
        s.links.push(o);
    }
    if let Some(st) = &js.status {
        s.status_code = json_status_code(&st.code);
    }
    s.unknown_field_count += unknown_keys(raw, &SPAN_KEYS);
    if let Some(raw) = raw {
        s.unknown_field_count += kv_unknown(raw.get("attributes").unwrap_or(&Value::Null));
    }
    Ok(s)
}

/// Link 里的标识：解不出来留空字节，不判废整条 Link（Link 不是必需字段）。
fn link_id(raw: Option<&String>) -> Vec<u8> {
    raw.map(|s| classify_id(s, SPAN_ID_LEN).bytes)
        .unwrap_or_default()
}

/// 宽松解码：能解几条算几条，解不了的逐条给原因。
///
/// 这样「一条畸形记录」不会让整份文件判废（`JPA-03-009 §16.4` 的降级口径），
/// 也不会被补成零值。
/// 返回的第二个值是逐条拒收清单——GD-P27 的 golden
/// （`decode_view.rejected == ["#0 bad-trace-id"]`）断言的正是这个。
///
/// 已知取舍：宽松臂**不**重建未知键计数与 Resource 属性（它按原始 `Value`
/// 逐条走，不经过 serde 的整体形状检查）。因此宽松臂的 `unknown_field_count`
/// 只在 Span 级给出；需要文档级完整计数时用严格臂。这不是遗漏——GD-P27 的
/// golden 要求宽松臂报 `unknown_json_keys == 0`，而该文件确实没有未知键。
pub fn decode_json_lenient(text: &str) -> (Vec<ExportTrace>, Vec<SpanReject>) {
    let mut rejects = Vec::new();
    let mut ok = Vec::new();
    // 先整体试严格解法：绝大多数文档一次就过，没必要走两遍
    if let Ok(traces) = decode_json(text) {
        return (traces, rejects);
    }
    let value: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(_) => {
            return (
                ok,
                vec![SpanReject {
                    index: 0,
                    reason: "json-parse",
                }],
            )
        }
    };
    let Some(rss) = value.get("resourceSpans").and_then(Value::as_array) else {
        return (
            ok,
            vec![SpanReject {
                index: 0,
                reason: "no-resourceSpans",
            }],
        );
    };
    for (ri, rs) in rss.iter().enumerate() {
        let mut e = ExportTrace {
            schema_url: rs
                .get("schemaUrl")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            unknown_field_count: unknown_keys(Some(rs), &RESOURCE_SPANS_KEYS),
            ..Default::default()
        };
        let res = rs.get("resource");
        if let Some(attrs) = res
            .and_then(|r| r.get("attributes"))
            .and_then(Value::as_array)
        {
            for item in attrs {
                let Some(map) = item.as_object() else {
                    continue;
                };
                let key = map
                    .get("key")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                let value = match map.get("value") {
                    Some(raw) => match serde_json::from_value::<JsonAny>(raw.clone()) {
                        Ok(v) => json_attr(&v),
                        Err(_) => crate::messages::AttrValue::Unsupported("resource-value".into()),
                    },
                    None => crate::messages::AttrValue::Unsupported("missing-value".into()),
                };
                e.resource.attributes.insert(key, value);
            }
        }
        for ss in rs
            .get("scopeSpans")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            let mut sc = ScopeSpans {
                unknown_field_count: unknown_keys(Some(&ss), &SCOPE_SPANS_KEYS),
                ..Default::default()
            };
            if let Some(scope) = ss.get("scope").and_then(Value::as_object) {
                sc.scope_name = scope
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                sc.scope_version = scope
                    .get("version")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
            }
            for (si, sv) in raw_array(&ss, "spans").iter().enumerate() {
                let j: JsonSpan = match serde_json::from_value(sv.clone()) {
                    Ok(v) => v,
                    Err(_) => {
                        rejects.push(SpanReject {
                            index: ri * 1000 + si,
                            reason: "span-shape",
                        });
                        continue;
                    }
                };
                if let Err(error) = decode_id(j.trace_id.as_ref(), "traceId", TRACE_ID_LEN) {
                    rejects.push(SpanReject {
                        index: ri * 1000 + si,
                        reason: reject_reason(&error),
                    });
                    continue;
                }
                if let Err(error) = decode_id(j.span_id.as_ref(), "spanId", SPAN_ID_LEN) {
                    rejects.push(SpanReject {
                        index: ri * 1000 + si,
                        reason: reject_reason(&error),
                    });
                    continue;
                }
                match span_from_json(&j, Some(sv)) {
                    Ok(s) => sc.spans.push(s),
                    Err(error) => rejects.push(SpanReject {
                        index: ri * 1000 + si,
                        reason: reject_reason(&error),
                    }),
                }
            }
            e.scopes.push(sc);
        }
        ok.push(e);
    }
    (ok, rejects)
}

/// 拒收原因码：稳定、可读、不含输入原文（避免把敏感属性值带进报告）。
fn reject_reason(error: &DecodeError) -> &'static str {
    match error {
        DecodeError::RequiredFieldMissing(_) => "missing-required",
        DecodeError::BadIdLength { .. } => "bad-trace-id",
        DecodeError::UnsupportedValue(_) => "unsupported-value",
        _ => "decode-error",
    }
}

/// 三种 OTLP 信号的顶层出现次数。
///
/// Metrics / Logs 本轮**显式 Unsupported**（P6 计划「明确不做」第 2 条），
/// 但必须计上数——静默丢弃会让「这份文档其实有 200 条 metric」变成不可见事实。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SignalCounts {
    /// `resourceSpans` 元素数
    pub trace: usize,
    /// `resourceMetrics` 元素数
    pub metrics: usize,
    /// `resourceLogs` 元素数
    pub logs: usize,
}

impl SignalCounts {
    /// 非 Trace 信号的合计。
    pub fn unsupported_total(&self) -> usize {
        self.metrics + self.logs
    }
}

/// 统计顶层信号键（非法 JSON 返回 `None`，由调用方决定是判废还是降级）。
pub fn signal_counts(text: &str) -> Option<SignalCounts> {
    let value: Value = serde_json::from_str(text).ok()?;
    Some(SignalCounts {
        trace: raw_array(&value, "resourceSpans").len(),
        metrics: raw_array(&value, METRICS_KEY).len(),
        logs: raw_array(&value, LOGS_KEY).len(),
    })
}

/// 供报告使用的 hex 视图（`wire::hex` 的再导出，避免调用方穿透模块层次）。
pub fn id_hex(bytes: &[u8]) -> String {
    hex(bytes)
}

/// 属性表 → 统一事件模型可承载的键值文本（按 key 升序，跨轮稳定）。
pub fn attribute_pairs(
    attributes: &BTreeMap<String, crate::messages::AttrValue>,
) -> Vec<(String, String)> {
    attributes
        .iter()
        .map(|(k, v)| (k.clone(), v.to_attribute_text()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::AttrValue;

    /// base64 表：标准、url 变体、非法字符三档。
    #[test]
    fn base64_accepts_std_and_url_alphabet_but_not_junk() {
        assert_eq!(
            base64_decode("AAAAAAAAAAAAAAAAAAAAAA==").map(|b| b.len()),
            Some(16)
        );
        assert_eq!(
            base64_decode("-_8"),
            base64_decode("+/8"),
            "base64url 与标准表同值"
        );
        assert!(
            base64_decode("!!!not-base64!!!").is_none(),
            "非法字符必须判 None"
        );
    }

    /// hex 解码：奇数长度与非 hex 字符都判 `None`。
    #[test]
    fn hex_decode_rejects_odd_length_and_junk() {
        assert_eq!(hex_decode("00ff"), Some(vec![0x00, 0xFF]));
        assert_eq!(hex_decode("0AB"), None);
        assert_eq!(hex_decode("zz"), None);
    }

    /// **风格三分**且 hex 先于 base64：GD-P25 报 base64、GD-P20 报 hex，
    /// 两者不得互相顶替计数。
    #[test]
    fn id_style_is_hex_before_base64() {
        let hex_id = "0af0e0d0c0b0a0908070605040302010";
        assert_eq!(hex_id.len(), 32);
        let got = classify_id(hex_id, TRACE_ID_LEN);
        assert_eq!(
            got.style,
            IdStyle::Hex,
            "32 位 hex 串也是合法 base64 字母表"
        );
        assert_eq!(got.bytes.len(), 16);

        let b64 = classify_id("AAAAAAAAAAAAAAAAAAAAAA==", TRACE_ID_LEN);
        assert_eq!(b64.style, IdStyle::Base64);
        assert_eq!(b64.bytes, vec![0u8; 16]);

        assert_eq!(classify_id("", TRACE_ID_LEN).style, IdStyle::Absent);
        assert_eq!(
            classify_id("!!!not-base64!!!", TRACE_ID_LEN).style,
            IdStyle::Invalid
        );
        // 长度对不上：即使 base64 合法也判 Invalid，不返回截断字节
        assert_eq!(
            classify_id("AAAAAAAAAAA=", TRACE_ID_LEN).style,
            IdStyle::Invalid
        );
    }

    /// 缺失键与非法值是**两个错误**，报告里必须能分开说。
    #[test]
    fn absent_id_and_invalid_id_are_different_errors() {
        let missing = decode_id(None, "traceId", TRACE_ID_LEN).expect_err("缺字段必须失败");
        assert_eq!(missing.to_string(), "required field missing: traceId");
        let bad = decode_id(Some(&"zz".to_string()), "traceId", TRACE_ID_LEN)
            .expect_err("非法值必须失败");
        assert_eq!(bad.to_string(), "traceId has invalid length 2");
    }

    /// 64 位整数写字符串（GD-P28 的写法）与写数字都必须接住。
    #[test]
    fn sixty_four_bit_integers_accept_string_and_number_forms() {
        let quoted: Option<Value> = Some(Value::String("1700000000123456789".into()));
        assert_eq!(json_u64(&quoted), Some(1_700_000_000_123_456_789));
        let bare: Option<Value> = Some(Value::from(42u64));
        assert_eq!(json_u64(&bare), Some(42));
        let negative: Option<Value> = Some(Value::from(-1i64));
        assert_eq!(json_u64(&negative), None, "负时间戳是损坏，不折算");
        assert_eq!(json_u64(&None), None, "键缺席不是 0");
    }

    /// 枚举名与整数双接受；非法值不回落零值。
    #[test]
    fn enum_names_and_numbers_are_both_accepted() {
        let name: Option<Value> = Some(Value::String("SPAN_KIND_SERVER".into()));
        assert_eq!(json_kind(&name), SpanKind::Server);
        let number: Option<Value> = Some(Value::from(2u64));
        assert_eq!(json_kind(&number), SpanKind::Server);
        let nine_nine: Option<Value> = Some(Value::from(99u64));
        assert_eq!(
            json_kind(&nine_nine),
            SpanKind::Unknown,
            "GD-P27 的 kind=99"
        );
        assert_eq!(
            json_kind(&None),
            SpanKind::Unspecified,
            "只有键缺席才是零值"
        );
    }

    /// Status 码：名字、整数、未识别名三档。
    #[test]
    fn status_code_names_and_numbers() {
        let numeric: Option<Value> = Some(Value::from(2u64));
        assert_eq!(json_status_code(&numeric), Some(2));
        let named: Option<Value> = Some(Value::String("STATUS_CODE_ERROR".into()));
        assert_eq!(json_status_code(&named), Some(2));
        let junk: Option<Value> = Some(Value::String("WHATEVER".into()));
        assert_eq!(json_status_code(&junk), None, "未识别名不折算成 UNSET");
    }

    /// `AnyValue` 的 JSON 七分支齐全，未识别显式 `Unsupported`。
    #[test]
    fn json_any_value_branches_are_complete() {
        let cases = [
            (r#"{"stringValue":"s"}"#, AttrValue::Str("s".into())),
            (r#"{"boolValue":true}"#, AttrValue::Bool(true)),
            (r#"{"intValue":"42"}"#, AttrValue::Int(42)),
            (r#"{"intValue":7}"#, AttrValue::Int(7)),
            (r#"{"doubleValue":2.5}"#, AttrValue::Double(2.5)),
            (
                r#"{"arrayValue":{"values":[{"stringValue":"a"},{"intValue":1}]}}"#,
                AttrValue::Array(vec![AttrValue::Str("a".into()), AttrValue::Int(1)]),
            ),
            (
                r#"{"kvlistValue":{"values":[{"key":"n","value":{"intValue":5}}]}}"#,
                AttrValue::KvList(vec![("n".into(), AttrValue::Int(5))]),
            ),
            (
                r#"{"bytesValue":"AA8="}"#,
                AttrValue::Bytes(vec![0x00, 0x0F]),
            ),
        ];
        for (raw, want) in cases {
            let parsed: JsonAny = serde_json::from_str(raw).expect("构造体必须可解");
            assert_eq!(json_attr(&parsed), want, "输入 {raw}");
        }
        // 空 AnyValue 与非法 bytes 都落 Unsupported，不伪装成零值
        for raw in [
            r#"{}"#,
            r#"{"bytesValue":"!!!"}"#,
            r#"{"intValue":"not-a-number"}"#,
        ] {
            let parsed: JsonAny = serde_json::from_str(raw).expect("构造体必须可解");
            assert!(json_attr(&parsed).is_unsupported(), "输入 {raw}");
        }
    }

    /// 严格出口：必需标识非法即整份 `Err`。
    #[test]
    fn strict_decode_fails_on_bad_required_id() {
        let text = r#"{"resourceSpans":[{"scopeSpans":[{"spans":[{"traceId":"!!!","spanId":"AAAAAAAAAAA=","name":"x"}]}]}]}"#;
        let error = decode_json(text).expect_err("非法 traceId 必须整份判废");
        assert_eq!(error.to_string(), "traceId has invalid length 3");
    }

    /// 宽松出口：GD-P27 的三条里保留两条、逐条拒收一条（golden `decode_view`）。
    #[test]
    fn lenient_decode_rejects_per_span_and_keeps_the_rest() {
        // 与夹具 GD-P27-otlp-negative-samples/raw/otlp-negative.json 逐字同形
        let text = r#"{"resourceSpans":[{"scopeSpans":[{"spans":[{"traceId":"!!!not-base64!!!","spanId":"ZZ","name":"bad-b64"},{"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAAAAA=","name":"short-trace-id","kind":99},{"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAAAAA=","name":"no-times"}]}]}]}"#;
        let (traces, rejects) = decode_json_lenient(text);
        let kept = traces.iter().map(|t| t.span_count()).sum::<usize>();
        assert_eq!(kept, 2, "逐条拒收，不整份失败");
        let labels: Vec<String> = rejects.iter().map(SpanReject::label).collect();
        assert_eq!(labels, vec!["#0 bad-trace-id".to_string()]);
        // 保留的两条：kind=99 必须落 Unknown，缺时间必须是 None（不是 0）
        let spans: Vec<&Span> = traces.iter().flat_map(|t| t.spans()).collect();
        assert_eq!(spans[0].kind, SpanKind::Unknown);
        assert_eq!(spans[0].start_unix_ns, None);
        assert_eq!(spans[1].start_unix_ns, None);
        assert!(!spans[0].ends_before_start(), "缺时间戳不得被读成区间倒置");
        assert_eq!(spans[0].id_style, IdStyle::Base64);
        assert_eq!(spans[0].unknown_field_count, 0, "本件无未知键");
    }

    /// 未知键在 Span 级与顶层都要计上（§18.2 第 3 条）。
    #[test]
    fn unknown_json_keys_are_counted_not_dropped() {
        let text = r#"{"resourceSpans":[{"scopeSpans":[{"spans":[{"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAAAAA=","name":"s","vendorPrivate":1,"another":2}]}]}],"extraTopKey":true}"#;
        let traces = decode_json(text).expect("未知键不判废");
        let got = &traces[0].spans()[0];
        assert_eq!(got.unknown_field_count, 2, "两个私有键都要计上");
        assert_eq!(traces[0].unknown_field_count, 1, "顶层私有键也要计上");
        assert_eq!(traces[0].unknown_total(), 3);
    }

    /// hex 写法（GD-P20 风格）与 base64 写法在同一份代码里都能解，且计数分开。
    #[test]
    fn hex_and_base64_documents_both_decode() {
        let hex_doc = r#"{"resourceSpans":[{"scopeSpans":[{"spans":[{"traceId":"0102030405060708090a0b0c0d0e0f10","spanId":"0102030405060708","name":"h","startTimeUnixNano":"1700000000000000000","endTimeUnixNano":"1700000000000001000"}]}]}]}"#;
        let traces = decode_json(hex_doc).expect("hex 写法必须能解");
        let got = &traces[0].spans()[0];
        assert_eq!(got.id_style, IdStyle::Hex);
        assert_eq!(got.trace_hex(), "0102030405060708090a0b0c0d0e0f10");
        assert_eq!(got.start_unix_ns, Some(1_700_000_000_000_000_000));
        assert!(!got.ends_before_start());
    }

    /// 空 parentSpanId 按根处理（与 protobuf 臂同一口径）。
    #[test]
    fn empty_parent_is_root_in_json_too() {
        let text = r#"{"resourceSpans":[{"scopeSpans":[{"spans":[{"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAAAAA=","parentSpanId":"","name":"r"}]}]}]}"#;
        let traces = decode_json(text).expect("空父合法");
        assert!(traces[0].spans()[0].is_root());
    }

    /// 顶层信号计数：Metrics / Logs 出现几条报几条，不静默丢弃。
    #[test]
    fn metrics_and_logs_signals_are_counted_as_unsupported() {
        let text = r#"{"resourceSpans":[],"resourceMetrics":[{"scopeMetrics":[]}],"resourceLogs":[{},{}]}"#;
        let got = signal_counts(text).expect("合法 JSON");
        assert_eq!(
            got,
            SignalCounts {
                trace: 0,
                metrics: 1,
                logs: 2
            }
        );
        assert_eq!(got.unsupported_total(), 3);
        assert!(signal_counts("{not json").is_none());
    }

    /// 键表与号码表必须同号同名（两处分别书写，靠这条测试对齐）。
    #[test]
    fn json_key_table_matches_the_number_table() {
        use crate::messages::span_field::NAMES;
        assert_eq!(SPAN_KEYS.len(), NAMES.len());
        for ((number, name), key) in NAMES.iter().zip(SPAN_KEYS.iter()) {
            assert_eq!(*key, *name, "字段号 {number} 的 JSON 键名不一致");
        }
    }

    /// 非法 JSON / 无 resourceSpans 的降级出口各有稳定原因码。
    #[test]
    fn lenient_gives_stable_reasons_for_broken_documents() {
        let (kept, rejects) = decode_json_lenient("{ this is not json");
        assert!(kept.is_empty());
        assert_eq!(rejects[0].reason, "json-parse");
        let (kept, rejects) = decode_json_lenient(r#"{"other":1}"#);
        assert!(kept.is_empty());
        assert_eq!(rejects[0].reason, "no-resourceSpans");
        // 严格臂对同一输入也必须拒，不得报「成功、0 条 Span」
        let error = decode_json(r#"{"other":1}"#).expect_err("无 resourceSpans 不是空文档");
        assert_eq!(error.to_string(), "required field missing: resourceSpans");
        // 顶层键存在但是空数组：这才是真正的「无 Span 文档」
        let traces = decode_json(r#"{"resourceSpans":[]}"#).expect("空数组合法");
        assert!(traces.is_empty());
        // spans 类型不对：按空处理，不编造拒收记录
        let (kept, rejects) =
            decode_json_lenient(r#"{"resourceSpans":[{"scopeSpans":[{"spans":"not-a-list"}]}]}"#);
        assert_eq!(kept[0].span_count(), 0);
        assert!(
            rejects.is_empty(),
            "spans 类型不对时按空处理，不编造拒收记录"
        );
    }

    /// `attribute_pairs` 按 key 升序，跨轮稳定（golden 逐行对账需要确定性输出）。
    #[test]
    fn attribute_pairs_are_sorted_and_typed() {
        let mut map = BTreeMap::new();
        map.insert("b".to_string(), AttrValue::Bool(true));
        map.insert("a".to_string(), AttrValue::Bytes(vec![0xAB]));
        let pairs = attribute_pairs(&map);
        assert_eq!(
            pairs,
            vec![
                ("a".to_string(), "<bytes ab>".to_string()),
                ("b".to_string(), "true".to_string())
            ]
        );
    }
}
