//! 统一性能数据模型的指标本体（JPA-02-012 §8.2~§8.6、§16.5、§20.1~§20.5、§24.5/§24.6）。
//!
//! P7 Stage 2 建模型（计划 §Stage 2 原文「只建模型，不放采集逻辑」）。采集侧的
//! MBean 归一化在 `collector-jmx::normalizer`（Stage 4），降采样在 `metric_aggregate`
//! 表（Stage 4 `sampling.rs`），本模块**不知道 JMX 的存在**。
//!
//! # 为什么值类型是带标签的枚举而不是 `f64`
//!
//! `JPA-09-003:987/993` 与 §24.10 第 1 条同向：「禁止无语义整数与含义不明裸数值」。
//! 一个 `f64` 同时承载「CPU 纳秒」「堆字节数」「GC 次数」三件事，会让 SQL 侧
//! `value_real` 上的 `AVG` 聚合对 `GC_COUNT` 也返回一个看似合法的数字。因此
//! [`MetricValue`] 的七个变体逐一对应 §20.2，并由 [`MetricDefinition::accepts`]
//! 与 [`MetricValueType`] 建立「定义声明的类型」与「点上实际挂的类型」的一致性
//! 判定——这是结构不变量，不是分析启发式（`lib.rs` 硬约束 1 允许前者、禁止后者）。
//!
//! # ABSENT 不在值域里加第八个变体
//!
//! 「没采到」不是第七种值类型，§20.2 只有七种。缺口的既有承载面是
//! [`QualityState::Unavailable`]（证据质量维度）与 `metric_point` 三张值列同时
//! `NULL`（列维度），P6 已按此口径落库。在此加 `MetricValue::Absent` 会造出
//! 第二个「没数据」的真相，与 `JPA-07-009 §3.4` 冲突。
//!
//! # 保留策略为何不含删除能力
//!
//! [`RetentionPolicy`] 只声明**意图与判定**，删除动作的唯一执行体是
//! `storage::lifecycle::retention`（计划 §Stage 4「复用既有机制、不建第二套清理」）。
//! 名字与 `storage::traits::RetentionPolicy` 相同是计划的字面要求，两者的分工与
//! 偏差登记见 `docs/reports/JPA-P7-入口门禁判定与合规偏差.md` **D-118**；
//! 反证用例是 `tests/enum_cardinality.rs::metric_retention_declares_no_deletion_capability`。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::ids::{MetricId, MetricPointId, MetricSeriesId};
use crate::kernel::{Provenance, QualityState, Timestamp};

// ───────────────────────────── §8.6 指标语义类型 ─────────────────────────────

/// 指标语义类型（JPA-02-012 §8.6，13 值 + `Unknown` 兜底）。
///
/// §8.6 的硬约束是「**必须区分指标名称相同但语义不同的情况**」，原文举的例子是
/// CPU Usage 与 CPU Time 不得共用语义定义。这条为什么不能被读成「只是命名建议」：
/// `collector-jmx` 采到的 `getSystemCpuLoad()` 是**比例**、`getProcessCpuTime()` 是
/// **累计纳秒**，两者若都落 `CPU_UTILIZATION`，Stage 4 的 `RATE` 聚合会对一个本来
/// 就是比率的量求导，产出一条看着正常的假曲线。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MetricSemanticType {
    /// CPU 利用率（比例，无量纲或百分比）
    CpuUtilization,
    /// CPU 时间（累计纳秒/毫秒，单调递增）
    CpuTime,
    /// 内存使用量（含非堆）
    MemoryUsage,
    /// 堆使用量
    HeapUsage,
    /// 元空间使用量
    MetaspaceUsage,
    /// GC 次数（计数型）
    GcCount,
    /// GC 耗时（时长型）
    GcDuration,
    /// 线程数
    ThreadCount,
    /// 锁等待时长
    LockWait,
    /// 请求速率
    RequestRate,
    /// 响应时间
    ResponseTime,
    /// 错误率
    ErrorRate,
    /// 自定义语义（必须同时给出 `name` 与说明，§20.1）
    Custom,
    /// 未确定（§24.10 第 3 条：未知值不得转成零也不得报错）
    #[default]
    #[serde(other)]
    Unknown,
}

impl MetricSemanticType {
    /// §8.6 全list（含 `Unknown`，14 值）。基数由 `tests/enum_cardinality.rs` 钉住。
    pub const ALL: [MetricSemanticType; 14] = [
        MetricSemanticType::CpuUtilization,
        MetricSemanticType::CpuTime,
        MetricSemanticType::MemoryUsage,
        MetricSemanticType::HeapUsage,
        MetricSemanticType::MetaspaceUsage,
        MetricSemanticType::GcCount,
        MetricSemanticType::GcDuration,
        MetricSemanticType::ThreadCount,
        MetricSemanticType::LockWait,
        MetricSemanticType::RequestRate,
        MetricSemanticType::ResponseTime,
        MetricSemanticType::ErrorRate,
        MetricSemanticType::Custom,
        MetricSemanticType::Unknown,
    ];

    /// §8.6 逐字列举的 13 个语义标签（**不含** `Unknown`——它是 `#[serde(other)]`
    /// 的读侧兜底，不是 §8.6 列出的取值）。
    ///
    /// 这里写死一份而不是从 `label()` 现场收集：落库后这些字符串就是检索轴与历史
    /// 数据的一部分，改名是破坏性变更，必须与本表同时改动（`JPA-02-012 §24.10`）。
    pub const SPEC_TAGS: [&'static str; 13] = [
        "CPU_UTILIZATION",
        "CPU_TIME",
        "MEMORY_USAGE",
        "HEAP_USAGE",
        "METASPACE_USAGE",
        "GC_COUNT",
        "GC_DURATION",
        "THREAD_COUNT",
        "LOCK_WAIT",
        "REQUEST_RATE",
        "RESPONSE_TIME",
        "ERROR_RATE",
        "CUSTOM",
    ];

    /// 是否为单调累计量——**这是 §20.4「Counter 不得采用 Gauge 聚合语义」的输入**。
    ///
    /// 判定按语义而非按名字：`GC_DURATION` 是「累计 GC 耗时」时单调，但作为
    /// 「单次 GC 停顿」时不是。因此这里只返回「该语义**是否可能**单调」，
    /// 真正的定性由 [`MetricType`] 承担，本函数不参与结论（避免语义类型越权）。
    pub const fn may_be_monotonic(self) -> bool {
        matches!(
            self,
            MetricSemanticType::CpuTime
                | MetricSemanticType::GcCount
                | MetricSemanticType::GcDuration
                | MetricSemanticType::RequestRate
        )
    }

    /// 规范标签（大写，与 serde 线上契约同源）。
    pub const fn label(self) -> &'static str {
        match self {
            MetricSemanticType::CpuUtilization => "CPU_UTILIZATION",
            MetricSemanticType::CpuTime => "CPU_TIME",
            MetricSemanticType::MemoryUsage => "MEMORY_USAGE",
            MetricSemanticType::HeapUsage => "HEAP_USAGE",
            MetricSemanticType::MetaspaceUsage => "METASPACE_USAGE",
            MetricSemanticType::GcCount => "GC_COUNT",
            MetricSemanticType::GcDuration => "GC_DURATION",
            MetricSemanticType::ThreadCount => "THREAD_COUNT",
            MetricSemanticType::LockWait => "LOCK_WAIT",
            MetricSemanticType::RequestRate => "REQUEST_RATE",
            MetricSemanticType::ResponseTime => "RESPONSE_TIME",
            MetricSemanticType::ErrorRate => "ERROR_RATE",
            MetricSemanticType::Custom => "CUSTOM",
            MetricSemanticType::Unknown => "UNKNOWN",
        }
    }
}

// ───────────────────────────── §8.3 指标类型 ─────────────────────────────

/// 指标类型（JPA-02-012 §8.3，6 值 + `Unknown`）。
///
/// 它决定 §20.4 允许的聚合集合，因此**不能省**：把 `MetricSemanticType` 当成它用
/// 会让「GC 次数」既是 COUNTER 又是 GAUGE（最后一次 GC 的时长是 gauge，累计次数是
/// counter），聚合语义当场失控。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MetricType {
    /// 瞬时值，可任意时刻读取
    Gauge,
    /// 单调递增计数
    Counter,
    /// 分桶分布
    Histogram,
    /// 预聚合摘要（count/sum/分位）
    Summary,
    /// 已求导的速率
    Rate,
    /// 由其它指标推导得出（§20.5 要求六项必录）
    Derived,
    /// 未确定：不得据此选聚合语义
    #[default]
    #[serde(other)]
    Unknown,
}

impl MetricType {
    /// §8.3 全 list（7 值）。
    pub const ALL: [MetricType; 7] = [
        MetricType::Gauge,
        MetricType::Counter,
        MetricType::Histogram,
        MetricType::Summary,
        MetricType::Rate,
        MetricType::Derived,
        MetricType::Unknown,
    ];

    /// §8.3 列举的 6 个类型标签（不含兜底）。
    pub const SPEC_TAGS: [&'static str; 6] = [
        "GAUGE",
        "COUNTER",
        "HISTOGRAM",
        "SUMMARY",
        "RATE",
        "DERIVED",
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            MetricType::Gauge => "GAUGE",
            MetricType::Counter => "COUNTER",
            MetricType::Histogram => "HISTOGRAM",
            MetricType::Summary => "SUMMARY",
            MetricType::Rate => "RATE",
            MetricType::Derived => "DERIVED",
            MetricType::Unknown => "UNKNOWN",
        }
    }
}

// ───────────────────────────── §20.4 聚合语义 ─────────────────────────────

/// 聚合方式（JPA-02-012 §20.4，13 值 + `Unknown`）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AggregationType {
    /// 求和
    Sum,
    /// 均值
    Avg,
    /// 最小值
    Min,
    /// 最大值
    Max,
    /// 计数
    Count,
    /// 求导速率
    Rate,
    /// 中位数
    P50,
    /// 90 分位
    P90,
    /// 95 分位
    P95,
    /// 99 分位
    P99,
    /// 保留分桶
    Histogram,
    /// 取末值
    Last,
    /// 取差分（Counter 跨窗口的正确用法）
    Delta,
    /// 未声明：按「不可判定」处理，不得兜底成 `Avg`
    #[default]
    #[serde(other)]
    Unknown,
}

impl AggregationType {
    /// §20.4 全 list（14 值）。
    pub const ALL: [AggregationType; 14] = [
        AggregationType::Sum,
        AggregationType::Avg,
        AggregationType::Min,
        AggregationType::Max,
        AggregationType::Count,
        AggregationType::Rate,
        AggregationType::P50,
        AggregationType::P90,
        AggregationType::P95,
        AggregationType::P99,
        AggregationType::Histogram,
        AggregationType::Last,
        AggregationType::Delta,
        AggregationType::Unknown,
    ];

    /// §20.4 列举的 13 个聚合语义（不含兜底）。
    pub const SPEC_TAGS: [&'static str; 13] = [
        "SUM",
        "AVG",
        "MIN",
        "MAX",
        "COUNT",
        "RATE",
        "P50",
        "P90",
        "P95",
        "P99",
        "HISTOGRAM",
        "LAST",
        "DELTA",
    ];

    /// 是否属于「Gauge 类聚合」——对单调累计量直接取这些值会抹掉累计信息。
    ///
    /// `Min`/`Max`/`Last` 对 Counter 是有意义的（区间起止），故**不在**本集合内；
    /// 真正会出问题的是把累计量当瞬时量做集中趋势/离散趋势统计（均值与分位数）。
    pub const fn is_gauge_style(self) -> bool {
        matches!(
            self,
            AggregationType::Avg
                | AggregationType::P50
                | AggregationType::P90
                | AggregationType::P95
                | AggregationType::P99
        )
    }

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            AggregationType::Sum => "SUM",
            AggregationType::Avg => "AVG",
            AggregationType::Min => "MIN",
            AggregationType::Max => "MAX",
            AggregationType::Count => "COUNT",
            AggregationType::Rate => "RATE",
            AggregationType::P50 => "P50",
            AggregationType::P90 => "P90",
            AggregationType::P95 => "P95",
            AggregationType::P99 => "P99",
            AggregationType::Histogram => "HISTOGRAM",
            AggregationType::Last => "LAST",
            AggregationType::Delta => "DELTA",
            AggregationType::Unknown => "UNKNOWN",
        }
    }
}

/// §20.4 的兼容性判定：`(指标类型, 聚合方式) → Option<bool>`。
///
/// **返回三态而不是布尔**，原因是 §20.4 只举了一个反例（「Counter 不能直接采用
/// Gauge 的聚合语义」），没有给出正向全集。若这里返回 `bool`，`Unknown` 指标类型
/// 就必须被断言成「兼容」或「不兼容」之一，而那两种断言都会让 Stage 4 拿到一个
/// 无依据的绿灯。`None` 表示「规范未覆盖，不得据此放行也不得据此拒绝」，
/// 调用方必须显式处理（P6 的三态纪律同源）。
#[must_use]
pub fn aggregation_compatible(
    metric_type: MetricType,
    aggregation: AggregationType,
) -> Option<bool> {
    use AggregationType as A;
    use MetricType as T;
    match (metric_type, aggregation) {
        // 任一维未声明 ⇒ 不可判定。**放在最前**是为了堵住后续所有 `_` 分支
        // 把 `Unknown` 当成「默认兼容」的后路：一个类型未知的指标不能因为
        // 没人写过它就获得绿灯。
        (T::Unknown, _) | (_, A::Unknown) => None,
        // §20.4 原文点名的禁止项。**写成显式模式列而不是 `if a.is_gauge_style()` 守卫**：
        // 守卫会让编译器无法证明穷尽，于是「新加一个分位聚合」时这里不会报错，
        // 而是默默落到后面的兼容分支——那正是本节要禁止的错。
        (T::Counter, A::Avg | A::P50 | A::P90 | A::P95 | A::P99) => Some(false),
        // Counter 的正路是差分与求和；Min/Max/Last/Count 对累计量同样合法。
        (T::Counter, A::Delta | A::Sum | A::Rate | A::Min | A::Max | A::Last | A::Count) => {
            Some(true)
        }
        // Counter 上做分桶聚合：累计量本身没有分布形状，规范未覆盖，判不可判定。
        (T::Counter, A::Histogram) => None,
        // Gauge 取 DELTA 会把「瞬时值」当成「累计量」求导，属于同一禁止项的反向。
        (T::Gauge, A::Delta) => Some(false),
        (T::Gauge, _) => Some(true),
        // 分桶分布不能再用标位分位聚合替代它自己的桶（会双重聚合）。
        (T::Histogram, A::P50 | A::P90 | A::P95 | A::P99 | A::Avg) => Some(false),
        (T::Histogram, _) => Some(true),
        // SUMMARY 已在源头聚合过，再 SUM/AVG 是对「已聚合值」二次聚合。
        (T::Summary, A::Sum | A::Avg) => Some(false),
        (T::Summary, _) => Some(true),
        // RATE 本身是导数，对它再 RATE 是二阶导，规范未授权。
        (T::Rate, A::Rate | A::Delta) => Some(false),
        (T::Rate, _) => Some(true),
        // DERIVED 的聚合合法性取决于它的输入指标，本层拿不到，故不可判定。
        (T::Derived, _) => None,
    }
}

// ───────────────────────────── §20.2 指标值 ─────────────────────────────

/// 定点小数（§20.2 `Decimal`）。
///
/// 用「未缩放整数 + 标度」而不是 `f64`：`f64` 无法精确表示 0.1，而错误率、
/// 占比这类会被报告原文打印的数字必须原样往返。`1e18` 级别的堆字节数也在
/// `i128` 范围内留了余量。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct DecimalValue {
    /// 未缩放整数值
    pub unscaled: i128,
    /// 小数位数（`value = unscaled / 10^scale`）
    pub scale: u32,
}

impl DecimalValue {
    /// 构造一个定点值。
    #[must_use]
    pub const fn new(unscaled: i128, scale: u32) -> Self {
        Self { unscaled, scale }
    }
}

/// 直方图桶（§20.2 `Histogram` 的组成）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistogramBucket {
    /// 桶上界（含）
    pub upper_bound: f64,
    /// 落入本桶的样本数
    pub count: u64,
}

/// 分桶分布值（§20.2 `Histogram`）。
///
/// `bucket_boundaries_declared` 是刻意保留的显式字段而不是靠 `buckets.is_empty()`
/// 推断：空桶列表既可能是「确实一个样本都没有」，也可能是「来源没给桶边界」，
/// 前者可以对外报 0，后者只能报缺口。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct HistogramValue {
    /// 桶（按上界升序）
    pub buckets: Vec<HistogramBucket>,
    /// 样本总数
    pub count: u64,
    /// 样本和
    pub sum: f64,
    /// 来源是否声明了桶边界
    pub bucket_boundaries_declared: bool,
}

/// 分位点（§20.2 `Distribution` 的组成）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct QuantileValue {
    /// 分位秩（0.0~1.0）
    pub quantile: f64,
    /// 该分位的取值
    pub value: f64,
}

/// 预聚合分布值（§20.2 `Distribution`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct DistributionValue {
    /// 样本数
    pub count: u64,
    /// 最小值
    pub min: f64,
    /// 最大值
    pub max: f64,
    /// 算术均值
    pub mean: f64,
    /// 分位点列表
    pub quantiles: Vec<QuantileValue>,
}

/// 指标值（JPA-02-012 §20.2，七种一一对应）。
///
/// `Structured` 复用 [`crate::event::AttributeValue`] 而不是 `serde_json::Value`：
/// §24.10 第 8 条明禁「用 `serde_json::Value` 取代核心领域类型」，而 `AttributeValue`
/// 已经解决了同一问题（整数/浮点/时长必须带单位标签）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum MetricValue {
    /// 有符号整数
    Integer(i64),
    /// 无符号整数
    Unsigned(u64),
    /// 浮点
    Floating(f64),
    /// 定点小数
    Decimal(DecimalValue),
    /// 分桶分布
    Histogram(HistogramValue),
    /// 预聚合分布
    Distribution(DistributionValue),
    /// 结构化的复合值
    Structured(Vec<(String, crate::event::AttributeValue)>),
}

impl MetricValue {
    /// 本值的类型标签——[`MetricDefinition::accepts`] 的输入。
    ///
    /// 由值反推标签而不是让调用方同时传标签，是为了堵住「声明 INTEGER 却塞了
    /// `Floating`」这一类只在写侧可见、读侧无法察觉的错配。
    #[must_use]
    pub const fn type_tag(&self) -> MetricValueType {
        match self {
            MetricValue::Integer(_) => MetricValueType::Integer,
            MetricValue::Unsigned(_) => MetricValueType::UnsignedInteger,
            MetricValue::Floating(_) => MetricValueType::FloatingPoint,
            MetricValue::Decimal(_) => MetricValueType::Decimal,
            MetricValue::Histogram(_) => MetricValueType::Histogram,
            MetricValue::Distribution(_) => MetricValueType::Distribution,
            MetricValue::Structured(_) => MetricValueType::StructuredValue,
        }
    }

    /// 可精确落进 `metric_point.value_integer` 的整数（含溢出校验）。
    #[must_use]
    pub fn as_integer(&self) -> Option<i64> {
        match self {
            MetricValue::Integer(v) => Some(*v),
            // u64 超过 i64::MAX 时不裁剪也不强转：宁可落 NULL 也不写一个假数字。
            MetricValue::Unsigned(v) => i64::try_from(*v).ok(),
            _ => None,
        }
    }

    /// 可无损读回的浮点近似（仅用于展示与聚合列，不得回写为原值）。
    #[must_use]
    pub fn as_floating(&self) -> Option<f64> {
        match self {
            MetricValue::Integer(v) => Some(*v as f64),
            MetricValue::Unsigned(v) => Some(*v as f64),
            MetricValue::Floating(v) => Some(*v),
            MetricValue::Decimal(v) => Some(v.unscaled as f64 / 10f64.powi(v.scale as i32)),
            MetricValue::Distribution(d) if d.count > 0 => Some(d.mean),
            _ => None,
        }
    }
}

/// 指标值类型标签（§20.2 七种 + `Unknown`）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MetricValueType {
    /// 有符号整数
    Integer,
    /// 无符号整数
    UnsignedInteger,
    /// 浮点
    FloatingPoint,
    /// 定点小数
    Decimal,
    /// 分桶分布
    Histogram,
    /// 预聚合分布
    Distribution,
    /// 复合结构值
    StructuredValue,
    /// 未声明
    #[default]
    #[serde(other)]
    Unknown,
}

impl MetricValueType {
    /// §20.2 全 list（8 值）。
    pub const ALL: [MetricValueType; 8] = [
        MetricValueType::Integer,
        MetricValueType::UnsignedInteger,
        MetricValueType::FloatingPoint,
        MetricValueType::Decimal,
        MetricValueType::Histogram,
        MetricValueType::Distribution,
        MetricValueType::StructuredValue,
        MetricValueType::Unknown,
    ];

    /// §20.2 列举的 7 种值类型（不含兜底）。
    pub const SPEC_TAGS: [&'static str; 7] = [
        "INTEGER",
        "UNSIGNED_INTEGER",
        "FLOATING_POINT",
        "DECIMAL",
        "HISTOGRAM",
        "DISTRIBUTION",
        "STRUCTURED_VALUE",
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            MetricValueType::Integer => "INTEGER",
            MetricValueType::UnsignedInteger => "UNSIGNED_INTEGER",
            MetricValueType::FloatingPoint => "FLOATING_POINT",
            MetricValueType::Decimal => "DECIMAL",
            MetricValueType::Histogram => "HISTOGRAM",
            MetricValueType::Distribution => "DISTRIBUTION",
            MetricValueType::StructuredValue => "STRUCTURED_VALUE",
            MetricValueType::Unknown => "UNKNOWN",
        }
    }
}

// ───────────────────────────── §20.3 单位系统 ─────────────────────────────

/// 单位所属量纲（§20.3 的六个分组）。
///
/// 单独立一枚类型而不是从 [`MetricUnit`] 名字猜，是为了让「跨单位换算」有可判据：
/// `SECOND` 与 `NANOSECOND` 可换算，`SECOND` 与 `COUNT` **绝不可**换算，
/// 而这个区分只能落在类型上。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MetricUnitDimension {
    /// 时间
    Time,
    /// 字节
    Bytes,
    /// CPU（纳秒/毫秒/核数/百分比的混合族，§20.3 单列一组）
    Cpu,
    /// 数量
    Count,
    /// 速率
    Rate,
    /// 比例
    Ratio,
    /// 未确定
    #[default]
    #[serde(other)]
    Unknown,
}

impl MetricUnitDimension {
    /// §20.3 的六个量纲分组 + 兜底（7 值）。
    pub const ALL: [MetricUnitDimension; 7] = [
        MetricUnitDimension::Time,
        MetricUnitDimension::Bytes,
        MetricUnitDimension::Cpu,
        MetricUnitDimension::Count,
        MetricUnitDimension::Rate,
        MetricUnitDimension::Ratio,
        MetricUnitDimension::Unknown,
    ];

    /// §20.3 列举的六个量纲（不含兜底）。
    pub const SPEC_TAGS: [&'static str; 6] = ["TIME", "BYTES", "CPU", "COUNT", "RATE", "RATIO"];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            MetricUnitDimension::Time => "TIME",
            MetricUnitDimension::Bytes => "BYTES",
            MetricUnitDimension::Cpu => "CPU",
            MetricUnitDimension::Count => "COUNT",
            MetricUnitDimension::Rate => "RATE",
            MetricUnitDimension::Ratio => "RATIO",
            MetricUnitDimension::Unknown => "UNKNOWN",
        }
    }
}

/// 指标单位（JPA-02-012 §20.3）。
///
/// §20.3 末句「内部存储应尽量保留精确整数值，展示层再转换为易读单位」是本类型的
/// 存在前提：**存储侧不做单位换算**，`MetricUnit` 只是对已存数字的解释标签。
/// 换算若发生在这一层，`value_integer` 里存的原始纳秒就永久丢失了。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MetricUnit {
    /// 纳秒
    Nanosecond,
    /// 微秒
    Microsecond,
    /// 毫秒
    Millisecond,
    /// 秒
    Second,
    /// 字节
    Byte,
    /// KiB（1024 字节，§20.3 用二进制前缀）
    Kibibyte,
    /// MiB
    Mebibyte,
    /// GiB
    Gibibyte,
    /// CPU 核数
    CpuCore,
    /// 百分比
    Percentage,
    /// 个数
    Count,
    /// 每秒
    PerSecond,
    /// 无量纲比例（0.0~1.0）
    Ratio,
    /// 未确定：报告必须把它打印成「单位未知」而不是省略
    #[default]
    #[serde(other)]
    Unknown,
}

impl MetricUnit {
    /// §20.3 全 list（14 值）。
    pub const ALL: [MetricUnit; 14] = [
        MetricUnit::Nanosecond,
        MetricUnit::Microsecond,
        MetricUnit::Millisecond,
        MetricUnit::Second,
        MetricUnit::Byte,
        MetricUnit::Kibibyte,
        MetricUnit::Mebibyte,
        MetricUnit::Gibibyte,
        MetricUnit::CpuCore,
        MetricUnit::Percentage,
        MetricUnit::Count,
        MetricUnit::PerSecond,
        MetricUnit::Ratio,
        MetricUnit::Unknown,
    ];

    /// §20.3 单位系统能落到**枚举变体**上的 13 个标签（不含兜底）。
    ///
    /// §20.3 原文是按量纲分组列举的（时间/字节/CPU/数量/速率/比例），且 `ns`、`ms`
    /// 在「时间」与「CPU」两组里重复出现——本表列的是**去重后的变体标签**，
    /// 分组关系由 [`MetricUnitDimension`] 承载。写这张表时若漏掉一个变体，
    /// `locked!` 会因为「ALL 比规范恰多一个」不成立而当场判红。
    pub const SPEC_TAGS: [&'static str; 13] = [
        "NANOSECOND",
        "MICROSECOND",
        "MILLISECOND",
        "SECOND",
        "BYTE",
        "KIBIBYTE",
        "MEBIBYTE",
        "GIBIBYTE",
        "CPU_CORE",
        "PERCENTAGE",
        "COUNT",
        "PER_SECOND",
        "RATIO",
    ];

    /// 所属量纲。
    #[must_use]
    pub const fn dimension(self) -> MetricUnitDimension {
        match self {
            MetricUnit::Nanosecond
            | MetricUnit::Microsecond
            | MetricUnit::Millisecond
            | MetricUnit::Second => MetricUnitDimension::Time,
            MetricUnit::Byte
            | MetricUnit::Kibibyte
            | MetricUnit::Mebibyte
            | MetricUnit::Gibibyte => MetricUnitDimension::Bytes,
            MetricUnit::CpuCore => MetricUnitDimension::Cpu,
            MetricUnit::Count => MetricUnitDimension::Count,
            MetricUnit::PerSecond => MetricUnitDimension::Rate,
            MetricUnit::Percentage | MetricUnit::Ratio => MetricUnitDimension::Ratio,
            MetricUnit::Unknown => MetricUnitDimension::Unknown,
        }
    }

    /// 两单位是否同量纲（可换算的前提，不是换算本身）。
    ///
    /// 不是 `const fn`：`PartialEq` 在 const 上下文不可调用，且这里刻意要求
    /// 「两边量纲都已知」，`Unknown` 与任何单位（包括它自己）都判 `false`。
    #[must_use]
    pub fn same_dimension(self, other: MetricUnit) -> bool {
        let dimension = self.dimension();
        dimension != MetricUnitDimension::Unknown && dimension == other.dimension()
    }

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            MetricUnit::Nanosecond => "ns",
            MetricUnit::Microsecond => "us",
            MetricUnit::Millisecond => "ms",
            MetricUnit::Second => "s",
            MetricUnit::Byte => "B",
            MetricUnit::Kibibyte => "KiB",
            MetricUnit::Mebibyte => "MiB",
            MetricUnit::Gibibyte => "GiB",
            MetricUnit::CpuCore => "CPU_CORE",
            MetricUnit::Percentage => "PERCENTAGE",
            MetricUnit::Count => "COUNT",
            MetricUnit::PerSecond => "PER_SECOND",
            MetricUnit::Ratio => "RATIO",
            MetricUnit::Unknown => "UNKNOWN",
        }
    }
}

// ───────────────────────────── 定义作用域与采样方式 ─────────────────────────────

/// 指标作用域（JPA-02-012 §24.5 `scope`）。
///
/// `Cluster` 保留而不删，是因为 P7 只做单机、但 `metric_definition` 表自 P2 起
/// 就可能有该取值的历史数据；`#[serde(other)]` 兜到 `Unknown` 而不是报错，符合
/// §24.10 第 3 条「不允许未知值默认转成零」。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum MetricScope {
    /// 进程级
    Process,
    /// JVM 实例级
    Jvm,
    /// 线程级
    Thread,
    /// 内存池 / 代级
    MemoryPool,
    /// 类 / 方法级
    Code,
    /// 主机级
    Host,
    /// 容器级
    Container,
    /// 集群级
    Cluster,
    /// 未确定
    #[default]
    #[serde(other)]
    Unknown,
}

impl MetricScope {
    /// 全 list（9 值）。
    pub const ALL: [MetricScope; 9] = [
        MetricScope::Process,
        MetricScope::Jvm,
        MetricScope::Thread,
        MetricScope::MemoryPool,
        MetricScope::Code,
        MetricScope::Host,
        MetricScope::Container,
        MetricScope::Cluster,
        MetricScope::Unknown,
    ];

    /// 作用域标签（不含兜底）。
    ///
    /// §24.5 只写了字段名 `scope: MetricScope` 而没有列举取值，因此这 8 项是
    /// **本层建模**的结论而不是规范逐字清单；但 `Cluster` 一项确实来自 §24.5 之外
    /// 的口径（P7 只做单机、历史数据可能已写入该标签），所以本表的作用是把
    /// 已经落盘的标签冻结住，防止改名让旧数据集读不出来。
    pub const SPEC_TAGS: [&'static str; 8] = [
        "PROCESS",
        "JVM",
        "THREAD",
        "MEMORY_POOL",
        "CODE",
        "HOST",
        "CONTAINER",
        "CLUSTER",
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            MetricScope::Process => "PROCESS",
            MetricScope::Jvm => "JVM",
            MetricScope::Thread => "THREAD",
            MetricScope::MemoryPool => "MEMORY_POOL",
            MetricScope::Code => "CODE",
            MetricScope::Host => "HOST",
            MetricScope::Container => "CONTAINER",
            MetricScope::Cluster => "CLUSTER",
            MetricScope::Unknown => "UNKNOWN",
        }
    }
}

/// 采样方式（§20.1「Sampling Method」必录项的承载面）。
///
/// 这一项为什么不能省成一句注释：POC-14 的开销画像要求「同一指标在不同采样
/// 频率下不可直接比较」（`JPA-09-004 §17.4` 八项原则第 3 条「固定参数」）。
/// 采样方式落进定义，才让两份数据的可比性可判。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SamplingMethod {
    /// 定时轮询（JMX 固定间隔）
    PeriodicPoll,
    /// 事件驱动
    EventDriven,
    /// 采样器（JFR `jdk.ExecutionSample` 一类）
    Sampler,
    /// 拉取式接收（OTLP 推送进来后按到达计）
    Push,
    /// 一次性快照
    OnDemand,
    /// 由其它指标推导
    Derived,
    /// 未声明：开销画像不得引用该指标
    #[default]
    #[serde(other)]
    Unknown,
}

impl SamplingMethod {
    /// 全 list（7 值）。
    pub const ALL: [SamplingMethod; 7] = [
        SamplingMethod::PeriodicPoll,
        SamplingMethod::EventDriven,
        SamplingMethod::Sampler,
        SamplingMethod::Push,
        SamplingMethod::OnDemand,
        SamplingMethod::Derived,
        SamplingMethod::Unknown,
    ];

    /// 采样方式标签（不含兜底）。
    ///
    /// §20.1 只把 `Sampling Method` 列为**必录项**而未列举取值，故本表是本层
    /// 定名后落盘的契约：POC-14 的可比性判定按这些标签分组，改名等于把两份
    /// 开销画像的分组键换掉。
    pub const SPEC_TAGS: [&'static str; 6] = [
        "PERIODIC_POLL",
        "EVENT_DRIVEN",
        "SAMPLER",
        "PUSH",
        "ON_DEMAND",
        "DERIVED",
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            SamplingMethod::PeriodicPoll => "PERIODIC_POLL",
            SamplingMethod::EventDriven => "EVENT_DRIVEN",
            SamplingMethod::Sampler => "SAMPLER",
            SamplingMethod::Push => "PUSH",
            SamplingMethod::OnDemand => "ON_DEMAND",
            SamplingMethod::Derived => "DERIVED",
            SamplingMethod::Unknown => "UNKNOWN",
        }
    }
}

// ───────────────────────────── §24.5 / §8.2 指标定义 ─────────────────────────────

/// 指标定义（JPA-02-012 §24.5 结构体逐字 + §8.2 属性清单 + §20.1 九项必录）。
///
/// §24.5 给的是 8 字段骨架，§8.2 多列了 `metric_type` 与 `attributes`，
/// §20.1 再多列 `Sampling Method` 与 `Source Compatibility`。**采并集而不是取交集**：
/// 少一个必录项就是违反 §20.1，而 §24.5 的骨架里没有的字段并不等于规范不要求。
/// 全部字段都是 `Option` 之外的必填或语义明确的可选，没有「用默认值冒充已知」。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetricDefinition {
    /// 指标身份（§24.5 `id`，复用既有 [`MetricId`]，不另建 `MetricDefinitionId`）
    pub id: MetricId,
    /// 指标名（§20.1 第 1 项）
    pub name: String,
    /// 说明（§20.1 第 2 项）
    pub description: Option<String>,
    /// 语义类型（§20.1 第 4 项、§8.6）
    pub semantic_type: MetricSemanticType,
    /// 指标类型（§8.3，决定 §20.4 允许的聚合集合）
    pub metric_type: MetricType,
    /// 值类型（§20.1 第 5 项、§20.2）
    pub value_type: MetricValueType,
    /// 单位（§20.1 第 3 项、§20.3）
    pub unit: MetricUnit,
    /// 允许的聚合语义（§20.1 第 6 项、§20.4；**空列表表示未声明**，不是「全部允许」）
    pub aggregation: Vec<AggregationType>,
    /// 作用域（§20.1 第 7 项、§24.5 `scope`）
    pub scope: MetricScope,
    /// 采样方式（§20.1 第 8 项）
    pub sampling_method: SamplingMethod,
    /// 来源兼容性（§20.1 第 9 项）：声明该定义在哪些 JVM/来源上可采
    pub source_compatibility: Vec<String>,
    /// 附加属性（§8.2 最后一项）
    pub attributes: BTreeMap<String, String>,
    /// 序列化契约版本
    pub schema_version: crate::kernel::VersionInfo,
}

impl MetricDefinition {
    /// 新建一条定义，落在当前契约版本上。
    ///
    /// `aggregation` 由调用方给出，本构造函数**不校验它与 `metric_type` 是否兼容**：
    /// 校验发生在 [`MetricDefinition::invalid_aggregations`]，因为写侧需要拒绝、
    /// 读侧（历史数据）需要能检出并披露，两者都要用到同一份判定而不能各写一遍。
    #[must_use]
    pub fn new(
        name: impl Into<String>,
        semantic_type: MetricSemanticType,
        metric_type: MetricType,
        value_type: MetricValueType,
        unit: MetricUnit,
        scope: MetricScope,
    ) -> Self {
        Self {
            id: MetricId::new(),
            name: name.into(),
            description: None,
            semantic_type,
            metric_type,
            value_type,
            unit,
            aggregation: Vec::new(),
            scope,
            sampling_method: SamplingMethod::Unknown,
            source_compatibility: Vec::new(),
            attributes: BTreeMap::new(),
            schema_version: crate::schema_version(),
        }
    }

    /// 声明允许某聚合方式。
    pub fn with_aggregation(&mut self, aggregation: AggregationType) -> &mut Self {
        if !self.aggregation.contains(&aggregation) {
            self.aggregation.push(aggregation);
        }
        self
    }

    /// 声明采样方式。
    pub fn with_sampling(&mut self, method: SamplingMethod) -> &mut Self {
        self.sampling_method = method;
        self
    }

    /// 本定义中与 `metric_type` 冲突的聚合项（§20.4 禁止项点名）。
    ///
    /// 返回违规清单而不是布尔：报告要写清「哪几项不合规」才能让人改得动，
    /// 只说「定义不合法」等于把定位工作推给读者。
    #[must_use]
    pub fn invalid_aggregations(&self) -> Vec<AggregationType> {
        self.aggregation
            .iter()
            .copied()
            .filter(|a| aggregation_compatible(self.metric_type, *a) == Some(false))
            .collect()
    }

    /// 该值是否符合定义声明的 `value_type`（§20.1 第 5 项的落库前置判定）。
    ///
    /// `Unknown` 声明一律判 `false`：宁可拒绝写入并要求补齐定义，也不要一条
    /// 「类型未知」的点混进按类型检索的列里。
    #[must_use]
    pub fn accepts(&self, value: &MetricValue) -> bool {
        self.value_type == value.type_tag()
    }
}

// ───────────────────────────── §8.4 / §24.6 指标点 ─────────────────────────────

/// 目标 JVM 归属的**约定维度键**（`metric_point.jvm_instance_id` 列的唯一来源）。
///
/// 为什么不直接给 [`MetricPoint`] 加一个 `jvm_instance_id` 字段：§8.4 把该类型的
/// 属性**穷举**为七项（`point_id`/`metric_id`/`timestamp`/`value`/`attributes`/
/// `quality`/`provenance`），而 §8.5 明写「相同维度 = 相同序列」——目标实例在
/// 指标语义模型里**就是一个维度**（OTel 的 `service.instance.id` 同位）。把它
/// 提升成第 8 个结构字段会让「哪些维度参与序列身份」出现两处答案。已登记 **D-123**。
///
/// 常量住在 `domain` 而不是 `data-access`：写侧（Stage 4 的 `normalizer.rs`）与
/// 读侧（落库映射）必须共用同一个键名，否则列会静默落 NULL。
pub const JVM_INSTANCE_ID_ATTRIBUTE: &str = "jvm_instance_id";

/// 指标点（JPA-02-012 §8.4 七属性 + §24.6 结构体逐字）。
///
/// §24.6 写 `id`、§8.4 写 `point_id`，**取 §8.4 的名字**：`metric_point` 表的
/// 主键列就叫 `metric_id` + 时间，点自身身份在字段名上必须与指标身份区分开，
/// 否则 `promoted()` 里两者会撞列（该文件的注释已钉住「列名必须与 `TableSpec`
/// 严格同名」）。
///
/// `quality` 取 [`QualityState`] 而不是新造 `DataQuality`：§24.6 的 `DataQuality`
/// 在本仓已由 `capability.rs:28` 的「类型别名而不是第二套同语义枚举」裁定为
/// 复用 `kernel::QualityState`，`metric_point.quality_state` 列名也据此而来。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetricPoint {
    /// 点身份（§8.4 `point_id`）
    pub point_id: MetricPointId,
    /// 所属指标定义（§8.4 `metric_id`）
    pub metric_id: MetricId,
    /// 观测时刻（§8.4 `timestamp`；与 `provenance.collected_at` 分离，JPA-02-011 §5.4）
    pub timestamp: Timestamp,
    /// 带类型的值（§8.4 `value`、§20.2）
    pub value: MetricValue,
    /// 维度属性（§8.4 `attributes`、§24.6 `BTreeMap<String, String>`）
    ///
    /// 用 `BTreeMap` 而不是 `Vec<(k,v)>`：§24.6 字面就是 `BTreeMap`，且有序性
    /// 让「同一组维度产生同一序列身份」可判，不依赖插入顺序。
    pub attributes: BTreeMap<String, String>,
    /// 证据质量（§8.4 `quality`、§24.6 `quality`）
    pub quality: QualityState,
    /// 出处（§8.4 `provenance`、§24.6 `provenance`）
    pub provenance: Provenance,
    /// 序列化契约版本
    pub schema_version: crate::kernel::VersionInfo,
}

impl MetricPoint {
    /// 新建一个指标点。
    ///
    /// 值类型与 `quality` 由调用方给出；本构造函数刻意不做「INFERRED 时把值调低」
    /// 之类的加工——§24.10 第 6 条禁止用零值/默认值冒充合法值，任何裁剪都属于
    /// 分析层（`JPA-09-002 §4.3` 把领域层的允许表达形式限定为构造校验/枚举全集/
    /// 身份等价/序列化契约）。
    #[must_use]
    pub fn new(
        metric_id: MetricId,
        timestamp: Timestamp,
        value: MetricValue,
        quality: QualityState,
        provenance: Provenance,
    ) -> Self {
        Self {
            point_id: MetricPointId::new(),
            metric_id,
            timestamp,
            value,
            attributes: BTreeMap::new(),
            quality,
            provenance,
            schema_version: crate::schema_version(),
        }
    }

    /// 置信度上限（复用 [`QualityState::confidence_cap`]，不另写一份表）。
    #[must_use]
    pub fn confidence_cap(&self) -> f32 {
        self.quality.confidence_cap()
    }

    /// 该点的三个标量提升列里**恰好只有一个**非 `None` 吗？
    ///
    /// 这是 `metric_point` 表结构对领域模型的硬要求：`value_real` /
    /// `value_integer` / `value_text` 三列同时非空会让「按值排序」不确定用哪列，
    /// 同时为空又会被读成「值为 NULL」。非标量（Histogram/Distribution）在列上
    /// 三者在内都落 NULL，由 `metadata_json` 无损承载，因此本函数返回 `false`
    /// 是**合法**状态而不是错误——所以调用方要的是「可区分」而不是「必须真」。
    #[must_use]
    pub fn scalar_column_slot(&self) -> Option<ScalarColumnSlot> {
        match &self.value {
            MetricValue::Integer(_) | MetricValue::Unsigned(_) => Some(ScalarColumnSlot::Integer),
            MetricValue::Floating(_) | MetricValue::Decimal(_) => Some(ScalarColumnSlot::Real),
            MetricValue::Structured(_) => Some(ScalarColumnSlot::Text),
            MetricValue::Histogram(_) | MetricValue::Distribution(_) => None,
        }
    }
}

/// `metric_point` 的三个值列槽位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ScalarColumnSlot {
    /// `value_integer`
    Integer,
    /// `value_real`
    Real,
    /// `value_text`
    Text,
}

impl ScalarColumnSlot {
    /// 三个槽位（无兜底变体）。
    pub const ALL: [ScalarColumnSlot; 3] = [
        ScalarColumnSlot::Integer,
        ScalarColumnSlot::Real,
        ScalarColumnSlot::Text,
    ];

    /// 落盘标签全集。
    ///
    /// 本类型**没有** `#[serde(other)]`：它是「值本身决定的落列位置」而不是外部
    /// 来源的取值，未知标签必须报错而不是静默降到某一档（`JPA-02-012 §24.10` 第 2 条
    /// 的反向形式，与 [`crate::profile`] 的差分契约四枚同一口径）。
    pub const SPEC_TAGS: [&'static str; 3] = ["INTEGER", "REAL", "TEXT"];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            ScalarColumnSlot::Integer => "INTEGER",
            ScalarColumnSlot::Real => "REAL",
            ScalarColumnSlot::Text => "TEXT",
        }
    }
}

// ───────────────────────────── §8.5 指标序列 ─────────────────────────────

/// 指标序列（JPA-02-012 §8.5：「具有相同指标语义和维度的一组观测点」）。
///
/// 「相同语义 + 相同维度」在这里是**输入约定**而不是运行时校验：把点塞进哪条
/// 序列是 Stage 4 `sampling.rs` 的职责，本层只保证一旦成组，维度标签可回查。
/// 不在这里做「维度不一致就拒绝」的校验，是因为领域层拿不到判定依据——
/// 两条 pool 名字面不同是否等价，是来源知识（属于 collector），不是本体知识。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetricSeries {
    /// 序列身份
    pub id: MetricSeriesId,
    /// 所属指标定义
    pub metric_id: MetricId,
    /// 该序列共享的维度（§8.5「相同维度」）
    pub attributes: BTreeMap<String, String>,
    /// 观测点，按 `timestamp` 分组存放（不强制有序，见 [`Self::is_time_ordered`]）
    pub points: Vec<MetricPoint>,
    /// 序列化契约版本
    pub schema_version: crate::kernel::VersionInfo,
}

impl MetricSeries {
    /// 由指标定义与维度新建空序列。
    #[must_use]
    pub fn new(metric_id: MetricId, attributes: BTreeMap<String, String>) -> Self {
        Self {
            id: MetricSeriesId::new(),
            metric_id,
            attributes,
            points: Vec::new(),
            schema_version: crate::schema_version(),
        }
    }

    /// 是否已按时间升序（`metric_aggregate` 的窗口计算前置条件）。
    ///
    /// **返回三态**：`kernel::Timestamp` 没有 `Ord`（它带时钟域语义，跨域比较必须先
    /// 过 `ClockMapping`，见 `timestamp.rs:516` 的 `compare`），因此这里退到
    /// `unix_millis()` 的整数序，并把「任一时刻不可表示为整数」如实报成 `None`。
    /// 把 `None` 当成「已排序」放行，就等于让一个读不出来的时刻参与了窗口切分。
    #[must_use]
    pub fn is_time_ordered(&self) -> Option<bool> {
        for pair in self.points.windows(2) {
            match (
                pair[0].timestamp.unix_millis(),
                pair[1].timestamp.unix_millis(),
            ) {
                (Some(earlier), Some(later)) if earlier > later => return Some(false),
                (Some(_), Some(_)) => {}
                _ => return None,
            }
        }
        Some(true)
    }

    /// 序列内是否混入了不属于本指标定义的点。
    #[must_use]
    pub fn foreign_point_count(&self) -> usize {
        self.points
            .iter()
            .filter(|p| p.metric_id != self.metric_id)
            .count()
    }
}

// ───────────────────────────── §16.5 聚合结果 ─────────────────────────────

/// 聚合窗口种类（`metric_aggregate.window_kind` 的取值域）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AggregationWindowKind {
    /// 固定不重叠窗口
    Fixed,
    /// 滑动窗口
    Sliding,
    /// 与时间轴对齐的窗口（整分钟/整小时，报告分页需要）
    Aligned,
    /// 按需一次性聚合
    OnDemand,
    /// 未声明
    #[default]
    #[serde(other)]
    Unknown,
}

impl AggregationWindowKind {
    /// 全 list（5 值）。
    pub const ALL: [AggregationWindowKind; 5] = [
        AggregationWindowKind::Fixed,
        AggregationWindowKind::Sliding,
        AggregationWindowKind::Aligned,
        AggregationWindowKind::OnDemand,
        AggregationWindowKind::Unknown,
    ];

    /// 窗口种类标签（不含兜底，`metric_aggregate.window_kind` 的取值域）。
    pub const SPEC_TAGS: [&'static str; 4] = ["FIXED", "SLIDING", "ALIGNED", "ON_DEMAND"];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            AggregationWindowKind::Fixed => "FIXED",
            AggregationWindowKind::Sliding => "SLIDING",
            AggregationWindowKind::Aligned => "ALIGNED",
            AggregationWindowKind::OnDemand => "ON_DEMAND",
            AggregationWindowKind::Unknown => "UNKNOWN",
        }
    }
}

/// 聚合窗口（§16.5「时间窗口」必录项的承载面）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AggregationWindow {
    /// 窗口种类
    pub kind: AggregationWindowKind,
    /// 窗口长度（毫秒）；`None` 表示未声明，不得当成 0
    pub duration_ms: Option<u64>,
    /// 重叠长度（毫秒），仅 [`AggregationWindowKind::Sliding`] 有意义
    pub overlap_ms: Option<u64>,
    /// 最少样本数：不足时聚合行必须带缺口标记而不是照发数字
    pub min_samples: Option<u32>,
}

impl AggregationWindow {
    /// 一个固定长度窗口。
    #[must_use]
    pub const fn fixed(duration_ms: u64) -> Self {
        Self {
            kind: AggregationWindowKind::Fixed,
            duration_ms: Some(duration_ms),
            overlap_ms: None,
            min_samples: None,
        }
    }
}

impl Default for AggregationWindow {
    /// 默认构造**不给窗口长度**：未声明的窗口比一个编造的 60 s 安全。
    fn default() -> Self {
        Self {
            kind: AggregationWindowKind::Unknown,
            duration_ms: None,
            overlap_ms: None,
            min_samples: None,
        }
    }
}

/// 聚合结果（JPA-02-012 §16.5 六项必录逐项对应）。
///
/// 六个必录项一个都不能少：`input_range`（输入数据范围）、`window`（时间窗口）、
/// `algorithm`（聚合算法）、`dimensions`（聚合维度）、`unit`（聚合单位）、
/// `missing`（数据缺失情况）。其中 `missing` 是这条记录能不能对外引用的关键——
/// 只报「p95 = 12 ms」而不报「窗口内 40% 的点缺失」，就是把残缺数据包装成结论。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetricAggregation {
    /// 聚合身份（`metric_aggregate.aggregate_id`）
    pub aggregate_id: crate::ids::MetricAggregateId,
    /// 参与的原始点区间（§16.5 第 1 项）
    pub input_range: Option<(Timestamp, Timestamp)>,
    /// 时间窗口（§16.5 第 2 项）
    pub window: AggregationWindow,
    /// 聚合算法（§16.5 第 3 项）
    pub algorithm: AggregationType,
    /// 聚合维度（§16.5 第 4 项）
    pub dimensions: BTreeMap<String, String>,
    /// 聚合单位（§16.5 第 5 项）
    pub unit: MetricUnit,
    /// 数据缺失情况（§16.5 第 6 项）：`(缺失点数, 应有总点数)`，`None` 表示未知
    pub missing: Option<(u64, u64)>,
    /// 序列化契约版本
    pub schema_version: crate::kernel::VersionInfo,
}

impl MetricAggregation {
    /// 缺失占比（`None` = 未披露，不得当成 0 缺失率）。
    #[must_use]
    pub fn missing_ratio(&self) -> Option<f64> {
        let (missing, total) = self.missing?;
        if total == 0 {
            return None;
        }
        Some(missing as f64 / total as f64)
    }
}

// ───────────────────────────── §27.1/§27.2 保留策略 ─────────────────────────────

/// 数据类别（JPA-02-012 §27.1 八类 + `Unknown`）。
///
/// `metric_aggregate.retention_class` 的取值域就是这张表——直接复用 §27.1 的
/// 分类而不是另造一套 `RAW`/`ONE_MINUTE`/`HOURLY` 之类的档位名，是为了让
/// 「保留意图」能与「数据完整性判定」（§27.2 删除前的四项依赖评估）说同一种话。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum RetentionClass {
    /// 原始数据：按资产策略保留
    Raw,
    /// 标准化数据：可重新生成
    Standardized,
    /// 派生数据：保留算法版本与输入引用
    Derived,
    /// 分析结果：按任务和项目保留
    AnalysisResult,
    /// 诊断证据：重点保留
    DiagnosticEvidence,
    /// 诊断结论：重点保留
    DiagnosticConclusion,
    /// 临时中间文件：可清理
    Temporary,
    /// 缓存：可重建
    Cache,
    /// 未分类：不得按可清理处理
    #[default]
    #[serde(other)]
    Unknown,
}

impl RetentionClass {
    /// §27.1 全 list（9 值）。
    pub const ALL: [RetentionClass; 9] = [
        RetentionClass::Raw,
        RetentionClass::Standardized,
        RetentionClass::Derived,
        RetentionClass::AnalysisResult,
        RetentionClass::DiagnosticEvidence,
        RetentionClass::DiagnosticConclusion,
        RetentionClass::Temporary,
        RetentionClass::Cache,
        RetentionClass::Unknown,
    ];

    /// §27.1 表格「数据类别」列去重后的 8 项（不含兜底）。
    ///
    /// §27.1 给的是中文类别名，这里是其落盘标签；一一对应的依据写在
    /// [`RetentionClass`] 各变体的文档里（原始数据→`RAW` … 缓存→`CACHE`）。
    pub const SPEC_TAGS: [&'static str; 8] = [
        "RAW",
        "STANDARDIZED",
        "DERIVED",
        "ANALYSIS_RESULT",
        "DIAGNOSTIC_EVIDENCE",
        "DIAGNOSTIC_CONCLUSION",
        "TEMPORARY",
        "CACHE",
    ];

    /// §27.1「默认管理方式」里属于**重点保留**的两类。
    #[must_use]
    pub const fn is_priority_retained(self) -> bool {
        matches!(
            self,
            RetentionClass::DiagnosticEvidence | RetentionClass::DiagnosticConclusion
        )
    }

    /// §27.1 里明确「可清理/可重建」的三类。
    ///
    /// 注意本函数**只是分类陈述，不构成删除授权**：§27.2 要求删原始数据前
    /// 先评估四项依赖，那个评估与执行都在 `storage::lifecycle::retention`。
    #[must_use]
    pub const fn is_disposable_by_default(self) -> bool {
        matches!(
            self,
            RetentionClass::Temporary | RetentionClass::Cache | RetentionClass::Standardized
        )
    }

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            RetentionClass::Raw => "RAW",
            RetentionClass::Standardized => "STANDARDIZED",
            RetentionClass::Derived => "DERIVED",
            RetentionClass::AnalysisResult => "ANALYSIS_RESULT",
            RetentionClass::DiagnosticEvidence => "DIAGNOSTIC_EVIDENCE",
            RetentionClass::DiagnosticConclusion => "DIAGNOSTIC_CONCLUSION",
            RetentionClass::Temporary => "TEMPORARY",
            RetentionClass::Cache => "CACHE",
            RetentionClass::Unknown => "UNKNOWN",
        }
    }
}

/// 保留策略声明（JPA-02-012 §27.1 的分类 + 生存期上界）。
///
/// **本类型不含任何删除能力**（D-118 的核心裁定）：它只回答「这份数据按规范
/// 该留多久」，不回答「现在去删」。到期判定与清理的唯一执行体是
/// `storage::lifecycle::retention` 与 `storage::traits::RetentionPolicy`。
/// 之所以不在这里直接提供 `purge()`：§27.2 明写删除原始数据前必须评估
/// 分析结果/诊断证据/报告引用/用户保留四项依赖，而领域层拿不到这些依赖关系，
/// 在本层提供删除入口等于替一个拿不齐输入的函数签保证。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionPolicy {
    /// 数据类别（§27.1）
    pub class: RetentionClass,
    /// 生存期上界（毫秒）；`None` 表示未声明，`Some(0)` 表示「立即视为到期」
    pub ttl_ms: Option<u64>,
    /// 单序列点数上限；`None` 表示不设上限（不是「未知」，未知用 `ttl_ms` 表达）
    pub max_points: Option<u64>,
}

impl RetentionPolicy {
    /// 一条未声明生存期的策略（比默认给 30 天安全）。
    #[must_use]
    pub const fn undeclared(class: RetentionClass) -> Self {
        Self {
            class,
            ttl_ms: None,
            max_points: None,
        }
    }

    /// 到期判定的**纯谓词**：给定写入时刻与当前时刻，是否已超过 `ttl_ms`。
    ///
    /// 只提供谓词不提供动作，是 D-118 的落码面：`storage::lifecycle::retention`
    /// 拿到这个布尔后自己决定删不删、删多少、要不要先做 §27.2 的依赖评估。
    /// `ttl_ms` 未声明时返回 `false`——不知道上界就不该判到期。
    ///
    /// `age >= 0` 这一条不是可有可无的：少了它，时钟倒退时的负值会经由
    /// `as u64` **回绕成一个极大的正数**而把数据判成「早已过期」——
    /// 那是一个能把历史数据洗掉的静默错误（本模块的单测直接钉这条）。
    #[must_use]
    pub const fn is_expired_at(&self, written_at_ms: i64, now_ms: i64) -> bool {
        match self.ttl_ms {
            Some(ttl) => match now_ms.checked_sub(written_at_ms) {
                Some(age) => age >= 0 && (age as u64) >= ttl,
                // 减法溢出（两端相差超过 i64 范围）：宁可判未到期，也不误删。
                None => false,
            },
            None => false,
        }
    }
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self::undeclared(RetentionClass::Unknown)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provenance() -> Provenance {
        Provenance::derived("test")
    }

    #[test]
    fn wp_p7_002_metric_value_tag_round_trips_without_bare_numbers() {
        // §20.2 七种值必须各自回到自己的标签，不能有两变体共用一个标签。
        let cases = [
            (MetricValue::Integer(-1), MetricValueType::Integer),
            (MetricValue::Unsigned(1), MetricValueType::UnsignedInteger),
            (MetricValue::Floating(1.5), MetricValueType::FloatingPoint),
            (
                MetricValue::Decimal(DecimalValue::new(15, 1)),
                MetricValueType::Decimal,
            ),
            (
                MetricValue::Histogram(HistogramValue::default()),
                MetricValueType::Histogram,
            ),
            (
                MetricValue::Distribution(DistributionValue::default()),
                MetricValueType::Distribution,
            ),
            (
                MetricValue::Structured(Vec::new()),
                MetricValueType::StructuredValue,
            ),
        ];
        let mut tags: Vec<MetricValueType> = cases.iter().map(|(_, t)| *t).collect();
        tags.sort_unstable();
        let before = tags.len();
        tags.dedup();
        assert_eq!(before, tags.len(), "七种值变体投影出了重复标签");
        for (value, tag) in cases {
            assert_eq!(value.type_tag(), tag, "值变体的标签与 §20.2 不对应");
        }
    }

    #[test]
    fn wp_p7_002_counter_never_accepts_gauge_aggregation() {
        // §20.4 原文点名的不变量，逐个 gauge_style 反证。
        for agg in AggregationType::ALL {
            let verdict = aggregation_compatible(MetricType::Counter, agg);
            if agg.is_gauge_style() {
                assert_eq!(
                    verdict,
                    Some(false),
                    "{agg:?} 是 Gauge 类聚合，Counter 上必须判 false"
                );
            }
        }
        // 反过来：Gauge 上取 DELTA 同样禁止（把瞬时值当累计量求导）。
        assert_eq!(
            aggregation_compatible(MetricType::Gauge, AggregationType::Delta),
            Some(false)
        );
        // DERIVED 与 Unknown 必须落 `None`——不许无依据放行。
        assert_eq!(
            aggregation_compatible(MetricType::Derived, AggregationType::Avg),
            None
        );
        assert_eq!(
            aggregation_compatible(MetricType::Unknown, AggregationType::Avg),
            None
        );
        // 聚合侧的 Unknown 同样不得放行（否则一个没写清聚合方式的定义会默认合法）。
        assert_eq!(
            aggregation_compatible(MetricType::Gauge, AggregationType::Unknown),
            None,
            "(_, UNKNOWN 聚合) 必须不可判定，不得被 `_` 分支当成兼容"
        );
    }

    #[test]
    fn wp_p7_002_unit_conversion_never_happens_in_domain() {
        // §20.3 末句：存储保留精确整数，展示层才换算。
        // 因此本模块只提供量纲判定，不提供 to_base()/scale() 之类的换算函数。
        assert!(MetricUnit::Nanosecond.same_dimension(MetricUnit::Second));
        assert!(!MetricUnit::Nanosecond.same_dimension(MetricUnit::Count));
        // UNKNOWN 量纲与任何单位（包括它自己）都不同维：不可据此换算。
        assert!(!MetricUnit::Unknown.same_dimension(MetricUnit::Unknown));
        assert!(
            MetricUnit::Byte.same_dimension(MetricUnit::Gibibyte),
            "同族字节单位必须可换算，否则展示层无法归一"
        );
        // CPU 组只把 CpuCore 划入 Cpu 量纲：ns/ms 在 §20.3 里同时属于时间组，
        // 它们与 CpuCore 不同维——这条断言是为了挡住「CPU 时间直接除以核数得百分比」。
        assert!(!MetricUnit::Nanosecond.same_dimension(MetricUnit::CpuCore));
    }

    #[test]
    fn wp_p7_002_metric_point_occupies_at_most_one_scalar_column() {
        // 三个值列同时非空会让「按值排序」不确定用哪列。
        for value in [
            MetricValue::Integer(1),
            MetricValue::Unsigned(1),
            MetricValue::Floating(1.0),
            MetricValue::Decimal(DecimalValue::new(1, 0)),
            MetricValue::Structured(Vec::new()),
        ] {
            let point = MetricPoint::new(
                MetricId::new(),
                Timestamp::now(),
                value,
                QualityState::Observed,
                provenance(),
            );
            assert!(
                point.scalar_column_slot().is_some(),
                "标量值必须占且只占一个列槽"
            );
        }
        for value in [
            MetricValue::Histogram(HistogramValue::default()),
            MetricValue::Distribution(DistributionValue::default()),
        ] {
            let point = MetricPoint::new(
                MetricId::new(),
                Timestamp::now(),
                value,
                QualityState::Observed,
                provenance(),
            );
            assert_eq!(
                point.scalar_column_slot(),
                None,
                "非标量值在三个标量列上必须全 NULL，由 metadata_json 承载"
            );
        }
    }

    #[test]
    fn wp_p7_002_undeclared_ttl_never_expires() {
        // 不知道上界就判「未到期」，是「宁可多留不误删」的字面落码。
        let policy = RetentionPolicy::undeclared(RetentionClass::Cache);
        assert!(!policy.is_expired_at(0, i64::from(u32::MAX)));
        let one_hour = RetentionPolicy {
            class: RetentionClass::Raw,
            ttl_ms: Some(3_600_000),
            max_points: None,
        };
        assert!(!one_hour.is_expired_at(0, 3_599_999));
        assert!(one_hour.is_expired_at(0, 3_600_000));
        // 时钟倒退不得把数据判成过期。
        assert!(!one_hour.is_expired_at(10_000_000, 0));
    }

    #[test]
    fn wp_p7_002_definition_rejects_value_type_mismatch() {
        let def = MetricDefinition::new(
            "jvm.heap.used",
            MetricSemanticType::HeapUsage,
            MetricType::Gauge,
            MetricValueType::UnsignedInteger,
            MetricUnit::Byte,
            MetricScope::Jvm,
        );
        assert!(def.accepts(&MetricValue::Unsigned(1)));
        assert!(
            !def.accepts(&MetricValue::Floating(1.0)),
            "声明 UNSIGNED 却接受浮点，会让 value_integer 列永远为空"
        );
    }
}
