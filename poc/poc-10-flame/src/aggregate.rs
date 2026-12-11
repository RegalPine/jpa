//! §13.3 Stack Aggregation / Frame Aggregation / Self / Total / 百分比。
//!
//! 设计约束（§13.4 五条里的三条在这一层落地）：
//!
//! - **一切求和必须过可比性判据**：[`Aggregation::absorb`] 与 [`merge`] 是**唯一**的
//!   累加入口，权重语义/单位/Profile 类型不兼容即拒（返回原因），不给旁路。
//! - **幺半**：`absorb` 只累加、`merge` 只合并，二者都不依赖顺序 ⇒ application 层
//!   可以放心分片并行再 fold（Stage 3 的实现形态在此被证明可行）。
//! - **不同采样周期不比原始 count**：周期冲突不阻断权重求和（单位与语义仍一致），
//!   但会把 `counts_comparable` 关掉，此后任何「样本数」口径的输出必须走
//!   [`Aggregation::count_claim`]，它返回 `None` 而不是数字。

use std::collections::{BTreeMap, BTreeSet};

use poc_05_profile::model::{ProfileType, Sample, SampleWeight, WeightSemantics, WeightUnit};
use serde::Serialize;

use crate::normalize::{NormOptions, NormStack, NormStats};

/// 聚合上下文：一份聚合结果必须能被追溯到这五个声明。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct AggContext {
    pub profile_type: Option<ProfileType>,
    pub unit: Option<WeightUnit>,
    pub semantics: Option<WeightSemantics>,
    /// 采样周期（ns）。多条声明不一致 ⇒ 置 `None` 并把 `period_conflict` 记为真。
    pub period_ns: Option<u64>,
    pub recording_ids: BTreeSet<String>,
}

/// 按名聚合的单帧指标（golden 表的就是这两列）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct FrameMetric {
    pub self_w: f64,
    pub total_w: f64,
    pub self_count: u64,
    pub total_count: u64,
    /// 该帧出现在**被截断栈**里的次数（Total 只是下界的信号）。
    pub via_truncated: u64,
    /// 该帧是**不可采纳身份**（无 descriptor / 未知帧）的叶子时的权重占比信号。
    pub leaf_unadmissible: u64,
}

/// 路径树的节点（火焰图的真实形状：同一帧名在不同路径下是不同节点）。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Node {
    pub key: String,
    pub depth: usize,
    /// 经过该节点的栈权重之和（每条栈在该节点上只计一次——路径无环）。
    pub total_w: f64,
    /// 以该节点为叶子的权重之和。
    pub self_w: f64,
    pub stacks: u64,
    pub children: BTreeMap<String, Node>,
}

impl Node {
    pub fn new(key: &str, depth: usize) -> Self {
        Self {
            key: key.to_string(),
            depth,
            total_w: 0.0,
            self_w: 0.0,
            stacks: 0,
            children: BTreeMap::new(),
        }
    }

    /// 节点数（含自身）——渲染可行性的度量对象就是它。
    pub fn count_nodes(&self) -> usize {
        1 + self.children.values().map(Node::count_nodes).sum::<usize>()
    }

    /// 树内最大深度（含自身），布局与压测都要用它定行高。
    pub fn depth_max(&self) -> usize {
        1 + self
            .children
            .values()
            .map(Node::depth_max)
            .max()
            .unwrap_or(0)
    }

    /// `Total == Self + Σ Total(child)`（路径树上的精确恒等式）。
    pub fn check_invariant(&self, bad: &mut Vec<String>) {
        let sum_children: f64 = self.children.values().map(|c| c.total_w).sum();
        let expect = self.self_w + sum_children;
        if (expect - self.total_w).abs() > 1e-9 {
            bad.push(format!(
                "{}@{}: total={} 但 self+Σchild.total={}",
                self.key, self.depth, self.total_w, expect
            ));
        }
        for c in self.children.values() {
            c.check_invariant(bad);
        }
    }
}

/// 一次聚合的完整结果。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Aggregation {
    pub label: String,
    pub ctx: AggContext,
    /// 按名聚合（golden 期望表的口径）。
    pub frames: BTreeMap<String, FrameMetric>,
    /// 路径树的根（合成根 `all`，宽度 = 全部权重）。
    pub root: Node,
    pub total_weight: f64,
    pub sample_count: u64,
    pub distinct_stacks: u64,
    pub depth_max: u64,
    /// 归一化后空栈的权重残差（不该出现；出现即说明有权重无归属）。
    pub residual_weight: f64,
    /// 被拒收的样本（原因 → 条数）：跨语义/跨类型的相加在此被挡下并留证。
    pub rejected: BTreeMap<String, u64>,
    pub period_conflict: bool,
    /// 周期不一致 ⇒ 原始样本数不可比（§13.4 第 3 条）。
    pub counts_comparable: bool,
    pub stats: NormStats,
    pub options: NormOptions,
}

impl Aggregation {
    pub fn new(
        label: &str,
        samples: &[Sample],
        declared: ProfileType,
        options: NormOptions,
        period_ns: Option<u64>,
    ) -> Self {
        let (stacks, stats) = crate::normalize::normalize(samples, declared, &options);
        let mut a = Self {
            label: label.to_string(),
            ctx: AggContext {
                period_ns,
                ..Default::default()
            },
            frames: BTreeMap::new(),
            root: Node::new("all", 0),
            total_weight: 0.0,
            sample_count: 0,
            distinct_stacks: 0,
            depth_max: 0,
            residual_weight: 0.0,
            rejected: BTreeMap::new(),
            period_conflict: false,
            counts_comparable: true,
            stats,
            options,
        };
        a.root.stacks = 0;
        for s in &stacks {
            // 拒收的栈已进 `rejected`（原因 → 条数），此处丢弃返回值是有意的
            let _ = a.absorb(s);
        }
        a.distinct_stacks = a.stats.stacks_out as u64;
        a
    }

    /// 唯一累加入口。返回 `Err(原因)` 表示这条栈**没有**被计入（调用方必须留数）。
    pub fn absorb(&mut self, s: &NormStack) -> Result<(), String> {
        if let Some(r) = self.guard_reason(s) {
            *self.rejected.entry(r.clone()).or_insert(0) += 1;
            return Err(r);
        }
        // 首条样本确立口径（守卫已保证后续样本与它可加）
        if self.ctx.semantics.is_none() {
            self.ctx.unit = Some(s.weight.unit);
            self.ctx.semantics = Some(s.weight.semantics);
            self.ctx.profile_type = Some(s.profile_type);
        }
        self.ctx.recording_ids.insert(s.recording_id.clone());

        // 4. 记账：按名聚合
        if !s.frames.is_empty() {
            // 每条栈对「出现过的帧名」只加一次 Total（递归臂不因重复而翻倍）
            let mut seen: BTreeSet<&str> = BTreeSet::new();
            for k in &s.frames {
                if seen.insert(k.as_str()) {
                    let e = self.frames.entry(k.clone()).or_default();
                    e.total_w += s.weight.value;
                    e.total_count += 1;
                    if s.truncated {
                        e.via_truncated += 1;
                    }
                }
            }
            let leaf = s.frames.last().cloned().unwrap_or_default();
            let e = self.frames.entry(leaf).or_default();
            e.self_w += s.weight.value;
            e.self_count += 1;
            if !s.leaf_admissible {
                e.leaf_unadmissible += 1;
            }
        } else {
            self.residual_weight += s.weight.value;
        }

        self.total_weight += s.weight.value;
        self.sample_count += 1;
        self.depth_max = self.depth_max.max(s.frames.len() as u64);

        // 5. 路径树
        self.root.stacks += 1;
        let w = s.weight.value;
        {
            let mut cur = &mut self.root;
            cur.total_w += w;
            for (i, k) in s.frames.iter().enumerate() {
                cur = cur
                    .children
                    .entry(k.clone())
                    .or_insert_with(|| Node::new(k, i + 1));
                cur.total_w += w;
                cur.stacks += 1;
            }
            cur.self_w += w;
        }
        Ok(())
    }

    /// 合并两份聚合（幺半）。语义/单位/类型不一致 ⇒ 拒合并，且把理由带出来。
    pub fn merge(a: &Aggregation, b: &Aggregation) -> Result<Aggregation, Vec<String>> {
        let mut errs = Vec::new();
        if a.ctx.profile_type != b.ctx.profile_type
            && a.ctx.profile_type.is_some()
            && b.ctx.profile_type.is_some()
        {
            errs.push(format!(
                "profile_type 不同：{:?} vs {:?}",
                a.ctx.profile_type, b.ctx.profile_type
            ));
        }
        if a.ctx.semantics != b.ctx.semantics
            && a.ctx.semantics.is_some()
            && b.ctx.semantics.is_some()
        {
            errs.push(format!(
                "权重语义不同：{:?} vs {:?}",
                a.ctx.semantics, b.ctx.semantics
            ));
        }
        if a.ctx.unit != b.ctx.unit && a.ctx.unit.is_some() && b.ctx.unit.is_some() {
            errs.push(format!(
                "权重单位不同：{:?} vs {:?}",
                a.ctx.unit, b.ctx.unit
            ));
        }
        if !errs.is_empty() {
            return Err(errs);
        }
        let mut out = a.clone();
        out.label = format!("{}+{}", a.label, b.label);
        out.total_weight += b.total_weight;
        out.sample_count += b.sample_count;
        out.distinct_stacks = out.distinct_stacks.max(b.distinct_stacks);
        out.depth_max = out.depth_max.max(b.depth_max);
        out.residual_weight += b.residual_weight;
        if out.ctx.period_ns != b.ctx.period_ns
            && out.ctx.period_ns.is_some()
            && b.ctx.period_ns.is_some()
        {
            // 周期不同：权重仍可加（同单位同语义），但**原始样本数不可比**
            out.period_conflict = true;
            out.counts_comparable = false;
            out.ctx.period_ns = None;
        }
        out.ctx.period_ns = out.ctx.period_ns.or(b.ctx.period_ns);
        out.ctx
            .recording_ids
            .extend(b.ctx.recording_ids.iter().cloned());
        for (k, v) in &b.frames {
            let e = out.frames.entry(k.clone()).or_default();
            e.self_w += v.self_w;
            e.total_w += v.total_w;
            e.self_count += v.self_count;
            e.total_count += v.total_count;
            e.via_truncated += v.via_truncated;
            e.leaf_unadmissible += v.leaf_unadmissible;
        }
        for (k, v) in &b.rejected {
            *out.rejected.entry(k.clone()).or_insert(0) += v;
        }
        merge_node(&mut out.root, &b.root);
        out.stats.frames_in += b.stats.frames_in;
        out.stats.frames_out += b.stats.frames_out;
        out.stats.stacks_in += b.stats.stacks_in;
        out.stats.stacks_out += b.stats.stacks_out;
        out.stats.consecutive_folded += b.stats.consecutive_folded;
        out.stats.unresolved_frames += b.stats.unresolved_frames;
        out.stats.truncated_stacks += b.stats.truncated_stacks;
        out.stats.stacks_with_unwalkable += b.stats.stacks_with_unwalkable;
        out.stats.empty_stacks += b.stats.empty_stacks;
        out.stats.depth_max_before = out.stats.depth_max_before.max(b.stats.depth_max_before);
        out.stats.depth_max_after = out.stats.depth_max_after.max(b.stats.depth_max_after);
        Ok(out)
    }

    /// 只做守卫检查、不改任何状态——负例取证的入口，
    /// 与 [`Aggregation::absorb`] 共用同一段判据（不存在第二份实现）。
    pub fn guard_reason(&self, s: &NormStack) -> Option<String> {
        // 1. 权重自身必须合格（单位×语义自洽，且非 NaN/负值）
        if !s.weight.is_valid() {
            return Some(format!(
                "非法权重：{:?}/{:?} raw={:?}",
                s.weight.unit, s.weight.semantics, s.weight.raw
            ));
        }
        // 2. 口径已确立 ⇒ 必须过 `summable_with`（单位+语义全同）+ 类型全同
        if let (Some(u), Some(sem)) = (self.ctx.unit, self.ctx.semantics) {
            let proto = SampleWeight::raw(1.0, u, sem, "");
            if !proto.summable_with(&s.weight) {
                return Some(format!(
                    "相加被拒：{} 已确立 {:?}/{:?}，本条 {:?}/{:?}",
                    self.label, self.ctx.unit, sem, s.weight.unit, s.weight.semantics
                ));
            }
            if self.ctx.profile_type != Some(s.profile_type) {
                return Some(format!(
                    "相加被拒：profile_type {:?} vs {:?}",
                    self.ctx.profile_type, s.profile_type
                ));
            }
        }
        // 3. 权重语义必须与 Profile 类型相容（§18.3-5）
        if !s.weight.is_consistent_with(s.profile_type) {
            return Some(format!("权重语义与 {:?} 不相容", s.profile_type));
        }
        None
    }

    /// 恒等式一：`Σ Self == total_weight`（权重不吞不造）。
    pub fn self_sum(&self) -> f64 {
        self.frames.values().map(|f| f.self_w).sum()
    }

    /// 恒等式二：路径树上的 `Σ node.self == total_weight`。
    pub fn tree_self_sum(&self) -> f64 {
        fn walk(n: &Node) -> f64 {
            n.self_w + n.children.values().map(walk).sum::<f64>()
        }
        walk(&self.root)
    }

    /// 分母声明（§13.4 第 1 条：宽度与百分比必须有明确分母）。
    pub fn denominator(&self) -> (DenomBasis, f64) {
        (DenomBasis::TotalWeight, self.total_weight)
    }

    pub fn self_pct(&self, name: &str) -> Option<f64> {
        let (basis, d) = self.denominator();
        let _ = basis;
        self.frames.get(name).and_then(|f| {
            if d > 0.0 {
                Some(f.self_w / d * 100.0)
            } else {
                None
            }
        })
    }

    pub fn total_pct(&self, name: &str) -> Option<f64> {
        let (_, d) = self.denominator();
        self.frames.get(name).and_then(|f| {
            if d > 0.0 {
                Some(f.total_w / d * 100.0)
            } else {
                None
            }
        })
    }

    /// 「样本数」口径的出口：周期冲突时给 `None`，绝不给可比数字（§13.4 第 3 条）。
    pub fn count_claim(&self) -> Option<String> {
        if self.counts_comparable {
            Some(format!("{} 条样本（采样周期一致）", self.sample_count))
        } else {
            None
        }
    }

    /// 热点 Top-N（权重降序、键升序，保证跨轮可复现）。
    pub fn top(&self, n: usize) -> Vec<(String, FrameMetric)> {
        let mut v: Vec<(String, FrameMetric)> =
            self.frames.iter().map(|(k, f)| (k.clone(), *f)).collect();
        v.sort_by(|a, b| {
            b.1.total_w
                .partial_cmp(&a.1.total_w)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });
        v.truncate(n);
        v
    }

    /// 口径文案（Sample Count ≠ 调用次数；CPU 样本数 ≠ CPU 占用率）。
    pub fn caveat(&self) -> &'static str {
        self.ctx
            .profile_type
            .map(|t: ProfileType| t.caveat())
            .unwrap_or("未判定 Profile 类型，任何占比数字都不成立")
    }
}

/// 百分比分母的来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum DenomBasis {
    /// 全体样本权重之和（默认口径，必须显式写进输出）
    TotalWeight,
}

fn merge_node(dst: &mut Node, src: &Node) {
    dst.total_w += src.total_w;
    dst.self_w += src.self_w;
    dst.stacks += src.stacks;
    for (k, c) in &src.children {
        let e = dst
            .children
            .entry(k.clone())
            .or_insert_with(|| Node::new(k, c.depth));
        merge_node(e, c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use poc_05_profile::collapsed::{parse, CollapsedOptions};

    use ProfileType::{CpuSampling, WallClockSampling};

    fn cpu(text: &str) -> Vec<Sample> {
        parse(text, "c", &CollapsedOptions::default()).samples
    }

    fn agg(text: &str) -> Aggregation {
        Aggregation::new("t", &cpu(text), CpuSampling, NormOptions::default(), None)
    }

    #[test]
    fn self_total_follow_the_golden_convention() {
        // 递归臂每条栈只计一次 Total(fib)=33、Self(base)=33（GD-P12 的实测口径）
        let a = agg("rec;fib;fib;fib;fib;fib;base 25\nrec;fib;fib;fib;base 8\n");
        assert_eq!(a.frames["fib"].total_w, 33.0);
        assert_eq!(a.frames["fib"].self_w, 0.0);
        assert_eq!(a.frames["base"].total_w, 33.0);
        assert_eq!(a.frames["base"].self_w, 33.0);
        assert_eq!(a.total_weight, 33.0);
        assert_eq!(a.self_sum(), 33.0);
        assert_eq!(a.tree_self_sum(), 33.0);
    }

    #[test]
    fn path_tree_invariant_holds_for_every_node() {
        let a = agg("main;a;b;c 10\nmain;a;e 3\nworker-1;task;compute 20\n");
        let mut bad = Vec::new();
        a.root.check_invariant(&mut bad);
        assert!(bad.is_empty(), "{bad:?}");
    }

    #[test]
    fn merge_is_order_independent() {
        let all = cpu("main;a;b 3\nmain;a;c 4\nx;y 5\n");
        let single = Aggregation::new("s", &all, CpuSampling, NormOptions::default(), None);
        let shard_a = Aggregation::new("A", &all[..2], CpuSampling, NormOptions::default(), None);
        let b = Aggregation::new("B", &all[2..], CpuSampling, NormOptions::default(), None);
        let merged = Aggregation::merge(&shard_a, &b).expect("同型可合并");
        assert_eq!(merged.total_weight, single.total_weight);
        assert_eq!(merged.frames, single.frames);
        assert_eq!(merged.root, single.root);
    }

    #[test]
    fn cross_semantics_merge_is_refused() {
        // §13.4 第 2 条：不同 Weight 语义不能无条件相加
        let c = cpu("main;a 3\n");
        let w = parse(
            "io;b 500\n",
            "w",
            &CollapsedOptions {
                profile_type: ProfileType::WallClockSampling,
                unit: WeightUnit::Millisecond,
                semantics: WeightSemantics::WallTimeEstimate,
                ..Default::default()
            },
        )
        .samples;
        let a = Aggregation::new("cpu", &c, CpuSampling, NormOptions::default(), None);
        let b = Aggregation::new("wall", &w, WallClockSampling, NormOptions::default(), None);
        let e = Aggregation::merge(&a, &b).expect_err("必须拒合并");
        assert!(e.iter().any(|r| r.contains("profile_type")), "{e:?}");
        assert!(e.iter().any(|r| r.contains("语义")), "{e:?}");
    }

    #[test]
    fn differing_periods_kill_the_count_claim_not_the_weights() {
        // §13.4 第 3 条：不同采样周期不能直接比原始 Sample Count
        let s = cpu("main;a 3\n");
        let a = Aggregation::new(
            "p10",
            &s,
            CpuSampling,
            NormOptions::default(),
            Some(10_000_000),
        );
        let b = Aggregation::new(
            "p20",
            &s,
            CpuSampling,
            NormOptions::default(),
            Some(20_000_000),
        );
        let m = Aggregation::merge(&a, &b).expect("同语义可合并");
        assert!(m.period_conflict);
        assert_eq!(m.total_weight, 6.0, "权重仍可加");
        assert!(m.count_claim().is_none(), "样本数口径必须关掉");
        // 两臂同一份数据：合并后 Self(a)=6、total=6 ⇒ 100%；百分比用的是权重而不是条数
        assert_eq!(m.self_pct("a"), Some(100.0));
    }

    #[test]
    fn percentages_carry_the_caveat() {
        let a = agg("main;a;b 7\n");
        assert_eq!(a.self_pct("b"), Some(100.0));
        assert_eq!(a.total_pct("main"), Some(100.0));
        assert!(a.caveat().contains("不等于"), "{}", a.caveat());
    }

    #[test]
    fn top_n_is_deterministic() {
        let a = agg("m;x 5\nm;y 5\nm;z 1\n");
        let t: Vec<String> = a.top(3).into_iter().map(|(k, _)| k).collect();
        // m 的 Total=11 最高；x/y 同权重 5 必须按键升序，否则跨轮不可复现
        assert_eq!(
            t,
            vec!["m".to_string(), "x".to_string(), "y".to_string()],
            "{t:?}"
        );
    }
}
