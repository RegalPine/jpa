//! 正式臂（验收臂）的评测器：吃 `crates/application/examples/poc17_engine_eval.rs`
//! 产出的 `engine-report.json`，按**与原型臂完全同一套五式与九项**（`metrics.rs`）
//! 复算 POC-17 §20.4 的评价指标并出判定。
//!
//! # 为什么评测器在 poc 侧而不是产品侧
//!
//! `JPA-09-003 §4.1` 的「PoC 阶段不引 jpa-\*」是**单向**纪律：poc 不知道产品类型，
//! 产品也不该知道真值表。于是分工是——
//!
//! - 产品侧的臂只出**事实**（检出了哪些异常 ID、生成了哪些假设、落库计数对不对得上），
//!   不出 verdict；
//! - 本模块持有唯一的**口径**：`AnomalyKind` / `FaultClass` 两套词表、真值表、
//!   A1 门槛、九项指标、退出码。
//!
//! 把 verdict 挪进产品侧，「阈值改到能过」与「词表换一套」就同时失去第三方见证
//! （⇒ R-77）。
//!
//! # 为什么这里不重写一遍公式
//!
//! `metrics::Evaluation::from_outcomes` 是唯一的累加入口，本模块只把产品事实
//! **翻译成 `report::ScenarioOutcome`**（两臂共同的输入形态）。两臂差分因此保证
//! 同口径：同一份五式、同一份 A1 门槛、同一套零分母纪律
//! （`Ratio::NotEnoughSamples` 不得折成数值）。
//!
//! # 两处刻意的不宽容
//!
//! 1. **词表映射不许猜**。异常 ID 与假设规则号各自登记在两张 crosswalk 里并写明
//!    出处；映射不到就进自校判红，而不是被 `unwrap_or` 折成某个类别
//!    ——折一下就能凭空多出一个命中率。
//! 2. **结构性未覆盖的漏报不折进 headline 去判过**。`ALLOCATION_RATE` /
//!    `THREAD_POOL_SATURATION` / `THROUGHPUT_DROP` 在产品侧没有信号槽也没有规则，
//!    headline 用 raw，「覆盖内」口径只作披露；反过来做就是把「没实现」报成
//!    「实现得很准」。

use crate::detector::{Comparability, Observation};
use crate::groundtruth::{self, GroundTruthRow, Split};
use crate::metrics::{Evaluation, Gate, Ratio, Verdict};
use crate::prototype::ConclusionStatus;
use crate::report::ScenarioOutcome;
use crate::scenarios::{self, AnomalyKind, FaultClass};
use serde::Deserialize;
use std::path::{Path, PathBuf};

// ────────────────────────────── 词表映射（唯一出处） ──────────────────────────────

/// 产品异常行身份 → 本臂的异常信号类。
///
/// 键取 WP-P8-006 的 `an-<dashed-rule>` 身份式：`PerformanceAnomaly` 没有 `rule`
/// 列，行身份就是规则名的编码（`diagnosis_service::assemble_candidate`）。
/// 第三列是**映射依据**，不是注释——它进报告表格，让人能逐条反驳。
pub const ANOMALY_ID_TO_KIND: &[(&str, Option<AnomalyKind>, &str)] = &[
    (
        "an-cpu-utilization-high",
        Some(AnomalyKind::CpuUtilization),
        "JPA-04-011 §8.1 进程 CPU 利用率越界",
    ),
    (
        "an-heap-used-ratio-high",
        Some(AnomalyKind::HeapPressure),
        "§8.2 堆使用率越界：占用高企即保留压力",
    ),
    (
        "an-heap-valley-monotonic-rise",
        Some(AnomalyKind::HeapPressure),
        "§8.2 回收后谷底单调上升＝保留异常的第二证据",
    ),
    (
        "an-gc-time-ratio-high",
        Some(AnomalyKind::GcOverhead),
        "§8.3 GC 时间占比越界",
    ),
    (
        "an-gc-frequency-high",
        Some(AnomalyKind::GcOverhead),
        "§8.3 GC 频率越界：回收吃掉吞吐",
    ),
    (
        "an-thread-blocked-ratio-high",
        Some(AnomalyKind::ThreadBlockage),
        "§8.5 BLOCKED 线程占比越界",
    ),
    (
        "an-safepoint-stall-ms-high",
        Some(AnomalyKind::SafepointStall),
        "§8.6 安全点停顿越界",
    ),
    (
        "an-method-self-time-share-high",
        Some(AnomalyKind::MethodHotspot),
        "§8.7 单方法自身时间占比越界",
    ),
    (
        "an-latency-p99-ms-high",
        Some(AnomalyKind::LatencyDegradation),
        "§8.8 P99 延迟越界",
    ),
    (
        "an-trace-downstream-share-high",
        Some(AnomalyKind::LatencyDegradation),
        "§8.9 关键路径下游占比越界（延迟退化的一个来源）",
    ),
    (
        "an-regression-mean-vs-baseline",
        None,
        "§8.10 对基线均值回归：跨指标触发，异常身份不含指标名 ⇒ 无法折成观测面类别。\
         本轮评测集上零触发（基线窗口无数据 ⇒ NOT_COMPARABLE 硬门挡下），只披露",
    ),
];

/// 产品根因规则号（`P8-R<nn>`）→ 真值表的故障类。
///
/// 键取假设行身份 `H-P8-R<nn>` 里的规则号而不是 `(family, leaf)`：**同一个叶名会在
/// 不同症状下复现**——`Excessive Allocation` 既挂在 MemoryRetention 的 R04 也挂在
/// GcPressure 的 R08，按叶名映射就把两条不同的因果断言并成了一条。
///
/// `None` = 真值表十类里没有更忠实的类，此时该假设**不得**计为命中：
/// 硬挑一个最像的类就是拿映射表给自己加分（⇒ R-75/R-77）。
pub const RULE_TO_FAULT: &[(&str, Option<FaultClass>, &str)] = &[
    (
        "P8-R01",
        Some(FaultClass::CpuHotSpot),
        "应用热点吃 CPU＝CPU 热点（§10.1 第一类）",
    ),
    (
        "P8-R02",
        Some(FaultClass::CpuHotSpot),
        "JVM 内部线程吃 CPU；真值词表只有一个 CPU 侧类",
    ),
    (
        "P8-R03",
        Some(FaultClass::CpuHotSpot),
        "容器 CPU 限额变化表现为 CPU 压力，同样只能落 CPU 侧唯一类",
    ),
    (
        "P8-R04",
        Some(FaultClass::MemoryRetention),
        "过量分配使可达集增长（§10.2）",
    ),
    (
        "P8-R05",
        Some(FaultClass::MemoryRetention),
        "外部内存压力归到堆侧保留",
    ),
    (
        "P8-R06",
        Some(FaultClass::MethodInvocationOverhead),
        "复杂度上升带动分配量上升：根因在方法开销",
    ),
    (
        "P8-R07",
        Some(FaultClass::GcPressure),
        "GC 自身行为变化＝GC 压力（§10.3）",
    ),
    (
        "P8-R08",
        Some(FaultClass::GcPressure),
        "上游分配压力增大：症状与根因同属「回收吃吞吐」，S02 churnGarbage 的期望类即此",
    ),
    (
        "P8-R09",
        Some(FaultClass::ThreadPoolSaturation),
        "线程池耗尽即池饱和（§10.4）",
    ),
    (
        "P8-R10",
        Some(FaultClass::ThreadPoolSaturation),
        "线程饥饿：池内无可用线程执行，真值词表无独立「饥饿」类",
    ),
    (
        "P8-R11",
        Some(FaultClass::LockContention),
        "锁持有过长导致竞争（§10.5）",
    ),
    (
        "P8-R12",
        Some(FaultClass::DownstreamDependencyLatency),
        "重试放大的是对下游/共享资源的并发访问",
    ),
    (
        "P8-R13",
        Some(FaultClass::MethodInvocationOverhead),
        "方法自身执行变慢＝方法开销上升（§10.6）",
    ),
    (
        "P8-R14",
        Some(FaultClass::MethodInvocationOverhead),
        "算法复杂度回归＝方法开销上升",
    ),
    (
        "P8-R15",
        Some(FaultClass::DownstreamDependencyLatency),
        "下游服务响应变慢（§10.7）",
    ),
    (
        "P8-R16",
        Some(FaultClass::DownstreamDependencyLatency),
        "网络往返变慢",
    ),
    (
        "P8-R17",
        Some(FaultClass::DownstreamDependencyLatency),
        "重试风暴压垮依赖：归因仍在下游",
    ),
    (
        "P8-R18",
        Some(FaultClass::SafepointStall),
        "非 GC 的 VM Operation 使到达安全点变慢（§10.8）",
    ),
    (
        "P8-R19",
        Some(FaultClass::MethodInvocationOverhead),
        "反优化/代码缓存溢出使执行回退；真值词表无 JIT 类，落最接近的执行开销类",
    ),
    (
        "P8-R20",
        Some(FaultClass::ThreadPoolSaturation),
        "容量上限钳制并发⇒可运行线程被外部限制",
    ),
    (
        "P8-R21",
        None,
        "部署/配置变更：§20.2 的十类里没有「变更」类。映射到 MIXED_FACTORS 会让它在\
         S10 上白拿一次命中，故显式记为不可映射＝不命中",
    ),
    (
        "P8-R22",
        Some(FaultClass::GcPressure),
        "堆上限过低使 GC 后仍接近上限：表现与归属都是回收压力",
    ),
];

/// 产品侧**没有对应信号槽与规则**的期望异常类（结构性缺口，报告里逐条点名）。
///
/// 这三类在 `JPA-04-011 §30` 的 V1.0 清单里就没有检测器（队列深度与吞吐率的多指标
/// 关联属 V1.1+，P8 入口文档 C8 明确不做），因此它们的漏报是「没实现」而不是
/// 「判错了」。
pub const UNCOVERED_KINDS: &[(&str, AnomalyKind, &str)] = &[
    (
        "ALLOCATION_RATE",
        AnomalyKind::AllocationRate,
        "无分配速率信号槽：`SignalSlot` 清单里没有 allocation_bytes_per_second（C8 未做）",
    ),
    (
        "THREAD_POOL_SATURATION",
        AnomalyKind::ThreadPoolSaturation,
        "无队列深度/活跃线程比信号槽；观测契约只有 thread_peak 与 parked_worker_count",
    ),
    (
        "THROUGHPUT_DROP",
        AnomalyKind::ThroughputDrop,
        "吞吐率类检测器不在 V1.0 清单（§30），本轮显式 Unsupported",
    ),
];

// ────────────────────────────── 输入契约（产品事实） ──────────────────────────────

/// `engine-report.json` 的顶层。
#[derive(Debug, Deserialize)]
pub struct EngineReport {
    /// 必须是 `"engine"`；读到 `"prototype"` 说明喂错了文件。
    pub arm: String,
    pub package_version: String,
    pub detector_version: String,
    pub engine_version: String,
    pub frozen_at: String,
    pub split_filter: String,
    pub truth: TruthMeta,
    pub rows: Vec<EngineRow>,
    pub ran_count: usize,
    pub failures: Vec<String>,
}

/// 真值表指纹（产品侧现算，本模块再独立复算一次）。
#[derive(Debug, Deserialize)]
pub struct TruthMeta {
    pub path: String,
    pub exported_checksum: String,
    pub recomputed_checksum: String,
    pub checksum_match: bool,
    pub scenario_count: usize,
    pub rows_in_file: usize,
}

/// 一条场景的产品事实。进判定的字段一律**不设 default**（缺字段当场报错）；
/// 只作披露的字段设 default（缺席就显示缺席）。
#[derive(Debug, Deserialize)]
pub struct EngineRow {
    pub scenario_id: String,
    #[serde(default)]
    pub ran: bool,
    #[serde(default)]
    pub skip_reason: Option<String>,
    #[serde(default)]
    pub anomaly_ids: Vec<String>,
    #[serde(default)]
    pub unknown_rules: Vec<String>,
    #[serde(default)]
    pub counts_agree: Option<bool>,
    #[serde(default)]
    pub detect: Option<DetectFacts>,
    #[serde(default)]
    pub analyze_pass1: Option<AnalyzeFacts>,
    #[serde(default)]
    pub analyze_pass2: Option<AnalyzeFacts>,
    #[serde(default)]
    pub relations: Vec<RelationFacts>,
    /// 臂侧**回读**到的假设行（不是引擎自报的计数）。落库计数对账判的就是它。
    #[serde(default)]
    pub hypotheses: Vec<serde_json::Value>,
    #[serde(default)]
    pub relate_failures: Vec<String>,
    #[serde(default)]
    pub evidence_arm_engaged: Option<bool>,
    #[serde(default)]
    pub symptom: Option<String>,
    #[serde(default)]
    pub slots_unbound: Vec<SlotUnbound>,
    #[serde(default)]
    pub slots_bound: Vec<serde_json::Value>,
    #[serde(default)]
    pub observation_path: Option<String>,
}

/// `DetectReport` 里进判定的那几项。
#[derive(Debug, Deserialize)]
pub struct DetectFacts {
    pub detections: usize,
    /// `ComparableState` 的序列化形：`"DIRECT"` / `"MAPPED"` / 对象形 `INDETERMINATE`。
    pub comparability: serde_json::Value,
    pub exit_code: String,
    pub rows_written: usize,
    pub sample_count: usize,
    pub blocked: bool,
    #[serde(default)]
    pub not_evaluated: Vec<(String, String)>,
    #[serde(default)]
    pub unwired_slots: Vec<serde_json::Value>,
}

/// `AnalysisReport` 里进判定的那几项。
#[derive(Debug, Deserialize)]
pub struct AnalyzeFacts {
    /// §16.2 六态字面名。
    pub status: String,
    pub conclusion_confidence: f64,
    pub hypotheses: usize,
    pub ranking: Vec<RankLine>,
    pub rows_written: usize,
    #[serde(default)]
    pub primary_cause: Option<String>,
    #[serde(default)]
    pub evidence: Option<EvidenceFacts>,
    #[serde(default)]
    pub gate: Option<GateFacts>,
    #[serde(default)]
    pub inconclusive_reason: Option<String>,
    #[serde(default)]
    pub limitations: Vec<String>,
}

/// 排序行：`rank` 决定 Top-K，`id` 决定映射到哪个故障类。
#[derive(Debug, Clone, Deserialize)]
pub struct RankLine {
    pub id: String,
    pub rank: usize,
    pub confidence: f64,
    #[serde(default)]
    pub supporting: usize,
    #[serde(default)]
    pub contradicting: usize,
    #[serde(default)]
    pub family: String,
}

#[derive(Debug, Deserialize)]
pub struct EvidenceFacts {
    pub anomalies: usize,
    pub attached: usize,
    pub relations: usize,
    #[serde(default)]
    pub target_identity_matches: bool,
}

#[derive(Debug, Deserialize)]
pub struct GateFacts {
    pub temporal_is_compatible: bool,
    pub target_identity_matches: bool,
    pub competitors_are_assessed: bool,
    #[serde(default)]
    pub unmet: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct RelationFacts {
    pub hypothesis_id: String,
    pub evidence_id: String,
    pub rule: String,
}

#[derive(Debug, Deserialize)]
pub struct SlotUnbound {
    pub slot: String,
    pub reason: String,
}

// ────────────────────────────── 自校与结果 ──────────────────────────────

/// 一条自校：名字 + 是否成立 + 事实文字。
///
/// 这些不是「测试通过」的复述，而是评测可信度的**前提**：任何一条不成立，
/// 下面的九项分数就没有意义（例如 `counts_agree` 假掉就意味着落库行数与
/// 报告行数是两套计数）。
#[derive(Debug, Clone)]
pub struct Check {
    /// 带场景后缀的名字（`NAME[S03]`）：自校是按行成立的，只留一个不带主语的
    /// 布尔就等于把七行糊成一行，判红时也说不清是哪一场塌的。
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

/// 「剔除结构性未覆盖类」后的召回口径，**仅披露**。
#[derive(Debug, Default, Clone, Copy)]
pub struct Adjusted {
    pub tp: u32,
    pub fp: u32,
    pub fn_raw: u32,
    pub fn_uncovered: u32,
}

impl Adjusted {
    /// 覆盖内召回：分母剔掉「产品侧根本没有规则可产」的漏报。
    pub fn recall(&self) -> Ratio {
        Ratio::new(self.tp, self.tp + self.fn_raw - self.fn_uncovered)
    }

    pub fn fn_coverable(&self) -> u32 {
        self.fn_raw - self.fn_uncovered
    }
}

/// 评测结果：两臂共同的 `ScenarioOutcome` + 九项判定 + 自校 + 结构性缺口。
#[derive(Debug)]
pub struct Evaluated {
    /// 评测分片（§20.4 的判定分母；R-77 要求先定后测）。
    pub outcomes: Vec<ScenarioOutcome>,
    /// 校准分片（**只披露不判定**——阈值是在它上面定的）。
    pub calibration: Vec<ScenarioOutcome>,
    pub evaluation: Evaluation,
    pub verdict: Verdict,
    pub reasons: Vec<String>,
    pub checks: Vec<Check>,
    /// 映射不到故障类、但真占过 Top-K 的规则号（不命中，只披露）。
    pub unmapped_rules: Vec<String>,
    pub adjusted: Adjusted,
}

/// 解析并评测一份正式臂报告。`Err` 只留给「这份报告不可信」的一类——
/// 分数低不是错误，低分正是评测要输出的东西。
///
/// `observations_root` 解的是臂报里 `observation_path` 的**相对路径**：臂从仓库
/// 根目录跑，而本评测器可以从任何目录跑。不传的话观测向量会读不到，于是
/// 「证据完备度」与「解释可回溯」两项会默默算成 0——那正是本模块初版踩的坑，
/// 所以现在每一行都有 `OBSERVATION_LOADED[*]` 自校把它挡住。
pub fn evaluate(
    report: &EngineReport,
    observations_root: Option<&Path>,
) -> Result<Evaluated, String> {
    if report.arm != "engine" {
        return Err(format!(
            "arm={}：这份报告不是正式臂产出的（正式臂必须写 \"engine\"）",
            report.arm
        ));
    }

    let rows = groundtruth::rows();
    let local_checksum = groundtruth::checksum();
    let mut checks: Vec<Check> = Vec::new();
    let mut unmapped_rules: Vec<String> = Vec::new();

    // ── 自校：数据集冻结纪律与臂侧自身的一致性 ──
    checks.push(Check {
        name: "TRUTH_CHECKSUM_AGREES_WITH_FROZEN_TABLE".to_string(),
        ok: report.truth.checksum_match
            && report.truth.recomputed_checksum == local_checksum
            && report.truth.exported_checksum == local_checksum,
        detail: format!(
            "臂侧现算 {} / 导出 {} / 本模块现算 {}",
            report.truth.recomputed_checksum, report.truth.exported_checksum, local_checksum
        ),
    });
    checks.push(Check {
        name: "FROZEN_AT_MATCHES_DATASET_RECORD".to_string(),
        ok: report.frozen_at == groundtruth::FROZEN_AT,
        detail: format!(
            "臂侧 {} / 真值表 {}",
            report.frozen_at,
            groundtruth::FROZEN_AT
        ),
    });
    checks.push(Check {
        name: "TRUTH_TABLE_COMPLETE".to_string(),
        ok: report.truth.rows_in_file == rows.len() && report.truth.scenario_count == rows.len(),
        detail: format!(
            "文件 {} 行 / 真值表 {} 行",
            report.truth.rows_in_file,
            rows.len()
        ),
    });
    checks.push(Check {
        name: "ARM_REPORTED_NO_FAILURES".to_string(),
        ok: report.failures.is_empty(),
        detail: if report.failures.is_empty() {
            "引擎侧零报错".to_string()
        } else {
            report.failures.join("；")
        },
    });
    checks.push(Check {
        name: "VERSIONS_RECORDED".to_string(),
        ok: !report.detector_version.is_empty()
            && !report.engine_version.is_empty()
            && !report.package_version.is_empty(),
        detail: format!(
            "pkg={} detector={} engine={}",
            report.package_version, report.detector_version, report.engine_version
        ),
    });

    // ── 逐行翻译成两臂共同的输入形态 ──
    let mut outcomes: Vec<ScenarioOutcome> = Vec::new();
    let mut calibration: Vec<ScenarioOutcome> = Vec::new();
    for row in rows.iter() {
        let scenario = scenarios::by_id(row.scenario_id).expect("场景必须存在");
        let engine = report
            .rows
            .iter()
            .find(|r| r.scenario_id == row.scenario_id);
        let outcome = match engine {
            None => not_run(row, scenario, "ABSENT_FROM_ARM_REPORT"),
            Some(engine) if !engine.ran => not_run(
                row,
                scenario,
                static_reason(engine.skip_reason.as_deref().unwrap_or("NOT_RUN")),
            ),
            Some(engine) => translate(
                row,
                scenario,
                engine,
                &mut unmapped_rules,
                observations_root,
                &mut checks,
            )?,
        };
        match row.split {
            Split::Evaluation => outcomes.push(outcome),
            Split::Calibration => calibration.push(outcome),
        }
    }

    let ran = outcomes.iter().filter(|o| o.ran).count();
    let expected = rows.iter().filter(|r| r.split == Split::Evaluation).count();
    checks.push(Check {
        name: "EVALUATION_SPLIT_COMPLETE".to_string(),
        ok: ran == expected,
        detail: format!("评测分片跑了 {ran}/{expected} 场"),
    });

    let evaluation = Evaluation::from_outcomes(&outcomes);
    let (mut verdict, mut reasons) = evaluation.overall();
    // 自校判红可以把结论压到 FAIL，但反过来不行：分数好看掩盖不了前提塌了。
    let broken: Vec<String> = checks
        .iter()
        .filter(|c| !c.ok)
        .map(|c| format!("{}（{}）", c.name, c.detail))
        .collect();
    if !broken.is_empty() {
        verdict = Verdict::Fail;
        reasons = vec![format!(
            "自校未过 {} 条：{}",
            broken.len(),
            broken.join("；")
        )];
    }

    let adjusted = adjusted_of(&outcomes);

    Ok(Evaluated {
        outcomes,
        calibration,
        adjusted,
        evaluation,
        verdict,
        reasons,
        checks,
        unmapped_rules,
    })
}

/// 每行的三项计数对账：不在 `ScenarioOutcome` 里，因为它们判的是「这份报告能不能
/// 被相信」，而不是「引擎准不准」。
fn per_row_checks(checks: &mut Vec<Check>, scenario: &'static str, engine: &EngineRow) {
    // 同名同场景只留一条：判红不被后来的判绿覆盖，也不重复占行。
    let mut push = |name: String, ok: bool, detail: String| {
        if let Some(existing) = checks.iter_mut().find(|c| c.name == name) {
            if !ok {
                existing.ok = false;
                existing.detail = detail;
            }
            return;
        }
        checks.push(Check { name, ok, detail });
    };
    push(
        format!("DETECTION_COUNT_AGREES_WITH_STORED_ROWS[{scenario}]"),
        engine.counts_agree == Some(true),
        format!("counts_agree={:?}", engine.counts_agree),
    );
    push(
        format!("NO_UNKNOWN_RULE_IDS[{scenario}]"),
        engine.unknown_rules.is_empty(),
        format!("{:?}", engine.unknown_rules),
    );
    push(
        format!("EVIDENCE_RELATIONS_ALL_WRITTEN[{scenario}]"),
        engine.relate_failures.is_empty(),
        format!("{:?}", engine.relate_failures),
    );
    // 零检出不跑 analyze 是合法的空结果；**有检出却没 analyze** 才是臂没把症状
    // 接到根因引擎（那会让该场景在 Top-K 上默默记 miss，分数看起来像引擎不准）。
    let detections = engine.detect.as_ref().map(|d| d.detections).unwrap_or(0);
    let analyzed =
        usize::from(engine.analyze_pass1.is_some()) + usize::from(engine.analyze_pass2.is_some());
    push(
        format!("ANALYSIS_FOLLOWS_DETECTION[{scenario}]"),
        analyzed > 0 || detections == 0,
        format!("检出 {detections} 条 / analyze 跑了 {analyzed} 趟（补边前后各一趟）"),
    );
    // 假设**落库回读**行数必须等于引擎自报的生成数。臂侧已经硬校过一次
    // （对不上就直接 `Err`，正式臂首跑正是缺这步才静默空转），这里是第二双眼睛：
    // 万一有人把臂侧的 `Err` 改成 `warn`，评测层还能把这份报告判成不可信。
    // 没跑 analyze 的场景（无症状）必须两边都空——报 0 条却读回若干行同样是两套计数。
    let declared = engine
        .analyze_pass2
        .as_ref()
        .or(engine.analyze_pass1.as_ref())
        .map(|a| a.hypotheses);
    push(
        format!("HYPOTHESIS_ROWS_MATCH_THE_REPORT[{scenario}]"),
        declared.unwrap_or(0) == engine.hypotheses.len(),
        format!(
            "analyze 报生成 {} 条 / 回读落库 {} 条",
            declared.unwrap_or(0),
            engine.hypotheses.len()
        ),
    );
}

/// 臂报的 `skip_reason` 是运行时字符串，而 `ScenarioOutcome::source` 是
/// `&'static str` ⇒ 在此收敛成固定档位。原文不丢：它进
/// `ARM_REPORTED_NO_FAILURES` 与未跑场景披露表，不把「分片被过滤」和
/// 「臂报错」洗成同一个原因。
fn static_reason(text: &str) -> &'static str {
    match text {
        "SPLIT_FILTER_EVALUATION" => "SPLIT_FILTER_EVALUATION",
        "SPLIT_FILTER_CALIBRATION" => "SPLIT_FILTER_CALIBRATION",
        "SPLIT_FILTER_ALL" => "SPLIT_FILTER_ALL",
        other => {
            if other.starts_with("SPLIT_FILTER_") {
                "SPLIT_FILTER_OTHER"
            } else {
                "ARM_REPORTED_SKIP"
            }
        }
    }
}

fn not_run(
    row: &GroundTruthRow,
    scenario: &'static scenarios::Scenario,
    why: &'static str,
) -> ScenarioOutcome {
    ScenarioOutcome {
        scenario_id: scenario.id,
        name: scenario.name,
        fault: row.fault,
        acceptable: row.acceptable.clone(),
        split: row.split,
        source: why,
        ran: false,
        comparability: Comparability::NotComparable,
        found: Vec::new(),
        ranked: Vec::new(),
        strengths: Vec::new(),
        evidence: Vec::new(),
        missed: row.expected.iter().map(|k| k.label()).collect(),
        extra: Vec::new(),
        coverage: (0, scenario.artifacts.len()),
        confidence: 0,
        declared_status: None,
        top1_hit: false,
        top3_hit: false,
        top5_hit: false,
        observation: Observation::default(),
    }
}

/// 一行产品事实 → 一行 `ScenarioOutcome`。
fn translate(
    row: &GroundTruthRow,
    scenario: &'static scenarios::Scenario,
    engine: &EngineRow,
    unmapped_rules: &mut Vec<String>,
    observations_root: Option<&Path>,
    checks: &mut Vec<Check>,
) -> Result<ScenarioOutcome, String> {
    per_row_checks(checks, row.scenario_id, engine);
    // 1) 检出集：异常 ID → 观测面类别。
    let mut found: Vec<AnomalyKind> = Vec::new();
    for id in engine.anomaly_ids.iter() {
        match ANOMALY_ID_TO_KIND.iter().find(|(key, _, _)| key == id) {
            Some((_, Some(kind), _)) => found.push(*kind),
            // 映射不到的既有规则（§8.10 回归）：既不计 TP 也不计 FP，如实记名。
            Some((_, None, _)) => {}
            None => {
                return Err(format!(
                    "{}: 异常 ID {id} 不在 ANOMALY_ID_TO_KIND 清单里 ⇒ 产品新增了规则\
                     而评测表没跟上，此时任何分数都不可信",
                    row.scenario_id
                ))
            }
        }
    }
    let missed = groundtruth::expected_kinds_hit(row, &found);
    let extra: Vec<String> = found
        .iter()
        .filter(|k| !row.expected.contains(k))
        .map(|k| k.label().to_string())
        .collect();

    // 2) 根因排序：以 pass2（补过 `SUPPORTS` 边之后）为准，无 pass2 才回落 pass1。
    let analyze = engine
        .analyze_pass2
        .as_ref()
        .or(engine.analyze_pass1.as_ref());
    let mut ranked: Vec<FaultClass> = Vec::new();
    let (top1_hit, top3_hit, top5_hit) = match analyze {
        Some(analyze) => {
            let lines = ordered_ranking(analyze);
            let negative = row.fault.is_negative_control();
            for line in lines.iter() {
                let rule = rule_of(&line.id);
                match RULE_TO_FAULT.iter().find(|(key, _, _)| *key == rule) {
                    Some((_, Some(fault), _)) => ranked.push(*fault),
                    Some((_, None, _)) => {
                        if !unmapped_rules.iter().any(|r| r == rule) {
                            unmapped_rules.push(rule.to_string());
                        }
                    }
                    None => {
                        return Err(format!(
                            "{}: 假设规则 {rule} 不在 RULE_TO_FAULT 清单里（产品加了规则？）",
                            row.scenario_id
                        ))
                    }
                }
            }
            // Top-K 按产品给的 `rank` 判，不按 `ranked` 的下标：按下标就等于把
            // 「映射不到的第一名」挤掉之后让第二名冒充 Top-1，那是白拿的命中。
            let hit_at = |k: usize| -> bool {
                if negative {
                    lines.is_empty()
                } else {
                    lines.iter().take(k).any(|l| {
                        match_rule(rule_of(&l.id)).is_some_and(|f| row.acceptable.contains(&f))
                    })
                }
            };
            (hit_at(1), hit_at(3), hit_at(5))
        }
        // 零检出 ⇒ 引擎没有症状可分析。这是**合法的空结果**而不是臂坏了（S06 就落在
        // 这里）：三项 Top-K 全 miss，真值的期望异常在下一步整列计为漏报。
        // 「有检出却没 analyze」不在这里处理——那由自校
        // `ANALYSIS_FOLLOWS_DETECTION` 判红，不能当成正常分数输出。
        None => (false, false, false),
    };

    // 3) 结论态与置信档：**产品的字面**，不是本臂推导的档位。无 analyze 时留
    //    `None`（回落到覆盖率推导档）并在渲染层点名，免得把「没跑」读成「引擎给了某档」。
    let declared = match analyze {
        Some(analyze) => Some(
            parse_status(&analyze.status)
                .ok_or_else(|| format!("{}: 未知结论态 {}", row.scenario_id, analyze.status))?,
        ),
        None => None,
    };
    let confidence = analyze
        .map(|a| (a.conclusion_confidence.clamp(0.0, 1.0) * 100.0).round() as u32)
        .unwrap_or(0);

    // 4) 证据面：可回溯引用 = 落库成功的 `SUPPORTS` 边（带证据原件 ID）。
    let evidence: Vec<String> = engine
        .relations
        .iter()
        .map(|r| format!("{}→{}({})", r.rule, r.hypothesis_id, r.evidence_id))
        .collect();

    // 5) 观测向量与覆盖率：读臂报的 `observation_path`，两臂共用同一份缓存件。
    //    读不到不能默默退化成空向量——那会把「证据完备度」算成 0 而不是报错，
    //    看起来像引擎证据很差。当场进自校，让分数与原因同时可见。
    let obs = load_observation(engine, observations_root);
    checks.push(Check {
        name: format!("OBSERVATION_LOADED[{}]", row.scenario_id),
        ok: obs.is_some(),
        detail: format!(
            "路径 {} / 解析根 {:?}",
            engine.observation_path.as_deref().unwrap_or("(臂未报路径)"),
            observations_root.map(|p| p.display().to_string())
        ),
    });
    let obs = obs.unwrap_or_default();
    let (got, want) = obs.coverage(scenario);

    Ok(ScenarioOutcome {
        scenario_id: scenario.id,
        name: scenario.name,
        fault: row.fault,
        acceptable: row.acceptable.clone(),
        split: row.split,
        source: "engine-arm",
        ran: true,
        comparability: comparability_of(engine.detect.as_ref()),
        found,
        ranked,
        strengths: match analyze {
            Some(a) => a.ranking.iter().map(|l| l.confidence).collect(),
            None => Vec::new(),
        },
        evidence,
        missed,
        extra,
        coverage: (got, want),
        confidence,
        declared_status: declared,
        top1_hit,
        top3_hit,
        top5_hit,
        observation: obs,
    })
}

/// 按 `rank` 稳定排序（同 rank 时按 ID 定序，避免两臂因迭代顺序产生假差分）。
fn ordered_ranking(analyze: &AnalyzeFacts) -> Vec<RankLine> {
    let mut lines = analyze.ranking.clone();
    lines.sort_by(|a, b| a.rank.cmp(&b.rank).then_with(|| a.id.cmp(&b.id)));
    lines
}

/// `H-P8-R07` → `P8-R07`。
fn rule_of(id: &str) -> &str {
    id.strip_prefix("H-").unwrap_or(id)
}

fn match_rule(rule: &str) -> Option<FaultClass> {
    RULE_TO_FAULT
        .iter()
        .find(|(key, _, _)| *key == rule)
        .and_then(|(_, fault, _)| *fault)
}

/// 可比较性：`DIRECT` / `MAPPED` 才算可比，其余（含 `INDETERMINATE` 的对象形）落硬门。
///
/// **不得**把「没判据」读成「可比」——那会让 §21.4 的降级可见反向生效。
fn comparability_of(detect: Option<&DetectFacts>) -> Comparability {
    match detect.map(|d| &d.comparability) {
        Some(serde_json::Value::String(state)) if state == "DIRECT" || state == "MAPPED" => {
            Comparability::Comparable
        }
        _ => Comparability::NotComparable,
    }
}

fn parse_status(text: &str) -> Option<ConclusionStatus> {
    Some(match text {
        "CONFIRMED" => ConclusionStatus::Confirmed,
        "STRONGLY_SUPPORTED" => ConclusionStatus::StronglySupported,
        "PROBABLE" => ConclusionStatus::Probable,
        "POSSIBLE" => ConclusionStatus::Possible,
        "INCONCLUSIVE" => ConclusionStatus::Inconclusive,
        "UNDETERMINED" => ConclusionStatus::Undetermined,
        _ => return None,
    })
}

/// 读回观测向量：先按臂报里的路径直接试，再以 `observations_root` 为根试一次
/// （臂从仓库根跑，路径是相对的），最后回落到夹具目录的场景子目录。
pub fn load_observation(engine: &EngineRow, root: Option<&Path>) -> Option<Observation> {
    if let Some(rel) = engine.observation_path.as_deref() {
        let mut candidates: Vec<PathBuf> = vec![Path::new(rel).to_path_buf()];
        if let Some(r) = root {
            candidates.push(r.join(rel));
            candidates.push(
                r.join(&engine.scenario_id)
                    .join(crate::artifact::OBSERVATION),
            );
        }
        for candidate in candidates {
            if candidate.is_file() {
                if let Ok(text) = std::fs::read_to_string(&candidate) {
                    if let Ok(obs) = serde_json::from_str::<Observation>(&text) {
                        return Some(obs);
                    }
                }
            }
        }
    }
    let id = engine.scenario_id.as_str();
    let path = crate::scenario_dir(&crate::fixtures_dir(), id).join(crate::artifact::OBSERVATION);
    let text = crate::read_if_present(&path)?;
    serde_json::from_str::<Observation>(&text).ok()
}

/// 覆盖内口径（只披露）：把结构性未覆盖的漏报从分母里剔出去再算一次召回。
fn adjusted_of(outcomes: &[ScenarioOutcome]) -> Adjusted {
    let uncovered: Vec<AnomalyKind> = UNCOVERED_KINDS.iter().map(|(_, k, _)| *k).collect();
    let rows = groundtruth::rows();
    let mut a = Adjusted::default();
    for o in outcomes.iter().filter(|o| o.ran) {
        let expected = rows
            .iter()
            .find(|r| r.scenario_id == o.scenario_id)
            .map(|r| r.expected.clone())
            .unwrap_or_default();
        a.tp += o.found.iter().filter(|k| expected.contains(k)).count() as u32;
        a.fp += o.extra.len() as u32;
        for label in o.missed.iter() {
            a.fn_raw += 1;
            if uncovered.iter().any(|k| k.label() == *label) {
                a.fn_uncovered += 1;
            }
        }
    }
    a
}

// ────────────────────────────── 渲染 ──────────────────────────────

/// 渲染正式臂报告：两臂同表差分 + 逐场景明细 + 结构性缺口 + 自校。
///
/// `prototype` 必须是**同一轮现跑**的原型臂指标而不是抄来的上轮数字——
/// §18 的回归证据要求两臂可比，而「可比」的前提是同一份数据集同一次读取。
pub fn render(ev: &Evaluated, report: &EngineReport, prototype: &Evaluation) -> String {
    let mut out = String::new();
    out.push_str("# POC-17 实验报告：综合诊断与证据分析（正式臂 / 验收臂）\n\n");
    out.push_str("- **规范依据**：JPA-09-004 §20（§20.2 场景 / §20.4 九项指标 / §20.5 通过条件）+ JPA-08-005 §17.3（A1 门槛）\n");
    out.push_str("- **臂别**：正式臂（`crates/analysis-anomaly` + `crates/analysis-root-cause` 经 `jpa-application` 编排）\n");
    out.push_str(&format!(
        "- **被测版本**：pkg={} detector={} engine={}；臂侧 ran={}/{}，split_filter={}\n",
        report.package_version,
        report.detector_version,
        report.engine_version,
        report.ran_count,
        report.truth.rows_in_file,
        report.split_filter
    ));
    out.push_str(&format!(
        "- **数据集**：frozen_at={} checksum={}（评测分片 {} 场判定；校准分片 {} 场只披露 ⇒ R-77）\n",
        report.frozen_at,
        report.truth.recomputed_checksum,
        ev.outcomes.iter().filter(|o| o.ran).count(),
        ev.calibration.iter().filter(|o| o.ran).count()
    ));
    out.push_str(&format!(
        "- **判定**：{}{}\n",
        ev.verdict.label(),
        if ev.reasons.is_empty() {
            String::new()
        } else {
            format!("（原因：{}）", ev.reasons.join("、"))
        }
    ));

    out.push_str("\n## 免责声明（先于任何指标数字）\n\n");
    out.push_str("1. 正式臂吃的是**观测契约**（`observation.json`）而不是原始采集件：`java/collect.sh` 采完即删二进制 `.jfr`（R-79 的 16 GiB 上限），因此产品 `parser-jfr` / `parser-otel` 的解码面对本数据集**零覆盖**，本报告不构成解析正确性的证据。\n");
    out.push_str("2. 全部数字只在**本机 Temurin 21 arm64 主臂 + JDK 8 x86_64 可控子集**上成立；JDK 11/17/25 与容器臂未采集（⇒ R-81）。\n");
    out.push_str("3. 真值表由**单专家**标注、无第二复核人（⇒ R-76），验收分级封顶 **A1**。\n");
    out.push_str("4. 检测阈值取 `ThresholdPolicy::default()` 的字面值，**未在本评测集上回扫**（⇒ R-77）；任何「改阈值才过」的后续变化都应判 FAIL 而不是重跑本报告。\n");
    out.push_str("5. §20.4 九项里有四项在 §17.3 没有 A1 数字门槛，固定为披露项 ⇒ 无条件 PASS 不可达（规范边界，不是测量缺陷）。\n");
    out.push_str("6. 三张 crosswalk（异常 ID→观测面、规则号→故障类、结构性未覆盖类）是本报告唯一的解释链；放宽任何一条都能涨分，所以每条都写了出处供逐条反驳（⇒ R-75/R-82）。\n");

    out.push_str("\n## §20.4 九项指标：正式臂 vs 原型臂（同一冻结数据集）\n\n");
    out.push_str("| 指标 | 原型臂 | 正式臂 | 门槛 | 正式臂判定 |\n|---|---|---|---|---|\n");
    let proto: Vec<Gate> = prototype
        .gates()
        .into_iter()
        .chain(prototype.extra_gates())
        .collect();
    let engine: Vec<Gate> = ev
        .evaluation
        .gates()
        .into_iter()
        .chain(ev.evaluation.extra_gates())
        .collect();
    for (p, e) in proto.iter().zip(engine.iter()) {
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} |\n",
            p.name,
            p.value,
            e.value,
            e.threshold,
            e.verdict.label()
        ));
    }
    // 两臂的指标表必须同长：`zip` 会把多出来的那几行**静默丢掉**，而丢掉的那一项
    // 正是没人看的分数。九项 + 四项披露写死在 `metrics.rs`，此处只做守门。
    if proto.len() != engine.len() {
        out.push_str(&format!(
            "\n**两臂指标表不同长（原型 {} 行 / 正式 {} 行）——本表已被截断，差分不可用。**\n",
            proto.len(),
            engine.len()
        ));
    }
    out.push_str("\n两臂差分本身即 JPA-08-005 §18 的回归证据：同一份冻结真值表、同一套五式、同一份 A1 门槛，唯一变量是「既有各域可观察量 + 静态阈值」换成「P8 检测内核 + 根因引擎」。\n");
    out.push_str("\n原型臂那一列是**同一轮里拿评测分片现跑**的，不是 `poc/reports/POC-17-实验报告.md`（原型臂全片 11 场）的头条数字；分片不同，两组分数不可直接互比。\n");

    out.push_str("\n## §20.2 逐场景明细（评测分片）\n\n");
    out.push_str("| 场景 | 真值根因 | 可接受集 | 期望异常 | 检出异常 | 漏检 | 误检 | 排序映射 | 覆盖 | 结论态 | 置信档 | Top-1 | 证据边 | 判定 |\n");
    out.push_str("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|\n");
    for o in ev.outcomes.iter() {
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {}/{} | {} | {} | {} | {} | {} |\n",
            o.scenario_id,
            o.fault.label(),
            join_faults(&o.acceptable),
            scenarios::by_id(o.scenario_id)
                .map(|s| s
                    .expected
                    .iter()
                    .map(|k| k.label())
                    .collect::<Vec<_>>()
                    .join(","))
                .unwrap_or_default(),
            if o.found.is_empty() {
                "—".to_string()
            } else {
                o.found
                    .iter()
                    .map(|k| k.label())
                    .collect::<Vec<_>>()
                    .join(",")
            },
            if o.missed.is_empty() {
                "—".to_string()
            } else {
                o.missed.join(",")
            },
            if o.extra.is_empty() {
                "—".to_string()
            } else {
                o.extra.join(",")
            },
            if o.ranked.is_empty() {
                "—".to_string()
            } else {
                join_faults(&o.ranked)
            },
            o.coverage.0,
            o.coverage.1,
            o.conclusion().label(),
            o.confidence,
            if o.top1_hit { "HIT" } else { "MISS" },
            o.evidence.len(),
            o.status(),
        ));
    }
    out.push_str("\n未跑的场景在「判定」列落 `NOT_RUN`，其期望异常整列计入漏报（**不得**折成「没异常」）。\n");

    // 结论态列并非全是「产品那一档」：零检出场景落的是本臂推导档，
    // 不点名的话读者会把「我们没让它跑」读成「引擎给了 UNDETERMINED」。
    let derived: Vec<&str> = ev
        .outcomes
        .iter()
        .filter(|o| o.ran && o.declared_status.is_none())
        .map(|o| o.scenario_id)
        .collect();
    if !derived.is_empty() {
        out.push_str(&format!(
            "\n「结论态」列里 {} 是**本臂推导**而不是产品报的档（零检出 ⇒ 引擎未进入根因阶段）：{}。\n",
            derived.len(),
            derived.join(", ")
        ));
    }

    out.push_str("\n## 结构性缺口披露（不折进任何判定分母）\n\n");
    out.push_str("### 没有检测规则的期望异常类\n\n| 异常类 | 原因 |\n|---|---|\n");
    for (label, _, why) in UNCOVERED_KINDS {
        out.push_str(&format!("| {label} | {why} |\n"));
    }
    out.push_str("\n### raw 与覆盖内（headline 取 raw）\n\n");
    out.push_str(&format!(
        "- raw Recall = {}（TP {} / FN {}）\n- 覆盖内 Recall = {}（剔掉 {} 条结构性漏报，可覆盖 FN {}）\n\
         - 两者之差全部来自上表三类，**不是**引擎判错；把它当达标口径就是「把没实现报成很准」\n",
        ev.evaluation.detection.recall().label(),
        ev.evaluation.detection.tp,
        ev.evaluation.detection.fn_,
        ev.adjusted.recall().label(),
        ev.adjusted.fn_uncovered,
        ev.adjusted.fn_coverable()
    ));

    out.push_str("\n### 真值词表映射不到的规则号（记为不命中）\n\n");
    if ev.unmapped_rules.is_empty() {
        out.push_str("本轮 Top-K 里没有出现 `RULE_TO_FAULT` 标 `None` 的规则。\n");
    } else {
        for rule in ev.unmapped_rules.iter() {
            let why = RULE_TO_FAULT
                .iter()
                .find(|(key, _, _)| key == rule)
                .map(|(_, _, w)| *w)
                .unwrap_or("无记录");
            out.push_str(&format!("- `{rule}`：{why}\n"));
        }
    }

    out.push_str(
        "\n### 观测契约未绑定的信号槽（两臂共同的上游限制）\n\n| 信号槽 | 未绑原因 |\n|---|---|\n",
    );
    let mut seen: Vec<(String, String)> = Vec::new();
    for row in report.rows.iter().filter(|r| r.ran) {
        for slot in row.slots_unbound.iter() {
            if !seen.iter().any(|(s, _)| s == &slot.slot) {
                seen.push((slot.slot.clone(), slot.reason.clone()));
            }
        }
    }
    if seen.is_empty() {
        out.push_str("| — | 本轮全部信号槽均已绑定（若为真空表，说明臂没跑起来） |\n");
    }
    for (slot, reason) in seen {
        out.push_str(&format!("| {slot} | {reason} |\n"));
    }

    out.push_str("\n## 评测可信度自校（任一条不过 ⇒ 上面的分数作废）\n\n");
    out.push_str("| 自校项 | 结果 | 事实 |\n|---|---|---|\n");
    for c in ev.checks.iter() {
        out.push_str(&format!(
            "| {} | {} | {} |\n",
            c.name,
            if c.ok { "✓" } else { "✗" },
            c.detail
        ));
    }

    out.push_str("\n## 校准分片（阈值在此定，判定不用它 ⇒ R-77）\n\n");
    out.push_str(
        "| 场景 | 真值根因 | 检出异常 | 结论态 | 置信档 | 判定 |\n|---|---|---|---|---|---|\n",
    );
    for o in ev.calibration.iter() {
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} |\n",
            o.scenario_id,
            o.fault.label(),
            if o.ran {
                if o.found.is_empty() {
                    "—".to_string()
                } else {
                    o.found
                        .iter()
                        .map(|k| k.label())
                        .collect::<Vec<_>>()
                        .join(",")
                }
            } else {
                format!("NOT_RUN({})", o.source)
            },
            if o.ran {
                o.conclusion().label().to_string()
            } else {
                "—".to_string()
            },
            o.confidence,
            o.status(),
        ));
    }

    out
}

fn join_faults(list: &[FaultClass]) -> String {
    if list.is_empty() {
        "—".to_string()
    } else {
        list.iter().map(|f| f.label()).collect::<Vec<_>>().join(">")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// crosswalk 必须是全函数：清单里出现过的异常 ID 与规则号一个都不能漏。
    ///
    /// 漏一条的后果不是编译失败，而是**静默少算命中**——所以这里按产品侧的字面
    /// 清单钉数量，产品加规则却不加映射时本用例当场判红。
    #[test]
    fn the_anomaly_crosswalk_covers_all_eleven_product_rules() {
        assert_eq!(ANOMALY_ID_TO_KIND.len(), 11);
        assert_eq!(
            ANOMALY_ID_TO_KIND
                .iter()
                .filter(|(_, kind, _)| kind.is_some())
                .count(),
            10,
            "§8.10 回归规则按裁定映射不到观测面（异常身份不含指标名）"
        );
        for (id, _, why) in ANOMALY_ID_TO_KIND {
            assert!(
                id.starts_with("an-"),
                "异常 ID 必须取 `an-<dashed-rule>` 形: {id}"
            );
            assert!(!why.is_empty(), "{id} 的映射依据不能空着");
        }
    }

    #[test]
    fn the_fault_crosswalk_covers_every_rule_in_the_engine_table() {
        assert_eq!(RULE_TO_FAULT.len(), 22, "产品 §10 规则表是 22 条");
        for n in 1..=22 {
            let id = format!("P8-R{n:02}");
            assert!(
                RULE_TO_FAULT.iter().any(|(key, _, _)| *key == id),
                "{id} 没有映射行：新增规则必须同时给出真值词表归属或显式 None"
            );
        }
        let unmapped: Vec<&str> = RULE_TO_FAULT
            .iter()
            .filter(|(_, f, _)| f.is_none())
            .map(|(id, _, _)| *id)
            .collect();
        assert_eq!(
            unmapped,
            vec!["P8-R21"],
            "只有部署变更类无处安放；放宽它就是自评"
        );
    }

    /// 映射不到的规则占 Top-1 时必须记 miss，而不是让第二名冒充 Top-1。
    #[test]
    fn an_unmapped_top_one_rule_cannot_be_replaced_by_the_next_mapped_one() {
        let lines = [
            RankLine {
                id: "H-P8-R21".into(),
                rank: 1,
                confidence: 0.9,
                supporting: 0,
                contradicting: 0,
                family: "Environment".into(),
            },
            RankLine {
                id: "H-P8-R13".into(),
                rank: 2,
                confidence: 0.5,
                supporting: 0,
                contradicting: 0,
                family: "Application".into(),
            },
        ];
        let acceptable = [FaultClass::MethodInvocationOverhead];
        let hit = lines
            .iter()
            .take(1)
            .any(|l| match_rule(rule_of(&l.id)).is_some_and(|f| acceptable.contains(&f)));
        assert!(!hit, "R21 不可映射 ⇒ Top-1 必须 miss，哪怕 R13 就在第二名");
        assert!(match_rule("P8-R13").is_some(), "R13 本身是可映射的");
    }

    #[test]
    fn only_direct_and_mapped_comparability_clear_the_hard_gate() {
        let detect = |value: serde_json::Value| DetectFacts {
            detections: 1,
            comparability: value,
            exit_code: "SUCCESS".into(),
            rows_written: 1,
            sample_count: 1,
            blocked: false,
            not_evaluated: Vec::new(),
            unwired_slots: Vec::new(),
        };
        assert_eq!(
            comparability_of(Some(&detect(serde_json::json!("DIRECT")))),
            Comparability::Comparable
        );
        assert_eq!(
            comparability_of(Some(&detect(serde_json::json!("MAPPED")))),
            Comparability::Comparable
        );
        // 对象形的 INDETERMINATE 与缺席都必须落硬门：没判据不等于可比。
        assert_eq!(
            comparability_of(Some(&detect(serde_json::json!({"INDETERMINATE": ["x"]})))),
            Comparability::NotComparable
        );
        assert_eq!(comparability_of(None), Comparability::NotComparable);
    }

    #[test]
    fn the_six_conclusion_states_parse_exactly_and_nothing_else() {
        for status in ConclusionStatus::ALL {
            let text = match status {
                ConclusionStatus::Confirmed => "CONFIRMED",
                ConclusionStatus::StronglySupported => "STRONGLY_SUPPORTED",
                ConclusionStatus::Probable => "PROBABLE",
                ConclusionStatus::Possible => "POSSIBLE",
                ConclusionStatus::Inconclusive => "INCONCLUSIVE",
                ConclusionStatus::Undetermined => "UNDETERMINED",
            };
            assert_eq!(parse_status(text), Some(status), "{text} 必须解析回自身");
        }
        // 「UNKNOWN」是 JPA-09-005 的另一套词表（C1/D-256），出现在这里就是词表漂移。
        assert_eq!(parse_status("UNKNOWN"), None);
        assert_eq!(parse_status("REJECTED"), None);
    }

    /// 臂报里的 `observation_path` 是相对仓库根的路径，而评测器可以从任何目录跑。
    /// 解不开时覆盖率会默默变成 0/N → 「证据完备度」算成 0.000，看起来像
    /// 引擎证据差而不是文件读不到（本模块初版正是这样静默错了一整列）。
    /// 所以解析链必须可测，而读不到必须走 `OBSERVATION_LOADED[*]` 判红。
    #[test]
    fn a_relative_observation_path_resolves_against_the_given_root() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("时钟")
            .as_nanos();
        let root = std::env::temp_dir().join(format!("poc17-obs-{stamp}"));
        let dir = root.join("SX");
        std::fs::create_dir_all(&dir).expect("建临时目录");
        let file = dir.join(crate::artifact::OBSERVATION);
        std::fs::write(
            &file,
            r#"{"gc_count":7,"gc_pause_total_ms":2.553,"window_seconds":20.0}"#,
        )
        .expect("写观测件");

        let row = EngineRow {
            // 用一个不存在的场景号：否则「夹具目录回落」这一档会掺进来，
            // 本用例就成了依赖仓库里有没有缓存件的坏测试。
            scenario_id: "SX".to_string(),
            ran: true,
            skip_reason: None,
            anomaly_ids: Vec::new(),
            unknown_rules: Vec::new(),
            counts_agree: None,
            detect: None,
            analyze_pass1: None,
            analyze_pass2: None,
            relations: Vec::new(),
            hypotheses: Vec::new(),
            relate_failures: Vec::new(),
            evidence_arm_engaged: None,
            symptom: None,
            slots_unbound: Vec::new(),
            slots_bound: Vec::new(),
            // 臂从仓库根跑 ⇒ 记的是相对路径（且此刻的 CWD 不保证是仓库根）。
            observation_path: Some("obs/SX/observation.json".to_string()),
        };
        let resolved = load_observation(&row, Some(&root)).expect("以观测根为根必须解得开");
        assert_eq!(resolved.gc_count, Some(7));
        assert_eq!(resolved.window_seconds, Some(20.0));
        // 不指根 ⇒ 读不到就如实 `None`（后面由 `OBSERVATION_LOADED[*]` 判红），
        // 不得凭相对路径的片段猜出一个观测向量。
        assert_eq!(
            load_observation(&row, None).map(|o| o.gc_count),
            None,
            "不指根时本用例的场景必须读不到"
        );
        std::fs::remove_dir_all(&root).ok();
    }
}
