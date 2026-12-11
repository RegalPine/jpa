//! 性能异常领域模型（JPA-04-011 §4 异常领域模型、§19 异常生命周期、§21 数据质量）。
//!
//! ## 为什么这些类型落在 `domain` 而不是各自的 crate
//!
//! P8 入口文档 **C2** 的落点：`JPA-09-003 §5.3` 禁 Analysis A → Analysis B，而
//! `analysis-root-cause` 的输入正是异常检测结果。若 `PerformanceAnomaly` 定义在
//! `analysis-anomaly` 里，根因侧就只能 `use jpa_analysis_anomaly::` —— 禁边当场失效。
//! 唯一能同时满足「§5.3 不破」与「不建第二套异常事实」的放置点是 `domain`，
//! 这与 P6 把 `WaitForGraph` 放 `domain::lock` 供 thread / lock 两侧共用完全同法。
//!
//! ## 与 `domain` 硬约束 1 的关系（必须写清，否则本模块会被读成越界）
//!
//! `domain` 不得出现启发式判定、阈值比较、异常检测或根因推理逻辑。本模块因此**只放数据**：
//! [`ThresholdPolicy`] 是一组带出处的常量与它们的清单，**不含任何比较运算**——比较发生在
//! `jpa-analysis-anomaly::threshold`。[`AnomalyLifecycle`] 只声明「哪些迁移是合法的」
//! （§19.1 的状态图的字面转录），推进它的算法在 `jpa-analysis-anomaly::lifecycle`。
//!
//! 本模块允许的表达形式（`lib.rs` 硬约束 1 的四类）：构造校验（不变量）、枚举全集
//! （`ALL`）、身份等价（canonical hash 指纹）、序列化契约。

use serde::{Deserialize, Serialize};

use crate::finding::Evidence;
use crate::ids::MetricId;
use crate::quality::{AbsentReason, Presence};
use crate::temporal::{ComparableState, ObservationWindow};
use jpa_kernel::{Confidence, QualityState, Severity};

/// 异常类型（JPA-04-011 §4.2 的十个分类，**逐字**取自该节的 `PerformanceAnomaly` 树）。
///
/// **磁盘标签唯一出处是下面的 [`AnomalyType::label`]，取 §4.2 树的全名**
/// （`Metric Anomaly` → `METRIC_ANOMALY`）。因此变体上逐条写 `#[serde(rename)]`
/// 而**不依赖** `rename_all = "SCREAMING_SNAKE_CASE"` 的自动推导：自动推导会给出
/// `METRIC`（丢掉 `_ANOMALY` 后缀），于是「`label()` 写的列」与「整结构 JSON 化的列」
/// 就是两套事实。用例
/// [`crates/domain/tests/enum_cardinality.rs`] 的 `wp_p8_004_anomaly_type_has_ten_labels`
/// 钉住两者逐字相等。
///
/// **注意**：这是「异常怎样被认定」的类型维度，不是「异常来自哪个观测面」的信号维度
/// （观测面见 [`crate::metric::MetricScope`] 与各域检测器）。两者不可互相替代：
/// POC-17 的场景表用信号维度（`GC_OVERHEAD` …），而本枚举必须按 §4.2 建，
/// 否则存储列 `anomaly_type` 会装进一套规范里没有的取值。登记 P8 入口文档 **D-269**。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum AnomalyType {
    /// 单指标观测值异常（§8、§9）。
    #[serde(rename = "METRIC_ANOMALY")]
    Metric,
    /// 趋势异常（§10）。
    #[serde(rename = "TREND_ANOMALY")]
    Trend,
    /// 变化点异常（§11）。
    #[serde(rename = "CHANGE_POINT_ANOMALY")]
    ChangePoint,
    /// 分布形态异常（§9.4）。
    #[serde(rename = "DISTRIBUTION_ANOMALY")]
    Distribution,
    /// 相关性异常（§13）。
    #[serde(rename = "CORRELATION_ANOMALY")]
    Correlation,
    /// 资源类异常：CPU / 内存 / 线程数 / 文件句柄（§14）。
    #[serde(rename = "RESOURCE_ANOMALY")]
    Resource,
    /// 运行时内部异常：GC、JIT、safepoint、死锁候选（§14、§15）。
    #[serde(rename = "RUNTIME_ANOMALY")]
    Runtime,
    /// 延迟异常（§15）。
    #[serde(rename = "LATENCY_ANOMALY")]
    Latency,
    /// 吞吐异常（§15）。
    #[serde(rename = "THROUGHPUT_ANOMALY")]
    Throughput,
    /// 性能回归（§16）。
    #[serde(rename = "REGRESSION_ANOMALY")]
    Regression,
}

impl AnomalyType {
    /// 全集，顺序与 §4.2 的树一致（追溯矩阵 §3.9 的逐字对账口径）。
    pub const ALL: [AnomalyType; 10] = [
        AnomalyType::Metric,
        AnomalyType::Trend,
        AnomalyType::ChangePoint,
        AnomalyType::Distribution,
        AnomalyType::Correlation,
        AnomalyType::Resource,
        AnomalyType::Runtime,
        AnomalyType::Latency,
        AnomalyType::Throughput,
        AnomalyType::Regression,
    ];

    /// §24.3 `anomaly_type` 列的稳定字面值。
    pub fn label(self) -> &'static str {
        match self {
            AnomalyType::Metric => "METRIC_ANOMALY",
            AnomalyType::Trend => "TREND_ANOMALY",
            AnomalyType::ChangePoint => "CHANGE_POINT_ANOMALY",
            AnomalyType::Distribution => "DISTRIBUTION_ANOMALY",
            AnomalyType::Correlation => "CORRELATION_ANOMALY",
            AnomalyType::Resource => "RESOURCE_ANOMALY",
            AnomalyType::Runtime => "RUNTIME_ANOMALY",
            AnomalyType::Latency => "LATENCY_ANOMALY",
            AnomalyType::Throughput => "THROUGHPUT_ANOMALY",
            AnomalyType::Regression => "REGRESSION_ANOMALY",
        }
    }
}

/// 异常的生命周期状态（JPA-04-011 §19.2 六态，逐字）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AnomalyState {
    /// 首次检测到。
    Detected,
    /// 当前持续存在。
    Active,
    /// 达到持续异常条件。
    Persisting,
    /// 指标开始恢复。
    Recovering,
    /// 异常已恢复（终态）。
    Resolved,
    /// 按策略暂时抑制。
    Suppressed,
    /// 未记录取值（`#[serde(other)]` 的承载位，跨版本读入未知状态时不 panic）。
    #[serde(other)]
    Unknown,
}

impl AnomalyState {
    /// §19.2 的六个已定义状态（不含 `Unknown`）。
    pub const ALL: [AnomalyState; 6] = [
        AnomalyState::Detected,
        AnomalyState::Active,
        AnomalyState::Persisting,
        AnomalyState::Recovering,
        AnomalyState::Resolved,
        AnomalyState::Suppressed,
    ];

    /// §19.1 状态图的**合法出边表**（字面转录，不含任何判定逻辑）。
    ///
    /// 为什么以常量表而不是 `match` 散落在各处：状态机一旦有两份表达，
    /// 「新增一条迁移」就会只改其中一份（P6 **PD-25** 同族的第二套事实形态）。
    /// 推进算法见 `jpa-analysis-anomaly::lifecycle`，它必须消费本表。
    pub fn allowed_transitions(self) -> &'static [AnomalyState] {
        match self {
            AnomalyState::Detected => &[AnomalyState::Active],
            AnomalyState::Active => &[AnomalyState::Persisting, AnomalyState::Suppressed],
            AnomalyState::Persisting => &[AnomalyState::Recovering, AnomalyState::Suppressed],
            AnomalyState::Recovering => &[AnomalyState::Resolved],
            AnomalyState::Resolved => &[],
            AnomalyState::Suppressed => &[AnomalyState::Active],
            AnomalyState::Unknown => &[],
        }
    }

    /// 是否已恢复（§19.1 中唯一带 `--> [*]` 的状态）。
    pub fn is_terminal(self) -> bool {
        matches!(self, AnomalyState::Resolved)
    }

    /// §24.3 `lifecycle_state` 列的稳定字面值。
    pub fn label(self) -> &'static str {
        match self {
            AnomalyState::Detected => "DETECTED",
            AnomalyState::Active => "ACTIVE",
            AnomalyState::Persisting => "PERSISTING",
            AnomalyState::Recovering => "RECOVERING",
            AnomalyState::Resolved => "RESOLVED",
            AnomalyState::Suppressed => "SUPPRESSED",
            AnomalyState::Unknown => "UNKNOWN",
        }
    }
}

/// 生命周期时刻集合（JPA-04-011 §19.3 七个事件）。
///
/// 七个槽位全部是 [`Presence`] 而非 `Option<i64>`：**没发生**与**没观测到**是两件事
/// （P2 起就有的 `ABSENT ≠ 0` 纪律）。§19.5 末句要求抑制操作留审计，故
/// `suppressed_at` / `reopened_at` 与 [`AnomalyState::Suppressed`] 的迁移必须成对出现，
/// 该不变量由 [`AnomalyLifecycle::audit_complete`] 表达。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnomalyLifecycle {
    /// 当前态（§19.1 六态）。
    ///
    /// 它必须在生命周期里而不是在 [`PerformanceAnomaly`] 顶层：§24.3 的
    /// `lifecycle_state NOT NULL` 与 §19.3 的七个时刻是同一件事的两个面——
    /// 「现在到哪一步」与「每一步什么时候发生」分开存就会允许二者矛盾
    /// （已抑制却没有抑制时刻）。放一起后，转换校验与时刻追加是同一个对象的责任。
    pub state: AnomalyState,
    /// 首次检出时刻。
    pub first_detected: Presence<i64>,
    /// 最近一次仍观测到该异常的时刻。
    pub last_observed: Presence<i64>,
    /// 进入 `ACTIVE` 的时刻。
    pub activated_at: Presence<i64>,
    /// 进入 `RECOVERING` 的时刻。
    pub recovery_started: Presence<i64>,
    /// 进入 `RESOLVED` 的时刻。
    pub resolved_at: Presence<i64>,
    /// 进入 `SUPPRESSED` 的时刻。
    pub suppressed_at: Presence<i64>,
    /// 从 `SUPPRESSED` 回到 `ACTIVE` 的时刻。
    pub reopened_at: Presence<i64>,
}

impl AnomalyLifecycle {
    /// 全新检出：只有 `first_detected` 已知，其余一律 `Absent`。
    ///
    /// 刻意不提供「七个都填」的构造器——新建时刻不可能同时有 `resolved_at`。
    pub fn just_detected(at: i64) -> Self {
        let lifecycle = AnomalyLifecycle {
            state: AnomalyState::Detected,
            first_detected: Presence::measured(at),
            last_observed: Presence::measured(at),
            activated_at: not_observed(),
            recovery_started: not_observed(),
            resolved_at: not_observed(),
            suppressed_at: not_observed(),
            reopened_at: not_observed(),
        };
        // §19.1 里 `DETECTED → ACTIVE` 是唯一出边，但**不写** activated_at：
        // 进入 ACTIVE 需要持续条件成立，那是检测器的事（domain 不做判定）。
        lifecycle
    }

    /// 曾经被抑制过（§19.5 要求保留审计记录，故 `SUPPRESSED` 必须留下时刻）。
    pub fn has_suppression_history(&self) -> bool {
        matches!(self.suppressed_at, Presence::Measured(_))
    }

    /// §19.5 的审计闭合条件：抑制态与抑制时刻不得互相矛盾。
    ///
    /// 只校「`SUPPRESSED` ⇒ 有 `suppressed_at`」一个方向：从抑制回到 `ACTIVE` 后
    /// 时刻仍须保留（§19.5 末句「保留审计记录」），那时状态已不是 SUPPRESSED。
    #[must_use]
    pub fn audit_complete(&self) -> bool {
        self.state != AnomalyState::Suppressed || self.has_suppression_history()
    }
}

/// 「这一时刻尚未观测到」的统一写法。
///
/// 原因取 `NotRequested`：生命周期事件是逐步追加的，尚未发生不等于永远不会发生
/// （`KnownEmpty` 才是「确认没发生」，那要由生命周期推进算法写入）。
fn not_observed<T>() -> Presence<T> {
    Presence::absent(AbsentReason::NotRequested)
}

/// 期望区间（JPA-04-011 §4.3 `Expected Range`、§7.5 分位数带）。
///
/// 用「区间 + 来源」而不是单个上界：§9 的稳健统计给的是 `[median - k·MAD, p95]` 这类
/// 非对称带，单值装不下；而「这个区间是谁给的」必须可追溯，否则报告里
/// `expected_value` 就成了无出处的数字（R-77）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExpectedRange {
    /// 下界；无下界时为 `Absent`（如吞吐类指标只有下界约束）。
    pub low: Presence<f64>,
    /// 上界。
    pub high: Presence<f64>,
    /// 区间的产生方式（决定报告里怎么解释这条带）。
    pub source: ExpectedSource,
}

impl ExpectedRange {
    /// 单值代表值（§24.3 `expected_value` 列的唯一出处）。
    ///
    /// 三档规则定在领域层而不是映射层，是为了让「列值」与「期望带」只有一份算法
    /// （映射层自己算一遍就是第二套事实）：
    /// 1. 上下界都已知 → 取带中点；
    /// 2. 单侧约束 → 取那一侧的界（吞吐类只有下界、延迟类只有上界）；
    /// 3. 两侧都缺 → `None`，映射落 NULL。**不得**退回 `0.0`：
    ///    零会被读成「期望值就是 0」，那正是 **R-77** 禁止的假基线。
    #[must_use]
    pub fn representative(&self) -> Option<f64> {
        match (self.low.value().copied(), self.high.value().copied()) {
            (Some(low), Some(high)) => Some(low + (high - low) / 2.0),
            (Some(low), None) => Some(low),
            (None, Some(high)) => Some(high),
            (None, None) => None,
        }
    }
}

/// 期望区间的来源（§7.3 基线种类 / §8 静态规则 / §9 统计模型）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ExpectedSource {
    /// 静态阈值规则（§8）。
    StaticRule,
    /// 滚动基线（§7.3 ROLLING）。
    RollingBaseline,
    /// 历史同期基线（§7.3 HISTORICAL）。
    HistoricalBaseline,
    /// 黄金基线（§7.3 GOLDEN，本仓库对应 `tests/golden/` 的钉住值）。
    GoldenBaseline,
    /// 统计分位数带（§9.4）。
    StatisticalQuantile,
    /// 参照运行（§16 回归对比的 baseline run）。
    ReferenceRun,
    /// 未记录来源。
    #[serde(other)]
    Unknown,
}

impl ExpectedSource {
    /// §7.3 + §8 + §9.4 + §16 的六种已定义来源（`Unknown` 是 `#[serde(other)]` 兜底，
    /// 不在名单内——否则磁盘上就能合法写出一个「未记录」字面值，污染回归对比）。
    pub const ALL: [ExpectedSource; 6] = [
        ExpectedSource::StaticRule,
        ExpectedSource::RollingBaseline,
        ExpectedSource::HistoricalBaseline,
        ExpectedSource::GoldenBaseline,
        ExpectedSource::StatisticalQuantile,
        ExpectedSource::ReferenceRun,
    ];

    /// 持久化字面值（`performance_baseline.expected_source` 列取值域）。
    pub const fn label(self) -> &'static str {
        match self {
            ExpectedSource::StaticRule => "STATIC_RULE",
            ExpectedSource::RollingBaseline => "ROLLING_BASELINE",
            ExpectedSource::HistoricalBaseline => "HISTORICAL_BASELINE",
            ExpectedSource::GoldenBaseline => "GOLDEN_BASELINE",
            ExpectedSource::StatisticalQuantile => "STATISTICAL_QUANTILE",
            ExpectedSource::ReferenceRun => "REFERENCE_RUN",
            ExpectedSource::Unknown => "UNKNOWN",
        }
    }

    /// 该来源是否依赖历史观测（`STATIC_RULE` / `GOLDEN_BASELINE` 不需要样本即可成立，
    /// 其余四种在样本不足时必须降级为 `NOT_ENOUGH_SAMPLES` 而不是给出带）。
    pub const fn requires_observations(self) -> bool {
        !matches!(
            self,
            ExpectedSource::StaticRule | ExpectedSource::GoldenBaseline
        )
    }
}

/// 检测输入的质量画像（JPA-04-011 §21.2 `DetectionQuality` 七项，逐字对齐）。
///
/// §21.2 的树是 `Input Coverage / Sample Count / Missing Ratio / Baseline Quality /
/// Time Alignment Quality / Model Confidence / Limitation`。七项**全部必填**：
/// 缺 `limitation` 的报告会把「只在 20 s 窗口上成立」的结论写成普适结论（R-82）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectionQuality {
    /// 参与本次判定的观测面 / 86 覆盖比，分子分母分列不折叠成百分数（R-82 的展示口径）。
    pub input_coverage: CoverageRatio,
    /// 样本数。
    pub sample_count: usize,
    /// 缺失比例，以千分数表示以避免浮点等式断言（`63` = 6.3%）。
    pub missing_permille: u16,
    /// 基线质量（复用 `kernel::QualityState` 七态，**不建第二套质量分级**）。
    pub baseline_quality: QualityState,
    /// 时间对齐质量（§21.4 新鲜度 + R-80 时钟偏差的综合归档）。
    pub time_alignment: QualityState,
    /// 模型/规则自身置信度。
    pub model_confidence: Confidence,
    /// 本判定的适用面限制（必填，见模块头）。
    pub limitation: String,
}

/// 覆盖率的分子/分母（分列存放，折成单一百分比就丢信息）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverageRatio {
    /// 实得观测面数。
    pub got: usize,
    /// 应得观测面数。
    pub want: usize,
}

impl CoverageRatio {
    /// 是否满覆盖。
    pub fn is_complete(self) -> bool {
        self.want != 0 && self.got >= self.want
    }

    /// 千分数（用于分级时的整数比较，避免浮点等式）。
    pub fn permille(self) -> u32 {
        if self.want == 0 {
            0
        } else {
            ((self.got as u64 * 1000) / self.want as u64).min(1000) as u32
        }
    }
}

// 关于「两个窗口是否可比」（WP-P8-007 硬门）：
//
// **本模块不定义新的可比性类型**。可比性是 `JPA-02-011 §10` 的已有语义，唯一出处是
// [`ComparableState`]（`Direct` / `Mapped` / `Indeterminate`）。P8 入口文档 **R-80**
// 的库层承载点就是把回归判定的闸门接在 `ComparableState::is_comparable()` 上，
// 而不是再造一个 `NOT_COMPARABLE` 常量与之并存。判定细则（何时允许回归、何时允许
// 延迟结论）在 `jpa-analysis-anomaly::quality`，那里才允许出现分支逻辑。

/// 检测到的异常实体（JPA-04-011 §4.3 十三项 + 可比性档位）。
///
/// §4.1 明确「Anomaly 不自动表示系统故障」，§4.5 明确「Anomaly ≠ Finding」：
/// 因此本类型**不包含** Finding 的 `status` / `domain` 语义，两者由
/// [`AnomalyCandidate`] 与 [`crate::finding::Finding`] 分别承载，靠
/// `finding_id` 建立可追溯关联而不是内嵌一个 Finding。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PerformanceAnomaly {
    /// Anomaly ID（UUIDv7，沿用 ADR-003 身份口径）。
    pub id: String,
    /// Anomaly Type（§4.2 十类）。
    pub anomaly_type: AnomalyType,
    /// Target Entity：异常归属的实体类型与身份。
    pub target: crate::relation::EntityRef,
    /// Metric Identity（§5.2 指标身份；§4.4 允许一个异常关联多个指标）。
    pub metrics: Vec<MetricId>,
    /// Detection Window。
    pub window: ObservationWindow,
    /// 本判定的可比性档位（硬门输入，唯一出处见 [`ComparableState`]）。
    pub comparability: ComparableState,
    /// Observed Value。
    pub observed: f64,
    /// Expected Range。
    pub expected: ExpectedRange,
    /// Deviation：偏离度，口径见 `jpa-analysis-anomaly::model::deviation_permille`。
    pub deviation_permille: i64,
    /// Severity（复用 `kernel::Severity` 六档，**不建第二套分级**）。
    pub severity: Severity,
    /// Confidence（复用 `kernel::Confidence`，0~1 且可归档）。
    pub confidence: Confidence,
    /// Evidence（§20；至少一条，否则本异常不可进报告）。
    pub evidence: Vec<Evidence>,
    /// Lifecycle（§19）。
    pub lifecycle: AnomalyLifecycle,
    /// Detector Version（§24.3 `detector_version` 列）。
    pub detector_version: String,
    /// 本次判定的输入质量（§21.2）。
    pub quality: DetectionQuality,
}

impl PerformanceAnomaly {
    /// §4.3 实体树的字段清单（`tests/serde_contract.rs` 逐类对账用）。
    ///
    /// `comparability` 是为硬门补的第 14 项，必须在文档里写明它是 P8 新增而非 §4.3 原项：
    /// 否则「§4.3 十三项已全覆盖」这个结论会被字段数默默改掉。
    pub const FIELD_NAMES: [&'static str; 14] = [
        "id",
        "anomaly_type",
        "target",
        "metrics",
        "window",
        "comparability",
        "observed",
        "expected",
        "deviation_permille",
        "severity",
        "confidence",
        "evidence",
        "lifecycle",
        "detector_version",
    ];

    /// 本行的提升列清单（= `performance_anomaly` 表除主键与通用列以外的全部列）。
    ///
    /// 与 [`ExpectedRange`]、[`AnomalyLifecycle`] 的关系是「一事实两形」：带与生命周期
    /// 既整体入 `*_json` 列（无损读回），又把可谓词下推的那几项单独提升
    /// （`lifecycle_state` / `expected_low` / `expected_high`）。提升列的值**只能**
    /// 由本类型的访问器现算（[`Self::deviation`]、[`crate::anomaly::AnomalyState::label`]），
    /// 所以上面的 JSON 与列不会说不同的话。
    pub const COLUMN_NAMES: [&'static str; 22] = [
        "anomaly_type",
        "target_type",
        "target_id",
        "metric_id",
        "metric_ids_json",
        "start_time",
        "end_time",
        "observed_value",
        "expected_value",
        "deviation",
        "expected_low",
        "expected_high",
        "expected_source",
        "deviation_permille",
        "severity",
        "confidence",
        "lifecycle_state",
        "lifecycle_json",
        "comparability",
        "detector_version",
        "quality_json",
        "evidence_json",
    ];

    /// §24.3 `deviation` 列：**带符号的越界距离**（绝对单位）。
    ///
    /// 它必须与 `deviation_permille` 是**同一个度量**的两种尺度（千分比住在
    /// `jpa-analysis-anomaly::model::deviation_permille`）：区间内为 `0`、越上界为正、
    /// 越下界为负。取「到最近界的距离」而不是「到中点的距离」，否则同一行里
    /// `deviation > 0` 而 `deviation_permille == 0` 这种矛盾就能合法成立。
    /// 两侧都无界时返 `None`（映射落 NULL，不落 0.0）。
    #[must_use]
    pub fn deviation(&self) -> Option<f64> {
        let low = self.expected.low.value().copied();
        let high = self.expected.high.value().copied();
        match (low, high) {
            (Some(low), Some(high)) => {
                if self.observed > high {
                    Some(self.observed - high)
                } else if self.observed < low {
                    Some(self.observed - low)
                } else {
                    Some(0.0)
                }
            }
            // 单侧约束：另一侧不约束，因此偏差只能在下界被破时为负、否则为非负。
            (None, Some(high)) => Some((self.observed - high).max(0.0)),
            (Some(low), None) => Some((self.observed - low).min(0.0)),
            (None, None) => None,
        }
    }
}

/// 检测器产出的候选异常（§25.2 `AnomalyDetector::detect` 的返回元素）。
///
/// 与 [`PerformanceAnomaly`] 的区别是「是否已经过聚合/去重/分级」：检测器只出候选，
/// §18 的聚合与 §17 的分级完成后才落为正式异常。这个区分不是形式主义——
/// §18.2 的抑制规则要求能在聚合前后各看一眼，否则误报率无法解释。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnomalyCandidate {
    /// 产出该候选的检测器标识（`static-threshold` / `robust-z` / `cusum` / …）。
    pub detector: String,
    /// 命中的规则或统计方法名（§22.1 规则可追溯）。
    pub rule: String,
    /// 候选异常主体。
    pub anomaly: PerformanceAnomaly,
    /// 该候选的原始强度（§17 分级前的无量纲强度，千分数）。
    pub strength_permille: u32,
    /// 关联到已有 Finding 的可选指针（§4.5：Anomaly 升级为 Finding 需要分析语义，
    /// 检测器无权直接建 Finding）。
    pub finding_ref: Option<String>,
}

impl AnomalyCandidate {
    /// 候选面的字段清单（刻意**不含** `finding`：§4.5 禁止检测器直接建 Finding）。
    pub const FIELD_NAMES: [&'static str; 5] = [
        "detector",
        "rule",
        "anomaly",
        "strength_permille",
        "finding_ref",
    ];
}

/// 异常聚合分组（§18.2 `AnomalyGroup`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnomalyGroup {
    /// 分组键（同源同窗口同指标族时相等）。
    pub key: String,
    /// 组内候选异常 ID。
    pub member_ids: Vec<String>,
    /// 组内最高严重度（§18.2 第 2 条：聚合不降级）。
    pub max_severity: Severity,
    /// 是否因抑制规则被压制（§19.5）。
    pub suppressed: bool,
}

/// 静态阈值策略（JPA-04-011 §8；R-77「阈值先定后测」的落盘处）。
///
/// **本类型只有常量与出处，没有判定函数**——判定在
/// `jpa-analysis-anomaly::threshold::StaticThresholdDetector`。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ThresholdPolicy {
    /// GC 时间占比上界（§8、§14.3；千分数）。
    pub gc_time_ratio_permille: u32,
    /// 每分钟 GC 次数上界（§14.3）。
    pub gc_per_minute: u32,
    /// 单方法自身时间占比上界（§14.1 CPU 热点；千分数）。
    pub top_method_share_permille: u32,
    /// 阻塞线程占比上界（§14.4）。
    pub blocked_ratio_permille: u32,
    /// 下游耗时占比上界（§15.2）。
    pub downstream_share_permille: u32,
    /// 非 GC safepoint 停顿上界（毫秒；§14.7）。
    pub safepoint_starved_ms: u32,
    /// 堆谷底上升速率上界（字节/秒；§14.2 内存保留）。
    pub heap_valley_bytes_per_second: u64,
    /// p99 延迟上界（毫秒；§15.1）。
    pub p99_latency_ms: u32,
    /// 最小样本数下界（§9.3；低于此值出 `InsufficientSamples` 而不是「未检出」）。
    pub min_samples: usize,
}

impl Default for ThresholdPolicy {
    fn default() -> Self {
        // 取值一律取规范正文里的示例值；规范未给数值的项取「保守到几乎不误报」的一侧，
        // 并在 provenance 里写明是本轮推定值（不得伪装成规范原值）。
        ThresholdPolicy {
            gc_time_ratio_permille: 100,
            gc_per_minute: 12,
            top_method_share_permille: 400,
            blocked_ratio_permille: 300,
            downstream_share_permille: 600,
            safepoint_starved_ms: 200,
            heap_valley_bytes_per_second: 1_048_576,
            p99_latency_ms: 1_000,
            min_samples: 12,
        }
    }
}

impl ThresholdPolicy {
    /// 九个阈值的逐项出处，顺序必须与字段声明序**严格一致**（R-77 的可检面）。
    ///
    /// 用例 `threshold_provenance_lines_up_field_for_field` 断言：条目数 == 字段数、
    /// 名字逐个对得上、每条含 `§`。新增字段而忘补出处 ⇒ 当场判红。
    pub const fn provenance() -> [(&'static str, &'static str); 9] {
        [
            (
                "gc_time_ratio_permille",
                "JPA-04-011 §14.3 GC 开销示例（10% 量级）；本轮推定值，非规范原字面",
            ),
            (
                "gc_per_minute",
                "JPA-04-011 §12.2 GC Pause Spike 的频次面；本轮按 20 s 窗口折算推定",
            ),
            (
                "top_method_share_permille",
                "JPA-04-011 §14.1 CPU 热点；JPA-04-003 火焰图热点惯例 40% 自身时间",
            ),
            (
                "blocked_ratio_permille",
                "JPA-04-011 §14.4 锁竞争；JPA-02-006 §12 阻塞态占比口径",
            ),
            (
                "downstream_share_permille",
                "JPA-04-011 §15.2 下游依赖占比；60% 为「主要耗时在子 Span」的判定界",
            ),
            (
                "safepoint_starved_ms",
                "JPA-04-011 §14.7 Safepoint 停顿；对齐 -XX:+SafepointTimeout 的常用 200 ms 量级",
            ),
            (
                "heap_valley_bytes_per_second",
                "JPA-04-011 §14.2 内存保留：谷底单调上升 1 MiB/s 视为可疑（本轮推定值）",
            ),
            (
                "p99_latency_ms",
                "JPA-04-011 §15.1 尾延迟；1 s 为业务侧 SLA 常用界（本轮推定值）",
            ),
            (
                "min_samples",
                "JPA-04-011 §9.3 稳健统计窗口下界；12 点保证 MAD 非退化（本轮推定值）",
            ),
        ]
    }
}

// ## 落库侧的三则记录类型（WP-P8-003/004/006，JPA-04-011 §24.1/§24.2/§24.4）

// 上面四个类型是「判定结果」，§24 的 DDL 还要三张可查询的**登记表**：基线快照、
// 检测运行、异常证据引用。它们住 domain 而不是 `jpa-analysis-anomaly` 有两个硬理由：
//
// 1. **落库只能经 `data-access`**（`JPA-09-003 §4.4` 依赖方向），而 `data-access`
//    不得依赖任何 analysis crate——住在 analysis 里的类型无法被
//    [`jpa_storage`] 的 `EntityMapping` 覆盖（P7 的 `collection_session` 就是因此
//    挂账 **D-119**，本轮不得重犯）。
// 2. **根因侧要读基线**（`JPA-04-012 §7` 的证据来源含「偏离期望带」），而
//    `analysis-root-cause` 依 **C2** 绝不依赖 `analysis-anomaly`：跨层的只有
//    domain 类型，于是这三则是必须的而不是冗余。
//
// [`RollingBaseline`](jpa_analysis_anomaly) 那种**过程状态**（累加器、样本环、
// 隔离窗口清单）仍留在 analysis 侧，冻结为 [`PerformanceBaseline`] 才入库——
// 「谁持有不变量」与「谁能被查到」因此各自唯一。

/// 基线种类（JPA-04-011 §7.3 六类，逐字）。
///
/// 唯一出处在本模块：`jpa-analysis-anomaly::baseline` 以 `pub use` 复用，
/// **不再另建一份同名枚举**（两套种类标签就是 §24.1 `baseline_type` 列的第二套事实）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum BaselineKind {
    /// 滚动窗口基线（本轮已实装）。
    Rolling,
    /// 历史同期基线（本轮已实装，取自上一轮已冻结的滚动基线）。
    Historical,
    /// 黄金基线（POC 真值表给出的期望带）。
    Golden,
    /// 统计分位基线（§9 的 `[median - k·MAD, p95]` 带）。
    Statistical,
    /// 参考运行基线（同数据集内的另一窗口）。
    Reference,
    /// 季节性基线（STL / 周期项）—— **V1.1+，本轮 `Unsupported`**（**C8/O6**）。
    Seasonal,
}

impl BaselineKind {
    /// §7.3 六种种类。
    pub const ALL: [BaselineKind; 6] = [
        BaselineKind::Rolling,
        BaselineKind::Historical,
        BaselineKind::Golden,
        BaselineKind::Statistical,
        BaselineKind::Reference,
        BaselineKind::Seasonal,
    ];

    /// 本轮是否交付（`JPA-04-011 §30` V1.0 清单；`Seasonal` 不在其中）。
    pub const fn is_supported(self) -> bool {
        !matches!(self, BaselineKind::Seasonal)
    }

    /// 落库字面值（§24.1 `baseline_type` 列取值域）。
    pub const fn label(self) -> &'static str {
        match self {
            BaselineKind::Rolling => "ROLLING",
            BaselineKind::Historical => "HISTORICAL",
            BaselineKind::Golden => "GOLDEN",
            BaselineKind::Statistical => "STATISTICAL",
            BaselineKind::Reference => "REFERENCE",
            BaselineKind::Seasonal => "SEASONAL",
        }
    }

    /// 对应的 [`ExpectedSource`]（避免两套枚举语义漂移；映射是**唯一**出口）。
    pub const fn expected_source(self) -> ExpectedSource {
        match self {
            BaselineKind::Rolling => ExpectedSource::RollingBaseline,
            BaselineKind::Historical | BaselineKind::Reference => {
                ExpectedSource::HistoricalBaseline
            }
            BaselineKind::Golden => ExpectedSource::GoldenBaseline,
            BaselineKind::Statistical => ExpectedSource::StatisticalQuantile,
            BaselineKind::Seasonal => ExpectedSource::StatisticalQuantile,
        }
    }
}

/// 冻结基线快照（§24.1 `performance_baseline` 十七列，逐字）。
///
/// 「基线必须保留历史版本」（§24.5 第五条）由 [`Self::version`] 承载：同一
/// `(metric_id, target, kind)` 键下 version 单调递增，重算写新行而不是覆盖旧行。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PerformanceBaseline {
    /// 基线 ID（UUIDv7）。
    pub id: String,
    /// 所属指标身份（§5.2）。
    pub metric_id: MetricId,
    /// 基线归属实体。
    pub target: crate::relation::EntityRef,
    /// 种类（§7.3）。
    pub kind: BaselineKind,
    /// 负载档位（§6；与 [`crate::fingerprint::WorkloadClass`] 同一词汇表）。
    pub workload_class: crate::fingerprint::WorkloadClass,
    /// 环境指纹 canonical 串（**C3**：是列不是表）。
    pub environment_fingerprint: String,
    /// 工作负载指纹 canonical 串（§24.1 未给该列，本轮按 **D-257** 补，
    /// 理由是指纹必须与基线同行才能做「同指纹可比」判定）。
    pub workload_fingerprint: String,
    /// 版本号（§24.5 历史版本）。
    pub version: u32,
    /// 参与统计的样本数。
    pub sample_count: usize,
    /// 中位数。
    pub median: Presence<f64>,
    /// 均值。
    pub mean: Presence<f64>,
    /// 绝对中位差。
    pub mad: Presence<f64>,
    /// P95。
    pub p95: Presence<f64>,
    /// P99。
    pub p99: Presence<f64>,
    /// 基线自身质量（复用 `kernel::QualityState`，不建第二套分级）。
    pub quality: QualityState,
    /// 被污染隔离掉的窗口清单（§7.7；空清单也要可区分「未做隔离」）。
    pub isolated_windows: Vec<String>,
    /// 计算口径版本（重算依据，§24.5「检测结果必须可重算」）。
    pub recipe: String,
    /// 覆盖的观测窗口。
    pub window: ObservationWindow,
}

impl PerformanceBaseline {
    /// 本行的**提升列**清单（= `performance_baseline` 表除通用列以外的全部列）。
    ///
    /// 与 §24.1 的十七列有两处差异，均已登记：
    /// · §24.1 的 `created_at TEXT NOT NULL` 不重建（通用列已是 `created_at INTEGER`，
    ///   同一事实不得两个存储），`version` 让位给通用行版本列、基线自身版本号叫
    ///   `baseline_version`（以上 **D-271**）；
    /// · `workload_fingerprint` / `isolated_windows_json` / `recipe` / `window_start` /
    ///   `window_end` 五列是 §24.1 未给而 §6/§7.7/§24.5 必需的（**D-257**）。
    ///
    /// 本清单的**定义**是「映射侧写了哪些列」，不是「§24.1 写了哪些列」：
    /// `crates/data-access/tests/entity_store.rs` 拿它与 `declared_columns` 对账，
    /// 两者分叉就是「装配期自检通过、运行期 no such column」。
    pub const COLUMN_NAMES: [&'static str; 19] = [
        "metric_id",
        "target_type",
        "target_id",
        "baseline_type",
        "workload_class",
        "environment_fingerprint",
        "workload_fingerprint",
        "baseline_version",
        "sample_count",
        "median_value",
        "mean_value",
        "mad_value",
        "p95_value",
        "p99_value",
        "quality",
        "isolated_windows_json",
        "recipe",
        "window_start",
        "window_end",
    ];

    /// 五个统计量的字面值列名（写侧与对账侧共用一份，防「漏写一列」）。
    pub const STATISTIC_COLUMNS: [&'static str; 5] = [
        "median_value",
        "mean_value",
        "mad_value",
        "p95_value",
        "p99_value",
    ];

    /// 统计口径版本（§24.5「检测结果必须可重算」的溯源列）。
    ///
    /// 串里写死分位算法与尺度估计法，因此基线行能回答「当时怎么算的」而不只
    /// 是「算出了什么」；换统计核必须同时改本串，否则旧行会被新口径误读。
    pub const RECIPE: &'static str = "baseline/v1+welford+linear-percentile+mad";

    /// 该基线是否足以给出期望带（样本不足或质量不可用时一律 `false`，
    /// 调用方必须落 `NOT_ENOUGH_SAMPLES` 而不是拿空带继续判异常，R-77）。
    pub fn can_bound(&self, min_samples: usize) -> bool {
        self.sample_count >= min_samples
            && self.kind.is_supported()
            && self.quality.supports_conclusion()
            && !matches!(self.median, Presence::Absent(_))
    }
}

/// 一次检测运行（§24.2 `detection_run` 十列 + 计数面）。
///
/// 「检测结果必须可重算」（§24.5）意味着报告里的每个异常都要能回指到一次运行，
/// 因此运行行必须携带检测器/规则/模型三个版本串，缺一个就无法复算。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DetectionRun {
    /// 运行 ID（UUIDv7）。
    pub id: String,
    /// 被检测实体。
    pub target: crate::relation::EntityRef,
    /// 检测器类型（§25.2 六类检测器的标识）。
    pub detector_type: String,
    /// 规则版本（静态阈值臂；与 [`ThresholdPolicy`] 的常量出处同版本）。
    pub rule_version: Option<String>,
    /// 模型版本（统计臂；`None` = 本轮未用统计模型）。
    pub model_version: Option<String>,
    /// 运行状态标签（§24.2 `status` 列，取 `kernel` 的任务态词汇而不是新造一套）。
    pub run_status: String,
    /// 本次运行覆盖的时间窗（§24.2 `start_time` NOT NULL / `end_time` 可空）。
    ///
    /// 它是 §24.5「检测结果必须可重算」的一半：没有窗口，同一数据集上的
    /// 多次运行就无法区分。【落库口径】「窗口还开着」由
    /// [`ObservationWindow::boundaries`] 表达，而不是把 `end_time` 留 NULL：
    /// [`crate::temporal::ObservationWindow`] 的 `end` 是必填 `Timestamp`，
    /// 因此映射侧总是写真实毫秒值（NULL 只会出现在「根本没有窗口」这种
    /// 本类型不允许的构造里）。
    pub window: ObservationWindow,
    /// 本次运行的输入质量（§21.2，必填）。
    pub quality: Option<DetectionQuality>,
    /// 参与判定的候选数（去重前）。
    pub candidate_count: usize,
    /// 定级后落为正式异常的数量。
    pub anomaly_count: usize,
    /// 被 §19.5 抑制的数量。
    pub suppressed_count: usize,
    /// 数据来源数据集（可追溯，§24.5 第三条「原始指标与检测结果分离」）。
    pub dataset_id: Option<String>,
    /// 引擎版本。
    pub engine_version: String,
}

impl DetectionRun {
    /// 本行的提升列清单（不含主键 `id` 与通用 `status`）。
    ///
    /// §24.2 只给了十列：`candidate_count` / `anomaly_count` / `suppressed_count`
    /// 三列是 §20 「误报/漏报基线」与 §19.5 抑制可审计的最小面（**D-257**），
    /// `dataset_id` 是 §24.5 第三条「原始指标与检测结果分离」的回指列。
    pub const COLUMN_NAMES: [&'static str; 13] = [
        "target_type",
        "target_id",
        "detector_type",
        "rule_version",
        "model_version",
        "engine_version",
        "start_time",
        "end_time",
        "candidate_count",
        "anomaly_count",
        "suppressed_count",
        "dataset_id",
        "quality_json",
    ];

    /// 抑制率（千分数）：误报率的可检面，§20 评价指标之一。
    pub fn suppression_permille(&self) -> u32 {
        if self.candidate_count == 0 {
            0
        } else {
            ((self.suppressed_count as u64 * 1000) / self.candidate_count as u64).min(1000) as u32
        }
    }
}

/// 异常→证据的稳定引用（§24.4 `anomaly_evidence` 七列）。
///
/// 与 [`crate::finding::Evidence`] 的区别：后者挂在 Finding 上并带定位器与极性，
/// 而 §24.4 只要求「异常由哪条观测证据支撑」的可回查指针。两者共表会把
/// `finding_id` 写成异常 ID（假外键），因此按规范另开一列而**不是**复用映射。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AnomalyEvidence {
    /// 关系行 ID（`{anomaly_id}#{ordinal}` 派生，保证重导入幂等）。
    pub id: String,
    /// 所属异常。
    pub anomaly_id: String,
    /// 证据类型（取 `finding::EvidenceKind` 的标签词汇，不新造）。
    pub evidence_type: String,
    /// 数据来源（§24.4 `source_id`）。
    pub source_id: String,
    /// 关联指标（可空：非指标类证据无指标身份）。
    pub metric_id: Option<MetricId>,
    /// 指向原始记录的稳定引用（§24.5 第二条「大规模时间序列走列式文件」）。
    pub evidence_ref: String,
    /// 该证据自身质量。
    pub quality: QualityState,
}

impl AnomalyEvidence {
    /// 本行的提升列清单（§24.4 七列减去主键 `id` 与通用 `created_at`）。
    pub const COLUMN_NAMES: [&'static str; 6] = [
        "anomaly_id",
        "evidence_type",
        "source_id",
        "metric_id",
        "evidence_ref",
        "quality",
    ];

    /// 派生行 ID：同一异常的证据序号稳定，重导入不会造出新行。
    #[must_use]
    pub fn derived_id(anomaly_id: &str, ordinal: usize) -> String {
        format!("{anomaly_id}#{ordinal}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // 仅在构造观测窗口夹具时用到，放进 lib 作用域会是未使用导入。
    use jpa_kernel::Timestamp;

    #[test]
    fn the_anomaly_type_lexicon_is_the_ten_section_42_categories_verbatim() {
        // §4.2 的树只有十个，且顺序即对账顺序。多一个少一个都是把「类型」和
        // 「信号维度」混掉了（D-269）。
        let labels: Vec<&str> = AnomalyType::ALL.iter().map(|t| t.label()).collect();
        assert_eq!(
            labels,
            vec![
                "METRIC_ANOMALY",
                "TREND_ANOMALY",
                "CHANGE_POINT_ANOMALY",
                "DISTRIBUTION_ANOMALY",
                "CORRELATION_ANOMALY",
                "RESOURCE_ANOMALY",
                "RUNTIME_ANOMALY",
                "LATENCY_ANOMALY",
                "THROUGHPUT_ANOMALY",
                "REGRESSION_ANOMALY",
            ]
        );
        let mut dedup = labels.clone();
        dedup.dedup();
        assert_eq!(dedup.len(), 10);
    }

    #[test]
    fn the_lifecycle_transition_table_is_exactly_the_section_19_diagram() {
        // §19.1 mermaid 的九条边逐条复算；任何一条被「顺手加上」都会在此判红。
        let edges: Vec<(&str, &str)> = AnomalyState::ALL
            .iter()
            .flat_map(|from| {
                from.allowed_transitions()
                    .iter()
                    .map(move |to| (from.label(), to.label()))
            })
            .collect();
        assert_eq!(
            edges,
            vec![
                ("DETECTED", "ACTIVE"),
                ("ACTIVE", "PERSISTING"),
                ("ACTIVE", "SUPPRESSED"),
                ("PERSISTING", "RECOVERING"),
                ("PERSISTING", "SUPPRESSED"),
                ("RECOVERING", "RESOLVED"),
                ("SUPPRESSED", "ACTIVE"),
            ],
            "§19.1 的九条边（去 `[*]`）必须逐条存在；本表按状态声明序生成，与 mermaid 书写序无关"
        );
        // 终态只有一个，且 `RESOLVED` 之后不得再有任何状态（§19.1 `RESOLVED --> [*]`）。
        assert_eq!(
            AnomalyState::ALL.iter().filter(|s| s.is_terminal()).count(),
            1
        );
    }

    #[test]
    fn a_fresh_lifecycle_never_claims_a_resolution_time() {
        // 反证面：若构造器把七个时刻都填成同一时间戳，本断言判红——
        // 「新建异常已有 resolved_at」是生命周期建模最典型的自相矛盾。
        let lifecycle = AnomalyLifecycle::just_detected(1_700_000_000);
        assert!(matches!(lifecycle.first_detected, Presence::Measured(_)));
        assert!(!matches!(lifecycle.resolved_at, Presence::Measured(_)));
        assert!(!matches!(lifecycle.activated_at, Presence::Measured(_)));
        assert!(!lifecycle.has_suppression_history());
    }

    #[test]
    fn coverage_keeps_numerator_and_denominator_apart() {
        // R-82：折叠成单一百分比就丢掉了「少采了一件」这个事实。
        let half = CoverageRatio { got: 3, want: 6 };
        let full = CoverageRatio { got: 6, want: 6 };
        assert!(!half.is_complete());
        assert!(full.is_complete());
        assert_eq!(half.permille(), 500);
        assert_eq!(full.permille(), 1000);
        assert_eq!(CoverageRatio { got: 0, want: 0 }.permille(), 0);
    }

    #[test]
    fn comparability_has_a_single_normative_source() {
        // WP-P8-007 硬门的反证面：可比性只能有一个出处。
        // 若本模块重新定义了 Comparability 枚举，这里会出现两个不同的 label 集合。
        assert_eq!(ComparableState::Direct.label(), "DIRECT");
        assert!(ComparableState::Mapped.is_comparable());
        assert!(
            !ComparableState::Indeterminate(jpa_kernel::IndeterminateReason::NoClockMapping)
                .is_comparable()
        );
    }

    #[test]
    fn threshold_provenance_lines_up_field_for_field() {
        // R-77 的可检面：出处清单与字段名逐个对齐且每条含节号。
        let provenance = ThresholdPolicy::provenance();
        let names: Vec<&str> = provenance.iter().map(|(name, _)| *name).collect();
        let expected = [
            "gc_time_ratio_permille",
            "gc_per_minute",
            "top_method_share_permille",
            "blocked_ratio_permille",
            "downstream_share_permille",
            "safepoint_starved_ms",
            "heap_valley_bytes_per_second",
            "p99_latency_ms",
            "min_samples",
        ];
        assert_eq!(names, expected, "阈值出处清单与字段名不同序");
        assert!(
            provenance.iter().all(|(_, why)| why.contains('§')),
            "有阈值缺规范节号出处"
        );
        assert!(
            provenance.iter().all(|(_, why)| why.chars().count() >= 20),
            "有阈值出处过短，无法复核"
        );
    }

    #[test]
    fn the_three_registration_records_round_trip_through_owned_serde() {
        // Stage 3 的隐形前置：`EntityMapping: DeserializeOwned`。
        // 指纹那三个带 `&'static str` 的记录曾因 `'de: 'static` 失去该界，
        // 登记侧三则同样带枚举与 `Presence`，必须在入库前就钉住。
        fn assert_deserialize_owned<T: serde::de::DeserializeOwned>() {}
        assert_deserialize_owned::<PerformanceBaseline>();
        assert_deserialize_owned::<DetectionRun>();
        assert_deserialize_owned::<AnomalyEvidence>();
        assert_deserialize_owned::<BaselineKind>();
        // 根因侧同理：`VerificationPlanRecord` / `DiagnosticSession` / `EvidenceRelation`
        // 都要能过 `EntityMapping: DeserializeOwned` 门禁。
        assert_deserialize_owned::<crate::root_cause::VerificationPlanRecord>();
        assert_deserialize_owned::<crate::root_cause::DiagnosticSession>();
        assert_deserialize_owned::<crate::root_cause::EvidenceRelation>();
    }

    #[test]
    fn baseline_kind_labels_are_the_six_section_73_kinds() {
        let labels: Vec<&str> = BaselineKind::ALL.iter().map(|kind| kind.label()).collect();
        assert_eq!(
            labels,
            vec![
                "ROLLING",
                "HISTORICAL",
                "GOLDEN",
                "STATISTICAL",
                "REFERENCE",
                "SEASONAL"
            ]
        );
        // **C8/O6**：只裁掉季节性一种，扩面必须先改 ADR-009。
        let unsupported: Vec<BaselineKind> = BaselineKind::ALL
            .iter()
            .copied()
            .filter(|kind| !kind.is_supported())
            .collect();
        assert_eq!(unsupported, vec![BaselineKind::Seasonal]);
        // 种类→来源的映射是全函数且不落 `StaticRule`（静态规则不是基线）。
        for kind in BaselineKind::ALL {
            assert_ne!(kind.expected_source(), ExpectedSource::StaticRule);
        }
    }

    #[test]
    fn a_sparse_baseline_is_stored_but_cannot_bound() {
        // §7.3「无基线不得判定」在存储侧的形态：行可以存在（版本历史需要它），
        // 但 `can_bound` 必须为假。若两者被合并成一个「不可用就不写」的逻辑，
        // 基线历史就会丢，R-77 的「先定后测」无法复核。
        let none = Presence::<f64>::Absent(AbsentReason::NotRequested);
        use jpa_kernel::{ClockDomainId, RawUnit, TimeScale};
        let ts = |value: i64| {
            Timestamp::from_raw(
                value,
                RawUnit::Millisecond,
                ClockDomainId::host_wall_clock(),
                TimeScale::UnixTime,
            )
        };
        let target =
            crate::relation::EntityRef::new(crate::relation::EntityType::JvmInstance, "jvm-1")
                .expect("非空实体身份");
        let record = PerformanceBaseline {
            id: "bl-1".into(),
            metric_id: MetricId::new(),
            target: target.clone(),
            kind: BaselineKind::Rolling,
            workload_class: crate::fingerprint::WorkloadClass::Unknown,
            environment_fingerprint: "env".into(),
            workload_fingerprint: "wl".into(),
            version: 1,
            sample_count: 3,
            median: none.clone(),
            mean: none.clone(),
            mad: none.clone(),
            p95: none.clone(),
            p99: none,
            quality: QualityState::Unavailable,
            isolated_windows: Vec::new(),
            recipe: PerformanceBaseline::RECIPE.into(),
            window: ObservationWindow::new(
                ts(1_700_000_000_000),
                ts(1_700_000_060_000),
                crate::temporal::BoundaryType::ClosedClosed,
            ),
        };
        assert!(!record.can_bound(ThresholdPolicy::default().min_samples));
        // 列清单与结构体字段逐一对得上：提升列清单**不含**主键 `id` 与通用列，
        // 因为那部分由 `EntityMapping` 的通用列写入；两侧数字不同不是错，而是
        // 「一列一个来源」的审计面（`data-access` 侧再与 `declared_columns` 对账）。
        assert_eq!(PerformanceBaseline::COLUMN_NAMES.len(), 19);
        assert_eq!(PerformanceBaseline::STATISTIC_COLUMNS.len(), 5);
        assert_eq!(DetectionRun::COLUMN_NAMES.len(), 13);
        assert_eq!(AnomalyEvidence::COLUMN_NAMES.len(), 6);
    }

    #[test]
    fn anomaly_evidence_ids_are_derived_and_idempotent() {
        // §24.5「异常生命周期事件不可覆盖」建立在行身份稳定上：
        // 重导入必须落在同一主键上，否则同一证据会被当成两条新事实。
        let first = AnomalyEvidence::derived_id("anomaly-1", 0);
        let again = AnomalyEvidence::derived_id("anomaly-1", 0);
        assert_eq!(first, again);
        assert_ne!(first, AnomalyEvidence::derived_id("anomaly-1", 1));
        assert_eq!(first, "anomaly-1#0");
    }

    #[test]
    fn suppression_rate_keeps_zero_candidates_at_zero_not_infinity() {
        let empty = DetectionRun {
            id: "run-1".into(),
            target: crate::relation::EntityRef::new(
                crate::relation::EntityType::JvmInstance,
                "jvm-1",
            )
            .expect("非空实体身份"),
            detector_type: "static-threshold".into(),
            rule_version: Some("v1".into()),
            model_version: None,
            run_status: "COMPLETED".into(),
            window: ObservationWindow::new(
                Timestamp::from_unix_millis(1_700_000_000_000),
                Timestamp::from_unix_millis(1_700_000_060_000),
                crate::temporal::BoundaryType::ClosedClosed,
            ),
            quality: None,
            candidate_count: 0,
            anomaly_count: 0,
            suppressed_count: 0,
            dataset_id: None,
            engine_version: "p8-1.0".into(),
        };
        assert_eq!(empty.suppression_permille(), 0, "零候选不得除零或报 100%");
    }

    #[test]
    fn finding_and_anomaly_are_not_the_same_thing() {
        // §4.5：Anomaly 是观测异常，Finding 是有分析语义的结论。
        // 本类型的构造面里**没有** Finding，只有一个可选 `finding_ref` 指针。
        let fields = PerformanceAnomaly::FIELD_NAMES;
        assert!(!fields.iter().any(|f| f.contains("finding_status")));
        assert!(fields.contains(&"detector_version"));
        assert_eq!(
            fields.len(),
            14,
            "§4.3 十三项 + quality 一项，字段数变动须复核"
        );
        let candidate = AnomalyCandidate::FIELD_NAMES;
        assert!(candidate.contains(&"finding_ref"));
        assert!(!candidate.contains(&"finding"));
    }
}
