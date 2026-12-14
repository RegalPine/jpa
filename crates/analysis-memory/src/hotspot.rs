//! WP-P5-008 内存热点：类直方图 / 大对象 / 大集合 / ClassLoader 保留量。
//!
//! ## 三档 Top-N 与固定堆纪律
//!
//! 与 P4 `analysis-cpu/src/hotspot.rs` 同款：`N ≤ k` 时"固定堆 == 全排序"；`N > k` 时
//! 走小顶堆保留最大 N 项。测试用例**必须**含 N=k 的对照（POC-11 §7.1 已把这条列成
//! P4 教训），否则"Top-N 与全排序差集为空"就只是巧合。
//!
//! ## 口径与 caveat
//!
//! 1. **class histogram 与 `jcmd GC.class_histogram` 对账时**，两者**不包含**支配树的
//!    retained（活体侧只有 shallow）；本模块输出的 `ClassHistogramEntry::shallow_sum`
//!    是可比臂，`retained_sum` 属"扩展列"（P5 裁定 §2 第 ③ 臂的边界）。
//! 2. **不可达对象**仍计入 histogram（P5 计划 §5.1 明写"直方图对账不能漏"），但
//!    `retained_sum` 只累加可达子树。
//! 3. **数组**归入所属类的 histogram 桶（JPA-02-004 §5.3），不另开一档；元素类型差异
//!    在 caller 侧按 [`jpa_domain::memory::ArrayInfo`] 二次拆分。
//! 4. **两列 retained 是两种东西，只有一列可对账**（**D-384**）：`retained_sum` 是逐节点
//!    取支配子树的和，同类节点互相支配时子树嵌套 ⇒ 必然重复计数，**大于**真实保留量；
//!    `retained_by_idom` 将每个节点的 shallow 归给**直接支配者**所属的类，一个节点只归一处，
//!    因此 `Σ 各类 retained_by_idom ≤ 超级根 retained`。要"这个类占了多少堆"用后者。

use std::collections::BinaryHeap;

use jpa_domain::memory::ReferenceStrength;

use crate::dominator::DominatorTree;
use crate::graph::{NodeKindCode, ObjectGraph, ReachabilityPolicy};

/// 类直方图条目（JPA-04-005 §3.1）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassHistogramEntry {
    /// 类紧凑索引（`graph::NodeRecord::class_idx`）；`u32::MAX` = 类未解析。
    pub class_idx: u32,
    /// 实例数（含不可达）
    pub instance_count: u64,
    /// Shallow 合计（含不可达）
    pub shallow_sum: u64,
    /// Retained 合计（仅可达）；不可达对象的 retained 记 0，与支配树同口径。
    ///
    /// **嵌套重复计数**（**D-384**）：同类节点互相支配时 `retained(u) ⊂ retained(v)`，
    /// 两者都落进同一个桶。这一列只能当"该类实例各自支配的子树有多大"的**上界**读，
    /// 不能与 `shallow_sum` 对账，也不能当"该类占了多少堆"。可对账的列是
    /// [`Self::retained_by_idom`]。
    pub retained_sum: u64,
    /// 按**直接支配者所属类**归因的 retained（每个可达节点的 shallow 只计一次）。
    ///
    /// 归因规则：节点 v 的 shallow 记给 `class(idom(v))`；`idom(v) == 0`（被超级根/GC Root
    /// 直接持有、无对象支配）时记给 `class(v)` 本身——否则这部分堆在直方图里无处可去，
    /// 列合计会小于可达堆；不可达节点（`idom == None`）不入本列。
    ///
    /// 因此 **`Σ 各类 retained_by_idom == dom.retained(0)`**（可达堆），这一列无量纲冲突、
    /// 可跨类相加、可与合计对账，泄漏启发式的分子分母都用它（**D-384** / **D-385**）。
    pub retained_by_idom: u64,
}

/// 大对象条目（JPA-04-005 §3.2；单对象 shallow ≥ 阈值）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BigObject {
    /// 节点紧凑下标
    pub idx: u32,
    /// objId 原值
    pub obj_id: u64,
    /// shallow 字节
    pub shallow: u32,
    /// retained 字节
    pub retained: u64,
    /// 节点类别（数组 / 实例 / …）
    pub kind: NodeKindCode,
}

/// ClassLoader 保留量条目（JPA-04-005 §3.4；`ClassLoaderObject` 节点为入口）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClassLoaderRetained {
    /// ClassLoader 节点下标
    pub idx: u32,
    /// objId 原值
    pub obj_id: u64,
    /// 该 ClassLoader 自身的 `class_idx`（节点归因类）；`u32::MAX` = 未解析。
    /// 类名对照表在应用层，本层只带索引不带名字。
    pub loader_class_idx: u32,
    /// 该 ClassLoader 支配的 retained 总量
    pub retained: u64,
    /// 该 ClassLoader 支配的 ClassObject 数量（"这个 loader 加载了多少类"）
    pub loaded_classes: u64,
}

/// 大集合条目（JPA-04-005 §3.3；数组或 `java.util.*` 系实例，`size` 通过 shallow 近似）。
///
/// 真正意义的 size（元素数）需要读 array length 或 map size，属 data-access 层的能力；
/// 本层只用 shallow 阈值近似，调用方拿到候选后自行核实。**不得**把它当成"集合大小"
/// 直接输出——这是 P4 学到的教训（口径越界即假绿）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BigCollectionCandidate {
    /// 节点下标
    pub idx: u32,
    /// objId 原值
    pub obj_id: u64,
    /// shallow 字节
    pub shallow: u32,
    /// retained 字节
    pub retained: u64,
    /// 节点类别
    pub kind: NodeKindCode,
}

/// 类直方图：按 `class_idx` 分桶聚合，`retained_sum` 走支配树。
///
/// 排序：`(retained_sum desc, shallow_sum desc, class_idx asc)`，保证跨轮可复现；
/// 相同前两列时按 class_idx 打破平局。
#[must_use]
pub fn class_histogram(graph: &ObjectGraph, dom: &DominatorTree) -> Vec<ClassHistogramEntry> {
    use std::collections::HashMap;
    let mut buckets: HashMap<u32, ClassHistogramEntry> = HashMap::new();
    // 第二张表：按直接支配者的类归因（**D-384** 的可对账列）。与第一张表的键空间相同，
    // 因为能支配别人的节点自己必属某个类，但**填充顺序无关**——归因看的是支配者。
    let mut idom_shallow: HashMap<u32, u64> = HashMap::new();
    for idx in 0..graph.node_count() {
        let node = match graph.node(idx) {
            Some(n) => n,
            None => continue,
        };
        if idx == 0 {
            continue; // 跳过超级根
        }
        let e = buckets
            .entry(node.class_idx)
            .or_insert(ClassHistogramEntry {
                class_idx: node.class_idx,
                instance_count: 0,
                shallow_sum: 0,
                retained_sum: 0,
                retained_by_idom: 0,
            });
        e.instance_count += 1;
        e.shallow_sum += u64::from(node.shallow);
        // 支配树对不可达节点返回 idom=None（那些节点 retained 记 0）。
        //
        // 注意这里**不能**声称两列可对账：`dom.retained(idx)` 是 idx 的整棵支配子树，
        // 同类节点嵌套时逐节点求和必然重复计数（真实样本实测 4.1 倍，**D-384**）。
        // 保留这一列是因为它回答另一个问题——"这类里最大的单个实例各自值多少"的上界。
        if dom.idom(idx).is_some() {
            e.retained_sum += dom.retained(idx);
        }
        if let Some(owner) = dom
            .idom(idx)
            .filter(|&d| d != 0)
            .and_then(|d| graph.node(d))
        {
            *idom_shallow.entry(owner.class_idx).or_insert(0) += u64::from(node.shallow);
        } else if dom.idom(idx).is_some_and(|d| d == 0) {
            // 超级根的直接子节点 = 被 GC Root 直接持有、没有任何对象支配它。
            // 这部分字节归**它自身所属类**：归到别处（或不归）都会让本列合计小于
            // 可达堆，从而失去「可与 `dom.retained(0)` 对账」这个存在理由（**D-384**）。
            *idom_shallow.entry(node.class_idx).or_insert(0) += u64::from(node.shallow);
        }
        // `idom == None` 的节点（不可达）**不进本列**：它们不在可达堆里，计入会让
        // 列合计超过 `dom.retained(0)`，对账等式反过来被破坏。
    }
    for e in buckets.values_mut() {
        e.retained_by_idom = idom_shallow.remove(&e.class_idx).unwrap_or(0);
    }
    let mut out: Vec<ClassHistogramEntry> = buckets.into_values().collect();
    out.sort_by(|a, b| {
        b.retained_sum
            .cmp(&a.retained_sum)
            .then_with(|| b.shallow_sum.cmp(&a.shallow_sum))
            .then_with(|| a.class_idx.cmp(&b.class_idx))
    });
    out
}

/// 同一批桶换一根排序键取 **shallow 口径**的 Top-N（小对象风暴出口）。
///
/// [`class_histogram`] 的契约键是 `retained_sum desc`，它回答「谁压着一大块」；
/// 而几百万个 `Integer` / `int[]` 各自 retained 很小、在 retained 榜上根本不出头，
/// 它们恰恰是浅堆的第一消费者。两榜必须同时出——否则「Top-N 里没有这个类」
/// 会被读成「这个类没问题」（与本层「空表不等于干净」那条纪律同源）。
///
/// 入参必须是 [`class_histogram`] 的**全量桶**而不是它的截断窗口：本函数只重排
/// 切片、不再走一次节点遍历，送进来的桶假设不够宽就会漏掉浅堆第一名。
#[must_use]
pub fn top_by_shallow(entries: &[ClassHistogramEntry], top: usize) -> Vec<&ClassHistogramEntry> {
    let mut picked: Vec<&ClassHistogramEntry> = entries.iter().collect();
    picked.sort_by(|a, b| {
        b.shallow_sum
            .cmp(&a.shallow_sum)
            .then_with(|| b.instance_count.cmp(&a.instance_count))
            .then_with(|| a.class_idx.cmp(&b.class_idx))
    });
    picked.truncate(top);
    picked
}

/// Top-N 类直方图（按 retained 排序）。
/// `N ≤ histogram 长度` 时用固定堆（O(M log N)）；`N > histogram 长度` 时退化为全排序。
/// 与 P4 `analysis-cpu::hotspot::top_n` 同款"Top-N == 全排序前 N"的等价性证明留给
/// `tests/hotspot.rs`。
///
/// 胜出项从**已算好的那一份** histogram 里取，不再按 class_idx 回查——回查要重跑整张
/// 直方图（O(节点数) × N 次）。真实样本上类档只有 2 个时看不出问题，类维度修好（**D-386**）
/// 之后类档上万，回查等于把直方图重算几万遍。
#[must_use]
pub fn top_classes(graph: &ObjectGraph, dom: &DominatorTree, n: usize) -> Vec<ClassHistogramEntry> {
    let all = class_histogram(graph, dom);
    if n >= all.len() {
        return all;
    }
    // 最小堆保留最大 n 项：ord 反向让"更小者先出"
    let mut heap: BinaryHeap<std::cmp::Reverse<TopKey>> = BinaryHeap::with_capacity(n);
    let mut by_idx: std::collections::HashMap<u32, ClassHistogramEntry> =
        std::collections::HashMap::with_capacity(all.len());
    for entry in all {
        let key = TopKey {
            retained_sum: entry.retained_sum,
            shallow_sum: entry.shallow_sum,
            class_idx: entry.class_idx,
        };
        if heap.len() < n {
            heap.push(std::cmp::Reverse(key));
        } else if let Some(std::cmp::Reverse(smallest)) = heap.peek() {
            if key.is_greater_than(smallest) {
                heap.pop();
                heap.push(std::cmp::Reverse(key));
            }
        }
        by_idx.insert(entry.class_idx, entry);
    }
    // 堆内是"胜出项"，但顺序反了（Reverse 使顶端是 n 者中最小），最后统一 sort。
    let mut winners: Vec<ClassHistogramEntry> = heap
        .into_iter()
        .filter_map(|std::cmp::Reverse(k)| by_idx.remove(&k.class_idx))
        .collect();
    winners.sort_by(|a, b| {
        b.retained_sum
            .cmp(&a.retained_sum)
            .then_with(|| b.shallow_sum.cmp(&a.shallow_sum))
            .then_with(|| a.class_idx.cmp(&b.class_idx))
    });
    winners
}

/// 固定堆的比较键（与 `top_classes` 排序键一致）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TopKey {
    retained_sum: u64,
    shallow_sum: u64,
    class_idx: u32,
}

impl TopKey {
    /// "self 是否排在 other 之前"——与排序键一致，只是返回 bool 给 heap.peek() 比较用。
    fn is_greater_than(&self, other: &Self) -> bool {
        self.retained_sum > other.retained_sum
            || (self.retained_sum == other.retained_sum
                && (self.shallow_sum > other.shallow_sum
                    || (self.shallow_sum == other.shallow_sum && self.class_idx < other.class_idx)))
    }
}

impl std::cmp::Ord for TopKey {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // "更小者" = 排到 Top-N 之外的候选。因此顶端（Reverse 之后）应是最弱项。
        self.retained_sum
            .cmp(&other.retained_sum)
            .then_with(|| self.shallow_sum.cmp(&other.shallow_sum))
            .then_with(|| other.class_idx.cmp(&self.class_idx))
    }
}

impl std::cmp::PartialOrd for TopKey {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// 大对象：`shallow >= threshold_bytes` 的节点，按 shallow 降序。
#[must_use]
pub fn big_objects(
    graph: &ObjectGraph,
    dom: &DominatorTree,
    threshold_bytes: u32,
) -> Vec<BigObject> {
    let mut out: Vec<BigObject> = (0..graph.node_count())
        .filter(|&i| i != 0)
        .filter_map(|i| {
            let n = graph.node(i)?;
            if n.shallow >= threshold_bytes {
                Some(BigObject {
                    idx: i,
                    obj_id: n.obj_id,
                    shallow: n.shallow,
                    retained: dom.retained(i),
                    kind: n.kind,
                })
            } else {
                None
            }
        })
        .collect();
    out.sort_by(|a, b| {
        b.shallow
            .cmp(&a.shallow)
            .then_with(|| b.retained.cmp(&a.retained))
            .then_with(|| a.idx.cmp(&b.idx))
    });
    out
}

/// 大集合候选：数组类节点，按 shallow 降序。
///
/// **候选而非结论**——真正的"集合大小"要读 `ArrayInfo.length` 或 map.size()，属
/// data-access 层；本函数只按 shallow 阈值粗筛，调用方拿到 idx 后再核实。
#[must_use]
pub fn big_collection_candidates(
    graph: &ObjectGraph,
    dom: &DominatorTree,
    threshold_bytes: u32,
) -> Vec<BigCollectionCandidate> {
    let mut out: Vec<BigCollectionCandidate> = (0..graph.node_count())
        .filter(|&i| i != 0)
        .filter_map(|i| {
            let n = graph.node(i)?;
            if n.kind == NodeKindCode::Array && n.shallow >= threshold_bytes {
                Some(BigCollectionCandidate {
                    idx: i,
                    obj_id: n.obj_id,
                    shallow: n.shallow,
                    retained: dom.retained(i),
                    kind: n.kind,
                })
            } else {
                None
            }
        })
        .collect();
    out.sort_by(|a, b| {
        b.shallow
            .cmp(&a.shallow)
            .then_with(|| b.retained.cmp(&a.retained))
            .then_with(|| a.idx.cmp(&b.idx))
    });
    out
}

/// ClassLoader 保留量：`NodeKindCode::ClassLoaderObject` 节点的 retained + 其支配的
/// ClassObject 数（JPA-04-005 §3.4）。
///
/// **一趟 O(n) 自底向上累加**（**D-394**）：旧实现对每个 loader 各调一次
/// `dom.dominated_set(i)`，而 `dominated_set` 每次都要重建 children 表（O(n)），
/// 真实堆上就是 `loader 数 × 20M`。改为按 [`DominatorTree::dfs_order`] 逆序把
/// `class_count` 从子累加到父，代价与 loader 数量无关。
///
/// 不可达节点不在 dfs 序列里，其 `class_count` 恒为 0，与支配树「不可达不进树」同口径。
#[must_use]
pub fn classloader_retained(
    graph: &ObjectGraph,
    dom: &DominatorTree,
    policy: ReachabilityPolicy,
) -> Vec<ClassLoaderRetained> {
    let _ = policy; // 保留位：将来若按 policy 拆 ClassLoader 视图（弱引用不计）
    let node_count = graph.node_count();
    // class_count[v] = v 的支配子树（含自身）里的 ClassObject 个数
    let mut class_count = vec![0u64; node_count as usize];
    for &v in dom.dfs_order().iter().rev() {
        if graph
            .node(v)
            .is_some_and(|n| n.kind == NodeKindCode::ClassObject)
        {
            class_count[v as usize] += 1;
        }
        // 超级根 idom 自指，跳过；其余支配者必在 dfs 序列更靠前的位置
        if let Some(p) = dom.idom(v) {
            if p != v {
                let child = class_count[v as usize];
                class_count[p as usize] = class_count[p as usize].saturating_add(child);
            }
        }
    }
    let mut out: Vec<ClassLoaderRetained> = (0..node_count)
        .filter(|&i| i != 0)
        .filter_map(|i| {
            let n = graph.node(i)?;
            if n.kind != NodeKindCode::ClassLoaderObject {
                return None;
            }
            Some(ClassLoaderRetained {
                idx: i,
                obj_id: n.obj_id,
                loader_class_idx: n.class_idx,
                retained: dom.retained(i),
                loaded_classes: class_count.get(i as usize).copied().unwrap_or(0),
            })
        })
        .collect();
    out.sort_by(|a, b| b.retained.cmp(&a.retained).then_with(|| a.idx.cmp(&b.idx)));
    out
}

/// 引用强度分布：与 `graph.strength_counts` 对齐的一元函数，便于报告侧统一入口。
#[must_use]
pub const fn strength_distribution(graph: &ObjectGraph) -> (u64, u64, u64, u64, u64, u64, u64) {
    let sc = graph.strength_counts;
    (
        sc.strong,
        sc.soft,
        sc.weak,
        sc.phantom,
        sc.internal,
        sc.conditional,
        sc.unknown,
    )
}

/// 兼容 API：给 caller 一个把 [`ReferenceStrength`] 转字符串的出口（供报告打印）。
#[must_use]
pub const fn strength_label(s: ReferenceStrength) -> &'static str {
    match s {
        ReferenceStrength::Strong => "Strong",
        ReferenceStrength::Soft => "Soft",
        ReferenceStrength::Weak => "Weak",
        ReferenceStrength::Phantom => "Phantom",
        ReferenceStrength::Internal => "Internal",
        ReferenceStrength::Conditional => "Conditional",
        ReferenceStrength::Unknown => "Unknown",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dominator;
    use crate::graph::build_compact;

    fn inst(id: u64, shallow: u32, class: u32) -> (u64, u32, NodeKindCode, u32) {
        (id, shallow, NodeKindCode::Instance, class)
    }

    fn arr(id: u64, shallow: u32, class: u32) -> (u64, u32, NodeKindCode, u32) {
        (id, shallow, NodeKindCode::Array, class)
    }

    fn cls_loader(id: u64, shallow: u32) -> (u64, u32, NodeKindCode, u32) {
        (id, shallow, NodeKindCode::ClassLoaderObject, u32::MAX)
    }

    fn class_obj(id: u64, shallow: u32, class: u32) -> (u64, u32, NodeKindCode, u32) {
        (id, shallow, NodeKindCode::ClassObject, class)
    }

    fn strong(src: u64, dst: u64) -> (u64, u64, ReferenceStrength) {
        (src, dst, ReferenceStrength::Strong)
    }

    fn jf(id: u64) -> (u64, jpa_domain::memory::GcRootKind) {
        (id, jpa_domain::memory::GcRootKind::JavaFrame)
    }

    #[test]
    fn histogram_groups_by_class_idx() {
        let g = build_compact(
            &[inst(1, 10, 100), inst(2, 20, 100), inst(3, 30, 200)],
            &[strong(1, 2), strong(1, 3)],
            &[jf(1)],
            ReachabilityPolicy::StrongOnly,
        );
        let dt = dominator::build(&g, ReachabilityPolicy::StrongOnly);
        let hist = class_histogram(&g, &dt);
        assert_eq!(hist.len(), 2);
        // class 100 有 2 个实例（1, 2），shallow 30；class 200 有 1 个（3），shallow 30
        let c100 = hist.iter().find(|e| e.class_idx == 100).unwrap();
        assert_eq!(c100.instance_count, 2);
        assert_eq!(c100.shallow_sum, 30);
        let c200 = hist.iter().find(|e| e.class_idx == 200).unwrap();
        assert_eq!(c200.instance_count, 1);
        assert_eq!(c200.shallow_sum, 30);
    }

    #[test]
    fn by_idom_column_reconciles_with_the_reachable_heap() {
        // **D-384** 的全部价值就在这条等式上：`retained_by_idom` 每个可达节点只计一次，
        // 因此列合计必须**正好等于**可达堆 `dom.retained(0)`；`retained_sum` 做不到，
        // 它在同类节点互相支配时把子树重复相加（本夹具 110 vs 60）。
        let g = build_compact(
            &[inst(1, 10, 100), inst(2, 20, 100), inst(3, 30, 200)],
            &[strong(1, 2), strong(1, 3)],
            &[jf(1)],
            ReachabilityPolicy::StrongOnly,
        );
        let dt = dominator::build(&g, ReachabilityPolicy::StrongOnly);
        let hist = class_histogram(&g, &dt);
        let by_idom: u64 = hist.iter().map(|e| e.retained_by_idom).sum();
        assert_eq!(by_idom, dt.retained(0), "可对账列的合计必须等于可达堆");
        assert_eq!(by_idom, 60, "10 + 20 + 30 全部可达");
        let sum: u64 = hist.iter().map(|e| e.retained_sum).sum();
        assert!(
            sum > by_idom,
            "夹具要能区分两列，否则本用例断不到 D-384：retained_sum={sum}"
        );
        // 节点 2 / 3 的直接支配者是节点 1（class 100）⇒ 60 字节全归 class 100，
        // class 200 自己没有被支配者，by-idom 必须是 0 而不是它的 shallow 30。
        assert_eq!(
            hist.iter()
                .find(|e| e.class_idx == 100)
                .unwrap()
                .retained_by_idom,
            60
        );
        assert_eq!(
            hist.iter()
                .find(|e| e.class_idx == 200)
                .unwrap()
                .retained_by_idom,
            0
        );

        // 扁平图：全部节点由 GC Root 直接持有（`idom == 0`）。这部分字节若不归入自身类，
        // 列合计会小于可达堆——`leak::scan_h2` 也正是在这种图上命中。
        let flat = build_compact(
            &[inst(1, 100, 42), inst(2, 100, 42)],
            &[],
            &[jf(1), jf(2)],
            ReachabilityPolicy::StrongOnly,
        );
        let fdt = dominator::build(&flat, ReachabilityPolicy::StrongOnly);
        let fh = class_histogram(&flat, &fdt);
        assert_eq!(
            fh.iter().map(|e| e.retained_by_idom).sum::<u64>(),
            fdt.retained(0),
            "GC Root 直接持有的字节也要有归属"
        );
    }

    #[test]
    fn top_classes_matches_full_sort_when_n_ge_len() {
        // P4 教训：N == 全长的 Top-N 必须严格等于全排序；否则固定堆的边界写反。
        let g = build_compact(
            &[
                inst(1, 10, 100),
                inst(2, 20, 100),
                inst(3, 30, 200),
                inst(4, 40, 300),
            ],
            &[strong(1, 2), strong(1, 3), strong(1, 4)],
            &[jf(1)],
            ReachabilityPolicy::StrongOnly,
        );
        let dt = dominator::build(&g, ReachabilityPolicy::StrongOnly);
        let all = class_histogram(&g, &dt);
        let top = top_classes(&g, &dt, all.len());
        assert_eq!(top, all);
    }

    #[test]
    fn big_objects_respects_threshold_inclusive() {
        let g = build_compact(
            &[inst(1, 100, 0), inst(2, 200, 0), inst(3, 50, 0)],
            &[],
            &[jf(1), jf(2), jf(3)],
            ReachabilityPolicy::StrongOnly,
        );
        let dt = dominator::build(&g, ReachabilityPolicy::StrongOnly);
        let big = big_objects(&g, &dt, 100);
        assert_eq!(big.len(), 2);
        // 降序：shallow=200 先
        assert_eq!(big[0].shallow, 200);
        assert_eq!(big[1].shallow, 100);
    }

    #[test]
    fn big_collections_only_arrays() {
        let g = build_compact(
            &[arr(1, 1000, 0), inst(2, 2000, 0), arr(3, 500, 0)],
            &[],
            &[jf(1), jf(2), jf(3)],
            ReachabilityPolicy::StrongOnly,
        );
        let dt = dominator::build(&g, ReachabilityPolicy::StrongOnly);
        let big = big_collection_candidates(&g, &dt, 100);
        assert_eq!(big.len(), 2);
        assert!(big.iter().all(|b| b.kind == NodeKindCode::Array));
        assert_eq!(big[0].shallow, 1000); // 降序
    }

    #[test]
    fn classloader_counts_dominated_class_objects() {
        // loader 支配 2 个 ClassObject + 1 个 inst
        let g = build_compact(
            &[
                cls_loader(1, 100),
                class_obj(2, 10, 500),
                class_obj(3, 20, 501),
                inst(4, 40, 500),
            ],
            &[strong(1, 2), strong(1, 3), strong(2, 4)],
            &[jf(1)],
            ReachabilityPolicy::StrongOnly,
        );
        let dt = dominator::build(&g, ReachabilityPolicy::StrongOnly);
        let cls = classloader_retained(&g, &dt, ReachabilityPolicy::StrongOnly);
        assert_eq!(cls.len(), 1);
        assert_eq!(cls[0].obj_id, 1);
        assert_eq!(cls[0].loaded_classes, 2);
        assert_eq!(cls[0].retained, 170);
    }

    #[test]
    fn classloader_counts_accumulate_through_nested_loaders() {
        // **D-394**：一趟自底向上累加必须穿多层——外层 loader 的 loaded_classes
        // 要把内层 loader 支配的 ClassObject 也算进去。
        let g = build_compact(
            &[
                cls_loader(1, 100),
                cls_loader(2, 50),
                class_obj(3, 10, 500),
                class_obj(4, 20, 501),
            ],
            &[strong(1, 2), strong(2, 3), strong(2, 4)],
            &[jf(1)],
            ReachabilityPolicy::StrongOnly,
        );
        let dt = dominator::build(&g, ReachabilityPolicy::StrongOnly);
        let cls = classloader_retained(&g, &dt, ReachabilityPolicy::StrongOnly);
        assert_eq!(cls.len(), 2);
        // 按 retained 降序：外层 loader（100+50+10+20）在前
        assert_eq!(cls[0].obj_id, 1);
        assert_eq!(cls[0].loaded_classes, 2);
        assert_eq!(cls[0].retained, 180);
        assert_eq!(cls[1].obj_id, 2);
        assert_eq!(cls[1].loaded_classes, 2);
        assert_eq!(cls[1].retained, 80);
    }

    #[test]
    fn strength_label_covers_all_seven_variants() {
        for s in ReferenceStrength::ALL {
            let l = strength_label(s);
            assert!(!l.is_empty(), "{s:?} 应有非空标签");
        }
    }
}
