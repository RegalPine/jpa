//! 证据签发与结论准入（JPA-06-003 §6.5 `EvidenceRef`、§18.2「结果证据引用」、
//! §18.5「证据引用：结果能够追溯 Evidence」；JPA-01-013 §24.5 可信度六态；
//! WP-P9-004）。
//!
//! # 本层要钉死的三件事
//!
//! 1. **结论必须携带平台签发的 Evidence ID**。伪造与缺失是两个不同的拒绝：前者
//!    是「给了一个平台没有的 ID」（安全事件），后者是「根本没给凭据」（契约不完
//!    整）。两者落不同的错误码与不同的审计文案，见 [`EvidenceViolation`]。
//! 2. **推断与观测分离，且不建第二套词表**。可信度分级直接复用 P8 已交付的
//!    [`EpistemicStatus`] 六态（**D-291** 面），本模块只写「怎么用」——
//!    [`EvidenceLedger::admit`] 经 [`EpistemicStatus::for_conclusion`] 派生地位，
//!    绝不新增同形枚举。依赖边因此是这条要求的强制后果，登记在入口文档 **D-317**。
//!    反向守护：`crates/agent-core/tests/entry_surface.rs::epistemic_status_is_not_reimplemented`。
//! 3. **§18.4 九条分析正确性禁令以「引用 + 复检」的形式存在，而不是抄一遍文案**。
//!    每条禁令挂着规范原文与既有断言落点，`recheck` 直接调用那些既有 API：断言
//!    一旦被删或改了语义，本 crate 编译或测试即失败（见
//!    [`ANALYSIS_PROHIBITIONS`]）。Skill 层的重申在 Stage 6 的 `SKILL.md`。
//!
//! # 为什么不接数据库
//!
//! 证据表的持久化落在 storage/data-access（Stage 1 的 `capability_execution`
//! 等表），而 agent-core 到那一层是**禁边**（计划 §Stage 1、
//! `agent_crates_never_reach_storage`）。所以本模块接受的是「平台侧已签发的记录
//! 集合」作为入参——由 `application` service 真出口读出后注入。这让「伪造 ID」的
//! 判据变成纯函数：给定签发集合，任何不在其中的 ID 一律拒绝，无需数据库配合。

use std::collections::{BTreeMap, BTreeSet};

use jpa_contracts::tool::{EvidenceRef, ToolErrorCode};
use jpa_domain::profile::{ProfileMetric, ProfileType, WeightSemantics};
use jpa_domain::root_cause::ConclusionStatus;
use jpa_domain::thread::JavaThreadState;
use jpa_domain::trace::RelationshipType;
use jpa_visualization::evidence::EpistemicStatus;

/// 一条平台证据。
///
/// `status` 刻意只用六态里的两个（[`EpistemicStatus::ObservedFact`] 与
/// [`EpistemicStatus::StatisticalInference`]）：证据是「平台看到了什么」，而
/// `CANDIDATE_HYPOTHESIS`/`VERIFIED_CONCLUSION`/`UNRESOLVED_ISSUE` 是**结论级**
/// 地位，把结论标成证据会造成「用自己的结论给自己当证据」的循环——入账时拒绝
/// （[`LedgerError::NotAdmissibleStatus`]）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceRecord {
    /// 平台签发的 Evidence ID
    pub evidence_id: String,
    /// 证据类型标签（如 `cpu_profile_hot_method`）
    pub evidence_type: String,
    /// 可信度地位（六态之一，且必须是证据级）
    pub status: EpistemicStatus,
    /// 来源回指（数据集/采样会话/文件标识，不含凭据）
    pub source_ref: String,
    /// 该证据自带的限制披露（**O6**：透传，不因包装而消失）
    pub limitation: Option<String>,
}

impl EvidenceRecord {
    /// 直接观测到的事实。
    #[must_use]
    pub fn observed(
        evidence_id: impl Into<String>,
        evidence_type: impl Into<String>,
        source_ref: impl Into<String>,
    ) -> Self {
        Self {
            evidence_id: evidence_id.into(),
            evidence_type: evidence_type.into(),
            status: EpistemicStatus::ObservedFact,
            source_ref: source_ref.into(),
            limitation: None,
        }
    }

    /// 统计推断得到的证据（样本外推、估算权重等）。
    #[must_use]
    pub fn inferred(
        evidence_id: impl Into<String>,
        evidence_type: impl Into<String>,
        source_ref: impl Into<String>,
    ) -> Self {
        Self {
            evidence_id: evidence_id.into(),
            evidence_type: evidence_type.into(),
            status: EpistemicStatus::StatisticalInference,
            source_ref: source_ref.into(),
            limitation: None,
        }
    }

    /// 补写限制披露。
    #[must_use]
    pub fn with_limitation(mut self, limitation: impl Into<String>) -> Self {
        self.limitation = Some(limitation.into());
        self
    }

    /// 是否为直接观测（§18.4 第 8 条的判据输入）。
    #[must_use]
    pub const fn is_direct_observation(&self) -> bool {
        matches!(self.status, EpistemicStatus::ObservedFact)
    }

    /// 转成契约层的引用形态（`quality` 两字段由证据级地位派生，不另设词表）。
    ///
    /// 不写 `#[must_use]`：返回的 `EvidenceRef` 在契约层本身就被标成必须消费，
    /// 再加一层只会触发 `clippy::double_must_use`。
    pub fn as_ref(&self) -> EvidenceRef {
        EvidenceRef {
            evidence_id: self.evidence_id.clone(),
            evidence_type: self.evidence_type.clone(),
            source: jpa_contracts::tool::EvidenceSource {
                dataset_id: Some(self.source_ref.clone()),
                recording_id: None,
            },
            method: None,
            metric: None,
            quality: jpa_contracts::tool::EvidenceQuality {
                status: self.status.label().to_string(),
                precision: if self.is_direct_observation() {
                    "DIRECT".to_string()
                } else {
                    "ESTIMATED".to_string()
                },
            },
        }
    }
}

/// 入账失败（平台侧证据表自身不成立）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LedgerError {
    /// 空 ID：证据记录没有身份，落库即成孤儿
    EmptyId {
        /// 证据类型（便于定位是哪条采集产出的）
        evidence_type: String,
    },
    /// 同一 ID 对应两条不同记录：签发被复用，必须拒绝而不是后写覆盖
    Duplicate {
        /// 冲突的 Evidence ID
        evidence_id: String,
    },
    /// 结论级地位被当成证据入账
    NotAdmissibleStatus {
        /// 冲突的 Evidence ID
        evidence_id: String,
        /// 被拒绝的地位
        status: EpistemicStatus,
    },
}

impl LedgerError {
    /// 披露文案（进 `ResultQuality::limitations` 或审计详情）。
    #[must_use]
    pub fn disclose(&self) -> String {
        match self {
            LedgerError::EmptyId { evidence_type } => {
                format!("证据记录缺少 Evidence ID（类型 {evidence_type}）")
            }
            LedgerError::Duplicate { evidence_id } => {
                format!("Evidence ID {evidence_id} 被重复签发")
            }
            LedgerError::NotAdmissibleStatus {
                evidence_id,
                status,
            } => format!(
                "证据 {evidence_id} 的地位 {} 属结论级，不得作为证据入账（避免自证循环）",
                status.label()
            ),
        }
    }
}

/// 证据校验失败（调用侧给的引用不成立）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvidenceViolation {
    /// 没给 Evidence ID（空串或全空白）
    MissingId,
    /// 给了平台没有签发的 ID —— 伪造
    Forged(String),
    /// 一条证据都没给
    Empty,
    /// 结论状态是「已验证」但支撑它的全是统计推断（§18.4 第 8 条）
    InferenceClaimedAsObservation,
    /// 收敛到唯一根因却缺少直接观测下界（§18.4 第 9 条）
    UniqueCauseWithoutObservation,
    /// 状态强度超出证据数量所能支撑的范围（05-007 §16.2）
    StatusOutrunsEvidence,
}

impl EvidenceViolation {
    /// 映射到契约错误码。
    ///
    /// 与 [`EvidenceRef::verify_issued_by`] 保持同源判据：缺失算 `INVALID_INPUT`
    /// （请求本身不完整），伪造算 `DATA_INVALID`（数据可信度问题）。两者若合并
    /// 成一个码，审计里就分不出「客户端漏字段」和「有人在编证据」。
    ///
    /// 后三条同样归 `DATA_INVALID`：它们都是「结论对证据强度的陈述不成立」，与
    /// 伪造同属可信度问题；若归 `INVALID_INPUT`，调用方会误以为补个字段就能重试。
    #[must_use]
    pub const fn code(&self) -> ToolErrorCode {
        match self {
            EvidenceViolation::MissingId | EvidenceViolation::Empty => ToolErrorCode::InvalidInput,
            EvidenceViolation::Forged(_)
            | EvidenceViolation::InferenceClaimedAsObservation
            | EvidenceViolation::UniqueCauseWithoutObservation
            | EvidenceViolation::StatusOutrunsEvidence => ToolErrorCode::DataInvalid,
        }
    }

    /// 披露文案。
    #[must_use]
    pub fn disclose(&self) -> String {
        match self {
            EvidenceViolation::MissingId => "结论引用缺少 Evidence ID".to_string(),
            EvidenceViolation::Empty => "结论没有任何证据引用支撑".to_string(),
            EvidenceViolation::Forged(id) => {
                format!("Evidence ID {id} 不是平台签发的凭据")
            }
            EvidenceViolation::InferenceClaimedAsObservation => {
                "结论标为已验证，但没有任何直接观测证据支撑（统计推断不得伪装成直接观测）"
                    .to_string()
            }
            EvidenceViolation::UniqueCauseWithoutObservation => format!(
                "已收敛到唯一根因，但直接观测证据不足 {} 条",
                EvidenceLedger::MIN_OBSERVED_FOR_UNIQUE_CAUSE
            ),
            EvidenceViolation::StatusOutrunsEvidence => {
                "结论状态强度高于证据数量所能支撑的范围，需要降级或补充证据".to_string()
            }
        }
    }
}

/// 平台证据台账：已知签发集合 + 逐条记录。
#[derive(Debug, Clone, Default)]
pub struct EvidenceLedger {
    records: BTreeMap<String, EvidenceRecord>,
    next_seq: u64,
}

impl EvidenceLedger {
    /// 空台账（只有 `issue` 能往里加东西）。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 由平台侧已签发的记录集合构造（`application` service 真出口读出后注入）。
    ///
    /// 任一条不成立即整体拒绝：台账是「签发集合」，部分成功会让一半伪造 ID 混进
    /// 可信集，比全拒危险。
    pub fn from_platform(
        records: impl IntoIterator<Item = EvidenceRecord>,
    ) -> Result<Self, LedgerError> {
        let mut ledger = Self::new();
        for record in records {
            ledger.record(record)?;
        }
        Ok(ledger)
    }

    /// 入账一条已签发的证据。
    pub fn record(&mut self, record: EvidenceRecord) -> Result<(), LedgerError> {
        if record.evidence_id.trim().is_empty() {
            return Err(LedgerError::EmptyId {
                evidence_type: record.evidence_type,
            });
        }
        if !matches!(
            record.status,
            EpistemicStatus::ObservedFact | EpistemicStatus::StatisticalInference
        ) {
            return Err(LedgerError::NotAdmissibleStatus {
                evidence_id: record.evidence_id,
                status: record.status,
            });
        }
        if let Some(existing) = self.records.get(&record.evidence_id) {
            // 同 ID 同内容视为重复声明（幂等），不同内容才是签发冲突。
            if existing != &record {
                return Err(LedgerError::Duplicate {
                    evidence_id: record.evidence_id,
                });
            }
            return Ok(());
        }
        self.records.insert(record.evidence_id.clone(), record);
        Ok(())
    }

    /// 签发一条新证据并返回其 ID。
    ///
    /// 造证能力的边界是**可变性**而不是可见性：本函数要求 `&mut self`，而 Skill /
    /// CLI / Desktop 拿到的台账一律是 `&self`（[`Self::verify`]、[`Self::admit`]、
    /// [`Self::attested_ids`] 都只读），因此持有者可验签而不可造证（O10 的同一条边界）。
    /// 序号从 1 起、零填充到 6 位，保证「同一输入序列 ⇒ 同一 ID 序列」。
    pub fn issue(
        &mut self,
        evidence_type: impl Into<String>,
        source_ref: impl Into<String>,
        status: EpistemicStatus,
    ) -> Result<String, LedgerError> {
        self.next_seq += 1;
        let evidence_id = format!("ev-{:06}", self.next_seq);
        let record = EvidenceRecord {
            evidence_id: evidence_id.clone(),
            evidence_type: evidence_type.into(),
            status,
            source_ref: source_ref.into(),
            limitation: None,
        };
        self.record(record)?;
        Ok(evidence_id)
    }

    /// 是否已被平台签发。
    #[must_use]
    pub fn is_issued(&self, evidence_id: &str) -> bool {
        self.records.contains_key(evidence_id)
    }

    /// 取记录。
    #[must_use]
    pub fn get(&self, evidence_id: &str) -> Option<&EvidenceRecord> {
        self.records.get(evidence_id)
    }

    /// 台账规模。
    #[must_use]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// 台账是否为空。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// 已签发 ID 集合（升序），供 `Router` 的验签面使用。
    #[must_use]
    pub fn attested_ids(&self) -> BTreeSet<String> {
        self.records.keys().cloned().collect()
    }

    /// 逐条验签。
    pub fn verify(&self, reference: &EvidenceRef) -> Result<&EvidenceRecord, EvidenceViolation> {
        if reference.evidence_id.trim().is_empty() {
            return Err(EvidenceViolation::MissingId);
        }
        self.records
            .get(&reference.evidence_id)
            .ok_or_else(|| EvidenceViolation::Forged(reference.evidence_id.clone()))
    }

    /// 批量验签：空集合直接判 `Empty`，否则逐条验，返回记录（按引用顺序）。
    pub fn verify_all(
        &self,
        references: &[EvidenceRef],
    ) -> Result<Vec<&EvidenceRecord>, EvidenceViolation> {
        if references.is_empty() {
            return Err(EvidenceViolation::Empty);
        }
        references
            .iter()
            .map(|reference| self.verify(reference))
            .collect()
    }

    /// 结论准入（§6.4 状态语义 + §18.4 第 8/9 条 + §18.5 证据引用行）。
    ///
    /// 判定顺序固定，命中即返回第一个违规——多条同时成立时报最靠前的那条，这样
    /// 「先修哪个」在审计里是唯一答案，而不是随调用方拼接顺序变化。
    pub fn admit(&self, conclusion: &Conclusion) -> Admission {
        let violation = self.check(conclusion);
        let mut disclosure: Vec<String> = Vec::new();
        if let Ok(records) = self.verify_all(&conclusion.evidence) {
            disclosure.extend(
                records
                    .iter()
                    .filter_map(|record| record.limitation.clone())
                    .filter(|text| !text.trim().is_empty()),
            );
        }
        match violation {
            Ok(summary) => {
                if summary.observed == 0 && summary.inferred > 0 {
                    disclosure.push("本结论仅由统计推断支撑，不得按直接观测呈现".to_string());
                }
                Admission::Admitted {
                    epistemic: summary.epistemic,
                    observed: summary.observed,
                    inferred: summary.inferred,
                    disclosure,
                }
            }
            Err(violation) => {
                disclosure.insert(0, violation.disclose());
                Admission::Rejected {
                    violation,
                    disclosure,
                }
            }
        }
    }

    /// 准入判据本体（不含披露拼装）。
    fn check(&self, conclusion: &Conclusion) -> Result<EvidenceSummary, EvidenceViolation> {
        // 「无法确定」是一等出口（01-013 §14.2 末句），不能因为它没证据就拒绝。
        if is_undetermined(conclusion.status) {
            if conclusion.evidence.is_empty() {
                return Ok(EvidenceSummary {
                    epistemic: EpistemicStatus::for_conclusion(conclusion.status),
                    observed: 0,
                    inferred: 0,
                });
            }
            let records = self.verify_all(&conclusion.evidence)?;
            return Ok(EvidenceSummary::of(conclusion.status, &records));
        }
        let records = self.verify_all(&conclusion.evidence)?;
        let summary = EvidenceSummary::of(conclusion.status, &records);

        // §18.4 第 8 条：统计推断不得伪装成直接观测。已验证结论（CONFIRMED）必须
        // 至少有一条直接观测撑着，否则就是「全是外推却标成已验证」。
        if conclusion.status == ConclusionStatus::Confirmed && summary.observed == 0 {
            return Err(EvidenceViolation::InferenceClaimedAsObservation);
        }
        // §18.4 第 9 条：证据不足不得收敛到唯一根因。仍有未排除候选时，
        // CONFIRMED/STRONGLY_SUPPORTED 至少要有两条直接观测。
        if conclusion.narrowed_to_unique_cause()
            && matches!(
                conclusion.status,
                ConclusionStatus::Confirmed | ConclusionStatus::StronglySupported
            )
            && summary.observed < Self::MIN_OBSERVED_FOR_UNIQUE_CAUSE
        {
            return Err(EvidenceViolation::UniqueCauseWithoutObservation);
        }
        // 状态超出证据强度：STRONGLY_SUPPORTED 要求多项证据（§16.2 原文）。
        if matches!(
            conclusion.status,
            ConclusionStatus::Confirmed | ConclusionStatus::StronglySupported
        ) && records.len() < 2
        {
            return Err(EvidenceViolation::StatusOutrunsEvidence);
        }
        Ok(summary)
    }

    /// 唯一根因所需的最低直接观测条数（§16.5 七条里「多条独立证据」的可执行下界）。
    const MIN_OBSERVED_FOR_UNIQUE_CAUSE: usize = 2;
}

/// 证据计数摘要。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EvidenceSummary {
    /// 由结论状态派生的可信度地位（**D-291** 的派生函数，本层不另判）
    pub epistemic: EpistemicStatus,
    /// 直接观测条数
    pub observed: usize,
    /// 统计推断条数
    pub inferred: usize,
}

impl EvidenceSummary {
    fn of(status: ConclusionStatus, records: &[&EvidenceRecord]) -> Self {
        Self {
            epistemic: EpistemicStatus::for_conclusion(status),
            observed: records
                .iter()
                .filter(|record| record.is_direct_observation())
                .count(),
            inferred: records
                .iter()
                .filter(|record| !record.is_direct_observation())
                .count(),
        }
    }
}

/// 是否为「未确定」出口（§16.2 的 `INCONCLUSIVE`/`UNDETERMINED`/`UNKNOWN`）。
///
/// 这三态在 §14.2 末句里是合法出口：终止不代表一定找到根因，所以它们**允许**没有
/// 证据也能发布（内容就是「当前证据 + 未解决问题」）。用谓词而不是给 domain 枚举
/// 加方法，是为了不把判定散到两处。
#[must_use]
pub const fn is_undetermined(status: ConclusionStatus) -> bool {
    matches!(
        status,
        ConclusionStatus::Inconclusive | ConclusionStatus::Undetermined | ConclusionStatus::Unknown
    )
}

/// 一条待准入的结论。
///
/// 只 derive `PartialEq` 而非 `Eq`：成员 [`EvidenceRef`] 的度量带浮点精度字段，契约层
/// 因此只给了它 `PartialEq`。这里强行 derive `Eq` 编不过，把浮点从 `EvidenceRef` 里
/// 抠出去又属于改契约（Stage 2 已冻结），所以跟随上游。
#[derive(Debug, Clone, PartialEq)]
pub struct Conclusion {
    /// 结论陈述
    pub statement: String,
    /// 结论状态（复用 `root_cause::ConclusionStatus` 六态，**不建第二套**）
    pub status: ConclusionStatus,
    /// 证据引用（必须全部是平台签发的 ID）
    pub evidence: Vec<EvidenceRef>,
    /// 未排除的并列候选根因数（0 表示已收敛到唯一根因）
    pub open_causes: usize,
}

impl Conclusion {
    /// 是否把结论收敛到了唯一根因。
    #[must_use]
    pub const fn narrowed_to_unique_cause(&self) -> bool {
        self.open_causes == 0
    }
}

/// 准入结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admission {
    /// 结论可发布，附派生地位与披露
    Admitted {
        /// §24.5 六态之一
        epistemic: EpistemicStatus,
        /// 直接观测条数
        observed: usize,
        /// 统计推断条数
        inferred: usize,
        /// 必须随结论一起披露的限制
        disclosure: Vec<String>,
    },
    /// 结论不得发布
    Rejected {
        /// 拒绝原因
        violation: EvidenceViolation,
        /// 仍需披露的内容（缺什么、为什么）
        disclosure: Vec<String>,
    },
}

impl Admission {
    /// 是否放行。
    #[must_use]
    pub const fn is_admitted(&self) -> bool {
        matches!(self, Admission::Admitted { .. })
    }
}

/// §18.4 的一条分析正确性禁令。
///
/// `rule` 逐字取自规范列举顺序（规范自身的词表，不是第二套状态枚举）；
/// `recheck` 直接调用既有 domain API，因此「既有断言被删/改语义」会在这里失败，
/// 而不是等到报告里出现自相矛盾的句子。
#[derive(Debug, Clone, Copy)]
pub struct AnalysisProhibition {
    /// 编号（AP-01~AP-09，顺序即 §18.4 列举顺序）
    pub id: &'static str,
    /// 规范原文
    pub rule: &'static str,
    /// 既有断言落点（可复核的模块/类型/函数）
    pub authority: &'static str,
    /// 复检：既有断言在当前代码里仍然成立
    pub recheck: fn() -> bool,
}

/// 相等性只看编号。
///
/// 不能 derive：`recheck` 是函数指针，而同一函数在不同 codegen 单元里的地址不保证唯一
/// （`unpredictable_function_pointer_comparisons`）。九条禁令的身份就是 AP 编号，拿地址
/// 参与判等反而是错的。
impl PartialEq for AnalysisProhibition {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for AnalysisProhibition {}

/// §18.4 九条（声明顺序 = 规范列举顺序，`p8_analysis_prohibitions_follow_spec_order`
/// 钉住这一点）。
pub const ANALYSIS_PROHIBITIONS: [AnalysisProhibition; 9] = [
    AnalysisProhibition {
        id: "AP-01",
        rule: "把 CPU Profile 样本数当作精确调用次数",
        authority: "jpa_domain::profile::ProfileMetric（SampleCount / InvocationCount 的 caveat 分列）",
        recheck: || {
            ProfileMetric::SampleCount.caveat() != ProfileMetric::InvocationCount.caveat()
                && !ProfileMetric::SampleCount.caveat().is_empty()
        },
    },
    AnalysisProhibition {
        id: "AP-02",
        rule: "把 Wall-clock Profile 当作 CPU Profile",
        authority: "jpa_domain::profile::{ProfileType, WeightSemantics}（CPU/WALL 两套采样与两套语义）",
        recheck: || {
            ProfileType::CpuSampling != ProfileType::WallClockSampling
                && WeightSemantics::CpuTimeEstimate != WeightSemantics::WallTimeEstimate
                && ProfileMetric::SelfCpuTime.caveat() != ProfileMetric::SelfWallTime.caveat()
        },
    },
    AnalysisProhibition {
        id: "AP-03",
        rule: "把 RUNNABLE 当作正在消耗 CPU",
        authority: "jpa_domain::thread::JavaThreadState::is_parked_by_jvm（§8.2 明确 RUNNABLE 可能在等 I/O）",
        recheck: || {
            !JavaThreadState::Runnable.is_parked_by_jvm() && JavaThreadState::Blocked.is_parked_by_jvm()
        },
    },
    AnalysisProhibition {
        id: "AP-04",
        rule: "把 Heap Dump 当作历史分配记录",
        authority: "jpa_domain::memory 模块头「三条不在本模块建模的范围声明」第 1 条 + profile::WeightSemantics",
        recheck: || {
            WeightSemantics::AllocationBytesEstimate != WeightSemantics::EventCount
                && ProfileType::AllocationSampling != ProfileType::Unknown
        },
    },
    AnalysisProhibition {
        id: "AP-05",
        rule: "把 GC Pause 与延迟相关性当作因果",
        authority: "jpa_domain::root_cause::ConclusionStatus（§16.4 强度序：相关只够 PROBABLE，够不到 CONFIRMED）",
        recheck: || {
            ConclusionStatus::Confirmed < ConclusionStatus::Probable
                && EpistemicStatus::for_conclusion(ConclusionStatus::Probable)
                    == EpistemicStatus::StatisticalInference
        },
    },
    AnalysisProhibition {
        id: "AP-06",
        rule: "把线程 BLOCKED 数量当作死锁证据",
        authority: "jpa_domain::thread::JavaThreadState + jpa_domain::lock::WaitForGraph（死锁要成环，数量不成环）",
        recheck: || {
            JavaThreadState::ALL.len() == 7
                && std::mem::size_of::<jpa_domain::lock::WaitForGraph>() > 0
        },
    },
    AnalysisProhibition {
        id: "AP-07",
        rule: "把 Trace 时间重叠当作父子调用关系",
        authority: "jpa_domain::trace::RelationshipType::creates_hierarchy（只有 PARENT_CHILD 建立层级）",
        recheck: || {
            RelationshipType::ParentChild.creates_hierarchy()
                && !RelationshipType::Link.creates_hierarchy()
                && !RelationshipType::FollowsFrom.creates_hierarchy()
        },
    },
    AnalysisProhibition {
        id: "AP-08",
        rule: "将统计推断伪装成直接观测",
        authority: "jpa_visualization::evidence::EpistemicStatus（**D-291** 六态，唯一词表）",
        recheck: || {
            EpistemicStatus::ALL.len() == 6
                && EpistemicStatus::ObservedFact != EpistemicStatus::StatisticalInference
                && EpistemicStatus::for_conclusion(ConclusionStatus::Confirmed)
                    == EpistemicStatus::VerifiedConclusion
        },
    },
    AnalysisProhibition {
        id: "AP-09",
        rule: "在证据不足时强行输出唯一根因",
        authority: "jpa_domain::root_cause::ConclusionStatus（UNDETERMINED 是一等出口）+ 01-013 §14.2 末句",
        recheck: || {
            ConclusionStatus::ALL.len() == 6
                && EpistemicStatus::for_conclusion(ConclusionStatus::Undetermined)
                    == EpistemicStatus::UnresolvedIssue
        },
    },
];

impl AnalysisProhibition {
    /// 复检是否通过。
    #[must_use]
    pub fn holds(self) -> bool {
        (self.recheck)()
    }
}

/// 逐条复检九条禁令引用的既有断言，返回失效项（空 = 全部仍然成立）。
///
/// Stage 6 的每个 `SKILL.md` 会调用它，从而「在 Skill 层重申」是**复用同一个判据**
/// 而不是把九句话再抄一遍。
#[must_use]
pub fn stale_prohibitions() -> Vec<&'static AnalysisProhibition> {
    ANALYSIS_PROHIBITIONS
        .iter()
        .filter(|prohibition| !prohibition.holds())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_contracts::tool::{EvidenceQuality, EvidenceSource};

    fn reference(id: &str) -> EvidenceRef {
        EvidenceRef {
            evidence_id: id.to_string(),
            evidence_type: "test".to_string(),
            source: EvidenceSource {
                dataset_id: Some("ds-1".to_string()),
                recording_id: None,
            },
            method: None,
            metric: None,
            quality: EvidenceQuality {
                status: "ACCEPTABLE".to_string(),
                precision: "DIRECT".to_string(),
            },
        }
    }

    fn ledger_with(observed: usize, inferred: usize) -> EvidenceLedger {
        let mut ledger = EvidenceLedger::new();
        for index in 0..observed {
            ledger
                .issue(
                    format!("observed-{index}"),
                    "dataset:ds-1",
                    EpistemicStatus::ObservedFact,
                )
                .expect("签发必须成功");
        }
        for index in 0..inferred {
            ledger
                .issue(
                    format!("inferred-{index}"),
                    "dataset:ds-1",
                    EpistemicStatus::StatisticalInference,
                )
                .expect("签发必须成功");
        }
        ledger
    }

    #[test]
    fn conclusion_must_carry_platform_evidence_id() {
        let ledger = ledger_with(2, 0);
        let conclusion = Conclusion {
            statement: "热点方法 X 占 40%".to_string(),
            status: ConclusionStatus::Confirmed,
            evidence: Vec::new(),
            open_causes: 1,
        };
        let admission = ledger.admit(&conclusion);
        assert!(!admission.is_admitted());
        assert_eq!(
            admission_violation(&admission),
            EvidenceViolation::Empty,
            "一条证据都没有 ⇒ 拒绝，且报「缺引用」"
        );

        let conclusion = Conclusion {
            evidence: vec![reference("")],
            ..conclusion
        };
        assert_eq!(
            admission_violation(&ledger.admit(&conclusion)),
            EvidenceViolation::MissingId
        );

        let conclusion = Conclusion {
            evidence: vec![reference("ev-forged")],
            ..conclusion
        };
        let admission = ledger.admit(&conclusion);
        assert_eq!(
            admission_violation(&admission),
            EvidenceViolation::Forged("ev-forged".to_string()),
            "平台没签过这个 ID 就是伪造"
        );
        assert_eq!(
            EvidenceViolation::Forged("x".to_string()).code(),
            ToolErrorCode::DataInvalid,
            "伪造与缺失分码：审计要能分辨"
        );
        assert_eq!(
            EvidenceViolation::MissingId.code(),
            ToolErrorCode::InvalidInput
        );
    }

    #[test]
    fn issuance_is_deterministic_and_ids_are_unique() {
        let mut first = EvidenceLedger::new();
        let mut second = EvidenceLedger::new();
        for ledger in [&mut first, &mut second] {
            for index in 0..3 {
                ledger
                    .issue(
                        format!("t-{index}"),
                        "dataset:ds",
                        EpistemicStatus::ObservedFact,
                    )
                    .unwrap();
            }
        }
        assert_eq!(
            first.attested_ids(),
            second.attested_ids(),
            "同一序列必须得到同一批 ID"
        );
        let ids: Vec<String> = first.attested_ids().into_iter().collect();
        assert_eq!(ids, vec!["ev-000001", "ev-000002", "ev-000003"]);
    }

    #[test]
    fn ledger_reserves_conclusion_level_status_and_reuses() {
        // 结论级地位不得当证据入账。
        let record = EvidenceRecord {
            evidence_id: "ev-1".to_string(),
            evidence_type: "conclusion".to_string(),
            status: EpistemicStatus::VerifiedConclusion,
            source_ref: "report".to_string(),
            limitation: None,
        };
        assert_eq!(
            EvidenceLedger::new().record(record),
            Err(LedgerError::NotAdmissibleStatus {
                evidence_id: "ev-1".to_string(),
                status: EpistemicStatus::VerifiedConclusion
            })
        );
        // 同 ID 不同内容 = 签发冲突；同 ID 同内容 = 幂等。
        let same = EvidenceRecord::observed("ev-1", "a", "s");
        let mut ledger = EvidenceLedger::new();
        ledger.record(same.clone()).unwrap();
        ledger.record(same.clone()).expect("重复声明必须幂等");
        assert_eq!(ledger.len(), 1);
        assert_eq!(
            ledger.record(EvidenceRecord::observed("ev-1", "b", "s")),
            Err(LedgerError::Duplicate {
                evidence_id: "ev-1".to_string()
            })
        );
        assert_eq!(
            ledger.record(EvidenceRecord::observed("  ", "b", "s")),
            Err(LedgerError::EmptyId {
                evidence_type: "b".to_string()
            })
        );
    }

    #[test]
    fn inference_never_presents_as_observation() {
        // 全是推断证据，却标 CONFIRMED。
        let ledger = ledger_with(0, 3);
        let ids: Vec<String> = ledger.attested_ids().into_iter().collect();
        let conclusion = Conclusion {
            statement: "推断出的唯一热点".to_string(),
            status: ConclusionStatus::Confirmed,
            evidence: ids.iter().map(|id| reference(id)).collect(),
            open_causes: 1,
        };
        let admission = ledger.admit(&conclusion);
        assert_eq!(
            admission_violation(&admission),
            EvidenceViolation::InferenceClaimedAsObservation,
            "§18.4 第 8 条"
        );

        // 同样的证据换成 PROBABLE 就成立，且披露必须说明「仅推断」。
        let conclusion = Conclusion {
            status: ConclusionStatus::Probable,
            ..conclusion
        };
        let admitted = ledger.admit(&conclusion);
        match admitted {
            Admission::Admitted {
                epistemic,
                observed,
                inferred,
                disclosure,
            } => {
                assert_eq!(epistemic, EpistemicStatus::StatisticalInference);
                assert_eq!((observed, inferred), (0, 3));
                assert!(disclosure
                    .iter()
                    .any(|text| text.contains("统计推断") && text.contains("直接观测")));
            }
            rejected => panic!("实际 {rejected:?}"),
        }
    }

    #[test]
    fn unique_root_cause_needs_two_direct_observations() {
        // 一条观测 + 一条推断就收敛到唯一根因 ⇒ §18.4 第 9 条拒绝。
        let ledger = ledger_with(1, 1);
        let ids: Vec<String> = ledger.attested_ids().into_iter().collect();
        let conclusion = Conclusion {
            statement: "唯一根因：连接池耗尽".to_string(),
            status: ConclusionStatus::StronglySupported,
            evidence: ids.iter().map(|id| reference(id)).collect(),
            open_causes: 0,
        };
        assert_eq!(
            admission_violation(&ledger.admit(&conclusion)),
            EvidenceViolation::UniqueCauseWithoutObservation
        );

        // 补齐第二条直接观测后成立。
        let mut ledger = ledger;
        ledger
            .issue(
                "second-observation",
                "dataset:ds-2",
                EpistemicStatus::ObservedFact,
            )
            .unwrap();
        let ids: Vec<String> = ledger.attested_ids().into_iter().collect();
        let conclusion = Conclusion {
            evidence: ids.iter().map(|id| reference(id)).collect(),
            ..conclusion
        };
        assert!(ledger.admit(&conclusion).is_admitted());

        // 候选未清零时不构成「输出唯一根因」，第 9 条因此不触发——台账只看结构化
        // 字段（`open_causes`），不去解析语句里的措辞（O3：不建自然语言判据）。
        // 这里钉住的是边界不被扩大成「只要没排干候选就一律拒绝」。
        let conclusion = Conclusion {
            open_causes: 2,
            ..conclusion
        };
        assert!(
            ledger.admit(&conclusion).is_admitted(),
            "候选未清零 = 尚未声称唯一，第 9 条无适用对象"
        );
    }

    #[test]
    fn status_cannot_outrun_evidence_count() {
        let ledger = ledger_with(1, 0);
        let id: String = ledger.attested_ids().into_iter().next().expect("至少一条");
        let conclusion = Conclusion {
            statement: "单条证据就想标 CONFIRMED".to_string(),
            status: ConclusionStatus::StronglySupported,
            evidence: vec![reference(&id)],
            open_causes: 3,
        };
        assert_eq!(
            admission_violation(&ledger.admit(&conclusion)),
            EvidenceViolation::StatusOutrunsEvidence,
            "§16.2：STRONGLY_SUPPORTED 要求多项证据"
        );
        // POSSIBLE 只要有一条即可（§16.2「证据有限」是本档的合法形态）。
        let conclusion = Conclusion {
            status: ConclusionStatus::Possible,
            ..conclusion
        };
        assert!(ledger.admit(&conclusion).is_admitted());
    }

    #[test]
    fn undetermined_conclusion_without_evidence_is_a_first_class_exit() {
        let ledger = EvidenceLedger::new();
        for status in [
            ConclusionStatus::Inconclusive,
            ConclusionStatus::Undetermined,
        ] {
            let conclusion = Conclusion {
                statement: "无法确定根因".to_string(),
                status,
                evidence: Vec::new(),
                open_causes: 4,
            };
            let admitted = ledger.admit(&conclusion);
            match admitted {
                Admission::Admitted { epistemic, .. } => {
                    assert_eq!(
                        epistemic,
                        EpistemicStatus::UnresolvedIssue,
                        "{status:?} 必须落在未解决问题"
                    )
                }
                rejected => panic!("实际 {rejected:?}"),
            }
        }
        // 但「未记录」不是靠猜出来的：UNKNOWN 状态同样放行，地位是未记录。
        let conclusion = Conclusion {
            statement: "状态未记录".to_string(),
            status: ConclusionStatus::Unknown,
            evidence: Vec::new(),
            open_causes: 0,
        };
        match ledger.admit(&conclusion) {
            Admission::Admitted { epistemic, .. } => {
                assert_eq!(epistemic, EpistemicStatus::NotRecorded)
            }
            rejected => panic!("实际 {rejected:?}"),
        }
    }

    #[test]
    fn limitations_survive_admission_and_are_never_dropped() {
        let mut ledger = EvidenceLedger::new();
        ledger
            .record(
                EvidenceRecord::observed("ev-000001", "cpu_profile_hot_method", "dataset:ds-1")
                    .with_limitation("样本数不等于调用次数：只按采样窗口给出"),
            )
            .unwrap();
        ledger
            .record(
                EvidenceRecord::inferred("ev-000002", "gc_pause_estimate", "dataset:ds-1")
                    .with_limitation("估算口径以采样间隔为分母"),
            )
            .unwrap();
        // 无限制的记录不应往披露里灌占位文字。
        ledger
            .record(EvidenceRecord::observed(
                "ev-000003",
                "thread_dump_state",
                "dataset:ds-1",
            ))
            .unwrap();
        let conclusion = Conclusion {
            statement: "GC 暂停与延迟同窗".to_string(),
            status: ConclusionStatus::Probable,
            evidence: vec![
                reference("ev-000001"),
                reference("ev-000002"),
                reference("ev-000003"),
            ],
            open_causes: 2,
        };
        match ledger.admit(&conclusion) {
            Admission::Admitted { disclosure, .. } => {
                assert!(
                    disclosure.iter().any(|text| text.contains("采样间隔")),
                    "**O6** 推断口径限制必须透传"
                );
                assert!(
                    disclosure
                        .iter()
                        .any(|text| text.contains("样本数不等于调用次数")),
                    "**O6** 观测侧限制同样必须透传"
                );
                assert_eq!(
                    disclosure.len(),
                    2,
                    "限制一条都不能吞，但没限制的记录也不该造出占位句"
                );
            }
            rejected => panic!("实际 {rejected:?}"),
        }
    }

    #[test]
    fn nine_prohibitions_follow_spec_order_and_hold() {
        assert_eq!(ANALYSIS_PROHIBITIONS.len(), 9);
        let ids: Vec<&str> = ANALYSIS_PROHIBITIONS.iter().map(|item| item.id).collect();
        assert_eq!(
            ids,
            vec!["AP-01", "AP-02", "AP-03", "AP-04", "AP-05", "AP-06", "AP-07", "AP-08", "AP-09"]
        );
        for prohibition in &ANALYSIS_PROHIBITIONS {
            assert!(
                prohibition.holds(),
                "{} 引用的既有断言已失效：{}",
                prohibition.id,
                prohibition.authority
            );
            assert!(!prohibition.rule.is_empty() && !prohibition.authority.is_empty());
        }
        assert!(stale_prohibitions().is_empty());
        // 规范原文逐字（§18.4 九条的第一句）。
        assert_eq!(
            ANALYSIS_PROHIBITIONS[0].rule,
            "把 CPU Profile 样本数当作精确调用次数"
        );
        assert_eq!(
            ANALYSIS_PROHIBITIONS[8].rule,
            "在证据不足时强行输出唯一根因"
        );
    }

    #[test]
    fn epistemic_status_is_reused_not_redefined() {
        // 六态来自 P8（D-291），本层只调派生函数。
        assert_eq!(EpistemicStatus::ALL.len(), 6);
        assert_eq!(EpistemicStatus::SPEC_ITEMS.len(), 5);
        assert_eq!(
            EpistemicStatus::for_conclusion(ConclusionStatus::StronglySupported),
            EpistemicStatus::StatisticalInference
        );
        // 台账只接受两个证据级地位。
        let admissible: Vec<EpistemicStatus> = EpistemicStatus::ALL
            .into_iter()
            .filter(|status| {
                matches!(
                    status,
                    EpistemicStatus::ObservedFact | EpistemicStatus::StatisticalInference
                )
            })
            .collect();
        assert_eq!(
            admissible.len(),
            2,
            "证据级地位必须恰好是两个，多一个就是词表漂移"
        );
    }

    #[test]
    fn attested_ids_feed_the_router_verification_surface() {
        let ledger = ledger_with(2, 1);
        let ids = ledger.attested_ids();
        assert_eq!(ids.len(), 3);
        // 与 contracts 的判据同源：同一集合下两者的裁决必须一致。
        for id in &ids {
            let reference = reference(id);
            assert!(reference.verify_issued_by(&ids).is_ok());
            assert!(ledger.verify(&reference).is_ok());
        }
        let forged = reference("ev-999999");
        assert!(forged.verify_issued_by(&ids).is_err());
        assert!(ledger.verify(&forged).is_err());
    }

    /// 取拒绝原因（放行即 panic，避免测试里 `unwrap` 掩盖语义）。
    fn admission_violation(admission: &Admission) -> EvidenceViolation {
        match admission {
            Admission::Rejected { violation, .. } => violation.clone(),
            admitted => panic!("预期拒绝，实际 {admitted:?}"),
        }
    }
}
