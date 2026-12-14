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
//! 2. **单份快照不断言增长**：HPROF 是堆快照的静态视图，「这个类在涨」只能由
//!    **两份**快照的同类对齐得出。**M3** 落的就是这一条：`--baseline <file>` 给出后
//!    本层多跑一份，把两侧事实交给 [`jpa_analysis_memory::timeline`] 做 hash join。
//!    跨 dump 的对象身份比较仍属 JPA-02-004 §3.2 / §5.5 的快照上下文语义，域内已
//!    否决「objId 相同即同物」，因此配对键只用类名与引用路径形状（见该模块头）；
//!    本轮仍不做 snapshot-aware 的 `ObjectIdentity` 落库（计划 R9 裁定）。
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
//!
//! **M4 的一个有意例外**：`singleton::SingletonObservation` 直接进产品契约。
//! 它不是中间产物——类名 / 实例数 / 规则上限 / 依据 / 规则来源都可原样
//! 给人读，没有 `idx`、没有节点类别枚举、不参与任何判定；而它的规则表
//! （`KNOWN_SINGLETON_CLASSES`）与观察体必须同源，否则新增一条规则要改两处。
//! 这张例外在此登记而不是只写在代码注释里，是因为它跟上面那条纪律方向相反。
//!
//! **M4 的跨项目扩展**：观察体的 `class_name` 已从 `&'static str` 变成 `Cow`（调用方
//! 规则的名字是自有字符串），但 `rationale` 仍是 `&'static str`——规则表与观察体
//! 依旧同源，因为**依据文案只能来自本仓库**：`extra_singleton_rules` 只带
//! 类名与上限，parser 在 [`parse_singleton_rules`] 一处，入口层不得各写一份。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use jpa_analysis_memory::dominator::{self, DominatorTree, DominatorVerdict};
use jpa_analysis_memory::graph::{self, NodeKindCode, ObjectGraph};
use jpa_analysis_memory::hotspot;
use jpa_analysis_memory::leak::{self, LeakThresholds};
use jpa_analysis_memory::paths::{self, ExcludedEdges};
use jpa_analysis_memory::singleton::{self, UserSingletonRule};
use jpa_analysis_memory::timeline::{
    self, CandidateSample, HistogramSample, MemorySnapshot, ReachabilitySample,
};
use jpa_data_format::ir::{HeapRecordDetail, HeapRecordPayload, HprofClassDump, HprofLoadClass};
use jpa_data_format::{
    ParseIssue, ParseMetadata, ParseOptions, ParseReport, ParseSink, ParsedBatch, ParsedPayload,
    ParsedRecord, Parser, ParserInput, SinkError,
};
use jpa_domain::memory::{GcRootKind, ReferenceStrength};
use jpa_domain::profile::ComparabilityVerdict;
use jpa_kernel::{ExitCode, JpaError};
// C10 / D-338：报告 DTO 已迁出为 `jpa-report`（本层只做取数与组装），
// 这里保留既有路径以免入口与测试的 import 被动漂移。
pub use jpa_report::model::memory::{
    BigCollectionSummary, BigObjectSummary, ClassHistogramSummary, ClassLoaderRetainedSummary,
    CrossDumpSection, DominatorSummary, GraphSummary, LeakCandidateSummary, MemoryAnalysisReport,
    ParseIssueSummary, ParseSummary, PathHopSummary, ReferencePathSummary,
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
    /// 基线快照（**M3**）：给出后本报告的 `cross_dump` 段产出。
    ///
    /// 成本 = **两次完整分析**（两份都要重解析 + 重建图 + 重建支配树），本轮没有
    /// 持久化边表（计划 R9 裁定），不把它做成免费按钮：`--top`/`--policy`/
    /// `--memory-limit` 两个旋钮同时作用于两侧，不接受分开调。
    pub baseline_file: Option<PathBuf>,
    /// 调用方补充的单例类规则（**M4**）：已解析形态，由 [`parse_singleton_rules`]
    /// 产出（配置文件层 + CLI 层已合并）。
    ///
    /// 它是咨询段的输入而不是判据：这些规则只能多列观察行，永远不得影响
    /// `leak_candidates`（[`jpa_analysis_memory::singleton`] 模块头第 1 条）。
    /// 缺省空 = 只对照内置表，与 M4 首轮行为逐字相同。
    pub extra_singleton_rules: Vec<UserSingletonRule>,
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
            baseline_file: None,
            extra_singleton_rules: Vec::new(),
        }
    }
}

/// 把两层**文本**规则解析并合并成已解析形态（入口层唯一的解析出口）。
///
/// 优先级升序：配置文件层在前，CLI 层在后（同名时 CLI 覆盖配置文件）。
/// 任一条文本不合法 ⇒ [`JpaError::invalid_input`]，错误里带上它来自哪个入口——
/// 「`--extra-singleton-rule` 写错了」与「`jpa.config.json` 里那条写错了」的修法不同。
/// 语法本体在 `singleton::parse_rule`，本层只负责包装错误归属。
pub fn parse_singleton_rules(
    config_layer: &[String],
    cli_layer: &[String],
    operation: &str,
) -> Result<Vec<UserSingletonRule>, JpaError> {
    let mut parsed: Vec<Vec<UserSingletonRule>> = Vec::with_capacity(2);
    for (origin, texts) in [
        ("配置文件 `analysis.singleton_rules`", config_layer),
        ("--extra-singleton-rule", cli_layer),
    ] {
        let mut layer = Vec::with_capacity(texts.len());
        for text in texts {
            let rule = singleton::parse_rule(text).map_err(|why| {
                JpaError::invalid_input(format!("{origin} 的规则 `{text}` 不被接受：{why}"))
                    .with_operation(operation.to_string())
            })?;
            layer.push(rule);
        }
        parsed.push(layer);
    }
    let slices: Vec<&[UserSingletonRule]> = parsed.iter().map(Vec::as_slice).collect();
    Ok(singleton::merge_rules(&slices))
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

    /// 端到端分析：单份走一条流水线，给了 `--baseline` 则两份都跑再折差分。
    pub fn analyze(
        &self,
        options: &MemoryAnalyzeOptions,
    ) -> Result<MemoryAnalysisReport, JpaError> {
        let operation = "memory.analyze";
        let Some(baseline_path) = options.baseline_file.clone() else {
            return Ok(self
                .analyze_snapshot(&options.file, options, operation)?
                .report);
        };
        if same_file(&baseline_path, &options.file) {
            return Err(JpaError::invalid_input(format!(
                "--baseline 与 --file 指向同一份文件（{}）：自比的差值恒为 0，\
                 会被读成「没有增长」。只看单份快照请去掉 --baseline。",
                baseline_path.display()
            ))
            .with_operation(operation.to_string()));
        }
        // 基线侧先跑：两侧用**完全相同**的 policy / top / 预算（不接受分开调），
        // 否则差值里混着口径差，读者无法区分「堆变了」与「分析方式变了」。
        let baseline = self.analyze_snapshot(&baseline_path, options, "memory.analyze.baseline")?;
        let current = self.analyze_snapshot(&options.file, options, operation)?;
        let SnapshotOutcome {
            report: mut current_report,
            histogram: current_histogram,
            candidates: current_candidates,
            captured_at_ms: current_captured_at_ms,
        } = current;

        let baseline_label = baseline.report.file.clone();
        let current_label = current_report.file.clone();
        let baseline_snapshot = MemorySnapshot {
            label: baseline_label.clone(),
            captured_at_ms: baseline.captured_at_ms,
            histogram: histogram_samples(&baseline.histogram),
            candidates: candidate_samples(&baseline.candidates),
            reachability: Some(ReachabilitySample {
                label: &baseline_label,
                total_nodes: u64::from(baseline.report.graph.node_count),
                unreachable_nodes: baseline.report.dominator.unreachable_nodes,
                reachable_bytes: baseline.report.dominator.super_root_retained,
            }),
            comparability: ComparabilityVerdict::ComparableWithWarning,
        };
        let current_snapshot = MemorySnapshot {
            label: current_label.clone(),
            captured_at_ms: current_captured_at_ms,
            histogram: histogram_samples(&current_histogram),
            candidates: candidate_samples(&current_candidates),
            reachability: Some(ReachabilitySample {
                label: &current_label,
                total_nodes: u64::from(current_report.graph.node_count),
                unreachable_nodes: current_report.dominator.unreachable_nodes,
                reachable_bytes: current_report.dominator.super_root_retained,
            }),
            comparability: ComparabilityVerdict::ComparableWithWarning,
        };
        let diff = timeline::diff_snapshots(&baseline_snapshot, &current_snapshot);
        let reachability = timeline::reachability_trend(&[
            baseline_snapshot.reachability.unwrap(),
            current_snapshot.reachability.unwrap(),
        ]);
        let trends = timeline::trends_across(&[
            candidate_keys(&baseline.candidates),
            candidate_keys(&current_candidates),
        ]);

        current_report.cross_dump = Some(CrossDumpSection::new(&diff, Some(&reachability)));
        // 回填候选走势（leak.rs L226 的自然语言反证契约落到代码的那一步）。
        // 键口径复用 [`timeline::match_key_of`]，与 `index_candidates` 同一条归一规则。
        let mut disproof_hits = 0usize;
        for (summary, (key, _)) in current_report
            .leak_candidates
            .iter_mut()
            .zip(candidate_keys(&current_candidates))
        {
            let trend = trends.get(&key).copied();
            summary.cross_dump_trend = trend.map(|item| item.label());
            if trend.is_some_and(|item| item.is_h1_disproof()) {
                disproof_hits += 1;
                summary.disproof.push_str(
                    "本次跨 dump 观测：同一匹配键的 retained 逐份下降，已命中本条反证条件。",
                );
            }
        }
        current_report.caveats.push(format!(
            "--baseline = {}：本报告的 `cross_dump` 段来自**两次完整分析**（解析、建图、\
             支配树、候选各跑一遍），两侧同用本次的 --policy / --top / --memory-limit；\
             HPROF 文件头不含 pid 与 JDK 版本，两份 dump 是否同一 JVM 实例**未经验证**，\
             因此可比性档只给 COMPARABLE_WITH_WARNING。",
            baseline_path.display()
        ));
        if disproof_hits > 0 {
            current_report.caveats.push(format!(
                "有 {disproof_hits} 条候选的匹配键在两份快照里 retained 逐份下降，已在其\
                 「反证」行追加说明；命中反证不等于候选被推翻，仍须回读类名与引用路径签名复核。"
            ));
        }
        Ok(current_report)
    }

    /// 一份 HPROF 的完整流水线（`analyze` 的两侧共用，口径不可能分叉）。
    fn analyze_snapshot(
        &self,
        file: &Path,
        options: &MemoryAnalyzeOptions,
        operation: &str,
    ) -> Result<SnapshotOutcome, JpaError> {
        // 1) 读文件。
        let bytes = fs::read(file).map_err(|error| {
            JpaError::invalid_input(format!("无法读取 {}: {error}", file.display()))
                .with_operation(operation.to_string())
        })?;
        // L1 / M3：采集时刻只在 `detect` 的产物上（`ParseReport` 不携带 header 时间），
        // 而 `bytes` 下一步就被 `ParserInput::memory` 移走，所以只能在这里读。
        // 读不出来就是 `None`，**不拿 mtime 顶替**——现场那 4 份是拷出来的。
        let parser = jpa_data_format::hprof::HprofParser::new();
        let captured_at_ms = parser
            .detect(&mut Cursor::new(bytes.as_slice()))
            .ok()
            .and_then(|detection| detection.source_timestamp_ms);
        // P1（现场痛点：1086 MiB 档峰值 ~9 GB）第一步就是**不要复制整份输入**。
        // `ParserInput::memory` 收 `impl Into<Bytes>`，`Bytes::from(Vec<u8>)` 接管
        // 现有分配（零拷贝）；旧代码在这里 `bytes.clone()`，等于把整个堆转储再存一份
        // 只为了后面 caveat 还能报字节数——长度提前取出来，克隆就没了。
        let input_bytes = bytes.len();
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
        // P1 第二步：流式投影 + 增量喂图。建图入口先定：`GraphSink` 内部持有
        // `graph::Builder`，而构造它就要 `policy`，所以策略不能再等到第 3 步。
        // `MemorySink` 会把**整份记录**驻留（几千万条 `INSTANCE_DUMP` 连字段值数组一起），
        // 本 sink 在每批到达时就完成投影并把紧凑行成 chunk 交给 `Builder::push_chunk`
        // （计划 L314），批完即弃（详见 [`GraphSink`]）。
        let policy = options
            .policy
            .unwrap_or(jpa_domain::memory::ReachabilityPolicy::StrongOnly);
        let mut sink = GraphSink::new(policy);
        let parse_report: ParseReport = parser
            .parse(ParserInput::memory(bytes), parse_options, &mut sink)
            .map_err(|error| {
                JpaError::corrupted_data(format!("{error}")).with_operation(operation.to_string())
            })?;
        // 3) 建图：收尾的第二趟也不落全量对象表，直接回到成品图。
        let (graph, classes, loader_stats, ref_stats, tally) = sink.into_graph();
        // 解析摘要提前算：口径 caveat 要拿它对账，不能等组装报告时再算一遍。
        let parse_summary = build_parse_summary(
            tally,
            &parse_report.issues,
            parse_report.counts.total(),
            parse_report.confidence_limit.clone(),
        );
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
        // M3：差分用的直方图吃**宽窗口**。报告仍按 `--top` 截断（单次快照的 JSON
        // 逐字节不变），但配对事实必须撑到 `HISTOGRAM_TOP_N`——否则「某一侧被
        // Top-N 截掉」会被 `diff_histogram` 读成 `CURRENT_ONLY`，那是截断副产品不是新增档。
        //
        // **M4**：这里改成只算**一趟全量桶**再切片，而不是调 `top_classes`：
        // 单例规则的扫描面必须是全量桶——`ObjectMapper × 32` 这种「个数刺眼但
        // retained 排不进前 100」的档，只扫窗口等于规则永不命中。切片结果与
        // `top_classes(_, n)` 逐项相等（`class_histogram` 已按契约键排好序，
        // 等价性由 `top_classes_matches_full_sort_when_n_ge_len` 钉住），
        // 而 `top_classes` 内部本来就把全量桶连同一张 HashMap 一起建出来。
        let histogram_all = hotspot::class_histogram(&graph, &dom);
        let window = top.max(timeline::HISTOGRAM_TOP_N).min(histogram_all.len());
        let histogram_wide = &histogram_all[..window];
        // 咨询性对照（M4）：不进 leak 判定，只列事实。名字解析仍走应用层的类表。
        // 内置表与调用方补充规则共用这一趟桶扫描（`singleton_sweep` 模块头第 1 条：
        // 补规则不得多走一次遍历）。
        let sweep = singleton::singleton_sweep(
            &histogram_all,
            |idx| classes.name(idx),
            &options.extra_singleton_rules,
        );
        let singleton_observations = sweep.observations;
        let histogram: Vec<ClassFact> = histogram_wide
            .iter()
            .map(|e| ClassFact {
                name: classes
                    .name(e.class_idx)
                    .unwrap_or("(类名未解析)")
                    .to_string(),
                instance_count: e.instance_count,
                shallow_bytes: e.shallow_sum,
                // 可对账的那列（D-384）：跨快照比 `retained_sum` 就是比一个不守恒的量。
                retained_bytes: e.retained_by_idom,
            })
            .collect();
        let top_classes: Vec<ClassHistogramSummary> = histogram_wide
            .iter()
            .take(top)
            .map(|e| ClassHistogramSummary::with_name(e, classes.name(e.class_idx)))
            .collect();
        // **浅堆榜（小对象风暴出口）**：同一批**全量桶**换一根排序键，只重排切片、
        // 不再走一遍节点遍历。`top_classes` 的契约键是 `retained_sum`，它把
        // `Integer` / `int[]` 这类「个数刺眼、单个很小」的档永远排除在榜外，
        // 而那些档恰恰是浅堆的第一名。
        let top_classes_by_shallow: Vec<ClassHistogramSummary> =
            hotspot::top_by_shallow(&histogram_all, top)
                .into_iter()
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
                .map(|c| {
                    ClassLoaderRetainedSummary::with_name(&c, classes.name(c.loader_class_idx))
                })
                .collect();
        // 6) 泄漏候选。
        let raw_candidates = leak::scan(&graph, &dom, &options.thresholds);
        let mut leak_candidates: Vec<LeakCandidateSummary> =
            Vec::with_capacity(raw_candidates.len());
        let mut candidates: Vec<CandidateFacts> = Vec::with_capacity(raw_candidates.len());
        for c in &raw_candidates {
            let path =
                reference_path_summary(&graph, &classes, c.node_idx, c.obj_id, policy, &excluded);
            // 匹配键用的类名与路径形状**从已算好的引用路径里折**：`nearest_path` 已经
            // 走过一遍图，为 M3 再 BFS 一次是把「两次完整分析」的口号成三次。
            let root_path_classes: Vec<String> = path
                .hops
                .iter()
                .map(|hop| hop_class_name(&hop.to_label).to_string())
                .collect();
            candidates.push(CandidateFacts {
                heuristic: format!("{:?}", c.heuristic),
                class_name: graph
                    .node(c.node_idx)
                    .and_then(|node| classes.name(node.class_idx))
                    .map(str::to_string),
                root_path_classes,
                retained_bytes: c.retained_bytes,
                instance_count: c.instance_count,
            });
            leak_candidates.push(LeakCandidateSummary::with_path(c, path));
        }
        let strength_counts: BTreeMap<String, u64> = leak::strength_snapshot(&graph)
            .into_iter()
            .map(|(s, c)| (strength_label(s), c))
            .collect();
        // 7) 口径 caveat。
        let mut caveats = vec![
            format!(
                "输入 = {}（{} 字节）；identifier_size 由文件头决定（JPA-03-007 §3.3），本层不假定 4/8",
                file.display(),
                input_bytes,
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
        // 覆盖面必须随报告走：`retained_by_idom` 是对可达堆的划分（每节点只计一次），
        // 因此「榜内合计 + 榜外余额 = 可达堆」可加回。不写这一句，Top-N 截断与
        // 「全堆就这样」在读者眼里同形。
        {
            let listed: u64 = top_classes.iter().map(|e| e.retained_by_idom).sum();
            let total = dominator_summary.super_root_retained;
            let permille = listed
                .saturating_mul(1000)
                .checked_div(total)
                .map_or(0, |value| value.min(1000));
            caveats.push(format!(
                "类直方图覆盖面：`top_classes` 的 {} 档按 by-idom 合计 {} B，占可达堆 {} B 的 {}.{}%，\
                 窗口外仍有约 {} B（全量桶共 {} 档）未列出——榜上缺档不等于该类没问题；\
                 `top_classes_by_shallow` 是同一批桶按 shallow 重排的第二榜，专门给\
                 「个数刺眼、单个很小」的小对象风暴用",
                top_classes.len(),
                listed,
                total,
                permille / 10,
                permille % 10,
                total.saturating_sub(listed),
                histogram_all.len(),
            ));
        }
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
        // 引用强度接线：`referent` 不再一律当强引用。降级一旦发生，可达堆就与接线前
        // 不同，不说明的话「不可达节点变多」会被读成「堆变大」；而判不了的那部分
        // 必须一起出，否则「本表 WEAK=0」在缺 CLASS_DUMP 的堆上与「这个应用真没用
        // 弱引用」同形（与空表/0 值三态同一条纪律）。
        caveats.push(if ref_stats.is_silent() {
            "引用强度：本轮未遇见任何名为 `referent` 的对象字段边（样本里没有 `java.lang.ref`\
             子类的实例，或它们所在的类没有 CLASS_DUMP/LOAD_CLASS 依据）；因此下面的引用强度\
             分布全部是 Strong，不代表已逐字段判过".to_string()
        } else {
            format!(
                "引用强度：HPROF 只给字段名不给强度，故沿 CLASS_DUMP 的 super 链识别 `java/lang/ref/`\
                 的 Soft/Weak/Phantom 三档基类（含子类），其实例上名为 `referent` 的字段边按该强度计入\
                 可达性：本轮降级 {} 条。`Finalizer` 的 referent 在终结队列处理完之前按 JVM 语义仍是\
                 强可达，保留 Strong {} 条；继承链不完整/无类名而判不了 {} 条、超出延后驻留上限当场按\
                 Strong 落边 {} 条——后两档都保守留 Strong，所以本轮的可达堆是一个**上界**。\
                 另注意 SoftReference 只在内存压力下被回收，弱可达不等于立即可回收",
                ref_stats.downgraded,
                ref_stats.finalizer_kept_strong,
                ref_stats.unresolved,
                ref_stats.over_budget,
            )
        });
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
        // **M4 跨项目化**：覆盖面必须随报告走。没有这一句，「本表里没有这个类」与
        // 「这个类的实例数正常」在读者眼里同形，而换一套技术栈时整段沉默恰恰是最
        // 容易被当成干净读数的状态。无条件产出，不看本轮有没有命中。
        let builtin_names: Vec<&str> = singleton::KNOWN_SINGLETON_CLASSES
            .iter()
            .map(|&(name, _, _)| name)
            .collect();
        caveats.push(format!(
            "单例观察口径：本轮对照内置 {} 条（{}）+ 调用方补充 {} 条；表外的类一律沉默，\
             未列出不等于实例数正常。内置表按现场技术栈写死，换项目请补\
             `--extra-singleton-rule` 或配置 `analysis.singleton_rules`",
            builtin_names.len(),
            builtin_names.join(", "),
            options.extra_singleton_rules.len(),
        ));
        // 同名冲突要点名：静默按内置执行等于把用户输入当成不存在，用户无从知道
        // 自己那条规则为什么没改变读数。
        if !sweep.ignored_conflicts.is_empty() {
            caveats.push(format!(
                "被忽略的补充规则：{} 与内置表同名且未加 `!`，本轮仍按内置上限执行——\
                 要改写内置口径请写成 `!类名=上限`",
                sweep.ignored_conflicts.join(", ")
            ));
        }
        // 死规则要点名：它与「内置表没这个类」长得一样，不区分就永远查不出笔误。
        if !sweep.dead_rules.is_empty() {
            caveats.push(format!(
                "本轮未命中的补充规则：{} 在本快照直方图里没有任何一档（写的是接口名、\
                 包名与实际类名不一致、或该框架未加载），故不产出观察",
                sweep.dead_rules.join(", ")
            ));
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
        // M4 同一条红线复用：单例观察的 `rationale` 来自静态规则表，写错一次就
        // 随每个报告走——所以它在**运行时**也要过一遍自检，而不只靠规则表旁边的单测。
        for o in &singleton_observations {
            if leak::contains_forbidden_word(o.rationale) {
                return Err(JpaError::invalid_input(format!(
                    "单例观察依据越过红线（咨询性列表不得带判定语气）：{}",
                    o.rationale
                ))
                .with_operation(operation.to_string()));
            }
        }
        // 9) 退出码：graph verdict / 支配树 verdict / parse confidence_limit 三者取最重档。
        //    此前只看前两者里的 graph 一项，于是「87% 对象不可达」的真实快照仍报 SUCCESS。
        let exit_code = decide_exit_code(
            graph.verdict(),
            dom.verdict(),
            parse_report.confidence_limit.as_deref(),
        );
        Ok(SnapshotOutcome {
            report: MemoryAnalysisReport {
                file: file.display().to_string(),
                dataset_id: None,
                header_timestamp_ms: captured_at_ms,
                parse: parse_summary,
                graph: graph_summary,
                dominator: dominator_summary,
                top_classes,
                top_classes_by_shallow,
                big_objects,
                big_collections,
                classloader_retained,
                leak_candidates,
                singleton_observations,
                // 回显**合并后**的生效规则（`!` 原样带上）：与 `extra_pool_prefixes` 同口径，
                // 便于按报告复现咨询段。被同名冲突丢弃的那些由上面的 caveat 单独点名。
                singleton_rules_extra: options
                    .extra_singleton_rules
                    .iter()
                    .map(UserSingletonRule::as_text)
                    .collect(),
                cross_dump: None,
                strength_counts,
                caveats,
                exit_code,
            },
            histogram,
            candidates,
            captured_at_ms,
        })
    }
}

/// 一份快照跑完整流水线后的全部产物：产品报告 + 跨 dump 配对要用的事实。
///
/// 事实字段全是**自有所有权的字符串**而不是 `&str`：`MemorySnapshot<'a>` 只借到
/// 本结构返回前的那段生命周期，而配对发生在 `analyze` 里两份都跑完之后。
struct SnapshotOutcome {
    /// 单份快照的产品报告（`cross_dump` 此时必为 `None`）
    report: MemoryAnalysisReport,
    /// 类直方图事实（宽窗口，不受 `--top` 截断）
    histogram: Vec<ClassFact>,
    /// 泄漏候选事实（与 `report.leak_candidates` 逐项同序）
    candidates: Vec<CandidateFacts>,
    /// HPROF 文件头的采集时刻（epoch 毫秒）；文件没写为 `None`
    captured_at_ms: Option<u64>,
}

/// 一档类的跨 dump 事实。
struct ClassFact {
    name: String,
    instance_count: u64,
    shallow_bytes: u64,
    retained_bytes: u64,
}

/// 一条候选的跨 dump 事实（字段逐字对齐 [`CandidateSample`]，但全部自有所有权）。
struct CandidateFacts {
    heuristic: String,
    class_name: Option<String>,
    root_path_classes: Vec<String>,
    retained_bytes: u64,
    instance_count: u64,
}

/// 折成算法层的直方图取样。
fn histogram_samples(facts: &[ClassFact]) -> Vec<HistogramSample<'_>> {
    facts
        .iter()
        .map(|fact| HistogramSample {
            class_name: &fact.name,
            instance_count: fact.instance_count,
            shallow_bytes: fact.shallow_bytes,
            retained_bytes: fact.retained_bytes,
        })
        .collect()
}

/// 折成算法层的候选取样。
fn candidate_samples(facts: &[CandidateFacts]) -> Vec<CandidateSample<'_>> {
    facts
        .iter()
        .map(|fact| CandidateSample {
            heuristic: &fact.heuristic,
            class_name: fact.class_name.as_deref(),
            root_path_classes: fact.root_path_classes.iter().map(String::as_str).collect(),
            retained_bytes: fact.retained_bytes,
            instance_count: fact.instance_count,
        })
        .collect()
}

/// 候选的「匹配键 → retained」序列（[`timeline::trends_across`] 的入参形态）。
///
/// 键口径由 `timeline::match_key_of` 单点给出，本层不自己拼结构体。
fn candidate_keys(facts: &[CandidateFacts]) -> Vec<(timeline::CandidateMatchKey, u64)> {
    candidate_samples(facts)
        .iter()
        .map(|sample| (timeline::match_key_of(sample), sample.retained_bytes))
        .collect()
}

/// `{类名}@{objId}` → 类名（`SUPER_ROOT` 无 `@`，原样返回）。
///
/// `pub(crate)` 的唯一理由：[`crate::timeline_service`] 从已落盘 JSON 的
/// `path.hops[].to_label` 重建同一份类名序列时，**必须**用同一个剥尾函数，
/// 否则两边算出的 `root_path_signature_hash` 对不上，跨 dump 的候选配对就散了。
pub(crate) fn hop_class_name(label: &str) -> &str {
    label.rsplit_once('@').map_or(label, |(name, _)| name)
}

/// 两条路径是否指向同一份文件。
///
/// 先比 canonicalize（能看穿 `./x.hprof` 与 `x.hprof`），解不了再比字面值——
/// 自比的差值恒为 0，它会被读成「没有增长」，比报错更容易误事。
fn same_file(left: &Path, right: &Path) -> bool {
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(a), Ok(b)) => a == b,
        _ => left == right,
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

/// `java.lang.ref` 的三种弱形态基类 → 引用强度（JPA-04-004 §5.3）。
///
/// 命中的类（含其子类）上名为 [`REFERENT_FIELD`] 的字段边按此定档，于是
/// `WeakHashMap$Entry`（extends `WeakReference`）与 `jdk.internal.ref.Cleaner`
/// （extends `PhantomReference`）都自动落位，不需要逐类写死名单。
const REFERENCE_STRENGTH_BASES: [(&str, ReferenceStrength); 3] = [
    ("java/lang/ref/SoftReference", ReferenceStrength::Soft),
    ("java/lang/ref/WeakReference", ReferenceStrength::Weak),
    ("java/lang/ref/PhantomReference", ReferenceStrength::Phantom),
];

/// `Reference` 携带被引用对象的字段名（HPROF 里的字段名就是源码字段名）。
const REFERENT_FIELD: &str = "referent";

/// 名字命中即**保留 Strong** 的 `Reference` 子类。
///
/// `Finalizer` 的 referent 在终结队列处理完之前按 JVM 语义仍是**强可达**的
/// （§5.3 只把 Soft/Weak/Phantom 列为弱形态）。判成 Phantom 会把「还能被
/// finalize 的对象」直接算进垃圾，那是比误报更强的错。此处只保留 Strong
/// 并计数披露，不假装它是弱引用。
const FINALIZER_CLASS_NAME: &str = "java/lang/ref/Finalizer";

/// 延后判定的 referent 边驻留上限。`GraphInputs::ref_edges` 每条 24 B，
/// 本上限即 ~48 MiB 峰值——referent 持有类在真实 dump 里通常只有几万到几十万
/// 条边，触顶说明这是一份把 `WeakHashMap` 当主存储用的堆，此时**当场按
/// Strong 落边并记账**（退回接线前的行为），而不是让建图输入无限驻留。
const REF_EDGE_BUDGET: usize = 2_000_000;

/// 一个 referent 持有类的 super 链判定结果。
#[derive(Debug, Clone, Copy)]
enum RefVerdict {
    /// 链上命中 [`REFERENCE_STRENGTH_BASES`] 之一
    Reference(ReferenceStrength),
    /// 链上命中 [`FINALIZER_CLASS_NAME`]：语义上仍强可达，保留 Strong
    Finalizer,
    /// 链完整走到根（super=0 且沿途都没命中）：确定是强引用
    Strong,
    /// 链断（super 无对应 CLASS_DUMP）、类名缺失或成环：**判不了**
    Unknown,
}

/// referent 边的强度判定账面（进 caveat，不进产品契约字段）。
///
/// 与 [`LoaderStats`] 同一条纪律：`pub` 只为了让出口签名成立，字段全部私有，
/// 对外只能整份对账。分项计数不在这里重复——成品图的
/// `ObjectGraph::strength_counts` 已经有逐强度的边数，本层只补「为什么没判成」。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReferenceEdgeStats {
    /// 判为 SOFT/WEAK/PHANTOM 而**降级**的 referent 边数
    downgraded: u64,
    /// 持有类是 `Finalizer` 系、按 JVM 语义保留 Strong 的 referent 边数
    finalizer_kept_strong: u64,
    /// 链断/无类名/成环而未能判定、保守留 Strong 的 referent 边数
    unresolved: u64,
    /// 超过 [`REF_EDGE_BUDGET`] 后当场按 Strong 落边、未参与延后判定的 referent 边数
    over_budget: u64,
}

impl ReferenceEdgeStats {
    /// 一条 referent 边都没遇见（样本里没有 `java.lang.ref` 子类）。
    #[must_use]
    const fn is_silent(&self) -> bool {
        self.downgraded == 0
            && self.finalizer_kept_strong == 0
            && self.unresolved == 0
            && self.over_budget == 0
    }
}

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

    /// 沿 super 链判定「这个类的 `referent` 字段是不是弱形态」。
    ///
    /// 与 [`Self::is_loader_class`] 同一条链、同一套取证纪律（环保护、链断不猜），
    /// 但「不猜」在这里落在**保留 Strong** 而不是排除边：`ReachabilityPolicy::admits()`
    /// 对 `Unknown` 在任何策略下都是 `Excluded`（`domain/src/memory.rs`），拿
    /// `Unknown` 当「未判定」的哨兵等于把这条引用**静默删除**——对象会凭空变成
    /// 不可达，那比误报成强引用难查得多。
    ///
    /// 本函数只被「referent 持有类」调用（去重后通常几个到几十个档），因此不另开
    /// memo：给 12M 级实例热路径用的记忆化在这里没有收益。
    fn referent_verdict(&self, class_key: u64) -> RefVerdict {
        let mut seen: HashSet<u64> = HashSet::new();
        let mut cur = class_key;
        loop {
            if !seen.insert(cur) {
                // 环：畸形数据，不拿它推强度（与 is_loader_class 的「按不是处理」同向）。
                return RefVerdict::Unknown;
            }
            if let Some(name) = self.names.get(&cur) {
                let name = normalize_class_name(name);
                if let Some((_, strength)) = REFERENCE_STRENGTH_BASES
                    .iter()
                    .find(|(base, _)| *base == name.as_str())
                {
                    return RefVerdict::Reference(*strength);
                }
                if name == FINALIZER_CLASS_NAME {
                    return RefVerdict::Finalizer;
                }
            } else if self.known_classes.contains(&cur) {
                // 类有 CLASS_DUMP 却没有任何名字依据：这一档判不了，而上溯只能
                // 给出「祖先不是基类」的否证，补不出本档的名字。
                return RefVerdict::Unknown;
            }
            match self.supers.get(&cur) {
                Some(&sup) => cur = sup,
                // super_class_key == 0 只在有 CLASS_DUMP 时才等于「直达 Object」；
                // 本档压根没有 CLASS_DUMP 时是链断，两者不能同读一个结论。
                None => {
                    return if self.known_classes.contains(&cur) {
                        RefVerdict::Strong
                    } else {
                        RefVerdict::Unknown
                    }
                }
            }
        }
    }
}

/// HPROF 类名用 `/` 分隔；`jcmd`/JVM 侧习惯用 `.`，两种写法都认。
fn normalize_class_name(name: &str) -> String {
    name.replace('.', "/")
}

/// 从解析层的记录列表提取 build_compact 需要的三张元组表 + 类对照表。
///
/// 旧路径（一次性拿到全量 `Vec<ParsedRecord>` 再投影）保留给
/// `tests/memory_scale_baseline.rs` 做分段计时与节点/边对账（D-90 补账）。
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
    ReferenceEdgeStats,
) {
    let mut inputs = GraphInputs::default();
    for rec in records {
        inputs.absorb(rec);
    }
    let parts = inputs.into_parts();
    (
        parts.objects,
        parts.edges,
        parts.roots,
        parts.classes,
        parts.loader_stats,
        parts.reference_stats,
    )
}

/// 建图输入的五张表（P1：流式投影的产物）。
pub(crate) struct GraphParts {
    pub(crate) objects: Vec<(u64, u32, NodeKindCode, u32)>,
    pub(crate) edges: Vec<(u64, u64, ReferenceStrength)>,
    pub(crate) roots: Vec<(u64, GcRootKind)>,
    pub(crate) classes: ClassIndexTable,
    pub(crate) loader_stats: LoaderStats,
    /// referent 边的强度判定账面（旧出口也算，因此两条出口的披露口径可对账）。
    pub(crate) reference_stats: ReferenceEdgeStats,
}

/// 第二趟产出的一行（P1）：投影只有一份，出口形态由调用方选。
///
/// 存在的唯一理由是「全量三张表」与「按批喂 [`graph::Builder`]」必须共用同一份
/// 投影代码——否则就是同一概念两处真值（**D-85** 族）。
enum Projected {
    Object((u64, u32, NodeKindCode, u32)),
    Root((u64, GcRootKind)),
}

/// P1：产品路径的 chunk 粒度（行数，不是字节）。取 8 192 是为了让一个批缓冲
/// 稳定在「对象行 ~128 KiB」量级：比解析层 `BatchWriter` 的批小，因此批边界
/// 不会被建图重新合并；比它大又会把峰值拉回全量。建图产物与本常量无关
/// （由 `graph::Builder` 的分批等价用例钉住）。
const GRAPH_CHUNK_ROWS: usize = 8_192;

/// 一条 heap 记录在「建图输入」里必须留下的那部分。
///
/// 类记录（CLASS_DUMP / LOAD_CLASS）整条留着：类表与 loader 判定都要它，而它在任何
/// 真实 dump 里都不到记录总数的 1 %。其余四类只留几个定长数字——真正大的
/// `field_values` / `element_keys` 已在吸收时就地展开成引用边，不必再挂一份。
enum Row {
    ClassDump(Box<HprofClassDump>),
    LoadClass(Box<HprofLoadClass>),
    Instance {
        object_key: u64,
        class_key: u64,
        shallow: u32,
    },
    ObjectArray {
        object_key: u64,
        array_class_key: u64,
        shallow: u32,
    },
    PrimitiveArray {
        object_key: u64,
        shallow: u32,
        element_type: u8,
    },
    GcRoot {
        object_key: u64,
        kind: GcRootKind,
    },
}

/// 记录 → 建图输入的投影器（[`collect_records`] 与 [`GraphSink`] 共用的唯一一份）。
///
/// 两趟语义不变（类索引要先看齐全部 CLASS_DUMP 才能给实例定号），但**第二趟读的是
/// 本结构的紧凑行而不是原始记录**：`class_idx` 的登记顺序、`edges` 的成序、
/// `roots` 的内容都与旧路径逐字一致，因此直方图与 golden 不会漂。
#[derive(Default)]
struct GraphInputs {
    rows: Vec<Row>,
    edges: Vec<(u64, u64, ReferenceStrength)>,
    /// `referent` 字段的边：`(持有对象 id, 被引用对象 id, 持有对象的 class_key)`。
    ///
    /// 强度要沿 super 链才能定，而本层**不得假定 CLASS_DUMP 先于 INSTANCE_DUMP**
    /// （见 [`collect_records`] 的模块注释：该顺序规范不保证），所以吸收时先把
    /// 这一小撮存下来，等第一趟类表齐了再定档（[`GraphInputs::resolve_referent_edges`]）。
    /// 上限由 [`REF_EDGE_BUDGET`] 卡住，触顶部分当场按 Strong 落进 `edges`。
    ref_edges: Vec<(u64, u64, u64)>,
    /// 延后判定的账面（进 caveat）。
    ref_stats: ReferenceEdgeStats,
    /// 元素类型码 → 解析层给出的类型名。名字按码复用，**不每行存一份**：
    /// 基本类型数组在真件里是百万级，每行一个 `String` 会把省下来的内存又吃回去。
    primitive_names: HashMap<u8, String>,
    tally: RecordTally,
}

/// 把「头 + 载荷」折成报告用的 shallow 字节数（饱和到 `u32`，与旧路径同值）。
const fn shallow_of(payload: u64) -> u32 {
    // 旧式是 `(payload + HEADER).min(u64::from(u32::MAX))`；`min` 与 `u64::from`
    // 在 const fn 里都还没稳定，于是改成等价的显式分支。加法改饱和：溢出分支
    // 在旧代码里是 debug panic，饱和到 `u32::MAX` 既不改变任何正常值，又不会让
    // 一份坏 header 宽度的 dump 把整轮分析炸掉。
    let total = payload.saturating_add(OBJECT_HEADER_BYTES);
    if total > u32::MAX as u64 {
        u32::MAX
    } else {
        total as u32
    }
}

impl GraphInputs {
    /// 吸收一条记录：计数 + 投影（两者都不要求记录本体存活到下一批）。
    fn absorb(&mut self, rec: &ParsedRecord) {
        self.tally.absorb(rec);
        let ParsedPayload::HeapRecord(heap) = &rec.payload else {
            return;
        };
        self.absorb_heap(heap);
    }

    fn absorb_heap(&mut self, heap: &HeapRecordPayload) {
        let Some(detail) = heap.detail.as_deref() else {
            return;
        };
        match detail {
            HeapRecordDetail::ClassDump(cd) => {
                self.rows.push(Row::ClassDump(Box::new(cd.clone())));
            }
            HeapRecordDetail::LoadClass(lc) => {
                self.rows.push(Row::LoadClass(Box::new(lc.clone())));
            }
            HeapRecordDetail::InstanceDump(id) => {
                for f in &id.field_values {
                    if let Some(dst) = f.object_key() {
                        // `java.lang.ref` 子类的 `referent` 不是普通字段：把它当
                        // Strong 这条边就参与了可达性，软/弱/虚可达对象会被算成
                        // 存活，`StrongOnly` 策略形同虚设。
                        if f.name.as_deref() == Some(REFERENT_FIELD) {
                            self.defer_referent_edge(id.object_key, dst, id.class_key);
                        } else {
                            self.edges
                                .push((id.object_key, dst, ReferenceStrength::Strong));
                        }
                    }
                }
                self.rows.push(Row::Instance {
                    object_key: id.object_key,
                    class_key: id.class_key,
                    shallow: shallow_of(u64::from(id.instance_data_length)),
                });
            }
            HeapRecordDetail::ObjectArray(oa) => {
                // 载荷字节数取解析层按 header 宽度算好的值：这里再乘一次 8 会把
                // 4 字节标识的 dump 整列数组算错一半。
                let payload = heap
                    .shallow_size
                    .unwrap_or_else(|| oa.element_count.saturating_mul(FALLBACK_IDENTIFIER_BYTES));
                for &dst in &oa.element_keys {
                    if dst != 0 {
                        self.edges
                            .push((oa.object_key, dst, ReferenceStrength::Strong));
                    }
                }
                self.rows.push(Row::ObjectArray {
                    object_key: oa.object_key,
                    array_class_key: oa.array_class_key,
                    shallow: shallow_of(payload),
                });
            }
            HeapRecordDetail::PrimitiveArray(pa) => {
                let payload = heap
                    .shallow_size
                    .unwrap_or_else(|| pa.element_count.saturating_mul(pa.element_size));
                self.primitive_names
                    .entry(pa.element_type)
                    .or_insert_with(|| pa.element_type_name.clone());
                self.rows.push(Row::PrimitiveArray {
                    object_key: pa.object_key,
                    shallow: shallow_of(payload),
                    element_type: pa.element_type,
                });
            }
            HeapRecordDetail::GcRoot(gr) => self.rows.push(Row::GcRoot {
                object_key: gr.object_key,
                kind: map_root_kind(&gr.kind),
            }),
            _ => {}
        }
    }

    /// 攒一条 referent 边；触顶则当场按 Strong 落边并记账。
    ///
    /// 触顶不是「暂不管了」而是把峰值封住：宁可在延后判定里少覆盖一段并**明记**
    /// 没覆盖多少，也不能为了判定完整而让建图输入驻留回全量边表的量级。
    fn defer_referent_edge(&mut self, src: u64, dst: u64, class_key: u64) {
        if self.ref_edges.len() >= REF_EDGE_BUDGET {
            self.ref_stats.over_budget += 1;
            self.edges.push((src, dst, ReferenceStrength::Strong));
            return;
        }
        self.ref_edges.push((src, dst, class_key));
    }

    /// 第一趟收尾：把 `ref_edges` 里的持有类去重后逐档定判定结果。
    ///
    /// 去重在这一步而不是吸收时：一个 referent 持有类通常对应成万条边，而全 dump
    /// 里的这类档只有几十个——先存边再去比重存一遍 `HashMap<objId, class_key>`
    /// （那是每对象一份）便宜得多。
    fn referent_table(&self, loader: &LoaderClassifier) -> HashMap<u64, RefVerdict> {
        let mut table: HashMap<u64, RefVerdict> = HashMap::new();
        for &(_, _, class_key) in &self.ref_edges {
            table
                .entry(class_key)
                .or_insert_with(|| loader.referent_verdict(class_key));
        }
        table
    }

    /// 延后边定档：把 `ref_edges` 折成带强度的普通边并进 `edges`。
    ///
    /// 两条出口共用这一份（**D-85** 族：同一概念不得两处真值）。推送时机在
    /// `graph::Builder::finish()` 之前即可——`finish()` 把暂存边按
    /// `(src, dst objKey, strength_rank)` 稳定排序，因此追加批与先前批不会改变成图。
    fn resolve_referent_edges(&mut self, table: &HashMap<u64, RefVerdict>) {
        let pending = std::mem::take(&mut self.ref_edges);
        self.edges.reserve(pending.len());
        for (src, dst, class_key) in pending {
            let strength = match table.get(&class_key).copied() {
                Some(RefVerdict::Reference(strength)) => {
                    self.ref_stats.downgraded += 1;
                    strength
                }
                Some(RefVerdict::Finalizer) => {
                    self.ref_stats.finalizer_kept_strong += 1;
                    ReferenceStrength::Strong
                }
                Some(RefVerdict::Strong) => ReferenceStrength::Strong,
                // 链断/无类名/成环，或本档压根没进类表：保守留 Strong 并记账。
                Some(RefVerdict::Unknown) | None => {
                    self.ref_stats.unresolved += 1;
                    ReferenceStrength::Strong
                }
            };
            self.edges.push((src, dst, strength));
        }
    }

    /// 两趟收尾的**骨架**（P1）：第一趟建类表 / loader，第二趟定 `class_idx` 与节点类别，
    /// 每产出一行就交给 `on_row`。
    ///
    /// 出口形态由调用方选：[`GraphInputs::into_parts`] 攒成全量三张表（旧路径），
    /// [`GraphInputs::stream_into`] 按批喂 [`graph::Builder::push_chunk`]（产品路径）。
    /// 两条出口共用这一份投影，因为分批决不允许改语义：`class_idx` 的登记顺序、
    /// 行的成序都与旧路径逐字一致，因此直方图与 golden 不会漂（D-85 族同一条线）。
    ///
    /// 第三个返回值是 referent 判定表：它只能在第一趟跑完（类表与名字齐）之后算，
    /// 而**消费它的时刻在第二趟之后**，所以必须由本函数带出去而不是在内部就地消化。
    #[allow(clippy::type_complexity)]
    fn project<F>(
        &mut self,
        on_row: &mut F,
    ) -> (ClassIndexTable, LoaderStats, HashMap<u64, RefVerdict>)
    where
        F: FnMut(Projected),
    {
        let mut classes = ClassIndexTable::default();
        let mut loader = LoaderClassifier::default();
        // 第一趟：类身份与名字。CLASS_DUMP 与顶层 LOAD_CLASS 都是依据，后者是类名的
        // 权威来源（§7.2），前者在有对应加载记录时才带 name。
        for row in &self.rows {
            match row {
                Row::ClassDump(cd) => {
                    classes.intern(ClassIdentity::Loaded(cd.class_key), cd.class_name.clone());
                    loader.observe_class_dump(cd);
                }
                Row::LoadClass(lc) => {
                    classes.intern(ClassIdentity::Loaded(lc.class_key), lc.name.clone());
                    loader.observe_load_class(lc);
                }
                _ => {}
            }
        }
        loader.finish();
        // referent 边的强度判定表必须在类表齐了之后才能建，所以在第一趟收尾处。
        let ref_table = self.referent_table(&loader);
        // 第二趟：对象、root（普通边已在吸收时就位，referent 边由两条出口在
        // 本函数返回后折进 `edges`）。
        for row in &self.rows {
            match row {
                // CLASS_DUMP 自身也是一条对象（Class Object），shallow = 头 + instance_size。
                Row::ClassDump(cd) => {
                    let meta =
                        classes.intern(ClassIdentity::MetaClass, Some(META_CLASS_NAME.to_string()));
                    on_row(Projected::Object((
                        cd.class_key,
                        cd_shallow(cd),
                        NodeKindCode::ClassObject,
                        meta,
                    )));
                }
                Row::Instance {
                    object_key,
                    class_key,
                    shallow,
                } => {
                    let class_idx = classes.resolve(ClassIdentity::Loaded(*class_key));
                    // **D-394**：loader 实例走 ClassLoaderObject，否则 classloader_retained
                    // 与 H3 永远为空。
                    let kind = loader.classify_instance(*object_key, *class_key);
                    on_row(Projected::Object((*object_key, *shallow, kind, class_idx)));
                }
                Row::ObjectArray {
                    object_key,
                    array_class_key,
                    shallow,
                } => {
                    let class_idx = if *array_class_key == 0 {
                        u32::MAX
                    } else {
                        classes.resolve(ClassIdentity::Loaded(*array_class_key))
                    };
                    on_row(Projected::Object((
                        *object_key,
                        *shallow,
                        NodeKindCode::Array,
                        class_idx,
                    )));
                }
                Row::PrimitiveArray {
                    object_key,
                    shallow,
                    element_type,
                } => {
                    // 基本类型数组没有 CLASS_DUMP 承载的类对象身份，按元素类型合成一档，
                    // 名字用 `jcmd` 的 `int[]` 形态（模块头把「与 jcmd 对账」列为可比臂）。
                    let name = format!("{}[]", self.primitive_names[element_type]);
                    let class_idx =
                        classes.intern(ClassIdentity::PrimitiveArray(*element_type), Some(name));
                    on_row(Projected::Object((
                        *object_key,
                        *shallow,
                        NodeKindCode::Array,
                        class_idx,
                    )));
                }
                Row::GcRoot { object_key, kind } => on_row(Projected::Root((*object_key, *kind))),
                Row::LoadClass(_) => {}
            }
        }
        (classes, loader.stats, ref_table)
    }

    /// 旧出口：攒成全量三张表。[`collect_records`] 与 `tests/memory_scale_baseline.rs`
    /// 的分段计时仍走这一条（计划 L313：旧驻留路径只在调试/基线侧保留）。
    fn into_parts(mut self) -> GraphParts {
        let mut objects: Vec<(u64, u32, NodeKindCode, u32)> = Vec::with_capacity(self.rows.len());
        let mut roots: Vec<(u64, GcRootKind)> = Vec::new();
        let (classes, loader_stats, ref_table) = self.project(&mut |row| match row {
            Projected::Object(o) => objects.push(o),
            Projected::Root(r) => roots.push(r),
        });
        self.resolve_referent_edges(&ref_table);
        GraphParts {
            objects,
            edges: std::mem::take(&mut self.edges),
            roots,
            classes,
            loader_stats,
            reference_stats: self.ref_stats,
        }
    }

    /// P1 出口（产品路径）：第二趟**不留全量对象表**——每凑满 [`GRAPH_CHUNK_ROWS`]
    /// 行就把 `(objects_chunk, roots_chunk)` 交给建图构造器并清空批缓冲。
    ///
    /// 普通边不在这里：它不依赖类表，已在每批记录到达时就推给
    /// [`graph::Builder::push_chunk`]（见 [`GraphSink::write_batch`]），所以本函数
    /// 经过时 `self.edges` 应当是空的——不空就是一个真 bug，在此明记而不隐藏。
    /// 唯一的例外是 referent 边：它要等类表齐了才能定档，所以在收尾处补上最后
    /// 一批——`finish()` 把暂存边稳定排序，追加批不会改变成图（本文件既有的
    /// 「分批喂图 ≡ 一次成图」用例已经钉住了这一点）。
    #[allow(clippy::type_complexity)]
    fn stream_into(
        &mut self,
        builder: &mut graph::Builder,
    ) -> (ClassIndexTable, LoaderStats, ReferenceEdgeStats) {
        debug_assert!(
            self.edges.is_empty(),
            "P1：边应在吸收时就成 chunk，到第二趟还有边 = 全量边表仍在驻留"
        );
        let mut objects: Vec<(u64, u32, NodeKindCode, u32)> = Vec::with_capacity(GRAPH_CHUNK_ROWS);
        let mut roots: Vec<(u64, GcRootKind)> = Vec::new();
        let (classes, loader_stats, ref_table) = self.project(&mut |row| {
            match row {
                Projected::Object(o) => objects.push(o),
                Projected::Root(r) => roots.push(r),
            }
            if objects.len() + roots.len() >= GRAPH_CHUNK_ROWS {
                builder.push_chunk(&objects, &[], &roots);
                objects.clear();
                roots.clear();
            }
        });
        if !objects.is_empty() || !roots.is_empty() {
            builder.push_chunk(&objects, &[], &roots);
            objects.clear();
            roots.clear();
        }
        self.resolve_referent_edges(&ref_table);
        if !self.edges.is_empty() {
            builder.push_chunk(&[], &self.edges, &[]);
            self.edges.clear();
        }
        (classes, loader_stats, self.ref_stats)
    }
}

/// CLASS_DUMP 自身的 shallow（头 + `instance_size`，§7.6 不含对象头的那项）。
const fn cd_shallow(cd: &HprofClassDump) -> u32 {
    shallow_of(cd.instance_size as u64)
}

/// P1：只投影、不驻留的解析接收方（`JPA-07-004 §4.6` 四方法）。
///
/// 与解析层 `MemorySink` 的差别只有一处：`MemorySink` 把整批 `ParsedRecord` 存下来，
/// 于是一份 1 GiB 的 dump 在解析完到建图前同时持有「原始字节 + 全量记录」；
/// 本 sink 在 `write_batch` 里就把记录折成 [`GraphInputs`] 的紧凑行，批完即放。
/// 投影逻辑不另写一份，而是与 `collect_records` 同函数（[`GraphInputs::project`]），
/// 避免「两个真相」（D-85 族）。
///
/// **本 sink 直接持有 [`graph::Builder`]**（计划 L313–314 的「增量构造器」）：
/// 吸收一批就把本批的边成 chunk 推进去，收尾时第二趟的对象行与 root 行也成 chunk
/// 推进去（[`GraphInputs::stream_into`]）——三张紧凑表都不会以全量形态存在。
struct GraphSink {
    inputs: GraphInputs,
    builder: graph::Builder,
    finished: bool,
}

impl GraphSink {
    /// 以建图策略开 sink。`graph::Builder::new` 在构造期就落虚拟超级根，
    /// 所以下游的 `policy` 不能晚于 sink 确定。
    fn new(policy: graph::ReachabilityPolicy) -> Self {
        Self {
            inputs: GraphInputs::default(),
            builder: graph::Builder::new(policy),
            finished: false,
        }
    }

    /// 收尾：把第二趟的紧凑行按 chunk 喂完，交回成品图与三张对账表。
    /// 计数表给解析摘要，因此全程不会再回读记录。
    #[allow(clippy::type_complexity)]
    fn into_graph(
        mut self,
    ) -> (
        ObjectGraph,
        ClassIndexTable,
        LoaderStats,
        ReferenceEdgeStats,
        RecordTally,
    ) {
        let (classes, loader_stats, ref_stats) = self.inputs.stream_into(&mut self.builder);
        let graph = self.builder.finish();
        (graph, classes, loader_stats, ref_stats, self.inputs.tally)
    }
}

impl ParseSink for GraphSink {
    fn write_batch(&mut self, batch: ParsedBatch) -> Result<(), SinkError> {
        if self.finished {
            return Err(SinkError::Closed);
        }
        if batch.records.is_empty() {
            // 与 `MemorySink` 同口径：空批不得落 sink，否则批次数与行数对不上。
            return Err(SinkError::Rejected("空批次不得写入建图 sink".to_string()));
        }
        for rec in &batch.records {
            self.inputs.absorb(rec);
        }
        // P1（计划 L314 的 chunk 入口）：本批吸收出来的边立刻成批交给建图构造器，
        // 批完即清。边是三张表里最大的一张（真件 ≈1.76 边/对象），留在 sink 里
        // 等于没做流式；对象行与 root 行要等第二趟定 `class_idx`，在
        // [`GraphInputs::stream_into`] 里成 chunk。
        if !self.inputs.edges.is_empty() {
            self.builder.push_chunk(&[], &self.inputs.edges, &[]);
            self.inputs.edges.clear();
        }
        Ok(())
    }

    fn write_metadata(&mut self, metadata: ParseMetadata) -> Result<(), SinkError> {
        if self.finished {
            return Err(SinkError::Closed);
        }
        // 元数据（§19.1 十二项）本轮不进对象图；在此显式收下而不丢弃，是为了
        // 接下去 M3（跨 dump 时间轴）能直接从 sink 取 `processed_bytes` 而不改契约。
        let _ = metadata;
        Ok(())
    }

    fn write_issue(&mut self, issue: ParseIssue) -> Result<(), SinkError> {
        if self.finished {
            return Err(SinkError::Closed);
        }
        // 问题明细由 `ParseReport::issues` 统一交回（解析层自已有副本），sink 不重复存。
        let _ = issue;
        Ok(())
    }

    fn finish(&mut self) -> Result<(), SinkError> {
        if self.finished {
            return Err(SinkError::Closed);
        }
        self.finished = true;
        Ok(())
    }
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

/// 逐类计数表（P1：流式路径在吸收每批记录时就地累加，收尾不再回读记录本体）。
///
/// **D-395**：`heap_sub_records` 必须等于八项之和。旧实现把 `LOAD_CLASS` 落进
/// `_ => {}`，真实快照上 45 787 条记录在报告里凭空消失，而 `records` 又恰好等于
/// `heap_sub_records`——读者拿五个计数加不出总数，无从判断是少了一类还是写错了。
/// 该不变量由 `parse_summary_decomposition_adds_up_and_keeps_issue_details` 钉住。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct RecordTally {
    heap_sub_records: u64,
    class_dumps: u64,
    instance_dumps: u64,
    object_arrays: u64,
    primitive_arrays: u64,
    gc_roots: u64,
    load_classes: u64,
    unmodeled_heap_records: u64,
    other_heap_records: u64,
    unknown_payload_records: u64,
    partial_records: u64,
}

impl RecordTally {
    /// 累加一条记录。分支与旧 `summarize_records` 的循环体逐字同构（同档位、同顺序），
    /// 唯一区别是不再需要「先有全量记录」——`GraphSink` 每批喂一条，批完即弃。
    fn absorb(&mut self, rec: &ParsedRecord) {
        if !rec.quality.issues.is_empty() {
            self.partial_records += 1;
        }
        match &rec.payload {
            ParsedPayload::HeapRecord(h) => {
                self.heap_sub_records += 1;
                match h.detail.as_deref() {
                    Some(HeapRecordDetail::ClassDump(_)) => self.class_dumps += 1,
                    Some(HeapRecordDetail::InstanceDump(_)) => self.instance_dumps += 1,
                    Some(HeapRecordDetail::ObjectArray(_)) => self.object_arrays += 1,
                    Some(HeapRecordDetail::PrimitiveArray(_)) => self.primitive_arrays += 1,
                    Some(HeapRecordDetail::GcRoot(_)) => self.gc_roots += 1,
                    Some(HeapRecordDetail::LoadClass(_)) => self.load_classes += 1,
                    Some(HeapRecordDetail::Unmodeled(_)) | None => {
                        self.unmodeled_heap_records += 1;
                    }
                    // Extension / PrimitiveArrayNoData 等：已建模但不属上面六类
                    _ => self.other_heap_records += 1,
                }
            }
            ParsedPayload::Unknown(_) => self.unknown_payload_records += 1,
            _ => {}
        }
    }
}

/// 计数表 + 解析层回交的问题 → 产品摘要的纯函数（拆开传 `ParseReport`，是为了能
/// 直接单测而不必造一份完整报告）。
fn build_parse_summary(
    tally: RecordTally,
    issues: &[ParseIssue],
    total_records: u64,
    confidence_limit: Option<String>,
) -> ParseSummary {
    let RecordTally {
        heap_sub_records,
        class_dumps,
        instance_dumps,
        object_arrays,
        primitive_arrays,
        gc_roots,
        load_classes,
        unmodeled_heap_records,
        other_heap_records,
        unknown_payload_records,
        partial_records,
    } = tally;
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
    use jpa_data_format::ir::{
        HprofFieldValue, HprofGcRoot, HprofInstanceDump, HprofObjectArray, HprofPrimitiveArray,
        RawPayloadReference,
    };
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
        let mut tally = RecordTally::default();
        for rec in &refs {
            tally.absorb(rec);
        }
        let summary = build_parse_summary(tally, &issues, 4, None);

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

    /// 一份跨类的记录样本：六类 heap 子记录 + 一条未识别载荷。
    ///
    /// 顺序刻意把 `CLASS_DUMP` 放在 `INSTANCE_DUMP` 之后、又把 `LOAD_CLASS` 拆在
    /// 两处（heap 段内一条 + 未识别一条），因为分批路径不得假设「同类记录连在一起」。
    fn mixed_records() -> Vec<ParsedRecord> {
        let instance = |object_key: u64, class_key: u64, refs: Vec<u64>| {
            heap_record(Some(HeapRecordDetail::InstanceDump(HprofInstanceDump {
                object_key,
                class_key,
                instance_data_length: 24,
                field_values: refs
                    .into_iter()
                    .map(|value| HprofFieldValue {
                        name_string_key: 0,
                        type_code: 2,
                        name: None,
                        value,
                    })
                    .collect(),
                ..Default::default()
            })))
        };
        vec![
            instance(10, 1, vec![11, 0]),
            heap_record(Some(HeapRecordDetail::ObjectArray(HprofObjectArray {
                object_key: 11,
                array_class_key: 2,
                element_count: 3,
                element_keys: vec![10, 0, 12],
                ..Default::default()
            }))),
            heap_record(Some(HeapRecordDetail::PrimitiveArray(
                HprofPrimitiveArray {
                    object_key: 12,
                    element_type: 10,
                    element_type_name: "int".to_string(),
                    element_count: 4,
                    element_size: 4,
                    ..Default::default()
                },
            ))),
            heap_record(Some(HeapRecordDetail::ClassDump(HprofClassDump {
                class_key: 1,
                class_name: Some("java/lang/ClassLoader".to_string()),
                instance_size: 8,
                ..Default::default()
            }))),
            heap_record(Some(HeapRecordDetail::LoadClass(load_class(
                2,
                "[Ljava/lang/Object;",
            )))),
            heap_record(Some(HeapRecordDetail::GcRoot(HprofGcRoot {
                tag: 3,
                kind: "java_frame".to_string(),
                object_key: 10,
                ..Default::default()
            }))),
            // 未建模（detail 缺失）与完全未知的载荷：两者都不得悄悄消失
            heap_record(None),
            ParsedRecord::new(
                "rec-unknown",
                SourceReference::native("src", "hprof", "1.0.0"),
                "HEAP",
                ParsedPayload::Unknown(RawPayloadReference::with_unknown_fields(
                    4096,
                    64,
                    Vec::new(),
                )),
                RecordQuality::verified(),
            ),
        ]
    }

    /// referent 边的强度判定：沿 super 链命中 `java.lang.ref` 的三档基类。
    ///
    /// 本用例守的是接线本身：此前所有实例字段边都写死 `Strong`，于是
    /// `ReachabilityPolicy::StrongOnly` 形同虚设——软/弱/虚可达的对象全部被算成存活。
    #[test]
    fn referent_edges_follow_the_java_lang_ref_super_chain() {
        let class = |class_key: u64, super_class_key: u64, name: &str| {
            heap_record(Some(HeapRecordDetail::ClassDump(HprofClassDump {
                class_key,
                super_class_key,
                class_name: Some(name.to_string()),
                instance_size: 8,
                ..Default::default()
            })))
        };
        let instance = |object_key: u64, class_key: u64, fields: &[(&str, u64)]| {
            heap_record(Some(HeapRecordDetail::InstanceDump(HprofInstanceDump {
                object_key,
                class_key,
                instance_data_length: 16,
                field_values: fields
                    .iter()
                    .map(|&(name, value)| HprofFieldValue {
                        name_string_key: 0,
                        type_code: 2,
                        name: Some(name.to_string()),
                        value,
                    })
                    .collect(),
                ..Default::default()
            })))
        };
        let records = vec![
            class(30, 0, "java/lang/ref/Reference"),
            class(31, 30, "java/lang/ref/WeakReference"),
            class(32, 31, "java/util/WeakHashMap$Entry"),
            class(33, 0, "com/Foo"),
            class(34, 30, "java/lang/ref/Finalizer"),
            // 35 的 super=999 没有任何 CLASS_DUMP：链断
            class(35, 999, "com/BrokenSuper"),
            class(36, 30, "java/lang/ref/SoftReference"),
            class(37, 30, "java/lang/ref/PhantomReference"),
            // 继承命中：Entry 自己不是 WeakReference，靠 super 链落 Weak
            instance(100, 32, &[("referent", 200), ("value", 201)]),
            instance(101, 36, &[("referent", 202)]),
            instance(102, 37, &[("referent", 203)]),
            instance(103, 34, &[("referent", 204)]),
            instance(104, 35, &[("referent", 205)]),
            // 40 压根没有 CLASS_DUMP 记录：同样判不了
            instance(105, 40, &[("referent", 206)]),
            // 非 Reference 子类的同名字段不得误伤
            instance(106, 33, &[("referent", 207), ("next", 208)]),
        ];
        let refs: Vec<&ParsedRecord> = records.iter().collect();
        let (objects, edges, roots, _classes, _loader, stats) = collect_records(&refs);
        let strength_of = |src: u64, dst: u64| -> Option<ReferenceStrength> {
            edges
                .iter()
                .find(|(s, d, _)| *s == src && *d == dst)
                .map(|&(_, _, strength)| strength)
        };
        assert_eq!(
            strength_of(100, 200),
            Some(ReferenceStrength::Weak),
            "WeakHashMap$Entry 靠 super 链落 Weak"
        );
        assert_eq!(
            strength_of(100, 201),
            Some(ReferenceStrength::Strong),
            "Entry.value 仍是强引用，不得跟着 referent 一起降"
        );
        assert_eq!(strength_of(101, 202), Some(ReferenceStrength::Soft));
        assert_eq!(strength_of(102, 203), Some(ReferenceStrength::Phantom));
        assert_eq!(
            strength_of(103, 204),
            Some(ReferenceStrength::Strong),
            "Finalizer 的 referent 在终结队列处理完前仍是强可达"
        );
        assert_eq!(
            strength_of(104, 205),
            Some(ReferenceStrength::Strong),
            "链断不猜：保守留 Strong"
        );
        assert_eq!(
            strength_of(105, 206),
            Some(ReferenceStrength::Strong),
            "本档无 CLASS_DUMP 不猜"
        );
        assert_eq!(
            strength_of(106, 207),
            Some(ReferenceStrength::Strong),
            "同名字段但不是 Reference 子类→不误伤"
        );
        assert_eq!(
            strength_of(106, 208),
            Some(ReferenceStrength::Strong),
            "普通字段不受影响"
        );
        assert_eq!(stats.downgraded, 3, "三档基类各一条");
        assert_eq!(stats.finalizer_kept_strong, 1);
        assert_eq!(stats.unresolved, 2, "链断 + 本档无 CLASS_DUMP");
        assert_eq!(stats.over_budget, 0);

        // 延后补推不得改变成图：两条出口逐字段对账（批切边界一并覆盖）。
        let policy = graph::ReachabilityPolicy::AllReferences;
        let batched = graph::build_compact(&objects, &edges, &roots, policy);
        let mut sink = GraphSink::new(policy);
        for (index, chunk) in records.chunks(2).enumerate() {
            let mut batch = ParsedBatch::new(index as u64, jpa_kernel::Timestamp::now());
            for rec in chunk {
                batch.push(rec.clone());
            }
            sink.write_batch(batch).expect("批次必须被吸收");
        }
        sink.finish().expect("收尾");
        let (streaming, _c, _l, stream_stats, _tally) = sink.into_graph();
        assert_eq!(
            graph_fingerprint(&streaming, policy),
            graph_fingerprint(&batched, policy),
            "referent 延后定档后，流式与批量仍须逐字段相同"
        );
        assert_eq!(stream_stats, stats, "两条出口的 referent 账面相同");
    }

    /// P1 回归钉：**流式投影必须与批量投影逐字相同**。
    ///
    /// 新路径（`GraphSink` 每批吸收后即弃记录、边当场成 chunk 喂 `graph::Builder`）
    /// 替掉旧路径（全量驻留再 `collect_records` + `build_compact`）的唯一合法性来源
    /// 是产物等价。对账单位从「三张表」改为「成品图的全部可读信息」——因为新路径
    /// **故意不再把三张表一次性存下来**（那正是 P1 要省的东西），而图里含
    /// `nodes` / 出边序 / `obj_to_idx` 反查 / `root_kind` / `strength_counts` /
    /// `dangling_edges` / `verdict`，比三张表更严（行序、悬空计数、降级文案一并入对比）。
    /// 分批边界一并覆盖——批的切分由解析层 `BatchWriter` 决定，本层不许依赖批内容。
    #[test]
    fn the_streaming_projection_matches_the_batched_projection_record_for_record() {
        let records = mixed_records();
        let refs: Vec<&ParsedRecord> = records.iter().collect();
        let (objects, edges, roots, classes, loader_stats, _ref_stats) = collect_records(&refs);
        assert!(
            !objects.is_empty() && !edges.is_empty() && !roots.is_empty(),
            "样本必须真能产出节点、边、root，否则下面的对账是空断言（D-390）"
        );

        let policy = graph::ReachabilityPolicy::AllReferences;
        let mut sink = GraphSink::new(policy);
        for (index, chunk) in records.chunks(3).enumerate() {
            let mut batch = ParsedBatch::new(index as u64, jpa_kernel::Timestamp::now());
            for rec in chunk {
                batch.push(rec.clone());
            }
            sink.write_batch(batch).expect("正常批次必须被吸收");
        }
        sink.finish().expect("收尾");
        let (streaming_graph, streaming_classes, streaming_loader, _streaming_ref, tally) =
            sink.into_graph();

        assert_eq!(
            graph_fingerprint(&streaming_graph, policy),
            graph_fingerprint(
                &graph::build_compact(&objects, &edges, &roots, policy),
                policy
            ),
            "流式建图与批量建图必须逐字段相同"
        );
        assert_eq!(streaming_classes.len(), classes.len(), "类档数相同");
        for idx in 0..classes.len() as u32 {
            assert_eq!(
                streaming_classes.name(idx),
                classes.name(idx),
                "第 {idx} 档类名相同"
            );
        }
        assert_eq!(streaming_loader, loader_stats, "loader 判定统计相同");

        // **D-395**：流式路径的计数同样要能加回去，未识别载荷落 unknown 而不是消失。
        assert_eq!(tally.heap_sub_records, 7);
        assert_eq!(tally.unknown_payload_records, 1);
        assert_eq!(
            tally.class_dumps
                + tally.instance_dumps
                + tally.object_arrays
                + tally.primitive_arrays
                + tally.gc_roots
                + tally.load_classes
                + tally.unmodeled_heap_records
                + tally.other_heap_records,
            tally.heap_sub_records,
            "八项之和必须等于 heap 子记录总数"
        );
    }

    /// 跨 crate 能拼出的最强**确定序**指纹（`ObjectGraph` 的紧凑表字段是私有的）。
    ///
    /// 为什么不用 `format!("{graph:?}")` 对账：`ObjectGraph` 含 `obj_to_idx`、
    /// `root_kind_of` 两张 `HashMap`，`RandomState` 每实例种子不同 ⇒ 同一张图两次
    /// 打印顺序可以不一样，等价对账会假红（本轮实测踩过）。本函数按节点下标升序
    /// 打印节点 + 出边（CSR 原序，确定）+ root 分类，再把 objId 排序后逐项反查，
    /// 因此节点序、边序、每档强度、反查命中、悬空计数、verdict 全进指纹。
    fn graph_fingerprint(graph: &graph::ObjectGraph, policy: graph::ReachabilityPolicy) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        let mut ids: Vec<u64> = Vec::new();
        for idx in 0..graph.node_count() {
            let Some(node) = graph.node(idx) else {
                let _ = writeln!(out, "N{idx}:<absent>");
                continue;
            };
            ids.push(node.obj_id);
            let _ = writeln!(
                out,
                "N{idx}: obj={} class={} shallow={} kind={:?} root={} strength={:?} out={:?} root_kind={:?}",
                node.obj_id,
                node.class_idx,
                node.shallow,
                node.kind,
                node.is_root,
                node.ref_strength,
                graph.outgoing(idx, policy).collect::<Vec<_>>(),
                graph.root_kind(idx)
            );
        }
        ids.sort_unstable();
        ids.dedup();
        for obj_id in ids {
            let _ = writeln!(out, "I:{obj_id}=>{:?}", graph.index_of(obj_id));
        }
        let _ = writeln!(
            out,
            "roots={:?} dangling={} unresolved={} counts={:?} verdict={:?}",
            graph.roots(policy),
            graph.dangling_edges,
            graph.unresolved_classes,
            graph.strength_counts,
            graph.verdict()
        );
        out
    }

    /// P1：新 sink 的契约必须与解析层既有 sink 一致（空批拒、收尾后关）。
    #[test]
    fn the_graph_sink_keeps_the_same_batch_contract_as_the_other_sinks() {
        let mut sink = GraphSink::new(graph::ReachabilityPolicy::StrongOnly);
        let empty = ParsedBatch::new(0, jpa_kernel::Timestamp::now());
        assert!(
            matches!(sink.write_batch(empty), Err(SinkError::Rejected(_))),
            "空批的失败语义是 Rejected，否则批次数与行数对不上"
        );
        let mut batch = ParsedBatch::new(1, jpa_kernel::Timestamp::now());
        batch.push(heap_record(Some(HeapRecordDetail::ClassDump(
            HprofClassDump {
                class_key: 1,
                ..Default::default()
            },
        ))));
        sink.write_batch(batch).expect("正常批次应写入");
        sink.finish().expect("收尾");
        let late = ParsedBatch::new(2, jpa_kernel::Timestamp::now());
        assert!(
            matches!(sink.write_batch(late), Err(SinkError::Closed)),
            "收尾之后不得再静默收数据，优先级是 Closed"
        );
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
