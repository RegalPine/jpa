//! 时间语义对象（JPA-02-011 §5~§13、ADR-002 D2/D3）。
//!
//! 本模块的存在理由是一条 ADR-002 的实测结论：**494 956 对跨来源时间比较里 `Direct` 为 0**，
//! 即真实数据几乎全靠钟域映射才可比，且有 33 220 对根本不可确定。
//! 所以「能不能比」必须是三态（[`ComparableState`]），而「四时间」必须分字段
//! （[`EventTimeline`]）——用到达时间代替事件时间会直接把 30 895 ms 的事件跨度压成 417 ms
//! 的采集跨度，把整个分析窗口抹平（ADR-002 §5 的量化证据）。
//!
//! 复用而非重定义：原始时间值本身用 kernel [`Timestamp`]，它已带
//! `raw_value/raw_unit/clock_domain/time_scale/precision/uncertainty`（§5.1 五要素）。
//! 本模块补充的是 **Timestamp 之外的时间语境**：时钟元数据、不确定度来源、四时间分离与可比较性表态。

use serde::{Deserialize, Serialize};

use crate::kernel::{
    ClockDomainId, ClockMapping, Duration, IndeterminateReason, QualityState, TimeScale, Timestamp,
};

/// 时钟类型（JPA-02-011 §8.2 七类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ClockType {
    /// 墙钟（可被 NTP/手工调整，可回拨）
    WallClock,
    /// 系统单调钟
    MonotonicClock,
    /// 进程 CPU 钟（只在运行时推进）
    ProcessCpuClock,
    /// 线程 CPU 钟
    ThreadCpuClock,
    /// JVM 相对钟（uptime 一类）
    JvmRelativeClock,
    /// 硬件计数器（TSC 一类，频率可能变化）
    HardwareCounter,
    /// 来源自定义时钟
    SourceDefinedClock,
    /// 未识别
    #[default]
    #[serde(other)]
    WallClockUnknown,
}

impl ClockType {
    /// 全部取值（§8.2 七类 + 未识别，共 8）。
    pub const ALL: [ClockType; 8] = [
        ClockType::WallClockUnknown,
        ClockType::WallClock,
        ClockType::MonotonicClock,
        ClockType::ProcessCpuClock,
        ClockType::ThreadCpuClock,
        ClockType::JvmRelativeClock,
        ClockType::HardwareCounter,
        ClockType::SourceDefinedClock,
    ];

    /// 是否可能回拨（§8.3：墙钟可被调整，回拨会破坏「同一时刻不重复」的假设）。
    pub const fn can_go_backwards(self) -> bool {
        matches!(self, ClockType::WallClock | ClockType::SourceDefinedClock)
    }

    /// 是否度量「实际推进的 CPU 时间」——这类钟的差值不能当作墙上经过时间解释（§18.2）。
    pub const fn measures_cpu_time(self) -> bool {
        matches!(self, ClockType::ProcessCpuClock | ClockType::ThreadCpuClock)
    }
}

/// 时钟域类型（JPA-02-011 §9.2 八类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ClockDomainType {
    /// 主机时钟域
    Host,
    /// 进程时钟域
    Process,
    /// JVM 时钟域
    Jvm,
    /// 线程时钟域
    Thread,
    /// Trace 时钟域（跨服务）
    Trace,
    /// 设备时钟域
    Device,
    /// 采集会话时钟域
    Session,
    /// 未识别（§9.2 第 8 项 UNKNOWN_CLOCK_DOMAIN）
    #[default]
    #[serde(other)]
    Unknown,
}

impl ClockDomainType {
    /// 全部取值（§9.2 八类）。
    pub const ALL: [ClockDomainType; 8] = [
        ClockDomainType::Unknown,
        ClockDomainType::Host,
        ClockDomainType::Process,
        ClockDomainType::Jvm,
        ClockDomainType::Thread,
        ClockDomainType::Trace,
        ClockDomainType::Device,
        ClockDomainType::Session,
    ];

    /// 该域是否需要映射才能与主机绝对时间比较（§9.3 域隔离）。
    pub const fn needs_mapping(self) -> bool {
        !matches!(self, ClockDomainType::Host | ClockDomainType::Unknown)
    }
}

/// 不确定度的来源分类（JPA-02-011 §11.4/§11.6）。
///
/// 为什么必须分类：同样是 ±100 ms，来自「秒级舍入」与来自「钟域映射误差」的处置方式完全不同——
/// 前者可通过换源消除，后者只能降低结论强度。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum UncertaintySource {
    /// 来源本身的表达精度（如秒级 `lstart`）
    ExpressionPrecision,
    /// 时钟分辨率（§11.1）
    ClockResolution,
    /// 测量与真实参考时间的偏差（§11.3）
    Accuracy,
    /// 钟域映射引入的误差
    ClockMapping,
    /// 采集链路排队/批处理造成的延迟抖动
    CollectionLatency,
    /// 传输与接收处理延迟
    TransportLatency,
    /// 未给出（此时不确定度必须为 0，见 [`TimeUncertainty::is_coherent`]）
    #[default]
    #[serde(other)]
    Unknown,
}

impl UncertaintySource {
    /// 全部取值（§11.5 四概念展开 + 链路三类，共 7）。
    pub const ALL: [UncertaintySource; 7] = [
        UncertaintySource::Unknown,
        UncertaintySource::ExpressionPrecision,
        UncertaintySource::ClockResolution,
        UncertaintySource::Accuracy,
        UncertaintySource::ClockMapping,
        UncertaintySource::CollectionLatency,
        UncertaintySource::TransportLatency,
    ];
}

/// 时间不确定度（JPA-02-011 §11.4）。
///
/// §11.5 的四概念分离在此落地为：`radius` 承载 Uncertainty，
/// `resolution` 承载 Resolution，`accurate_to` 承载 Accuracy，
/// 而 Precision 由 kernel `Timestamp::precision` 承载——四者**不许合并成一个字段**，
/// 因为「以纳秒存储」并不等于「准确到纳秒」（§11.5 原文示例）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimeUncertainty {
    /// 不确定半径（单侧）
    pub radius: Duration,
    /// 来源分类
    pub source: UncertaintySource,
    /// 时钟最小刻度（§11.1），与不确定半径是不同概念
    pub resolution: Option<Duration>,
    /// 准确度：与参考时钟的接近程度（§11.3）；未评估为 `None`
    pub accurate_to: Option<Duration>,
}

impl TimeUncertainty {
    /// 无不确定度声明。
    pub const fn none() -> Self {
        Self {
            radius: Duration::ZERO,
            source: UncertaintySource::Unknown,
            resolution: None,
            accurate_to: None,
        }
    }

    /// 以给定半径与来源构造。
    pub const fn new(radius: Duration, source: UncertaintySource) -> Self {
        Self {
            radius,
            source,
            resolution: None,
            accurate_to: None,
        }
    }

    /// 一致性校验：声称「无来源」却带非零半径属于不合格记录（禁止来历不明的不确定度）。
    pub fn is_coherent(&self) -> bool {
        !(self.source == UncertaintySource::Unknown && self.radius > Duration::ZERO)
    }

    /// 不确定区间是否包含给定时刻（纯区间包含判断，非启发式）。
    pub fn interval_contains(&self, center: &Timestamp, moment: &Timestamp) -> bool {
        let Some(moment_ns) = moment.normalized_value else {
            return false;
        };
        match center.uncertainty_interval() {
            Some((low, high)) => moment_ns >= low && moment_ns <= high,
            None => false,
        }
    }
}

/// 时钟元数据（JPA-02-011 §8、§9，ADR-002 D2「序列化必须带单位与尺度标签」）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClockMetadata {
    /// 时钟域标识
    pub domain: ClockDomainId,
    /// 时钟域类型
    pub domain_type: ClockDomainType,
    /// 时钟类型
    pub clock_type: ClockType,
    /// 时间尺度（复用 kernel 8 值）
    pub time_scale: TimeScale,
    /// 该时钟是否已被同步校准确认（§10.1）
    pub synchronized: bool,
    /// 相对参考钟的偏移（可得时）
    pub offset: Option<Duration>,
    /// 漂移速率（纳秒/秒，可得时；§10.3）
    pub drift_nanos_per_second: Option<i64>,
    /// 时区偏移秒（墙钟才有意义；单调钟必须为 `None`）
    pub timezone_offset_seconds: Option<i32>,
    /// 来源等级（该元数据是观测还是推断）
    pub source: QualityState,
}

impl ClockMetadata {
    /// 以最小的域/钟信息新建，其余分量留空。
    pub fn new(
        domain: ClockDomainId,
        domain_type: ClockDomainType,
        clock_type: ClockType,
        time_scale: TimeScale,
    ) -> Self {
        Self {
            domain,
            domain_type,
            clock_type,
            time_scale,
            synchronized: false,
            offset: None,
            drift_nanos_per_second: None,
            timezone_offset_seconds: if time_scale.is_absolute() {
                Some(0)
            } else {
                None
            },
            source: QualityState::Unknown,
        }
    }

    /// 元数据是否足以支撑跨域比较的表态（§9.3 域隔离的最小前提）。
    pub fn is_resolved(&self) -> bool {
        self.domain_type != ClockDomainType::Unknown
            && self.clock_type != ClockType::WallClockUnknown
    }
}

/// 可比较性三态（ADR-002 D3，与 kernel `Timestamp::compare` 同构）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ComparableState {
    /// 同钟域/同绝对基准，可直接比较
    Direct,
    /// 经已验证映射后可比较
    Mapped,
    /// 不可确定，并携带原因
    Indeterminate(IndeterminateReason),
}

impl ComparableState {
    /// 由 kernel 比较结论导出三态（唯一的转换点，避免各处自行解释）。
    pub fn from_outcome(outcome: crate::kernel::CompareOutcome) -> Self {
        match outcome {
            crate::kernel::CompareOutcome::Comparable(_) => ComparableState::Direct,
            crate::kernel::CompareOutcome::ComparableViaMapping(_) => ComparableState::Mapped,
            crate::kernel::CompareOutcome::Indeterminate(reason) => {
                ComparableState::Indeterminate(reason)
            }
        }
    }

    /// 是否可比较（`Indeterminate` 为 false——但绝不返回布尔型「不相关」）。
    pub const fn is_comparable(self) -> bool {
        matches!(self, ComparableState::Direct | ComparableState::Mapped)
    }

    /// 标签，用于报告与 CLI。
    pub const fn label(self) -> &'static str {
        match self {
            ComparableState::Direct => "DIRECT",
            ComparableState::Mapped => "MAPPED",
            ComparableState::Indeterminate(_) => "INDETERMINATE",
        }
    }
}

/// 四时间分离（JPA-02-011 §12.6 四类；ADR-002 D2）。
///
/// §12.6 的禁令「不能使用数据到达时间替代事件发生时间」在此是**类型层面**的：
/// 四个时刻各自独立字段，任何一个都可能为 `None`（来源没给就是没给），
/// 因此不存在「拿 ingest_time 填 event_time」的合法写法。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventTimeline {
    /// 事件发生时间（来源侧）
    pub event_time: Timestamp,
    /// 采集时间（探针取数时刻）
    pub collection_time: Option<Timestamp>,
    /// 接收/入库时间（平台侧）
    pub ingestion_time: Option<Timestamp>,
    /// 处理时间（标准化/解析完成时刻）
    pub processing_time: Option<Timestamp>,
    /// 事件时间的事件侧不确定度
    pub event_uncertainty: TimeUncertainty,
    /// 采集时间与事件时间的跨度（可得时由采集层算出并落库，本层不再推导）
    pub ingest_lag: Option<Duration>,
}

impl EventTimeline {
    /// 仅已知事件时间的最小时间线。
    pub fn event_only(event_time: Timestamp) -> Self {
        Self {
            event_time,
            collection_time: None,
            ingestion_time: None,
            processing_time: None,
            event_uncertainty: TimeUncertainty::none(),
            ingest_lag: None,
        }
    }

    /// 四个时刻是否都各自带了值（用于 ADR-002 §9.5-3 的「不混淆」验收）。
    pub fn is_fully_populated(&self) -> bool {
        self.collection_time.is_some()
            && self.ingestion_time.is_some()
            && self.processing_time.is_some()
    }

    /// 是否存在「采集晚于事件」的可判定证据（§12.6 的反例检查）。
    ///
    /// 只做顺序判定，不做「滞后多久算异常」的判断——后者属 WP-P2-012 的质量规则。
    pub fn collection_is_after_event(&self, mapping: Option<&ClockMapping>) -> bool {
        match &self.collection_time {
            Some(collected) => matches!(
                collected.compare(&self.event_time, mapping).ordering(),
                Some(core::cmp::Ordering::Greater)
            ),
            None => false,
        }
    }

    /// 事件时间相对另一时间线的可比较性表态。
    pub fn comparability_with(
        &self,
        other: &Self,
        mapping: Option<&ClockMapping>,
    ) -> ComparableState {
        ComparableState::from_outcome(self.event_time.compare(&other.event_time, mapping))
    }
}

/// 时间来源种类（JPA-02-011 §12.7：不得设固定优先级，必须逐来源标注）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TimeOriginKind {
    /// 原始事件时间（数据体内在字段）
    OriginalEventTime,
    /// 采集器生成时间
    CollectorGenerated,
    /// 平台接收时间
    PlatformReceived,
    /// 标准化时间（已归一化）
    Normalized,
    /// 用户/配置指定
    UserProvided,
    /// 未记录
    #[default]
    #[serde(other)]
    Unknown,
}

impl TimeOriginKind {
    /// 全部取值（§12.7 四类 + 用户指定 + 未记录，共 6）。
    pub const ALL: [TimeOriginKind; 6] = [
        TimeOriginKind::Unknown,
        TimeOriginKind::OriginalEventTime,
        TimeOriginKind::CollectorGenerated,
        TimeOriginKind::PlatformReceived,
        TimeOriginKind::Normalized,
        TimeOriginKind::UserProvided,
    ];

    /// 是否为「来源内在时间」——只有这类时间才能承载事件语义（§12.7）。
    pub const fn carries_event_semantics(self) -> bool {
        matches!(self, TimeOriginKind::OriginalEventTime)
    }
}

/// 观测窗口（JPA-02-011 §13.1）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservationWindow {
    /// 起点
    pub start: Timestamp,
    /// 终点
    pub end: Timestamp,
    /// 边界类型
    pub boundaries: BoundaryType,
    /// 窗口对齐参考（§13.4，跨源窗口必须同基准才可对齐）
    pub alignment_reference: Option<ClockDomainId>,
}

impl ObservationWindow {
    /// 新建窗口。
    pub fn new(start: Timestamp, end: Timestamp, boundaries: BoundaryType) -> Self {
        Self {
            start,
            end,
            boundaries,
            alignment_reference: None,
        }
    }

    /// 窗口是否自洽（起晚于止属于输入错误）。
    pub fn is_valid(&self) -> bool {
        !matches!(
            self.start.compare(&self.end, None).ordering(),
            Some(core::cmp::Ordering::Greater)
        )
    }
}

/// 边界类型（JPA-02-011 §7.2）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum BoundaryType {
    /// 闭区间 `[a, b]`
    #[default]
    ClosedClosed,
    /// 左闭右开 `[a, b)`
    ClosedOpen,
    /// 左开右闭 `(a, b]`
    OpenClosed,
    /// 开区间 `(a, b)`
    OpenOpen,
}

/// 时间关系类型（JPA-02-011 §14.2，区间代数最小子集）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TemporalRelationType {
    /// 先于
    Before,
    /// 后于
    After,
    /// 重叠
    Overlaps,
    /// 期间（被包含）
    During,
    /// 包含
    Contains,
    /// 同时开始
    Starts,
    /// 同时结束
    Finishes,
    /// 完全相等
    Equals,
    /// 不可确定（区间代数在不确定度下无解，§14.4）
    Indeterminate,
    /// 未知
    #[default]
    #[serde(other)]
    Unknown,
}

impl TemporalRelationType {
    /// 全部取值（Allen 关系 8 + 不可确定 + 未知，共 10）。
    pub const ALL: [TemporalRelationType; 10] = [
        TemporalRelationType::Unknown,
        TemporalRelationType::Before,
        TemporalRelationType::After,
        TemporalRelationType::Overlaps,
        TemporalRelationType::During,
        TemporalRelationType::Contains,
        TemporalRelationType::Starts,
        TemporalRelationType::Finishes,
        TemporalRelationType::Equals,
        TemporalRelationType::Indeterminate,
    ];
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::{ClockDomainId, CompareOutcome, RawUnit};

    fn ts(value: i64) -> Timestamp {
        Timestamp::from_raw(
            value,
            RawUnit::Millisecond,
            ClockDomainId::host_wall_clock(),
            TimeScale::UnixTime,
        )
    }

    #[test]
    fn clock_and_domain_cardinalities() {
        assert_eq!(ClockType::ALL.len(), 8);
        assert_eq!(ClockDomainType::ALL.len(), 8);
        assert_eq!(TimeScale::ALL.len(), 8);
        assert_eq!(TimeOriginKind::ALL.len(), 6);
        assert_eq!(UncertaintySource::ALL.len(), 7);
        assert_eq!(TemporalRelationType::ALL.len(), 10);
    }

    #[test]
    fn cpu_clocks_are_not_wall_clocks() {
        assert!(ClockType::ThreadCpuClock.measures_cpu_time());
        assert!(!ClockType::MonotonicClock.measures_cpu_time());
        assert!(ClockType::WallClock.can_go_backwards());
        assert!(!ClockType::MonotonicClock.can_go_backwards());
    }

    #[test]
    fn only_relative_domains_need_mapping() {
        assert!(!ClockDomainType::Host.needs_mapping());
        assert!(ClockDomainType::Jvm.needs_mapping());
        assert!(ClockDomainType::Session.needs_mapping());
    }

    #[test]
    fn uncertainty_without_source_is_incoherent() {
        let bad = TimeUncertainty::new(
            Duration::from_nanos(100_000_000),
            UncertaintySource::Unknown,
        );
        assert!(!bad.is_coherent());
        let good = TimeUncertainty::new(
            Duration::from_nanos(100_000_000),
            UncertaintySource::ExpressionPrecision,
        );
        assert!(good.is_coherent());
        assert!(TimeUncertainty::none().is_coherent());
    }

    #[test]
    fn timeline_keeps_four_times_separate() {
        // ADR-002 §9.5-3：事件时间与采集时间不得混淆
        let mut timeline = EventTimeline::event_only(ts(100));
        assert!(!timeline.is_fully_populated());
        assert_eq!(timeline.collection_time, None);
        timeline.collection_time = Some(ts(120));
        timeline.ingestion_time = Some(ts(130));
        timeline.processing_time = Some(ts(140));
        assert!(timeline.is_fully_populated());
        assert!(timeline.collection_is_after_event(None));
    }

    #[test]
    fn missing_collection_time_is_not_backfilled() {
        // §12.6：拿不到就留 None，禁止用事件时间冒名采集时间
        let timeline = EventTimeline::event_only(ts(1));
        assert_eq!(timeline.ingestion_time, None);
        assert!(!timeline.collection_is_after_event(None));
    }

    #[test]
    fn comparability_is_three_valued_not_boolean() {
        assert_eq!(
            ComparableState::from_outcome(CompareOutcome::Comparable(core::cmp::Ordering::Less)),
            ComparableState::Direct
        );
        assert_eq!(
            ComparableState::from_outcome(CompareOutcome::ComparableViaMapping(
                core::cmp::Ordering::Greater
            )),
            ComparableState::Mapped
        );
        let indeterminate = ComparableState::from_outcome(CompareOutcome::Indeterminate(
            IndeterminateReason::UncertaintyOverlap,
        ));
        assert!(!indeterminate.is_comparable());
        assert_eq!(indeterminate.label(), "INDETERMINATE");
    }

    #[test]
    fn indeterminate_pair_keeps_reason() {
        // ADR-002 D3 的负结果：真实数据里 Direct 为 0，模型必须能表达原因而不是退化成布尔
        let a = EventTimeline::event_only(ts(1_700_000_000_000));
        let mut b = EventTimeline::event_only(ts(1_700_000_000_000));
        b.event_time.clock_domain = ClockDomainId::jvm(&crate::kernel::JvmInstanceId::new());
        b.event_time.time_scale = TimeScale::JvmRelative;
        assert_eq!(
            a.comparability_with(&b, None),
            ComparableState::Indeterminate(IndeterminateReason::RelativeWithoutAnchor)
        );
    }

    #[test]
    fn window_validity_and_timezone_rule() {
        let mut window = ObservationWindow::new(ts(20), ts(10), BoundaryType::ClosedOpen);
        assert!(!window.is_valid());
        window.end = ts(30);
        assert!(window.is_valid());

        let wall = ClockMetadata::new(
            ClockDomainId::host_wall_clock(),
            ClockDomainType::Host,
            ClockType::WallClock,
            TimeScale::UnixTime,
        );
        assert_eq!(wall.timezone_offset_seconds, Some(0));
        assert!(wall.is_resolved());

        let mono = ClockMetadata::new(
            ClockDomainId::host_monotonic(),
            ClockDomainType::Host,
            ClockType::MonotonicClock,
            TimeScale::Monotonic,
        );
        assert_eq!(
            mono.timezone_offset_seconds, None,
            "单调钟没有时区语义，不得填 0"
        );
    }

    #[test]
    fn unknown_tags_are_absorbed() {
        assert_eq!(
            serde_json::from_str::<ClockType>("\"HYBRID_CLOCK\"").unwrap(),
            ClockType::WallClockUnknown
        );
        assert_eq!(
            serde_json::from_str::<TemporalRelationType>("\"MEETS\"").unwrap(),
            TemporalRelationType::Unknown
        );
    }
}
