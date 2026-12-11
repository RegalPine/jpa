//! 线程等待关系与锁拥有关系模型（**WP-P3-010 补交**，JPA-04-007 §10、JPA-02-006 §14.2）。
//!
//! 本模块把归一后的 [`LockEvent`] 流投影成一张 [`WaitForGraph`]：谁在等什么资源、
//! 那个资源此刻在谁手里。它是 P6 唯一的等待图类型——`analysis-lock::graph` 的
//! 「锁 → 持有者 → 等待者」是同一张图的另一种投影（JPA-04-007 §10.1 明文
//! 「不得建第二套图类型」），两个 crate 之间因此不建依赖边，共享只经由 domain。
//!
//! # 三条建边规则来自 §10.2，且是类型约束不是运行期约定
//!
//! 1. **等待主体明确** → [`WaitEdge::waiting_thread`] 必填；
//! 2. **等待资源明确** → [`WaitEdge::resource_id`] 必填；
//! 3. **持有者有依据** → [`WaitEdge::blocking_thread`] 用 [`Presence`]：反查不到
//!    持有者就落 `Absent`，**绝不**从「谁曾持锁」猜「谁现在持锁」。
//!
//! 第 3 条同时是本模块与 `parser-thread-dump` 的分工线：解析器只写
//! `owner_of_waited_lock=UNKNOWN`（它不做全快照反查，JPA-07-004 §2.3 明确解析器
//! 不越界），「在同快照内按锁地址反查持有者」是分析层职责，落在 [`build`] 里。
//!
//! # 重入不是死锁
//!
//! 同一线程既等又持同一地址时**不建边**（§10.2 末段 / POC-11 `selflock` 反例件：
//! 把 `owner == waiter` 当环的实现会在那里误报）。
//!
//! # 悬挂边必须报数而不是丢弃
//!
//! [`BuiltGraph::dangling_edge_count`] 与 [`BuiltGraph::holder_conflict_count`]
//! 进入 [`WaitForGraph::completeness`] 的分档，再由 [`crate::deadlock`] 转成
//! 「没有环」与「证据不足以判环」的区别（§11.5 第 4 条）。少了这一层，
//! 未加 `-l` 的 dump 会给出一个漂亮的「没有死锁」。

use std::collections::{BTreeMap, BTreeSet};

use jpa_domain::ids::{LockId, RelationId, ThreadId};
use jpa_domain::lock::{
    CollectionCompleteness, EvidenceRef, Lock, LockEvent, LockEventSource, WaitEdge, WaitForGraph,
    WaitGraphNode,
};
use jpa_domain::quality::{AbsentReason, Presence};
use jpa_domain::thread::Thread;
use jpa_kernel::{Confidence, EvidenceId, QualityState, Timestamp};

/// 单次建图的遍历深度上界默认值（§10.4 的兜底参数）。
///
/// 取 64 而不是「不设限」：§10.4 要求超预算时**声明被裁剪边数**，而无界遍历在
/// 几千线程的 dump 上会把一次 CLI 调用变成分钟级卡顿。64 远大于实测最长环
/// （POC-11 的 `threeway` 是 3 跳），因此不构成对真实环的截断。
pub const DEFAULT_MAX_DEPTH: u32 = 64;

/// 无定位证据时的占位串。
///
/// 刻意不是一个空串：空串会让 [`EvidenceRef::new`] 直接拒绝该证据，进而让整条边
/// 不可参与环检测——那是正确行为，但排查时看不到「为什么这条边被排除」。留一个
/// 显式哨兵，环检测照旧排除它，而报告能解释排除原因（§11.5 第 4 条）。
const UNLOCATED: &str = "unlocated";

/// 建图输入。
#[derive(Debug)]
pub struct GraphInput<'a> {
    /// 参与本次观测的线程（用于校验事件里的线程身份是否可解析）
    pub threads: &'a [Thread],
    /// 参与本次观测的锁（身份旁表；建边判据不看它，只看事件）
    pub locks: &'a [Lock],
    /// 归一后的锁事件（三源归一的产物，见 `analysis_lock::normalize`）
    pub events: &'a [LockEvent],
    /// 本次观测时刻（§11.5 第 3 条：结论必须带检测时间）
    pub observed_at: Timestamp,
    /// 遍历深度上界；0 视为非法配置（[`WaitForGraph::traversal_budget_is_valid`]）
    pub max_depth: u32,
}

/// 一条边的原文依据（等待侧 + 持有侧各一份）。
///
/// **为什么 domain 的 [`WaitEdge`] 装不下这些**：`WaitEdge.evidence_source` 是
/// 一个无序集合语义的 `Vec<EvidenceRef>`，而死锁证据要「逐跳 `thread→lock→owner`
/// 行号」（§11.5 第 2 条）——即必须区分哪一条是等待行、哪一条是持有行，还要知道
/// 等待形态是监视器还是 AQS（§11.4 的混合环判定靠它）。把这两件事塞回
/// `EvidenceRef` 的顺序里等于让下游靠下标猜，因此本层显式建一张旁表。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeProvenance {
    /// 该边的关系标识（与 [`WaitEdge::relation_id`] 一一对应）
    pub relation_id: RelationId,
    /// 等待侧事件形态（`MonitorAwait` / `AqsConditionWait` / …）
    pub wait_kind: jpa_domain::lock::LockEventKind,
    /// 等待侧来源
    pub wait_source: LockEventSource,
    /// 等待侧定位（原文行号 / 事件偏移）
    pub wait_locator: String,
    /// 持有侧定位；悬挂边为 `None`
    pub hold_locator: Option<String>,
    /// 持有侧来源
    pub hold_source: Option<LockEventSource>,
}

impl EdgeProvenance {
    /// 本边是否是 AQS / ownable 侧的边（§11.4 环类型判定的最小分界）。
    ///
    /// 判据只取等待形态，不看持有侧：`- parking to wait for` 的持有一定做在
    /// ownable 段里，而 `- waiting to lock` 一定做在 `- locked` 里，两者不会交叉；
    /// 拿持有侧再判一次只会引入「两侧说法不同时算哪侧」这个新问题。
    #[must_use]
    pub fn is_aqs_side(&self) -> bool {
        matches!(
            self.wait_kind,
            jpa_domain::lock::LockEventKind::AqsConditionWait
                | jpa_domain::lock::LockEventKind::ThreadPark
                | jpa_domain::lock::LockEventKind::OwnableSynchronizerHold
        )
    }
}

/// 建图结果 + 建图过程的计数与逐边依据。
///
/// 过程计数不是日志而是**结论的一部分**：`deadlock.rs` 要靠它们区分
/// 「没有环」与「环被证据缺口挡住」。
#[derive(Debug, Clone, PartialEq)]
pub struct BuiltGraph {
    /// 等待图本体（含悬挂边）
    pub graph: WaitForGraph,
    /// 逐边依据表（按 `relation_id` 索引）
    pub provenance: BTreeMap<RelationId, EdgeProvenance>,
    /// 因持有者未知而被判悬挂的边数
    pub dangling_edge_count: u64,
    /// 同一锁地址出现多个持有者的次数（§14.3 的来源冲突：宁可报冲突不静默择一）
    pub holder_conflict_count: u64,
    /// 事件里出现但线程清单中不存在的线程数（身份不可解析）
    pub unresolvable_thread_count: u64,
}

impl BuiltGraph {
    /// 本次建图是否足以支撑「无死锁」这类**否定**结论。
    ///
    /// 判据完全取自 §10.3 的三档：只有 `COMPLETE` 才允许把「找不到环」说成
    /// 「没有环」；`PARTIAL` / `UNUSABLE` 时只能报证据缺口。
    #[must_use]
    pub fn negative_conclusion_is_supportable(&self) -> bool {
        self.graph.completeness == CollectionCompleteness::Complete
            && self.graph.traversal_budget_is_valid()
    }
}

/// 一条持有关系。
#[derive(Debug, Clone)]
struct Holder {
    thread: ThreadId,
    /// 持有证据的定位串（行号 / 事件偏移），进边的 `evidence_source`
    locator: String,
    /// 持有证据的来源（监视器 `- locked` 与 ownable 段不同源，§8.1 分列）
    source: LockEventSource,
    confidence: Confidence,
    /// 事件本身是否可回溯（§8.1「每条可回溯到原发源」）
    traceable: bool,
}

/// 由锁事件流建一张等待图。
///
/// 算法只读事件、不写猜测：每条边的持有者都必须在**同一批事件**里有一条
/// `is_hold()` 的正面依据，否则该边落 [`Presence::Absent`]。
#[must_use]
pub fn build(input: &GraphInput<'_>) -> BuiltGraph {
    // 1. 持有关系倒排：lock → 持有者清单（多条即冲突，全部保留）
    let mut holders: BTreeMap<LockId, Vec<Holder>> = BTreeMap::new();
    // 2. 等待关系：线程 → 它的等待事件。同一线程的多条出边按 (锁, 事件号) 定序，
    //    保证同输入同输出——环检测要遍历出边，无定序会让两次运行报出不同的环。
    let mut waits: BTreeMap<ThreadId, Vec<&LockEvent>> = BTreeMap::new();
    let mut seen: BTreeSet<ThreadId> = BTreeSet::new();

    for event in input.events {
        seen.insert(event.thread_id);
        if event.kind.is_hold() {
            holders.entry(event.lock_id).or_default().push(Holder {
                thread: event.thread_id,
                locator: event
                    .locator
                    .clone()
                    .unwrap_or_else(|| UNLOCATED.to_string()),
                source: event.source,
                confidence: event.confidence,
                traceable: event.is_traceable(),
            });
        } else if event.kind.is_wait() {
            waits.entry(event.thread_id).or_default().push(event);
        }
    }
    for bucket in waits.values_mut() {
        bucket.sort_by(|a, b| {
            a.lock_id
                .to_string()
                .cmp(&b.lock_id.to_string())
                .then_with(|| a.event_id.cmp(&b.event_id))
        });
    }

    let declared: BTreeSet<ThreadId> = input.threads.iter().map(|thread| thread.id).collect();
    let unresolvable_thread_count = seen.iter().filter(|id| !declared.contains(*id)).count() as u64;
    let holder_conflict_count = holders
        .values()
        .filter(|list| {
            let unique: BTreeSet<ThreadId> = list.iter().map(|holder| holder.thread).collect();
            unique.len() > 1
        })
        .count() as u64;

    // 3. 建边：等待者的持有者必须在同批事件里反查得到，否则悬挂
    let mut edges: Vec<WaitEdge> = Vec::new();
    let mut provenance: BTreeMap<RelationId, EdgeProvenance> = BTreeMap::new();
    for bucket in waits.values() {
        for event in bucket {
            let owners: Vec<&Holder> = holders
                .get(&event.lock_id)
                .map(|list| {
                    list.iter()
                        // 重入不是边：同一线程自己持有的锁不构成等待关系（§10.2 末段）
                        .filter(|holder| holder.thread != event.thread_id)
                        .collect()
                })
                .unwrap_or_default();
            let (edge, note) = make_edge(event, &owners);
            provenance.insert(edge.relation_id, note);
            edges.push(edge);
        }
    }

    let dangling_edge_count = edges.iter().filter(|edge| edge.is_dangling()).count() as u64;
    let completeness = classify_completeness(
        input.events.is_empty(),
        dangling_edge_count,
        holder_conflict_count,
        unresolvable_thread_count,
    );

    let mut graph = WaitForGraph::new(input.observed_at.clone(), completeness);
    graph.max_depth = input.max_depth;
    graph.edges = edges;
    let mut keys: BTreeSet<String> = BTreeSet::new();
    for edge in &graph.edges {
        push_node(
            &mut graph.nodes,
            &mut keys,
            WaitGraphNode::thread(edge.waiting_thread),
        );
        if let Some(blocker) = edge.blocking_thread.value() {
            push_node(&mut graph.nodes, &mut keys, WaitGraphNode::thread(*blocker));
        }
        push_node(
            &mut graph.nodes,
            &mut keys,
            WaitGraphNode::lock(edge.resource_id),
        );
    }

    BuiltGraph {
        graph,
        provenance,
        dangling_edge_count,
        holder_conflict_count,
        unresolvable_thread_count,
    }
}

/// 造一条边 + 它的逐跳依据。
///
/// 置信度取**最弱环节**（[`Confidence::weakest`]）：等待侧 0.9 而持有侧只有 0.4 时，
/// 这条边不可能比 0.4 更可信。
fn make_edge(event: &LockEvent, owners: &[&Holder]) -> (WaitEdge, EdgeProvenance) {
    let wait_locator = event
        .locator
        .clone()
        .unwrap_or_else(|| UNLOCATED.to_string());
    let (blocking, confidence, quality, chosen) = if owners.is_empty() {
        (
            Presence::absent(AbsentReason::NotRequested),
            event.confidence,
            QualityState::Inferred,
            None,
        )
    } else {
        // 多持有者时取第一个可回溯者作阻塞方；冲突本身已计入
        // `holder_conflict_count` 并把图压到 `PARTIAL`（§14.3 不静默择一）。
        let picked = owners
            .iter()
            .find(|holder| holder.traceable)
            .copied()
            .unwrap_or(owners[0]);
        let merged = owners.iter().fold(event.confidence, |acc, holder| {
            acc.weakest(holder.confidence)
        });
        let state = if owners.iter().all(|holder| holder.traceable) {
            QualityState::Observed
        } else {
            QualityState::Inferred
        };
        (
            Presence::measured(picked.thread),
            merged,
            state,
            Some(picked),
        )
    };

    let mut edge = WaitEdge::new(
        RelationId::new(),
        event.thread_id,
        blocking,
        event.lock_id,
        confidence,
    );
    edge.quality = quality;
    edge.wait_start_time = event.attempt_at.clone();

    // 等待侧自身的定位永远是证据（§11.5 第 2 条「每跳带来源与位置」）
    if let Some(reference) = EvidenceRef::new(EvidenceId::new(), event.source, &wait_locator) {
        edge.evidence_source.push(reference);
    }
    // 只登记被选中持有者的依据：把落选者一并写入会让「这条边到底靠谁成立」
    // 在证据集合里重新变成不可判定，而落选事实已经由 `holder_conflict_count` 报出。
    if let Some(holder) = chosen {
        if let Some(reference) = EvidenceRef::new(EvidenceId::new(), holder.source, &holder.locator)
        {
            edge.evidence_source.push(reference);
        }
    }

    let note = EdgeProvenance {
        relation_id: edge.relation_id,
        wait_kind: event.kind,
        wait_source: event.source,
        wait_locator,
        hold_locator: chosen.map(|holder| holder.locator.clone()),
        hold_source: chosen.map(|holder| holder.source),
    };
    (edge, note)
}

/// §10.3 三档分判。
///
/// 顺序是刻意的：`UNUSABLE` 优先于 `PARTIAL`——线程身份解析不出来时，连「有几条
/// 悬挂边」都不可信，不能只降一格就给结论。空事件集同样不可判：把「没采到任何
/// 锁事件」读成 `Complete`（→ 可断言无死锁）正是 §11.3 硬禁令第 2 条要挡的。
fn classify_completeness(
    no_events: bool,
    dangling: u64,
    conflicts: u64,
    unresolvable_threads: u64,
) -> CollectionCompleteness {
    if no_events || unresolvable_threads > 0 {
        return CollectionCompleteness::Unusable;
    }
    if dangling > 0 || conflicts > 0 {
        return CollectionCompleteness::Partial;
    }
    CollectionCompleteness::Complete
}

/// 节点去重追加（同一线程/锁只建一个节点，§10.1 的二部图）。
fn push_node(nodes: &mut Vec<WaitGraphNode>, keys: &mut BTreeSet<String>, node: WaitGraphNode) {
    if keys.insert(node.key.clone()) {
        nodes.push(node);
    }
}
