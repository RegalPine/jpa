//! 数据质量状态（JPA-02-011 §6、JPA-09-004 §5.4 能力 7 态）。
//!
//! 七态用于统一「这条数据/能力凭什么被信任」的表达，同时约束置信度上限，
//! 避免推断结果被包装成已验证事实。

use std::fmt;

use serde::{Deserialize, Serialize};

/// 质量/能力状态。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum QualityState {
    /// 未确定：既无证据也无反证
    #[default]
    Unknown,
    /// 不可得：该能力在本环境不存在（例如容器信息读不到）
    Unavailable,
    /// 冲突：多个来源给出互斥结果，需人工裁决
    Conflicted,
    /// 用户提供：由命令行/配置显式给定，未经工具验证
    UserProvided,
    /// 推断：由已知事实推导得出
    Inferred,
    /// 观测：直接读取原始数据得到，但未交叉验证
    Observed,
    /// 已验证：经规范流程或第二来源确认
    Verified,
}

impl QualityState {
    /// 全部状态，由弱到强。
    pub const ALL: [QualityState; 7] = [
        QualityState::Unknown,
        QualityState::Unavailable,
        QualityState::Conflicted,
        QualityState::UserProvided,
        QualityState::Inferred,
        QualityState::Observed,
        QualityState::Verified,
    ];

    /// 该状态允许的最高置信度。推断类不得超过 0.75，避免越级结论。
    pub const fn confidence_cap(self) -> f32 {
        match self {
            QualityState::Verified => 1.0,
            QualityState::Observed => 0.95,
            QualityState::Inferred => 0.75,
            QualityState::UserProvided => 0.70,
            QualityState::Conflicted => 0.50,
            QualityState::Unknown => 0.0,
            QualityState::Unavailable => 0.0,
        }
    }

    /// 是否可作为对外诊断结论的依据。
    pub const fn supports_conclusion(self) -> bool {
        matches!(
            self,
            QualityState::Verified | QualityState::Observed | QualityState::Inferred
        )
    }

    /// 是否需要用户显式确认后才能继续（JPA-05-007 生产环境安全控制）。
    pub const fn requires_confirmation(self) -> bool {
        matches!(self, QualityState::UserProvided | QualityState::Conflicted)
    }

    /// 是否代表「已采集到的直接证据」。
    pub const fn is_direct_evidence(self) -> bool {
        matches!(self, QualityState::Verified | QualityState::Observed)
    }

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            QualityState::Unknown => "UNKNOWN",
            QualityState::Unavailable => "UNAVAILABLE",
            QualityState::Conflicted => "CONFLICTED",
            QualityState::UserProvided => "USER_PROVIDED",
            QualityState::Inferred => "INFERRED",
            QualityState::Observed => "OBSERVED",
            QualityState::Verified => "VERIFIED",
        }
    }

    /// 解析标签，大小写不敏感。
    pub fn parse(input: &str) -> Option<QualityState> {
        Self::ALL
            .iter()
            .copied()
            .find(|s| s.label().eq_ignore_ascii_case(input.trim()))
    }

    /// 把置信度数值裁剪到本状态上限。
    pub const fn apply_cap(self, value: f32) -> f32 {
        let cap = self.confidence_cap();
        if value > cap {
            cap
        } else if value < 0.0 {
            0.0
        } else {
            value
        }
    }
}

impl fmt::Display for QualityState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seven_states_are_total_and_parseable() {
        assert_eq!(QualityState::ALL.len(), 7, "能力/质量必须输出 7 态");
        for s in QualityState::ALL {
            assert_eq!(QualityState::parse(s.label()), Some(s));
            let json = serde_json::to_string(&s).unwrap();
            assert_eq!(json, format!("\"{}\"", s.label()));
            assert_eq!(serde_json::from_str::<QualityState>(&json).unwrap(), s);
        }
        assert_eq!(QualityState::default(), QualityState::Unknown);
        assert_eq!(QualityState::parse("guessed"), None);
    }

    #[test]
    fn confidence_caps_prevent_over_claiming() {
        assert_eq!(QualityState::Verified.confidence_cap(), 1.0);
        assert!(
            QualityState::Inferred.confidence_cap() <= 0.75,
            "推断结果不得伪装成已验证事实"
        );
        assert_eq!(QualityState::Unavailable.confidence_cap(), 0.0);
        assert_eq!(QualityState::Observed.apply_cap(0.99), 0.95);
        assert_eq!(
            QualityState::Verified.apply_cap(0.5),
            0.5,
            "低于上限时不抬升"
        );
        assert_eq!(QualityState::Observed.apply_cap(-1.0), 0.0);
    }

    #[test]
    fn conclusion_and_confirmation_gates() {
        assert!(QualityState::Verified.supports_conclusion());
        assert!(QualityState::Observed.supports_conclusion());
        assert!(QualityState::Inferred.supports_conclusion());
        assert!(
            !QualityState::UserProvided.supports_conclusion(),
            "用户提供的信息未经工具验证，不得独立成结论"
        );
        assert!(!QualityState::Unknown.supports_conclusion());
        assert!(!QualityState::Unavailable.supports_conclusion());
        assert!(QualityState::Conflicted.requires_confirmation());
        assert!(QualityState::UserProvided.requires_confirmation());
        assert!(!QualityState::Verified.requires_confirmation());
        assert!(QualityState::Observed.is_direct_evidence());
        assert!(!QualityState::Inferred.is_direct_evidence());
    }

    #[test]
    fn ordering_is_by_trust_strength() {
        assert!(QualityState::Verified > QualityState::Observed);
        assert!(QualityState::Unknown < QualityState::Inferred);
    }
}
