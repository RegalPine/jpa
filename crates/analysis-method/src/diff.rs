//! 方法级差分（WP-P4-012，JPA-02-003 §12、JPA-04-008 §10）。
//!
//! # 第一步是可比性判定，不是相减
//!
//! 计划对本节的原话是「三类差分，**第一步即可比性判定**，`NOT_COMPARABLE` 时
//! 只出结论不出数字」。本模块把这句话做成了类型上绕不过去的样子：
//!
//! 1. [`Differ::compare`] 的返回值 [`ComparabilityAssessment`] 由
//!    [`ProfileBaseline`] 逐轴对摊 + [`DiffKind`] 自身必然带来的轴合成，
//!    没有任何「先算完再补个判定」的入口；
//! 2. 汇总差异只能经 domain 的 [`ProfileComparison::with_difference`] 写入，
//!    那道四联闸（轴与结论矛盾 / 不可比 / 分母未声明 / 用不含负载量的分母掩盖
//!    负载差）不在本层复写一份，否则就有两套判据；
//! 3. [`MethodDiff::rows`] 在 `NOT_COMPARABLE` 下**恒空**——逐身份的明细也是数字，
//!    「不出图但把表留着」正是 §12.3 要禁止的泄漏形态。
//!
//! # 三类入口各自必然带来的差异轴
//!
//! | 入口 | 必然轴 | 定档 | 理由 |
//! |---|---|---|---|
//! | [`DiffKind::Version`] | `ApplicationVersion` | `COMPARABLE_WITH_WARNING` | 看版本影响正是差分的目的，判不可比等于禁掉 §12.2 |
//! | [`DiffKind::TimeWindow`] | `SamplingWindow` | `NORMALIZATION_REQUIRED` | 两侧窗口长度不同，原始 count/weight 不可直接比（§13.4） |
//! | [`DiffKind::Baseline`] | 无 | 由两份基线证据决定 | §12.1 的基线对比 |
//!
//! # 缺失不等于零（§8.5）
//!
//! 一个身份在某侧的图里不存在，只有当那侧的图是**穷尽**的时候才真的是 0。
//! 因此 [`Differ`] 带两个穷尽性开关；关掉之后该侧的缺失一律记为
//! [`NodeState::Absent`] 且**不产生差值**，而不是悄悄补个零。

use jpa_domain::ids::ComparisonId;
use jpa_domain::kernel::Confidence;
use jpa_domain::profile::{
    ComparabilityAssessment, ComparabilityVerdict, ComparisonBlock, ComparisonDimension,
    DifferenceDirection, DifferenceValue, Normalization, NormalizationStrategy, ProfileBaseline,
    ProfileComparison, ProfileMetric, ProfileType, WeightSemantics, WeightUnit,
};

use crate::callgraph::{CallGraph, GraphNode, NodeKey, WeightSum};

/// 三类差分入口（计划 Stage 4.3 点名的三种）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DiffKind {
    /// 版本差分
    Version,
    /// 时间窗差分
    TimeWindow,
    /// 基线差分
    Baseline,
}

impl DiffKind {
    /// 计划点名的三类。
    pub const SPEC_LEN: usize = 3;

    /// 全部取值。
    pub const ALL: [DiffKind; 3] = [DiffKind::Version, DiffKind::TimeWindow, DiffKind::Baseline];

    /// 报告用标签。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            DiffKind::Version => "版本差分",
            DiffKind::TimeWindow => "时间窗差分",
            DiffKind::Baseline => "基线差分",
        }
    }

    /// 该入口**必然**引入的差异轴（不等两侧证据就已经成立的差异）。
    pub const fn implied_axes(self) -> &'static [ComparisonDimension] {
        match self {
            DiffKind::Version => &[ComparisonDimension::ApplicationVersion],
            DiffKind::TimeWindow => &[ComparisonDimension::SamplingWindow],
            DiffKind::Baseline => &[],
        }
    }
}

/// 身份在两侧的出现情况（§12.2 要求「新增/消失」可表达）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NodeState {
    /// 两侧都有
    PresentOnBoth,
    /// 只在候选侧出现 ⇒ 新增
    Added,
    /// 只在基线侧出现 ⇒ 消失
    Removed,
    /// 该侧的值拿不到（图不穷尽，或节点在图里但本指标无证据）⇒ 不得换算成零
    Absent,
}

/// 一个身份在某一侧的取证情况。
///
/// 「在图里」与「有这个指标的值」是两件事：非叶节点在图里存在，但它的 Self
/// 权重可能从未落到值（也可能这栈压根没带权重）。把两者混成一个 `Option` 就
/// 无法区分「消失了」和「没测到」，而 §8.5 只允许前一种补零。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Side {
    /// 该侧的图里是否有这个身份
    pub present: bool,
    /// 该指标在该侧的取值（`None` = 无证据）
    pub value: Option<f64>,
}

impl Side {
    /// 由「是否存在 + 取值」构造。
    #[must_use]
    pub const fn new(present: bool, value: Option<f64>) -> Self {
        Self { present, value }
    }

    /// 该侧完全没这个身份。
    #[must_use]
    pub const fn missing() -> Self {
        Self {
            present: false,
            value: None,
        }
    }
}

impl NodeState {
    /// 全部取值。
    pub const ALL: [NodeState; 4] = [
        NodeState::PresentOnBoth,
        NodeState::Added,
        NodeState::Removed,
        NodeState::Absent,
    ];

    /// 报告用标签。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            NodeState::PresentOnBoth => "双方存在",
            NodeState::Added => "新增",
            NodeState::Removed => "消失",
            NodeState::Absent => "无值（未知）",
        }
    }
}

/// 差分两侧各自的归一化分母（§12.4）。
///
/// domain 的 [`Normalization`] 只带**一个**分母，那是对比整体的声明位；本层必须
/// 知道两侧各是多少，否则「按请求数归一化」根本无从算起。两者不冲突：
/// [`Denominators::into_normalization`] 把声明位填上（用基线侧的值 + 写明两侧的
/// source），两侧的数值本身留在本对象里供 [`Denominators::normalized`] 使用。
#[derive(Debug, Clone, PartialEq)]
pub struct Denominators {
    /// 归一化策略
    pub strategy: NormalizationStrategy,
    /// 基线侧分母
    pub baseline: f64,
    /// 候选侧分母
    pub candidate: f64,
    /// 分母来源（§12.4「明确的分母及其来源」）
    pub source: String,
}

impl Denominators {
    /// 声明一对分母。
    #[must_use]
    pub fn new(
        strategy: NormalizationStrategy,
        baseline: f64,
        candidate: f64,
        source: impl Into<String>,
    ) -> Self {
        Self {
            strategy,
            baseline,
            candidate,
            source: source.into(),
        }
    }

    /// 两侧分母是否都是可用值（有限且为正）。
    #[must_use]
    pub fn is_usable(&self) -> bool {
        [self.baseline, self.candidate]
            .iter()
            .all(|value| value.is_finite() && *value > 0.0)
            && !self.source.trim().is_empty()
    }

    /// 填上 domain 的声明位。
    ///
    /// `Normalization` 只能带一个数，这里给基线侧，并把两侧值一起写进来源文本——
    /// 报告要能看出这个声明背后到底是什么，而不是一个孤零零的分母。
    #[must_use]
    pub fn into_normalization(&self) -> Normalization {
        Normalization::declared(
            self.strategy,
            self.baseline,
            format!(
                "{}（基线 {}/{}, 候选 {}/{}）",
                self.source,
                self.baseline,
                self.strategy.denominator_label(),
                self.candidate,
                self.strategy.denominator_label()
            ),
        )
    }

    /// 把一对原始值按各自分母缩放。分母不可用时返回 `None`，不返回原值。
    #[must_use]
    pub fn normalized(&self, baseline: f64, candidate: f64) -> Option<DifferenceValue> {
        if !self.is_usable() {
            return None;
        }
        let left = baseline / self.baseline;
        let right = candidate / self.candidate;
        (left.is_finite() && right.is_finite()).then(|| DifferenceValue::new(left, right))
    }
}

/// 差分中的一个身份。
#[derive(Debug, Clone, PartialEq)]
pub struct DiffRow {
    /// 身份键
    pub key: NodeKey,
    /// 基线侧取值（`None` = 该侧不存在或该指标不可用）
    pub baseline: Option<f64>,
    /// 候选侧取值
    pub candidate: Option<f64>,
    /// 出现情况
    pub state: NodeState,
    /// 原始差值（存在性未知时为 `None`）
    pub value: Option<DifferenceValue>,
    /// 归一化后的差值（未声明分母时为 `None`）
    pub normalized: Option<DifferenceValue>,
    /// 方向（与 [`Self::value`] 同源，缺失即未知）
    pub direction: Option<DifferenceDirection>,
    /// 本行的可信度（由调用方给出，本层不发明置信度算法）
    pub confidence: Option<Confidence>,
}

impl DiffRow {
    /// 相对倍数是否可用（基线为零时不可用，只能给方向）。
    #[must_use]
    pub fn ratio(&self) -> Option<f64> {
        self.value.as_ref().and_then(DifferenceValue::ratio)
    }

    /// 是否为「从无到有」——火焰图差分要单独着色的一种。
    #[must_use]
    pub fn emerged_from_zero(&self) -> bool {
        self.value.is_some_and(|value| {
            value.baseline_is_zero() && value.candidate != 0.0 && value.baseline == 0.0
        })
    }
}

/// 一次方法级差分的产物。
#[derive(Debug, Clone, PartialEq)]
pub struct MethodDiff {
    kind: DiffKind,
    metric: ProfileMetric,
    assessment: ComparabilityAssessment,
    normalization: Option<Normalization>,
    comparison: Option<ProfileComparison>,
    block: Option<ComparisonBlock>,
    rows: Vec<DiffRow>,
}

impl MethodDiff {
    /// 差分入口。
    #[must_use]
    pub const fn kind(&self) -> DiffKind {
        self.kind
    }

    /// 对比指标。
    #[must_use]
    pub const fn metric(&self) -> ProfileMetric {
        self.metric
    }

    /// 可比性判定（含差异轴清单）。
    #[must_use]
    pub const fn assessment(&self) -> &ComparabilityAssessment {
        &self.assessment
    }

    /// 四态结论。
    #[must_use]
    pub const fn verdict(&self) -> ComparabilityVerdict {
        self.assessment.verdict
    }

    /// 已声明的归一化（若有）。
    #[must_use]
    pub const fn normalization(&self) -> Option<&Normalization> {
        self.normalization.as_ref()
    }

    /// 汇总对比对象（`NOT_COMPARABLE` 或合计口径不可加时为 `None`）。
    #[must_use]
    pub const fn comparison(&self) -> Option<&ProfileComparison> {
        self.comparison.as_ref()
    }

    /// 拒绝出数字的理由（若有），逐字取 domain 的话术。
    #[must_use]
    pub fn block_reason(&self) -> Option<String> {
        self.block.map(|block| block.explanation())
    }

    /// 是否允许把任何数字交给报告。
    ///
    /// 两道都要过：判定本身可出数（`NOT_COMPARABLE` 不行）**且**汇总写入没被
    /// domain 拒（分母未声明、拿不含负载量的分母掩盖负载差也不行）。后者尤其
    /// 要紧：逐身份明细同样是未归一化的原始数，只拦住汇总不拦明细等于没拦。
    #[must_use]
    pub fn may_publish_numbers(&self) -> bool {
        self.assessment.allows_numbers() && self.block.is_none()
    }

    /// 逐身份明细。**不可比时恒空**——明细也是数字。
    #[must_use]
    pub fn rows(&self) -> &[DiffRow] {
        if self.may_publish_numbers() {
            &self.rows
        } else {
            &[]
        }
    }

    /// 报告必须引用的口径文案（domain `caveat()` 原文，不让上层重写）。
    #[must_use]
    pub const fn caveat(&self) -> &'static str {
        self.metric.caveat()
    }

    /// 不可比时给报告的结论。
    #[must_use]
    pub fn conclusion(&self) -> String {
        self.assessment.explain()
    }

    /// 新增身份（按排序键升序）。
    #[must_use]
    pub fn added(&self) -> Vec<&NodeKey> {
        self.visible_rows(|row| row.state == NodeState::Added)
    }

    /// 消失身份。
    #[must_use]
    pub fn removed(&self) -> Vec<&NodeKey> {
        self.visible_rows(|row| row.state == NodeState::Removed)
    }

    fn visible_rows(&self, predicate: impl Fn(&DiffRow) -> bool) -> Vec<&NodeKey> {
        self.rows()
            .iter()
            .filter(|row| predicate(row))
            .map(|row| &row.key)
            .collect()
    }
}

/// 差分构造器：先判定，再取数。
#[derive(Debug, Clone)]
pub struct Differ {
    kind: DiffKind,
    metric: ProfileMetric,
    baseline_id: jpa_domain::ids::ProfileId,
    candidate_id: jpa_domain::ids::ProfileId,
    assessment: ComparabilityAssessment,
    normalization: Option<Denominators>,
    confidence: Option<Confidence>,
    baseline_exhaustive: bool,
    candidate_exhaustive: bool,
}

impl Differ {
    /// 由两份基线证据建立差分。判定在这里完成，之后没有改判定的口子。
    ///
    /// 合成规则：
    ///
    /// - 两侧都声明且不等 → 进 `differing`（[`ProfileBaseline::differing_axes`]）；
    /// - 入口自身必然带来的轴 → 一并进 `differing`（[`DiffKind::implied_axes`]）；
    /// - 两侧运行时不同 → 记 `JvmParameters`（参数表住 `RuntimeConfiguration`，
    ///   本对象看不出具体参数，只能整轴记差）；
    /// - **只有一侧声明**的轴进 `notes` 而不是 `differing`：拿不到 JDK 版本不等于
    ///   版本不同（[`ProfileBaseline::undetermined_axes`]）；
    /// - 任一侧 `ProfileType` 为 `Unknown` → 该轴按「未知」处理并进 notes，同时
    ///   推严到 `NORMALIZATION_REQUIRED`。它是决定「在测什么」的第一轴，一侧说不清
    ///   就不能声称可比，但也不能声称「两侧类型不同」。
    #[must_use]
    pub fn compare(
        kind: DiffKind,
        baseline: &ProfileBaseline,
        candidate: &ProfileBaseline,
        metric: ProfileMetric,
    ) -> Self {
        let mut assessment = {
            let mut axes = baseline.differing_axes(candidate);
            for axis in kind.implied_axes() {
                if !axes.contains(axis) {
                    axes.push(*axis);
                }
            }
            if baseline.runtime_differs(candidate) {
                axes.push(ComparisonDimension::JvmParameters);
            }
            axes.sort_unstable();
            axes.dedup();
            ComparabilityAssessment::from_differences(&axes)
        };
        if baseline.profile_type == ProfileType::Unknown
            || candidate.profile_type == ProfileType::Unknown
        {
            // 「一侧说不清在测什么」不能只在原结论上删轴：结论是由轴集合机械定档的，
            // 删了轴就得重算，否则 `ProfileType` 的 NOT_COMPARABLE 会被留成结论。
            let axes: Vec<ComparisonDimension> = assessment
                .differing
                .iter()
                .copied()
                .filter(|axis| {
                    *axis != ComparisonDimension::ProfileType
                        && *axis != ComparisonDimension::Collector
                })
                .collect();
            let notes = std::mem::take(&mut assessment.notes);
            assessment = ComparabilityAssessment::from_differences(&axes);
            assessment.notes = notes;
            assessment
                .notes
                .push("至少一侧未声明 Profile Type，无法确认量的是同一个对象".to_string());
            assessment.escalate(ComparabilityVerdict::NormalizationRequired);
        }
        for axis in baseline.undetermined_axes(candidate) {
            if !assessment.differing.contains(&axis) {
                assessment
                    .notes
                    .push(format!("{}：仅一侧声明，无法判定是否差异", axis.label()));
            }
        }
        Self {
            kind,
            metric,
            baseline_id: baseline.profile_id,
            candidate_id: candidate.profile_id,
            assessment,
            normalization: None,
            confidence: None,
            baseline_exhaustive: true,
            candidate_exhaustive: true,
        }
    }

    /// 判定结果（只读）。
    #[must_use]
    pub const fn assessment(&self) -> &ComparabilityAssessment {
        &self.assessment
    }

    /// 声明两侧分母（§12.4 要求归一化必须有分母及其来源）。
    #[must_use]
    pub fn with_denominators(mut self, denominators: Denominators) -> Self {
        self.normalization = Some(denominators);
        self
    }

    /// 整体可信度（由调用方给出，本层不发明算法）。
    #[must_use]
    pub const fn with_confidence(mut self, confidence: Confidence) -> Self {
        self.confidence = Some(confidence);
        self
    }

    /// 声明某一侧的图不穷尽（例如上游按 `max_keys` 溢写降级过）。
    ///
    /// 这是唯一能让「缺失」不当成 0 的开关，调用方降级时必须打开，否则
    /// 「被丢掉的身份」会在差分里报成「消失了」。
    #[must_use]
    pub fn with_exhaustive(mut self, baseline: bool, candidate: bool) -> Self {
        self.baseline_exhaustive = baseline;
        self.candidate_exhaustive = candidate;
        // 声明本身必须留痕：报告里若只看到「某身份消失了」，看不出这是优化还是丢数据
        for (name, exhaustive) in [("基线", baseline), ("候选", candidate)] {
            if !exhaustive {
                self.assessment.notes.push(format!(
                    "{name}侧聚合不穷尽：该侧缺失按未知处理，不得报成消失或新增"
                ));
            }
        }
        self
    }

    /// 把判定往更严推（采集器口径冲突、质量摘要报警等）。只能变严。
    pub fn escalate(&mut self, verdict: ComparabilityVerdict) {
        self.assessment.escalate(verdict);
    }

    /// 对两份聚合调用图做差分（§8.4 的身份视图）。
    #[must_use]
    pub fn diff_graphs(self, baseline: &CallGraph, candidate: &CallGraph) -> MethodDiff {
        let mut this = self;
        if let Some(note) = weight_conflict(baseline, candidate) {
            this.escalate(ComparabilityVerdict::NotComparable);
            this.assessment.notes.push(note);
        }
        let mut keys: Vec<NodeKey> = baseline.keys().into_iter().cloned().collect();
        for key in candidate.keys() {
            if !keys.contains(key) {
                keys.push(key.clone());
            }
        }
        keys.sort_by_key(NodeKey::sort_text);
        let rows: Vec<DiffRow> = keys
            .iter()
            .filter_map(|key| {
                this.build_row(
                    key.clone(),
                    Side::new(
                        baseline.node(key).is_some(),
                        baseline
                            .node(key)
                            .and_then(|node| node_value(node, this.metric)),
                    ),
                    Side::new(
                        candidate.node(key).is_some(),
                        candidate
                            .node(key)
                            .and_then(|node| node_value(node, this.metric)),
                    ),
                )
            })
            .collect();
        this.finish(rows, Some(baseline), Some(candidate))
    }

    /// 对任意「身份 → 两侧取值」的表做差分（供时间窗/版本轴复用同一套判定）。
    ///
    /// 本入口只产逐身份明细，不产汇总对比——汇总值必须由真实的图或表给出，
    /// 凭空算一个就是把口径写丢。
    ///
    /// `None` 在该入口下等于「该侧没这个身份」——调用方递来的就是纯值表，没有存
    /// 在性信息，因此按穷尽性开关决定是否补零（与 [`Differ::diff_graphs`] 的区别正在这里）。
    #[must_use]
    pub fn diff_values(self, pairs: &[(NodeKey, Option<f64>, Option<f64>)]) -> MethodDiff {
        let this = self;
        let mut rows: Vec<DiffRow> = pairs
            .iter()
            .filter_map(|(key, left, right)| {
                this.build_row(
                    key.clone(),
                    Side::new(left.is_some(), *left),
                    Side::new(right.is_some(), *right),
                )
            })
            .collect();
        rows.sort_by_key(|row| row.key.sort_text());
        rows.dedup_by(|left, right| left.key == right.key);
        this.finish(rows, None, None)
    }

    /// 合成一行。两侧都拿不到值时返回 `None`——凭空造一行「双方均无」就是把未知写成一个结论。
    fn build_row(&self, key: NodeKey, baseline: Side, candidate: Side) -> Option<DiffRow> {
        let (state, value) = match (baseline.value, candidate.value) {
            (Some(left), Some(right)) => (
                NodeState::PresentOnBoth,
                Some(DifferenceValue::new(left, right)),
            ),
            (Some(left), None) => match (candidate.present, self.candidate_exhaustive) {
                // 候选侧确实没有这个身份（图穷尽）⇒ 真的是消失了
                (false, true) => (NodeState::Removed, Some(DifferenceValue::new(left, 0.0))),
                // 身份在但无值，或该侧不穷尽⇒ 拿不准，不得补零
                _ => (NodeState::Absent, None),
            },
            (None, Some(right)) => match (baseline.present, self.baseline_exhaustive) {
                (false, true) => (NodeState::Added, Some(DifferenceValue::new(0.0, right))),
                _ => (NodeState::Absent, None),
            },
            (None, None) => return None,
        };
        let normalized = value.and_then(|pair| {
            self.normalization
                .as_ref()
                .and_then(|denominators| denominators.normalized(pair.baseline, pair.candidate))
        });
        let direction = if state == NodeState::Absent {
            None
        } else {
            value.map(|pair| pair.direction())
        };
        Some(DiffRow {
            key,
            baseline: baseline.value,
            candidate: candidate.value,
            state,
            value,
            normalized,
            direction,
            confidence: self.confidence,
        })
    }

    fn finish(
        &self,
        rows: Vec<DiffRow>,
        baseline: Option<&CallGraph>,
        candidate: Option<&CallGraph>,
    ) -> MethodDiff {
        let mut assessment = self.assessment.clone();
        let mut block: Option<ComparisonBlock> = None;
        let mut comparison = None;
        let mut normalization = None;
        if !assessment.allows_numbers() {
            block = Some(ComparisonBlock::NotComparable(assessment.verdict));
        } else if let (Some(b), Some(c)) = (baseline, candidate) {
            match (aggregate(b, self.metric), aggregate(c, self.metric)) {
                (Some(left), Some(right)) => {
                    let comparison_id = ComparisonId::new();
                    let mut builder = ProfileComparison::new(
                        comparison_id,
                        self.baseline_id,
                        self.candidate_id,
                        self.metric,
                        assessment.clone(),
                    );
                    if let Some(denominators) = &self.normalization {
                        let declared = denominators.into_normalization();
                        normalization = Some(declared.clone());
                        builder = builder.with_normalization(declared);
                    }
                    match builder
                        .with_difference(DifferenceValue::new(left, right), self.confidence)
                    {
                        Ok(written) => comparison = Some(written),
                        Err(refused) => block = Some(refused),
                    }
                }
                // 合计口径不可加（Total 含子树）或某侧根本没测到 ⇒ 只出逐身份明细
                _ => assessment.notes.push(format!(
                    "合计口径不可加，本指标只出逐身份差异：{}",
                    self.metric.caveat()
                )),
            }
        }
        MethodDiff {
            kind: self.kind,
            metric: self.metric,
            assessment,
            normalization,
            comparison,
            block,
            rows,
        }
    }
}

/// 该指标在「所有身份上求和」是否等于总量（含子树的口径求和会重复计数）。
#[must_use]
pub fn metric_is_additive(metric: ProfileMetric) -> bool {
    !matches!(
        metric,
        ProfileMetric::TotalSampleCount
            | ProfileMetric::TotalWeight
            | ProfileMetric::TotalCpuTime
            | ProfileMetric::TotalWallTime
    )
}

/// 取一个图节点在指定指标上的值。不可用返回 `None`，**不返回 0**（§8.5）。
#[must_use]
pub fn node_value(node: &GraphNode, metric: ProfileMetric) -> Option<f64> {
    let weight = |sum: &WeightSum, want: Option<WeightSemantics>| {
        sum.value().filter(|_| match want {
            Some(semantics) => sum.semantics() == Some(semantics),
            None => true,
        })
    };
    match metric {
        ProfileMetric::SampleCount => Some(node.sample_count as f64),
        ProfileMetric::SelfSampleCount => Some(node.self_samples as f64),
        ProfileMetric::TotalSampleCount => Some(node.sample_count as f64),
        ProfileMetric::SelfWeight => weight(&node.self_weight, None),
        ProfileMetric::TotalWeight => weight(&node.total_weight, None),
        ProfileMetric::SelfCpuTime | ProfileMetric::TotalCpuTime => weight(
            if matches!(metric, ProfileMetric::SelfCpuTime) {
                &node.self_weight
            } else {
                &node.total_weight
            },
            Some(WeightSemantics::CpuTimeEstimate),
        ),
        ProfileMetric::SelfWallTime | ProfileMetric::TotalWallTime => weight(
            if matches!(metric, ProfileMetric::SelfWallTime) {
                &node.self_weight
            } else {
                &node.total_weight
            },
            Some(WeightSemantics::WallTimeEstimate),
        ),
        // §18.3-4：调用次数需要独立计数证据，缺证据就是 None
        ProfileMetric::InvocationCount => node.invocations.map(u64_to_f64),
    }
}

const fn u64_to_f64(value: u64) -> f64 {
    value as f64
}

/// 某个指标在整张图上的总量（只对可加口径成立）。
#[must_use]
pub fn aggregate(graph: &CallGraph, metric: ProfileMetric) -> Option<f64> {
    if !metric_is_additive(metric) {
        return None;
    }
    let mut total = 0.0_f64;
    let mut any = false;
    for key in graph.keys() {
        if let Some(value) = graph.node(key).and_then(|node| node_value(node, metric)) {
            total += value;
            any = true;
        }
    }
    any.then_some(total)
}

/// 两侧权重口径是否冲突（§18.3-6 + §13.4「差分基线可比性」）。
fn weight_conflict(baseline: &CallGraph, candidate: &CallGraph) -> Option<String> {
    let declared = |graph: &CallGraph| -> Option<(WeightUnit, WeightSemantics)> {
        graph
            .keys()
            .iter()
            .filter_map(|key| graph.node(key))
            .find_map(
                |node| match (node.total_weight.unit(), node.total_weight.semantics()) {
                    (Some(unit), Some(semantics)) => Some((unit, semantics)),
                    _ => None,
                },
            )
    };
    let left = declared(baseline);
    let right = declared(candidate);
    let (left, right) = match (left, right) {
        (Some(left), Some(right)) => (left, right),
        // 任一侧从未落过权重就没有口径可比，那是「缺证据」而不是「口径冲突」
        _ => return None,
    };
    if left == right {
        return None;
    }
    Some(format!(
        "权重口径不同（基线 {:?} / 候选 {:?}）：两侧量的不是同一个对象，§18.3-6 禁止相减",
        left, right
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_three_entry_points_are_the_three_named_in_the_plan() {
        assert_eq!(DiffKind::ALL.len(), DiffKind::SPEC_LEN);
        assert_eq!(
            DiffKind::Version.implied_axes(),
            &[ComparisonDimension::ApplicationVersion]
        );
        assert_eq!(
            DiffKind::TimeWindow.implied_axes(),
            &[ComparisonDimension::SamplingWindow]
        );
        assert!(DiffKind::Baseline.implied_axes().is_empty());
        // 版本差分判不可比就等于禁掉 §12.2 本身
        assert_eq!(
            ComparisonDimension::ApplicationVersion.floor(),
            ComparabilityVerdict::ComparableWithWarning
        );
        // 而窗口长度不同必须靠声明的分母吸收
        assert_eq!(
            ComparisonDimension::SamplingWindow.floor(),
            ComparabilityVerdict::NormalizationRequired
        );
    }

    #[test]
    fn additive_metrics_are_exactly_the_exclusive_ones() {
        for metric in ProfileMetric::ALL {
            let additive = !matches!(
                metric,
                ProfileMetric::TotalSampleCount
                    | ProfileMetric::TotalWeight
                    | ProfileMetric::TotalCpuTime
                    | ProfileMetric::TotalWallTime
            );
            assert_eq!(metric_is_additive(metric), additive, "{metric:?}");
        }
    }

    #[test]
    fn denominators_must_be_positive_finite_and_sourced() {
        let usable = Denominators::new(
            NormalizationStrategy::RequestCount,
            100.0,
            250.0,
            "服务端访问日志 req",
        );
        assert!(usable.is_usable());
        let scaled = usable.normalized(20.0, 50.0).expect("分母可用");
        assert_eq!(scaled.baseline, 0.2);
        assert_eq!(scaled.candidate, 0.2);
        assert_eq!(scaled.direction(), DifferenceDirection::Unchanged);
        let zero_side = Denominators::new(NormalizationStrategy::RequestCount, 0.0, 250.0, "req");
        assert!(!zero_side.is_usable());
        assert!(
            zero_side.normalized(1.0, 1.0).is_none(),
            "分母为 0 时不得假装缩放过了"
        );
        let unsourced = Denominators::new(NormalizationStrategy::Throughput, 10.0, 20.0, "  ");
        assert!(!unsourced.is_usable(), "没有来源的分母等于没声明");
    }

    #[test]
    fn an_unavailable_metric_stays_none_instead_of_becoming_zero() {
        // §8.5：不可用的指标必须显式标记，不得用零代替未知值
        let node = GraphNode::default();
        assert_eq!(node_value(&node, ProfileMetric::SelfWeight), None);
        assert_eq!(node_value(&node, ProfileMetric::InvocationCount), None);
        assert_eq!(node_value(&node, ProfileMetric::SelfSampleCount), Some(0.0));
        assert_eq!(
            node_value(&node, ProfileMetric::SelfCpuTime),
            None,
            "没落过权重就没有 CPU 时间语义可言"
        );
    }

    #[test]
    fn presence_and_value_are_two_different_facts() {
        let base =
            ProfileBaseline::new(jpa_domain::ids::ProfileId::new(), ProfileType::CpuSampling);
        let mut other = base.clone();
        other.profile_id = jpa_domain::ids::ProfileId::new();
        let differ = Differ::compare(DiffKind::Baseline, &base, &other, ProfileMetric::SelfWeight);
        let key = NodeKey::Anonymous("leaf".to_string());
        // 候选侧节点在图里、只是本指标没落过值 ⇒ 未知，不是「消失」
        let unknown = differ
            .build_row(
                key.clone(),
                Side::new(true, Some(4.0)),
                Side::new(true, None),
            )
            .expect("基线侧有值就该出行");
        assert_eq!(unknown.state, NodeState::Absent);
        assert_eq!(unknown.value, None, "拿不到值不得补零");
        // 候选侧真的没这个身份（图穷尽）⇒ 才是消失
        let gone = differ
            .build_row(key.clone(), Side::new(true, Some(4.0)), Side::missing())
            .expect("同上");
        assert_eq!(gone.state, NodeState::Removed);
        assert_eq!(gone.value.map(|value| value.candidate), Some(0.0));
        // 两侧都拿不到值 ⇒ 无话可说，不凭空造一行
        assert!(differ
            .build_row(key, Side::new(true, None), Side::new(true, None))
            .is_none());
    }
}
