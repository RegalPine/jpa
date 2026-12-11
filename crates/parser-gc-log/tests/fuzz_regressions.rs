//! Fuzz 回归（P3 计划 §10「发现崩溃一律修 parser 或补边界」，P8 Stage 9 追加）。
//!
//! `parse_gc_log` 目标跑出的崩溃在**轮转判定**这一步：`crates/parser-gc-log/src/parser.rs:516`
//! 写的是 `uptime + ROTATION_TOLERANCE_NS < previous`，而 `uptime` 来自
//! `parse_relative_seconds_ns`——该函数用 `(value * 1e9).round() as i64` 换算，
//! 修复前对**超出 `i64` 纳秒上限**的输入做饱和转换给出 `i64::MAX`。于是
//! `i64::MAX + 1_000_000` 直接 `attempt to add with overflow`。
//!
//! 崩溃现场 6 621 字节（`fuzz/artifacts/parse_gc_log/crash-c4a91ed39cd50812214be290bed287ff88e32ffd`，
//! 该目录不入库），56 行 JDK 21 统一日志。触发点是第 31 行的装饰器单调轴被
//! `ChangeASCIIInt×2 + InsertRepeatedBytes` 改成了 118 位数字（`666…660.117s`），
//! 它前一行是合法的 `0.117s`——**`last_uptime` 只要有值，极大单调轴就必崩**。
//! 因此这里的夹具只留这两行外加一行 `[gc,init] Using G1`（没有可识别的 GC 语法时
//! `classify` 会直接判 `InvalidFormat`，压根走不到轮转判定），其余 53 行与该缺陷无关。
//!
//! 为什么这不只是「debug 才有的 panic」：release 关闭溢出检查时同一行**回绕**成
//! 一个极小（甚至负）的差值，轮转判定方向整个反过来——真正回退了一秒的轮转被判成
//! 「未回退」，而连续的两段被判成轮转。GC 周期的分段一旦错，跨段合并的周期归属
//! 全是错的，且没有任何告警。
//!
//! 同一个根因另有三个更安静的形态，一并钉住：`i64::MAX` 冒充合法单调轴会污染
//! 双时间轴锚点（`normalizer.rs::observe` 的 `wall_ns - uptime_ns` 同样会溢出）、
//! `base + uptime_ns` 会在换算绝对时刻时溢出、而 `nans`/`infs` 会被 `f64::parse`
//! 接受并分别换算成 `0` 与 `i64::MAX`——「凭空给出启动瞬间」比崩溃更像真数据。

use jpa_parser_core::{timeconv, ParsedPayload};
use jpa_parser_gc_log::{
    gc_issue, record_type, GcLogParser, MemorySink, ParseOptions, ParseReport, Parser, ParserInput,
};

/// 崩溃现场第 31 行装饰器里的原始数字串（118 位），逐字保留以证明不是编造的边界。
const CRASH_UPTIME_DIGITS: &str = "66666666666666666666666666666666666666666666666666666666666666666666666666666666666666666666666666666666666666666666666660.117";

fn parse_text(text: &str) -> (ParseReport, MemorySink) {
    let parser = GcLogParser::new();
    let mut sink = MemorySink::new();
    let report = parser
        .parse(
            ParserInput::memory(text.to_string()),
            ParseOptions::default(),
            &mut sink,
        )
        .expect("GC 日志必须可解析");
    (report, sink)
}

/// 该行是否被记成了轮转（轮转的证据面 = `LOG_ROTATION` 告警 + `confidence_limit` 说明）。
fn rotation_reported(report: &ParseReport) -> bool {
    report
        .issues
        .iter()
        .any(|issue| issue.code == gc_issue::LOG_ROTATION)
        || report
            .confidence_limit
            .as_deref()
            .is_some_and(|text| text.contains("轮转"))
}

/// 极大单调轴不得让轮转判定 panic，也不得因此凭空开一个轮转段。
///
/// 关键是**行序**：`last_uptime` 必须是 `Some`（前一行给 `0.117s`），否则
/// `if let Some(previous)` 不成立、修复前的加法根本不执行，用例钉不住崩溃。
#[test]
fn rotation_check_survives_an_unrepresentable_uptime() {
    let text = format!(
        "[2026-12-01T11:44:46.053+0800][0.003s][info][gc,init   ] Using G1\n\
         [2026-12-01T11:44:46.166+0800][0.117s][info][safepoint   ] Safepoint \"G1CollectForAllocation\", Time since last: 47937167 ns, Total: 125958 ns\n\
         [2026-12-01T11:44:46.166+0800][{CRASH_UPTIME_DIGITS}s][info][safepoint   ] Safepoint \"ICBufferFull\", Time since last: 33248167 ns, Total: 125958 ns\n"
    );
    let (report, sink) = parse_text(&text);

    // 修复前 panic 在上面这行；修复后必须正常返回，并且不把离谱值读成轮转。
    assert!(
        !rotation_reported(&report),
        "该行只是数值超出 i64 纳秒，单调轴并未回退，不得凭空开轮转段"
    );
    assert!(
        !sink.records().is_empty(),
        "两行 safepoint 都要有产出（UNPARSED_LINE 兜底也算），零记录说明数据被吞了"
    );
}

/// `i64` 纳秒装不下的单调轴必须判「算不出」，不能饱和成 `i64::MAX` 冒充合法值。
///
/// 这是 `parse_relative_seconds_ns` 的边界本身：饱和转换出的 `i64::MAX` 会往下
/// 流进锚点统计、轮转判定和 `Timestamp::from_raw`，比崩溃更难发现。
#[test]
fn uptime_ns_is_absent_when_nanoseconds_cannot_hold_the_value() {
    // 9_223_372_036 s = i64::MAX / 1e9，仍在范围内；再大就该拒。
    assert_eq!(
        timeconv::parse_relative_seconds_ns("9223372036.000000000s"),
        Some(9_223_372_036_000_000_000),
        "边界内不得顺手收紧"
    );
    for text in ["9223372037s", CRASH_UPTIME_DIGITS, "infs", "nans", "-infs"] {
        assert_eq!(
            timeconv::parse_relative_seconds_ns(text),
            None,
            "{text:?} 换算不出合法的 i64 纳秒，必须报「算不出」而不是饱和/归零"
        );
    }
}

/// 带单位时长同样不得把不可表示的值塞进 `duration_ns`。
///
/// 崩溃现场同一行里的 `Time since last: 47937167 ns` 若被 fuzz 改成 118 位数字，
/// 走的就是这条路（`grammar.rs` 的时长与使用量解析）。
#[test]
fn durations_reject_values_beyond_the_nanosecond_range() {
    assert_eq!(
        timeconv::parse_duration_with_unit("1.556ms"),
        Some(1_556_000),
        "合法时长照旧解析"
    );
    for text in ["99999999999999999999s", "infs", "nanns", "1e300s", "-infs"] {
        assert_eq!(
            timeconv::parse_duration_with_unit(text),
            None,
            "{text:?} 超出 i64 纳秒或非有限，不得给出结果"
        );
    }
}

/// 极大单调轴 + 墙钟并存时不得污染双时间轴锚点，也不得产出饱和出来的绝对时刻。
#[test]
fn an_unrepresentable_uptime_never_poisons_the_time_anchor() {
    let text = format!(
        "[2026-12-01T11:44:46.166+0800][{CRASH_UPTIME_DIGITS}s][info][gc,start    ] GC(0) Pause Young (Normal) (G1 Evacuation Pause)\n\
         [2026-12-01T11:44:46.170+0800][0.121s][info][gc          ] GC(0) Pause Young (Normal) (G1 Evacuation Pause) 10M->2M(192M) 1.556ms\n"
    );
    let (_report, sink) = parse_text(&text);
    let mut examined = 0usize;
    for record in sink.records() {
        let Some(timestamp) = &record.timestamp else {
            continue;
        };
        assert_ne!(
            timestamp.monotonic_nanos,
            Some(i64::MAX),
            "{} 记录上不得挂着饱和出来的 i64::MAX 单调轴",
            record.record_type
        );
        if let Some(normalized) = &timestamp.normalized {
            assert_ne!(
                normalized.raw_value,
                i64::MAX,
                "绝对时刻的原始值不得是饱和出来的边界值"
            );
            examined += 1;
        }
    }
    assert!(
        examined > 0,
        "夹具的第二行有墙钟，必须至少产出一条带绝对时刻的记录，否则本用例什么都没检查"
    );
}

/// 事件载荷里的时间轴也走同一条路：不得出现 `i64::MAX` 单调轴。
#[test]
fn event_payloads_carry_no_saturated_monotonic_axis() {
    let text = format!(
        "[2026-12-01T11:44:46.053+0800][0.003s][info ][gc,init] Using G1\n\
         [2026-12-01T11:44:46.166+0800][{CRASH_UPTIME_DIGITS}s][info ][gc,start] GC(0) Pause Young (Normal) (G1 Evacuation Pause)\n\
         [2026-12-01T11:44:46.170+0800][0.121s][info ][gc      ] GC(0) Pause Young (Normal) (G1 Evacuation Pause) 10M->2M(192M) 1.556ms\n"
    );
    let (_report, sink) = parse_text(&text);
    for record in sink.records() {
        if let ParsedPayload::JvmEvent(event) = &record.payload {
            if let Some(timestamp) = &event.timestamp {
                assert_ne!(
                    timestamp.monotonic_nanos,
                    Some(i64::MAX),
                    "事件 {} 的单调轴被饱和值污染",
                    event.event_name
                );
            }
        }
    }
}

/// 合法输入必须照旧解析成功——防止「为了不崩而一律拒收」。
#[test]
fn valid_gc_log_still_parses_after_the_overflow_fix() {
    let text = "[2026-12-01T11:44:46.053+0800][0.003s][info ][gc,init] Using G1\n\
                [2026-12-01T11:44:46.166+0800][0.117s][info ][gc,start] GC(0) Pause Young (Normal) (G1 Evacuation Pause)\n\
                [2026-12-01T11:44:46.170+0800][0.121s][info ][gc      ] GC(0) Pause Young (Normal) (G1 Evacuation Pause) 10M->2M(192M) 1.556ms\n";
    let (report, sink) = parse_text(text);
    let events: Vec<_> = sink
        .records()
        .into_iter()
        .filter(|record| record.record_type == record_type::GC_EVENT)
        .collect();
    assert_eq!(events.len(), 1, "一行开一行闭，必须合成为恰好一轮 GC");
    assert!(!rotation_reported(&report), "单调轴递增，没有轮转可报");
}

/// 真轮转（单调轴明显回退）仍然要判得出来——修复不得把轮转检测一起削平。
#[test]
fn a_real_rotation_is_still_detected() {
    let text = "[2026-12-01T11:44:46.053+0800][12.000s][info ][gc,start] GC(0) Pause Young (Normal) (G1 Evacuation Pause)\n\
                [2026-12-01T11:44:46.060+0800][12.010s][info ][gc      ] GC(0) Pause Young (Normal) (G1 Evacuation Pause) 10M->2M(192M) 1.556ms\n\
                [2026-12-02T09:00:00.000+0800][0.005s][info ][gc,start] GC(1) Pause Young (Normal) (G1 Evacuation Pause)\n\
                [2026-12-02T09:00:00.020+0800][0.030s][info ][gc      ] GC(1) Pause Young (Normal) (G1 Evacuation Pause) 12M->3M(192M) 2.000ms\n";
    let (report, _sink) = parse_text(text);
    assert!(
        rotation_reported(&report),
        "第二段单调轴从 12.010 s 回到 0.005 s，必须判一次轮转/拼接并披露"
    );
}
