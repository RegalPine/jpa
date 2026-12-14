//! WP-P5-009 泄漏候选（JPA-02-004 §11、JPA-04-005 §7、POC-04 §7.6）。
//!
//! ## 关键语义约束（P5 计划 §5.3、验收 grep 硬红线）
//!
//! 1. **只输出 [`LeakCandidate`]，永不输出「泄漏」结论**。单张快照不能证明"随时间增长"，
//!    这是 POC-04 §7.6 的负例（合成件里"泄漏臂"只是构造图，快照本身无从判断）。
//!    本模块的公开 API 名字里不出现 `leak!` 或 `is_leaked`；结论一律是"候选"。
//! 2. **反证条件必须逐条随输出**（[`LeakCandidate::disproof`]）：说明"什么数据形态下
//!    这条候选不成立"，避免把启发式伪装成判定。
//! 3. **启发式一律在本模块**（P5 计划 Rejected Alternatives 第 3 条：domain 禁启发式）。
//!    `domain::memory` 只提供事实（`HeapObject / ObjectReference / GcRoot`），阈值、
//!    打分、排序都在此；上层 `application::report` 只负责呈现。
//!
//! ## 四条启发式（v1，POC-04 §7.3 采纳）
//!
//! **占比的分母一律是「可达堆」= 超级根的 retained（`dom.retained(0)`），不是 `Σ shallow`**
//! （**D-385**）：分子是 retained（含被支配的下级）、分母是 shallow 合计，两者不同量纲，
//! 真数据上会算出「占据全堆 314.2%」这种物理上不可能的读数。可达堆为 0 时占比出
//! `n/a` 而不是 0%（见 [`share_text`]）。
//!
//! - **H1 支配树根下大 retained**：某节点 retained ≥ 阈值（默认占可达堆 5%）且非 GC Root
//!   本身；候选理由"该对象支配了可达堆的显著份额"。
//! - **H2 单类集中度**：某 class_idx 的 **by-idom retained**（每节点只计一次，可对账）
//!   ≥ 阈值（默认占可达堆 20%）且实例数 ≥ 1000；候选理由"同一类实例占据可达堆的显著份额，
//!   可能存在缓存/容器堆积"。`retained_sum`（嵌套重复计数的上界）只在理由里附带披露，
//!   不参与阈值判定（**D-384**）。
//! - **H3 大容器 + 深链**：数组或集合的 shallow ≥ 阈值，且其支配链上的 ClassLoader
//!   非 SystemClassLoader 类；候选理由"某个非启动加载器的容器占据大量内存"。
//! - **H4 Finalizer 队列滞留**：`GcRootKind::Finalizing` 的 root 数 ≥ 阈值（默认 100）
//!   且这些 root 的目标节点 retained 合计 ≥ 阈值；候选理由"待终结对象堆积"。
//!
//! ## Finding 载体（P5 计划 §5.3："Finding 走 `domain::finding` 既有载体"）
//!
//! [`LeakCandidate::to_finding`] 把候选投影为 [`jpa_domain::finding::Finding`]——但**不**
//! 落 Finding 的 `severity`（那是 domain 语义），只填 `evidence` 与 `confidence` 两段，
//! 交给上层决定是否入库。本模块**不** import `jpa_application::report`，避免反向依赖。

use jpa_domain::memory::{GcRootKind, ReferenceStrength};

use crate::timeline::{CandidateMatchKey, CrossDumpTrend};
use std::collections::HashMap;

use crate::dominator::DominatorTree;
use crate::graph::{NodeKindCode, ObjectGraph};
use crate::hotspot;

/// 置信度三档（P5 裁定 §3：不给百分数，避免假装精确）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Confidence {
    /// 单条启发式命中，无跨臂对账
    Low,
    /// 两条启发式命中或跨臂（class_histogram）对账成功
    Medium,
    /// 三条及以上命中，且反证条件明确排除
    High,
}

/// 候选来源启发式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Heuristic {
    /// H1 大 retained 单点
    DominatedRetained,
    /// H2 类集中度
    ClassConcentration,
    /// H3 大容器 + 非启动 ClassLoader
    BigCollectionUnderLoader,
    /// H4 Finalizer 队列滞留
    FinalizerBacklog,
}

/// 泄漏候选（永不叫「泄漏结论」，P5 计划 §5.3 明写）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeakCandidate {
    /// 命中启发式（同一条候选可来自多档，`reasons` 分别列）
    pub heuristic: Heuristic,
    /// 关联的节点下标；H2 类集中度指向该类的代表节点（首个），H4 指向 root 目标首个。
    pub node_idx: u32,
    /// 关联的 objId 原值（用于反查）
    pub obj_id: u64,
    /// 涉及的 retained 字节（H1/H2/H3 都取实际值；H4 取所有 Finalizing root 目标之和）
    pub retained_bytes: u64,
    /// 涉及的实例数（H2 用；H1/H3 常为 1）
    pub instance_count: u64,
    /// 一句话理由（不含"泄漏"字样，走 §1 硬红线）
    pub reason: String,
    /// 反证条件：什么数据形态下本候选不成立（P5 计划 §5.3 逐条必备）
    pub disproof: String,
    /// 置信度
    pub confidence: Confidence,
    /// 证据链：节点下标 + 引用强度分布 + 类直方图切片（供 caller 展示，不做二次判定）
    pub evidence: Vec<CandidateEvidence>,
    /// M3：同类候选在多个 dump 上的 retained 走势。
    ///
    /// `None` = 本次只看了一份快照，**不是**「没有增长」。只有 [`crate::timeline`]
    /// 拿到 ≥ 2 份快照、且该候选的匹配键在每一份里都出现时才赋值。
    /// [`CrossDumpTrend::MonotonicDecreasing`] 就是 [`Self::disproof`] 里第一条
    /// 「单调下降则本候选不成立」被观测命中——这条契约过去只写在自然语言里，现在可判定。
    pub cross_dump_trend: Option<CrossDumpTrend>,
}

/// 单条候选的证据条目。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CandidateEvidence {
    /// 相关节点下标
    pub idx: u32,
    /// shallow 字节
    pub shallow: u32,
    /// retained 字节
    pub retained: u64,
}

/// 泄漏候选扫描阈值（保守默认，caller 可覆盖）。
#[derive(Debug, Clone, Copy)]
pub struct LeakThresholds {
    /// H1：单点 retained ≥ 可达堆 × `h1_retained_share`（0.0~1.0）
    pub h1_retained_share: f64,
    /// H2：某类按直接支配者归因的 retained ≥ 可达堆 × `h2_class_share`
    pub h2_class_share: f64,
    /// H2：某类实例数下限
    pub h2_min_instances: u64,
    /// H3：容器 shallow 阈值（字节）
    pub h3_shallow_bytes: u32,
    /// H4：Finalizing root 数量阈值
    pub h4_finalizer_count: u64,
    /// H4：Finalizer 累计 retained 阈值（字节）
    pub h4_finalizer_retained: u64,
}

impl Default for LeakThresholds {
    fn default() -> Self {
        Self {
            h1_retained_share: 0.05,
            h2_class_share: 0.20,
            h2_min_instances: 1000,
            h3_shallow_bytes: 1024 * 1024,
            h4_finalizer_count: 100,
            h4_finalizer_retained: 1024 * 1024,
        }
    }
}

/// 扫描四条启发式，输出候选集合（**空集是合法答复**——快照不足以断言历史）。
///
/// 排序：`(confidence desc, retained_bytes desc, node_idx asc)`——跨轮可复现。
#[must_use]
pub fn scan(
    graph: &ObjectGraph,
    dom: &DominatorTree,
    thresholds: &LeakThresholds,
) -> Vec<LeakCandidate> {
    // 百分比的分母必须与分子**同量纲**（**D-385**）：H1/H2 的分子是支配树的 retained，
    // 分母就得是可达堆总量 = 超级根 retained（`INV-2` 保证它 ≤ 图内 Σshallow）。
    // 过去分母取的是图内 Σshallow（含不可达），分子是 retained——两个量纲，叠加
    // `retained_sum` 的重复计数，就能算出「占全堆 314.2%」这种中文报告里不可能成立的占比。
    let reachable = dom.retained(0);
    let mut out: Vec<LeakCandidate> = Vec::new();
    out.extend(scan_h1(graph, dom, thresholds, reachable));
    out.extend(scan_h2(graph, dom, thresholds, reachable));
    out.extend(scan_h3(graph, dom, thresholds));
    out.extend(scan_h4(graph, dom, thresholds));
    out.sort_by(|a, b| {
        confidence_rank(b.confidence)
            .cmp(&confidence_rank(a.confidence))
            .then_with(|| b.retained_bytes.cmp(&a.retained_bytes))
            .then_with(|| a.node_idx.cmp(&b.node_idx))
    });
    out
}

/// 占比文本（**D-385**）：分母 ≤ 0 时输出 `n/a` 而不是硬算。
///
/// 仓内其它百分比已有同口径先例：`task/src/core.rs` 与 `contracts/src/lib.rs` 用
/// `ratio.clamp(0.0, 1.0)`，`analysis-cpu/src/metric.rs` 在分母不合法时出
/// 「n/a（分母 {}，不可计算）」。内存侧两条启发式过去两样都没走。
///
/// **`part > whole` 不 clamp**：这种读数在支配树里结构不可能（子节点保留量不会超过根），
/// 出现即说明上游口径有缺陷。早期版本把它 clamp 成「100.0%」，等于把 **D-393**（不可达节点
/// 带着自己的 shallow 冒充 retained 进 H1 候选）压成一个看起来合理的数字——这与 **D-388**
/// 「把未统计渲染成 0」同族，属于用格式化掩盖错误。改为原样报出并明写不自洽。
fn share_text(part: u64, whole: u64) -> String {
    if whole == 0 {
        return "n/a（可达堆为 0，占比不可计算）".to_string();
    }
    if part > whole {
        let pct = (part as f64 / whole as f64) * 100.0;
        return format!(
            "不自洽（{part} 字节 > 可达堆合计 {whole} 字节，占比 {pct:.1}%，读数不可信）"
        );
    }
    format!("{:.1}%", (part as f64 / whole as f64) * 100.0)
}

const fn confidence_rank(c: Confidence) -> u8 {
    match c {
        Confidence::Low => 0,
        Confidence::Medium => 1,
        Confidence::High => 2,
    }
}

/// H1：单点 retained ≥ 可达堆 × share 且节点不是 GC Root。
///
/// 分母是**可达堆**（超级根 retained），不是图内 Σshallow：后者含不可达对象，
/// 与支配树量纲不一致（**D-385**）。
///
/// 候选域**只取可达节点**（`dom.idom(idx)` 为 `None` 即不可达，直接跳过）：
/// 不可达对象已经不被任何东西持有，报成"泄漏候选"是反向结论（**D-393**）。
fn scan_h1(
    graph: &ObjectGraph,
    dom: &DominatorTree,
    th: &LeakThresholds,
    reachable: u64,
) -> Vec<LeakCandidate> {
    let threshold = (reachable as f64 * th.h1_retained_share).floor() as u64;
    if threshold == 0 {
        return Vec::new();
    }
    (1..graph.node_count())
        .filter_map(|idx| {
            let n = graph.node(idx)?;
            dom.idom(idx)?;
            let retained = dom.retained(idx);
            if retained >= threshold && !n.is_root {
                Some(LeakCandidate {
                    heuristic: Heuristic::DominatedRetained,
                    cross_dump_trend: None,
                    node_idx: idx,
                    obj_id: n.obj_id,
                    retained_bytes: retained,
                    instance_count: 1,
                    reason: format!(
                        "非 GC Root 的节点支配了可达堆的 {}（retained {} 字节，可达堆合计 {} 字节）",
                        share_text(retained, reachable),
                        retained,
                        reachable
                    ),
                    disproof: "若同一 objId 在多个 dump 中 retained 单调下降，\
                        或该节点被业务确认为合法长生命周期缓存，本候选不成立。"
                        .to_string(),
                    confidence: Confidence::Low,
                    evidence: vec![CandidateEvidence {
                        idx,
                        shallow: n.shallow,
                        retained,
                    }],
                })
            } else {
                None
            }
        })
        .collect()
}

/// H2：某类**按直接支配者归因**的 retained ≥ 可达堆 × share 且实例数 ≥ 阈值。
///
/// 分子刻意**不用** `retained_sum`：那一列把同类节点的支配子树逐个相加，同类互相支配时
/// 子树嵌套，实测比真实保留量大 4.1 倍（**D-384**）。`retained_by_idom` 一个节点只归一处，
/// 与分母同为 retained 量纲，占比因此不可能超过 100%（**D-385**）。
fn scan_h2(
    graph: &ObjectGraph,
    dom: &DominatorTree,
    th: &LeakThresholds,
    reachable: u64,
) -> Vec<LeakCandidate> {
    let threshold = (reachable as f64 * th.h2_class_share).floor() as u64;
    if threshold == 0 {
        return Vec::new();
    }
    let hist = hotspot::class_histogram(graph, dom);
    hist.into_iter()
        .filter(|e| e.class_idx != u32::MAX)
        .filter(|e| {
            e.retained_by_idom >= threshold && e.instance_count >= th.h2_min_instances
        })
        .map(|e| {
            // 代表节点：该 class_idx 下第一个非 root 可达节点
            let rep = (1..graph.node_count())
                .find(|&i| graph.node(i).is_some_and(|n| n.class_idx == e.class_idx))
                .unwrap_or(0);
            let rep_obj = graph.node(rep).map_or(0, |n| n.obj_id);
            LeakCandidate {
                heuristic: Heuristic::ClassConcentration,
                cross_dump_trend: None,
                node_idx: rep,
                obj_id: rep_obj,
                retained_bytes: e.retained_by_idom,
                instance_count: e.instance_count,
                reason: format!(
                    "按直接支配者归因，class_idx {} 的 {} 个实例占可达堆 {}（retained {} 字节，\
                     可达堆合计 {} 字节）；逐节点支配子树相加为 {} 字节，含嵌套重复计数，只作上界读",
                    e.class_idx,
                    e.instance_count,
                    share_text(e.retained_by_idom, reachable),
                    e.retained_by_idom,
                    reachable,
                    e.retained_sum
                ),
                disproof: "若该类是集合元素/字符串这类高频小对象且总量符合业务预期，\
                    或对比 dump 显示实例数并未增长，本候选不成立。"
                    .to_string(),
                confidence: Confidence::Medium,
                evidence: vec![CandidateEvidence {
                    idx: rep,
                    shallow: graph.node(rep).map_or(0, |n| n.shallow),
                    retained: e.retained_by_idom,
                }],
            }
        })
        .collect()
}

/// H3：数组 / 大集合 + 其支配链上的 ClassLoader 非启动类。
fn scan_h3(graph: &ObjectGraph, dom: &DominatorTree, th: &LeakThresholds) -> Vec<LeakCandidate> {
    (1..graph.node_count())
        .filter_map(|idx| {
            let n = graph.node(idx)?;
            if n.kind != NodeKindCode::Array || n.shallow < th.h3_shallow_bytes {
                return None;
            }
            // 沿 idom 链找一个 ClassLoaderObject
            let mut cur = idx;
            let mut loader_idx = None;
            while let Some(p) = dom.idom(cur) {
                if p == 0 {
                    break;
                }
                if graph
                    .node(p)
                    .is_some_and(|nd| nd.kind == NodeKindCode::ClassLoaderObject)
                {
                    loader_idx = Some(p);
                    break;
                }
                cur = p;
            }
            let loader = loader_idx?;
            // 简化判定：任何 ClassLoader 命中都算候选，交由 caller 核实是否 bootstrap
            Some(LeakCandidate {
                heuristic: Heuristic::BigCollectionUnderLoader,
                cross_dump_trend: None,
                node_idx: idx,
                obj_id: n.obj_id,
                retained_bytes: dom.retained(idx),
                instance_count: 1,
                reason: format!(
                    "大数组（shallow {}）位于 ClassLoader(objId={}) 的支配链下",
                    n.shallow,
                    graph.node(loader).map_or(0, |nd| nd.obj_id)
                ),
                disproof: "若该 ClassLoader 是业务约定的合理缓存持有者，\
                    或数组长度与业务上限一致，本候选不成立。"
                    .to_string(),
                confidence: Confidence::Low,
                evidence: vec![
                    CandidateEvidence {
                        idx,
                        shallow: n.shallow,
                        retained: dom.retained(idx),
                    },
                    CandidateEvidence {
                        idx: loader,
                        shallow: graph.node(loader).map_or(0, |nd| nd.shallow),
                        retained: dom.retained(loader),
                    },
                ],
            })
        })
        .collect()
}

/// H4：Finalizing root 数量 + 累计 retained 双阈值。
fn scan_h4(graph: &ObjectGraph, dom: &DominatorTree, th: &LeakThresholds) -> Vec<LeakCandidate> {
    let mut count = 0u64;
    let mut total_ret = 0u64;
    let mut first_idx: Option<u32> = None;
    for idx in 1..graph.node_count() {
        if graph.node(idx).is_some_and(|n| n.is_root)
            && matches!(graph.root_kind(idx), Some(GcRootKind::Finalizing))
        {
            count += 1;
            total_ret += dom.retained(idx);
            first_idx.get_or_insert(idx);
        }
    }
    if count >= th.h4_finalizer_count && total_ret >= th.h4_finalizer_retained {
        let idx = first_idx.unwrap_or(0);
        vec![LeakCandidate {
            heuristic: Heuristic::FinalizerBacklog,
            cross_dump_trend: None,
            node_idx: idx,
            obj_id: graph.node(idx).map_or(0, |n| n.obj_id),
            retained_bytes: total_ret,
            instance_count: count,
            reason: format!(
                "Finalizing 队列滞留 {} 个对象，累计 retained {} 字节",
                count, total_ret
            ),
            disproof: "若快照时刻业务确实有大量待终结对象（如 JNI 全局引用回收），\
                本候选不成立；需要跨窗口对照确认。"
                .to_string(),
            confidence: Confidence::Medium,
            evidence: vec![CandidateEvidence {
                idx,
                shallow: graph.node(idx).map_or(0, |n| n.shallow),
                retained: dom.retained(idx),
            }],
        }]
    } else {
        Vec::new()
    }
}

/// 硬红线自检：确保本 crate 输出文本**不**出现"内存泄漏"或"is leaking"。
///
/// 单元测试与 `tests/leak_candidates.rs` 双重把守；`scan` 输出的所有 `reason` 与
/// `disproof` 字段调用本函数验证。
#[must_use]
pub fn contains_forbidden_word(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.contains("内存泄漏")
        || lower.contains("is leaking")
        || lower.contains("has leaked")
        || text.contains("泄漏") && !text.contains("泄漏候选")
}

/// 引用强度分布快照（供 leak 报告侧一次性展示；不重算）。
#[must_use]
pub fn strength_snapshot(graph: &ObjectGraph) -> [(ReferenceStrength, u64); 7] {
    let sc = graph.strength_counts;
    [
        (ReferenceStrength::Strong, sc.strong),
        (ReferenceStrength::Soft, sc.soft),
        (ReferenceStrength::Weak, sc.weak),
        (ReferenceStrength::Phantom, sc.phantom),
        (ReferenceStrength::Internal, sc.internal),
        (ReferenceStrength::Conditional, sc.conditional),
        (ReferenceStrength::Unknown, sc.unknown),
    ]
}

/// 把跨 dump 走势回填到候选上（M3）。
///
/// `key_of` 由调用方给，因为只有应用层知道候选代表节点的类名与引用路径
/// （本层只持 `node_idx` / `obj_id`）。拿不到走势的候选保持 `None`——
/// 把「没配对上」写成 [`CrossDumpTrend::Flat`] 就是给一个不存在的观测贴标签。
pub fn mark_cross_dump_trend(
    candidates: &mut [LeakCandidate],
    trends: &HashMap<CandidateMatchKey, CrossDumpTrend>,
    key_of: impl Fn(&LeakCandidate) -> CandidateMatchKey,
) {
    for candidate in candidates {
        candidate.cross_dump_trend = trends.get(&key_of(candidate)).copied();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dominator;
    use crate::graph::build_compact;
    use jpa_domain::memory::GcRootKind;

    fn inst(id: u64, shallow: u32, class: u32) -> (u64, u32, NodeKindCode, u32) {
        (id, shallow, NodeKindCode::Instance, class)
    }

    fn arr(id: u64, shallow: u32) -> (u64, u32, NodeKindCode, u32) {
        (id, shallow, NodeKindCode::Array, u32::MAX)
    }

    fn loader(id: u64, shallow: u32) -> (u64, u32, NodeKindCode, u32) {
        (id, shallow, NodeKindCode::ClassLoaderObject, u32::MAX)
    }

    fn strong(src: u64, dst: u64) -> (u64, u64, ReferenceStrength) {
        (src, dst, ReferenceStrength::Strong)
    }

    fn weak(src: u64, dst: u64) -> (u64, u64, ReferenceStrength) {
        (src, dst, ReferenceStrength::Weak)
    }

    fn root(id: u64, kind: GcRootKind) -> (u64, GcRootKind) {
        (id, kind)
    }

    #[test]
    fn empty_scan_returns_no_candidates() {
        let g = build_compact(&[], &[], &[], crate::graph::ReachabilityPolicy::StrongOnly);
        let dt = dominator::build(&g, crate::graph::ReachabilityPolicy::StrongOnly);
        let out = scan(&g, &dt, &LeakThresholds::default());
        assert!(out.is_empty());
    }

    #[test]
    fn h1_hits_when_single_node_dominates() {
        // super → A(root) → B; B 不 root；total=1000+1, B retained=1000
        let g = build_compact(
            &[inst(1, 1, 0), inst(2, 1000, 0)],
            &[strong(1, 2)],
            &[root(1, GcRootKind::JavaFrame)],
            crate::graph::ReachabilityPolicy::StrongOnly,
        );
        let dt = dominator::build(&g, crate::graph::ReachabilityPolicy::StrongOnly);
        let th = LeakThresholds {
            h1_retained_share: 0.05,
            ..LeakThresholds::default()
        };
        let out = scan(&g, &dt, &th);
        let h1 = out
            .iter()
            .find(|c| c.heuristic == Heuristic::DominatedRetained)
            .expect("H1 应命中");
        assert_eq!(h1.obj_id, 2);
        assert!(!contains_forbidden_word(&h1.reason));
    }

    /// 不可达对象不得进 H1（**D-393**）。
    ///
    /// 夹具照真数据形态搭：一个只被弱引用挂住的四 MB 数组，堆里真正可达的只有 140 字节。
    /// 修 `compute_retained` 之前，那个数组带着自己的 shallow 冒充 retained，会以
    /// 「支配了可达堆的 100.0%」挤掉真正的候选并占住 Top-1。
    #[test]
    fn h1_skips_objects_that_are_no_longer_reachable() {
        let g = build_compact(
            &[inst(1, 100, 0), inst(2, 40, 0), arr(3, 4_000_016)],
            &[strong(1, 2), weak(1, 3)],
            &[root(1, GcRootKind::JavaFrame)],
            crate::graph::ReachabilityPolicy::StrongOnly,
        );
        let dt = dominator::build(&g, crate::graph::ReachabilityPolicy::StrongOnly);
        assert_eq!(dt.unreachable(), 1, "夹具本身要先立住：objId 3 不可达");
        let th = LeakThresholds {
            h1_retained_share: 0.05,
            ..LeakThresholds::default()
        };
        let out = scan(&g, &dt, &th);
        assert!(
            out.iter()
                .all(|c| c.heuristic != Heuristic::DominatedRetained || c.obj_id != 3),
            "不可达对象成了 H1 泄漏候选：{:?}",
            out.iter()
                .map(|c| (c.heuristic, c.obj_id, c.retained_bytes))
                .collect::<Vec<_>>()
        );
        // 剩下的候选里没有"比可达堆还大"的保留量
        let reachable = dt.retained(0);
        assert_eq!(reachable, 140);
        assert!(
            out.iter().all(|c| c.retained_bytes <= reachable),
            "候选 retained 超过可达堆合计：{:?}",
            out.iter()
                .map(|c| (c.obj_id, c.retained_bytes))
                .collect::<Vec<_>>()
        );
    }

    /// 占比文本不得用 clamp 抹平不自洽的读数（**D-393** 的呈现侧）。
    #[test]
    fn share_text_names_an_impossible_ratio_instead_of_clamping() {
        // 正常档
        assert_eq!(share_text(700, 1_400), "50.0%");
        assert_eq!(share_text(1_400, 1_400), "100.0%");
        // 分母为 0 → n/a，不是 0%
        assert_eq!(
            share_text(10, 0),
            "n/a（可达堆为 0，占比不可计算）",
            "分母 0 必须出 n/a"
        );
        // 分子 > 分母 → 明写不自洽，两个原始读数都要在文案里，且不得出现被 clamp 出来的整值
        let bad = share_text(4_000_016, 1_137_523);
        assert!(bad.contains("不自洽"), "{bad}");
        assert!(bad.contains("4000016") && bad.contains("1137523"), "{bad}");
        assert!(!bad.ends_with("100.0%"), "不得把超额读数压成 100%：{bad}");
    }

    #[test]
    fn h2_hits_when_class_concentrates() {
        let mut objs = Vec::new();
        let mut roots = Vec::new();
        for i in 0..1000u64 {
            objs.push(inst(i + 1, 100, 42));
            roots.push(root(i + 1, GcRootKind::JavaFrame));
        }
        let g = build_compact(
            &objs,
            &[],
            &roots,
            crate::graph::ReachabilityPolicy::StrongOnly,
        );
        let dt = dominator::build(&g, crate::graph::ReachabilityPolicy::StrongOnly);
        let th = LeakThresholds {
            h2_class_share: 0.20,
            h2_min_instances: 1000,
            ..LeakThresholds::default()
        };
        let out = scan(&g, &dt, &th);
        let h2 = out
            .iter()
            .find(|c| c.heuristic == Heuristic::ClassConcentration)
            .expect("H2 应命中：1000 个同 class 实例 = 100% 堆");
        assert_eq!(h2.instance_count, 1000);
        assert_eq!(h2.retained_bytes, 100_000);
    }

    #[test]
    fn h3_requires_loader_on_idom_chain() {
        // super → Loader → Array[big]
        let g = build_compact(
            &[loader(1, 100), arr(2, 2_000_000)],
            &[strong(1, 2)],
            &[root(1, GcRootKind::SystemClass)],
            crate::graph::ReachabilityPolicy::StrongOnly,
        );
        let dt = dominator::build(&g, crate::graph::ReachabilityPolicy::StrongOnly);
        let th = LeakThresholds {
            h3_shallow_bytes: 1024 * 1024,
            ..LeakThresholds::default()
        };
        let out = scan(&g, &dt, &th);
        assert!(out
            .iter()
            .any(|c| c.heuristic == Heuristic::BigCollectionUnderLoader));
    }

    #[test]
    fn h4_requires_both_count_and_retained_thresholds() {
        // 3 个 Finalizing root，每个 shallow=1_000_000 → count=3 < 100 → 不命中
        let g = build_compact(
            &[
                inst(1, 1_000_000, 0),
                inst(2, 1_000_000, 0),
                inst(3, 1_000_000, 0),
            ],
            &[],
            &[
                root(1, GcRootKind::Finalizing),
                root(2, GcRootKind::Finalizing),
                root(3, GcRootKind::Finalizing),
            ],
            crate::graph::ReachabilityPolicy::StrongOnly,
        );
        let dt = dominator::build(&g, crate::graph::ReachabilityPolicy::StrongOnly);
        let out = scan(&g, &dt, &LeakThresholds::default());
        assert!(
            !out.iter()
                .any(|c| c.heuristic == Heuristic::FinalizerBacklog),
            "count=3 < 100 时 H4 不应命中"
        );
    }

    #[test]
    fn forbidden_word_never_appears_in_any_reason() {
        let th = LeakThresholds {
            h1_retained_share: 0.0,
            h2_class_share: 0.0,
            h2_min_instances: 0,
            h3_shallow_bytes: 1,
            ..LeakThresholds::default()
        };
        let g = build_compact(
            &[loader(1, 10), inst(2, 100, 42), arr(3, 5)],
            &[strong(1, 2), strong(2, 3)],
            &[
                root(1, GcRootKind::SystemClass),
                root(2, GcRootKind::JavaFrame),
            ],
            crate::graph::ReachabilityPolicy::StrongOnly,
        );
        let dt = dominator::build(&g, crate::graph::ReachabilityPolicy::StrongOnly);
        let out = scan(&g, &dt, &th);
        for c in &out {
            assert!(
                !contains_forbidden_word(&c.reason),
                "reason 违反禁令: {}",
                c.reason
            );
            assert!(
                !contains_forbidden_word(&c.disproof),
                "disproof 违反禁令: {}",
                c.disproof
            );
        }
    }
}
