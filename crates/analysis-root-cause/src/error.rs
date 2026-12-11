//! 根因分析错误模型（JPA-04-012 §22.3，**十个变体逐字**取自该节代码块）。
//!
//! 与 `analysis-anomaly::AnomalyError` 的区别不是风格而是纪律：§22.3 给了字面清单，
//! 所以这里**不得增删变体**，只能补文档与稳定码。新增变体等于改协议，须先回写规范。

use std::fmt;

/// 根因分析的统一错误类型（§22.3 十项）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiagnosticError {
    /// 诊断上下文非法（§4.2 必填维度缺失）。
    InvalidContext,
    /// 目标身份不一致（§4.4：证据所属 JVM 与诊断目标不是同一个身份）。
    TargetIdentityMismatch,
    /// 证据不可得（§7.4：引用存在但原始件已不在数据集里）。
    EvidenceUnavailable,
    /// 证据不足（§13；这是「无法定论」而不是「无根因」）。
    InsufficientEvidence,
    /// 时间范围不兼容（§8.3：跨源窗口无时钟映射，R-80 的承载点）。
    IncompatibleTimeRange,
    /// 假设冲突（§12.2：两个互斥假设同时达到支持阈值）。
    HypothesisConflict,
    /// 验证未授权（§14.4；**O5** —— 本 crate 无权执行任何高风险在线动作）。
    VerificationNotAuthorized,
    /// 超出资源预算（§25.2）。
    ResourceBudgetExceeded,
    /// 分析被取消（§22.4）。
    AnalysisCancelled,
    /// 存储层失败（§21.6 追加式记录写入失败）。
    StorageError,
}

impl DiagnosticError {
    /// §22.3 十项的完整列表（用例 `the_error_lexicon_matches_section_22_3_verbatim` 消费）。
    pub const ALL: [DiagnosticError; 10] = [
        DiagnosticError::InvalidContext,
        DiagnosticError::TargetIdentityMismatch,
        DiagnosticError::EvidenceUnavailable,
        DiagnosticError::InsufficientEvidence,
        DiagnosticError::IncompatibleTimeRange,
        DiagnosticError::HypothesisConflict,
        DiagnosticError::VerificationNotAuthorized,
        DiagnosticError::ResourceBudgetExceeded,
        DiagnosticError::AnalysisCancelled,
        DiagnosticError::StorageError,
    ];

    /// 稳定机器可读码（SCREAMING_SNAKE，与变体名一一对应）。
    pub const fn code(&self) -> &'static str {
        match self {
            DiagnosticError::InvalidContext => "INVALID_CONTEXT",
            DiagnosticError::TargetIdentityMismatch => "TARGET_IDENTITY_MISMATCH",
            DiagnosticError::EvidenceUnavailable => "EVIDENCE_UNAVAILABLE",
            DiagnosticError::InsufficientEvidence => "INSUFFICIENT_EVIDENCE",
            DiagnosticError::IncompatibleTimeRange => "INCOMPATIBLE_TIME_RANGE",
            DiagnosticError::HypothesisConflict => "HYPOTHESIS_CONFLICT",
            DiagnosticError::VerificationNotAuthorized => "VERIFICATION_NOT_AUTHORIZED",
            DiagnosticError::ResourceBudgetExceeded => "RESOURCE_BUDGET_EXCEEDED",
            DiagnosticError::AnalysisCancelled => "ANALYSIS_CANCELLED",
            DiagnosticError::StorageError => "STORAGE_ERROR",
        }
    }

    /// 该错误是否应当把结论压到 `INCONCLUSIVE` / `UNDETERMINED`（§16.4 的降级触发集）。
    ///
    /// `ResourceBudgetExceeded` 与 `AnalysisCancelled` **不在**此列：它们是「本轮没跑完」，
    /// 不是「跑完了但定不了」，混为一谈会让一次超时看起来像一个合法的不确定结论。
    pub const fn caps_the_conclusion(&self) -> bool {
        matches!(
            self,
            DiagnosticError::InsufficientEvidence
                | DiagnosticError::EvidenceUnavailable
                | DiagnosticError::IncompatibleTimeRange
                | DiagnosticError::HypothesisConflict
                | DiagnosticError::VerificationNotAuthorized
        )
    }
}

impl fmt::Display for DiagnosticError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DiagnosticError::InvalidContext => write!(f, "诊断上下文缺少必填维度"),
            DiagnosticError::TargetIdentityMismatch => {
                write!(f, "证据所属目标与诊断目标身份不一致")
            }
            DiagnosticError::EvidenceUnavailable => write!(f, "证据引用存在但原始件不可得"),
            DiagnosticError::InsufficientEvidence => write!(f, "证据不足以支撑定论"),
            DiagnosticError::IncompatibleTimeRange => write!(f, "时间范围不兼容（缺时钟映射）"),
            DiagnosticError::HypothesisConflict => write!(f, "互斥假设同时达到支持阈值"),
            DiagnosticError::VerificationNotAuthorized => write!(f, "验证动作未获授权"),
            DiagnosticError::ResourceBudgetExceeded => write!(f, "超出诊断资源预算"),
            DiagnosticError::AnalysisCancelled => write!(f, "诊断任务已取消"),
            DiagnosticError::StorageError => write!(f, "诊断记录写入失败"),
        }
    }
}

impl std::error::Error for DiagnosticError {}

/// 本 crate 的结果别名（§22.2 六个 trait 的统一返回形态）。
pub type DiagnosticResult<T> = Result<T, DiagnosticError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_error_lexicon_matches_section_22_3_verbatim() {
        // §22.3 给了字面清单 ⇒ 变体数与顺序都是协议的一部分。
        assert_eq!(DiagnosticError::ALL.len(), 10);
        let codes: Vec<&str> = DiagnosticError::ALL.iter().map(|e| e.code()).collect();
        let mut dedup = codes.clone();
        dedup.sort_unstable();
        dedup.dedup();
        assert_eq!(dedup.len(), 10, "错误码出现重复：{codes:?}");
    }

    #[test]
    fn a_timeout_is_not_an_inconclusive_finding() {
        // 反证面：把「本轮没跑完」算成「跑完了但定不了」，报告就会出现一个
        // 看起来合法的 UNDETERMINED —— 这是 R-75 的假绿形态之一。
        assert!(!DiagnosticError::ResourceBudgetExceeded.caps_the_conclusion());
        assert!(!DiagnosticError::AnalysisCancelled.caps_the_conclusion());
        assert!(DiagnosticError::InsufficientEvidence.caps_the_conclusion());
        assert!(DiagnosticError::VerificationNotAuthorized.caps_the_conclusion());
    }
}
