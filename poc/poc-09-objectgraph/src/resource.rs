//! 16 GiB 资源上界专项（JPA-09-004 §12.3 尾项 / P5 裁定 §4）。
//!
//! 两条曲线都要有，缺一条结论就不成立：
//!   * **合成曲线**：同一形状（链 + 每点 2 条边）在 n = 1e5…3.2e6 上的分配增量，
//!     用来拟合「每节点 / 每边的字节成本」——只有真实 dump 无法把节点与边的贡献
//!     分开，也无法保证形状一致。
//!   * **真实档位**：H0/H1/H2/H3 的实际 dump 逐档跑一遍，验证拟合外推不是空推。
//!
//! 计量口径沿用 POC-07 §12：**不用 `ru_maxrss` 高水位判定**，用计数分配器的
//! 峰值增量（下界）+ `ps` 驻留瞬时值（上界、可作差）双路互证。

use std::path::Path;
use std::time::Instant;

use crate::alloc;
use crate::cross::Row;
use crate::facets::row;
use crate::graph::{self, BuildError, BuildOpts, Headers, OnBudget, Policy};

#[derive(Debug, Clone, serde::Serialize)]
pub struct Point {
    pub kind: &'static str,
    pub objects: usize,
    pub edges: usize,
    pub graph_peak_bytes: u64,
    /// 进程累计 high-water（`alloc::peak_bytes()` 的绝对值）。窗口增量是
    /// `Δhigh-water`，在更小的档位上必然为 0——拿它去判「峰值 ≤ 8 GiB」会得出
    /// `peak=0 B → PASS` 这种恒真结论。所以两个数都留：增量看规模斜率，绝对值
    /// 看预算上界。
    pub peak_abs_bytes: u64,
    pub resident_kb_before: u64,
    pub resident_kb_after: u64,
    pub ms_total: u128,
    pub verdict: &'static str,
}

/// 16 GiB 机器上留给分析层的预算（裁定 §4 的上界口径：整机 16 GiB，取 8 GiB 作
/// 判定点，另 8 GiB 留给 OS/JVM/存储；两个阈值都输出，不偷偷换成更宽松的那个）。
pub const BOUND_ANALYSIS: u64 = 8 * 1024 * 1024 * 1024;
pub const BOUND_MACHINE: u64 = 16 * 1024 * 1024 * 1024;

fn synth(n: usize) -> graph::Graph {
    // 每点 2 条出边（除尾部），形状固定 ⇒ 节点/边成本可分离拟合。
    let ids: Vec<u64> = (1..=n as u64).collect();
    let sh: Vec<u64> = vec![16; n];
    let mut edges: Vec<(u64, u64)> = Vec::with_capacity(n * 2);
    for i in 1..=n as u64 {
        if i < n as u64 {
            edges.push((i, i + 1));
        }
        if i + 2 <= n as u64 {
            edges.push((i, i + 2));
        }
    }
    graph::from_edges_raw(&ids, &sh, &[1], &edges)
}

/// 合成曲线 + 拟合。
pub fn synth_curve(steps: &[usize]) -> (Vec<Point>, f64, f64) {
    let mut pts = Vec::new();
    for &n in steps {
        let base = alloc::snapshot();
        let t = Instant::now();
        let g = synth(n);
        let a = crate::dominator::analyze(&g);
        let ms = t.elapsed().as_millis();
        let d = alloc::delta_from(base);
        pts.push(Point {
            kind: "synth",
            objects: g.object_count(),
            edges: g.edge_count(),
            graph_peak_bytes: d.peak_bytes,
            peak_abs_bytes: alloc::peak_bytes(),
            resident_kb_before: base.resident_kb,
            resident_kb_after: alloc::resident_kb().unwrap_or(0),
            ms_total: ms,
            verdict: if a.reachable_count as usize + 1 == g.node_count() {
                "PASS"
            } else {
                "CONDITIONAL"
            },
        });
        // 释放后再取下一档，否则峰值是单调的、曲线会被上一档撑平。
        drop(a);
        drop(g);
    }
    // 最小二乘拟合 bytes = c0 + cn*n + ce*e（只有两点以上才谈得上拟合）。
    let (cn, ce) = fit(&pts);
    (pts, cn, ce)
}

fn fit(pts: &[Point]) -> (f64, f64) {
    if pts.len() < 2 {
        return (0.0, 0.0);
    }
    // 用相邻档差分求解：Δbytes = cn*Δn + ce*Δe，两档一组，取平均。
    let mut acc = Vec::new();
    for w in pts.windows(2) {
        let dn = (w[1].objects - w[0].objects) as f64;
        let de = (w[1].edges - w[0].edges) as f64;
        let db = (w[1].graph_peak_bytes - w[0].graph_peak_bytes) as f64;
        if dn > 0.0 && de > dn * 1.5 {
            // 每点 2 边 ⇒ 先用 Δe 吸收，再退回常数假设给保守值。
            acc.push((db / (dn + de), db / de));
        }
    }
    if acc.is_empty() {
        return (0.0, 0.0);
    }
    let a = acc.iter().map(|x| x.0).sum::<f64>() / acc.len() as f64;
    let b = acc.iter().map(|x| x.1).sum::<f64>() / acc.len() as f64;
    (a, b)
}

/// 真实档位曲线。
pub fn file_point(path: &Path, opts: BuildOpts) -> (Point, Option<String>) {
    let base = alloc::snapshot();
    let t = Instant::now();
    match graph::build(path, opts) {
        Ok(g) => {
            let objs = g.object_count();
            let edges = g.edge_count();
            let a = crate::dominator::analyze(&g);
            let ms = t.elapsed().as_millis();
            let d = alloc::delta_from(base);
            let mut note = None;
            if a.unreachable_count > 0 {
                note = Some(format!(
                    "不可达 {} 个（计入对象数、不计入 retained）",
                    a.unreachable_count
                ));
            }
            (
                Point {
                    kind: "file",
                    objects: objs,
                    edges,
                    graph_peak_bytes: d.peak_bytes,
                    peak_abs_bytes: alloc::peak_bytes(),
                    resident_kb_before: base.resident_kb,
                    resident_kb_after: alloc::resident_kb().unwrap_or(0),
                    ms_total: ms,
                    // 行名写的是「峰值 ≤ N GiB」，判定就必须真的比这个数。旧写法
                    // 只看 `degraded`，把预算断言挂在一个与峰值无关的条件上
                    // （假绿家族，发现⑩）：`peak=0 B` 也能 PASS。
                    verdict: if g.stats.degraded == 1 {
                        "DEGRADED"
                    } else if alloc::peak_bytes() > BOUND_ANALYSIS {
                        "FAIL"
                    } else {
                        "PASS"
                    },
                },
                note,
            )
        }
        Err(e) => (
            Point {
                kind: "file",
                objects: 0,
                edges: 0,
                graph_peak_bytes: alloc::delta_from(base).peak_bytes,
                peak_abs_bytes: alloc::peak_bytes(),
                resident_kb_before: base.resident_kb,
                resident_kb_after: alloc::resident_kb().unwrap_or(0),
                ms_total: t.elapsed().as_millis(),
                verdict: "FAIL",
            },
            Some(format!("{e}")),
        ),
    }
}

/// 超预算三态（POC-08 A3 先例）：接受 / 降级部分交付 / 拒绝。
pub fn tri_state(path: &Path, headers: Headers, policy: Policy) -> Vec<Row> {
    let mut out = Vec::new();
    let full = BuildOpts {
        headers,
        policy,
        max_nodes: 0,
        max_edges: 0,
        on_budget: OnBudget::Reject,
    };
    match graph::build(path, full) {
        Ok(g) => out.push(row(
            "B-1",
            "接受（无预算）",
            "全图构建成功",
            format!(
                "nodes={} edges={} peak={} B",
                g.node_count(),
                g.edge_count(),
                alloc::peak_bytes()
            ),
            "PASS",
        )),
        Err(e) => out.push(row(
            "B-1",
            "接受（无预算）",
            "全图构建成功",
            format!("{e}"),
            "FAIL",
        )),
    }
    let degrade = BuildOpts {
        headers,
        policy,
        max_nodes: 0,
        max_edges: 8,
        on_budget: OnBudget::Degrade,
    };
    match graph::build(path, degrade) {
        Ok(g) => out.push(row(
            "B-2",
            "溢写/降级（边预算 = 8）",
            "部分交付 + DEGRADED 标记 + 留痕",
            format!(
                "edges={} degraded={} notes={}",
                g.edge_count(),
                g.stats.degraded,
                g.notes.len()
            ),
            if g.stats.degraded == 1 && g.edge_count() <= 8 {
                "PASS"
            } else {
                "FAIL"
            },
        )),
        Err(e) => out.push(row(
            "B-2",
            "溢写/降级（边预算 = 8）",
            "部分交付而不是失败",
            format!("{e}"),
            "FAIL",
        )),
    }
    let reject = BuildOpts {
        headers,
        policy,
        max_nodes: 3,
        max_edges: 0,
        on_budget: OnBudget::Reject,
    };
    match graph::build(path, reject) {
        Ok(g) => out.push(row(
            "B-3",
            "拒绝（节点预算 = 3）",
            "返回 Budget 错误而不是继续吃内存",
            format("不应成功", &format!("nodes={}", g.node_count())),
            "FAIL",
        )),
        Err(BuildError::Budget { what, have, limit }) => out.push(row(
            "B-3",
            "拒绝（节点预算 = 3）",
            "Budget 错误 + 已用量/上限",
            format!("{what} 已用 {have} / 上限 {limit}"),
            "PASS",
        )),
        Err(e) => out.push(row(
            "B-3",
            "拒绝（节点预算 = 3）",
            "Budget 错误",
            format!("其它错误：{e}"),
            "CONDITIONAL",
        )),
    }
    out
}

fn format(tag: &str, detail: &str) -> String {
    format!("{tag}：{detail}")
}

pub fn rows(pts: &[Point], cn: f64, ce: f64) -> Vec<Row> {
    let mut out = Vec::new();
    // 行名承诺的是「峰值随规模单调上升」，判定就必须真的比相邻档的窗口峰值。
    // 旧写法直接沿用 `p.verdict`（那是可达性检查），等于名字与判据两张皮。
    for (i, p) in pts.iter().enumerate() {
        let prev = if i == 0 { None } else { Some(&pts[i - 1]) };
        let mono = match prev {
            None => p.graph_peak_bytes > 0,
            Some(q) => p.graph_peak_bytes > q.graph_peak_bytes,
        };
        let verdict = if !mono { "FAIL" } else { p.verdict };
        out.push(row(
            "R-CURVE",
            &format!("{} n={} e={}", p.kind, p.objects, p.edges),
            match prev {
                None => "窗口峰值 > 0 且全图可达".to_string(),
                Some(q) => format!("窗口峰值 > 上一档（{} B）且全图可达", q.graph_peak_bytes),
            },
            format!(
                "peak={} B（累计 high-water {} B）resid {}→{} KB {} ms",
                p.graph_peak_bytes,
                p.peak_abs_bytes,
                p.resident_kb_before,
                p.resident_kb_after,
                p.ms_total
            ),
            verdict,
        ));
    }
    if cn > 0.0 {
        let per_node = cn;
        let cap_analysis = BOUND_ANALYSIS as f64 / per_node;
        let cap_machine = BOUND_MACHINE as f64 / per_node;
        out.push(row(
            "R-FIT",
            "每节点/每边字节成本拟合",
            "与 CSR 布局推算同量级（节点 13 B + 边 4 B + LT 九表）",
            format!(
                "节点≈{:.1} B 边≈{:.1} B ⇒ 8 GiB 可容 ≈{:.0} 节点、16 GiB ≈{:.0} 节点",
                cn, ce, cap_analysis, cap_machine
            ),
            "MEASURED",
        ));
    }
    out
}

pub fn default_headers(synthetic: bool) -> Headers {
    if synthetic {
        Headers::synthetic()
    } else {
        Headers::default()
    }
}
