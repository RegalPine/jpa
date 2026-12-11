//! 能力探测：对 [`CapabilityKind::ALL`] 16 项**逐个**探测并写 [`CapabilityProfile`]。
//!
//! 规范锚点：`JPA-02-002 §9`（能力档案）、`JPA-ADR-003 D3/D6`（四元组与六类原因）、
//! `JPA-ADR-008`（`SupportGrade` / §16.4 七态标签的投影）、计划 §Stage 5（WP-P7-002）。
//!
//! # 四条不能靠「顺手写一下」绕过的判定纪律
//!
//! 1. **权限失败必须真拿到 `EACCES` 才写 `PermissionDenied`**（`domain::capability` 的
//!    硬约束 + ADR-003 D6）。本机是同 uid 单用户，天然拿不到 EACCES，因此权限类结论
//!    只可能来自**构造面**（用例注入 `Operation not permitted` 文本）。把「跨用户」
//!    「目标不存在」「探针超时」写成 `PermissionDenied` 就是凭空猜权限。
//! 2. **未探测 ≠ 不支持**。`ProbeValue::unprobed()` 的 `(Unknown, OutOfScope)` 与
//!    `(Unavailable, NotSupportedOnPlatform)` 在 §16.4 表里是两行（`NOT_DETECTED` vs
//!    `UNSUPPORTED`），合并它们会让「本轮没做」被读成「目标不具备」。
//! 3. **能力探测必须零副作用**（`JPA-09-004 §16.5` 第 2 条：权限失败要可识别 ⇒
//!    preflight 不得启动进程、不得改目标状态）。因此本模块**只读**：`ManagementAgent
//!    .start_local`、`GC.heap_dump`、`JFR.start`、`JVMTI.agent_load` 一条都不执行，
//!    只从 `jcmd <pid> help` 的命令表判断它们是否存在。用例
//!    [`the_probe_never_issues_a_side_effecting_command`] 反证这条。
//! 4. **退出码不是唯一判据**（本机实测，`.scratch/probe/jcmd-rc-*.txt`）：
//!    - `jcmd <pid> NoSuchCommand` → `rc=1` + `Unknown diagnostic command`；
//!    - `jcmd <pid> JVMTI.agent_load`（JDK 21）→ `rc=1` + `The argument 'library path' is
//!      mandatory.`——**命令存在**，只是缺参数；
//!    - `jcmd <pid> JFR.check`（JDK 8u202）→ `rc=0` + `Java Flight Recorder not enabled.
//!      Use VM.unlock_commercial_features to enable.`——**能力当前不可用**。
//!    只看 `rc` 会把前两者判反、只看 `rc==0` 会把第三者判成可用。
//!
//! # 两处与既有实现/计划的偏离（登记为 D-151 / D-152 / D-153）
//!
//! - **D-151**：目标未开启 GC 日志（`VM.command_line` 无 `-Xloggc` / `-Xlog:gc` /
//!   `-XX:+PrintGC*`）映射为 `(Unavailable, DisabledByTarget)`。六类原因里没有
//!   「目标未配置」这一项，而 `DisabledByTarget` 是唯一同时满足「结构性（重试无意义）」
//!   与「原因是目标侧」的取值；evidence 必须带 `VM.command_line` 原文摘要。
//! - **D-152**：计划 §Stage 6 写「JDK 8u202 无 JFR ⇒ 出 `UNSUPPORTED`」。本机实测
//!   JDK 8u202 的 `jcmd help` **含** `JFR.start/stop/dump/check`，`JFR.check` 返回
//!   `Java Flight Recorder not enabled. Use VM.unlock_commercial_features to enable.`
//!   ——即**命令存在但被商业特性门控**。写成 `UNSUPPORTED`（= 结构性不提供）会被实测
//!   证伪，因此本模块落 `(Unavailable, DisabledByTarget)`，§16.4 标签 `UNAVAILABLE`，
//!   evidence 保留原文。
//! - **D-153**：POC-02 的 `Exec2::looks_attach_disabled()` 把 `attachnotsupported`
//!   一律读成 attach 被禁用。本机实测：**不存在的 PID** 在 JDK 21 上返回
//!   `AttachNotSupportedException: pid: 999999, state is not ready to participate in
//!   attach handshake!`、在 JDK 8 上返回 `java.io.IOException: No such process`。把
//!   「目标已退出」读成「目标禁用 attach」会让可行动建议完全反向（前者重试/换目标，
//!   后者改 JVM 参数），故本模块先判 `TargetGone` 的具体文本，再判 `AttachDisabled`。

use std::path::Path;
use std::time::{Duration as StdDuration, Instant};

use jpa_domain::capability::{
    CapabilityEntry, CapabilityKind, CapabilityProbeSource, CapabilityProfile, CapabilityState,
    ProbeValue, UnavailableReason,
};
use jpa_kernel::{JvmInstanceId, Timestamp};

use crate::discovery::{CommandOutput, CommandRunner, DiscoveryError, ProcFsSource};

/// 探测目标（`pid` 只是寻址句柄，身份在 `jvm_instance_id`）。
#[derive(Debug, Clone)]
pub struct ProbeTarget {
    /// 观测 PID
    pub pid: u32,
    /// JVM 实例身份（未校验时为 `None`，档案仍可生成但不得据此启动采集）
    pub jvm_instance_id: Option<JvmInstanceId>,
    /// 是否在进程**存活期间**探测（ADR-003 D5 硬约束）
    pub probed_while_alive: bool,
}

impl ProbeTarget {
    /// 存活期探测目标。
    #[must_use]
    pub const fn alive(pid: u32, jvm_instance_id: Option<JvmInstanceId>) -> Self {
        Self {
            pid,
            jvm_instance_id,
            probed_while_alive: true,
        }
    }
}

/// JMX 侧实测证据注入点。
///
/// 存在理由：`GcMBean` / `MemoryMBean` / `JmxLocalConnector` 的**直接证据**必须来自真
/// JMX 连接，而架构禁边规定 collector 五兄弟互不可见——本 crate 不得依赖
/// `jpa-collector-jmx` 去代跑。未注入时这三项落 `Inferred`（`PARTIALLY_SUPPORTED`），
/// 既不谎报直接证据，也不写成「未探测」。
pub trait JmxEvidenceSource: Send + Sync {
    /// 本地 JMX 连接器的实测结论。
    fn local_connector(&self) -> Option<ProbeValue<String>>;
    /// GC MBean 的实测结论。
    fn gc_mbean(&self) -> Option<ProbeValue<String>>;
    /// Memory MBean 的实测结论。
    fn memory_mbean(&self) -> Option<ProbeValue<String>>;
}

/// 探测入参。
pub struct CapabilityProbeOptions<'a> {
    /// `jcmd` 路径；`None` = 不提供 Attach 通道（依赖它的项记未探测）
    pub jcmd: Option<&'a Path>,
    /// 单条命令超时
    pub timeout: StdDuration,
    /// JMX 侧实测证据（可选注入）
    pub jmx_evidence: Option<&'a dyn JmxEvidenceSource>,
}

impl<'a> CapabilityProbeOptions<'a> {
    /// 默认入参：3 s 超时、不注入 JMX 证据。
    #[must_use]
    pub fn new(jcmd: Option<&'a Path>) -> Self {
        Self {
            jcmd,
            timeout: StdDuration::from_secs(3),
            jmx_evidence: None,
        }
    }

    /// 注入 JMX 侧实测证据。
    #[must_use]
    pub fn with_jmx_evidence(mut self, source: &'a dyn JmxEvidenceSource) -> Self {
        self.jmx_evidence = Some(source);
        self
    }
}

/// 一次 jcmd 失败的原因分类（比 POC-02 的两态更细，见模块头 D-153）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JcmdFailure {
    /// 目标主动禁用 attach（`-XX:+DisableAttachMechanism` 一类）
    AttachDisabled(String),
    /// 真的拿到权限错误（`EACCES` / `Operation not permitted`）
    PermissionDenied(String),
    /// 该 JVM 不提供这条诊断命令（结构性不提供）
    UnknownCommand(String),
    /// 目标进程已退出 / PID 不存在
    TargetGone(String),
    /// 其它失败
    Other(String),
}

impl JcmdFailure {
    /// 映射到六类原因之一。
    #[must_use]
    pub const fn reason(&self) -> UnavailableReason {
        match self {
            Self::AttachDisabled(_) => UnavailableReason::DisabledByTarget,
            Self::PermissionDenied(_) => UnavailableReason::PermissionDenied,
            Self::UnknownCommand(_) => UnavailableReason::NotSupportedOnPlatform,
            // 目标已退出**不是**能力不可得：探针没测到东西，重试/换目标可能拿到。
            Self::TargetGone(_) | Self::Other(_) => UnavailableReason::ProbeFailed,
        }
    }

    /// 证据原文摘要。
    #[must_use]
    pub fn evidence(&self) -> &str {
        match self {
            Self::AttachDisabled(text)
            | Self::PermissionDenied(text)
            | Self::UnknownCommand(text)
            | Self::TargetGone(text)
            | Self::Other(text) => text,
        }
    }
}

/// 证据摘要上限（避免把整段 stdout 灌进档案与报告）。
const EXCERPT_LIMIT: usize = 200;

/// 把一段输出压成一行摘要。
#[must_use]
pub fn excerpt(text: &str, limit: usize) -> String {
    let flat = text.replace('\n', " ⏎ ");
    let flat = flat.trim();
    if flat.chars().count() <= limit {
        return flat.to_string();
    }
    let head: String = flat.chars().take(limit).collect();
    format!("{head}…（截断，原长 {} 字符）", flat.chars().count())
}

/// 把 jcmd 输出文本分类成失败原因（**顺序即优先级**）。
///
/// 顺序不能调：`TargetGone` 的具体文本必须先于 `AttachDisabled` 判，否则「不存在的
/// PID」会被读成「目标禁用 attach」（D-153）；`PermissionDenied` 必须最先判，因为
/// 权限错误的可行动建议与其它三类完全不同。
#[must_use]
pub fn classify_jcmd_text(text: &str) -> JcmdFailure {
    let lower = text.to_ascii_lowercase();
    let summary = excerpt(text, EXCERPT_LIMIT);
    if lower.contains("eacces")
        || lower.contains("operation not permitted")
        || lower.contains("permission denied")
        || lower.contains("access is denied")
    {
        return JcmdFailure::PermissionDenied(summary);
    }
    if lower.contains("no such process")
        || lower.contains("not ready to participate in attach handshake")
        || lower.contains("process not found")
    {
        return JcmdFailure::TargetGone(summary);
    }
    if lower.contains("disableattachmechanism")
        || lower.contains("attachmechanism")
        || lower.contains("attach not enabled")
        || lower.contains("unable to open socket file")
    {
        return JcmdFailure::AttachDisabled(summary);
    }
    if lower.contains("unknown diagnostic command") {
        return JcmdFailure::UnknownCommand(summary);
    }
    JcmdFailure::Other(summary)
}

/// stdout + stderr 合并文本（jcmd 把 `Unknown diagnostic command` 写在 stdout 里）。
fn combined(output: &CommandOutput) -> String {
    format!("{}{}", output.stdout, output.stderr)
}

/// 失败分类 → 能力记录。
fn entry_from_failure(
    kind: CapabilityKind,
    method: &str,
    failure: &JcmdFailure,
) -> CapabilityEntry {
    CapabilityEntry::blocked(
        kind,
        CapabilityState::Unavailable,
        failure.reason(),
        method,
        failure.evidence().to_string(),
    )
    // 本 crate 的失败分类只来自 `classify_jcmd_text`（jcmd 输出文本），故通道唯一。
    .with_source(CapabilityProbeSource::Jcmd)
}

/// `ProbeValue<String>`（JMX 注入证据）→ 能力记录。
fn entry_from_probe(kind: CapabilityKind, probe: ProbeValue<String>) -> CapabilityEntry {
    match probe.value {
        Some(value) => jmx_channel(CapabilityEntry::available(
            kind,
            probe.state,
            probe.method,
            format!("{value}｜{}", probe.evidence),
        )),
        None => jmx_channel(CapabilityEntry::blocked(
            kind,
            probe.state,
            probe.reason.unwrap_or(UnavailableReason::NotApplicable),
            probe.method,
            probe.evidence,
        )),
    }
}

/// JMX 注入证据的通道标注（`ProbeValue` 只能来自 collector-jmx 那一路）。
fn jmx_channel(entry: CapabilityEntry) -> CapabilityEntry {
    entry.with_source(CapabilityProbeSource::Jmx)
}

/// jcmd 通道的结论标注：本 crate 的能力探针绝大多数走 `jcmd <pid> …`（含
/// `help` 表的在位性判断）。统一走装配函数而不是逐处写字面量：后者会在
/// 新增探针时漏带一个参数，而漏标的行与「本轮未探」在库里同形。
fn jcmd_channel(entry: CapabilityEntry) -> CapabilityEntry {
    entry.with_source(CapabilityProbeSource::Jcmd)
}

/// 宿主外部命令通道（`sysctl` / `nproc` / `docker`）。
fn external_channel(entry: CapabilityEntry) -> CapabilityEntry {
    entry.with_source(CapabilityProbeSource::ExternalCommand)
}

/// `/proc` 通道（Linux 臂）。
fn procfs_channel(entry: CapabilityEntry) -> CapabilityEntry {
    entry.with_source(CapabilityProbeSource::ProcFs)
}

/// 发一次 jcmd，返回 `(method, outcome)`；`jcmd` 缺位时返回 `None`。
fn jcmd_call(
    runner: &dyn CommandRunner,
    options: &CapabilityProbeOptions<'_>,
    pid: u32,
    args: &[&str],
) -> Option<(String, Result<CommandOutput, DiscoveryError>)> {
    let jcmd = options.jcmd?;
    let program = jcmd.to_string_lossy().to_string();
    let pid_text = pid.to_string();
    let mut argv: Vec<&str> = Vec::with_capacity(args.len() + 1);
    argv.push(pid_text.as_str());
    argv.extend_from_slice(args);
    let method = format!("{program} {pid} {}", args.join(" "));
    Some((method, runner.run(&program, &argv, options.timeout)))
}

/// 通用 jcmd 能力判定：成功判据由 `accept` 给出（返回 evidence）。
fn entry_from_jcmd(
    kind: CapabilityKind,
    method: &str,
    outcome: Result<CommandOutput, DiscoveryError>,
    accept: impl FnOnce(&CommandOutput) -> Option<String>,
) -> CapabilityEntry {
    // 下面四条分支（成功 / rc=0 但不满足判据 / 失败分类 / 进程级错误）全部跑在
    // jcmd 通道上，所以通道在**装配点标一次**而不是逐分支标——逐分支标四条
    // 就会漏一条，而漏标的行在 `probe_source` 列上长成 `NOT_PROBED`（假结论）。
    jcmd_channel(match outcome {
        Ok(output) if output.ok() => match accept(&output) {
            Some(evidence) => {
                CapabilityEntry::available(kind, CapabilityState::Verified, method, evidence)
            }
            None => CapabilityEntry::blocked(
                kind,
                CapabilityState::Unavailable,
                UnavailableReason::ProbeFailed,
                method,
                format!(
                    "命令返回 0 但内容不满足成功判据：{}",
                    excerpt(&combined(&output), EXCERPT_LIMIT)
                ),
            ),
        },
        Ok(output) => entry_from_failure(kind, method, &classify_jcmd_text(&combined(&output))),
        Err(err) => jcmd_channel(CapabilityEntry::blocked(
            kind,
            CapabilityState::Unavailable,
            UnavailableReason::ProbeFailed,
            method,
            err.to_string(),
        )),
    })
}

/// `jcmd <pid> help` 的命令表。
struct HelpListing {
    method: String,
    /// 本轮是否**提供**了 jcmd 路径；`false` 时各项必须记「未探测」而不是「探测失败」。
    provided: bool,
    commands: Result<Vec<String>, JcmdFailure>,
}

impl HelpListing {
    /// 某命令是否在表里；`None` = help 本身不可得（**不是**「不在表里」）。
    fn has(&self, command: &str) -> Option<bool> {
        self.commands
            .as_ref()
            .ok()
            .map(|list| list.iter().any(|item| item == command))
    }

    /// 命令表条数（不可得时为 `None`）。
    fn command_count(&self) -> Option<usize> {
        self.commands.as_ref().ok().map(Vec::len)
    }
}

/// 解析 `jcmd <pid> help` 的命令表（首行是 `<pid>:`，随后是命令名）。
#[must_use]
pub fn parse_help_commands(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .filter(|line| !line.ends_with(':'))
        .filter(|line| !line.starts_with("The following commands"))
        .filter(|line| !line.starts_with("For more information"))
        .map(str::to_string)
        .collect()
}

/// 解析 `jcmd <pid> VM.uptime` 的秒数（形如 `<pid>:\n4.843 s`）。
#[must_use]
pub fn parse_uptime_seconds(text: &str) -> Option<f64> {
    text.lines()
        .map(str::trim)
        .find_map(|line| line.strip_suffix(" s")?.trim().parse::<f64>().ok())
}

/// GC 日志相关的 JVM 选项（`VM.command_line` 里出现即视为目标开启了 GC 日志）。
const GC_LOG_FLAGS: [&str; 6] = [
    "-Xloggc",
    "-Xlog:gc",
    "-XX:+PrintGC",
    "-XX:+PrintGCDetails",
    "-XX:+PrintGCTimeStamps",
    "-XX:+UseGCLogFileRotation",
];

/// 命中的 GC 日志选项。
#[must_use]
pub fn gc_log_flags(command_line: &str) -> Vec<&'static str> {
    GC_LOG_FLAGS
        .into_iter()
        .filter(|flag| command_line.contains(flag))
        .collect()
}

/// 对 16 项能力逐个探测，返回完整档案。
///
/// **每项都必有一条记录**：`missing_kinds()` 必须为空——「漏探」与「探了说不知道」
/// 在 §16.4 表里是两行，不能靠少写一行蒙混过去。
#[must_use]
pub fn probe_all(
    runner: &dyn CommandRunner,
    proc_fs: &dyn ProcFsSource,
    options: &CapabilityProbeOptions<'_>,
    target: &ProbeTarget,
) -> CapabilityProfile {
    let mut profile = match target.jvm_instance_id {
        Some(id) => CapabilityProfile::for_instance(id, Some(target.pid)),
        None => CapabilityProfile {
            jvm_instance_id: None,
            pid: Some(target.pid),
            entries: Vec::new(),
            generated_at: None,
        },
    };

    let help = match jcmd_call(runner, options, target.pid, &["help"]) {
        None => HelpListing {
            method: "jcmd <pid> help（未提供 jcmd）".to_string(),
            provided: false,
            commands: Err(JcmdFailure::Other("本轮未提供 jcmd 路径".to_string())),
        },
        Some((method, outcome)) => HelpListing {
            commands: match outcome {
                Ok(output) if output.ok() => Ok(parse_help_commands(&output.stdout)),
                Ok(output) => Err(classify_jcmd_text(&combined(&output))),
                Err(err) => Err(JcmdFailure::Other(err.to_string())),
            },
            method,
            provided: true,
        },
    };

    let entries = vec![
        probe_attach(runner, options, target),
        probe_jcmd_diagnostic_command(&help),
        probe_jfr_control(runner, options, target),
        probe_jfr_stream(),
        probe_jmx_local_connector(&help, options),
        probe_mbean(CapabilityKind::GcMBean, &help, options, MbeanSlot::Gc),
        probe_mbean(
            CapabilityKind::MemoryMBean,
            &help,
            options,
            MbeanSlot::Memory,
        ),
        probe_thread_inspection(runner, options, target),
        probe_system_properties(runner, options, target),
        probe_start_time_precision(runner, options, target),
        probe_host_cpu_capacity(runner, options),
        probe_container_awareness(runner, options),
        probe_heap_dump(&help),
        probe_jvmti_agent(&help),
        probe_proc_fs(proc_fs),
        probe_gc_log(runner, options, target),
    ];

    let now = Timestamp::now();
    for mut entry in entries {
        entry.probed_at = Some(now.clone());
        // `CapabilityEntry::blocked` 的默认值是 `false`（假定「不可得 ⇒ 非存活期探测」），
        // 但本模块的 blocked 记录**全部**是在存活期探到的（ADR-003 D5），必须回填。
        entry.probed_while_alive = target.probed_while_alive;
        profile.entries.push(entry);
    }
    profile.generated_at = Some(now);
    profile
}

/// 档案里缺记录的能力项（必须为空）。
#[must_use]
pub fn missing_kinds(profile: &CapabilityProfile) -> Vec<CapabilityKind> {
    CapabilityKind::ALL
        .into_iter()
        .filter(|kind| profile.get(*kind).is_none())
        .collect()
}

/// 1. Attach：`jcmd <pid> VM.version`。
fn probe_attach(
    runner: &dyn CommandRunner,
    options: &CapabilityProbeOptions<'_>,
    target: &ProbeTarget,
) -> CapabilityEntry {
    let kind = CapabilityKind::Attach;
    let Some((method, outcome)) = jcmd_call(runner, options, target.pid, &["VM.version"]) else {
        return unprobed_entry(kind, "jcmd <pid> VM.version", "本轮未提供 jcmd 路径");
    };
    entry_from_jcmd(kind, &method, outcome, |output| {
        let first = output
            .stdout
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty() && !line.ends_with(':'))?;
        Some(format!("VM.version 返回：{first}"))
    })
}

/// 2. 诊断命令集：`jcmd <pid> help` 的命令表条数。
fn probe_jcmd_diagnostic_command(help: &HelpListing) -> CapabilityEntry {
    let kind = CapabilityKind::JcmdDiagnosticCommand;
    if !help.provided {
        return unprobed_entry(kind, help.method.clone(), "本轮未提供 jcmd 路径");
    }
    match help.command_count() {
        // help 表是 `jcmd <pid> help` 的产物 ⇒ 通道是 jcmd；而下面两个
        // `unprobed_entry` 分支记「没探成」，不得被同一次包装标成 jcmd。
        Some(count) => jcmd_channel(CapabilityEntry::available(
            kind,
            CapabilityState::Verified,
            help.method.clone(),
            format!("help 列出 {count} 条诊断命令"),
        )),
        None => match help.commands.as_ref() {
            Err(failure) => entry_from_failure(kind, &help.method, failure),
            Ok(_) => unprobed_entry(kind, help.method.clone(), "help 不可得"),
        },
    }
}

/// 3. JFR 控制：`jcmd <pid> JFR.check`。
///
/// 判据必须看文本：JDK 8u202 的 `JFR.check` **rc=0** 却返回
/// `Java Flight Recorder not enabled.`（D-152）。
fn probe_jfr_control(
    runner: &dyn CommandRunner,
    options: &CapabilityProbeOptions<'_>,
    target: &ProbeTarget,
) -> CapabilityEntry {
    let kind = CapabilityKind::JfrControl;
    let Some((method, outcome)) = jcmd_call(runner, options, target.pid, &["JFR.check"]) else {
        return unprobed_entry(kind, "jcmd <pid> JFR.check", "本轮未提供 jcmd 路径");
    };
    match outcome {
        Ok(output) if output.ok() => {
            let text = combined(&output);
            let lower = text.to_ascii_lowercase();
            if lower.contains("not enabled") || lower.contains("commercial_features") {
                CapabilityEntry::blocked(
                    kind,
                    CapabilityState::Unavailable,
                    UnavailableReason::DisabledByTarget,
                    method,
                    format!(
                        "命令存在但被特性门控（不得读成结构性不支持，D-152）：{}",
                        excerpt(&text, EXCERPT_LIMIT)
                    ),
                )
                .with_source(CapabilityProbeSource::Jcmd)
            } else {
                CapabilityEntry::available(
                    kind,
                    CapabilityState::Verified,
                    method,
                    format!("JFR.check 返回：{}", excerpt(&text, EXCERPT_LIMIT)),
                )
                .with_source(CapabilityProbeSource::Jcmd)
            }
        }
        Ok(output) => entry_from_failure(kind, &method, &classify_jcmd_text(&combined(&output))),
        Err(err) => jcmd_channel(CapabilityEntry::blocked(
            kind,
            CapabilityState::Unavailable,
            UnavailableReason::ProbeFailed,
            method,
            err.to_string(),
        )),
    }
}

/// 4. JFR 事件流：本 crate 不得依赖 parser-*，故记未探测。
fn probe_jfr_stream() -> CapabilityEntry {
    unprobed_entry(
        CapabilityKind::JfrStream,
        "（无探针：本 crate 不得依赖 parser-*）",
        "JFR chunk 解析属 parser-jfr / collector-jfr（Stage 6）；本 crate 只登记不解析，\
         故记未探测而非不支持",
    )
}

/// 5. 本地 JMX 连接器：注入证据优先，否则看 `help` 表是否含 `ManagementAgent.start_local`。
///
/// **不执行** `start_local`：能力探测必须零副作用（§16.5 第 2 条）。
fn probe_jmx_local_connector(
    help: &HelpListing,
    options: &CapabilityProbeOptions<'_>,
) -> CapabilityEntry {
    let kind = CapabilityKind::JmxLocalConnector;
    if let Some(source) = options.jmx_evidence {
        if let Some(probe) = source.local_connector() {
            return entry_from_probe(kind, probe);
        }
    }
    match help.has("ManagementAgent.start_local") {
        Some(true) => jcmd_channel(CapabilityEntry::available(
            kind,
            CapabilityState::Observed,
            help.method.clone(),
            "help 表含 ManagementAgent.start_local；本探针**不执行** start_local（preflight 必须零副作用）",
        )),
        Some(false) => jcmd_channel(CapabilityEntry::blocked(
            kind,
            CapabilityState::Unavailable,
            UnavailableReason::NotSupportedOnPlatform,
            help.method.clone(),
            "help 表不含 ManagementAgent.start_local：该 JVM 不提供本地管理代理",
        )),
        None => unprobed_entry(
            kind,
            help.method.clone(),
            "help 不可得，无法判断本地管理代理命令是否存在",
        ),
    }
}

/// 6/7. GC 与 Memory MBean：注入证据优先，否则按本地管理代理可启动**推断**。
///
/// 选槽用枚举而不是传方法指针：后者在 `dyn` trait 上会退化成高阶生命周期不匹配的
/// `fn` 项（实测 E0308「one type is more general than the other」），而且枚举让
/// 「两个 MBean 各探各的」在调用处一目了然。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MbeanSlot {
    Gc,
    Memory,
}

fn probe_mbean(
    kind: CapabilityKind,
    help: &HelpListing,
    options: &CapabilityProbeOptions<'_>,
    slot: MbeanSlot,
) -> CapabilityEntry {
    let injected = options.jmx_evidence.and_then(|source| match slot {
        MbeanSlot::Gc => source.gc_mbean(),
        MbeanSlot::Memory => source.memory_mbean(),
    });
    if let Some(probe) = injected {
        return entry_from_probe(kind, probe);
    }
    match help.has("ManagementAgent.start_local") {
        Some(true) => jcmd_channel(CapabilityEntry::available(
            kind,
            CapabilityState::Inferred,
            help.method.clone(),
            "本地管理代理可启动 ⇒ MBean 可读为**推断**；直接证据须由 collector-jmx 的 JMX 臂实测\
             （collector 五兄弟互不可见，本 crate 不得代跑）",
        )),
        Some(false) => jcmd_channel(CapabilityEntry::blocked(
            kind,
            CapabilityState::Unavailable,
            UnavailableReason::NotSupportedOnPlatform,
            help.method.clone(),
            "help 表不含 ManagementAgent.start_local：无法建立本地 JMX 连接",
        )),
        None => unprobed_entry(
            kind,
            help.method.clone(),
            "help 不可得，无法推断 MBean 可读性",
        ),
    }
}

/// 8. 线程信息：`jcmd <pid> Thread.print`（必须含 `Full thread dump` 头）。
fn probe_thread_inspection(
    runner: &dyn CommandRunner,
    options: &CapabilityProbeOptions<'_>,
    target: &ProbeTarget,
) -> CapabilityEntry {
    let kind = CapabilityKind::ThreadInspection;
    let Some((method, outcome)) = jcmd_call(runner, options, target.pid, &["Thread.print"]) else {
        return unprobed_entry(kind, "jcmd <pid> Thread.print", "本轮未提供 jcmd 路径");
    };
    entry_from_jcmd(kind, &method, outcome, |output| {
        output.stdout.contains("Full thread dump").then(|| {
            "含 Full thread dump 头；ownable synchronizers 段只有 jstack -l 通道才产出\
                 （实测 Thread.print 与 Thread.print -l 均为 0 次），见 thread_dump.rs"
                .to_string()
        })
    })
}

/// 9. 系统属性：`jcmd <pid> VM.system_properties`。
fn probe_system_properties(
    runner: &dyn CommandRunner,
    options: &CapabilityProbeOptions<'_>,
    target: &ProbeTarget,
) -> CapabilityEntry {
    let kind = CapabilityKind::SystemPropertyInspection;
    let Some((method, outcome)) = jcmd_call(runner, options, target.pid, &["VM.system_properties"])
    else {
        return unprobed_entry(
            kind,
            "jcmd <pid> VM.system_properties",
            "本轮未提供 jcmd 路径",
        );
    };
    entry_from_jcmd(kind, &method, outcome, |output| {
        let count = output
            .stdout
            .lines()
            .filter(|line| line.contains('='))
            .count();
        (count > 0).then(|| format!("返回 {count} 行系统属性"))
    })
}

/// 10. 启动时刻精度：`jcmd <pid> VM.uptime` + 往返耗时（ADR-003 D2 的不确定半宽）。
fn probe_start_time_precision(
    runner: &dyn CommandRunner,
    options: &CapabilityProbeOptions<'_>,
    target: &ProbeTarget,
) -> CapabilityEntry {
    let kind = CapabilityKind::InstanceStartTimePrecision;
    let Some(jcmd) = options.jcmd else {
        return unprobed_entry(kind, "jcmd <pid> VM.uptime", "本轮未提供 jcmd 路径");
    };
    let program = jcmd.to_string_lossy().to_string();
    let pid_text = target.pid.to_string();
    let method = format!("{program} {} VM.uptime", target.pid);
    let started = Instant::now();
    let outcome = runner.run(&program, &[pid_text.as_str(), "VM.uptime"], options.timeout);
    let roundtrip_ms = started.elapsed().as_millis();
    entry_from_jcmd(kind, &method, outcome, |output| {
        let seconds = parse_uptime_seconds(&output.stdout)?;
        Some(format!(
            "uptime={seconds} s；jcmd 往返 {roundtrip_ms} ms（该值只作身份指纹分量，不用于事件排序）"
        ))
    })
}

/// 11. 宿主 CPU 容量：`sysctl -n hw.ncpu` / `nproc`（**与目标 JVM 无关**，method 不含 pid）。
fn probe_host_cpu_capacity(
    runner: &dyn CommandRunner,
    options: &CapabilityProbeOptions<'_>,
) -> CapabilityEntry {
    let kind = CapabilityKind::HostCpuCapacity;
    for (program, args) in [("sysctl", &["-n", "hw.ncpu"][..]), ("nproc", &[][..])] {
        let method = format!("{program} {}", args.join(" "));
        if let Ok(output) = runner.run(program, args, options.timeout) {
            let text = output.stdout.trim();
            if output.ok() && !text.is_empty() {
                return external_channel(CapabilityEntry::available(
                    kind,
                    CapabilityState::Observed,
                    method,
                    format!("宿主 CPU 容量：{text}"),
                ));
            }
        }
    }
    CapabilityEntry::blocked(
        kind,
        CapabilityState::Unavailable,
        UnavailableReason::NotSupportedOnPlatform,
        "sysctl -n hw.ncpu / nproc",
        "两路都不可得：宿主侧容量读不到（不得读成「目标 JVM 不支持」）",
    )
    .with_source(CapabilityProbeSource::ExternalCommand)
}

/// 12. 容器识别：`docker info`。
///
/// 本机 Docker daemon 未运行 ⇒ `(Unavailable, ServiceNotRunning)`（D-113：计划写的
/// `EnvironmentRestricted` 在代码里不存在）；**既不得标为不支持，也不得跳过**。
fn probe_container_awareness(
    runner: &dyn CommandRunner,
    options: &CapabilityProbeOptions<'_>,
) -> CapabilityEntry {
    let kind = CapabilityKind::ContainerAwareness;
    let method = "docker info --format {{.ServerVersion}}";
    match runner.run(
        "docker",
        &["info", "--format", "{{.ServerVersion}}"],
        options.timeout,
    ) {
        Ok(output) if output.ok() => external_channel(CapabilityEntry::available(
            kind,
            CapabilityState::Observed,
            method,
            format!("容器运行时在线：{}", excerpt(&output.stdout, EXCERPT_LIMIT)),
        )),
        Ok(output) => external_channel(CapabilityEntry::blocked(
            kind,
            CapabilityState::Unavailable,
            UnavailableReason::ServiceNotRunning,
            method,
            format!("docker info 非零退出：{}", output.failure()),
        )),
        Err(err) => external_channel(CapabilityEntry::blocked(
            kind,
            CapabilityState::Unavailable,
            UnavailableReason::ServiceNotRunning,
            method,
            format!("docker 不可用（{err}）：本机未安装或 daemon 未运行；不得读成「不支持容器」"),
        )),
    }
}

/// 13. Heap Dump：`help` 表是否含 `GC.heap_dump`（**不触发**转储；Stage 6 才有四段流程）。
fn probe_heap_dump(help: &HelpListing) -> CapabilityEntry {
    let kind = CapabilityKind::HeapDump;
    match help.has("GC.heap_dump") {
        Some(true) => jcmd_channel(CapabilityEntry::available(
            kind,
            CapabilityState::Observed,
            help.method.clone(),
            "help 表含 GC.heap_dump；本探针**不触发**转储（Stage 6 四段流程含授权与资源评估）",
        )),
        Some(false) => jcmd_channel(CapabilityEntry::blocked(
            kind,
            CapabilityState::Unavailable,
            UnavailableReason::NotSupportedOnPlatform,
            help.method.clone(),
            "help 表不含 GC.heap_dump：该 JVM 不提供堆转储命令",
        )),
        None => unprobed_entry(kind, help.method.clone(), "help 不可得，无法判断堆转储命令"),
    }
}

/// 14. JVMTI Agent：记未探测，但把 `help` 表事实写进证据。
///
/// 不能判 `Unsupported`：装载 agent 有**两条**路径——诊断命令 `JVMTI.agent_load`
/// （JDK 9+）与 Attach API `loadAgent`（JDK 6+ 通用）。只探一条就把「另一条可用」
/// 读成「不支持」是造假；真正装载属 Stage 7。
fn probe_jvmti_agent(help: &HelpListing) -> CapabilityEntry {
    let hint = match help.has("JVMTI.agent_load") {
        Some(true) => "help 表含 JVMTI.agent_load（诊断命令路径可用）",
        Some(false) => "help 表不含 JVMTI.agent_load（该 JDK 需走 Attach API loadAgent）",
        None => "help 不可得，无法判断诊断命令路径",
    };
    unprobed_entry(
        CapabilityKind::JvmtiAgent,
        format!("{}（仅作路径提示，未装载任何 agent）", help.method),
        format!(
            "{hint}；装载 agent 有两条路径（诊断命令 JVMTI.agent_load 与 Attach API loadAgent），\
             真正装载属 Stage 7 diagnostics/agent-jvmti，本轮不执行"
        ),
    )
}

/// 15. `/proc` 语义：结构性不存在时记 `NotSupportedOnPlatform`（**不是**「该 JVM 不支持」）。
fn probe_proc_fs(proc_fs: &dyn ProcFsSource) -> CapabilityEntry {
    let kind = CapabilityKind::ProcFsInspection;
    match proc_fs.list_pids() {
        Some(pids) => procfs_channel(CapabilityEntry::available(
            kind,
            CapabilityState::Observed,
            "/proc",
            format!("列出 {} 个数字目录", pids.len()),
        )),
        None => procfs_channel(CapabilityEntry::blocked(
            kind,
            CapabilityState::Unavailable,
            UnavailableReason::NotSupportedOnPlatform,
            "/proc",
            "本平台无 /proc（macOS 实测）：字段保留，不得标为该 JVM 不支持",
        )),
    }
}

/// 16. GC 日志：`VM.command_line` 是否含 GC 日志选项（D-151）。
fn probe_gc_log(
    runner: &dyn CommandRunner,
    options: &CapabilityProbeOptions<'_>,
    target: &ProbeTarget,
) -> CapabilityEntry {
    let kind = CapabilityKind::GcLog;
    let Some((method, outcome)) = jcmd_call(runner, options, target.pid, &["VM.command_line"])
    else {
        return unprobed_entry(kind, "jcmd <pid> VM.command_line", "本轮未提供 jcmd 路径");
    };
    match outcome {
        Ok(output) if output.ok() => {
            let flags = gc_log_flags(&output.stdout);
            if flags.is_empty() {
                CapabilityEntry::blocked(
                    kind,
                    CapabilityState::Unavailable,
                    UnavailableReason::DisabledByTarget,
                    method,
                    format!(
                        "目标未开启 GC 日志（VM.command_line 无 GC 日志选项，D-151）：{}",
                        excerpt(&output.stdout, EXCERPT_LIMIT)
                    ),
                )
                .with_source(CapabilityProbeSource::Jcmd)
            } else {
                CapabilityEntry::available(
                    kind,
                    CapabilityState::Observed,
                    method,
                    format!("VM.command_line 命中 GC 日志选项：{}", flags.join(" / ")),
                )
                .with_source(CapabilityProbeSource::Jcmd)
            }
        }
        Ok(output) => entry_from_failure(kind, &method, &classify_jcmd_text(&combined(&output))),
        Err(err) => jcmd_channel(CapabilityEntry::blocked(
            kind,
            CapabilityState::Unavailable,
            UnavailableReason::ProbeFailed,
            method,
            err.to_string(),
        )),
    }
}

/// 未探测条目（`(Unknown, OutOfScope)` ⇒ §16.4 标签 `NOT_DETECTED`）。
fn unprobed_entry(
    kind: CapabilityKind,
    method: impl Into<String>,
    evidence: impl Into<String>,
) -> CapabilityEntry {
    CapabilityEntry::blocked(
        kind,
        CapabilityState::Unknown,
        UnavailableReason::OutOfScope,
        method,
        evidence,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::ScriptedRunner;

    const JCMD: &str = "/usr/bin/jcmd";
    const PID: u32 = 4242;

    /// 假 `/proc`：默认 `None`（模拟 macOS）。
    #[derive(Default)]
    struct FakeProcFs {
        pids: Option<Vec<u32>>,
    }

    impl ProcFsSource for FakeProcFs {
        fn list_pids(&self) -> Option<Vec<u32>> {
            self.pids.clone()
        }

        fn read_cmdline(&self, _pid: u32) -> Option<String> {
            None
        }

        fn read_exe(&self, _pid: u32) -> Option<String> {
            None
        }
    }

    /// JMX 证据注入桩。
    struct InjectedJmx {
        state: CapabilityState,
    }

    impl JmxEvidenceSource for InjectedJmx {
        fn local_connector(&self) -> Option<ProbeValue<String>> {
            Some(ProbeValue::new(
                "service:jmx:local://".to_string(),
                self.state,
                "collector-jmx JMX 臂",
                "实测连上",
            ))
        }

        fn gc_mbean(&self) -> Option<ProbeValue<String>> {
            Some(ProbeValue::new(
                "java.lang:type=GarbageCollector".to_string(),
                self.state,
                "collector-jmx JMX 臂",
                "读到 CollectionCount",
            ))
        }

        fn memory_mbean(&self) -> Option<ProbeValue<String>> {
            Some(ProbeValue::new(
                "java.lang:type=Memory".to_string(),
                self.state,
                "collector-jmx JMX 臂",
                "读到 HeapMemoryUsage",
            ))
        }
    }

    fn options<'a>(jcmd: Option<&'a Path>) -> CapabilityProbeOptions<'a> {
        let mut options = CapabilityProbeOptions::new(jcmd);
        options.timeout = StdDuration::from_millis(500);
        options
    }

    fn target() -> ProbeTarget {
        ProbeTarget::alive(PID, Some(JvmInstanceId::new()))
    }

    /// JDK 21 形状的完整脚本（命令表取实测 `.scratch/probe/jcmd-probe-jdk21.txt`）。
    fn full_runner() -> ScriptedRunner {
        let runner = ScriptedRunner::default();
        runner.ok(
            JCMD,
            &[&PID.to_string(), "VM.version"],
            "4242:\nOpenJDK 64-Bit Server VM version 21.0.13.1+2-LTS\n",
        );
        runner.ok(
            JCMD,
            &[&PID.to_string(), "help"],
            "4242:\nThe following commands are available:\nJFR.check\nJVMTI.agent_load\n\
             ManagementAgent.start_local
Thread.print
VM.command_line
VM.system_properties
\
             VM.uptime
VM.version
GC.heap_dump
help
",
        );
        runner.ok(
            JCMD,
            &[&PID.to_string(), "JFR.check"],
            "4242:\nNo available recordings.\n",
        );
        runner.ok(
            JCMD,
            &[&PID.to_string(), "Thread.print"],
            "4242:\n2026-12-04 17:35:04\nFull thread dump OpenJDK 64-Bit Server VM\n",
        );
        runner.ok(
            JCMD,
            &[&PID.to_string(), "VM.system_properties"],
            "4242:\n#Fri Dec 04 17:35:04 CST 2026\nfile.encoding=UTF-8\n",
        );
        runner.ok(JCMD, &[&PID.to_string(), "VM.uptime"], "4242:\n4.843 s\n");
        runner.ok(
            JCMD,
            &[&PID.to_string(), "VM.command_line"],
            "4242:\nVM Arguments:\njava_command: OnlineTarget 60000\nLauncher Type: SUN_STANDARD\n",
        );
        runner.ok("sysctl", &["-n", "hw.ncpu"], "8\n");
        runner.error(
            "docker",
            &["info", "--format", "{{.ServerVersion}}"],
            "No such file or directory",
        );
        runner
    }

    fn probe(runner: &ScriptedRunner) -> CapabilityProfile {
        let proc_fs = FakeProcFs::default();
        probe_all(runner, &proc_fs, &options(Some(Path::new(JCMD))), &target())
    }

    #[test]
    fn every_one_of_the_sixteen_capabilities_gets_an_entry() {
        let profile = probe(&full_runner());
        assert_eq!(profile.entries.len(), 16);
        assert!(
            missing_kinds(&profile).is_empty(),
            "缺记录：{:?}",
            missing_kinds(&profile)
        );
        for kind in CapabilityKind::ALL {
            let entry = profile.get(kind).expect("每项都必须有记录");
            assert!(!entry.method.is_empty(), "{kind:?} 缺 method");
            assert!(!entry.evidence.is_empty(), "{kind:?} 缺 evidence");
        }
    }

    #[test]
    fn the_poc02_baseline_has_no_gap_once_all_sixteen_are_probed() {
        let profile = probe(&full_runner());
        assert!(
            profile.missing_poc02_baseline().is_empty(),
            "POC-02 九项基线缺：{:?}",
            profile.missing_poc02_baseline()
        );
    }

    #[test]
    fn blocked_entries_still_record_that_the_probe_ran_while_alive() {
        // ADR-003 D5：`CapabilityEntry::blocked` 的默认值是 false，但本模块的 blocked
        // 记录全部是存活期探到的，必须回填。
        let profile = probe(&full_runner());
        let container = profile
            .get(CapabilityKind::ContainerAwareness)
            .expect("容器项");
        assert_eq!(container.state, CapabilityState::Unavailable);
        assert!(container.probed_while_alive);
        assert!(profile.entries.iter().all(|entry| entry.probed_while_alive));
        assert!(profile.generated_at.is_some());
    }

    #[test]
    fn the_probe_never_issues_a_side_effecting_command() {
        // §16.5 第 2 条：能力探测必须零副作用。
        let runner = full_runner();
        let _ = probe(&runner);
        for call in runner.calls() {
            for forbidden in [
                "start_local",
                "heap_dump",
                "JFR.start",
                "JFR.dump",
                "agent_load",
                "GC.run",
                "ManagementAgent.start ",
            ] {
                assert!(
                    !call.contains(forbidden),
                    "能力探测不得执行有副作用的命令：{call}"
                );
            }
        }
    }

    #[test]
    fn a_commercial_feature_gate_is_disabled_by_target_not_unsupported() {
        // D-152：JDK 8u202 的 JFR.check rc=0 但返回 "not enabled"。
        let runner = ScriptedRunner::default();
        runner.ok(JCMD, &[&PID.to_string(), "JFR.check"], "4242:\nJava Flight Recorder not enabled.\n\nUse VM.unlock_commercial_features to enable.\n");
        let proc_fs = FakeProcFs::default();
        let profile = probe_all(
            &runner,
            &proc_fs,
            &options(Some(Path::new(JCMD))),
            &target(),
        );
        let entry = profile.get(CapabilityKind::JfrControl).expect("JFR 项");
        assert_eq!(entry.state, CapabilityState::Unavailable);
        assert_eq!(entry.reason, Some(UnavailableReason::DisabledByTarget));
        assert_eq!(entry.report_label().label(), "UNAVAILABLE");
        assert_ne!(entry.report_label().label(), "UNSUPPORTED");
        assert!(entry.evidence.contains("unlock_commercial_features"));
    }

    #[test]
    fn an_unknown_diagnostic_command_is_structurally_unsupported_with_the_real_string() {
        let runner = ScriptedRunner::default();
        runner.fail(
            JCMD,
            &[&PID.to_string(), "JFR.check"],
            "java.lang.IllegalArgumentException: Unknown diagnostic command",
        );
        let proc_fs = FakeProcFs::default();
        let profile = probe_all(
            &runner,
            &proc_fs,
            &options(Some(Path::new(JCMD))),
            &target(),
        );
        let entry = profile.get(CapabilityKind::JfrControl).expect("JFR 项");
        assert_eq!(
            entry.reason,
            Some(UnavailableReason::NotSupportedOnPlatform)
        );
        assert_eq!(entry.report_label().label(), "UNSUPPORTED");
        assert!(entry.evidence.contains("Unknown diagnostic command"));
    }

    #[test]
    fn permission_denied_requires_a_real_permission_error() {
        // 真拿到权限错误 ⇒ PermissionDenied。
        assert_eq!(
            classify_jcmd_text("java.io.IOException: Operation not permitted").reason(),
            UnavailableReason::PermissionDenied
        );
        // 目标不存在**不是**权限问题。
        assert_eq!(
            classify_jcmd_text("java.io.IOException: No such process").reason(),
            UnavailableReason::ProbeFailed
        );
        // JDK 21 对不存在 PID 的原文（D-153）。
        assert_eq!(
            classify_jcmd_text(
                "com.sun.tools.attach.AttachNotSupportedException: pid: 999999, \
                 state is not ready to participate in attach handshake!"
            )
            .reason(),
            UnavailableReason::ProbeFailed
        );
        // attach 被禁用才是 DisabledByTarget。
        assert_eq!(
            classify_jcmd_text("Unable to open socket file: target process not responding")
                .reason(),
            UnavailableReason::DisabledByTarget
        );
    }

    #[test]
    fn an_unprobed_capability_is_never_read_as_unsupported() {
        let profile = probe(&full_runner());
        for kind in [CapabilityKind::JfrStream, CapabilityKind::JvmtiAgent] {
            let entry = profile.get(kind).expect("未探测项也要有记录");
            assert_eq!(entry.state, CapabilityState::Unknown);
            assert_eq!(entry.reason, Some(UnavailableReason::OutOfScope));
            assert_eq!(
                entry.support_grade(),
                jpa_domain::capability::SupportGrade::Unknown
            );
            assert_eq!(entry.report_label().label(), "NOT_DETECTED");
            assert_eq!(profile.availability(kind), None);
        }
    }

    #[test]
    fn the_jvmti_entry_records_both_agent_paths() {
        let profile = probe(&full_runner());
        let entry = profile.get(CapabilityKind::JvmtiAgent).expect("JVMTI 项");
        assert!(entry.evidence.contains("JVMTI.agent_load"));
        assert!(entry.evidence.contains("loadAgent"));
    }

    #[test]
    fn jmx_capabilities_are_inferred_when_no_evidence_is_injected() {
        let profile = probe(&full_runner());
        for kind in [CapabilityKind::GcMBean, CapabilityKind::MemoryMBean] {
            let entry = profile.get(kind).expect("MBean 项");
            assert_eq!(entry.state, CapabilityState::Inferred);
            assert_eq!(
                entry.support_grade(),
                jpa_domain::capability::SupportGrade::PartiallySupported
            );
            assert!(entry.evidence.contains("推断"));
        }
    }

    #[test]
    fn injected_jmx_evidence_is_used_verbatim() {
        let runner = full_runner();
        let proc_fs = FakeProcFs::default();
        let source = InjectedJmx {
            state: CapabilityState::Verified,
        };
        let options = options(Some(Path::new(JCMD))).with_jmx_evidence(&source);
        let profile = probe_all(&runner, &proc_fs, &options, &target());
        for kind in [
            CapabilityKind::JmxLocalConnector,
            CapabilityKind::GcMBean,
            CapabilityKind::MemoryMBean,
        ] {
            let entry = profile.get(kind).expect("JMX 项");
            assert_eq!(entry.state, CapabilityState::Verified);
            assert_eq!(entry.method, "collector-jmx JMX 臂");
            assert_eq!(entry.support_grade().label(), "SUPPORTED");
        }
    }

    #[test]
    fn a_local_connector_command_is_observed_but_never_started() {
        let profile = probe(&full_runner());
        let entry = profile
            .get(CapabilityKind::JmxLocalConnector)
            .expect("连接器项");
        assert_eq!(entry.state, CapabilityState::Observed);
        assert!(entry.evidence.contains("不执行"));
    }

    #[test]
    fn container_awareness_is_service_not_running_when_docker_is_absent() {
        let profile = probe(&full_runner());
        let entry = profile
            .get(CapabilityKind::ContainerAwareness)
            .expect("容器项");
        assert_eq!(entry.state, CapabilityState::Unavailable);
        assert_eq!(entry.reason, Some(UnavailableReason::ServiceNotRunning));
        assert_ne!(entry.report_label().label(), "UNSUPPORTED");
        assert!(entry.evidence.contains("不得读成"));
    }

    #[test]
    fn proc_fs_absence_is_a_platform_fact_not_a_jvm_verdict() {
        let profile = probe(&full_runner());
        let entry = profile
            .get(CapabilityKind::ProcFsInspection)
            .expect("/proc 项");
        assert_eq!(
            entry.reason,
            Some(UnavailableReason::NotSupportedOnPlatform)
        );
        assert!(entry.evidence.contains("不得标为该 JVM 不支持"));

        let present = FakeProcFs {
            pids: Some(vec![1, 2, 3]),
        };
        let runner = full_runner();
        let profile = probe_all(
            &runner,
            &present,
            &options(Some(Path::new(JCMD))),
            &target(),
        );
        assert_eq!(
            profile
                .get(CapabilityKind::ProcFsInspection)
                .expect("/proc 项")
                .state,
            CapabilityState::Observed
        );
    }

    #[test]
    fn host_cpu_capacity_does_not_depend_on_the_target_pid() {
        let runner = full_runner();
        let profile = probe(&runner);
        let entry = profile
            .get(CapabilityKind::HostCpuCapacity)
            .expect("宿主 CPU 项");
        assert_eq!(entry.state, CapabilityState::Observed);
        assert!(
            !entry.method.contains(&PID.to_string()),
            "宿主侧探针的 method 不得含目标 PID：{}",
            entry.method
        );
    }

    #[test]
    fn gc_log_is_disabled_by_target_without_gc_flags() {
        let profile = probe(&full_runner());
        let entry = profile.get(CapabilityKind::GcLog).expect("GC 日志项");
        assert_eq!(entry.state, CapabilityState::Unavailable);
        assert_eq!(entry.reason, Some(UnavailableReason::DisabledByTarget));
        assert!(entry.evidence.contains("VM.command_line"));
    }

    #[test]
    fn gc_log_is_observed_when_the_command_line_enables_it() {
        let runner = ScriptedRunner::default();
        runner.ok(
            JCMD,
            &[&PID.to_string(), "VM.command_line"],
            "4242:\nVM Arguments:\njvm_args: -Xloggc:/tmp/gc.log\n",
        );
        let proc_fs = FakeProcFs::default();
        let profile = probe_all(
            &runner,
            &proc_fs,
            &options(Some(Path::new(JCMD))),
            &target(),
        );
        let entry = profile.get(CapabilityKind::GcLog).expect("GC 日志项");
        assert_eq!(entry.state, CapabilityState::Observed);
        assert!(entry.evidence.contains("-Xloggc"));
    }

    #[test]
    fn a_missing_jcmd_path_leaves_attach_dependent_items_unprobed() {
        let runner = ScriptedRunner::default();
        let proc_fs = FakeProcFs::default();
        let profile = probe_all(&runner, &proc_fs, &options(None), &target());
        assert!(missing_kinds(&profile).is_empty());
        for kind in [
            CapabilityKind::Attach,
            CapabilityKind::JcmdDiagnosticCommand,
            CapabilityKind::JfrControl,
            CapabilityKind::ThreadInspection,
        ] {
            let entry = profile.get(kind).expect("记录");
            assert_eq!(entry.state, CapabilityState::Unknown, "{kind:?}");
            assert_eq!(
                entry.reason,
                Some(UnavailableReason::OutOfScope),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn help_parsing_keeps_only_command_names() {
        let commands = parse_help_commands(
            "4242:\nThe following commands are available:\nJFR.check\nVM.uptime\n\n\
             For more information about a specific command use 'help <command>'.\n",
        );
        assert_eq!(commands, vec!["JFR.check", "VM.uptime"]);
        assert_eq!(parse_uptime_seconds("4242:\n4.843 s\n"), Some(4.843));
        assert_eq!(parse_uptime_seconds("4242:\nno uptime here"), None);
    }

    #[test]
    fn the_excerpt_never_blows_up_the_evidence() {
        let long = "x".repeat(500);
        let short = excerpt(&long, 50);
        assert!(short.chars().count() < 120);
        assert!(short.contains("截断"));
        assert_eq!(excerpt("abc", 50), "abc");
    }

    #[test]
    fn a_pid_only_target_still_yields_a_profile_without_an_identity() {
        // 档案可以生成，但身份缺位必须如实保留（不得编造一个 JvmInstanceId）。
        let runner = full_runner();
        let proc_fs = FakeProcFs::default();
        let target = ProbeTarget::alive(PID, None);
        let profile = probe_all(&runner, &proc_fs, &options(Some(Path::new(JCMD))), &target);
        assert!(profile.jvm_instance_id.is_none());
        assert_eq!(profile.pid, Some(PID));
        assert!(missing_kinds(&profile).is_empty());
    }

    #[test]
    fn uptime_probe_records_the_roundtrip_half_width() {
        // ADR-003 D2：毫秒级启动时刻的不确定半宽 = jcmd 往返耗时。
        let profile = probe(&full_runner());
        let entry = profile
            .get(CapabilityKind::InstanceStartTimePrecision)
            .expect("启动时刻项");
        assert_eq!(entry.state, CapabilityState::Verified);
        assert!(entry.evidence.contains("uptime="));
        assert!(entry.evidence.contains("往返"));
    }

    #[test]
    fn the_command_count_is_evidence_not_a_bare_bool() {
        let profile = probe(&full_runner());
        let entry = profile
            .get(CapabilityKind::JcmdDiagnosticCommand)
            .expect("诊断命令项");
        assert_eq!(entry.state, CapabilityState::Verified);
        assert!(entry.evidence.contains("10 条"));
    }

    #[test]
    fn heap_dump_is_observed_from_the_command_table_and_never_triggered() {
        let profile = probe(&full_runner());
        let entry = profile.get(CapabilityKind::HeapDump).expect("堆转储项");
        assert_eq!(entry.state, CapabilityState::Observed);
        assert!(entry.evidence.contains("不触发"));
    }

    #[test]
    fn thread_inspection_requires_a_real_dump_header() {
        let runner = ScriptedRunner::default();
        runner.ok(
            JCMD,
            &[&PID.to_string(), "Thread.print"],
            "4242:\n(empty)\n",
        );
        let proc_fs = FakeProcFs::default();
        let profile = probe_all(
            &runner,
            &proc_fs,
            &options(Some(Path::new(JCMD))),
            &target(),
        );
        let entry = profile
            .get(CapabilityKind::ThreadInspection)
            .expect("线程项");
        assert_eq!(entry.state, CapabilityState::Unavailable);
        assert_eq!(entry.reason, Some(UnavailableReason::ProbeFailed));
    }

    #[test]
    fn the_jvm_version_probe_is_actually_issued() {
        // 反证「探针写了但没人调」。
        let runner = full_runner();
        let _ = probe(&runner);
        assert!(
            runner
                .calls()
                .iter()
                .any(|call| call == &format!("{JCMD} {PID} VM.version")),
            "实得 {:?}",
            runner.calls()
        );
    }

    #[test]
    fn a_system_properties_probe_that_returns_nothing_is_a_probe_failure() {
        let runner = ScriptedRunner::default();
        runner.ok(JCMD, &[&PID.to_string(), "VM.system_properties"], "4242:\n");
        let proc_fs = FakeProcFs::default();
        let profile = probe_all(
            &runner,
            &proc_fs,
            &options(Some(Path::new(JCMD))),
            &target(),
        );
        let entry = profile
            .get(CapabilityKind::SystemPropertyInspection)
            .expect("系统属性项");
        assert_eq!(entry.reason, Some(UnavailableReason::ProbeFailed));
    }

    #[test]
    fn the_fake_proc_fs_implements_the_whole_trait_surface() {
        // 钉住 trait 面：新增方法时这条会提醒补实现。
        let proc_fs = FakeProcFs::default();
        assert!(proc_fs.list_pids().is_none());
        assert!(proc_fs.read_cmdline(1).is_none());
        assert!(proc_fs.read_exe(1).is_none());
    }

    #[test]
    fn every_probe_declares_the_channel_it_actually_used() {
        // 计划 §Stage 5「写 `capability_profile`」的下半场：`probe_source` 列必须
        // 有真实写方。只有两项按设计不跑探针（JFR 事件流本 crate 不解析、
        // JVMTI 装载属 Stage 7），其余 14 项必须带上自己走过的那一路。
        let profile = probe(&full_runner());
        let unprobed: Vec<CapabilityKind> = profile
            .entries
            .iter()
            .filter(|entry| !entry.source.is_probe())
            .map(|entry| entry.kind)
            .collect();
        assert_eq!(
            unprobed,
            vec![CapabilityKind::JfrStream, CapabilityKind::JvmtiAgent],
            "未标通道的项必须只有这两个设计缺口，多出一个就是漏标"
        );
        for (kind, source) in [
            (CapabilityKind::Attach, CapabilityProbeSource::Jcmd),
            (
                CapabilityKind::JcmdDiagnosticCommand,
                CapabilityProbeSource::Jcmd,
            ),
            (CapabilityKind::JfrControl, CapabilityProbeSource::Jcmd),
            (
                CapabilityKind::ThreadInspection,
                CapabilityProbeSource::Jcmd,
            ),
            (
                CapabilityKind::SystemPropertyInspection,
                CapabilityProbeSource::Jcmd,
            ),
            (
                CapabilityKind::InstanceStartTimePrecision,
                CapabilityProbeSource::Jcmd,
            ),
            (CapabilityKind::HeapDump, CapabilityProbeSource::Jcmd),
            // 本轮没有注入 JMX 证据，三项只能从 `jcmd help` 表推得。
            (
                CapabilityKind::JmxLocalConnector,
                CapabilityProbeSource::Jcmd,
            ),
            (CapabilityKind::GcMBean, CapabilityProbeSource::Jcmd),
            (CapabilityKind::MemoryMBean, CapabilityProbeSource::Jcmd),
            (
                CapabilityKind::HostCpuCapacity,
                CapabilityProbeSource::ExternalCommand,
            ),
            (
                CapabilityKind::ContainerAwareness,
                CapabilityProbeSource::ExternalCommand,
            ),
            (
                CapabilityKind::ProcFsInspection,
                CapabilityProbeSource::ProcFs,
            ),
            (CapabilityKind::GcLog, CapabilityProbeSource::Jcmd),
        ] {
            let entry = profile.get(kind).expect("每项都应有记录");
            assert_eq!(entry.source, source, "{kind:?} 的通道标注不对");
        }
    }

    #[test]
    fn injected_jmx_evidence_switches_the_channel_but_not_the_others() {
        // 反验「按 kind 填一张通道表」的做法：同一个 kind 在注入证据下走的是 JMX，
        // 在没有注入证据时走的是 jcmd help——通道是实测事实，不是能力的属性。
        let source = InjectedJmx {
            state: CapabilityState::Observed,
        };
        let runner = full_runner();
        let proc_fs = FakeProcFs::default();
        let profile = probe_all(
            &runner,
            &proc_fs,
            &options(Some(Path::new(JCMD))).with_jmx_evidence(&source),
            &target(),
        );
        for kind in [
            CapabilityKind::JmxLocalConnector,
            CapabilityKind::GcMBean,
            CapabilityKind::MemoryMBean,
        ] {
            assert_eq!(
                profile.get(kind).expect("注入项").source,
                CapabilityProbeSource::Jmx,
                "{kind:?} 应由注入证据定通道"
            );
        }
        assert_eq!(
            profile
                .get(CapabilityKind::Attach)
                .expect("Attach 项")
                .source,
            CapabilityProbeSource::Jcmd,
            "注入 JMX 证据不得把其他项的通道一并改掉"
        );
    }

    #[test]
    fn the_profile_expands_into_one_row_per_probed_capability() {
        // `rows()` 是落库入口（D-119 把 `capability_profile` 的映射挂在 Stage 5）：
        // 16 行、主键唯一、支持度从 entry 现算而不是取字段（ADR-008 I1）。
        let profile = probe(&full_runner());
        let rows = profile.rows();
        assert_eq!(rows.len(), CapabilityKind::ALL.len());
        let mut ids: Vec<String> = rows.iter().map(|row| row.row_id_for()).collect();
        let before = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(before, ids.len(), "行主键重复会把上一轮探测直接掉");
        for row in &rows {
            assert_eq!(
                row.support_grade(),
                row.entry.support_grade(),
                "行上的支持度必须等于 entry 的投影（I1：不得有第二套等级）"
            );
        }
        assert_eq!(rows[0].profile_id, profile.profile_id());
        assert_eq!(rows[0].observed_pid, Some(PID));
    }
}
