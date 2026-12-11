//! 时间戳换算（§6.2 第 7 项），与 `JPA-02-011` 的时间语义对齐。
//!
//! 权威依据：`jdk.jfr.internal.consumer.TimeConverter`，逐行同型：
//!
//! ```java
//! divisor          = chunkHeader.getTicksPerSecond() / 1_000_000_000L;  // 整数除法！
//! convertTimestamp  = startNanos + (long)((ticks - startTicks) / divisor);
//! convertTimespan   = (long)(ticks / divisor);
//! zoneOffset        = (gmtOffset + dst) / 1000 秒
//! ```
//!
//! 两个必须显式处置的边界（Java 侧靠 double 隐式吞掉，Rust 侧不照做就会 panic）：
//! * `ticksPerSecond < 1e9` ⇒ Java 的 `divisor == 0`，double 除法得 `Infinity`，
//!   强转 long 饱和为 `i64::MAX`。本实现给出同等结果并记 [`TimestampQuality::ZeroDivisor`]
//!   异常，绝不静默。
//! * `ticks - startTicks` 为负（跨 chunk 提前写入的事件）⇒ 允许负偏移，
//!   结果按 i64 wrapping 计算并记 `BeforeChunkStart`，供质量报告统计。

use crate::header::ChunkHeader;
use crate::metadata::Metadata;

/// 换算质量标记（进数据质量记录，不得丢弃）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimestampQuality {
    Ok,
    /// `ticksPerSecond / 1e9 == 0`，退化为「tick 即纳秒」的饱和语义。
    ZeroDivisor,
    /// 事件 tick 早于 chunk 起始 tick。
    BeforeChunkStart,
    /// 换算结果溢出 i64（按 wrapping 处理）。
    Overflow,
}

/// 一个 chunk 的时间换算器。
#[derive(Debug, Clone, Copy)]
pub struct TimeConverter {
    pub start_ticks: i64,
    pub start_nanos: i64,
    pub ticks_per_second: i64,
    pub divisor: i64,
    /// `gmtOffset + dst`，单位毫秒（`ChunkParser` 传入 `MetadataReader` 的值）。
    pub offset_millis: i64,
}

impl TimeConverter {
    pub fn new(header: &ChunkHeader, md: &Metadata) -> Self {
        let tps = header.ticks_per_second as i64;
        let divisor = if tps == 0 { 0 } else { tps / 1_000_000_000 };
        Self {
            start_ticks: header.start_ticks as i64,
            start_nanos: header.start_nanos as i64,
            ticks_per_second: tps,
            divisor: divisor.max(0),
            offset_millis: md.gmt_offset + md.dst,
        }
    }

    /// tick → epoch 纳秒。
    pub fn convert_timestamp(&self, ticks: i64) -> (i64, TimestampQuality) {
        let delta = ticks.wrapping_sub(self.start_ticks);
        let mut quality = TimestampQuality::Ok;
        if delta < 0 {
            quality = TimestampQuality::BeforeChunkStart;
        }
        let scaled = if self.divisor == 0 {
            // 与 Java 的 double 语义一致：(long)(x / 0.0) ⇒ 饱和到极值
            if delta == 0 {
                0
            } else if delta > 0 {
                i64::MAX
            } else {
                i64::MIN
            }
        } else {
            delta / self.divisor
        };
        let (nanos, over) = self.start_nanos.overflowing_add(scaled);
        if over {
            quality = TimestampQuality::Overflow;
        } else if quality == TimestampQuality::Ok && self.divisor == 0 {
            quality = TimestampQuality::ZeroDivisor;
        }
        (nanos, quality)
    }

    /// 时长 tick → 纳秒。
    pub fn convert_timespan(&self, ticks: i64) -> (i64, TimestampQuality) {
        if self.divisor == 0 {
            return (
                if ticks == 0 {
                    0
                } else if ticks > 0 {
                    i64::MAX
                } else {
                    i64::MIN
                },
                TimestampQuality::ZeroDivisor,
            );
        }
        (ticks / self.divisor, TimestampQuality::Ok)
    }

    /// 事件区间 [start, end] 的纳秒表示。
    pub fn event_window(&self, start_ticks: i64, duration_ticks: i64) -> (i64, i64) {
        let (s, _) = self.convert_timestamp(start_ticks);
        let (d, _) = self.convert_timespan(duration_ticks);
        (s, s.wrapping_add(d))
    }

    /// 时区偏移秒（`ZoneOffset.ofTotalSeconds(offset / 1000)`）。
    pub fn zone_offset_seconds(&self) -> i32 {
        (self.offset_millis / 1000) as i32
    }

    /// 人类可读 UTC 时间（不引 chrono：自算 epoch 天/秒，够 PoC 报告用）。
    pub fn format_utc(&self, epoch_nanos: i64) -> String {
        let secs = epoch_nanos.div_euclid(1_000_000_000);
        let nanos = epoch_nanos.rem_euclid(1_000_000_000);
        let days = secs.div_euclid(86_400);
        let sod = secs.rem_euclid(86_400);
        let (y, m, d) = civil_from_days(days);
        format!(
            "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:09}Z",
            sod / 3600,
            (sod % 3600) / 60,
            sod % 60,
            nanos
        )
    }
}

/// Howard Hinnant 的 civil_from_days（epoch 1970-01-01），避免引日期依赖。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tc(tps: i64) -> TimeConverter {
        TimeConverter {
            start_ticks: 277_916_667,
            start_nanos: 1_795_876_134_884_637_000,
            ticks_per_second: tps,
            divisor: if tps == 0 { 0 } else { tps / 1_000_000_000 }.max(0),
            offset_millis: 28_800_000,
        }
    }

    #[test]
    fn divisor_is_integer_division_of_ticks_per_second() {
        assert_eq!(tc(1_000_000_000).divisor, 1);
        assert_eq!(tc(2_000_000_000).divisor, 2);
        assert_eq!(tc(10_000_000).divisor, 0, "10MHz 定时器在 Java 侧同样得 0");
    }

    #[test]
    fn zero_ticks_delta_is_chunk_start_nanos() {
        let t = tc(1_000_000_000);
        let (n, q) = t.convert_timestamp(277_916_667);
        assert_eq!(n, 1_795_876_134_884_637_000);
        assert_eq!(q, TimestampQuality::Ok);
    }

    #[test]
    fn positive_delta_is_scaled_by_divisor() {
        let t = tc(2_000_000_000);
        let (n, _) = t.convert_timestamp(277_916_667 + 2_000);
        assert_eq!(n - t.start_nanos, 1_000, "2000 tick / 2 = 1000 ns");
    }

    #[test]
    fn half_gigahertz_truncates_like_java_long_cast() {
        let t = tc(1_500_000_000); // divisor = 1（整数除法 1.5 → 1）
        let (n, _) = t.convert_timestamp(t.start_ticks + 3);
        assert_eq!(n - t.start_nanos, 3, "JDK 的 divisor 精度损失同样存在");
    }

    #[test]
    fn zero_divisor_saturates_and_is_flagged() {
        // startNanos = 0 时才能干净地看到 ZeroDivisor（否则先撞上 i64 溢出）
        let mut t = tc(10_000_000);
        t.start_nanos = 0;
        let (n, q) = t.convert_timestamp(t.start_ticks + 5);
        assert_eq!(q, TimestampQuality::ZeroDivisor);
        assert_eq!(n, i64::MAX, "与 Java (long)Infinity 的饱和结果一致");
        let (n2, q2) = t.convert_timespan(7);
        assert_eq!((n2, q2), (i64::MAX, TimestampQuality::ZeroDivisor));
        let (n3, q3) = t.convert_timespan(-7);
        assert_eq!((n3, q3), (i64::MIN, TimestampQuality::ZeroDivisor));
    }

    #[test]
    fn saturation_on_a_real_start_nanos_is_flagged_as_overflow() {
        // 1.79e18 + 9.22e18 越过 i64：必须记 Overflow，不得静默回绕成负数
        let t = tc(10_000_000);
        let (_, q) = t.convert_timestamp(t.start_ticks + 5);
        assert_eq!(q, TimestampQuality::Overflow);
    }

    #[test]
    fn negative_delta_is_flagged_not_dropped() {
        let t = tc(1_000_000_000);
        let (n, q) = t.convert_timestamp(t.start_ticks - 1_000);
        assert_eq!(q, TimestampQuality::BeforeChunkStart);
        assert_eq!(n, t.start_nanos - 1_000);
    }

    #[test]
    fn timespan_and_timestamp_pair_is_consistent() {
        let t = tc(1_000_000_000);
        let (s, e) = t.event_window(t.start_ticks + 10, 5_000_000);
        assert_eq!(e - s, 5_000_000);
        assert_eq!(s, t.start_nanos + 10);
    }

    #[test]
    fn zone_offset_seconds_from_gmt_plus_dst() {
        let t = tc(1_000_000_000);
        assert_eq!(t.zone_offset_seconds(), 28_800, "东八区");
    }

    #[test]
    fn utc_formatting_matches_known_epoch_instants() {
        let t = tc(1_000_000_000);
        assert_eq!(
            t.format_utc(0),
            "1970-01-01T00:00:00.000000000Z",
            "epoch 0 必须是 Unix 元年"
        );
        assert_eq!(
            t.format_utc(86_400_000_000_000),
            "1970-01-02T00:00:00.000000000Z"
        );
        // 2000-02-29（闰日）与 2026-01-01
        assert_eq!(
            t.format_utc(951_782_400_000_000_000),
            "2000-02-29T00:00:00.000000000Z"
        );
        assert_eq!(
            t.format_utc(1_767_225_600_000_000_000),
            "2026-01-01T00:00:00.000000000Z"
        );
    }

    #[test]
    fn leap_day_arithmetic_is_correct_before_2100() {
        // 2100 不是闰年（Hinnant 算法的世纪规则）
        let t = tc(1_000_000_000);
        assert_eq!(
            t.format_utc(4_133_894_400_000_000_000),
            "2100-12-31T00:00:00.000000000Z"
        );
        // 负 epoch（Unix Z 前）与 1900-01-01
        assert_eq!(
            t.format_utc(-1_000_000_000),
            "1969-12-31T23:59:59.000000000Z"
        );
        assert_eq!(
            t.format_utc(-2_208_988_800_000_000_000),
            "1900-01-01T00:00:00.000000000Z"
        );
    }
}
