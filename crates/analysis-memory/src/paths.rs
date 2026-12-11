//! WP-P5-006 对象 → GC Root 引用路径（JPA-04-005 §2.6 Reference Path、§2.7 Retaining Object）。
//!
//! ## 三形态与选型
//!
//! 1. [`nearest_path`]：给定目标节点，返回**一条**最短路径。BFS 从超级根（idx=0）
//!    出发，第一次到达即最短（跨轮可复现的 tie-breaking 见下）。
//! 2. [`all_paths`]：给定目标节点，返回**全部**简单路径，上限 [`AllPathsOptions::max_paths`]
//!    与 [`AllPathsOptions::max_hops`]。DFS + `in_path` 集合避免环；到上限即
//!    截断并把 [`TruncationReason`] 一并返回，绝不静默。
//! 3. [`to_root_group_paths`]：按 [`GcRootKind`] 十五档分组，每组给一条最短——
//!    对应 JPA-04-005 §2.6「引用路径必须能按 Root 类型呈现」。
//!
//! ## 三条硬约束
//!
//! 1. **环不得无限遍历**（JPA-04-005 §2.6、P5 计划 Stage 4 交付要点）。BFS 用
//!    `visited` 集合、DFS 用 `in_path` 栈集合；命中即跳过该分支并计数到
//!    [`PathsStats::cycles_skipped`]。
//! 2. **多解歧义必须显式声明**（JPA-04-005 §2.6、P5 裁定 §5 证据驱动）。
//!    `nearest_path` 返回的路径可能不唯一——若同一 BFS 层多个前驱均能给出最短，
//!    本函数按邻居 `(idx, strength)` 升序取第一条；调用方需要全部候选时**必须**
//!    改调 `all_paths`。返回值 [``NearestVerdict``] 里同时携带
//!    `alternate_shortest` 计数，供上层标注"最短路径不唯一"。
//! 3. **排除引用链**（JPA-04-005 §2.7 Retaining Object、P5 计划 Stage 4 交付要点）。
//!    `excluded_edges` 是一组 `(src_idx, dst_idx)`；遍历时命中即跳过并计数。
//!    用于「假设切断 X→Y 后目标是否仍可达」一类的假设分析。
//!
//! ## 可复现排序
//!
//! 邻居迭代顺序 = CSR 出边顺序（已在 `graph::build` 按 `(src, dst_obj_key, strength_rank)`
//! 升序排好）。BFS 队列的入队顺序 = 邻居顺序 = 可复现；DFS 递归顺序同理。
//! 因此同一份输入图 + 同一 target，跨轮输出必然字节相同。

use std::collections::{HashMap, HashSet, VecDeque};

use jpa_domain::memory::{GcRootKind, ReferenceStrength};

use crate::graph::{ObjectGraph, ReachabilityPolicy};

/// 一条路径上的一跳。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PathHop {
    /// 节点紧凑索引（`0` = 虚拟超级根，仅出现在首跳的 `from`）
    pub from_idx: u32,
    /// 目标节点紧凑索引
    pub to_idx: u32,
    /// 目标节点的 objId（`graph::NodeRecord::obj_id`），仅用于展示
    pub to_obj_id: u64,
    /// 本跳引用强度（从 super→root 首跳固定 [`ReferenceStrength::Strong`]）
    pub strength: ReferenceStrength,
    /// 本跳起点若是超级根的直接子节点，则为对应 [`GcRootKind`]；否则 `None`
    pub root_kind: Option<GcRootKind>,
}

/// 一条完整的引用路径（超级根 → 目标节点）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferencePath {
    /// 从 super 到 target 依次经过的每一跳；`hops[0].from_idx == 0`。
    pub hops: Vec<PathHop>,
    /// 终点节点紧凑索引（== `hops.last().to_idx`，冗余字段方便断言）
    pub target_idx: u32,
    /// 路径长度（跳数 = `hops.len()`）
    pub length: u32,
    /// 终止原因
    pub terminated: PathTermination,
}

/// 路径终止原因（P5 裁定 §5：结论必须能说明它为什么停）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathTermination {
    /// 抵达目标节点
    ReachedTarget,
    /// 目标不可达（在给定 policy 与 excluded 下 BFS/DFS 完整探索仍未命中）
    Unreachable,
    /// 达到 `max_hops` 上限（仅 `all_paths` 使用）
    HopsLimit,
    /// 达到 `max_paths` 上限（仅 `all_paths` 使用）
    PathsLimit,
}

/// `all_paths` 的截断理由（可能同时命中两档，取最"更紧"的那一档）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TruncationReason {
    /// 未截断，全部返回
    None,
    /// 命中 `max_paths` 上限
    MaxPaths,
    /// 命中 `max_hops` 上限
    MaxHops,
    /// 两档都命中
    Both,
}

/// `all_paths` 累积统计（供调用方决定是否要把结论标为"部分答案"）。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PathsStats {
    /// 环上跳过的次数（DFS 遇到 in_path 中的节点）
    pub cycles_skipped: u64,
    /// 因 excluded_edges 剪掉的分支数
    pub excluded_hits: u64,
    /// 已发现的完整路径数
    pub paths_found: u64,
    /// 已按 policy 过滤掉的边数（在 `graph.outgoing` 层已剔除，此处仅统计显式拒绝）
    pub policy_rejections: u64,
}

/// `all_paths` 的入参：环上界 + 路径上界。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AllPathsOptions {
    /// 单条路径最大跳数；`0` = 不限制（仍受环保护）
    pub max_hops: u32,
    /// 最多返回几条路径；`0` 视为非法并返回空
    pub max_paths: u32,
}

impl AllPathsOptions {
    /// 常用档位：**最多 100 条**路径、**最多 32 跳**（POC-09 的支配树深度实测远小于此）。
    /// 常量挑这两个数不是因为它们正确，而是 POC-09 §12 第 3 条明确"环深度未穷举"
    /// 时给出的可回归上限。调用方可覆盖，本函数只是给一个不至于失明的默认。
    pub const DEFAULT: AllPathsOptions = AllPathsOptions {
        max_hops: 32,
        max_paths: 100,
    };
}

/// `nearest_path` 的返回：路径本身 + 同层候选数（多解歧义显式声明）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NearestVerdict {
    /// 最短路径；`target` 不可达时为 `None`
    pub path: Option<ReferencePath>,
    /// 同层（跳数相同）的其他候选前驱数——**不含已选定的这一条**。
    /// 大于 0 时上层结论必须标注"最短路径不唯一"。
    pub alternate_shortest: u32,
    /// 因 excluded_edges 剪掉的分支数
    pub excluded_hits: u64,
    /// 因环跳过的次数（`visited` 命中）
    pub cycles_skipped: u64,
}

/// 排除链：一组 `(src_idx, dst_idx)` 对；遍历时若命中则跳过该边。
///
/// 不用 `edge_key` 是因为 CSR 层不保留原 objKey 级 edge 身份；用 `(src,dst)` 对
/// 也满足 JPA-04-005 §2.7 的语义（"切断 X→Y 引用链"是节点级假设）。
/// **同一对多档强度**的边视为同一条：排除即全排除。
pub type ExcludedEdges = HashSet<(u32, u32)>;

/// 单条最短路径查询（BFS 从 super=0 出发到 `target_idx`）。
///
/// 返回 [`NearestVerdict`]；`path=None` 时 `target` 在给定 policy 下不可达。
/// `alternate_shortest > 0` 时上层结论必须写明"最短路径不唯一"——这是 P5 计划
/// Stage 4 交付要点的硬性要求。
#[must_use]
pub fn nearest_path(
    graph: &ObjectGraph,
    target_idx: u32,
    policy: ReachabilityPolicy,
    excluded: &ExcludedEdges,
) -> NearestVerdict {
    let super_idx = 0u32;
    if target_idx == super_idx {
        // 目标即超级根：0 跳路径，`hops=[]`
        return NearestVerdict {
            path: Some(ReferencePath {
                hops: Vec::new(),
                target_idx: super_idx,
                length: 0,
                terminated: PathTermination::ReachedTarget,
            }),
            alternate_shortest: 0,
            excluded_hits: 0,
            cycles_skipped: 0,
        };
    }
    let mut visited: HashSet<u32> = HashSet::new();
    let mut parent: HashMap<u32, PathHop> = HashMap::new();
    let mut queue: VecDeque<(u32, u32)> = VecDeque::new(); // (idx, depth)
    visited.insert(super_idx);
    queue.push_back((super_idx, 0));
    let mut found_depth: Option<u32> = None;
    let mut alternate: u32 = 0;
    let mut excluded_hits: u64 = 0;
    let mut cycles_skipped: u64 = 0;
    while let Some((idx, depth)) = queue.pop_front() {
        if let Some(d) = found_depth {
            // 已找到目标——继续扫本层以统计 alternate_shortest，超过即停止
            if depth > d {
                break;
            }
        }
        for (nxt, strength) in graph.outgoing(idx, policy) {
            let pair = (idx, nxt);
            if excluded.contains(&pair) {
                excluded_hits += 1;
                continue;
            }
            if visited.contains(&nxt) {
                cycles_skipped += 1;
                continue;
            }
            let next_depth = depth + 1;
            if nxt == target_idx && (found_depth.is_none() || found_depth == Some(next_depth)) {
                // 记录首个 parent；同层后续到达计 alternate
                if found_depth.is_none() {
                    found_depth = Some(next_depth);
                    parent.insert(
                        nxt,
                        PathHop {
                            from_idx: idx,
                            to_idx: nxt,
                            to_obj_id: graph.node(nxt).map_or(0, |n| n.obj_id),
                            strength,
                            root_kind: if idx == super_idx {
                                graph.root_kind(nxt)
                            } else {
                                None
                            },
                        },
                    );
                } else {
                    alternate += 1;
                }
                // 不入队（目标即终点）
                continue;
            }
            // 未找到或深度超出——若已找到但当前层仍 = found_depth，仍不入队（不扩边）
            if let Some(d) = found_depth {
                if next_depth > d {
                    continue;
                }
            }
            visited.insert(nxt);
            parent.insert(
                nxt,
                PathHop {
                    from_idx: idx,
                    to_idx: nxt,
                    to_obj_id: graph.node(nxt).map_or(0, |n| n.obj_id),
                    strength,
                    root_kind: if idx == super_idx {
                        graph.root_kind(nxt)
                    } else {
                        None
                    },
                },
            );
            queue.push_back((nxt, next_depth));
        }
    }
    match found_depth {
        Some(d) => {
            let hops = reconstruct(graph, &parent, target_idx, d);
            NearestVerdict {
                path: Some(ReferencePath {
                    hops,
                    target_idx,
                    length: d,
                    terminated: PathTermination::ReachedTarget,
                }),
                alternate_shortest: alternate,
                excluded_hits,
                cycles_skipped,
            }
        }
        None => NearestVerdict {
            path: Some(ReferencePath {
                hops: Vec::new(),
                target_idx,
                length: 0,
                terminated: PathTermination::Unreachable,
            }),
            alternate_shortest: 0,
            excluded_hits,
            cycles_skipped,
        },
    }
}

fn reconstruct(
    graph: &ObjectGraph,
    parent: &HashMap<u32, PathHop>,
    target: u32,
    depth: u32,
) -> Vec<PathHop> {
    let mut out = vec![
        PathHop {
            from_idx: 0,
            to_idx: 0,
            to_obj_id: 0,
            strength: ReferenceStrength::Strong,
            root_kind: None,
        };
        depth as usize
    ];
    let mut cur = target;
    let mut i = depth as usize;
    while i > 0 {
        let hop = parent.get(&cur).copied();
        let Some(hop) = hop else { break };
        i -= 1;
        out[i] = hop;
        cur = hop.from_idx;
    }
    // 校验：hops[0].from_idx 必须为 0（超级根）
    debug_assert!(
        out.first().is_none_or(|h| h.from_idx == 0),
        "path must originate at super root idx=0"
    );
    let _ = graph;
    out
}

/// 全部简单路径查询（DFS 从 super=0 出发到 `target_idx`）。
///
/// 上限见 [`AllPathsOptions`]；命中任一上限即截断并返回 [`TruncationReason`]。
/// 结果按 DFS 探索顺序（邻居 CSR 顺序 = `(dst_obj_key, strength_rank)` 升序）
/// 排列，跨轮可复现。
#[must_use]
pub fn all_paths(
    graph: &ObjectGraph,
    target_idx: u32,
    policy: ReachabilityPolicy,
    excluded: &ExcludedEdges,
    opts: AllPathsOptions,
) -> (Vec<ReferencePath>, TruncationReason, PathsStats) {
    let super_idx = 0u32;
    let mut paths: Vec<ReferencePath> = Vec::new();
    let mut stats = PathsStats::default();
    let mut hit_max_paths = false;
    let mut hit_max_hops = false;
    if opts.max_paths == 0 {
        return (paths, TruncationReason::MaxPaths, stats);
    }
    let mut in_path: HashSet<u32> = HashSet::new();
    let mut stack: Vec<PathHop> = Vec::new();
    in_path.insert(super_idx);
    dfs(
        graph,
        super_idx,
        target_idx,
        policy,
        excluded,
        opts,
        &mut in_path,
        &mut stack,
        &mut paths,
        &mut stats,
        &mut hit_max_paths,
        &mut hit_max_hops,
    );
    let reason = match (hit_max_paths, hit_max_hops) {
        (true, true) => TruncationReason::Both,
        (true, false) => TruncationReason::MaxPaths,
        (false, true) => TruncationReason::MaxHops,
        (false, false) => TruncationReason::None,
    };
    (paths, reason, stats)
}

#[allow(clippy::too_many_arguments)]
fn dfs(
    graph: &ObjectGraph,
    current: u32,
    target: u32,
    policy: ReachabilityPolicy,
    excluded: &ExcludedEdges,
    opts: AllPathsOptions,
    in_path: &mut HashSet<u32>,
    stack: &mut Vec<PathHop>,
    out: &mut Vec<ReferencePath>,
    stats: &mut PathsStats,
    hit_max_paths: &mut bool,
    hit_max_hops: &mut bool,
) {
    if out.len() as u32 >= opts.max_paths {
        *hit_max_paths = true;
        return;
    }
    if current == target {
        out.push(ReferencePath {
            hops: stack.clone(),
            target_idx: target,
            length: stack.len() as u32,
            terminated: PathTermination::ReachedTarget,
        });
        stats.paths_found = out.len() as u64;
        return;
    }
    if opts.max_hops > 0 && stack.len() as u32 >= opts.max_hops {
        *hit_max_hops = true;
        return;
    }
    for (nxt, strength) in graph.outgoing(current, policy) {
        let pair = (current, nxt);
        if excluded.contains(&pair) {
            stats.excluded_hits += 1;
            continue;
        }
        if in_path.contains(&nxt) {
            stats.cycles_skipped += 1;
            continue;
        }
        let hop = PathHop {
            from_idx: current,
            to_idx: nxt,
            to_obj_id: graph.node(nxt).map_or(0, |n| n.obj_id),
            strength,
            root_kind: if current == 0 {
                graph.root_kind(nxt)
            } else {
                None
            },
        };
        in_path.insert(nxt);
        stack.push(hop);
        dfs(
            graph,
            nxt,
            target,
            policy,
            excluded,
            opts,
            in_path,
            stack,
            out,
            stats,
            hit_max_paths,
            hit_max_hops,
        );
        stack.pop();
        in_path.remove(&nxt);
        if *hit_max_paths {
            return;
        }
    }
}

/// 按 GC Root 分组的最短路径集合（JPA-04-005 §2.6 的 root-kind 视图）。
///
/// 语义：对每一档 [`GcRootKind`]，**只要存在至少一条经由该档 root 抵达 target 的路径**，
/// 就给出一条最短；否则该档缺席。返回值按 `GcRootKind::ALL` 的枚举顺序排列
/// （跨轮可复现）。同一档的多个 root 中，取"经过的第一跳 root idx 最小"的那条。
///
/// 实现上：从 super 出发只走该档 root 及其后代（把非本档的 root 视作排除边），
/// 逐档调用 [`nearest_path`] 并合并结果。
#[must_use]
pub fn to_root_group_paths(
    graph: &ObjectGraph,
    target_idx: u32,
    policy: ReachabilityPolicy,
    excluded: &ExcludedEdges,
) -> Vec<(GcRootKind, ReferencePath)> {
    let mut out: Vec<(GcRootKind, ReferencePath)> = Vec::new();
    for &kind in GcRootKind::ALL.iter() {
        // 构造"仅本档 root 可通行"的排除集：super→其他档 root 的边全部排除
        let mut local_excluded: ExcludedEdges = excluded.clone();
        for root_idx in graph.roots(policy) {
            if graph.root_kind(root_idx) != Some(kind) {
                local_excluded.insert((0, root_idx));
            }
        }
        let v = nearest_path(graph, target_idx, policy, &local_excluded);
        if let Some(path) = v.path {
            if path.terminated == PathTermination::ReachedTarget {
                out.push((kind, path));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    // paths.rs 的单测只需覆盖类型层与 reconstruct 的空图行为；
    // 真实图形上的 nearest/all/to_root_group 集成用例见 `tests/paths.rs`（Stage 4.3 落地）。

    #[test]
    fn all_paths_rejects_zero_max_paths_without_touching_graph() {
        let graph = ObjectGraph::default();
        let (paths, reason, stats) = all_paths(
            &graph,
            1,
            ReachabilityPolicy::AllReferences,
            &ExcludedEdges::default(),
            AllPathsOptions {
                max_hops: 0,
                max_paths: 0,
            },
        );
        assert!(paths.is_empty());
        assert_eq!(reason, TruncationReason::MaxPaths);
        assert_eq!(stats, PathsStats::default());
    }

    #[test]
    fn nearest_on_empty_graph_returns_unreachable() {
        let graph = ObjectGraph::default();
        let v = nearest_path(
            &graph,
            1,
            ReachabilityPolicy::AllReferences,
            &ExcludedEdges::default(),
        );
        let path = v
            .path
            .expect("empty graph still returns Some(path) with terminated=Unreachable");
        assert_eq!(path.terminated, PathTermination::Unreachable);
        assert_eq!(path.length, 0);
    }

    #[test]
    fn nearest_to_super_root_is_zero_hops() {
        let graph = ObjectGraph::default();
        let v = nearest_path(
            &graph,
            0,
            ReachabilityPolicy::AllReferences,
            &ExcludedEdges::default(),
        );
        let path = v.path.expect("target=0 short-circuit");
        assert_eq!(path.terminated, PathTermination::ReachedTarget);
        assert_eq!(path.length, 0);
        assert!(path.hops.is_empty());
    }

    #[test]
    fn default_all_paths_options_are_not_zero() {
        // 两个 0 会让 all_paths 立即返回空且触发 MaxPaths——不能当作 DEFAULT。
        assert_ne!(AllPathsOptions::DEFAULT.max_paths, 0);
        assert_ne!(AllPathsOptions::DEFAULT.max_hops, 0);
    }

    /// 与 graph 层同域：paths 中 policy_accepts 与 domain 矩阵保持一致。
    #[test]
    fn policy_accepts_matches_domain_admits_included_only() {
        use crate::graph::policy_accepts;
        // AllReferences 下 Strong Included；Custom 下全部 RequiresExplicitRule。
        assert!(policy_accepts(
            ReachabilityPolicy::AllReferences,
            ReferenceStrength::Strong
        ));
        assert!(!policy_accepts(
            ReachabilityPolicy::Custom,
            ReferenceStrength::Strong
        ));
    }
}
