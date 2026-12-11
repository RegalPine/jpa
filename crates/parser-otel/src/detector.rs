//! 无魔数的 OTLP 识别：**内容证据 + 必需字段回读**双门槛（WP-P6-009 / P6 计划 §Stage 3.2）。
//!
//! 规范依据：`JPA-03-009 §18.2` 第 1 条（OTLP 无魔数，只能按内容识别）、
//! `JPA-07-004 §6.1`（六级识别优先级，末句「扩展名只能作为辅助线索」）、
//! `JPA-07-004 §4.3`（能力声明必须属实）、
//! `JPA-03-009 §16.4`（原文「不应把 Trace 文件错误标记为 HPROF 或 Thread Dump」，
//! 本 crate 的落地口径是**歧义输入宁可判不识别**——「宁可」是我们选的处置，
//! 不是规范原话，写清这点是为了日后改判据时知道该回看哪一句）。
//! 风险登记：`JPA-P0-技术风险登记表.md` **R-58**（入口文档 §7）。
//!
//! ## 为什么门槛必须是 Structure 级
//!
//! `DetectEvidence::is_decisive()` 只承认 `Magic | Structure | Header`（`result.rs:50`）。
//! 本 crate 没有魔数，`Header` 也没有（OTLP 请求体没有文件头），所以**唯一能让注册表
//! 据此路由的证据级别就是 [`DetectEvidence::Structure`]**。返回 `Content` 的用例
//! 在 [`crate::Candidate`] 里会被降级成不确定候选，等于没判定——这不是保守，是无效。
//!
//! ## 两臂各自的两个门槛（缺一不可）
//!
//! | 臂 | 门槛 1：形状 | 门槛 2：必需字段回读 |
//! |---|---|---|
//! | JSON | 首非空白字符是 `{`，且四个键出现在规范嵌套深度 `resourceSpans@1 → scopeSpans@3 → spans@5 → traceId@7` | 至少**一条** Span 的 `traceId` 解出 16 字节**且** `spanId` 解出 8 字节 |
//! | Protobuf | 顶层存在字段号 1（`resource_spans`）且线型为 length-delimited，逐层 2（`scope_spans`）→ 2（`spans`）帧自洽 | 同一层回读：Span 的 `trace_id = 1` 长度恰 16、`span_id = 2` 长度恰 8 |
//!
//! **深度而不是「键出现过」**：只查键名会让 `{"resourceSpans":{"scopeSpans":…}}`
//! （对象而非数组）这种形状外 OTLP 的文档被认领。数组元素多占一层，规范链的
//! 深度因而恰好是 1/3/5/7——这是可以从字节层面机械核对的事实。
//!
//! **回读而不是「能过一遍字段表」**：GD-P27 的教训是文件口径与解码口径必须同时
//! 成立（3 条 Span / 保留 2 条），而识别阶段能拿到的最强事实就是「至少有一条
//! Span 的标识长度符合规范」。只看键名的实现会把 `{"resourceSpans":[{"scopeSpans":
//! [{"spans":[{}]}]}]}` 认成 OTLP，然后在 `parse` 里产出一个空批次——上游读到的是
//! 「这份 OTLP 里没有 Span」，而事实是「这压根不是 OTLP」。
//!
//! ## 两臂不互相兜底（刻意的）
//!
//! 首非空白字符是 `{` 就**只**走 JSON 臂，失败也不退回 protobuf 臂；反之亦然。
//! 一份合法的 OTLP/JSON 与 OTLP/Protobuf 不可能同时是彼此的输入，兜底只会把
//! 「JSON 形状但键链不全」的输入硬猜成 protobuf 命中——那正是 §16.4 禁止的
//! 「猜格式」。判定失败一律 `Err(ParserError::InvalidFormat)`，理由原文见
//! [`Reject::message`]。

use crate::json::classify_id;
use crate::messages::{
    request_field, resource_spans_field, scope_spans_field, span_field, IdStyle, TRACE_ID_LEN,
};
use crate::wire::{Reader, WireVal};

/// 识别用的读取窗口。
///
/// 判定所需的事实全在文档开头（第一个 `resourceSpans` / 第一级键链 / 第一条 Span
/// 的标识），1 MiB 足够覆盖属性极长的首 Span；超出窗口的输入按「窗口内证据」
/// 判定，这是 [`crate::OtelParser::validate`] 与 `parse` 仍要全量解码的原因。
pub const DETECT_WINDOW: usize = 1024 * 1024;

/// 规范键链的期望深度（`{` 与 `[` 各计一层）。
///
/// 四元组的顺序就是链的顺序；JSON 侧逐键核对，Protobuf 侧对应
/// `request_field::RESOURCE_SPANS` → `resource_spans_field::SCOPE_SPANS` →
/// `scope_spans_field::SPANS` → `span_field::TRACE_ID`。
pub const CHAIN: [(&str, usize); 4] = [
    ("resourceSpans", 1),
    ("scopeSpans", 3),
    ("spans", 5),
    ("traceId", 7),
];

/// 命中时使用的证据级别（见模块头「为什么门槛必须是 Structure 级」）。
pub const EVIDENCE: crate::DetectEvidence = crate::DetectEvidence::Structure;

/// OTLP 的两种编码（`JPA-03-009 §18.2` 第 2 条要求两者等价支持）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Encoding {
    /// OTLP/JSON（proto3 JSON）
    Json,
    /// OTLP/Protobuf
    Protobuf,
}

impl Encoding {
    /// 全部编码。
    pub const ALL: [Encoding; 2] = [Encoding::Json, Encoding::Protobuf];

    /// 规范标签（写进 issue 文案与 `attributes_json`，跨轮 diff 用）。
    pub const fn label(self) -> &'static str {
        match self {
            Encoding::Json => "json",
            Encoding::Protobuf => "protobuf",
        }
    }
}

/// 一次成功判定的全部事实。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    /// 命中的编码臂
    pub encoding: Encoding,
    /// 顶层 `resourceSpans` 个数（JSON 侧只统计窗口内出现的键）
    pub resource_spans: usize,
    /// 扫到的 Span 对象数（**文件口径**，含标识非法的）
    pub spans_seen: usize,
    /// 门槛 2 回读成功的 Span 条数（**逐条配对**，不是两个独立计数取小）
    pub readback_spans: usize,
    /// 标识长度非法的 Span 条数（GD-P27 的 `#0` 就落在这里）
    pub invalid_id_spans: usize,
    /// 顶层出现的其它 OTLP 信号键（`resourceMetrics` / `resourceLogs`）
    pub other_signals: Vec<&'static str>,
}

impl Probe {
    /// 判定是否成立（门槛齐备）。
    pub fn claimable(&self) -> bool {
        self.readback_spans > 0
    }
}

/// 判定不成立的原因（`detect` 据此返回 `InvalidFormat`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reject {
    /// 空输入或全空白
    Empty,
    /// JSON 臂：首个非空白字符不是 `{`
    NotAnObject,
    /// JSON 臂：规范键链缺一环
    JsonChainBroken {
        /// 缺的那一环的键名
        expected: &'static str,
        /// 期望出现的深度
        depth: usize,
    },
    /// JSON 臂：键链齐，但没有一条 Span 的标识对长度合法
    JsonNoIdReadback {
        /// 扫到的 Span 对象数
        spans_seen: usize,
    },
    /// 顶层只有非 Trace 信号（Metrics / Logs）
    NoTraceSignal(String),
    /// Protobuf 臂：帧不自洽或必需字段回读失败
    FrameBroken(String),
}

impl Reject {
    /// 给用户看的完整理由（进 `ParserError::InvalidFormat`，是审计事实的一部分）。
    pub fn message(&self) -> String {
        match self {
            Reject::Empty => "输入为空，无从判定 OTLP".to_string(),
            Reject::NotAnObject => "JSON 臂的首个非空白字符不是 `{`".to_string(),
            Reject::JsonChainBroken { expected, depth } => format!(
                "JSON 键链不完整：`{expected}` 必须出现在嵌套深度 {depth}（规范链 {:?}）",
                CHAIN
            ),
            Reject::JsonNoIdReadback { spans_seen } => format!(
                "键链齐但必需字段回读失败：{spans_seen} 个 Span 里没有一条同时具备 16 字节 traceId 与 8 字节 spanId"
            ),
            Reject::NoTraceSignal(why) => format!("文档不含 Trace 信号：{why}"),
            Reject::FrameBroken(why) => format!("protobuf 帧不自洽：{why}"),
        }
    }
}

/// 按首字符分派两臂之一做判定（**不兜底**，理由见模块头）。
pub fn probe(head: &[u8]) -> Result<Probe, Reject> {
    match head.iter().copied().find(|b| !b.is_ascii_whitespace()) {
        None => Err(Reject::Empty),
        Some(b'{') => probe_json(head),
        Some(_) => probe_protobuf(head),
    }
}

// ============================================================ JSON 臂

/// JSON 臂：键链深度核对 + 标识回读。
///
/// 这里**不**用 serde：`detect` 只拿到窗口内的字节，大文档的窗口尾部必然被截断，
/// 整份反序列化会失败并把合法输入误判成非 OTLP。逐字节扫描只做机械事实
/// （深度、键名、值形状），语义正确性由 [`crate::json::decode_json`] 在
/// `validate` / `parse` 阶段负责——两层各司其职，不重复也不互相顶替。
pub fn probe_json(head: &[u8]) -> Result<Probe, Reject> {
    let mut cur = Cursor::new(head);
    cur.skip_ws();
    if cur.peek() != Some(b'{') {
        return Err(Reject::NotAnObject);
    }
    let mut scan = JsonScan::default();
    let mut depth = 0usize;
    loop {
        cur.skip_ws();
        match cur.peek() {
            None => break,
            Some(b'{') | Some(b'[') => {
                // 6 → 7 的 `{` 就是一条新 Span：标识配对必须从头算，
                // 否则上一条的 traceId 会与这一条的 spanId 拼成假合法 Span
                if depth == SPAN_DEPTH - 1 && cur.peek() == Some(b'{') {
                    scan.begin_span();
                }
                depth += 1;
                cur.i += 1;
            }
            Some(b'}') | Some(b']') => {
                depth = depth.saturating_sub(1);
                cur.i += 1;
                // Span 对象收口（深度从 7 落回 6）时结算这一条的标识配对
                if depth < SPAN_DEPTH {
                    scan.flush_span();
                }
                if depth == 0 {
                    break;
                }
            }
            Some(b',') | Some(b':') => cur.i += 1,
            Some(b'"') => {
                // 已消费这个字符串字面量：后面跟 `:` 才是键，否则它就是值
                let Some(raw) = cur.string() else { break };
                cur.skip_ws();
                if cur.peek() != Some(b':') {
                    continue;
                }
                cur.i += 1;
                cur.skip_ws();
                let value = match cur.peek() {
                    Some(b'"') => cur.string(),
                    // 结构值（`[` / `{`）必须留给主循环算深度，不能当标量吞掉
                    Some(b'{') | Some(b'[') | None => None,
                    _ => {
                        cur.skip_scalar();
                        None
                    }
                };
                scan.note(depth, raw, value);
            }
            Some(_) => cur.skip_scalar(),
        }
    }
    for (index, (key, want)) in CHAIN.iter().take(3).enumerate() {
        if !scan.chain_seen[index] {
            if index == 0 && !scan.other_signals.is_empty() {
                return Err(Reject::NoTraceSignal(format!(
                    "顶层只有 {}",
                    scan.other_signals.join(" / ")
                )));
            }
            return Err(Reject::JsonChainBroken {
                expected: key,
                depth: *want,
            });
        }
    }
    if scan.readback_spans == 0 {
        return Err(Reject::JsonNoIdReadback {
            spans_seen: scan.spans_seen,
        });
    }
    Ok(Probe {
        encoding: Encoding::Json,
        resource_spans: scan.resource_spans,
        spans_seen: scan.spans_seen,
        readback_spans: scan.readback_spans,
        invalid_id_spans: scan.invalid_id_spans,
        other_signals: scan.other_signals,
    })
}

/// Span 对象的嵌套深度（`{`/`[` 各计一层，见 [`CHAIN`]）。
const SPAN_DEPTH: usize = 7;

/// 一轮 JSON 扫描的累积事实。
#[derive(Debug, Default)]
struct JsonScan {
    /// `resourceSpans@1` / `scopeSpans@3` / `spans@5` 是否出现过
    chain_seen: [bool; 3],
    resource_spans: usize,
    /// 扫到的 Span 对象数（含标识非法的）
    spans_seen: usize,
    readback_spans: usize,
    invalid_id_spans: usize,
    other_signals: Vec<&'static str>,
    /// 当前 Span 的标识配对状态（`None` = 该键未出现）
    pending_trace: Option<bool>,
    pending_span: Option<bool>,
}

impl JsonScan {
    /// 进入一条新的 Span 对象：清空上一对的配对状态（**不结算**，
    /// 结算只看对象收口，否则会重复计数）。
    fn begin_span(&mut self) {
        self.pending_trace = None;
        self.pending_span = None;
    }

    /// 记录一个键（`depth` 是键所在的嵌套深度，`value` 是它紧随的字符串值）。
    fn note(&mut self, depth: usize, key: &[u8], value: Option<&[u8]>) {
        match (depth, key) {
            (1, b"resourceSpans") => {
                self.chain_seen[0] = true;
                self.resource_spans += 1;
            }
            (1, b"resourceMetrics") => self.other_signals.push("resourceMetrics"),
            (1, b"resourceLogs") => self.other_signals.push("resourceLogs"),
            (3, b"scopeSpans") => self.chain_seen[1] = true,
            (5, b"spans") => self.chain_seen[2] = true,
            (SPAN_DEPTH, b"traceId") => {
                let ok = id_readback_ok(value, TRACE_ID_LEN);
                self.pending_trace = Some(ok);
            }
            (SPAN_DEPTH, b"spanId") => {
                let ok = id_readback_ok(value, crate::messages::SPAN_ID_LEN);
                self.pending_span = Some(ok);
            }
            _ => {}
        }
    }

    /// 结算一条 Span：两个必需标识都出现且都长度合法才算回读成功。
    fn flush_span(&mut self) {
        let touched = self.pending_trace.is_some() || self.pending_span.is_some();
        let ok = self.pending_trace == Some(true) && self.pending_span == Some(true);
        self.pending_trace = None;
        self.pending_span = None;
        if !touched {
            // 没有任何标识键的对象不算 Span（可能是 attributes 里的别的形状）
            return;
        }
        self.spans_seen += 1;
        if ok {
            self.readback_spans += 1;
        } else {
            self.invalid_id_spans += 1;
        }
    }
}

/// 标识回读：值必须是 hex 或 base64，且解出的字节数恰为 `want`。
///
/// 复用 [`classify_id`] 而不是在这里重写一份判定——两臂对「合法标识」的定义
/// 必须只有一个来源，否则识别会认领解码不肯解的输入。
fn id_readback_ok(value: Option<&[u8]>, want: usize) -> bool {
    let Some(bytes) = value else { return false };
    let Ok(raw) = std::str::from_utf8(bytes) else {
        return false;
    };
    !matches!(
        classify_id(raw, want).style,
        IdStyle::Absent | IdStyle::Invalid
    )
}

/// 窗口内的极简 JSON 游标：只认得字符串、结构字符与未加引号的标量。
#[derive(Debug)]
struct Cursor<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Cursor<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, i: 0 }
    }

    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.i += 1;
        }
    }

    /// 读一个字符串字面量，返回**引号内**的原始字节（转义原样保留）。
    fn string(&mut self) -> Option<&'a [u8]> {
        if self.peek() != Some(b'"') {
            return None;
        }
        let start = self.i + 1;
        let mut j = start;
        while j < self.b.len() {
            match self.b[j] {
                // 跳过转义对，`\"` 不得被当成结束引号
                b'\\' => j += 2,
                b'"' => {
                    self.i = j + 1;
                    return Some(&self.b[start..j]);
                }
                _ => j += 1,
            }
        }
        // 窗口内没有结束引号：指针推到末尾，交给上层收口
        self.i = self.b.len();
        None
    }

    /// 跳过一个未加引号的标量（数字 / `true` / `false` / `null`）。
    fn skip_scalar(&mut self) {
        while let Some(c) = self.peek() {
            if matches!(c, b',' | b'}' | b']' | b'"') {
                break;
            }
            self.i += 1;
        }
    }
}

// ============================================================ Protobuf 臂

/// Protobuf 臂：帧自洽 + 必需标识回读。
///
/// 与 JSON 臂同构的四层：`resourceSpans(1)` → `scopeSpans(2)` → `spans(2)` →
/// `traceId(1)`/`spanId(2)`。任何一层读不通（varint 非法、长度越界、线型不符）
/// 都判 `FrameBroken`——**不降级、不猜**。合法 protobuf 的字段号顺序是
/// 任意的（proto3 不保证写入顺序），因此每层都扫完全部字段而不是只看前几个。
pub fn probe_protobuf(head: &[u8]) -> Result<Probe, Reject> {
    let mut cursor = Reader::new(head);
    let mut resource_spans = 0usize;
    let mut readback = 0usize;
    let mut invalid = 0usize;
    loop {
        let field = match cursor.next_field() {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(error) => return Err(Reject::FrameBroken(error.to_string())),
        };
        if field.num != request_field::RESOURCE_SPANS {
            // 顶层未知字段号不影响判定（§18.2 第 3 条：保留而不是判废）
            continue;
        }
        let WireVal::Len(body) = field.val else {
            return Err(Reject::FrameBroken(format!(
                "resourceSpans(1) 的线型不是 length-delimited（wire={}）",
                field.wire
            )));
        };
        resource_spans += 1;
        let (kept, broken) = readback_in_resource(&body)?;
        readback += kept;
        invalid += broken;
    }
    if resource_spans == 0 {
        return Err(Reject::NoTraceSignal(
            "protobuf 顶层没有 resourceSpans(1) 字段（可能是 Metrics/Logs 请求，本轮不接）"
                .to_string(),
        ));
    }
    if readback == 0 {
        return Err(Reject::FrameBroken(format!(
            "帧能读完（{resource_spans} 个 resourceSpans）但没有一条 Span 具备 16 字节 traceId + 8 字节 spanId，回读门槛不成立"
        )));
    }
    Ok(Probe {
        encoding: Encoding::Protobuf,
        resource_spans,
        spans_seen: readback + invalid,
        readback_spans: readback,
        invalid_id_spans: invalid,
        other_signals: Vec::new(),
    })
}

/// `ResourceSpans` → `ScopeSpans` → `Span` 的回读计数。
///
/// 返回 `(回读成功数, 标识长度非法数)`。
fn readback_in_resource(body: &[u8]) -> Result<(usize, usize), Reject> {
    let mut kept = 0usize;
    let mut broken = 0usize;
    let mut cursor = Reader::new(body);
    loop {
        let field = match cursor.next_field() {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(error) => return Err(Reject::FrameBroken(error.to_string())),
        };
        if field.num != resource_spans_field::SCOPE_SPANS {
            continue;
        }
        let WireVal::Len(scope_body) = field.val else {
            return Err(Reject::FrameBroken(format!(
                "scopeSpans(2) 的线型不是 length-delimited（wire={}）",
                field.wire
            )));
        };
        let (k, b) = readback_in_scope(&scope_body)?;
        kept += k;
        broken += b;
    }
    Ok((kept, broken))
}

/// `ScopeSpans` → `Span` 的回读计数。
fn readback_in_scope(body: &[u8]) -> Result<(usize, usize), Reject> {
    let mut kept = 0usize;
    let mut broken = 0usize;
    let mut cursor = Reader::new(body);
    loop {
        let field = match cursor.next_field() {
            Ok(Some(field)) => field,
            Ok(None) => break,
            Err(error) => return Err(Reject::FrameBroken(error.to_string())),
        };
        if field.num != scope_spans_field::SPANS {
            continue;
        }
        let WireVal::Len(span_body) = field.val else {
            return Err(Reject::FrameBroken(format!(
                "spans(2) 的线型不是 length-delimited（wire={}）",
                field.wire
            )));
        };
        if span_has_ids(&span_body) {
            kept += 1;
        } else {
            broken += 1;
        }
    }
    Ok((kept, broken))
}

/// 一条 Span 体是否具备规范长度的 `trace_id(1)` 与 `span_id(2)`。
fn span_has_ids(body: &[u8]) -> bool {
    let mut cursor = Reader::new(body);
    let mut trace = false;
    let mut span = false;
    // 读不通就是读不通：回读失败即停止扫描，不据此认为文档有效
    while let Ok(Some(field)) = cursor.next_field() {
        match (field.num, field.val) {
            (n, WireVal::Len(bytes)) if n == span_field::TRACE_ID => {
                trace = bytes.len() == TRACE_ID_LEN;
            }
            (n, WireVal::Len(bytes)) if n == span_field::SPAN_ID => {
                span = bytes.len() == crate::messages::SPAN_ID_LEN;
            }
            _ => {}
        }
    }
    trace && span
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::span_field as sf;
    use crate::messages::testmsg;
    use crate::messages::testmsg::{export_of, lened, num};
    use crate::messages::{resource_field, resource_spans_field, scope_spans_field};

    /// 一条标识长度合规的 Span 体。
    fn good_span(name: &str) -> Vec<u8> {
        let mut body = lened(sf::TRACE_ID, &[0xAB; TRACE_ID_LEN]);
        body.extend(lened(sf::SPAN_ID, &[0xCD; crate::messages::SPAN_ID_LEN]));
        body.extend(lened(sf::NAME, name.as_bytes()));
        body.extend(num(sf::KIND, 2));
        body
    }

    /// GD-P27 负样本原文（三条 Span，第 0 条 traceId / spanId 都非法）。
    const NEGATIVE: &str = r#"{"resourceSpans":[{"scopeSpans":[{"spans":[{"traceId":"!!!not-base64!!!","spanId":"ZZ","name":"bad-b64"},{"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAAAAA=","name":"short-trace-id","kind":99},{"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAAAAA=","name":"no-times"}]}]}]}"#;

    /// 规范链齐备的最小 JSON。
    const CANONICAL: &str = r#"{"resourceSpans":[{"scopeSpans":[{"spans":[{"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAAAAA=","name":"s"}]}]}]}"#;

    #[test]
    fn json_arm_claims_only_when_both_gates_hold() {
        let probe = probe_json(CANONICAL.as_bytes()).expect("规范链 + 回读都成立");
        assert_eq!(probe.encoding, Encoding::Json);
        assert_eq!(probe.readback_spans, 1);
        assert_eq!(probe.resource_spans, 1);
        assert!(probe.other_signals.is_empty());

        // 门槛 1 单独不成立：少了 spans 这一环
        let no_spans = r#"{"resourceSpans":[{"scopeSpans":[{"schemaUrl":"x"}]}]}"#;
        assert_eq!(
            probe_json(no_spans.as_bytes()),
            Err(Reject::JsonChainBroken {
                expected: "spans",
                depth: 5
            })
        );
    }

    #[test]
    fn nesting_depth_matters_more_than_key_names() {
        // 键名齐备但**没有数组层**（深度 1/2/3）：形状不是 OTLP，不得认领
        let wrong =
            r#"{"resourceSpans":{"scopeSpans":{"spans":{"traceId":"AAAAAAAAAAAAAAAAAAAAAA=="}}}}"#;
        assert_eq!(
            probe_json(wrong.as_bytes()),
            Err(Reject::JsonChainBroken {
                expected: "scopeSpans",
                depth: 3
            })
        );
    }

    #[test]
    fn readback_is_a_per_span_pairing_not_two_counters() {
        // 一条 Span 只有合法 traceId，另一条只有合法 spanId：
        // 两个独立计数会各得 1 并取小 = 1 而误认领，逐条配对必须判 0
        let split = r#"{"resourceSpans":[{"scopeSpans":[{"spans":[
            {"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","name":"a"},
            {"spanId":"AAAAAAAAAAA=","name":"b"}]}]}]}"#;
        assert_eq!(
            probe_json(split.as_bytes()),
            Err(Reject::JsonNoIdReadback { spans_seen: 2 })
        );
    }

    #[test]
    fn negative_fixture_keeps_two_and_flags_one_invalid() {
        // 两个口径必须同时成立且不相等（GD-P27 golden 的承重面）
        let probe = probe_json(NEGATIVE.as_bytes()).expect("负样本集仍然可判定");
        assert_eq!(probe.spans_seen, 3, "文件口径：三条 Span 都扫得到");
        assert_eq!(probe.readback_spans, 2, "解码口径：保留 2 条");
        assert_eq!(probe.invalid_id_spans, 1, "`#0 bad-trace-id` 必须留下事实");
    }

    #[test]
    fn metrics_and_logs_only_reject_names_the_signal() {
        let metrics = r#"{"resourceMetrics":[{"scopeMetrics":[]}]}"#;
        assert_eq!(
            probe_json(metrics.as_bytes()),
            Err(Reject::NoTraceSignal(
                "顶层只有 resourceMetrics".to_string()
            )),
            "Metrics 不得被认成 Trace，且要点名是哪个信号"
        );
        let logs = r#"{"resourceLogs":[{"resource":{},"scopeLogs":[{"logRecords":[]}]}]}"#;
        assert!(matches!(
            probe_json(logs.as_bytes()),
            Err(Reject::NoTraceSignal(why)) if why == "顶层只有 resourceLogs"
        ));
    }

    #[test]
    fn other_signals_are_reported_alongside_a_valid_trace() {
        // 混合文档：Trace 链成立，Metrics 键必须仍被记下来（不静默丢弃）
        let mixed = r#"{"resourceSpans":[{"scopeSpans":[{"spans":[{"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAAAAA="}]}]}],"resourceMetrics":[]}"#;
        let probe = probe_json(mixed.as_bytes()).expect("Trace 信号成立");
        assert_eq!(probe.other_signals, vec!["resourceMetrics"]);
    }

    #[test]
    fn empty_and_text_inputs_are_never_claimed() {
        assert_eq!(probe(b""), Err(Reject::Empty));
        assert_eq!(probe(b"   \n\t "), Err(Reject::Empty));
        // 文本载体（thread dump 的开头）走 protobuf 臂，必须在帧层判废
        let dump = b"Full thread dump OpenJDK 64-Bit Server VM (21.0.2 mixed mode):\n\"main\" #1\n";
        let error = probe(dump).expect_err("线程快照不得被认成 OTLP");
        assert!(
            matches!(error, Reject::FrameBroken(_) | Reject::NoTraceSignal(_)),
            "实际: {error:?}"
        );
        // HPROF 头同样不得被认领
        let hprof = b"JAVA PROFILE 1.0.2\0";
        assert!(probe(hprof).is_err(), "HPROF 不得被认成 OTLP");
    }

    #[test]
    fn json_input_is_not_fallen_back_to_protobuf() {
        // 首字符 `{` 但键链不全：必须直接判不识别，不得退回 protobuf 臂猜一次
        let not_otlp = r#"{"snapshot":{"threads":[]}}"#;
        assert_eq!(
            probe_json(not_otlp.as_bytes()),
            Err(Reject::JsonChainBroken {
                expected: "resourceSpans",
                depth: 1
            })
        );
        // 分派器与 JSON 臂给同一个结论（无兜底）
        assert!(probe(not_otlp.as_bytes()).is_err());
    }

    #[test]
    fn protobuf_arm_needs_the_whole_chain() {
        let doc = export_of(&good_span("s"));
        let hit = probe(&doc).expect("合法帧必须认领");
        assert_eq!(hit.encoding, Encoding::Protobuf);
        assert_eq!(hit.readback_spans, 1);
        assert_eq!(hit.spans_seen, 1);

        // 少了 spans 层：帧自洽但没有 Span
        let empty_scope = lened(
            request_field::RESOURCE_SPANS,
            &lened(resource_spans_field::SCOPE_SPANS, &[]),
        );
        assert!(
            matches!(probe(&empty_scope), Err(Reject::FrameBroken(_))),
            "无 Span 可回读时必须判废，实际: {:?}",
            probe(&empty_scope)
        );

        // Span 的 traceId 长度差一字节：回读门槛拦住
        let mut bad = lened(sf::TRACE_ID, &[0xAB; 15]);
        bad.extend(lened(sf::SPAN_ID, &[0xCD; 8]));
        let bad_doc = export_of(&bad);
        assert!(
            matches!(probe(&bad_doc), Err(Reject::FrameBroken(_))),
            "标识长度不符规范不得认领，实际: {:?}",
            probe(&bad_doc)
        );
    }

    #[test]
    fn protobuf_top_level_without_resource_spans_is_not_trace() {
        // 顶层只有未知字段号：没有 Trace 信号，判不识别而不是猜一个
        let doc = num(3, 7);
        assert_eq!(
            probe(&doc),
            Err(Reject::NoTraceSignal(
                "protobuf 顶层没有 resourceSpans(1) 字段（可能是 Metrics/Logs 请求，本轮不接）"
                    .to_string()
            ))
        );
    }

    #[test]
    fn truncated_protobuf_window_is_reported_not_claimed() {
        let doc = export_of(&good_span("s"));
        // 只留 tag + 长度前缀，主体在窗口外：帧必然读不通
        let cut = &doc[..2.min(doc.len())];
        assert!(probe(cut).is_err(), "截断输入不得被认领");
    }

    #[test]
    fn escaped_quotes_inside_values_do_not_shift_depth() {
        // 值里带 `\"` 与 `{}`：转义处理不当地把深度算错，键链必须仍能识别
        let text = r#"{"resourceSpans":[{"scopeSpans":[{"spans":[{"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAAAAA=","name":"a \" { \" b"}]}]}]}"#;
        let probe = probe_json(text.as_bytes()).expect("转义不得打断键链");
        assert_eq!(probe.readback_spans, 1);
    }

    #[test]
    fn hex_ids_are_read_back_too() {
        // GD-P20 用 hex 标识：识别臂必须与 base64 一样接受（两批夹具都要能被路由）
        let text = r#"{"resourceSpans":[{"scopeSpans":[{"spans":[{"traceId":"d4e5f6a7b8c90123456789abcdef0123","spanId":"a1b2c3d4e5f60001"}]}]}]}"#;
        let probe = probe_json(text.as_bytes()).expect("hex 写法同样是 OTLP");
        assert_eq!(probe.readback_spans, 1);
    }

    #[test]
    fn window_size_is_advertised_and_used_by_detection() {
        assert_eq!(DETECT_WINDOW, 1024 * 1024);
        assert_eq!(EVIDENCE, crate::DetectEvidence::Structure);
        assert!(EVIDENCE.is_decisive(), "非决定性证据会让注册表路由失效");
        assert_eq!(Encoding::ALL.len(), 2);
        assert_eq!(Encoding::Json.label(), "json");
        assert_eq!(Encoding::Protobuf.label(), "protobuf");
    }

    #[test]
    fn chain_table_matches_the_protobuf_number_table() {
        // 两份表各自书写：JSON 的键链与 protobuf 的号码链必须指向同一条路径
        assert_eq!(CHAIN[0].0, "resourceSpans");
        assert_eq!(CHAIN[1].0, "scopeSpans");
        assert_eq!(CHAIN[2].0, "spans");
        assert_eq!(CHAIN[3].0, "traceId");
        assert_eq!(resource_field::ATTRIBUTES, 1);
        assert_eq!(scope_spans_field::SPANS, 2);
        assert_eq!(request_field::RESOURCE_SPANS, 1);
        // 构造面自检：testmsg 的包装层与本臂用的号码表一致
        let doc = testmsg::export_of(&good_span("s"));
        assert_eq!(doc[0], (1 << 3) | 2, "顶层第一个 tag 必须是 resourceSpans");
    }
}
