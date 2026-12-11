//! §12.3 第 3–7 项：Root Reachability / Immediate Dominator / Dominator Tree /
//! Shallow Size / Retained Size。
//!
//! 算法按 JPA-04-005 §5.4 Lengauer-Tarjan，§5.5 十步与 §5.6 九个变量逐项落地：
//!
//! | §5.6 变量 | 本实现 | 索引域 | 每元素 |
//! |---|---|---|---|
//! | `dfs_num` | `dfs_num` | 节点 | u32 |
//! | `vertex` | `vertex` | DFS 序号 | u32 |
//! | `parent` | `parent` | 节点 | u32 |
//! | `semi` | `semi` | DFS 序号 | u32 |
//! | `idom` | `idom` | 节点 | u32 |
//! | `ancestor` | `ancestor` | 节点 | u32 |
//! | `label` | `label` | 节点 | u32 |
//! | `bucket` | `bucket_head` + `bucket_next` | 节点 | u32 × 2 |
//! | `pred` | `pred_off` + `pred_to` | CSR | u64 + u32 |
//!
//! `bucket` 用**链式平表**（head + next）而不是 `Vec<Vec<u32>>`：每个节点恰好入
//! 一次桶，条目数 = 可达节点数，链表布局省掉 n 个 `Vec` 头（24 B/节点，千万级图上
//! 光桶头就要 2.5 亿字节）。九项的字节数在 `arrays_budget()` 里逐项给出，进报告。
//!
//! DFS 与 `compress` 全部**迭代实现**：千万级链式引用（H4 的 4158 万对象）下递归
//! 深度就是栈深度，2 MB 线程栈必然溢出 —— 而且溢出发生在最大的那一档，等于专门
//! 在唯一测不到的地方崩。

use crate::graph::{Graph, SUPER};

pub const UN: u32 = u32::MAX;

/// 一次支配分析的产物。字段名与 §5.6 的变量表一一对应（报告里要按这个名字点账）。
pub struct Analysis {
    pub dfs_num: Vec<u32>,
    pub vertex: Vec<u32>,
    pub parent: Vec<u32>,
    pub semi: Vec<u32>,
    pub idom: Vec<u32>,
    pub ancestor: Vec<u32>,
    pub label: Vec<u32>,
    pub bucket_head: Vec<u32>,
    pub bucket_next: Vec<u32>,
    pub pred_off: Vec<u64>,
    pub pred_to: Vec<u32>,
    pub reachable: Vec<bool>,
    pub retained: Vec<u64>,
    pub dom_children_off: Vec<u64>,
    pub dom_children_to: Vec<u32>,
    pub reachable_count: u64,
    pub unreachable_count: u64,
    pub dfs_count: u64,
}

impl Analysis {
    /// §5.6 九项的逐项字节预算（`n` = 节点数、`m` = 可达数、`e` = 边数）。
    pub fn arrays_budget(&self, n: usize, e: usize) -> Vec<(&'static str, usize, u64)> {
        let w4 = |k: usize| (n * k) as u64;
        let mut rows = vec![
            ("dfs_num", 4, w4(4)),
            ("parent", 4, w4(4)),
            ("idom", 4, w4(4)),
            ("ancestor", 4, w4(4)),
            ("label", 4, w4(4)),
            ("bucket_head", 4, w4(4)),
            ("bucket_next", 4, w4(4)),
            ("reachable", 1, n as u64),
            ("retained", 8, w4(8)),
            ("pred_off", 8, (n + 1) as u64 * 8),
            ("pred_to", 4, self.pred_to.len() as u64 * 4),
            ("dom_children_off", 8, (n + 1) as u64 * 8),
            ("dom_children_to", 4, self.dom_children_to.len() as u64 * 4),
        ];
        rows.push(("vertex", 4, self.vertex.len() as u64 * 4));
        rows.push(("semi", 4, self.semi.len() as u64 * 4));
        let _ = e;
        rows
    }

    pub fn budget_total(&self, n: usize, e: usize) -> u64 {
        self.arrays_budget(n, e).iter().map(|(_, _, b)| b).sum()
    }

    /// `idom` 的对象 id 形式（不可达返回 None，与 golden 的 `idom: null` 同语义）。
    pub fn idom_of_id(&self, g: &Graph, id: u64) -> Option<u64> {
        let ix = g.index_of(id)?;
        if !self.reachable[ix as usize] || self.idom[ix as usize] == UN {
            return None;
        }
        let d = self.idom[ix as usize];
        if d == UN {
            None
        } else {
            Some(g.id_of(d))
        }
    }

    pub fn retained_of_id(&self, g: &Graph, id: u64) -> Option<u64> {
        let ix = g.index_of(id)?;
        Some(self.retained[ix as usize])
    }

    pub fn shallow_of_id(&self, g: &Graph, id: u64) -> Option<u64> {
        let ix = g.index_of(id)?;
        Some(u64::from(g.shallow[ix as usize]))
    }

    /// `m` 是否被 `d` 支配（沿 idom 上溯）。支配传递闭包用它验结构断言。
    pub fn dominates(&self, g: &Graph, d: u64, m: u64) -> bool {
        let (Some(mut cur), Some(dix)) = (g.index_of(m), g.index_of(d)) else {
            return false;
        };
        let mut guard = 0u32;
        while cur != SUPER {
            if guard > g.ids.len() as u32 {
                return false;
            }
            guard += 1;
            let p = self.idom[cur as usize];
            if p == UN {
                return false;
            }
            if p == dix {
                return true;
            }
            cur = p;
        }
        // 超级根支配一切可达节点。
        dix == SUPER && self.reachable[g.index_of(m).unwrap_or(0) as usize]
    }
}

/// 前驱 CSR，**同节点的前驱按对象 id 升序**（与 golden 的 `rule` 同口径：路径的
/// 确定性来自排序，不来自实现的遍历顺序）。
pub fn preds_sorted(g: &Graph) -> (Vec<u64>, Vec<u32>) {
    let n = g.ids.len();
    let (off, mut to) = g.transpose();
    for i in 0..n {
        let a = off[i] as usize;
        let b = off[i + 1] as usize;
        to[a..b].sort_by_key(|&p| g.ids[p as usize]);
        // **不去重**（偏移直接沿用 transpose 的 `off`）：同一 src→dst 出现多次是真实
        // 的平行引用边——`Object[50]` 里 13 个槽位指向同一个 leaf，就是 13 条引用。
        // JPA-04-005 §2.6 的条数口径写明「按边序列计（不是按节点计）」，第 ① 臂
        // 生成器与第 ② 臂 ref.py 都按边计；本臂此前归并去重，把 leaf-0 的
        // `shortest_path_count` 从 13 压成 1（H0 上 4 个节点因此对不上，是三方差异
        // 里唯一由本臂造成的部分，发现⑧）。平行边不改变支配关系，只影响计数。
    }
    (off, to)
}

/// §5.5 第 1–3 步：从超级根做迭代 DFS，同时产出可达集。
fn dfs(g: &Graph, pred_off: &[u64]) -> (Vec<u32>, Vec<u32>, Vec<u32>, Vec<bool>, u64) {
    let n = g.ids.len();
    let mut dfs_num = vec![UN; n];
    let mut parent = vec![UN; n];
    let mut vertex: Vec<u32> = Vec::with_capacity(1 + g.roots.len());
    let mut reachable = vec![false; n];
    vertex.push(SUPER);
    dfs_num[SUPER as usize] = 0;
    reachable[SUPER as usize] = true;
    // 超级根的后继 = GC Root 对象集合（按索引升序，`build()` 已排序）。
    let mut stack: Vec<(u32, usize)> = vec![(SUPER, 0)];
    while let Some(&(v, ci)) = stack.last() {
        let succs: &[u32] = if v == SUPER { &g.roots } else { g.out(v) };
        if ci < succs.len() {
            let w = succs[ci];
            stack.last_mut().unwrap().1 += 1;
            if dfs_num[w as usize] == UN {
                dfs_num[w as usize] = vertex.len() as u32;
                parent[w as usize] = v;
                reachable[w as usize] = true;
                vertex.push(w);
                stack.push((w, 0));
            }
        } else {
            stack.pop();
        }
    }
    let m = vertex.len() as u64;
    let _ = pred_off;
    (dfs_num, parent, vertex, reachable, m)
}

/// 支配分析。`preds` 传 (off, to)，可为 None（内部自算）。
pub fn analyze(g: &Graph) -> Analysis {
    let n = g.ids.len();
    let (pred_off, pred_to) = preds_sorted(g);
    let (dfs_num, parent, vertex, reachable, m) = dfs(g, &pred_off);
    let m = m as usize;
    let mut semi: Vec<u32> = (0..m as u32).collect();
    let mut idom = vec![UN; n];
    let mut ancestor = vec![UN; n];
    let mut label: Vec<u32> = (0..n as u32).collect();
    let mut bucket_head = vec![UN; n];
    let mut bucket_next = vec![UN; n];
    // 虚拟入口 SUPER 的后继是**全部** GC Root，不只是 DFS 树里挂在 SUPER 下的那些：
    // DFS 可能先从别的根走到某个根 r，于是 parent[r] != SUPER，但直边 SUPER→r 依然
    // 存在。漏掉这一条，r 的 idom 会被算成 DFS 父节点（H0 的 loader-0 就是这个形状：
    // golden 与定义法都给超级根，本臂给了 class Plugin#loader0）。
    let mut is_root = vec![false; n];
    for &r in &g.roots {
        is_root[r as usize] = true;
    }

    // §5.5 第 4–7 步：逆 DFS 序处理，Link-Eval 维护祖先，算 provisional idom。
    let mut scratch: Vec<u32> = Vec::new();
    for i in (1..m).rev() {
        let w = vertex[i] as usize;
        let mut s = semi[i];
        for &p in &pred_to[pred_off[w] as usize..pred_off[w + 1] as usize] {
            if dfs_num[p as usize] == UN {
                continue; // 不可达前驱不参与支配（它自己都不在 DFS 树里）。
            }
            // JPA-04-005 §5.5 第 4 步：比较的是 **eval(p) 的半支配点**，不是
            // eval(p) 的 DFS 序号。用 dfs_num 会在「前驱已在并查集里、其 semi 远
            // 小于自身序号」时把 semi 算大（菱形图 idom 落到父节点而不是最近公共
            // 支配者，且自测的定义法对账会当场抓住）。
            let u = eval(p, &dfs_num, &mut ancestor, &mut label, &semi, &mut scratch);
            let su = semi[dfs_num[u as usize] as usize];
            if su < s {
                s = su;
            }
        }
        // 直边 SUPER→r ⇒ r 的半支配点就是虚拟入口（dfs_num = 0）。
        if is_root[w] {
            s = 0;
        }
        semi[i] = s;
        let head = vertex[s as usize];
        bucket_next[w] = bucket_head[head as usize];
        bucket_head[head as usize] = w as u32;
        let pw = parent[w];
        ancestor[w] = pw;
        // 清空 `bucket[pw]`：逐条 eval 定 provisional idom。
        let mut v = bucket_head[pw as usize];
        while v != UN {
            let next = bucket_next[v as usize];
            let u = eval(v, &dfs_num, &mut ancestor, &mut label, &semi, &mut scratch);
            let su = semi[dfs_num[u as usize] as usize];
            let sv = semi[dfs_num[v as usize] as usize];
            idom[v as usize] = if su < sv { u } else { pw };
            bucket_next[v as usize] = UN;
            v = next;
        }
        bucket_head[pw as usize] = UN;
    }
    // bucket[SUPER] 在这一刻才排空：桶头的 parent 链上不保证有节点会去排它。里面
    // 每一项的 semi 都已经是下界 0，`su < sv` 恒不成立 ⇒ idom 只能是超级根。
    let mut v = bucket_head[SUPER as usize];
    while v != UN {
        let next = bucket_next[v as usize];
        idom[v as usize] = SUPER;
        bucket_next[v as usize] = UN;
        v = next;
    }
    bucket_head[SUPER as usize] = UN;
    idom[SUPER as usize] = SUPER;

    // §5.5 第 8 步：最终 idom 修正。
    for i in 1..m {
        let w = vertex[i] as usize;
        let want = vertex[semi[i] as usize];
        if idom[w] != want {
            idom[w] = idom[idom[w] as usize];
        }
    }

    // §5.5 第 9 步：构建支配树（children CSR，按索引升序）。
    let mut deg = vec![0u32; n];
    for i in 1..m {
        deg[idom[vertex[i] as usize] as usize] += 1;
    }
    let mut dom_children_off = vec![0u64; n + 1];
    for i in 0..n {
        dom_children_off[i + 1] = dom_children_off[i] + u64::from(deg[i]);
    }
    let mut dom_children_to = vec![UN; dom_children_off[n] as usize];
    let mut cursor = dom_children_off.clone();
    for &w in &vertex[1..m] {
        let p = idom[w as usize] as usize;
        let at = cursor[p] as usize;
        dom_children_to[at] = w;
        cursor[p] += 1;
    }
    for i in 0..n {
        let a = dom_children_off[i] as usize;
        let b = dom_children_off[i + 1] as usize;
        dom_children_to[a..b].sort_unstable();
    }

    // Shallow / Retained（§12.3 第 6–7 项）：逆 DFS 序累加 ⇒ 子先于父，无需栈。
    // 不可达节点没有支配点，其 Retained 取自身 Shallow（golden 同口径）。
    let mut retained = vec![0u64; n];
    for (r, &s) in retained.iter_mut().zip(&g.shallow) {
        *r = u64::from(s);
    }
    for &w in vertex[1..m].iter().rev() {
        let w = w as usize;
        let p = idom[w] as usize;
        retained[p] += retained[w];
    }

    let reachable_count = reachable.iter().skip(1).filter(|&&b| b).count() as u64;
    let unreachable_count = (n - 1).saturating_sub(reachable_count as usize) as u64;
    Analysis {
        dfs_num,
        vertex,
        parent,
        semi,
        idom,
        ancestor,
        label,
        bucket_head,
        bucket_next,
        pred_off,
        pred_to,
        reachable,
        retained,
        dom_children_off,
        dom_children_to,
        reachable_count,
        unreachable_count,
        dfs_count: m as u64,
    }
}

/// Link-Eval 的 `EVAL`（§5.5 第 6 步）。`compress` 迭代化，见模块头。
fn eval(
    v: u32,
    dfs_num: &[u32],
    ancestor: &mut [u32],
    label: &mut [u32],
    semi: &[u32],
    scratch: &mut Vec<u32>,
) -> u32 {
    if ancestor[v as usize] == UN {
        return v;
    }
    compress(v, ancestor, label, semi, dfs_num, scratch);
    label[v as usize]
}

fn compress(
    v: u32,
    ancestor: &mut [u32],
    label: &mut [u32],
    semi: &[u32],
    dfs_num: &[u32],
    path: &mut Vec<u32>,
) {
    path.clear();
    let mut u = v;
    while ancestor[u as usize] != UN && ancestor[ancestor[u as usize] as usize] != UN {
        path.push(u);
        u = ancestor[u as usize];
    }
    // 自深向浅回写，等价于递归版「先 compress(ancestor) 再更新自己」。
    while let Some(x) = path.pop() {
        let a = ancestor[x as usize];
        let sa = semi[dfs_num[label[a as usize] as usize] as usize];
        let sx = semi[dfs_num[label[x as usize] as usize] as usize];
        if sa < sx {
            label[x as usize] = label[a as usize];
        }
        ancestor[x as usize] = ancestor[a as usize];
    }
}

/// top-N 支配树泄漏候选（retained 降序，超级根除外）。
pub fn top_retained(g: &Graph, a: &Analysis, top: usize) -> Vec<(u64, u64, u64)> {
    let mut rows: Vec<(u64, u64, u64)> = (1..g.ids.len() as u32)
        .filter(|&i| a.reachable[i as usize])
        .map(|i| {
            (
                g.id_of(i),
                u64::from(g.shallow[i as usize]),
                a.retained[i as usize],
            )
        })
        .collect();
    rows.sort_by(|x, y| y.2.cmp(&x.2).then(y.0.cmp(&x.0)));
    rows.truncate(top);
    rows
}

/// 支配树不变量（§5.5 第 10 步）：idom 必须把可达集连成一棵以超级根为根的树。
pub fn invariants(g: &Graph, a: &Analysis) -> Vec<(&'static str, bool, String)> {
    let mut out = Vec::new();
    let mut ok_tree = true;
    let mut bad = String::new();
    for i in 0..g.ids.len() {
        if !a.reachable[i] {
            if a.idom[i] != UN {
                ok_tree = false;
                bad = format!("不可达节点 {} 竟有支配点", g.ids[i]);
                break;
            }
            continue;
        }
        if i == SUPER as usize {
            continue;
        }
        let p = a.idom[i];
        if p == UN || !a.reachable[p as usize] || a.dfs_num[p as usize] >= a.dfs_num[i] {
            ok_tree = false;
            bad = format!("节点 {} 的 idom 不是 DFS 祖先", g.ids[i]);
            break;
        }
    }
    out.push((
        "idom 构成以超级根为根的树",
        ok_tree,
        if bad.is_empty() {
            format!("{} 可达节点全部挂上", a.reachable_count)
        } else {
            bad
        },
    ));

    // Retained ≥ Shallow；且超级根 retained = 可达集 shallow 之和。
    let ok_ret = (1..g.ids.len()).all(|i| a.retained[i] >= u64::from(g.shallow[i]));
    let sum_reach: u64 = (1..g.ids.len())
        .filter(|&i| a.reachable[i])
        .map(|i| u64::from(g.shallow[i]))
        .sum();
    out.push((
        "retained ≥ shallow ∧ 超级根 = 可达 shallow 和",
        ok_ret && a.retained[0] == sum_reach,
        format!(
            "root_retained={} sum_reachable={}",
            a.retained[0], sum_reach
        ),
    ));

    // 循环引用不导致无限遍历（§12.5 第 3 条）：DFS 数 ≤ 节点数 ⇒ 每个节点只进一次。
    out.push((
        "DFS 每节点仅入一次（环不导致无限遍历）",
        a.dfs_count as usize <= g.ids.len(),
        format!("dfs={} nodes={}", a.dfs_count, g.ids.len()),
    ));
    out
}
