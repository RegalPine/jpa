//! GC 分析用例（WP-P5-010/011 出口，P5 计划 §Stage 7.1）。
//!
//! 与 [`crate::memory_service`] 同层同范式：判定全在这里，`app-cli` / `app-desktop`
//! 只做输入输出适配（DoD1）。
//!
//! # 与 cpu_service / memory_service 的两处结构性差别
//!
//! 1. **入口接受 `Vec<GcEvent>`**：`entity_store/gc_log.rs` 已把 `GC_EVENT/GC_PAUSE/GC_PHASE`
//!    落到 `JvmEvent` 表，但 `domain::gc::GcEvent` 是 Stage 2 新增结构，读回投影需要一个
//!    `unified_event → GcEvent` 的适配器；本轮该适配器只在 `analysis-gc/tests/` 内部实现，
//!    产品侧接受 caller 已经备好的 `Vec<GcEvent>`（Desktop 从 query 层取，CLI 从
//!    `--file <path>` 现读现算）。此偏离 P5 计划 §Stage 7.1 字面之处登记为 **D-88**。
//! 2. **不做因果断言**：`CrossDomainCorrelation::DISCLAIMER` 常量必须原样进入
//!    `GcAnalysisReport.caveats`；任何跨域指标（同时窗 CPU / 延迟）只披露共现次数，
//!    不推断因果（P5 计划 Stage 6.2 硬纪律）。
//!
//! # 三条硬纪律（P5 计划 Stage 6.1~6.3）
//!
//! - **按 CollectorFamily 分臂**：Serial/Parallel/G1/ZGC 的词汇差异（JPA-08-002 ZGC 踩坑）
//!   要求分臂出数、不合并；`classify_collector` 识别不到落 `Unknown`，绝不默认 `Serial`。
//! - **分母与统计窗口显式声明**：`MetricBundle.window_start_ms / window_end_ms` 与
//!   `CollectorArm.event_count` 都进报告，任一 `None` 的指标都写 "N/A" 而不是 0。
//! - **差分入口第一参数强制 `ComparabilityVerdict`**：`diff_metrics` / `diff_efficiency`
//!   不接受 verdict 就编译不过（`analysis-gc::diff` 的 DiffOutcome 两态范式）。
//!
//! # 报告字段是 summary 而不是 MetricBundle / EfficiencyBundle 原结构
//!
//! 两个 Bundle 都不派生 `Serialize`——算法层字段名与产品契约的稳定性要求（JPA-06-002 §23）
//! 不一致。本层做映射，将来算法层改字段名不会破坏 CLI JSON 输出。

use std::fs;
use std::path::Path;

use jpa_analysis_gc::efficiency::{self, EfficiencyBundle};
use jpa_analysis_gc::metric::{self, MetricBundle};
use jpa_data_access::{normalize_gc_log, GcLogContext, NormalizedGc};
use jpa_data_format::{
    GcLogParser, ParseIssue, ParseMetadata, ParseOptions, ParseSink, ParsedBatch, Parser,
    ParserInput, SinkError,
};
use jpa_domain::event::{AttributeValue, EventPayload, UnifiedEvent};
use jpa_domain::gc::{CollectorFamily, GcCause, GcCauseInfo, GcEvent, GcEventType, HeapState};
use jpa_domain::profile::ComparabilityVerdict;
use jpa_kernel::{DataSize, DataSourceId, Duration, ExitCode, JpaError, WorkspaceId};
// C10 / D-338：报告 DTO 已迁出为 `jpa-report`（本层只做取数与组装），
// 这里保留既有路径以免入口与测试的 import 被动漂移。
pub use jpa_report::model::gc::{CollectorArmSummary, GcAnalysisReport};

/// GC 分析入口旋钮。
#[derive(Debug, Clone, Default)]
pub struct GcAnalyzeOptions {
    /// 事件过滤窗口起点（epoch 毫秒，`None` = 不限）
    pub window_start_ms: Option<i64>,
    /// 事件过滤窗口终点
    pub window_end_ms: Option<i64>,
    /// 只看某个 Collector 家族（`None` = 全量分臂）
    pub collector_filter: Option<String>,
}

/// GC 服务。
#[derive(Debug, Clone, Default)]
pub struct GcService {
    _priv: (),
}

impl GcService {
    /// 从 [`crate::service::ApplicationService`] 构造（与 cpu/memory service 同范式）。
    pub fn from_service(_service: &crate::service::ApplicationService) -> Result<Self, JpaError> {
        Ok(Self { _priv: () })
    }

    /// 从 GC Log 文件现读现算（D-88 的 CLI 通道：Desktop 走 query 层，CLI 走本方法）。
    ///
    /// 解析走 `jpa_data_format` 门面（架构守护不允许直连 `jpa-parser-gc-log`），
    /// 规范化走 `jpa_data_access::normalize_gc_log`——与落库同一路径，本层不重写
    /// 第二份归一化表（两份表会漂移）。
    pub fn analyze_gc_log_file(
        &self,
        path: &Path,
        options: &GcAnalyzeOptions,
    ) -> Result<GcAnalysisReport, JpaError> {
        let operation = "gc.analyze_file";
        let bytes = fs::read(path).map_err(|error| {
            JpaError::invalid_input(format!("无法读取 {}: {error}", path.display()))
                .with_operation(operation.to_string())
        })?;
        let ctx = GcLogContext::for_asset(
            WorkspaceId::new(),
            DataSourceId::new(),
            path.display().to_string(),
        );
        // 流式投影：每批记录一到就规范化并压成 `GcEvent`，随即释放。
        // 原先是「整份 `ParsedRecord` 进 `MemorySink` → 整份 `UnifiedEvent` 进 Vec →
        // 再投影」三份同时在堆上：4.1 MiB 的 GC 日志实测峰值 RSS 1.0 GiB（每条
        // `UnifiedEvent` 内联 3.6 KiB），16 MiB 则 4.8 GiB。
        let mut sink = GcProjectionSink::new(ctx);
        GcLogParser::new()
            .parse(
                ParserInput::memory(bytes),
                ParseOptions::default(),
                &mut sink,
            )
            .map_err(|error| {
                JpaError::corrupted_data(format!("{error}")).with_operation(operation.to_string())
            })?;
        let (events, cycle_keys) = sink.into_events();
        let events = dedup_cycle_records(events, &cycle_keys);
        self.analyze(&events, options)
    }

    /// 端到端分析。空集是合法答复（返回 `Ok`，`exit_code = DataIncomplete`，caveats 说明「无 GC 事件」）。
    pub fn analyze(
        &self,
        events: &[GcEvent],
        options: &GcAnalyzeOptions,
    ) -> Result<GcAnalysisReport, JpaError> {
        let filtered: Vec<&GcEvent> = events
            .iter()
            .filter(|e| within_window(e, options.window_start_ms, options.window_end_ms))
            .collect();
        let metric_bundle: MetricBundle = metric::compute(filtered.iter().copied());
        let eff_bundle: EfficiencyBundle = efficiency::compute(filtered.iter().copied());
        let arms = merge_arms(&metric_bundle, &eff_bundle);
        let mut caveats = vec![
            format!("事件样本 = {}（过滤前 {}）", filtered.len(), events.len()),
            format!(
                "统计窗口 = [{:?}, {:?}]（分母由 window_end - window_start 定义，跨窗口不可直接比较）",
                options.window_start_ms, options.window_end_ms,
            ),
            efficiency::CrossDomainCorrelation::DISCLAIMER.to_string(),
            "跨收集器指标按 CollectorFamily 分臂出数，不合并（Serial/Parallel/G1/ZGC 词汇差异，见 JPA-08-002）".to_string(),
        ];
        let has_unknown = arms
            .iter()
            .any(|a| a.family == format!("{:?}", CollectorFamily::Unknown));
        // 有事件但一个时间戳都没有 = 分臂指标全空（传统格式缺双时间轴锚点时的
        // 形态）。不披露就会把「算不出」当成「没有 GC」。
        let no_timestamps =
            !filtered.is_empty() && !filtered.iter().any(|e| e.timestamp.unix_millis().is_some());
        if has_unknown {
            caveats.push(
                "存在 CollectorFamily::Unknown 分臂——原始日志的 collector 字段未能归族，数字仅在该臂内自洽"
                    .to_string(),
            );
        }
        if no_timestamps {
            caveats.push(
                "全部事件都没有可用时间戳（传统格式缺双时间轴锚点），分臂指标为空——这是「算不出」而不是「没有 GC」"
                    .to_string(),
            );
        }
        let exit_code = if filtered.is_empty() {
            ExitCode::DataIncomplete
        } else if has_unknown
            || no_timestamps
            || options.window_start_ms.is_none()
            || options.window_end_ms.is_none()
        {
            ExitCode::PartialSuccess
        } else {
            ExitCode::Success
        };
        Ok(GcAnalysisReport {
            input_events: events.len() as u64,
            analyzed_events: filtered.len() as u64,
            window_start_ms: options.window_start_ms,
            window_end_ms: options.window_end_ms,
            observed_start_ms: metric_bundle.window_start_ms,
            observed_end_ms: metric_bundle.window_end_ms,
            arms,
            caveats,
            exit_code,
        })
    }

    /// 差分两份 [`MetricBundle`]。第一参数强制 verdict（P5 计划 §6.3 类型不可绕过）。
    #[must_use]
    pub fn diff_metrics(
        &self,
        verdict: ComparabilityVerdict,
        before: &MetricBundle,
        after: &MetricBundle,
    ) -> jpa_analysis_gc::diff::DiffOutcome<f64> {
        jpa_analysis_gc::diff::diff_metrics(verdict, before, after)
    }

    /// 差分两份 [`EfficiencyBundle`]。
    #[must_use]
    pub fn diff_efficiency(
        &self,
        verdict: ComparabilityVerdict,
        before: &EfficiencyBundle,
        after: &EfficiencyBundle,
    ) -> jpa_analysis_gc::diff::DiffOutcome<f64> {
        jpa_analysis_gc::diff::diff_efficiency(verdict, before, after)
    }
}

/// 整份日志里 `collector` 标签的汇总（等价于原先对全体 `UnifiedEvent` 的
/// `sole_collector_label`：恰一种标签 ⇒ `Sole`，出现第二种 ⇒ `Mixed`）。
enum CollectorLabels {
    None,
    Sole(String),
    Mixed,
}
/// 边解析边规范化、边投影的 Sink：只保留 `GcEvent`，不留 `ParsedRecord` 与 `UnifiedEvent`。
///
/// 产出与「先全量规范化再 [`unified_to_gc_event`]」逐条一致（顺序、去重键、回落规则都不变）。
/// 回落只作用于 `pause_source == PHASE` 且无 `collector` 的记录：它归哪个收集器取决于
/// **整份日志**是否只有一个收集器标签，读完才能定。这类记录在 `events` 里先占一个 `None`
/// 位，原事件暂存进 `deferred`，收尾时补投影并回填。
struct GcProjectionSink {
    ctx: GcLogContext,
    /// 与解析顺序一一对应；`None` = 待回填（或回填后判定不是 GC 指标输入）。
    events: Vec<Option<GcEvent>>,
    /// 与 `events` 等长的周期去重键（`gc_id`）。
    keys: Vec<Option<String>>,
    deferred: Vec<(usize, Box<UnifiedEvent>)>,
    labels: CollectorLabels,
    finished: bool,
}
impl GcProjectionSink {
    fn new(ctx: GcLogContext) -> Self {
        Self {
            ctx,
            events: Vec::new(),
            keys: Vec::new(),
            deferred: Vec::new(),
            labels: CollectorLabels::None,
            finished: false,
        }
    }
    fn observe_label(&mut self, event: &UnifiedEvent) {
        let Some(label) = attr_text(&event.payload, "collector") else {
            return;
        };
        self.labels = match std::mem::replace(&mut self.labels, CollectorLabels::Mixed) {
            CollectorLabels::None => CollectorLabels::Sole(label),
            CollectorLabels::Sole(existing) if existing == label => CollectorLabels::Sole(existing),
            _ => CollectorLabels::Mixed,
        };
    }
    /// 收尾：补完暂存记录的投影，原地压实后按原顺序交出事件与去重键。
    ///
    /// 全程不另开第二份 `Vec<GcEvent>`：单条 `GcEvent` 内联约 2 KiB，十万级事件上
    /// 「再复制一遍」就是数百 MiB 的瞬时峰值。
    fn into_events(self) -> (Vec<GcEvent>, Vec<Option<String>>) {
        let Self {
            mut events,
            mut keys,
            deferred,
            labels,
            ..
        } = self;
        let fallback = match &labels {
            CollectorLabels::Sole(label) => Some(label.as_str()),
            CollectorLabels::None | CollectorLabels::Mixed => None,
        };
        for (index, unified) in deferred {
            if let Some(gc) = unified_to_gc_event(&unified, fallback) {
                keys[index] = attr_text(&unified.payload, "gc_id");
                events[index] = Some(gc);
            }
        }
        // 原地压实：把 `Some` 依次换到前面，再截断。
        let mut write = 0usize;
        for read in 0..events.len() {
            if events[read].is_some() {
                events.swap(write, read);
                keys.swap(write, read);
                write += 1;
            }
        }
        events.truncate(write);
        keys.truncate(write);
        // 刻意写 `filter_map`：标准库对它有「原地收集」特化（复用同一块分配），`flatten` 没有保证。
        #[allow(clippy::filter_map_identity)]
        let events = events.into_iter().filter_map(|event| event).collect();
        (events, keys)
    }
}
impl ParseSink for GcProjectionSink {
    fn write_batch(&mut self, batch: ParsedBatch) -> Result<(), SinkError> {
        if self.finished {
            return Err(SinkError::Closed);
        }
        for record in &batch.records {
            let Some(NormalizedGc::Event(event)) = normalize_gc_log(record, &self.ctx) else {
                continue;
            };
            self.observe_label(&event);
            let needs_fallback = attr_text(&event.payload, "collector").is_none()
                && attr_text(&event.payload, "pause_source").as_deref() == Some("PHASE");
            if needs_fallback {
                self.deferred.push((self.events.len(), Box::new(event)));
                self.events.push(None);
                self.keys.push(None);
            } else if let Some(gc) = unified_to_gc_event(&event, None) {
                self.keys.push(attr_text(&event.payload, "gc_id"));
                self.events.push(Some(gc));
            }
        }
        Ok(())
    }
    fn write_metadata(&mut self, _metadata: ParseMetadata) -> Result<(), SinkError> {
        Ok(())
    }
    fn write_issue(&mut self, _issue: ParseIssue) -> Result<(), SinkError> {
        Ok(())
    }
    fn finish(&mut self) -> Result<(), SinkError> {
        self.finished = true;
        Ok(())
    }
}
/// UnifiedEvent → GcEvent 最小投影（D-88 的 CLI 通道适配器，公开形态）。
///
/// 只填 metric / efficiency 消费的字段：五必填 + collector + duration +
/// heap_state + cause；cycle/pause/phase 身份链留 `None`（数据集读回通道落地时再补，
/// 见 P5 计划 §Stage 7.1 D-88 的下一轮工作）。`gc_kind` 不是 CYCLE/PAUSE/PHASE/
/// CONCURRENT_PHASE 的记录（SAFEPOINT / METADATA / 堆快照）返回 `None`，不进指标。
///
/// # STW 单位的选取（`pause_source` → `GcEventType`，POC-16 正式臂对齐）
///
/// 解析层一轮 GC 会同时交 `GC_EVENT`(CYCLE) 与 `GC_PAUSE`(pause_source=CYCLE) 两条
/// **时长完全相同**的记录（`parser-gc-log/src/normalizer.rs` 的周期收尾分支），明细
/// 日志还额外交若干 `GC_PAUSE`(pause_source=PHASE)——它们是同一次停死的**分量**。
/// 全部当停顿计数就会把 4 次 GC 报成 8 次 / 95ms（冻结夹具 `case-gc` 实测）。
/// 因此本投影把「独立停顿单位」这一判定做实：
///
/// - 串行/吞吐/G1 系（Serial/Parallel/CMS/G1/Epsilon/Other/Unknown）：**周期级** `GC_PAUSE`
///   保留为 `Pause`；**阶段级** `GC_PAUSE` 降为 `Phase`（它是周期停顿的组成，不是第 2 次停顿）。
/// - 并发系（ZGC/Shenandoah）：日志给的周期级时长是**并发周期墙钟跨度**而非停死，周期级
///   记录降为 `Cycle`；真正的 STW 只在阶段级（`Pause Mark Start/End/Relocate Start`），
///   阶段级保留为 `Pause`。
///
/// 判据来自 POC-11 的冻结实测对照（`poc/reports/data/POC-11-analysis.json`：g1-churn
/// 1302 次 456.352ms、zgc-churn 10.157ms），`.scratch` 探针在 10 份真实日志上逐文件核对过。
/// 口径的单一出处仍是 `analysis-gc::efficiency`（本层只决定每条记录的身份）。
fn unified_to_gc_event(event: &UnifiedEvent, fallback_collector: Option<&str>) -> Option<GcEvent> {
    let kind = attr_text(&event.payload, "gc_kind")?;
    let pause_source = attr_text(&event.payload, "pause_source");
    let collector = attr_text(&event.payload, "collector").or_else(|| {
        // 只对**阶段级停顿记录**做日志级回落：这类记录在 `-Xlog:gc` 里天然不带
        // `collector`（ZGC 的 `Pause Mark Start`），而它们必须归到自己所属的那个
        // 收集器——否则会被 `merge_arms`（只遍历 metric 臂）整臂丢掉，STW 恒 0。
        // 其它缺 collector 的记录仍落 `Unknown`：“识别不了”的披露不得被回落吞掉
        // （P5 的分臂纪律，“绝不默认 Serial”）。
        (pause_source.as_deref() == Some("PHASE"))
            .then(|| fallback_collector.map(str::to_string))
            .flatten()
    });
    let mut event_type = match kind.as_str() {
        "CYCLE" => GcEventType::Cycle,
        "PAUSE" => GcEventType::Pause,
        "PHASE" => GcEventType::Phase,
        "CONCURRENT_PHASE" => GcEventType::ConcurrentPhase,
        // SAFEPOINT / METADATA / 堆快照不是 GC 指标的输入（efficiency 只算停顿；
        // metric 的分母由 caller 决定，本层不送非 GC 记录进去）。
        _ => return None,
    };
    if event_type == GcEventType::Pause {
        let concurrent = is_concurrent_family(metric::classify_collector(collector.as_deref()));
        event_type = match pause_source.as_deref() {
            // 周期级：串行系算一次停顿；并发系是并发跨度 → 交回 Cycle 身份。
            Some("CYCLE") if concurrent => GcEventType::Cycle,
            Some("CYCLE") => GcEventType::Pause,
            // 阶段级：串行系是分量 → Phase；并发系才是真停顿。
            Some("PHASE") if concurrent => GcEventType::Pause,
            Some("PHASE") => GcEventType::Phase,
            // 没有 pause_source 的停顿记录（JFR / 数据集读回通道）照原样当一次停顿，
            // 不猜它是哪一级（猜错就会重复计数）。
            _ => GcEventType::Pause,
        };
    }
    let jvm = event.jvm_instance_id.unwrap_or_default();
    let mut out = GcEvent::new(
        event.event_id,
        jvm,
        event.source.source_id,
        event_type,
        event.timestamp.event_time.clone(),
    );
    out.collector = collector;
    out.event_name = event.event_name.clone();
    out.duration = attr_i64(&event.payload, "duration_ns").and_then(|nanos| {
        if nanos >= 0 {
            Some(Duration::from_nanos(nanos))
        } else {
            None
        }
    });
    let mut heap = HeapState::empty();
    if let Some(bytes) = attr_u64(&event.payload, "heap_before_bytes") {
        heap.heap_used_before = Some(DataSize::from_bytes(bytes));
    }
    if let Some(bytes) = attr_u64(&event.payload, "heap_after_bytes") {
        heap.heap_used_after = Some(DataSize::from_bytes(bytes));
    }
    if let Some(bytes) = attr_u64(&event.payload, "heap_capacity_bytes") {
        heap.heap_max = Some(DataSize::from_bytes(bytes));
    }
    if heap.heap_used_before.is_some() || heap.heap_used_after.is_some() {
        out.heap_state = Some(heap);
    }
    if let Some(raw) = attr_text(&event.payload, "cause") {
        let mut info = GcCauseInfo::new(classify_cause(&raw));
        info.raw_cause = Some(raw);
        out.cause = Some(info);
    }
    Some(out)
}

/// 并发收集器家族：其 GC 周期的自报时长是**并发跨度**，不是应用停死时长。
fn is_concurrent_family(family: CollectorFamily) -> bool {
    matches!(family, CollectorFamily::Zgc | CollectorFamily::Shenandoah)
}

/// 同一 `gc_id` 的多条周期记录合回一条（保留信息最全的那条）。
///
/// ZGC 的 `gc,start` 与 `gc` 两行都会出一条 `GC_EVENT`(CYCLE)，不合并就会把
/// 430 轮周期报成 846 轮（GC 频率、停顿均值全部跟着胖）。`gc_id` 缺失的
/// 记录（jdk8 传统格式）不参与合并——没身份就不得按“相似”丢弃。
fn dedup_cycle_records(events: Vec<GcEvent>, keys: &[Option<String>]) -> Vec<GcEvent> {
    /// 保留优先级：有堆观测 > 有实测时长 > 后到。
    fn score(event: &GcEvent) -> u8 {
        let mut s = 0u8;
        if event.heap_state.is_some() {
            s += 2;
        }
        if event.duration.is_some() {
            s += 1;
        }
        s
    }
    let mut keep = vec![true; events.len()];
    let mut best: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for (index, (event, key)) in events.iter().zip(keys).enumerate() {
        if event.event_type != GcEventType::Cycle {
            continue;
        }
        let Some(id) = key.as_deref() else { continue };
        match best.get(id) {
            None => {
                best.insert(id, index);
            }
            Some(previous) => {
                let (drop, hold) = if score(&events[*previous]) <= score(event) {
                    (*previous, index)
                } else {
                    (index, *previous)
                };
                keep[drop] = false;
                best.insert(id, hold);
            }
        }
    }
    // 原地 `retain`：`into_iter().zip(..).collect()` 会再分配一整份 `Vec<GcEvent>`。
    let mut flags = keep.into_iter();
    let mut events = events;
    events.retain(|_| flags.next().unwrap_or(true));
    events
}

/// GC Log 的 cause 原文 → 标准化 GcCause（保守匹配，认不出落 `UnknownCause`；
/// 与 `classify_collector` 同范式：绝不默认某一具体原因）。
fn classify_cause(raw: &str) -> GcCause {
    let up = raw.to_ascii_uppercase();
    if up.contains("ALLOCATION FAILURE") {
        GcCause::AllocationFailure
    } else if up.contains("HUMONGOUS") {
        GcCause::HumongousAllocation
    } else if up.contains("SYSTEM.GC") || up.contains("SYSTEM GC") {
        GcCause::ExplicitGcRequest
    } else if up.contains("HEAP OCCUPANCY")
        || up.contains("G1 EVACUATION")
        || up.contains("EVACUATION")
    {
        GcCause::HeapOccupancyThreshold
    } else if up.contains("METASPACE") || up.contains("METADATA") {
        GcCause::MetadataThreshold
    } else if up.contains("PERIODIC") {
        GcCause::PeriodicGc
    } else if up.contains("CONCURRENT CYCLE") || up.contains("CONCURRENTLY") {
        GcCause::ConcurrentCycleTrigger
    } else if up.contains("ERGONOMIC") || up.contains("JVM") {
        GcCause::InternalPolicy
    } else {
        GcCause::UnknownCause
    }
}

fn attr_text(payload: &EventPayload, key: &str) -> Option<String> {
    match payload.get(key)? {
        AttributeValue::Text(value) => Some(value.clone()),
        _ => None,
    }
}

fn attr_i64(payload: &EventPayload, key: &str) -> Option<i64> {
    match payload.get(key)? {
        AttributeValue::Integer { value, .. } => Some(*value),
        AttributeValue::Float { value, .. } => Some(*value as i64),
        // 归一化层把时长类字段存成 `Duration { nanos, unit }`（见
        // `entity_store/gc_log.rs` 的 `duration_ns`），只认 `Integer` 会让
        // `GcEvent.duration` 恒为 `None` → STW 在真实日志上恒报 0ms。
        AttributeValue::Duration { nanos, .. } => Some(*nanos),
        _ => None,
    }
}

fn attr_u64(payload: &EventPayload, key: &str) -> Option<u64> {
    match payload.get(key)? {
        AttributeValue::Integer { value, .. } => u64::try_from(*value).ok(),
        AttributeValue::Float { value, .. } if *value >= 0.0 => Some(*value as u64),
        _ => None,
    }
}

/// 合并两个 bundle 的同 family 臂；一个 family 只输出一行。
fn merge_arms(metric: &MetricBundle, eff: &EfficiencyBundle) -> Vec<CollectorArmSummary> {
    let mut out: Vec<CollectorArmSummary> = Vec::new();
    for arm_m in &metric.arms {
        let arm_e = eff.arms.iter().find(|a| a.family == arm_m.family);
        out.push(CollectorArmSummary {
            family: format!("{:?}", arm_m.family),
            event_count: arm_m.event_count,
            allocation_rate_bps: arm_m.allocation_rate_bps,
            promotion_rate_bps: arm_m.promotion_rate_bps,
            occupancy_avg: arm_m.occupancy_avg,
            occupancy_max: arm_m.occupancy_max,
            occupancy_p95: arm_m.occupancy_p95,
            cause_counts: {
                // `HashMap` 的迭代顺序每个进程都不同，直接 collect 会让同一份日志
                // 的 JSON 输出逐次不一致（无法 diff、无法复算）。次数降序，同数按名称。
                let mut counts: Vec<(String, u64)> = arm_m
                    .cause_counts
                    .iter()
                    .map(|(k, v)| (format!("{k:?}"), *v))
                    .collect();
                counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                counts
            },
            stw_total_ms: arm_e.map_or(0.0, |e| e.stw_total_ms),
            stw_events: arm_e.map_or(0, |e| e.stw_events),
            gc_cycles: arm_e.map_or(0, |e| e.gc_cycles),
            avg_pause_ms: arm_e.and_then(|e| e.avg_pause_ms),
            max_pause_ms: arm_e.and_then(|e| e.max_pause_ms),
            overhead: arm_e.and_then(|e| e.overhead),
            frequency_per_sec: arm_e.and_then(|e| e.frequency_per_sec),
            reclaimed_total_bytes: arm_e.map_or(0, |e| e.reclaimed_total_bytes),
            avg_reclaimed_bytes: arm_e.and_then(|e| e.avg_reclaimed_bytes),
            avg_reclaim_ratio: arm_e.and_then(|e| e.avg_reclaim_ratio),
        });
    }
    out
}

/// `GcEvent::timestamp` 是 `Timestamp`（不是 `Option<Timestamp>`）；`unix_millis()`
/// 返回 `Option<i64>`——`None` 视为落在窗外（保守）。
fn within_window(event: &GcEvent, start: Option<i64>, end: Option<i64>) -> bool {
    window_accepts(event.timestamp.unix_millis(), start, end)
}

/// 纯判断器：`ts = None` 仅在窗口全开时进内（保守）。
fn window_accepts(ts: Option<i64>, start: Option<i64>, end: Option<i64>) -> bool {
    let Some(ts) = ts else {
        return start.is_none() && end.is_none();
    };
    if let Some(s) = start {
        if ts < s {
            return false;
        }
    }
    if let Some(e) = end {
        if ts > e {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_events_return_data_incomplete() {
        let svc = GcService::default();
        let r = svc
            .analyze(&[], &GcAnalyzeOptions::default())
            .expect("空集是合法答复");
        assert_eq!(r.exit_code, ExitCode::DataIncomplete);
        assert_eq!(r.input_events, 0);
        assert_eq!(r.analyzed_events, 0);
        assert!(r.caveats.iter().any(|c| c.contains("事件样本 = 0")));
        // DISCLAIMER 必须原文出现（跨域因果免责）。
        assert!(r
            .caveats
            .iter()
            .any(|c| c.contains(efficiency::CrossDomainCorrelation::DISCLAIMER)));
    }

    #[test]
    fn no_timestamp_events_pass_only_when_window_is_open() {
        // 无时间戳 + 无窗口 = 接受（保守默认）。
        assert!(window_accepts(None, None, None));
        // 无时间戳 + 有窗口 = 拒绝（无够判断，保守）。
        assert!(!window_accepts(None, Some(0), Some(1000)));
        // 有时间戳 + 无窗口 = 接受。
        assert!(window_accepts(Some(500), None, None));
        // 有时间戳 + 窗口内 = 接受。
        assert!(window_accepts(Some(500), Some(0), Some(1000)));
        // 有时间戳 + 窗口外 = 拒绝。
        assert!(!window_accepts(Some(1500), Some(0), Some(1000)));
    }
}
