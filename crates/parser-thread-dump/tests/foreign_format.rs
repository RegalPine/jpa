//! 跨格式误标负例：OTLP 喂进 Thread Dump 检测器必须仍判「不匹配」。
//!
//! ## 这条断言的出处
//!
//! `JPA-03-009 §16.4`（与统一 Dump 入口的关系）的原文是：
//!
//! > OTLP 离线数据属于统一诊断数据资产体系，但**不应把 Trace 文件错误标记为
//! > HPROF 或 Thread Dump**。
//!
//! P6 计划把这条落成两处工程要求（§Stage 3 detector 条 + §风险表 R-58 行）：
//!
//! 1. `parser-otel` 的判定只用**内容证据 + 必需字段回读**双门槛，歧义时判不识别；
//! 2. **反方向也要有负例**——「把 OTLP 喂进 thread-dump 检测器必须仍判不匹配」。
//!
//! 第 2 条就是本文件。它必须住在 `parser-thread-dump` 而不是 `parser-otel`：
//! 两个检测器**不得共享代码**（否则反例变成同义反复，`crates/data-format/src/lib.rs`
//! 的头注也记了这一点），而本 crate 也不得依赖 `jpa-parser-otel`（架构守护
//! `parser_crates_do_not_reach_each_other_or_the_parser_layer`）。所以这里只按
//! 字节读夹具，判据全用本 crate 自己的 `detect` / `validate` / `parse`。
//!
//! ## 为什么这批负例不是走个过场
//!
//! `OTLP/JSON` 与 Thread Dump 文本同为**文本载体**，而且 OTLP 的 Span 属性里
//! **真的带线程名**（POC-12 导出器写了 `thread.name`）——也就是说「内容里出现线程名」
//! 这种线索在这里必然成立，任何以线程名为判据的写法都会把 Trace 文件误标成
//! Thread Dump。本 crate 的 `detect` 只认三样硬形状（`parser.rs:134-147`）：
//! `Full thread dump` 标题、`java.lang.Thread.State:` 行、以 `"` 开头且含
//! `tid=` / `prio=` / `nid=` 的线程头行。三条都不成立即硬拒绝。
//!
//! ## 防空转
//!
//! 三条 OTLP 负例之外必须有 [`a_real_thread_dump_is_still_claimed`]：否则
//! 「detect 永远返回 Err」也能让前面全绿，而这正是 P3~P5 反复钉的守护空转形态。
//! 该用例用 GD-S07 的 `jstack -l` 真件，断言到证据级别与版本档位，不只是 `Ok`。

use std::io::Cursor;

use jpa_parser_core::{
    DataFormat, DetectEvidence, MemorySink, ParseOptions, Parser, ParserError, ParserInput,
    VersionSupport,
};
use jpa_parser_thread_dump::ThreadDumpParser;

/// GD-P25：OTLP/JSON 真件（146 866 字节，180 条 Span，属性含 `thread.name`）。
const OTLP_JSON: &[u8] = include_bytes!(
    "../../../tests/fixtures/trace/GD-P25-jdk21-otlp-json-spans/raw/otlp-trace.json"
);
/// GD-P26：同一批 Span 的 OTLP/Protobuf 编码（44 812 字节，非 UTF-8）。
const OTLP_PB: &[u8] =
    include_bytes!("../../../tests/fixtures/trace/GD-P26-jdk21-otlp-pb-spans/raw/otlp-trace.pb");
/// GD-P27：负样本集（非法 base64 / 长度不符 id / kind 越界的 JSON）。
const OTLP_NEG: &[u8] = include_bytes!(
    "../../../tests/fixtures/trace/GD-P27-otlp-negative-samples/raw/otlp-negative.json"
);
/// GD-P20：合成件（hex 风格 id，`quality = RAW`，只作承载验证）。
const OTLP_SYNTHETIC: &[u8] =
    include_bytes!("../../../tests/fixtures/trace/GD-P20-synthetic-otlp-spans.json");
/// GD-S07 死锁场景的 `jstack -l` 通道：正对照（必须仍被认领）。
const REAL_THREAD_DUMP: &[u8] = include_bytes!(
    "../../../tests/fixtures/threaddump/GD-S07-jdk21-darwin-arm64-deadlock/raw/thread-dump-l.txt"
);

/// 三件 OTLP 输入（两编码 + 负样本 + 合成件），逐件跑同一组断言。
fn otlp_arms() -> Vec<(&'static str, &'static [u8])> {
    vec![
        ("GD-P25 OTLP/JSON", OTLP_JSON),
        ("GD-P26 OTLP/Protobuf", OTLP_PB),
        ("GD-P27 OTLP 负样本", OTLP_NEG),
        ("GD-P20 OTLP 合成件", OTLP_SYNTHETIC),
    ]
}

/// `detect` 必须是**决定性的拒绝**（`InvalidFormat`），不是「认领了但降级」。
///
/// 差别很实在：返回 `Ok` 而档位是 `Experimental` 时，注册表仍会把文件路由进来，
/// 用户拿到的是一份 0 条线程的「解析成功」报告——§16.4 要禁止的正是这种
/// 「错误标记」而不是显式「我不认识」。
fn detect_rejects_explicitly(label: &str, bytes: &[u8]) {
    let outcome = ThreadDumpParser::new().detect(&mut Cursor::new(bytes.to_vec()));
    match outcome {
        Err(ParserError::InvalidFormat(message)) => {
            assert!(
                message.contains("Full thread dump") && message.contains("§6.1"),
                "{label}：拒绝文案变了就不再是「证据不足」的拒绝（实际：{message}）"
            );
        }
        Err(other) => panic!("{label}：必须报 InvalidFormat，实际 {other}"),
        Ok(detection) => panic!(
            "{label}：被 Thread Dump 检测器认领了（format={:?} evidence={:?} support={:?}）\
             —— §16.4 禁令「不应把 Trace 文件错误标记为 Thread Dump」",
            detection.format, detection.evidence, detection.support
        ),
    }
}

#[test]
fn otlp_json_is_not_claimed_as_a_thread_dump() {
    for (label, bytes) in otlp_arms() {
        detect_rejects_explicitly(label, bytes);
    }
}

/// 拒绝必须贯穿三个入口：`detect` / `validate` / `parse` 一个都不能放行。
///
/// 只钉 `detect` 是不够的——`parse` 有独立入口，若它内部重做判定，误标面就还在。
#[test]
fn otlp_is_rejected_by_validate_and_parse_too() {
    for (label, bytes) in otlp_arms() {
        let validation = ThreadDumpParser::new()
            .validate(&mut Cursor::new(bytes.to_vec()), &ParseOptions::default());
        match validation {
            Err(error) => assert!(
                matches!(error, ParserError::InvalidFormat(_)),
                "{label}：validate 报了别的错误类型 {error}"
            ),
            Ok(result) => assert!(
                !result.ok,
                "{label}：validate 说输入可用，但 detect 已判不是 Thread Dump（两处判定打架）"
            ),
        }

        let mut sink = MemorySink::new();
        let parsed = ThreadDumpParser::new().parse(
            ParserInput::memory(bytes.to_vec()),
            ParseOptions::default(),
            &mut sink,
        );
        match parsed {
            Err(error) => assert!(
                matches!(error, ParserError::InvalidFormat(_)),
                "{label}：parse 必须显式拒绝，实际 {error}"
            ),
            Ok(report) => panic!(
                "{label}：parse 成功了（{} 条记录）——静默交付空结果比报错更糟",
                report.counts.success
            ),
        }
        assert!(sink.records().is_empty(), "{label}：拒绝前不得已经交付记录");
    }
}

/// OTLP 里确实带线程名，但**没有**本 crate 认的三条硬形状标记。
///
/// 这一条钉的是「为什么拒绝得对」而不是重复 `detect` 的判据：两个 marker 是
/// 夹具的客观事实。若哪天 POC 重采导出器把 `java.lang.Thread.State:` 写进了
/// Span 属性，这里会先判红，提醒误标面已经变成真的。
#[test]
fn otlp_arms_carry_thread_names_but_not_dump_markers() {
    let mut saw_thread_name = 0usize;
    for (label, bytes) in otlp_arms() {
        let text = String::from_utf8_lossy(bytes).into_owned();
        assert!(
            !text.contains("Full thread dump"),
            "{label}：出现 `Full thread dump` 标题，reject 断言的前提没了"
        );
        assert!(
            !text.contains("java.lang.Thread.State:"),
            "{label}：出现线程状态行，reject 断言的前提没了"
        );
        // POC-12 导出器用的键是 `jpa.thread` / `jpa.tid`，GD-P20 用的是规范键
        // `thread.name`——两种写法都得算「带线程身份」，只认一种会让这条前提
        // 断言在下一轮采集变化时假判红。
        if text.contains("jpa.thread") || text.contains("thread.name") || text.contains("jpa.tid") {
            saw_thread_name += 1;
        }
    }
    assert!(
        saw_thread_name >= 3,
        "四件里只有 {saw_thread_name} 件带线程属性：负例的说服力来自「有线程名但不是 dump」"
    );
}

/// 防空转：真件必须仍被认领，且证据级别不因上面几条负例的改动而回落。
#[test]
fn a_real_thread_dump_is_still_claimed() {
    let detection = ThreadDumpParser::new()
        .detect(&mut Cursor::new(REAL_THREAD_DUMP.to_vec()))
        .expect("GD-S07 的 jstack -l 必须被认领");
    assert_eq!(detection.format, DataFormat::ThreadDump);
    assert_eq!(
        detection.evidence,
        DetectEvidence::Header,
        "标题行是第 3 级证据；掉到 Content 说明标题识别被顺手改坏"
    );
    assert_eq!(detection.support, VersionSupport::Full);
    assert!(detection.should_parse());

    let mut sink = MemorySink::new();
    let report = ThreadDumpParser::new()
        .parse(
            ParserInput::memory(REAL_THREAD_DUMP.to_vec()),
            ParseOptions::default(),
            &mut sink,
        )
        .expect("真件解析不得失败");
    assert!(report.counts.success > 0, "真件必须解出东西");
    // 本 crate 自己的计数不变量（`src/tests.rs:447` 同一条）：兜底行算 `unknown`
    // 而不算 `success`，是为了不虚报解析成功率——拿 success 单值对账会把那批
    // 兜底行读成「交付丢失」，也就让上面「拒绝 OTLP 不得静默交付」失去核对基准。
    assert_eq!(
        report.counts.success + report.counts.unknown,
        sink.record_count() as u64,
        "报告条数与交付条数不一致"
    );
}

/// `validate` / `parse` 不得因为「输入不是我的格式」而 panic。
///
/// 单字节截断版与 lossy UTF-8 版都跑一遍：pb 臂含非 UTF-8 字节，正是最容易
/// 在 `char` 边界上切片崩掉的一类。
#[test]
fn malformed_and_truncated_otlp_inputs_fail_cleanly() {
    for (_label, bytes) in otlp_arms() {
        for end in [0usize, 1, 7, 4096, bytes.len().saturating_sub(1)] {
            let slice = &bytes[..end.min(bytes.len())];
            let mut sink = MemorySink::new();
            let _ = ThreadDumpParser::new().detect(&mut Cursor::new(slice.to_vec()));
            let _ = ThreadDumpParser::new()
                .validate(&mut Cursor::new(slice.to_vec()), &ParseOptions::strict());
            let _ = ThreadDumpParser::new().parse(
                ParserInput::memory(slice.to_vec()),
                ParseOptions::strict(),
                &mut sink,
            );
        }
    }
}
