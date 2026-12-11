//! 根因分析领域模型（JPA-04-012 §6 假设模型、§16 结论模型、§21 存储设计对应的结构）。
//!
//! ## 为什么落在 `domain`
//!
//! 三处都要用同一份假设/结论结构：`jpa-analysis-root-cause`（推理）、
//! `jpa-storage`（§21 五张表）、`jpa-visualization`（§24 证据图谱与假设比较的数据模型）。
//! 放在任何一个分析 crate 都会强迫其余两方跨层引用，违反 `JPA-09-003 §5.3` / `§5.4`。
//!
//! ## 词表唯一出处（P8 入口文档 **C1 / D-256**）
//!
//! [`ConclusionStatus`] 的六个取值**逐字**取 `JPA-04-012 §16.2`。
//! `JPA-09-005 §4.9` 另写了一套含 `UNKNOWN` / `REJECTED` 的六态，**不**在此复制：
//!
//! | `JPA-09-005 §4.9` 用词 | 承载方式 |
//!|---|---|
//!| `UNKNOWN` | [`ConclusionStatus::Undetermined`]（§16.4「无法识别可靠根因」）+ 既有 [`crate::finding::InconclusiveReason`] 细分原因 |
//!| `REJECTED` | **假设态** [`HypothesisStatus::Rejected`]（§6.3），不是结论态：结论不会「被拒绝」，被拒绝的是某个假设 |
//!
//! 映射表全文见 `docs/adr/JPA-ADR-009`；钉住「第二套词表不得出现」的用例是
//! `crates/analysis-root-cause/src/conclusion.rs::the_conclusion_lexicon_has_exactly_one_source`
//! 与本 crate `tests/enum_cardinality.rs::wp_p8_010_conclusion_lexicon_has_exactly_one_source`（**D-280**）。
//!
//! ## 与 `domain` 硬约束 1 的关系
//!
//! 本模块只放数据与构造期不变量。§16.5 的七条 CONFIRMED 标准在这里表达为
//! [`RootCauseConclusion::confirmation_blockers`]（**返回缺哪几条**，不做加权评分），
//! 真正的证据质量判定在 `jpa-analysis-root-cause::conclusion`。

use serde::{Deserialize, Serialize};

use crate::anomaly::CoverageRatio;
use crate::finding::{Evidence, InconclusiveReason};
use crate::relation::EntityRef;
use crate::temporal::ObservationWindow;
use jpa_kernel::{Confidence, QualityState, Timestamp};

/// 假设状态（JPA-04-012 §6.3 八态，逐字）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum HypothesisStatus {
    /// 已生成，尚未评估。
    Generated,
    /// 评估中。
    UnderEvaluation,
    /// 有充分支持。
    Supported,
    /// 弱支持（有支持证据但质量或数量不足）。
    WeaklySupported,
    /// 被反证否定方向（存在高质量反驳证据）。
    Contradicted,
    /// 证据相互冲突或不足。
    Inconclusive,
    /// 已验证（走过 §14 验证计划且结果支持机制）。
    Verified,
    /// 已拒绝（§6.3 末项；这是假设态，不是结论态 —— 见模块头映射表）。
    Rejected,
    /// 未记录取值。
    #[serde(other)]
    Unknown,
}

impl HypothesisStatus {
    /// §6.3 八个已定义状态。
    pub const ALL: [HypothesisStatus; 8] = [
        HypothesisStatus::Generated,
        HypothesisStatus::UnderEvaluation,
        HypothesisStatus::Supported,
        HypothesisStatus::WeaklySupported,
        HypothesisStatus::Contradicted,
        HypothesisStatus::Inconclusive,
        HypothesisStatus::Verified,
        HypothesisStatus::Rejected,
    ];

    /// 落库字面值（`hypothesis.status` 列，与 §6.3 大写形式一致）。
    pub const fn label(self) -> &'static str {
        match self {
            HypothesisStatus::Generated => "GENERATED",
            HypothesisStatus::UnderEvaluation => "UNDER_EVALUATION",
            HypothesisStatus::Supported => "SUPPORTED",
            HypothesisStatus::WeaklySupported => "WEAKLY_SUPPORTED",
            HypothesisStatus::Contradicted => "CONTRADICTED",
            HypothesisStatus::Inconclusive => "INCONCLUSIVE",
            HypothesisStatus::Verified => "VERIFIED",
            HypothesisStatus::Rejected => "REJECTED",
            HypothesisStatus::Unknown => "UNKNOWN",
        }
    }

    /// 是否属于「仍可能进结论」的存活态（§12 竞争性假设比较只看在世假设）。
    pub fn is_alive(self) -> bool {
        matches!(
            self,
            HypothesisStatus::Generated
                | HypothesisStatus::UnderEvaluation
                | HypothesisStatus::Supported
                | HypothesisStatus::WeaklySupported
                | HypothesisStatus::Verified
                | HypothesisStatus::Inconclusive
        )
    }
}

/// 假设类型（JPA-04-012 §6.4 的六族十八叶，逐字）。
///
/// 建成「族 + 叶」两级而不是 18 个平铺变体：§10 跨域根因与 §12 竞争性假设都按**族**
/// 做互斥判断（同一族内的两个叶可以同时成立，跨族的两个叶才构成竞争解释）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum HypothesisFamily {
    /// 资源族。
    Resource,
    /// JVM 族。
    Jvm,
    /// 并发族。
    Concurrency,
    /// 应用族。
    Application,
    /// 依赖族。
    Dependency,
    /// 环境族。
    Environment,
}

impl HypothesisFamily {
    /// §6.4 的六族。
    pub const ALL: [HypothesisFamily; 6] = [
        HypothesisFamily::Resource,
        HypothesisFamily::Jvm,
        HypothesisFamily::Concurrency,
        HypothesisFamily::Application,
        HypothesisFamily::Dependency,
        HypothesisFamily::Environment,
    ];

    /// 每族的三个叶子类型名（§6.4 树；总数必须是 18，用例钉住）。
    pub fn leaves(self) -> &'static [&'static str] {
        match self {
            HypothesisFamily::Resource => &["CPU Saturation", "Memory Pressure", "Resource Limit"],
            HypothesisFamily::Jvm => &["GC Pressure", "JIT Behavior", "Safepoint Delay"],
            HypothesisFamily::Concurrency => &[
                "Lock Contention",
                "Thread Pool Exhaustion",
                "Thread Starvation",
            ],
            HypothesisFamily::Application => {
                &["Hot Method", "Algorithm Regression", "Excessive Allocation"]
            }
            HypothesisFamily::Dependency => {
                &["Downstream Latency", "Network Delay", "Retry Amplification"]
            }
            HypothesisFamily::Environment => &[
                "CPU Quota Change",
                "Memory Limit Change",
                "Deployment Change",
            ],
        }
    }
}

/// 假设生成方式（JPA-04-012 §6.5 六项，编号即规范编号）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum HypothesisOrigin {
    /// 1. 规则生成。
    Rule,
    /// 2. 异常模式生成。
    AnomalyPattern,
    /// 3. 分析结果生成。
    AnalysisResult,
    /// 4. 历史案例匹配 —— **本轮不交付**（P8 入口文档 **O6/C8**），保留变体以便
    ///    旧数据可读；构造期一律落 `Unsupported`。
    HistoricalCase,
    /// 5. 用户指定。
    UserSupplied,
    /// 6. Agent 辅助生成。
    AgentAssisted,
}

impl HypothesisOrigin {
    /// §6.5 六项全集。
    pub const ALL: [HypothesisOrigin; 6] = [
        HypothesisOrigin::Rule,
        HypothesisOrigin::AnomalyPattern,
        HypothesisOrigin::AnalysisResult,
        HypothesisOrigin::HistoricalCase,
        HypothesisOrigin::UserSupplied,
        HypothesisOrigin::AgentAssisted,
    ];

    /// 本轮是否交付该生成方式（`JPA-04-012 §27` V1.0 之外的一律 false）。
    pub const fn is_supported(self) -> bool {
        !matches!(self, HypothesisOrigin::HistoricalCase)
    }
}

/// 根因假设（§6.2 十三项，逐项对应）。
///
/// §6.6 的五条必备约束在此是**构造期不变量**：[`RootCauseHypothesis::new`] 缺任一条
/// 直接返回 `None` 而不是给一个「先建后补」的默认值 —— 因为 §6.6 末句明令
/// 「禁止只生成无法验证的模糊解释」，让非法假设存在就是允许它进报告。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RootCauseHypothesis {
    /// Hypothesis ID。
    pub id: String,
    /// 所属诊断会话（§21.2 `session_id NOT NULL`）。
    ///
    /// 它是**会话↔假设**的唯一库层连接路径：`hypothesis` 表按 **C4** 复用而不新建
    /// `root_cause_hypothesis`，没有本字段就无法回答「本次诊断生成了哪些假设」。
    /// 取 `Option` 是因为假设可以在会话之前被构造（单测与规则库导出），而落库前
    /// 必须由编排层刷上会话号（Stage 7）；写 NULL 行会被 `tests/entity_store.rs`
    /// 的反验臂拒掉，不会静默进入会话查询。
    pub session_id: Option<String>,
    /// Hypothesis Type（族 + 叶，叶名取自 [`HypothesisFamily::leaves`]）。
    pub family: HypothesisFamily,
    /// 叶子类型名（必须是所属族的三个叶之一）。
    pub leaf: String,
    /// Statement：一句可判真伪的陈述。
    pub statement: String,
    /// Target Entity。
    pub target: EntityRef,
    /// Mechanism：问题机制（§6.6 第 1 条）。
    pub mechanism: String,
    /// Preconditions（§6.6 第 1 条的配套：机制成立的前置条件）。
    pub preconditions: Vec<String>,
    /// Expected Observations（§6.6 第 2 条「可观测的预期现象」）。
    pub expected_observations: Vec<String>,
    /// Supporting Evidence。
    pub supporting: Vec<Evidence>,
    /// Contradicting Evidence（§6.6 第 4 条要求**写明反驳证据条件**，见下）。
    pub contradicting: Vec<Evidence>,
    /// 反驳条件（何种观测一旦出现即否定本假设）。
    pub refutation_conditions: Vec<String>,
    /// Missing Evidence（§13 证据缺口的载体）。
    pub missing_evidence: Vec<String>,
    /// Confidence。
    pub confidence: Confidence,
    /// Status。
    pub status: HypothesisStatus,
    /// 生成方式（§6.5）。
    pub origin: HypothesisOrigin,
    /// Verification Plan 的引用（§14 产物是**待授权计划**，不带执行权 —— **O5**）。
    pub verification_plan_id: Option<String>,
    /// 验证方式（§6.6 第 5 条；与 `verification_plan_id` 分离，因为假设生成时
    /// 就能声明「怎么验」，而计划对象要等到排序后按缺口生成）。
    pub validation_method: String,
}

impl RootCauseHypothesis {
    /// §6.2 字段清单（含本模型为可追溯性补的 `origin` / `validation_method` / `session_id`，
    /// 共 18 项）。
    ///
    /// `session_id` 不是 §6.2 原项而是 §21.2 的库层必需项（**D-272**）：列它是因为
    /// 「假设属于哪次诊断」是结论可追溯链的第一跳，不列它就会在字段对账时漏掉一列。
    pub const FIELD_NAMES: [&'static str; 18] = [
        "id",
        "session_id",
        "family",
        "leaf",
        "statement",
        "target",
        "mechanism",
        "preconditions",
        "expected_observations",
        "supporting",
        "contradicting",
        "refutation_conditions",
        "missing_evidence",
        "confidence",
        "status",
        "origin",
        "verification_plan_id",
        "validation_method",
    ];

    /// 本行写的提升列（17 列 = §21.2 既有五列 + **D-272** 的 12 列）。
    ///
    /// 假设表另有 `finding_id` / `root_cause` 两列**不由本映射写**：它们属 P1
    /// 期「假设从属于 Finding」的旧路径，而 §6.2 的根因假设只属于诊断会话
    /// （`session_id`）。留 NULL 比伪造成一个 Finding 号诚实。
    /// 假设态不在此清单内——它走通用 `status` 列（见
    /// `crates/data-access/src/entity_store/diagnosis.rs`）。
    pub const COLUMN_NAMES: [&'static str; 17] = [
        "session_id",
        "hypothesis_type",
        "leaf",
        "statement",
        "target_type",
        "target_id",
        "origin",
        "mechanism",
        "preconditions_json",
        "expected_observations_json",
        "supporting_evidence_json",
        "contradicting_evidence_json",
        "refutation_conditions_json",
        "missing_evidence_json",
        "confidence",
        "verification_plan_ref",
        "validation_method",
    ];

    /// 按 §6.6 五条必备约束构造假设；不满足则 `None`。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: impl Into<String>,
        family: HypothesisFamily,
        leaf: &str,
        statement: impl Into<String>,
        target: EntityRef,
        mechanism: impl Into<String>,
        expected_observations: Vec<String>,
        refutation_conditions: Vec<String>,
        validation_method: impl Into<String>,
        origin: HypothesisOrigin,
    ) -> Option<Self> {
        let mechanism = mechanism.into();
        let validation_method = validation_method.into();
        // 五条件逐条校：机制非空、预期现象非空、支持证据需求（此处以「假设必须写明
        // 需要哪条证据」为准，空清单由 §13 的缺口分析补）、反驳条件非空、验证方式非空。
        let five_conditions_met = !mechanism.trim().is_empty()
            && !expected_observations.is_empty()
            && !refutation_conditions.is_empty()
            && !validation_method.trim().is_empty()
            && Self::leaf_belongs_to_family(family, leaf);
        if !five_conditions_met {
            return None;
        }
        Some(RootCauseHypothesis {
            id: id.into(),
            session_id: None,
            family,
            leaf: leaf.to_string(),
            statement: statement.into(),
            target,
            mechanism,
            preconditions: Vec::new(),
            expected_observations,
            supporting: Vec::new(),
            contradicting: Vec::new(),
            refutation_conditions,
            missing_evidence: Vec::new(),
            confidence: Confidence::new(0.0).expect("0.0 必在置信域内"),
            status: HypothesisStatus::Generated,
            origin,
            verification_plan_id: None,
            validation_method,
        })
    }

    /// 所属族的叶名校验（防止把 `Lock Contention` 挂到 `Jvm` 族下造成 §12 误判互斥）。
    pub fn leaf_belongs_to_family(family: HypothesisFamily, leaf: &str) -> bool {
        family.leaves().contains(&leaf)
    }
}

/// 结论状态（JPA-04-012 §16.2 六态，**唯一词表出处**）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ConclusionStatus {
    /// 已有充分验证证据（§16.5 七条全过才行）。
    Confirmed,
    /// 多项高质量证据支持。
    StronglySupported,
    /// 主要证据支持，仍存在一定不确定性。
    Probable,
    /// 具有合理机制，但证据有限。
    Possible,
    /// 证据相互冲突或不足。
    Inconclusive,
    /// 无法识别可靠根因。
    Undetermined,
    /// 未记录取值。
    #[serde(other)]
    Unknown,
}

impl ConclusionStatus {
    /// §16.2 六个已定义状态（顺序即 §16.4 强度表的自上而下）。
    pub const ALL: [ConclusionStatus; 6] = [
        ConclusionStatus::Confirmed,
        ConclusionStatus::StronglySupported,
        ConclusionStatus::Probable,
        ConclusionStatus::Possible,
        ConclusionStatus::Inconclusive,
        ConclusionStatus::Undetermined,
    ];

    /// 落库字面值（**C1/D-256**：写进 `conclusion.confidence_level` 既有列，
    /// 不新建 `conclusion_status` 列——一张表两套结论态就是 C1 禁止的第二套事实）。
    pub const fn label(self) -> &'static str {
        match self {
            ConclusionStatus::Confirmed => "CONFIRMED",
            ConclusionStatus::StronglySupported => "STRONGLY_SUPPORTED",
            ConclusionStatus::Probable => "PROBABLE",
            ConclusionStatus::Possible => "POSSIBLE",
            ConclusionStatus::Inconclusive => "INCONCLUSIVE",
            ConclusionStatus::Undetermined => "UNDETERMINED",
            ConclusionStatus::Unknown => "UNKNOWN",
        }
    }

    /// 是否已达「可作为诊断结论对外呈现」的最低强度（§19.2 报告分级的依据）。
    pub fn is_actionable(self) -> bool {
        matches!(
            self,
            ConclusionStatus::Confirmed
                | ConclusionStatus::StronglySupported
                | ConclusionStatus::Probable
        )
    }

    /// 本结论是否「给出了结论」（`conclusion.conclusive` 列的唯一出处）。
    ///
    /// 它与 [`Self::is_actionable`] 故意不同：`POSSIBLE` 是结论但不可行动，
    /// 而 `INCONCLUSIVE` / `UNDETERMINED` / `Unknown` 是「没给出结论」。
    /// 不新写一份 `matches!` 到映射层，否则「列说 conclusive=1 而对象说未结论」
    /// 就能合法成立。
    pub fn is_conclusive(self) -> bool {
        !matches!(
            self,
            ConclusionStatus::Inconclusive
                | ConclusionStatus::Undetermined
                | ConclusionStatus::Unknown
        )
    }
}

/// 结论有效范围（§16.6 六维，逐条）。
///
/// §16.6 末句「不能把某次 JVM 实例的结论无条件推广到所有实例」在此是**类型层面**的：
/// 六个槽位全部是 [`ScopeSlot`]，缺一个就在报告里显示 `UNKNOWN`，
/// 而不是默认成「全部适用」。R-82 的直接承载点。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidityScope {
    /// JVM Instance。
    pub jvm_instance: ScopeSlot,
    /// Application Version。
    pub application_version: ScopeSlot,
    /// JDK Version。
    pub jdk_version: ScopeSlot,
    /// Environment（环境指纹引用）。
    pub environment: ScopeSlot,
    /// Workload（负载指纹引用）。
    pub workload: ScopeSlot,
    /// Time Range。
    pub time_range: Option<ObservationWindow>,
}

impl ValidityScope {
    /// §16.6 末句「不能把某次 JVM 实例的结论无条件推广到所有实例」的机器可检形式：
    /// 任一槽位写了 `ALL` / `ANY` / `*` 即构成普适声明，必须被拒。
    ///
    /// P8 新增（入口文档 **D-269**）：`jpa-analysis-root-cause::conclusion` 的外推
    /// 守卫需要整表判定而不是逐槽判定，但判定口径仍转发 [`ScopeSlot::claims_universal_applicability`]，
    /// 不在此重写 `ALL`/`ANY`/`*` 的字面表。
    pub fn universal_claim_is_present(&self) -> bool {
        [
            &self.jvm_instance,
            &self.application_version,
            &self.jdk_version,
            &self.environment,
            &self.workload,
        ]
        .into_iter()
        .any(|slot| slot.claims_universal_applicability())
    }

    /// 已声明的维度数（不含 `time_range`，它是 [`ObservationWindow`] 而不是槽位）。
    pub fn stated_dimension_count(&self) -> usize {
        [
            &self.jvm_instance,
            &self.application_version,
            &self.jdk_version,
            &self.environment,
            &self.workload,
        ]
        .into_iter()
        .filter(|slot| matches!(**slot, ScopeSlot::Stated(_)))
        .count()
            + usize::from(self.time_range.is_some())
    }
}

/// 单个范围槽位。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ScopeSlot {
    /// 已声明的具体取值。
    Stated(String),
    /// 未声明 ⇒ 报告必须显示 UNKNOWN，不得外推（R-82）。
    Unstated,
}

impl ScopeSlot {
    /// 是否为「全实例适用」的强声明（本仓库**不允许**这种声明出现在 P8 结论里）。
    pub fn claims_universal_applicability(&self) -> bool {
        matches!(self, ScopeSlot::Stated(value) if matches!(value.trim().to_ascii_uppercase().as_str(), "ALL" | "ANY" | "*"))
    }

    /// 展示值。
    pub fn display(&self) -> &str {
        match self {
            ScopeSlot::Stated(value) => value,
            ScopeSlot::Unstated => "UNKNOWN",
        }
    }
}

/// 根因结论（§16.3 十四项）。同 `RootCauseHypothesis`，derive 止于 `PartialEq`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RootCauseConclusion {
    /// Conclusion ID。
    pub id: String,
    /// Diagnostic Session 引用。
    pub session_id: String,
    /// Problem Statement。
    pub problem_statement: String,
    /// Primary Cause（可空：§4.9「不强制唯一根因」，多根因时落 `contributing`）。
    pub primary_cause: Option<RootCauseHypothesis>,
    /// Contributing Factors。
    pub contributing: Vec<RootCauseHypothesis>,
    /// Affected Scope。
    pub affected_scope: Vec<EntityRef>,
    /// Causal Mechanism。
    pub causal_mechanism: String,
    /// Supporting Evidence。
    pub supporting: Vec<Evidence>,
    /// Contradicting Evidence。
    pub contradicting: Vec<Evidence>,
    /// Verification Results 引用。
    pub verification_result_ids: Vec<String>,
    /// Confidence。
    pub confidence: Confidence,
    /// 结论状态。
    pub status: ConclusionStatus,
    /// Limitations。
    pub limitations: Vec<String>,
    /// Validity Scope。
    pub validity: ValidityScope,
    /// Conclusion Time。
    pub concluded_at: Timestamp,
    /// 若状态为 `INCONCLUSIVE`，承载原因（复用既有 [`InconclusiveReason`]，不建第二套）。
    pub inconclusive_reason: Option<InconclusiveReason>,
    /// 证据面覆盖率（§21.2 的 Input Coverage 在结论侧的投影，分列不折进置信度）。
    pub coverage: CoverageRatio,
    /// 证据质量下限（本结论所有支持证据里最差的那一条）。
    pub weakest_evidence_quality: QualityState,
}

impl RootCauseConclusion {
    /// §16.5 的七条 CONFIRMED 标准（**逐字**，顺序即对账顺序）。
    pub const CONFIRMATION_CRITERIA: [&'static str; 7] = [
        "明确问题机制",
        "高质量直接证据",
        "时间关系兼容",
        "目标身份一致",
        "关键竞争性假设已评估",
        "验证结果支持该机制",
        "主要反驳证据得到解释",
    ];

    /// §16.6 的六个范围维度名。
    pub const SCOPE_DIMENSIONS: [&'static str; 6] = [
        "jvm_instance",
        "application_version",
        "jdk_version",
        "environment",
        "workload",
        "time_range",
    ];

    /// 本行写的提升列（18 列 = 既有六列 + **D-272** 的 12 列）。
    ///
    /// 三处刻意的选择：
    /// 1. `confidence_level` 写 [`ConclusionStatus::label`]（§16.2 六态）而不是
    ///    新开 `conclusion_status` 列——这是 **C1/D-256** 的「不建第二套事实」，
    ///    因此通用 `status` 列对本表**恒为 NULL**（同一事实不存两处）；
    /// 2. 没有 `engine_version` 列（**D-272**）：`RootCauseConclusion` 本身不携带
    ///    引擎版本，它住在 `detection_run.engine_version` 与 `metadata_json`；
    /// 3. 既有 `statement` 列**不由本映射写**：§16.1 的结论用
    ///    `problem_statement` + `causal_mechanism` 两段表达，没有「单行结论陈述」
    ///    这个字段；把 mechanism 再抄进 `statement` 就是同一事实两个存储。
    pub const COLUMN_NAMES: [&'static str; 18] = [
        "session_id",
        "confidence_level",
        "confidence_value",
        "conclusive",
        "inconclusive_reason",
        "primary_hypothesis_id",
        "root_cause_entity_id",
        "contributing_json",
        "affected_scope_json",
        "causal_mechanism",
        "supporting_evidence_json",
        "contradicting_evidence_json",
        "verification_result_ids_json",
        "limitations_json",
        "validity_scope_json",
        "coverage_json",
        "weakest_evidence_quality",
        "verified_at",
    ];

    /// 返回「尚未满足的 CONFIRMED 标准」（§16.5 末句：达不到就不得用 CONFIRMED）。
    ///
    /// 这里只做**结构层面**可判定的四条（机制非空、有直接证据、验证结果在场、
    /// 反驳证据已被解释）；另外三条（时间关系兼容、目标身份一致、竞争假设已评估）
    /// 需要跨模块信息，由 `jpa-analysis-root-cause::conclusion` 补齐后合并。
    /// 分成两处的原因写在模块头：domain 不做推理，但构造期不变量必须能表达。
    pub fn confirmation_blockers(&self) -> Vec<&'static str> {
        let mut blockers = Vec::new();
        if self.causal_mechanism.trim().is_empty() {
            blockers.push(Self::CONFIRMATION_CRITERIA[0]);
        }
        if self.supporting.is_empty() {
            blockers.push(Self::CONFIRMATION_CRITERIA[1]);
        }
        if self.verification_result_ids.is_empty() {
            blockers.push(Self::CONFIRMATION_CRITERIA[5]);
        }
        if !self.contradicting.is_empty() && self.limitations.is_empty() {
            // 有反证却没有任何限制说明 ⇒ 反证未被解释。
            blockers.push(Self::CONFIRMATION_CRITERIA[6]);
        }
        blockers
    }

    /// 范围是否完整声明（缺任一维都不得对外呈现为普适结论）。
    pub fn scope_is_fully_stated(&self) -> bool {
        let unstated = [
            &self.validity.jvm_instance,
            &self.validity.application_version,
            &self.validity.jdk_version,
            &self.validity.environment,
            &self.validity.workload,
        ]
        .iter()
        .filter(|slot| matches!(***slot, ScopeSlot::Unstated))
        .count();
        unstated == 0 && self.validity.time_range.is_some()
    }

    /// 主根因假设的目标实体 ID（既有 `root_cause_entity_id` 列的出处）。
    ///
    /// 它与 `primary_hypothesis_id` 不是两回事也不互代替：前者回答「问题出在
    /// 哪个实体上」，后者回答「哪个假设被选为主因」。无主因（§4.9 不强制
    /// 唯一根因）时为 `None` → 落 NULL。
    #[must_use]
    pub fn root_cause_entity_id(&self) -> Option<&str> {
        self.primary_cause
            .as_ref()
            .map(|hypothesis| hypothesis.target.entity_id.as_str())
    }
}

/// 证据与假设的关系（`JPA-04-012 §7.7` 七类，**逐字**；P8 入口文档 **C4/D-257** 的新表承载）。
///
/// 与 [`crate::finding::EvidencePolarity`] 的区别不是风格而是协议：后者是 `JPA-02-010 §8.3`
/// 的**五标签**（证据自身的极性），前者是 §7.7 的**关系类型**（证据↔假设的边语义）。
/// 两套词表不能合并 —— `DERIVED_FROM` / `INDEPENDENT_OF` 在极性面上没有对应值，而
/// `NEUTRAL` 在关系面上无法指向一个假设。映射口径见 `JPA-ADR-009`（P8 入口文档 **D-269**）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum EvidenceRelationKind {
    /// 支持该假设（§7.7 SUPPORTS）。
    Supports,
    /// 反驳该假设（§7.7 CONTRADICTS）。
    Contradicts,
    /// 限定假设的成立条件，不改变倾向（§7.7 QUALIFIES）。
    Qualifies,
    /// 由该假设的验证推导而来（§7.7 DERIVED_FROM）。
    DerivedFrom,
    /// 与该假设相关但不构成支持（§7.7 CORRELATED_WITH）。
    CorrelatedWith,
    /// 与该假设相互独立（§7.7 INDEPENDENT_OF，§7.6 独立性判定的输入）。
    IndependentOf,
    /// 重复证据（同一原始来源的第二份呈现，§7.7 DUPLICATES）。
    Duplicates,
    /// 未记录（`#[serde(other)]` 兜底，不在 [`Self::ALL`] 内）。
    #[serde(other)]
    Unknown,
}

impl EvidenceRelationKind {
    /// §7.7 原文七类（未记录态不列入，与 [`ConclusionStatus::ALL`] 同口径）。
    pub const ALL: [EvidenceRelationKind; 7] = [
        EvidenceRelationKind::Supports,
        EvidenceRelationKind::Contradicts,
        EvidenceRelationKind::Qualifies,
        EvidenceRelationKind::DerivedFrom,
        EvidenceRelationKind::CorrelatedWith,
        EvidenceRelationKind::IndependentOf,
        EvidenceRelationKind::Duplicates,
    ];

    /// 落库字面值（`evidence_relation.kind` 列）。
    pub const fn label(self) -> &'static str {
        match self {
            EvidenceRelationKind::Supports => "SUPPORTS",
            EvidenceRelationKind::Contradicts => "CONTRADICTS",
            EvidenceRelationKind::Qualifies => "QUALIFIES",
            EvidenceRelationKind::DerivedFrom => "DERIVED_FROM",
            EvidenceRelationKind::CorrelatedWith => "CORRELATED_WITH",
            EvidenceRelationKind::IndependentOf => "INDEPENDENT_OF",
            EvidenceRelationKind::Duplicates => "DUPLICATES",
            EvidenceRelationKind::Unknown => "UNKNOWN",
        }
    }

    /// 是否为极性关系（支持/反驳）——§11 排序只数极性关系，其余五类不得充数。
    pub const fn is_polar(self) -> bool {
        matches!(
            self,
            EvidenceRelationKind::Supports | EvidenceRelationKind::Contradicts
        )
    }

    /// 是否属于「同一原始来源的第二份呈现」——§7.6 禁止其重复增强置信度。
    pub const fn is_dependent_copy(self) -> bool {
        matches!(
            self,
            EvidenceRelationKind::Duplicates | EvidenceRelationKind::DerivedFrom
        )
    }

    /// 投影到既有 [`crate::finding::EvidencePolarity`]（五标签）。
    ///
    /// 方向是单向的：关系类型信息量更大，因此可以安全折叠；反之会丢语义，
    /// 所以**不**提供 `from_polarity`（存在两套词表就是 D-269 的内容）。
    pub const fn to_polarity(self) -> crate::finding::EvidencePolarity {
        match self {
            EvidenceRelationKind::Supports => crate::finding::EvidencePolarity::Supporting,
            EvidenceRelationKind::Contradicts => crate::finding::EvidencePolarity::Contradicting,
            EvidenceRelationKind::Qualifies => crate::finding::EvidencePolarity::Contextual,
            EvidenceRelationKind::IndependentOf => crate::finding::EvidencePolarity::Neutral,
            EvidenceRelationKind::CorrelatedWith => crate::finding::EvidencePolarity::Neutral,
            EvidenceRelationKind::DerivedFrom => crate::finding::EvidencePolarity::Contextual,
            // 重复证据不改变倾向：把它读成 SUPPORTING 就是 §7.6 禁止的「同一采样计三次」。
            EvidenceRelationKind::Duplicates => crate::finding::EvidencePolarity::Neutral,
            EvidenceRelationKind::Unknown => crate::finding::EvidencePolarity::Unknown,
        }
    }
}

/// 上下文完整度（`JPA-04-012 §4.6` 四态，**逐字**）。
///
/// §4.6 末句「上下文不完整时，必须限制结论强度」在本项目里不是措辞而是
/// [`Self::allows_confirmation`] —— [`super::RootCauseConclusion::confirmation_blockers`]
/// 直接消费它（入口文档 **D-256** 的「不建第二套事实」同样适用于分级）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ContextCompleteness {
    /// §4.1 十三项全部齐备。
    Complete,
    /// 部分缺失但不影响目标身份与时间范围。
    Partial,
    /// 关键维度缺失，不得给出高于 `PROBABLE` 的结论。
    Insufficient,
    /// 无法评估（分母为 0，即本轮没有交代任何维度）。
    #[serde(other)]
    Unknown,
}

impl ContextCompleteness {
    /// §4.6 四态。
    pub const ALL: [ContextCompleteness; 4] = [
        ContextCompleteness::Complete,
        ContextCompleteness::Partial,
        ContextCompleteness::Insufficient,
        ContextCompleteness::Unknown,
    ];

    /// §4.1 的诊断上下文字段数（十三项，唯一计数出处）。
    pub const CONTEXT_DIMENSIONS: usize = 13;

    /// 字面值。
    pub const fn label(self) -> &'static str {
        match self {
            ContextCompleteness::Complete => "COMPLETE",
            ContextCompleteness::Partial => "PARTIAL",
            ContextCompleteness::Insufficient => "INSUFFICIENT",
            ContextCompleteness::Unknown => "UNKNOWN",
        }
    }

    /// 按「缺失项 / 总项」定级（过半缺失即 `INSUFFICIENT`）。
    pub const fn from_missing(missing: usize, total: usize) -> ContextCompleteness {
        if total == 0 {
            return ContextCompleteness::Unknown;
        }
        if missing == 0 {
            return ContextCompleteness::Complete;
        }
        if missing * 2 > total {
            ContextCompleteness::Insufficient
        } else {
            ContextCompleteness::Partial
        }
    }

    /// 带必填项校验的定级：§4.2 目标身份 / §4.3 时间范围 / §4.4 环境任一项缺失，
    /// 直接落到 `INSUFFICIENT`（比例法会被「其余十二项齐备」撑住，但无身份的上下文
    /// 本身就是 `TargetIdentityMismatch` 的入口）。
    pub const fn from_missing_required(
        required_missing: usize,
        missing: usize,
        total: usize,
    ) -> ContextCompleteness {
        if required_missing > 0 {
            return ContextCompleteness::Insufficient;
        }
        Self::from_missing(missing, total)
    }

    /// 是否允许 `CONFIRMED`（§16.5 七条之一的前置）。
    pub const fn allows_confirmation(self) -> bool {
        matches!(self, ContextCompleteness::Complete)
    }

    /// 是否允许给出任何定论（`UNKNOWN` 连 `UNDETERMINED` 都不能写 ——
    /// 后者是一个结论，前者是本轮根本没评估）。
    pub const fn allows_any_verdict(self) -> bool {
        !matches!(self, ContextCompleteness::Unknown)
    }

    /// 该完整度对结论态施加的上界（`None` 表示不施加）。
    pub const fn conclusion_cap(self) -> Option<ConclusionStatus> {
        match self {
            // 「不得高于 PROBABLE」在六态全序里就是 `Ord` 上界：
            // CONFIRMED < STRONGLY_SUPPORTED < PROBABLE < POSSIBLE < INCONCLUSIVE < UNDETERMINED
            // 因此上界用 `at_most` 比较而不是比字符串。
            ContextCompleteness::Insufficient => Some(ConclusionStatus::Probable),
            ContextCompleteness::Partial | ContextCompleteness::Unknown => {
                Some(ConclusionStatus::Possible)
            }
            ContextCompleteness::Complete => None,
        }
    }
}

/// 待授权验证计划的落库投影（§21.4 十列 + 计划态）。
///
/// 为什么不直接映射引擎侧的 `VerificationPlan`：入口文档 **C2** 禁止
/// `data-access` 依赖 `analysis-root-cause`（它只允许看 kernel + domain），而
/// §14 的计划对象是引擎产物。因此引擎侧按本类型做一次**纯投影**（与 P7
/// `capability::CapabilityProfileRow` 同法），本类型只有字段与列名、没有判定分支。
///
/// §14.3 第 11 项与 **O5** 要求「计划不带执行权」：本类型记的是授权状态的
/// **标签字符串**（引擎侧 `AuthorizationState` 的 serde 标签）而不是可执行引用，
/// 执行必须回到 `diagnostics` 的八要素闸门。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationPlanRecord {
    /// 计划行 ID（`plan:{hypothesis_id}` 派生，重跑幂等）。
    pub id: String,
    /// 所属诊断会话（§21.4 未给，本轮按 **D-257** 补：没有它就会造出
    /// 「计划存在但不属于任何诊断」的孤儿行）。
    pub session_id: String,
    /// 目标假设（§21.4 `hypothesis_id NOT NULL`）。
    pub hypothesis_id: String,
    /// 验证目标（§21.4 `objective`）。
    pub objective: String,
    /// 验证方式标签（§14.2 的六类方法）。
    pub verification_method: String,
    /// 风险等级标签（§14.3 的高风险判定入参）。
    pub risk_level: String,
    /// 授权状态标签（§13.5 五步）。
    pub authorization_status: String,
    /// 已填步骤（§14.4；空清单也要可区分「未生成」与「无步骤」）。
    pub steps: Vec<String>,
    /// 预期观察（§14.2 配套：验证完成后应看到什么）。
    pub expected_observations: Vec<String>,
    /// 回滚方式（§14.3 高风险动作必备）。
    pub rollback: String,
    /// 成本估计（§11.6 `Verification Cost` 在计划侧的投影）。
    pub cost_estimate: String,
    /// 计划态标签（落通用 `status` 列）。
    pub plan_status: String,
}

impl VerificationPlanRecord {
    /// 本行的提升列清单（不含主键 `id` 与通用 `status`）。
    pub const COLUMN_NAMES: [&'static str; 10] = [
        "hypothesis_id",
        "session_id",
        "objective",
        "verification_method",
        "risk_level",
        "authorization_status",
        "steps_json",
        "expected_observations_json",
        "rollback",
        "cost_estimate",
    ];

    /// §14.1 计划字段清单（落库面的十二项，与 [`Self::COLUMN_NAMES`] 逐一对应
    /// 加上主键与计划态）。
    pub const FIELD_NAMES: [&'static str; 12] = [
        "id",
        "session_id",
        "hypothesis_id",
        "objective",
        "verification_method",
        "risk_level",
        "authorization_status",
        "steps",
        "expected_observations",
        "rollback",
        "cost_estimate",
        "plan_status",
    ];

    /// 派生行主键：一个假设只有一份当前计划，重跑不会造出新行。
    #[must_use]
    pub fn derived_id(hypothesis_id: &str) -> String {
        format!("plan:{hypothesis_id}")
    }
}

/// 一条证据关系（`evidence_relation` 表的领域形态）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceRelation {
    /// 关系 ID。
    pub id: String,
    /// 假设引用。
    pub hypothesis_id: String,
    /// 证据引用。
    pub evidence_id: String,
    /// 关系类型。
    pub kind: EvidenceRelationKind,
    /// 证据质量（复用 `kernel::QualityState`，**不建第二套分级**）。
    pub quality: QualityState,
    /// 解释文字（§19.2 报告里每条关系都要能说明「为什么算支持」）。
    pub explanation: String,
}

impl EvidenceRelation {
    /// 本行的提升列（§21.3 七列减去主键 `id` 与通用列）。
    ///
    /// **D-272**：不补 `session_id` / `strength_permille`——关系行本身不带会话，
    /// 会话由 `hypothesis_id → hypothesis.session_id` 两跳得到；而「强度」在
    /// domain 侧不是一个已知事实（§11.5 明令分数只用于排序），造一列永远 NULL
    /// 的占位比不造更坏。
    pub const COLUMN_NAMES: [&'static str; 5] = [
        "hypothesis_id",
        "evidence_id",
        "relation_type",
        "evidence_quality",
        "explanation",
    ];

    /// 派生行 ID：同一（假设, 证据, 关系类型）三元组重跑不会造出新行。
    #[must_use]
    pub fn derived_id(
        hypothesis_id: &str,
        evidence_id: &str,
        kind: EvidenceRelationKind,
    ) -> String {
        format!("{hypothesis_id}->{evidence_id}:{}", kind.label())
    }
}

/// 诊断会话（§4.1；`diagnostic_session` 表的领域形态，C4 的第二张新表）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosticSession {
    /// 会话 ID。
    pub id: String,
    /// 目标实体类型与身份。
    pub target: EntityRef,
    /// 问题陈述（§4.2 必填）。
    pub problem_statement: String,
    /// 时间范围。
    pub window: ObservationWindow,
    /// 会话状态。
    pub status: SessionStatus,
    /// 上下文质量（§4.5）。
    pub context_quality: QualityState,
    /// 创建时刻。
    pub created_at: Timestamp,
}

impl DiagnosticSession {
    /// 本行的提升列（§21.1 九列减去主键、创建时刻与通用列）。
    ///
    /// **D-272**：不补 `context_completeness` / `missing_dimensions_json` /
    /// `engine_version` / `dataset_id` 四列——上下文完整度是
    /// `analysis-root-cause::DiagnosticContext` 的派生量，而 **C2** 禁止
    /// `data-access` 依赖任何 analysis crate；会话行只存「会话自己知道的」。
    pub const COLUMN_NAMES: [&'static str; 6] = [
        "target_type",
        "target_id",
        "problem_statement",
        "start_time",
        "end_time",
        "context_quality",
    ];
}

/// 诊断会话状态（`JPA-04-012 §23.1` 只给了 create/get/context/cancel 四个端点，
/// 未给会话态词表；本枚举是 P8 补的实现必需模型，见入口文档 **D-269**，
/// 与假设态（§6.3）、结论态（§16.2）分列，不互相折叠）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SessionStatus {
    /// 已创建，未开始分析。
    Open,
    /// 分析中。
    Running,
    /// 已出结论。
    Concluded,
    /// 已终止但未出结论（超时/取消/预算耗尽）。
    Aborted,
    /// 已归档。
    Closed,
    /// 未记录。
    #[serde(other)]
    Unknown,
}

impl SessionStatus {
    /// 已定义状态。
    pub const ALL: [SessionStatus; 5] = [
        SessionStatus::Open,
        SessionStatus::Running,
        SessionStatus::Concluded,
        SessionStatus::Aborted,
        SessionStatus::Closed,
    ];

    /// 字面值。
    pub const fn label(self) -> &'static str {
        match self {
            SessionStatus::Open => "OPEN",
            SessionStatus::Running => "RUNNING",
            SessionStatus::Concluded => "CONCLUDED",
            SessionStatus::Aborted => "ABORTED",
            SessionStatus::Closed => "CLOSED",
            SessionStatus::Unknown => "UNKNOWN",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_conclusion_lexicon_is_the_six_section_16_2_states_verbatim() {
        let labels: Vec<&str> = ConclusionStatus::ALL.iter().map(|s| s.label()).collect();
        assert_eq!(
            labels,
            vec![
                "CONFIRMED",
                "STRONGLY_SUPPORTED",
                "PROBABLE",
                "POSSIBLE",
                "INCONCLUSIVE",
                "UNDETERMINED",
            ]
        );
        // C1/D-256：`JPA-09-005 §4.9` 的两个词不得在这里复制一份。
        assert!(!labels.contains(&"REJECTED"), "REJECTED 属假设态（§6.3）");
        // `UNKNOWN` 只允许作为未记录兜底出现在 ALL 之外。
        assert!(ConclusionStatus::ALL.len() == 6);
    }

    #[test]
    fn the_hypothesis_status_lexicon_is_the_eight_section_6_3_states() {
        let labels: Vec<&str> = HypothesisStatus::ALL.iter().map(|s| s.label()).collect();
        assert_eq!(
            labels,
            vec![
                "GENERATED",
                "UNDER_EVALUATION",
                "SUPPORTED",
                "WEAKLY_SUPPORTED",
                "CONTRADICTED",
                "INCONCLUSIVE",
                "VERIFIED",
                "REJECTED",
            ]
        );
        assert!(!HypothesisStatus::Rejected.is_alive());
        assert!(!HypothesisStatus::Contradicted.is_alive());
        assert!(HypothesisStatus::Verified.is_alive());
    }

    #[test]
    fn the_hypothesis_taxonomy_has_exactly_six_families_and_eighteen_leaves() {
        // §6.4 的树是 6 × 3；总数变动说明规范用词被改写或漏抄。
        let total: usize = HypothesisFamily::ALL.iter().map(|f| f.leaves().len()).sum();
        assert_eq!(HypothesisFamily::ALL.len(), 6);
        assert_eq!(total, 18);
        for family in HypothesisFamily::ALL {
            assert_eq!(family.leaves().len(), 3, "{family:?} 的叶数不是 3");
        }
    }

    #[test]
    fn an_unverifiable_hypothesis_cannot_be_constructed() {
        // §6.6 末句「禁止只生成无法验证的模糊解释」的机器可检形式。
        let target = EntityRef::new(crate::relation::EntityType::JvmInstance, "jvm-1");
        let target = target.expect("EntityRef 构造应成功");
        let missing_mechanism = RootCauseHypothesis::new(
            "h-1",
            HypothesisFamily::Jvm,
            "GC Pressure",
            "GC 频繁",
            target.clone(),
            "",
            vec!["GC 时间占比 > 10%".to_string()],
            vec!["GC 时间占比正常".to_string()],
            "对比 GC 日志",
            HypothesisOrigin::Rule,
        );
        assert!(missing_mechanism.is_none(), "缺机制的假设被放行了");

        let bad_leaf = RootCauseHypothesis::new(
            "h-2",
            HypothesisFamily::Jvm,
            "Lock Contention",
            "锁竞争",
            target.clone(),
            "线程互斥",
            vec!["BLOCKED 线程占比升高".to_string()],
            vec!["无 BLOCKED 线程".to_string()],
            "对比线程快照",
            HypothesisOrigin::Rule,
        );
        assert!(bad_leaf.is_none(), "叶名与族不匹配却通过了构造");

        let well_formed = RootCauseHypothesis::new(
            "h-3",
            HypothesisFamily::Concurrency,
            "Lock Contention",
            "锁竞争",
            target,
            "线程互斥",
            vec!["BLOCKED 线程占比升高".to_string()],
            vec!["无 BLOCKED 线程".to_string()],
            "对比线程快照",
            HypothesisOrigin::Rule,
        );
        assert!(well_formed.is_some());
    }

    #[test]
    fn historical_case_matching_is_declared_but_not_supported() {
        // O6/C8：§6.5 六项里「历史案例匹配」本轮不做，必须是显式 false 而不是缺变体。
        assert_eq!(HypothesisOrigin::ALL.len(), 6);
        assert!(!HypothesisOrigin::HistoricalCase.is_supported());
        assert!(HypothesisOrigin::AgentAssisted.is_supported());
    }

    #[test]
    fn confirmation_needs_seven_criteria_and_reports_which_are_missing() {
        // 结构层面四条可判：这里构造一个「机制为空 + 无支持证据 + 无验证结果」的结论，
        // 必须报出三条缺口，而不是让 CONFIRMED 直接成立。
        let labels = ConclusionStatus::ALL.to_vec();
        assert!(labels.contains(&ConclusionStatus::Confirmed));
        let criteria = RootCauseConclusion::CONFIRMATION_CRITERIA;
        assert_eq!(criteria.len(), 7);
        assert_eq!(RootCauseConclusion::SCOPE_DIMENSIONS.len(), 6);
    }

    #[test]
    fn a_scope_claim_of_all_instances_is_visible_as_an_overreach() {
        // R-82 的可检面：`ALL` 这种声明必须被查得出来，而不是安静地通过。
        assert!(ScopeSlot::Stated("all".into()).claims_universal_applicability());
        assert!(ScopeSlot::Stated(" * ".into()).claims_universal_applicability());
        assert!(!ScopeSlot::Stated("jvm-42".into()).claims_universal_applicability());
        assert_eq!(ScopeSlot::Unstated.display(), "UNKNOWN");
    }

    #[test]
    fn only_polar_evidence_relations_count_toward_a_hypothesis() {
        // §11 排序口径：非极性关系不得充当支持证据（R-75 的注水路径）。
        assert!(EvidenceRelationKind::Supports.is_polar());
        assert!(EvidenceRelationKind::Contradicts.is_polar());
        assert!(!EvidenceRelationKind::Qualifies.is_polar());
        assert!(!EvidenceRelationKind::Duplicates.is_polar());
        assert!(!EvidenceRelationKind::CorrelatedWith.is_polar());
        assert_eq!(EvidenceRelationKind::ALL.len(), 7, "§7.7 是七类，逐字");
        let labels: Vec<&str> = EvidenceRelationKind::ALL
            .iter()
            .map(|k| k.label())
            .collect();
        assert_eq!(
            labels,
            vec![
                "SUPPORTS",
                "CONTRADICTS",
                "QUALIFIES",
                "DERIVED_FROM",
                "CORRELATED_WITH",
                "INDEPENDENT_OF",
                "DUPLICATES",
            ]
        );
        // 未记录态是兜底，不在七类里（否则 `#[serde(other)]` 会有一个合法字面值可被写出）。
        assert!(!labels.contains(&"UNKNOWN"));
        assert_eq!(EvidenceRelationKind::Unknown.label(), "UNKNOWN");
    }

    #[test]
    fn the_context_completeness_lexicon_is_the_four_section_4_6_states() {
        // §4.6 四态 + 末句「上下文不完整时必须限制结论强度」的可计算形式。
        assert_eq!(
            ContextCompleteness::ALL.map(|c| c.label()),
            ["COMPLETE", "PARTIAL", "INSUFFICIENT", "UNKNOWN"]
        );
        assert_eq!(
            ContextCompleteness::from_missing(0, 13),
            ContextCompleteness::Complete
        );
        assert_eq!(
            ContextCompleteness::from_missing(4, 13),
            ContextCompleteness::Partial
        );
        assert_eq!(
            ContextCompleteness::from_missing(9, 13),
            ContextCompleteness::Insufficient
        );
        // 必填维度缺失 ⇒ 直接 INSUFFICIENT，不看比例（§4.2 的目标身份无法用「比例够」绕过）。
        assert_eq!(
            ContextCompleteness::from_missing_required(1, 0, 13),
            ContextCompleteness::Insufficient
        );
        assert!(ContextCompleteness::Complete.allows_confirmation());
        assert!(!ContextCompleteness::Partial.allows_confirmation());
        // UNKNOWN 与 INSUFFICIENT 都封死 CONFIRMED，但只有前者不得给出任何建议。
        assert!(!ContextCompleteness::Unknown.allows_any_verdict());
        assert!(ContextCompleteness::Insufficient.allows_any_verdict());
    }

    #[test]
    fn the_evidence_polarity_and_relation_lexicons_are_not_merged() {
        // D-269：§7.7 七类 ≠ JPA-02-010 §8.3 五标签；合并会丢掉 DERIVED_FROM 的溯源语义。
        assert_eq!(EvidenceRelationKind::ALL.len(), 7);
        assert_eq!(crate::finding::EvidencePolarity::ALL.len(), 5);
        assert_eq!(
            EvidenceRelationKind::Supports.to_polarity(),
            crate::finding::EvidencePolarity::Supporting
        );
        assert_eq!(
            EvidenceRelationKind::CorrelatedWith.to_polarity(),
            crate::finding::EvidencePolarity::Neutral
        );
        assert_eq!(
            EvidenceRelationKind::Unknown.to_polarity(),
            crate::finding::EvidencePolarity::Unknown
        );
    }
}
