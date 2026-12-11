//! 三个 fuzz 目标共用的驱动协议（P3 计划 §10「不缩小目标」）。
//!
//! 为什么要跑满三段而不是只跑 `parse`：导入服务的真实调用链是
//! `detect → validate → parse`（`crates/application/src/import_service.rs`），
//! 只 fuzz 最后一段会把「识别阶段就崩」的样本直接放过，而那是用户第一个会撞到的
//! 入口。两种 `ParseOptions`（宽容 / 严格，`JPA-07-004` §15.4）同样都要跑——
//! 严格模式走的是提前终止分支，是崩溃的另一个高发区。
//!
//! 预言机（oracle）的口径写死在这里，避免每个目标各写一套：
//! 本基线抓的是**崩溃类**缺陷（panic / UB / OOM / 超时），不含语义等价性；
//! 「解析结果是否正确」由 golden 断言与 `tests/*.rs` 的验收用例负责
//! （fuzz 里放语义断言的风险是把实现现状当契约，反而锁死正确行为）。

use std::io::Cursor;

use jpa_parser_core::{MemorySink, ParseOptions, Parser, ParserInput};

/// 用同一份字节把三段、两模式各跑一遍。
///
/// 每次调用都重建 `Cursor` / `MemorySink`：三者共用一个游标会让后一段看到
/// 前一段留下的偏移，测到的就不是「同一输入独立解析」而是「游标污染」——
/// 那种失败既不可复现也不对应任何真实调用路径。
pub fn drive(parser: &dyn Parser, data: &[u8]) {
    let _ = parser.detect(&mut Cursor::new(data));

    let lenient = ParseOptions::default();
    // `validate` 的入参是 `&mut dyn ReadSeek`，与 `parse` 的 `ParserInput` 是两条
    // 不同的取数路径；只喂后者就等于没测预检（§7 的体量/结构判定都在这一段）。
    let _ = parser.validate(&mut Cursor::new(data), &lenient);

    for options in [lenient, ParseOptions::strict()] {
        let mut sink = MemorySink::new();
        let _ = parser.parse(ParserInput::memory(data.to_vec()), options, &mut sink);
    }
}
