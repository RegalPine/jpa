//! 目标一：JFR 解析（`jpa-parser-jfr`，WP-P3-003 的自研 record 解码路径）。
//!
//! 这是三个目标里唯一**没有公开稳定规范**的一个（风险 R-23 那一族）：chunk 头、
//! 常量池、事件体长度字段全部靠逆向 + 实测，因此「畸形长度字段造成的越界/超大分配」
//! 是本目标的主要预言对象。种子逐个来源见 `fuzz/corpus/README.txt`，由
//! `fuzz/seed-corpus.sh` 生成。
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    jpa_fuzz::drive(&jpa_parser_jfr::JfrParser::new(), data);
});
