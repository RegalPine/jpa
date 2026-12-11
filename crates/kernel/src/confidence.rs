//! 置信度与置信等级（JPA-02-010 §19.1/§19.2）。
//!
//! 置信度取值域严格限定在 `[0, 1]`，非有限值一律拒绝。
//! 等级边界取 JPA-02-010 §19.2：VERY_HIGH ≥ 0.90、HIGH ≥ 0.75、MEDIUM ≥ 0.50、
//! LOW ≥ 0.25、VERY_LOW < 0.25。

use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// 置信度非法输入。
#[derive(Debug, Clone, PartialEq, Error)]
pub enum ConfidenceError {
    /// 数值超出 `[0, 1]`。
    #[error("置信度越界: {0}，允许范围 [0.0, 1.0]")]
    OutOfRange(f32),
    /// NaN / Inf 不可参与诊断推理。
    #[error("置信度必须是有限数值, 实际为 {0}")]
    NotFinite(String),
}

/// 置信等级（JPA-02-010 §19.2）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ConfidenceLevel {
    /// 极低：< 0.25
    VeryLow,
    /// 低：0.25 ≤ c < 0.50
    Low,
    /// 中：0.50 ≤ c < 0.75
    Medium,
    /// 高：0.75 ≤ c < 0.90
    High,
    /// 极高：≥ 0.90
    VeryHigh,
}

impl ConfidenceLevel {
    /// 该等级的下界（含）。
    pub const fn lower_bound(self) -> f32 {
        match self {
            ConfidenceLevel::VeryLow => 0.0,
            ConfidenceLevel::Low => 0.25,
            ConfidenceLevel::Medium => 0.50,
            ConfidenceLevel::High => 0.75,
            ConfidenceLevel::VeryHigh => 0.90,
        }
    }

    /// 由数值归档等级。调用方需保证 `value` 有限且在取值域内。
    pub fn from_value(value: f32) -> Self {
        if value >= 0.90 {
            ConfidenceLevel::VeryHigh
        } else if value >= 0.75 {
            ConfidenceLevel::High
        } else if value >= 0.50 {
            ConfidenceLevel::Medium
        } else if value >= 0.25 {
            ConfidenceLevel::Low
        } else {
            ConfidenceLevel::VeryLow
        }
    }

    /// 该等级是否足以支撑对外结论（JPA-02-010 §19.1：LOW 以下只能作为线索）。
    pub const fn supports_conclusion(self) -> bool {
        matches!(
            self,
            ConfidenceLevel::Medium | ConfidenceLevel::High | ConfidenceLevel::VeryHigh
        )
    }

    /// 等级标签。
    pub const fn label(self) -> &'static str {
        match self {
            ConfidenceLevel::VeryLow => "VERY_LOW",
            ConfidenceLevel::Low => "LOW",
            ConfidenceLevel::Medium => "MEDIUM",
            ConfidenceLevel::High => "HIGH",
            ConfidenceLevel::VeryHigh => "VERY_HIGH",
        }
    }
}

impl fmt::Display for ConfidenceLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// 归一化置信度。
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct Confidence(f32);

impl Eq for Confidence {}

impl core::hash::Hash for Confidence {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        self.0.to_bits().hash(state);
    }
}

impl Confidence {
    /// 零置信度。
    pub const ZERO: Confidence = Confidence(0.0);

    /// 完全置信。
    pub const CERTAIN: Confidence = Confidence(1.0);

    /// 构造并校验取值域。
    pub fn new(value: f32) -> Result<Self, ConfidenceError> {
        if !value.is_finite() {
            return Err(ConfidenceError::NotFinite(format!("{value}")));
        }
        if !(0.0..=1.0).contains(&value) {
            return Err(ConfidenceError::OutOfRange(value));
        }
        Ok(Self(value))
    }

    /// 构造失败时回落到给定等级下界，用于「宁可低报」的解析容错路径。
    pub fn new_or_level(value: f32, fallback: ConfidenceLevel) -> Self {
        Self::new(value).unwrap_or_else(|_| Confidence(Self::clamp(fallback.lower_bound())))
    }

    /// 把任意数值夹到 `[0, 1]`。
    pub const fn clamp(value: f32) -> f32 {
        if value < 0.0 {
            0.0
        } else if value > 1.0 {
            1.0
        } else {
            value
        }
    }

    /// 原始数值。
    pub const fn value(&self) -> f32 {
        self.0
    }

    /// 归档等级。
    pub fn level(&self) -> ConfidenceLevel {
        ConfidenceLevel::from_value(self.0)
    }

    /// 是否足以支撑对外结论。
    pub fn supports_conclusion(&self) -> bool {
        self.level().supports_conclusion()
    }

    /// 取两者中较弱的一个：多证据串联时置信度不得高于最弱环节。
    pub fn weakest(self, other: Confidence) -> Confidence {
        if self.0 <= other.0 {
            self
        } else {
            other
        }
    }

    /// 独立证据合并（noisy-OR）：`a + b - a*b`，结果仍受取值域约束。
    pub fn combine_independent(self, other: Confidence) -> Confidence {
        Confidence(self.0 + other.0 - self.0 * other.0)
    }

    /// 相对缩放，用于按质量状态打折。
    pub fn scaled(self, factor: f32) -> Result<Confidence, ConfidenceError> {
        Confidence::new(self.0 * factor)
    }
}

impl fmt::Display for Confidence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.2} ({})", self.0, self.level())
    }
}

/// 序列化形态：`{ "value": 0.82, "level": "HIGH" }`，等级冗余写出以便人工阅读。
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfidenceRepr {
    value: f32,
    level: ConfidenceLevel,
}

impl Serialize for Confidence {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        ConfidenceRepr {
            value: self.0,
            level: self.level(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Confidence {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let repr = ConfidenceRepr::deserialize(deserializer)?;
        let c = Confidence::new(repr.value).map_err(serde::de::Error::custom)?;
        if c.level() != repr.level {
            return Err(serde::de::Error::custom(format!(
                "置信度等级与数值不一致: value={} 应为 {}, 实际 {}",
                repr.value,
                c.level(),
                repr.level
            )));
        }
        Ok(c)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn value_domain_is_enforced() {
        assert!(Confidence::new(0.0).is_ok());
        assert!(Confidence::new(1.0).is_ok());
        assert_eq!(
            Confidence::new(-0.001).unwrap_err(),
            ConfidenceError::OutOfRange(-0.001)
        );
        let above = Confidence::new(1.000_1).unwrap_err();
        assert!(matches!(above, ConfidenceError::OutOfRange(_)));
        assert_eq!(above, ConfidenceError::OutOfRange(1.000_1));
        assert!(matches!(
            Confidence::new(f32::NAN).unwrap_err(),
            ConfidenceError::NotFinite(_)
        ));
        assert!(matches!(
            Confidence::new(f32::INFINITY).unwrap_err(),
            ConfidenceError::NotFinite(_)
        ));
    }

    #[test]
    fn level_boundaries_follow_spec() {
        let cases = [
            (0.0, ConfidenceLevel::VeryLow),
            (0.249_99, ConfidenceLevel::VeryLow),
            (0.25, ConfidenceLevel::Low),
            (0.499_9, ConfidenceLevel::Low),
            (0.50, ConfidenceLevel::Medium),
            (0.749_9, ConfidenceLevel::Medium),
            (0.75, ConfidenceLevel::High),
            (0.899_9, ConfidenceLevel::High),
            (0.90, ConfidenceLevel::VeryHigh),
            (1.0, ConfidenceLevel::VeryHigh),
        ];
        for (value, expected) in cases {
            let c = Confidence::new(value).unwrap();
            assert_eq!(c.level(), expected, "value={value}");
            assert_eq!(c.value(), value);
        }
    }

    #[test]
    fn only_medium_and_above_support_conclusions() {
        assert!(!Confidence::new(0.3).unwrap().supports_conclusion());
        assert!(Confidence::new(0.5).unwrap().supports_conclusion());
        assert!(Confidence::new(0.95).unwrap().supports_conclusion());
        assert_eq!(
            ConfidenceLevel::from_value(0.6).lower_bound(),
            0.50,
            "等级下界可回查"
        );
    }

    #[test]
    fn combination_never_exceeds_strongest_claim() {
        let a = Confidence::new(0.6).unwrap();
        let b = Confidence::new(0.7).unwrap();
        assert_eq!(a.weakest(b), a);
        let merged = a.combine_independent(b);
        assert!(
            (merged.value() - 0.88).abs() < 1e-6,
            "noisy-OR 0.6⊕0.7=0.88"
        );
        assert!(merged.value() <= 1.0);
        assert_eq!(
            Confidence::CERTAIN.combine_independent(b),
            Confidence::CERTAIN
        );
        assert!(a.scaled(1.5).is_ok());
        // f32 乘法存在舍入误差：0.6×1.5 得 0.90000004，只能按容差断言
        assert!(
            (a.scaled(1.5).unwrap().value() - 0.9).abs() < 1e-6,
            "缩放后期望 0.9，实为 {}",
            a.scaled(1.5).unwrap().value()
        );
    }

    #[test]
    fn serde_is_self_describing_and_consistent() {
        let c = Confidence::new(0.82).unwrap();
        let json = serde_json::to_string(&c).unwrap();
        assert_eq!(json, r#"{"value":0.82,"level":"HIGH"}"#);
        assert_eq!(serde_json::from_str::<Confidence>(&json).unwrap(), c);
        let inconsistent = r#"{"value":0.82,"level":"LOW"}"#;
        assert!(
            serde_json::from_str::<Confidence>(inconsistent).is_err(),
            "等级与数值矛盾必须报错，避免前端误读"
        );
        assert!(
            serde_json::from_str::<Confidence>("0.82").is_err(),
            "禁止裸数值"
        );
    }

    #[test]
    fn display_carries_both_number_and_label() {
        assert_eq!(
            Confidence::new(0.9).unwrap().to_string(),
            "0.90 (VERY_HIGH)"
        );
        assert_eq!(Confidence::ZERO.to_string(), "0.00 (VERY_LOW)");
    }
}
