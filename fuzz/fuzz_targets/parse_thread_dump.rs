//! 目标三：Thread Dump 解析（`jpa-parser-thread-dump`，WP-P3-009）。
//!
//! 本目标的畸形面在 WP-P3-009 之后确实变大了：锁行、死锁段、`Locked ownable
//! synchronizers` 段现在都会按结构解析（而不是整行留在 `LOG_LINE`），于是多了
//! 「地址不是十六进制」「`held by thread` 后面没有数字」「线程头被截断在半行」
//! 这些新分支——正是该被 fuzz 的地方。
//! 种子含 GD-S06/GD-S07 的 jcmd 与 jstack -l 两份、截断版与死锁段单独版，
//! 逐个来源见 `fuzz/corpus/README.txt`。
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    jpa_fuzz::drive(&jpa_parser_thread_dump::ThreadDumpParser::new(), data);
});
