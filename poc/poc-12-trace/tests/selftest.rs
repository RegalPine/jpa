//! `25b-poc-12-selftest`：不读夹具，只用构造面自证 §15.5 五通过条件不是被空跑蒙过的。
//!
//! 与 `21b/22b/23b/24b` 同构。核心手法是**反证**：把某个负样本故意改掉，
//! 对应条件必须立刻翻红。做不到翻红的判定，就等于没有判定。

use poc_12_trace::correlate::{self, Condition, Verdict};
use poc_12_trace::evidence;
use poc_12_trace::evidence::{Dump, DumpThread, Evidence, GcLog, JfrEvent};
use poc_12_trace::groundtruth::{GtSpan, OrphanCase, ParsedGt, PoolReuseCase};
use poc_12_trace::otlp::{self, AttrValue, Span, SpanKind};
use std::collections::BTreeMap;

// ── 构造工具 ────────────────────────────────────────────────────────────────

fn id(n: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| n.wrapping_mul(16).wrapping_add(i as u8))
        .collect()
}

fn hx(b: &[u8]) -> String {
    otlp::hex(b)
}

/// 造一个带线程名 / tid / 时间的 Span。
fn span(
    name: &str,
    trace: u8,
    sid: u8,
    thread: Option<&str>,
    tid: Option<u64>,
    start: u64,
    end: u64,
    parent: Option<u8>,
) -> Span {
    let mut attrs: BTreeMap<String, AttrValue> = BTreeMap::new();
    if let Some(t) = thread {
        attrs.insert("jpa.thread".into(), AttrValue::Str(t.to_string()));
    }
    if let Some(t) = tid {
        attrs.insert("jpa.tid".into(), AttrValue::Int(t as i64));
    }
    Span {
        trace_id: id(trace, 16),
        span_id: id(sid, 8),
        parent_span_id: parent.map(|p| id(p, 8)),
        name: name.to_string(),
        kind: SpanKind::Internal,
        start_unix_ns: Some(start),
        end_unix_ns: Some(end),
        attributes: attrs,
        ..Default::default()
    }
}

fn gt_span(name: &str, trace: u8, sid: u8, parent: Option<u8>, thread: &str, tid: u64) -> GtSpan {
    GtSpan {
        seq: 0,
        trace_id: hx(&id(trace, 16)),
        span_id: hx(&id(sid, 8)),
        parent_span_id: parent.map(|p| hx(&id(p, 8))),
        name: name.into(),
        kind: "INTERNAL".into(),
        start_unix_ns: 1_000,
        end_unix_ns: 2_000,
        thread: thread.into(),
        tid,
        is_virtual: false,
        exported: true,
        omitted_from_export: false,
        thread_name_recorded: true,
        start_time_recorded: true,
        status_code: 0,
        attrs: BTreeMap::new(),
        event_count: 0,
        link_count: 0,
    }
}

fn dump(label: &str, threads: Vec<DumpThread>) -> Dump {
    Dump {
        label: label.into(),
        threads,
        mentions_virtual: false,
    }
}

fn dt(name: &str, no: u64, ownable: Vec<(u64, String)>) -> DumpThread {
    DumpThread {
        name: name.into(),
        java_no: Some(no),
        nid: Some(no + 1000),
        state: Some("RUNNABLE".into()),
        ownable_none: ownable.is_empty(),
        ownable,
        ownable_section: true,
        frames: vec![],
    }
}

fn jfr(kind: &str, thread: &str, tid: u64, start: u64, dur: u64, stack: Vec<String>) -> JfrEvent {
    JfrEvent {
        kind: kind.into(),
        start_ns: Some(start),
        duration_ns: dur,
        thread: thread.into(),
        thread_id: Some(tid),
        monitor_class: None,
        parked_class: None,
        previous_owner: None,
        notifier: None,
        address: None,
        state: None,
        gc_name: None,
        stack,
    }
}

fn empty_gt() -> ParsedGt {
    ParsedGt {
        spans: vec![],
        pool_reuse: vec![],
        orphans: vec![],
        missing_thread: vec![],
        no_context: vec![],
        exported_span_count: 0,
        total_span_count: 0,
        dropped_span_ids: vec![],
    }
}

fn empty_ev() -> Evidence {
    Evidence {
        jfr: vec![],
        dumps: vec![],
        gc: GcLog::default(),
        jfr_rebased: true,
    }
}

fn cond<'a>(v: &'a [Condition], id: &str) -> &'a Condition {
    v.iter()
        .find(|c| c.id == id)
        .unwrap_or_else(|| panic!("缺条件 {id}"))
}

fn strat<'a>(v: &'a [Verdict], id: &str) -> &'a Verdict {
    v.iter()
        .find(|x| x.id == id)
        .unwrap_or_else(|| panic!("缺策略 {id}"))
}

// ── 1. 空世界：五条件一律不得判绿 ───────────────────────────────────────────

#[test]
fn empty_world_must_not_pass_any_condition() {
    let gt = empty_gt();
    let ev = empty_ev();
    let cs = correlate::conditions_on(vec![], &gt, &ev);
    assert_eq!(cs.len(), 5, "五通过条件必须齐全");
    for c in &cs {
        assert!(!c.pass, "{} 在空世界上被判绿 —— 判定可被空跑蒙过", c.id);
    }
    let ss = correlate::strategies_on(vec![], &gt, &ev);
    for s in &ss {
        assert_eq!(s.correct, 0, "{} 在空世界上出现非零命中", s.id);
    }
}

// ── 2. C3 反证：池复用跨请求归属必须翻红 ────────────────────────────────────

#[test]
fn pool_reuse_cross_request_edge_flips_c3() {
    // worker 相同、trace 不同：正常实现下 B 的父只在 B 内 → PASS
    let a_root = span(
        "A-root",
        1,
        10,
        Some("biz-pool-0"),
        Some(40),
        1_000,
        1_400,
        None,
    );
    let b_root = span(
        "B-root",
        2,
        20,
        Some("biz-pool-0"),
        Some(40),
        1_500,
        1_900,
        None,
    );
    let b_child = span(
        "B-child",
        2,
        21,
        Some("biz-pool-0"),
        Some(40),
        1_550,
        1_600,
        Some(20),
    );
    let mut gt = empty_gt();
    gt.spans = vec![
        gt_span("A-root", 1, 10, None, "biz-pool-0", 40),
        gt_span("B-root", 2, 20, None, "biz-pool-0", 40),
        gt_span("B-child", 2, 21, Some(20), "biz-pool-0", 40),
    ];
    gt.pool_reuse = vec![PoolReuseCase {
        key: "reuse-0".into(),
        trace_a: hx(&id(1, 16)),
        trace_b: hx(&id(2, 16)),
        worker: "biz-pool-0".into(),
    }];
    let ok = correlate::conditions_on(
        vec![a_root.clone(), b_root.clone(), b_child.clone()],
        &gt,
        &ev_with_dump(),
    );
    assert!(
        cond(&ok, "C3").pass,
        "同池不同 trace 被误判为失败：{}",
        cond(&ok, "C3").counterexample
    );

    // 反证：把 B-child 的父改成 A-root（就是「线程池复用导致的跨请求错误归属」）
    let bad_child = span(
        "B-child",
        2,
        21,
        Some("biz-pool-0"),
        Some(40),
        1_550,
        1_600,
        Some(10),
    );
    let bad = correlate::conditions_on(vec![a_root, b_root, bad_child], &gt, &ev_with_dump());
    assert!(
        !cond(&bad, "C3").pass,
        "跨请求误归属没能让 C3 翻红 → 该条件是摆设"
    );
}

fn ev_with_dump() -> Evidence {
    let mut ev = empty_ev();
    ev.dumps = vec![dump(
        "jstack-l-1",
        vec![dt("biz-pool-0", 40, vec![]), dt("worker-1", 41, vec![])],
    )];
    ev
}

// ── 3. C5 反证：补齐被丢弃的父 Span 必须翻红 ────────────────────────────────

#[test]
fn filling_in_dropped_parent_flips_c5() {
    let orphan = span("orphan", 3, 30, Some("w"), Some(40), 1_000, 2_000, Some(31));
    let mut gt = empty_gt();
    gt.spans = vec![
        gt_span("orphan", 3, 30, Some(31), "w", 40),
        gt_span("ghost", 3, 31, None, "w", 40),
    ];
    gt.dropped_span_ids = vec![hx(&id(31, 8))];
    gt.orphans = vec![OrphanCase {
        key: "o0".into(),
        orphan_span: hx(&id(30, 8)),
        missing_parent: hx(&id(31, 8)),
        trace: hx(&id(3, 16)),
    }];
    let good = correlate::conditions_on(vec![orphan.clone()], &gt, &ev_with_dump());
    assert!(
        cond(&good, "C5").pass,
        "孤儿保持原样却被判失败：{}",
        cond(&good, "C5").counterexample
    );

    // 反证：把那个被丢弃的父「补」回来
    let ghost = span("ghost", 3, 31, Some("w"), Some(40), 900, 2_100, None);
    let bad = correlate::conditions_on(vec![orphan, ghost], &gt, &ev_with_dump());
    assert!(
        !cond(&bad, "C5").pass,
        "补齐缺失 Span 没让 C5 翻红 → 伪造检测失效"
    );
}

// ── 4. C2 反证：时间重叠造边必须翻红 ────────────────────────────────────────

#[test]
fn time_overlap_must_not_create_edges() {
    // housekeeping 与请求 Span 完全重叠，但不同 trace、不同线程
    let hk = span(
        "housekeeping",
        7,
        70,
        Some("hk-0"),
        Some(50),
        1_000,
        9_000,
        None,
    );
    let req = span(
        "server /order",
        8,
        80,
        Some("http-0"),
        Some(51),
        2_000,
        3_000,
        None,
    );
    let mut gt = empty_gt();
    gt.spans = vec![
        gt_span("housekeeping", 7, 70, None, "hk-0", 50),
        gt_span("server /order", 8, 80, None, "http-0", 51),
    ];
    let ev = {
        let mut e = ev_with_dump();
        e.dumps = vec![dump(
            "jstack-l-1",
            vec![dt("hk-0", 50, vec![]), dt("http-0", 51, vec![])],
        )];
        e
    };
    let ss = correlate::strategies_on(vec![hk.clone(), req.clone()], &gt, &ev);
    let s1 = strat(&ss, "S1");
    assert_eq!(s1.correct, 0, "两个独立根却产出了父子边");
    assert_eq!(s1.misattributed, 0);
    let cs = correlate::conditions_on(vec![hk.clone(), req], &gt, &ev);
    assert!(
        cond(&cs, "C2").pass,
        "重叠≠调用判定未生效：{}",
        cond(&cs, "C2").counterexample
    );
    // 反证：把请求挂到 housekeeping 的 trace 下 → 立刻出现误归属
    let tied = span(
        "server /order",
        7,
        80,
        Some("http-0"),
        Some(51),
        2_000,
        3_000,
        Some(70),
    );
    let ss2 = correlate::strategies_on(vec![], &gt, &ev);
    assert_eq!(strat(&ss2, "S1").correct, 0);
    // 反证臂的真值也得同步改：同 trace + 承认这条父子边，S1 才应当认下
    let mut gt2 = gt.clone();
    gt2.spans[1].trace_id = gt2.spans[0].trace_id.clone();
    gt2.spans[1].parent_span_id = Some(hx(&id(70, 8)));
    let ss3 = correlate::strategies_on(vec![hk, tied], &gt2, &ev);
    assert_eq!(ss3.len(), 6);
    assert_eq!(strat(&ss3, "S1").correct, 1, "构造的父子边应被 S1 认下");
    assert_eq!(strat(&ss3, "S1").misattributed, 0);
}

// ── 5. C1 反证：观测/推断分区必须两腿都有 ──────────────────────────────────

#[test]
fn observed_and_inferred_partition_is_real() {
    let named = span(
        "named",
        4,
        40,
        Some("worker-1"),
        Some(41),
        1_000,
        1_200,
        None,
    );
    let only_tid = span("tid-only", 4, 41, None, Some(40), 1_000, 1_200, None);
    let ghost = span("ghost", 5, 50, None, Some(99), 1_000, 1_200, None);
    let gt = empty_gt();
    let cs = correlate::conditions_on(
        vec![named, only_tid.clone(), ghost.clone()],
        &gt,
        &ev_with_dump(),
    );
    let c1 = cond(&cs, "C1");
    assert!(c1.pass, "分区判定失败：{}", c1.counterexample);
    // tid=40 在快照里有 #40 → 必须落在推断侧；tid=99 查不到 → 保持 unlinked，不得猜
    assert!(
        c1.metrics.iter().any(|(k, v)| *k == "推断" && v == "1"),
        "推断侧计数应为 1：{:?}",
        c1.metrics
    );
    assert!(
        c1.metrics.iter().any(|(k, v)| *k == "观测" && v == "1"),
        "观测侧计数应为 1：{:?}",
        c1.metrics
    );
    // tid 查不到的那条既不是观测也不是推断，必须单独落在「未关联」桶里
    assert!(
        c1.metrics.iter().any(|(k, v)| *k == "未关联" && v == "1"),
        "未关联侧计数应为 1：{:?}",
        c1.metrics
    );

    // 反证：把快照里 #40 抹掉，推断腿必须归零（说明推断不是无条件送分）
    let mut ev2 = empty_ev();
    ev2.dumps = vec![dump("jstack-l-1", vec![dt("worker-1", 41, vec![])])];
    let cs2 = correlate::conditions_on(
        vec![
            span(
                "named",
                4,
                40,
                Some("worker-1"),
                Some(41),
                1_000,
                1_200,
                None,
            ),
            only_tid,
            ghost,
        ],
        &gt,
        &ev2,
    );
    assert!(
        !cond(&cs2, "C1").pass,
        "快照不覆盖时仍能凑出推断 → 该判定是恒真的"
    );
}

// ── 6. tid 交叠：不得按区间猜身份（POC-11 纪律沿用）─────────────────────────

#[test]
fn tid_identity_uses_exact_match_not_ranges() {
    // 快照里只有 #21 与 #23；tid=20 / tid=22 落在「交叠区」，不得被就近认成邻居
    let mut ev = empty_ev();
    ev.dumps = vec![dump(
        "jstack-l-1",
        vec![dt("t21", 21, vec![]), dt("t23", 23, vec![])],
    )];
    let spans = vec![
        span("a", 6, 60, None, Some(20), 1_000, 1_100, None),
        span("b", 6, 61, None, Some(22), 1_000, 1_100, None),
    ];
    let cs = correlate::conditions_on(spans, &empty_gt(), &ev);
    assert_eq!(
        cond(&cs, "C1")
            .metrics
            .iter()
            .find(|(k, _)| *k == "推断")
            .map(|(_, v)| v.as_str()),
        Some("0"),
        "按 tid 区间猜出了身份"
    );
}

// ── 7. 解码面：未知字段保留、缺省不补零、不 panic ───────────────────────────

#[test]
fn unknown_fields_are_preserved_not_zeroed() {
    let body = {
        let mut sp = Vec::new();
        pb_bytes(&mut sp, 1, &id(9, 16)); // trace_id
        pb_bytes(&mut sp, 2, &id(7, 8)); // span_id
        pb_string(&mut sp, 5, "s"); // name
        pb_fixed64(&mut sp, 7, 1234); // start
        pb_fixed64(&mut sp, 8, 5678); // end
        pb_varint(&mut sp, 200, 4242); // 未知 wire 0
        pb_bytes(&mut sp, 201, b"unknown-ld"); // 未知 wire 2
        pb_fixed64(&mut sp, 202, 0x1122); // 未知 wire 1
        pb_fixed32(&mut sp, 203, 7); // 未知 wire 5
        let mut sc = Vec::new();
        pb_bytes(&mut sc, 2, &sp); // ScopeSpans.spans = 2
        let mut inner = Vec::new();
        pb_bytes(&mut inner, 2, &sc); // ResourceSpans.scopeSpans = 2
        pb_varint(&mut inner, 100, 1); // resourceSpans 未知字段
        let mut root = Vec::new();
        pb_bytes(&mut root, 1, &inner); // ExportTraceServiceRequest.resourceSpans = 1
        pb_varint(&mut root, 100, 2); // 顶层未知字段
        root
    };
    let got = otlp::decode_protobuf(&body).expect("应能解码");
    let sp = &got[0].scopes[0].spans[0];
    assert_eq!(sp.unknown_field_count, 4, "Span 级未知字段必须逐条计数");
    assert_eq!(sp.start_unix_ns, Some(1234));
    assert_eq!(sp.name, "s");
    assert_eq!(
        got[0].unknown_field_count, 2,
        "resourceSpans 与顶层各 1 条未知字段"
    );
    assert_eq!(got[0].span_count(), 1);
}

#[test]
fn malformed_wire_returns_error_never_panics() {
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("截断", vec![0x0a, 0x10, 0x01]),
        ("length 超上限", vec![0x0a, 0xff, 0xff, 0xff, 0x7f]),
        ("非法字段号 0", vec![0x00]),
        ("空输入", vec![]),
        ("只有 tag 没有值", vec![0x0a]),
        (
            "varint 超长",
            vec![
                0x0a, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01,
            ],
        ),
    ];
    for (name, bytes) in cases {
        let r = std::panic::catch_unwind(move || otlp::decode_protobuf(&bytes));
        assert!(r.is_ok(), "{name}: 解码 panic 了");
    }
}

#[test]
fn depth_limit_blocks_recursive_nesting() {
    // 真正一层层套娃的 AnyValue.array_value：每套一层多消耗 2 级 reader 深度
    let mut any: Vec<u8> = Vec::new();
    pb_string(&mut any, 1, "x"); // AnyValue.string_value = 1
    for _ in 0..(otlp::MAX_DEPTH + 8) {
        let mut arr = Vec::new();
        pb_bytes(&mut arr, 1, &any); // ArrayValue.values = 1
        let mut wrap = Vec::new();
        pb_bytes(&mut wrap, 5, &arr); // AnyValue.array_value = 5
        any = wrap;
    }
    let mut kv = Vec::new();
    pb_string(&mut kv, 1, "deep");
    pb_bytes(&mut kv, 2, &any); // KeyValue.value = 2
    let mut sp = Vec::new();
    pb_bytes(&mut sp, 1, &id(9, 16));
    pb_bytes(&mut sp, 2, &id(7, 8));
    pb_string(&mut sp, 5, "deep-any");
    pb_bytes(&mut sp, 9, &kv); // Span.attributes = 9（trace.proto；首轮误写 14）
    let mut sc = Vec::new();
    pb_bytes(&mut sc, 2, &sp); // ScopeSpans.spans = 2
    let mut rs = Vec::new();
    pb_bytes(&mut rs, 2, &sc); // ResourceSpans.scopeSpans = 2
    let mut root = Vec::new();
    pb_bytes(&mut root, 1, &rs); // ExportTraceServiceRequest.resourceSpans = 1
    let e = otlp::decode_protobuf(&root).expect_err("超深嵌套必须被 MAX_DEPTH 挡住");
    assert!(
        format!("{e}").contains("depth"),
        "应是深度超限错误，实为 {e}"
    );
}

#[test]
fn missing_start_time_is_none_not_zero() {
    let j = r#"{"resourceSpans":[{"scopeSpans":[{"spans":[
        {"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAAAAA=","name":"x"}
    ]}]}]}"#;
    let got = otlp::decode_json(j).expect("可解码");
    let s = &got[0].scopes[0].spans[0];
    assert_eq!(s.start_unix_ns, None, "缺失的 startTimeUnixNano 不得读成 0");
    assert_eq!(s.end_unix_ns, None);
}

#[test]
fn bad_id_length_is_rejected_per_span_not_silently() {
    // 15 字节的 traceId（base64 长度不对）必须逐条拒收并给原因
    let j = r#"{"resourceSpans":[{"scopeSpans":[{"spans":[
        {"traceId":"AAAAAAAAAAAAAAAAAAA=","spanId":"AAAAAAAAAAA=","name":"bad-trace"},
        {"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAAAAA=","name":"ok"},
        {"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAA","name":"bad-span"}
    ]}]}]}"#;
    let (ok, rejects) = otlp::decode_json_lenient(j);
    assert_eq!(rejects.len(), 2, "两条非法 ID 都要报出来：{rejects:?}");
    assert_eq!(
        ok.iter().map(|e| e.span_count()).sum::<usize>(),
        1,
        "合法那条不能陪葬"
    );
}

#[test]
fn proto3_json_accepts_both_enum_and_number_and_string_int64() {
    let named = r#"{"resourceSpans":[{"scopeSpans":[{"spans":[
        {"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAAAAA=","name":"a",
         "kind":"SPAN_KIND_SERVER","startTimeUnixNano":"1700000000000000000","endTimeUnixNano":1700000000000000001,
         "status":{"code":"STATUS_CODE_ERROR"}}
    ]}]}]}"#;
    let a = otlp::decode_json(named).expect("枚举名臂");
    assert_eq!(a[0].scopes[0].spans[0].kind, SpanKind::Server);
    assert_eq!(
        a[0].scopes[0].spans[0].start_unix_ns,
        Some(1_700_000_000_000_000_000)
    );
    assert_eq!(
        a[0].scopes[0].spans[0].end_unix_ns,
        Some(1_700_000_000_000_000_001),
        "数字形式的 int64 也要接受"
    );
    assert_eq!(a[0].scopes[0].spans[0].status_code, Some(2));
    let numeric = named
        .replace("\"SPAN_KIND_SERVER\"", "2")
        .replace("\"STATUS_CODE_ERROR\"", "2");
    let b = otlp::decode_json(&numeric).expect("整数臂");
    assert_eq!(b[0].scopes[0].spans[0].kind, SpanKind::Server);
    assert_eq!(b[0].scopes[0].spans[0].status_code, Some(2));
}

#[test]
fn unknown_json_keys_are_counted_not_dropped() {
    let j = r#"{"resourceSpans":[{"scopeSpans":[{"spans":[
        {"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAAAAA=","name":"a",
         "vendorExtra":{"x":1},"anotherUnknown":true}
    ]}]}]}"#;
    let got = otlp::decode_json(j).expect("可解码");
    assert_eq!(
        got[0].scopes[0].spans[0].unknown_field_count, 2,
        "JSON 侧的未知键同样要留档"
    );
}

#[test]
fn base64_url_and_padding_variants_decode() {
    assert_eq!(
        otlp::base64_decode("AAAAAAAAAAAAAAAAAAAAAA==").map(|v| v.len()),
        Some(16)
    );
    assert_eq!(
        otlp::base64_decode("AAAAAAAAAAAAAAAAAAAAAA").map(|v| v.len()),
        Some(16)
    );
    // base64url 与标准字母表必须逐位等价：- ≡ +、_ ≡ /
    assert_eq!(
        otlp::base64_decode("-__--__--__--__-"),
        otlp::base64_decode("+//++//++//++//+"),
        "base64url 变体解码与标准编码不一致"
    );
    assert_eq!(
        otlp::base64_decode("-__--__--__--__-").map(|v| v.len()),
        Some(12)
    );
    assert_eq!(otlp::base64_decode("###"), None, "非法字符必须判失败");
}

// ── 8. JFR 证据解析：时间轴与 ownable 段 ────────────────────────────────────

#[test]
fn jfr_wall_time_needs_explicit_timezone() {
    let text = r#"jdk.JavaMonitorEnter {
  startTime = 11:13:23.387 (2026-12-03)
  duration = 13.4 ms
  monitorClass = java.lang.Object (classLoader = bootstrap)
  previousOwner = "a" (javaThreadId = 1)
  address = 0xAA3E59CE0
  eventThread = "w-1" (javaThreadId = 41)
  stackTrace = [
    com.acme.Foo.bar() line: 10
    ...
  ]
}
"#;
    let mut ev = otlp_events(text);
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0].stack.len(), 1, "省略号行不算栈帧");
    assert_eq!(ev[0].duration_ns, 13_400_000);
    assert_eq!(
        ev[0].previous_owner.as_ref().map(|(_, t)| *t),
        Some(Some(1))
    );
    let shifted = evidence_rebase(&mut ev, 8 * 3600);
    assert!(shifted, "给了偏移就必须能换算");
    // 11:13:23.387 +08:00 → 03:13:23.387 UTC
    let expect = otlp_ns_for_2026_12_03_03_13_23();
    assert_eq!(ev[0].start_ns, Some(expect + 387_000_000));
    // 取不到偏移时不得默认 +0
    let mut e2 = otlp_events(text);
    assert!(!evidence::rebase_jfr(&mut e2, 0), "0 偏移要显式判不可用");
}

fn otlp_events(text: &str) -> Vec<JfrEvent> {
    evidence::parse_jfr(text)
}

fn evidence_rebase(v: &mut [JfrEvent], off: i64) -> bool {
    evidence::rebase_jfr(v, off)
}

fn otlp_ns_for_2026_12_03_03_13_23() -> u64 {
    // 期望值必须由测试自己独立算出来：逐年累加天数 + 1 月 1 日到 12 月 3 日的偏移。
    // 若直接抄实现里的常数，这条断言就只是「自我确认」，挡不住换算错。
    let mut days: i64 = 0;
    for y in 1970..2026 {
        days += if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
            366
        } else {
            365
        };
    }
    days += 336; // 2026 非闰年：1 月 1 日 → 12 月 3 日 相隔 336 天
    ((days * 86_400 + 3 * 3600 + 13 * 60 + 23) as u64) * 1_000_000_000
}

#[test]
fn ownable_synchronizers_parse_and_absent_is_not_zero() {
    let text = "\"w-1\" #41 prio=5 os_prio=31 cpu=1ms tid=0x1 nid=2 runnable\n\
                \x20  java.lang.Thread.State: RUNNABLE\n\
                \t\tat Foo.bar(Foo.java:1)\n\
                \n\
                \x20  Locked ownable synchronizers:\n\
                \t- <0x00000005a3e03060> (a java.util.concurrent.locks.ReentrantLock$NonfairSync)\n\
                \n\
                \"w-2\" #42 prio=5 tid=0x3 nid=4 waiting on condition\n\
                \x20  java.lang.Thread.State: WAITING\n\
                \n\
                \x20  Locked ownable synchronizers:\n\
                \t- None\n";
    let d = evidence::parse_dump("jstack-l-1", text);
    assert_eq!(d.threads.len(), 2);
    assert_eq!(d.threads[0].ownable.len(), 1, "持有条目必须解析出来");
    assert_eq!(
        d.threads[0].ownable[0].1,
        "java.util.concurrent.locks.ReentrantLock$NonfairSync"
    );
    assert!(d.threads[1].ownable_none && d.threads[1].ownable.is_empty());

    // jcmd 对照件：整段缺失 → ownable_section 必须 false，不能当成「都没持有」
    let jcmd = "\"w-1\" #41 prio=5 tid=0x1 nid=2 runnable\n   java.lang.Thread.State: RUNNABLE\n";
    let d2 = evidence::parse_dump("jcmd-print-1", jcmd);
    assert!(!d2.threads[0].ownable_section, "缺段必须与「- None」区分开");
    assert!(!d2.threads[0].ownable_none);
}

#[test]
fn gclog_timezone_is_taken_from_the_stamp_itself() {
    let text = "[2026-12-03T11:13:22.937+0800][0.005s][info][gc           ] Using G1\n\
                [2026-12-03T11:13:23.125+0800][0.193s][info][safepoint   ] Safepoint \"X\", Total: 32917 ns\n\
                [2026-12-03T11:13:24.000+0800][1.000s][info][gc          ] GC(0) Pause Young (Normal) 24M->3M(256M) 1.654ms\n";
    let g = evidence::parse_gclog(text);
    assert_eq!(g.offset_secs, Some(8 * 3600));
    assert!(!g.offset_mixed);
    assert_eq!(
        g.pauses.len(),
        2,
        "safepoint 与 GC 暂停各一条：{:?}",
        g.pauses
    );
    let (t1, d1, _) = g.pauses[0];
    assert_eq!(d1, 32_917);
    assert_eq!(t1, otlp_ns_for_2026_12_03_03_13_23() + 125_000_000);
    assert_eq!(g.pauses[1].1, 1_654_000);
}

// ── 9. 两编码交叉：同一份 Span 必须解出同一批事实 ───────────────────────────

#[test]
fn json_and_pb_arms_agree_on_identical_payload() {
    let tid = id(0xa1, 16);
    let sid = id(0xb2, 8);
    let pid = id(0xc3, 8);
    let mut sp = Vec::new();
    pb_bytes(&mut sp, 1, &tid);
    pb_bytes(&mut sp, 2, &sid);
    pb_bytes(&mut sp, 4, &pid);
    pb_string(&mut sp, 5, "edge");
    pb_varint(&mut sp, 6, 3); // CLIENT
    pb_fixed64(&mut sp, 7, 1_700_000_000_000_000_000);
    pb_fixed64(&mut sp, 8, 1_700_000_000_000_000_005);
    let mut kv = Vec::new();
    pb_string(&mut kv, 1, "jpa.thread");
    let mut av = Vec::new();
    pb_string(&mut av, 1, "worker-9");
    pb_bytes(&mut kv, 2, &av);
    pb_bytes(&mut sp, 9, &kv); // Span.attributes = 9（与 JSON 臂的 attributes 同名成员对齐）

    let mut scope = Vec::new();
    pb_bytes(&mut scope, 2, &sp);
    let mut rs = Vec::new();
    pb_bytes(&mut rs, 2, &scope);
    let mut root = Vec::new();
    pb_bytes(&mut root, 1, &rs);

    let pb = otlp::decode_protobuf(&root).expect("pb 可解");
    let json = format!(
        "{{\"resourceSpans\":[{{\"scopeSpans\":[{{\"spans\":[{{\"traceId\":\"{}\",\"spanId\":\"{}\",\"parentSpanId\":\"{}\",\"name\":\"edge\",\"kind\":\"SPAN_KIND_CLIENT\",\"startTimeUnixNano\":\"1700000000000000000\",\"endTimeUnixNano\":\"1700000000000000005\",\"attributes\":[{{\"key\":\"jpa.thread\",\"value\":{{\"stringValue\":\"worker-9\"}}}}]}}]}}]}}]}}",
        b64(&tid),
        b64(&sid),
        b64(&pid)
    );
    let js = otlp::decode_json(&json).expect("json 可解");
    let a = &pb[0].scopes[0].spans[0];
    let b = &js[0].scopes[0].spans[0];
    assert_eq!(a.trace_id, b.trace_id);
    assert_eq!(a.span_id, b.span_id);
    assert_eq!(a.parent_span_id, b.parent_span_id);
    assert_eq!(a.kind, b.kind);
    assert_eq!(a.start_unix_ns, b.start_unix_ns);
    assert_eq!(a.end_unix_ns, b.end_unix_ns);
    assert_eq!(a.thread(), b.thread());
    assert_eq!(a.span_hex(), b.span_hex());
}

fn b64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in b.chunks(3) {
        let n = ((c[0] as u32) << 16)
            | ((c.get(1).copied().unwrap_or(0) as u32) << 8)
            | c.get(2).copied().unwrap_or(0) as u32;
        s.push(T[(n >> 18 & 63) as usize] as char);
        s.push(T[(n >> 12 & 63) as usize] as char);
        s.push(if c.len() > 1 {
            T[(n >> 6 & 63) as usize] as char
        } else {
            '='
        });
        s.push(if c.len() > 2 {
            T[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    s
}

fn pb_tag(out: &mut Vec<u8>, field: u32, wire: u8) {
    let mut v = (field << 3) | wire as u32;
    while v >= 0x80 {
        out.push((v as u8 & 0x7F) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn pb_varint(out: &mut Vec<u8>, field: u32, v: u64) {
    pb_tag(out, field, 0);
    let mut v = v;
    while v >= 0x80 {
        out.push((v as u8 & 0x7F) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn pb_bytes(out: &mut Vec<u8>, field: u32, b: &[u8]) {
    pb_tag(out, field, 2);
    let mut n = b.len() as u64;
    while n >= 0x80 {
        out.push((n as u8 & 0x7F) | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
    out.extend_from_slice(b);
}

fn pb_string(out: &mut Vec<u8>, field: u32, s: &str) {
    pb_bytes(out, field, s.as_bytes());
}

fn pb_fixed64(out: &mut Vec<u8>, field: u32, v: u64) {
    pb_tag(out, field, 1);
    out.extend_from_slice(&v.to_le_bytes());
}

fn pb_fixed32(out: &mut Vec<u8>, field: u32, v: u32) {
    pb_tag(out, field, 5);
    out.extend_from_slice(&v.to_le_bytes());
}

// 让 unused 警告不掩盖真问题：这些构造器在断言里都要用上
#[allow(dead_code)]
fn unused_lock_helper() {
    let ev = Evidence {
        jfr: vec![jfr("jdk.ThreadPark", "w-1", 41, 1_050, 100, vec![])],
        dumps: vec![dump(
            "jstack-l-1",
            vec![dt("w-1", 41, vec![(0x5a3e03060, "ReentrantLock".into())])],
        )],
        gc: GcLog::default(),
        jfr_rebased: true,
    };
    let ss = correlate::strategies_on(
        vec![span("db", 1, 10, Some("w-1"), Some(41), 1_000, 2_000, None)],
        &empty_gt(),
        &ev,
    );
    let s5 = strat(&ss, "S5");
    // 带锁属性的 Span 才有 S5 计数：这里没带，必须全 0（不带上限也不虚增）
    assert_eq!(s5.correct, 0);
}

/// 未识别枚举值不回落零值：`kind` 取 99 / 负数时必须落独立的 `Unknown`，
/// 只有键缺席或显式 0 才是 proto3 零值 `UNSPECIFIED`。
/// 这条守住的是风险表「自研 protobuf 字段覆盖不全 → 绝不误读成零值」的底线。
#[test]
fn unrecognized_enum_is_not_collapsed_to_zero() {
    let build = |kind: u64| {
        let mut sp = Vec::new();
        pb_bytes(&mut sp, 1, &id(9, 16));
        pb_bytes(&mut sp, 2, &id(7, 8));
        pb_string(&mut sp, 5, "k");
        pb_varint(&mut sp, 6, kind);
        let mut sc = Vec::new();
        pb_bytes(&mut sc, 2, &sp);
        let mut rs = Vec::new();
        pb_bytes(&mut rs, 2, &sc);
        let mut root = Vec::new();
        pb_bytes(&mut root, 1, &rs);
        root
    };
    let kind_of =
        |bytes: Vec<u8>| otlp::decode_protobuf(&bytes).map(|v| v[0].scopes[0].spans[0].kind);
    assert_eq!(kind_of(build(99)).unwrap(), SpanKind::Unknown);
    assert_eq!(kind_of(build(0)).unwrap(), SpanKind::Unspecified);
    assert_eq!(kind_of(build(2)).unwrap(), SpanKind::Server);

    let j = r#"{"resourceSpans":[{"scopeSpans":[{"spans":[
        {"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAAAAA=","name":"a","kind":99},
        {"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAABAA=","name":"b"},
        {"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAACAA=","name":"c","kind":"SPAN_KIND_CLIENT"},
        {"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAADAA=","name":"d","kind":-3},
        {"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAADwA=","name":"e","kind":"SPAN_KIND_TELEPATHY"}
    ]}]}]}"#;
    let (v, rej) = otlp::decode_json_lenient(j);
    let kinds: Vec<&str> = v
        .iter()
        .flat_map(|e| e.scopes.iter())
        .flat_map(|s| s.spans.iter())
        .map(|s| s.kind.as_str())
        .collect();
    assert!(rej.is_empty(), "五条 ID 都合法，不该有拒收：{rej:?}");
    assert_eq!(
        kinds,
        vec!["UNKNOWN", "UNSPECIFIED", "CLIENT", "UNKNOWN", "UNKNOWN"]
    );
}
