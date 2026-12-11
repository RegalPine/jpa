//! 带单位的时长类型（JPA-09-003 §8.2：数值必须携带单位，禁止裸整数）。
//!
//! 内部统一以 i64 纳秒存储，所有算术提供 checked 语义，溢出显式报错而非回绕。

use std::fmt;

use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

/// 时长单位。序列化时始终与数值一同出现。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DurationUnit {
    /// 纳秒
    Nanosecond,
    /// 微秒
    Microsecond,
    /// 毫秒
    Millisecond,
    /// 秒
    Second,
    /// 分
    Minute,
    /// 时
    Hour,
    /// 天
    Day,
}

impl DurationUnit {
    /// 该单位对应的纳秒数（1 单位 = ? ns）。
    pub const fn nanos_per_unit(self) -> i64 {
        match self {
            DurationUnit::Nanosecond => 1,
            DurationUnit::Microsecond => 1_000,
            DurationUnit::Millisecond => 1_000_000,
            DurationUnit::Second => 1_000_000_000,
            DurationUnit::Minute => 60_000_000_000,
            DurationUnit::Hour => 3_600_000_000_000,
            DurationUnit::Day => 86_400_000_000_000,
        }
    }

    /// 规范标签，用于 JSON 与 CLI 输出。
    pub const fn label(self) -> &'static str {
        match self {
            DurationUnit::Nanosecond => "ns",
            DurationUnit::Microsecond => "us",
            DurationUnit::Millisecond => "ms",
            DurationUnit::Second => "s",
            DurationUnit::Minute => "m",
            DurationUnit::Hour => "h",
            DurationUnit::Day => "d",
        }
    }
}

impl fmt::Display for DurationUnit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// 时长换算与算术错误。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DurationError {
    /// 换算结果超出 i64 纳秒表示范围。
    #[error("时长溢出: {value} {unit} 超出 i64 纳秒可表示范围")]
    Overflow {
        /// 原始数值
        value: i64,
        /// 原始单位
        unit: DurationUnit,
    },
}

/// 带单位的时长。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Duration {
    nanos: i64,
}

impl Duration {
    /// 零时长。
    pub const ZERO: Duration = Duration { nanos: 0 };

    /// 可表示的最大时长。
    pub const MAX: Duration = Duration { nanos: i64::MAX };

    /// 以纳秒构造。
    pub const fn from_nanos(nanos: i64) -> Self {
        Self { nanos }
    }

    /// 以指定单位构造，溢出返回 [`DurationError::Overflow`]。
    pub fn from_unit(value: i64, unit: DurationUnit) -> Result<Self, DurationError> {
        let factor = unit.nanos_per_unit();
        value
            .checked_mul(factor)
            .map(Self::from_nanos)
            .ok_or(DurationError::Overflow { value, unit })
    }

    /// 以毫秒构造（便捷形式，等价于 `from_unit(v, Millisecond)`）。
    pub fn from_millis(value: i64) -> Result<Self, DurationError> {
        Self::from_unit(value, DurationUnit::Millisecond)
    }

    /// 以秒构造。
    pub fn from_secs(value: i64) -> Result<Self, DurationError> {
        Self::from_unit(value, DurationUnit::Second)
    }

    /// 纳秒值。
    pub const fn as_nanos(&self) -> i64 {
        self.nanos
    }

    /// 微秒值（向零截断）。
    pub const fn as_micros(&self) -> i64 {
        self.nanos / 1_000
    }

    /// 毫秒值（向零截断）。
    pub const fn as_millis(&self) -> i64 {
        self.nanos / 1_000_000
    }

    /// 秒值（向零截断）。
    pub const fn as_secs(&self) -> i64 {
        self.nanos / 1_000_000_000
    }

    /// 换算到指定单位（向零截断）。
    pub const fn as_unit(&self, unit: DurationUnit) -> i64 {
        self.nanos / unit.nanos_per_unit()
    }

    /// 是否为零时长。
    pub const fn is_zero(&self) -> bool {
        self.nanos == 0
    }

    /// 是否为负时长（用于表示时钟回退等异常语义）。
    pub const fn is_negative(&self) -> bool {
        self.nanos < 0
    }

    /// 取绝对值；`i64::MIN` 返回 `None`。
    pub fn abs(self) -> Option<Self> {
        self.nanos.checked_abs().map(Self::from_nanos)
    }

    /// 加法，溢出返回 [`DurationError`]。
    pub fn checked_add(self, rhs: Duration) -> Result<Duration, DurationError> {
        self.nanos
            .checked_add(rhs.nanos)
            .map(Duration::from_nanos)
            .ok_or(DurationError::Overflow {
                value: self.nanos,
                unit: DurationUnit::Nanosecond,
            })
    }

    /// 减法，溢出返回 [`DurationError`]。
    pub fn checked_sub(self, rhs: Duration) -> Result<Duration, DurationError> {
        self.nanos
            .checked_sub(rhs.nanos)
            .map(Duration::from_nanos)
            .ok_or(DurationError::Overflow {
                value: self.nanos,
                unit: DurationUnit::Nanosecond,
            })
    }

    /// 乘以整数，溢出返回 [`DurationError`]。
    pub fn checked_mul(self, factor: i64) -> Result<Duration, DurationError> {
        self.nanos
            .checked_mul(factor)
            .map(Duration::from_nanos)
            .ok_or(DurationError::Overflow {
                value: self.nanos,
                unit: DurationUnit::Nanosecond,
            })
    }

    /// 除以整数，除零与溢出返回 [`DurationError`]。
    pub fn checked_div(self, divisor: i64) -> Result<Duration, DurationError> {
        self.nanos
            .checked_div(divisor)
            .map(Duration::from_nanos)
            .ok_or(DurationError::Overflow {
                value: self.nanos,
                unit: DurationUnit::Nanosecond,
            })
    }

    /// 两时长之差（绝对值），无法取反时返回 [`Duration::MAX`]。
    pub fn delta(self, rhs: Duration) -> Duration {
        match self.checked_sub(rhs) {
            Ok(d) => d.abs().unwrap_or(Duration::MAX),
            Err(_) => Duration::MAX,
        }
    }

    /// 人类可读形式：自动选择最大不超过的量级，保留必要小数位。
    pub fn human(&self) -> String {
        if self.nanos == 0 {
            return "0 ns".to_string();
        }
        let negative = self.nanos < 0;
        let abs = self.nanos.unsigned_abs();
        let table: [(DurationUnit, u64); 6] = [
            (DurationUnit::Day, DurationUnit::Day.nanos_per_unit() as u64),
            (
                DurationUnit::Hour,
                DurationUnit::Hour.nanos_per_unit() as u64,
            ),
            (
                DurationUnit::Minute,
                DurationUnit::Minute.nanos_per_unit() as u64,
            ),
            (
                DurationUnit::Second,
                DurationUnit::Second.nanos_per_unit() as u64,
            ),
            (
                DurationUnit::Millisecond,
                DurationUnit::Millisecond.nanos_per_unit() as u64,
            ),
            (
                DurationUnit::Microsecond,
                DurationUnit::Microsecond.nanos_per_unit() as u64,
            ),
        ];
        for (unit, factor) in table {
            if abs >= factor {
                let whole = abs / factor;
                let frac = (abs % factor) * 1_000 / factor;
                let sign = if negative { "-" } else { "" };
                return if frac == 0 {
                    format!("{sign}{whole} {}", unit.label())
                } else {
                    format!("{sign}{whole}.{frac:03} {}", unit.label())
                };
            }
        }
        let sign = if negative { "-" } else { "" };
        format!("{sign}{abs} ns")
    }
}

impl fmt::Display for Duration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.human())
    }
}

impl fmt::Debug for Duration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Duration({} ns)", self.nanos)
    }
}

/// 序列化形态：`{ "value": <i64>, "unit": "<UNIT>" }`，保证携带单位标签。
#[derive(Serialize, Deserialize)]
struct DurationRepr {
    value: i64,
    unit: DurationUnit,
}

impl Serialize for Duration {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        DurationRepr {
            value: self.nanos,
            unit: DurationUnit::Nanosecond,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Duration {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ReprVisitor;

        impl<'de> Visitor<'de> for ReprVisitor {
            type Value = Duration;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("带单位的时长对象 { value, unit }")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut value: Option<i64> = None;
                let mut unit: Option<DurationUnit> = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "value" => value = Some(map.next_value()?),
                        "unit" => unit = Some(map.next_value()?),
                        other => {
                            return Err(de::Error::unknown_field(other, &["value", "unit"]));
                        }
                    }
                }
                let value = value.ok_or_else(|| de::Error::missing_field("value"))?;
                let unit = unit.ok_or_else(|| de::Error::missing_field("unit"))?;
                Duration::from_unit(value, unit).map_err(|e| de::Error::custom(format!("{e}")))
            }
        }

        deserializer.deserialize_map(ReprVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_conversions_are_exact() {
        assert_eq!(Duration::from_secs(1).unwrap().as_nanos(), 1_000_000_000);
        assert_eq!(
            Duration::from_unit(2, DurationUnit::Millisecond)
                .unwrap()
                .as_nanos(),
            2_000_000
        );
        assert_eq!(
            Duration::from_unit(1, DurationUnit::Day)
                .unwrap()
                .as_unit(DurationUnit::Hour),
            24
        );
        assert_eq!(
            Duration::from_unit(1, DurationUnit::Hour)
                .unwrap()
                .as_micros(),
            3_600_000_000
        );
    }

    #[test]
    fn truncating_accessors_round_toward_zero() {
        let d = Duration::from_nanos(1_999_999_999);
        assert_eq!(d.as_secs(), 1);
        assert_eq!(Duration::from_nanos(-1_500_000).as_millis(), -1);
        assert!(d.delta(Duration::ZERO) < d.checked_add(d).unwrap());
    }

    #[test]
    fn overflow_is_reported_not_wrapped() {
        let err = Duration::from_unit(i64::MAX, DurationUnit::Second).unwrap_err();
        assert!(matches!(err, DurationError::Overflow { .. }));
        assert!(err.to_string().contains("i64"));
        let big = Duration::from_nanos(i64::MAX);
        assert!(big.checked_add(Duration::from_nanos(1)).is_err());
        assert!(big.checked_mul(2).is_err());
        assert!(Duration::from_secs(1).unwrap().checked_div(0).is_err());
        // 边界内可表示
        assert_eq!(
            Duration::from_nanos(i64::MAX).as_nanos(),
            i64::MAX,
            "约 292 年，覆盖诊断场景"
        );
    }

    #[test]
    fn ordering_and_delta() {
        let a = Duration::from_millis(100).unwrap();
        let b = Duration::from_millis(250).unwrap();
        assert!(a < b);
        assert_eq!(b.delta(a), Duration::from_millis(150).unwrap());
        assert_eq!(a.delta(b), b.delta(a), "delta 取绝对差，与方向无关");
        assert_eq!(
            a.checked_sub(b).unwrap().delta(b),
            Duration::from_millis(400).unwrap(),
            "|-150ms - 250ms| = 400ms"
        );
        assert!(Duration::from_nanos(-1).is_negative());
        assert_eq!(
            Duration::from_nanos(-1_000_000).abs(),
            Some(Duration::from_millis(1).unwrap())
        );
    }

    #[test]
    fn serde_carries_unit_tag_and_roundtrips() {
        let d = Duration::from_millis(1500).unwrap();
        let json = serde_json::to_string(&d).unwrap();
        assert!(
            json.contains("\"unit\":\"NANOSECOND\""),
            "序列化必须带单位标签: {json}"
        );
        assert!(json.contains("\"value\":1500000000"));
        let back: Duration = serde_json::from_str(&json).unwrap();
        assert_eq!(back, d);
    }

    #[test]
    fn serde_accepts_non_nanosecond_input() {
        let json = r#"{"value":3,"unit":"SECOND"}"#;
        let d: Duration = serde_json::from_str(json).unwrap();
        assert_eq!(d, Duration::from_secs(3).unwrap());
        let bad = r#"{"value":9223372036854775807,"unit":"DAY"}"#;
        assert!(
            serde_json::from_str::<Duration>(bad).is_err(),
            "越界换算必须报错"
        );
        let missing = r#"{"value":3}"#;
        assert!(
            serde_json::from_str::<Duration>(missing).is_err(),
            "缺单位必须报错"
        );
    }

    #[test]
    fn human_display_picks_scale() {
        assert_eq!(Duration::ZERO.human(), "0 ns");
        assert_eq!(Duration::from_nanos(999).human(), "999 ns");
        assert_eq!(Duration::from_millis(1).unwrap().human(), "1 ms");
        assert_eq!(Duration::from_nanos(1_500_000).human(), "1.500 ms");
        assert_eq!(Duration::from_secs(90).unwrap().human(), "1.500 m");
        assert_eq!(Duration::from_secs(3661).unwrap().human(), "1.016 h");
        assert_eq!(
            Duration::from_unit(2, DurationUnit::Day).unwrap().human(),
            "2 d"
        );
        assert_eq!(Duration::from_nanos(-1_000_000).human(), "-1 ms");
    }
}
