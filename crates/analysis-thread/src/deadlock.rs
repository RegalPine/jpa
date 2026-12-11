//! 等待图环检测与死锁候选分级（**WP-P3-011 补交**，JPA-04-007 §11、JPA-02-006 §14）。
//!
//! 输入 [`BuiltGraph`]，输出 [`DeadlockCandidate`] 清单。三件事是本模块的全部职责，
//! 且每一件都在规范里有对应的硬禁令：
//!
//! | 做的事 | 禁令 |
//! |---|---|
//! | 只在 `is_cycle_admissible()` 的边上找环 | §10.2 末段：持有者未知的边不得参与环检测 |
//! | 每个环出 2n 条逐跳证据（`thread→lock→owner` + 原文定位） | §11.5 第 2 条、§19.7 第 7 条 |
//! | 等级受图完备度封顶，且单次快照永不 `CONFIRMED` | §11.3 硬禁令第 2 条 |
//!
//! # 为什么类型叫 `DeadlockCandidate` 而本模块不产「死锁」
//!
//! 单次 Thread Dump 只证明「采样瞬间这个环成立」，证明不了「它们一直卡着」
//! （`JPA-02-006 §21.4` 第 5 条 / 计划 §Stage 4 语义约束）。因此本模块的最高输出
//! 档位由 [`DeadlockInput::snapshot_count`] 决定：少于两份快照时，即使 JVM 自己
//! 写了 `Found one Java-level deadlock`，也停在 [`DeadlockGrade::Candidate`]——
//! JVM 自述在这里的作用是**对照**（[`DeadlockReport::agrees_with_jvm_self_report`]），
//! 不是升级依据。
//!
//! # 环的表示：线程 ↔ 锁交替
//!
//! [`DeadlockCandidate::cycle`] 取 `[t1, L1, t2, L2, …]`，而 [`DeadlockCandidate::hops`]
//! 每个节点一条（等待跳 + 持有跳交替），因此 `hops.len() == cycle.len()` 恒成立——
//! 这正是 domain 侧 [`DeadlockCandidate::evidence_is_complete`] 的判据。少一条跳
//! 就是有一条边不可回溯，宁可判「证据不完整」也不报环。
//!
//! # 重入自环与三元环
//!
//! 同线程既等又持同一地址在建图阶段就不成边（见 [`crate::wait_graph`]），因此
//! POC-11 的 `selflock` 件在这里是 0 环而不是 1 环；`threeway` 件是 1 个三元环，
//! 用来证明检测器不只支持二元互等。

use std::collections::{BTreeMap, BTreeSet};

use jpa_domain::ids::{DeadlockId, RelationId, ThreadId};
use jpa_domain::lock::{
    CollectionCompleteness, DeadlockCandidate, DeadlockGrade, DeadlockType, SelfReportConsistency,
    WaitEdge, WaitGraphNode, WaitHopEvidence,
};
use jpa_domain::quality::Presence;
use jpa_domain::thread::Thread;

use crate::wait_graph::BuiltGraph;

/// 单次检测允许的最大环数（§10.4 的遍历预算）。
///
/// 真实 dump 里的死锁环数量级是 1~10（POC-11 最多 1 个、GD-S07 两个），超过
/// 几百个必然是在一张病态图上打转。超限即停止并声明残缺，而不是让 CLI 卡死。
pub const MAX_CYCLE_BUDGET: usize = 512;

/// 单次快照下允许的最高档位（§11.3「仅单次快照 → 只能表达死锁候选」）。
pub const SINGLE_SNAPSHOT_CEILING: DeadlockGrade = DeadlockGrade::Candidate;

/// 反证条件（§11.5 第 5 条：候选必须附带「什么情况下不成立」）。
///
/// 措辞写死在常量里而不是让调用方自填，是因为报告层的免责段与这里的说法
/// 必须逐字一致——不一致就会出现「报告说候选、Finding 说确认」的分裂。
pub const COUNTER_EVIDENCE: &str =
    "若在两次采样之间该锁已被释放，则本候选不成立；单次线程快照不能证明持续阻塞";

/// 检测输入。
#[derive(Debug)]
pub struct DeadlockInput<'a> {
    /// 已建好的等待图（含逐边依据）
    pub built: &'a BuiltGraph,
    /// 本次判定实际用了几份独立快照。
    ///
    /// `< 2` 时等级封顶 [`SINGLE_SNAPSHOT_CEILING`]。由调用方如实声明：
    /// 同一份 dump 解析出多个线程块**不算**多份快照。
    pub snapshot_count: u64,
    /// JVM 自述的死锁段数（`Found one Java-level deadlock` 出现次数）。
    /// `None` = 本批数据没有自述通道（如只有 JFR 时）。
    pub jvm_self_report_sections: Option<u64>,
    /// 线程清单（只为把身份渲染成线程名，不参与判环）
    pub threads: &'a [Thread],
    /// 锁清单（同上，渲染成对象地址原文）
    pub locks: &'a [jpa_domain::lock::Lock],
}

/// 一次死锁检测的完整输出。
#[derive(Debug, Clone, PartialEq)]
pub struct DeadlockReport {
    /// 检出的死锁候选（按环内首个线程的稳定序排列）
    pub candidates: Vec<DeadlockCandidate>,
    /// 检出的环数（= `candidates.len()`，单列是为了让对账口径写得出来）
    pub cycle_count: usize,
    /// 环上线程总数（GD-S07 是 4，POC-11 `threeway` 是 3）
    pub cycle_thread_count: usize,
    /// 与 JVM 自述的一致性（§11.5 第 6 条）
    pub self_report: SelfReportConsistency,
    /// JVM 自述段数原值
    pub self_report_sections: Option<u64>,
    /// 因持有者未知而未参与环检测的边数（§11.5 第 4 条）
    pub excluded_edge_count: u64,
    /// 图完备度（决定等级上限）
    pub graph_completeness: CollectionCompleteness,
    /// 遍历预算是否合法（`max_depth == 0` 时为 false，此时不做环检测）
    pub budget_valid: bool,
    /// 因超出 [`MAX_CYCLE_BUDGET`] 而未继续搜索
    pub truncated: bool,
}

impl DeadlockReport {
    /// 与 JVM 自述是否**同真同假**（计划 §Stage 4 验收：POC-11 的 11/11 就是这个）。
    ///
    /// 只比「有没有」而不比「几个」：`Found N deadlock.` 的 N 在不同 JDK 版本里
    /// 语义并不一致，而「JVM 报了环 / 没报环」是稳定的对照面。数量差异另外由
    /// [`SelfReportConsistency::Inconsistent`] 表达并保留双方原值。
    #[must_use]
    pub fn agrees_with_jvm_self_report(&self) -> bool {
        match self.self_report_sections {
            None => true,
            Some(sections) => (sections > 0) == (self.cycle_count > 0),
        }
    }

    /// 本批数据能否给出「没有死锁」这句否定结论。
    #[must_use]
    pub fn negative_is_assertable(&self) -> bool {
        self.budget_valid && self.graph_completeness == CollectionCompleteness::Complete
    }
}

/// 在等待图上找环并定级。
#[must_use]
pub fn detect(input: &DeadlockInput<'_>) -> DeadlockReport {
    let graph = &input.built.graph;
    let budget_valid = graph.traversal_budget_is_valid();
    let mut report = DeadlockReport {
        candidates: Vec::new(),
        cycle_count: 0,
        cycle_thread_count: 0,
        self_report: SelfReportConsistency::NotReported,
        self_report_sections: input.jvm_self_report_sections,
        excluded_edge_count: input.built.dangling_edge_count,
        graph_completeness: graph.completeness,
        budget_valid,
        truncated: false,
    };
    // 预算非法时不做无界遍历（§18 约束 4：预算非法时拒绝而不是无界运行）
    if !budget_valid {
        report.self_report = consistency(0, input.jvm_self_report_sections);
        return report;
    }

    // 只取可参与环检测的边；悬挂边与无证据边在此排除并计入 `excluded_edge_count`
    let mut outgoing: BTreeMap<ThreadId, Vec<&WaitEdge>> = BTreeMap::new();
    for edge in graph.cycle_admissible_edges() {
        if let Presence::Measured(blocker) = edge.blocking_thread {
            outgoing.entry(blocker).or_default();
            outgoing.entry(edge.waiting_thread).or_default().push(edge);
        }
    }
    for bucket in outgoing.values_mut() {
        bucket.sort_by_key(|edge| edge.relation_id.to_string());
    }

    let ceiling = graph.completeness.deadlock_grade_ceiling();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut rings: Vec<Vec<RelationId>> = Vec::new();
    for start in outgoing.keys().copied().collect::<Vec<_>>() {
        let mut path: Vec<ThreadId> = Vec::new();
        let mut on_path: BTreeSet<ThreadId> = BTreeSet::new();
        let mut trail: Vec<RelationId> = Vec::new();
        walk(
            start,
            &outgoing,
            &mut path,
            &mut on_path,
            &mut trail,
            graph.max_depth,
            &mut seen,
            &mut rings,
        );
        if rings.len() >= MAX_CYCLE_BUDGET {
            report.truncated = true;
            break;
        }
    }

    // 与 JVM 自述的对照按「检出环数」而不是「可结论环数」：计对账的是候选
    // （计划 §Stage 4 的 11/11），等级只表达置信度。因数据质量而降级不能伪装成
    // 「没找到环」——那会把一个 PARTIAL 图报成与自述不一致。
    let batch_consistency = consistency(rings.len() as u64, input.jvm_self_report_sections);
    for ring in &rings {
        let candidate = build_candidate(ring, input, ceiling, batch_consistency);
        report.cycle_thread_count += candidate.cycle.len() / 2;
        report.candidates.push(candidate);
    }
    report.candidates.sort_by(|a, b| {
        a.cycle
            .first()
            .map(|node| node.key.as_str())
            .unwrap_or("")
            .cmp(b.cycle.first().map(|node| node.key.as_str()).unwrap_or(""))
    });
    report.cycle_count = report.candidates.len();
    report.self_report = batch_consistency;
    report
}

/// 深度优先走环：回到路径上的节点即为环。
///
/// 与「按 tid 区间猜」不同，这里完全不看 tid（POC-11 实测 20↔21、22↔23、24↔25
/// 四例 tid 交叠，按区间判身份会造出不存在的边）。环去重按**节点集合**而不是
/// 起点，因此 `t1→t2→t1` 从任一端出发都只记一次。
#[allow(clippy::too_many_arguments)]
fn walk(
    current: ThreadId,
    outgoing: &BTreeMap<ThreadId, Vec<&WaitEdge>>,
    path: &mut Vec<ThreadId>,
    on_path: &mut BTreeSet<ThreadId>,
    trail: &mut Vec<RelationId>,
    max_depth: u32,
    seen: &mut BTreeSet<String>,
    rings: &mut Vec<Vec<RelationId>>,
) {
    if path.len() as u32 > max_depth {
        return;
    }
    path.push(current);
    on_path.insert(current);
    for edge in outgoing.get(&current).map(|v| v.as_slice()).unwrap_or(&[]) {
        let Some(next) = edge.blocking_thread.value().copied() else {
            continue;
        };
        if on_path.contains(&next) {
            let start = path.iter().position(|id| *id == next);
            let Some(start) = start else { continue };
            let ring_threads = &path[start..];
            if ring_threads.len() < 2 {
                continue;
            }
            let mut keys: Vec<String> = ring_threads.iter().map(ToString::to_string).collect();
            keys.sort();
            if seen.insert(keys.join("|")) {
                // 环的边 = 从 `next` 起走完 ring 的那几跳 + 当前这条回边。
                // `trail` 里只有「节点 i → 节点 i+1」的边，闭合边还没入栈，
                // 所以环边数 = `path.len() - start` 但 `trail[start..]` 只有
                // `path.len() - start - 1` 条，必须显式补上 `edge.relation_id`。
                let mut ring_edges = trail[start..].to_vec();
                ring_edges.push(edge.relation_id);
                if rings.len() < MAX_CYCLE_BUDGET {
                    rings.push(ring_edges);
                }
            }
            continue;
        }
        trail.push(edge.relation_id);
        walk(next, outgoing, path, on_path, trail, max_depth, seen, rings);
        trail.pop();
        if rings.len() >= MAX_CYCLE_BUDGET {
            break;
        }
    }
    path.pop();
    on_path.remove(&current);
}

/// 由一条环（按边序）构造死锁候选。
///
/// `batch` 是整批检测结果的一致性判定：单个候选无法自己判断「本批共几个环」，
/// 而 §11.5 第 6 条比的就是环数与自述数，因此候选只携带整批结论。
fn build_candidate(
    ring: &[RelationId],
    input: &DeadlockInput<'_>,
    ceiling: DeadlockGrade,
    batch: SelfReportConsistency,
) -> DeadlockCandidate {
    let built = input.built;
    let edges: Vec<&WaitEdge> = ring
        .iter()
        .filter_map(|id| {
            built
                .graph
                .edges
                .iter()
                .find(|edge| edge.relation_id == *id)
        })
        .collect();

    let mut cycle: Vec<WaitGraphNode> = Vec::new();
    let mut hops: Vec<WaitHopEvidence> = Vec::new();
    let mut stamps: Vec<jpa_kernel::Timestamp> = Vec::new();
    let mut aqs_edges = 0usize;
    let mut monitor_edges = 0usize;

    for edge in &edges {
        let note = built.provenance.get(&edge.relation_id);
        if note.is_some_and(|note| note.is_aqs_side()) {
            aqs_edges += 1;
        } else {
            monitor_edges += 1;
        }
        let waiter_key = thread_key(input.threads, edge.waiting_thread);
        let holder_key = edge.blocking_thread.value().map_or_else(
            || "OWNER_UNKNOWN".to_string(),
            |id| thread_key(input.threads, *id),
        );
        let lock_key = lock_key(input.locks, edge.resource_id);

        cycle.push(WaitGraphNode::thread(edge.waiting_thread));
        cycle.push(WaitGraphNode::lock(edge.resource_id));
        // 等待跳：thread → lock（谁在等这把锁）
        hops.push(WaitHopEvidence {
            thread_key: waiter_key.clone(),
            lock_key: lock_key.clone(),
            owner: Presence::measured(holder_key.clone()),
            locator: note
                .map(|note| note.wait_locator.clone())
                .or_else(|| {
                    edge.evidence_source
                        .first()
                        .map(|item| item.locator.clone())
                })
                .unwrap_or_default(),
            source: note.map(|note| note.wait_source).unwrap_or_default(),
        });
        // 持有跳：lock → owner（这把锁在谁手里）
        hops.push(WaitHopEvidence {
            thread_key: holder_key,
            lock_key,
            owner: edge
                .blocking_thread
                .value()
                .map(|id| Presence::measured(thread_key(input.threads, *id)))
                .unwrap_or_else(|| {
                    Presence::absent(jpa_domain::quality::AbsentReason::NotRequested)
                }),
            locator: note
                .and_then(|note| note.hold_locator.clone())
                .or_else(|| edge.evidence_source.get(1).map(|item| item.locator.clone()))
                .unwrap_or_default(),
            source: note
                .and_then(|note| note.hold_source)
                .unwrap_or(jpa_domain::lock::LockEventSource::ThreadDumpText),
        });
        if let Some(at) = &edge.wait_start_time {
            stamps.push(at.clone());
        }
    }

    let evidence_complete = edges.len() == cycle.len() / 2
        && edges.len() * 2 == hops.len()
        && hops.iter().all(|hop| !hop.locator.trim().is_empty());
    let grade = grade(input.snapshot_count, evidence_complete, ceiling);
    let deadlock_type = match (monitor_edges, aqs_edges) {
        (0, 0) => DeadlockType::UnknownDeadlock,
        (_, 0) => DeadlockType::MonitorDeadlock,
        (0, _) => DeadlockType::OwnableSynchronizerDeadlock,
        _ => DeadlockType::MixedLockDeadlock,
    };

    let mut candidate =
        DeadlockCandidate::new(DeadlockId::new(), grade, deadlock_type, COUNTER_EVIDENCE);
    candidate.cycle = cycle;
    candidate.hops = hops;
    candidate.edges = edges.iter().map(|edge| edge.relation_id).collect();
    candidate.observed_at = stamps;
    candidate.graph_completeness = built.graph.completeness;
    candidate.excluded_edge_count = built.dangling_edge_count;
    candidate.self_report = batch;
    candidate.self_report_count = input
        .jvm_self_report_sections
        .filter(|sections| *sections > 0);
    candidate
}

/// 定级：证据齐全度、快照份数、图完备度上限三者共同决定。
fn grade(snapshot_count: u64, evidence_complete: bool, ceiling: DeadlockGrade) -> DeadlockGrade {
    // 闭环但有一条边证据不可回溯 → 只到「可能存在循环等待」
    let base = if evidence_complete {
        DeadlockGrade::Candidate
    } else {
        DeadlockGrade::PotentialCircularWait
    };
    // 单次快照不得升到 CONFIRMED（§11.3 表格第二行的「或仅单次快照」）
    if snapshot_count < 2 {
        return base.max(ceiling);
    }
    // 多份快照 + 图完整 + 证据齐全才允许 CONFIRMED
    let reached = if ceiling == DeadlockGrade::Confirmed && evidence_complete {
        DeadlockGrade::Confirmed
    } else {
        base
    };
    reached.max(ceiling)
}

/// 一致性三档（§11.5 第 6 条）。
///
/// 自述为 0 时是 `NOT_REPORTED` 而不是 `CONSISTENT`：没有自述通道就等于没有对照，
/// 把「没人反对」写成「一致」是 §11.3 硬禁令第 3 条要避免的择一掩盖。
fn consistency(cycles: u64, declared: Option<u64>) -> SelfReportConsistency {
    match declared {
        None => SelfReportConsistency::NotReported,
        Some(0) => SelfReportConsistency::NotReported,
        Some(sections) if sections == cycles => SelfReportConsistency::Consistent,
        Some(_) => SelfReportConsistency::Inconsistent,
    }
}

/// 把线程身份渲染成可读键：优先线程名，空名退回 JVM 线程号，清单里没有则用身份串。
///
/// 键必须按**内容**而不是行号（计划 §Stage 4 对账口径：GD-S07 同进程两采样
/// 行号差 `−1`，POC-11 不同进程行号与锁地址都变），而线程名在两侧都稳定。
fn thread_key(threads: &[Thread], id: ThreadId) -> String {
    threads
        .iter()
        .find(|thread| thread.id == id)
        .map(|thread| {
            thread
                .thread_name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(ToString::to_string)
                .unwrap_or_else(|| thread.identity.jvm_thread_id.to_string())
        })
        .unwrap_or_else(|| id.to_string())
}

/// 把锁身份渲染成对象地址原文。
fn lock_key(locks: &[jpa_domain::lock::Lock], id: jpa_domain::ids::LockId) -> String {
    locks
        .iter()
        .find(|lock| lock.id == id)
        .map(|lock| {
            lock.object_reference
                .clone()
                .unwrap_or_else(|| lock.runtime_id.clone())
        })
        .unwrap_or_else(|| id.to_string())
}
