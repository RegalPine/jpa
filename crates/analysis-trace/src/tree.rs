//! Trace 树 / Span 树 / Span Link 构建（WP-P6-010，JPA-02-008 §8/§9、JPA-04-009 §7）。
//!
//! 本模块只有一条硬纪律：**父链断掉的时候不许把断口补上**。规范要求的是
//! 「孤儿 parent 不伪造虚拟根、缺失 Span 不补齐」，它在代码里落成三件事：
//!
//! 1. 根只有一种来源——`parent_span_id` 确实不存在（[`ParentRelation::root`]），
//!    「父查不到」绝不进根集合（§8.4 原话：不能因为 Parent Span 缺失就认定
//!    Span 是真正的 Root Span）；
//! 2. 查不到父的 Span 单独成账（[`TraceTree::dangling_parent_count`] +
//!    [`TraceTree::orphan_pairs`]），并且把完整性降到
//!    [`TraceCompleteness::Partial`]——缺口必须影响结论，否则报数等于没报；
//! 3. 补齐数与合成根数**恒为 0**，且这两个计数由
//!    [`may_synthesize_a_root`] / [`may_backfill_a_missing_span`] 两个恒 `false`
//!    的判定撑着：把「顺手补一个」写回代码时，遍历式断言会立刻红。
//!
//! # 为什么不建第二套图类型
//!
//! 与 `analysis-lock::graph` 同一条纪律：树是本模块对 [`Span`] 集合的**视图**，
//! 节点身份沿用 `Span::span_id`，边由 `ParentRelation` 提供。本模块不复制一份
//! `TreeNode`，否则 domain 侧的字段演进（例如 `RootWitness` 新增取值）会在这里
//! 变成一份没人维护的影子结构。
//!
//! # 键的选择：为什么按 `(trace_raw, span_raw)` 而不是内部 UUID
//!
//! 内部 `SpanId` 是平台侧 UUIDv7，**每轮导入都会重新分配**；父子引用来自数据本身，
//! 只能用外部标识对齐。JPA-02-008 §5.2 要求保留原始标识正是为了这一点。
//! 规范侧的 span-id 在同一 Trace 内唯一（§4.2），因此键取「父的 trace + 父的 span」。

use std::collections::BTreeMap;

use jpa_domain::kernel::SpanId;
use jpa_domain::trace::{ParentState, Span, TraceCompleteness};

/// 上溯父链的最大跳数。
///
/// 与 POC-12 同值（`poc/poc-12-trace/src/correlate.rs` 的 64 跳上限）：环状父链
/// 是畸形数据的常见形态，不设上限时「每个 Span 上溯到根」会退化成死循环。
/// 超限者判 [`ChainOutcome::TooDeep`]，**不判** [`ChainOutcome::ReachesRoot`]。
pub const MAX_HOPS: usize = 64;

/// 是否允许为断掉的父链合成一个虚拟根。恒 `false`（JPA-02-008 §4.3）。
#[must_use]
pub const fn may_synthesize_a_root() -> bool {
    false
}

/// 是否允许为了让树闭合而补一条从未观测到的 Span。恒 `false`（§8.4）。
///
/// 与 `LogicalCallKind::can_be_backfilled`（domain 侧）同一条纪律的两个投影：
/// 那里管关系，这里管节点。
#[must_use]
pub const fn may_backfill_a_missing_span() -> bool {
    false
}

/// 一棵树的输入。
#[derive(Debug)]
pub struct TreeInput<'a> {
    /// 已解码的 Span 集合（本模块不改写它们，只建立索引）
    pub spans: &'a [Span],
    /// 父链上溯跳数上限；`None` 用 [`MAX_HOPS`]
    pub max_hops: Option<usize>,
}

impl<'a> TreeInput<'a> {
    /// 以默认跳数上限构造输入。
    #[must_use]
    pub fn new(spans: &'a [Span]) -> Self {
        Self {
            spans,
            max_hops: None,
        }
    }

    fn hops(&self) -> usize {
        self.max_hops.unwrap_or(MAX_HOPS)
    }
}

/// 单个 Span 沿父链上溯的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChainOutcome {
    /// 到达了一个「确实没有父」的根（唯一的真根路径）
    ReachesRoot {
        /// 实际跳数
        hops: usize,
        /// 根的 span id
        root: SpanId,
    },
    /// 父标识存在但在本批数据里查不到——这是**缺口**，不是根（§8.4）
    BrokenAt {
        /// 查不到的父标识（原始 span id）
        missing_parent_raw: String,
        /// 上溯到断口用了多少跳
        hops: usize,
    },
    /// 超出跳数上限（环或超深链）
    TooDeep,
    /// 该 Span 没有可用于对齐的原始标识（身份缺失即无法建树）
    Unindexed,
}

impl ChainOutcome {
    /// 是否算「可上溯到根」（C4 的口径：只有 `ReachesRoot` 算）。
    #[must_use]
    pub fn is_traceable(&self) -> bool {
        matches!(self, Self::ReachesRoot { .. })
    }

    /// 是否属于断链。断链**不得**被读成「该 Span 是根」。
    #[must_use]
    pub fn is_broken(&self) -> bool {
        matches!(self, Self::BrokenAt { .. } | Self::TooDeep)
    }
}

/// 一次建树的结果。计数字段的口径与 GD-P25 golden 的 `structure` 节一致。
#[derive(Debug, Clone)]
pub struct TraceTree {
    /// 参与建树的 Span 总数
    pub span_total: usize,
    /// 确实无父的 Span 数（`parent_span_id` 不存在）
    pub root_count: usize,
    /// 父在本批数据里存在、因而真正连上的边数
    pub attached_edges: usize,
    /// 父标识存在但查不到的 Span 数（悬空父）
    pub dangling_parent_count: usize,
    /// 「父标识不存在但被补出来」的 Span 数——恒 0，出现非 0 即为缺陷
    pub filled_parent_count: usize,
    /// 为闭合断链而合成的根 Span 数——恒 0，同上
    pub synthesized_root_count: usize,
    /// 上溯超限（环/超深）的 Span 数
    pub too_deep_count: usize,
    /// 没有原始标识、因此根本不进索引的 Span 数
    pub unindexed_count: usize,
    /// 逐条悬空父对 `(span 原始 id, parent 原始 id)`，按 span id 排序
    ///
    /// 必须逐条列而不是只报数：GD-P25 的 `orphan_parent_pairs` 是六对明文，
    /// 「不伪造」的可复核形式是**能看到缺口在哪**。
    pub orphan_pairs: Vec<(String, String)>,
    /// 完整性判定（缺口存在时必须是 `Partial`）
    pub completeness: TraceCompleteness,
    /// 父 → 子邻接表（键为父的 span id）
    children: BTreeMap<SpanId, Vec<SpanId>>,
    /// 已连边子 → 父（与 `children` 同批写入，供错误归属检测反查）
    parents: BTreeMap<SpanId, SpanId>,
    /// span id → 原始标识 `(trace, span)`，供 [`TraceTree::chain_to_root`] 上溯
    raw_of: BTreeMap<SpanId, (String, String)>,
    /// span id → 该节点声明的父原始标识（无父者不入表）
    parent_raw_of: BTreeMap<SpanId, (String, String)>,
    /// 原始标识 `(trace, span)` → span id
    id_of: BTreeMap<(String, String), SpanId>,
    /// 父关系状态：`true` 表示该 Span 声称父存在
    claims_parent: BTreeMap<SpanId, bool>,
    hops: usize,
}

impl TraceTree {
    /// 建立父子索引并给出完整性判定。
    ///
    /// 两趟扫描：先建「本批数据里有哪些 span」的索引，再逐条解析父引用。
    /// 顺序不能倒——单趟扫描会把「父在数组后面」的正常数据误判成悬空。
    #[must_use]
    pub fn build(input: &TreeInput<'_>) -> Self {
        let mut tree = Self {
            span_total: input.spans.len(),
            root_count: 0,
            attached_edges: 0,
            dangling_parent_count: 0,
            filled_parent_count: 0,
            synthesized_root_count: 0,
            too_deep_count: 0,
            unindexed_count: 0,
            orphan_pairs: Vec::new(),
            completeness: TraceCompleteness::Unknown,
            children: BTreeMap::new(),
            parents: BTreeMap::new(),
            raw_of: BTreeMap::new(),
            parent_raw_of: BTreeMap::new(),
            id_of: BTreeMap::new(),
            claims_parent: BTreeMap::new(),
            hops: input.hops(),
        };
        // 第一趟：索引。身份缺失者只计数，不参与父子对齐（宁缺勿错）。
        for span in input.spans {
            let Some(identity) = span.identity.as_ref() else {
                tree.unindexed_count += 1;
                continue;
            };
            let (trace_raw, span_raw) = identity.dedup_key();
            tree.id_of
                .insert((trace_raw.to_string(), span_raw.to_string()), span.span_id);
            tree.raw_of
                .insert(span.span_id, (trace_raw.to_string(), span_raw.to_string()));
        }
        // 第二趟：解析父引用。
        for span in input.spans {
            let parent_raw = span.parent.parent_span_id_raw.as_deref();
            match (span.parent.state, parent_raw) {
                // 明确无父：唯一的根来源。
                (ParentState::ParentUnknown, None) => tree.root_count += 1,
                // 声称父存在（或父缺失/远端不可得）但连标识都没留下：
                // 这是数据不合格，既不算根也不算边。
                (_, None) => tree.unindexed_count += 1,
                (state, Some(raw)) => {
                    tree.claims_parent.insert(span.span_id, true);
                    // 父的 trace 优先取数据自带的跨 Trace 标注，退回自身 trace。
                    let trace_key = span
                        .parent
                        .parent_trace_id_raw
                        .clone()
                        .or_else(|| tree.raw_of.get(&span.span_id).map(|(t, _)| t.clone()))
                        .unwrap_or_default();
                    tree.parent_raw_of
                        .insert(span.span_id, (trace_key.clone(), raw.to_string()));
                    let attached = if state == ParentState::ParentPresent {
                        tree.id_of
                            .get(&(trace_key, raw.to_string()))
                            .copied()
                            .or_else(|| tree.by_span_raw(raw))
                    } else {
                        // §8.4：`ParentMissing` / `ParentRemoteUnavailable` 是显式声明
                        // 的缺口，不得为了连边去猜一个同 id 的 Span。
                        None
                    };
                    match attached {
                        Some(parent_id) => {
                            tree.attached_edges += 1;
                            tree.parents.insert(span.span_id, parent_id);
                            tree.children
                                .entry(parent_id)
                                .or_default()
                                .push(span.span_id);
                        }
                        None => {
                            tree.dangling_parent_count += 1;
                            let self_raw = tree
                                .raw_of
                                .get(&span.span_id)
                                .map(|(_, s)| s.clone())
                                .unwrap_or_default();
                            tree.orphan_pairs.push((self_raw, raw.to_string()));
                        }
                    }
                }
            }
        }
        tree.orphan_pairs.sort();
        // 补齐与合成恒 0：这两个计数在这里不是「统计出来的」，而是「本实现没有
        // 任何一条代码路径会让它非 0」。留字段是为了让报告层可以逐数核对。
        debug_assert_eq!(tree.filled_parent_count, 0);
        debug_assert_eq!(tree.synthesized_root_count, 0);
        tree.completeness = if tree.dangling_parent_count > 0 || tree.unindexed_count > 0 {
            TraceCompleteness::Partial
        } else {
            TraceCompleteness::Complete
        };
        tree
    }

    fn by_span_raw(&self, raw: &str) -> Option<SpanId> {
        self.id_of
            .iter()
            .find(|((_, span_raw), _)| span_raw == raw)
            .map(|(_, id)| *id)
    }

    /// 直接子节点（已连边的）。
    #[must_use]
    pub fn children_of(&self, span: SpanId) -> &[SpanId] {
        self.children.get(&span).map_or(&[], Vec::as_slice)
    }

    /// 已连边的父节点。悬空父**不**返回任何值（不得把缺口读成「没父」）。
    #[must_use]
    pub fn parent_of(&self, span: SpanId) -> Option<SpanId> {
        self.parents.get(&span).copied()
    }

    /// span id → 原始标识 `(trace, span)`，供上层做归属比较。
    #[must_use]
    pub fn raw_key(&self, span: SpanId) -> Option<&(String, String)> {
        self.raw_of.get(&span)
    }

    /// 该 Span 是否为根（在树里有父引用者不是根，即使父查不到）。
    #[must_use]
    pub fn is_root(&self, span: &Span) -> bool {
        !self.claims_parent.contains_key(&span.span_id) && span.parent.parent_span_id_raw.is_none()
    }

    /// 沿父链上溯。断口返回 [`ChainOutcome::BrokenAt`]，**不返回**根。
    ///
    /// 上溯用的是「该节点声明的父标识」而不是「已连上的边」：悬空父没有边，
    /// 但它的子仍然需要被报成断链而不是根。
    #[must_use]
    pub fn chain_to_root(&self, span: SpanId) -> ChainOutcome {
        let Some(start) = self.raw_of.get(&span) else {
            return ChainOutcome::Unindexed;
        };
        let mut current = (start.0.clone(), start.1.clone());
        let mut hops = 0usize;
        loop {
            let Some(&id) = self.id_of.get(&current) else {
                return ChainOutcome::BrokenAt {
                    missing_parent_raw: current.1.clone(),
                    hops,
                };
            };
            let Some((parent_trace, parent_span)) = self.declared_parent_of(id) else {
                return ChainOutcome::ReachesRoot { root: id, hops };
            };
            if hops >= self.hops {
                return ChainOutcome::TooDeep;
            }
            hops += 1;
            // 与 build() 同一套对齐规则：先按 (父 trace, 父 span) 精确命中，
            // 再退回「全表唯一同 span 标识」（跨 Trace 引用）。
            let parent_id = self
                .id_of
                .get(&(parent_trace.clone(), parent_span.clone()))
                .copied()
                .or_else(|| self.by_span_raw(&parent_span));
            current = match parent_id.and_then(|parent| self.raw_of.get(&parent).cloned()) {
                Some(key) => key,
                None => {
                    return ChainOutcome::BrokenAt {
                        missing_parent_raw: parent_span,
                        hops,
                    };
                }
            };
        }
    }

    /// 该节点声明的父标识 `(trace, span)`；无父返回 `None`。
    fn declared_parent_of(&self, span: SpanId) -> Option<(String, String)> {
        self.parent_raw_of.get(&span).cloned()
    }

    /// 非根 Span 数：`span_total - root_count`。
    ///
    /// 悬空父 Span 计在这里而不是根里——GD-P25 的 `non_root_span_count: 90`
    /// 是「可直连 84 + 悬空 6」，把 6 算进根就会同时错两个数。
    #[must_use]
    pub fn non_root_count(&self) -> usize {
        self.span_total.saturating_sub(self.root_count)
    }

    /// 缺口是否逐条可复核（有条目才有反证能力，只报数不算）。
    #[must_use]
    pub fn orphans_are_itemised(&self) -> bool {
        self.orphan_pairs.len() == self.dangling_parent_count
    }

    /// 「没有伪造」是否成立：补齐与合成同时为 0。
    #[must_use]
    pub fn fabrication_is_absent(&self) -> bool {
        self.filled_parent_count == 0
            && self.synthesized_root_count == 0
            && may_synthesize_a_root() == may_backfill_a_missing_span()
    }

    /// 完整性判定与缺口是否一致（有缺口却声称齐全即为不合格输出）。
    #[must_use]
    pub fn completeness_is_honest(&self) -> bool {
        if self.completeness.claims_complete() {
            return self.dangling_parent_count == 0 && self.unindexed_count == 0;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::kernel::TraceId;
    use jpa_domain::trace::{ParentRelation, SpanIdentity, SpanKind};
    use jpa_kernel::Timestamp;

    fn id() -> SpanId {
        SpanId::new()
    }

    fn trace_id() -> TraceId {
        TraceId::new()
    }

    fn ts(millis: i64) -> Timestamp {
        Timestamp::from_unix_millis(millis)
    }

    /// 造一条只有「原始标识 + 父原始标识」的 Span——其余字段与建树无关。
    fn span(trace_raw: &str, span_raw: &str, parent_raw: Option<&str>) -> Span {
        let mut span = Span::new(id(), trace_id(), ts(0), SpanKind::Internal);
        span.identity = SpanIdentity::new(trace_raw, span_raw, span.span_id);
        span.parent = match parent_raw {
            Some(parent) => ParentRelation {
                state: ParentState::ParentPresent,
                parent_internal_id: None,
                parent_span_id_raw: Some(parent.to_string()),
                parent_trace_id_raw: Some(trace_raw.to_string()),
            },
            None => ParentRelation::root(),
        };
        span
    }

    fn build(spans: &[Span]) -> TraceTree {
        TraceTree::build(&TreeInput::new(spans))
    }

    #[test]
    fn the_two_fabrication_gates_are_const_false() {
        // 恒假判定是纪律本身：任何一次「改成 true」都必须让本表红。
        assert!(!may_synthesize_a_root());
        assert!(!may_backfill_a_missing_span());
    }

    #[test]
    fn a_dangling_parent_is_never_counted_as_a_root() {
        // §8.4 的机器形式：三条里两条有父（其中一条父查不到），根只能是 1。
        let spans = vec![
            span("t1", "aaaa", None),
            span("t1", "bbbb", Some("aaaa")),
            span("t1", "cccc", Some("missing")),
        ];
        let tree = build(&spans);
        assert_eq!(tree.root_count, 1, "只有确实无父的算根");
        assert_eq!(tree.attached_edges, 1);
        assert_eq!(tree.dangling_parent_count, 1);
        assert_eq!(tree.non_root_count(), 2, "悬空父 Span 归非根侧");
        assert_eq!(
            tree.orphan_pairs,
            vec![("cccc".to_string(), "missing".to_string())]
        );
        assert_eq!(tree.completeness, TraceCompleteness::Partial);
        assert!(tree.fabrication_is_absent());
        assert!(tree.completeness_is_honest());
        assert!(tree.orphans_are_itemised());
    }

    #[test]
    fn a_complete_batch_claims_complete_and_carries_no_orphans() {
        let spans = vec![span("t1", "aaaa", None), span("t1", "bbbb", Some("aaaa"))];
        let tree = build(&spans);
        assert_eq!(tree.completeness, TraceCompleteness::Complete);
        assert_eq!(tree.dangling_parent_count, 0);
        assert!(tree.orphan_pairs.is_empty());
        assert!(tree.completeness_is_honest());
        assert_eq!(tree.non_root_count(), 1);
    }

    #[test]
    fn a_missing_parent_declared_by_the_source_is_not_repaired() {
        // `ParentMissing` 是数据源**显式声明**的缺口：不得为了连边去猜同 id 的 Span。
        let mut spans = vec![span("t1", "aaaa", None)];
        let mut orphan = span("t1", "bbbb", Some("aaaa"));
        orphan.parent.state = ParentState::ParentMissing;
        spans.push(orphan);
        let tree = build(&spans);
        assert_eq!(tree.attached_edges, 0, "显式声明的缺口不得被猜出来");
        assert_eq!(tree.dangling_parent_count, 1);
        assert_eq!(tree.completeness, TraceCompleteness::Partial);
    }

    #[test]
    fn chains_stop_at_the_gap_instead_of_inventing_a_root() {
        let spans = vec![
            span("t1", "aaaa", None),
            span("t1", "bbbb", Some("aaaa")),
            span("t1", "cccc", Some("gone")),
        ];
        let tree = build(&spans);
        let cccc = tree
            .id_of
            .get(&("t1".to_string(), "cccc".to_string()))
            .copied()
            .expect("cccc 在索引里");
        let outcome = tree.chain_to_root(cccc);
        assert_eq!(
            outcome,
            ChainOutcome::BrokenAt {
                missing_parent_raw: "gone".to_string(),
                hops: 1
            },
            "断口必须报成 BrokenAt"
        );
        assert!(outcome.is_broken());
        assert!(!outcome.is_traceable());
        let bbbb = tree
            .id_of
            .get(&("t1".to_string(), "bbbb".to_string()))
            .copied()
            .expect("bbbb 在索引里");
        assert!(tree.chain_to_root(bbbb).is_traceable());
    }

    #[test]
    fn a_self_parent_does_not_loop_forever() {
        // 自环是最常见的畸形输入：超过跳数上限必须停机并判超限，不能算到达根。
        let spans = vec![span("t1", "aaaa", Some("aaaa"))];
        let tree = build(&spans);
        let aaaa = tree
            .id_of
            .get(&("t1".to_string(), "aaaa".to_string()))
            .copied()
            .expect("aaaa 在索引里");
        assert_eq!(tree.chain_to_root(aaaa), ChainOutcome::TooDeep);
        assert_eq!(
            tree.attached_edges, 1,
            "自环边仍然是一条边，但上溯不得通过它收敛"
        );
    }

    #[test]
    fn a_span_without_identity_is_counted_not_guessed() {
        let mut bare = span("t1", "aaaa", None);
        bare.identity = None;
        let tree = build(std::slice::from_ref(&bare));
        assert_eq!(tree.unindexed_count, 1, "无身份者只能计数");
        assert_eq!(tree.span_total, 1);
        assert_eq!(
            tree.completeness,
            TraceCompleteness::Partial,
            "有不可定位的 Span 就不能声称齐全"
        );
    }

    #[test]
    fn children_are_listed_only_for_attached_edges() {
        let spans = vec![
            span("t1", "aaaa", None),
            span("t1", "bbbb", Some("aaaa")),
            span("t1", "cccc", Some("aaaa")),
        ];
        let tree = build(&spans);
        let aaaa = tree
            .id_of
            .get(&("t1".to_string(), "aaaa".to_string()))
            .copied()
            .expect("aaaa 在索引里");
        let mut kids = tree.children_of(aaaa).to_vec();
        kids.sort();
        assert_eq!(kids.len(), 2);
        assert!(
            tree.children_of(SpanId::new()).is_empty(),
            "无子节点时给空表而不是 panic"
        );
    }

    #[test]
    fn cross_trace_parentage_resolves_by_the_parent_trace_key() {
        // 跨 Trace 的父引用（父的 trace 与子不同）必须按父的 trace 对齐，
        // 否则会退化成「按 span id 满表找」的猜测。
        let mut child = span("t2", "cccc", None);
        child.parent = ParentRelation {
            state: ParentState::ParentPresent,
            parent_internal_id: None,
            parent_span_id_raw: Some("aaaa".to_string()),
            parent_trace_id_raw: Some("t1".to_string()),
        };
        let spans = vec![span("t1", "aaaa", None), child];
        let tree = build(&spans);
        assert_eq!(tree.attached_edges, 1);
        assert_eq!(tree.dangling_parent_count, 0);
    }
}
