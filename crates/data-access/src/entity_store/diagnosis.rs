//! P8 异常检测与根因分析本体 → 元数据表行的双向映射
//! （WP-P8-001~012，JPA-04-011 §24.1~§24.4、JPA-04-012 §21.1~§21.5）。
//!
//! 与 [`super::metric`]、[`super::lock`]、[`super::diagnostic`]、[`super::capability`]
//! 同一形态，共 **九则** `impl EntityMapping`——这是 P8 全部「有表的领域对象」，
//! 一张表一则，不多不少：
//!
//! | # | 领域类型 | 表 | 建表方式 |
//! |---|---|---|---|
//! | 1 | `PerformanceBaseline` | `performance_baseline` | v2 新建（§24.1） |
//! | 2 | `DetectionRun` | `detection_run` | v2 新建（§24.2） |
//! | 3 | `PerformanceAnomaly` | `performance_anomaly` | v2 新建（§24.3） |
//! | 4 | `AnomalyEvidence` | `anomaly_evidence` | v2 新建（§24.4） |
//! | 5 | `DiagnosticSession` | `diagnostic_session` | v2 新建（§21.1） |
//! | 6 | `EvidenceRelation` | `evidence_relation` | v2 新建（§21.3） |
//! | 7 | `RootCauseHypothesis` | `hypothesis` | **C4** 复用 + 加列（§21.2） |
//! | 8 | `RootCauseConclusion` | `conclusion` | **C4** 复用 + 加列（§21.5） |
//! | 9 | `VerificationPlanRecord` | `verification_plan` | **C4** 复用 + 加列（§21.4） |
//!
//! # 三张「复用表」为什么映射在 domain 类型上而不是引擎类型上
//!
//! **C2** 规定 `data-access` 不得依赖任何 analysis crate（否则 `analysis-anomaly`
//! 与 `analysis-root-cause` 会通过仓储层反向连通，架构守护 `analysis_crates_do_not_
//! reach_each_other_or_the_parser_layer` 形同虚设）。因此：
//!
//! - 假设与结论直接映射 `jpa_domain::root_cause::*`——它们本来就落在 `domain`
//!   （**C2** 的第一半：异常检测结果与根因本体都住 domain）；
//! - 验证计划映射 [`jpa_domain::root_cause::VerificationPlanRecord`]，它是引擎侧
//!   `VerificationPlan` 的**落库投影**（与 P7 [`super::capability`] 的
//!   `CapabilityProfileRow` 同法）。投影只搬可判真伪的文本与标签，不把
//!   `AuthorizationGrant` 这类引擎对象塞进 `metadata_json`——那会让读回来的行
//!   需要一个引擎才能解释。
//!
//! # 三条承重的落库裁定（写在代码看得见的地方）
//!
//! 1. **`conclusion.confidence_level` 承载 §16.2 六态**（**C1/D-256**）：
//!    词表唯一出处是 `JPA-04-012 §16.2`，**不新建 `conclusion_status` 列**，
//!    于是通用 `status` 列对结论行恒为 NULL。反向守护在
//!    `crates/storage/src/sqlite/migration.rs::v2_delta_is_exactly_the_p8_wiring`
//!    （目录里出现 `conclusion_status` 即判红）与本文件的写回对账用例。
//! 2. **提升列的值只能由领域层现算**：`deviation` 走
//!    [`jpa_domain::anomaly::PerformanceAnomaly::deviation`]、`expected_value` 走
//!    [`jpa_domain::anomaly::ExpectedRange::representative`]、`conclusive` 走
//!    [`jpa_domain::root_cause::ConclusionStatus::is_conclusive`]、
//!    `root_cause_entity_id` 走
//!    [`jpa_domain::root_cause::RootCauseConclusion::root_cause_entity_id`]。
//!    本层一律不调件、不比大小、不复算阈值——映射层自己算一遍就是第二套事实。
//! 3. **没有来源的既有列留 NULL，不编值**：`hypothesis.finding_id` /
//!    `hypothesis.root_cause` / `conclusion.statement` 三列属 P1 期「Finding 派生
//!    假设」的旧路径，§6.2 / §16.1 的新本体里没有对应字段（**D-272** 的同一纪律）。
//!    伪造一个 Finding 号会让「假设属于哪次诊断」出现两条互相矛盾的路径。
//!
//! # 与 `migration.rs` 的列对账
//!
//! 每则映射的列清单来自领域类型上的 `COLUMN_NAMES`（唯一清单），
//! `tests/entity_store.rs` 拿 `jpa_storage::declared_columns(TABLE)` 逐列对账：
//! 清单里出现目录没有的列 = 「装配期自检通过、运行期 `no such column`」，判红。

use jpa_domain::anomaly::{AnomalyEvidence, DetectionRun, PerformanceAnomaly, PerformanceBaseline};
use jpa_domain::quality::Presence;
use jpa_domain::root_cause::{
    DiagnosticSession, EvidenceRelation, RootCauseConclusion, RootCauseHypothesis,
    VerificationPlanRecord,
};
use jpa_storage::FieldValue;

use super::{json_column, millis, opt_tag, opt_text, tag, text, EntityMapping};

/// `Presence<f64>` → REAL 列：`Measured` 落值（含 0.0），`Absent` 落 NULL。
///
/// 不提供「absent 时给默认值」的版本：§24 的五个统计量列一旦允许 0.0 兜底，
/// 「基线中位数是 0」与「基线没算出来」在 SQL 里就分不出来了（R-77）。
fn real(value: &Presence<f64>) -> FieldValue {
    value
        .value()
        .map_or(FieldValue::Null, |v| FieldValue::Real(*v))
}

/// `Option<f64>` → REAL 列（派生量的出口，见文件头纪律 2）。
fn opt_real(value: Option<f64>) -> FieldValue {
    value.map_or(FieldValue::Null, FieldValue::Real)
}

/// `usize` 计数列。
fn count(value: usize) -> FieldValue {
    FieldValue::Integer(value as i64)
}

/// 布尔列走 `Integer` 0/1：`storage::metadata::FieldValue` 没有布尔变体，
/// 而落文本 `"true"` 会让 `WHERE conclusive = 1` 这种既有查询形态失效。
fn boolean(value: bool) -> FieldValue {
    FieldValue::Integer(i64::from(u8::from(value)))
}

impl EntityMapping for PerformanceBaseline {
    const TABLE: &'static str = "performance_baseline";

    fn entity_id(&self) -> String {
        self.id.clone()
    }

    /// 五个统计量各占一列而不是并成一个 `*_json`：§24.1 的意图是「不解析 JSON
    /// 就能按 p99 排序」，一旦折叠成 JSON 就失去索引意义。
    ///
    /// `baseline_version` 写领域字段 `version`（§24.5 第五条的历史版本号），
    /// 而通用 `version` 列是行 revision——两件事**不同名**（**D-271**）。
    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("metric_id", text(self.metric_id.to_string())),
            ("target_type", tag(&self.target.entity_type)),
            ("target_id", text(self.target.entity_id.clone())),
            ("baseline_type", text(self.kind.label())),
            ("workload_class", text(self.workload_class.label())),
            // 两个指纹是 canonical 串而不是外键（**C3**）：它们是环境快照的确定性
            // 投影，没有独立行可指，因此存串才能在不解 JSON 的前提下做「同指纹可比」。
            (
                "environment_fingerprint",
                text(self.environment_fingerprint.clone()),
            ),
            (
                "workload_fingerprint",
                text(self.workload_fingerprint.clone()),
            ),
            (
                "baseline_version",
                FieldValue::Integer(i64::from(self.version)),
            ),
            ("sample_count", count(self.sample_count)),
            ("median_value", real(&self.median)),
            ("mean_value", real(&self.mean)),
            ("mad_value", real(&self.mad)),
            ("p95_value", real(&self.p95)),
            ("p99_value", real(&self.p99)),
            ("quality", tag(&self.quality)),
            // 空清单也要可区分「没做污染隔离」与「隔离了 0 个窗口」，因此写
            // `[]` 而不是 NULL（§7.7）。
            ("isolated_windows_json", json_column(&self.isolated_windows)),
            ("recipe", text(self.recipe.clone())),
            ("window_start", millis(Some(&self.window.start))),
            ("window_end", millis(Some(&self.window.end))),
        ]
    }
}

impl EntityMapping for DetectionRun {
    const TABLE: &'static str = "detection_run";

    fn entity_id(&self) -> String {
        self.id.clone()
    }

    /// §24.2 的 `status` 列就是通用列，取 `kernel` 的任务态词汇（`run_status`
    /// 字段本身由编排层从既有任务态映射而来，本层不复算状态机）。
    fn status_label(&self) -> Option<FieldValue> {
        Some(text(self.run_status.clone()))
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("target_type", tag(&self.target.entity_type)),
            ("target_id", text(self.target.entity_id.clone())),
            ("detector_type", text(self.detector_type.clone())),
            // 三个版本串是 §24.5「检测结果必须可重算」的入参：缺任一个，
            // 旧异常行就无法判断「今天重跑会不会给出同一个结论」。
            ("rule_version", opt_text(&self.rule_version)),
            ("model_version", opt_text(&self.model_version)),
            ("engine_version", text(self.engine_version.clone())),
            ("start_time", millis(Some(&self.window.start))),
            ("end_time", millis(Some(&self.window.end))),
            ("candidate_count", count(self.candidate_count)),
            ("anomaly_count", count(self.anomaly_count)),
            ("suppressed_count", count(self.suppressed_count)),
            ("dataset_id", opt_text(&self.dataset_id)),
            (
                "quality_json",
                self.quality.as_ref().map_or(FieldValue::Null, json_column),
            ),
        ]
    }
}

impl EntityMapping for PerformanceAnomaly {
    const TABLE: &'static str = "performance_anomaly";

    fn entity_id(&self) -> String {
        self.id.clone()
    }

    /// §24.3 的 `lifecycle_state` 有独立列，因此通用 `status` 列**不重复写**
    /// （同一事实不存两处；状态机的历史时刻整体入 `lifecycle_json`）。
    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("anomaly_type", text(self.anomaly_type.label())),
            ("target_type", tag(&self.target.entity_type)),
            ("target_id", text(self.target.entity_id.clone())),
            // `metric_id` 是首个指标（§4.4 允许一个异常关联多个指标）：单值列只承担
            // 「按指标查异常」的下推，完整清单在 `metric_ids_json` 与 `metadata_json`。
            (
                "metric_id",
                opt_text(&self.metrics.first().map(ToString::to_string)),
            ),
            ("metric_ids_json", json_column(&self.metrics)),
            ("start_time", millis(Some(&self.window.start))),
            ("end_time", millis(Some(&self.window.end))),
            ("observed_value", FieldValue::Real(self.observed)),
            ("expected_value", opt_real(self.expected.representative())),
            ("deviation", opt_real(self.deviation())),
            ("expected_low", real(&self.expected.low)),
            ("expected_high", real(&self.expected.high)),
            ("expected_source", text(self.expected.source.label())),
            (
                "deviation_permille",
                FieldValue::Integer(self.deviation_permille),
            ),
            ("severity", tag(&self.severity)),
            (
                "confidence",
                FieldValue::Real(f64::from(self.confidence.value())),
            ),
            ("lifecycle_state", text(self.lifecycle.state.label())),
            ("lifecycle_json", json_column(&self.lifecycle)),
            // 硬门的可查面（**R-80**）：`NOT_COMPARABLE` 的异常必须能用一条 SQL 点出来。
            // 写 [`jpa_domain::temporal::ComparableState::label`] 而不是 `tag()`：
            // 后者会把 `Indeterminate` 的**原因**一起塞进列（
            // `{"INDETERMINATE":"UNCERTAINTY_OVERLAP"}`），那就不是能等值匹配的标签了；
            // 原因完整保留在 `metadata_json`，两侧不丢信息。
            ("comparability", text(self.comparability.label())),
            ("detector_version", text(self.detector_version.clone())),
            ("quality_json", json_column(&self.quality)),
            ("evidence_json", json_column(&self.evidence)),
        ]
    }
}

impl EntityMapping for AnomalyEvidence {
    const TABLE: &'static str = "anomaly_evidence";

    fn entity_id(&self) -> String {
        self.id.clone()
    }

    /// 本表只存**引用**，不存证据本体：本体在 `evidence` 表（§24.5 第一条
    /// 「同一事实只有一份」）。`evidence_ref` 落 NULL 就等于这条异常证据不可回查，
    /// 因此它是必选列而不是 `opt_text`。
    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("anomaly_id", text(self.anomaly_id.clone())),
            ("evidence_type", text(self.evidence_type.clone())),
            ("source_id", text(self.source_id.clone())),
            (
                "metric_id",
                opt_text(&self.metric_id.as_ref().map(ToString::to_string)),
            ),
            ("evidence_ref", text(self.evidence_ref.clone())),
            ("quality", tag(&self.quality)),
        ]
    }
}

impl EntityMapping for DiagnosticSession {
    const TABLE: &'static str = "diagnostic_session";

    fn entity_id(&self) -> String {
        self.id.clone()
    }

    /// 会话态走通用 `status` 列（**D-269** 的 `SessionStatus` 六态，含
    /// `#[serde(other)] Unknown` 未记录态）；§21.1 没有独立的会话态列，
    /// 所以这里不存在「两处各存一份」的风险。
    fn status_label(&self) -> Option<FieldValue> {
        Some(text(self.status.label()))
    }

    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("target_type", tag(&self.target.entity_type)),
            ("target_id", text(self.target.entity_id.clone())),
            ("problem_statement", text(self.problem_statement.clone())),
            ("start_time", millis(Some(&self.window.start))),
            ("end_time", millis(Some(&self.window.end))),
            ("context_quality", tag(&self.context_quality)),
        ]
    }
}

impl EntityMapping for EvidenceRelation {
    const TABLE: &'static str = "evidence_relation";

    fn entity_id(&self) -> String {
        self.id.clone()
    }

    /// §7.7 的七类关系写 `relation_type`（不是 `evidence.polarity` 的五标签，
    /// 两套词表的分工与不可合并性写在 `JPA-ADR-009`，**D-269**）。
    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("hypothesis_id", text(self.hypothesis_id.clone())),
            ("evidence_id", text(self.evidence_id.clone())),
            ("relation_type", text(self.kind.label())),
            ("evidence_quality", tag(&self.quality)),
            ("explanation", text(self.explanation.clone())),
        ]
    }
}

impl EntityMapping for RootCauseHypothesis {
    const TABLE: &'static str = "hypothesis";

    fn entity_id(&self) -> String {
        self.id.clone()
    }

    /// §6.3 八态走通用 `status` 列（假设态 ≠ 结论态，见模块头的映射表）。
    fn status_label(&self) -> Option<FieldValue> {
        Some(text(self.status.label()))
    }

    /// 既有 `finding_id` / `root_cause` 两列**不写**（模块头纪律 3）：本体的归属是
    /// 诊断会话，写一个假的 Finding 号会让 §19.2 的追溯链出现两个父亲。
    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            // 可空是刻意的：假设可以在会话之前构造（单测、规则库导出），但
            // `tests/entity_store.rs` 有一臂专门反验「NULL 会话号的假设行」，
            // 使「未刷会话号就落库」不能静默通过（Stage 7 编排层负责刷号）。
            ("session_id", opt_text(&self.session_id.clone())),
            ("hypothesis_type", tag(&self.family)),
            ("leaf", text(self.leaf.clone())),
            ("statement", text(self.statement.clone())),
            ("target_type", tag(&self.target.entity_type)),
            ("target_id", text(self.target.entity_id.clone())),
            ("origin", tag(&self.origin)),
            ("mechanism", text(self.mechanism.clone())),
            ("preconditions_json", json_column(&self.preconditions)),
            (
                "expected_observations_json",
                json_column(&self.expected_observations),
            ),
            ("supporting_evidence_json", json_column(&self.supporting)),
            (
                "contradicting_evidence_json",
                json_column(&self.contradicting),
            ),
            (
                "refutation_conditions_json",
                json_column(&self.refutation_conditions),
            ),
            ("missing_evidence_json", json_column(&self.missing_evidence)),
            (
                "confidence",
                FieldValue::Real(f64::from(self.confidence.value())),
            ),
            (
                "verification_plan_ref",
                opt_text(&self.verification_plan_id),
            ),
            ("validation_method", text(self.validation_method.clone())),
        ]
    }
}

impl EntityMapping for RootCauseConclusion {
    const TABLE: &'static str = "conclusion";

    fn entity_id(&self) -> String {
        self.id.clone()
    }

    /// **C1/D-256**：本表**不写**通用 `status` 列——结论态已经由既有
    /// `confidence_level` 列承载（写 `ConclusionStatus::label()`），
    /// 再写一份就是 C1 明令禁止的「一张表两套结论词表」。
    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("session_id", text(self.session_id.clone())),
            // §16.2 六态的唯一落库位置（模块头纪律 1）。
            ("confidence_level", text(self.status.label())),
            (
                "confidence_value",
                FieldValue::Real(f64::from(self.confidence.value())),
            ),
            ("conclusive", boolean(self.status.is_conclusive())),
            ("inconclusive_reason", opt_tag(&self.inconclusive_reason)),
            (
                "primary_hypothesis_id",
                opt_text(
                    &self
                        .primary_cause
                        .as_ref()
                        .map(|hypothesis| hypothesis.id.clone()),
                ),
            ),
            (
                "root_cause_entity_id",
                opt_text(&self.root_cause_entity_id().map(str::to_owned)),
            ),
            ("contributing_json", json_column(&self.contributing)),
            ("affected_scope_json", json_column(&self.affected_scope)),
            ("causal_mechanism", text(self.causal_mechanism.clone())),
            ("supporting_evidence_json", json_column(&self.supporting)),
            (
                "contradicting_evidence_json",
                json_column(&self.contradicting),
            ),
            (
                "verification_result_ids_json",
                json_column(&self.verification_result_ids),
            ),
            ("limitations_json", json_column(&self.limitations)),
            ("validity_scope_json", json_column(&self.validity)),
            // 覆盖率分列存分子/分母而不是百分数（R-82：折叠成单一数字就丢了
            // 「2/8」和「8/8」的区别）。
            ("coverage_json", json_column(&self.coverage)),
            (
                "weakest_evidence_quality",
                tag(&self.weakest_evidence_quality),
            ),
            ("verified_at", millis(Some(&self.concluded_at))),
        ]
    }
}

impl EntityMapping for VerificationPlanRecord {
    const TABLE: &'static str = "verification_plan";

    fn entity_id(&self) -> String {
        self.id.clone()
    }

    /// 计划态走通用 `status` 列，而**授权态走专有列** `authorization_status`：
    /// 两者不能折叠——「计划写好了」与「计划被批准执行」是 **O5** 的关键分界，
    /// WP-P7-012 那类「未授权执行」反证需要一条不解 JSON 就能点出违规行的 SQL。
    fn status_label(&self) -> Option<FieldValue> {
        Some(text(self.plan_status.clone()))
    }

    /// 既有 `recommendation_id` / `dataset_id` / `method` / `baseline_window` /
    /// `candidate_window` / `success_criteria` / `completed_at` 七列属 P1 期
    /// 「A/B 窗口对比式验证计划」，与 §21.4 的「待授权采集计划」不是同一种东西
    /// （**D-272**：无来源就不编值）。
    fn promoted(&self) -> Vec<(&'static str, FieldValue)> {
        vec![
            ("hypothesis_id", text(self.hypothesis_id.clone())),
            ("session_id", text(self.session_id.clone())),
            ("objective", text(self.objective.clone())),
            (
                "verification_method",
                text(self.verification_method.clone()),
            ),
            ("risk_level", text(self.risk_level.clone())),
            (
                "authorization_status",
                text(self.authorization_status.clone()),
            ),
            ("steps_json", json_column(&self.steps)),
            (
                "expected_observations_json",
                json_column(&self.expected_observations),
            ),
            ("rollback", text(self.rollback.clone())),
            ("cost_estimate", text(self.cost_estimate.clone())),
        ]
    }
}
