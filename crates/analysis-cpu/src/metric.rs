//! Self / Total 指标与 inclusive 树（WP-P4-005，JPA-02-003 §9.4、§13.3）。
//!
//! # 两套数字、一个口径来源
//!
//! §9.4 把指标定义成十项，其中与本层相关的四对是 `SelfWeight`/`TotalWeight` 与
//! `SelfSampleCount`/`TotalSampleCount`。本模块**两套同时产出**，因为它们回答的是
//! 不同问题：前者是「这个帧代表多少纳秒/多少字节」，后者是「有多少条样本落在这里」。
//! §9.3 禁止把样本数当时间，所以两者绝不混在同一个字段里——想比较必须先声明
//! 用的是哪一个，而 [`MetricPair::weight_metric`] 会把对应的 [`ProfileMetric`] 带出来。
//!
//! # 文案一律引用 domain，不在本层重写
//!
//! [`ProfileMetric::caveat()`] 是 §9.4 表格的原文。本模块任何地方都不出现
//! 「Sample Count 不等于调用次数」这类自己撰写的句子——两处文案必然漂移，
//! 而漂移最后由用户在报告里发现。
//!
//! # 分母必须是显式的
//!
//! 百分比没有「天然分母」。`Self%` 可以是「占全 Profile 权重」、可以是
//! 「占该帧 Total」、也可以是「占声明的墙上时长」——三者数字不同且都合法。
//! 因此 [`Denominator`] 是**入参**而不是内部推导，且 [`Ratio`] 永远携带它的
//! `basis` 标签。分母为 0 时 [`Ratio::value()`] 返回 `None` 而不是 `Some(0.0)`：
//! 「无法计算」与「计算结果是 0」在性能报告里是两个完全不同的结论。
//!
//! # inclusive 树的恒等式
//!
//! [`FrameTree`] 按**去重后的栈路径**建树（GD-P12.yaml 头注「每条栈计一次，即使
//! 递归多次」）。对每个节点要求：
//!
//! ```text
//! Total(node) == Self(node) + Σ Total(child)
//! ```
//!
//! 该恒等式在「叶子键没有在同一条栈里更早出现过」时必然成立。唯一的例外是
//! `a;b;c;b` 这类**叶子回指祖先**的栈：flat 口径要求 `Self(b)` 收到这条权重，
//! 而树里 `b` 之下还挂着 `c`，两者相加就会重算。本层不假装这种情况不存在——
//! [`FrameTree::reentrant_leaves()`] 单独计数，[`FrameTree::identity_check()`]
//! 给出通过/违反的节点数，报告据此声明「树形恒等式在 N 个节点上不适用」。

use std::collections::{BTreeMap, BTreeSet};

use jpa_domain::profile::{ProfileMetric, ProfileType, Sample, Stack, WeightSemantics, WeightUnit};

use crate::aggregate::{AbsorbError, Aggregation, FrameKey, RefusalTally};
use crate::context::{Refusal, Scope, Sum};

/// 占比的分母声明。
#[derive(Debug, Clone, PartialEq)]
pub enum Denominator {
    /// 全 Profile 的权重合计（默认，火焰图宽度就是这个）
    GrandTotalWeight,
    /// 全 Profile 的样本条数（`Self%` 走 sample-count 口径时用）
    GrandSampleCount,
    /// 调用方另行声明的分母（如「采样期间实际消耗的 CPU 时间」）
    Declared {
        /// 分母数值
        value: f64,
        /// 分母来源说明——**必须非空**，否则退回 [`Denominator::GrandTotalWeight`]
        label: String,
    },
}

impl Denominator {
    /// 分母标签（报告里必须与数字同现）。
    #[must_use]
    pub fn basis(&self) -> String {
        match self {
            Denominator::GrandTotalWeight => "TOTAL_WEIGHT".to_string(),
            Denominator::GrandSampleCount => "TOTAL_SAMPLE_COUNT".to_string(),
            Denominator::Declared { label, .. } => format!("DECLARED:{label}"),
        }
    }

    /// 从聚合结果解析出实际分母值。
    #[must_use]
    pub fn resolve(&self, aggregation: &Aggregation) -> f64 {
        match self {
            Denominator::GrandTotalWeight => aggregation.total_weight(),
            Denominator::GrandSampleCount => aggregation.total().count() as f64,
            Denominator::Declared { value, .. } => *value,
        }
    }
}

/// 一个占比：分子 + 已解析的分母 + 它属于哪个指标。
#[derive(Debug, Clone, PartialEq)]
pub struct Ratio {
    /// 分子
    pub numerator: f64,
    /// 分母（已解析的实际数值）
    pub denominator: f64,
    /// 分母来源标签
    pub basis: String,
    /// 该占比对应的 §9.4 指标（决定 caveat 文案）
    pub metric: ProfileMetric,
}

impl Ratio {
    /// 构造一个占比。
    #[must_use]
    pub fn new(
        numerator: f64,
        denominator: f64,
        basis: impl Into<String>,
        metric: ProfileMetric,
    ) -> Self {
        Self {
            numerator,
            denominator,
            basis: basis.into(),
            metric,
        }
    }

    /// 比值（0.0~1.0）；分母为 0 或非有限时返回 `None`——**不是** `Some(0.0)`。
    #[must_use]
    pub fn value(&self) -> Option<f64> {
        if self.denominator == 0.0 || !self.denominator.is_finite() || !self.numerator.is_finite() {
            return None;
        }
        Some(self.numerator / self.denominator)
    }

    /// 百分数文本；分母不合时输出 `n/a` 而不是 `0.00%`。
    #[must_use]
    pub fn text(&self) -> String {
        match self.value() {
            Some(ratio) => format!("{:.2}%", ratio * 100.0),
            None => format!("n/a（分母 {}，不可计算）", self.denominator_fmt()),
        }
    }

    /// 分母的可读形态。
    fn denominator_fmt(&self) -> String {
        if self.denominator == 0.0 {
            "0".to_string()
        } else if self.denominator.fract() == 0.0 && self.denominator.is_finite() {
            format!("{:.0}", self.denominator)
        } else {
            format!("{:.3}", self.denominator)
        }
    }

    /// §9.4 对该指标的口径提醒（原文转引，不重写）。
    #[must_use]
    pub fn caveat(&self) -> &'static str {
        self.metric.caveat()
    }

    /// 占比是否超出 [0, 1]（分母选错或聚合被拒时会出现，属信号不是错误）。
    #[must_use]
    pub fn is_out_of_range(&self) -> bool {
        self.value()
            .is_some_and(|ratio| !(0.0..=1.0).contains(&ratio))
    }
}

/// 一帧的两套 Self/Total 数字。
#[derive(Debug, Clone, PartialEq)]
pub struct FrameMetrics {
    /// 合并键
    pub key: FrameKey,
    /// Self 权重
    pub self_weight: f64,
    /// Total 权重
    pub total_weight: f64,
    /// Self 样本条数
    pub self_count: u64,
    /// Total 样本条数
    pub total_count: u64,
    /// 权重口径的 Self%/Total%
    pub weight: MetricPair,
    /// 计数口径的 Self%/Total%
    pub count: MetricPair,
    /// 权重是否逐位可复现
    pub weight_is_exact: bool,
}

impl FrameMetrics {
    /// Self 是否占 Total 的全部（叶子帧的判据）。
    #[must_use]
    pub fn is_exclusive_leaf(&self) -> bool {
        self.self_weight > 0.0 && (self.total_weight - self.self_weight).abs() <= f64::EPSILON
    }

    /// 「Self 大于 Total」——不可能出现的组合，留作读侧自检。
    #[must_use]
    pub fn is_contradictory(&self) -> bool {
        self.self_weight > self.total_weight + f64::EPSILON || self.self_count > self.total_count
    }
}

/// 同一口径下的 Self% 与 Total%。
#[derive(Debug, Clone, PartialEq)]
pub struct MetricPair {
    /// Self 占比
    pub self_share: Ratio,
    /// Total 占比
    pub total_share: Ratio,
}

impl MetricPair {
    /// 该配对的指标名（两个 [`Ratio`] 各自的 [`ProfileMetric`]）。
    #[must_use]
    pub fn metric_pair(&self) -> (ProfileMetric, ProfileMetric) {
        (self.self_share.metric, self.total_share.metric)
    }
}

/// 按语义与单位挑出正确的 §9.4 指标对（§9.3 的落点）。
///
/// 判据全部来自 domain（[`WeightSemantics::is_cpu_time`] 等），本层不再枚举一遍
/// 语义变体——否则 domain 加一个变体就会这里漏判。**绝不**因为「单位是纳秒」
/// 就声称是 CPU 时间——语义字段说了才算。
#[must_use]
pub fn weight_metrics_for(
    unit: WeightUnit,
    semantics: WeightSemantics,
) -> (ProfileMetric, ProfileMetric) {
    if !unit.is_time() {
        return (ProfileMetric::SelfWeight, ProfileMetric::TotalWeight);
    }
    if semantics.is_cpu_time() {
        return (ProfileMetric::SelfCpuTime, ProfileMetric::TotalCpuTime);
    }
    if semantics == WeightSemantics::WallTimeEstimate {
        return (ProfileMetric::SelfWallTime, ProfileMetric::TotalWallTime);
    }
    // `ContentionTimeEstimate` 有 time 语义但 §9.4 没有对应指标（它既不是 CPU
    // 也不等同于墙上时间）——宁可用通用的 Weight 也不能猜一个名字出来
    (ProfileMetric::SelfWeight, ProfileMetric::TotalWeight)
}

/// 由聚合结果生成逐帧指标表（顺序即 [`crate::context::ORDER_RULE`]）。
#[must_use]
pub fn frame_metrics(aggregation: &Aggregation, denominator: &Denominator) -> Vec<FrameMetrics> {
    let basis = denominator.basis();
    let scale = denominator.resolve(aggregation);
    let unit = aggregation.scope().context.unit;
    let semantics = aggregation.scope().context.semantics;
    let (self_weight_metric, total_weight_metric) = weight_metrics_for(unit, semantics);
    aggregation
        .methods()
        .rows()
        .into_iter()
        .map(|(key, cell)| FrameMetrics {
            self_weight: cell.own(),
            total_weight: cell.total(),
            self_count: cell.own_count(),
            total_count: cell.total_count(),
            weight: MetricPair {
                self_share: Ratio::new(cell.own(), scale, &basis, self_weight_metric),
                total_share: Ratio::new(cell.total(), scale, &basis, total_weight_metric),
            },
            count: MetricPair {
                self_share: Ratio::new(
                    cell.own_count() as f64,
                    aggregation.total().count() as f64,
                    "TOTAL_SAMPLE_COUNT",
                    ProfileMetric::SelfSampleCount,
                ),
                total_share: Ratio::new(
                    cell.total_count() as f64,
                    aggregation.total().count() as f64,
                    "TOTAL_SAMPLE_COUNT",
                    ProfileMetric::TotalSampleCount,
                ),
            },
            key,
            weight_is_exact: cell.weight_is_exact(),
        })
        .collect()
}

/// 树节点标识（arena 下标）。
pub type NodeId = usize;

/// inclusive 树的一个节点。
#[derive(Debug, Clone)]
pub struct Node {
    /// 合并键
    key: FrameKey,
    /// 深度（根为 0）
    depth: u32,
    /// 父节点
    parent: Option<NodeId>,
    /// 子节点（已按 [`crate::context::ORDER_RULE`] 排序）
    children: Vec<NodeId>,
    /// inclusive 合计
    total: Sum,
    /// 叶子归属
    own: Sum,
}

impl Node {
    /// 键。
    #[must_use]
    pub const fn key(&self) -> &FrameKey {
        &self.key
    }

    /// 深度。
    #[must_use]
    pub const fn depth(&self) -> u32 {
        self.depth
    }

    /// 父节点。
    #[must_use]
    pub const fn parent(&self) -> Option<NodeId> {
        self.parent
    }

    /// 子节点（排序后）。
    #[must_use]
    pub fn children(&self) -> &[NodeId] {
        &self.children
    }

    /// Total 权重。
    #[must_use]
    pub fn total(&self) -> f64 {
        self.total.weight()
    }

    /// Total 样本条数。
    #[must_use]
    pub fn total_count(&self) -> u64 {
        self.total.count()
    }

    /// Self 权重。
    #[must_use]
    pub fn own(&self) -> f64 {
        self.own.weight()
    }

    /// Self 样本条数。
    #[must_use]
    pub fn own_count(&self) -> u64 {
        self.own.count()
    }

    /// Total 侧完整 [`Sum`]。
    #[must_use]
    pub const fn total_sum(&self) -> &Sum {
        &self.total
    }

    /// 子树（不含自身）的 Self 权重之和。
    #[must_use]
    pub fn subtree_self(&self, tree: &FrameTree) -> f64 {
        self.children
            .iter()
            .filter_map(|child| tree.node(*child))
            .map(|child| child.own() + child.subtree_self(tree))
            .sum()
    }

    /// 子节点 Total 之和。
    #[must_use]
    pub fn children_total(&self, tree: &FrameTree) -> f64 {
        self.children
            .iter()
            .filter_map(|child| tree.node(*child))
            .map(Node::total)
            .sum()
    }
}

/// 恒等式核对结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdentityCheck {
    /// 核对过的节点数
    pub checked: u64,
    /// `Total == Self + Σ子Total` 成立的节点数
    pub held: u64,
    /// 不成立的节点数（全部应是叶子回指祖先造成，见模块头）
    pub violated: u64,
    /// 子树口径 `Total == Self + Σ子树Self` 不成立的节点数
    pub subtree_violated: u64,
}

impl IdentityCheck {
    /// 是否两种口径都全节点成立。
    #[must_use]
    pub const fn is_consistent(&self) -> bool {
        self.violated == 0 && self.subtree_violated == 0
    }
}

/// inclusive 帧树（按去重路径建树）。
#[derive(Debug, Clone)]
pub struct FrameTree {
    profile_type: ProfileType,
    scope: Option<Scope>,
    nodes: Vec<Node>,
    roots: Vec<NodeId>,
    /// 键 → 该键的全部节点（同名不同路径会落在多个节点，flat 汇总就是对它求和）
    index: BTreeMap<FrameKey, Vec<NodeId>>,
    /// 叶子回指祖先的栈条数
    reentrant_leaves: u64,
    refusals: RefusalTally,
    observed: u64,
    absorbed: u64,
    depth_max: u32,
}

impl FrameTree {
    /// 建空树；口径仍由首条合格样本确立。
    #[must_use]
    pub const fn new(profile_type: ProfileType) -> Self {
        Self {
            profile_type,
            scope: None,
            nodes: Vec::new(),
            roots: Vec::new(),
            index: BTreeMap::new(),
            reentrant_leaves: 0,
            refusals: RefusalTally::new(),
            observed: 0,
            absorbed: 0,
            depth_max: 0,
        }
    }

    /// 口径。
    #[must_use]
    pub const fn scope(&self) -> Option<&Scope> {
        self.scope.as_ref()
    }

    /// 全部节点。
    #[must_use]
    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    /// 根节点（已排序）。
    #[must_use]
    pub fn roots(&self) -> &[NodeId] {
        &self.roots
    }

    /// 取节点。
    #[must_use]
    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(id)
    }

    /// 节点总数——火焰图节点上界的实际驱动量（与样本数无关，只与**路径基数**有关）。
    #[must_use]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// 不同键的个数。
    #[must_use]
    pub fn key_count(&self) -> usize {
        self.index.len()
    }

    /// 某键对应的全部节点。
    #[must_use]
    pub fn nodes_for(&self, key: &FrameKey) -> &[NodeId] {
        self.index.get(key).map(Vec::as_slice).unwrap_or(&[])
    }

    /// 该键的 flat Total 汇总（= 所有同名节点的 Total 之和）。
    #[must_use]
    pub fn rollup_total(&self, key: &FrameKey) -> f64 {
        self.nodes_for(key)
            .iter()
            .filter_map(|id| self.node(*id))
            .map(Node::total)
            .sum()
    }

    /// 该键的 flat Self 汇总。
    #[must_use]
    pub fn rollup_self(&self, key: &FrameKey) -> f64 {
        self.nodes_for(key)
            .iter()
            .filter_map(|id| self.node(*id))
            .map(Node::own)
            .sum()
    }

    /// 叶子回指祖先的栈条数（恒等式例外的来源）。
    #[must_use]
    pub const fn reentrant_leaves(&self) -> u64 {
        self.reentrant_leaves
    }

    /// 被拒账面。
    #[must_use]
    pub const fn refusals(&self) -> &RefusalTally {
        &self.refusals
    }

    /// 入合计的条数。
    #[must_use]
    pub const fn absorbed(&self) -> u64 {
        self.absorbed
    }

    /// 最大树深。
    #[must_use]
    pub const fn depth_max(&self) -> u32 {
        self.depth_max
    }

    /// 吸收一条栈。
    ///
    /// 路径按**首次出现顺序去重**：`rec;fib;fib;base` 展开为 `rec → fib → base`。
    /// 这样每条栈对每个键最多贡献一次 Total，与 [`Aggregation`] 的 flat 口径一致，
    /// 于是 [`FrameTree::rollup_total`] 可以与 [`Aggregation::methods`] 逐数字对账。
    pub fn absorb(&mut self, stack: &Stack, sample: &Sample) -> Result<(), AbsorbError> {
        self.observed += 1;
        if sample.stack_reference != Some(stack.stack_id) {
            self.refusals.record(Refusal::DomainRefused);
            return Err(AbsorbError::StackMismatch);
        }
        if stack.frames.is_empty() {
            return Err(AbsorbError::EmptyStack);
        }
        let scope = match &self.scope {
            Some(existing) => existing.clone(),
            None => match Scope::of(sample, self.profile_type) {
                Some(fresh) => {
                    self.scope = Some(fresh.clone());
                    fresh
                }
                None => {
                    let reason = if sample.weight.is_valid() {
                        Refusal::WeightInconsistent
                    } else {
                        Refusal::WeightNotDeclared
                    };
                    self.refusals.record(reason);
                    return Err(AbsorbError::Refused(reason));
                }
            },
        };
        let mut probe = Sum::zero(scope.clone());
        if let Err(reason) = probe.absorb(sample) {
            self.refusals.record(reason);
            return Err(AbsorbError::Refused(reason));
        }
        let keys: Vec<FrameKey> = stack.frames.iter().map(FrameKey::of).collect();
        // 去重路径（保留首次出现的位置序）
        let mut path: Vec<FrameKey> = Vec::with_capacity(keys.len());
        let mut on_path: BTreeSet<&FrameKey> = BTreeSet::new();
        for key in &keys {
            if on_path.insert(key) {
                path.push(key.clone());
            }
        }
        let leaf = keys.last().expect("空栈已在上面拦住，keys 至少一元素");
        // 叶子不在去重路径末端 ⇒ 它回指了更早的祖先，恒等式在该节点不成立
        if path.last() != Some(leaf) {
            self.reentrant_leaves += 1;
        }
        let mut current: Option<NodeId> = None;
        let mut visited: Vec<NodeId> = Vec::with_capacity(path.len());
        for (depth, key) in path.iter().enumerate() {
            current = Some(self.entry(current, key, depth as u32, &scope));
            let id = current.expect("刚插入/查到");
            visited.push(id);
            let node = &mut self.nodes[id];
            // 先执行再断言：`debug_assert!` 的分支在 release 下是死代码，把有副作用
            // 的调用放在参数位上会让树节点权重在 release 档静默变 0。
            let absorbed = node.total.absorb(sample);
            debug_assert!(
                absorbed.is_ok(),
                "树节点不该拒已验证口径的样本：{absorbed:?}"
            );
        }
        // Self 记在叶子键所在的节点上（可能不是路径末端）
        if let Some(index) = visited.iter().position(|id| self.nodes[*id].key == *leaf) {
            let id = visited[index];
            let absorbed = self.nodes[id].own.absorb(sample);
            debug_assert!(
                absorbed.is_ok(),
                "叶子节点不该拒已验证口径的样本：{absorbed:?}"
            );
        }
        self.depth_max = self.depth_max.max(path.len() as u32);
        self.absorbed += 1;
        Ok(())
    }

    /// 找到或建立 `parent` 下键为 `key` 的子节点。
    fn entry(
        &mut self,
        parent: Option<NodeId>,
        key: &FrameKey,
        depth: u32,
        scope: &Scope,
    ) -> NodeId {
        if let Some(parent) = parent {
            if let Some(existing) = self.nodes[parent]
                .children
                .iter()
                .copied()
                .find(|child| self.nodes[*child].key == *key)
            {
                return existing;
            }
        } else if let Some(existing) = self
            .roots
            .iter()
            .copied()
            .find(|root| self.nodes[*root].key == *key)
        {
            return existing;
        }
        let id = self.nodes.len();
        self.nodes.push(Node {
            key: key.clone(),
            depth,
            parent,
            children: Vec::new(),
            total: Sum::zero(scope.clone()),
            own: Sum::zero(scope.clone()),
        });
        self.index.entry(key.clone()).or_default().push(id);
        match parent {
            Some(parent) => self.nodes[parent].children.push(id),
            None => self.roots.push(id),
        }
        id
    }

    /// 并上另一棵树（分片 fold 的 join）。
    #[must_use]
    pub fn merge(self, other: Self) -> Option<Self> {
        self.merge_checked(other).ok()
    }

    /// [`FrameTree::merge`] 的诊断版。
    pub fn merge_checked(self, other: Self) -> Result<Self, Refusal> {
        match (&self.scope, &other.scope) {
            (Some(left), Some(right)) => {
                if let Some(reason) = left.merge_refusal(right) {
                    return Err(reason);
                }
            }
            (None, Some(_)) => return Ok(other.merged_from(self)),
            (Some(_), None) | (None, None) => return Ok(self.merged_from(other)),
        }
        let mut out = self;
        let scope = out.scope.clone().expect("上面的 match 已保证两侧都有口径");
        // 逐个根嫁接；`out` 与 `other` 是两个对象，借用不冲突
        for root in &other.roots {
            let Some(source) = other.node(*root) else {
                continue;
            };
            let key = source.key.clone();
            let target = out.entry(None, &key, 0, &scope);
            graft(&mut out, target, &other, *root, &scope)?;
        }
        out.reentrant_leaves = out.reentrant_leaves.saturating_add(other.reentrant_leaves);
        out.refusals = std::mem::take(&mut out.refusals).merged(other.refusals);
        out.observed = out.observed.saturating_add(other.observed);
        out.absorbed = out.absorbed.saturating_add(other.absorbed);
        out.depth_max = out.depth_max.max(other.depth_max);
        Ok(out)
    }

    /// 只搬计数字段（对侧无数据时）。
    fn merged_from(mut self, empty: Self) -> Self {
        self.refusals = std::mem::take(&mut self.refusals).merged(empty.refusals);
        self.observed = self.observed.saturating_add(empty.observed);
        self.reentrant_leaves = self.reentrant_leaves.saturating_add(empty.reentrant_leaves);
        self.depth_max = self.depth_max.max(empty.depth_max);
        self
    }

    /// 排序全部节点的子表与根表（建树后调用一次，输出即确定）。
    ///
    /// 分两步：先按 `(Total 降序, 键升序)` 算出全局名次表，再按名次重排。
    /// 直接写 `node.children.sort_by(|a, b| sibling_cmp(&self.nodes, ..))` 会
    /// 让 `&mut self.nodes` 与读排序键同时发生，借用不成立。
    pub fn sort(&mut self) {
        let mut ordered: Vec<(f64, FrameKey, NodeId)> = self
            .nodes
            .iter()
            .enumerate()
            .map(|(id, node)| (node.total(), node.key.clone(), id))
            .collect();
        ordered.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(core::cmp::Ordering::Equal)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
        });
        let mut rank = vec![0usize; self.nodes.len()];
        for (position, entry) in ordered.iter().enumerate() {
            rank[entry.2] = position;
        }
        for node in &mut self.nodes {
            node.children.sort_by_key(|id| rank[*id]);
        }
        self.roots.sort_by_key(|id| rank[*id]);
    }

    /// 核对树形恒等式。
    #[must_use]
    pub fn identity_check(&self) -> IdentityCheck {
        let mut checked = 0u64;
        let mut held = 0u64;
        let mut violated = 0u64;
        let mut subtree_violated = 0u64;
        for id in 0..self.nodes.len() {
            let Some(node) = self.node(id) else {
                continue;
            };
            checked += 1;
            let direct = node.own() + node.children_total(self);
            if (node.total() - direct).abs() <= f64::EPSILON {
                held += 1;
            } else {
                violated += 1;
            }
            let subtree = node.own() + node.subtree_self(self);
            if (node.total() - subtree).abs() > f64::EPSILON {
                subtree_violated += 1;
            }
        }
        IdentityCheck {
            checked,
            held,
            violated,
            subtree_violated,
        }
    }

    /// 深度优先序输出的扁平行（报告与 CLI 直接可用）。
    #[must_use]
    pub fn walk(&self) -> Vec<WalkRow> {
        let mut out = Vec::with_capacity(self.nodes.len());
        let mut stack: Vec<NodeId> = self.roots.iter().copied().rev().collect();
        while let Some(id) = stack.pop() {
            let Some(node) = self.node(id) else {
                continue;
            };
            out.push(WalkRow {
                id,
                depth: node.depth,
                display: node.key.display().to_string(),
                identity: node.key.identity(),
                total: node.total(),
                self_weight: node.own(),
                total_count: node.total_count(),
            });
            for child in node.children.iter().rev().copied() {
                stack.push(child);
            }
        }
        out
    }
}

/// 一次深度优先遍历产出一行。
#[derive(Debug, Clone, PartialEq)]
pub struct WalkRow {
    /// 节点标识
    pub id: NodeId,
    /// 深度
    pub depth: u32,
    /// 展示名
    pub display: String,
    /// 合并档位
    pub identity: crate::aggregate::IdentityKind,
    /// Total 权重
    pub total: f64,
    /// Self 权重
    pub self_weight: f64,
    /// Total 样本条数
    pub total_count: u64,
}

/// 把 `other` 的 `source` 节点嫁接到 `out` 的 `target` 上（含递归子树）。
///
/// 参数只有五个：两侧树 + 两个节点位 + 口径。一开始写成 9 个平铺数值参数，
/// `clippy::too_many_arguments` 拦下是对的——那一堆 `f64`/`u64` 很容易传错顺序。
///
/// 递归栈深上界就是树深（[`FrameTree::depth_max`]），而 collapsed 数据里树深
/// 等于最大栈深——本层不自己发明深度，也不在 merge 里做尾部截断。
fn graft(
    out: &mut FrameTree,
    target: NodeId,
    other: &FrameTree,
    source: NodeId,
    scope: &Scope,
) -> Result<(), Refusal> {
    let Some(node) = other.node(source) else {
        return Ok(());
    };
    let children = node.children.clone();
    let (total_weight, total_count) = (node.total(), node.total_count());
    let (own_weight, own_count) = (node.own(), node.own_count());
    // 自身：值与条数一次搬完（见 `Sum::absorb_aggregate` 的理由）
    let slot = &mut out.nodes[target];
    slot.total
        .absorb_aggregate(total_weight, is_integral(total_weight), total_count)?;
    slot.own
        .absorb_aggregate(own_weight, is_integral(own_weight), own_count)?;
    for child in &children {
        let Some(child_node) = other.node(*child) else {
            continue;
        };
        let key = child_node.key.clone();
        let depth = child_node.depth;
        let slot = out.entry(Some(target), &key, depth, scope);
        graft(out, slot, other, *child, scope)?;
    }
    Ok(())
}

/// 权重值是否可视为整数（决定合并后的和是否逐位可复现，见 `context` 模块头）。
fn is_integral(value: f64) -> bool {
    value.fract() == 0.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aggregate::{Aggregator, IdentityKind};
    use jpa_domain::ids::{RecordingId, SampleId, StackId};
    use jpa_domain::profile::{
        Frame, FrameType, SampleWeight, Stack, StackStatus, ThreadAttribution, WeightSemantics,
        WeightUnit,
    };
    use jpa_kernel::{QualityState, Timestamp};

    fn at(millis: i64) -> Timestamp {
        Timestamp::from_unix_millis(millis)
    }

    fn counted(value: f64) -> SampleWeight {
        SampleWeight::raw(value, WeightUnit::Count, WeightSemantics::SampleCount)
    }

    fn fixture(path: &[&str], weight: f64) -> (Stack, Sample) {
        let recording = RecordingId::new();
        let mut stack = Stack::new(StackId::new(), recording, path.len() as u32);
        stack.stack_status = StackStatus::Complete;
        for (index, name) in path.iter().enumerate() {
            let mut frame = Frame::new(*name, index as u32, FrameType::MethodFrame);
            frame.symbol_name = Some((*name).to_string());
            stack.push_frame(frame);
        }
        let mut sample = Sample::new(
            SampleId::new(),
            recording,
            at(1_700_000_000_000),
            counted(weight),
            "collapsed",
        )
        .expect("必填四项");
        sample.stack_reference = Some(stack.stack_id);
        sample.source_sample_id = Some("l".to_string());
        sample.attribution = ThreadAttribution::Direct;
        sample.sample_quality = QualityState::Observed;
        (stack, sample)
    }

    fn key(name: &str) -> FrameKey {
        FrameKey::of(&Frame {
            symbol_name: Some(name.to_string()),
            ..Frame::new(name, 0, FrameType::MethodFrame)
        })
    }

    /// 一棵手工搭的小树：main → {a, b}，a → c。
    fn built(paths: &[(&[&str], f64)]) -> (Aggregation, FrameTree) {
        let mut aggregator = Aggregator::new(ProfileType::CpuSampling, 0);
        let mut tree = FrameTree::new(ProfileType::CpuSampling);
        for (path, weight) in paths {
            let (stack, sample) = fixture(path, *weight);
            aggregator.absorb(&stack, &sample).expect("吸收");
            tree.absorb(&stack, &sample).expect("建树");
        }
        tree.sort();
        (aggregator.finish().expect("有数据"), tree)
    }

    #[test]
    fn tree_matches_the_flat_rollup_number_for_number() {
        let (aggregation, tree) = built(&[
            (&["main", "a", "c"], 10.0),
            (&["main", "b"], 5.0),
            (&["main"], 1.0),
        ]);
        assert!(tree.identity_check().is_consistent());
        for (key, cell) in aggregation.methods().rows() {
            assert_eq!(
                tree.rollup_total(&key),
                cell.total(),
                "{} 的 Total 树侧与 flat 侧必须同一个数",
                key.display()
            );
            assert_eq!(tree.rollup_self(&key), cell.own());
        }
        assert_eq!(tree.node_count(), 4, "main/a/b/c 四个节点");
        assert_eq!(tree.rollup_total(&key("main")), 16.0);
        assert_eq!(tree.rollup_self(&key("main")), 1.0);
    }

    #[test]
    fn recursion_collapses_to_one_visit_per_stack() {
        let (aggregation, tree) = built(&[
            (&["rec", "fib", "fib", "fib", "base"], 25.0),
            (&["rec", "fib", "fib", "base"], 8.0),
        ]);
        // 去重后路径都是 rec → fib → base，故只有三个节点，不是 5+4 个
        assert_eq!(tree.node_count(), 3, "递归不得展开成节点");
        assert_eq!(tree.rollup_total(&key("fib")), 33.0);
        assert_eq!(tree.rollup_self(&key("fib")), 0.0);
        assert_eq!(tree.rollup_self(&key("base")), 33.0);
        assert_eq!(
            aggregation
                .methods()
                .cell(&key("fib"))
                .expect("fib")
                .total(),
            33.0
        );
        assert!(tree.identity_check().is_consistent());
        assert_eq!(tree.reentrant_leaves(), 0);
    }

    #[test]
    fn leaf_reentering_an_ancestor_is_counted_not_silently_broken() {
        // a;b;a：flat 口径下 Self(a)=7；树里 a 之下还挂着 b
        let (_aggregation, tree) = built(&[(&["a", "b", "a"], 7.0)]);
        assert_eq!(tree.reentrant_leaves(), 1);
        assert_eq!(tree.rollup_self(&key("a")), 7.0, "叶子口径仍按 golden 定义");
        let check = tree.identity_check();
        assert_eq!(check.checked, 2);
        assert_eq!(
            check.violated, 2,
            "重入会同时打断 a（Self+子Total 重算）与 b（Total 无 Self 可兑）两个节点"
        );
        // 子树口径 `Total == Self + Σ子树Self` 只在重复键本身那里挂：
        // a 的 Self 就是全栈权重，b 的子树 Self 为 0 但 Total=7
        assert_eq!(check.subtree_violated, 1);
        assert!(!check.is_consistent());
    }

    #[test]
    fn zero_denominator_yields_na_not_zero_percent() {
        let ratio = Ratio::new(3.0, 0.0, "TOTAL_WEIGHT", ProfileMetric::SelfWeight);
        assert_eq!(ratio.value(), None, "分母 0 不能算出 0%");
        assert!(ratio.text().starts_with("n/a"), "{}", ratio.text());
        assert!(!ratio.is_out_of_range(), "算不出来时不声称越界");
        let normal = Ratio::new(3.0, 12.0, "TOTAL_WEIGHT", ProfileMetric::SelfWeight);
        assert_eq!(normal.value(), Some(0.25));
        assert_eq!(normal.text(), "25.00%");
        let over = Ratio::new(13.0, 12.0, "DECLARED:x", ProfileMetric::TotalWeight);
        assert!(over.is_out_of_range(), "分母选错要能被读出来");
    }

    #[test]
    fn caveat_text_is_always_the_domain_original() {
        // 本层不得重写 §9.4 文案：任何 caveat 都必须逐字等于 domain 的返回
        for metric in ProfileMetric::ALL {
            let probe = Ratio::new(1.0, 2.0, "TOTAL_WEIGHT", metric);
            assert_eq!(probe.caveat(), metric.caveat(), "{metric:?}");
        }
        assert_eq!(
            ProfileMetric::SampleCount.caveat(),
            "不等于方法调用次数",
            "若这句变了，说明 domain 口径改了，报告模板要跟着改"
        );
    }

    #[test]
    fn time_semantics_selects_the_right_metric_pair() {
        assert_eq!(
            weight_metrics_for(WeightUnit::Count, WeightSemantics::SampleCount),
            (ProfileMetric::SelfWeight, ProfileMetric::TotalWeight),
            "计数语义绝不能自称时间指标"
        );
        assert_eq!(
            weight_metrics_for(WeightUnit::Nanosecond, WeightSemantics::CpuTimeEstimate),
            (ProfileMetric::SelfCpuTime, ProfileMetric::TotalCpuTime)
        );
        assert_eq!(
            weight_metrics_for(WeightUnit::Millisecond, WeightSemantics::WallTimeEstimate),
            (ProfileMetric::SelfWallTime, ProfileMetric::TotalWallTime)
        );
        // 竞争等待也是时间语义，但 §9.4 无对应指标：不得猜成 CPU 也不得猜成 wall
        assert_eq!(
            weight_metrics_for(
                WeightUnit::Nanosecond,
                WeightSemantics::ContentionTimeEstimate
            ),
            (ProfileMetric::SelfWeight, ProfileMetric::TotalWeight)
        );
        // 单位是纳秒但语义未知 → 只说 Weight，不说 CPU 时间
        assert_eq!(
            weight_metrics_for(WeightUnit::Nanosecond, WeightSemantics::Unknown),
            (ProfileMetric::SelfWeight, ProfileMetric::TotalWeight)
        );
    }

    #[test]
    fn shares_are_computed_against_the_declared_denominator() {
        let (aggregation, _) = built(&[(&["main", "hot"], 30.0), (&["main"], 10.0)]);
        let rows = frame_metrics(&aggregation, &Denominator::GrandTotalWeight);
        assert_eq!(rows.len(), 2);
        // main 的 Total=40 大于 hot=30，首行必是 main
        let main = &rows[0];
        assert_eq!(main.key.display(), "main");
        assert_eq!((main.total_weight, main.self_weight), (40.0, 10.0));
        assert_eq!(main.weight.total_share.value(), Some(1.0));
        assert_eq!(main.weight.self_share.value(), Some(0.25));
        assert_eq!(
            main.weight.self_share.caveat(),
            ProfileMetric::SelfWeight.caveat()
        );
        // 计数口径独立于权重口径：2 条样本，main 出现在 2 条里
        assert_eq!((main.total_count, main.self_count), (2, 1));
        assert_eq!(main.count.total_share.value(), Some(1.0));
        // 换一个分母，数字必须跟着变且标签说清楚
        let halved = frame_metrics(
            &aggregation,
            &Denominator::Declared {
                value: 80.0,
                label: "cpu-ns".to_string(),
            },
        );
        assert_eq!(halved[0].weight.total_share.value(), Some(0.5));
        assert_eq!(halved[0].weight.total_share.basis, "DECLARED:cpu-ns");
        // 计数口径的分母不受 Declared 影响（它总是总样本数），否则两套数字会互相覆盖
        assert_eq!(halved[0].count.total_share.value(), Some(1.0));
    }

    #[test]
    fn contradictory_rows_are_flagged_not_emitted_silently() {
        let row = FrameMetrics {
            key: key("x"),
            self_weight: 9.0,
            total_weight: 4.0,
            self_count: 3,
            total_count: 1,
            weight: MetricPair {
                self_share: Ratio::new(9.0, 4.0, "TOTAL_WEIGHT", ProfileMetric::SelfWeight),
                total_share: Ratio::new(4.0, 4.0, "TOTAL_WEIGHT", ProfileMetric::TotalWeight),
            },
            count: MetricPair {
                self_share: Ratio::new(
                    3.0,
                    1.0,
                    "TOTAL_SAMPLE_COUNT",
                    ProfileMetric::SelfSampleCount,
                ),
                total_share: Ratio::new(
                    1.0,
                    1.0,
                    "TOTAL_SAMPLE_COUNT",
                    ProfileMetric::TotalSampleCount,
                ),
            },
            weight_is_exact: true,
        };
        assert!(row.is_contradictory());
        assert!(!row.is_exclusive_leaf());
        let leaf = FrameMetrics {
            self_weight: 4.0,
            total_weight: 4.0,
            self_count: 1,
            total_count: 1,
            ..row
        };
        assert!(leaf.is_exclusive_leaf());
        assert!(!leaf.is_contradictory());
    }

    #[test]
    fn walk_is_depth_first_and_deterministic() {
        let (_, tree) = built(&[(&["main", "alpha", "x"], 5.0), (&["main", "beta"], 9.0)]);
        let first: Vec<String> = tree.walk().iter().map(|row| row.display.clone()).collect();
        let second: Vec<String> = tree.walk().iter().map(|row| row.display.clone()).collect();
        assert_eq!(first, second, "同一次建树两次遍历必须逐位相同");
        assert_eq!(
            first,
            vec!["main", "beta", "alpha", "x"],
            "兄弟按 Total 降序"
        );
        let depths: Vec<u32> = tree.walk().iter().map(|row| row.depth).collect();
        assert_eq!(depths, vec![0, 1, 1, 2]);
    }

    #[test]
    fn trees_fold_to_the_same_shape_as_a_single_pass() {
        let mut left_tree = FrameTree::new(ProfileType::CpuSampling);
        let (stack, sample) = fixture(&["main", "a"], 3.0);
        left_tree.absorb(&stack, &sample).expect("吸收");
        let mut right_tree = FrameTree::new(ProfileType::CpuSampling);
        let (other_stack, other_sample) = fixture(&["main", "b"], 4.0);
        right_tree
            .absorb(&stack_carrying(other_stack, &other_sample), &other_sample)
            .expect("吸收");
        let forward = left_tree
            .clone()
            .merge(right_tree.clone())
            .expect("同口径可合");
        let backward = right_tree.clone().merge(left_tree.clone()).expect("反向");
        assert_eq!(forward.node_count(), backward.node_count());
        assert_eq!(
            forward.rollup_total(&key("main")),
            backward.rollup_total(&key("main"))
        );
        assert_eq!(forward.rollup_total(&key("main")), 7.0);
        assert_eq!(forward.rollup_total(&key("a")), 3.0);
        assert_eq!(forward.rollup_self(&key("b")), 4.0);
        assert_eq!(forward.absorbed(), 2);
        assert_eq!(forward.refusals().total(), 0);
    }

    /// `fixture` 造的 sample 与 stack 已互相引用，这里只是把可读性补足。
    fn stack_carrying(mut stack: Stack, sample: &Sample) -> Stack {
        stack.sample_id = Some(sample.sample_id);
        stack
    }

    #[test]
    fn identity_kind_is_carried_onto_the_walk_row() {
        let mut anonymous = Frame::new("raw-1", 0, FrameType::NativeFrame);
        anonymous.instruction_pointer = Some(0x10);
        let mut named = Frame::new("n", 1, FrameType::MethodFrame);
        named.symbol_name = Some("com.foo.Bar#baz".to_string());
        assert_eq!(FrameKey::of(&anonymous).identity(), IdentityKind::Anonymous);
        assert_eq!(FrameKey::of(&named).identity(), IdentityKind::NameOnly);
        assert!(!FrameKey::of(&named).identity().may_claim_same_method());
    }
}
