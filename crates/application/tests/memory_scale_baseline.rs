//! D-90 规模基线补账 —— 真实 HPROF 的**六段归因**（内存链产品路径）。
//!
//! # 为什么这份件住 `application` 而不是 `analysis-memory`
//!
//! `architecture_guard.rs` 的禁边遍历取的是 `deps_of(&graph, p, &["normal","dev","build"])`
//! ——**dev-dependency 同样被拦**。所以「同一个文件里既吃 `parser-hprof` 又吃分析层」
//! 在本仓库只有一处合法落点：`application`（它已同时具备 `jpa-data-format`、
//! `jpa-analysis-memory`、`sha2`、`jpa-kernel`，**零 Cargo.toml 改动**）。
//!
//! # 与合成阶梯的分工（`caliber` 列就是这条分界线）
//!
//! * `crates/analysis-memory/tests/resource_budget.rs`：合成档，回答「规模放大时
//!   哪一段先弯」。
//! * 本件：真实档，回答「GD-P10 这一份 17.6 MB 的 dump 里，六段各花了多少」。
//!
//! 两者 `caliber` 不同（真实档走 `parse_memory`/`build_compact`/`streaming-graph`，
//! 合成档另表登记），**永不在同一 series 里对比**（README §9 第 ③ 条）。
//!
//! # 三条测量学防线
//!
//! 1. **同源性闸门**：文件在但流式 sha256 与 `tests/fixtures/hprof/facts.tsv` 不符 ⇒
//!    整行 `verdict=Skipped`，且**不写任何时延数字**（半对半错的表比空表更坏）。
//! 2. **每轮全新解析**：`parser-hprof` 的两遍扫描共享索引，第二遍走
//!    `Budget::new(0)` + `reuse_index()`（`stream.rs:1500-1506`）。同一个 `HprofIndex`
//!    上重复计时，后 N−1 轮跑在降级模式上——数字漂亮但量纲错。故全部 stage
//!    `repeats=1` 并记 `note=single-shot;budget-latch`。
//! 3. **敏感件纪律**：`JPA_SCALE_HPROF` 的路径只喂给 `fs::read`；输出只有
//!    `dataset_id=ext-<sha16>` + 尺寸。**任何输出不得含盘符、机构名、用户名**
//!    （`docs/reports/baseline/` 与 `raw/` 都是 git 跟踪目录）。本文件的失败路径
//!    一律**不 expect/panic 携带路径**——`JpaError` 的 Display 里带着
//!    `options.file.display()`，一次 panic 就把客户现场路径写进 raw 日志。
//!
//! # e2e 与 Σ stage 不同源，因此不作「≥」断言
//!
//! `MemoryService::analyze()` 自带重读 + 重解析（`memory_service.rs:114-139`），
//! 与手工分段不是同一次运行，**不能**拿 `e2e ≥ Σ stage` 当断言。可断言的是
//! **语义等价**：两臂的 node/edge/root/reachable/unreachable 必须逐数相等。
//! 比值只记录不判定。
//!
//! # P1 之后本行的 caliber 是 `streaming-graph`，不是 `analyze_e2e`
//!
//! 旧 `analyze_e2e` caliber 量的是「整份 `bytes.clone()` + 全量 `Vec<ParsedRecord>`
//! 驻留再投影」的流水线；P1 改成「一次读入 + 每批投影即弃」（`GraphSink`）后，输入侧
//! 峰值从 ≈2× 文件大小降为 ≈1× + 紧凑行。**两轮不是同一条流水线**，写进同一 caliber
//! 就是把一次改造读成一次回归，因此本行另起 caliber（README §9 第 ③ 条同一条线）。
//! `stage` 仍叫 `analyze_e2e`：判读件的第 4 条规则按 stage 取 e2e/Σ 比值，换名会让
//! 那条哨兵静默失效。
//!
//! # facts 对账为什么只有 objects 是硬断言
//!
//! `collect_records` 每读到一个 CLASS_DUMP / INSTANCE_DUMP / OBJECT_ARRAY_DUMP /
//! PRIMITIVE_ARRAY_DUMP 就 push 一行对象，与 `hprof-census.py` 的
//! `hprof_object_count` 定义逐字同构 ⇒ **可硬断言**。
//! 边则不同：census 的 `hprof_reference_edge_count` 含 `static_field` 与
//! `class_link` 两档，而 `collect_records` 只从实例字段与对象数组元素取边
//! （`memory_service.rs:619-642`）⇒ 真实差值恒为「census − 本层」，
//! 写成硬断言等于把一个**口径差**当成一次**回归**。因此边数走披露
//! （`note=facts-edges=…;layer-edges=…;gap=…`）+ 两条硬下限（`layer_edges > 0`、
//! `layer_edges <= facts_edges`）——跑空仍然会红，但口径差不再误报。
//! 同一处理也用于 `roots`/`unreachable`：后者的 facts 值来自 Python 参考臂而非本层，
//! 它按**含 `static_field`/`class_link` 的全边集**判可达，而本层边集是它的子集 ⇒
//! 只能断**下界**（`layer_unreachable ≥ census_unreachable`），断等式就是把口径差当回归。
//! GD-P10 h0 实测：census 28 460 vs 本层 48 318，差额 19 858 与被排除的 2 541 条边同源
//! （⇒ **D-401 / D-407**）。本件头注从一开始写的就是「走披露」，而代码里却是一条
//! `assert_eq!`——注释对、实现错，同一形态第二次命中（见 **PD-132**）。
//!
//! # 运行
//!
//! ```text
//! cargo test --offline --release -p jpa-application --test memory_scale_baseline -- --ignored --nocapture --test-threads=1
//! ```
//! 默认只跑仓内 `gd-p10-h0`；外部件需 `JPA_SCALE_HPROF=<path>` 显式指入。
//! **本文件不是门禁**：它产数据，不判定通过与否（D-401 披露仓内只有一个真实量级点）。

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use jpa_analysis_memory::budget::{max_nodes, ANALYSIS_BUDGET_BYTES, BYTES_PER_NODE_CONSERVATIVE};
use jpa_analysis_memory::dominator::{self, DominatorTree};
use jpa_analysis_memory::graph::{self, ObjectGraph};
use jpa_analysis_memory::hotspot;
use jpa_analysis_memory::leak::{self, LeakThresholds};
use jpa_analysis_memory::paths::{self, ExcludedEdges};
use jpa_application::memory_service::{collect_records, MemoryAnalyzeOptions, MemoryService};
use jpa_data_format::{MemorySink, ParseOptions, Parser, ParserInput};
use jpa_domain::memory::ReachabilityPolicy;
use jpa_kernel::CountingGlobalAllocator;
use sha2::{Digest, Sha256};

/// 安装计数分配器：本测试二进制里唯一的分配器，用于 `live_delta_bytes`。
#[global_allocator]
static COUNTER: CountingGlobalAllocator = CountingGlobalAllocator::new();

/// 真实档测量必须独占：`live_bytes()`/`peak_bytes()` 都是进程级量，
/// 与别的测试并行跑会把两者的增量搅在一起。
static MEASURE_SENSITIVE: Mutex<()> = Mutex::new(());

/// 仓内唯一入库的真实 HPROF（`facts.tsv` 的 `h0/jdk21/all` 行）。
const GD_P10_HPROF: &str =
    "tests/fixtures/hprof/GD-P10-jdk21-macos-aarch64-small/raw/heap-jdk21-all.hprof";

/// 冒烟档：8~12 KB 的合成件，只验接线，不进曲线（计划 T3.1 第 3 行）。
const SYNTHETIC_SMOKE_HPROF: &str = "tests/fixtures/hprof/synthetic/synthetic-h0-id8.hprof";

/// 外部件环境变量（opt-in）。路径**绝不**进任何输出列。
const EXT_HPROF_ENV: &str = "JPA_SCALE_HPROF";

/// 真实档的 paths 查询次数。
///
/// 合成档用 100（计划 T2.2），真实档压到 20 是刻意的：
/// `to_root_group_paths` 每次调用都要为 15 档 root 各克隆一次排除集并重建
/// `graph.roots(policy)`，单目标成本远高于合成小图；100 次会把一条对照行
/// 拖成整轮采证的主要耗时，而它**没有产品调用方**（D-402），信息量最低。
const PATH_QUERY_COUNT: usize = 20;

const CSV_HEADER: &str = "captured_at_utc,run_id,dataset_id,caliber,stage,nodes,edges,root_count,\
policy,repeats,median_ms,min_ms,max_ms,live_delta_bytes,peak_bytes,os_rss_bytes,peak_source,\
workers,verdict,note";

fn lock_measurement() -> MutexGuard<'static, ()> {
    MEASURE_SENSITIVE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|parent| parent.parent())
        .expect("workspace 根必须可定位")
        .to_path_buf()
}

fn csv_path() -> PathBuf {
    match std::env::var("JPA_MEM_SCALE_CSV") {
        Ok(raw) => PathBuf::from(raw),
        Err(_) => workspace_root().join("docs/reports/baseline/memory-scale.csv"),
    }
}

/// 采证开口自证落点与全部旋钮（同 `resource_budget.rs` 的同名件，**PD-138**）。
///
/// 只打文件名、且**绝不**打 `JPA_SCALE_HPROF` 的值：那是一条现场路径，进日志就违反
/// `README.md` §9 的敏感信息口径（哨兵 S1 扫的正是盘符与「客户」形态）。
fn announce_knobs(tag: &str) {
    println!(
        "[{tag}] csv_name={} csv_env_overridden={} run_id={} measure={} hprof_set={} ram_bytes_set={}",
        csv_path()
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        std::env::var_os("JPA_MEM_SCALE_CSV").is_some(),
        run_id(),
        measure_enabled(),
        std::env::var(EXT_HPROF_ENV).is_ok_and(|v| !v.is_empty()),
        std::env::var("JPA_MACHINE_RAM_BYTES").is_ok_and(|v| !v.is_empty()),
    );
}

fn measure_enabled() -> bool {
    std::env::var("JPA_PERF_MEASURE").is_ok_and(|value| value == "1")
}

/// `captured_at_utc` 复用产品侧实现（`application → telemetry` 同 crate，合法）。
/// 与合成档那份私有 `civil_from_days` 不是重复真值：那一侧受分层逼迫无法依赖本 crate。
fn utc_stamp() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0);
    jpa_application::telemetry::iso8601_utc(Some(millis))
}

/// `run_id` 由调用方经 env 传入；测试内**不** spawn `git`。
fn run_id() -> String {
    match std::env::var("JPA_RUN_ID") {
        Ok(raw) if !raw.is_empty() => raw,
        _ => format!("{}-manual", utc_stamp().replace(':', "").replace('T', "-")),
    }
}

/// Windows 上 `process_memory()` 直接 `Err(unsupported_probe)` ⇒ RSS 第二源不可得
/// （登记 **D-400**）。取不到就**留空**，不填 0（D-288）。
fn os_rss_bytes() -> Option<u64> {
    jpa_kernel::process_memory()
        .ok()
        .map(|sample| sample.conservative_bytes())
}

// ---------------------------------------------------------------------------
// 行模型与落盘
// ---------------------------------------------------------------------------

/// 一行 CSV 测量记录（列序即 `memory-scale.csv` 表头序，与合成档共用一张表）。
struct Row {
    dataset_id: String,
    caliber: &'static str,
    stage: &'static str,
    nodes: u64,
    edges: u64,
    root_count: u64,
    policy: &'static str,
    median_ms: f64,
    live_delta_bytes: u64,
    peak_bytes: u64,
    workers: u64,
    verdict: &'static str,
    note: String,
}

#[allow(clippy::too_many_arguments)]
fn measured(
    dataset_id: &str,
    caliber: &'static str,
    stage: &'static str,
    nodes: u64,
    edges: u64,
    root_count: u64,
    policy: &'static str,
    median_ms: f64,
    live_delta_bytes: u64,
    note: String,
) -> Row {
    Row {
        dataset_id: dataset_id.to_string(),
        caliber,
        stage,
        nodes,
        edges,
        root_count,
        policy,
        median_ms,
        live_delta_bytes,
        peak_bytes: CountingGlobalAllocator::peak_bytes(),
        workers: 1,
        verdict: "Measured",
        note,
    }
}

/// `Skipped` 行的数值列**留空而不是填 0**（D-288：一张全是 0 的表看不出是取数失败）。
fn skipped(dataset_id: &str, stage: &'static str, reason: &str) -> Row {
    Row {
        dataset_id: dataset_id.to_string(),
        caliber: "parse_memory",
        stage,
        nodes: 0,
        edges: 0,
        root_count: 0,
        policy: "StrongOnly",
        median_ms: 0.0,
        live_delta_bytes: 0,
        peak_bytes: 0,
        workers: 1,
        verdict: "Skipped",
        note: reason.to_string(),
    }
}

fn write_rows(rows: &[Row]) {
    let path = csv_path();
    // `JPA_MEM_SCALE_CSV=nul` 形态：只想要 stdout，不想动仓内文件。
    if path
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case("nul"))
    {
        return;
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("基线目录必须可建");
    }
    let fresh = !path.exists();
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("基线 CSV 必须可写");
    if fresh {
        writeln!(file, "{CSV_HEADER}").expect("表头写入必须成功");
    }
    let captured = utc_stamp();
    let run = run_id();
    let rss = os_rss_bytes().map_or_else(String::new, |value| value.to_string());
    let peak_source = "counting_global_allocator";
    for row in rows {
        // 20 列的表靠数 `{}` 极易串位，因此这里改成「按列 push 再 join」并显式核对
        // 列数：串位写出的行「看起来正常」但列全部错位——最难发现的一类基线污染。
        let known = matches!(row.verdict, "Measured" | "Suspicious");
        let blank = String::new;
        // `note` 里的 ASCII 逗号一律换成 `;`：表头没有带引号字段，一个逗号就把整行推歪。
        let note = row.note.replace(',', ";");
        let median = format!("{:.1}", row.median_ms);
        let os_rss = rss.clone();
        let number = |value: u64| {
            if known {
                value.to_string()
            } else {
                blank()
            }
        };
        let fields: Vec<String> = vec![
            captured.clone(),
            run.clone(),
            row.dataset_id.clone(),
            row.caliber.to_string(),
            row.stage.to_string(),
            number(row.nodes),
            number(row.edges),
            number(row.root_count),
            row.policy.to_string(),
            number(1),
            if known { median.clone() } else { blank() },
            if known { median.clone() } else { blank() },
            if known { median } else { blank() },
            number(row.live_delta_bytes),
            number(row.peak_bytes),
            os_rss,
            peak_source.to_string(),
            number(row.workers),
            row.verdict.to_string(),
            note,
        ];
        assert_eq!(
            fields.len(),
            CSV_HEADER.split(',').count(),
            "写出的列数必须与表头逐一对齐"
        );
        let line = fields.join(",");
        assert_eq!(
            line.split(',').count(),
            CSV_HEADER.split(',').count(),
            "字段里混进了逗号 ⇒ 整行会串位"
        );
        writeln!(file, "{line}").expect("行写入必须成功");
    }
    file.flush().expect("落盘必须完成");
}

// ---------------------------------------------------------------------------
// 档位事实（facts.tsv 是唯一真值来源，代码里不写任何哈希常量）
// ---------------------------------------------------------------------------

/// `tests/fixtures/hprof/facts.tsv` 的一行（tab 分隔，表头见该文件第 1 行）。
#[derive(Debug, Clone)]
struct Facts {
    mode: String,
    jdk: String,
    dump: String,
    bytes: u64,
    sha256: String,
    objects: u64,
    edges: u64,
    roots: u64,
    /// `NOT_MEASURED` 的行（h3/h4）落 `None`，**不得**当 0 用
    unreachable: Option<u64>,
}

fn load_facts() -> Vec<Facts> {
    let path = workspace_root().join("tests/fixtures/hprof/facts.tsv");
    let text = fs::read_to_string(&path).expect("facts.tsv 必须可读（档位事实唯一来源）");
    let mut out = Vec::new();
    for line in text.lines().skip(1) {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 11 {
            continue;
        }
        out.push(Facts {
            mode: cols[0].to_string(),
            jdk: cols[1].to_string(),
            dump: cols[2].to_string(),
            bytes: cols[3].parse().unwrap_or(0),
            sha256: cols[4].to_string(),
            // identifier_size 落在第 6 列（下标 5），本件不消费——它由文件头决定
            objects: cols[6].parse().unwrap_or(0),
            edges: cols[7].parse().unwrap_or(0),
            roots: cols[8].parse().unwrap_or(0),
            unreachable: cols[9].parse::<u64>().ok(),
        });
    }
    assert!(
        !out.is_empty(),
        "facts.tsv 解析出 0 行 ⇒ 同源性闸门会全线空转"
    );
    out
}

/// 流式 sha256 —— 几十 MB~GB 的 dump 整读进内存只为求一个摘要不合理。
fn stream_sha256(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let read = file.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Some(
        hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    )
}

/// 外推「这份尺寸能摊多少节点」用的 **B/对象** 比例。
///
/// 不写魔法数：直接从 facts.tsv 已有的行里取**最小**的 bytes/objects（最坏情况 =
/// 单位字节摊到最多对象），这样保护判定偏保守而不是偏乐观。
fn worst_bytes_per_object(facts: &[Facts]) -> u64 {
    let mut best: Option<u64> = None;
    for row in facts {
        if row.objects == 0 || row.bytes == 0 {
            continue;
        }
        let ratio = row.bytes / row.objects;
        best = Some(best.map_or(ratio, |current: u64| current.min(ratio)));
    }
    best.expect("facts.tsv 至少要有一行能算出 bytes/objects")
}

/// 跑一档前的内存保护：估算峰值超过分析层预算就 **Skipped 而不是真跑**。
///
/// 基线绝不允许把机器 OOM——一次 OOM 会把整轮采证连同门禁产物一起丢掉。
fn fits_analysis_budget(facts: &[Facts], file_bytes: u64) -> Result<u64, String> {
    let per_object = worst_bytes_per_object(facts).max(1);
    let est_nodes = file_bytes / per_object;
    let capacity = max_nodes(ANALYSIS_BUDGET_BYTES, BYTES_PER_NODE_CONSERVATIVE);
    // 输入侧峰值 ≈ 2× 文件大小（`memory_service.rs:136` 的整份克隆）+ 图侧 153 B/节点
    let projected = file_bytes
        .saturating_mul(2)
        .saturating_add((est_nodes as f64 * BYTES_PER_NODE_CONSERVATIVE) as u64);
    if est_nodes > capacity {
        return Err(format!(
            "would-exceed-analysis-budget:est-nodes={est_nodes}>capacity={capacity}"
        ));
    }
    if projected > ANALYSIS_BUDGET_BYTES {
        return Err(format!(
            "would-exceed-analysis-budget:projected={projected}>budget={ANALYSIS_BUDGET_BYTES}"
        ));
    }
    if let Ok(raw) = std::env::var("JPA_MACHINE_RAM_BYTES") {
        let ram: u64 = raw.parse().unwrap_or(0);
        if ram > 0 && projected > ram * 8 / 10 {
            return Err(format!(
                "would-exceed-machine-headroom:projected={projected}>0.8*ram={ram}"
            ));
        }
    }
    Ok(est_nodes)
}

// ---------------------------------------------------------------------------
// 计时基建
// ---------------------------------------------------------------------------

/// 跑一次并返回（毫秒, 观测计数, live 增量）。
///
/// 真实档每段只跑一次：17 MB 的解析重复三轮会把本轮采证拖成几分钟而不增加任何
/// 信息（同一份索引还会被预算锁存污染，见模块头防线 2）。
fn timed<F: FnMut() -> u64>(mut f: F) -> (f64, u64, u64) {
    let before = CountingGlobalAllocator::live_bytes();
    let started = Instant::now();
    let value = f();
    let ms = started.elapsed().as_secs_f64() * 1_000.0;
    let delta = CountingGlobalAllocator::live_bytes().saturating_sub(before);
    (ms, value, delta)
}

/// `ObjectGraph` 没有公开的 `root_count()` getter（只有 `roots(policy)`），
/// 按 CSR 反查会落在计时路径上，因此这里用长度做替身。与合成档同名同口径。
trait RootCount {
    fn root_count(&self) -> u64;
}

impl RootCount for ObjectGraph {
    fn root_count(&self) -> u64 {
        u64::try_from(self.roots(ReachabilityPolicy::StrongOnly).len()).unwrap_or(u64::MAX)
    }
}

/// 取 retained 最大的 `want` 个节点 **下标**（并列取最小 idx，保证跨轮可复现）。
///
/// 返回的是 `idx`（`paths::*` 的入参是 `target_idx: u32`），不是 retained 值本身——
/// 写错成值会让查询目标退化成「retained 值当节点号」，测的是随机节点而非热点节点。
/// 排除超级根（idx=0）：到超级根的最短路径恒为 0 跳，那一条会把整段成本抹平。
fn top_retained_targets(dom: &DominatorTree, graph: &ObjectGraph, want: usize) -> Vec<u32> {
    let mut scored: Vec<(u64, u32)> = (1..graph.node_count())
        .filter(|&idx| dom.dfs_num(idx).is_some())
        .map(|idx| (dom.retained(idx), idx))
        .collect();
    scored.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.truncate(want);
    scored.into_iter().map(|(_, idx)| idx).collect()
}

// ---------------------------------------------------------------------------
// 端到端对照行的观测值
// ---------------------------------------------------------------------------

/// 手工分段与产品入口各自产出的计数（语义等价性断言的两侧）。
#[derive(Debug, Clone, Copy)]
struct Counts {
    nodes: u64,
    edges: u64,
    roots: u64,
    reachable: u64,
    unreachable: u64,
}

/// 一档真实 HPROF 的六段归因结果。
struct StageRun {
    dataset_id: String,
    rows: Vec<Row>,
    staged: Option<Counts>,
    e2e: Option<Counts>,
    /// facts 里宣称的边数（有档位行时才有）
    facts_edges: Option<u64>,
}

// ---------------------------------------------------------------------------
// 六段归因主体
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_lines)]
fn measure_dataset(dataset_id: &str, path: &Path, facts: Option<&Facts>) -> StageRun {
    let mut rows: Vec<Row> = Vec::new();
    let policy = ReachabilityPolicy::StrongOnly;
    let policy_label = "StrongOnly";

    // —— 同源性闸门：不符 ⇒ 整行 Skipped，不落任何时延数字 ——
    let expected_sha = facts.map(|row| row.sha256.clone());
    // 只有需要比对时才摘要：外部件已经算过一次 sha256 来定 `dataset_id`，
    // 再流一遍就是把 1 GB 档的 IO 成本翻倍混进归因表。
    let actual_sha = if expected_sha.is_some() {
        stream_sha256(path)
    } else {
        None
    };
    if let Some(expected) = &expected_sha {
        if actual_sha.as_deref() != Some(expected.as_str()) {
            rows.push(skipped(
                dataset_id,
                "read",
                "sha256-mismatch:该档整行不落时延数字",
            ));
            return StageRun {
                dataset_id: dataset_id.to_string(),
                rows,
                staged: None,
                e2e: None,
                facts_edges: None,
            };
        }
    }
    let file_bytes = match fs::metadata(path) {
        Ok(meta) => meta.len(),
        Err(_) => {
            rows.push(skipped(dataset_id, "read", "file-missing-or-unstatable"));
            return StageRun {
                dataset_id: dataset_id.to_string(),
                rows,
                staged: None,
                e2e: None,
                facts_edges: None,
            };
        }
    };
    if let Err(reason) = fits_analysis_budget(&load_facts(), file_bytes) {
        rows.push(skipped(dataset_id, "read", &reason));
        return StageRun {
            dataset_id: dataset_id.to_string(),
            rows,
            staged: None,
            e2e: None,
            facts_edges: None,
        };
    }

    // —— stage: read ——
    //
    // 计时必须包住 `fs::read` 本身：把 `timed` 套在 `bytes.len()` 上量到的是
    // 一个 O(1) 取长度，整段 IO 成本会从归因表里凭空消失。
    let read_started = Instant::now();
    let read_before = CountingGlobalAllocator::live_bytes();
    let read_outcome = fs::read(path);
    let read_ms = read_started.elapsed().as_secs_f64() * 1_000.0;
    let read_delta = CountingGlobalAllocator::live_bytes().saturating_sub(read_before);
    let bytes = match read_outcome {
        Ok(raw) => raw,
        Err(_) => {
            // 不打印路径（敏感件纪律）
            rows.push(skipped(dataset_id, "read", "fs-read-failed"));
            return StageRun {
                dataset_id: dataset_id.to_string(),
                rows,
                staged: None,
                e2e: None,
                facts_edges: None,
            };
        }
    };
    let read_len = u64::try_from(bytes.len()).expect("usize → u64");
    rows.push(measured(
        dataset_id,
        "parse_memory",
        "read",
        0,
        0,
        0,
        policy_label,
        read_ms,
        read_delta,
        format!("source=fs-read;file_bytes={file_bytes};read_len={read_len}"),
    ));

    let mut parse_options = ParseOptions::default();
    parse_options.memory_limit_bytes = ANALYSIS_BUDGET_BYTES;
    parse_options.max_record_size = parse_options.max_record_size.min(ANALYSIS_BUDGET_BYTES);
    parse_options.max_string_length = parse_options.max_string_length.min(ANALYSIS_BUDGET_BYTES);
    let parser = jpa_data_format::hprof::HprofParser::new();

    // —— stage: parse_total（产品路径 = ParserInput::memory，两遍扫描）——
    let mut sink = MemorySink::new();
    let before_parse = CountingGlobalAllocator::live_bytes();
    let started = Instant::now();
    let memory_outcome = parser.parse(
        ParserInput::memory(bytes.clone()),
        parse_options.clone(),
        &mut sink,
    );
    let parse_total_ms = started.elapsed().as_secs_f64() * 1_000.0;
    let parse_delta = CountingGlobalAllocator::live_bytes().saturating_sub(before_parse);
    let parse_report = match memory_outcome {
        Ok(report) => report,
        Err(_) => {
            // 解析器错误文案可能带输入描述，一律不落盘（防线 3）
            rows.push(skipped(dataset_id, "parse_total", "parse-failed"));
            return StageRun {
                dataset_id: dataset_id.to_string(),
                rows,
                staged: None,
                e2e: None,
                facts_edges: None,
            };
        }
    };
    let records = sink.records();
    drop(bytes);
    rows.push(measured(
        dataset_id,
        "parse_memory",
        "parse_total",
        0,
        0,
        0,
        policy_label,
        parse_total_ms,
        parse_delta,
        format!(
            "两遍扫描;records={};success={};issues={};single-shot;budget-latch",
            records.len(),
            parse_report.counts.success,
            parse_report.issues.len()
        ),
    ));

    // —— stage: parse_pass1（单遍臂，只做成本差分，语义不等价 → **D-404**）——
    let pass1_file = File::open(path).ok().map(|file| {
        let mut stream_sink = MemorySink::new();
        let started = Instant::now();
        let outcome = parser.parse(
            ParserInput::stream(BufReader::new(file)),
            parse_options.clone(),
            &mut stream_sink,
        );
        let ms = started.elapsed().as_secs_f64() * 1_000.0;
        (outcome, ms, stream_sink.records().len())
    });
    let mut pass1_ms = 0f64;
    match &pass1_file {
        Some((Ok(stream_report), ms, stream_records)) => {
            pass1_ms = *ms;
            rows.push(measured(
                dataset_id,
                "parse_stream",
                "parse_pass1",
                0,
                0,
                0,
                policy_label,
                *ms,
                0,
                format!(
                    "cost-only;semantics differ;records={};success={};one_pass=true",
                    stream_records, stream_report.counts.success
                ),
            ));
        }
        Some((Err(_), _, _)) => {
            rows.push(skipped(dataset_id, "parse_pass1", "stream-parse-failed"));
        }
        None => rows.push(skipped(dataset_id, "parse_pass1", "file-reopen-failed")),
    }

    // —— stage: parse_pass2（**派生行** = parse_total − parse_pass1）——
    //
    // 这一行不是实测，是差值：它回答「第二遍索引复用的净成本」。
    // 因为是派生量，note 里显式写 `derived`，判读件不得把它当独立样本求和。
    let pass2_ms = (parse_total_ms - pass1_ms).max(0.0);
    rows.push(measured(
        dataset_id,
        "parse_memory",
        "parse_pass2",
        0,
        0,
        0,
        policy_label,
        pass2_ms,
        0,
        format!(
            "derived=parse_total-parse_pass1;非独立样本;pass2/pass1={:.2}",
            pass2_ms / pass1_ms.max(f64::EPSILON)
        ),
    ));
    drop(pass1_file);

    // —— stage: collect_records ——
    //
    // 这一段必须**边计时边取产物**：三张元组表是后面所有段的输入，重新跑一遍
    // 就把「被归因的那一次」换成了另一次运行（口径污染）。
    let collect_started = Instant::now();
    let collect_before = CountingGlobalAllocator::live_bytes();
    let (objects, edges, roots, classes, loader_stats, _reference_stats) =
        collect_records(&records);
    let collect_ms = collect_started.elapsed().as_secs_f64() * 1_000.0;
    let collect_delta = CountingGlobalAllocator::live_bytes().saturating_sub(collect_before);
    let nodes = u64::try_from(objects.len()).expect("usize → u64");
    let edge_total = u64::try_from(edges.len()).expect("usize → u64");
    let root_total = u64::try_from(roots.len()).expect("usize → u64");
    rows.push(measured(
        dataset_id,
        "parse_memory",
        "collect_records",
        nodes,
        edge_total,
        root_total,
        policy_label,
        collect_ms,
        collect_delta,
        format!(
            "两趟遍历;classes={};loader_stats={:?}",
            classes.len(),
            loader_stats
        ),
    ));

    // —— stage: graph_build ——
    let started = Instant::now();
    let before_graph = CountingGlobalAllocator::live_bytes();
    let graph: ObjectGraph = graph::build_compact(&objects, &edges, &roots, policy);
    let graph_ms = started.elapsed().as_secs_f64() * 1_000.0;
    let graph_delta = CountingGlobalAllocator::live_bytes().saturating_sub(before_graph);
    let graph_nodes = u64::from(graph.node_count());
    let graph_edges = u64::from(graph.edge_count());
    let graph_roots = graph.root_count();
    assert_eq!(
        nodes + 1,
        graph_nodes,
        "build_compact 的节点数必须等于对象数 + 超级根"
    );
    // census 边数与本层边数的差是**口径差**（`static_field` / `class_link` 两档
    // 本层不落边，见 `memory_service.rs:619-642`），写成硬断言会把口径差误报成
    // 回归，因此只进 note 由判读件披露。
    let struct_gap = facts.map_or_else(
        || format!("collect-edges={edge_total};collect-roots={root_total};facts-edges=n/a"),
        |row| {
            format!(
                "collect-edges={edge_total};collect-roots={root_total};facts-edges={};gap={}",
                row.edges,
                row.edges.saturating_sub(edge_total)
            )
        },
    );
    rows.push(measured(
        dataset_id,
        "build_compact",
        "graph_build",
        graph_nodes - 1,
        graph_edges,
        graph_roots,
        policy_label,
        graph_ms,
        graph_delta,
        format!(
            "verdict={:?};dangling={};unresolved={};csr=true;{struct_gap}",
            graph.verdict(),
            graph.dangling_edges,
            graph.unresolved_classes
        ),
    ));

    // —— stage: dominator_build ——
    let started = Instant::now();
    let before_dom = CountingGlobalAllocator::live_bytes();
    let dom = std::hint::black_box(dominator::build(&graph, policy));
    let dom_ms = started.elapsed().as_secs_f64() * 1_000.0;
    let dom_delta = CountingGlobalAllocator::live_bytes().saturating_sub(before_dom);
    let facts_unreach = facts.map_or_else(
        || "n/a".to_string(),
        |row| {
            row.unreachable
                .map_or_else(|| "NOT_MEASURED".to_string(), |v| v.to_string())
        },
    );
    rows.push(measured(
        dataset_id,
        "build_compact",
        "dominator_build",
        graph_nodes - 1,
        graph_edges,
        graph_roots,
        policy_label,
        dom_ms,
        dom_delta,
        format!(
            "reachable={};unreachable={};facts-unreach={facts_unreach};verdict={:?}",
            dom.reachable(),
            dom.unreachable(),
            dom.verdict()
        ),
    ));
    let staged = Some(Counts {
        nodes: graph_nodes - 1,
        edges: graph_edges,
        roots: graph_roots,
        reachable: dom.reachable(),
        unreachable: dom.unreachable(),
    });

    // —— AllReferences 旁证（仅 gd-p10 一档，避免 policy × tier 笛卡尔积）——
    if facts.is_some() {
        let started = Instant::now();
        let graph_all =
            graph::build_compact(&objects, &edges, &roots, ReachabilityPolicy::AllReferences);
        let all_ms = started.elapsed().as_secs_f64() * 1_000.0;
        rows.push(measured(
            dataset_id,
            "build_compact",
            "graph_build",
            u64::from(graph_all.node_count()) - 1,
            u64::from(graph_all.edge_count()),
            u64::try_from(graph_all.roots(ReachabilityPolicy::AllReferences).len())
                .unwrap_or(u64::MAX),
            "AllReferences",
            all_ms,
            0,
            format!(
                "policy 旁证;边差={};强档边={}",
                u64::from(graph_all.edge_count()).abs_diff(graph_edges),
                graph_edges
            ),
        ));
    }

    // —— stage: hotspot ×3 ——
    let (h_ms, h_len, h_delta) =
        timed(|| u64::try_from(hotspot::class_histogram(&graph, &dom).len()).unwrap_or(u64::MAX));
    rows.push(measured(
        dataset_id,
        "build_compact",
        "hotspot_class_histogram",
        graph_nodes - 1,
        graph_edges,
        graph_roots,
        policy_label,
        h_ms,
        h_delta,
        format!("类桶={h_len}"),
    ));
    let (t_ms, t_len, t_delta) =
        timed(|| u64::try_from(hotspot::top_classes(&graph, &dom, 50).len()).unwrap_or(u64::MAX));
    rows.push(measured(
        dataset_id,
        "build_compact",
        "hotspot_top_classes",
        graph_nodes - 1,
        graph_edges,
        graph_roots,
        policy_label,
        t_ms,
        t_delta,
        format!("n=50;返回={t_len}"),
    ));
    let (l_ms, l_len, l_delta) = timed(|| {
        u64::try_from(hotspot::classloader_retained(&graph, &dom, policy).len()).unwrap_or(u64::MAX)
    });
    rows.push(measured(
        dataset_id,
        "build_compact",
        "hotspot_classloader_retained",
        graph_nodes - 1,
        graph_edges,
        graph_roots,
        policy_label,
        l_ms,
        l_delta,
        format!("loader 数={l_len};产品默认 top=20;此处取全量以测成本"),
    ));

    // —— stage: paths ×2（无产品调用方，只登记 **D-402**，不参与下一步决策）——
    let excluded: ExcludedEdges = HashSet::new();
    let targets = top_retained_targets(&dom, &graph, PATH_QUERY_COUNT);
    let q = u64::try_from(targets.len()).expect("usize → u64");
    let (n_ms, n_hits, n_delta) = timed(|| {
        let mut hits = 0u64;
        for &target in &targets {
            let verdict = paths::nearest_path(&graph, target, policy, &excluded);
            hits += u64::from(verdict.path.is_some());
        }
        hits
    });
    rows.push(measured(
        dataset_id,
        "build_compact",
        "paths_nearest",
        graph_nodes - 1,
        graph_edges,
        graph_roots,
        policy_label,
        n_ms,
        n_delta,
        format!("Q={q};命中={n_hits};无产品调用方;D-402"),
    ));
    let (g_ms, g_hits, g_delta) = timed(|| {
        let mut hits = 0u64;
        for &target in &targets {
            let groups = paths::to_root_group_paths(&graph, target, policy, &excluded);
            hits += u64::try_from(groups.len()).unwrap_or(u64::MAX);
        }
        hits
    });
    rows.push(measured(
        dataset_id,
        "build_compact",
        "paths_to_root_group",
        graph_nodes - 1,
        graph_edges,
        graph_roots,
        policy_label,
        g_ms,
        g_delta,
        format!("Q={q};分组命中={g_hits};无产品调用方;D-402"),
    ));
    // `all_paths` 不进真实档：受 `AllPathsOptions::DEFAULT` 的 100 路径 / 32 跳支配，
    // 大档上 DFS 成本由上限而非图规模决定，数字不可解释（同合成档 T2.2 的处置）。

    // —— stage: leak_scan ——
    let thresholds = LeakThresholds::default();
    let (s_ms, s_len, s_delta) =
        timed(|| u64::try_from(leak::scan(&graph, &dom, &thresholds).len()).unwrap_or(u64::MAX));
    rows.push(measured(
        dataset_id,
        "build_compact",
        "leak_scan",
        graph_nodes - 1,
        graph_edges,
        graph_roots,
        policy_label,
        s_ms,
        s_delta,
        format!("H1~H4 同入口;候选={s_len}"),
    ));

    // —— stage: analyze_e2e（产品端到端对照行）——
    let options = MemoryAnalyzeOptions {
        file: path.to_path_buf(),
        policy: Some(policy),
        memory_limit_bytes: ANALYSIS_BUDGET_BYTES,
        ..MemoryAnalyzeOptions::default()
    };
    let service = MemoryService::default();
    let started = Instant::now();
    let e2e_outcome = service.analyze(&options);
    let e2e_ms = started.elapsed().as_secs_f64() * 1_000.0;
    let stage_sum: f64 = rows
        .iter()
        .filter(|row| row.verdict == "Measured")
        .map(|row| row.median_ms)
        .sum();
    let mut e2e = None;
    match e2e_outcome {
        Ok(report) => {
            // `GraphSummary::node_count` 含超级根；减 1 后才能与 `graph_build` 行的
            // `nodes` 列同口径对比（差 1 会在小档上把增长指数拟歪）。
            e2e = Some(Counts {
                nodes: u64::from(report.graph.node_count) - 1,
                edges: u64::from(report.graph.edge_count),
                roots: u64::from(report.graph.root_count),
                reachable: report.dominator.reachable_nodes,
                unreachable: report.dominator.unreachable_nodes,
            });
            rows.push(measured(
                dataset_id,
                // P1：新流水线的专属 caliber，与历史 `analyze_e2e` 数字不同 series。
                "streaming-graph",
                "analyze_e2e",
                u64::from(report.graph.node_count) - 1,
                u64::from(report.graph.edge_count),
                u64::from(report.graph.root_count),
                policy_label,
                e2e_ms,
                0,
                format!(
                    "e2e/stage-sum={:.2};无整份 clone;解析按批投影即弃",
                    e2e_ms / stage_sum.max(f64::EPSILON)
                ),
            ));
        }
        Err(_) => rows.push(skipped(
            dataset_id,
            "analyze_e2e",
            "service-error;详情不落盘",
        )),
    }

    // 空跑硬断言（防空跑：真实档的结构证据在这里，`objects` 的 facts 对账在调用侧）
    assert!(
        graph_nodes > 1,
        "{dataset_id}: 图只有超级根 ⇒ 建图跑空，本轮所有时延数字无意义"
    );
    assert!(
        graph_edges > 0,
        "{dataset_id}: edge_count=0 ⇒ 边表没落进 CSR，支配树与 paths 全是空转"
    );
    assert!(
        dom.reachable() > 0,
        "{dataset_id}: reachable=0 ⇒ policy 或 root 标记失效"
    );

    StageRun {
        dataset_id: dataset_id.to_string(),
        rows,
        staged,
        e2e,
        facts_edges: facts.map(|row| row.edges),
    }
}

/// 先落盘、后断言：断言红的时候数据仍然在表里，判读件能看到「差在哪」而不是只看到红。
fn commit_and_reconcile(run: &StageRun, facts: Option<&Facts>) {
    if !run.rows.iter().any(|row| row.verdict == "Measured") {
        // 全是 Skipped：仍然落一行不写，但**必须**保证表头存在
        write_rows(&[]);
        return;
    }
    write_rows(&run.rows);
    let staged = run.staged.expect("有 Measured 行就必须有 staged 计数");
    // —— 语义等价：手工分段必须复现产品入口的五个计数 ——
    if let Some(e2e) = run.e2e {
        assert_eq!(
            e2e.nodes, staged.nodes,
            "{}: 手工分段 node_count={} 与产品入口 {} 不一致",
            run.dataset_id, staged.nodes, e2e.nodes
        );
        assert_eq!(
            e2e.edges, staged.edges,
            "{}: 手工分段 edge_count={} 与产品入口 {} 不一致",
            run.dataset_id, staged.edges, e2e.edges
        );
        assert_eq!(
            e2e.roots, staged.roots,
            "{}: 手工分段 root_count={} 与产品入口 {} 不一致",
            run.dataset_id, staged.roots, e2e.roots
        );
        assert_eq!(
            e2e.reachable, staged.reachable,
            "{}: 手工分段 reachable={} 与产品入口 {} 不一致",
            run.dataset_id, staged.reachable, e2e.reachable
        );
        assert_eq!(
            e2e.unreachable, staged.unreachable,
            "{}: 手工分段 unreachable={} 与产品入口 {} 不一致",
            run.dataset_id, staged.unreachable, e2e.unreachable
        );
    }
    // —— facts 对账：objects / unreachable 硬断言，边数走披露（理由见模块头）——
    if let Some(row) = facts {
        assert_eq!(
            staged.nodes, row.objects,
            "{}: facts.tsv 宣称 objects={} 实测 {} ⇒ 夹具与事实表不同源",
            run.dataset_id, row.objects, staged.nodes
        );
        let census_edges = run.facts_edges.unwrap_or(row.edges);
        assert!(
            staged.edges <= census_edges,
            "{}: 本层边数 {} 大于 census 边数 {}，口径包含关系被破坏",
            run.dataset_id,
            staged.edges,
            census_edges
        );
        assert!(staged.edges > 0, "{}: 本层边数为 0", run.dataset_id);
        assert!(
            staged.roots <= row.roots,
            "{}: 图内 root 节点数 {} 大于 root 记录数 {}（去重后不可能变大）",
            run.dataset_id,
            staged.roots,
            row.roots
        );
        // `reachable` 含超级根、`unreachable` 不含（`dominator.rs:128-129`），
        // 两者之和恒等于 `node_count()` = 对象数 + 1。
        assert_eq!(
            staged.reachable + staged.unreachable,
            staged.nodes + 1,
            "{}: 支配树可达/不可达分区不自洽",
            run.dataset_id
        );
        // **census 的 `unreachable` 与本层不同口径，不得硬断相等**（第 1 轮实测证伪）。
        // `facts.tsv` 的 28 460 出自 Python 参考臂，它按全引用 + 含 `static_field`/`class_link`
        // 判可达；而本层只落 `instance_field`/`object_array` 两档边（即上段的 gap 披露），
        // 边集是 census 的子集 ⇒ 判为不可达的只会**更多不会更少**。
        // 实测 48 318 − 28 460 = 19 858，正是被排除的那 2 541 条边所维持的可达性。
        // 因此这里断**下界**，差额已由 `dominator_build` 行的 `facts-unreach=`  note 披露
        // ⇒ **D-401 / D-407**（同一个口径差的两个侧面）。
        if let Some(expected) = row.unreachable {
            assert!(
                staged.unreachable >= expected,
                "{}: 本层 unreachable={} 小于 census {} ⇒ 边集包含关系被破坏，口径假设不成立",
                run.dataset_id,
                staged.unreachable,
                expected
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 敏感串哨兵（本文件内的第一道；判读件里的第二道）
// ---------------------------------------------------------------------------

/// `rows` 的任何字段都不得含外部件路径本身，也不得含 `X:\` / `X:/` 形态的盘符。
///
/// 这条断言是**必须**的：`raw/` 与 `docs/reports/baseline/` 都是 git 跟踪目录，
/// 一次 `println!` 或一次 panic 文案就能把客户机构名永久留在历史里。
fn find_sensitive_text(rows: &[Row], forbidden: Option<&str>) -> Option<String> {
    for row in rows {
        let haystack = format!("{}{}{}", row.dataset_id, row.stage, row.note);
        if let Some(path) = forbidden {
            let needle = path.to_lowercase();
            if haystack.to_lowercase().contains(&needle) {
                return Some("外部件路径原样出现在输出列".to_string());
            }
        }
        let chars: Vec<char> = haystack.chars().collect();
        for window in chars.windows(3) {
            if window[0].is_ascii_alphabetic()
                && window[1] == ':'
                && matches!(window[2], '\\' | '/')
            {
                return Some(format!("盘符形态 {}", window.iter().collect::<String>()));
            }
        }
    }
    None
}

fn assert_no_sensitive_text(rows: &[Row], forbidden: Option<&str>) {
    if let Some(offender) = find_sensitive_text(rows, forbidden) {
        panic!("敏感件防线破：{offender}");
    }
}

/// 从 sha256 取前 16 位做数据集标识（披露身份，不披露位置）。
fn short_id(sha: &str) -> String {
    format!("ext-{}", sha.chars().take(16).collect::<String>())
}

// ---------------------------------------------------------------------------
// 用例
// ---------------------------------------------------------------------------

/// 冒烟：**不 ignore**，验接线（fixture 在、解析跑通、表头在、断言面生效）。
///
/// 未设 `JPA_PERF_MEASURE=1` 时只确保表头，不写测量行——防「一次普通 `cargo test`
/// 就把基线表污染上一批 8 KB 档的噪声数字」。
#[test]
fn real_hprof_chain_is_wired() {
    let _guard = lock_measurement();
    announce_knobs("smoke");
    let path = workspace_root().join(SYNTHETIC_SMOKE_HPROF);
    let run = measure_dataset("synthetic-h0-id8", &path, None);
    assert_no_sensitive_text(&run.rows, None);
    let measured_rows = run
        .rows
        .iter()
        .filter(|row| row.verdict == "Measured")
        .count();
    // 13 个必产行：read / parse_total / parse_pass1 / parse_pass2 / collect_records /
    // graph_build / dominator_build / hotspot×3 / paths×2 / leak_scan。
    // analyze_e2e 在小合成件上可能因图过简而 Err，故不计入下限。
    assert!(
        measured_rows >= 12,
        "接线冒烟应至少产出 12 行 Measured，实得 {measured_rows}：{:?}",
        run.rows
            .iter()
            .map(|row| (row.stage, row.verdict))
            .collect::<Vec<_>>()
    );
    let staged = run.staged.expect("冒烟必须建出图");
    assert!(staged.nodes > 0, "冒烟档节点数为 0 ⇒ 夹具没被解析");
    if measure_enabled() {
        write_rows(&run.rows);
    } else {
        write_rows(&[]);
    }
}

/// GD-P10 主臂：仓内唯一入库的真实 HPROF（登记 **D-401**：只有一个量级点）。
#[test]
#[ignore = "D-90 规模曲线基线，由 scripts/baseline.sh 的 mem 步骤调用"]
fn gd_p10_h0_six_stage_attribution() {
    let _guard = lock_measurement();
    announce_knobs("gd");
    let facts = load_facts();
    let row = facts
        .iter()
        .find(|item| item.mode == "h0" && item.jdk == "jdk21" && item.dump == "all")
        .expect("facts.tsv 必须含 h0/jdk21/all 行（GD-P10 主臂）");
    let path = workspace_root().join(GD_P10_HPROF);
    assert!(path.exists(), "GD-P10 主臂缺失：{GD_P10_HPROF}");
    let run = measure_dataset("gd-p10-h0", &path, Some(row));
    assert_no_sensitive_text(&run.rows, None);
    commit_and_reconcile(&run, Some(row));
    // 同代码两轮的噪声披露：Σ stage 与 e2e 的比值只记录，不判定（见 analyze_e2e 行）
    let sum: f64 = run
        .rows
        .iter()
        .filter(|item| item.verdict == "Measured" && item.stage != "analyze_e2e")
        .map(|item| item.median_ms)
        .sum();
    println!("gd-p10-h0: Σ stage_ms={sum:.1}");
}

/// 外部件臂（opt-in）：`JPA_SCALE_HPROF` 指向的本机大 dump。
///
/// 未设该变量 ⇒ 写 `verdict=Skipped,note=env-not-set` 而不是不写行——
/// 「这一档没数据」与「这一档没跑」在表里必须可区分（D-288）。
#[test]
#[ignore = "D-90 规模曲线基线，由 scripts/baseline.sh 的 mem 步骤调用"]
fn ext_hprof_six_stage_attribution() {
    let _guard = lock_measurement();
    announce_knobs("ext");
    let raw = match std::env::var(EXT_HPROF_ENV) {
        Ok(value) if !value.is_empty() => value,
        _ => {
            write_rows(&[skipped("ext", "read", "env-not-set:JPA_SCALE_HPROF")]);
            println!("ext 档未启用（env-not-set）");
            return;
        }
    };
    let path = PathBuf::from(&raw);
    // dataset_id 只由摘要派生，路径本身不进任何输出
    let Some(sha) = stream_sha256(&path) else {
        write_rows(&[skipped("ext", "read", "ext-file-unreadable")]);
        println!("ext 档不可读 ⇒ Skipped");
        return;
    };
    let dataset_id = short_id(&sha);
    let size = fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
    println!("dataset_id={dataset_id} size={size}");
    let run = measure_dataset(&dataset_id, &path, None);
    assert_no_sensitive_text(&run.rows, Some(&raw));
    commit_and_reconcile(&run, None);
}

/// 敏感串防线的自证：哨兵确实会红（否则它只是一句注释）。
///
/// 走 `find_*` 而不是 `catch_unwind`：后者会把 panic 文案打进每一份 CI 日志。
#[test]
fn sensitive_sentinel_rejects_a_drive_letter() {
    let leaky = skipped("ext-deadbeef", "read", "泄露 F:\\客户现场\\dump.hprof");
    assert!(
        find_sensitive_text(&[leaky], None).is_some(),
        "哨兵对盘符形态不报警 ⇒ 防线是假的"
    );
    let clean = skipped("ext-deadbeef", "read", "sha256-mismatch");
    assert!(find_sensitive_text(&[clean], Some("/srv/jpa/heap.hprof")).is_none());
}
