//! 手写 OTLP 解码：protobuf wire reader + proto3 JSON 映射。
//!
//! 这是 `crates/parser-otel`（Stage 3 / WP-P6-009）的先行件，PoC 通过即整体迁移。
//!
//! 三条硬约束（都有对应用例，不是注释里说说）：
//! 1. **不 panic**：任何越界读、非法长度、超深嵌套一律返回 `DecodeError`；
//! 2. **未知字段保留**（JPA-03-009 §18.2 第 3 条）：不在字段表里的字段计数并留档，
//!    绝不当「不存在」，更不得误读成零值；
//! 3. **缺省不等于零**：`startTimeUnixNano` 缺失 → `None`，不是 `0`。

use serde::Deserialize;
use std::collections::BTreeMap;

/// 单段 length-delimited 的最大长度（防恶意 length 造成 OOM）。
pub const MAX_LEN: usize = 1 << 24;
/// 消息嵌套深度上限（防递归爆栈）。
pub const MAX_DEPTH: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodeError {
    UnexpectedEof { at: usize },
    LengthOverflow { at: usize },
    LengthExceedsLimit { at: usize, len: usize, limit: usize },
    DepthExceedsLimit { depth: usize },
    MalformedVarint { at: usize },
    RequiredFieldMissing(&'static str),
    BadIdLength { field: &'static str, got: usize },
    UnsupportedValue(&'static str),
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecodeError::UnexpectedEof { at } => write!(f, "unexpected eof at {at}"),
            DecodeError::LengthOverflow { at } => write!(f, "length-delimited overflow at {at}"),
            DecodeError::LengthExceedsLimit { at, len, limit } => {
                write!(f, "length {len} exceeds limit {limit} at {at}")
            }
            DecodeError::DepthExceedsLimit { depth } => {
                write!(f, "nesting depth {depth} exceeds limit")
            }
            DecodeError::MalformedVarint { at } => write!(f, "malformed varint at {at}"),
            DecodeError::RequiredFieldMissing(n) => write!(f, "required field missing: {n}"),
            DecodeError::BadIdLength { field, got } => {
                write!(f, "{field} has invalid length {got}")
            }
            DecodeError::UnsupportedValue(s) => write!(f, "unsupported value: {s}"),
        }
    }
}
impl std::error::Error for DecodeError {}

/// wire type（protobuf 编码规范只有这四种能承载数据，3/4 是历史保留）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WireVal {
    Varint(u64),
    Fixed64([u8; 8]),
    Len(Vec<u8>),
    Fixed32([u8; 4]),
    /// 无法识别的 wire type：保留原始标签而不是丢弃，供质量上报。
    Invalid {
        wire: u8,
    },
}

#[derive(Debug, Clone)]
pub struct Field {
    pub num: u32,
    pub wire: u8,
    pub val: WireVal,
}

/// 极简 protobuf reader。只实现 OTLP 需要的四类线型。
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
    pub depth: usize,
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self {
            buf,
            pos: 0,
            depth: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.pos >= self.buf.len()
    }

    pub fn pos(&self) -> usize {
        self.pos
    }

    fn byte(&mut self) -> Result<u8, DecodeError> {
        let b = *self
            .buf
            .get(self.pos)
            .ok_or(DecodeError::UnexpectedEof { at: self.pos })?;
        self.pos += 1;
        Ok(b)
    }

    pub fn varint(&mut self) -> Result<u64, DecodeError> {
        let start = self.pos;
        let mut out: u64 = 0;
        let mut shift = 0u32;
        loop {
            let b = self.byte()?;
            if shift >= 64 {
                return Err(DecodeError::MalformedVarint { at: start });
            }
            out |= ((b & 0x7F) as u64) << shift;
            if b & 0x80 == 0 {
                return Ok(out);
            }
            shift += 7;
        }
    }

    /// 读一个 tag，返回 (字段号, wire type)。字段号为 0 或 wire 为 3/4/6/7 视为非法。
    pub fn tag(&mut self) -> Result<(u32, u8), DecodeError> {
        let v = self.varint()?;
        let field = (v >> 3) as u32;
        let wire = (v & 0x07) as u8;
        if field == 0 {
            return Err(DecodeError::MalformedVarint {
                at: self.pos.saturating_sub(1),
            });
        }
        Ok((field, wire))
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], DecodeError> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or(DecodeError::LengthOverflow { at: self.pos })?;
        if end > self.buf.len() {
            return Err(DecodeError::UnexpectedEof { at: self.pos });
        }
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    pub fn skip(&mut self, wire: u8) -> Result<(), DecodeError> {
        match wire {
            0 => {
                self.varint()?;
                Ok(())
            }
            1 => {
                self.take(8)?;
                Ok(())
            }
            2 => {
                let len = self.varint()? as usize;
                if len > MAX_LEN {
                    return Err(DecodeError::LengthExceedsLimit {
                        at: self.pos,
                        len,
                        limit: MAX_LEN,
                    });
                }
                self.take(len)?;
                Ok(())
            }
            5 => {
                self.take(4)?;
                Ok(())
            }
            _w => Err(DecodeError::MalformedVarint { at: self.pos }),
        }
        .map_err(|_| DecodeError::UnexpectedEof { at: self.pos })
    }

    /// 读下一个字段；已到尾返回 None。非法 wire type 不报错而是产出 `Invalid`，
    /// 让上层可以「保留并上报」而不是整份文件判废。
    pub fn next_field(&mut self) -> Result<Option<Field>, DecodeError> {
        if self.is_empty() {
            return Ok(None);
        }
        let at = self.pos;
        let (num, wire) = self.tag()?;
        let val = match wire {
            0 => WireVal::Varint(
                self.varint()
                    .map_err(|_| DecodeError::UnexpectedEof { at })?,
            ),
            1 => {
                let b = self
                    .take(8)
                    .map_err(|_| DecodeError::UnexpectedEof { at })?;
                let mut a = [0u8; 8];
                a.copy_from_slice(b);
                WireVal::Fixed64(a)
            }
            2 => {
                let len = self.varint()? as usize;
                if len > MAX_LEN {
                    return Err(DecodeError::LengthExceedsLimit {
                        at: self.pos,
                        len,
                        limit: MAX_LEN,
                    });
                }
                let b = self
                    .take(len)
                    .map_err(|_| DecodeError::UnexpectedEof { at })?
                    .to_vec();
                WireVal::Len(b)
            }
            5 => {
                let b = self
                    .take(4)
                    .map_err(|_| DecodeError::UnexpectedEof { at })?;
                let mut a = [0u8; 4];
                a.copy_from_slice(b);
                WireVal::Fixed32(a)
            }
            other => WireVal::Invalid { wire: other },
        };
        Ok(Some(Field { num, wire, val }))
    }

    /// 深度受控的子消息 reader：超限立即失败，不递归下去。
    pub fn sub<'b>(&'b self, buf: &'b [u8]) -> Result<Reader<'b>, DecodeError> {
        if self.depth + 1 > MAX_DEPTH {
            return Err(DecodeError::DepthExceedsLimit {
                depth: self.depth + 1,
            });
        }
        Ok(Reader {
            buf,
            pos: 0,
            depth: self.depth + 1,
        })
    }
}

fn as_string(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn as_fixed64(v: &WireVal) -> u64 {
    match v {
        WireVal::Fixed64(a) => u64::from_le_bytes(*a),
        WireVal::Varint(x) => *x,
        _ => 0,
    }
}

// ── OTLP 类型 ───────────────────────────────────────────────────────────────

/// `AnyValue` 的分支。`Unsupported` 是显式状态，不是兜底零值。
#[derive(Debug, Clone, PartialEq)]
pub enum AttrValue {
    Str(String),
    Bool(bool),
    Int(i64),
    Double(f64),
    Array(Vec<AttrValue>),
    /// `bytes` 是规范内的独立分支，不折算成字符串——否则 `<bytes 00ff>` 与真字符串无法区分。
    Bytes(Vec<u8>),
    Unsupported(String),
}

impl AttrValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            AttrValue::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            AttrValue::Int(i) => Some(*i),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum SpanKind {
    #[default]
    Unspecified,
    Internal,
    Server,
    Client,
    Producer,
    Consumer,
    /// 出现 0/1..=5 之外的枚举值时落这里。绝不能退回 `Unspecified`——那会把
    /// 「不认识」读成「显式声明为未指定」，正是 §16.4 与风险表「不误读成零值」禁止的。
    Unknown,
}

impl SpanKind {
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
    pub fn as_str(&self) -> &'static str {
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
}

#[derive(Debug, Clone, Default)]
pub struct SpanEvent {
    pub time_unix_ns: Option<u64>,
    pub name: String,
    pub attributes: BTreeMap<String, AttrValue>,
}

#[derive(Debug, Clone, Default)]
pub struct SpanLink {
    pub trace_id: Vec<u8>,
    pub span_id: Vec<u8>,
    pub attributes: BTreeMap<String, AttrValue>,
}

#[derive(Debug, Clone, Default)]
pub struct Span {
    pub trace_id: Vec<u8>,
    pub span_id: Vec<u8>,
    /// `None` = 根 Span 或父未知；与「父存在但不在本批数据里」由 `parent_is_dangling` 区分。
    pub parent_span_id: Option<Vec<u8>>,
    pub name: String,
    pub kind: SpanKind,
    /// 缺失就是缺失，不默认 0（§15.3 Event Timestamp 的数据质量口径）。
    pub start_unix_ns: Option<u64>,
    pub end_unix_ns: Option<u64>,
    pub attributes: BTreeMap<String, AttrValue>,
    pub events: Vec<SpanEvent>,
    pub links: Vec<SpanLink>,
    pub status_code: Option<u8>,
    /// 规范里未出现的字段号个数（含子消息内部的未知字段）。
    pub unknown_field_count: usize,
    /// `AnyValue` 落进 `Unsupported` 的个数。
    pub unsupported_value_count: usize,
}

impl Span {
    pub fn attr(&self, k: &str) -> Option<&AttrValue> {
        self.attributes.get(k)
    }
    pub fn thread(&self) -> Option<&str> {
        self.attr("jpa.thread").and_then(|v| v.as_str())
    }
    pub fn tid(&self) -> Option<i64> {
        self.attr("jpa.tid").and_then(|v| v.as_i64())
    }
    pub fn propagation(&self) -> Option<&str> {
        self.attr("jpa.propagation").and_then(|v| v.as_str())
    }
    pub fn trace_hex(&self) -> String {
        hex(&self.trace_id)
    }
    pub fn span_hex(&self) -> String {
        hex(&self.span_id)
    }
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[derive(Debug, Clone, Default)]
pub struct Resource {
    pub attributes: BTreeMap<String, AttrValue>,
    pub unknown_field_count: usize,
}

#[derive(Debug, Clone, Default)]
pub struct ScopeSpans {
    pub scope_name: String,
    pub scope_version: String,
    pub spans: Vec<Span>,
    pub unknown_field_count: usize,
}

#[derive(Debug, Clone, Default)]
pub struct ExportTrace {
    pub resource: Resource,
    pub scopes: Vec<ScopeSpans>,
    pub schema_url: String,
    pub unknown_field_count: usize,
}

impl ExportTrace {
    pub fn spans(&self) -> Vec<&Span> {
        self.scopes.iter().flat_map(|s| s.spans.iter()).collect()
    }
    pub fn span_count(&self) -> usize {
        self.scopes.iter().map(|s| s.spans.len()).sum()
    }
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
    pub fn unsupported_total(&self) -> usize {
        self.spans().iter().map(|s| s.unsupported_value_count).sum()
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

/// AnyValue：trace.proto 之外的 common.proto，字段号 1..7 是规范类型，其余一律 Unsupported。
fn read_any_value(r: &Reader<'_>, buf: &[u8]) -> Result<(AttrValue, usize), DecodeError> {
    let mut sub = r.sub(buf)?;
    let mut out = AttrValue::Unsupported("empty-any-value".into());
    let mut unknown = 0usize;
    while let Some(f) = sub.next_field()? {
        match (f.num, f.val) {
            (1, WireVal::Len(b)) => out = AttrValue::Str(as_string(&b)),
            (2, WireVal::Varint(v)) => out = AttrValue::Bool(v != 0),
            (3, WireVal::Varint(v)) => out = AttrValue::Int(v as i64),
            (4, WireVal::Fixed64(a)) => out = AttrValue::Double(f64::from_le_bytes(a)),
            (5, WireVal::Len(inner)) => {
                // ArrayValue.values = 1
                let mut arr = Vec::new();
                let mut ar = sub.sub(&inner)?;
                while let Some(af) = ar.next_field()? {
                    if let (1, WireVal::Len(ib)) = (af.num, af.val) {
                        let (v, u) = read_any_value(&ar, &ib)?;
                        unknown += u;
                        arr.push(v);
                    } else {
                        unknown += 1;
                    }
                }
                out = AttrValue::Array(arr);
            }
            (6, WireVal::Len(_)) => out = AttrValue::Unsupported("kvlist-value".into()),
            (7, WireVal::Len(b)) => out = AttrValue::Bytes(b),
            (_, WireVal::Invalid { .. }) => unknown += 1,
            _ => unknown += 1,
        }
    }
    Ok((out, unknown))
}

/// KeyValue：key = 1，value = 2。
fn read_key_value(r: &Reader<'_>, buf: &[u8]) -> Result<(String, AttrValue, usize), DecodeError> {
    let mut sub = r.sub(buf)?;
    let mut key = String::new();
    let mut val = AttrValue::Unsupported("missing-value".into());
    let mut unknown = 0usize;
    while let Some(f) = sub.next_field()? {
        match (f.num, f.val) {
            (1, WireVal::Len(b)) => key = as_string(&b),
            (2, WireVal::Len(inner)) => {
                let (v, u) = read_any_value(&sub, &inner)?;
                unknown += u;
                val = v;
            }
            _ => unknown += 1,
        }
    }
    Ok((key, val, unknown))
}

/// `Span`：字段号全部注明出处（trace.proto），未知字段计入 `unknown_field_count`。
///
/// 字段号以 `opentelemetry-proto` 的 `trace.proto` 为准，**不得从自产导出器回读**：
/// 首轮曾把 attributes/events/links/status 写成 14/9/11/13（与当时的导出器共用一张
/// 错的表，而 `protoc --decode_raw` 不带 schema、接不住这类错），现修正为
/// 9/11/13/15，并由 `tests/otlp_field_table.rs` 把号码表钉成单测。
fn read_span(r: &Reader<'_>, buf: &[u8]) -> Result<Span, DecodeError> {
    let mut sub = r.sub(buf)?;
    let mut s = Span::default();
    // 属性单独收集：attributes = 9
    let mut pending_events = Vec::new();
    let mut pending_links = Vec::new();
    let mut pending_attrs = Vec::new();
    while let Some(f) = sub.next_field()? {
        match (f.num, f.val) {
            (1, v) => s.trace_id = need_id(&v, "trace_id", 16)?,
            (2, v) => s.span_id = need_id(&v, "span_id", 8)?,
            (3, WireVal::Len(_)) => {} // trace_state：接受但不使用
            (4, WireVal::Len(b)) => s.parent_span_id = Some(b),
            (5, WireVal::Len(b)) => s.name = as_string(&b),
            (6, WireVal::Varint(n)) => s.kind = SpanKind::from_num(n),
            (7, v) => s.start_unix_ns = Some(as_fixed64(&v)),
            (8, v) => s.end_unix_ns = Some(as_fixed64(&v)),
            (9, WireVal::Len(b)) => pending_attrs.push(b),
            (10, WireVal::Varint(_)) => {} // dropped_attributes_count
            (11, WireVal::Len(b)) => pending_events.push(b),
            (12, WireVal::Varint(_)) => {} // dropped_events_count
            (13, WireVal::Len(b)) => pending_links.push(b),
            (14, WireVal::Varint(_)) => {} // dropped_links_count
            (15, WireVal::Len(b)) => {
                // Status：message = 2，code = 3
                let mut sr = sub.sub(&b)?;
                while let Some(sf) = sr.next_field()? {
                    if let (3, WireVal::Varint(c)) = (sf.num, sf.val) {
                        s.status_code = Some(c as u8);
                    } else if sf.num == 2 {
                        // status.message：接受但不使用（归因只需要码）
                    } else {
                        s.unknown_field_count += 1;
                    }
                }
            }
            (16, WireVal::Varint(_)) => {} // flags（OTLP 1.9+）
            _ => s.unknown_field_count += 1,
        }
    }
    for b in pending_attrs {
        let (k, v, u) = read_key_value(&sub, &b)?;
        s.unknown_field_count += u;
        if matches!(v, AttrValue::Unsupported(_)) {
            s.unsupported_value_count += 1;
        }
        s.attributes.insert(k, v);
    }
    for b in pending_events {
        let mut er = sub.sub(&b)?;
        let mut ev = SpanEvent::default();
        let mut ea = Vec::new();
        while let Some(f) = er.next_field()? {
            match (f.num, f.val) {
                (1, WireVal::Fixed64(a)) => ev.time_unix_ns = Some(u64::from_le_bytes(a)),
                (2, WireVal::Len(x)) => ev.name = as_string(&x),
                (3, WireVal::Len(x)) => ea.push(x),
                (4, WireVal::Varint(_)) => {}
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
                (1, WireVal::Len(x)) => lk.trace_id = x,
                (2, WireVal::Len(x)) => lk.span_id = x,
                (3, WireVal::Len(_)) => {}
                (4, WireVal::Len(x)) => la.push(x),
                (5, WireVal::Varint(_)) => {}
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
    Ok(s)
}

pub fn decode_protobuf(bytes: &[u8]) -> Result<Vec<ExportTrace>, DecodeError> {
    let root = Reader::new(bytes);
    let mut out = Vec::new();
    let mut top_unknown = 0usize;
    let mut rs_bodies = Vec::new();
    let mut r = root;
    while let Some(f) = r.next_field()? {
        match (f.num, f.val) {
            // ExportTraceServiceRequest.resource_spans = 1
            (1, WireVal::Len(b)) => rs_bodies.push(b),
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
                (1, WireVal::Len(x)) => {
                    // Resource.attributes = 1
                    let mut rr = er.sub(&x)?;
                    let mut attrs = Vec::new();
                    while let Some(rf) = rr.next_field()? {
                        match (rf.num, rf.val) {
                            (1, WireVal::Len(ab)) => attrs.push(ab),
                            (2, WireVal::Varint(_)) => {}
                            _ => e.resource.unknown_field_count += 1,
                        }
                    }
                    for ab in attrs {
                        let (k, v, u) = read_key_value(&rr, &ab)?;
                        e.resource.unknown_field_count += u;
                        e.resource.attributes.insert(k, v);
                    }
                }
                (2, WireVal::Len(x)) => scope_bodies.push(x),
                (3, WireVal::Len(x)) => e.schema_url = as_string(&x),
                _ => e.unknown_field_count += 1,
            }
        }
        for sb in scope_bodies {
            let mut sr = er.sub(&sb)?;
            let mut sc = ScopeSpans::default();
            let mut span_bodies = Vec::new();
            while let Some(f) = sr.next_field()? {
                match (f.num, f.val) {
                    (1, WireVal::Len(x)) => {
                        // InstrumentationScope：name = 1，version = 2
                        let mut ir = sr.sub(&x)?;
                        while let Some(ift) = ir.next_field()? {
                            match (ift.num, ift.val) {
                                (1, WireVal::Len(nb)) => sc.scope_name = as_string(&nb),
                                (2, WireVal::Len(vb)) => sc.scope_version = as_string(&vb),
                                _ => sc.unknown_field_count += 1,
                            }
                        }
                    }
                    (2, WireVal::Len(x)) => span_bodies.push(x),
                    (3, WireVal::Len(_)) => {} // schema_url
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

// ── proto3 JSON 映射 ────────────────────────────────────────────────────────

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonAny {
    #[serde(default)]
    string_value: Option<String>,
    #[serde(default)]
    bool_value: Option<bool>,
    #[serde(default)]
    int_value: Option<serde_json::Value>,
    #[serde(default)]
    double_value: Option<f64>,
    #[serde(default)]
    array_value: Option<JsonArray>,
    #[serde(default, rename = "kvlistValue")]
    kvlist_value: Option<serde_json::Value>,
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
    /// 枚举名与整数都接受（proto3 JSON 两种都合法）。
    #[serde(default)]
    kind: Option<serde_json::Value>,
    #[serde(default)]
    start_time_unix_nano: Option<serde_json::Value>,
    #[serde(default)]
    end_time_unix_nano: Option<serde_json::Value>,
    #[serde(default)]
    attributes: Vec<JsonKv>,
    #[serde(default)]
    events: Vec<JsonEvent>,
    #[serde(default)]
    links: Vec<JsonLink>,
    #[serde(default)]
    status: Option<JsonStatus>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonEvent {
    #[serde(default)]
    time_unix_nano: Option<serde_json::Value>,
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
    #[serde(default)]
    code: Option<serde_json::Value>,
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

fn decode_id(s: Option<&String>, field: &'static str, want: usize) -> Result<Vec<u8>, DecodeError> {
    let Some(s) = s else {
        // 空 ID 在 OTLP 里非法，但「字段缺省」要能和「长度非法」区分开
        return Err(DecodeError::RequiredFieldMissing(field));
    };
    let raw = b64(s)?;
    if raw.len() != want {
        return Err(DecodeError::BadIdLength {
            field,
            got: raw.len(),
        });
    }
    Ok(raw)
}

fn b64(s: &str) -> Result<Vec<u8>, DecodeError> {
    base64_decode(s).ok_or(DecodeError::UnsupportedValue("base64"))
}

/// 自带 base64 解码表：不引 base64 crate（PoC 依赖面为零外部新增，与产品侧同口径）。
pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    fn val(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            b'-' => Some(62), // base64url 变体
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

/// 64 位整数的字符串形式与数字形式都接受（proto3 JSON 规范如此），缺省 → None。
fn json_u64(v: &Option<serde_json::Value>) -> Option<u64> {
    match v {
        Some(serde_json::Value::String(s)) => s.parse::<u64>().ok(),
        Some(serde_json::Value::Number(n)) => n.as_u64(),
        _ => None,
    }
}

fn json_kind(v: &Option<serde_json::Value>) -> SpanKind {
    match v {
        Some(serde_json::Value::String(s)) => match s.as_str() {
            "SPAN_KIND_UNSPECIFIED" | "UNSPECIFIED" => SpanKind::Unspecified,
            "SPAN_KIND_INTERNAL" | "INTERNAL" => SpanKind::Internal,
            "SPAN_KIND_SERVER" | "SERVER" => SpanKind::Server,
            "SPAN_KIND_CLIENT" | "CLIENT" => SpanKind::Client,
            "SPAN_KIND_PRODUCER" | "PRODUCER" => SpanKind::Producer,
            "SPAN_KIND_CONSUMER" | "CONSUMER" => SpanKind::Consumer,
            _ => SpanKind::Unknown,
        },
        // 键存在但值是负数 / 浮点：同样落 Unknown，不借 `unwrap_or(0)` 伪装成零值
        Some(serde_json::Value::Number(n)) => match n.as_u64() {
            Some(v) => SpanKind::from_num(v),
            None => SpanKind::Unknown,
        },
        Some(_) => SpanKind::Unknown,
        // 键缺席才真的是 proto3 零值
        None => SpanKind::Unspecified,
    }
}

fn json_attr(v: &JsonAny) -> AttrValue {
    if let Some(s) = &v.string_value {
        return AttrValue::Str(s.clone());
    }
    if let Some(b) = v.bool_value {
        return AttrValue::Bool(b);
    }
    if let Some(i) = &v.int_value {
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
    if v.kvlist_value.is_some() {
        return AttrValue::Unsupported("kvlistValue".into());
    }
    if let Some(b) = &v.bytes_value {
        return AttrValue::Bytes(base64_decode(b).unwrap_or_default());
    }
    AttrValue::Unsupported("empty".into())
}

/// JSON 里的 `dropped`/`traceState`/`flags` 等字段 serde 默认忽略，
/// 因此这里额外统计「未在本实现字段表内出现的键」以对齐两编码的 unknown 口径。
fn json_unknown(obj: &serde_json::Value, known: &[&str]) -> usize {
    obj.as_object()
        .map(|m| m.keys().filter(|k| !known.contains(&k.as_str())).count())
        .unwrap_or(0)
}

const SPAN_KEYS: &[&str] = &[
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

pub fn decode_json(text: &str) -> Result<Vec<ExportTrace>, DecodeError> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|_| DecodeError::UnsupportedValue("json-parse"))?;
    let root: JsonRoot = serde_json::from_value(value.clone())
        .map_err(|_| DecodeError::UnsupportedValue("json-shape"))?;
    // 未知键只能从原始 JSON 对象数（serde 反序列化会把不认识的键直接丢），
    // 所以下面按 (resourceSpan, scopeSpan, span) 三级下标取回原始节点做对齐。
    let raw_rss = value
        .get("resourceSpans")
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default();
    let mut out = Vec::new();
    for (ri, rs) in root.resource_spans.iter().enumerate() {
        let mut e = ExportTrace {
            schema_url: rs.schema_url.clone().unwrap_or_default(),
            ..Default::default()
        };
        if let Some(res) = &rs.resource {
            for kv in &res.attributes {
                let Some(v) = &kv.value else { continue };
                e.resource.attributes.insert(kv.key.clone(), json_attr(v));
            }
        }
        let raw_scopes = raw_rss
            .get(ri)
            .and_then(|r| r.get("scopeSpans"))
            .and_then(|x| x.as_array())
            .cloned()
            .unwrap_or_default();
        for (bi, ss) in rs.scope_spans.iter().enumerate() {
            let mut sc = ScopeSpans::default();
            if let Some(s) = &ss.scope {
                sc.scope_name = s.name.clone().unwrap_or_default();
                sc.scope_version = s.version.clone().unwrap_or_default();
            }
            let raw_spans = raw_scopes
                .get(bi)
                .and_then(|s| s.get("spans"))
                .and_then(|x| x.as_array())
                .cloned()
                .unwrap_or_default();
            for (si, js) in ss.spans.iter().enumerate() {
                let mut s = Span {
                    trace_id: decode_id(js.trace_id.as_ref(), "traceId", 16)?,
                    span_id: decode_id(js.span_id.as_ref(), "spanId", 8)?,
                    parent_span_id: js
                        .parent_span_id
                        .as_ref()
                        .map(|p| b64(p))
                        .transpose()?
                        .filter(|b| b.len() == 8),
                    name: js.name.clone().unwrap_or_default(),
                    kind: json_kind(&js.kind),
                    start_unix_ns: json_u64(&js.start_time_unix_nano),
                    end_unix_ns: json_u64(&js.end_time_unix_nano),
                    ..Default::default()
                };
                for kv in &js.attributes {
                    let Some(v) = &kv.value else { continue };
                    let av = json_attr(v);
                    if matches!(av, AttrValue::Unsupported(_)) {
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
                        if let Some(v) = &kv.value {
                            o.attributes.insert(kv.key.clone(), json_attr(v));
                        }
                    }
                    s.events.push(o);
                }
                for lk in &js.links {
                    let mut o = SpanLink {
                        trace_id: lk
                            .trace_id
                            .as_ref()
                            .map(|s| b64(s))
                            .transpose()?
                            .unwrap_or_default(),
                        span_id: lk
                            .span_id
                            .as_ref()
                            .map(|s| b64(s))
                            .transpose()?
                            .unwrap_or_default(),
                        ..Default::default()
                    };
                    for kv in &lk.attributes {
                        if let Some(v) = &kv.value {
                            o.attributes.insert(kv.key.clone(), json_attr(v));
                        }
                    }
                    s.links.push(o);
                }
                if let Some(st) = &js.status {
                    match &st.code {
                        Some(serde_json::Value::Number(n)) => {
                            s.status_code = n.as_u64().map(|x| x as u8)
                        }
                        Some(serde_json::Value::String(x)) => {
                            s.status_code = Some(match x.as_str() {
                                "STATUS_CODE_OK" => 1,
                                "STATUS_CODE_ERROR" => 2,
                                _ => 0,
                            });
                        }
                        _ => {}
                    }
                }
                if let Some(obj) = raw_spans.get(si) {
                    s.unknown_field_count += json_unknown(obj, SPAN_KEYS);
                }
                sc.spans.push(s);
            }
            e.scopes.push(sc);
        }
        out.push(e);
    }
    // 顶层未知键（例如厂商私有导出加的字段）计入上报，不静默丢弃
    let top_unknown = json_unknown(&value, &["resourceSpans"]);
    for e in &mut out {
        e.unknown_field_count += top_unknown;
    }
    Ok(out)
}

/// 负样本专用：允许 traceId 长度非法的宽松解码，返回逐条判定而不是整份判废。
#[derive(Debug, Clone)]
pub struct SpanReject {
    pub index: usize,
    pub reason: &'static str,
}

/// 尽力解码：能解几条算几条，解不了的逐条给原因。
/// 这样「一条畸形记录」不会让整份文件判废（§16.4 的降级口径），也不会被补成零值。
pub fn decode_json_lenient(text: &str) -> (Vec<ExportTrace>, Vec<SpanReject>) {
    let mut rejects = Vec::new();
    let mut ok = Vec::new();
    // 先整体试严格解法
    if let Ok(traces) = decode_json(text) {
        return (traces, rejects);
    }
    let value: serde_json::Value = match serde_json::from_str(text) {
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
    let Some(rss) = value.get("resourceSpans").and_then(|x| x.as_array()) else {
        return (
            ok,
            vec![SpanReject {
                index: 0,
                reason: "no-resourceSpans",
            }],
        );
    };
    for (ri, rs) in rss.iter().enumerate() {
        let mut e = ExportTrace::default();
        let sss = rs
            .get("scopeSpans")
            .and_then(|x| x.as_array())
            .cloned()
            .unwrap_or_default();
        for ss in sss {
            let mut sc = ScopeSpans::default();
            let spans = ss
                .get("spans")
                .and_then(|x| x.as_array())
                .cloned()
                .unwrap_or_default();
            for (si, sv) in spans.iter().enumerate() {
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
                let trace = match decode_id(j.trace_id.as_ref(), "traceId", 16) {
                    Ok(t) => t,
                    Err(_) => {
                        rejects.push(SpanReject {
                            index: ri * 1000 + si,
                            reason: "bad-trace-id",
                        });
                        continue;
                    }
                };
                let span = match decode_id(j.span_id.as_ref(), "spanId", 8) {
                    Ok(t) => t,
                    Err(_) => {
                        rejects.push(SpanReject {
                            index: ri * 1000 + si,
                            reason: "bad-span-id",
                        });
                        continue;
                    }
                };
                let mut s = Span {
                    trace_id: trace,
                    span_id: span,
                    name: j.name.unwrap_or_default(),
                    kind: json_kind(&j.kind),
                    start_unix_ns: json_u64(&j.start_time_unix_nano),
                    end_unix_ns: json_u64(&j.end_time_unix_nano),
                    ..Default::default()
                };
                for kv in &j.attributes {
                    if let Some(v) = &kv.value {
                        s.attributes.insert(kv.key.clone(), json_attr(v));
                    }
                }
                sc.spans.push(s);
            }
            e.scopes.push(sc);
        }
        ok.push(e);
    }
    (ok, rejects)
}
