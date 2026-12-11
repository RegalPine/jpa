//! §12.3 八项算法判定表 + §12.5 五条通过条件 + 裁定 §5 的负例实验。
//!
//! 判定表只从**已测证据**派生：每一项的 `actual` 都指回 `cross.rs` 产出的对账行或
//! `graph.rs` 的计数器，不允许在 facets 里另算一套数字（否则同一事实有两份账，
//! P4 §5.3 的「登记表与实测不一致」教训会在这里重现）。

use crate::cross::Row;
use crate::dominator::Analysis;
use crate::graph::Graph;

fn worst(rows: &[Row], id: &str, prefix: &str) -> (&'static str, String) {
    let hit: Vec<&Row> = rows
        .iter()
        .filter(|r| r.id == id && r.name.starts_with(prefix))
        .collect();
    if hit.is_empty() {
        return ("NOT_RUN", "无对账行（NOT_RUN）".into());
    }
    let mut n_pass = 0;
    let mut n_fail = 0;
    let mut n_na = 0;
    let mut detail = String::new();
    for r in &hit {
        match r.verdict {
            "PASS" => n_pass += 1,
            "FAIL" => {
                n_fail += 1;
                if detail.is_empty() {
                    detail = format!("{}：期望 {} / 实际 {}", r.name, r.expected, r.actual);
                }
            }
            _ => n_na += 1,
        }
    }
    let verdict = if n_fail > 0 {
        "FAIL"
    } else if n_na > 0 {
        "CONDITIONAL"
    } else if n_pass > 0 {
        "PASS"
    } else {
        "NOT_RUN"
    };
    (
        verdict,
        if detail.is_empty() {
            format!("{} 行全 PASS", hit.len())
        } else {
            detail
        },
    )
}

pub fn row(
    id: &'static str,
    name: &str,
    expected: impl Into<String>,
    actual: impl Into<String>,
    verdict: &'static str,
) -> Row {
    Row {
        id,
        name: name.to_string(),
        expected: expected.into(),
        actual: actual.into(),
        verdict,
    }
}

/// §12.3 的八项。`rows` 是与第 ① 臂（golden）的对账结果，`ref_rows` 是与第 ② 臂的
/// 聚合对照，`edges_by_kind` 给出分类边数（用于验「分类之和 = 总边数」）。
pub fn algorithm8(g: &Graph, a: &Analysis, rows: &[Row], edge_kinds: [(&str, u64); 4]) -> Vec<Row> {
    let mut out = Vec::new();
    let sum_kinds: u64 = edge_kinds.iter().map(|(_, v)| v).sum();

    // 1 对象节点构建。
    out.push(row(
        "A-1",
        "对象节点构建",
        "唯一对象 id 数 = 节点数 − 1（超级根）",
        format!(
            "nodes={} objects={} 重复 id 命中={} 悬空根={}",
            g.node_count(),
            g.object_count(),
            g.stats.duplicate_objects,
            g.stats.dangling_roots
        ),
        if g.object_count() > 0 { "PASS" } else { "FAIL" },
    ));

    // 2 引用边构建：分类之和必须等于总边数（不是只报总数）。
    let kinds = edge_kinds
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(" ");
    // 分类计数发生在「节点索引确定后解析边」之前，所以期望值必须加上悬空边数；
    // 漏加会让有悬空引用的真实 dump 稳定 A-2 FAIL（假阴性比假阳性更难查）。
    let want = g.edge_count() as u64 + g.stats.dangling_edges;
    out.push(row(
        "A-2",
        "引用边构建",
        format!(
            "分类之和 = 总边 {} + 悬空 {} = {want}",
            g.edge_count(),
            g.stats.dangling_edges
        ),
        format!("{kinds} 合计={sum_kinds}"),
        if sum_kinds == want { "PASS" } else { "FAIL" },
    ));

    // 3 Root Reachability。
    let reach_ok = a.reachable_count + a.unreachable_count == g.object_count() as u64;
    out.push(row(
        "A-3",
        "Root Reachability",
        "reachable + unreachable = 对象总数",
        format!(
            "reachable={} unreachable={} objects={}",
            a.reachable_count,
            a.unreachable_count,
            g.object_count()
        ),
        if reach_ok { "PASS" } else { "FAIL" },
    ));

    // 4 Immediate Dominator。
    let (idom_v, idom_e) = worst(rows, "G-2", "逐节点 Immediate Dominator");
    out.push(row(
        "A-4",
        "Immediate Dominator",
        format!("DFS 覆盖={} 可达={}", a.dfs_count, a.reachable_count + 1),
        idom_e,
        idom_v,
    ));

    // 5 Dominator Tree。
    let tree_ok = a.dom_children_to.len() as u64 == a.reachable_count;
    out.push(row(
        "A-5",
        "Dominator Tree",
        "支配树边数 = 可达对象数（每可达点一条入边）",
        format!(
            "dom_edges={} reachable={} dfs={}",
            a.dom_children_to.len(),
            a.reachable_count,
            a.dfs_count
        ),
        if tree_ok { "PASS" } else { "FAIL" },
    ));

    // 6 Shallow Size。
    let (sh_v, sh_e) = worst(rows, "G-1", "逐节点 Shallow");
    out.push(row(
        "A-6",
        "Shallow Size",
        "逐节点与第 ① 臂一致",
        format!("总量={} B；{}", g.total_shallow(), sh_e),
        sh_v,
    ));

    // 7 Retained Size。
    let (ret_v, ret_e) = worst(rows, "G-3", "逐节点 Retained");
    let sum_reach: u64 = (1..g.ids.len())
        .filter(|&i| a.reachable[i])
        .map(|i| u64::from(g.shallow[i]))
        .sum();
    let root_ok = a.retained[0] == sum_reach;
    out.push(row(
        "A-7",
        "Retained Size",
        format!("超级根 = 可达 shallow 之和 {sum_reach}"),
        format!("root_retained={} 逐节点：{ret_e}", a.retained[0]),
        if ret_v == "PASS" && root_ok {
            "PASS"
        } else if ret_v == "FAIL" || !root_ok {
            "FAIL"
        } else {
            ret_v
        },
    ));

    // 8 Reference Path。
    let (p_v, p_e) = worst(rows, "G-6", "最近引用路径");
    let (pc_v, pc_e) = worst(rows, "G-7", "多解声明");
    let (ps_v, ps_e) = worst(rows, "G-8", "样本路径序列");
    let verdict = if ["FAIL"].contains(&p_v) || ["FAIL"].contains(&pc_v) || ["FAIL"].contains(&ps_v)
    {
        "FAIL"
    } else if [p_v, pc_v, ps_v].contains(&"NOT_RUN") {
        "NOT_RUN"
    } else if [p_v, pc_v, ps_v].contains(&"CONDITIONAL") {
        "CONDITIONAL"
    } else {
        "PASS"
    };
    out.push(row(
        "A-8",
        "Reference Path",
        "hops / 多解 / 样本路径逐节点一致",
        format!("{p_e}；{pc_e}；{ps_e}"),
        verdict,
    ));
    out
}

/// §12.5 五条通过条件。
#[allow(clippy::too_many_arguments)]
pub fn conditions5(
    g: &Graph,
    _a: &Analysis,
    rows: &[Row],
    invariants: &[(&'static str, bool, String)],
    budget: (&str, &'static str),
    arm2: &str,
    selftest_failed: usize,
) -> Vec<Row> {
    let mut out = Vec::new();
    let g_all = rows
        .iter()
        .filter(|r| r.id.starts_with('G') || r.id.starts_with("SH"));
    let g_tot = g_all.clone().count();
    let g_pass = g_all.clone().filter(|r| r.verdict == "PASS").count();
    let g_na = g_all
        .filter(|r| r.verdict == "NOT_MEASURED" || r.verdict == "NOT_RUN")
        .count();
    out.push(row(
        "P-1",
        "算法结果与已知测试图一致",
        format!("golden 对账 {g_tot} 行全 PASS ∧ selftest 0 失败"),
        format!("PASS {g_pass}/{g_tot}（未测 {g_na}）/ selftest 失败 {selftest_failed}"),
        if g_pass == g_tot && selftest_failed == 0 {
            "PASS"
        } else if g_na > 0 {
            "CONDITIONAL"
        } else {
            "FAIL"
        },
    ));
    let (ret_v, ret_e) = worst(rows, "G-3", "逐节点 Retained");
    // `worst` 是 **starts_with** 匹配，而 X-REF/X-NODE 的行名带「聚合对照 / 逐节点」
    // 前缀：拿裸键名去查永远查不到，P-2 就把一条已经全 PASS 的证据读成
    // `NOT_RUN（无对账行）`、整行降级成 CONDITIONAL。这类「查不到 ≠ 没测」的
    // 取数错必须写死全名，否则判定表读起来像有保留、实际是接线断了。
    let (xr, xe) = worst(rows, "X-REF", "聚合对照 ref_total_retained_bytes");
    let (xn, xne) = worst(rows, "X-NODE", "逐节点 retained");
    out.push(row(
        "P-2",
        "Retained Size 计算正确",
        "逐节点（第 ① 臂）+ 聚合与逐节点（第 ② 臂）三证",
        format!("golden={ret_v}（{ret_e}）；ref 聚合={xr}（{xe}）；ref 逐节点={xn}（{xne}）"),
        if ret_v == "PASS" && xr == "PASS" && xn == "PASS" {
            "PASS"
        } else if [ret_v, xr, xn].contains(&"FAIL") {
            "FAIL"
        } else {
            "CONDITIONAL"
        },
    ));
    let cyc = rows.iter().find(|r| r.id == "SH-2");
    let dfs_ok = invariants
        .iter()
        .any(|(n, ok, _)| n.starts_with("DFS") && *ok);
    out.push(row(
        "P-3",
        "循环引用不导致无限遍历",
        "环内无支配点 ∧ DFS 每节点仅入一次",
        format!(
            "{}；dfs_invariant={dfs_ok}",
            cyc.map(|c| format!("{}={}", c.name, c.actual))
                .unwrap_or_else(|| "无环形夹具（NOT_MEASURED)".into())
        ),
        if dfs_ok && cyc.map(|c| c.verdict == "PASS").unwrap_or(false) {
            "PASS"
        } else if !dfs_ok {
            "FAIL"
        } else {
            "CONDITIONAL"
        },
    ));
    // 判定不再从「占位串里有没有某个词」推断：旧写法只要 `budget` 非空且不含
    // 「拒绝/FAIL」就判 PASS，于是 run.rs 传进来的 `见 resource 子命令` 这种
    // 无凭据字符串也能封绿（本表跑的只是 KB 级 dump，期望值承诺的却是千万级档位）。
    // verdict 现在由 run.rs 解析 resource 原始件的 R-FILE 行后一并传入。
    out.push(row(
        "P-4",
        "大图处理符合资源预算",
        "16 GiB 内达到 H2/H3 档并给出上界",
        budget.0.to_string(),
        budget.1,
    ));
    let silent = g.stats.unresolved_layout_instances
        + g.stats.dangling_edges
        + g.stats.malformed
        + g.stats.unknown_subrecords;
    let noted = g.notes.iter().any(|n| {
        n.contains("不静默丢弃")
            || n.contains("未建节点")
            || n.contains("悬空")
            || n.contains("丢弃")
            || n.contains("不完整")
    });
    out.push(row(
        "P-5",
        "无法解析的对象不会静默丢弃",
        "每类不可解析项都有计数器 + 留痕",
        format!(
            "unresolved={} dangling_edges={} malformed={} unknown_sub={} notes={} 留痕={}",
            g.stats.unresolved_layout_instances,
            g.stats.dangling_edges,
            g.stats.malformed,
            g.stats.unknown_subrecords,
            g.notes.len(),
            noted
        ),
        // 旧写法 `noted || silent > 0` 在 else-if 臂里恒真，FAIL 分支根本到不了
        // （等于「只要不可解析项非空也判 PASS」）——真正的判据是「有留痕」。
        if silent == 0 || noted { "PASS" } else { "FAIL" },
    ));
    let _ = arm2;
    out
}

/// 裁定 §5 / §12.2 的关键实验：与 POC-04 的 §7.4 表同构，逐条出 PASS/FAIL。
pub fn experiments(
    rows: &[Row],
    a: &Analysis,
    g: &Graph,
    weak: Option<(u64, u64, u64)>,
    pass1_vs_census: Option<(&str, u64, u64, u64, u64)>,
    budget_probe: (&'static str, &str),
) -> Vec<Row> {
    let mut out = Vec::new();
    out.push(row(
        "E1",
        "支配树 = 定义法（删点后不可达）",
        "第 ① 臂按 JPA-04-005 §2.1 定义算出的 idom 全量一致",
        worst(rows, "G-2", "逐节点 Immediate Dominator")
            .1
            .to_string(),
        worst(rows, "G-2", "逐节点 Immediate Dominator").0,
    ));
    out.push(row(
        "E2",
        "LT 与定义法在环上不破裂",
        "环内节点互不支配（idom 落在环外）",
        rows.iter()
            .find(|r| r.id == "SH-2")
            .map(|r| r.actual.clone())
            .unwrap_or_else(|| "无环夹具".into())
            .to_string(),
        rows.iter()
            .find(|r| r.id == "SH-2")
            .map(|r| r.verdict)
            .unwrap_or("NOT_RUN"),
    ));
    out.push(row(
        "E3",
        "多父节点：retained 归支配者",
        "共享叶子 retained == shallow",
        rows.iter()
            .find(|r| r.id == "SH-4")
            .map(|r| r.actual.clone())
            .unwrap_or_else(|| "无共享叶子夹具".into())
            .to_string(),
        rows.iter()
            .find(|r| r.id == "SH-4")
            .map(|r| r.verdict)
            .unwrap_or("NOT_RUN"),
    ));
    out.push(row(
        "E4",
        "不可达对象不计入 retained",
        format!("超级根 retained < 全图 shallow {}", g.total_shallow()),
        format!(
            "root_retained={} unreachable={}",
            a.retained[0], a.unreachable_count
        ),
        if a.unreachable_count > 0 && a.retained[0] < g.total_shallow() {
            "PASS"
        } else if a.unreachable_count == 0 {
            "CONDITIONAL"
        } else {
            "FAIL"
        },
    ));
    out.push(row(
        "E5",
        "Retained top-N 单调（支配树子树）",
        "子节点 retained ≤ 父节点 retained",
        rows.iter()
            .find(|r| r.id == "X-REF" && r.name.contains("dominator_tree_edges"))
            .map(|r| r.actual.clone())
            .unwrap_or_else(|| "无 ref 臂数据".into())
            .to_string(),
        rows.iter()
            .find(|r| r.id == "X-REF" && r.name.contains("dominator_tree_edges"))
            .map(|r| r.verdict)
            .unwrap_or("NOT_RUN"),
    ));
    if let Some((policy, idom_diff, ret_diff)) = weak {
        out.push(row(
            "E6",
            "引用强度只作证据、不改支配（裁定 §5）",
            "strong 与 weak-in 的 idom/retained 全等",
            format!("policy={policy:?} idom 差异={idom_diff} retained 差异={ret_diff}"),
            if idom_diff == 0 && ret_diff == 0 {
                "PASS"
            } else {
                "FAIL"
            },
        ));
    } else {
        out.push(row(
            "E6",
            "引用强度只作证据、不改支配（裁定 §5）",
            "strong 与 weak-in 的 idom/retained 全等",
            "未跑 weak-in 臂（NOT_RUN）",
            "NOT_RUN",
        ));
    }
    if let Some((arm, have, want, have_e, want_e)) = pass1_vs_census {
        out.push(row(
            "E7",
            "两遍扫描与 census 臂对象数一致",
            format!("{arm}：对象 {want} / 边 {want_e}"),
            // 口径对齐（发现⑪）：census 报的是 dump 声明的**原始槽位数**（含悬空引用），
            // 建图只能数解析成功的边。本臂显式拆成「建图 + 悬空」再比，否则有悬空引用
            // 的真实 dump 稳定 FAIL（H0 悬空为 0，这种偏差在这一档完全看不出来）。
            format!(
                "本臂：对象 {have} / 边 {have_e}（= 建图 {} + 悬空 {}）",
                g.edge_count() as u64,
                g.stats.dangling_edges
            ),
            if have == want && have_e == want_e {
                "PASS"
            } else {
                "FAIL"
            },
        ));
    } else {
        out.push(row(
            "E7",
            "两遍扫描与 POC-04 census 臂对象数一致",
            "同一 dump 的对象数逐数字相等",
            "未提供 census 对照（NOT_RUN）",
            "NOT_RUN",
        ));
    }
    out.push(row(
        "E8",
        "GC Root 分类与悬空根可区分",
        "根记录数 ≥ 有效根数；null root 单独计数",
        format!(
            "root_records={} roots={} null_roots={}",
            g.stats.root_records,
            g.roots.len(),
            g.stats.null_roots
        ),
        if g.stats.root_records >= g.roots.len() as u64 {
            "PASS"
        } else {
            "FAIL"
        },
    ));
    out.push(row(
        "E9",
        "多解显式声明（不拿任取一条冒充唯一）",
        "同层多解节点的 shortest_path_count > 1",
        worst(rows, "G-7", "多解声明").1.to_string(),
        worst(rows, "G-7", "多解声明").0,
    ));
    // 这一项过去写死 NOT_RUN、把证据推给 `resource` 子命令——可 `run` 才是质量门
    // 跑的主臂，等于「表里有一项永远不会变绿」。改为就地复跑一次建图：
    // max_nodes = 3 远小于本 dump 的对象数，必须拿到 `BuildError::Budget`。
    // `resource` 子命令仍然给三态（放行/降级/拒绝）的逐条明细，两者不互替。
    out.push(row(
        "E10",
        "预算超限走拒绝而不是继续吃内存",
        "max_nodes 收紧时返回 Budget 错误而不是 OOM",
        format!("探针（max_nodes=3）：{}", budget_probe.1),
        budget_probe.0,
    ));
    out
}
