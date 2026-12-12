//! `jcmd` 外部命令通道（JPA-03-004 §4/§5.5、JPA-03-003 §8.1 第 3 条「JDK 提供的标准
//! 管理能力」；P7 计划 §Stage 6）。
//!
//! # 为什么本 crate 要自带一份，而不是复用 `collector-attach::transport`
//!
//! 计划 §Stage 1 的依赖表把 collector 五兄弟设为**互不可见**（`collector-jmx` 与
//! `collector-attach` 已各有一份传输实现）。这不是重复代码的疏忽，而是「一条通道出故障
//! 不得把另一条一起拖停」的直接后果（JPA-05-001 §9.4 同一 JVM 的并发控制按通道独立）。
//! 三处**有意**差异见下，与另两份实现的对照也一样按「差异必须是有意的」写：
//!
//! 1. **不经 shell**：attach/jmx 那份要跑的是自己起的 `java` 桥（stdin/stdout 管道协议），
//!    本通道跑的是一次性的 `jcmd <pid> <statement>`。用 `/bin/sh -c` 拼接会把
//!    [`quote_statement`] 的引号语义交给第二个解释器再解一遍——两遍解析必然出现
//!    「哪一遍说了算」的歧义，而 JFR 的 `name="My Recording"` 恰好带引号。
//! 2. **退出码不参与成功判定**：这是本模块最重要的一条，见下节。
//! 3. **超时按语句而不是按操作类型**：`JFR.start` 与 `GC.heap_dump` 的量级差三个数量级
//!    （heap dump 要等整个堆写完），故超时是 [`JcmdChannel::with_timeout`] 的入参，
//!    由调用方按语句给（[`crate::recording`] 与 [`crate::heap_dump`] 各自定默认值）。
//!
//! # 退出码会把失败读成成功（本机实测）
//!
//! ```text
//! $ jcmd <pid> JFR.stop name=nope     → rc=0, stdout: Could not stop recording "nope".
//! $ jcmd <pid> JFR.dump name=nope …   → rc=0, stdout: Could not find nope.
//! $ jcmd <pid> JFR.start … duration=abc → rc=0, stdout: Integer parsing error …
//! $ jcmd <pid> NoSuch.command         → rc=1, stdout: java.lang.IllegalArgumentException:
//!                                        Unknown diagnostic command
//! $ jcmd 999999 JFR.check             → rc=1, stderr: AttachNotSupportedException: pid: …
//! ```
//!
//! 即 **rc=0 只表示「jcmd 自己把命令送到了 JVM」，不表示操作成功**。因此 [`JcmdReply::outcome`]
//! 是唯一的成功判据，退出码只作为通道层证据保留（用例
//! [`tests::a_zero_exit_status_is_not_a_successful_operation`] 钉住这一点）。

use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration as StdDuration, Instant};

use jpa_kernel::JpaError;

/// 保留的 stderr 尾部字节数（报错时要能看见 jcmd 说了什么，但不能无界吃内存）。
const STDERR_TAIL_BYTES: usize = 8 * 1024;

/// stdout 的硬上限：一次 `jcmd` 的输出是诊断文本，超过这个量就是拿错了命令
/// （`JFR.view` 一类会刷很大），宁可报错也不把内存交给目标 JVM。
const MAX_STDOUT_BYTES: usize = 4 * 1024 * 1024;

/// 读线程收回的宽限期：子进程已退出后管道必然 EOF，收不回说明有孙进程握着管道，
/// 此时**不得**把调用方挂死（`collector-attach::transport` 同纪律）。
///
/// 为什么是 2 s 而不是首版的 200 ms（⇒ 入口文档 **D-245**）：本常数不是“多快返
/// 回”的性能预算，而是“能不能把完整正文当证据”的**正确性**预算。全 workspace 并发跑
/// 时读线程拿到调度就要跨过几百 ms，于是正常回复被误标为“未到 EOF”——P7R8
/// 首跑就是这么让 `a_real_subprocess_reply_is_captured_and_classified` 判红的（同轮
/// 其它 136 个目标全绿）。上界仍远低于任何合理命令超时，不构成挂死风险；
/// 两条管道共用一个截止点（见 `JcmdChannel::run`），最坏总等待仍是 2 s。
const READER_JOIN_GRACE: StdDuration = StdDuration::from_secs(2);

/// 一次 `jcmd` 调用的原始结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JcmdReply {
    /// 送给 JVM 的诊断语句（已含命令名，不含 pid）
    pub statement: String,
    /// `jcmd` 自身的退出码（`None` = 被本端超时杀掉，未取到）。
    ///
    /// 用 `i64` 而不是 `i32`：复用 `collector-core::bridge::exit_status_to_code` 的
    /// 信号编码（被信号杀死记为负数），自己再写一份 `Option<i32>` 会把「被信号杀」
    /// 压成「未知」，而那恰好是最需要区分的一种通道故障。
    pub exit_code: Option<i64>,
    /// 标准输出全文（含首行 `<pid>:` 横幅）
    pub stdout: String,
    /// 标准错误尾部
    pub stderr_tail: String,
    /// 墙钟耗时（毫秒）
    pub elapsed_ms: u64,
}

impl JcmdReply {
    /// 判据：这次调用在**语义上**是否执行成功。
    ///
    /// 只看 [`Self::exit_code`] 会漏掉本机实测到的四类 rc=0 失败（见模块头）。
    #[must_use]
    pub fn outcome(&self) -> JcmdOutcome {
        classify(self.exit_code, &self.stdout, &self.stderr_tail)
    }

    /// 去掉首行 `<pid>:` 横幅后的正文（实测**每一条**成功与失败输出都带该横幅）。
    #[must_use]
    pub fn body(&self) -> &str {
        strip_banner(&self.stdout)
    }
}

/// 判定的结论种类。
///
/// **不复用 `kernel::ErrorKind`**：那 11 个值回答的是「错误怎么归类」，本枚举回答的是
/// 「这条 jcmd 语句发生了什么」，两者不同轴（同族裁定见入口文档 D-129）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JcmdOutcome {
    /// 已执行（正文仍可能是空文本，如 `JFR.stop` 只回一行）
    Executed,
    /// 命令在该 JVM 上**不存在**（结构性缺席：`Unknown diagnostic command`）
    CommandUnknown,
    /// 命令存在但被 JVM 拒绝（参数错、找不到录制、商业门控、文件已存在…）
    Rejected {
        /// 命中的判据针（原文片段，供报告直接引用）
        needle: &'static str,
        /// 判定依据的正文首行
        detail: String,
    },
    /// 目标不可达（attach 层失败：pid 不存在、不是 JVM、attach 被禁用）
    TargetUnreachable {
        /// 命中的判据针
        needle: &'static str,
    },
    /// 通道故障（jcmd 起不来 / 输出超限 / 读失败）
    ChannelFault {
        /// 人读说明
        reason: String,
    },
}

impl JcmdOutcome {
    /// 是否应视为成功。
    #[must_use]
    pub fn is_success(&self) -> bool {
        matches!(self, JcmdOutcome::Executed)
    }

    /// 转错误（失败路径专用；成功返回 `None`）。
    ///
    /// 错误码的选择逐条有理由，不是就近取一个：命令不存在是**能力**问题
    /// （`UnsupportedVersion` 同族，JDK 8 无 `JFR.configure` 就是这一类），参数/状态被拒
    /// 是**输入**问题，目标不可达是**输入**问题（pid 不是可诊断的 JVM），超时与通道
    /// 故障是**内部**问题（我们的进程或管道，不是目标的语义）。
    #[must_use]
    pub fn to_error(&self, statement: &str) -> Option<JpaError> {
        let error = match self {
            JcmdOutcome::Executed => return None,
            JcmdOutcome::CommandUnknown => JpaError::unsupported_version(format!(
                "该 JVM 不提供诊断命令 `{}`（jcmd 回 Unknown diagnostic command）",
                statement.split_whitespace().next().unwrap_or(statement)
            )),
            JcmdOutcome::Rejected { needle, detail } => JpaError::invalid_input(format!(
                "诊断命令 `{statement}` 被 JVM 拒绝（判据 {needle}）：{detail}"
            )),
            JcmdOutcome::TargetUnreachable { needle } => {
                JpaError::invalid_input(format!("目标不可达（判据 {needle}），语句 {statement}"))
            }
            JcmdOutcome::ChannelFault { reason } => {
                JpaError::internal_failure(format!("jcmd 通道故障：{reason}"))
            }
        };
        Some(
            error
                .with_module("jpa-collector-jfr::command")
                .with_operation("jcmd")
                .with_diagnostic("statement", statement),
        )
    }
}

/// 全部判据针的去重集合（字典序）：与 [`needles_ordered`] 一同构成「针表是可枚举的」
/// 这一约定的对外面——新加一条针必须同时进这两份视图，否则逐臂核对会漏。
pub fn needles() -> BTreeSet<&'static str> {
    TARGET_UNREACHABLE
        .iter()
        .chain(COMMAND_UNKNOWN.iter())
        .chain(REJECTED.iter())
        .copied()
        .collect()
}

/// 目标不可达针（本机实测：`pid: 999999, state is not ready to participate in attach handshake!`）。
const TARGET_UNREACHABLE: &[&str] = &[
    "AttachNotSupportedException",
    "Unable to open socket file",
    "No matching target",
    "state is not ready to participate in attach",
    "com.sun.tools.attach.AgentLoadException",
    "AttachFailedException",
];

/// 命令不存在针（本机实测：JDK 8u202 的 `JFR.configure` 走这条）。
const COMMAND_UNKNOWN: &[&str] = &["Unknown diagnostic command"];

/// JVM 侧拒绝针（每条都来自本机 21/8 两臂实测输出，不是猜的词形）。
const REJECTED: &[&str] = &[
    "Java Flight Recorder not enabled",
    "Unknown argument",
    "Could not find recording",
    "Could not find",
    "Could not stop recording",
    "Can't stop an already stopped recording",
    "No recordings to dump from",
    "Integer parsing error",
    "Could not find file",
    "The argument 'filename' is mandatory",
    "Unable to create",
    "File exists",
    // POC-14 G 臂实测：8u202 在目录不存在时只回裸 `No such file or directory`（rc=0），
    // 缺这条针就会把「一个字节都没写」判成执行成功，登记段随之登记一个不存在的产物。
    // 排位在 `Unable to create` 之后是刻意的：21 臂的同一失败带前缀，归类由
    // `heap_dump::RefusalKind::from_needle` 按正文而不是按针名定。
    "No such file or directory",
    "java.lang.IllegalArgumentException",
    "java.io.IOException",
    "commercial",
];

/// **空态提示**（不是失败）：这些文本描述的是「目前没有录制」而不是「命令被拒」。
///
/// 实测 `jcmd <pid> JFR.check` 在一台从未开过录制的 JVM 上回
/// `No available recordings.` 并 **rc=0**：这是生命周期机的正常初态（ CREATED 之前），
/// 若把它留在 [`REJECTED`] 里，一次健康的 check 就会被报成一次失败调用，而上层会把
/// 整个适配器标成不可用。`No recordings to dump from` 不同：它在 [`REJECTED`] 里是对的，
/// 因为「无录制可 dump」对 dump 而言确实是一次被拒的调用。
const EMPTY_NOTICE: &[&str] = &["No available recordings"];

/// 是否为「没有录制」的空态提示（[`classify`] 已把它排除在拒绝之外，本函数供解析侧复用）。
#[must_use]
pub fn is_empty_notice(text: &str) -> bool {
    let body = strip_banner(text);
    EMPTY_NOTICE.iter().any(|needle| body.contains(needle))
}

/// 判据针的**封闭集合**（字典序，仅供报告与 §16.4 逐臂核对列举）。
///
/// 注意：这里返回的是集合，不携带匹配优先级。真正的判定顺序由 [`classify`] 按
/// 「三组常量的先后 + 组内书写顺序」决定——`AttachNotSupportedException` 必须排在所有
/// JVM 侧针之前，因为 attach 失败时 stdout 往往为空而 stderr 带该串，若先去匹配
/// `Could not find` 就会把「连不上」报成「录制不存在」。
pub fn needles_ordered() -> Vec<&'static str> {
    TARGET_UNREACHABLE
        .iter()
        .chain(COMMAND_UNKNOWN.iter())
        .chain(REJECTED.iter())
        .copied()
        .collect()
}

/// 分类一条 jcmd 结果（纯函数，供 fuzz 与用例直接打）。
#[must_use]
pub fn classify(exit_code: Option<i64>, stdout: &str, stderr: &str) -> JcmdOutcome {
    let text = format!("{}\n{stderr}", stdout.trim());
    for &needle in TARGET_UNREACHABLE {
        if text.contains(needle) {
            return JcmdOutcome::TargetUnreachable { needle };
        }
    }
    for &needle in COMMAND_UNKNOWN {
        if text.contains(needle) {
            return JcmdOutcome::CommandUnknown;
        }
    }
    for &needle in REJECTED {
        if text.contains(needle) {
            return JcmdOutcome::Rejected {
                needle,
                detail: first_content_line(&text).to_string(),
            };
        }
    }
    if let Some(code) = exit_code {
        if code != 0 {
            return JcmdOutcome::ChannelFault {
                reason: format!("jcmd 以非零码 {code} 结束且正文无已知判据针"),
            };
        }
    }
    if stdout.trim().is_empty() && stderr.trim().is_empty() {
        return JcmdOutcome::ChannelFault {
            reason: "jcmd 成功退出但双流皆空：无法判定语句是否到达 JVM".to_string(),
        };
    }
    JcmdOutcome::Executed
}

/// 取正文里第一行非空且不是 `<pid>:` 横幅的文本。
fn first_content_line(text: &str) -> &str {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !is_banner_line(line))
        .unwrap_or("")
}

/// `<pid>:` 横幅行的判定（整行只有数字加冒号）。
fn is_banner_line(line: &str) -> bool {
    let head = line.strip_suffix(':').unwrap_or(line);
    !head.is_empty() && head.chars().all(|ch| ch.is_ascii_digit())
}

/// 去掉首行 `<pid>:` 横幅。
///
/// 只在首行确实是横幅时去掉：`jcmd` 自身的使用说明（`Usage: jcmd <pid> <command>`）不带
/// 横幅，无脑删首行会把正文当成横幅吃掉——而失败路径的正文恰恰是要进报告的证据。
#[must_use]
pub fn strip_banner(stdout: &str) -> &str {
    let mut lines = stdout.lines();
    let Some(first) = lines.next() else {
        return stdout.trim();
    };
    if is_banner_line(first.trim()) {
        stdout[first.len()..].trim()
    } else {
        stdout.trim()
    }
}

/// 组装一条诊断语句并做注入防护。
///
/// 值里出现双引号、反斜杠、换行或制表符一律拒：jcmd 的语句是**一整段带空格的 argv**，
/// 由 JVM 侧自己再做一遍词法分析，我们没法只靠「传成单个 argv」挡住第二个引号把值关掉
/// （关掉之后剩下的 token 会被当成新的参数，那就是注入）。
pub fn quote_statement(command: &str, pairs: &[(&str, &str)]) -> Result<String, JpaError> {
    if command.trim().is_empty() {
        return Err(JpaError::invalid_input("诊断命令名不得为空")
            .with_module("jpa-collector-jfr::command")
            .with_operation("quote_statement"));
    }
    let mut out = String::from(command.trim());
    for (key, value) in pairs {
        if key.trim().is_empty() {
            return Err(JpaError::invalid_input("诊断命令参数名不得为空")
                .with_module("jpa-collector-jfr::command")
                .with_operation("quote_statement"));
        }
        // 参数名**无条件**先过字符检查：下面的裸标志分支直接 `push_str(key)`，
        // 若只在 `key=value` 分支里检查，`-all x=1` 这种带空格的“假标志”就能绕过
        // 防护直接拼出一条新参数（注入面与引号关闭同性质）。
        reject_unsafe_chars(key)?;
        if key.chars().any(char::is_whitespace) {
            return Err(JpaError::invalid_input(format!(
                "诊断命令参数名 {key:?} 含空白：参数名在 JVM 侧是单个 token，带空白会被拆成多条参数"
            ))
            .with_module("jpa-collector-jfr::command")
            .with_operation("quote_statement"));
        }
        out.push(' ');
        // 裸标志（`-all` 一类）不带 `=`：实测 `GC.heap_dump -all <file>` 的写法。
        if value.is_empty() && key.starts_with('-') {
            out.push_str(key);
            continue;
        }
        reject_unsafe_chars(value)?;
        out.push_str(key);
        out.push('=');
        if value.chars().any(char::is_whitespace) {
            out.push('"');
            out.push_str(value);
            out.push('"');
        } else {
            out.push_str(value);
        }
    }
    Ok(out)
}

/// 值里的危险字符（引号关闭 + 控制字符）逐个点名，不写「其他都安全」。
fn reject_unsafe_chars(text: &str) -> Result<(), JpaError> {
    if let Some(found) = text
        .chars()
        .find(|ch| matches!(ch, '"' | '\\' | '\n' | '\r' | '\t'))
    {
        return Err(JpaError::invalid_input(format!(
            "诊断命令的参数含不安全字符 {found:?}：jcmd 语句会被 JVM 侧二次分词，\
             引号可以提前关掉本参数并把后续内容当新参数（注入面，JPA-03-004 §8.4）"
        ))
        .with_module("jpa-collector-jfr::command")
        .with_operation("quote_statement"));
    }
    Ok(())
}

/// 真实 `jcmd` 通道。
#[derive(Debug, Clone)]
pub struct JcmdChannel {
    program: PathBuf,
    timeout: StdDuration,
}

impl JcmdChannel {
    /// 以 jcmd 可执行文件路径构造。
    ///
    /// **不在此处探版本**：JDK 定位与 `"$java" -version` 实校归
    /// `collector-core::bridge::select_installation`（§Stage 3 已钉的落点），本层只负责跑。
    /// 但路径必须在位——`jcmd` 不在 JDK 8 的 JRE 里（本机实测只有 JDK 目录带它），
    /// 缺文件要在**发起 attach 之前**就报出可行动的原因，而不是等一个超时。
    pub fn new(program: impl AsRef<Path>, timeout: StdDuration) -> Result<Self, JpaError> {
        let program = program.as_ref().to_path_buf();
        if !program.is_file() {
            return Err(JpaError::unsupported_version(format!(
                "找不到 jcmd 可执行文件：{}（JRE 不含 jcmd，必须是完整 JDK）",
                program.display()
            ))
            .with_module("jpa-collector-jfr::command")
            .with_operation("new"));
        }
        if timeout.is_zero() {
            return Err(JpaError::invalid_input(
                "jcmd 超时不得为零：零会把任何真实调用都判成超时（同 D-141 的 0 不是无限制）",
            )
            .with_module("jpa-collector-jfr::command")
            .with_operation("new"));
        }
        Ok(Self { program, timeout })
    }

    /// 当前超时。
    #[must_use]
    pub const fn timeout(&self) -> StdDuration {
        self.timeout
    }

    /// 通道程序路径（进报告时只取 basename，路径可含用户名）。
    #[must_use]
    pub fn program_label(&self) -> String {
        self.program
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "jcmd".to_string())
    }

    /// 执行一条语句。
    pub fn run(&mut self, pid: u32, statement: &str) -> Result<JcmdReply, JpaError> {
        self.run_with_timeout(pid, statement, self.timeout)
    }

    /// 以指定超时执行（heap dump 一类长操作由调用方抬档）。
    pub fn run_with_timeout(
        &mut self,
        pid: u32,
        statement: &str,
        timeout: StdDuration,
    ) -> Result<JcmdReply, JpaError> {
        let started = Instant::now();
        let mut child = Command::new(&self.program)
            .arg(pid.to_string())
            .arg(statement)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| {
                JpaError::internal_failure(format!(
                    "jcmd 进程启动失败：{} → {error}",
                    self.program.display()
                ))
                .with_module("jpa-collector-jfr::command")
                .with_operation("run")
            })?;
        let stdout = child.stdout.take().ok_or_else(|| {
            JpaError::internal_failure("jcmd 的 stdout 管道不可得")
                .with_module("jpa-collector-jfr::command")
                .with_operation("run")
        })?;
        let stderr = child.stderr.take().ok_or_else(|| {
            JpaError::internal_failure("jcmd 的 stderr 管道不可得")
                .with_module("jpa-collector-jfr::command")
                .with_operation("run")
        })?;
        let out_pipe = PipeBuf::default();
        let err_pipe = PipeBuf::default();
        spawn_reader(stdout, MAX_STDOUT_BYTES, out_pipe.clone(), "stdout");
        spawn_reader(stderr, STDERR_TAIL_BYTES, err_pipe.clone(), "stderr");
        // 轮询而不是 `wait()`：`timeout(1)` 在本机不存在（计划 §Assumptions 最后一条），
        // 而 `Child::wait` 不可中断。轮询间隔 5 ms 对一次要跑 100 ms~几秒的 jcmd 不构成
        // 可观测误差，却保证了「超时后仍能杀掉并收尸」。
        let deadline = started + timeout;
        let mut killed = false;
        let mut exit_code = None;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    exit_code = Some(jpa_collector_core::bridge::exit_status_to_code(status));
                    break;
                }
                Ok(None) => {}
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(
                        JpaError::internal_failure(format!("jcmd 进程等待失败：{error}"))
                            .with_module("jpa-collector-jfr::command")
                            .with_operation("run"),
                    );
                }
            }
            if Instant::now() >= deadline {
                killed = true;
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            std::thread::sleep(StdDuration::from_millis(5));
        }
        // 关键：不能 `JoinHandle::join()`。子进程自己退出后，**孙子进程**（jcmd 在
        // 目标侧 fork 的辅助进程，或本机 `/bin/sh` 起的后台任务）仍握着一份继承来的
        // 管道写端，EOF 不会到；join 于是把调用方挂到孙子退出为止——比截断严重得多
        // （首版就是这么把一次 300 ms 超时的调用拖成 30 s，用例
        // `a_grandchild_holding_the_pipe_does_not_block_the_caller` 钉住它）。
        // 取不到 EOF 就取已有字节并**显式标记未收全**，读线程则自然脱离。
        // 两条管道共用**一个**截止点：各自给一份宽限期会把最坏等待翻倍，而
        // `a_real_subprocess_timeout_kills_and_reaps_the_child` 的 5 s 上界是按总等待算的。
        let drain_deadline = Instant::now() + READER_JOIN_GRACE;
        let stdout_text = out_pipe.drain(READER_JOIN_GRACE, drain_deadline, "stdout");
        let stderr_text = err_pipe.drain(READER_JOIN_GRACE, drain_deadline, "stderr");
        if killed {
            return Err(JpaError::timeout(format!(
                "jcmd 在 {timeout:?} 内未结束（语句 {statement}，目标 pid {pid}）；已杀掉 jcmd \
                 进程，目标 JVM 不受影响（本端等待超时 ≠ 目标挂了）"
            ))
            .with_module("jpa-collector-jfr::command")
            .with_operation("run")
            .with_diagnostic("stdout_tail", tail(&stdout_text, 512))
            .with_diagnostic("stderr_tail", tail(&stderr_text, 512)));
        }
        Ok(JcmdReply {
            statement: statement.to_string(),
            exit_code,
            stdout: stdout_text,
            stderr_tail: tail(&stderr_text, STDERR_TAIL_BYTES),
            elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        })
    }
}

/// 管道缓冲区：读线程写、调用方在宽限期后取。
///
/// 用 `Arc<Mutex<..>>` 而不是 `JoinHandle`，是为了让「取数据」与「等线程结束」解耦：
/// 前者必须有界，后者可能因孙子进程持有写端而无限期。
#[derive(Clone, Default)]
struct PipeBuf {
    state: std::sync::Arc<std::sync::Mutex<PipeState>>,
}

#[derive(Default)]
struct PipeState {
    bytes: Vec<u8>,
    overflowed: bool,
    eof: bool,
}

impl PipeBuf {
    /// 有界地取回已读到的文本。
    ///
    /// 三种收尾都必须区分写进返回值，因为它们对上层是不同的事实：
    /// 超限（输出不是全部）、未收全（管道还被握着）、正常 EOF。
    /// `grace` 只用来把阈值写进披露文案，真正的截止点是调用方给的共享 `deadline`。
    fn drain(&self, grace: StdDuration, deadline: Instant, which: &str) -> String {
        loop {
            {
                // 单独一个作用域：锁必须在 sleep 之前释放。
                let guard = lock(&self.state);
                if guard.eof || Instant::now() >= deadline {
                    let mut text = String::from_utf8_lossy(&guard.bytes).into_owned();
                    let overflowed = guard.overflowed;
                    let eof = guard.eof;
                    drop(guard);
                    if overflowed {
                        text.push_str(&format!("\n<jcmd {which} 输出超过上限，已截断>"));
                    }
                    if !eof {
                        text.push_str(&format!(
                            "\n<jcmd {which} 在 {grace:?}（与另一条管道共用）内未到 EOF：\
                             可能有子进程仍持有管道，以上是已读到的部分>"
                        ));
                    }
                    return text;
                }
            }
            std::thread::sleep(StdDuration::from_millis(5));
        }
    }
}

/// 取锁：中毒的锁仍要用（数据是诊断证据，宁可带着不一致读也不要 panic 丢掉它）。
fn lock(
    state: &std::sync::Arc<std::sync::Mutex<PipeState>>,
) -> std::sync::MutexGuard<'_, PipeState> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 起一个读线程：读满即停收但继续读到 EOF（提前丢弃会让写侧阻塞在满管道上）。
fn spawn_reader(mut source: impl Read + Send + 'static, cap: usize, buf: PipeBuf, _which: &str) {
    std::thread::spawn(move || {
        let mut chunk = [0_u8; 8 * 1024];
        loop {
            match source.read(&mut chunk) {
                Ok(0) => break,
                Ok(size) => {
                    let mut guard = lock(&buf.state);
                    if guard.bytes.len() + size > cap {
                        guard.overflowed = true;
                    } else {
                        guard.bytes.extend_from_slice(&chunk[..size]);
                    }
                }
                Err(_) => break,
            }
        }
        lock(&buf.state).eof = true;
    });
}

/// 取尾部若干字符（进诊断字段用，避免整段 stderr 进报告）。
fn tail(text: &str, limit: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= limit {
        return text.to_string();
    }
    chars[chars.len() - limit..].iter().collect()
}

/// 组装「命令名 + 裸标志 + 位置参数」形态的语句（`GC.heap_dump` 专用）。
///
/// 为什么不能复用 [`quote_statement`]：那个函数把每个参数写成 `key=value`，而实测
/// `GC.heap_dump` 的文件名是**位置参数**——写成 `filename=/path` 会被 JVM 当成一个
/// 未知参数（8 臂的报错原文就是把整个路径当成未知标志回显）。
///
/// 防护与 [`quote_statement`] 同级：标志与路径都无条件过 [`reject_unsafe_chars`]，
/// 且**禁空白**——位置参数没有 `=` 可以吸收空格，路径里一个空格就是两条参数，
/// 第二条会被 JVM 当成新的标志位（注入面比 `key=value` 更大）。
pub fn quote_positional(
    command: &str,
    flags: &[&str],
    positional: &str,
) -> Result<String, JpaError> {
    if command.trim().is_empty() {
        return Err(JpaError::invalid_input("诊断命令名不得为空")
            .with_module("jpa-collector-jfr::command")
            .with_operation("quote_positional"));
    }
    if positional.trim().is_empty() {
        return Err(JpaError::invalid_input(
            "GC.heap_dump 的文件名是必填位置参数（实测缺它回 `The argument 'filename' is mandatory.`）",
        )
        .with_module("jpa-collector-jfr::command")
        .with_operation("quote_positional"));
    }
    let mut out = String::from(command.trim());
    for flag in flags {
        reject_unsafe_chars(flag)?;
        if flag.chars().any(char::is_whitespace) {
            return Err(JpaError::invalid_input(format!(
                "诊断命令标志 {flag:?} 含空白：一条标志在 JVM 侧是单个 token"
            ))
            .with_module("jpa-collector-jfr::command")
            .with_operation("quote_positional"));
        }
        out.push(' ');
        out.push_str(flag);
    }
    reject_unsafe_chars(positional)?;
    if positional.chars().any(char::is_whitespace) {
        return Err(JpaError::invalid_input(format!(
            "落盘路径含空白（{positional:?}）：jcmd 的位置参数不带引号形式，含空白会被拆成两条参数"
        ))
        .with_module("jpa-collector-jfr::command")
        .with_operation("quote_positional"));
    }
    out.push(' ');
    out.push_str(positional);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_idle_check_is_a_normal_empty_state_not_a_failure() {
        // 实测：一台从未开过录制的 JVM 上 `JFR.check` 回 `No available recordings.` 且 rc=0。
        // 把这句当拒绝会把一个健康的适配器标成不可用。
        let outcome = classify(
            Some(0),
            "1852:\nNo available recordings.\n\nUse jcmd 1852 JFR.start to start a recording.\n",
            "",
        );
        assert_eq!(outcome, JcmdOutcome::Executed, "{outcome:?}");
        assert!(is_empty_notice(
            "1852:\nNo available recordings.\n\nUse jcmd 1852 JFR.start to start a recording.\n"
        ));
        // 但「无录制可 dump」仍是拒绝：同一句话在不同语句上的语义不同，不能合并。
        let dump = classify(Some(0), "1852:\nNo recordings to dump from\n", "");
        assert!(matches!(dump, JcmdOutcome::Rejected { .. }), "{dump:?}");
    }

    #[test]
    fn an_unknown_argument_is_a_rejected_call_not_a_missing_command() {
        // 实测：`JFR.configure filename=…` 在 JDK 21 回
        // `Unknown argument 'filename' in diagnostic command.`不写 `Unknown diagnostic command`。
        // 两者的结论不同轴：命令不存在是结构性缺席（UnsupportedVersion），
        // 参数不存在是本端拼错语句（InvalidInput）。
        let outcome = classify(
            Some(1),
            "1852:\njava.lang.IllegalArgumentException: Unknown argument 'filename' in diagnostic command.\n",
            "",
        );
        let JcmdOutcome::Rejected { needle, .. } = outcome else {
            panic!("未知参数应判成拒绝而不是命令缺失：{outcome:?}");
        };
        assert_eq!("Unknown argument", needle);
    }

    #[test]
    fn a_zero_exit_status_is_not_a_successful_operation() {
        // 本机实测形状：rc=0 + 「Could not stop recording」。只看退出码就是把它记成成功。
        let reply = JcmdReply {
            statement: "JFR.stop name=nope".to_string(),
            exit_code: Some(0),
            stdout: "79600:\nCould not stop recording \"nope\".\n".to_string(),
            stderr_tail: String::new(),
            elapsed_ms: 12,
        };
        let outcome = reply.outcome();
        assert!(
            !outcome.is_success(),
            "rc=0 的语义失败必须判为失败：{outcome:?}"
        );
        let JcmdOutcome::Rejected { needle, .. } = outcome else {
            panic!("应判成 JVM 侧拒绝，实得 {outcome:?}");
        };
        assert_eq!("Could not stop recording", needle);
        assert!(reply.body().starts_with("Could not stop recording"));
    }

    #[test]
    fn an_unknown_command_is_structural_absence_not_a_rejected_argument() {
        // JDK 8u202 无 JFR.configure 的真实输出：这是「该 JVM 不提供该命令」，
        // 与「参数不对」必须落不同结论，否则能力表会把结构性缺席报成一次失败调用。
        let outcome = classify(
            Some(1),
            "80867:\njava.lang.IllegalArgumentException: Unknown diagnostic command\n",
            "",
        );
        assert_eq!(outcome, JcmdOutcome::CommandUnknown);
        let error = outcome
            .to_error("JFR.configure maxchunksize=16m")
            .expect("失败必须能转错误");
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::UnsupportedVersion);
    }

    #[test]
    fn an_attach_failure_outranks_every_jvm_side_needle() {
        // 目标不可达时 stdout 常含「Use JFR.start…」一类提示；若按普通顺序判针，
        // 就会把「连不上」报成「参数错」，而 CLI 的非零码语义完全不同。
        let outcome = classify(
            Some(1),
            "999999:\n",
            "com.sun.tools.attach.AttachNotSupportedException: pid: 999999, state is not ready \
             to participate in attach handshake!",
        );
        assert!(
            matches!(outcome, JcmdOutcome::TargetUnreachable { needle } if needle
                == "AttachNotSupportedException"),
            "{outcome:?}"
        );
    }

    #[test]
    fn the_commercial_gate_is_a_rejection_and_keeps_its_needle() {
        let outcome = classify(
            Some(0),
            "80867:\nJava Flight Recorder not enabled.\n\nUse VM.unlock_commercial_features to enable.\n",
            "",
        );
        let JcmdOutcome::Rejected { needle, detail } = outcome else {
            panic!("商业门控应是 JVM 侧拒绝：{outcome:?}");
        };
        assert_eq!("Java Flight Recorder not enabled", needle);
        // detail 必须是正文首行而不是横幅行（横幅只有数字，报出来没有信息量）。
        assert_eq!(detail, "Java Flight Recorder not enabled.");
    }

    #[test]
    fn a_clean_run_is_executed_and_the_banner_is_stripped() {
        let outcome = classify(Some(0), "79600:\nRecording 1: name=x (running)\n", "");
        assert_eq!(outcome, JcmdOutcome::Executed);
        assert_eq!(
            strip_banner("79600:\nRecording 1: name=x (running)\n"),
            "Recording 1: name=x (running)"
        );
        // 没有横幅时（jcmd 自身报错就不带）不得吃掉第一行正文。
        assert_eq!(
            strip_banner("Usage: jcmd <pid>"),
            "Usage: jcmd <pid>".to_string()
        );
    }

    #[test]
    fn silence_on_both_streams_is_a_channel_fault_not_a_success() {
        // 「成功退出且什么都没回」在这条通道上不是正常态：语句可能根本没到达 JVM。
        let outcome = classify(Some(0), "", "");
        assert!(
            matches!(outcome, JcmdOutcome::ChannelFault { .. }),
            "双流皆空必须披露为通道故障：{outcome:?}"
        );
    }

    #[test]
    fn a_nonzero_exit_without_a_known_needle_is_reported_not_guessed() {
        let outcome = classify(Some(2), "79600:\nSomething never seen before\n", "");
        assert!(
            matches!(outcome, JcmdOutcome::ChannelFault { .. }),
            "未知非零码不得被猜成 Executed：{outcome:?}"
        );
    }

    #[test]
    fn values_that_can_close_their_own_quote_are_refused() {
        // 注入面：JVM 侧会对语句再分词一次，一个多余的引号能把后续内容变成新参数。
        let error = quote_statement("JFR.start", &[("name", "evil\" x=1")])
            .expect_err("带引号的值必须被拒");
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::InvalidInput);
        assert!(error.summary().contains("不安全字符"));
        for (key, value) in [
            ("name", "back\\slash"),
            ("name", "line\nbreak"),
            ("name", "tab\there"),
        ] {
            let error = quote_statement("JFR.start", &[(key, value)])
                .expect_err("含不安全字符的值必须被拒");
            assert_eq!(
                error.kind(),
                jpa_kernel::ErrorKind::InvalidInput,
                "{key}={value}"
            );
        }
    }

    #[test]
    fn a_name_with_spaces_is_quoted_as_one_value() {
        let statement = quote_statement("JFR.dump", &[("name", "My Recording")]).expect("应可组装");
        assert_eq!(statement, "JFR.dump name=\"My Recording\"");
        // 不带空格的值不加引号：实测两臂的 `JFR.check` 对 8 会回显带引号的名字，
        // 我们自己发出的语句必须与 JDK 文档示例同形，避免把差异引入解析侧。
        assert_eq!(
            quote_statement("JFR.start", &[("settings", "default")]).expect("应可组装"),
            "JFR.start settings=default"
        );
    }

    #[test]
    fn a_bare_flag_carries_no_equals_sign() {
        let statement = quote_statement(
            "GC.heap_dump",
            &[("-all", ""), ("filename", "/tmp/a.hprof")],
        )
        .expect("应可组装");
        assert_eq!(statement, "GC.heap_dump -all filename=/tmp/a.hprof");
    }

    #[test]
    fn a_bare_flag_cannot_smuggle_an_extra_parameter() {
        // 形如 `-all` 的位置可以不带值，但绝不能携带额外 token：“参数名”
        // 带空白就是直接拼出一条新参数，与引号关闭同一注入面。
        for key in ["-all x=1", "-all\ty", "-a\"ll"] {
            let error = quote_statement("GC.heap_dump", &[(key, "")])
                .expect_err("裸标志不得携带空白或引号");
            assert_eq!(error.kind(), jpa_kernel::ErrorKind::InvalidInput, "{key:?}");
        }
    }

    #[test]
    fn needles_are_reported_as_a_closed_set() {
        // 反证「针表随手加一条就没人看」：这张表的可枚举性是 §16.4 逐臂核对的输入。
        let set = needles();
        assert!(set.contains("Unknown diagnostic command"));
        assert!(set.contains("File exists"));
        assert!(set.len() >= 20, "针表不得被裁剪：{}", set.len());
        // 集合与有序视图必须同源：少了任何一个元素就是「有条针只存在于一种视图里」。
        let ordered = needles_ordered();
        assert_eq!(
            ordered.len(),
            set.len(),
            "有序视图与集合基数不等（有重复针）"
        );
        for needle in &ordered {
            assert!(set.contains(needle), "针 {needle} 只在一份视图里");
        }
        // attach 针必须排在前段，否则会把「连不上」误报成「录制不存在」。
        let attach_at = ordered
            .iter()
            .position(|n| *n == "AttachNotSupportedException")
            .expect("attach 针必须在表里");
        let found_at = ordered
            .iter()
            .position(|n| *n == "Could not find")
            .expect("JVM 侧针必须在表里");
        assert!(
            attach_at < found_at,
            "判定顺序倒置：{attach_at} vs {found_at}"
        );
    }

    #[test]
    fn a_missing_jcmd_is_refused_before_any_attach_is_attempted() {
        let error = JcmdChannel::new("/nonexistent/jcmd", StdDuration::from_secs(5))
            .expect_err("缺 jcmd 必须立刻报错");
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::UnsupportedVersion);
        assert!(error.summary().contains("JRE 不含 jcmd"));
    }

    #[test]
    fn a_zero_timeout_is_refused_instead_of_judging_every_call_late() {
        let temp = tempfile::NamedTempFile::new().expect("需要一个存在的文件");
        let error = JcmdChannel::new(temp.path(), StdDuration::ZERO).expect_err("零超时是配置错误");
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::InvalidInput);
    }

    #[test]
    fn the_program_label_never_leaks_the_full_path() {
        // 报告与审计里只留 basename：路径含用户名（入口文档 §7 的脱敏面）。
        let temp = tempfile::NamedTempFile::new().expect("需要一个存在的文件");
        let channel = JcmdChannel::new(temp.path(), StdDuration::from_secs(5)).expect("应可构造");
        let label = channel.program_label();
        assert!(
            !label.contains('/'),
            "label 泄露了完整路径：{label}（临时目录含用户名）"
        );
        assert_eq!(
            label,
            temp.path()
                .file_name()
                .expect("临时文件有 basename")
                .to_string_lossy()
        );
    }

    /// 写一个可执行的 `/bin/sh` 脚本到临时文件（三条真子进程用例共用）。
    ///
    /// **整族 `#[cfg(unix)]`**：夹具依赖 `/bin/sh`、`/bin/chmod` 以及「子进程 exit 后
    /// 孙进程仍握着 stdout 写端」这套 POSIX 管道语义，Windows 上无对应物（实测
    /// `Command::new("/bin/chmod")` 直接 `Os { code: 3, kind: NotFound }`）。缺的是
    /// **夹具形态**而不是被测行为——超时必杀、不留僵尸、有界取数三条进程纪律在本平台
    /// 同样成立，但换一套夹具（`cmd.exe /c`）验的就不是同一条判据了。按 R-84
    /// 「可编译 ≠ 可运行」登记为平台缺臂（P9 入口文档），不做假等价。
    #[cfg(unix)]
    fn executable_script(content: &str) -> std::path::PathBuf {
        use std::io::Write;
        let mut file = tempfile::NamedTempFile::new().expect("临时文件");
        file.write_all(content.as_bytes()).expect("写入脚本");
        file.flush().expect("刷新");
        let path = file.path().to_path_buf();
        std::process::Command::new("/bin/chmod")
            .arg("+x")
            .arg(&path)
            .status()
            .expect("chmod 可用");
        // 临时文件必须在脚本路径被使用前沿命：这里把所有权转出去。
        let leaked = path.clone();
        std::mem::forget(file);
        leaked
    }

    #[cfg(unix)]
    #[test]
    fn a_real_subprocess_timeout_kills_and_reaps_the_child() {
        // 用 `/bin/sh` 冒充 jcmd：本模块的进程纪律（超时必杀、不留僵尸、不挂调用方）
        // 与它跑的是不是 jcmd 无关，因此可以在没有 JDK 的 CI 上验。
        let path = executable_script("#!/bin/sh\nsleep 30\n");
        let mut channel = JcmdChannel::new(&path, StdDuration::from_millis(300)).expect("构造");
        let started = Instant::now();
        let error = channel
            .run(1234, "JFR.check")
            .expect_err("sleep 30 必须超时");
        assert_eq!(error.kind(), jpa_kernel::ErrorKind::Timeout);
        assert!(
            started.elapsed() < StdDuration::from_secs(5),
            "超时后不得等满 sleep"
        );
        assert!(error.summary().contains("目标 JVM 不受影响"));
    }

    #[cfg(unix)]
    #[test]
    fn a_real_subprocess_reply_is_captured_and_classified() {
        let path = executable_script(
            "#!/bin/sh\necho \"1234:\"\necho \"Recording 1: name=x (running)\"\n",
        );
        let mut channel = JcmdChannel::new(&path, StdDuration::from_secs(10)).expect("构造");
        let reply = channel.run(1234, "JFR.check").expect("应成功");
        assert_eq!(reply.exit_code, Some(0));
        assert!(reply.outcome().is_success());
        // **D-245** 的反证面：子进程已退、无孙进程握管 ⇒ 正文不得被标成未收全。
        // 首版宽限期只有 200 ms，全 workspace 并发跑时这里会拿到截断文本——
        // 那测的是宿主调度负载，不是本模块的进程纪律（同一坑 D-188 已经记过一次）。
        assert!(
            !reply.stdout.contains("未到 EOF"),
            "正常收尾的回复被误标为未收全，说明读线程宽限期不够：{}",
            reply.stdout
        );
        assert_eq!(reply.body(), "Recording 1: name=x (running)");
    }

    #[cfg(unix)]
    #[test]
    fn a_grandchild_holding_the_pipe_does_not_block_the_caller() {
        // 反证「join 读线程」的挂死形状：子进程立即 exit，但后台孙子仍握着 stdout 写端，
        // 并且要等满 30 s 才落下见证文件。有界取数必须在宽限期内返已有字节、把「未收全」
        // 写进返回值，并且**绝不等孙进程**。
        //
        // 反证义务由两条与时序无关的判据承担（JPA-07-009 §6.4「只换夹具，不换阈值」的
        // 合规形态）：
        //   1. 返回值必须自带「未到 EOF」的披露 —— 实现若改回 `JoinHandle::join()` 并
        //      在拿到 EOF 后返回，这条直接判红；
        //   2. 返回那一刻见证文件必须还不存在 —— `join` 只能等到孙进程退出才拿到 EOF，
        //      而写文件 happens-before 它退出，故退化形状必然让文件先出现。这是顺序见证，
        //      不看耗时。
        // 墙钟上界只用来「别把整轮测试挂住」，不作为反证：其值取通道超时的一半（阈值
        // 来源写明，符合 §6.4），与实测 0.82 s 之间留 6 倍余量以吸收同机并发跑用例时的
        // 调度排队 —— 首版写死 3 s 在全 workspace 并发下被打到 3.128 s 判红，那测的是宿主
        // 负载而不是本模块纪律（登记见入口文档 D-188）。
        const GRANDCHILD_HOLD_SECS: u64 = 30;
        const CHANNEL_TIMEOUT: StdDuration = StdDuration::from_secs(10);
        let path = executable_script(&format!(
            "#!/bin/sh\necho \"1234:\"\necho \"Recording 1: name=x (running)\"\n( sleep {GRANDCHILD_HOLD_SECS}; : > \"${{0}}.done\" ) &\nexit 0\n",
        ));
        let marker = format!("{}.done", path.display());
        let mut channel = JcmdChannel::new(&path, CHANNEL_TIMEOUT).expect("构造");
        let started = Instant::now();
        let reply = channel
            .run(1234, "JFR.check")
            .expect("子进程已退，不得当成超时");
        let elapsed = started.elapsed();
        assert!(
            reply.stdout.contains("未到 EOF"),
            "孙子进程仍握着写端，返回值必须披露未收全而不是静默返回：{}",
            reply.stdout
        );
        assert!(
            !std::path::Path::new(&marker).exists(),
            "返回时孙进程已退出 ⇒ 调用方等到了 EOF，`join` 的挂死形状回来了（夹具握着管道              {GRANDCHILD_HOLD_SECS} s，正常路径不可能看到见证文件）：{marker}"
        );
        assert!(
            reply.body().contains("Recording 1"),
            "已写出的正文不得丢：{}",
            reply.body()
        );
        assert!(
            elapsed < CHANNEL_TIMEOUT / 2,
            "墙钟 {elapsed:?} 越过通道超时的一半：孙进程要到第 {GRANDCHILD_HOLD_SECS} 秒才退，退化形状必然越过本界"
        );
        assert!(
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX) >= reply.elapsed_ms,
            "elapsed_ms（{}）不得大于调用方实测的 {} ms",
            reply.elapsed_ms,
            elapsed.as_millis()
        );
        assert_eq!(reply.exit_code, Some(0));
    }

    #[test]
    fn a_missing_directory_is_a_refusal_and_not_an_executed_dump() {
        // 实测 8 臂：`GC.heap_dump <缺目录>/heap.hprof` 回 **rc=0** + 裸
        // `No such file or directory`。缺这条判据针就会把「一个字节都没写」判成
        // 执行成功，登记段随之登记一个不存在的产物。
        let outcome = classify(Some(0), "21326:\nHeap dump file created\n", "");
        assert_eq!(outcome, JcmdOutcome::Executed);
        let nodir = classify(Some(0), "21326:\nNo such file or directory\n", "");
        assert!(
            matches!(nodir, JcmdOutcome::Rejected { needle, .. } if needle == "No such file or directory"),
            "{nodir:?}"
        );
        // 21 臂同义但带前缀，两条针都必须命中（臂差不能让判据只认一种写法）
        let long = classify(
            Some(0),
            "21190:\nUnable to create /srv/x/nodir/heap.hprof: No such file or directory\n",
            "",
        );
        assert!(long_is_rejected(&long), "{long:?}");
    }

    /// 是否为「JVM 侧拒绝」（单独抽出来是为了让上面的断言只谈判据而不是谈 needle 名）。
    fn long_is_rejected(outcome: &JcmdOutcome) -> bool {
        matches!(
            outcome,
            JcmdOutcome::Rejected { needle, .. }
                if *needle == "No such file or directory" || *needle == "Unable to create"
        )
    }

    #[test]
    fn a_positional_path_is_quoted_as_one_token_and_a_spaced_path_is_refused() {
        let statement =
            quote_positional("GC.heap_dump", &["-all"], "/srv/jpa/heap.hprof").expect("合法");
        assert_eq!(statement, "GC.heap_dump -all /srv/jpa/heap.hprof");
        // 路径含空白 = 会被拆成两条参数（第二条被 JVM 当新标志），必须拒
        assert!(quote_positional("GC.heap_dump", &[], "/srv/jpa/heap x.hprof").is_err());
        assert!(quote_positional("GC.heap_dump", &["-all x=1"], "/srv/jpa/heap.hprof").is_err());
        assert!(quote_positional("GC.heap_dump", &["-all"], "/srv/jpa/\"heap.hprof").is_err());
        assert!(quote_positional("GC.heap_dump", &["-all"], "").is_err());
    }
}
