//! P8 检测开销基准（`JPA-04-011 §22` 的可测面 · 交付件 `docs/reports/baseline/P8-检测开销画像.md`）。
//!
//! ## 为什么这条基准必须存在
//!
//! P7 的开销画像量的是**在线采集**（真机 JVM + `jcmd` 墙钟），而 P8 的检测是**纯离线
//! 库内计算**：它的性能灾难不是「目标变慢」，而是「一次检测吃掉用户几分钟」。P8 有
//! 三处天然超线性风险，全部是本仓库自研的核：
//!
//! 1. [`jpa_analysis_anomaly::normalizer::percentile`] 每次调用**复制 + 排序**切片
//!    （O(n log n)）—— 变化点检测与稳健尺度都要用它；
//! 2. [`jpa_analysis_anomaly::detectors::change_point`] 的尺度段若从「常数长度参考段」
//!    改成「全序列分位」，每次检测会多排一遍全序列；
//! 3. [`jpa_analysis_anomaly::pipeline::group`] 的分组键来自 `key_for()` 的字符串构造，
//!    若键在每次比较里重算，聚合就从 O(n log n) 掉到 O(n² )。
//!
//! 这三处**没有一条功能断言能拦住**：结果完全正确，只是慢。所以本文件量的是
//! **长度放大比**而不只是绝对速度，并把放大比写成硬断言。
//!
//! ## 口径（与 `crates/kernel/tests/bench_types.rs` 同法，故读法一致）
//!
//! - 手写 `black_box` 计时循环 + CSV 落盘，**不是** criterion：本机无网、criterion
//!   不在 cargo 缓存内（同 `bench_types.rs` 头注的约束）。⇒ 无多次采样分布、无置信
//!   区间、无反优化校验，只能拦量级灾难，拦不住 20 % 级统计漂移（该限制进画像文档）。
//! - **必须显式选 profile**：debug/release 差一个数量级，混进同一张表会误导。
//!   因此本测试标 `#[ignore]`，由 `scripts/baseline.sh` 的 `p8` 步以 `--release` 调用。
//! - 哨兵数值取**首轮 release 实测上取整再放宽**（实测行见画像文档 §2）。debug 档统一
//!   乘 [`SENTRY_DEBUG_FACTOR`]，否则得到一个「debug 下必红」而没有信息量的红灯。
//!
//! 运行方式：
//! ```text
//! cargo test --offline --release -p jpa-analysis-anomaly --test bench_detect -- --ignored --nocapture
//! ```
//! CSV 默认落 `docs/reports/baseline/p8-detect.csv`（列与 `kernel-types.csv` 同构），
//! 可用 `JPA_P8_DETECT_CSV` 覆盖；设为 `/dev/null` 即只打印不落盘。

use std::collections::BTreeMap;
use std::hint::black_box;
use std::io::Write;
use std::path::PathBuf;
use std::time::Instant;

use jpa_analysis_anomaly::baseline::RollingBaseline;
use jpa_analysis_anomaly::detectors::{
    burst, change_point, correlate, statistical, threshold, trend,
};
use jpa_analysis_anomaly::domains::{Domain, DomainSignals};
use jpa_analysis_anomaly::model::{MetricPoint, MetricSeries, MetricUnit};
use jpa_analysis_anomaly::normalizer::{aggregate, percentile, Aggregation};
use jpa_analysis_anomaly::pipeline::{
    advance, group, DetectionInput, DetectionPipeline, Grouping, LifecycleEvent,
};
use jpa_analysis_anomaly::quality::{Freshness, Reliability, Sufficiency};
use jpa_domain::anomaly::{
    AnomalyCandidate, AnomalyState, AnomalyType, CoverageRatio, ThresholdPolicy,
};
use jpa_domain::ids::MetricId;
use jpa_domain::quality::{AbsentReason, Presence};
use jpa_domain::relation::{EntityRef, EntityType};
use jpa_domain::temporal::{BoundaryType, ComparableState, ObservationWindow};
use jpa_kernel::{QualityState, Timestamp};

/// debug 档的哨兵放大系数（与 `bench_types.rs` 同值，理由见其注释）。
const SENTRY_DEBUG_FACTOR: u64 = 40;

/// 线性度对照的短序列迭代次数。
const ITERS_SHORT: u64 = 20_000;
/// 线性度对照的长序列迭代次数（×10 数据量，故迭代除以 10）。
const ITERS_LONG: u64 = 2_000;

/// 每个操作的计时采样次数（D-289 的修法之一）。
///
/// 为什么是「重复采样取 **min**」而不是取 mean/median：`20261207T025758Z` 权威轮里
/// `detectors.threshold` 的放大比测到 **25.1×**（越过 15× 上界而判红），而事后独占
/// CPU 复跑三次是 11.0 / 11.3 / 11.5× —— 单次采样的整段循环窗口（本例 ~28 ms）只要
/// 被抢占一次，那段时间就全额计进 `ns_per_op`。微基准的噪声是**单侧**的（只会因抢占、
/// 降频、缺页而变慢，不会凭空变快），所以最小观测值才是最接近真值的估计；median 仍
/// 带着污染，mean 更差。取 min 后放大比对残留争用的敏感度从 2× 降到 ~1.1×。
const TIMING_SAMPLES: u32 = 3;

/// 一条操作的测量结果。
#[derive(Clone)]
struct Row {
    /// 操作名（进 CSV 主键，改名等于换基线）。
    operation: &'static str,
    iters: u64,
    ns_per_op: f64,
    /// 最差一次采样的 ns/op（只打印不落盘：用它判断本机是否被争用，争用重到
    /// 最差/最优 > 2 时本轮绝对哨兵不可信，画像文档 §3 的口径同样要求记录该比值）。
    worst_ns_per_op: f64,
    /// 量级哨兵（纳秒）。越界即认定出现性能灾难，测试失败。
    sentinel_ns: u64,
    note: &'static str,
}

const fn profile() -> &'static str {
    if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    }
}

/// 计时一段循环。先预热：懒绑定符号、页表建立、分支预测器冷启动都是一次性开销。
fn bench<T>(
    operation: &'static str,
    iters: u64,
    sentinel_ns: u64,
    note: &'static str,
    mut f: impl FnMut(u64) -> T,
) -> Row {
    let warmup = iters.min(2_048);
    for i in 0..warmup {
        black_box(f(i));
    }
    let mut best = f64::INFINITY;
    let mut worst = 0.0_f64;
    for _ in 0..TIMING_SAMPLES {
        let start = Instant::now();
        for i in 0..iters {
            black_box(f(i));
        }
        let sample = start.elapsed().as_nanos() as f64 / iters as f64;
        best = best.min(sample);
        worst = worst.max(sample);
    }
    let ns_per_op = best;
    let budget = if cfg!(debug_assertions) {
        sentinel_ns.saturating_mul(SENTRY_DEBUG_FACTOR)
    } else {
        sentinel_ns
    };
    eprintln!(
        "[bench:{}] {operation}: {} iters ×{} 采样 → {:.1} ns/op（最差 {:.1}，哨兵 {} ns）",
        profile(),
        iters,
        TIMING_SAMPLES,
        ns_per_op,
        worst,
        budget
    );
    Row {
        operation,
        iters,
        ns_per_op,
        worst_ns_per_op: worst,
        sentinel_ns: budget,
        note,
    }
}

/// 确定性序列生成器（不许用 `Instant` 或随机源：基线必须可复算，否则两次运行的
/// 放大比差分会混进「序列本身变了」）。
struct Lcg(u64);

impl Lcg {
    fn next_f64(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        // 取高位作 [0,1) 浮点：值随迭代变化 ⇒ 编译器无法把循环折叠成常量。
        ((self.0 >> 11) as f64) / (1u64 << 53) as f64
    }
}

/// 造一条长度为 `len` 的序列，值域 0~100（与 `p99_latency_ms` 阈值同量级）。
fn series(len: usize) -> MetricSeries {
    let mut rng = Lcg(0x5EED_1234_5678_9ABC);
    MetricSeries {
        metric: MetricId::new(),
        target: EntityRef::new(EntityType::JvmInstance, "jvm-1").expect("身份非空"),
        unit: MetricUnit::Millis,
        points: (0..len)
            .map(|index| MetricPoint {
                collected_at: 1_000 + index as i64 * 1_000,
                value: rng.next_f64() * 100.0,
            })
            .collect(),
        window: ObservationWindow::new(
            Timestamp::from_unix_millis(1_000),
            Timestamp::from_unix_millis(1_000 + len as i64 * 1_000),
            BoundaryType::ClosedOpen,
        ),
        coverage: CoverageRatio {
            got: len,
            want: len,
        },
    }
}

fn values(len: usize) -> Vec<f64> {
    let mut rng = Lcg(0xC0FF_EE00_0000_0001);
    (0..len).map(|_| rng.next_f64() * 100.0).collect()
}

/// 八域全开的流水线输入（信号取「会越界」的一侧，免得量到的是提前返回的空路径）。
fn pipeline_input() -> DetectionInput {
    DetectionInput {
        target: EntityRef::new(EntityType::JvmInstance, "jvm-1").expect("身份非空"),
        domains: Domain::ALL.to_vec(),
        signals: DomainSignals {
            cpu_utilization: Presence::Measured(0.97),
            heap_used_ratio: Presence::Measured(0.93),
            heap_valley_rise_bytes_per_second: Presence::Measured(8_000_000.0),
            gc_time_ratio: Presence::Measured(0.42),
            gc_per_minute: Presence::Measured(60.0),
            thread_count: Presence::Measured(900.0),
            blocked_ratio: Presence::Measured(0.55),
            safepoint_max_ms: Presence::Measured(900.0),
            top_method_share: Presence::Measured(0.71),
            p99_latency_ms: Presence::Measured(4_500.0),
            downstream_share: Presence::Measured(0.88),
        },
        comparability: ComparableState::Direct,
        window: Some(ObservationWindow::new(
            Timestamp::from_unix_millis(1_000),
            Timestamp::from_unix_millis(61_000),
            BoundaryType::ClosedOpen,
        )),
        reliability: Reliability {
            coverage: CoverageRatio { got: 60, want: 60 },
            sufficiency: Sufficiency::Enough,
            freshness: Freshness::Current,
            time_alignment: QualityState::Verified,
        },
        impact_share: 0.6,
        detected_at: 61_000,
    }
}

/// 一条线性度对照的**测量结果**（不在测量点断言，见 [`growth`] 的理由）。
struct Growth {
    label: &'static str,
    ratio: f64,
    limit: f64,
    short: &'static str,
    short_ns: f64,
    long: &'static str,
    long_ns: f64,
}

/// 长度 ×10 时的放大比测量。
///
/// 为什么这里**只记录不断言**（D-289）：原先 `assert!` 就地触发，而落盘在函数末尾
/// ⇒ 一条放大比判红就把整批 CSV 行一起吞掉（`20261207T025758Z` 的 `p8-detect.csv`
/// 因此零新行，画像文档 §2 无数据可回填）。失败形态必须是「红 + 有数据」，不能是
/// 「红 + 空表」。判定统一放到 `flush` 之后，本函数照样打印读数以便逐条核对。
///
/// 为什么比值能与构建档位无关（放量的硬断言因此不必锁死 release）：比值是**同一档位
/// 内**两次测量的商，debug/release 的常数因子相除抵消（`bench_types.rs` 的脱敏线性度
/// 同法），所以这条判定在 debug 下同样成立，而绝对哨兵在 debug 下才需要放大。
fn growth(label: &'static str, short: &Row, long: &Row, limit: f64) -> Growth {
    let ratio = long.ns_per_op / short.ns_per_op.max(f64::EPSILON);
    eprintln!(
        "[linearity] {label}：×10 长度 → ×{:.1} 耗时（上界 ×{:.1}）",
        ratio, limit
    );
    Growth {
        label,
        ratio,
        limit,
        short: short.operation,
        short_ns: short.ns_per_op,
        long: long.operation,
        long_ns: long.ns_per_op,
    }
}

#[test]
#[ignore = "开销基准需要独占 CPU 且必须显式选 profile，不进常规测试轮；由 scripts/baseline.sh 的 p8 步调用"]
fn detection_operations_are_measured_and_linearity_is_guarded() {
    let policy = ThresholdPolicy::default();
    let mut rows: Vec<Row> = Vec::new();
    let mut growths: Vec<Growth> = Vec::new();

    // —— 归一化原语：所有检测器的公共下界 ——
    let v_1k = values(1_000);
    let v_10k = values(10_000);
    rows.push(bench(
        "normalizer.aggregate.mean@1k",
        ITERS_SHORT,
        4_000,
        "每序列一次的均值（§5.3）",
        |_| aggregate(black_box(&v_1k), Aggregation::Mean).expect("有限值必须可聚合"),
    ));
    rows.push(bench(
        "normalizer.percentile.p50@1k",
        ITERS_SHORT,
        12_000,
        "排序型分位：O(n log n) 的本族代表",
        |_| percentile(black_box(&v_1k), 50.0),
    ));
    let mean_10k = bench(
        "normalizer.aggregate.mean@10k",
        ITERS_LONG,
        40_000,
        "同操作 ×10 长度（线性度对照）",
        |_| aggregate(black_box(&v_10k), Aggregation::Mean).expect("有限值必须可聚合"),
    );
    rows.push(mean_10k.clone());
    growths.push(growth("aggregate.mean", &rows[0], &mean_10k, 15.0));
    let p50_10k = bench(
        "normalizer.percentile.p50@10k",
        ITERS_LONG,
        160_000,
        "分位排序 ×10 长度",
        |_| percentile(black_box(&v_10k), 50.0),
    );
    rows.push(p50_10k.clone());
    // n log n：×10 长度的理论放大 ≈ 10 × (log 10k / log 1k) ≈ 13.3 ⇒ 上界 20×。
    growths.push(growth("percentile.p50", &rows[1], &p50_10k, 20.0));

    // —— 基线构造与尺度 ——
    let base_1k = RollingBaseline::from_samples(MetricUnit::Millis, &v_1k, 512);
    let base_10k = RollingBaseline::from_samples(MetricUnit::Millis, &v_10k, 512);
    rows.push(bench(
        "baseline.from_samples@1k",
        ITERS_SHORT,
        30_000,
        "滚动基线单遍重建（§7.2，reservoir=512）",
        |_| RollingBaseline::from_samples(MetricUnit::Millis, black_box(&v_1k), 512).observed_count,
    ));
    rows.push(bench(
        "baseline.robust_stddev@1k",
        ITERS_SHORT,
        20_000,
        "1.4826·MAD：每个统计检测都要一次",
        |_| black_box(&base_1k).robust_stddev().unwrap_or(0.0),
    ));
    let robust_10k = bench(
        "baseline.robust_stddev@10k",
        ITERS_LONG,
        200_000,
        "同操作 ×10 长度",
        |_| black_box(&base_10k).robust_stddev().unwrap_or(0.0),
    );
    rows.push(robust_10k.clone());

    // —— 六类检测器（§8 / §10 / §11 / §12 / §9）——
    let s_1k = series(1_000);
    let s_10k = series(10_000);
    let threshold_short = bench(
        "detectors.threshold@1k",
        ITERS_SHORT,
        8_000,
        "§8 绝对阈值（含 validate + 聚合）",
        |_| {
            threshold(
                black_box(&s_1k),
                "cpu.utilization.high",
                50.0,
                Presence::Absent(AbsentReason::NotRequested),
                AnomalyType::Metric,
                policy.min_samples,
            )
            .expect("合法序列必须可检")
            .map(|detection| detection.strength_permille)
        },
    );
    let threshold_long = bench(
        "detectors.threshold@10k",
        ITERS_LONG,
        80_000,
        "同操作 ×10 长度",
        |_| {
            threshold(
                black_box(&s_10k),
                "cpu.utilization.high",
                50.0,
                Presence::Absent(AbsentReason::NotRequested),
                AnomalyType::Metric,
                policy.min_samples,
            )
            .expect("合法序列必须可检")
            .map(|detection| detection.strength_permille)
        },
    );
    rows.extend_from_slice(&[threshold_short.clone(), threshold_long.clone()]);
    growths.push(growth("threshold", &threshold_short, &threshold_long, 15.0));

    let trend_short = bench(
        "detectors.trend@1k",
        ITERS_SHORT,
        20_000,
        "§10 最小二乘斜率（单遍求和）",
        |_| {
            trend(
                black_box(&s_1k),
                "heap.valley.trend",
                5.0,
                policy.min_samples,
            )
            .expect("合法序列必须可检")
            .map(|detection| detection.strength_permille)
        },
    );
    let trend_long = bench(
        "detectors.trend@10k",
        ITERS_LONG,
        200_000,
        "同操作 ×10 长度",
        |_| {
            trend(
                black_box(&s_10k),
                "heap.valley.trend",
                5.0,
                policy.min_samples,
            )
            .expect("合法序列必须可检")
            .map(|detection| detection.strength_permille)
        },
    );
    rows.extend_from_slice(&[trend_short.clone(), trend_long.clone()]);
    growths.push(growth("trend", &trend_short, &trend_long, 15.0));

    let change_short = bench(
        "detectors.change_point@1k",
        ITERS_SHORT,
        30_000,
        "§11 变化点：常数参考段 + MAD 尺度",
        |_| {
            change_point(
                black_box(&s_1k),
                "gc.frequency.change",
                3.0,
                policy.min_samples,
            )
            .expect("合法序列必须可检")
            .map(|detection| detection.strength_permille)
        },
    );
    let change_long = bench(
        "detectors.change_point@10k",
        ITERS_LONG,
        300_000,
        "同操作 ×10 长度",
        |_| {
            change_point(
                black_box(&s_10k),
                "gc.frequency.change",
                3.0,
                policy.min_samples,
            )
            .expect("合法序列必须可检")
            .map(|detection| detection.strength_permille)
        },
    );
    rows.extend_from_slice(&[change_short.clone(), change_long.clone()]);
    // 参考段与尺度窗都是**常数长度**（§11.2 的 clamp(2,4)），对整条序列只有一次
    // O(n) 扫描 ⇒ ×10 长度容许 ×15。若哪天有人把尺度改成「全序列分位」，
    // 这里会先量到 n log n 与一次额外排序的放大，而不是等用户在 10 万点上等半天。
    growths.push(growth("change_point", &change_short, &change_long, 15.0));

    let buckets_1k: Vec<Option<f64>> = v_1k.iter().copied().map(Some).collect();
    let buckets_10k: Vec<Option<f64>> = v_10k.iter().copied().map(Some).collect();
    let burst_short = bench(
        "detectors.burst@1k",
        ITERS_SHORT,
        4_000,
        "§12 突发：桶峰值扫描",
        |_| {
            burst(
                black_box(&buckets_1k),
                "gc.burst.high",
                50.0,
                AnomalyType::Runtime,
            )
            .expect("合法桶必须可检")
            .map(|detection| detection.strength_permille)
        },
    );
    let burst_long = bench(
        "detectors.burst@10k",
        ITERS_LONG,
        40_000,
        "同操作 ×10 长度",
        |_| {
            burst(
                black_box(&buckets_10k),
                "gc.burst.high",
                50.0,
                AnomalyType::Runtime,
            )
            .expect("合法桶必须可检")
            .map(|detection| detection.strength_permille)
        },
    );
    rows.extend_from_slice(&[burst_short.clone(), burst_long.clone()]);
    growths.push(growth("burst", &burst_short, &burst_long, 15.0));

    // 哨兵 15 µs 而不是 8 µs 的依据（release 首轮实测 10 132 ns）：`statistical` 每次
    // 调用都重算一遍 `robust_stddev()`（§9.1 的 1.4826·MAD 要在 reservoir 上排序），
    // 实测 `baseline.robust_stddev@1k` = 6 763 ns ⇒ 本条的下界由尺度重算支配。
    // 这条量级必须留着：它是「每样本每指标一次 z-score」路径的真实单价，改成缓存
    // 尺度会让基线更新语义（§7.6）失效，属于 V1.1 的裁定而不是本轮的优化。
    rows.push(bench(
        "detectors.statistical@1k",
        ITERS_SHORT,
        15_000,
        "§9 z-score：基线只读、标量入参 ⇒ 与序列长度无关，但每次重算 MAD 尺度",
        |_| {
            statistical(
                black_box(&base_1k),
                99.0,
                61_000,
                "cpu.utilization.statistical",
                3.0,
                policy.min_samples,
            )
            .expect("充分基线必须可判")
            .map(|detection| detection.strength_permille)
        },
    ));

    // —— §13 规则式关联（两条 Detection 合并，常数成本）——
    let left = threshold(
        &s_1k,
        "cpu.utilization.high",
        50.0,
        Presence::Absent(AbsentReason::NotRequested),
        AnomalyType::Metric,
        policy.min_samples,
    )
    .expect("可检")
    .expect("值域 0~100 必然越上界 50");
    let right = threshold(
        &s_1k,
        "gc.time-ratio.high",
        40.0,
        Presence::Absent(AbsentReason::NotRequested),
        AnomalyType::Metric,
        policy.min_samples,
    )
    .expect("可检")
    .expect("值域 0~100 必然越上界 40");
    rows.push(bench(
        "detectors.correlate",
        200_000,
        200,
        "§13 共现合并：不得复制序列",
        |_| {
            correlate(
                black_box(&left),
                black_box(&right),
                60_000,
                "cpu+gc.co-window",
            )
            .expect("规则式必须受支持")
            .map(|detection| detection.strength_permille)
        },
    ));

    // —— 流水线：八域全开 + 聚合 + 生命周期 ——
    let pipeline = DetectionPipeline::new(policy);
    let input = pipeline_input();
    rows.push(bench(
        "pipeline.detect.8domains",
        5_000,
        30_000,
        "一次完整检测（§26.1 的 API 粒度）",
        |_| {
            pipeline
                .detect(black_box(&input))
                .expect("可比输入必须出结果")
                .candidates
                .len()
        },
    ));
    let output = pipeline.detect(&input).expect("流水线可跑");
    assert!(
        !output.candidates.is_empty(),
        "八域越界信号必须至少产出一条候选，否则本基准量的是空路径"
    );
    rows.push(bench(
        "pipeline.group",
        ITERS_SHORT,
        3_000,
        "§18 按目标聚合（键构造不得每次重算）",
        |_| {
            group(black_box(&output.candidates), Grouping::Target)
                .expect("本域聚合必须受支持")
                .groups
                .len()
        },
    ));
    rows.push(bench(
        "pipeline.lifecycle_advance",
        200_000,
        200,
        "§19 状态机推进（每次事件一次）",
        |_| {
            advance(black_box(AnomalyState::Detected), LifecycleEvent::Activate)
                .expect("合法迁移必须成功")
                .label()
        },
    ));

    // —— 聚合的规模线性度：候选数 ×10 ——
    let mut many: Vec<AnomalyCandidate> = Vec::new();
    for round in 0..10_u64 {
        let mut scoped = input.clone();
        scoped.detected_at = 61_000 + i64::try_from(round).expect("小整数");
        many.extend(pipeline.detect(&scoped).expect("可跑").candidates);
    }
    let group_short = bench(
        "pipeline.group@1x",
        ITERS_SHORT,
        3_000,
        "候选数基准（单轮）",
        |_| {
            group(black_box(&output.candidates), Grouping::Target)
                .expect("可聚合")
                .groups
                .len()
        },
    );
    let group_long = bench(
        "pipeline.group@10x",
        ITERS_LONG,
        30_000,
        "候选数 ×10（同键规模放大）",
        |_| {
            group(black_box(&many), Grouping::Target)
                .expect("可聚合")
                .groups
                .len()
        },
    );
    rows.extend_from_slice(&[group_short.clone(), group_long.clone()]);
    growths.push(growth("group", &group_short, &group_long, 15.0));
    let keyed = count_keys(&many);
    assert!(
        keyed <= 1,
        "同一目标的候选必须落进同一组（实测 {keyed} 组）：分组键若掺进了检测时刻，\
         一次检测会被拆成 N 组，聚合语义当场失效"
    );

    // —— 哨兵判定（**先算后判**：判定挪到落盘之后，D-289）——
    let breached: Vec<String> = rows
        .iter()
        .filter(|row| row.ns_per_op > row.sentinel_ns as f64)
        .map(|row| {
            format!(
                "{} = {:.0} ns/op，超过哨兵 {} ns",
                row.operation, row.ns_per_op, row.sentinel_ns
            )
        })
        .collect();
    // 采样离散度：`worst > 2 × best` 说明本机在这段窗口里被争用过，绝对哨兵的读数
    // 因此可疑（放大比不受影响——两侧同受污染）。只打印不判红：争用是环境问题，
    // 把它写成断言会得到一个「换台机器就红」的红灯；但它必须进原始日志，供
    // `P8-检测开销画像.md` §3 逐条披露本轮的可信度。
    let contended: Vec<String> = rows
        .iter()
        .filter(|row| row.worst_ns_per_op > 2.0 * row.ns_per_op)
        .map(|row| {
            format!(
                "{}：最优 {:.0} ns／最差 {:.0} ns（{} 次采样离散 {:.1}×）",
                row.operation,
                row.ns_per_op,
                row.worst_ns_per_op,
                TIMING_SAMPLES,
                row.worst_ns_per_op / row.ns_per_op.max(f64::EPSILON)
            )
        })
        .collect();
    if contended.is_empty() {
        eprintln!("[contention] 全部操作的采样离散 < 2×，本轮独占 CPU 成立");
    } else {
        {
            eprintln!(
                "[contention] 以下操作的采样离散 ≥ 2×（绝对哨兵可疑，放大比仍可用）：\n{}",
                contended.join("\n")
            );
        }
    }
    let over: Vec<String> = growths
        .iter()
        .filter(|g| g.ratio > g.limit)
        .map(|g| {
            format!(
                "{} 的序列长度 ×10 后单次耗时放大 {:.1}×，超过 {:.1}× 上界（{} = {:.0} ns，{} = {:.0} ns）\
                 —— 疑似引入超线性扫描",
                g.label, g.ratio, g.limit, g.short, g.short_ns, g.long, g.long_ns
            )
        })
        .collect();

    // —— 落盘 ——
    let path = match std::env::var("JPA_P8_DETECT_CSV") {
        Ok(raw) => PathBuf::from(raw),
        Err(_) => PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|p| p.parent())
            .expect("workspace 根必须可定位")
            .join("docs/reports/baseline/p8-detect.csv"),
    };
    if !path.file_name().map(|name| name == "null").unwrap_or(false) {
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
            writeln!(
                file,
                "captured_at_unix_ms,profile,operation,iters,ns_per_op,sentinel_ns,note"
            )
            .expect("写入必须成功");
        }
        let captured = Timestamp::now()
            .unix_millis()
            .expect("墙钟时刻必须可规整")
            .max(0);
        for row in &rows {
            writeln!(
                file,
                "{},{},{},{},{:.1},{},{}",
                captured,
                profile(),
                row.operation,
                row.iters,
                row.ns_per_op,
                row.sentinel_ns,
                row.note
            )
            .expect("写入必须成功");
        }
        file.flush().expect("落盘必须完成");
        eprintln!("已写出 {} 行测量到 {}", rows.len(), path.display());
    }

    // —— 判定（务必在 flush 之后，D-289）——
    // 为什么断言全部后置：哨兵与线性度是「测量结论」，它们的红灯必须与那一批的
    // ns/op 读数同时存在，否则画像文档 §2 只会得到「上一轮的旧行」而看不出本轮红在哪。
    // 仍留在原位的 `assert!`（候选为空、分组键掺进检测时刻）是「测量前置条件」：
    // 那种情况下数字量的是别的路径，落盘反而污染基线。
    assert!(
        breached.is_empty(),
        "以下操作越过量级哨兵（{} 档实测，每操作 {} 次采样取最优）：\n{}",
        profile(),
        TIMING_SAMPLES,
        breached.join("\n")
    );
    assert!(
        over.is_empty(),
        "以下线性度对照越过上界（{} 档实测）：\n{}",
        profile(),
        over.join("\n")
    );
}

/// 按分组键去重计数（与 `group()` 用同一个键函数，用来证伪「键掺进了检测时刻」）。
fn count_keys(candidates: &[AnomalyCandidate]) -> usize {
    let mut seen = BTreeMap::new();
    for candidate in candidates {
        seen.insert(Grouping::Target.key_for(candidate), ());
    }
    seen.len()
}
