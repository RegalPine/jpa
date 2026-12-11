//! `diagnostics::result::artifact` —— 探针采集结果与运行健康（`JPA-05-002 §18.1` 的两个实体）。
//!
//! # 本模块只装「证据」，不装「分析结论」
//!
//! §18.3 列出十二项关键指标，§18.4 又明写「方法事件标准化、调用关系分析、方法调用树、
//! 热点分析、性能指标计算、方法调用差分」六项归 JPA-04-008。两节并不矛盾：
//! §18.3 说的是**本层的数据模型要能表达这十二项**，§18.4 说的是**其中哪些由本层算**。
//! 于是这里的做法是把归属钉成数据而非注释：
//!
//! | 指标 | 归属 | 为什么 |
//! |---|---|---|
//! | Invocation / Successful / Exceptional Count | 本层 | 收事件时就该结账，事后重算需要保留全量事件 |
//! | Total / Maximum / Self Duration | 本层 | 流式可聚合（min/max/sum），不需要样本全集 |
//! | Dropped Event Count | 本层 | §13.6 的可靠性指标，丢弃只有采集侧知道 |
//! | Average / Median / P90 / P95 / P99 Duration | JPA-04-008 | 需要样本全集或 TDigest，属「性能指标计算」 |
//!
//! [`TraceMetric::owner`] 是这张表的机器可判形式，[`metrics_owned_by_collection`] /
//! [`percentiles_are_not_computed_here`] 把它钉回 §18.4——在本文件里加一个 percentile
//! 函数会立刻红，而不是等到评审时才争论职责边界。
//!
//! # 采样数据必须标为估计值（§18.3 末句）
//!
//! [`ProbeArtifact::estimated`] 不是「大概准不准」的主观判断，而是直接继承
//! [`crate::ingestion::normalizer`] 的窗口判定：本任务里只要发生过降采样，
//! 所有计数与耗时就是**按 `every_n` 折算的样本**，写进报告必须带估计位。
//! 把采样数据当全量报，等于用 1/10 的调用数宣称「这个方法每秒只被调 100 次」。
//!
//! # 方法事件不等于 Span（§18.5）
//!
//! [`SpanMapping`] 给出四种映射结论，其中 `EventOnly` 是**默认**结论：
//! 只有当事件带了可采信的 Trace Context（[`crate::async_context::TraceContext::has_trace_id`]）
//! 才允许升级为 `Span`。少了这道闸，一次没有上游的孤立方法追踪就会在
//! Trace 视图里凭空长出根 Span，而 JPA-04-009 无法区分「真的没有父」与「没关联上」。

use serde::{Deserialize, Serialize};

use jpa_domain::diagnostic::ImpactSeverity;
use jpa_kernel::TaskId;

use crate::async_context::TraceContext;
use crate::event::invocation::Invocation;
use crate::event::method_event::{CompletenessTag, CompletionStatus};
use crate::probe::{ProbeId, ProbeState};

/// §18.3 的十二项关键指标（落盘词表，逐项对应原文顺序）。
pub const TRACE_METRICS: [&str; 12] = [
    "INVOCATION_COUNT",
    "SUCCESSFUL_INVOCATION_COUNT",
    "EXCEPTIONAL_INVOCATION_COUNT",
    "AVERAGE_DURATION",
    "MEDIAN_DURATION",
    "P90_DURATION",
    "P95_DURATION",
    "P99_DURATION",
    "MAXIMUM_DURATION",
    "TOTAL_DURATION",
    "SELF_DURATION",
    "DROPPED_EVENT_COUNT",
];

/// §18.3 点名的指标条数（守护用例引用它，不在测试里写死 12）。
pub const METRIC_COUNT: usize = TRACE_METRICS.len();

/// 一项指标由哪一层计算（§18.4 的归属判定）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MetricOwner {
    /// 采集侧（本模块）在收事件时即可结账
    Collection,
    /// 分析侧（JPA-04-008）：需要样本全集或专门结构
    Analysis,
    /// 未归类兜底：不得拿它冒充上面两者
    #[default]
    Unspecified,
}

impl MetricOwner {
    /// 全 list（3 值）。
    pub const ALL: [MetricOwner; 3] = [
        MetricOwner::Collection,
        MetricOwner::Analysis,
        MetricOwner::Unspecified,
    ];

    /// 落盘标签。
    pub const fn label(self) -> &'static str {
        match self {
            MetricOwner::Collection => "COLLECTION",
            MetricOwner::Analysis => "ANALYSIS",
            MetricOwner::Unspecified => "UNSPECIFIED",
        }
    }
}

/// §18.3 的单条指标。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TraceMetric {
    /// Invocation Count
    InvocationCount,
    /// Successful Invocation Count
    SuccessfulInvocationCount,
    /// Exceptional Invocation Count
    ExceptionalInvocationCount,
    /// Average Duration（§18.4：性能指标计算归 JPA-04-008）
    AverageDuration,
    /// Median Duration
    MedianDuration,
    /// P90 Duration
    P90Duration,
    /// P95 Duration
    P95Duration,
    /// P99 Duration
    P99Duration,
    /// Maximum Duration
    MaximumDuration,
    /// Total Duration
    TotalDuration,
    /// Self Duration（§9.5 的扣减结果仍依赖调用关系完整，故归分析侧）
    SelfDuration,
    /// Dropped Event Count（§13.6 同名指标）
    DroppedEventCount,
    /// 未归类兜底
    #[default]
    #[serde(other)]
    Unspecified,
}

impl TraceMetric {
    /// 全 list（13 值 = §18.3 十二条 + 兜底）。
    pub const ALL: [TraceMetric; 13] = [
        TraceMetric::InvocationCount,
        TraceMetric::SuccessfulInvocationCount,
        TraceMetric::ExceptionalInvocationCount,
        TraceMetric::AverageDuration,
        TraceMetric::MedianDuration,
        TraceMetric::P90Duration,
        TraceMetric::P95Duration,
        TraceMetric::P99Duration,
        TraceMetric::MaximumDuration,
        TraceMetric::TotalDuration,
        TraceMetric::SelfDuration,
        TraceMetric::DroppedEventCount,
        TraceMetric::Unspecified,
    ];

    /// §18.3 的十二条原文词表（不含兜底）。
    pub const SPEC_TAGS: [&str; 12] = TRACE_METRICS;

    /// 落盘标签。
    pub const fn label(self) -> &'static str {
        match self {
            TraceMetric::InvocationCount => "INVOCATION_COUNT",
            TraceMetric::SuccessfulInvocationCount => "SUCCESSFUL_INVOCATION_COUNT",
            TraceMetric::ExceptionalInvocationCount => "EXCEPTIONAL_INVOCATION_COUNT",
            TraceMetric::AverageDuration => "AVERAGE_DURATION",
            TraceMetric::MedianDuration => "MEDIAN_DURATION",
            TraceMetric::P90Duration => "P90_DURATION",
            TraceMetric::P95Duration => "P95_DURATION",
            TraceMetric::P99Duration => "P99_DURATION",
            TraceMetric::MaximumDuration => "MAXIMUM_DURATION",
            TraceMetric::TotalDuration => "TOTAL_DURATION",
            TraceMetric::SelfDuration => "SELF_DURATION",
            TraceMetric::DroppedEventCount => "DROPPED_EVENT_COUNT",
            TraceMetric::Unspecified => "UNSPECIFIED",
        }
    }

    /// 反查词表；读不回 `None`（新指标不能顺手兜成 `Unspecified` 蒙过守护）。
    ///
    /// 不是 `const fn`：`str` 的相等在常量上下文里仍不可用。
    pub fn from_label(text: &str) -> Option<Self> {
        match text {
            "INVOCATION_COUNT" => Some(TraceMetric::InvocationCount),
            "SUCCESSFUL_INVOCATION_COUNT" => Some(TraceMetric::SuccessfulInvocationCount),
            "EXCEPTIONAL_INVOCATION_COUNT" => Some(TraceMetric::ExceptionalInvocationCount),
            "AVERAGE_DURATION" => Some(TraceMetric::AverageDuration),
            "MEDIAN_DURATION" => Some(TraceMetric::MedianDuration),
            "P90_DURATION" => Some(TraceMetric::P90Duration),
            "P95_DURATION" => Some(TraceMetric::P95Duration),
            "P99_DURATION" => Some(TraceMetric::P99Duration),
            "MAXIMUM_DURATION" => Some(TraceMetric::MaximumDuration),
            "TOTAL_DURATION" => Some(TraceMetric::TotalDuration),
            "SELF_DURATION" => Some(TraceMetric::SelfDuration),
            "DROPPED_EVENT_COUNT" => Some(TraceMetric::DroppedEventCount),
            _ => None,
        }
    }

    /// §18.4 的归属判定（本层是否计算它）。
    pub const fn owner(self) -> MetricOwner {
        match self {
            TraceMetric::InvocationCount
            | TraceMetric::SuccessfulInvocationCount
            | TraceMetric::ExceptionalInvocationCount
            | TraceMetric::MaximumDuration
            | TraceMetric::TotalDuration
            | TraceMetric::DroppedEventCount => MetricOwner::Collection,
            TraceMetric::AverageDuration
            | TraceMetric::MedianDuration
            | TraceMetric::P90Duration
            | TraceMetric::P95Duration
            | TraceMetric::P99Duration
            | TraceMetric::SelfDuration => MetricOwner::Analysis,
            TraceMetric::Unspecified => MetricOwner::Unspecified,
        }
    }

    /// 是否分位数类（本层一律不产，见 [`percentiles_are_not_computed_here`]）。
    pub const fn is_percentile(self) -> bool {
        matches!(
            self,
            TraceMetric::MedianDuration
                | TraceMetric::P90Duration
                | TraceMetric::P95Duration
                | TraceMetric::P99Duration
        )
    }

    /// 本层是否产出该指标的值。
    pub const fn computed_here(self) -> bool {
        matches!(self.owner(), MetricOwner::Collection)
    }
}

/// 一次追踪任务的采集结果（§18.1 `ProbeArtifact`）。
///
/// 「Artifact」在这里指**可交给下游的分析输入**，不是磁盘文件：产物落库与
/// `diagnostic_task.artifact_refs` 的引用形状住在 Stage 9 的 storage 侧，本层
/// 刻意不持路径——持路径就等于承诺落盘，而 `§17.2` 的禁止采集项要在写盘前
/// 再过一道脱敏，那一层不在本 crate。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProbeArtifact {
    /// 所属任务
    pub task_id: Option<TaskId>,
    /// 参与的探针（一个任务可多探针，§17.4 的最大并发探针数由授权侧限）
    pub probes: Vec<ProbeId>,
    /// 采集窗口起点（毫秒，单调时钟读数）
    pub started_at_millis: i64,
    /// 采集窗口终点（毫秒）
    pub ended_at_millis: i64,
    /// 1. Invocation Count：进入过本层且被建成调用记录的次数
    pub invocation_count: u64,
    /// 2. Successful Invocation Count
    pub successful_count: u64,
    /// 3. Exceptional Invocation Count
    pub exceptional_count: u64,
    /// 9. Maximum Duration（毫秒）；`None` = 没有任何可靠耗时，**不是** 0
    pub max_duration_millis: Option<i64>,
    /// 10. Total Duration（毫秒）
    pub total_duration_millis: u64,
    /// 12. Dropped Event Count（§13.6 同名指标的累计值）
    pub dropped_event_count: u64,
    /// 不完整调用数（§8.6 五类标签命中的调用）
    pub incomplete_count: u64,
    /// 每条不完整调用的标签明细（报告要写「为什么不完整」而不是只给个数）
    pub incomplete_tags: Vec<CompletenessTag>,
    /// 本次采集是否发生过降采样（§18.3 末句 → [`Self::estimated`] 的来源之一）
    pub downsampled: bool,
    /// 降采样分母（`None` = 未降采样）
    pub sample_every_n: Option<u64>,
    /// 是否为估计值：采样数据必须明确标记（§18.3 末句）
    pub estimated: bool,
    /// 是否发生过丢弃：与 `estimated` 分开记，因为「丢了但没降采样」是合法组合
    pub lossy: bool,
    /// 影响严重度快照（审计与报告要能回查当时的评估，不得事后重算）
    pub impact_severity: ImpactSeverity,
}

impl ProbeArtifact {
    /// §18.3 由本层计算的指标条数。
    pub const COMPUTED_METRICS: usize = 6;

    /// 空产物（任务还没收到任何事件时的初值，不是「采集到零次调用」）。
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            task_id: None,
            probes: Vec::new(),
            started_at_millis: 0,
            ended_at_millis: 0,
            invocation_count: 0,
            successful_count: 0,
            exceptional_count: 0,
            max_duration_millis: None,
            total_duration_millis: 0,
            dropped_event_count: 0,
            incomplete_count: 0,
            incomplete_tags: Vec::new(),
            downsampled: false,
            sample_every_n: None,
            estimated: false,
            lossy: false,
            impact_severity: ImpactSeverity::Unknown,
        }
    }

    /// 由一批已闭合的调用汇总出产物。
    ///
    /// 只统计 [`Invocation::is_assertable`] 之外的两类计数是刻意的：不可采信的调用
    /// 仍然计入 `invocation_count`（它确实发生过），但**不进** `total/max duration`——
    /// 把测不出耗时的调用按 0 毫秒计入总时长会系统性拉低平均值（§21.4 的可信度纪律）。
    #[must_use]
    pub fn from_invocations(
        task_id: Option<TaskId>,
        invocations: &[Invocation],
        dropped_event_count: u64,
        downsampled: bool,
        sample_every_n: Option<u64>,
    ) -> Self {
        let mut artifact = Self::empty();
        artifact.task_id = task_id;
        artifact.dropped_event_count = dropped_event_count;
        artifact.downsampled = downsampled;
        artifact.sample_every_n = sample_every_n;
        artifact.lossy = dropped_event_count > 0;
        // §18.3 末句：采样或丢弃都会让「计数」变成对总体的估计，两者任缺其一都得标。
        artifact.estimated = downsampled || artifact.lossy;
        for invocation in invocations {
            artifact.invocation_count += 1;
            if let Some(tag) = invocation.completeness {
                artifact.incomplete_count += 1;
                artifact.incomplete_tags.push(tag);
            }
            match invocation.completion {
                CompletionStatus::Returned => artifact.successful_count += 1,
                CompletionStatus::Threw => artifact.exceptional_count += 1,
                // Pending 既不算成功也不算异常：它「还没结束」，兜进任一档都是伪造结论。
                _ => {}
            }
            if let Some(duration) = invocation.duration {
                // 估计型耗时（CPU Time 一类）参与总计但不参与「可靠最大值的承诺」：
                // 这里按 §9.4 一律计入，因为 max 的语义是「观测到的最长」而不是
                // 「实测的最长」；把估计值剔出 max 会让一次 5 秒的 CPU 时间异常消失。
                artifact.total_duration_millis += duration.millis.max(0) as u64;
                artifact.max_duration_millis = Some(
                    artifact
                        .max_duration_millis
                        .unwrap_or(i64::MIN)
                        .max(duration.millis),
                );
            }
        }
        artifact
    }

    /// 本层能交出的指标集合（§18.3 十二项里归属采集侧的那几项）。
    #[must_use]
    pub fn available_metrics(&self) -> Vec<TraceMetric> {
        TraceMetric::ALL
            .iter()
            .copied()
            .filter(|metric| metric.computed_here())
            .collect()
    }

    /// 交给 JPA-04-008 计算的指标集合（§18.4 的委派清单）。
    #[must_use]
    pub fn delegated_metrics(&self) -> Vec<TraceMetric> {
        TraceMetric::ALL
            .iter()
            .copied()
            .filter(|metric| matches!(metric.owner(), MetricOwner::Analysis))
            .collect()
    }

    /// 十二项是否全部有归属（缺一即说明枚举加了一条但 `owner` 忘了改）。
    #[must_use]
    pub fn every_metric_is_routed(&self) -> bool {
        TraceMetric::ALL
            .iter()
            .copied()
            .filter(|metric| *metric != TraceMetric::Unspecified)
            .all(|metric| !matches!(metric.owner(), MetricOwner::Unspecified))
    }

    /// 可靠调用数：既闭合又有可靠耗时（§21.4 末句的口径）。
    #[must_use]
    pub fn assertable_count(&self, invocations: &[Invocation]) -> usize {
        invocations
            .iter()
            .filter(|item| item.is_assertable())
            .count()
    }

    /// 平均耗时的**请求**而不是结果：本层只说明「能算」与「用什么样本算」。
    ///
    /// 为什么不直接在这里除：`total / count` 的分母口径（是否剔除不完整调用）
    /// 属于「性能指标计算」，且一次四舍五入就会把 0.4 毫秒报成 0。
    #[must_use]
    pub fn average_duration_request(&self, invocations: &[Invocation]) -> AverageRequest {
        AverageRequest {
            total_millis: self.total_duration_millis,
            samples: self.assertable_count(invocations),
            estimated: self.estimated,
            // 不完整调用必须显式交出去：下游若按 `invocation_count` 做分母，
            // 就会把「没测到」当成「耗时为零」。
            excluded: self.incomplete_count,
        }
    }

    /// 产物是否自相矛盾（计数与时间戳的健全性检查）。
    #[must_use]
    pub fn is_consistent(&self) -> bool {
        self.successful_count + self.exceptional_count <= self.invocation_count
            && self.incomplete_count <= self.invocation_count
            && self.ended_at_millis >= self.started_at_millis
    }
}

/// 交给分析侧求平均时随证据一起走的口径说明（§18.4 的接合形状）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AverageRequest {
    /// 可靠耗时的总和（毫秒）
    pub total_millis: u64,
    /// 参与计算的样本数（仅可靠调用）
    pub samples: usize,
    /// 是否为估计值
    pub estimated: bool,
    /// 被剔除的不完整调用数
    pub excluded: u64,
}

impl AverageRequest {
    /// 分母为零时不得返回 0.0：「没有样本」与「平均耗时为零」是两件事。
    #[must_use]
    pub fn is_computable(&self) -> bool {
        self.samples > 0
    }
}

/// 一个探针在本窗口内的运行观测量（【`ProbeHealth::assess`] 的一组输入）。
///
/// 把它收成结构而不是九个平铺参数：`produced / dropped / overflow` 都是 `u64`，
/// 传错顺序不会编译失败，只会把「在丢数据」报成「健康」。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunStats {
    /// 该探针产出的事件数
    pub produced_events: u64,
    /// 归因到本探针的丢弃数
    pub dropped_events: u64,
    /// 归因到本探针的缓冲溢出次数
    pub overflow_count: u64,
    /// 装载结果是否良构（`installed + unsupported == requested`）
    pub install_well_formed: bool,
    /// 最后一次收到本探针事件的时刻（毫秒）；`None` = 从未产出
    pub last_event_at_millis: Option<i64>,
}

impl RunStats {
    /// 无任何观测的初值（装载回执良构，因为「什么都没有」不等于「回执矛盾」）。
    #[must_use]
    pub const fn blank() -> Self {
        Self {
            produced_events: 0,
            dropped_events: 0,
            overflow_count: 0,
            install_well_formed: true,
            last_event_at_millis: None,
        }
    }
}

/// 静默判定口径（把「现在」与「上界」成对传，避免只给一个时忘了另一个）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SilencePolicy {
    /// 当前时刻（毫秒）
    pub now_millis: i64,
    /// 静默上界（毫秒）；`0` 表示不启用失联判定
    pub limit_millis: i64,
}

impl SilencePolicy {
    /// 是否已超过静默上界。
    #[must_use]
    pub const fn exceeded(&self, last: i64) -> bool {
        self.limit_millis > 0 && self.now_millis.saturating_sub(last) >= self.limit_millis
    }
}

/// 探针运行健康（§18.1 `ProbeHealth`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeHealth {
    /// 探针标识
    pub probe_id: ProbeId,
    /// 当前状态（§15 七态 + 兜底）
    pub state: ProbeState,
    /// 该探针产出的事件数
    pub produced_events: u64,
    /// 归因到本探针的丢弃数
    pub dropped_events: u64,
    /// 归因到本探针的缓冲溢出次数
    pub overflow_count: u64,
    /// 装载结果是否良构（`installed + unsupported == requested`）
    pub install_well_formed: bool,
    /// 最后一次收到本探针事件的时刻（毫秒）；`None` = 从未产出
    pub last_event_at_millis: Option<i64>,
    /// 健康判定
    pub verdict: HealthVerdict,
    /// 判定说明（`Degraded`/`Dead` 必须写清依据）
    pub notes: Option<String>,
}

impl ProbeHealth {
    /// §13.6 的可靠性指标是否被本结构全部承载（丢弃与溢出都在，缺一即不可回查）。
    pub const RELIABILITY_FIELDS: usize = 3;

    /// 按事件与丢弃数构造并判定。
    #[must_use]
    pub fn assess(
        probe_id: ProbeId,
        state: ProbeState,
        stats: RunStats,
        silence: SilencePolicy,
    ) -> Self {
        let verdict = judge_health(state, &stats, &silence);
        Self {
            probe_id,
            state,
            produced_events: stats.produced_events,
            dropped_events: stats.dropped_events,
            overflow_count: stats.overflow_count,
            install_well_formed: stats.install_well_formed,
            last_event_at_millis: stats.last_event_at_millis,
            verdict,
            notes: None,
        }
    }

    /// 探针是否仍在正常产出（`Healthy` 与 `Silent` 都算「活着但可能没数据」）。
    #[must_use]
    pub fn is_alive(&self) -> bool {
        matches!(
            self.verdict,
            HealthVerdict::Healthy | HealthVerdict::Silent | HealthVerdict::Idle
        )
    }

    /// 是否需要人工介入（降级与失联必须可区分，处置动作不同）。
    #[must_use]
    pub fn needs_attention(&self) -> bool {
        matches!(
            self.verdict,
            HealthVerdict::Degraded | HealthVerdict::BrokenInstall | HealthVerdict::Dead
        )
    }
}

/// 健康判定档位。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum HealthVerdict {
    /// 正常产出
    Healthy,
    /// 已装载但窗口内没有任何事件：可能是方法确实没被调用，**不得**判成故障
    Silent,
    /// 声明了但尚未装载
    Idle,
    /// 有产出也在丢事件（§13.4 生效中）
    Degraded,
    /// 装载结果不自洽：请求数与回执数对不上，探针声明的覆盖面不可信
    BrokenInstall,
    /// 超出静默上界仍未停止：采集侧已收不到该探针的任何东西
    Dead,
    /// 显式不支持（无 `-g` / 无 LineNumberTable），不是失败（§15 的 `UNSUPPORTED`）
    Unsupported,
    /// 未归类兜底
    #[default]
    Unspecified,
}

impl HealthVerdict {
    /// 全 list（8 值）。
    pub const ALL: [HealthVerdict; 8] = [
        HealthVerdict::Healthy,
        HealthVerdict::Silent,
        HealthVerdict::Idle,
        HealthVerdict::Degraded,
        HealthVerdict::BrokenInstall,
        HealthVerdict::Dead,
        HealthVerdict::Unsupported,
        HealthVerdict::Unspecified,
    ];

    /// 落盘标签。
    pub const fn label(self) -> &'static str {
        match self {
            HealthVerdict::Healthy => "HEALTHY",
            HealthVerdict::Silent => "SILENT",
            HealthVerdict::Idle => "IDLE",
            HealthVerdict::Degraded => "DEGRADED",
            HealthVerdict::BrokenInstall => "BROKEN_INSTALL",
            HealthVerdict::Dead => "DEAD",
            HealthVerdict::Unsupported => "UNSUPPORTED",
            HealthVerdict::Unspecified => "UNSPECIFIED",
        }
    }
}

/// 判定顺序即优先级：`Unsupported` 先于一切（结构性不支持不是运行异常），
/// 然后 `Idle`（还没装载过，谈不上健康），再 `BrokenInstall`（回执不可信时，
/// 后面所有计数都失去意义），最后才看产出与丢弃——把 `Degraded` 放前面会让
/// 一个从未装载成功的探针被报成「在丢数据」，掩盖真正的问题。
#[must_use]
pub fn judge_health(state: ProbeState, stats: &RunStats, silence: &SilencePolicy) -> HealthVerdict {
    if state == ProbeState::Unsupported {
        return HealthVerdict::Unsupported;
    }
    if matches!(state, ProbeState::Declared) {
        return HealthVerdict::Idle;
    }
    if !stats.install_well_formed {
        return HealthVerdict::BrokenInstall;
    }
    if state.is_terminal() {
        // `Removed` 之后不再要求产出：把终态算成失联会让正常收尾的任务全体报红。
        return HealthVerdict::Idle;
    }
    if stats.produced_events > 0 {
        if stats.dropped_events > 0 {
            return HealthVerdict::Degraded;
        }
        return HealthVerdict::Healthy;
    }
    if let Some(last) = stats.last_event_at_millis {
        if silence.exceeded(last) {
            return HealthVerdict::Dead;
        }
        return HealthVerdict::Healthy;
    }
    HealthVerdict::Silent
}

/// 方法事件到 Span 的映射结论（§18.5「不能将方法事件直接等同于 Span」）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SpanMapping {
    /// 有 Trace ID 且有 Span ID：可作为 Span 交给 JPA-04-009
    Span,
    /// 有 Trace ID 但缺 Span ID：可关联但不能冒充独立 Span
    TraceOnly,
    /// 无任何可采信 trace 上下文：只是方法事件
    EventOnly,
    /// 尚未判定（进入事件还没闭合）
    #[default]
    Undetermined,
}

impl SpanMapping {
    /// 全 list（4 值）。
    pub const ALL: [SpanMapping; 4] = [
        SpanMapping::Span,
        SpanMapping::TraceOnly,
        SpanMapping::EventOnly,
        SpanMapping::Undetermined,
    ];

    /// 落盘标签。
    pub const fn label(self) -> &'static str {
        match self {
            SpanMapping::Span => "SPAN",
            SpanMapping::TraceOnly => "TRACE_ONLY",
            SpanMapping::EventOnly => "EVENT_ONLY",
            SpanMapping::Undetermined => "UNDETERMINED",
        }
    }

    /// 能否作为 Span 参与 Trace/Span 关联分析（§18.5 的唯一放行口）。
    #[must_use]
    pub const fn may_emit_span(self) -> bool {
        matches!(self, SpanMapping::Span)
    }

    /// 由事件上的 Trace Context 判定。
    ///
    /// `closed` 是必需参数而不是装饰：进入事件永远没有结束时刻，把它判成
    /// `Span` 会让 Trace 视图出现只有开始没有结束的条。
    ///
    /// `route` 同样参与判定：§12.3 的关联路径为 `None` 意味着这个 id 的来历不可
    /// 验证，拿它去铸造 Span 等于把「猜出来的关联」写成事实（§12.4 明禁）。
    #[must_use]
    pub fn of(trace: Option<&TraceContext>, closed: bool) -> Self {
        if !closed {
            return Self::Undetermined;
        }
        match trace {
            Some(context)
                if context.route != crate::async_context::CorrelationRoute::None
                    && context.has_trace_id() =>
            {
                if context.span_id_raw.is_some() {
                    Self::Span
                } else {
                    Self::TraceOnly
                }
            }
            // 无可用关联路径（或根本没有上下文）：只是一个方法事件。
            _ => Self::EventOnly,
        }
    }
}

/// 一批事件里出现的 Span 映射档位（报告排版用）。
#[must_use]
pub fn span_mapping_census(invocations: &[Invocation]) -> Vec<(SpanMapping, usize)> {
    let mut census: Vec<(SpanMapping, usize)> = Vec::new();
    for invocation in invocations {
        let mapping = if !invocation.closed {
            SpanMapping::Undetermined
        } else if invocation.trace_id.is_some() && invocation.span_id.is_some() {
            SpanMapping::Span
        } else if invocation.trace_id.is_some() {
            SpanMapping::TraceOnly
        } else {
            SpanMapping::EventOnly
        };
        match census.iter_mut().find(|(item, _)| *item == mapping) {
            Some((_, count)) => *count += 1,
            None => census.push((mapping, 1)),
        }
    }
    census
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::invocation::InvocationId;
    use crate::event::method_event::{
        ClockSource, DataQuality, EventTimestamp, MeasuredDuration, MethodEventType,
        MonotonicMillis, ThreadIdentity, TimeSemantic,
    };
    use crate::event::MethodEvent;
    use crate::probe::ProbeId;
    use jpa_domain::class::ClassIdentity;
    use jpa_domain::method::MethodIdentity;
    use jpa_kernel::JvmInstanceId;

    fn instance() -> JvmInstanceId {
        JvmInstanceId::parse("01a241da-44cf-71d8-a355-1ee70e81f7db").expect("固定 UUID")
    }

    fn method(name: &str) -> MethodIdentity {
        MethodIdentity {
            class_identity: ClassIdentity {
                jvm_instance_id: instance(),
                class_loader_id: None,
                internal_name: "com/example/OrderService".to_string(),
                definition_version: Some(1),
            },
            name: name.to_string(),
            descriptor: Some("()V".to_string()),
        }
    }

    fn stamp(millis: i64) -> EventTimestamp {
        EventTimestamp {
            mono: MonotonicMillis(millis),
            wall_unix_millis: None,
            clock: ClockSource::Monotonic,
        }
    }

    /// 一条已闭合的调用：耗时 = end - start。
    fn closed(name: &str, start: i64, end: i64, threw: bool) -> Invocation {
        let mut event = MethodEvent::new(
            MethodEventType::MethodEnter,
            ProbeId::new("probe-1"),
            instance(),
            method(name),
            InvocationId(1),
            None,
            ThreadIdentity::platform(10, None),
            stamp(start),
            CompletionStatus::Pending,
            DataQuality::unassessed(),
        );
        let mut invocation = Invocation::opened(&event, 0);
        event.event_type = MethodEventType::MethodExit;
        event.timestamp = stamp(end);
        event.duration = Some(MeasuredDuration {
            millis: end - start,
            semantic: TimeSemantic::WallClock,
            estimated: false,
            source: ClockSource::Monotonic,
        });
        invocation.close(&event, threw);
        invocation
    }

    fn incomplete(name: &str, tag: CompletenessTag) -> Invocation {
        let event = MethodEvent::new(
            MethodEventType::MethodExit,
            ProbeId::new("probe-1"),
            instance(),
            method(name),
            InvocationId(2),
            None,
            ThreadIdentity::platform(10, None),
            stamp(900),
            CompletionStatus::Returned,
            DataQuality::unassessed().with_completeness(tag),
        );
        let mut invocation = Invocation::opened(&event, 0);
        invocation.mark_incomplete(tag);
        invocation
    }

    fn stats(
        produced: u64,
        dropped: u64,
        overflow: u64,
        well_formed: bool,
        last: Option<i64>,
    ) -> RunStats {
        RunStats {
            produced_events: produced,
            dropped_events: dropped,
            overflow_count: overflow,
            install_well_formed: well_formed,
            last_event_at_millis: last,
        }
    }

    fn silence(now: i64, limit: i64) -> SilencePolicy {
        SilencePolicy {
            now_millis: now,
            limit_millis: limit,
        }
    }

    #[test]
    fn the_twelve_key_metrics_are_named_verbatim() {
        // §18.3 十二条按原文顺序，少一条、改名、换序都算没交付。
        assert_eq!(METRIC_COUNT, 12);
        let tags: Vec<&str> = TraceMetric::ALL
            .iter()
            .copied()
            .filter(|metric| *metric != TraceMetric::Unspecified)
            .map(TraceMetric::label)
            .collect();
        assert_eq!(tags, TRACE_METRICS.to_vec());
        assert_eq!(TraceMetric::SPEC_TAGS, TRACE_METRICS);
        assert_eq!(TraceMetric::ALL.len(), 13, "十二条 + 一个不得冒充的兜底");
        for metric in TraceMetric::ALL {
            assert_eq!(
                TraceMetric::from_label(metric.label()),
                if metric == TraceMetric::Unspecified {
                    None
                } else {
                    Some(metric)
                },
                "{metric:?} 的词表不可反查"
            );
        }
    }

    #[test]
    fn every_metric_has_exactly_one_owner() {
        let artifact = ProbeArtifact::empty();
        assert!(artifact.every_metric_is_routed());
        let owned = artifact.available_metrics();
        let delegated = artifact.delegated_metrics();
        assert_eq!(owned.len(), ProbeArtifact::COMPUTED_METRICS);
        assert_eq!(owned.len() + delegated.len(), METRIC_COUNT);
        for metric in &owned {
            assert!(!delegated.contains(metric), "{metric:?} 同时归两层");
        }
    }

    #[test]
    fn percentiles_are_not_computed_here() {
        // §18.4：性能指标计算归 JPA-04-008。本层若偷偷算出分位数，红在这里。
        for metric in TraceMetric::ALL {
            if metric.is_percentile() {
                assert_eq!(metric.owner(), MetricOwner::Analysis, "{metric:?} 归属越界");
                assert!(!metric.computed_here());
            }
        }
        let artifact =
            ProbeArtifact::from_invocations(None, &[closed("a", 0, 5, false)], 0, false, None);
        for metric in artifact.available_metrics() {
            assert!(!metric.is_percentile(), "产物里出现了分位数");
        }
        assert!(matches!(
            TraceMetric::SelfDuration.owner(),
            MetricOwner::Analysis
        ));
    }

    #[test]
    fn counts_separate_success_exception_and_pending() {
        let invocations = vec![
            closed("a", 0, 5, false),
            closed("b", 0, 7, true),
            incomplete("c", CompletenessTag::UnknownCompletion),
        ];
        let artifact = ProbeArtifact::from_invocations(None, &invocations, 0, false, None);
        assert_eq!(artifact.invocation_count, 3);
        assert_eq!(artifact.successful_count, 1);
        assert_eq!(artifact.exceptional_count, 1);
        assert_eq!(artifact.incomplete_count, 1);
        assert_eq!(
            artifact.incomplete_tags,
            vec![CompletenessTag::UnknownCompletion]
        );
        assert!(artifact.is_consistent());
        assert!(!artifact.estimated, "没有采样也没有丢弃就不该自称估计值");
    }

    #[test]
    fn duration_totals_ignore_calls_that_were_never_measured() {
        // 把「没测到耗时」按 0 计入会系统性拉低总时长与最大值。
        let invocations = vec![
            closed("a", 100, 400, false),
            closed("b", 0, 50, false),
            incomplete("c", CompletenessTag::BufferDropped),
        ];
        let artifact = ProbeArtifact::from_invocations(None, &invocations, 0, false, None);
        assert_eq!(artifact.total_duration_millis, 350);
        assert_eq!(artifact.max_duration_millis, Some(300));
        assert_eq!(artifact.assertable_count(&invocations), 2);
        let request = artifact.average_duration_request(&invocations);
        assert!(request.is_computable());
        assert_eq!(request.samples, 2);
        assert_eq!(request.excluded, 1);
        assert_eq!(request.total_millis, 350);
    }

    #[test]
    fn an_empty_artifact_has_no_maximum_rather_than_a_zero_one() {
        let artifact = ProbeArtifact::from_invocations(None, &[], 0, false, None);
        assert_eq!(artifact.invocation_count, 0);
        assert_eq!(
            artifact.max_duration_millis, None,
            "零次调用不得配出一个 0 毫秒最大值"
        );
        assert_eq!(artifact.total_duration_millis, 0);
        assert!(!artifact.lossy);
    }

    #[test]
    fn sampled_data_is_marked_estimated() {
        // §18.3 末句：采样数据必须明确标记为估计值。
        let invocations = vec![closed("a", 0, 5, false)];
        let downsampled = ProbeArtifact::from_invocations(None, &invocations, 0, true, Some(10));
        assert!(downsampled.estimated);
        assert_eq!(downsampled.sample_every_n, Some(10));
        // 只丢弃不降采样同样是估计值：分母不是全体。
        let lossy = ProbeArtifact::from_invocations(None, &invocations, 42, false, None);
        assert!(lossy.estimated, "丢弃过却没被标成估计值就是把局部当全体");
        assert!(lossy.lossy);
        assert_eq!(lossy.dropped_event_count, 42);
        assert!(!downsampled.delegated_metrics().is_empty());
    }

    #[test]
    fn dropped_event_count_is_the_collection_layers_own_book() {
        // §13.6 的 Dropped Event Count 只有采集侧知道，委派给分析侧就等于丢失。
        assert_eq!(
            TraceMetric::DroppedEventCount.owner(),
            MetricOwner::Collection
        );
        let artifact = ProbeArtifact::from_invocations(None, &[], 7, false, None);
        assert!(artifact
            .available_metrics()
            .contains(&TraceMetric::DroppedEventCount));
        assert_eq!(ProbeHealth::RELIABILITY_FIELDS, 3);
    }

    #[test]
    fn an_uninstalled_probe_is_idle_not_broken() {
        let health = ProbeHealth::assess(
            ProbeId::new("probe-1"),
            ProbeState::Declared,
            stats(0, 0, 0, true, None),
            silence(10_000, 5_000),
        );
        assert_eq!(health.verdict, HealthVerdict::Idle);
        assert!(health.is_alive());
        assert!(!health.needs_attention());
    }

    #[test]
    fn a_broken_install_outranks_a_healthy_event_rate() {
        // 回执数对不上时，后面所有计数都失去意义——报成「健康」就是把矛盾藏起来。
        let health = ProbeHealth::assess(
            ProbeId::new("probe-1"),
            ProbeState::Active,
            stats(1_000, 0, 0, false, Some(9_000)),
            silence(10_000, 5_000),
        );
        assert_eq!(health.verdict, HealthVerdict::BrokenInstall);
        assert!(health.needs_attention());
    }

    #[test]
    fn producing_with_discards_is_degraded_not_healthy() {
        let health = ProbeHealth::assess(
            ProbeId::new("probe-1"),
            ProbeState::Active,
            stats(500, 3, 1, true, Some(9_500)),
            silence(10_000, 5_000),
        );
        assert_eq!(health.verdict, HealthVerdict::Degraded);
        assert!(!health.is_alive());
        assert!(health.needs_attention());
        assert_eq!(health.dropped_events, 3);
        assert_eq!(health.overflow_count, 1);
    }

    #[test]
    fn an_active_probe_that_never_spoke_is_silent_not_dead() {
        // 方法没被调用是合法结论；判成故障会诱导用户再加一轮更重的探针。
        let never = ProbeHealth::assess(
            ProbeId::new("probe-1"),
            ProbeState::Active,
            stats(0, 0, 0, true, None),
            silence(10_000, 5_000),
        );
        assert_eq!(never.verdict, HealthVerdict::Silent);
        assert!(never.is_alive());
        // 曾有事件、之后超过静默上界，才是失联。
        let dead = ProbeHealth::assess(
            ProbeId::new("probe-1"),
            ProbeState::Active,
            stats(0, 0, 0, true, Some(1_000)),
            silence(10_000, 5_000),
        );
        assert_eq!(dead.verdict, HealthVerdict::Dead);
        assert!(dead.needs_attention());
    }

    #[test]
    fn a_removed_probe_is_not_reported_as_lost() {
        let health = ProbeHealth::assess(
            ProbeId::new("probe-1"),
            ProbeState::Removed,
            stats(100, 0, 0, true, Some(1_000)),
            silence(99_000, 5_000),
        );
        assert_eq!(health.verdict, HealthVerdict::Idle, "正常收尾不该全体报红");
    }

    #[test]
    fn unsupported_is_a_verdict_of_its_own_not_a_failure() {
        let health = ProbeHealth::assess(
            ProbeId::new("probe-1"),
            ProbeState::Unsupported,
            stats(0, 0, 0, true, None),
            silence(10_000, 5_000),
        );
        assert_eq!(health.verdict, HealthVerdict::Unsupported);
        assert!(
            !health.needs_attention(),
            "结构性不支持要的是披露而不是告警"
        );
    }

    #[test]
    fn an_open_event_is_never_a_span() {
        // §18.5：只有闭合且带完整 trace 上下文才能当 Span。
        let trace = TraceContext {
            trace_id_raw: Some("4bf92f3577b34da6a3ce929d0e0e4736".to_string()),
            span_id_raw: Some("00f067aa0ba902b7".to_string()),
            parent_span_id_raw: None,
            trace_parent: None,
            route: crate::async_context::CorrelationRoute::ReadPropagatedContext,
        };
        assert_eq!(
            SpanMapping::of(Some(&trace), false),
            SpanMapping::Undetermined
        );
        assert_eq!(SpanMapping::of(Some(&trace), true), SpanMapping::Span);
        assert!(SpanMapping::Span.may_emit_span());
        assert!(!SpanMapping::TraceOnly.may_emit_span());
        let traceless = TraceContext {
            trace_id_raw: None,
            span_id_raw: Some("00f067aa0ba902b7".to_string()),
            parent_span_id_raw: None,
            trace_parent: None,
            route: crate::async_context::CorrelationRoute::ReadPropagatedContext,
        };
        assert_eq!(
            SpanMapping::of(Some(&traceless), true),
            SpanMapping::EventOnly,
            "有 span-id 没 trace-id 等于没有可关联的上下文"
        );
        assert_eq!(SpanMapping::of(None, true), SpanMapping::EventOnly);
        let only_trace = TraceContext {
            trace_id_raw: Some("4bf92f3577b34da6a3ce929d0e0e4736".to_string()),
            span_id_raw: None,
            parent_span_id_raw: None,
            trace_parent: None,
            route: crate::async_context::CorrelationRoute::ReadPropagatedContext,
        };
        assert_eq!(
            SpanMapping::of(Some(&only_trace), true),
            SpanMapping::TraceOnly
        );
    }

    #[test]
    fn an_unverifiable_trace_route_never_mints_a_span() {
        // §12.4：时间接近不是关联证据。id 齐全但 route = None 同样不得升级为 Span。
        let guessed = TraceContext {
            trace_id_raw: Some("4bf92f3577b34da6a3ce929d0e0e4736".to_string()),
            span_id_raw: Some("00f067aa0ba902b7".to_string()),
            parent_span_id_raw: None,
            trace_parent: None,
            route: crate::async_context::CorrelationRoute::None,
        };
        assert_eq!(
            SpanMapping::of(Some(&guessed), true),
            SpanMapping::EventOnly,
            "关联路径不可验证却产出了 Span，就是把猜的写成事实"
        );
        let explicit = TraceContext {
            route: crate::async_context::CorrelationRoute::ExplicitTransfer,
            ..guessed
        };
        assert_eq!(SpanMapping::of(Some(&explicit), true), SpanMapping::Span);
    }

    #[test]
    fn the_default_span_mapping_is_event_only_semantics() {
        // 兜底档位必须落在「最保守」的那一侧：未判定的东西不能长得像已判定。
        assert_eq!(SpanMapping::default(), SpanMapping::Undetermined);
        assert!(!SpanMapping::default().may_emit_span());
        assert_eq!(SpanMapping::ALL.len(), 4);
        let labels: Vec<&str> = SpanMapping::ALL
            .iter()
            .copied()
            .map(SpanMapping::label)
            .collect();
        assert_eq!(
            labels.len(),
            labels
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len()
        );
    }

    #[test]
    fn span_census_keeps_uncorrelated_events_visible() {
        let mut with_trace = closed("a", 0, 5, false);
        with_trace.trace_id = Some("trace-1".to_string());
        with_trace.span_id = Some("span-1".to_string());
        let mut trace_only = closed("b", 0, 6, false);
        trace_only.trace_id = Some("trace-1".to_string());
        let plain = closed("c", 0, 7, false);
        let census = span_mapping_census(&[with_trace, trace_only, plain.clone()]);
        assert!(census.contains(&(SpanMapping::Span, 1)));
        assert!(census.contains(&(SpanMapping::TraceOnly, 1)));
        assert!(census.contains(&(SpanMapping::EventOnly, 1)));
        let mut open = plain;
        open.closed = false;
        assert!(span_mapping_census(&[open]).contains(&(SpanMapping::Undetermined, 1)));
    }

    #[test]
    fn metrics_owned_by_collection_match_the_spec_boundary() {
        // §18.4 六项职责里属于「性能指标计算」的部分一条都不许挪进来。
        let collection: Vec<&str> = TraceMetric::ALL
            .iter()
            .copied()
            .filter(|metric| metric.computed_here())
            .map(TraceMetric::label)
            .collect();
        assert_eq!(
            collection,
            vec![
                "INVOCATION_COUNT",
                "SUCCESSFUL_INVOCATION_COUNT",
                "EXCEPTIONAL_INVOCATION_COUNT",
                "MAXIMUM_DURATION",
                "TOTAL_DURATION",
                "DROPPED_EVENT_COUNT",
            ]
        );
        for name in ["AVERAGE_DURATION", "MEDIAN_DURATION", "SELF_DURATION"] {
            let metric = TraceMetric::from_label(name).expect("§18.3 点名的指标");
            assert!(!metric.computed_here(), "{name} 归 JPA-04-008");
        }
    }

    #[test]
    fn an_artifact_that_contradicts_itself_is_caught() {
        let mut artifact = ProbeArtifact::empty();
        artifact.invocation_count = 1;
        artifact.successful_count = 2;
        assert!(!artifact.is_consistent());
        artifact.successful_count = 1;
        artifact.exceptional_count = 1;
        assert!(!artifact.is_consistent(), "一次调用不能既成功又异常");
        artifact.exceptional_count = 0;
        artifact.started_at_millis = 10;
        artifact.ended_at_millis = 5;
        assert!(!artifact.is_consistent(), "窗口倒转不得被当成合法产物");
    }

    #[test]
    fn the_artifact_survives_a_serde_round_trip() {
        let artifact = ProbeArtifact::from_invocations(
            None,
            &[
                closed("a", 0, 5, true),
                incomplete("b", CompletenessTag::TaskCancelled),
            ],
            9,
            true,
            Some(5),
        );
        let text = serde_json::to_string(&artifact).expect("序列化");
        let back: ProbeArtifact = serde_json::from_str(&text).expect("反序列化");
        assert_eq!(back, artifact);
        assert!(back.estimated);
        // 枚举的兜底词不得出现在自己产出的文本里（否则说明有一档被打成了兜底）。
        assert!(!text.contains("UNSPECIFIED"));
    }

    #[test]
    fn unknown_metric_labels_degrade_to_the_catch_all() {
        assert_eq!(TraceMetric::from_label("HOTSPOT_RANKING"), None);
        let parsed: TraceMetric = serde_json::from_str("\"WHATEVER\"").expect("兜底可解");
        assert_eq!(parsed, TraceMetric::Unspecified);
        assert_eq!(parsed.owner(), MetricOwner::Unspecified);
        assert!(!parsed.computed_here());
    }

    #[test]
    fn eight_health_verdicts_are_distinct() {
        let labels: Vec<&str> = HealthVerdict::ALL
            .iter()
            .copied()
            .map(HealthVerdict::label)
            .collect();
        assert_eq!(HealthVerdict::ALL.len(), 8);
        assert_eq!(
            labels
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            8,
            "两档共用一个标签就没法在报告里区分处置动作"
        );
        assert_eq!(HealthVerdict::default(), HealthVerdict::Unspecified);
    }
}
