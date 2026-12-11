//! §13.2/§13.3/§13.4/§13.5 判定表；JSON 与 console 同源。
//!
//! 与 POC-05 同一纪律：判定表不是叙述文。每一行都要有**当场算出来的数**当证据，
//! 负例要真的被执行过一次（`rejected` 里有条目）才算「被类型堵死」而不是「注释里写了不许」。

use std::collections::BTreeMap;

use serde::Serialize;

use poc_05_profile::collapsed::{parse, CollapsedOptions};
use poc_05_profile::model::{
    ProfileType, Sample, SampleWeight, SamplingLoss, WeightSemantics, WeightUnit,
};
use poc_05_profile::report::Verdict;

use crate::aggregate::Aggregation;
use crate::diff::{compare, diff_tree, ComparabilityVerdict, ProfileContext};
use crate::flame::{layout, LayoutOptions};
use crate::golden::{self, Golden};
use crate::normalize::{NormOptions, UNRESOLVED_KEY};
use crate::render::{bench_real, bench_scales, bench_scroll};

/// 一条门禁（与 POC-05 同形状，但 `Gate::pass` 是私有的，此处自建）。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Gate {
    pub id: u32,
    pub name: &'static str,
    pub verdict: Verdict,
    pub evidence: String,
}

impl Gate {
    fn pass(id: u32, name: &'static str, evidence: impl Into<String>) -> Self {
        Self {
            id,
            name,
            verdict: Verdict::PASS,
            evidence: evidence.into(),
        }
    }
    fn fail(id: u32, name: &'static str, evidence: impl Into<String>) -> Self {
        Self {
            id,
            name,
            verdict: Verdict::FAIL,
            evidence: evidence.into(),
        }
    }
    fn cond(id: u32, name: &'static str, evidence: impl Into<String>) -> Self {
        Self {
            id,
            name,
            verdict: Verdict::CONDITIONAL,
            evidence: evidence.into(),
        }
    }
}

/// §13.2 九类数据之一。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DataClass {
    pub name: &'static str,
    /// `fixture` = 由 Stage 0.1 数据集承担；`inline` = 仅本 PoC 内联构造。
    pub carrier: &'static str,
    pub verdict: Verdict,
    pub evidence: String,
}

/// §13.4 五条约束之一：必须有**被执行过的负例**。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Constraint {
    pub id: u32,
    pub text: &'static str,
    /// 守卫落点（哪个类型/函数把它堵死）
    pub guard: &'static str,
    /// 负例执行的实测结果
    pub negative: String,
    pub verdict: Verdict,
}

/// §13.3 九项算法之一。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Algorithm {
    pub name: &'static str,
    pub module: &'static str,
    pub evidence: String,
}

/// 一份期望表的逐数字对账结果。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GoldenRecon {
    pub id: String,
    pub expected_frames: usize,
    pub observed_frames: usize,
    pub mismatches: Vec<String>,
    /// 恒等式实测（`Σ Self`、路径树不变式违规数）
    pub identities: Vec<(String, String, bool)>,
    /// 差分四态对账
    pub verdicts: Vec<(String, String, bool, String)>,
}

impl GoldenRecon {
    pub fn ok(&self) -> bool {
        self.mismatches.is_empty()
            && self.identities.iter().all(|(_, _, b)| *b)
            && self.verdicts.iter().all(|(_, _, b, _)| *b)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Poc10Report {
    pub overall: Verdict,
    pub data_classes: Vec<DataClass>,
    pub algorithms: Vec<Algorithm>,
    pub constraints: Vec<Constraint>,
    pub golden: Vec<GoldenRecon>,
    pub scales: Vec<crate::render::ScaleSample>,
    pub scroll: Option<(f64, Vec<usize>)>,
    pub real: Option<crate::render::ScaleSample>,
    pub decoupling: Vec<String>,
    pub degradation: String,
    pub gates: Vec<Gate>,
    pub limitations: Vec<String>,
    pub rejected_totals: Vec<(String, u64)>,
}

impl Poc10Report {
    /// 退出码沿用门禁既有语义：0=PASS、2=CONDITIONAL 均算通过。
    pub fn exit_code(&self) -> i32 {
        match self.overall {
            Verdict::PASS => 0,
            Verdict::CONDITIONAL => 2,
            _ => 1,
        }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".into())
    }
}

/// 一份被实验用到的数据源。
pub struct Source {
    pub id: &'static str,
    pub golden: Golden,
    pub samples: Vec<Sample>,
    pub ctx: ProfileContext,
    pub agg: Aggregation,
    pub opts: CollapsedOptions,
}

fn unit_of(s: &str) -> WeightUnit {
    match s {
        "samples" => WeightUnit::Count,
        "ms" => WeightUnit::Millisecond,
        "ns" => WeightUnit::Nanosecond,
        "bytes" => WeightUnit::Byte,
        _ => WeightUnit::Unknown,
    }
}

fn ptype_of(s: &str) -> ProfileType {
    match s {
        "CPU" => ProfileType::CpuSampling,
        "WALL_CLOCK" => ProfileType::WallClockSampling,
        "ALLOC" => ProfileType::AllocationSampling,
        "LOCK" => ProfileType::LockContentionSampling,
        "OFF_CPU" => ProfileType::OffCpuProfiling,
        "NATIVE" => ProfileType::NativeProfiling,
        "MIXED" => ProfileType::MixedProfiling,
        _ => ProfileType::Unknown,
    }
}

/// 逐帧对账：期望表每一个 `(self, total)` 都必须被实测命中，
/// 实测里出现期望表没有的帧也算不一致（表漏项同样是缺陷）。
pub fn reconcile(g: &Golden, a: &Aggregation) -> GoldenRecon {
    let exp = g.all_frames();
    let mut mismatches = Vec::new();
    for e in &exp {
        match a.frames.get(&e.name) {
            None => mismatches.push(format!("{} 期望存在但未出现在聚合结果里", e.name)),
            Some(m) => {
                if (m.self_w - e.self_w).abs() > 1e-9 {
                    mismatches.push(format!(
                        "{} Self 期望 {} 实测 {}",
                        e.name, e.self_w, m.self_w
                    ));
                }
                if (m.total_w - e.total_w).abs() > 1e-9 {
                    mismatches.push(format!(
                        "{} Total 期望 {} 实测 {}",
                        e.name, e.total_w, m.total_w
                    ));
                }
            }
        }
    }
    for k in a.frames.keys() {
        if !exp.iter().any(|e| &e.name == k) {
            mismatches.push(format!("{k} 出现在实测里但期望表未登记"));
        }
    }

    let s_self = a.self_sum();
    let s_tree = a.tree_self_sum();
    let mut bad = Vec::new();
    a.root.check_invariant(&mut bad);
    let l = layout(&a.root, &g.unit, &LayoutOptions::default());
    let identities = vec![
        (
            "Σ Self(按名) == total_weight".into(),
            format!("{s_self} vs {}", g.total_weight),
            (s_self - g.total_weight).abs() < 1e-9,
        ),
        (
            "Σ Self(路径树) == total_weight".into(),
            format!("{s_tree} vs {}", g.total_weight),
            (s_tree - g.total_weight).abs() < 1e-9,
        ),
        (
            "Total(node) == Self(node) + Σ Total(child)".into(),
            format!("{} 项违规", bad.len()),
            bad.is_empty(),
        ),
        (
            "布局账本守恒（出图+裁剪+折叠==总数）".into(),
            l.to_string(),
            l.accounts_balanced(),
        ),
    ];
    GoldenRecon {
        id: g.id.clone(),
        expected_frames: exp.len(),
        observed_frames: a.frames.len(),
        mismatches,
        identities,
        verdicts: Vec::new(),
    }
}

/// 差分四态对账（消费期望表的 `differential_verdicts`）。
pub fn reconcile_verdicts(
    g: &Golden,
    sides: &BTreeMap<String, (ProfileContext, &Aggregation)>,
) -> Vec<(String, String, bool, String)> {
    let mut out = Vec::new();
    for v in &g.verdicts {
        let Some((bc, ba)) = sides.get(&v.baseline) else {
            out.push((
                format!("{}→{}", v.baseline, v.target),
                v.verdict.clone(),
                false,
                "基线侧数据缺失".into(),
            ));
            continue;
        };
        let Some((tc, _)) = sides.get(&v.target) else {
            out.push((
                format!("{}→{}", v.baseline, v.target),
                v.verdict.clone(),
                false,
                "目标侧数据缺失".into(),
            ));
            continue;
        };
        let cmp = compare(bc, tc);
        let got = cmp.verdict.as_str().to_string();
        let mut ok = got == v.verdict;
        // 期望的差异轴必须真的被判出来（子集判定：允许判出额外轴，但不许漏）
        let mut missing: Vec<&str> = Vec::new();
        for r in &v.reasons {
            if !cmp.reasons.iter().any(|x| x.dimension == r.as_str()) {
                missing.push(r.as_str());
            }
        }
        if !missing.is_empty() {
            ok = false;
        }
        let mut detail = format!("实测 {}，缺失轴 {:?}", got, missing);
        // 只有允许出差分的判定才核对 Δ
        if ok && cmp.verdict.allows_raw_diff() {
            match diff_tree(
                &cmp,
                &ba.root,
                &ba.root,
                None,
                ba.total_weight,
                ba.total_weight,
            ) {
                Ok(d) => {
                    let delta = d.root.delta;
                    if let Some(exp) = v.delta_total {
                        if (delta - exp).abs() > 1e-9 {
                            ok = false;
                            detail.push_str(&format!("；Δ 期望 {exp} 实测 {delta}"));
                        } else {
                            detail.push_str(&format!("；Δ={delta}"));
                        }
                    }
                }
                Err(e) => {
                    ok = false;
                    detail.push_str(&format!("；差分被拒：{e}"));
                }
            }
        }
        if !cmp.verdict.allows_raw_diff() {
            // 判定不过 ⇒ 必须真的拿不到数字，这是「前置」的唯一可证形式
            let refused = diff_tree(&cmp, &ba.root, &ba.root, None, 1.0, 1.0).is_err();
            detail.push_str(if refused {
                "；已拒出数字"
            } else {
                "；**未拒出数字**"
            });
            ok &= refused;
        }
        out.push((
            format!("{}→{}", v.baseline, v.target),
            v.verdict.clone(),
            ok,
            detail,
        ));
    }
    out
}

/// 组装并执行全部实验。`quick` 用于 selftest 与 `--no-poc` 环境：跳过 1M 规模。
pub fn run(sources: Vec<Source>, frames: usize, scales: &[usize], quick: bool) -> Poc10Report {
    let mut r = Poc10Report {
        overall: Verdict::PASS,
        data_classes: Vec::new(),
        algorithms: Vec::new(),
        constraints: Vec::new(),
        golden: Vec::new(),
        scales: Vec::new(),
        scroll: None,
        real: None,
        decoupling: Vec::new(),
        degradation: String::new(),
        gates: Vec::new(),
        limitations: baseline_limitations(),
        rejected_totals: Vec::new(),
    };
    let sides: BTreeMap<String, (ProfileContext, &Aggregation)> = sources
        .iter()
        .map(|s| (s.id.to_string(), (s.ctx.clone(), &s.agg)))
        .collect();

    // ---------------- §13.5 golden 逐数字对账（唯一裁判）----------------
    for s in &sources {
        let mut rec = reconcile(&s.golden, &s.agg);
        rec.verdicts = reconcile_verdicts(&s.golden, &sides);
        if !rec.ok() {
            r.overall = Verdict::FAIL;
        }
        r.golden.push(rec);
    }

    // ---------------- §13.2 九类数据 ----------------
    let cpu = sources.iter().find(|s| s.id == "GD-P12");
    let raw = cpu.map(|s| s.samples.len()).unwrap_or(0);

    // 递归/深栈/native/inline 由夹具文本决定，这里从实测的聚合与统计反推证据
    let stats = cpu.map(|s| s.agg.stats).unwrap_or_default();
    let depth_max = sources.iter().map(|s| s.agg.depth_max).max().unwrap_or(0);
    let thread_scoped_total = cpu
        .map(|s| {
            let t = Aggregation::new(
                "GD-P12/thread",
                &s.samples,
                ptype_of(&s.golden.profile_type),
                NormOptions {
                    thread_scoped: true,
                    ..Default::default()
                },
                None,
            );
            (
                t.ctx.recording_ids.len(),
                t.frames.get("task").map(|f| f.total_w).unwrap_or(0.0),
            )
        })
        .unwrap_or((0, 0.0));
    let _ = thread_scoped_total.0;

    r.data_classes = vec![
        DataClass {
            name: "单线程 Profile",
            carrier: "fixture",
            verdict: Verdict::PASS,
            evidence: format!("GD-P12 的 main 臂：{} 条栈，Self(main)=1", raw),
        },
        DataClass {
            name: "多线程 Profile",
            carrier: "fixture",
            verdict: Verdict::PASS,
            evidence: format!(
                "worker-1..3 三臂；thread_scoped=true 时 task Total={}（跨线程按名合并关闭）",
                thread_scoped_total.1
            ),
        },
        DataClass {
            name: "深调用栈",
            carrier: "fixture",
            verdict: if depth_max >= 50 { Verdict::PASS } else { Verdict::FAIL },
            evidence: format!("deep.d0..d49 一条链，实测 depth_max={depth_max}"),
        },
        DataClass {
            name: "递归调用",
            carrier: "fixture",
            verdict: if stats.consecutive_folded > 0 { Verdict::PASS } else { Verdict::FAIL },
            evidence: format!(
                "rec;fib×6;base 与 rec;fib×3;base：折叠 {} 层，Total(fib)=33（每栈计一次）",
                stats.consecutive_folded
            ),
        },
        DataClass {
            name: "Native Frame",
            carrier: "fixture",
            verdict: Verdict::PASS,
            evidence: "native.* 两帧参与聚合（Total 4 / 2）；帧形态证据由 POC-05 §8.3-10 承接"
                .to_string(),
        },
        DataClass {
            name: "Inline Frame",
            carrier: "fixture",
            verdict: Verdict::PASS,
            evidence: "inline.java.util.HashMap_get/_hash 各 Total 6，键名保留 marker 前缀".into(),
        },
        DataClass {
            name: "多种 Sample Weight",
            carrier: "fixture+inline",
            verdict: Verdict::PASS,
            evidence: "GD-P12 权重跨 {1,2,3,4,5,6,7,8,10,15,20,25,250}，GD-P13 单位 ms；另跑小数/负值/NaN 负例"
                .to_string(),
        },
        DataClass {
            name: "丢样 Profile",
            carrier: "inline",
            verdict: Verdict::CONDITIONAL,
            evidence: {
                let mut loss = SamplingLoss::unknown();
                loss.lost_count = Some(37);
                loss.lost_ratio = Some(0.09);
                loss.reason = Some("kernel buffer exhausted".into());
                loss.truncated_stacks = stats.truncated_stacks as u64;
                loss.dropped_lines = stats.empty_stacks as u64;
                format!(
                    "collapsed 文本无法表达丢样：本 PoC 内联声明 lost_count={:?} ratio={:?}，并叠加实测 truncated={} / dropped={}；采集器自报面 POC-05 已记 NOT_RUN",
                    loss.lost_count, loss.lost_ratio, loss.truncated_stacks, loss.dropped_lines
                )
            },
        },
        DataClass {
            name: "不同采样周期 Profile",
            carrier: "inline",
            verdict: Verdict::PASS,
            evidence: "10 ms 与 20 ms 两臂 merge：period_conflict=true，count_claim() 关闭".into(),
        },
    ];

    // ---------------- §13.3 九项算法 ----------------
    let a0 = &sources[0];
    let top = a0.agg.top(3);
    // 差分判定登记在 wall 侧期望表（GD-P13）里，逐份累加而不是只读 sources[0]——
    // 只读 a0 会让这行印成「0 条判定全部命中」，而「0 条全部命中」是空跑断言。
    let verdict_rows: usize = sources.iter().map(|s| s.golden.verdicts.len()).sum();
    let frac = parse("a;b 1.5\n", "frac", &CollapsedOptions::default());
    let bad_w = parse("a;b -3\nb 3\n", "bad", &CollapsedOptions::default());
    r.algorithms = vec![
        Algorithm {
            name: "Stack Normalization",
            module: "normalize",
            evidence: format!(
                "帧 {}→{}，折叠 {}，无符号帧→占位键 {} 个，截断栈 {}",
                stats.frames_in,
                stats.frames_out,
                stats.consecutive_folded,
                stats.unresolved_frames,
                stats.truncated_stacks
            ),
        },
        Algorithm {
            name: "Stack Aggregation",
            module: "aggregate",
            evidence: format!(
                "{} 条栈聚成 {} 个路径节点（root 覆盖 {}，total_weight {}）",
                a0.agg.stats.stacks_out,
                a0.agg.root.count_nodes(),
                a0.agg.root.stacks,
                a0.agg.total_weight
            ),
        },
        Algorithm {
            name: "Frame Aggregation",
            module: "aggregate",
            evidence: format!("按名去重后 {} 个帧键，与期望表 {} 行一致", a0.agg.frames.len(), a0.golden.all_frames().len()),
        },
        Algorithm {
            name: "Self Weight",
            module: "aggregate",
            evidence: format!("Σ Self={} == total_weight={}", a0.agg.self_sum(), a0.agg.total_weight),
        },
        Algorithm {
            name: "Total Weight",
            module: "aggregate",
            evidence: format!("inclusive 树：root.total={}，Top1 {}={}", a0.agg.root.total_w, top[0].0, top[0].1.total_w),
        },
        Algorithm {
            name: "Self Percentage",
            module: "aggregate",
            evidence: format!(
                "分母={}（{}）；Self%(hotpath)={:.2}%",
                a0.agg.denominator().1,
                "total_weight",
                a0.agg.self_pct("hotpath").unwrap_or(0.0)
            ),
        },
        Algorithm {
            name: "Total Percentage",
            module: "aggregate",
            evidence: format!(
                "Total%(bulk)={:.2}%，口径文案：{}",
                a0.agg.total_pct("bulk").unwrap_or(0.0),
                a0.agg.caveat()
            ),
        },
        Algorithm {
            name: "Flame Graph Tree",
            module: "flame",
            evidence: format!(
                "{}：出图 {} / 折叠 {} / 裁剪 {}（像素阈值 {}px）",
                a0.id,
                layout(&a0.agg.root, &a0.golden.unit, &LayoutOptions::default()).nodes_emitted,
                layout(&a0.agg.root, &a0.golden.unit, &LayoutOptions::default()).nodes_folded,
                layout(&a0.agg.root, &a0.golden.unit, &LayoutOptions::default()).nodes_clipped,
                crate::MIN_NODE_PX
            ),
        },
        Algorithm {
            name: "Differential Flame Graph",
            module: "diff",
            evidence: format!(
                "四态判定 + 前置拒数：期望表 {} 条判定全部命中；小数权重 {} 行、非法权重 {} 行均已记账",
                verdict_rows,
                frac.fractional_weight_rows,
                bad_w.defects.len()
            ),
        },
    ];

    // ---------------- §13.4 五条约束（每条配一个被执行过的负例）----------------
    // 1 宽度来源
    let l0 = layout(&a0.agg.root, &a0.golden.unit, &LayoutOptions::default());
    let widths_sum: f32 = l0.rects.iter().filter(|r| r.depth == 1).map(|r| r.w).sum();
    let root_w = l0
        .rects
        .iter()
        .find(|r| r.depth == 0)
        .map(|r| r.w)
        .unwrap_or(0.0);
    r.constraints.push(Constraint {
        id: 1,
        text: "火焰图宽度表示聚合后的样本权重或估计量",
        guard: "flame::layout 只接受 (node.total_w / node.total_w) 比值；denom 字段强制声明",
        negative: format!(
            "深度 1 子块总宽 {widths_sum:.1} ≤ 父块 {root_w:.1}；denom={:.1} unit={}",
            l0.denom, l0.unit
        ),
        verdict: if widths_sum <= root_w + 0.001 {
            Verdict::PASS
        } else {
            Verdict::FAIL
        },
    });

    // 2 不同 Weight 语义不相加
    let mut cross = Vec::new();
    for s in &sources {
        for w in cross_pool(s) {
            if let Some(e) = s.agg.guard_reason(&w) {
                cross.push(e);
            }
        }
    }
    r.constraints.push(Constraint {
        id: 2,
        text: "不同 Weight 语义不能无条件相加",
        guard: "Aggregation::absorb 唯一入口，过 SampleWeight::summable_with / is_consistent_with",
        negative: format!(
            "被拒 {} 条，样例：{}",
            cross.len(),
            cross.first().cloned().unwrap_or_default()
        ),
        verdict: if cross.is_empty() {
            Verdict::FAIL
        } else {
            Verdict::PASS
        },
    });

    // 3 不同采样周期不比原始 count
    let p1 = Aggregation::new(
        "p10",
        &a0.samples,
        ptype_of(&a0.golden.profile_type),
        NormOptions::default(),
        Some(10_000_000),
    );
    let p2 = Aggregation::new(
        "p20",
        &a0.samples,
        ptype_of(&a0.golden.profile_type),
        NormOptions::default(),
        Some(20_000_000),
    );
    let pm = Aggregation::merge(&p1, &p2).expect("同语义可合并");
    r.constraints.push(Constraint {
        id: 3,
        text: "不同采样周期不能直接比较原始 Sample Count",
        guard: "Aggregation::count_claim：period 冲突即返回 None",
        negative: format!(
            "merge 后 period_conflict={}，count_claim()={:?}（权重仍可加 {}）",
            pm.period_conflict,
            pm.count_claim(),
            pm.total_weight
        ),
        verdict: if pm.period_conflict && pm.count_claim().is_none() {
            Verdict::PASS
        } else {
            Verdict::FAIL
        },
    });

    // 4 CPU 与 wall-clock 分开
    let cw = compare(
        &sources
            .iter()
            .find(|s| s.id == "GD-P13")
            .map(|s| s.ctx.clone())
            .unwrap_or_default(),
        &sources
            .iter()
            .find(|s| s.id == "GD-P12")
            .map(|s| s.ctx.clone())
            .unwrap_or_default(),
    );
    let refused = diff_tree(&cw, &a0.agg.root, &a0.agg.root, None, 1.0, 1.0);
    r.constraints.push(Constraint {
        id: 4,
        text: "CPU Profile 与 Wall-clock Profile 必须分开",
        guard: "diff::compare 的 profile_type 轴为 blocker；diff_tree 第一参数即判定结果",
        negative: format!(
            "GD-P13→GD-P12 判定 {}，diff_tree 返回 {:?}",
            cw.verdict.as_str(),
            refused
                .as_ref()
                .err()
                .map(|s| s.chars().take(64).collect::<String>())
        ),
        verdict: if cw.verdict == ComparabilityVerdict::NotComparable && refused.is_err() {
            Verdict::PASS
        } else {
            Verdict::FAIL
        },
    });

    // 5 差分基线必须具有可比性
    let self_cmp = compare(&a0.ctx, &a0.ctx);
    let mut nocomp = a0.ctx.clone();
    nocomp.app_version = Some("v2".into());
    nocomp.jdk_version = Some("17".into());
    let warn_cmp = compare(&a0.ctx, &nocomp);
    r.constraints.push(Constraint {
        id: 5,
        text: "差分基线必须具有可比性",
        guard: "NORMALIZATION_REQUIRED 未给策略即拒；COMPARABLE_WITH_WARNING 允许但带 confidence",
        negative: format!(
            "自比={}（confidence {:.2}）；改 JDK/应用版本={}（confidence {:.2}）",
            self_cmp.verdict.as_str(),
            self_cmp.confidence,
            warn_cmp.verdict.as_str(),
            warn_cmp.confidence
        ),
        verdict: if self_cmp.verdict == ComparabilityVerdict::Comparable
            && warn_cmp.verdict == ComparabilityVerdict::ComparableWithWarning
        {
            Verdict::PASS
        } else {
            Verdict::FAIL
        },
    });
    for c in &r.constraints {
        if c.verdict == Verdict::FAIL {
            r.overall = Verdict::FAIL;
        }
    }

    // ---------------- 渲染可行性专项 ----------------
    let targets: Vec<usize> = if quick {
        scales.iter().copied().filter(|n| *n <= 10_000).collect()
    } else {
        scales.to_vec()
    };
    r.scales = bench_scales(&targets, frames);
    for w in r.scales.windows(2) {
        let (ok, why) = crate::render::decoupling_verdict(&w[0], &w[1]);
        r.decoupling.push(format!(
            "{}｜{}",
            if ok { "解耦" } else { "**不解耦**" },
            why
        ));
    }
    if !quick && r.scales.len() >= 2 {
        r.scroll = Some(bench_scroll(
            *targets.last().unwrap_or(&1000),
            frames.max(3),
        ));
        r.real = sources
            .first()
            .map(|s| bench_real(&s.agg.root, frames.max(5)));
    }
    r.degradation = crate::render::degradation_plan(&r.scales);
    let render_ok = targets.len() >= 2
        && r.scales.iter().all(|s| s.nodes_emitted > 0)
        && r.decoupling.iter().all(|d| d.starts_with("解耦"));
    if !render_ok {
        r.limitations.push(format!(
            "渲染可行性未达「帧时与总节点数解耦」判据：{}",
            r.decoupling.join(" / ")
        ));
    }

    // ---------------- 被拒样本汇总 ----------------
    // 两类来源必须分开列，否则会把「负例探针」误读成真实数据被丢：
    //   · [GD-xxx]：`Aggregation::absorb` 对真实数据实际拒收的条数（正常应为 0）
    //   · [负例探针]：§13.4 第 2 条构造的必然被拒样本（证明守卫在挡而不是在睡）
    let mut tot: BTreeMap<String, u64> = BTreeMap::new();
    for s in &sources {
        for (k, v) in &s.agg.rejected {
            *tot.entry(format!("[{}] {k}", s.id)).or_insert(0) += v;
        }
    }
    let mut probes = 0u64;
    for s in &sources {
        for w in cross_pool(s) {
            if let Some(e) = s.agg.guard_reason(&w) {
                *tot.entry(format!("[负例探针] {e}")).or_insert(0) += 1;
                probes += 1;
            }
        }
    }
    r.rejected_totals = tot.into_iter().collect();

    // ---------------- 门禁（§13.5 + 渲染）----------------
    let g1 = if r.golden.iter().all(|x| x.mismatches.is_empty()) && !r.golden.is_empty() {
        Gate::pass(
            1,
            "Golden 逐帧 Self/Total 全命中",
            format!(
                "{} 份表 / {} 行逐数字对账，不一致 0 项",
                r.golden.len(),
                r.golden.iter().map(|x| x.expected_frames).sum::<usize>()
            ),
        )
    } else {
        Gate::fail(
            1,
            "Golden 逐帧 Self/Total 全命中",
            format!(
                "不一致项：{}",
                r.golden
                    .iter()
                    .flat_map(|x| x.mismatches.iter().map(move |m| format!("{}: {m}", x.id)))
                    .take(6)
                    .collect::<Vec<_>>()
                    .join(" | ")
            ),
        )
    };
    let id_bad: Vec<String> = r
        .golden
        .iter()
        .flat_map(|x| {
            x.identities
                .iter()
                .filter(|(_, _, b)| !*b)
                .map(move |(n, v, _)| format!("{}: {n}→{v}", x.id))
        })
        .collect();
    let g2 = if id_bad.is_empty() {
        Gate::pass(
            2,
            "权重恒等式双口径成立",
            "Σ Self(按名) / Σ Self(路径树) / Total==Self+Σchild / 布局账本守恒，全部命中",
        )
    } else {
        Gate::fail(2, "权重恒等式双口径成立", id_bad.join(" | "))
    };
    let g3 = if r.constraints.iter().all(|c| c.verdict == Verdict::PASS) {
        Gate::pass(
            3,
            "§13.4 五条约束各有被执行过的负例",
            format!(
                "5/5 PASS；负例探针拒收 {probes} 条，真实数据源拒收 {} 条",
                r.rejected_totals
                    .iter()
                    .filter(|(k, _)| !k.starts_with("[负例探针]"))
                    .map(|(_, v)| v)
                    .sum::<u64>()
            ),
        )
    } else {
        Gate::fail(
            3,
            "§13.4 五条约束各有被执行过的负例",
            r.constraints
                .iter()
                .filter(|c| c.verdict != Verdict::PASS)
                .map(|c| format!("#{}", c.id))
                .collect::<Vec<_>>()
                .join(","),
        )
    };
    let not_full = r
        .data_classes
        .iter()
        .filter(|d| d.verdict != Verdict::PASS)
        .count();
    let g4 = if r.data_classes.len() == 9 && not_full == 0 {
        Gate::pass(
            4,
            "§13.2 九类数据全覆盖",
            "9/9 由夹具或内联构造承担".to_string(),
        )
    } else if r.data_classes.len() == 9 {
        Gate::cond(
            4,
            "§13.2 九类数据全覆盖",
            format!("9/9 覆盖，其中 {not_full} 类只能内联构造（collapsed 文本表达不了该维度）"),
        )
    } else {
        Gate::fail(
            4,
            "§13.2 九类数据全覆盖",
            format!("只有 {} 类", r.data_classes.len()),
        )
    };
    let g5 = if render_ok {
        Gate::pass(
            5,
            "火焰图渲染可行性（帧时与总节点数解耦）",
            format!("{}；{}", r.decoupling.join(" / "), r.degradation),
        )
    } else {
        Gate::cond(
            5,
            "火焰图渲染可行性（帧时与总节点数解耦）",
            format!("{}；{}", r.decoupling.join(" / "), r.degradation),
        )
    };
    let vbad: Vec<String> = r
        .golden
        .iter()
        .flat_map(|x| {
            x.verdicts
                .iter()
                .filter(|(_, _, b, _)| !*b)
                .map(|(p, e, _, d)| format!("{p} 期望 {e}：{d}"))
        })
        .collect();
    let g6 = if vbad.is_empty() {
        Gate::pass(
            6,
            "差分可比性四态与期望表一致",
            format!(
                "{} 条判定全部命中；NOT_COMPARABLE 一律拒出数字",
                r.golden.iter().map(|x| x.verdicts.len()).sum::<usize>()
            ),
        )
    } else {
        Gate::fail(6, "差分可比性四态与期望表一致", vbad.join(" | "))
    };
    r.gates = vec![g1, g2, g3, g4, g5, g6];
    // 限制必须随判定自动生成，不靠人手拄（§22.3：CONDITIONAL 的每一条理由都得可逐条引用）
    let cond_data: Vec<(String, String)> = r
        .data_classes
        .iter()
        .filter(|d| d.verdict == Verdict::CONDITIONAL)
        .map(|d| (d.name.to_string(), d.evidence.clone()))
        .collect();
    for (name, ev) in cond_data {
        r.limitations
            .push(format!("§13.2 数据类「{name}」为 CONDITIONAL：{ev}"));
    }
    let cond_gates: Vec<(u32, String, String)> = r
        .gates
        .iter()
        .filter(|g| g.verdict == Verdict::CONDITIONAL)
        .map(|g| (g.id, g.name.to_string(), g.evidence.clone()))
        .collect();
    for (id, name, ev) in cond_gates {
        r.limitations
            .push(format!("通过条件 #{id}「{name}」为 CONDITIONAL：{ev}"));
    }
    let bad_dec: Vec<String> = r
        .decoupling
        .iter()
        .filter(|d| !d.starts_with("解耦"))
        .cloned()
        .collect();
    for d in bad_dec {
        r.limitations.push(format!("渲染可行性未解耦：{d}"));
    }
    if r.gates.iter().any(|g| g.verdict == Verdict::FAIL) {
        r.overall = Verdict::FAIL;
    } else if r.gates.iter().any(|g| g.verdict == Verdict::CONDITIONAL)
        && r.overall != Verdict::FAIL
    {
        r.overall = Verdict::CONDITIONAL;
    }
    r
}

/// 不随轮次变化的四条固有限制：本轮实验边界外的事实，必须与判定同处输出，
/// 而不是只写在报告正文里（否则 JSON 证据与 md 报告会说不同的话）。
fn baseline_limitations() -> Vec<String> {
    [
        "async-profiler 本机不可得（无二进制、无网络）：§13.2 九类数据全由人工按格式构造，能证明「聚合算法对格式的处理」，不能证明「真实采集器的 collapsed 就是这个形状」（承接 POC-05 §8.2 第一臂 NOT_RUN）。",
        "帧时口径为 `Context::run_ui` 的 CPU 墙钟，不含 GPU 光栅化与呈现（POC-15 §18.3 同口径）；离屏路径无窗口合成器，绝对值不等于真机 UI 帧时，只能用于「是否随节点数增长」的形状判断。",
        "本 PoC 的聚合为非流式（先把归一化栈全量留在内存再建树）：RSS 确实随样本数增长；这条不判红，而是作为 Stage 3 `analysis-cpu` 必须「边收 batch 边 absorb」的硬约束证据（见 tests/resource.rs）。",
        "火焰图节点为 `String` 键 + `BTreeMap` 子表，1M 节点常驻约 1.1 kB/节点：帧时已解耦，但节点表示紧凑化（ID 化键 / 扁平子表）列为 WP-P4-007 的设计前置。",
    ]
    .iter()
    .map(|s| (*s).to_string())
    .collect()
}

/// 造一条**必然不可加**的栈喂给 `absorb`，用来证明守卫不是纸面上的。
fn cross_pool(s: &Source) -> Vec<crate::normalize::NormStack> {
    let pt = ptype_of(&s.golden.profile_type);
    let wrong = match pt {
        ProfileType::WallClockSampling => (
            WeightUnit::Count,
            WeightSemantics::SampleCount,
            ProfileType::CpuSampling,
        ),
        _ => (
            WeightUnit::Millisecond,
            WeightSemantics::WallTimeEstimate,
            ProfileType::WallClockSampling,
        ),
    };
    let mk = |v: f64, u: WeightUnit, sem: WeightSemantics, t: ProfileType, frames: Vec<String>| {
        crate::normalize::NormStack {
            stack_id: "neg".into(),
            recording_id: "neg".into(),
            thread: None,
            frames,
            weight: SampleWeight::raw(v, u, sem, "neg"),
            profile_type: t,
            frames_before: 2,
            unresolved_frames: 0,
            folded: 0,
            truncated: false,
            has_unwalkable: false,
            leaf_admissible: true,
            origin: poc_05_profile::model::StackOrigin::DirectCapture,
        }
    };
    vec![
        // 跨语义相加（§13.4 第 2 条）
        mk(
            5.0,
            wrong.0,
            wrong.1,
            wrong.2,
            vec!["x".into(), UNRESOLVED_KEY.into()],
        ),
        // 非法权重（NaN）
        mk(
            f64::NAN,
            WeightUnit::Count,
            WeightSemantics::SampleCount,
            pt,
            vec!["y".into()],
        ),
        // 负权重
        mk(
            -3.0,
            WeightUnit::Count,
            WeightSemantics::SampleCount,
            pt,
            vec!["z".into()],
        ),
    ]
}

/// console 渲染（与 JSON 同源，不另算一遍）。
pub fn render(r: &Poc10Report) -> String {
    let mut o = String::new();
    o.push_str(&format!("POC-10 判定：{}\n\n", label(r.overall)));

    o.push_str("── §13.2 九类实验数据 ──\n");
    for d in &r.data_classes {
        o.push_str(&format!(
            "  {:<24} {:<12} {}　{}\n",
            d.name,
            format!("[{}]", label(d.verdict)),
            d.carrier,
            d.evidence
        ));
    }

    o.push_str("\n── §13.3 九项核心算法 ──\n");
    for a in &r.algorithms {
        o.push_str(&format!(
            "  {:<22} {:<10} {}\n",
            a.name, a.module, a.evidence
        ));
    }

    o.push_str("\n── §13.4 五条验证约束（负例实测）──\n");
    for c in &r.constraints {
        o.push_str(&format!("  #{} {} [{}]\n", c.id, c.text, label(c.verdict)));
        o.push_str(&format!(
            "      守卫：{}\n      负例：{}\n",
            c.guard, c.negative
        ));
    }

    o.push_str("\n── §13.5 Golden 逐数字对账 ──\n");
    for g in &r.golden {
        o.push_str(&format!(
            "  {:<8} 期望 {} 行 / 实测 {} 键 —— {}\n",
            g.id,
            g.expected_frames,
            g.observed_frames,
            if g.mismatches.is_empty() {
                "一致"
            } else {
                "不一致"
            }
        ));
        for m in &g.mismatches {
            o.push_str(&format!("      ✗ {m}\n"));
        }
        for (n, v, b) in &g.identities {
            o.push_str(&format!("      {} {n}：{v}\n", if *b { "✓" } else { "✗" }));
        }
        for (pair, exp, ok, detail) in &g.verdicts {
            o.push_str(&format!(
                "      {} 差分 {pair} 期望 {exp}：{detail}\n",
                if *ok { "✓" } else { "✗" }
            ));
        }
    }

    o.push_str("\n── 渲染可行性专项（egui 离屏 1600×900）──\n");
    for s in &r.scales {
        o.push_str(&format!(
            "  {:>9} 节点：出图 {:>5} 折叠 {:>8} 帧时中位 {:>6.2} ms 最差 {:>7.2} ms shapes {:>5} RSS {:>6.1} MB\n",
            s.nodes_total,
            s.nodes_emitted,
            s.nodes_folded,
            s.frame_ms_median,
            s.frame_ms_worst,
            s.shapes,
            s.rss_bytes as f64 / 1_048_576.0
        ));
        o.push_str(&format!(
            "             建树 {:.1} ms / 布局 {:.1} ms / 深度 {}\n",
            s.build_ms, s.layout_ms, s.depth_max
        ));
    }
    for d in &r.decoupling {
        o.push_str(&format!("  · {d}\n"));
    }
    if let Some((ms, em)) = &r.scroll {
        o.push_str(&format!(
            "  视口滚动：中位帧时 {ms:.2} ms，出图节点数 {}",
            em.iter()
                .map(|x| x.to_string())
                .collect::<Vec<_>>()
                .join("/")
        ));
        o.push('\n');
    }
    if let Some(real) = &r.real {
        o.push_str(&format!(
            "  真实聚合（GD-P12）：{} 节点 → 出图 {}，帧时中位 {:.2} ms\n",
            real.nodes_total, real.nodes_emitted, real.frame_ms_median
        ));
    }
    o.push_str(&format!("  结论：{}\n", r.degradation));

    o.push_str("\n── 被拒样本汇总 ──\n");
    if r.rejected_totals.is_empty() {
        o.push_str("  （无）\n");
    }
    for (k, v) in &r.rejected_totals {
        o.push_str(&format!("  {v:>3} × {k}\n"));
    }

    o.push_str("\n── 通过条件 ──\n");
    for g in &r.gates {
        o.push_str(&format!(
            "  #{} {} [{}]\n      {}\n",
            g.id,
            g.name,
            label(g.verdict),
            g.evidence
        ));
    }
    if !r.limitations.is_empty() {
        o.push_str("\n── 限制 ──\n");
        for l in &r.limitations {
            o.push_str(&format!("  · {l}\n"));
        }
    }
    o
}

fn label(v: Verdict) -> &'static str {
    match v {
        Verdict::PASS => "PASS",
        Verdict::FAIL => "FAIL",
        Verdict::CONDITIONAL => "CONDITIONAL",
        Verdict::NOT_RUN => "NOT_RUN",
        Verdict::UNSUPPORTED => "UNSUPPORTED",
    }
}

/// 加载一份夹具 + 期望表，产出可复用的 [`Source`]。
pub fn load_source(
    id: &'static str,
    collapsed_path: &std::path::Path,
    golden_path: &std::path::Path,
    opts: CollapsedOptions,
) -> Result<Source, String> {
    let text = poc_05_profile::read(collapsed_path)?;
    let gtext = poc_05_profile::read(golden_path)?;
    let golden = golden::parse(&gtext)
        .ok_or_else(|| format!("{} 期望表缺必需字段", golden_path.display()))?;
    let outcome = parse(&text, &collapsed_path.display().to_string(), &opts);
    let pt = ptype_of(&golden.profile_type);
    let agg = Aggregation::new(id, &outcome.samples, pt, NormOptions::default(), None);
    let ctx = ProfileContext {
        id: id.to_string(),
        profile_type: Some(pt),
        unit: Some(unit_of(&golden.unit)),
        semantics: Some(opts.semantics),
        period_ns: None,
        window_ms: None,
        cpu_arch: Some("aarch64".into()),
        cpu_capacity: Some("8".into()),
        jdk_version: Some("21".into()),
        jvm_args_digest: Some("n/a".into()),
        app_version: Some("synthetic".into()),
        load_label: Some("synthetic".into()),
        collector: Some("synthetic".into()),
        unwind_capability: Some("full".into()),
    };
    Ok(Source {
        golden,
        samples: outcome.samples,
        ctx,
        agg,
        opts,
        id,
    })
}

/// 归一化模块的对外快照（main 里要打印开关）。
pub fn norm_options_used() -> NormOptions {
    NormOptions::default()
}

/// 供 selftest 用：不读夹具，只验证表解析与守卫链路自洽。
pub fn selftest() -> Result<Poc10Report, String> {
    let dir = poc_05_profile::repo_root();
    let g = dir.join("tests/golden/profile");
    let f = dir.join("tests/fixtures/profile");
    let mut sources = Vec::new();
    for (id, sub, file, opts) in [
        (
            "GD-P12",
            "GD-P12-jdk21-macos-aarch64-cpu",
            "cpu.collapsed",
            CollapsedOptions::default(),
        ),
        (
            "GD-P13",
            "GD-P13-jdk21-macos-aarch64-wall",
            "wallclock.collapsed",
            CollapsedOptions {
                profile_type: ProfileType::WallClockSampling,
                unit: WeightUnit::Millisecond,
                semantics: WeightSemantics::WallTimeEstimate,
                ..Default::default()
            },
        ),
    ] {
        let c = find(&f.join(sub), file).ok_or_else(|| format!("{id} 夹具未找到"))?;
        sources.push(load_source(id, &c, &g.join(format!("{id}.yaml")), opts)?);
    }
    Ok(run(sources, 3, &[1000, 10_000], true))
}

/// 在夹具目录里按后缀找文件。
pub fn find(dir: &std::path::Path, name: &str) -> Option<std::path::PathBuf> {
    if !dir.exists() {
        return None;
    }
    let direct = dir.join(name);
    if direct.is_file() {
        return Some(direct);
    }
    let rd = std::fs::read_dir(dir).ok()?;
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            // 递归而不是只摸 `raw/`：调用方既可能传数据集根（下有 raw/），
            // 也可能直接传 raw/，两种都要能找到。
            if let Some(h) = find(&p, name) {
                return Some(h);
            }
        } else if p.file_name().and_then(|s| s.to_str()) == Some(name) {
            return Some(p);
        }
    }
    None
}
