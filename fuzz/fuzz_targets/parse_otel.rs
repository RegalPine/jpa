//! 目标六：OTLP 解析（`jpa-parser-otel`，WP-P6-009）。
//!
//! P6 计划 §Stage 3 明写「fuzz 第 6 目标 `fuzz/fuzz_targets/parse_otel.rs`」。
//! 本目标的被测面比前五目标更硬：OTLP/Protobuf 是**本仓库第一段手写 wire 解码器**
//! ——不引 `prost`、不引 `opentelemetry-proto`、不产 `build.rs`/`protoc` 依赖
//! （计划裁定 **O3**，落为入口文档 **D-93**），于是 varint 终止条件、length 上限、
//! 嵌套深度、wire type 6/7 的拒绝、`usize` 加法溢出这些原本由第三方库承担的边界
//! 全部由 `crates/parser-otel/src/wire.rs` 自己负责（R-59 的兜底项也在这里）。
//!
//! ## 为什么本目标必须额外直接喂解码器
//!
//! `jpa_fuzz::drive` 只走 `detect` / `validate` / `parse` 三段。OTLP **无魔数**，
//! `detector::probe` 要求「键形状 + 必需标识回读」双门槛（§18.2 第 1 条），随机
//! 字节几乎不可能同时过这两关——只喂 `drive` 的话，fuzz 全程在拒绝面打转，
//! `wire.rs` 的分支覆盖率约等于 0，得到的绿灯是假的。
//!
//! 因此本目标**两条路都跑**：
//! 1. `drive()` —— 门面三段，覆盖识别与预检的降级路径；
//! 2. 无门槛直达 —— `messages::decode_protobuf` / `json::decode_json_lenient` /
//!    `OtelParser::census`，把字节直接送进 wire 读取器与归一器。
//! 第 2 条不是「绕过生产路径」：`parse` 内部调的就是同一批函数（`lib.rs::decode`
//! 是 `parse` 与 `census` 的唯一解码线），差别只在跳过了格式判定。
//!
//! ## 预言条件
//!
//! 「任何输入都不得 panic」——尤其 `wire.rs` 的四类越界读、11 字节 varint、
//! `usize` 溢出（release 关检查时会**回绕**成合法小地址，比 panic 更危险）、
//! 以及 `MAX_DEPTH = 64` / `MAX_LEN = 16 MiB` 两道护栏。
//! 崩溃闭环沿用 P3~P5：现场入 `fuzz/artifacts/`、复现字节落
//! `crates/parser-otel/tests/fuzz_regressions.rs`、种子入 `fuzz/corpus/parse_otel/`。
//!
//! ## 种子来源（详见 `fuzz/corpus/README.txt`）
//!
//! · GD-P25 / GD-P28（OTLP/JSON 两臂：枚举名 vs 整数）；
//! · GD-P26 / GD-P29（OTLP/Protobuf 两臂：后者注入 722 个未知字段）；
//! · GD-P27（负样本：非法 base64、长度不符的 id、kind=99）；
//! · golden `malformed_input_behaviors` 四例（截断尾字节 / length 越界 /
//!   非法 wire type 6 / 零长度 tag）；
//! · 深度与长度护栏的人造形态（夹具里不存在，只能按注释规则构造）。
#![no_main]

use jpa_parser_core::{MemorySink, ParseOptions, Parser, ParserInput};
use jpa_parser_otel::{json, messages, OtelParser};

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    // 1) 门面三段（与其余五目标同一预言机）
    jpa_fuzz::drive(&OtelParser::new(), data);

    // 2) 无门槛直达：绕开结构判定，把字节送进 wire 读取器与归一器
    let _ = messages::decode_protobuf(data);
    let text = String::from_utf8_lossy(data).into_owned();
    let _ = json::signal_counts(&text);
    let (docs, rejects) = json::decode_json_lenient(&text);
    let _ = OtelParser::new().census(data, "fuzz");
    // 归一器本身也要能吃下「解出结构但语义全空」的输入：NoSpans 是允许的返回，
    // 但内部不得有任何 unwrap/索引越界
    let parser = OtelParser::new();
    let mut sink = MemorySink::new();
    let _ = parser.parse(
        ParserInput::memory(data.to_vec()),
        ParseOptions::strict(),
        &mut sink,
    );
    let _ = (docs.len(), rejects.len(), sink.records().len());
});
