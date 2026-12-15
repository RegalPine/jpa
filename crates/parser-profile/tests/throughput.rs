//! CPU Profile（collapsed）解析吞吐基线（`#[ignore]`：`cargo test --release -- --ignored --nocapture`）。
//!
//! 口径同 `crates/parser-gc-log/tests/throughput.rs`：绝对 MB/s 只打印，线性度（×4 输入
//! 耗时 ≤ ×6）判定。输入是合成的 collapsed：固定词表里取帧、深度 8~24、权重递增，
//! 不依赖仓库夹具，任何 clone 都能跑。
use std::fmt::Write as _;
use std::time::Instant;

use jpa_parser_profile::{MemorySink, ParseOptions, Parser, ParserInput, ProfileParser};

fn synthetic_collapsed(lines: usize) -> String {
    const FRAMES: [&str; 12] = [
        "java.lang.Thread.run",
        "com.example.service.OrderService.place",
        "com.example.service.OrderService.validate",
        "com.example.repo.OrderRepository.save",
        "org.springframework.web.servlet.DispatcherServlet.doDispatch",
        "io.netty.channel.nio.NioEventLoop.run",
        "java.util.HashMap.put",
        "java.util.concurrent.ThreadPoolExecutor.runWorker",
        "com.mysql.cj.jdbc.ClientPreparedStatement.execute",
        "sun.nio.ch.EPoll.wait",
        "java.lang.String.hashCode",
        "com.fasterxml.jackson.databind.ObjectMapper.writeValue",
    ];
    let mut out = String::with_capacity(lines * 220);
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    for index in 0..lines {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let depth = 8 + (state >> 59) as usize % 17;
        for level in 0..depth {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            if level > 0 {
                out.push(';');
            }
            out.push_str(FRAMES[(state >> 33) as usize % FRAMES.len()]);
        }
        // 叶帧带行号后缀的形态也要覆盖，否则帧分类的快路径会被高估。
        let _ = writeln!(out, ";Leaf{}.run {}", index % 997, 1 + index % 50);
    }
    out
}

fn parse_once(text: &str) -> f64 {
    let parser = ProfileParser::new();
    let mut sink = MemorySink::new();
    let started = Instant::now();
    let report = parser
        .parse(
            ParserInput::memory(text.to_string()),
            ParseOptions::default(),
            &mut sink,
        )
        .expect("合成 collapsed 必须可解析");
    let elapsed = started.elapsed().as_secs_f64();
    std::hint::black_box(&report);
    std::hint::black_box(&sink);
    elapsed
}

fn best_of_three(text: &str) -> f64 {
    (0..3)
        .map(|_| parse_once(text))
        .fold(f64::INFINITY, f64::min)
}

#[test]
#[ignore = "吞吐基线：release 档手动跑，见文件头"]
fn profile_parse_throughput_is_linear_and_reported() {
    let small = synthetic_collapsed(50_000);
    let large = synthetic_collapsed(200_000);
    let t_small = best_of_three(&small);
    let t_large = best_of_three(&large);
    let mib = |text: &str| text.len() as f64 / (1024.0 * 1024.0);
    for (text, seconds, lines) in [(&small, t_small, 50_000.0), (&large, t_large, 200_000.0)] {
        eprintln!(
            "[throughput:profile] {:.1} MiB → {:.3}s = {:.1} MiB/s, {:.0} 行/s",
            mib(text),
            seconds,
            mib(text) / seconds,
            lines / seconds
        );
    }
    let ratio = t_large / t_small;
    eprintln!("[linearity:profile] 输入 ×4 → 耗时 ×{ratio:.2}（上界 ×6）");
    assert!(
        ratio <= 6.0,
        "Profile 解析退化为超线性：×4 输入耗时 ×{ratio:.2}"
    );
}
