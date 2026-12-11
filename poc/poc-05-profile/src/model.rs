//! JPA Profile 统一模型的 **PoC 侧镜像**（JPA-09-004 §8.1：「不同 CPU Profile 数据源
//! 能否统一转换为 JPA Profile 模型」）。
//!
//! ## 为什么是「镜像」而不是「简化版」
//!
//! §8.1 要验证的是**映射可行性**，而映射可行性只在一种情况下成立：目标模型的
//! 必填字段能被每种来源填上，且语义守卫在来源边界上真的拦得住。所以本模块刻意
//! 保留 `crates/domain/src/profile.rs`（WP-P2-004）里的**同名枚举与同名判据**——
//! `WeightUnit` / `WeightSemantics` / `WeightOrigin` / `FrameType` / `FrameProvenance`
//! / `FrameOrigin` / `StackStatus` / `SymbolizationStatus` / `IntervalKind` /
//! `ThreadAttribution`——而不是另造一套 PoC 专用词表。若 PoC 用简化词表通过，
//! 结论对产品是**无效的**（它证明的是简化模型可行）。
//!
//! 有意省略的部分（PoC 不需要，产品侧已在 domain 实现）：`SourceLocation`、
//! `JavaFrameIdentity`/`NativeFrameIdentity` 的完整字段、`StackId`/`RecordingId`
//! 新类型、serde `#[serde(other)]` 兼容层。凡省略处都在注释里写明。
//!
//! ## 三条从 domain 逐字保留的判据（本 PoC 的核心断言对象）
//!
//! 1. [`SampleWeight::summable_with`]——唯一可加性判据（§18.3）；
//! 2. [`Frame::is_direct_observation`] + [`Frame::identity_is_admissible`]——
//!    推断帧不得伪装直接采集、身份不得只由方法名确定（§18.4-5/6）；
//! 3. [`ProfileSession::may_sum_with`]——跨 unit / semantics / profile_type /
//!    recording 的相加必须显式拒绝（§18.3-5、§5.4 注意 2）。

use serde::Serialize;

// ---------------------------------------------------------------------------
// Profile 类型（§8.4 五类采样语义在这里落成枚举）
// ---------------------------------------------------------------------------

/// Profile 类型。取值镜像 `domain::profile::ProfileType`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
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
    /// 未分类（新采集器未映射时的显式表态，不得静默当 CPU）
    Unknown,
}

impl ProfileType {
    /// 全部取值（含 `Unknown`）。
    pub const ALL: [ProfileType; 8] = [
        ProfileType::CpuSampling,
        ProfileType::WallClockSampling,
        ProfileType::AllocationSampling,
        ProfileType::LockContentionSampling,
        ProfileType::OffCpuProfiling,
        ProfileType::NativeProfiling,
        ProfileType::MixedProfiling,
        ProfileType::Unknown,
    ];

    /// 口径文案（镜像 `domain::profile::ProfileMetric::caveat()` 的 §8.4 部分）。
    ///
    /// 这段文字是**产品输出的一部分**，不是注释：报告/CLI/UI 必须原样带出，
    /// 否则读者会把「样本数」读成「CPU 占用率」或「调用次数」。
    pub const fn caveat(&self) -> &'static str {
        match self {
            ProfileType::CpuSampling => {
                "CPU 样本数不等于 CPU 占用率；样本反映的是采样时刻的执行栈，不是调用次数或耗时总和"
            }
            ProfileType::WallClockSampling => "墙钟样本包含阻塞、等待与睡眠时间，不等于 CPU 消耗",
            ProfileType::AllocationSampling => "分配样本是采样事件，不代表全部对象分配量",
            ProfileType::LockContentionSampling => "锁样本反映竞争时刻的栈，不等于锁持有时间",
            ProfileType::OffCpuProfiling => "Off-CPU 样本反映未运行期间，不能与 CPU 样本相加",
            ProfileType::NativeProfiling | ProfileType::MixedProfiling => {
                "Native 帧的符号与行号可用性弱于 Java 帧，宽度只表示样本权重"
            }
            ProfileType::Unknown => "采集语义未判定，禁止参与任何跨来源聚合与差分",
        }
    }

    /// 该类型是否表达「CPU 消耗」语义（用于拒绝把 wall/lock 当 CPU 报）。
    pub const fn observes_cpu(&self) -> bool {
        matches!(self, ProfileType::CpuSampling | ProfileType::MixedProfiling)
    }
}

// ---------------------------------------------------------------------------
// Sample Weight（§8.3 第 4 项 + §8.5-2「保留原始单位和解释方式」）
// ---------------------------------------------------------------------------

/// 权重单位。取值镜像 `domain::profile::WeightUnit`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum WeightUnit {
    Nanosecond,
    Microsecond,
    Millisecond,
    Byte,
    Count,
    /// 未声明——不合格记录（[`SampleWeight::is_valid`] 为 false）。
    Unknown,
}

/// 权重语义。取值镜像 `domain::profile::WeightSemantics`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum WeightSemantics {
    /// 样本计数（async-profiler collapsed 尾列、JFR ExecutionSample 都属此类）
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
    Unknown,
}

impl WeightSemantics {
    /// 语义与单位是否自洽（§18.3-1/2 合并成一条判据）。
    pub const fn unit_is_compatible(self, unit: WeightUnit) -> bool {
        use WeightSemantics as S;
        use WeightUnit as U;
        match self {
            S::SampleCount | S::EventCount => matches!(unit, U::Count),
            S::CpuTimeEstimate | S::WallTimeEstimate | S::ContentionTimeEstimate => {
                matches!(unit, U::Nanosecond | U::Microsecond | U::Millisecond)
            }
            S::AllocationBytesEstimate => matches!(unit, U::Byte),
            S::Unknown => false,
        }
    }
}

/// 权重来源。取值镜像 `domain::profile::WeightOrigin`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum WeightOrigin {
    /// 采集器直接给出的原始权重
    Raw,
    /// 由样本计数等推算的派生权重
    Estimated,
    /// 未记录
    Unknown,
}

/// 一条样本权重：值 + 单位 + 语义 + 来源，四者缺一不可（§8.5-2）。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SampleWeight {
    /// 数值。用 `f64` 与 domain 一致——collapsed 允许出现小数权重，
    /// 强行 `u64` 会静默丢精度（本 PoC 对此有专门负例）。
    pub value: f64,
    pub unit: WeightUnit,
    pub semantics: WeightSemantics,
    pub origin: WeightOrigin,
    /// 权重原文（§8.5-2 可回溯：报告里能反查到文件里的字面量）。
    pub raw: String,
    /// 单位是**推断**得来（纯文本格式不含单位字段）——必须显式标注，
    /// 不得伪装成采集器声明。这是 §8.5-2 最容易失守的地方。
    pub unit_inferred: bool,
}

impl SampleWeight {
    /// 采集器声明的原始权重。
    pub fn raw(
        value: f64,
        unit: WeightUnit,
        semantics: WeightSemantics,
        raw: impl Into<String>,
    ) -> Self {
        Self {
            value,
            unit,
            semantics,
            origin: WeightOrigin::Raw,
            raw: raw.into(),
            unit_inferred: false,
        }
    }

    /// 单位与语义是否自洽。
    pub fn is_valid(&self) -> bool {
        self.unit != WeightUnit::Unknown
            && self.semantics != WeightSemantics::Unknown
            && self.semantics.unit_is_compatible(self.unit)
    }

    /// 是否与 Profile 类型相容（§18.3-5）。
    pub fn is_consistent_with(&self, profile_type: ProfileType) -> bool {
        match profile_type {
            ProfileType::CpuSampling | ProfileType::MixedProfiling => !matches!(
                self.semantics,
                WeightSemantics::WallTimeEstimate | WeightSemantics::ContentionTimeEstimate
            ),
            ProfileType::WallClockSampling => !matches!(
                self.semantics,
                WeightSemantics::AllocationBytesEstimate | WeightSemantics::ContentionTimeEstimate
            ),
            ProfileType::AllocationSampling => {
                !matches!(self.semantics, WeightSemantics::WallTimeEstimate)
            }
            ProfileType::LockContentionSampling | ProfileType::OffCpuProfiling => {
                !matches!(self.semantics, WeightSemantics::AllocationBytesEstimate)
            }
            // 未分类不做任何相容性担保
            ProfileType::Unknown | ProfileType::NativeProfiling => true,
        }
    }

    /// **唯一可加性判据**（§18.3）：单位与语义同时相同才允许相加。
    ///
    /// 注意「同为时间单位」不够——`ms` 的 `SampleCount` 与 `ms` 的
    /// `WallTimeEstimate` 相加会把「样本条数」和「墙钟毫秒」混成一个无意义总量。
    pub fn summable_with(&self, other: &SampleWeight) -> bool {
        self.unit == other.unit && self.semantics == other.semantics
    }
}

// ---------------------------------------------------------------------------
// Sampling Interval（§8.3 第 6 项）
// ---------------------------------------------------------------------------

/// 间隔口径。取值镜像 `domain::profile::IntervalKind`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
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
    Unknown,
}

/// 采样间隔记录（§8.3 第 6 项）。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SamplingInterval {
    pub kind: IntervalKind,
    /// 间隔长度（纳秒）。`None` = 该来源根本没给出，**不得填 0 冒充**。
    pub period_ns: Option<u64>,
    /// 证据出处（文件:行 / 事件名#字段），无证据必须为 None 并计入质量摘要。
    pub evidence: Option<String>,
    /// 由样本时间戳实测推得的间隔中位数（与声明值并列，不互相覆盖）。
    pub observed_median_ns: Option<u64>,
    pub observed_pairs: usize,
}

impl SamplingInterval {
    /// 完全没有间隔信息（collapsed 纯文本的标准下场）。
    pub const fn absent() -> Self {
        Self {
            kind: IntervalKind::Unknown,
            period_ns: None,
            evidence: None,
            observed_median_ns: None,
            observed_pairs: 0,
        }
    }

    /// 声明值与实测值是否冲突（镜像 domain 的同名判据：只判「都给了且不同」，
    /// 不判差异多大算异常——那是分析层的规则）。
    pub fn declared_differs_from_actual(&self) -> bool {
        match (self.period_ns, self.observed_median_ns) {
            (Some(d), Some(a)) => d != a,
            _ => false,
        }
    }
}

/// 手写 `Default` 而不用 derive：`kind` 必须显式是 `Unknown`——derive 会把
/// 「没数据」误读成「配置了零间隔」（JPA-09-004 §8.5-2 同源纪律）。
impl Default for SamplingInterval {
    fn default() -> Self {
        Self::absent()
    }
}

// ---------------------------------------------------------------------------
// Frame / Stack（§8.3 第 8~11 项 + §8.5-5 Inline 区分）
// ---------------------------------------------------------------------------

/// 帧类型。取值镜像 `domain::profile::FrameType`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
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
    /// 无法识别（显式表态，不得默认当 Java）
    UnknownFrame,
}

/// 帧的来源性质（§7.5 三类；镜像 `domain::profile::FrameProvenance`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum FrameProvenance {
    /// 真实观测到的机器栈帧
    ObservedMachineFrame,
    /// 通过 JIT 元数据恢复的内联帧
    RecoveredInlineFrame,
    /// 由符号/启发式推断出的帧（不得参与「直接采集」表述）
    InferredFrame,
    /// 未记录
    Unknown,
}

impl FrameProvenance {
    /// 是否算直接观测（§18.4-6）。
    pub const fn is_direct_observation(self) -> bool {
        matches!(self, FrameProvenance::ObservedMachineFrame)
    }
}

/// 帧所属执行环境。取值镜像 `domain::profile::FrameOrigin`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum FrameOrigin {
    Jvm,
    Native,
    Kernel,
    Unknown,
}

/// 符号解析状态。取值镜像 `domain::profile::SymbolizationStatus`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum SymbolizationStatus {
    Resolved,
    Partial,
    Failed,
    NotApplicable,
    Unknown,
}

/// 一帧。只保留 POC-05 需要判定形态的字段（`SourceLocation` 与两个 identity
/// 结构体在产品侧由 domain 承载，此处以 `method_reference` / `symbol_name` 代位）。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Frame {
    pub frame_index: u32,
    pub frame_type: FrameType,
    pub frame_origin: FrameOrigin,
    pub inline_status: FrameProvenance,
    pub symbolization_status: SymbolizationStatus,
    /// 原始帧文本（§8.5-2 回溯用；符号解析失败时必须留着原文）。
    pub symbol_name: Option<String>,
    /// 结构化方法引用（`类#方法(描述符)`）；只有它才构成「身份」。
    ///
    /// domain 侧对应 `Frame::java_identity`，其 `identity_is_admissible()` 的
    /// 判据是「不得只由方法名确定」。这里用「是否有 descriptor」等价表达。
    pub method_reference: Option<String>,
    /// 指令地址（§18.4-4：符号解析失败不得删除原始地址）。
    pub instruction_pointer: Option<u64>,
    /// 该帧形态判定的证据（marker / JFR 字段路径）。
    pub evidence: String,
}

impl Frame {
    /// 是否为直接观测帧（§18.4-6）。
    pub const fn is_direct_observation(&self) -> bool {
        self.inline_status.is_direct_observation()
    }

    /// 身份是否足以参与跨样本合并（§18.1-5 / §18.4-5 的 PoC 等价判据）。
    ///
    /// Java 帧要求 descriptor（否则重载会被误并）；Native/Kernel 帧要求可定位
    /// （符号名或地址至少有一个）；类型都识别不了的帧**宁可匿名也不误合并**。
    pub fn identity_is_admissible(&self) -> bool {
        match self.frame_type {
            FrameType::MethodFrame => self.method_reference.is_some(),
            FrameType::NativeFrame | FrameType::KernelFrame | FrameType::JvmInternalFrame => {
                self.symbol_name.is_some() || self.instruction_pointer.is_some()
            }
            FrameType::RuntimeFrame => self.symbol_name.is_some(),
            FrameType::UnknownFrame => false,
        }
    }

    /// 符号解析失败时是否保住了原始信息（§18.4-4）。
    pub fn symbolization_is_lossless(&self) -> bool {
        !matches!(
            self.symbolization_status,
            SymbolizationStatus::Failed | SymbolizationStatus::Unknown
        ) || self.symbol_name.is_some()
            || self.instruction_pointer.is_some()
    }
}

/// 栈状态。取值镜像 `domain::profile::StackStatus`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum StackStatus {
    Complete,
    Partial,
    Truncated,
    SymbolizationFailed,
    UnwindFailed,
    Unknown,
}

impl StackStatus {
    /// 截断/失败类状态必须写原因（domain 的 `requires_reason()` 等价）。
    pub const fn requires_reason(self) -> bool {
        matches!(
            self,
            StackStatus::Partial
                | StackStatus::Truncated
                | StackStatus::SymbolizationFailed
                | StackStatus::UnwindFailed
        )
    }
}

/// 栈的来源：直接采集 vs 由文本重建（§8.5-1 的「多来源一契约」里必须留痕的维度）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum StackOrigin {
    /// 采集器给出结构化帧列表（JFR `stackTrace.frames`）
    DirectCapture,
    /// 由文本帧链重建（collapsed 行）
    ReconstructedFromText,
    /// 未记录
    Unknown,
}

/// 一条调用栈。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Stack {
    pub stack_id: String,
    /// 采集器声明的帧数（可能与实际保留帧数不同——截断时保留原始深度）。
    pub frame_count: u32,
    pub stack_depth: Option<u32>,
    pub stack_status: StackStatus,
    pub truncation_reason: Option<String>,
    pub symbolization_status: SymbolizationStatus,
    pub origin: StackOrigin,
    /// 帧序列，**顺序明确**（§18.4-1）：索引 0 = 栈底（root），末位 = 采样时刻栈顶。
    pub frames: Vec<Frame>,
    /// 该栈归属的 recording（跨 recording 相加的检查点）。
    pub recording_id: String,
}

impl Stack {
    /// 计数是否自洽（domain 的 `Stack::counts_are_consistent` 等价）。
    pub fn counts_are_consistent(&self) -> bool {
        // 允许「保留帧数 < 声明帧数」，但只在截断/失败态下允许；
        // 完整态下两者必须相等，否则就是静默丢帧。
        self.frames.len() as u32 == self.frame_count
            || (matches!(
                self.stack_status,
                StackStatus::Truncated | StackStatus::Partial | StackStatus::UnwindFailed
            ) && (self.frames.len() as u32) < self.frame_count)
    }

    /// 非完整栈是否记录了原因（§16.2.2）。
    pub fn reason_is_recorded(&self) -> bool {
        !self.stack_status.requires_reason() || self.truncation_reason.is_some()
    }

    /// 栈来源是否已标注（§8.5-1：不同来源不得混为「同一种观测」）。
    pub const fn origin_is_marked(&self) -> bool {
        !matches!(self.origin, StackOrigin::Unknown)
    }

    /// 栈顶帧（采样时刻正在执行的那一帧）。
    pub fn leaf(&self) -> Option<&Frame> {
        self.frames.last()
    }
}

// ---------------------------------------------------------------------------
// Thread / Sample（§8.3 第 3、7 项）
// ---------------------------------------------------------------------------

/// 线程归属方式。取值镜像 `domain::profile::ThreadAttribution`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ThreadAttribution {
    /// 采集器直接给出线程身份
    Direct,
    /// 经映射推断（collapsed 的 `-t` 前缀即此类）
    Mapped,
    /// 无法归属
    Unattributed,
    /// 未记录
    Unknown,
}

impl ThreadAttribution {
    /// 是否具备线程级结论资格（§16.2.5）。
    pub const fn qualifies_for_thread_conclusion(self) -> bool {
        matches!(self, ThreadAttribution::Direct)
    }
}

/// 线程引用。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ThreadRef {
    pub id: Option<i64>,
    pub java_name: Option<String>,
    pub os_name: Option<String>,
    /// 虚拟线程标记（JFR `sampledThread.virtual`）；文本来源为 None。
    pub virtual_flag: Option<bool>,
    pub attribution: ThreadAttribution,
}

impl ThreadRef {
    /// 无线程信息（collapsed 默认形态）。
    pub fn unattributed() -> Self {
        Self {
            id: None,
            java_name: None,
            os_name: None,
            virtual_flag: None,
            attribution: ThreadAttribution::Unattributed,
        }
    }
}

/// 一条样本。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Sample {
    pub sample_id: String,
    pub recording_id: String,
    pub thread: ThreadRef,
    pub stack: Stack,
    pub weight: SampleWeight,
    /// 采样时刻（epoch 纳秒）。`None` = 来源不含时间戳，**不得填 0**。
    pub timestamp_ns: Option<i64>,
    /// 采集器给出的原始事件/类型名（不解释，只记录——§8.4「不能只根据字段名判断」）。
    pub raw_type: String,
    /// 线程状态原文（JFR `state`）。它是语义判定的**证据**之一，不是结论。
    pub raw_state: Option<String>,
}

// ---------------------------------------------------------------------------
// Recording / Session（§8.3 第 1、2 项）
// ---------------------------------------------------------------------------

/// 数据来源种类（§8.2 三臂）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum SourceKind {
    /// async-profiler 真实二进制产物（本机无二进制 → NOT_RUN）
    AsyncProfilerBinary,
    /// async-profiler collapsed 文本
    CollapsedText,
    /// JFR `jdk.ExecutionSample`
    JfrExecutionSample,
    /// 手工构造变体（inline / native / 截断 / 畸形）
    HandCrafted,
}

/// 语义判定的置信来源（§8.4 反「按字段名判定」的类型化表达）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum SemanticBasis {
    /// 有采集器声明或事件类型定义级证据
    Declared,
    /// 由多项观测证据联合推得（附理由）
    Inferred,
    /// 证据不足
    Undetermined,
}

/// 一次录制。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Recording {
    pub id: String,
    pub source: SourceKind,
    pub profile_type: ProfileType,
    pub profile_type_basis: SemanticBasis,
    /// 判定依据（每条都是「证据文本」，不是「字段名」）。
    pub profile_type_evidence: Vec<String>,
    pub interval: SamplingInterval,
    /// 采集器自报的事件类型名（原样保留，不参与语义判定）。
    pub raw_event_type: Option<String>,
    pub sample_count: u64,
}

/// 丢样与采样偏差记录（§8.5-6；字段镜像 `domain::profile::SamplingLoss` 五项）。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SamplingLoss {
    /// 1/5 丢样数量（采集器未报告时为 None——不能默认所有采集器都能准确报告）
    pub lost_count: Option<u64>,
    /// 2/5 丢样比例（原始表达，本层不判断多少算严重）
    pub lost_ratio: Option<f64>,
    /// 3/5 丢样原因（原文）
    pub reason: Option<String>,
    /// 4/5 是否可估算
    pub estimable: Option<bool>,
    /// 5/5 估算方式
    pub estimation_method: Option<String>,
    /// 观测到的偏差（非「丢失」但会影响结论的量）：截断栈数、无法走栈帧数、
    /// 丢弃行数。这些是 PoC 从数据里**算出来**的，与采集器自报值并列。
    pub truncated_stacks: u64,
    pub unwalkable_frames: u64,
    pub dropped_lines: u64,
}

impl SamplingLoss {
    /// 采集器什么都没报——合法，但必须显式，不能省略整条记录。
    pub const fn unknown() -> Self {
        Self {
            lost_count: None,
            lost_ratio: None,
            reason: None,
            estimable: None,
            estimation_method: None,
            truncated_stacks: 0,
            unwalkable_frames: 0,
            dropped_lines: 0,
        }
    }

    /// 是否至少留下了一条偏差证据（§8.5-6 的最低要求：能被记录，不等于能被量化）。
    pub fn has_any_evidence(&self) -> bool {
        self.lost_count.is_some()
            || self.lost_ratio.is_some()
            || self.reason.is_some()
            || self.truncated_stacks > 0
            || self.unwalkable_frames > 0
            || self.dropped_lines > 0
    }
}

/// 质量摘要（PoC 版，字段是 domain `QualitySummary` 的子集）。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct QualitySummary {
    pub total_samples: u64,
    pub unattributed_samples: u64,
    pub non_admissible_identity_frames: u64,
    pub inferred_frames: u64,
    pub invalid_weights: u64,
    pub loss: SamplingLoss,
}

impl QualitySummary {
    pub fn from_samples(samples: &[Sample], loss: SamplingLoss) -> Self {
        let mut non_admissible = 0u64;
        let mut inferred = 0u64;
        let mut unattributed = 0u64;
        let mut invalid_weights = 0u64;
        for s in samples {
            if !s.thread.attribution.qualifies_for_thread_conclusion() {
                unattributed += 1;
            }
            if !s.weight.is_valid() {
                invalid_weights += 1;
            }
            for f in &s.stack.frames {
                if !f.identity_is_admissible() {
                    non_admissible += 1;
                }
                if !f.is_direct_observation() {
                    inferred += 1;
                }
            }
            // 截断栈与不可走栈帧由**来源侧的 `SamplingLoss` 一次性给出**，此处不
            // 重复累加：两边都数会把 99 个未知帧报成 198 个（首轮实测即如此）。
        }
        Self {
            total_samples: samples.len() as u64,
            unattributed_samples: unattributed,
            non_admissible_identity_frames: non_admissible,
            inferred_frames: inferred,
            invalid_weights,
            loss,
        }
    }
}

// ---------------------------------------------------------------------------
// ProfileSession + 聚合守卫
// ---------------------------------------------------------------------------

/// 一个 Profile 会话（一次分析所装载的全部 recording）。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProfileSession {
    pub id: String,
    pub recordings: Vec<Recording>,
    pub samples: Vec<Sample>,
    pub quality: QualitySummary,
    /// 解析期发现的降级项（畸形行等）。非空即说明结果是 Partial Result。
    pub defects: Vec<String>,
}

/// 两个会话能否相加的结论（§18.3-5 + §8.5-4 的类型化表达）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SumVerdict {
    /// 可加
    Allowed,
    /// 不可加，附全部理由（不是第一个命中的理由，便于报告一次讲清）
    Rejected(Vec<String>),
}

impl SumVerdict {
    pub fn is_allowed(&self) -> bool {
        matches!(self, SumVerdict::Allowed)
    }
}

impl ProfileSession {
    /// 会话的 Profile 类型：全部 recording 同型才返回该型，否则 `Unknown`。
    pub fn profile_type(&self) -> ProfileType {
        let mut it = self.recordings.iter().map(|r| r.profile_type);
        let Some(first) = it.next() else {
            return ProfileType::Unknown;
        };
        if it.all(|t| t == first) {
            first
        } else {
            ProfileType::Unknown
        }
    }

    /// **跨会话相加的唯一入口**（镜像 `domain::profile::AggregationContext::may_sum_with`）。
    ///
    /// 用函数而不是「调用方自己记得判」是为了让 POC-05 §8.5-4 有唯一断言点：
    /// 任何一条理由不满足就整体拒绝，且理由要全量给出。
    pub fn may_sum_with(&self, other: &ProfileSession) -> SumVerdict {
        let mut reasons = Vec::new();
        let (a, b) = (self.profile_type(), other.profile_type());
        if a != b {
            reasons.push(format!("profile_type 不同：{a:?} vs {b:?}"));
        }
        if a == ProfileType::Unknown || b == ProfileType::Unknown {
            reasons.push("存在未分类 Profile（Unknown 不参与任何相加）".to_string());
        }
        // 权重单位/语义必须逐项对齐：只要两侧各自内部一致，比较代表值即可
        for (name, sess) in [("a", self), ("b", other)] {
            if sess
                .recordings
                .iter()
                .any(|r| r.interval.period_ns.is_some())
                && distinct_periods(sess).len() > 1
            {
                reasons.push(format!("{name} 内部采样周期不一致，不得作为可加单位"));
            }
        }
        if let (Some(x), Some(y)) = (representative_weight(self), representative_weight(other)) {
            if x != y {
                reasons.push(format!("权重语义不同：{x} vs {y}"));
            }
        }
        if self
            .recordings
            .iter()
            .any(|ra| other.recordings.iter().any(|rb| ra.id == rb.id))
        {
            reasons.push("recording id 重叠（同一录制的两个副本，相加会重复计权）".to_string());
        }
        if reasons.is_empty() {
            SumVerdict::Allowed
        } else {
            SumVerdict::Rejected(reasons)
        }
    }
}

/// 会话内出现过的采样周期集合（去重，None 不计）。
fn distinct_periods(sess: &ProfileSession) -> Vec<u64> {
    let mut v: Vec<u64> = sess
        .recordings
        .iter()
        .filter_map(|r| r.interval.period_ns)
        .collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// 会话的代表权重标注（`unit/semantics`）。多值时返回 `mixed` 以便判不可加。
fn representative_weight(sess: &ProfileSession) -> Option<String> {
    let mut it = sess
        .samples
        .iter()
        .map(|s| format!("{:?}/{:?}", s.weight.unit, s.weight.semantics));
    let first = it.next()?;
    if it.all(|x| x == first) {
        Some(first)
    } else {
        Some("mixed".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(unit: WeightUnit, semantics: WeightSemantics, value: f64) -> SampleWeight {
        SampleWeight::raw(value, unit, semantics, "1")
    }

    #[test]
    fn summable_requires_unit_and_semantics_to_match() {
        let count = w(WeightUnit::Count, WeightSemantics::SampleCount, 1.0);
        let ms_count = w(WeightUnit::Millisecond, WeightSemantics::SampleCount, 1.0);
        let ms_wall = w(
            WeightUnit::Millisecond,
            WeightSemantics::WallTimeEstimate,
            1.0,
        );
        assert!(count.summable_with(&w(WeightUnit::Count, WeightSemantics::SampleCount, 7.0)));
        // 同为 ms 但语义不同 → 拒（这是 §8.5-2 最隐蔽的失守点）
        assert!(!ms_count.summable_with(&ms_wall));
        // 同为 SampleCount 但单位不同 → 拒
        assert!(!count.summable_with(&ms_count));
    }

    #[test]
    fn unknown_unit_or_semantics_is_invalid_not_silently_zero() {
        let bad = w(WeightUnit::Unknown, WeightSemantics::SampleCount, 3.0);
        assert!(!bad.is_valid());
        let worse = w(WeightUnit::Count, WeightSemantics::Unknown, 3.0);
        assert!(!worse.is_valid());
        // 单位与语义不配（Byte + WallTimeEstimate）也必须不合格
        assert!(!w(WeightUnit::Byte, WeightSemantics::WallTimeEstimate, 3.0).is_valid());
    }

    #[test]
    fn every_profile_type_carries_a_caveat() {
        for t in ProfileType::ALL {
            assert!(!t.caveat().is_empty(), "{t:?} 缺口径文案");
        }
        assert!(ProfileType::CpuSampling.caveat().contains("样本数"));
        assert!(!ProfileType::WallClockSampling.observes_cpu());
    }

    #[test]
    fn method_frame_without_descriptor_is_not_admissible() {
        let f = Frame {
            frame_index: 0,
            frame_type: FrameType::MethodFrame,
            frame_origin: FrameOrigin::Jvm,
            inline_status: FrameProvenance::ObservedMachineFrame,
            symbolization_status: SymbolizationStatus::Resolved,
            symbol_name: Some("java.util.Map#get".into()),
            method_reference: None, // 只有类名+方法名，没有 descriptor
            instruction_pointer: None,
            evidence: String::new(),
        };
        // §18.1-5：重载会被「类名+方法名」误并，故不合格
        assert!(!f.identity_is_admissible());
    }

    #[test]
    fn unknown_frame_never_admits_identity() {
        let mut f = Frame {
            frame_index: 0,
            frame_type: FrameType::UnknownFrame,
            frame_origin: FrameOrigin::Unknown,
            inline_status: FrameProvenance::Unknown,
            symbolization_status: SymbolizationStatus::Unknown,
            symbol_name: Some("whatever".into()),
            method_reference: Some("X#m()V".into()),
            instruction_pointer: None,
            evidence: String::new(),
        };
        assert!(!f.identity_is_admissible());
        f.frame_type = FrameType::MethodFrame;
        assert!(f.identity_is_admissible());
    }

    #[test]
    fn stack_counts_reject_silent_frame_loss() {
        let mut s = Stack {
            stack_id: "s".into(),
            frame_count: 3,
            stack_depth: Some(3),
            stack_status: StackStatus::Complete,
            truncation_reason: None,
            symbolization_status: SymbolizationStatus::Resolved,
            origin: StackOrigin::ReconstructedFromText,
            frames: Vec::new(),
            recording_id: "r".into(),
        };
        // 声明 3 帧只解出 2 帧，且状态还是 Complete → 静默丢帧，必须判不自洽
        s.frames.push(Frame {
            frame_index: 0,
            frame_type: FrameType::MethodFrame,
            frame_origin: FrameOrigin::Jvm,
            inline_status: FrameProvenance::ObservedMachineFrame,
            symbolization_status: SymbolizationStatus::Resolved,
            symbol_name: None,
            method_reference: Some("A#m()V".into()),
            instruction_pointer: None,
            evidence: String::new(),
        });
        s.frames.push(s.frames[0].clone());
        assert!(!s.counts_are_consistent());
        s.stack_status = StackStatus::Truncated;
        assert!(s.counts_are_consistent());
        // 截断但没写原因 → reason_is_recorded 为假
        assert!(!s.reason_is_recorded());
        s.truncation_reason = Some("depth limit".into());
        assert!(s.reason_is_recorded());
    }

    #[test]
    fn inferred_frames_are_not_direct_observations() {
        let mut f = Frame {
            frame_index: 0,
            frame_type: FrameType::MethodFrame,
            frame_origin: FrameOrigin::Jvm,
            inline_status: FrameProvenance::InferredFrame,
            symbolization_status: SymbolizationStatus::Resolved,
            symbol_name: None,
            method_reference: Some("A#m()V".into()),
            instruction_pointer: None,
            evidence: String::new(),
        };
        assert!(!f.is_direct_observation());
        f.inline_status = FrameProvenance::RecoveredInlineFrame;
        assert!(!f.is_direct_observation());
        f.inline_status = FrameProvenance::ObservedMachineFrame;
        assert!(f.is_direct_observation());
    }

    #[test]
    fn cross_profile_type_sum_is_rejected_with_all_reasons() {
        let cpu = session(
            ProfileType::CpuSampling,
            WeightUnit::Count,
            WeightSemantics::SampleCount,
            "cpu",
        );
        let wall = session(
            ProfileType::WallClockSampling,
            WeightUnit::Millisecond,
            WeightSemantics::SampleCount,
            "wall",
        );
        let v = cpu.may_sum_with(&wall);
        assert!(!v.is_allowed());
        let SumVerdict::Rejected(reasons) = v else {
            unreachable!()
        };
        assert!(
            reasons.iter().any(|r| r.contains("profile_type")),
            "{reasons:?}"
        );
        // 同型、同语义、同周期 → 放行
        let cpu2 = session(
            ProfileType::CpuSampling,
            WeightUnit::Count,
            WeightSemantics::SampleCount,
            "cpu2",
        );
        assert!(cpu.may_sum_with(&cpu2).is_allowed());
    }

    #[test]
    fn interval_never_fakes_zero_period_when_absent() {
        let i = SamplingInterval::absent();
        assert_eq!(i.period_ns, None);
        assert!(!i.declared_differs_from_actual());
        let both = SamplingInterval {
            kind: IntervalKind::Configured,
            period_ns: Some(10_000_000),
            evidence: Some("jdk.ActiveSetting".into()),
            observed_median_ns: Some(9_900_000),
            observed_pairs: 12,
        };
        assert!(both.declared_differs_from_actual());
    }

    fn session(t: ProfileType, unit: WeightUnit, sem: WeightSemantics, id: &str) -> ProfileSession {
        let mut s = ProfileSession {
            id: id.into(),
            recordings: vec![Recording {
                id: id.into(),
                source: SourceKind::HandCrafted,
                profile_type: t,
                profile_type_basis: SemanticBasis::Declared,
                profile_type_evidence: vec!["test".into()],
                interval: SamplingInterval::absent(),
                raw_event_type: None,
                sample_count: 1,
            }],
            samples: Vec::new(),
            quality: QualitySummary::from_samples(&[], SamplingLoss::unknown()),
            defects: Vec::new(),
        };
        let mut sample = Sample {
            sample_id: format!("{id}-0"),
            recording_id: id.into(),
            thread: ThreadRef::unattributed(),
            stack: Stack {
                stack_id: format!("{id}-st"),
                frame_count: 1,
                stack_depth: Some(1),
                stack_status: StackStatus::Complete,
                truncation_reason: None,
                symbolization_status: SymbolizationStatus::Resolved,
                origin: StackOrigin::ReconstructedFromText,
                frames: Vec::new(),
                recording_id: id.into(),
            },
            weight: SampleWeight::raw(1.0, unit, sem, "1"),
            timestamp_ns: None,
            raw_type: "test".into(),
            raw_state: None,
        };
        sample.thread.attribution = ThreadAttribution::Direct;
        s.samples.push(sample);
        s
    }
}
