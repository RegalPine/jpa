//! 跨快照时间轴聚合用例（**M3**，`jpa report timeline` 的组合根）。
//!
//! # 这一层吃的是什么
//!
//! **已分析 JSON，不是原始 dump**。计划 M3 的关键决策写得很死：时间轴不得把
//! K 份 dump 的重分析塞进任何一条命令——现场那份 1086 MiB 的 HPROF 单份流水线
//! 是 836 s 量级，K 份就是 K 倍。因此本服务的输入是 `jpa report memory` /
//! `jpa report thread` / `jpa report lock` 已经落盘的产物，做的事只有三件：
//!
//! 1. 读 K 份 JSON，折出**逐份读数**（每个数字都回指某一份 JSON 的同名字段）；
//! 2. 把同键的读数按时间序排起来，用 [`jpa_analysis_memory::timeline::trend_of`]
//!    这一**唯一**的分类入口给形态标签；
//! 3. 定退出码与口径说明（读不出来的那份必须点名，不静默少一个点）。
//!
//! 这里**没有**任何新的分析：不建图、不算支配树、不调 `MemoryService::analyze`。
//!
//! # 与 `--baseline` 不同的一处严格度，以及为什么允许不同
//!
//! [`crate::memory_service`] 的两份对比会把 `MONOTONIC_DECREASING` 落成 H1 候选的
//! **反证**，所以那条路用 [`jpa_analysis_memory::timeline::trends_across`]：只认在
//! **每一份**快照里都配上的键，缺一份就不给标签。
//!
//! 本服务不出反证，只出形态读数表，因此允许列出有空档的序列——但空档必须显式排
//! 成 `—` 并置 [`TrendRow::truncated_input`]，理由是「某档在这份里没配上」无法区分
//! 掉出 Top-N 榜单与真的没有实例。这个严格度差别写进 `notes`，不让读者猜。
//!
//! # 排轴只有两档
//!
//! 全部内存输入都带 `header_timestamp_ms` **且没有线程、锁输入**时按时刻排
//! （`HEADER_TIMESTAMP`），否则整表退回按标签排（`FILE_NAME`）。**没有第三档**：
//! 一半有时间一半没有的混排会让缺时刻的那份按字符串挤到一个随机位置，那种轴比不
//! 排更危险。线程与锁报告都不含采集时刻（thread dump 的时间行是朴素 epoch 纳秒，
//! 未进产品视图；锁报告只有 `source_file` 与快照数），因此一旦混入它们，排轴依据就是
//! `FILE_NAME`——这是事实陈述。
//! 三组输入分块排列，**不混排**：跨域没有共同时钟。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use jpa_analysis_memory::timeline::{self, CandidateMatchKey, CandidateSample};
use jpa_kernel::{ExitCode, JpaError};
use jpa_report::model::memory::ReachabilityTrendSection;
use jpa_report::model::timeline::{InputReceipt, TimelinePoint, TimelineReport, TrendRow};
use serde::Deserialize;

use crate::memory_service::hop_class_name;

/// 类档走势的行款上限（万级类种数全列进人读表没有意义，但截断要说明）。
const CLASS_TREND_TOP_N: usize = 20;
/// 候选走势的行款上限。
const CANDIDATE_TREND_TOP_N: usize = 20;
/// 内存侧报告 JSON 的信封标签（`jpa report memory` 写出的 `kind`）。
const MEMORY_KIND: &str = "jpa-memory-report";
/// 线程侧报告 JSON 的信封标签。
const THREAD_KIND: &str = "jpa-thread-report";
/// 锁侧报告 JSON 的信封标签。
const LOCK_KIND: &str = "jpa-lock-report";

/// 时间轴聚合的入参：三组已分析 JSON 的路径。
#[derive(Debug, Clone, Default)]
pub struct TimelineOptions {
    /// 内存分析报告 JSON（`jpa report memory --format json` 的产物）
    pub memory: Vec<PathBuf>,
    /// 线程分析报告 JSON（`jpa report thread --format json` 的产物）
    pub thread: Vec<PathBuf>,
    /// 锁分析报告 JSON（`jpa report lock --format json` 的产物）
    pub lock: Vec<PathBuf>,
}

/// 跨快照时间轴的组合根。无状态：不接数据库、不接采集器、不跑分析。
#[derive(Debug, Default)]
pub struct TimelineService;

impl TimelineService {
    /// 构造（与其他 service 同形；本层不需要 `ApplicationService`，因为没有取数）。
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// 聚合 K 份已分析产物。
    ///
    /// 单个输入读不出**不是**错误：它进 [`InputReceipt`] 并被跳过，退出码降到
    /// `PARTIAL_SUCCESS`。只有「一个都没读出来」才是 `DATA_INCOMPLETE`。
    ///
    /// # Errors
    ///
    /// 三组路径都为空时返回 `InvalidArgument`（rc=2）。
    pub fn aggregate(&self, options: &TimelineOptions) -> Result<TimelineReport, JpaError> {
        if options.memory.is_empty() && options.thread.is_empty() && options.lock.is_empty() {
            return Err(JpaError::invalid_input(concat!(
                "report timeline 需要一个以上的输入：`--memory <已分析 JSON>`、",
                "`--thread <已分析 JSON>` 与 `--lock <已分析 JSON>` 至少给一项。",
                "它不吃原始 .hprof / .txt——分析是 `jpa memory analyze`、",
                "`jpa thread analyze` 与 `jpa lock analyze` 的活，本命令只做已分析产物的横向聚合。",
            ))
            .with_operation("report.timeline".to_string()));
        }

        let mut inputs: Vec<(String, InputReceipt)> = Vec::new();
        let mut memory: Vec<MemoryFacts> = Vec::new();
        let mut thread: Vec<ThreadFacts> = Vec::new();
        let mut lock: Vec<LockFacts> = Vec::new();
        for path in &options.memory {
            match read_memory(path) {
                Ok(facts) => memory.push(facts),
                Err(detail) => {
                    inputs.push((path.display().to_string(), receipt(path, "MEMORY", &detail)))
                }
            }
        }
        for path in &options.thread {
            match read_thread(path) {
                Ok(facts) => thread.push(facts),
                Err(detail) => {
                    inputs.push((path.display().to_string(), receipt(path, "THREAD", &detail)))
                }
            }
        }
        for facts in &memory {
            inputs.push((
                facts.source.clone(),
                ok_receipt(&facts.source, "MEMORY", &facts.detail),
            ));
        }
        for facts in &thread {
            inputs.push((
                facts.source.clone(),
                ok_receipt(&facts.source, "THREAD", &facts.detail),
            ));
        }
        for path in &options.lock {
            match read_lock(path) {
                Ok(facts) => lock.push(facts),
                Err(detail) => {
                    inputs.push((path.display().to_string(), receipt(path, "LOCK", &detail)))
                }
            }
        }
        for facts in &lock {
            inputs.push((
                facts.source.clone(),
                ok_receipt(&facts.source, "LOCK", &facts.detail),
            ));
        }
        // 回执按命令行入参顺序回显，便于逐份对账
        let wanted: Vec<String> = options
            .memory
            .iter()
            .chain(options.thread.iter())
            .chain(options.lock.iter())
            .map(|path| path.display().to_string())
            .collect();
        inputs.sort_by_key(|(path, _)| {
            wanted
                .iter()
                .position(|item| item == path)
                .unwrap_or(usize::MAX)
        });
        let inputs: Vec<InputReceipt> = inputs.into_iter().map(|(_, row)| row).collect();

        let mut report = build(memory, thread, lock, inputs);
        let skipped = report.inputs.iter().filter(|row| !row.ok).count();
        report.exit_code = if report.points.is_empty() {
            ExitCode::DataIncomplete
        } else if skipped > 0 {
            ExitCode::PartialSuccess
        } else {
            ExitCode::Success
        };
        Ok(report)
    }
}

/// 一份内存报告里时间轴要用的读数。
#[derive(Debug)]
struct MemoryFacts {
    source: String,
    detail: String,
    captured_at_ms: Option<u64>,
    total_nodes: u64,
    unreachable_nodes: u64,
    reachable_bytes: u64,
    top_class: Option<String>,
    top_class_retained: Option<u64>,
    candidate_count: u64,
    /// 归一类名 → 实例数（现场「Session 涨到 9616」那一列）
    classes: Vec<(String, u64)>,
    /// 候选匹配键 → retained 字节
    candidates: Vec<(CandidateMatchKey, u64)>,
}

/// 一份线程报告里时间轴要用的读数。
#[derive(Debug)]
struct ThreadFacts {
    source: String,
    detail: String,
    thread_blocks: u64,
    distinct_threads: u64,
    snapshots: u64,
}

/// 一份锁报告里时间轴要用的读数。
///
/// 只取计数而不取时长：四口径时长（`ACTUAL` / `SAMPLED_ESTIMATE` /
/// `SNAPSHOT_INTERVAL_INFERRED` / `JVM_REPORTED`）性质不同，相加得到的是一个没有
/// 口径的数（JPA-04-007 §9.1），那条红线住在锁域自己的渲染里，时间轴不绕过它。
#[derive(Debug)]
struct LockFacts {
    source: String,
    detail: String,
    lock_count: u64,
    contention_records: u64,
    hotspot_locks: u64,
    /// 热点榜为空时 `None`，不写 0
    max_distinct_waiters: Option<u64>,
    /// 本份报告内含几份快照（>1 时竞争条数是跨快照累计，与其他份不同分母）
    snapshots: u64,
}

/// `MemoryAnalysisReport` 的时间轴投影面（只声明用得着的字段）。
///
/// 字段名与 `jpa-report` 的 JSON 契约逐字对应；信封是 `#[serde(flatten)]`，
/// 所以这些键都在**顶层**。这里刻意不 import DTO 的反序列化（它没有派生
/// `Deserialize`），因为时间轴要吃的正是「已落盘的旧版 JSON」——旧版没有
/// `header_timestamp_ms`，按 DTO 硬解会把 4 份现场产物全判成读不出。
#[derive(Debug, Deserialize)]
struct MemoryDoc {
    file: String,
    #[serde(default)]
    header_timestamp_ms: Option<u64>,
    graph: GraphPart,
    dominator: DominatorPart,
    #[serde(default)]
    top_classes: Vec<ClassRow>,
    #[serde(default)]
    leak_candidates: Vec<CandidateRow>,
}

#[derive(Debug, Deserialize)]
struct GraphPart {
    node_count: u64,
}

#[derive(Debug, Deserialize)]
struct DominatorPart {
    unreachable_nodes: u64,
    super_root_retained: u64,
}

#[derive(Debug, Deserialize)]
struct ClassRow {
    #[serde(default)]
    class_name: Option<String>,
    instance_count: u64,
    #[serde(default)]
    retained_by_idom: u64,
}

#[derive(Debug, Deserialize)]
struct CandidateRow {
    heuristic: String,
    retained_bytes: u64,
    #[serde(default)]
    path: Option<PathPart>,
}

#[derive(Debug, Deserialize)]
struct PathPart {
    #[serde(default)]
    hops: Vec<HopRow>,
}

#[derive(Debug, Deserialize)]
struct HopRow {
    to_label: String,
}

/// `ThreadAnalysisReport` 的时间轴投影面。
#[derive(Debug, Deserialize)]
struct ThreadDoc {
    source: SourcePart,
}

#[derive(Debug, Deserialize)]
struct SourcePart {
    file: String,
    thread_blocks: usize,
    distinct_threads: usize,
    #[serde(default)]
    snapshot_count: usize,
}

/// `LockAnalysisReport` 的时间轴投影面（只声明用得着的字段）。
#[derive(Debug, Deserialize)]
struct LockDoc {
    source_file: String,
    #[serde(default)]
    snapshot_count: usize,
    contention: LockContentionPart,
    graph: LockGraphPart,
}

#[derive(Debug, Deserialize)]
struct LockContentionPart {
    #[serde(default)]
    records: usize,
    #[serde(default)]
    hotspots: Vec<LockHotspotRow>,
}

#[derive(Debug, Deserialize)]
struct LockHotspotRow {
    #[serde(default)]
    distinct_waiters: usize,
}

#[derive(Debug, Deserialize)]
struct LockGraphPart {
    #[serde(default)]
    lock_count: usize,
}

/// 信封头：先只认这一步，才能把「你递错了域的报告」与「这不是 JSON」
/// 说成两句话。直接去解完整投影面时，`missing field file` 会把真正的
/// 原因（kind = jpa-gc-report）顶掉。
#[derive(Debug, Deserialize)]
struct Envelope {
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    schema_version: Option<u64>,
}

/// 读并折一份内存报告 JSON；`Err(说明)` 而不是让一份坏输入整体失败。
fn read_memory(path: &Path) -> Result<MemoryFacts, String> {
    let text = load(path)?;
    let envelope = head(&text)?;
    if !matches!(envelope.kind.as_deref(), None | Some(MEMORY_KIND)) {
        return Err(bad_kind("内存分析报告", envelope.kind.as_deref()));
    }
    let doc: MemoryDoc = body(&text)?;
    // 认不出类名的档不参与配对：编一个名字出来就是伪造 join 键
    let classes: Vec<(String, u64)> = doc
        .top_classes
        .iter()
        .filter_map(|row| {
            row.class_name
                .as_deref()
                .map(|name| (name.replace('.', "/"), row.instance_count))
        })
        .collect();
    let candidates: Vec<(CandidateMatchKey, u64)> = doc
        .leak_candidates
        .iter()
        .map(|row| {
            let hops: Vec<String> = row
                .path
                .as_ref()
                .map(|path| {
                    path.hops
                        .iter()
                        .map(|hop| hop_class_name(&hop.to_label).to_string())
                        .collect()
                })
                .unwrap_or_default();
            // 路径最后一跳就是候选代表节点，类名从那里取；`path` 缺省（旧版报告
            // 没算引用路径）时类名为 `None`，按算法层纪律不参与假装匹配。
            let owner = hops.last().map(String::as_str);
            let sample = CandidateSample {
                heuristic: &row.heuristic,
                class_name: owner,
                root_path_classes: hops.iter().map(String::as_str).collect(),
                retained_bytes: row.retained_bytes,
                instance_count: 0,
            };
            (timeline::match_key_of(&sample), row.retained_bytes)
        })
        .collect();
    let top = doc.top_classes.first();
    Ok(MemoryFacts {
        source: path.display().to_string(),
        detail: format!(
            "已纳入：来源 {}；直方图 {} 档 / 候选 {} 条{}",
            doc.file,
            doc.top_classes.len(),
            doc.leak_candidates.len(),
            // 旧版报告的回执要能看出它是旧版（缺 header_timestamp_ms 不是故障）
            envelope
                .schema_version
                .map_or_else(String::new, |version| format!(
                    "；schema_version = {version}"
                ))
        ),
        captured_at_ms: doc.header_timestamp_ms,
        total_nodes: doc.graph.node_count,
        unreachable_nodes: doc.dominator.unreachable_nodes,
        reachable_bytes: doc.dominator.super_root_retained,
        top_class: top.and_then(|row| row.class_name.clone()),
        top_class_retained: top.map(|row| row.retained_by_idom),
        candidate_count: doc.leak_candidates.len() as u64,
        classes,
        candidates,
    })
}

/// 读并折一份线程报告 JSON。
fn read_thread(path: &Path) -> Result<ThreadFacts, String> {
    let text = load(path)?;
    let envelope = head(&text)?;
    if !matches!(envelope.kind.as_deref(), None | Some(THREAD_KIND)) {
        return Err(bad_kind("线程分析报告", envelope.kind.as_deref()));
    }
    let doc: ThreadDoc = body(&text)?;
    Ok(ThreadFacts {
        source: path.display().to_string(),
        detail: format!(
            "已纳入：来源 {}；{} 个线程块 / 去重 {} 条 / 内含 {} 份快照",
            doc.source.file,
            doc.source.thread_blocks,
            doc.source.distinct_threads,
            doc.source.snapshot_count
        ),
        thread_blocks: doc.source.thread_blocks as u64,
        distinct_threads: doc.source.distinct_threads as u64,
        snapshots: doc.source.snapshot_count as u64,
    })
}

/// 读并折一份锁报告 JSON。
fn read_lock(path: &Path) -> Result<LockFacts, String> {
    let text = load(path)?;
    let envelope = head(&text)?;
    if !matches!(envelope.kind.as_deref(), None | Some(LOCK_KIND)) {
        return Err(bad_kind("锁分析报告", envelope.kind.as_deref()));
    }
    let doc: LockDoc = body(&text)?;
    let max_waiters = doc
        .contention
        .hotspots
        .iter()
        .map(|row| row.distinct_waiters as u64)
        .max();
    Ok(LockFacts {
        source: path.display().to_string(),
        detail: format!(
            "已纳入：来源 {}；锁 {} 把 / 竞争 {} 条 / 热点 {} 行 / 快照 {} 份",
            doc.source_file,
            doc.graph.lock_count,
            doc.contention.records,
            doc.contention.hotspots.len(),
            doc.snapshot_count
        ),
        lock_count: doc.graph.lock_count as u64,
        contention_records: doc.contention.records as u64,
        hotspot_locks: doc.contention.hotspots.len() as u64,
        max_distinct_waiters: max_waiters,
        snapshots: doc.snapshot_count as u64,
    })
}

fn bad_kind(want: &str, got: Option<&str>) -> String {
    format!(
        "这不是{want} JSON（kind = {}）：本命令的输入是 `jpa report <域> --format json` 落盘的产物",
        got.unwrap_or("(缺 kind)")
    )
}

/// 读文件：读不进去与解不出来是两回事，话术得分开。
fn load(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|err| {
        format!("读不到该文件：{err}（本命令只吃已分析 JSON，不吃原始 .hprof / .txt）")
    })
}

/// 只解信封头。
fn head(text: &str) -> Result<Envelope, String> {
    serde_json::from_str(text).map_err(|err| format!("不是 JSON 文档：{err}"))
}

/// 解时间轴需要的字段（旧版 JSON 缺 `header_timestamp_ms` 仍可聚合）。
fn body<T>(text: &str) -> Result<T, String>
where
    T: serde::de::DeserializeOwned,
{
    serde_json::from_str(text).map_err(|err| format!("缺少本命令要用的报告字段：{err}"))
}

fn receipt(path: &Path, domain: &'static str, detail: &str) -> InputReceipt {
    InputReceipt {
        path: path.display().to_string(),
        domain,
        ok: false,
        detail: detail.to_string(),
    }
}

fn ok_receipt(path: &str, domain: &'static str, detail: &str) -> InputReceipt {
    InputReceipt {
        path: path.to_string(),
        domain,
        ok: true,
        detail: detail.to_string(),
    }
}

/// 把两侧读数折成完整产物。
fn build(
    mut memory: Vec<MemoryFacts>,
    mut thread: Vec<ThreadFacts>,
    mut lock: Vec<LockFacts>,
    inputs: Vec<InputReceipt>,
) -> TimelineReport {
    let timed = !memory.is_empty()
        && thread.is_empty()
        && lock.is_empty()
        && memory.iter().all(|facts| facts.captured_at_ms.is_some());
    let basis: &'static str = if timed {
        "HEADER_TIMESTAMP"
    } else {
        "FILE_NAME"
    };

    memory.sort_by(|left, right| {
        if basis == "HEADER_TIMESTAMP" {
            left.captured_at_ms
                .unwrap_or(u64::MAX)
                .cmp(&right.captured_at_ms.unwrap_or(u64::MAX))
                .then_with(|| left.source.cmp(&right.source))
        } else {
            left.source.cmp(&right.source)
        }
    });
    thread.sort_by(|left, right| left.source.cmp(&right.source));
    lock.sort_by(|left, right| left.source.cmp(&right.source));

    let capacity = memory.len() + thread.len() + lock.len();
    let mut points: Vec<TimelinePoint> = Vec::with_capacity(capacity);
    for facts in &memory {
        points.push(TimelinePoint {
            source: facts.source.clone(),
            domain: "MEMORY",
            captured_at_ms: facts.captured_at_ms,
            label: facts.source.clone(),
            total_nodes: Some(facts.total_nodes),
            unreachable_nodes: Some(facts.unreachable_nodes),
            unreachable_permille: permille(facts.unreachable_nodes, facts.total_nodes),
            reachable_bytes: Some(facts.reachable_bytes),
            top_class: facts.top_class.clone(),
            top_class_retained: facts.top_class_retained,
            candidate_count: Some(facts.candidate_count),
            thread_blocks: None,
            distinct_threads: None,
            lock_count: None,
            contention_records: None,
            hotspot_locks: None,
            max_distinct_waiters: None,
        });
    }
    for facts in &thread {
        points.push(TimelinePoint {
            source: facts.source.clone(),
            domain: "THREAD",
            // 线程报告不含采集时刻：这里留 `None`，不拿文件 mtime 顶替
            captured_at_ms: None,
            label: facts.source.clone(),
            total_nodes: None,
            unreachable_nodes: None,
            unreachable_permille: None,
            reachable_bytes: None,
            top_class: None,
            top_class_retained: None,
            candidate_count: None,
            thread_blocks: Some(facts.thread_blocks),
            distinct_threads: Some(facts.distinct_threads),
            lock_count: None,
            contention_records: None,
            hotspot_locks: None,
            max_distinct_waiters: None,
        });
    }
    for facts in &lock {
        points.push(TimelinePoint {
            source: facts.source.clone(),
            domain: "LOCK",
            // 锁报告不含采集时刻：它只带 `source_file` 与快照数，不拿文件 mtime 顶替
            captured_at_ms: None,
            label: facts.source.clone(),
            total_nodes: None,
            unreachable_nodes: None,
            unreachable_permille: None,
            reachable_bytes: None,
            top_class: None,
            top_class_retained: None,
            candidate_count: None,
            thread_blocks: None,
            distinct_threads: None,
            lock_count: Some(facts.lock_count),
            contention_records: Some(facts.contention_records),
            hotspot_locks: Some(facts.hotspot_locks),
            max_distinct_waiters: facts.max_distinct_waiters,
        });
    }

    let class_trends = rank_rows(
        series_table(&memory, |facts| &facts.classes),
        CLASS_TREND_TOP_N,
    );
    let candidate_trends = candidate_rows(&memory);
    let class_trend_rows = class_trends.rows;
    let candidate_trend_rows = candidate_trends.rows;
    let reachability = reachability_section(&memory);

    let mut notes = Vec::new();
    if points.is_empty() {
        notes.push(
            "没有任何输入被读出来：本产物只有输入回执，上面每张读数表都是空的。空表不等于「没有变化」。"
                .to_string(),
        );
    }
    notes.push(format!(
        "排轴依据 = {basis}：{}",
        if basis == "HEADER_TIMESTAMP" {
            "全部内存输入都带 HPROF 文件头声明的采集时刻（`header_timestamp_ms`），按它排；同刻时再按路径排。"
        } else if memory.is_empty() {
            "没有内存侧输入可排轴。"
        } else if !thread.is_empty() || !lock.is_empty() {
            "线程与锁报告不含采集时刻（thread dump 的时间行未进产品视图，锁报告只带来源与快照数），混入后整表退回按路径标签排——这个先后只是命名的巧合，不是时序证据。"
        } else {
            "有内存输入缺 `header_timestamp_ms`（旧版报告或文件头未写），整表退回按路径标签排——这个先后只是命名的巧合，不是时序证据。"
        }
    ));
    notes.push(
        "内存块、线程块与锁块分别成段、不混排：三域输入的采集时刻不同源（HPROF 文件头 vs 未进产品视图的 thread dump 时间行，锁报告干脆不含时刻），跨域没有共同时钟。"
            .to_string(),
    );
    notes.push(
        "本表只读已分析 JSON，不重跑分析：每个数字都等于某一份输入 JSON 里的同名字段，时间轴自身不产生新观测。"
            .to_string(),
    );
    notes.push(
        "走势标签按该序列**现有**的读数算，空档排作 —。空档无法区分「掉出 Top-N 榜单」与「真的没有实例」，受影响的行标 `truncated_input = true`。"
            .to_string(),
    );
    notes.push(
        "候选反证（同一匹配键 retained 单调下降 ⇒ 本候选不成立）只在 `memory analyze --baseline` 那条路上生效，那里只认每一份都配上的键；本聚合不做反证，也不改任何候选的置信度。"
            .to_string(),
    );
    notes.push(
        "类档走势的读数是**实例数**（现场 Session 9616 那一列）；retained 的逐档差在内存报告的 `cross_dump.histogram` 段，两处不是同一个量。"
            .to_string(),
    );
    if memory.len() < 2 {
        notes.push(
            "内存侧只有 0 或 1 份输入，谈不上走势：本产物只有逐份读数与输入回执。".to_string(),
        );
    }
    if thread.iter().any(|facts| facts.snapshots > 1) {
        notes.push(
            "有线程报告内含多份快照（`source.snapshot_count > 1`）：本表按**报告**取点而非按快照取点，快照间的差分看 `thread analyze --second-file` 的 `cross_dump` 段。"
                .to_string(),
        );
    }
    if !lock.is_empty() {
        notes.push(
            "锁侧读数全是**计数**而不是时长：`contention_records` 不区分获取阻塞（`MONITOR_ENTER_CONTENTION`）与条件等待（`CONDITION_WAIT`），切这一刀的是锁报告热点榜 v2 的「等待形态 / 含获取阻塞」两列。竞争条数上升只说明「挂在这上面的线程多了」，不说明锁更挤。"
                .to_string(),
        );
    }
    if lock.iter().any(|facts| facts.snapshots > 1) {
        notes.push(
            "有锁报告内含多份快照（`snapshot_count > 1`）：其竞争条数是**跨快照累计**（同一等待关系在 k 份里贡献 k 条），与单快照那份不同分母，两行之间不直接作差。"
                .to_string(),
        );
    }
    if class_trend_rows.len() == CLASS_TREND_TOP_N
        || candidate_trend_rows.len() == CANDIDATE_TREND_TOP_N
    {
        notes.push(format!(
            "走势表按 |Δ| 降序 → 键升序截断：类档留 {CLASS_TREND_TOP_N} 行（截掉 {} 行）、候选留 {CANDIDATE_TREND_TOP_N} 行（截掉 {} 行）。被截掉的档不在本表内，不等于它们没变化；需要全量请用 `memory analyze --baseline` 的 `cross_dump.histogram` 段。",
            class_trends.dropped,
            candidate_trends.dropped
        ));
    }

    TimelineReport {
        points,
        reachability,
        class_trends: class_trend_rows,
        candidate_trends: candidate_trend_rows,
        ordering_basis: basis,
        inputs,
        notes,
        // 由调用方按回执数最终定档
        exit_code: ExitCode::Success,
    }
}

/// 逐份读数的不可达占比（千分比整数，与算法层同一口径）。
fn permille(unreachable: u64, total: u64) -> Option<u32> {
    if total == 0 {
        return None;
    }
    Some(u32::try_from((u128::from(unreachable) * 1000) / u128::from(total)).unwrap_or(u32::MAX))
}

/// 键 → 与份数同长的读数序列。用 `BTreeMap` 保证同输入同输出逐字节可复现。
fn series_table(memory: &[MemoryFacts], of: impl Fn(&MemoryFacts) -> &[(String, u64)]) -> Series {
    let mut table: BTreeMap<String, Vec<Option<u64>>> = BTreeMap::new();
    for (slot, facts) in memory.iter().enumerate() {
        for (key, value) in of(facts) {
            let row = table
                .entry(key.clone())
                .or_insert_with(|| vec![None; memory.len()]);
            row[slot] = Some(*value);
        }
    }
    table
}

type Series = BTreeMap<String, Vec<Option<u64>>>;

/// 走势表截断后的产物：留下的行 + 被截掉的行数（截断必须能报数，不静默）。
struct Ranked {
    rows: Vec<TrendRow>,
    dropped: usize,
}

/// 候选走势：匹配键折成 `启发式 / 类名 / 路径签名` 三段可读标签。
fn candidate_rows(memory: &[MemoryFacts]) -> Ranked {
    let mut table: Series = BTreeMap::new();
    for (slot, facts) in memory.iter().enumerate() {
        for (key, value) in &facts.candidates {
            let label = format!(
                "{} / {} / {:016x}",
                key.heuristic,
                key.class_name
                    .clone()
                    .unwrap_or_else(|| "(类名未解析)".to_string()),
                key.root_path_signature_hash
            );
            let row = table
                .entry(label)
                .or_insert_with(|| vec![None; memory.len()]);
            row[slot] = Some(*value);
        }
    }
    rank_rows(table, CANDIDATE_TREND_TOP_N)
}

/// 序列 → 走势行：只留有两个以上读数的键，按 |Δ| 降序 → 键升序截断。
fn rank_rows(table: Series, limit: usize) -> Ranked {
    let mut rows: Vec<TrendRow> = table
        .into_iter()
        .filter_map(|(key, series)| {
            let observed: Vec<u64> = series.iter().copied().flatten().collect();
            if observed.len() < 2 {
                return None;
            }
            let delta = delta_signed(observed[0], observed[observed.len() - 1]);
            Some(TrendRow {
                key,
                trend: timeline::trend_of(&observed).label(),
                delta_signed: Some(delta),
                truncated_input: series.iter().any(Option::is_none),
                series,
            })
        })
        .collect();
    rows.sort_by(|left, right| {
        let magnitude = |row: &TrendRow| row.delta_signed.unwrap_or(0).unsigned_abs();
        magnitude(right)
            .cmp(&magnitude(left))
            .then_with(|| left.key.cmp(&right.key))
    });
    let dropped = rows.len().saturating_sub(limit);
    rows.truncate(limit);
    Ranked { rows, dropped }
}

/// 带方向的末点−首点；两个 u64 直接相减会在回落时下溢，先走 i128 再饱和。
fn delta_signed(first: u64, last: u64) -> i64 {
    let exact = i128::from(last) - i128::from(first);
    i64::try_from(exact).unwrap_or(if exact > 0 { i64::MAX } else { i64::MIN })
}

/// 不可达占比走势（复用算法层同一函数与内存报告的同一段形状）。
fn reachability_section(memory: &[MemoryFacts]) -> Option<ReachabilityTrendSection> {
    if memory.len() < 2 {
        return None;
    }
    let samples: Vec<timeline::ReachabilitySample<'_>> = memory
        .iter()
        .map(|facts| timeline::ReachabilitySample {
            label: facts.source.as_str(),
            total_nodes: facts.total_nodes,
            unreachable_nodes: facts.unreachable_nodes,
            reachable_bytes: facts.reachable_bytes,
        })
        .collect();
    Some(ReachabilityTrendSection::from(
        &timeline::reachability_trend(&samples),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memory_json(ts: Option<u64>, file: &str, session: u64, unreachable: u64) -> String {
        let stamp = ts.map_or_else(String::new, |value| {
            format!("\"header_timestamp_ms\":{value},")
        });
        format!(
            r#"{{"kind":"{MEMORY_KIND}","schema_version":4,{stamp}
"file":"{file}",
"parse":{{"records":1}},
"graph":{{"node_count":1000,"edge_count":1,"root_count":1,"policy":"STRONG_ONLY","verdict":"OK"}},
"dominator":{{"reachable_nodes":140,"unreachable_nodes":{unreachable},"dangling_edges":0,"super_root_retained":4096,"retained_excl_arrays_root":4096,"verdict":"OK"}},
"top_classes":[{{"class_idx":7,"class_name":"com.demo.Session","instance_count":{session},"shallow_sum":100,"retained_sum":200,"retained_by_idom":180}},
                {{"class_idx":9,"class_name":null,"instance_count":5,"shallow_sum":10,"retained_sum":20,"retained_by_idom":20}}],
"big_objects":[],"big_collections":[],"classloader_retained":[],
"leak_candidates":[{{"heuristic":"DominatedRetained","confidence":"MEDIUM","obj_id":42,"retained_bytes":5000,"reason":"r","disproof":"d","path":{{"target_obj_id":42,"length":2,"terminated":"ReachedTarget","unreachable":false,"alternate_shortest":0,"hops":[{{"from_label":"SUPER_ROOT","to_label":"com.demo.Holder@11","strength":"STRONG","root_kind":"THREAD"}}]}}}}],
"strength_counts":{{}},
"caveats":[],"exit_code":"SUCCESS"}}"#
        )
    }

    fn thread_json(file: &str, blocks: usize) -> String {
        format!(
            r#"{{"kind":"{THREAD_KIND}","schema_version":2,
"source":{{"file":"{file}","snapshot_count":1,"thread_blocks":{blocks},"distinct_threads":{blocks},"duplicate_names":0,"jdk_major":21,"pid":null,"lock_count":0,"lock_event_count":0,"ownable_sections":0,"ownable_entries":0,"ownable_is_gap":false,"ownable_absent_reason":null,"jvm_declared_deadlock_sections":0,"jvm_declared_deadlock_total":null,"event_source_counts":[],"normalized_events":0,"unsupported_line_count":0,"unattributed_line_count":0,"wait_event_count":0,"hold_event_count":0,"wait_without_declared_holder":0,"identity_conflicts":0,"normalization_completeness":"FULL","normalization_grade_ceiling":"CANDIDATE"}},
"lifecycle":{{"single_snapshot":true,"before_threads":0,"after_threads":0,"window_ms":null,"state_changed":0,"unchanged":0,"appeared":0,"vanished":0,"ambiguous_name":0,"creation_unobserved":0,"partial_at_start":0,"absence_derived_terminations":0,"observation_and_inference_separated":true,"ambiguous_transitions_are_unpaired":true,"state_counts":[],"transitions":[]}},
"virtual_threads":{{"observed":false,"count":0,"support":"NOT_APPLICABLE","detail":"无"}},
"pools":{{"rows":[],"ungrouped":0,"ungrouped_by_component":[]}},
"deadlock":{{"candidates":[],"scanned_edges":0,"rejected":[]}},
"disclaimers":[],"confidence_limit":"MEDIUM","partial":false,"notes":[],"exit_code":"SUCCESS"}}"#
        )
    }

    fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, text).expect("写入临时 JSON");
        path
    }

    /// 锁侧产物的最小形状：投影面只声明时间轴要用的那几个字段，多一个都不写。
    fn lock_json(
        file: &str,
        locks: usize,
        records: usize,
        waiters: usize,
        snapshots: usize,
    ) -> String {
        format!(
            r#"{{"kind":"{LOCK_KIND}","schema_version":2,"source_file":"{file}",
"snapshot_count":{snapshots},
"contention":{{"records":{records},"hotspots":[{{"lock":"a","distinct_waiters":{waiters}}}]}},
"graph":{{"lock_count":{locks}}}}}"#
        )
    }

    /// 4 份现场形状：时刻乱序传入，本层必须按文件头时刻排而不是按入参序。
    #[test]
    fn four_dumps_order_by_header_time_not_by_argument_order() {
        let dir = tempfile::tempdir().expect("临时目录");
        let a = write(
            dir.path(),
            "z-last.json",
            &memory_json(Some(400), "d4.hprof", 9_616, 450),
        );
        let b = write(
            dir.path(),
            "a-first.json",
            &memory_json(Some(100), "d1.hprof", 120, 860),
        );
        let c = write(
            dir.path(),
            "m-mid.json",
            &memory_json(Some(300), "d3.hprof", 7_000, 400),
        );
        let report = TimelineService::new()
            .aggregate(&TimelineOptions {
                memory: vec![a, b, c],
                thread: Vec::new(),
                lock: Vec::new(),
            })
            .expect("聚合成功");
        assert_eq!(report.ordering_basis, "HEADER_TIMESTAMP");
        let labels: Vec<Option<u64>> = report
            .points
            .iter()
            .map(|point| point.captured_at_ms)
            .collect();
        assert_eq!(labels, vec![Some(100), Some(300), Some(400)]);
        assert_eq!(report.exit_code, ExitCode::Success);
        // 现场那条：Session 120 → 7000 → 9616 单调上升
        let session = report
            .class_trends
            .iter()
            .find(|row| row.key == "com/demo/Session")
            .expect("类档走势含 Session");
        assert_eq!(session.trend, "MONOTONIC_INCREASING");
        assert_eq!(session.delta_signed, Some(9_496));
        assert!(!session.truncated_input, "三份都在榜，不算截断");
        // 不可达占比 86% → 40% → 45%：有升有降
        let reach = report.reachability.expect("三份输入的占比走势必须产出");
        assert_eq!(reach.points.len(), 3);
        assert_eq!(reach.points[0].unreachable_permille, Some(860));
        assert_eq!(reach.unreachable_trend, "FLUCTUATING");
    }

    /// 类名解析不出来的档不参与配对（伪造 join 键比漏一档更糟）。
    #[test]
    fn unnamed_classes_never_join() {
        let dir = tempfile::tempdir().expect("临时目录");
        let report = TimelineService::new()
            .aggregate(&TimelineOptions {
                memory: vec![
                    write(
                        dir.path(),
                        "1.json",
                        &memory_json(Some(1), "d1.hprof", 10, 10),
                    ),
                    write(
                        dir.path(),
                        "2.json",
                        &memory_json(Some(2), "d2.hprof", 20, 10),
                    ),
                ],
                thread: Vec::new(),
                lock: Vec::new(),
            })
            .expect("聚合成功");
        assert!(
            report
                .class_trends
                .iter()
                .all(|row| row.key != "(类名未解析)"),
            "无名列被配上了：{:?}",
            report.class_trends
        );
    }

    /// 混入线程输入 ⇒ 整表退到 FILE_NAME，且两块不混排。
    #[test]
    fn a_thread_input_forces_the_fallback_axis_and_keeps_the_blocks_separate() {
        let dir = tempfile::tempdir().expect("临时目录");
        let report = TimelineService::new()
            .aggregate(&TimelineOptions {
                memory: vec![
                    write(
                        dir.path(),
                        "m2.json",
                        &memory_json(Some(900), "d2.hprof", 30, 10),
                    ),
                    write(
                        dir.path(),
                        "m1.json",
                        &memory_json(Some(100), "d1.hprof", 10, 20),
                    ),
                ],
                thread: vec![write(dir.path(), "t1.json", &thread_json("td.txt", 312))],
                lock: Vec::new(),
            })
            .expect("聚合成功");
        assert_eq!(report.ordering_basis, "FILE_NAME");
        let domains: Vec<&str> = report.points.iter().map(|p| p.domain).collect();
        assert_eq!(domains, vec!["MEMORY", "MEMORY", "THREAD"]);
        assert_eq!(report.memory_count(), 2);
        assert_eq!(report.thread_count(), 1);
        // 线程点的内存侧读数必须是 None，不能排成 0
        let thread = report.points.last().expect("线程点");
        assert_eq!(thread.unreachable_nodes, None);
        assert_eq!(thread.captured_at_ms, None);
        assert!(thread.thread_blocks == Some(312));
        assert!(report.notes.iter().any(|note| note.contains("命名的巧合")));
    }

    /// 坏输入必须点名，且退出码降到 PARTIAL_SUCCESS（17）。
    #[test]
    fn a_broken_input_is_named_and_the_run_is_partial() {
        let dir = tempfile::tempdir().expect("临时目录");
        let good = write(
            dir.path(),
            "good.json",
            &memory_json(Some(1), "d1.hprof", 5, 5),
        );
        let bad = write(dir.path(), "bad.json", "{\"kind\":\"jpa-gc-report\"}");
        let report = TimelineService::new()
            .aggregate(&TimelineOptions {
                memory: vec![good, bad.clone(), dir.path().join("missing.json")],
                thread: Vec::new(),
                lock: Vec::new(),
            })
            .expect("坏输入不是整体失败");
        assert_eq!(report.exit_code, ExitCode::PartialSuccess);
        assert_eq!(report.points.len(), 1);
        assert_eq!(report.inputs.len(), 3);
        let named = report.inputs.iter().filter(|row| !row.ok).count();
        assert_eq!(named, 2, "两份坏输入都要点名：{:?}", report.inputs);
        assert!(report
            .inputs
            .iter()
            .any(|row| !row.ok && row.path == bad.display().to_string()));
        assert!(report
            .inputs
            .iter()
            .any(|row| !row.ok && row.detail.contains("jpa-gc-report")));
        assert!(report
            .inputs
            .iter()
            .any(|row| !row.ok && row.detail.contains("读不到该文件")));
    }

    /// 一份都读不出来时是数据不完整，不是「时间轴上没有点」。
    #[test]
    fn all_inputs_unreadable_is_data_incomplete() {
        let dir = tempfile::tempdir().expect("临时目录");
        let report = TimelineService::new()
            .aggregate(&TimelineOptions {
                memory: vec![write(dir.path(), "junk.json", "not json at all")],
                thread: Vec::new(),
                lock: Vec::new(),
            })
            .expect("仍然出一份报告");
        assert!(report.points.is_empty());
        assert_eq!(report.exit_code, ExitCode::DataIncomplete);
    }

    #[test]
    fn no_input_at_all_is_a_usage_error() {
        let err = TimelineService::new()
            .aggregate(&TimelineOptions::default())
            .expect_err("空输入必须报错");
        assert_eq!(err.exit_code(), ExitCode::UsageError);
        assert!(
            err.summary().contains("已分析 JSON"),
            "话术要说清吃什么：{}",
            err.summary()
        );
    }

    /// 空档序列：走势照现有读数算，但 truncated_input 必须为真。
    #[test]
    fn a_gap_is_shown_as_a_gap_not_as_zero() {
        let dir = tempfile::tempdir().expect("临时目录");
        // 第 2 份的 Session 实例数写成 0 会被读成「归零」；这里改成整档缺用来验空档
        let third = memory_json(Some(3), "d3.hprof", 9_616, 10).replace(
            "\"class_name\":\"com.demo.Session\"",
            "\"class_name\":\"com.demo.Other\"",
        );
        let report = TimelineService::new()
            .aggregate(&TimelineOptions {
                memory: vec![
                    write(
                        dir.path(),
                        "1.json",
                        &memory_json(Some(1), "d1.hprof", 10, 10),
                    ),
                    write(
                        dir.path(),
                        "2.json",
                        &memory_json(Some(2), "d2.hprof", 40, 10),
                    ),
                    write(dir.path(), "3.json", &third),
                ],
                thread: Vec::new(),
                lock: Vec::new(),
            })
            .expect("聚合成功");
        let row = report
            .class_trends
            .iter()
            .find(|row| row.key == "com/demo/Session")
            .expect("Session 走势在表内");
        assert_eq!(row.series, vec![Some(10), Some(40), None]);
        assert!(row.truncated_input, "有空档必须标注");
        assert_eq!(row.delta_signed, Some(30), "Δ 只在现有读数间作差");
    }

    /// 锁报告进时间轴（**D-现场 41**）：M3 首版只认内存/线程两域，`jpa-lock-report`
    /// 被当成「不属两域的文档」驳回，四份现场件的锁趋势只能东拼西凑。
    #[test]
    fn a_lock_input_becomes_its_own_block_on_the_timeline() {
        let dir = tempfile::tempdir().expect("临时目录");
        let report = TimelineService::new()
            .aggregate(&TimelineOptions {
                memory: vec![write(
                    dir.path(),
                    "m1.json",
                    &memory_json(Some(100), "d1.hprof", 10, 20),
                )],
                thread: Vec::new(),
                lock: vec![
                    write(dir.path(), "l1.json", &lock_json("td-1.txt", 12, 8, 3, 1)),
                    write(dir.path(), "l2.json", &lock_json("td-2.txt", 18, 16, 7, 2)),
                ],
            })
            .expect("聚合成功");
        let domains: Vec<&str> = report.points.iter().map(|p| p.domain).collect();
        assert_eq!(
            domains,
            vec!["MEMORY", "LOCK", "LOCK"],
            "锁块自成一段，不与内存块混排"
        );
        assert_eq!(report.lock_input_count(), 2);
        // 锁报告不含采集时刻 ⇒ 即使内存侧全有时间也必须退回文件名轴
        assert_eq!(report.ordering_basis, "FILE_NAME");
        let second = &report.points[2];
        assert_eq!(
            (
                second.lock_count,
                second.contention_records,
                second.hotspot_locks,
                second.max_distinct_waiters
            ),
            (Some(18), Some(16), Some(1), Some(7)),
            "四个锁读数必须各自回指到那份 JSON 的同名字段"
        );
        assert_eq!(second.captured_at_ms, None, "不拿文件 mtime 冒充采集时刻");
        // 内存行的锁侧必须是 None，不能排成 0
        assert_eq!(report.points[0].lock_count, None);
        // 三份输入都进了回执且都 ok，顺序按入参：内存 → 锁1 → 锁2
        let receipted: Vec<(&str, bool)> = report
            .inputs
            .iter()
            .map(|row| (row.domain, row.ok))
            .collect();
        assert_eq!(
            receipted,
            vec![("MEMORY", true), ("LOCK", true), ("LOCK", true)]
        );
        assert_eq!(report.exit_code, ExitCode::Success);
        assert!(
            report
                .notes
                .iter()
                .any(|note| note.contains("不区分获取阻塞")),
            "锁条数的语义边界必须说话：{:?}",
            report.notes
        );
        assert!(
            report.notes.iter().any(|note| note.contains("跨快照累计")),
            "有一份锁报告含 2 份快照，条数不同分母必须披露：{:?}",
            report.notes
        );
    }

    /// 锁报告读不出时同样点名，且不会被当成「没有锁问题」。
    #[test]
    fn an_unreadable_lock_input_is_named_not_dropped() {
        let dir = tempfile::tempdir().expect("临时目录");
        let report = TimelineService::new()
            .aggregate(&TimelineOptions {
                memory: Vec::new(),
                thread: Vec::new(),
                lock: vec![
                    write(dir.path(), "l1.json", &lock_json("td-1.txt", 12, 8, 3, 1)),
                    write(dir.path(), "wrong.json", "{\"kind\":\"jpa-gc-report\"}"),
                ],
            })
            .expect("一份坏输入不是整体失败");
        assert_eq!(report.points.len(), 1);
        assert_eq!(report.exit_code, ExitCode::PartialSuccess);
        let failed = report
            .inputs
            .iter()
            .find(|row| !row.ok)
            .expect("坏输入必须被点名");
        assert_eq!(failed.domain, "LOCK");
        assert!(failed.detail.contains("jpa-gc-report"), "{:?}", failed);
    }
}
