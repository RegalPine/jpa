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

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use jpa_analysis_memory::dominator::{self, DominatorTree, DominatorVerdict};
use jpa_analysis_memory::graph::{self, NodeKindCode, ObjectGraph};
use jpa_analysis_memory::hotspot;
use jpa_analysis_memory::leak::{self, LeakThresholds};
use jpa_analysis_memory::paths::{self, ExcludedEdges};
use jpa_data_format::ir::{HeapRecordDetail, HprofClassDump, HprofLoadClass};
use jpa_data_format::{
    MemorySink, ParseIssue, ParseOptions, ParseReport, ParsedPayload, ParsedRecord, Parser,
    ParserInput,
};
use jpa_domain::memory::{GcRootKind, ReferenceStrength};
use jpa_kernel::{ExitCode, JpaError};
// C10 / D-338：报告 DTO 已迁出为 `jpa-report`（本层只做取数与组装），
// 这里保留既有路径以免入口与测试的 import 被动漂移。
pub use jpa_report::model::memory::{
    BigCollectionSummary, BigObjectSummary, ClassHistogramSummary, ClassLoaderRetainedSummary,
    DominatorSummary, GraphSummary, LeakCandidateSummary, MemoryAnalysisReport, ParseIssueSummary,
    ParseSummary, PathHopSummary, ReferencePathSummary,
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
        // 2) 解析。预算必须真的传下去：此前这里是 `ParseOptions::default()`，
        //    而第 7 步的 caveat 打印的是 `options.memory_limit_bytes`——报出来的
        //    预算和实际生效的预算是两个数（真实样本上 483 MB 的堆按 192 MiB 索引
        //    预算跑到 INDEX_EXHAUSTED，披露的却是另一个值）。
        let mut parse_options = ParseOptions::default();
        parse_options.memory_limit_bytes = options.memory_limit_bytes;
        // 与 `import_service::run_import` 同一条自洽约束：`validate` 拒绝
        // `max_record_size > memory_limit_bytes`，用户只调总预算时不该收到
        // 「限额互相矛盾」。一条记录不允许比整轮预算还大。
        parse_options.max_record_size = parse_options
            .max_record_size
            .min(options.memory_limit_bytes);
        parse_options.max_string_length = parse_options
            .max_string_length
            .min(options.memory_limit_bytes);
        let parser = jpa_data_format::hprof::HprofParser::new();
        let mut sink = MemorySink::new();
        let parse_report: ParseReport = parser
            .parse(ParserInput::memory(bytes.clone()), parse_options, &mut sink)
            .map_err(|error| {
                JpaError::corrupted_data(format!("{error}")).with_operation(operation.to_string())
            })?;
        let records = sink.records();
        let (objects, edges, roots, classes, loader_stats) = collect_records(&records);
        // 解析摘要提前算：口径 caveat 要拿它对账，不能等组装报告时再算一遍。
        let parse_summary = build_parse_summary(&records, &parse_report);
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
            .map(|e| ClassHistogramSummary::with_name(e, classes.name(e.class_idx)))
            .collect();
        // 引用路径的排除边集：产品链路不做「假设切断」分析，全轮复用一个空集，
        // 不在每行目标上重建（`nearest_path` 只对真正渲染的 Top-N 调用，成本上界 = top 次 BFS）。
        let excluded = ExcludedEdges::new();
        let big_objects: Vec<BigObjectSummary> =
            hotspot::big_objects(&graph, &dom, options.big_threshold_bytes)
                .iter()
                .take(top)
                .map(|b| {
                    BigObjectSummary::with_path(
                        b,
                        reference_path_summary(
                            &graph, &classes, b.idx, b.obj_id, policy, &excluded,
                        ),
                    )
                })
                .collect();
        let big_collections: Vec<BigCollectionSummary> =
            hotspot::big_collection_candidates(&graph, &dom, options.big_threshold_bytes)
                .iter()
                .take(top)
                .map(BigCollectionSummary::from)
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
                .map(|c| {
                    LeakCandidateSummary::with_path(
                        c,
                        reference_path_summary(
                            &graph, &classes, c.node_idx, c.obj_id, policy, &excluded,
                        ),
                    )
                })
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
                "预算 = {} 字节（保守口径 {} B/节点，POC-09 R-FIT 与 D-85 双轨）；索引侧取其中的 {}‰",
                options.memory_limit_bytes,
                jpa_analysis_memory::budget::BYTES_PER_NODE_CONSERVATIVE,
                jpa_data_format::hprof::stream::INDEX_BUDGET_PERMILLE,
            ),
            format!(
                "类维度：登记 {} 档类（含基本类型数组的合成档），{} 个对象未能定类；\
                 未定类的原因是没有 CLASS_DUMP/LOAD_CLASS 依据，不是同类",
                classes.len(),
                graph.unresolved_classes,
            ),
            "类直方图两列 retained 口径不同：`retained_sum` 逐节点取支配子树之和，\
             同类节点互相支配时嵌套重复计数（只作上界读，不可与 shallow 对账）；\
             `retained_by_idom` 把每个节点的 shallow 归给直接支配者所属类，只计一次，\
             占比与对账一律用它（D-384 / D-385）".to_string(),
            "不可达对象的 retained 恒为 0——支配树只覆盖可达堆，垃圾对象不支配任何东西。\
             大对象表里「shallow 很大而 retained=0」的行是口径正确读数，须与上面的不可达计数\
             对读，不可当成「该对象无占用」（D-393）".to_string(),
            "本记录是堆快照的静态视图，**不能证明历史分配次数、泄漏时间序列与调用栈**（POC-04 §7.6）".to_string(),
            "只出 LeakCandidate，不出「内存泄漏」结论（P5 计划 Stage 5.3 硬纪律）".to_string(),
        ];
        if let Some(limit) = parse_report.confidence_limit.as_ref() {
            caveats.push(format!("解析置信度降级：{limit}"));
        }
        // **D-388**：预算耗尽时解析层的 `account_edge` 直接跳过，`resolved_edges` /
        // `dangling_edges` 双双为 0 是**哨兵值**。不写这一句，报告里的「0 条引用悬空」
        // 就被读成「§8.5 第 2 类检验过了且干净」，而它其实没被检验。
        if parse_report
            .confidence_limit
            .as_deref()
            .is_some_and(|text| text.contains("索引预算耗尽"))
        {
            caveats.push(
                "索引预算耗尽期间引用边未判定：解析层的 resolved_edges / dangling_edges \
                 在该状态下跳过统计，读到的 0 是「未判定」而不是「引用完整性良好」；\
                 本报告的悬空边数只覆盖进入对象表的那部分记录（D-388）。"
                    .to_string(),
            );
        }
        // **D-394**：ClassLoader 判定依据与盲区必须随报告走——不披露的话，
        // 「本快照未判定出 ClassLoader 节点」会被读成「这个进程没有自定义类加载器」。
        caveats.push(format!(
            "ClassLoader 判定：沿 CLASS_DUMP 的 super 链上溯到 `{LOADER_CLASS_NAME}` 的类，\
             其实例标为 CLASS_LOADER；另有 {} 个实例仅凭 CLASS_DUMP.class_loader_key 旁证命中。\
             本轮判定 loader 类 {} 个、loader 实例 {} 个、dump 内出现 {} 个 loader 对象 id；\
             {} 个类的继承链在本 dump 内不完整（super 无对应 CLASS_DUMP），未判定即不猜——\
             这些类若其实是 loader，其 retained 与 H3 候选会漏报（D-394）",
            loader_stats.id_only_hits,
            loader_stats.loader_classes,
            loader_stats.loader_instances,
            loader_stats.loader_ids,
            loader_stats.broken_chains,
        ));
        // **D-395**：分解必须加得出总数；LOAD_CLASS 走同一 HeapRecord 通道但**不进对象表**，
        // 不写这一句，读者会拿它去对图节点数。
        caveats.push(format!(
            "解析计数对账：heap 子记录 {} = Class {} + Instance {} + ObjArr {} + PrimArr {} + \
             Root {} + LoadClass {} + 未建模 {} + 其他 {}；LOAD_CLASS 不进对象表，故不计入图节点（D-395）",
            parse_summary.heap_sub_records,
            parse_summary.class_dumps,
            parse_summary.instance_dumps,
            parse_summary.object_arrays,
            parse_summary.primitive_arrays,
            parse_summary.gc_roots,
            parse_summary.load_classes,
            parse_summary.unmodeled_heap_records,
            parse_summary.other_heap_records,
        ));
        // **WP-P5-006**：引用路径口径必须随报告走——不披露的话，「最短路径」会被读成
        // 「唯一路径」，而同一 BFS 层可能有多个等长前驱（`alternate_shortest > 0`）。
        caveats.push(
            "引用路径：对 Top-N 大对象与泄漏候选各给一条超级根→目标的最短路径（按当前 policy、\
             无排除边，走 paths::nearest_path）；标注「最短不唯一: k」表示同层还有 k 条等长候选，\
             「不可达」表示该目标在当前 policy 下不在可达堆内（JPA-04-005 §2.6）"
                .to_string(),
        );
        // 8) 双保险扫红线（本层产出的 caveat 与候选 reason 都不得越线）。
        for c in &leak_candidates {
            if leak::contains_forbidden_word(&c.reason) {
                return Err(
                    JpaError::invalid_input(format!("候选 reason 越过红线：{}", c.reason))
                        .with_operation(operation.to_string()),
                );
            }
        }
        // 9) 退出码：graph verdict / 支配树 verdict / parse confidence_limit 三者取最重档。
        //    此前只看前两者里的 graph 一项，于是「87% 对象不可达」的真实快照仍报 SUCCESS。
        let exit_code = decide_exit_code(
            graph.verdict(),
            dom.verdict(),
            parse_report.confidence_limit.as_deref(),
        );
        Ok(MemoryAnalysisReport {
            file: options.file.display().to_string(),
            dataset_id: None,
            parse: parse_summary,
            graph: graph_summary,
            dominator: dominator_summary,
            top_classes,
            big_objects,
            big_collections,
            classloader_retained,
            leak_candidates,
            strength_counts,
            caveats,
            exit_code,
        })
    }
}

/// 对象头字节数（64 位 HotSpot + 压缩 oop：mark 8 + klass 4 + length 4 = 16）。
///
/// HPROF 里**没有** shallow size 这一项：`instance_data_length`、对象数组的元素区、
/// `PRIMITIVE_ARRAY_DUMP` 的 `data_byte_length` 全是**载荷**字节数（解析层同样按此
/// 口径落 `shallow_size`，见 `parser-hprof::stream` 里「对象头口径属分析层」的注释）。
/// 四类对象必须**一致地**加头——真实样本上的缺陷正是实例/类对象加了 16 而两类数组
/// 没加，于是「数组占堆 22%」的那种堆被系统性低估，直方图与大对象榜一起偏小。
const OBJECT_HEADER_BYTES: u64 = 16;

/// 标识宽度的兜底档（仅在解析层未给 `shallow_size` 时使用）。
///
/// 当前 `OBJECT_ARRAY_DUMP` 必给 `Some(count × idsize)`，走到兜底即说明上游漏传；
/// 按 8 字节估而**不按 `element_keys.len()` 猜**，是为了不把「宽度未知」写成
/// 「宽度确定」（`IdentifierSize` 只有两档合法值，猜错一半就是 M 级偏差）。
const FALLBACK_IDENTIFIER_BYTES: u64 = 8;

/// 所有 `CLASS_DUMP` 自身所属的类（`NodeRecord::class_idx` 需要一个桶，
/// 留 `u32::MAX` 会把 2 千余个类对象与「未解析」混进同一桶）。
const META_CLASS_NAME: &str = "java.lang.Class";

/// 类身份——`class_idx` 的键空间。
///
/// 三种形态的来源各不相同，混成一个 `u64` 会把「数组的类」与「实例的类」撞车：
/// `Loaded` 取堆里 Class Object 的 objId（实例的 `class_key`、对象数组的
/// `array_class_key`）；`PrimitiveArray` 是 HPROF 不给 class object id 的基本类型
/// 数组，按元素类型码合成一档（与 `jcmd GC.class_histogram` 的 `int[]` 同形）；
/// `MetaClass` 是类对象自己的那档。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ClassIdentity {
    /// 堆里一个 Class Object 的 objId
    Loaded(u64),
    /// 基本类型数组（键为 HPROF 元素类型码 4..=11）
    PrimitiveArray(u8),
    /// `java.lang.Class`
    MetaClass,
}

/// `class_idx` ↔ 类名的对照表。
///
/// 直方图只按紧凑下标分桶（算法层不知道名字，也不该知道），但**输出侧必须能还原成
/// 人能读的名字**——此前 `class_idx` 恒为 0，Top-N 类榜退化成「两桶 + 一列数字」，
/// 等于没有类维度。名字解析不出来时留 `None`，**不得编一个名字**（同 §7.2 的
/// 「字符串表被预算裁掉」处置）。
#[derive(Debug, Default)]
pub struct ClassIndexTable {
    ids: HashMap<ClassIdentity, u32>,
    names: Vec<Option<String>>,
}

impl ClassIndexTable {
    /// 取（或首次登记）一个类身份的紧凑索引。
    ///
    /// `u32::MAX` 是「未解析」保留位，因此登记到该值即停，让越界的类落进未解析桶，
    /// 而不是回绕成 0 与第一个类混计。
    fn intern(&mut self, identity: ClassIdentity, name: Option<String>) -> u32 {
        if let Some(&idx) = self.ids.get(&identity) {
            if name.is_some() && self.names.get(idx as usize).is_some_and(Option::is_none) {
                self.names[idx as usize] = name;
            }
            return idx;
        }
        let Ok(idx) = u32::try_from(self.names.len()) else {
            return u32::MAX;
        };
        self.names.push(name);
        self.ids.insert(identity, idx);
        idx
    }

    /// 只查不登记；查不到即 `u32::MAX`（该类没有 CLASS_DUMP / LOAD_CLASS 依据）。
    fn resolve(&self, identity: ClassIdentity) -> u32 {
        self.ids.get(&identity).copied().unwrap_or(u32::MAX)
    }

    /// `class_idx` → 类名；未登记或未解析为 `None`。
    #[must_use]
    pub fn name(&self, class_idx: u32) -> Option<&str> {
        self.names
            .get(class_idx as usize)
            .and_then(Option::as_deref)
    }

    /// 已登记的类档数（对账用：应 ≤ `class_dumps` + 数组类型档数 + 1）。
    #[must_use]
    pub fn len(&self) -> usize {
        self.names.len()
    }

    /// 一个类都没登记。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
}

/// `java.lang.ClassLoader` 的 HPROF 形态类名（HPROF 用 `/` 分隔包名）。
const LOADER_CLASS_NAME: &str = "java/lang/ClassLoader";

/// ClassLoader 判定的可披露统计（进 caveat，不进产品契约字段）。
///
/// `pub` 只为了 [`collect_records`] 的公开签名能成立（私有类型不得出现在公开接口上）；
/// 字段仍全部私有，对外只能整份 `Debug`/`PartialEq` 对账，不可被外部改写。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LoaderStats {
    /// 判定为 ClassLoader 子类（含自身）的类数
    loader_classes: u64,
    /// 被标成 `NodeKindCode::ClassLoaderObject` 的实例数
    loader_instances: u64,
    /// 其中**仅**靠 `CLASS_DUMP.class_loader_key` 旁证命中的实例数
    id_only_hits: u64,
    /// dump 内出现过的 loader 对象 id 数（去重）
    loader_ids: u64,
    /// 继承链在本 dump 内不完整的类数（super 非 0 但没有对应 CLASS_DUMP）
    broken_chains: u64,
}

/// ClassLoader 判定器（**D-394**）。
///
/// 本层此前**从不产出** `NodeKindCode::ClassLoaderObject`，于是
/// `hotspot::classloader_retained` 恒空、`leak::scan_h3` 恒找不到 loader，报告只能渲染成
/// 「无 ClassLoader 记录」——不是快照里没有 loader，而是这一层没认。
///
/// 两条证据，都只在有依据时成立：
/// 1. **继承链**：沿 `CLASS_DUMP.super_class_key` 上溯到 [`LOADER_CLASS_NAME`] 的类，
///    其实例标为 loader。环保护；链断（super 无对应 CLASS_DUMP）即判否，**不猜**。
/// 2. **旁证**：实例 objId 出现在某条 `CLASS_DUMP.class_loader_key` 上（0 = bootstrap，
///    不是对象，不收）。
#[derive(Debug, Default)]
struct LoaderClassifier {
    /// class_key → super_class_key（只存非 0 的）
    supers: HashMap<u64, u64>,
    /// class_key → 类名（LOAD_CLASS 权威，覆盖 CLASS_DUMP 侧的次级来源）
    names: HashMap<u64, String>,
    /// 本 dump 里出现过 CLASS_DUMP 的类
    known_classes: HashSet<u64>,
    /// 被某条 `CLASS_DUMP.class_loader_key` 指到的对象 id
    loader_object_ids: HashSet<u64>,
    /// class_key → 是否为 ClassLoader 子类（记忆化：实例热路径每条都要查）
    memo: HashMap<u64, bool>,
    stats: LoaderStats,
}

impl LoaderClassifier {
    fn observe_class_dump(&mut self, cd: &HprofClassDump) {
        self.known_classes.insert(cd.class_key);
        if cd.super_class_key != 0 {
            self.supers.insert(cd.class_key, cd.super_class_key);
        }
        if let Some(name) = cd.class_name.as_deref() {
            self.names
                .entry(cd.class_key)
                .or_insert_with(|| name.to_string());
        }
        if cd.class_loader_key != 0 {
            self.loader_object_ids.insert(cd.class_loader_key);
        }
    }

    fn observe_load_class(&mut self, lc: &HprofLoadClass) {
        if let Some(name) = lc.name.as_deref() {
            // LOAD_CLASS 是类名的唯一权威来源（JPA-03-007 §7.2），覆盖 CLASS_DUMP 侧的值
            self.names.insert(lc.class_key, name.to_string());
        }
    }

    /// 第一趟收尾：派生统计 + 把全部类预热进 `memo`（第二趟 12M 级实例只走命中路径）。
    fn finish(&mut self) {
        self.stats.loader_ids = self.loader_object_ids.len() as u64;
        self.stats.broken_chains = self
            .supers
            .values()
            .filter(|sup| !self.known_classes.contains(sup))
            .count() as u64;
        let keys: Vec<u64> = self.known_classes.iter().copied().collect();
        let mut loader_classes = 0u64;
        for key in keys {
            if self.is_loader_class(key) {
                loader_classes += 1;
            }
        }
        self.stats.loader_classes = loader_classes;
    }

    /// 沿 super 链上溯到 [`LOADER_CLASS_NAME`] 即为真。
    ///
    /// 环保护 + 链断不猜：super 指向的类在本 dump 里没有 CLASS_DUMP 时直接判否，
    /// **不得**因为「大概是 Object」而继续猜——猜错会把普通实例标成 loader，
    /// 让 H3 候选凭空多出来。
    fn is_loader_class(&mut self, key: u64) -> bool {
        if let Some(&cached) = self.memo.get(&key) {
            return cached;
        }
        let mut result = false;
        let mut seen: HashSet<u64> = HashSet::new();
        let mut cur = key;
        loop {
            if !seen.insert(cur) {
                break; // 环：按「不是」处理
            }
            if let Some(&cached) = self.memo.get(&cur) {
                result = cached;
                break;
            }
            if self
                .names
                .get(&cur)
                .is_some_and(|name| normalize_class_name(name) == LOADER_CLASS_NAME)
            {
                result = true;
                break;
            }
            match self.supers.get(&cur) {
                Some(&sup) => cur = sup,
                None => break, // 到 Object（super=0）或链断：不猜
            }
        }
        self.memo.insert(key, result);
        result
    }

    /// 实例 → 节点类别（并累计统计）。
    fn classify_instance(&mut self, object_key: u64, class_key: u64) -> NodeKindCode {
        if class_key != 0 && self.is_loader_class(class_key) {
            self.stats.loader_instances += 1;
            return NodeKindCode::ClassLoaderObject;
        }
        if self.loader_object_ids.contains(&object_key) {
            self.stats.loader_instances += 1;
            self.stats.id_only_hits += 1;
            return NodeKindCode::ClassLoaderObject;
        }
        NodeKindCode::Instance
    }
}

/// HPROF 类名用 `/` 分隔；`jcmd`/JVM 侧习惯用 `.`，两种写法都认。
fn normalize_class_name(name: &str) -> String {
    name.replace('.', "/")
}

/// 从 [`MemorySink`] 的 `ParsedRecord` 列表提取 build_compact 需要的三张元组表 + 类对照表。
///
/// 暴露给 `tests/memory_scale_baseline.rs` 做分段计时与节点/边对账（D-90 补账）。
/// **语义与调用点不变**——本函数的行为回归由本文件既有单测与 **D-394**/**D-395**
/// 的断言面钉住，可见性变更不引入任何行为差异。
/// **禁止在测试侧另写一份 ClassLoader 判定**：那正是「同一概念两处真值来源」的违例先例
/// （D-85 一族），要测就测这一份的产出。
///
/// 类索引需要**先看清全部 CLASS_DUMP 才能给实例定号**（`HEAP_DUMP_SEGMENT` 里
/// CLASS_DUMP 与 INSTANCE_DUMP 的先后顺序规范不保证），因此这里分两趟遍历同一批
/// 已落地的记录。这与 `dropped_objects` 的双遍记账（**D-385**）无关：第二趟不写
/// 索引、不扣预算、不新建对象，只读类表。
#[allow(clippy::type_complexity)]
pub fn collect_records(
    records: &[&ParsedRecord],
) -> (
    Vec<(u64, u32, NodeKindCode, u32)>,
    Vec<(u64, u64, ReferenceStrength)>,
    Vec<(u64, GcRootKind)>,
    ClassIndexTable,
    LoaderStats,
) {
    let mut objects: Vec<(u64, u32, NodeKindCode, u32)> = Vec::new();
    let mut edges: Vec<(u64, u64, ReferenceStrength)> = Vec::new();
    let mut roots: Vec<(u64, GcRootKind)> = Vec::new();
    let mut classes = ClassIndexTable::default();
    let mut loader = LoaderClassifier::default();
    // 第一趟：类身份与名字。CLASS_DUMP 与顶层 LOAD_CLASS 都是依据，后者是类名的
    // 权威来源（§7.2），前者在有对应加载记录时才带 name。
    for rec in records {
        let ParsedPayload::HeapRecord(heap) = &rec.payload else {
            continue;
        };
        match heap.detail.as_deref() {
            Some(HeapRecordDetail::ClassDump(cd)) => {
                classes.intern(ClassIdentity::Loaded(cd.class_key), cd.class_name.clone());
                loader.observe_class_dump(cd);
            }
            Some(HeapRecordDetail::LoadClass(lc)) => {
                classes.intern(ClassIdentity::Loaded(lc.class_key), lc.name.clone());
                loader.observe_load_class(lc);
            }
            _ => {}
        }
    }
    loader.finish();
    // 第二趟：对象、边、root。
    for rec in records {
        let ParsedPayload::HeapRecord(heap) = &rec.payload else {
            continue;
        };
        let Some(detail) = heap.detail.as_deref() else {
            continue;
        };
        match detail {
            HeapRecordDetail::ClassDump(cd) => {
                // CLASS_DUMP 自身也是一条对象（Class Object），shallow = 头 + instance_size。
                let shallow = (u64::from(cd.instance_size) + OBJECT_HEADER_BYTES)
                    .min(u64::from(u32::MAX)) as u32;
                let meta =
                    classes.intern(ClassIdentity::MetaClass, Some(META_CLASS_NAME.to_string()));
                objects.push((cd.class_key, shallow, NodeKindCode::ClassObject, meta));
            }
            HeapRecordDetail::InstanceDump(id) => {
                let shallow = (u64::from(id.instance_data_length) + OBJECT_HEADER_BYTES)
                    .min(u64::from(u32::MAX)) as u32;
                let class_idx = classes.resolve(ClassIdentity::Loaded(id.class_key));
                // **D-394**：loader 实例走 ClassLoaderObject，否则 classloader_retained
                // 与 H3 永远为空。
                let kind = loader.classify_instance(id.object_key, id.class_key);
                objects.push((id.object_key, shallow, kind, class_idx));
                for f in &id.field_values {
                    if let Some(dst) = f.object_key() {
                        edges.push((id.object_key, dst, ReferenceStrength::Strong));
                    }
                }
            }
            HeapRecordDetail::ObjectArray(oa) => {
                // 载荷字节数取解析层按 header 宽度算好的值：这里再乘一次 8 会把
                // 4 字节标识的 dump 整列数组算错一半。
                let payload = heap
                    .shallow_size
                    .unwrap_or_else(|| oa.element_count.saturating_mul(FALLBACK_IDENTIFIER_BYTES));
                let shallow = (payload + OBJECT_HEADER_BYTES).min(u64::from(u32::MAX)) as u32;
                let class_idx = if oa.array_class_key == 0 {
                    u32::MAX
                } else {
                    classes.resolve(ClassIdentity::Loaded(oa.array_class_key))
                };
                objects.push((oa.object_key, shallow, NodeKindCode::Array, class_idx));
                for &dst in &oa.element_keys {
                    if dst != 0 {
                        edges.push((oa.object_key, dst, ReferenceStrength::Strong));
                    }
                }
            }
            HeapRecordDetail::PrimitiveArray(pa) => {
                let payload = heap
                    .shallow_size
                    .unwrap_or_else(|| pa.element_count.saturating_mul(pa.element_size));
                let shallow = (payload + OBJECT_HEADER_BYTES).min(u64::from(u32::MAX)) as u32;
                // 基本类型数组没有 CLASS_DUMP 承载的类对象身份，按元素类型合成一档，
                // 名字用 `jcmd` 的 `int[]` 形态（模块头把「与 jcmd 对账」列为可比臂）。
                let name = format!("{}[]", pa.element_type_name);
                let class_idx =
                    classes.intern(ClassIdentity::PrimitiveArray(pa.element_type), Some(name));
                objects.push((pa.object_key, shallow, NodeKindCode::Array, class_idx));
            }
            HeapRecordDetail::GcRoot(gr) => {
                let kind = map_root_kind(&gr.kind);
                roots.push((gr.object_key, kind));
            }
            _ => {}
        }
    }
    (objects, edges, roots, classes, loader.stats)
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

/// 组装一条超级根 → 目标的最短引用路径（产品视图）。
///
/// 算法仍走 `paths::nearest_path`（应用层不重写图遍历，遵守 JPA-09-003 §5.3）；
/// 本函数只做「紧凑下标 → 人类可读标签」的还原。目标不可达时返回
/// `unreachable:true` 的空路径而不是 `None`——「不可达」本身是要披露的事实。
fn reference_path_summary(
    graph: &ObjectGraph,
    classes: &ClassIndexTable,
    target_idx: u32,
    target_obj_id: u64,
    policy: jpa_domain::memory::ReachabilityPolicy,
    excluded: &ExcludedEdges,
) -> ReferencePathSummary {
    let verdict = paths::nearest_path(graph, target_idx, policy, excluded);
    let Some(path) = verdict.path else {
        return ReferencePathSummary {
            target_obj_id,
            length: 0,
            terminated: "Unreachable".to_string(),
            unreachable: true,
            alternate_shortest: verdict.alternate_shortest,
            hops: Vec::new(),
        };
    };
    let hops = path
        .hops
        .iter()
        .map(|hop| PathHopSummary {
            from_label: node_label(graph, classes, hop.from_idx),
            to_label: node_label(graph, classes, hop.to_idx),
            strength: strength_label(hop.strength),
            root_kind: hop.root_kind.map(|kind| format!("{kind:?}")),
        })
        .collect();
    ReferencePathSummary {
        target_obj_id,
        length: path.length,
        terminated: format!("{:?}", path.terminated),
        unreachable: false,
        alternate_shortest: verdict.alternate_shortest,
        hops,
    }
}

/// 节点展示标签：超级根固定 `SUPER_ROOT`，其余 `{类名}@{objId}`；类名解析不出写 `(未解析)`。
fn node_label(graph: &ObjectGraph, classes: &ClassIndexTable, idx: u32) -> String {
    if idx == 0 {
        return "SUPER_ROOT".to_string();
    }
    let Some(node) = graph.node(idx) else {
        return format!("(缺失节点)@{idx}");
    };
    let name = classes.name(node.class_idx).unwrap_or("(未解析)");
    format!("{name}@{}", node.obj_id)
}

/// 解析问题明细的保留上限（超出即截断并以显式标记收尾，**不静默丢**）。
const MAX_ISSUE_DETAILS: usize = 200;

fn build_parse_summary(records: &[&ParsedRecord], report: &ParseReport) -> ParseSummary {
    summarize_records(
        records,
        &report.issues,
        report.counts.total(),
        report.confidence_limit.clone(),
    )
}

/// 解析阶段摘要的纯函数（把 `ParseReport` 拆开传，是为了能直接单测而不必造一份完整报告）。
///
/// **D-395**：`heap_sub_records` 必须等于八项之和。旧实现把 `LOAD_CLASS` 落进
/// `_ => {}`，真实快照上 45 787 条记录在报告里凭空消失，而 `records` 又恰好等于
/// `heap_sub_records`——读者拿五个计数加不出总数，无从判断是少了一类还是写错了。
fn summarize_records(
    records: &[&ParsedRecord],
    issues: &[ParseIssue],
    total_records: u64,
    confidence_limit: Option<String>,
) -> ParseSummary {
    let mut heap_sub_records = 0u64;
    let mut class_dumps = 0u64;
    let mut instance_dumps = 0u64;
    let mut object_arrays = 0u64;
    let mut primitive_arrays = 0u64;
    let mut gc_roots = 0u64;
    let mut load_classes = 0u64;
    let mut unmodeled_heap_records = 0u64;
    let mut other_heap_records = 0u64;
    let mut unknown_payload_records = 0u64;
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
                    Some(HeapRecordDetail::LoadClass(_)) => load_classes += 1,
                    Some(HeapRecordDetail::Unmodeled(_)) | None => unmodeled_heap_records += 1,
                    // Extension / PrimitiveArrayNoData 等：已建模但不属上面六类
                    _ => other_heap_records += 1,
                }
            }
            ParsedPayload::Unknown(_) => unknown_payload_records += 1,
            _ => {}
        }
    }
    // **D-395**：明细不能只留 `len()`——旧实现把解析层的问题全丢了，报告里「issue 2」
    // 无从知道是哪两条。超长时截断但必须显式标记。
    let mut issue_details: Vec<ParseIssueSummary> = issues
        .iter()
        .take(MAX_ISSUE_DETAILS)
        .map(issue_summary)
        .collect();
    if issues.len() > MAX_ISSUE_DETAILS {
        issue_details.push(ParseIssueSummary {
            code: "ISSUE_DETAILS_TRUNCATED".to_string(),
            severity: "WARNING".to_string(),
            message: format!(
                "解析问题共 {} 条，明细只保留前 {} 条（截断已显式标记，未静默丢弃）",
                issues.len(),
                MAX_ISSUE_DETAILS
            ),
            recoverable: true,
        });
    }
    ParseSummary {
        records: total_records,
        partial_records,
        issues: issues.len() as u64,
        issue_details,
        heap_sub_records,
        class_dumps,
        instance_dumps,
        object_arrays,
        primitive_arrays,
        gc_roots,
        load_classes,
        unmodeled_heap_records,
        other_heap_records,
        unknown_records: unmodeled_heap_records + unknown_payload_records,
        confidence_limit,
    }
}

/// 解析问题 → 产品视图（严重度用解析层的稳定标签，报告层不引解析层枚举）。
fn issue_summary(issue: &ParseIssue) -> ParseIssueSummary {
    ParseIssueSummary {
        code: issue.code.clone(),
        severity: issue.severity.label().to_string(),
        message: issue.message.clone(),
        recoverable: issue.recoverable,
    }
}

/// 退出码判定（纯函数，三档取最重）。
///
/// 旧实现只看 graph verdict 与 parse confidence_limit，**完全忽略支配树档位**（**D-397**）：
/// 真实快照上 87% 对象不可达、支配树报 `Degraded`，报告仍给 `SUCCESS`——脚本据此把结果
/// 当成「分析完整可信」，而 retained 口径实际只覆盖了约 30% 的堆。
///
/// 抽成纯函数是为了能直接单测：旧逻辑内联在 `analyze()` 里，要触发支配树降级得造一份
/// 含不可达对象的完整报告，代价高到没人写这条测试——与 **D-390**「唯一覆盖该分支的
/// 断言是永真的」同一成因。
fn decide_exit_code(
    graph_verdict: &graph::GraphBuildVerdict,
    dominator_verdict: &DominatorVerdict,
    confidence_limit: Option<&str>,
) -> ExitCode {
    if matches!(graph_verdict, graph::GraphBuildVerdict::Rejected(_)) {
        return ExitCode::GeneralFailure;
    }
    // 不变量违例时调用方**不得**使用 idom / retained：产物不可交付，不是「部分可用」。
    if matches!(dominator_verdict, DominatorVerdict::InvariantViolation(_)) {
        return ExitCode::GeneralFailure;
    }
    if !matches!(graph_verdict, graph::GraphBuildVerdict::Accepted)
        || !matches!(dominator_verdict, DominatorVerdict::Accepted)
        || confidence_limit.is_some()
    {
        return ExitCode::PartialSuccess;
    }
    ExitCode::Success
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
    use jpa_data_format::ir::HeapRecordPayload;
    use jpa_data_format::{RecordQuality, SourceReference};

    fn heap_record(detail: Option<HeapRecordDetail>) -> ParsedRecord {
        ParsedRecord::new(
            "rec",
            SourceReference::native("src", "hprof", "1.0.0"),
            "HEAP",
            ParsedPayload::HeapRecord(HeapRecordPayload {
                detail: detail.map(Box::new),
                ..Default::default()
            }),
            RecordQuality::verified(),
        )
    }

    fn load_class(class_key: u64, name: &str) -> HprofLoadClass {
        HprofLoadClass {
            class_key,
            class_serial: 1,
            stack_serial: 0,
            name_string_key: 0,
            name: Some(name.to_string()),
            source_record_offset: 0,
        }
    }

    #[test]
    fn loader_classifier_follows_super_chain_and_never_guesses() {
        let mut c = LoaderClassifier::default();
        c.observe_load_class(&load_class(1, "java/lang/ClassLoader"));
        c.observe_class_dump(&HprofClassDump {
            class_key: 1,
            ..Default::default()
        });
        // 2 继承 1 → 也是 loader
        c.observe_class_dump(&HprofClassDump {
            class_key: 2,
            super_class_key: 1,
            ..Default::default()
        });
        // 3 直承 Object（super = 0）
        c.observe_class_dump(&HprofClassDump {
            class_key: 3,
            ..Default::default()
        });
        // 4 的 super 指向 99，而 dump 里没有 99 的 CLASS_DUMP → 链断，不猜
        c.observe_class_dump(&HprofClassDump {
            class_key: 4,
            super_class_key: 99,
            ..Default::default()
        });
        // 6 声明自己的 loader 是对象 5（旁证）
        c.observe_class_dump(&HprofClassDump {
            class_key: 6,
            class_loader_key: 5,
            ..Default::default()
        });
        c.finish();

        assert!(c.is_loader_class(1));
        assert!(c.is_loader_class(2), "子类必须跟着父类判定");
        assert!(!c.is_loader_class(3));
        assert!(!c.is_loader_class(4), "链断不得猜成 loader");
        assert_eq!(c.stats.loader_classes, 2);
        assert_eq!(c.stats.broken_chains, 1);
        assert_eq!(c.stats.loader_ids, 1);

        assert_eq!(c.classify_instance(100, 2), NodeKindCode::ClassLoaderObject);
        assert_eq!(c.classify_instance(101, 3), NodeKindCode::Instance);
        // 仅靠 class_loader_key 旁证命中
        assert_eq!(c.classify_instance(5, 3), NodeKindCode::ClassLoaderObject);
        assert_eq!(c.stats.id_only_hits, 1);
        assert_eq!(c.stats.loader_instances, 2);
    }

    #[test]
    fn loader_classifier_accepts_dotted_class_names() {
        let mut c = LoaderClassifier::default();
        c.observe_load_class(&load_class(7, "java.lang.ClassLoader"));
        c.finish();
        assert!(c.is_loader_class(7), "JVM 习惯的 `.` 写法同样要认");
    }

    #[test]
    fn parse_summary_decomposition_adds_up_and_keeps_issue_details() {
        let records = [
            heap_record(Some(HeapRecordDetail::LoadClass(load_class(
                1,
                "java/lang/String",
            )))),
            heap_record(Some(HeapRecordDetail::ClassDump(HprofClassDump::default()))),
            // detail 缺失 = 未建模
            heap_record(None),
            heap_record(Some(HeapRecordDetail::PrimitiveArrayNoData {
                element_count: 8,
                element_type: 4,
            })),
        ];
        let refs: Vec<&ParsedRecord> = records.iter().collect();
        let issues = vec![ParseIssue::warning("INDEX_BUDGET_FORECAST", "索引预算预警")];
        let summary = summarize_records(&refs, &issues, 4, None);

        assert_eq!(summary.heap_sub_records, 4);
        assert_eq!(summary.load_classes, 1, "LOAD_CLASS 不得再被通配分支吞掉");
        assert_eq!(summary.class_dumps, 1);
        assert_eq!(summary.unmodeled_heap_records, 1);
        assert_eq!(summary.other_heap_records, 1);
        assert_eq!(
            summary.class_dumps
                + summary.instance_dumps
                + summary.object_arrays
                + summary.primitive_arrays
                + summary.gc_roots
                + summary.load_classes
                + summary.unmodeled_heap_records
                + summary.other_heap_records,
            summary.heap_sub_records,
            "八项之和必须等于 heap 子记录总数"
        );
        assert_eq!(summary.unknown_records, 1);
        // 明细不能只留 len()
        assert_eq!(summary.issues, 1);
        assert_eq!(summary.issue_details.len(), 1);
        assert_eq!(summary.issue_details[0].code, "INDEX_BUDGET_FORECAST");
        assert_eq!(summary.issue_details[0].severity, "WARNING");
        assert!(summary.issue_details[0].recoverable);
    }

    /// 三档 verdict 取最重（**D-397** 回归钉）。
    #[test]
    fn decide_exit_code_takes_the_heaviest_of_three_verdicts() {
        use graph::GraphBuildVerdict;
        assert_eq!(
            decide_exit_code(
                &GraphBuildVerdict::Accepted,
                &DominatorVerdict::Accepted,
                None
            ),
            ExitCode::Success
        );
        // 支配树降级（不可达 / 悬空）必须落 PARTIAL，不能再报 SUCCESS
        assert_eq!(
            decide_exit_code(
                &GraphBuildVerdict::Accepted,
                &DominatorVerdict::Degraded("17 858 184 个对象不可达".into()),
                None
            ),
            ExitCode::PartialSuccess
        );
        assert_eq!(
            decide_exit_code(
                &GraphBuildVerdict::Accepted,
                &DominatorVerdict::InvariantViolation("INV-5 违例".into()),
                None
            ),
            ExitCode::GeneralFailure
        );
        assert_eq!(
            decide_exit_code(
                &GraphBuildVerdict::Accepted,
                &DominatorVerdict::Accepted,
                Some("索引预算耗尽")
            ),
            ExitCode::PartialSuccess
        );
        assert_eq!(
            decide_exit_code(
                &GraphBuildVerdict::Rejected("预算预检拒绝".into()),
                &DominatorVerdict::Accepted,
                None
            ),
            ExitCode::GeneralFailure
        );
    }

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
