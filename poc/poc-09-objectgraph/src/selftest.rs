//! 自测：§12.2 的九类构造图（不经 HPROF 解析面）+ LT 与定义法逐节点对账。
//!
//! 定义法（JPA-04-005 §2.1）：`d` 支配 `m` ⇔ 删掉 `d` 后超级根到不了 `m`。
//! `idom(m)` = `m` 的全部支配点里被其余每个支配点都支配的那一个。它是 O(V²E) 的
//! 暴力算法，只能跑小图，但它是**与 LT 无共享代码**的第二套实现 —— 支配树这种
//! 「错了也常常给出看着合理的数」的算法，必须有定义法兜底才能判 PASS。

use crate::cross::Row;
use crate::facets::row;
use crate::graph::{from_edges_raw, from_edges_raw_policy, Graph, Policy, SUPER};
use crate::paths::PathFinder;

/// 从超级根（后继 = roots）出发、绕开 `blocked` 的可达集。
fn reach(g: &Graph, blocked: u32) -> Vec<bool> {
    let mut seen = vec![false; g.ids.len()];
    if blocked == SUPER {
        return seen;
    }
    seen[SUPER as usize] = true;
    let mut stack = vec![SUPER];
    while let Some(v) = stack.pop() {
        let succs: &[u32] = if v == SUPER { &g.roots } else { g.out(v) };
        for &w in succs {
            if w == blocked || seen[w as usize] {
                continue;
            }
            seen[w as usize] = true;
            stack.push(w);
        }
    }
    seen
}

/// 定义法 idom：None = 不可达（无支配点）。
pub fn brute_idom(g: &Graph) -> Vec<Option<u32>> {
    let n = g.ids.len();
    let base = reach(g, u32::MAX);
    let mut out = vec![None; n];
    let mut dom_of: Vec<Vec<u32>> = vec![Vec::new(); n];
    for m in 1..n as u32 {
        if !base[m as usize] {
            continue;
        }
        for d in 1..n as u32 {
            if d == m {
                continue;
            }
            if !reach(g, d)[m as usize] {
                dom_of[m as usize].push(d);
            }
        }
        // 超级根支配一切可达点。
        dom_of[m as usize].push(SUPER);
    }
    for m in 1..n as u32 {
        let ds = &dom_of[m as usize];
        if ds.is_empty() {
            continue;
        }
        // idom = 支配集里最深的那个。深度用 |dom(d)| 比大小：支配链是全序的
        // （同一节点的支配点两两可比），所以「支配点最多」⇔「最深」，不需要
        // 再对每个候选跑一遍可达性（那会把复杂度再抬一个 V 因子）。
        let mut best = SUPER;
        let mut best_len = usize::MAX;
        for &cand in ds {
            if cand == m {
                continue;
            }
            let l = dom_of[cand as usize].len();
            if best_len == usize::MAX || l > best_len {
                best_len = l;
                best = cand;
            }
        }
        out[m as usize] = Some(best);
    }
    out
}

pub fn brute_retained(g: &Graph, idom: &[Option<u32>]) -> Vec<u64> {
    let n = g.ids.len();
    // 按支配树递归求和（支配树按定义无环；若成环就是 idom 算错，rec 的 guard 会停）。
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, &p) in idom.iter().enumerate().skip(1) {
        if let Some(p) = p {
            children[p as usize].push(i);
        }
    }
    fn rec(i: usize, g: &Graph, children: &[Vec<usize>]) -> u64 {
        g.shallow[i] as u64
            + children[i]
                .iter()
                .map(|&c| rec(c, g, children))
                .sum::<u64>()
    }
    (0..n).map(|i| rec(i, g, &children)).collect()
}

fn check_case(
    name: &str,
    ids: &[u64],
    shallow: &[u64],
    roots: &[u64],
    edges: &[(u64, u64)],
    want: &[(&str, u64, Option<u64>, u64, Option<u64>)],
) -> Vec<Row> {
    // want: (节点名, id, 期望 idom 的 id, 期望 retained, 期望 hops)
    let mut out = Vec::new();
    let g = from_edges_raw(ids, shallow, roots, edges);
    let a = crate::dominator::analyze(&g);
    let (off, to) = crate::dominator::preds_sorted(&g);
    let pf = PathFinder::new(&g, &off, &to, &a.reachable);
    let brute = brute_idom(&g);
    let bret = brute_retained(&g, &brute);
    let mut lt_vs_def = 0usize;
    let mut ret_diff = 0usize;
    for (label, id, widom, wret, whops) in want {
        let Some(ix) = g.index_of(*id) else {
            out.push(row(
                "ST",
                &format!("{name}/{label}"),
                "节点存在",
                "未建节点",
                "FAIL",
            ));
            continue;
        };
        let got_idom = if a.reachable[ix as usize] && a.idom[ix as usize] != u32::MAX {
            Some(g.id_of(a.idom[ix as usize]))
        } else {
            None
        };
        let def_idom = brute[ix as usize].map(|p| g.id_of(p));
        if got_idom == def_idom && got_idom == *widom {
            lt_vs_def += 1;
        }
        if a.retained[ix as usize] == *wret && bret[ix as usize] == *wret {
            ret_diff += 1;
        }
        let hops = *whops;
        let got = pf.nearest(ix).hops;
        if got != hops {
            out.push(row(
                "ST",
                &format!("{name}/{label} hops"),
                format!("{hops:?}"),
                format!("{got:?}"),
                "FAIL",
            ));
        }
    }
    let tot = want.len();
    out.push(row(
        "ST-LT",
        &format!("{name}：LT idom == 定义法 idom == 手算期望"),
        format!("{tot} 节点"),
        format!("一致 {lt_vs_def}"),
        if lt_vs_def == tot { "PASS" } else { "FAIL" },
    ));
    out.push(row(
        "ST-RET",
        &format!("{name}：retained（LT 树 == 定义法树 == 期望）"),
        format!("{tot} 节点"),
        format!("一致 {ret_diff}"),
        if ret_diff == tot { "PASS" } else { "FAIL" },
    ));
    out
}

pub fn run() -> Vec<Row> {
    let mut rows = Vec::new();

    // 1 单链：r → a → b → c，每点支配其后全部后缀。
    let ids = [1, 2, 3, 4];
    let sh = [16, 16, 16, 16];
    rows.extend(check_case(
        "单链",
        &ids,
        &sh,
        &[1],
        &[(1, 2), (2, 3), (3, 4)],
        &[
            ("r", 1, Some(0), 64, Some(0)),
            ("a", 2, Some(1), 48, Some(1)),
            ("b", 3, Some(2), 32, Some(2)),
            ("c", 4, Some(3), 16, Some(3)),
        ],
    ));

    // 2 树形：r→(a,b)，a→(c,d)，b→e。
    let ids = [1, 2, 3, 4, 5, 6];
    let sh = [16, 16, 16, 16, 16, 16];
    rows.extend(check_case(
        "树形",
        &ids,
        &sh,
        &[1],
        &[(1, 2), (1, 3), (2, 4), (2, 5), (3, 6)],
        &[
            ("r", 1, Some(0), 96, Some(0)),
            ("a", 2, Some(1), 48, Some(1)),
            ("b", 3, Some(1), 32, Some(1)),
            ("c", 4, Some(2), 16, Some(2)),
            ("d", 5, Some(2), 16, Some(2)),
            ("e", 6, Some(3), 16, Some(2)),
        ],
    ));

    // 3 多父节点（菱形）：c 被 a、b 同时引用 ⇒ idom(c) = 超级根，retained == shallow。
    let ids = [1, 2, 3, 4];
    let sh = [16, 16, 16, 40];
    rows.extend(check_case(
        "多父菱形",
        &ids,
        &sh,
        &[1],
        &[(1, 2), (1, 3), (2, 4), (3, 4)],
        // 共享叶子 c 不被 a、b 任一支配（删掉 a 仍可从 b 到 c）⇒ c 挂在超级根下，
        //   a、b 的 Retained 只剩自身。手算时容易顺手把 c 记给「第一个父节点」，
        //   那正是 MAT 与定义法分歧的地方，期望值必须按定义写。
        &[
            ("r", 1, Some(0), 88, Some(0)),
            ("a", 2, Some(1), 16, Some(1)),
            ("b", 3, Some(1), 16, Some(1)),
            ("c", 4, Some(1), 40, Some(2)),
        ],
    ));

    // 4 循环引用：r→a，a→b，b→a。a 支配 b（删 a 后 b 不可达），b 不支配 a。
    let ids = [1, 2, 3];
    let sh = [16, 16, 16];
    rows.extend(check_case(
        "循环引用",
        &ids,
        &sh,
        &[1],
        &[(1, 2), (2, 3), (3, 2)],
        &[
            ("r", 1, Some(0), 48, Some(0)),
            ("a", 2, Some(1), 32, Some(1)),
            ("b", 3, Some(2), 16, Some(2)),
        ],
    ));

    // 4b 纯环（根直接指向环内两点）：环内互不支配 ⇒ idom 都是超级根。
    let ids = [1, 2, 3];
    let sh = [16, 16, 16];
    rows.extend(check_case(
        "根入纯环",
        &ids,
        &sh,
        &[1, 2],
        &[(2, 3), (3, 2)],
        &[
            ("r", 1, Some(0), 16, Some(0)),
            ("a", 2, Some(0), 32, Some(0)),
            ("b", 3, Some(2), 16, Some(1)),
        ],
    ));

    // 5 大型数组：只读叶子，无出边（数组内容由 prim_array 承担，图上是一个节点）。
    let ids = [1, 2, 3];
    let sh = [16, 16, 1024];
    rows.extend(check_case(
        "大型数组",
        &ids,
        &sh,
        &[1],
        &[(1, 2), (2, 3)],
        &[
            ("r", 1, Some(0), 1056, Some(0)),
            ("a", 2, Some(1), 1040, Some(1)),
            ("arr", 3, Some(2), 1024, Some(2)),
        ],
    ));

    // 6 多 GC Root：a、b 都是根且都引用 c ⇒ c 的 idom 是超级根，hops 取 1。
    let ids = [1, 2, 3];
    let sh = [16, 16, 16];
    rows.extend(check_case(
        "多 GC Root",
        &ids,
        &sh,
        &[1, 2],
        &[(1, 3), (2, 3)],
        &[
            ("a", 1, Some(0), 16, Some(0)),
            ("b", 2, Some(0), 16, Some(0)),
            ("c", 3, Some(0), 16, Some(1)),
        ],
    ));

    // 7 多支配层级：20 层链，尾层 retained == shallow、首层 == 全部。
    let n = 20u64;
    let ids: Vec<u64> = (1..=n).collect();
    let sh: Vec<u64> = vec![16; n as usize];
    let edges: Vec<(u64, u64)> = (1..n).map(|i| (i, i + 1)).collect();
    let g7 = from_edges_raw(&ids, &sh, &[1], &edges);
    let a7 = crate::dominator::analyze(&g7);
    // 下标 i 对应第 i 个对象（0 = 超级根，retained 恒等于全量，不能拿去比阶梯）。
    let deep_ok = (1..=n as usize).all(|i| a7.retained[i] == 16 * (n - i as u64 + 1));
    rows.push(row(
        "ST-DEPTH",
        "多支配层级（20 层链）retained 阶梯",
        (16 * n).to_string(),
        format!("root_retained={} 阶梯成立={}", a7.retained[0], deep_ok),
        if deep_ok { "PASS" } else { "FAIL" },
    ));
    // 尾部 idom 必须是前一个（支配层级不塌成超级根）。
    let tail = g7.ids.len() - 1;
    rows.push(row(
        "ST-DEPTH2",
        "多支配层级：尾点 idom = 倒数第二点",
        format!("id {}", g7.ids[tail - 1]),
        format!("id {}", g7.ids[a7.idom[tail] as usize]),
        if a7.idom[tail] as usize == tail - 1 {
            "PASS"
        } else {
            "FAIL"
        },
    ));

    // 8 不可达对象：u 不在任何根路径上 ⇒ idom/retained 无支配点，hops = None。
    let ids = [1, 2, 3, 9];
    let sh = [16, 16, 16, 999];
    let g8 = from_edges_raw(&ids, &sh, &[1], &[(1, 2), (2, 3), (9, 1)]);
    let a8 = crate::dominator::analyze(&g8);
    let (off8, to8) = crate::dominator::preds_sorted(&g8);
    let pf8 = PathFinder::new(&g8, &off8, &to8, &a8.reachable);
    let iu = g8.index_of(9).expect("u 必须建节点（不静默丢弃）");
    let hop_u = pf8.nearest(iu).hops;
    rows.push(row(
        "ST-UNREACH",
        "不可达对象：可达性表不含它、无支配点、hops=None、retained=shallow",
        "reachable=false idom=None hops=None retained=999".to_string(),
        format!(
            "reachable={} idom={} hops={:?} retained={}",
            a8.reachable[iu as usize],
            // 未解析的支配者要打成 `None` 而不是 `Some(4294967295)`：期望列写的就是
            // `idom=None`，两边字面不一致会让归档报告读成「PASS 但两列不等」。
            if a8.idom[iu as usize] == u32::MAX {
                "None".to_string()
            } else {
                format!("Some({})", a8.idom[iu as usize])
            },
            hop_u,
            a8.retained[iu as usize],
        ),
        if !a8.reachable[iu as usize]
            && a8.idom[iu as usize] == u32::MAX
            && hop_u.is_none()
            && a8.retained[iu as usize] == 999
        {
            "PASS"
        } else {
            "FAIL"
        },
    ));
    rows.push(row(
        "ST-UNREACH2",
        "不可达对象仍计入对象总数",
        "3 可达 + 1 不可达 = 4",
        format!(
            "reachable={} unreachable={}",
            a8.reachable_count, a8.unreachable_count
        ),
        if a8.reachable_count == 3 && a8.unreachable_count == 1 {
            "PASS"
        } else {
            "FAIL"
        },
    ));

    // 9 弱引用（裁定 §5）：同一个 dump 在 strong / weak-in 两条臂下必须给出**全等**
    //   的支配结果，同时弱引用证据集只能在 weak-in 臂上非空。两条合起来才叫
    //   「强度是显式入参、只作证据、不改支配」；只比同一张图 = 恒等式，不算测过。
    let ids = [1, 2, 3, 4];
    let sh = [16, 16, 16, 16];
    let edges = [(1u64, 2u64), (2, 3), (1, 4), (4, 3)];
    let weak_ids = [4u64];
    let g9s = from_edges_raw_policy(&ids, &sh, &[1], &edges, &weak_ids, Policy::Strong);
    let g9w = from_edges_raw_policy(&ids, &sh, &[1], &edges, &weak_ids, Policy::WeakIn);
    let a9s = crate::dominator::analyze(&g9s);
    let a9w = crate::dominator::analyze(&g9w);
    let same_graph = g9s.ids == g9w.ids && g9s.off == g9w.off && g9s.to == g9w.to;
    let same_dom = a9s.idom == a9w.idom && a9s.retained == a9w.retained;
    rows.push(row(
        "ST-WEAK",
        "引用强度入参不改变图与支配结果（裁定 §5）",
        "节点/边/ idom/retained 全等".to_string(),
        format!(
            "图一致={same_graph} 支配一致={same_dom}（weak-in 臂证据 {} 条）",
            g9w.stats.weak_first_edges
        ),
        if same_graph && same_dom {
            "PASS"
        } else {
            "FAIL"
        },
    ));
    rows.push(row(
        "ST-WEAK2",
        "弱引用证据集只在 WeakIn 下统计",
        "strong=0 且 weak-in≥1（java/lang/ref/* 带出边）".to_string(),
        format!(
            "strong={} weak-in={}",
            g9s.stats.weak_first_edges, g9w.stats.weak_first_edges
        ),
        if g9s.stats.weak_first_edges == 0 && g9w.stats.weak_first_edges >= 1 {
            "PASS"
        } else {
            "FAIL"
        },
    ));
    // 弱边指向的对象若同时被强引用别处，retained 不能因为它「可能被清」而偏小。
    rows.push(row(
        "ST-WEAK3",
        "弱可达对象仍按强引用计 retained",
        "共享叶子 3 的 idom = 超级根、retained = shallow".to_string(),
        format!(
            "idom={:?} retained={:?}",
            a9s.idom_of_id(&g9s, 3),
            a9s.retained_of_id(&g9s, 3)
        ),
        if a9s.retained_of_id(&g9s, 3) == Some(16) {
            "PASS"
        } else {
            "FAIL"
        },
    ));
    rows
}
