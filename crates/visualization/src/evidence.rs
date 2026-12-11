//! 证据图谱的数据模型与纯函数（WP-P8-012，`JPA-04-012 §24.2` + `§24.5`）。
//!
//! # 本模块只到「模型 + 纯函数」为止
//!
//! 入口文档 **O2** 把 P8 的可视化侧交付面钉在「证据图谱与假设比较的**数据模型与
//! 纯函数**（无 egui Widget，遵 `JPA-09-003 §4.7`）」。所以这里没有坐标、没有颜色、
//! 没有绘制：布局与配色是 `app-desktop` 的事，而「哪些节点存在、每条边属于五型里的
//! 哪一型、这张图能不能自证完整」是**可单测的纯输入输出问题**。与本 crate 的差分
//! 火焰图同一条纪律：[`crate::diff`] 把可比性前置做成类型不可绕过，本模块把 §24.2
//! 的「边必须明确区分」做成**只能从 domain 关系派生、不能手写极性**。
//!
//! # 为什么七类节点、五种边必须是闭枚举
//!
//! §24.2 给的是清单而不是建议：展示内容七项、边型五项。散成字符串就会得到「一张图
//! 上出现第六种边，而读者按五种去读它」。因此 [`EvidenceNodeKind`] 与
//! [`EvidenceEdgeKind`] 都是枚举，配 `ALL` / `label()` / `spec_name()` 常量面，供报告
//! 与守护用例逐字对账（`label()` 是 ASCII 稳定标签，`spec_name()` 是规范原文中文）。
//!
//! # 边型不是七类证据关系的自由改名（**D-290**）
//!
//! `JPA-02-010 §7.7` 的证据关系有**七**类（`SUPPORTS / CONTRADICTS / QUALIFIES /
//! DERIVED_FROM / CORRELATED_WITH / INDEPENDENT_OF / DUPLICATES`），而 §24.2 只给
//! **五**种边。两边都不许改，于是 [`EvidenceEdgeKind::from_relation`] 是一个**部分**
//! 映射，剩下三类由 [`EvidenceEdgeKind::RELATIONS_WITHOUT_EDGE`] 显式承认「不成边」，
//! 并在建图时降级成 [`RelationAnnotation`]（[`EvidenceGraph::annotations`]）。
//! 既不静默丢证据关系，也不为了凑图把 `QUALIFIES` 画成「支持」——那会把「限定成立
//! 条件」渲染成「背书」，正是 §19.5 反对的方向。
//!
//! # 端点组合表（规范未列，本模块裁定）
//!
//! §24.2 只说边要分五型，没给每种边的合法端点。[`allowed_pairs`] 是落地表，逐行带
//! 依据注释，并由 `tests` 里的 `wp_p8_012_every_edge_kind_has_allowed_pairs_and_pairs_are_unambiguous`
//! 钉住「全覆盖」「表身无重复」「同型边方向唯一」三条。
//!
//! # 质量档的取值规则（不建第二套分级）
//!
//! 节点质量一律复用 `kernel::QualityState`（与 `EvidenceRelation.quality` 同口径）。
//! 证据节点取 `Evidence.quality` 真值；其余六类按节点性质给常量档：问题症状
//! `UserProvided`、统计推断类（异常事件/假设/因果候选/结论）`Inferred`、验证结果
//! `Verified`。写成常量而不是从置信度折算，是因为置信度→质量档没有规范出处，
//! 折一次就多一套无人背书的分级。
//!
//! # 认识论地位是五项而不是三项（**D-291**）
//!
//! §24.5 要求结论展示明确区分**五项**：已观测事实 / 统计推断 / 候选假设 / 已验证结论 /
//! 未解决问题。后两项判不出自节点类型——同一个「结论」框既可能是 §16.5 七条全过的
//! `CONFIRMED`，也可能是 `INCONCLUSIVE`——因此 [`EpistemicStatus::for_node_kind`] 对结论类
//! 返回 `None`，第四、五项由 [`EpistemicStatus::for_conclusion`] 从 `ConclusionStatus`
//! 派生（C1 裁定下那是结论态的唯一出处，不在此另建一套）。[`EvidenceGraph::epistemic_counts`]
//! 按规范顺序列出六项且零计数保留，避免「没写」被读成「没评估」。

use std::collections::BTreeMap;

use jpa_domain::anomaly::AnomalyCandidate;
use jpa_domain::finding::{Evidence, EvidencePolarity};
use jpa_domain::root_cause::{
    ConclusionStatus, EvidenceRelation, EvidenceRelationKind, RootCauseConclusion,
    RootCauseHypothesis,
};
use jpa_kernel::QualityState;

/// §24.2 展示的七类节点（声明顺序 = 规范列举顺序）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EvidenceNodeKind {
    /// 问题症状
    ProblemSymptom,
    /// 异常事件
    AnomalyEvent,
    /// 假设
    Hypothesis,
    /// 证据
    Evidence,
    /// 因果候选
    CausalCandidate,
    /// 验证结果
    VerificationResult,
    /// 结论
    Conclusion,
}

impl EvidenceNodeKind {
    /// §24.2 原文七项。
    pub const ALL: [EvidenceNodeKind; 7] = [
        EvidenceNodeKind::ProblemSymptom,
        EvidenceNodeKind::AnomalyEvent,
        EvidenceNodeKind::Hypothesis,
        EvidenceNodeKind::Evidence,
        EvidenceNodeKind::CausalCandidate,
        EvidenceNodeKind::VerificationResult,
        EvidenceNodeKind::Conclusion,
    ];

    /// 稳定机器标签（导出与守护用例用它对账，不用中文对账以免编码差异）。
    pub const fn label(self) -> &'static str {
        match self {
            EvidenceNodeKind::ProblemSymptom => "PROBLEM_SYMPTOM",
            EvidenceNodeKind::AnomalyEvent => "ANOMALY_EVENT",
            EvidenceNodeKind::Hypothesis => "HYPOTHESIS",
            EvidenceNodeKind::Evidence => "EVIDENCE",
            EvidenceNodeKind::CausalCandidate => "CAUSAL_CANDIDATE",
            EvidenceNodeKind::VerificationResult => "VERIFICATION_RESULT",
            EvidenceNodeKind::Conclusion => "CONCLUSION",
        }
    }

    /// §24.2 的中文列举（报告展示用）。
    pub const fn spec_name(self) -> &'static str {
        match self {
            EvidenceNodeKind::ProblemSymptom => "问题症状",
            EvidenceNodeKind::AnomalyEvent => "异常事件",
            EvidenceNodeKind::Hypothesis => "假设",
            EvidenceNodeKind::Evidence => "证据",
            EvidenceNodeKind::CausalCandidate => "因果候选",
            EvidenceNodeKind::VerificationResult => "验证结果",
            EvidenceNodeKind::Conclusion => "结论",
        }
    }

    /// 节点 ID 前缀（跨类不撞号的唯一来源）。
    pub const fn id_prefix(self) -> &'static str {
        match self {
            EvidenceNodeKind::ProblemSymptom => "symptom:",
            EvidenceNodeKind::AnomalyEvent => "anomaly:",
            EvidenceNodeKind::Hypothesis => "hyp:",
            EvidenceNodeKind::Evidence => "ev:",
            EvidenceNodeKind::CausalCandidate => "causal:",
            EvidenceNodeKind::VerificationResult => "verify:",
            EvidenceNodeKind::Conclusion => "concl:",
        }
    }

    /// 该类节点的默认质量档（理由见模块头的规则）。
    pub const fn default_quality(self) -> QualityState {
        match self {
            EvidenceNodeKind::ProblemSymptom => QualityState::UserProvided,
            EvidenceNodeKind::AnomalyEvent
            | EvidenceNodeKind::Hypothesis
            | EvidenceNodeKind::CausalCandidate
            | EvidenceNodeKind::Conclusion => QualityState::Inferred,
            EvidenceNodeKind::VerificationResult => QualityState::Verified,
            // 证据节点的质量永远取 `Evidence.quality`，不用默认值
            EvidenceNodeKind::Evidence => QualityState::Unknown,
        }
    }
}

/// §24.5 结论展示必须明确区分的**五**项（+ 未记录兜底，共六项）。
///
/// 它挂在节点上而不是图上：同一张图里「实测到的证据」与「候选假设」混成同一种视觉
/// 权重，是根因报告最常见的过度自信形态。
///
/// # 为什么第四、五项不能按节点类型静态判出（**D-291**）
///
/// 本模块初稿只建了前三项，把结论节点一律标成统计推断。那是错的，而且错得偏危险一侧：
/// `CONFIRMED` 的结论（§16.5 七条标准全过）与 `INCONCLUSIVE` 的结论在图上完全同形，
/// 等于在 §24.5 要求「必须区分」的地方把它们合并了——读者看到「结论」框就以为是已验证
/// 事实，而 §16.2 的六态恰恰是这条线上唯一的依据。因此第四、五项一律从
/// [`ConclusionStatus`] 派生（[`EpistemicStatus::for_conclusion`]），且
/// [`EpistemicStatus::for_node_kind`] 对结论类返回 `None`：**类型层面就不承认**结论
/// 有静态落点。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EpistemicStatus {
    /// 已观测事实
    ObservedFact,
    /// 统计推断
    StatisticalInference,
    /// 候选假设
    CandidateHypothesis,
    /// 已验证结论（§16.2 `CONFIRMED`）
    VerifiedConclusion,
    /// 未解决问题（§16.2 `INCONCLUSIVE` / `UNDETERMINED`）
    UnresolvedIssue,
    /// 未记录（不折算成前五项之一）
    NotRecorded,
}

impl EpistemicStatus {
    /// §24.5 五项 + 未记录，共六项（声明顺序 = 规范列举顺序）。
    pub const ALL: [EpistemicStatus; 6] = [
        EpistemicStatus::ObservedFact,
        EpistemicStatus::StatisticalInference,
        EpistemicStatus::CandidateHypothesis,
        EpistemicStatus::VerifiedConclusion,
        EpistemicStatus::UnresolvedIssue,
        EpistemicStatus::NotRecorded,
    ];

    /// §24.5 原文五项（不含 `NotRecorded`），报告用它断言「五项都在模型里」。
    pub const SPEC_ITEMS: [EpistemicStatus; 5] = [
        EpistemicStatus::ObservedFact,
        EpistemicStatus::StatisticalInference,
        EpistemicStatus::CandidateHypothesis,
        EpistemicStatus::VerifiedConclusion,
        EpistemicStatus::UnresolvedIssue,
    ];

    /// 稳定机器标签。
    pub const fn label(self) -> &'static str {
        match self {
            EpistemicStatus::ObservedFact => "OBSERVED_FACT",
            EpistemicStatus::StatisticalInference => "STATISTICAL_INFERENCE",
            EpistemicStatus::CandidateHypothesis => "CANDIDATE_HYPOTHESIS",
            EpistemicStatus::VerifiedConclusion => "VERIFIED_CONCLUSION",
            EpistemicStatus::UnresolvedIssue => "UNRESOLVED_ISSUE",
            EpistemicStatus::NotRecorded => "NOT_RECORDED",
        }
    }

    /// §24.5 的中文列举（逐字，报告展示用）。
    pub const fn spec_name(self) -> &'static str {
        match self {
            EpistemicStatus::ObservedFact => "已观测事实",
            EpistemicStatus::StatisticalInference => "统计推断",
            EpistemicStatus::CandidateHypothesis => "候选假设",
            EpistemicStatus::VerifiedConclusion => "已验证结论",
            EpistemicStatus::UnresolvedIssue => "未解决问题",
            EpistemicStatus::NotRecorded => "未记录",
        }
    }

    /// 按节点类型给出认识论地位（§24.5 的逐项落点）。
    ///
    /// 两条容易写反的：异常事件是检测器的统计判定（不是事实）、验证结果是「对既定动作
    /// 与其结果的记录」（不是推断）。结论类返回 `None`——它的落点取决于 §16.2 的状态
    /// （**D-291**），静态判它只能猜。
    #[must_use]
    pub const fn for_node_kind(kind: EvidenceNodeKind) -> Option<Self> {
        match kind {
            EvidenceNodeKind::ProblemSymptom
            | EvidenceNodeKind::Evidence
            | EvidenceNodeKind::VerificationResult => Some(EpistemicStatus::ObservedFact),
            EvidenceNodeKind::AnomalyEvent => Some(EpistemicStatus::StatisticalInference),
            EvidenceNodeKind::Hypothesis | EvidenceNodeKind::CausalCandidate => {
                Some(EpistemicStatus::CandidateHypothesis)
            }
            EvidenceNodeKind::Conclusion => None,
        }
    }

    /// 结论节点的认识论地位（§24.5 第四、五项的唯一出处）。
    ///
    /// `STRONGLY_SUPPORTED / PROBABLE / POSSIBLE` 落**统计推断**而不是已验证结论：
    /// §16.5 把「验证结果支持该机制」列为 CONFIRMED 的必要条件，未过这条线的结论
    /// 仍然只是被支持得比较好的推断。`Unknown`（未记录取值）落 `NotRecorded`，不折算
    /// 成「未解决问题」——那是把「没记」谎报成「记了但没收口」。
    #[must_use]
    pub const fn for_conclusion(status: ConclusionStatus) -> Self {
        match status {
            ConclusionStatus::Confirmed => EpistemicStatus::VerifiedConclusion,
            ConclusionStatus::StronglySupported
            | ConclusionStatus::Probable
            | ConclusionStatus::Possible => EpistemicStatus::StatisticalInference,
            ConclusionStatus::Inconclusive | ConclusionStatus::Undetermined => {
                EpistemicStatus::UnresolvedIssue
            }
            ConclusionStatus::Unknown => EpistemicStatus::NotRecorded,
        }
    }

    /// 该地位是否允许出现在该类节点上（[`EvidenceGraph::validate`] 的判据）。
    ///
    /// 不是 `const fn`：比较走派生的 `PartialEq`，而 derive 出的 `eq` 不是常量函数。
    #[must_use]
    pub fn is_permitted_on(self, kind: EvidenceNodeKind) -> bool {
        match Self::for_node_kind(kind) {
            Some(slot) => self == slot,
            // 结论只能落 §24.5 的第四、五项，或未过 §16.5 的统计推断，或未记录；
            // 标成「已观测事实 / 候选假设」都是把结论升格或降格。
            None => matches!(
                self,
                EpistemicStatus::VerifiedConclusion
                    | EpistemicStatus::StatisticalInference
                    | EpistemicStatus::UnresolvedIssue
                    | EpistemicStatus::NotRecorded
            ),
        }
    }
}

/// §24.2 必须明确区分的五种边（声明顺序 = 规范列举顺序）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EvidenceEdgeKind {
    /// 支持
    Supports,
    /// 反驳
    Refutes,
    /// 相关
    Correlates,
    /// 派生
    Derives,
    /// 验证
    Verifies,
}

impl EvidenceEdgeKind {
    /// §24.2 原文五项。
    pub const ALL: [EvidenceEdgeKind; 5] = [
        EvidenceEdgeKind::Supports,
        EvidenceEdgeKind::Refutes,
        EvidenceEdgeKind::Correlates,
        EvidenceEdgeKind::Derives,
        EvidenceEdgeKind::Verifies,
    ];

    /// 稳定机器标签。
    pub const fn label(self) -> &'static str {
        match self {
            EvidenceEdgeKind::Supports => "SUPPORTS",
            EvidenceEdgeKind::Refutes => "REFUTES",
            EvidenceEdgeKind::Correlates => "CORRELATES",
            EvidenceEdgeKind::Derives => "DERIVES",
            EvidenceEdgeKind::Verifies => "VERIFIES",
        }
    }

    /// §24.2 的中文列举。
    pub const fn spec_name(self) -> &'static str {
        match self {
            EvidenceEdgeKind::Supports => "支持",
            EvidenceEdgeKind::Refutes => "反驳",
            EvidenceEdgeKind::Correlates => "相关",
            EvidenceEdgeKind::Derives => "派生",
            EvidenceEdgeKind::Verifies => "验证",
        }
    }

    /// 是否无向语义（§24.2 五型里只有「相关」是对称关系）。
    ///
    /// 对称边按端点 ID 字典序归一化存储，否则同一对异常会因插入顺序不同得到两条
    /// 边，两次运行画出不同的图。
    pub const fn is_symmetric(self) -> bool {
        matches!(self, EvidenceEdgeKind::Correlates)
    }

    /// §7.7 七类证据关系 → §24.2 五种边（**部分**映射，D-290）。
    pub const fn from_relation(kind: EvidenceRelationKind) -> Option<EvidenceEdgeKind> {
        match kind {
            EvidenceRelationKind::Supports => Some(EvidenceEdgeKind::Supports),
            EvidenceRelationKind::Contradicts => Some(EvidenceEdgeKind::Refutes),
            EvidenceRelationKind::CorrelatedWith => Some(EvidenceEdgeKind::Correlates),
            EvidenceRelationKind::DerivedFrom => Some(EvidenceEdgeKind::Derives),
            // `QUALIFIES`（限定条件）/ `INDEPENDENT_OF`（证据间独立性）/ `DUPLICATES`
            // （重复证据）都不指向「假设被支持或被反驳」这件事，因此不是图上的一条边。
            EvidenceRelationKind::Qualifies
            | EvidenceRelationKind::IndependentOf
            | EvidenceRelationKind::Duplicates
            | EvidenceRelationKind::Unknown => None,
        }
    }

    /// 不成边、只能落进 [`EvidenceGraph::annotations`] 的关系类（显式承认，不静默丢）。
    pub const RELATIONS_WITHOUT_EDGE: [EvidenceRelationKind; 3] = [
        EvidenceRelationKind::Qualifies,
        EvidenceRelationKind::IndependentOf,
        EvidenceRelationKind::Duplicates,
    ];

    /// 该关系类在图上的落点（供「七类各有落点」的守护用例逐条核对）。
    #[must_use]
    pub const fn placement_of(kind: EvidenceRelationKind) -> RelationPlacement {
        match Self::from_relation(kind) {
            Some(edge) => RelationPlacement::Edge(edge),
            None => RelationPlacement::Annotation,
        }
    }
}

/// 一条证据关系在图上的落点判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelationPlacement {
    /// 成边（五型之一）
    Edge(EvidenceEdgeKind),
    /// 降级为节点注记
    Annotation,
}

/// 合法端点对表（规范未列，本项目裁定 **D-290**）。
///
/// 每行的依据写在上一行注释里；表外的一切端点组合都是非法边，`validate()` 判红。
#[must_use]
pub const fn allowed_pairs() -> &'static [(EvidenceEdgeKind, EvidenceNodeKind, EvidenceNodeKind)] {
    &[
        // 支持 / 反驳：证据指向被评估对象。§7.7 的关系宿主是假设；§16.3 的结论同样
        // 带 supporting / contradicting 两组证据，所以结论也是合法终点。
        (
            EvidenceEdgeKind::Supports,
            EvidenceNodeKind::Evidence,
            EvidenceNodeKind::Hypothesis,
        ),
        (
            EvidenceEdgeKind::Supports,
            EvidenceNodeKind::Evidence,
            EvidenceNodeKind::Conclusion,
        ),
        (
            EvidenceEdgeKind::Refutes,
            EvidenceNodeKind::Evidence,
            EvidenceNodeKind::Hypothesis,
        ),
        (
            EvidenceEdgeKind::Refutes,
            EvidenceNodeKind::Evidence,
            EvidenceNodeKind::Conclusion,
        ),
        // 相关：§24.2 唯一的对称型，只落在观测面之间（异常↔异常、异常↔证据）。
        // 不允许「证据→假设」标成相关：那等于把 §7.7 的 CORRELATED_WITH 读成背书。
        (
            EvidenceEdgeKind::Correlates,
            EvidenceNodeKind::AnomalyEvent,
            EvidenceNodeKind::AnomalyEvent,
        ),
        (
            EvidenceEdgeKind::Correlates,
            EvidenceNodeKind::AnomalyEvent,
            EvidenceNodeKind::Evidence,
        ),
        // 派生：由 A 得到 B。四条分别是「问题症状经检测器量化成异常事件」
        // （§8/§24.2）、「假设从异常生成」（§6.1）、「机制字段即候选因果链」（§6.2）、
        // 「候选被选进结论」（§16.3 primary_cause / contributing）。
        (
            EvidenceEdgeKind::Derives,
            EvidenceNodeKind::ProblemSymptom,
            EvidenceNodeKind::AnomalyEvent,
        ),
        (
            EvidenceEdgeKind::Derives,
            EvidenceNodeKind::AnomalyEvent,
            EvidenceNodeKind::Hypothesis,
        ),
        (
            EvidenceEdgeKind::Derives,
            EvidenceNodeKind::Hypothesis,
            EvidenceNodeKind::CausalCandidate,
        ),
        (
            EvidenceEdgeKind::Derives,
            EvidenceNodeKind::CausalCandidate,
            EvidenceNodeKind::Conclusion,
        ),
        // 验证：验证结果只能指向被验证对象（§14 计划的宿主是假设，
        // §16.3 的 verification_result_ids 让它也可指向结论）。
        (
            EvidenceEdgeKind::Verifies,
            EvidenceNodeKind::VerificationResult,
            EvidenceNodeKind::Hypothesis,
        ),
        (
            EvidenceEdgeKind::Verifies,
            EvidenceNodeKind::VerificationResult,
            EvidenceNodeKind::Conclusion,
        ),
    ]
}

/// 该边型是否允许这一端点组合。
#[must_use]
pub fn pair_is_allowed(
    kind: EvidenceEdgeKind,
    from: EvidenceNodeKind,
    to: EvidenceNodeKind,
) -> bool {
    allowed_pairs()
        .iter()
        .any(|(k, f, t)| *k == kind && *f == from && *t == to)
}

/// 图上节点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceNode {
    /// 派生 ID（`kind.id_prefix()` + domain 标识），因此重跑幂等。
    pub id: String,
    /// 七类之一。
    pub kind: EvidenceNodeKind,
    /// 展示标题（domain 的可读字段；空标题的节点无法进报告）。
    pub title: String,
    /// 复用 `kernel::QualityState`，**不建第二套分级**。
    pub quality: QualityState,
    /// §24.5 的认识论地位。
    pub epistemic: EpistemicStatus,
}

/// 图上一条边。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct EvidenceEdge {
    /// 起点节点 ID。
    pub from: String,
    /// 终点节点 ID。
    pub to: String,
    /// 五种边型之一。
    pub kind: EvidenceEdgeKind,
    /// 该边的依据（domain 关系 ID 或字段名），供 §19.2「每条边都要能说明为什么算支持」。
    pub basis: String,
}

/// 不成边而降级为注记的证据关系（D-290 的落点）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationAnnotation {
    /// 宿主节点 ID。
    pub on: String,
    /// 这条注记从哪来（关系表降级 / 字段清单里的极性不符）。
    pub source: AnnotationSource,
    /// 关系另一端的证据 ID。
    pub counterpart: String,
    /// §19.2 的解释文字。
    pub explanation: String,
}

/// [`RelationAnnotation`] 的来源（两条降级路径的语义不同，必须可分别统计）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnnotationSource {
    /// 来自 §7.7 关系表，且该类按 D-290 不成边（`QUALIFIES / INDEPENDENT_OF / DUPLICATES`）。
    Relation(EvidenceRelationKind),
    /// 来自假设/结论的 `supporting` 或 `contradicting` **字段**，但 §8.3 的极性判定
    /// 它不构成该方向的支持或反驳。**保留而不画边**是刻意的：删掉它就抹掉了
    /// 「这条证据被声明过但不算数」这一层事实，画成边又是在替检测器升格极性。
    OffPolarity(EvidencePolarity),
}

impl AnnotationSource {
    /// 稳定机器标签（排序与报告对账共用）。
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            AnnotationSource::Relation(kind) => kind.label(),
            AnnotationSource::OffPolarity(polarity) => polarity_tag(polarity),
        }
    }
}

/// 图谱的结构性缺陷（[`EvidenceGraph::validate`] 的返回值）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphDefect {
    /// 端点指向不存在的节点。
    DanglingEdge {
        /// 缺陷边
        edge: EvidenceEdge,
        /// 缺哪一端（`"from"` / `"to"`）
        side: &'static str,
    },
    /// 端点组合不在 D-290 表内。
    DisallowedPair {
        /// 缺陷边
        edge: EvidenceEdge,
        /// 起点类型
        from: EvidenceNodeKind,
        /// 终点类型
        to: EvidenceNodeKind,
    },
    /// 对称边未按字典序归一化。
    UnorderedSymmetricEdge {
        /// 缺陷边
        edge: EvidenceEdge,
    },
    /// 标题为空的节点（画出来是一个无法解释的方块）。
    UntitledNode {
        /// 节点 ID
        id: String,
    },
    /// 认识论地位与节点类型不符（D-291）。
    ///
    /// 六类静态节点被改了标，或结论节点带着「假设/事实」档——两种情况都会让 §24.5
    /// 的五项区分失效：读者按标签读图，标签本身却是错的。
    EpistemicMismatch {
        /// 节点 ID
        id: String,
        /// 节点类型
        kind: EvidenceNodeKind,
        /// 实际标注的地位
        found: EpistemicStatus,
    },
}

/// 一次建图的全部输入（组合根负责把引擎产物投影成这些 domain 值）。
///
/// 验证结果不住在 domain（它是 `analysis-root-cause::verification::VerificationResult`），
/// 而本 crate 的依赖面只有 kernel + domain（架构守护对 `jpa-visualization` 的边），
/// 所以由调用方投影成 [`VerificationOutcome`]：图上只关心「谁验证了谁、结论标签」。
#[derive(Debug, Clone, Default)]
pub struct DiagnosisGraphInput<'a> {
    /// 问题标识与陈述（§4.2 会话问题面；`None` 表示还没有问题陈述）。
    pub problem: Option<(&'a str, &'a str)>,
    /// 异常事件。
    pub anomalies: &'a [AnomalyCandidate],
    /// 根因假设（含各自的支持/反驳证据）。
    pub hypotheses: &'a [RootCauseHypothesis],
    /// §19 证据关系表。
    pub relations: &'a [EvidenceRelation],
    /// 根因结论。
    pub conclusions: &'a [RootCauseConclusion],
    /// 验证结果投影。
    pub verifications: &'a [VerificationOutcome<'a>],
}

/// 验证结果的图侧面投影。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationOutcome<'a> {
    /// 验证结果标识。
    pub result_id: &'a str,
    /// 被验证的假设标识（不带前缀）。
    pub target_hypothesis_id: &'a str,
    /// 验证结论标签（引擎侧 outcome 的字符串投影）。
    pub verdict: &'a str,
}

/// 证据图谱。
///
/// 节点住 `BTreeMap`、边建完统一排序去重，因此**两次运行逐字节一致**：§24.2 的图要
/// 能进归档报告，把随机 UUID 或未排序集合写进产物会让 diff 全是噪声（P4~P7 的导出
/// 稳定性同一条纪律）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EvidenceGraph {
    nodes: BTreeMap<String, EvidenceNode>,
    edges: Vec<EvidenceEdge>,
    annotations: Vec<RelationAnnotation>,
}

impl EvidenceGraph {
    /// 空图。
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// 从诊断产物建图（纯函数：相同输入 ⇒ 相同图）。
    #[must_use]
    pub fn build(input: &DiagnosisGraphInput<'_>) -> Self {
        let mut graph = Self::default();

        if let Some((problem_id, statement)) = input.problem {
            if !statement.trim().is_empty() {
                graph.push_node(
                    EvidenceNodeKind::ProblemSymptom,
                    problem_id,
                    statement.to_string(),
                );
            }
        }

        for candidate in input.anomalies {
            let anomaly = &candidate.anomaly;
            graph.push_node(
                EvidenceNodeKind::AnomalyEvent,
                &anomaly.id,
                format!("{} / {}", anomaly.anomaly_type.label(), candidate.rule),
            );
            if let Some((problem_id, _)) = input.problem {
                graph.push_edge(
                    EvidenceEdgeKind::Derives,
                    &node_id(EvidenceNodeKind::ProblemSymptom, problem_id),
                    &node_id(EvidenceNodeKind::AnomalyEvent, &anomaly.id),
                    format!("detector:{}", candidate.detector),
                );
            }
        }

        for hypothesis in input.hypotheses {
            let hyp = node_id(EvidenceNodeKind::Hypothesis, &hypothesis.id);
            graph.push_node(
                EvidenceNodeKind::Hypothesis,
                &hypothesis.id,
                hypothesis.statement.clone(),
            );
            // §6.2 的机制字段就是候选因果链本身，所以每条假设必然有一个因果候选。
            let causal = node_id(EvidenceNodeKind::CausalCandidate, &hypothesis.id);
            graph.push_node_at(
                EvidenceNodeKind::CausalCandidate,
                causal.clone(),
                hypothesis.mechanism.clone(),
            );
            graph.push_edge(
                EvidenceEdgeKind::Derives,
                &hyp,
                &causal,
                format!("mechanism:{}", hypothesis.leaf),
            );
            graph.push_field_evidence(
                &hypothesis.supporting,
                EvidenceEdgeKind::Supports,
                &hyp,
                &hypothesis.id,
            );
            graph.push_field_evidence(
                &hypothesis.contradicting,
                EvidenceEdgeKind::Refutes,
                &hyp,
                &hypothesis.id,
            );
            for verification in input.verifications {
                if verification.target_hypothesis_id == hypothesis.id {
                    let verify =
                        node_id(EvidenceNodeKind::VerificationResult, verification.result_id);
                    graph.push_node_at(
                        EvidenceNodeKind::VerificationResult,
                        verify.clone(),
                        verification.verdict.to_string(),
                    );
                    graph.push_edge(
                        EvidenceEdgeKind::Verifies,
                        &verify,
                        &hyp,
                        format!("verification:{}", verification.result_id),
                    );
                }
            }
        }

        // 异常事件 → 假设：只有归属同一实体才算「假设由该异常派生」。不做实体匹配的
        // 代价是图上每个假设与所有异常连线，等于没有信息（且会把跨目标的异常读成
        // 本目标的证据，R-82 的推广谬误在图上的形态）。
        for candidate in input.anomalies {
            for hypothesis in input.hypotheses {
                if hypothesis.target == candidate.anomaly.target {
                    graph.push_edge(
                        EvidenceEdgeKind::Derives,
                        &node_id(EvidenceNodeKind::AnomalyEvent, &candidate.anomaly.id),
                        &node_id(EvidenceNodeKind::Hypothesis, &hypothesis.id),
                        format!("target:{}", hypothesis.target.entity_id),
                    );
                }
            }
        }

        for conclusion in input.conclusions {
            let concl = node_id(EvidenceNodeKind::Conclusion, &conclusion.id);
            graph.push_conclusion_node(conclusion);
            for hypothesis in conclusion
                .primary_cause
                .iter()
                .chain(conclusion.contributing.iter())
            {
                graph.push_edge(
                    EvidenceEdgeKind::Derives,
                    &node_id(EvidenceNodeKind::CausalCandidate, &hypothesis.id),
                    &concl,
                    format!("conclusion:{}", conclusion.id),
                );
            }
            graph.push_field_evidence(
                &conclusion.supporting,
                EvidenceEdgeKind::Supports,
                &concl,
                &conclusion.id,
            );
            graph.push_field_evidence(
                &conclusion.contradicting,
                EvidenceEdgeKind::Refutes,
                &concl,
                &conclusion.id,
            );
        }

        // §19 关系表：四类成边、三类降级注记（D-290），一条都不许静默消失。
        for relation in input.relations {
            let hyp = node_id(EvidenceNodeKind::Hypothesis, &relation.hypothesis_id);
            match EvidenceEdgeKind::from_relation(relation.kind) {
                Some(kind) => {
                    // 关系里引用的证据也必须出现在图上，否则边指向空气。
                    let ev = node_id(EvidenceNodeKind::Evidence, &relation.evidence_id);
                    if !graph.nodes.contains_key(&ev) {
                        graph.insert(
                            EvidenceNodeKind::Evidence,
                            ev.clone(),
                            relation.evidence_id.clone(),
                            relation.quality,
                        );
                    }
                    graph.push_edge(kind, &ev, &hyp, format!("relation:{}", relation.id));
                }
                None => graph.annotations.push(RelationAnnotation {
                    on: hyp,
                    source: AnnotationSource::Relation(relation.kind),
                    counterpart: relation.evidence_id.clone(),
                    explanation: relation.explanation.clone(),
                }),
            }
        }

        graph.edges.sort();
        // 同一条 (起点, 终点, 边型) 可能由**两个来源**各声明一次（字段清单 + §7.7 关系表）。
        // 若只按结构体去重，`basis` 不同就会留下两条平行边，于是「有几条支持边」这个数
        // 取决于统计的是节点对还是声明次数——而 §24.3 的支持证据数量列走的是前者。
        // 这里按 (from, to, kind) 合并并把依据串并列保留：既让边集是一个**集合**，
        // 又不丢「两个来源都这么声明」这层可追溯信息（§19.2）。
        let mut merged: Vec<EvidenceEdge> = Vec::with_capacity(graph.edges.len());
        for edge in std::mem::take(&mut graph.edges) {
            match merged.last_mut() {
                Some(last)
                    if last.kind == edge.kind && last.from == edge.from && last.to == edge.to =>
                {
                    if last.basis != edge.basis && !last.basis.split('+').any(|b| b == edge.basis) {
                        last.basis.push('+');
                        last.basis.push_str(&edge.basis);
                    }
                }
                _ => merged.push(edge),
            }
        }
        graph.edges = merged;
        graph.annotations.sort_by(|a, b| {
            (&a.on, a.source.label(), &a.counterpart).cmp(&(
                &b.on,
                b.source.label(),
                &b.counterpart,
            ))
        });
        graph.annotations.dedup();
        graph
    }

    /// 把「字段里带的一组证据」落成节点，**且只在极性相符时**画边（假设/结论共用）。
    ///
    /// 判据取自 §8.3 的 `Evidence.polarity`，而不是取自「它躺在哪个字段里」：
    /// `supporting` 数组里出现一条 `NEUTRAL` 证据是可能发生的（引擎侧虽有过滤，但本层
    /// 不能把上游的正确性当前提——`evidence.rs::attach` 一改，这里就会静默画出
    /// 一条越权的「支持」边）。按字段名画边的后果是让图谱比比较表更乐观，而 §24.1
    /// 把两块并列放置正是为了让读者互查。不符者进 [`Self::annotations`] 而不是被删。
    fn push_field_evidence(
        &mut self,
        items: &[Evidence],
        kind: EvidenceEdgeKind,
        target: &str,
        target_raw_id: &str,
    ) {
        let expected = match kind {
            EvidenceEdgeKind::Supports => EvidencePolarity::Supporting,
            EvidenceEdgeKind::Refutes => EvidencePolarity::Contradicting,
            // 其余三型不由字段清单驱动（相关/派生来自关系表，验证来自验证结果）。
            _ => unreachable!("push_field_evidence 只承载支持与反驳"),
        };
        for evidence in items {
            let raw = evidence.evidence_id.to_string();
            let ev = node_id(EvidenceNodeKind::Evidence, &raw);
            self.insert(
                EvidenceNodeKind::Evidence,
                ev.clone(),
                evidence.title.clone(),
                evidence.quality,
            );
            if evidence.polarity == expected {
                self.push_edge(kind, &ev, target, format!("field:{target_raw_id}"));
                continue;
            }
            self.annotations.push(RelationAnnotation {
                on: target.to_string(),
                source: AnnotationSource::OffPolarity(evidence.polarity),
                counterpart: ev,
                explanation: format!(
                    "声明在 {target_raw_id} 的{}清单里，但 §8.3 极性为 {}",
                    if kind == EvidenceEdgeKind::Supports {
                        "支持"
                    } else {
                        "反驳"
                    },
                    polarity_tag(evidence.polarity),
                ),
            });
        }
    }

    fn push_node(&mut self, kind: EvidenceNodeKind, raw_id: &str, title: String) {
        debug_assert_eq!(
            EpistemicStatus::for_node_kind(kind).is_some(),
            kind != EvidenceNodeKind::Conclusion,
            "结论类没有静态落点，必须走 push_conclusion_node（D-291）"
        );
        let quality = kind.default_quality();
        // 唯一的 `unwrap`：断言已排除结论类，其余六类都有静态落点。
        let epistemic =
            EpistemicStatus::for_node_kind(kind).unwrap_or(EpistemicStatus::NotRecorded);
        self.insert_with(kind, node_id(kind, raw_id), title, quality, epistemic);
    }

    fn push_node_at(&mut self, kind: EvidenceNodeKind, id: String, title: String) {
        debug_assert_eq!(
            EpistemicStatus::for_node_kind(kind).is_some(),
            kind != EvidenceNodeKind::Conclusion,
            "结论类没有静态落点，必须走 push_conclusion_node（D-291）"
        );
        let quality = kind.default_quality();
        let epistemic =
            EpistemicStatus::for_node_kind(kind).unwrap_or(EpistemicStatus::NotRecorded);
        self.insert_with(kind, id, title, quality, epistemic);
    }

    /// 结论节点（§24.5 第四、五项的唯一构造点）。
    ///
    /// 结论的认识论地位取决于 §16.2 的状态而不是「它是个结论」，所以这里必须把
    /// `status` 传进来；走通用 `push_node` 会命中上面的 `debug_assert`。
    fn push_conclusion_node(&mut self, conclusion: &RootCauseConclusion) {
        let quality = EvidenceNodeKind::Conclusion.default_quality();
        let epistemic = EpistemicStatus::for_conclusion(conclusion.status);
        self.insert_with(
            EvidenceNodeKind::Conclusion,
            node_id(EvidenceNodeKind::Conclusion, &conclusion.id),
            conclusion.problem_statement.clone(),
            quality,
            epistemic,
        );
    }

    fn insert(&mut self, kind: EvidenceNodeKind, id: String, title: String, quality: QualityState) {
        let epistemic = EpistemicStatus::for_node_kind(kind)
            // 只有结论类没有静态落点；调用点是 §19 关系表里被引用到的证据，
            // 永不会是结论（结论节点由 `push_conclusion_node` 负责）。
            .unwrap_or(EpistemicStatus::NotRecorded);
        self.insert_with(kind, id, title, quality, epistemic);
    }

    fn insert_with(
        &mut self,
        kind: EvidenceNodeKind,
        id: String,
        title: String,
        quality: QualityState,
        epistemic: EpistemicStatus,
    ) {
        let node = EvidenceNode {
            id: id.clone(),
            kind,
            title: title.clone(),
            quality,
            epistemic,
        };
        // 已存在且不等同：以「更具体的一条」为准（空标题不得覆盖有标题的节点），
        // 其余情况保留先写入者，保证同一批输入的重跑结果一致。
        match self.nodes.get(&id) {
            Some(existing) if existing.title.trim().is_empty() && !title.trim().is_empty() => {
                self.nodes.insert(id, node);
            }
            Some(_) => {}
            None => {
                self.nodes.insert(id, node);
            }
        }
    }

    fn push_edge(&mut self, kind: EvidenceEdgeKind, from: &str, to: &str, basis: String) {
        let (from, to) = if kind.is_symmetric() && from > to {
            (to.to_string(), from.to_string())
        } else {
            (from.to_string(), to.to_string())
        };
        self.edges.push(EvidenceEdge {
            from,
            to,
            kind,
            basis,
        });
    }

    /// 全部节点（按 ID 字典序）。
    ///
    /// 不写 `#[must_use]`：`Iterator` 本身已是 must_use 类型，再叠一层只会让
    /// 属性与消息两头都要维护（clippy `double_must_use`）。
    pub fn nodes(&self) -> impl Iterator<Item = &EvidenceNode> {
        self.nodes.values()
    }

    /// 按 ID 取节点。
    #[must_use]
    pub fn node(&self, id: &str) -> Option<&EvidenceNode> {
        self.nodes.get(id)
    }

    /// 某类节点（§24.2 的七类分带，渲染层据此画泳道）。
    #[must_use]
    pub fn nodes_of(&self, kind: EvidenceNodeKind) -> Vec<&EvidenceNode> {
        self.nodes
            .values()
            .filter(|node| node.kind == kind)
            .collect()
    }

    /// 某一认识论地位的节点（§24.5 要求「明确区分」，分节列出即是区分）。
    #[must_use]
    pub fn nodes_of_epistemic(&self, status: EpistemicStatus) -> Vec<&EvidenceNode> {
        self.nodes
            .values()
            .filter(|node| node.epistemic == status)
            .collect()
    }

    /// §24.5 六项的节点计数（声明顺序，**计数为 0 也保留该行**）。
    ///
    /// 保留零行的理由与 §24.3 的未记录态同源：省略「未解决问题 0」会让读者以为
    /// 这一项没被评估，而实际上是被评估后确认没有——两者在诊断报告里不是同一件事。
    #[must_use]
    pub fn epistemic_counts(&self) -> Vec<(&'static str, usize)> {
        EpistemicStatus::ALL
            .iter()
            .map(|status| (status.spec_name(), self.nodes_of_epistemic(*status).len()))
            .collect()
    }

    /// 全部边（已排序去重）。
    #[must_use]
    pub fn edges(&self) -> &[EvidenceEdge] {
        &self.edges
    }

    /// 降级注记（不成边的三类关系）。
    #[must_use]
    pub fn annotations(&self) -> &[RelationAnnotation] {
        &self.annotations
    }

    /// 节点数。
    #[must_use]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// 出现过的节点类型数（七类齐全与否的可测判据）。
    #[must_use]
    pub fn distinct_kinds(&self) -> usize {
        let mut seen: Vec<EvidenceNodeKind> = self.nodes.values().map(|node| node.kind).collect();
        seen.sort_unstable();
        seen.dedup();
        seen.len()
    }

    /// 按边型统计的边数（§24.2「五型必须可分别呈现」的直接判据）。
    #[must_use]
    pub fn edge_count_of(&self, kind: EvidenceEdgeKind) -> usize {
        self.edges.iter().filter(|edge| edge.kind == kind).count()
    }

    /// 假设节点里「没有任何证据边连进来」的那些。
    ///
    /// 「图上有个假设节点却没有任何证据/验证连着它」是证据图谱最坏的一种误导：
    /// 读者会默认它已被支撑。所以这个查询必须存在，并且报告要把它写出来。
    #[must_use]
    pub fn hypotheses_without_evidence_edge(&self) -> Vec<String> {
        self.nodes_of(EvidenceNodeKind::Hypothesis)
            .into_iter()
            .filter(|node| {
                !self.edges.iter().any(|edge| {
                    edge.to == node.id
                        && matches!(
                            edge.kind,
                            EvidenceEdgeKind::Supports
                                | EvidenceEdgeKind::Refutes
                                | EvidenceEdgeKind::Verifies
                        )
                })
            })
            .map(|node| node.id.clone())
            .collect()
    }

    /// 同一对节点之间同时挂着「支持」与「反驳」的场合（逐个点名）。
    ///
    /// 端点组合表挡不住这一类：`Evidence→Hypothesis` 本来就要同时承载两型（§24.2
    /// 把支持与反驳都列进来正是为此），所以歧义不在**类型级**而在**实例级**——同一条
    /// 证据既进了某假设的 `supporting` 又进了它的 `contradicting`。图上画成两条方向
    /// 相反的线，读者会读成「证据互相冲突」（§16.2 的 INCONCLUSIVE），而事实是数据
    /// 自相矛盾，要回到 §8.3 重判极性。因此这里只点名、不自动择一：替读者挑一边同样是
    /// 伪造结论。
    #[must_use]
    pub fn contradictory_pairs(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        for edge in &self.edges {
            if edge.kind != EvidenceEdgeKind::Supports {
                continue;
            }
            if self.edges.iter().any(|other| {
                other.kind == EvidenceEdgeKind::Refutes
                    && other.from == edge.from
                    && other.to == edge.to
            }) {
                out.push((edge.from.clone(), edge.to.clone()));
            }
        }
        out.sort();
        out.dedup();
        out
    }

    /// 按 §24.2 列举顺序给出的分带（泳道顺序 = 规范顺序，不由渲染层自行决定）。
    #[must_use]
    pub fn bands(&self) -> Vec<(&'static str, Vec<String>)> {
        EvidenceNodeKind::ALL
            .iter()
            .map(|kind| {
                let ids = self
                    .nodes_of(*kind)
                    .into_iter()
                    .map(|node| node.id.clone())
                    .collect();
                (kind.spec_name(), ids)
            })
            .collect()
    }

    /// 证据极性是否与图上边型打架（§8.3 与 §24.2 不许互相打脸）。
    #[must_use]
    pub fn polarity_conflicts(&self, polarity: &[(&str, EvidencePolarity)]) -> Vec<String> {
        let mut out = Vec::new();
        for (raw_id, declared) in polarity {
            let id = node_id(EvidenceNodeKind::Evidence, raw_id);
            let supports = self
                .edges
                .iter()
                .any(|edge| edge.from == id && edge.kind == EvidenceEdgeKind::Supports);
            let refutes = self
                .edges
                .iter()
                .any(|edge| edge.from == id && edge.kind == EvidenceEdgeKind::Refutes);
            let bad = match declared {
                EvidencePolarity::Supporting => refutes,
                EvidencePolarity::Contradicting => supports,
                // 中性 / 限定背景 / 未记录：图上出现任何一条极性边都是打脸
                EvidencePolarity::Neutral
                | EvidencePolarity::Contextual
                | EvidencePolarity::Unknown => supports || refutes,
            };
            if bad {
                out.push(format!(
                    "{id}: 声明为 {} 却与图上边型不符",
                    polarity_tag(*declared)
                ));
            }
        }
        out
    }

    /// 测试专用：绕过 `build()` 直接塞一条边/节点，用来证明 `validate()` 真的在判
    /// 端点组合而不是在判一个恒真条件（生产代码走不到这里，`build()` 是唯一入口）。
    #[cfg(test)]
    pub(crate) fn inject_edge_for_test(&mut self, edge: EvidenceEdge) {
        self.edges.push(edge);
        self.edges.sort();
    }

    #[cfg(test)]
    pub(crate) fn inject_node_for_test(&mut self, node: EvidenceNode) {
        self.nodes.insert(node.id.clone(), node);
    }

    /// 结构性自检：悬空端点、非法端点组合、对称边未归一化、空标题节点。
    #[must_use]
    pub fn validate(&self) -> Vec<GraphDefect> {
        let mut defects = Vec::new();
        for node in self.nodes.values() {
            if node.title.trim().is_empty() {
                defects.push(GraphDefect::UntitledNode {
                    id: node.id.clone(),
                });
            }
            if !node.epistemic.is_permitted_on(node.kind) {
                defects.push(GraphDefect::EpistemicMismatch {
                    id: node.id.clone(),
                    kind: node.kind,
                    found: node.epistemic,
                });
            }
        }
        for edge in &self.edges {
            let Some(from) = self.nodes.get(&edge.from) else {
                defects.push(GraphDefect::DanglingEdge {
                    edge: edge.clone(),
                    side: "from",
                });
                continue;
            };
            let Some(to) = self.nodes.get(&edge.to) else {
                defects.push(GraphDefect::DanglingEdge {
                    edge: edge.clone(),
                    side: "to",
                });
                continue;
            };
            if !pair_is_allowed(edge.kind, from.kind, to.kind) {
                defects.push(GraphDefect::DisallowedPair {
                    edge: edge.clone(),
                    from: from.kind,
                    to: to.kind,
                });
            }
            if edge.kind.is_symmetric() && edge.from.as_str() > edge.to.as_str() {
                defects.push(GraphDefect::UnorderedSymmetricEdge { edge: edge.clone() });
            }
        }
        defects
    }
}

/// 节点 ID 的唯一构造点（前缀 + domain 标识）。
#[must_use]
pub fn node_id(kind: EvidenceNodeKind, raw_id: &str) -> String {
    format!("{}{raw_id}", kind.id_prefix())
}

/// `EvidencePolarity` 的稳定标签（domain 侧只有 `SPEC_TAGS` 数组，这里按同序取名）。
#[must_use]
pub const fn polarity_tag(polarity: EvidencePolarity) -> &'static str {
    match polarity {
        EvidencePolarity::Supporting => "SUPPORTING",
        EvidencePolarity::Contradicting => "CONTRADICTING",
        EvidencePolarity::Neutral => "NEUTRAL",
        EvidencePolarity::Contextual => "CONTEXTUAL",
        EvidencePolarity::Unknown => "UNKNOWN",
    }
}

#[cfg(test)]
mod tests;
