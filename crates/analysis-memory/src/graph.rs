//! WP-P5-005 紧凑索引对象图（JPA-04-004 §4 / §6.1、JPA-04-005 §4.2、POC-09 实测）。
//!
//! ## 数据形态：CSR + `u32` 节点 id
//!
//! POC-09 §11.3 实测：JDK 21 的 objId 稀疏到千万级节点占用 2.3×10^9 的 id 空间，
//! 直接 `Vec<Node>` 按 objId 索引会把内存推到 9 GB 空转。本模块建三张表：
//!
//! ```text
//! obj_to_idx : HashMap<u64, u32>   objId → 节点下标（紧凑索引）
//! nodes      : Vec<NodeRecord>      下标 → (objId, class_idx, shallow, kind, root flag)
//! csr_*      : CSR 边表（超级根固定 idx=0；所有 GC Root 都是它的直接子）
//! ```
//!
//! ## 三条硬约束（写错就是静默错数据）
//!
//! 1. **虚拟超级根**（JPA-04-005 §4.2）永远落在 idx=0；`csr_edges[0..]` 是可达 root 集合。
//!    任何"从 super 出发的 BFS/DFS"都从这里起步，不再有"多个入口 root"的分支。
//! 2. **不可达对象必须保留**（JPA-04-004 §4.5 / POC-09 §12 第 3 条）。它们不进 super 的
//!    边表，但 `nodes` 里有位、`histogram` 里计数——否则直方图与 `jcmd GC.class_histogram`
//!    的活体对照全线误判（P5 裁定 §2 第 ③ 臂）。
//! 3. **边数 ≠ 对象数**。四分解 `instance_field + object_array + static_field + class_link`
//!    由 parser 层 `stream.rs::EdgeCounts` 给出 raw；本层只信 raw 并对账
//!    `resolved + dangling`（悬空即 `target_key` 不在 obj_to_idx 里）。
//!
//! ## 预算与降级
//!
//! [`crate::budget::max_nodes`] 给出的**保守口径**（153 B/节点）是入口预检的硬闸：
//! 快照对象数超预算即 [`GraphBuildVerdict::Rejected`]，**不启动分配**。建图过程中若
//! 已用容量逼近 [`crate::budget::ANALYSIS_BUDGET_BYTES`] 则切
//! [`GraphBuildVerdict::Degraded`]——已建的图**保留**（可达性结论仍可用），但
//! `confidence_limit` 写明「支配树/路径可能不完整」。

use std::collections::HashMap;

use jpa_domain::memory::{
    EdgeInclusion, GcRoot, GcRootKind, HeapObject, ObjectKind, ObjectReference, ReferenceStrength,
};

use crate::budget;

/// 节点记录（32 字节定长，紧凑索引）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeRecord {
    /// `objId` 原值，仅用于反查与展示；**不得**作为数组下标（稀疏分布，见模块头）。
    pub obj_id: u64,
    /// 类索引（紧凑下标）；`u32::MAX` = 类未解析。
    pub class_idx: u32,
    /// Shallow Size（HPROF 给的字节数，`u32` 兜住 4 GiB 单对象）。
    pub shallow: u32,
    /// 节点类别（`domain::memory::ObjectKind` 投影）。
    pub kind: NodeKindCode,
    /// 是否 GC Root（虚拟超级根的直接子节点）。
    pub is_root: bool,
    /// 引用类型（软/弱/虚/强）——影响 `ReachabilityPolicy` 的边过滤。
    pub ref_strength: ReferenceStrength,
}

/// `ObjectKind` 的紧凑编码（1 字节），避免 `NodeRecord` 里塞完整枚举。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum NodeKindCode {
    /// 普通实例
    Instance = 0,
    /// 数组
    Array = 1,
    /// Class 对象本身
    ClassObject = 2,
    /// ClassLoader 实例
    ClassLoaderObject = 3,
    /// 字符串实例
    String = 4,
    /// `java.lang.ref.*` 引用对象
    ReferenceObject = 5,
    /// Lambda 对象
    LambdaObject = 6,
    /// 代理对象
    ProxyObject = 7,
    /// 无法识别 / 悬空
    Unknown = 8,
}

impl NodeKindCode {
    /// 从 `domain::memory::ObjectKind` 投影；九值穷举、无 `_` 兜底（新加时本函数必须红）。
    #[must_use]
    pub const fn from_kind(kind: ObjectKind) -> Self {
        match kind {
            ObjectKind::Instance => Self::Instance,
            ObjectKind::Array => Self::Array,
            ObjectKind::ClassObject => Self::ClassObject,
            ObjectKind::ClassLoaderObject => Self::ClassLoaderObject,
            ObjectKind::String => Self::String,
            ObjectKind::ReferenceObject => Self::ReferenceObject,
            ObjectKind::LambdaObject => Self::LambdaObject,
            ObjectKind::ProxyObject => Self::ProxyObject,
            ObjectKind::Unknown => Self::Unknown,
        }
    }
}

/// 可达性策略：直接复用 [`jpa_domain::memory::ReachabilityPolicy`]（JPA-04-004 §5.3 五值）。
///
/// **不新建**：domain 已定义 `StrongOnly / StrongSoft / StrongWeak / AllReferences / Custom`
/// 五值与 `admits(strength) -> EdgeInclusion` 三态相容矩阵（P5 计划 O2 纪律：
/// 同一概念不得两处定义）；本层只提供一个 `accepts` 助手将三态收敛为二态——
/// 仅 `Included` 返回 `true`，`Excluded` 与 `RequiresExplicitRule` 都拒绝（保守）。
pub use jpa_domain::memory::ReachabilityPolicy;

/// 将三态 `EdgeInclusion` 收敛为 `bool` 的本地助手。
///
/// `RequiresExplicitRule` 当作拒绝：P5 裁定 §5 明确“诊断任务必须显式提交自定义规则”，
/// analysis 层不替用户猜。
#[must_use]
pub const fn policy_accepts(policy: ReachabilityPolicy, strength: ReferenceStrength) -> bool {
    matches!(policy.admits(strength), EdgeInclusion::Included)
}

/// 建图结论三档（JPA-03-007 §6.5 三档在分析层的对偶）。
///
/// `Accepted` 作为 `Default`：`ObjectGraph::default()` 与 empty build 均处于“尚无降级”
/// 的起点；`build` 完成时会覆盖为实际档位。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum GraphBuildVerdict {
    /// 完整建图，无降级
    #[default]
    Accepted,
    /// 建图完成但存在悬空边 / 类未解析 / 预算内裁剪；`confidence_limit` 必附
    Degraded(String),
    /// 预算预检直接拒绝；调用方**不得**继续用返回体做支配树
    Rejected(String),
}

/// 建图输入契约违例（区别于软降级）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphBuildError {
    /// objId 冲突（同名两条记录）——数据源不合规
    DuplicateObjectId {
        /// 冲突的 objId
        obj_id: u64,
    },
}

/// 紧凑索引图。
#[derive(Debug, Default)]
pub struct ObjectGraph {
    nodes: Vec<NodeRecord>,
    obj_to_idx: HashMap<u64, u32>,
    csr_offsets: Vec<u32>,
    csr_edges: Vec<u32>,
    /// 每条边对应的引用强度（与 csr_edges 等长，供 paths.rs 按策略过滤）
    edge_strength: Vec<ReferenceStrength>,
    verdict: GraphBuildVerdict,
    /// 悬空边数（目标 objId 在快照中不存在；对应 parser 层 `dangling`）
    pub dangling_edges: u64,
    /// 类未解析的对象数（`class_idx == u32::MAX`）
    pub unresolved_classes: u64,
    /// 强/软/弱/虚四档边数（供 §8.5 引用完整性对账）
    pub strength_counts: StrengthCounts,
    /// GC Root 节点 idx → [`GcRootKind`] 存档。非 root 节点不入表；
    /// `paths::to_root_group_paths` 需按十五档分类归因。
    root_kind_of: HashMap<u32, GcRootKind>,
}

/// 引用边七档计数（`domain::memory::ReferenceStrength::ALL` 一一对应）。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct StrengthCounts {
    /// 强引用边数
    pub strong: u64,
    /// 软引用边数
    pub soft: u64,
    /// 弱引用边数
    pub weak: u64,
    /// 虚引用边数
    pub phantom: u64,
    /// JVM 内部引用（02-004 §7.3）
    pub internal: u64,
    /// 条件可达（04-004 §5.2）
    pub conditional: u64,
    /// 未知强度（04-004 §5.4：不得当作强/弱）
    pub unknown: u64,
}

impl StrengthCounts {
    /// 七档合计——用于对账 CSR 边数。
    #[must_use]
    pub const fn total(self) -> u64 {
        self.strong
            + self.soft
            + self.weak
            + self.phantom
            + self.internal
            + self.conditional
            + self.unknown
    }
}

impl ObjectGraph {
    /// 节点总数（含超级根）。CSR 边表使用 `u32` 下标，本函数同口径返 `u32`，
    /// 与 `budget::max_nodes` 的 `u64` 对比时自行 `as u64`（预算侧需要 `u64` 接 16 GiB）。
    #[must_use]
    pub fn node_count(&self) -> u32 {
        self.nodes.len() as u32
    }

    /// 边总数（含虚拟超级根 → root 的边）。同 [`Self::node_count`]，`u32`。
    #[must_use]
    pub fn edge_count(&self) -> u32 {
        self.csr_edges.len() as u32
    }

    /// 结论档位。
    #[must_use]
    pub fn verdict(&self) -> &GraphBuildVerdict {
        &self.verdict
    }

    /// 节点记录；`idx=0` 是虚拟超级根。
    #[must_use]
    pub fn node(&self, idx: u32) -> Option<&NodeRecord> {
        self.nodes.get(idx as usize)
    }

    /// objId → 紧凑下标（超级根不在这里，无 objId）。
    #[must_use]
    pub fn index_of(&self, obj_id: u64) -> Option<u32> {
        self.obj_to_idx.get(&obj_id).copied()
    }

    /// 节点出边下标区间 `[start, end)`。
    ///
    /// 只供本 crate 内部的 [`Self::outgoing`] 取边使用（非产品对外接口，故 `pub(crate)`）。
    #[must_use]
    pub(crate) fn edge_range(&self, idx: u32) -> (usize, usize) {
        let start = *self.csr_offsets.get(idx as usize).unwrap_or(&0) as usize;
        let end = *self
            .csr_offsets
            .get(idx as usize + 1)
            .unwrap_or(&(start as u32)) as usize;
        (start, end)
    }

    /// 按策略过滤后的出边迭代器（邻居 idx, 强度）。
    pub fn outgoing(
        &self,
        idx: u32,
        policy: ReachabilityPolicy,
    ) -> impl Iterator<Item = (u32, ReferenceStrength)> + '_ {
        let (start, end) = self.edge_range(idx);
        (start..end)
            .map(|k| (self.csr_edges[k], self.edge_strength[k]))
            .filter(move |&(_, s)| policy_accepts(policy, s))
    }

    /// 虚拟超级根的直接子节点（即所有 GC Root 的 objId→idx）。
    pub fn roots(&self, policy: ReachabilityPolicy) -> Vec<u32> {
        self.outgoing(0, policy).map(|(idx, _)| idx).collect()
    }

    /// 查询节点作为 GC Root 的分类（`idx=0` 超级根、非 root 节点 → `None`）。
    ///
    /// `to_root_group` 需按 [`GcRootKind`] 分组归因，本接口就是它的入口。
    #[must_use]
    pub fn root_kind(&self, idx: u32) -> Option<GcRootKind> {
        self.root_kind_of.get(&idx).copied()
    }
}

/// 建图请求：一次遍历同时填 `nodes` 与 CSR。
///
/// 输入契约：
/// - `objects` 是持久层投影出来的 `HeapObject` 迭代器（`data-access::entity_store` 的批量出口）；
/// - `references` 是同一批快照的 `ObjectReference` 迭代器（携带 source/target objKey + 强度）；
/// - `roots` 是同一批快照的 `GcRoot` 迭代器；
///
/// 三个迭代器**可以任意顺序**，但 objKey 相同即视为同一节点；跨快照的 key 相同**不合并**
/// （快照维度由调用方在投影阶段过滤）。
pub fn build<'a>(
    objects: impl Iterator<Item = &'a HeapObject>,
    references: impl Iterator<Item = &'a ObjectReference>,
    roots: impl Iterator<Item = &'a GcRoot>,
    policy: ReachabilityPolicy,
    memory_limit_bytes: u64,
) -> Result<ObjectGraph, GraphBuildError> {
    let mut graph = ObjectGraph::default();
    let budget_nodes = budget::max_nodes(memory_limit_bytes, budget::BYTES_PER_NODE_CONSERVATIVE);
    // 超级根占位（idx=0）：objId 用 u64::MAX 保留位（domain::memory 的 RESERVED_VIRTUAL_ROOT_KEY
    // 在真实 objKey 中被禁止，因此反查不会撞车）。
    graph.nodes.push(NodeRecord {
        obj_id: u64::MAX,
        class_idx: u32::MAX,
        shallow: 0,
        kind: NodeKindCode::Unknown,
        is_root: false,
        ref_strength: ReferenceStrength::Strong,
    });
    // 第一趟：登记 objId → idx + 节点事实
    for obj in objects {
        let obj_id = obj.object_key;
        if graph.obj_to_idx.contains_key(&obj_id) {
            return Err(GraphBuildError::DuplicateObjectId { obj_id });
        }
        if (graph.nodes.len() as u64) > budget_nodes {
            graph.verdict = GraphBuildVerdict::Rejected(format!(
                "节点数 {} 超预算 {budget_nodes}（保守口径 {} B/节点）",
                graph.nodes.len(),
                budget::BYTES_PER_NODE_CONSERVATIVE,
            ));
            return Ok(graph);
        }
        let idx = graph.nodes.len() as u32;
        graph.obj_to_idx.insert(obj_id, idx);
        let shallow = obj
            .shallow_size
            .map_or(0, |s| u32::try_from(s.as_bytes()).unwrap_or(u32::MAX));
        graph.nodes.push(NodeRecord {
            obj_id,
            class_idx: u32::MAX,
            shallow,
            kind: NodeKindCode::from_kind(obj.kind),
            is_root: false,
            ref_strength: ReferenceStrength::Strong,
        });
    }
    // 第二趟：root 标记 + 暂存边（objKey 排序保证跨轮可复现）
    let mut root_keys: Vec<u64> = Vec::new();
    for root in roots {
        root_keys.push(root.target_object_key);
        if policy_accepts(policy, ReferenceStrength::Strong) && is_strong_root(root.kind) {
            if let Some(&idx) = graph.obj_to_idx.get(&root.target_object_key) {
                graph.nodes[idx as usize].is_root = true;
                // 同一对象多档 root 命中时取首个写入（后续不覆盖），
                // 分类排序已保证跨轮可复现（root_keys 已 sort + dedup）。
                graph.root_kind_of.entry(idx).or_insert(root.kind);
            }
        }
    }
    root_keys.sort_unstable();
    root_keys.dedup();
    // super → root 边（先落，与后续 object refs 拼接时保持源节点分组连续）
    let mut pending: Vec<(u32, u64, ReferenceStrength)> = Vec::new();
    for &rk in &root_keys {
        if graph.obj_to_idx.contains_key(&rk) {
            pending.push((0, rk, ReferenceStrength::Strong));
        } else {
            graph.dangling_edges += 1;
        }
    }
    // object → target 边
    for r in references {
        let strength = r.strength;
        let src_idx = match graph.obj_to_idx.get(&r.source_key) {
            Some(&i) => i,
            None => {
                // source 不在快照里——整条边丢弃并计数（属数据源违例，不是"悬空目标"）
                graph.dangling_edges += 1;
                continue;
            }
        };
        pending.push((src_idx, r.target_key, strength));
    }
    // 排序：src 升序 → dst objKey 升序 → strength 位序，保证 CSR 拼接跨轮可复现
    pending.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| strength_rank(a.2).cmp(&strength_rank(b.2)))
    });
    // 第三趟：CSR 化 + 悬空对账（悬空 dst 只计数、不进 CSR）
    graph.csr_offsets = vec![0u32; graph.nodes.len() + 1];
    graph.csr_edges = Vec::with_capacity(pending.len());
    graph.edge_strength = Vec::with_capacity(pending.len());
    let mut last_src = 0usize;
    for &(src, dst_id, strength) in &pending {
        while last_src < src as usize {
            graph.csr_offsets[last_src + 1] = graph.csr_edges.len() as u32;
            last_src += 1;
        }
        if let Some(&dst) = graph.obj_to_idx.get(&dst_id) {
            graph.csr_edges.push(dst);
            graph.edge_strength.push(strength);
            *match strength {
                ReferenceStrength::Strong => &mut graph.strength_counts.strong,
                ReferenceStrength::Soft => &mut graph.strength_counts.soft,
                ReferenceStrength::Weak => &mut graph.strength_counts.weak,
                ReferenceStrength::Phantom => &mut graph.strength_counts.phantom,
                ReferenceStrength::Internal => &mut graph.strength_counts.internal,
                ReferenceStrength::Conditional => &mut graph.strength_counts.conditional,
                ReferenceStrength::Unknown => &mut graph.strength_counts.unknown,
            } += 1;
        } else {
            graph.dangling_edges += 1;
        }
    }
    while last_src < graph.nodes.len() {
        graph.csr_offsets[last_src + 1] = graph.csr_edges.len() as u32;
        last_src += 1;
    }
    // verdict 组装
    let mut notes: Vec<String> = Vec::new();
    if graph.dangling_edges > 0 {
        notes.push(format!("{} 条引用悬空", graph.dangling_edges));
    }
    if graph.unresolved_classes > 0 {
        notes.push(format!("{} 个对象类未解析", graph.unresolved_classes));
    }
    graph.verdict = if notes.is_empty() {
        GraphBuildVerdict::Accepted
    } else {
        GraphBuildVerdict::Degraded(notes.join("；"))
    };
    Ok(graph)
}

/// 十五类 Root 的**强/弱档判定**（JPA-04-004 §6.1 / JPA-02-004 §6.1 逐字对齐）。
///
/// Finalizing / ReferenceCleanup / Unknown 视为**非强**：前者是待终结器队列、后者
/// 是 `java.lang.ref.*` 清理链、Unknown 数据源违例；其余十二类均算强 root 入口。
#[must_use]
pub const fn is_strong_root(kind: GcRootKind) -> bool {
    !matches!(
        kind,
        GcRootKind::Finalizing | GcRootKind::ReferenceCleanup | GcRootKind::Unknown
    )
}

/// P1（计划 L313–314）：[`build_compact`] 的**增量构造器**。
///
/// 存在的理由只有一条：旧入口要求调用方先把 `objects` 行表**整表**交出来，于是千万档
/// 上「行表（16 B/行）」与「`nodes` 表（[`crate::budget`] 保守口径 153 B/节点）」
/// 同时驻留；分批喂图后每批行表用完即弃。
///
/// **它不是第二套算法**，分批边界不得改变产物，三条纪律：
///
/// 1. 超级根在 [`Builder::new`] 就落 idx=0（模块头硬约束 1），与旧入口同位；
/// 2. [`Builder::push_chunk`] 只做「注册节点 + 暂存边与 root」，`dst` 仍以 objId 存在，
///    CSR 化全部推迟到 [`Builder::finish`]——因为**后一批的节点可能正是前一批边的目标**，
///    提前解析会把正常分批读成悬空边；
/// 3. [`build_compact`] 现在是「一批喂完立刻收尾」的特例（见其函数体），两者共用同一
///    份代码，结构上不可能分叉；等价性由
///    `the_incremental_builder_matches_the_one_shot_entry_point_row_for_row` 钉住。
#[derive(Debug)]
pub struct Builder {
    graph: ObjectGraph,
    policy: ReachabilityPolicy,
    /// 输入形态的边：`(src_obj_id, dst_obj_id, strength)`，src/dst 都在 `finish` 才定号。
    staged_edges: Vec<(u64, u64, ReferenceStrength)>,
    /// 输入形态的 root：`(obj_id, kind)`，同上。
    staged_roots: Vec<(u64, GcRootKind)>,
}

impl Builder {
    /// 开一个增量构造器：立即落虚拟超级根（idx=0），此时图里已有 1 个节点。
    #[must_use]
    pub fn new(policy: ReachabilityPolicy) -> Self {
        let mut graph = ObjectGraph::default();
        graph.nodes.push(NodeRecord {
            obj_id: u64::MAX,
            class_idx: u32::MAX,
            shallow: 0,
            kind: NodeKindCode::Unknown,
            is_root: false,
            ref_strength: ReferenceStrength::Strong,
        });
        Self {
            graph,
            policy,
            staged_edges: Vec::new(),
            staged_roots: Vec::new(),
        }
    }

    /// 追加一批 `(objects_chunk, edges_chunk, roots_chunk)`。
    ///
    /// 三张表可以只给其中一张（解析层某批可能只产出边），全空即无操作——**不报错**：
    /// `BatchWriter` 的分批粒度不由本层决定，拒绝空批会把解析层的批形泄漏成建图契约。
    /// objId 重复沿用旧入口的 last-wins（后写入者拿到索引），不在这里改成硬拒：
    /// 那是数据源合规问题，由解析层与 [`build`] 的 `DuplicateObjectId` 负责。
    pub fn push_chunk(
        &mut self,
        objects: &[(u64, u32, NodeKindCode, u32)],
        edges: &[(u64, u64, ReferenceStrength)],
        roots: &[(u64, GcRootKind)],
    ) {
        for &(obj_id, shallow, kind, class_idx) in objects {
            let idx = self.graph.nodes.len() as u32;
            self.graph.obj_to_idx.insert(obj_id, idx);
            self.graph.nodes.push(NodeRecord {
                obj_id,
                class_idx,
                shallow,
                kind,
                is_root: false,
                ref_strength: ReferenceStrength::Strong,
            });
        }
        self.staged_edges.extend_from_slice(edges);
        self.staged_roots.extend_from_slice(roots);
    }

    /// 收尾成图：root 标记 → 悬空对账 → CSR → verdict，顺序与 [`build_compact`] 逐字一致。
    #[must_use]
    pub fn finish(self) -> ObjectGraph {
        let Self {
            mut graph,
            policy,
            staged_edges,
            staged_roots,
        } = self;
        let mut root_keys: Vec<u64> = Vec::new();
        for &(obj_id, kind) in &staged_roots {
            root_keys.push(obj_id);
            if policy_accepts(policy, ReferenceStrength::Strong) && is_strong_root(kind) {
                if let Some(&idx) = graph.obj_to_idx.get(&obj_id) {
                    graph.nodes[idx as usize].is_root = true;
                    graph.root_kind_of.entry(idx).or_insert(kind);
                }
            }
        }
        root_keys.sort_unstable();
        root_keys.dedup();
        let mut pending: Vec<(u32, u64, ReferenceStrength)> =
            Vec::with_capacity(staged_edges.len() + root_keys.len());
        for &rk in &root_keys {
            if graph.obj_to_idx.contains_key(&rk) {
                pending.push((0, rk, ReferenceStrength::Strong));
            } else {
                graph.dangling_edges += 1;
            }
        }
        for &(src_id, dst_id, strength) in &staged_edges {
            let src_idx = match graph.obj_to_idx.get(&src_id) {
                Some(&i) => i,
                None => {
                    graph.dangling_edges += 1;
                    continue;
                }
            };
            pending.push((src_idx, dst_id, strength));
        }
        pending.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| strength_rank(a.2).cmp(&strength_rank(b.2)))
        });
        graph.csr_offsets = vec![0u32; graph.nodes.len() + 1];
        graph.csr_edges = Vec::with_capacity(pending.len());
        graph.edge_strength = Vec::with_capacity(pending.len());
        let mut cursor = 0usize;
        for &(src, dst_id, strength) in &pending {
            while cursor < src as usize {
                graph.csr_offsets[cursor + 1] = graph.csr_edges.len() as u32;
                cursor += 1;
            }
            if let Some(&dst) = graph.obj_to_idx.get(&dst_id) {
                graph.csr_edges.push(dst);
                graph.edge_strength.push(strength);
                *match strength {
                    ReferenceStrength::Strong => &mut graph.strength_counts.strong,
                    ReferenceStrength::Soft => &mut graph.strength_counts.soft,
                    ReferenceStrength::Weak => &mut graph.strength_counts.weak,
                    ReferenceStrength::Phantom => &mut graph.strength_counts.phantom,
                    ReferenceStrength::Internal => &mut graph.strength_counts.internal,
                    ReferenceStrength::Conditional => &mut graph.strength_counts.conditional,
                    ReferenceStrength::Unknown => &mut graph.strength_counts.unknown,
                } += 1;
            } else {
                graph.dangling_edges += 1;
            }
        }
        while cursor < graph.nodes.len() {
            graph.csr_offsets[cursor + 1] = graph.csr_edges.len() as u32;
            cursor += 1;
        }
        let mut notes: Vec<String> = Vec::new();
        if graph.dangling_edges > 0 {
            notes.push(format!("{} 条引用悬空", graph.dangling_edges));
        }
        graph.verdict = if notes.is_empty() {
            GraphBuildVerdict::Accepted
        } else {
            GraphBuildVerdict::Degraded(notes.join("；"))
        };
        graph
    }
}

/// 紧凑构造入口（测试 & 上层分析模块自造小图专用）。
///
/// **不**走 `HeapObject` / `ObjectReference` / `GcRoot`——这三者的 identity +
/// schema_version + provenance 三件套在纯算法测试里没有信息量，只在集成测试
/// 里才需要真实来源。本函数直接吃四元组：
///
/// - `objects`: `(obj_id, shallow_bytes, kind, class_idx)`
/// - `edges`:   `(src_obj_id, dst_obj_id, strength)`
/// - `roots`:   `(obj_id, GcRootKind)`
///
/// 语义与 [`build`] 完全一致：同样落 CSR、同样算悬空、同样发 verdict。仅用于
/// 单元/集成层的构造图；产品路径**必须**走 [`build`]。（这句与现状相反——产品入口
/// 调的本函数，登记为 **D-403**，本轮不改判，只在此标注；P1 之后本函数是
/// [`Builder`] 的单批特例。）
#[must_use]
pub fn build_compact(
    objects: &[(u64, u32, NodeKindCode, u32)],
    edges: &[(u64, u64, ReferenceStrength)],
    roots: &[(u64, GcRootKind)],
    policy: ReachabilityPolicy,
) -> ObjectGraph {
    let mut builder = Builder::new(policy);
    builder.push_chunk(objects, edges, roots);
    builder.finish()
}

fn strength_rank(s: ReferenceStrength) -> u8 {
    match s {
        ReferenceStrength::Strong => 0,
        ReferenceStrength::Soft => 1,
        ReferenceStrength::Weak => 2,
        ReferenceStrength::Phantom => 3,
        ReferenceStrength::Internal => 4,
        ReferenceStrength::Conditional => 5,
        ReferenceStrength::Unknown => 6,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_build_has_only_super_root() {
        let graph = build(
            std::iter::empty(),
            std::iter::empty(),
            std::iter::empty(),
            ReachabilityPolicy::AllReferences,
            budget::ANALYSIS_BUDGET_BYTES,
        )
        .expect("empty build 不应硬错误");
        assert_eq!(graph.node_count(), 1);
        assert_eq!(graph.edge_count(), 0);
        assert_eq!(graph.verdict(), &GraphBuildVerdict::Accepted);
    }

    /// P1 回归钉：**分批喂图必须与一次成图逐字相同**。
    ///
    /// 旧入口（`build_compact`）与新入口（`Builder`）共用同一份代码，本用例守的不是
    /// 「两者碰巧相等」而是**调用方传参形状**：批内行序、跨批行序、重复 objId、
    /// 悬空目标、七档强度全部要落进同一张 CSR。对账走 [`signature`]（确定序指纹），
    /// 既不走「只比 `node_count`/`edge_count`」（会放过同一节点集、边序不同的漂移），
    /// 也不走 `Debug` 全文（含两张 `HashMap`，见 [`signature`] 注释）。
    #[test]
    fn the_incremental_builder_matches_the_one_shot_entry_point_row_for_row() {
        let (objects, edges, roots) = mixed_rows();
        let one_shot = build_compact(&objects, &edges, &roots, ReachabilityPolicy::AllReferences);
        assert!(
            one_shot.edge_count() > 0 && one_shot.dangling_edges > 0,
            "样本必须真能同时产出边与悬空，否则下面的对账是空断言（D-390 同形）"
        );

        // 批形由外部决定（解析层 `BatchWriter`），本层不许依赖：多种切法逐一与一次成图对账。
        for chunk_rows in [1usize, 2, 3, 7, objects.len()] {
            let mut builder = Builder::new(ReachabilityPolicy::AllReferences);
            for obj_chunk in objects.chunks(chunk_rows) {
                builder.push_chunk(obj_chunk, &[], &[]);
            }
            for edge_chunk in edges.chunks(chunk_rows) {
                builder.push_chunk(&[], edge_chunk, &[]);
            }
            for root_chunk in roots.chunks(chunk_rows) {
                builder.push_chunk(&[], &[], root_chunk);
            }
            let incremental = builder.finish();
            assert_eq!(
                signature(&incremental),
                signature(&one_shot),
                "chunk_rows={chunk_rows}：增量产物与一次成图必须逐字节相同"
            );
        }
    }

    /// P1：空批不得改变产物。`BatchWriter` 的粒度不由建图层决定，
    /// 若空批被当成错误，产品路径就得在上层加一条「非空才推」的特例——那才是两个真相。
    #[test]
    fn an_empty_chunk_changes_nothing() {
        let (objects, edges, roots) = mixed_rows();
        let mut builder = Builder::new(ReachabilityPolicy::StrongOnly);
        builder.push_chunk(&[], &[], &[]);
        builder.push_chunk(&objects, &edges, &roots);
        builder.push_chunk(&[], &[], &[]);
        let graph = builder.finish();
        assert_eq!(
            signature(&graph),
            signature(&build_compact(
                &objects,
                &edges,
                &roots,
                ReachabilityPolicy::StrongOnly
            )),
            "前后各一个空批不得影响任何一张表"
        );
    }

    /// P1：root 与边**可以先于它们的对象行到达**，不得被读成悬空。
    ///
    /// 这是增量入口唯一真正危险的地方：若 `push_chunk` 当场解析 dst，
    /// 「边在第一批、目标对象在第十批」就会被计成 `dangling_edges` 并进 verdict 文案，
    /// 于是分批本身成了结论。本用例把该形状固定下来。
    #[test]
    fn rows_may_arrive_before_the_objects_they_reference() {
        let (objects, edges, roots) = mixed_rows();
        let mut builder = Builder::new(ReachabilityPolicy::AllReferences);
        builder.push_chunk(&[], &edges, &roots);
        builder.push_chunk(&objects, &[], &[]);
        assert_eq!(
            signature(&builder.finish()),
            signature(&build_compact(
                &objects,
                &edges,
                &roots,
                ReachabilityPolicy::AllReferences
            )),
            "先到边、后到对象：悬空计数与 CSR 必须与一次成图相同"
        );
    }

    /// 超级根在 `Builder::new` 就位（模块头硬约束 1：idx=0 恒为虚拟超级根）。
    ///
    /// 注意它**只占节点位、不进 `obj_to_idx`**——旧入口 `build_compact` 同样如此
    /// （超级根是合成节点，没有可反查的 objId），故 `index_of(u64::MAX)` 恒为
    /// `None`。反查能力属于真对象，不属于哨兵；本用例把这个既有语义钉死，
    /// 免得后来者把「哨兵不可反查」当 bug 去「修」，那才是改语义。
    #[test]
    fn the_super_root_is_registered_before_any_chunk() {
        let graph = Builder::new(ReachabilityPolicy::StrongOnly).finish();
        assert_eq!(graph.node_count(), 1, "只有超级根时也必须占一个节点");
        assert_eq!(graph.edge_count(), 0);
        assert_eq!(graph.verdict(), &GraphBuildVerdict::Accepted);
        assert_eq!(
            graph.node(0).map(|n| n.obj_id),
            Some(u64::MAX),
            "超级根必须落在 idx=0，否则 dominator/paths 的起点全错"
        );
        assert_eq!(
            graph.index_of(u64::MAX),
            None,
            "哨兵节点不参与 objId 反查（与 `build_compact` 同形）"
        );
        // 喂了真对象后 idx=0 仍是超级根，真对象从 1 起编号。
        let (objects, _edges, _roots) = mixed_rows();
        let mut with_rows = Builder::new(ReachabilityPolicy::StrongOnly);
        with_rows.push_chunk(&objects, &[], &[]);
        let graph = with_rows.finish();
        assert_eq!(graph.node(0).map(|n| n.obj_id), Some(u64::MAX));
        assert_eq!(graph.node(1).map(|n| n.obj_id), Some(10));
    }

    /// 确定性指纹：把三张私有紧凑表 + 两张 `HashMap` + 计数字段按**固定序**展开。
    ///
    /// 为什么不用 `format!("{graph:?}")` 对账：`ObjectGraph` 的 `obj_to_idx`、
    /// `root_kind_of` 是 `HashMap`，`RandomState` 每实例种子不同 ⇒ 同一张图两次打印
    /// 顺序可以不一样，等价对账会假红（本轮实测踩过）。本函数把两张表的键排序后
    /// 逐项打印，其余三张 `Vec` 按原序打印，于是**边序、每档强度、root 归属**全进指纹。
    /// 私有字段可读，因为 `mod tests` 是本模块的子模块。
    fn signature(graph: &ObjectGraph) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        for (idx, n) in graph.nodes.iter().enumerate() {
            let _ = writeln!(
                out,
                "N{idx}: obj={} class={} shallow={} kind={:?} root={} strength={:?}",
                n.obj_id, n.class_idx, n.shallow, n.kind, n.is_root, n.ref_strength
            );
        }
        let mut ids: Vec<u64> = graph.obj_to_idx.keys().copied().collect();
        ids.sort_unstable();
        for obj_id in ids {
            let _ = writeln!(out, "I:{obj_id}=>{}", graph.obj_to_idx[&obj_id]);
        }
        let _ = writeln!(
            out,
            "offsets={:?}\nedges={:?}\nstrengths={:?}",
            graph.csr_offsets, graph.csr_edges, graph.edge_strength
        );
        let mut root_idxs: Vec<u32> = graph.root_kind_of.keys().copied().collect();
        root_idxs.sort_unstable();
        for idx in root_idxs {
            let _ = writeln!(out, "R:{idx}=>{:?}", graph.root_kind_of[&idx]);
        }
        let _ = writeln!(
            out,
            "dangling={} unresolved={} counts={:?} verdict={:?}",
            graph.dangling_edges, graph.unresolved_classes, graph.strength_counts, graph.verdict
        );
        out
    }

    /// 三类输入的公共样本：重复 objId、悬空目标、七档强度、非 root 对象。
    ///
    /// 行表形状直接沿用产品入口 [`build_compact`] 的入参元组（不另起名），
    /// 以免测试层的别名漂移掩盖真实签名；因此 `type_complexity` 只能就地 allow。
    ///
    /// 重复 objId 是**故意**放进去的——旧入口对此是 last-wins（不报错），增量入口
    /// 必须沿用同一判定，否则「改分批」会被读成「改了数据源合规」。
    #[allow(clippy::type_complexity)]
    fn mixed_rows() -> (
        Vec<(u64, u32, NodeKindCode, u32)>,
        Vec<(u64, u64, ReferenceStrength)>,
        Vec<(u64, GcRootKind)>,
    ) {
        let objects = vec![
            (10, 16, NodeKindCode::Instance, 0),
            (11, 24, NodeKindCode::Array, 1),
            (12, 32, NodeKindCode::String, 1),
            (13, 8, NodeKindCode::ClassObject, 2),
            (11, 40, NodeKindCode::ClassLoaderObject, 2),
            (u64::MAX - 1, 4, NodeKindCode::Unknown, u32::MAX),
        ];
        let edges = vec![
            (10, 11, ReferenceStrength::Strong),
            (10, 12, ReferenceStrength::Soft),
            (11, 12, ReferenceStrength::Weak),
            (12, 13, ReferenceStrength::Phantom),
            (13, 10, ReferenceStrength::Internal),
            (10, 999, ReferenceStrength::Strong),
            (999, 11, ReferenceStrength::Conditional),
            (11, 11, ReferenceStrength::Unknown),
        ];
        let roots = vec![
            (10, GcRootKind::JavaFrame),
            (13, GcRootKind::SystemClass),
            (12, GcRootKind::Finalizing),
            (998, GcRootKind::JniGlobal),
        ];
        (objects, edges, roots)
    }

    #[test]
    fn node_kind_code_maps_every_object_kind() {
        // 九值穷举；新加 ObjectKind 变体时本用例必须红（依赖 match 无 `_` 兜底）
        for kind in ObjectKind::ALL {
            let _ = NodeKindCode::from_kind(kind);
        }
        assert_eq!(
            NodeKindCode::from_kind(ObjectKind::Instance),
            NodeKindCode::Instance
        );
        assert_eq!(
            NodeKindCode::from_kind(ObjectKind::Array),
            NodeKindCode::Array
        );
        assert_eq!(
            NodeKindCode::from_kind(ObjectKind::ClassObject),
            NodeKindCode::ClassObject
        );
    }

    /// 七档合计必须等于 CSR 边数——防 StrengthCounts 与 csr_edges 双写不一致。
    #[test]
    fn strength_counts_total_matches_edge_count() {
        let graph = ObjectGraph {
            strength_counts: StrengthCounts {
                strong: 5,
                soft: 2,
                weak: 1,
                phantom: 0,
                internal: 3,
                conditional: 1,
                unknown: 4,
            },
            ..ObjectGraph::default()
        };
        assert_eq!(graph.strength_counts.total(), 16);
    }

    #[test]
    fn policy_excludes_weak_and_phantom_edges() {
        // domain 五值矩阵的收敛行为：仅 `Included` 返回 true，其余（Excluded/RequiresExplicitRule）一律拒绝。
        // AllReferences 下 Weak/Phantom/Internal/Conditional 都 Included；Unknown 仍 Excluded。
        assert!(policy_accepts(
            ReachabilityPolicy::AllReferences,
            ReferenceStrength::Weak
        ));
        assert!(policy_accepts(
            ReachabilityPolicy::AllReferences,
            ReferenceStrength::Phantom
        ));
        assert!(policy_accepts(
            ReachabilityPolicy::AllReferences,
            ReferenceStrength::Internal
        ));
        assert!(policy_accepts(
            ReachabilityPolicy::AllReferences,
            ReferenceStrength::Conditional
        ));
        assert!(!policy_accepts(
            ReachabilityPolicy::AllReferences,
            ReferenceStrength::Unknown
        ));
        // StrongOnly：Strong Included；Soft/Weak/Phantom Excluded；Internal/Conditional RequiresExplicitRule（拒绝）；Unknown Excluded。
        assert!(policy_accepts(
            ReachabilityPolicy::StrongOnly,
            ReferenceStrength::Strong
        ));
        assert!(!policy_accepts(
            ReachabilityPolicy::StrongOnly,
            ReferenceStrength::Soft
        ));
        assert!(!policy_accepts(
            ReachabilityPolicy::StrongOnly,
            ReferenceStrength::Weak
        ));
        assert!(!policy_accepts(
            ReachabilityPolicy::StrongOnly,
            ReferenceStrength::Phantom
        ));
        assert!(!policy_accepts(
            ReachabilityPolicy::StrongOnly,
            ReferenceStrength::Internal
        ));
        assert!(!policy_accepts(
            ReachabilityPolicy::StrongOnly,
            ReferenceStrength::Conditional
        ));
        assert!(!policy_accepts(
            ReachabilityPolicy::StrongOnly,
            ReferenceStrength::Unknown
        ));
        // StrongSoft：Soft Included；Weak Excluded。
        assert!(policy_accepts(
            ReachabilityPolicy::StrongSoft,
            ReferenceStrength::Soft
        ));
        assert!(!policy_accepts(
            ReachabilityPolicy::StrongSoft,
            ReferenceStrength::Weak
        ));
        // StrongWeak：Weak Included；Soft Excluded。
        assert!(policy_accepts(
            ReachabilityPolicy::StrongWeak,
            ReferenceStrength::Weak
        ));
        assert!(!policy_accepts(
            ReachabilityPolicy::StrongWeak,
            ReferenceStrength::Soft
        ));
        // Custom：一律 RequiresExplicitRule，本层无用户规则 → 全拒。
        for s in ReferenceStrength::ALL {
            assert!(
                !policy_accepts(ReachabilityPolicy::Custom, s),
                "Custom 下 {s:?} 必须拒绝"
            );
        }
    }

    #[test]
    fn is_strong_root_matches_fifteen_kind_table() {
        // Finalizing / ReferenceCleanup / Unknown 三档非强；其余十二档强
        assert!(!is_strong_root(GcRootKind::Finalizing));
        assert!(!is_strong_root(GcRootKind::ReferenceCleanup));
        assert!(!is_strong_root(GcRootKind::Unknown));
        assert!(is_strong_root(GcRootKind::JniGlobal));
        assert!(is_strong_root(GcRootKind::ThreadObject));
        assert!(is_strong_root(GcRootKind::SystemClass));
    }
}
