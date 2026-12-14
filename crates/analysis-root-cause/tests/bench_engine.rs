//! P8 根因引擎开销基准（`JPA-04-012 §22/§27` 的可测面 · 交付件
//! `docs/reports/baseline/P8-检测开销画像.md` §4）。
//!
//! ## 量的是哪一段
//!
//! 根因侧的成本结构与检测侧不同：**假设数是有界的（§10 规则表 22 条）**，真正会
//! 长大的是「每条假设挂了多少证据」。所以本文件的规模轴是**证据数**而不是假设数，
//! 覆盖三个有超线性风险的核：
//!
//! 1. [`jpa_analysis_root_cause::ranking::assess`] 对 `supporting` / `contradicting`
//!    各做一次 `is_traceable()` 过滤 + 独立性分组去重（组键是字符串）；
//! 2. [`jpa_analysis_root_cause::api::RootCauseEngine::rank`] 的排序 + 并列判定
//!    （并列要回头比较分数向量，若写成 O(n²) 的两两比较，100 条假设就会显形）；
//! 3. [`jpa_analysis_root_cause::api::RootCauseEngine::conclude_with`] 里
//!    `ConclusionBuilder` 对 §16.4 六档的逐项扫描（含 `gaps` 与 `results` 的按假设
//!    归集，那是 join 形状的代码，最容易写成嵌套循环）。
//!
//! ## 夹具形态（必须写明，否则数字不可比）
//!
//! 证据分两形各测一次：
//! - **可溯源**（`chain_is_complete()` 为真：base 定位 + 标准化引用 + 分析结果引用 +
//!   推导说明）—— 产品导入链路的真实形状，`assess` 的全部统计都走这一形；
//! - **不可溯源**（只有标题与文字定位，无 provenance）—— POC-17 正式臂的证据行就是
//!   这一形（`crates/application/examples/poc17_engine_eval.rs::evidence_row` 不设
//!   provenance），因此两形之差同时量化了「证据接地与否」的成本与判定差。
//!
//! 口径与 `crates/kernel/tests/bench_types.rs`、`crates/analysis-anomaly/tests/bench_detect.rs`
//! 一致：手写 `black_box` 循环 + CSV，无 criterion（无网约束）⇒ **拦得住量级灾难，
//! 拦不住 20 % 级统计漂移**。必须显式 `--release`，故标 `#[ignore]`，由
//! `scripts/baseline.sh` 的 `p8` 步调用。
//!
//! ```text
//! cargo test --offline --release -p jpa-analysis-root-cause --test bench_engine -- --ignored --nocapture
//! ```
//! CSV 默认落 `docs/reports/baseline/p8-root-cause.csv`，可用 `JPA_P8_ROOT_CAUSE_CSV` 覆盖。

use std::hint::black_box;
use std::io::Write;
use std::path::PathBuf;
use std::time::Instant;

use jpa_analysis_root_cause::api::RootCauseEngine;
use jpa_analysis_root_cause::conclusion::{ConfirmationGate, RecommendationRisk};
use jpa_analysis_root_cause::evidence::{GapRecord, GapType};
use jpa_analysis_root_cause::hypothesis::RULES;
use jpa_analysis_root_cause::ranking::{assess, conflicts, HypothesisAssessment};
use jpa_analysis_root_cause::symptom_sniffer::SymptomSource;
use jpa_analysis_root_cause::verification::{
    ExecutionStatus, HypothesisImpact, VerificationMethod, VerificationResult,
};
use jpa_domain::finding::{Evidence, EvidenceLocator, EvidenceType, ProvenanceExt};
use jpa_domain::ids::AnalysisResultId;
use jpa_domain::kernel::{DataLocation, EvidenceId, Provenance, SourceKind, SourceMetadata};
use jpa_domain::relation::{EntityRef, EntityType};
use jpa_domain::root_cause::{
    DiagnosticSession, HypothesisOrigin, RootCauseHypothesis, SessionStatus,
};
use jpa_domain::temporal::{BoundaryType, ObservationWindow};
use jpa_kernel::{QualityState, Timestamp};

/// debug 档的哨兵放大系数（与 `bench_types.rs` 同值）。
const SENTRY_DEBUG_FACTOR: u64 = 40;

/// 每个操作的计时采样次数，取 **min**（与 `bench_detect.rs` 的 `TIMING_SAMPLES` 同法，
/// 理由见该处注释：微基准噪声是单侧的，一次抢占就能把放大比抬高到 2× 以上）。
const TIMING_SAMPLES: u32 = 3;

/// 一条操作的测量结果。
#[derive(Clone)]
struct Row {
    operation: &'static str,
    iters: u64,
    ns_per_op: f64,
    /// 最差一次采样（只打印不落盘，用来识别本机是否被争用）。
    worst_ns_per_op: f64,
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

const T0: i64 = 1_700_000_000_000;

fn window() -> ObservationWindow {
    ObservationWindow::new(
        Timestamp::from_unix_millis(T0),
        Timestamp::from_unix_millis(T0 + 60_000),
        BoundaryType::ClosedClosed,
    )
}

fn target() -> EntityRef {
    EntityRef::new(EntityType::JvmInstance, "jvm-1").expect("身份非空")
}

/// 造一条证据。`traceable` 决定是否补齐 §8.6 的四段链。
fn evidence(id: &str, group: &str, traceable: bool) -> Evidence {
    let mut item = Evidence::new(
        EvidenceId::new(),
        EvidenceType::MetricEvidence,
        format!("{id} 检出"),
        format!("bench:{id}"),
    )
    .expect("标题与来源非空");
    item.quality = QualityState::Observed;
    item.observation_time = Some(window());
    item.source_kind = SourceKind::Synthetic;
    item.locator = EvidenceLocator::FileByteRange {
        file: format!("{id}.log"),
        start: 0,
        end: 128,
    };
    item.independence = Some(jpa_domain::finding::EvidenceIndependence {
        origin_group: group.to_string(),
        derived_from: None,
    });
    if traceable {
        // `SourceMetadata::new` 会把五类版本显式标成「未采集」；基准要的是链路形状
        // 而不是版本真实性，故不伪造版本号。
        let mut ext = ProvenanceExt::new(Provenance::captured(
            SourceMetadata::new(SourceKind::Synthetic, id.to_string()),
            DataLocation::file(format!("{id}.log")),
        ));
        ext.raw_artifact = Some(format!("{id}.log"));
        ext.normalized_reference = Some(format!("metric:{id}"));
        ext.analysis_result = Some(AnalysisResultId::new());
        ext.derivation = Some(format!("{id} 由基准夹具推导"));
        item.provenance = Some(ext);
    }
    item
}

/// 造 `count` 条假设。`pinned = None` 循环取 §10 规则表（22 条，跳族 ⇒ §12 会报互斥）；
/// `pinned = Some(i)` 全部取 `RULES[i]` ⇒ 同族，`competition()` 永远给 COMPATIBLE。
/// 后者只在闸门形状自检里用：那里的对照必须只有闸门一个变量，否则 §12 的未解决
/// 互斥会把两例一律压到 INCONCLUSIVE，看上去像「闸门不管用」。
fn hypotheses(
    count: usize,
    per_hypothesis: usize,
    traceable: bool,
    pinned: Option<usize>,
) -> Vec<RootCauseHypothesis> {
    let target = target();
    (0..count)
        .map(|index| {
            let rule = &RULES[pinned.unwrap_or(index % RULES.len())];
            let mut hypothesis = RootCauseHypothesis::new(
                format!("h-{index}"),
                rule.family,
                rule.leaf,
                format!("{} 的基准陈述", rule.id),
                target.clone(),
                rule.mechanism,
                rule.expected_observations
                    .iter()
                    .map(|t| (*t).to_string())
                    .collect(),
                rule.refutation_conditions
                    .iter()
                    .map(|t| (*t).to_string())
                    .collect(),
                "PASSIVE_OBSERVATION",
                HypothesisOrigin::Rule,
            )
            .expect("规则表的每条都能成假设");
            hypothesis.supporting = (0..per_hypothesis)
                .map(|slot| {
                    evidence(
                        &format!("h-{index}-s-{slot}"),
                        &format!("g-{slot}"),
                        traceable,
                    )
                })
                .collect();
            // 反驳证据只挂一份且固定同组：独立性统计的分母要变，但不能让
            // 「全表都带反驳」把结论档位推离基准形态。
            hypothesis.contradicting = vec![evidence(&format!("h-{index}-c"), "g-c", traceable)];
            hypothesis
        })
        .collect()
}

fn assessments(
    count: usize,
    per_hypothesis: usize,
    traceable: bool,
    pinned: Option<usize>,
) -> Vec<HypothesisAssessment> {
    assess_all(&hypotheses(count, per_hypothesis, traceable, pinned))
}

/// 对一批假设逐条跑 `assess`（评估与假设必须同形，否则 `conclude_with` 的
/// id 对不上，结论侧拿不到分数）。
fn assess_all(hypotheses: &[RootCauseHypothesis]) -> Vec<HypothesisAssessment> {
    hypotheses
        .iter()
        .map(|hypothesis| {
            assess(
                hypothesis,
                true,
                None,
                1.0,
                VerificationMethod::PassiveObservation,
            )
        })
        .collect()
}

/// §16.5 三条跨模块判据全开的闸门。`ConfirmationGate` 不是 `Copy`，而计时闭包是
/// `FnMut` ⇒ 只能每次现构（三个 `bool` 的结构体，成本不显）。
const fn all_open_gate() -> ConfirmationGate {
    ConfirmationGate {
        temporal_is_compatible: true,
        target_identity_matches: true,
        competitors_are_assessed: true,
    }
}

fn session() -> DiagnosticSession {
    DiagnosticSession {
        id: "session:bench".to_string(),
        target: target(),
        problem_statement: "P8 根因引擎开销基准".to_string(),
        window: window(),
        status: SessionStatus::Open,
        context_quality: QualityState::Verified,
        created_at: Timestamp::from_unix_millis(T0),
    }
}

fn gaps(count: usize) -> Vec<GapRecord> {
    (0..count)
        .map(|index| GapRecord {
            id: format!("gap-{index}"),
            hypothesis_id: format!("h-{}", index % 10),
            kind: GapType::MissingProfile,
            reason: "基准夹具未采 CPU Profile".to_string(),
            impact: "无法区分应用热点与 JVM 内部".to_string(),
            required_collector: Some("collector-jfr".to_string()),
            required_window: Some(window()),
            estimated_cost: Some("60 s 采样窗口".to_string()),
            risk: RecommendationRisk::LowRisk,
        })
        .collect()
}

fn results(count: usize) -> Vec<VerificationResult> {
    (0..count)
        .map(|index| VerificationResult {
            id: format!("vr-{index}"),
            plan_id: format!("plan-{}", index % 10),
            hypothesis_id: format!("h-{}", index % 10),
            status: ExecutionStatus::Success,
            observed_evidence_ids: vec![format!("h-{}-s-0", index % 10)],
            expected_observation: "热点方法自身时间占比 > 40 %".to_string(),
            actual_observation: "实测 71 %".to_string(),
            impact: HypothesisImpact::Strengthen,
            quality: QualityState::Observed,
            limitations: Vec::new(),
            completed_at: Some(T0 + 1_000),
        })
        .collect()
}

/// 一条规模对照的测量结果（不在测量点断言，理由见 [`growth`]）。
struct Growth {
    label: &'static str,
    ratio: f64,
    limit: f64,
    small: &'static str,
    small_ns: f64,
    large: &'static str,
    large_ns: f64,
}

/// 放大比测量（与 `bench_detect.rs` 同法，比值与构建档位无关）。
///
/// 为什么只记录不断言（D-289）：就地 `assert!` 会把末尾的 CSV 落盘一起吞掉，
/// 于是「判红」与「无数据」同时发生，画像文档无法回填本轮读数。
fn growth(label: &'static str, small: &Row, large: &Row, limit: f64) -> Growth {
    let ratio = large.ns_per_op / small.ns_per_op.max(f64::EPSILON);
    eprintln!(
        "[linearity] {label}：×10 规模 → ×{:.1} 耗时（上界 ×{:.1}）",
        ratio, limit
    );
    Growth {
        label,
        ratio,
        limit,
        small: small.operation,
        small_ns: small.ns_per_op,
        large: large.operation,
        large_ns: large.ns_per_op,
    }
}

#[test]
#[ignore = "开销基准需要独占 CPU 且必须显式选 profile，不进常规测试轮；由 scripts/baseline.sh 的 p8 步调用"]
fn root_cause_operations_are_measured_and_linearity_is_guarded() {
    let engine = RootCauseEngine::new();
    let mut rows: Vec<Row> = Vec::new();
    let mut growths: Vec<Growth> = Vec::new();

    // —— 假设构造（§10 规则表 → 对象）——
    let target_for_new = target();
    let construct = bench(
        "hypothesis.new",
        200_000,
        700,
        "五条件校验 + 字符串复制（每条假设一次）",
        |_round| {
            let rule = &RULES[black_box(0)];
            RootCauseHypothesis::new(
                "h-bench",
                rule.family,
                rule.leaf,
                "基准陈述",
                target_for_new.clone(),
                rule.mechanism,
                vec!["预期观测".to_string()],
                vec!["反驳条件".to_string()],
                "PASSIVE_OBSERVATION",
                HypothesisOrigin::Rule,
            )
            .is_some()
        },
    );
    rows.push(construct);

    // —— assess：证据形状决定下界 ——
    let h_trace = hypotheses(1, 8, true, None);
    let h_plain = hypotheses(1, 8, false, None);
    let assess_8 = bench(
        "assess@8evidence.traceable",
        50_000,
        12_000,
        "§11 单条评估：溯源过滤 + 独立性分组（下界由下行克隆归因）",
        |_| {
            assess(
                black_box(&h_trace[0]),
                true,
                None,
                1.0,
                VerificationMethod::PassiveObservation,
            )
            .evidence_support
        },
    );
    rows.push(assess_8.clone());
    // —— 归因对照：`assess` 在 traceable 一形上的成本到底来自哪里 ——
    // `ranking::assess` 把可溯源证据 `cloned()` 成 `Vec<Evidence>` 再交给
    // `independent_origin_count`，一条 Evidence 的克隆要复制十余个 String 字段加整个
    // `ProvenanceExt`。首轮实测 `assess@8evidence.traceable` = 6 957 ns 而
    // `assess@8evidence.untraceable` = 133 ns，差口完全落在“多做的两次
    // `is_traceable()` + 克隆”上。没有本行，那个归因只是注释里的断言。
    let trace_support = &h_trace[0].supporting;
    rows.push(bench(
        "fixture.evidence_clone@8",
        50_000,
        12_000,
        "8 条可溯源证据的裸克隆（上一条的下界归因）",
        // `to_vec()` 与产品侧的 `into_iter().cloned().collect()` 逐元素等价（都是一次
        // `Evidence::clone()`），且外层 `black_box` 保证克隆不会被折成常量长度。
        |_| black_box(trace_support.to_vec()).len(),
    ));
    rows.push(bench(
        "assess@8evidence.untraceable",
        50_000,
        4_000,
        "同形但无 provenance 链（POC-17 正式臂的证据形状）",
        |_| {
            assess(
                black_box(&h_plain[0]),
                true,
                None,
                1.0,
                VerificationMethod::PassiveObservation,
            )
            .evidence_support
        },
    ));
    let heavy = hypotheses(1, 32, true, None);
    let assess_32 = bench(
        "assess@32evidence.traceable",
        10_000,
        60_000,
        "证据 ×4 的同一条假设（线性度对照）",
        |_| {
            assess(
                black_box(&heavy[0]),
                true,
                None,
                1.0,
                VerificationMethod::PassiveObservation,
            )
            .evidence_support
        },
    );
    rows.push(assess_32.clone());
    // 证据 ×4 ⇒ 容许 ×6（含排序/去重的常数项）。超出即说明分组键构造被写进了内层循环。
    // 这条对照的规模比是 ×4 而不是 ×10，所以直接记 `Growth` 而不走 `growth()`（后者
    // 的打印口径写死了「×10 规模」）。局部名带上 `assess_` 前缀：裸名 `growth` 会
    // 把同作用域后面的 `growth()` 调用遮成一个 f64。
    let assess_growth = assess_32.ns_per_op / assess_8.ns_per_op.max(f64::EPSILON);
    eprintln!(
        "[linearity] assess：证据 ×4 → ×{:.1} 耗时（上界 ×6.0）",
        assess_growth
    );
    growths.push(Growth {
        label: "assess（证据 ×4）",
        ratio: assess_growth,
        limit: 6.0,
        small: assess_8.operation,
        small_ns: assess_8.ns_per_op,
        large: assess_32.operation,
        large_ns: assess_32.ns_per_op,
    });

    // —— rank：假设数 ×10 ——
    let a_10 = assessments(10, 4, true, None);
    let a_100 = assessments(100, 4, true, None);
    let a_1000 = assessments(1_000, 4, true, None);
    let rank_100 = bench(
        "rank@100hypotheses",
        5_000,
        120_000,
        "§11.4 加权排序 + 并列判定",
        |_| {
            engine
                .rank(black_box(&a_100))
                .expect("归一化分量必可排序")
                .len()
        },
    );
    rows.push(bench(
        "rank@10hypotheses",
        50_000,
        12_000,
        "小表排序（一次诊断会话的典型规模）",
        |_| engine.rank(black_box(&a_10)).expect("可排序").len(),
    ));
    rows.push(rank_100.clone());
    let rank_1000 = bench(
        "rank@1000hypotheses",
        500,
        1_600_000,
        "×10 规模对照（远超规则表上界，只做量级哨兵）",
        |_| engine.rank(black_box(&a_1000)).expect("可排序").len(),
    );
    rows.push(rank_1000.clone());
    growths.push(growth("rank", &rank_100, &rank_1000, 20.0));

    // 排序核必须是幂等的：同输入两次结果序一致（§11.5 的可重放前提）。
    let first = engine.rank(&a_100).expect("可排序");
    let second = engine.rank(&a_100).expect("可排序");
    assert_eq!(
        first
            .iter()
            .map(|r| r.hypothesis_id.clone())
            .collect::<Vec<_>>(),
        second
            .iter()
            .map(|r| r.hypothesis_id.clone())
            .collect::<Vec<_>>(),
        "排序必须确定（并列项靠假设 id 兜底，否则两次运行给出不同榜首）"
    );

    // —— conclude_with：假设 ×10 + 缺口 + 验证结果 ——
    // 缺口与验证结果必须在计时外造好：它们是被测函数的入参，不是它的工作。
    // 写在闭包里的话，量到的是 GapRecord/VerificationResult 的构造成本
    // （两者各有 9/10 个字段，十个就是几千纳秒）。
    let session = session();
    let h_10 = hypotheses(10, 4, true, None);
    let h_100 = hypotheses(100, 4, true, None);
    let gap_10 = gaps(10);
    let gap_100 = gaps(100);
    let vr_10 = results(10);
    let vr_100 = results(100);
    let conclude_10 = bench(
        "conclude_with@10h/40ev/10gap",
        2_000,
        1_200_000,
        "§16 结论判定（含 rank + 六档扫描 + 缺口归集）",
        |_| {
            engine
                .conclude_with(
                    black_box(&session),
                    black_box(&a_10),
                    black_box(&h_10),
                    black_box(&gap_10),
                    black_box(&vr_10),
                    all_open_gate(),
                    // 基准量的是申报症状那一侧的完整管道；嗅探臂在下面单独形状自检。
                    SymptomSource::Declared,
                )
                .expect("判据齐备必须出结论")
                .status
                .label()
        },
    );
    rows.push(conclude_10.clone());
    let conclude_100 = bench(
        "conclude_with@100h/400ev/100gap",
        200,
        12_000_000,
        "×10 规模对照",
        |_| {
            engine
                .conclude_with(
                    black_box(&session),
                    black_box(&a_100),
                    black_box(&h_100),
                    black_box(&gap_100),
                    black_box(&vr_100),
                    ConfirmationGate::default(),
                    SymptomSource::Declared,
                )
                .expect("闸门缺项只是压档，不是失败")
                .status
                .label()
        },
    );
    rows.push(conclude_100.clone());
    // 上界 ×18 而不是更宽也不是更紧：
    // · 首轮实测 ×20.4 / ×21.8，根因不是「基准容忍度不够」，而是两处回表——
    //   `ConclusionBuilder::build`/`contributing_factors` 的 `max_by` 比较器，以及
    //   `ranking::conflicts` 内层每对假设的 `ranked.iter().find()`（后者把 §12 的
    //   全对枚乘上了 m，推成 O(n²·m)）。两处都改成一次建索引后，实测降到
    //   ×14.0–14.5（三次）；其中非-§12 部分单独量得严格 ×10.0。
    // · 保留的 §12 n² 项由 `conflicts` 两行单独量化（实测 ×96），它在 ×10 规模上
    //   占 conclude_with 的三分之一——所以混合上界不可能是 ×10，也不该是 ×100：
    //   ×18 既能容纳已解释的 §12 份额（余量 24 %），又仍低于回归形态的 20.4，
    //   即本条真的能抓住它被写出来时那个 bug。
    growths.push(growth("conclude_with", &conclude_10, &conclude_100, 18.0));

    // —— §12.2 全对枚举单独计量：这是 conclude_with 里唯一合法保留的超线性项 ——
    // 它必须被单独量出来，否则「conclude_with 接近线性」会把这条 n² 遮掉；
    // 量完之后，画像文档才能给出「假设数到多少条时 §12 开始支配」的结论。
    let ranked_10 = engine.rank(&a_10).expect("可排序");
    let ranked_100 = engine.rank(&a_100).expect("可排序");
    let conflicts_10 = bench(
        "conflicts@10hypotheses",
        20_000,
        40_000,
        "§12.2 全对枚举：n² 对，n ≤ 22（RULES 表长）",
        |_| conflicts(black_box(&ranked_10), black_box(&h_10)).len(),
    );
    let conflicts_100 = bench(
        "conflicts@100hypotheses",
        200,
        3_000_000,
        "×10 假设 ⇒ ×100 对（本行只验不超立方，线性度守卫不适用于它）",
        |_| conflicts(black_box(&ranked_100), black_box(&h_100)).len(),
    );
    rows.extend_from_slice(&[conflicts_10.clone(), conflicts_100.clone()]);
    let pair_growth = conflicts_100.ns_per_op / conflicts_10.ns_per_op.max(f64::EPSILON);
    eprintln!(
        "[quadratic] conflicts：×10 假设 → ×{:.1} 耗时（全对枚举预期 ×100，上限 ×130）",
        pair_growth
    );
    growths.push(Growth {
        label: "conflicts（全对枚举）",
        ratio: pair_growth,
        limit: 130.0,
        small: conflicts_10.operation,
        small_ns: conflicts_10.ns_per_op,
        large: conflicts_100.operation,
        large_ns: conflicts_100.ns_per_op,
    });

    // —— 结论档位的形状自检：闸门全开必须高于闸门全关（否则上面两个数在量同一条路径）——
    // 这里用同族夹具：跨族时 §12 的未解决互斥会把两例都压到 INCONCLUSIVE，
    // 那个红灯会被误读成「闸门没接上」（`ranking::conflicts` 的天花板）。
    let h_10_peers = hypotheses(10, 4, true, Some(0));
    let a_10_peers = assess_all(&h_10_peers);
    let open = engine
        .conclude_with(
            &session,
            &a_10_peers,
            &h_10_peers,
            &gap_10,
            &vr_10,
            all_open_gate(),
            SymptomSource::Declared,
        )
        .expect("可结论");
    let capped = engine
        .conclude_with(
            &session,
            &a_10_peers,
            &h_10_peers,
            &gap_10,
            &vr_10,
            ConfirmationGate::default(),
            SymptomSource::Declared,
        )
        .expect("可结论");
    // **护栏 2** 的形状自检（引擎公开面，不只是 `ConclusionBuilder` 单测）：
    // 闸门全开时换成「症状由嗅探得出」必须仍然降档。写成公开 API 层而不是
    // builder 层，是因为 `conclude_with` 中间还经了 rank / §12 / 自然档取大几道，
    // 任何一道把上限覆盖掉，护栏就只剩措辞。
    let sniffed = engine
        .conclude_with(
            &session,
            &a_10_peers,
            &h_10_peers,
            &gap_10,
            &vr_10,
            all_open_gate(),
            SymptomSource::Sniffed,
        )
        .expect("可结论");
    // 前置要说出来：下面的断言只在「闸门全开时强于 POSSIBLE」时才有信息量。
    // 不写这条，将来某个夹具改动让 open 自己就落到 POSSIBLE 以下，本臂会静默地
    // 什么都没验（`sniffed.status > open.status` 会变成错话而非红灯）。
    assert!(
        open.status < jpa_domain::root_cause::ConclusionStatus::Possible,
        "本臂前置不成立：闸门全开时就必须强于 POSSIBLE，否则压档无从观测（open={}）",
        open.status.label()
    );
    assert!(
        // `ConclusionStatus` 的 Ord 是「越大越弱」（Confirmed < Undetermined），
        // 因此「压到 POSSIBLE 或更弱」在序号上是 `>=`，而降档是序号变大。
        sniffed.status >= jpa_domain::root_cause::ConclusionStatus::Possible
            && sniffed.status > open.status,
        "闸门全开但症状来自嗅探时必须被压到 POSSIBLE 或更弱：\
         实测 open={} sniffed={}",
        open.status.label(),
        sniffed.status.label()
    );
    assert!(
        sniffed
            .limitations
            .iter()
            .any(|line| line.contains("SYMPTOM_INFERRED")),
        "降档必须逐条可定位（§16.5 末句），实测 limitations={:?}",
        sniffed.limitations
    );
    assert_ne!(
        open.status,
        capped.status,
        "三条跨模块判据全开与全关必须给出不同结论档，否则 §16.5 的闸门在基准里是装饰：\
         实测 open={} capped={}",
        open.status.label(),
        capped.status.label()
    );
    eprintln!(
        "[shape] 闸门全开 ⇒ {}；闸门全关 ⇒ {}（D-276 的降级面成立）",
        open.status.label(),
        capped.status.label()
    );

    // —— 哨兵判定 ——
    // —— 判定（**先算后判**，D-289：判定挪到 flush 之后）——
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
                "{} 放大 {:.1}×，超过 {:.1}× 上界（{} = {:.0} ns，{} = {:.0} ns）\
                 —— 疑似写成嵌套循环",
                g.label, g.ratio, g.limit, g.small, g.small_ns, g.large, g.large_ns
            )
        })
        .collect();

    // —— 落盘 ——
    let path = match std::env::var("JPA_P8_ROOT_CAUSE_CSV") {
        Ok(raw) => PathBuf::from(raw),
        Err(_) => PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(|parent| parent.parent())
            .expect("workspace 根必须可定位")
            .join("docs/reports/baseline/p8-root-cause.csv"),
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

    // 红灯必须在数据之后：这两条是「测量结论」，判红时本轮的 ns/op 已经进了表。
    assert!(
        breached.is_empty(),
        "以下操作越过量级哨兵（{} 档实测，每操作 {} 次采样取最优）：\n{}",
        profile(),
        TIMING_SAMPLES,
        breached.join("\n")
    );
    assert!(
        over.is_empty(),
        "以下规模对照越过上界（{} 档实测）：\n{}",
        profile(),
        over.join("\n")
    );
}
