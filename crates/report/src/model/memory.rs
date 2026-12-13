//! `memory` 域的报告 DTO（C10 / **D-338** 自 `application/src/memory_service.rs` 迁出）。
//!
//! 这里只放**数据形状**：判定与取数仍住 application 的 service，本层不做
//! 计算，也不补数据——计划 §Stage 8 写明「纯渲染迁移」。
//! application 侧以 `pub use jpa_report::model::memory::{…}` 保留既有路径。

use jpa_analysis_memory::graph::NodeKindCode;
use jpa_analysis_memory::hotspot::{
    BigCollectionCandidate, BigObject, ClassHistogramEntry, ClassLoaderRetained,
};
use jpa_analysis_memory::leak::LeakCandidate;
use jpa_kernel::{DatasetId, ExitCode};
use std::collections::BTreeMap;

/// 类直方图条目（产品视图）。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct ClassHistogramSummary {
    pub class_idx: u32,
    /// 类名。`None` = 该类没有 CLASS_DUMP / LOAD_CLASS 依据，**不得编一个名字**。
    ///
    /// 此前产品视图只有 `class_idx` 一列数字，直方图对人不可读——算法层的紧凑索引
    /// 需要 application 侧的类对照表才能还原，故本列由上层注入。
    pub class_name: Option<String>,
    pub instance_count: u64,
    pub shallow_sum: u64,
    /// 逐节点支配子树相加（**含嵌套重复计数**，只作上界读，不可与 `shallow_sum` 对账）。
    pub retained_sum: u64,
    /// 按直接支配者所属类归因的 retained（每个节点的 shallow 只计一次，**可对账**）。
    ///
    /// 产品视图必须两列同时出：只有 `retained_sum` 时，读者拿它当"这类占了多少堆"，
    /// 而它是被重复计数放大过的（**D-384**）。
    pub retained_by_idom: u64,
}

impl From<&ClassHistogramEntry> for ClassHistogramSummary {
    fn from(e: &ClassHistogramEntry) -> Self {
        Self::with_name(e, None)
    }
}

impl ClassHistogramSummary {
    /// 带类名的构造（application 侧持有 `class_idx` → 名字 的对照表时用这个）。
    #[must_use]
    pub fn with_name(e: &ClassHistogramEntry, name: Option<&str>) -> Self {
        Self {
            class_idx: e.class_idx,
            class_name: name.map(str::to_string),
            instance_count: e.instance_count,
            shallow_sum: e.shallow_sum,
            retained_sum: e.retained_sum,
            retained_by_idom: e.retained_by_idom,
        }
    }
}

/// 引用路径上的一跳（产品视图）。
///
/// `from_label` / `to_label` 由 application 侧用类对照表还原为 `"{类名}@{objId}"`；
/// 类名解析不出写 `"(未解析)"`，**不得编名**（沿用 `ClassHistogramSummary::class_name`
/// 纪律）。首跳起点是虚拟超级根，`from_label` 固定 `"SUPER_ROOT"`。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct PathHopSummary {
    pub from_label: String,
    pub to_label: String,
    /// 引用强度稳定标签（与 `strength_counts` 的键同源）
    pub strength: String,
    /// 本跳起点若是超级根直接子节点则为对应 GC Root 档位标签；否则 `None`
    pub root_kind: Option<String>,
}

/// 一条超级根 → 目标对象的最短引用路径（产品视图，`paths::nearest_path` 的投影）。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct ReferencePathSummary {
    pub target_obj_id: u64,
    /// 跳数（= `hops.len()`）
    pub length: u32,
    /// 终止原因稳定标签（`ReachedTarget` / `Unreachable` / …）
    pub terminated: String,
    /// 目标在给定 policy 下不可达（此时 `hops` 为空）
    pub unreachable: bool,
    /// 同层其他最短候选数；> 0 表示「最短路径不唯一」，渲染层必须标注
    pub alternate_shortest: u32,
    pub hops: Vec<PathHopSummary>,
}

/// 大对象条目（产品视图）。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct BigObjectSummary {
    pub idx: u32,
    pub obj_id: u64,
    pub shallow: u32,
    pub retained: u64,
    pub kind: String,
    /// 超级根 → 本对象的最短引用路径；`None` = 未计算（`From` 缺省）。
    pub path: Option<ReferencePathSummary>,
}

impl From<&BigObject> for BigObjectSummary {
    fn from(b: &BigObject) -> Self {
        Self {
            idx: b.idx,
            obj_id: b.obj_id,
            shallow: b.shallow,
            retained: b.retained,
            kind: kind_label(b.kind),
            path: None,
        }
    }
}

impl BigObjectSummary {
    /// 带引用路径的构造（application 侧持有 `graph` + 类对照表时用这个）。
    #[must_use]
    pub fn with_path(b: &BigObject, path: ReferencePathSummary) -> Self {
        Self {
            path: Some(path),
            ..Self::from(b)
        }
    }
}

/// 大集合候选条目（产品视图，`hotspot::BigCollectionCandidate` 的投影）。
///
/// `shallow` 只是**近似**，不等于集合元素数（真正 size 需读 array length / map size，
/// 属 data-access 层能力）——渲染层必须随表披露这条口径，不得当成「集合大小」直读。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct BigCollectionSummary {
    pub idx: u32,
    pub obj_id: u64,
    pub shallow: u32,
    pub retained: u64,
    pub kind: String,
}

impl From<&BigCollectionCandidate> for BigCollectionSummary {
    fn from(c: &BigCollectionCandidate) -> Self {
        Self {
            idx: c.idx,
            obj_id: c.obj_id,
            shallow: c.shallow,
            retained: c.retained,
            kind: kind_label(c.kind),
        }
    }
}

/// ClassLoader 保留量条目（产品视图）。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct ClassLoaderRetainedSummary {
    pub idx: u32,
    pub obj_id: u64,
    pub retained: u64,
    pub loaded_classes: u64,
}

impl From<&ClassLoaderRetained> for ClassLoaderRetainedSummary {
    fn from(c: &ClassLoaderRetained) -> Self {
        Self {
            idx: c.idx,
            obj_id: c.obj_id,
            retained: c.retained,
            loaded_classes: c.loaded_classes,
        }
    }
}

/// 泄漏候选（产品视图）。`reason` / `disproof` 逐条必备（P5 计划 Stage 5.3）。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct LeakCandidateSummary {
    pub heuristic: String,
    pub confidence: String,
    pub obj_id: u64,
    pub retained_bytes: u64,
    pub reason: String,
    pub disproof: String,
    /// 超级根 → 候选代表节点的最短引用路径；`None` = 未计算（`From` 缺省）。
    pub path: Option<ReferencePathSummary>,
}

impl From<&LeakCandidate> for LeakCandidateSummary {
    fn from(c: &LeakCandidate) -> Self {
        Self {
            heuristic: format!("{:?}", c.heuristic),
            confidence: format!("{:?}", c.confidence),
            obj_id: c.obj_id,
            retained_bytes: c.retained_bytes,
            reason: c.reason.clone(),
            disproof: c.disproof.clone(),
            path: None,
        }
    }
}

impl LeakCandidateSummary {
    /// 带引用路径的构造（application 侧持有 `graph` + 类对照表时用这个）。
    #[must_use]
    pub fn with_path(c: &LeakCandidate, path: ReferencePathSummary) -> Self {
        Self {
            path: Some(path),
            ..Self::from(c)
        }
    }
}

/// 一次内存分析的完整产物。字段顺序与 CLI/Desktop 渲染顺序绑定，
/// `#[derive(Serialize)]` 输出即产品契约（JPA-06-002 §23）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct MemoryAnalysisReport {
    /// 输入文件（绝对路径回执）
    pub file: String,
    /// 数据集 ID（本轮 file 模式为 `None`；`analyze_dataset` 落地后填）
    pub dataset_id: Option<DatasetId>,
    /// 解析阶段摘要
    pub parse: ParseSummary,
    /// 图阶段摘要
    pub graph: GraphSummary,
    /// 支配树摘要
    pub dominator: DominatorSummary,
    /// 类直方图 Top-N（retained desc, shallow desc, class_idx asc）
    pub top_classes: Vec<ClassHistogramSummary>,
    /// 大对象 Top-N（retained desc）
    pub big_objects: Vec<BigObjectSummary>,
    /// 大集合候选 Top-N（数组 / `java.util.*` 系，shallow 近似——见 `BigCollectionSummary`）
    pub big_collections: Vec<BigCollectionSummary>,
    /// ClassLoader 保留量 Top-N
    pub classloader_retained: Vec<ClassLoaderRetainedSummary>,
    /// 泄漏候选（H1~H4，只出候选，见模块头纪律 §1）
    pub leak_candidates: Vec<LeakCandidateSummary>,
    /// 引用强度分布（`strength_snapshot` 的七值计数）
    pub strength_counts: BTreeMap<String, u64>,
    /// 口径 caveat
    pub caveats: Vec<String>,
    /// 退出码（JPA-06-002 §23.1）：Success / PartialSuccess / GeneralFailure 三档
    pub exit_code: ExitCode,
}

/// 解析阶段摘要。
///
/// **heap 子记录分解必须可对账**（**D-395**）：`heap_sub_records` 恒等于下面八项之和
/// （`class_dumps + instance_dumps + object_arrays + primitive_arrays + gc_roots +
/// load_classes + unmodeled_heap_records + other_heap_records`）。此前 `LOAD_CLASS`
/// 落进 `_ => {}` 被静默吞掉，于是五个计数加不出总数，而 `records` 又等于
/// `heap_sub_records`——真实快照上 45 787 条 LOAD_CLASS 在报告里凭空消失。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct ParseSummary {
    pub records: u64,
    pub partial_records: u64,
    /// 解析问题条数（**总数**；[`Self::issue_details`] 是其明细，超长时截断并以显式标记收尾）。
    pub issues: u64,
    /// 解析问题明细（码 / 严重度 / 说明 / 是否可恢复）。
    ///
    /// 此前只留 `len()`，应用层把明细全丢了——报告里「issue 2」无从知道是哪两条。
    pub issue_details: Vec<ParseIssueSummary>,
    pub heap_sub_records: u64,
    pub class_dumps: u64,
    pub instance_dumps: u64,
    pub object_arrays: u64,
    pub primitive_arrays: u64,
    pub gc_roots: u64,
    /// 顶层 `LOAD_CLASS`（类名的唯一权威来源，JPA-03-007 §7.2）。
    pub load_classes: u64,
    /// heap 子记录里 tag 未建模的那部分（只留定位，不产出语义）。
    pub unmodeled_heap_records: u64,
    /// 已建模但不属上面六类的 heap 子记录（`Extension` / `PrimitiveArrayNoData` 等）。
    pub other_heap_records: u64,
    /// 未知记录总数 = `unmodeled_heap_records` + 顶层 `ParsedPayload::Unknown` 载荷。
    pub unknown_records: u64,
    pub confidence_limit: Option<String>,
}

/// 解析问题明细（产品视图）。
///
/// application 层从 `jpa_data_format::ParseIssue` 投影而来；本层**不**依赖解析层
/// （报告只做渲染），因此严重度用稳定标签串而不是解析层的枚举。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct ParseIssueSummary {
    pub code: String,
    pub severity: String,
    pub message: String,
    pub recoverable: bool,
}

/// 图阶段摘要。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct GraphSummary {
    pub node_count: u32,
    pub edge_count: u32,
    pub root_count: u32,
    pub policy: String,
    pub verdict: String,
}

/// 支配树阶段摘要。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct DominatorSummary {
    pub reachable_nodes: u64,
    pub unreachable_nodes: u64,
    pub dangling_edges: u64,
    pub super_root_retained: u64,
    pub retained_excl_arrays_root: u64,
    pub verdict: String,
}

/**
 * 节点类型码 → 报告里的稳定大写标签（C10 / **D-338** 随 DTO 搬来：本层是唯一出数处，
 * application 侧不得再留第二份标签表——D-319 的词表单点纪律同型）。
 */
pub fn kind_label(k: NodeKindCode) -> String {
    match k {
        NodeKindCode::Instance => "INSTANCE",
        NodeKindCode::Array => "ARRAY",
        NodeKindCode::ClassObject => "CLASS_OBJECT",
        NodeKindCode::ClassLoaderObject => "CLASS_LOADER",
        NodeKindCode::String => "STRING",
        NodeKindCode::ReferenceObject => "REFERENCE",
        NodeKindCode::LambdaObject => "LAMBDA",
        NodeKindCode::ProxyObject => "PROXY",
        NodeKindCode::Unknown => "UNKNOWN",
    }
    .to_string()
}
