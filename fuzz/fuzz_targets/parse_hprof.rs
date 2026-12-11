//! 目标五：HPROF 解析（`jpa-parser-hprof`，WP-P5-001~003）。
//!
//! P5 计划 §7.3 明写「HPROF 是二进制格式，损坏/截断/畸形是最高价值面」——本目标
//! 与 P4 的 parse_profile 同属"字节进、结构出"型，但畸形面比文本型 thread dump
//! 大得多：identifier size（4/8）、record tag（0x01~0xFF 未列举）、heap sub-tag
//! （0x21~0xFF）、length 与实际字节数不一致、段尾越界、堆段中间夹带非堆记录
//! ——全部走 `stream.rs::walk_segment` / `heap_records::parse_sub_record` 的分派。
//!
//! 种子来源见 `fuzz/corpus/hprof/README.md`：
//! · 合成件 E1/E2（4 字节 & 8 字节 identifier 双臂，POC-04 §6.1）；
//! · 截断版（1/4 长度、半条 heap 段）；
//! · 畸形 tag（`0x00` / `0xFE` / `0xFF` 三类未定义）；
//! · 长度不一致（record length 大于/小于实际字节数）；
//! · 空文件 / 只有 header。
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    jpa_fuzz::drive(&jpa_parser_hprof::HprofParser::new(), data);
});
