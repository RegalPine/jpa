//! 文本格式的时间口径（JPA-07-004 §9.3、§17；对应 JPA-02-011 §5 的解析侧）。
//!
//! 规范 §20.1 没有这个文件——它是 `gc-log` 与 `thread-dump` 两个模块的共享工具，
//! 放在任一解析器目录下都会让另一个跨目录反向依赖，因此单列并登记差异。
//!
//! 三条纪律：
//! 1. **精度取自来源自报的小数位数**，不得补零冒充纳秒（POC-02 的教训：精度缺失
//!    会让两个实例被静默合并）；
//! 2. **无时区的本地时间不得按 UTC 直接算**——整体偏 8 小时；也不得把 `+08:00`
//!    写死进产品代码，本机偏移经 [`local_offset_sec`] 从系统时区数据求得，
//!    求不到就不归一（宁可缺，不可错）；
//! 3. 单位缺失一律拒解析：`0.003` 到底是秒还是毫秒会直接污染时间轴。

use jpa_kernel::{ClockDomainId, Duration, RawUnit, TimeScale, Timestamp};

use crate::ir::ParsedTimestamp;

/// 公历日 → 自 1970-01-01 起的天数（Howard Hinnant `days_from_civil`）。
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// 一个解析成功的 ISO-8601 时刻。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IsoInstant {
    /// 自 1970-01-01T00:00:00Z 起的纳秒（`None` = 时区无法确定，或换算结果超出
    /// `i64` 纳秒可表示范围（约 1677~2262 年），**不猜**）
    pub epoch_ns: Option<i64>,
    /// 来源自报的小数位数（0 = 只到秒）
    pub frac_digits: usize,
    /// 字符串里是否显式给出时区
    pub explicit_zone: bool,
    /// 实际用于换算的偏移秒（显式给出或本机假定；**两者都不知道时为 `None`**）
    pub offset_sec: Option<i32>,
}

impl IsoInstant {
    /// 自报分辨率对应的纳秒数（`frac_digits = 3` → 1 ms）。
    pub const fn precision_ns(&self) -> i64 {
        match self.frac_digits {
            0 => 1_000_000_000,
            1 => 100_000_000,
            2 => 10_000_000,
            3 => 1_000_000,
            4 => 100_000,
            5 => 10_000,
            6 => 1_000,
            _ => 1,
        }
    }

    /// 时区是否可确定。
    pub const fn is_absolute(&self) -> bool {
        self.epoch_ns.is_some()
    }
}

/// 解析 `2026-11-28T22:28:54.922196125+08:00`、`…+0800`、`…Z`
/// 以及无时区的 `2026-11-28 22:29:04`。
///
/// `assumed_offset_sec` 仅在字符串**没有**时区时使用；传 `None` 表示
/// 「不知道本机偏移」，此时 `epoch_ns` 为 `None`（换算结果不可信就不给）。
pub fn parse_iso8601_with(text: &str, assumed_offset_sec: Option<i32>) -> Option<IsoInstant> {
    let bytes = text.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let digit = |index: usize| -> Option<i64> {
        // 必须写成 `match` 而不是 `is_ascii_digit().then_some(bytes[index] - b'0')`：
        // `then_some` 的实参是先求值的普通表达式，于是字节不是数字时也会算一次减法，
        // 而空格（0x20）这类小于 b'0' 的字节在 u8 上直接下溢 panic（P3 fuzz 的
        // parse_gc_log 与 parse_thread_dump 两个目标都崩在这里）。
        match bytes.get(index) {
            Some(&byte) if byte.is_ascii_digit() => Some(i64::from(byte - b'0')),
            _ => None,
        }
    };
    let number = |range: std::ops::Range<usize>| -> Option<i64> {
        let mut value = 0i64;
        for index in range {
            value = value * 10 + digit(index)?;
        }
        Some(value)
    };
    let year = number(0..4)?;
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let month = number(5..7)?;
    let day = number(8..10)?;
    if bytes[10] != b'T' && bytes[10] != b' ' {
        return None;
    }
    if bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }
    let hour = number(11..13)?;
    let minute = number(14..16)?;
    let second = number(17..19)?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }

    // 小数秒：只取前 9 位，多余位数继续吃干净但不参与换算（避免把数字当偏移量）
    let mut frac_ns = 0i64;
    let mut frac_digits = 0usize;
    let mut index = 19;
    if index < bytes.len() && bytes[index] == b'.' {
        index += 1;
        while index < bytes.len() && bytes[index].is_ascii_digit() && frac_digits < 9 {
            frac_ns = frac_ns * 10 + (bytes[index] - b'0') as i64;
            frac_digits += 1;
            index += 1;
        }
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
    }
    for _ in frac_digits..9 {
        frac_ns *= 10;
    }

    // 时区：要么显式给出（**且后面不留尾巴**），要么按调用方给定的本机偏移
    let mut offset_sec = 0i32;
    let mut explicit_zone = false;
    if index < bytes.len() {
        match bytes[index] {
            // `Z` 必须是最后一个字符：把 "Zextra" 当成 UTC 就是把脏数据洗白
            b'Z' | b'z' if index + 1 == bytes.len() => explicit_zone = true,
            b'+' | b'-' => {
                let sign = if bytes[index] == b'-' { -1 } else { 1 };
                let zone = &text[index + 1..];
                let all_digits = |text: &str| text.chars().all(|ch| ch.is_ascii_digit());
                let (hours, minutes) = if let Some(colon) = zone.find(':') {
                    let head = &zone[..colon];
                    let tail = &zone[colon + 1..];
                    // 允许 +05:45:30 这种三级写法，但秒必须是纯数字
                    let (minutes, seconds) = match tail.find(':') {
                        Some(second_colon) => (
                            tail[..second_colon].parse::<i32>().ok()?,
                            tail[second_colon + 1..].parse::<i32>().ok()?,
                        ),
                        None => (tail.parse::<i32>().ok()?, 0),
                    };
                    if !head.chars().all(|ch| ch.is_ascii_digit())
                        || !tail.chars().all(|ch| ch.is_ascii_digit() || ch == ':')
                    {
                        return None;
                    }
                    if seconds != 0 {
                        // 现实时区没有非整分钟的秒偏移；出现即说明写法不合法
                        return None;
                    }
                    (head.parse::<i32>().ok()?, minutes)
                } else if zone.len() == 4 && all_digits(zone) {
                    (
                        zone[..2].parse::<i32>().ok()?,
                        zone[2..4].parse::<i32>().ok()?,
                    )
                } else if zone.len() == 2 && all_digits(zone) {
                    (zone.parse::<i32>().ok()?, 0)
                } else {
                    // "+0800 extra" 之类一律拒：宁可解析失败，不可把多余字符当偏移
                    return None;
                };
                if hours > 26 || minutes > 59 {
                    return None;
                }
                offset_sec = sign * (hours * 3600 + minutes * 60);
                explicit_zone = true;
            }
            // 尾部有其它字符（如 GC 日志里 `[0.004s][info]` 之后的残留）→ 不是纯时间串
            _ => return None,
        }
    }
    // 无时区且无假定偏移：保留结构但**不给 epoch**（返回 Some，让调用方决定怎么办）
    let applied_offset = if explicit_zone {
        Some(offset_sec)
    } else {
        assumed_offset_sec
    };

    let days = days_from_civil(year, month, day);
    // 全程 checked：`i64` 纳秒只能表示到 2262-04-11，而四位年份最大 9999；
    // 直接乘会在 `days * 86_400 * 1e9` 上溢出（P3 fuzz 的 parse_gc_log 实测）。
    // 溢出与「时区未知」同样不给 epoch_ns，调用方可用 explicit_zone 区分两者。
    let epoch_ns = applied_offset.and_then(|offset| {
        days.checked_mul(86_400)?
            .checked_add(hour.checked_mul(3_600)?)?
            .checked_add(minute.checked_mul(60)?)?
            .checked_add(second)?
            .checked_sub(i64::from(offset))?
            .checked_mul(1_000_000_000)?
            .checked_add(frac_ns)
    });
    Some(IsoInstant {
        epoch_ns,
        frac_digits,
        explicit_zone,
        offset_sec: applied_offset,
    })
}

/// 无假定偏移的解析（时区必须显式给出，否则 `epoch_ns = None`）。
pub fn parse_iso8601(text: &str) -> Option<IsoInstant> {
    parse_iso8601_with(text, None)
}

/// 本机相对 UTC 的秒偏移（TZif 数据，无需第三方时间库）。
///
/// 优先级：`$TZ`（绝对路径或相对 `$TZDIR`）→ `/etc/localtime` → `$TZDIR/UTC`。
/// 最后一档是 POSIX 约定：没有本地时区数据的系统就是 UTC，**这不是猜测**。
///
/// 拿不到就返回 `None`——调用方必须把「不知道」如实传下去，而不是退回写死的
/// `+08:00`：那会让所有无时区时间戳整体偏移，且偏移量随部署环境变化无人察觉。
pub fn local_offset_sec(epoch_ns: i64) -> Option<i32> {
    zoneinfo_source()
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|data| tzif_offset_at(&data, epoch_ns / 1_000_000))
}

/// 定位本机时区数据文件。
fn zoneinfo_source() -> Option<std::path::PathBuf> {
    let tzdir = std::env::var("TZDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("/usr/share/zoneinfo"));
    if let Ok(tz) = std::env::var("TZ") {
        if !tz.is_empty() {
            let absolute = std::path::PathBuf::from(&tz);
            if absolute.is_absolute() && absolute.exists() {
                return Some(absolute);
            }
            let joined = tzdir.join(&tz);
            if joined.exists() {
                return Some(joined);
            }
        }
    }
    let local = std::path::Path::new("/etc/localtime");
    if local.exists() {
        return Some(local.to_path_buf());
    }
    let utc = tzdir.join("UTC");
    utc.exists().then_some(utc)
}

/// TZif v1 块的字节长度（v2+ 的第一块是「给只懂 v1 的读者」的副本）。
fn v1_block_len(data: &[u8]) -> Option<usize> {
    let read = |at: usize| -> Option<usize> {
        usize::try_from(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?)).ok()
    };
    let isut = read(20)?;
    let gmt = read(24)?;
    let leap = read(28)?;
    let time = read(32)?;
    let kind = read(36)?;
    let chars = read(40)?;
    Some(44 + time * 4 + time + kind * 6 + chars + leap * 8 + isut * 4 + gmt * 4)
}

/// 解析 TZif（v1/v2/v3）取给定 Unix 秒的 UTC 偏移。
fn tzif_offset_at(data: &[u8], unix_sec: i64) -> Option<i32> {
    if data.len() < 44 || &data[0..4] != b"TZif" {
        return None;
    }
    let version = data[4];
    // 未知版本号（例如将来的 v4）一律不猜
    if !matches!(version, 0 | b'2'..=b'9') {
        return None;
    }
    let wide = version != 0;
    let mut body = if wide { v1_block_len(data)? } else { 0usize };
    let read_u32 = |at: usize| -> Option<u32> {
        Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
    };
    let read_i32 = |at: usize| -> Option<i32> {
        Some(i32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
    };
    let leap = read_u32(body + 28)? as usize;
    let timecnt = read_u32(body + 32)? as usize;
    let typecnt = read_u32(body + 36)? as usize;
    let charcnt = read_u32(body + 40)? as usize;
    // 防御性上限（§17.3）：损坏的计数不得变成巨量分配
    if timecnt > 10_000 || typecnt > 1_024 || charcnt > 65_536 || leap > 1_024 {
        return None;
    }
    body += 44;
    let time_size = if wide { 8 } else { 4 };
    let times_at = body;
    let kinds_at = times_at + timecnt * time_size;
    let ttinfo_at = kinds_at + timecnt;
    if ttinfo_at + typecnt * 6 > data.len() {
        return None;
    }
    // 早于首条过渡时取第一个 ttinfo（POSIX 约定的兑底）
    let mut offset = read_i32(ttinfo_at)?;
    for position in 0..timecnt {
        let moment = if wide {
            i64::from_be_bytes(
                data.get(times_at + position * 8..times_at + position * 8 + 8)?
                    .try_into()
                    .ok()?,
            )
        } else {
            i64::from(read_i32(times_at + position * 4)?)
        };
        if moment > unix_sec {
            break;
        }
        let kind = usize::from(*data.get(kinds_at + position)?);
        if kind >= typecnt {
            return None;
        }
        offset = read_i32(ttinfo_at + kind * 6)?;
    }
    Some(offset)
}

/// 解析 ISO-8601 时长（`PT0.001182042S` / `PT1M30.5S`）为纳秒。
pub fn parse_iso_duration_ns(text: &str) -> Option<i64> {
    let rest = text.strip_prefix("PT")?;
    if rest.is_empty() {
        return None;
    }
    let mut total = 0i64;
    let mut components = 0usize;
    let mut number = String::new();
    for ch in rest.chars() {
        if ch.is_ascii_digit() || ch == '.' {
            number.push(ch);
            continue;
        }
        let value: f64 = number.parse().ok()?;
        number.clear();
        let nanos = match ch {
            'H' => to_nanos_checked(value, 3_600_000_000_000.0)?,
            'M' => to_nanos_checked(value, 60_000_000_000.0)?,
            'S' => to_nanos_checked(value, 1_000_000_000.0)?,
            _ => return None,
        };
        // 逐分量求和也可能溢出（`PT9223372036S` + `PT1H`）：溢出即整段判「解不出」，
        // 不得回绕成一个小正值冒充合法时长。
        total = total.checked_add(nanos)?;
        components += 1;
    }
    // 没有任何单位就收尾（如 "PT" / "PT1.5"）属于非法时长，不得当成 0
    if number.is_empty() && components > 0 {
        Some(total)
    } else {
        None
    }
}

/// 把「数值 × 每单位纳秒数」换算成 `i64` 纳秒，**不可表示即拒**。
///
/// 原先两处换算都写成 `(value * rate).round() as i64`，而 `f64 → i64` 的 `as`
/// 转换自 Rust 1.45 起是**饱和**的：`9.3e9` 秒会变成 `i64::MAX` 冒充合法单调轴，
/// `nan` 会变成 `0` 冒充「JVM 启动瞬间」。下游全按「这是真值」用它——GC 轮转判定、
/// 双时间轴锚点求差、时长求和，于是 fuzz 挖到的 `parser.rs:516` 溢出只是这条链上
/// 最早炸的一环；release 构建里它不炸，直接把不可表示的输入伪装成合法时间。
///
/// 拒绝而不是饱和，与 `parse_iso8601` 对「年份换算不出 i64 纳秒时不给 epoch」的
/// 口径一致（见 `crates/parser-core/tests/fuzz_regressions.rs`）。
fn to_nanos_checked(value: f64, nanos_per_unit: f64) -> Option<i64> {
    // `inf` / `nan` 都能被 `f64::parse` 接受。NaN 必须先在这里出局：它既不大于上界
    // 也不小于下界，只靠区间判断会漏过去，再经 `as i128` 归零成「合法的 0 ns」。
    if !value.is_finite() {
        return None;
    }
    // 浮点乘法不会 panic，溢出得到 inf，由下一步的有限性检查兜住。
    let scaled = (value * nanos_per_unit).round();
    if !scaled.is_finite() || scaled > i64::MAX as f64 || scaled < i64::MIN as f64 {
        return None;
    }
    // 经 i128 中转：`i64::MAX as f64` 会向上舍入到 2^63，直接 `as i64` 又是饱和。
    i64::try_from(scaled as i128).ok()
}

/// 解析 `[0.003s]` 这种 JVM 相对启动时刻（JDK 统一日志装饰）。
///
/// **必须带 `s` 后缀**：`0.003` 无单位时拒解析，猜秒还是毫秒都会污染时间轴。
/// 超出 `i64` 纳秒可表示范围或非有限的数值同样拒解析（见 `to_nanos_checked`）。
pub fn parse_relative_seconds_ns(text: &str) -> Option<i64> {
    let value: f64 = text.strip_suffix('s')?.parse().ok()?;
    to_nanos_checked(value, 1_000_000_000.0)
}

/// 解析带单位的时长尾巴（`1.556ms` / `37833 ns` / `0.9s`）。
///
/// 数字与单位之间可有可无空格；单位只认 `ns`/`us`/`ms`/`s`，其它一律 `None`。
/// 换算不出 `i64` 纳秒（极大值、`inf`、`nan`）也一律 `None`——「时长未知」有
/// `DURATION_NOT_REPORTED` 兜底，饱和出来的 `i64::MAX` 没有。
pub fn parse_duration_with_unit(text: &str) -> Option<i64> {
    let trimmed = text.trim();
    let (digits, unit_ns) = trimmed
        .strip_suffix("ms")
        .map(|value| (value, 1_000_000i64))
        .or_else(|| trimmed.strip_suffix("ns").map(|value| (value, 1)))
        .or_else(|| trimmed.strip_suffix("us").map(|value| (value, 1_000)))
        .or_else(|| {
            trimmed
                .strip_suffix('s')
                .map(|value| (value, 1_000_000_000))
        })?;
    let value: f64 = digits
        .trim()
        .trim_start_matches('(')
        .trim_end_matches(')')
        .parse()
        .ok()?;
    to_nanos_checked(value, unit_ns as f64)
}

/// 由 ISO 时刻构造 IR 时间戳。
///
/// `raw_unit` 由小数位数决定（§5.2）：无小数按秒、3 位按毫秒、6 位按微秒、
/// 9 位按纳秒——这决定了归一化时是否允许补零。
pub fn to_parsed_timestamp(
    text: &str,
    instant: IsoInstant,
    clock_domain: ClockDomainId,
    scale: TimeScale,
    conversion_note: Option<String>,
) -> ParsedTimestamp {
    let raw_unit = match instant.frac_digits {
        0 => RawUnit::Second,
        1..=3 => RawUnit::Millisecond,
        4..=6 => RawUnit::Microsecond,
        _ => RawUnit::Nanosecond,
    };
    let precision = Duration::from_nanos(instant.precision_ns());
    let normalized = instant.epoch_ns.map(|epoch_ns| {
        Box::new(
            Timestamp::from_raw(epoch_ns, RawUnit::Nanosecond, clock_domain.clone(), scale)
                .with_uncertainty(precision),
        )
    });
    ParsedTimestamp {
        raw: Some(text.to_string()),
        raw_unit,
        normalized,
        precision: Some(precision),
        clock_domain: Some(clock_domain),
        monotonic_nanos: None,
        conversion_note,
    }
}

impl ParsedTimestamp {
    /// 归一后的 epoch 纳秒（未归一为 `None`）。
    pub fn event_epoch_ns(&self) -> Option<i64> {
        self.normalized
            .as_deref()
            .and_then(Timestamp::normalized_nanos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epoch_anchors_are_exact() {
        let zero = parse_iso8601("1970-01-01T00:00:00Z").unwrap();
        assert_eq!(zero.epoch_ns, Some(0));
        assert_eq!(zero.frac_digits, 0);
        let millennium = parse_iso8601("2000-01-01T00:00:00+00:00").unwrap();
        assert_eq!(millennium.epoch_ns, Some(946_684_800_000_000_000));
    }

    /// 同一时刻的两种时区写法必须得出相同 epoch（GD-002/GD-003 混用两种写法）。
    #[test]
    fn zone_spellings_agree() {
        let compact = parse_iso8601("2026-11-28T22:28:54.610+0800").unwrap();
        let colon = parse_iso8601("2026-11-28T22:28:54.610+08:00").unwrap();
        assert_eq!(compact.epoch_ns, colon.epoch_ns);
        assert_eq!(compact.epoch_ns.unwrap() / 1_000_000, 1_795_876_134_610);
    }

    #[test]
    fn fractional_digits_report_precision_not_padding() {
        let nine = parse_iso8601("2026-11-28T22:28:54.922196125+08:00").unwrap();
        assert_eq!(nine.frac_digits, 9);
        assert_eq!(nine.epoch_ns, Some(1_795_876_134_922_196_125));
        assert_eq!(nine.precision_ns(), 1);
        let three = parse_iso8601("2026-11-28T22:28:54.922+08:00").unwrap();
        assert_eq!(three.frac_digits, 3);
        assert_eq!(three.precision_ns(), 1_000_000);
        // 超过 9 位（某些 JDK 打印 10 位）必须被安全吞掉而不是错位
        let ten = parse_iso8601("2026-11-28T22:28:54.9221961259+08:00").unwrap();
        assert_eq!(ten.frac_digits, 9);
        assert_eq!(ten.epoch_ns, nine.epoch_ns);
    }

    /// 无时区且无假定偏移 → 不给 epoch。**不得**为了「有值」而按 UTC 硬算。
    #[test]
    fn naive_time_stays_relative_without_an_assumed_zone() {
        let naive = parse_iso8601("2026-11-28 22:29:04").unwrap();
        assert_eq!(naive.epoch_ns, None);
        assert!(!naive.explicit_zone);
        assert!(!naive.is_absolute());
        // 给出本机偏移后，结果与显式 +08:00 完全一致
        let assumed = parse_iso8601_with("2026-11-28 22:29:04", Some(8 * 3600)).unwrap();
        let explicit = parse_iso8601("2026-11-28T22:29:04+08:00").unwrap();
        assert_eq!(assumed.epoch_ns, explicit.epoch_ns);
    }

    #[test]
    fn trailing_garbage_is_rejected_not_truncated() {
        assert!(parse_iso8601("2026-11-28T22:28:54.610+0800 extra").is_none());
        assert!(parse_iso8601("not a time").is_none());
        assert!(
            parse_iso8601("2026-13-28T22:28:54Z").is_none(),
            "月份越界必须拒解析"
        );
        assert!(
            parse_iso8601("2026-11-32T22:28:54Z").is_none(),
            "日期越界必须拒解析"
        );
    }

    #[test]
    fn durations_need_units_and_known_scales() {
        assert_eq!(parse_iso_duration_ns("PT0.001182042S"), Some(1_182_042));
        assert_eq!(parse_iso_duration_ns("PT1H30M"), Some(5_400_000_000_000));
        assert_eq!(parse_iso_duration_ns("1.2 s"), None);
        assert_eq!(parse_iso_duration_ns("PT"), None, "空时长不得当成 0");
        assert_eq!(parse_relative_seconds_ns("0.003s"), Some(3_000_000));
        assert_eq!(parse_relative_seconds_ns("0.003"), None, "无单位必须拒解析");
        assert_eq!(parse_relative_seconds_ns("0.003ms"), None);
        assert_eq!(parse_duration_with_unit("1.556ms"), Some(1_556_000));
        assert_eq!(parse_duration_with_unit("37833 ns"), Some(37_833));
        assert_eq!(parse_duration_with_unit("0.9s"), Some(900_000_000));
        assert_eq!(parse_duration_with_unit("7"), None);
    }

    /// 本机时区数据可用性：macOS/Linux 上应能解析出整小时或半小时偏移。
    #[test]
    fn local_offset_is_plausible_when_zoneinfo_exists() {
        match local_offset_sec(1_795_876_134_000_000_000) {
            Some(offset) => {
                assert!(
                    offset.abs() <= 14 * 3600,
                    "偏移超出 ±14h 说明解析错位: {offset}"
                );
                assert_eq!(offset % 900, 0, "现实时区都是 15 分钟的整数倍: {offset}");
            }
            None => {
                // 无时区数据也不许假装知道：调用方必须退化成「epoch 未知」
                assert_eq!(parse_iso8601("2026-11-28 22:29:04").unwrap().epoch_ns, None);
            }
        }
    }

    /// 自己拼一个 TZif v2 字节流跑一遍：证明偏移选取逻辑成立，
    /// 不依赖本机时区数据存在（CI 上 `TZ=UTC` 很常见）。
    #[test]
    fn tzif_transitions_select_the_right_offset() {
        // 两个 ttinfo：+00:00 与 +08:00；一个过渡点 2026-01-01
        let typecnt = 2u32;
        let timecnt = 1u32;
        let mut data: Vec<u8> = Vec::new();
        // --- v1 兼容块（全零计数，长度 44）---
        data.extend_from_slice(b"TZif");
        data.push(b'2');
        data.extend_from_slice(&[0u8; 15]);
        for count in [0u32, 0, 0, 0, 0, 0] {
            data.extend_from_slice(&count.to_be_bytes());
        }
        // --- v2 块头 ---
        data.extend_from_slice(b"TZif");
        data.push(b'2');
        data.extend_from_slice(&[0u8; 15]);
        for count in [0u32, 0, 0, timecnt, typecnt, 4] {
            data.extend_from_slice(&count.to_be_bytes());
        }
        // 过渡时刻：2026-01-01T00:00:00Z
        data.extend_from_slice(&1_767_225_600i64.to_be_bytes());
        // 过渡类型：0 → 1
        data.extend_from_slice(&[1u8]);
        // ttinfo：(gmtoff, isdst, desigidx)
        data.extend_from_slice(&0i32.to_be_bytes());
        data.extend_from_slice(&[0, 0]);
        data.extend_from_slice(&(8 * 3600i32).to_be_bytes());
        data.extend_from_slice(&[0, 1]);
        //  abbreviation 字符
        data.extend_from_slice(b"UTC\0");

        assert_eq!(tzif_offset_at(&data, 1_767_225_600 - 1), Some(0));
        assert_eq!(tzif_offset_at(&data, 1_767_225_600), Some(8 * 3600));
        assert_eq!(tzif_offset_at(&data, 4_000_000_000), Some(8 * 3600));
        // 非法输入不得假装成功
        assert_eq!(tzif_offset_at(b"junk", 0), None);
        let mut bogus = vec![0u8; 44];
        bogus[..4].copy_from_slice(b"TZif");
        bogus[4] = 0x99;
        assert_eq!(tzif_offset_at(&bogus, 0), None, "未知版本必须拒");
    }

    #[test]
    fn parsed_timestamp_keeps_raw_and_normalized_apart() {
        let instant = parse_iso8601("2026-11-28T22:28:54.610+08:00").unwrap();
        let stamp = to_parsed_timestamp(
            "2026-11-28T22:28:54.610+08:00",
            instant,
            ClockDomainId::host_wall_clock(),
            TimeScale::Utc,
            None,
        );
        assert_eq!(stamp.raw.as_deref(), Some("2026-11-28T22:28:54.610+08:00"));
        assert_eq!(stamp.raw_unit, RawUnit::Millisecond);
        assert_eq!(stamp.event_epoch_ns(), Some(instant.epoch_ns.unwrap()));
        // 未知时区那条路径必须留下「没有归一值」的事实，而不是 0
        let naive = parse_iso8601("2026-11-28 22:29:04").unwrap();
        let unmapped = to_parsed_timestamp(
            "2026-11-28 22:29:04",
            naive,
            ClockDomainId::host_wall_clock(),
            TimeScale::Utc,
            Some("无时区".to_string()),
        );
        assert!(unmapped.normalized.is_none());
        assert_eq!(unmapped.conversion_note.as_deref(), Some("无时区"));
    }
}
