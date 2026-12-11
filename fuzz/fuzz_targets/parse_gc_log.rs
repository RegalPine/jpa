//! 目标二：GC Log 解析（`jpa-parser-gc-log`，WP-P3-006/007）。
//!
//! 被测面是**语法适配**而不是语义：JDK 8 Legacy（`GC[N]`、无装饰器）与 JDK 9+
//! Unified（`[gc]`/`[gc,phases]` 分层、不同收集器的措辞差异）走同一套 tokenizer，
//! 行数与偏移都在 `UNPARSED_LINE` 记账里，一旦畸形行造成越界就会直接崩在这里。
//! 种子覆盖两代格式 + 六个收集器，逐个来源见 `fuzz/corpus/README.txt`。
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    jpa_fuzz::drive(&jpa_parser_gc_log::GcLogParser::new(), data);
});
