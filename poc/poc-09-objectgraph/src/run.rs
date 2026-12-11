//! 子命令编排：`run`（三臂对账 + 判定表）/ `selftest`（构造图定义法）/ `resource`（资源专项）。
//!
//! 退出码沿用 POC 系列的既有约定（quality-gate 的 `run_poc` 按此判 PASS/CONDITIONAL）：
//! 0 = 全通过；2 = 有 CONDITIONAL / NOT_RUN（限制必须逐条披露）；1 = 有 FAIL。

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::cross::{self, parse_ref_rows, Row};
use crate::dominator;
use crate::facets::{self, row};
use crate::graph::{self, BuildOpts, Headers, Policy};
use crate::{paths, resource};

#[derive(Debug, Clone)]
pub struct Args {
    pub file: PathBuf,
    pub golden: Option<PathBuf>,
    pub ref_script: Option<PathBuf>,
    pub headers: Headers,
    pub policy: Policy,
    pub top: usize,
    pub census_json: Option<PathBuf>,
    /// `resource` 子命令的原始件（P-4 的唯一真凭据：run 只分析一个档位，
    /// 凭它自己判「16 GiB 内达到 H2/H3 档」就是拿小图给自己封大图的绿）。
    pub resource_log: Option<PathBuf>,
    pub compare_policy: bool,
    pub quick: bool,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            file: PathBuf::new(),
            golden: None,
            ref_script: None,
            headers: Headers::default(),
            policy: Policy::Strong,
            top: 10,
            census_json: None,
            resource_log: None,
            compare_policy: false,
            quick: false,
        }
    }
}

pub fn parse_args(sub: &str, argv: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut i = 0;
    while i < argv.len() {
        let k = argv[i].as_str();
        let next = |i: &mut usize| -> Result<String, String> {
            *i += 1;
            argv.get(*i).cloned().ok_or_else(|| format!("{k} 缺参数"))
        };
        match k {
            "--golden" => a.golden = Some(PathBuf::from(next(&mut i)?)),
            "--ref-script" => a.ref_script = Some(PathBuf::from(next(&mut i)?)),
            "--policy" => {
                a.policy = match next(&mut i)?.as_str() {
                    "strong" => Policy::Strong,
                    "weak-in" => Policy::WeakIn,
                    other => {
                        return Err(format!(
                            "未知 policy {other}（必须显式给出 strong/weak-in）"
                        ))
                    }
                };
            }
            "--header" => {
                a.headers.instance = next(&mut i)?
                    .parse()
                    .map_err(|_| "header 非数字".to_string())?
            }
            "--class-header" => {
                a.headers.class = next(&mut i)?
                    .parse()
                    .map_err(|_| "class-header 非数字".to_string())?
            }
            "--array-header" => {
                a.headers.array = next(&mut i)?
                    .parse()
                    .map_err(|_| "array-header 非数字".to_string())?
            }
            "--synthetic" => a.headers = Headers::synthetic(),
            "--top" => {
                a.top = next(&mut i)?
                    .parse()
                    .map_err(|_| "top 非数字".to_string())?
            }
            "--census-json" => a.census_json = Some(PathBuf::from(next(&mut i)?)),
            "--resource-log" => a.resource_log = Some(PathBuf::from(next(&mut i)?)),
            "--compare-policy" => a.compare_policy = true,
            "--quick" => a.quick = true,
            other if other.starts_with("--") => return Err(format!("未知参数 {other}")),
            other => a.file = PathBuf::from(other),
        }
        i += 1;
    }
    if sub != "resource" && a.file.as_os_str().is_empty() && sub == "run" {
        return Err("缺少 HPROF 文件路径".into());
    }
    Ok(a)
}

pub fn table(title: &str, rows: &[Row]) -> String {
    let mut out = String::new();
    out.push_str(&format!("\n{title}\n"));
    out.push_str("| ID | 项目 | 期望 | 实测 | 判定 |\n|---|---|---|---|---|\n");
    for r in rows {
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} |\n",
            r.id,
            r.name,
            r.expected.replace('|', "\\|"),
            r.actual.replace('|', "\\|"),
            r.verdict
        ));
    }
    let pass = rows.iter().filter(|r| r.verdict == "PASS").count();
    let cond = rows
        .iter()
        .filter(|r| r.verdict == "CONDITIONAL" || r.verdict == "DEGRADED")
        .count();
    let fail = rows.iter().filter(|r| r.verdict == "FAIL").count();
    let na = rows
        .iter()
        .filter(|r| r.verdict.starts_with("NOT_") || r.verdict == "MEASURED")
        .count();
    out.push_str(&format!("{title} 汇总：PASS {pass} / CONDITIONAL {cond} / FAIL {fail} / NOT_*+MEASURED {na}（共 {}）\n", rows.len()));
    out
}

/// 第 ② 臂：跑 Python 参考实现。跑不动（无 python3 / 无脚本）记 NOT_RUN，
/// 不允许把「没跑」写成「通过」。
fn arm2(
    a: &Args,
    nodes: &[u64],
) -> (
    String,
    Option<std::collections::BTreeMap<String, u64>>,
    Option<String>,
    std::collections::BTreeMap<u64, cross::RefNode>,
) {
    let Some(script) = &a.ref_script else {
        return (
            "未提供 --ref-script（第 ② 臂 NOT_RUN）".into(),
            None,
            None,
            Default::default(),
        );
    };
    if !script.exists() {
        return (
            format!("参考实现不存在：{}（第 ② 臂 NOT_RUN）", script.display()),
            None,
            None,
            Default::default(),
        );
    }
    let mut cmd = Command::new("python3");
    cmd.arg(script)
        .arg(&a.file)
        .arg("--top")
        .arg(a.top.to_string())
        .arg("--header")
        .arg(a.headers.instance.to_string())
        .arg("--array-header")
        .arg(a.headers.array.to_string())
        .arg("--policy")
        .arg(match a.policy {
            Policy::Strong => "strong",
            Policy::WeakIn => "weak-in",
        });
    if let Some(g) = &a.golden {
        cmd.arg("--check-golden").arg(g);
    }
    // 逐节点行：只在有明确 id 清单时请求（真实 dump 有几百万对象，全量回传会把
    // stdout 撑爆）；没清单就退化成聚合对照，并在判定表里显式记 NOT_RUN。
    if !nodes.is_empty() {
        cmd.arg("--nodes").arg(
            nodes
                .iter()
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
                .join(","),
        );
    }
    let out = match cmd.output() {
        Ok(o) => o,
        Err(e) => {
            return (
                format!("python3 启动失败：{e}（第 ② 臂 NOT_RUN）"),
                None,
                None,
                Default::default(),
            )
        }
    };
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    let rows = parse_ref_rows(&text);
    let nodes_map = cross::parse_ref_nodes(&text);
    let echoed = text.lines().find_map(|l| {
        l.trim()
            .strip_prefix("ref_policy|")
            .map(|s| s.trim().to_string())
    });
    let head = format!(
        "rc={} 收到 ref_* 行 {} / ref_node 行 {}{}",
        out.status.code().unwrap_or(-1),
        rows.len(),
        nodes_map.len(),
        if out.status.code().unwrap_or(0) == 0 {
            String::new()
        } else {
            format!("；stderr 首行 {}", stderr.lines().next().unwrap_or(""))
        }
    );
    (head, Some(rows), echoed, nodes_map)
}

/// 取 census 臂的对象数/边数。接受两种产物，并在返回里**带上来源**——E7 的证据
/// 强度取决于对账对象是哪条臂：`hprof-census.py` 是跨语言独立实现（强），
/// `poc-04-hprof --json` 是同仓库的另一条 Rust 实现（弱一档，只证明两遍扫描与
/// 流式扫描自洽）。写成一种格式会让另一种直接 NOT_RUN。
/// 返回 `(臂名, 对象数, 边数)`。
fn census_metrics(path: &Option<PathBuf>, dump: &Path) -> Option<(String, u64, u64)> {
    let p = path.as_ref()?;
    let text = std::fs::read_to_string(p).ok()?;
    if text.trim_start().starts_with('{') {
        let v: serde_json::Value = serde_json::from_str(&text).ok()?;
        let get = |k: &str| -> Option<u64> {
            v.get("metrics")
                .and_then(|m| m.get(k))
                .and_then(|x| x.as_u64())
                .or_else(|| v.get(k).and_then(|x| x.as_u64()))
        };
        // 产物必须是对**同一个 dump** 的 census：`synth_file` 不一致却拿它的对象数
        // 来判 PASS，就是拿别的文件的数字给自己背书（H0-id4 与 H0-id8 恰好都是
        // 168/198，这种巧合最容易把接线错误洗成绿灯）。
        if let Some(f) = v.get("synth_file").and_then(|x| x.as_str()) {
            if !f.is_empty() && Path::new(f).file_name() != dump.file_name() {
                return None;
            }
        }
        let o = get("hprof_object_count")?;
        Some((
            "poc-04-hprof JSON".to_string(),
            o,
            get("hprof_reference_edge_count").unwrap_or(0),
        ))
    } else {
        let mut obj = None;
        let mut edge = None;
        for line in text.lines() {
            let mut it = line.split('|');
            let (Some(k), Some(v)) = (it.next(), it.next()) else {
                continue;
            };
            let Ok(x) = v.trim().parse::<u64>() else {
                continue;
            };
            match k.trim() {
                "hprof_object_count" => obj = Some(x),
                "hprof_reference_edge_count" => edge = Some(x),
                _ => {}
            }
        }
        Some(("hprof-census.py".to_string(), obj?, edge.unwrap_or(0)))
    }
}

/// P-4 的取数：解析 `resource` 子命令原始件里的 R-FILE 行。
///
/// 返回 `(PASS 行数, 总行数, 最大节点数, 最大累计峰值 B)`；文件缺失/无 R-FILE 行
/// 一律 `None`，让 P-4 记 NOT_RUN——写死「见 resource 子命令」再判 PASS 是假绿
/// （表里那行的期望值承诺的是千万级档位，而本表跑的是一份 KB 级 dump）。
fn resource_evidence(path: &Option<PathBuf>) -> Option<(usize, usize, u64, u64)> {
    let text = std::fs::read_to_string(path.as_ref()?).ok()?;
    let num = |s: &str, key: &str| -> Option<u64> {
        s.split(key)
            .nth(1)?
            .trim_start()
            .split(|c: char| !c.is_ascii_digit())
            .next()?
            .parse()
            .ok()
    };
    let mut pass = 0usize;
    let mut all = 0usize;
    let mut max_nodes = 0u64;
    let mut max_peak = 0u64;
    for line in text.lines() {
        let cols: Vec<&str> = line.split('|').map(str::trim).collect();
        if cols.len() < 6 || cols[1] != "R-FILE" {
            continue;
        }
        all += 1;
        let (item, actual, verdict) = (cols[2], cols[4], cols[5]);
        max_nodes = max_nodes.max(num(item, "n=").unwrap_or(0));
        // 新口径报「累计 high-water」，旧档报「peak=」；两者都认，取不到算 0。
        let peak = if actual.contains("high-water") {
            num(actual, "high-water")
        } else {
            num(actual, "peak=")
        }
        .unwrap_or(0);
        max_peak = max_peak.max(peak);
        if verdict == "PASS" {
            pass += 1;
        }
    }
    if all == 0 {
        return None;
    }
    Some((pass, all, max_nodes, max_peak))
}

pub fn cmd_run(a: &Args) -> (String, usize, usize) {
    let mut console = String::new();
    console.push_str(&format!(
        "POC-09 run｜file={}｜policy={}｜header={} class={} array={}\n",
        a.file.display(),
        policy_name(a.policy),
        a.headers.instance,
        a.headers.class,
        a.headers.array
    ));
    if !a.file.exists() {
        console.push_str(&format!("MISSING｜{}\n", a.file.display()));
        return (console, 1, 0);
    }
    let opts = BuildOpts {
        headers: a.headers,
        policy: a.policy,
        max_nodes: 0,
        max_edges: 0,
        on_budget: graph_onbudget(),
    };
    let g = match crate::graph::build(&a.file, opts) {
        Ok(g) => g,
        Err(e) => {
            console.push_str(&format!("建图失败：{e}\n"));
            return (console, 1, 0);
        }
    };
    console.push_str(&format!(
        "图：records={} segments={} nodes={} objects={} edges={} roots={} root_records={} null_roots={}\n",
        g.stats.records, g.stats.segments, g.node_count(), g.object_count(), g.edge_count(), g.roots.len(), g.stats.root_records, g.stats.null_roots
    ));
    let t = std::time::Instant::now();
    let an = dominator::analyze(&g);
    console.push_str(&format!(
        "LT：dfs={} reachable={} unreachable={} root_retained={} 耗时 {} ms\n",
        an.dfs_count,
        an.reachable_count,
        an.unreachable_count,
        an.retained[0],
        t.elapsed().as_millis()
    ));
    let (off, to) = dominator::preds_sorted(&g);
    let pf = paths::PathFinder::new(&g, &off, &to, &an.reachable);

    let mut rows: Vec<Row> = Vec::new();
    let mut node_ids: Vec<u64> = Vec::new();
    if let Some(gp) = &a.golden {
        match cross::Golden::load(&gp.to_string_lossy()) {
            Ok(gold) => {
                console.push_str(&format!(
                    "golden：objects={} paths={} shapes={} summary={}\n",
                    gold.objects.len(),
                    gold.paths.len(),
                    gold.shapes.len(),
                    gold.summary.len()
                ));
                rows.extend(cross::vs_golden(&g, &an, &pf, &gold));
                node_ids = gold.objects.iter().map(|o| o.id).collect();
            }
            Err(e) => {
                console.push_str(&format!("golden 读取失败：{e}\n"));
                rows.push(row("G-ERR", "golden 可读", "可解析", e, "FAIL"));
            }
        }
    } else {
        rows.push(row(
            "G-ERR",
            "golden 对账",
            "第 ① 臂必须参与",
            "未提供 --golden（NOT_RUN）",
            "NOT_RUN",
        ));
    }

    if node_ids.is_empty() {
        // 无 golden 时退化为「本臂自己的 top-N」，逐节点对照仍有对象可比。
        node_ids = dominator::top_retained(&g, &an, a.top.min(64))
            .into_iter()
            .map(|(id, _, _)| id)
            .collect();
    }
    let (head, refrows, echoed, refnodes) = arm2(a, &node_ids);
    console.push_str(&format!("第 ② 臂：{head}\n"));
    if let Some(rr) = &refrows {
        rows.extend(cross::vs_ref(&g, &an, rr));
    } else {
        rows.push(row(
            "X-REF",
            "第 ② 臂聚合对照",
            "ref_* 行可读",
            "NOT_RUN",
            "NOT_RUN",
        ));
    }
    rows.extend(cross::vs_ref_nodes(&g, &an, &pf, &refnodes));
    // 引用强度入参必须两臂一致，否则「零差异」是拿 strong 比 weak-in 得到的。
    rows.push(match echoed.as_deref() {
        Some(p) if p == policy_name(a.policy) => row(
            "X-POLICY",
            "第 ② 臂的 policy 与本臂一致",
            policy_name(a.policy),
            p,
            "PASS",
        ),
        Some(p) => row(
            "X-POLICY",
            "第 ② 臂的 policy 与本臂一致",
            policy_name(a.policy),
            p,
            "FAIL",
        ),
        None => row(
            "X-POLICY",
            "第 ② 臂的 policy 与本臂一致",
            policy_name(a.policy),
            "ref_policy 行缺失（NOT_RUN）",
            "NOT_RUN",
        ),
    });

    // 与 POC-04 census 臂的对象数/边数对账（同一 Rust 臂内的两条独立实现）。
    let cm = census_metrics(&a.census_json, &a.file);
    let arm8 = facets::algorithm8(
        &g,
        &an,
        &rows,
        [
            ("instance", g.stats.instance_edges),
            ("array", g.stats.array_edges),
            ("static", g.stats.static_edges),
            ("class-link", g.stats.class_link_edges),
        ],
    );
    rows.extend(arm8);
    let inv = dominator::invariants(&g, &an);
    for (n, ok, ev) in &inv {
        rows.push(row(
            "INV",
            n,
            "成立".to_string(),
            ev.clone(),
            if *ok { "PASS" } else { "FAIL" },
        ));
    }
    let weak = if a.compare_policy {
        Some(policy_compare(a))
    } else {
        None
    };
    // §12.3 第 10 项的就地探针（见 facets::experiments 的注释）。
    let probe_opts = BuildOpts {
        headers: a.headers,
        policy: a.policy,
        max_nodes: 3,
        max_edges: 0,
        on_budget: graph::OnBudget::Reject,
    };
    let e10: (&'static str, String) = match graph::build(&a.file, probe_opts) {
        Ok(gg) => ("FAIL", format!("不应建图成功：nodes={}", gg.node_count())),
        Err(graph::BuildError::Budget { what, have, limit }) => (
            "PASS",
            format!("Budget 拒绝 what={what} have={have} limit={limit}"),
        ),
        Err(e) => ("CONDITIONAL", format!("非 Budget 错误：{e}")),
    };
    let census_cmp = cm.as_ref().map(|(arm, o, e)| {
        (
            arm.as_str(),
            g.object_count() as u64,
            *o,
            // 边数按 raw 口径比（与 INDEX.csv / hprof-census.py / ref.py 三处一致）
            g.edge_count() as u64 + g.stats.dangling_edges,
            *e,
        )
    });
    rows.extend(facets::experiments(
        &rows,
        &an,
        &g,
        weak,
        // `cm` 按引用取：`arm` 是 String，move 进闭包会把临时量借给返回值（E0515）。
        census_cmp,
        (e10.0, &e10.1),
    ));
    // P-4：期望值写的是「16 GiB 内达到 H2/H3 档并给出上界」，所以判定必须建在
    // resource 原始件的 R-FILE 行上（档位 = 节点数，上界 = 累计峰值 vs 16 GiB）。
    let re_src = a
        .resource_log
        .as_ref()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| "未提供".to_string());
    let (budget_note, budget_verdict): (String, &'static str) = match resource_evidence(&a.resource_log) {
        None if a.quick => ("跳过（--quick）".to_string(), "NOT_RUN"),
        None => ("未提供 --resource-log（resource 证据未接入）".to_string(), "NOT_RUN"),
        Some((p, all, nodes, peak)) if p != all => (
            format!("resource 证据 {p}/{all} 行 PASS，最大 n={nodes}，累计峰值 {peak} B；来源 {re_src}"),
            "FAIL",
        ),
        Some((_, _, nodes, peak)) if peak > resource::BOUND_MACHINE => (
            format!("最大 n={nodes}，累计峰值 {peak} B 已超 16 GiB 整机上界；来源 {re_src}"),
            "FAIL",
        ),
        Some((_, _, nodes, peak)) if nodes < 10_000_000 => (
            format!("最大 n={nodes}（累计峰值 {peak} B）未达 H3 千万级，仅到 H2 档；来源 {re_src}"),
            "CONDITIONAL",
        ),
        Some((_, _, nodes, peak)) => (
            format!(
                "R-FILE 全 PASS：最大 n={nodes}，累计峰值 {peak} B ≤ 16 GiB；上界见 R-BIND（保守口径），R-FIT 只是解析口径下限；来源 {re_src}"
            ),
            "PASS",
        ),
    };
    // P-1 的第二个合取项以前是写死的 0（等于「selftest 一定通过」）。改为真的
    // 跑一遍构造图自测并数失败行——判定表里引用别的子命令的结论就必须自己取数。
    let st_failed = crate::selftest::run()
        .iter()
        .filter(|r| r.verdict == "FAIL")
        .count();
    rows.extend(facets::conditions5(
        &g,
        &an,
        &rows,
        &inv,
        (&budget_note, budget_verdict),
        &head,
        st_failed,
    ));
    console.push_str(&table("§12.3 八项算法 + 三臂对账判定表", &rows));
    let top = dominator::top_retained(&g, &an, a.top);
    console.push_str("\ntop-retained（rank,retained,shallow,id,class）\n");
    for (i, (id, sh, ret)) in top.iter().enumerate() {
        let cls = g
            .index_of(*id)
            .and_then(|ix| g.name_of(g.class_of[ix as usize]))
            .unwrap_or("?");
        console.push_str(&format!("{},{},{},{:#x},{}\n", i + 1, ret, sh, id, cls));
    }
    console.push_str(&format!("notes（前 5 条，共 {} 条）\n", g.notes.len()));
    for n in g.notes.iter().take(5) {
        console.push_str(&format!("  - {n}\n"));
    }
    let failed = rows.iter().filter(|r| r.verdict == "FAIL").count();
    let not_run = rows
        .iter()
        .filter(|r| {
            r.verdict.starts_with("NOT_") || r.verdict == "CONDITIONAL" || r.verdict == "MEASURED"
        })
        .count();
    let json = serde_json::json!({
        "file": a.file.to_string_lossy(),
        "policy": policy_name(a.policy),
        "nodes": g.node_count(),
        "objects": g.object_count(),
        "edges": g.edge_count(),
        "roots": g.roots.len(),
        "reachable": an.reachable_count,
        "unreachable": an.unreachable_count,
        "root_retained": an.retained[0],
        "failed": failed,
        "not_run": not_run,
        "rows": rows.iter().map(|r| serde_json::json!({"id": r.id, "name": r.name, "expected": r.expected, "actual": r.actual, "verdict": r.verdict})).collect::<Vec<_>>(),
    });
    console.push_str(&format!(
        "\nJSON\n```json\n{}\n```\n",
        serde_json::to_string_pretty(&json).unwrap_or_else(|_| "{}".into())
    ));
    (console, failed, not_run)
}

/// 裁定 §5 的实证：同一份 dump 在 strong / weak-in 下 idom 与 retained 必须全等，
/// 但证据集（weak_first_edges）必须非空 —— 否则「显式入参」是假的。
fn policy_compare(a: &Args) -> (u64, u64, u64) {
    let strong = BuildOpts {
        headers: a.headers,
        policy: Policy::Strong,
        max_nodes: 0,
        max_edges: 0,
        on_budget: graph_onbudget(),
    };
    let weak = BuildOpts {
        headers: a.headers,
        policy: Policy::WeakIn,
        max_nodes: 0,
        max_edges: 0,
        on_budget: graph_onbudget(),
    };
    let (Ok(g1), Ok(g2)) = (
        crate::graph::build(&a.file, strong),
        crate::graph::build(&a.file, weak),
    ) else {
        return (u64::MAX, u64::MAX, u64::MAX);
    };
    let a1 = dominator::analyze(&g1);
    let a2 = dominator::analyze(&g2);
    let idom_diff = a1
        .idom
        .iter()
        .zip(a2.idom.iter())
        .filter(|(x, y)| x != y)
        .count() as u64;
    let ret_diff = a1
        .retained
        .iter()
        .zip(a2.retained.iter())
        .filter(|(x, y)| x != y)
        .count() as u64;
    (g2.stats.weak_first_edges, idom_diff, ret_diff)
}

fn graph_onbudget() -> crate::graph::OnBudget {
    crate::graph::OnBudget::Reject
}

pub fn policy_name(p: Policy) -> &'static str {
    match p {
        Policy::Strong => "strong",
        Policy::WeakIn => "weak-in",
    }
}

pub fn cmd_selftest() -> (String, usize, usize) {
    let mut console = String::new();
    console.push_str("POC-09 selftest｜§12.2 九类构造图（LT vs 定义法，逐节点）\n");
    let rows = crate::selftest::run();
    console.push_str(&table("构造图自测表", &rows));
    let failed = rows.iter().filter(|r| r.verdict == "FAIL").count();
    let not_run = rows
        .iter()
        .filter(|r| r.verdict.starts_with("NOT_"))
        .count();
    (console, failed, not_run)
}

pub fn cmd_resource(a: &Args, files: &[PathBuf]) -> (String, usize, usize) {
    let mut console = String::new();
    console.push_str(&format!(
        "POC-09 resource｜判定阈值：分析层 {} GiB / 整机 {} GiB（口径：计数分配器峰值下界 + ps 驻留上界，不用 ru_maxrss 高水位）\n",
        resource::BOUND_ANALYSIS / 1024 / 1024 / 1024,
        resource::BOUND_MACHINE / 1024 / 1024 / 1024
    ));
    let steps = if a.quick {
        vec![20_000usize, 60_000, 180_000]
    } else {
        vec![50_000, 200_000, 800_000, 1_600_000]
    };
    let (pts, cn, ce) = resource::synth_curve(&steps);
    console.push_str(&table(
        "合成曲线（同形状：每点 2 边）",
        &resource::rows(&pts, cn, ce),
    ));
    let mut rows: Vec<Row> = Vec::new();
    let mut real: Vec<resource::Point> = Vec::new();
    for f in files {
        if !f.exists() {
            rows.push(row(
                "R-FILE",
                &format!("{} 档位", f.display()),
                "文件存在",
                "缺失（NOT_REACHED）",
                "NOT_REACHED",
            ));
            continue;
        }
        let opts = BuildOpts {
            headers: a.headers,
            policy: a.policy,
            max_nodes: 0,
            max_edges: 0,
            on_budget: crate::graph::OnBudget::Reject,
        };
        let (p, note) = resource::file_point(f, opts);
        rows.push(row(
            "R-FILE",
            &format!(
                "{} n={} e={}",
                f.file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                p.objects,
                p.edges
            ),
            format!(
                "进程累计峰值 ≤ {} GiB",
                resource::BOUND_ANALYSIS / 1024 / 1024 / 1024
            ),
            format!(
                "本点增量 {} B｜累计 high-water {} B（{:.2} GiB）resid {}→{} KB {} ms{}",
                p.graph_peak_bytes,
                p.peak_abs_bytes,
                p.peak_abs_bytes as f64 / (1024.0 * 1024.0 * 1024.0),
                p.resident_kb_before,
                p.resident_kb_after,
                p.ms_total,
                note.map(|n| format!("；{n}")).unwrap_or_default()
            ),
            p.verdict,
        ));
        real.push(p);
    }
    // 上界必须给**保守口径**。R-FIT 的 cn/ce 来自最小二乘，而合成曲线每点都是
    // 2 边——n 与 e 共线，两个系数不可分辨（换个初值就能互相挪），且 cn 只覆盖
    // CSR+LT 的解析口径下限，不含 objId→索引映射、shallow 表、UTF8/类名表与解析
    // 暂存。拿 cn 反推「16 GiB 可容多少节点」会系统性乐观（本轮实测乐观 5.6×）。
    // 因此用真实档位实测到的进程累计 high-water / 节点数作为每节点成本。
    if let Some(p) = real.iter().max_by_key(|p| p.objects) {
        let objs = p.objects.max(1) as f64;
        let per_abs = p.peak_abs_bytes as f64 / objs;
        let per_win = p.graph_peak_bytes as f64 / objs;
        rows.push(row(
            "R-BIND",
            "16 GiB 内可处理的对象/边上界（保守口径）",
            "以真实档位实测每节点成本反推，不得用 R-FIT 的 cn 单独外推",
            format!(
                "最大档 n={} e={}：累计 high-water {} B ⇒ {:.1} B/节点（本点增量口径 {:.1} B/节点）⇒ 8 GiB ≈ {:.0} 节点、16 GiB ≈ {:.0} 节点；按实测边/节点比 {:.2} 折算 ≈{:.0} 边",
                p.objects,
                p.edges,
                p.peak_abs_bytes,
                per_abs,
                per_win,
                resource::BOUND_ANALYSIS as f64 / per_abs,
                resource::BOUND_MACHINE as f64 / per_abs,
                p.edges as f64 / objs,
                resource::BOUND_MACHINE as f64 / per_abs * (p.edges as f64 / objs),
            ),
            "MEASURED",
        ));
    }
    if !files.is_empty() {
        console.push_str(&table("真实档位曲线", &rows));
    }
    let mut tri = Vec::new();
    if let Some(f) = files.iter().find(|f| f.exists()) {
        tri = resource::tri_state(f, a.headers, a.policy);
    } else if a.file.exists() {
        tri = resource::tri_state(&a.file, a.headers, a.policy);
    }
    if tri.is_empty() {
        tri.push(row(
            "B-1",
            "超预算三态",
            "接受/降级/拒绝 三态各一条",
            "无可用的 HPROF（NOT_RUN）",
            "NOT_RUN",
        ));
    }
    console.push_str(&table("超预算三态（POC-08 A3 先例）", &tri));
    let all: Vec<Row> = rows.iter().chain(tri.iter()).cloned().collect();
    let failed = all.iter().filter(|r| r.verdict == "FAIL").count();
    let not_run = all
        .iter()
        .filter(|r| r.verdict.starts_with("NOT_") || r.verdict == "CONDITIONAL")
        .count();
    (console, failed, not_run)
}

pub fn is_dir_scale(p: &Path) -> bool {
    p.is_dir()
}
