//! §12.3 第 8 项：Reference Path（最近引用路径 + 多解声明）。
//!
//! 口径**逐条抄自** `tests/fixtures/scripts/gen-synthetic-hprof.py::compute_truth`
//! 的 `path_to_root`（第 ① 臂的生成器），否则对账只能比聚合数而不能逐节点比：
//!   * 每层前驱按**对象 id 升序**展开（`graph.rs` 出边按索引排序，这里必须按 id）；
//!   * 样本路径取「层内首个产生它的前驱」⇒ 多解时样本仍唯一；
//!   * 命中的 root 取 **id 最小**的那个（不是遍历首个）；
//!   * 最短路径**条数**按边序列计，超 `PATH_CAP` 记 `PATH_CAP`；
//!   * 不可达返回 `hops = None`（写 0 会被读成「它本身就是根」）。

use std::collections::{HashMap, HashSet};

use crate::graph::Graph;
use crate::graph::SUPER;

pub const PATH_CAP: u64 = 1000;

#[derive(Debug, Clone)]
pub struct Hit {
    pub hops: Option<u64>,
    pub count: u64,
    /// 对象 id 序列，**自身在前、GC Root 在后**（golden 的 `path` 同序）。
    pub ids: Vec<u64>,
}

pub struct PathFinder<'a> {
    g: &'a Graph,
    pred_off: &'a [u64],
    pred_to: &'a [u32],
    reachable: &'a [bool],
    roots: HashSet<u32>,
}

impl<'a> PathFinder<'a> {
    pub fn new(
        g: &'a Graph,
        pred_off: &'a [u64],
        pred_to: &'a [u32],
        reachable: &'a [bool],
    ) -> Self {
        Self {
            g,
            pred_off,
            pred_to,
            reachable,
            roots: g.roots.iter().copied().collect(),
        }
    }

    fn by_id(&self, mut layer: Vec<u32>) -> Vec<u32> {
        layer.sort_by_key(|&i| self.g.ids[i as usize]);
        layer
    }

    pub fn nearest(&self, target: u32) -> Hit {
        if target == SUPER {
            return Hit {
                hops: Some(0),
                count: 1,
                ids: vec![0],
            };
        }
        if !self.reachable[target as usize] {
            return Hit {
                hops: None,
                count: 0,
                ids: Vec::new(),
            };
        }
        if self.roots.contains(&target) {
            return Hit {
                hops: Some(0),
                count: 1,
                ids: vec![self.g.id_of(target)],
            };
        }
        let mut seen: HashSet<u32> = HashSet::new();
        seen.insert(target);
        let mut via: HashMap<u32, u32> = HashMap::new();
        let mut ways: HashMap<u32, u64> = HashMap::new();
        ways.insert(target, 1);
        let mut layer = vec![target];
        let mut depth = 0u64;
        while !layer.is_empty() {
            depth += 1;
            let mut hit_paths = 0u64;
            let mut hit_root: Option<u32> = None;
            let mut root_via: HashMap<u32, u32> = HashMap::new();
            let mut new_ways: HashMap<u32, u64> = HashMap::new();
            for &node in &layer {
                let cnt = ways.get(&node).copied().unwrap_or(0);
                let a = self.pred_off[node as usize] as usize;
                let b = self.pred_off[node as usize + 1] as usize;
                for &p in &self.pred_to[a..b] {
                    if self.roots.contains(&p) {
                        hit_paths = hit_paths.saturating_add(cnt);
                        root_via.entry(p).or_insert(node);
                        if hit_root.is_none_or(|h| self.g.ids[p as usize] < self.g.ids[h as usize])
                        {
                            hit_root = Some(p);
                        }
                    } else if let Some(e) = new_ways.get_mut(&p) {
                        // 同一层的第二个父节点：条数要累加，`via` 仍留首个产生者
                        // （生成器同口径）。只在 `!seen` 分支里 `or_insert(0)` 会让
                        // 菱形汇聚点只算 1 条，H0 上表现为 4 个节点的
                        // `shortest_path_count` 偏小（第 ①/② 臂都是 13，本臂 1）。
                        *e = PATH_CAP.min(*e + cnt);
                    } else if !seen.contains(&p) {
                        seen.insert(p);
                        via.entry(p).or_insert(node);
                        new_ways.insert(p, PATH_CAP.min(cnt));
                    }
                }
            }
            if hit_paths > 0 {
                let hr = hit_root.expect("hit_paths > 0 必然记录了 root");
                let up = root_via[&hr];
                via.insert(hr, up);
                let mut chain = vec![hr];
                let mut cur = hr;
                let mut guard = 0usize;
                while cur != target {
                    cur = *via.get(&cur).expect("回溯断链");
                    chain.push(cur);
                    guard += 1;
                    if guard > self.g.ids.len() {
                        break;
                    }
                }
                chain.reverse();
                return Hit {
                    hops: Some(depth),
                    count: hit_paths.min(PATH_CAP),
                    ids: chain.iter().map(|&i| self.g.id_of(i)).collect(),
                };
            }
            ways = new_ways;
            layer = self.by_id(ways.keys().copied().collect());
        }
        Hit {
            hops: None,
            count: 0,
            ids: Vec::new(),
        }
    }

    /// 支配层级深度（§12.3 第 5 项的旁证）：沿 idom 上溯到超级根的步数。
    pub fn dom_depth(&self, idom: &[u32], target: u32) -> Option<u64> {
        let mut cur = target;
        let mut d = 0u64;
        let mut guard = 0usize;
        while cur != SUPER {
            let p = idom[cur as usize];
            if p == u32::MAX {
                return None;
            }
            cur = p;
            d += 1;
            guard += 1;
            if guard > idom.len() {
                return None;
            }
        }
        Some(d)
    }
}
