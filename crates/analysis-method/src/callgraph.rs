//! 调用树与聚合调用图（WP-P4-011，JPA-04-008 §6 / §8 / §12）。
//!
//! # 为什么这里同时有两个结构
//!
//! JPA-04-008 §8.4 要求**分别**提供 Call Tree 与 Aggregated Call Graph：
//!
//! - [`CallTree`] 保留层级。§8.3 明令「递归调用必须保留层级」，所以树的节点键是
//!   **路径**而不是身份——同一个方法身份可以在树上出现多次，压成单节点就是把
//!   `A → B → A → B` 抹成了 `A → B`，递归深度再也算不出来。
//! - [`CallGraph`] 按身份聚合多个上下文，一个方法被多个调用方调用 ⇒ 通常不是树。
//!
//! # 递归与数据环路是两件事（§12.4）
//!
//! | 现象 | 证据来源 | 本模块的记账 |
//! |---|---|---|
//! | Runtime Recursive Path | **同一条采样栈**上同一身份在祖先链上重复 | [`RecursionSite`]，并进 [`CallGraph::runtime_recursions`] |
//! | Aggregated Call Graph Cycle | 聚合图里存在环，但没有任何一条栈出现过重复 | [`CallGraph::cycles_without_recursion`] |
//!
//! 把后者当递归报是最容易犯的错：`A→B`、`B→C`、`C→A` 三条边可以来自三条互不相干的栈。
//! 因此本模块**不提供**「图里有环 ⇒ 递归」的捷径，两个集合只能分别取。
//!
//! # 边的可信度（§6.5）
//!
//! 六项分量齐备才允许建边，其中「两个方法在相近时间执行」被 [`ConsistencyEvidence`]
//! 明确判为不足以建边——§6.5 末句是直接禁令。

use std::collections::{HashMap, HashSet};

use jpa_domain::kernel::Confidence;
use jpa_domain::method::Method;
use jpa_domain::profile::{
    Frame, FrameType, Sample, SampleWeight, Stack, StackStatus, WeightSemantics, WeightUnit,
};

use crate::identity::{IdentityLedger, IdentityVerdict, SymbolContext, UnresolvedReason};

/// 调用边类型（JPA-04-008 §6.4 八个建议取值）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CallEdgeKind {
    /// SYNCHRONOUS_CALL
    SynchronousCall,
    /// ASYNCHRONOUS_SUBMIT
    AsynchronousSubmit,
    /// ASYNCHRONOUS_EXECUTION
    AsynchronousExecution,
    /// CALLBACK_CONTINUATION
    CallbackContinuation,
    /// FUTURE_CONTINUATION
    FutureContinuation,
    /// REFLECTION_CALL
    ReflectionCall,
    /// NATIVE_TRANSITION
    NativeTransition,
    /// UNKNOWN_RELATION
    UnknownRelation,
}

impl CallEdgeKind {
    /// §6.4 原文八个取值。
    pub const SPEC_LEN: usize = 8;

    /// 全部取值。
    pub const ALL: [CallEdgeKind; 8] = [
        CallEdgeKind::SynchronousCall,
        CallEdgeKind::AsynchronousSubmit,
        CallEdgeKind::AsynchronousExecution,
        CallEdgeKind::CallbackContinuation,
        CallEdgeKind::FutureContinuation,
        CallEdgeKind::ReflectionCall,
        CallEdgeKind::NativeTransition,
        CallEdgeKind::UnknownRelation,
    ];

    /// §6.4 的大写标签（报告逐字引用，与本 crate 的枚举冻结用例对齐）。
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            CallEdgeKind::SynchronousCall => "SYNCHRONOUS_CALL",
            CallEdgeKind::AsynchronousSubmit => "ASYNCHRONOUS_SUBMIT",
            CallEdgeKind::AsynchronousExecution => "ASYNCHRONOUS_EXECUTION",
            CallEdgeKind::CallbackContinuation => "CALLBACK_CONTINUATION",
            CallEdgeKind::FutureContinuation => "FUTURE_CONTINUATION",
            CallEdgeKind::ReflectionCall => "REFLECTION_CALL",
            CallEdgeKind::NativeTransition => "NATIVE_TRANSITION",
            CallEdgeKind::UnknownRelation => "UNKNOWN_RELATION",
        }
    }

    /// 是否由同一条调用栈直接给出（栈内相邻帧只能是同步调用或 native 切换）。
    #[must_use]
    pub const fn is_stack_observed(self) -> bool {
        matches!(
            self,
            CallEdgeKind::SynchronousCall | CallEdgeKind::NativeTransition
        )
    }
}

/// 身份质量（§6.5 `Caller/Callee Identity Quality`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum IdentityQuality {
    /// 拿到了可采信方法身份
    Admissible,
    /// 匿名帧（native / JVM 内部），可展示但不可参与方法级合并
    Anonymous,
    /// 显式未决
    Unresolved,
}

impl IdentityQuality {
    /// 从一帧的裁决结果取值，避免各处自己翻译。
    #[must_use]
    pub fn of(verdict: &IdentityVerdict) -> Self {
        match verdict {
            IdentityVerdict::Resolved(_) => IdentityQuality::Admissible,
            IdentityVerdict::Anonymous(_) => IdentityQuality::Anonymous,
            IdentityVerdict::Unresolved { .. } => IdentityQuality::Unresolved,
        }
    }
}

/// 一致性证据（§6.5 `Temporal Consistency` / `Stack Consistency`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ConsistencyEvidence {
    /// 有证据且一致
    Consistent,
    /// 有证据但矛盾
    Inconsistent,
    /// 没有该维度的证据
    Unknown,
}

/// 一条调用边的可信度（§6.5 要求的六项）。
#[derive(Debug, Clone, PartialEq)]
pub struct EdgeConfidence {
    /// 1/6 来源事件（哪条栈 / 哪个事件建立了这条边）
    pub source_event: Option<String>,
    /// 2/6 调用方身份质量
    pub caller: IdentityQuality,
    /// 3/6 被调方身份质量
    pub callee: IdentityQuality,
    /// 4/6 时间一致性
    pub temporal: ConsistencyEvidence,
    /// 5/6 栈一致性
    pub stack: ConsistencyEvidence,
    /// 6/6 关系可信度
    pub relation: Confidence,
}

impl EdgeConfidence {
    /// 由一条栈内相邻帧构造：栈就是 stack 一致性本身，因此给 `CERTAIN`。
    #[must_use]
    pub fn from_stack(
        source_event: impl Into<String>,
        caller: &IdentityVerdict,
        callee: &IdentityVerdict,
    ) -> Self {
        Self {
            source_event: Some(source_event.into()),
            caller: IdentityQuality::of(caller),
            callee: IdentityQuality::of(callee),
            temporal: ConsistencyEvidence::Consistent,
            stack: ConsistencyEvidence::Consistent,
            relation: Confidence::CERTAIN,
        }
    }

    /// 只有时间接近、没有栈证据的候选边（§6.5 末句的负例形态）。
    #[must_use]
    pub fn temporal_only(source_event: impl Into<String>) -> Self {
        Self {
            source_event: Some(source_event.into()),
            caller: IdentityQuality::Unresolved,
            callee: IdentityQuality::Unresolved,
            temporal: ConsistencyEvidence::Consistent,
            stack: ConsistencyEvidence::Unknown,
            relation: Confidence::ZERO,
        }
    }

    /// 是否允许建立这条边。
    ///
    /// 判据是 `stack == Consistent`：**时间一致不能单独放行**，这正是 §6.5
    /// 「不能根据两个方法在相近时间执行就直接建立调用边」的结构化。
    #[must_use]
    pub fn admits_edge(&self) -> bool {
        self.stack == ConsistencyEvidence::Consistent && self.source_event.is_some()
    }

    /// 不放行的原因（报告要说得出缺哪一项）。
    #[must_use]
    pub fn refusal(&self) -> Option<&'static str> {
        if self.source_event.is_none() {
            return Some("缺来源事件，边无法回谈");
        }
        match self.stack {
            ConsistencyEvidence::Consistent => None,
            ConsistencyEvidence::Inconsistent => Some("栈证据互相矛盾"),
            ConsistencyEvidence::Unknown => Some("只有时间接近的证据，§6.5 禁止据此建立调用边"),
        }
    }
}

/// 节点键：`CallGraph` 的聚合单位。
///
/// 匿名与未决帧也占一个键，但它们**不与其他帧合并**——把两个「身份未决」凑成
/// 一个节点就是用聚合掩盖缺失。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum NodeKey {
    /// 可采信的方法身份
    Method(jpa_domain::method::MethodIdentity),
    /// 匿名帧（按展示名区分）
    Anonymous(String),
    /// 未决帧（按原因 + 原始符号名区分）
    Unresolved {
        /// 未决原因
        reason: UnresolvedReason,
        /// 原始符号名（无则空串）
        symbol: String,
    },
}

impl NodeKey {
    /// 展示名。
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            NodeKey::Method(identity) => {
                let descriptor = identity.descriptor.clone().unwrap_or_default();
                format!(
                    "{}.{}{}",
                    identity.class_identity.internal_name,
                    identity.name,
                    if descriptor.is_empty() {
                        String::new()
                    } else {
                        format!(":{descriptor}")
                    }
                )
            }
            NodeKey::Anonymous(label) => label.clone(),
            NodeKey::Unresolved { reason, symbol } => {
                format!(
                    "{}（{}）",
                    if symbol.is_empty() {
                        "<无名帧>"
                    } else {
                        symbol
                    },
                    reason.label()
                )
            }
        }
    }

    /// 确定性排序键：所有对外集合都按它排，保证同一输入跨轮逐字节可复现。
    #[must_use]
    pub fn sort_text(&self) -> String {
        match self {
            NodeKey::Method(identity) => {
                let loader = identity
                    .class_identity
                    .class_loader_id
                    .map(|id| id.to_string())
                    .unwrap_or_default();
                format!(
                    "1\u{1}{}\u{1}{}\u{1}{}\u{1}{}",
                    identity.class_identity.internal_name,
                    identity.name,
                    identity.descriptor.clone().unwrap_or_default(),
                    loader
                )
            }
            NodeKey::Anonymous(label) => format!("2\u{1}{label}"),
            NodeKey::Unresolved { reason, symbol } => {
                format!("3\u{1}{}\u{1}{symbol}", reason.label())
            }
        }
    }

    /// 是否参与方法级合并（只有身份可采信的键才允许）。
    #[must_use]
    pub fn is_method_key(&self) -> bool {
        matches!(self, NodeKey::Method(_))
    }
}

/// 权重累计器。
///
/// 两条纪律直接决定它的形状：
///
/// - §18.3-6「不同单位和不同语义的权重不得直接相加」⇒ 首次落值时**声明**
///   `unit` + `semantics`，之后每一笔都走 domain 的唯一判据
///   [`SampleWeight::summable_with`]，不兼容就拒收并计数；
/// - §8.5「指标不可用时应明确标记，不得用零代替未知值」⇒ 一条都没有时
///   [`WeightSum::value`] 返回 `None` 而不是 `0.0`。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WeightSum {
    total: f64,
    count: u64,
    unit: Option<WeightUnit>,
    semantics: Option<WeightSemantics>,
    refusals: u64,
}

/// 权重被拒收的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeightRejection {
    /// 与已声明的单位/语义不可相加（§18.3-6）
    NotSummable,
    /// 值非有限（NaN/inf 不进任何累计）
    NotFinite,
}

impl WeightSum {
    /// 累计一笔权重。
    pub fn absorb(&mut self, weight: &SampleWeight) -> Result<(), WeightRejection> {
        if !weight.value.is_finite() {
            self.refusals += 1;
            return Err(WeightRejection::NotFinite);
        }
        match (self.unit, self.semantics) {
            (Some(unit), Some(semantics)) => {
                let declared = SampleWeight::raw(1.0, unit, semantics);
                if !declared.summable_with(weight) {
                    self.refusals += 1;
                    return Err(WeightRejection::NotSummable);
                }
            }
            _ => {
                self.unit = Some(weight.unit);
                self.semantics = Some(weight.semantics);
            }
        }
        self.total += weight.value;
        self.count += 1;
        Ok(())
    }

    /// 累计值。无数据时为 `None`——不得用零冒充「测到了零」。
    #[must_use]
    pub fn value(&self) -> Option<f64> {
        (self.count > 0).then_some(self.total)
    }

    /// 落值笔数。
    #[must_use]
    pub fn count(&self) -> u64 {
        self.count
    }

    /// 被拒笔数。
    #[must_use]
    pub fn refusals(&self) -> u64 {
        self.refusals
    }

    /// 已声明的单位（未落值时为 `None`）。
    #[must_use]
    pub fn unit(&self) -> Option<WeightUnit> {
        self.unit
    }

    /// 已声明的语义（未落值时为 `None`）。
    #[must_use]
    pub fn semantics(&self) -> Option<WeightSemantics> {
        self.semantics
    }

    /// 是否完全空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.count == 0
    }
}

/// 树/图节点的指标集（§8.5 至少支持项里与 Profile 来源相关的那些）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NodeMetrics {
    /// 样本数：经过该节点的样本条数（Total 口径的采样事实）
    pub sample_count: u64,
    /// 落在该节点上的样本数（Self 口径，即该节点是叶子）
    pub self_samples: u64,
    /// 自身权重
    pub self_weight: WeightSum,
    /// 含子树的权重
    pub total_weight: WeightSum,
    /// 调用次数：**只有独立计数证据才填**（§18.3-4 禁止由样本数换算）
    pub invocations: Option<u64>,
}

impl NodeMetrics {
    /// 调用次数是否可用（不可用时报告必须显式标记而不是报 0）。
    #[must_use]
    pub fn invocation_count_is_available(&self) -> bool {
        self.invocations.is_some()
    }
}

/// 调用树节点。
#[derive(Debug, Clone, PartialEq)]
pub struct CallTreeNode {
    /// 节点编号（树内唯一，即路径的编号）
    pub id: usize,
    /// 父节点
    pub parent: Option<usize>,
    /// 深度（根为 0）
    pub depth: u32,
    /// 节点键
    pub key: NodeKey,
    /// 指向父节点的边类型（根节点为 `None`）
    pub edge_to_parent: Option<CallEdgeKind>,
    /// 子节点（保持插入顺序，即栈内顺序）
    pub children: Vec<usize>,
    /// 指标
    pub metrics: NodeMetrics,
}

/// 一次递归出现的位置（§12.1 三类递归的观测证据）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecursionSite {
    /// 递归的方法键
    pub key: NodeKey,
    /// 递归类型
    pub kind: RecursionKind,
    /// 本次观测到的重复深度
    pub depth: u32,
    /// 观测到它的栈标识
    pub stack_id: String,
}

/// 递归类型（§12.1 三类）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RecursionKind {
    /// Direct Recursion：父帧即同一身份
    Direct,
    /// Indirect Recursion：祖先链上重复，中间隔了 ≥2 个不同身份（A→B→C→A）
    Indirect,
    /// Mutual Recursion：祖先链上重复，中间只隔了一个其他身份（A→B→A）
    Mutual,
}

impl RecursionKind {
    /// §12.1 原文三类。
    pub const SPEC_LEN: usize = 3;

    /// 全部取值。
    pub const ALL: [RecursionKind; 3] = [
        RecursionKind::Direct,
        RecursionKind::Indirect,
        RecursionKind::Mutual,
    ];

    /// 报告用标签。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            RecursionKind::Direct => "直接递归",
            RecursionKind::Indirect => "间接递归",
            RecursionKind::Mutual => "相互递归",
        }
    }
}

/// 调用树（§8.1）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CallTree {
    /// 根节点编号（一条栈一个根）
    pub roots: Vec<usize>,
    /// 节点表，按 `id` 索引
    pub nodes: Vec<CallTreeNode>,
    /// 观测到的最大深度
    pub max_depth: u32,
    /// 因 synthetic / bridge 被折叠的节点数
    pub collapsed_nodes: u64,
    /// 因栈截断而只能部分建树的根数
    pub truncated_roots: u64,
}

impl CallTree {
    /// 节点数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// 是否为空树。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// 取节点。
    #[must_use]
    pub fn node(&self, id: usize) -> Option<&CallTreeNode> {
        self.nodes.get(id)
    }

    /// 根 → 该节点的调用路径（§7.4 的 caller 链）。
    #[must_use]
    pub fn path_to(&self, id: usize) -> Vec<usize> {
        let mut chain = Vec::new();
        let mut cursor = Some(id);
        while let Some(current) = cursor {
            chain.push(current);
            cursor = self.node(current).and_then(|node| node.parent);
        }
        chain.reverse();
        chain
    }

    /// 某个键出现的所有节点（同一身份在不同上下文里就是不同节点）。
    #[must_use]
    pub fn occurrences(&self, key: &NodeKey) -> Vec<usize> {
        self.nodes
            .iter()
            .filter(|node| &node.key == key)
            .map(|node| node.id)
            .collect()
    }
}

/// 聚合调用图的一条边。
#[derive(Debug, Clone, PartialEq)]
pub struct GraphEdge {
    /// 被调方
    pub callee: NodeKey,
    /// 边类型
    pub kind: CallEdgeKind,
    /// 可信度
    pub confidence: EdgeConfidence,
    /// 多少条栈给出了这条边
    pub observed_in: u64,
}

/// 聚合调用图的节点。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GraphNode {
    /// 样本数（跨上下文求和，同一栈内同一身份只计一次）
    pub sample_count: u64,
    /// 该身份作为叶子的样本数
    pub self_samples: u64,
    /// 自身权重
    pub self_weight: WeightSum,
    /// 含子树权重
    pub total_weight: WeightSum,
    /// 调用次数（任一条栈给出即累加，缺证据时保持 `None`）
    pub invocations: Option<u64>,
    /// 出现过的不同上下文（根→叶路径条数）
    pub contexts: u64,
}

/// 聚合调用图（§8.4）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CallGraph {
    nodes: HashMap<NodeKey, GraphNode>,
    /// caller → 出边
    outgoing: HashMap<NodeKey, Vec<GraphEdge>>,
    /// callee → 调用方
    incoming: HashMap<NodeKey, Vec<(NodeKey, CallEdgeKind)>>,
    recursions: Vec<RecursionSite>,
}

impl CallGraph {
    /// 节点数。
    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// 是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// 取节点。
    #[must_use]
    pub fn node(&self, key: &NodeKey) -> Option<&GraphNode> {
        self.nodes.get(key)
    }

    /// 全部节点键（确定性升序）。
    #[must_use]
    pub fn keys(&self) -> Vec<&NodeKey> {
        let mut keys: Vec<&NodeKey> = self.nodes.keys().collect();
        keys.sort_by_key(|key| key.sort_text());
        keys
    }

    /// 被调方列表（§6.1 的 callee 查询）。
    #[must_use]
    pub fn callees_of(&self, caller: &NodeKey) -> Vec<(&NodeKey, &GraphEdge)> {
        let mut rows: Vec<(&NodeKey, &GraphEdge)> = self
            .outgoing
            .get(caller)
            .map(|edges| edges.iter().map(|edge| (&edge.callee, edge)).collect())
            .unwrap_or_default();
        rows.sort_by_key(|row| row.0.sort_text());
        rows
    }

    /// 调用方列表（§6.1 的 caller 查询，一个方法可有多个调用方 ⇒ 图不是树）。
    #[must_use]
    pub fn callers_of(&self, callee: &NodeKey) -> Vec<&NodeKey> {
        let mut rows: Vec<&NodeKey> = self
            .incoming
            .get(callee)
            .map(|callers| callers.iter().map(|(key, _)| key).collect())
            .unwrap_or_default();
        rows.sort_by_key(|key| key.sort_text());
        rows
    }

    /// 调用方数量。
    #[must_use]
    pub fn caller_count(&self, callee: &NodeKey) -> usize {
        self.incoming.get(callee).map_or(0, Vec::len)
    }

    /// 递归出现位置（Runtime Recursive Path，§12.1）。
    #[must_use]
    pub fn runtime_recursions(&self) -> &[RecursionSite] {
        &self.recursions
    }

    /// 聚合图里的环（§12.4 的 Aggregated Call Graph Cycle）。
    ///
    /// 每个环以自身最小排序键打头做一次规范化，重复环只报一次。
    #[must_use]
    pub fn cycles(&self) -> Vec<Vec<NodeKey>> {
        let mut found: HashSet<Vec<String>> = HashSet::new();
        let mut cycles = Vec::new();
        let mut path: Vec<NodeKey> = Vec::new();
        let mut on_path: HashSet<NodeKey> = HashSet::new();
        let mut visited: HashSet<NodeKey> = HashSet::new();
        let starts: Vec<NodeKey> = self.keys().into_iter().cloned().collect();
        for start in starts {
            self.walk(
                &start,
                &mut path,
                &mut on_path,
                &mut visited,
                &mut found,
                &mut cycles,
            );
        }
        cycles.sort_by_key(|cycle| key_seq(cycle));
        cycles
    }

    #[allow(clippy::too_many_arguments)]
    fn walk(
        &self,
        node: &NodeKey,
        path: &mut Vec<NodeKey>,
        on_path: &mut HashSet<NodeKey>,
        visited: &mut HashSet<NodeKey>,
        found: &mut HashSet<Vec<String>>,
        out: &mut Vec<Vec<NodeKey>>,
    ) {
        path.push(node.clone());
        on_path.insert(node.clone());
        let mut nexts: Vec<&NodeKey> = self
            .outgoing
            .get(node)
            .map(|edges| edges.iter().map(|edge| &edge.callee).collect())
            .unwrap_or_default();
        nexts.sort_by_key(|key| key.sort_text());
        for next in nexts {
            if let Some(position) = path.iter().position(|key| key == next) {
                let mut cycle: Vec<NodeKey> = path[position..].to_vec();
                cycle.sort_by_key(|key| key.sort_text());
                if found.insert(cycle.iter().map(NodeKey::sort_text).collect()) {
                    let mut canonical = path[position..].to_vec();
                    let pivot = canonical
                        .iter()
                        .enumerate()
                        .min_by_key(|(_, key)| key.sort_text())
                        .map_or(0, |(index, _)| index);
                    canonical.rotate_left(pivot);
                    out.push(canonical);
                }
            } else if on_path.insert(next.clone()) && !visited.contains(next) {
                self.walk(next, path, on_path, visited, found, out);
            }
        }
        path.pop();
        on_path.remove(node);
        visited.insert(node.clone());
    }

    /// 只是图上有环、但没有任何一条栈出现过重复身份 —— **不得**报成递归（§12.4）。
    #[must_use]
    pub fn cycles_without_recursion(&self) -> Vec<Vec<NodeKey>> {
        let recursive: HashSet<String> = self
            .recursions
            .iter()
            .map(|site| site.key.sort_text())
            .collect();
        self.cycles()
            .into_iter()
            .filter(|cycle| {
                cycle
                    .iter()
                    .all(|key| !recursive.contains(&key.sort_text()))
            })
            .collect()
    }

    /// 环里至少有一个键确实是栈内重复 ⇒ 这才是运行时递归路径。
    #[must_use]
    pub fn recursive_cycles(&self) -> Vec<Vec<NodeKey>> {
        let recursive: HashSet<String> = self
            .recursions
            .iter()
            .map(|site| site.key.sort_text())
            .collect();
        self.cycles()
            .into_iter()
            .filter(|cycle| cycle.iter().any(|key| recursive.contains(&key.sort_text())))
            .collect()
    }

    /// 两点之间的调用路径（DFS，带步数上限以免在大图上炸开）。
    #[must_use]
    pub fn paths_between(&self, from: &NodeKey, to: &NodeKey, limit: usize) -> Vec<Vec<NodeKey>> {
        let mut results = Vec::new();
        let mut path: Vec<NodeKey> = Vec::new();
        self.dfs_paths(from, to, &mut path, limit, &mut results);
        results.sort_by_key(|path| path.iter().map(NodeKey::sort_text).collect::<Vec<_>>());
        results
    }

    fn dfs_paths(
        &self,
        node: &NodeKey,
        target: &NodeKey,
        path: &mut Vec<NodeKey>,
        limit: usize,
        out: &mut Vec<Vec<NodeKey>>,
    ) {
        if out.len() >= limit || path.len() > limit {
            return;
        }
        path.push(node.clone());
        if node == target {
            out.push(path.clone());
        } else if !path.contains(node) || path.iter().filter(|key| *key == node).count() <= 1 {
            let mut nexts: Vec<&NodeKey> = self
                .outgoing
                .get(node)
                .map(|edges| edges.iter().map(|edge| &edge.callee).collect())
                .unwrap_or_default();
            nexts.sort_by_key(|key| key.sort_text());
            for next in nexts {
                if !path.contains(next) {
                    self.dfs_paths(next, target, path, limit, out);
                }
            }
        }
        path.pop();
    }
}

fn key_seq(keys: &[NodeKey]) -> Vec<String> {
    keys.iter().map(NodeKey::sort_text).collect()
}

/// 一次建树的结果摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbsorbOutcome {
    /// 根节点编号
    pub root: usize,
    /// 写入的节点数
    pub nodes: usize,
    /// 折叠掉的节点数
    pub collapsed: usize,
    /// 因身份未决而保留为未决节点的帧数
    pub unresolved: usize,
    /// 因匿名帧保留的数量
    pub anonymous: usize,
}

/// 调用树/图构建器。
#[derive(Debug, Clone)]
pub struct CallAnalyzer {
    context: SymbolContext,
    ledger: IdentityLedger,
    tree: CallTree,
    graph: CallGraph,
    /// 可折叠身份（synthetic / bridge），来自 `Method::should_collapse_in_attribution()`
    collapsible: HashSet<NodeKey>,
    /// `(父节点, 身份排序键)` → 节点编号：跨样本合并相同前缀路径的唯一入口
    child_of: HashMap<(Option<usize>, String), usize>,
    /// 已经为某身份计过上下文的树节点，保证 `contexts` 是「不同节点数」而非样本数
    counted_contexts: HashSet<(String, usize)>,
}

impl CallAnalyzer {
    /// 以身份上下文建立分析器。
    #[must_use]
    pub fn new(context: SymbolContext) -> Self {
        Self {
            context,
            ledger: IdentityLedger::new(),
            tree: CallTree::default(),
            graph: CallGraph::default(),
            collapsible: HashSet::new(),
            child_of: HashMap::new(),
            counted_contexts: HashSet::new(),
        }
    }

    /// 身份账本。
    #[must_use]
    pub fn ledger(&self) -> &IdentityLedger {
        &self.ledger
    }

    /// 已完成的调用树。
    #[must_use]
    pub fn tree(&self) -> &CallTree {
        &self.tree
    }

    /// 已完成的聚合调用图。
    #[must_use]
    pub fn graph(&self) -> &CallGraph {
        &self.graph
    }

    /// 登记可折叠方法：只有 `should_collapse_in_attribution()` 为真才登记，
    /// 且身份必须可采信——一个 synthetic 方法若身份不全，折叠它就是在丢数据。
    pub fn collapse(&mut self, methods: &[Method]) -> usize {
        let before = self.collapsible.len();
        for method in methods {
            if !method.should_collapse_in_attribution() {
                continue;
            }
            if let Some(identity) = crate::identity::admissible_identity(method) {
                self.collapsible.insert(NodeKey::Method(identity));
            }
        }
        self.collapsible.len() - before
    }

    /// 该键是否被标为可折叠。
    #[must_use]
    pub fn is_collapsible(&self, key: &NodeKey) -> bool {
        self.collapsible.contains(key)
    }

    /// 吸收一条栈（§8.1 / §8.3）。
    ///
    /// # 权重口径
    ///
    /// 与 `jpa-analysis-cpu` 的 golden 口径逐字一致（见其 `aggregate.rs::absorb_path`）：
    /// **叶子取 `stack.frames.last()`**，样本权重是该帧的 Self；路径上每个节点各计
    /// 一次 Total。树侧因此**不需要**自底向上汇总——`Total == 经过该节点的样本权重
    /// 之和`，不会被递归深度放大（§13.3 明令不得把递归深度当成耗时）。
    ///
    /// # 合并范围
    ///
    /// 节点槽位是 `(父节点编号, 身份排序键)`。一条栈内父节点编号严格递增（节点的
    /// `id` 必然大于其父的 `id`），所以同一条样本不可能自我合并；跨样本时相同前缀
    /// 路径合并到同一节点。这既满足 §8.3「递归必须保留层级」（`A→B→A` 的两个 `A`
    /// 父节点不同 ⇒ 是两个节点），又把节点数上界压到**不同路径前缀数**而不是样本数。
    ///
    /// # 折叠
    ///
    /// 被折叠的 synthetic / bridge 帧不建节点也不建边；若它正是叶子，其 Self 归属
    /// 落到最近的存活祖先（`leaf` 保持不动），这正是折叠应有的语义——把归因上移
    /// 而不是丢掉。全部帧都被折叠时本条样本不进树，`nodes == 0` 可被调用方检出。
    pub fn absorb_stack(&mut self, stack: &Stack, weight: Option<&SampleWeight>) -> AbsorbOutcome {
        let mut outcome = AbsorbOutcome {
            root: usize::MAX,
            nodes: 0,
            collapsed: 0,
            unresolved: 0,
            anonymous: 0,
        };
        if stack.frames.is_empty() {
            return outcome;
        }
        if matches!(
            stack.stack_status,
            StackStatus::Truncated | StackStatus::Partial
        ) {
            self.tree.truncated_roots += 1;
        }
        let stack_id = stack.stack_id.to_string();
        let mut on_path: HashSet<NodeKey> = HashSet::new();
        // 当前祖先链（含重复），用于量出重复发生在多远的前面、中间隔了几个不同身份
        let mut path: Vec<NodeKey> = Vec::new();
        let mut repeats: Vec<(NodeKey, u32, RecursionKind)> = Vec::new();
        let mut edges_seen: HashSet<(String, String)> = HashSet::new();
        let mut parent: Option<usize> = None;
        let mut parent_key: Option<NodeKey> = None;
        let mut parent_verdict: Option<IdentityVerdict> = None;
        let mut leaf: Option<usize> = None;

        for frame in &stack.frames {
            let verdict = crate::identity::resolve(frame, &self.context);
            let evidence = frame
                .java_identity
                .as_ref()
                .and_then(|identity| {
                    let internal = crate::identity::internal_form(
                        &identity.class_name.clone().unwrap_or_default(),
                    );
                    self.context.binding_for(identity, &internal)
                })
                .map(|binding| binding.evidence.clone());
            let key = match &verdict {
                IdentityVerdict::Resolved(_) => self
                    .ledger
                    .record(verdict.clone(), evidence.as_ref())
                    .map(NodeKey::Method)
                    .unwrap_or_else(|| NodeKey::Unresolved {
                        // 过了 `is_admissible()` 却没拿到身份：只能是绑定证据缺失。
                        reason: UnresolvedReason::NoClassBinding,
                        symbol: frame.symbol_name.clone().unwrap_or_default(),
                    }),
                IdentityVerdict::Anonymous(anonymous) => {
                    outcome.anonymous += 1;
                    self.ledger.record(verdict.clone(), None);
                    NodeKey::Anonymous(anonymous.label.clone())
                }
                IdentityVerdict::Unresolved { reason, .. } => {
                    outcome.unresolved += 1;
                    self.ledger.record(verdict.clone(), None);
                    NodeKey::Unresolved {
                        reason: *reason,
                        symbol: frame.symbol_name.clone().unwrap_or_default(),
                    }
                }
            };

            if self.collapsible.contains(&key) {
                outcome.collapsed += 1;
                self.tree.collapsed_nodes += 1;
                continue;
            }

            // §12.1 递归证据：同一身份在本条栈的祖先链上再次出现。
            if on_path.contains(&key) {
                let depth = parent.map_or(0, |pid| self.tree.nodes[pid].depth + 1);
                let parent_is_same = parent_key.as_ref().is_some_and(|pk| pk == &key);
                // 隔了几个不同身份：1 个 ⇒ A→B→A 相互递归，≥2 个 ⇒ A→B→C→A 间接递归。
                // 只看本条栈——图上的环不构成运行时递归（§12.4）。
                let first = path.iter().position(|seen| *seen == key).unwrap_or(0);
                let mut intervening: Vec<String> = Vec::new();
                for seen in &path[first + 1..] {
                    let sort = seen.sort_text();
                    if !intervening.contains(&sort) {
                        intervening.push(sort);
                    }
                }
                let kind = if parent_is_same {
                    RecursionKind::Direct
                } else if intervening.len() <= 1 {
                    RecursionKind::Mutual
                } else {
                    RecursionKind::Indirect
                };
                repeats.push((key.clone(), depth, kind));
            }
            on_path.insert(key.clone());
            path.push(key.clone());

            let slot = (parent, key.sort_text());
            let id = match self.child_of.get(&slot).copied() {
                Some(existing) => existing,
                None => {
                    let depth = parent.map_or(0, |pid| self.tree.nodes[pid].depth + 1);
                    let edge_to_parent = parent_key
                        .as_ref()
                        .map(|caller| Self::classify_edge(frame, caller, &key));
                    let id = self.tree.nodes.len();
                    self.tree.nodes.push(CallTreeNode {
                        id,
                        parent,
                        depth,
                        key: key.clone(),
                        edge_to_parent,
                        children: Vec::new(),
                        metrics: NodeMetrics::default(),
                    });
                    if let Some(pid) = parent {
                        self.tree.nodes[pid].children.push(id);
                    } else {
                        self.tree.roots.push(id);
                        outcome.root = id;
                    }
                    self.tree.max_depth = self.tree.max_depth.max(depth);
                    self.child_of.insert(slot, id);
                    outcome.nodes += 1;
                    id
                }
            };

            {
                let node = &mut self.tree.nodes[id];
                node.metrics.sample_count += 1;
                if let Some(value) = weight {
                    let _ = node.metrics.total_weight.absorb(value);
                }
            }
            leaf = Some(id);

            if let (Some(caller), Some(caller_verdict)) =
                (parent_key.as_ref(), parent_verdict.as_ref())
            {
                if edges_seen.insert((caller.sort_text(), key.sort_text())) {
                    let kind = Self::classify_edge(frame, caller, &key);
                    self.add_edge(caller, &key, kind, &stack_id, caller_verdict, &verdict);
                }
            }

            parent = Some(id);
            parent_key = Some(key);
            parent_verdict = Some(verdict);
        }

        // Self 归属：整条样本只有一处，就是叶子（含被折叠叶子向祖先的上移）。
        let leaf_key = leaf.map(|id| {
            let key = self.tree.nodes[id].key.clone();
            let node = &mut self.tree.nodes[id];
            node.metrics.self_samples += 1;
            if let Some(value) = weight {
                let _ = node.metrics.self_weight.absorb(value);
            }
            key
        });

        // 身份聚合视图（§8.4 的另一半）：同一条样本里同一身份只进一次 Total。
        let mut counted: HashSet<String> = HashSet::new();
        let mut cursor = leaf;
        while let Some(id) = cursor {
            let key = self.tree.nodes[id].key.clone();
            let sort = key.sort_text();
            if counted.insert(sort.clone()) {
                let fresh = self.counted_contexts.insert((sort, id));
                let entry = self.graph.nodes.entry(key).or_default();
                entry.sample_count += 1;
                if fresh {
                    entry.contexts += 1;
                }
                if let Some(value) = weight {
                    let _ = entry.total_weight.absorb(value);
                }
            }
            cursor = self.tree.nodes[id].parent;
        }
        if let Some(key) = leaf_key {
            let entry = self.graph.nodes.entry(key).or_default();
            entry.self_samples += 1;
            if let Some(value) = weight {
                let _ = entry.self_weight.absorb(value);
            }
        }

        // 递归定档已在检测现场完成（那时才有完整的祖先链上下文），这里只落账。
        for (key, depth, kind) in repeats {
            self.graph.recursions.push(RecursionSite {
                key,
                kind,
                depth,
                stack_id: stack_id.clone(),
            });
        }
        outcome
    }

    /// 吸收一条样本：权重取 `Sample.weight`，与 [`CallAnalyzer::absorb_stack`] 同口径。
    pub fn absorb_sample(&mut self, stack: &Stack, sample: &Sample) -> AbsorbOutcome {
        self.absorb_stack(stack, Some(&sample.weight))
    }

    /// 相邻两帧的边类型（§6.4）。
    ///
    /// 规范列了八类，但 collapsed 栈只能证明「相邻」：据此把异步提交、回调续延、
    /// 反射调用报成确定关系就是编造证据。所以本层只区分 Java↔native 跨界与同步
    /// 调用，其余边类型保留给确有事件证据的来源标注。
    fn classify_edge(frame: &Frame, caller: &NodeKey, callee: &NodeKey) -> CallEdgeKind {
        let callee_is_native = matches!(
            frame.frame_type,
            FrameType::NativeFrame | FrameType::KernelFrame
        );
        let crosses_boundary =
            matches!(caller, NodeKey::Anonymous(_)) != matches!(callee, NodeKey::Anonymous(_));
        if callee_is_native || crosses_boundary {
            CallEdgeKind::NativeTransition
        } else {
            CallEdgeKind::SynchronousCall
        }
    }

    /// 直接递归的最深观测（无递归时为 `None`，不是 0）。
    #[must_use]
    pub fn deepest_recursion(&self) -> Option<&RecursionSite> {
        self.graph.recursions.iter().max_by(|left, right| {
            left.depth
                .cmp(&right.depth)
                .then_with(|| left.kind.cmp(&right.kind))
        })
    }

    /// 某个身份在树上占了多少个不同节点（= 它出现过的调用上下文数，§7.3）。
    #[must_use]
    pub fn context_count(&self, key: &NodeKey) -> usize {
        self.tree.occurrences(key).len()
    }

    fn add_edge(
        &mut self,
        caller: &NodeKey,
        callee: &NodeKey,
        kind: CallEdgeKind,
        stack_id: &str,
        caller_verdict: &IdentityVerdict,
        callee_verdict: &IdentityVerdict,
    ) {
        let confidence =
            EdgeConfidence::from_stack(format!("stack {stack_id}"), caller_verdict, callee_verdict);
        if !confidence.admits_edge() {
            return;
        }
        let slot = self.graph.outgoing.entry(caller.clone()).or_default();
        match slot.iter_mut().find(|edge| &edge.callee == callee) {
            Some(existing) => existing.observed_in += 1,
            None => slot.push(GraphEdge {
                callee: callee.clone(),
                kind,
                confidence,
                observed_in: 1,
            }),
        }
        let incoming = self.graph.incoming.entry(callee.clone()).or_default();
        if !incoming.iter().any(|(key, _)| key == caller) {
            incoming.push((caller.clone(), kind));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edge_kinds_are_the_eight_from_s6_4() {
        assert_eq!(CallEdgeKind::ALL.len(), CallEdgeKind::SPEC_LEN);
        let mut tags: Vec<&str> = CallEdgeKind::ALL.iter().map(|kind| kind.tag()).collect();
        tags.sort_unstable();
        tags.dedup();
        assert_eq!(tags.len(), 8, "八个边类型的标签必须互不相同");
        assert!(CallEdgeKind::SynchronousCall.is_stack_observed());
        assert!(!CallEdgeKind::CallbackContinuation.is_stack_observed());
    }

    #[test]
    fn temporal_proximity_alone_never_builds_an_edge() {
        let candidate = EdgeConfidence::temporal_only("event#9");
        assert_eq!(candidate.temporal, ConsistencyEvidence::Consistent);
        assert!(!candidate.admits_edge(), "§6.5 末句：相近时间不足以建边");
        assert!(
            candidate
                .refusal()
                .is_some_and(|text| text.contains("§6.5")),
            "拒绝理由要指回原文：{:?}",
            candidate.refusal()
        );
    }

    #[test]
    fn a_stack_edge_carries_all_six_confidence_components() {
        let verdict = IdentityVerdict::Unresolved {
            frame_id: "f".to_string(),
            reason: UnresolvedReason::NoClassBinding,
        };
        let confidence = EdgeConfidence::from_stack("stack-1", &verdict, &verdict);
        assert_eq!(confidence.caller, IdentityQuality::Unresolved);
        assert_eq!(confidence.callee, IdentityQuality::Unresolved);
        assert_eq!(confidence.temporal, ConsistencyEvidence::Consistent);
        assert_eq!(confidence.stack, ConsistencyEvidence::Consistent);
        assert_eq!(confidence.relation, Confidence::CERTAIN);
        assert!(
            confidence.admits_edge(),
            "身份未决不否定「这两帧确实在同一条栈上相邻」"
        );
        assert!(confidence.refusal().is_none());
    }

    #[test]
    fn a_weight_sum_never_adds_across_units_or_semantics() {
        use jpa_domain::profile::{WeightSemantics, WeightUnit};
        let mut sum = WeightSum::default();
        assert!(sum.value().is_none(), "一条都没有时必须是 None 而不是 0");
        assert!(sum
            .absorb(&SampleWeight::raw(
                2.0,
                WeightUnit::Millisecond,
                WeightSemantics::CpuTimeEstimate
            ))
            .is_ok());
        assert_eq!(sum.value(), Some(2.0));
        assert_eq!(
            sum.absorb(&SampleWeight::raw(
                3.0,
                WeightUnit::Nanosecond,
                WeightSemantics::CpuTimeEstimate
            )),
            Err(WeightRejection::NotSummable),
            "§18.3-6 不同单位不得相加"
        );
        assert_eq!(
            sum.absorb(&SampleWeight::raw(
                3.0,
                WeightUnit::Millisecond,
                WeightSemantics::WallTimeEstimate
            )),
            Err(WeightRejection::NotSummable),
            "§18.3-6 不同语义不得相加"
        );
        assert_eq!(
            sum.absorb(&SampleWeight::raw(
                f64::NAN,
                WeightUnit::Millisecond,
                WeightSemantics::CpuTimeEstimate
            )),
            Err(WeightRejection::NotFinite)
        );
        assert!(sum
            .absorb(&SampleWeight::raw(
                3.0,
                WeightUnit::Millisecond,
                WeightSemantics::CpuTimeEstimate
            ))
            .is_ok());
        assert_eq!(sum.value(), Some(5.0), "被拒的三笔不得污染累计值");
        assert_eq!(sum.refusals(), 3);
        assert_eq!(sum.count(), 2);
        assert_eq!(sum.unit(), Some(WeightUnit::Millisecond));
    }

    #[test]
    fn node_keys_sort_deterministically_and_label_themselves() {
        let identity = jpa_domain::method::MethodIdentity {
            class_identity: jpa_domain::class::ClassIdentity {
                jvm_instance_id: jpa_domain::kernel::JvmInstanceId::new(),
                class_loader_id: None,
                internal_name: "com/foo/Bar".to_string(),
                definition_version: Some(1),
            },
            name: "run".to_string(),
            descriptor: Some("()V".to_string()),
        };
        let method = NodeKey::Method(identity);
        let anonymous = NodeKey::Anonymous("libjvm.so!call".to_string());
        let unresolved = NodeKey::Unresolved {
            reason: UnresolvedReason::MissingDescriptor,
            symbol: "com.foo.Bar.run".to_string(),
        };
        assert!(method.is_method_key());
        assert!(!anonymous.is_method_key());
        assert_eq!(method.label(), "com/foo/Bar.run:()V");
        assert_eq!(unresolved.label(), "com.foo.Bar.run（缺 JVM 描述符）");
        let mut keys = [unresolved.clone(), anonymous.clone(), method.clone()];
        for _ in 0..8 {
            keys.sort_by_key(|key| key.sort_text());
        }
        let sorted: Vec<String> = keys.iter().map(NodeKey::sort_text).collect();
        let mut again = sorted.clone();
        again.sort_unstable();
        assert_eq!(sorted, again, "排序必须是全序且可复现");
    }

    #[test]
    fn invocation_count_stays_unknown_without_counter_evidence() {
        let metrics = NodeMetrics::default();
        assert!(
            !metrics.invocation_count_is_available(),
            "§18.3-4：样本数不得换算成调用次数"
        );
        assert!(metrics.total_weight.value().is_none());
    }
}
