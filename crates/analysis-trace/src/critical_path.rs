//! 关键路径与时间重叠（WP-P6-011，JPA-04-009 §7.3/§10、JPA-02-011 §12.3）。
//!
//! 本模块把三件事分开算，混在一起就是这类分析最常见的错误：
//!
//! 1. **并行分支**：一个父有多个子时，关键路径只走「最长的那条」，其余分支单列计数。
//!    把所有子分支的耗时相加得到的不是关键路径，而是「如果这些活儿串行干需要多久」——
//!    一个数据里不存在的时间。
//! 2. **时间重叠**：两条不相关的 Span（典型是后台线程与请求 Span）在墙上钟上重叠，
//!    这是**并行事实**，不是调用关系。GD-P25 实测 242 组重叠、跨 trace 242 组，
//!    由它生成的父子边必须 **0** 条（`tests/golden/trace/GD-P25-…yaml` 的 C2）。
//! 3. **异步链接**：交接点上下的时间是**断裂**的（提交与执行是两个时刻），
//!    因此跨越异步交接的路径段不能按连续墙钟累加，`CriticalPath::async_hops` 就是
//!    这条提醒的机器形式。
//!
//! # 「重叠 ≠ 调用」为什么必须做成机械可检
//!
//! 注释挡不住想省事的人。这里落三道，且**两两配对**以防恒真：
//!
//! | 防线 | 形式 |
//! |---|---|
//! | 构造面 | [`overlap_may_create_an_edge`] 恒 `false`；本模块没有任何「从重叠取父子」的函数 |
//! | 计数面 | [`CriticalPathReport::edges_from_overlap`] 恒 0，且 [`CriticalPathReport::overlap_never_became_an_edge`] 同时要求重叠数 > 0（否则只是没有重叠可算的空跑） |
//! | 文案面 | [`PHRASE_BAN`] 内联禁词表 + [`CriticalPathReport::text_is_clean`]，扫描本模块自己产出的每一行说明文本 |
//!
//! 文案面必须有**正控**用例（禁词写进字符串确实能被检出），否则「检查通过」等于
//! 「检查没生效」。这条纪律沿用 P5 的 WP-P5-009（`analysis-memory::leak` 的
//! `forbidden_word_never_appears_in_any_reason`，内联 + CLI 黑盒双侧）。
//!
//! # 预算：拒绝而不是无界运行
//!
//! [`PathBudget`] 的合法性口径与 `domain::lock::WaitForGraph::traversal_budget_is_valid`
//! 完全一致——**上界为 0 视为未设限，未设限就拒绝遍历**，而不是当成「没有上限」。
//! 超预算时按 `WaitForGraph::pruned_edge_count` 的做法声明被裁剪数量，并输出
//! [`PartialResult`]；静默截断是 JPA-07-005 §12.5 明确禁止的形态。

use std::collections::BTreeMap;

use jpa_domain::kernel::SpanId;
use jpa_domain::temporal::ComparableState;
use jpa_domain::trace::Span;
use jpa_kernel::{PartialResult, U64Range};

use crate::async_context::{attribute, propagation_is_async};
use crate::logical_call::{overlap_proves_a_call, relation_from_time_overlap};
use crate::tree::TraceTree;

/// 说明文本里不得出现的结论级措辞（「内联禁词」侧）。
///
/// 表里的串不是随手举的例子：每一条都是「把重叠/并行说成因果或调用」的实际句式，
/// 与 §7.3 的禁令逐字对应。英文条目是为了覆盖将来可能加的英文标签。
pub const PHRASE_BAN: [&str; 8] = [
    "重叠即调用",
    "重叠说明调用",
    "时间重叠导致",
    "同时执行因此调用",
    "并行分支累加",
    "overlap proves",
    "overlap implies",
    "overlap caused",
];

/// 文本是否在用「重叠/并行」断言因果或调用。
///
/// 大小写不敏感（英文条目），条目命中即真。本模块产出的每一行说明都要过它。
#[must_use]
pub fn text_asserts_overlap_is_a_call(text: &str) -> bool {
    let lower = text.to_lowercase();
    PHRASE_BAN
        .iter()
        .any(|phrase| lower.contains(&phrase.to_lowercase()))
}

/// 时间重叠能否生成一条父子边。恒 `false`（§7.3）。
#[must_use]
pub const fn overlap_may_create_an_edge() -> bool {
    false
}

/// 遍历预算（对齐 `WaitForGraph` 的 `max_depth` / `pruned_edge_count` 口径）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PathBudget {
    /// 单条路径最多经过的节点数
    pub max_path_nodes: usize,
    /// 重叠枚举最多产出的对数
    pub max_overlap_pairs: usize,
    /// 重叠枚举最多检视的候选对数（平方复杂度的硬闸）
    pub max_examined_pairs: usize,
}

impl Default for PathBudget {
    fn default() -> Self {
        Self::CONSERVATIVE
    }
}

impl PathBudget {
    /// 默认档：够 GD-P25（180 Span / 242 重叠对）跑完，又远小于平方上界。
    pub const CONSERVATIVE: Self = Self {
        max_path_nodes: 1_000,
        max_overlap_pairs: 100_000,
        max_examined_pairs: 2_000_000,
    };

    /// 预算是否已设限。任一维度为 0 即「未设限」，**不得**开始遍历。
    #[must_use]
    pub const fn is_valid(&self) -> bool {
        self.max_path_nodes > 0 && self.max_overlap_pairs > 0 && self.max_examined_pairs > 0
    }
}

/// 输入。
#[derive(Debug)]
pub struct CriticalPathInput<'a> {
    /// 已解码 Span
    pub spans: &'a [Span],
    /// 已建好的树：路径只沿它的**已连边**下行，缺口不会被绕过
    pub tree: &'a TraceTree,
    /// 重叠对照组（Span 名等于该值的一侧）。给 `None` 时不枚举重叠
    pub focus: Option<&'a str>,
    /// 遍历预算
    pub budget: &'a PathBudget,
}

/// 一条关键路径。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CriticalPath {
    /// 所属请求（原始 traceId）
    pub trace_raw: String,
    /// 路径起点（必须是真正的根，不是补出来的）
    pub root_span: SpanId,
    /// 路径上的节点，自根向下
    pub nodes: Vec<SpanId>,
    /// 串行耗时（只累加路径上各节点的独占时间）
    pub serial_ns: u64,
    /// 并行分支数（路径上「有多个子」的节点处计多余分支）
    pub parallel_branch_count: usize,
    /// 跨越异步交接的边数（这些处时间不连续）
    pub async_hops: usize,
    /// 因预算被截断
    pub truncated: bool,
    /// 路径上是否所有节点都有起止时间（缺时间者按 0 计并如实标注）
    pub timing_is_complete: bool,
}

impl CriticalPath {
    /// 路径长度（节点数）。
    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// 空路径判定（为满足 `len` 的 clippy 契约而存在，正常构造不会出现）。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }
}

/// 时间重叠的观测事实。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OverlapFacts {
    /// 确认重叠的对数（C2 的 `overlap_pairs`）
    pub pairs: usize,
    /// 其中跨 traceId 的对数（C2 的 `cross_trace_overlap`）
    pub cross_trace: usize,
    /// 其中同 traceId 的对数
    pub same_trace: usize,
    /// 因钟域不可比而跳过未判定的对数（不猜重叠也不猜不重叠）
    pub incomparable_skipped: usize,
    /// 因缺结束时间而无法比较的对数
    pub untimeable_skipped: usize,
    /// 实际检视的候选对数
    pub examined: usize,
    /// 是否因预算截断
    pub truncated: bool,
}

/// 关键路径产出。
#[derive(Debug, Clone)]
pub struct CriticalPathReport {
    /// 每条 trace 的最长路径，按原始 traceId 排序
    pub paths: Vec<CriticalPath>,
    /// 重叠观测
    pub overlap: OverlapFacts,
    /// 由重叠生成的边数——恒 0
    pub edges_from_overlap: usize,
    /// 存在并行分支的 trace 数
    pub branching_traces: usize,
    /// 全部路径上的异步交接边数
    pub async_hops: usize,
    /// 因预算被放弃的 Span 数（截断造成，与数据缺口分开计）
    pub pruned_span_count: usize,
    /// 父链上溯不到根的 Span 数（数据缺口，不是预算造成）
    ///
    /// 这些 Span 不可能出现在任何一条自根向下的路径上，本表**不**为它们补父、
    /// 也不把它们当根（§8.4），因此它们必须单独有数，否则「路径表比 Span 少」
    /// 就成了一个无法解释的差额。
    pub unrooted_span_count: usize,
    /// 预算是否合法（非法时本表是「拒绝」而不是空结果）
    pub budget_is_valid: bool,
    /// 资源与完整性声明
    pub partial: PartialResult,
}

impl CriticalPathReport {
    /// 计算关键路径并枚举重叠。
    #[must_use]
    pub fn build(input: &CriticalPathInput<'_>) -> Self {
        if !input.budget.is_valid() {
            // 未设限：拒绝遍历。返回的 `partial` 不可用，调用方据此降级退出码。
            return Self {
                paths: Vec::new(),
                overlap: OverlapFacts::default(),
                edges_from_overlap: 0,
                branching_traces: 0,
                async_hops: 0,
                pruned_span_count: input.spans.len(),
                unrooted_span_count: 0,
                budget_is_valid: false,
                partial: PartialResult::empty(
                    "遍历预算未设限（上界为 0），关键路径遍历已拒绝而不是无界运行",
                ),
            };
        }
        let overlap = count_overlaps(input);
        let mut paths = Vec::new();
        let mut branching_traces = 0usize;
        let mut async_hops = 0usize;
        let mut pruned_span_count = 0usize;
        // 不另设 `truncated` 旗标：路径截断必然让 `pruned_span_count > 0`，重叠截断
        // 已由 `overlap.truncated` 承担，多一个旗标只会多出一次「旗标与计数不一致」。
        // 上溯不到根的 Span 数：与 `TraceTree::dangling_parent_count` 不等价——
        // 断链节点的**后代**同样到不了根，但父标识本身是齐的。
        let unrooted_span_count = input
            .spans
            .iter()
            .filter(|span| {
                !matches!(
                    input.tree.chain_to_root(span.span_id),
                    crate::tree::ChainOutcome::ReachesRoot { .. }
                        | crate::tree::ChainOutcome::Unindexed
                )
            })
            .count();
        for (trace_raw, members) in group_by_trace(input) {
            let mut best: Option<CriticalPath> = None;
            for &span_id in &members {
                let Some(span) = span_of(input, span_id) else {
                    continue;
                };
                if !input.tree.is_root(span) {
                    continue;
                }
                let mut path = walk(input, &trace_raw, span_id);
                match path.nodes.len() {
                    0 => {}
                    len if len > input.budget.max_path_nodes => {
                        path.truncated = true;
                        path.nodes.truncate(input.budget.max_path_nodes);
                        pruned_span_count += len - input.budget.max_path_nodes;
                    }
                    _ => {}
                }
                if best
                    .as_ref()
                    .is_none_or(|current| path.serial_ns > current.serial_ns)
                {
                    best = Some(path);
                }
            }
            match best {
                Some(path) => {
                    if path.parallel_branch_count > 0 {
                        branching_traces += 1;
                    }
                    async_hops += path.async_hops;
                    paths.push(path);
                }
                None => {
                    // 该 trace 没有任何可确认的根（整组都在断链或环上）。
                    // 计数已由 `unrooted_span_count` 承担，这里不再重复扣。
                }
            }
        }
        paths.sort_by(|a, b| a.trace_raw.cmp(&b.trace_raw));
        // 降级声明：预算裁剪与数据缺口分开的 unit，原因逐条可读。
        let mut failed_units: Vec<String> = Vec::new();
        let mut reasons: Vec<String> = Vec::new();
        if overlap.truncated {
            reasons.push(format!(
                "重叠枚举达到预算上界 {} 对后停止，后续候选未检视",
                input.budget.max_overlap_pairs
            ));
            failed_units.push("overlap-scan".to_string());
        }
        if pruned_span_count > 0 {
            reasons.push(format!("{} 条 Span 因路径长度上界被截", pruned_span_count));
            failed_units.push("critical-path".to_string());
        }
        if input.tree.dangling_parent_count > 0 {
            reasons.push(format!(
                "悬空父 {} 条：断链上的 Span 不补父、不当根",
                input.tree.dangling_parent_count
            ));
            failed_units.push("parent-chain".to_string());
        }
        if unrooted_span_count > 0 {
            reasons.push(format!(
                "{} 条 Span 上溯不到根，未进入任何一条路径",
                unrooted_span_count
            ));
        }
        let partial = if reasons.is_empty() {
            PartialResult::complete()
        } else {
            PartialResult::partial(
                failed_units,
                Some(U64Range {
                    start: 0,
                    end: input.spans.len() as u64,
                }),
                reasons,
            )
        };
        Self {
            paths,
            overlap,
            edges_from_overlap: 0,
            branching_traces,
            async_hops,
            pruned_span_count,
            unrooted_span_count,
            budget_is_valid: true,
            partial,
        }
    }

    /// 「重叠没有变成边」是否成立：重叠确实存在，而由它生成的边为 0。
    ///
    /// 与 `LogicalCallReport::overlap_never_became_a_call` 同构，两半缺一不可。
    #[must_use]
    pub fn overlap_never_became_an_edge(&self) -> bool {
        self.overlap.pairs > 0
            && self.edges_from_overlap == 0
            && !overlap_may_create_an_edge()
            && !overlap_proves_a_call()
            && relation_from_time_overlap().is_none()
    }

    /// 是否发生了截断（路径或重叠任一）。
    #[must_use]
    pub fn is_truncated(&self) -> bool {
        self.overlap.truncated
            || self.pruned_span_count > 0
            || self.paths.iter().any(|path| path.truncated)
    }

    /// 是否存在缺口（断链、上溯不到根、或被预算裁剪）。
    #[must_use]
    pub fn has_gaps(&self) -> bool {
        self.is_truncated() || self.unrooted_span_count > 0
    }

    /// 降级是否被显式声明：一旦有缺口，`partial` 就不能说「齐全」且必须给原因。
    #[must_use]
    pub fn degradation_is_declared(&self) -> bool {
        !self.has_gaps()
            || (!self.partial.completeness.is_conclusive() && !self.partial.reasons.is_empty())
    }

    /// 拒绝路径是否可见：非法预算必须留下「被拒绝」的证据，而不是空表冒充「没有数据」。
    #[must_use]
    pub fn rejection_is_visible(&self) -> bool {
        self.budget_is_valid || (self.paths.is_empty() && !self.partial.usable)
    }

    /// 本模块产出的全部说明文本（供禁词自检）。
    ///
    /// 只扫自己生成的行：这是「内联禁词」侧，CLI / 报告文案侧的黑盒复检住在
    /// `app-cli/tests/thread_lock_trace.rs`（Stage 6）。
    #[must_use]
    pub fn summary_lines(&self) -> Vec<String> {
        let mut lines = vec![
            format!(
                "关键路径 {} 条，重叠 {} 组（跨 trace {} 组），由重叠生成的边 {}",
                self.paths.len(),
                self.overlap.pairs,
                self.overlap.cross_trace,
                self.edges_from_overlap
            ),
            format!(
                "并行分支涉及 {} 条 trace，异步交接 {} 处，钟域不可比跳过 {} 对，缺结束时间跳过 {} 对",
                self.branching_traces,
                self.async_hops,
                self.overlap.incomparable_skipped,
                self.overlap.untimeable_skipped
            ),
            format!(
                "上溯不到根的 Span {} 条（其中悬空父直接可数），因预算被截 {} 条",
                self.unrooted_span_count, self.pruned_span_count
            ),
        ];
        for path in &self.paths {
            lines.push(format!(
                "trace {}：路径 {} 节点，串行 {} ns，并行分支 {} 个，异步交接 {} 处",
                path.trace_raw,
                path.nodes.len(),
                path.serial_ns,
                path.parallel_branch_count,
                path.async_hops
            ));
        }
        lines.extend(self.partial.reasons.iter().cloned());
        lines
    }

    /// 说明文本是否干净（不含任何结论级禁词）。
    #[must_use]
    pub fn text_is_clean(&self) -> bool {
        self.summary_lines()
            .iter()
            .all(|line| !text_asserts_overlap_is_a_call(line))
    }
}

/// 枚举「对照组 vs 其余」的时间重叠。
fn count_overlaps(input: &CriticalPathInput<'_>) -> OverlapFacts {
    let mut facts = OverlapFacts::default();
    let Some(focus) = input.focus else {
        return facts;
    };
    let one_side: Vec<&Span> = input
        .spans
        .iter()
        .filter(|span| span.span_name.as_deref() == Some(focus))
        .collect();
    let other_side: Vec<&Span> = input
        .spans
        .iter()
        .filter(|span| span.span_name.as_deref() != Some(focus))
        .collect();
    'outer: for a in &one_side {
        for b in &other_side {
            if facts.examined >= input.budget.max_examined_pairs {
                facts.truncated = true;
                break 'outer;
            }
            facts.examined += 1;
            if !matches!(a.comparability_with(b, None), ComparableState::Direct) {
                facts.incomparable_skipped += 1;
                continue;
            }
            let (Some(x), Some(y), Some(p), Some(q)) = (
                a.start_time.normalized_nanos(),
                a.end_time.as_ref().and_then(|t| t.normalized_nanos()),
                b.start_time.normalized_nanos(),
                b.end_time.as_ref().and_then(|t| t.normalized_nanos()),
            ) else {
                // 结束时间没给就是没给（§5.5）：不算重叠也不算不重叠。
                facts.untimeable_skipped += 1;
                continue;
            };
            if x <= q && y >= p {
                if facts.pairs >= input.budget.max_overlap_pairs {
                    facts.truncated = true;
                    break 'outer;
                }
                facts.pairs += 1;
                let same = same_trace_pair(input, a, b);
                match same {
                    Some(true) => facts.same_trace += 1,
                    Some(false) => facts.cross_trace += 1,
                    // 原始标识缺失时无从判断跨不跨 trace，按「未判定」留在跳过计数里。
                    None => facts.incomparable_skipped += 1,
                }
            }
        }
    }
    facts
}

/// 两条 Span 是否属于同一请求；任一侧缺原始标识返回 `None`（不猜）。
fn same_trace_pair(input: &CriticalPathInput<'_>, a: &Span, b: &Span) -> Option<bool> {
    let key = |span: &Span| {
        input
            .tree
            .raw_key(span.span_id)
            .map(|(trace, _)| trace.clone())
    };
    let (Some(first), Some(second)) = (key(a), key(b)) else {
        return None;
    };
    Some(first == second)
}

fn span_of<'a>(input: &CriticalPathInput<'a>, span_id: SpanId) -> Option<&'a Span> {
    input.spans.iter().find(|span| span.span_id == span_id)
}

/// 按原始 traceId 分组。无原始标识的 Span 单独成组（`""`），它们进不了路径表。
fn group_by_trace(input: &CriticalPathInput<'_>) -> Vec<(String, Vec<SpanId>)> {
    let mut grouped: BTreeMap<String, Vec<SpanId>> = BTreeMap::new();
    for span in input.spans {
        let Some((trace_raw, _)) = input.tree.raw_key(span.span_id) else {
            continue;
        };
        grouped
            .entry(trace_raw.clone())
            .or_default()
            .push(span.span_id);
    }
    grouped.into_iter().collect()
}

/// 从一根向下贪心走「独占时间最长」的子链。
///
/// 只读 [`TraceTree::children_of`]，因此悬空父下面的节点根本不可达——这正是
/// 期望行为：断链处的时间不能凭空调配进路径。
fn walk(input: &CriticalPathInput<'_>, trace_raw: &str, root: SpanId) -> CriticalPath {
    let mut nodes = vec![root];
    let mut serial_ns = 0u64;
    let mut parallel_branch_count = 0usize;
    let mut async_hops = 0usize;
    let mut timing_is_complete = true;
    let mut current = root;
    while let Some(span) = span_of(input, current) {
        let (elapsed, complete) = elapsed_ns(span);
        if !complete {
            timing_is_complete = false;
        }
        let children = input.tree.children_of(current);
        let mut child_total = 0u64;
        let mut best_child: Option<(u64, SpanId)> = None;
        for &child in children {
            let Some(child_span) = span_of(input, child) else {
                continue;
            };
            let (child_elapsed, _) = elapsed_ns(child_span);
            child_total = child_total.saturating_add(child_elapsed);
            let score = subtree_score(input, child, 0);
            if best_child.as_ref().is_none_or(|(best, _)| score > *best) {
                best_child = Some((score, child));
            }
        }
        if children.len() > 1 {
            parallel_branch_count += children.len() - 1;
        }
        // 独占时间 = 自身墙钟减去已连子节点的墙钟之和（子节点多于自身时按 0 计，
        // 这是数据不自洽的信号，交给 timing_is_complete 与报告侧披露）。
        serial_ns = serial_ns.saturating_add(elapsed.saturating_sub(child_total));
        let Some((_, next)) = best_child else {
            break;
        };
        if let Some(child) = span_of(input, next) {
            let propagation = attribute(child, "jpa.propagation").unwrap_or_default();
            if propagation_is_async(propagation) {
                async_hops += 1;
            }
        }
        nodes.push(next);
        current = next;
    }
    CriticalPath {
        trace_raw: trace_raw.to_string(),
        root_span: root,
        nodes,
        serial_ns,
        parallel_branch_count,
        async_hops,
        truncated: false,
        timing_is_complete,
    }
}

/// 子树评分：用于在并行分支里挑出更可能构成关键路径的那一条。
///
/// 递归带跳数上限，避免畸形数据（父子互指）把遍历变成死循环——与
/// [`crate::tree::MAX_HOPS`] 同一条纪律。
fn subtree_score(input: &CriticalPathInput<'_>, span_id: SpanId, depth: usize) -> u64 {
    if depth >= crate::tree::MAX_HOPS {
        return 0;
    }
    let Some(span) = span_of(input, span_id) else {
        return 0;
    };
    let (elapsed, _) = elapsed_ns(span);
    let best = input
        .tree
        .children_of(span_id)
        .iter()
        .map(|&child| subtree_score(input, child, depth + 1))
        .max()
        .unwrap_or(0);
    elapsed.saturating_add(best)
}

/// 墙钟时长；第二项表示「起止是否齐全」。缺时间按 0 计并置 `false`，不外推。
fn elapsed_ns(span: &Span) -> (u64, bool) {
    let start = span.start_time.normalized_nanos();
    let end = span.end_time.as_ref().and_then(|t| t.normalized_nanos());
    match (start, end) {
        (Some(from), Some(to)) if to >= from => {
            (u64::try_from(to - from).unwrap_or(u64::MAX), true)
        }
        (Some(_), Some(_)) => (0, true),
        _ => (0, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_domain::kernel::TraceId;
    use jpa_domain::trace::{ParentRelation, ParentState, SpanIdentity, SpanKind};
    use jpa_kernel::{ClockDomainId, RawUnit, ResultCompliance, TimeScale, Timestamp};

    fn ns(value: i64) -> Timestamp {
        Timestamp::from_raw(
            value,
            RawUnit::Nanosecond,
            ClockDomainId::host_wall_clock(),
            TimeScale::UnixTime,
        )
    }

    fn span(trace_raw: &str, span_raw: &str, parent_raw: Option<&str>, name: &str) -> Span {
        let mut span = Span::new(SpanId::new(), TraceId::new(), ns(0), SpanKind::Internal);
        span.identity = SpanIdentity::new(trace_raw, span_raw, span.span_id);
        span.span_name = Some(name.to_string());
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

    /// 起止齐全：`(start, end)`。
    fn timed(mut span: Span, from: i64, to: i64) -> Span {
        span.start_time = ns(from);
        span.end_time = Some(ns(to));
        span
    }

    fn build(spans: &[Span], focus: Option<&str>, budget: &PathBudget) -> CriticalPathReport {
        let tree = TraceTree::build(&crate::tree::TreeInput::new(spans));
        CriticalPathReport::build(&CriticalPathInput {
            spans,
            tree: &tree,
            focus,
            budget,
        })
    }

    #[test]
    fn overlapping_spans_produce_no_parent_edge() {
        // 三条后台 Span 与三条请求 Span 全部时间重叠，且分属不同 traceId。
        let spans = vec![
            timed(span("hk", "h1", None, "housekeeping"), 0, 100),
            timed(span("hk", "h2", None, "housekeeping"), 0, 100),
            timed(span("hk", "h3", None, "housekeeping"), 0, 100),
            timed(span("r1", "a1", None, "handle"), 10, 90),
            timed(span("r2", "b1", None, "handle"), 20, 80),
            timed(span("r3", "c1", None, "handle"), 30, 70),
        ];
        let report = build(&spans, Some("housekeeping"), &PathBudget::CONSERVATIVE);
        assert_eq!(report.overlap.pairs, 9);
        assert_eq!(report.overlap.cross_trace, 9);
        assert_eq!(report.overlap.same_trace, 0);
        assert_eq!(report.edges_from_overlap, 0);
        assert!(report.overlap_never_became_an_edge());
        assert!(report.text_is_clean());
    }

    #[test]
    fn the_banned_phrase_check_is_not_vacuous() {
        // 正控：把禁词真写进去，检查必须翻红——否则「全部通过」什么也没证明。
        assert!(text_asserts_overlap_is_a_call(
            "这两条 Span 时间重叠导致调用"
        ));
        assert!(text_asserts_overlap_is_a_call("overlap proves a call"));
        assert!(!text_asserts_overlap_is_a_call(
            "两条 Span 时间重叠 242 组，生成的边 0 条"
        ));
        assert_eq!(PHRASE_BAN.len(), 8);
    }

    #[test]
    fn an_unset_budget_refuses_the_traversal() {
        let spans = vec![timed(span("t1", "a1", None, "handle"), 0, 100)];
        let budget = PathBudget {
            max_path_nodes: 0,
            ..PathBudget::CONSERVATIVE
        };
        let report = build(&spans, Some("housekeeping"), &budget);
        assert!(!report.budget_is_valid);
        assert!(report.paths.is_empty());
        assert!(report.rejection_is_visible());
        assert_eq!(report.partial.completeness, ResultCompliance::Empty);
        assert!(!report.partial.usable);
        assert_eq!(report.pruned_span_count, 1);
    }

    #[test]
    fn an_exhausted_pair_budget_degrades_to_a_declared_partial_result() {
        let spans = vec![
            timed(span("hk", "h1", None, "housekeeping"), 0, 100),
            timed(span("hk", "h2", None, "housekeeping"), 0, 100),
            timed(span("r1", "a1", None, "handle"), 10, 90),
            timed(span("r2", "b1", None, "handle"), 20, 80),
        ];
        let budget = PathBudget {
            max_overlap_pairs: 1,
            ..PathBudget::CONSERVATIVE
        };
        let report = build(&spans, Some("housekeeping"), &budget);
        assert!(report.overlap.truncated);
        assert!(report.is_truncated());
        assert!(report.degradation_is_declared());
        assert_eq!(report.partial.completeness, ResultCompliance::Partial);
        assert!(report.partial.usable);
        assert!(report
            .partial
            .reasons
            .iter()
            .any(|reason| reason.contains("预算上界")));
        // 截断也改变不了「边为 0」——预算耗尽不是造边的理由。
        assert_eq!(report.edges_from_overlap, 0);
    }

    #[test]
    fn a_parallel_branch_is_not_added_to_the_serial_path() {
        // root(100) → 两个子：a(40) 与 b(60)。关键路径只能取 b 那条。
        let spans = vec![
            timed(span("t1", "root", None, "root"), 0, 100),
            timed(span("t1", "a", Some("root"), "a"), 0, 40),
            timed(span("t1", "b", Some("root"), "b"), 0, 60),
        ];
        let report = build(&spans, None, &PathBudget::CONSERVATIVE);
        assert_eq!(report.paths.len(), 1);
        let path = &report.paths[0];
        assert_eq!(path.nodes.len(), 2);
        assert_eq!(path.nodes[1], spans[2].span_id, "必须走较长的那条分支");
        assert_eq!(path.parallel_branch_count, 1);
        assert_eq!(report.branching_traces, 1);
        // 串行 = root 独占(100-100=0) + b 独占(60) = 60，不是 40+60=100。
        assert_eq!(path.serial_ns, 60);
    }

    #[test]
    fn an_async_handoff_is_marked_as_a_time_gap() {
        let mut child = timed(span("t1", "a2", Some("a1"), "task"), 30, 50);
        child
            .span_attributes
            .push(("jpa.propagation".to_string(), "captured".to_string()));
        let spans = vec![timed(span("t1", "a1", None, "submit"), 0, 100), child];
        let report = build(&spans, None, &PathBudget::CONSERVATIVE);
        let path = &report.paths[0];
        assert_eq!(path.async_hops, 1);
        assert_eq!(report.async_hops, 1);
        assert!(path.timing_is_complete);
    }

    #[test]
    fn a_dangling_parent_span_starts_no_path() {
        // a2 声明父 a0，但 a0 不在本批数据里：a2 既不是根也不能被补进树。
        let spans = vec![
            timed(span("t1", "a1", None, "handle"), 0, 10),
            timed(span("t1", "a2", Some("a0"), "orphan"), 0, 10),
        ];
        let tree = TraceTree::build(&crate::tree::TreeInput::new(&spans));
        assert_eq!(tree.dangling_parent_count, 1);
        let report = build(&spans, None, &PathBudget::CONSERVATIVE);
        assert_eq!(report.paths.len(), 1, "只有真根 a1 起一条路径");
        assert_eq!(report.paths[0].nodes.len(), 1);
        assert_eq!(report.unrooted_span_count, 1, "断链 Span 被排除且可数");
        assert_eq!(report.pruned_span_count, 0, "数据缺口不得被计成预算裁剪");
        assert!(report.degradation_is_declared());
        assert!(report
            .partial
            .reasons
            .iter()
            .any(|reason| reason.contains("悬空父 1 条")));
    }

    #[test]
    fn a_missing_end_time_is_reported_instead_of_guessed() {
        let mut open = span("t1", "a1", None, "handle");
        open.start_time = ns(0);
        open.end_time = None;
        let spans = vec![open, timed(span("hk", "h1", None, "housekeeping"), 0, 100)];
        let report = build(&spans, Some("housekeeping"), &PathBudget::CONSERVATIVE);
        assert_eq!(report.overlap.pairs, 0);
        assert_eq!(report.overlap.untimeable_skipped, 1);
        // 没有重叠可报时，护栏不能被「空跑」判绿。
        assert!(!report.overlap_never_became_an_edge());
    }

    #[test]
    fn incomparable_clock_domains_are_never_counted_as_overlap() {
        let mut foreign = span("t1", "a1", None, "handle");
        foreign.start_time = Timestamp::from_raw(
            0,
            RawUnit::Nanosecond,
            ClockDomainId::new("jvm:boot"),
            TimeScale::JvmRelative,
        );
        foreign.end_time = Some(Timestamp::from_raw(
            50,
            RawUnit::Nanosecond,
            ClockDomainId::new("jvm:boot"),
            TimeScale::JvmRelative,
        ));
        let spans = vec![
            foreign,
            timed(span("hk", "h1", None, "housekeeping"), 0, 100),
        ];
        let report = build(&spans, Some("housekeeping"), &PathBudget::CONSERVATIVE);
        assert_eq!(report.overlap.pairs, 0);
        assert_eq!(report.overlap.incomparable_skipped, 1);
    }
}
