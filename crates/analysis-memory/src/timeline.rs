//! 跨 dump 横向对比（**M3**，JPA-04-005 §3.1 直方图与 §11 泄漏候选的反证）。
//!
//! ## 现场缺的那件事
//!
//! 41 现场有 4 份 hprof，「不可达占比 86%→87%→40%→45%」「Session 涨到 9616」
//! 「22 秒 Full GC 只回收 642 MiB」全靠手工 python 汇总。本模块把「多份快照的同类
//! 事实对齐到一条时间轴」变成产品能力。
//!
//! ## 三条硬纪律
//!
//! | 纪律 | 为什么 | 出处 |
//! |---|---|---|
//! | **join 键是类名而不是 `class_idx`** | `class_idx` 是本进程的紧凑下标，换一份 dump 就重新编号，拿它配对会把 A 的 `byte[]` 对到 B 的 `char[]` | 计划 M3；`hotspot::ClassHistogramEntry::class_idx` 注释 |
//! | **绝不用 objId 认定「同一个对象」** | objId 只在单次快照内唯一；`memory_service.rs` 开头已把这条写成域内否决 | **D-388** 同族；`application/src/memory_service.rs` L14-17 |
//! | **差分字段名必须带方向** | 参数顺序写反会让「单调下降」变成「单调上升」，直接推翻 [`crate::leak`] 的反证结论 | 计划风险表「跨 dump diff 语义漂移」 |
//!
//! 因此 [`ClassDelta`] 的每个数值列都是 `baseline_* / current_* / *_delta_signed` 三件套，
//! 而不是 `before / after`（before/after 是时间词，本层的两个入参是**参数位**，
//! 调用方完全可能把较晚的一份放在前面——见 [`diff_snapshots`] 的 `swapped` 披露）。
//!
//! ## 为什么没有落 CSR 边表
//!
//! 计划 R9 明确本轮不做持久化边表，所以 K 份 dump = K 次重解析 + 一次 hash join。
//! K ≤ 8 时 join 本身是 O(ΣK) 的毫秒级开销，重解析才是成本；本层不为它加缓存，
//! 也不假装它免费——[`MemoryDiff::note`] 会写明这里吃的是什么。

use std::collections::HashMap;

use jpa_domain::profile::ComparabilityVerdict;

/// 一份快照里的类直方图取样。
///
/// **类名由调用方给**：`hotspot::ClassHistogramEntry` 只有 `class_idx`，名字对照表
/// 住在 `jpa-application`（HPROF 的 `/` 分隔与 JVM 的 `.` 分隔在这里归一，见
/// [`join_key`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistogramSample<'a> {
    /// 类名原文（`java/lang/String` 或 `java.lang.String`，本层内部归一后配对）
    pub class_name: &'a str,
    /// 实例数
    pub instance_count: u64,
    /// shallow 合计（字节）
    pub shallow_bytes: u64,
    /// 按直接支配者归因的 retained（字节）。用这一列而不是 `retained_sum`：
    /// 后者同类互相支配时重复计数（**D-384**），跨快照比它等于比一个不守恒的量。
    pub retained_bytes: u64,
}

/// 两份快照里同一档类的差分行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassDelta {
    /// 归一后的类名（`/` 分隔，与 HPROF 原文同形）
    pub class_name: String,
    /// 基线侧实例数；该类只在另一侧出现时为 `None`（**不是 0**）
    pub baseline_instance_count: Option<u64>,
    /// 对比侧实例数
    pub current_instance_count: Option<u64>,
    /// `current - baseline`，缺侧按 0 参与减法但 [`Self::presence`] 会说明是缺侧
    pub instance_count_delta_signed: i64,
    /// 基线侧 retained（字节）
    pub baseline_retained_bytes: Option<u64>,
    /// 对比侧 retained（字节）
    pub current_retained_bytes: Option<u64>,
    /// `current - baseline`（字节）
    pub retained_delta_signed: i64,
    /// 两侧存在性，缺侧不能读成「降为 0」
    pub presence: HistogramPresence,
}

/// 一档类在两份快照里的存在性。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum HistogramPresence {
    /// 两侧都有
    Both,
    /// 只在基线侧（本层认作「这一档在对比侧没再出现」，不等于类被卸载）
    BaselineOnly,
    /// 只在对比侧（新增档，或基线侧被 Top-N 截掉了）
    CurrentOnly,
}

impl HistogramPresence {
    /// 全部取值（用例遍历用）。
    pub const ALL: [HistogramPresence; 3] = [
        HistogramPresence::Both,
        HistogramPresence::BaselineOnly,
        HistogramPresence::CurrentOnly,
    ];

    /// 机器可读标签。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            HistogramPresence::Both => "BOTH",
            HistogramPresence::BaselineOnly => "BASELINE_ONLY",
            HistogramPresence::CurrentOnly => "CURRENT_ONLY",
        }
    }
}

/// 类直方图的差分项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistogramDiff {
    /// 差分行，按 `|retained_delta_signed| desc → class_name asc` 固定序
    pub rows: Vec<ClassDelta>,
    /// 行数上限之外的档数（Top-N 截断披露，不静默）
    pub truncated_rows: usize,
    /// 两侧都出现的档数
    pub both_count: usize,
    /// 只在基线侧的档数
    pub baseline_only_count: usize,
    /// 只在对比侧的档数
    pub current_only_count: usize,
    /// 基线侧总档数（截断前）
    pub baseline_class_count: usize,
    /// 对比侧总档数（截断前）
    pub current_class_count: usize,
}

/// 直方图 hash join：一次建表 + 一次探测，O(K1 + K2)。
///
/// 两侧同名档重复时**相加**而不是取首个——HPROF 里同一个类名可能因不同 ClassLoader
/// 出现多个 `class_idx`（`hotspot.rs` 模块头第 3 条把数组并进了所属类桶），
/// 取首个会静默丢掉一份，差值就跟着错。
#[must_use]
pub fn diff_histogram(
    baseline: &[HistogramSample<'_>],
    current: &[HistogramSample<'_>],
    max_rows: usize,
) -> HistogramDiff {
    let mut left: HashMap<String, (u64, u64, u64)> = HashMap::with_capacity(baseline.len());
    for item in baseline {
        let entry = left.entry(join_key(item.class_name)).or_insert((0, 0, 0));
        entry.0 += item.instance_count;
        entry.1 += item.shallow_bytes;
        entry.2 += item.retained_bytes;
    }
    let mut right: HashMap<String, (u64, u64, u64)> = HashMap::with_capacity(current.len());
    for item in current {
        let entry = right.entry(join_key(item.class_name)).or_insert((0, 0, 0));
        entry.0 += item.instance_count;
        entry.1 += item.shallow_bytes;
        entry.2 += item.retained_bytes;
    }
    let mut rows: Vec<ClassDelta> = Vec::with_capacity(left.len() + right.len());
    for (name, (l_count, _, l_retained)) in &left {
        match right.get(name) {
            Some((r_count, _, r_retained)) => rows.push(ClassDelta {
                class_name: name.clone(),
                baseline_instance_count: Some(*l_count),
                current_instance_count: Some(*r_count),
                instance_count_delta_signed: signed(*r_count) - signed(*l_count),
                baseline_retained_bytes: Some(*l_retained),
                current_retained_bytes: Some(*r_retained),
                retained_delta_signed: signed(*r_retained) - signed(*l_retained),
                presence: HistogramPresence::Both,
            }),
            None => rows.push(ClassDelta {
                class_name: name.clone(),
                baseline_instance_count: Some(*l_count),
                current_instance_count: None,
                instance_count_delta_signed: -signed(*l_count),
                baseline_retained_bytes: Some(*l_retained),
                current_retained_bytes: None,
                retained_delta_signed: -signed(*l_retained),
                presence: HistogramPresence::BaselineOnly,
            }),
        }
    }
    for (name, (r_count, _, r_retained)) in &right {
        if left.contains_key(name) {
            continue;
        }
        rows.push(ClassDelta {
            class_name: name.clone(),
            baseline_instance_count: None,
            current_instance_count: Some(*r_count),
            instance_count_delta_signed: signed(*r_count),
            baseline_retained_bytes: None,
            current_retained_bytes: Some(*r_retained),
            retained_delta_signed: signed(*r_retained),
            presence: HistogramPresence::CurrentOnly,
        });
    }
    let both_count = rows
        .iter()
        .filter(|row| row.presence == HistogramPresence::Both)
        .count();
    let baseline_only_count = rows
        .iter()
        .filter(|row| row.presence == HistogramPresence::BaselineOnly)
        .count();
    let current_only_count = rows
        .iter()
        .filter(|row| row.presence == HistogramPresence::CurrentOnly)
        .count();
    rows.sort_by(|a, b| {
        b.retained_delta_signed
            .abs()
            .cmp(&a.retained_delta_signed.abs())
            .then_with(|| a.class_name.cmp(&b.class_name))
    });
    let truncated_rows = rows.len().saturating_sub(max_rows);
    rows.truncate(max_rows);
    HistogramDiff {
        rows,
        truncated_rows,
        both_count,
        baseline_only_count,
        current_only_count,
        baseline_class_count: left.len(),
        current_class_count: right.len(),
    }
}

/// 跨 dump 的候选匹配键。
///
/// 三段都是「形态」而不是「身份」：启发式档位 + 类名 + 引用路径的类名序列哈希。
/// **刻意不含 objId**（模块头第 2 条纪律）。路径哈希碰撞的后果是两档候选并成一行，
/// 因此 [`Self::note`] 侧永远同时给出类名原文，让读者能当场看出并错了。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CandidateMatchKey {
    /// 启发式标签（`"DominatedRetained"` 一类，来自 `format!("{:?}", Heuristic)`）
    pub heuristic: String,
    /// 候选代表节点的类名；认不出时为 `None`（不参与假装匹配）
    pub class_name: Option<String>,
    /// 最近引用路径上类名序列的 64-bit 哈希（见 [`root_path_signature`]）
    pub root_path_signature_hash: u64,
}

/// 一条候选在两份快照里的对比行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateDelta {
    /// 匹配键（回显类名与路径哈希，便于人工复核并档）
    pub key: CandidateMatchKey,
    /// 基线侧 retained（字节）
    pub baseline_retained_bytes: Option<u64>,
    /// 对比侧 retained（字节）
    pub current_retained_bytes: Option<u64>,
    /// `current - baseline`（字节）
    pub retained_delta_signed: i64,
    /// 基线侧实例数
    pub baseline_instance_count: Option<u64>,
    /// 对比侧实例数
    pub current_instance_count: Option<u64>,
    /// 实例数差
    pub instance_count_delta_signed: i64,
    /// 两侧存在性（复用直方图那套三态，不新建第二套 verdict）
    pub presence: HistogramPresence,
}

/// 候选序列里的一项（调用方从 [`crate::leak::LeakCandidate`] 折出来）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateSample<'a> {
    /// 启发式标签
    pub heuristic: &'a str,
    /// 类名（`None` = 本层认不出，不参与跨 dump 配对）
    pub class_name: Option<&'a str>,
    /// 超级根 → 代表节点的最短引用路径上的类名序列（自顶向下）
    pub root_path_classes: Vec<&'a str>,
    /// retained（字节）
    pub retained_bytes: u64,
    /// 实例数
    pub instance_count: u64,
}

/// 引用路径签名：路径上类名序列的 64-bit FNV-1a。
///
/// 为什么是类名序列而不是节点序列：跨 dump 能稳定复用的只有**形状**，
/// 节点下标与 objId 都不行。为什么内联一个哈希而不引依赖：本 crate 的依赖面是
/// 「kernel + domain」，FNV-1a 十二行、确定性、无碰撞担忧到 K ≤ 8 的量级。
#[must_use]
pub fn root_path_signature(classes: &[&str]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for name in classes {
        for byte in join_key(name).as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        // 分隔符：避免 `["ab","c"]` 与 `["abc"]` 撞同一个签名
        hash ^= 0x1f;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// 由一条取样算出它的跨 dump 匹配键。
///
/// 公开这个而不是让上层自己拼结构体：类名归一（`.` → `/`）与路径签名
/// 必须与 [`index_candidates`] 逐字同口径，抄第二遍就会在某一份 dump 上静默对不上。
#[must_use]
pub fn match_key_of(sample: &CandidateSample<'_>) -> CandidateMatchKey {
    CandidateMatchKey {
        heuristic: sample.heuristic.to_string(),
        class_name: sample.class_name.map(join_key),
        root_path_signature_hash: root_path_signature(&sample.root_path_classes),
    }
}

/// 把一份候选序列折成「匹配键 → 数值」。
#[must_use]
pub fn index_candidates(samples: &[CandidateSample<'_>]) -> HashMap<CandidateMatchKey, (u64, u64)> {
    let mut out: HashMap<CandidateMatchKey, (u64, u64)> = HashMap::with_capacity(samples.len());
    for sample in samples {
        let key = match_key_of(sample);
        // 同键多条时保留 retained 最大的一条：反证要削的是最强的候选。
        let entry = out.entry(key).or_insert((0, 0));
        if sample.retained_bytes > entry.0 {
            *entry = (sample.retained_bytes, sample.instance_count);
        }
    }
    out
}

/// 候选的跨 dump 对比：两侧键集合各扫一遍，O(N1 + N2)。
#[must_use]
pub fn diff_candidates(
    baseline: &[CandidateSample<'_>],
    current: &[CandidateSample<'_>],
) -> Vec<CandidateDelta> {
    let left = index_candidates(baseline);
    let right = index_candidates(current);
    let mut out: Vec<CandidateDelta> = Vec::with_capacity(left.len() + right.len());
    for (key, (l_retained, l_count)) in &left {
        match right.get(key) {
            Some((r_retained, r_count)) => out.push(CandidateDelta {
                key: key.clone(),
                baseline_retained_bytes: Some(*l_retained),
                current_retained_bytes: Some(*r_retained),
                retained_delta_signed: signed(*r_retained) - signed(*l_retained),
                baseline_instance_count: Some(*l_count),
                current_instance_count: Some(*r_count),
                instance_count_delta_signed: signed(*r_count) - signed(*l_count),
                presence: HistogramPresence::Both,
            }),
            None => out.push(CandidateDelta {
                key: key.clone(),
                baseline_retained_bytes: Some(*l_retained),
                current_retained_bytes: None,
                retained_delta_signed: -signed(*l_retained),
                baseline_instance_count: Some(*l_count),
                current_instance_count: None,
                instance_count_delta_signed: -signed(*l_count),
                presence: HistogramPresence::BaselineOnly,
            }),
        }
    }
    for (key, (r_retained, r_count)) in &right {
        if left.contains_key(key) {
            continue;
        }
        out.push(CandidateDelta {
            key: key.clone(),
            baseline_retained_bytes: None,
            current_retained_bytes: Some(*r_retained),
            retained_delta_signed: signed(*r_retained),
            baseline_instance_count: None,
            current_instance_count: Some(*r_count),
            instance_count_delta_signed: signed(*r_count),
            presence: HistogramPresence::CurrentOnly,
        });
    }
    out.sort_by(|a, b| {
        b.retained_delta_signed
            .abs()
            .cmp(&a.retained_delta_signed.abs())
            .then_with(|| a.key.cmp(&b.key))
    });
    out
}

/// 一个量在多份快照上的走势分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CrossDumpTrend {
    /// 逐份单调下降（允许持平但至少降一次）
    MonotonicDecreasing,
    /// 逐份单调上升（允许持平但至少升一次）
    MonotonicIncreasing,
    /// 有升有降
    Fluctuating,
    /// 全等序列：一份都没变。**不能读成「涨」也不能读成「稳」**，只说明本层没看见变化
    Flat,
    /// 只有一份快照，无走势可言
    SingleDump,
}

impl CrossDumpTrend {
    /// 全部取值（用例遍历用，防止加了变体却漏了标签）。
    pub const ALL: [CrossDumpTrend; 5] = [
        CrossDumpTrend::MonotonicDecreasing,
        CrossDumpTrend::MonotonicIncreasing,
        CrossDumpTrend::Fluctuating,
        CrossDumpTrend::Flat,
        CrossDumpTrend::SingleDump,
    ];

    /// 机器可读标签（进 JSON）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            CrossDumpTrend::MonotonicDecreasing => "MONOTONIC_DECREASING",
            CrossDumpTrend::MonotonicIncreasing => "MONOTONIC_INCREASING",
            CrossDumpTrend::Fluctuating => "FLUCTUATING",
            CrossDumpTrend::Flat => "FLAT",
            CrossDumpTrend::SingleDump => "SINGLE_DUMP",
        }
    }

    /// 人读措辞（只描述序列形状，不含评价）。
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            CrossDumpTrend::MonotonicDecreasing => "逐份下降",
            CrossDumpTrend::MonotonicIncreasing => "逐份上升",
            CrossDumpTrend::Fluctuating => "有升有降",
            CrossDumpTrend::Flat => "逐份持平",
            CrossDumpTrend::SingleDump => "只有一份快照，无走势",
        }
    }

    /// 这条走势是否构成 H1 候选的反证（把 `leak.rs` L226 的自然语言契约落成代码）。
    ///
    /// 反证条件原文是「同一 objId 在多个 dump 中 retained **单调下降**」，本层把它
    /// 放宽到「同一匹配键的 retained 单调下降」——objId 那条前提本身就是不能用的
    /// （模块头第 2 条纪律），放宽后的口径必须回读类名与路径签名复核。
    /// [`CrossDumpTrend::Flat`] **不算反证**：持平既可能是稳态也可能是预算截断，
    /// 本层没有能力区分。
    #[must_use]
    pub const fn is_h1_disproof(self) -> bool {
        matches!(self, CrossDumpTrend::MonotonicDecreasing)
    }
}

/// 按时间序（旧 → 新）分类一条无符号序列。
///
/// 空序列与单元素序列都是 [`CrossDumpTrend::SingleDump`]：一份 dump 推不出任何走势，
/// 把它报成 `FLAT` 会让「只采了一次」读成「确认没变」。
#[must_use]
pub fn trend_of(series: &[u64]) -> CrossDumpTrend {
    if series.len() < 2 {
        return CrossDumpTrend::SingleDump;
    }
    let mut saw_up = false;
    let mut saw_down = false;
    for pair in series.windows(2) {
        match pair[1].cmp(&pair[0]) {
            std::cmp::Ordering::Greater => saw_up = true,
            std::cmp::Ordering::Less => saw_down = true,
            std::cmp::Ordering::Equal => {}
        }
    }
    match (saw_up, saw_down) {
        (true, true) => CrossDumpTrend::Fluctuating,
        (true, false) => CrossDumpTrend::MonotonicIncreasing,
        (false, true) => CrossDumpTrend::MonotonicDecreasing,
        (false, false) => CrossDumpTrend::Flat,
    }
}

/// 一份快照的不可达侧事实（调用方从解析账本折出来）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReachabilitySample<'a> {
    /// 快照标签（通常是文件名）
    pub label: &'a str,
    /// 图内节点总数
    pub total_nodes: u64,
    /// 其中不可达节点数
    pub unreachable_nodes: u64,
    /// 可达堆字节（支配树超级根 retained）
    pub reachable_bytes: u64,
}

/// 不可达占比的一个轴点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReachabilityPoint {
    /// 快照标签
    pub label: String,
    /// 节点总数
    pub total_nodes: u64,
    /// 不可达节点数
    pub unreachable_nodes: u64,
    /// 不可达占比（千分比整数；分母为 0 时 `None`，不硬算成 0）
    pub unreachable_permille: Option<u32>,
    /// 可达堆字节
    pub reachable_bytes: u64,
    /// 与上一点的可达堆差（`current - previous`）；首点为 `None`
    pub reachable_delta_signed: Option<i64>,
}

/// 不可达占比走势（现场 86%→87%→40%→45% 那一跳就是这条）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReachabilityTrend {
    /// 逐点序列，顺序即调用方给的时间序
    pub points: Vec<ReachabilityPoint>,
    /// 不可达节点数的走势分类
    pub unreachable_trend: CrossDumpTrend,
    /// 可达堆字节的走势分类
    pub reachable_trend: CrossDumpTrend,
}

/// 折出不可达占比走势。占比用千分比整数而不是 `f64`：JSON 里的浮点会让
/// 「两份完全相同的 dump」在某些平台上产出逐字节不同的文本。
#[must_use]
pub fn reachability_trend(samples: &[ReachabilitySample<'_>]) -> ReachabilityTrend {
    let unreachable: Vec<u64> = samples.iter().map(|s| s.unreachable_nodes).collect();
    let reachable: Vec<u64> = samples.iter().map(|s| s.reachable_bytes).collect();
    let points = samples
        .iter()
        .enumerate()
        .map(|(index, sample)| {
            let permille = if sample.total_nodes == 0 {
                None
            } else {
                Some(
                    u32::try_from(
                        (u128::from(sample.unreachable_nodes) * 1000)
                            / u128::from(sample.total_nodes),
                    )
                    .unwrap_or(u32::MAX),
                )
            };
            let delta = index.checked_sub(1).map(|previous| {
                // 两个 u64 直接相减会在下溢时 panic（可达堆回落是常态），
                // 先各自饱和转 i64 再相减。
                signed(sample.reachable_bytes) - signed(samples[previous].reachable_bytes)
            });
            ReachabilityPoint {
                label: sample.label.to_string(),
                total_nodes: sample.total_nodes,
                unreachable_nodes: sample.unreachable_nodes,
                unreachable_permille: permille,
                reachable_bytes: sample.reachable_bytes,
                reachable_delta_signed: delta,
            }
        })
        .collect();
    ReachabilityTrend {
        points,
        unreachable_trend: trend_of(&unreachable),
        reachable_trend: trend_of(&reachable),
    }
}

/// 一次跨 dump 对比的输入：**一份已分析完的快照摘要**，不是原始图。
///
/// 刻意不吃 `ObjectGraph`——本层的成本必须是「名字串 join」而不是「再走一遍支配树」，
/// 否则 K 份 dump 会把 1086 MiB 那条 836 s 的流水线跑 K 遍。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemorySnapshot<'a> {
    /// 快照标签（通常是文件名）
    pub label: String,
    /// 采集时刻（epoch 毫秒，L1 透出的 HPROF header 时间）；缺省 = 该份没给
    pub captured_at_ms: Option<u64>,
    /// 类直方图取样
    pub histogram: Vec<HistogramSample<'a>>,
    /// 泄漏候选取样
    pub candidates: Vec<CandidateSample<'a>>,
    /// 可达性侧事实
    pub reachability: Option<ReachabilitySample<'a>>,
    /// 可比性档（由调用方按身份要素判定，本层不自己发明 verdict）
    pub comparability: ComparabilityVerdict,
}

/// 两份快照的完整差分。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryDiff {
    /// 基线侧标签
    pub baseline_label: String,
    /// 对比侧标签
    pub current_label: String,
    /// 直方图差分
    pub histogram: HistogramDiff,
    /// 候选差分
    pub candidates: Vec<CandidateDelta>,
    /// 两侧可比性档（取两者中更严的一档，`ComparabilityVerdict` 的 `Ord` 即严格度序）
    pub comparability: ComparabilityVerdict,
    /// 基线侧时刻并不早于对比侧（调用方参数顺序反了）——本层不纠正，只披露
    pub swapped: bool,
    /// 口径说明
    pub note: String,
}

/// 两份快照对比。
///
/// 本层**不重排参数**：谁在前就叫 `baseline_*`。但两份的时刻都能拿到时，若发现
/// 「基线侧反而更晚」就把 [`MemoryDiff::swapped`] 置真——现场那次 4 份 dump 是手工
/// 乱序传进来的，这个披露比悄悄换序更容易被发现。
#[must_use]
pub fn diff_snapshots(baseline: &MemorySnapshot<'_>, current: &MemorySnapshot<'_>) -> MemoryDiff {
    let swapped = match (baseline.captured_at_ms, current.captured_at_ms) {
        (Some(left), Some(right)) => left > right,
        _ => false,
    };
    MemoryDiff {
        baseline_label: baseline.label.clone(),
        current_label: current.label.clone(),
        histogram: diff_histogram(&baseline.histogram, &current.histogram, HISTOGRAM_TOP_N),
        candidates: diff_candidates(&baseline.candidates, &current.candidates),
        comparability: comparability_of(baseline, current),
        swapped,
        note: concat!(
            "跨 dump 的同类对齐按类名与引用路径形状配对，不按 objId：objId 只在单份快照内唯一。",
            "字段名带方向，baseline_* 就是第一个入参那一侧。",
            "本层只报两份快照的读数差，不判断差值意味着什么。"
        )
        .to_string(),
    }
}

/// 取两侧中更严的一档（`ComparabilityVerdict` 的声明序即严格度递增）。
#[must_use]
pub fn comparability_of(
    baseline: &MemorySnapshot<'_>,
    current: &MemorySnapshot<'_>,
) -> ComparabilityVerdict {
    baseline.comparability.max(current.comparability)
}

/// 直方图差分的默认行款上限。
///
/// 万级类种数全列进一份人读报告没有意义，但截断必须披露——见
/// [`HistogramDiff::truncated_rows`]。
pub const HISTOGRAM_TOP_N: usize = 50;

/// 一份候选序列按时间序折成「匹配键 → retained」后，求每个键的走势。
///
/// **只给在每一份快照里都出现的键出走势**。某个键只在 K 份里的 J 份出现过，
/// 本层无法区分「它消失了」与「它被 Top-N 截掉了」，给这种序列贴一个
/// `MONOTONIC_DECREASING` 就会凭一个截断副产品推翻一个候选。
///
/// 复杂度 **O(K·M)**（K = 份数，M = 每份键数）：先给每份建一次哈希索引，再逐键探测。
/// 计划 M3 字面要求的就是这条——「对每条 candidate 在 K 份 dump 上做 O(K) 扫描」。
/// 早期实现直接在每份的 `Vec` 上 `iter().find()`，那是 O(K·M²)：产品路径上 M ≤ 50
/// 时量不出来，`tests/timeline_join.rs` 的 N=10 k 档一跑就把它钉死。
///
/// 同一份内键重复时取**首次出现**的值（与 `Vec::find` 的旧语义逐字一致），
/// 不取最大值——折成 `index_candidates` 那种「保留最强一条」是调用方的口径，
/// 这里换了会让两份不同函数的结果对不上。
#[must_use]
pub fn trends_across(
    series: &[Vec<(CandidateMatchKey, u64)>],
) -> HashMap<CandidateMatchKey, CrossDumpTrend> {
    let mut out: HashMap<CandidateMatchKey, CrossDumpTrend> = HashMap::new();
    let Some(first) = series.first().filter(|_| series.len() >= 2) else {
        return out;
    };
    let indexes: Vec<HashMap<&CandidateMatchKey, u64>> = series
        .iter()
        .map(|snapshot| {
            let mut index: HashMap<&CandidateMatchKey, u64> =
                HashMap::with_capacity(snapshot.len());
            for (key, value) in snapshot {
                index.entry(key).or_insert(*value);
            }
            index
        })
        .collect();
    // 只从 first 出发：能在每一份里都配上的键必然也在 first 里，遍历全集是白走一遍。
    for (key, _) in first {
        let mut values: Vec<u64> = Vec::with_capacity(series.len());
        for index in &indexes {
            let Some(value) = index.get(key) else {
                values.clear();
                break;
            };
            values.push(*value);
        }
        if values.len() == series.len() {
            out.insert(key.clone(), trend_of(&values));
        }
    }
    out
}

/// HPROF 用 `/` 分隔类名，JVM 侧习惯用 `.`；配对一律归一到 `/`。
fn join_key(name: &str) -> String {
    name.replace('.', "/")
}

/// `u64 → i64` 的饱和转换。字节数与实例数都够不到 `i64::MAX`，但 `as` 的静默
/// 截断会把一个巨大的正差写成负数——那恰好是方向反转，比崩溃更难发现。
fn signed(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample<'a>(name: &'a str, count: u64, retained: u64) -> HistogramSample<'a> {
        HistogramSample {
            class_name: name,
            instance_count: count,
            shallow_bytes: count * 16,
            retained_bytes: retained,
        }
    }

    /// 参数交换 ⇒ 每个 `*_delta_signed` 反号。这条是计划风险表点名要的回归：
    /// 顺序写反会把「单调下降的反证」变成「单调上升」。
    #[test]
    fn swapping_the_arguments_flips_every_delta() {
        let a = [sample("com/x/A", 10, 1000), sample("com/x/B", 5, 500)];
        let b = [sample("com/x/A", 14, 1400), sample("com/x/C", 1, 90)];
        let forward = diff_histogram(&a, &b, 50);
        let backward = diff_histogram(&b, &a, 50);
        let left: HashMap<&str, i64> = forward
            .rows
            .iter()
            .map(|row| (row.class_name.as_str(), row.retained_delta_signed))
            .collect();
        let right: HashMap<&str, i64> = backward
            .rows
            .iter()
            .map(|row| (row.class_name.as_str(), row.retained_delta_signed))
            .collect();
        assert_eq!(
            left.get("com/x/A"),
            Some(&400),
            "baseline→current 应当升 400"
        );
        assert_eq!(right.get("com/x/A"), Some(&-400), "交换后必须反号");
        for (name, value) in &left {
            assert_eq!(right.get(name), Some(&-*value), "{name} 的反号不成立");
        }
    }

    /// 缺侧必须是 `None`，减法照算但存在性得说清「不是降到 0」。
    #[test]
    fn a_missing_side_is_absent_not_zero() {
        let a = [sample("com/x/Gone", 8, 800)];
        let b: [HistogramSample<'_>; 0] = [];
        let diff = diff_histogram(&a, &b, 50);
        assert_eq!(diff.rows.len(), 1);
        let row = &diff.rows[0];
        assert_eq!(row.presence, HistogramPresence::BaselineOnly);
        assert_eq!(row.current_retained_bytes, None);
        assert_eq!(row.retained_delta_signed, -800);
        assert_eq!(diff.baseline_only_count, 1);
        assert_eq!(diff.current_only_count, 0);
    }

    /// 点号与斜杠必须并到同一档（同一类在两份来源里写法可能不同）。
    #[test]
    fn dotted_and_slashed_names_join_together() {
        let a = [sample("java.lang.String", 100, 1000)];
        let b = [sample("java/lang/String", 120, 1200)];
        let diff = diff_histogram(&a, &b, 50);
        assert_eq!(diff.rows.len(), 1, "两种写法没有并档：{:?}", diff.rows);
        assert_eq!(diff.rows[0].presence, HistogramPresence::Both);
        assert_eq!(diff.rows[0].class_name, "java/lang/String");
    }

    /// 同名多档（不同 ClassLoader）相加而不是取首个。
    #[test]
    fn duplicate_names_on_one_side_are_summed() {
        let a = [sample("com/x/Dup", 3, 300), sample("com/x/Dup", 4, 400)];
        let b = [sample("com/x/Dup", 10, 1000)];
        let diff = diff_histogram(&a, &b, 50);
        assert_eq!(diff.rows.len(), 1);
        assert_eq!(diff.rows[0].baseline_retained_bytes, Some(700));
        assert_eq!(diff.rows[0].instance_count_delta_signed, 3);
    }

    /// 走势分类逐形覆盖，含「一份快照推不出走势」这条最容易写成 FLAT 的分支。
    #[test]
    fn every_trend_shape_classifies_as_declared() {
        assert_eq!(trend_of(&[]), CrossDumpTrend::SingleDump);
        assert_eq!(trend_of(&[7]), CrossDumpTrend::SingleDump);
        assert_eq!(
            trend_of(&[86, 87, 40, 45]),
            CrossDumpTrend::Fluctuating,
            "现场那条占比走势被分类错了"
        );
        assert_eq!(
            trend_of(&[10, 9, 9, 4]),
            CrossDumpTrend::MonotonicDecreasing
        );
        assert_eq!(trend_of(&[1, 1, 2, 2]), CrossDumpTrend::MonotonicIncreasing);
        assert_eq!(trend_of(&[5, 5, 5]), CrossDumpTrend::Flat);
    }

    /// 反证契约只在单调下降时成立：持平不算，一份快照更不算。
    #[test]
    fn only_a_strict_decline_is_an_h1_disproof() {
        for trend in CrossDumpTrend::ALL {
            assert_eq!(
                trend.is_h1_disproof(),
                trend == CrossDumpTrend::MonotonicDecreasing,
                "{trend:?} 的反证档位不对"
            );
        }
    }

    /// 路径签名吃的是形状：同一形状两侧对上，形状不同就不对。
    #[test]
    fn the_path_signature_matches_shape_and_not_identity() {
        let same = root_path_signature(&["com/x/Root", "com/x/Mid", "com/x/Leaf"]);
        assert_eq!(
            same,
            root_path_signature(&["com/x/Root", "com/x/Mid", "com/x/Leaf"])
        );
        assert_ne!(
            same,
            root_path_signature(&["com/x/Root", "com/x/Mid", "com/x/Other"]),
            "换了尾类型却没有换签名"
        );
        // 分隔符护栏：`["ab","c"]` 不得与 `["abc"]` 同签名
        assert_ne!(
            root_path_signature(&["ab", "c"]),
            root_path_signature(&["abc"])
        );
    }

    /// 候选配对不用 objId：两份快照里 objId 相同但形状不同 ⇒ 不许并成一档。
    #[test]
    fn candidate_matching_never_uses_the_object_id() {
        let baseline = [CandidateSample {
            heuristic: "DominatedRetained",
            class_name: Some("com/x/A"),
            root_path_classes: vec!["com/x/Holder", "com/x/A"],
            retained_bytes: 100,
            instance_count: 1,
        }];
        let current = [CandidateSample {
            heuristic: "DominatedRetained",
            class_name: Some("com/x/A"),
            root_path_classes: vec!["com/x/Other", "com/x/A"],
            retained_bytes: 100,
            instance_count: 1,
        }];
        let diff = diff_candidates(&baseline, &current);
        assert_eq!(diff.len(), 2, "形状不同却被并成了一行：{diff:?}");
        assert!(diff
            .iter()
            .all(|row| row.presence != HistogramPresence::Both));
    }

    /// 同键多候选时取 retained 最大的一条（削最强候选，不是削随便一条）。
    #[test]
    fn the_strongest_candidate_wins_a_collided_key() {
        let mut shared = CandidateSample {
            heuristic: "ClassConcentration",
            class_name: Some("com/x/B"),
            root_path_classes: vec![],
            retained_bytes: 10,
            instance_count: 2,
        };
        let strong = CandidateSample {
            retained_bytes: 900,
            instance_count: 3,
            ..shared.clone()
        };
        let indexed = index_candidates(&[shared.clone(), strong]);
        assert_eq!(indexed.values().count(), 1);
        assert_eq!(
            indexed.values().next().map(|(retained, _)| *retained),
            Some(900)
        );
        shared.retained_bytes = 1;
        assert_eq!(indexed.len(), 1);
    }

    /// 占比用千分比整数，且首点没有差值。
    #[test]
    fn reachability_trend_keeps_integers_and_no_first_delta() {
        let samples = [
            ReachabilitySample {
                label: "d1",
                total_nodes: 100,
                unreachable_nodes: 86,
                reachable_bytes: 1000,
            },
            ReachabilitySample {
                label: "d2",
                total_nodes: 100,
                unreachable_nodes: 40,
                reachable_bytes: 1600,
            },
        ];
        let trend = reachability_trend(&samples);
        assert_eq!(trend.points[0].unreachable_permille, Some(860));
        assert_eq!(trend.points[1].unreachable_permille, Some(400));
        assert_eq!(trend.points[0].reachable_delta_signed, None);
        assert_eq!(trend.points[1].reachable_delta_signed, Some(600));
        assert_eq!(trend.unreachable_trend, CrossDumpTrend::MonotonicDecreasing);
        assert_eq!(trend.reachable_trend, CrossDumpTrend::MonotonicIncreasing);
        // 分母 0 ⇒ None，不许硬算成 0（那会把「没统计」渲染成「0%」）
        let empty = [ReachabilitySample {
            label: "d0",
            total_nodes: 0,
            unreachable_nodes: 0,
            reachable_bytes: 0,
        }];
        assert_eq!(
            reachability_trend(&empty).points[0].unreachable_permille,
            None
        );
    }

    /// 可达堆回落（Full GC 后常见）：差值是负数而不是下溢 panic。
    #[test]
    fn a_drop_in_reachable_bytes_is_a_negative_delta() {
        let samples = [
            ReachabilitySample {
                label: "d1",
                total_nodes: 10,
                unreachable_nodes: 1,
                reachable_bytes: 4_000,
            },
            ReachabilitySample {
                label: "d2",
                total_nodes: 10,
                unreachable_nodes: 6,
                reachable_bytes: 1_500,
            },
        ];
        let trend = reachability_trend(&samples);
        assert_eq!(trend.points[1].reachable_delta_signed, Some(-2_500));
        assert_eq!(trend.reachable_trend, CrossDumpTrend::MonotonicDecreasing);
        assert_eq!(
            trend.unreachable_trend,
            CrossDumpTrend::MonotonicIncreasing,
            "两侧必须反向，同向说明差值算错了一侧"
        );
    }

    /// 只在每份里都出现的键才拿到走势；缺一份就回收，不拿部分序列冒充。
    #[test]
    fn a_key_missing_from_one_snapshot_gets_no_trend() {
        let key = |name: &str| CandidateMatchKey {
            heuristic: "DominatedRetained".to_string(),
            class_name: Some(name.to_string()),
            root_path_signature_hash: 1,
        };
        let series = vec![
            vec![(key("com/x/A"), 300u64), (key("com/x/B"), 200)],
            vec![(key("com/x/A"), 200)],
            vec![(key("com/x/A"), 100), (key("com/x/B"), 150)],
        ];
        let trends = trends_across(&series);
        assert_eq!(
            trends.get(&key("com/x/A")),
            Some(&CrossDumpTrend::MonotonicDecreasing),
            "A 三份都在且逐份下降，应判为反证命中"
        );
        assert!(
            !trends.contains_key(&key("com/x/B")),
            "B 缺了一份却有走势了"
        );
        // 单份快照 ⇒ 一份都算不出
        assert!(trends_across(&[series[0].clone()]).is_empty());
    }

    /// 可比性取更严的一档（`Ord` 就是严格度序，这里钉住它没被改）。
    #[test]
    fn the_stricter_comparability_wins() {
        let mut baseline = MemorySnapshot::default();
        let mut current = MemorySnapshot::default();
        baseline.comparability = ComparabilityVerdict::Comparable;
        current.comparability = ComparabilityVerdict::NormalizationRequired;
        assert_eq!(
            comparability_of(&baseline, &current),
            ComparabilityVerdict::NormalizationRequired
        );
        current.comparability = ComparabilityVerdict::Comparable;
        baseline.comparability = ComparabilityVerdict::NotComparable;
        assert_eq!(
            comparability_of(&baseline, &current),
            ComparabilityVerdict::NotComparable
        );
    }

    /// 时刻乱序只披露、不换序：`baseline_*` 永远是第一个入参那一侧。
    #[test]
    fn a_later_baseline_is_disclosed_not_relabelled() {
        let baseline = MemorySnapshot {
            label: "newer".to_string(),
            captured_at_ms: Some(2000),
            ..Default::default()
        };
        let current = MemorySnapshot {
            label: "older".to_string(),
            captured_at_ms: Some(1000),
            ..Default::default()
        };
        let diff = diff_snapshots(&baseline, &current);
        assert!(diff.swapped, "参数顺序反了却没披露");
        assert_eq!(diff.baseline_label, "newer");
        assert_eq!(diff.current_label, "older");
        // 时刻缺失时不得凭空报 swapped
        let blind = diff_snapshots(&MemorySnapshot::default(), &MemorySnapshot::default());
        assert!(!blind.swapped);
    }

    /// 措辞红线：本层的标签与说明不得出现结论级用词。
    #[test]
    fn no_trend_wording_becomes_a_conclusion() {
        const FORBIDDEN: [&str; 6] = ["泄漏", "卡死", "根因是", "必然", "导致了", "确认"];
        for trend in CrossDumpTrend::ALL {
            for text in [trend.label(), trend.describe()] {
                for word in FORBIDDEN {
                    assert!(!text.contains(word), "{text} 含结论级用词 {word:?}");
                }
            }
        }
        let note = diff_snapshots(&MemorySnapshot::default(), &MemorySnapshot::default()).note;
        for word in FORBIDDEN {
            assert!(!note.contains(word), "口径说明含结论级用词 {word:?}");
        }
    }
}
