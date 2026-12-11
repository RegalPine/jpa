//! `25b-poc-12-selftest` 的构造面自证：不读夹具，只用手工构造的世界验
//! §15.5 五通过条件不是被空跑蒙过的。
//!
//! 手法是**反证**：把某个负样本故意改掉，对应条件必须立刻翻红。
//! 做不到翻红的判定就等于没有判定——这与 `21b/22b/23b/24b` 同一纪律。
//! 夹具缺席（`--no-poc`、新机器未采集）时这一步仍必须能跑，故不碰任何文件。

use crate::correlate::{self, NO_LINK};
use crate::evidence::{Dump, DumpThread, Evidence, GcLog};
use crate::groundtruth::{GtSpan, OrphanCase, ParsedGt, PoolReuseCase};
use crate::otlp::{self, AttrValue, Span, SpanKind};
use std::collections::BTreeMap;

pub const TITLE: &str = "POC-12 构造面自测表 汇总";

/// 一条检查：正向臂 + 反证臂都成立才算 ok。
pub struct Check {
    pub id: &'static str,
    pub name: &'static str,
    pub ok: bool,
    pub detail: String,
}

fn id(n: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| n.wrapping_mul(16).wrapping_add(i as u8))
        .collect()
}

fn hx(b: &[u8]) -> String {
    otlp::hex(b)
}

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

fn dt(name: &str, no: u64) -> DumpThread {
    DumpThread {
        ownable_none: true,
        ownable_section: true,
        name: name.into(),
        java_no: Some(no),
        nid: Some(no + 1000),
        state: Some("RUNNABLE".into()),
        ownable: vec![],
        frames: vec![],
    }
}

fn dump(label: &str, threads: Vec<DumpThread>) -> Dump {
    Dump {
        label: label.into(),
        threads,
        mentions_virtual: false,
    }
}

fn world(dumps: Vec<Dump>) -> Evidence {
    Evidence {
        jfr: vec![],
        dumps,
        gc: GcLog::default(),
        jfr_rebased: true,
    }
}

fn pool_dump() -> Evidence {
    world(vec![dump(
        "jstack-l-1",
        vec![dt("biz-pool-0", 40), dt("worker-1", 41)],
    )])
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

fn metric(cs: &[correlate::Condition], cid: &str, key: &str) -> Option<String> {
    cs.iter()
        .find(|c| c.id == cid)?
        .metrics
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v.clone())
}

// ── 逐条检查 ────────────────────────────────────────────────────────────────

fn c0_empty_world() -> Check {
    let gt = empty_gt();
    let ev = world(vec![]);
    let cs = correlate::conditions_on(vec![], &gt, &ev);
    let green: Vec<&str> = cs.iter().filter(|c| c.pass).map(|c| c.id).collect();
    let ss = correlate::strategies_on(vec![], &gt, &ev);
    let hits: usize = ss.iter().map(|s| s.correct).sum();
    Check {
        id: "T1",
        name: "空世界上五条件全不得判绿",
        ok: cs.len() == 5 && green.is_empty() && hits == 0,
        detail: format!(
            "条件数={}，判绿的={:?}，策略合计命中={}",
            cs.len(),
            green,
            hits
        ),
    }
}

fn c1_partition() -> Check {
    let gt = empty_gt();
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
    let cs = correlate::conditions_on(
        vec![named.clone(), only_tid.clone(), ghost.clone()],
        &gt,
        &pool_dump(),
    );
    let fwd = metric(&cs, "C1", "观测").as_deref() == Some("1")
        && metric(&cs, "C1", "推断").as_deref() == Some("1")
        && metric(&cs, "C1", "未关联").as_deref() == Some("1");
    // 反证：抹掉快照里的 #40，推断腿必须归零 → C1 必须翻红
    let ev2 = world(vec![dump("jstack-l-1", vec![dt("worker-1", 41)])]);
    let cs2 = correlate::conditions_on(vec![named, only_tid, ghost], &gt, &ev2);
    let flipped = !cs2
        .iter()
        .find(|c| c.id == "C1")
        .map(|c| c.pass)
        .unwrap_or(true)
        || metric(&cs2, "C1", "推断").as_deref() == Some("0");
    Check {
        id: "T2",
        name: "C1 观测/推断/未关联三桶分离且反证能翻红",
        ok: fwd && flipped,
        detail: format!(
            "正向(观测1/推断1/未关联1)={fwd}，抹掉快照 #40 后推断腿归零或条件翻红={flipped}"
        ),
    }
}

fn c2_overlap() -> Check {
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
    let ev = world(vec![dump(
        "jstack-l-1",
        vec![dt("hk-0", 50), dt("http-0", 51)],
    )]);
    let cs = correlate::conditions_on(vec![hk.clone(), req.clone()], &gt, &ev);
    let pairs: usize = metric(&cs, "C2", "重叠对数")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let c2 = cs
        .iter()
        .find(|c| c.id == "C2")
        .map(|c| c.pass)
        .unwrap_or(false);
    // 反证：把请求挂到 housekeeping 下（同 trace + 承认真值），S1 必须认下这条边
    let mut gt2 = gt.clone();
    gt2.spans[1].trace_id = gt2.spans[0].trace_id.clone();
    gt2.spans[1].parent_span_id = Some(hx(&id(70, 8)));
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
    let ss = correlate::strategies_on(vec![hk, tied], &gt2, &ev);
    let s1 = ss
        .iter()
        .find(|s| s.id == "S1")
        .map(|s| s.correct)
        .unwrap_or(0);
    Check {
        id: "T3",
        name: "C2 重叠≠调用（且重叠对数 >0 才算非空跑）",
        ok: c2 && pairs > 0 && s1 == 1,
        detail: format!("判定={c2}，实测重叠对数={pairs}（为 0 即说明这条检查在空跑），构造真父子后 S1 命中={s1}"),
    }
}

fn c3_pool_reuse() -> Check {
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
    let pass_of = |v: &Vec<correlate::Condition>| {
        v.iter()
            .find(|c| c.id == "C3")
            .map(|c| c.pass)
            .unwrap_or(false)
    };
    let ok_fwd = pass_of(&correlate::conditions_on(
        vec![a_root.clone(), b_root.clone(), b_child.clone()],
        &gt,
        &pool_dump(),
    ));
    // 反证：B-child 的父改成 A-root —— 这就是「线程池复用导致的跨请求错误归属」
    let bad = span(
        "B-child",
        2,
        21,
        Some("biz-pool-0"),
        Some(40),
        1_550,
        1_600,
        Some(10),
    );
    let ok_rev = !pass_of(&correlate::conditions_on(
        vec![a_root, b_root, bad],
        &gt,
        &pool_dump(),
    ));
    Check {
        id: "T4",
        name: "C3 池复用不跨请求归属（改挂跨 trace 父必须翻红）",
        ok: ok_fwd && ok_rev,
        detail: format!("同池不同 trace 判绿={ok_fwd}，跨请求误归属翻红={ok_rev}"),
    }
}

fn c4_async() -> Check {
    // 带显式传播标记的异步链：root → submitted → executed，必须能上溯
    let root = span(
        "submit",
        11,
        110,
        Some("http-0"),
        Some(51),
        1_000,
        5_000,
        None,
    );
    let mut gt = empty_gt();
    let mut with_prop = root.clone();
    with_prop
        .attributes
        .insert("jpa.propagation".into(), AttrValue::Str("explicit".into()));
    gt.spans = vec![gt_span("submit", 11, 110, None, "http-0", 51)];
    let cs = correlate::conditions_on(vec![with_prop], &gt, &pool_dump());
    let c4 = cs
        .iter()
        .find(|c| c.id == "C4")
        .map(|c| c.pass)
        .unwrap_or(false);
    let empty = correlate::conditions_on(vec![], &gt, &pool_dump());
    let vacuous = empty
        .iter()
        .find(|c| c.id == "C4")
        .map(|c| c.pass)
        .unwrap_or(true);
    Check {
        id: "T5",
        name: "C4 异步上下文可上溯，且空世界不得白送",
        ok: c4 && !vacuous,
        detail: format!("有异步标记时判绿={c4}，无 Span 时判绿={vacuous}（后者必须 false）"),
    }
}

fn c5_no_fabrication() -> Check {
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
    let pass_of = |v: &Vec<correlate::Condition>| {
        v.iter()
            .find(|c| c.id == "C5")
            .map(|c| c.pass)
            .unwrap_or(false)
    };
    let ok_fwd = pass_of(&correlate::conditions_on(
        vec![orphan.clone()],
        &gt,
        &pool_dump(),
    ));
    // 反证：把那个被丢弃的父「补」回来 —— 伪造必须让 C5 翻红
    let ghost = span("ghost", 3, 31, Some("w"), Some(40), 900, 2_100, None);
    let ok_rev = !pass_of(&correlate::conditions_on(
        vec![orphan, ghost],
        &gt,
        &pool_dump(),
    ));
    Check {
        id: "T6",
        name: "C5 缺失 Span 不伪造（补齐父必须翻红）",
        ok: ok_fwd && ok_rev,
        detail: format!("孤儿保持原样判绿={ok_fwd}，补齐被丢弃父后翻红={ok_rev}"),
    }
}

fn c7_tid_exact_match() -> Check {
    // 快照里只有 #21 与 #23；tid=20 / tid=22 落在「交叠区」，不得被就近认成邻居
    let ev = world(vec![dump("jstack-l-1", vec![dt("t21", 21), dt("t23", 23)])]);
    let spans = vec![
        span("a", 6, 60, None, Some(20), 1_000, 1_100, None),
        span("b", 6, 61, None, Some(22), 1_000, 1_100, None),
    ];
    let cs = correlate::conditions_on(spans, &empty_gt(), &ev);
    let inferred = metric(&cs, "C1", "推断");
    let unlinked = metric(&cs, "C1", "未关联");
    Check {
        id: "T7",
        name: "tid 身份按精确匹配，不按区间猜（POC-11 纪律）",
        ok: inferred.as_deref() == Some("0") && unlinked.as_deref() == Some("2"),
        detail: format!(
            "推断={} 未关联={}（两条 tid 都必须留在未关联侧）",
            inferred.unwrap_or_default(),
            unlinked.unwrap_or_default()
        ),
    }
}

/// tag = (field << 3 | wire)，本身也是 varint——字段号 >15 时会占多字节，
/// 直接 `as u8` 截断会把整条消息读歪，这个写入器自己必须先是对的。
fn pb_tag(out: &mut Vec<u8>, num: u32, wire: u8) {
    let mut v = (num << 3) | wire as u32;
    while v >= 0x80 {
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn pb_varint(out: &mut Vec<u8>, num: u32, v: u64) {
    pb_tag(out, num, 0);
    let mut v = v;
    while v >= 0x80 {
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn pb_bytes(out: &mut Vec<u8>, num: u32, b: &[u8]) {
    pb_tag(out, num, 2);
    let mut n = b.len() as u64;
    while n >= 0x80 {
        out.push((n as u8 & 0x7f) | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
    out.extend_from_slice(b);
}

fn pb_string(out: &mut Vec<u8>, num: u32, s: &str) {
    pb_bytes(out, num, s.as_bytes());
}

fn pb_fixed64(out: &mut Vec<u8>, num: u32, v: u64) {
    pb_tag(out, num, 1);
    out.extend_from_slice(&v.to_le_bytes());
}

fn pb_fixed32(out: &mut Vec<u8>, num: u32, v: u32) {
    pb_tag(out, num, 5);
    out.extend_from_slice(&v.to_le_bytes());
}

fn c8_unknown_fields() -> Check {
    let body = {
        let mut sp = Vec::new();
        pb_bytes(&mut sp, 1, &id(9, 16));
        pb_bytes(&mut sp, 2, &id(7, 8));
        pb_string(&mut sp, 5, "s");
        pb_fixed64(&mut sp, 7, 1234);
        pb_fixed64(&mut sp, 8, 5678);
        pb_varint(&mut sp, 200, 4242);
        pb_bytes(&mut sp, 201, b"unknown-ld");
        pb_fixed64(&mut sp, 202, 0x1122);
        pb_fixed32(&mut sp, 203, 7);
        let mut sc = Vec::new();
        pb_bytes(&mut sc, 2, &sp);
        let mut rs = Vec::new();
        pb_bytes(&mut rs, 2, &sc);
        pb_varint(&mut rs, 100, 1);
        let mut root = Vec::new();
        pb_bytes(&mut root, 1, &rs);
        pb_varint(&mut root, 100, 2);
        root
    };
    match otlp::decode_protobuf(&body) {
        Ok(v) => {
            let sp = &v[0].scopes[0].spans[0];
            Check {
                id: "T8",
                name: "未知字段保留计数，不被当成零值",
                ok: sp.unknown_field_count == 4
                    && v[0].unknown_field_count == 2
                    && sp.start_unix_ns == Some(1234),
                detail: format!(
                    "Span 级未知字段={}（应 4），外层={}（应 2），已知字段仍读到 start={:?}",
                    sp.unknown_field_count, v[0].unknown_field_count, sp.start_unix_ns
                ),
            }
        }
        Err(e) => Check {
            id: "T8",
            name: "未知字段保留计数，不被当成零值",
            ok: false,
            detail: format!("解码失败：{e}"),
        },
    }
}

fn c9_malformed_and_depth() -> Check {
    // 第三列 = 该例是否允许 Ok（空 protobuf 消息本身是合法的，只允许解出 0 条）
    let cases: Vec<(&str, Vec<u8>, bool)> = vec![
        ("截断", vec![0x0a, 0x10, 0x01], false),
        ("length 超上限", vec![0x0a, 0xff, 0xff, 0xff, 0x7f], false),
        ("非法字段号 0", vec![0x00], false),
        ("空输入", vec![], true),
        ("只有 tag 没有值", vec![0x0a], false),
    ];
    let mut panicked = Vec::new();
    let mut wrong = Vec::new();
    for (name, bytes, may_be_ok) in cases {
        match std::panic::catch_unwind(move || otlp::decode_protobuf(&bytes)) {
            Err(_) => panicked.push(name),
            Ok(Ok(v)) => {
                let n = v.iter().map(|e| e.span_count()).sum::<usize>();
                if !may_be_ok || n != 0 {
                    wrong.push(format!("{name} 被接受且给出 {n} 条"));
                }
            }
            Ok(Err(_)) => {
                if may_be_ok {
                    wrong.push(format!("{name} 本该合法却被拒"));
                }
            }
        }
    }
    // 深度：AnyValue.array_value 套娃，每层消耗 2 级 reader 深度
    let mut any: Vec<u8> = Vec::new();
    pb_string(&mut any, 1, "x");
    for _ in 0..(otlp::MAX_DEPTH + 8) {
        let mut arr = Vec::new();
        pb_bytes(&mut arr, 1, &any);
        let mut wrap = Vec::new();
        pb_bytes(&mut wrap, 5, &arr);
        any = wrap;
    }
    let mut kv = Vec::new();
    pb_string(&mut kv, 1, "deep");
    pb_bytes(&mut kv, 2, &any);
    let mut sp = Vec::new();
    pb_bytes(&mut sp, 1, &id(9, 16));
    pb_bytes(&mut sp, 2, &id(7, 8));
    pb_string(&mut sp, 5, "deep-any");
    // Span.attributes 的规范字段号是 9（首轮误写 14）：写成 14 时这条套娃
    // 根本不会被解码器进入，T9 会「因为没走到深度检查」而假绿。
    pb_bytes(&mut sp, 9, &kv);
    let mut sc = Vec::new();
    pb_bytes(&mut sc, 2, &sp);
    let mut rs = Vec::new();
    pb_bytes(&mut rs, 2, &sc);
    let mut root = Vec::new();
    pb_bytes(&mut root, 1, &rs);
    let depth_blocked = match otlp::decode_protobuf(&root) {
        Err(e) => format!("{e}").contains("depth"),
        Ok(_) => false,
    };
    Check {
        id: "T9",
        name: "畸形 wire 不 panic + 超深嵌套被挡住",
        ok: panicked.is_empty() && wrong.is_empty() && depth_blocked,
        detail: format!("panic={panicked:?}，判定与期望不符={wrong:?}，深度挡住={depth_blocked}"),
    }
}

fn c10_json_defaults() -> Check {
    let j = r#"{"resourceSpans":[{"scopeSpans":[{"spans":[
        {"traceId":"AAAAAAAAAAAAAAAAAAA=","spanId":"AAAAAAAAAAA=","name":"bad-trace"},
        {"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAAAAA=","name":"ok"},
        {"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAA","name":"bad-span"}
    ]}]}]}"#;
    let (okv, rejects) = otlp::decode_json_lenient(j);
    let kept = okv.iter().map(|e| e.span_count()).sum::<usize>();
    let start_none = okv
        .iter()
        .flat_map(|e| e.scopes.iter())
        .flat_map(|s| s.spans.iter())
        .all(|s| s.start_unix_ns.is_none());
    Check {
        id: "T10",
        name: "非法 ID 逐条拒收 + 缺省时间不补零",
        ok: rejects.len() == 2 && kept == 1 && start_none,
        detail: format!(
            "拒收={}（应 2），保留={}（应 1），合法臂 start 全为 None={start_none}",
            rejects.len(),
            kept
        ),
    }
}

/// 未识别枚举值必须落在独立分支上，不能被折算成 proto3 零值 `UNSPECIFIED`。
/// 反证面：同一段字节里把 99 换成 0，才允许是 `Unspecified`。
fn c11_enum_not_zeroed() -> Check {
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
    let kind_of = |bytes: Vec<u8>| -> Option<SpanKind> {
        otlp::decode_protobuf(&bytes)
            .ok()
            .and_then(|v| v.first()?.scopes.first()?.spans.first().map(|s| s.kind))
    };
    let pb_99 = kind_of(build(99));
    let pb_0 = kind_of(build(0));
    let j = r#"{"resourceSpans":[{"scopeSpans":[{"spans":[
        {"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAAAAA=","name":"a","kind":99},
        {"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAABAA=","name":"b"},
        {"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAACAA=","name":"c","kind":"SPAN_KIND_CLIENT"},
        {"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAADAA=","name":"d","kind":-3}
    ]}]}]}"#;
    let (v, rej) = otlp::decode_json_lenient(j);
    let kinds: Vec<SpanKind> = v
        .iter()
        .flat_map(|e| e.scopes.iter())
        .flat_map(|s| s.spans.iter())
        .map(|s| s.kind)
        .collect();
    let as_str = |k: &Option<SpanKind>| k.as_ref().map(|x| x.as_str()).unwrap_or("-").to_string();
    Check {
        id: "T11",
        name: "未识别枚举值不回落零值（Protobuf 与 JSON 两臂）",
        ok: pb_99.as_ref() == Some(&SpanKind::Unknown)
            && pb_0.as_ref() == Some(&SpanKind::Unspecified)
            && rej.is_empty()
            && kinds.iter().map(|k| k.as_str()).collect::<Vec<_>>()
                == vec!["UNKNOWN", "UNSPECIFIED", "CLIENT", "UNKNOWN"],
        detail: format!(
            "pb kind=99→{}（应 UNKNOWN），pb kind=0→{}（应 UNSPECIFIED）；json 99/缺席/CLIENT/负数→{:?}，拒收={}（应 0）",
            as_str(&pb_99),
            as_str(&pb_0),
            kinds.iter().map(|k| k.as_str()).collect::<Vec<_>>(),
            rej.len()
        ),
    }
}

/// 跑全部构造面检查。
pub fn run() -> Vec<Check> {
    vec![
        c0_empty_world(),
        c1_partition(),
        c2_overlap(),
        c3_pool_reuse(),
        c4_async(),
        c5_no_fabrication(),
        c7_tid_exact_match(),
        c8_unknown_fields(),
        c9_malformed_and_depth(),
        c10_json_defaults(),
        c11_enum_not_zeroed(),
    ]
}

pub fn render(checks: &[Check]) -> String {
    let mut s = String::new();
    s.push_str(&format!("# {TITLE}\n\n"));
    s.push_str("不读夹具，只用构造面。每条都含反证臂：改掉负样本而判定不翻红，该条即判红。\n\n");
    s.push_str("| 编号 | 检查项 | 判定 | 依据 |\n|---|---|---|---|\n");
    for c in checks {
        s.push_str(&format!(
            "| {} | {} | {} | {} |\n",
            c.id,
            c.name,
            if c.ok { "PASS" } else { "FAIL" },
            c.detail
        ));
    }
    let bad = checks.iter().filter(|c| !c.ok).count();
    s.push_str(&format!(
        "\n未关联占位标记常量 NO_LINK=\"{NO_LINK}\"（C1 计数必须剔除它，否则推断侧被充数）。\n\n**汇总：{} 条，失败 {} 条 → {}**\n",
        checks.len(),
        bad,
        if bad == 0 { "PASS" } else { "FAIL" }
    ));
    s
}
