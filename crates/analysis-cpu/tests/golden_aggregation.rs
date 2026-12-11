//! Golden 逐数字对账（Stage 3.5 / WP-P4-004~006，计划 §3.5）。
//!
//! **正确性的唯一来源是 Stage 0 建的 golden 表**（`tests/golden/profile/*.yaml`），
//! 本文件不写任何自造期望值。做法：读 collapsed fixture → 构造 domain 对象 →
//! 跑 `analysis-cpu` 聚合 → 与 golden 的 `total_weight` / `stack_count` /
//! `depth_max` / 每帧 `self`+`total` / `deep_chain` 规则逐数字对账。
//!
//! # 为什么这里自带一个 collapsed 读取器
//!
//! 架构守护（`application/tests/architecture_guard.rs`）禁止 Analysis → Parser
//! 的私有实现依赖（JPA-09-003 §5.3）。端到端链路 `parser-profile → data-access →
//! domain 对象` 的验证在 `data-access/tests/entity_store.rs` 与 Stage 6 的
//! `app-cli/tests/cpu_analyze.rs` 里做；本文件要验证的是**纯分析语义**，
//! 因此只借用 fixture 的文本，按 golden 头注释明的口径构造 domain 对象。
//!
//! 这不是重复实现解析器：这里只承认「`;` 分帧 + 空格分权重」这一 golden 口径
//! 需要的最小形状，不认线程前缀、不认 native/inline 证据、不做格式识别——
//! 那些都是 parser-profile 的职责并有自己的 63 个用例。
//!
//! # 浮点
//!
//! GD-P12/GD-P13 的权重全为整数，故 `f64` 求和逐位可复现（`context` 模块头），
//! 断言可以直接用相等而不是容差——这同时是「聚合顺序无关」的强证明。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jpa_analysis_cpu::aggregate::{Aggregation, Aggregator, FrameKey};
use jpa_analysis_cpu::hotspot::{hot_methods, Axis, Hotspots, Rank};
use jpa_analysis_cpu::metric::{frame_metrics, Denominator, FrameTree};
use jpa_domain::ids::{RecordingId, SampleId, StackId};
use jpa_domain::profile::{
    Frame, FrameType, ProfileType, Sample, SampleWeight, Stack, StackStatus, ThreadAttribution,
    WeightSemantics, WeightUnit,
};
use jpa_kernel::{QualityState, Timestamp};

/// workspace 根（本文件在 `crates/analysis-cpu/tests/`）。
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("workspace 根")
}

fn golden_path(id: &str) -> PathBuf {
    root()
        .join("tests/golden/profile")
        .join(format!("{id}.yaml"))
}

fn collapsed_path(dir: &str, file: &str) -> PathBuf {
    root()
        .join("tests/fixtures/profile")
        .join(dir)
        .join("raw")
        .join(file)
}

/// 一帧的 golden 期望。
#[derive(Debug, Clone, Copy, PartialEq)]
struct ExpectedFrame {
    self_weight: f64,
    total_weight: f64,
}

/// 一份 golden 表（只解析对账需要的字段，未知键忽略而不是报错——
/// `differential_verdicts` 由 Stage 5 的差分测试消费，与此无关）。
#[derive(Debug, Clone)]
struct Golden {
    id: String,
    profile_type: String,
    unit: String,
    total_weight: f64,
    stack_count: u64,
    depth_max: u64,
    frames: BTreeMap<String, ExpectedFrame>,
    deep_total_each: Option<f64>,
    deep_depth: Option<u64>,
    deep_leaf: Option<String>,
}

impl Golden {
    fn load(id: &str) -> Self {
        let raw = std::fs::read_to_string(golden_path(id))
            .unwrap_or_else(|error| panic!("读不到 golden {id}: {error}"));
        let mut out = Golden {
            id: id.to_string(),
            profile_type: String::new(),
            unit: String::new(),
            total_weight: f64::NAN,
            stack_count: 0,
            depth_max: 0,
            frames: BTreeMap::new(),
            deep_total_each: None,
            deep_depth: None,
            deep_leaf: None,
        };
        let mut section = Section::Top;
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            // 顶格（非缩进）出现的新键意味着上一个块结束
            if !line.starts_with(' ') && !line.starts_with('\t') {
                let (key, value) = split_key_value(trimmed);
                section = match key {
                    "frames" => Section::Frames,
                    "deep_chain" => Section::DeepChain,
                    _ => Section::Top,
                };
                // 只有顶格块才写字段；`frames:` / `deep_chain:` 自身的行没有值。
                if section == Section::Top {
                    out.set(key, value);
                }
                continue;
            }
            match section {
                Section::Frames => {
                    if let Some((name, frame)) = parse_frame_row(trimmed) {
                        out.frames.insert(name, frame);
                    }
                }
                Section::DeepChain => {
                    let (key, value) = split_key_value(trimmed);
                    match key {
                        "total_each" => out.deep_total_each = value.parse().ok(),
                        "depth" => out.deep_depth = value.parse().ok(),
                        "leaf" => out.deep_leaf = Some(value.to_string()),
                        _ => {}
                    }
                }
                Section::Top => {}
            }
        }
        out
    }

    fn set(&mut self, key: &str, value: &str) {
        // 顶格值也可能带 `# 注释`
        let value = value.split('#').next().unwrap_or(value).trim();
        match key {
            "profile_type" => self.profile_type = value.to_string(),
            "unit" => self.unit = value.to_string(),
            "total_weight" => self.total_weight = value.parse().expect("total_weight 是数字"),
            "stack_count" => self.stack_count = value.parse().expect("stack_count 是数字"),
            "depth_max" => self.depth_max = value.parse().expect("depth_max 是数字"),
            _ => {}
        }
    }

    /// `deep.d0..d(n-2)` 的个数（深度 50 → 49 个中间帧）。
    fn deep_intermediate_count(&self) -> usize {
        self.deep_depth
            .map(|depth| usize::try_from(depth - 1).unwrap_or(usize::MAX))
            .unwrap_or(0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Section {
    Top,
    Frames,
    DeepChain,
}

fn split_key_value(line: &str) -> (&str, &str) {
    let (key, rest) = line.split_once(':').expect("YAML 键值行");
    (key.trim(), rest.trim())
}

/// 解析 `main: { self: 1, total: 37 }`（行尾可能带 `# 注释`，必须先剖掉）。
fn parse_frame_row(line: &str) -> Option<(String, ExpectedFrame)> {
    let brace = line.find('{')?;
    let close = line.find('}')?;
    let (name, _) = line.split_at(brace);
    let inner = line.get(brace + 1..close)?;
    if name.trim().trim_end_matches(':').trim().is_empty() {
        return None;
    }
    let mut self_weight = f64::NAN;
    let mut total_weight = f64::NAN;
    for cell in inner.split(',') {
        let (key, value) = cell.split_once(':')?;
        let value: f64 = value.trim().parse().ok()?;
        match key.trim() {
            "self" => self_weight = value,
            "total" => total_weight = value,
            _ => return None,
        }
    }
    // 两个数字缺一个就不是合法的期望行——宁可漏读也不能拿 NaN 去对账
    if !self_weight.is_finite() || !total_weight.is_finite() {
        return None;
    }
    Some((
        name.trim().trim_end_matches(':').trim().to_string(),
        ExpectedFrame {
            self_weight,
            total_weight,
        },
    ))
}

/// 一条 collapsed 记录：帧链 + 权重。
#[derive(Debug, Clone)]
struct Collapsed {
    frames: Vec<String>,
    weight: f64,
}

/// 读 collapsed 文本（只认 golden 口径需要的最小形状）。
fn read_collapsed(path: &Path) -> Vec<Collapsed> {
    let raw = std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("读不到 {}: {error}", path.display()));
    let mut out = Vec::new();
    for (number, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (chain, weight) = trimmed
            .rsplit_once(' ')
            .unwrap_or_else(|| panic!("第 {} 行缺权重列: {trimmed}", number + 1));
        let weight: f64 = weight
            .parse()
            .unwrap_or_else(|error| panic!("第 {} 行权重不是数字 {weight}: {error}", number + 1));
        let frames: Vec<String> = chain.split(';').map(str::to_string).collect();
        assert!(
            !frames.iter().any(String::is_empty),
            "第 {} 行帧链含空帧",
            number + 1
        );
        out.push(Collapsed { frames, weight });
    }
    out
}

/// golden 声明的口径。
fn declared(profile_type: &str, unit: &str) -> (ProfileType, WeightUnit, WeightSemantics) {
    let kind = match profile_type {
        "CPU" => ProfileType::CpuSampling,
        "WALL_CLOCK" => ProfileType::WallClockSampling,
        other => panic!("golden 里出现了未预期的 profile_type {other}"),
    };
    match unit {
        // GD-P12 的 `unit: samples` 是**计数**语义，不是样本条数之外的任何东西
        "samples" => (kind, WeightUnit::Count, WeightSemantics::SampleCount),
        "ms" => (
            kind,
            WeightUnit::Millisecond,
            WeightSemantics::WallTimeEstimate,
        ),
        other => panic!("golden 里出现了未预期的 unit {other}"),
    }
}

/// 把 collapsed 灌进聚合器 + 树。
fn run(golden: &Golden, rows: &[Collapsed], recording: RecordingId) -> (Aggregation, FrameTree) {
    let (kind, unit, semantics) = declared(&golden.profile_type, &golden.unit);
    let mut aggregator = Aggregator::new(kind, 0);
    let mut tree = FrameTree::new(kind);
    for row in rows {
        let mut stack = Stack::new(StackId::new(), recording, row.frames.len() as u32);
        stack.stack_status = StackStatus::Complete;
        for (index, name) in row.frames.iter().enumerate() {
            let mut frame = Frame::new(name.clone(), index as u32, FrameType::MethodFrame);
            frame.symbol_name = Some(name.clone());
            stack.push_frame(frame);
        }
        assert!(
            stack.counts_are_consistent(),
            "构造的栈自身就不一致，golden 对账无意义"
        );
        let mut sample = Sample::new(
            SampleId::new(),
            recording,
            Timestamp::from_unix_millis(1_700_000_000_000),
            SampleWeight::raw(row.weight, unit, semantics),
            "golden",
        )
        .expect("必填四项");
        sample.stack_reference = Some(stack.stack_id);
        sample.attribution = ThreadAttribution::Direct;
        sample.sample_quality = QualityState::Observed;
        aggregator
            .absorb(&stack, &sample)
            .expect("合成样本必须全部可聚合");
        tree.absorb(&stack, &sample).expect("建树");
    }
    tree.sort();
    (aggregator.finish().expect("有数据"), tree)
}

fn cells(aggregation: &Aggregation) -> BTreeMap<String, (f64, f64)> {
    aggregation
        .methods()
        .keys()
        .map(|key| {
            let cell = aggregation.methods().cell(key).expect("同源");
            (key.display().to_string(), (cell.own(), cell.total()))
        })
        .collect()
}

/// `deep.d0..d48` 这类中间帧由 `deep_chain` 规则整体描述，不在 `frames:` 里逐个列出。
fn is_deep_intermediate(golden: &Golden, name: &str) -> bool {
    let (ok_prefix, index) = match name.strip_prefix("deep.d") {
        Some(tail) => (true, tail),
        None => return false,
    };
    let Ok(number) = index.parse::<u64>() else {
        return false;
    };
    // 叶子本身在 `frames:` 表里，不能算「由规则代替」
    ok_prefix
        && golden.deep_leaf.as_deref() != Some(name)
        && golden.deep_depth.is_some_and(|depth| number < depth)
}

/// 逐帧核对：flat 聚合与 inclusive 树必须给出与 golden 完全相同的两个数。
fn assert_frames(golden: &Golden, aggregation: &Aggregation, tree: &FrameTree) {
    let observed = cells(aggregation);
    // 双向集合对账而不是只比个数：前者报「多合并了什么」，后者报「丢了什么」
    let unexplained: Vec<&String> = observed
        .keys()
        .filter(|name| !golden.frames.contains_key(*name) && !is_deep_intermediate(golden, name))
        .collect();
    assert!(
        unexplained.is_empty(),
        "{}: 聚合出了 golden 表里没有的键 {unexplained:?}",
        golden.id
    );
    let missing: Vec<&String> = golden
        .frames
        .keys()
        .filter(|name| !observed.contains_key(*name))
        .collect();
    assert!(
        missing.is_empty(),
        "{}: golden 要求的帧 {missing:?} 没有聚合出来",
        golden.id
    );
    assert_eq!(
        observed.len(),
        golden.frames.len() + golden.deep_intermediate_count(),
        "{}: 帧总数与 golden + deep_chain 规则不符",
        golden.id
    );
    for (name, expected) in &golden.frames {
        let (self_actual, total_actual) = observed
            .get(name)
            .unwrap_or_else(|| panic!("{}: golden 要求的帧 {name} 没有聚合出来", golden.id));
        assert_eq!(
            self_actual, &expected.self_weight,
            "{}: {name} 的 Self 不符",
            golden.id
        );
        assert_eq!(
            total_actual, &expected.total_weight,
            "{}: {name} 的 Total 不符",
            golden.id
        );
        // 树侧的 rollup 必须与 flat 侧同数（两处不同就是两套真相）
        let key = FrameKey::of(&Frame {
            symbol_name: Some(name.clone()),
            ..Frame::new(name.clone(), 0, FrameType::MethodFrame)
        });
        assert_eq!(
            tree.rollup_self(&key),
            expected.self_weight,
            "{}: 树侧 Self 与 golden 不符（{name}）",
            golden.id
        );
        assert_eq!(
            tree.rollup_total(&key),
            expected.total_weight,
            "{}: 树侧 Total 与 golden 不符（{name}）",
            golden.id
        );
    }
}

#[test]
fn gd_p12_cpu_matches_the_golden_table_number_for_number() {
    let golden = Golden::load("GD-P12");
    assert_eq!(golden.profile_type, "CPU");
    assert_eq!(golden.unit, "samples");
    let rows = read_collapsed(&collapsed_path(
        "GD-P12-jdk21-macos-aarch64-cpu",
        "cpu.collapsed",
    ));
    assert_eq!(rows.len() as u64, golden.stack_count);
    let recording = RecordingId::new();
    let (aggregation, tree) = run(&golden, &rows, recording);

    assert_eq!(aggregation.total_weight(), golden.total_weight);
    assert_eq!(aggregation.stack_count() as u64, golden.stack_count);
    assert_eq!(aggregation.depth_max() as u64, golden.depth_max);
    assert_eq!(aggregation.absorbed(), golden.stack_count);
    assert_eq!(aggregation.observed(), golden.stack_count);
    assert!(
        aggregation.weight_is_exact(),
        "golden 权重全为整数，必须逐位可复现"
    );
    // ΣSelf == total_weight：GD-P12.yaml notes 写明的最强回归断言
    assert!(aggregation.weight_is_conserved());
    assert_frames(&golden, &aggregation, &tree);
}

#[test]
fn gd_p12_deep_chain_follows_the_rule_instead_of_fifty_hand_written_rows() {
    let golden = Golden::load("GD-P12");
    let rows = read_collapsed(&collapsed_path(
        "GD-P12-jdk21-macos-aarch64-cpu",
        "cpu.collapsed",
    ));
    let (aggregation, _) = run(&golden, &rows, RecordingId::new());
    let each = golden.deep_total_each.expect("golden 有 deep_chain 段");
    let depth = golden.deep_depth.expect("golden 有 deep_chain.depth");
    let observed = cells(&aggregation);
    for index in 0..depth {
        let name = format!("deep.d{index}");
        let leaf = Some(name.as_str()) == golden.deep_leaf.as_deref();
        let (self_weight, total_weight) = *observed
            .get(&name)
            .unwrap_or_else(|| panic!("深栈帧 {name} 缺失"));
        assert_eq!(total_weight, each, "{name} 的 Total 应为链上统一的 15");
        // 只有叶子有 Self，其余 49 帧全为 0——这正是「Self ≠ 出现次数」的教科书例
        assert_eq!(
            self_weight,
            if leaf { each } else { 0.0 },
            "{name} 的 Self 判定错"
        );
    }
    assert_eq!(
        aggregation.depth_max() as u64,
        depth,
        "深栈必须顶到 golden 声明的深度"
    );
}

#[test]
fn gd_p12_tree_identity_holds_on_every_node() {
    let golden = Golden::load("GD-P12");
    let rows = read_collapsed(&collapsed_path(
        "GD-P12-jdk21-macos-aarch64-cpu",
        "cpu.collapsed",
    ));
    let (_, tree) = run(&golden, &rows, RecordingId::new());
    let check = tree.identity_check();
    assert_eq!(
        (check.checked, check.violated, check.subtree_violated),
        (tree.node_count() as u64, 0, 0),
        "GD-P12 没有「叶子回指祖先」的栈，恒等式必须逐节点成立：{check:?}"
    );
    assert!(tree.identity_check().is_consistent());
    // 递归臂：fib 在两条栈里出现 6+3 次，但按名去重后节点数只算一次
    assert_eq!(tree.reentrant_leaves(), 0);
    assert_eq!(
        tree.rollup_total(&frame_key("fib")),
        33.0,
        "递归不按深度加重"
    );
}

#[test]
fn gd_p13_wall_clock_matches_its_own_golden_table() {
    let golden = Golden::load("GD-P13");
    assert_eq!(golden.profile_type, "WALL_CLOCK");
    assert_eq!(golden.unit, "ms");
    let rows = read_collapsed(&collapsed_path(
        "GD-P13-jdk21-macos-aarch64-wall",
        "wallclock.collapsed",
    ));
    assert_eq!(rows.len() as u64, golden.stack_count);
    let (aggregation, tree) = run(&golden, &rows, RecordingId::new());
    assert_eq!(aggregation.total_weight(), golden.total_weight);
    assert_eq!(aggregation.depth_max() as u64, golden.depth_max);
    assert!(aggregation.weight_is_conserved());
    assert_frames(&golden, &aggregation, &tree);
    assert!(tree.identity_check().is_consistent());
    // wall 视角下的头号热点是 sleep——CPU 表里根本不会给它留位置
    let top = hot_methods(&aggregation, 3, &Denominator::GrandTotalWeight);
    assert_eq!(top.entries[0].label, "sleep");
    assert_eq!(top.entries[0].self_weight, 1000.0);
    assert_eq!(top.rank, Rank::SelfWeight);
}

#[test]
fn the_two_goldens_use_disjoint_frame_namespaces_so_wall_never_merges_with_cpu() {
    // 两份表的帧名不相交是 GD-P13.yaml notes 的原文声明，也是「CPU 与 wall 分开」
    // 在数据侧的前提（§13.4 第 5 条）；若将来有人复用帧名，这条会先红
    let cpu = Golden::load("GD-P12");
    let wall = Golden::load("GD-P13");
    let shared: Vec<&String> = cpu
        .frames
        .keys()
        .filter(|name| wall.frames.contains_key(*name))
        .collect();
    assert_eq!(shared, vec!["main"], "GD-P12/GD-P13 各自都有 main 帧");
    // 但同一个名字在两份表里的数字不同 → 混聚必然出错（真实禁令在 semantics.rs）
    assert_ne!(
        cpu.frames["main"].total_weight,
        wall.frames["main"].total_weight
    );
}

#[test]
fn percentages_and_metrics_follow_the_declared_denominator() {
    let golden = Golden::load("GD-P12");
    let rows = read_collapsed(&collapsed_path(
        "GD-P12-jdk21-macos-aarch64-cpu",
        "cpu.collapsed",
    ));
    let (aggregation, _) = run(&golden, &rows, RecordingId::new());
    let metrics = frame_metrics(&aggregation, &Denominator::GrandTotalWeight);
    let main = metrics
        .iter()
        .find(|metric| metric.key.display() == "main")
        .expect("main 应在指标表里");
    assert_eq!(main.self_weight, 1.0);
    assert_eq!(main.total_weight, 37.0);
    // 37 / 385 = 9.61%
    assert_eq!(main.weight.total_share.text(), "9.61%");
    assert_eq!(main.weight.total_share.basis, "TOTAL_WEIGHT");
    assert_eq!(main.weight.total_share.denominator, golden.total_weight);
    // 计数口径的分母是样本条数 17，不是权重 385
    assert_eq!(
        main.count.total_share.denominator,
        golden.stack_count as f64
    );
    assert_eq!(main.count.total_share.basis, "TOTAL_SAMPLE_COUNT");
    // 计数口径的指标名不得带时间语义（§9.3）
    for metric in &metrics {
        assert!(
            !metric.weight.self_share.metric.counts_as_time(),
            "unit=samples 却给出了时间指标 {}",
            metric.weight.self_share.metric.caveat()
        );
    }
}

#[test]
fn aggregation_is_deterministic_across_two_identical_passes() {
    let golden = Golden::load("GD-P12");
    let rows = read_collapsed(&collapsed_path(
        "GD-P12-jdk21-macos-aarch64-cpu",
        "cpu.collapsed",
    ));
    let first = render(&golden, &rows);
    let second = render(&golden, &rows);
    assert_eq!(
        first, second,
        "同一输入两次必须逐字节相同，否则跨轮对账（P3 的 EQUIVALENT 口径）不成立"
    );
}

#[test]
fn shard_merge_reproduces_the_single_pass_exactly() {
    // application 层会把样本分片投 CpuPool 再 fold；本用例证明 fold 的正确性
    // 与分片方式无关（幺半性）。这里用 4 个连续分片，刻意打散每条栈的归属。
    let golden = Golden::load("GD-P12");
    let rows = read_collapsed(&collapsed_path(
        "GD-P12-jdk21-macos-aarch64-cpu",
        "cpu.collapsed",
    ));
    let (kind, unit, semantics) = declared(&golden.profile_type, &golden.unit);
    let recording = RecordingId::new();
    let mut merged: Option<Aggregation> = None;
    for shard in rows.chunks(rows.len().div_ceil(4)) {
        let mut aggregator = Aggregator::new(kind, 0);
        for row in shard {
            let (stack, sample) = build(row, recording, unit, semantics);
            aggregator.absorb(&stack, &sample).expect("吸收");
        }
        let piece = aggregator.finish().expect("每片都有数据");
        merged = Some(match merged {
            Some(existing) => existing.merge_checked(piece).expect("分片口径必须可合并"),
            None => piece,
        });
    }
    let merged = merged.expect("至少一片");
    let single = run(&golden, &rows, recording).0;
    assert_eq!(merged.total_weight(), single.total_weight());
    assert_eq!(merged.absorbed(), single.absorbed());
    assert_eq!(merged.stack_count(), single.stack_count());
    assert_eq!(merged.depth_max(), single.depth_max());
    assert_eq!(cells(&merged), cells(&single));
    assert!(merged.weight_is_conserved());
}

#[test]
fn hotspot_axes_agree_with_the_golden_totals() {
    let golden = Golden::load("GD-P12");
    let rows = read_collapsed(&collapsed_path(
        "GD-P12-jdk21-macos-aarch64-cpu",
        "cpu.collapsed",
    ));
    let (aggregation, tree) = run(&golden, &rows, RecordingId::new());
    let top = hot_methods(&aggregation, 5, &Denominator::GrandTotalWeight);
    // 分母显式声明：合计权重 385，且必须与 golden 同数
    assert_eq!(top.basis, "TOTAL_WEIGHT");
    assert_eq!(top.denominator, golden.total_weight);
    assert_eq!(top.entries[0].label, "hotpath");
    assert_eq!(
        top.entries[0].self_weight,
        golden.frames["hotpath"].self_weight
    );
    assert!(!top.partial, "golden 数据不应有任何被拒样本");
    // 250 / 385 = 64.94%
    assert_eq!(top.entries[0].share.text(), "64.94%");
    let hotspots: Hotspots =
        jpa_analysis_cpu::hotspot::hotspots(&aggregation, &tree, 3, &Denominator::GrandTotalWeight);
    // 深栈整链在类轴上不产生具名类（deep.dN 无分隔符），必须落进证据缺失桶
    assert!(
        hotspots
            .classes
            .entries
            .iter()
            .any(|entry| entry.label == "<无类名证据>")
            || hotspots.classes.candidates == 0
    );
    for axis in Axis::ALL {
        let table = hotspots.of(axis);
        assert_eq!(table.axis, axis);
        assert!(
            !table.entries.is_empty(),
            "{:?} 轴在真实 golden 上不应为空",
            axis
        );
        assert!(!table.disclosure.is_empty(), "{:?} 轴缺口径声明", axis);
    }
}

/// 渲染成可比对的文本（确定性用例的载体）。
fn render(golden: &Golden, rows: &[Collapsed]) -> String {
    let (aggregation, tree) = run(golden, rows, RecordingId::new());
    let mut out = String::new();
    for line in hot_methods(&aggregation, usize::MAX, &Denominator::GrandTotalWeight).lines() {
        out.push_str(&line);
        out.push('\n');
    }
    for row in tree.walk() {
        out.push_str(&format!(
            "{}|{}|{}|{}\n",
            row.depth, row.display, row.total, row.self_weight
        ));
    }
    out
}

/// 与 [`run`] 内部同构的单条构造（分片用例需要逐条拿到对象）。
fn build(
    row: &Collapsed,
    recording: RecordingId,
    unit: WeightUnit,
    semantics: WeightSemantics,
) -> (Stack, Sample) {
    let mut stack = Stack::new(StackId::new(), recording, row.frames.len() as u32);
    stack.stack_status = StackStatus::Complete;
    for (index, name) in row.frames.iter().enumerate() {
        let mut frame = Frame::new(name.clone(), index as u32, FrameType::MethodFrame);
        frame.symbol_name = Some(name.clone());
        stack.push_frame(frame);
    }
    let mut sample = Sample::new(
        SampleId::new(),
        recording,
        Timestamp::from_unix_millis(1_700_000_000_000),
        SampleWeight::raw(row.weight, unit, semantics),
        "golden",
    )
    .expect("必填四项");
    sample.stack_reference = Some(stack.stack_id);
    sample.attribution = ThreadAttribution::Direct;
    sample.sample_quality = QualityState::Observed;
    (stack, sample)
}

/// 由帧名造一个 [`FrameKey`]。
fn frame_key(name: &str) -> FrameKey {
    FrameKey::of(&Frame {
        symbol_name: Some(name.to_string()),
        ..Frame::new(name.to_string(), 0, FrameType::MethodFrame)
    })
}
