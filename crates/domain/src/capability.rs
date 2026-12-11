//! 诊断能力档案（JPA-02-002 §9/§13.4、ADR-003 D3/D6）。
//!
//! ADR-003 的裁定是：**布尔值无法表达「平台没有这个概念 / 目标禁用 / 无权限 / 探针失败 /
//! 本轮没测」这五种完全不同的处境**，因此每一项能力都必须是
//! `状态 + 原因 + 手段 + 证据` 的四元组，缺一个就不算合格的能力记录。
//!
//! ## 为什么 `CapabilityState` 是别名而不是新枚举
//!
//! ADR-003 D3 写的是「7 态 `CapabilityState`{VERIFIED, OBSERVED, INFERRED, USER_PROVIDED,
//! UNKNOWN, UNAVAILABLE, CONFLICTED}」，与 kernel [`QualityState`] 的七值**逐项相同**，
//! 且其 `confidence_cap()` 约束正是能力结论需要的约束。按 JPA-02-012 §24.10 第 1 条
//! 「避免同语义两套类型」，此处取类型别名，使能力状态与数据质量状态天然可比
//! （`tests/enum_cardinality.rs` 断言二者取值集合一致，防止将来单侧漂移）。

use serde::{Deserialize, Serialize};

use crate::kernel::{QualityState, Timestamp};

/// 能力状态（7 态，ADR-003 D3）。
///
/// ADR-003 的「7 态」与 kernel [`QualityState`] 的语义一一对应，因此不另造方法名：
/// 「足以直接支撑结论」= [`QualityState::is_direct_evidence`]（VERIFIED / OBSERVED），
/// 「可对外引用」= [`QualityState::supports_conclusion`]（另含 INFERRED，上限 0.75），
/// 「必须人工确认」= [`QualityState::requires_confirmation`]（USER_PROVIDED / CONFLICTED）。
///
/// 不复写同义方法的原因是 JPA-02-012 §24.10 第 1 条禁止同语义两套接口——
/// 否则「能力可用」与「证据充分」会在两处各自演化而悄悄分叉。
pub type CapabilityState = QualityState;

/// 不可得/未知的原因分类（ADR-003 D6 六类）。
///
/// 分类本身是**事实陈述**而非推断：写 `PermissionDenied` 必须真的拿到过 `EACCES`，
/// 写 `NotSupportedOnPlatform` 必须是该平台结构性不存在；本轮没覆盖只能写 `OutOfScope`。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum UnavailableReason {
    /// 当前平台不存在该数据源（如 macOS 无 `/proc`）
    NotSupportedOnPlatform,
    /// 权限不足（实测 `EACCES`、目标进程属主不同）
    PermissionDenied,
    /// 目标主动禁用（`-XX:+DisableAttachMechanism`）
    DisabledByTarget,
    /// 依赖的外部服务未运行（容器 daemon 缺席）
    ServiceNotRunning,
    /// 探针已执行但失败或超时
    ProbeFailed,
    /// 该维度未在本轮实验/版本范围内覆盖
    OutOfScope,
    /// 无原因（状态为可用时为空，§24.10 第 6 条：不用零值冒充合法枚举项）
    #[default]
    #[serde(other)]
    NotApplicable,
}

impl UnavailableReason {
    /// 排除 `NotApplicable` 后的六类真实原因（ADR-003 D6 计数口径）。
    pub const REASONS: [UnavailableReason; 6] = [
        UnavailableReason::NotSupportedOnPlatform,
        UnavailableReason::PermissionDenied,
        UnavailableReason::DisabledByTarget,
        UnavailableReason::ServiceNotRunning,
        UnavailableReason::ProbeFailed,
        UnavailableReason::OutOfScope,
    ];

    /// 该原因是否属于「环境结构性不可得」——重试无意义，应提示改环境或换手段。
    pub const fn is_structural(self) -> bool {
        matches!(
            self,
            UnavailableReason::NotSupportedOnPlatform | UnavailableReason::DisabledByTarget
        )
    }

    /// 该原因是否值得重试或提权（与结构性不可得互斥）。
    pub const fn is_retryable(self) -> bool {
        matches!(
            self,
            UnavailableReason::PermissionDenied
                | UnavailableReason::ServiceNotRunning
                | UnavailableReason::ProbeFailed
        )
    }

    /// 含 `NotApplicable` 在内的**全七值**，按 [`SupportGrade::GRADE_TABLE`] 的列序。
    ///
    /// 与 [`Self::REASONS`] 的区别是后者排除 `NotApplicable`（ADR-003 D6 的「六类
    /// 真实原因」计数口径）。本表是**投影的定义域**，必须含默认值，否则 49 格
    /// 会缺 7 格，ADR-008 **I3** 要求的全域覆盖就不成立。
    pub const ALL: [UnavailableReason; 7] = [
        UnavailableReason::NotSupportedOnPlatform,
        UnavailableReason::PermissionDenied,
        UnavailableReason::DisabledByTarget,
        UnavailableReason::ServiceNotRunning,
        UnavailableReason::ProbeFailed,
        UnavailableReason::OutOfScope,
        UnavailableReason::NotApplicable,
    ];
}

// ───────────────────── ADR-008 §5：支持度投影（计划 §0.2 冲突 3 的落码面）─────────────────────

/// 支持度分级（ADR-008 §5.1，5 值）。
///
/// **它是 `(state, reason)` 的纯函数投影，不是第二套状态事实**（ADR-008 **I1**）：
/// 本类型没有任何构造函数接受外部传入的 `SupportGrade`，也没有
/// `set_support_grade` 类 API；`CapabilityEntry` 的字段里没有它。因此不可能出现
/// 「state=VERIFIED 但 support=UNKNOWN」这种两处各自漂移的自相矛盾行——
/// 这正是 ADR-008 §3 拒绝方案 A 的理由。
///
/// 为什么不直接把 §16.4 的七态建成枚举：§16.4 的 `UNAVAILABLE` 与本模块
/// [`CapabilityState`]（= `kernel::QualityState`）的 `UNAVAILABLE` **同名不同义**
/// （前者=环境暂不可用，后者=证据类别），硬印等于偷换语义（ADR-008 §3 方案 B）。
/// 七态标签由 [`CapabilityReportLabel`] 承载，并在 `(grade, state, reason)` 上二次展开。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SupportGrade {
    /// 有直接证据表明该 JVM/环境提供该能力（「可以采」）
    Supported,
    /// 有结论但非直接证据（推断、或用户断言未验证）
    PartiallySupported,
    /// 有证据表明该维度**结构性不提供**
    Unsupported,
    /// 探测执行过但没拿到可用证据，**不等于不支持**
    NotDetected,
    /// 证据本身不可判（未探测、多源冲突、无原因），不得据此下任何结论
    #[default]
    #[serde(other)]
    Unknown,
}

impl SupportGrade {
    /// ADR-008 §5.1 全 5 值。
    pub const ALL: [SupportGrade; 5] = [
        SupportGrade::Supported,
        SupportGrade::PartiallySupported,
        SupportGrade::Unsupported,
        SupportGrade::NotDetected,
        SupportGrade::Unknown,
    ];

    /// §16.4 的五档支持度词（**含** `UNKNOWN`——它是 §16.4 自己列出的取值，
    /// 同时兼任 `#[serde(other)]` 的读侧兜底）。
    ///
    /// 因此本枚用 `check_listed` 而不是 `locked!`：后者的前提是「ALL 比规范恰多
    /// 一个兜底」，而这里规范与全集等长（ADR-008 §5.1）。
    pub const SPEC_TAGS: [&'static str; 5] = [
        "SUPPORTED",
        "PARTIALLY_SUPPORTED",
        "UNSUPPORTED",
        "NOT_DETECTED",
        "UNKNOWN",
    ];

    /// 规范标签（§16.4 用词）。
    pub const fn label(self) -> &'static str {
        match self {
            SupportGrade::Supported => "SUPPORTED",
            SupportGrade::PartiallySupported => "PARTIALLY_SUPPORTED",
            SupportGrade::Unsupported => "UNSUPPORTED",
            SupportGrade::NotDetected => "NOT_DETECTED",
            SupportGrade::Unknown => "UNKNOWN",
        }
    }

    /// 把 `Option<UnavailableReason>` 归一到七值之一。
    ///
    /// `None` 与 `Some(NotApplicable)` **必须投影相同**——这是 `ProbeValue::new`
    /// 置 `reason: None` 而 `ProbeValue::absent` 置 `Some(r)` 两套写法能共用一张表
    /// 的前提。不归一的话定义域就是 8 而非 7，49 格变 56 格。
    const fn normalize(reason: Option<UnavailableReason>) -> UnavailableReason {
        match reason {
            None => UnavailableReason::NotApplicable,
            Some(value) => value,
        }
    }

    fn state_index(state: CapabilityState) -> usize {
        CapabilityState::ALL
            .iter()
            .position(|candidate| *candidate == state)
            .unwrap_or(CapabilityState::ALL.len() - 1)
    }

    fn reason_index(reason: UnavailableReason) -> usize {
        UnavailableReason::ALL
            .iter()
            .position(|candidate| *candidate == reason)
            .unwrap_or(UnavailableReason::ALL.len() - 1)
    }

    /// ADR-008 §5.2 投影表 1 的表驱动转录。
    ///
    /// 行序 = [`CapabilityState::ALL`]（Unknown, Unavailable, Conflicted, UserProvided,
    /// Inferred, Observed, Verified）；列序 = [`UnavailableReason::ALL`]。
    ///
    /// ADR-008 §5.2 字面只给了 13 行，覆盖 7×7 = 49 格里的 25 格；余下 24 格是
    /// 「直接证据/推导证据 与 真实失败原因共现」这一类**矛盾构造**（例如
    /// `VERIFIED + PermissionDenied`：既有硬结论又有不可得原因）。本表按该表
    /// 最后一行自己给出的判定原则「出现即视为构造缺陷，保守落 UNKNOWN」把它们
    /// 全部落 `UNKNOWN`。这一外推已登记为偏差 **D-120**，不是对 ADR 的静默扩写。
    pub const GRADE_TABLE: [[SupportGrade; 7]; 7] = [
        // UNKNOWN：ADR §5.2「任意 reason → UNKNOWN」
        [SupportGrade::Unknown; 7],
        // UNAVAILABLE：§5.2 逐条点名（列序：NotSupported / Permission / Disabled /
        // ServiceNotRunning / ProbeFailed / OutOfScope / NotApplicable）
        [
            SupportGrade::Unsupported,
            SupportGrade::NotDetected,
            SupportGrade::NotDetected,
            SupportGrade::NotDetected,
            SupportGrade::NotDetected,
            SupportGrade::Unknown,
            SupportGrade::Unknown,
        ],
        // CONFLICTED：§5.2「任意 reason → UNKNOWN」
        [SupportGrade::Unknown; 7],
        // USER_PROVIDED：§5.2 只定义了 None → PARTIALLY_SUPPORTED
        [
            SupportGrade::Unknown,
            SupportGrade::Unknown,
            SupportGrade::Unknown,
            SupportGrade::Unknown,
            SupportGrade::Unknown,
            SupportGrade::Unknown,
            SupportGrade::PartiallySupported,
        ],
        // INFERRED：同上
        [
            SupportGrade::Unknown,
            SupportGrade::Unknown,
            SupportGrade::Unknown,
            SupportGrade::Unknown,
            SupportGrade::Unknown,
            SupportGrade::Unknown,
            SupportGrade::PartiallySupported,
        ],
        // OBSERVED：§5.2 None → SUPPORTED
        [
            SupportGrade::Unknown,
            SupportGrade::Unknown,
            SupportGrade::Unknown,
            SupportGrade::Unknown,
            SupportGrade::Unknown,
            SupportGrade::Unknown,
            SupportGrade::Supported,
        ],
        // VERIFIED：同上
        [
            SupportGrade::Unknown,
            SupportGrade::Unknown,
            SupportGrade::Unknown,
            SupportGrade::Unknown,
            SupportGrade::Unknown,
            SupportGrade::Unknown,
            SupportGrade::Supported,
        ],
    ];

    /// 表 1：`(state, reason) → SupportGrade`。
    ///
    /// **全域覆盖且无兜底分支**（ADR-008 **I3**，`JPA-07-009 §3.4` 第 3 条禁止
    /// `unreachable!()` / `_ => {}`）：两张索引表都是全填的，任何合法输入都能取到
    /// 一个显式定义的值。
    #[must_use]
    pub fn project(state: CapabilityState, reason: Option<UnavailableReason>) -> Self {
        Self::GRADE_TABLE[Self::state_index(state)][Self::reason_index(Self::normalize(reason))]
    }

    /// 表 2 的谓词面：本分级是否等于「可以采」。
    ///
    /// 只包含 `Supported`，**不含** `PartiallySupported`：ADR-008 §5.1 给后者的
    /// 可读结论是「可用但结论强度不足」，把它并进「可以采」会让推断类结论
    /// 在调用方那里获得与直接证据同等的待遇。
    #[must_use]
    pub const fn is_collectable(self) -> bool {
        matches!(self, SupportGrade::Supported)
    }
}

/// §16.4 的七态标签（JPA-09-004 §16.4 POC-13 每能力项的输出词表）。
///
/// 它是 [`SupportGrade`] 的**再一次投影**而不是并列枚举：ADR-008 §3 方案 C。
/// 七个标签全部可达且没有第八个（**I2** 断言像集基数 = 7）。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CapabilityReportLabel {
    /// 支持
    Supported,
    /// 部分支持
    PartiallySupported,
    /// 不支持（结构性不存在）
    Unsupported,
    /// 环境暂不可得（§16.4 语义，**不等于** `QualityState::Unavailable`）
    Unavailable,
    /// 权限不足（仅当**实测**拿到 EACCES / 属主不同时可达，ADR-008 **I5**）
    PermissionDenied,
    /// 本轮未探测到（换环境/换手段可能拿到）
    NotDetected,
    /// 不可判
    #[default]
    #[serde(other)]
    Unknown,
}

impl CapabilityReportLabel {
    /// §16.4 全 7 值。
    pub const ALL: [CapabilityReportLabel; 7] = [
        CapabilityReportLabel::Supported,
        CapabilityReportLabel::PartiallySupported,
        CapabilityReportLabel::Unsupported,
        CapabilityReportLabel::Unavailable,
        CapabilityReportLabel::PermissionDenied,
        CapabilityReportLabel::NotDetected,
        CapabilityReportLabel::Unknown,
    ];

    /// §16.4 的七态标签全集（含 `UNKNOWN`，与 [`Self::ALL`] 等长）。
    ///
    /// 这七行是 POC-13 报告的表头词表（`JPA-09-004 §16.4` 逐字），因此词表不得
    /// 出现第八个标签（ADR-008 **I2**），也不得少任何一个。
    pub const SPEC_TAGS: [&'static str; 7] = [
        "SUPPORTED",
        "PARTIALLY_SUPPORTED",
        "UNSUPPORTED",
        "UNAVAILABLE",
        "PERMISSION_DENIED",
        "NOT_DETECTED",
        "UNKNOWN",
    ];

    /// 表 2：`(SupportGrade, state, reason) → §16.4 标签`。
    ///
    /// `state` 在本表里不参与分支（§5.3 的条件全落在 grade 与 reason 上），
    /// 但**仍要求传入**：这不是冗余参数，而是让「PoC 报告逐行附 state 列」
    /// （§7 负面表第一条的缓解措施）在调用形式上无法被绕过。
    #[must_use]
    #[allow(clippy::needless_pass_by_value)]
    pub fn resolve(
        state: CapabilityState,
        reason: Option<UnavailableReason>,
    ) -> CapabilityReportLabel {
        let grade = SupportGrade::project(state, reason);
        let normalized = SupportGrade::normalize(reason);
        match grade {
            SupportGrade::Supported => CapabilityReportLabel::Supported,
            SupportGrade::PartiallySupported => CapabilityReportLabel::PartiallySupported,
            SupportGrade::Unsupported => CapabilityReportLabel::Unsupported,
            SupportGrade::NotDetected => match normalized {
                // §5.3 第 4 行：真拿到 EACCES 才允许走到这里（I5 在执行侧把关）。
                UnavailableReason::PermissionDenied => CapabilityReportLabel::PermissionDenied,
                // §5.3 第 5 行：目标主动禁用 / 依赖服务未运行。
                UnavailableReason::DisabledByTarget | UnavailableReason::ServiceNotRunning => {
                    CapabilityReportLabel::Unavailable
                }
                // §5.3 第 6 行：探针执行但失败 ⇒ UNKNOWN（不得读成「不可用」）。
                _ => CapabilityReportLabel::Unknown,
            },
            SupportGrade::Unknown => match normalized {
                // §5.3 第 7 行：含 `unprobed()` 的 `(Unknown, OutOfScope)`。
                UnavailableReason::OutOfScope => CapabilityReportLabel::NotDetected,
                // §5.3 第 8 行：其余一律 UNKNOWN。
                _ => CapabilityReportLabel::Unknown,
            },
        }
    }

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            CapabilityReportLabel::Supported => "SUPPORTED",
            CapabilityReportLabel::PartiallySupported => "PARTIALLY_SUPPORTED",
            CapabilityReportLabel::Unsupported => "UNSUPPORTED",
            CapabilityReportLabel::Unavailable => "UNAVAILABLE",
            CapabilityReportLabel::PermissionDenied => "PERMISSION_DENIED",
            CapabilityReportLabel::NotDetected => "NOT_DETECTED",
            CapabilityReportLabel::Unknown => "UNKNOWN",
        }
    }
}

/// 一个带出处的探测值（ADR-003 C3 方案）。
///
/// 不变量由 [`ProbeValue::new`] / [`ProbeValue::absent`] 保证，而不是靠调用方自觉：
/// - 有值 ⇒ 状态不得是 `UNKNOWN`/`UNAVAILABLE`（无结论却带值等于伪造证据）；
/// - 无值 ⇒ 状态必须是 `UNKNOWN`/`UNAVAILABLE`/`CONFLICTED` 之一，且必须给出原因。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeValue<T> {
    /// 探测到的值；不可得时为 `None`（不是零值、不是空串）
    pub value: Option<T>,
    /// 结论强度
    pub state: CapabilityState,
    /// 探针手段：真实执行的命令 / 系统调用 / 文件路径
    pub method: String,
    /// 原始证据摘要（截断保留），供报告回溯
    pub evidence: String,
    /// `value` 为 `None` 时的原因
    pub reason: Option<UnavailableReason>,
}

impl<T> ProbeValue<T> {
    /// 记录一次成功探测。
    pub fn new(
        value: T,
        state: CapabilityState,
        method: impl Into<String>,
        evidence: impl Into<String>,
    ) -> Self {
        debug_assert!(
            !matches!(
                state,
                CapabilityState::Unknown | CapabilityState::Unavailable
            ),
            "有值时状态不得为 UNKNOWN/UNAVAILABLE"
        );
        Self {
            value: Some(value),
            state,
            method: method.into(),
            evidence: evidence.into(),
            reason: None,
        }
    }

    /// 记录一次不可得：必须显式给出状态与原因，禁止留空假装成功。
    pub fn absent(
        state: CapabilityState,
        reason: UnavailableReason,
        method: impl Into<String>,
        evidence: impl Into<String>,
    ) -> Self {
        Self {
            value: None,
            state,
            method: method.into(),
            evidence: evidence.into(),
            reason: Some(reason),
        }
    }

    /// 未探测：与「探测后不可得」严格区分（ADR-003 D3 最后一条）。
    pub fn unprobed(method: impl Into<String>) -> Self {
        Self::absent(
            CapabilityState::Unknown,
            UnavailableReason::OutOfScope,
            method,
            "探针未执行",
        )
    }

    /// 是否已取得可用结论。
    pub fn is_available(&self) -> bool {
        self.value.is_some() && self.state.is_direct_evidence()
    }

    /// 三态可用性：`None` 表示尚无结论（未探测/冲突），不得当成「不支持」。
    pub fn availability(&self) -> Option<bool> {
        match self.state {
            CapabilityState::Verified | CapabilityState::Observed => Some(self.value.is_some()),
            CapabilityState::Unavailable => Some(false),
            _ => None,
        }
    }
}

/// 能力项（POC-02 的 9 项 + JPA-02-002 §13.4 要求可描述的运行时能力）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CapabilityKind {
    /// Attach API 可用（能否连上目标 JVM）
    Attach,
    /// `jcmd` 诊断命令集可用
    JcmdDiagnosticCommand,
    /// JFR 控制（`JFR.start/check/dump`）
    JfrControl,
    /// JFR 事件流可读（chunk 解析侧）
    JfrStream,
    /// JMX 本地连接器可用
    JmxLocalConnector,
    /// GC MBean 可读
    GcMBean,
    /// 内存 MBean 可读
    MemoryMBean,
    /// 线程信息可枚举（`Thread.print` / `ThreadMXBean`）
    ThreadInspection,
    /// 系统属性可读
    SystemPropertyInspection,
    /// 进程启动时刻可高精度取得（身份分量，ADR-003 D2）
    InstanceStartTimePrecision,
    /// 宿主机 CPU 容量可读（不受目标 JVM 影响）
    HostCpuCapacity,
    /// 容器信息可识别（cgroup / 容器运行时）
    ContainerAwareness,
    /// Heap Dump 可触发
    HeapDump,
    /// JVMTI Agent 可加载
    JvmtiAgent,
    /// `/proc` 语义可读（Linux 专属）
    ProcFsInspection,
    /// GC 日志可取得（文件/JVM 侧参数决定）
    GcLog,
}

impl CapabilityKind {
    /// 全部能力项（16 项）。
    pub const ALL: [CapabilityKind; 16] = [
        CapabilityKind::Attach,
        CapabilityKind::JcmdDiagnosticCommand,
        CapabilityKind::JfrControl,
        CapabilityKind::JfrStream,
        CapabilityKind::JmxLocalConnector,
        CapabilityKind::GcMBean,
        CapabilityKind::MemoryMBean,
        CapabilityKind::ThreadInspection,
        CapabilityKind::SystemPropertyInspection,
        CapabilityKind::InstanceStartTimePrecision,
        CapabilityKind::HostCpuCapacity,
        CapabilityKind::ContainerAwareness,
        CapabilityKind::HeapDump,
        CapabilityKind::JvmtiAgent,
        CapabilityKind::ProcFsInspection,
        CapabilityKind::GcLog,
    ];

    /// POC-02 实测覆盖的 9 项（回归锚点：能力档案不得少这些）。
    pub const POC02_PROBED: [CapabilityKind; 9] = [
        CapabilityKind::Attach,
        CapabilityKind::JcmdDiagnosticCommand,
        CapabilityKind::JfrControl,
        CapabilityKind::GcMBean,
        CapabilityKind::MemoryMBean,
        CapabilityKind::ThreadInspection,
        CapabilityKind::SystemPropertyInspection,
        CapabilityKind::InstanceStartTimePrecision,
        CapabilityKind::HostCpuCapacity,
    ];

    /// 该能力是否需要**存活的目标 JVM**才能探测。
    ///
    /// 这是 [`Self::POC13_PROBED`] 的**机械判据**而不是手写名单的注释：
    /// POC-13 是「JVM 在线能力」实验，而 16 项里有 3 项的结论不依赖目标存活
    /// （JFR 文件解析属 P3、宿主 CPU 容量与 GC 日志都是 JVM 之外的来源）。
    /// 名单由这条谓词筛出，新增能力项时只需回答这一条，不会忘了同步名单。
    #[must_use]
    pub const fn requires_live_target(self) -> bool {
        !matches!(
            self,
            CapabilityKind::JfrStream | CapabilityKind::HostCpuCapacity | CapabilityKind::GcLog
        )
    }

    /// POC-13 逐臂探测覆盖的能力项（= `ALL` 里 `requires_live_target()` 的 13 项）。
    ///
    /// 与 [`Self::POC02_PROBED`] 同构，供 `JPA-09-004 §16.4` 的七态表逐臂核对；
    /// 而 Stage 5 `capabilities.rs` 仍对 `ALL` 16 项逐个探测（计划 §Stage 5 原文），
    /// 两者的差集就是「本轮不靠真 JVM 臂、靠环境侧或文件侧下结论」的那三项。
    pub const POC13_PROBED: [CapabilityKind; 13] = [
        CapabilityKind::Attach,
        CapabilityKind::JcmdDiagnosticCommand,
        CapabilityKind::JfrControl,
        CapabilityKind::JmxLocalConnector,
        CapabilityKind::GcMBean,
        CapabilityKind::MemoryMBean,
        CapabilityKind::ThreadInspection,
        CapabilityKind::SystemPropertyInspection,
        CapabilityKind::InstanceStartTimePrecision,
        CapabilityKind::ContainerAwareness,
        CapabilityKind::HeapDump,
        CapabilityKind::JvmtiAgent,
        CapabilityKind::ProcFsInspection,
    ];

    /// 稳定编码，用于落库列值与配置键（避免用枚举序号当身份）。
    pub const fn code(self) -> &'static str {
        match self {
            CapabilityKind::Attach => "ATTACH",
            CapabilityKind::JcmdDiagnosticCommand => "JCMD_DIAGNOSTIC_COMMANDS",
            CapabilityKind::JfrControl => "JFR_CONTROL",
            CapabilityKind::JfrStream => "JFR_STREAM",
            CapabilityKind::JmxLocalConnector => "JMX_LOCAL_CONNECTOR",
            CapabilityKind::GcMBean => "GC_MBEAN",
            CapabilityKind::MemoryMBean => "MEMORY_MBEAN",
            CapabilityKind::ThreadInspection => "THREAD_INSPECTION",
            CapabilityKind::SystemPropertyInspection => "SYSTEM_PROPERTY_INSPECTION",
            CapabilityKind::InstanceStartTimePrecision => "INSTANCE_START_TIME_PRECISION",
            CapabilityKind::HostCpuCapacity => "HOST_CPU_CAPACITY",
            CapabilityKind::ContainerAwareness => "CONTAINER_AWARENESS",
            CapabilityKind::HeapDump => "HEAP_DUMP",
            CapabilityKind::JvmtiAgent => "JVMTI_AGENT",
            CapabilityKind::ProcFsInspection => "PROC_FS_INSPECTION",
            CapabilityKind::GcLog => "GC_LOG",
        }
    }

    /// 该能力不可用时受影响的分析域（JPA-02-002 §9.3 要求给出影响说明）。
    pub const fn impact(self) -> &'static str {
        match self {
            CapabilityKind::Attach => "在线诊断：jcmd/JFR/Heap Dump 全部不可用",
            CapabilityKind::JcmdDiagnosticCommand => "运行配置与版本识别退化为用户 Provided",
            CapabilityKind::JfrControl => "无法启动/停止低开销持续剖析",
            CapabilityKind::JfrStream => "已产出的 JFR 文件仍不可解析",
            CapabilityKind::JmxLocalConnector => "无指标时序，监控面板退化为快照",
            CapabilityKind::GcMBean => "GC 次数/耗时只能通过日志重建",
            CapabilityKind::MemoryMBean => "堆/元空间占用无实时视图",
            CapabilityKind::ThreadInspection => "线程与锁分析无法进行",
            CapabilityKind::SystemPropertyInspection => "环境指纹缺 Java 侧分量",
            CapabilityKind::InstanceStartTimePrecision => {
                "PID 复用不可判，身份归并退化为 INDETERMINATE"
            }
            CapabilityKind::HostCpuCapacity => "CPU 利用率分母缺失，只能给核秒",
            CapabilityKind::ContainerAwareness => "容器限额未知，容易把限额当成宿主容量",
            CapabilityKind::HeapDump => "内存对象图分析不可用",
            CapabilityKind::JvmtiAgent => "动态方法追踪与探针注入不可用",
            CapabilityKind::ProcFsInspection => "Linux 侧进程线程明细缺失",
            CapabilityKind::GcLog => "GC 暂停分布无法回溯历史窗口",
        }
    }
}

/// 探测通道（`capability_profile.probe_source` 列，WP-P7-002）。
///
/// 它回答「这一行结论是**哪一路看出来的**」，与 `probe_method`（那一路当时的
/// 完整命令）互补：method 随参数、JDK 路径、pid 变化，按它分组会把同一路数
/// 拆成十几组；source 是分类轴，JPA-09-004 §16.4 的逐臂覆盖度按它披露。
///
/// 为什么不复用 `kernel::SourceKind`：后者的语义是**产物来源**（一段 JFR、一份
/// thread dump 出自哪类采集），本类型说的是**探测手段**——`jcmd <pid> help` 既
/// 不是 `Jfr` 也不是 `ThreadDump`，硬套会把「来源」与「手段」混进同一列。这与
/// JPA-02-012 §24.10 第 1 条禁止的「同名词、不同语义复用」是同一类错误。
///
/// 为什么 `NotProbed` 是默认值而不是 `Option<Self>`：`None` 会让「本轮没探」与
/// 「忘了标」在库里长成同一个 NULL，而 §16.4 明确要求前者可查（未探测 ≠ 不可得，
/// ADR-003 D3）。取默认值即「没有通道被使用」，写侧漏标会落到这一档并被
/// `probe_all` 的用例判红，而不是静默变成空值。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CapabilityProbeSource {
    /// `jcmd <pid> …`（libattach 通道的外部工具形态，含 `help` 表在位性判断）
    Jcmd,
    /// JMX 侧注入证据（`ProbeValue` 由 collector-jmx 的臂产出）
    Jmx,
    /// 宿主外部命令（`sysctl` / `nproc` / `docker`）
    ExternalCommand,
    /// `/proc` 读取（Linux 臂）
    ProcFs,
    /// 本轮没有执行任何探针
    #[default]
    #[serde(other)]
    NotProbed,
}

impl CapabilityProbeSource {
    /// 全部取值（供基数守护与逐臂表列头使用）。
    pub const ALL: [CapabilityProbeSource; 5] = [
        CapabilityProbeSource::Jcmd,
        CapabilityProbeSource::Jmx,
        CapabilityProbeSource::ExternalCommand,
        CapabilityProbeSource::ProcFs,
        CapabilityProbeSource::NotProbed,
    ];

    /// 落库与报告用的短标签（与 §16.4 逐臂表的写法一致）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Jcmd => "jcmd",
            Self::Jmx => "jmx",
            Self::ExternalCommand => "external-cmd",
            Self::ProcFs => "/proc",
            Self::NotProbed => "none",
        }
    }

    /// 该通道是否真的产出过证据（`false` ⇒ 这一行只是缺项登记，不得参与覆盖率）。
    #[must_use]
    pub const fn is_probe(self) -> bool {
        !matches!(self, Self::NotProbed)
    }
}

/// 一项能力的完整记录。
///
/// 值类型统一为字符串摘要而非泛型：能力档案要落一张扁平表（WP-P2-007 的
/// `capability_profile` 表），泛型会让同一张表无法容纳不同能力。
/// 真正的类型化取值由采集层在自己的结构里持有 [`ProbeValue<T>`]。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityEntry {
    /// 能力项
    pub kind: CapabilityKind,
    /// 结论强度
    pub state: CapabilityState,
    /// 判定手段
    pub method: String,
    /// 探测通道（`probe_source` 列；两个构造器都不接受外部传入，只能经
    /// [`Self::with_source`] 标注，因此「有 method 却填了别的通道」不可能从
    /// 构造侧产生）
    #[serde(default)]
    pub source: CapabilityProbeSource,
    /// 证据摘要
    pub evidence: String,
    /// 不可得原因
    pub reason: Option<UnavailableReason>,
    /// 探测时间（用于判断档案是否过期）
    pub probed_at: Option<Timestamp>,
    /// 是否在进程存活期间探测（ADR-003 D5 硬约束）
    pub probed_while_alive: bool,
}

impl CapabilityEntry {
    /// 可用结论。
    pub fn available(
        kind: CapabilityKind,
        state: CapabilityState,
        method: impl Into<String>,
        evidence: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            state,
            method: method.into(),
            evidence: evidence.into(),
            reason: None,
            probed_at: None,
            probed_while_alive: true,
            // 构造器一律记 `NotProbed`：通道是**调用方**的事实，只有采集层知道
            // 自己走的是哪一路，故必须由 `with_source` 显式覆盖（漏标会被
            // `capabilities.rs` 的逐条用例判红，不会静默入库）。
            source: CapabilityProbeSource::NotProbed,
        }
    }

    /// 不可得结论（必须带原因）。
    pub fn blocked(
        kind: CapabilityKind,
        state: CapabilityState,
        reason: UnavailableReason,
        method: impl Into<String>,
        evidence: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            state,
            method: method.into(),
            evidence: evidence.into(),
            reason: Some(reason),
            probed_at: None,
            probed_while_alive: false,
            source: CapabilityProbeSource::NotProbed,
        }
    }

    /// 标注本条结论由哪一路探测得出（`probe_source` 列的唯一写入口）。
    #[must_use]
    pub fn with_source(mut self, source: CapabilityProbeSource) -> Self {
        self.source = source;
        self
    }

    /// 本条记录的支持度（ADR-008 §5.2 表 1 的**就地派生**，不是存储字段）。
    ///
    /// 它是方法而不是字段，就是 **I1** 的落码面：构造 `CapabilityEntry` 的
    /// 任何路径都不接受外部传入的 `SupportGrade`，因此不可能出现
    /// 「state 与 grade 各自漂移」的两处真相。
    #[must_use]
    pub fn support_grade(&self) -> SupportGrade {
        SupportGrade::project(self.state, self.reason)
    }

    /// 本条记录对应的 §16.4 七态标签（ADR-008 §5.3 表 2）。
    ///
    /// POC-13 报告的七态表由本方法**生成**，不得手填。
    #[must_use]
    pub fn report_label(&self) -> CapabilityReportLabel {
        CapabilityReportLabel::resolve(self.state, self.reason)
    }
}

/// 目标 JVM 的能力档案（JPA-02-002 §9.2 `JvmCapabilityProfile`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CapabilityProfile {
    /// 所属 JVM 实例
    pub jvm_instance_id: Option<crate::kernel::JvmInstanceId>,
    /// 观测 PID（仅用于展示；身份不依赖它）
    pub pid: Option<u32>,
    /// 逐项记录
    pub entries: Vec<CapabilityEntry>,
    /// 档案生成时间
    pub generated_at: Option<Timestamp>,
}

impl CapabilityProfile {
    /// 以目标实例新建空档案。
    pub fn for_instance(jvm_instance_id: crate::kernel::JvmInstanceId, pid: Option<u32>) -> Self {
        Self {
            jvm_instance_id: Some(jvm_instance_id),
            pid,
            entries: Vec::new(),
            generated_at: None,
        }
    }

    /// 查某项能力的记录（同一能力重复记录时取最后一条，代表最新探测）。
    pub fn get(&self, kind: CapabilityKind) -> Option<&CapabilityEntry> {
        self.entries.iter().rev().find(|entry| entry.kind == kind)
    }

    /// 三态可用性；`None` = 该能力从未被探测。
    pub fn availability(&self, kind: CapabilityKind) -> Option<bool> {
        self.get(kind).and_then(|entry| match entry.state {
            CapabilityState::Unavailable => Some(false),
            CapabilityState::Verified | CapabilityState::Observed => Some(true),
            _ => None,
        })
    }

    /// 某项能力的支持度（计划 §Stage 2 原文点名的入口）。
    ///
    /// 返回 `None` 表示**该能力在档案里没有记录**，而不是「不支持」——
    /// 无记录与 `(Unknown, OutOfScope)` 是两件事：前者是档案缺项（采集层漏跑
    /// 探针，见 [`Self::missing_poc02_baseline`]），后者是探了但本轮不覆盖。
    /// 把两者合并就会让「忘了探」被读成「探了说不知道」。
    #[must_use]
    pub fn support_grade(&self, kind: CapabilityKind) -> Option<SupportGrade> {
        self.get(kind).map(CapabilityEntry::support_grade)
    }

    /// 某项能力的 §16.4 七态标签（POC-13 报告表的生成入口）。
    #[must_use]
    pub fn report_label(&self, kind: CapabilityKind) -> Option<CapabilityReportLabel> {
        self.get(kind).map(CapabilityEntry::report_label)
    }

    /// 指定状态的能力条数（报告直接引用，避免上层各写一份计数循环）。
    pub fn count_where(&self, state: CapabilityState) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.state == state)
            .count()
    }

    /// 是否存在「显式表态」的缺口：某个 POC-02 已覆盖的能力完全没有记录。
    ///
    /// 这不是分析逻辑，而是完整性契约——档案缺项意味着采集层漏跑探针，
    /// 必须由调用方显式补齐或说明，不允许静默少写。
    pub fn missing_poc02_baseline(&self) -> Vec<CapabilityKind> {
        CapabilityKind::POC02_PROBED
            .into_iter()
            .filter(|kind| self.get(*kind).is_none())
            .collect()
    }

    /// 档案身份（`capability_profile.profile_id` 列）。
    ///
    /// 它不是新造的 UUID 而是**实例身份的字符串形式**：一张「每实例×每能力一行」
    /// 的表如果另给 profile_id 一个随机值，同一实例重探一次就多出一份档案，
    /// 而 `(jvm_instance_id, capability_kind)` 索引（migration.rs:630）就失去意义。
    /// 无实例（尚未归并）时退到观测 PID，两者都无则 `unbound`——落 NULL 会让
    /// 行无法重放（`EntityStore::put` 以 id 为键，「存在则整行替换」就是幂等面）。
    #[must_use]
    pub fn profile_id(&self) -> String {
        match (self.jvm_instance_id, self.pid) {
            (Some(id), _) => id.to_string(),
            (None, Some(pid)) => format!("pid:{pid}"),
            (None, None) => "unbound".to_string(),
        }
    }

    /// 展开成 `capability_profile` 的行（一项能力一行，重复 kind 取最后一条 = 最新探测）。
    ///
    /// 为什么粒度是 entry 而不是 profile：表里已有 `capability_kind` 列，而索引是
    /// `(jvm_instance_id, capability_kind)`。「每实例一行」装不下 16 项，硬装就得
    /// 把 kind 挤进 `metadata_json`，那正好废掉 §16.4 逐臂表的唯一查询入口。
    #[must_use]
    pub fn rows(&self) -> Vec<CapabilityProfileRow> {
        let profile_id = self.profile_id();
        CapabilityKind::ALL
            .iter()
            .filter_map(|kind| self.get(*kind))
            .map(|entry| CapabilityProfileRow {
                profile_id: profile_id.clone(),
                jvm_instance_id: self.jvm_instance_id,
                observed_pid: self.pid,
                generated_at: self.generated_at.clone(),
                entry: entry.clone(),
            })
            .collect()
    }
}

/// `capability_profile` 表的一行（= 一份档案的一项能力）。
///
/// `support_grade` **不是字段**而是 [`CapabilityEntry::support_grade()`] 的现算
/// 结果（ADR-008 **I1**）：本类型没有 `with_support_grade`，因此写侧塞不进一个
/// 与 `state`+`reason` 不一致的等级。而「列与重算结果不一致即判红」（**I6**）
/// 需要列真的存在才能校，故本层只负责**行身份与上下文**（profile_id /
/// jvm_instance_id / observed_pid），等级始终从 entry 派生。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityProfileRow {
    /// 档案身份（见 [`CapabilityProfile::profile_id`]）
    pub profile_id: String,
    /// 实例身份（可为空：尚未归并的观测）
    pub jvm_instance_id: Option<crate::kernel::JvmInstanceId>,
    /// 观测 PID（仅展示用，身份不依赖它）
    pub observed_pid: Option<u32>,
    /// 档案生成时间（行本身不带时间列，`probed_at` 是逐项的）
    pub generated_at: Option<Timestamp>,
    /// 本行的能力记录
    pub entry: CapabilityEntry,
}

impl CapabilityProfileRow {
    /// 行主键 = `profile_id + '#' + 能力编码`。
    ///
    /// 用 `#` 而不是 `:` 分隔：profile_id 本身已含 `:`（`pid:4242`）或 UUID 的
    /// `-`，靠分隔符切回原值时必须选一个不会出现在任一侧的字符。
    #[must_use]
    pub fn row_id(profile_id: &str, kind: CapabilityKind) -> String {
        format!("{profile_id}#{}", kind.code())
    }

    /// 本行的主键。
    #[must_use]
    pub fn row_id_for(&self) -> String {
        Self::row_id(&self.profile_id, self.entry.kind)
    }

    /// 本行的支持度（只能现算，见类型头注释）。
    #[must_use]
    pub fn support_grade(&self) -> SupportGrade {
        self.entry.support_grade()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capability_state_is_the_quality_state() {
        // 别名必须与 kernel 七值同源，防止两套枚举各自漂移。
        assert_eq!(CapabilityState::ALL.len(), 7);
        assert_eq!(CapabilityState::Verified.confidence_cap(), 1.0);
        assert_eq!(CapabilityState::Inferred.confidence_cap(), 0.75);
    }

    #[test]
    fn unavailable_reasons_are_exactly_six() {
        assert_eq!(UnavailableReason::REASONS.len(), 6);
        assert!(UnavailableReason::NotSupportedOnPlatform.is_structural());
        assert!(UnavailableReason::DisabledByTarget.is_structural());
        assert!(UnavailableReason::PermissionDenied.is_retryable());
        assert!(!UnavailableReason::OutOfScope.is_retryable());
        assert!(!UnavailableReason::OutOfScope.is_structural());
    }

    #[test]
    fn absent_probe_value_keeps_no_fake_value() {
        let value: ProbeValue<u32> = ProbeValue::absent(
            CapabilityState::Unavailable,
            UnavailableReason::NotSupportedOnPlatform,
            "read /proc/self/ns/pid",
            "ENOENT on macOS",
        );
        assert_eq!(value.value, None);
        assert_eq!(value.availability(), Some(false));
        assert!(!value.is_available());
    }

    #[test]
    fn unprobed_is_not_unavailable() {
        // ADR-003 D3：未探测 ≠ 不可得
        let value: ProbeValue<String> = ProbeValue::unprobed("jcmd VM.uptime");
        assert_eq!(value.state, CapabilityState::Unknown);
        assert_eq!(
            value.reason,
            Some(UnavailableReason::OutOfScope),
            "本轮没测只能写 OutOfScope"
        );
        assert_eq!(value.availability(), None);
    }

    #[test]
    fn capability_codes_are_unique() {
        let mut codes: Vec<&str> = CapabilityKind::ALL.iter().map(|k| k.code()).collect();
        codes.sort_unstable();
        let before = codes.len();
        codes.dedup();
        assert_eq!(before, codes.len(), "能力编码不得重复");
        assert_eq!(before, 16);
    }

    #[test]
    fn every_capability_declares_impact() {
        for kind in CapabilityKind::ALL {
            assert!(!kind.impact().is_empty(), "{kind:?} 缺少影响说明");
            assert!(!kind.code().is_empty());
        }
    }

    #[test]
    fn profile_reports_missing_baseline_probes() {
        let mut profile =
            CapabilityProfile::for_instance(crate::kernel::JvmInstanceId::new(), None);
        // 只有 HostCpuCapacity 不在 POC-02 的 9 项里，用于验证「补齐即无缺口」
        assert_eq!(profile.missing_poc02_baseline().len(), 9);
        for kind in CapabilityKind::POC02_PROBED {
            profile.entries.push(CapabilityEntry::available(
                kind,
                CapabilityState::Observed,
                "ps",
                "fixture",
            ));
        }
        assert!(profile.missing_poc02_baseline().is_empty());
        assert_eq!(profile.count_where(CapabilityState::Observed), 9);
    }

    #[test]
    fn latest_probe_wins_for_repeated_kind() {
        let mut profile = CapabilityProfile::default();
        profile.entries.push(CapabilityEntry::blocked(
            CapabilityKind::Attach,
            CapabilityState::Unavailable,
            UnavailableReason::DisabledByTarget,
            "jcmd",
            "Command failed: DisableAttachMechanism",
        ));
        profile.entries.push(CapabilityEntry::available(
            CapabilityKind::Attach,
            CapabilityState::Verified,
            "jcmd",
            "ok",
        ));
        assert_eq!(profile.availability(CapabilityKind::Attach), Some(true));
    }

    #[test]
    fn profile_roundtrips_through_json() {
        let mut profile = CapabilityProfile::default();
        profile.entries.push(CapabilityEntry::available(
            CapabilityKind::JfrControl,
            CapabilityState::Verified,
            "jcmd JFR.check",
            "No available recordings",
        ));
        let json = serde_json::to_string(&profile).unwrap();
        let back: CapabilityProfile = serde_json::from_str(&json).unwrap();
        assert_eq!(profile, back);
    }

    #[test]
    fn probe_source_defaults_to_not_probed_and_is_only_set_explicitly() {
        // 两个构造器都不能接通道入参（I1 同形约束）⇒ 默认必为 NotProbed，
        // 而唯一的标注入口是 `with_source`。“忘了标”因此是一个可测的形状而不是静默 NULL。
        let plain = CapabilityEntry::available(
            CapabilityKind::Attach,
            CapabilityState::Verified,
            "jcmd <pid> VM.version",
            "openjdk 21",
        );
        assert_eq!(plain.source, CapabilityProbeSource::NotProbed);
        assert!(!plain.source.is_probe());
        let stamped = plain.clone().with_source(CapabilityProbeSource::Jcmd);
        assert_eq!(stamped.source, CapabilityProbeSource::Jcmd);
        assert!(stamped.source.is_probe());
        // 标注不得改变结论：source 只是溯源轴，不是状态。
        assert_eq!(plain.support_grade(), stamped.support_grade());
    }

    #[test]
    fn rows_are_one_per_kind_with_a_replayable_identity() {
        let mut profile =
            CapabilityProfile::for_instance(crate::kernel::JvmInstanceId::new(), Some(4242));
        assert_eq!(profile.rows().len(), 0, "空档案不得凭空造行");
        for kind in CapabilityKind::ALL {
            profile.entries.push(
                CapabilityEntry::available(kind, CapabilityState::Observed, "jcmd", "fixture")
                    .with_source(CapabilityProbeSource::Jcmd),
            );
        }
        // 同一 kind 重复探测：只留最新一条（与 `get()` 同口径，否则两行抢同一个主键）。
        profile.entries.push(CapabilityEntry::blocked(
            CapabilityKind::Attach,
            CapabilityState::Unavailable,
            UnavailableReason::DisabledByTarget,
            "jcmd",
            "DisableAttachMechanism",
        ));
        let rows = profile.rows();
        assert_eq!(rows.len(), CapabilityKind::ALL.len(), "一项能力一行");
        let attach = rows
            .iter()
            .find(|row| row.entry.kind == CapabilityKind::Attach)
            .expect("Attach 必须有行");
        assert_eq!(
            attach.entry.state,
            CapabilityState::Unavailable,
            "rows() 必须与 get() 取同一份“最新探测”"
        );
        // UNAVAILABLE + DisabledByTarget 投影 NOT_DETECTED 而不是 UNSUPPORTED：
        // 目标 JVM 自己关掉了开关 ≠ 该平台结构性不提供这项能力（GRADE_TABLE §5.2 逐条点名）。
        assert_eq!(attach.support_grade(), SupportGrade::NotDetected);
        // 未标通道的行照样落库（NULL 侧由映射层负责），此处只确认 rows() 不吞 source。
        assert_eq!(attach.entry.source, CapabilityProbeSource::NotProbed);
        let mut ids: Vec<String> = rows.iter().map(CapabilityProfileRow::row_id_for).collect();
        let before = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(before, ids.len(), "行主键必须唯一，否则重放会互相覆盖");
        assert!(ids.iter().all(|id| id.starts_with(&profile.profile_id())));
    }

    #[test]
    fn profile_id_degrades_from_instance_to_pid_to_unbound() {
        let id = crate::kernel::JvmInstanceId::new();
        assert_eq!(
            CapabilityProfile::for_instance(id, Some(1)).profile_id(),
            id.to_string(),
            "有实例身份时不得退化到 PID"
        );
        assert_eq!(
            CapabilityProfile {
                jvm_instance_id: None,
                pid: Some(4242),
                ..CapabilityProfile::default()
            }
            .profile_id(),
            "pid:4242"
        );
        assert_eq!(CapabilityProfile::default().profile_id(), "unbound");
    }

    #[test]
    fn entry_json_without_source_still_parses() {
        // `source` 是 P7 Stage 5 新增字段：旧档（无该键）必须仍可读，否则历史
        // 工作区的档案行会在反序列化处直接报失败。
        let json = r#"{"kind":"ATTACH","state":"VERIFIED","method":"jcmd","evidence":"ok","reason":null,"probed_at":null,"probed_while_alive":true}"#;
        let entry: CapabilityEntry = serde_json::from_str(json).expect("旧形档案必须可读");
        assert_eq!(entry.source, CapabilityProbeSource::NotProbed);
    }
}
