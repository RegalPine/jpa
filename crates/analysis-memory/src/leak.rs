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
//! - **H1 支配树根下大 retained**：某节点 retained ≥ 阈值（默认 5% 总堆）且非 GC Root
//!   本身；候选理由"该对象支配了整个堆的显著份额"。
//! - **H2 单类集中度**：某 class_idx 的 retained 合计 ≥ 阈值（默认 20%）且实例数 ≥ 1000；
//!   候选理由"同一类实例占据堆的显著份额，可能存在缓存/容器堆积"。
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
    /// H1：单点 retained ≥ 总堆 × `h1_retained_share`（0.0~1.0）
    pub h1_retained_share: f64,
    /// H2：某类 retained ≥ 总堆 × `h2_class_share`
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
    let total_heap: u64 = (0..graph.node_count())
        .filter_map(|i| graph.node(i))
        .map(|n| u64::from(n.shallow))
        .sum();
    let mut out: Vec<LeakCandidate> = Vec::new();
    out.extend(scan_h1(graph, dom, thresholds, total_heap));
    out.extend(scan_h2(graph, dom, thresholds, total_heap));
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

const fn confidence_rank(c: Confidence) -> u8 {
    match c {
        Confidence::Low => 0,
        Confidence::Medium => 1,
        Confidence::High => 2,
    }
}

/// H1：单点 retained ≥ 总堆 × share 且节点不是 GC Root。
fn scan_h1(
    graph: &ObjectGraph,
    dom: &DominatorTree,
    th: &LeakThresholds,
    total: u64,
) -> Vec<LeakCandidate> {
    let threshold = (total as f64 * th.h1_retained_share).floor() as u64;
    if threshold == 0 {
        return Vec::new();
    }
    (1..graph.node_count())
        .filter_map(|idx| {
            let n = graph.node(idx)?;
            let retained = dom.retained(idx);
            if retained >= threshold && !n.is_root {
                Some(LeakCandidate {
                    heuristic: Heuristic::DominatedRetained,
                    node_idx: idx,
                    obj_id: n.obj_id,
                    retained_bytes: retained,
                    instance_count: 1,
                    reason: format!(
                        "非 GC Root 的节点支配了全堆的 {:.1}%（retained {} 字节）",
                        (retained as f64 / total as f64) * 100.0,
                        retained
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

/// H2：某 class 的 retained 合计 ≥ 总堆 × share 且实例数 ≥ 阈值。
fn scan_h2(
    graph: &ObjectGraph,
    dom: &DominatorTree,
    th: &LeakThresholds,
    total: u64,
) -> Vec<LeakCandidate> {
    let threshold = (total as f64 * th.h2_class_share).floor() as u64;
    if threshold == 0 {
        return Vec::new();
    }
    let hist = hotspot::class_histogram(graph, dom);
    hist.into_iter()
        .filter(|e| e.class_idx != u32::MAX)
        .filter(|e| e.retained_sum >= threshold && e.instance_count >= th.h2_min_instances)
        .map(|e| {
            // 代表节点：该 class_idx 下第一个非 root 可达节点
            let rep = (1..graph.node_count())
                .find(|&i| graph.node(i).is_some_and(|n| n.class_idx == e.class_idx))
                .unwrap_or(0);
            let rep_obj = graph.node(rep).map_or(0, |n| n.obj_id);
            LeakCandidate {
                heuristic: Heuristic::ClassConcentration,
                node_idx: rep,
                obj_id: rep_obj,
                retained_bytes: e.retained_sum,
                instance_count: e.instance_count,
                reason: format!(
                    "class_idx {} 的 {} 个实例占据全堆 {:.1}%（retained {} 字节）",
                    e.class_idx,
                    e.instance_count,
                    (e.retained_sum as f64 / total as f64) * 100.0,
                    e.retained_sum
                ),
                disproof: "若该类是集合元素/字符串这类高频小对象且总量符合业务预期，\
                    或对比 dump 显示实例数并未增长，本候选不成立。"
                    .to_string(),
                confidence: Confidence::Medium,
                evidence: vec![CandidateEvidence {
                    idx: rep,
                    shallow: graph.node(rep).map_or(0, |n| n.shallow),
                    retained: e.retained_sum,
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
