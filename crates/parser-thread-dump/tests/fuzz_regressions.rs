//! Fuzz 回归（P3 计划 §10「发现崩溃一律修 parser 或补边界」）。
//!
//! 崩溃输入是 libFuzzer 在 `parse_thread_dump` 上找到的 **66 字节**输入，
//! 这里逐字节原样转写（现场 `fuzz/artifacts/parse_thread_dump/crash-c7b54a59…`，
//! 该目录不入库，所以转写件就是长期证据）：它的日期行是 `2026-12-01 $0:44:27`，
//! `$`（0x24）落在小时十位上，`looks_like_timestamp` → `parse_iso8601_with` →
//! `digit()` 在 u8 减法上下溢 panic。
//!
//! 根因与修复在 `parser-core/src/timeconv.rs`，但**用例放在本 crate**：这条输入
//! 是走完整的 Thread Dump 路径才炸的，只测 `parse_iso8601` 会漏掉
//! 「detector 把畸形行当时间戳试解析」这个真实调用形态。

use jpa_parser_core::MemorySink;
use jpa_parser_thread_dump::{
    record_type, ParseOptions, Parser, ParserInput, ThreadDumpParser, ThreadHeader,
};

/// fuzz 现场原样：pid 行 + 畸形日期行 + 残缺的 JVM 版本行。
/// 用 `concat!` 而不是 `\` 续行——后者会吃掉下一行的前导空白（B-5d 已踩过）。
const FUZZ_CRASH_INPUT: &str = concat!(
    "93140:\n",
    "2026-12-01 $0:44:27\n",
    "Full thread dump Omixed mode, sharing)\n",
);

fn parse(
    text: &str,
    options: ParseOptions,
) -> (Result<jpa_parser_core::ParseReport, String>, MemorySink) {
    let mut sink = MemorySink::new();
    let result = ThreadDumpParser::new().parse(
        ParserInput::memory(text.as_bytes().to_vec()),
        options,
        &mut sink,
    );
    (result.map_err(|e| e.to_string()), sink)
}

/// 畸形日期行不得 panic；也不能被“救回来”另一种假语义——它是本次 fuzz
/// 暴露的第二个问题：修完溢出后，同一行会顺着 `key:value` 形状被登记成
/// `VM_METADATA(name="2026-12-01 $0", value="44:27")`，把一行残缺时间戳
/// 重解释成“JVM 自述元数据”，比直接丢行更难发现。
#[test]
fn malformed_date_line_from_fuzz_does_not_panic_the_snapshot_split() {
    let (result, sink) = parse(FUZZ_CRASH_INPUT, ParseOptions::default());
    let report = result.expect("畸形日期行不构成格式拒绝：整份输入仍应走完解析");

    assert_eq!(
        report.counts.failed, 0,
        "没有失败记录：只是没有可解析的结构"
    );
    assert!(
        sink.records_of_type(record_type::THREAD_ENTITY).is_empty(),
        "三行残缺输入不得被解析出线程"
    );
    assert!(
        sink.records_of_type(record_type::LOCK_WAIT).is_empty()
            && sink.records_of_type(record_type::LOCK_OWNERSHIP).is_empty(),
        "没有锁行就没有锁证据"
    );
    let meta_names: Vec<&str> = sink
        .records_of_type(record_type::VM_METADATA)
        .iter()
        .filter_map(|record| record.payload.field("name"))
        .collect();
    assert_eq!(
        meta_names,
        vec!["pid"],
        "只有 PID 是 VM 元数据：日期形状的行不得伪装成元数据"
    );
    let logs = sink.records_of_type(record_type::LOG_LINE);
    assert_eq!(logs.len(), 1, "残缺时刻行必须回到原文留存");
    assert!(
        matches!(&logs[0].payload, jpa_parser_core::ParsedPayload::Log(log)
            if log.message.starts_with("2026-12-01")),
        "留存的是那一行时刻原文，实际={:?}",
        logs[0].payload
    );
    assert!(
        sink.records_of_type(record_type::THREAD_DUMP_SNAPSHOT)[0]
            .timestamp
            .is_none(),
        "读不出的时刻不得用近似值填充（§14.1 不得造数）"
    );
}

/// 同一畸形时间字段放进**正常** dump 里：解析器必须继续处理后续线程，
/// 而不是让一行脏数据吃掉整份快照（lenient 与 strict 两种模式都要过）。
#[test]
fn malformed_date_line_does_not_swallow_the_rest_of_the_dump() {
    let text = format!(
        "93140:\n2026-12-01 $0:44:27\nFull thread dump OpenJDK 64-Bit Server VM (21.0.13.1+2-LTS mixed mode, sharing)\n{}",
        concat!(
            "\"worker-1\" #21 daemon prio=5 os_prio=31 tid=0x0000000102038800 nid=0x5a7b runnable [0x000000016b8f2000]\n",
            "   java.lang.Thread.State: RUNNABLE\n",
            "\tat demo.Holder.run(Holder.java:24)\n",
            "\n",
        )
    );
    for options in [ParseOptions::default(), ParseOptions::strict()] {
        let (result, sink) = parse(&text, options);
        result.expect("带畸形日期行的 dump 仍应解析完成");
        assert_eq!(
            sink.records_of_type(record_type::THREAD_ENTITY).len(),
            1,
            "线程必须存活，不被前面的脏行连坐"
        );
    }
}

/// 未闭合的 `[` 不得让线程头崩，也不得“猜”出一个截断的栈地址。
///
/// 这是修复后**复跑**（而非首轮）在 `parse_thread_dump` 上找到的新崩溃（现场
/// `crash-2c75ab67…`，10 727 B）：线程头行尾一个没闭合的 `[` 会让旧写法拿行尾
/// 当右括号，`index + 1 > close` 直接 panic“byte range starts at 239 but ends at 238”。
/// 首轮没暴露它是因为更早的 timeconv 崩溃先把进程打掉了——这条止住了
/// 「修了首轮崩溃就等于零崩溃」那个推论。
#[test]
fn unterminated_bracket_in_thread_header_neither_panics_nor_fabricates() {
    // 三种截断形态：行尾裸 `[`、`[` 后跟非 ASCII 残片、`[` 后是没闭合的地址。
    for line in [
        "\"worker-1\" #21 prio=5 nid=0x2 runnable [",
        "\"worker-1\" #21 prio=5 nid=0x2 runnable [\u{4e2d}\u{6587}",
        "\"worker-1\" #21 prio=5 nid=0x2 runnable [0x000000016b8f2000",
    ] {
        let header = ThreadHeader::parse(line).expect("未闭合中括号不构成头部拒绝");
        assert!(
            header.stack_address.is_none(),
            "截断的括号内容不得当成栈地址：{line:?}"
        );
        assert!(
            header
                .description
                .as_deref()
                .is_some_and(|text| text.contains('[')),
            "截断内容必须原文留在描述里，不能静默丢失：实际={:?}",
            header.description
        );
    }

    // 闭合形态不受影响（防止“为了不崩一律丢弃”）。
    let closed =
        ThreadHeader::parse("\"worker-1\" #21 prio=5 nid=0x2 runnable [0x000000016b8f2000]")
            .expect("正常线程头");
    assert_eq!(
        closed.stack_address.as_deref(),
        Some("0x000000016b8f2000"),
        "闭合的地址仍须完整读出"
    );
    let numbered =
        ThreadHeader::parse("\"worker-1\" #21 prio=5 nid=0x2 runnable [789]").expect("正常线程头");
    assert_eq!(numbered.bracket_id, Some(789));
}

/// 同一形态走完整解析入口：fuzz 现场就是这条路（`Parser::validate` →
/// `ThreadHeader::parse`），两种模式都必须不 panic。
#[test]
fn unterminated_bracket_survives_the_full_parse_in_both_modes() {
    let text = format!(
        "93140:\n2026-12-01 00:44:27\nFull thread dump OpenJDK 64-Bit Server VM (21.0.13.1+2-LTS mixed mode, sharing)\n{}",
        "\"worker-1\" #21 prio=5 tid=0x1 nid=0x2 runnable [\u{4e2d}\n"
    );
    for options in [ParseOptions::default(), ParseOptions::strict()] {
        let (result, sink) = parse(&text, options);
        result.expect("未闭合中括号不得让整份 dump 解析失败");
        assert_eq!(
            sink.records_of_type(record_type::THREAD_ENTITY).len(),
            1,
            "线程仍须入库，只有尾部截断信息不完整"
        );
    }
}

/// P5 基线轮 fuzz 现场（crash-41eac479…，第 3 条）：死锁段里一行恰好是
/// `":`（两字节），旧写法 `trimmed[1..len-2]` 切成 `[1..0]`，panic
/// "byte range starts at 1 but ends at 0"（grammar.rs 的死锁段提取）。
/// 修复后该行被跳过，后续声明行照常入账——种子已入库
/// `fuzz/corpus/parse_thread_dump/`，见 `seed-corpus.sh` 的 P5 段。
#[test]
fn a_bare_quoted_colon_line_inside_a_deadlock_section_never_slices_backwards() {
    let text = format!(
        "93140:\n2026-12-01 00:44:27\nFull thread dump OpenJDK 64-Bit Server VM (21.0.13.1+2-LTS mixed mode, sharing)\n{}",
        concat!(
            "Found one Java-level deadlock:\n",
            "\":\n",
            "\"Thread-2\":\n",
            "waiting to lock <0x000000076ab62248> (a java.lang.Object)\n",
            "which is held by \"Thread-1\"\n",
            "Found 1 deadlock.\n",
        )
    );
    for options in [ParseOptions::default(), ParseOptions::strict()] {
        let (result, sink) = parse(&text, options);
        result.expect("两字节引号冒号行不得让死锁段解析 panic");
        let sections = sink.records_of_type(record_type::DEADLOCK_EVIDENCE);
        assert_eq!(sections.len(), 1, "死锁段仍须产出");
        let names = sections[0]
            .payload
            .field("participants")
            .unwrap_or_default();
        assert!(
            names.contains("Thread-2"),
            "崩溃行之后声明的参与者不受影响：{names:?}"
        );
        assert_eq!(
            sections[0].payload.field("declared_deadlock_count"),
            Some("1"),
            "JVM 自报总数照常读出"
        );
    }
}
