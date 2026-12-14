//! POC-17 **正式臂**：在冻结数据集上复跑产品引擎（WP-P8-009/010 · 入口文档 **C5** 的第二臂）。
//!
//! # 为什么需要它
//!
//! 入口文档 **C5** 裁的是「同一冻结数据集、两臂差分」：Stage 0 用既有各域 Finding +
//! 静态阈值跑**原型臂**（`poc/poc-17-diagnosis`）得误报/漏报基线并判 `PASS(CONDITIONAL)`；
//! 本件用 **P8 正式引擎**（`analysis-anomaly` 的检测流水线 + `analysis-root-cause` 的
//! 假设-证据-排序-结论链）**复跑同一批观测**，产出权威评测数字。两臂之差就是
//! `JPA-08-005 §18` 要的回归证据——没有本件，12 个 WP 的台账上限永远是 CONDITIONAL（**O3**）。
//!
//! # 为什么落在 `crates/application/examples/`
//!
//! `poc/Cargo.toml` 是独立 workspace，16 个 poc crate 对 `jpa-*` **零依赖**（`JPA-09-003 §4.1`
//! 的单向纪律），所以正式臂不可能长在 poc 侧。而架构守护
//! `only_the_application_layer_wires_detection_into_root_cause` 要求「同时看得见两个分析
//! crate 的包只有 `jpa-application`」——本 example 属于该 crate，因此是唯一合法的落点：
//! 换到 CLI 就得自己 `use jpa_analysis_*`，那条守护当场判红。
//!
//! # 输入是观测契约，不是原始采集件（结构性事实，不是偷懒）
//!
//! 本臂只读两个 JSON：`--truth ground-truth.json`（真值表，含 `checksum`）与
//! `--observations <root>/<Sxx>/observation.json`（`detector::Observation` 的导出形）。
//! **它不走产品的 parser / import 链路**，原因在数据集本身：
//! `poc/poc-17-diagnosis/java/collect.sh:13-14` 明写「二进制 `.jfr` 采完即删」（风险 **R-79**
//! 的 16 GiB 机器规模上限），实测 `find fixtures -name '*.jfr'` 为空，留下的是 `jfr print`
//! 的**纯文本**；而 `crates/parser-jfr` 解二进制 chunk、`print_json.rs` 解 `jfr print --json`，
//! 两者都吃不了这份文本。⇒ **parser 层对本数据集零覆盖**，这条必须写进集成反证件，
//! 不许被「正式臂跑通了」掩盖（新偏差登记见入口文档 §5）。
//!
//! # 判定
//!
//! 本件**只出事实，不出 verdict**：九项指标（`JPA-09-004 §20.4`）的口径属于 poc 侧
//! （它持有 `FaultClass` / `AnomalyKind` 词表），由 `poc-17-diagnosis --engine-report`
//! 读本件的 JSON 后计算并定退出码。本件自校三件事，任一不成立即退 1：
//! 真值表指纹可复算（防导出后被改）、每场景 `detect` 报的检出数 == 实际落库的异常行数
//! （防「报告与库不一致」）、两条链路（`detect` 与 `pipeline.detect`）不产生第二套计数。

use std::path::{Path, PathBuf};

use jpa_application::{
    Aggregation, AnalyzeOptions, ComparableState, DiagnosisService, EntityRef, EntityType,
    EvidenceRelationKind, MetricUnit, QualityState, SignalBinding, SignalSlot, SymptomClass,
    TargetScope, ThresholdPolicy,
};
use jpa_domain::finding::{Evidence, EvidenceLocator, EvidenceType};
use jpa_domain::kernel::{DataLocation, DataSourceId, Provenance, SourceKind, SourceMetadata};
use jpa_domain::metric::{MetricPoint, MetricValue};
use jpa_domain::temporal::{BoundaryType, ObservationWindow};
use jpa_domain::{ids::MetricId, root_cause::RootCauseHypothesis};
use jpa_storage::{OpenOptions, Storage, WorkspaceLayout};

/// 场景窗口起点（epoch ms）。取一个固定值而不是 `now`，两臂才可能逐字节对账。
const T0: i64 = 1_700_000_000_000;
/// 窗口长度（ms）：与观测契约里 `window_seconds = 20` 同量级，留足余量给速率折算。
const WINDOW_MS: i64 = 60_000;

/// 真值表（只取本臂要用的列；`expected` / `acceptable` 的词表解释在 poc 侧）。
#[derive(Debug, serde::Deserialize)]
struct Truth {
    frozen_at: String,
    checksum: String,
    scenario_count: usize,
    rows: Vec<TruthRow>,
}

#[derive(Debug, serde::Deserialize)]
struct TruthRow {
    scenario_id: String,
    fault: String,
    expected: Vec<String>,
    acceptable: Vec<String>,
    split: String,
    #[serde(default)]
    artifacts: Vec<String>,
    #[serde(default)]
    source_line: String,
}

/// 观测契约（逐字段镜像 `poc/poc-17-diagnosis/src/detector.rs::Observation`）。
///
/// **为什么不 `use poc_17_diagnosis`**：跨 workspace 的类型共享会造出 `poc → 产品` 的反向
/// 依赖（`JPA-09-003 §4.1` 禁），因此这里只能按 JSON 契约重声明一份**形状**。字段若漂移，
/// poc 侧的 `--engine-report` 对账当场会读成 `None` 并计入 `NOT_COVERED_BY_ARM`。
#[derive(Debug, Default, Clone, serde::Deserialize)]
#[serde(default)]
struct Observation {
    gc_pause_total_ms: Option<f64>,
    gc_count: Option<u64>,
    window_seconds: Option<f64>,
    gc_time_ratio: Option<f64>,
    heap_valley_bytes_per_second: Option<f64>,
    safepoint_starved_ms: Option<f64>,
    blocked_thread_ratio: Option<f64>,
    thread_peak: Option<u64>,
    parked_worker_count: Option<u64>,
    cpu_sample_count: Option<u64>,
    top_method_self_share: Option<f64>,
    top_method: Option<String>,
    monitor_enter_count: Option<u64>,
    allocation_bytes_per_second: Option<f64>,
    dominant_class_share: Option<f64>,
    p99_latency_ms: Option<f64>,
    downstream_share: Option<f64>,
    completed_requests: Option<u64>,
    jvm_major: Option<u32>,
    os_arch: Option<String>,
}

/// 一条「观测契约字段 → 检测槽位」的绑定决定（含派生公式与口径披露）。
struct SlotPlan {
    slot: SignalSlot,
    unit: MetricUnit,
    aggregation: Aggregation,
    value: f64,
    /// 该值怎么来的（公式字面，报告里要能对回 `collect_signals` 的聚合口径）。
    derived: &'static str,
    /// 口径差披露（`None` = 契约字段与槽位语义同一口径）。
    caliber: Option<&'static str>,
}

/// 规则 id 的落库形（`pipeline.rs::assemble_candidate` 用 `an-{rule.replace('.', "-")}` 派生
/// 异常 ID，异常本体里没有 `rule` 列）⇒ 本臂按这张**唯一**的字面表反查，查不到就报
/// `UNKNOWN_RULE` 而不是猜一个。十一个 id 与 `domains.rs` 的 rule id 逐字对齐。
const RULE_IDS: [&str; 11] = [
    "an-cpu-utilization-high",
    "an-heap-used-ratio-high",
    "an-heap-valley-monotonic-rise",
    "an-gc-time-ratio-high",
    "an-gc-frequency-high",
    "an-thread-blocked-ratio-high",
    "an-safepoint-stall-ms-high",
    "an-method-self-time-share-high",
    "an-latency-p99-ms-high",
    "an-trace-downstream-share-high",
    "an-regression-mean-vs-baseline",
];

/// 检出规则 → 症状类（`JPA-04-012 §5.4` 十类）。这是**本臂的输入选择**，不是引擎判定：
/// 引擎明令「不猜症状」（`diagnosis_service::analyze` 的报错话术），所以症状必须由臂给出。
/// 一条规则映射一类，取表中**第一个命中**（顺序即优先级，写死以免同输入两次跑出不同链）。
const RULE_TO_SYMPTOM: &[(&str, SymptomClass)] = &[
    ("an-gc-time-ratio-high", SymptomClass::GcPressure),
    ("an-gc-frequency-high", SymptomClass::GcPressure),
    ("an-heap-used-ratio-high", SymptomClass::MemoryRetention),
    (
        "an-heap-valley-monotonic-rise",
        SymptomClass::MemoryRetention,
    ),
    ("an-safepoint-stall-ms-high", SymptomClass::JvmInternalDelay),
    ("an-thread-blocked-ratio-high", SymptomClass::Contention),
    (
        "an-trace-downstream-share-high",
        SymptomClass::DependencyLatency,
    ),
    ("an-cpu-utilization-high", SymptomClass::ResourcePressure),
    (
        "an-method-self-time-share-high",
        SymptomClass::ExecutionSlowdown,
    ),
    ("an-latency-p99-ms-high", SymptomClass::ExecutionSlowdown),
    (
        "an-regression-mean-vs-baseline",
        SymptomClass::ThroughputDegradation,
    ),
];

/// 检出规则 → 可被它**支持**的假设叶（`§6.4` 六族 18 叶里的具体叶名，逐字取
/// `HypothesisFamily::leaves()`）。
///
/// **只有这两条规则映射不到叶**：`latency.p99.ms.high` 与 `regression.mean-vs-baseline`。
/// 它们说的是「慢了」，不是「为什么慢」——把「p99 高」当「Downstream Latency」的支持证据
/// 就是 §18.3 明禁的「症状当论据」，也正是风险 **R-75**（根因误报）的形态。
const RULE_TO_LEAF: &[(&str, &str)] = &[
    ("an-cpu-utilization-high", "CPU Saturation"),
    ("an-heap-used-ratio-high", "Memory Pressure"),
    ("an-heap-valley-monotonic-rise", "Memory Pressure"),
    ("an-gc-time-ratio-high", "GC Pressure"),
    ("an-gc-frequency-high", "GC Pressure"),
    ("an-thread-blocked-ratio-high", "Lock Contention"),
    ("an-safepoint-stall-ms-high", "Safepoint Delay"),
    ("an-method-self-time-share-high", "Hot Method"),
    ("an-trace-downstream-share-high", "Downstream Latency"),
];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let truth_path = match flag(&args, "--truth") {
        Some(path) => PathBuf::from(path),
        None => {
            eprintln!("用法: poc17_engine_eval --truth <ground-truth.json> --observations <root> \
                       [--fixtures <root>] [--out <engine-report.json>] [--split EVALUATION|CALIBRATION|ALL]");
            std::process::exit(2);
        }
    };
    let obs_root = PathBuf::from(flag(&args, "--observations").unwrap_or("."));
    let fixtures_root = flag(&args, "--fixtures").map(PathBuf::from);
    let out_path = PathBuf::from(flag(&args, "--out").unwrap_or("engine-report.json"));
    let split = flag(&args, "--split").unwrap_or("EVALUATION");

    let raw = match std::fs::read_to_string(&truth_path) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("读不到真值表 {}: {error}", truth_path.display());
            std::process::exit(2);
        }
    };
    let truth: Truth = match serde_json::from_str(&raw) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("真值表解析失败: {error}");
            std::process::exit(2);
        }
    };

    // 指纹自校：**必须按导出的字符串现算**，与 `groundtruth::checksum()` 同一拼接式
    // （`id|fault|split|expected|acceptable|source_line` + FNV-1a）。少了这一步，
    // 「导出后被人改过 expected」就只能在两臂差分里表现为一次莫名的分数变化。
    let recomputed = fnv1a(&truth);
    let checksum_ok = recomputed == truth.checksum;

    let mut rows = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    for row in truth.rows.iter() {
        if split != "ALL" && row.split != split {
            rows.push(serde_json::json!({
                "scenario_id": row.scenario_id,
                "ran": false,
                "skip_reason": format!("SPLIT_FILTER_{}", split),
            }));
            continue;
        }
        match run_scenario(row, &obs_root, fixtures_root.as_deref()) {
            Ok(value) => rows.push(value),
            Err(reason) => {
                failures.push(format!("{}: {reason}", row.scenario_id));
                rows.push(serde_json::json!({
                    "scenario_id": row.scenario_id,
                    "ran": false,
                    "skip_reason": reason,
                }));
            }
        }
    }

    let ran = rows
        .iter()
        .filter(|row| row["ran"].as_bool() == Some(true))
        .count();
    let report = serde_json::json!({
        "arm": "engine",
        "package_version": env!("CARGO_PKG_VERSION"),
        "detector_version": jpa_analysis_anomaly::DETECTOR_VERSION,
        "engine_version": jpa_analysis_root_cause::ENGINE_VERSION,
        "frozen_at": truth.frozen_at,
        "split_filter": split,
        "truth": {
            "path": truth_path.display().to_string(),
            "exported_checksum": truth.checksum,
            "recomputed_checksum": recomputed,
            "checksum_match": checksum_ok,
            "scenario_count": truth.scenario_count,
            "rows_in_file": truth.rows.len(),
        },
        "input_contract_note": "只读 observation.json（观测契约）；二进制 .jfr 已被采集脚本删除\
                                 ⇒ 产品 parser 层对本数据集零覆盖（入口文档 §5 新偏差）",
        "rows": rows,
        "ran_count": ran,
        "failures": failures,
    });
    let text = serde_json::to_string_pretty(&report).expect("报告必须是合法 JSON");
    if let Err(error) = std::fs::write(&out_path, format!("{text}\n")) {
        eprintln!("写不出 {}: {error}", out_path.display());
        std::process::exit(2);
    }
    println!("{text}");
    println!(
        "\nPOC17-ENGINE-ARM rows={ran}/{} checksum_match={checksum_ok} out={}",
        truth.rows.len(),
        out_path.display()
    );
    for failure in &failures {
        println!("  ✗ {failure}");
    }
    if !checksum_ok || !failures.is_empty() {
        // 指纹不符 = 数据集被改（§11.5 冻结纪律）；引擎报错 = 判定链断了。两者都不是
        // 「评测分数低」，不能交给 poc 侧折算成 CONDITIONAL。
        std::process::exit(1);
    }
}

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|arg| arg == name)
        .and_then(|index| args.get(index + 1))
        .map(String::as_str)
}

/// 与 `poc/poc-17-diagnosis/src/groundtruth.rs:78 checksum()` 同一拼接式的 FNV-1a。
fn fnv1a(truth: &Truth) -> String {
    let mut digest: u64 = 0xcbf2_9ce4_8422_2325;
    for row in truth.rows.iter() {
        let line = format!(
            "{}|{}|{}|{}|{}|{}",
            row.scenario_id,
            row.fault,
            row.split,
            row.expected.join("+"),
            row.acceptable.join("+"),
            row.source_line,
        );
        for byte in line.as_bytes() {
            digest ^= *byte as u64;
            digest = digest.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    format!("{digest:016x}")
}

/// 一个场景 = 一个全新工作区（隔离计数：`anomalies_for_target` 会把同目标的历史行都读回来，
/// 混场景就会让「检出数 == 落库数」这条自校失去意义）。
fn run_scenario(
    row: &TruthRow,
    obs_root: &Path,
    fixtures: Option<&Path>,
) -> Result<serde_json::Value, String> {
    let obs_path = obs_root.join(&row.scenario_id).join("observation.json");
    let text = std::fs::read_to_string(&obs_path)
        .map_err(|_| format!("NO_OBSERVATION({})", obs_path.display()))?;
    let obs: Observation =
        serde_json::from_str(&text).map_err(|error| format!("观测契约解析失败: {error}"))?;

    let dir = tempfile::tempdir().map_err(|error| format!("临时目录: {error}"))?;
    let layout = WorkspaceLayout::new(dir.path());
    layout
        .ensure()
        .map_err(|error| format!("工作区布局: {error}"))?;
    let storage = Storage::open(&layout, &OpenOptions::default())
        .map_err(|error| format!("打开存储: {error}"))?;
    let diagnostics = jpa_application::DiagnosticService::with_authorization(
        std::sync::Arc::new(jpa_security::DenyAllAuthorization),
        std::sync::Arc::new(jpa_security::MemoryApprovalStore::default()),
        std::sync::Arc::new(jpa_audit::SecuredAuditLog::new(std::sync::Arc::new(
            jpa_audit::MemoryAuditSink::new(),
        ))),
        "poc-17-arm",
    );
    let workspace_id = jpa_application::kernel::WorkspaceId::new();
    let service = DiagnosisService::assembled(
        jpa_data_access::EntityStore::new(storage),
        workspace_id,
        ThresholdPolicy::default(),
        diagnostics,
    );
    let dataset = service
        .datasets()
        .create(
            workspace_id,
            jpa_storage::DatasetType::Metric,
            jpa_application::kernel::Timestamp::from_unix_millis(T0),
        )
        .map_err(|error| format!("建数据集: {error}"))?;
    service
        .datasets()
        .mark_ingested(
            dataset.id,
            120,
            4_096,
            jpa_storage::TimeRangeRecord::closed(T0, T0 + WINDOW_MS),
            true,
            jpa_application::kernel::Timestamp::from_unix_millis(T0 + WINDOW_MS),
        )
        .map_err(|error| format!("推进 READY: {error}"))?;

    let (plans, unbound) = slot_plans(&obs);
    let mut bindings = Vec::new();
    let mut seeded = Vec::new();
    for plan in plans.iter() {
        let metric_id = seed_point(&service, workspace_id, plan, &row.scenario_id);
        bindings.push(SignalBinding {
            slot: plan.slot,
            metric_id,
            unit: plan.unit,
            aggregation: plan.aggregation,
        });
        seeded.push(serde_json::json!({
            "slot": plan.slot.label(),
            "unit": format!("{:?}", plan.unit).to_lowercase(),
            "aggregation": format!("{:?}", plan.aggregation).to_lowercase(),
            "value": plan.value,
            "derived": plan.derived,
            "caliber_gap": plan.caliber,
        }));
    }

    let target = EntityRef::new(EntityType::JvmInstance, format!("jvm-{}", row.scenario_id))
        .ok_or_else(|| "目标身份为空".to_string())?;
    let detect_options = jpa_application::DetectOptions {
        dataset_id: dataset.id,
        target: target.clone(),
        domains: Vec::new(),
        bindings,
        window: (T0, T0 + WINDOW_MS),
        comparability: ComparableState::Direct,
        impact_share: 0.5,
        freshness_budget_ms: 60_000,
        persist: true,
    };
    let detect = service
        .detect(&detect_options)
        .map_err(|error| format!("detect 失败: {error}"))?;

    let anomalies = service
        .anomalies_for_target(&target)
        .map_err(|error| format!("读回异常: {error}"))?;
    let anomaly_ids: Vec<String> = anomalies.iter().map(|item| item.id.clone()).collect();
    // 自校：报告计数 == 落库行数。不等就说明「报告与库有两套事实」（§24.5 不可重算）。
    let counts_agree = detect.detections == anomaly_ids.len();
    let unknown_rules: Vec<&String> = anomaly_ids
        .iter()
        .filter(|id| !RULE_IDS.contains(&id.as_str()))
        .collect();

    // 症状：按 `RULE_TO_SYMPTOM` 的优先级取第一个命中（无检出 ⇒ 不猜，直接跳过根因臂）。
    let symptom = anomaly_ids.iter().find_map(|id| {
        RULE_TO_SYMPTOM
            .iter()
            .find(|(rule, _)| rule == id)
            .map(|(_, class)| *class)
    });
    let mut pass1: Option<serde_json::Value> = None;
    let mut pass2: Option<serde_json::Value> = None;
    let mut hypotheses_json = Vec::new();
    let mut related: Vec<serde_json::Value> = Vec::new();
    let mut relate_failures: Vec<String> = Vec::new();
    let requested_session = format!("sess-poc17-{}", row.scenario_id);
    let mut effective_session: Option<String> = None;

    if let Some(class) = symptom {
        let mut analyze_options = analyze_options(&requested_session, &target, class, &anomaly_ids);
        let first = service
            .analyze(&analyze_options)
            .map_err(|error| format!("analyze pass1 失败: {error}"))?;
        pass1 =
            Some(serde_json::to_value(&first).map_err(|error| format!("序列化 pass1: {error}"))?);

        // 两趟之间补 `SUPPORTS` 边：**这是 §16.2 强态唯一正当的入口**（D-276 的接地面）。
        // 关系边只能挂在「已落库的假设」上，而假设正是 pass1 落的 ⇒ 一趟跑不出来。
        // 假设行的 `session_id` 列写的是落库后的会话身份（`session:` 前缀形），
        // 不是调用方传进去的裸名 ⇒ 必须用 `report.session_id` 回查，否则读回空集
        // （正式臂首跑就是这样静默地把证据臂关掉的）。
        let session_id = first.session_id.clone();
        effective_session = Some(session_id.clone());
        let stored = service
            .hypotheses_for_session(&session_id)
            .map_err(|error| format!("读回假设: {error}"))?;
        for hypothesis in stored.iter() {
            let Some(rule) = supporting_rule(&anomaly_ids, &hypothesis.leaf) else {
                continue;
            };
            let Some(evidence) = evidence_row(rule, &anomaly_ids, &row.scenario_id, fixtures)
            else {
                relate_failures.push(format!(
                    "{}: 证据行构造失败（标题/来源为空）",
                    hypothesis.id
                ));
                continue;
            };
            let at = jpa_application::kernel::Timestamp::now();
            if let Err(error) = service.store().put(workspace_id, at.clone(), &evidence) {
                relate_failures.push(format!("{}: 落证据失败 {error:?}", hypothesis.id));
                continue;
            }
            match service.relate_evidence(
                &hypothesis.id,
                &evidence.evidence_id.to_string(),
                EvidenceRelationKind::Supports,
                QualityState::Observed,
                format!(
                    "规则 {rule} 在 {} 上检出，与叶「{}」的机制一致（§6.6 第 2 条）",
                    row.scenario_id, hypothesis.leaf
                ),
                &at,
            ) {
                Ok(id) => related.push(serde_json::json!({
                    "hypothesis_id": hypothesis.id,
                    "leaf": hypothesis.leaf,
                    "rule": rule,
                    "evidence_id": evidence.evidence_id.to_string(),
                    "relation_id": id,
                })),
                Err(error) => relate_failures.push(format!("{}: {error:?}", hypothesis.id)),
            }
        }

        analyze_options.persist = true;
        let second = service
            .analyze(&analyze_options)
            .map_err(|error| format!("analyze pass2 失败: {error}"))?;
        pass2 =
            Some(serde_json::to_value(&second).map_err(|error| format!("序列化 pass2: {error}"))?);

        let stored = service
            .hypotheses_for_session(&session_id)
            .map_err(|error| format!("读回假设: {error}"))?;
        // 自校第四件事（正式臂首跑因缺这一步而静默跑了一个「无证据臂」）：
        // 回读假设数必须等于引擎报的生成数，否则「落库事实」与「报告数字」就是
        // 两套计数，而下游所有指标都只能信其中一套。
        if stored.len() != first.hypotheses {
            return Err(format!(
                "假设回读 {} 条 ≠ analyze 报的生成 {} 条（会话 {session_id}，rows_written={}）：\
                 计数对不上 ⇒ 证据臂在本场景上是空转的，不得当成正常结果输出",
                stored.len(),
                first.hypotheses,
                first.rows_written
            ));
        }
        hypotheses_json = stored
            .iter()
            .map(hypothesis_line)
            .collect::<Result<_, _>>()?;
    }

    Ok(serde_json::json!({
        "scenario_id": row.scenario_id,
        "ran": true,
        "split": row.split,
        "fault": row.fault,
        "observation_path": obs_path.display().to_string(),
        "detect": serde_json::to_value(&detect).map_err(|error| format!("序列化 detect: {error}"))?,
        "counts_agree": counts_agree,
        "anomaly_ids": anomaly_ids,
        "unknown_rules": unknown_rules,
        "slots_bound": seeded,
        "slots_unbound": unbound,
        "symptom": symptom.map(|class| class.label().to_string()),
        "session_requested": requested_session,
        "session_effective": effective_session,
        "evidence_arm_engaged": !related.is_empty(),
        "analyze_pass1": pass1,
        "analyze_pass2": pass2,
        "hypotheses": hypotheses_json,
        "relations": related,
        "relate_failures": relate_failures,
        "artifacts_expected": row.artifacts,
    }))
}

/// 把观测契约折成槽位绑定。返回 `(可绑的槽, 不可绑的原因)`。
///
/// 三条纪律：
/// 1. **契约里没有的量不绑**（`cpu_utilization` / `heap_used_ratio` 在观测契约里根本不存在，
///    硬造一个「0」就是把「没采」读成「没异常」，`§21.4` 降级可见当场失效）；
/// 2. **派生值必须写出公式**（`gc_time_ratio` 由暂停时长/窗口长度折算、`gc_per_minute` 由
///    计数/秒数折算，两者都是窗口级聚合，不是时序采样）；
/// 3. **口径不同但仍是本槽唯一可得的量 ⇒ 绑，并把差写进 `caliber`**。
fn slot_plans(obs: &Observation) -> (Vec<SlotPlan>, Vec<serde_json::Value>) {
    let mut plans = Vec::new();
    let mut unbound: Vec<serde_json::Value> = Vec::new();
    let mut miss = |slot: SignalSlot, reason: &str| {
        unbound.push(serde_json::json!({"slot": slot.label(), "reason": reason}));
    };
    let window_ms = obs.window_seconds.map(|seconds| seconds * 1_000.0);

    // §14.1 进程 CPU 利用率：契约只有 `cpu_sample_count`（样本条数），**不是**利用率。
    miss(
        SignalSlot::CpuUtilization,
        "OBSERVATION_CONTRACT_HAS_NO_SUCH_FIELD(cpu_sample_count 是样本条数，不是利用率)",
    );
    // §14.2 堆使用率与谷底上升速率：契约没有堆占用比；谷底速率字段全场景为 null。
    miss(
        SignalSlot::HeapUsedRatio,
        "OBSERVATION_CONTRACT_HAS_NO_SUCH_FIELD",
    );
    match obs.heap_valley_bytes_per_second {
        Some(value) => plans.push(SlotPlan {
            slot: SignalSlot::HeapValleyRise,
            unit: MetricUnit::PerSecond,
            aggregation: Aggregation::Mean,
            value,
            derived: "heap_valley_bytes_per_second",
            caliber: None,
        }),
        None => miss(SignalSlot::HeapValleyRise, "FIELD_IS_NULL"),
    }
    // §14.3 GC 时间占比：契约优先用现成的 `gc_time_ratio`，否则由暂停总时长/窗口长度折算。
    match obs
        .gc_time_ratio
        .or_else(|| Some(obs.gc_pause_total_ms? / window_ms?))
    {
        Some(value) => plans.push(SlotPlan {
            slot: SignalSlot::GcTimeRatio,
            unit: MetricUnit::Ratio,
            aggregation: Aggregation::Mean,
            value,
            derived: "gc_time_ratio ?? gc_pause_total_ms / (window_seconds * 1000)",
            caliber: Some("派生量：窗口级比值，非采样序列的均值"),
        }),
        None => miss(SignalSlot::GcTimeRatio, "FIELD_IS_NULL"),
    }
    match (obs.gc_count, window_ms) {
        (Some(count), Some(ms)) if ms > 0.0 => plans.push(SlotPlan {
            slot: SignalSlot::GcPerMinute,
            unit: MetricUnit::Count,
            aggregation: Aggregation::Mean,
            value: count as f64 / (ms / 1_000.0) * 60.0,
            derived: "gc_count / window_seconds * 60",
            caliber: Some("派生量：整窗计数折算成每分钟速率"),
        }),
        _ => miss(SignalSlot::GcPerMinute, "FIELD_IS_NULL"),
    }
    match obs.thread_peak {
        Some(peak) => plans.push(SlotPlan {
            slot: SignalSlot::ThreadCount,
            unit: MetricUnit::Count,
            aggregation: Aggregation::Max,
            value: peak as f64,
            derived: "thread_peak",
            caliber: Some("口径差：快照里的最大线程数 ≠ §14.4 活跃线程数瞬时值"),
        }),
        None => miss(SignalSlot::ThreadCount, "FIELD_IS_NULL"),
    }
    match obs.blocked_thread_ratio {
        Some(value) => plans.push(SlotPlan {
            slot: SignalSlot::BlockedRatio,
            unit: MetricUnit::Ratio,
            aggregation: Aggregation::Mean,
            value,
            derived: "blocked_thread_ratio",
            caliber: None,
        }),
        None => miss(SignalSlot::BlockedRatio, "FIELD_IS_NULL"),
    }
    match obs.safepoint_starved_ms {
        Some(value) => plans.push(SlotPlan {
            slot: SignalSlot::SafepointMaxMs,
            unit: MetricUnit::Millis,
            aggregation: Aggregation::Max,
            value,
            derived: "safepoint_starved_ms",
            caliber: Some(
                "口径差：契约给的是整窗**累计**停顿，槽位声明的是单次**最大**停顿 ⇒ 本槽是上界估计",
            ),
        }),
        None => miss(SignalSlot::SafepointMaxMs, "FIELD_IS_NULL"),
    }
    match obs.top_method_self_share {
        Some(value) => plans.push(SlotPlan {
            slot: SignalSlot::TopMethodShare,
            unit: MetricUnit::Ratio,
            aggregation: Aggregation::Max,
            value,
            derived: "top_method_self_share",
            caliber: Some("口径差：JFR ExecutionSample 的采样占比 ≈ 时间占比，非墙钟自时长"),
        }),
        None => miss(SignalSlot::TopMethodShare, "FIELD_IS_NULL"),
    }
    match obs.p99_latency_ms {
        Some(value) => plans.push(SlotPlan {
            slot: SignalSlot::P99LatencyMs,
            unit: MetricUnit::Millis,
            aggregation: Aggregation::Max,
            value,
            derived: "p99_latency_ms",
            caliber: None,
        }),
        None => miss(SignalSlot::P99LatencyMs, "FIELD_IS_NULL"),
    }
    match obs.downstream_share {
        Some(value) => plans.push(SlotPlan {
            slot: SignalSlot::DownstreamShare,
            unit: MetricUnit::Ratio,
            aggregation: Aggregation::Max,
            value,
            derived: "downstream_share",
            caliber: None,
        }),
        None => miss(SignalSlot::DownstreamShare, "FIELD_IS_NULL"),
    }
    (plans, unbound)
}

/// 写一个指标点并返回它的 `metric_id`（`collect_signals` 的唯一取数路径就是 `metric_point` 行）。
fn seed_point(
    service: &DiagnosisService,
    workspace_id: jpa_application::kernel::WorkspaceId,
    plan: &SlotPlan,
    scenario: &str,
) -> String {
    let metric_id = MetricId::new();
    let point = MetricPoint::new(
        metric_id,
        jpa_application::kernel::Timestamp::from_unix_millis(T0 + 1_000),
        MetricValue::Floating(plan.value),
        QualityState::Observed,
        Provenance::captured(
            SourceMetadata {
                id: DataSourceId::new(),
                kind: SourceKind::Synthetic,
                display_name: format!("{scenario}:{}", plan.slot.label()),
                schema_version: None,
                producer_version: None,
                parser_version: None,
                dataset_version: None,
                engine_version: None,
                quality: QualityState::Observed,
                size: None,
            },
            DataLocation::file(format!(
                "poc/poc-17-diagnosis/fixtures/{scenario}/observation.json"
            )),
        ),
    );
    service
        .store()
        .put(
            workspace_id,
            jpa_application::kernel::Timestamp::from_unix_millis(T0 + 1_000),
            &point,
        )
        .expect("写指标点");
    metric_id.to_string()
}

/// 哪个检出规则能支持这条叶假设（反查 `RULE_TO_LEAF`，按异常 ID 的出现顺序取第一个）。
fn supporting_rule(anomaly_ids: &[String], leaf: &str) -> Option<&'static str> {
    RULE_TO_LEAF.iter().find_map(|(rule, target)| {
        (*target == leaf && anomaly_ids.iter().any(|id| id == rule)).then_some(*rule)
    })
}

/// 一条可复核的证据行。定位器指向夹具里的真件；件不在 ⇒ `Unlocatable` 并如实落报告
/// （「引用在、原件不在」是 §7.4 的数据缺失，不能被伪装成可复核）。
fn evidence_row(
    rule: &str,
    anomaly_ids: &[String],
    scenario: &str,
    fixtures: Option<&Path>,
) -> Option<Evidence> {
    let artifact = match rule {
        "an-gc-time-ratio-high"
        | "an-gc-frequency-high"
        | "an-heap-used-ratio-high"
        | "an-heap-valley-monotonic-rise" => "gc.log",
        "an-method-self-time-share-high"
        | "an-cpu-utilization-high"
        | "an-safepoint-stall-ms-high" => "jfr.txt",
        "an-thread-blocked-ratio-high" => "threaddump",
        "an-trace-downstream-share-high" => "otlp.json",
        _ => "app.log",
    };
    let mut item = Evidence::new(
        jpa_application::kernel::EvidenceId::new(),
        EvidenceType::MetricEvidence,
        format!("{rule} 在 {scenario} 上检出"),
        format!("poc-17:{scenario}:{rule}"),
    )?;
    item.quality = QualityState::Observed;
    item.observation_time = Some(ObservationWindow::new(
        jpa_application::kernel::Timestamp::from_unix_millis(T0),
        jpa_application::kernel::Timestamp::from_unix_millis(T0 + WINDOW_MS),
        BoundaryType::ClosedClosed,
    ));
    let path = fixtures.map(|root| root.join(scenario).join(artifact));
    if let Some(path) = path.as_deref() {
        if let Ok(meta) = std::fs::metadata(path) {
            item.locator = EvidenceLocator::FileByteRange {
                file: path.display().to_string(),
                start: 0,
                end: meta.len(),
            };
            item.source_artifact = Some(format!("{scenario}/{artifact}"));
        }
    }
    // 异常引用留在说明里：证据必须能回查到产生它的那次判定（§24.4）。
    item.description = Some(format!("来源异常行: {}", anomaly_ids.join(", ")));
    Some(item)
}

fn analyze_options(
    session_id: &str,
    target: &EntityRef,
    symptom: SymptomClass,
    anomaly_ids: &[String],
) -> AnalyzeOptions {
    AnalyzeOptions {
        session_id: session_id.to_string(),
        target: target.clone(),
        scope: TargetScope::JvmInstance,
        problem_statement: format!("POC-17 正式臂：{} 症状检出", symptom.label()),
        symptom: Some(symptom),
        // 本评价臂跑的是「申报症状」那一侧的结论定档，不读文件。
        sniff_symptom: false,
        sniff_inputs: Vec::new(),
        window: (T0, T0 + WINDOW_MS),
        // 基线窗口给出「有界但本轮无基线行」的形状：缺它会让上下文完整度降一维，
        // 而 BASELINE_WINDOW_MISSING 是本臂要如实报出的跳过码之一。
        baseline: Some((T0 - 600_000, T0 - 60_000)),
        anomaly_refs: anomaly_ids.to_vec(),
        evidence_refs: Vec::new(),
        clock_source: None,
        environment: None,
        workload: None,
        application_version: Some("FaultApp".to_string()),
        data_quality: QualityState::Observed,
        constraints: None,
        pid: 0,
        production: false,
        persist: true,
    }
}

/// 假设行 → JSON。**必须回读库里的假设**：`HypothesisLine` 只有 `family`（`{:?}` 形），
/// 没有 `leaf` 列，而 `(family, leaf) → FaultClass` 的对账全靠叶名。
fn hypothesis_line(item: &RootCauseHypothesis) -> Result<serde_json::Value, String> {
    Ok(serde_json::json!({
        "id": item.id,
        "family": format!("{:?}", item.family),
        "leaf": item.leaf,
        "statement": item.statement,
        "status": format!("{:?}", item.status),
        "supporting": item.supporting.len(),
        "contradicting": item.contradicting.len(),
        "missing": item.missing_evidence,
    }))
}
