//! POC-12 真件双臂逐数对账（P6 计划 §Stage 3「tests/real_dump.rs」条）。
//!
//! ## 这份文件证明什么
//!
//! `src/*.rs` 的 lib 单测全部跑在构造面上——它们能证明判据逻辑，但**证不出**
//! 「解码器吃得下真实导出器产出的字节」。本文件把四臂真件（GD-P25 / GD-P26 /
//! GD-P28 / GD-P29）与负样本件（GD-P27）逐个数字对到
//! `tests/golden/trace/GD-P25-jdk21-otlp-json-spans.yaml` 与
//! `tests/golden/trace/GD-P26-GD-P28-GD-P29-cross-arm.yaml` 上。
//!
//! ## 承重项不是「条数相等」
//!
//! 首轮 POC-12 的教训（⇒ **D-98 / PD-24 / R-63**）：导出器与两处交叉解码器共用了
//! 一张写错的 Span 字段号表（`attributes=14 / events=9 / links=11 / status=13`），
//! 于是**三臂逐数全绿**，而真实 OTLP 消费者身上 attributes 整片为空。因此本文件
//! 的三条承重断言是：
//!
//! 1. `span_id_set_sha` —— 逐条 `(traceId, spanId, parentSpanId)` 三元组摘要必须
//!    等于 golden 的 `4cad6d4a85118f4a`（四臂同值 ⇒ 真的是同一批 Span）；
//! 2. `spans_with_attributes` —— 带属性的 Span 数必须是 180（首轮口径下恒为 0，
//!    这一条单独就能挡住「父链正确但属性全丢」的假绿）；
//! 3. `span_events` / `span_links` —— 成员数 12 / 6，落在 6 条 Span 上；「带事件的
//!    Span 条数」与「事件成员数」是两个数，混了就对不上 census。
//!
//! ## 为什么用 `census()` 而不是只读 `ParseReport`
//!
//! `ParseReport` 只有条数与 issue；上面三项都是**归一层的事实**。[`OtelParser::census`]
//! 把这些数原样交出来，本文件因此不需要重新实现一遍判据——重实现就等于把期望值
//! 与被测逻辑做成同源（PD-24 禁止的正是这个）。
//!
//! ## 夹具缺失即 panic
//!
//! GD-P25~GD-P29 是 Stage 0.5 已入账的门禁前置（`78c05f1`），「找不到」等同研发
//! 环境不合规，必须显式失败而不是跳过（与 `parser-hprof::real_dump` 同一纪律）。

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use jpa_parser_core::{
    sha256_hex, DataFormat, DetectEvidence, MemorySink, ParseOptions, ParseReport, ParsedPayload,
    Parser, ParserInput, VersionSupport,
};
use jpa_parser_otel::messages::IdStyle;
use jpa_parser_otel::normalizer::Normalized;
use jpa_parser_otel::{detector, messages, OtelParser, OTLP_PARSER_ID};

/// golden 的四臂共享集合摘要（`otlp-census.py` 独立算出，非本 crate 产出）。
const SHARED_SET_DIGEST: &str = "4cad6d4a85118f4a";

/// 一臂真件的完整期望表，逐字段来自上述两份 golden。
struct Arm {
    /// 夹具编号（进断言消息）
    id: &'static str,
    /// 相对 `tests/fixtures/trace/` 的路径
    path: &'static str,
    /// 期望编码臂（`detector::Encoding::label()` 同串）
    encoding: &'static str,
    /// 期望标识风格（golden 的 `id_style` 主档）
    style: IdStyle,
}

const ARMS: &[Arm] = &[
    Arm {
        id: "GD-P25",
        path: "GD-P25-jdk21-otlp-json-spans/raw/otlp-trace.json",
        encoding: "json",
        style: IdStyle::Base64,
    },
    Arm {
        id: "GD-P26",
        path: "GD-P26-jdk21-otlp-pb-spans/raw/otlp-trace.pb",
        encoding: "protobuf",
        style: IdStyle::Bytes,
    },
    Arm {
        id: "GD-P28",
        path: "GD-P28-jdk21-otlp-json-numeric-enum/raw/otlp-trace-numeric.json",
        encoding: "json",
        style: IdStyle::Base64,
    },
    Arm {
        id: "GD-P29",
        path: "GD-P29-jdk21-otlp-pb-unknown-fields/raw/otlp-trace-unknown.pb",
        encoding: "protobuf",
        style: IdStyle::Bytes,
    },
];

fn fixture_root() -> PathBuf {
    // CARGO_MANIFEST_DIR = `crates/parser-otel`；上跳两级到 workspace 根。
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/trace")
}

fn read(rel: &str) -> Vec<u8> {
    let full = fixture_root().join(rel);
    fs::read(&full).unwrap_or_else(|error| panic!("夹具缺失 {}：{error}", full.display()))
}

fn census(arm: &Arm) -> Normalized {
    let bytes = read(arm.path);
    OtelParser::new()
        .census(&bytes, arm.id)
        .unwrap_or_else(|error| panic!("{}：census 硬错误 {error}", arm.id))
}

/// 逐条 `(traceId, spanId, parentSpanId)` 三元组摘要，公式与 `otlp-census.py` 的
/// `span_id_set_sha` 逐字对齐：小写 hex、`"t/s/p"`（父缺则空串）、排序后 `\n` 连接、
/// sha256 前 16 个 hex 字符。
///
/// 这里**照公式重写而不是回读 census 脚本**：census 是 Python、跑在门禁的另一侧
/// （`verify.sh` 的 DS-TRACE 分支），两臂不同源才是交叉验证。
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

/// 取某条记录私有命名空间字段。
fn field(out: &Normalized, key: &str) -> Option<String> {
    out.records.iter().find_map(|record| {
        let ParsedPayload::TraceSpan(span) = &record.payload else {
            return None;
        };
        span.fields
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
    })
}

// ---------------------------------------------------------------- 逐数对账

/// 主臂（GD-P25，JSON）逐字段对 golden 的 `structure:` 块。
#[test]
fn gd_p25_json_arm_matches_golden_number_by_number() {
    let arm = &ARMS[0];
    let out = census(arm);
    // —— 结构面（A 臂实测值，写死在 golden 里）——
    assert_eq!(out.spans_emitted, 180, "{}：span_count", arm.id);
    assert_eq!(out.records.len(), 180, "{}：一条 Span 一条记录", arm.id);
    assert_eq!(out.trace_ids, 96, "{}：trace_id_count", arm.id);
    assert_eq!(out.root_spans, 90, "{}：root_span_count", arm.id);
    assert_eq!(out.unique_span_ids, 180, "{}：unique_span_id_count", arm.id);
    assert_eq!(
        out.duplicate_span_ids, 0,
        "{}：duplicate_span_id_count",
        arm.id
    );
    assert_eq!(
        out.self_parent_spans, 0,
        "{}：self_parent_span_count",
        arm.id
    );
    assert_eq!(
        out.orphan_parent_spans, 6,
        "{}：orphan_parent_span_count（C5）",
        arm.id
    );
    assert_eq!(
        out.spans_without_thread_name, 6,
        "{}：span_without_thread_name_count",
        arm.id
    );
    assert_eq!(
        out.spans_without_thread_id, 0,
        "{}：span_without_thread_id_count",
        arm.id
    );
    assert_eq!(
        out.span_events, 12,
        "{}：span_event_count（成员数口径）",
        arm.id
    );
    assert_eq!(out.span_links, 6, "{}：span_link_count", arm.id);
    assert_eq!(
        out.status_error_spans, 0,
        "{}：status_error_span_count",
        arm.id
    );
    assert_eq!(out.resource_spans, 1, "{}：resource_spans_count", arm.id);
    assert_eq!(out.scope_spans, 1, "{}：scope_spans_count", arm.id);
    assert_eq!(
        out.unsupported_kind_spans, 0,
        "{}：unsupported_span_kind_span_count",
        arm.id
    );
    assert_eq!(
        out.missing_required_spans, 0,
        "{}：missing_required_field_span_count",
        arm.id
    );
    assert_eq!(
        out.zero_start_time_spans, 0,
        "{}：zero_start_time_span_count",
        arm.id
    );
    assert_eq!(
        out.end_before_start_spans, 0,
        "{}：end_before_start_span_count",
        arm.id
    );
    assert_eq!(out.unknown_fields, 0, "{}：unknown_field_count", arm.id);
    assert!(
        !out.resource_has_jvm_instance_id(),
        "{}：resource_has_jvm_instance_id（对不上就保持 None，不得硬凑）",
        arm.id
    );
    assert_eq!(
        out.id_style_counts.get(arm.style.as_str()).copied(),
        Some(180),
        "{}：id_style 主档 {}",
        arm.id,
        arm.style.as_str()
    );
    assert_eq!(
        out.id_style_count(IdStyle::Hex),
        0,
        "{}：hex 档必须为 0",
        arm.id
    );
    // —— 承重项：集合摘要 + 语义锚点 ——
    assert_eq!(
        set_digest(&out),
        SHARED_SET_DIGEST,
        "{}：三元组摘要与 golden 不符 ⇒ 字段号表漂移或父链被改写",
        arm.id
    );
    assert_eq!(
        out.spans_with_attributes, 180,
        "{}：带属性的 Span 数——首轮的假绿就漏在这一条（D-98）",
        arm.id
    );
    // 私有命名空间字段必须真的落进 attributes_json（否则 Stage 5 读不到）
    assert!(
        field(&out, "jpa.otlp.id_style").is_some(),
        "{}：id_style 未落进 fields，门面与 Stage 5 都取不到",
        arm.id
    );
    assert!(
        field(&out, "jpa.otlp.scope.name").is_some(),
        "{}：Scope 身份未落进 fields",
        arm.id
    );
}

/// 四臂同摘要 + 同结构数：只有一臂时「枚举整数被当字符串丢掉」或「UnixNano 截成
/// 32 位」都不会有症状（GD-P28 的 purpose 段原话）。
#[test]
fn all_four_arms_are_the_same_batch_of_spans() {
    for arm in ARMS {
        let out = census(arm);
        assert_eq!(
            set_digest(&out),
            SHARED_SET_DIGEST,
            "{}：跨编码集合摘要必须与 GD-P25 同值",
            arm.id
        );
        assert_eq!(out.spans_emitted, 180, "{}：span_count", arm.id);
        assert_eq!(out.trace_ids, 96, "{}：trace_id_count", arm.id);
        assert_eq!(out.root_spans, 90, "{}：root_span_count", arm.id);
        assert_eq!(
            out.orphan_parent_spans, 6,
            "{}：orphan_parent_span_count",
            arm.id
        );
        assert_eq!(out.spans_without_thread_name, 6, "{}：缺线程名数", arm.id);
        assert_eq!(out.span_events, 12, "{}：span_event_count", arm.id);
        assert_eq!(out.span_links, 6, "{}：span_link_count", arm.id);
        assert_eq!(
            out.spans_with_attributes, 180,
            "{}：语义锚点，缺这一条跨编码一致性不成立",
            arm.id
        );
        assert_eq!(out.resource_spans, 1, "{}：resource_spans_count", arm.id);
        assert!(
            !out.resource_has_jvm_instance_id(),
            "{}：真件的 Resource 不含 jvm.instance.id",
            arm.id
        );
        assert_eq!(
            out.id_style_counts.get(arm.style.as_str()).copied(),
            Some(180),
            "{}：id_style 应为 {}",
            arm.id,
            arm.style.as_str()
        );
        // 时间戳必须逐臂一致地落到 epoch 纳秒原值（GD-P28 把 64 位整数写成字符串，
        // 若被截成 32 位，这一条与上面的摘要会同时判红）
        let start = field(&out, "jpa.otlp.start_unix_ns").expect("起点字段必须在");
        assert!(
            start.parse::<u64>().expect("epoch 纳秒可解析") > 1_000_000_000_000_000_000,
            "{}：startTimeUnixNano 疑似被截短（{start}）",
            arm.id
        );
    }
}

/// GD-P29 的未知字段三条独立通道同值，且**必须能拆出层级**。
///
/// golden 的 `unknown_fields` 给了 `total: 722 = span_level: 720 + container_level: 2`。
/// 本文件不额外加计数器，而是从每条记录的私有字段求和推出 span 层——这同时证明了
/// 「未知字段既没被误读成零值，也没让任何规范字段丢失」（GD-P29 的全部其它锚点与
/// GD-P26 逐字相同）。
#[test]
fn gd_p29_unknown_fields_split_into_span_and_container_levels() {
    let arm = &ARMS[3];
    let out = census(arm);
    let bytes = read(arm.path);
    assert_eq!(
        out.unknown_fields, 722,
        "{}：unknown_field_count 合计（census / --decode_raw / POC Rust 三通道同值）",
        arm.id
    );
    let span_level: u64 = out
        .records
        .iter()
        .map(|record| {
            let ParsedPayload::TraceSpan(span) = &record.payload else {
                return 0;
            };
            span.fields
                .iter()
                .find(|(name, _)| name == "jpa.otlp.unknown_field_count")
                .map(|(_, value)| value.parse::<u64>().unwrap_or(0))
                .unwrap_or(0)
        })
        .sum();
    assert_eq!(
        span_level, 720,
        "{}：Span 层应为 180 × 4（字段号 200~203）",
        arm.id
    );
    assert_eq!(
        out.unknown_fields as u64 - span_level,
        2,
        "{}：容器层（resourceSpans / scopeSpans 各一个字段号 100）",
        arm.id
    );
    // 未知字段既保留、又不许整份失败：GD-P29 必须能被解析器认领并交出报告
    let mut cursor = Cursor::new(bytes.clone());
    let detection = OtelParser::new()
        .detect(&mut cursor)
        .expect("detect 不该 IO 失败");
    assert_eq!(
        detection.format,
        DataFormat::Otlp,
        "{0}：注入未知字段后 {0} 不再被认领——跳过即判废（R-59）",
        arm.id
    );
    assert_eq!(
        detection.support,
        VersionSupport::Compatible,
        "{0}：未知字段不得把档位降到 Experimental/Unsupported",
        arm.id
    );
    let mut sink = MemorySink::default();
    let report = OtelParser::new()
        .parse(
            ParserInput::memory(bytes),
            ParseOptions::default(),
            &mut sink,
        )
        .unwrap_or_else(|error| panic!("{}：parse 硬错误 {error}", arm.id));
    assert_eq!(report.counts.success, 180, "{}：保留条数", arm.id);
    assert_eq!(report.counts.skipped, 0, "{}：pb 臂无逐条拒收", arm.id);
    assert_eq!(
        report.metadata.parser_id, OTLP_PARSER_ID,
        "{}：报告归属",
        arm.id
    );
    assert_eq!(
        report.metadata.format,
        DataFormat::Otlp,
        "{}：报告格式档",
        arm.id
    );
}

/// GD-P27 的解码口径：3 条 / 保留 2 条 / 逐条拒收那一条并给原因。
///
/// 两个口径**必须不等**且不得合并（golden 的 `file_view` / `decode_view` 分区）。
/// 把「整份失败」当正确行为的实现会在这里露出来：文件口径跟着变 2。
#[test]
fn gd_p27_rejects_per_span_and_keeps_the_rest() {
    let bytes = read("GD-P27-otlp-negative-samples/raw/otlp-negative.json");
    let out = OtelParser::new()
        .census(&bytes, "GD-P27")
        .expect("负样本必须逐条拒收而不是整份失败");
    assert_eq!(out.spans_emitted, 2, "GD-P27：decode_view.kept_span_count");
    assert_eq!(out.rejected.len(), 1, "GD-P27：拒收一条");
    assert_eq!(
        out.rejected[0].label(),
        "#0 bad-trace-id",
        "GD-P27：decode_view.rejected 的字面值（含下标与原因）"
    );
    // 文件口径 3 = 保留 2 + 拒收 1；这一等式是「没有静默丢 Span」的证据
    assert_eq!(
        out.spans_emitted + out.rejected.len(),
        3,
        "GD-P27：span_count（文件口径）"
    );
    assert_eq!(out.missing_required_spans, 1, "GD-P27：拒收即缺必需字段");
    assert_eq!(out.trace_ids, 1, "GD-P27：trace_id_count（保留侧）");
    assert_eq!(
        out.unique_span_ids, 1,
        "GD-P27：两条同 spanId 只算 1 个唯一值"
    );
    assert_eq!(
        out.duplicate_span_ids, 1,
        "GD-P27：重复的是 id 个数而不是条数"
    );
    assert_eq!(out.root_spans, 2, "GD-P27：保留的两条都呈根，不得合成父子");
    assert_eq!(out.orphan_parent_spans, 0, "GD-P27：无父字段，不该有孤儿");
    assert_eq!(out.self_parent_spans, 0);
    assert_eq!(out.span_events, 0);
    assert_eq!(out.span_links, 0, "GD-P27：explicit_link_count 同为 0");
    assert_eq!(
        out.status_error_spans, 0,
        "GD-P27：未识别的是 kind，不是 status"
    );
    assert_eq!(
        out.end_before_start_spans, 0,
        "GD-P27：缺时间戳不得被读成区间倒置"
    );
    assert_eq!(out.zero_start_time_spans, 2, "GD-P27：保留的两条都没有时间");
    assert_eq!(
        out.spans_without_thread_name, 2,
        "GD-P27：无属性 ⇒ 无线程名"
    );
    assert_eq!(out.spans_without_thread_id, 2, "GD-P27：同上");
    assert_eq!(out.id_style_count(IdStyle::Base64), 2, "GD-P27：base64 档");
    assert_eq!(
        out.id_style_count(IdStyle::Invalid),
        0,
        "GD-P27：invalid 的那一条已被拒收，不再进风格计数（文件口径的 1 属 census）"
    );
    assert!(!out.resource_has_jvm_instance_id(), "GD-P27：Resource 空");
    // kind=99 必须落 Unknown 而不是回落 UNSPECIFIED（§6.3 禁零值回落）
    // 口径差异必须写清楚：census 的 `unsupported_span_kind_span_count` 把「未给 kind」
    // 也计成 unsupported（它的判据是 `not (1 <= kind <= 5)`，None 落在外面），于是文件
    // 口径是 3；而 `SPAN_KIND_UNSPECIFIED = 0` 是规范内的合法档位，只有越界编号才算
    // 「不认识」。解析器因此只计 kind=99 那一条——把缺省当未知，等于给规范外的
    // 号码和「没写」这两种完全不同的事实共用一个数。
    assert_eq!(
        out.unsupported_kind_spans, 1,
        "GD-P27：只有越界编号（99）落 UNKNOWN，未给 kind 的那条是 UNSPECIFIED"
    );
    let kinds: Vec<String> = out
        .records
        .iter()
        .map(|record| {
            let ParsedPayload::TraceSpan(span) = &record.payload else {
                panic!("载荷类型");
            };
            span.fields
                .iter()
                .find(|(name, _)| name == "jpa.otlp.kind")
                .map(|(_, value)| value.clone())
                .unwrap_or_default()
        })
        .collect();
    assert_eq!(
        kinds,
        vec!["UNKNOWN".to_string(), "UNSPECIFIED".to_string()],
        "GD-P27：越界的记 UNKNOWN、缺省的记 UNSPECIFIED——同一串就等于把两种事实合并"
    );
    // 集合摘要必须与主件不同（两批内容不得混为一谈）
    assert_ne!(
        set_digest(&out),
        SHARED_SET_DIGEST,
        "GD-P27：负样本的三元组集合不能等于主件"
    );
    // `unknown_field_count` 的口径差异必须写清楚，而不是让下一个读的人去猜：
    // census 的 JSON 臂把「attributes 键缺失」也计成 unknown（`_json_attrs(None)`
    // 返回 1），于是文件口径是 3；OTLP 规范里缺 attributes 只是空数组，不是未知
    // 字段，故解码口径为 0——与 golden 自己的 `decode_view.unknown_json_keys: 0` 一致。
    assert_eq!(
        out.unknown_fields, 0,
        "GD-P27：解码口径 unknown 字段数（golden `decode_view.unknown_json_keys`）"
    );
}

/// 畸形 protobuf 的四例逐字错误串（golden `malformed_input_behaviors`）。
///
/// 期望串与 `POC-12-console.txt:97-100` 逐字对应——`wire.rs` 的 Display 文案是
/// 契约的一部分，改文案就是改 golden。四例都不得 panic。
#[test]
fn malformed_protobuf_inputs_report_position_and_never_panic() {
    let pb = read("GD-P26-jdk21-otlp-pb-spans/raw/otlp-trace.pb");
    let cases: Vec<(&str, Vec<u8>, &str)> = vec![
        (
            "截断尾字节",
            pb[..pb.len() / 2].to_vec(),
            "unexpected eof at 0",
        ),
        (
            "length 越界",
            vec![0x0a, 0xff, 0xff, 0xff, 0x7f, 0x01],
            "length 268435455 exceeds limit 16777216 at 5",
        ),
        (
            "非法 wire type 6",
            vec![0x0e, 0x01],
            "malformed varint at 1",
        ),
        ("零长度 tag", vec![0x00], "malformed varint at 0"),
    ];
    for (name, bytes, expected) in cases {
        let outcome = std::panic::catch_unwind(|| {
            messages::decode_protobuf(&bytes)
                .err()
                .map(|error| error.to_string())
        });
        let message = match outcome {
            Err(_) => panic!("{name}：解码 panic 了，必须返回错误"),
            Ok(None) => panic!("{name}：竟然读通了，上限护栏/线型校验失效"),
            Ok(Some(message)) => message,
        };
        assert_eq!(message, expected, "{name}：错误串与 golden 不符");
    }
}

/// 识别与解码同源：`detect` 给的编码臂必须与 `parse` 实际走的臂一致。
///
/// 两处分叉的症状是「已识别为 OTLP/json 却按 protobuf 解」→ 静默产 0 条。
#[test]
fn detection_arm_and_decode_arm_agree_on_real_files() {
    for arm in ARMS {
        let bytes = read(arm.path);
        let mut cursor = Cursor::new(bytes.clone());
        let detection = OtelParser::new()
            .detect(&mut cursor)
            .expect("detect 不该 IO 失败");
        assert_eq!(detection.format, DataFormat::Otlp, "{}：格式归属", arm.id);
        assert_eq!(
            detection.evidence,
            DetectEvidence::Structure,
            "{}：证据等级必须是 Structure（双门槛里的必需字段回读已过），\
             ContentOnly 会让上游按「弱证据」降级",
            arm.id
        );
        assert!(detection.should_parse(), "{}：档位必须允许继续解析", arm.id);
        let probe = detector::probe(&bytes[..bytes.len().min(detector::DETECT_WINDOW)])
            .unwrap_or_else(|reject| panic!("{}：probe 失败 {}", arm.id, reject.message()));
        assert_eq!(
            probe.encoding.label(),
            arm.encoding,
            "{}：选臂与 golden 的 encoding 不符",
            arm.id
        );
        assert_eq!(probe.spans_seen, 180, "{}：文件口径 Span 数", arm.id);
        assert_eq!(
            probe.readback_spans, 180,
            "{}：门槛 2 回读条数（不足即说明有 Span 的标识对不上长度）",
            arm.id
        );
    }
}

/// 真件 parse 侧的数字与 census 侧同源：报告条数、批次、SHA、时间戳都齐。
#[test]
fn parse_reports_the_same_numbers_as_census_on_real_files() {
    for arm in ARMS {
        let bytes = read(arm.path);
        let expected = census(arm);
        let mut sink = MemorySink::default();
        let report: ParseReport = OtelParser::new()
            .parse(
                ParserInput::memory(bytes.clone()),
                ParseOptions::default(),
                &mut sink,
            )
            .unwrap_or_else(|error| panic!("{}：parse 硬错误 {error}", arm.id));
        assert_eq!(
            report.counts.success as usize, expected.spans_emitted,
            "{}：报告条数必须等于归一条数（两处不同源就会各算各的）",
            arm.id
        );
        assert_eq!(
            sink.records().len(),
            expected.records.len(),
            "{}：sink 收全",
            arm.id
        );
        assert!(report.batches_written >= 1, "{}：批次必须真交付过", arm.id);
        assert_eq!(
            report.metadata.input_sha256.as_deref(),
            Some(sha256_hex(&bytes).as_str()),
            "{}：输入指纹",
            arm.id
        );
        assert_eq!(
            report.metadata.format_version.as_deref(),
            Some(format!("v1-{}", arm.encoding).as_str()),
            "{}：格式版本要带臂名，否则 Stage 6 的报告分不出两编码",
            arm.id
        );
        // 每条记录都得有可回溯引用与事件时间（统一事件模型的承载要求）
        for record in &expected.records {
            assert_eq!(record.record_type, "TRACE_SPAN", "{}：记录类型", arm.id);
            assert_eq!(
                record.source.parser_id, OTLP_PARSER_ID,
                "{}：来源归属",
                arm.id
            );
            assert!(
                record.timestamp.is_some(),
                "{}：真件每条 Span 都有 startTimeUnixNano，时间戳不该为空",
                arm.id
            );
            let ParsedPayload::TraceSpan(span) = &record.payload else {
                panic!("{}：载荷类型", arm.id);
            };
            assert_eq!(span.trace_id.len(), 32, "{}：traceId hex 长度", arm.id);
            assert_eq!(span.span_id.len(), 16, "{}：spanId hex 长度", arm.id);
            assert!(span.name.is_some(), "{}：真件 Span 都有名字", arm.id);
        }
    }
}
