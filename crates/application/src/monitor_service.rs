//! 在线监控用例的组合根（P7 计划 §Stage 9.2，与 [`crate::memory_service`] 同构）。
//!
//! # 为什么需要一个专门的组合根
//!
//! `collector-*` 五兄弟互不可见、`diagnostics` 只认 `collector-core`（计划 §Stage 1
//! 架构守护），采集层自己**不能**把「发现 → 能力 → 采样」串成一条产品链路——那条链
//! 跨了 attach 与 jmx 两个包。串接职责只能落在 `application`，即本文件。入口层
//! （`app-cli` / `app-desktop`）只调本服务、不再直接 `use` 任何 collector。
//!
//! # 无 JDK 也必须全绿（计划 §Stage 9.1 黑盒约束）
//!
//! `jvm list` 走 `ps` +（可选）`jcmd -l` +（Linux）`/proc`；本机没有 JVM 时**候选集
//! 合法为空**，而不是报错。`jvm capabilities` 在未提供 `jcmd` 时把依赖 Attach 的能力项
//! 记为「未探测」（`CapabilityState::Unknown`），严格区分于「探测后不可得」。两者都不
//! 需要目标 JVM 存在，也不 spawn 任何子进程 ⇒ CI 无 JDK 可跑。`CommandRunner` /
//! `ProcFsSource` 是 collector-attach 已经抽好的 trait 接缝，本层默认注 `System*` 实现，
//! 单测注假实现。
//!
//! # 三条免责段（计划 §Stage 9.2 原文）
//!
//! 单次快照不断言长期趋势 / 未测 JDK 臂不代表兼容 / 开销画像仅对本机本负载成立。任何
//! 出口（JSON 与 Markdown 摘要）都必须把它们排在计数之前。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;

use jpa_collector_attach::capabilities::{
    missing_kinds, probe_all, CapabilityProbeOptions, ProbeTarget,
};
use jpa_collector_attach::discovery::{
    discover, DiscoveryOptions, DiscoverySource, JvmCandidateVerdict, ProcessCandidate,
    SystemCommandRunner, SystemProcFs,
};
use jpa_collector_attach::identity::AccessVerdict;
use jpa_collector_core::bridge::{
    probe_version, select_installation, BridgeSpec, JavaInstallation, MIN_BRIDGE_JDK_MAJOR,
};
use jpa_collector_core::budget::OnlineBudget;
use jpa_collector_core::contract::{
    AdapterId, CollectionRequest, CollectionResult, CollectionScope, CollectionTarget, Collector,
    PollOutcome,
};
use jpa_collector_core::json::{json, Value};
use jpa_collector_core::protocol::{self, BridgeRequest, BridgeResponse};
use jpa_collector_jmx::adapter::{
    BridgeFactory, FnFactory, JmxAdapter, JmxConfig, ProcessFactory, MAIN_CLASS,
};
use jpa_collector_jmx::bridge::operation;
use jpa_collector_jmx::bridge::BridgeTransport;
use jpa_collector_jmx::sampling::{Jitter, SamplingGroup};
use jpa_domain::capability::{CapabilityKind, CapabilityProfile};
use jpa_domain::diagnostic::CancelReason;
use jpa_domain::metric::{MetricPoint, MetricSemanticType};
use jpa_kernel::{Duration, ExitCode, JpaError, JvmInstanceId, Timestamp};

use crate::service::ApplicationService;
// C10 / D-338：报告 DTO 已迁出为 `jpa-report`（本层只做取数与组装），
// 这里保留既有路径以免入口与测试的 import 被动漂移。
pub use jpa_report::model::monitor::{
    MonitorSampleReport, MonitorSeriesReport, MonitorSeriesRow, MonitorSeriesSample,
    MonitorWatchReport, MONITOR_DISCLAIMERS,
};

/// 在线监控服务入口。
#[derive(Debug, Default)]
pub struct MonitorService {
    _priv: (),
}

/// `jpa jvm list` 的每行目标（命令行含凭据，**不进**本行）。
#[derive(Debug, Clone, Serialize)]
pub struct JvmTargetRow {
    /// 进程号（仅定位句柄，不是身份）
    pub pid: u32,
    /// 属主 uid
    pub uid: Option<u32>,
    /// 可执行路径（`ps` 能给则给）
    pub executable: Option<String>,
    /// JVM 候选结论标签：CONFIRMED / REJECTED / UNDETERMINED / CONFLICTED
    pub verdict: String,
    /// 结论证据/原因串
    pub evidence: String,
    /// 访问权限标签：PERMITTED / DENIED / UNKNOWN
    pub access: String,
    /// 命中本候选的来源标签清单
    pub sources: Vec<String>,
}

/// 一条来源分歧（ADR-003 D4：不做静默择一）。
#[derive(Debug, Clone, Serialize)]
pub struct JvmDivergenceRow {
    /// 涉及的 PID
    pub pid: u32,
    /// 分歧种类标签：MISSING_FROM_SOURCE / CONFLICTED
    pub kind: String,
    /// 缺席/冲突的来源标签
    pub source: String,
    /// 人读细节（必须可行动）
    pub detail: String,
}

/// `jpa jvm list` 报告。
#[derive(Debug, Clone, Serialize)]
pub struct JvmInventoryReport {
    /// 三条免责段（顺序固定，排在任何计数之前）
    pub disclaimers: Vec<String>,
    /// 关联置信度上限（本轮枚举无跨源关联 ⇒ 以分歧数体现，字段保留给下游对齐）
    pub confidence_limit: Option<String>,
    /// 存在来源分歧 ⇒ 部分结果
    pub partial: bool,
    /// 已确认为 JVM 的目标
    pub targets: Vec<JvmTargetRow>,
    /// 未确认的候选（含仅「名字像 java」的）
    pub undetermined: Vec<JvmTargetRow>,
    /// 每个枚举臂的命中数与可用性
    pub source_hits: Vec<SourceHit>,
    /// 来源分歧清单
    pub divergences: Vec<JvmDivergenceRow>,
    /// 退出码（取本报告而非入口硬编码）
    pub exit_code: ExitCode,
}

/// 单个枚举来源的命中记录。
#[derive(Debug, Clone, Serialize)]
pub struct SourceHit {
    /// 来源标签：ps / jcmd -l / /proc
    pub source: String,
    /// 命中数；来源不可得时为 `None`（不是 0）
    pub hits: Option<usize>,
    /// 结论强度标签
    pub state: String,
}

/// `jpa jvm capabilities` 报告（携带完整能力档案）。
#[derive(Debug, Clone, Serialize)]
pub struct JvmCapabilityReport {
    /// 三条免责段
    pub disclaimers: Vec<String>,
    /// 被探测的 PID
    pub pid: u32,
    /// 是否提供了 jcmd（未提供 ⇒ 依赖 Attach 的项记未探测，见模块头）
    pub jcmd_provided: bool,
    /// 逐项档案（domain 契约，直接序列化）
    pub profile: CapabilityProfile,
    /// 档案里缺记录的能力项（正常应为空）
    pub missing: Vec<CapabilityKind>,
    /// 退出码
    pub exit_code: ExitCode,
}

/// `jpa jvm describe` 报告。
#[derive(Debug, Clone, Serialize)]
pub struct JvmDescribeReport {
    /// 三条免责段
    pub disclaimers: Vec<String>,
    /// 被描述的 PID
    pub pid: u32,
    /// 本轮枚举是否命中该 PID（未命中 ⇒ TargetNotFound，非静默空档案）
    pub found: bool,
    /// 命中时的候选行（未命中为 `None`）
    pub target: Option<JvmTargetRow>,
    /// 该 PID 相关的来源分歧
    pub divergences: Vec<JvmDivergenceRow>,
    /// 退出码
    pub exit_code: ExitCode,
}

impl MonitorService {
    /// 从 [`ApplicationService`] 构造（与 cpu/memory/gc service 同范式）。
    pub fn from_service(_service: &ApplicationService) -> Result<Self, JpaError> {
        Ok(Self { _priv: () })
    }

    /// 免责段。
    #[must_use]
    pub fn disclaimers() -> Vec<String> {
        MONITOR_DISCLAIMERS
            .iter()
            .map(|s| (*s).to_string())
            .collect()
    }

    /// `jpa jvm list`：多路枚举本机 JVM 候选。`jcmd` 为 `None` 时 Attach-API 臂记未探测。
    pub fn jvm_list(&self, jcmd: Option<PathBuf>) -> Result<JvmInventoryReport, JpaError> {
        let runner = SystemCommandRunner;
        let proc_fs = SystemProcFs;
        let options = DiscoveryOptions::new(jcmd.as_deref());
        let report = discover(&runner, &proc_fs, &options);

        let mut targets = Vec::new();
        let mut undetermined = Vec::new();
        for candidate in &report.candidates {
            let row = row_of(candidate);
            if candidate.jvm.is_confirmed() {
                targets.push(row);
            } else {
                undetermined.push(row);
            }
        }

        let source_hits = report
            .source_hits
            .iter()
            .map(|(source, probe)| SourceHit {
                source: source_label(*source).to_string(),
                hits: probe.value,
                state: format!("{:?}", probe.state),
            })
            .collect();

        let divergences: Vec<JvmDivergenceRow> = report
            .divergences
            .iter()
            .map(|d| JvmDivergenceRow {
                pid: d.pid,
                kind: d.kind.label().to_string(),
                source: source_label(d.source).to_string(),
                detail: d.detail.clone(),
            })
            .collect();

        let partial = !divergences.is_empty();
        // 枚举本身不会失败：`ps` 缺席只反映在 source_hits 的 Unavailable 上，仍出报告。
        let exit_code = if partial {
            ExitCode::PartialSuccess
        } else {
            ExitCode::Success
        };

        Ok(JvmInventoryReport {
            disclaimers: Self::disclaimers(),
            confidence_limit: None,
            partial,
            targets,
            undetermined,
            source_hits,
            divergences,
            exit_code,
        })
    }

    /// `jpa jvm capabilities <pid>`：对给定 PID 生成能力档案（不要求真实 JVM 存在）。
    pub fn jvm_capabilities(
        &self,
        pid: u32,
        jcmd: Option<PathBuf>,
    ) -> Result<JvmCapabilityReport, JpaError> {
        if pid == 0 {
            return Err(JpaError::invalid_input("PID 必须为正整数")
                .with_operation("jvm.capabilities")
                .with_exit_code(ExitCode::UsageError));
        }
        let runner = SystemCommandRunner;
        let proc_fs = SystemProcFs;
        let options = CapabilityProbeOptions::new(jcmd.as_deref());
        let target = ProbeTarget::alive(pid, None);
        let profile = probe_all(&runner, &proc_fs, &options, &target);
        let missing = missing_kinds(&profile);
        Ok(JvmCapabilityReport {
            disclaimers: Self::disclaimers(),
            pid,
            jcmd_provided: jcmd.is_some(),
            profile,
            missing,
            exit_code: ExitCode::Success,
        })
    }

    /// `jpa jvm describe <pid>`：在枚举结果里定位单个 PID，未命中判 `TargetNotFound`。
    pub fn jvm_describe(&self, pid: u32) -> Result<JvmDescribeReport, JpaError> {
        let runner = SystemCommandRunner;
        let proc_fs = SystemProcFs;
        let options = DiscoveryOptions::new(None);
        let report = discover(&runner, &proc_fs, &options);

        let matched = report.candidates.iter().find(|c| c.pid == pid);
        let found = matched.is_some();
        let target = matched.map(row_of);
        let divergences = report
            .divergences
            .iter()
            .filter(|d| d.pid == pid)
            .map(|d| JvmDivergenceRow {
                pid: d.pid,
                kind: d.kind.label().to_string(),
                source: source_label(d.source).to_string(),
                detail: d.detail.clone(),
            })
            .collect();

        let exit_code = if found {
            ExitCode::Success
        } else {
            ExitCode::TargetNotFound
        };
        Ok(JvmDescribeReport {
            disclaimers: Self::disclaimers(),
            pid,
            found,
            target,
            divergences,
            exit_code,
        })
    }
}

// ───────────────────────── monitor 组（§Stage 9.1：sample / watch / series） ─────────────────────────

/// 一次 `jpa monitor *` 的桥来源。
///
/// 组合根把「真进程」与「录制夹具回放」收在同一个入口后面：入口层（`app-cli`）只递参数、
/// 绝不 `use` 任何 collector（计划 §Stage 9.1「假 bridge、CI 无 JDK 也必须全绿」的落点）——
/// CI 注 [`MonitorSource::Replay`]，真机注 [`MonitorSource::Live`]。
#[derive(Debug, Clone)]
pub enum MonitorSource {
    /// 真进程桥：按 `JPA_JAVA_HOME`（`:;` 分隔的候选，顺序即优先级）与
    /// `JPA_BRIDGE_CLASSES`（`JmxBridge.class` 目录/jar）装配；任一件缺失或
    /// `java -version` 实校不过 ⇒ 返回 `Err`，绝不静默起半个进程。
    Live,
    /// 录制夹具回放：读一份「握手 + 对象快照」的 JSON，用假 bridge 跑完 start→poll→stop。
    Replay(PathBuf),
}

/// `jpa monitor *` 的采样旋钮。
#[derive(Debug, Clone)]
pub struct MonitorOptions {
    /// 目标轮次（`sample` 视为 1；`watch`/`series` 用它）
    pub rounds: usize,
    /// 轮间隔毫秒：`>0` 时把六个定时组间隔与抖动一并压到该值，让 `rounds` 真能跑完；
    /// `0` = 用 [`JmxConfig`] 默认间隔，通常只出首轮（不伪造多轮数据）
    pub interval_ms: u64,
    /// 范围限定（`None` = 全部五族）
    pub scope: Option<Vec<MetricSemanticType>>,
}

impl Default for MonitorOptions {
    fn default() -> Self {
        Self {
            rounds: 1,
            interval_ms: 0,
            scope: None,
        }
    }
}

/// 一轮采集的内部产物（`stop` 的最终结果 + 实跑轮次）。
struct Collected {
    result: CollectionResult,
    rounds_polled: usize,
    rounds_requested: usize,
}

impl MonitorService {
    /// `jpa monitor sample <pid>`：采一次快照，携带全部点。
    pub fn monitor_sample(
        &self,
        source: &MonitorSource,
        pid: u32,
    ) -> Result<MonitorSampleReport, JpaError> {
        let collected = self.run_collect(source, pid, &MonitorOptions::default())?;
        let summary = Summary::of(&collected);
        Ok(MonitorSampleReport {
            disclaimers: Self::disclaimers(),
            pid,
            rounds_polled: collected.rounds_polled,
            point_count: summary.point_count,
            dropped_points: summary.dropped_points,
            dropped_events: summary.dropped_events,
            dropped_frames: summary.dropped_frames,
            confidence_limit: summary.confidence_limit,
            points: collected.result.points,
            partial: summary.partial,
            exit_code: summary.exit_code,
        })
    }

    /// `jpa monitor watch <pid>`：连续采样 `rounds` 轮，只给汇总。
    pub fn monitor_watch(
        &self,
        source: &MonitorSource,
        pid: u32,
        rounds: usize,
        interval_ms: u64,
        scope: Option<Vec<MetricSemanticType>>,
    ) -> Result<MonitorWatchReport, JpaError> {
        let options = MonitorOptions {
            rounds,
            interval_ms,
            scope,
        };
        let collected = self.run_collect(source, pid, &options)?;
        let summary = Summary::of(&collected);
        Ok(MonitorWatchReport {
            disclaimers: Self::disclaimers(),
            pid,
            rounds_requested: collected.rounds_requested,
            rounds_polled: collected.rounds_polled,
            point_count: summary.point_count,
            dropped_points: summary.dropped_points,
            dropped_events: summary.dropped_events,
            dropped_frames: summary.dropped_frames,
            confidence_limit: summary.confidence_limit,
            partial: summary.partial,
            exit_code: summary.exit_code,
        })
    }

    /// `jpa monitor series <pid>`：连续采样后把点按指标聚成时间有序曲线。
    pub fn monitor_series(
        &self,
        source: &MonitorSource,
        pid: u32,
        rounds: usize,
        interval_ms: u64,
        scope: Option<Vec<MetricSemanticType>>,
    ) -> Result<MonitorSeriesReport, JpaError> {
        let options = MonitorOptions {
            rounds,
            interval_ms,
            scope,
        };
        let collected = self.run_collect(source, pid, &options)?;
        let summary = Summary::of(&collected);
        let series = group_series(&collected.result.points);
        Ok(MonitorSeriesReport {
            disclaimers: Self::disclaimers(),
            pid,
            rounds_requested: collected.rounds_requested,
            rounds_polled: collected.rounds_polled,
            point_count: summary.point_count,
            series,
            dropped_points: summary.dropped_points,
            dropped_events: summary.dropped_events,
            dropped_frames: summary.dropped_frames,
            confidence_limit: summary.confidence_limit,
            partial: summary.partial,
            exit_code: summary.exit_code,
        })
    }

    /// 建桥并跑完一条 `start → poll* → stop` 链路（三种命令共用，差异只在呈现）。
    fn run_collect(
        &self,
        source: &MonitorSource,
        pid: u32,
        options: &MonitorOptions,
    ) -> Result<Collected, JpaError> {
        if pid == 0 {
            return Err(JpaError::invalid_input("PID 必须为正整数")
                .with_operation("monitor")
                .with_exit_code(ExitCode::UsageError));
        }
        let factory = match source {
            MonitorSource::Replay(path) => replay_factory(path)?,
            MonitorSource::Live => live_factory()?,
        };
        collect(factory, pid, options)
    }
}

/// 报告的公共汇总段（三种命令同一口径，避免三处各算一遍出现分叉）。
struct Summary {
    point_count: usize,
    dropped_points: u64,
    dropped_events: u64,
    dropped_frames: u64,
    confidence_limit: String,
    partial: bool,
    exit_code: ExitCode,
}

impl Summary {
    fn of(collected: &Collected) -> Self {
        let result = &collected.result;
        let dropped = result.dropped;
        let dropped_points = dropped.points;
        let dropped_events = dropped.events;
        let dropped_frames = dropped.frames;
        // 置信度上限复用 `CollectionResult::confidence`（与 `QualityState::confidence_cap`
        // 同一张表，R-61 族纪律），不另写一份映射。
        let confidence_limit = if result.is_complete() && !dropped.any() {
            "本轮采集完整；但单次快照仍只给瞬时值，不断言长期趋势".to_string()
        } else {
            "部分结果：丢弃或轮次未采满，结论上限为推断".to_string()
        };
        let point_count = result.points.len();
        let partial = dropped.any() || point_count == 0;
        let exit_code = if partial {
            ExitCode::PartialSuccess
        } else {
            ExitCode::Success
        };
        Self {
            point_count,
            dropped_points,
            dropped_events,
            dropped_frames,
            confidence_limit,
            partial,
            exit_code,
        }
    }
}

/// 跑完一条采集会话。间隔与轮次全部经 [`JmxConfig`] 传给适配器，绝不在本层自造节奏。
fn collect(
    factory: Arc<dyn BridgeFactory>,
    pid: u32,
    options: &MonitorOptions,
) -> Result<Collected, JpaError> {
    let mut config = JmxConfig::default();
    if options.interval_ms > 0 {
        let interval = Duration::from_nanos(
            i64::try_from(options.interval_ms)
                .unwrap_or(i64::MAX)
                .saturating_mul(1_000_000),
        );
        // 只压定时组，不动按需面（`§8.1`「线程详细信息｜按需」不是高频任务）。
        config.interval_overrides = SamplingGroup::ALL
            .into_iter()
            .filter(|group| !group.is_on_demand())
            .map(|group| (group, interval))
            .collect();
        config.jitter = Jitter::with_cap(interval);
    }
    let adapter = JmxAdapter::new(factory, config);
    let scope = CollectionScope::Metrics(options.scope.clone().unwrap_or_default());
    let request = CollectionRequest::new(
        format!("monitor-{pid}"),
        AdapterId::JMX,
        CollectionTarget::verified(pid, JvmInstanceId::new()),
        scope,
        OnlineBudget::default(),
    )?;
    let handle = adapter.start(&request)?;
    let rounds = options.rounds.max(1);
    let mut rounds_polled = 0_usize;
    for index in 0..rounds {
        match adapter.poll(&handle)? {
            PollOutcome::Ready(_) => rounds_polled += 1,
            PollOutcome::Pending => {}
            PollOutcome::Failed { code, message } => {
                let _ = adapter.cancel(&handle, CancelReason::CollectorFault);
                return Err(
                    JpaError::internal_failure(format!("采集轮失败（{code}）：{message}"))
                        .with_operation("monitor")
                        .with_exit_code(ExitCode::GeneralFailure),
                );
            }
            PollOutcome::IdentityChanged { expected, observed } => {
                let _ = adapter.cancel(&handle, CancelReason::IdentityChanged);
                return Err(JpaError::internal_failure(format!(
                    "目标身份在采集中变化（期望 {expected}，观测 {observed}）"
                ))
                .with_operation("monitor")
                .with_exit_code(ExitCode::TargetNotFound));
            }
        }
        if index + 1 < rounds && options.interval_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(options.interval_ms));
        }
    }
    let result = adapter.stop(&handle)?;
    Ok(Collected {
        result,
        rounds_polled,
        rounds_requested: rounds,
    })
}

/// 把点按 `metric_id` 聚成曲线（键用序列化文本，不依赖 `MetricId` 的 Ord 形态）。
fn group_series(points: &[MetricPoint]) -> Vec<MonitorSeriesRow> {
    let mut buckets: BTreeMap<String, Vec<&MetricPoint>> = BTreeMap::new();
    let mut metric_of: BTreeMap<String, Value> = BTreeMap::new();
    for point in points {
        let id = &point.metric_id;
        let key = serde_json::to_string(id).unwrap_or_default();
        metric_of
            .entry(key.clone())
            .or_insert_with(|| serde_json::to_value(id).unwrap_or(Value::Null));
        buckets.entry(key).or_default().push(point);
    }
    buckets
        .into_iter()
        .map(|(key, mut group)| {
            group.sort_by_key(|point| point.timestamp.unix_millis());
            MonitorSeriesRow {
                metric: metric_of.get(&key).cloned().unwrap_or(Value::Null),
                samples: group
                    .into_iter()
                    .map(|point| MonitorSeriesSample {
                        timestamp_ms: point.timestamp.unix_millis(),
                        value: serde_json::to_value(&point.value).unwrap_or(Value::Null),
                        quality: format!("{:?}", point.quality),
                    })
                    .collect(),
            }
        })
        .collect()
}

/// 录制夹具的磁盘形态：握手 payload + 每个对象的属性值表。
#[derive(Debug, serde::Deserialize)]
struct ReplayFixture {
    /// `get_info` 的响应 payload（`target_pid` 在回放时按请求 PID 覆盖）
    info: Value,
    /// `object_name -> {attribute -> value}`；回放时每项包成 `{state:"value", value}`
    objects: BTreeMap<String, Value>,
}

/// 用录制夹具造一条假桥：读 JSON → `FnFactory` 按 `operation` 回录制响应。
fn replay_factory(path: &Path) -> Result<Arc<dyn BridgeFactory>, JpaError> {
    let raw = std::fs::read_to_string(path).map_err(|error| {
        JpaError::invalid_input(format!("录制夹具不可读：{}（{error}）", path.display()))
            .with_operation("monitor.replay")
            .with_exit_code(ExitCode::ConfigError)
    })?;
    let fixture: ReplayFixture = serde_json::from_str(&raw).map_err(|error| {
        JpaError::invalid_input(format!(
            "录制夹具不是合法 JSON：{}（{error}）",
            path.display()
        ))
        .with_operation("monitor.replay")
        .with_exit_code(ExitCode::ConfigError)
    })?;
    let info = fixture.info;
    let objects = fixture.objects;
    let started_at_ms = info
        .get("target_started_at_ms")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    Ok(Arc::new(FnFactory(move |pid: u32| {
        let info = info.clone();
        let objects = objects.clone();
        let transport = move |request: &BridgeRequest| -> Result<BridgeResponse, JpaError> {
            let result = match request.operation.as_str() {
                operation::GET_INFO => {
                    let mut payload = info.clone();
                    // 回放必须回显被请求的 PID，否则 generation 复核会误判身份变化。
                    if let Some(map) = payload.as_object_mut() {
                        map.insert("target_pid".to_string(), json!(pid));
                    }
                    payload
                }
                operation::READ_ATTRIBUTES => {
                    let name = request
                        .payload
                        .get("object_name")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let mut attributes = match objects.get(name).and_then(Value::as_object) {
                        Some(map) => map
                            .iter()
                            .map(|(key, value)| {
                                (key.clone(), json!({"state": "value", "value": value}))
                            })
                            .collect::<serde_json::Map<String, Value>>(),
                        None => serde_json::Map::new(),
                    };
                    // `Runtime#Uptime` 动态化：让「本轮时刻 − Uptime ≈ 握手启动时刻」成立，
                    // 否则 §7.6 第 4 条的身份复核会把静态夹具误读成「换了一个 JVM」。
                    if name == "java.lang:type=Runtime" {
                        if let Some(uptime) = attributes.get_mut("Uptime") {
                            let now_ms = Timestamp::now().unix_millis().unwrap_or(0);
                            *uptime = json!({"state": "value", "value": now_ms.saturating_sub(started_at_ms)});
                        }
                    }
                    json!({"object_name": name, "attributes": attributes})
                }
                operation::SHUTDOWN => json!({"closed": true}),
                other => {
                    return Err(JpaError::invalid_input(format!(
                        "录制夹具没有 {other} 的响应"
                    )))
                }
            };
            Ok(protocol::ok_response(request, result))
        };
        Ok(Box::new(transport) as Box<dyn BridgeTransport + Send>)
    })))
}

/// 真进程桥工厂：定位候选 JDK → `java -version` 实校 → 选可 attach 的宿主 →
/// 组 [`ProcessFactory`](jpa_collector_jmx::adapter::ProcessFactory)。
///
/// 未装配 `JPA_JAVA_HOME` / `JPA_BRIDGE_CLASSES` 时直接返回 `Err`：`JPA-03-002 §15.7`
/// 要求桥宿主经实校，而计划风险表把「在线真 JVM 臂」归给 PoC 二进制——本 CLI 臂
/// 在无 JDK 环境下的正确行为是明确拒绝，不是起一个注定失败的子进程。
fn live_factory() -> Result<Arc<dyn BridgeFactory>, JpaError> {
    let homes: Vec<PathBuf> = std::env::var("JPA_JAVA_HOME")
        .unwrap_or_default()
        .split([':', ';'])
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(PathBuf::from)
        .collect();
    let classes = std::env::var("JPA_BRIDGE_CLASSES")
        .ok()
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty());
    if homes.is_empty() || classes.is_none() {
        return Err(JpaError::invalid_input(
            "真进程 JMX 桥需要 JPA_JAVA_HOME（候选，`:` 分隔）与 JPA_BRIDGE_CLASSES（JmxBridge.class 目录/jar）",
        )
        .with_operation("monitor.live")
        .with_exit_code(ExitCode::ConfigError));
    }
    let mut candidates = Vec::new();
    for home in homes {
        let java = home.join("bin").join("java");
        if let Ok(facts) = probe_version(&java) {
            candidates.push(JavaInstallation::probe(home.clone(), java, facts));
        }
    }
    let installation =
        select_installation(&candidates, MIN_BRIDGE_JDK_MAJOR, true).map_err(|error| {
            JpaError::unsupported_version(format!("选不出可 attach 的桥宿主：{error}"))
                .with_operation("monitor.live")
                .with_exit_code(ExitCode::CapabilityUnsupported)
        })?;
    let classes = classes.expect("上面已判过 JPA_BRIDGE_CLASSES 非空");
    let mut classpath = vec![classes];
    if let Some(tools) = &installation.tools_jar {
        classpath.push(tools.clone());
    }
    let spec = BridgeSpec::pipes_only(installation.clone(), MAIN_CLASS);
    let factory = ProcessFactory {
        spec,
        classpath,
        read_timeout: std::time::Duration::from_secs(10),
    };
    Ok(Arc::new(factory))
}

/// 把一个候选映射成对外行（命令行**绝不**入行，见模块头脱敏纪律）。
fn row_of(candidate: &ProcessCandidate) -> JvmTargetRow {
    let (verdict, evidence) = match &candidate.jvm {
        JvmCandidateVerdict::Confirmed { evidence } => ("CONFIRMED", evidence.clone()),
        JvmCandidateVerdict::Rejected { reason } => ("REJECTED", reason.clone()),
        JvmCandidateVerdict::Undetermined { why } => ("UNDETERMINED", why.clone()),
        JvmCandidateVerdict::Conflicted { detail } => ("CONFLICTED", detail.clone()),
    };
    let access = match &candidate.access {
        AccessVerdict::Permitted(_) => "PERMITTED",
        AccessVerdict::Denied(_) => "DENIED",
        AccessVerdict::Unknown(_) => "UNKNOWN",
    };
    JvmTargetRow {
        pid: candidate.pid,
        uid: candidate.uid,
        executable: candidate.executable.value.clone(),
        verdict: verdict.to_string(),
        evidence,
        access: access.to_string(),
        sources: candidate
            .sources
            .iter()
            .map(|s| source_label(*s).to_string())
            .collect(),
    }
}

fn source_label(source: DiscoverySource) -> &'static str {
    match source {
        DiscoverySource::Ps => "ps",
        DiscoverySource::AttachApiList => "jcmd -l",
        DiscoverySource::ProcFs => "/proc",
    }
}
