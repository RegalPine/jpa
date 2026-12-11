//! 差分火焰图的计算部分（WP-P4-009，JPA-04-003 §9 + JPA-02-003 §12）。
//!
//! # 可比性校验前置是类型签名，不是文档
//!
//! 计划 Stage 5.1 的原话是「入口第一参数强制 [`ComparabilityVerdict`]，非
//! COMPARABLE 一律拒绝出树」。本模块的实现方式是把 domain 的**四道闸**当唯一
//! 判据：[`compare`] 先构造一个 [`ProfileComparison`] 门对象并用它对一次探针值，
//! `NOT_COMPARABLE` / 分母未声明 / 轴与结论矛盾 / 用不含负载量的分母掩盖负载差
//! 这四条任何一条命中就整棵图拒绝出数字，返回 [`ComparisonBlock`]。
//! 于是「先出图回头补个不合规的归一化」在这套 API 上不存在——不是因为我们
//! 提醒了调用方，而是因为拿不到 `DiffOutcome`。
//!
//! 探针值本身不参与输出：门对象的四个判据全是**数据集级**的（结论、轴、归一化
//! 声明），与具体某对数字无关；节点级只额外需要 [`DifferenceValue::is_usable()`]
//! 这条纯判据。这样既没有复写口径，也不会因为逐节点建 `ProfileComparison` 而
//! 把随机 UUID 混进本应逐字节稳定的产物里。
//!
//! # 六态与五档着色
//!
//! §9.5 列举六个差分状态，[`crate::model::DIFF_BANDS`] 只有五个着色档：
//! `Unmatched` **不着色**（它表示「没配上」，不是「变了」），因此 [`DiffBand`]
//! 有六个取值而着色枚举是它的子集，[`DiffBand::band_tag`] 对 `Unmatched`
//! 返回 `None`。把这件事写成类型而不是注释，UI 就没法给一个未配对的节点
//! 涂上「增长红」。

use std::collections::BTreeMap;

use jpa_domain::ids::{ComparisonId, ProfileId};
use jpa_domain::profile::{
    ComparabilityAssessment, ComparisonBlock, DifferenceValue, Normalization, ProfileMetric,
};

use crate::flame::{FlameGraphDataset, FlameNode, FlameTree, FrameIdentity, WeightBasis};
use crate::model::DIFF_BANDS;

/// 节点匹配策略（§9.4 四种）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum MatchPolicy {
    /// 精确方法身份：忽略调用路径，同名同身份即同一节点
    #[default]
    ExactMethod,
    /// 精确栈：完整路径身份序列必须逐帧相同
    ExactStack,
    /// 归一化栈：路径先去重相邻重复身份（递归展开差异），再比对
    NormalizedStack,
    /// 按符号文本匹配（§9.3 末句：不能仅凭方法名称匹配，故置信度直接降级）
    SymbolText {
        /// 匹配前对文本做的规范化说明（空串表示未规范化）
        normalization: String,
    },
}

impl MatchPolicy {
    /// §9.4 原文四种。
    pub const SPEC_LEN: usize = 4;

    /// 全部取值（`SymbolText` 带参数，登记用默认值）。
    pub const ALL: [MatchPolicy; 4] = [
        MatchPolicy::ExactMethod,
        MatchPolicy::ExactStack,
        MatchPolicy::NormalizedStack,
        MatchPolicy::SymbolText {
            normalization: String::new(),
        },
    ];

    /// 报告用标签。
    #[must_use]
    pub const fn tag(&self) -> &'static str {
        match self {
            Self::ExactMethod => "EXACT_METHOD",
            Self::ExactStack => "EXACT_STACK",
            Self::NormalizedStack => "NORMALIZED_STACK",
            Self::SymbolText { .. } => "SYMBOL_TEXT",
        }
    }

    /// 是否满足 §9.3「依据稳定 Method Identity」。
    #[must_use]
    pub const fn is_identity_based(&self) -> bool {
        !matches!(self, Self::SymbolText { .. })
    }
}

/// 差分状态（§9.5 六态）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DiffBand {
    /// 候选侧新增（含 §9.8 的「基线为零」）
    Added,
    /// 候选侧消失
    Removed,
    /// 两侧都在，候选更大
    Increased,
    /// 两侧都在，候选更小
    Decreased,
    /// 两侧都在且逐位相等
    Unchanged,
    /// 没配上：只可能是匹配策略或身份退化导致，**不得**解释为性能变化
    Unmatched,
}

impl DiffBand {
    /// §9.5 原文六态。
    pub const SPEC_LEN: usize = 6;

    /// 全部取值。
    pub const ALL: [DiffBand; 6] = [
        DiffBand::Added,
        DiffBand::Removed,
        DiffBand::Increased,
        DiffBand::Decreased,
        DiffBand::Unchanged,
        DiffBand::Unmatched,
    ];

    /// 着色档标签（[`DIFF_BANDS`] 五档之一）；`Unmatched` 不着色。
    #[must_use]
    pub const fn band_tag(self) -> Option<&'static str> {
        match self {
            Self::Added => Some(DIFF_BANDS[0]),
            Self::Removed => Some(DIFF_BANDS[1]),
            Self::Increased => Some(DIFF_BANDS[2]),
            Self::Decreased => Some(DIFF_BANDS[3]),
            Self::Unchanged => Some(DIFF_BANDS[4]),
            Self::Unmatched => None,
        }
    }

    /// §9.5 末句：Added / Removed 可能来自代码、环境、采样范围、符号解析、
    /// 身份变化，不能自动解释为回归或改善。
    #[must_use]
    pub const fn refuses_causal_reading(self) -> bool {
        matches!(self, Self::Added | Self::Removed | Self::Unmatched)
    }
}

/// 差分置信度（§9.9）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DiffConfidence {
    /// 可比、按身份匹配、两侧都有值
    Grounded,
    /// 结论成立但存在削弱因素（策略非身份匹配、轴有警告、值单边缺失）
    Limited,
    /// 不足以给结论（§9.9 末句「不满足可比条件时应显示 Inconclusive」）
    Inconclusive,
}

impl DiffConfidence {
    /// 全部取值。
    pub const ALL: [DiffConfidence; 3] = [
        DiffConfidence::Grounded,
        DiffConfidence::Limited,
        DiffConfidence::Inconclusive,
    ];

    /// 报告用标签。
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::Grounded => "GROUNDED",
            Self::Limited => "LIMITED",
            Self::Inconclusive => "INCONCLUSIVE",
        }
    }
}

/// 一个差分节点（§9.2 `DifferentialProfile` 的逐节点展开）。
#[derive(Debug, Clone, PartialEq)]
pub struct DiffNode {
    /// 匹配键（策略决定其形状，§9.4）
    pub match_key: String,
    /// 展示名
    pub label: String,
    /// 深度
    pub depth: u32,
    /// 帧身份键（§9.3 稳定身份，`SymbolText` 策略下仍保留以便复核）
    pub identity_key: String,
    /// 基线侧值（`None` = 该侧没有这个节点）
    pub baseline: Option<f64>,
    /// 候选侧值
    pub candidate: Option<f64>,
    /// 域层差值对（只在两侧都有值时存在）
    pub difference: Option<DifferenceValue>,
    /// 归一化后的差值（仅在声明了归一化时存在）
    pub normalized_delta: Option<f64>,
    /// 状态
    pub band: DiffBand,
    /// 置信度
    pub confidence: DiffConfidence,
    /// 为什么是这个结论（§9.5 末句的强制披露）
    pub note: Option<String>,
}

impl DiffNode {
    /// §9.8：基线为零时不算百分比增长。
    #[must_use]
    pub fn growth_ratio(&self) -> Option<f64> {
        let value = self.difference?;
        (!value.baseline_is_zero() && value.is_usable())
            .then(|| value.ratio())
            .flatten()
    }

    /// 绝对差（candidate − baseline）；单边缺失时按 §9.5 不补零，返回 `None`。
    #[must_use]
    pub fn delta(&self) -> Option<f64> {
        self.difference.map(|value| value.delta())
    }
}

/// 拒绝出差分图的理由。
#[derive(Debug, Clone, PartialEq)]
pub enum DiffRejection {
    /// domain 四道闸命中（含 `NOT_COMPARABLE`）
    Blocked(ComparisonBlock),
    /// 两侧权重口径不一致（单位/语义/估计档位不同）
    IncompatibleWeightBasis {
        /// 基线口径
        baseline: String,
        /// 候选口径
        candidate: String,
    },
    /// 某一侧根本没有可布局的宽度
    NoWidthOnSide(&'static str),
    /// 指标在当前口径下没有值
    MetricHasNoValues(ProfileMetric),
}

impl DiffRejection {
    /// 可直接写进报告的说明。
    #[must_use]
    pub fn explanation(&self) -> String {
        match self {
            Self::Blocked(block) => block.explanation(),
            Self::IncompatibleWeightBasis {
                baseline,
                candidate,
            } => {
                format!("两侧权重口径不同（基线 {baseline} / 候选 {candidate}），差分结果没有意义")
            }
            Self::NoWidthOnSide(side) => {
                format!("{side}侧没有可用的聚合权重，无法按宽度差分（§7.1）")
            }
            Self::MetricHasNoValues(metric) => {
                format!(
                    "指标 {} 在当前数据里没有取值，差分拒绝出数字",
                    metric_tag(*metric)
                )
            }
        }
    }
}

/// 一次差分的产物。
#[derive(Debug, Clone, PartialEq)]
pub struct DiffOutcome {
    /// 生效的可比性结论（原样带回，报告必须能说出为什么降级）
    pub assessment: ComparabilityAssessment,
    /// 生效的归一化声明
    pub normalization: Option<Normalization>,
    /// 生效的匹配策略
    pub policy: MatchPolicy,
    /// 差分指标
    pub metric: ProfileMetric,
    /// 节点（按 (深度升序, |Δ| 降序, 匹配键升序) 排，跨轮可复现）
    pub nodes: Vec<DiffNode>,
    /// 各状态计数
    pub band_counts: [u32; 6],
    /// §12.4 的口径文案（不重写，直接引用 domain）
    pub caveat: &'static str,
    /// 整体置信度
    pub confidence: DiffConfidence,
    /// 披露
    pub notes: Vec<String>,
}

impl DiffOutcome {
    /// 是否一个数字都没有（`NOT_COMPARABLE` 走的是 [`DiffRejection`]，这里为假，
    /// 但「全 Unmatched」也是同样危险的图，必须能被调用方检出）。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// 某个状态的节点数。
    #[must_use]
    pub fn count_of(&self, band: DiffBand) -> u32 {
        self.band_counts[band_index(band)]
    }

    /// §9.7 的着色语义：返回该节点的着色档，`Unmatched` 为 `None`。
    ///
    /// 只做枚举映射，不回扫 `nodes`——它在绘制热路径上按帧调用。
    #[must_use]
    pub fn color_band(&self, node: &DiffNode) -> Option<&'static str> {
        node.band.band_tag()
    }

    /// 把差分状态映射回某一侧的树，供差分火焰图上色。
    ///
    /// 返回数组按节点下标对齐（长度 = 树节点数），根节点固定 `None`：它是容器
    /// 而不是数据（§6.5），给根上差分色会把「根总是存在」读成「根未变」。
    /// 同一匹配键下的多个节点得到同一状态——`ExactMethod` 本来就是把跨路径的
    /// 同身份合为一个结论。
    #[must_use]
    pub fn band_lookup(&self, dataset: &FlameGraphDataset) -> Vec<Option<DiffBand>> {
        let lookup: BTreeMap<&str, DiffBand> = self
            .nodes
            .iter()
            .map(|node| (node.match_key.as_str(), node.band))
            .collect();
        let tree = &dataset.tree;
        tree.nodes
            .iter()
            .map(|node| {
                if node.node_id == tree.root {
                    return None;
                }
                lookup
                    .get(match_key(tree, node, &self.policy).as_str())
                    .copied()
            })
            .collect()
    }

    /// 报告行（含 §9.5 末句的强制免责声明）。
    #[must_use]
    pub fn disclosure(&self) -> Vec<(&'static str, String)> {
        let mut rows: Vec<(&'static str, String)> = vec![
            ("METRIC", metric_tag(self.metric).to_string()),
            ("CAVEAT", self.caveat.to_string()),
            ("MATCH_POLICY", self.policy.tag().to_string()),
            ("COMPARABILITY", self.assessment.verdict.tag().to_string()),
            ("CONFIDENCE", self.confidence.tag().to_string()),
        ];
        for band in DiffBand::ALL {
            rows.push((
                BAND_LABELS[band_index(band)],
                self.count_of(band).to_string(),
            ));
        }
        rows
    }
}

/// 六个状态的报告键名（下标与 [`band_index`] 对齐）。
pub const BAND_LABELS: [&str; 6] = [
    "BAND_ADDED",
    "BAND_REMOVED",
    "BAND_INCREASED",
    "BAND_DECREASED",
    "BAND_UNCHANGED",
    "BAND_UNMATCHED",
];

/// 状态在计数数组里的下标。
#[must_use]
pub fn band_index(band: DiffBand) -> usize {
    match band {
        DiffBand::Added => 0,
        DiffBand::Removed => 1,
        DiffBand::Increased => 2,
        DiffBand::Decreased => 3,
        DiffBand::Unchanged => 4,
        DiffBand::Unmatched => 5,
    }
}

/// 计算差分火焰图（§9.1~§9.9）。
///
/// # 参数顺序就是纪律
///
/// 第一个参数是 [`ComparabilityAssessment`]：不看它就无法调用本函数，也就无法
/// 在没做可比性判定的情况下画出一张差分图。`assessment` 应由
/// `domain::profile::ProfileBaseline::comparability()` 一类判据产出，本层不猜。
///
/// # 归一化
///
/// `normalization` 为 `Some` 时按 §9.6 折算：绝对权重不折算，占比与单位量折算后
/// 写入 [`DiffNode::normalized_delta`]。折算只在 domain 认为分母可用
/// （[`Normalization::ratio_usable`]）时进行，否则只出绝对值并在
/// [`DiffOutcome::notes`] 里说明为什么没有归一化列。
pub fn compare(
    assessment: ComparabilityAssessment,
    normalization: Option<Normalization>,
    baseline: &FlameGraphDataset,
    candidate: &FlameGraphDataset,
    metric: ProfileMetric,
    policy: MatchPolicy,
) -> Result<DiffOutcome, DiffRejection> {
    // ---- 第一道：可比性。四道闸全部由 domain 判定，本层不复写 ----------
    let gate = ProfileComparisonProbe::new(assessment.clone(), normalization.clone(), metric);
    if let Some(block) = gate.probe() {
        return Err(DiffRejection::Blocked(block));
    }

    // ---- 第二道：口径必须一致 ----------------------------------------
    let baseline_basis = describe_basis(&baseline.basis);
    let candidate_basis = describe_basis(&candidate.basis);
    if baseline_basis != candidate_basis {
        return Err(DiffRejection::IncompatibleWeightBasis {
            baseline: baseline_basis,
            candidate: candidate_basis,
        });
    }
    for (side, dataset) in [("基线", baseline), ("候选", candidate)] {
        if !dataset.basis.has_width() && metric.uses_weight() {
            return Err(DiffRejection::NoWidthOnSide(side));
        }
    }

    // ---- 第三道：取两侧节点表 ----------------------------------------
    let left = collect(&baseline.tree, metric, &policy, &baseline.basis)?;
    let right = collect(&candidate.tree, metric, &policy, &candidate.basis)?;
    if left.is_empty() && right.is_empty() {
        return Err(DiffRejection::MetricHasNoValues(metric));
    }

    // ---- 第四道：逐键配对 --------------------------------------------
    // `collect` 返回 `BTreeMap`，键天然升序；两侧并集取完后排序去重，
    // 于是配对顺序与哈希迭代无关（同输入逐字节相同）。
    let mut keys: Vec<&String> = left.keys().chain(right.keys()).collect();
    keys.sort_unstable();
    keys.dedup();

    let confidence_floor = if policy.is_identity_based() {
        DiffConfidence::Grounded
    } else {
        DiffConfidence::Limited
    };
    let weakened = assessment.verdict != jpa_domain::profile::ComparabilityVerdict::Comparable;
    let factor = normalization
        .as_ref()
        .filter(|normalization| normalization.ratio_usable())
        .and_then(|normalization| {
            normalization
                .denominator
                .map(|denominator| 1.0 / denominator)
        });

    let mut nodes: Vec<DiffNode> = Vec::new();
    let mut notes = Vec::new();
    if normalization.is_some() && factor.is_none() {
        notes.push("归一化分母不可用（非有限或为 0），本次只给绝对差".to_string());
    }
    let mut band_counts = [0u32; 6];
    for key in keys {
        let left_row = left.get(key);
        let right_row = right.get(key);
        let (label, depth, identity_key) = right_row
            .or(left_row)
            .map(|row| (row.label.clone(), row.depth, row.identity_key.clone()))
            .unwrap_or_default();
        let baseline_value = left_row.map(|row| row.value);
        let candidate_value = right_row.map(|row| row.value);
        let mut node = DiffNode {
            match_key: key.clone(),
            label,
            depth,
            identity_key,
            baseline: baseline_value,
            candidate: candidate_value,
            difference: None,
            normalized_delta: None,
            band: DiffBand::Unmatched,
            confidence: DiffConfidence::Inconclusive,
            note: None,
        };
        match (baseline_value, candidate_value) {
            (Some(left_value), Some(right_value)) => {
                let value = DifferenceValue::new(left_value, right_value);
                if !value.is_usable() {
                    node.band = DiffBand::Unmatched;
                    node.confidence = DiffConfidence::Inconclusive;
                    node.note = Some("差值非有限，按 §12.2 不写入对比结果".to_string());
                } else {
                    node.difference = Some(value);
                    node.normalized_delta = factor.map(|scale| value.delta() * scale);
                    node.band = match value.direction() {
                        jpa_domain::profile::DifferenceDirection::Increased => DiffBand::Increased,
                        jpa_domain::profile::DifferenceDirection::Decreased => DiffBand::Decreased,
                        _ => DiffBand::Unchanged,
                    };
                    node.confidence = if weakened {
                        DiffConfidence::Limited
                    } else {
                        confidence_floor
                    };
                }
            }
            // 单边缺失：§9.8 基线为零 → Added / 候选为零 → Removed。
            // 「补零」在这里是合法的，因为缺失的一侧确实没有这个路径；
            // 但比例一律不算（除零），并且必须留下 note。
            (Some(left_value), None) => {
                node.band = DiffBand::Removed;
                node.confidence = DiffConfidence::Limited;
                node.note = Some(format!(
                    "候选侧不存在该路径（基线 {left_value}）：可能是代码消失，也可能是采样范围或符号解析变化"
                ));
            }
            (None, Some(right_value)) => {
                node.band = if right_value == 0.0 {
                    DiffBand::Unchanged
                } else {
                    DiffBand::Added
                };
                node.confidence = DiffConfidence::Limited;
                node.note = if node.band == DiffBand::Added {
                    Some(format!(
                        "基线侧不存在该路径，按 §9.8 只单独展示候选权重 {right_value}，不计算百分比增长"
                    ))
                } else {
                    Some("候选侧新增但权重为 0，不占用宽度".to_string())
                };
            }
            (None, None) => continue,
        }
        band_counts[band_index(node.band)] += 1;
        nodes.push(node);
    }

    // 稳定序：深度升序 → |Δ| 降序 → 匹配键升序
    nodes.sort_by(|a, b| {
        a.depth
            .cmp(&b.depth)
            .then_with(|| {
                b.delta()
                    .map_or(0.0, |value| value.abs())
                    .partial_cmp(&a.delta().map_or(0.0, |value| value.abs()))
                    .unwrap_or(core::cmp::Ordering::Equal)
            })
            .then_with(|| a.match_key.cmp(&b.match_key))
    });

    if !policy.is_identity_based() {
        notes.push(format!(
            "匹配策略 {} 仅凭符号文本配对，同名不同 ClassLoader 的方法可能被并成一个节点（§9.3）",
            policy.tag()
        ));
    }
    if band_counts[band_index(DiffBand::Unmatched)] > 0 {
        notes.push(format!(
            "{} 个节点未能配对，它们不是性能变化（§9.5 末句）",
            band_counts[band_index(DiffBand::Unmatched)]
        ));
    }
    let confidence = if nodes
        .iter()
        .any(|node| node.confidence == DiffConfidence::Inconclusive)
    {
        // 只要有一个节点“不足以给结论”，整张图就不能标为已有结论
        DiffConfidence::Inconclusive
    } else if weakened || !policy.is_identity_based() {
        DiffConfidence::Limited
    } else {
        DiffConfidence::Grounded
    };

    Ok(DiffOutcome {
        assessment,
        normalization,
        policy,
        metric,
        nodes,
        band_counts,
        caveat: metric.caveat(),
        confidence,
        notes,
    })
}

/// 用 domain 的四道闸做一次探针（不产出任何对外数字）。
struct ProfileComparisonProbe {
    assessment: ComparabilityAssessment,
    normalization: Option<Normalization>,
    metric: ProfileMetric,
}

impl ProfileComparisonProbe {
    fn new(
        assessment: ComparabilityAssessment,
        normalization: Option<Normalization>,
        metric: ProfileMetric,
    ) -> Self {
        Self {
            assessment,
            normalization,
            metric,
        }
    }

    /// 探针：一对显然合规的数字。返回 `Some(block)` 说明本次对比被 domain 拒绝。
    ///
    /// 标识符用 `nil()` 是有意的：这个门对象只为复用判定、永不落库，
    /// 而 `new()` 会给出随机 UUID，那会让「同一输入两次差分」得到不同的
    /// 内部状态，破坏确定性。
    fn probe(&self) -> Option<ComparisonBlock> {
        let mut comparison = jpa_domain::profile::ProfileComparison::new(
            ComparisonId::nil(),
            ProfileId::nil(),
            ProfileId::nil(),
            self.metric,
            self.assessment.clone(),
        );
        if let Some(normalization) = &self.normalization {
            comparison = comparison.with_normalization(normalization.clone());
        }
        comparison
            .with_difference(DifferenceValue::new(1.0, 2.0), None)
            .err()
    }
}

/// 指标的展示标签。
///
/// `domain::ProfileMetric` 只提供 `ALL` / `caveat()` / `is_time_metric()`，没有
/// 报告用的大写常量名。本层写一个纯展示映射与 `unit_tag`/`semantics_tag` 同做法：
/// 它不重新定义任何口径，十个指标与它们的注意事项仍然只能从 domain 读。
#[must_use]
pub const fn metric_tag(metric: ProfileMetric) -> &'static str {
    match metric {
        ProfileMetric::SampleCount => "SAMPLE_COUNT",
        ProfileMetric::SelfSampleCount => "SELF_SAMPLE_COUNT",
        ProfileMetric::TotalSampleCount => "TOTAL_SAMPLE_COUNT",
        ProfileMetric::SelfWeight => "SELF_WEIGHT",
        ProfileMetric::TotalWeight => "TOTAL_WEIGHT",
        ProfileMetric::SelfCpuTime => "SELF_CPU_TIME",
        ProfileMetric::TotalCpuTime => "TOTAL_CPU_TIME",
        ProfileMetric::SelfWallTime => "SELF_WALL_TIME",
        ProfileMetric::TotalWallTime => "TOTAL_WALL_TIME",
        ProfileMetric::InvocationCount => "INVOCATION_COUNT",
    }
}

/// 口径描述（用于比对两侧能不能差）。
fn describe_basis(basis: &WeightBasis) -> String {
    match basis {
        WeightBasis::Aggregated { unit, semantics } => {
            format!(
                "{}/{}",
                crate::flame::unit_tag(*unit),
                crate::flame::semantics_tag(*semantics)
            )
        }
        WeightBasis::DeclaredEstimate { basis, unit } => {
            format!("ESTIMATE/{basis}/{}", crate::flame::unit_tag(*unit))
        }
        WeightBasis::CountOnly => "COUNT_ONLY".to_string(),
    }
}

/// 一条匹配记录。
#[derive(Debug, Clone)]
struct Row {
    label: String,
    depth: u32,
    identity_key: String,
    value: f64,
}

/// 按策略把树摊成 `匹配键 → 行`。
///
/// 返回 `BTreeMap` 而不是 `Vec` 有两个具体理由：一是调用方需要按键查找（两侧
/// 配对），二是 §9.4 的 `ExactMethod` 本身就是“跨路径合并”——同一身份在不同
/// 路径下出现多次时必须把值相加，否则差分会把同一个方法读成两个节点。
/// 相加在这里是安全的：两侧都已经过 [`WeightBasis`] 一致性检查，且值来自
/// 同一棵树的同一口径字段。
fn collect(
    tree: &FlameTree,
    metric: ProfileMetric,
    policy: &MatchPolicy,
    basis: &WeightBasis,
) -> Result<BTreeMap<String, Row>, DiffRejection> {
    let mut rows: BTreeMap<String, Row> = BTreeMap::new();
    for node in &tree.nodes {
        if node.node_id == tree.root {
            continue;
        }
        let Some(value) = metric_value(node, metric, basis) else {
            continue;
        };
        let key = match_key(tree, node, policy);
        match rows.get_mut(&key) {
            Some(entry) => {
                entry.value += value;
                // 深度取最浅的那个：差分行要能被画回主布局，浅节点总存在
                entry.depth = entry.depth.min(node.depth);
            }
            None => {
                rows.insert(
                    key,
                    Row {
                        label: node.display_name.clone(),
                        depth: node.depth,
                        identity_key: node.identity.key(),
                        value,
                    },
                );
            }
        }
    }
    Ok(rows)
}

/// 指标取值（§9.2 `DifferentialProfile` 的两类口径）。
fn metric_value(node: &FlameNode, metric: ProfileMetric, basis: &WeightBasis) -> Option<f64> {
    let value = match metric {
        ProfileMetric::SampleCount | ProfileMetric::TotalSampleCount => {
            f64::from(u32::try_from(node.total_samples).unwrap_or(u32::MAX))
        }
        ProfileMetric::SelfSampleCount => {
            f64::from(u32::try_from(node.self_samples).unwrap_or(u32::MAX))
        }
        ProfileMetric::TotalWeight | ProfileMetric::TotalCpuTime | ProfileMetric::TotalWallTime => {
            if basis.has_width() {
                node.total_weight
            } else {
                return None;
            }
        }
        ProfileMetric::SelfWeight | ProfileMetric::SelfCpuTime | ProfileMetric::SelfWallTime => {
            if basis.has_width() {
                node.self_weight
            } else {
                return None;
            }
        }
        // §9.4 表格里唯一需要独立计数证据的指标：火焰图不承载它，明确拒绝
        ProfileMetric::InvocationCount => return None,
    };
    value.is_finite().then_some(value)
}

/// 匹配键。
fn match_key(tree: &FlameTree, node: &FlameNode, policy: &MatchPolicy) -> String {
    match policy {
        MatchPolicy::ExactMethod => format!("M:{}", node.identity.key()),
        MatchPolicy::ExactStack => format!("S:{}", path_key(tree, node, false)),
        MatchPolicy::NormalizedStack => format!("N:{}", path_key(tree, node, true)),
        MatchPolicy::SymbolText { normalization } => {
            let label = if normalization.is_empty() {
                node.display_name.clone()
            } else {
                // 只做确定性的字符替换，不引入正则依赖
                let mut label = node.display_name.clone();
                for pair in normalization.split(',') {
                    if let Some((from, to)) = pair.split_once('=') {
                        label = label.replace(from, to);
                    }
                }
                label
            };
            format!("T:{label}")
        }
    }
}

/// 路径身份键（§9.3「调用路径匹配应依据完整调用路径身份」）。
fn path_key(tree: &FlameTree, node: &FlameNode, collapse_repeats: bool) -> String {
    let mut chain: Vec<&FlameNode> = Vec::new();
    let mut cursor = Some(node);
    while let Some(current) = cursor {
        if current.node_id == tree.root {
            break;
        }
        chain.push(current);
        cursor = current.parent.map(|id| &tree.nodes[id]);
    }
    chain.reverse();
    let mut parts: Vec<String> = Vec::new();
    for entry in chain {
        let key = match &entry.identity {
            FrameIdentity::Unknown { token } => format!("?{token}"),
            other => other.key(),
        };
        if collapse_repeats && parts.last().is_some_and(|last| *last == key) {
            continue;
        }
        parts.push(key);
    }
    parts.join(";")
}

trait MetricSupport {
    /// 该指标是否需要宽度口径。
    fn uses_weight(&self) -> bool;
}

impl MetricSupport for ProfileMetric {
    fn uses_weight(&self) -> bool {
        matches!(
            self,
            ProfileMetric::TotalWeight
                | ProfileMetric::SelfWeight
                | ProfileMetric::TotalCpuTime
                | ProfileMetric::SelfCpuTime
                | ProfileMetric::TotalWallTime
                | ProfileMetric::SelfWallTime
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flame::{FlameGraphDataset, FlameTreeBuilder, RootMode};
    use jpa_domain::ids::{RecordingId, StackId};
    use jpa_domain::profile::{
        ComparabilityVerdict, ComparisonDimension, Frame, FrameType, JavaFrameIdentity,
        ProfileType, SampleWeight, Stack, SymbolizationStatus, WeightSemantics, WeightUnit,
    };

    fn java(class: &str, method: &str) -> Frame {
        let mut frame = Frame::new(format!("{class}.{method}"), 0, FrameType::MethodFrame);
        frame.java_identity = Some(JavaFrameIdentity {
            class_identity: Some(class.to_string()),
            class_loader_identity: None,
            class_name: Some(class.to_string()),
            method_name: Some(method.to_string()),
            method_descriptor: Some("()V".to_string()),
            class_version: None,
            code_location: None,
            symbolization: SymbolizationStatus::Resolved,
        });
        frame
    }

    fn dataset(names: &[&[&str]], weights: &[f64]) -> FlameGraphDataset {
        let recording = RecordingId::new();
        let basis = WeightBasis::Aggregated {
            unit: WeightUnit::Nanosecond,
            semantics: WeightSemantics::CpuTimeEstimate,
        };
        let mut builder = FlameTreeBuilder::new(
            recording,
            ProfileType::CpuSampling,
            basis,
            WeightUnit::Nanosecond,
            WeightSemantics::CpuTimeEstimate,
        );
        for (path, weight) in names.iter().zip(weights) {
            let mut stack = Stack::new(StackId::new(), recording, path.len() as u32);
            for (index, class) in path.iter().enumerate() {
                let mut frame = java(class, "run");
                frame.frame_index = index as u32;
                stack.push_frame(frame);
            }
            builder
                .absorb_stack(
                    &stack,
                    Some(&SampleWeight::raw(
                        *weight,
                        WeightUnit::Nanosecond,
                        WeightSemantics::CpuTimeEstimate,
                    )),
                )
                .expect("同口径不该被拒");
        }
        let mut out = FlameGraphDataset::from_builder(builder, "ds");
        out.quality = Default::default();
        out
    }

    fn comparable() -> ComparabilityAssessment {
        ComparabilityAssessment::verified_comparable()
    }

    #[test]
    fn not_comparable_refuses_the_whole_tree_before_any_number() {
        let baseline = dataset(&[&["a", "b"]], &[10.0]);
        let candidate = dataset(&[&["a", "b"]], &[20.0]);
        let mut assessment =
            ComparabilityAssessment::from_differences(&[ComparisonDimension::ProfileType]);
        assessment.verdict = ComparabilityVerdict::NotComparable;
        let refused = compare(
            assessment,
            None,
            &baseline,
            &candidate,
            ProfileMetric::TotalWeight,
            MatchPolicy::ExactStack,
        );
        let Err(DiffRejection::Blocked(block)) = refused else {
            panic!("NOT_COMPARABLE 必须整棵拒绝，实测 {refused:?}");
        };
        assert!(block.explanation().contains("不可比") || !block.explanation().is_empty());
    }

    #[test]
    fn normalization_required_without_a_declared_denominator_is_blocked() {
        let baseline = dataset(&[&["a", "b"]], &[10.0]);
        let candidate = dataset(&[&["a", "b"]], &[20.0]);
        let assessment =
            ComparabilityAssessment::from_differences(&[ComparisonDimension::SamplingWindow]);
        assert_eq!(
            assessment.verdict,
            ComparabilityVerdict::NormalizationRequired,
            "该轴的下限就是需要归一化"
        );
        let refused = compare(
            assessment.clone(),
            None,
            &baseline,
            &candidate,
            ProfileMetric::TotalWeight,
            MatchPolicy::ExactStack,
        );
        assert!(
            matches!(
                refused,
                Err(DiffRejection::Blocked(
                    ComparisonBlock::NormalizationMissing
                ))
            ),
            "没声明分母就不许出差分数，实测 {refused:?}"
        );
        let allowed = compare(
            assessment,
            Some(Normalization::declared(
                jpa_domain::profile::NormalizationStrategy::SamplingDuration,
                10.0,
                "录制时长（秒）",
            )),
            &baseline,
            &candidate,
            ProfileMetric::TotalWeight,
            MatchPolicy::ExactStack,
        )
        .expect("声明了分母就该出图");
        assert!(allowed
            .nodes
            .iter()
            .all(|node| node.normalized_delta.is_some()));
    }

    #[test]
    fn added_and_removed_come_from_path_presence_not_from_zero() {
        let baseline = dataset(&[&["a", "b"]], &[10.0]);
        let candidate = dataset(&[&["a", "c"]], &[10.0]);
        let outcome = compare(
            comparable(),
            None,
            &baseline,
            &candidate,
            ProfileMetric::TotalWeight,
            MatchPolicy::ExactStack,
        )
        .expect("同口径可比");
        let added = outcome
            .nodes
            .iter()
            .find(|node| node.band == DiffBand::Added)
            .expect("c 是新增");
        assert_eq!(added.baseline, None, "§9.8：不补零，缺失就是缺失");
        assert_eq!(added.growth_ratio(), None, "基线为零不得算百分比");
        assert!(added
            .note
            .as_deref()
            .is_some_and(|note| note.contains("百分比")));
        assert!(outcome
            .nodes
            .iter()
            .any(|node| node.band == DiffBand::Removed));
        assert_eq!(outcome.count_of(DiffBand::Unmatched), 0);
    }

    #[test]
    fn increased_and_decreased_use_the_domain_direction() {
        // §9.4：方法级匹配把同一身份在不同调用路径下的权重相加，因此两侧都让
        // `a` 出现在两个不同的父节点下——树里是两个节点，差分行必须是一行。
        let baseline = dataset(&[&["x", "a", "b"], &["y", "a", "b"]], &[6.0, 4.0]);
        let candidate = dataset(&[&["x", "a", "b"], &["y", "a", "c"]], &[4.0, 3.0]);
        let outcome = compare(
            comparable(),
            None,
            &baseline,
            &candidate,
            ProfileMetric::TotalWeight,
            MatchPolicy::ExactMethod,
        )
        .expect("同口径可比");
        // a：基线 6+4=10 → 候选 4+3=7，仍然下降
        let a = outcome
            .nodes
            .iter()
            .find(|node| node.label == "a#run()V")
            .expect("有 a");
        assert_eq!(a.band, DiffBand::Decreased);
        assert_eq!(a.baseline, Some(10.0), "§9.4：方法级匹配跨路径相加");
        assert_eq!(a.candidate, Some(7.0), "§9.4：方法级匹配跨路径相加");
        // 方向判据来自 domain 的 `DifferenceDirection`：两侧互换即得 Increased
        let flipped = compare(
            comparable(),
            None,
            &candidate,
            &baseline,
            ProfileMetric::TotalWeight,
            MatchPolicy::ExactMethod,
        )
        .expect("同口径可比");
        let flipped_a = flipped
            .nodes
            .iter()
            .find(|node| node.label == "a#run()V")
            .expect("有 a");
        assert_eq!(flipped_a.band, DiffBand::Increased);
        assert_eq!(flipped_a.candidate, Some(10.0));
        // ExactStack 不做跨路径相加：同一个 `a` 会出两行
        let by_stack = compare(
            comparable(),
            None,
            &baseline,
            &candidate,
            ProfileMetric::TotalWeight,
            MatchPolicy::ExactStack,
        )
        .expect("同口径可比");
        assert_eq!(
            by_stack
                .nodes
                .iter()
                .filter(|node| node.label == "a#run()V")
                .count(),
            2,
            "§9.4：栈级匹配保留路径，不同路径各自成行"
        );
    }

    #[test]
    fn symbol_text_policy_is_marked_as_weaker_matching() {
        let baseline = dataset(&[&["a", "b"]], &[10.0]);
        let candidate = dataset(&[&["a", "b"]], &[10.0]);
        let outcome = compare(
            comparable(),
            None,
            &baseline,
            &candidate,
            ProfileMetric::TotalWeight,
            MatchPolicy::SymbolText {
                normalization: String::new(),
            },
        )
        .expect("同口径可比");
        assert_eq!(outcome.confidence, DiffConfidence::Limited);
        assert!(
            outcome
                .notes
                .iter()
                .any(|note| note.contains("ClassLoader")),
            "§9.3 的风险必须写进披露"
        );
    }

    #[test]
    fn incompatible_weight_basis_is_refused() {
        let baseline = dataset(&[&["a"]], &[10.0]);
        let mut candidate = dataset(&[&["a"]], &[10.0]);
        candidate.basis = WeightBasis::Aggregated {
            unit: WeightUnit::Millisecond,
            semantics: WeightSemantics::CpuTimeEstimate,
        };
        let refused = compare(
            comparable(),
            None,
            &baseline,
            &candidate,
            ProfileMetric::TotalWeight,
            MatchPolicy::ExactStack,
        );
        assert!(
            matches!(refused, Err(DiffRejection::IncompatibleWeightBasis { .. })),
            "ns 与 ms 的差值是个没有意义的数字，实测 {refused:?}"
        );
    }

    #[test]
    fn invocation_count_has_no_values_in_a_flame_graph() {
        let baseline = dataset(&[&["a"]], &[10.0]);
        let candidate = dataset(&[&["a"]], &[10.0]);
        let refused = compare(
            comparable(),
            None,
            &baseline,
            &candidate,
            ProfileMetric::InvocationCount,
            MatchPolicy::ExactStack,
        );
        assert!(
            matches!(refused, Err(DiffRejection::MetricHasNoValues(_))),
            "§9.4：调用次数需要独立计数证据，火焰图不得冒充"
        );
    }

    #[test]
    fn diff_is_byte_identical_for_the_same_input() {
        let baseline = dataset(&[&["a", "b"], &["a", "c"], &["d"]], &[5.0, 3.0, 2.0]);
        let candidate = dataset(&[&["a", "b"], &["a", "e"]], &[4.0, 6.0]);
        let first = compare(
            comparable(),
            None,
            &baseline,
            &candidate,
            ProfileMetric::TotalWeight,
            MatchPolicy::ExactStack,
        )
        .expect("可差");
        let second = compare(
            comparable(),
            None,
            &baseline,
            &candidate,
            ProfileMetric::TotalWeight,
            MatchPolicy::ExactStack,
        )
        .expect("可差");
        assert_eq!(first.nodes, second.nodes);
        assert_eq!(first.band_counts, second.band_counts);
        assert_eq!(first.notes, second.notes);
    }

    #[test]
    fn unmatched_nodes_are_never_colored() {
        assert!(DiffBand::Unmatched.band_tag().is_none());
        assert_eq!(
            DiffBand::ALL
                .iter()
                .filter(|band| band.band_tag().is_some())
                .count(),
            DIFF_BANDS.len(),
            "六态里恰好五态有着色档"
        );
        assert_eq!(MatchPolicy::ALL.len(), MatchPolicy::SPEC_LEN);
        assert_eq!(DiffBand::ALL.len(), DiffBand::SPEC_LEN);
    }

    #[test]
    fn root_mode_still_produces_a_diffable_path_key() {
        // 线程根会把路径多垫一层容器节点：ExactStack 差分两侧必须用同一形态，
        // 否则所有节点都会变成 Added/Removed，那是口径不一致而不是性能变化。
        let recording = RecordingId::new();
        let basis = WeightBasis::Aggregated {
            unit: WeightUnit::Count,
            semantics: WeightSemantics::SampleCount,
        };
        let mut builder = FlameTreeBuilder::new(
            recording,
            ProfileType::CpuSampling,
            basis.clone(),
            WeightUnit::Count,
            WeightSemantics::SampleCount,
        )
        .root_mode(RootMode::ProfileRoot);
        let mut stack = Stack::new(StackId::new(), recording, 2);
        stack.push_frame(java("a", "run"));
        stack.push_frame(java("b", "run"));
        builder
            .absorb_stack(
                &stack,
                Some(&SampleWeight::raw(
                    3.0,
                    WeightUnit::Count,
                    WeightSemantics::SampleCount,
                )),
            )
            .expect("同口径不该被拒");
        let dataset_a = FlameGraphDataset::from_builder(builder, "ds-a");
        let tree = dataset_a.tree.clone();
        let leaf = tree
            .nodes
            .iter()
            .find(|node| node.display_name == "b#run()V")
            .expect("有叶子");
        let exact = match_key(&tree, leaf, &MatchPolicy::ExactStack);
        let normalized = match_key(&tree, leaf, &MatchPolicy::NormalizedStack);
        assert!(exact.contains(';'), "路径键必须含父链");
        assert_eq!(exact.replace('S', "N"), normalized);
    }
}
