//! 锁依赖图（**WP-P6-006**，JPA-04-007 §10.1）。
//!
//! `JPA-04-007 §10.1` 明文：**不得建第二套图类型**。因此本模块不定义自己的节点、
//! 边或图结构，只把 [`WaitForGraph`] **借来**（`&'a WaitForGraph`）做一次以锁为主键
//! 的重排。于是有两件事在类型层面就不成立：
//!
//! 1. 投影不可能与源图漂移——它没有自己的存储；
//! 2. 投影不可能活过源图——引用寿命绑死。
//!
//! [`LockProjection::graph`] 返回的正是同一个对象的引用，[`same_graph_is_projected`]
//! 用 `ptr::eq` 把它钉成断言。
//!
//! # 锁 → 持有者 → 等待者
//!
//! 一条 [`WaitEdge`] 的语义是「`waiting_thread` 因 `resource_id` 被 `blocking_thread`
//! 挡住」。按 `resource_id` 分组就得到锁视角：等待者来自 `waiting_thread`，持有者来自
//! `blocking_thread`。分组只**重排**、不**筛选**：[`LockProjection::covers_every_edge`]
//! 必须为真，被丢掉的边会让「这把锁没人等」这种假阴性静默出现。
//!
//! # 悬挂边必须留在视图里
//!
//! `blocking_thread` 为 [`Presence::Absent`] 的边（§10.2 的 `OWNER_UNKNOWN`）在本视图里
//! 落成 [`LockView::owner_is_unknown`] 为真的锁。**不得**因为拿不到持有者就把这把锁
//! 从视图里删掉——未加 `jstack -l` 的 dump 正是靠这些锁解释「为什么只能出候选结论」。
//!
//! # 一图两投影的共享点在 domain
//!
//! 线程侧投影住在 `analysis-thread::wait_graph`，本 crate 与它**没有依赖边**
//! （`Cargo.toml` 只列 kernel + domain + serde）。两份投影共享的是 `domain` 里那一张
//! 图，而不是彼此的类型。

use std::collections::BTreeMap;

use jpa_domain::lock::{CollectionCompleteness, DeadlockGrade, WaitEdge, WaitForGraph};

/// 是否会构建第二套图类型（§10.1：**不会**，本模块只投影）。
#[must_use]
pub const fn builds_a_second_graph_type() -> bool {
    false
}

/// 一把锁在等待图上的画像。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockView {
    /// 锁节点键（与 [`WaitGraphNode::lock`] 的 `key` 同口径）
    pub lock_key: String,
    /// 等待者（去重后按标识定序，跨运行可重复）
    pub waiters: Vec<String>,
    /// 图上出现的持有者（去重后定序）；空即「持有者未知」
    pub holders: Vec<String>,
    /// 参与本锁的关系标识
    pub relations: Vec<String>,
    /// 是否至少有一条边的持有者是悬挂的
    pub owner_is_unknown: bool,
    /// 是否至少有一条边可参与环检测
    pub has_cycle_admissible_edge: bool,
}

impl LockView {
    /// 是否为「有等待但不知道谁挡着」的锁。
    #[must_use]
    pub fn is_contended_without_owner(&self) -> bool {
        self.owner_is_unknown && !self.waiters.is_empty()
    }

    /// 是否为「持有者明确且有人在等」的锁——这一类才配得上竞争结论。
    #[must_use]
    pub fn is_contended_with_known_owner(&self) -> bool {
        !self.holders.is_empty() && !self.waiters.is_empty()
    }

    /// 是否出现了一个线程既等这把锁又被记为持有它的场景。
    ///
    /// 本视图不因此删边（删边会掩盖上游建图错误），只是把它标出来供复核。
    #[must_use]
    pub fn holder_is_also_waiting(&self) -> bool {
        self.holders
            .iter()
            .any(|holder| self.waiters.contains(holder))
    }
}

/// 锁视角投影。
///
/// `views` 的条数等于图里出现过的**资源节点**数（不是 `nodes` 里的 Lock 节点数）：
/// 一条边就足以让一把锁进入视图，而一个孤立声明的锁节点没有等待关系可投影。
/// 这个差别由 [`LockProjection::declared_without_edges`] 显式报出。
#[derive(Debug, Clone)]
pub struct LockProjection<'a> {
    source: &'a WaitForGraph,
    views: Vec<LockView>,
    declared_without_edges: usize,
}

impl<'a> LockProjection<'a> {
    /// 被投影的那张图本身（不是副本）。
    #[must_use]
    pub fn graph(&self) -> &'a WaitForGraph {
        self.source
    }

    /// 逐锁视图。
    #[must_use]
    pub fn views(&self) -> &[LockView] {
        &self.views
    }

    /// 视图覆盖的边数（所有锁的等待者计数之和）。
    #[must_use]
    pub fn projected_edge_count(&self) -> usize {
        self.views.iter().map(|view| view.relations.len()).sum()
    }

    /// 是否每一条图上的边都落进了恰好一个视图。
    #[must_use]
    pub fn covers_every_edge(&self) -> bool {
        self.projected_edge_count() == self.source.edges.len()
    }

    /// 只被声明、没有任何等待关系的锁节点数。
    #[must_use]
    pub const fn declared_without_edges(&self) -> usize {
        self.declared_without_edges
    }

    /// 有悬挂持有者的锁。
    #[must_use]
    pub fn unowned(&self) -> Vec<&LockView> {
        self.views
            .iter()
            .filter(|view| view.owner_is_unknown)
            .collect()
    }

    /// 竞争最重的锁（按等待者数降序，同数按标识定序）。
    #[must_use]
    pub fn hottest(&self, top: usize) -> Vec<&LockView> {
        let mut ordered: Vec<&LockView> = self.views.iter().collect();
        ordered.sort_by(|a, b| {
            b.waiters
                .len()
                .cmp(&a.waiters.len())
                .then_with(|| a.lock_key.cmp(&b.lock_key))
        });
        ordered.into_iter().take(top).collect()
    }

    /// 完备度直接取源图，不在本层重算（§10.3 是分档的唯一出处）。
    #[must_use]
    pub fn completeness(&self) -> CollectionCompleteness {
        self.source.completeness
    }

    /// 死锁结论等级上限（§11.3）。
    #[must_use]
    pub fn deadlock_grade_ceiling(&self) -> DeadlockGrade {
        self.completeness().deadlock_grade_ceiling()
    }

    /// 遍历预算是否合法（§10.4：`max_depth == 0` 时拒绝而不是无界运行）。
    #[must_use]
    pub fn traversal_budget_is_valid(&self) -> bool {
        self.source.traversal_budget_is_valid()
    }
}

/// 把等待图投影成「锁 → 持有者 → 等待者」。
#[must_use]
pub fn project(graph: &WaitForGraph) -> LockProjection<'_> {
    let mut grouped: BTreeMap<String, Vec<&WaitEdge>> = BTreeMap::new();
    for edge in &graph.edges {
        grouped
            .entry(edge.resource_id.to_string())
            .or_default()
            .push(edge);
    }

    // 先算「只被声明、没任何等待关系」的锁：下面 `for .. in grouped` 会整体取走所有权。
    let declared = graph
        .nodes
        .iter()
        .filter(|node| {
            node.kind == jpa_domain::lock::WaitGraphNodeKind::Lock
                && !grouped.contains_key(&node.key)
        })
        .count();

    let mut views: Vec<LockView> = Vec::new();
    for (lock_key, edges) in grouped {
        let mut waiters: Vec<String> = edges
            .iter()
            .map(|edge| edge.waiting_thread.to_string())
            .collect();
        waiters.sort();
        waiters.dedup();
        let mut holders: Vec<String> = edges
            .iter()
            .filter_map(|edge| edge.blocking_thread.value())
            .map(ToString::to_string)
            .collect();
        holders.sort();
        holders.dedup();
        let mut relations: Vec<String> = edges
            .iter()
            .map(|edge| edge.relation_id.to_string())
            .collect();
        relations.sort();
        views.push(LockView {
            lock_key,
            waiters,
            holders,
            relations,
            owner_is_unknown: edges.iter().any(|edge| edge.is_dangling()),
            has_cycle_admissible_edge: edges.iter().any(|edge| edge.is_cycle_admissible()),
        });
    }

    LockProjection {
        source: graph,
        views,
        declared_without_edges: declared,
    }
}

/// 供上层复用的边过滤器：只有非悬挂且证据非空的边才参与环检测（§10.2 / §11.2）。
#[must_use]
pub fn cycle_admissible_edges(graph: &WaitForGraph) -> Vec<&WaitEdge> {
    graph.cycle_admissible_edges()
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::ids::{LockId, RelationId, ThreadId};
    use jpa_domain::lock::{EvidenceRef, WaitGraphNode, WaitGraphNodeKind};
    use jpa_domain::quality::{AbsentReason, Presence};
    use jpa_kernel::{Confidence, EvidenceId, Timestamp, Uuid};

    fn thread_id(seed: u64) -> ThreadId {
        ThreadId::from_uuid(Uuid::from_u128(u128::from(seed) << 32 | 0x6c6f_636b))
    }

    fn lock_id(seed: u64) -> LockId {
        LockId::from_uuid(Uuid::from_u128(u128::from(seed) << 32 | 0x006c))
    }

    fn edge(waiter: u64, holder: Presence<ThreadId>, lock: u64) -> WaitEdge {
        let mut item = WaitEdge::new(
            RelationId::new(),
            thread_id(waiter),
            holder,
            lock_id(lock),
            Confidence::CERTAIN,
        );
        item.evidence_source = vec![EvidenceRef::new(
            EvidenceId::new(),
            jpa_domain::lock::LockEventSource::ThreadDumpText,
            format!("threaddump:line:{}", waiter),
        )
        .expect("定位串非空")];
        item
    }

    fn known(holder: u64) -> Presence<ThreadId> {
        Presence::measured(thread_id(holder))
    }

    fn unknown() -> Presence<ThreadId> {
        Presence::absent(AbsentReason::CapabilityMissing)
    }

    fn graph_with(edges: Vec<WaitEdge>) -> WaitForGraph {
        let mut graph = WaitForGraph::new(
            Timestamp::from_unix_millis(1_000),
            CollectionCompleteness::Complete,
        );
        graph.max_depth = 64;
        for edge in &edges {
            graph.nodes.push(WaitGraphNode::thread(edge.waiting_thread));
        }
        graph.edges = edges;
        graph
    }

    #[test]
    fn same_graph_is_projected() {
        assert!(!builds_a_second_graph_type());
        let graph = graph_with(vec![edge(1, known(2), 7)]);
        let projection = project(&graph);
        assert!(
            std::ptr::eq(projection.graph(), &graph),
            "投影必须复用同一张图，不是复制一份"
        );
    }

    #[test]
    fn every_edge_lands_in_exactly_one_view() {
        let graph = graph_with(vec![
            edge(1, known(2), 7),
            edge(3, known(2), 7),
            edge(4, known(5), 8),
        ]);
        let projection = project(&graph);
        assert!(projection.covers_every_edge());
        assert_eq!(projection.views().len(), 2, "两把锁");
        let hot = projection
            .views()
            .iter()
            .find(|view| view.lock_key == lock_id(7).to_string())
            .expect("同上");
        assert_eq!(hot.waiters.len(), 2);
        assert_eq!(hot.holders, vec![thread_id(2).to_string()]);
        assert!(!hot.owner_is_unknown);
        assert!(hot.has_cycle_admissible_edge);
    }

    #[test]
    fn a_dangling_edge_stays_visible_as_an_unowned_lock() {
        // 未加 `-l` 的典型后果：等锁的人看得见，挡着的人看不见。
        let mut graph = graph_with(vec![edge(1, unknown(), 7), edge(2, known(3), 8)]);
        graph.completeness = CollectionCompleteness::Partial;
        let projection = project(&graph);
        assert!(projection.covers_every_edge());
        assert_eq!(projection.unowned().len(), 1);
        let dangling = &projection.unowned()[0];
        assert!(dangling.is_contended_without_owner());
        assert!(!dangling.is_contended_with_known_owner());
        assert_eq!(graph.dangling_edge_count(), 1);
        assert_eq!(
            projection.deadlock_grade_ceiling(),
            DeadlockGrade::Candidate,
            "上限来自图完备度，本层不另立一套"
        );
    }

    #[test]
    fn multiple_holders_on_one_lock_are_all_kept() {
        // 同一把锁挂两个持有者 = 上游身份冲突，不得择一而弃其余。
        let graph = graph_with(vec![edge(1, known(2), 7), edge(3, known(4), 7)]);
        let projection = project(&graph);
        assert_eq!(projection.views().len(), 1);
        assert_eq!(projection.views()[0].holders.len(), 2);
        assert!(!projection.views()[0].owner_is_unknown);
    }

    #[test]
    fn a_holder_that_is_also_waiting_is_flagged_not_removed() {
        let graph = graph_with(vec![edge(1, known(1), 7)]);
        let projection = project(&graph);
        assert_eq!(projection.views().len(), 1);
        assert!(
            projection.views()[0].holder_is_also_waiting(),
            "selflock 反例要能被复核到，而不是被投影顺手抹平"
        );
        assert!(projection.covers_every_edge());
    }

    #[test]
    fn declared_locks_without_edges_are_reported_separately() {
        let mut graph = graph_with(vec![edge(1, known(2), 7)]);
        graph.nodes.push(WaitGraphNode::lock(lock_id(99)));
        let projection = project(&graph);
        assert_eq!(projection.declared_without_edges(), 1);
        assert_eq!(projection.views().len(), 1);
        assert!(projection.covers_every_edge());
        let kinds: Vec<WaitGraphNodeKind> = graph.nodes.iter().map(|n| n.kind).collect();
        assert!(kinds.contains(&WaitGraphNodeKind::Lock));
    }

    #[test]
    fn an_empty_graph_projects_to_nothing_and_keeps_the_budget_check() {
        let graph = graph_with(Vec::new());
        let projection = project(&graph);
        assert!(projection.views().is_empty());
        assert!(projection.covers_every_edge(), "0 条边也是全覆盖");
        assert!(projection.unowned().is_empty());
        assert!(projection.traversal_budget_is_valid());
        assert_eq!(projection.completeness(), CollectionCompleteness::Complete);
    }

    #[test]
    fn an_unset_budget_is_reported_instead_of_running_unbounded() {
        let mut graph = graph_with(vec![edge(1, known(2), 7)]);
        graph.max_depth = 0;
        let projection = project(&graph);
        assert!(
            !projection.traversal_budget_is_valid(),
            "§10.4 / §18 约束 4：预算未设限时拒绝而不是无界遍历"
        );
    }

    #[test]
    fn edges_without_evidence_are_not_cycle_admissible() {
        let mut bare = edge(1, known(2), 7);
        bare.evidence_source.clear();
        assert!(
            !bare.is_cycle_admissible(),
            "§11.2 末条：空证据的边不参与环检测"
        );
        assert!(!bare.is_dangling(), "但它的持有者是已知的，不算悬挂");
        let graph = graph_with(vec![bare]);
        let projection = project(&graph);
        assert!(projection.covers_every_edge());
        assert!(!projection.views()[0].has_cycle_admissible_edge);
        assert!(cycle_admissible_edges(&graph).is_empty());
    }
}
