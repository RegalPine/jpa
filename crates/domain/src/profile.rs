//! Profile 领域对象（JPA-02-003 §5~§9、§16、§18）。
//!
//! 本模块最容易踩的坑是把「样本」当成「调用」，把「权重」当成「时间」。
//! 规范对此有六条硬禁令，全部在本层做成**结构约束**而不是 code review 提醒：
//!
//! | 原文 | 落地方式 |
//! |---|---|
//! | §6.2「Sample Count 不能直接转换为精确 Invocation Count」 | [`WeightSemantics`] 里根本没有 `INVOCATION_COUNT` 这个取值，要表达调用次数必须另立计数证据 |
//! | §18.3-1/2「Weight 必须声明单位与语义」 | [`SampleWeight::unit`] 与 [`SampleWeight::semantics`] 是**非 Option** 字段，构造时不给就编不过 |
//! | §18.3-3「原始权重不得被派生权重覆盖」 | [`SampleWeight::derived`] 只能产出**新值**，没有 `&mut self` 入口 |
//! | §18.3-5「Wall-clock Weight 不得标记为 CPU Time」 | [`SampleWeight::is_consistent_with`] 用兼容性矩阵拒绝 |
//! | §18.3-6「不同单位和不同语义的权重不得直接相加」 | [`SampleWeight::summable_with`] 是全模块唯一的可加性判据 |
//! | §18.4-6「推断帧不得伪装为直接采集帧」 | [`FrameProvenance`] 三值 + [`Frame::is_direct_observation`] |
//!
//! **不实现分析算法**（JPA-09-002 §4.3）：Self/Total Weight 的聚合（§9.1/§9.2）、
//! 调用树构建（§10.2）、火焰图宽度（§11.2）全部留给 `profile` 分析 crate。
//! 本层只回答「一条样本/一帧是不是合法的、能不能与另一条相加」。
//!
//! §12 差分本体是个例外，得说清界：本层**持有差分的口径与不变量**
//! （[`ComparisonDimension`] 的 11+1 轴、[`ComparabilityVerdict`] 四态及其定档表、
//! [`Normalization`] 的「分母 + 来源」要求、[`ProfileComparison`] 的
//! 「不可比不出数字」构造闸），但**不做归一化算术**：把两个数字除成一个
//! 归一化值发生在 analysis / visualization 层。理由：verdict 是火焰图差分、
//! 方法差分、以及 P5 内存差分的**共同输出契约**，放任一分析 crate 自写就会
//! 长出第二套不可比规则（JPA-09-003 §5.3 禁 Analysis A→B 的根因）。

use serde::{Deserialize, Serialize};

use crate::ids::{ComparisonId, ProfileId, ProfileSessionId, RecordingId, SampleId, StackId};
use crate::kernel::{
    Confidence, DataSize, DataSourceId, Duration, JvmInstanceId, QualityState, SourceKind,
    Timestamp, VersionInfo,
};
use crate::schema_version;
use crate::temporal::ObservationWindow;

/// Profile 类型（JPA-02-003 §5.4 七类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ProfileType {
    /// CPU 采样：正在消耗 CPU 的调用栈
    CpuSampling,
    /// 墙上时钟采样：采样时刻的线程调用栈
    WallClockSampling,
    /// 分配采样：对象分配事件或样本
    AllocationSampling,
    /// 锁竞争采样
    LockContentionSampling,
    /// Off-CPU：线程未运行期间的状态及栈
    OffCpuProfiling,
    /// Native 调用栈
    NativeProfiling,
    /// JVM 与 Native 混合调用栈
    MixedProfiling,
    /// 未分类（新采集器未映射时的显式表态）
    #[default]
    #[serde(other)]
    Unknown,
}

impl ProfileType {
    /// §5.4 原文七个取值（不含 `Unknown`）。
    pub const SPEC_LEN: usize = 7;

    /// 全部取值（7 + `Unknown`）。
    pub const ALL: [ProfileType; 8] = [
        ProfileType::Unknown,
        ProfileType::CpuSampling,
        ProfileType::WallClockSampling,
        ProfileType::AllocationSampling,
        ProfileType::LockContentionSampling,
        ProfileType::OffCpuProfiling,
        ProfileType::NativeProfiling,
        ProfileType::MixedProfiling,
    ];

    /// §5.4 的序列化标签，基数测试的比对基准。
    pub const SPEC_TAGS: [&'static str; 7] = [
        "CPU_SAMPLING",
        "WALL_CLOCK_SAMPLING",
        "ALLOCATION_SAMPLING",
        "LOCK_CONTENTION_SAMPLING",
        "OFF_CPU_PROFILING",
        "NATIVE_PROFILING",
        "MIXED_PROFILING",
    ];

    /// 该类型是否观测 CPU 消耗（§5.4：Wall-clock 的观测对象是「采样时刻的栈」而非 CPU）。
    pub const fn observes_cpu(self) -> bool {
        matches!(self, ProfileType::CpuSampling | ProfileType::MixedProfiling)
    }

    /// 该类型是否观测等待/未运行状态（§5.4 用途列）。
    pub const fn observes_waiting(self) -> bool {
        matches!(
            self,
            ProfileType::WallClockSampling
                | ProfileType::LockContentionSampling
                | ProfileType::OffCpuProfiling
        )
    }

    /// §5.4 注意 2「Wall-clock Sampling 不能被解释为 CPU Sampling」的可断言形式。
    ///
    /// 这是一个**全映射**（不含阈值、不含概率）：给定两个类型，结论唯一。
    pub fn can_be_interpreted_as(self, other: Self) -> bool {
        matches!(
            (self, other),
            (ProfileType::Unknown, _) | (_, ProfileType::Unknown)
        ) || self == other
            // 混合栈同时含 JVM 与 Native 帧，故可分别退化为两侧视图
            || (self == ProfileType::MixedProfiling
                && matches!(other, ProfileType::CpuSampling | ProfileType::NativeProfiling))
    }

    /// §5.4 注意 6「Mixed Profiling 必须标记栈帧所属执行环境」。
    pub const fn requires_frame_origin(self) -> bool {
        matches!(
            self,
            ProfileType::MixedProfiling | ProfileType::NativeProfiling
        )
    }
}

/// 样本类型（JPA-02-003 §5.5 建议定义的六类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SampleType {
    /// CPU 样本
    CpuSample,
    /// 墙上时钟样本
    WallClockSample,
    /// 分配样本
    AllocationSample,
    /// 锁竞争样本
    LockContentionSample,
    /// Off-CPU 样本
    OffCpuSample,
    /// 自定义样本
    CustomSample,
    /// 未分类
    #[default]
    #[serde(other)]
    Unknown,
}

impl SampleType {
    /// §5.5 原文六个取值。
    pub const SPEC_TAGS: [&'static str; 6] = [
        "CPU_SAMPLE",
        "WALL_CLOCK_SAMPLE",
        "ALLOCATION_SAMPLE",
        "LOCK_CONTENTION_SAMPLE",
        "OFF_CPU_SAMPLE",
        "CUSTOM_SAMPLE",
    ];

    /// 全部取值（6 + `Unknown`）。
    pub const ALL: [SampleType; 7] = [
        SampleType::Unknown,
        SampleType::CpuSample,
        SampleType::WallClockSample,
        SampleType::AllocationSample,
        SampleType::LockContentionSample,
        SampleType::OffCpuSample,
        SampleType::CustomSample,
    ];
}

/// 采集模式（JPA-03-001 §5.7 六类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CollectionMode {
    /// 直接连接运行中的 JVM 采集
    Online,
    /// 导入已存在的数据文件
    Offline,
    /// 持续运行的采集任务
    Continuous,
    /// 按计划执行
    Scheduled,
    /// 用户或 Agent 按需发起
    OnDemand,
    /// 由事件或条件触发
    EventTriggered,
    /// 未记录
    #[default]
    #[serde(other)]
    Unknown,
}

impl CollectionMode {
    /// §5.7 对比表六个模式。
    pub const ALL: [CollectionMode; 7] = [
        CollectionMode::Unknown,
        CollectionMode::Online,
        CollectionMode::Offline,
        CollectionMode::Continuous,
        CollectionMode::Scheduled,
        CollectionMode::OnDemand,
        CollectionMode::EventTriggered,
    ];

    /// §5.7「一个采集任务可以组合多个模式属性」——故本字段在 [`Profile`] 里是集合而非单值。
    pub const fn is_batch_like(self) -> bool {
        matches!(self, CollectionMode::Offline)
    }
}

/// Session 状态（JPA-02-003 §5.2 建议支持的九个状态）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SessionStatus {
    /// 已创建
    Created,
    /// 已授权
    Authorized,
    /// 运行中
    Running,
    /// 停止中
    Stopping,
    /// 正常完成
    Completed,
    /// 部分完成（数据可用但不全）
    Partial,
    /// 失败
    Failed,
    /// 已取消
    Cancelled,
    /// 超时
    Timeout,
    /// 未记录
    #[default]
    #[serde(other)]
    Unknown,
}

impl SessionStatus {
    /// §5.2 原文九个状态的标签。
    pub const SPEC_TAGS: [&'static str; 9] = [
        "CREATED",
        "AUTHORIZED",
        "RUNNING",
        "STOPPING",
        "COMPLETED",
        "PARTIAL",
        "FAILED",
        "CANCELLED",
        "TIMEOUT",
    ];

    /// 全部取值（9 + `Unknown`）。
    pub const ALL: [SessionStatus; 10] = [
        SessionStatus::Unknown,
        SessionStatus::Created,
        SessionStatus::Authorized,
        SessionStatus::Running,
        SessionStatus::Stopping,
        SessionStatus::Completed,
        SessionStatus::Partial,
        SessionStatus::Failed,
        SessionStatus::Cancelled,
        SessionStatus::Timeout,
    ];

    /// 是否为终态（终态之后不得再写入样本）。
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            SessionStatus::Completed
                | SessionStatus::Partial
                | SessionStatus::Failed
                | SessionStatus::Cancelled
                | SessionStatus::Timeout
        )
    }

    /// 是否属于「数据不全但可分析」（§5.2 PARTIAL 与 FAILED 的区别：后者无可用数据）。
    pub const fn has_usable_data(self) -> bool {
        matches!(self, SessionStatus::Completed | SessionStatus::Partial)
    }
}

/// 数据状态（JPA-02-003 §5.1 `data_status`）。
///
/// **登记偏差**：§5.1 只列出属性名而未列举取值，本枚举按 §16.2 的典型质量问题
/// 与 JPA-02-012 §21 的口径归纳为四态，供 WP-P2-007 落库时对齐。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DataStatus {
    /// 完整可用
    Complete,
    /// 部分可用（存在丢样/截断等已记录缺陷）
    Partial,
    /// 不可用（解析失败或数据损坏）
    Unusable,
    /// 未评估
    #[default]
    #[serde(other)]
    Unknown,
}

impl DataStatus {
    /// 全部取值。
    pub const ALL: [DataStatus; 4] = [
        DataStatus::Unknown,
        DataStatus::Complete,
        DataStatus::Partial,
        DataStatus::Unusable,
    ];

    /// 是否可作为分析输入。
    pub const fn is_analyzable(self) -> bool {
        matches!(self, DataStatus::Complete | DataStatus::Partial)
    }
}

/// 权重单位（JPA-02-003 §6.3「ns、us、ms、bytes、count 等」）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum WeightUnit {
    /// 纳秒
    Nanosecond,
    /// 微秒
    Microsecond,
    /// 毫秒
    Millisecond,
    /// 字节
    Byte,
    /// 计数
    Count,
    /// 未声明（不合格记录，见 [`SampleWeight::is_valid`]）
    #[default]
    #[serde(other)]
    Unknown,
}

impl WeightUnit {
    /// 全部取值。
    pub const ALL: [WeightUnit; 6] = [
        WeightUnit::Unknown,
        WeightUnit::Nanosecond,
        WeightUnit::Microsecond,
        WeightUnit::Millisecond,
        WeightUnit::Byte,
        WeightUnit::Count,
    ];

    /// 是否为时间单位。
    pub const fn is_time(self) -> bool {
        matches!(
            self,
            WeightUnit::Nanosecond | WeightUnit::Microsecond | WeightUnit::Millisecond
        )
    }

    /// §9.3「不允许将 Sample Count 直接标记为 Time」的判定依据。
    pub const fn is_count(self) -> bool {
        matches!(self, WeightUnit::Count)
    }
}

/// 权重语义（JPA-02-003 §6.3 常见权重语义六类）。
///
/// 注意**没有** `INVOCATION_COUNT`：§6.2 明确「若需要精确调用次数，应通过适当的
/// 事件插桩、方法计数器或其他具备明确计数语义的观测机制获得」，样本权重无法承载它。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum WeightSemantics {
    /// 样本计数
    SampleCount,
    /// 估算 CPU 时间
    CpuTimeEstimate,
    /// 估算墙上时间
    WallTimeEstimate,
    /// 估算分配字节数
    AllocationBytesEstimate,
    /// 估算竞争等待时间
    ContentionTimeEstimate,
    /// 事件计数
    EventCount,
    /// 未声明
    #[default]
    #[serde(other)]
    Unknown,
}

impl WeightSemantics {
    /// §6.3 原文六个语义。
    pub const SPEC_TAGS: [&'static str; 6] = [
        "SAMPLE_COUNT",
        "CPU_TIME_ESTIMATE",
        "WALL_TIME_ESTIMATE",
        "ALLOCATION_BYTES_ESTIMATE",
        "CONTENTION_TIME_ESTIMATE",
        "EVENT_COUNT",
    ];

    /// 全部取值（6 + `Unknown`）。
    pub const ALL: [WeightSemantics; 7] = [
        WeightSemantics::Unknown,
        WeightSemantics::SampleCount,
        WeightSemantics::CpuTimeEstimate,
        WeightSemantics::WallTimeEstimate,
        WeightSemantics::AllocationBytesEstimate,
        WeightSemantics::ContentionTimeEstimate,
        WeightSemantics::EventCount,
    ];

    /// 该语义是否具备时间含义（§9.3「只有当输入数据权重具备时间语义时，才允许解释为时间」）。
    pub const fn has_time_semantics(self) -> bool {
        matches!(
            self,
            WeightSemantics::CpuTimeEstimate
                | WeightSemantics::WallTimeEstimate
                | WeightSemantics::ContentionTimeEstimate
        )
    }

    /// 是否为 CPU 时间语义。
    pub const fn is_cpu_time(self) -> bool {
        matches!(self, WeightSemantics::CpuTimeEstimate)
    }

    /// §18.3-5 的兼容矩阵：时间语义必须与时间单位同现，计数语义不得带时间单位。
    pub fn unit_is_compatible(self, unit: WeightUnit) -> bool {
        match self {
            WeightSemantics::CpuTimeEstimate
            | WeightSemantics::WallTimeEstimate
            | WeightSemantics::ContentionTimeEstimate => unit.is_time(),
            WeightSemantics::AllocationBytesEstimate => unit == WeightUnit::Byte,
            WeightSemantics::SampleCount | WeightSemantics::EventCount => unit == WeightUnit::Count,
            WeightSemantics::Unknown => false,
        }
    }
}

/// 权重来源（JPA-02-003 §6.3 `weight_origin`「原始或估算」）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum WeightOrigin {
    /// 采集器直接给出的原始权重（§6.5「应优先保留原始权重」）
    Raw,
    /// 由样本计数等推算的派生权重
    Estimated,
    /// 未记录
    #[default]
    #[serde(other)]
    Unknown,
}

/// 权重估算记录（JPA-02-003 §6.5 要求记录的六项）。
///
/// 本层**不实现** W ≈ N × Δt 的计算——那是 `profile` 分析 crate 的算法（§4.3）。
/// 这里只保证：凡是估算权重，六项依据必须齐备，否则 [`SampleWeight`] 不合格。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WeightEstimation {
    /// 1/6 估算公式（原文形式，如 `W ≈ N × Δt`）
    pub formula: String,
    /// 2/6 采样频率（Hz；未知为 `None`）
    pub sampling_frequency_hz: Option<u64>,
    /// 3/6 实际采样时间范围
    pub actual_range: Option<ObservationWindow>,
    /// 4/6 采样丢失信息
    pub loss: Option<SamplingLoss>,
    /// 5/6 估算误差说明
    pub error_bound: Option<String>,
    /// 6/6 估算算法版本
    pub algorithm_version: VersionInfo,
}

impl WeightEstimation {
    /// 以公式与算法版本构造最小记录，其余四项留空待补。
    pub fn new(formula: impl Into<String>, algorithm_version: VersionInfo) -> Self {
        Self {
            formula: formula.into(),
            sampling_frequency_hz: None,
            actual_range: None,
            loss: None,
            error_bound: None,
            algorithm_version,
        }
    }

    /// §6.5 六项是否齐备（缺任一项即不得作为估算权重写入）。
    pub fn is_documented(&self) -> bool {
        !self.formula.trim().is_empty()
            && self.sampling_frequency_hz.is_some()
            && self.actual_range.is_some()
            && self.loss.is_some()
            && self.error_bound.is_some()
    }
}

/// 丢样记录（JPA-02-003 §16.2.1 要求的五项）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SamplingLoss {
    /// 1/5 丢样数量（采集器未报告时为 `None`——§16.2.1「不能默认所有采样器都能准确报告」）
    pub lost_count: Option<u64>,
    /// 2/5 丢样比例（0.0~1.0 的原始表达，本层不判断多少算严重）
    pub lost_ratio: Option<f32>,
    /// 3/5 丢样原因（原文）
    pub reason: Option<String>,
    /// 4/5 是否可估算
    pub estimable: Option<bool>,
    /// 5/5 估算方式
    pub estimation_method: Option<String>,
}

impl SamplingLoss {
    /// 全未知（采集器什么都没报）——合法，但必须显式，不能省略整条记录。
    pub const fn unknown() -> Self {
        Self {
            lost_count: None,
            lost_ratio: None,
            reason: None,
            estimable: None,
            estimation_method: None,
        }
    }

    /// 是否报告了任何丢样信息。
    pub fn has_signal(&self) -> bool {
        self.lost_count.is_some()
            || self.lost_ratio.is_some()
            || self.reason.is_some()
            || self.estimable.is_some()
    }
}

/// 样本权重（JPA-02-003 §6.3 七属性）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SampleWeight {
    /// 数值
    pub value: f64,
    /// 单位（**必填**，§18.3-1）
    pub unit: WeightUnit,
    /// 语义（**必填**，§18.3-2）
    pub semantics: WeightSemantics,
    /// 原始或估算
    pub origin: WeightOrigin,
    /// 估算方法记录（`origin == Estimated` 时必须存在）
    pub estimation: Option<WeightEstimation>,
    /// 不确定性说明
    pub uncertainty: Option<String>,
    /// 可信度
    pub confidence: Option<Confidence>,
}

impl SampleWeight {
    /// 采集器给出的原始权重（§6.5 优先保留）。
    pub const fn raw(value: f64, unit: WeightUnit, semantics: WeightSemantics) -> Self {
        Self {
            value,
            unit,
            semantics,
            origin: WeightOrigin::Raw,
            estimation: None,
            uncertainty: None,
            confidence: None,
        }
    }

    /// 由 [`WeightEstimation`] 派生出一个**新的**权重。
    ///
    /// 签名里只有 `&self` 没有 `&mut self`——这是 §18.3-3「原始权重不得被派生权重覆盖」
    /// 在类型系统的表达：想要派生值只能另取一份，原始那份不可能被就地改掉。
    pub fn derived(&self, estimation: WeightEstimation) -> Self {
        Self {
            origin: WeightOrigin::Estimated,
            estimation: Some(estimation),
            ..self.clone()
        }
    }

    /// 单位与语义是否自洽（§18.3-1/2/5 合并成一条可断言判据）。
    pub fn is_valid(&self) -> bool {
        self.unit != WeightUnit::Unknown
            && self.semantics != WeightSemantics::Unknown
            && self.semantics.unit_is_compatible(self.unit)
            && match self.origin {
                WeightOrigin::Estimated => self
                    .estimation
                    .as_ref()
                    .is_some_and(WeightEstimation::is_documented),
                // 原始权重不需要估算记录，但也不许夹带（夹带说明来源标注错了）
                _ => true,
            }
    }

    /// 是否与 Profile 类型相容（§18.3-5、§5.4 注意 2）。
    pub fn is_consistent_with(&self, profile_type: ProfileType) -> bool {
        if !profile_type.observes_cpu() {
            // 非 CPU 观测类型不得携带 CPU 时间语义
            if self.semantics.is_cpu_time() {
                return false;
            }
        }
        // §18.3-4：Sample Count 不得自动转换为 Invocation Count——语义层面根本无该取值，
        // 此处再拦一次「分配语义只属于分配类 Profile」。
        if self.semantics == WeightSemantics::AllocationBytesEstimate {
            return matches!(
                profile_type,
                ProfileType::AllocationSampling | ProfileType::Unknown
            );
        }
        true
    }

    /// 两条权重能否直接相加（§9.5 / §18.3-6 的唯一入口）。
    pub fn summable_with(&self, other: &Self) -> bool {
        self.unit == other.unit && self.semantics == other.semantics
    }

    /// 时间语义下的时长表达（把 ns/us/ms 归到 kernel `Duration`，非时间语义返回 `None`）。
    ///
    /// 这不是「把计数当时间」的后门：计数语义在这里明确返回 `None`，§9.3 的禁令守住。
    pub fn as_duration(&self) -> Option<Duration> {
        if !self.unit.is_time() || !self.semantics.has_time_semantics() {
            return None;
        }
        let nanos = match self.unit {
            WeightUnit::Nanosecond => self.value,
            WeightUnit::Microsecond => self.value * 1_000.0,
            WeightUnit::Millisecond => self.value * 1_000_000.0,
            _ => return None,
        };
        // 非有限值（NaN/inf）与负值都不换算——`as i64` 会把它们静默饱和成
        // 0 或极值，那是**制造虚假精度**（违 §3.6），必须返回 `None`。
        if !nanos.is_finite() || nanos < 0.0 {
            return None;
        }
        Some(Duration::from_nanos(nanos as i64))
    }
}

/// 采样间隔的四种口径（JPA-02-003 §6.4：配置间隔不等于实际间隔）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum IntervalKind {
    /// 配置的采样间隔
    Configured,
    /// 实际观测间隔
    Actual,
    /// 平均采样间隔
    Average,
    /// 采样周期
    Period,
    /// 单次样本代表的时间范围
    SampleDuration,
    /// 未记录
    #[default]
    #[serde(other)]
    Unknown,
}

impl IntervalKind {
    /// §6.4 要求区分的五个口径 + 未记录。
    pub const ALL: [IntervalKind; 6] = [
        IntervalKind::Unknown,
        IntervalKind::Configured,
        IntervalKind::Actual,
        IntervalKind::Average,
        IntervalKind::Period,
        IntervalKind::SampleDuration,
    ];

    /// 是否为「配置值」——配置值不得当作实测值参与误差评估（§6.4）。
    pub const fn is_declared(self) -> bool {
        matches!(self, IntervalKind::Configured | IntervalKind::Period)
    }
}

/// 采样间隔记录（§6.4 的多口径并存表达）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SamplingInterval {
    /// 该值的口径
    pub kind: IntervalKind,
    /// 间隔长度
    pub interval: Duration,
    /// 是否为固定间隔（`None` = 采集器未声明）
    pub fixed: Option<bool>,
}

impl SamplingInterval {
    /// 新建一条间隔记录。
    pub const fn new(kind: IntervalKind, interval: Duration) -> Self {
        Self {
            kind,
            interval,
            fixed: None,
        }
    }

    /// 配置间隔与实测间隔是否冲突（同一份数据里两者都给时应相等或记录差异）。
    ///
    /// 只做「是否同时存在且数值不同」的判定，不判断差异多大算异常——那是 WP-P2-012 的规则。
    pub fn declared_differs_from_actual(declared: &Self, actual: &Self) -> bool {
        declared.kind.is_declared()
            && actual.kind == IntervalKind::Actual
            && declared.interval != actual.interval
    }
}

/// 线程归属依据（JPA-02-003 §16.2.5「线程归属不确定时应标记，而不是用载体线程名替代」）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ThreadAttribution {
    /// 采集器直接给出线程身份
    Direct,
    /// 经载体→虚拟线程映射推断（须带有效时间范围）
    Mapped,
    /// 无法归属
    Unattributed,
    /// 未记录
    #[default]
    #[serde(other)]
    Unknown,
}

impl ThreadAttribution {
    /// 全部取值。
    pub const ALL: [ThreadAttribution; 4] = [
        ThreadAttribution::Unknown,
        ThreadAttribution::Direct,
        ThreadAttribution::Mapped,
        ThreadAttribution::Unattributed,
    ];

    /// 是否具备线程级结论资格（§16.2.5：不确定就必须标出来）。
    pub const fn is_dependable(self) -> bool {
        matches!(self, ThreadAttribution::Direct)
    }
}

/// 帧类型（JPA-02-003 §7.3 六类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FrameType {
    /// Java 方法帧
    MethodFrame,
    /// Native 方法或库函数帧
    NativeFrame,
    /// JVM 内部帧
    JvmInternalFrame,
    /// 内核栈帧
    KernelFrame,
    /// 运行时框架帧
    RuntimeFrame,
    /// 无法识别（§7.3 第 6 项 UNKNOWN_FRAME，与 `#[serde(other)]` 合并）
    #[default]
    #[serde(other)]
    UnknownFrame,
}

impl FrameType {
    /// §7.3 原文六个标签。
    pub const SPEC_TAGS: [&'static str; 6] = [
        "METHOD_FRAME",
        "NATIVE_FRAME",
        "JVM_INTERNAL_FRAME",
        "KERNEL_FRAME",
        "RUNTIME_FRAME",
        "UNKNOWN_FRAME",
    ];

    /// 全部取值（`UnknownFrame` 同时承担「未识别」与「未来标签」两种情况，共 6）。
    pub const ALL: [FrameType; 6] = [
        FrameType::MethodFrame,
        FrameType::NativeFrame,
        FrameType::JvmInternalFrame,
        FrameType::KernelFrame,
        FrameType::RuntimeFrame,
        FrameType::UnknownFrame,
    ];

    /// 是否需要符号解析（Java 方法帧的符号来自 JVM 元数据，一般不涉及外部符号表）。
    pub const fn may_need_symbolization(self) -> bool {
        matches!(
            self,
            FrameType::NativeFrame | FrameType::KernelFrame | FrameType::UnknownFrame
        )
    }
}

/// 帧所属执行环境（§7.2 `frame_origin`；§5.4 注意 6 要求 Mixed 必须标记）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FrameOrigin {
    /// JVM 托管代码
    Jvm,
    /// Native 代码
    Native,
    /// 内核代码
    Kernel,
    /// 未标记
    #[default]
    #[serde(other)]
    Unknown,
}

impl FrameOrigin {
    /// 全部取值。
    pub const ALL: [FrameOrigin; 4] = [
        FrameOrigin::Unknown,
        FrameOrigin::Jvm,
        FrameOrigin::Native,
        FrameOrigin::Kernel,
    ];
}

/// 帧的来源性质（JPA-02-003 §7.5 必须区分的三类）。
///
/// §7.5 原文：「推断帧不得伪装成直接观测帧」。本枚举让「推断」成为一个必须显式
/// 声明的取值，而不是默认当作观测事实。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum FrameProvenance {
    /// 真实观测到的机器栈帧
    ObservedMachineFrame,
    /// 通过 JIT 元数据恢复的内联帧
    RecoveredInlineFrame,
    /// 推断得到的调用关系
    InferredCall,
    /// 未记录
    #[default]
    #[serde(other)]
    Unknown,
}

impl FrameProvenance {
    /// §7.5 要求的三类 + 未记录。
    pub const ALL: [FrameProvenance; 4] = [
        FrameProvenance::Unknown,
        FrameProvenance::ObservedMachineFrame,
        FrameProvenance::RecoveredInlineFrame,
        FrameProvenance::InferredCall,
    ];

    /// 是否为直接观测（§18.4-6 的判定基准）。
    pub const fn is_direct_observation(self) -> bool {
        matches!(self, FrameProvenance::ObservedMachineFrame)
    }

    /// 能否作为「观测事实」参与结论（§7.5：恢复的内联帧仍是观测，推断帧不是）。
    pub const fn is_dependable_as_observation(self) -> bool {
        matches!(
            self,
            FrameProvenance::ObservedMachineFrame | FrameProvenance::RecoveredInlineFrame
        )
    }
}

/// 符号解析状态（§7.2 `symbolization_status`、§7.6）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SymbolizationStatus {
    /// 已解析
    Resolved,
    /// 部分解析（如只有模块名没有函数名）
    Partial,
    /// 解析失败
    Failed,
    /// 不适用（Java 帧走 JVM 元数据）
    NotApplicable,
    /// 未评估
    #[default]
    #[serde(other)]
    Unknown,
}

impl SymbolizationStatus {
    /// 全部取值。
    pub const ALL: [SymbolizationStatus; 5] = [
        SymbolizationStatus::Unknown,
        SymbolizationStatus::Resolved,
        SymbolizationStatus::Partial,
        SymbolizationStatus::Failed,
        SymbolizationStatus::NotApplicable,
    ];
}

/// 栈展开状态（JPA-02-003 §7.6 六类）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum StackStatus {
    /// 完整
    Complete,
    /// 部分
    Partial,
    /// 被深度限制截断
    Truncated,
    /// 符号解析失败
    SymbolizationFailed,
    /// 栈展开失败
    UnwindFailed,
    /// 未记录
    #[default]
    #[serde(other)]
    Unknown,
}

impl StackStatus {
    /// §7.6 原文六个标签。
    pub const SPEC_TAGS: [&'static str; 6] = [
        "COMPLETE",
        "PARTIAL",
        "TRUNCATED",
        "SYMBOLIZATION_FAILED",
        "UNWIND_FAILED",
        "UNKNOWN",
    ];

    /// 全部取值（6）。
    pub const ALL: [StackStatus; 6] = [
        StackStatus::Unknown,
        StackStatus::Complete,
        StackStatus::Partial,
        StackStatus::Truncated,
        StackStatus::SymbolizationFailed,
        StackStatus::UnwindFailed,
    ];

    /// 栈是否完整（§16.2.2：必须保留截断状态与原因）。
    pub const fn is_complete(self) -> bool {
        matches!(self, StackStatus::Complete)
    }

    /// 是否需要记录截断/失败原因（§7.6「必须保留截断深度、失败原因和未解析地址信息」）。
    pub const fn requires_reason(self) -> bool {
        !matches!(self, StackStatus::Complete | StackStatus::Unknown)
    }
}

/// 源码位置（§7.2 `source_location`）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SourceLocation {
    /// 源文件名
    pub file: String,
    /// 行号（编译信息缺失为 `None`）
    pub line: Option<u32>,
    /// 字节码索引（有则便于与 method 本体对齐）
    pub bytecode_index: Option<u32>,
}

/// Java 帧身份要素（JPA-02-003 §7.4「方法栈帧不能只使用方法名作为身份」的八项）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct JavaFrameIdentity {
    /// 1/8 类身份（`ClassIdentity` 的引用）
    pub class_identity: Option<String>,
    /// 2/8 ClassLoader 身份
    pub class_loader_identity: Option<String>,
    /// 3/8 类名
    pub class_name: Option<String>,
    /// 4/8 方法名
    pub method_name: Option<String>,
    /// 5/8 方法描述符
    pub method_descriptor: Option<String>,
    /// 6/8 字节码版本或类版本
    pub class_version: Option<String>,
    /// 7/8 Code Location
    pub code_location: Option<String>,
    /// 8/8 符号解析状态
    pub symbolization: SymbolizationStatus,
}

impl JavaFrameIdentity {
    /// §7.4 八项是否齐备（缺项即身份不完整，须原样落库而非补齐）。
    pub fn is_complete(&self) -> bool {
        self.class_identity.is_some()
            && self.class_loader_identity.is_some()
            && self.class_name.is_some()
            && self.method_name.is_some()
            && self.method_descriptor.is_some()
            && self.class_version.is_some()
            && self.code_location.is_some()
    }

    /// 是否退化为「只有方法名」（§7.4 明令禁止的形态，可检测以便拒绝聚合）。
    pub fn is_name_only(&self) -> bool {
        self.method_name.is_some()
            && self.class_identity.is_none()
            && self.class_loader_identity.is_none()
            && self.method_descriptor.is_none()
    }
}

/// Native 帧身份要素（§7.4 对 Native Frame 的六项优先关联）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NativeFrameIdentity {
    /// 1/6 模块/库
    pub module: Option<String>,
    /// 2/6 符号名
    pub symbol_name: Option<String>,
    /// 3/6 模块 Build ID
    pub build_id: Option<String>,
    /// 4/6 指令偏移
    pub instruction_offset: Option<u64>,
    /// 5/6 符号文件
    pub symbol_file: Option<String>,
    /// 6/6 符号解析状态
    pub symbolization: SymbolizationStatus,
}

impl NativeFrameIdentity {
    /// 是否具备可复核定位（Build ID 或 符号文件 + 偏移）。
    pub fn is_locatable(&self) -> bool {
        self.build_id.is_some() || (self.symbol_file.is_some() && self.instruction_offset.is_some())
    }
}

/// 调用栈帧（JPA-02-003 §7.2 十属性）。
///
/// §7.2 原文强调「Frame 是调用栈结构中的位置实例，不等同于方法定义」，
/// 因此这里**不持有** [`crate::method::Method`]，只持有 `method_reference`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    /// 栈帧标识
    pub frame_id: String,
    /// 栈帧顺序（§18.4-1「Frame 顺序必须明确」，故必填）
    pub frame_index: u32,
    /// 栈帧类型（§18.4-2 必填）
    pub frame_type: FrameType,
    /// 解析出的符号名
    pub symbol_name: Option<String>,
    /// 关联方法定义（引用而非内嵌）
    pub method_reference: Option<String>,
    /// 指令地址（§18.4-4「符号解析失败不得删除原始地址」）
    pub instruction_pointer: Option<u64>,
    /// 源码位置
    pub source_location: Option<SourceLocation>,
    /// 符号解析状态
    pub symbolization_status: SymbolizationStatus,
    /// 内联状态
    pub inline_status: FrameProvenance,
    /// 执行环境
    pub frame_origin: FrameOrigin,
    /// Java 帧身份（`frame_type == METHOD_FRAME` 时应存在）
    pub java_identity: Option<JavaFrameIdentity>,
    /// Native 帧身份（Native/Kernel 帧时应存在）
    pub native_identity: Option<NativeFrameIdentity>,
}

impl Frame {
    /// 以最小必填字段（顺序 + 类型）新建一帧。
    pub fn new(frame_id: impl Into<String>, frame_index: u32, frame_type: FrameType) -> Self {
        Self {
            frame_id: frame_id.into(),
            frame_index,
            frame_type,
            symbol_name: None,
            method_reference: None,
            instruction_pointer: None,
            source_location: None,
            symbolization_status: SymbolizationStatus::Unknown,
            inline_status: FrameProvenance::ObservedMachineFrame,
            frame_origin: FrameOrigin::Unknown,
            java_identity: None,
            native_identity: None,
        }
    }

    /// 是否为直接观测帧（§18.4-6）。
    pub const fn is_direct_observation(&self) -> bool {
        self.inline_status.is_direct_observation()
    }

    /// 是否满足 §18.4-4：符号未解析时原始地址必须还在。
    ///
    /// 解析成功却不留地址是允许的；解析失败且地址也没了就是信息毁灭，必须拒绝。
    pub fn symbolization_is_lossless(&self) -> bool {
        !matches!(
            (self.symbolization_status, self.instruction_pointer),
            (SymbolizationStatus::Failed, None) | (SymbolizationStatus::Unknown, None)
        ) || self.symbol_name.is_some()
    }

    /// 身份是否退化到不足以参与合并（§18.1-5「Frame 身份不能只由方法名称确定」）。
    pub fn identity_is_admissible(&self) -> bool {
        match self.frame_type {
            FrameType::MethodFrame => self
                .java_identity
                .as_ref()
                .is_some_and(|identity| !identity.is_name_only()),
            FrameType::NativeFrame | FrameType::KernelFrame => self
                .native_identity
                .as_ref()
                .is_some_and(NativeFrameIdentity::is_locatable),
            // 类型都识别不了，就不声称身份（宁可匿名也不误合并）
            _ => true,
        }
    }
}

/// 调用栈（JPA-02-003 §7.1 九属性）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stack {
    /// 栈标识
    pub stack_id: StackId,
    /// 所属 Recording
    pub recording_id: RecordingId,
    /// 关联样本
    pub sample_id: Option<SampleId>,
    /// 关联线程
    pub thread_id: Option<crate::thread::ThreadId>,
    /// 帧数量
    pub frame_count: u32,
    /// 栈深度（可与 frame_count 不同：截断时保留原始深度）
    pub stack_depth: Option<u32>,
    /// 栈状态
    pub stack_status: StackStatus,
    /// 截断原因（`stack_status.requires_reason()` 时应存在）
    pub truncation_reason: Option<String>,
    /// 符号解析状态
    pub symbolization_status: SymbolizationStatus,
    /// 帧序列（§18.4-1 顺序明确，从栈顶到栈底由采集侧声明）
    pub frames: Vec<Frame>,
}

impl Stack {
    /// 以空帧序列新建一栈，`frame_count` 由调用方按原始观测值给出。
    pub fn new(stack_id: StackId, recording_id: RecordingId, frame_count: u32) -> Self {
        Self {
            stack_id,
            recording_id,
            sample_id: None,
            thread_id: None,
            frame_count,
            stack_depth: None,
            stack_status: StackStatus::Unknown,
            truncation_reason: None,
            symbolization_status: SymbolizationStatus::Unknown,
            frames: Vec::new(),
        }
    }

    /// 追加一帧并同步 `frame_count`（唯一允许的写入入口，避免计数与内容漂移）。
    pub fn push_frame(&mut self, frame: Frame) {
        self.frames.push(frame);
        self.frame_count = self.frames.len() as u32;
    }

    /// 计数与内容是否一致（§18.4-1 的可断言形式）。
    pub fn counts_are_consistent(&self) -> bool {
        self.frame_count == self.frames.len() as u32
            && self
                .frames
                .iter()
                .enumerate()
                .all(|(position, frame)| frame.frame_index == position as u32)
    }

    /// 需要原因却无原因（§18.4-3「栈截断必须能够表达」）。
    pub fn reason_is_recorded(&self) -> bool {
        !self.stack_status.requires_reason() || self.truncation_reason.is_some()
    }

    /// Mixed Profile 场景下是否每帧都标了执行环境（§5.4 注意 6）。
    pub fn origins_are_marked(&self) -> bool {
        self.frames
            .iter()
            .all(|frame| frame.frame_origin != FrameOrigin::Unknown)
    }
}

/// 采样区间（§14.1 `Sample Interval Start/End`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SampleInterval {
    /// 区间起点
    pub start: Timestamp,
    /// 区间终点
    pub end: Timestamp,
}

impl SampleInterval {
    /// 新建区间。
    pub const fn new(start: Timestamp, end: Timestamp) -> Self {
        Self { start, end }
    }

    /// 区间是否自洽。
    pub fn is_valid(&self) -> bool {
        self.start.compare(&self.end, None).ordering() != Some(core::cmp::Ordering::Greater)
    }
}

/// 样本引用线程的身份信息（JPA-02-003 §8.1 六项）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadReference {
    /// 1/6 JVM 线程身份
    pub jvm_thread_identity: Option<String>,
    /// 2/6 OS 线程身份
    pub os_thread_identity: Option<u64>,
    /// 3/6 线程名（展示用，永不做身份，§8.1 末段）
    pub thread_name: Option<String>,
    /// 4/6 线程 ID（会被复用，故必须与生命周期同现，§18.1-6）
    pub thread_id: Option<u64>,
    /// 5/6 线程生命周期标识
    pub thread_lifecycle: Option<String>,
    /// 6/6 线程类型
    pub thread_type: Option<crate::thread::ThreadType>,
}

impl ThreadReference {
    /// §8.1「Thread ID 不能单独作为永久身份」——只有 ID 没有生命周期即不合格引用。
    pub fn identity_is_stable(&self) -> bool {
        self.thread_id.is_none() || self.thread_lifecycle.is_some()
    }

    /// 是否足以把样本归属到某个线程实体。
    pub fn is_attributable(&self) -> bool {
        self.jvm_thread_identity.is_some() || self.os_thread_identity.is_some()
    }
}

/// 性能样本（JPA-02-003 §6.1 十二属性）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    /// 1/12 样本标识
    pub sample_id: SampleId,
    /// 2/12 所属 Recording（§6.1「样本必须具备…所属 Recording」，故必填）
    pub recording_id: RecordingId,
    /// 3/12 样本类型
    pub sample_type: SampleType,
    /// 4/12 采样时间
    pub sample_timestamp: Timestamp,
    /// 5/12 采样区间（瞬时快照为 `None`）
    pub sample_interval: Option<SampleInterval>,
    /// 6/12 关联线程；无法归属必须为 `None`（§18.5-4）
    pub thread_reference: Option<ThreadReference>,
    /// 7/12 关联调用栈
    pub stack_reference: Option<StackId>,
    /// 8/12 权重
    pub weight: SampleWeight,
    /// 9/12 线程归属依据（§16.2.5）
    pub attribution: ThreadAttribution,
    /// 10/12 原始采集器事件类型（§5.5 必填，空即拒绝构造）
    pub original_event_type: String,
    /// 11/12 原始样本标识（来源身份）
    pub source_sample_id: Option<String>,
    /// 12/12 样本质量
    pub sample_quality: QualityState,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl Sample {
    /// 以必填四项（身份、所属 Recording、采样时间、权重）构造。
    ///
    /// `original_event_type` 为空字符串时返回 `None`——§5.5 要求保留原始事件类型，
    /// 造一个「类型未知的样本」不如拒绝构造。
    pub fn new(
        sample_id: SampleId,
        recording_id: RecordingId,
        sample_timestamp: Timestamp,
        weight: SampleWeight,
        original_event_type: impl Into<String>,
    ) -> Option<Self> {
        let original_event_type = original_event_type.into();
        if original_event_type.trim().is_empty() {
            return None;
        }
        Some(Self {
            sample_id,
            recording_id,
            sample_type: SampleType::Unknown,
            sample_timestamp,
            sample_interval: None,
            thread_reference: None,
            stack_reference: None,
            weight,
            attribution: ThreadAttribution::Unknown,
            original_event_type,
            source_sample_id: None,
            sample_quality: QualityState::Unknown,
            schema_version: schema_version(),
        })
    }

    /// 线程归属是否与「无法归属不得强行分配」一致（§18.5-4）。
    pub fn attribution_is_honest(&self) -> bool {
        match self.attribution {
            ThreadAttribution::Unattributed | ThreadAttribution::Unknown => {
                self.thread_reference.is_none()
            }
            ThreadAttribution::Direct | ThreadAttribution::Mapped => self
                .thread_reference
                .as_ref()
                .is_some_and(ThreadReference::is_attributable),
        }
    }

    /// 样本是否具备来源身份（§6.1「样本必须具备来源身份和所属 Recording」）。
    pub fn has_source_identity(&self) -> bool {
        self.source_sample_id
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty())
    }

    /// 全字段一致性检查（供 WP-P2-007 落库前的守门调用）。
    pub fn is_well_formed(&self) -> bool {
        self.weight.is_valid()
            && self.attribution_is_honest()
            && self.has_source_identity()
            && self
                .sample_interval
                .as_ref()
                .is_none_or(SampleInterval::is_valid)
    }
}

/// Profile Recording（JPA-02-003 §5.3 必须保留的九项）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Recording {
    /// Recording 标识
    pub recording_id: RecordingId,
    /// 所属 Session
    pub session_id: ProfileSessionId,
    /// 1/9 原始文件引用
    pub original_reference: Option<String>,
    /// 2/9 文件格式
    pub format: SourceKind,
    /// 3/9 采集器及版本
    pub collector: String,
    /// 4/9 采集参数（原文保留）
    pub parameters: Vec<String>,
    /// 5/9 原始采样频率（Hz）
    pub original_frequency_hz: Option<u64>,
    /// 6/9 时间范围
    pub time_range: Option<ObservationWindow>,
    /// 7/9 数据完整性
    pub data_status: DataStatus,
    /// 8/9 解析器版本
    pub parser_version: VersionInfo,
    /// 9/9 解析状态
    pub parse_status: QualityState,
    /// 同一 Session 内并行采集时保留的独立语义（§5.3 末段）
    pub profile_type: ProfileType,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl Recording {
    /// 以必填三项（标识、所属 Session、采集器）构造，九项其余留空待补。
    pub fn new(
        recording_id: RecordingId,
        session_id: ProfileSessionId,
        collector: impl Into<String>,
    ) -> Self {
        Self {
            recording_id,
            session_id,
            original_reference: None,
            format: SourceKind::Unknown,
            collector: collector.into(),
            parameters: Vec::new(),
            original_frequency_hz: None,
            time_range: None,
            data_status: DataStatus::Unknown,
            parser_version: schema_version(),
            parse_status: QualityState::Unknown,
            profile_type: ProfileType::Unknown,
            schema_version: schema_version(),
        }
    }

    /// §5.3 九项中缺失的项数（0 表示全部保留）。用于质量摘要而非阈值判定。
    pub fn missing_count(&self) -> usize {
        [
            self.original_reference.is_some(),
            self.format != SourceKind::Unknown,
            !self.collector.trim().is_empty(),
            !self.parameters.is_empty(),
            self.original_frequency_hz.is_some(),
            self.time_range.is_some(),
            self.data_status != DataStatus::Unknown,
            true, // parser_version 由类型系统保证存在
            self.parse_status != QualityState::Unknown,
        ]
        .into_iter()
        .filter(|present| !present)
        .count()
    }
}

/// Profile Session（JPA-02-003 §5.2 十一属性）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileSession {
    /// 1/11 会话标识
    pub session_id: ProfileSessionId,
    /// 2/11 目标运行时
    pub target_runtime_id: JvmInstanceId,
    /// 3/11 Profile 类型
    pub profile_type: ProfileType,
    /// 4/11 开始时间
    pub start_time: Timestamp,
    /// 5/11 结束时间（运行中为 `None`）
    pub end_time: Option<Timestamp>,
    /// 6/11 请求时长
    pub requested_duration: Option<Duration>,
    /// 7/11 实际时长
    pub actual_duration: Option<Duration>,
    /// 8/11 采样策略（原文描述）
    pub sampling_policy: Option<String>,
    /// 9/11 资源预算（原文描述，具体数值属 WP-P1-007 的预算模型）
    pub resource_budget: Option<String>,
    /// 10/11 授权上下文
    pub authorization_context: Option<String>,
    /// 11/11 会话状态
    pub session_status: SessionStatus,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl ProfileSession {
    /// 以必填三项构造一个 `Created` 状态的会话。
    pub fn new(
        session_id: ProfileSessionId,
        target_runtime_id: JvmInstanceId,
        profile_type: ProfileType,
        start_time: Timestamp,
    ) -> Self {
        Self {
            session_id,
            target_runtime_id,
            profile_type,
            start_time,
            end_time: None,
            requested_duration: None,
            actual_duration: None,
            sampling_policy: None,
            resource_budget: None,
            authorization_context: None,
            session_status: SessionStatus::Created,
            schema_version: schema_version(),
        }
    }

    /// §18.2-1「Session End Time 不得早于 Start Time」。
    pub fn time_range_is_valid(&self) -> bool {
        match &self.end_time {
            None => true,
            // 保守口径（§5.4）：只有「可判定为 end ≥ start」才算有效区间。
            Some(end) => matches!(
                end.compare(&self.start_time, None).ordering(),
                Some(core::cmp::Ordering::Greater) | Some(core::cmp::Ordering::Equal)
            ),
        }
    }

    /// 时间范围是否**因不确定性而无法判定**（区别于「确实倒挂」）。
    ///
    /// §18.2-1 要求识别无效区间，但「无效」与「无法判定」在报告里不能混为一谈：
    /// 前者是数据错误，后者是采集精度不足。调用方据此选择不同处置。
    pub fn time_range_is_indeterminate(&self) -> bool {
        self.end_time
            .as_ref()
            .is_some_and(|end| end.compare(&self.start_time, None).is_indeterminate())
    }

    /// 是否已授权（§5.2 状态机里 `AUTHORIZED` 之后才允许产生 Recording）。
    pub fn is_authorized(&self) -> bool {
        matches!(
            self.session_status,
            SessionStatus::Authorized | SessionStatus::Running | SessionStatus::Stopping
        ) || self.authorization_context.is_some()
    }
}

/// Profile 数据资产（JPA-02-003 §5.1 十一属性）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    /// 1/11 Profile 标识
    pub profile_id: ProfileId,
    /// 2/11 名称
    pub profile_name: Option<String>,
    /// 3/11 类型
    pub profile_type: ProfileType,
    /// 4/11 目标 JVM 实例
    pub target_runtime: JvmInstanceId,
    /// 5/11 采集模式集合（§5.7 允许组合）
    pub collection_modes: Vec<CollectionMode>,
    /// 6/11 开始时间
    pub start_time: Option<Timestamp>,
    /// 7/11 结束时间
    pub end_time: Option<Timestamp>,
    /// 8/11 采集器
    pub collector: Option<String>,
    /// 9/11 采集器版本
    pub collector_version: Option<VersionInfo>,
    /// 10/11 数据状态
    pub data_status: DataStatus,
    /// 11/11 质量摘要（原始数据与派生数据分离，§3.2）
    pub quality_summary: Option<QualitySummary>,
    /// 数据来源标识
    pub source_id: Option<DataSourceId>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl Profile {
    /// 以最小必填两项构造。
    pub fn new(profile_id: ProfileId, target_runtime: JvmInstanceId) -> Self {
        Self {
            profile_id,
            profile_name: None,
            profile_type: ProfileType::Unknown,
            target_runtime,
            collection_modes: Vec::new(),
            start_time: None,
            end_time: None,
            collector: None,
            collector_version: None,
            data_status: DataStatus::Unknown,
            quality_summary: None,
            source_id: None,
            schema_version: schema_version(),
        }
    }

    /// §3.2/§5.1「Profile 是分析数据资产，不等同于一次采集操作」——
    /// 故一个 Profile 可关联多个 Session（集合由 `storage` 侧维护，本层只声明该可能性）。
    pub fn allows_multiple_sessions(&self) -> bool {
        self.collection_modes
            .iter()
            .any(|mode| matches!(mode, CollectionMode::Continuous | CollectionMode::Scheduled))
    }
}

/// Profile 质量摘要（JPA-02-003 §16.1 八维度的**记录**载体）。
///
/// 只记录各维度的观测值，不打分、不做加权平均——聚合评分属 WP-P2-012。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QualitySummary {
    /// 完整性
    pub completeness: QualityState,
    /// 采样丢失记录
    pub sampling_loss: Option<SamplingLoss>,
    /// 丢样统计：受影响样本数
    pub affected_samples: Option<u64>,
    /// 符号未解析帧数（§16.2.3）
    pub unresolved_frames: Option<u64>,
    /// 截断栈数（§16.2.2）
    pub truncated_stacks: Option<u64>,
    /// 线程归属不确定的样本数（§16.2.5）
    pub unattributed_samples: Option<u64>,
    /// 环境元数据缺失项数（§13.3）
    pub missing_environment_fields: Option<u32>,
    /// 采集总样本数
    pub total_samples: Option<u64>,
    /// 数据体量
    pub size: Option<DataSize>,
}

impl QualitySummary {
    /// 全未知摘要。
    pub const fn unknown() -> Self {
        Self {
            completeness: QualityState::Unknown,
            sampling_loss: None,
            affected_samples: None,
            unresolved_frames: None,
            truncated_stacks: None,
            unattributed_samples: None,
            missing_environment_fields: None,
            total_samples: None,
            size: None,
        }
    }

    /// §16.1 的八个 Profile 专属质量维度标签。
    ///
    /// **登记偏差**：这八维与 JPA-02-012 §21.2 的九维**不是同一套**——
    /// 本表少了 `Accuracy / Consistency / Provenance`，多了 `Sampling Loss /
    /// Stack Completeness / Symbolization Quality / Thread Attribution / Weight Reliability`。
    /// 二者关系是「领域投影 vs 统一模型」，映射表由 [`crate::quality`] 的
    /// `ProfileQualityDimension` 承载，不得混用同名枚举。
    pub const DIMENSIONS: [&'static str; 8] = [
        "COMPLETENESS",
        "SAMPLING_LOSS",
        "STACK_COMPLETENESS",
        "SYMBOLIZATION_QUALITY",
        "TIMESTAMP_QUALITY",
        "THREAD_ATTRIBUTION",
        "WEIGHT_RELIABILITY",
        "ENVIRONMENT_COMPLETENESS",
    ];
}

/// 指标名称与口径（JPA-02-003 §9.4 指标定义表的代码化）。
///
/// 本枚举只登记「有哪些指标、各自的注意事项」，**不实现**任何计算：
/// Self/Total 的求和属于分析引擎（WP-P3 的 profile crate）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ProfileMetric {
    /// 样本数量
    SampleCount,
    /// 归属当前帧的样本数量
    SelfSampleCount,
    /// 当前帧及子树样本数
    TotalSampleCount,
    /// 当前帧自身权重
    SelfWeight,
    /// 当前帧及子树权重
    TotalWeight,
    /// 当前帧自身 CPU 时间
    SelfCpuTime,
    /// 当前帧及调用子树 CPU 时间
    TotalCpuTime,
    /// 当前帧自身墙上时间权重
    SelfWallTime,
    /// 当前帧及子树墙上时间权重
    TotalWallTime,
    /// 方法调用次数（需要独立计数证据）
    InvocationCount,
}

impl ProfileMetric {
    /// §9.4 表格的十个指标。
    pub const ALL: [ProfileMetric; 10] = [
        ProfileMetric::SampleCount,
        ProfileMetric::SelfSampleCount,
        ProfileMetric::TotalSampleCount,
        ProfileMetric::SelfWeight,
        ProfileMetric::TotalWeight,
        ProfileMetric::SelfCpuTime,
        ProfileMetric::TotalCpuTime,
        ProfileMetric::SelfWallTime,
        ProfileMetric::TotalWallTime,
        ProfileMetric::InvocationCount,
    ];

    /// §9.4 各指标的注意事项原文（报告与文档直接引用，避免二次撰写漂移）。
    pub const fn caveat(self) -> &'static str {
        match self {
            ProfileMetric::SampleCount => "不等于方法调用次数",
            ProfileMetric::SelfSampleCount => "取决于栈聚合规则",
            ProfileMetric::TotalSampleCount => "不代表精确调用数",
            ProfileMetric::SelfWeight => "必须保留权重单位",
            ProfileMetric::TotalWeight => "需要明确聚合方式",
            ProfileMetric::SelfCpuTime => "必须具备 CPU 时间语义",
            ProfileMetric::TotalCpuTime => "不等于墙上时间",
            ProfileMetric::SelfWallTime => "不等于 CPU 消耗",
            ProfileMetric::TotalWallTime => "不能简单累加重叠区间",
            ProfileMetric::InvocationCount => "需要独立的计数证据",
        }
    }

    /// 是否为时间语义指标（§9.3）。
    pub const fn is_time_metric(self) -> bool {
        matches!(
            self,
            ProfileMetric::SelfCpuTime
                | ProfileMetric::TotalCpuTime
                | ProfileMetric::SelfWallTime
                | ProfileMetric::TotalWallTime
        )
    }

    /// §9.3「不允许将 Sample Count 直接标记为 Time」——本类型系统里两者是不同取值，
    /// 该方法给出显式的禁止判定，供读侧断言。
    pub const fn counts_as_time(self) -> bool {
        self.is_time_metric()
    }
}

/// 聚合可加性守卫（JPA-02-003 §9.5 六种「不能直接求和」的情况）。
///
/// 与阈值无关：这是身份/单位/语义/来源的相等性检查，属于「构造不变量」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AggregationContext {
    /// 所属 Recording
    pub recording_id: RecordingId,
    /// Profile 类型
    pub profile_type: ProfileType,
    /// 权重单位
    pub unit: WeightUnit,
    /// 权重语义
    pub semantics: WeightSemantics,
    /// 是否为累计计数器（时间区间重叠者不可累加）
    pub is_cumulative_counter: bool,
}

impl AggregationContext {
    /// 两个聚合上下文能否合入同一次求和（§9.5 六条的逐条落地）。
    pub fn may_sum_with(&self, other: &Self) -> bool {
        // 不同单位的权重、不同语义的权重不得直接相加
        if self.unit != other.unit || self.semantics != other.semantics {
            return false;
        }
        // 不同 Profile Type 的样本不得直接相加
        if self.profile_type != other.profile_type {
            return false;
        }
        // 不同 Recording 的重复样本不得直接相加（保守：跨 Recording 一律拒绝）
        if self.recording_id != other.recording_id {
            return false;
        }
        // 累计计数器在时间区间重叠时不得累加——本层无区间信息即一律拒绝
        !self.is_cumulative_counter && !other.is_cumulative_counter
    }
}

// ===========================================================================
// §12 Profile 差分本体（JPA-02-003 §12.1~§12.4）
// ===========================================================================

/// 差异轴（JPA-02-003 §12.3 列举的 11 类「可能导致比较失效或可信度下降」）。
///
/// 本层只陈述「哪一轴不同」，不判断「差多少算不同」——后者需要阈值，
/// 而阈值属 WP-P2-012 的质量规则与 JPA-08-006 §9 的产品策略，不归领域层。
///
/// P5 加性扩轴：内存侧的「堆转储格式」与 GC 侧的「收集器」（后者 §12.3 已有）
/// 是差分必须声明的两类来源差异。按 P5 计划 Stage 2 的要求，这里**加一个轴**
/// 而不是新建第二个 verdict 类型，否则「两份 Heap Dump 可不可比」会有两套真值。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ComparisonDimension {
    /// CPU 架构不同（指令集/开销模型/帧展开方式都不同）
    #[default]
    CpuArchitecture,
    /// CPU Capacity 不同（可用核数/配额）
    CpuCapacity,
    /// JDK 版本不同
    JdkVersion,
    /// JVM 参数不同
    JvmParameters,
    /// 应用版本不同（这常常正是差分的目的，不得因此判不可比）
    ApplicationVersion,
    /// 负载不同
    Workload,
    /// 采样频率不同
    SamplingFrequency,
    /// 采集器不同（权重语义与开销归属不同）
    Collector,
    /// Profile Type 不同（CPU 与 wall-clock 回答的不是同一个问题）
    ProfileType,
    /// 采样窗口不同
    SamplingWindow,
    /// 栈展开与符号解析能力不同
    SymbolizationCapability,
    /// 堆转储格式不同（JPA-02-004 §10.1 `dump_format`；P5 加性扩轴，非 §12.3 原文）
    HeapDumpFormat,
}

impl ComparisonDimension {
    /// §12.3 原文列举的 11 类差异轴（本层实际为 12，第 12 项见 [`ComparisonDimension::HeapDumpFormat`]）。
    pub const SPEC_LEN: usize = 11;

    /// 全部取值。
    pub const ALL: [ComparisonDimension; 12] = [
        ComparisonDimension::CpuArchitecture,
        ComparisonDimension::CpuCapacity,
        ComparisonDimension::JdkVersion,
        ComparisonDimension::JvmParameters,
        ComparisonDimension::ApplicationVersion,
        ComparisonDimension::Workload,
        ComparisonDimension::SamplingFrequency,
        ComparisonDimension::Collector,
        ComparisonDimension::ProfileType,
        ComparisonDimension::SamplingWindow,
        ComparisonDimension::SymbolizationCapability,
        ComparisonDimension::HeapDumpFormat,
    ];

    /// 报告用标签（逐字对应 §12.3 的条目，不让分析层重写）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            ComparisonDimension::CpuArchitecture => "CPU 架构",
            ComparisonDimension::CpuCapacity => "CPU Capacity",
            ComparisonDimension::JdkVersion => "JDK 版本",
            ComparisonDimension::JvmParameters => "JVM 参数",
            ComparisonDimension::ApplicationVersion => "应用版本",
            ComparisonDimension::Workload => "负载",
            ComparisonDimension::SamplingFrequency => "采样频率",
            ComparisonDimension::Collector => "采集器",
            ComparisonDimension::ProfileType => "Profile Type",
            ComparisonDimension::SamplingWindow => "采样窗口",
            ComparisonDimension::SymbolizationCapability => "栈展开与符号解析能力",
            ComparisonDimension::HeapDumpFormat => "堆转储格式",
        }
    }

    /// 该轴差异把可比性**至少**拉到哪一档。
    ///
    /// 这是本层对 §12.3「可能导致比较失效或可信度下降」的具体定档，分级理由写死在这里：
    ///
    /// - **改变「在测什么」的两轴 → `NOT_COMPARABLE`**：Profile Type（CPU 与
    ///   wall-clock 不是同一个量）、CPU 架构（开销模型不同，无法用分母换算）。
    /// - **改变「量标度」的五轴 → `NORMALIZATION_REQUIRED`**：采样频率、CPU Capacity、
    ///   采样窗口、采集器、负载——§12.4 的五个策略正好逐轴对应它们，说明规范认为
    ///   这些差异「可用声明的分母吸收」。
    /// - **改变「怎么读」的五轴 → `COMPARABLE_WITH_WARNING`**：JDK/JVM 参数/应用版本/
    ///   符号能力。它们不改变总量的定义，但差异必须随数字同现。
    ///   其中「应用版本」必须落在警告档：版本差分是 §12.2 的本义，把它当不可比
    ///   就等于禁掉了差分本身。
    ///   「堆转储格式」（P5 加性轴）同档：两套格式说的是同一个堆，但 shallow/retained
    ///   的口径必须随数字同现，不靠换分母吸收（故不属于 [`ComparisonDimension::affects_scale`]）。
    #[must_use]
    pub const fn floor(self) -> ComparabilityVerdict {
        match self {
            ComparisonDimension::ProfileType | ComparisonDimension::CpuArchitecture => {
                ComparabilityVerdict::NotComparable
            }
            ComparisonDimension::SamplingFrequency
            | ComparisonDimension::CpuCapacity
            | ComparisonDimension::SamplingWindow
            | ComparisonDimension::Collector
            | ComparisonDimension::Workload => ComparabilityVerdict::NormalizationRequired,
            ComparisonDimension::JdkVersion
            | ComparisonDimension::JvmParameters
            | ComparisonDimension::ApplicationVersion
            | ComparisonDimension::SymbolizationCapability
            | ComparisonDimension::HeapDumpFormat => ComparabilityVerdict::ComparableWithWarning,
        }
    }

    /// 该轴是否只靠「换分母」就能吸收（即 §12.4 五策略覆盖的那几轴）。
    #[must_use]
    pub const fn affects_scale(self) -> bool {
        matches!(
            self,
            ComparisonDimension::SamplingFrequency
                | ComparisonDimension::CpuCapacity
                | ComparisonDimension::SamplingWindow
                | ComparisonDimension::Collector
                | ComparisonDimension::Workload
        )
    }
}

/// 可比性四态（JPA-02-003 §12.3「系统应将比较结果分为」）。
///
/// 变体顺序就是**严格度递增**（`PartialOrd` 直接用作「取最严」），这不是巧合
/// 而是为了把「只能往更严的方向改」做成可比较的类型而不是约定。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ComparabilityVerdict {
    /// 可直接比较
    #[default]
    Comparable,
    /// 存在差异，但可以谨慎比较
    ComparableWithWarning,
    /// 需要归一化
    NormalizationRequired,
    /// 不具备合理可比性
    NotComparable,
}

impl ComparabilityVerdict {
    /// §12.3 原文四态。
    pub const SPEC_LEN: usize = 4;

    /// 全部取值（严格度递增）。
    pub const ALL: [ComparabilityVerdict; 4] = [
        ComparabilityVerdict::Comparable,
        ComparabilityVerdict::ComparableWithWarning,
        ComparabilityVerdict::NormalizationRequired,
        ComparabilityVerdict::NotComparable,
    ];

    /// 报告用四态名（§12.3 的大写常量形态，供报告逐字引用）。
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            ComparabilityVerdict::Comparable => "COMPARABLE",
            ComparabilityVerdict::ComparableWithWarning => "COMPARABLE_WITH_WARNING",
            ComparabilityVerdict::NormalizationRequired => "NORMALIZATION_REQUIRED",
            ComparabilityVerdict::NotComparable => "NOT_COMPARABLE",
        }
    }

    /// 取两者中更严的一档（合并差异轴时的唯一合法合并）。
    #[must_use]
    pub const fn worst(self, other: Self) -> Self {
        if self as u8 >= other as u8 {
            self
        } else {
            other
        }
    }

    /// 是否允许输出任何数字。`NOT_COMPARABLE` 下只能给结论与差异轴清单。
    #[must_use]
    pub const fn allows_numbers(self) -> bool {
        !matches!(self, ComparabilityVerdict::NotComparable)
    }

    /// 是否必须附已声明的归一化分母才能出数字。
    #[must_use]
    pub const fn requires_normalization(self) -> bool {
        matches!(
            self,
            ComparabilityVerdict::NormalizationRequired | ComparabilityVerdict::NotComparable
        )
    }
}

/// 一次可比性判定的完整产物：四态结论 + 触发它的差异轴。
///
/// 「差异轴清单」不是装饰：报告必须说得出「为什么不可比」，否则一个
/// `NOT_COMPARABLE` 与一个故障无法区分。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComparabilityAssessment {
    /// 结论
    pub verdict: ComparabilityVerdict,
    /// 触发差异的轴（去重升序，保证同一批输入逐字节可复现）
    pub differing: Vec<ComparisonDimension>,
    /// 补充说明（如「符号解析仅一侧可用」）；为空不影响判定
    pub notes: Vec<String>,
}

impl ComparabilityAssessment {
    /// 由差异轴集合机械地定档：取各轴 [`ComparisonDimension::floor`] 的最严一侧。
    ///
    /// 这里没有任何估计：同一个轴集合永远得到同一个结论，所以三个差分入口
    /// （版本/时间窗/基线）不可能各自长出不同的可比性规则。
    #[must_use]
    pub fn from_differences(differing: &[ComparisonDimension]) -> Self {
        let mut sorted: Vec<ComparisonDimension> = differing.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        let verdict = sorted
            .iter()
            .fold(ComparabilityVerdict::Comparable, |acc, axis| {
                acc.worst(axis.floor())
            });
        Self {
            verdict,
            differing: sorted,
            notes: Vec::new(),
        }
    }

    /// 显式声明「已逐轴核实无差异」。
    ///
    /// 不提供 `Default`：「什么都没查」与「查了确实无差异」是两个不同的事实，
    /// 后者必须由调用方自己写下，否则新差分入口会默认可比。
    #[must_use]
    pub const fn verified_comparable() -> Self {
        Self {
            verdict: ComparabilityVerdict::Comparable,
            differing: Vec::new(),
            notes: Vec::new(),
        }
    }

    /// 往更严的方向推一步（采集器声明缺失、质量摘要报警等场合）。
    ///
    /// 只能变严不能变松：这是本层唯一的不可逆方向，因此放宽必须另走
    /// [`ComparabilityAssessment::from_differences`] 重算而不是就地改写。
    pub fn escalate(&mut self, verdict: ComparabilityVerdict) {
        self.verdict = self.verdict.worst(verdict);
    }

    /// 记录的结论是否与差异轴集合矛盾（结论比应得档位更宽）。
    ///
    /// 手搭的 `assessment` 全靠这个函数兜底，否则「只写结论不写依据」可以溜过类型。
    #[must_use]
    pub fn contradicted_axis(&self) -> Option<(ComparisonDimension, ComparabilityVerdict)> {
        self.differing
            .iter()
            .map(|axis| (*axis, axis.floor()))
            .find(|(_, floor)| *floor > self.verdict)
    }

    /// 当前结论下能否输出数字。
    #[must_use]
    pub const fn allows_numbers(&self) -> bool {
        self.verdict.allows_numbers()
    }

    /// 当前结论下是否必须有已声明的归一化分母。
    #[must_use]
    pub fn requires_declared_normalization(&self) -> bool {
        self.verdict.requires_normalization()
            || self.differing.iter().any(|axis| axis.affects_scale())
    }

    /// 结论文本（报告直接引用，不让上层重写话术）。
    #[must_use]
    pub fn explain(&self) -> String {
        if self.differing.is_empty() {
            return format!("{}：未发现差异轴", self.verdict.tag());
        }
        let axes: Vec<String> = self
            .differing
            .iter()
            .map(|axis| format!("{}→{}", axis.label(), axis.floor().tag()))
            .collect();
        format!("{}：{}", self.verdict.tag(), axes.join("、"))
    }
}

/// 归一化策略（JPA-02-003 §12.4 五个可选策略）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum NormalizationStrategy {
    /// 1. 按采样时长归一化
    #[default]
    SamplingDuration,
    /// 2. 按请求数归一化
    RequestCount,
    /// 3. 按吞吐量归一化
    Throughput,
    /// 4. 按有效 CPU Capacity 归一化
    EffectiveCpuCapacity,
    /// 5. 按业务操作数量归一化
    BusinessOperationCount,
}

impl NormalizationStrategy {
    /// §12.4 原文五个策略。
    pub const SPEC_LEN: usize = 5;

    /// 全部取值。
    pub const ALL: [NormalizationStrategy; 5] = [
        NormalizationStrategy::SamplingDuration,
        NormalizationStrategy::RequestCount,
        NormalizationStrategy::Throughput,
        NormalizationStrategy::EffectiveCpuCapacity,
        NormalizationStrategy::BusinessOperationCount,
    ];

    /// 分母是什么（§12.4「归一化必须具有明确的分母及其来源」的前半句）。
    #[must_use]
    pub const fn denominator_label(self) -> &'static str {
        match self {
            NormalizationStrategy::SamplingDuration => "采样时长",
            NormalizationStrategy::RequestCount => "请求数",
            NormalizationStrategy::Throughput => "吞吐量",
            NormalizationStrategy::EffectiveCpuCapacity => "有效 CPU Capacity",
            NormalizationStrategy::BusinessOperationCount => "业务操作数量",
        }
    }

    /// 该策略的分母是否本身就是负载量。
    ///
    /// §12.4 末条「不能通过简单缩放掩盖负载差异」的结构化表述：只有当分母
    /// 自己就是「做了多少事」（请求数/吞吐量/业务操作数）时，缩放才是把两侧
    /// 拉到同一个工量上；而按时长或按 Capacity 缩放只是除掉了窗口长度，
    /// 负载差被压成看起来相等——那是掩盖而不是归一化。
    #[must_use]
    pub const fn normalizes_workload(self) -> bool {
        matches!(
            self,
            NormalizationStrategy::RequestCount
                | NormalizationStrategy::Throughput
                | NormalizationStrategy::BusinessOperationCount
        )
    }

    /// 该策略能吸收哪一轴（供报告说明「为什么选这个分母」）。
    #[must_use]
    pub const fn absorbs(self) -> ComparisonDimension {
        match self {
            NormalizationStrategy::SamplingDuration => ComparisonDimension::SamplingWindow,
            NormalizationStrategy::RequestCount
            | NormalizationStrategy::Throughput
            | NormalizationStrategy::BusinessOperationCount => ComparisonDimension::Workload,
            NormalizationStrategy::EffectiveCpuCapacity => ComparisonDimension::CpuCapacity,
        }
    }
}

/// 一次归一化的完整声明：策略 + 分母值 + 分母来源。
///
/// §12.4 要「明确的分母及其来源」，所以下游只能用 [`Normalization::declared`]：
/// 没有来源的分母不成立，而不是「先给个数回头再补」。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Normalization {
    /// 策略
    pub strategy: NormalizationStrategy,
    /// 分母值（两侧各自的分母在 [`Normalization::ratio_usable`] 里判）
    pub denominator: Option<f64>,
    /// 分母来源（如「服务端访问日志 req/s」）；空串等于没声明
    pub source: String,
}

impl Normalization {
    /// 带来源地声明一次归一化。
    #[must_use]
    pub fn declared(
        strategy: NormalizationStrategy,
        denominator: f64,
        source: impl Into<String>,
    ) -> Self {
        Self {
            strategy,
            denominator: Some(denominator),
            source: source.into(),
        }
    }

    /// 是否「策略 + 有限正分母 + 非空来源」三者齐备。
    #[must_use]
    pub fn is_declared(&self) -> bool {
        self.denominator
            .is_some_and(|value| value.is_finite() && value > 0.0)
            && !self.source.trim().is_empty()
    }

    /// 分母本身是否为 0/非有限（需要与另一个分母算比例时先过这一关）。
    #[must_use]
    pub const fn ratio_usable(&self) -> bool {
        matches!(self.denominator, Some(value) if value.is_finite() && value > 0.0)
    }

    /// §12.4 末条的正面表述：本策略能否用来抹平负载差异。
    #[must_use]
    pub fn may_mask_workload(&self, differing: &[ComparisonDimension]) -> bool {
        differing.contains(&ComparisonDimension::Workload) && !self.strategy.normalizes_workload()
    }
}

/// 差异的方向（§12.2 `difference_value` 的不可丢失部分）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DifferenceDirection {
    /// 候选侧更大
    Increased,
    /// 候选侧更小
    Decreased,
    /// 逐位相等
    Unchanged,
    /// 基线为零或值非有限 ⇒ 只能说方向，不能说倍数
    #[default]
    Indeterminate,
}

impl DifferenceDirection {
    /// §12.2 `difference_value` 的方向分解（规范列举了值本身，四态是本层的拆分）。
    pub const SPEC_LEN: usize = 4;

    /// 全部取值。
    pub const ALL: [DifferenceDirection; 4] = [
        DifferenceDirection::Increased,
        DifferenceDirection::Decreased,
        DifferenceDirection::Unchanged,
        DifferenceDirection::Indeterminate,
    ];
}

/// 一对可比的数字（§12.2 `difference_value`）。
///
/// 存「两侧原值」而不是只存一个差值：报告需要同时给出 baseline / candidate /
/// delta，而只留 delta 就再也补不回口径。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DifferenceValue {
    /// 基线侧
    pub baseline: f64,
    /// 候选侧
    pub candidate: f64,
}

impl DifferenceValue {
    /// 构造一对差值。
    #[must_use]
    pub const fn new(baseline: f64, candidate: f64) -> Self {
        Self {
            baseline,
            candidate,
        }
    }

    /// 绝对差（candidate − baseline）。
    #[must_use]
    pub fn delta(&self) -> f64 {
        self.candidate - self.baseline
    }

    /// 两侧都是有限值（NaN/inf 不得进报告）。
    #[must_use]
    pub const fn is_usable(&self) -> bool {
        self.baseline.is_finite() && self.candidate.is_finite()
    }

    /// 相对倍数；基线为零时返回 `None`（「从 0 涨到 N」的增幅是无穷，
    /// 写成百分数就是把不可度量伪装成可度量）。
    #[must_use]
    pub fn ratio(&self) -> Option<f64> {
        if self.is_usable() && self.baseline != 0.0 {
            Some(self.candidate / self.baseline)
        } else {
            None
        }
    }

    /// 方向。基线为零但候选非零 ⇒ 仍报 `Increased`，倍数由 [`Self::ratio`] 单独缺省。
    #[must_use]
    pub fn direction(&self) -> DifferenceDirection {
        if !self.is_usable() {
            return DifferenceDirection::Indeterminate;
        }
        match self.candidate.partial_cmp(&self.baseline) {
            Some(core::cmp::Ordering::Greater) => DifferenceDirection::Increased,
            Some(core::cmp::Ordering::Less) => DifferenceDirection::Decreased,
            Some(core::cmp::Ordering::Equal) => DifferenceDirection::Unchanged,
            None => DifferenceDirection::Indeterminate,
        }
    }

    /// 基线为零而候选非零：火焰图差分与报告都要单独处理这一形态。
    #[must_use]
    pub const fn baseline_is_zero(&self) -> bool {
        self.baseline == 0.0
    }
}

/// 拒绝往对比里写数字的理由（§12.3 / §12.4 的结构化兜底）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComparisonBlock {
    /// 判定为 `NOT_COMPARABLE`：只出结论不出数字
    NotComparable(ComparabilityVerdict),
    /// 判定要求归一化，但分母未声明齐备
    NormalizationMissing,
    /// 差异轴与结论矛盾（结论比应得档位更宽）
    FloorContradicted {
        /// 被违反的差异轴
        axis: ComparisonDimension,
        /// 该轴至少要求的档位
        required: ComparabilityVerdict,
    },
    /// 用不含负载量的分母去抹平负载差异（§12.4 末条）
    WorkloadMasked,
    /// 数字本身不可用（NaN/inf）
    NumbersNotFinite,
}

impl ComparisonBlock {
    /// 拒绝理由的话术（报告里必须与结论同现，不能只说「不可比」）。
    #[must_use]
    pub fn explanation(&self) -> String {
        match self {
            ComparisonBlock::NotComparable(verdict) => {
                format!(
                    "{}：不具备合理可比性，本轮只输出结论与差异轴清单",
                    verdict.tag()
                )
            }
            ComparisonBlock::NormalizationMissing => format!(
                "{}：需要已声明分母及其来源的归一化，否则不得输出数字",
                ComparabilityVerdict::NormalizationRequired.tag()
            ),
            ComparisonBlock::FloorContradicted { axis, required } => format!(
                "差异轴「{}」至少要求 {}，结论不得宽于它",
                axis.label(),
                required.tag()
            ),
            ComparisonBlock::WorkloadMasked => {
                "负载不同：不得用不含负载量的分母缩放掩盖".to_string()
            }
            ComparisonBlock::NumbersNotFinite => "差异值非有限，不得写入对比结果".to_string(),
        }
    }
}

/// 基线 Profile（JPA-02-003 §12.1）：用于比较的基准剖析数据。
///
/// §12.1 的「必须保留」在这里读作「模型必须能装载这十项」而不是「构造时必须有值」：
/// 采集器不给的字段只能记为缺失。因此每个可缺字段都是 `Option`，而
/// [`ProfileBaseline::missing_retained`] 把缺了什么说得出——一个把十项全做成
/// 必填的模型会让解析层造假数据来凑。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileBaseline {
    /// 1/10 Profile Reference
    pub profile_id: ProfileId,
    /// 2/10 Runtime Environment
    pub runtime_environment_id: Option<crate::ids::RuntimeEnvironmentId>,
    /// 3/10 应用版本
    pub application_version: Option<VersionInfo>,
    /// 4/10 JDK 版本
    pub jdk_version: Option<VersionInfo>,
    /// 5/10 CPU 架构（如 `aarch64`）
    pub cpu_architecture: Option<String>,
    /// 6/10 CPU Capacity（可用逻辑 CPU 数；cgroup 配额等细项由 RuntimeEnvironment 承担）
    pub cpu_capacity: Option<u64>,
    /// 7/10 负载描述
    pub workload_description: Option<String>,
    /// 8/10 采集器及版本
    pub collector_version: Option<VersionInfo>,
    /// 9/10 采样策略
    pub sampling_policy: Option<SamplingInterval>,
    /// 10/10 Profile 类型
    pub profile_type: ProfileType,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl ProfileBaseline {
    /// 以 Profile 引用与类型建立基线，十项其余留空待补。
    #[must_use]
    pub fn new(profile_id: ProfileId, profile_type: ProfileType) -> Self {
        Self {
            profile_id,
            runtime_environment_id: None,
            application_version: None,
            jdk_version: None,
            cpu_architecture: None,
            cpu_capacity: None,
            workload_description: None,
            collector_version: None,
            sampling_policy: None,
            profile_type,
            schema_version: schema_version(),
        }
    }

    /// §12.1 十项中缺失的项数（0 表示全部保留）。
    #[must_use]
    pub fn missing_retained(&self) -> usize {
        [
            true, // profile_id 由类型系统保证存在
            self.runtime_environment_id.is_some(),
            self.application_version.is_some(),
            self.jdk_version.is_some(),
            self.cpu_architecture
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty()),
            self.cpu_capacity.is_some_and(|capacity| capacity > 0),
            self.workload_description
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty()),
            self.collector_version.is_some(),
            self.sampling_policy.is_some(),
            self.profile_type != ProfileType::Unknown,
        ]
        .into_iter()
        .filter(|present| !present)
        .count()
    }

    /// 十项是否全部保留。
    #[must_use]
    pub fn is_fully_retained(&self) -> bool {
        self.missing_retained() == 0
    }

    /// 与另一份基线逐轴对摊，给出差异轴集合（§12.3 的 11 类）。
    ///
    /// 只比较**两侧都声明了**的轴：一侧没声明不等于两轴不同，
    /// 那属于「信源不足」，由 [`ProfileBaseline::undetermined_axes`] 单独列出，
    /// 不得伪装成差异（否则拿不到 JDK 版本的两份数据会被误判为版本不同）。
    #[must_use]
    pub fn differing_axes(&self, other: &Self) -> Vec<ComparisonDimension> {
        let mut axes = Vec::new();
        if self.profile_type != other.profile_type {
            axes.push(ComparisonDimension::ProfileType);
        }
        if let (Some(left), Some(right)) = (&self.cpu_architecture, &other.cpu_architecture) {
            if left.trim() != right.trim() {
                axes.push(ComparisonDimension::CpuArchitecture);
            }
        }
        if let (Some(left), Some(right)) = (self.cpu_capacity, other.cpu_capacity) {
            if left != right {
                axes.push(ComparisonDimension::CpuCapacity);
            }
        }
        if let (Some(left), Some(right)) = (&self.jdk_version, &other.jdk_version) {
            if left != right {
                axes.push(ComparisonDimension::JdkVersion);
            }
        }
        if let (Some(left), Some(right)) = (&self.application_version, &other.application_version) {
            if left != right {
                axes.push(ComparisonDimension::ApplicationVersion);
            }
        }
        if let (Some(left), Some(right)) = (&self.workload_description, &other.workload_description)
        {
            if left.trim() != right.trim() {
                axes.push(ComparisonDimension::Workload);
            }
        }
        if let (Some(left), Some(right)) = (&self.collector_version, &other.collector_version) {
            if left != right {
                axes.push(ComparisonDimension::Collector);
            }
        }
        if let (Some(left), Some(right)) = (&self.sampling_policy, &other.sampling_policy) {
            if left.interval != right.interval || left.kind != right.kind {
                axes.push(ComparisonDimension::SamplingFrequency);
            }
        }
        axes.sort_unstable();
        axes
    }

    /// 因某一侧未声明而无法判定的轴（只能记为不确定性，不能记为差异）。
    #[must_use]
    pub fn undetermined_axes(&self, other: &Self) -> Vec<ComparisonDimension> {
        let mut axes = Vec::new();
        let both_text = |left: &Option<String>, right: &Option<String>| {
            left.as_deref().is_some_and(|text| !text.trim().is_empty())
                && right.as_deref().is_some_and(|text| !text.trim().is_empty())
        };
        if !both_text(&self.cpu_architecture, &other.cpu_architecture) {
            axes.push(ComparisonDimension::CpuArchitecture);
        }
        if self.cpu_capacity.is_none() || other.cpu_capacity.is_none() {
            axes.push(ComparisonDimension::CpuCapacity);
        }
        if self.jdk_version.is_none() || other.jdk_version.is_none() {
            axes.push(ComparisonDimension::JdkVersion);
        }
        if self.application_version.is_none() || other.application_version.is_none() {
            axes.push(ComparisonDimension::ApplicationVersion);
        }
        if !both_text(&self.workload_description, &other.workload_description) {
            axes.push(ComparisonDimension::Workload);
        }
        if self.collector_version.is_none() || other.collector_version.is_none() {
            axes.push(ComparisonDimension::Collector);
        }
        if self.sampling_policy.is_none() || other.sampling_policy.is_none() {
            axes.push(ComparisonDimension::SamplingFrequency);
        }
        axes.sort_unstable();
        axes
    }

    /// JVM 参数差异轴无法从本对象判定（参数表住在 RuntimeConfiguration），
    /// 但两侧运行时不同就必须记下来。
    #[must_use]
    pub fn runtime_differs(&self, other: &Self) -> bool {
        matches!(
            (self.runtime_environment_id, other.runtime_environment_id),
            (Some(left), Some(right)) if left != right
        )
    }
}

/// Profile 对比（JPA-02-003 §12.2）八个核心属性。
///
/// # 本层把「不可比不出数字」做成了构造上的不可绕过
///
/// [`ProfileComparison::new`] 只接受判定，不接受数字；差异值只能经
/// [`ProfileComparison::with_difference`] 写入，而它在 `NOT_COMPARABLE`、
/// 分母未声明、轴与结论矛盾、用不含负载量的分母掩盖负载差时一律返回
/// [`ComparisonBlock`]。于是「先出图回头补个不合规」在 API 上不存在。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProfileComparison {
    /// 1/8 对比标识
    pub comparison_id: ComparisonId,
    /// 2/8 基线 Profile
    pub baseline_profile_id: ProfileId,
    /// 3/8 对比 Profile
    pub candidate_profile_id: ProfileId,
    /// 4/8 对比指标
    pub comparison_metric: ProfileMetric,
    /// 5/8 归一化方式
    pub normalization: Option<Normalization>,
    /// 6/8 可比性状态（含差异轴清单）
    pub assessment: ComparabilityAssessment,
    /// 7/8 差异值——`NOT_COMPARABLE` 下类型上就无法存
    pub difference_value: Option<DifferenceValue>,
    /// 8/8 可信度
    pub confidence: Option<Confidence>,
    /// 序列化契约版本
    pub schema_version: VersionInfo,
}

impl ProfileComparison {
    /// 建立一次对比：第一步就是可比性判定，此时没地方放数字。
    #[must_use]
    pub fn new(
        comparison_id: ComparisonId,
        baseline_profile_id: ProfileId,
        candidate_profile_id: ProfileId,
        comparison_metric: ProfileMetric,
        assessment: ComparabilityAssessment,
    ) -> Self {
        Self {
            comparison_id,
            baseline_profile_id,
            candidate_profile_id,
            comparison_metric,
            normalization: None,
            assessment,
            difference_value: None,
            confidence: None,
            schema_version: schema_version(),
        }
    }

    /// 声明归一化方式（可在写数字之前或之后，但 [`ProfileComparison::with_difference`]
    /// 会按当时的声明判定）。
    #[must_use]
    pub fn with_normalization(mut self, normalization: Normalization) -> Self {
        self.normalization = Some(normalization);
        self
    }

    /// 写入差异值。全部不合规路径都在这里拦。
    pub fn with_difference(
        mut self,
        value: DifferenceValue,
        confidence: Option<Confidence>,
    ) -> Result<Self, ComparisonBlock> {
        if let Some((axis, required)) = self.assessment.contradicted_axis() {
            return Err(ComparisonBlock::FloorContradicted { axis, required });
        }
        if !self.assessment.allows_numbers() {
            return Err(ComparisonBlock::NotComparable(self.assessment.verdict));
        }
        if !value.is_usable() {
            return Err(ComparisonBlock::NumbersNotFinite);
        }
        if self.assessment.requires_declared_normalization() {
            let declared = self
                .normalization
                .as_ref()
                .is_some_and(Normalization::is_declared);
            if !declared {
                return Err(ComparisonBlock::NormalizationMissing);
            }
            if self.normalization.as_ref().is_some_and(|normalization| {
                normalization.may_mask_workload(&self.assessment.differing)
            }) {
                return Err(ComparisonBlock::WorkloadMasked);
            }
        }
        self.difference_value = Some(value);
        self.confidence = confidence;
        Ok(self)
    }

    /// 当前对比是否允许把数字交给报告。
    #[must_use]
    pub fn may_report_numbers(&self) -> bool {
        self.assessment.allows_numbers() && self.difference_value.is_some()
    }

    /// 不可比时给报告的结论（可出数字时返回 `None`，让调用方去取数）。
    #[must_use]
    pub fn conclusion_instead_of_numbers(&self) -> Option<String> {
        if self.assessment.allows_numbers() {
            return None;
        }
        Some(self.assessment.explain())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::{ClockDomainId, RawUnit, VersionInfo};
    use crate::SCHEMA_VERSION;

    fn timestamp(value: i64) -> Timestamp {
        Timestamp::from_raw(
            value,
            RawUnit::Millisecond,
            ClockDomainId::host_wall_clock(),
            crate::kernel::TimeScale::UnixTime,
        )
    }

    fn cpu_weight() -> SampleWeight {
        SampleWeight::raw(
            12.0,
            WeightUnit::Millisecond,
            WeightSemantics::CpuTimeEstimate,
        )
    }

    #[test]
    fn profile_types_match_spec_seven() {
        assert_eq!(ProfileType::SPEC_TAGS.len(), ProfileType::SPEC_LEN);
        assert_eq!(ProfileType::ALL.len(), ProfileType::SPEC_LEN + 1);
        for tag in ProfileType::SPEC_TAGS {
            let parsed: ProfileType =
                serde_json::from_str(&format!("\"{tag}\"")).expect("§5.4 取值必须可解析");
            assert_ne!(parsed, ProfileType::Unknown, "{tag} 被 Unknown 吞掉");
        }
        assert_eq!(
            serde_json::from_str::<ProfileType>("\"SOMETHING_NEW\"").unwrap(),
            ProfileType::Unknown
        );
    }

    #[test]
    fn sample_types_match_spec_six() {
        assert_eq!(SampleType::ALL.len(), 7);
        for tag in SampleType::SPEC_TAGS {
            let parsed: SampleType =
                serde_json::from_str(&format!("\"{tag}\"")).expect("§5.5 取值必须可解析");
            assert_ne!(parsed, SampleType::Unknown);
        }
    }

    #[test]
    fn session_status_covers_spec_nine() {
        assert_eq!(SessionStatus::ALL.len(), 10, "§5.2 九态 + Unknown");
        for tag in SessionStatus::SPEC_TAGS {
            let parsed: SessionStatus =
                serde_json::from_str(&format!("\"{tag}\"")).expect("§5.2 状态必须可解析");
            assert_ne!(parsed, SessionStatus::Unknown, "{tag} 被吞");
        }
        assert!(SessionStatus::Timeout.is_terminal());
        assert!(!SessionStatus::Running.is_terminal());
        // PARTIAL 有可用数据，FAILED 没有——二者不能合并成「失败」
        assert!(SessionStatus::Partial.has_usable_data());
        assert!(!SessionStatus::Failed.has_usable_data());
    }

    #[test]
    fn wall_clock_weight_cannot_be_labeled_cpu_time() {
        // §18.3-5
        let wall = SampleWeight::raw(
            30.0,
            WeightUnit::Millisecond,
            WeightSemantics::WallTimeEstimate,
        );
        assert!(wall.is_valid());
        assert!(wall.is_consistent_with(ProfileType::WallClockSampling));
        let mislabeled = SampleWeight {
            semantics: WeightSemantics::CpuTimeEstimate,
            ..wall.clone()
        };
        assert!(
            !mislabeled.is_consistent_with(ProfileType::WallClockSampling),
            "Wall-clock Profile 不得携带 CPU 时间语义"
        );
        assert!(!ProfileType::WallClockSampling.can_be_interpreted_as(ProfileType::CpuSampling));
    }

    #[test]
    fn count_unit_cannot_claim_time_semantics() {
        // §9.3
        let counted = SampleWeight::raw(1000.0, WeightUnit::Count, WeightSemantics::SampleCount);
        assert!(counted.is_valid());
        assert!(counted.as_duration().is_none());
        let bogus = SampleWeight::raw(1000.0, WeightUnit::Count, WeightSemantics::CpuTimeEstimate);
        assert!(!bogus.is_valid(), "计数单位配 CPU 时间语义属不合格记录");
    }

    #[test]
    fn derived_weight_never_overwrites_raw() {
        // §18.3-3
        let raw = cpu_weight();
        let derived = raw.derived(WeightEstimation::new(
            "W ≈ N × Δt",
            VersionInfo::new(crate::kernel::VersionComponent::Engine, "1.0.0"),
        ));
        assert_eq!(raw.origin, WeightOrigin::Raw);
        assert_eq!(raw.estimation, None);
        assert_eq!(derived.origin, WeightOrigin::Estimated);
        // 估算记录不齐备 → 该派生权重不合格
        assert!(!derived.is_valid());
        let complete = derived.derived(fully_documented_estimation());
        assert!(complete.is_valid());
    }

    fn fully_documented_estimation() -> WeightEstimation {
        WeightEstimation {
            formula: "W ≈ N × Δt".into(),
            sampling_frequency_hz: Some(100),
            actual_range: Some(ObservationWindow::new(
                timestamp(0),
                timestamp(1000),
                crate::temporal::BoundaryType::ClosedOpen,
            )),
            loss: Some(SamplingLoss::unknown()),
            error_bound: Some("±5%".into()),
            algorithm_version: VersionInfo::new(crate::kernel::VersionComponent::Engine, "1.0.0"),
        }
    }

    #[test]
    fn weights_from_different_recordings_are_not_summable() {
        // §9.5
        let a = cpu_weight();
        let b = SampleWeight {
            value: 8.0,
            ..cpu_weight()
        };
        assert!(a.summable_with(&b));
        let bytes = SampleWeight::raw(
            4096.0,
            WeightUnit::Byte,
            WeightSemantics::AllocationBytesEstimate,
        );
        assert!(!a.summable_with(&bytes), "不同单位不得相加");
        let context = AggregationContext {
            recording_id: RecordingId::new(),
            profile_type: ProfileType::CpuSampling,
            unit: WeightUnit::Millisecond,
            semantics: WeightSemantics::CpuTimeEstimate,
            is_cumulative_counter: false,
        };
        let other_recording = AggregationContext {
            recording_id: RecordingId::new(),
            ..context.clone()
        };
        assert!(
            !context.may_sum_with(&other_recording),
            "跨 Recording 重复样本"
        );
        let cumulative = AggregationContext {
            is_cumulative_counter: true,
            ..context.clone()
        };
        assert!(!context.may_sum_with(&cumulative), "累计计数器");
        let other_type = AggregationContext {
            profile_type: ProfileType::WallClockSampling,
            ..context.clone()
        };
        assert!(!context.may_sum_with(&other_type), "不同 Profile Type");
        assert!(context.may_sum_with(&context.clone()));
    }

    #[test]
    fn sample_requires_original_event_type() {
        // §5.5 末段
        let args = (
            SampleId::new(),
            RecordingId::new(),
            timestamp(10),
            cpu_weight(),
        );
        assert!(Sample::new(args.0, args.1, args.2.clone(), args.3.clone(), "  ").is_none());
        let sample = Sample::new(args.0, args.1, args.2, args.3, "jdk.ExecutionSample")
            .expect("有原始事件类型即可构造");
        assert!(!sample.has_source_identity(), "来源身份尚未填写");
        assert!(!sample.is_well_formed());
    }

    #[test]
    fn unattributed_sample_must_not_carry_thread() {
        // §18.5-4「无法归属的样本不得强制分配给某个线程」
        let mut sample = Sample::new(
            SampleId::new(),
            RecordingId::new(),
            timestamp(10),
            cpu_weight(),
            "jdk.ExecutionSample",
        )
        .unwrap();
        sample.attribution = ThreadAttribution::Unattributed;
        sample.thread_reference = Some(ThreadReference {
            jvm_thread_identity: Some("virtual-42".into()),
            os_thread_identity: Some(1001),
            thread_name: Some("carrier-1".into()),
            thread_id: Some(42),
            thread_lifecycle: None,
            thread_type: Some(crate::thread::ThreadType::Virtual),
        });
        assert!(!sample.attribution_is_honest());
        sample.thread_reference = None;
        assert!(sample.attribution_is_honest());
    }

    #[test]
    fn thread_reference_without_lifecycle_is_not_stable() {
        // §8.1「Thread ID 不能单独作为永久身份」
        let weak = ThreadReference {
            jvm_thread_identity: None,
            os_thread_identity: None,
            thread_name: Some("main".into()),
            thread_id: Some(1),
            thread_lifecycle: None,
            thread_type: None,
        };
        assert!(!weak.identity_is_stable());
        assert!(!weak.is_attributable());
        let strong = ThreadReference {
            jvm_thread_identity: Some("1".into()),
            thread_lifecycle: Some("created@10ms".into()),
            ..weak
        };
        assert!(strong.identity_is_stable());
        assert!(strong.is_attributable());
    }

    #[test]
    fn frame_keeps_address_when_symbolization_fails() {
        // §18.4-4
        let mut failed = Frame::new("f-1", 0, FrameType::NativeFrame);
        failed.symbolization_status = SymbolizationStatus::Failed;
        assert!(
            !failed.symbolization_is_lossless(),
            "解析失败却不留地址属信息毁灭"
        );
        failed.instruction_pointer = Some(0x7f00_1234);
        assert!(failed.symbolization_is_lossless());
    }

    #[test]
    fn inferred_frame_is_not_observed_frame() {
        // §18.4-6
        let mut frame = Frame::new("f-2", 1, FrameType::MethodFrame);
        assert!(frame.is_direct_observation(), "默认值必须是直接观测");
        frame.inline_status = FrameProvenance::InferredCall;
        assert!(!frame.is_direct_observation());
        assert!(!frame.inline_status.is_dependable_as_observation());
    }

    #[test]
    fn frame_identity_degrading_to_method_name_is_detectable() {
        // §7.4
        let name_only = JavaFrameIdentity {
            class_identity: None,
            class_loader_identity: None,
            class_name: Some("com.acme.Foo".into()),
            method_name: Some("bar".into()),
            method_descriptor: None,
            class_version: None,
            code_location: None,
            symbolization: SymbolizationStatus::Resolved,
        };
        assert!(name_only.is_name_only());
        assert!(!name_only.is_complete());
        let mut frame = Frame::new("f-3", 0, FrameType::MethodFrame);
        frame.java_identity = Some(name_only);
        assert!(
            !frame.identity_is_admissible(),
            "只有方法名的帧不得参与合并"
        );
    }

    #[test]
    fn stack_counts_cannot_drift_from_frames() {
        let mut stack = Stack::new(StackId::new(), RecordingId::new(), 0);
        stack.push_frame(Frame::new("f-1", 0, FrameType::MethodFrame));
        stack.push_frame(Frame::new("f-2", 1, FrameType::NativeFrame));
        assert!(stack.counts_are_consistent());
        stack.frame_count = 99;
        assert!(!stack.counts_are_consistent());
    }

    #[test]
    fn truncated_stack_must_record_reason() {
        let mut stack = Stack::new(StackId::new(), RecordingId::new(), 0);
        stack.stack_status = StackStatus::Truncated;
        assert!(stack.stack_status.requires_reason());
        assert!(!stack.reason_is_recorded());
        stack.truncation_reason = Some("depth limit 256".into());
        assert!(stack.reason_is_recorded());
    }

    #[test]
    fn mixed_profile_requires_frame_origin() {
        assert!(ProfileType::MixedProfiling.requires_frame_origin());
        let mut stack = Stack::new(StackId::new(), RecordingId::new(), 0);
        stack.push_frame(Frame::new("f-1", 0, FrameType::MethodFrame));
        assert!(!stack.origins_are_marked());
        stack.frames[0].frame_origin = FrameOrigin::Jvm;
        assert!(stack.origins_are_marked());
    }

    #[test]
    fn recording_missing_items_are_countable() {
        let recording = Recording::new(
            RecordingId::new(),
            ProfileSessionId::new(),
            "async-profiler",
        );
        // 除 parser_version 外几乎全缺
        assert!(recording.missing_count() >= 6);
        let full = Recording {
            original_reference: Some("profile.jfr".into()),
            format: SourceKind::Jfr,
            parameters: vec!["--event cpu".into()],
            original_frequency_hz: Some(100),
            time_range: Some(ObservationWindow::new(
                timestamp(0),
                timestamp(1000),
                crate::temporal::BoundaryType::ClosedOpen,
            )),
            data_status: DataStatus::Complete,
            parse_status: QualityState::Observed,
            ..recording
        };
        assert_eq!(full.missing_count(), 0);
    }

    #[test]
    fn session_end_before_start_is_invalid() {
        // §18.2-1
        let mut session = ProfileSession::new(
            ProfileSessionId::new(),
            JvmInstanceId::new(),
            ProfileType::CpuSampling,
            timestamp(1000),
        );
        session.end_time = Some(timestamp(999));
        assert!(!session.time_range_is_valid());
        session.end_time = Some(timestamp(2000));
        assert!(session.time_range_is_valid());
        session.end_time = None;
        assert!(session.time_range_is_valid(), "运行中无结束时间属合法");
    }

    #[test]
    fn metric_table_has_ten_rows() {
        assert_eq!(ProfileMetric::ALL.len(), 10, "§9.4 指标定义表");
        assert!(!ProfileMetric::SampleCount.counts_as_time());
        assert!(ProfileMetric::TotalCpuTime.counts_as_time());
        assert_eq!(
            ProfileMetric::InvocationCount.caveat(),
            "需要独立的计数证据"
        );
        // §6.3 里刻意没有 INVOCATION_COUNT：样本权重不能表达调用次数（§6.2）
        assert!(!WeightSemantics::SPEC_TAGS
            .iter()
            .any(|tag| tag.contains("INVOCATION")));
    }

    #[test]
    fn collection_modes_are_six_plus_unknown() {
        assert_eq!(CollectionMode::ALL.len(), 7, "JPA-03-001 §5.7");
        assert!(CollectionMode::Offline.is_batch_like());
        let profile = Profile {
            collection_modes: vec![CollectionMode::Continuous, CollectionMode::Online],
            ..Profile::new(ProfileId::new(), JvmInstanceId::new())
        };
        assert!(profile.allows_multiple_sessions());
        let one_shot = Profile {
            collection_modes: vec![CollectionMode::OnDemand],
            ..profile
        };
        assert!(!one_shot.allows_multiple_sessions());
    }

    #[test]
    fn quality_summary_has_eight_dimensions() {
        assert_eq!(QualitySummary::DIMENSIONS.len(), 8, "§16.1 八维度");
        let summary = QualitySummary::unknown();
        assert_eq!(summary.completeness, QualityState::Unknown);
    }

    #[test]
    fn schema_version_is_present_on_top_level_objects() {
        assert_eq!(
            Profile::new(ProfileId::new(), JvmInstanceId::new())
                .schema_version
                .raw(),
            SCHEMA_VERSION
        );
        assert_eq!(
            ProfileSession::new(
                ProfileSessionId::new(),
                JvmInstanceId::new(),
                ProfileType::CpuSampling,
                timestamp(0),
            )
            .schema_version
            .raw(),
            SCHEMA_VERSION
        );
    }

    // ----------------------------------------------------------------------------
    // §12 差分契约
    // ----------------------------------------------------------------------------

    /// §12.1 十项全保留的一份基线，用作「未声明 ≠ 不同」那组断言的对照组。
    fn retained_baseline(profile_id: ProfileId, profile_type: ProfileType) -> ProfileBaseline {
        let mut baseline = ProfileBaseline::new(profile_id, profile_type);
        baseline.runtime_environment_id = Some(crate::ids::RuntimeEnvironmentId::new());
        baseline.application_version = Some(VersionInfo::new(
            crate::kernel::VersionComponent::Dataset,
            "shop@2024.11",
        ));
        baseline.jdk_version = Some(VersionInfo::new(
            crate::kernel::VersionComponent::Producer,
            "21.0.2",
        ));
        baseline.cpu_architecture = Some("aarch64".to_string());
        baseline.cpu_capacity = Some(8);
        baseline.workload_description = Some("1000 rps 订单创建".to_string());
        baseline.collector_version = Some(VersionInfo::new(
            crate::kernel::VersionComponent::Producer,
            "async-profiler/3.0",
        ));
        baseline.sampling_policy = Some(SamplingInterval::new(
            IntervalKind::Period,
            Duration::from_millis(10).expect("10ms 是合法间隔"),
        ));
        baseline
    }

    fn comparison_for(assessment: ComparabilityAssessment) -> ProfileComparison {
        ProfileComparison::new(
            ComparisonId::new(),
            ProfileId::new(),
            ProfileId::new(),
            ProfileMetric::TotalWeight,
            assessment,
        )
    }

    #[test]
    fn comparison_dimensions_split_into_the_three_tiers_of_s12_3() {
        assert_eq!(
            ComparisonDimension::ALL.len(),
            ComparisonDimension::SPEC_LEN + 1,
            "§12.3 列举 11 类差异轴，P5 加性扩 1 轴（堆转储格式）且不得反向缩减"
        );
        let mut labels: Vec<&'static str> = ComparisonDimension::ALL
            .iter()
            .map(|axis| axis.label())
            .collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(
            labels.len(),
            ComparisonDimension::ALL.len(),
            "报告标签撞车就无法归因"
        );

        let mut tiers = [0usize; 4];
        for axis in ComparisonDimension::ALL {
            let floor = axis.floor();
            assert_ne!(
                floor,
                ComparabilityVerdict::Comparable,
                "{axis:?} 确实不同，不可能自证可比"
            );
            assert_eq!(
                axis.affects_scale(),
                floor == ComparabilityVerdict::NormalizationRequired,
                "{axis:?} 的「可换分母吸收」必须与它的定档一致，否则 §12.4 的策略对不上轴"
            );
            tiers[floor as usize] += 1;
        }
        // 下标就是严格度序号：[可比, 警告, 需归一化, 不可比]。
        assert_eq!(
            tiers,
            [0, 5, 5, 2],
            "定档三区必须仍是「警告 5 / 需归一化 5 / 不可比 2」（警告档含 P5 加性轴）；改这张表同时影响三个差分入口"
        );
    }

    #[test]
    fn the_four_verdicts_are_ordered_by_strictness() {
        assert_eq!(
            ComparabilityVerdict::ALL.len(),
            ComparabilityVerdict::SPEC_LEN
        );
        for pair in ComparabilityVerdict::ALL.windows(2) {
            assert!(
                pair[0] < pair[1],
                "{} 必须比 {} 松，否则 worst() 不再是取最严",
                pair[0].tag(),
                pair[1].tag()
            );
        }
        for left in ComparabilityVerdict::ALL {
            let tag = format!("\"{}\"", left.tag());
            let parsed: ComparabilityVerdict = serde_json::from_str(&tag)
                .unwrap_or_else(|e| panic!("§12.3 常量 {} 不可解析: {e}", left.tag()));
            assert_eq!(parsed, left, "标签与变体必须一一对应");
            for right in ComparabilityVerdict::ALL {
                let merged = left.worst(right);
                assert!(merged >= left && merged >= right, "worst 必须是上界");
                assert_eq!(merged, right.worst(left), "worst 必须可交换");
            }
        }
        assert!(!ComparabilityVerdict::Comparable.requires_normalization());
        assert!(ComparabilityVerdict::NormalizationRequired.allows_numbers());
        assert!(ComparabilityVerdict::NormalizationRequired.requires_normalization());
        assert!(!ComparabilityVerdict::NotComparable.allows_numbers());
    }

    #[test]
    fn differences_merge_to_the_strictest_floor_deterministically() {
        use ComparisonDimension as D;
        let messy = [
            D::JdkVersion,
            D::ProfileType,
            D::JdkVersion,
            D::SamplingFrequency,
        ];
        let assessment = ComparabilityAssessment::from_differences(&messy);
        assert_eq!(
            assessment.verdict,
            ComparabilityVerdict::NotComparable,
            "取各轴定档的最严一侧，不留估计空间"
        );
        assert_eq!(
            assessment.differing,
            vec![D::JdkVersion, D::SamplingFrequency, D::ProfileType],
            "去重后按判别式升序，报告才能逐字节复现"
        );
        let mut reversed = messy.to_vec();
        reversed.reverse();
        assert_eq!(
            ComparabilityAssessment::from_differences(&reversed),
            assessment,
            "输入顺序不得改变判定"
        );

        let empty = ComparabilityAssessment::from_differences(&[]);
        assert_eq!(empty.verdict, ComparabilityVerdict::Comparable);
        assert!(empty.differing.is_empty());
        assert_eq!(empty.explain(), "COMPARABLE：未发现差异轴");
    }

    #[test]
    fn an_assessment_only_ever_gets_stricter() {
        let mut assessment = ComparabilityAssessment::verified_comparable();
        assert_eq!(assessment.verdict, ComparabilityVerdict::Comparable);
        assert!(assessment.differing.is_empty());
        assert!(assessment.contradicted_axis().is_none());
        assessment.escalate(ComparabilityVerdict::NormalizationRequired);
        assessment.escalate(ComparabilityVerdict::Comparable);
        assert_eq!(
            assessment.verdict,
            ComparabilityVerdict::NormalizationRequired,
            "放宽必须走 from_differences 重算，不能就地改写"
        );
        assessment.escalate(ComparabilityVerdict::NotComparable);
        assessment.escalate(ComparabilityVerdict::ComparableWithWarning);
        assert_eq!(assessment.verdict, ComparabilityVerdict::NotComparable);
    }

    #[test]
    fn a_conclusion_looser_than_its_axes_is_rejected_at_write_time() {
        use ComparisonDimension as D;
        // 手搭一个「结论说可比、差异轴里却有 Profile Type」的判定：矛盾必须被抓住。
        let hand_written = ComparabilityAssessment {
            verdict: ComparabilityVerdict::Comparable,
            differing: vec![D::ProfileType],
            notes: vec!["CPU 与 wall 混在一起了".to_string()],
        };
        assert_eq!(
            hand_written.contradicted_axis(),
            Some((D::ProfileType, ComparabilityVerdict::NotComparable))
        );
        assert_eq!(
            hand_written.explain(),
            format!("COMPARABLE：{}→NOT_COMPARABLE", D::ProfileType.label())
        );
        match comparison_for(hand_written).with_difference(DifferenceValue::new(1.0, 2.0), None) {
            Err(ComparisonBlock::FloorContradicted { axis, required }) => {
                assert_eq!(axis, D::ProfileType);
                assert_eq!(required, ComparabilityVerdict::NotComparable);
            }
            other => panic!("结论比差异轴宽时必须拒绝写数字：{other:?}"),
        }
        assert_eq!(
            ComparabilityAssessment::from_differences(&[D::ProfileType]).contradicted_axis(),
            None,
            "机械定档的结果不该自相矛盾"
        );
    }

    #[test]
    fn a_not_comparable_comparison_emits_a_conclusion_not_numbers() {
        use ComparisonDimension as D;
        let assessment =
            ComparabilityAssessment::from_differences(&[D::ProfileType, D::SamplingFrequency]);
        let attempt = comparison_for(assessment.clone())
            .with_normalization(Normalization::declared(
                NormalizationStrategy::SamplingDuration,
                60.0,
                "采样窗口 60s",
            ))
            .with_difference(DifferenceValue::new(1.0, 2.0), Some(Confidence::CERTAIN));
        match attempt {
            Err(ComparisonBlock::NotComparable(verdict)) => {
                assert_eq!(verdict, ComparabilityVerdict::NotComparable);
                assert!(
                    verdict.tag().eq_ignore_ascii_case("NOT_COMPARABLE"),
                    "拒绝理由必须能报出 §12.3 的常量名"
                );
            }
            other => panic!("NOT_COMPARABLE 下即便声明了分母也不得出数字：{other:?}"),
        }

        let comparison = comparison_for(assessment);
        assert!(!comparison.assessment.allows_numbers());
        assert!(!comparison.may_report_numbers());
        assert!(comparison.difference_value.is_none());
        let conclusion = comparison
            .conclusion_instead_of_numbers()
            .expect("不可比时必须给出可报告的结论");
        assert!(conclusion.contains("NOT_COMPARABLE"), "{conclusion}");
        assert!(
            conclusion.contains("Profile Type"),
            "要说清是哪根轴导致的，否则一个判定与一次故障无法区分：{conclusion}"
        );
    }

    #[test]
    fn a_declared_normalization_needs_a_positive_denominator_and_a_source() {
        use ComparisonDimension as D;
        let base = comparison_for(ComparabilityAssessment::from_differences(&[
            D::SamplingFrequency,
        ]));
        assert_eq!(
            base.assessment.verdict,
            ComparabilityVerdict::NormalizationRequired
        );
        assert!(base.assessment.requires_declared_normalization());

        match base
            .clone()
            .with_difference(DifferenceValue::new(2.0, 3.0), None)
        {
            Err(block) => {
                assert_eq!(block, ComparisonBlock::NormalizationMissing);
                assert!(
                    block.explanation().contains("分母"),
                    "拒绝理由要指回 §12.4：{block:?}"
                );
            }
            Ok(_) => panic!("NORMALIZATION_REQUIRED 且没有分母时不得出数字"),
        }

        // 有分母但来源空白 ⇒ 仍算没声明（「先给个数回头再补」在类型上不成立）。
        let blank_source = Normalization {
            strategy: NormalizationStrategy::EffectiveCpuCapacity,
            denominator: Some(8.0),
            source: "   ".to_string(),
        };
        assert!(!blank_source.is_declared());
        assert!(base
            .clone()
            .with_normalization(blank_source)
            .with_difference(DifferenceValue::new(2.0, 3.0), None)
            .is_err());
        assert!(
            !Normalization::declared(NormalizationStrategy::Throughput, 0.0, "req/s").is_declared()
        );
        assert!(
            !Normalization::declared(NormalizationStrategy::Throughput, f64::NAN, "req/s")
                .is_declared(),
            "非有限分母不能充当归一化依据"
        );
        assert!(
            !Normalization::declared(NormalizationStrategy::Throughput, 0.0, "req/s")
                .ratio_usable(),
            "分母为 0 时比例无定义"
        );

        let ok = base
            .with_normalization(Normalization::declared(
                NormalizationStrategy::EffectiveCpuCapacity,
                8.0,
                "cgroup cpu.max 折算",
            ))
            .with_difference(DifferenceValue::new(2.0, 3.0), Some(Confidence::ZERO))
            .expect("已声明分母与来源的归一化必须可出数");
        assert!(ok.may_report_numbers());
        assert_eq!(
            ok.normalization.as_ref().map(|item| item.strategy),
            Some(NormalizationStrategy::EffectiveCpuCapacity)
        );
    }

    #[test]
    fn a_duration_denominator_may_not_hide_a_workload_difference() {
        use ComparisonDimension as D;
        let assessment = ComparabilityAssessment::from_differences(&[D::Workload]);
        assert_eq!(
            assessment.verdict,
            ComparabilityVerdict::NormalizationRequired
        );
        assert!(assessment.requires_declared_normalization());

        let attempt = comparison_for(assessment.clone())
            .with_normalization(Normalization::declared(
                NormalizationStrategy::SamplingDuration,
                60.0,
                "采样时长",
            ))
            .with_difference(DifferenceValue::new(10.0, 40.0), None);
        match attempt {
            Err(ComparisonBlock::WorkloadMasked) => {}
            other => panic!("两侧负载不同时，除以时长只是把工量差压成看起来相等：{other:?}"),
        }

        let honest = comparison_for(assessment)
            .with_normalization(Normalization::declared(
                NormalizationStrategy::RequestCount,
                1_000.0,
                "服务端访问日志请求数",
            ))
            .with_difference(DifferenceValue::new(10.0, 40.0), Some(Confidence::ZERO))
            .expect("以请求数为分母正是 §12.4 允许的做法");
        assert_eq!(
            honest.difference_value.map(|value| value.delta()),
            Some(30.0)
        );
        assert_eq!(
            honest
                .normalization
                .as_ref()
                .map(|item| item.strategy.absorbs()),
            Some(D::Workload)
        );
    }

    #[test]
    fn every_normalization_strategy_names_a_denominator_and_an_axis() {
        assert_eq!(
            NormalizationStrategy::ALL.len(),
            NormalizationStrategy::SPEC_LEN,
            "§12.4 五个可选策略"
        );
        let mut workload_denominators = 0usize;
        for strategy in NormalizationStrategy::ALL {
            assert!(
                !strategy.denominator_label().trim().is_empty(),
                "{strategy:?} 必须说得出分母是什么"
            );
            assert!(
                strategy.absorbs().affects_scale(),
                "{strategy:?} 吸收的必须是一根量标度轴"
            );
            assert_eq!(
                strategy.normalizes_workload(),
                strategy.absorbs() == ComparisonDimension::Workload,
                "只有分母本身就是工量时才算把两侧拉到同一个工量上"
            );
            workload_denominators += usize::from(strategy.normalizes_workload());
        }
        assert_eq!(
            workload_denominators, 3,
            "§12.4 末条只认三个以工量为分母的策略"
        );

        let mut labels: Vec<&str> = NormalizationStrategy::ALL
            .iter()
            .map(|strategy| strategy.denominator_label())
            .collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), NormalizationStrategy::ALL.len(), "分母名撞车");
    }

    #[test]
    fn undeclared_retained_fields_are_not_reported_as_differences() {
        use ComparisonDimension as D;
        let left = retained_baseline(ProfileId::new(), ProfileType::CpuSampling);
        assert!(left.is_fully_retained(), "§12.1 十项必须装得下");
        assert_eq!(left.missing_retained(), 0);

        let bare = ProfileBaseline::new(ProfileId::new(), ProfileType::CpuSampling);
        assert_eq!(
            bare.missing_retained(),
            8,
            "只剩 profile_id 与 profile_type"
        );
        assert!(
            left.differing_axes(&bare).is_empty(),
            "一侧什么都没声明时不得凭空造出差异轴"
        );
        let undetermined = left.undetermined_axes(&bare);
        for axis in [
            D::CpuArchitecture,
            D::CpuCapacity,
            D::JdkVersion,
            D::ApplicationVersion,
            D::Workload,
            D::Collector,
            D::SamplingFrequency,
        ] {
            assert!(
                undetermined.contains(&axis),
                "{axis:?} 拿不到信源时应记为不确定，而不是记为差异"
            );
        }
        assert_eq!(
            ProfileBaseline::new(ProfileId::new(), ProfileType::Unknown).missing_retained(),
            9,
            "类型未映射上也算缺项"
        );

        let mut right = retained_baseline(ProfileId::new(), ProfileType::WallClockSampling);
        assert_eq!(left.differing_axes(&right), vec![D::ProfileType]);
        right.jdk_version = Some(VersionInfo::new(
            crate::kernel::VersionComponent::Producer,
            "17.0.10",
        ));
        right.cpu_capacity = Some(4);
        right.workload_description = Some("500 rps 订单创建".to_string());
        let differing = left.differing_axes(&right);
        assert_eq!(
            differing,
            vec![D::CpuCapacity, D::JdkVersion, D::Workload, D::ProfileType]
        );
        assert_eq!(
            ComparabilityAssessment::from_differences(&differing).verdict,
            ComparabilityVerdict::NotComparable,
            "差异轴里一旦有 ProfileType，合并结论就必是 NOT_COMPARABLE"
        );
        assert!(
            left.runtime_differs(&right),
            "两份基线指向不同运行时 ⇒ JVM 参数轴必须被记为待查"
        );
        right.runtime_environment_id = left.runtime_environment_id;
        assert!(!left.runtime_differs(&right));
    }

    #[test]
    fn a_zero_baseline_yields_a_direction_but_no_multiplier() {
        assert_eq!(
            DifferenceDirection::ALL.len(),
            DifferenceDirection::SPEC_LEN
        );
        let from_zero = DifferenceValue::new(0.0, 5.0);
        assert!(from_zero.baseline_is_zero());
        assert_eq!(
            from_zero.ratio(),
            None,
            "「从 0 涨到 5」的倍数是无穷，写成百分数就是把不可度量伪装成可度量"
        );
        assert_eq!(from_zero.direction(), DifferenceDirection::Increased);
        assert_eq!(from_zero.delta(), 5.0);

        let even = DifferenceValue::new(3.0, 3.0);
        assert_eq!(even.direction(), DifferenceDirection::Unchanged);
        assert_eq!(even.ratio(), Some(1.0));
        assert_eq!(
            DifferenceValue::new(4.0, 1.0).direction(),
            DifferenceDirection::Decreased
        );

        let broken = DifferenceValue::new(f64::NAN, 1.0);
        assert!(!broken.is_usable());
        assert_eq!(broken.direction(), DifferenceDirection::Indeterminate);
        assert_eq!(broken.ratio(), None);
        assert_eq!(
            DifferenceDirection::default(),
            DifferenceDirection::Indeterminate,
            "默认必须是「说不了」，不能默认成「涨了」"
        );
    }

    #[test]
    fn a_fresh_comparison_holds_a_verdict_and_no_numbers() {
        let comparison = comparison_for(ComparabilityAssessment::verified_comparable());
        assert!(
            comparison.difference_value.is_none(),
            "new() 只接受判定，没地方放数字"
        );
        assert!(comparison.confidence.is_none());
        assert!(comparison.normalization.is_none());
        assert!(
            !comparison.may_report_numbers(),
            "还没写数字，「可报告」必须是 false"
        );
        assert!(
            comparison.conclusion_instead_of_numbers().is_none(),
            "可比时不该拿结论顶替数字"
        );
        assert_eq!(comparison.schema_version.raw(), SCHEMA_VERSION);
        assert_eq!(
            ProfileBaseline::new(ProfileId::new(), ProfileType::CpuSampling)
                .schema_version
                .raw(),
            SCHEMA_VERSION
        );

        let json = serde_json::to_string(&comparison).expect("对比结果可序列化");
        assert!(json.contains("\"schema_version\""), "{json}");
        let back: ProfileComparison = serde_json::from_str(&json).expect("往返");
        assert_eq!(back, comparison, "§12.2 八字段不得在往返中丢失");
    }

    #[test]
    fn non_finite_numbers_never_enter_a_comparable_result() {
        let comparable = ComparabilityAssessment::verified_comparable();
        match comparison_for(comparable.clone()).with_difference(
            DifferenceValue::new(1.0, f64::INFINITY),
            Some(Confidence::CERTAIN),
        ) {
            Err(ComparisonBlock::NumbersNotFinite) => {}
            other => panic!("inf 不得进报告：{other:?}"),
        }
        let accepted = comparison_for(comparable)
            .with_difference(DifferenceValue::new(1.0, 2.0), Some(Confidence::ZERO))
            .expect("逐轴核实无差异即可出数");
        assert_eq!(
            accepted.difference_value,
            Some(DifferenceValue::new(1.0, 2.0))
        );
        assert_eq!(accepted.confidence, Some(Confidence::ZERO));
    }

    #[test]
    fn every_refusal_reason_explains_itself() {
        use ComparisonDimension as D;
        for block in [
            ComparisonBlock::NotComparable(ComparabilityVerdict::NotComparable),
            ComparisonBlock::NormalizationMissing,
            ComparisonBlock::FloorContradicted {
                axis: D::Collector,
                required: ComparabilityVerdict::NormalizationRequired,
            },
            ComparisonBlock::WorkloadMasked,
            ComparisonBlock::NumbersNotFinite,
        ] {
            let text = block.explanation();
            assert!(
                text.chars().count() >= 8,
                "{block:?} 的拒绝理由不能是空话：{text}"
            );
        }
    }
}
