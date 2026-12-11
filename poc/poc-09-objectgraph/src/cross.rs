//! 三臂对账（P5 裁定 §2 / JPA-09-004 §12.4）。
//!
//! 第 ① 臂 = `tests/golden/memory/*.yaml`（合成件由生成器按**定义**算出的逐节点
//! Shallow/idom/Retained/hops/path + shapes 结构断言）；第 ② 臂 =
//! `reference/dominator_ref.py` 的 `ref_*` 协议行；第 ③ 臂 = 本 crate。
//!
//! golden 用**手写行解析**而不是引 YAML crate：本轮硬约束是零新增外部依赖，且
//! golden 的版式由 `gen-synthetic-hprof.py` 固定生成（两空格缩进、内联 `[0x..]`
//! 列表），解析器只需覆盖它实际会产出的形状，遇到不认识的结构一律记
//! `NOT_MEASURED` 而不是猜值。

use std::collections::BTreeMap;

use crate::dominator::Analysis;
use crate::graph::{Graph, SUPER};
use crate::paths::PathFinder;

#[derive(Debug, Default, Clone)]
pub struct GoldNode {
    pub id: u64,
    pub label: String,
    pub kind: String,
    pub shallow: u64,
    pub idom: Option<u64>,
    pub idom_label: String,
    pub retained: u64,
    pub reachable: bool,
    pub out_edges: u64,
}

#[derive(Debug, Default, Clone)]
pub struct GoldPath {
    pub id: u64,
    pub hops: Option<u64>,
    pub count: u64,
    pub root_type: String,
    pub path: Vec<u64>,
}

#[derive(Debug, Default)]
pub struct Golden {
    pub path_str: String,
    pub identifier_size: u64,
    pub file_size_bytes: u64,
    pub summary: BTreeMap<String, u64>,
    pub roots_by_type: BTreeMap<String, u64>,
    pub objects: Vec<GoldNode>,
    pub paths: Vec<GoldPath>,
    pub shapes: BTreeMap<String, String>,
}

fn cut(v: &str) -> &str {
    // 去掉行内注释：只认「空格 + #」，`label: "a#b"` 里的 # 不是注释。
    let mut in_q = false;
    for (i, ch) in v.char_indices() {
        match ch {
            '"' => in_q = !in_q,
            '#' if !in_q && i > 0 && v.as_bytes()[i - 1] == b' ' => return v[..i].trim_end(),
            _ => {}
        }
    }
    v.trim()
}

fn unq(v: &str) -> String {
    let t = cut(v);
    t.trim_matches('"').to_string()
}

fn num(v: &str) -> Option<u64> {
    let t = cut(v);
    if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        return u64::from_str_radix(h, 16).ok();
    }
    t.parse::<u64>()
        .ok()
        .or_else(|| t.parse::<i64>().ok().and_then(|x| u64::try_from(x).ok()))
}

fn boolof(v: &str) -> Option<bool> {
    match cut(v) {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn inline_list(v: &str) -> Vec<u64> {
    let t = cut(v);
    let inner = t.trim_start_matches('[').trim_end_matches(']');
    if inner.trim().is_empty() {
        return Vec::new();
    }
    inner.split(',').filter_map(|x| num(x.trim())).collect()
}

fn flush(cur_node: &mut Option<GoldNode>, cur_path: &mut Option<GoldPath>, g: &mut Golden) {
    if let Some(n) = cur_node.take() {
        g.objects.push(n);
    }
    if let Some(p) = cur_path.take() {
        g.paths.push(p);
    }
}

impl Golden {
    pub fn load(path: &str) -> Result<Golden, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
        let mut g = Golden {
            path_str: path.to_string(),
            ..Default::default()
        };
        let mut section = String::new();
        let mut sub = String::new();
        let mut cur_node: Option<GoldNode> = None;
        let mut cur_path: Option<GoldPath> = None;
        for raw in text.lines() {
            if raw.trim().is_empty() || raw.trim_start().starts_with('#') {
                continue;
            }
            let indent = raw.len() - raw.trim_start().len();
            let line = raw.trim();
            if indent == 0 {
                flush(&mut cur_node, &mut cur_path, &mut g);
                sub.clear();
                // 生成器在段名后写了行内注释（`objects:   # 逐节点 …`）：不先剥注释，
                // `v` 非空 ⇒ 整段被当成顶层标量丢掉，表现为「未解析到 objects」。
                let (k, v) = split_kv(cut(line));
                if v.is_empty() {
                    section = k.to_string();
                } else {
                    // 顶层标量（`identifier_size: 8`）：段名与标量都是零缩进，
                    // 不分开判会把「identifier_size: 8」当成一个段名。整段丢掉。
                    section.clear();
                    match k {
                        "identifier_size" => g.identifier_size = num(v).unwrap_or(0),
                        "file_size_bytes" => g.file_size_bytes = num(v).unwrap_or(0),
                        _ => {}
                    }
                }
                continue;
            }
            if indent == 2 && cut(line) == "nodes:" && section == "paths" {
                sub = "nodes".into();
                continue;
            }
            let in_obj = section == "objects";
            let in_path = section == "paths" && sub == "nodes";
            if (in_obj || in_path) && line.starts_with("- ") {
                flush(&mut cur_node, &mut cur_path, &mut g);
                let (k, v) = split_kv(&line[2..]);
                // 条目首键固定是 `- id: N`（生成器写盘顺）。其他开头一律当 id 未知，
                // 后续行也填不回来 ⇒ 对账行会报定位失败，不默默归 0。
                let id = if k == "id" { num(v).unwrap_or(0) } else { 0 };
                if in_obj {
                    cur_node = Some(GoldNode {
                        id,
                        ..Default::default()
                    });
                } else {
                    cur_path = Some(GoldPath {
                        id,
                        ..Default::default()
                    });
                }
                continue;
            }
            let (k, v) = split_kv(line);
            if let Some(n) = cur_node.as_mut() {
                match k {
                    "id" => n.id = num(v).unwrap_or(n.id),
                    "label" => n.label = unq(v),
                    "kind" => n.kind = unq(v),
                    "shallow_bytes" => n.shallow = num(v).unwrap_or(0),
                    "idom" => n.idom = num(v),
                    "idom_label" => n.idom_label = unq(v),
                    "retained_bytes" => n.retained = num(v).unwrap_or(0),
                    "reachable" => n.reachable = boolof(v).unwrap_or(false),
                    "out_edges" => n.out_edges = num(v).unwrap_or(0),
                    _ => {}
                }
                continue;
            }
            if let Some(p) = cur_path.as_mut() {
                match k {
                    "id" => p.id = num(v).unwrap_or(p.id),
                    "hops" => p.hops = num(v),
                    "shortest_path_count" => p.count = num(v).unwrap_or(0),
                    "root_type" => p.root_type = unq(v),
                    "path" => p.path = inline_list(v),
                    _ => {}
                }
                continue;
            }
            match section.as_str() {
                "summary" => {
                    if let Some(x) = num(v) {
                        g.summary.insert(unq(k), x);
                    }
                }
                "roots_by_type" => {
                    if let Some(x) = num(v) {
                        g.roots_by_type.insert(unq(k), x);
                    }
                }
                "shapes" => {
                    g.shapes.insert(unq(k), cut(v).to_string());
                }
                _ => {}
            }
        }
        flush(&mut cur_node, &mut cur_path, &mut g);
        if g.objects.is_empty() && g.paths.is_empty() {
            return Err(format!(
                "{path}: 未解析到 objects/paths（版式与生成器不一致）"
            ));
        }
        Ok(g)
    }
}

fn split_kv(line: &str) -> (&str, &str) {
    match line.find(':') {
        Some(i) => (line[..i].trim(), line[i + 1..].trim()),
        None => (line.trim(), ""),
    }
}

#[derive(Debug, Clone)]
pub struct Row {
    pub id: &'static str,
    pub name: String,
    pub expected: String,
    pub actual: String,
    pub verdict: &'static str,
}

fn row(id: &'static str, name: &str, expected: String, actual: String, ok: bool) -> Row {
    Row {
        id,
        name: name.to_string(),
        expected,
        actual,
        verdict: if ok { "PASS" } else { "FAIL" },
    }
}

/// golden vs Rust 臂。逐节点：Shallow / idom / Retained / reachable / out_edges；
/// 路径：hops / shortest_path_count / 样本路径；再叠 summary 与 shapes 聚合项。
pub fn vs_golden(g: &Graph, a: &Analysis, pf: &PathFinder, gold: &Golden) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut n_shallow_ok = 0usize;
    let mut n_idom_ok = 0usize;
    let mut n_ret_ok = 0usize;
    let mut n_reach_ok = 0usize;
    let mut n_out_ok = 0usize;
    let mut miss = 0usize;
    let mut d_sh = String::new();
    let mut d_idom = String::new();
    let mut d_ret = String::new();
    let mut d_out = String::new();
    for o in &gold.objects {
        let Some(ix) = g.index_of(o.id) else {
            miss += 1;
            continue;
        };
        let i = ix as usize;
        if u64::from(g.shallow[i]) == o.shallow {
            n_shallow_ok += 1;
        } else if d_sh.is_empty() {
            d_sh = format!(
                "；首个差异 {}：golden={} 本臂={}",
                o.label, o.shallow, g.shallow[i]
            );
        }
        let got_idom = if a.reachable[i] && a.idom[i] != u32::MAX {
            Some(g.id_of(a.idom[i]))
        } else {
            None
        };
        // golden 的超级根写成 0；不可达写 `idom: null` ⇒ Option::None。
        let want_idom: Option<u64> = if o.reachable { o.idom } else { None };
        if got_idom == want_idom {
            n_idom_ok += 1;
        } else if d_idom.is_empty() {
            d_idom = format!(
                "；首个差异 {}（id {:#x}）：golden={:?} 本臂={:?}",
                o.label, o.id, want_idom, got_idom
            );
        }
        if a.retained[i] == o.retained {
            n_ret_ok += 1;
        } else if d_ret.is_empty() {
            d_ret = format!(
                "；首个差异 {}：golden={} 本臂={}",
                o.label, o.retained, a.retained[i]
            );
        }
        if a.reachable[i] == o.reachable {
            n_reach_ok += 1;
        }
        if g.out(ix).len() as u64 == o.out_edges {
            n_out_ok += 1;
        } else if d_out.is_empty() {
            d_out = format!(
                "；首个差异 {}：golden={} 本臂={}",
                o.label,
                o.out_edges,
                g.out(ix).len()
            );
        }
    }
    let tot = gold.objects.len();
    let mk = |id: &'static str, name: &str, k: usize, detail: &str| Row {
        id,
        name: name.to_string(),
        expected: tot.to_string(),
        actual: format!(
            "{k}{}",
            if detail.is_empty() {
                String::new()
            } else {
                detail.to_string()
            }
        ),
        verdict: if k == tot && miss == 0 {
            "PASS"
        } else {
            "FAIL"
        },
    };
    rows.push(mk("G-1", "逐节点 Shallow Size 一致", n_shallow_ok, &d_sh));
    rows.push(mk(
        "G-2",
        "逐节点 Immediate Dominator 一致",
        n_idom_ok,
        &d_idom,
    ));
    rows.push(mk("G-3", "逐节点 Retained Size 一致", n_ret_ok, &d_ret));
    rows.push(mk("G-4", "逐节点可达性一致", n_reach_ok, ""));
    rows.push(mk("G-5", "逐节点出边数一致", n_out_ok, &d_out));
    if miss > 0 {
        rows.push(Row {
            id: "G-0",
            name: "golden 节点在图中可定位".into(),
            expected: format!("{tot}"),
            actual: format!("{} 定位失败（golden id 未建节点）", miss),
            verdict: "FAIL",
        });
    }

    // 路径面。
    let mut hops_ok = 0usize;
    let mut cnt_ok = 0usize;
    let mut path_ok = 0usize;
    let mut hop_tot = 0usize;
    for p in &gold.paths {
        let Some(ix) = g.index_of(p.id) else { continue };
        hop_tot += 1;
        let hit = pf.nearest(ix);
        if hit.hops == p.hops {
            hops_ok += 1;
        }
        if p.hops.is_some() && hit.count == p.count {
            cnt_ok += 1;
        }
        if p.hops.is_some() && hit.ids == p.path {
            path_ok += 1;
        }
    }
    let multi = gold.paths.iter().filter(|p| p.count > 1).count();
    let want_cnt = gold.paths.iter().filter(|p| p.hops.is_some()).count();
    rows.push(row(
        "G-6",
        "最近引用路径 hops 一致",
        format!("{hop_tot}"),
        format!("{hops_ok}"),
        hops_ok == hop_tot,
    ));
    rows.push(row(
        "G-7",
        "多解声明 shortest_path_count 一致",
        format!("{want_cnt}（其中同层多解 {multi} 个）"),
        format!("{cnt_ok}"),
        cnt_ok == want_cnt,
    ));
    rows.push(row(
        "G-8",
        "样本路径序列逐 id 一致",
        format!("{want_cnt}"),
        format!("{path_ok}"),
        path_ok == want_cnt,
    ));

    // summary 聚合。
    let mut srows = Vec::new();
    for (k, want) in &gold.summary {
        let got: u64 = match k.as_str() {
            "objects_total" => g.object_count() as u64,
            "instances" => g.stats.instances,
            "object_arrays" => g.stats.obj_arrays,
            "primitive_arrays" => g.stats.prim_arrays,
            "class_dumps" => g.stats.class_dumps,
            "reference_edges" => g.edge_count() as u64,
            "gc_root_records" => g.stats.root_records,
            "gc_root_objects" => g.roots.len() as u64,
            "reachable_objects" => a.reachable_count,
            "unreachable_objects" => a.unreachable_count,
            "shallow_bytes_total" => g.total_shallow(),
            "retained_bytes_super_root" => a.retained[SUPER as usize],
            other => {
                srows.push(Row {
                    id: "G-S",
                    name: format!("summary[{other}]"),
                    expected: want.to_string(),
                    actual: "无对应度量（NOT_MEASURED）".into(),
                    verdict: "NOT_MEASURED",
                });
                continue;
            }
        };
        srows.push(row(
            "G-S",
            &format!("summary[{k}]"),
            want.to_string(),
            got.to_string(),
            got == *want,
        ));
    }
    rows.extend(srows);

    // shapes 结构断言。
    rows.extend(vs_shapes(g, a, gold));
    rows
}

/// 按标签词表取某一形状的对象 id（排除 CLASS_DUMP：`class synth.ChainNode` 只有
/// 一个，混进来会把 10 个链节点数成 1 个的补集）。
fn shape_ids(gold: &Golden, pat: &str) -> Vec<u64> {
    let mut v: Vec<u64> = gold
        .objects
        .iter()
        .filter(|o| o.reachable && o.kind != "class_dump" && o.label.contains(pat))
        .map(|o| o.id)
        .collect();
    v.sort();
    v
}

fn vs_shapes(g: &Graph, a: &Analysis, gold: &Golden) -> Vec<Row> {
    let mut out = Vec::new();
    let chain = |k: &str| gold.shapes.get(k).and_then(|v| num(v));
    let flag = |k: &str| gold.shapes.get(k).and_then(|v| boolof(v));
    // 链式结构：找 chain 类名（golden 的 chain_nodes 条数），按支配深度验「后缀全支配」。
    if let Some(n) = chain("chain_nodes") {
        let chain_ids = shape_ids(gold, "chain-"); // 已按 id 升序
        let ok_len = chain_ids.len() as u64 == n;
        // 取链尾（最后一个），沿 idom 上溯应覆盖整条链后缀。
        let mut ok_dom = true;
        if chain_ids.len() >= 2 {
            let head = chain_ids[0];
            for &t in &chain_ids[1..] {
                if !a.dominates(g, head, t) {
                    ok_dom = false;
                    break;
                }
            }
        }
        let want_head =
            gold.shapes.get("chain_head_idom").map(|s| s.as_str()) == Some("super_root");
        let ok_head = !want_head || a.idom[g.index_of(chain_ids[0]).unwrap_or(0) as usize] == SUPER;
        out.push(row(
            "SH-1",
            "单链：节点数与后缀全支配",
            format!(
                "{n} 节点 / 后缀支配={}",
                gold.shapes
                    .get("chain_suffix_dominated")
                    .map(|s| s.as_str())
                    .unwrap_or("-")
            ),
            format!("{} 节点 / 后缀支配={ok_dom}", chain_ids.len()),
            ok_len && ok_dom && ok_head,
        ));
    }
    if let Some(n) = chain("cycle_nodes") {
        let cyc = shape_ids(gold, "cycle-");
        // 环内任一点删图后其余仍可达 ⇒ 环内互不支配（idom 全在环外）。
        let set: BTreeMap<u64, ()> = cyc.iter().copied().map(|x| (x, ())).collect();
        let ok_outside = cyc.iter().all(|&x| match g.index_of(x) {
            Some(ix) => {
                let d = a.idom[ix as usize];
                d != u32::MAX && !set.contains_key(&g.id_of(d))
            }
            None => false,
        });
        // 期望值取 golden 自己按定义派生的断言（含"有几个环入口"），不是我们猜的
        // `true`：否则第 ① 臂改了夹具、第 ③ 臂还在拿旧语义判 FAIL。
        let want_inside = flag("cycle_no_dominator_inside");
        let want_entries = chain("cycle_entries");
        let got_entries = cyc
            .iter()
            .filter(|&&x| match g.index_of(x) {
                Some(ix) => {
                    let d = a.idom[ix as usize];
                    d == u32::MAX || !set.contains_key(&g.id_of(d))
                }
                None => false,
            })
            .count() as u64;
        let verdict = match want_inside {
            Some(want) if cyc.len() as u64 == n && want == ok_outside => {
                if want_entries.is_some() && want_entries != Some(got_entries) {
                    "FAIL"
                } else {
                    "PASS"
                }
            }
            Some(_) => "FAIL",
            None => "NOT_MEASURED",
        };
        out.push(row(
            "SH-2",
            "循环引用：环内无支配点（断言取自第 ① 臂的定义法结果）",
            format!(
                "{n} 节点 / 环外={:?} / 入口 {:?}",
                want_inside, want_entries
            ),
            format!(
                "{} 节点 / 环外={ok_outside} / 入口={got_entries}",
                cyc.len()
            ),
            verdict == "PASS",
        ));
    }
    if let Some(n) = chain("unreachable_objects") {
        out.push(row(
            "SH-3",
            "不可达对象数（形状断言）",
            n.to_string(),
            a.unreachable_count.to_string(),
            a.unreachable_count == n,
        ));
    }
    if let Some(v) = flag("shared_leaf_retained_equals_shallow") {
        // 共享叶子：被多个父引用 ⇒ 支配者是超级根 ⇒ retained == shallow。
        let mut ok = true;
        let mut seen = 0usize;
        for o in &gold.objects {
            if !o.label.contains("SharedLeaf") || !o.reachable {
                continue;
            }
            seen += 1;
            if let Some(ix) = g.index_of(o.id) {
                if a.retained[ix as usize] != u64::from(g.shallow[ix as usize]) {
                    ok = false;
                }
            }
        }
        out.push(row(
            "SH-4",
            "共享叶子 retained == shallow",
            format!("断言={v} / 命中 {seen} 个"),
            format!("成立={ok} / 命中 {seen}"),
            v == ok,
        ));
    }
    if let Some(n) = chain("tree_nodes") {
        let tn = shape_ids(gold, "TreeNode").len();
        out.push(row(
            "SH-5",
            "树形引用节点数",
            n.to_string(),
            tn.to_string(),
            tn as u64 == n,
        ));
    }
    out
}

/// 与 `dominator_ref.py --brute-max` 同阈值（O(V²E) 只能跑小图）。
pub const BRUTE_MAX: u64 = 4000;

/// ref 臂（`ref_*` 协议行）vs Rust 臂的聚合对照。
pub fn vs_ref(g: &Graph, a: &Analysis, refrows: &BTreeMap<String, u64>) -> Vec<Row> {
    let mut out = Vec::new();
    let mut mine: BTreeMap<&str, u64> = BTreeMap::new();
    mine.insert("identifier_size", g.idsize as u64);
    mine.insert("object_count", g.object_count() as u64);
    // 第 ② 臂的 `ref_reference_edge_count` 是 **dump 里声明的引用槽位数**（含指向
    // 不在本 dump 中的对象的悬空引用），本臂的 `edge_count()` 只数**建到图上**的边。
    // 两者差 = `dangling_edges`。真实 dump 上这个差是实打实的（GD-P10：595 条），
    // 直接拿 resolved 去比 raw 会被读成「本臂少建了 595 条边」。所以按 raw 对齐，
    // 并把 resolved / dangling 各自另键给出，让报告能分开看两个数。
    mine.insert(
        "reference_edge_count",
        g.edge_count() as u64 + g.stats.dangling_edges,
    );
    mine.insert("reference_edge_resolved", g.edge_count() as u64);
    mine.insert("reference_edge_dangling", g.stats.dangling_edges);
    mine.insert("root_count", g.roots.len() as u64);
    mine.insert("root_record_count", g.stats.root_records);
    mine.insert("reachable_object_count", a.reachable_count);
    mine.insert("unreachable_object_count", a.unreachable_count);
    mine.insert("total_shallow_bytes", g.total_shallow());
    mine.insert(
        "total_retained_bytes",
        a.retained[crate::graph::SUPER as usize],
    );
    mine.insert("dominator_tree_edges", a.dom_children_to.len() as u64);
    mine.insert(
        "unresolved_layout_instances",
        g.stats.unresolved_layout_instances,
    );
    mine.insert("weak_edge_count", g.stats.weak_first_edges);
    let inv = crate::dominator::invariants(g, a);
    mine.insert("invariants_ok", u64::from(inv.iter().all(|(_, ok, _)| *ok)));
    // 定义法兜底：与 ref 的 `--brute-max`（默认 4000）同阈值，两边同时 SKIPPED
    // 才算口径一致；只有一边跑就是拿不可比的两组数冒充对照。
    if a.dfs_count <= BRUTE_MAX {
        let bid = crate::selftest::brute_idom(g);
        let nodes = 1u64 + bid.iter().skip(1).filter(|x| x.is_some()).count() as u64;
        let mut mism = 0u64;
        // i 同时下标 reachable / idom / brute_idom 三个数组，改成三路 zip 反而更难核对
        // 下标对齐（支配点比较的错位是静默错误），故按 graph.rs 前缀和的同口径 allow。
        #[allow(clippy::needless_range_loop)]
        for i in 1..g.ids.len() {
            if !a.reachable[i] {
                continue;
            }
            let lt = if a.idom[i] == crate::dominator::UN {
                None
            } else {
                Some(a.idom[i])
            };
            if lt != bid[i] {
                mism += 1;
            }
        }
        mine.insert("bruteforce_nodes", nodes);
        mine.insert("bruteforce_mismatches", mism);
    }
    for (k, want) in refrows {
        let Some(name) = k.strip_prefix("ref_") else {
            continue;
        };
        match mine.get(name) {
            Some(got) => out.push(row(
                "X-REF",
                &format!("聚合对照 {k}"),
                want.to_string(),
                got.to_string(),
                got == want,
            )),
            None => out.push(Row {
                id: "X-REF",
                name: format!("聚合对照 {k}"),
                expected: want.to_string(),
                actual: "本臂未产出（NOT_MEASURED）".into(),
                verdict: "NOT_MEASURED",
            }),
        }
    }
    out
}

pub fn parse_ref_rows(text: &str) -> BTreeMap<String, u64> {
    let mut m = BTreeMap::new();
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("ref_") {
            // 协议行是 `ref_<name>|<value>`（`|` 分隔，不是 `=`）：写错分隔符会
            // 一条都收不上来，对照表全空却仍然"零差异"通过。
            if let Some((k, v)) = rest.split_once('|') {
                if let Some(x) = num(v) {
                    m.insert(format!("ref_{k}"), x);
                }
            }
        }
    }
    m
}

/// 第 ② 臂的逐节点行（`ref_node|id,shallow,retained,idom,hops,paths`）。
///
/// 聚合数只能证明「总量对得上」，证明不了「每个对象的支配者对得上」——两臂各自
/// 错一半正好抵销（P4 §5.3 的教训）。§12.4 的六项对照里有四项是逐节点量，必须
/// 用这张表比。
#[derive(Debug, Clone, Default)]
pub struct RefNode {
    pub shallow: u64,
    pub retained: u64,
    pub idom: Option<u64>,
    pub hops: Option<u64>,
    pub paths: u64,
}

pub fn parse_ref_nodes(text: &str) -> BTreeMap<u64, RefNode> {
    let mut m = BTreeMap::new();
    for line in text.lines() {
        let Some(rest) = line.trim().strip_prefix("ref_node|") else {
            continue;
        };
        let mut it = rest.split(',');
        let (Some(id), Some(sh), Some(ret)) = (
            it.next().and_then(num),
            it.next().and_then(num),
            it.next().and_then(num),
        ) else {
            continue;
        };
        let idom = it.next().and_then(num);
        let hops = it.next().and_then(num);
        let paths = it.next().and_then(num).unwrap_or(0);
        m.insert(
            id,
            RefNode {
                shallow: sh,
                retained: ret,
                idom,
                hops,
                paths,
            },
        );
    }
    m
}

/// 逐节点对照（第 ② 臂 ↔ 第 ③ 臂），按字段汇总差异并把首个不一致样本写进 `actual`。
pub fn vs_ref_nodes(
    g: &Graph,
    a: &Analysis,
    pf: &PathFinder,
    nodes: &BTreeMap<u64, RefNode>,
) -> Vec<Row> {
    let mut out = Vec::new();
    if nodes.is_empty() {
        out.push(Row {
            id: "X-NODE",
            name: "逐节点对照（第 ② 臂 --nodes）".into(),
            expected: "ref_node 行非空".into(),
            actual: "第 ② 臂未产出逐节点行（NOT_RUN）".into(),
            verdict: "NOT_RUN",
        });
        return out;
    }
    let mut miss = 0u64;
    let (mut d_sh, mut d_ret, mut d_idom, mut d_hop, mut d_cnt) = (0u64, 0u64, 0u64, 0u64, 0u64);
    let mut first = String::new();
    for (id, r) in nodes {
        let Some(ix) = g.index_of(*id) else {
            miss += 1;
            if first.is_empty() {
                first = format!("ref 节点 {id:#x} 在本臂无节点");
            }
            continue;
        };
        let sh = u64::from(g.shallow[ix as usize]);
        let ret = a.retained[ix as usize];
        let idom = if a.reachable[ix as usize] && a.idom[ix as usize] != crate::dominator::UN {
            Some(g.id_of(a.idom[ix as usize]))
        } else {
            None
        };
        let hit = pf.nearest(ix);
        for (name, want, got) in [
            ("shallow", r.shallow, sh),
            ("retained", r.retained, ret),
            ("idom", r.idom.unwrap_or(u64::MAX), idom.unwrap_or(u64::MAX)),
            (
                "hops",
                r.hops.unwrap_or(u64::MAX),
                hit.hops.unwrap_or(u64::MAX),
            ),
            ("paths", r.paths, hit.count),
        ] {
            let bad = want != got;
            match name {
                "shallow" => d_sh += u64::from(bad),
                "retained" => d_ret += u64::from(bad),
                "idom" => d_idom += u64::from(bad),
                "hops" => d_hop += u64::from(bad),
                _ => d_cnt += u64::from(bad),
            }
            if bad && first.is_empty() {
                first = format!("{name} 首个差异 @{id:#x}：ref={want} 本臂={got}");
            }
        }
    }
    let n = nodes.len() as u64;
    let detail = if first.is_empty() {
        format!("{n} 节点 × 5 字段全等")
    } else {
        first
    };
    out.push(row(
        "X-NODE",
        "逐节点 shallow",
        n.to_string(),
        format!("差异 {d_sh}；{detail}"),
        d_sh == 0,
    ));
    out.push(row(
        "X-NODE",
        "逐节点 retained",
        n.to_string(),
        format!("差异 {d_ret}"),
        d_ret == 0,
    ));
    out.push(row(
        "X-NODE",
        "逐节点 idom",
        n.to_string(),
        format!("差异 {d_idom}"),
        d_idom == 0,
    ));
    out.push(row(
        "X-NODE",
        "逐节点 hops（含 null 语义）",
        n.to_string(),
        format!("差异 {d_hop}"),
        d_hop == 0,
    ));
    out.push(row(
        "X-NODE",
        "逐节点最短路径条数",
        n.to_string(),
        format!("差异 {d_cnt}"),
        d_cnt == 0,
    ));
    out.push(row(
        "X-NODE",
        "ref 节点在本臂全部可定位",
        n.to_string(),
        format!("未建节点 {miss}"),
        miss == 0,
    ));
    out
}
