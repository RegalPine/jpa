//! GC 日志解析吞吐基线（`#[ignore]`：只在 `cargo test --release -- --ignored --nocapture` 时跑）。
//!
//! 解析层是本产品最重的负载，但此前只有正确性用例，没有任何 MB/s 读数，所以「解析变慢了」
//! 无从发现。这里给出两件事：
//!
//! 1. **吞吐读数**：真实 4 MB 夹具（GD-S04）重复拼接到 ~16 MB，打印 MB/s 与 行/s；
//! 2. **线性度哨兵**：输入 ×4 时耗时倍率必须 ≤ 6（与 `docs/reports/baseline/README.md §5`
//!    的复杂度哨兵同口径）。它与机器无关，所以能判红；绝对 MB/s 只打印不判定（本机一次读数
//!    不是门槛，跨机器直接比较没有意义）。
//!
//! 夹具不在场（精简 clone）时跳过而不是失败。
use std::time::Instant;

use jpa_parser_gc_log::{GcLogParser, MemorySink, ParseOptions, Parser, ParserInput};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../tests/fixtures/gclog/GD-S04-jdk21-darwin-arm64-full-gc/raw/gc.log"
);

fn parse_once(text: &str) -> f64 {
    let parser = GcLogParser::new();
    let mut sink = MemorySink::new();
    let started = Instant::now();
    let report = parser
        .parse(
            ParserInput::memory(text.to_string()),
            ParseOptions::default(),
            &mut sink,
        )
        .expect("夹具必须可解析");
    let elapsed = started.elapsed().as_secs_f64();
    std::hint::black_box(&report);
    std::hint::black_box(&sink);
    elapsed
}

/// 取三次中的最小值：吞吐基线关心「能跑多快」，不关心调度抖动。
fn best_of_three(text: &str) -> f64 {
    (0..3)
        .map(|_| parse_once(text))
        .fold(f64::INFINITY, f64::min)
}

#[test]
#[ignore = "吞吐基线：release 档手动跑，见文件头"]
fn gc_log_parse_throughput_is_linear_and_reported() {
    let Ok(base) = std::fs::read_to_string(FIXTURE) else {
        eprintln!("[skip] 夹具不在场：{FIXTURE}");
        return;
    };
    let small = base.clone();
    let large = base.repeat(4);
    let t_small = best_of_three(&small);
    let t_large = best_of_three(&large);
    let mib = |text: &str| text.len() as f64 / (1024.0 * 1024.0);
    let lines = |text: &str| text.lines().count() as f64;
    eprintln!(
        "[throughput:gc-log] {:.1} MiB → {:.3}s = {:.1} MiB/s, {:.0} 行/s",
        mib(&small),
        t_small,
        mib(&small) / t_small,
        lines(&small) / t_small
    );
    eprintln!(
        "[throughput:gc-log] {:.1} MiB → {:.3}s = {:.1} MiB/s, {:.0} 行/s",
        mib(&large),
        t_large,
        mib(&large) / t_large,
        lines(&large) / t_large
    );
    let ratio = t_large / t_small;
    eprintln!("[linearity:gc-log] 输入 ×4 → 耗时 ×{ratio:.2}（上界 ×6）");
    assert!(
        ratio <= 6.0,
        "GC 日志解析退化为超线性：×4 输入耗时 ×{ratio:.2}"
    );
}
