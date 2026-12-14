//! M3 跨 dump 配对的**身份纪律 + hash join 成本**用例（计划「测试计划」第 6 行）。
//!
//! # 这个文件必须回答的两个问题
//!
//! 1. **配对到底按什么发生**。`application/src/memory_service.rs` 开头写着域内已
//!    否决「objId 相同即同物」——objId 只在单份快照内唯一，跨快照复用同一个数字
//!    不代表同一个对象（GC 后地址重排、类名都可能变）。计划把这条列为**高风险项**，
//!    要求「守 `memory_service.rs:14-17` 域内否决」。所以本文件的第一个断言不是
//!    「diff 对不对」，而是「**同 objId 不同形状 ⇒ 不配对**、**不同 objId 同形状 ⇒
//!    配对**」——只有这两个方向同时成立，才证明匹配键里真的没有 objId。
//! 2. **join 是不是线性的**。计划 M3 的字面承诺是「HashMap hash join，O(K1+K2)」和
//!    「对每条 candidate 在 K 份 dump 上做 O(K) 扫描」。库里自测的候选规模是
//!    `HISTOGRAM_TOP_N = 50`，在那个量级二次方和线性都只有微秒差，**测不出来**。
//!    故本文件按计划点名的 K=4 / N=10 k 档造合成规模，用比值而不是绝对毫秒判定
//!    （见下「测量纪律」）。
//!
//! # 为什么这里是纯合成的
//!
//! `architecture_guard.rs` 的禁边把 dev-dependency 一样拦下：`analysis-memory`
//! 不许依赖 `parser-*`，所以本文件**不可能**读真 HPROF（真件档住在
//! `crates/application/tests/memory_scale_baseline.rs`）。这不损失什么——被测的
//! 是 [`jpa_analysis_memory::timeline`] 的配对与索引，输入本来就是「已折好的取样」。
//!
//! # 测量纪律（同 `resource_budget.rs` 的三条）
//!
//! * 随机源是确定性 LCG，**不用时钟**：两轮曲线里混进「输入本身变了」就不可解释。
//! * 判定只看**比值**：绝对毫秒在不同机器上差 1.2× 是既有实测（`docs/reports/
//!   baseline/README.md` §4），而 4× 行数的线性 vs 二次方是 4× vs 16×。
//! * 重档 `#[ignore]`，只有 N=2 k/8 k 的轻档进常规门禁——它验的是「接线 + 不塌成
//!   二次方」，不是曲线本身。
//!
//! ```text
//! cargo test --offline --release -p jpa-analysis-memory --test timeline_join -- --ignored --nocapture --test-threads=1
//! ```

use std::collections::HashMap;
use std::hint::black_box;
use std::time::Instant;

use jpa_analysis_memory::leak::{self, Confidence, Heuristic, LeakCandidate};
use jpa_analysis_memory::timeline::{
    self, CandidateMatchKey, CandidateSample, CrossDumpTrend, HistogramPresence, HistogramSample,
    MemorySnapshot, ReachabilitySample,
};
use jpa_domain::profile::ComparabilityVerdict;

/// 确定性 LCG（与 `analysis-anomaly/tests/bench_detect.rs` 同口径，无新依赖）。
struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound.max(1)
    }
}

/// 造 `count` 个**互不相同**的类名。
///
/// 名字表由调用方持有：`HistogramSample` 只借 `&str`，让表与取样同寿命，
/// 而不是把 `Box::leak` 埋进夹具——本文件一个用例要建十几轮取样，
/// 常驻式夹具会把“成本线性”测成一个持续上涨的内存曲线。
fn class_names(count: usize) -> Vec<String> {
    (0..count)
        .map(|index| {
            format!(
                "com/synth/mod{}/Cls{}",
                index / 32,
                index % 32 + index / 1024
            )
        })
        .collect()
}

/// 一份快照的类直方图取样。
///
/// 与 [`clone_perturbed`] 配对使用时，两侧**故意共享 3/4 的类名**
/// （`index % 4 != 3` 才进另侧），剩下 1/4 一侧独有——
/// 这样一份 diff 同时覆盖 `BOTH / BASELINE_ONLY / CURRENT_ONLY` 三态，
/// 而三态齐全才是 hash join 真正走到的分支。
fn histogram<'a>(names: &'a [String], seed: u64) -> Vec<HistogramSample<'a>> {
    let mut rng = Lcg::new(seed);
    names
        .iter()
        .enumerate()
        .map(|(index, name)| HistogramSample {
            class_name: name,
            instance_count: 10 + rng.below(500),
            shallow_bytes: 16 + rng.below(4096),
            retained_bytes: 1_024 + rng.below(1_048_576) + u64::try_from(index).unwrap_or(0),
        })
        .collect()
}

/// 取 `1 - 1/keep_modulus` 比例的档并扰动数值，造「另一份快照」的同名档。
fn clone_perturbed<'a>(
    side: &[HistogramSample<'a>],
    keep_modulus: usize,
    seed: u64,
) -> Vec<HistogramSample<'a>> {
    let mut rng = Lcg::new(seed);
    side.iter()
        .enumerate()
        .filter(|(index, _)| index % keep_modulus != 3)
        .map(|(_, item)| HistogramSample {
            class_name: item.class_name,
            instance_count: item.instance_count + rng.below(64),
            shallow_bytes: item.shallow_bytes,
            retained_bytes: item.retained_bytes.saturating_sub(rng.below(32)),
        })
        .collect()
}

fn sample<'a>(class_name: &'a str, path: &[&'a str], retained: u64) -> CandidateSample<'a> {
    CandidateSample {
        heuristic: "DominatedRetained",
        class_name: Some(class_name),
        root_path_classes: path.to_vec(),
        retained_bytes: retained,
        instance_count: 1,
    }
}

/// 产品口径的匹配键（走 [`timeline::match_key_of`]，不在测试里手拼结构体）。
fn key_of(class_name: &str, path: &[&str]) -> CandidateMatchKey {
    timeline::match_key_of(&sample(class_name, path, 0))
}

/// 把一份候选取样折成 `trends_across` 要的「键 → retained」序列。
fn index(samples: &[CandidateSample<'_>]) -> Vec<(CandidateMatchKey, u64)> {
    timeline::index_candidates(samples)
        .into_iter()
        .map(|(key, (retained, _))| (key, retained))
        .collect()
}

fn candidate(obj_id: u64, node_idx: u32, retained: u64) -> LeakCandidate {
    LeakCandidate {
        heuristic: Heuristic::DominatedRetained,
        node_idx,
        obj_id,
        retained_bytes: retained,
        instance_count: 1,
        reason: "单点 retained 占可达堆的比例偏高".to_string(),
        disproof: "同一匹配键在多个 dump 上 retained 单调下降则本候选不成立".to_string(),
        confidence: Confidence::Medium,
        evidence: Vec::new(),
        cross_dump_trend: None,
    }
}

/// 形状对照表：`node_idx → (类名, 引用路径)`。
///
/// 生产路径上这张表由 `jpa-application` 从图里现取（`memory_service.rs` 的
/// `reference_path_summary`）。测试里外置它，是为了让「同 objId 不同形状」这种
/// 输入写得出来——本层拿不到形状表，才恰好证明它也没法拿 objId 当键。
fn shape_key<'a>(
    table: &'a HashMap<u32, (&'a str, &'a [&'a str])>,
) -> impl Fn(&LeakCandidate) -> CandidateMatchKey + 'a {
    move |candidate| {
        let (class_name, path) = table
            .get(&candidate.node_idx)
            .copied()
            .unwrap_or(("", &[] as &[&str]));
        timeline::match_key_of(&sample(class_name, path, candidate.retained_bytes))
    }
}

// ---------------------------------------------------------------------------
// 身份纪律
// ---------------------------------------------------------------------------

/// 计划风险表第一行的正面防守：配对只认形状，不认 objId。
#[test]
fn the_same_obj_id_with_a_different_shape_never_pairs() {
    // dump A：objId 7 挂在 com/a/Sess，路径 root → com/a/Sess。
    let left = [candidate(7, 3, 900)];
    let left_table: HashMap<u32, (&str, &[&str])> = HashMap::from([(
        3,
        ("com/a/Sess", &["root", "com/a/Sess"][..]) as (&str, &[&str]),
    )]);
    // dump B：**同一个 objId 7**，但换了节点位置、类名与路径形状。
    let mut right = [candidate(7, 9, 400)];
    let right_table: HashMap<u32, (&str, &[&str])> = HashMap::from([(
        9,
        ("com/b/Other", &["root", "com/b/Other"][..]) as (&str, &[&str]),
    )]);

    let trends = timeline::trends_across(&[
        vec![(key_of("com/a/Sess", &["root", "com/a/Sess"]), 900)],
        vec![(key_of("com/b/Other", &["root", "com/b/Other"]), 400)],
    ]);

    leak::mark_cross_dump_trend(&mut right, &trends, shape_key(&right_table));
    let outcome = right[0].cross_dump_trend;
    assert_eq!(
        outcome, None,
        "形状不同就不该配上，哪怕 objId 逐字相同（读到 {outcome:?} 等于把 objId 当成了身份）"
    );
    // 另一侧同理：回填 A 也拿不到走势。
    let mut left_mut = left;
    leak::mark_cross_dump_trend(&mut left_mut, &trends, shape_key(&left_table));
    assert_eq!(left_mut[0].cross_dump_trend, None);
}

/// 反向防守：objId 不同但形状相同 ⇒ 必须配上（否则 M3 什么都不产出）。
#[test]
fn the_same_shape_with_different_obj_ids_does_pair() {
    let path = ["root", "com/a/Sess"];
    let mut both = [candidate(7, 3, 900), candidate(41, 8, 1_200)];
    let table: HashMap<u32, (&str, &[&str])> = HashMap::from([
        (3, ("com/a/Sess", path.as_slice())),
        (8, ("com/a/Sess", path.as_slice())),
    ]);

    // 同键两条时 `index_candidates` 取 retained 最大的一条（削最强候选），
    // 所以走势的两份读数是 1 200 与 800——仍单调下降。
    let first_samples = [
        sample("com/a/Sess", &path, 900),
        sample("com/a/Sess", &path, 1_200),
    ];
    let second_samples = [
        sample("com/a/Sess", &path, 600),
        sample("com/a/Sess", &path, 800),
    ];
    let trends = timeline::trends_across(&[index(&first_samples), index(&second_samples)]);
    let key = key_of("com/a/Sess", &path);
    assert_eq!(
        trends.get(&key),
        Some(&CrossDumpTrend::MonotonicDecreasing),
        "形状逐字相同的两份读数必须配上走势"
    );

    leak::mark_cross_dump_trend(&mut both, &trends, shape_key(&table));
    for candidate in &both {
        assert_eq!(
            candidate.cross_dump_trend,
            Some(CrossDumpTrend::MonotonicDecreasing),
            "objId {} 形状相同却没配上，走势回填漏了一条",
            candidate.obj_id
        );
    }
}

/// `class_idx` 不进键（跨 dump 会重新编号），配对因此与数组位置无关。
#[test]
fn pairing_is_independent_of_position_in_the_snapshot() {
    let names = class_names(8);
    let front = histogram(&names, 11);
    let mut reordered = clone_perturbed(&front, 4, 21);
    reordered.reverse();
    let diff = timeline::diff_histogram(&front, &reordered, usize::MAX);
    assert!(
        diff.both_count > 0,
        "顺序打乱后一个都没配上，说明键里混进了位置信息"
    );
    assert_eq!(
        diff.both_count + diff.baseline_only_count + diff.current_only_count,
        diff.baseline_class_count + diff.current_only_count,
        "三态计数不自洽"
    );
}

/// 同一个类名可能因不同 ClassLoader 占多个 `class_idx`：相加，不是取首个。
#[test]
fn duplicate_class_names_across_classloaders_are_summed() {
    let left = vec![
        HistogramSample {
            class_name: "com/x/Sess",
            instance_count: 40,
            shallow_bytes: 100,
            retained_bytes: 1_000,
        },
        HistogramSample {
            class_name: "com/x/Sess",
            instance_count: 60,
            shallow_bytes: 200,
            retained_bytes: 2_000,
        },
    ];
    let right = vec![HistogramSample {
        class_name: "com/x/Sess",
        instance_count: 150,
        shallow_bytes: 300,
        retained_bytes: 3_000,
    }];
    let diff = timeline::diff_histogram(&left, &right, usize::MAX);
    assert_eq!(diff.rows.len(), 1, "同名两档被并成了两行");
    let row = &diff.rows[0];
    assert_eq!(
        row.baseline_instance_count,
        Some(100),
        "取首个会静默丢掉一个 ClassLoader 的 60 个实例"
    );
    assert_eq!(row.baseline_retained_bytes, Some(3_000));
    assert_eq!(row.instance_count_delta_signed, 50);
}

/// HPROF 用 `/`、JVM 侧习惯用 `.`：两种写法必须落成同一档。
#[test]
fn dots_and_slashes_are_the_same_class() {
    let left = vec![HistogramSample {
        class_name: "java.lang.String",
        instance_count: 10,
        shallow_bytes: 10,
        retained_bytes: 10,
    }];
    let right = vec![HistogramSample {
        class_name: "java/lang/String",
        instance_count: 12,
        shallow_bytes: 10,
        retained_bytes: 10,
    }];
    let diff = timeline::diff_histogram(&left, &right, usize::MAX);
    assert_eq!(diff.both_count, 1);
    assert_eq!(diff.rows[0].class_name, "java/lang/String");
}

// ---------------------------------------------------------------------------
// 方向纪律（计划风险表「跨 dump diff 语义漂移」）
// ---------------------------------------------------------------------------

/// 计划逐字点名的回归点：**参数交换 → delta_signed 反号**。
#[test]
fn swapping_the_arguments_flips_every_delta_sign() {
    let early = MemorySnapshot {
        label: "early.hprof".to_string(),
        captured_at_ms: Some(1_767_225_600_000),
        histogram: vec![
            HistogramSample {
                class_name: "com/a/Sess",
                instance_count: 40,
                shallow_bytes: 64,
                retained_bytes: 1_800,
            },
            HistogramSample {
                class_name: "com/b/Ctx",
                instance_count: 7,
                shallow_bytes: 64,
                retained_bytes: 900,
            },
        ],
        candidates: vec![sample("com/a/Sess", &["root", "com/a/Sess"], 1_800)],
        reachability: None,
        comparability: ComparabilityVerdict::Comparable,
    };
    let late = MemorySnapshot {
        label: "late.hprof".to_string(),
        captured_at_ms: Some(1_767_225_660_000),
        histogram: vec![HistogramSample {
            class_name: "com/a/Sess",
            instance_count: 9_616,
            shallow_bytes: 64,
            retained_bytes: 40_000,
        }],
        candidates: vec![sample("com/a/Sess", &["root", "com/a/Sess"], 40_000)],
        reachability: None,
        comparability: ComparabilityVerdict::Comparable,
    };

    let forward = timeline::diff_snapshots(&early, &late);
    let reversed = timeline::diff_snapshots(&late, &early);
    let sess_forward = forward
        .histogram
        .rows
        .iter()
        .find(|row| row.class_name == "com/a/Sess")
        .expect("com/a/Sess 两侧都有，必须成行");
    let sess_reversed = reversed
        .histogram
        .rows
        .iter()
        .find(|row| row.class_name == "com/a/Sess")
        .expect("反向也必须成行");

    assert_eq!(sess_forward.instance_count_delta_signed, 9_576);
    assert_eq!(sess_reversed.instance_count_delta_signed, -9_576);
    assert_eq!(
        sess_forward.retained_delta_signed, -sess_reversed.retained_delta_signed,
        "参数交换后差值没有反号，字段名就白带了 baseline_/current_ 前缀"
    );
    // 独有档的符号同样翻转（这一支最容易漏：它走的是另一个 match 分支）。
    let ctx_forward = forward
        .histogram
        .rows
        .iter()
        .find(|row| row.class_name == "com/b/Ctx")
        .expect("com/b/Ctx 只在基线侧，仍要出行");
    let ctx_reversed = reversed
        .histogram
        .rows
        .iter()
        .find(|row| row.class_name == "com/b/Ctx")
        .expect("反向时它是 current-only");
    assert_eq!(ctx_forward.presence, HistogramPresence::BaselineOnly);
    assert_eq!(ctx_reversed.presence, HistogramPresence::CurrentOnly);
    assert_eq!(
        ctx_forward.retained_delta_signed,
        -ctx_reversed.retained_delta_signed
    );
    assert!(!forward.swapped, "早→晚是正序，不该报乱序");
    assert!(reversed.swapped, "把较晚的一份放在前面必须披露 swapped");
}

/// 缺侧是 `None` 而不是 0——「这一档没进 Top-N」不能读成「降为 0」。
#[test]
fn a_class_on_one_side_only_stays_a_gap_with_a_signed_delta() {
    let left = vec![HistogramSample {
        class_name: "com/only/baseline",
        instance_count: 5,
        shallow_bytes: 8,
        retained_bytes: 4_096,
    }];
    let diff = timeline::diff_histogram(&left, &[], usize::MAX);
    let row = &diff.rows[0];
    assert_eq!(row.current_instance_count, None);
    assert_eq!(row.current_retained_bytes, None);
    assert_eq!(row.instance_count_delta_signed, -5);
    assert_eq!(row.retained_delta_signed, -4_096);
}

/// 候选侧同一条纪律：`disproof` 的自然语言契约落成可判定的枚举。
#[test]
fn a_monotonic_decrease_is_the_h1_disproof_being_observed() {
    let path = ["root", "com/a/Sess"];
    let key = key_of("com/a/Sess", &path);
    let per_dump: Vec<Vec<(CandidateMatchKey, u64)>> = [900_u64, 700, 500, 120]
        .into_iter()
        .map(|retained| vec![(key.clone(), retained)])
        .collect();
    let trends = timeline::trends_across(&per_dump);
    assert_eq!(trends.get(&key), Some(&CrossDumpTrend::MonotonicDecreasing));
    assert!(
        CrossDumpTrend::MonotonicDecreasing.is_h1_disproof(),
        "候选的 disproof 第一条写的就是单调下降，这里必须认账"
    );
    assert!(!CrossDumpTrend::Flat.is_h1_disproof());

    // 只在 4 份里的 3 份出现 ⇒ 不给走势：分不清「掉了」还是「被 Top-N 截了」。
    let mut gapped = per_dump.clone();
    gapped.remove(2);
    gapped.push(Vec::new());
    assert!(
        timeline::trends_across(&gapped).is_empty(),
        "有一份缺读数就不该给结论"
    );
}

/// 单份快照的读数分类是 `SINGLE_DUMP`，不是 `FLAT`。
#[test]
fn one_reading_is_not_evidence_of_no_change() {
    assert_eq!(
        timeline::trend_of(&[42]),
        CrossDumpTrend::SingleDump,
        "把「只采了一次」报成 FLAT 就是确认没变"
    );
    assert_eq!(timeline::trend_of(&[]), CrossDumpTrend::SingleDump);
    assert_eq!(timeline::trend_of(&[3, 3, 3]), CrossDumpTrend::Flat);
    assert_eq!(timeline::trend_of(&[3, 5, 4]), CrossDumpTrend::Fluctuating);
}

// ---------------------------------------------------------------------------
// 成本
// ---------------------------------------------------------------------------

/// 中位毫秒（`repeats` 轮）。
fn median_ms<R>(mut body: impl FnMut() -> R, repeats: u32) -> f64 {
    let mut samples: Vec<f64> = Vec::with_capacity(repeats as usize);
    for _ in 0..repeats {
        let started = Instant::now();
        body();
        samples.push(started.elapsed().as_secs_f64() * 1_000.0);
    }
    samples.sort_by(|a, b| a.partial_cmp(b).expect("时延不是 NaN"));
    samples[samples.len() / 2]
}

/// 一次完整配对：与 `base` 同名字表的 `dumps` 份扰动快照，每份走一次 diff + 键折叠，
/// 最后来一次 [`timeline::trends_across`]。返回配上的行数（防被优化掉）。
///
/// 把直方图侧与候选侧放在同一次计时里，是因为计划点名的成本项是「**join**」整体——
/// 只测直方图会漏掉候选侧（键里含两个 String + 一个 u64，哈希成本更高）。
///
/// 名字表刻意在计时外建（调用方持有 `base`）：`format!` 一万次也是线性的，
/// 把它算进去只会把两条臂同比例推高，抹平真实差异。
fn join_workload(base: &[HistogramSample<'_>], dumps: usize, seed: u64) -> usize {
    let mut joined = 0_usize;
    let mut series: Vec<Vec<(CandidateMatchKey, u64)>> = Vec::with_capacity(dumps);
    for dump in 0..dumps {
        let side = clone_perturbed(base, 4, seed + u64::try_from(dump).unwrap_or(0));
        let diff = timeline::diff_histogram(black_box(base), black_box(&side), usize::MAX);
        joined += diff.rows.len();
        series.push(
            diff.rows
                .iter()
                .map(|row| {
                    let reading = row
                        .current_retained_bytes
                        .or(row.baseline_retained_bytes)
                        .unwrap_or(0);
                    (key_of(&row.class_name, &["root"]), reading)
                })
                .collect(),
        );
    }
    black_box(timeline::trends_across(black_box(&series))).len() + joined
}

/// **CI 门禁档**：行数 4× ⇒ 耗时远不到 16×。二次方会立刻越线。
///
/// 轻档同时是接线断言：两侧规模不同也照样跑通，且三态计数自洽。
#[test]
fn join_cost_tracks_row_count_linearly() {
    let small_names = class_names(2_000);
    let large_names = class_names(8_000);
    let small_base = histogram(&small_names, 101);
    let large_base = histogram(&large_names, 101);
    let small = median_ms(|| black_box(join_workload(&small_base, 4, 101)), 5);
    let large = median_ms(|| black_box(join_workload(&large_base, 4, 101)), 5);
    let ratio = large / small.max(f64::EPSILON);
    if std::env::var("JPA_PERF_MEASURE").is_ok_and(|value| value == "1") {
        println!(
            "[timeline_join] rows 2k→8k ms {small:.3}→{large:.3} ratio {ratio:.2} (linear≈4, quadratic≈16)"
        );
    }
    assert!(
        ratio < 8.0,
        "2 k → 8 k 行（4×）耗时涨到 {ratio:.1}×，hash join 退化成了逐份线性扫描"
    );
    // 接线面：两臂都真的产出了行数，三态计数自洽。
    let diff = timeline::diff_histogram(&small_base, &large_base, usize::MAX);
    assert_eq!(
        diff.rows.len(),
        diff.both_count + diff.baseline_only_count + diff.current_only_count
    );
}

/// **计划点名的档位**：K=4 份 × N=10 k 档类，全链路（3 次两份 diff + 4 键走势）跑通
/// 且成本线性。默认 `#[ignore]`——它只为曲线服务，不进常规门禁。
#[test]
#[ignore = "N=10 k 规模档，产曲线；用 --ignored 单独跑（见文件头「运行」）"]
fn four_dumps_of_ten_thousand_classes_stay_linear() {
    let sizes = [2_500_usize, 5_000, 10_000];
    let names: Vec<Vec<String>> = sizes.iter().map(|size| class_names(*size)).collect();
    let bases: Vec<Vec<HistogramSample<'_>>> =
        names.iter().map(|list| histogram(list, 7)).collect();
    let mut timings: Vec<(usize, f64)> = Vec::new();
    for (index, size) in sizes.iter().enumerate() {
        let ms = median_ms(|| black_box(join_workload(&bases[index], 4, 7)), 3);
        timings.push((*size, ms));
    }
    let (small_rows, small_ms) = timings[0];
    let (big_rows, big_ms) = timings[2];
    let ratio = big_ms / small_ms.max(f64::EPSILON);
    let linear = big_rows as f64 / small_rows as f64;
    println!(
        "[timeline_join] K=4 rows {}→{} ms {:.1}→{:.1} ratio {:.2} linear≈{:.0}",
        small_rows, big_rows, small_ms, big_ms, ratio, linear
    );
    assert!(
        ratio < linear * 2.5,
        "K=4 / N=10 k 档耗时比 {ratio:.1}× 远超线性预期 {linear:.0}×"
    );

    // 真值断言（与成本无关的那一半）：四份各自独立配对，走势只给全配上的键。
    let ten_k_names = class_names(10_000);
    let base = histogram(&ten_k_names, 3);
    let dumps: Vec<MemorySnapshot<'_>> = (0..4_u64)
        .map(|dump| MemorySnapshot {
            label: format!("dump{dump}.hprof"),
            captured_at_ms: Some(1_767_225_600_000 + dump * 60_000),
            histogram: clone_perturbed(&base, 4, 40 + dump),
            candidates: Vec::new(),
            reachability: Some(ReachabilitySample {
                label: "dump",
                total_nodes: 10_000,
                unreachable_nodes: 4_000 + dump * 1_000,
                reachable_bytes: 6_000_000 - dump * 500_000,
            }),
            comparability: ComparabilityVerdict::Comparable,
        })
        .collect();
    let diff = timeline::diff_snapshots(&dumps[0], &dumps[3]);
    assert_eq!(
        diff.histogram.rows.len() + diff.histogram.truncated_rows,
        diff.histogram.baseline_class_count + diff.histogram.current_only_count,
        "保留行数 + 截断行数必须等于并集档数，截断不能静默"
    );
    assert!(diff.histogram.rows.len() <= timeline::HISTOGRAM_TOP_N);
    assert!(
        diff.histogram.truncated_rows > 0,
        "10 k 档只留 {} 行，截断必须披露而不是静默",
        diff.histogram.rows.len()
    );
    assert!(!diff.swapped);
    let trend = timeline::reachability_trend(
        &dumps
            .iter()
            .filter_map(|dump| dump.reachability)
            .collect::<Vec<_>>(),
    );
    assert_eq!(trend.points.len(), 4);
    assert_eq!(trend.unreachable_trend, CrossDumpTrend::MonotonicIncreasing);
    assert_eq!(trend.reachable_trend, CrossDumpTrend::MonotonicDecreasing);
    assert_eq!(
        trend.points[1].reachable_delta_signed,
        Some(-500_000),
        "逐点差必须是 current − previous"
    );
    assert!(
        !diff.note.contains("泄漏"),
        "M3 的口径说明踩了 memory_gc.rs:11 红线：{}",
        diff.note
    );
}
