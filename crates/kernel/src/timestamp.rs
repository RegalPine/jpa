//! 时间语义（JPA-02-011 §5）。
//!
//! 字段严格对齐 §5.1：`raw_value / raw_unit / clock_domain / normalized_value /
//! time_scale / precision / uncertainty / provenance`。
//!
//! 关键约束：
//! - 原始值与其单位必须一同保留，转换失败时不得丢弃原始观测（§5.1）；
//! - `normalized_value` 固定以 Unix epoch 为基准、单位为纳秒（JPA-09-003 §8.2 的单位由
//!   `raw_unit` + `time_scale` 标签显式表达，序列化不出现无标签裸整数）；
//! - `compare()` 返回三态：可比较 / 已映射可比较 / 不可确定（§5.4）。

use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::duration::Duration;
use crate::provenance::Provenance;
use crate::quality::QualityState;

/// 原始时间值的单位（JPA-02-011 §5.2，7 值）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RawUnit {
    /// 纳秒
    Nanosecond,
    /// 微秒
    Microsecond,
    /// 毫秒
    Millisecond,
    /// 秒
    Second,
    /// 时钟 tick（需要 tick 周期才能归一化）
    Tick,
    /// 计数器（需要计数频率才能归一化）
    Counter,
    /// 单位未知
    Unknown,
}

impl RawUnit {
    /// 全部取值。
    pub const ALL: [RawUnit; 7] = [
        RawUnit::Nanosecond,
        RawUnit::Microsecond,
        RawUnit::Millisecond,
        RawUnit::Second,
        RawUnit::Tick,
        RawUnit::Counter,
        RawUnit::Unknown,
    ];

    /// 每单位对应的纳秒数；`Tick`/`Counter`/`Unknown` 无法直接换算。
    pub const fn nanos_per_unit(self) -> Option<i64> {
        match self {
            RawUnit::Nanosecond => Some(1),
            RawUnit::Microsecond => Some(1_000),
            RawUnit::Millisecond => Some(1_000_000),
            RawUnit::Second => Some(1_000_000_000),
            RawUnit::Tick | RawUnit::Counter | RawUnit::Unknown => None,
        }
    }

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            RawUnit::Nanosecond => "NANOSECOND",
            RawUnit::Microsecond => "MICROSECOND",
            RawUnit::Millisecond => "MILLISECOND",
            RawUnit::Second => "SECOND",
            RawUnit::Tick => "TICK",
            RawUnit::Counter => "COUNTER",
            RawUnit::Unknown => "UNKNOWN",
        }
    }
}

impl fmt::Display for RawUnit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// 时间尺度（JPA-02-011 §5.3，8 值）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TimeScale {
    /// Unix 时间（有 epoch、有跳秒风险）
    UnixTime,
    /// UTC 墙钟
    Utc,
    /// 系统单调时钟
    Monotonic,
    /// 进程启动相对时间
    ProcessRelative,
    /// JVM 启动相对时间
    JvmRelative,
    /// 会话（采集窗口）相对时间
    SessionRelative,
    /// 来源自定义相对时间
    SourceRelative,
    /// 尺度未知
    Unknown,
}

impl TimeScale {
    /// 全部取值。
    pub const ALL: [TimeScale; 8] = [
        TimeScale::UnixTime,
        TimeScale::Utc,
        TimeScale::Monotonic,
        TimeScale::ProcessRelative,
        TimeScale::JvmRelative,
        TimeScale::SessionRelative,
        TimeScale::SourceRelative,
        TimeScale::Unknown,
    ];

    /// 是否为绝对尺度（可映射到 Unix epoch）。
    pub const fn is_absolute(self) -> bool {
        matches!(self, TimeScale::UnixTime | TimeScale::Utc)
    }

    /// 是否为相对尺度（起点依赖具体对象生命周期）。
    pub const fn is_relative(self) -> bool {
        matches!(
            self,
            TimeScale::ProcessRelative
                | TimeScale::JvmRelative
                | TimeScale::SessionRelative
                | TimeScale::SourceRelative
        )
    }

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            TimeScale::UnixTime => "UNIX_TIME",
            TimeScale::Utc => "UTC",
            TimeScale::Monotonic => "MONOTONIC",
            TimeScale::ProcessRelative => "PROCESS_RELATIVE",
            TimeScale::JvmRelative => "JVM_RELATIVE",
            TimeScale::SessionRelative => "SESSION_RELATIVE",
            TimeScale::SourceRelative => "SOURCE_RELATIVE",
            TimeScale::Unknown => "UNKNOWN",
        }
    }
}

impl fmt::Display for TimeScale {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// 时钟域标识。跨域比较必须先有映射（JPA-02-011 §5.4）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ClockDomainId(String);

impl ClockDomainId {
    /// 由宿主/进程上下文构造。空串归一为 `UNKNOWN`。
    pub fn new(value: impl Into<String>) -> Self {
        let v = value.into();
        if v.trim().is_empty() {
            Self("UNKNOWN".to_string())
        } else {
            Self(v)
        }
    }

    /// 本机墙钟域（绝对时间的默认域）。
    pub fn host_wall_clock() -> Self {
        Self("host:wall-clock".to_string())
    }

    /// 本机单调时钟域。
    pub fn host_monotonic() -> Self {
        Self("host:monotonic".to_string())
    }

    /// 指定 JVM 实例的相对时钟域。
    pub fn jvm(instance: &crate::id::JvmInstanceId) -> Self {
        Self(format!("jvm:{instance}"))
    }

    /// 是否为未知域。
    pub fn is_unknown(&self) -> bool {
        self.0 == "UNKNOWN"
    }

    /// 原始字符串。
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ClockDomainId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for ClockDomainId {
    type Err = std::convert::Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self::new(s))
    }
}

/// 两个时钟域之间的映射（JPA-02-011 §5.4「已映射可比较」的前提）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClockMapping {
    /// 源时钟域
    pub from: ClockDomainId,
    /// 目标时钟域
    pub to: ClockDomainId,
    /// `to = from + offset_ns`
    pub offset_ns: i64,
    /// 映射自身的不确定性
    pub uncertainty: Duration,
    /// 映射的可信度来源
    pub quality: QualityState,
}

impl ClockMapping {
    /// 构造一条映射。
    pub fn new(
        from: ClockDomainId,
        to: ClockDomainId,
        offset_ns: i64,
        uncertainty: Duration,
        quality: QualityState,
    ) -> Self {
        Self {
            from,
            to,
            offset_ns,
            uncertainty,
            quality,
        }
    }

    /// 只有已验证或已观测的映射才允许跨域比较；推断映射必须显式降级为不可确定。
    pub fn is_usable(&self) -> bool {
        matches!(
            self.quality,
            QualityState::Verified | QualityState::Observed
        )
    }

    /// 该映射是否覆盖给定的两个域（任意方向）。
    pub fn covers(&self, a: &ClockDomainId, b: &ClockDomainId) -> bool {
        (self.from == *a && self.to == *b) || (self.from == *b && self.to == *a)
    }

    /// 按映射方向把 `from` 域的纳秒值搬到 `to` 域。
    pub fn apply(&self, value_ns: i64, forward: bool) -> Option<i64> {
        if forward {
            value_ns.checked_add(self.offset_ns)
        } else {
            value_ns.checked_sub(self.offset_ns)
        }
    }
}

/// 无法确定先后关系的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum IndeterminateReason {
    /// 至少一个时间值无法归一化（单位或尺度缺失）
    NotNormalizable,
    /// 时钟域不同且没有可用映射
    NoClockMapping,
    /// 映射存在但可信度不足（推断/冲突）
    MappingNotVerified,
    /// 不确定性区间重叠，无法判定先后
    UncertaintyOverlap,
    /// 相对尺度缺少共同起点
    RelativeWithoutAnchor,
    /// 尺度未知
    UnknownScale,
}

impl IndeterminateReason {
    /// 落库与命令行用的标签串（与本枚举的 serde `SCREAMING_SNAKE_CASE` 标签同源）。
    ///
    /// 与 [`Self::explanation`] 分列：前者是给机器读的定长词，后者是给人读的一句话。
    /// 入口层的取值反查只用本函数，因此「命令行能输入的原因」与「库里能读回的原因」
    /// 不可能分叉。
    pub const fn label(self) -> &'static str {
        match self {
            IndeterminateReason::NotNormalizable => "NOT_NORMALIZABLE",
            IndeterminateReason::NoClockMapping => "NO_CLOCK_MAPPING",
            IndeterminateReason::MappingNotVerified => "MAPPING_NOT_VERIFIED",
            IndeterminateReason::UncertaintyOverlap => "UNCERTAINTY_OVERLAP",
            IndeterminateReason::RelativeWithoutAnchor => "RELATIVE_WITHOUT_ANCHOR",
            IndeterminateReason::UnknownScale => "UNKNOWN_SCALE",
        }
    }

    /// 说明文本，用于 CLI 与报告。
    pub const fn explanation(self) -> &'static str {
        match self {
            IndeterminateReason::NotNormalizable => "原始单位或尺度缺失，无法归一化到共同基准",
            IndeterminateReason::NoClockMapping => "两个时间来自不同时钟域且缺少映射",
            IndeterminateReason::MappingNotVerified => "时钟映射未经观测或验证，比较结果不可信",
            IndeterminateReason::UncertaintyOverlap => "不确定性区间重叠，先后关系不可判定",
            IndeterminateReason::RelativeWithoutAnchor => "相对时间缺少共同锚点",
            IndeterminateReason::UnknownScale => "时间尺度未知",
        }
    }
}

impl fmt::Display for IndeterminateReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.explanation())
    }
}

/// 时间比较三态（JPA-02-011 §5.4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompareOutcome {
    /// 同时钟域/同绝对基准，可直接比较
    Comparable(Ordering),
    /// 借助已验证映射后可比较
    ComparableViaMapping(Ordering),
    /// 不可确定
    Indeterminate(IndeterminateReason),
}

impl CompareOutcome {
    /// 已知先后关系时返回 `Some`。
    pub fn ordering(self) -> Option<Ordering> {
        match self {
            CompareOutcome::Comparable(o) | CompareOutcome::ComparableViaMapping(o) => Some(o),
            CompareOutcome::Indeterminate(_) => None,
        }
    }

    /// 是否不可确定。
    pub fn is_indeterminate(self) -> bool {
        matches!(self, CompareOutcome::Indeterminate(_))
    }

    /// 是否需要借助映射得到结果。
    pub fn used_mapping(self) -> bool {
        matches!(self, CompareOutcome::ComparableViaMapping(_))
    }

    /// 结果标签。
    pub fn label(self) -> &'static str {
        match self {
            CompareOutcome::Comparable(Ordering::Less) => "BEFORE",
            CompareOutcome::Comparable(Ordering::Equal) => "EQUAL",
            CompareOutcome::Comparable(Ordering::Greater) => "AFTER",
            CompareOutcome::ComparableViaMapping(Ordering::Less) => "BEFORE_MAPPED",
            CompareOutcome::ComparableViaMapping(Ordering::Equal) => "EQUAL_MAPPED",
            CompareOutcome::ComparableViaMapping(Ordering::Greater) => "AFTER_MAPPED",
            CompareOutcome::Indeterminate(_) => "INDETERMINATE",
        }
    }
}

impl fmt::Display for CompareOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CompareOutcome::Indeterminate(r) => write!(f, "INDETERMINATE({r})"),
            other => f.write_str(other.label()),
        }
    }
}

/// 一个带完整语义的时间点。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Timestamp {
    /// 原始观测值（未换算）
    pub raw_value: i64,
    /// 原始单位
    pub raw_unit: RawUnit,
    /// 所属时钟域
    pub clock_domain: ClockDomainId,
    /// 归一化值：自 Unix epoch 起纳秒；无法归一化时为 `None`
    pub normalized_value: Option<i64>,
    /// 时间尺度
    pub time_scale: TimeScale,
    /// 表示精度（末位有效值的量级）
    pub precision: Duration,
    /// 不确定性半径
    pub uncertainty: Duration,
    /// 该时间值的来源
    ///
    /// `Box`：`Provenance` 内联会让每个 `Timestamp` 从约 100 字节涨到 648 字节，而
    /// 绝大多数时间点没有来源信息；`UnifiedEvent` / `GcEvent` 等领域对象各自内嵌
    /// 多个 `Timestamp`，十万级事件上差额是几百 MiB。`Box` 对 serde 透明，JSON 形态不变。
    #[serde(default)]
    pub provenance: Option<Box<Provenance>>,
}

impl Timestamp {
    /// 由原始观测构造：尝试按单位归一化，失败保留 `None`。
    pub fn from_raw(
        raw_value: i64,
        raw_unit: RawUnit,
        clock_domain: ClockDomainId,
        time_scale: TimeScale,
    ) -> Self {
        let precision = Duration::from_nanos(raw_unit.nanos_per_unit().unwrap_or(0));
        Self {
            normalized_value: normalize(raw_value, raw_unit, None),
            raw_value,
            raw_unit,
            clock_domain,
            time_scale,
            precision,
            uncertainty: precision,
            provenance: None,
        }
    }

    /// 由 tick/counter 类原始值构造，额外给出每 tick 纳秒数。
    pub fn from_raw_with_tick_rate(
        raw_value: i64,
        raw_unit: RawUnit,
        clock_domain: ClockDomainId,
        time_scale: TimeScale,
        nanos_per_tick: i64,
    ) -> Self {
        let precision = Duration::from_nanos(nanos_per_tick.max(0));
        Self {
            normalized_value: normalize(raw_value, raw_unit, Some(nanos_per_tick)),
            raw_value,
            raw_unit,
            clock_domain,
            time_scale,
            precision,
            uncertainty: precision,
            provenance: None,
        }
    }

    /// 当前墙钟时间（UTC/UNIX_TIME 尺度）。
    pub fn now() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_nanos()).unwrap_or(i64::MAX))
            .unwrap_or(0);
        Self {
            raw_value: nanos,
            raw_unit: RawUnit::Nanosecond,
            clock_domain: ClockDomainId::host_wall_clock(),
            normalized_value: Some(nanos),
            time_scale: TimeScale::Utc,
            precision: Duration::from_nanos(1),
            uncertainty: Duration::ZERO,
            provenance: None,
        }
    }

    /// 由 Unix 毫秒构造（JFR/GC Log 常见的绝对时间戳形态）。
    pub fn from_unix_millis(millis: i64) -> Self {
        Self::from_raw(
            millis,
            RawUnit::Millisecond,
            ClockDomainId::host_wall_clock(),
            TimeScale::UnixTime,
        )
    }

    /// 由 Unix 秒构造。
    pub fn from_unix_seconds(seconds: i64) -> Self {
        Self::from_raw(
            seconds,
            RawUnit::Second,
            ClockDomainId::host_wall_clock(),
            TimeScale::UnixTime,
        )
    }

    /// 由单调时钟纳秒构造（不可归一化到 epoch，保留相对语义）。
    pub fn from_monotonic_nanos(nanos: i64, clock_domain: ClockDomainId) -> Self {
        Self::from_raw(
            nanos,
            RawUnit::Nanosecond,
            clock_domain,
            TimeScale::Monotonic,
        )
    }

    /// 挂上来源信息。
    pub fn with_provenance(mut self, provenance: Provenance) -> Self {
        self.provenance = Some(Box::new(provenance));
        self
    }

    /// 设置不确定性半径。
    pub fn with_uncertainty(mut self, uncertainty: Duration) -> Self {
        self.uncertainty = uncertainty;
        self
    }

    /// 归一化纳秒值（若可得）。
    pub fn normalized_nanos(&self) -> Option<i64> {
        self.normalized_value
    }

    /// Unix 毫秒（若可得且已归一化）。
    pub fn unix_millis(&self) -> Option<i64> {
        self.normalized_value.map(|ns| ns.div_euclid(1_000_000))
    }

    /// 是否已经归一化。
    pub fn is_normalized(&self) -> bool {
        self.normalized_value.is_some()
    }

    /// 不确定性区间 `[value - u, value + u]`（纳秒）。
    pub fn uncertainty_interval(&self) -> Option<(i64, i64)> {
        let value = self.normalized_value?;
        let radius = self.uncertainty.as_nanos();
        Some((value.saturating_sub(radius), value.saturating_add(radius)))
    }

    /// 三态比较（JPA-02-011 §5.4）。
    ///
    /// 判定顺序：
    /// 1. 任一无法归一化 → 不可确定；
    /// 2. 尺度未知 → 不可确定；
    /// 3. 同为绝对尺度（UNIX_TIME/UTC）→ 直接比较，但若不确定性区间重叠则不可确定；
    /// 4. 同时钟域 → 直接比较（同上重叠判定）；
    /// 5. 异时钟域且提供可用映射 → 经映射比较；映射不可信 → 不可确定；
    /// 6. 相对尺度缺少锚点或没有映射 → 不可确定。
    pub fn compare(&self, other: &Timestamp, mapping: Option<&ClockMapping>) -> CompareOutcome {
        let (Some(a), Some(b)) = (self.normalized_value, other.normalized_value) else {
            return CompareOutcome::Indeterminate(IndeterminateReason::NotNormalizable);
        };
        if self.time_scale == TimeScale::Unknown || other.time_scale == TimeScale::Unknown {
            return CompareOutcome::Indeterminate(IndeterminateReason::UnknownScale);
        }

        let same_domain = self.clock_domain == other.clock_domain;
        let both_absolute = self.time_scale.is_absolute() && other.time_scale.is_absolute();

        if same_domain || both_absolute {
            return order_with_uncertainty(a, b, self, other, Duration::ZERO, false);
        }

        if self.time_scale.is_relative() || other.time_scale.is_relative() {
            // 相对尺度必须靠锚点/映射换算
            let Some(mapping) = mapping else {
                return CompareOutcome::Indeterminate(IndeterminateReason::RelativeWithoutAnchor);
            };
            if !mapping.is_usable() {
                return CompareOutcome::Indeterminate(IndeterminateReason::MappingNotVerified);
            }
            if !mapping.covers(&self.clock_domain, &other.clock_domain) {
                return CompareOutcome::Indeterminate(IndeterminateReason::NoClockMapping);
            }
            // forward: self 处于 mapping.from，需搬到 to
            let forward = mapping.from == self.clock_domain;
            let Some(mapped) = mapping.apply(a, forward) else {
                return CompareOutcome::Indeterminate(IndeterminateReason::NotNormalizable);
            };
            return order_with_uncertainty(mapped, b, self, other, mapping.uncertainty, true);
        }

        // 剩余情形：MONOTONIC vs 绝对尺度
        let Some(mapping) = mapping else {
            return CompareOutcome::Indeterminate(IndeterminateReason::NoClockMapping);
        };
        if !mapping.is_usable() {
            return CompareOutcome::Indeterminate(IndeterminateReason::MappingNotVerified);
        }
        if !mapping.covers(&self.clock_domain, &other.clock_domain) {
            return CompareOutcome::Indeterminate(IndeterminateReason::NoClockMapping);
        }
        let forward = mapping.from == self.clock_domain;
        let Some(mapped) = mapping.apply(a, forward) else {
            return CompareOutcome::Indeterminate(IndeterminateReason::NotNormalizable);
        };
        order_with_uncertainty(mapped, b, self, other, mapping.uncertainty, true)
    }
}

/// 按已折算值排序，并用不确定性半径（含映射自身的不确定性）判断是否可判定。
fn order_with_uncertainty(
    a: i64,
    b: i64,
    left: &Timestamp,
    right: &Timestamp,
    mapping_uncertainty: Duration,
    mapped: bool,
) -> CompareOutcome {
    let radius = left
        .uncertainty
        .as_nanos()
        .unsigned_abs()
        .saturating_add(right.uncertainty.as_nanos().unsigned_abs())
        .saturating_add(mapping_uncertainty.as_nanos().unsigned_abs());
    // 用 i128 求差，避免 i64 边界溢出
    let diff = i128::from(a) - i128::from(b);
    // 数值完全相等 → 必判 `Equal`，与不确定性半径无关。
    // 依据：JPA-02-011 §5.4 把「不可确定」限定为三种**可比性**缺失（不同钟域、
    // 无经验证映射、尺度未知），不确定性半径不属于其中之一；而 §5.1 的
    // `uncertainty` 语义是「该观测值与真值的偏差范围」，描述的是单个值自身的
    // 可信度，不是两个值之间先后的模糊带。把「同一数值」判成不可确定，
    // 会让所有闭区间边界判定（有效期、统计窗口起止、span 零时长）系统性失效。
    if diff == 0 {
        return finish(Ordering::Equal, mapped);
    }
    if diff.unsigned_abs() <= u128::from(radius) {
        return CompareOutcome::Indeterminate(IndeterminateReason::UncertaintyOverlap);
    }
    finish(a.cmp(&b), mapped)
}

fn finish(ordering: Ordering, mapped: bool) -> CompareOutcome {
    if mapped {
        CompareOutcome::ComparableViaMapping(ordering)
    } else {
        CompareOutcome::Comparable(ordering)
    }
}

/// 按单位换算为纳秒；`Tick`/`Counter` 需要额外速率，否则返回 `None`。
fn normalize(raw_value: i64, raw_unit: RawUnit, nanos_per_tick: Option<i64>) -> Option<i64> {
    let factor = match raw_unit {
        RawUnit::Tick | RawUnit::Counter => nanos_per_tick?,
        other => other.nanos_per_unit()?,
    };
    raw_value.checked_mul(factor)
}

/// 身份的哈希键。
///
/// `Timestamp` 的 `Eq` 覆盖 `precision / uncertainty / provenance`，但这些字段
/// 是**评价性**的而非**识别性**的：同一观测换个精度标注仍是同一时刻。故 `Hash`
/// 只哈希决定身份的四项（原始值、原始单位、时钟域、时间尺度）加归一化值，
/// 保证 `a == b ⇒ hash(a) == hash(b)`。这样 `Timestamp` 可直接作为
/// ADR-003 身份四元组的组成项参与 `HashMap` 键。
impl std::hash::Hash for Timestamp {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.raw_value.hash(state);
        self.raw_unit.hash(state);
        self.clock_domain.hash(state);
        self.time_scale.hash(state);
        self.normalized_value.hash(state);
    }
}

impl fmt::Display for Timestamp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {}@{} [{}]",
            self.raw_value,
            self.raw_unit.label(),
            self.clock_domain,
            self.time_scale.label()
        )?;
        if let Some(ms) = self.unix_millis() {
            if self.time_scale.is_absolute() {
                write!(f, " unix_ms={ms}")?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provenance::DataLocation;
    use crate::source::{SourceKind, SourceMetadata};

    fn domain(name: &str) -> ClockDomainId {
        ClockDomainId::new(name)
    }

    #[test]
    fn spec_enums_have_required_cardinality() {
        assert_eq!(RawUnit::ALL.len(), 7, "JPA-02-011 §5.2 要求 7 个原始单位");
        assert_eq!(TimeScale::ALL.len(), 8, "JPA-02-011 §5.3 要求 8 个时间尺度");
        assert_eq!(
            RawUnit::Tick.nanos_per_unit(),
            None,
            "tick 不允许被臆造为固定纳秒"
        );
        assert_eq!(RawUnit::Unknown.nanos_per_unit(), None);
        assert!(TimeScale::UnixTime.is_absolute() && TimeScale::Utc.is_absolute());
        assert!(TimeScale::JvmRelative.is_relative());
        assert!(
            !TimeScale::Monotonic.is_absolute() && !TimeScale::Monotonic.is_relative(),
            "单调时钟既非绝对也非相对起点"
        );
    }

    #[test]
    fn unit_conversion_is_exact_and_overflow_safe() {
        let ms = Timestamp::from_unix_millis(1_700_000_000_123);
        assert_eq!(ms.normalized_nanos().unwrap(), 1_700_000_000_123_000_000);
        assert_eq!(ms.unix_millis().unwrap(), 1_700_000_000_123);
        assert_eq!(ms.precision, Duration::from_millis(1).unwrap());

        let s = Timestamp::from_unix_seconds(1_700_000_000);
        assert_eq!(s.normalized_nanos().unwrap(), 1_700_000_000_000_000_000);

        let overflow = Timestamp::from_raw(
            i64::MAX,
            RawUnit::Second,
            domain("test"),
            TimeScale::UnixTime,
        );
        assert!(
            overflow.normalized_value.is_none(),
            "换算溢出必须保留为不可归一化而不是回绕"
        );
        assert_eq!(overflow.raw_value, i64::MAX, "原始观测不得丢失");
    }

    #[test]
    fn tick_and_counter_need_rate() {
        let bare = Timestamp::from_raw(100, RawUnit::Tick, domain("cpu"), TimeScale::Monotonic);
        assert!(!bare.is_normalized());
        let with_rate = Timestamp::from_raw_with_tick_rate(
            100,
            RawUnit::Tick,
            domain("cpu"),
            TimeScale::Monotonic,
            20,
        );
        assert_eq!(with_rate.normalized_nanos().unwrap(), 2000);
        assert_eq!(with_rate.precision, Duration::from_nanos(20));
    }

    #[test]
    fn same_domain_comparison_is_direct() {
        let a = Timestamp::from_unix_millis(1_000);
        let b = Timestamp::from_unix_millis(2_000);
        assert_eq!(
            a.compare(&b, None),
            CompareOutcome::Comparable(Ordering::Less)
        );
        let exact = a.clone().with_uncertainty(Duration::ZERO);
        assert_eq!(
            exact.compare(&exact, None).ordering(),
            Some(Ordering::Equal),
            "零不确定性时同一时刻必须判等"
        );
        // 非零不确定性同样判等：半径表达「与真值的偏差」，不是「先后的模糊带」
        let fuzzy = a
            .clone()
            .with_uncertainty(Duration::from_millis(50).unwrap());
        assert_eq!(
            fuzzy.compare(&fuzzy.clone(), None).ordering(),
            Some(Ordering::Equal),
            "同一数值不得因不确定性半径而变成不可确定，否则闭区间边界全部失效"
        );
        assert!(!fuzzy.compare(&fuzzy.clone(), None).is_indeterminate());
        assert_eq!(
            b.compare(&a, None).label(),
            "AFTER",
            "1000ms 与 2000ms 差值远大于精度"
        );
    }

    #[test]
    fn uncertainty_overlap_is_indeterminate() {
        let a =
            Timestamp::from_unix_millis(1_000).with_uncertainty(Duration::from_millis(50).unwrap());
        let b =
            Timestamp::from_unix_millis(1_010).with_uncertainty(Duration::from_millis(50).unwrap());
        let outcome = a.compare(&b, None);
        assert_eq!(
            outcome,
            CompareOutcome::Indeterminate(IndeterminateReason::UncertaintyOverlap),
            "区间重叠时不得给出先后结论"
        );
        assert!(outcome.is_indeterminate());
        assert_eq!(outcome.ordering(), None);
        assert_eq!(a.uncertainty_interval(), Some((950_000_000, 1_050_000_000)));
    }

    #[test]
    fn cross_domain_needs_verified_mapping() {
        let jvm = Timestamp::from_raw(
            500,
            RawUnit::Millisecond,
            domain("jvm:a"),
            TimeScale::JvmRelative,
        );
        let host = Timestamp::from_unix_millis(1_700_000_000_000);

        // 无映射 → 不可确定
        assert_eq!(
            jvm.compare(&host, None),
            CompareOutcome::Indeterminate(IndeterminateReason::RelativeWithoutAnchor)
        );

        // 推断级映射 → 仍不可确定
        let weak = ClockMapping::new(
            domain("jvm:a"),
            domain("host:wall-clock"),
            1_700_000_000_000_000_000,
            Duration::from_millis(5).unwrap(),
            QualityState::Inferred,
        );
        assert_eq!(
            jvm.compare(&host, Some(&weak)),
            CompareOutcome::Indeterminate(IndeterminateReason::MappingNotVerified)
        );

        // 已验证映射 → 已映射可比较：JVM 启动后 500 ms 晚于启动时刻
        let verified = ClockMapping::new(
            domain("jvm:a"),
            domain("host:wall-clock"),
            1_700_000_000_000_000_000,
            Duration::from_millis(5).unwrap(),
            QualityState::Verified,
        );
        let outcome = jvm.compare(&host, Some(&verified));
        assert!(outcome.used_mapping());
        assert_eq!(outcome.label(), "AFTER_MAPPED");
        assert_eq!(
            outcome,
            CompareOutcome::ComparableViaMapping(Ordering::Greater)
        );

        // 反向映射（to = from + offset，故偏移取负）同样可用
        let reverse = ClockMapping::new(
            domain("host:wall-clock"),
            domain("jvm:a"),
            -1_700_000_000_000_000_000,
            Duration::ZERO,
            QualityState::Observed,
        );
        assert_eq!(
            host.compare(&jvm, Some(&reverse)),
            CompareOutcome::ComparableViaMapping(Ordering::Less),
            "host 时刻即 JVM 起点，应早于启动后 500 ms"
        );
    }

    #[test]
    fn mapping_domain_mismatch_is_rejected() {
        let a = Timestamp::from_raw(1, RawUnit::Second, domain("jvm:a"), TimeScale::JvmRelative);
        let b = Timestamp::from_raw(2, RawUnit::Second, domain("jvm:b"), TimeScale::JvmRelative);
        let unrelated = ClockMapping::new(
            domain("jvm:a"),
            domain("jvm:c"),
            0,
            Duration::ZERO,
            QualityState::Verified,
        );
        assert_eq!(
            a.compare(&b, Some(&unrelated)),
            CompareOutcome::Indeterminate(IndeterminateReason::NoClockMapping),
            "映射必须覆盖两侧时钟域才能生效"
        );
    }

    #[test]
    fn absolute_scales_are_comparable_across_domains() {
        let utc = Timestamp::from_unix_millis(1_000);
        let unix = Timestamp::from_raw(
            2_000,
            RawUnit::Millisecond,
            domain("other-host"),
            TimeScale::UnixTime,
        );
        assert_eq!(
            utc.compare(&unix, None),
            CompareOutcome::Comparable(Ordering::Less),
            "UNIX_TIME 与 UTC 共享 epoch，无需映射"
        );
    }

    #[test]
    fn monotonic_vs_absolute_requires_mapping() {
        let mono = Timestamp::from_monotonic_nanos(1_000, domain("host:monotonic"));
        let wall = Timestamp::from_unix_millis(1_000);
        assert!(!mono.time_scale.is_absolute());
        assert_eq!(
            mono.compare(&wall, None),
            CompareOutcome::Indeterminate(IndeterminateReason::NoClockMapping)
        );
    }

    #[test]
    fn unknown_scale_always_blocks_comparison() {
        let a = Timestamp::from_raw(1, RawUnit::Second, domain("x"), TimeScale::Unknown);
        let b = Timestamp::from_unix_millis(1_000);
        assert_eq!(
            a.compare(&b, None),
            CompareOutcome::Indeterminate(IndeterminateReason::UnknownScale)
        );
    }

    #[test]
    fn serialization_keeps_unit_and_scale_labels() {
        let ts = Timestamp::from_unix_millis(1_700_000_000_123)
            .with_provenance(Provenance::captured(
                SourceMetadata::new(SourceKind::Jfr, "r.jfr"),
                DataLocation::file("r.jfr"),
            ))
            .with_uncertainty(Duration::from_millis(1).unwrap());
        let json = serde_json::to_string(&ts).unwrap();
        assert!(json.contains("\"raw_unit\":\"MILLISECOND\""), "{json}");
        assert!(json.contains("\"time_scale\":\"UNIX_TIME\""), "{json}");
        assert!(
            json.contains("\"clock_domain\":\"host:wall-clock\""),
            "{json}"
        );
        assert!(json.contains("\"uncertainty\""), "{json}");
        let back: Timestamp = serde_json::from_str(&json).unwrap();
        assert_eq!(back, ts);
    }

    #[test]
    fn display_carries_raw_value_with_unit() {
        let ts = Timestamp::from_unix_millis(1_700_000_000_123);
        let text = ts.to_string();
        assert!(text.contains("MILLISECOND"), "{text}");
        assert!(text.contains("UNIX_TIME"), "{text}");
        assert_eq!(
            ClockDomainId::new("  ").as_str(),
            "UNKNOWN",
            "空域归为 UNKNOWN 而不是空串"
        );
        assert!(!ClockDomainId::host_wall_clock().is_unknown());
    }
}
