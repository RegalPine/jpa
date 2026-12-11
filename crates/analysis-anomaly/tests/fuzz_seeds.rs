//! 第 8 个 fuzz 目标 `detect_anomaly` 的**入库种子可解码性**校验（P8 计划 §Stage 9、
//! 入口文档 **D-264**）。
//!
//! ## 为什么这道测试必须存在
//!
//! `fuzz/corpus/<target>/` 是交付物（由 `fuzz/seed-corpus.sh` 生成），但门禁的
//! `20-fuzz-smoke` 只断言「语料目录存在 + 目标能跑完不崩」。于是有一种失守是**沉默**的：
//! 种子写的是 JSON，但字段名或标签拼写与本 crate 的 serde 表示不一致 ⇒ 每条种子在
//! 解码第一步就 `Err`，libFuzzer 从这些种子里**一个字节的有效前缀都学不到**，跑满
//! 120 s 得到的是纯随机噪声覆盖率。那枚绿灯与「统计核从没被跑到」是同一件事——
//! **PD-10** 族「断言的名字在，覆盖的内容不在」在 fuzz 侧的形态。
//!
//! 本文件把它变成断言，且**双向**钉（白名单不许烂掉）：
//!
//! 1. [`wp_p8_012_json_seeds_are_readable_by_the_declared_types`] —— 每条 `.json` 种子
//!    要么被四个可解型之一接住，要么逐条列在 `MUST_NOT_DECODE` 里写明拒的是哪一条；
//!    实测「解不出来」的集合必须与 `MUST_NOT_DECODE` **相等**（多一条 = 种子形状漂了，
//!    少一条 = 本该拒的没拒）；
//! 2. [`wp_p8_012_seeds_that_decode_but_must_not_run`] —— 解成 `MetricSeries` 后
//!    `validate()` 的判定集合必须与 `MUST_FAIL_VALIDATE` 相等：非有限值、乱序时间、
//!    空序列三条各拒一次（§5.4、§13、§21.1），而真机序列必须真跑得动；
//! 3. [`wp_p8_012_at_least_two_seeds_reach_the_statistics_kernel`] —— 至少两条种子过
//!    `validate()` 且带有限值，即基线/检测器/流水线三段真的拿到了数（取两个场景）；
//! 4. [`wp_p8_012_binary_seeds_are_present_and_bounded`] —— 合成序列臂的位模式种子存在
//!    且每条 <= `-max_len`（越界的种子会被 libFuzzer 直接丢弃，语料等于空）；
//! 5. [`wp_p8_012_corpus_directory_matches_a_fuzz_target`] —— 语料目录名与
//!    `fuzz/fuzz_targets/*.rs` 一一对应，且目标数恰为 8（与门禁 `run_fuzz_smoke()` 的
//!    集合相等断言同口径，但那条只在 `--fuzz` 臂跑，本条在无 nightly 的机器上也能挡）。

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use jpa_analysis_anomaly::baseline::RollingBaseline;
use jpa_analysis_anomaly::detectors::{change_point, statistical, threshold, trend};
use jpa_analysis_anomaly::domains::DomainSignals;
use jpa_analysis_anomaly::model::MetricSeries;
use jpa_analysis_anomaly::quality::Reliability;
use jpa_analysis_anomaly::AnomalyError;
use jpa_domain::anomaly::{AnomalyType, ThresholdPolicy};
use jpa_domain::quality::{AbsentReason, Presence};

/// 四条可解型：目标文件对同一份字节依次试解的就是这四个（`fuzz_targets/detect_anomaly.rs`）。
const DECLARED_TYPES: [&str; 4] = [
    "MetricSeries",
    "DomainSignals",
    "ThresholdPolicy",
    "Reliability",
];

/// 逐条**故意坏**的种子：四条可解型必须全部拒收（条件 1「读侧永不有默认值兜底」）。
const MUST_NOT_DECODE: [(&str, &str); 8] = [
    (
        "03-series-overflow-to-inf.json",
        "1e400 溢出：serde_json 对溢出字面量直接判错而不是折成 +inf（§5.4 非有限值拒收在读侧第一道）",
    ),
    (
        "04-series-nan-literal.json",
        "裸 NaN 不是合法 JSON（条件 1）",
    ),
    (
        "07-series-foreign-unit-tag.json",
        "本实现没有的单位标签 MICROSECOND 必须报错而不是回绕成首个 variant（条件 1）",
    ),
    (
        "12-signals-unknown-presence-tag.json",
        "Presence 的陌生标签 GONE：外部标签枚举遇到未记录值必须报错，不得当成 MEASURED(null)",
    ),
    (
        "15-policy-negative-unsigned.json",
        "无符号字段写负数必须报错而不是静默回绕成 u32::MAX（那会把阈值翻转成「永不越界」）",
    ),
    ("18-null-document.json", "裸 null：顶层非对象"),
    ("19-array-document.json", "裸数组：顶层非对象"),
    ("20-string-document.json", "裸字符串：与 §16.2 陌生字面值同形（条件 1）"),
];

/// 解得开但**跑不动**的种子：`validate()` 必须逐条判错，一条都不能放过。
const MUST_FAIL_VALIDATE: [(&str, &str); 2] = [
    (
        "05-series-unsorted-points.json",
        "时间乱序：§13 窗口/趋势计算依赖有序，必须判错而不是静默排序",
    ),
    (
        "06-series-empty-points.json",
        "空序列 + want=0：§21.1 的分母为 0 不能当成「未检出」（条件 4）",
    ),
];

/// `fuzz/corpus/detect_anomaly/` 的绝对路径（`CARGO_MANIFEST_DIR` 是 `crates/analysis-anomaly`）。
fn corpus_dir() -> PathBuf {
    repo_relative(&["fuzz", "corpus", "detect_anomaly"])
}

fn repo_relative(parts: &[&str]) -> PathBuf {
    let mut path = Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf();
    for _ in 0..2 {
        path.pop();
    }
    for part in parts {
        path.push(part);
    }
    path
}

fn seeds(extension: &str) -> Vec<PathBuf> {
    let dir = corpus_dir();
    assert!(
        dir.is_dir(),
        "缺少入库语料目录 {}（先跑 fuzz/seed-corpus.sh）",
        dir.display()
    );
    let mut paths: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("语料目录不可读")
        .filter_map(|entry| entry.map(|item| item.path()).ok())
        .filter(|path| path.extension().is_some_and(|ext| ext == extension))
        .collect();
    paths.sort();
    paths
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .and_then(|value| value.to_str())
        .expect("种子文件名可读")
        .to_owned()
}

fn reason(table: &[(&'static str, &'static str)], name: &str) -> &'static str {
    table
        .iter()
        .find(|(seed, _)| *seed == name)
        .map(|(_, why)| *why)
        .unwrap_or("<不在清单里>")
}

/// 每条种子实际被哪几个型接住（顺序与 [`DECLARED_TYPES`] 一致）。
fn accepted_types(bytes: &[u8]) -> Vec<&'static str> {
    let mut accepted = Vec::new();
    if serde_json::from_slice::<MetricSeries>(bytes).is_ok() {
        accepted.push(DECLARED_TYPES[0]);
    }
    if serde_json::from_slice::<DomainSignals>(bytes).is_ok() {
        accepted.push(DECLARED_TYPES[1]);
    }
    if serde_json::from_slice::<ThresholdPolicy>(bytes).is_ok() {
        accepted.push(DECLARED_TYPES[2]);
    }
    if serde_json::from_slice::<Reliability>(bytes).is_ok() {
        accepted.push(DECLARED_TYPES[3]);
    }
    accepted
}

#[test]
fn wp_p8_012_json_seeds_are_readable_by_the_declared_types() {
    let json_seeds = seeds("json");
    assert!(
        json_seeds.len() >= 12,
        "detect_anomaly 的 JSON 种子只有 {} 条，解码面等于没测",
        json_seeds.len()
    );

    let mut unreadable: BTreeSet<String> = BTreeSet::new();
    let mut readable = 0usize;
    for path in &json_seeds {
        let name = file_name(path);
        let bytes = std::fs::read(path).unwrap_or_else(|error| panic!("{name} 读不出：{error}"));
        if accepted_types(&bytes).is_empty() {
            unreadable.insert(name);
        } else {
            readable += 1;
        }
    }

    let declared: BTreeSet<String> = MUST_NOT_DECODE
        .iter()
        .map(|(seed, _)| (*seed).to_owned())
        .collect();
    assert_eq!(
        MUST_NOT_DECODE.len(),
        declared.len(),
        "MUST_NOT_DECODE 有重名条目"
    );

    // 正向：不在白名单里的种子一条都不许解不出来（形状与本 crate 的 serde 表示不一致）。
    for name in &unreadable {
        assert!(
            declared.contains(name),
            "{name} 四条可解型全都解不出来，但它不在反例白名单里（应拒：{}）——\
             这条种子的形状与本 crate 的 serde 表示不一致，喂给 libFuzzer 等于没喂",
            reason(&MUST_NOT_DECODE, name),
        );
    }
    // 反向：白名单也不许烂掉——列了「必拒」却实际解得开，说明读侧悄悄加了兜底。
    for (seed, why) in MUST_NOT_DECODE {
        assert!(
            unreadable.contains(seed),
            "{seed} 在 MUST_NOT_DECODE 里（要拒的是：{why}），实测却能被解出来：\
             {accepted:?}",
            accepted = accepted_types(&std::fs::read(corpus_dir().join(seed)).expect("种子可读")),
        );
    }
    assert_eq!(
        unreadable, declared,
        "实测「解不出来」的集合与白名单不等（白名单 {declared:?} / 实测 {unreadable:?}）"
    );
    assert!(
        readable >= 8,
        "只有 {readable} 条种子可解码，正向覆盖不足（共 {} 条）",
        json_seeds.len()
    );
}

#[test]
fn wp_p8_012_seeds_that_decode_but_must_not_run() {
    // 「解得开」不等于「跑得动」：`window`/`coverage` 的字段名一旦漂移，serde 可能
    // 靠 default 解出一个空壳，检测器仍旧一条也不跑。反过来，坏值种子的拒收门一旦
    // 被放松（比如非有限值折成 0.0），这里就会立刻多出一条“跑得动”的种子。
    let mut rejected: BTreeSet<String> = BTreeSet::new();
    let mut accepted: BTreeSet<String> = BTreeSet::new();
    for path in seeds("json") {
        let name = file_name(&path);
        let Ok(series) =
            serde_json::from_slice::<MetricSeries>(&std::fs::read(&path).expect("种子可读"))
        else {
            continue; // 解码面由上一条用例负责，这里只管语义门。
        };
        if series.validate().is_err() {
            rejected.insert(name);
        } else {
            accepted.insert(name);
        }
    }

    let declared: BTreeSet<String> = MUST_FAIL_VALIDATE
        .iter()
        .map(|(seed, _)| (*seed).to_owned())
        .collect();
    assert_eq!(
        rejected, declared,
        "validate() 的判定集合与清单不等（应拒 {declared:?} / 实测 {rejected:?}；放行的有 {accepted:?}）"
    );
    for (seed, why) in MUST_FAIL_VALIDATE {
        assert!(
            rejected.contains(seed),
            "{seed} 必须被 validate() 拒掉（要拒的是：{why}）"
        );
    }
    // 真机序列（01/02）必须真的跑得动，否则「有真值种子」只是一句话。
    for seed in [
        "01-series-real-gc-pauses-s03.json",
        "02-series-real-gc-pauses-s07.json",
    ] {
        assert!(
            accepted.contains(seed),
            "真机派生种子 {seed} 竟然跑不动，说明构造形状与 crate 的 serde 表示漂了"
        );
    }
}

#[test]
fn wp_p8_012_at_least_two_seeds_reach_the_statistics_kernel() {
    let mut usable = 0usize;
    for path in seeds("json") {
        let name = file_name(&path);
        let Ok(series) =
            serde_json::from_slice::<MetricSeries>(&std::fs::read(&path).expect("种子可读"))
        else {
            continue;
        };
        if series.validate().is_err() {
            continue;
        }
        // 只要 `values()` 有有限值，就说明后面的统计核真的拿得到数。
        let finite = series.finite_count();
        assert!(finite > 0, "{name} 过了 validate() 却没有有限值");
        // 反向自证：可解码序列再序列化回去必须仍能解开（列写回形状一致，§24.5 可重算）。
        let round = serde_json::to_vec(&series).expect("可序列化");
        assert!(
            serde_json::from_slice::<MetricSeries>(&round).is_ok(),
            "{name} 回环后解不开，落库/读库形状已漂移"
        );
        // 真的进统计核跑一圈：基线（Welford + 蓄水池）+ 阈值 / 滞量 / 趋势 / 变化点。
        // 「种子能解开」与「统计核拿到数」不是同一件事，这里只能以后者为准。
        // 短种子（1~3 点）拿 `InsufficientSamples` / `BaselineUnreliable` 是合法结论
        // （条件 4：§8.4、§21.1），真值长种子则四条臂**全部必须 Ok**——否则「有真值
        // 序列」依旧只是一句话（下面单独钉）。
        let baseline = RollingBaseline::from_samples(series.unit, &series.values(), 128);
        let last = series
            .points
            .last()
            .expect("validate() 已过，必有至少一个点");
        for (arm, outcome) in [
            (
                "threshold",
                threshold(
                    &series,
                    "seed-check",
                    1.0,
                    Presence::Absent(AbsentReason::NotRequested),
                    AnomalyType::Resource,
                    1,
                )
                .map(|hit| hit.is_some()),
            ),
            (
                "statistical",
                statistical(
                    &baseline,
                    last.value,
                    last.collected_at,
                    "seed-check",
                    3.0,
                    1,
                )
                .map(|hit| hit.is_some()),
            ),
            (
                "trend",
                trend(&series, "seed-check", 1_000.0, 1).map(|hit| hit.is_some()),
            ),
            (
                "change_point",
                change_point(&series, "seed-check", 3.0, 1).map(|hit| hit.is_some()),
            ),
        ] {
            match outcome {
                // 样本不足 / 基线不可信是合法结论（条件 4），但不是形状错。
                Ok(_)
                | Err(AnomalyError::InsufficientSamples { .. })
                | Err(AnomalyError::BaselineUnreliable) => {}
                Err(other) => panic!(
                    "{name} 的 {arm} 臂返回了非样本性错误：{other:?}\
                     （validate() 已过却跑不动，说明种子与 crate 的内部约定漂了）"
                ),
            }
        }
        usable += 1;
    }
    assert!(
        usable >= 2,
        "能真正进统计核的种子只有 {usable} 条（要求 ≥ 2，取两个场景）"
    );

    // 真值长种子（两条真机 GC 序列）必须四条臂全部拿到结果——它们不只为「多一条种子」
    // 存在，而是唯一能证明「库里读回来的真实列能跑完基线与检测器」的那两条。
    for seed in [
        "01-series-real-gc-pauses-s03.json",
        "02-series-real-gc-pauses-s07.json",
    ] {
        let series = serde_json::from_slice::<MetricSeries>(
            &std::fs::read(corpus_dir().join(seed)).expect("真值种子可读"),
        )
        .expect("真值种子必须解成 MetricSeries");
        series.validate().expect("真值种子必须跑得动");
        let baseline = RollingBaseline::from_samples(series.unit, &series.values(), 128);
        let last = series.points.last().expect("非空");
        assert!(
            !baseline.is_polluted(),
            "{seed} 的真机序列把基线污染了（§5.4 的拒收门在写入侧也需成立）"
        );
        assert!(
            threshold(
                &series,
                "seed-check",
                1.0,
                Presence::Absent(AbsentReason::NotRequested),
                AnomalyType::Resource,
                1,
            )
            .expect("真值序列的阈值臂不得报错")
            .is_some(),
            "{seed} 的 GC pause 最大值超 1 ms 却不报——阈值臂被短路了"
        );
        // 正例面：拿真机基线去比一个故意偏离 50×MAD 的探针值，必须报异常。
        // 「臂返回 Ok」不等于「臂能报出东西」——MAD 被 NaN 抹平、或尺度算成 0 后
        // 静默不报（条件 2/3），在 Ok(None) 下是同一种失守。
        let scale = baseline
            .robust_stddev()
            .filter(|value| *value > 0.0)
            .or_else(|| baseline.stddev().filter(|value| *value > 0.0))
            .unwrap_or(1.0);
        let centre = baseline.median().unwrap_or(last.value);
        let probe = centre + 50.0 * scale;
        assert!(
            statistical(&baseline, probe, last.collected_at, "seed-check", 3.0, 1)
                .expect("真值序列的统计臂不得报错")
                .is_some(),
            "{seed}：偏离基线 50×MAD（尺度 {scale}）仍未报异常，统计臂等于没接上"
        );
        trend(&series, "seed-check", 1_000.0, 1).expect("真值序列的趋势臂不得报错");
        change_point(&series, "seed-check", 3.0, 1).expect("真值序列的变化点臂不得报错");
    }
}

#[test]
fn wp_p8_012_binary_seeds_are_present_and_bounded() {
    let binary_seeds = seeds("bin");
    assert!(
        binary_seeds.len() >= 4,
        "合成序列臂的位模式种子只有 {} 条——没有它们，随机字节几乎不成 JSON，\
         统计核（§7~§10 的基线与检测器）一条也跑不到",
        binary_seeds.len()
    );
    for path in &binary_seeds {
        let name = file_name(path);
        let len = std::fs::read(path).expect("种子可读").len();
        assert!(len >= 8, "{name} 短于一个 f64，进不了统计核");
        assert!(
            len <= 65_536,
            "{name} 有 {len} 字节 > -max_len=65536，会被 libFuzzer 直接丢弃"
        );
    }
}

#[test]
fn wp_p8_012_corpus_directory_matches_a_fuzz_target() {
    let targets: BTreeSet<String> = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("fuzz")
        .join("fuzz_targets")
        .read_dir()
        .expect("fuzz_targets 目录可读")
        .filter_map(|entry| {
            entry
                .ok()
                .map(|item| item.path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "rs"))
                .map(|path| file_name(&path).trim_end_matches(".rs").to_owned())
        })
        .collect();
    let corpora: BTreeSet<String> = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("fuzz")
        .join("corpus")
        .read_dir()
        .expect("corpus 目录可读")
        .filter_map(|entry| {
            entry
                .ok()
                .map(|item| item.path())
                .filter(|path| path.is_dir())
                .map(|path| file_name(&path))
        })
        .collect();
    assert_eq!(targets, corpora, "fuzz 目标与入库语料目录不是同一集合");
    // 这条钉的是**计数**，所以每加一个 fuzz 目标都必须显式前进它（P9 计划 §4 计数断言
    // 总表：8 → 9，见入口文档 **D-349**）。留成 8 会让 P9 的 04-test 变红——红是对的方向
    // 反了：漂移该由本用例拦下，但拦下之后要改的是号，不是把断言删掉求绿。
    assert_eq!(
        targets.len(),
        9,
        "P8 出口要求 7 → 8，P9 出口要求 8 → 9（第 9 目标 tool_call_input，裁定 C7），实测 {targets:?}"
    );
    assert!(
        targets.contains("detect_anomaly"),
        "第 8 目标必须叫 detect_anomaly（入口文档 D-264 已定名，不叫 parse_* 是刻意的——\
         它越过解析层，被测面是反序列化之后的输入约束与统计核）"
    );
    assert!(
        targets.contains("tool_call_input"),
        "第 9 目标必须叫 tool_call_input（P9 裁定 C7：绑 contracts + agent-skill 的输入面，\
         不绑 agent-core，理由见入口文档 §22.1）"
    );
}
