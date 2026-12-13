//! D-90 规模曲线基线 —— 内存分析链的**合成阶梯**（WP-P5-005 §6 点名的欠账件）。
//!
//! # 这个文件为什么必须存在
//!
//! P5 出口的 `WP-P5-005/README.md` §6 逐字记着 D-90 缺三件实测：**峰值随对象数/边数
//! 的增长曲线**、**超预算三态**、**并行分片 1/2/4/8 的不变性**。三条都不是正确性问题
//! ——`golden_*.rs` 全绿也回答不了「下一个优化该花在哪」。所以本文件不判定快慢，
//! 只把六段链路的**成本归因**落成可 diff 的 CSV 行。
//!
//! # 三条口径纪律（写在这里而不是埋在注释里）
//!
//! 1. **`caliber` 列区分两条建图入口，两口径的行永不同 series 对比**：`build` 吃
//!    `HeapObject` 迭代器（每个含 UUIDv7 `ObjectRefId`，`kernel-types.csv` 实测
//!    ≈995 ns/个），千万档用它测到的是 UUID 分配而不是图布局；`build_compact` 吃四元组。
//!    **实现时发现 `graph.rs:447-448` 的文档与现状不符**：那里逐字写着「产品路径
//!    **必须**走 [`jpa_analysis_memory::graph::build`]」，但内存链唯一的产品入口
//!    `memory_service.rs:148` 调的是 `build_compact`，而 `build` 在全仓 `crates/*/src`
//!    里**零调用方**（与 **D-402** 的 `paths` 同族）。因此本文件的 `build` 行量的是
//!    **库能力而非产品路径**，`build_compact` 行才是产品口径（登记 **D-403**）。
//! 2. **绝对毫秒不参与判定，只用比值与量级**：本文件没有 criterion（`--offline` 拿不到，
//!    且 P4 已裁定不引新依赖），同代码两轮实测差 1.17×~1.27× 是既有证据
//!    （`docs/reports/baseline/README.md` §4）。
//! 3. **合成与真件不同源**：真实 HPROF 链住在
//!    `crates/application/tests/memory_scale_baseline.rs`——`analysis-memory` 禁依赖
//!    `parser-*`，dev-dependency 同样被 `architecture_guard.rs` 的
//!    `deps_of(&graph, p, &["normal","dev","build"])` 拦住，所以这里**只能**是合成的。
//!
//! # 随机源纪律
//!
//! 全部确定性 LCG（与 `analysis-anomaly/tests/bench_detect.rs` 的 [`Lcg`] 同口径）。
//! **禁止用时钟/系统随机源**：两轮比值差分里一旦混进「输入本身变了」，曲线就不可解释。
//!
//! # 运行
//!
//! ```text
//! cargo test --offline --release -p jpa-analysis-memory --test resource_budget -- --ignored --nocapture --test-threads=1
//! ```
//! 未设 `JPA_PERF_MEASURE=1` 时只有非 `#[ignore]` 的冒烟用例跑（防误进常规 CI，且
//! 冒烟不写测量行、只确认表头与接线）。CSV 默认落 `docs/reports/baseline/memory-scale.csv`，
//! 可用 `JPA_MEM_SCALE_CSV` 覆盖；`JPA_SCALE_TIER=big` 才放开 N4/N5 两档。
//!
//! **`note` 列内部禁用逗号**（CSV 无引号字段，多值一律用 `;` 分隔）。

use std::collections::HashSet;
use std::hint::black_box;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use jpa_analysis_memory::budget::{
    max_nodes, ANALYSIS_BUDGET_BYTES, BYTES_PER_NODE_CONSERVATIVE, BYTES_PER_NODE_PARSE_ONLY,
};
use jpa_analysis_memory::dominator::{self, DominatorTree};
use jpa_analysis_memory::graph::{self, GraphBuildVerdict, NodeKindCode};
use jpa_analysis_memory::hotspot;
use jpa_analysis_memory::leak::{self, LeakThresholds};
use jpa_analysis_memory::paths::{self, AllPathsOptions, ExcludedEdges};
use jpa_domain::memory::{
    GcRoot, GcRootKind, HeapObject, ObjectKind, ObjectReference, ReachabilityPolicy,
    ReferenceStrength,
};
use jpa_kernel::{CountingGlobalAllocator, MIN_COMPARABLE_BYTES};

#[path = "common/mod.rs"]
mod common;

/// 安装计数分配器：库自身不安装（避免劫持宿主进程），由二进制入口决定。
#[global_allocator]
static COUNTER: CountingGlobalAllocator = CountingGlobalAllocator::new();

/// 重测量用例串行化：`live_bytes()`/`peak_bytes()` 都是进程级量，并行跑会互相污染。
static MEASURE_SENSITIVE: Mutex<()> = Mutex::new(());

/// 需要在测量期间**持有产物**的句柄只挂标量事实，不挂 `ObjectGraph`。
///
/// 这与 `analysis-cpu/tests/resource_budget.rs` 的 `RESIDENT` 故意不同：那边挂住
/// `Aggregation` 是为了让「峰值随键基数上抬」不受 arena 复用影响，量级是 MB；这边
/// 单档就是 153 MB~3 GB，挂住会让下一档的 `live_delta_bytes` 里混进上一档的残留，
/// 正好毁掉本文件唯一要测的量。因此持有一律靠 `bench_retain` 的返回值链式传递，
/// 用例结束即整体释放。本 `Mutex` 仅用于防编译器把无副作用的只读遍历折叠掉。
static OBSERVED: Mutex<Vec<u64>> = Mutex::new(Vec::new());

fn lock_measurement() -> MutexGuard<'static, ()> {
    MEASURE_SENSITIVE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn observe(values: &[u64]) {
    OBSERVED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .extend_from_slice(values);
}

// ---------------------------------------------------------------------------
// 档位表（T2.1）
// ---------------------------------------------------------------------------

/// 档位门禁。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Gate {
    /// 任何 `JPA_PERF_MEASURE=1` 轮都跑
    Measure,
    /// 额外需要 `JPA_SCALE_TIER=big`（N4 起单档就是 0.6 GB 级）
    Big,
}

/// 一档合成负载。
///
/// `edges_per_node` 与 `nodes` **独立变化**是刻意的：`JPA-08-004` §9.2 的结构维度
/// 清单里，「边数」和「对象数」是两个轴，只放一个轴就等于把 O(V+E) 假装成 O(V)。
struct Tier {
    /// CSV `dataset_id` 后缀
    id: &'static str,
    nodes: usize,
    edges_per_node: f64,
    classes: usize,
    root_count: usize,
    gate: Gate,
    /// 结构维度（照 `JPA-08-004` §9.2 写进 `note` 列）
    note: &'static str,
}

/// 边/节点比取 **1.76**：`analysis-memory/src/lib.rs` 的 budget 模块注释里 H3
/// 实测值，**不另立常数**（两处真值来源正是 D-85 那类偏差的成因）。
const EDGES_PER_NODE_REAL: f64 = 1.76;

const TIERS: [Tier; 7] = [
    Tier {
        id: "synth-n1",
        nodes: 50_000,
        edges_per_node: EDGES_PER_NODE_REAL,
        classes: 500,
        root_count: 989,
        gate: Gate::Measure,
        note: "最小档;双口径;非重复记录放大",
    },
    Tier {
        id: "synth-n2",
        nodes: 250_000,
        edges_per_node: EDGES_PER_NODE_REAL,
        classes: 2_000,
        root_count: 989,
        gate: Gate::Measure,
        note: "中小档;双口径;三态用例复用同负载",
    },
    Tier {
        id: "synth-n3",
        nodes: 1_000_000,
        edges_per_node: EDGES_PER_NODE_REAL,
        classes: 8_000,
        root_count: 989,
        gate: Gate::Measure,
        note: "默认顶格档;仅 build_compact;objId 稀疏≈8e6",
    },
    Tier {
        id: "synth-n3-wide",
        nodes: 1_000_000,
        edges_per_node: 8.0,
        classes: 8_000,
        root_count: 989,
        gate: Gate::Measure,
        note: "边数独立档;nodes 与 n3 同;测 E 轴",
    },
    Tier {
        id: "synth-n3-tall",
        nodes: 1_000_000,
        edges_per_node: EDGES_PER_NODE_REAL,
        classes: 8_000,
        root_count: 98_900,
        gate: Gate::Measure,
        note: "root 密度独立档;测超级根扇出",
    },
    Tier {
        id: "synth-n4",
        nodes: 4_000_000,
        edges_per_node: EDGES_PER_NODE_REAL,
        classes: 20_000,
        root_count: 989,
        gate: Gate::Big,
        note: "需 JPA_SCALE_TIER=big;仅 build_compact",
    },
    Tier {
        id: "synth-n5",
        nodes: 20_000_000,
        edges_per_node: EDGES_PER_NODE_REAL,
        classes: 60_000,
        root_count: 989,
        gate: Gate::Big,
        note: "需 JPA_SCALE_TIER=big;对齐 D-394 的千万真实区间",
    },
];

/// objId 稀疏度：真实 HPROF 的 objId 是堆地址，**不是** `0..n` 密排。
/// 密排会让 `obj_to_idx: HashMap<u64,u32>` 退化成近乎数组成行访问，
/// 从而漏掉哈希探测成本——那正是并行/布局决策要看的那一项
/// （`graph.rs` 模块头的 POC-09 §11.3 场景）。
const OBJ_ID_STRIDE: u64 = 8;

const POLICY_LABEL_STRONG: &str = "StrongOnly";
const POLICY_LABEL_ALL: &str = "AllReferences";

// ---------------------------------------------------------------------------
// 确定性负载构造
// ---------------------------------------------------------------------------

/// 确定性线性同余源（与 `bench_detect.rs` 的 `Lcg` 同乘数，保证跨文件可复现）。
struct Lcg(u64);

impl Lcg {
    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }
}

/// 第 `index` 个对象的 objId（稀疏、唯一、可复现）。
fn obj_id_of(index: usize) -> u64 {
    // 低位塞一个恒定散列，让相邻 objId 至少差 `OBJ_ID_STRIDE`，
    // 又不会整齐到能被 `HashMap` 的默认哈希器折叠成连续槽位。
    let base = index as u64 * OBJ_ID_STRIDE;
    base + 0x1_0000_0000 + (index as u64 % OBJ_ID_STRIDE)
}

type CompactObjects = Vec<(u64, u32, NodeKindCode, u32)>;
type CompactEdges = Vec<(u64, u64, ReferenceStrength)>;
type CompactRoots = Vec<(u64, GcRootKind)>;

/// 造一档紧凑负载。
///
/// 结构分布刻意复刻 GD-P10 的实测形态（`facts.tsv` 的 h0 行）：数组占 25 %、
/// 弱/软/虚引用合计占 7 %、root 覆盖十五档里的十二档强 root + 1 % Finalizing。
/// **不靠重复记录放大体积**（`JPA-08-004` §3.3 第 6 条）。
#[allow(clippy::type_complexity)]
fn compact_workload(tier: &Tier) -> (CompactObjects, CompactEdges, CompactRoots) {
    let mut rng = Lcg(0x5EED_1234_5678_9ABC ^ (tier.nodes as u64));
    let objects: CompactObjects = (0..tier.nodes)
        .map(|index| {
            let kind = match index % 100 {
                0..=74 => NodeKindCode::Instance,
                75..=91 => NodeKindCode::Array,
                92..=94 => NodeKindCode::String,
                95 => NodeKindCode::ClassObject,
                96 => NodeKindCode::ClassLoaderObject,
                97 => NodeKindCode::ReferenceObject,
                98 => NodeKindCode::LambdaObject,
                _ => NodeKindCode::ProxyObject,
            };
            let shallow = (32 + (rng.next_u64() % 480)) as u32;
            let class_idx = (index % tier.classes) as u32;
            (obj_id_of(index), shallow, kind, class_idx)
        })
        .collect();

    let total_edges = ((tier.nodes as f64) * tier.edges_per_node) as usize;
    let edges: CompactEdges = (0..total_edges)
        .map(|edge| {
            // 均匀扇出：src 由 `edge` 线性映射，跨轮可复现
            let src_index = edge * tier.nodes / total_edges.max(1);
            let draw = rng.next_u64();
            // 70 % 近邻（对象图局部性）+ 30 % 全堆随机（跨代引用）
            let dst_index = if draw % 10 < 7 {
                (src_index + 1 + ((draw >> 8) as usize) % 8) % tier.nodes
            } else {
                ((draw >> 16) as usize) % tier.nodes
            };
            let dst_index = if dst_index == src_index {
                (dst_index + 1) % tier.nodes
            } else {
                dst_index
            };
            let strength = match draw % 100 {
                0..=3 => ReferenceStrength::Weak,
                4..=5 => ReferenceStrength::Soft,
                6 => ReferenceStrength::Phantom,
                _ => ReferenceStrength::Strong,
            };
            (obj_id_of(src_index), obj_id_of(dst_index), strength)
        })
        .collect();

    let kinds: [GcRootKind; 13] = [
        GcRootKind::JniGlobal,
        GcRootKind::JniLocal,
        GcRootKind::JavaFrame,
        GcRootKind::NativeStack,
        GcRootKind::ThreadObject,
        GcRootKind::ThreadStackRoot,
        GcRootKind::StaticField,
        GcRootKind::SystemClass,
        GcRootKind::MonitorUsed,
        GcRootKind::InternedString,
        GcRootKind::VmInternal,
        GcRootKind::Other,
        GcRootKind::Finalizing,
    ];
    let roots: CompactRoots = (0..tier.root_count.min(tier.nodes))
        .map(|index| {
            // 每 100 个 root 放一个 Finalizing，让 H4 有可测面而不是恒空
            let kind = if index % 100 == 99 {
                GcRootKind::Finalizing
            } else {
                kinds[index % 12]
            };
            (obj_id_of(index * tier.nodes / tier.root_count.max(1)), kind)
        })
        .collect();

    (objects, edges, roots)
}

/// 同一份负载的 domain 对象形态，供 `graph::build` 口径与三态用例使用。
#[allow(clippy::type_complexity)]
fn domain_workload(
    objects: &CompactObjects,
    edges: &CompactEdges,
    root_list: &CompactRoots,
) -> (Vec<HeapObject>, Vec<ObjectReference>, Vec<GcRoot>) {
    let ctx = common::SnapshotCtx::new();
    let heap_objects: Vec<HeapObject> = objects
        .iter()
        .map(|&(obj_id, shallow, kind, _)| {
            common::object(
                &ctx,
                obj_id,
                match kind {
                    NodeKindCode::Instance => ObjectKind::Instance,
                    NodeKindCode::Array => ObjectKind::Array,
                    NodeKindCode::ClassObject => ObjectKind::ClassObject,
                    NodeKindCode::ClassLoaderObject => ObjectKind::ClassLoaderObject,
                    NodeKindCode::String => ObjectKind::String,
                    NodeKindCode::ReferenceObject => ObjectKind::ReferenceObject,
                    NodeKindCode::LambdaObject => ObjectKind::LambdaObject,
                    NodeKindCode::ProxyObject => ObjectKind::ProxyObject,
                    NodeKindCode::Unknown => ObjectKind::Unknown,
                },
                Some(u64::from(shallow)),
            )
        })
        .collect();
    let refs: Vec<ObjectReference> = edges
        .iter()
        .enumerate()
        .map(|(index, &(src, dst, strength))| {
            common::reference(&ctx, index as u64, src, dst, strength)
        })
        .collect();
    let roots: Vec<GcRoot> = root_list
        .iter()
        .enumerate()
        .map(|(index, &(obj_id, kind))| common::root(&ctx, index as u64, obj_id, kind))
        .collect();
    (heap_objects, refs, roots)
}

// ---------------------------------------------------------------------------
// 计时与落盘基建
// ---------------------------------------------------------------------------

/// 一个 stage 的计时统计。
struct Stats {
    median_ms: f64,
    min_ms: f64,
    max_ms: f64,
    repeats: usize,
}

impl Stats {
    fn from(mut samples: Vec<f64>) -> Self {
        assert!(!samples.is_empty(), "样本必须非空");
        samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let len = samples.len();
        Self {
            median_ms: samples[len / 2],
            min_ms: samples[0],
            max_ms: samples[len - 1],
            repeats: len,
        }
    }
}

/// 跑 `repeats` 次并**留下最后一份产物**：返回（样本统计、最后一轮的 live 增量、产物）。
///
/// 首轮是预热，不计入样本——页表/分支预测未就位的那一次会把规模曲线的低档抬起一个
/// 台阶。上一轮产物在计时**之前**释放，避免构造期同时驻留两份把增量翻倍。
fn bench_retain<T, F: FnMut() -> T>(repeats: usize, mut f: F) -> (Stats, u64, T) {
    assert!(repeats >= 1, "repeats 至少 1");
    let mut samples: Vec<f64> = Vec::with_capacity(repeats);
    let mut keep: Option<T> = None;
    let mut delta = 0u64;
    for round in 0..=repeats {
        drop(keep.take());
        let before = CountingGlobalAllocator::live_bytes();
        let started = Instant::now();
        let produced = f();
        let elapsed_ms = started.elapsed().as_secs_f64() * 1_000.0;
        let grown = CountingGlobalAllocator::live_bytes().saturating_sub(before);
        if round == 0 {
            // 预热：只丢产物，不记样本
            drop(produced);
            continue;
        }
        samples.push(elapsed_ms);
        delta = grown;
        keep = Some(produced);
    }
    (
        Stats::from(samples),
        delta,
        keep.expect("最后一轮必须留下产物"),
    )
}

/// 只读 stage 的计时（产物不驻留，防空跑靠返回值计数）。
fn bench_readonly<F: FnMut() -> u64>(repeats: usize, mut f: F) -> (Stats, u64) {
    let mut samples: Vec<f64> = Vec::with_capacity(repeats);
    let mut last = 0u64;
    for round in 0..=repeats {
        let started = Instant::now();
        let counter = f();
        let elapsed_ms = started.elapsed().as_secs_f64() * 1_000.0;
        if round == 0 {
            continue;
        }
        samples.push(elapsed_ms);
        last = counter;
    }
    (Stats::from(samples), last)
}

/// 一行 CSV 测量记录（列序即 `memory-scale.csv` 的表头序）。
struct Row {
    dataset_id: String,
    caliber: &'static str,
    stage: &'static str,
    nodes: u64,
    edges: u64,
    root_count: u64,
    policy: &'static str,
    stats: Stats,
    live_delta_bytes: u64,
    peak_bytes: u64,
    workers: u64,
    verdict: &'static str,
    note: String,
}

const CSV_HEADER: &str = "captured_at_utc,run_id,dataset_id,caliber,stage,nodes,edges,root_count,\
policy,repeats,median_ms,min_ms,max_ms,live_delta_bytes,peak_bytes,os_rss_bytes,peak_source,\
workers,verdict,note";

/// 探针不记 live 差分：每片图在线程闭包返回时就被析构，`thread::scope` 结束后的
/// 全局 live 差分只剩结果 `Vec` 的字节数（实测 96 B）——那是一个**真读数但无意义**的
/// 数，直接入表会被读成「建 100 万节点只花 96 B」。`D-288` 的同一形态。
const NO_LIVE_SAMPLE: u64 = u64::MAX;

fn measure_enabled() -> bool {
    std::env::var("JPA_PERF_MEASURE").is_ok_and(|value| value == "1")
}

fn big_tier_enabled() -> bool {
    std::env::var("JPA_SCALE_TIER").is_ok_and(|value| value.eq_ignore_ascii_case("big"))
}

fn csv_path() -> PathBuf {
    match std::env::var("JPA_MEM_SCALE_CSV") {
        Ok(raw) => PathBuf::from(raw),
        Err(_) => PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|p| p.parent())
            .expect("workspace 根必须可定位")
            .join("docs/reports/baseline/memory-scale.csv"),
    }
}

/// 采证开口的一次自证：把**实际落点**与全部旋钮打在同一行。
///
/// 理由是一次真实失误（`JPA-P9` **PD-138**）：复用的会话终端带着上一轮的
/// `JPA_MEM_SCALE_CSV`，补采行以全对的读数落进了旧轮的仓外文件，而日志里
/// 没有一个字提落点——同 **D-288** 的形态：结果可信但取法不可见。
///
/// 只打**文件名**而不打整条路径：敏感串哨兵 S1 扫的就是盘符形态，把
/// `X:\...` 写进 `raw/*/memory-scale.log` 会让哨兵第一天就红（`README.md` §9 口径）。
fn announce_knobs(tag: &str) {
    let path = csv_path();
    let tiers = tier_selection();
    let tiers_shown = if tiers.is_empty() {
        "ALL".to_string()
    } else {
        tiers.join("+")
    };
    println!(
        "[{tag}] csv_name={} csv_env_overridden={} run_id={} measure={} tiers={} big_tier={}",
        path.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        std::env::var_os("JPA_MEM_SCALE_CSV").is_some(),
        run_id(),
        measure_enabled(),
        tiers_shown,
        big_tier_enabled(),
    );
}

/// `captured_at_utc`：ISO-8601 UTC。
///
/// 这里自带一份 `civil_from_days` 不是「同一概念两处真值来源」——产品侧实现是
/// `jpa_application::telemetry::iso8601_utc`，而 `analysis-memory → application`
/// 是架构守护钉死的反向边，测试**无法**复用。仓内已有两份同款私有实现
/// （`parser-jfr/src/native/timestamp.rs`、`application/src/telemetry.rs`），
/// 本处是第三种情形：受分层逼迫的测试局部副本。
fn utc_stamp() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0);
    let secs = millis.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let rest = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        (rest % 3600) / 60,
        rest % 60
    )
}

/// `run_id` 由调用方经 env 传入；测试内**不** spawn `git`（避免把子进程成本
/// 混进测量轮，也让 Windows/无 git 环境不报错）。
fn run_id() -> String {
    match std::env::var("JPA_RUN_ID") {
        Ok(raw) if !raw.is_empty() => raw,
        _ => format!("{}-manual", utc_stamp().replace(':', "").replace('T', "-")),
    }
}

/// Windows 上 `process_memory()` 直接 `Err(unsupported_probe)` ⇒ RSS 第二源不可得
/// （登记 **D-400**）。取不到就**留空**，不填 0——一张全是 0 的表看不出是取数失败
/// （D-288 的教训）。
fn os_rss_bytes() -> Option<u64> {
    jpa_kernel::process_memory()
        .ok()
        .map(|sample| sample.conservative_bytes())
}

fn write_rows(rows: &[Row]) {
    let path = csv_path();
    if path.file_name().is_some_and(|name| name == "null") {
        return;
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("基线目录必须可建");
    }
    let fresh = !path.exists();
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .expect("基线 CSV 必须可写");
    if fresh {
        writeln!(file, "{CSV_HEADER}").expect("表头写入必须成功");
    }
    let captured = utc_stamp();
    let run = run_id();
    let rss = os_rss_bytes();
    let peak_source = "counting_global_allocator";
    for row in rows {
        // 噪声哨兵：同一段代码两轮差到 2.5× 以上 ⇒ 机器不独占或热降频，
        // 该行自标 Suspicious，判读件据此拒绝把它求和。
        let suspicious = row.stats.min_ms > 0.0 && row.stats.max_ms / row.stats.min_ms > 2.5;
        let verdict = if suspicious && row.verdict == "Measured" {
            "Suspicious"
        } else {
            row.verdict
        };
        // 未取数的行**不得携带数值**（D-288）：一张填 0 的表看不出「取数失败」与
        // 「真值就是 0」的区别。这里按 `verdict` 统一置空，而不是靠每个写行方记得
        // 传 0 —— 后者会在下一次加 Skipped 用例时静默失效（首轮实测就踩到了：
        // `skipped_row` 的注释写着「留空而不是填 0」，落盘的却是 0）。
        let blank = matches!(verdict, "Skipped" | "Unavailable");
        let live_na = row.live_delta_bytes == NO_LIVE_SAMPLE;
        let opt = |value: u64| {
            if blank {
                String::new()
            } else {
                value.to_string()
            }
        };
        let live_cell = if blank || live_na {
            String::new()
        } else {
            row.live_delta_bytes.to_string()
        };
        let ms = |value: f64| {
            if blank {
                String::new()
            } else {
                format!("{value:.1}")
            }
        };
        let note = if suspicious && row.verdict == "Measured" {
            format!(
                "{};noise-ratio={:.2}",
                row.note,
                row.stats.max_ms / row.stats.min_ms
            )
        } else {
            row.note.clone()
        };
        // 表头没有带引号字段，`note` 里一个 ASCII 逗号就把整行推歪（`{:?}` 的
        // Debug 文案最容易出现），因此统一换成 `;` 后再落盘。
        let note = note.replace(',', ";");
        // 命名内插而不是位置参数：20 列的格式串靠数 `{}` 极易错位，
        // 错位后写出的行会“看起来正常”但列全部串位——那是最难发现的一类基线污染。
        let dataset = &row.dataset_id;
        let caliber = row.caliber;
        let stage = row.stage;
        let nodes = opt(row.nodes);
        let edges = opt(row.edges);
        let root_count = opt(row.root_count);
        let policy = row.policy;
        let repeats = opt(row.stats.repeats as u64);
        let median_ms = ms(row.stats.median_ms);
        let min_ms = ms(row.stats.min_ms);
        let max_ms = ms(row.stats.max_ms);
        let live_delta_bytes = live_cell;
        let peak_bytes = opt(row.peak_bytes);
        let os_rss = rss.map_or_else(String::new, |value| value.to_string());
        let workers = opt(row.workers);
        writeln!(
            file,
            "{captured},{run},{dataset},{caliber},{stage},{nodes},{edges},{root_count},{policy},\
             {repeats},{median_ms},{min_ms},{max_ms},{live_delta_bytes},{peak_bytes},\
             {os_rss},{peak_source},{workers},{verdict},{note}"
        )
        .expect("行写入必须成功");
    }
    file.flush().expect("落盘必须完成");
}

/// 空跑底线：每节点至少 8 B（紧凑图里一个 `NodeRecord` 就 24 B，CSR 边 4 B/条），
/// 外加 64 KiB 的绝对底防止档位调得过小而退化到噪声。
///
/// 计划草案写的是统一 `MIN_COMPARABLE_BYTES`（4 MiB）——首轮实测发现它对 N1
/// （5 万节点，实测 3.35 MB）**不成立**：紧凑布局的真实成本就是 ~67 B/节点，
/// 拿 4 MiB 当固定底线只会把最小档误判为空跑。因此底线随节点数缩放，而
/// 1 M 以上的档仍然要过 `MIN_COMPARABLE_BYTES`（见下）。
fn vacuous_floor(nodes: usize) -> u64 {
    (nodes as u64 * 8).max(64 * 1024)
}

/// 断言档位负载确实跑了（T2.5 防空跑硬断言的公共部分）。
fn assert_not_vacuous(tier: &Tier, graph: &graph::ObjectGraph, stage_sum_ms: f64) {
    // 1. 结构上证明没跑空：超级根 +1
    assert_eq!(
        usize::try_from(graph.node_count()).unwrap(),
        tier.nodes + 1,
        "节点数必须等于档位 + 超级根；跑空时这里会红"
    );
    // 2. 边数与期望的差必须全部由悬空解释
    let expected = (tier.nodes as f64 * tier.edges_per_node) as u64 + graph.root_count();
    let gap = expected.abs_diff(u64::from(graph.edge_count()));
    assert!(
        gap <= graph.dangling_edges,
        "edge_count 与期望差 {gap} 无法由悬空边 {} 解释",
        graph.dangling_edges
    );
    // 3. 计时非零且顺序未写反
    assert!(stage_sum_ms > 0.0, "Σ stage_ms 为 0 ⇒ 全部 stage 被优化掉");
}

/// `ObjectGraph::root_count` 的替身：该字段没有公开 getter，按 CSR 反查会破坏
/// 计时口径，因此这里用 `roots(policy)` 的长度（超级根的直接子节点）。
trait RootCount {
    fn root_count(&self) -> u64;
}

impl RootCount for graph::ObjectGraph {
    fn root_count(&self) -> u64 {
        self.roots(ReachabilityPolicy::StrongOnly).len() as u64
    }
}

/// 选 paths 的目标节点：`dom.retained` 最大且 `idx > 0` 者。
///
/// 规则写进注释以保证确定性——并列时取**最小 idx**，否则两轮跑出不同目标节点，
/// paths 的曲线就掺进了「查询点变了」。
fn top_retained_targets(dom: &DominatorTree, graph: &graph::ObjectGraph, want: usize) -> Vec<u32> {
    let mut scored: Vec<(u64, u32)> = (1..graph.node_count())
        .filter(|&idx| dom.dfs_num(idx).is_some())
        .map(|idx| (dom.retained(idx), idx))
        .collect();
    scored.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.truncate(want);
    scored.into_iter().map(|(_, idx)| idx).collect()
}

/// 把四条启发式拆成「只放开一条」的阈值，从而给 h1~h4 各拿一行计时。
///
/// `leak::scan` 是单入口，四档在同一个函数里跑完；不拆就只会得到一行总数，
/// 回答不了「H3 的大容器扫描是不是瓶颈」。关闭某档用**不可能命中**的阈值，
/// 而不是加 feature——生产代码零改动。
fn single_heuristic(which: u8) -> LeakThresholds {
    let mut t = LeakThresholds {
        h1_retained_share: 1.01,
        h2_class_share: 1.01,
        h2_min_instances: u64::MAX,
        h3_shallow_bytes: u32::MAX,
        h4_finalizer_count: u64::MAX,
        h4_finalizer_retained: u64::MAX,
    };
    match which {
        1 => t.h1_retained_share = 0.05,
        2 => {
            t.h2_class_share = 0.20;
            t.h2_min_instances = 1_000;
        }
        3 => t.h3_shallow_bytes = 1024 * 1024,
        _ => {
            t.h4_finalizer_count = 1;
            t.h4_finalizer_retained = 1;
        }
    }
    t
}

// ---------------------------------------------------------------------------
// 一档六段链的完整测量（T2.2）
// ---------------------------------------------------------------------------

/// `paths` 段的查询次数。写死 100 而不是「按档缩放」，缩放会让 Q 变成隐变量，
/// 两档之间的比值就不再是成本比。
const PATH_QUERY_COUNT: usize = 100;

/// `all_paths` 的重复次数：**单发**，不走档位默认的 3。
///
/// 理由写在这里而不是只写在调用处：本 stage 的单轮成本由 DFS 上限支配（50k 节点
/// × Q=100 实测百秒级），而它依 **D-402** 根本不参与瓶颈判定。拿整轮采证预算去
/// 刷一个不判定的数，就是「测量本身吃掉了测到的东西」。
const ALL_PATHS_REPEATS: usize = 1;

/// `all_paths` 的查询次数：**10 而不是档位统一的 100**。
///
/// 同一口径的取舍：其余 `paths_*` 行统一 Q=100 是为了让三行可比，而 `all_paths`
/// 的耗时由 `max_paths`/`max_hops` 支配而非由 Q 线性支配（每个目标都能撑到 100 条
/// 路径上限）。第 2 轮实测里它在 release 档以 Q=100 跑了 7 分钟仍未走完一个 stage，
/// 而本行依 **D-402** 不参与任何判定 ⇒ 降到 10 并把两个 Q 都写进 `note`，
/// 不拿它去和其他 `paths_*` 行做比值。
const ALL_PATHS_QUERY_COUNT: usize = 10;

/// `graph::build` 口径的适用上限。超过就只测 `build_compact`——
/// 每个 `HeapObject` 含一个 UUIDv7 `ObjectRefId`（实测 ≈1 µs/个），
/// 千万档用它测到的是 UUID 分配而不是图布局（**D-403**）。
const BUILD_CALIBER_NODE_CEILING: usize = 250_000;

#[allow(clippy::type_complexity)]
fn run_tier(tier: &Tier, repeats: usize, flush: bool) -> Vec<Row> {
    let policy = ReachabilityPolicy::StrongOnly;
    let (objects, edges, roots) = compact_workload(tier);
    let nodes = u64::try_from(objects.len()).expect("usize → u64");
    let edge_total = u64::try_from(edges.len()).expect("usize → u64");
    let root_total = u64::try_from(roots.len()).expect("usize → u64");
    let mut rows: Vec<Row> = Vec::new();
    // **逐 stage 落盘**而不是逐档：`paths` 段的成本不可预估。第 2 轮实测里 N1 整档跑
    // 到 7 分钟一行未落盘（按进程的 CPU 时间分布定位到 paths 段），而前面五个
    // stage 的曲线行才是 D-90 第 1 件欠账的正文。`write_rows` 是追加语义，
    // 因此只需记住「已写到哪」而不必清空 `rows`（后者还要用来算 Σ stage_ms）。
    //
    // `flush` 由调用方给而不是读 `JPA_PERF_MEASURE`：冒烟用例同样要跑 `run_tier`，
    // 如果它自己往表里追加一批 debug 档的 N1 行，就止不住「同一负载两个口径入表」。
    let mut flushed = 0usize;
    macro_rules! flush_rows {
        () => {
            if flush && rows.len() > flushed {
                write_rows(&rows[flushed..]);
                flushed = rows.len();
            }
        };
    }

    // —— stage 1: graph_build（构造口径 build_compact）——
    let (g_stats, g_delta, graph) = bench_retain(repeats, || {
        black_box(graph::build_compact(&objects, &edges, &roots, policy))
    });
    assert!(
        g_delta > vacuous_floor(tier.nodes),
        "空跑：分配器未生效（graph_build 增量 {g_delta} B ≤ 底线 {}）",
        vacuous_floor(tier.nodes)
    );
    assert!(
        tier.nodes < 1_000_000 || g_delta > MIN_COMPARABLE_BYTES,
        "1 M 以上档的 graph_build 增量必须过 MIN_COMPARABLE_BYTES，实际 {g_delta} B"
    );
    let peak = CountingGlobalAllocator::peak_bytes();
    rows.push(row(
        tier.id,
        "build_compact",
        "graph_build",
        nodes,
        edge_total,
        root_total,
        POLICY_LABEL_STRONG,
        &g_stats,
        g_delta,
        peak,
        1,
        "Measured",
        format!("结构维度:{}", tier.note),
    ));

    flush_rows!();
    // —— stage 1b: graph_build（库能力口径 build，仅中小档；产品入口实际走 build_compact）——
    if tier.nodes <= BUILD_CALIBER_NODE_CEILING {
        let (d_objs, d_refs, d_roots) = domain_workload(&objects, &edges, &roots);
        let (b_stats, b_delta, b_graph) = bench_retain(repeats, || {
            graph::build(
                d_objs.iter(),
                d_refs.iter(),
                d_roots.iter(),
                policy,
                ANALYSIS_BUDGET_BYTES,
            )
            .expect("objId 唯一，不得报 DuplicateObjectId")
        });
        assert_eq!(
            b_graph.node_count(),
            graph.node_count(),
            "两口径必须给出同一节点集，否则 `build` 行的曲线不可与 `build_compact` 对照"
        );
        assert_eq!(
            b_graph.edge_count(),
            graph.edge_count(),
            "两口径边数不等 ⇒ CSR 组装有差异，两行不能同 series"
        );
        rows.push(row(
            tier.id,
            "build",
            "graph_build",
            u64::from(b_graph.node_count()) - 1,
            u64::from(b_graph.edge_count()),
            b_graph.root_count(),
            POLICY_LABEL_STRONG,
            &b_stats,
            b_delta,
            CountingGlobalAllocator::peak_bytes(),
            1,
            "Measured",
            "库能力口径;含 UUIDv7 成本;非产品入口;不可与 build_compact 同 series".to_string(),
        ));
    }

    flush_rows!();
    // —— policy 旁证：只给最小档一行 ——
    //
    // `StrongOnly` × 全部档位已经把曲线铺满，再加一维就是笛卡尔积；
    // 一行旁证足够回答「放开弱/软/虚引用后图尺寸变多少」，再多不增加信息。
    if tier.nodes == TIERS[0].nodes {
        let (ar_stats, ar_delta, ar_graph) = bench_retain(repeats, || {
            graph::build_compact(&objects, &edges, &roots, ReachabilityPolicy::AllReferences)
        });
        rows.push(row(
            tier.id,
            "build_compact",
            "graph_build",
            nodes,
            u64::from(ar_graph.edge_count()),
            root_total,
            POLICY_LABEL_ALL,
            &ar_stats,
            ar_delta,
            CountingGlobalAllocator::peak_bytes(),
            1,
            "Measured",
            format!(
                "policy 旁证;边差={}",
                i64::from(ar_graph.edge_count()) - i64::from(graph.edge_count())
            ),
        ));
    }

    flush_rows!();
    // —— stage 2: dominator_build ——
    let (d_stats, d_delta, dom) =
        bench_retain(repeats, || black_box(dominator::build(&graph, policy)));
    assert!(
        d_delta > vacuous_floor(tier.nodes),
        "空跑：支配树增量为 {d_delta} B，未真正建树"
    );
    rows.push(row(
        tier.id,
        "build_compact",
        "dominator_build",
        nodes,
        edge_total,
        root_total,
        POLICY_LABEL_STRONG,
        &d_stats,
        d_delta,
        CountingGlobalAllocator::peak_bytes(),
        1,
        "Measured",
        format!(
            "reachable={};unreachable={};dangling={}",
            dom.reachable(),
            dom.unreachable(),
            dom.dangling_edges()
        ),
    ));

    flush_rows!();
    // —— stage 3: retained_seed（逆 dfs 序累加，只读接口）——
    //
    // **禁止 `retained_sum`**：D-384 抓到过 4.1× 重复计数。这里逐节点走
    // `dom.retained(idx)`，只读、无副作用，量的是「把 retained 数组整趟摸一遍」
    // 的访存成本——正是后续做磁盘驻留/缓存时要看的那一项。
    //
    // 两个被允许的只读接口里本轮**只计 `retained`**：`retained_excluding_arrays`
    // 未单独出行 ⇒ 不得从本行推它的成本（口径已写在
    // `docs/reports/baseline/P10-内存链规模画像.md` §2 第 4 条）。
    let (r_stats, r_sum) = bench_readonly(repeats, || {
        let order = dom.dfs_order();
        let mut acc = 0u64;
        for &vertex in order.iter().rev() {
            acc = acc.wrapping_add(dom.retained(vertex));
        }
        acc
    });
    assert!(r_sum > 0, "retained 累加为 0 ⇒ 支配树是空的");
    rows.push(row(
        tier.id,
        "build_compact",
        "retained_seed",
        nodes,
        edge_total,
        root_total,
        POLICY_LABEL_STRONG,
        &r_stats,
        0,
        CountingGlobalAllocator::peak_bytes(),
        1,
        "Measured",
        "只读接口;禁 retained_sum;Σretained>0 防空跑".to_string(),
    ));

    flush_rows!();
    // —— stage 4: hotspot 三行 ——
    let (h_stats, h_delta, hist) = bench_retain(repeats, || {
        black_box(hotspot::class_histogram(&graph, &dom))
    });
    let hist_len = u64::try_from(hist.len()).expect("usize → u64");
    rows.push(row(
        tier.id,
        "build_compact",
        "hotspot_class_histogram",
        nodes,
        edge_total,
        root_total,
        POLICY_LABEL_STRONG,
        &h_stats,
        h_delta,
        CountingGlobalAllocator::peak_bytes(),
        1,
        "Measured",
        format!("类数={hist_len}"),
    ));

    let (t_stats, t_delta, top) = bench_retain(repeats, || {
        black_box(hotspot::top_classes(&graph, &dom, 50))
    });
    let top_len = u64::try_from(top.len()).expect("usize → u64");
    rows.push(row(
        tier.id,
        "build_compact",
        "hotspot_top_classes",
        nodes,
        edge_total,
        root_total,
        POLICY_LABEL_STRONG,
        &t_stats,
        t_delta,
        CountingGlobalAllocator::peak_bytes(),
        1,
        "Measured",
        format!("n=50;返回={top_len}"),
    ));

    let (c_stats, c_delta, loaders) = bench_retain(repeats, || {
        black_box(hotspot::classloader_retained(&graph, &dom, policy))
    });
    let loader_len = u64::try_from(loaders.len()).expect("usize → u64");
    rows.push(row(
        tier.id,
        "build_compact",
        "hotspot_classloader_retained",
        nodes,
        edge_total,
        root_total,
        POLICY_LABEL_STRONG,
        &c_stats,
        c_delta,
        CountingGlobalAllocator::peak_bytes(),
        1,
        "Measured",
        format!("loader 数={loader_len}"),
    ));

    flush_rows!();
    // —— stage 5: paths（Q = 100 次查询；无产品调用方，见 D-402）——
    // 进段前先喊一声：首轮实测发现本段（尤其 `all_paths`）是阶梯里唯一不能
    // 用「档位大小」预估成本的一段——它由 DFS 上限支配，50k 节点就能跑到分钟级。
    // 没有这行 println 时，一个跑了 6 分钟未落盘的进程无法区分「在算」与「卡住」。
    println!("合成阶梯：档 {} 进入 paths 段", tier.id);
    let targets = top_retained_targets(&dom, &graph, PATH_QUERY_COUNT);
    assert_eq!(
        targets.len(),
        PATH_QUERY_COUNT.min(usize::try_from(nodes).expect("usize")),
        "目标节点数必须等于 Q（除非可达节点不足）"
    );
    let excluded: ExcludedEdges = HashSet::new();
    let (n_stats, n_hits) = bench_readonly(repeats, || {
        let mut hits = 0u64;
        for &target in &targets {
            let verdict = paths::nearest_path(&graph, target, policy, &excluded);
            hits += u64::from(verdict.path.is_some())
                + u64::from(verdict.alternate_shortest)
                + verdict.excluded_hits;
            black_box(&verdict);
        }
        hits
    });
    observe(&[n_hits]);
    rows.push(row(
        tier.id,
        "build_compact",
        "paths_nearest",
        nodes,
        edge_total,
        root_total,
        POLICY_LABEL_STRONG,
        &n_stats,
        0,
        CountingGlobalAllocator::peak_bytes(),
        1,
        "Measured",
        format!("Q={PATH_QUERY_COUNT};命中={n_hits};无产品调用方"),
    ));

    let (g2_stats, g2_hits) = bench_readonly(repeats, || {
        let mut hits = 0u64;
        for &target in &targets {
            let groups = paths::to_root_group_paths(&graph, target, policy, &excluded);
            hits += u64::try_from(groups.len()).expect("usize → u64");
            black_box(&groups);
        }
        hits
    });
    observe(&[g2_hits]);
    rows.push(row(
        tier.id,
        "build_compact",
        "paths_to_root_group",
        nodes,
        edge_total,
        root_total,
        POLICY_LABEL_STRONG,
        &g2_stats,
        0,
        CountingGlobalAllocator::peak_bytes(),
        1,
        "Measured",
        format!("Q={PATH_QUERY_COUNT};分组命中={g2_hits};无产品调用方"),
    ));

    // `all_paths` 不进大档也**不进冒烟轮**：它的耗时由 `AllPathsOptions::DEFAULT` 的上限
    // 支配（100 条路径 / 32 跳），而目标节点取的是 retained 最大的那一批——
    // 恰好是路径最多的最坏情况。**首轮实测：50k 节点×Q=100 在 debug 档超过 10 min
    // 未跑完**，因此它只在 `JPA_PERF_MEASURE=1` 的 release 测量轮跑（否则会拖垮常规 CI）。
    //
    // **repeats 取 1 而不是档位默认的 3**（第 2 轮实测后改）：Q=100 的单轮就是百秒级，
    // ×4（1 预热 + 3 重）会把一个**不参与任何判定**的 stage（D-402）变成整轮采证的
    // 瓶颈——第 2 轮因此跑了 6 分钟连 N1 一行都没落盘。`repeats=1` 与 `parse` 段的
    // `note=single-shot` 同一口径，并把「只测一次」写进 `note` 而不是埋在代码里。
    if tier.nodes == TIERS[0].nodes && measure_enabled() {
        let opts = AllPathsOptions::DEFAULT;
        println!("合成阶梯：档 {} 进入 paths_all（上限支配，单发）", tier.id);
        let (a_stats, a_hits) = bench_readonly(ALL_PATHS_REPEATS, || {
            let mut hits = 0u64;
            for &target in targets.iter().take(ALL_PATHS_QUERY_COUNT) {
                let (paths_found, truncation, stats) =
                    paths::all_paths(&graph, target, policy, &excluded, opts);
                hits += u64::try_from(paths_found.len()).expect("usize → u64")
                    + stats.paths_found
                    + u64::from(stats.cycles_skipped != 0 || truncation_hit(&truncation));
                black_box(&paths_found);
            }
            hits
        });
        observe(&[a_hits]);
        rows.push(row(
            tier.id,
            "build_compact",
            "paths_all",
            nodes,
            edge_total,
            root_total,
            POLICY_LABEL_STRONG,
            &a_stats,
            0,
            CountingGlobalAllocator::peak_bytes(),
            1,
            "Measured",
            format!(
                "Q={ALL_PATHS_QUERY_COUNT}(其余 paths 行 Q={PATH_QUERY_COUNT});max_hops={};max_paths={};上限支配耗时;repeats={ALL_PATHS_REPEATS},single-shot",
                opts.max_hops, opts.max_paths
            ),
        ));
    }

    flush_rows!();
    // —— stage 6: leak_scan 四行（每次只放开一条启发式）——
    for (which, label) in [
        (1u8, "leak_h1"),
        (2, "leak_h2"),
        (3, "leak_h3"),
        (4, "leak_h4"),
    ] {
        let thresholds = single_heuristic(which);
        let (l_stats, l_delta, candidates) =
            bench_retain(repeats, || black_box(leak::scan(&graph, &dom, &thresholds)));
        let count = u64::try_from(candidates.len()).expect("usize → u64");
        rows.push(row(
            tier.id,
            "build_compact",
            label,
            nodes,
            edge_total,
            root_total,
            POLICY_LABEL_STRONG,
            &l_stats,
            l_delta,
            CountingGlobalAllocator::peak_bytes(),
            1,
            "Measured",
            format!("单档启发式;候选={count}"),
        ));
    }

    flush_rows!();
    // Σ stage_ms 由本档已产出的行回读，避免「累加器与行集合两处真值来源」。
    // 注意上面那行 `flush_rows!()` 必须在两条断言**之前**：断言炸掉时，
    // 已经量到的行应当在盘上——它们正是下一轮定位断言为何炸的证据。
    let stage_sum_ms: f64 = rows.iter().map(|item| item.stats.median_ms).sum();
    assert_not_vacuous(tier, &graph, stage_sum_ms);
    assert!(
        g_delta > vacuous_floor(tier.nodes),
        "T2.5 第 2 条：graph_build 增量必须高于噪声底"
    );
    if flush {
        // T2.5 的第四条：落盘游标必须追平行数。漏掉任何一个 `flush_rows!()`，
        // 表里就少一个 stage 的行，而 Σ stage_ms 照算——曲线看着完整、盘上残缺。
        assert_eq!(
            flushed,
            rows.len(),
            "逐 stage 落盘游标 {flushed} 与总行数 {} 不符 ⇒ 有 stage 未 flush_rows!",
            rows.len()
        );
    }
    rows
}

/// `TruncationReason::None` 之外都算触发了上限——写进 note 才看得懂为什么曲线平坦。
fn truncation_hit(reason: &paths::TruncationReason) -> bool {
    !matches!(reason, paths::TruncationReason::None)
}

#[allow(clippy::too_many_arguments)]
fn row(
    tier_id: &str,
    caliber: &'static str,
    stage: &'static str,
    nodes: u64,
    edges: u64,
    root_count: u64,
    policy: &'static str,
    stats: &Stats,
    live_delta_bytes: u64,
    peak_bytes: u64,
    workers: u64,
    verdict: &'static str,
    note: String,
) -> Row {
    Row {
        dataset_id: tier_id.to_string(),
        caliber,
        stage,
        nodes,
        edges,
        root_count,
        policy,
        stats: Stats {
            median_ms: stats.median_ms,
            min_ms: stats.min_ms,
            max_ms: stats.max_ms,
            repeats: stats.repeats,
        },
        live_delta_bytes,
        peak_bytes,
        workers,
        verdict,
        note,
    }
}

// ---------------------------------------------------------------------------
// 用例
// ---------------------------------------------------------------------------

/// 冒烟（**不** `#[ignore]`）：确认接线、表头与六段全部可调用。
///
/// 只跑最小档、`repeats=1`，且**不写测量行**——debug/release 混进同一张表就是
/// 口径污染（`bench_detect.rs` 头注同判）。表头仍会确保存在，便于 T8 第 1 步核对。
#[test]
fn synthetic_smoke_n1_wiring() {
    let _guard = lock_measurement();
    let tier = &TIERS[0];
    let rows = run_tier(tier, 1, false);
    assert!(
        rows.len() >= 12,
        "一档至少要产 12 行（graph/domin/retained/hotspot×3/paths×2/leak×4）"
    );
    // 冒烟**永不**落测量行（`flush = false`）：本用例跑在哪个 profile 由调用方定，
    // debug 档的 N1 行一旦进表就是把两种口径混在同一个 `(dataset, caliber, stage)` 键下。
    // 这里只确保表头存在，供 T8 第 1 步核对接线。
    write_rows(&[]);
    println!(
        "冒烟完成：{} 行未落盘（run_tier 以 flush=false 调用，与本表无关）",
        rows.len()
    );
}

/// T2.1 + T2.2 —— 峰值随对象数/边数/根密度的增长曲线（D-90 第 1 件）。
#[test]
#[ignore = "D-90 规模曲线基线，由 scripts/baseline.sh 的 mem 步骤调用"]
fn synthetic_scale_ladder_measured() {
    let _guard = lock_measurement();
    announce_knobs("ladder");
    assert!(
        measure_enabled(),
        "未设 JPA_PERF_MEASURE=1 ⇒ 本用例拒绝跑（防止把非独占机器的读数写进基线）"
    );
    let selected = tier_selection();
    let mut done = 0usize;
    let mut written = 0usize;
    for tier in TIERS.iter() {
        if tier.gate == Gate::Big && !big_tier_enabled() {
            let row = skipped_row(tier.id, "scale ladder 顶格档需 JPA_SCALE_TIER=big");
            write_rows(&[row]);
            written += 1;
            continue;
        }
        if !selected.is_empty() && !selected.iter().any(|name| name == tier.id) {
            let row = skipped_row(tier.id, "本轮采证窗口未选该档;JPA_SCALE_TIERS 未列出");
            write_rows(&[row]);
            written += 1;
            continue;
        }
        let repeats = if matches!(tier.gate, Gate::Big) { 1 } else { 3 };
        let started = Instant::now();
        let rows = run_tier(tier, repeats, true);
        let count = rows.len();
        // 落盘已在 `run_tier` 内按 stage 完成，这里**不得**再写一次——表是只追加
        // 语义、没有 upsert 能兑，重写会把同一批行落两遍而看上去完全正常。
        // （逐档/逐 stage 落盘的动机见 `run_tier` 开头 `flush_rows!` 处的注释：
        // 最初整批攒到循环结束才写，第 1、2 轮因此各白跑 48/55 分钟。）
        written += count;
        done += 1;
        println!(
            "合成阶梯：档 {id} 完成，{count} 行已落盘，用时 {} s",
            started.elapsed().as_secs_f64(),
            id = tier.id,
        );
    }
    assert!(done >= 3, "至少 N1/N2/N3 三档必须真跑，否则曲线只有两个点");
    println!("合成阶梯：{done} 档，累计 {written} 行落盘");
}

/// 档位选择器：`JPA_SCALE_TIERS=synth-n1,synth-n3` 形式的逗号清单；未设 ⇒ 全档。
///
/// 存在的理由见 [`synthetic_scale_ladder_measured`] 内的逐档落盘注释：结构维度独立档
/// （N3-wide 的 8 边/节点、N3-tall 的 root 扇出 98 900）单档成本**高于 N3 本身**，
/// 按计划的风险条「默认顶格 N3；超量档需显式放开」同一条口径归入显式选择集。
/// 未选中的档落 `Skipped` 行而不是静默缺失——否则下一轮看不出它是没跑还是跑失败。
fn tier_selection() -> Vec<String> {
    match std::env::var("JPA_SCALE_TIERS") {
        Ok(raw) => raw
            .split(',')
            .map(|item| item.trim().to_string())
            .filter(|item| !item.is_empty())
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// 顶格档未放开时的 `Skipped` 行：**数值列留空而不是填 0**（D-288）。
fn skipped_row(tier_id: &str, reason: &str) -> Row {
    Row {
        dataset_id: tier_id.to_string(),
        caliber: "build_compact",
        stage: "graph_build",
        nodes: 0,
        edges: 0,
        root_count: 0,
        policy: POLICY_LABEL_STRONG,
        stats: Stats {
            median_ms: 0.0,
            min_ms: 0.0,
            max_ms: 0.0,
            repeats: 0,
        },
        live_delta_bytes: 0,
        peak_bytes: 0,
        workers: 1,
        verdict: "Skipped",
        note: reason.to_string(),
    }
}

/// T2.3 —— 超预算三态实测（D-90 第 2 件）。
///
/// `graph::build` 的预算分支在**节点登记循环内**逐条判定（`graph.rs:314-320`），
/// 不是调用前的整体预检。因此这里断言的是可观测事实：拒绝**早于**全量建图
/// （`node_count ≈ capacity` 且明显小于负载），且增量低于放行档——
/// 而不是计划草案里那句「live_delta 完全未上抬」（真跑会红，那才是有价值的发现）。
#[test]
#[ignore = "D-90 规模曲线基线，由 scripts/baseline.sh 的 mem 步骤调用"]
fn budget_verdict_three_states_measured() {
    let _guard = lock_measurement();
    announce_knobs("tri-state");
    let tier = &TIERS[1];
    let policy = ReachabilityPolicy::StrongOnly;
    let (objects, edges, roots) = compact_workload(tier);
    let (d_objs, d_refs, d_roots) = domain_workload(&objects, &edges, &roots);
    let mut rows: Vec<Row> = Vec::new();

    // ① 放行：预算取分析层上限
    let (a_stats, a_delta, accepted) = bench_retain(1, || {
        graph::build(
            d_objs.iter(),
            d_refs.iter(),
            d_roots.iter(),
            policy,
            ANALYSIS_BUDGET_BYTES,
        )
        .expect("契约违例不应发生")
    });
    assert!(
        matches!(accepted.verdict(), GraphBuildVerdict::Accepted),
        "8 GiB 预算下 25 万节点应放行，实际 {:?}",
        accepted.verdict()
    );

    // ② 拒绝：把容量压到负载中段
    let want_nodes = (tier.nodes / 2) as u64;
    let tight_limit = (want_nodes as f64 * BYTES_PER_NODE_CONSERVATIVE).ceil() as u64;
    let capacity = max_nodes(tight_limit, BYTES_PER_NODE_CONSERVATIVE);
    let capacity_parse = max_nodes(tight_limit, BYTES_PER_NODE_PARSE_ONLY);
    let (r_stats, r_delta, rejected) = bench_retain(1, || {
        graph::build(
            d_objs.iter(),
            d_refs.iter(),
            d_roots.iter(),
            policy,
            tight_limit,
        )
        .expect("超预算是软降级，不是硬错误")
    });
    assert!(
        matches!(rejected.verdict(), GraphBuildVerdict::Rejected(_)),
        "容量 {capacity} < 负载 {} 时必须 Rejected，实际 {:?}",
        tier.nodes,
        rejected.verdict()
    );
    assert!(
        u64::from(rejected.node_count()) <= capacity + 1,
        "Rejected 档必须提前截断：node_count={} > capacity+1={}",
        rejected.node_count(),
        capacity + 1
    );
    assert!(
        r_delta < a_delta,
        "提前截断的分配量必须低于放行档：rejected={r_delta} accepted={a_delta}"
    );
    assert!(
        capacity_parse > capacity,
        "两口径反推的容量必须不同（否则 D-85 的修正失效）"
    );

    // ③ 降级：造悬空边
    let ctx = common::SnapshotCtx::new();
    let mut dangling_refs = d_refs.clone();
    for index in 0..1_000usize {
        dangling_refs.push(common::reference(
            &ctx,
            u64::try_from(d_refs.len()).expect("usize → u64") + index as u64,
            obj_id_of(index),
            // 快照里不存在的 objId ⇒ 悬空
            u64::MAX - index as u64,
            ReferenceStrength::Strong,
        ));
    }
    let (g_stats, g_delta, degraded) = bench_retain(1, || {
        graph::build(
            d_objs.iter(),
            dangling_refs.iter(),
            d_roots.iter(),
            policy,
            ANALYSIS_BUDGET_BYTES,
        )
        .expect("悬空是软降级，不是硬错误")
    });
    assert!(
        matches!(&degraded.verdict(), GraphBuildVerdict::Degraded(text) if !text.is_empty()),
        "Degraded 必须带非空 confidence_limit，实际 {:?}",
        degraded.verdict()
    );
    assert!(degraded.dangling_edges >= 1_000);

    let base = |stage: &'static str,
                stats: Stats,
                delta: u64,
                graph: &graph::ObjectGraph,
                verdict: &'static str,
                note: String| {
        Row {
            dataset_id: "synth-n2".to_string(),
            caliber: "build",
            stage,
            nodes: u64::from(graph.node_count()) - 1,
            edges: u64::from(graph.edge_count()),
            root_count: graph.root_count(),
            policy: POLICY_LABEL_STRONG,
            stats,
            live_delta_bytes: delta,
            peak_bytes: CountingGlobalAllocator::peak_bytes(),
            workers: 1,
            verdict,
            note,
        }
    };
    // `tri-state=1` 是给判读件的显式标记：这三行的 `(dataset, caliber, stage)` 与阶梯行
    // 完全重合，只能靠 `note` 区分。首版判读件用 `verdict=(Accepted|Rejected|Degraded)` 正则
    // 识别，结果把真实件 `gd-p10-h0` 的 `verdict=Degraded("597 条引用悬空")` 也一起滤掉
    // ——那是预算判定披露，不是同一负载的重复记录 ⇒ 求和少算了两个 stage（**PD-134**）。
    // 正则已收紧，这里再落一个不依赖标点的令牌，供后续轮次直接判定。
    rows.push(base(
        "graph_build",
        a_stats,
        a_delta,
        &accepted,
        "Measured",
        "tri-state=1;verdict=Accepted;limit=ANALYSIS_BUDGET_BYTES".to_string(),
    ));
    rows.push(base(
        "graph_build",
        r_stats,
        r_delta,
        &rejected,
        "Measured",
        format!(
            "tri-state=1;verdict=Rejected;capacity_conservative={capacity};capacity_parse_only={capacity_parse}"
        ),
    ));
    rows.push(base(
        "graph_build",
        g_stats,
        g_delta,
        &degraded,
        "Measured",
        format!(
            "tri-state=1;verdict=Degraded;dangling={}",
            degraded.dangling_edges
        ),
    ));
    write_rows(&rows);
    println!("超预算三态：Accepted/Rejected/Degraded 各一行已落盘");
}

/// T2.4 —— 并行分片探针（D-90 第 3 件 + 下一步判据）。
///
/// **这是探针不是特性**：`WP-P5-003:39` 写的「并行分片解析未实现（单线程确定序）」
/// 本轮不改。分片只在测试里做，用来回答两件事——
/// ① 分片结果与整体是否等价（不等价就是接线 **D-57** 之前必须先解的阻塞项）；
/// ② 收益是几条线程换来的（`gain@4 < 1.5` ⇒ 疑似带宽主导，接并行会加剧核间争抢）。
#[test]
#[ignore = "D-90 规模曲线基线，由 scripts/baseline.sh 的 mem 步骤调用"]
fn parallel_shard_gain_probe() {
    let _guard = lock_measurement();
    announce_knobs("probe");
    assert!(measure_enabled(), "未设 JPA_PERF_MEASURE=1 ⇒ 探针拒绝跑");
    let tier = &TIERS[2];
    let policy = ReachabilityPolicy::StrongOnly;
    let (objects, edges, roots) = compact_workload(tier);
    let nodes = u64::try_from(objects.len()).expect("usize → u64");

    // 整体基准（保留，供等价性对账）
    let full = graph::build_compact(&objects, &edges, &roots, policy);

    let mut rows: Vec<Row> = Vec::new();
    let mut median_by_workers: Vec<(u64, f64)> = Vec::new();

    for workers in [1u64, 2, 4, 8] {
        let started = Instant::now();
        let shards: Vec<(u64, u64, u64)> = std::thread::scope(|scope| {
            let shard_nodes = (objects.len() as u64).div_ceil(workers);
            let mut handles = Vec::new();
            for rank in 0..workers {
                let lo = usize::try_from(rank * shard_nodes)
                    .unwrap_or(usize::MAX)
                    .min(objects.len());
                let hi = usize::try_from(rank * shard_nodes + shard_nodes)
                    .unwrap_or(usize::MAX)
                    .min(objects.len());
                if lo >= hi {
                    continue;
                }
                let objects = &objects[..];
                let edges = &edges[..];
                let roots = &roots[..];
                handles.push(scope.spawn(move || {
                    let (e_lo, e_hi) = edge_bounds(lo, hi, objects.len(), edges.len());
                    let low_id = obj_id_of(lo);
                    let high_id = obj_id_of(hi.min(objects.len() - 1));
                    let shard_roots: CompactRoots = roots
                        .iter()
                        .copied()
                        .filter(|(obj_id, _)| *obj_id >= low_id && *obj_id <= high_id)
                        .collect();
                    let built = graph::build_compact(
                        &objects[lo..hi],
                        &edges[e_lo..e_hi],
                        &shard_roots,
                        policy,
                    );
                    (
                        u64::from(built.node_count()) - 1,
                        u64::from(built.edge_count()),
                        built.dangling_edges + built.root_count(),
                    )
                }));
            }
            handles
                .into_iter()
                .map(|handle| handle.join().expect("分片线程不得 panic"))
                .collect()
        });
        let elapsed_ms = started.elapsed().as_secs_f64() * 1_000.0;
        median_by_workers.push((workers, elapsed_ms));

        let node_sum: u64 = shards.iter().map(|(count, _, _)| *count).sum();
        let edge_sum: u64 = shards.iter().map(|(_, count, _)| *count).sum();
        let full_edges = u64::from(full.edge_count());

        // 节点集可分区 ⇒ 必须逐数相等；边**不可**分区（跨片目标在片内查不到
        // `obj_to_idx`，整条直接丢）⇒ 差额就是被丢掉的跨片边数。首轮实测这里写的
        // 公式把 `dangling + root_count` 掺进来，算出 989（恰好等于 root 数）而真实
        // 丢掉 461 032 条——那是「接线 D-57 前必须先解的阻塞项」本体，记错就丢了。
        let nodes_eq = node_sum == nodes;
        let cross_shard_edges = full_edges.saturating_sub(edge_sum);
        // 等价性不能只报节点：K=4 时 22% 的边根本没进任何分片，那是一次**不等价**的
        // 运行（只是节点数恰好对得上）。旧版这里无条件写 `equivalence=PASS`，
        // 与下面的 `cross-shard-dropped=395303` 自相矛盾（**PD-135**）。
        let equivalence = match (nodes_eq, cross_shard_edges) {
            (false, _) => "FAIL",
            (true, 0) => "PASS",
            (true, _) => "NODES-ONLY",
        };

        let gain = if workers == 1 {
            1.0
        } else {
            median_by_workers[0].1 / elapsed_ms.max(f64::EPSILON)
        };
        // 分片干的活比整体少（边被丢）， naive gain 把这部分当成速度→ **偏高**。
        // 这里同时落一个按边数归一的保守值：gain_adj = gain × W_K/W_full。
        let work_ratio = if full_edges == 0 {
            1.0
        } else {
            edge_sum as f64 / full_edges as f64
        };
        let gain_adj = gain * work_ratio;
        let mut note = format!(
            "探针非特性;gain@{workers}={gain:.2};gain-adj@{workers}={gain_adj:.2};\
             edge-work-ratio={work_ratio:.3};equivalence={equivalence};\
             cross-shard-dropped={cross_shard_edges};node-sum={node_sum}"
        );
        if cross_shard_edges > 0 {
            note.push_str(";blocker=D-406-cross-shard-edges");
        }
        if workers == 4 && gain_adj < 1.5 {
            note.push_str(";bandwidth-bound-suspect");
        }
        rows.push(Row {
            dataset_id: tier.id.to_string(),
            caliber: "synth_probe",
            stage: "graph_build",
            nodes,
            edges: edge_sum,
            root_count: u64::try_from(roots.len()).expect("usize → u64"),
            policy: POLICY_LABEL_STRONG,
            stats: Stats {
                median_ms: elapsed_ms,
                min_ms: elapsed_ms,
                max_ms: elapsed_ms,
                // repeats 记 1：并发分片再跑一轮会把上一轮的页留在 arena 里，
                // 第二轮的比值就不再是「同一负载同一线程数」的成本。
                repeats: 1,
            },
            live_delta_bytes: NO_LIVE_SAMPLE,
            peak_bytes: CountingGlobalAllocator::peak_bytes(),
            workers,
            verdict: "Measured",
            note,
        });
    }
    write_rows(&rows);
    assert_eq!(rows.len(), 4, "K ∈ {{1,2,4,8}} 必须各有一行");
    println!(
        "并行分片探针：{}",
        median_by_workers
            .iter()
            .map(|(workers, ms)| format!("K={workers}:{ms:.1}ms"))
            .collect::<Vec<_>>()
            .join(" ")
    );
}

/// 反解 `src_index = edge * nodes / total` 的单调映射，求 src 落在 `[lo, hi)` 的边区间。
///
/// 依赖 [`compact_workload`] 里「src 随 edge 单调不减」的构造事实——改了那里就必须改这里，
/// 所以两处都由同一个 `tier` 参数决定，不留隐式耦合。
fn edge_bounds(lo: usize, hi: usize, nodes: usize, total: usize) -> (usize, usize) {
    let start = (lo * total).div_ceil(nodes.max(1)).min(total);
    let end = (hi * total).div_ceil(nodes.max(1)).clamp(start, total);
    (start, end)
}
