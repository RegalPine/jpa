//! 假设比较视图的数据模型与纯函数（WP-P8-012，`JPA-04-012 §24.3`）。
//!
//! # 本模块只到「模型 + 纯函数」为止
//!
//! 与 [`crate::evidence`] 同一条纪律（入口文档 **O2**、`JPA-09-003 §4.7`）：这里没有
//! 表格控件、没有列宽、没有配色，只有「§24.3 的七个维度各自填了什么、哪些维度根本没
//! 填」。理由不是分层洁癖而是可验证性——「假设 A 的支持证据是 3 条里 1 条 VERIFIED」
//! 必须能单测，否则报告里的比较表只能靠人眼核对。渲染留在 `app-desktop`，与本 crate
//! 的火焰图布局（[`crate::layout`]）同法。
//!
//! # 命名避让：本模块的维度 ≠ `domain::profile::ComparisonDimension`
//!
//! `jpa_domain::profile::ComparisonDimension` 是**可比性差异轴**（CPU 架构、JDK 版本……，
//! 用于 [`crate::diff`] 判断两张图能不能减）。§24.3 的「维度」是**表格的列**。两者语义
//! 无关却同名，故本模块命名为 [`HypothesisDimension`]。混用会让「差异轴命中」被读成
//! 「该维未填」，那是 §12 竞争性假设比较里最难发现的错报形态。
//!
//! # 未填维一律显式第三态，禁止用 0 冒充（本模块的核心硬门）
//!
//! §24.3 的值列是「数量与质量 / 评估结果 / 具体内容 / 预计成本 / 状态」。其中
//! 「评估结果」和「预计成本」在假设刚生成时**根本不存在**（引擎的 `Assessment` 要等
//! Stage 6 排序后才产出，计划要等 §14 生成）。若把缺评估写成 `0.0`，表格就会显示
//! 「时间兼容性 0.0」——读者的解读是「时间上完全不相容（已被否定方向）」，而事实是
//! 「没人评估过」。这是**反向结论**，比留空严重。因此评估类维度一律走
//! [`Assessment::NotRecorded`]、成本走 [`VerificationCost::NotRecorded`]、缺失证据走
//! [`MissingEvidence::NotAssessed`]，出口渲染为 `UNKNOWN` 而不是 `0`。
//!
//! 同源纪律见 [`crate::diff`] 的可比性前置与 `evidence` 的质量档复用：本模块也不建
//! 第二套分级，证据质量一律用 `kernel::QualityState`，状态一律用 `HypothesisStatus`。

use std::collections::BTreeMap;

use jpa_domain::finding::{Evidence, EvidencePolarity};
use jpa_domain::root_cause::{HypothesisStatus, RootCauseHypothesis, VerificationPlanRecord};
use jpa_kernel::QualityState;

/// §24.3 比较表的七个维度（声明顺序 = 规范表格的行顺序）。
///
/// 顺序不是排版问题：报告与 UI 都按本枚举的声明序出列，改动会让同一份数据在不同
/// 版本里读成不同的表。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HypothesisDimension {
    /// 支持证据（数量与质量）
    SupportingEvidence,
    /// 反驳证据（数量与质量）
    ContradictingEvidence,
    /// 时间兼容性（评估结果）
    TemporalCompatibility,
    /// 机制合理性（评估结果）
    MechanismPlausibility,
    /// 缺失证据（具体内容）
    MissingEvidence,
    /// 验证成本（预计成本）
    VerificationCost,
    /// 当前状态（状态）
    CurrentStatus,
}

impl HypothesisDimension {
    /// §24.3 原文七项。
    pub const ALL: [HypothesisDimension; 7] = [
        HypothesisDimension::SupportingEvidence,
        HypothesisDimension::ContradictingEvidence,
        HypothesisDimension::TemporalCompatibility,
        HypothesisDimension::MechanismPlausibility,
        HypothesisDimension::MissingEvidence,
        HypothesisDimension::VerificationCost,
        HypothesisDimension::CurrentStatus,
    ];

    /// 稳定机器标签（导出与守护用例用它逐字对账）。
    pub const fn label(self) -> &'static str {
        match self {
            HypothesisDimension::SupportingEvidence => "SUPPORTING_EVIDENCE",
            HypothesisDimension::ContradictingEvidence => "CONTRADICTING_EVIDENCE",
            HypothesisDimension::TemporalCompatibility => "TEMPORAL_COMPATIBILITY",
            HypothesisDimension::MechanismPlausibility => "MECHANISM_PLAUSIBILITY",
            HypothesisDimension::MissingEvidence => "MISSING_EVIDENCE",
            HypothesisDimension::VerificationCost => "VERIFICATION_COST",
            HypothesisDimension::CurrentStatus => "CURRENT_STATUS",
        }
    }

    /// §24.3 的中文行名（报告展示用，逐字）。
    pub const fn spec_name(self) -> &'static str {
        match self {
            HypothesisDimension::SupportingEvidence => "支持证据",
            HypothesisDimension::ContradictingEvidence => "反驳证据",
            HypothesisDimension::TemporalCompatibility => "时间兼容性",
            HypothesisDimension::MechanismPlausibility => "机制合理性",
            HypothesisDimension::MissingEvidence => "缺失证据",
            HypothesisDimension::VerificationCost => "验证成本",
            HypothesisDimension::CurrentStatus => "当前状态",
        }
    }

    /// §24.3 值列的原文表述（用来钉住「这一维填的是什么种类的东西」）。
    pub const fn value_kind(self) -> &'static str {
        match self {
            HypothesisDimension::SupportingEvidence
            | HypothesisDimension::ContradictingEvidence => "数量与质量",
            HypothesisDimension::TemporalCompatibility
            | HypothesisDimension::MechanismPlausibility => "评估结果",
            HypothesisDimension::MissingEvidence => "具体内容",
            HypothesisDimension::VerificationCost => "预计成本",
            HypothesisDimension::CurrentStatus => "状态",
        }
    }
}

/// 一条证据清单在本视图里的汇总（§24.3「数量与质量」两列合一）。
///
/// `count` 只计**极性相符**的条目：`supporting` 清单里混进一条 `NEUTRAL` 证据时，
/// 它进 [`Self::off_polarity`] 而不进 `count`。原因是 §8.3 的极性词表已经判定它
/// 「不支持本假设」，若本模块按数组长度计数，就是在替检测器把中性证据升格成背书，
/// 且这个升格只发生在渲染层、查不到来源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceTally {
    /// 极性相符的条数（§24.3 的「数量」）。
    count: usize,
    /// 按 `QualityState::ALL` 下标计的质量分布（§24.3 的「质量」）。
    quality: [usize; QualityState::ALL.len()],
    /// 清单里极性不符（中性/未记录/反向）的条数，单列不并入 `count`。
    off_polarity: usize,
    /// `count` 中质量为 `Unknown` 的条数（质量未记录 ≠ 质量差）。
    unrecorded_quality: usize,
}

impl EvidenceTally {
    /// 汇总一份证据清单，只把极性等于 `expected` 的条目计入数量。
    #[must_use]
    pub fn tally(items: &[Evidence], expected: EvidencePolarity) -> Self {
        let mut quality = [0usize; QualityState::ALL.len()];
        let mut count = 0;
        let mut off_polarity = 0;
        let mut unrecorded_quality = 0;
        for item in items {
            if item.polarity != expected {
                off_polarity += 1;
                continue;
            }
            count += 1;
            if let Some(index) = QualityState::ALL.iter().position(|q| *q == item.quality) {
                quality[index] += 1;
            }
            if item.quality == QualityState::Unknown {
                unrecorded_quality += 1;
            }
        }
        EvidenceTally {
            count,
            quality,
            off_polarity,
            unrecorded_quality,
        }
    }

    /// §24.3「数量」列。
    #[must_use]
    pub const fn count(&self) -> usize {
        self.count
    }

    /// 某个质量档的条数。
    #[must_use]
    pub fn of_quality(&self, state: QualityState) -> usize {
        match QualityState::ALL.iter().position(|q| *q == state) {
            Some(index) => self.quality[index],
            None => 0,
        }
    }

    /// 最高质量档（无条目时为 `Unknown`，不是「质量为 Unknown 的条目」）。
    #[must_use]
    pub fn best_quality(&self) -> QualityState {
        // `QualityState::ALL` 的声明序不是严格度序，故按 `confidence_cap` 比：
        // 它才是规范里「推断类不得超过 0.75」那条真实的质量偏序。
        (0..QualityState::ALL.len())
            .filter(|index| self.quality[*index] > 0)
            .max_by(|a, b| {
                QualityState::ALL[*a]
                    .confidence_cap()
                    .total_cmp(&QualityState::ALL[*b].confidence_cap())
            })
            .map_or(QualityState::Unknown, |index| QualityState::ALL[index])
    }

    /// 清单里极性不符的条数（这些条不进数量）。
    #[must_use]
    pub const fn off_polarity(&self) -> usize {
        self.off_polarity
    }

    /// 已计入数量但质量未记录的条数。
    #[must_use]
    pub const fn unrecorded_quality(&self) -> usize {
        self.unrecorded_quality
    }

    /// §24.3「数量与质量」列的渲染出口（顺序固定为 `QualityState::ALL`，逐字节稳定）。
    #[must_use]
    pub fn render(&self) -> String {
        if self.count == 0 {
            // 「0 条」与「清单为空」在比较表里是同一件事，但中性混入必须仍可读出。
            return if self.off_polarity > 0 {
                format!("0（另有 {} 条极性不符，未计入）", self.off_polarity)
            } else {
                "0".to_string()
            };
        }
        let mut parts = Vec::new();
        for (index, state) in QualityState::ALL.iter().enumerate() {
            if self.quality[index] > 0 {
                parts.push(format!("{}×{}", state.label(), self.quality[index]));
            }
        }
        if self.off_polarity > 0 {
            parts.push(format!("极性不符×{}", self.off_polarity));
        }
        format!("{} 条（{}）", self.count, parts.join(" "))
    }
}

/// 一维「评估结果」（§24.3 的时间兼容性 / 机制合理性）。
///
/// 两态而不是裸 `f32`：见模块头第三节的硬门。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Assessment {
    /// 已评估，分值 0.0–1.0（由引擎侧 `Assessment` 投影而来）。
    Evaluated(f32),
    /// 未评估（不折算成 `Evaluated(0.0)`）。
    NotRecorded,
}

impl Assessment {
    /// 稳定标签前缀（渲染用）。
    pub const UNKNOWN_TAG: &'static str = "UNKNOWN";

    /// 是否已填。
    #[must_use]
    pub const fn is_recorded(self) -> bool {
        matches!(self, Assessment::Evaluated(_))
    }

    /// 取分值，未评估返回 `None`（不提供默认值，避免调用方把 `None` 写成 `0.0`）。
    #[must_use]
    pub const fn score(self) -> Option<f32> {
        match self {
            Assessment::Evaluated(value) => Some(value),
            Assessment::NotRecorded => None,
        }
    }

    /// §24.3 值列的渲染出口。
    #[must_use]
    pub fn render(self) -> String {
        match self {
            Assessment::Evaluated(value) => format!("{:.2}", value.clamp(0.0, 1.0)),
            Assessment::NotRecorded => Self::UNKNOWN_TAG.to_string(),
        }
    }
}

/// 「缺失证据」列的三态（§24.3 要求填**具体内容**）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MissingEvidence {
    /// 已做缺口分析且确有缺口（逐条列出）。
    Listed(Vec<String>),
    /// 已做缺口分析且无缺口——这与「没做过分析」必须可区分，否则读者会把一个
    /// 证据齐全的假设和一个从没评估过的假设读成同样的「不缺证据」。
    NoneRecorded,
    /// 未做缺口分析。
    NotAssessed,
}

impl MissingEvidence {
    /// 从假设的 `missing_evidence` 字段投影。
    ///
    /// `assessed` 由组合根提供：只有走过 §13 缺口分析的路径才传 `true`。
    #[must_use]
    pub fn from_hypothesis(items: &[String], assessed: bool) -> Self {
        if !assessed {
            return MissingEvidence::NotAssessed;
        }
        if items.is_empty() {
            MissingEvidence::NoneRecorded
        } else {
            MissingEvidence::Listed(items.to_vec())
        }
    }

    /// 是否已填。
    #[must_use]
    pub const fn is_assessed(&self) -> bool {
        !matches!(self, MissingEvidence::NotAssessed)
    }

    /// 条数（未评估为 `None`，与 0 条不同）。
    #[must_use]
    pub fn len(&self) -> Option<usize> {
        match self {
            MissingEvidence::Listed(items) => Some(items.len()),
            MissingEvidence::NoneRecorded => Some(0),
            MissingEvidence::NotAssessed => None,
        }
    }

    /// 是否为空清单（未评估不算空）。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == Some(0)
    }

    /// §24.3 值列的渲染出口。
    #[must_use]
    pub fn render(&self) -> String {
        match self {
            MissingEvidence::Listed(items) => items.join("；"),
            MissingEvidence::NoneRecorded => "无（已评估）".to_string(),
            MissingEvidence::NotAssessed => Assessment::UNKNOWN_TAG.to_string(),
        }
    }
}

/// 一条验证计划的成本投影（§24.3「预计成本」+ §14.3 风险入参）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationCostView {
    /// 计划行 ID。
    pub plan_id: String,
    /// 验证方式标签（§14.2 六类）。
    pub method: String,
    /// 风险等级标签。
    pub risk_level: String,
    /// 成本估计原文（§11.6 的投影，不做数值化：规范给的是文字）。
    pub cost_estimate: String,
}

/// 「验证成本」列的三态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerificationCost {
    /// 已有计划且成本已填。
    Planned(VerificationCostView),
    /// 计划尚未生成（§14 还没跑到这一假设）。
    Unplanned,
    /// 计划已存在但成本列为空——与「无计划」是两件事：前者是数据缺口（要去补
    /// `cost_estimate`），后者是流程阶段（还没到生成计划的时候）。
    NotRecorded,
}

impl VerificationCost {
    /// 从计划行投影；`None` 表示该假设当前无计划行。
    #[must_use]
    pub fn from_plan(plan: Option<&VerificationPlanRecord>) -> Self {
        let Some(plan) = plan else {
            return VerificationCost::Unplanned;
        };
        if plan.cost_estimate.trim().is_empty() {
            return VerificationCost::NotRecorded;
        }
        VerificationCost::Planned(VerificationCostView {
            plan_id: plan.id.clone(),
            method: plan.verification_method.clone(),
            risk_level: plan.risk_level.clone(),
            cost_estimate: plan.cost_estimate.clone(),
        })
    }

    /// §24.3 值列的渲染出口。
    #[must_use]
    pub fn render(&self) -> String {
        match self {
            VerificationCost::Planned(view) => format!(
                "{}｜风险 {}｜{}",
                view.method, view.risk_level, view.cost_estimate
            ),
            VerificationCost::Unplanned => "计划未生成".to_string(),
            VerificationCost::NotRecorded => Assessment::UNKNOWN_TAG.to_string(),
        }
    }
}

/// 比较表的一行（一个假设 × §24.3 七维）。
#[derive(Debug, Clone, PartialEq)]
pub struct HypothesisComparisonRow {
    /// 假设 ID（行序的唯一依据）。
    pub hypothesis_id: String,
    /// 所属诊断会话（跨会话拒绝的依据）。
    pub session_id: Option<String>,
    /// 目标实体（跨目标拒绝的依据）。
    pub target_id: String,
    /// 一句话陈述（表头行标识）。
    pub statement: String,
    /// 支持证据（数量与质量）。
    pub support: EvidenceTally,
    /// 反驳证据（数量与质量）。
    pub refute: EvidenceTally,
    /// 时间兼容性（评估结果）。
    pub temporal: Assessment,
    /// 机制合理性（评估结果）。
    pub mechanism: Assessment,
    /// 缺失证据（具体内容）。
    pub missing: MissingEvidence,
    /// 验证成本（预计成本）。
    pub cost: VerificationCost,
    /// 当前状态。
    pub status: HypothesisStatus,
}

impl HypothesisComparisonRow {
    /// 按维度取渲染值（§24.3 的单元格出口，未填维出 `UNKNOWN`）。
    #[must_use]
    pub fn cell(&self, dimension: HypothesisDimension) -> String {
        match dimension {
            HypothesisDimension::SupportingEvidence => self.support.render(),
            HypothesisDimension::ContradictingEvidence => self.refute.render(),
            HypothesisDimension::TemporalCompatibility => self.temporal.render(),
            HypothesisDimension::MechanismPlausibility => self.mechanism.render(),
            HypothesisDimension::MissingEvidence => self.missing.render(),
            HypothesisDimension::VerificationCost => self.cost.render(),
            HypothesisDimension::CurrentStatus => self.status.label().to_string(),
        }
    }

    /// 按 §24.3 行顺序取全部七格。
    #[must_use]
    pub fn cells(&self) -> Vec<String> {
        HypothesisDimension::ALL
            .iter()
            .map(|d| self.cell(*d))
            .collect()
    }

    /// 未填维度清单（报告必须披露，不能让空表看起来像全绿）。
    #[must_use]
    pub fn unrecorded_dimensions(&self) -> Vec<HypothesisDimension> {
        let mut out = Vec::new();
        if !self.temporal.is_recorded() {
            out.push(HypothesisDimension::TemporalCompatibility);
        }
        if !self.mechanism.is_recorded() {
            out.push(HypothesisDimension::MechanismPlausibility);
        }
        if !self.missing.is_assessed() {
            out.push(HypothesisDimension::MissingEvidence);
        }
        if self.cost == VerificationCost::NotRecorded {
            out.push(HypothesisDimension::VerificationCost);
        }
        out
    }
}

/// 一行的输入（引擎产物由组合根投影进来，本模块不依赖 analysis —— **C2**）。
#[derive(Debug, Clone, Copy)]
pub struct HypothesisInput<'a> {
    /// 假设本体（证据清单与状态的来源）。
    pub hypothesis: &'a RootCauseHypothesis,
    /// 时间兼容性评估（未评估传 `Assessment::NotRecorded`）。
    pub temporal: Assessment,
    /// 机制合理性评估。
    pub mechanism: Assessment,
    /// 是否走过 §13 缺口分析（决定「无缺口」与「未评估」的区分）。
    pub gap_assessed: bool,
    /// 该假设当前的验证计划行（§14 未生成则为 `None`）。
    pub plan: Option<&'a VerificationPlanRecord>,
}

/// 比较入口的输入。
#[derive(Debug, Clone, Copy)]
pub struct ComparisonInput<'a> {
    /// 待比较的假设（顺序无关，出口按 ID 排序）。
    pub rows: &'a [HypothesisInput<'a>],
}

/// 拒绝比较的原因（§24.3 的表只在同一诊断语境内成立）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComparisonRefusal {
    /// 不足两条，无从比较。
    FewerThanTwo(usize),
    /// 有假设未记录所属会话，无法证明同语境（不是「跨会话」而是「无法判断」，
    /// 判成 `CrossSession` 会把数据缺口谎报成一个已知的范围冲突）。
    SessionUnrecorded {
        /// 未记录会话号的假设 ID。
        hypothesis_id: String,
    },
    /// 跨会话比较。
    CrossSession {
        /// 涉及到的会话号（已排序去重）。
        sessions: Vec<String>,
    },
    /// 跨目标实体比较（§12 的竞争性假设针对同一观测对象）。
    CrossTarget {
        /// 涉及到的目标 ID（已排序去重）。
        targets: Vec<String>,
    },
}

impl ComparisonRefusal {
    /// 稳定机器标签。
    #[must_use]
    pub const fn tag(&self) -> &'static str {
        match self {
            ComparisonRefusal::FewerThanTwo(_) => "FEWER_THAN_TWO",
            ComparisonRefusal::SessionUnrecorded { .. } => "SESSION_UNRECORDED",
            ComparisonRefusal::CrossSession { .. } => "CROSS_SESSION",
            ComparisonRefusal::CrossTarget { .. } => "CROSS_TARGET",
        }
    }

    /// 面向读者的说明（报告直接引用，不另写一套措辞）。
    #[must_use]
    pub fn explain(&self) -> String {
        match self {
            ComparisonRefusal::FewerThanTwo(n) => format!("只有 {n} 条假设，不构成比较"),
            ComparisonRefusal::SessionUnrecorded { hypothesis_id } => {
                format!("假设 {hypothesis_id} 未记录所属诊断会话，无法确认比较语境")
            }
            ComparisonRefusal::CrossSession { sessions } => {
                format!(
                    "假设分属不同诊断会话（{}），比较表拒绝合并",
                    sessions.join(" / ")
                )
            }
            ComparisonRefusal::CrossTarget { targets } => {
                format!(
                    "假设针对不同目标实体（{}），不构成同一问题的竞争性解释",
                    targets.join(" / ")
                )
            }
        }
    }
}

/// 一张通过语境校验的比较表。
#[derive(Debug, Clone, PartialEq)]
pub struct HypothesisComparisonTable {
    rows: Vec<HypothesisComparisonRow>,
    session_id: String,
}

impl HypothesisComparisonTable {
    /// 按 ID 升序的行（两次运行逐字节一致的前提）。
    #[must_use]
    pub fn rows(&self) -> &[HypothesisComparisonRow] {
        &self.rows
    }

    /// 本表的诊断会话号。
    #[must_use]
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// 按假设 ID 取行。
    #[must_use]
    pub fn find(&self, hypothesis_id: &str) -> Option<&HypothesisComparisonRow> {
        self.rows.iter().find(|r| r.hypothesis_id == hypothesis_id)
    }

    /// §24.3 的表头（第一列是行标识，其后七维按规范行顺序）。
    #[must_use]
    pub fn header() -> Vec<&'static str> {
        let mut head = vec!["假设"];
        head.extend(HypothesisDimension::ALL.iter().map(|d| d.spec_name()));
        head
    }

    /// 全表未填维度的分布（维度 → 未填该维的假设数）。
    ///
    /// 它存在的意义是让「这一列全是 UNKNOWN」可见：一列全空的比较表看起来和
    /// 一列全有值的表一样整齐。
    #[must_use]
    pub fn unrecorded_histogram(&self) -> BTreeMap<&'static str, usize> {
        let mut hist: BTreeMap<&'static str, usize> = BTreeMap::new();
        for row in &self.rows {
            for dimension in row.unrecorded_dimensions() {
                *hist.entry(dimension.label()).or_insert(0) += 1;
            }
        }
        hist
    }
}

/// 比较结果：出表或者拒绝，**没有第三种**（不会给出「部分合并」的表）。
#[derive(Debug, Clone, PartialEq)]
pub enum ComparisonOutcome {
    /// 语境一致，已出表。
    Table(HypothesisComparisonTable),
    /// 语境不一致或不足两条，拒绝出表并说明原因。
    Refused(ComparisonRefusal),
}

impl ComparisonOutcome {
    /// 是否出了表。
    #[must_use]
    pub const fn is_table(&self) -> bool {
        matches!(self, ComparisonOutcome::Table(_))
    }

    /// 取表（拒绝时给出原因）。
    pub fn table(&self) -> Result<&HypothesisComparisonTable, &ComparisonRefusal> {
        match self {
            ComparisonOutcome::Table(table) => Ok(table),
            ComparisonOutcome::Refused(reason) => Err(reason),
        }
    }
}

/// 由输入构造比较表，先过语境硬门再落行。
///
/// 硬门放在构造入口而不是让调用方自觉检查：`app-desktop` 与 `report` 两个出口都会
/// 调这里，只要有一处忘了检查就会把两个会话的假设画进同一张表——那种表看着最像
/// 结论，也最难被读者识破。
#[must_use]
pub fn build_comparison(input: &ComparisonInput<'_>) -> ComparisonOutcome {
    if input.rows.len() < 2 {
        return ComparisonOutcome::Refused(ComparisonRefusal::FewerThanTwo(input.rows.len()));
    }

    let mut sessions: Vec<String> = Vec::new();
    let mut targets: Vec<String> = Vec::new();
    for row in input.rows {
        match row.hypothesis.session_id.as_deref() {
            Some(session) if !session.trim().is_empty() => {
                if !sessions.iter().any(|s| s == session) {
                    sessions.push(session.to_string());
                }
            }
            _ => {
                return ComparisonOutcome::Refused(ComparisonRefusal::SessionUnrecorded {
                    hypothesis_id: row.hypothesis.id.clone(),
                });
            }
        }
        let target = row.hypothesis.target.entity_id.clone();
        if !targets.contains(&target) {
            targets.push(target);
        }
    }
    sessions.sort();
    targets.sort();

    if sessions.len() > 1 {
        return ComparisonOutcome::Refused(ComparisonRefusal::CrossSession { sessions });
    }
    if targets.len() > 1 {
        return ComparisonOutcome::Refused(ComparisonRefusal::CrossTarget { targets });
    }

    let mut rows: Vec<HypothesisComparisonRow> = input
        .rows
        .iter()
        .map(|row| {
            let hypothesis = row.hypothesis;
            HypothesisComparisonRow {
                hypothesis_id: hypothesis.id.clone(),
                session_id: hypothesis.session_id.clone(),
                target_id: hypothesis.target.entity_id.clone(),
                statement: hypothesis.statement.clone(),
                support: EvidenceTally::tally(&hypothesis.supporting, EvidencePolarity::Supporting),
                refute: EvidenceTally::tally(
                    &hypothesis.contradicting,
                    EvidencePolarity::Contradicting,
                ),
                temporal: row.temporal,
                mechanism: row.mechanism,
                missing: MissingEvidence::from_hypothesis(
                    &hypothesis.missing_evidence,
                    row.gap_assessed,
                ),
                cost: VerificationCost::from_plan(row.plan),
                status: hypothesis.status,
            }
        })
        .collect();
    // 行序按假设 ID 而不是按输入顺序或置信度：排序分本身是 Stage 6 的输出，一旦
    // 权重变更，同一个表就会以不同行序出现，diff 归档会把它读成「假设集合变了」。
    rows.sort_by(|a, b| a.hypothesis_id.cmp(&b.hypothesis_id));

    ComparisonOutcome::Table(HypothesisComparisonTable {
        rows,
        session_id: sessions
            .into_iter()
            .next()
            .expect("通过了语境门就至少有一个会话号"),
    })
}

#[cfg(test)]
mod tests;
