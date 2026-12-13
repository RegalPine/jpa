//! WP-P5-007 支配树与 Retained Size（JPA-04-005 §5.5 十步、§5.6 九变量）。
//!
//! ## 算法选型：Lengauer-Tarjan（LT1 + union-find 路径压缩）
//!
//! P5 计划 §5.1 明令「按 JPA-04-005 §5.5 十步 + §5.6 九变量」，故本模块**不选**
//! Cooper-Harvey-Kennedy 迭代法（虽在实测上更快但语义与文档不同款）。九变量对应：
//!
//! | 文档 | 代码 |
//! |---|---|
//! | `vertex[i]`（dfs 编号 → 节点） | [`DomState::vertex`] |
//! | `semi[i]`（半支配者的 dfs 编号） | [`DomState::semi`] |
//! | `idom[v]`（直接支配者） | [`DominatorTree::idom`] |
//! | `parent[v]`（dfs 树父） | [`DomState::parent`] |
//! | `ancestor[v]`（union-find） | [`DomState::ancestor`] |
//! | `label[v]`（union-find 候选） | [`DomState::label`] |
//! | `bucket[v]`（等待最终 idom 的集合） | [`DomState::bucket`] |
//! | `pred[v]`（入边邻居） | 从 CSR 反向遍历（`build_reverse_adj`） |
//! | `dfs_number[v]` | [`DomState::dfs_num`] |
//!
//! ## 三条硬约束
//!
//! 1. **入口必须 [`ReachabilityPolicy`]**（JPA-04-005 §5.5 第 1 步"选定可达性口径"）；
//!    与 `graph.rs::build` 同参，二者不一致会导致路径层与支配层对同一对象给出
//!    不同保留量结论——这是"同一概念两处真值来源"的违例。
//! 2. **不变量断言**（JPA-04-005 §5.5 第 10 步）：`idom` 树无环、`retained(o) ≥ shallow(o)`、
//!    `Σ 子树 retained ≤ 快照总 shallow`、`retained` 沿支配树可加。断言失败即
//!    [`DominatorVerdict::InvariantViolation`]——本模块**不 panic**，交调用方按 verdict 降级。
//! 3. **不可达对象不进支配树**（`dfs_num = u32::MAX`）：与 `graph.rs` §"不可达对象保留"
//!    一脉，但支配树上无位；直方图与 `retained` 对账时单独计 [`DominatorTree::unreachable`]。
//!
//! ## Retained 两口径（P5 计划 §5.1）
//!
//! - [`DominatorTree::retained`]：标准口径，含被支配的数组内容；
//! - [`DominatorTree::retained_excluding_arrays`]：剔除被支配的 Array 节点的 shallow，
//!   用来回答"这个实例本身值多少"，与 MAT 的 Retained Heap w/o Referenced Arrays 对齐。
//!   两口径**同时**输出并在报告里明标，不得只出一档。
//!
//! ## 迭代化：栈安全
//!
//! 真实 dump 上 idom 链最坏可以到 O(n)（线性链表），`dfs` / `retained` / `compress` 一律
//! **迭代 + 显式栈**；POC-09 千万级节点上递归会直接 stack overflow。

use std::collections::VecDeque;

use jpa_domain::memory::ReferenceStrength;

use crate::graph::{policy_accepts, NodeKindCode, ObjectGraph, ReachabilityPolicy};

/// 支配树结果。
///
/// `idom[v]` 是节点下标（`graph` 紧凑索引），超级根 `idom[0] = 0`；不可达节点为 `u32::MAX`。
/// 索引语义与 `ObjectGraph` 一致——本结构不复制 node 表，只按 idx 存取。
#[derive(Debug, Clone)]
pub struct DominatorTree {
    /// 节点数（等于 `graph.node_count()`）
    node_count: u32,
    /// 直接支配者（下标）；不可达节点 = `u32::MAX`；超级根 = 0（自指）
    idom: Vec<u32>,
    /// 保留量（含数组）；不可达节点 = 0
    retained: Vec<u64>,
    /// 保留量（不含被支配的 Array 节点的 shallow）
    retained_excl_arrays: Vec<u64>,
    /// dfs 编号（超级根 = 0；不可达 = `u32::MAX`）
    dfs_num: Vec<u32>,
    /// dfs 序列（vertex[i] = 节点下标）
    vertex: Vec<u32>,
    /// 可达节点数（含超级根）
    reachable: u64,
    /// 不可达节点数（不含超级根）
    unreachable: u64,
    /// 悬空引用节点数（不参与支配）
    dangling_edges: u64,
    /// 结论档位
    verdict: DominatorVerdict,
}

/// 支配树结论三档。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum DominatorVerdict {
    /// 建树 + 不变量全部通过
    #[default]
    Accepted,
    /// 存在不可达或悬空；`confidence_limit` 必附
    Degraded(String),
    /// 不变量违例（算法 bug 或输入违反契约），调用方**不得**使用 `idom` / `retained`
    InvariantViolation(String),
}

/// 支配树内部状态（九变量表的其余六个）。
struct DomState {
    semi: Vec<u32>,
    parent: Vec<u32>,
    ancestor: Vec<u32>,
    label: Vec<u32>,
    bucket: Vec<Vec<u32>>,
}

/// 从 [`ObjectGraph`] 构建支配树，并计算两种 Retained Size。
///
/// `policy` 必须与建图时一致；不同策略在 [`crate::paths`] 与本模块之间会给出矛盾结论。
#[must_use]
pub fn build(graph: &ObjectGraph, policy: ReachabilityPolicy) -> DominatorTree {
    let n = graph.node_count() as usize;
    if n == 0 {
        return DominatorTree {
            node_count: 0,
            idom: Vec::new(),
            retained: Vec::new(),
            retained_excl_arrays: Vec::new(),
            dfs_num: Vec::new(),
            vertex: Vec::new(),
            reachable: 0,
            unreachable: 0,
            dangling_edges: 0,
            verdict: DominatorVerdict::Degraded("空图，无节点".to_string()),
        };
    }

    // 反向边表（predecessor lists），一次构建 O(E)
    let pred = build_reverse_adj(graph, policy);

    // 步骤 1：dfs 编号 + parent
    let mut dfs_num = vec![u32::MAX; n];
    let mut parent = vec![0u32; n];
    let mut vertex: Vec<u32> = Vec::with_capacity(n);
    dfs_iterative(graph, policy, 0, &mut dfs_num, &mut parent, &mut vertex);

    let reachable = vertex.len() as u64;
    let unreachable = (n as u64).saturating_sub(reachable);

    // 步骤 2~9：LT1 主循环。约定：
    // - `semi[w]`  = 节点 w 的半支配者所在位置的 **dfs 编号**（非节点下标）；
    // - `label[w]` = 候选节点下标（w 到当前 union-find 根路径上 semi 最小的节点）；
    // - `ancestor[w]` = union-find 父节点下标（u32::MAX = 无祖先）；
    // - `bucket[w]` = 等待最终 idom 的节点下标列表（key 按节点下标）。
    let mut semi = vec![u32::MAX; n];
    let mut label = vec![0u32; n];
    for (i, &v) in vertex.iter().enumerate() {
        semi[v as usize] = i as u32;
        label[v as usize] = v;
    }
    let mut state = DomState {
        semi,
        parent,
        ancestor: vec![u32::MAX; n],
        label,
        bucket: vec![Vec::new(); n],
    };
    let mut idom = vec![u32::MAX; n];
    // 超级根：idom 指向自己
    if !vertex.is_empty() {
        idom[vertex[0] as usize] = vertex[0];
    }

    // for i = n-1 down to 1（跳过超级根）
    for i in (1..reachable as usize).rev() {
        let w = vertex[i];
        // 步骤 4：遍历 pred[w]
        if let Some(preds) = pred.get(w as usize) {
            for &v in preds {
                if dfs_num[v as usize] == u32::MAX {
                    continue; // 不可达 predecessor 忽略
                }
                let u = eval_uf(v, &mut state);
                if state.semi[u as usize] < state.semi[w as usize] {
                    state.semi[w as usize] = state.semi[u as usize];
                }
            }
        }
        // 步骤 5：把 w 挂到 bucket[vertex[semi[w]]]
        let semi_parent = vertex[state.semi[w as usize] as usize];
        state.bucket[semi_parent as usize].push(w);
        // 步骤 6：link(parent[w], w)
        state.ancestor[w as usize] = state.parent[w as usize];
        // 步骤 7：处理 bucket[parent[w]]
        let p = state.parent[w as usize];
        let bucket_p = std::mem::take(&mut state.bucket[p as usize]);
        for v in bucket_p {
            let u = eval_uf(v, &mut state);
            if state.semi[u as usize] < state.semi[v as usize] {
                idom[v as usize] = u;
            } else {
                idom[v as usize] = p;
            }
        }
        state.bucket[p as usize] = Vec::new();
    }

    // 步骤 8：解压 idom（按 dfs 编号升序）
    for i in 1..reachable as usize {
        let w = vertex[i];
        let semi_w = vertex[state.semi[w as usize] as usize];
        if idom[w as usize] != semi_w {
            idom[w as usize] = idom[idom[w as usize] as usize];
        }
    }

    let mut tree = DominatorTree {
        node_count: n as u32,
        idom,
        retained: vec![0u64; n],
        retained_excl_arrays: vec![0u64; n],
        dfs_num,
        vertex,
        reachable,
        unreachable,
        dangling_edges: graph.dangling_edges,
        verdict: DominatorVerdict::Accepted,
    };

    // Retained Size：反向 dfs 序累加子树 shallow
    compute_retained(graph, &mut tree);

    // 步骤 10：不变量断言（不 panic，写 verdict）
    tree.verdict = check_invariants(graph, &tree);
    tree
}

impl DominatorTree {
    /// 节点数（等于 `ObjectGraph::node_count()`）。
    #[must_use]
    pub fn len(&self) -> usize {
        self.node_count as usize
    }

    /// 空图判定（供 clippy `len_without_is_empty` 配平）。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.node_count == 0
    }

    /// 结论档位。
    #[must_use]
    pub fn verdict(&self) -> &DominatorVerdict {
        &self.verdict
    }

    /// 直接支配者下标；不可达节点返回 `None`。
    #[must_use]
    pub fn idom(&self, idx: u32) -> Option<u32> {
        self.idom
            .get(idx as usize)
            .copied()
            .filter(|&v| v != u32::MAX)
    }

    /// Retained Size（含被支配的数组）。
    #[must_use]
    pub fn retained(&self, idx: u32) -> u64 {
        self.retained.get(idx as usize).copied().unwrap_or(0)
    }

    /// Retained Size（不含被支配的 Array 节点的 shallow，"实例本身值多少"）。
    #[must_use]
    pub fn retained_excluding_arrays(&self, idx: u32) -> u64 {
        self.retained_excl_arrays
            .get(idx as usize)
            .copied()
            .unwrap_or(0)
    }

    /// 可达节点数（含超级根）。
    #[must_use]
    pub const fn reachable(&self) -> u64 {
        self.reachable
    }

    /// 不可达节点数（不含超级根）。这些节点 shallow 不进 `retained`；
    /// 直方图口径**必须**同时披露本数（P5 计划 §5.1、POC-09 §12 第 3 条）。
    #[must_use]
    pub const fn unreachable(&self) -> u64 {
        self.unreachable
    }

    /// 悬空引用节点数（不参与支配）。
    #[must_use]
    pub const fn dangling_edges(&self) -> u64 {
        self.dangling_edges
    }

    /// dfs 编号（超级根 = 0；不可达 = `u32::MAX`）。
    ///
    /// 验证面：供集成测试核对可达性与「支配者恒为 DFS 祖先」的拓扑序，
    /// 产品链路（memory_service / report）不直接消费——因此保 `pub` 但不入报告。
    #[must_use]
    pub fn dfs_num(&self, idx: u32) -> Option<u32> {
        self.dfs_num
            .get(idx as usize)
            .copied()
            .filter(|&v| v != u32::MAX)
    }

    /// 支配树"子节点"列表（idom 树的直接子）；供 Top-N 排序与遍历使用。
    ///
    /// 复杂度 **O(n)**（扫全表找 `idom[v] == idx`），一次性物化；调用方若只需
    /// retained 值不必走这条。需要整棵子树时用 [`Self::dominated_set`]（内部走 CSR），
    /// 需要「每个节点的子树统计」时用 [`Self::dfs_order`] 逆序累加——**不要**在
    /// 循环里调本方法，那会把 O(n) 乘上调用次数。
    ///
    /// 验证面：当前只被本 crate 的不变量测试用来与 [`Self::dfs_order`] 对照，
    /// 产品链路不直接消费（降 `pub(crate)` 会在非测试构建触发 `dead_code`，故保 `pub`）。
    #[must_use]
    pub fn children_of(&self, idx: u32) -> Vec<u32> {
        if idx >= self.node_count {
            return Vec::new();
        }
        (0..self.node_count)
            .filter(|&v| v != idx && self.idom[v as usize] == idx)
            .collect()
    }

    /// dfs 序列（`vertex[i]` = dfs 编号 i 的节点下标；**只含可达节点**）。
    ///
    /// 支配者恒为 DFS 祖先，故 `dfs_num(idom(v)) < dfs_num(v)` 恒成立——**逆序遍历本
    /// 切片即「子先于父」**，任何自底向上的子树累加都只需 O(n) 一趟。
    /// `hotspot::classloader_retained` 的 `loaded_classes` 正是靠这一条：旧实现对每个
    /// ClassLoader 各调一次 [`Self::dominated_set`]，而后者每次都要重建 children 表，
    /// 真实堆上（20M 节点 × 数十个 loader）会直接卡死（**D-394**）。
    #[must_use]
    pub fn dfs_order(&self) -> &[u32] {
        &self.vertex
    }

    /// idom 树的 children CSR：`(offsets, kids)`，`kids` 按节点下标升序。
    ///
    /// `offsets.len() == node_count + 1`，节点 v 的直接子为 `kids[offsets[v]..offsets[v+1]]`。
    /// 按 `0..node_count` 顺序填充即天然升序，与旧 `children_of` + `sort_unstable` 同序，
    /// 因此 [`Self::dominated_set`] 的 BFS 输出顺序不变（跨轮可复现）。
    fn children_csr(&self) -> (Vec<u32>, Vec<u32>) {
        let n = self.node_count as usize;
        let mut offsets = vec![0u32; n + 1];
        for v in 0..n {
            let parent = self.idom.get(v).copied().unwrap_or(u32::MAX);
            // 不可达节点（`u32::MAX`）与超级根自指（`idom[0] == 0`）都不是任何人的子
            if parent == u32::MAX || parent as usize == v {
                continue;
            }
            offsets[parent as usize + 1] += 1;
        }
        for i in 0..n {
            offsets[i + 1] = offsets[i + 1].saturating_add(offsets[i]);
        }
        let mut cursor = offsets.clone();
        let mut kids = vec![0u32; offsets[n] as usize];
        for v in 0..n {
            let parent = self.idom.get(v).copied().unwrap_or(u32::MAX);
            if parent == u32::MAX || parent as usize == v {
                continue;
            }
            let slot = cursor[parent as usize] as usize;
            kids[slot] = v as u32;
            cursor[parent as usize] += 1;
        }
        (offsets, kids)
    }

    /// 遍历"某节点支配集"（含自身），BFS 序（子节点按 idx 升序，跨轮可复现）。
    ///
    /// 代价 = 建 children CSR 一次 **O(n)** + BFS **O(k)**（k = 子树节点数）。
    /// 这**不是**「物化 O(k)」——旧实现对子树里每个节点各调一次 `children_of`（O(n)），
    /// 实际是 O(k·n)，文档却写成 O(k)，真实堆上按 ClassLoader 数量调用会卡死（**D-394**）。
    /// 需要「每个节点的子树统计」时改走 [`Self::dfs_order`] 逆序一趟累加。
    ///
    /// 验证面：`hotspot::classloader_retained` 已改走 `dfs_order`（**D-394**），本方法
    /// 当前只被不变量测试用来核对「CSR 版子树 == 逐层 children 展开」，产品链路不直接消费
    ///（降 `pub(crate)` 会在非测试构建触发 `dead_code`，故保 `pub`）。
    #[must_use]
    pub fn dominated_set(&self, idx: u32) -> Vec<u32> {
        let mut out = Vec::new();
        if idx >= self.node_count || self.dfs_num[idx as usize] == u32::MAX {
            return out;
        }
        let (offsets, kids) = self.children_csr();
        let mut queue: VecDeque<u32> = VecDeque::new();
        queue.push_back(idx);
        while let Some(v) = queue.pop_front() {
            out.push(v);
            let start = offsets[v as usize] as usize;
            let end = offsets[v as usize + 1] as usize;
            for &c in &kids[start..end] {
                queue.push_back(c);
            }
        }
        out
    }
}

/// 反向邻接表：对每条 `u → v` 边（按 policy 过滤）追加 `pred[v].push(u)`。
///
/// 与 CSR 一致的可复现序——按源节点 idx 升序遍历。
fn build_reverse_adj(graph: &ObjectGraph, policy: ReachabilityPolicy) -> Vec<Vec<u32>> {
    let n = graph.node_count() as usize;
    let mut pred = vec![Vec::new(); n];
    for src in 0..n as u32 {
        for (dst, strength) in graph.outgoing(src, policy) {
            // outgoing 已按 policy 过滤，但为了对 super→root 边也走 is_strong_root
            // 检查，这里再断言一次强度相容；不通过就 skip。
            if !policy_accepts(policy, strength) {
                continue;
            }
            let _ = ReferenceStrength::Strong; // 保留 use，防止将来去掉参数时静默漂移
            if (dst as usize) < n {
                pred[dst as usize].push(src);
            }
        }
    }
    pred
}

/// 迭代化 DFS（超级根从 0 开始）。
fn dfs_iterative(
    graph: &ObjectGraph,
    policy: ReachabilityPolicy,
    start: u32,
    dfs_num: &mut [u32],
    parent: &mut [u32],
    vertex: &mut Vec<u32>,
) {
    let mut counter = 0u32;
    let mut stack: Vec<(u32, bool)> = vec![(start, false)];
    while let Some((node, exiting)) = stack.pop() {
        if exiting {
            continue;
        }
        if dfs_num[node as usize] != u32::MAX {
            continue;
        }
        dfs_num[node as usize] = counter;
        vertex.push(node);
        counter += 1;
        // 邻居按 idx 降序压栈，弹出即升序（可复现）
        let mut neighbors: Vec<u32> = graph.outgoing(node, policy).map(|(n, _)| n).collect();
        neighbors.sort_unstable_by(|a, b| b.cmp(a));
        for nb in neighbors {
            if dfs_num[nb as usize] == u32::MAX {
                parent[nb as usize] = node;
                stack.push((nb, false));
            }
        }
    }
}

/// LT1 `eval`（union-find 候选查询）：迭代化路径压缩，防栈溢出。
///
/// 命名上的 `eval` 属于 Lengauer-Tarjan 文献标准术语，**不**执行任何字符串代码；
/// 上一代的静态扫描器会误报为 `eval(code)`，改名 `eval_uf` 以避免噪声。
fn eval_uf(v: u32, state: &mut DomState) -> u32 {
    if state.ancestor[v as usize] == u32::MAX {
        return v;
    }
    compress(v, state);
    state.label[v as usize]
}

/// 迭代路径压缩：栈最坏 O(depth)，深度可控（≤ n）。
fn compress(v: u32, state: &mut DomState) {
    // 第一步：沿 ancestor 链找到叶子路径（记栈）
    let mut path: Vec<u32> = Vec::new();
    let mut cur = v;
    while state.ancestor[cur as usize] != u32::MAX {
        let next = state.ancestor[cur as usize];
        if state.ancestor[next as usize] == u32::MAX {
            break;
        }
        path.push(cur);
        cur = next;
    }
    // 第二步：反向压缩 + 更新 label
    while let Some(u) = path.pop() {
        let a = state.ancestor[u as usize];
        if state.semi[state.label[a as usize] as usize]
            < state.semi[state.label[u as usize] as usize]
        {
            state.label[u as usize] = state.label[a as usize];
        }
        state.ancestor[u as usize] = state.ancestor[a as usize];
    }
}

/// Retained 计算：反向 dfs 序累加。
///
/// `retained[v] = shallow[v] + Σ_{c: idom[c]=v} retained[c]`
/// `retained_excl[v] = (is_array ? 0 : shallow[v]) + Σ_{c: idom[c]=v} retained_excl[c]`
///
/// **播种只针对可达节点**（`dfs_num != u32::MAX`），不可达节点两列一律留 `0`。
/// 这是 [`DominatorTree::retained`] 字段注释（"不可达节点 = 0"）与
/// [`DominatorTree::unreachable`] 注释（"这些节点 shallow 不进 `retained`"）写下的契约。
///
/// 此前这里对**全部**节点播种 shallow，而累加循环只走 `vertex`（可达），于是不可达对象
/// 把播种值原样留在数组里当自己的 retained。真实生产件上直接产出自相矛盾的读数：某个
/// 已失效的大数组 reported `retained = 4 000 016`，而它声称"支配"的可达堆总共只有
/// `1 137 523` 字节（**D-393**）。`check_invariants` 的 INV-1/2/4 都抓不到这条——
/// INV-1 是单点自洽（`retained ≥ shallow` 恰好成立）、INV-2 只看超级根、INV-4 只算可达子节点，
/// 所以偏差一路穿透到 H1 泄漏候选（`scan_h1` 也不判可达性）。
fn compute_retained(graph: &ObjectGraph, tree: &mut DominatorTree) {
    // 超级根 shallow=0，不占位；不可达节点保持 0（见函数注释 D-393）
    for (idx, r) in tree.retained.iter_mut().enumerate() {
        *r = if tree.dfs_num[idx] == u32::MAX {
            0
        } else {
            graph.node(idx as u32).map_or(0, |n| u64::from(n.shallow))
        };
    }
    for (idx, r) in tree.retained_excl_arrays.iter_mut().enumerate() {
        if tree.dfs_num[idx] == u32::MAX {
            *r = 0;
            continue;
        }
        let n = match graph.node(idx as u32) {
            Some(n) => n,
            None => continue,
        };
        // 数组节点在 excl 口径下不计 shallow（其值来自被支配者的贡献）
        *r = if n.kind == NodeKindCode::Array {
            0
        } else {
            u64::from(n.shallow)
        };
    }
    // 反向 dfs 序：dfs 编号从大到小，跳过超级根
    let n = tree.vertex.len();
    for i in (1..n).rev() {
        let w = tree.vertex[i];
        let d = tree.idom[w as usize];
        if d == u32::MAX {
            continue;
        }
        tree.retained[d as usize] =
            tree.retained[d as usize].saturating_add(tree.retained[w as usize]);
        tree.retained_excl_arrays[d as usize] = tree.retained_excl_arrays[d as usize]
            .saturating_add(tree.retained_excl_arrays[w as usize]);
    }
}

/// 十条不变量抽四条核心（JPA-04-005 §5.5 第 10 步），另加本层因 **D-393** 追加的 INV-5。
fn check_invariants(graph: &ObjectGraph, tree: &DominatorTree) -> DominatorVerdict {
    let mut notes: Vec<String> = Vec::new();

    // INV-1: retained(o) ≥ shallow(o)
    // 用切片而不是 `tree.retained[idx]`：clippy 的 `needless_range_loop` 指的正是这种
    // 「循环变量只用来按下标取同一个容器」的形态。写成切片而不用 `.take(node_count)`，
    // 是为了保留越界即 panic 的原有语义——`node_count` 大于 `retained.len()` 是本层的
    // 构造缺陷，静默截断会让 INV-1 少查一段而照样判绿。
    //
    // **只查可达节点**：不可达节点的 retained 按契约就是 0（见 `compute_retained`），
    // 而它们的 shallow 仍 > 0，若不跳过，每条不可达对象都会报 INV-1 违例，把"口径正确"
    // 渲染成"不变量崩溃"（**D-393**）。
    for (idx, &retained) in tree.retained[..tree.node_count as usize].iter().enumerate() {
        if tree.dfs_num[idx] == u32::MAX {
            continue;
        }
        let shallow = graph.node(idx as u32).map_or(0, |n| u64::from(n.shallow));
        if retained < shallow {
            notes.push(format!(
                "INV-1 违例：节点 {idx} retained={retained} < shallow={shallow}"
            ));
            break;
        }
    }

    // INV-2: Σ 子树 retained ≤ 快照总 shallow（超级根 retained 是总保留量，等于可达节点 shallow 和）
    let total_shallow: u64 = (0..graph.node_count())
        .filter_map(|i| graph.node(i))
        .map(|n| u64::from(n.shallow))
        .sum();
    if tree.node_count > 0 && tree.retained[0] > total_shallow {
        notes.push(format!(
            "INV-2 违例：超级根 retained={} > 总 shallow={total_shallow}",
            tree.retained[0]
        ));
    }

    // INV-3: idom 链无环（沿 idom 向上必达超级根）
    for idx in 0..tree.node_count as usize {
        if tree.dfs_num[idx] == u32::MAX {
            continue;
        }
        let mut cur = idx as u32;
        let mut stack_depth: u32 = 0;
        loop {
            if cur == 0 {
                break;
            }
            let next = tree.idom[cur as usize];
            if next == u32::MAX {
                notes.push(format!("INV-3 违例：节点 {cur} idom 缺失"));
                break;
            }
            if next == cur {
                notes.push(format!("INV-3 违例：节点 {cur} 自指"));
                break;
            }
            cur = next;
            stack_depth += 1;
            if stack_depth > tree.node_count {
                notes.push(format!("INV-3 违例：节点 {idx} 沿 idom 超步数未达根"));
                break;
            }
        }
        if !notes.is_empty() {
            break;
        }
    }

    // INV-4: 每条 retained 沿 idom 可加（父 = 自身 shallow + 子 retained 和）
    // 只对超级根抽样校验（否则 O(n²)）
    if tree.node_count > 0 {
        let sum_children: u64 = (1..tree.node_count as usize)
            .filter(|&v| tree.dfs_num[v] != u32::MAX && tree.idom[v] == 0)
            .map(|v| tree.retained[v])
            .sum();
        let root_shallow = graph.node(0).map_or(0, |n| u64::from(n.shallow));
        if tree.retained[0] != sum_children.saturating_add(root_shallow) {
            notes.push(format!(
                "INV-4 违例：超级根 retained={} != Σ子retained + shallow(0) = {}",
                tree.retained[0],
                sum_children + root_shallow
            ));
        }
    }

    // INV-5: 不可达节点 retained 必须为 0；可达节点 retained ≤ 超级根 retained（可达堆）。
    //
    // JPA-04-005 §5.5 抽的是四条核心，这一条是本层追加的：**D-393** 的现场读数是
    // 「单节点 retained=4 000 016 > 可达堆合计 1 137 523」，而 INV-1（单点自洽）、
    // INV-2（只看超级根）、INV-3（只看 idom 链）、INV-4（只算超级根的直接可达子节点）
    // 四条全部放行——一个支配树的子节点保留量超过整棵树根部的保留量，在任何一条文档里
    // 都属结构不可能，必须让它在 verdict 里当场暴露而不是流到报告。
    if tree.node_count > 0 {
        let root_retained = tree.retained[0];
        for (idx, &retained) in tree.retained[..tree.node_count as usize].iter().enumerate() {
            if tree.dfs_num[idx] == u32::MAX {
                if retained != 0 {
                    notes.push(format!(
                        "INV-5 违例：不可达节点 {idx} retained={retained}，按口径应恒为 0"
                    ));
                    break;
                }
                continue;
            }
            if retained > root_retained {
                notes.push(format!(
                    "INV-5 违例：节点 {idx} retained={retained} > 可达堆合计={root_retained}"
                ));
                break;
            }
        }
    }

    if !notes.is_empty() {
        DominatorVerdict::InvariantViolation(notes.join("；"))
    } else if tree.unreachable > 0 || tree.dangling_edges > 0 {
        DominatorVerdict::Degraded(format!(
            "{} 个对象不可达；{} 条引用悬空",
            tree.unreachable, tree.dangling_edges
        ))
    } else {
        DominatorVerdict::Accepted
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{build_compact, NodeKindCode};
    use jpa_domain::memory::{GcRootKind, ReferenceStrength};

    fn inst(id: u64, shallow: u32) -> (u64, u32, NodeKindCode, u32) {
        (id, shallow, NodeKindCode::Instance, u32::MAX)
    }

    fn arr(id: u64, shallow: u32) -> (u64, u32, NodeKindCode, u32) {
        (id, shallow, NodeKindCode::Array, u32::MAX)
    }

    fn strong(src: u64, dst: u64) -> (u64, u64, ReferenceStrength) {
        (src, dst, ReferenceStrength::Strong)
    }

    fn weak(src: u64, dst: u64) -> (u64, u64, ReferenceStrength) {
        (src, dst, ReferenceStrength::Weak)
    }

    fn jf(id: u64) -> (u64, GcRootKind) {
        (id, GcRootKind::JavaFrame)
    }

    /// 线性链：super → A → B → C；idom(C)=B, idom(B)=A, idom(A)=super。
    #[test]
    fn linear_chain_idom_and_retained() {
        let g = build_compact(
            &[inst(1, 10), inst(2, 20), inst(3, 30)],
            &[strong(1, 2), strong(2, 3)],
            &[jf(1)],
            ReachabilityPolicy::StrongOnly,
        );
        let dt = build(&g, ReachabilityPolicy::StrongOnly);
        assert_eq!(
            *dt.verdict(),
            DominatorVerdict::Accepted,
            "{:?}",
            dt.verdict()
        );
        let a = g.index_of(1).unwrap();
        let b = g.index_of(2).unwrap();
        let c = g.index_of(3).unwrap();
        assert_eq!(dt.idom(c), Some(b));
        assert_eq!(dt.idom(b), Some(a));
        assert_eq!(dt.idom(a), Some(0));
        assert_eq!(dt.retained(c), 30);
        assert_eq!(dt.retained(b), 50);
        assert_eq!(dt.retained(a), 60);
        assert_eq!(dt.retained(0), 60);
    }

    /// 多父钻石：super → A → C ← B ← super；idom(C)=super。
    #[test]
    fn diamond_idom_collapses_to_super() {
        let g = build_compact(
            &[inst(1, 5), inst(2, 7), inst(3, 100)],
            &[strong(1, 3), strong(2, 3)],
            &[jf(1), jf(2)],
            ReachabilityPolicy::StrongOnly,
        );
        let dt = build(&g, ReachabilityPolicy::StrongOnly);
        assert_eq!(*dt.verdict(), DominatorVerdict::Accepted);
        let c = g.index_of(3).unwrap();
        assert_eq!(dt.idom(c), Some(0));
        assert_eq!(dt.retained(0), 112);
    }

    /// 环：super → A → B → C → B；不能无限递归。
    #[test]
    fn cycle_does_not_hang() {
        let g = build_compact(
            &[inst(1, 1), inst(2, 2), inst(3, 3)],
            &[strong(1, 2), strong(2, 3), strong(3, 2)],
            &[jf(1)],
            ReachabilityPolicy::StrongOnly,
        );
        let dt = build(&g, ReachabilityPolicy::StrongOnly);
        assert_eq!(*dt.verdict(), DominatorVerdict::Accepted);
        let a = g.index_of(1).unwrap();
        let b = g.index_of(2).unwrap();
        let c = g.index_of(3).unwrap();
        assert_eq!(dt.idom(b), Some(a));
        assert_eq!(dt.idom(c), Some(b));
        assert_eq!(dt.retained(0), 6);
    }

    /// 弱引用不参与强支配：A -(Weak)-> B；StrongOnly 下 B 不可达、无 idom。
    #[test]
    fn weak_edge_excluded_under_strong_only() {
        let g = build_compact(
            &[inst(1, 1), inst(2, 999)],
            &[weak(1, 2)],
            &[jf(1)],
            ReachabilityPolicy::StrongOnly,
        );
        let dt = build(&g, ReachabilityPolicy::StrongOnly);
        assert_eq!(dt.unreachable(), 1);
        let b = g.index_of(2).unwrap();
        assert_eq!(dt.idom(b), None);
        // **D-393**：不可达节点的 retained 是 0，不是它自己的 shallow。旧断言写的是
        // `999`，等于把「已失效但仍占着 shallow 字节的对象」当成支配树里的合法保留量——
        // 真数据上它会以「retained 4 000 016 支配了可达堆 100%」的形态出现在泄漏候选里。
        assert_eq!(dt.retained(b), 0);
        assert_eq!(dt.retained_excluding_arrays(b), 0);
        assert_eq!(dt.retained(0), 1);
        // 有不可达对象 → Degraded；若 retained 口径不自洽则会是 InvariantViolation，
        // 两者必须能区分开（否则 INV-5 的追加会把正常降级误报成崩溃）。
        assert!(
            matches!(dt.verdict(), DominatorVerdict::Degraded(_)),
            "{:?}",
            dt.verdict()
        );
    }

    /// 不可达的大数组不得带 retained（**D-393** 回归钉）。
    #[test]
    fn unreachable_objects_hold_no_retained() {
        let g = build_compact(
            &[inst(1, 16), arr(2, 4_000_016), arr(3, 64)],
            &[strong(1, 3), weak(1, 2)],
            &[jf(1)],
            ReachabilityPolicy::StrongOnly,
        );
        let dt = build(&g, ReachabilityPolicy::StrongOnly);
        let garbage = g.index_of(2).unwrap();
        let held = g.index_of(3).unwrap();
        let a = g.index_of(1).unwrap();
        assert_eq!(dt.idom(garbage), None);
        assert_eq!(dt.retained(garbage), 0, "不可达对象不支配任何东西");
        // 可达堆 = A 的 shallow + 它支配的那个数组 = 16 + 64
        assert_eq!(dt.retained(a), 80);
        assert_eq!(dt.retained(held), 64);
        assert_eq!(dt.retained(0), 80);
        // 超级根 retained 必须覆盖每一个非零 retained，否则 H1 的分母不可信
        let max_child = (1..g.node_count())
            .map(|i| dt.retained(i))
            .max()
            .unwrap_or(0);
        assert!(
            max_child <= dt.retained(0),
            "最大单点 retained={max_child} 超过可达堆={}",
            dt.retained(0)
        );
    }

    /// **D-394**：`dfs_order` 逆序即「子先于父」，且 CSR 版 `dominated_set` 与
    /// 「逐层 `children_of` 展开」给出同一集合（顺序另算，但集合必须相等）。
    #[test]
    fn dfs_order_is_topological_and_dominated_set_matches_children_walk() {
        let g = build_compact(
            &[
                inst(1, 10),
                inst(2, 20),
                inst(3, 30),
                inst(4, 40),
                inst(5, 50),
            ],
            &[strong(1, 2), strong(2, 3), strong(1, 4), weak(1, 5)],
            &[jf(1)],
            ReachabilityPolicy::StrongOnly,
        );
        let dt = build(&g, ReachabilityPolicy::StrongOnly);
        // 支配者恒为 dfs 祖先 → 逆序遍历时子一定先于父被处理
        for &v in dt.dfs_order() {
            if let Some(p) = dt.idom(v) {
                if p != v {
                    assert!(
                        dt.dfs_num(p).unwrap() < dt.dfs_num(v).unwrap(),
                        "支配者必须是 dfs 祖先：p={p} v={v}"
                    );
                }
            }
        }
        // 不可达节点不在 dfs 序列里
        let garbage = g.index_of(5).unwrap();
        assert!(!dt.dfs_order().contains(&garbage));
        assert!(dt.dominated_set(garbage).is_empty());

        let a = g.index_of(1).unwrap();
        let mut expected: Vec<u32> = Vec::new();
        let mut stack = vec![a];
        while let Some(v) = stack.pop() {
            expected.push(v);
            stack.extend(dt.children_of(v));
        }
        expected.sort_unstable();
        let mut got = dt.dominated_set(a);
        got.sort_unstable();
        assert_eq!(got, expected, "CSR 版不得丢节点");
    }

    /// 数组口径：super → A → Array[10]；A 的 retained 含数组，retained_excl_arrays 不含。
    #[test]
    fn retained_two_calibers_differ_on_arrays() {
        let g = build_compact(
            &[inst(1, 16), arr(2, 4096)],
            &[strong(1, 2)],
            &[jf(1)],
            ReachabilityPolicy::StrongOnly,
        );
        let dt = build(&g, ReachabilityPolicy::StrongOnly);
        let a = g.index_of(1).unwrap();
        assert_eq!(dt.retained(a), 16 + 4096);
        assert_eq!(dt.retained_excluding_arrays(a), 16);
    }
}
