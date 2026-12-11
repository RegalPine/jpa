//! JVM 进程发现：多路枚举 + 候选识别 + 分歧披露。
//!
//! 规范锚点：`JPA-03-004 §3.1`（发现目标）/ `§3.2`（多层发现机制）/ `§3.3`（候选识别：
//! **不能仅根据进程名称包含 `java` 就认定为 JVM**）、`JPA-ADR-003 D4`（发现层多来源：
//! 命中差必须呈现，**不是静默取并集**；来源之间结论不一致时输出 `CONFLICTED`，不做静默
//! 择一）、`D6`（不确定原因分类）。
//!
//! # 为什么多路不是「防御性冗余」
//!
//! POC-02 实测：`ps` 命中 3/3，`jcmd -l` 命中 2/3——**看不到禁用 attach 的实例**。
//! 也就是说「只走 Attach API List」会漏掉 `-XX:+DisableAttachMechanism` 的目标，而那正是
//! 最需要被诊断的一类（用户往往正是因为 attach 不上才来排查）。因此命中差必须**呈现**，
//! 不能取并集了事：取并集会把「这个 JVM 禁用了 attach」这条可行动信息抹掉。
//!
//! # 三条不能靠「顺手写一下」绕过的判定纪律
//!
//! 1. **进程名含 `java` 只是候选，不是结论**。`§3.3` 的原话是「不能仅根据进程名称包含
//!    `java` 就认定为 JVM」。本模块把这类进程判成 [`JvmCandidateVerdict::Undetermined`]
//!    并**照常列出**（用户要看得到它），只有拿到 JVM 侧证据（`jcmd -l` 列出 / `VM.version`
//!    成功 / 命令行含 JVM 专有选项）才升级为 [`JvmCandidateVerdict::Confirmed`]。
//! 2. **`jcmd` 失败不是「不是 JVM」的证据**。POC-02 的 B 场景里 `VM.uptime` 返回
//!    `UNKNOWN / DISABLED_BY_TARGET`，**未被写成「无此概念」**。本模块因此只有
//!    「可执行文件不是 java 且无 JVM 标记且不在 `jcmd -l` 里」才判 `Rejected`。
//! 3. **跨用户不是 `PermissionDenied`**。ADR-003 D6 的原话是「跨用户 attach 本轮未实测，
//!    若写成 `PERMISSION_DENIED` 就是凭空猜权限」。本模块在 uid 不同时一律给
//!    [`AccessVerdict::Unknown`]，只有真拿到 `EACCES` 才允许写 `Denied`。
//!
//! # 可测面
//!
//! 枚举全部经 [`CommandRunner`] 与 [`ProcFsSource`] 两个 trait 出去，因此 **CI 无 `ps`、
//! 无 JDK、无 `/proc` 也必须全绿**——这与 `collector-jmx` 的 `BridgeTransport` 同一纪律：
//! 真进程问题单独一组用例，编排逻辑用假源跑完。

use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration as StdDuration, Instant};

use jpa_domain::capability::{CapabilityState, ProbeValue, UnavailableReason};

use crate::identity::AccessVerdict;

/// 一次外部命令的输出。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    /// 退出码；被信号杀死时为 `None`
    pub status: Option<i32>,
    /// 标准输出
    pub stdout: String,
    /// 标准错误
    pub stderr: String,
    /// 实际执行的命令行（进证据串，必须可复核）
    pub command: String,
}

impl CommandOutput {
    /// 是否成功退出。
    #[must_use]
    pub fn ok(&self) -> bool {
        self.status == Some(0)
    }

    /// 失败摘要（进 `evidence`）。
    #[must_use]
    pub fn failure(&self) -> String {
        let first = self
            .stderr
            .lines()
            .chain(self.stdout.lines())
            .find(|line| !line.trim().is_empty())
            .unwrap_or("<无输出>")
            .trim()
            .to_string();
        format!(
            "{} → status={:?}：{first}",
            self.command,
            self.status.unwrap_or(-1)
        )
    }
}

/// 发现层的错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoveryError {
    /// 命令无法启动（找不到程序）
    Spawn { program: String, detail: String },
    /// 命令超时被 kill
    Timeout { program: String, millis: u64 },
}

impl std::fmt::Display for DiscoveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Spawn { program, detail } => write!(f, "无法启动 {program}：{detail}"),
            Self::Timeout { program, millis } => write!(f, "{program} 超时（{millis} ms）被 kill"),
        }
    }
}

impl std::error::Error for DiscoveryError {}

/// 外部命令执行面（真实实现用 `std::process`，用例用脚本化假源）。
pub trait CommandRunner: Send + Sync {
    /// 执行一条命令并等它结束（超时则 kill）。
    fn run(
        &self,
        program: &str,
        args: &[&str],
        timeout: StdDuration,
    ) -> Result<CommandOutput, DiscoveryError>;
}

/// 真进程实现：管道 + 轮询 `try_wait` + 超时 kill。
///
/// 不用 `wait_with_output` 的理由：它没有超时，而 `jcmd` 在目标 JVM 卡住时会一直挂着——
/// 「发现层把整个采集流程拖死」是比「发现失败」严重得多的故障。
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemCommandRunner;

impl CommandRunner for SystemCommandRunner {
    fn run(
        &self,
        program: &str,
        args: &[&str],
        timeout: StdDuration,
    ) -> Result<CommandOutput, DiscoveryError> {
        use std::io::Read;
        use std::process::{Command, Stdio};

        let command = format!("{program} {}", args.join(" "));
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|err| DiscoveryError::Spawn {
                program: program.to_string(),
                detail: err.to_string(),
            })?;

        // 两个读线程：管道缓冲满了而主线程不读会让子进程自己阻塞，轮询就永远等不到退出。
        let mut stdout_pipe = child.stdout.take();
        let mut stderr_pipe = child.stderr.take();
        let stdout_reader = std::thread::spawn(move || {
            let mut buf = String::new();
            if let Some(pipe) = stdout_pipe.as_mut() {
                let _ = pipe.read_to_string(&mut buf);
            }
            buf
        });
        let stderr_reader = std::thread::spawn(move || {
            let mut buf = String::new();
            if let Some(pipe) = stderr_pipe.as_mut() {
                let _ = pipe.read_to_string(&mut buf);
            }
            buf
        });

        let deadline = Instant::now() + timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.code(),
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(DiscoveryError::Timeout {
                            program: program.to_string(),
                            millis: timeout.as_millis() as u64,
                        });
                    }
                    std::thread::sleep(StdDuration::from_millis(5));
                }
                Err(_) => break None,
            }
        };

        let stdout = stdout_reader.join().unwrap_or_default();
        let stderr = stderr_reader.join().unwrap_or_default();
        Ok(CommandOutput {
            status,
            stdout,
            stderr,
            command,
        })
    }
}

/// `/proc` 读取面（Linux 臂）。
///
/// 抽成 trait 的理由与 [`CommandRunner`] 相同：本机是 macOS，`/proc` **结构性不存在**，
/// 若直接把读目录写进 `discover`，Linux 分支就永远是一段没被执行过的死代码。
pub trait ProcFsSource: Send + Sync {
    /// 列出 `/proc` 下的数字目录；`None` = 本平台无 `/proc`。
    fn list_pids(&self) -> Option<Vec<u32>>;
    /// `/proc/<pid>/cmdline`（NUL 分隔已换成空格）；`None` = 读不到。
    fn read_cmdline(&self, pid: u32) -> Option<String>;
    /// `/proc/<pid>/exe` 的解析目标；`None` = 读不到。
    fn read_exe(&self, pid: u32) -> Option<String>;
}

/// 真 `/proc` 实现；本平台无 `/proc` 时 `list_pids` 返回 `None`。
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemProcFs;

impl ProcFsSource for SystemProcFs {
    fn list_pids(&self) -> Option<Vec<u32>> {
        let root = Path::new("/proc");
        if !root.is_dir() {
            return None;
        }
        let mut pids = Vec::new();
        let entries = std::fs::read_dir(root).ok()?;
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                if let Ok(pid) = name.parse::<u32>() {
                    pids.push(pid);
                }
            }
        }
        pids.sort_unstable();
        Some(pids)
    }

    fn read_cmdline(&self, pid: u32) -> Option<String> {
        // `/proc` 只存在于 Linux；本机无该目录时 `read` 本身也会失败，但**平台条件
        // 写在代码里而不是只写在注释里**（WP-P9-011 的 cfg 审查要求，入口文档 D-343）。
        if !cfg!(target_os = "linux") {
            return None;
        }
        let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        let text = String::from_utf8_lossy(&raw).replace('\0', " ");
        let trimmed = text.trim().to_string();
        (!trimmed.is_empty()).then_some(trimmed)
    }

    fn read_exe(&self, pid: u32) -> Option<String> {
        if !cfg!(target_os = "linux") {
            return None;
        }
        std::fs::read_link(format!("/proc/{pid}/exe"))
            .ok()
            .map(|path| path.to_string_lossy().to_string())
    }
}

/// 发现来源（`JPA-03-004 §3.2` 的多层发现机制里本轮落地的三路）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DiscoverySource {
    /// 操作系统进程枚举（`ps`）
    Ps,
    /// Java Attach API List（`jcmd -l`）
    AttachApiList,
    /// `/proc`（Linux 专属）
    ProcFs,
}

impl DiscoverySource {
    /// 本轮落地的全部来源。
    pub const ALL: [DiscoverySource; 3] = [
        DiscoverySource::Ps,
        DiscoverySource::AttachApiList,
        DiscoverySource::ProcFs,
    ];

    /// 规范标签。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ps => "ps",
            Self::AttachApiList => "jcmd -l",
            Self::ProcFs => "/proc",
        }
    }
}

/// JVM 候选识别结论（`JPA-03-004 §3.3`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JvmCandidateVerdict {
    /// 有 JVM 侧证据
    Confirmed { evidence: String },
    /// 明确不是 JVM
    Rejected { reason: String },
    /// 只看到「名字像 java」，**判不了**
    Undetermined { why: String },
    /// 来源之间**结论不一致**（ADR-003 D4：输出 `CONFLICTED`，不做静默择一）
    Conflicted { detail: String },
}

impl JvmCandidateVerdict {
    /// 是否已确认。
    #[must_use]
    pub const fn is_confirmed(&self) -> bool {
        matches!(self, Self::Confirmed { .. })
    }

    /// 是否冲突。
    #[must_use]
    pub const fn is_conflicted(&self) -> bool {
        matches!(self, Self::Conflicted { .. })
    }

    /// 证据/原因串。
    #[must_use]
    pub fn detail(&self) -> &str {
        match self {
            Self::Confirmed { evidence }
            | Self::Rejected { reason: evidence }
            | Self::Conflicted { detail: evidence } => evidence,
            Self::Undetermined { why } => why,
        }
    }
}

/// `ps -axo pid=,uid=,comm=` 的一行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PsRow {
    /// 进程号
    pub pid: u32,
    /// 属主 uid；解析不出时为 `None`
    pub uid: Option<u32>,
    /// 可执行路径（`comm` 在 macOS 上给全路径）
    pub executable: String,
}

/// 一个候选进程。
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessCandidate {
    /// 进程号（**仅定位句柄**）
    pub pid: u32,
    /// 属主 uid
    pub uid: Option<u32>,
    /// 可执行路径
    pub executable: ProbeValue<String>,
    /// 命令行（可能含凭据，进日志前必须截断/脱敏）
    pub command_line: ProbeValue<String>,
    /// 秒级启动时刻
    pub start_second: ProbeValue<String>,
    /// JVM 候选识别结论
    pub jvm: JvmCandidateVerdict,
    /// 命中本候选的来源
    pub sources: Vec<DiscoverySource>,
    /// 访问权限结论
    pub access: AccessVerdict,
}

/// 分歧种类（ADR-003 D4）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DivergenceKind {
    /// 某来源**没有**命中这个 PID（命中差必须呈现，不是静默取并集）
    MissingFromSource,
    /// 来源之间**结论不一致**（输出 `CONFLICTED`，不做静默择一）
    ConflictingConclusion,
}

impl DivergenceKind {
    /// 规范标签。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::MissingFromSource => "MISSING_FROM_SOURCE",
            Self::ConflictingConclusion => "CONFLICTED",
        }
    }
}

/// 一条分歧。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Divergence {
    /// 涉及的 PID
    pub pid: u32,
    /// 种类
    pub kind: DivergenceKind,
    /// 缺席/冲突的来源
    pub source: DiscoverySource,
    /// 人读细节（必须可行动）
    pub detail: String,
}

/// 一次发现的完整结果。
#[derive(Debug, Clone, PartialEq)]
pub struct DiscoveryReport {
    /// 候选进程（含未确认的）
    pub candidates: Vec<ProcessCandidate>,
    /// 每个来源的命中数（不可得时带原因）
    pub source_hits: Vec<(DiscoverySource, ProbeValue<usize>)>,
    /// 分歧清单
    pub divergences: Vec<Divergence>,
}

impl DiscoveryReport {
    /// 已确认为 JVM 的候选。
    pub fn confirmed(&self) -> impl Iterator<Item = &ProcessCandidate> {
        self.candidates
            .iter()
            .filter(|candidate| candidate.jvm.is_confirmed())
    }

    /// 某个来源的命中数。
    #[must_use]
    pub fn hits(&self, source: DiscoverySource) -> Option<&ProbeValue<usize>> {
        self.source_hits
            .iter()
            .find(|(kind, _)| *kind == source)
            .map(|(_, probe)| probe)
    }
}

/// 发现入参。
#[derive(Debug, Clone, Copy)]
pub struct DiscoveryOptions<'a> {
    /// `jcmd` 路径；`None` = 本轮不提供 Attach API List 臂（该来源记未探测）
    pub jcmd: Option<&'a Path>,
    /// 单条命令超时
    pub timeout: StdDuration,
    /// 当前有效 uid（用于权限判定；测试可注入）
    pub euid: u32,
}

/// 当前有效 uid（仅 unix）。
///
/// # Safety 口径
///
/// `geteuid` 无失败路径、不分配内存、不改线程状态，仅读进程凭证。
#[cfg(unix)]
fn current_euid() -> u32 {
    #[allow(unsafe_code)]
    unsafe {
        libc::geteuid()
    }
}

/// 非 unix 平台的 euid：没有 POSIX 有效 uid 这个概念，返回 `u32::MAX` 作为
/// **「不可能等于任何 owner」的哨兵**。
///
/// 取 `u32::MAX` 而不是 `0`：`0` 会让每个 root 属主的 JVM 落到
/// [`judge_access`] 的「同 uid ⇒ 可 attach」分支，那是把「不知道」说成「有权」，
/// 方向性错误（WP-P9-011 的 cfg 审查命中项，见入口文档 D-343）；而哨兵只会落到
/// `Unknown` 臂，与 ADR-003 D6「跨用户不得写成 PERMISSION_DENIED」同侧。
/// 真机上 Windows 的 attach 走命名管道、本来也不做 uid 比对。
#[cfg(not(unix))]
fn current_euid() -> u32 {
    u32::MAX
}

impl<'a> DiscoveryOptions<'a> {
    /// 默认入参：3 s 超时、当前 euid。
    #[must_use]
    pub fn new(jcmd: Option<&'a Path>) -> Self {
        Self {
            jcmd,
            timeout: StdDuration::from_secs(3),
            euid: current_euid(),
        }
    }
}

/// 从行首依次取出 `count` 个以空白分隔的 token，并返回**余下原文**（不裁掉内部空格）。
///
/// 不用 `splitn(count + 1, char::is_whitespace)` 的理由：它把连续空白之间的空串也算作
/// 一段，而 `ps -axo pid=,uid=,comm=` 的列间**常有两个以上空格**（实测形如
/// `  111  501 /usr/bin/java`）。用 `splitn` 会让 uid 落到空串上、让可执行路径错位成
/// `501 /usr/bin/java`——两者都是静默的错值，比解析失败更难发现。
fn split_leading_tokens(text: &str, count: usize) -> (Vec<&str>, &str) {
    let mut tokens = Vec::with_capacity(count);
    let mut rest = text.trim_start();
    for _ in 0..count {
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        tokens.push(&rest[..end]);
        rest = rest[end..].trim_start();
    }
    (tokens, rest)
}

/// 解析 `ps -axo pid=,uid=,comm=` 的输出。
///
/// 逐行取前两个 token（pid / uid），**余下整段**当作可执行路径：`comm` 在 macOS 上是完整
/// 路径，路径本身可含空格（`/Applications/My App/java`），因此绝不能按空白切到底。
#[must_use]
pub fn parse_ps_rows(text: &str) -> Vec<PsRow> {
    let mut rows = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (tokens, rest) = split_leading_tokens(line, 2);
        let Ok(pid) = tokens[0].parse::<u32>() else {
            continue;
        };
        // uid 解析失败**不丢行**：属主未知只影响权限判定，不影响「这是个进程」。
        let uid = tokens[1].parse::<u32>().ok();
        let executable = rest.trim_end().to_string();
        if executable.is_empty() {
            continue;
        }
        rows.push(PsRow {
            pid,
            uid,
            executable,
        });
    }
    rows
}

/// 解析 `jcmd -l` 的输出（每行 `<pid> <描述>`；描述可为空）。
#[must_use]
pub fn parse_jcmd_list(text: &str) -> Vec<(u32, String)> {
    let mut rows = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (tokens, rest) = split_leading_tokens(line, 1);
        let Ok(pid) = tokens[0].parse::<u32>() else {
            continue;
        };
        rows.push((pid, rest.trim_end().to_string()));
    }
    rows
}

/// 命令行里的 JVM 专有选项标记。
///
/// 这是「名字之外的证据」：`-XX:` / `-Xmx` / `-javaagent:` / `--add-opens` 这类选项只有
/// JVM 启动器会接受，因此它们的出现足以把候选从 `Undetermined` 升级为 `Confirmed`。
/// 刻意**不**把 `-D` 算进来——任何进程都能带 `-D`。
#[must_use]
pub fn jvm_option_markers(command_line: &str) -> Vec<&'static str> {
    const MARKERS: [&str; 6] = [
        "-XX:",
        "-Xmx",
        "-Xms",
        "-javaagent:",
        "--add-opens",
        "-Djava.",
    ];
    MARKERS
        .into_iter()
        .filter(|marker| command_line.contains(marker))
        .collect()
}

/// 可执行路径是否指向 java 启动器。
///
/// 同时按 `/` 与 `\` 取 basename：Windows 上的 `java.exe` 路径（`C:\jdk\bin\java.exe`）
/// 只按 `/` 切会取到整串，从而把一个真 JVM 判成「名字不像 java」。
#[must_use]
pub fn looks_like_java_launcher(executable: &str) -> bool {
    let base = executable
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(executable)
        .to_ascii_lowercase();
    base == "java" || base == "java.exe" || base.starts_with("java-")
}

/// 命令行摘要：只留前 120 字符，避免把凭据整段写进日志与报告。
#[must_use]
pub fn digest_command_line(command_line: &str) -> String {
    const LIMIT: usize = 120;
    let trimmed = command_line.trim();
    if trimmed.chars().count() <= LIMIT {
        return trimmed.to_string();
    }
    let head: String = trimmed.chars().take(LIMIT).collect();
    format!("{head}…（已截断，原长 {} 字符）", trimmed.chars().count())
}

/// 权限判定（ADR-003 D6：跨用户**不是** `PermissionDenied`）。
#[must_use]
pub fn judge_access(uid: Option<u32>, euid: u32) -> AccessVerdict {
    match uid {
        Some(owner) if owner == euid => AccessVerdict::Permitted(format!(
            "同 uid（owner={owner} == euid={euid}）；本机自连本机无权限差"
        )),
        Some(owner) => AccessVerdict::Unknown(format!(
            "owner={owner} != euid={euid}：跨用户 attach 本轮未实测，\
             不得写成 PERMISSION_DENIED（ADR-003 D6）"
        )),
        None => AccessVerdict::Unknown("ps 未给出 uid，无法判定属主".to_string()),
    }
}

/// 执行一次多路发现。
///
/// 顺序刻意固定：`ps` 先跑（它给出最全的候选集），再跑 `jcmd -l` 与 `/proc`，最后逐候选
/// 补 `args` / `lstart` / `VM.version`。**任何一路失败都不影响其它路**，失败只写进
/// `source_hits` 的 `ProbeValue` 与 `divergences`。
#[must_use]
pub fn discover(
    runner: &dyn CommandRunner,
    proc_fs: &dyn ProcFsSource,
    options: &DiscoveryOptions<'_>,
) -> DiscoveryReport {
    let mut source_hits: Vec<(DiscoverySource, ProbeValue<usize>)> = Vec::new();
    let mut divergences: Vec<Divergence> = Vec::new();

    // ── 1. ps 臂 ──────────────────────────────────────────────────────────
    //
    // 非零退出**必须**判成 Unavailable：`ps` 在不支持 `-axo` 的系统上照样会把错误写进
    // stderr 并返回 1，若只区分 `Ok`/`Err` 就会把「一行都没解析出来」记成 `Verified`
    // 且命中数 0——那等于用一个假绿灯掩盖枚举臂整条失效。
    let ps_rows: Vec<PsRow> = match runner.run("ps", &["-axo", "pid=,uid=,comm="], options.timeout)
    {
        Ok(out) if out.ok() => {
            let rows = parse_ps_rows(&out.stdout);
            source_hits.push((
                DiscoverySource::Ps,
                ProbeValue::new(
                    rows.len(),
                    CapabilityState::Verified,
                    "ps -axo pid=,uid=,comm=",
                    format!("解析出 {} 行进程", rows.len()),
                ),
            ));
            rows
        }
        Ok(out) => {
            source_hits.push((
                DiscoverySource::Ps,
                ProbeValue::absent(
                    CapabilityState::Unavailable,
                    UnavailableReason::ProbeFailed,
                    "ps -axo pid=,uid=,comm=",
                    out.failure(),
                ),
            ));
            Vec::new()
        }
        Err(err) => {
            source_hits.push((
                DiscoverySource::Ps,
                ProbeValue::absent(
                    CapabilityState::Unavailable,
                    UnavailableReason::ProbeFailed,
                    "ps -axo pid=,uid=,comm=",
                    err.to_string(),
                ),
            ));
            Vec::new()
        }
    };

    // ── 2. Attach API List 臂（jcmd -l）──────────────────────────────────
    let attach_pids: BTreeSet<u32> = match options.jcmd {
        None => {
            source_hits.push((
                DiscoverySource::AttachApiList,
                ProbeValue::unprobed("jcmd -l"),
            ));
            BTreeSet::new()
        }
        Some(jcmd) => match runner.run(&jcmd.to_string_lossy(), &["-l"], options.timeout) {
            Ok(out) if out.ok() => {
                let rows = parse_jcmd_list(&out.stdout);
                let pids: BTreeSet<u32> = rows.iter().map(|(pid, _)| *pid).collect();
                source_hits.push((
                    DiscoverySource::AttachApiList,
                    ProbeValue::new(
                        pids.len(),
                        CapabilityState::Verified,
                        "jcmd -l",
                        format!("列出 {} 个可 attach 的 JVM", pids.len()),
                    ),
                ));
                pids
            }
            Ok(out) => {
                source_hits.push((
                    DiscoverySource::AttachApiList,
                    ProbeValue::absent(
                        CapabilityState::Unavailable,
                        UnavailableReason::ProbeFailed,
                        "jcmd -l",
                        out.failure(),
                    ),
                ));
                BTreeSet::new()
            }
            Err(err) => {
                source_hits.push((
                    DiscoverySource::AttachApiList,
                    ProbeValue::absent(
                        CapabilityState::Unavailable,
                        UnavailableReason::ProbeFailed,
                        "jcmd -l",
                        err.to_string(),
                    ),
                ));
                BTreeSet::new()
            }
        },
    };

    // ── 3. /proc 臂 ───────────────────────────────────────────────────────
    let proc_pids: BTreeSet<u32> = match proc_fs.list_pids() {
        None => {
            source_hits.push((
                DiscoverySource::ProcFs,
                ProbeValue::absent(
                    CapabilityState::Unavailable,
                    UnavailableReason::NotSupportedOnPlatform,
                    "/proc",
                    "本平台无 /proc（macOS 实测）：字段保留，不得标为不支持该 JVM",
                ),
            ));
            BTreeSet::new()
        }
        Some(pids) => {
            source_hits.push((
                DiscoverySource::ProcFs,
                ProbeValue::new(
                    pids.len(),
                    CapabilityState::Observed,
                    "/proc",
                    format!("列出 {} 个数字目录", pids.len()),
                ),
            ));
            pids.into_iter().collect()
        }
    };

    // ── 4. 候选集：ps ∪ AttachApiList ∪ ProcFs ───────────────────────────
    let ps_pids: BTreeSet<u32> = ps_rows.iter().map(|row| row.pid).collect();
    let mut candidate_pids: BTreeSet<u32> = BTreeSet::new();
    for pid in ps_rows.iter().map(|row| row.pid) {
        candidate_pids.insert(pid);
    }
    for pid in &attach_pids {
        candidate_pids.insert(*pid);
    }
    for pid in &proc_pids {
        candidate_pids.insert(*pid);
    }

    let mut candidates: Vec<ProcessCandidate> = Vec::new();
    for pid in candidate_pids {
        let ps_row = ps_rows.iter().find(|row| row.pid == pid);
        let mut sources = Vec::new();
        if ps_row.is_some() {
            sources.push(DiscoverySource::Ps);
        }
        if attach_pids.contains(&pid) {
            sources.push(DiscoverySource::AttachApiList);
        }
        if proc_pids.contains(&pid) {
            sources.push(DiscoverySource::ProcFs);
        }

        // 可执行路径：ps 优先，其次 /proc/<pid>/exe。
        let executable = match (
            ps_row.map(|row| row.executable.clone()),
            proc_fs.read_exe(pid),
        ) {
            (Some(path), _) => ProbeValue::new(
                path,
                CapabilityState::Verified,
                "ps -axo comm=",
                "ps 给出的可执行路径",
            ),
            (None, Some(path)) => ProbeValue::new(
                path,
                CapabilityState::Observed,
                format!("/proc/{pid}/exe"),
                "readlink 结果",
            ),
            (None, None) => ProbeValue::absent(
                CapabilityState::Unknown,
                UnavailableReason::ProbeFailed,
                "ps -axo comm= / /proc/<pid>/exe",
                "两路都没给出可执行路径",
            ),
        };

        // 命令行：`ps -o args=` 或 `/proc/<pid>/cmdline`。
        let command_line = read_command_line(runner, proc_fs, pid, options.timeout);

        // 秒级启动时刻。
        let start_second = read_start_second(runner, pid, options.timeout);

        let uid = ps_row.and_then(|row| row.uid);
        let access = judge_access(uid, options.euid);

        // 候选识别：§3.3 的「不能仅凭名字」在这里落地。
        let jvm = classify_candidate(
            pid,
            executable.value.as_deref(),
            command_line.value.as_deref(),
            attach_pids.contains(&pid),
            runner,
            options,
        );

        // 来源之间结论不一致 ⇒ CONFLICTED，不做静默择一。
        if jvm.is_conflicted() {
            divergences.push(Divergence {
                pid,
                kind: DivergenceKind::ConflictingConclusion,
                source: DiscoverySource::AttachApiList,
                detail: format!(
                    "jcmd -l 把它列为可 attach 的 JVM，但本地特征判为非 JVM：{}；\
                     交由上层展示，不做静默择一（ADR-003 D4）",
                    jvm.detail()
                ),
            });
        }

        candidates.push(ProcessCandidate {
            pid,
            uid,
            executable,
            command_line,
            start_second,
            jvm,
            sources,
            access,
        });
    }

    // ── 5. 命中差（必须呈现，不是静默取并集）──────────────────────────────
    for candidate in &candidates {
        if candidate.sources.contains(&DiscoverySource::Ps)
            && options.jcmd.is_some()
            && !attach_pids.contains(&candidate.pid)
            && looks_like_java_launcher(candidate.executable.value.as_deref().unwrap_or_default())
        {
            divergences.push(Divergence {
                pid: candidate.pid,
                kind: DivergenceKind::MissingFromSource,
                source: DiscoverySource::AttachApiList,
                detail: "ps 命中但 jcmd -l 未列出：可能是 -XX:+DisableAttachMechanism、\
                         进程刚退出或 jcmd 权限不足；**不得**读成「不是 JVM」"
                    .to_string(),
            });
        }
    }
    for pid in &attach_pids {
        if !ps_pids.contains(pid) {
            divergences.push(Divergence {
                pid: *pid,
                kind: DivergenceKind::MissingFromSource,
                source: DiscoverySource::Ps,
                detail: "jcmd -l 列出但 ps 未命中：进程很可能已退出（枚举与 attach 之间有窗口）"
                    .to_string(),
            });
        }
    }

    DiscoveryReport {
        candidates,
        source_hits,
        divergences,
    }
}

/// 读命令行（`ps -o args=` 优先，`/proc/<pid>/cmdline` 兜底）。
fn read_command_line(
    runner: &dyn CommandRunner,
    proc_fs: &dyn ProcFsSource,
    pid: u32,
    timeout: StdDuration,
) -> ProbeValue<String> {
    let pid_text = pid.to_string();
    if let Ok(out) = runner.run("ps", &["-o", "args=", "-p", &pid_text], timeout) {
        let text = out.stdout.trim().to_string();
        if out.ok() && !text.is_empty() {
            return ProbeValue::new(
                digest_command_line(&text),
                CapabilityState::Verified,
                format!("ps -o args= -p {pid}"),
                "已截断到 120 字符（命令行可能含凭据）",
            );
        }
    }
    if let Some(text) = proc_fs.read_cmdline(pid) {
        return ProbeValue::new(
            digest_command_line(&text),
            CapabilityState::Observed,
            format!("/proc/{pid}/cmdline"),
            "NUL 分隔已换空格；已截断到 120 字符",
        );
    }
    ProbeValue::absent(
        CapabilityState::Unknown,
        UnavailableReason::ProbeFailed,
        format!("ps -o args= -p {pid} / /proc/{pid}/cmdline"),
        "两路都没给出命令行（进程可能已退出）",
    )
}

/// 读秒级启动时刻（`ps -o lstart=`）。
fn read_start_second(
    runner: &dyn CommandRunner,
    pid: u32,
    timeout: StdDuration,
) -> ProbeValue<String> {
    let pid_text = pid.to_string();
    match runner.run("ps", &["-o", "lstart=", "-p", &pid_text], timeout) {
        Ok(out) => {
            let text = out.stdout.trim().to_string();
            if out.ok() && !text.is_empty() {
                crate::identity::second_level_start(text, &format!("ps -o lstart= -p {pid}"))
            } else {
                ProbeValue::absent(
                    CapabilityState::Unknown,
                    UnavailableReason::ProbeFailed,
                    format!("ps -o lstart= -p {pid}"),
                    "进程已退出或 PID 不存在（短命 JVM 的常态）",
                )
            }
        }
        Err(err) => ProbeValue::absent(
            CapabilityState::Unavailable,
            UnavailableReason::ProbeFailed,
            format!("ps -o lstart= -p {pid}"),
            err.to_string(),
        ),
    }
}

/// 候选识别：把「名字像 java」升级/降级成三态结论，再与 Attach 视图合并。
///
/// 升级路径（任一成立即 `Confirmed`）：
/// 1. `jcmd <pid> VM.version` 成功；
/// 2. 命令行含 JVM 专有选项（`-XX:` / `-Xmx` / `-javaagent:` …）。
///
/// 降级路径：可执行路径**不是** java 启动器、命令行无 JVM 标记、且 `VM.version` 没成功
/// ⇒ `Rejected`。
///
/// 其余一律 `Undetermined`——**包括「名字像 java 但 `jcmd` 失败」**：`jcmd` 失败可能是
/// attach 被禁用，那不是「不是 JVM」的证据。
///
/// 最后与 `jcmd -l` 合并：`jcmd -l` 列出它而本地判 `Rejected` 时**不能**静默取「它是
/// JVM」——那是两个来源对同一事实给了相反结论，必须输出 `Conflicted`。
fn classify_candidate(
    pid: u32,
    executable: Option<&str>,
    command_line: Option<&str>,
    in_attach_list: bool,
    runner: &dyn CommandRunner,
    options: &DiscoveryOptions<'_>,
) -> JvmCandidateVerdict {
    let name_like = executable.is_some_and(looks_like_java_launcher);
    let markers = command_line.map(jvm_option_markers).unwrap_or_default();

    let local = if !markers.is_empty() {
        JvmCandidateVerdict::Confirmed {
            evidence: format!("命令行含 JVM 专有选项：{}", markers.join(" / ")),
        }
    } else {
        let version_probe = options.jcmd.and_then(|jcmd| {
            let pid_text = pid.to_string();
            runner
                .run(
                    &jcmd.to_string_lossy(),
                    &[&pid_text, "VM.version"],
                    options.timeout,
                )
                .ok()
        });
        match version_probe {
            Some(out) if out.ok() && !out.stdout.trim().is_empty() => {
                JvmCandidateVerdict::Confirmed {
                    evidence: format!(
                        "jcmd {pid} VM.version 返回：{}",
                        out.stdout.lines().next().unwrap_or("").trim()
                    ),
                }
            }
            // jcmd 失败**不**降级为 Rejected：可能是 attach 被禁用。
            Some(out) if name_like => JvmCandidateVerdict::Undetermined {
                why: format!(
                    "名字像 java 启动器，但 jcmd {pid} VM.version 失败（{}）；\
                     可能是 -XX:+DisableAttachMechanism，不得读成「不是 JVM」",
                    out.failure()
                ),
            },
            _ if name_like => JvmCandidateVerdict::Undetermined {
                why: "仅可执行路径指向 java 启动器：§3.3 禁止仅凭进程名认定为 JVM".to_string(),
            },
            _ => JvmCandidateVerdict::Rejected {
                reason: format!(
                    "可执行路径不是 java 启动器（{}），命令行无 JVM 专有选项，\
                     jcmd VM.version 也未成功",
                    executable.unwrap_or("<未知>")
                ),
            },
        }
    };

    match (in_attach_list, &local) {
        (true, JvmCandidateVerdict::Rejected { reason }) => JvmCandidateVerdict::Conflicted {
            detail: format!("jcmd -l 列为可 attach 的 JVM，但本地特征判为非 JVM：{reason}"),
        },
        (true, _) => JvmCandidateVerdict::Confirmed {
            evidence: "jcmd -l 把它列为可 attach 的 JVM（Attach API List 只列 JVM）".to_string(),
        },
        (false, _) => local,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::ScriptedRunner;
    use std::collections::HashMap;

    /// 假 `/proc`：可为空（模拟 macOS）。
    #[derive(Default)]
    struct FakeProcFs {
        pids: Option<Vec<u32>>,
        cmdline: HashMap<u32, String>,
        exe: HashMap<u32, String>,
    }

    impl ProcFsSource for FakeProcFs {
        fn list_pids(&self) -> Option<Vec<u32>> {
            self.pids.clone()
        }

        fn read_cmdline(&self, pid: u32) -> Option<String> {
            self.cmdline.get(&pid).cloned()
        }

        fn read_exe(&self, pid: u32) -> Option<String> {
            self.exe.get(&pid).cloned()
        }
    }

    const JCMD: &str = "/usr/bin/jcmd";

    fn options<'a>(jcmd: Option<&'a Path>) -> DiscoveryOptions<'a> {
        DiscoveryOptions {
            jcmd,
            timeout: StdDuration::from_millis(500),
            euid: 501,
        }
    }

    fn base_runner() -> ScriptedRunner {
        let runner = ScriptedRunner::default();
        runner.ok(
            "ps",
            &["-axo", "pid=,uid=,comm="],
            "  111  501 /usr/bin/java\n  222  501 /usr/bin/grep\n  333  502 /usr/bin/java\n",
        );
        runner
    }

    #[test]
    fn ps_rows_keep_paths_with_spaces() {
        let rows = parse_ps_rows("  111  501 /Applications/My App/java\n");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].pid, 111);
        assert_eq!(rows[0].uid, Some(501));
        assert_eq!(rows[0].executable, "/Applications/My App/java");
    }

    #[test]
    fn jcmd_list_parses_pid_and_description() {
        let rows = parse_jcmd_list("111 com.example.Main\n222\n");
        assert_eq!(
            rows,
            vec![(111, "com.example.Main".to_string()), (222, String::new())]
        );
    }

    #[test]
    fn a_name_that_merely_contains_java_is_never_confirmed() {
        // §3.3：不能仅根据进程名称包含 java 就认定为 JVM。
        let runner = base_runner();
        let proc_fs = FakeProcFs::default();
        let report = discover(&runner, &proc_fs, &options(None));
        let candidate = report
            .candidates
            .iter()
            .find(|c| c.pid == 111)
            .expect("111 应在候选里");
        assert!(
            matches!(candidate.jvm, JvmCandidateVerdict::Undetermined { .. }),
            "实得 {:?}",
            candidate.jvm
        );
        assert!(!candidate.jvm.is_confirmed());
        assert_eq!(report.confirmed().count(), 0);
    }

    #[test]
    fn the_attach_api_list_upgrades_a_candidate_to_confirmed() {
        let runner = base_runner();
        runner.ok(JCMD, &["-l"], "111 com.example.Main\n");
        let proc_fs = FakeProcFs::default();
        let report = discover(&runner, &proc_fs, &options(Some(Path::new(JCMD))));
        let candidate = report
            .candidates
            .iter()
            .find(|c| c.pid == 111)
            .expect("111 应在候选里");
        assert!(candidate.jvm.is_confirmed());
        assert!(candidate.sources.contains(&DiscoverySource::AttachApiList));
    }

    #[test]
    fn jvm_option_markers_upgrade_a_candidate_without_attach() {
        let runner = base_runner();
        runner.ok(
            "ps",
            &["-o", "args=", "-p", "111"],
            "/usr/bin/java -XX:+UseG1GC -Xmx2g com.example.Main",
        );
        let proc_fs = FakeProcFs::default();
        let report = discover(&runner, &proc_fs, &options(None));
        let candidate = report
            .candidates
            .iter()
            .find(|c| c.pid == 111)
            .expect("111 应在候选里");
        assert!(candidate.jvm.is_confirmed());
        assert!(candidate.jvm.detail().contains("-XX:"));
    }

    #[test]
    fn a_failing_jcmd_never_downgrades_a_java_named_process_to_rejected() {
        // POC-02 B 场景：attach 被禁用 ⇒ jcmd 失败，但那不是「不是 JVM」的证据。
        let runner = base_runner();
        runner.fail(JCMD, &["-l"], "Attach not enabled");
        runner.fail(JCMD, &["111", "VM.version"], "Attach not enabled");
        let proc_fs = FakeProcFs::default();
        let report = discover(&runner, &proc_fs, &options(Some(Path::new(JCMD))));
        let candidate = report
            .candidates
            .iter()
            .find(|c| c.pid == 111)
            .expect("111 应在候选里");
        assert!(
            matches!(candidate.jvm, JvmCandidateVerdict::Undetermined { .. }),
            "实得 {:?}",
            candidate.jvm
        );
        assert!(candidate.jvm.detail().contains("DisableAttachMechanism"));
    }

    #[test]
    fn a_non_java_process_without_markers_is_rejected() {
        let runner = base_runner();
        let proc_fs = FakeProcFs::default();
        let report = discover(&runner, &proc_fs, &options(None));
        let candidate = report
            .candidates
            .iter()
            .find(|c| c.pid == 222)
            .expect("222 应在候选里");
        assert!(matches!(
            candidate.jvm,
            JvmCandidateVerdict::Rejected { .. }
        ));
    }

    #[test]
    fn a_ps_hit_missing_from_the_attach_list_is_disclosed_not_merged_away() {
        // ADR-003 D4：命中差必须呈现，不是静默取并集。
        let runner = base_runner();
        runner.ok(JCMD, &["-l"], "");
        let proc_fs = FakeProcFs::default();
        let report = discover(&runner, &proc_fs, &options(Some(Path::new(JCMD))));
        let divergence = report
            .divergences
            .iter()
            .find(|d| d.pid == 111 && d.kind == DivergenceKind::MissingFromSource)
            .expect("必须披露 ps 命中但 jcmd -l 未列出");
        assert_eq!(divergence.source, DiscoverySource::AttachApiList);
        assert!(divergence.detail.contains("不得"));
    }

    #[test]
    fn a_jcmd_hit_missing_from_ps_is_disclosed() {
        let runner = base_runner();
        runner.ok(JCMD, &["-l"], "999 com.example.Main\n");
        let proc_fs = FakeProcFs::default();
        let report = discover(&runner, &proc_fs, &options(Some(Path::new(JCMD))));
        let divergence = report
            .divergences
            .iter()
            .find(|d| d.pid == 999 && d.source == DiscoverySource::Ps)
            .expect("必须披露 jcmd 列出但 ps 未命中");
        assert_eq!(divergence.kind, DivergenceKind::MissingFromSource);
    }

    #[test]
    fn a_conflicting_conclusion_is_reported_as_conflicted() {
        // 构造：jcmd -l 说它是 JVM，但本地特征判为非 JVM ⇒ CONFLICTED，不做静默择一。
        let runner = ScriptedRunner::default();
        runner.ok(
            "ps",
            &["-axo", "pid=,uid=,comm="],
            "  444  501 /usr/bin/grep\n",
        );
        runner.ok(JCMD, &["-l"], "444 com.example.Main\n");
        let proc_fs = FakeProcFs::default();
        let report = discover(&runner, &proc_fs, &options(Some(Path::new(JCMD))));
        let divergence = report
            .divergences
            .iter()
            .find(|d| d.kind == DivergenceKind::ConflictingConclusion)
            .expect("必须输出 CONFLICTED");
        assert_eq!(divergence.pid, 444);
        assert_eq!(divergence.kind.label(), "CONFLICTED");
    }

    #[test]
    fn an_absent_proc_fs_is_unavailable_not_unsupported() {
        // macOS 无 /proc ⇒ UNAVAILABLE + NotSupportedOnPlatform，字段保留。
        let runner = base_runner();
        let proc_fs = FakeProcFs::default();
        let report = discover(&runner, &proc_fs, &options(None));
        let hits = report.hits(DiscoverySource::ProcFs).expect("必须留痕");
        assert_eq!(hits.state, CapabilityState::Unavailable);
        assert_eq!(hits.reason, Some(UnavailableReason::NotSupportedOnPlatform));
    }

    #[test]
    fn a_present_proc_fs_contributes_its_own_hits() {
        let runner = ScriptedRunner::default();
        runner.ok("ps", &["-axo", "pid=,uid=,comm="], "");
        let proc_fs = FakeProcFs {
            pids: Some(vec![555]),
            exe: HashMap::from([(555, "/opt/jdk/bin/java".to_string())]),
            cmdline: HashMap::from([(555, "/opt/jdk/bin/java -Xmx1g Main".to_string())]),
        };
        let report = discover(&runner, &proc_fs, &options(None));
        let candidate = report
            .candidates
            .iter()
            .find(|c| c.pid == 555)
            .expect("/proc 臂必须贡献候选");
        assert!(candidate.sources.contains(&DiscoverySource::ProcFs));
        assert!(candidate.jvm.is_confirmed(), "命令行含 -Xmx ⇒ 确认");
    }

    #[test]
    fn a_different_owner_is_unknown_not_permission_denied() {
        // ADR-003 D6：跨用户未实测 ⇒ Unknown，不得写成 PermissionDenied。
        let runner = base_runner();
        let proc_fs = FakeProcFs::default();
        let report = discover(&runner, &proc_fs, &options(None));
        let candidate = report
            .candidates
            .iter()
            .find(|c| c.pid == 333)
            .expect("333 应在候选里");
        assert!(matches!(candidate.access, AccessVerdict::Unknown(_)));
        assert!(candidate.access != AccessVerdict::Denied("EACCES".to_string()));
    }

    #[test]
    fn the_same_owner_is_permitted() {
        let runner = base_runner();
        let proc_fs = FakeProcFs::default();
        let report = discover(&runner, &proc_fs, &options(None));
        let candidate = report
            .candidates
            .iter()
            .find(|c| c.pid == 111)
            .expect("111 应在候选里");
        assert!(matches!(candidate.access, AccessVerdict::Permitted(_)));
    }

    #[test]
    fn an_absent_jcmd_makes_the_attach_arm_unprobed_not_unavailable() {
        // 「未探测」与「探测后不可得」是两件事（ADR-003 D3 最后一条）。
        let runner = base_runner();
        let proc_fs = FakeProcFs::default();
        let report = discover(&runner, &proc_fs, &options(None));
        let hits = report
            .hits(DiscoverySource::AttachApiList)
            .expect("必须留痕");
        assert_eq!(hits.state, CapabilityState::Unknown);
        assert_eq!(hits.reason, Some(UnavailableReason::OutOfScope));
    }

    #[test]
    fn a_failing_ps_arm_does_not_stop_the_other_arms() {
        let runner = ScriptedRunner::default();
        runner.fail("ps", &["-axo", "pid=,uid=,comm="], "ps: illegal option");
        runner.ok(JCMD, &["-l"], "777 com.example.Main\n");
        let proc_fs = FakeProcFs::default();
        let report = discover(&runner, &proc_fs, &options(Some(Path::new(JCMD))));
        assert_eq!(
            report.hits(DiscoverySource::Ps).expect("留痕").state,
            CapabilityState::Unavailable
        );
        assert!(
            report.candidates.iter().any(|c| c.pid == 777),
            "ps 臂失败不得让 Attach 臂的候选消失"
        );
    }

    #[test]
    fn every_source_leaves_a_trace_even_when_it_fails() {
        let runner = base_runner();
        let proc_fs = FakeProcFs::default();
        let report = discover(&runner, &proc_fs, &options(Some(Path::new(JCMD))));
        for source in DiscoverySource::ALL {
            assert!(report.hits(source).is_some(), "{} 必须留痕", source.label());
        }
    }

    #[test]
    fn the_command_line_is_truncated_before_it_reaches_a_log() {
        let long = format!("/usr/bin/java {}", "-Dx=1 ".repeat(60));
        let digest = digest_command_line(&long);
        assert!(digest.chars().count() < long.chars().count());
        assert!(digest.contains("已截断"));
    }

    #[test]
    fn the_command_line_probe_is_actually_issued() {
        // 反证「探针写了但没人调」：ps -o args= 必须真的出现在调用序列里。
        let runner = base_runner();
        runner.ok("ps", &["-o", "args=", "-p", "111"], "/usr/bin/java Main");
        let proc_fs = FakeProcFs::default();
        let _ = discover(&runner, &proc_fs, &options(None));
        assert!(
            runner
                .calls()
                .iter()
                .any(|call| call == "ps -o args= -p 111"),
            "实得 {:?}",
            runner.calls()
        );
    }

    #[test]
    fn a_dash_d_option_alone_is_not_a_jvm_marker() {
        // 任何进程都能带 -D；把它算进 JVM 标记就等于回到「凭名字猜」。
        assert!(jvm_option_markers("-Dfoo=bar Main").is_empty());
        assert!(!jvm_option_markers("-Dfoo=bar Main").contains(&"-Djava."));
        assert_eq!(jvm_option_markers("-Djava.home=/x").len(), 1);
    }

    #[test]
    fn java_launcher_detection_is_on_the_basename() {
        assert!(looks_like_java_launcher("/usr/bin/java"));
        assert!(looks_like_java_launcher("C:\\jdk\\bin\\java.exe"));
        assert!(looks_like_java_launcher("/opt/java-21/bin/java"));
        assert!(!looks_like_java_launcher("/usr/bin/javac"));
        assert!(!looks_like_java_launcher("/usr/bin/grep"));
    }
}
