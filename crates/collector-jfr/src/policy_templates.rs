//! JFR Recording 的策略模板、开销分级与预算闸门（`JPA-03-003 §7`；P7 计划 §Stage 6）。
//!
//! # 本模块回答的唯一问题
//!
//! 「这次 Recording 请求**能不能发**」。它不发命令（那是 [`crate::recording`]）、不判文本
//! （那是 [`crate::command`]），只把 §7 的七条配置原则变成可执行的判定。
//!
//! # 三处容易写错的地方
//!
//! 1. **计划说「三档」，规范 §7.2 给的是八个模板**。两者不同轴：三档是 JDK 真正接受的
//!    `settings=` 取值域（`default` / `profile` / 自定义 .jfc 路径），八模板是平台对用户的
//!    语义命名。所以这里同时建模 [`SettingsSource`]（三档）与 [`PlatformTemplate`]（八档）
//!    并给出映射，而不是把八项压成三项或反过来（入口文档 D-168 记这条锚点差）。
//! 2. **§7.4 第 6 条的「已配置上限」必须是用户显式配置的**。本机实测两臂的 JDK 默认行为
//!    不同（POC-14 C 臂证据）：
//!    - JDK 21：`JFR.start name=jpa-c settings=default` →
//!      `Started recording 1. No limit specified, using maxsize=250MB as default.`
//!      —— JDK **替用户补了一个 250MB 上限**；
//!    - JDK 8u202：`Started recording 4. No limit (duration/maxsize/maxage) in use.`
//!      —— 真的没有上限。
//!    两者都**不满足** §7.4.6：前者是「JVM 侧静默改配置」，撞上 §7.5 末条「不能静默改变
//!    用户已经启动的 Recording 配置」；后者是无界。故 [`parse_start_notice`] 把两条都判成
//!    必须披露，[`RecordingPlan::limits_are_user_set`] 才是唯一的「合规」形态。
//! 3. **超预算即拒即审，不得静默降频**（计划 §Stage 6 原文）。本模块没有任何一处会去
//!    修改请求里的频率、周期或上限：唯一的调整入口是 `budget::clamp_sampling` 的
//!    「超限即 `Err`」语义，以及 [`PlanRejection`] 里逐条给出的数字。
//!
//! # 不交付项（必须披露而不是留空）
//!
//! `JPA-03-003 §8.2` 给 Java Bridge 的九项职责含「RecordingStream 事件接收」与
//! 「JFR API 版本适配」。本 Stage 选的是 jcmd 通道（计划 §Stage 6 的括注允许「或 attach
//! 侧 jfc 模板」），因此**连续事件流不在交付面内**：本模块只管理化录制（disk/在内存
//! repository）的生命周期与配额，事件流的积压与背压（§8.4）按未交付登记（入口文档 D-171）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jpa_collector_core::budget::OnlineBudget;
use jpa_domain::diagnostic::AuthorizationRef;
use jpa_kernel::{DataSize, Duration, JpaError, Timestamp};

/// §7.3 配置分级（O0~O4）。
///
/// 派生 `Ord` 是有意的：`O0 < O1 < … < O4` 就是开销序，判定里大量用到「至少 O2 才要求
/// 速率预估」这类比较。若改成手写的 `max` 表，就会出现「新加一档忘了改比较」。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OverheadGrade {
    /// 不采集
    O0,
    /// 低开销基础事件
    O1,
    /// 常规性能分析事件
    O2,
    /// 增强型诊断事件
    O3,
    /// 高开销或高数据量事件（**必须显式授权**，§7.3 末句）
    O4,
}

impl OverheadGrade {
    /// 规范 §7.3 表的全部五级（顺序即开销序）。
    pub const ALL: [OverheadGrade; 5] = [
        OverheadGrade::O0,
        OverheadGrade::O1,
        OverheadGrade::O2,
        OverheadGrade::O3,
        OverheadGrade::O4,
    ];

    /// §7.3 表的「说明」列原文。
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            OverheadGrade::O0 => "不采集",
            OverheadGrade::O1 => "低开销基础事件",
            OverheadGrade::O2 => "常规性能分析事件",
            OverheadGrade::O3 => "增强型诊断事件",
            OverheadGrade::O4 => "高开销或高数据量事件",
        }
    }

    /// 是否需要显式授权（§7.3 末句「O4 必须显式授权」）。
    ///
    /// 只认 O4 是规范的字面；不要把 O3 也拉进来——那会让「增强型诊断」在生产上不可用，
    /// 而 §7.2 的 JVM Internals 正落在 O3，是有意支持的档。
    #[must_use]
    pub const fn requires_explicit_authorization(self) -> bool {
        matches!(self, OverheadGrade::O4)
    }

    /// 词表标签（进能力表与审计）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            OverheadGrade::O0 => "O0",
            OverheadGrade::O1 => "O1",
            OverheadGrade::O2 => "O2",
            OverheadGrade::O3 => "O3",
            OverheadGrade::O4 => "O4",
        }
    }
}

/// 计划 §Stage 6 的三档：JDK `settings=` 的真实取值域。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsSource {
    /// JDK 内置 `default`
    Default,
    /// JDK 内置 `profile`
    Profile,
    /// 自定义最小集（.jfc 路径）。**路径必须在目标文件系统上可读**，这一点只能由
    /// 执行侧验证（本模块不碰进程），故这里只保证路径非空且是绝对路径。
    Custom(PathBuf),
}

impl SettingsSource {
    /// 三档全部形态（守护「计划说三档」这条的可枚举性）。
    pub const KINDS: [&'static str; 3] = ["default", "profile", "custom"];

    /// 交给 `jcmd` 的 `settings=` 值。
    pub fn jfr_value(&self) -> Result<String, JpaError> {
        match self {
            SettingsSource::Default => Ok("default".to_string()),
            SettingsSource::Profile => Ok("profile".to_string()),
            SettingsSource::Custom(path) => {
                if !path.is_absolute() {
                    return Err(JpaError::invalid_input(format!(
                        "自定义 settings 必须是**目标 JVM 侧**的绝对路径（相对路径会在目标的工作目录里\
                         找，而那不是本端目录）：{}",
                        path.display()
                    ))
                    .with_module("jpa-collector-jfr::policy_templates")
                    .with_operation("jfr_value"));
                }
                let text = path.to_string_lossy().into_owned();
                // 与 command.rs 同一纪律：路径里出现引号/空白会让 JVM 侧二次分词把它关掉。
                if text
                    .chars()
                    .any(|ch| matches!(ch, '"' | '\\' | '\n' | '\r' | '\t'))
                {
                    return Err(JpaError::invalid_input(
                        "自定义 settings 路径含引号、反斜杠或控制字符（注入面，JPA-03-004 §8.4）",
                    )
                    .with_module("jpa-collector-jfr::policy_templates")
                    .with_operation("jfr_value"));
                }
                Ok(text)
            }
        }
    }
}

/// §7.2 的八个平台模板（表的第一列逐字对应）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PlatformTemplate {
    /// 基础 JVM 运行观测
    Default,
    /// 生产环境低开销观测
    LowOverhead,
    /// CPU 热点分析
    CpuAnalysis,
    /// 对象分配与内存分析
    MemoryAnalysis,
    /// GC 时间线分析
    GcAnalysis,
    /// 线程与锁分析
    ThreadAnalysis,
    /// JIT、Safepoint 等内部机制分析
    JvmInternals,
    /// 多领域联合诊断
    FullDiagnostic,
}

impl PlatformTemplate {
    /// §7.2 表的全部八行。计划写的「三档」在 JDK 侧是 [`SettingsSource`]，两者不合并。
    pub const ALL: [PlatformTemplate; 8] = [
        PlatformTemplate::Default,
        PlatformTemplate::LowOverhead,
        PlatformTemplate::CpuAnalysis,
        PlatformTemplate::MemoryAnalysis,
        PlatformTemplate::GcAnalysis,
        PlatformTemplate::ThreadAnalysis,
        PlatformTemplate::JvmInternals,
        PlatformTemplate::FullDiagnostic,
    ];

    /// §7.2 表第一列（模板名原文）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            PlatformTemplate::Default => "Default",
            PlatformTemplate::LowOverhead => "Low Overhead",
            PlatformTemplate::CpuAnalysis => "CPU Analysis",
            PlatformTemplate::MemoryAnalysis => "Memory Analysis",
            PlatformTemplate::GcAnalysis => "GC Analysis",
            PlatformTemplate::ThreadAnalysis => "Thread Analysis",
            PlatformTemplate::JvmInternals => "JVM Internals",
            PlatformTemplate::FullDiagnostic => "Full Diagnostic",
        }
    }

    /// §7.2 表第二列（目标原文）。
    #[must_use]
    pub const fn goal(self) -> &'static str {
        match self {
            PlatformTemplate::Default => "基础 JVM 运行观测",
            PlatformTemplate::LowOverhead => "生产环境低开销观测",
            PlatformTemplate::CpuAnalysis => "CPU 热点分析",
            PlatformTemplate::MemoryAnalysis => "对象分配与内存分析",
            PlatformTemplate::GcAnalysis => "GC 时间线分析",
            PlatformTemplate::ThreadAnalysis => "线程与锁分析",
            PlatformTemplate::JvmInternals => "JIT、Safepoint 等内部机制分析",
            PlatformTemplate::FullDiagnostic => "多领域联合诊断",
        }
    }

    /// §7.3 分级映射。
    ///
    /// 映射理由逐条写在注释里，因为规范只给了模板表与分级表，**没有**给两者的对应关系——
    /// 这是本 Stage 的裁定（D-172），不是引用。判据是「该模板默认启用的事件族是否含高频
    /// 采样族」（§7.4 第 3/4/5 条点名的三类：高频事件、栈追踪、对象分配）：
    /// - `LowOverhead` 只到 O1：目标本身就是「生产环境低开销观测」；
    /// - `Default` 到 O2：基础运行观测含方法级 CPU 采样；
    /// - `Cpu`/`Gc`/`Thread` 到 O2：单领域，事件量受控且无分配族；
    /// - `Memory` 到 O3：对象分配族（§7.4 第 5 条要求明确采样语义）；
    /// - `JvmInternals` 到 O3：JIT/Safepoint 是内部机制族（§7.4 第 4 条要求栈追踪评估）；
    /// - `FullDiagnostic` 到 O4：多领域联合 = §7.3「高数据量」，必须显式授权。
    #[must_use]
    pub const fn grade(self) -> OverheadGrade {
        match self {
            PlatformTemplate::LowOverhead => OverheadGrade::O1,
            PlatformTemplate::Default => OverheadGrade::O2,
            PlatformTemplate::CpuAnalysis => OverheadGrade::O2,
            PlatformTemplate::GcAnalysis => OverheadGrade::O2,
            PlatformTemplate::ThreadAnalysis => OverheadGrade::O2,
            PlatformTemplate::MemoryAnalysis => OverheadGrade::O3,
            PlatformTemplate::JvmInternals => OverheadGrade::O3,
            PlatformTemplate::FullDiagnostic => OverheadGrade::O4,
        }
    }

    /// 映射到 JDK 的三档 settings。
    ///
    /// **只有两个 JDK 内置模板可用**：JDK 不提供 `cpu.duk`/`memory.jfc` 这类分领域模板，
    /// 六个领域模板在 JDK 侧只能是 `default` 或 `profile` + 事件开关，而事件开关在
    /// jcmd 上只有 JDK 21 的 `<event>#<setting>=<value>` 语法支持（8 臂不提供，见
    /// [`crate::recording`] 的臂选项表）。凡「本臂不支持逐项开关」的情形，本函数返回的
    /// [`SettingsSource`] 只是**近似**，调用方必须把这一点写进披露而不是当成精确命中。
    #[must_use]
    pub const fn settings_source(self) -> SettingsSource {
        match self {
            PlatformTemplate::LowOverhead | PlatformTemplate::Default => SettingsSource::Default,
            PlatformTemplate::CpuAnalysis
            | PlatformTemplate::MemoryAnalysis
            | PlatformTemplate::GcAnalysis
            | PlatformTemplate::ThreadAnalysis
            | PlatformTemplate::JvmInternals
            | PlatformTemplate::FullDiagnostic => SettingsSource::Profile,
        }
    }
}

/// 栈追踪设置（§7.1 第 5 项 `Stack Trace Setting`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StackTraceSetting {
    /// 不采栈
    Off,
    /// 全量栈（§7.4 第 4 条：必须评估开销，见 [`RecordingPlan::stack_trace_is_assessed`]）
    All,
    /// 指定事件族开栈
    Selected(&'static [&'static str]),
}

/// §7.1 的十二项配置结构（字段顺序与规范列表一致，便于逐条核对）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingPlan {
    /// 1. Enabled Events
    pub enabled_events: Vec<String>,
    /// 2. Disabled Events
    pub disabled_events: Vec<String>,
    /// 3. Event Threshold
    pub event_threshold_nanos: Option<u64>,
    /// 4. Event Period（毫秒）
    pub event_period_millis: Option<u64>,
    /// 5. Stack Trace Setting
    pub stack_trace: StackTraceSetting,
    /// 6. Event Filters
    pub event_filters: Vec<String>,
    /// 7. Recording Duration
    pub duration: Option<Duration>,
    /// 8. Maximum Size
    pub max_size: Option<DataSize>,
    /// 9. Maximum Age
    pub max_age: Option<Duration>,
    /// 10. Destination
    pub destination: Option<PathBuf>,
    /// 11. Disk Budget（字节）
    pub disk_budget_bytes: u64,
    /// 12. Memory Budget（字节）
    pub memory_budget_bytes: u64,
    /// 平台模板（决定 §7.3 的档）
    pub template: PlatformTemplate,
    /// settings 取值域（三档之一；可与模板不同，用于「模板 + 覆盖」）
    pub settings: SettingsSource,
    /// 是否生产环境目标（§7.4 第 7 条「生产环境采用受控模板」）
    pub production: bool,
    /// 事件速率预估（条/秒）。`None` = 没估 ⇒ 高档位直接拒（不静默放行，见模块头第 3 点）
    pub expected_event_rate_per_sec: Option<u64>,
}

impl RecordingPlan {
    /// 以模板构造（其余十二项取模板安全的初值：显式 duration + maxsize，符合 §7.4.6）。
    #[must_use]
    pub fn from_template(
        template: PlatformTemplate,
        duration: Duration,
        max_size: DataSize,
    ) -> Self {
        Self {
            enabled_events: Vec::new(),
            disabled_events: Vec::new(),
            event_threshold_nanos: None,
            event_period_millis: None,
            stack_trace: StackTraceSetting::Off,
            event_filters: Vec::new(),
            duration: Some(duration),
            max_size: Some(max_size),
            max_age: None,
            destination: None,
            disk_budget_bytes: max_size.as_bytes(),
            memory_budget_bytes: 0,
            template,
            settings: template.settings_source(),
            production: true,
            expected_event_rate_per_sec: None,
        }
    }

    /// §7.1 十二项的键表（供逐条核对与变更记录序列化；**不是**给 UI 用的顺序表）。
    #[must_use]
    pub fn config_field_names() -> [&'static str; 12] {
        [
            "enabled_events",
            "disabled_events",
            "event_threshold",
            "event_period",
            "stack_trace",
            "event_filters",
            "duration",
            "max_size",
            "max_age",
            "destination",
            "disk_budget",
            "memory_budget",
        ]
    }

    /// §7.4 第 6 条：三项上限里是否**由用户显式**给了至少一项。
    #[must_use]
    pub const fn limits_are_user_set(&self) -> bool {
        self.duration.is_some() || self.max_size.is_some() || self.max_age.is_some()
    }

    /// §7.4 第 3 条：高频事件必须配置采样周期或阈值。
    ///
    /// 判据是「启用了周期型事件族却没有 period 也没有 threshold」。**周期型**用显式名单
    /// 而不是「所有事件」：`jdk.GCHeapSummary` 一类是每次 GC 触发，给它配 period 是无意义
    /// 的，把它算成高频会把 §7.4.3 稀释成「所有事件都要写 period」。
    #[must_use]
    pub fn periodic_events_without_period_or_threshold(&self) -> Vec<&'static str> {
        if self.event_period_millis.is_some() || self.event_threshold_nanos.is_some() {
            return Vec::new();
        }
        self.enabled_events
            .iter()
            .filter_map(|name| high_frequency_event_family(name))
            .collect()
    }

    /// §7.4 第 4 条：栈追踪必须评估开销。
    ///
    /// 「已评估」的判据**不是**一个 bool 字段，而是「给了速率预估」：评估若无数字，
    /// 与没评估在门禁上等价（PD-25 族纪律：可被填 true 的自评字段等于没门禁）。
    #[must_use]
    pub const fn stack_trace_is_assessed(&self) -> bool {
        !matches!(self.stack_trace, StackTraceSetting::All)
            || self.expected_event_rate_per_sec.is_some()
    }

    /// 渲染 `jcmd JFR.start`/`JFR.configure` 的参数对（只含**用户显式**配置的上限项）。
    ///
    /// `supported` 是本臂在位的选项名（由 [`crate::recording`] 的臂能力表给出）。返回
    /// `(参数对, 被丢弃的键)`：丢弃**不是**静默的——调用方必须把第二部分写进披露，
    /// 否则就撞上 §7.5 末条（在 8 臂上「JVM 不提供该项」与「我们没配」是两件事）。
    pub fn jcmd_pairs(
        &self,
        supported: &[&str],
    ) -> Result<(Vec<(&'static str, String)>, Vec<&'static str>), JpaError> {
        let mut pairs: Vec<(&'static str, String)> = Vec::new();
        pairs.push(("settings", self.settings.jfr_value()?));
        if let Some(duration) = self.duration {
            pairs.push(("duration", format!("{}s", duration.as_secs())));
        }
        if let Some(size) = self.max_size {
            // JDK 的后缀是 1024 进制（`jcmd 21` 回显 `maxsize=250.0MB` 对应我们发的 250m），
            // 故用 MiB 而不是 MB：按 1000 进制渲染会把 250MiB 写成 262144000 一类的错值。
            pairs.push((
                "maxsize",
                format!("{}m", size.as_unit(jpa_kernel::DataUnit::Mebibyte)),
            ));
        }
        if let Some(age) = self.max_age {
            pairs.push(("maxage", format!("{}s", age.as_secs())));
        }
        if let Some(dest) = &self.destination {
            pairs.push(("filename", path_text(dest)?));
        }
        let mut dropped = Vec::new();
        let mut kept = Vec::new();
        for (key, value) in pairs {
            if supported.is_empty() || supported.contains(&key) {
                kept.push((key, value));
            } else {
                dropped.push(key);
            }
        }
        Ok((kept, dropped))
    }
}

/// §7.4 第 3 条的周期型事件族名单（前缀匹配 `jdk.` 族名）。
///
/// 名单刻意保守：只列 JDK 里**默认按周期产生**的族。若写成「任何启用事件都算高频」，
/// 这条判定就永远为真，等价于强制要求 period——那是把 §7.4.1「优先启用必要事件」改成
/// 「所有事件都要配周期」。
const HIGH_FREQUENCY_FAMILIES: &[&str] = &[
    "jdk.ExecutionSample",
    "jdk.NativeMethodSample",
    "jdk.ObjectAllocationSample",
    "jdk.ObjectAllocationInNewTLAB",
    "jdk.JavaMonitorEnter",
    "jdk.ThreadCPULoad",
    "jdk.CPULoad",
];

fn high_frequency_event_family(name: &str) -> Option<&'static str> {
    HIGH_FREQUENCY_FAMILIES
        .iter()
        .copied()
        .find(|family| name.starts_with(family))
}

/// 路径文本（同 `command.rs` 的注入纪律：诊断语句里的值不带引号/控制字符）。
fn path_text(path: &Path) -> Result<String, JpaError> {
    let text = path.to_string_lossy().into_owned();
    if text
        .chars()
        .any(|ch| matches!(ch, '"' | '\\' | '\n' | '\r' | '\t'))
    {
        return Err(JpaError::invalid_input(
            "产物路径含引号、反斜杠或控制字符：jcmd 语句会被 JVM 侧二次分词（注入面）",
        )
        .with_module("jpa-collector-jfr::policy_templates")
        .with_operation("path_text"));
    }
    if text.chars().any(char::is_whitespace) {
        return Err(JpaError::invalid_input(format!(
            "产物路径含空白字符（{text:?}）：本端发出的 `filename=<path>` 不带引号，带空白的路径会被 JVM \
             拆成两个参数。要么换路径，要么由上层显式加引号并承担两臂差异"
        ))
        .with_module("jpa-collector-jfr::policy_templates")
        .with_operation("path_text"));
    }
    Ok(text)
}

/// JDK 在 start 回显里对「上限」做了什么（本机实测两臂不同，见模块头第 2 点）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartNotice {
    /// 用户显式配了上限且 JDK 接受：回显里出现 `duration=`/`maxsize=`/`maxage=` 之一且无
    /// `No limit` 字样
    Bounded,
    /// JDK **替用户补了默认上限**（21 臂 `maxsize=250MB`）
    JdkSubstituted { substituted: String },
    /// 真的没有上限（8 臂 `No limit (duration/maxsize/maxage) in use.`）
    Unbounded,
    /// 回显里没有可判信息（例如命令被拒，正文走另一条判据）
    Unknown,
}

impl StartNotice {
    /// 是否满足 §7.4 第 6 条。
    ///
    /// `JdkSubstituted` **不满足**：上限不是用户配的，§7.5 末条禁止「静默改变」，而
    /// 「JVM 自己补一个」在效果上就是一次未被请求的配置变更——必须回读、记录并披露。
    #[must_use]
    pub const fn satisfies_max_6(&self) -> bool {
        matches!(self, StartNotice::Bounded)
    }
}

/// 从 `JFR.start` 的回显里判定上限形态。
#[must_use]
pub fn parse_start_notice(reply: &str) -> StartNotice {
    let body = crate::command::strip_banner(reply);
    if !body.contains("Started recording") {
        return StartNotice::Unknown;
    }
    if body.contains("No limit (duration/maxsize/maxage) in use") {
        return StartNotice::Unbounded;
    }
    if let Some(rest) = body.split("using ").nth(1) {
        let token = rest
            .split([' ', ','])
            .next()
            .unwrap_or_default()
            .trim_end_matches('.');
        if token.contains("maxsize") || token.contains("maxage") {
            return StartNotice::JdkSubstituted {
                substituted: token.to_string(),
            };
        }
    }
    if body.contains("No limit specified") {
        // 说了「没指定」又没给出补的值：不能当成 Bounded。
        return StartNotice::Unbounded;
    }
    StartNotice::Bounded
}

/// 一次准入的拒绝原因（每条都带数字，供 CLI 直接打印）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanRejection {
    /// §7.3：O4 未显式授权
    GradeNeedsAuthorization {
        grade: OverheadGrade,
        template: &'static str,
    },
    /// §7.4.6：三项上限全无
    NoLimits,
    /// §7.4.6：上限由 JDK 补的，不是用户配的
    LimitsSubstituted { substituted: String },
    /// §7.4.3：周期型事件族无 period 也无 threshold
    PeriodicWithoutPeriod { events: Vec<&'static str> },
    /// §7.4.4：全量栈追踪无开销评估
    StackTraceUnassessed,
    /// §7.4.5：启用了对象分配事件却没写采样语义（threshold 或 period）
    AllocationUnspecified { event: &'static str },
    /// §7.4.7：生产环境用了非受控模板（自定义 .jfc 且无授权引用）
    UncontrolledTemplateInProduction,
    /// 预算：事件速率超上限（含两个数字）
    EventRateOverBudget { requested: u64, limit: u64 },
    /// 预算：O2 及以上却没有速率预估
    EventRateUnknown { grade: OverheadGrade },
    /// 预算：磁盘准入被拒（透传 `budget` 的四个数字）
    DiskRefused { detail: String },
    /// 预算：会话磁盘申请小于 maxsize（配置自相矛盾）
    DiskBudgetSmallerThanMaxSize { max_size: u64, disk_budget: u64 },
}

impl PlanRejection {
    /// 人读原因（进 CLI 与审计）。
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            PlanRejection::GradeNeedsAuthorization { grade, template } => format!(
                "{template} 模板属 {}（{}），JPA-03-003 §7.3 要求显式授权；当前请求无授权引用",
                grade.label(),
                grade.description()
            ),
            PlanRejection::NoLimits => "JPA-03-003 §7.4 第 6 条要求 Recording 必须配置最大时长或\
                 资源上限，本次 duration/maxsize/maxage 三项全空"
                .to_string(),
            PlanRejection::LimitsSubstituted { substituted } => format!(
                "上限不是用户配置的，而是 JDK 补的默认值 {substituted}：§7.5 末条禁止静默改变\
                 Recording 配置，必须显式写进请求并记入变更台账"
            ),
            PlanRejection::PeriodicWithoutPeriod { events } => format!(
                "§7.4 第 3 条：周期型事件族 {} 未配置采样周期或阈值",
                events.join(", ")
            ),
            PlanRejection::StackTraceUnassessed => "§7.4 第 4 条：栈追踪设为全量但未给事件速率预估，\
                 无法判定开销"
                .to_string(),
            PlanRejection::AllocationUnspecified { event } => format!(
                "§7.4 第 5 条：对象分配事件 {event} 未明确采样语义（threshold/period 至少一项）"
            ),
            PlanRejection::UncontrolledTemplateInProduction => "§7.4 第 7 条：生产环境必须采用受控模板，\
                 自定义 .jfc 需要授权引用"
                .to_string(),
            PlanRejection::EventRateOverBudget { requested, limit } => format!(
                "事件速率超预算：请求 {requested} 条/秒，上限 {limit} 条/秒（超预算即拒，不静默降频）"
            ),
            PlanRejection::EventRateUnknown { grade } => format!(
                "{} 及以上档位必须给出事件速率预估才能准入：没有数字的「应该没问题」不是评估结果",
                grade.label()
            ),
            PlanRejection::DiskRefused { detail } => format!("资源预算拒绝：{detail}"),
            PlanRejection::DiskBudgetSmallerThanMaxSize { max_size, disk_budget } => format!(
                "配置自相矛盾：maxsize={max_size} 字节 > disk_budget={disk_budget} 字节，\
                 录制会在预算内写满盘"
            ),
        }
    }

    /// 转错误（`ErrorKind` 的选择逐条有理由，见各分支注释）。
    #[must_use]
    pub fn to_error(&self) -> JpaError {
        let error = match self {
            // 未授权是权限问题，不是输入问题：CLI 的退出码要能区分「换个有权限的人」与
            // 「改一下参数」。
            PlanRejection::GradeNeedsAuthorization { .. }
            | PlanRejection::UncontrolledTemplateInProduction => {
                JpaError::permission_denied(self.message())
            }
            PlanRejection::EventRateOverBudget { requested, limit } => {
                JpaError::resource_exhausted(self.message())
                    .with_diagnostic("requested", requested.to_string())
                    .with_diagnostic("limit", limit.to_string())
            }
            PlanRejection::DiskBudgetSmallerThanMaxSize { .. } => {
                JpaError::resource_exhausted(self.message())
            }
            PlanRejection::DiskRefused { .. } => JpaError::resource_exhausted(self.message()),
            _ => JpaError::invalid_input(self.message()),
        };
        error
            .with_module("jpa-collector-jfr::policy_templates")
            .with_operation("evaluate")
    }
}

/// 准入结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanDecision {
    /// 放行，且没有需要披露的事项
    Admitted,
    /// 放行，但带披露项（例如本臂不支持逐项事件开关）
    AdmittedWithDisclosure { notes: Vec<String> },
    /// 拒绝（§7.4 与预算的任一条）
    Refused { reasons: Vec<PlanRejection> },
}

impl PlanDecision {
    /// 是否放行。
    #[must_use]
    pub const fn is_admitted(&self) -> bool {
        !matches!(self, PlanDecision::Refused { .. })
    }

    /// 拒绝时的全部原因；放行时空。
    #[must_use]
    pub fn refusals(&self) -> &[PlanRejection] {
        match self {
            PlanDecision::Refused { reasons } => reasons,
            _ => &[],
        }
    }

    /// 第一个拒绝原因转错误；放行返回 `Ok(())`。
    pub fn to_result(self) -> Result<Vec<String>, JpaError> {
        match self {
            PlanDecision::Admitted => Ok(Vec::new()),
            PlanDecision::AdmittedWithDisclosure { notes } => Ok(notes),
            PlanDecision::Refused { reasons } => Err(reasons
                .first()
                .map(PlanRejection::to_error)
                .unwrap_or_else(|| JpaError::invalid_input("准入被拒（无逐条原因）"))),
        }
    }
}

/// §7.5 配置变更记录的七项（规范原文列表，缺一即 [`ConfigChangeRecord::missing_items`] 非空）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigChangeRecord {
    /// 原始配置
    pub original: String,
    /// 新配置
    pub new: String,
    /// 操作人
    pub operator: String,
    /// 变更时间
    pub changed_at: Timestamp,
    /// 变更原因
    pub reason: String,
    /// 授权记录
    pub authorization: AuthorizationRef,
    /// 生效时间
    pub effective_at: Timestamp,
}

impl ConfigChangeRecord {
    /// 七项的键名（与规范列表同序）。
    pub const FIELDS: [&'static str; 7] = [
        "original",
        "new",
        "operator",
        "changed_at",
        "reason",
        "authorization",
        "effective_at",
    ];

    /// 逐项体检：返回缺失项键名。
    ///
    /// 「缺失」的判据是**空值**而不是 `None`：时间字段是必填类型，能被填成 epoch 0，
    /// 所以这里连 `unix_millis().is_none()` 一起判（空时间戳与没填在门禁上等价）。
    #[must_use]
    pub fn missing_items(&self) -> Vec<&'static str> {
        let mut missing = Vec::new();
        if self.original.trim().is_empty() {
            missing.push("original");
        }
        if self.new.trim().is_empty() {
            missing.push("new");
        }
        if self.operator.trim().is_empty() {
            missing.push("operator");
        }
        if self.changed_at.unix_millis().is_none() {
            missing.push("changed_at");
        }
        if self.reason.trim().is_empty() {
            missing.push("reason");
        }
        if !self.authorization.is_granted() {
            missing.push("authorization");
        }
        if self.effective_at.unix_millis().is_none() {
            missing.push("effective_at");
        }
        missing
    }

    /// §7.5 末句：不能静默改变已启动的 Recording 配置。
    ///
    /// 「静默」的可判形态是：生效配置与请求配置不同，却**没有**变更记录。这正是本机
    /// 实测 JDK 21 补 `maxsize=250MB` 时的情形——不记录就等于用户会以为上限是自己设的
    /// 或者根本没设。
    #[must_use]
    pub fn silent_change_error(
        original: &str,
        effective: &str,
        record: Option<&Self>,
    ) -> Option<JpaError> {
        if original == effective {
            return None;
        }
        let missing = match record {
            None => "无变更记录".to_string(),
            Some(found) => {
                if found.missing_items().is_empty() {
                    return None;
                }
                format!("变更记录缺项 {:?}", found.missing_items())
            }
        };
        Some(
            JpaError::invalid_input(format!(
                "§7.5 末条：请求配置 {original:?} 与生效配置 {effective:?} 不一致（{missing}）。\
                 静默改写用户已启动的 Recording 配置不可接受，须落变更台账"
            ))
            .with_module("jpa-collector-jfr::policy_templates")
            .with_operation("silent_change_check")
            .with_diagnostic("requested", original.to_string())
            .with_diagnostic("effective", effective.to_string()),
        )
    }
}

/// 对一次 Recording 请求做 §7.4 + 预算的完整准入。
///
/// `supported` 是本臂在位的 `JFR.start` 选项名（空切片 = 未知，不做丢弃判定）。
/// `disk_path` 给 `budget` 做磁盘实测（`None` = 不落盘，跳过磁盘项而不是当成通过）。
pub fn evaluate(
    plan: &RecordingPlan,
    authorization: &AuthorizationRef,
    budget: &OnlineBudget,
    supported: &[&str],
    disk_path: Option<&Path>,
) -> PlanDecision {
    let mut reasons = Vec::new();
    let mut notes = Vec::new();

    // 0. O0 不采集：不是拒绝，是「无事可做」。交给调用方按跳过处理（计划 §Stage 6 的
    //    三档里也允许「不启录制」）。
    if plan.template.grade() == OverheadGrade::O0 {
        return PlanDecision::AdmittedWithDisclosure {
            notes: vec!["O0 不采集：本次不发起 Recording".to_string()],
        };
    }

    // 1. §7.3 O4 必须显式授权。
    if plan.template.grade().requires_explicit_authorization() && !authorization.is_granted() {
        reasons.push(PlanRejection::GradeNeedsAuthorization {
            grade: plan.template.grade(),
            template: plan.template.label(),
        });
    }

    // 2. §7.4.6 三项上限必须**由请求方**给至少一项。
    if !plan.limits_are_user_set() {
        reasons.push(PlanRejection::NoLimits);
    }

    // 3. §7.4.3 周期型事件族必须有 period 或 threshold。
    let periodic = plan.periodic_events_without_period_or_threshold();
    if !periodic.is_empty() {
        reasons.push(PlanRejection::PeriodicWithoutPeriod { events: periodic });
    }

    // 4. §7.4.4 栈追踪开销评估。
    if !plan.stack_trace_is_assessed() {
        reasons.push(PlanRejection::StackTraceUnassessed);
    }

    // 5. §7.4.5 对象分配事件必须明确采样语义。
    for name in &plan.enabled_events {
        if name.starts_with("jdk.ObjectAllocation")
            && plan.event_period_millis.is_none()
            && plan.event_threshold_nanos.is_none()
        {
            if let Some(event) = high_frequency_event_family(name) {
                reasons.push(PlanRejection::AllocationUnspecified { event });
            }
        }
    }

    // 6. §7.4.7 生产环境必须受控模板：自定义 .jfc 在生产上要有授权引用。
    if plan.production
        && matches!(plan.settings, SettingsSource::Custom(_))
        && !authorization.is_granted()
    {
        reasons.push(PlanRejection::UncontrolledTemplateInProduction);
    }

    // 7. 事件速率：超上限即拒并给数字；O2 及以上无预估也拒（不是静默放行）。
    match plan.expected_event_rate_per_sec {
        Some(rate) if rate > budget.max_event_rate_per_sec => {
            reasons.push(PlanRejection::EventRateOverBudget {
                requested: rate,
                limit: budget.max_event_rate_per_sec,
            });
        }
        None if plan.template.grade() >= OverheadGrade::O2 => {
            reasons.push(PlanRejection::EventRateUnknown {
                grade: plan.template.grade(),
            });
        }
        _ => {}
    }

    // 8. maxsize 与磁盘预算的一致性：录制写满预算不是「降级」而是配置自相矛盾。
    if let Some(size) = plan.max_size {
        if size.as_bytes() > plan.disk_budget_bytes {
            reasons.push(PlanRejection::DiskBudgetSmallerThanMaxSize {
                max_size: size.as_bytes(),
                disk_budget: plan.disk_budget_bytes,
            });
        }
    }

    // 9. 会话磁盘准入（复用 collector-core 的 §8.4 七步，不另写一套算法）。
    if let Some(path) = disk_path {
        match budget.admit_session(Some(path)) {
            Ok(check) if !check.granted => reasons.push(PlanRejection::DiskRefused {
                detail: check.refusal().unwrap_or("预算未给出拒绝原因").to_string(),
            }),
            Ok(_) => {}
            // 探测失败是**环境**结论缺失，不能当成通过：这里记披露而不是拒绝，因为
            // 拒绝会让「读不到磁盘」与「磁盘不够」混成一件事（同 D-152 的裁定线）。
            Err(error) => notes.push(format!("磁盘实测不可得，配额判定未覆盖磁盘项：{error}")),
        }
    }

    // 10. 本臂选项丢弃必须披露（§7.5 不静默）。
    if !supported.is_empty() {
        if let Ok((_, dropped)) = plan.jcmd_pairs(supported) {
            if !dropped.is_empty() {
                notes.push(format!(
                    "本臂不提供以下 JFR 选项，已不启用：{}（§7.5：不得静默改变配置，故逐条披露）",
                    dropped.join(", ")
                ));
            }
        }
    }

    if reasons.is_empty() {
        if notes.is_empty() {
            PlanDecision::Admitted
        } else {
            PlanDecision::AdmittedWithDisclosure { notes }
        }
    } else {
        PlanDecision::Refused { reasons }
    }
}

/// 八模板 × 三档 settings 的对照表（供报告与 CLI 直接打印，也让「映射漏了一个模板」
/// 变成可测失败而不是运行时才看到的 `unwrap` 崩溃）。
#[must_use]
pub fn template_matrix() -> BTreeMap<&'static str, (&'static str, SettingsSource, OverheadGrade)> {
    PlatformTemplate::ALL
        .iter()
        .map(|template| {
            (
                template.label(),
                (
                    template.goal(),
                    template.settings_source(),
                    template.grade(),
                ),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_paths::{abs, abs_text};
    use jpa_kernel::DataUnit;

    fn secs(value: i64) -> Duration {
        Duration::from_secs(value).expect("测试内的秒数不溢出")
    }

    fn mib(value: u64) -> DataSize {
        DataSize::from_mib(value).expect("测试内的 MiB 不溢出")
    }

    fn granted() -> AuthorizationRef {
        AuthorizationRef {
            token_ref: Some("tok-test".to_string()),
            approval_ref: None,
            policy_version: Some("v1".to_string()),
        }
    }

    fn plan(template: PlatformTemplate) -> RecordingPlan {
        RecordingPlan::from_template(template, secs(60), mib(64))
    }

    #[test]
    fn the_eight_platform_templates_match_the_spec_table_verbatim() {
        // §7.2 表的八行：模板名与「目标」列逐字对齐，漏一行或多一行都是规范偏离。
        let labels: Vec<&str> = PlatformTemplate::ALL
            .iter()
            .map(|item| item.label())
            .collect();
        assert_eq!(
            labels,
            vec![
                "Default",
                "Low Overhead",
                "CPU Analysis",
                "Memory Analysis",
                "GC Analysis",
                "Thread Analysis",
                "JVM Internals",
                "Full Diagnostic"
            ]
        );
        assert_eq!(PlatformTemplate::FullDiagnostic.goal(), "多领域联合诊断");
        assert_eq!(
            PlatformTemplate::JvmInternals.goal(),
            "JIT、Safepoint 等内部机制分析"
        );
    }

    #[test]
    fn the_three_settings_kinds_are_the_only_jdk_acceptable_values() {
        // 计划说「三档」，JDK 侧真实取值域就是 default/profile/自定义路径；八模板映射到它。
        assert_eq!(SettingsSource::KINDS, ["default", "profile", "custom"]);
        assert_eq!(
            SettingsSource::Default.jfr_value().expect("内置值"),
            "default".to_string()
        );
        assert_eq!(
            SettingsSource::Profile.jfr_value().expect("内置值"),
            "profile".to_string()
        );
        // 落点要过 `jfr_value` 里的 `Path::is_absolute()`，POSIX 形态在 Windows 上不算
        // 绝对（缺盘符）——`abs` 补前缀，`abs_text` 让期望值与被测代码的渲染同源。
        let custom = SettingsSource::Custom(abs("/etc/jpa-min.jfc"));
        assert_eq!(
            custom.jfr_value().expect("绝对路径"),
            abs_text("/etc/jpa-min.jfc")
        );
    }

    #[test]
    fn a_relative_custom_settings_path_is_refused() {
        // 相对路径是在**目标 JVM 的 CWD** 里找，不是在本地；静默按本地相对路径解释会让
        // 「文件不存在」以目标侧报错回来，读起来像 JVM 坏了。
        let custom = SettingsSource::Custom(PathBuf::from("min.jfc"));
        let error = custom.jfr_value().expect_err("相对路径必须拒");
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::InvalidInput);
        assert!(error.summary().contains("目标 JVM 侧"));
    }

    #[test]
    fn grade_o4_refuses_without_an_authorization_reference() {
        let budget = OnlineBudget::default();
        let decision = evaluate(
            &plan(PlatformTemplate::FullDiagnostic),
            &AuthorizationRef::pending(),
            &budget,
            &[],
            None,
        );
        let PlanDecision::Refused { reasons } = decision else {
            panic!("O4 无授权必须拒：{decision:?}");
        };
        assert!(
            reasons.iter().any(|r| matches!(
                r,
                PlanRejection::GradeNeedsAuthorization {
                    grade: OverheadGrade::O4,
                    ..
                }
            )),
            "{reasons:?}"
        );
        let error = reasons
            .iter()
            .find(|r| matches!(r, PlanRejection::GradeNeedsAuthorization { .. }))
            .expect("上面已断言存在")
            .to_error();
        // 未授权必须是 PermissionDenied：CLI 要能区分「换人审批」与「改参数」。
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::PermissionDenied);
    }

    #[test]
    fn giving_authorization_clears_only_the_o4_gate() {
        let budget = OnlineBudget::default();
        let mut item = plan(PlatformTemplate::FullDiagnostic);
        item.expected_event_rate_per_sec = Some(1_000);
        item.disk_budget_bytes = mib(256).as_bytes();
        item.max_size = Some(mib(64));
        let decision = evaluate(&item, &granted(), &budget, &[], None);
        assert!(decision.is_admitted(), "{decision:?}");
    }

    #[test]
    fn dropping_every_limit_is_refused_under_max_6() {
        let mut item = plan(PlatformTemplate::LowOverhead);
        item.duration = None;
        item.max_size = None;
        item.max_age = None;
        let budget = OnlineBudget::default();
        let decision = evaluate(&item, &AuthorizationRef::pending(), &budget, &[], None);
        let PlanDecision::Refused { reasons } = decision else {
            panic!("三项上限全空必须拒：{decision:?}");
        };
        assert!(reasons.contains(&PlanRejection::NoLimits), "{reasons:?}");
        assert!(
            reasons
                .iter()
                .any(|r| r.message().contains("duration/maxsize/maxage")),
            "原因串必须点名三项：{reasons:?}"
        );
    }

    #[test]
    fn max_age_alone_satisfies_max_6() {
        // 规范写的是「最大时长**或**资源上限」，maxage 是资源上限的一种；只认 duration 与
        // maxsize 会把长期滚动录制（生产常见形态）判成违规。
        let mut item = plan(PlatformTemplate::LowOverhead);
        item.duration = None;
        item.max_size = None;
        item.disk_budget_bytes = 0;
        item.max_age = Some(secs(3600));
        assert!(item.limits_are_user_set());
    }

    #[test]
    fn jdk_substituted_default_limit_is_not_a_user_limit() {
        // JDK 21 实测原文。
        let reply =
            "1852:\nStarted recording 1. No limit specified, using maxsize=250MB as default.\n\n\
             Use jcmd 1852 JFR.dump name=jpa-c filename=FILEPATH to copy recording data to file.\n";
        let notice = parse_start_notice(reply);
        assert_eq!(
            notice,
            StartNotice::JdkSubstituted {
                substituted: "maxsize=250MB".to_string()
            }
        );
        assert!(!notice.satisfies_max_6(), "JDK 补的默认值不满足 §7.4.6");
    }

    #[test]
    fn the_jdk8_notice_reports_a_truly_unbounded_recording() {
        // JDK 8u202 实测原文。
        let reply = "80867:\nStarted recording 4. No limit (duration/maxsize/maxage) in use.\n";
        assert_eq!(parse_start_notice(reply), StartNotice::Unbounded);
        // 而显式给了 duration 的 21 臂回显是 `(running)` 形态，不含 No limit：
        let bounded = "1852:\nStarted recording 1.\n";
        assert_eq!(parse_start_notice(bounded), StartNotice::Bounded);
    }

    #[test]
    fn a_rejection_from_the_jdk_side_is_not_a_notice_about_limits() {
        // `Could not stop recording` 一类正文里没有 `Started recording`：必须判 Unknown，
        // 不能因为「没有 maxsize 字样」就判成无界（那会把一次失败调用报成一次配置违规）。
        let reply = "79600:\nCould not stop recording \"nope\".\n";
        assert_eq!(parse_start_notice(reply), StartNotice::Unknown);
    }

    #[test]
    fn periodic_events_require_a_period_or_a_threshold() {
        let mut item = plan(PlatformTemplate::CpuAnalysis);
        item.enabled_events = vec!["jdk.ExecutionSample".to_string()];
        let budget = OnlineBudget::default();
        let decision = evaluate(&item, &granted(), &budget, &[], None);
        let PlanDecision::Refused { reasons } = decision else {
            panic!("周期族无 period 无 threshold 必须拒：{decision:?}");
        };
        assert!(
            reasons.iter().any(
                |r| matches!(r, PlanRejection::PeriodicWithoutPeriod { events }
                if events == &["jdk.ExecutionSample"])
            ),
            "{reasons:?}"
        );
        // 补一个阈值即可放行该条（§7.4.3 是「或」关系）。
        item.event_threshold_nanos = Some(20_000_000);
        let after = evaluate(&item, &granted(), &budget, &[], None);
        assert!(
            !matches!(&after, PlanDecision::Refused { reasons } if reasons
                .iter()
                .any(|r| matches!(r, PlanRejection::PeriodicWithoutPeriod { .. }))),
            "阈值已能压住周期族：{after:?}"
        );
    }

    #[test]
    fn gc_triggered_events_are_not_treated_as_periodic() {
        // 反证「名单写成所有事件」：这类事件每次 GC 才产生，强制要求 period 会让 §7.4.3
        // 变成对所有事件的硬性要求。
        let mut item = plan(PlatformTemplate::GcAnalysis);
        item.enabled_events = vec!["jdk.GCHeapSummary".to_string()];
        item.expected_event_rate_per_sec = Some(50);
        let budget = OnlineBudget::default();
        let decision = evaluate(&item, &granted(), &budget, &[], None);
        assert!(
            !matches!(&decision, PlanDecision::Refused { reasons } if reasons
                .iter()
                .any(|r| matches!(r, PlanRejection::PeriodicWithoutPeriod { .. }))),
            "{decision:?}"
        );
    }

    #[test]
    fn full_stack_traces_without_a_rate_estimate_are_refused() {
        let mut item = plan(PlatformTemplate::ThreadAnalysis);
        item.stack_trace = StackTraceSetting::All;
        item.expected_event_rate_per_sec = None;
        let budget = OnlineBudget::default();
        let decision = evaluate(&item, &granted(), &budget, &[], None);
        assert!(
            matches!(&decision, PlanDecision::Refused { reasons } if reasons
                .iter()
                .any(|r| matches!(r, PlanRejection::StackTraceUnassessed))),
            "无数字的自评不算评估：{decision:?}"
        );
    }

    #[test]
    fn an_event_rate_above_the_budget_is_refused_with_both_numbers() {
        let budget = OnlineBudget::default();
        let mut item = plan(PlatformTemplate::LowOverhead);
        item.expected_event_rate_per_sec = Some(budget.max_event_rate_per_sec + 1);
        let decision = evaluate(&item, &granted(), &budget, &[], None);
        let PlanDecision::Refused { reasons } = decision else {
            panic!("超速率必须拒（不静默降频）：{decision:?}");
        };
        let found = reasons
            .iter()
            .find(|r| matches!(r, PlanRejection::EventRateOverBudget { .. }))
            .expect("原因里要有速率项");
        let message = found.message();
        assert!(
            message.contains(&(budget.max_event_rate_per_sec + 1).to_string())
                && message.contains(&budget.max_event_rate_per_sec.to_string()),
            "拒绝必须给数字：{message}"
        );
        let error = found.to_error();
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::ResourceExhausted);
        assert_eq!(
            error.context().diagnostics.get("limit").map(String::as_str),
            Some(budget.max_event_rate_per_sec.to_string().as_str())
        );
    }

    #[test]
    fn grade_o2_without_a_rate_estimate_is_refused_not_silently_admitted() {
        // 「没估」不等于「没超」。静默放行会让一次未评估的高档录制进生产。
        let budget = OnlineBudget::default();
        let item = plan(PlatformTemplate::Default);
        assert!(item.expected_event_rate_per_sec.is_none());
        let decision = evaluate(&item, &granted(), &budget, &[], None);
        assert!(
            matches!(&decision, PlanDecision::Refused { reasons } if reasons
                .iter()
                .any(|r| matches!(r, PlanRejection::EventRateUnknown { grade: OverheadGrade::O2 }))),
            "{decision:?}"
        );
        // O1 档不要求预估：Low Overhead 的存在意义就是「按定义低开销」，强制预估会让
        // 最简单的一档也用不起来。
        let easy = plan(PlatformTemplate::LowOverhead);
        let low = evaluate(&easy, &AuthorizationRef::pending(), &budget, &[], None);
        assert!(low.is_admitted(), "O1 无需预估也无需授权：{low:?}");
    }

    #[test]
    fn a_maxsize_beyond_the_disk_budget_is_a_contradiction_not_a_clamp() {
        let budget = OnlineBudget::default();
        let mut item = plan(PlatformTemplate::LowOverhead);
        item.max_size = Some(mib(512));
        item.disk_budget_bytes = mib(64).as_bytes();
        let decision = evaluate(&item, &AuthorizationRef::pending(), &budget, &[], None);
        assert!(
            matches!(&decision, PlanDecision::Refused { reasons } if reasons
                .iter()
                .any(|r| matches!(r, PlanRejection::DiskBudgetSmallerThanMaxSize { .. }))),
            "预算小于 maxsize 必须拒而不是偷偷调小 maxsize：{decision:?}"
        );
    }

    #[test]
    fn a_custom_template_in_production_needs_authorization() {
        let budget = OnlineBudget::default();
        let mut item = plan(PlatformTemplate::LowOverhead);
        item.settings = SettingsSource::Custom(PathBuf::from("/etc/jpa-min.jfc"));
        let decision = evaluate(&item, &AuthorizationRef::pending(), &budget, &[], None);
        assert!(
            matches!(&decision, PlanDecision::Refused { reasons } if reasons
                .iter()
                .any(|r| matches!(r, PlanRejection::UncontrolledTemplateInProduction))),
            "§7.4.7：{decision:?}"
        );
        // 同一份配置在非生产目标上放行：规范这条限定的是「生产环境」。
        item.production = false;
        let dev = evaluate(&item, &AuthorizationRef::pending(), &budget, &[], None);
        assert!(
            !matches!(&dev, PlanDecision::Refused { reasons } if reasons
                .iter()
                .any(|r| matches!(r, PlanRejection::UncontrolledTemplateInProduction))),
            "{dev:?}"
        );
    }

    #[test]
    fn unsupported_options_are_reported_as_dropped_not_swallowed() {
        // JDK 8 臂没有 `JFR.configure`，且 start 不接受 path-to-gc-roots 一类键；
        // 「本臂不提供」必须逐条回报，否则用户会以为配置已生效（§7.5 末条）。
        let mut item = plan(PlatformTemplate::LowOverhead);
        item.max_age = Some(secs(600));
        let (kept, dropped) = item
            .jcmd_pairs(&["settings", "duration", "maxsize"])
            .expect("内置 settings 无需校验路径");
        assert_eq!(dropped, vec!["maxage"]);
        let keys: Vec<&str> = kept.iter().map(|(key, _)| *key).collect();
        assert_eq!(keys, vec!["settings", "duration", "maxsize"]);
        let duration = kept
            .iter()
            .find(|(key, _)| *key == "duration")
            .map(|(_, value)| value.clone())
            .expect("duration 在列");
        assert_eq!(duration, "60s".to_string());
        // maxsize 用 MiB 而不是 MB（JDK 的 m 后缀是 1024 进制）。
        let size = kept
            .iter()
            .find(|(key, _)| *key == "maxsize")
            .map(|(_, value)| value.clone())
            .expect("maxsize 在列");
        assert_eq!(size, "64m".to_string());
        assert_eq!(mib(64).as_unit(DataUnit::Mebibyte), 64);
    }

    #[test]
    fn a_destination_path_with_whitespace_is_refused() {
        let mut item = plan(PlatformTemplate::LowOverhead);
        item.destination = Some(PathBuf::from("/tmp/my rec.jfr"));
        let error = item
            .jcmd_pairs(&[])
            .expect_err("带空白的路径会被 JVM 拆成两个参数");
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::InvalidInput);
    }

    #[test]
    fn the_change_record_needs_all_seven_spec_items() {
        let now = Timestamp::now();
        let record = ConfigChangeRecord {
            original: "maxsize=64m".to_string(),
            new: "maxsize=250m".to_string(),
            operator: "".to_string(),
            changed_at: now.clone(),
            reason: "用户改档".to_string(),
            authorization: AuthorizationRef::pending(),
            effective_at: now,
        };
        // 七项里缺两项：操作人为空 + 无授权引用。
        assert_eq!(record.missing_items(), vec!["operator", "authorization"]);
        assert_eq!(ConfigChangeRecord::FIELDS.len(), 7);
    }

    #[test]
    fn a_silent_effective_config_change_without_a_record_is_an_error() {
        // JDK 21 补 maxsize=250MB 的正例反证：请求没写上限、生效配置里有上限。
        let error = ConfigChangeRecord::silent_change_error(
            "duration=60s",
            "duration=60s maxsize=250MB",
            None,
        )
        .expect("配置变了却没台账必须报错");
        assert!(error.summary().contains("§7.5"));
        assert_eq!(
            error
                .context()
                .diagnostics
                .get("requested")
                .map(String::as_str),
            Some("duration=60s")
        );
        // 有完整记录即放行。
        let now = Timestamp::now();
        let record = ConfigChangeRecord {
            original: "duration=60s".to_string(),
            new: "duration=60s maxsize=250MB".to_string(),
            operator: "jpa-cli".to_string(),
            changed_at: now.clone(),
            reason: "JDK 默认上限".to_string(),
            authorization: granted(),
            effective_at: now,
        };
        assert!(
            record.missing_items().is_empty(),
            "{:?}",
            record.missing_items()
        );
        assert!(ConfigChangeRecord::silent_change_error(
            "duration=60s",
            "duration=60s maxsize=250MB",
            Some(&record)
        )
        .is_none());
        // 未变更时不得凭空报错（否则每次 start 都要带一条空记录才能过）。
        assert!(
            ConfigChangeRecord::silent_change_error("same", "same", None)
                .is_none()
                .eq(&true)
        );
    }

    #[test]
    fn the_matrix_covers_every_template_exactly_once() {
        let matrix = template_matrix();
        assert_eq!(matrix.len(), PlatformTemplate::ALL.len());
        for template in PlatformTemplate::ALL {
            let row = matrix
                .get(template.label())
                .unwrap_or_else(|| panic!("矩阵漏了 {}", template.label()));
            assert_eq!(row.1, template.settings_source());
            assert_eq!(row.2, template.grade());
        }
        // 三档 settings 都被用到：只用一档就等价于「八模板是假的」。
        let uses_profile = PlatformTemplate::ALL
            .iter()
            .any(|t| matches!(t.settings_source(), SettingsSource::Profile));
        let uses_default = PlatformTemplate::ALL
            .iter()
            .any(|t| matches!(t.settings_source(), SettingsSource::Default));
        assert!(uses_profile && uses_default);
    }

    #[test]
    fn the_twelve_config_fields_are_the_spec_list() {
        // §7.1 列了十二项配置结构；字段少一项就说明有一项没进模型。
        let names = RecordingPlan::config_field_names();
        assert_eq!(names.len(), 12);
        assert_eq!(names[0], "enabled_events");
        assert_eq!(names[11], "memory_budget");
        assert_eq!(names[9], "destination");
    }
}
