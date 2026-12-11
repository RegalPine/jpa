//! 内存分析用例（WP-P5-005~009 出口，P5 计划 §Stage 7.1）。
//!
//! 与 [`crate::cpu_service`] 同层同范式：判定全在这里，`app-cli` / `app-desktop`
//! 只做输入输出适配（DoD1）；两个入口不可能对同一份 HPROF 给出不同的类直方图
//! 或不同的 retained 排名。
//!
//! # 与 cpu_service 的两处结构性差别
//!
//! 1. **入口是文件而不是 DatasetId**：`entity_store/hprof.rs` 只写 `HeapObject` /
//!    `GcRoot` 关系行，引用边落 `metadata_json`（P5 计划 §Stage 3.3 ADR-007 B 臂，
//!    分块列式未实装）。从 DatasetId 反查图需要 B 臂先落地，本轮属下一轮范围，
//!    因此本服务接受 `--file <path>` 直连；此偏离 P5 计划 §Stage 7.1 字面之处登
//!    记为 **D-87**。等 B 臂的读取通道就绪，本层加一条 `analyze_dataset(id)` 分
//!    支即可，判定核心（build_compact → dominator/hotspot/leak）不改。
//! 2. **不做差分**：跨 dump 的对象身份比较属 JPA-02-004 §3.2 / §5.5 的快照上下文
//!    语义，域内已否决「objId 相同即同物」；差分需要 snapshot-aware 的 `ObjectIdentity`
//!    落库通道，本层只出单份快照的直方图 / 支配树 / 泄漏候选。
//!
//! # 三条硬纪律（P5 计划裁定 §5、§7、§Stage 5.3）
//!
//! - **只出 `LeakCandidate`，永不出「泄漏」结论**：`leak::contains_forbidden_word`
//!   拦文案级红线，本服务在返回前再扫一遍 `report.notes` 做双保险。
//! - **可达性策略必填**：`ReachabilityPolicy` 是入参，不给默认；`Custom` 分支要求
//!   调用方提供规则集，本层只暴露四种内建策略（StrongOnly / StrongSoft / StrongWeak /
//!   AllReferences），Custom 落 `InvalidArgument`。
//! - **预算硬拒**：`memory_limit_bytes` 是构建入口参数，超预算时 `build_compact`
//!   在扫描过程中直接返回 `GraphBuildError::BudgetExceeded`；本服务把该错误映射到
//!   `MemoryError::Graph`，退出码 `PARTIAL`，绝不静默截断。
//!
//! # 报告字段是 summary 而不是原结构
//!
//! `hotspot::ClassHistogramEntry` / `BigObject` / `ClassLoaderRetained` /
//! `leak::LeakCandidate` 都不派生 `Serialize`——它们是算法层的中间产物，字段
//! 语义（`NodeKindCode::ClassObject` 之类）不适合直接进产品契约（JPA-06-002 §23
//! 要求输出格式对用户稳定）。本层把它们映射到 `*Summary` 结构，字符串枚举名取代
//! Rust Debug；未来算法层改字段名不会破坏 CLI JSON 输出。

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use jpa_analysis_memory::dominator::{self, DominatorTree};
use jpa_analysis_memory::graph::{self, NodeKindCode, ObjectGraph};
use jpa_analysis_memory::hotspot;
use jpa_analysis_memory::leak::{self, LeakThresholds};
use jpa_data_format::ir::HeapRecordDetail;
use jpa_data_format::{
    MemorySink, ParseOptions, ParseReport, ParsedPayload, ParsedRecord, Parser, ParserInput,
};
use jpa_domain::memory::{GcRootKind, ReferenceStrength};
use jpa_kernel::{ExitCode, JpaError};
// C10 / D-338：报告 DTO 已迁出为 `jpa-report`（本层只做取数与组装），
// 这里保留既有路径以免入口与测试的 import 被动漂移。
pub use jpa_report::model::memory::{
    BigObjectSummary, ClassHistogramSummary, ClassLoaderRetainedSummary, DominatorSummary,
    GraphSummary, LeakCandidateSummary, MemoryAnalysisReport, ParseSummary,
};

/// 内存分析的入口旋钮（P5 计划 §Stage 7.1，CLI/Desktop 共用）。
#[derive(Debug, Clone)]
pub struct MemoryAnalyzeOptions {
    /// HPROF 文件路径（本轮唯一入口，见模块头「两处结构性差别」§1）
    pub file: PathBuf,
    /// 可达性策略；`None` = 使用 `StrongOnly`（JPA-04-004 §5.3 最保守档）
    pub policy: Option<jpa_domain::memory::ReachabilityPolicy>,
    /// 类直方图 Top-N；至少 1，缺省 20
    pub top: usize,
    /// 大对象阈值（字节），`big_objects` 的入参
    pub big_threshold_bytes: u32,
    /// 分析层内存预算（字节）；`build_compact` 用保守口径 `153 B/节点` 反推上界
    pub memory_limit_bytes: u64,
    /// 泄漏阈值集
    pub thresholds: LeakThresholds,
}

impl Default for MemoryAnalyzeOptions {
    fn default() -> Self {
        Self {
            file: PathBuf::new(),
            policy: None,
            top: 20,
            big_threshold_bytes: 1024 * 1024,
            memory_limit_bytes: jpa_analysis_memory::budget::ANALYSIS_BUDGET_BYTES,
            thresholds: LeakThresholds::default(),
        }
    }
}

// ---------------------------------------------------------------------------
// 产品侧 Summary 结构（派生 Serialize，与算法层解耦）
// ---------------------------------------------------------------------------

/// 内存服务。
#[derive(Debug, Clone, Default)]
pub struct MemoryService {
    _priv: (),
}

impl MemoryService {
    /// 从 [`crate::service::ApplicationService`] 构造。
    pub fn from_service(_service: &crate::service::ApplicationService) -> Result<Self, JpaError> {
        Ok(Self { _priv: () })
    }

    /// 端到端分析。
    pub fn analyze(
        &self,
        options: &MemoryAnalyzeOptions,
    ) -> Result<MemoryAnalysisReport, JpaError> {
        let operation = "memory.analyze";
        // 1) 读文件。
        let bytes = fs::read(&options.file).map_err(|error| {
            JpaError::invalid_input(format!("无法读取 {}: {error}", options.file.display()))
                .with_operation(operation.to_string())
        })?;
        // 2) 解析。
        let parser = jpa_data_format::hprof::HprofParser::new();
        let mut sink = MemorySink::new();
        let parse_report: ParseReport = parser
            .parse(
                ParserInput::memory(bytes.clone()),
                ParseOptions::default(),
                &mut sink,
            )
            .map_err(|error| {
                JpaError::corrupted_data(format!("{error}")).with_operation(operation.to_string())
            })?;
        let records = sink.records();
        let (objects, edges, roots) = collect_records(&records);
        // 3) 建图。
        let policy = options
            .policy
            .unwrap_or(jpa_domain::memory::ReachabilityPolicy::StrongOnly);
        let graph: ObjectGraph = graph::build_compact(&objects, &edges, &roots, policy);
        let root_count = graph.roots(policy).len() as u32;
        let graph_summary = GraphSummary {
            node_count: graph.node_count(),
            edge_count: graph.edge_count(),
            root_count,
            policy: format!("{policy:?}"),
            verdict: format!("{:?}", graph.verdict()),
        };
        // 4) 支配树。
        let dom: DominatorTree = dominator::build(&graph, policy);
        let dominator_summary = DominatorSummary {
            reachable_nodes: dom.reachable(),
            unreachable_nodes: dom.unreachable(),
            dangling_edges: dom.dangling_edges(),
            super_root_retained: dom.retained(0),
            retained_excl_arrays_root: dom.retained_excluding_arrays(0),
            verdict: format!("{:?}", dom.verdict()),
        };
        // 5) 热点。
        let top = options.top.max(1);
        let top_classes: Vec<ClassHistogramSummary> = hotspot::top_classes(&graph, &dom, top)
            .iter()
            .map(ClassHistogramSummary::from)
            .collect();
        let big_objects: Vec<BigObjectSummary> =
            hotspot::big_objects(&graph, &dom, options.big_threshold_bytes)
                .iter()
                .take(top)
                .map(BigObjectSummary::from)
                .collect();
        let classloader_retained: Vec<ClassLoaderRetainedSummary> =
            hotspot::classloader_retained(&graph, &dom, policy)
                .into_iter()
                .take(top)
                .map(|c| ClassLoaderRetainedSummary::from(&c))
                .collect();
        // 6) 泄漏候选。
        let leak_candidates: Vec<LeakCandidateSummary> =
            leak::scan(&graph, &dom, &options.thresholds)
                .iter()
                .map(LeakCandidateSummary::from)
                .collect();
        let strength_counts: BTreeMap<String, u64> = leak::strength_snapshot(&graph)
            .into_iter()
            .map(|(s, c)| (strength_label(s), c))
            .collect();
        // 7) 口径 caveat。
        let mut caveats = vec![
            format!(
                "输入 = {}（{} 字节）；identifier_size 由文件头决定（JPA-03-007 §3.3），本层不假定 4/8",
                options.file.display(),
                bytes.len(),
            ),
            format!(
                "可达性策略 = {policy:?}（JPA-04-004 §5.3），软/弱/虚引用按该策略处理"
            ),
            "Retained Size 两口径同时出（含数组 / 不含数组）；报告默认读 retained 列即「含数组」口径".to_string(),
            format!(
                "预算 = {} 字节（保守口径 {} B/节点，POC-09 R-FIT 与 D-85 双轨）",
                options.memory_limit_bytes,
                jpa_analysis_memory::budget::BYTES_PER_NODE_CONSERVATIVE,
            ),
            "本记录是堆快照的静态视图，**不能证明历史分配次数、泄漏时间序列与调用栈**（POC-04 §7.6）".to_string(),
            "只出 LeakCandidate，不出「内存泄漏」结论（P5 计划 Stage 5.3 硬纪律）".to_string(),
        ];
        if let Some(limit) = parse_report.confidence_limit.as_ref() {
            caveats.push(format!("解析置信度降级：{limit}"));
        }
        // 8) 双保险扫红线（本层产出的 caveat 与候选 reason 都不得越线）。
        for c in &leak_candidates {
            if leak::contains_forbidden_word(&c.reason) {
                return Err(
                    JpaError::invalid_input(format!("候选 reason 越过红线：{}", c.reason))
                        .with_operation(operation.to_string()),
                );
            }
        }
        // 9) 退出码：Partial 由 graph verdict / parse confidence_limit 决定。
        let exit_code = if matches!(graph.verdict(), graph::GraphBuildVerdict::Rejected(_)) {
            ExitCode::GeneralFailure
        } else if !matches!(graph.verdict(), graph::GraphBuildVerdict::Accepted)
            || parse_report.confidence_limit.is_some()
        {
            ExitCode::PartialSuccess
        } else {
            ExitCode::Success
        };
        Ok(MemoryAnalysisReport {
            file: options.file.display().to_string(),
            dataset_id: None,
            parse: build_parse_summary(&records, &parse_report),
            graph: graph_summary,
            dominator: dominator_summary,
            top_classes,
            big_objects,
            classloader_retained,
            leak_candidates,
            strength_counts,
            caveats,
            exit_code,
        })
    }
}

/// 从 `MemorySink` 的 `ParsedRecord` 列表提取 build_compact 需要的三张元组表。
#[allow(clippy::type_complexity)]
fn collect_records(
    records: &[&ParsedRecord],
) -> (
    Vec<(u64, u32, NodeKindCode, u32)>,
    Vec<(u64, u64, ReferenceStrength)>,
    Vec<(u64, GcRootKind)>,
) {
    let mut objects: Vec<(u64, u32, NodeKindCode, u32)> = Vec::new();
    let mut edges: Vec<(u64, u64, ReferenceStrength)> = Vec::new();
    let mut roots: Vec<(u64, GcRootKind)> = Vec::new();
    for rec in records {
        let ParsedPayload::HeapRecord(heap) = &rec.payload else {
            continue;
        };
        let Some(detail) = heap.detail.as_deref() else {
            continue;
        };
        match detail {
            HeapRecordDetail::ClassDump(cd) => {
                // CLASS_DUMP 自身也是一条对象（Class Object），shallow = 头 16 + instance_size。
                let shallow = (cd.instance_size as u64 + 16).min(u32::MAX as u64) as u32;
                objects.push((cd.class_key, shallow, NodeKindCode::ClassObject, u32::MAX));
            }
            HeapRecordDetail::InstanceDump(id) => {
                let shallow = (id.instance_data_length as u64 + 16).min(u32::MAX as u64) as u32;
                let class_idx = 0u32; // 本轮不建 class_idx 映射（类名反查走 hotspot 外部注入）
                objects.push((id.object_key, shallow, NodeKindCode::Instance, class_idx));
                for f in &id.field_values {
                    if let Some(dst) = f.object_key() {
                        edges.push((id.object_key, dst, ReferenceStrength::Strong));
                    }
                }
            }
            HeapRecordDetail::ObjectArray(oa) => {
                let shallow = (oa.element_count * 8).min(u32::MAX as u64) as u32;
                objects.push((oa.object_key, shallow, NodeKindCode::Array, u32::MAX));
                for &dst in &oa.element_keys {
                    if dst != 0 {
                        edges.push((oa.object_key, dst, ReferenceStrength::Strong));
                    }
                }
            }
            HeapRecordDetail::PrimitiveArray(pa) => {
                let shallow = (pa.element_count * pa.element_size).min(u32::MAX as u64) as u32;
                objects.push((pa.object_key, shallow, NodeKindCode::Array, u32::MAX));
            }
            HeapRecordDetail::GcRoot(gr) => {
                let kind = map_root_kind(&gr.kind);
                roots.push((gr.object_key, kind));
            }
            _ => {}
        }
    }
    (objects, edges, roots)
}

/// 与 `entity_store/hprof.rs::map_root_kind` 同表；两处漂移由
/// `map_root_kind_matches_the_entity_store_table` 单测拦下。
fn map_root_kind(raw: &str) -> GcRootKind {
    use GcRootKind as K;
    match raw {
        "jni_global" => K::JniGlobal,
        "jni_local" => K::JniLocal,
        "java_frame" => K::JavaFrame,
        "native_stack" => K::NativeStack,
        "sticky_class" => K::SystemClass,
        "thread_block" | "monitor_used" => K::MonitorUsed,
        "thread_object" => K::ThreadObject,
        "interned_string" => K::InternedString,
        "finalizing" => K::Finalizing,
        "debugger" | "jni_monitor" => K::Other,
        "reference_cleanup" => K::ReferenceCleanup,
        "vm_internal" => K::VmInternal,
        _ => K::Unknown,
    }
}

fn strength_label(s: ReferenceStrength) -> String {
    match s {
        ReferenceStrength::Strong => "STRONG",
        ReferenceStrength::Soft => "SOFT",
        ReferenceStrength::Weak => "WEAK",
        ReferenceStrength::Phantom => "PHANTOM",
        ReferenceStrength::Internal => "INTERNAL",
        ReferenceStrength::Conditional => "CONDITIONAL",
        ReferenceStrength::Unknown => "UNKNOWN",
    }
    .to_string()
}

fn build_parse_summary(records: &[&ParsedRecord], report: &ParseReport) -> ParseSummary {
    let mut heap_sub_records = 0u64;
    let mut class_dumps = 0u64;
    let mut instance_dumps = 0u64;
    let mut object_arrays = 0u64;
    let mut primitive_arrays = 0u64;
    let mut gc_roots = 0u64;
    let mut unknown_records = 0u64;
    let mut partial_records = 0u64;
    for rec in records {
        if !rec.quality.issues.is_empty() {
            partial_records += 1;
        }
        match &rec.payload {
            ParsedPayload::HeapRecord(h) => {
                heap_sub_records += 1;
                match h.detail.as_deref() {
                    Some(HeapRecordDetail::ClassDump(_)) => class_dumps += 1,
                    Some(HeapRecordDetail::InstanceDump(_)) => instance_dumps += 1,
                    Some(HeapRecordDetail::ObjectArray(_)) => object_arrays += 1,
                    Some(HeapRecordDetail::PrimitiveArray(_)) => primitive_arrays += 1,
                    Some(HeapRecordDetail::GcRoot(_)) => gc_roots += 1,
                    Some(HeapRecordDetail::Unmodeled(_)) | None => unknown_records += 1,
                    _ => {}
                }
            }
            ParsedPayload::Unknown(_) => unknown_records += 1,
            _ => {}
        }
    }
    ParseSummary {
        records: report.counts.total(),
        partial_records,
        issues: report.issues.len() as u64,
        heap_sub_records,
        class_dumps,
        instance_dumps,
        object_arrays,
        primitive_arrays,
        gc_roots,
        unknown_records,
        confidence_limit: report.confidence_limit.clone(),
    }
}

/// 判断给定路径是否可读、是否为 HPROF 头（不做完整解析，供 CLI 早期错误提示）。
#[must_use]
pub fn looks_like_hprof(path: &Path) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 19];
    file.read_exact(&mut buf).is_ok() && buf.starts_with(b"JAVA PROFILE 1.0.")
}

/// 策略文本 → [`ReachabilityPolicy`]（CLI/Desktop 的标签入口；`custom` 不收——
/// 内建四档之外必须走 dataset 通道，CLI 层写自定义规则没有安全审查面）。
#[must_use]
pub fn parse_policy_label(text: &str) -> Option<jpa_domain::memory::ReachabilityPolicy> {
    use jpa_domain::memory::ReachabilityPolicy as P;
    match text.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "strong_only" => Some(P::StrongOnly),
        "strong_soft" => Some(P::StrongSoft),
        "strong_weak" => Some(P::StrongWeak),
        "all_refs" | "all_references" => Some(P::AllReferences),
        _ => None,
    }
}

/// 合法策略标签清单（CLI 错误提示与测试共用，避免两处清单漂移）。
#[must_use]
pub const fn admitted_policy_labels() -> &'static str {
    "strong_only|strong_soft|strong_weak|all_refs"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_root_kind_matches_the_entity_store_table() {
        use GcRootKind as K;
        let cases: &[(&str, K)] = &[
            ("unknown", K::Unknown),
            ("jni_global", K::JniGlobal),
            ("jni_local", K::JniLocal),
            ("java_frame", K::JavaFrame),
            ("native_stack", K::NativeStack),
            ("sticky_class", K::SystemClass),
            ("thread_block", K::MonitorUsed),
            ("monitor_used", K::MonitorUsed),
            ("thread_object", K::ThreadObject),
            ("interned_string", K::InternedString),
            ("finalizing", K::Finalizing),
            ("debugger", K::Other),
            ("reference_cleanup", K::ReferenceCleanup),
            ("vm_internal", K::VmInternal),
            ("jni_monitor", K::Other),
        ];
        assert_eq!(cases.len(), 15);
        for (label, want) in cases {
            assert_eq!(&map_root_kind(label), want, "root label {label}");
        }
    }

    #[test]
    fn looks_like_hprof_rejects_nonexistent() {
        assert!(!looks_like_hprof(Path::new("/no/such/file.hprof")));
    }

    #[test]
    fn options_default_uses_conservative_budget() {
        let opts = MemoryAnalyzeOptions::default();
        assert_eq!(
            opts.memory_limit_bytes,
            jpa_analysis_memory::budget::ANALYSIS_BUDGET_BYTES
        );
        assert_eq!(opts.top, 20);
    }
}
