//! 数据质量领域对象（JPA-02-012 §21、JPA-02-003 §16.1、JPA-09-002 WP-P2-012）。
//!
//! 本模块存在的最大理由是 §21.5 那条容易被写混的禁令：
//!
//! > Data Quality 和 Diagnostic Confidence 是不同概念。
//! > 数据质量高不代表诊断结论一定正确。
//!
//! 落地手法是**不给互转接口**：[`QualityAssessment`] 里没有 `confidence` 字段，
//! [`QualityIssue`] 的严重程度用的是 [`kernel::Severity`]（问题影响档位），
//! 与 `Confidence`（判断可信度）在类型上就不同源。
//! 于是「从质量算置信度」这类代码在本 crate 内写不出来，
//! 任何需要联合两者的逻辑必须发生在 `query`/`rootcause` 层并显式承担 §21.5 的责任。
//!
//! ## 三套质量枚举的关系（不得混用）
//!
//! | 集合 | 来源 | 数量 | 用途 |
//! |---|---|---|---|
//! | [`QualityDimension`] | JPA-02-012 §21.2 | 9 | 统一模型的维度轴 |
//! | [`ProfileQualityDimension`] | JPA-02-003 §16.1 | 8 | Profile 领域的投影轴 |
//! | [`QualityIssue`] | §21.3 十一类 ∪ JPA-09-002 七项 | 11 + 4 | 问题类型轴 |
//!
//! 前两者**不是同一套**（§16.1 少 `Accuracy/Consistency/Provenance`，
//! 多 `Sampling Loss/Stack Completeness/Symbolization Quality/Thread Attribution/
//! Weight Reliability/Environment Completeness`），
//! 因此本层用 [`ProfileQualityDimension::maps_to`] 给出**显式映射表**而不是共用一个枚举，
//! 共用的话 JPA-02-003 的「Sampling Loss」就会被静默塞进 §21.2 的九维里，破坏基数契约。
//!
//! 同样地，本模块**只记录质量问题**，不实现任何检测：§21.4 的「检测方法」与
//! 「评估算法版本」是字段而非函数——检测逻辑属 WP-P2-012 的 `query` crate（JPA-09-002 §4.3）。

use serde::{Deserialize, Serialize};

use crate::ids::QualityAssessmentId;
use crate::kernel::{
    DataSize, DataSourceId, DatasetId, QualityState, Severity, Timestamp, VersionInfo,
};
use crate::relation::{EntityRef, EntityType};
use crate::schema_version;

/// 质量维度（JPA-02-012 §21.2「至少包括」九项）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum QualityDimension {
    /// 完整性
    Completeness,
    /// 准确性
    Accuracy,
    /// 精确度
    Precision,
    /// 一致性
    Consistency,
    /// 时效性
    Timeliness,
    /// 可溯源性
    Provenance,
    /// 覆盖度
    Coverage,
    /// 可解析性
    Parseability,
    /// 采样质量
    SamplingQuality,
    /// 未分类
    #[default]
    #[serde(other)]
    Unknown,
}

impl QualityDimension {
    /// §21.2 原文九个标签。
    pub const SPEC_TAGS: [&'static str; 9] = [
        "COMPLETENESS",
        "ACCURACY",
        "PRECISION",
        "CONSISTENCY",
        "TIMELINESS",
        "PROVENANCE",
        "COVERAGE",
        "PARSEABILITY",
        "SAMPLING_QUALITY",
    ];

    /// 全部取值（9 + `Unknown`）。
    pub const ALL: [QualityDimension; 10] = [
        QualityDimension::Unknown,
        QualityDimension::Completeness,
        QualityDimension::Accuracy,
        QualityDimension::Precision,
        QualityDimension::Consistency,
        QualityDimension::Timeliness,
        QualityDimension::Provenance,
        QualityDimension::Coverage,
        QualityDimension::Parseability,
        QualityDimension::SamplingQuality,
    ];

    /// 该维度是否只能通过外部参考系评估（自身无从判断）。
    ///
    /// 这是维度语义的本征属性而非推断：`Accuracy` 需要真值、`Consistency` 需要另一份数据、
    /// `Coverage` 需要目标全集，三者都不可能由单条记录自证。
    pub const fn requires_external_reference(self) -> bool {
        matches!(
            self,
            QualityDimension::Accuracy | QualityDimension::Consistency | QualityDimension::Coverage
        )
    }
}

/// 质量问题（JPA-02-012 §21.3 十一类 ∪ JPA-09-002 WP-P2-012 的扩展四项）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum QualityIssue {
    /// 1/11 数据缺失
    MissingData,
    /// 2/11 样本丢失
    DroppedSample,
    /// 3/11 调用栈截断
    TruncatedStack,
    /// 4/11 符号未解析
    UnresolvedSymbol,
    /// 5/11 时间戳非法
    InvalidTimestamp,
    /// 6/11 钟域未知
    UnknownClockDomain,
    /// 7/11 采集不完整
    PartialCapture,
    /// 8/11 解析错误
    ParseError,
    /// 9/11 事件不支持
    UnsupportedEvent,
    /// 10/11 身份不明确
    IdentityAmbiguity,
    /// 11/11 来源不兼容
    SourceIncompatibility,
    /// 扩展 1：重复数据（JPA-09-002「Duplicate Data」，§21.3 未列）
    DuplicateData,
    /// 扩展 2：单位非法（JPA-09-002「Invalid Unit」，§21.3 未列）
    InvalidUnit,
    /// 扩展 3：数据不完整（JPA-09-002「Incomplete Data」，与 MISSING_DATA 口径不同）
    IncompleteData,
    /// 扩展 4：数据损坏（JPA-09-002「Corrupted Data」，§21.3 未列）
    CorruptedData,
    /// 未分类
    #[default]
    #[serde(other)]
    Unknown,
}

impl QualityIssue {
    /// §21.3 原文十一个标签（基数测试的比对基准）。
    pub const SPEC_TAGS: [&'static str; 11] = [
        "MISSING_DATA",
        "DROPPED_SAMPLE",
        "TRUNCATED_STACK",
        "UNRESOLVED_SYMBOL",
        "INVALID_TIMESTAMP",
        "UNKNOWN_CLOCK_DOMAIN",
        "PARTIAL_CAPTURE",
        "PARSE_ERROR",
        "UNSUPPORTED_EVENT",
        "IDENTITY_AMBIGUITY",
        "SOURCE_INCOMPATIBILITY",
    ];

    /// §21.3 的类别数。
    pub const SPEC_LEN: usize = 11;

    /// 全部取值（11 + 4 扩展 + `Unknown`）。
    pub const ALL: [QualityIssue; 16] = [
        QualityIssue::Unknown,
        QualityIssue::MissingData,
        QualityIssue::DroppedSample,
        QualityIssue::TruncatedStack,
        QualityIssue::UnresolvedSymbol,
        QualityIssue::InvalidTimestamp,
        QualityIssue::UnknownClockDomain,
        QualityIssue::PartialCapture,
        QualityIssue::ParseError,
        QualityIssue::UnsupportedEvent,
        QualityIssue::IdentityAmbiguity,
        QualityIssue::SourceIncompatibility,
        QualityIssue::DuplicateData,
        QualityIssue::InvalidUnit,
        QualityIssue::IncompleteData,
        QualityIssue::CorruptedData,
    ];

    /// 是否为 §21.3 之外的扩展项（供报告区分「规范内」与「实施补充」）。
    pub const fn is_extension(self) -> bool {
        matches!(
            self,
            QualityIssue::DuplicateData
                | QualityIssue::InvalidUnit
                | QualityIssue::IncompleteData
                | QualityIssue::CorruptedData
        )
    }

    /// JPA-09-002 WP-P2-012 七项 → 本枚举的映射（差异登记见模块头）。
    ///
    /// 这是全映射：每项 JPA-09-002 文字对应唯一取值，不做「就近归类」。
    pub fn from_jpa09_002(name: &str) -> Option<Self> {
        Some(
            match name.trim().to_ascii_lowercase().replace(' ', "_").as_str() {
                "missing_data" => QualityIssue::MissingData,
                // 扩展：§21.3 无对应项
                "duplicate_data" => QualityIssue::DuplicateData,
                "invalid_timestamp" => QualityIssue::InvalidTimestamp,
                // 扩展：§21.3 无对应项（单位问题落在 Parseability 维度）
                "invalid_unit" => QualityIssue::InvalidUnit,
                // 扩展：§21.3 只有 PARTIAL_CAPTURE / MISSING_DATA，语义均不等价
                "incomplete_data" => QualityIssue::IncompleteData,
                // 扩展：§21.3 只有 PARSE_ERROR，损坏是输入问题而非语法问题
                "corrupted_data" => QualityIssue::CorruptedData,
                // JPA-09-002「Unsupported Data」对应 §21.3 的 UNSUPPORTED_EVENT
                "unsupported_data" => QualityIssue::UnsupportedEvent,
                _ => return None,
            },
        )
    }

    /// JPA-09-002 WP-P2-012 的七项清单（用于 WP-P2-012 覆盖率断言）。
    pub const JPA09_002_ITEMS: [&'static str; 7] = [
        "Missing Data",
        "Duplicate Data",
        "Invalid Timestamp",
        "Invalid Unit",
        "Incomplete Data",
        "Corrupted Data",
        "Unsupported Data",
    ];

    /// 该问题是否影响可追溯性（§21.2 `Provenance` 维度的直接对应项）。
    pub const fn breaks_traceability(self) -> bool {
        matches!(
            self,
            QualityIssue::InvalidTimestamp
                | QualityIssue::UnknownClockDomain
                | QualityIssue::SourceIncompatibility
                | QualityIssue::CorruptedData
        )
    }

    /// 该问题是否使受影响记录不可用于分析（而非仅降级）。
    pub const fn is_fatal_to_record(self) -> bool {
        matches!(
            self,
            QualityIssue::ParseError | QualityIssue::CorruptedData | QualityIssue::InvalidTimestamp
        )
    }
}

/// Profile 领域质量维度（JPA-02-003 §16.1 八项）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ProfileQualityDimension {
    /// 数据完整性
    Completeness,
    /// 采样丢失
    SamplingLoss,
    /// 调用栈完整性
    StackCompleteness,
    /// 符号解析质量
    SymbolizationQuality,
    /// 时间戳质量
    TimestampQuality,
    /// 线程归属准确性
    ThreadAttribution,
    /// 权重可靠性
    WeightReliability,
    /// 环境元数据完整性
    EnvironmentCompleteness,
    /// 未分类
    #[default]
    #[serde(other)]
    Unknown,
}

impl ProfileQualityDimension {
    /// §16.1 原文八个标签。
    pub const SPEC_TAGS: [&'static str; 8] = [
        "COMPLETENESS",
        "SAMPLING_LOSS",
        "STACK_COMPLETENESS",
        "SYMBOLIZATION_QUALITY",
        "TIMESTAMP_QUALITY",
        "THREAD_ATTRIBUTION",
        "WEIGHT_RELIABILITY",
        "ENVIRONMENT_COMPLETENESS",
    ];

    /// 全部取值（8 + `Unknown`）。
    pub const ALL: [ProfileQualityDimension; 9] = [
        ProfileQualityDimension::Unknown,
        ProfileQualityDimension::Completeness,
        ProfileQualityDimension::SamplingLoss,
        ProfileQualityDimension::StackCompleteness,
        ProfileQualityDimension::SymbolizationQuality,
        ProfileQualityDimension::TimestampQuality,
        ProfileQualityDimension::ThreadAttribution,
        ProfileQualityDimension::WeightReliability,
        ProfileQualityDimension::EnvironmentCompleteness,
    ];

    /// 映射到统一模型的维度；`None` 表示 §21.2 九维**没有**对应轴（须原样保留）。
    ///
    /// 之所以大部分返回 `None`：§16.1 是领域投影，§21.2 是统一模型，
    /// 强行一一对应就会「为了映射整齐而丢失语义」。
    pub const fn maps_to(self) -> Option<QualityDimension> {
        match self {
            ProfileQualityDimension::Completeness => Some(QualityDimension::Completeness),
            ProfileQualityDimension::SamplingLoss => Some(QualityDimension::SamplingQuality),
            ProfileQualityDimension::StackCompleteness => Some(QualityDimension::Completeness),
            ProfileQualityDimension::TimestampQuality => Some(QualityDimension::Accuracy),
            ProfileQualityDimension::EnvironmentCompleteness => {
                Some(QualityDimension::Completeness)
            }
            // 符号解析、线程归属、权重可靠性在 §21.2 里无同名轴
            ProfileQualityDimension::SymbolizationQuality
            | ProfileQualityDimension::ThreadAttribution
            | ProfileQualityDimension::WeightReliability
            | ProfileQualityDimension::Unknown => None,
        }
    }

    /// 该维度对应的典型 §21.3 问题（用于报告分组，全映射非推断）。
    pub const fn typical_issue(self) -> QualityIssue {
        match self {
            ProfileQualityDimension::Completeness => QualityIssue::MissingData,
            ProfileQualityDimension::SamplingLoss => QualityIssue::DroppedSample,
            ProfileQualityDimension::StackCompleteness => QualityIssue::TruncatedStack,
            ProfileQualityDimension::SymbolizationQuality => QualityIssue::UnresolvedSymbol,
            ProfileQualityDimension::TimestampQuality => QualityIssue::InvalidTimestamp,
            ProfileQualityDimension::ThreadAttribution => QualityIssue::IdentityAmbiguity,
            // §16.2.1 末段：估算可靠性问题在 §21.3 里最接近「采集不完整」
            ProfileQualityDimension::WeightReliability => QualityIssue::PartialCapture,
            ProfileQualityDimension::EnvironmentCompleteness => QualityIssue::MissingData,
            ProfileQualityDimension::Unknown => QualityIssue::Unknown,
        }
    }
}

/// 严重程度（复用 kernel 六级，§21.4「严重程度」）。
pub type IssueSeverity = Severity;

/// 一次质量评价（JPA-02-012 §21.4 要求的七字段）。
///
/// 七项全部必填（除可选定位信息外），因为 §21.4 用的是「必须关联」而非「可以关联」：
/// 缺任何一项，这条评价就无法复核。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QualityAssessment {
    /// 1/7 数据对象
    pub subject: EntityRef,
    /// 2/7 质量维度
    pub dimension: QualityDimension,
    /// 3/7 问题类型
    pub issue: QualityIssue,
    /// 4/7 严重程度
    pub severity: IssueSeverity,
    /// 5/7 检测方法（原文描述，本层不实现检测）
    pub detection_method: String,
    /// 6/7 评估时间
    pub assessed_at: Timestamp,
    /// 7/7 评估算法版本
    pub algorithm_version: VersionInfo,
    /// 评价标识（便于报告引用与去重）
    pub assessment_id: QualityAssessmentId,
    /// 受影响记录数（`None` = 未统计，不得填 0 冒充「无影响」）
    pub affected_count: Option<u64>,
    /// 受影响数据量
    pub affected_size: Option<DataSize>,
    /// 所属数据集
    pub dataset_id: Option<DatasetId>,
    /// 数据源
    pub source_id: Option<DataSourceId>,
    /// 说明
    pub note: Option<String>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl QualityAssessment {
    /// §21.4 七字段构造入口；必填文字为空即拒绝（防止「空方法名」的伪评价）。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        assessment_id: QualityAssessmentId,
        subject: EntityRef,
        dimension: QualityDimension,
        issue: QualityIssue,
        severity: IssueSeverity,
        detection_method: impl Into<String>,
        assessed_at: Timestamp,
        algorithm_version: VersionInfo,
    ) -> Option<Self> {
        let detection_method = detection_method.into();
        if detection_method.trim().is_empty() {
            return None;
        }
        if subject.entity_type == EntityType::Unknown {
            return None;
        }
        Some(Self {
            subject,
            dimension,
            issue,
            severity,
            detection_method,
            assessed_at,
            algorithm_version,
            assessment_id,
            affected_count: None,
            affected_size: None,
            dataset_id: None,
            source_id: None,
            note: None,
            schema_version: schema_version(),
        })
    }

    /// 七字段是否齐备（`new` 已保证前七项，此方法供反序列化后再校验）。
    pub fn is_complete(&self) -> bool {
        !self.detection_method.trim().is_empty()
            && self.dimension != QualityDimension::Unknown
            && self.issue != QualityIssue::Unknown
            && self.severity != IssueSeverity::Unknown
            && self.subject.is_resolvable()
    }

    /// 受影响比例（仅在「受影响数」与「总数」都已知时给出；否则 `None`，不猜）。
    pub fn affected_ratio(&self, total: Option<u64>) -> Option<f64> {
        match (self.affected_count, total) {
            (Some(affected), Some(total)) if total > 0 => Some(affected as f64 / total as f64),
            _ => None,
        }
    }

    /// 该问题会把记录质量压到哪个状态（§21.1「数据可用于分析的质量状态」）。
    ///
    /// 这是**语义映射**而非打分：kernel 七态（由弱到强）里没有「部分可用」这一档，
    /// 所以本层只保留四条可辩护的落点，不做就近归类：
    ///
    /// | 条件 | 落点 | 依据 |
    /// |---|---|---|
    /// | 致命（无法解析/损坏/时间戳非法） | `Unavailable` | 记录根本进不了分析 |
    /// | 身份不明确 | `Conflicted` | 多个候选身份互斥，需人工裁决 |
    /// | 断裂可追溯性（钟域未知/来源不兼容） | `Unknown` | 无法确定该记录代表什么 |
    /// | 其余（丢样、栈截断、符号未解析…） | `Observed` | 仍是直接观测，只是不完整 |
    ///
    /// 任何分支都**不得**返回 `Verified`：质量评价本身不构成验证。
    pub fn resulting_state(&self) -> QualityState {
        if self.issue.is_fatal_to_record() {
            QualityState::Unavailable
        } else if matches!(self.issue, QualityIssue::IdentityAmbiguity) {
            QualityState::Conflicted
        } else if self.issue.breaks_traceability() {
            QualityState::Unknown
        } else {
            QualityState::Observed
        }
    }

    /// 是否为 §21.3 之外的扩展问题（报告需标注差异）。
    pub fn is_extension_issue(&self) -> bool {
        self.issue.is_extension()
    }
}

/// 质量汇总（多条评价的**分组计数**，不含加权评分）。
///
/// 刻意不实现「总质量分」：§21.4 只要求逐条关联七个字段，
/// 任何把多维度压成单一数字的做法都会掩盖问题（也属 §4.3 禁的算法）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct QualityReport {
    /// 按维度统计的问题数
    pub by_dimension: Vec<(QualityDimension, u32)>,
    /// 按问题类型统计的数量
    pub by_issue: Vec<(QualityIssue, u32)>,
    /// 最高严重度（取集合中的最大者，是聚合而非阈值判断）
    pub max_severity: IssueSeverity,
    /// 评价条目数
    pub assessment_count: u32,
    /// 受影响记录总数（未知项不参与求和）
    pub affected_records: Option<u64>,
}

impl QualityReport {
    /// 由评价集合聚合：只做**分组计数与取最值**，不加权、不评分（§4.3 禁算法）。
    pub fn from_assessments(assessments: &[QualityAssessment]) -> Self {
        let mut by_dimension: Vec<(QualityDimension, u32)> = Vec::new();
        let mut by_issue: Vec<(QualityIssue, u32)> = Vec::new();
        let mut max_severity = IssueSeverity::Unknown;
        let mut affected: u64 = 0;
        let mut any_affected = false;

        for item in assessments {
            if let Some(slot) = by_dimension
                .iter_mut()
                .find(|(dimension, _)| *dimension == item.dimension)
            {
                slot.1 += 1;
            } else {
                by_dimension.push((item.dimension, 1));
            }
            if let Some(slot) = by_issue.iter_mut().find(|(issue, _)| *issue == item.issue) {
                slot.1 += 1;
            } else {
                by_issue.push((item.issue, 1));
            }
            if item.severity.weight() > max_severity.weight() {
                max_severity = item.severity;
            }
            if let Some(count) = item.affected_count {
                affected = affected.saturating_add(count);
                any_affected = true;
            }
        }

        Self {
            by_dimension,
            by_issue,
            max_severity,
            assessment_count: assessments.len() as u32,
            affected_records: any_affected.then_some(affected),
        }
    }

    /// 某维度的问题数（未出现即 0，不新增条目）。
    pub fn dimension_count(&self, dimension: QualityDimension) -> u32 {
        self.by_dimension
            .iter()
            .find(|(candidate, _)| *candidate == dimension)
            .map_or(0, |(_, count)| *count)
    }
}

// --------------------------------------------------------------------------------------
// P6：ABSENT vs 0（JPA-04-007 §15.1 第 2 条）
// --------------------------------------------------------------------------------------

/// 「没采到」的原因（JPA-04-007 §8.2 第 2 条：**`ABSENT` 必须携带原因**）。
///
/// 为什么不用 `Option<T>` 就够：`Option` 只能表达「有/无」，而 §8.2 要求区分
/// 「未使用 `-l`」/「版本不支持」/「该线程确实无持有」——三者对下游结论的影响
/// 完全不同：第一种是**可补采的能力缺口**，第二种是**永久性缺口**，第三种是
/// **事实**（它恰恰是「零持有」这个结论的证据）。压成同一个 `None` 就等于
/// 把 §15.1 第 1 条「采集能力缺口」与第 2 条「ABSENT vs 0」同时抹平。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AbsentReason {
    /// 采集手段整体不具备该维度（如 `jcmd Thread.print` 不输出 ownable synchronizers，
    /// POC-12 实测：jcmd 臂 ownable 段数 **0**、`-l` 臂各 **1** 条）
    CapabilityMissing,
    /// 采集时未开启该选项（典型：未加 `jstack -l`）
    NotRequested,
    /// 该 JDK 版本不提供此字段
    UnsupportedVersion,
    /// 确实不存在（计数真为 0 / 段落为空）——**这是观测事实，不是缺口**
    KnownEmpty,
    /// 缺口原因未记录。不合格：无法据此判断能否补采，也不得参与统计
    ///（§15.1 第 7 条：降级输出必须携带完整性标记）
    #[default]
    #[serde(other)]
    Unrecorded,
}

impl AbsentReason {
    /// 全部取值（JPA-04-007 §8.2 第 2 条的三类原因 + `CapabilityMissing` + 兜底）。
    pub const ALL: [AbsentReason; 5] = [
        AbsentReason::CapabilityMissing,
        AbsentReason::NotRequested,
        AbsentReason::UnsupportedVersion,
        AbsentReason::KnownEmpty,
        AbsentReason::Unrecorded,
    ];

    /// §8.2 与 §15.1 给出的四类真实原因（不含本层补的 `Unrecorded` 兜底）。
    pub const SPEC_TAGS: [&'static str; 4] = [
        "CAPABILITY_MISSING",
        "NOT_REQUESTED",
        "UNSUPPORTED_VERSION",
        "KNOWN_EMPTY",
    ];

    /// 是否属于「可补采」缺口（未开启选项）。只有这类可以在下一轮采集中消除，
    /// 也因此只有这类**不得**被写成永久限制（§15.1 第 1 条要求逐类披露）。
    pub const fn is_recoverable(self) -> bool {
        matches!(self, AbsentReason::NotRequested)
    }

    /// 是否表达一个肯定性的观测事实（「确实没有」）而非信息缺口。
    pub const fn is_a_finding(self) -> bool {
        matches!(self, AbsentReason::KnownEmpty)
    }
}

/// 单值观测容器：「采到了」与「没采到（含原因）」必须分开表达。
///
/// 用于线程池计数（§7.1「每个字段独立可空」、「`active_count = 0` 与「没采到」
/// 是两件事」）与锁事件段落（§8.2）。**不得参与均值/求和**的字段由调用方
/// 先过 [`Presence::value`]，本层不提供 `unwrap_or(0)` 之类的一键兜底——
/// 那正是 §15.1 第 2 条要消灭的写法。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Presence<T> {
    /// 已采到（含采到 0：0 是一个合法观测值）
    Measured(T),
    /// 未采到，必须携带原因
    Absent(AbsentReason),
}

impl<T> Presence<T> {
    /// 采到了一个值。
    pub fn measured(value: T) -> Self {
        Self::Measured(value)
    }

    /// 未采到，并说明原因。
    pub fn absent(reason: AbsentReason) -> Self {
        Self::Absent(reason)
    }

    /// 由 `Option` 构造：`None` 必须给出兜底原因，不得静默当成 0。
    pub fn from_option(value: Option<T>, if_absent: AbsentReason) -> Self {
        match value {
            Some(inner) => Self::Measured(inner),
            None => Self::Absent(if_absent),
        }
    }

    /// 取观测值；`Absent` 一律返回 `None`（**不提供默认值版本**）。
    pub fn value(&self) -> Option<&T> {
        match self {
            Self::Measured(value) => Some(value),
            Self::Absent(_) => None,
        }
    }

    /// 缺口原因；`Measured` 为 `None`。
    pub fn reason(&self) -> Option<AbsentReason> {
        match self {
            Self::Measured(_) => None,
            Self::Absent(reason) => Some(*reason),
        }
    }

    /// 是否采到了值。
    pub fn is_measured(&self) -> bool {
        matches!(self, Self::Measured(_))
    }

    /// 是否未采到。
    pub fn is_absent(&self) -> bool {
        matches!(self, Self::Absent(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::{ClockDomainId, RawUnit, TimeScale, VersionComponent};
    use crate::SCHEMA_VERSION;

    fn timestamp(value: i64) -> Timestamp {
        Timestamp::from_raw(
            value,
            RawUnit::Millisecond,
            ClockDomainId::host_wall_clock(),
            TimeScale::UnixTime,
        )
    }

    fn subject() -> EntityRef {
        EntityRef::new(EntityType::Event, "event-1").unwrap()
    }

    fn assessment(issue: QualityIssue, severity: IssueSeverity) -> QualityAssessment {
        QualityAssessment::new(
            QualityAssessmentId::new(),
            subject(),
            QualityDimension::Completeness,
            issue,
            severity,
            "byte-range 覆盖比对",
            timestamp(10),
            VersionInfo::new(VersionComponent::Engine, "0.1.0"),
        )
        .unwrap()
    }

    #[test]
    fn quality_dimensions_are_exactly_nine() {
        // §21.2
        assert_eq!(QualityDimension::SPEC_TAGS.len(), 9);
        assert_eq!(QualityDimension::ALL.len(), 10);
        for tag in QualityDimension::SPEC_TAGS {
            let parsed: QualityDimension =
                serde_json::from_str(&format!("\"{tag}\"")).expect("§21.2 取值必须可解析");
            assert_ne!(parsed, QualityDimension::Unknown, "{tag} 被吞");
        }
        assert_eq!(
            serde_json::from_str::<QualityDimension>("\"FRESHNESS\"").unwrap(),
            QualityDimension::Unknown
        );
    }

    #[test]
    fn quality_issues_are_eleven_plus_four_extensions() {
        // §21.3 ∪ JPA-09-002
        assert_eq!(QualityIssue::SPEC_TAGS.len(), QualityIssue::SPEC_LEN);
        assert_eq!(QualityIssue::SPEC_LEN, 11);
        for tag in QualityIssue::SPEC_TAGS {
            let parsed: QualityIssue =
                serde_json::from_str(&format!("\"{tag}\"")).expect("§21.3 取值必须可解析");
            assert_ne!(parsed, QualityIssue::Unknown, "{tag} 被吞");
            assert!(!parsed.is_extension(), "{tag} 属规范内却标为扩展");
        }
        assert_eq!(
            QualityIssue::ALL
                .iter()
                .filter(|issue| issue.is_extension())
                .count(),
            4
        );
    }

    #[test]
    fn jpa09_002_items_all_map() {
        // WP-P2-012 的七项必须每项都有落点
        assert_eq!(QualityIssue::JPA09_002_ITEMS.len(), 7);
        for item in QualityIssue::JPA09_002_ITEMS {
            let mapped = QualityIssue::from_jpa09_002(item)
                .unwrap_or_else(|| panic!("JPA-09-002 项 {item} 无映射"));
            assert_ne!(mapped, QualityIssue::Unknown);
        }
        // 四项扩展必须被标出，避免与 §21.3 混淆
        for extension in [
            "Duplicate Data",
            "Invalid Unit",
            "Incomplete Data",
            "Corrupted Data",
        ] {
            assert!(
                QualityIssue::from_jpa09_002(extension)
                    .unwrap()
                    .is_extension(),
                "{extension} 不在 §21.3，必须登记为扩展"
            );
        }
        assert!(QualityIssue::from_jpa09_002("Nonsense Data").is_none());
    }

    #[test]
    fn assessment_has_seven_mandatory_fields() {
        // §21.4
        let item = assessment(QualityIssue::MissingData, IssueSeverity::Medium);
        assert!(item.is_complete());
        assert!(item.affected_count.is_none(), "未统计必须为 None，不得填 0");
        assert_eq!(item.affected_ratio(Some(100)), None);
        let counted = QualityAssessment {
            affected_count: Some(5),
            ..item
        };
        assert_eq!(counted.affected_ratio(Some(100)), Some(0.05));
        assert_eq!(counted.affected_ratio(Some(0)), None, "总数 0 不参与除法");
    }

    #[test]
    fn blank_method_or_unknown_subject_is_refused() {
        assert!(QualityAssessment::new(
            QualityAssessmentId::new(),
            subject(),
            QualityDimension::Completeness,
            QualityIssue::MissingData,
            IssueSeverity::Low,
            "   ",
            timestamp(0),
            VersionInfo::new(VersionComponent::Engine, "0.1.0"),
        )
        .is_none());
        let unknown_subject = EntityRef::new(EntityType::Unknown, "x").unwrap();
        assert!(QualityAssessment::new(
            QualityAssessmentId::new(),
            unknown_subject,
            QualityDimension::Completeness,
            QualityIssue::MissingData,
            IssueSeverity::Low,
            "method",
            timestamp(0),
            VersionInfo::new(VersionComponent::Engine, "0.1.0"),
        )
        .is_none());
    }

    #[test]
    fn quality_issues_map_to_kernel_states_without_scoring() {
        // §21.1 与 kernel QualityState 的衔接（映射，非打分）
        assert_eq!(
            assessment(QualityIssue::ParseError, IssueSeverity::Low).resulting_state(),
            QualityState::Unavailable,
            "无法解析的记录进不了分析"
        );
        assert_eq!(
            assessment(QualityIssue::CorruptedData, IssueSeverity::High).resulting_state(),
            QualityState::Unavailable
        );
        assert_eq!(
            assessment(QualityIssue::IdentityAmbiguity, IssueSeverity::High).resulting_state(),
            QualityState::Conflicted,
            "身份不明确即多个候选互斥，需人工裁决"
        );
        assert_eq!(
            assessment(QualityIssue::UnknownClockDomain, IssueSeverity::High).resulting_state(),
            QualityState::Unknown,
            "钟域未知 → 无法确定该记录代表什么"
        );
        assert_eq!(
            assessment(QualityIssue::TruncatedStack, IssueSeverity::High).resulting_state(),
            QualityState::Observed,
            "栈截断仍是直接观测，只是不完整"
        );
        assert_eq!(
            assessment(QualityIssue::DuplicateData, IssueSeverity::High).resulting_state(),
            QualityState::Observed,
            "扩展问题不应把记录压到不可用"
        );
        // 任何质量问题的落点都不得升到 Verified / Inferred / UserProvided
        for issue in QualityIssue::ALL {
            let state = assessment(issue, IssueSeverity::Critical).resulting_state();
            assert!(
                matches!(
                    state,
                    QualityState::Unavailable
                        | QualityState::Conflicted
                        | QualityState::Unknown
                        | QualityState::Observed
                ),
                "{issue:?} 不得映射到 {state:?}"
            );
        }
    }

    #[test]
    fn traceability_breaking_issues_are_identified() {
        assert!(QualityIssue::InvalidTimestamp.breaks_traceability());
        assert!(QualityIssue::UnknownClockDomain.breaks_traceability());
        assert!(
            !QualityIssue::UnresolvedSymbol.breaks_traceability(),
            "符号缺失影响可读性而非可追溯性"
        );
    }

    #[test]
    fn profile_dimensions_are_eight_not_nine() {
        // JPA-02-003 §16.1 与 §21.2 是两套轴
        assert_eq!(ProfileQualityDimension::SPEC_TAGS.len(), 8);
        assert_eq!(ProfileQualityDimension::ALL.len(), 9);
        for tag in ProfileQualityDimension::SPEC_TAGS {
            let parsed: ProfileQualityDimension =
                serde_json::from_str(&format!("\"{tag}\"")).expect("§16.1 取值必须可解析");
            assert!(ProfileQualityDimension::ALL.contains(&parsed), "{tag}");
        }
        // 三条无同名轴，必须原样保留（返回 None 而不是就近归类）
        assert_eq!(
            ProfileQualityDimension::SymbolizationQuality.maps_to(),
            None
        );
        assert_eq!(ProfileQualityDimension::ThreadAttribution.maps_to(), None);
        assert_eq!(ProfileQualityDimension::WeightReliability.maps_to(), None);
        assert_eq!(
            ProfileQualityDimension::SamplingLoss.maps_to(),
            Some(QualityDimension::SamplingQuality)
        );
    }

    #[test]
    fn profile_dimension_issues_are_total() {
        // 每个维度都要有典型问题落点
        for dimension in ProfileQualityDimension::ALL {
            let issue = dimension.typical_issue();
            assert!(
                QualityIssue::ALL.contains(&issue),
                "{dimension:?} 的问题无落点"
            );
        }
        assert_eq!(
            ProfileQualityDimension::StackCompleteness.typical_issue(),
            QualityIssue::TruncatedStack
        );
        assert_eq!(
            ProfileQualityDimension::SymbolizationQuality.typical_issue(),
            QualityIssue::UnresolvedSymbol
        );
    }

    #[test]
    fn quality_is_not_confidence() {
        // §21.5：类型层面就没有互转接口——本测试锁定「同一条记录可以高质量低置信」
        let high_quality = assessment(QualityIssue::MissingData, IssueSeverity::Info);
        assert!(high_quality.is_complete());
        // 质量评价里没有 confidence 字段：以下断言用编译期事实表达——
        // `QualityAssessment` 的字段名集合里不含 confidence。
        let json = serde_json::to_string(&high_quality).unwrap();
        assert!(
            !json.contains("confidence"),
            "§21.5 禁止质量与置信度互相推导"
        );
        // 反向：Finding 的 confidence 也不要求质量存在（见 finding.rs 测试）
    }

    #[test]
    fn severity_reuses_kernel_levels() {
        assert_eq!(IssueSeverity::ALL.len(), 6);
        assert!(IssueSeverity::Critical.weight() > IssueSeverity::High.weight());
        // kernel 把 UNKNOWN 排在最低位，避免未定级伪装成比 INFO 更严重
        assert!(IssueSeverity::Unknown.weight() < IssueSeverity::Info.weight());
    }

    #[test]
    fn report_groups_without_scoring() {
        let assessments = vec![
            assessment(QualityIssue::MissingData, IssueSeverity::High),
            assessment(QualityIssue::MissingData, IssueSeverity::Low),
            assessment(QualityIssue::ParseError, IssueSeverity::Critical),
        ];
        let report = QualityReport::from_assessments(&assessments);
        assert_eq!(report.assessment_count, 3);
        assert_eq!(report.max_severity, IssueSeverity::Critical);
        assert_eq!(report.affected_records, None, "无受影响计数时不得伪造 0");
        // 关键：报告里没有「总分」字段
        let json = serde_json::to_string(&report).unwrap();
        assert!(!json.contains("score"));
    }

    #[test]
    fn assessment_carries_schema_version() {
        assert_eq!(
            assessment(QualityIssue::MissingData, IssueSeverity::Low)
                .schema_version
                .raw(),
            SCHEMA_VERSION
        );
    }
}
