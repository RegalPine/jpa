//! `diagnosis` 域的报告 DTO（C10 / **D-338** 自 `application/src/diagnosis_service.rs` 迁出）。
//!
//! 这里只放**数据形状**：判定与取数仍住 application 的 service，本层不做
//! 计算，也不补数据——计划 §Stage 8 写明「纯渲染迁移」。
//! application 侧以 `pub use jpa_report::model::diagnosis::{…}` 保留既有路径。

pub use jpa_domain::anomaly::ThresholdPolicy;
use jpa_domain::anomaly::{AnomalyEvidence, DetectionRun};
use jpa_kernel::ExitCode;
use serde::Serialize;

/// 一次检测的对外报告（沿用 `DiagnoseReport` 的「免责段先于计数」纪律，**R-82**）。
#[derive(Debug, Clone, Serialize)]
pub struct DetectReport {
    /// 免责段（顺序固定，排在任何计数之前）。
    pub disclaimers: Vec<String>,
    /// 运行标识（`detection_run.run_id`）。
    pub run_id: String,
    /// 数据集标识。
    pub dataset_id: String,
    /// 可比性标签（`DIRECT` / `MAPPED` / `INDETERMINATE`）。
    pub comparability: &'static str,
    /// 是否被硬门中止（`NOT_COMPARABLE` ⇒ 回归类候选全部丢弃）。
    pub blocked: bool,
    /// 检出的异常数（落库后与 `performance_anomaly` 行数对账）。
    pub detections: usize,
    /// 未评估的域及原因（§21.4 降级可见）。
    pub not_evaluated: Vec<(String, String)>,
    /// 未绑定的信号槽（缺口一等输出，见模块头纪律 1）。
    pub unwired_slots: Vec<&'static str>,
    /// 参与判定的样本点数。
    pub sample_count: usize,
    /// 本次写入的行数（`persist = false` 时恒 0）。
    pub rows_written: usize,
    /// 本轮是否可被读成「无异常」（§21.4：blocked 或零样本都不算）。
    pub reads_as_clean: bool,
    /// 结论置信度上限（人读串）。
    pub confidence_limit: String,
    /// 部分结果（域未齐 / 槽位缺失 / 未落库 ⇒ true）。
    pub partial: bool,
    /// 退出码。
    pub exit_code: ExitCode,
}

/// 一条假设的对外视图（排序后）。
#[derive(Debug, Clone, Serialize)]
pub struct HypothesisLine {
    /// 假设 ID。
    pub id: String,
    /// 族 / 叶。
    pub family: String,
    /// 陈述。
    pub statement: String,
    /// 名次（1 起）。
    pub rank: usize,
    /// 排序分（§11.5：**只用于排序**，不得被读成置信度）。
    pub score: f32,
    /// 置信度（与分数分列，「不以单一分数掩盖证据质量」）。
    pub confidence: f32,
    /// 支持 / 反证 / 缺口条数。
    pub supporting: usize,
    /// 反证条数。
    pub contradicting: usize,
    /// 缺失证据清单。
    pub missing: Vec<String>,
    /// 验证成本档（§11.4 第七分量）。
    pub verification_cost: u8,
}

/// 一份验证计划的对外视图（**O5**：待授权对象 + 闸门结论）。
#[derive(Debug, Clone, Serialize)]
pub struct PlanLine {
    /// 计划 ID。
    pub id: String,
    /// 所属假设。
    pub hypothesis_id: String,
    /// 验证方式标签。
    pub method: &'static str,
    /// 是否需要特别授权（§14.6）。
    pub requires_special_authorization: bool,
    /// 是否会改变目标行为（§14.6 末句，干预类永不可执行）。
    pub mutates_target: bool,
    /// 引擎侧授权态标签（恒 `NOT_REQUESTED`，见 [`VerificationPlan::for_hypothesis`]）。
    pub authorization: &'static str,
    /// 八要素闸门是否放行。
    pub admitted: bool,
    /// 判红的要素标签。
    pub refusals: Vec<&'static str>,
    /// 审计引用 ID（被拒也必须能回查）。
    pub audit_ref: Option<String>,
    /// 本行的退出码（**唯一出处**，CLI 不再自己比较 `admitted` 定码）。
    ///
    /// 放行取 0；判红取**判红要素自己的**映射（与 `jpa diagnose` 同一份
    /// [`jpa_diagnostics::SafetyElement::exit_code`]）——在 CLI 里复制那份映射就会
    /// 有两套码表，而「闸门拒了但命令退 0」正是 **O5** 要防的事。
    pub exit_code: ExitCode,
    /// 闸门**没能运行**时的原因；`None` = 八要素确实跑过。
    ///
    /// 必须与 `admitted = false` 分列（§21.4 同一纪律）：「判过且不通过」与
    /// 「压根没判」是两件事，折叠成一个布尔会让一份未经准入判定的计划被读成
    /// 「已被判红」，反过来也会让离线臂的悬空状态被读成一次正常拒绝。
    pub gate_note: Option<String>,
}

/// 证据装载的台账（WP-P8-008 / **D-276**：「证据到底进没进结论」必须是数字）。
///
/// 八项计数全进报告，因为它们各自对应一个**不同的**失败模式：
/// 关系行没读到（`relations = 0`）与读到了但原件不在（`unavailable`）是两件
/// 事，前者是「还没做验证」，后者是 §7.4 的数据缺失；把两者合并成一个
/// 「证据不足」就会误导补采方向。
#[derive(Debug, Clone, Default, Serialize)]
pub struct EvidenceLoad {
    /// 读到的 `evidence_relation` 行数（含非极性类）。
    pub relations: usize,
    /// 回查到证据对象的条数。
    pub resolved: usize,
    /// §7.4「引用在、原件不在」的条数。
    pub unavailable: usize,
    /// 关系类型与证据极性 / 质量打架而被拒的条数（§7.7 × §8.3 交叉约束）。
    pub incoherent: usize,
    /// 关系类型非极性（QUALIFIES / CORRELATED_WITH / INDEPENDENT_OF / DUPLICATES）的条数。
    pub contextual: usize,
    /// 真正装进 `supporting` / `contradicting` 的条数（极性边）。
    pub attached: usize,
    /// 装载时被 [`attach`] 判为「两侧都不计」的条数。
    pub uncommitted: usize,
    /// 装载去重跳过的条数（§7.6 同源不重复计数）。
    pub duplicate: usize,
    /// 参与装载的异常行条数（`anomaly_refs` 中真在库里的）。
    pub anomalies: usize,
    /// §4.4 目标身份是否逐条可验（所有证据均来自目标一致的异常侧）。
    pub target_identity_matches: bool,
    /// 目标身份判定的理由（报告里必须说清「为什么这条为假」）。
    pub identity_note: String,
}

/// §16.5 三条跨模块判据的对外视图（不过就压档，逐条必须可见）。
///
/// 为什么不让本层自己算「能不能 CONFIRMED」：三条判据的原始事实分别在
/// 时钟映射（`diagnostics`）、实体身份（`data-access`）与 §12 冲突集（引擎）里，
/// 本层只能汇总它们；而**降档本身**发生在 [`ConclusionBuilder::ceiling`]，
/// 本层再造一份就会有两个上限口径。
#[derive(Debug, Clone, Default, Serialize)]
pub struct GateState {
    /// 第 3 条：时间关系兼容（需时钟源 + 支持证据都带观测时间）。
    pub temporal_is_compatible: bool,
    /// 第 4 条：目标身份一致（§4.4）。
    pub target_identity_matches: bool,
    /// 第 5 条：关键竞争性假设已评估（§12 无未解决冲突）。
    pub competitors_are_assessed: bool,
    /// 未通过的条目名（进 `limitations`，让报告能说清「差在哪」）。
    pub unmet: Vec<&'static str>,
}

/// 一次根因分析的对外报告。
#[derive(Debug, Clone, Serialize)]
pub struct AnalysisReport {
    /// 免责段（**R-82**：排在任何计数之前）。
    pub disclaimers: Vec<String>,
    /// 会话 ID。
    pub session_id: String,
    /// 上下文完整度标签（§4.6 四档）。
    pub context_completeness: String,
    /// 十三项里有值的项数。
    pub context_stated_fields: usize,
    /// 生成的假设数。
    pub hypotheses: usize,
    /// 排序后的假设清单。
    pub ranking: Vec<HypothesisLine>,
    /// 主因陈述（`None` = 未确立主因，这是**正常**输出而不是失败）。
    pub primary_cause: Option<String>,
    /// 贡献因素。
    pub contributing: Vec<String>,
    /// 结论态标签（§16.2 六态，**C1** 的唯一词表）。
    pub status: String,
    /// 结论置信度。
    pub conclusion_confidence: f32,
    /// 不确定原因（`INCONCLUSIVE` / `UNDETERMINED` 时必须非空，§16.4）。
    pub inconclusive_reason: Option<String>,
    /// 结论限制清单。
    pub limitations: Vec<String>,
    /// 证据缺口清单。
    pub gaps: Vec<String>,
    /// 验证计划（待授权）。
    pub plans: Vec<PlanLine>,
    /// 证据装载台账（**D-276**）。
    pub evidence: EvidenceLoad,
    /// §16.5 三条跨模块判据的逐条结果（不过就压档，必须可见）。
    pub gate: GateState,
    /// 症状嗅探段（**M2**）。
    ///
    /// 整段 `Option` + `skip_serializing_if`：`--symptom`（用户申报）路径不产出该键，
    /// 既有产物的字节逐字不变。新字段一律 `Option` 是本仓的旧产物兼容红线。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub symptom_sniffing: Option<SymptomSniffing>,
    /// 写入的行数。
    pub rows_written: usize,
    /// 结论是否可行动（`CONFIRMED` / `STRONGLY_SUPPORTED` / `PROBABLE`）。
    pub actionable: bool,
    /// 置信度上限说明（人读串）。
    pub confidence_limit: String,
    /// 部分结果。
    pub partial: bool,
    /// 退出码。
    pub exit_code: ExitCode,
}

/// 一次症状嗅探的对外段（**M2**，`--sniff-symptom` 专用）。
///
/// 它存在的全部理由是：症状不是用户说的，读者第一眼就得看见这件事。因此本段把
/// 「读了哪几份产物 / 每份怎么处置 / 命中了哪些候选 / 每条候选的依据与口径 /
/// 哪两类症状根本不嗅」一次性抖出来，而不是只印一个症状名。
///
/// 字段全是**纯数据**：`jpa-report` 不依赖 `jpa-analysis-root-cause`（依赖图向下），
/// 因此由 application 把 [`jpa_analysis_root_cause::symptom_sniffer`] 的结果折成串。
#[derive(Debug, Clone, Serialize)]
pub struct SymptomSniffing {
    /// 症状来源（恒为 `SNIFFED`；申报路径不产出本段，见 [`AnalysisReport::symptom_sniffing`]）。
    pub source: &'static str,
    /// 本次实际用于判定的症状标签（候选首位）。
    pub selected: String,
    /// 逐份输入回执（按命令行顺序）。
    pub inputs: Vec<SniffInputLine>,
    /// 命中的候选清单（首位即 `selected`，其余一并给出）。
    pub candidates: Vec<SniffCandidateLine>,
    /// 不嗅探的症状类及原因（防止「没报就是没有」的误读）。
    pub not_sniffable: Vec<(&'static str, &'static str)>,
    /// 压档说明（结论态上限因嗅探而被压到 `POSSIBLE`）。
    pub cap_note: String,
}

/// 一份输入的处置回执。
#[derive(Debug, Clone, Serialize)]
pub struct SniffInputLine {
    /// 命令行里给的形态（原样回显）。
    pub path: String,
    /// 认出来的域（`MEMORY` / `THREAD` / `LOCK` / `UNKNOWN`）。
    pub domain: &'static str,
    /// 读得出来且字段齐备。
    pub ok: bool,
    /// 是否真的参与了判定（同域多份时只有最后一份参与）。
    pub used: bool,
    /// 人读说明。
    pub detail: String,
}

/// 一条嗅探候选的对外视图。
#[derive(Debug, Clone, Serialize)]
pub struct SniffCandidateLine {
    /// §5.4 症状标签。
    pub symptom: String,
    /// 命中的规则号（`SN-01` 一类，升序）。
    pub rules: Vec<&'static str>,
    /// 主要指标标签。
    pub metric: &'static str,
    /// 该指标的观测值。
    pub observed: f64,
    /// 该指标的阈值（含等号）。
    pub threshold: f64,
    /// 质量档（恒为 `INFERRED`，规范无第八档 `DERIVED`）。
    pub confidence: &'static str,
    /// 逐条命中依据（含口径与读数对象）。
    pub basis: Vec<String>,
    /// 本条推断所依据的产物文件名。
    pub sources: Vec<String>,
}

/// 一条异常的完整解释链（`jpa anomaly explain` 的产物，WP-P8-006/007）。
///
/// 三段同行交付的理由：§21.4 要求「结论 → 证据 → 原始记录」可逐跳回查，而
/// `performance_anomaly.evidence_json` 里的是异常行自带的**定位器**，
/// `anomaly_evidence` 表才是可按类型/质量过滤的**关系行**。只交其一都会让
/// 「支撑这条异常的到底是哪次观测」读不出来。
#[derive(Debug, Clone, Serialize)]
pub struct AnomalyExplanation {
    /// 异常本体（含观测值、期望区间、偏离度、可比性档）。
    pub anomaly: jpa_domain::anomaly::PerformanceAnomaly,
    /// 支撑本异常的关系行（§24.4）。
    pub evidence: Vec<AnomalyEvidence>,
    /// 产生本异常的检测运行行。
    ///
    /// `None` 必须能被读出来：它意味着「库里有一条异常但没有对应的运行行」，
    /// 于是 §24.5「检测结果可重算」当场不成立——不能用默认值补一个运行出来。
    pub run: Option<DetectionRun>,
}

/// 一条基线在报告里的可审计状态（[`BaselineBoard`] 的行）。
///
/// 字段全部由 [`PerformanceBaseline`] 的既有访问器现算（`can_bound` /
/// [`jpa_domain::anomaly::BaselineKind::is_supported`] / `window.boundaries()`），
/// 本层不新增一个判定：基线可用性只有一个出处。
#[derive(Debug, Clone, Serialize)]
pub struct BaselineRow {
    /// 基线 ID。
    pub id: String,
    /// 所属指标。
    pub metric_id: String,
    /// 种类标签（§7.3）。
    pub kind: &'static str,
    /// V1.0 是否支持该种类（**C8**：季节性等一律显式 Unsupported，不默默当可用）。
    pub supported: bool,
    /// 负载档位。
    pub workload_class: String,
    /// 参与统计的样本数。
    pub sample_count: usize,
    /// 最小样本数下界（策略里的 `min_samples`，非本层推定）。
    pub min_samples: usize,
    /// 中位数（`Presence` 的文本形：采到了写数值，没采到写原因）。
    pub median: String,
    /// 基线自身质量档（`kernel::QualityState` 标签，不另建分级）。
    pub quality: &'static str,
    /// 能否用于定界（[`PerformanceBaseline::can_bound`] 的原样结果）。
    pub can_bound: bool,
    /// 被污染隔离掉的窗口数（§7.7）。
    pub isolated_windows: usize,
    /// 环境指纹 canonical 串（**C3**：是列不是表）。
    pub environment_fingerprint: String,
    /// 工作负载指纹 canonical 串。
    pub workload_fingerprint: String,
    /// 计算口径版本（§24.5 可重算依据）。
    pub recipe: String,
    /// 覆盖的观测窗口（epoch 毫秒）。边界时刻无法归档时为 `None` 而不是 0：
    /// 「1970-01-01」会被读成一个真窗口。
    pub window: [Option<i64>; 2],
    /// 本行结论上限（不可用时的原因，可用时写「可参与同指纹比较」）。
    pub limit: String,
}

/// 基线看板（`jpa anomaly baseline` 的产物，WP-P8-003）。
#[derive(Debug, Clone, Serialize)]
pub struct BaselineBoard {
    /// 三条免责段（与监控侧同一份出处）。
    pub disclaimers: Vec<String>,
    /// 看板归属目标。
    pub target_id: String,
    /// 本目标下的基线行。
    pub rows: Vec<BaselineRow>,
    /// 九个静态阈值的出处（§8，随基线同屏展示：两者共同构成定界口径）。
    pub provenance: Vec<(&'static str, &'static str)>,
    /// 部分结果：存在不可用基线或零基线时为真。
    pub partial: bool,
    /// 退出码。
    pub exit_code: ExitCode,
    /// 置信度上限。
    pub confidence_limit: String,
}
