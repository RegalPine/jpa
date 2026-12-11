//! OTLP `Span` 字段号表钉桩测试（POC-12 首轮缺陷的反证）。
//!
//! 首轮的自产导出器把 Span 的 `attributes/events/links/status` 写成了
//! 14/9/11/13，而 Rust 解码器用的是同一张错的表 —— 于是「两编码一致」与
//! `protoc --decode_raw` 对照**都成立**（decode_raw 不带 schema，只按号码转写），
//! 缺陷却在任何真实 OTLP 消费者（Collector / Jaeger）身上才会暴露：属性整片丢失。
//! 这正是 `JPA-09-004 §22.3` 与风险表 R-23 禁止的「同源自证」。
//!
//! 本文件因此不复用导出器的写法，而是**手工按 trace.proto 拼字节**，把号码表
//! 钉成断言：正确号码必须被读到；旧号码必须被判未知而不是被读成属性。

use poc_12_trace::otlp::{decode_json, decode_protobuf};

fn tag(out: &mut Vec<u8>, field: u32, wt: u8) {
    let mut v = (field << 3) | u32::from(wt);
    loop {
        let b = (v & 0x7F) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

fn varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let b = (v & 0x7F) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

fn len_field(out: &mut Vec<u8>, field: u32, body: &[u8]) {
    tag(out, field, 2);
    varint(out, body.len() as u64);
    out.extend_from_slice(body);
}

fn fixed64(out: &mut Vec<u8>, field: u32, v: u64) {
    tag(out, field, 1);
    out.extend_from_slice(&v.to_le_bytes());
}

fn varint_field(out: &mut Vec<u8>, field: u32, v: u64) {
    tag(out, field, 0);
    varint(out, v);
}

fn key_value(key: &str, text: &str) -> Vec<u8> {
    let mut av = Vec::new();
    len_field(&mut av, 1, text.as_bytes()); // AnyValue.string_value = 1
    let mut kv = Vec::new();
    len_field(&mut kv, 1, key.as_bytes()); // KeyValue.key = 1
    len_field(&mut kv, 2, &av); // KeyValue.value = 2
    kv
}

/// 按 trace.proto 的权威号码拼一条 Span，包成 ExportTraceServiceRequest。
fn request_with_span(attr_at: u32, status_at: u32) -> Vec<u8> {
    let mut span = Vec::new();
    len_field(&mut span, 1, &[0xAB; 16]); // trace_id = 1
    len_field(&mut span, 2, &[0xCD; 8]); // span_id = 2
    len_field(&mut span, 4, &[0xEF; 8]); // parent_span_id = 4
    len_field(&mut span, 5, b"field-table-probe"); // name = 5
    varint_field(&mut span, 6, 2); // kind = 6（SERVER）
    fixed64(&mut span, 7, 1_796_268_530_830_558_417); // start_time_unix_nano = 7
    fixed64(&mut span, 8, 1_796_268_536_830_844_417); // end_time_unix_nano = 8
    len_field(&mut span, attr_at, &key_value("probe.key", "probe-value"));
    // events = 11：Event{ time_unix_nano = 1, name = 2, attributes = 3 }
    let mut ev = Vec::new();
    fixed64(&mut ev, 1, 1_796_268_531_000_000_000);
    len_field(&mut ev, 2, b"probe-event");
    len_field(&mut ev, 3, &key_value("ev.key", "ev-value"));
    len_field(&mut span, 11, &ev);
    // links = 13：Link{ trace_id = 1, span_id = 2, attributes = 4 }
    let mut lk = Vec::new();
    len_field(&mut lk, 1, &[0x11; 16]);
    len_field(&mut lk, 2, &[0x22; 8]);
    len_field(&mut lk, 4, &key_value("lk.key", "lk-value"));
    len_field(&mut span, 13, &lk);
    // status = 15：Status{ message = 2, code = 3 }
    let mut st = Vec::new();
    len_field(&mut st, 2, b"boom");
    varint_field(&mut st, 3, 2);
    len_field(&mut span, status_at, &st);

    let mut scope = Vec::new();
    len_field(&mut scope, 1, b"probe-scope"); // InstrumentationScope.name = 1
    let mut ss = Vec::new();
    len_field(&mut ss, 1, &scope); // ScopeSpans.scope = 1
    len_field(&mut ss, 2, &span); // ScopeSpans.spans = 2
    let mut res = Vec::new();
    len_field(&mut res, 1, &key_value("service.name", "probe")); // Resource.attributes = 1
    let mut rs = Vec::new();
    len_field(&mut rs, 1, &res); // ResourceSpans.resource = 1
    len_field(&mut rs, 2, &ss); // ResourceSpans.scope_spans = 2
    let mut root = Vec::new();
    len_field(&mut root, 1, &rs); // ExportTraceServiceRequest.resource_spans = 1
    root
}

#[test]
fn span_uses_trace_proto_field_numbers() {
    let bytes = request_with_span(9, 15);
    let traces = decode_protobuf(&bytes).expect("按 trace.proto 号码编码必须可解");
    assert_eq!(traces.len(), 1, "resource_spans 必须解出 1 份");
    let e = &traces[0];
    assert_eq!(e.span_count(), 1);
    let s = e.spans()[0];
    assert_eq!(s.name, "field-table-probe");
    // attributes = 9
    assert!(
        s.attributes.contains_key("probe.key"),
        "Span.attributes 必须落在字段号 9（首轮误写 14）：{s:?}",
    );
    // events = 11，且 Event.time_unix_nano = 1 / name = 2
    assert_eq!(
        s.events.len(),
        1,
        "Span.events 必须落在字段号 11（首轮误写 9）"
    );
    assert_eq!(s.events[0].name, "probe-event");
    assert_eq!(
        s.events[0].time_unix_ns,
        Some(1_796_268_531_000_000_000),
        "Event.time_unix_nano 必须是 1（写成 2 会把 name 当定长 8 读）",
    );
    assert!(s.events[0].attributes.contains_key("ev.key"));
    // links = 13
    assert_eq!(
        s.links.len(),
        1,
        "Span.links 必须落在字段号 13（首轮误写 11）"
    );
    assert!(s.links[0].attributes.contains_key("lk.key"));
    // status = 15，Status.code = 3
    assert_eq!(
        s.status_code,
        Some(2),
        "Status 必须落在 15 且 code 取 3（首轮误写 13/2）",
    );
    // 全部字段都被认得：未知数必须为 0，否则号码表漏项
    assert_eq!(s.unknown_field_count, 0, "规范字段被误判未知：{s:?}");
    assert_eq!(e.unknown_field_count, 0);
}

#[test]
fn legacy_field_numbers_are_rejected_as_unknown_not_misread() {
    // 首轮的错号码：attributes 写在 14、status 写在 13。
    // 修好后这两个位置不再是 Span 字段 —— 必须计入 unknown，且**不得**被读成属性/状态。
    let bytes = request_with_span(14, 13);
    let traces = decode_protobuf(&bytes).expect("未知字段号不影响整份可解");
    let s = traces[0].spans()[0];
    assert!(
        !s.attributes.contains_key("probe.key"),
        "字段号 14 不得再被当成 Span.attributes：{s:?}",
    );
    assert_eq!(s.status_code, None, "字段号 13 不得再被当成 Status");
    assert!(
        s.unknown_field_count >= 2,
        "旧号码必须被计上而不是静默丢弃：{}",
        s.unknown_field_count
    );
}

#[test]
fn json_accepts_all_proto3_span_member_names() {
    // proto3 JSON 的 camelCase 成员名全部合法；漏一项就会虚报 unknown，
    // 与 protobuf 臂的 unknown 口径不再可比（§15.4 两编码一致性的前置）。
    let text = r#"{"resourceSpans":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"probe"}}]},"scopeSpans":[{"scope":{"name":"probe-scope","version":"1"},"spans":[{"traceId":"q8C976y1wtqbyD3aA9gT2A==","spanId":"zNrMW62U1Cw=","name":"json-probe","kind":"SPAN_KIND_SERVER","startTimeUnixNano":"1796268530830558417","endTimeUnixNano":"1796268536830844417","attributes":[{"key":"probe.key","value":{"stringValue":"probe-value"}}],"droppedAttributesCount":0,"events":[{"timeUnixNano":"1796268531000000000","name":"probe-event","attributes":[],"droppedAttributesCount":0}],"links":[{"traceId":"q8C976y1wtqbyD3aA9gT2A==","spanId":"zNrMW62U1Cw=","attributes":[],"droppedAttributesCount":0}],"status":{"message":"boom","code":"STATUS_CODE_ERROR"},"flags":0}]}],"schemaUrl":"1.0.0"}]}"#;
    let traces = decode_json(text).expect("proto3 JSON 必须可解");
    let s = traces[0].spans()[0];
    assert_eq!(s.unknown_field_count, 0, "camelCase 成员名漏项：{s:?}");
    assert!(s.attributes.contains_key("probe.key"));
    assert_eq!(
        s.status_code,
        Some(2),
        "枚举名 STATUS_CODE_ERROR 必须等价于 2"
    );
    assert_eq!(s.kind, poc_12_trace::otlp::SpanKind::Server);
}
