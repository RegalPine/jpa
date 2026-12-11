//! 因果候选分析与跨域机制（JPA-04-012 §9 因果候选分析、§10 跨域根因分析）。
//!
//! ## 本模块**不能**证明因果（§9.1 原文）
//!
//! 「它不是严格的因果实验，也不能仅凭观察数据证明因果。」因此 [`CausalCandidate`] 的
//! 终态最高只到「关系类型 + 待验证要求」，**没有** `is_cause: bool` 字段。
//! 任何把它读成结论的调用点都是越权：[`crate::conclusion`] 在构造 `CONFIRMED` 时
//! 要求验证结果在场（§16.5 第 6 条），正是为此。
//!
//! ## 图遍历自研，不引 petgraph（入口文档 **O4** 零新增外部 crate）
//!
//! [`reachable_causes`] 是显式栈的深度受限 DFS；节点身份用 `(family, leaf)` 的
//! 规范串而不是 arena 索引，因此结果与插入顺序无关（§11 排序的可重放前提）。
//! 深度上界 [`MAX_MECHANISM_DEPTH`] 来自 §9.4 示例路径的三跳再加一跳余量，
//! 是一个**防御性**常数而不是算法参数（不做无界搜索，避免 §25.3 预算失控）。
//!
//! ## §9.5 混杂因素是「扣分项」而不是「过滤器」
//!
//! 八个混杂因素在场时，机制仍可成立，但 [`CausalCandidate::confidence_ceiling`] 下降。
//! 直接丢弃会让「流量翻倍导致的一切」永远查不出来（漏报），而无条件接受则会把
//! 负载变化误诊为代码退化（误报）—— 这两侧都各有一个用例钉住。

use serde::{Deserialize, Serialize};

use jpa_domain::root_cause::{HypothesisFamily, RootCauseHypothesis};
use jpa_kernel::Confidence;

use crate::context::SymptomClass;
use crate::error::{DiagnosticError, DiagnosticResult};
use crate::evidence::TemporalRelation;

/// 机制路径的最大跳数（模块头依据）。
pub const MAX_MECHANISM_DEPTH: usize = 4;

/// §9.3 关系类型（七项，**逐字**）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CausalRelationKind {
    /// 潜在原因。
    PotentialCause,
    /// 促成因素。
    ContributingFactor,
    /// 中介因素（在因果链上但非源头）。
    MediatingFactor,
    /// 相关。
    CorrelatedWith,
    /// 共同原因候选。
    CommonCauseCandidate,
    /// 是结果而非原因。
    ConsequenceOf,
    /// 关系未知。
    UnknownRelationship,
}

impl CausalRelationKind {
    /// §9.3 七项。
    pub const ALL: [CausalRelationKind; 7] = [
        CausalRelationKind::PotentialCause,
        CausalRelationKind::ContributingFactor,
        CausalRelationKind::MediatingFactor,
        CausalRelationKind::CorrelatedWith,
        CausalRelationKind::CommonCauseCandidate,
        CausalRelationKind::ConsequenceOf,
        CausalRelationKind::UnknownRelationship,
    ];

    /// 字面值（`root_cause_conclusion.causal_relation` 列，Stage 3 加列）。
    pub const fn label(self) -> &'static str {
        match self {
            CausalRelationKind::PotentialCause => "POTENTIAL_CAUSE",
            CausalRelationKind::ContributingFactor => "CONTRIBUTING_FACTOR",
            CausalRelationKind::MediatingFactor => "MEDIATING_FACTOR",
            CausalRelationKind::CorrelatedWith => "CORRELATED_WITH",
            CausalRelationKind::CommonCauseCandidate => "COMMON_CAUSE_CANDIDATE",
            CausalRelationKind::ConsequenceOf => "CONSEQUENCE_OF",
            CausalRelationKind::UnknownRelationship => "UNKNOWN_RELATIONSHIP",
        }
    }

    /// 该关系是否允许假设作为「因」出现在结论里。
    ///
    /// `ConsequenceOf` 是最需要这一条的取值：GC 频率上升既可能是因也可能是果，
    /// 把它当因写进结论会把 §10.3 末句明令区分的两件事折叠成一件事。
    pub const fn may_be_the_cause(self) -> bool {
        matches!(
            self,
            CausalRelationKind::PotentialCause
                | CausalRelationKind::ContributingFactor
                | CausalRelationKind::MediatingFactor
        )
    }
}

/// §9.5 混杂因素（八项，**逐字**对应规范列表）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Confounder {
    /// 流量变化。
    TrafficChange,
    /// CPU 配额变化。
    CpuQuotaChange,
    /// 容器资源变化。
    ContainerResourceChange,
    /// JVM 重启。
    JvmRestart,
    /// 部署版本变化。
    DeploymentVersionChange,
    /// 采集策略变化。
    CollectionPolicyChange,
    /// 下游服务变化。
    DownstreamServiceChange,
    /// 测试环境差异。
    TestEnvironmentDifference,
}

impl Confounder {
    /// §9.5 八项。
    pub const ALL: [Confounder; 8] = [
        Confounder::TrafficChange,
        Confounder::CpuQuotaChange,
        Confounder::ContainerResourceChange,
        Confounder::JvmRestart,
        Confounder::DeploymentVersionChange,
        Confounder::CollectionPolicyChange,
        Confounder::DownstreamServiceChange,
        Confounder::TestEnvironmentDifference,
    ];

    /// 字面值。
    pub const fn label(self) -> &'static str {
        match self {
            Confounder::TrafficChange => "TRAFFIC_CHANGE",
            Confounder::CpuQuotaChange => "CPU_QUOTA_CHANGE",
            Confounder::ContainerResourceChange => "CONTAINER_RESOURCE_CHANGE",
            Confounder::JvmRestart => "JVM_RESTART",
            Confounder::DeploymentVersionChange => "DEPLOYMENT_VERSION_CHANGE",
            Confounder::CollectionPolicyChange => "COLLECTION_POLICY_CHANGE",
            Confounder::DownstreamServiceChange => "DOWNSTREAM_SERVICE_CHANGE",
            Confounder::TestEnvironmentDifference => "TEST_ENVIRONMENT_DIFFERENCE",
        }
    }

    /// 该项是否会直接改变观测数据本身（`CollectionPolicyChange` 与 `JvmRestart` 是
    /// 唯二「证据不再可比」而非「性能确实变化」的因素）。
    pub const fn invalidates_comparison(self) -> bool {
        matches!(
            self,
            Confounder::CollectionPolicyChange | Confounder::JvmRestart
        )
    }

    /// 置信度上限扣减（每项 0.15，见 [`CausalCandidate::confidence_ceiling`]）。
    ///
    /// 常数出处：§11.4 的 \(U\)「关键证据缺失程度」在同一归一化尺度上的对偶量，
    /// 取「一个混杂因素 ≈ 一个关键证据缺失」的等权约定。**不是**拟合值，
    /// 改动即需回写 `JPA-ADR-009`（R-77）。
    pub const fn confidence_penalty(self) -> f64 {
        0.15
    }
}

/// §9.4 机制路径的一个节点。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MechanismNode {
    /// 节点名（§10 各子节的分析维度用词，如 `Lock Contention`）。
    pub name: String,
    /// 所属假设族（`None` 表示中间机制节点不对应任何假设，如 `Thread Waiting`）。
    pub family: Option<HypothesisFamily>,
}

impl MechanismNode {
    /// 构造机制节点。
    pub fn new(name: impl Into<String>, family: Option<HypothesisFamily>) -> Self {
        MechanismNode {
            name: name.into(),
            family,
        }
    }

    /// 规范身份（跳数无关，用于图去重）。
    pub fn canonical(&self) -> String {
        match self.family {
            Some(family) => format!("{}::{:?}", self.name, family),
            None => format!("{}::MECHANISM", self.name),
        }
    }
}

/// 一条机制解释路径（§9.4「必须明确解释路径」）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MechanismPath {
    /// 路径节点，按因果方向排列（`nodes[i] → nodes[i+1]`）。
    pub nodes: Vec<MechanismNode>,
    /// 每条边的依据文字（长度必为 `nodes.len() - 1`）。
    pub edge_rationale: Vec<String>,
}

impl MechanismPath {
    /// §9.4 示例路径（锁竞争 → 线程等待 → 队列增长 → 延迟上升）。
    ///
    /// 这条路径同时是 [`Self::min_length`] 的出处：规范给的示例是四节点三边。
    pub fn section_9_4_example() -> Self {
        MechanismPath {
            nodes: vec![
                MechanismNode::new("Lock Contention", Some(HypothesisFamily::Concurrency)),
                MechanismNode::new("Thread Waiting", None),
                MechanismNode::new("Request Queue Growth", None),
                MechanismNode::new(
                    "Request Latency Increase",
                    Some(HypothesisFamily::Application),
                ),
            ],
            edge_rationale: vec![
                "持锁线程阻塞竞争线程".to_string(),
                "等待线程占用请求处理位".to_string(),
                "队列等待计入请求墙钟时间".to_string(),
            ],
        }
    }

    /// 最小节点数（≥3 才叫路径；两节点只是一个断言）。
    pub const fn min_length() -> usize {
        3
    }

    /// 结构校验（§9.4 + §9.1 的边界）。
    pub fn validate(&self) -> DiagnosticResult<()> {
        if self.nodes.len() < Self::min_length() {
            return Err(DiagnosticError::InsufficientEvidence);
        }
        if self.nodes.len() > MAX_MECHANISM_DEPTH {
            return Err(DiagnosticError::ResourceBudgetExceeded);
        }
        if self.edge_rationale.len() != self.nodes.len() - 1 {
            return Err(DiagnosticError::InvalidContext);
        }
        if self
            .edge_rationale
            .iter()
            .any(|rationale| rationale.trim().is_empty())
        {
            // 「A → B」后面什么都不写，就是 §9.1 说的「仅凭观察数据证明因果」。
            return Err(DiagnosticError::InsufficientEvidence);
        }
        let mut seen: Vec<String> = Vec::new();
        for node in &self.nodes {
            let key = node.canonical();
            if seen.contains(&key) {
                // 自环不是解释，是把结论循环论证（§9.4 的路径是有向无环的）。
                return Err(DiagnosticError::HypothesisConflict);
            }
            seen.push(key);
        }
        Ok(())
    }

    /// 起点（因侧）。
    pub fn head(&self) -> Option<&MechanismNode> {
        self.nodes.first()
    }

    /// 终点（果侧，即症状）。
    pub fn tail(&self) -> Option<&MechanismNode> {
        self.nodes.last()
    }

    /// 从 `head` 起沿路径可达的节点数（含自身）。
    pub fn reach(&self) -> usize {
        self.nodes.len()
    }
}

/// §9.2 因果候选（十项，逐项）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CausalCandidate {
    /// 1/10 因候选。
    pub cause: String,
    /// 2/10 果候选（通常就是症状本身）。
    pub effect: String,
    /// 3/10 机制。
    pub mechanism: String,
    /// 4/10 前置条件。
    pub preconditions: Vec<String>,
    /// 5/10 时间兼容性（§8 的输出；`None` 表示时间关系不可判）。
    pub temporal: Option<TemporalRelation>,
    /// 6/10 支持证据数（**只数极性与独立来源**，见 [`crate::evidence`]）。
    pub evidence_support: usize,
    /// 7/10 反驳证据数。
    pub evidence_contradiction: usize,
    /// 8/10 替代解释（§9.6 第 3 问）。
    pub alternative_explanations: Vec<String>,
    /// 9/10 置信度。
    pub confidence: Confidence,
    /// 10/10 验证要求（§14 的入参）。
    pub verification_requirements: Vec<String>,
    /// 关系类型（§9.3）。
    pub relation: CausalRelationKind,
    /// 在场混杂因素（§9.5）。
    pub confounders: Vec<Confounder>,
    /// 机制路径（§9.4；空表示只有单跳断言）。
    pub path: Option<MechanismPath>,
}

impl CausalCandidate {
    /// §9.2 十项清单。
    pub const FIELD_NAMES: [&'static str; 10] = [
        "cause_candidate",
        "effect_candidate",
        "mechanism",
        "preconditions",
        "temporal_compatibility",
        "evidence_support",
        "evidence_contradiction",
        "alternative_explanations",
        "confidence",
        "verification_requirements",
    ];

    /// 混杂因素扣减后的置信度上限（§11.4 的 \(C\)/\(U\) 之外的第三道压）。
    pub fn confidence_ceiling(&self) -> f64 {
        let penalty: f64 = self
            .confounders
            .iter()
            .map(|factor| factor.confidence_penalty())
            .sum();
        (1.0 - penalty).max(0.0)
    }

    /// 时间关系是否兼容「因在前」（§8.5 的必要非充分条件）。
    pub fn temporal_is_compatible(&self) -> bool {
        self.temporal
            .as_ref()
            .is_some_and(TemporalRelation::may_orient_causality)
    }

    /// 该候选能否进入 `CONFIRMED` 的机制链。
    ///
    /// 四条件全要：关系允许作因、时间兼容、有替代解释清单（说明比较过）、机制路径合法。
    /// 少任一条件只影响「能否定论」，不影响它继续参与排序（§11.1「排序不是最终因果证明」）。
    pub fn may_be_confirmed(&self) -> bool {
        self.relation.may_be_the_cause()
            && self.temporal_is_compatible()
            && !self.alternative_explanations.is_empty()
            // §9.1：定论要能拿出逐边可检验的机制路径。只有方向、没有链条，
            // 拿到的只是时序相关，不是机制。
            && self.path.as_ref().is_some_and(|path| path.validate().is_ok())
            && self.confidence.value() as f64 <= self.confidence_ceiling()
    }

    /// §11.4 分量 \(M\)（机制合理程度），∈ [0,1]。
    ///
    /// 由路径长度、每跳是否有依据、是否有替代解释三件构成；**不读**任何拟合权重。
    pub fn mechanism_plausibility(&self) -> f64 {
        let path_factor = match &self.path {
            Some(path) if path.validate().is_ok() => {
                let hops = path.nodes.len() - 1;
                // 一跳 0.5，两跳 0.7，三跳 0.9，四跳封顶：路径越长越容易编，
                // 因此收益递减而风险递增。
                (0.3 + 0.2 * hops as f64).min(0.9)
            }
            Some(_) => 0.05,
            // ↑ 非法路径比「干脆没给路径」更不可信：声称了一条解释链却经不起
            // §9.4 的逐边检验，比承认「只有断言」更接近编造（用例
            // `mechanism_plausibility_rewards_explained_alternatives_not_path_length`）。
            None => 0.1,
        };
        let alternatives = if self.alternative_explanations.is_empty() {
            0.6
        } else {
            1.0
        };
        (path_factor * alternatives).clamp(0.0, 1.0)
    }
}

/// §9.6 反事实三问（**逐字**，问句本身即报告措辞）。
pub const COUNTERFACTUAL_QUESTIONS: [&str; 3] = [
    "如果没有该因素，目标性能现象是否仍可能发生？",
    "如果该因素恢复正常，目标指标是否随之恢复？",
    "是否存在其他因素能够解释相同现象？",
];

/// 反事实是否可用观察数据回答（§9.6 末句「观察数据通常无法直接回答反事实问题」）。
pub fn counterfactual_is_answerable(candidate: &CausalCandidate) -> bool {
    // 第 2 问要求「因素恢复正常后指标随之恢复」——这是干预观测（§15）而非观察，
    // 因此只有在存在已完成的验证结果（体现为 temporal 在场且已定序）时才可答。
    candidate.temporal_is_compatible() && !candidate.verification_requirements.is_empty()
}

/// §10 各子节的跨域机制模板（cause → effect 的最小可复核路径）。
///
/// 每条都是 §10 正文里出现过的用词，不引入新节点名（避免机制库成为第二套本体）。
pub fn mechanism_for(symptom: SymptomClass) -> Option<MechanismPath> {
    match symptom {
        SymptomClass::Contention | SymptomClass::Queueing => {
            Some(MechanismPath::section_9_4_example())
        }
        SymptomClass::GcPressure => Some(MechanismPath {
            nodes: vec![
                MechanismNode::new("Allocation Pressure", Some(HypothesisFamily::Application)),
                MechanismNode::new("Young GC Frequency Increase", None),
                MechanismNode::new(
                    "Request Latency Increase",
                    Some(HypothesisFamily::Application),
                ),
            ],
            edge_rationale: vec![
                "分配速率决定年轻代填满速度".to_string(),
                "GC 停顿计入请求墙钟时间".to_string(),
            ],
        }),
        SymptomClass::MemoryRetention => Some(MechanismPath {
            nodes: vec![
                MechanismNode::new(
                    "Long-lived Reference Chain",
                    Some(HypothesisFamily::Resource),
                ),
                MechanismNode::new("Post-GC Heap Floor Rise", None),
                MechanismNode::new("GC Pause Growth", None),
                MechanismNode::new(
                    "Request Latency Increase",
                    Some(HypothesisFamily::Application),
                ),
            ],
            edge_rationale: vec![
                "保留对象抬高堆谷底".to_string(),
                "谷底上升使并发回收更频繁".to_string(),
                "停顿计入请求墙钟时间".to_string(),
            ],
        }),
        SymptomClass::ResourcePressure => Some(MechanismPath {
            nodes: vec![
                MechanismNode::new("Hot Method CPU Time", Some(HypothesisFamily::Application)),
                MechanismNode::new("Runnable Thread Starvation", None),
                MechanismNode::new(
                    "Request Latency Increase",
                    Some(HypothesisFamily::Application),
                ),
            ],
            edge_rationale: vec![
                "热点方法占用核时间".to_string(),
                "可运行线程排队等待 CPU".to_string(),
            ],
        }),
        SymptomClass::DependencyLatency => Some(MechanismPath {
            nodes: vec![
                MechanismNode::new(
                    "Downstream Span Duration Rise",
                    Some(HypothesisFamily::Dependency),
                ),
                MechanismNode::new("Critical Path Lengthening", None),
                MechanismNode::new(
                    "Request Latency Increase",
                    Some(HypothesisFamily::Application),
                ),
            ],
            edge_rationale: vec![
                "下游 Span 位于关键路径".to_string(),
                "关键路径长度即请求延迟".to_string(),
            ],
        }),
        SymptomClass::JvmInternalDelay => Some(MechanismPath {
            nodes: vec![
                MechanismNode::new("Time To Safepoint Rise", Some(HypothesisFamily::Jvm)),
                MechanismNode::new("Application Thread Stall", None),
                MechanismNode::new(
                    "Request Latency Increase",
                    Some(HypothesisFamily::Application),
                ),
            ],
            edge_rationale: vec![
                "所有线程须先到达 safepoint".to_string(),
                "到达等待计入请求墙钟时间".to_string(),
            ],
        }),
        SymptomClass::ExecutionSlowdown => Some(MechanismPath {
            nodes: vec![
                MechanismNode::new("Method Self Time Rise", Some(HypothesisFamily::Application)),
                MechanismNode::new("Span Duration Increase", None),
                MechanismNode::new(
                    "Request Latency Increase",
                    Some(HypothesisFamily::Application),
                ),
            ],
            edge_rationale: vec![
                "方法自身耗时上升传导到 Span".to_string(),
                "Span 串接后构成请求延迟".to_string(),
            ],
        }),
        SymptomClass::ThroughputDegradation | SymptomClass::ErrorPropagation => None,
    }
}

/// 有向边（供 [`reachable_causes`] 与 §24.2 证据图谱投影使用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectedEdge {
    /// 因侧节点。
    pub from: String,
    /// 果侧节点。
    pub to: String,
}

/// 从给定节点出发沿边可达的节点集合（深度受 [`MAX_MECHANISM_DEPTH`] 约束）。
///
/// 显式栈 + 去重，不用递归：机制路径深度是常数上界，递归只是把栈溢出留给运行时。
pub fn reachable_causes(origin: &str, edges: &[DirectedEdge]) -> Vec<String> {
    let mut visited: Vec<String> = vec![origin.to_string()];
    let mut stack: Vec<(String, usize)> = vec![(origin.to_string(), 0)];
    while let Some((node, depth)) = stack.pop() {
        if depth >= MAX_MECHANISM_DEPTH {
            continue;
        }
        for edge in edges {
            if edge.from == node && !visited.contains(&edge.to) {
                visited.push(edge.to.clone());
                stack.push((edge.to.clone(), depth + 1));
            }
        }
    }
    visited.sort();
    visited.dedup();
    visited
}

/// 由假设构造因果候选（§22.2 `CausalAnalyzer::analyze`）。
pub fn candidate_for(
    hypothesis: &RootCauseHypothesis,
    effect: &str,
    temporal: Option<TemporalRelation>,
    confounders: Vec<Confounder>,
    alternative_explanations: Vec<String>,
) -> CausalCandidate {
    let relation = if temporal
        .as_ref()
        .is_some_and(TemporalRelation::wording_is_correlational)
    {
        // 时间关系不可定向时，最多说到「相关」（§8.5）。
        CausalRelationKind::CorrelatedWith
    } else if confounders.iter().any(|c| c.invalidates_comparison()) {
        CausalRelationKind::CommonCauseCandidate
    } else {
        CausalRelationKind::PotentialCause
    };
    let support = hypothesis.supporting.len();
    let contradiction = hypothesis.contradicting.len();
    // 置信度不在此处发明：由 §11.4 的分量给出，这里只放一个与证据数单调相关的
    // 保守初值，供排序前的筛选使用。
    let ceiling = (1.0
        - confounders
            .iter()
            .map(|f| f.confidence_penalty())
            .sum::<f64>())
    .max(0.0);
    CausalCandidate {
        cause: hypothesis.leaf.clone(),
        effect: effect.to_string(),
        mechanism: hypothesis.mechanism.clone(),
        preconditions: hypothesis.preconditions.clone(),
        temporal,
        evidence_support: support,
        evidence_contradiction: contradiction,
        alternative_explanations,
        confidence: Confidence::new((0.2 * support as f32).min(ceiling as f32))
            .expect("上界由 ceiling 钳制在 [0,1]"),
        verification_requirements: hypothesis
            .expected_observations
            .iter()
            .map(|observation| format!("需观测：{observation}"))
            .collect(),
        relation,
        confounders,
        path: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evidence::{relate, Proximity};
    use crate::verification::VerificationMethod;
    use jpa_domain::relation::{EntityRef, EntityType};
    use jpa_domain::root_cause::{HypothesisFamily, HypothesisOrigin, RootCauseHypothesis};
    use jpa_domain::temporal::{BoundaryType, ObservationWindow, TemporalRelationType};
    use jpa_kernel::Timestamp;

    fn window(start: i64, end: i64) -> ObservationWindow {
        ObservationWindow::new(
            Timestamp::from_unix_millis(start),
            Timestamp::from_unix_millis(end),
            BoundaryType::ClosedClosed,
        )
    }

    fn hypothesis() -> RootCauseHypothesis {
        RootCauseHypothesis::new(
            "h-1",
            HypothesisFamily::Concurrency,
            "Lock Contention",
            "锁竞争导致请求排队",
            EntityRef::new(EntityType::JvmInstance, "jvm-1").expect("身份非空"),
            "持锁线程阻塞竞争者，队列积压",
            vec!["BLOCKED 线程占比上升".into()],
            vec!["无锁持有者集中".into()],
            VerificationMethod::LockAnalysis.label(),
            HypothesisOrigin::Rule,
        )
        .expect("五条件齐备")
    }

    #[test]
    fn the_section_9_lexicons_have_their_stated_cardinality() {
        assert_eq!(CausalRelationKind::ALL.len(), 7, "§9.3 七项");
        assert_eq!(Confounder::ALL.len(), 8, "§9.5 八项");
        assert_eq!(COUNTERFACTUAL_QUESTIONS.len(), 3, "§9.6 三问");
        assert_eq!(CausalCandidate::FIELD_NAMES.len(), 10, "§9.2 十项");
        assert_eq!(MAX_MECHANISM_DEPTH, 4);
        assert!(CausalCandidate::FIELD_NAMES.contains(&"temporal_compatibility"));
        // §9.3 里唯一「果」向的取值必须被排除在「因」之外。
        assert!(!CausalRelationKind::ConsequenceOf.may_be_the_cause());
        assert!(!CausalRelationKind::CorrelatedWith.may_be_the_cause());
        assert!(CausalRelationKind::PotentialCause.may_be_the_cause());
    }

    #[test]
    fn the_section_9_4_example_path_is_the_canonical_four_node_three_edge_shape() {
        let path = MechanismPath::section_9_4_example();
        assert_eq!(path.nodes.len(), 4);
        assert_eq!(path.edge_rationale.len(), 3);
        assert_eq!(path.validate(), Ok(()));
        assert_eq!(path.head().expect("有起点").name, "Lock Contention");
        assert_eq!(
            path.tail().expect("有终点").name,
            "Request Latency Increase"
        );
    }

    #[test]
    fn a_two_node_path_is_an_assertion_not_a_mechanism() {
        let thin = MechanismPath {
            nodes: vec![
                MechanismNode::new("GC Pause", Some(HypothesisFamily::Jvm)),
                MechanismNode::new("Slow Request", None),
            ],
            edge_rationale: vec!["GC 会让请求变慢".to_string()],
        };
        assert_eq!(thin.validate(), Err(DiagnosticError::InsufficientEvidence));
        let circular = MechanismPath {
            nodes: vec![
                MechanismNode::new("A", None),
                MechanismNode::new("B", None),
                MechanismNode::new("A", None),
            ],
            edge_rationale: vec!["a→b".into(), "b→a".into()],
        };
        assert_eq!(
            circular.validate(),
            Err(DiagnosticError::HypothesisConflict)
        );
        let unexplained = MechanismPath {
            edge_rationale: vec!["a→b".into(), "   ".into(), "c→d".into()],
            ..MechanismPath::section_9_4_example()
        };
        assert_eq!(
            unexplained.validate(),
            Err(DiagnosticError::InsufficientEvidence)
        );
        let unbalanced = MechanismPath {
            edge_rationale: vec!["只有一条依据".into()],
            ..MechanismPath::section_9_4_example()
        };
        assert_eq!(unbalanced.validate(), Err(DiagnosticError::InvalidContext));
    }

    #[test]
    fn a_confounding_factor_lowers_the_ceiling_instead_of_filtering_out() {
        // 模块头的双侧纪律：混杂是扣分项，不是过滤器。
        let candidate = CausalCandidate {
            confounders: vec![Confounder::TrafficChange, Confounder::CpuQuotaChange],
            confidence: Confidence::new(0.5).expect("定义域内"),
            evidence_support: 3,
            ..candidate_fixture(None)
        };
        assert!((candidate.confidence_ceiling() - 0.7).abs() < 1e-9);
        let heavy = CausalCandidate {
            confounders: Confounder::ALL.to_vec(),
            ..candidate.clone()
        };
        assert!(
            candidate.evidence_support > 0,
            "夹具必须带支持证据，否则下面的相等断言空转"
        );
        assert_eq!(
            candidate.evidence_support, heavy.evidence_support,
            "混杂只压上限，不得改动已有证据计数（模块头：扣分项不是过滤器）"
        );
        assert_eq!(
            heavy.confidence_ceiling(),
            0.0,
            "八项全在场时不得留下任何置信度"
        );
    }

    #[test]
    fn an_unorientable_temporal_relation_downgrades_to_correlated() {
        // §8.5 的可判定形式：时间上说不清先后 ⇒ 关系最多是 CORRELATED_WITH。
        let ambiguous = relate(
            "lock-rise",
            "latency-rise",
            &window(1_000, 2_000),
            &window(1_900, 3_000),
            200,
            true,
            100,
        );
        assert!(!ambiguous.may_orient_causality());
        let candidate = candidate_for(
            &hypothesis(),
            "P99 上升",
            Some(ambiguous),
            vec![],
            vec!["GC 停顿".into()],
        );
        assert_eq!(candidate.relation, CausalRelationKind::CorrelatedWith);
        assert!(!candidate.may_be_confirmed());
        // 明确「因在前」时才有机会。
        let ordered = relate(
            "deploy",
            "latency-rise",
            &window(0, 100),
            &window(500, 900),
            10,
            true,
            100,
        );
        assert_eq!(ordered.relation, TemporalRelationType::Before);
        assert_eq!(
            ordered.proximity,
            Proximity::Beyond,
            "相隔 400ms 超出 100ms 容差"
        );
        let oriented = candidate_for(
            &hypothesis(),
            "P99 上升",
            Some(ordered),
            vec![],
            vec!["GC 停顿".into()],
        );
        assert_eq!(oriented.relation, CausalRelationKind::PotentialCause);
        assert!(oriented.temporal_is_compatible());
        assert!(
            !oriented.may_be_confirmed(),
            "没有机制路径时即使方向明确也不得定论（§9.1）"
        );
    }

    #[test]
    fn a_collection_policy_change_makes_the_effect_a_common_cause_candidate() {
        let candidate = candidate_for(
            &hypothesis(),
            "P99 上升",
            Some(relate(
                "a",
                "b",
                &window(0, 100),
                &window(500, 900),
                10,
                true,
                1_000,
            )),
            vec![Confounder::CollectionPolicyChange],
            vec!["采样率下降".into()],
        );
        assert_eq!(candidate.relation, CausalRelationKind::CommonCauseCandidate);
        assert!(Confounder::CollectionPolicyChange.invalidates_comparison());
        assert!(!Confounder::TrafficChange.invalidates_comparison());
    }

    #[test]
    fn mechanism_plausibility_rewards_explained_alternatives_not_path_length() {
        let with_alternatives = CausalCandidate {
            alternative_explanations: vec!["GC".into()],
            ..candidate_fixture(None)
        };
        let without = CausalCandidate {
            alternative_explanations: vec![],
            ..with_alternatives.clone()
        };
        assert!(
            with_alternatives.mechanism_plausibility() > without.mechanism_plausibility(),
            "没比较过替代解释的机制不得比比较过的更可信（§9.6 第 3 问）"
        );
        let with_path = CausalCandidate {
            path: Some(MechanismPath::section_9_4_example()),
            ..with_alternatives.clone()
        };
        assert!(
            with_path.mechanism_plausibility() > with_alternatives.mechanism_plausibility(),
            "有明确解释路径应当优于无路径断言"
        );
        let broken = CausalCandidate {
            path: Some(MechanismPath {
                nodes: vec![MechanismNode::new("A", None), MechanismNode::new("B", None)],
                edge_rationale: vec!["".into()],
            }),
            ..with_alternatives.clone()
        };
        assert!(
            broken.mechanism_plausibility() < with_alternatives.mechanism_plausibility(),
            "非法路径不得比无路径更可信"
        );
    }

    #[test]
    fn reachability_is_depth_bounded_and_order_independent() {
        let edges = vec![
            DirectedEdge {
                from: "A".into(),
                to: "B".into(),
            },
            DirectedEdge {
                from: "B".into(),
                to: "C".into(),
            },
            DirectedEdge {
                from: "C".into(),
                to: "D".into(),
            },
            DirectedEdge {
                from: "D".into(),
                to: "E".into(),
            },
            DirectedEdge {
                from: "E".into(),
                to: "F".into(),
            },
            DirectedEdge {
                from: "Z".into(),
                to: "Y".into(),
            },
        ];
        let reached = reachable_causes("A", &edges);
        assert!(reached.contains(&"C".to_string()) && reached.contains(&"D".to_string()));
        assert!(
            !reached.contains(&"F".to_string()),
            "深度上界必须生效（§25.3）"
        );
        assert!(!reached.contains(&"Y".to_string()));
        let mut again = reachable_causes("A", &edges.iter().rev().cloned().collect::<Vec<_>>());
        again.sort();
        assert_eq!(again, reached, "可达集合不得依赖边的顺序");
    }

    #[test]
    fn counterfactuals_stay_questions_until_an_intervention_exists() {
        // §9.6 末句：观察数据通常答不了反事实。
        let observed = candidate_fixture(None);
        assert!(!counterfactual_is_answerable(&observed));
        let verified = CausalCandidate {
            temporal: Some(relate(
                "lock-rise",
                "latency-rise",
                &window(0, 100),
                &window(500, 900),
                10,
                true,
                1_000,
            )),
            ..observed.clone()
        };
        assert!(
            counterfactual_is_answerable(&verified),
            "验证要求在场时至少要留下「需验证」的记号"
        );
    }

    #[test]
    fn every_section_10_subdiscipline_has_a_mechanism_template() {
        // §10.1~§10.8 中除「错误传播」外都要有模板（§10.7 的 error propagation 由
        // 依赖族规则覆盖，机制路径需要下游数据，故此处显式为 None 并被用例记录）。
        for symptom in SymptomClass::ALL {
            match mechanism_for(symptom) {
                Some(path) => {
                    assert_eq!(path.validate(), Ok(()), "{symptom:?} 的机制模板本身不合法")
                }
                None => assert!(
                    matches!(
                        symptom,
                        SymptomClass::ErrorPropagation | SymptomClass::ThroughputDegradation
                    ),
                    "{symptom:?} 缺少 §10 机制模板"
                ),
            }
        }
    }

    fn candidate_fixture(temporal: Option<TemporalRelation>) -> CausalCandidate {
        candidate_for(
            &hypothesis(),
            "P99 上升",
            temporal,
            vec![],
            vec!["GC 停顿".into()],
        )
    }
}
