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
use jpa_analysis_memory::singleton::SingletonObservation;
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
    /// ClassLoader 自身的类名；解析不出写 `None`（**不编名**，守 `class_idx == u32::MAX`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loader_class: Option<String>,
    pub retained: u64,
    pub loaded_classes: u64,
}

impl ClassLoaderRetainedSummary {
    /// 带类名的构造（沿用 [`ClassHistogramSummary::with_name`] 的注入范式：
    /// 算法层只带 `loader_class_idx`，名字对照表住在应用层）。
    #[must_use]
    pub fn with_name(c: &ClassLoaderRetained, name: Option<&str>) -> Self {
        Self {
            idx: c.idx,
            obj_id: c.obj_id,
            loader_class: name.map(str::to_string),
            retained: c.retained,
            loaded_classes: c.loaded_classes,
        }
    }
}

impl From<&ClassLoaderRetained> for ClassLoaderRetainedSummary {
    fn from(c: &ClassLoaderRetained) -> Self {
        Self {
            idx: c.idx,
            obj_id: c.obj_id,
            // 无对照表时诚实缺省，不拿索引猜名字
            loader_class: None,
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
    /// 同类候选在多个 dump 上的 retained 走势标签（M3）。
    ///
    /// `None` = 本次只看了一份快照，**不是**「没有增长」——过去这条反证只写在
    /// `disproof` 的自然语言里，现在它是个可判定的字段。取值是
    /// `jpa_analysis_memory::timeline::CrossDumpTrend::label()` 的稳定大写串。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cross_dump_trend: Option<&'static str>,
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
            cross_dump_trend: c.cross_dump_trend.map(|trend| trend.label()),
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
    /// HPROF 文件头声明的采集时刻（epoch 毫秒，**M3** 的排轴依据）。
    ///
    /// 它只来自 `header.timestamp_ms`（L1 同一条通道），**不以 mtime 顶替**：
    /// 现场那 4 份 dump 是拷出来的，mtime 全是拷贝时间，拿它排轴会把时序打乱。
    /// 文件头没写时本字段 `None` 且不入 JSON，`report timeline` 退回按文件名排序
    /// 并在输出里说明排序依据。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header_timestamp_ms: Option<u64>,
    /// 解析阶段摘要
    pub parse: ParseSummary,
    /// 图阶段摘要
    pub graph: GraphSummary,
    /// 支配树摘要
    pub dominator: DominatorSummary,
    /// 类直方图 Top-N（retained desc, shallow desc, class_idx asc）
    pub top_classes: Vec<ClassHistogramSummary>,
    /// **浅堆口径的 Top-N**（同一批全量桶按 `shallow_sum desc` 重排）。
    ///
    /// 它存在的唯一理由：[`Self::top_classes`] 的排序键是 `retained_sum`，而小对象
    /// 风暴（数百万个 `Integer` / `int[]`）在 retained 榜上不出头——那些档恰恰是
    /// 浅堆的第一消费者。只出 retained 榜就等于把这个出口堵死。
    /// 两榜不是两个口径的数据，是同一批桶的两根排序键，因此可直接互相对读。
    /// 空时整段不入 JSON（`skip_serializing_if`）；未列出 ≠ 没有浅堆消耗。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub top_classes_by_shallow: Vec<ClassHistogramSummary>,
    /// 大对象 Top-N（retained desc）
    pub big_objects: Vec<BigObjectSummary>,
    /// 大集合候选 Top-N（数组 / `java.util.*` 系，shallow 近似——见 `BigCollectionSummary`）
    pub big_collections: Vec<BigCollectionSummary>,
    /// ClassLoader 保留量 Top-N
    pub classloader_retained: Vec<ClassLoaderRetainedSummary>,
    /// 泄漏候选（H1~H4，只出候选，见模块头纪律 §1）
    pub leak_candidates: Vec<LeakCandidateSummary>,
    /// 单例类实例数观察（**M4**）：咨询性列表，**不进 `leak_candidates`**。
    ///
    /// 与 [`Self::leak_candidates`] 是两个平行字段：本段不参与任何启发式判定，
    /// 也不得被引用为泄漏证据（[`jpa_analysis_memory::singleton`] 模块头第 1 条）。
    /// 空时整段不入 JSON（`skip_serializing_if`），单次快照的既有输出逐字节不变；
    /// 但「空」只意味着**规则表内的类均未超线**——表外的类一律沉默，
    /// 未列出不等于实例数正常。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub singleton_observations: Vec<SingletonObservation>,
    /// 本轮生效的调用方补充单例规则（**M4 跨项目化**）：原样回显，便于复现咨询段。
    ///
    /// 回显的是**已解析并合层**后的形态（`/` 已归一为点号、同名只留一条），
    /// 不是用户输入的原文——只有这份文本才是真正送进扫描的那组规则。
    /// 以 `!` 起头的条目覆盖了内置上限，`!` 必须保留，否则回显与观察不同源。
    /// 空时整段不入 JSON（同 `singleton_observations`），未开旋钮的报告逐字节不变。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub singleton_rules_extra: Vec<String>,
    /// 跨 dump 对比（M3）：只在 `--baseline` 给出时产出。
    ///
    /// `None` 时本字段**不进 JSON**（`skip_serializing_if`），单次快照的既有输出
    /// 逐字节不变；不得拿它缺省成「两份没差异」。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cross_dump: Option<CrossDumpSection>,
    /// 引用强度分布（`strength_snapshot` 的七值计数）
    pub strength_counts: BTreeMap<String, u64>,
    /// 口径 caveat
    pub caveats: Vec<String>,
    /// 退出码（JPA-06-002 §23.1）：Success / PartialSuccess / GeneralFailure 三档
    pub exit_code: ExitCode,
}

/**
 * 跨 dump 对比的产品视图（**M3**）。
 *
 * 字段名与 `jpa_analysis_memory::timeline` 保持同形（`baseline_* / current_* /
 * *_delta_signed`）：参数顺序写反会把「单调下降的反证」变成「单调上升」，
 * 所以这里不用 `before / after` 这种时间词（计划风险表点名项）。
 * 本层只做投影，不算差值。
 */
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct CrossDumpSection {
    /// 基线侧标签（第一个入参那一侧的文件名）
    pub baseline_label: String,
    /// 对比侧标签
    pub current_label: String,
    /// 类直方图差分
    pub histogram: HistogramDiffSection,
    /// 泄漏候选的跨 dump 配对
    pub candidates: Vec<CandidateDeltaRow>,
    /// 不可达占比走势；两侧任一份拿不到图计数时为 `None`
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reachability: Option<ReachabilityTrendSection>,
    /// 可比性档（取两侧中更严的一档）
    pub comparability: String,
    /// 基线侧时刻反而不早于对比侧：只披露、不换序
    pub swapped: bool,
    /// 口径说明
    pub note: String,
}

impl CrossDumpSection {
    /// 从算法层差分折出产品视图。`reachability` 由调用方给（两份快照的图计数）。
    #[must_use]
    pub fn new(
        diff: &jpa_analysis_memory::timeline::MemoryDiff,
        reachability: Option<&jpa_analysis_memory::timeline::ReachabilityTrend>,
    ) -> Self {
        Self {
            baseline_label: diff.baseline_label.clone(),
            current_label: diff.current_label.clone(),
            histogram: HistogramDiffSection::from(&diff.histogram),
            candidates: diff
                .candidates
                .iter()
                .map(CandidateDeltaRow::from)
                .collect(),
            reachability: reachability.map(ReachabilityTrendSection::from),
            comparability: diff.comparability.tag().to_string(),
            swapped: diff.swapped,
            note: diff.note.clone(),
        }
    }
}

/// 类直方图差分段。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct HistogramDiffSection {
    pub rows: Vec<HistogramDeltaRow>,
    /// 超出 `max_rows` 而未列出的档数（截断必须披露，不静默）
    pub truncated_rows: usize,
    pub both_count: usize,
    pub baseline_only_count: usize,
    pub current_only_count: usize,
    pub baseline_class_count: usize,
    pub current_class_count: usize,
}

impl From<&jpa_analysis_memory::timeline::HistogramDiff> for HistogramDiffSection {
    fn from(diff: &jpa_analysis_memory::timeline::HistogramDiff) -> Self {
        Self {
            rows: diff.rows.iter().map(HistogramDeltaRow::from).collect(),
            truncated_rows: diff.truncated_rows,
            both_count: diff.both_count,
            baseline_only_count: diff.baseline_only_count,
            current_only_count: diff.current_only_count,
            baseline_class_count: diff.baseline_class_count,
            current_class_count: diff.current_class_count,
        }
    }
}

/// 一档类的差分行。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct HistogramDeltaRow {
    pub class_name: String,
    /// 缺侧是 `null` 而不是 `0`：「该类在对比侧没再出现」读不出「降为 0」
    pub baseline_instance_count: Option<u64>,
    pub current_instance_count: Option<u64>,
    pub instance_count_delta_signed: i64,
    pub baseline_retained_bytes: Option<u64>,
    pub current_retained_bytes: Option<u64>,
    pub retained_delta_signed: i64,
    /// `BOTH | BASELINE_ONLY | CURRENT_ONLY`
    pub presence: &'static str,
}

impl From<&jpa_analysis_memory::timeline::ClassDelta> for HistogramDeltaRow {
    fn from(row: &jpa_analysis_memory::timeline::ClassDelta) -> Self {
        Self {
            class_name: row.class_name.clone(),
            baseline_instance_count: row.baseline_instance_count,
            current_instance_count: row.current_instance_count,
            instance_count_delta_signed: row.instance_count_delta_signed,
            baseline_retained_bytes: row.baseline_retained_bytes,
            current_retained_bytes: row.current_retained_bytes,
            retained_delta_signed: row.retained_delta_signed,
            presence: row.presence.label(),
        }
    }
}

/// 一条候选的跨 dump 配对行。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct CandidateDeltaRow {
    pub heuristic: String,
    /// 匹配键里的类名（回显原文，便于人工复核路径哈希是否并错了档）
    pub class_name: Option<String>,
    /// 引用路径类名序列的 64-bit 签名（十六进制，只作复核用途）
    pub root_path_signature: String,
    pub baseline_retained_bytes: Option<u64>,
    pub current_retained_bytes: Option<u64>,
    pub retained_delta_signed: i64,
    pub baseline_instance_count: Option<u64>,
    pub current_instance_count: Option<u64>,
    pub instance_count_delta_signed: i64,
    pub presence: &'static str,
}

impl From<&jpa_analysis_memory::timeline::CandidateDelta> for CandidateDeltaRow {
    fn from(row: &jpa_analysis_memory::timeline::CandidateDelta) -> Self {
        Self {
            heuristic: row.key.heuristic.clone(),
            class_name: row.key.class_name.clone(),
            root_path_signature: format!("{:016x}", row.key.root_path_signature_hash),
            baseline_retained_bytes: row.baseline_retained_bytes,
            current_retained_bytes: row.current_retained_bytes,
            retained_delta_signed: row.retained_delta_signed,
            baseline_instance_count: row.baseline_instance_count,
            current_instance_count: row.current_instance_count,
            instance_count_delta_signed: row.instance_count_delta_signed,
            presence: row.presence.label(),
        }
    }
}

/// 不可达占比走势段（现场 86%→87%→40%→45% 那一跳就是这条）。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct ReachabilityTrendSection {
    pub points: Vec<ReachabilityPointRow>,
    /// 不可达节点数走势（`MONOTONIC_* | FLUCTUATING | FLAT | SINGLE_DUMP`）
    pub unreachable_trend: &'static str,
    /// 可达堆字节走势
    pub reachable_trend: &'static str,
}

impl From<&jpa_analysis_memory::timeline::ReachabilityTrend> for ReachabilityTrendSection {
    fn from(trend: &jpa_analysis_memory::timeline::ReachabilityTrend) -> Self {
        Self {
            points: trend
                .points
                .iter()
                .map(|point| ReachabilityPointRow {
                    label: point.label.clone(),
                    total_nodes: point.total_nodes,
                    unreachable_nodes: point.unreachable_nodes,
                    unreachable_permille: point.unreachable_permille,
                    reachable_bytes: point.reachable_bytes,
                    reachable_delta_signed: point.reachable_delta_signed,
                })
                .collect(),
            unreachable_trend: trend.unreachable_trend.label(),
            reachable_trend: trend.reachable_trend.label(),
        }
    }
}

/// 占比走势的一个轴点。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct ReachabilityPointRow {
    pub label: String,
    pub total_nodes: u64,
    pub unreachable_nodes: u64,
    /// 千分比整数（`860` = 86.0%）；分母为 0 时 `null`，不硬算成 0
    pub unreachable_permille: Option<u32>,
    pub reachable_bytes: u64,
    /// 与上一点的可达堆差；首点 `null`
    pub reachable_delta_signed: Option<i64>,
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
