//! 时间解析：不引第三方时间库，全部按 JPA-02-011 §5 的口径自己算，
//! 并且**必须同时产出精度**——POC-02 的教训是精度缺失会导致实例被静默合并。

use crate::model::{ClockDomain, ComparableState, EventTimestamp, TimeScale};

/// 公历日 → 自 1970-01-01 起的天数（Howard Hinnant civil_from_days 的逆运算）。
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// 解析 `2026-11-28T22:28:54.922196125+08:00` 或 `2026-11-28T22:28:54.610+0800`
/// 或 `2026-11-28 22:29:04`（无时区，按本地 +08:00 处理并在 uncertainty 里体现）。
///
/// 返回 `(epoch_ns, 小数位数)`；小数位数即该字符串自报的分辨率。
pub fn parse_iso8601(text: &str) -> Option<(i64, usize)> {
    let bytes = text.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let digit = |i: usize| -> Option<i64> {
        bytes[i]
            .is_ascii_digit()
            .then_some((bytes[i] - b'0') as i64)
    };
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let mut v = 0i64;
        for i in r {
            v = v * 10 + digit(i)?;
        }
        Some(v)
    };
    let year = num(0..4)?;
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let month = num(5..7)?;
    let day = num(8..10)?;
    if bytes[10] != b'T' && bytes[10] != b' ' {
        return None;
    }
    if bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let hour = num(11..13)?;
    let min = num(14..16)?;
    let sec = num(17..19)?;

    // 小数秒
    let mut frac_ns = 0i64;
    let mut frac_digits = 0usize;
    let mut i = 19;
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() && frac_digits < 9 {
            frac_ns = frac_ns * 10 + (bytes[i] - b'0') as i64;
            frac_digits += 1;
            i += 1;
        }
        // 超出 9 位的部分丢弃但要继续吃干净，避免把数字当偏移量
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
    }
    for _ in frac_digits..9 {
        frac_ns *= 10;
    }

    // 时区
    let mut offset_sec = 0i64;
    let mut saw_zone = false;
    if i < bytes.len() {
        match bytes[i] {
            b'Z' => {
                saw_zone = true;
            }
            b'+' | b'-' => {
                let sign = if bytes[i] == b'-' { -1 } else { 1 };
                i += 1;
                let rest = &text[i..];
                let (oh, om) = if let Some(colon) = rest.find(':') {
                    (
                        rest[..colon].parse::<i64>().ok()?,
                        rest[colon + 1..].parse::<i64>().ok()?,
                    )
                } else if rest.len() >= 4 {
                    (
                        rest[..2].parse::<i64>().ok()?,
                        rest[2..4].parse::<i64>().ok()?,
                    )
                } else {
                    (rest.parse::<i64>().ok()?, 0)
                };
                offset_sec = sign * (oh * 3600 + om * 60);
                saw_zone = true;
            }
            _ => {}
        }
    }

    let days = days_from_civil(year, month, day);
    let epoch_ns =
        ((days * 86400 + hour * 3600 + min * 60 + sec - offset_sec) * 1_000_000_000) + frac_ns;
    // 无时区时按本机 +08:00 解释（GD-001/GD-002/GD-003 同域产出）：
    // 局部时刻 -> UTC 需要**减去** 8 h，调用方需在不确定度/质量注记里体现这一假设
    if !saw_zone {
        return Some((epoch_ns - 8 * 3600 * 1_000_000_000, frac_digits));
    }
    Some((epoch_ns, frac_digits))
}

/// 解析 ISO-8601 时长（`PT0.001182042S` / `PT1M30.5S`）为纳秒。
pub fn parse_iso_duration_ns(text: &str) -> Option<i64> {
    let rest = text.strip_prefix("PT")?;
    let mut total = 0i64;
    let mut number = String::new();
    for ch in rest.chars() {
        if ch.is_ascii_digit() || ch == '.' {
            number.push(ch);
            continue;
        }
        let value: f64 = number.parse().ok()?;
        number.clear();
        let nanos = match ch {
            'H' => value * 3_600_000_000_000.0,
            'M' => value * 60_000_000_000.0,
            'S' => value * 1_000_000_000.0,
            _ => return None,
        };
        total += nanos.round() as i64;
    }
    Some(total)
}

/// 解析 `[0.003s]` 这种 JVM 相对启动时刻（JDK 统一日志装饰）。
pub fn parse_relative_seconds_ns(text: &str) -> Option<i64> {
    let value: f64 = text.strip_suffix('s')?.parse().ok()?;
    Some((value * 1_000_000_000.0).round() as i64)
}

/// 由 epoch ns 构造时间戳字段。
#[allow(clippy::too_many_arguments)]
pub fn timestamp(
    raw_value: String,
    epoch_ns: i64,
    ns_available: bool,
    scale: TimeScale,
    clock: ClockDomain,
    precision_ns: i64,
    uncertainty_ns: i64,
    collected_at_epoch_ms: i64,
    comparable: ComparableState,
) -> EventTimestamp {
    let event_time_epoch_ms = epoch_ns.div_euclid(1_000_000);
    EventTimestamp {
        event_time_epoch_ms,
        event_time_epoch_ns: ns_available.then_some(epoch_ns),
        raw_value,
        raw_scale: scale,
        clock_domain: clock,
        precision_ns: Some(precision_ns),
        uncertainty_ns: Some(uncertainty_ns),
        collected_at_epoch_ms,
        ingest_lag_ms: collected_at_epoch_ms - event_time_epoch_ms,
        comparable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 跨世纪锚点：Unix 锚点本身与 2000-01-01。
    #[test]
    fn epoch_zero() {
        assert_eq!(parse_iso8601("1970-01-01T00:00:00Z"), Some((0, 0)));
        assert_eq!(
            parse_iso8601("2000-01-01T00:00:00+00:00"),
            Some((946_684_800_000_000_000, 0))
        );
    }

    /// 与 POC-02 实测的 GD-001 采集窗口锚点交叉校验：
    /// 同一时刻的 `+08:00` 与 `+0800` 写法必须得出相同的 epoch。
    #[test]
    fn real_fixture_anchor_agrees_across_zone_spellings() {
        let (a, frac_a) = parse_iso8601("2026-11-28T22:28:54.610+0800").unwrap();
        let (b, frac_b) = parse_iso8601("2026-11-28T22:28:54.610+08:00").unwrap();
        assert_eq!(a, b);
        assert_eq!((frac_a, frac_b), (3, 3));
        assert_eq!(a / 1_000_000, 1_795_876_134_610);
    }

    /// 纳秒小数位数就是来源自报分辨率，不得补零冒充。
    #[test]
    fn fractional_digits_are_preserved_not_padded() {
        let (ns, digits) = parse_iso8601("2026-11-28T22:28:54.922196125+08:00").unwrap();
        assert_eq!(digits, 9);
        assert_eq!(ns, 1_795_876_134_922_196_125);
        let (ms_only, digits3) = parse_iso8601("2026-11-28T22:28:54.922+08:00").unwrap();
        assert_eq!(digits3, 3);
        assert_eq!(ms_only, 1_795_876_134_922_000_000);
    }

    /// 无时区写法按 +08:00 解释（与 GD-003 头部一致），必须体现 8 h 偏移。
    #[test]
    fn naive_local_time_maps_to_plus_eight() {
        let (naive, digits) = parse_iso8601("2026-11-28 22:29:04").unwrap();
        assert_eq!(digits, 0);
        let (explicit, _) = parse_iso8601("2026-11-28T22:29:04+08:00").unwrap();
        assert_eq!(naive, explicit);
    }

    #[test]
    fn iso_duration_and_relative_seconds() {
        assert_eq!(parse_iso_duration_ns("PT0.001182042S"), Some(1_182_042));
        assert_eq!(parse_iso_duration_ns("PT1H30M"), Some(5_400_000_000_000));
        assert_eq!(parse_iso_duration_ns("PT5S"), Some(5_000_000_000));
        assert_eq!(parse_iso_duration_ns("1.2 s"), None);
        assert_eq!(parse_relative_seconds_ns("0.003s"), Some(3_000_000));
        // 单位标签缺失时一律拒解析：按 JPA-09-003 §8.2 禁止裸整数，
        // 把 "0.003" 猜成秒还是毫秒会直接污染时间轴。
        assert_eq!(parse_relative_seconds_ns("0.003"), None);
        assert_eq!(parse_relative_seconds_ns("0.003ms"), None);
    }

    /// 时间字段分离：采集时间不得污染事件时间（§9.5 第 3 条）。
    #[test]
    fn timestamp_keeps_event_and_collection_time_separate() {
        let ts = timestamp(
            "2026-11-28T22:28:54.922196125+08:00".to_string(),
            1_795_876_134_922_196_125,
            true,
            TimeScale::EpochNanos,
            ClockDomain::SystemWallclock,
            1,
            1_000_000,
            1_795_876_135_922,
            ComparableState::Mapped,
        );
        assert_eq!(ts.event_time_epoch_ms, 1_795_876_134_922);
        assert_eq!(ts.event_time_epoch_ns, Some(1_795_876_134_922_196_125));
        assert_eq!(ts.collected_at_epoch_ms, 1_795_876_135_922);
        assert_eq!(ts.ingest_lag_ms, 1000);
        assert_eq!(ts.raw_value, "2026-11-28T22:28:54.922196125+08:00");
    }

    /// ns 不可得时写 None，不抹平为毫秒*1e6（否则精度信息丢失）。
    #[test]
    fn timestamp_marks_missing_nanoseconds() {
        let ts = timestamp(
            "2026-11-28 22:29:04".to_string(),
            1_795_876_144_000_000_000,
            false,
            TimeScale::EpochMillis,
            ClockDomain::SystemWallclock,
            1_000_000_000,
            1_000_000_000,
            1_795_876_200_000,
            ComparableState::Indeterminate,
        );
        assert_eq!(ts.event_time_epoch_ns, None);
        assert_eq!(ts.event_time_epoch_ms, 1_795_876_144_000);
        assert_eq!(ts.comparable, ComparableState::Indeterminate);
    }
}
