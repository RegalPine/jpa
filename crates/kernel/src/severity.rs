//! 严重度（JPA-02-010 §5.3）。
//!
//! 排序语义：`CRITICAL > HIGH > MEDIUM > LOW > INFO > UNKNOWN`。
//! `UNKNOWN` 显式排在最低位，避免「未定级」在排序中伪装成比 INFO 更严重。

use std::fmt;

use serde::{Deserialize, Serialize};

/// 诊断发现与事件的严重度。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Severity {
    /// 未知/未定级
    #[default]
    Unknown,
    /// 提示性信息
    Info,
    /// 低
    Low,
    /// 中
    Medium,
    /// 高
    High,
    /// 致命
    Critical,
}

impl Severity {
    /// 全部等级，由弱到强。
    pub const ALL: [Severity; 6] = [
        Severity::Unknown,
        Severity::Info,
        Severity::Low,
        Severity::Medium,
        Severity::High,
        Severity::Critical,
    ];

    /// 数值权重（越大越严重），用于阈值比较与排序键。
    pub const fn weight(self) -> u8 {
        match self {
            Severity::Unknown => 0,
            Severity::Info => 1,
            Severity::Low => 2,
            Severity::Medium => 3,
            Severity::High => 4,
            Severity::Critical => 5,
        }
    }

    /// 由权重还原等级，越界回落 `Unknown`。
    pub const fn from_weight(weight: u8) -> Severity {
        match weight {
            1 => Severity::Info,
            2 => Severity::Low,
            3 => Severity::Medium,
            4 => Severity::High,
            5 => Severity::Critical,
            _ => Severity::Unknown,
        }
    }

    /// 规范标签（CLI `--min-severity` 与 JSON 使用）。
    pub const fn label(self) -> &'static str {
        match self {
            Severity::Unknown => "UNKNOWN",
            Severity::Info => "INFO",
            Severity::Low => "LOW",
            Severity::Medium => "MEDIUM",
            Severity::High => "HIGH",
            Severity::Critical => "CRITICAL",
        }
    }

    /// 是否需要用户立即处置。
    pub const fn requires_action(self) -> bool {
        matches!(self, Severity::Critical | Severity::High)
    }

    /// 是否会阻断「诊断结论可对外输出」（JPA-02-010 §5.3：CRITICAL 必须置顶）。
    pub const fn is_blocking(self) -> bool {
        matches!(self, Severity::Critical)
    }

    /// 是否已达给定阈值（含）。`threshold` 为 `Unknown` 时全部通过。
    pub const fn at_least(self, threshold: Severity) -> bool {
        self.weight() >= threshold.weight()
    }

    /// 解析 CLI/配置文件中的严重度字符串，大小写不敏感。
    pub fn parse(input: &str) -> Option<Severity> {
        Self::ALL
            .iter()
            .copied()
            .find(|s| s.label().eq_ignore_ascii_case(input.trim()))
    }
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordering_places_unknown_last() {
        assert!(Severity::Critical > Severity::High);
        assert!(Severity::High > Severity::Medium);
        assert!(Severity::Medium > Severity::Low);
        assert!(Severity::Low > Severity::Info);
        assert!(Severity::Info > Severity::Unknown, "未定级不得伪装成有结论");
        let mut list = [
            Severity::Low,
            Severity::Unknown,
            Severity::Critical,
            Severity::Info,
            Severity::High,
            Severity::Medium,
        ];
        list.sort_unstable();
        assert_eq!(list, Severity::ALL);
    }

    #[test]
    fn weight_roundtrip_and_clamp() {
        for s in Severity::ALL {
            assert_eq!(Severity::from_weight(s.weight()), s);
        }
        assert_eq!(Severity::from_weight(99), Severity::Unknown);
        assert_eq!(Severity::from_weight(0), Severity::Unknown);
        assert_eq!(Severity::ALL.len(), 6, "JPA-02-010 §5.3 要求 6 个等级");
    }

    #[test]
    fn thresholds_and_action_flags() {
        assert!(Severity::Critical.requires_action());
        assert!(Severity::High.requires_action());
        assert!(!Severity::Medium.requires_action());
        assert!(Severity::Critical.is_blocking());
        assert!(!Severity::High.is_blocking());
        assert!(Severity::Medium.at_least(Severity::Medium));
        assert!(Severity::Critical.at_least(Severity::High));
        assert!(!Severity::Low.at_least(Severity::High));
        assert!(
            Severity::Info.at_least(Severity::Unknown),
            "阈值为 UNKNOWN 时不过滤"
        );
    }

    #[test]
    fn parse_is_case_insensitive_and_total() {
        assert_eq!(Severity::parse("critical"), Some(Severity::Critical));
        assert_eq!(Severity::parse("  Medium "), Some(Severity::Medium));
        assert_eq!(Severity::parse("fatal"), None, "非规范标签必须拒绝而非猜测");
        for s in Severity::ALL {
            assert_eq!(Severity::parse(s.label()), Some(s));
        }
    }

    #[test]
    fn serde_uses_screaming_snake_labels() {
        let s = Severity::High;
        let json = serde_json::to_string(&s).unwrap();
        assert_eq!(json, "\"HIGH\"");
        assert_eq!(serde_json::from_str::<Severity>(&json).unwrap(), s);
        assert_eq!(Severity::default(), Severity::Unknown);
        assert_eq!(
            serde_json::to_string(&Severity::default()).unwrap(),
            "\"UNKNOWN\""
        );
    }
}
