//! 异常检测错误模型（JPA-04-011 §25.2 的 `AnomalyError`、§21 可靠性、§28 资源控制）。
//!
//! ## 为什么这份清单需要专门写一段依据
//!
//! §25.2 的六个核心 trait 一律返回 `Result<_, AnomalyError>`，但 `JPA-04-011` **没有**
//! 给出该枚举的变体清单（对比 `JPA-04-012 §22.3` 是逐字给了十个变体的）。因此这里的
//! 每一项都必须能回指到规范里的一条真实要求，而不是照 04-012 抄一份改名字——后者正是
//! 「第二套事实」的常见形态。逐条出处见每个变体的文档注释。

use std::fmt;

/// 异常检测的统一错误类型。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnomalyError {
    /// 基线上下文缺必填维度（§7.2 `BaselineContext` 的 target / metric / workload 三元）。
    InvalidBaselineContext,
    /// 输入序列不满足检测前提：空序列、全 `NaN`、非有限值。
    ///
    /// 依据 §5.4「标准化前必须拒绝非有限值」。**不得**把这些点静默丢掉后继续出结论。
    InvalidInput,
    /// 样本量低于该检测器的下界（§9.3 的 `min_samples`、§11.2 的窗口长度前提）。
    ///
    /// 这是「不知道」而不是「正常」——`JPA-08-005 §17` 说明 3 要求零样本出
    /// `NOT_ENOUGH_SAMPLES`，本变体是该口径在库层的承载。
    InsufficientSamples {
        /// 实得样本数。
        got: usize,
        /// 该检测器要求的下界。
        required: usize,
    },
    /// 无可用基线（§7.3 首次运行、§7.7 基线被污染隔离后清空）。
    NoBaseline,
    /// 基线存在但质量不足以支撑判定（§7.5 `quality = UNRELIABLE`）。
    BaselineUnreliable,
    /// 两个窗口不可比（§16.2、WP-P8-007）。
    ///
    /// **硬门**：环境指纹或负载指纹不一致且差异落在参与字段上时，回归判定必须停在这里，
    /// 不得降级成「置信度较低的回归」。R-80 的库层承载点。
    NotComparable,
    /// 检测规则/模型版本无法解析（§22.2 规则版本管理）。
    UnknownRuleVersion,
    /// 被 §30 判定为 V1.1+ 的能力请求（P8 入口文档 **O6/C8**、**D-262**）。
    ///
    /// 携带能力名是为了让 CLI 与报告能把「本轮不做」显示成一行事实，
    /// 而不是让调用方拿到一个空 `Vec` 误判成「检测过了，没异常」。
    Unsupported(&'static str),
    /// 超出资源预算（§28.2 单检测器时间/内存上限）。
    ResourceBudgetExceeded,
    /// 任务被取消（§25.3「所有算法必须支持取消和资源预算」）。
    Cancelled,
}

impl AnomalyError {
    /// 稳定机器可读码（进 CLI `--format json` 与报告表，不用 `Debug` 格式当协议）。
    pub fn code(&self) -> &'static str {
        match self {
            AnomalyError::InvalidBaselineContext => "INVALID_BASELINE_CONTEXT",
            AnomalyError::InvalidInput => "INVALID_INPUT",
            AnomalyError::InsufficientSamples { .. } => "NOT_ENOUGH_SAMPLES",
            AnomalyError::NoBaseline => "NO_BASELINE",
            AnomalyError::BaselineUnreliable => "BASELINE_UNRELIABLE",
            AnomalyError::NotComparable => "NOT_COMPARABLE",
            AnomalyError::UnknownRuleVersion => "UNKNOWN_RULE_VERSION",
            AnomalyError::Unsupported(_) => "UNSUPPORTED",
            AnomalyError::ResourceBudgetExceeded => "RESOURCE_BUDGET_EXCEEDED",
            AnomalyError::Cancelled => "CANCELLED",
        }
    }

    /// 该错误是否意味着「没有做出判定」（供上层区分「未检出」与「无法判定」）。
    ///
    /// 只有 `InvalidInput` 与 `Unsupported` 之外，其余都是「无法判定」类：把
    /// `NOT_ENOUGH_SAMPLES` 当成「未检出」是 `JPA-08-005 §17` 说明 3 点名的假绿。
    pub fn is_verdict_blocked(&self) -> bool {
        !matches!(
            self,
            AnomalyError::InvalidInput | AnomalyError::Unsupported(_)
        )
    }
}

impl fmt::Display for AnomalyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AnomalyError::InvalidBaselineContext => write!(f, "基线上下文缺少必填维度"),
            AnomalyError::InvalidInput => write!(f, "输入序列不满足检测前提"),
            AnomalyError::InsufficientSamples { got, required } => {
                write!(f, "样本不足：实得 {got}，要求 ≥ {required}")
            }
            AnomalyError::NoBaseline => write!(f, "无可用基线"),
            AnomalyError::BaselineUnreliable => write!(f, "基线质量不足以支撑判定"),
            AnomalyError::NotComparable => write!(f, "两个窗口不可比，禁止回归判定"),
            AnomalyError::UnknownRuleVersion => write!(f, "检测规则版本无法解析"),
            AnomalyError::Unsupported(capability) => {
                write!(f, "本轮不交付的能力（JPA-04-011 §30 V1.1+）：{capability}")
            }
            AnomalyError::ResourceBudgetExceeded => write!(f, "超出检测资源预算"),
            AnomalyError::Cancelled => write!(f, "检测任务已取消"),
        }
    }
}

impl std::error::Error for AnomalyError {}

/// 本 crate 的结果别名（§25.2 六个 trait 的统一返回形态）。
pub type AnomalyResult<T> = Result<T, AnomalyError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_variant_has_a_stable_machine_readable_code() {
        let all = [
            AnomalyError::InvalidBaselineContext,
            AnomalyError::InvalidInput,
            AnomalyError::InsufficientSamples {
                got: 3,
                required: 12,
            },
            AnomalyError::NoBaseline,
            AnomalyError::BaselineUnreliable,
            AnomalyError::NotComparable,
            AnomalyError::UnknownRuleVersion,
            AnomalyError::Unsupported("seasonal baseline"),
            AnomalyError::ResourceBudgetExceeded,
            AnomalyError::Cancelled,
        ];
        let codes: Vec<&str> = all.iter().map(|e| e.code()).collect();
        // 码必须互不相同：两个变体共用一个码，CLI 就没法区分「样本不足」和「无基线」。
        let mut sorted = codes.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), all.len(), "错误码出现重复：{codes:?}");
        assert!(
            codes.iter().all(|c| *c == c.to_uppercase().as_str()
                && !c.contains(' ')
                && c.chars()
                    .all(|ch| ch.is_uppercase() || ch == '_' || ch.is_ascii_digit())),
            "错误码必须是 SCREAMING_SNAKE：{codes:?}"
        );
    }

    #[test]
    fn insufficient_samples_is_a_blocked_verdict_not_a_clean_result() {
        // 反证面：若本断言失败，说明「样本不足」被归成了「检测过且没异常」——
        // JPA-08-005 §17 说明 3 点名的假绿形态。
        assert!(AnomalyError::InsufficientSamples {
            got: 0,
            required: 8
        }
        .is_verdict_blocked());
        assert!(AnomalyError::NotComparable.is_verdict_blocked());
        assert!(!AnomalyError::Unsupported("seasonal baseline").is_verdict_blocked());
    }
}
