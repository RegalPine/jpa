//! GD-P20 回归护栏（P6 计划 §Stage 3「tests/gd_p20_regression.rs」条）。
//!
//! ## 这份文件唯一要证明的事
//!
//! GD-P20 是 POC-06 时期的 hand-crafted 合成件（`quality = RAW`，P6 计划明写
//! 「既有 GD-P20 保持 RAW 不动，继续只作统一事件模型承载验证，不升级为 Golden」）。
//! 它的价值全在**五项刻意负样本断言**上（见
//! `tests/fixtures/trace/GD-P20-synthetic-otlp-spans.meta.yaml` 的 `expected:`）：
//!
//! ```text
//! span_count == 8
//! orphan_parent_span_count == 1
//! span_without_thread_name_count == 1
//! resource_has_jvm_instance_id == false
//! explicit_link_count == 1
//! ```
//!
//! Stage 3 接入了四臂真件（GD-P25~GD-P29），改动集中在标识解法、字段号表与归一
//! 计数三处——**最容易顺带坏掉的就是这批合成件的口径**。所以本文件把上面五条
//! 逐字钉住，外加三条承载面事实（一条 Span 一条记录、hex 风格独立计数、孤儿父
//! 不被补齐）。任何一条为凑真件而被放宽，这里立刻判红。
//!
//! ## 与 `real_dump.rs` 的分工
//!
//! 那边的承重项是跨编码一致性（集合摘要 + 属性语义锚点）；这边是**既有契约不破**。
//! 两边都用 `census()` 而不是自己重算判据——判据只允许实现一遍（§3 原则 3）。
//!
//! ## 明确不断言的一条
//!
//! `unresolvable_thread_name_count == 1` **不在本文件**：它的真值取决于第二个夹具
//! （GD-003 线程 dump 里查不到那个线程名），属跨来源事实，已按 Stage 0.5 的裁定移到
//! sidecar 的 `expected_cross_source:` 块，由 Stage 4 的 `analysis-thread` 跨来源测试
//! 消费。在单文件里给它编一个近似定义，正是 R-23 / PD-24 禁止的假验证。

use std::fs;
use std::io::Cursor;
use std::path::Path;

use jpa_parser_core::{sha256_hex, MemorySink, ParseOptions, ParsedPayload, Parser, ParserInput};
use jpa_parser_otel::messages::IdStyle;
use jpa_parser_otel::normalizer::Normalized;
use jpa_parser_otel::{OtelParser, OTLP_PARSER_ID};

/// GD-P20 的 spanId 三元组摘要（`otlp-census.py` 实测，写在
/// `tests/golden/trace/GD-P27-negative-and-GD-P20-synthetic.yaml` 的邻居表里）。
const GD_P20_SET_DIGEST: &str = "ed178a04b14aa965";

/// GD-P25 主件的摘要——本文件要用它证明「两批内容没有混为一谈」。
const MAIN_SET_DIGEST: &str = "4cad6d4a85118f4a";

fn fixture() -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/trace/GD-P20-synthetic-otlp-spans.json");
    fs::read(&path).unwrap_or_else(|error| panic!("GD-P20 夹具缺失 {}：{error}", path.display()))
}

fn normalize() -> Normalized {
    OtelParser::new()
        .census(&fixture(), "GD-P20")
        .expect("GD-P20 必须能归一")
}

/// 逐条三元组摘要，公式同 `real_dump.rs`（与 `otlp-census.py` 对齐）。
fn set_digest(out: &Normalized) -> String {
    let mut triples: Vec<String> = out
        .records
        .iter()
        .filter_map(|record| {
            let ParsedPayload::TraceSpan(span) = &record.payload else {
                return None;
            };
            Some(format!(
                "{}/{}/{}",
                span.trace_id,
                span.span_id,
                span.parent_span_id.clone().unwrap_or_default()
            ))
        })
        .collect();
    triples.sort();
    sha256_hex(triples.join("\n").as_bytes())[..16].to_string()
}

/// sidecar `expected:` 的第一条：`span_count == 8`。
#[test]
fn gd_p20_still_yields_exactly_eight_spans() {
    let out = normalize();
    assert_eq!(out.spans_emitted, 8, "span_count == 8");
    assert_eq!(
        out.records.len(),
        8,
        "record_count == 8（一条 Span 一条记录）"
    );
    assert_eq!(out.resource_spans, 1, "单 resourceSpans");
    assert_eq!(out.scope_spans, 1, "单 scopeSpans");
    assert_eq!(out.rejected.len(), 0, "合成件的标识都合法，不该有拒收");
    assert_eq!(out.trace_ids, 2, "两个 traceId（6 + 2 条）");
    assert_eq!(out.unique_span_ids, 8, "八个唯一 spanId");
    assert_eq!(out.duplicate_span_ids, 0);
}

/// sidecar `expected:` 的第二条：`orphan_parent_span_count == 1`
/// （`a1b2c3d4e5f60005` 的 `parentSpanId = ffffffffffffffff` 不存在）。
#[test]
fn gd_p20_keeps_the_single_orphan_parent_unfilled() {
    let out = normalize();
    assert_eq!(out.orphan_parent_spans, 1, "orphan_parent_span_count == 1");
    assert_eq!(out.self_parent_spans, 0);
    assert_eq!(
        out.root_spans, 2,
        "root_span_count == 2：只有无父字段的才是根"
    );
    // 孤儿必须原样带着那个查无此人的父 id，既不补齐也不改成根
    let orphan = out
        .records
        .iter()
        .filter_map(|record| {
            let ParsedPayload::TraceSpan(span) = &record.payload else {
                return None;
            };
            span.parent_span_id
                .as_deref()
                .map(|parent| (span.span_id.clone(), parent.to_string()))
        })
        .find(|(_, parent)| {
            !out.records.iter().any(|record| {
                matches!(&record.payload,
                ParsedPayload::TraceSpan(other) if other.span_id == *parent)
            })
        })
        .expect("必须存在一条父 id 在本批查不到的记录");
    assert_eq!(
        orphan,
        (
            "a1b2c3d4e5f60005".to_string(),
            "ffffffffffffffff".to_string()
        ),
        "GD-P20 的孤儿是刻意构造的那一条，换 id 说明标识解法被动过"
    );
}

/// sidecar `expected:` 的第三条：`span_without_thread_name_count == 1`
/// （`a1b2c3d4e5f60006` 无 `thread.name` → `subject = None`）。
#[test]
fn gd_p20_still_leaves_one_span_without_a_thread_name() {
    let out = normalize();
    assert_eq!(
        out.spans_without_thread_name, 1,
        "span_without_thread_name_count == 1"
    );
    // 该件所有 Span 都没有 thread.id 属性（`jpa.tid` / `thread.id` 皆无），
    // 这一条与「缺名字」是两回事——合并计数会让 Stage 5 的 tid 反查路径失去输入。
    assert_eq!(
        out.spans_without_thread_id, 8,
        "span_without_thread_id_count == 8"
    );
}

/// sidecar `expected:` 的第四条：`resource_has_jvm_instance_id == false`。
///
/// 接真件时最容易「顺手」改的一条：真件 GD-P25~GD-P29 也全部不含
/// `jvm.instance.id`，若为了实例关联把 Resource 的 `service.instance.id` 或
/// `service.name` 拿来顶替，这一条与本条同时失真（Stage 5 的跨域关联会凭空多出
/// 一条根本不存在的身份）。
#[test]
fn gd_p20_still_has_no_jvm_instance_identity() {
    let out = normalize();
    assert!(
        !out.resource_has_jvm_instance_id(),
        "resource_has_jvm_instance_id == false：对不上就保持 None，不得硬凑"
    );
    assert_eq!(out.instances.len(), 1, "每个 Resource 一个候选");
    assert!(out.instances[0].jvm_instance_id.is_none());
    assert!(
        out.issues
            .iter()
            .any(|issue| issue.code == jpa_parser_otel::otlp_issue::NO_JVM_INSTANCE),
        "没对上身份必须出声，不能只留一个 None"
    );
}

/// sidecar `expected:` 的第五条：`explicit_link_count == 1`
/// （`b1b2b3b4b5b6b7b1 → a1b2c3d4e5f60003` 的 OTLP `links[]`）。
#[test]
fn gd_p20_still_carries_exactly_one_explicit_link() {
    let out = normalize();
    assert_eq!(
        out.span_links, 1,
        "explicit_link_count == span_link_count == 1"
    );
    assert_eq!(out.span_events, 0, "span_event_count == 0");
    assert_eq!(out.status_error_spans, 1, "status_error_span_count == 1");
    // Link 不得被转换成父子（§6.8）：唯一那条有 link 的 Span 仍是根或有自己的父
    let linked = out
        .records
        .iter()
        .filter(|record| {
            let ParsedPayload::TraceSpan(span) = &record.payload else {
                return false;
            };
            span.fields
                .iter()
                .any(|(name, value)| name == "jpa.otlp.link_count" && value == "1")
        })
        .collect::<Vec<_>>();
    assert_eq!(linked.len(), 1, "带显式链接的 Span 只有一条");
    let ParsedPayload::TraceSpan(span) = &linked[0].payload else {
        panic!("载荷类型");
    };
    assert_ne!(
        span.parent_span_id.as_deref(),
        Some("a1b2c3d4e5f60003"),
        "OTLP links[] 被当成了父子关系（§6.8 禁令）"
    );
}

/// 标识风格必须**分开计**：GD-P20 是 hex，四臂真件是 base64 / bytes。
///
/// 把 hex 当 base64 猜解会得到长度不符的字节（`messages::IdStyle` 的头注），
/// 症状是「合成件解出 0 条」或「真件解出乱码 id」——两者共用一个计数器就都看不出来。
#[test]
fn gd_p20_hex_style_is_counted_apart_from_the_real_fixtures() {
    let out = normalize();
    assert_eq!(
        out.id_style_count(IdStyle::Hex),
        8,
        "id_style.hex == 8（与真件的 base64 180 / bytes 180 对照）"
    );
    assert_eq!(out.id_style_count(IdStyle::Base64), 0, "跨风格不得顶替计数");
    assert_eq!(out.id_style_count(IdStyle::Bytes), 0);
    assert_eq!(out.id_style_count(IdStyle::Invalid), 0);
    assert_eq!(
        set_digest(&out),
        GD_P20_SET_DIGEST,
        "GD-P20 的三元组集合摘要变了 ⇒ hex 解法或父链被改动"
    );
    assert_ne!(
        set_digest(&out),
        MAIN_SET_DIGEST,
        "两批内容不得混为一谈（golden 的刻意要求）"
    );
}

/// 承载面：统一事件模型的六项必备字段一条不缺（POC-06 / JPA-09-004 §9.2 的要求，
/// Stage 3 换了归一器也不能塌）。
#[test]
fn gd_p20_records_stay_carryable_by_the_unified_event_model() {
    let bytes = fixture();
    let mut cursor = Cursor::new(bytes.clone());
    let detection = OtelParser::new()
        .detect(&mut cursor)
        .expect("detect 不该 IO 失败");
    assert!(detection.should_parse(), "GD-P20 仍须被认领并可继续解析");
    let mut sink = MemorySink::default();
    let report = OtelParser::new()
        .parse(
            ParserInput::memory(bytes),
            ParseOptions::default(),
            &mut sink,
        )
        .expect("GD-P20 解析不得硬错误");
    assert_eq!(report.counts.success, 8, "报告条数");
    assert_eq!(report.counts.skipped, 0, "无拒收");
    assert_eq!(report.counts.failed, 0);
    assert_eq!(
        sink.records().len(),
        8,
        "sink 必须收全（承载验证的前提是记录真交付过）"
    );
    for record in sink.records() {
        assert_eq!(record.record_type, "TRACE_SPAN", "§9.2 的 TRACE_SPAN 一类");
        assert_eq!(record.source.parser_id, OTLP_PARSER_ID);
        assert!(record.source.record_index.is_some(), "逐条可回溯下标");
        assert!(
            record.timestamp.is_some(),
            "有 startTimeUnixNano 就得带事件时间"
        );
        let ParsedPayload::TraceSpan(span) = &record.payload else {
            panic!("载荷类型");
        };
        // `fields` 是 `import_pipeline::attributes_json` 的唯一来源：它在 P6 之前
        // 对 TraceSpan 恒返回 None（⇒ `ir.rs:461` 的放行注释），一旦回退，属性整片
        // 消失而条数照旧——这正是 D-98 的假绿形态，故在承载面这一层也钉一遍。
        assert!(
            record
                .payload
                .fields()
                .is_some_and(|fields| !fields.is_empty()),
            "TraceSpan 的 fields() 必须放行，否则 attributes_json 恒空（D-98）"
        );
        assert!(
            span.fields
                .iter()
                .any(|(name, _)| !name.starts_with("jpa.otlp.")),
            "用户属性原文必须与私有命名空间并存，只剩 jpa.otlp.* 就是属性丢了"
        );
    }
}
