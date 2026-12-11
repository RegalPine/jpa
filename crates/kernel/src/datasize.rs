//! 带单位的数据量（JPA-09-003 §8.2）。
//!
//! 内部以字节存储，换算采用 1024 基数并使用 IEC 单位标签（KiB/MiB/…），
//! 避免十进制/二进制混用导致的容量沟通歧义。
//! 序列化采用 `{ "value": n, "unit": "UNIT" }` 形态，禁止裸整数。

use std::fmt;

use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

/// 数据量单位（1024 基数）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DataUnit {
    /// 字节
    Byte,
    /// KiB = 1024 B
    Kibibyte,
    /// MiB = 1024 KiB
    Mebibyte,
    /// GiB = 1024 MiB
    Gibibyte,
    /// TiB = 1024 GiB
    Tebibyte,
    /// PiB = 1024 TiB
    Pebibyte,
}

impl DataUnit {
    /// 该单位对应的字节数。
    pub const fn bytes_per_unit(self) -> u64 {
        match self {
            DataUnit::Byte => 1,
            DataUnit::Kibibyte => 1024,
            DataUnit::Mebibyte => 1024 * 1024,
            DataUnit::Gibibyte => 1024 * 1024 * 1024,
            DataUnit::Tebibyte => 1024 * 1024 * 1024 * 1024,
            DataUnit::Pebibyte => 1024 * 1024 * 1024 * 1024 * 1024,
        }
    }

    /// 单位标签。
    pub const fn label(self) -> &'static str {
        match self {
            DataUnit::Byte => "B",
            DataUnit::Kibibyte => "KiB",
            DataUnit::Mebibyte => "MiB",
            DataUnit::Gibibyte => "GiB",
            DataUnit::Tebibyte => "TiB",
            DataUnit::Pebibyte => "PiB",
        }
    }
}

impl fmt::Display for DataUnit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// 数据量换算错误。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DataSizeError {
    /// 换算结果超出 u64 字节范围。
    #[error("数据量溢出: {value} {unit} 超出 u64 字节可表示范围")]
    Overflow {
        /// 原始数值
        value: u64,
        /// 原始单位
        unit: DataUnit,
    },
}

/// 带单位的数据量。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Debug)]
pub struct DataSize(u64);

impl DataSize {
    /// 零字节。
    pub const ZERO: DataSize = DataSize(0);

    /// 可表示的最大值。
    pub const MAX: DataSize = DataSize(u64::MAX);

    /// 以字节构造。
    pub const fn from_bytes(bytes: u64) -> Self {
        Self(bytes)
    }

    /// 以指定单位构造，溢出返回 [`DataSizeError::Overflow`]。
    pub fn from_unit(value: u64, unit: DataUnit) -> Result<Self, DataSizeError> {
        value
            .checked_mul(unit.bytes_per_unit())
            .map(Self::from_bytes)
            .ok_or(DataSizeError::Overflow { value, unit })
    }

    /// 以 KiB 构造。
    pub fn from_kib(value: u64) -> Result<Self, DataSizeError> {
        Self::from_unit(value, DataUnit::Kibibyte)
    }

    /// 以 MiB 构造。
    pub fn from_mib(value: u64) -> Result<Self, DataSizeError> {
        Self::from_unit(value, DataUnit::Mebibyte)
    }

    /// 字节数。
    pub const fn as_bytes(&self) -> u64 {
        self.0
    }

    /// 换算到指定单位（向下取整）。
    pub const fn as_unit(&self, unit: DataUnit) -> u64 {
        self.0 / unit.bytes_per_unit()
    }

    /// 是否为空。
    pub const fn is_zero(&self) -> bool {
        self.0 == 0
    }

    /// 加法，溢出返回 [`None`]。
    pub const fn checked_add(self, rhs: DataSize) -> Option<DataSize> {
        match self.0.checked_add(rhs.0) {
            Some(b) => Some(DataSize(b)),
            None => None,
        }
    }

    /// 减法（饱和于零）。
    pub const fn saturating_sub(self, rhs: DataSize) -> DataSize {
        DataSize(self.0.saturating_sub(rhs.0))
    }

    /// 是否不小于给定阈值。
    pub const fn at_least(&self, threshold: DataSize) -> bool {
        self.0 >= threshold.0
    }

    /// 选择较大的一个。
    pub const fn max(self, other: DataSize) -> DataSize {
        if other.0 > self.0 {
            other
        } else {
            self
        }
    }

    /// 人类可读形式（1024 基数，最多两位小数）。
    pub fn human(&self) -> String {
        const UNITS: [DataUnit; 5] = [
            DataUnit::Pebibyte,
            DataUnit::Tebibyte,
            DataUnit::Gibibyte,
            DataUnit::Mebibyte,
            DataUnit::Kibibyte,
        ];
        for unit in UNITS {
            let factor = unit.bytes_per_unit();
            if self.0 >= factor {
                let whole = self.0 / factor;
                let frac = (self.0 % factor) * 100 / factor;
                return if frac == 0 {
                    format!("{whole} {unit}")
                } else {
                    format!("{whole}.{frac:02} {unit}")
                };
            }
        }
        format!("{} B", self.0)
    }
}

impl fmt::Display for DataSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.human())
    }
}

impl core::iter::Sum for DataSize {
    fn sum<I: Iterator<Item = DataSize>>(iter: I) -> Self {
        iter.fold(DataSize::ZERO, |acc, d| {
            acc.checked_add(d).unwrap_or(DataSize::MAX)
        })
    }
}

/// 序列化形态：`{ "value": <u64>, "unit": "<UNIT>" }`。
#[derive(Serialize, Deserialize)]
struct DataSizeRepr {
    value: u64,
    unit: DataUnit,
}

impl Serialize for DataSize {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        DataSizeRepr {
            value: self.0,
            unit: DataUnit::Byte,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for DataSize {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ReprVisitor;

        impl<'de> Visitor<'de> for ReprVisitor {
            type Value = DataSize;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("带单位的数据量对象 { value, unit }")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut value: Option<u64> = None;
                let mut unit: Option<DataUnit> = None;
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
                DataSize::from_unit(value, unit).map_err(de::Error::custom)
            }
        }

        deserializer.deserialize_map(ReprVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_base_conversions() {
        assert_eq!(DataSize::from_kib(1).unwrap().as_bytes(), 1024);
        assert_eq!(DataSize::from_mib(1).unwrap().as_bytes(), 1_048_576);
        assert_eq!(
            DataSize::from_bytes(5 * 1024 * 1024).as_unit(DataUnit::Mebibyte),
            5
        );
        assert_eq!(
            DataSize::from_bytes(1023).as_unit(DataUnit::Kibibyte),
            0,
            "不足 1 KiB 向下取整"
        );
    }

    #[test]
    fn overflow_and_saturating_arithmetic() {
        assert!(DataSize::from_unit(u64::MAX, DataUnit::Kibibyte).is_err());
        assert_eq!(
            DataSize::MAX.checked_add(DataSize::from_bytes(1)),
            None,
            "相加溢出必须显式失败"
        );
        assert_eq!(
            DataSize::from_bytes(10).saturating_sub(DataSize::from_bytes(42)),
            DataSize::ZERO
        );
        assert!(DataSize::from_bytes(4096).at_least(DataSize::from_kib(4).unwrap()));
        assert!(!DataSize::from_bytes(4095).at_least(DataSize::from_kib(4).unwrap()));
        assert_eq!(
            DataSize::from_mib(1)
                .unwrap()
                .max(DataSize::from_kib(900).unwrap()),
            DataSize::from_mib(1).unwrap()
        );
    }

    #[test]
    fn human_display_uses_iec_labels() {
        assert_eq!(DataSize::ZERO.human(), "0 B");
        assert_eq!(DataSize::from_bytes(1023).human(), "1023 B");
        assert_eq!(DataSize::from_kib(1).unwrap().human(), "1 KiB");
        assert_eq!(DataSize::from_bytes(1536).human(), "1.50 KiB");
        assert_eq!(DataSize::from_mib(256).unwrap().human(), "256 MiB");
        assert_eq!(
            DataSize::from_unit(1, DataUnit::Tebibyte).unwrap().human(),
            "1 TiB"
        );
        assert_eq!(DataSize::from_bytes(1023).to_string(), "1023 B");
    }

    #[test]
    fn serde_carries_unit_tag_and_roundtrips() {
        let d = DataSize::from_mib(4).unwrap();
        let json = serde_json::to_string(&d).unwrap();
        assert_eq!(json, r#"{"value":4194304,"unit":"BYTE"}"#);
        let back: DataSize = serde_json::from_str(&json).unwrap();
        assert_eq!(back, d);
    }

    #[test]
    fn serde_accepts_other_units_and_rejects_bad_input() {
        let d: DataSize = serde_json::from_str(r#"{"value":2,"unit":"MEBIBYTE"}"#).unwrap();
        assert_eq!(d, DataSize::from_mib(2).unwrap());
        assert!(
            serde_json::from_str::<DataSize>(r#"{"value":2}"#).is_err(),
            "缺单位必须报错"
        );
        assert!(
            serde_json::from_str::<DataSize>(r#"{"value":2,"unit":"MEGABYTE"}"#).is_err(),
            "十进制 MB 不在单位矩阵内"
        );
        let bare = serde_json::from_str::<DataSize>("4194304")
            .err()
            .unwrap()
            .to_string();
        assert!(
            bare.starts_with(
                "invalid type: integer `4194304`, expected 带单位的数据量对象 { value, unit }"
            ),
            "禁止裸整数反序列化，实际报错: {bare}"
        );
    }

    #[test]
    fn sum_is_saturating() {
        let items = [
            DataSize::from_kib(1).unwrap(),
            DataSize::from_kib(3).unwrap(),
        ];
        assert_eq!(items.iter().copied().sum::<DataSize>().as_bytes(), 4096);
        let over = [DataSize::MAX, DataSize::from_bytes(1)];
        assert_eq!(over.iter().copied().sum::<DataSize>(), DataSize::MAX);
    }
}
