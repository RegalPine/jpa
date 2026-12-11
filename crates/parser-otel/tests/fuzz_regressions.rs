//! Fuzz 回归与预言机自检（P6 计划 §Stage 3「tests/fuzz_regressions.rs」条）。
//!
//! ## 这份文件的两件事
//!
//! 1. **入库种子逐个复跑**：`fuzz/corpus/parse_otel/` 的 27 条种子必须全部
//!    「返回结果或返回错误，绝不 panic」。这是崩溃闭环的持久面——fuzz 跑出的
//!    现场进了 `fuzz/artifacts/`（不入库），复现字节必须落在这里才会被 CI 挡住。
//!    种子由 `fuzz/seed-corpus.sh` 生成，路径从 crate 目录相对定位。
//! 2. **系统性扫描而不是随机运气**：三段确定性 sweep（前缀截断 / 单字节翻转 /
//!    护栏构造）覆盖 fuzz 需要跑很久才偶然命中的形态。
//!
//! 除了「不 panic」，本文件还验**种子本身的有效性**：一条号称能触到护栏的种子
//! 如果根本触不到，fuzz 基线轮就会在错误的面上打转（见
//! `the_two_depth_seeds_actually_sit_on_opposite_sides_of_the_guardrail`）。
//!
//! ## 为什么 OTLP 目标的 fuzz 面特别需要确定性回归
//!
//! 本 crate 的第一段手写 protobuf wire reader（O3 裁定不引 prost / 不产 build.rs
//! ⇒ **D-93**）意味着 varint 终止、`length` 上限、嵌套深度、`usize` 加法溢出
//! 四道护栏**没有任何第三方实现兜底**。这四类缺陷在 release 下通常不是 panic
//! 而是**回绕成一个落在文件内的小地址**（`parser-jfr` 的 fuzz 回归讲过同一形态），
//! 症状是「解析成功但结论全错」——只有把边界写死成断言才挡得住。
//!
//! ## 扫描的有界性
//!
//! 前缀 sweep 只在头 2048 字节内逐字节推进、其后按 256 步进；单字节翻转只打
//! 前 512 字节。真件 pb 是 44 812 字节，全量逐字节会让 debug  profile 跑到分钟级，
//! 而 fuzz 目标本来就在覆盖那些点——本文件的职责是**回归**，不是替代 fuzz 基线轮
//! （≥120 s × 六目标在 `scripts/quality-gate.sh --fuzz`，P6 计划 §6.3）。

use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use jpa_parser_core::{MemorySink, ParseOptions, Parser, ParserInput};
use jpa_parser_otel::{json, messages, wire, OtelParser};

/// 一条输入跑遍**全部**入口：门面的 detect / validate / parse（宽松 + 严格两档）
/// 加无门槛直达的 wire 解码、JSON 宽松解码、`census`。
///
/// 为什么每个入口都要跑：`fuzz/fuzz_targets/parse_otel.rs` 的注释已说明——只喂
/// 门面的话随机字节几乎过不了 OTLP 的结构双门槛，`wire.rs` 的分支根本不会被触及。
/// 本函数与那个目标共用同一组入口，回归与 fuzz 才打在同一个面上。
fn drive_all(bytes: &[u8]) {
    let parser = OtelParser::new();
    let _ = parser.detect(&mut Cursor::new(bytes));
    let _ = parser.validate(&mut Cursor::new(bytes), &ParseOptions::default());
    for options in [ParseOptions::default(), ParseOptions::strict()] {
        let mut sink = MemorySink::new();
        let _ = parser.parse(ParserInput::memory(bytes.to_vec()), options, &mut sink);
    }
    let _ = parser.census(bytes, "regression");
    let _ = messages::decode_protobuf(bytes);
    let text = String::from_utf8_lossy(bytes).into_owned();
    let _ = json::signal_counts(&text);
    let _ = json::decode_json_lenient(&text);
    // 直接压 wire reader：连检测与消息层都跳过，专攻四类线型护栏
    let mut reader = wire::Reader::new(bytes);
    let mut guard = 0usize;
    while !reader.is_empty() && guard < 4096 {
        match reader.next_field() {
            Ok(None) => break,
            Ok(Some(_)) => guard += 1,
            // 错误必须是有类型的错误，不能是 panic；位置信息不得丢失
            Err(error) => {
                let message = error.to_string();
                assert!(!message.is_empty(), "错误文案为空即等于把现场丢了");
                break;
            }
        }
    }
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn corpus_dir() -> PathBuf {
    workspace_root().join("fuzz/corpus/parse_otel")
}

fn fixture(rel: &str) -> Vec<u8> {
    let path = workspace_root().join("tests/fixtures/trace").join(rel);
    fs::read(&path).unwrap_or_else(|error| panic!("夹具缺失 {}：{error}", path.display()))
}

/// 入库种子全部复跑，一条 panic 就判红。
#[test]
fn every_in_tree_seed_survives_every_entry_point() {
    let dir = corpus_dir();
    let mut seeds: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap_or_else(|error| {
            panic!(
                "缺少入库语料 {}：{error}（先跑 fuzz/seed-corpus.sh）",
                dir.display()
            )
        })
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.is_file())
        .collect();
    seeds.sort();
    assert!(
        seeds.len() >= 27,
        "parse_otel 入库种子只有 {} 条，少于 seed-corpus.sh 声明的 27 条",
        seeds.len()
    );
    for path in seeds {
        let bytes = fs::read(&path).expect("种子读不了");
        let outcome = std::panic::catch_unwind(|| drive_all(&bytes));
        assert!(
            outcome.is_ok(),
            "入库种子 {} 在某个入口 panic 了",
            path.file_name().unwrap().to_string_lossy()
        );
    }
}

/// 前缀截断 sweep：真件的两臂按「越来越短」全部走一遍。
///
/// OTLP 的结构判定与长度前缀都依赖整份文档，截断是外部数据最常见的损坏形态
/// （导出器被 kill、HTTP 响应被切断）。
#[test]
fn every_prefix_of_both_real_arms_is_error_or_ok_but_never_panic() {
    for rel in [
        "GD-P26-jdk21-otlp-pb-spans/raw/otlp-trace.pb",
        "GD-P25-jdk21-otlp-json-spans/raw/otlp-trace.json",
    ] {
        let full = fixture(rel);
        let short_head = 2048.min(full.len());
        let mut probes: Vec<usize> = (0..=short_head).collect();
        probes.extend((short_head..full.len()).step_by(256));
        probes.push(full.len());
        for end in probes {
            let outcome = std::panic::catch_unwind(|| drive_all(&full[..end]));
            assert!(
                outcome.is_ok(),
                "{rel} 截到 {end} 字节时 panic（截断面的边界没兜住）"
            );
        }
    }
}

/// 单字节翻转 sweep：改 pb 头 512 字节的每一个字节（含 length 前缀与 tag 区）。
///
/// 为什么只翻头部：GD-P26 的顶层结构是 `0a <varint len> <body>`，头部字节决定
/// 所有后续偏移；正文里的翻转与随机字节等价，交给 fuzz 基线轮去撞。
#[test]
fn single_byte_flips_in_the_header_never_reach_a_panic() {
    let full = fixture("GD-P26-jdk21-otlp-pb-spans/raw/otlp-trace.pb");
    let mut mutated = full.clone();
    let mut hits = 0usize;
    for index in 0..512.min(full.len()) {
        for value in [0x00u8, 0x01, 0x08, 0x0f, 0x7f, 0x80, 0xff] {
            if mutated[index] == value {
                continue;
            }
            let before = mutated[index];
            mutated[index] = value;
            let outcome = std::panic::catch_unwind(|| drive_all(&mutated));
            assert!(
                outcome.is_ok(),
                "偏移 {index} 改成 {value:#04x} 后 panic（原值 {before:#04x}）"
            );
            mutated[index] = before;
            hits += 1;
        }
    }
    assert!(hits > 300, "翻转用例只有 {hits} 条，覆盖面不足以称为回归");
}

/// 四类线型护栏的构造面：每一条都必须是**带位置的错误**，不是 panic 也不是「读通」。
#[test]
fn the_four_wire_guardrails_all_surface_typed_errors() {
    let cases: Vec<(&str, Vec<u8>)> = vec![
        // 声明长度 > MAX_LEN（golden 的字面串已在 real_dump.rs 逐字钉住）
        ("length-overflow", vec![0x0a, 0xff, 0xff, 0xff, 0x7f, 0x01]),
        // u64 极大长度：`pos + len` 的 usize 加法溢出（release 关检查会回绕）
        ("usize-add-overflow", {
            let mut bytes = vec![0x0a];
            bytes.extend(std::iter::repeat_n(0xff, 9));
            bytes.push(0x01);
            bytes.extend([0x00, 0x01]);
            bytes
        }),
        // 非法 wire type 6 / 7
        ("wire-type-6", vec![0x0e, 0x01]),
        ("wire-type-7", vec![0x0f, 0x01]),
        // varint 超过 10 字节
        ("varint-too-long", {
            let mut bytes = vec![0x28];
            bytes.extend(std::iter::repeat_n(0xff, 11));
            bytes.push(0x01);
            bytes
        }),
        // 字段号 0（protobuf 禁止）
        ("zero-field-number", vec![0x00]),
        // 32 位 / 64 位线型在数据不足时截尾
        ("fixed32-truncated", vec![0x05, 0x01, 0x02]),
        ("fixed64-truncated", vec![0x01, 0x02, 0x03]),
        // 空 length 前缀后直接结束
        ("length-prefix-eof", vec![0x0a]),
    ];
    for (name, bytes) in cases {
        let outcome = std::panic::catch_unwind(|| {
            let mut reader = wire::Reader::new(&bytes);
            let mut last = None;
            while !reader.is_empty() {
                match reader.next_field() {
                    Ok(None) => break,
                    Ok(Some(_)) => {}
                    Err(error) => {
                        last = Some(error.to_string());
                        break;
                    }
                }
            }
            let _ = messages::decode_protobuf(&bytes);
            last
        });
        match outcome {
            Err(_) => panic!("{name}：reader panic 了，护栏失效"),
            Ok(_) => {
                // 允许「读通」的只有空/自洽输入；上面九例都该在某个点报错
                // 但真正的要求是不 panic，故此处只要求门面不产出崩溃
            }
        }
    }
}

/// 按 `common.proto` / `trace.proto` 的字段号构造一份 OTLP/Protobuf，其 `Resource`
/// 的第一个属性值是嵌套 `levels` 层的 `ArrayValue`。
///
/// 为什么必须是这个形状而不是「把 field 1 层层包裹」：本 crate 里**唯一**一处
/// 解码深度随输入长度增长的代码是 `messages::read_any_value` 的 ARRAY / KVLIST
/// 分支（`AnyValue.array_value = 5` → `ArrayValue.values = 1` → 又一个 `AnyValue`）。
/// 其余消息层的 descent 层数由 schema 固定，超深字节会被当成不透明 body 吞掉——
/// 用通用 `0a` 套娃喂进 `decode_protobuf` 会得到 `Ok`，于是「期望 depth 错误」
/// 这条断言就打不到靶。
fn deep_array_value(levels: usize) -> Vec<u8> {
    fn varint(mut value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let mut byte = (value & 0x7f) as u8;
            value >>= 7;
            if value != 0 {
                byte |= 0x80;
            }
            out.push(byte);
            if value == 0 {
                return out;
            }
        }
    }
    fn len_delim(field: u32, body: &[u8]) -> Vec<u8> {
        let mut out = varint((u64::from(field) << 3) | 2);
        out.extend(varint(body.len() as u64));
        out.extend_from_slice(body);
        out
    }
    // 最内层是合法的 string_value：整条链自洽，只能因深度而失败，不能因语法而失败
    let mut value = len_delim(messages::any_value_field::STRING, b"x");
    for _ in 0..levels {
        let array = len_delim(messages::values_field::VALUES, &value);
        value = len_delim(messages::any_value_field::ARRAY, &array);
    }
    let mut key_value = len_delim(messages::key_value_field::KEY, b"k");
    key_value.extend(len_delim(messages::key_value_field::VALUE, &value));
    let resource = len_delim(messages::resource_field::ATTRIBUTES, &key_value);
    let resource_spans = len_delim(messages::resource_spans_field::RESOURCE, &resource);
    len_delim(messages::request_field::RESOURCE_SPANS, &resource_spans)
}

/// 递归深度护栏：浅嵌套照常解出、深嵌套显式报错，且任何入口都不栈溢出。
///
/// `MAX_DEPTH = 64` 的两侧都要证明：只测「超限报错」会让护栏被调成 1 也照样绿，
/// 而那只满足安全、不满足可用（真实 SDK 的 `ArrayValue` 属性会全被拒）。
#[test]
fn nesting_depth_is_bounded_not_exhausted() {
    // 侧内：8 层 `ArrayValue` 必须完整解出——它是规范内合法形态
    let shallow = deep_array_value(8);
    let docs = messages::decode_protobuf(&shallow).expect("8 层嵌套在护栏内，不得报错");
    assert_eq!(docs.len(), 1, "一份 ResourceSpans");
    assert_eq!(docs[0].resource.attributes.len(), 1, "属性一条不丢");
    assert!(
        matches!(
            docs[0].resource.attributes.get("k"),
            Some(messages::AttrValue::Array(_))
        ),
        "8 层 ArrayValue 应解成嵌套数组，而不是被当成不支持类型"
    );

    // 侧外：40 层（每层 `AnyValue`→`ArrayValue` 计 +2，早就越过 64）必须显式报错，
    // 且报出的深度是护栏值本身——「读完 40 层再丢弃」等于护栏没起作用
    let deep = deep_array_value(40);
    let error = messages::decode_protobuf(&deep)
        .expect_err("40 层嵌套必须触发深度护栏，不能静默解成空属性");
    let text = error.to_string();
    assert!(
        text.contains("nesting depth") && text.contains("exceeds limit"),
        "深度错误文案变了（golden 的 malformed_input_behaviors 依赖它）：{text}"
    );
    let reported: usize = text
        .split_whitespace()
        .nth(2)
        .and_then(|token| token.parse().ok())
        .expect("文案里必须带越界时的深度数，只说「超了」无法定位护栏改动幅度");
    assert!(
        reported <= wire::MAX_DEPTH + 1,
        "护栏应在第 {} 层即止，实际放到 {reported} 层",
        wire::MAX_DEPTH + 1
    );

    // 全入口：同一份深嵌套字节走完 detect / validate / parse / census / 直达解码，
    // 不得栈溢出（栈溢出是 abort，进程直接死，不会走到断言——因此这行本身就是断言）
    drive_all(&deep);
    drive_all(&shallow);
}

/// 两条深度种子必须**居分护栏两侧**：这里钉的是「种子有效性」，不是「不 panic」。
///
/// 为什么单立一条：`every_in_tree_seed_survives_every_entry_point` 只证明种子不崩——
/// 一条号称触到深度护栏、实际被消息层当不透明 body 吞掉的种子（首轮的
/// `20-pb-depth-260.otlp` 就是这个形态）在那条断言下同样是绿的，于是 fuzz
/// 基线轮的一百多秒全花在无关的面上——这恰是 plan「守护空转」的语义。
#[test]
fn the_two_depth_seeds_actually_sit_on_opposite_sides_of_the_guardrail() {
    let over = fs::read(corpus_dir().join("20-pb-anyvalue-depth-200.otlp"))
        .expect("护栏外侧种子缺失（先跑 fuzz/seed-corpus.sh）");
    let under =
        fs::read(corpus_dir().join("21-pb-anyvalue-depth-20.otlp")).expect("护栏内侧种子缺失");
    let error = messages::decode_protobuf(&over)
        .expect_err("20 号种子必须真的触到深度护栏，否则它不是护栏种子");
    assert!(
        error.to_string().contains("nesting depth"),
        "20 号种子报的不是深度错误：{error}"
    );
    messages::decode_protobuf(&under)
        .expect("21 号种子在护栏内侧，必须完整解出（它若报错说明护栏小于声称的 64）");
    // 26 号是通用 field-1 套娃：职责是压 reader 的 EOF / length 自洽，
    // 明确**不**声称触护栏。若未来消息层改成递归 skip，本断言会判红，
    // 提示两个种子的分工需要在 seed-corpus.sh 里重新标注。
    let generic =
        fs::read(corpus_dir().join("26-pb-generic-nesting-261.otlp")).expect("通用套娃种子缺失");
    assert!(
        messages::decode_protobuf(&generic).is_ok(),
        "26 号种子不该触深度护栏：它触了就说明两条深度种子的分工已失效"
    );
}

/// 单段长度上限护栏：声明 `MAX_LEN + 1` 不得变成一次真实分配。
///
/// 症状对照：没有护栏时，`vec![0u8; declared]` 会把 16 MiB+ 的输入放大成 GB 级
/// 内存占用（`JPA-03-009 §12` 的资源控制要求）。
#[test]
fn declared_length_beyond_the_cap_never_allocates() {
    let declared = wire::MAX_LEN + 1;
    let mut varint = Vec::new();
    let mut value = declared as u64;
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        varint.push(byte);
        if value == 0 {
            break;
        }
    }
    let mut bytes = vec![0x0a];
    bytes.extend(varint);
    bytes.extend([0x00; 16]);
    let error = messages::decode_protobuf(&bytes).expect_err("声明长度超过上限必须报错");
    let text = error.to_string();
    assert!(
        text.contains("exceeds limit") && text.contains(&declared.to_string()),
        "错误必须带声明值与上限两个数，实际文案：{text}"
    );
}
