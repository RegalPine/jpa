//! P8 异常检测与根因分析的组合根（P8 计划 §Stage 7）。
//!
//! # 为什么这一层必须存在
//!
//! 入口文档 **C2** 把 `analysis-anomaly` 与 `analysis-root-cause` 之间的边**禁掉**了
//! （`JPA-09-003 §5.3`），两边共享的只有 `domain` 里的本体。于是「检测结果喂给根因」
//! 这条链在整个依赖图上**没有任何一处可以落地**——除了本层：`application` 同时依赖
//! 两个分析 crate，也只有它同时依赖 `data-access`（读侧）、`storage`（取数句柄）与
//! `diagnostics`（安全闸门）。
//!
//! 这不是把业务逻辑上移，而是**唯一合法接线点**。 [`crate::diagnostic_service`] 在 P7
//! 出于完全相同的原因存在（`diagnostics` 只认 `collector-core` 的 trait）。
//!
//! # 本层交付的四个职责
//!
//! 1. [`DiagnosisService::detect`]（WP-P8-003~007）：取数 → 组信号 → 跑流水线 → 落
//!    `detection_run` / `performance_anomaly` / `anomaly_evidence` 三张表；硬门
//!    `NOT_COMPARABLE` 被触发时**仍然落一行 blocked 的运行记录**，否则「被拦下的判定」
//!    在库里没有痕迹，就无法回答「这轮到底是干净还是没查」。
//! 2. [`DiagnosisService::analyze`]（WP-P8-008~012）：建会话 → 生成假设 → 评估 → 排序
//!    → 出验证计划 → 出结论，落 `diagnostic_session` / `hypothesis` /
//!    `evidence_relation` / `verification_plan` / `conclusion` 五张表。**假设的
//!    `session_id` 只在这里刷上**——`RootCauseHypothesis::session_id` 取 `Option` 的
//!    理由就是「假设可以在会话之前被构造（单测与规则库导出）」，而落库前必须有会话号。
//! 3. [`DiagnosisService::admit_verification_plan`]（**O5** / WP-P8-011）：验证计划是
//!    **待授权对象**，能不能下发由 `diagnostics` 那**同一份**八要素闸门判
//!    （[`crate::diagnostic_service::DiagnosticService::admit_plan`]），本层不自建
//!    第二套安全逻辑（`JPA-05-007 §5.1`），也**没有任何执行入口**。
//! 4. [`DiagnosisService::record_collection_session`]（**D-119** 的写侧接入）：把
//!    `collector-core` 的采集会话落成 `collection_session` 行。P7 把它挂到 P8，
//!    挂的就是「编排层还没有同时看得见 collector 与 data-access」这句——现在有了。
//!
//! # 三条承重纪律
//!
//! 1. **信号位不猜**（R-77 的编排侧对偶）：`DomainSignals` 有 11 个槽，调用方没绑定的
//!    槽一律 `Presence::Absent(NotRequested)`，**绝不**从别的指标折算、也**绝不**填 0.0。
//!    填 0 会让「CPU 没采到」被检测器读成「CPU 空闲」，那是漏报的直接成因。
//!    [`SignalSlot::ALL`] 的长度由 `signal_slots_cover_the_detector_inputs_exactly`
//!    与 `analysis-anomaly` 的字段数对账，加槽不接线就当场判红（PD-90）。
//! 2. **可比性由调用方交出，不由本层推断**（**R-80**）：跨源是否可比需要
//!    `ClockMapping`，那是 `kernel::temporal` 的判定结果，本层只做搬运。缺判定时取
//!    [`ComparableState::Indeterminate`]，于是回归类候选被硬门拦下——**宁可少报**。
//! 3. **落库失败不吞**：任何一个 `put` 出错都向上抛，报告里的 `rows_written` 只在
//!    全部成功后计数。半套数据比没有数据更坏（`JPA-07-005 §13.3`）。

use std::path::PathBuf;

use serde::Serialize;

use jpa_analysis_anomaly::domains::{Domain, DomainSignals};
use jpa_analysis_anomaly::model::{MetricPoint as SeriesPoint, MetricUnit};
use jpa_analysis_anomaly::normalizer::{aggregate, normalize, normalized_unit, Aggregation};
use jpa_analysis_anomaly::pipeline::{DetectionInput, DetectionPipeline, DetectionRunRecord};
use jpa_analysis_anomaly::quality::{Freshness, Reliability, Sufficiency};
use jpa_analysis_root_cause::api::{EvidenceEvaluatorApi, RootCauseEngine, VerificationPlannerApi};
use jpa_analysis_root_cause::conclusion::ConfirmationGate;
use jpa_analysis_root_cause::context::{
    AnalysisConstraints, DiagnosticContext, SymptomClass, TargetScope, TimeRangeContext,
};
use jpa_analysis_root_cause::evidence::{
    attach, relations_are_coherent, support_is_time_stamped, target_matches, Attachment, GapRecord,
};
use jpa_analysis_root_cause::hypothesis::HypothesisRule;
use jpa_analysis_root_cause::symptom_sniffer::SymptomSource;
use jpa_analysis_root_cause::verification::{VerificationMethod, VerificationPlan};
use jpa_domain::anomaly::{
    AnomalyEvidence, CoverageRatio, DetectionQuality, DetectionRun, PerformanceAnomaly,
    PerformanceBaseline,
};
use jpa_domain::diagnostic::{CollectionSessionRecord, DiagnosticPlan, ResourceBudget};
use jpa_domain::finding::{Evidence, EvidencePolarity};
use jpa_domain::fingerprint::{EnvironmentFingerprint, FingerprintSlot, WorkloadFingerprint};
use jpa_domain::quality::{AbsentReason, Presence};
use jpa_domain::relation::{EntityRef, EntityType};
use jpa_domain::root_cause::{
    DiagnosticSession, EvidenceRelation, EvidenceRelationKind, RootCauseConclusion,
    RootCauseHypothesis, VerificationPlanRecord,
};
use jpa_domain::temporal::{BoundaryType, ComparableState, ObservationWindow};
use jpa_kernel::{
    DatasetId, ExitCode, IndeterminateReason, JpaError, QualityState, Timestamp, WorkspaceId,
};
use jpa_query::{QueryLimits, QueryService};
use jpa_security::Capability;

use crate::diagnostic_service::DiagnosticService;
use crate::monitor_service::MonitorService;
use crate::symptom_service::{SniffOutcome, SymptomService};

/// 静态阈值策略的类型别名（避免在本文件里出现两个同名 `ThresholdPolicy`）。
pub use jpa_domain::anomaly::ThresholdPolicy;
// C10 / D-338：报告 DTO 已迁出为 `jpa-report`（本层只做取数与组装），
// 这里保留既有路径以免入口与测试的 import 被动漂移。
pub use jpa_report::model::diagnosis::{
    AnalysisReport, AnomalyExplanation, BaselineBoard, BaselineRow, DetectReport, EvidenceLoad,
    GateState, HypothesisLine, PlanLine, SniffCandidateLine, SniffInputLine, SymptomSniffing,
};

// 入口层需要的取值词汇表（`Domain` / `MetricUnit` / `EntityRef` / `VerificationMethod` …）
// 统一在 **crate 根**再导出，本模块不重复 `pub use`：这些名字已经作为私有 `use`
// 进了本文件，再写一份 `pub use` 会撞名；而「递到 crate 根」这一步放在 `lib.rs`
// 里，才能与 [`crate::diagnosis_service`] 的公开签名（[`DetectOptions`] /
// [`AnalyzeOptions`]）同页读到。**为什么不让 CLI 自己 `use jpa_analysis_*`**：
// 守护用例 `only_the_application_layer_wires_detection_into_root_cause` 要求「同时
// 看得见两个分析 crate 的包只有 jpa-application」，CLI 一旦自己 import 分析 crate，
// 数据集门禁与八要素闸门就可能被绕过（入口文档 **C2**）。

/// 检测信号的槽位（与 `analysis-anomaly::domains::DomainSignals` 的 11 个字段一一对应）。
///
/// **为什么需要这层间接**：如果让调用方直接构造 `DomainSignals`，本层就无从知道
/// 「哪个槽是真观测、哪个槽是没接线」——结构体的 `Default` 会把两者都变成 `Absent`，
/// 而报告需要逐条写出「本轮未评估 X，因为没绑指标」。这层枚举让缺口成为**可枚举的
/// 一等输出**（§21.4 降级可见）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SignalSlot {
    /// §14.1 进程 CPU 利用率。
    CpuUtilization,
    /// §14.2 堆使用率。
    HeapUsedRatio,
    /// §14.2 堆谷底上升速率。
    HeapValleyRise,
    /// §14.3 GC 时间占比。
    GcTimeRatio,
    /// §14.3 每分钟 GC 次数。
    GcPerMinute,
    /// §14.4 活跃线程数。
    ThreadCount,
    /// §14.4 阻塞态线程占比。
    BlockedRatio,
    /// §14.7 非 GC safepoint 最大停顿。
    SafepointMaxMs,
    /// §15.1 自身时间占比最高的方法份额。
    TopMethodShare,
    /// §15.2 p99 延迟。
    P99LatencyMs,
    /// §15.2 下游耗时占比。
    DownstreamShare,
}

impl SignalSlot {
    /// 全部槽位（11 个 = `DomainSignals` 的字段数，由守护用例钉住）。
    pub const ALL: [SignalSlot; 11] = [
        SignalSlot::CpuUtilization,
        SignalSlot::HeapUsedRatio,
        SignalSlot::HeapValleyRise,
        SignalSlot::GcTimeRatio,
        SignalSlot::GcPerMinute,
        SignalSlot::ThreadCount,
        SignalSlot::BlockedRatio,
        SignalSlot::SafepointMaxMs,
        SignalSlot::TopMethodShare,
        SignalSlot::P99LatencyMs,
        SignalSlot::DownstreamShare,
    ];

    /// 字面值（进 `detection_run.quality_json` 的缺口清单与报告的「未评估」段）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            SignalSlot::CpuUtilization => "cpu_utilization",
            SignalSlot::HeapUsedRatio => "heap_used_ratio",
            SignalSlot::HeapValleyRise => "heap_valley_rise_bytes_per_second",
            SignalSlot::GcTimeRatio => "gc_time_ratio",
            SignalSlot::GcPerMinute => "gc_per_minute",
            SignalSlot::ThreadCount => "thread_count",
            SignalSlot::BlockedRatio => "blocked_ratio",
            SignalSlot::SafepointMaxMs => "safepoint_max_ms",
            SignalSlot::TopMethodShare => "top_method_share",
            SignalSlot::P99LatencyMs => "p99_latency_ms",
            SignalSlot::DownstreamShare => "downstream_share",
        }
    }

    /// 该槽位在 `DomainSignals` 里**声明的口径**（字段注释写的单位就是它）。
    ///
    /// 这是 [`normalize`] 与槽位之间缺的那一跳：`normalize(Millis)` 按 §5.2 归到
    /// 分析层基本单位 `Nanos`，而 `safepoint_max_ms` / `p99_latency_ms` 的字段注释
    /// 和 `ThresholdPolicy.safepoint_starved_ms` / `p99_latency_ms` 的阈值都是
    /// **毫秒**。少了这一跳，一条诚实标注 `millis` 的序列会被放大 1e6 倍去和
    /// `200` 比 ⇒ JVM_INTERNAL / TRACE 两域对任何非零观测都判红（R-75 的成因）。
    /// 取值逐字照抄 `DomainSignals` 的字段注释，不在此重新发明单位。
    #[must_use]
    pub const fn canonical_unit(self) -> MetricUnit {
        match self {
            SignalSlot::CpuUtilization
            | SignalSlot::HeapUsedRatio
            | SignalSlot::GcTimeRatio
            | SignalSlot::BlockedRatio
            | SignalSlot::TopMethodShare
            | SignalSlot::DownstreamShare => MetricUnit::Ratio,
            SignalSlot::HeapValleyRise => MetricUnit::PerSecond,
            SignalSlot::GcPerMinute | SignalSlot::ThreadCount => MetricUnit::Count,
            SignalSlot::SafepointMaxMs | SignalSlot::P99LatencyMs => MetricUnit::Millis,
        }
    }

    /// 反查标签（读不回 `None`，不兜底成第一个槽）。
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|slot| slot.label() == text)
    }
}

/// 「某个已落库指标序列 → 某个检测信号位」的显式绑定。
#[derive(Debug, Clone)]
pub struct SignalBinding {
    /// 目标槽位。
    pub slot: SignalSlot,
    /// `metric_definition.id` 的字面值（UUID 串）。
    pub metric_id: String,
    /// 单位。**必须显式给**：§5.2 禁「按多数序列猜单位」。
    pub unit: MetricUnit,
    /// 窗口聚合口径（§5.4）。累积计数配 [`Aggregation::Sum`] 会得到天文数字，
    /// 因此口径与单位一样由绑定方负责。
    pub aggregation: Aggregation,
}

/// 一次 `jpa anomaly detect` 的输入。
#[derive(Debug, Clone)]
pub struct DetectOptions {
    /// 取哪个数据集（**O5** 的离线臂：数据集是唯一的默认取数边界）。
    pub dataset_id: DatasetId,
    /// 异常归属的实体（§4.3：异常必须挂在实体上，不能挂在裸指标上）。
    pub target: EntityRef,
    /// 受检域；空表示八个域全跑。
    pub domains: Vec<Domain>,
    /// 信号绑定。
    pub bindings: Vec<SignalBinding>,
    /// 检测窗口（epoch 毫秒闭区间）。
    pub window: (i64, i64),
    /// 可比性（硬门输入，见模块头纪律 2）。
    pub comparability: ComparableState,
    /// 影响面份额（0~1，用于 §17 分级）。
    pub impact_share: f64,
    /// 新鲜度预算（毫秒）；非正表示「新鲜度未知」，[`Freshness`] 会落 `Unknown`。
    pub freshness_budget_ms: i64,
    /// 是否落库（`--dry-run` 走 `false`：跑完整判定但不写任何行）。
    pub persist: bool,
}

/// 一次 `jpa rootcause analyze` 的输入。
#[derive(Debug, Clone)]
pub struct AnalyzeOptions {
    /// 会话身份（幂等键；同一 id 重复提交不会造出第二个会话）。
    pub session_id: String,
    /// 诊断目标。
    pub target: EntityRef,
    /// 目标作用域（§4.3 六档，退化档带告警）。
    pub scope: TargetScope,
    /// 问题陈述（§4.1 必填）。它是症状的**申报**入口之一；`sniff_symptom = true` 时
    /// 症状改由已分析产物嗅探得出（见 [`AnalysisReport::symptom_sniffing`]）。
    pub problem_statement: String,
    /// 症状分类；`None` 时由 `problem_statement` 反查（查不到 ⇒ `InvalidContext`，不猜）。
    pub symptom: Option<SymptomClass>,
    /// **M2**：是否从已分析产物嗅探症状。
    ///
    /// 与 `symptom` 互斥（CLI 层已由 `conflicts_with` 拦住，本层再挡一次：服务方法
    /// 是公开 API，不只 CLI 在调）。两者都给时报错而不是「其中一个赢」：那会
    /// 让同一组参数在两个入口得出不同的症状来源（护栏 2 的压档也就不同）。
    pub sniff_symptom: bool,
    /// **M2** 嗅探的输入：`jpa report memory|thread|lock --format json` 的产物路径。
    ///
    /// 只在 [`DiagnosisService::analyze`] 里被读一次，不参与任何取数与建图。
    pub sniff_inputs: Vec<PathBuf>,
    /// 问题窗口（epoch 毫秒）。
    pub window: (i64, i64),
    /// 基线窗口（`None` ⇒ 上下文缺一维，完整度降档）。
    pub baseline: Option<(i64, i64)>,
    /// 本次检测产出的异常 ID（`detect` 的输出直接接进来）。
    ///
    /// 异常带的证据按 **§7.7** 记为 `CORRELATED_WITH`——它是触发本次诊断的
    /// **症状**，不是「支持某个假设」的论据（§18.3）；把它们读成支持证据就是
    /// 风险 **R-75**（根因误报）的成因。真正能抬档的支持只来自
    /// `evidence_relation` 里的 `SUPPORTS` / `CONTRADICTS` 边（[`DiagnosisService::relate_evidence`]）。
    pub anomaly_refs: Vec<String>,
    /// 证据引用；非空时**只取这批证据的关系边**（空 = 不限制）。
    pub evidence_refs: Vec<String>,
    /// 时钟源标识（§4.3 第 7 项）。`None` ⇒ [`TimeRangeContext::supports_cross_source_ordering`]
    /// 为假 ⇒ §16.5 第 3 条「时间关系兼容」不成立 ⇒ 结论上限压到 `POSSIBLE`。
    /// 本轮不自动从在线链路取时钟（**O5** / **R-80**），由调用方显式交代。
    pub clock_source: Option<String>,
    /// 参与字段的环境指纹（**C3** 的投影结果；`None` 表示本轮没有可投影的观测）。
    pub environment: Option<EnvironmentFingerprint>,
    /// 工作负载指纹。
    pub workload: Option<WorkloadFingerprint>,
    /// 应用版本。
    pub application_version: Option<String>,
    /// 输入数据质量。
    pub data_quality: QualityState,
    /// 分析约束（§4.4 六项预算）；`None` 取 `AnalysisConstraints::default()`。
    /// 它同时是 **O5** 闸门的预算入参来源，因此不能只在引擎侧生效。
    pub constraints: Option<AnalysisConstraints>,
    /// 目标 PID（仅供 **O5** 闸门定位句柄，非身份）。
    pub pid: u32,
    /// 是否按生产档收紧闸门。
    pub production: bool,
    /// 是否落库。
    pub persist: bool,
}

/// 证据图与假设比较表的实体面输入（[`DiagnosisService::graph_facts`] 的产物）。
///
/// 与 [`AnalysisReport`] 的分工：报告是「一次分析的结论投影」（给报告层与 CLI 渲染），
/// 本结构是「库里现存的事后事实」（给入口建图与比较表）。两者不对同一个字段各自
/// 判定：图上的极性边来自 `evidence_relation` 表本身，而不是从 `HypothesisLine`
/// 的计数反推——那会把「有几条支持」算成第二个真相（ADR-009 的词表分工同此口径）。
#[derive(Debug, Clone)]
pub struct GraphFacts {
    /// 诊断会话身份。
    pub session_id: String,
    /// 假设本体（含各自的 `supporting` / `contradicting` 证据清单）。
    pub hypotheses: Vec<RootCauseHypothesis>,
    /// §19 证据关系表（按关系 ID 升序）。
    pub relations: Vec<EvidenceRelation>,
    /// 根因结论（按结论 ID 升序；未落库时为空）。
    pub conclusions: Vec<RootCauseConclusion>,
    /// 验证计划行（按 plan ID 升序；只含假设上挂了 `verification_plan_id` 的那些）。
    pub plans: Vec<VerificationPlanRecord>,
}

/// P8 诊断编排服务（组合根）。
pub struct DiagnosisService {
    store: jpa_data_access::EntityStore,
    datasets: jpa_data_access::DatasetRepository,
    query: QueryService,
    workspace_id: WorkspaceId,
    pipeline: DetectionPipeline,
    engine: RootCauseEngine,
    diagnostics: DiagnosticService,
}

impl DiagnosisService {
    /// 从 [`crate::service::ApplicationService`] 装配（与 `CpuService::from_service`
    /// 同一取句柄路径：**复用已打开的工作区存储**，不再开第二次库）。
    pub fn from_service(service: &crate::service::ApplicationService) -> Result<Self, JpaError> {
        let imports = service.import_service()?;
        let storage = imports.pipeline().storage().clone();
        Ok(Self {
            store: jpa_data_access::EntityStore::new(storage.clone()),
            datasets: jpa_data_access::DatasetRepository::new(storage.clone()),
            query: QueryService::new(storage, QueryLimits::default()),
            workspace_id: service.workspace_id()?,
            pipeline: DetectionPipeline::new(ThresholdPolicy::default()),
            engine: RootCauseEngine::new(),
            diagnostics: DiagnosticService::from_service(service)?,
        })
    }

    /// 注入式装配（单测与 Desktop 用：闸门侧可换授权实现以验「预算/影响单独判红」）。
    #[must_use]
    pub fn assembled(
        store: jpa_data_access::EntityStore,
        workspace_id: WorkspaceId,
        policy: ThresholdPolicy,
        diagnostics: DiagnosticService,
    ) -> Self {
        let query = QueryService::new(store.storage().clone(), QueryLimits::default());
        Self {
            datasets: jpa_data_access::DatasetRepository::new(store.storage().clone()),
            store,
            query,
            workspace_id,
            pipeline: DetectionPipeline::new(policy),
            engine: RootCauseEngine::new(),
            diagnostics,
        }
    }

    /// 本层复用的实体仓储（报告节需要按 ID 读回异常与假设）。
    #[must_use]
    pub fn store(&self) -> &jpa_data_access::EntityStore {
        &self.store
    }

    /// 数据集仓储（**O5**：检测输入必须有数据集身份，而「数据集存在吗」与
    /// 「数据集可读数吗」是两件事——前者由 [`Self::dataset_gate`] 报错，
    /// 后者需要调用方能创建 / 推进状态才能测）。不新建第二套数据集事实。
    #[must_use]
    pub fn datasets(&self) -> &jpa_data_access::DatasetRepository {
        &self.datasets
    }

    /// 检测流水线（CLI 允许 `--policy` 覆盖时用同一实例，不另建）。
    #[must_use]
    pub fn pipeline(&self) -> &DetectionPipeline {
        &self.pipeline
    }

    /// 根因引擎。
    #[must_use]
    pub fn engine(&self) -> &RootCauseEngine {
        &self.engine
    }

    /// 数据集的读数门禁（**O5**）：不可读或窗口不覆盖时**报错而不是返回空集**——
    /// 空序列会被检测器读成「本轮没有异常」，那是把「拿不到数据」伪装成结论。
    ///
    /// 时间跨度未知时按「可能覆盖」放行（[`jpa_query::DatasetReadMetadata::covers`] 的既有口径），
    /// 但调用方必须在报告里保留这一不确定性。
    pub fn dataset_gate(
        &self,
        dataset_id: DatasetId,
        window: (i64, i64),
    ) -> Result<usize, JpaError> {
        let meta = self.query.dataset_metadata(dataset_id)?;
        if !meta.queryable {
            return Err(JpaError::invalid_input(format!(
                "数据集 {} 当前不可读数（状态 {}）：{}",
                dataset_id,
                meta.state,
                meta.blocked_reason
                    .unwrap_or_else(|| "原因未记录".to_string())
            ))
            .with_operation("diagnosis.detect")
            .with_module("jpa-application"));
        }
        if !meta.covers(window.0, window.1) {
            return Err(JpaError::invalid_input(format!(
                "数据集 {} 的时间跨度 {:?} 不覆盖给定窗口 {}~{}：这是「窗口里没有数据」，\
                 不是「没有异常」",
                dataset_id, meta.time_span, window.0, window.1
            ))
            .with_operation("diagnosis.detect")
            .with_module("jpa-application"));
        }
        Ok(meta.record_count as usize)
    }

    /// 跑一次检测并落库（WP-P8-003~007）。
    pub fn detect(&self, options: &DetectOptions) -> Result<DetectReport, JpaError> {
        self.dataset_gate(options.dataset_id, options.window)?;
        let at = Timestamp::now();
        let (signals, unwired, sample_count) = self.collect_signals(&options.bindings)?;
        let domains = if options.domains.is_empty() {
            Domain::ALL.to_vec()
        } else {
            options.domains.clone()
        };
        // 受检域标签在 `domains` 被 `DetectionInput` 移动之前取出：拦下臂与
        // 置信度上限段都要逐域写出「哪些域参与了本轮」。
        let checked_domains: Vec<&'static str> =
            domains.iter().map(|domain| domain.label()).collect();
        let input = DetectionInput {
            target: options.target.clone(),
            domains,
            signals,
            comparability: options.comparability,
            window: Some(window_of(options.window)),
            reliability: reliability_of(sample_count, &self.pipeline, options, &unwired),
            impact_share: options.impact_share,
            detected_at: options.window.1,
        };

        // 硬门：`NotComparable` 不是「查完了没结果」，必须落一行 blocked 的运行记录。
        let (record, candidates, not_evaluated) = match self.pipeline.detect(&input) {
            Ok(output) => {
                let record = DetectionRunRecord::from_output(&output, false);
                // 域标签在此落成字符串：`DetectReport` 是要直接进 JSON 报告的对外面，
                // 让 `Domain` 的 serde 表示泄漏进报告字段就等于把内部枚举当 API。
                (
                    record,
                    output.candidates,
                    output
                        .not_evaluated
                        .iter()
                        .map(|(domain, reason)| (domain.label().to_string(), reason.clone()))
                        .collect(),
                )
            }
            Err(jpa_analysis_anomaly::error::AnomalyError::NotComparable) => (
                DetectionRunRecord {
                    run_id: format!("run-{}", options.window.1),
                    target: options.target.clone(),
                    detections: 0,
                    not_evaluated: checked_domains.len(),
                    blocked: true,
                    detector_version: jpa_analysis_anomaly::DETECTOR_VERSION,
                    sample_count,
                },
                Vec::new(),
                checked_domains
                    .iter()
                    .map(|label| {
                        (
                            label.to_string(),
                            format!(
                                "NOT_COMPARABLE：可比性 = {}，回归类判定按 R-80 全部拦下",
                                options.comparability.label()
                            ),
                        )
                    })
                    .collect(),
            ),
            Err(error) => return Err(JpaError::analysis_failure(format!("{error:?}"))),
        };

        let mut rows = 0usize;
        if options.persist {
            let run_row = detection_run_of(&record, options);
            self.store
                .put(self.workspace_id, at.clone(), &run_row)
                .map_err(|error| chained("detection_run", error))?;
            rows += 1;
            for candidate in &candidates {
                self.store
                    .put(self.workspace_id, at.clone(), &candidate.anomaly)
                    .map_err(|error| chained("performance_anomaly", error))?;
                rows += 1;
                let relations = anomaly_evidence_of(&candidate.anomaly, options);
                for relation in &relations {
                    self.store
                        .put(self.workspace_id, at.clone(), relation)
                        .map_err(|error| chained("anomaly_evidence", error))?;
                    rows += 1;
                }
            }
        }

        let reads_as_clean = record.reads_as_clean() && unwired.is_empty();
        let confidence_limit = if record.blocked {
            format!(
                "本轮判定被 NOT_COMPARABLE 硬门中止（可比性 = {}），未产出任何回归类结论；\
                 检出的 0 条**不等于**「没有异常」",
                options.comparability.label()
            )
        } else if !unwired.is_empty() {
            format!(
                "{} 个信号位未绑定指标（{}），这些域的结论上限为「未评估」而不是「正常」",
                unwired.len(),
                unwired.join(" / ")
            )
        } else if sample_count == 0 {
            "本轮没有任何观测点参与判定，输出为空不代表目标健康".to_string()
        } else {
            format!(
                "{} 个域参与判定、{} 个观测点；结论只在同单位、同聚合口径、\
                 可比性 = {} 的前提下成立",
                checked_domains.len(),
                sample_count,
                options.comparability.label()
            )
        };
        Ok(DetectReport {
            disclaimers: MonitorService::disclaimers(),
            run_id: record.run_id.clone(),
            dataset_id: options.dataset_id.to_string(),
            comparability: options.comparability.label(),
            blocked: record.blocked,
            detections: record.detections,
            not_evaluated,
            unwired_slots: unwired,
            sample_count: record.sample_count,
            rows_written: rows,
            reads_as_clean,
            confidence_limit,
            // 「干净」只有在域齐、有样本、没被拦时才成立；其余一律部分结果。
            partial: !reads_as_clean || !options.persist,
            exit_code: if record.blocked {
                ExitCode::PartialSuccess
            } else {
                ExitCode::Success
            },
        })
    }

    /// 把聚合后的值从分析层基本单位折回槽位声明的单位。
    ///
    /// 只允许时钟量内部（Nanos ↔ Millis）的换算；其余一律要求「归一后单位 ==
    /// 槽位声明单位」，否则返回 `None`。故意不给 `Count → PerSecond` 这类「乘个
    /// 窗口长度」的便捷换算：窗口多长由调用方决定，在本层偷偷选一个就是编数据。
    fn rescale_to_slot(value: f64, from: MetricUnit, slot: SignalSlot) -> Option<f64> {
        let want = slot.canonical_unit();
        if from == want {
            return Some(value);
        }
        match (from, want) {
            (MetricUnit::Nanos, MetricUnit::Millis) => Some(value / 1_000_000.0),
            (MetricUnit::Millis, MetricUnit::Nanos) => Some(value * 1_000_000.0),
            _ => None,
        }
    }

    /// 从落库的指标点组出 11 个信号槽。
    ///
    /// 返回 `(信号, 未绑定槽, 参与点数)`。**未绑定的槽保持 Absent**（模块头纪律 1）；
    /// 绑定指向一个库里没有点的指标时同样落 `Absent(NotRequested)` 并把指标名报进
    /// 缺口——「绑了但库里空」与「压根没绑」在补采建议上是两件事，但都不许折算成 0。
    fn collect_signals(
        &self,
        bindings: &[SignalBinding],
    ) -> Result<(DomainSignals, Vec<&'static str>, usize), JpaError> {
        let mut slots = Vec::new();
        let mut total = 0usize;
        let mut mismatched: Vec<&'static str> = Vec::new();
        for binding in bindings {
            let points: Vec<jpa_domain::metric::MetricPoint> = self
                .store
                .find(
                    "metric_id",
                    jpa_storage::FieldValue::Text(binding.metric_id.clone()),
                )
                .map_err(|error| chained("metric_point", error))?;
            total += points.len();
            let values: Vec<SeriesPoint> = points
                .iter()
                .filter_map(|point| {
                    let millis = point.timestamp.unix_millis()?;
                    // `as_floating` 是「可无损读回的浮点近似」，直方图与结构体返回 `None`：
                    // 那两类值**不能**参与标量检测（折算成一个代表值就是编数据）。
                    let value = point.value.as_floating()?;
                    Some(SeriesPoint {
                        collected_at: millis,
                        value,
                    })
                })
                .collect();
            if values.is_empty() {
                slots.push((binding.slot, None));
                continue;
            }
            let finite: Vec<f64> = values
                .iter()
                .filter(|point| point.value.is_finite())
                .map(|point| point.value)
                .collect();
            // 单位归一（§5.2）先于聚合：跳过这一步就是拿「毫秒的均值」去比
            // 「纳秒阈值」，而 `DomainSignals` 的字段注释里写的单位是固定的。
            let normalized = normalize(&finite, binding.unit).unwrap_or(finite);
            let aggregated = aggregate(&normalized, binding.aggregation).ok();
            // 归一后的单位是**分析层基本单位**，不是槽位声明的单位，因此还要
            // 按声明口径折回去。折不动（时间量绑给比值槽）时落 `None`：
            // 一个口径错的数比一个缺口危险得多（§24.10 第 6 条）。
            let value = match aggregated {
                Some(raw) => {
                    Self::rescale_to_slot(raw, normalized_unit(binding.unit), binding.slot)
                }
                None => None,
            };
            if aggregated.is_some() && value.is_none() {
                mismatched.push(binding.slot.label());
            }
            slots.push((binding.slot, value));
        }
        let unwired: Vec<&'static str> = SignalSlot::ALL
            .iter()
            .filter(|slot| !slots.iter().any(|(bound, _)| bound == *slot))
            .map(|slot| slot.label())
            .collect();
        // 口径不匹配的槽并入缺口清单：绑了但单位对不上的槽与压根没绑的槽
        // 都会让该域落 `Absent`，报告的「未评估」段必须能分开说出这两种。
        let mut unwired = unwired;
        unwired.extend(mismatched);
        Ok((signals_of(&slots), unwired, total))
    }

    /// 跑一次根因分析并落库（WP-P8-008~012）。
    pub fn analyze(&self, options: &AnalyzeOptions) -> Result<AnalysisReport, JpaError> {
        let at = Timestamp::now();
        // **M2** 的嗅探在建会话之前跑：嗅探失败（一个产物都没读出来、或一个候选
        // 都没过线）必须退 rc=2 而不留下一条只有壳子的诊断会话。
        let decision = Self::decide_symptom_source(options)?;
        let context = self.build_context(options, &at)?;
        let session = self
            .engine
            .create_session(&context, at.clone())
            .map_err(|error| JpaError::analysis_failure(format!("建会话失败: {error:?}")))?;

        let symptom = match options.symptom.or(decision.sniffed) {
            Some(class) => class,
            None => SymptomClass::ALL
                .iter()
                .find(|class| {
                    options
                        .problem_statement
                        .to_lowercase()
                        .contains(&class.label().to_lowercase())
                })
                .copied()
                .ok_or_else(|| {
                    // L6（痛点 12）：“不猜”是对的，但报错必须把可用取值一次给出，
                    // 否则用户只能去翻 `docs/JPA-04-012 §5.4` 或反复试错。
                    let admitted = SymptomClass::ALL
                        .iter()
                        .map(|class| class.label())
                        .collect::<Vec<_>>()
                        .join(" / ");
                    JpaError::invalid_input(format!(
                        "问题陈述里认不出 §5.4 十类症状之一，且调用方未显式给出 `--symptom`：\
                         本层**不猜**症状，猜出来的症状会生成一整条错误的假设链。\
                         可用取值（§5.4 十类）：{admitted}"
                    ))
                    .with_operation("diagnosis.analyze")
                    .with_module("jpa-application")
                })?,
        };
        let generation = self
            .engine
            .generate_outcome("H", &context, symptom)
            .map_err(|error| JpaError::analysis_failure(format!("假设生成失败: {error:?}")))?;
        // §21.4 的「缩减要留下说明」在本层落地：引擎交回来的 `skipped` 只在这里有出口，
        // 不折进报告的话，「因上下文缺失一条没生成」与「生成了但全被推翻」在产物上同形。
        let skipped_limitations = skipped_readout(&generation.skipped);
        let mut hypotheses = generation.hypotheses;

        // **Stage 7 承诺的那一笔**：落库前必须刷上会话号。
        for hypothesis in &mut hypotheses {
            hypothesis.session_id = Some(session.id.clone());
        }

        // **D-276** 的接地处：把 `evidence_relation` 里的极性边装进假设本体。
        // 修之前 `evaluate(hypothesis, &[])` 传的是空集、`options.evidence_refs` 只进了
        // 会话上下文、`generate()` 不挂任何证据 ⇒ `supporting` 恒空 ⇒ §16.2 的
        // `CONFIRMED` / `STRONGLY_SUPPORTED` 永不可达，每份报告只能恒报未定。
        let (evidence_of, mut load) = self.load_evidence_for(&hypotheses, options)?;
        let mut totals = Attachment::default();
        for (hypothesis, list) in hypotheses.iter_mut().zip(evidence_of.iter()) {
            let outcome = attach(hypothesis, list);
            totals.supporting += outcome.supporting;
            totals.contradicting += outcome.contradicting;
            totals.uncommitted += outcome.uncommitted;
            totals.duplicate += outcome.duplicate;
        }
        load.attached = totals.committed();
        load.uncommitted = totals.uncommitted;
        load.duplicate = totals.duplicate;

        let assessments: Vec<_> = hypotheses
            .iter()
            .map(|hypothesis| {
                self.engine
                    .evaluate(hypothesis, &[])
                    .map_err(|error| JpaError::analysis_failure(format!("证据评估失败: {error:?}")))
            })
            .collect::<Result<_, _>>()?;
        let ranking = self
            .engine
            .rank(&assessments)
            .map_err(|error| JpaError::analysis_failure(format!("排序失败: {error:?}")))?;

        // 缺口 → 验证计划（§13 的缺口闸门在 `create_plan` 之前必须过）。
        let gaps: Vec<GapRecord> = assessments
            .iter()
            .flat_map(|assessment| {
                assessment
                    .missing
                    .iter()
                    .enumerate()
                    .map(move |(ordinal, text)| GapRecord {
                        id: format!("{}#gap-{ordinal}", assessment.hypothesis_id),
                        hypothesis_id: assessment.hypothesis_id.clone(),
                        kind: jpa_analysis_root_cause::evidence::classify_missing(text),
                        reason: text.to_string(),
                        impact: "缺该证据，假设不可进 CONFIRMED".to_string(),
                        required_collector: None,
                        required_window: None,
                        estimated_cost: None,
                        risk: jpa_analysis_root_cause::conclusion::RecommendationRisk::LowRisk,
                    })
            })
            .collect();

        let mut plans = Vec::new();
        for hypothesis in hypotheses.iter().take(3) {
            let mine: Vec<GapRecord> = gaps
                .iter()
                .filter(|gap| gap.hypothesis_id == hypothesis.id)
                .cloned()
                .collect();
            let plan = self
                .engine
                .create_plan(hypothesis, &mine)
                .map_err(|error| JpaError::analysis_failure(format!("计划生成失败: {error:?}")))?;
            plans.push(plan);
        }

        // §16.5 三条跨模块判据在本层的汇总（不降档，降档在引擎的 `ceiling`）。
        let has_support = hypotheses.iter().any(|h| !h.supporting.is_empty());
        let gate = ConfirmationGate {
            temporal_is_compatible: context.time.supports_cross_source_ordering()
                && has_support
                && hypotheses
                    .iter()
                    .filter(|h| !h.supporting.is_empty())
                    .all(support_is_time_stamped),
            target_identity_matches: load.target_identity_matches && has_support,
            competitors_are_assessed: jpa_analysis_root_cause::ranking::conflicts(
                &ranking,
                &hypotheses,
            )
            .is_empty(),
        };
        let gate_state = GateState {
            temporal_is_compatible: gate.temporal_is_compatible,
            target_identity_matches: gate.target_identity_matches,
            competitors_are_assessed: gate.competitors_are_assessed,
            unmet: gate.unmet(),
        };
        let conclusion = self
            .engine
            .conclude_with(
                &session,
                &assessments,
                &hypotheses,
                &gaps,
                &[],
                gate,
                // **护栏 2** 的唯一入口：来源必须是必选参，「忘了标」无处可写。
                decision.source,
            )
            .map_err(|error| JpaError::analysis_failure(format!("结论生成失败: {error:?}")))?;

        let mut rows = 0usize;
        if options.persist {
            rows +=
                self.persist_analysis(&session, &hypotheses, &gaps, &plans, &conclusion, &at)?;
        }

        // **O5**：计划只到「待授权」为止，能不能下发由八要素闸门判。
        let plan_lines = self.admit_plans(&plans, options)?;

        let actionable = conclusion.status.is_actionable();
        let confidence_limit = if actionable {
            format!(
                "结论态 {}，作用域维度陈述 {} / 6；跨场景外推需重新验证（R-82）",
                conclusion.status.label(),
                conclusion.validity.stated_dimension_count()
            )
        } else {
            format!(
                "结论态 {}（{}）：本轮**没有**确立可行动根因，这是规范允许的出口\
                 （§4.9「允许 UNKNOWN」），不是失败",
                conclusion.status.label(),
                conclusion
                    .inconclusive_reason
                    .as_ref()
                    .map_or("原因未记录".to_string(), |reason| format!(
                        "{reason:?}"
                    ))
            )
        };
        // 计划段的悬空也必须进 partial：默认拒绝下「结论可行动」不等于「建议能下发」。
        // 把两者折叠成一个码，就会有一份「三条建议一条都进不了生产」的报告退 0——
        // 那正是 **O5** 要封住的口径。因此只有「结论可行动 且 计划闸门全过」才是 0。
        let plan_gap = plan_lines
            .iter()
            .any(|line| line.exit_code != ExitCode::Success);
        Ok(AnalysisReport {
            disclaimers: MonitorService::disclaimers(),
            session_id: session.id.clone(),
            context_completeness: context.completeness().label().to_string(),
            context_stated_fields: context.stated_field_count(),
            hypotheses: hypotheses.len(),
            ranking: ranking
                .iter()
                .filter_map(|line| {
                    hypotheses
                        .iter()
                        .find(|h| h.id == line.hypothesis_id)
                        .map(|h| HypothesisLine {
                            id: line.hypothesis_id.clone(),
                            family: format!("{:?}", h.family),
                            statement: h.statement.clone(),
                            rank: line.rank,
                            score: line.score,
                            confidence: f64::from(line.confidence.value()) as f32,
                            supporting: line.supporting.len(),
                            contradicting: line.contradicting.len(),
                            missing: line.missing.clone(),
                            verification_cost: line.verification_cost,
                        })
                })
                .collect(),
            primary_cause: conclusion
                .primary_cause
                .as_ref()
                .map(|cause| cause.statement.clone()),
            contributing: conclusion
                .contributing
                .iter()
                .map(|cause| cause.statement.clone())
                .collect(),
            status: conclusion.status.label().to_string(),
            conclusion_confidence: f64::from(conclusion.confidence.value()) as f32,
            inconclusive_reason: conclusion
                .inconclusive_reason
                .as_ref()
                .map(|reason| format!("{reason:?}")),
            // 引擎的压档行（上限来源：SYMPTOM_INFERRED）之后紧跟嗅探自己的「非用户申报」
            // 行，再跟规则缩减行：三者一起才能让人看出「为何只到 POSSIBLE」、「症状是谁给的」
            // 与「为什么假设是 0 条」。
            limitations: conclusion
                .limitations
                .iter()
                .cloned()
                .chain(decision.notes.iter().cloned())
                .chain(skipped_limitations.iter().cloned())
                .collect(),
            gaps: gaps.iter().map(|gap| gap.reason.clone()).collect(),
            plans: plan_lines,
            evidence: load,
            gate: gate_state,
            symptom_sniffing: decision.dto,
            rows_written: rows,
            actionable,
            confidence_limit,
            partial: !actionable || !options.persist || plan_gap,
            exit_code: if actionable && !plan_gap {
                ExitCode::Success
            } else {
                ExitCode::PartialSuccess
            },
        })
    }

    /// **M2**：症状到底是用户申报的还是工具嗅探的。
    ///
    /// 嗅探结果为空时**报错退 rc=2**而不是退回首条：为了不让命令失败而放宽阈值，
    /// 报告里就没有任何一栏是可信的了（[`jpa_analysis_root_cause::symptom_sniffer::sniff`]
    /// 的文档同一条纪律）。空候选与「一个产物都没读出来」是两句话：前者说「数据
    /// 不支持任何假设」，后者说「你还没给它数据」，因此 [`SymptomService`] 的错与本函数的错分开给。
    fn decide_symptom_source(options: &AnalyzeOptions) -> Result<SymptomDecision, JpaError> {
        if !options.sniff_symptom {
            return Ok(SymptomDecision {
                source: SymptomSource::Declared,
                sniffed: None,
                dto: None,
                notes: Vec::new(),
            });
        }
        if options.symptom.is_some() {
            return Err(JpaError::invalid_input(concat!(
                "`--sniff-symptom` 与 `--symptom` 互斥：一个说「症状我自己报」，",
                "一个说「症状你从已分析产物里推断」，两者同时给出会得出两个不同的",
                "结论态上限（SNIFFED 压到 POSSIBLE，DECLARED 不压）。"
            ))
            .with_operation("diagnosis.analyze")
            .with_module("jpa-application"));
        }
        let outcome = SymptomService::new().sniff_from_products(&options.sniff_inputs)?;
        let Some(hit) = outcome.primary() else {
            return Err(no_candidate_error(&outcome));
        };
        let mut notes = vec![hit.limitation()];
        let rest: Vec<&'static str> = outcome
            .candidates
            .iter()
            .skip(1)
            .map(|candidate| candidate.characteristic.symptom.label())
            .collect();
        if !rest.is_empty() {
            notes.push(format!(
                "另有 {} 条嗅探候选未被采用：{}（均带 {} 标记，逐条依据见 symptom_sniffing 段）",
                rest.len(),
                rest.join(" / "),
                jpa_analysis_root_cause::symptom_sniffer::SniffedSymptom::SOURCE_TAG
            ));
        }
        Ok(SymptomDecision {
            source: SymptomSource::Sniffed,
            sniffed: Some(hit.characteristic.symptom),
            dto: Some(to_sniffing_dto(&outcome, hit)),
            notes,
        })
    }

    /// 由选项与落库的实体行组出诊断上下文（WP-P8-001 的指纹投影在这里接入）。
    fn build_context(
        &self,
        options: &AnalyzeOptions,
        at: &Timestamp,
    ) -> Result<DiagnosticContext, JpaError> {
        Ok(DiagnosticContext {
            id: options.session_id.clone(),
            session_id: options.session_id.clone(),
            target: options.target.clone(),
            scope: options.scope,
            problem_statement: options.problem_statement.clone(),
            time: TimeRangeContext {
                problem_start: Some(Timestamp::from_unix_millis(options.window.0)),
                problem_end: Some(Timestamp::from_unix_millis(options.window.1)),
                baseline: options.baseline.map(window_of),
                observation: Some(window_of(options.window)),
                event_time: None,
                ingestion_time: Some(at.clone()),
                // **R-80**：时钟源未记录时留 `None`，跨源排序能力即关闭
                // （[`TimeRangeContext::supports_cross_source_ordering`]），
                // 于是「结果早于原因」的假边在生成处就被阻断。
                clock_source: options.clock_source.clone(),
                uncertainty_ms: None,
            },
            environment: options.environment.clone(),
            application_version: options.application_version.clone(),
            // JVM 配置摘要由 `jvm_instance` 行的 `metadata_json` 供，本轮留 `None`
            // 而不是造一个空摘要：空摘要会被 `missing_fields()` 读成「十项全缺」，
            // 与「根本没采」在补采建议上是两件事。
            jvm_configuration: None,
            workload: options.workload.clone(),
            anomaly_refs: options.anomaly_refs.clone(),
            evidence_refs: options.evidence_refs.clone(),
            constraints: options.constraints.clone().unwrap_or_default(),
            data_quality: options.data_quality,
        })
    }

    /// 把 `evidence_relation` 的极性边装载为假设的证据对象（WP-P8-008 / **D-276**）。
    ///
    /// 三条不退让的规则：
    /// 1. **只有 `SUPPORTS` / `CONTRADICTS` 能抬档**（[`EvidenceRelationKind::is_polar`]）。
    ///    `QUALIFIES` / `CORRELATED_WITH` / `INDEPENDENT_OF` / `DUPLICATES` 计入
    ///    `contextual` 而不计入支持——§7.7 把「相关」与「支持」分列就是为了 §18.3
    ///    能拒「把相关当因果」。异常带的证据也走这条路（它们是症状，不是论据）。
    /// 2. **极性只从关系投影一份**：证据自身 `polarity == UNKNOWN`（检测侧写入的
    ///    默认值）时按 [`EvidenceRelationKind::to_polarity`] 投影；已记录且与关系
    ///    打架时**整条拒接**并计入 `incoherent`，而不是「选一个信」——那会是
    ///    第三套事实。投影后仍走 [`relations_are_coherent`] 统一校验（含§7.6
    ///    的「关系质量高于证据质量 = 注水」）。
    /// 3. **引用在、原件不在 ≠ 零证据**：前者计入 `unavailable`（§7.4）并在报告
    ///    里单独成行，后者才是「本轮未评估」。
    fn load_evidence_for(
        &self,
        hypotheses: &[RootCauseHypothesis],
        options: &AnalyzeOptions,
    ) -> Result<(Vec<Vec<Evidence>>, EvidenceLoad), JpaError> {
        let mut load = EvidenceLoad::default();
        // 异常侧只参与两件事：计数与 §4.4 目标身份（不作为支持，见规则 1）。
        let mut identity = !options.anomaly_refs.is_empty();
        let mut notes: Vec<String> = Vec::new();
        for id in &options.anomaly_refs {
            let anomaly = self
                .store
                .get::<PerformanceAnomaly>(id)
                .map_err(|error| chained("performance_anomaly", error))?;
            let Some(anomaly) = anomaly else {
                notes.push(format!("异常引用 {id} 在库里不存在"));
                identity = false;
                continue;
            };
            load.anomalies += 1;
            if !target_matches(&anomaly.target, &options.target) {
                notes.push(format!(
                    "异常 {id} 的目标 {:?} 与诊断目标 {:?} 不一致",
                    anomaly.target.entity_id, options.target.entity_id
                ));
                identity = false;
            }
        }
        if options.anomaly_refs.is_empty() {
            notes.push("本轮未引用任何异常 ⇒ §4.4 的目标身份无原始事实可校".to_string());
        }

        let mut evidence_of = Vec::with_capacity(hypotheses.len());
        for hypothesis in hypotheses.iter() {
            let relations: Vec<EvidenceRelation> = self
                .store
                .find(
                    "hypothesis_id",
                    jpa_storage::FieldValue::Text(hypothesis.id.clone()),
                )
                .map_err(|error| chained("evidence_relation", error))?;
            let mut list = Vec::new();
            for relation in relations {
                load.relations += 1;
                if !options.evidence_refs.is_empty()
                    && !options.evidence_refs.contains(&relation.evidence_id)
                {
                    continue;
                }
                if !relation.kind.is_polar() {
                    load.contextual += 1;
                    continue;
                }
                let found = self
                    .store
                    .get::<Evidence>(&relation.evidence_id)
                    .map_err(|error| chained("evidence", error))?;
                let Some(found) = found else {
                    load.unavailable += 1;
                    continue;
                };
                load.resolved += 1;
                let mut item = found.clone();
                if item.polarity == EvidencePolarity::Unknown {
                    item.polarity = relation.kind.to_polarity();
                }
                if relations_are_coherent(&[relation], &[item.clone()]).is_err() {
                    load.incoherent += 1;
                    continue;
                }
                list.push(item);
            }
            evidence_of.push(list);
        }

        load.target_identity_matches = identity && load.anomalies > 0;
        // R2 折中方案：闸门语义**不变**（仍需证据目标 == 上下文目标），但身份输入
        // 已多源化：`--pid`（申报）与数据集自报事实都记进 `identity_note`，让「未过闸」
        // 能说清差在哪一项事实，而不是只重复一遍不满足。
        let identity_inputs = identity_inputs_of(options);
        load.identity_note = if load.target_identity_matches {
            format!("{} 条异常的目标均等于诊断目标（§4.4 可验）", load.anomalies)
        } else {
            let base = if notes.is_empty() {
                "没有可用的异常侧目标事实".to_string()
            } else {
                notes.join("；")
            };
            format!(
                "{base}；{}",
                jpa_analysis_root_cause::identity::disclose(&identity_inputs)
            )
        };
        Ok((evidence_of, load))
    }

    /// 登记一条证据↔假设的关系边（WP-P8-008 的写侧入口，`jpa rootcause relate`）。
    ///
    /// 这是 §16.2 强态能真正达到的**唯一正当路径**：支持不是从症状推出来的，而是
    /// 有人（或一轮已完成的验证）明确记下一条 `SUPPORTS` 边。两道预校验：
    /// 假设必须已在库（不能造孤儿边），且**极性关系**的证据对象必须已在库
    /// （不能造悬空引用，§7.4）；非极性关系允许先登记后补原件。
    pub fn relate_evidence(
        &self,
        hypothesis_id: &str,
        evidence_id: &str,
        kind: EvidenceRelationKind,
        quality: QualityState,
        explanation: String,
        at: &Timestamp,
    ) -> Result<String, JpaError> {
        self.store
            .require::<RootCauseHypothesis>(hypothesis_id)
            .map_err(|error| chained("hypothesis", error))?;
        if kind.is_polar() {
            let found = self
                .store
                .get::<Evidence>(evidence_id)
                .map_err(|error| chained("evidence", error))?
                .ok_or_else(|| {
                    JpaError::invalid_input(format!(
                        "证据 {evidence_id} 不在库里：极性关系（SUPPORTS/CONTRADICTS）不得引用不存在的原件（§7.4），否则这条边永远无法被复核"
                    ))
                    .with_exit_code(ExitCode::TargetNotFound)
                    .with_operation("diagnosis.relate_evidence")
                    .with_module("jpa-application")
                })?;
            if found.quality != quality && quality > found.quality {
                return Err(JpaError::invalid_input(format!(
                    "关系记的质量 {:?} 高于证据自身的 {:?}：这是注水（R-75），必须先把证据质量补实",
                    quality, found.quality
                ))
                .with_operation("diagnosis.relate_evidence")
                .with_module("jpa-application"));
            }
        }
        let relation = EvidenceRelation {
            id: EvidenceRelation::derived_id(hypothesis_id, evidence_id, kind),
            hypothesis_id: hypothesis_id.to_string(),
            evidence_id: evidence_id.to_string(),
            kind,
            quality,
            explanation,
        };
        self.store
            .put(self.workspace_id, at.clone(), &relation)
            .map_err(|error| chained("evidence_relation", error))
    }

    /// 把五组根因对象写进六张表（一表一类，行数可回查）。
    fn persist_analysis(
        &self,
        session: &DiagnosticSession,
        hypotheses: &[RootCauseHypothesis],
        gaps: &[GapRecord],
        plans: &[VerificationPlan],
        conclusion: &RootCauseConclusion,
        at: &Timestamp,
    ) -> Result<usize, JpaError> {
        let mut rows = 0usize;
        self.store
            .put(self.workspace_id, at.clone(), session)
            .map_err(|error| chained("diagnostic_session", error))?;
        rows += 1;
        for hypothesis in hypotheses {
            self.store
                .put(self.workspace_id, at.clone(), hypothesis)
                .map_err(|error| chained("hypothesis", error))?;
            rows += 1;
            // N:N 证据关系（**D-257**：`evidence.target_hypothesis_ref` 只有一份 1:1
            // 指针，装不下「一条证据同时支持三个假设」）。
            for relation in evidence_relations_of(hypothesis) {
                self.store
                    .put(self.workspace_id, at.clone(), &relation)
                    .map_err(|error| chained("evidence_relation", error))?;
                rows += 1;
            }
        }
        for plan in plans {
            let record = plan_record_of(plan, session, gaps);
            self.store
                .put(self.workspace_id, at.clone(), &record)
                .map_err(|error| chained("verification_plan", error))?;
            rows += 1;
        }
        self.store
            .put(self.workspace_id, at.clone(), conclusion)
            .map_err(|error| chained("conclusion", error))?;
        rows += 1;
        Ok(rows)
    }

    /// 把每份验证计划过一次八要素闸门（**O5** / WP-P8-011）。
    ///
    /// 返回的是**闸门结论**，不是执行结果：本层没有任何路径能让一份计划被执行，
    /// `jpa-diagnostics` 侧的采集动作另有自己的授权链（P7 已钉）。
    fn admit_plans(
        &self,
        plans: &[VerificationPlan],
        options: &AnalyzeOptions,
    ) -> Result<Vec<PlanLine>, JpaError> {
        let mut lines = Vec::new();
        for plan in plans {
            // 离线臂没有目标句柄：闸门的前置条件是「有一个可定位的 JVM」，缺它不是
            // 判红而是**没判**。整轮分析不该因此退 2——假设与结论已由离线数据算出，
            // 悬空的只有「这份计划能不能下发」一项，它按部分结果如实交出。
            // （单独问「能不能下发」走 [`Self::admit_verification_plan`]，那里 pid = 0
            //  就是要一个用法错，因为那正是该命令唯一要回答的问题。）
            if options.pid == 0 {
                lines.push(Self::plan_line_not_gated(
                    plan,
                    "未给 --pid：没有目标句柄，八要素闸门本轮未运行，这不等于计划被判红",
                ));
                continue;
            }
            let gate = self
                .diagnostics
                .admit_plan(
                    capability_for(plan.method),
                    format!("rootcause.verify-plan:{}", plan.method.label()),
                    options.pid,
                    plan_to_diagnostic(plan, options.constraints.as_ref()),
                    plan_requires_approval(plan.method),
                    options.production,
                )
                .map_err(|error| chained("verification_plan_gate", error))?;
            lines.push(Self::plan_line_of(plan, &gate));
        }
        Ok(lines)
    }

    /// 单独准入一份外部构造好的验证计划（CLI `jpa rootcause verify-plan` 的入口）。
    ///
    /// 与 [`Self::analyze`] 里的批量准入共用同一个实现，因此「分析时判过」与
    /// 「单独再判」不可能给出两个答案。
    pub fn admit_verification_plan(
        &self,
        plan: &VerificationPlan,
        pid: u32,
        production: bool,
    ) -> Result<PlanLine, JpaError> {
        let gate = self
            .diagnostics
            .admit_plan(
                capability_for(plan.method),
                format!("rootcause.verify-plan:{}", plan.method.label()),
                pid,
                plan_to_diagnostic(plan, None),
                plan_requires_approval(plan.method),
                production,
            )
            .map_err(|error| chained("verification_plan_gate", error))?;
        Ok(Self::plan_line_of(plan, &gate))
    }

    /// 按已落库的假设造一份**待授权**验证计划（`jpa rootcause verify-plan` 的构造侧）。
    ///
    /// §14.3 十三项里只有三项由命令行给（目标 / 预算说明 / 风险说明），其余全部由
    /// [`VerificationPlan::for_hypothesis`] 从假设本体派生。本方法**不代填授权状态**
    /// （它恒从 `NotRequested` 起）也不假装做过风险评估：风险文本写的就是「本轮未做」，
    /// 于是闸门会按「影响评估未落」判红而不是被一句漂亮话放行。
    /// 计划号按 `(假设, 方式)` 定死，因此同一行反复准入是**整行替换**而不是越写越多。
    pub fn plan_for_hypothesis(
        &self,
        hypothesis_id: &str,
        method: VerificationMethod,
        objective: &str,
        duration_secs: u64,
    ) -> Result<VerificationPlan, JpaError> {
        let hypothesis = self
            .store
            .require::<RootCauseHypothesis>(hypothesis_id)
            .map_err(|error| chained("hypothesis", error))?;
        Ok(VerificationPlan::for_hypothesis(
            format!("VP-{hypothesis_id}-{}", method.label()),
            &hypothesis,
            method,
            objective,
            format!("时长上界 {duration_secs}s；其余预算取 §25.3 保守档，由闸门核，不由本层代填"),
            "本轮未采集：影响档未知，风险评估未落（闸门据此判红，而不是放行）",
            None,
        ))
    }

    /// 闸门结论 → 对外行（两个入口共用）。
    ///
    /// 抽成一个函数的理由是 **O5** 的那句「分析时判过」与「单独再判」必须是同一实现：
    /// 两处各写一份字段搬运，迟早有一处漏掉退出码，而漏掉的那处会退 0。
    fn plan_line_of(plan: &VerificationPlan, gate: &jpa_diagnostics::GateReport) -> PlanLine {
        PlanLine {
            id: plan.id.clone(),
            hypothesis_id: plan.hypothesis_id.clone(),
            method: plan.method.label(),
            requires_special_authorization: plan.method.requires_special_authorization(),
            mutates_target: plan.method.mutates_the_target(),
            authorization: plan.authorization.label(),
            admitted: gate.is_admitted(),
            refusals: gate
                .refusals()
                .into_iter()
                .map(jpa_diagnostics::SafetyElement::label)
                .collect(),
            audit_ref: gate.audit.event_ref.clone(),
            // 全过时不取第一条（也没有第一条可取）；判红时取第一条要素的码，
            // 与 `DiagnoseReport::exit_code` 的口径一致（同一份要素→码映射）。
            exit_code: gate
                .first_refusal()
                .map_or(ExitCode::Success, |verdict| verdict.element.exit_code()),
            gate_note: None,
        }
    }

    /// 闸门未运行时的行（`analyze` 的离线臂，见 [`Self::admit_plans`]）。
    fn plan_line_not_gated(plan: &VerificationPlan, note: &str) -> PlanLine {
        PlanLine {
            id: plan.id.clone(),
            hypothesis_id: plan.hypothesis_id.clone(),
            method: plan.method.label(),
            requires_special_authorization: plan.method.requires_special_authorization(),
            mutates_target: plan.method.mutates_the_target(),
            authorization: plan.authorization.label(),
            // 不是「放行」也不是「判红」：这一项本轮没有结论，所以按部分结果交出。
            admitted: false,
            refusals: Vec::new(),
            audit_ref: None,
            exit_code: ExitCode::PartialSuccess,
            gate_note: Some(note.to_string()),
        }
    }

    /// **D-119** 的写侧接入：把一个采集会话落成 `collection_session` 行。
    ///
    /// 落库投影 [`CollectionSessionRecord`] 由调用方从
    /// [`jpa_collector_core::contract::CollectionSession::to_record`] 得到——本层
    /// **不**在这里重算状态机，也不重建一份投影（那是第二套落库事实）。
    /// 返回写入行的主键（幂等键 `request_id` 相同时是整行替换，见 `EntityStore::put`）。
    pub fn record_collection_session(
        &self,
        record: &CollectionSessionRecord,
    ) -> Result<String, JpaError> {
        let at = Timestamp::now();
        self.store
            .put(self.workspace_id, at, record)
            .map_err(|error| chained("collection_session", error))
    }

    /// 直接从采集会话落一行（**D-119** 写侧的便利入口，CLI 用这一条）。
    ///
    /// 三个额外参数**逐项转给** [`CollectionSession::to_record`]，本层不默认也不替填：
    /// `bridge_protocol_version` 传 `None` 时列落 NULL 而不是本端 `PROTOCOL_VERSION`
    /// （本端与桥端常量不相等恰恰说明握手失败过），`budget` 传 `None` 表示预算未落账
    /// ——它与「预算全不设限」（`Some(ResourceBudget::default())`）不是同一件事。
    pub fn record_session(
        &self,
        session: &jpa_collector_core::contract::CollectionSession,
        request_id: impl Into<String>,
        bridge_protocol_version: Option<String>,
        budget: Option<ResourceBudget>,
    ) -> Result<String, JpaError> {
        let record = session.to_record(request_id, bridge_protocol_version, budget);
        self.record_collection_session(&record)
    }

    /// 读回一个采集会话行（`jpa monitor sessions` 的读侧）。
    pub fn collection_session(
        &self,
        session_id: &str,
    ) -> Result<Option<CollectionSessionRecord>, JpaError> {
        self.store
            .get(session_id)
            .map_err(|error| chained("collection_session", error))
    }

    /// 按目标读回本次窗口内的异常（报告节与 CLI `jpa anomaly explain` 的取数面）。
    pub fn anomalies_for_target(
        &self,
        target: &EntityRef,
    ) -> Result<Vec<jpa_domain::anomaly::PerformanceAnomaly>, JpaError> {
        self.store
            .find(
                "target_id",
                jpa_storage::FieldValue::Text(target.entity_id.clone()),
            )
            .map_err(|error| chained("performance_anomaly", error))
    }

    /// 按会话读回假设。
    pub fn hypotheses_for_session(
        &self,
        session_id: &str,
    ) -> Result<Vec<RootCauseHypothesis>, JpaError> {
        self.store
            .find(
                "session_id",
                jpa_storage::FieldValue::Text(session_id.to_string()),
            )
            .map_err(|error| chained("hypothesis", error))
    }

    /// 按会话读回证据图的**实体面**输入（WP-P9-009：Desktop Investigations 页的图模型）。
    ///
    /// 为什么要这个出口：`jpa-visualization` 的 [`jpa_visualization::evidence::EvidenceGraph`]
    /// 吃的是 domain 实体（`RootCauseHypothesis` / `EvidenceRelation` /
    /// `RootCauseConclusion`），而 `AnalysisReport` 递的是投影（`HypothesisLine`）。
    /// 让入口自己摸 `store()` 能把实体捞出来——但 `store()` 的类型住在
    /// `jpa-data-access`，入口依赖它违反 JPA-09-003 §5.1 的分层；而把图建在
    /// 本层又会让 `application → visualization` 这条边凭空多出一个消费者。
    /// 所以这里只递实体，建图仍由入口完成（与火焰图同一口径）。
    ///
    /// **如实披露**：`anomalies` 恒为空——落库的是 `PerformanceAnomaly`，而图吃的是
    /// `AnomalyCandidate`（多带 `detector` / `rule` 两个检测器侧字段，无表可存）。
    /// 从 `PerformanceAnomaly` 反推一份 candidate 等于伪造 detector，因此不推。
    /// 页面上会把「异常节点不入图」写成显式空态而不是静默少一类节点。
    pub fn graph_facts(&self, session_id: &str) -> Result<GraphFacts, JpaError> {
        let hypotheses = self.hypotheses_for_session(session_id)?;
        let mut relations = Vec::new();
        let mut plans = Vec::new();
        for hypothesis in &hypotheses {
            let mine: Vec<EvidenceRelation> = self
                .store
                .find(
                    "hypothesis_id",
                    jpa_storage::FieldValue::Text(hypothesis.id.clone()),
                )
                .map_err(|error| chained("evidence_relation", error))?;
            relations.extend(mine);
            if let Some(plan_id) = &hypothesis.verification_plan_id {
                let plan = self
                    .store
                    .get::<VerificationPlanRecord>(plan_id)
                    .map_err(|error| chained("verification_plan", error))?;
                plans.extend(plan);
            }
        }
        let mut conclusions: Vec<RootCauseConclusion> = self
            .store
            .find(
                "session_id",
                jpa_storage::FieldValue::Text(session_id.to_string()),
            )
            .map_err(|error| chained("conclusion", error))?;
        // 三张表都按身份升序返回：`EvidenceGraph` 自身会去重排序，但本方法的返回
        // 顺序也是入口 diff 与三入口一致性对账的一部分，不能依赖 storage 的行序。
        relations.sort_by(|a, b| a.id.cmp(&b.id));
        plans.sort_by(|a, b| a.id.cmp(&b.id));
        conclusions.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(GraphFacts {
            session_id: session_id.to_string(),
            hypotheses,
            relations,
            conclusions,
            plans,
        })
    }

    /// 以 `domain::environment` / `domain::application` 的落库行投影环境指纹（**C3**）。
    ///
    /// 这是 WP-P8-001 在编排层的唯一形态：**只做投影，不建第二套环境实体**。
    /// 库里没有 `RuntimeEnvironment` / `RuntimeConfiguration` / `EnvironmentSnapshot`
    /// 的映射（P1~P7 未落），因此这三项一律传 `None`，`project` 会把对应字段落成
    /// `UNKNOWN("… not collected")`——结构性缺失被如实记录，而不是被省略。
    pub fn environment_fingerprint(
        &self,
        host_entity_id: Option<&str>,
        deployment_entity_id: Option<&str>,
        application_entity_id: Option<&str>,
    ) -> Result<EnvironmentFingerprint, JpaError> {
        let host = match host_entity_id {
            Some(id) => self
                .store
                .get::<jpa_domain::environment::Host>(id)
                .map_err(|error| chained("host", error))?,
            None => None,
        };
        let deployment = match deployment_entity_id {
            Some(id) => self
                .store
                .get::<jpa_domain::application::Deployment>(id)
                .map_err(|error| chained("deployment", error))?,
            None => None,
        };
        let application = match application_entity_id {
            Some(id) => self
                .store
                .get::<jpa_domain::application::Application>(id)
                .map_err(|error| chained("application", error))?,
            None => None,
        };
        Ok(EnvironmentFingerprint::project(
            host.as_ref(),
            None,
            None,
            deployment.as_ref(),
            application.as_ref(),
            None,
        ))
    }

    /// 以调用方交出的观测投影工作负载指纹（WP-P8-002，同 **C3** 纪律）。
    ///
    /// 七个参数**逐一对应** [`WorkloadFingerprint::ISOLATION_DIMENSIONS`]，本层不新造
    /// 维度名：`WorkloadFingerprint::new` 会直接丢弃未知维度（拼错的键不会报错，而是
    /// 让该维永远变成 `NOT-SUPPLIED`，于是两侧被误判为不可比）。因此这里把维度名
    /// 写成一个常量数组能驱动的形式，而不是七个凭记忆写的字符串。
    ///
    /// **不猜负载模型**：负载档猜错的后果是两条不可比基线被合并，正是
    /// `JPA-04-011 §7.7` 污染隔离要防的事。给不出的维度一律
    /// [`FingerprintSlot::Unknown`] 并带上原因（缺失也必须改变哈希，见 `canonical`）。
    ///
    /// 吞吐与数据规模**不在**这里：它们是 [`jpa_domain::fingerprint::WorkloadClass`] 的口径（§6.3），而不是
    /// §6.5 的隔离条件；把吞吐当隔离维会让「同一负载换并发档」被读成两条不可比基线。
    #[allow(clippy::too_many_arguments)]
    pub fn workload_fingerprint(
        &self,
        jvm_version: Option<&str>,
        application_version: Option<&str>,
        container_cpu_quota: Option<&str>,
        instance_spec: Option<&str>,
        request_type: Option<&str>,
        business_period: Option<&str>,
        workload_phase: Option<&str>,
    ) -> WorkloadFingerprint {
        // 维度名从 `domain` 的声明里取，不在此重写一份（重写就会两套漂移）。
        let observed: [Option<&str>; 7] = [
            jvm_version,
            application_version,
            container_cpu_quota,
            instance_spec,
            request_type,
            business_period,
            workload_phase,
        ];
        let reasons = [
            "JVM 版本未从 `jvm_instance` 行给出",
            "应用版本未由调用方给出",
            "容器 CPU 限额未采（环境侧无 `containerized` 行）",
            "实例规格未采（主机侧无 `logical_cpu_count` / 内存容量行）",
            "请求类型分布需 Trace 侧统计，本轮未接入",
            "业务时段需营业日历，本仓库无该数据（R-81）",
            "负载阶段需压测工具声明，本机无该工具（R-81）",
        ];
        let values: Vec<(&'static str, FingerprintSlot)> =
            WorkloadFingerprint::ISOLATION_DIMENSIONS
                .iter()
                .zip(observed.iter().zip(reasons.iter()))
                .map(|(dimension, (value, reason))| {
                    (
                        *dimension,
                        match value {
                            // 规范化走 `domain` 的单一出处：本层再写一份 trim/小写
                            // 就是第二套口径，两套不一致会让哈希对不上。
                            Some(text) => {
                                FingerprintSlot::Known(jpa_domain::fingerprint::normalize(text))
                            }
                            None => FingerprintSlot::Unknown((*reason).to_string()),
                        },
                    )
                })
                .collect();
        WorkloadFingerprint::new(&values)
    }

    /// 按目标读回基线行（`jpa anomaly baseline` 的取数面，WP-P8-003）。
    ///
    /// 目标必给：`performance_baseline.target_id` 是 NOT NULL 列，而本层没有
    /// 「全表扫」通道（`EntityStore` 只提供按列查）。要全局盘点基线请走
    /// `jpa report anomaly --json` 的基线节，而不是在这里造一个无界查询。
    ///
    /// 本层只交出行、**不做可用性过滤**：「这条基线能不能拿来定界」依赖
    /// [`PerformanceBaseline::can_bound`] 与两条指纹是否相等，而那些判定的参数
    /// （最小样本数、当前指纹）在调用方手里——在这里预先过滤就是第二套判定。
    pub fn list_baselines(&self, target_id: &str) -> Result<Vec<PerformanceBaseline>, JpaError> {
        self.store
            .find(
                "target_id",
                jpa_storage::FieldValue::Text(target_id.to_string()),
            )
            .map_err(|error| chained("performance_baseline", error))
    }

    /// 基线看板（`jpa anomaly baseline`，WP-P8-003）。
    ///
    /// 零基线不是「一切正常」：报告必须区分「本目标尚无基线」与「有基线但
    /// 都不可用」，否则空看板会被读成健康声明。两者都返 `Ok`（可审计的结论），
    /// 但 `confidence_limit` 与 `partial` 会把区别写出来。
    pub fn baseline_board(&self, target_id: &str) -> Result<BaselineBoard, JpaError> {
        let min_samples = self.pipeline.policy.min_samples;
        let baselines = self.list_baselines(target_id)?;
        let rows: Vec<BaselineRow> = baselines
            .iter()
            .map(|baseline| {
                let can_bound = baseline.can_bound(min_samples);
                let limit = if !baseline.kind.is_supported() {
                    format!(
                        "{} 类基线属 V1.1+（**C8** 显式 Unsupported），不参与定界",
                        baseline.kind.label()
                    )
                } else if !can_bound {
                    format!(
                        "样本数 {} < 下界 {}：只能报「未定界」而不是「未检出」",
                        baseline.sample_count, min_samples
                    )
                } else {
                    "可参与同指纹比较（仍需调用方给出当前指纹才能完成污染隔离判定）".to_string()
                };
                BaselineRow {
                    id: baseline.id.clone(),
                    metric_id: baseline.metric_id.to_string(),
                    kind: baseline.kind.label(),
                    supported: baseline.kind.is_supported(),
                    workload_class: baseline.workload_class.label().to_string(),
                    sample_count: baseline.sample_count,
                    min_samples,
                    median: presence_text(&baseline.median),
                    quality: baseline.quality.label(),
                    can_bound,
                    isolated_windows: baseline.isolated_windows.len(),
                    environment_fingerprint: baseline.environment_fingerprint.clone(),
                    workload_fingerprint: baseline.workload_fingerprint.clone(),
                    recipe: baseline.recipe.clone(),
                    window: [
                        baseline.window.start.unix_millis(),
                        baseline.window.end.unix_millis(),
                    ],
                    limit,
                }
            })
            .collect();
        let usable = rows
            .iter()
            .filter(|row| row.supported && row.can_bound)
            .count();
        let confidence_limit = if rows.is_empty() {
            format!(
                "目标 {target_id} 下没有任何基线行：统计与趋势臂因此不可用，\
                 本轮只能跑静态阈值臂（§9.3）。空看板**不等于**目标无异常"
            )
        } else if usable == 0 {
            format!(
                "{}/{} 条基线均不可用于定界（原因逐行写出）：本看板不能得出\
                 「偏离基线」也不能得出「符合基线」",
                rows.len(),
                rows.len()
            )
        } else {
            format!(
                "{usable}/{} 条基线可用于定界；结论只在同指纹、同负载档、同单位下成立",
                rows.len()
            )
        };
        Ok(BaselineBoard {
            disclaimers: MonitorService::disclaimers(),
            target_id: target_id.to_string(),
            provenance: ThresholdPolicy::provenance().into_iter().collect(),
            rows,
            partial: usable == 0,
            exit_code: if usable == 0 {
                ExitCode::PartialSuccess
            } else {
                ExitCode::Success
            },
            confidence_limit,
        })
    }

    /// 一条异常的完整解释链（`jpa anomaly explain`）。
    ///
    /// 异常不存在时返 `Ok(None)` 而不是 `Err`：「查无此异常」是一个可审计的结论
    /// （CLI 据此报 §23.1 的 `TARGET_NOT_FOUND`，退出码 4），而 `Err` 会被读成「存储坏了」。
    pub fn explain_anomaly(
        &self,
        anomaly_id: &str,
    ) -> Result<Option<AnomalyExplanation>, JpaError> {
        let anomalies: Vec<jpa_domain::anomaly::PerformanceAnomaly> = self
            .store
            .find("id", jpa_storage::FieldValue::Text(anomaly_id.to_string()))
            .map_err(|error| chained("performance_anomaly", error))?;
        let Some(anomaly) = anomalies.into_iter().next() else {
            return Ok(None);
        };
        let evidence: Vec<AnomalyEvidence> = self
            .store
            .find(
                "anomaly_id",
                jpa_storage::FieldValue::Text(anomaly_id.to_string()),
            )
            .map_err(|error| chained("anomaly_evidence", error))?;
        let runs: Vec<DetectionRun> = self
            .store
            .find(
                "target_id",
                jpa_storage::FieldValue::Text(anomaly.target.entity_id.clone()),
            )
            .map_err(|error| chained("detection_run", error))?;
        // 同目标的多次运行里取「窗口包住本异常窗口」的那一个；都对不上就交 `None`。
        // 不取「最后一个」：把不相干的运行行当成本异常的重算依据，比报「不知道」更坏。
        // 边界不可归档时同样算「对不上」（无法断言包含关系就不能拿它当重算依据）。
        let anomaly_bounds = (
            anomaly.window.start.unix_millis(),
            anomaly.window.end.unix_millis(),
        );
        let run = runs.into_iter().find(|candidate| {
            match (
                candidate.window.start.unix_millis(),
                candidate.window.end.unix_millis(),
                anomaly_bounds,
            ) {
                (Some(start), Some(end), (Some(from), Some(to))) => start <= from && end >= to,
                _ => false,
            }
        });
        Ok(Some(AnomalyExplanation {
            anomaly,
            evidence,
            run,
        }))
    }

    /// 九个静态阈值的出处清单（§8 唯一出处，**R-77** 的反证面）。
    ///
    /// 直接转给 [`ThresholdPolicy::provenance`]，本层不抄一份：抄来的清单会与
    /// 常量漂移，而「阈值是否在评测集上调过」正是靠这份出处可证伪的。
    #[must_use]
    pub fn threshold_provenance() -> [(&'static str, &'static str); 9] {
        ThresholdPolicy::provenance()
    }
}

/// 选项里没给预算时的默认值（唯一出处，避免两个入口各自 `default()` 出一份不同的预算）。
/// 返回**所有权**而不是引用：`AnalysisConstraints` 只提供 `impl Default`（§25.3 的
/// 保守档），没有静态常量可借用，而造一个 `DEFAULT` 常量会与 `default()` 并存成两套。
fn constraints_or_default(constraints: Option<&AnalysisConstraints>) -> AnalysisConstraints {
    constraints.cloned().unwrap_or_default()
}

/// 规则缩减的稳定码 → 「缺的是哪一样」（`JPA-04-012 §21.4` 降级可见）。
///
/// 码本身照原样进报告（它住 `jpa-analysis-root-cause::hypothesis`，与本表是两侧词表）；
/// 表里查不到的码走 [`skip_reason_text`] 的兜底分支只出码、不编一句中文解释。
const SKIP_REASON_TEXT: &[(&str, &str)] = &[
    ("ENVIRONMENT_UNKNOWN", "缺运行环境上下文（§4.4）"),
    ("BASELINE_WINDOW_MISSING", "缺基线时间窗（§4.3 第 3 项）"),
    (
        "TRACE_EVIDENCE_MISSING",
        "缺 Trace 证据引用（§10.7 的判据）",
    ),
    (
        "RULE_VIOLATES_SECTION_6_6",
        "规则模板自身不满足 §6.6 五条，这是规则表的缺陷",
    ),
];

/// 一个缩减码的人读形：`CODE（中文说明）`；未登记的码只出 `CODE`。
fn skip_reason_text(code: &str) -> String {
    SKIP_REASON_TEXT
        .iter()
        .find(|(known, _)| *known == code)
        .map_or_else(|| code.to_string(), |(_, text)| format!("{code}（{text}）"))
}

/// 把 `GenerationOutcome.skipped` 折成可以进 `limitations` 的行。
///
/// 一行必须同时给出「哪条规则」与「为什么没生成」：只有规则号，读者不知道要补什么；
/// 只有原因码，又说不清是哪一族假设缺席。末句是本行的重点——不写它，「本轮未生成」
/// 就会被读成「已经排除」。
fn skipped_readout(skipped: &[(&'static str, &'static str)]) -> Vec<String> {
    skipped
        .iter()
        .map(|(rule_id, code)| {
            // 叶名只用来指认「缺的是哪一类假设」；查不到就不补，不编一个名字。
            let leaf = HypothesisRule::find(rule_id).map_or_else(String::new, |rule| {
                format!("（{}）", rule.leaf)
            });
            format!(
                "规则 {rule_id}{leaf} 本轮未生成假设：{}——撤下是上下文不足，**不等于已排除**（§21.4）",
                skip_reason_text(code)
            )
        })
        .collect()
}

/// [`Presence`] 的文本形：采到了写数值，没采到写原因。
///
/// 不提供 `unwrap_or(0)` 之类的兜底（那正是 §15.1 第 2 条要消灭的写法），也不
/// 自己映射一套原因标签：直接取 [`AbsentReason`] 的 Debug 形，它与其 serde
/// 词表（`SPEC_TAGS`）同源于 domain，报告里出现的因此是同一个词。
fn presence_text(value: &Presence<f64>) -> String {
    match value {
        Presence::Measured(number) => format!("{number}"),
        Presence::Absent(reason) => format!("未观测：{reason:?}"),
    }
}

/// 闭区间窗口（检测器与落库共用一个构造点，避免两处写不同的边界档）。
fn window_of(range: (i64, i64)) -> ObservationWindow {
    ObservationWindow::new(
        Timestamp::from_unix_millis(range.0),
        Timestamp::from_unix_millis(range.1),
        BoundaryType::ClosedClosed,
    )
}

/// 把「槽 → 观测值」的绑定结果摊成 `DomainSignals`。
fn signals_of(bindings: &[(SignalSlot, Option<f64>)]) -> DomainSignals {
    let value_of = |slot: SignalSlot| {
        bindings.iter().find(|(bound, _)| *bound == slot).map_or(
            Presence::Absent(AbsentReason::NotRequested),
            |(_, value)| match value {
                Some(measured) => Presence::Measured(*measured),
                None => Presence::Absent(AbsentReason::NotRequested),
            },
        )
    };
    DomainSignals {
        cpu_utilization: value_of(SignalSlot::CpuUtilization),
        heap_used_ratio: value_of(SignalSlot::HeapUsedRatio),
        heap_valley_rise_bytes_per_second: value_of(SignalSlot::HeapValleyRise),
        gc_time_ratio: value_of(SignalSlot::GcTimeRatio),
        gc_per_minute: value_of(SignalSlot::GcPerMinute),
        thread_count: value_of(SignalSlot::ThreadCount),
        blocked_ratio: value_of(SignalSlot::BlockedRatio),
        safepoint_max_ms: value_of(SignalSlot::SafepointMaxMs),
        top_method_share: value_of(SignalSlot::TopMethodShare),
        p99_latency_ms: value_of(SignalSlot::P99LatencyMs),
        downstream_share: value_of(SignalSlot::DownstreamShare),
    }
}

/// 组输入可靠性（§21.2 的 1/4~4/4 四分量，全部由**实际观测到的**量导出）。
fn reliability_of(
    sample_count: usize,
    pipeline: &DetectionPipeline,
    options: &DetectOptions,
    unwired: &[&'static str],
) -> Reliability {
    let want = SignalSlot::ALL.len();
    let got = want - unwired.len();
    let age_ms = Timestamp::now()
        .unix_millis()
        .map(|now| now.saturating_sub(options.window.1));
    Reliability {
        coverage: CoverageRatio { got, want },
        sufficiency: Sufficiency::evaluate(sample_count, pipeline.policy.min_samples),
        freshness: Freshness::evaluate(
            match age_ms {
                Some(age) => Presence::Measured(age),
                None => Presence::Absent(AbsentReason::Unrecorded),
            },
            options.freshness_budget_ms,
        ),
        // 时间对齐质量与可比性同源：不可比就意味着对齐未被验证（R-80）。
        time_alignment: if options.comparability.is_comparable() {
            QualityState::Observed
        } else {
            QualityState::Inferred
        },
    }
}

/// 由运行记录与选项组出 `detection_run` 行。
///
/// 两个版本串（`detector_type` / `engine_version`）都取自**常量出处**，不留 `None`：
/// §24.5 第 4 条要求结果可重算，缺一个版本串就无法判断重跑会不会给出同一个结论。
#[allow(clippy::needless_pass_by_value)]
fn detection_run_of(record: &DetectionRunRecord, options: &DetectOptions) -> DetectionRun {
    DetectionRun {
        id: record.run_id.clone(),
        target: record.target.clone(),
        detector_type: record.detector_version.to_string(),
        // 规则版本 = 受检域个数 + 策略指纹不可行（`ThresholdPolicy` 无 `Debug` 版本号），
        // 因此如实取 `DETECTOR_VERSION`：它就是本轮规则集的版本出处（§22.2）。
        rule_version: Some(record.detector_version.to_string()),
        // 本轮按 O6 只做规则式（静态阈值 + 稳健统计 + CUSUM），未引入统计模型，
        // 因此模型版本如实为 `None`——写一个假版本号会让「模型臂」看起来已交付。
        model_version: None,
        run_status: if record.blocked {
            "BLOCKED".to_string()
        } else {
            "COMPLETED".to_string()
        },
        window: window_of(options.window),
        quality: Some(DetectionQuality {
            input_coverage: CoverageRatio {
                got: SignalSlot::ALL.len() - record.not_evaluated,
                want: SignalSlot::ALL.len(),
            },
            sample_count: record.sample_count,
            missing_permille: permille_missing(options.bindings.len(), SignalSlot::ALL.len()),
            baseline_quality: if record.blocked {
                QualityState::Unavailable
            } else {
                QualityState::Inferred
            },
            time_alignment: if options.comparability.is_comparable() {
                QualityState::Observed
            } else {
                QualityState::Inferred
            },
            model_confidence: jpa_kernel::Confidence::new(0.0).expect("0.0 必在定义域内"),
            limitation: format!(
                "数据集 {} 的 {} 个绑定；可比性 {}；聚合口径由绑定方声明（§5.2 不猜单位）",
                options.dataset_id,
                options.bindings.len(),
                options.comparability.label()
            ),
        }),
        candidate_count: record.detections,
        anomaly_count: record.detections,
        // 抑制在 §19.5 的生命周期侧发生，本轮编排未做抑制合并，因此如实记 0
        // 而不是记一个「看起来更准」的估算值。
        suppressed_count: 0,
        dataset_id: Some(options.dataset_id.to_string()),
        engine_version: record.detector_version.to_string(),
    }
}

/// 千分缺失率（分母是槽位数，分子是「绑了但没数」的差额）。
fn permille_missing(bound: usize, want: usize) -> u16 {
    if want == 0 {
        return 1000;
    }
    let missing = want.saturating_sub(bound);
    ((missing as u64 * 1000) / want as u64).min(1000) as u16
}

/// 由异常自带的支持证据组出 `anomaly_evidence` 行（§24.4）。
fn anomaly_evidence_of(
    anomaly: &jpa_domain::anomaly::PerformanceAnomaly,
    options: &DetectOptions,
) -> Vec<AnomalyEvidence> {
    anomaly
        .evidence
        .iter()
        .enumerate()
        .map(|(ordinal, evidence)| AnomalyEvidence {
            id: AnomalyEvidence::derived_id(&anomaly.id, ordinal),
            anomaly_id: anomaly.id.clone(),
            evidence_type: ser_tag(&evidence.evidence_type),
            source_id: evidence
                .source_id
                .as_ref()
                .map_or_else(|| options.dataset_id.to_string(), ToString::to_string),
            metric_id: anomaly.metrics.first().cloned(),
            evidence_ref: evidence.source_reference.clone(),
            quality: evidence.quality,
        })
        .collect()
}

/// 由假设的支持 / 反证清单组出 `evidence_relation` 行（**D-257** 的 N:N 承载）。
fn evidence_relations_of(hypothesis: &RootCauseHypothesis) -> Vec<EvidenceRelation> {
    let mut rows = Vec::new();
    for (kind, list) in [
        (EvidenceRelationKind::Supports, &hypothesis.supporting),
        (EvidenceRelationKind::Contradicts, &hypothesis.contradicting),
    ] {
        for evidence in list {
            rows.push(EvidenceRelation {
                id: EvidenceRelation::derived_id(
                    &hypothesis.id,
                    &evidence.evidence_id.to_string(),
                    kind,
                ),
                hypothesis_id: hypothesis.id.clone(),
                evidence_id: evidence.evidence_id.to_string(),
                kind,
                quality: evidence.quality,
                explanation: evidence.title.clone(),
            });
        }
    }
    rows
}

/// 引擎侧计划 → 落库投影（**C4** 复用 `verification_plan` 表）。
fn plan_record_of(
    plan: &VerificationPlan,
    session: &DiagnosticSession,
    gaps: &[GapRecord],
) -> VerificationPlanRecord {
    VerificationPlanRecord {
        id: plan.id.clone(),
        session_id: session.id.clone(),
        hypothesis_id: plan.hypothesis_id.clone(),
        objective: plan.objective.clone(),
        verification_method: plan.method.label().to_string(),
        risk_level: plan.risk_assessment.clone(),
        // 恒取引擎侧的状态，**不在这里推进**：本层无权把计划标成已授权
        // （`VerificationPlan::for_hypothesis` 干脆不接受授权入参，就是这个道理）。
        authorization_status: plan.authorization.label().to_string(),
        steps: plan
            .steps
            .iter()
            .map(|step| step.label().to_string())
            .collect(),
        expected_observations: plan.required_evidence.clone(),
        rollback: plan
            .comparison
            .map_or_else(|| "无变更，无需回滚".to_string(), |arm| format!("{arm:?}")),
        cost_estimate: gaps
            .iter()
            .filter(|gap| gap.hypothesis_id == plan.hypothesis_id)
            .map(|gap| gap.reason.clone())
            .collect::<Vec<String>>()
            .join(" / "),
        plan_status: "PENDING_AUTHORIZATION".to_string(),
    }
}

/// 验证方式 → §17.3 能力（**O5** 的闸门入口，唯一映射出处）。
///
/// 十项里有五项在本仓库没有对应的采集能力（`PassiveObservation` 等只读档走 JMX），
/// 因此映射到最窄的既有能力而不是新造一个 `Capability` 变体——新造变体会让
/// `jpa-security` 的默认策略表出现「未列出的能力」，那才是真风险。
#[must_use]
pub fn capability_for(method: VerificationMethod) -> Capability {
    match method {
        VerificationMethod::PassiveObservation
        | VerificationMethod::HistoricalComparison
        | VerificationMethod::ConfigurationComparison => Capability::ReadJvmProperties,
        VerificationMethod::TargetedProfiling => Capability::DynamicMethodTrace,
        VerificationMethod::JfrRecording => Capability::StartJfrRecording,
        VerificationMethod::ThreadAnalysis => Capability::ThreadDump,
        // 锁分析读的是同一份 Thread Dump 的持锁段（P6 已钉），不新增能力。
        VerificationMethod::LockAnalysis => Capability::ThreadDump,
        VerificationMethod::HeapAnalysis => Capability::HeapDump,
        // 受控压测与受控干预都要改运行期行为：§14.6 末句明令禁止未经授权执行。
        VerificationMethod::ControlledLoadTest | VerificationMethod::ControlledIntervention => {
            Capability::ModifyRuntimeOption
        }
    }
}

/// 验证方式是否必须走显式审批（**O5** 闸门的 `approval_required` 入参出处）。
///
/// 不写死 `false`：§14.6 末句把「会改变目标行为」的验证档列为需特别授权，
/// 而把审批位交给调用方临时决定会让闸门在两次运行里给出不同答案。
#[must_use]
pub fn plan_requires_approval(method: VerificationMethod) -> bool {
    method.requires_special_authorization() || method.mutates_the_target()
}

/// 验证计划 → 闸门入参的诊断计划。
///
/// **不代填 `risk_assessment`**（模块头纪律 1 的闸门面）：根因侧只给人读风险文本，
/// 闸门要的是结构化影响档。留 `None` 会让「影响评估」要素按未评估判红——这正是
/// `jpa rootcause verify-plan` 在没有真机评估时的**正确**行为。
fn plan_to_diagnostic(
    plan: &VerificationPlan,
    constraints: Option<&AnalysisConstraints>,
) -> DiagnosticPlan {
    let constraints = constraints_or_default(constraints);
    let duration_ms = constraints.max_duration_seconds.saturating_mul(1_000);
    let mut target = DiagnosticPlan::new(format!(
        "verify-plan:{} ({})",
        plan.hypothesis_id,
        plan.method.label()
    ));
    target.duration_ms = Some(duration_ms.max(1));
    target.budget = ResourceBudget {
        max_duration_ms: Some(duration_ms.max(1)),
        min_interval_ms: Some(1),
        // 速率上界不由计划给（§14.3 十三项里没有它），因此沿用默认有界档，
        // 而不是从 `resource_budget` 文本里 parse 一个数出来。
        max_event_rate: None,
        max_artifact_bytes: Some(constraints.max_data_bytes.min(u64::from(u32::MAX))),
        max_artifact_count: None,
        allow_drop: Some(true),
    };
    target.objective = plan.objective.clone();
    target.sampling_strategy = Some(plan.method.label().to_string());
    target.authorization_requirements = plan.stop_conditions.clone();
    target.data_sources = vec![plan.target_scope.entity_id.clone()];
    target
}

/// 统一包装落库错误（保留原码并补上「哪张表」，否则一条 `no such column` 无法定位）。
fn chained(table: &str, error: JpaError) -> JpaError {
    error
        .with_operation(format!("diagnosis.persist.{table}"))
        .with_module("jpa-application")
}

/// 枚举 → 落库标签串。
///
/// `data-access::entity_store` 内部有同形的 `pub(crate) fn tag`，而它是 crate 私有项，
/// 本层无法复用。**不在 application 重建一套词表**：这里取的是 serde 序列化出的
/// `SCREAMING_SNAKE_CASE` 串，即与落库列同一个唯一出处（两个枚举都带
/// `#[serde(rename_all = "SCREAMING_SNAKE_CASE")]`）。序列不出去时返回字面
/// `<serialize-error:…>` 而不是空串，否则缺口会被读成「没有类型」。
fn ser_tag<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value).map_or_else(
        |error| format!("<serialize-error:{error}>"),
        |json| match json {
            serde_json::Value::String(text) => text,
            other => other.to_string(),
        },
    )
}

/// 检测输入的查询预算默认值（`from_service` 与 `assembled` 共用一份，避免两处漂移）。
#[must_use]
pub fn default_query_limits() -> QueryLimits {
    QueryLimits::default()
}

/// 供入口层复用的闸门类型别名（避免 CLI 直接 `use jpa_diagnostics`）。
pub type GateReport = jpa_diagnostics::GateReport;

/// 文本 → 枚举的**唯一**反查入口（旗标取值不手抄表）。
///
/// 为什么不与 `label()` 分叉：这些枚举全部带 `#[serde(rename_all =
/// "SCREAMING_SNAKE_CASE")]`，而 `label()` 返的就是落库列里的那串（**D-272** 的
/// 对账口径）。在 CLI 里再写一份 `match text => Variant` 会让「命令行接受的值」
/// 与「库里能读回的值」两个词表各自漂移，而漂移不会报错——它只会让一轮检测
/// 少查一个域。大小写与 `-`/`_` 不敏感是入口便利用，不改写枚举自身。
///
/// 失败话术里的「可用 …」清单由 `all` + `label` 现算：加一个枚举值时清单自动跟着变，
/// 不会出现「文档与错误信息都忘改」的第三套口径。
fn flag<T: Copy>(
    option: &str,
    text: &str,
    all: &[T],
    label: fn(T) -> &'static str,
) -> Result<T, JpaError> {
    let want = normalize_flag(text);
    all.iter()
        .copied()
        .find(|item| label(*item) == want)
        .ok_or_else(|| {
            JpaError::invalid_input(format!(
                "{option} 取值不支持: {text}（可用 {}）",
                all.iter().copied().map(label).collect::<Vec<_>>().join("|")
            ))
            .with_operation(option.to_string())
            .with_exit_code(ExitCode::UsageError)
        })
}

/// 旗标文本的归一形（trim + 大写 + 连字符当分隔符）。
fn normalize_flag(text: &str) -> String {
    text.trim().to_uppercase().replace('-', "_")
}

/// `--domains` 的取值（八个受检域）。
pub fn parse_domain(option: &str, text: &str) -> Result<Domain, JpaError> {
    flag(option, text, &Domain::ALL, Domain::label)
}

/// `--bind` 里的单位项（**7** 个，必须显式给：§5.2 禁「按多数序列猜单位」）。
pub fn parse_metric_unit(option: &str, text: &str) -> Result<MetricUnit, JpaError> {
    flag(option, text, &MetricUnit::ALL, MetricUnit::label)
}

/// `--bind` 里的聚合口径项（§5.4）。
pub fn parse_aggregation(option: &str, text: &str) -> Result<Aggregation, JpaError> {
    flag(option, text, &Aggregation::ALL, Aggregation::label)
}

/// `--scope` 的目标半径（§5.3 六档）。
pub fn parse_target_scope(option: &str, text: &str) -> Result<TargetScope, JpaError> {
    flag(option, text, &TargetScope::ALL, TargetScope::label)
}

/// 本轮可用的 JVM 运行时身份事实（R2 折中：只登记已交代的输入，不推断）。
///
/// `pid == 0` 是 CLI 侧「没给 `--pid`」的缺省表示，不是「目标是 0 号进程」，因此不入
/// 输入集。数据集自报事实（HPROF 头 / thread dump VM_METADATA）当前不由本层读取：
/// 那需要跨数据集拉原始记录，属于 M3（跨 dump 对比）的范围，不在这一步伪接。
fn identity_inputs_of(
    options: &AnalyzeOptions,
) -> Vec<jpa_domain::jvm_identity::JvmRuntimeIdentity> {
    use jpa_domain::jvm_identity::{IdentitySource, JvmRuntimeIdentity};
    if options.pid == 0 {
        return Vec::new();
    }
    vec![JvmRuntimeIdentity::with_pid(
        Some(u64::from(options.pid)),
        IdentitySource::UserSupplied,
    )]
}

/// **M2** 一次症状来源判定的结果。
///
/// 四件一起返回而不是分三步做，是为了堵「嗅探了但忘了压档」这条缝：只要拿到了
/// [`SymptomDecision`]，`source` 与 `dto` 就是同一笔判定的两个侧面，不存在
/// 「读了产物却没标来源」的中间态。
struct SymptomDecision {
    /// 进 [`RootCauseEngineApi::conclude_with`] 的症状来源（**护栏 2** 载体）。
    source: SymptomSource,
    /// 嗅探命中的首位症状；申报路径为 `None`。
    sniffed: Option<SymptomClass>,
    /// 进报告的嗅探段。
    dto: Option<SymptomSniffing>,
    /// 追加进 `limitations` 的行。
    notes: Vec<String>,
}

/// 嗅探空候选的 rc=2 话术（计划 M2 逐字要求：给出下一步可执行的命令）。
fn no_candidate_error(outcome: &SniffOutcome) -> JpaError {
    let read: Vec<String> = outcome
        .inputs
        .iter()
        .filter(|row| row.used)
        .map(|row| format!("{}（{}）", row.path, row.domain))
        .collect();
    JpaError::invalid_input(format!(
        "症状嗅探没有命中 §5.4 任何一类症状：已纳入判定的产物 [{}] 里没有任何一条规则过阈值。\
         本层不为凑一条候选放宽阈值——放宽一次，报告里就没有任何一栏是可信的了。\
         下一步：用 `--symptom <§5.4 标签>` 显式申报，或先跑 `jpa memory analyze` / \
         `jpa thread analyze` 再用 `jpa report <域> --format json` 产出可嗅探的读数\
         （只喂线程报告就只能嗅出线程/锁形态的症状类）。",
        if read.is_empty() {
            "(无)".to_string()
        } else {
            read.join(", ")
        }
    ))
    .with_operation("diagnosis.analyze")
    .with_module("jpa-application")
}

/// 把嗅探结果折成报告 DTO（`jpa-report` 不依赖分析 crate，字段全是纯数据）。
fn to_sniffing_dto(
    outcome: &SniffOutcome,
    selected: &jpa_analysis_root_cause::symptom_sniffer::SniffedSymptom,
) -> SymptomSniffing {
    SymptomSniffing {
        source: SymptomSource::Sniffed.label(),
        selected: selected.characteristic.symptom.label().to_string(),
        inputs: outcome
            .inputs
            .iter()
            .map(|row| SniffInputLine {
                path: row.path.clone(),
                domain: row.domain,
                ok: row.ok,
                used: row.used,
                detail: row.detail.clone(),
            })
            .collect(),
        candidates: outcome
            .candidates
            .iter()
            .map(|candidate| SniffCandidateLine {
                symptom: candidate.characteristic.symptom.label().to_string(),
                rules: candidate.rules.clone(),
                metric: candidate.metric.label(),
                observed: candidate.observed,
                threshold: candidate.threshold,
                confidence: candidate.characteristic.confidence.label(),
                basis: candidate.basis.clone(),
                sources: candidate.sources.clone(),
            })
            .collect(),
        not_sniffable: jpa_analysis_root_cause::symptom_sniffer::NOT_SNIFFABLE
            .iter()
            .map(|(note, why)| (note.label(), *why))
            .collect(),
        cap_note: format!(
            "症状来源 = {} ⇒ 结论态上限压到 POSSIBLE（上限来源：SYMPTOM_INFERRED，\
             规则表与阈值见 docs/JPA-04-012 §5.5）",
            SymptomSource::Sniffed.label()
        ),
    }
}

/// `--symptom` 的症状分类（§5.4 十类）。
pub fn parse_symptom_class(option: &str, text: &str) -> Result<SymptomClass, JpaError> {
    flag(option, text, &SymptomClass::ALL, SymptomClass::label)
}

/// `--method` 的验证方式（§14 十档）。
pub fn parse_verification_method(option: &str, text: &str) -> Result<VerificationMethod, JpaError> {
    flag(
        option,
        text,
        &VerificationMethod::ALL,
        VerificationMethod::label,
    )
}

/// `--kind` 的证据关系类型（§7.7 七类）。
pub fn parse_relation_kind(option: &str, text: &str) -> Result<EvidenceRelationKind, JpaError> {
    flag(
        option,
        text,
        &EvidenceRelationKind::ALL,
        EvidenceRelationKind::label,
    )
}

/// `--comparability` 的可比性档（硬门输入）。
///
/// 只接受两值：`INDETERMINATE` 带一个原因载荷，不是一个可输入的「档名」——要表达
/// 「不可判定」就不传本选项，由入口给默认值并要调用方显式说明原因（见
/// [`parse_indeterminate_reason`]）。
pub fn parse_comparability(option: &str, text: &str) -> Result<ComparableState, JpaError> {
    flag(
        option,
        text,
        &[ComparableState::Direct, ComparableState::Mapped],
        ComparableState::label,
    )
}

/// `--incomparable-because` 的原因项（只在未给 `--comparability` 时参与构造）。
pub fn parse_indeterminate_reason(
    option: &str,
    text: &str,
) -> Result<IndeterminateReason, JpaError> {
    flag(
        option,
        text,
        &[
            IndeterminateReason::NotNormalizable,
            IndeterminateReason::NoClockMapping,
            IndeterminateReason::MappingNotVerified,
            IndeterminateReason::UncertaintyOverlap,
            IndeterminateReason::RelativeWithoutAnchor,
            IndeterminateReason::UnknownScale,
        ],
        IndeterminateReason::label,
    )
}

/// `--target-type` 的实体类型（§24.1 十八值 + 兼容位 `UNKNOWN`）。
///
/// 该枚举没有 `label()`，而落库列写的是它的 serde 标签，因此这里**取 serde 标签**而
/// 不再抄一张表（[`ser_tag`] 就是落库用的同一个函数）。`Unknown` 不可由文本选出：
/// 它是 `#[serde(other)]` 的兜底位，接受它等于接受一个拼错的输入并把异常挂到
/// 「未知实体」上（§4.3 的承重反例）。
pub fn parse_entity_type(option: &str, text: &str) -> Result<EntityType, JpaError> {
    let want = normalize_flag(text);
    EntityType::ALL
        .into_iter()
        .filter(|kind| *kind != EntityType::Unknown)
        .find(|kind| ser_tag(kind) == want)
        .ok_or_else(|| {
            JpaError::invalid_input(format!(
                "{option} 取值不支持: {text}（可用 {}；UNKNOWN 不可作为目标身份）",
                EntityType::ALL
                    .into_iter()
                    .filter(|kind| *kind != EntityType::Unknown)
                    .map(|kind| ser_tag(&kind))
                    .collect::<Vec<_>>()
                    .join("|")
            ))
            .with_operation(option.to_string())
            .with_exit_code(ExitCode::UsageError)
        })
}

/// 入口层的七档数据质量取值（由弱到强，与 `QualityState::ALL` 同一顺序）。
///
/// 不直接开 `QualityState::parse` 给 CLI：它返 `Option` 且不带话术，入口层会为了
/// 「可用 …」再抄一份清单。本函数把两者收在一处，清单仍由 `ALL` + `label()` 现算。
pub fn parse_quality_state(option: &str, text: &str) -> Result<QualityState, JpaError> {
    flag(option, text, &QualityState::ALL, QualityState::label)
}

/// 计划还缺 §14.4 的哪几步（入口层只拿标签串，不 `use jpa_analysis_root_cause`）。
///
/// 不把它放进 [`PlanLine`] 的现有列：`admitted` 说的是「八要素闸门」，而「十步未齐」
/// 说的是「这份计划还不能提交授权」——两件事必须能分开读，合列就会把「闸门放行」
/// 读成「计划已完备」。
#[must_use]
pub fn plan_missing_steps(plan: &VerificationPlan) -> Vec<&'static str> {
    plan.missing_steps()
        .iter()
        .map(|step| step.label())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_security::DenyAllAuthorization;
    use jpa_storage::{OpenOptions, Storage, WorkspaceLayout};

    const T0: i64 = 1_700_000_000_000;

    fn target() -> EntityRef {
        EntityRef::new(jpa_domain::relation::EntityType::JvmInstance, "jvm-1").expect("身份非空")
    }

    fn detect_options(dataset_id: DatasetId, store_bindings: Vec<SignalBinding>) -> DetectOptions {
        DetectOptions {
            dataset_id,
            target: target(),
            domains: Vec::new(),
            bindings: store_bindings,
            window: (T0, T0 + 60_000),
            comparability: ComparableState::Direct,
            impact_share: 0.5,
            freshness_budget_ms: 5_000,
            persist: true,
        }
    }

    /// 临时工作区 + 一个已 `READY` 的数据集（**O5** 的取数边界：没有可读数数据集
    /// 时 `detect` 必须报错而不是跑空，否则「拿不到数据」会被读成「没有异常」）。
    fn service() -> (tempfile::TempDir, DiagnosisService, DatasetId) {
        let dir = tempfile::tempdir().expect("临时目录");
        let layout = WorkspaceLayout::new(dir.path());
        layout.ensure().expect("建立工作区目录布局");
        let storage = Storage::open(&layout, &OpenOptions::default()).expect("打开正式存储");
        let diagnostics = DiagnosticService::with_authorization(
            std::sync::Arc::new(DenyAllAuthorization),
            std::sync::Arc::new(jpa_security::MemoryApprovalStore::default()),
            std::sync::Arc::new(jpa_audit::SecuredAuditLog::new(std::sync::Arc::new(
                jpa_audit::MemoryAuditSink::new(),
            ))),
            "tester",
        );
        let workspace_id = WorkspaceId::new();
        let service = DiagnosisService::assembled(
            jpa_data_access::EntityStore::new(storage),
            workspace_id,
            ThresholdPolicy::default(),
            diagnostics,
        );
        let created = service
            .datasets()
            .create(
                workspace_id,
                jpa_storage::DatasetType::Metric,
                Timestamp::from_unix_millis(T0),
            )
            .expect("建数据集");
        service
            .datasets()
            .mark_ingested(
                created.id,
                120,
                4_096,
                jpa_storage::TimeRangeRecord::closed(T0, T0 + 60_000),
                true,
                Timestamp::from_unix_millis(T0 + 60_000),
            )
            .expect("推进到 READY");
        (dir, service, created.id)
    }

    /// 往库里写一个单点指标（`collect_signals` 的唯一取数路径就是 `metric_point` 行）。
    fn seed_metric(
        service: &DiagnosisService,
        at: &Timestamp,
        slot: SignalSlot,
        unit: MetricUnit,
        value: f64,
    ) -> SignalBinding {
        use jpa_domain::kernel::{
            DataLocation, DataSourceId, Provenance, SourceKind, SourceMetadata,
        };
        use jpa_domain::metric::{MetricPoint, MetricValue};

        let metric_id = jpa_domain::ids::MetricId::new();
        let point = MetricPoint::new(
            metric_id,
            Timestamp::from_unix_millis(T0 + 1_000),
            MetricValue::Floating(value),
            QualityState::Observed,
            Provenance::captured(
                SourceMetadata {
                    id: DataSourceId::new(),
                    kind: SourceKind::Synthetic,
                    display_name: slot.label().to_string(),
                    schema_version: None,
                    producer_version: None,
                    parser_version: None,
                    dataset_version: None,
                    engine_version: None,
                    quality: QualityState::Observed,
                    size: None,
                },
                DataLocation::file("poc-17"),
            ),
        );
        service
            .store()
            .put(service.workspace_id, at.clone(), &point)
            .expect("写指标点");
        SignalBinding {
            slot,
            metric_id: metric_id.to_string(),
            unit,
            aggregation: Aggregation::Mean,
        }
    }

    /// **本轮修的口径缺陷**：一条诚实标注 `millis` 的序列必须**以毫秒**落进
    /// `safepoint_max_ms` / `p99_latency_ms`。修之前 `normalize` 把它折成纳秒（×1e6）
    /// 后直接拿去和 `ThresholdPolicy` 的毫秒阈值比 ⇒ 两域对任何非零观测都判红。
    #[test]
    fn a_millis_series_reaches_the_ms_slot_in_millis_not_nanos() {
        let (_dir, service, _dataset_id) = service();
        let at = Timestamp::from_unix_millis(T0);
        let bindings = vec![
            seed_metric(
                &service,
                &at,
                SignalSlot::SafepointMaxMs,
                MetricUnit::Millis,
                4.8,
            ),
            seed_metric(
                &service,
                &at,
                SignalSlot::P99LatencyMs,
                MetricUnit::Millis,
                120.0,
            ),
        ];
        let (signals, unwired, total) = service.collect_signals(&bindings).expect("绑定合法");
        assert_eq!(total, 2);
        // `unwired` 是「没绑的槽」全清单（11 - 已绑），所以这里只能断言已绑的
        // 两个槽**不**出现在里面，不能断言它空。
        assert!(
            !unwired.contains(&"safepoint_max_ms"),
            "绑了的槽被判未接线：{unwired:?}"
        );
        assert!(
            !unwired.contains(&"p99_latency_ms"),
            "绑了的槽被判未接线：{unwired:?}"
        );
        assert!(
            (signals.safepoint_max_ms.value().copied().unwrap_or(0.0) - 4.8).abs() < 1e-9,
            "safepoint_max_ms 被折算成 {:?}，不再是声明的毫秒口径",
            signals.safepoint_max_ms.value()
        );
        assert!(
            (signals.p99_latency_ms.value().copied().unwrap_or(0.0) - 120.0).abs() < 1e-9,
            "p99_latency_ms 被折算成 {:?}",
            signals.p99_latency_ms.value()
        );
        // 反证面：阈值在下方时不得触发（4.8 ms < 200 ms）。
        let verdict = jpa_analysis_anomaly::domains::detect_domain(
            Domain::JvmInternal,
            &signals,
            &ThresholdPolicy::default(),
            T0,
        );
        assert!(
            verdict.detections.is_empty(),
            "4.8 ms 的停顿被判成 safepoint 越界——正是单位放大造成的误报"
        );
    }

    /// `Percent` 源序列要落到比值槽（归一后就是 0~1）；把时间量绑给比值槽
    /// 必须落缺口而不是猜一个换算系数。
    #[test]
    fn a_percent_series_lands_on_a_ratio_slot_and_a_mismatch_becomes_a_gap() {
        let (_dir, service, _dataset_id) = service();
        let at = Timestamp::from_unix_millis(T0);
        let ok = seed_metric(
            &service,
            &at,
            SignalSlot::BlockedRatio,
            MetricUnit::Percent,
            30.0,
        );
        let (signals, unwired, _) = service.collect_signals(&[ok]).expect("绑定合法");
        assert!(
            (signals.blocked_ratio.value().copied().unwrap_or(0.0) - 0.3).abs() < 1e-9,
            "Percent 未归一到 0~1"
        );
        assert!(
            !unwired.contains(&"blocked_ratio"),
            "Percent 归一后的值应能直接落比值槽：{unwired:?}"
        );

        // 反证：毫秒序列（归一后是纳秒）绑给 `blocked_ratio`（比值槽）——口径
        // 不可换算，必须落缺口而不是猜一个系数。
        let bad = seed_metric(
            &service,
            &at,
            SignalSlot::BlockedRatio,
            MetricUnit::Millis,
            5.0,
        );
        let (signals, unwired, _) = service.collect_signals(&[bad]).expect("绑定合法但口径不合");
        assert!(
            signals.blocked_ratio.is_absent(),
            "时间量被折算进了比值槽，那是编数据"
        );
        assert!(
            unwired.contains(&"blocked_ratio"),
            "口径不匹配没进缺口清单：{unwired:?}"
        );
    }

    /// **PD-90 反证**：信号槽清单必须与 `DomainSignals` 的字段一一对应。
    /// 加一个槽而不在这里接线，本用例当场判红——否则「没接线的槽」会静默变成
    /// 「该域已评估且正常」，那正是漏报的形态。
    #[test]
    fn the_signal_slots_are_exactly_the_detector_input_fields() {
        let json = serde_json::to_value(DomainSignals::default()).expect("可序列化");
        let object = json.as_object().expect("结构体序列化成对象");
        assert_eq!(
            object.len(),
            SignalSlot::ALL.len(),
            "`DomainSignals` 字段数与 `SignalSlot::ALL` 不再相等"
        );
        for slot in SignalSlot::ALL {
            assert!(
                object.contains_key(slot.label()),
                "槽 {slot:?} 的标签 {} 在 `DomainSignals` 里没有同名字段",
                slot.label()
            );
            assert_eq!(SignalSlot::parse(slot.label()), Some(slot));
        }
        assert_eq!(SignalSlot::parse("no_such_slot"), None, "反查不得兜底");
    }

    /// **模块头纪律 1**：没绑定的槽必须是 `Absent(NotRequested)`，**绝不能**是 0.0。
    #[test]
    fn an_unbound_slot_stays_absent_instead_of_zero() {
        let (_dir, service, _dataset_id) = service();
        let (signals, unwired, total) = service.collect_signals(&[]).expect("空绑定合法");
        assert_eq!(total, 0);
        assert_eq!(unwired.len(), SignalSlot::ALL.len());
        assert_eq!(signals, DomainSignals::default());
        for slot in SignalSlot::ALL {
            let present: &Presence<f64> = match slot {
                SignalSlot::CpuUtilization => &signals.cpu_utilization,
                SignalSlot::HeapUsedRatio => &signals.heap_used_ratio,
                SignalSlot::HeapValleyRise => &signals.heap_valley_rise_bytes_per_second,
                SignalSlot::GcTimeRatio => &signals.gc_time_ratio,
                SignalSlot::GcPerMinute => &signals.gc_per_minute,
                SignalSlot::ThreadCount => &signals.thread_count,
                SignalSlot::BlockedRatio => &signals.blocked_ratio,
                SignalSlot::SafepointMaxMs => &signals.safepoint_max_ms,
                SignalSlot::TopMethodShare => &signals.top_method_share,
                SignalSlot::P99LatencyMs => &signals.p99_latency_ms,
                SignalSlot::DownstreamShare => &signals.downstream_share,
            };
            assert_eq!(
                present,
                &Presence::Absent(AbsentReason::NotRequested),
                "{slot:?} 被折算成了数值"
            );
        }
    }

    /// 零绑定的一轮**不得**被读成「目标健康」：`reads_as_clean` 必须为假，
    /// 且 11 个槽全部出现在缺口清单里（§21.4 降级可见）。
    #[test]
    fn a_run_with_no_signals_is_not_reported_as_clean() {
        let (_dir, service, dataset_id) = service();
        let report = service
            .detect(&detect_options(dataset_id, Vec::new()))
            .expect("零绑定合法但无观测");
        assert_eq!(report.detections, 0);
        assert!(!report.reads_as_clean);
        assert!(report.partial);
        assert_eq!(report.unwired_slots.len(), SignalSlot::ALL.len());
        assert!(
            report.rows_written > 0,
            "运行记录必须落库，否则无法回答「查过没有」"
        );
    }

    /// `--dry-run` 臂：跑完整判定但一行不写。
    #[test]
    fn a_dry_run_writes_no_rows_but_still_reports() {
        let (_dir, service, dataset_id) = service();
        let mut options = detect_options(dataset_id, Vec::new());
        options.persist = false;
        let report = service.detect(&options).expect("dry-run 不写库");
        assert_eq!(report.rows_written, 0);
        assert!(report.partial, "未落库必须标部分结果");
    }

    /// blocked 运行记录的可读面（Err 臂与「域未齐」臂共用同一个折叠函数，
    /// 因此这里直接钉住它的三个承重字段）。
    #[test]
    fn a_blocked_run_row_keeps_the_detector_version_and_status() {
        let (_dir, _service, dataset_id) = service();
        let record = DetectionRunRecord {
            run_id: "run-blocked".to_string(),
            target: target(),
            detections: 0,
            not_evaluated: 8,
            blocked: true,
            detector_version: jpa_analysis_anomaly::DETECTOR_VERSION,
            sample_count: 0,
        };
        let row = detection_run_of(&record, &detect_options(dataset_id, Vec::new()));
        assert_eq!(row.run_status, "BLOCKED");
        assert_eq!(row.detector_type, jpa_analysis_anomaly::DETECTOR_VERSION);
        // §24.5「结果可重算」：缺版本串就无法判断重跑会不会给出同一结论。
        assert_eq!(
            row.rule_version.as_deref(),
            Some(jpa_analysis_anomaly::DETECTOR_VERSION)
        );
        assert_eq!(row.engine_version, jpa_analysis_anomaly::DETECTOR_VERSION);
        // 模型臂本轮未做（O6），版本串必须如实为 None 而不是一个假号。
        assert_eq!(row.model_version, None);
        assert_eq!(row.anomaly_count, 0);
        assert_eq!(row.suppressed_count, 0);
        assert!(!record.reads_as_clean());
        let quality = row.quality.expect("质量段必填");
        assert_eq!(
            quality.baseline_quality,
            QualityState::Unavailable,
            "被拦下的一轮基线质量不得读成可用"
        );
    }

    /// **O5 / WP-P8-011**：验证计划只能被「准入判定」，本层没有执行入口，
    /// 且默认拒绝下仍必须留下可回查的审计引用。
    #[test]
    fn a_verification_plan_is_admitted_not_executed_and_always_audited() {
        let (_dir, service, _dataset_id) = service();
        let mut plan = VerificationPlan {
            id: "plan-1".to_string(),
            hypothesis_id: "H-1".to_string(),
            objective: "确认 GC 占比上升是否由堆容量不足导致".to_string(),
            method: VerificationMethod::HeapAnalysis,
            required_evidence: vec!["dominator tree".to_string()],
            target_scope: target(),
            time_window: None,
            preconditions: Vec::new(),
            resource_budget: "64 MiB / 300 s".to_string(),
            risk_assessment: "STOPS_WORLD".to_string(),
            authorization: jpa_analysis_root_cause::verification::AuthorizationState::NotRequested,
            expected_result: String::new(),
            stop_conditions: vec!["采集超过预算即停".to_string()],
            steps: Vec::new(),
            comparison: None,
        };
        let line = service
            .admit_verification_plan(&plan, 4242, true)
            .expect("闸门判定不是错误");
        assert!(!line.admitted, "默认拒绝下不得放行任何采集动作");
        assert!(line.audit_ref.is_some(), "被拒也必须能回查");
        assert_eq!(line.method, VerificationMethod::HeapAnalysis.label());
        assert_eq!(line.authorization, "NOT_REQUESTED");
        // 只读档也要审批位：§14.6 末句把「改变目标行为」的档列为需特别授权。
        assert!(plan_requires_approval(
            VerificationMethod::ControlledIntervention
        ));
        assert!(!plan_requires_approval(
            VerificationMethod::PassiveObservation
        ));
        // 闸门入参不得替计划推进授权态。
        plan.authorization = jpa_analysis_root_cause::verification::AuthorizationState::Granted;
        assert_eq!(
            plan_to_diagnostic(&plan, None).objective,
            plan.objective,
            "计划目标必须原样送闸门"
        );
    }

    /// **C1 的唯一词表** + 十项验证方式都必须在 §17.3 的九个能力里落位，
    /// 不得为根因侧新造 `Capability` 变体（新造会让默认策略表出现「未列出的能力」）。
    #[test]
    fn every_verification_method_maps_onto_an_existing_capability() {
        let known: Vec<&str> = jpa_security::Capability::ALL
            .iter()
            .map(|capability| capability.label())
            .collect();
        for method in VerificationMethod::ALL {
            let capability = capability_for(method);
            assert!(
                known.contains(&capability.label()),
                "{method:?} 映射到了词表外的能力 {}",
                capability.label()
            );
        }
        // 反向：不得有两个「无法区分」的映射被读成同一个采集动作。
        assert_eq!(
            capability_for(VerificationMethod::ThreadAnalysis),
            capability_for(VerificationMethod::LockAnalysis),
            "锁分析读的是同一份 Thread Dump 的持锁段（P6 已钉）"
        );
    }

    /// 落库标签的唯一出处：`ser_tag` 必须命中 `EvidenceType` 自己声明的
    /// `SCREAMING_SNAKE_CASE` 标签集，否则 `anomaly_evidence.evidence_type`
    /// 就会写出库里查不到的值。
    ///
    /// `Unknown` 是例外：它是 `#[serde(other)]` 的未记录态（读回历史行里的
    /// 未知类型时落它），本来就不在 `SPEC_TAGS` 的 13 个规范标签里。
    #[test]
    fn the_serialized_tag_lands_inside_the_persisted_vocabulary() {
        use jpa_domain::finding::EvidenceType;
        assert_eq!(EvidenceType::ALL.len(), EvidenceType::SPEC_TAGS.len() + 1);
        for evidence_type in EvidenceType::ALL {
            let tag = ser_tag(&evidence_type);
            if evidence_type == EvidenceType::Unknown {
                assert_eq!(tag, "UNKNOWN", "未记录态不得被读成某个具体类型");
                continue;
            }
            assert!(
                EvidenceType::SPEC_TAGS.contains(&tag.as_str()),
                "{evidence_type:?} 落出了词表外的标签 {tag}"
            );
        }
    }

    /// 预算的**唯一出处**：`AnalysisConstraints` 只提供 `impl Default`，
    /// 编排层不得另立一份常量（两套默认预算会闸门与引擎各判一次）。
    #[test]
    fn the_default_budget_is_conservative_and_single_sourced() {
        let constraints = constraints_or_default(None);
        assert_eq!(constraints, AnalysisConstraints::default());
        assert!(constraints.read_only, "默认必须只读（§25.1）");
        assert_eq!(constraints.max_concurrent_collections, 1);
        let given = AnalysisConstraints {
            max_duration_seconds: 7,
            ..AnalysisConstraints::default()
        };
        assert_eq!(constraints_or_default(Some(&given)).max_duration_seconds, 7);
        // 闸门入参必须真的带上这份预算，否则「调用方给了预算」是句空话。
        let plan = VerificationPlan {
            id: "plan-budget".to_string(),
            hypothesis_id: "H-1".to_string(),
            objective: "o".to_string(),
            method: VerificationMethod::PassiveObservation,
            required_evidence: Vec::new(),
            target_scope: target(),
            time_window: None,
            preconditions: Vec::new(),
            resource_budget: String::new(),
            risk_assessment: String::new(),
            authorization: jpa_analysis_root_cause::verification::AuthorizationState::NotRequested,
            expected_result: String::new(),
            stop_conditions: Vec::new(),
            steps: Vec::new(),
            comparison: None,
        };
        let gate_plan = plan_to_diagnostic(&plan, Some(&given));
        assert_eq!(gate_plan.budget.max_duration_ms, Some(7_000));
        assert!(
            gate_plan.budget.max_event_rate.is_none(),
            "§14.3 十三项里没有速率上界，不得从文本里 parse 一个出来"
        );
    }

    /// **D-119 写侧**：同一 `request_id` 重放必须整行替换，不得长出第二行。
    #[test]
    fn a_collection_session_row_is_idempotent_on_the_request_id() {
        let (_dir, service, _dataset_id) = service();
        let record = CollectionSessionRecord {
            session_id: jpa_domain::ids::CollectionSessionId::new(),
            request_id: "req-1".to_string(),
            operation: "jfr-start".to_string(),
            jvm_instance_id: None,
            target_pid: 4242,
            session_state: "COMPLETED".to_string(),
            protocol_version: None,
            started_at: Timestamp::from_unix_millis(T0),
            ended_at: Some(Timestamp::from_unix_millis(T0 + 1_000)),
            cancel_reason: None,
            error_code: None,
            error_message: None,
            artifact_count: 1,
            // `None` 与 `Some(0)` 是两件事（migration.rs 的列注释原文）。
            dropped_count: None,
            budget: None,
        };
        let first = service
            .record_collection_session(&record)
            .expect("写侧接入可用");
        let second = service
            .record_collection_session(&record)
            .expect("同键重放合法");
        assert_eq!(first, second, "同 request_id 必须是同一行");
        let read_back = service
            .collection_session(&first)
            .expect("读回")
            .expect("行存在");
        assert_eq!(read_back.request_id, "req-1");
        assert_eq!(
            read_back.protocol_version, None,
            "桥侧未回读时落 NULL，不得退回本端常量"
        );
        assert_eq!(read_back.dropped_count, None);
    }

    fn analyze_options(session_id: &str) -> AnalyzeOptions {
        AnalyzeOptions {
            session_id: session_id.to_string(),
            clock_source: None,
            target: target(),
            scope: TargetScope::JvmInstance,
            problem_statement: "GC 时间占比上升，p99 变慢".to_string(),
            symptom: Some(SymptomClass::ExecutionSlowdown),
            sniff_symptom: false,
            sniff_inputs: Vec::new(),
            window: (T0, T0 + 60_000),
            baseline: Some((T0 - 600_000, T0 - 60_000)),
            anomaly_refs: vec!["an-run-1".to_string()],
            evidence_refs: Vec::new(),
            environment: None,
            workload: None,
            application_version: Some("order-service".to_string()),
            data_quality: QualityState::Observed,
            constraints: None,
            pid: 4242,
            production: true,
            persist: true,
        }
    }

    /// 一条可落库的证据行（极性故意留默认的 `UNKNOWN`：极性由 `evidence_relation`
    /// 的边类型投影，这正是 **D-269** 「关系词表信息量更大」的用武之地）。
    fn evidence_row(tag: &str, quality: QualityState) -> Evidence {
        use jpa_domain::finding::EvidenceType;
        let mut item = Evidence::new(
            jpa_kernel::EvidenceId::new(),
            EvidenceType::MetricEvidence,
            format!("GC 停顿上升观测 {tag}"),
            format!("jfr:rec-{tag}"),
        )
        .expect("必填四项非空");
        item.quality = quality;
        item.observation_time = Some(ObservationWindow::new(
            Timestamp::from_unix_millis(T0 + 1_000),
            Timestamp::from_unix_millis(T0 + 2_000),
            BoundaryType::ClosedClosed,
        ));
        item
    }

    /// **D-276** 的反面：没有关系边时，证据台账必须是零且报告得说清为什么。
    #[test]
    fn no_relation_edge_means_no_support_and_the_ledger_says_so() {
        let (_dir, service, _dataset) = service();
        let report = service
            .analyze(&analyze_options("sess-no-edge"))
            .expect("一轮根因分析可跑通");
        assert_eq!(report.evidence.relations, 0, "空库不该凭空读出关系边");
        assert_eq!(report.evidence.attached, 0, "没有极性边就没有支持证据");
        assert!(
            !report.actionable,
            "零支持证据不得报可行动结论，实际：{}",
            report.status
        );
        assert!(
            !report.gate.unmet.is_empty(),
            "闸门未过时必须逐条写出差在哪（§16.5 末句）"
        );
        assert!(
            report.ranking.iter().all(|line| line.supporting == 0),
            "排序行里的支持计数必须与台账一致"
        );
    }

    /// **D-276** 的正面：登记一条 `SUPPORTS` 边后，证据必须真的进假设与排序。
    ///
    /// 修之前 `evaluate(hypothesis, &[])` 不看任何证据，本断言必失败。
    #[test]
    fn a_supports_edge_actually_lifts_the_hypothesis_off_zero_support() {
        let (_dir, service, _dataset) = service();
        let at = Timestamp::from_unix_millis(T0 + 30_000);
        let first = service
            .analyze(&analyze_options("sess-edge"))
            .expect("第一轮先假设落库");
        assert_eq!(first.evidence.attached, 0, "第一轮必须还是零支持");

        let head = first.ranking[0].id.clone();
        let mut ids = Vec::new();
        for tag in ["e1", "e2"] {
            let item = evidence_row(tag, QualityState::Observed);
            ids.push(item.evidence_id.to_string());
            service
                .store
                .put(service.workspace_id, at.clone(), &item)
                .expect("证据行可落库");
        }
        for id in &ids {
            service
                .relate_evidence(
                    &head,
                    id,
                    EvidenceRelationKind::Supports,
                    QualityState::Observed,
                    "GC 停顿上升与堆容量不足假设同窗".to_string(),
                    &at,
                )
                .expect("极性边可登记");
        }

        // 重跑同一个会话：假设 ID 同源，因此刚登记的两条边必须被装载。
        let again = service
            .analyze(&analyze_options("sess-edge"))
            .expect("第二轮可重算");
        assert_eq!(again.evidence.relations, 2, "两条边都要读到");
        assert_eq!(again.evidence.resolved, 2, "原件都在库里");
        assert_eq!(again.evidence.incoherent, 0, "投影后的极性不应与关系打架");
        assert_eq!(again.evidence.attached, 2, "两条支持证据必须真的装上");
        let lifted = again
            .ranking
            .iter()
            .find(|line| line.id == head)
            .expect("头名假设仍在排序里");
        assert_eq!(lifted.supporting, 2, "排序行的支持计数必须跟上装载结果");
        assert!(
            lifted.confidence > first.ranking[0].confidence,
            "有两条支持证据后置信必须高于零支持：{} > {}",
            lifted.confidence,
            first.ranking[0].confidence
        );
        // 目标身份与时间兼容仍未成立（本轮没有异常行、没给时钟源），所以不得跳进强态。
        assert!(
            !matches!(
                again.status.as_str(),
                "CONFIRMED" | "STRONGLY_SUPPORTED" | "PROBABLE"
            ),
            "三条跨模块判据未全过时不得升档，实际：{}",
            again.status
        );
    }

    /// 写侧两道预校验：悬空引用与质量注水。
    #[test]
    fn relate_evidence_refuses_dangling_references_and_quality_inflation() {
        let (_dir, service, _dataset) = service();
        let at = Timestamp::from_unix_millis(T0 + 40_000);
        let first = service
            .analyze(&analyze_options("sess-refuse"))
            .expect("假设落库");
        let head = first.ranking[0].id.clone();

        // 1/2 极性边引用不存在的原件 → TARGET_NOT_FOUND（§7.4）。
        let dangling = service
            .relate_evidence(
                &head,
                "00000000-0000-4000-8000-000000000000",
                EvidenceRelationKind::Supports,
                QualityState::Observed,
                "悬空引用".to_string(),
                &at,
            )
            .expect_err("极性边不得引用不存在的原件");
        assert_eq!(dangling.exit_code(), ExitCode::TargetNotFound);

        // 2/2 关系质量高于证据自身质量 → 注水判红（R-75）。
        let weak = evidence_row("weak", QualityState::Inferred);
        let weak_id = weak.evidence_id.to_string();
        service
            .store
            .put(service.workspace_id, at.clone(), &weak)
            .expect("证据行可落库");
        assert!(service
            .relate_evidence(
                &head,
                &weak_id,
                EvidenceRelationKind::Supports,
                QualityState::Verified,
                "把 INFERRED 读成 VERIFIED".to_string(),
                &at,
            )
            .is_err());
        // 而同一证据按自身质量登记则合法（不是「一律拒」）。
        assert!(service
            .relate_evidence(
                &head,
                &weak_id,
                EvidenceRelationKind::Supports,
                QualityState::Inferred,
                "如实登记".to_string(),
                &at,
            )
            .is_ok());
    }

    /// **Stage 7 承诺的那一笔**：假设可以在会话之前被构造（所以 `session_id` 是
    /// `Option`），但**落库前必须刷上会话号**——否则 `hypothesis` 表里会有一批
    /// 「不属于任何诊断会话」的孤儿行，§21.4 的回溯链当场断掉。
    #[test]
    fn every_persisted_hypothesis_carries_the_session_it_was_generated_in() {
        let (_dir, service, _dataset) = service();
        let options = analyze_options("sess-7");
        let report = service.analyze(&options).expect("一轮根因分析可跑通");
        // 会话号由引擎命名空间化（`session:{context.id}`）：报告里必须是**引擎的**
        // 那个号，而不是调用方传进来的裸号，否则按报告号去库里查会查不到。
        assert_eq!(report.session_id, "session:sess-7");
        assert!(report.rows_written > 0, "会话/假设/计划/结论五组都必须落库");
        let stored = service
            .hypotheses_for_session(&report.session_id)
            .expect("按会话读回假设");
        assert_eq!(
            stored.len(),
            report.hypotheses,
            "报告里的假设数与库里的行数不一致"
        );
        assert!(!stored.is_empty(), "执行变慢症状必须生成至少一条假设");
        for hypothesis in &stored {
            assert_eq!(
                hypothesis.session_id.as_deref(),
                Some(report.session_id.as_str()),
                "假设 {} 没有刷上会话号",
                hypothesis.id
            );
        }
        // 免责声明必须排在任何计数之前（R-82：结论被外推的第一道防线）。
        assert!(!report.disclaimers.is_empty());
    }

    /// 不建立第二套安全逻辑：**没有一份计划能被本层执行**，且默认拒绝下
    /// 「被拦下」仍是 `Ok`（一个可审计的判定，而不是一个错误）。
    #[test]
    fn analyze_admits_plans_through_the_same_gate_and_never_runs_them() {
        let (_dir, service, _dataset) = service();
        let report = service
            .analyze(&analyze_options("sess-gate"))
            .expect("一轮根因分析可跑通");
        for line in &report.plans {
            assert!(!line.admitted, "默认拒绝下计划 {} 不得被放行", line.id);
            assert!(line.audit_ref.is_some(), "被拒也必须能回查：{}", line.id);
            assert_eq!(line.authorization, "NOT_REQUESTED");
        }
        // 结论态必须取 §16.2 六态之一（**C1** 的唯一词表），不得出现 UNKNOWN/REJECTED。
        const VOCABULARY: [&str; 6] = [
            "CONFIRMED",
            "STRONGLY_SUPPORTED",
            "PROBABLE",
            "POSSIBLE",
            "INCONCLUSIVE",
            "UNDETERMINED",
        ];
        assert!(
            VOCABULARY.contains(&report.status.as_str()),
            "结论态 {} 不在 §16.2 六态里",
            report.status
        );
        // §16.4 的分工：`POSSIBLE` 是「给了结论但不可行动」，只有 `INCONCLUSIVE` /
        // `UNDETERMINED` 才必须带不确定原因。旧断言把两者混为一谈，它能过
        // 是因为 **D-276** 之前证据从未进结论、状态恒为 `UNDETERMINED`。
        if matches!(report.status.as_str(), "INCONCLUSIVE" | "UNDETERMINED") {
            assert!(
                report.inconclusive_reason.is_some(),
                "未定论态必须带 §16.4 的不确定原因，实际：{}",
                report.status
            );
        }
        assert!(
            report.actionable || !report.confidence_limit.is_empty(),
            "不可行动时必须说清差在哪（置信度上限不得为空）"
        );
        assert!(
            !report.gate.unmet.is_empty() || report.actionable,
            "闸门全过却仍不可行动：降档理由必须能从别处读出来"
        );
    }

    /// **D-278**：离线臂没给 `--pid` 时，闸门是**没跑**而不是判红。折叠成一个
    /// `admitted = false` 会让一份从未被准入判定的计划被读成一份被判红的计划
    /// （§21.4），而整轮退 2 会把已由离线数据算出的假设与结论一起抹掉。
    #[test]
    fn analyze_reports_an_ungated_plan_as_a_third_state() {
        let (_dir, service, _dataset) = service();
        let mut options = analyze_options("sess-ungated");
        options.pid = 0;
        let report = service
            .analyze(&options)
            .expect("没有目标句柄也必须交出假设与结论，而不是整轮用法错");
        assert!(
            !report.plans.is_empty(),
            "有假设就该有待授权计划，本轮一条都没造出来"
        );
        for line in &report.plans {
            assert_eq!(
                line.exit_code,
                ExitCode::PartialSuccess,
                "闸门未运行的计划不得退成功：{}",
                line.id
            );
            assert!(
                line.gate_note.is_some(),
                "「没判」必须带上没判的原因，否则与判红不可区分（§21.4）：{}",
                line.id
            );
            assert!(
                line.refusals.is_empty() && line.audit_ref.is_none(),
                "闸门没跑过就不能有判红要素，也不能留审计行（那是凭空造的一次拒绝）：{}",
                line.id
            );
        }
        assert!(
            report.partial,
            "计划段的悬空必须进 partial，否则报告看起来是一次完整判定"
        );
        assert_ne!(
            report.exit_code,
            ExitCode::Success,
            "计划悬空时整轮不得退 0"
        );
    }

    /// **C3**：指纹是既有领域结构的确定性投影，本层不建第二套环境实体。
    /// 库里没有环境行时，十二个参与字段必须全部落成 `UNKNOWN` 而不是被省略。
    #[test]
    fn fingerprint_projection_keeps_missing_slots_as_unknown() {
        let (_dir, service, _dataset_id) = service();
        let fingerprint = service
            .environment_fingerprint(None, None, None)
            .expect("无行也必须能投影");
        assert_eq!(
            fingerprint.slots.len(),
            EnvironmentFingerprint::PARTICIPATING_FIELDS.len(),
            "参与字段被省略了（§24.10：缺失必须显式记 UNKNOWN，不是不写）"
        );
        assert!(
            fingerprint
                .slots
                .values()
                .all(|slot| matches!(slot, FingerprintSlot::Unknown(_))),
            "全部缺失时不得投影出「已知」"
        );
        // 同一输入必须投影出同一 hash，否则基线比较无从谈起（§7.4）。
        let again = service
            .environment_fingerprint(None, None, None)
            .expect("无行也必须能投影");
        assert_eq!(fingerprint.canonical_hash, again.canonical_hash);
    }

    /// 工作负载指纹的七个隔离维度必须由 `domain` 的清单给出，编排层不得改名。
    /// （改名不会报错——`WorkloadFingerprint::new` 直接丢弃未知维度——所以这一条
    /// 必须钉到「每一维都有值」而不是「条数对得上」。）
    #[test]
    fn the_workload_projection_uses_the_declared_isolation_dimensions() {
        let (_dir, service, _dataset_id) = service();
        let fingerprint = service.workload_fingerprint(None, None, None, None, None, None, None);
        let supplied: Vec<&str> = fingerprint.slots.keys().copied().collect();
        let mut declared: Vec<&'static str> = WorkloadFingerprint::ISOLATION_DIMENSIONS.to_vec();
        declared.sort_unstable();
        assert_eq!(
            supplied, declared,
            "编排层投影出的维度与 `domain` 声明的隔离维度不一致（拼错的键会被 `new` 静默丢弃）"
        );
        assert_eq!(fingerprint.recipe, WorkloadFingerprint::RECIPE);
        // 给得出值的维度必须走 `Known`，并与全缺的那一轮产生不同 hash（§7.7 污染隔离）。
        let known = service.workload_fingerprint(
            Some("Temurin 21.0.5+11"),
            Some("order-service"),
            None,
            None,
            None,
            None,
            None,
        );
        assert!(matches!(
            known.slots["jvm_version"],
            FingerprintSlot::Known(_)
        ));
        assert_eq!(known.slots["jvm_version"].canonical(), "temurin 21.0.5+11");
        assert_ne!(fingerprint.canonical_hash, known.canonical_hash);
        // 两个全缺的会话必须可共用基线（否则空指纹会把每轮都判为不可比）。
        assert!(service
            .workload_fingerprint(None, None, None, None, None, None, None)
            .may_share_baseline(&fingerprint));
    }
}
