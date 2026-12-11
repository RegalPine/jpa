//! Fuzz 回归（P3 计划 §10「发现崩溃一律修 parser 或补边界」）。
//!
//! 三条用例都来自 `cargo +nightly fuzz run` 的真实崩溃现场，不是编造的边界：
//!
//! | 崩溃 | 目标 | 现场 |
//! |---|---|---|
//! | u8 减法下溢 | parse_thread_dump、parse_gc_log | `2026-12-01 $0:44:27`（`$` = 0x24 < `0` = 0x30） |
//! | i64 乘法溢出 | parse_gc_log | 四位年份 > 2262 ⇒ 秒数 ×1e9 超出 `i64` 纳秒上限 |
//! | f64→i64 饱和 + i64 加法溢出 | parse_gc_log | 118 位数字的单调轴 ⇒ `i64::MAX + 1_000_000`（转写见 `crates/parser-gc-log/tests/fuzz_regressions.rs`） |
//!
//! 第一个的根因是 `bool::then_some` 的实参**先求值**：`is_ascii_digit()` 为假时
//! 减法照样执行。这类写法在 `cargo test` 里永远碰不到，因为手写用例的人不会给
//! 时间字段填一个字母——只有 fuzz 会。
//!
//! 崩溃输入原样保存在 `fuzz/artifacts/`（不入库，见 .gitignore），这里转写成
//! 可直接阅读的最小重现。

use jpa_parser_core::{
    parse_duration_with_unit, parse_iso8601, parse_iso8601_with, parse_iso_duration_ns,
    parse_relative_seconds_ns, LogPayload, MemorySink, ParseSink, ParsedBatch, ParsedPayload,
    ParsedRecord, RecordQuality, SourceReference,
};

/// 时间字段里出现非数字字节时不得下溢 panic，且必须判定为「不是时间」。
///
/// 这就是 fuzz 找到的原始输入（66 字节 dump 的日期行）。`$0:44:27` 的 `$` 落在
/// 小时十位上，`digit(11)` 一旦用 `then_some` 就会先算 `0x24 - 0x30`。
#[test]
fn non_ascii_digit_time_fields_reject_without_underflow() {
    for text in [
        "2026-12-01 $0:44:27",
        "2026-12-01T00:44:2!",
        "2026-12-01_00:44:27",
        "2026/12/01 00:44:27",
        "2026-12-0 00:44:27",
        "2026-12-01 00:4 :27",
    ] {
        let with_offset = parse_iso8601_with(text, Some(0));
        assert!(
            with_offset.is_none(),
            "{text:?} 含非数字时间字段，必须拒解析而不是给出结果"
        );
        // 无假定偏移同样不得 panic（epoch 为 None 的路径也走同一套 digit）。
        assert!(parse_iso8601(text).is_none(), "{text:?} 不应被当作绝对时刻");
    }
}

/// 合法输入必须照旧解析成功——防止「为了不崩而一律返回 None」。
#[test]
fn valid_timestamp_still_resolves_after_the_overflow_fix() {
    let instant = parse_iso8601("2026-11-28T22:28:54.610+0800").expect("合法时间必须解析成功");
    assert!(instant.explicit_zone);
    assert_eq!(instant.frac_digits, 3);
    // 2026-11-28T14:28:54.610Z（减 08:00 偏移）
    assert_eq!(instant.epoch_ns, Some(1_795_876_134_610_000_000));
}

/// `i64` 纳秒只能表示到 2262-04-11T23:47:16Z：超出范围必须**不给 epoch**，
/// 而不是回绕成一个 1970 年代的时间（release 构建下不 panic，直接算错）。
#[test]
fn epoch_ns_is_absent_when_nanoseconds_cannot_hold_the_year() {
    // 边界上界：9_223_372_036 s = i64::MAX / 1e9，仍然可表示。
    let last_ok = parse_iso8601("2262-04-11T23:47:16Z").expect("结构合法");
    assert_eq!(last_ok.epoch_ns, Some(9_223_372_036_000_000_000));
    assert!(last_ok.explicit_zone, "时区是显式给出的，只是换算不出纳秒");

    // 再 1 秒就溢出 i64 纳秒。
    for text in [
        "2262-04-11T23:47:17Z",
        "9999-12-31T23:59:59Z",
        "9999-12-31T23:59:59.999999999+08:00",
    ] {
        let instant = parse_iso8601(text).expect("结构合法，仍应返回 Some");
        assert!(
            instant.epoch_ns.is_none(),
            "{text:?} 的纳秒值超出 i64，必须报「算不出」而不是回绕"
        );
    }

    // 下界同理（i64::MIN 纳秒 ≈ 1677-09-21）。
    let early = parse_iso8601("1500-01-01T00:00:00Z").expect("结构合法");
    assert!(early.epoch_ns.is_none(), "早于 1677 年的纳秒同样溢出");
}

/// 假定偏移参与换算时同样不得溢出：偏移本身是 `hours * 3600` 且 `+26` 小时封顶，
/// 真正把结果推到边界的是年份；这里钉死「无显式时区 + 远年份」这条路径。
#[test]
fn assumed_offset_far_future_year_is_also_unrepresentable() {
    let instant = parse_iso8601_with("9999-01-01 00:00:00", Some(28_800)).expect("结构合法");
    assert!(!instant.explicit_zone, "字符串里没有时区");
    assert_eq!(instant.offset_sec, Some(28_800));
    assert!(instant.epoch_ns.is_none());
}

/// `ParsedBatch::push` 是四个解析器的共用出口，一条脏定位不得让它 panic。
///
/// 这是转写回归用例时**新挖出来的第二例 JFR 崩溃**：`parse_jfr` 把 chunk 头里
/// 声明的 `chunkSize=u64::MAX` 原样写进 `SourceReference::byte_length`，于是
/// `sink.rs:101` 的 `offset + byte_length` 在 u64 上溢出（attempt to add with
/// overflow）。修复是两层：汇聚点改饱和加（这里钉住），JFR 侧越界声明不再冒充
/// 覆盖长度（见 `crates/parser-jfr/tests/fuzz_regressions.rs`）。
#[test]
fn batch_span_survives_a_huge_declared_byte_length() {
    let mut source = SourceReference::native("fuzz-loc", "jpa-parser-core", "test");
    source.byte_offset = Some(76);
    source.byte_length = Some(u64::MAX);
    let record = ParsedRecord::new(
        "rec-1",
        source,
        "jfr.Chunk",
        ParsedPayload::Log(LogPayload {
            level: None,
            tags: Vec::new(),
            message: "损坏 chunk 的定位".to_string(),
        }),
        RecordQuality::verified(),
    );

    let mut sink = MemorySink::new();
    let mut batch = ParsedBatch::new(0, jpa_kernel::Timestamp::now());
    batch.push(record);
    sink.write_batch(batch).expect("批写入本身不该失败");

    let written = &sink.batches()[0];
    assert_eq!(written.first_offset, Some(76), "起点按原值保留");
    assert_eq!(
        written.last_offset,
        Some(u64::MAX),
        "终点饱和到 u64::MAX：仍然表示「越界」，但不是回绕出来的小值"
    );
}

/// 三个「数值 × 每单位纳秒」的换算口必须一致地拒绝 `i64` 纳秒装不下的输入。
///
/// 根因不在下游：`f64 as i64` 自 Rust 1.45 起是**饱和**转换，所以修复前
/// `9223372037s` 得到 `i64::MAX`、`nans` 得到 `0`。两者都是「看起来合法」的纳秒值，
/// 会顺着单调轴/时长继续流进 GC 轮转判定（`crates/parser-gc-log/src/parser.rs:516`
/// 的 `attempt to add with overflow` 就是这么炸的）和时间映射。这里钉的是换算口的
/// 边界本身，下游那条崩溃的完整转写见 `crates/parser-gc-log/tests/fuzz_regressions.rs`。
#[test]
fn nanosecond_conversions_reject_values_i64_cannot_hold() {
    // 边界内不得顺手收紧：i64::MAX ns ≈ 9 223 372 036 s。
    assert_eq!(
        parse_relative_seconds_ns("9223372036.000000000s"),
        Some(9_223_372_036_000_000_000)
    );
    assert_eq!(parse_duration_with_unit("0.9s"), Some(900_000_000));
    assert_eq!(parse_duration_with_unit("37833 ns"), Some(37_833));

    for text in [
        "9223372037s",
        "99999999999999999999.117s",
        "infs",
        "nans",
        "-infs",
    ] {
        assert_eq!(
            parse_relative_seconds_ns(text),
            None,
            "{text:?} 换算不出合法 i64 纳秒，必须报「算不出」而不是饱和/归零"
        );
    }
    for text in ["99999999999999999999s", "infs", "nanns", "1e300s", "-infs"] {
        assert_eq!(
            parse_duration_with_unit(text),
            None,
            "{text:?} 不是可表示的时长，不得给出饱和值"
        );
    }
}

/// ISO 时长的逐分量求和不得回绕成一个小正值冒充合法时长。
#[test]
fn iso_duration_components_never_wrap_into_a_small_positive() {
    assert_eq!(
        parse_iso_duration_ns("PT0.001182042S"),
        Some(1_182_042),
        "真实观测值照旧解析"
    );
    assert_eq!(parse_iso_duration_ns("PT1M30.5S"), Some(90_500_000_000));
    for text in [
        "PT99999999999999999999S",
        "PT1e300H",
        "PT9223372036S1H",
        "PTinfs",
    ] {
        assert_eq!(
            parse_iso_duration_ns(text),
            None,
            "{text:?} 的分量或分量之和超出 i64 纳秒，必须整段判「解不出」"
        );
    }
}
