//! Bridge 进程监督：`java` 定位、classpath 拼装、启动、心跳、空闲超时、
//! 受控退出与资源回收（`JPA-03-002 §15.4 / §15.6 / §15.7`、`JPA-03-004 §5.4`）。
//!
//! # 本机实测：`java_home` 的返回值不能信，而且有**两种**错法（入口文档 §4 第 1 条已记，
//! 本轮 Stage 3 又实测到第二种，登记为 **D-127**）
//!
//! ```text
//! $ /usr/libexec/java_home            → temurin-21（default，与请求无关）
//! $ /usr/libexec/java_home -v 1.8     → /Library/Internet Plug-Ins/JavaAppletPlugin.plugin/Contents/Home
//! $ ls  <上者>/lib/tools.jar          → No such file or directory
//! $ /usr/libexec/java_home -V         → 列 3 台，其中 jdk1.8.0_202.jdk 才有 tools.jar
//! ```
//!
//! 第一种错法是「静默回退成 default JDK」；第二种更阴：**请求的版本号被满足了，但满足它
//! 的是一个 JRE**——Applet Plugin 那份 1.8 能跑 `java -version`、major 也确实是 8，
//! 却没有 `lib/tools.jar`，于是 Stage 5 的 `com.sun.tools.attach` 会在**运行期**才炸。
//! 结论落成两条硬要求：
//!
//! 1. **major 必须由 `"$java" -version` 实校**（[`probe_version`]），不接受目录名/符号链接推断；
//! 2. **attach 能力必须由文件系统实校**（[`JavaInstallation::has_attach_support`]），
//!    JDK 8 看 `lib/tools.jar`，JDK 9+ 看 `jmods/jdk.attach.jmod` 或 `lib/modules`。
//!    只看 major 会把一个 JRE 当成可用的桥宿主。
//!
//! # §15.6 八条进程安全在这里各落在哪
//!
//! | # | 规范原文 | 落点 |
//! |---|---|---|
//! | 1 | 标准输入输出或受控本地 IPC | [`BridgeSpec::pipes_only`]（默认形态，无端口） |
//! | 2 | 不暴露无必要网络服务 | 同上 + [`BridgeSpec::validate`] 拒绝 `-Dcom.sun.management.jmxremote.port` |
//! | 3 | 不在命令行参数中传递密码 | [`BridgeSpec::validate`] → [`arg_looks_secret_bearing`] |
//! | 4 | 凭据走受保护 IPC 通道 | 凭据不进 [`BridgeSpec::args`]，只能在 stdin 帧里（协议层） |
//! | 5 | 退出时清理连接和敏感数据 | [`Supervised::request_stop`] 先行、`Drop` 兜底 |
//! | 6 | 限制输出大小 | [`BridgeSpec::max_output_bytes`] + [`BridgeProcess::note_output`] |
//! | 7 | 限制运行时长 | [`BridgeSpec::max_runtime`] + [`BridgeProcess::observe`] |
//! | 8 | 对异常退出执行资源回收 | [`BridgeProcess::reap`] + [`BridgeProcess`] 的 `Drop` 兜底（泄 漏出去也会收），配 thread-local 存活计数 |
//!
//! # 为什么监督逻辑是泛型的
//!
//! 计划的风险表口径写明「crate 集成测试**只用录制夹具与假 bridge**」：真起 JVM 的单测
//! 在门禁里会随 load 抖动红灯。于是 [`BridgeProcess`] 监督的是 [`Supervised`] 而不是
//! 直接持有 `std::process::Child`——决策表（什么时候心跳算丢、什么时候该 kill）是纯逻辑，
//! 可以用假桥穷举；`std::process` 的接线只在 [`SystemChild`] 里出现一次。
//!
//! # 崩溃不得影响目标 JVM（DoD 硬条件）
//!
//! 桥是**独立** JVM 进程，与目标之间只有 attach 通道与 JMX 连接。本模块的任何失败
//! 都只表现为「一次采集失败 + 一条回收记录」（[`ReapOutcome`]），绝不向目标发信号——
//! [`SystemChild`] 里没有任何 `kill` 目标 PID 的路径，只有 `child.id()`（读，不是杀）。
//! 该声明不靠注释兑现：用例 [`tests::system_child_has_no_channel_to_the_target`] 直接
//! 扫本文件非测试源码，钉住「全模块只有一处 `.kill()` 且落在 `self.child` 上」以及
//! 「`SystemChild` 只有一个字段」。
//!
//! # 内核错误分类里没有「环境不可用」这一类（入口文档 **D-129**）
//!
//! `kernel::ErrorKind` 定稿于 P1，只有 11 值（无 `EnvironmentUnavailable`），
//! `kernel::ExitCode` 只有 19 值（无 `EnvironmentNotSupported`）。新增一个 kind
//! 会连带打断 `enum_cardinality` 与 `error_code_label` 的既有基数断言，不属于 P7 范围
//! ⇒ 本模块只做**映射**，不改内核词表：
//!
//! | 本模块要表达的事实 | 落的组合 | 为何不是别的 |
//! |---|---|---|
//! | 没有合格的 Java 宿主 | `UnsupportedVersion` + `CapabilityUnsupported` | 真正不足的是「版本/attach 能力」，`parse_version_output` 已把 major 实校出来 |
//! | 规格违反 §15.6 安全约束 | `PermissionDenied` + `PolicyDenied` | 与 `security::approval::deny` 同一写法（仓库既有口径），不是自创一套 |
//! | 无法 exec / 启动 | `InternalFailure` + `GeneralFailure` | 走到这里说明 probe 过了而 exec 炸，是环境在我们脚下变了，不是版本不对 |
//! | `-version` 输出读不出 | `UnsupportedFormat` + `ParseFailure` | 不得把「我不认识这个输出」伪装成「这台 Java 不支持」 |

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use jpa_kernel::{Duration, ExitCode, JpaError};
use serde::{Deserialize, Serialize};

/// Bridge 侧最低 Java major（`JPA-03-002 §15.7`「若产品支持 Java 8 作为最低目标环境」）。
pub const BRIDGE_MIN_JAVA_MAJOR: u32 = 8;

/// 默认空闲超时：桥在没有任何请求的情况下多久自行退出（§15.6 第 7 条的运行时长面）。
///
/// 60 s 的取值理由：一次交互式监控会话的两次手动操作之间不会冷到 60 s，
/// 而一个被遗忘的桥最多只会多活 60 s（每次是 30–80 MB 的 RSS，不得长挂）。
pub const DEFAULT_IDLE_TIMEOUT_SECONDS: i64 = 60;

/// 默认单次会话最长运行时长（超时即走受控终止而不是硬杀）。
pub const DEFAULT_MAX_RUNTIME_SECONDS: i64 = 600;

/// 默认桥输出上限（字节）。
///
/// 与 `protocol::MAX_FRAME_BYTES` 同量级但更大：桥除了帧还会往 stderr 写诊断文本，
/// 收不住就会把内存吃成一个无界 `String`（§15.6 第 6 条）。
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 16 * 1024 * 1024;

// ───────────────────────────── `-version` 解析 ─────────────────────────────

/// 一次 `"$java" -version` 的解析结论。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JavaFacts {
    /// 主版本号（`1.8.0_202` 归一为 **8**，不是 1）
    pub major: u32,
    /// 引号内的原始版本串
    pub raw_version: String,
    /// 运行时环境行（vendor 证据，如 `OpenJDK Runtime Environment Temurin-…`）
    pub runtime_line: Option<String>,
    /// 虚拟机行（如 `OpenJDK 64-Bit Server VM …`）
    pub vm_line: Option<String>,
}

impl JavaFacts {
    /// 是否满足最低 major。
    #[must_use]
    pub const fn meets(&self, min_major: u32) -> bool {
        self.major >= min_major
    }

    /// 是否为 JDK 8 世代（`1.x` 命名 ⇒ attach 走 `tools.jar`，9+ 走模块）。
    #[must_use]
    pub const fn is_pre_module_jdk(&self) -> bool {
        self.major < 9
    }
}

/// 解析 `-version` 的**合并输出**（Java 把它写到 stderr，故调用方必须 2>&1 合并读）。
///
/// 三行示例来自本机两臂的实录（Temurin 21 arm64 与 Oracle 8u202 x86_64），
/// 用例 [`tests::both_local_jdk_arms_parse_from_recorded_output`] 直接拿它们当夹具。
#[must_use]
pub fn parse_version_output(text: &str) -> Option<JavaFacts> {
    let mut raw_version: Option<(String, String)> = None;
    let mut runtime_line = None;
    let mut vm_line = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if raw_version.is_none() {
            if let Some(found) = extract_quoted(trimmed, &["java version", "openjdk version"]) {
                raw_version = Some(found);
                continue;
            }
        }
        if runtime_line.is_none() && trimmed.contains("Runtime Environment") {
            runtime_line = Some(trimmed.to_owned());
            continue;
        }
        if vm_line.is_none() && trimmed.contains("VM ") {
            vm_line = Some(trimmed.to_owned());
        }
    }
    let (label, value) = raw_version?;
    let _ = label;
    Some(JavaFacts {
        major: normalize_major(&value)?,
        raw_version: value,
        runtime_line,
        vm_line,
    })
}

/// 找出第一个匹配前缀后的双引号内容。
fn extract_quoted(line: &str, prefixes: &[&'static str]) -> Option<(String, String)> {
    for prefix in prefixes {
        let Some(rest) = line.strip_prefix(prefix) else {
            continue;
        };
        // 缺闭合引号时继续试下一个前缀，而不是让一个 `?` 把整轮扫描判死
        // （`openjdk version "21` 这种截断行在管道里真实出现过）。
        let Some(value) = between_quotes(rest) else {
            continue;
        };
        if !value.is_empty() {
            return Some(((*prefix).to_owned(), value));
        }
    }
    None
}

/// 取第一段成对双引号之间的内容；不成对为 `None`。
fn between_quotes(text: &str) -> Option<String> {
    let open = text.find('"')?;
    let after_open = &text[open + 1..];
    let close = after_open.find('"')?;
    Some(after_open[..close].to_owned())
}

/// `1.8.0_202` → 8；`21.0.13.1` → 21；`9` → 9。
fn normalize_major(raw: &str) -> Option<u32> {
    let head = raw.split(['-', '_']).next().unwrap_or(raw);
    let mut parts = head.split('.').filter_map(|part| part.parse::<u32>().ok());
    let first = parts.next()?;
    if first == 1 {
        // 老式命名：1.8.0_202 的「主版本」是第二段。缺第二段就当不可判。
        parts.next()
    } else {
        Some(first)
    }
}

/// 从 `/usr/libexec/java_home -V` 的**人读输出**里取出候选 home。
///
/// 只取路径段，不取它给的版本标注——标注正是不可信的那部分（模块头第 2 种错法）。
#[must_use]
pub fn parse_java_home_listing(text: &str) -> Vec<PathBuf> {
    text.lines()
        .filter_map(|line| {
            let tail = line.trim_end();
            // 形如：`    1.8.202.08 (x86_64) "Oracle" - "Java" /Library/…/Home`
            let (_, after_quote) = tail.rsplit_once("\" ")?;
            let candidate = after_quote.trim();
            if candidate.starts_with('/') && candidate.ends_with("/Home") {
                Some(PathBuf::from(candidate))
            } else {
                None
            }
        })
        .collect()
}

// ───────────────────────────── 候选 JDK 与 attach 能力 ─────────────────────────────

/// 一台被实校过的 Java 安装。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JavaInstallation {
    /// `JAVA_HOME` 形态的目录
    pub home: PathBuf,
    /// `java` 可执行路径
    pub java: PathBuf,
    /// `-version` 实校结果
    pub facts: JavaFacts,
    /// JDK 8 臂的 `lib/tools.jar` 是否在位
    pub tools_jar: Option<PathBuf>,
    /// JDK 9+ 臂的 `jmods/jdk.attach.jmod` 是否在位
    pub attach_module: Option<PathBuf>,
}

impl JavaInstallation {
    /// 由 home + 已实校的 facts 构造，文件系统能力**当场探测**。
    #[must_use]
    pub fn probe(home: PathBuf, java: PathBuf, facts: JavaFacts) -> Self {
        let candidate = home.join("lib").join("tools.jar");
        let tools_jar = candidate.is_file().then_some(candidate);
        let module = home.join("jmods").join("jdk.attach.jmod");
        let attach_module = module.is_file().then_some(module);
        Self {
            home,
            java,
            facts,
            tools_jar,
            attach_module,
        }
    }

    /// 该安装能否承载 attach 型桥（`JPA-03-004 §5.1` 的架构前提）。
    ///
    /// 只看 major 会放过一个 JRE（模块头 D-127 的实测正是这种），故必须看文件系统。
    #[must_use]
    pub fn has_attach_support(&self) -> bool {
        if self.facts.is_pre_module_jdk() {
            self.tools_jar.is_some()
        } else {
            self.attach_module.is_some() || self.home.join("lib").join("modules").is_file()
        }
    }

    /// 不可 attach 的原因串（§16.5 第 2 条「权限失败可识别」的同类面：缺能力也要可识别）。
    #[must_use]
    pub fn attach_gap(&self) -> Option<&'static str> {
        if self.has_attach_support() {
            return None;
        }
        Some(if self.facts.is_pre_module_jdk() {
            "JDK 8 世代但 lib/tools.jar 缺席（这是一个 JRE，不能承载 com.sun.tools.attach）"
        } else {
            "JDK 9+ 世代但 jdk.attach 模块不可见"
        })
    }

    /// 桥的 classpath：JDK 8 需要把 `tools.jar` 拼进去，9+ 不需要（模块天然在）。
    ///
    /// `JPA-03-002 §15.3` 的「Bridge 不落库、不分析」不在此体现——那是主类的职责；
    /// 本函数只保证「同一个 JAR 在两臂都能编译与运行」。
    #[must_use]
    pub fn classpath_for_bridge(&self, bridge_jar: &Path) -> Vec<PathBuf> {
        let mut entries = vec![bridge_jar.to_path_buf()];
        if let Some(tools) = &self.tools_jar {
            entries.push(tools.clone());
        }
        entries
    }

    /// 把 classpath 拼成 `-cp a:b`（分隔符取 [`CLASSPATH_SEPARATOR`]）。
    #[must_use]
    pub fn classpath_flag(&self, entries: &[PathBuf]) -> Option<String> {
        if entries.is_empty() {
            return None;
        }
        let joined = entries
            .iter()
            .map(|entry| entry.display().to_string())
            .collect::<Vec<_>>()
            .join(CLASSPATH_SEPARATOR);
        Some(joined)
    }
}

/// classpath 分隔符：Java 用的是自己的 `File.pathSeparator`，**不是** `std::path::MAIN_SEPARATOR`。
///
/// 拿 `MAIN_SEPARATOR_STR` 当 classpath 分隔符是一个看上去自适应、Windows 上直接坏掉
/// 的写法（它在 Windows 上是 `\`）。POC-18 的 Windows 臂只跑 `cargo check`，
/// 所以这条正确性只能靠构造挡住而不是靠实跑发现。
#[cfg(windows)]
const CLASSPATH_SEPARATOR: &str = ";";
/// 非 Windows 上的 classpath 分隔符。
#[cfg(not(windows))]
const CLASSPATH_SEPARATOR: &str = ":";

/// 桥宿主可接受的最低 JDK 主版本（attach 通道需要 `com.sun.tools.attach`）。
///
/// # 为什么它是一个命名常量而不是调用点的字面量
///
/// JPA-07-010 §4.3 要求九版本对象里有一类 **External Tool Compatibility Version**，
/// 而 `jpa version` 必须给出**代码真拦的那条界**而不是文档里另写一遍的数——写三处
/// `select_installation(_, 8, true)` 再在发布说明里手拄一个「JDK 8+」，两边一改就
/// 静默分叉。故本常量是该界的**唯一**代码落点（三个生产调用点均引用它）。
///
/// # 与 07-007 §2.1 的分工（不是越界）
///
/// §2.1 把「第三方工具版本」**声明**交给发布配置（`scripts/release/target-matrix.tsv`），
/// 本常量不是声明而是**运行期下限**：低于它 attach 路径在机制上就不存在（JDK 7 及更早
/// 没有可依赖的 attach API），属于代码正确性而非产品策略。两者靠
/// `crates/app-cli/tests/version_surface.rs` 的一致性用例钉在一起。
pub const MIN_BRIDGE_JDK_MAJOR: u32 = 8;

/// 从候选里挑一台满足 `min_major` 且（可选）可 attach 的安装。
///
/// **按输入顺序取第一台合格的**，不排序：排序会把「用户显式指定的 JAVA_HOME」与
/// 「扫描出来的默认臂」混成一锅。调用方负责把优先级排进 candidates（本机是
/// `JAVA_HOME` → `java_home -v <major>` → `java_home -V` 全表 → `PATH` 上的 `java`）。
pub fn select_installation(
    candidates: &[JavaInstallation],
    min_major: u32,
    require_attach: bool,
) -> Result<JavaInstallation, JpaError> {
    let mut below = 0_usize;
    let mut attach_missing = 0_usize;
    for candidate in candidates {
        if !candidate.facts.meets(min_major) {
            below += 1;
            continue;
        }
        if require_attach && !candidate.has_attach_support() {
            attach_missing += 1;
            continue;
        }
        return Ok(candidate.clone());
    }
    Err(JpaError::unsupported_version(format!(
        "没有可用的 Java 宿主：候选 {} 台，其中 major 不足 {} 台、major 够但不能 attach {} 台",
        candidates.len(),
        below,
        attach_missing
    ))
    .with_exit_code(ExitCode::CapabilityUnsupported)
    .with_module("jpa-collector-core::bridge")
    .with_operation("select_installation")
    .with_diagnostic("min_major", min_major.to_string())
    .with_diagnostic("require_attach", require_attach.to_string())
    .with_diagnostic("candidates", candidates.len().to_string()))
}

// ───────────────────────────── 启动规格 ─────────────────────────────

/// 一次桥启动的完整规格（§15.7「启动参数管理」的载体）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeSpec {
    /// 桥宿主 JVM
    pub installation: JavaInstallation,
    /// 主类（`com.jpa.bridge.JmxBridge` / `com.jpa.bridge.AttachBridge`）
    pub main_class: String,
    /// 除 classpath 之外的参数
    pub args: Vec<String>,
    /// 空闲超时（§15.6 第 7 条）
    pub idle_timeout: Duration,
    /// 最长运行时长（§15.6 第 7 条）
    pub max_runtime: Duration,
    /// 输出上限（§15.6 第 6 条）
    pub max_output_bytes: usize,
    /// 最低 Java major（§15.7「最低版本验证」）
    pub min_java_major: u32,
}

impl BridgeSpec {
    /// 以本机两臂的默认值构造（只走 stdin/stdout，无网络）。
    #[must_use]
    pub fn pipes_only(installation: JavaInstallation, main_class: impl Into<String>) -> Self {
        Self {
            installation,
            main_class: main_class.into(),
            args: Vec::new(),
            idle_timeout: Duration::from_nanos(DEFAULT_IDLE_TIMEOUT_SECONDS * 1_000_000_000),
            max_runtime: Duration::from_nanos(DEFAULT_MAX_RUNTIME_SECONDS * 1_000_000_000),
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            min_java_major: BRIDGE_MIN_JAVA_MAJOR,
        }
    }

    /// 校验规格（§15.6 第 2、3 条 + §15.7 最低版本验证）。
    ///
    /// 这一步必须在 `spawn` **之前**可调用（[`crate::contract::Collector::preflight`]
    /// 的零副作用要求：不能因为「参数里带了密码」就先起一个进程再报错）。
    pub fn validate(&self) -> Result<(), JpaError> {
        if !self.installation.facts.meets(self.min_java_major) {
            return Err(JpaError::unsupported_version(format!(
                "桥宿主 Java {} 低于最低要求 {}（JPA-03-002 §15.7 最低版本验证）",
                self.installation.facts.raw_version, self.min_java_major
            ))
            .with_module("jpa-collector-core::bridge")
            .with_operation("validate_spec"));
        }
        if self.main_class.trim().is_empty() {
            return Err(JpaError::invalid_input("桥主类不得为空")
                .with_module("jpa-collector-core::bridge")
                .with_operation("validate_spec"));
        }
        if self.max_output_bytes == 0 {
            return Err(JpaError::invalid_input(
                "输出上限为 0 等于「一字节都不给」，不是「不限制」；不限制不是可接受的策略",
            )
            .with_module("jpa-collector-core::bridge")
            .with_operation("validate_spec"));
        }
        if self.idle_timeout.is_negative() || self.max_runtime.is_negative() {
            return Err(JpaError::invalid_input("超时与运行时长不得为负")
                .with_module("jpa-collector-core::bridge")
                .with_operation("validate_spec"));
        }
        for arg in &self.args {
            if arg_looks_secret_bearing(arg) {
                return Err(JpaError::permission_denied(format!(
                    "命令行参数里出现疑似凭据：{arg}（JPA-03-002 §15.6 第 3 条禁止，凭据只能走 stdin 帧）"
                ))
                .with_exit_code(ExitCode::PolicyDenied)
                .with_module("jpa-collector-core::bridge")
                .with_operation("validate_spec"));
            }
            if arg_opens_unnecessary_port(arg) {
                return Err(JpaError::permission_denied(format!(
                    "桥启动参数打开了网络端口：{arg}（§15.6 第 2 条「不暴露无必要网络服务」；桥与核心之间只走 stdin/stdout）"
                ))
                .with_exit_code(ExitCode::PolicyDenied)
                .with_module("jpa-collector-core::bridge")
                .with_operation("validate_spec"));
            }
        }
        Ok(())
    }

    /// 当前 Unix 秒（监督逻辑的时钟；与 `budget::window_seconds` 同一理由——
    /// 内部窗口判定不借用 `kernel::Timestamp` 的可空归一化）。
    #[must_use]
    pub fn now_seconds() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs())
    }
}

/// 参数是否像携带了凭据（§15.6 第 3 条）。
///
/// 判定故意保守到「宁可误拒」：误拒只影响一次启动，漏放则把密码写进了
/// `ps` 输出与门禁日志（`redact-scan` 的暴露面）。
#[must_use]
pub fn arg_looks_secret_bearing(arg: &str) -> bool {
    let lowered = arg.to_lowercase();
    [
        "password",
        "passwd",
        "secret",
        "token",
        "credential",
        "-password=",
        "ssl.pwd",
    ]
    .iter()
    .any(|needle| lowered.contains(needle))
}

/// 参数是否打开了端口（§15.6 第 2 条）。
#[must_use]
pub fn arg_opens_unnecessary_port(arg: &str) -> bool {
    let lowered = arg.to_lowercase();
    lowered.contains("jmxremote.port")
        || lowered.contains("jmxremote.ssl=false")
        || lowered.contains("--agentlib:jdwp")
}

// ───────────────────────────── 监督 ─────────────────────────────

/// 被监督进程的最小抽象。
///
/// 真实实现是 [`SystemChild`]（包 `std::process::Child`），测试实现是一个会按剧本
/// 退出/挂住的假桥。把抽象放在这里而不是让 `BridgeProcess` 直接持有 `Child`，
/// 是为了让「kill 前先看退出码」这种纪律**可被穷举测试**——真进程的退出时序不可控，
/// 用它做断言就是计划风险表里那条「真 JVM 在线测试不稳定」。
pub trait Supervised: Send {
    /// 进程号（未启动为 `None`）。
    fn pid(&self) -> Option<u32>;

    /// **非阻塞**地看退出码：`None` 表示仍在运行。
    ///
    /// 这是 §15.6 第 8 条与「kill 前先看退出码」的唯一入口：任何回收路径都必须
    /// 先调过它，否则我们永远无法区分「我们杀了它」与「它自己退了」。
    fn try_exit_code(&mut self) -> Option<i64>;

    /// 优雅停止（写一行 stop 帧 / SIGTERM 的抽象）。
    fn request_stop(&mut self);

    /// 硬终止（只在 `request_stop` 之后、且已确认仍在跑时才允许）。
    fn force_kill(&mut self);

    /// 本抽象是否**从不**向目标 JVM 发信号（DoD 硬条件的结构面）。
    ///
    /// 默认 `true` 是一个契约声明而不是事实陈述：实现者若引入了杀目标的能力，
    /// 必须把它翻成 `false`，用例 [`tests::no_supervisor_is_allowed_to_touch_the_target`]
    /// 会把「声明与实现不一致」变成红灯（见 `SystemChild` 的注释）。
    fn never_signals_the_target(&self) -> bool {
        true
    }
}

/// 监督者的判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum BridgeAction {
    /// 一切正常
    Keep,
    /// 心跳超时（进入 `HeartbeatLost`，由上层决定是否重试）
    HeartbeatLost,
    /// 空闲超时到点，请求优雅退出
    IdleElapsed,
    /// 最长运行时长到点，请求优雅退出
    RuntimeElapsed,
    /// 输出超限，立即硬终止（继续读只会把内存吃光）
    OutputExceeded,
    /// 进程已自行退出
    Exited,
}

impl BridgeAction {
    /// 规范标签（判定表与 CLI 输出用）。
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            BridgeAction::Keep => "KEEP",
            BridgeAction::HeartbeatLost => "HEARTBEAT_LOST",
            BridgeAction::IdleElapsed => "IDLE_ELAPSED",
            BridgeAction::RuntimeElapsed => "RUNTIME_ELAPSED",
            BridgeAction::OutputExceeded => "OUTPUT_EXCEEDED",
            BridgeAction::Exited => "EXITED",
        }
    }

    /// 是否要求终止进程。
    ///
    /// `HeartbeatLost` **不在**本集合里：它是「这个桥已经不可信」而不是「该杀它」。
    /// 把两者合流会造成两个后果：① `observe` 立即把阶段盖成 `Stopping`，上层再也
    /// 分不清「心跳抖动后恢复了」与「已被回收」；② 一次 GC 长暂停引起的心跳缺席
    /// 会被当成崩溃处理，而 `JPA-09-004 §16.5` 第 3 条要的正是「桥挂了」与
    /// 「目标退了」不同形。是否升级为终止由上层看阶段自己决定。
    #[must_use]
    pub const fn requires_termination(self) -> bool {
        !matches!(
            self,
            BridgeAction::Keep | BridgeAction::Exited | BridgeAction::HeartbeatLost
        )
    }
}

/// 回收结论（§15.6 第 8 条的可见面）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ReapOutcome {
    /// 未启动，无事可回收
    NotStarted,
    /// 自行退出，退出码已知
    ExitedCleanly {
        /// 退出码
        code: i64,
    },
    /// 优雅停止后被观察到退出
    StoppedGracefully {
        /// 退出码
        code: i64,
    },
    /// 已发优雅停止请求，但宽限期未到——**不是结论**，必须再轮一次
    /// （拿它当「已成功优雅停止」就是本轮自查出的那个伪码 `code: -1` 的真身）。
    StopRequested,
    /// 等待优雅退出超时，升级为硬杀
    KilledAfterGrace {
        /// 硬杀前观察到的退出码（`None` = 仍未退出）
        code: Option<i64>,
    },
    /// 硬杀后仍然收不到退出码（僵尸候选，必须进风险表）
    ZombieSuspected {
        /// 观察到的退出码（通常没有）
        code: Option<i64>,
    },
    /// 以非零码异常退出（崩溃臂）
    Crashed {
        /// 退出码或信号编号
        code: i64,
    },
}

impl ReapOutcome {
    /// 是否属于「已确认回收」。
    #[must_use]
    pub const fn is_reclaimed(self) -> bool {
        matches!(
            self,
            ReapOutcome::NotStarted
                | ReapOutcome::ExitedCleanly { .. }
                | ReapOutcome::StoppedGracefully { .. }
                | ReapOutcome::KilledAfterGrace { code: Some(_) }
                | ReapOutcome::Crashed { .. }
        )
    }

    /// 是否必须进审计（异常路径）。
    #[must_use]
    pub const fn needs_audit(self) -> bool {
        matches!(
            self,
            ReapOutcome::KilledAfterGrace { .. }
                | ReapOutcome::ZombieSuspected { .. }
                | ReapOutcome::Crashed { .. }
        )
    }

    /// 是否为「本轮无结论」（还不能当成回收完成）。
    #[must_use]
    pub const fn is_pending(self) -> bool {
        matches!(self, ReapOutcome::StopRequested)
    }
}

// 存活桥的进程内计数（thread-local）+ 跨线程总量。
//
// 这是计划 §Stage 3 原文「帧内度量必须 thread-local」的桥侧对应物：泄漏断言必须
// 能归因到「本线程本会话起了几个桥、收了几个」，否则并发测试会互相污染
// （POC-15 的教训，既造假红又造假绿）。跨线程反证用例是
// `crates/collector-core/tests/counters.rs::bridge_counters_are_thread_local`。
//
// （这里用 `//` 而不是 `///`：`thread_local!` 不吸收文档注释，写 `///` 会得一个
// `unused_doc_comment` 而文档并不会出现在任何生成页上——写了等于没写。）
thread_local! {
    static BRIDGE_SPAWNED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static BRIDGE_REAPED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// 进程级桥计数（只用于总量画像）。
pub mod process_totals {
    use std::sync::atomic::{AtomicU64, Ordering};

    /// 累计启动次数。
    pub static SPAWNED: AtomicU64 = AtomicU64::new(0);
    /// 累计回收次数。
    pub static REAPED: AtomicU64 = AtomicU64::new(0);

    /// `(启动, 回收)` 快照。
    #[must_use]
    pub fn snapshot() -> (u64, u64) {
        (
            SPAWNED.load(Ordering::Relaxed),
            REAPED.load(Ordering::Relaxed),
        )
    }
}

/// 本线程的桥启动/回收计数。
#[must_use]
pub fn thread_bridge_counters() -> (u64, u64) {
    (
        BRIDGE_SPAWNED.with(std::cell::Cell::get),
        BRIDGE_REAPED.with(std::cell::Cell::get),
    )
}

/// 清零本线程计数（一次会话开始前）。
pub fn reset_thread_bridge_counters() {
    BRIDGE_SPAWNED.with(|counter| counter.set(0));
    BRIDGE_REAPED.with(|counter| counter.set(0));
}

fn note_spawn() {
    BRIDGE_SPAWNED.with(|counter| counter.set(counter.get().saturating_add(1)));
    process_totals::SPAWNED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

fn note_reaped() {
    BRIDGE_REAPED.with(|counter| counter.set(counter.get().saturating_add(1)));
    process_totals::REAPED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// 监督器状态（转移表唯一在此，`contract::SessionState` 不重复它）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgePhase {
    /// 尚未启动
    NotStarted,
    /// 已启动且在跑
    Running,
    /// 心跳丢失（仍在跑，但已经不可信）
    HeartbeatLost,
    /// 已请求优雅停止
    Stopping,
    /// 已回收（含崩溃）
    Reclaimed,
}

impl BridgePhase {
    /// 是否还持有子进程。
    #[must_use]
    pub const fn holds_process(self) -> bool {
        matches!(self, BridgePhase::Running | BridgePhase::HeartbeatLost)
    }
}

/// 一个被监督的桥进程。
#[derive(Debug)]
pub struct BridgeProcess<S: Supervised> {
    spec: BridgeSpec,
    child: S,
    phase: BridgePhase,
    started_at_secs: u64,
    last_request_secs: u64,
    last_heartbeat_secs: u64,
    output_bytes: usize,
    last_action: BridgeAction,
    reaped: Option<ReapOutcome>,
}

impl<S: Supervised> BridgeProcess<S> {
    /// 接管一个已启动的子进程（启动本身由各 collector 的 `start` 负责）。
    #[must_use]
    pub fn new(spec: BridgeSpec, child: S, now_secs: u64) -> Self {
        note_spawn();
        Self {
            spec,
            child,
            phase: BridgePhase::Running,
            started_at_secs: now_secs,
            last_request_secs: now_secs,
            last_heartbeat_secs: now_secs,
            output_bytes: 0,
            last_action: BridgeAction::Keep,
            reaped: None,
        }
    }

    /// 当前阶段。
    #[must_use]
    pub const fn phase(&self) -> BridgePhase {
        self.phase
    }

    /// 最近一次判定。
    #[must_use]
    pub const fn last_action(&self) -> BridgeAction {
        self.last_action
    }

    /// 回收结论（未回收为 `None`）。
    #[must_use]
    pub const fn reap_outcome(&self) -> Option<ReapOutcome> {
        self.reaped
    }

    /// 已读输出字节数。
    #[must_use]
    pub const fn output_bytes(&self) -> usize {
        self.output_bytes
    }

    /// 桥自己的 PID（不是目标 JVM 的——混用会让「桥崩了」与「目标退了」同形，
    /// 而 `JPA-09-004 §16.5` 第 3 条正是要区分这两件事）。
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        self.child.pid()
    }

    /// 记录一次请求（重置空闲计时）。
    pub fn note_request(&mut self, now_secs: u64) {
        self.last_request_secs = now_secs;
    }

    /// 记录一帧心跳（重置心跳计时；心跳一到就把 `HeartbeatLost` 拉回 `Running`）。
    pub fn note_heartbeat(&mut self, now_secs: u64) {
        self.last_heartbeat_secs = now_secs;
        if self.phase == BridgePhase::HeartbeatLost {
            self.phase = BridgePhase::Running;
        }
    }

    /// 记一次输出读取；超限返回 [`BridgeAction::OutputExceeded`]（§15.6 第 6 条）。
    pub fn note_output(&mut self, bytes: usize) -> BridgeAction {
        self.output_bytes = self.output_bytes.saturating_add(bytes);
        if self.output_bytes > self.spec.max_output_bytes {
            self.last_action = BridgeAction::OutputExceeded;
            self.phase = BridgePhase::Stopping;
        }
        self.last_action
    }

    /// 一次监督判定（纯函数式：只读时钟与自身状态，不碰子进程）。
    ///
    /// 判定顺序是刻意的：**先看是否已经退出**，再看超限，最后才看时间。
    /// 反过来的话，一个已经自己退出的桥会被判成 `IdleElapsed`，于是上层会对一个
    /// 不存在的进程发信号——那正是「伪装成正常」的形状。
    pub fn observe(&mut self, now_secs: u64) -> BridgeAction {
        if let Some(code) = self.child.try_exit_code() {
            self.last_action = BridgeAction::Exited;
            self.phase = BridgePhase::Reclaimed;
            self.reaped = Some(if code == 0 {
                ReapOutcome::ExitedCleanly { code }
            } else {
                ReapOutcome::Crashed { code }
            });
            note_reaped();
            return self.last_action;
        }
        if self.phase == BridgePhase::Reclaimed {
            // try_exit_code 又报活着，但已判回收：这是实现不一致，保守留在 Reclaimed。
            self.last_action = BridgeAction::Exited;
            return self.last_action;
        }
        if self.output_bytes > self.spec.max_output_bytes {
            self.last_action = BridgeAction::OutputExceeded;
            return self.last_action;
        }
        let idle = now_secs.saturating_sub(self.last_request_secs);
        let heartbeat_age = now_secs.saturating_sub(self.last_heartbeat_secs);
        let runtime = now_secs.saturating_sub(self.started_at_secs);
        let idle_limit = self.spec.idle_timeout.as_secs().max(0) as u64;
        let runtime_limit = self.spec.max_runtime.as_secs().max(0) as u64;
        // 心跳上限取空闲上限的一半：心跳丢了要**早于**「决定不再需要这个桥」被察觉，
        // 否则一个挂了但没退的桥会被当成空闲正常回收，把崩溃读成干净退出。
        let heartbeat_limit = idle_limit / 2;
        self.last_action = if idle_limit > 0 && idle >= idle_limit {
            BridgeAction::IdleElapsed
        } else if runtime_limit > 0 && runtime >= runtime_limit {
            BridgeAction::RuntimeElapsed
        } else if heartbeat_limit > 0 && heartbeat_age >= heartbeat_limit {
            BridgeAction::HeartbeatLost
        } else {
            BridgeAction::Keep
        };
        if self.last_action == BridgeAction::HeartbeatLost && self.phase == BridgePhase::Running {
            self.phase = BridgePhase::HeartbeatLost;
        }
        if self.last_action.requires_termination() {
            self.phase = BridgePhase::Stopping;
        }
        self.last_action
    }

    /// 回收：先优雅停止，再硬杀，**且 kill 前先看退出码**（计划 §Stage 3 原文）。
    ///
    /// `grace_elapsed` 是调用方给出的「等待优雅退出的观察结果」而不是本函数内部的
    /// sleep：真实等待住在各 collector 的调度侧（超时由外层管，见 contract 模块头）。
    pub fn reap(&mut self, grace_elapsed: bool) -> ReapOutcome {
        if let Some(outcome) = self.reaped {
            return outcome;
        }
        if self.phase == BridgePhase::NotStarted {
            let outcome = ReapOutcome::NotStarted;
            self.phase = BridgePhase::Reclaimed;
            self.reaped = Some(outcome);
            return outcome;
        }
        // 第一看：已经退了就没有任何信号要发。
        if let Some(code) = self.child.try_exit_code() {
            return self.settle(code);
        }
        // 优雅停止只请一次：已在 Stopping 就不得重发——上层会按周期调 `reap(false)`，
        // 重发意味着向同一个桥灌入多行 stop 帧（而桥侧的 stop 处理不是幂等的）。
        if self.phase != BridgePhase::Stopping {
            self.child.request_stop();
            self.phase = BridgePhase::Stopping;
        }
        if let Some(code) = self.child.try_exit_code() {
            return self.settle(code);
        }
        if !grace_elapsed {
            // 宽限期未到：本轮不升级成硬杀，留给下一次 observe/reap。
            // **不进 `self.reaped`**——存了就会让后续 `reap(true)` 直接拿到缓存，
            // 一个「还没做的事」被记成「已经做完的结论」，硬杀永远发不出去。
            return ReapOutcome::StopRequested;
        }
        self.child.force_kill();
        match self.child.try_exit_code() {
            // 硬杀后拿到了退出码：这是「我们杀的」而不是「它优雅退的」，
            // 记成 `StoppedGracefully` 会把一条 §15.6 第 8 条的异常路径读成正常回收。
            Some(code) => {
                let outcome = ReapOutcome::KilledAfterGrace { code: Some(code) };
                self.phase = BridgePhase::Reclaimed;
                self.reaped = Some(outcome);
                note_reaped();
                outcome
            }
            None => {
                let outcome = ReapOutcome::ZombieSuspected { code: None };
                self.phase = BridgePhase::Reclaimed;
                self.reaped = Some(outcome);
                note_reaped();
                outcome
            }
        }
    }

    fn settle(&mut self, code: i64) -> ReapOutcome {
        let outcome = if self.phase == BridgePhase::Stopping {
            ReapOutcome::StoppedGracefully { code }
        } else if code == 0 {
            ReapOutcome::ExitedCleanly { code }
        } else {
            ReapOutcome::Crashed { code }
        };
        self.phase = BridgePhase::Reclaimed;
        self.reaped = Some(outcome);
        note_reaped();
        outcome
    }

    /// 借用规格（classpath/主类在 Stage 4 起还要用于拼命令）。
    #[must_use]
    pub const fn spec(&self) -> &BridgeSpec {
        &self.spec
    }
}

/// 兜底回收（§15.6 第 8 条；计划风险表「Bridge 子进程泄漏 / 僵尸 → 会话 Drop 必杀」）。
///
/// 只在「还持有进程」时动手，并且**绝不 panic**：这里已经在一个正在离开作用域的
/// 对象上，再抛一个 panic 会把一次采集失败升级成一次进程崩溃。宽限期在此不可知
/// （`Drop` 里不能 sleep，否则监督线程会被一个收尾卡住），故直接升级到 `force_kill`
/// ——与 `reap(true)` 同形。调用方要优雅停止就必须自己先调 `reap(false)`。
impl<S: Supervised> Drop for BridgeProcess<S> {
    fn drop(&mut self) {
        if self.reaped.is_some()
            || (!self.phase.holds_process() && self.phase != BridgePhase::Stopping)
        {
            return;
        }
        if self.child.try_exit_code().is_none() {
            self.child.request_stop();
            // 不能等：只再看一眼，仍活着就硬杀。
            if self.child.try_exit_code().is_none() {
                self.child.force_kill();
            }
        }
        self.reaped = Some(ReapOutcome::KilledAfterGrace { code: None });
        self.phase = BridgePhase::Reclaimed;
        note_reaped();
    }
}

/// `std::process::Child` 的适配器。
///
/// **它从不向目标 JVM 发信号**：本类型只持有桥自己的 `Child`，唯一的 kill 路径是
/// `child.kill()`（Unix 下等价于给该 PID 发 SIGKILL）。目标 JVM 的 PID 在本类型里
/// 没有对应字段，因此「误杀目标」在类型上装不出来——这与 `contract::TargetEnvironment`
/// 用具名字段挡住完整命令行是同一手法（第一道防线而不是最后一道）。
pub struct SystemChild {
    child: Child,
}

impl SystemChild {
    /// 包装一个已启动的子进程。
    #[must_use]
    pub const fn new(child: Child) -> Self {
        Self { child }
    }
}

impl Supervised for SystemChild {
    fn pid(&self) -> Option<u32> {
        Some(self.child.id())
    }

    fn try_exit_code(&mut self) -> Option<i64> {
        // `try_wait` 是非阻塞的：拿不到就是还在跑。这里必须**不**调 `wait()`，
        // 否则监督线程会挂在一次「看一眼」上，空闲超时永远读不到。
        self.child
            .try_wait()
            .ok()
            .flatten()
            .map(exit_status_to_code)
    }

    fn request_stop(&mut self) {
        // 优雅停止的载体是一行 stop 帧，写在协议侧由各 collector 的桥实现处理；
        // 这里没有 stdin 的所有权（`spawn` 时已 `Stdio::piped()` 并交给流侧），
        // 故本方法**不发信号**——真正的 SIGTERM 落在下面的 `force_kill`。
    }

    fn force_kill(&mut self) {
        let _ = self.child.kill();
    }
}

/// 把 `ExitStatus` 归一成一个 `i64`：Unix 下信号终止取负的信号号。
///
/// 保留信号信息而不是统一返 `-1`：一个被 SIGKILL 掉的桥与被 OOM 杀掉的桥在开销
/// 画像里是不同的事（计划 §Stage 3 「kill 前先看退出码」的另一半是「看了要记得」）。
#[must_use]
pub fn exit_status_to_code(status: std::process::ExitStatus) -> i64 {
    if let Some(code) = status.code() {
        i64::from(code)
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            status.signal().map_or(-1, |signal| -i64::from(signal))
        }
        #[cfg(not(unix))]
        {
            -1
        }
    }
}

/// 组装一次桥启动的命令（不含密码，不含端口——`validate` 已挡）。
///
/// 单独成函数是为了让它可测：断言的是**参数序列**，不需要真 exec。
pub fn build_command(
    spec: &BridgeSpec,
    classpath_entries: &[PathBuf],
) -> Result<Vec<String>, JpaError> {
    spec.validate()?;
    let mut argv = vec![spec.installation.java.display().to_string()];
    if let Some(classpath) = spec.installation.classpath_flag(classpath_entries) {
        argv.push("-cp".to_owned());
        argv.push(classpath);
    }
    argv.extend(spec.args.iter().cloned());
    argv.push(spec.main_class.clone());
    if argv.len() < 2 {
        // 不可达，但「拼出一条空命令」的后果是让 spawn 报一个和 Java 无关的错误。
        return Err(JpaError::invalid_input("组装出的桥命令缺少可执行项")
            .with_module("jpa-collector-core::bridge")
            .with_operation("build_command"));
    }
    Ok(argv)
}

/// 以 [`BridgeSpec`] 真正启动一个桥（Stage 4 的 JMX 臂与 Stage 5 的 attach 臂共用）。
///
/// 三处管道全部 `piped()`，**不继承**标准输入：继承会把父进程的 tty 交出去，
/// 门禁在 CI 里就变成一次交互式挂起（P6 的 `sha256` 挂起教训同族）。
pub fn spawn(spec: &BridgeSpec, classpath_entries: &[PathBuf]) -> Result<SystemChild, JpaError> {
    let argv = build_command(spec, classpath_entries)?;
    let program = argv
        .first()
        .cloned()
        .ok_or_else(|| JpaError::invalid_input("argv 首项必须是 java 路径"))?;
    let child = Command::new(&program)
        .args(&argv[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            JpaError::internal_failure(format!("桥进程启动失败：{program} → {error}"))
                .with_exit_code(ExitCode::GeneralFailure)
                .with_module("jpa-collector-core::bridge")
                .with_operation("spawn")
                .with_diagnostic("java", program.clone())
                .with_diagnostic("os_error", error.to_string())
        })?;
    Ok(SystemChild::new(child))
}

/// 对一台候选执行 `"$java" -version` 并实校 major（模块头的硬要求 1）。
///
/// 超时策略：这里用 `Command::output()` 的同步等待，**不自行 kill**。
/// 一次 `-version` 不返回意味着这台 JDK 已经坏了，而本模块无权为了探测去杀
/// 一个不是我们起的进程（§15.6 的资源回收只针对我们自己启动的桥）。
/// 该口径登记为 **D-128**，门禁轮里这条走的是「有界候选集合 + 串行」而不是并发探测。
pub fn probe_version(java: &Path) -> Result<JavaFacts, JpaError> {
    let output = Command::new(java)
        .arg("-version")
        .output()
        .map_err(|error| {
            JpaError::internal_failure(format!("无法执行 {} -version：{error}", java.display()))
                .with_exit_code(ExitCode::GeneralFailure)
                .with_module("jpa-collector-core::bridge")
                .with_operation("probe_version")
                .with_diagnostic("os_error", error.to_string())
        })?;
    // JDK 把 -version 写到 stderr；也有实现写到 stdout。两路都吃，不猜。
    let mut text = String::from_utf8_lossy(&output.stdout).to_string();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    parse_version_output(&text).ok_or_else(|| {
        JpaError::unsupported_format(format!(
            "{} 的 -version 输出无法解析出版本号（不得按目录名推断 major）",
            java.display()
        ))
        .with_exit_code(ExitCode::ParseFailure)
        .with_module("jpa-collector-core::bridge")
        .with_operation("probe_version")
    })
}

// ─────────────────────────────── 用例 ───────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use jpa_kernel::ErrorKind;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};

    /// 本机实录：Temurin 21.0.13.1 arm64（`java -version` 合并输出）。
    const TEMURIN_21: &str = "openjdk version \"21.0.13.1\" 2026-11-17 LTS\n\
        OpenJDK Runtime Environment Temurin-21.0.13.1+2 (build 21.0.13.1+2-LTS)\n\
        OpenJDK 64-Bit Server VM Temurin-21.0.13.1+2 (build 21.0.13.1+2-LTS, mixed mode, sharing)\n";

    /// 本机实录：Oracle JDK 8u202（x86_64，走 Rosetta）。
    const ORACLE_8: &str = "java version \"1.8.0_202\"\n\
        Java(TM) SE Runtime Environment (build 1.8.0_202-b08)\n\
        Java HotSpot(TM) 64-Bit Server VM (build 25.202-b08, mixed mode)\n";

    /// 本机实录：`/usr/libexec/java_home -V`（三台，其中一台是 JRE）。
    const JAVA_HOME_LISTING: &str = "Matching Java Virtual Machines (3):\n\
        21.0.13.1 (arm64) \"Eclipse Adoptium\" - \"OpenJDK 21.0.13.1\" /Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home\n\
        1.8.202.08 (x86_64) \"Oracle Corporation\" - \"Java\" /Library/Internet Plug-Ins/JavaAppletPlugin.plugin/Contents/Home\n\
        1.8.0_202 (x86_64) \"Oracle Corporation\" - \"Java SE 8\" /Library/Java/JavaVirtualMachines/jdk1.8.0_202.jdk/Contents/Home\n\
        /Library/Java/JavaVirtualMachines/temurin-21.jdk/Contents/Home\n";

    fn installation(
        home: &str,
        major: u32,
        raw: &str,
        tools: bool,
        module: bool,
    ) -> JavaInstallation {
        let home_path = PathBuf::from(home);
        JavaInstallation {
            tools_jar: tools.then(|| home_path.join("lib/tools.jar")),
            attach_module: module.then(|| home_path.join("jmods/jdk.attach.jmod")),
            home: home_path.clone(),
            java: home_path.join("bin/java"),
            facts: JavaFacts {
                major,
                raw_version: raw.to_owned(),
                runtime_line: None,
                vm_line: None,
            },
        }
    }

    /// 假桥：按剧本决定什么时候退出、什么时候还活着。
    ///
    /// 计数用 `Arc<AtomicU32>` 而不是 `Rc<RefCell<_>>`：[`Supervised`] 带 `Send` 上界
    /// （真实监督住在专用阻塞线程里，不能是个单线程玩具），上界一旦存在，
    /// 测试替身就必须真能跳线程——用例
    /// [`bridge_counters_are_thread_local_and_move_together`] 止在一个独立线程里构造它。
    struct FakeChild {
        pid: u32,
        exit_after: Option<i64>,
        stops_requested: Arc<AtomicU32>,
        kills: Arc<AtomicU32>,
    }

    impl FakeChild {
        fn new(pid: u32) -> Self {
            Self {
                pid,
                exit_after: None,
                stops_requested: Arc::new(AtomicU32::new(0)),
                kills: Arc::new(AtomicU32::new(0)),
            }
        }

        /// 一个已经自己退出的假桥（崩溃臂与干净退出臂共用构造入口）。
        fn exited(pid: u32, code: i64) -> Self {
            Self {
                exit_after: Some(code),
                ..Self::new(pid)
            }
        }
    }

    impl Supervised for FakeChild {
        fn pid(&self) -> Option<u32> {
            Some(self.pid)
        }
        fn try_exit_code(&mut self) -> Option<i64> {
            self.exit_after
        }
        fn request_stop(&mut self) {
            self.stops_requested.fetch_add(1, Ordering::SeqCst);
        }
        fn force_kill(&mut self) {
            self.kills.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn spec_with(idle_secs: i64, runtime_secs: i64, max_output: usize) -> BridgeSpec {
        BridgeSpec {
            idle_timeout: Duration::from_nanos(idle_secs * 1_000_000_000),
            max_runtime: Duration::from_nanos(runtime_secs * 1_000_000_000),
            max_output_bytes: max_output,
            ..BridgeSpec::pipes_only(
                installation("/jdk21", 21, "21.0.13.1", false, true),
                "com.jpa.bridge.JmxBridge",
            )
        }
    }

    #[test]
    fn both_local_jdk_arms_parse_from_recorded_output() {
        let twenty_one = parse_version_output(TEMURIN_21).expect("Temurin 21 的实录必须可解析");
        assert_eq!(twenty_one.major, 21);
        assert_eq!(twenty_one.raw_version, "21.0.13.1");
        assert!(!twenty_one.is_pre_module_jdk());
        assert!(twenty_one
            .runtime_line
            .as_deref()
            .unwrap_or_default()
            .contains("Temurin"));
        assert!(twenty_one
            .vm_line
            .as_deref()
            .unwrap_or_default()
            .contains("Server VM"));

        let eight = parse_version_output(ORACLE_8).expect("Oracle 8u202 的实录必须可解析");
        assert_eq!(eight.major, 8, "1.8.0_202 必须归一成 8，不是 1");
        assert_eq!(eight.raw_version, "1.8.0_202");
        assert!(eight.is_pre_module_jdk());
        assert!(eight.meets(BRIDGE_MIN_JAVA_MAJOR));
        assert!(!eight.meets(9));
    }

    #[test]
    fn unparseable_version_output_is_an_error_not_a_guess() {
        // 目录名叫 jdk-21 不代表它是 21：解析不出就报，绝不从路径反推 major。
        assert!(parse_version_output("").is_none());
        assert!(parse_version_output("bash: java: command not found").is_none());
        assert!(parse_version_output("openjdk version \"\" 2026-11-17").is_none());
        // 只有 vendor 行、没有 version 行的输出同样不可判。
        assert!(parse_version_output("OpenJDK 64-Bit Server VM (build 25.202-b08)\n").is_none());
    }

    #[test]
    fn java_home_listing_surfaces_the_jre_that_cannot_attach() {
        // D-127 的落码面：`java_home -V` 会把 Applet Plugin JRE 一起列出来，
        // 而 `-v 1.8` 恰恰返回那一台。因此定位逻辑必须扫全表并按文件系统实校。
        let homes = parse_java_home_listing(JAVA_HOME_LISTING);
        assert_eq!(homes.len(), 3, "本机实测三台，一台都不能漏：{homes:?}");
        assert!(homes
            .iter()
            .any(|home| home.display().to_string().contains("JavaAppletPlugin")));
        assert!(homes
            .iter()
            .any(|home| home.display().to_string().contains("jdk1.8.0_202.jdk")));

        // 两台 8u202 的 major 都够，但只有一台能 attach：这就是不能只看 major 的证据。
        let applet = installation(
            "/Library/Internet Plug-Ins/JavaAppletPlugin.plugin/Contents/Home",
            8,
            "1.8.0_202",
            false,
            false,
        );
        let jdk = installation(
            "/Library/Java/JavaVirtualMachines/jdk1.8.0_202.jdk/Contents/Home",
            8,
            "1.8.0_202",
            true,
            false,
        );
        assert!(!applet.has_attach_support());
        assert!(applet.attach_gap().is_some());
        assert!(jdk.has_attach_support());
        assert!(jdk.attach_gap().is_none());

        let chosen = select_installation(&[applet, jdk.clone()], 8, true)
            .expect("必须挑到有 tools.jar 的那台");
        assert_eq!(chosen, jdk);
    }

    #[test]
    fn selection_reports_which_candidate_class_failed() {
        let too_old = installation("/jdk8", 8, "1.8.0_202", true, false);
        // 第二台故意取 major 11：它要证明的是「major 够了但 attach 不够」这一类，
        // 用一台 major 也不够的候选只会把两类归到同一个计数里（本轮实测踩到）。
        let no_attach = installation("/jre11", 11, "11.0.2", false, false);
        let error = select_installation(&[too_old, no_attach], 11, true)
            .expect_err("没有候选满足 11 且可 attach");
        assert_eq!(error.kind(), ErrorKind::UnsupportedVersion);
        assert_eq!(error.exit_code(), ExitCode::CapabilityUnsupported);
        let summary = error.summary();
        assert!(summary.contains("major 不足 1 台"), "{summary}");
        assert!(summary.contains("不能 attach 1 台"), "{summary}");
    }

    #[test]
    fn jdk8_classpath_carries_tools_jar_and_jdk9_classpath_does_not() {
        let jar = PathBuf::from("/opt/jpa/jpa-bridge.jar");
        let jdk8 = installation("/jdk8", 8, "1.8.0_202", true, false);
        let entries = jdk8.classpath_for_bridge(&jar);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0], jar);
        assert!(entries[1].display().to_string().ends_with("tools.jar"));
        // 按**条目序列**比对，不按拼好的整串比对：`classpath_flag` 的语义是
        // 「jar 与 tools.jar 以 Java 的 pathSeparator 连接」，而条目内部的分隔符是
        // 平台形态（Windows 上 `home.join("lib/tools.jar")` 渲染成 `/jdk8\lib/tools.jar`）。
        // 拿 POSIX 文本钉整串会把「分隔符选择」误判成缺陷，掩盖真正要审的两件事：
        // 顺序（jar 在前）与分隔符（`;`/`:` 取 Java 的，不是 `MAIN_SEPARATOR`）。
        let flag = jdk8
            .classpath_flag(&entries)
            .expect("两条目必须拼得出 -cp 值");
        let parts: Vec<&str> = flag.split(CLASSPATH_SEPARATOR).collect();
        assert_eq!(parts.len(), 2, "分隔符两侧各一个条目：{flag}");
        assert_eq!(
            Path::new(parts[0]),
            jar.as_path(),
            "首条必须是 bridge jar：{flag}"
        );
        // 根分隔符本身也是平台形态（Windows 的 `Component::RootDir` 回显 `\`），
        // 所以比「根 + 段序列」，不比根字符。
        let mut components = Path::new(parts[1]).components();
        assert!(
            matches!(components.next(), Some(std::path::Component::RootDir)),
            "8 臂的 tools.jar 必须挂在绝对 home 之下：{flag}"
        );
        let segments: Vec<String> = components
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            segments,
            vec!["jdk8", "lib", "tools.jar"],
            "8 臂必须拼 <home>/lib/tools.jar 这一 JDK 布局路径：{flag}"
        );

        let jdk21 = installation("/jdk21", 21, "21.0.13.1", false, true);
        assert_eq!(
            jdk21.classpath_for_bridge(&jar).len(),
            1,
            "9+ 不得拼 tools.jar"
        );
        assert!(jdk21.has_attach_support());
        // classpath 为空时不给一个孤零零的 `-cp`（`java -cp ""` 会报 ClassNotFound 而不是「没参数」）。
        assert!(jdk21.classpath_flag(&[]).is_none());
    }

    #[test]
    fn build_command_orders_java_classpath_args_mainclass() {
        let jdk8 = installation("/jdk8", 8, "1.8.0_202", true, false);
        let spec = BridgeSpec::pipes_only(jdk8, "com.jpa.bridge.AttachBridge");
        let entries = spec
            .installation
            .classpath_for_bridge(Path::new("/opt/jpa/jpa-bridge.jar"));
        let argv = build_command(&spec, &entries).expect("合法规格必须拼得出命令");
        assert_eq!(argv[1], "-cp");
        assert_eq!(argv[3], "com.jpa.bridge.AttachBridge");
        assert_eq!(argv.len(), 4, "默认规格不应有多余参数：{argv:?}");
        // `argv[0]` 按 **Path 相等** 比对而不是按文本：`home.join("bin/java")` 在
        // Windows 上渲染成 `/jdk8\bin/java`（`join` 插平台分隔符），两者指向同一条路径。
        // 按字符串钉会把「分隔符选择」混进「命令拼装顺序」这条被测判据里。
        assert_eq!(
            Path::new(&argv[0]),
            Path::new("/jdk8/bin/java"),
            "首元素必须是所选 JDK 的 java 可执行文件：{argv:?}"
        );
    }

    #[test]
    fn secrets_and_ports_are_refused_before_spawn() {
        let base = BridgeSpec::pipes_only(
            installation("/jdk21", 21, "21.0.13.1", false, true),
            "com.jpa.bridge.JmxBridge",
        );
        // §15.6 第 3 条
        let secret = BridgeSpec {
            args: vec!["-Djavax.management.password=hunter2".to_owned()],
            ..base.clone()
        };
        let error = secret.validate().expect_err("命令行带密码必须判错");
        assert_eq!(error.kind(), ErrorKind::PermissionDenied);
        assert_eq!(error.exit_code(), ExitCode::PolicyDenied);

        // §15.6 第 2 条
        let porty = BridgeSpec {
            args: vec!["-Dcom.sun.management.jmxremote.port=9010".to_owned()],
            ..base.clone()
        };
        assert!(porty.validate().is_err());

        // §15.7 最低版本验证：必须真造一台「major 低于下限」的宿主，
        // 拿 21 去跑 `min_java_major: 17` 只会得到一个 Ok。
        let old = BridgeSpec {
            installation: installation("/jdk8", 8, "1.8.0_202", true, false),
            min_java_major: 11,
            ..base.clone()
        };
        let error = old.validate().expect_err("低于最低版本必须拒");
        assert_eq!(error.kind(), ErrorKind::UnsupportedVersion);

        // 0 输出上限不是「不限制」
        let tight = BridgeSpec {
            max_output_bytes: 0,
            ..base.clone()
        };
        assert!(tight.validate().is_err());
        // 合法规格必须过（否则上面三条是在空转）。
        assert!(base.validate().is_ok());
    }

    #[test]
    fn observation_prefers_a_confirmed_exit_over_a_timeout() {
        let mut process =
            BridgeProcess::new(spec_with(60, 600, 4096), FakeChild::exited(4242, 0), 1_000);
        // 空闲早就超了，但桥已经自己退了：必须判 Exited 而不是 IdleElapsed。
        let action = process.observe(5_000);
        assert_eq!(action, BridgeAction::Exited);
        assert_eq!(process.phase(), BridgePhase::Reclaimed);
        assert_eq!(
            process.reap_outcome(),
            Some(ReapOutcome::ExitedCleanly { code: 0 })
        );
        // 已经回收过的进程不得再被要求终止（否则上层会对不存在的 PID 发信号）。
        assert!(!action.requires_termination());
        // 已回收 ⇒ Drop 不得再发任何信号（本例的 FakeChild 退出码已知，再走一次也不变）。
        let before = process.reap_outcome().expect("observe 已把结论存下");
        assert_eq!(process.reap(true), before);
    }

    fn child_at(pid: u32) -> FakeChild {
        FakeChild::new(pid)
    }

    #[test]
    fn idle_runtime_and_heartbeat_are_three_separate_clocks() {
        let mut process = BridgeProcess::new(spec_with(10, 30, 4096), child_at(1), 0);
        // t=4：心跳阈值是 idle/2=5，此时三把钟都没到（超阈值就不能算 Keep）
        assert_eq!(process.observe(4), BridgeAction::Keep);
        // 心跳一直有，但没请求 ⇒ 10 s 后判空闲
        process.note_heartbeat(4);
        assert_eq!(process.observe(10), BridgeAction::IdleElapsed);
        assert!(process.last_action().requires_termination());

        // 另一台：有请求但没心跳 ⇒ 心跳先丢（5 s < 10 s 空闲上限的一半=5，刚好触发）
        let mut other = BridgeProcess::new(spec_with(10, 30, 4096), child_at(2), 0);
        other.note_request(4);
        assert_eq!(other.observe(5), BridgeAction::HeartbeatLost);
        assert_eq!(other.phase(), BridgePhase::HeartbeatLost);
        // 心跳丢失不等于该杀：否则下面「心跳恢复要把阶段拉回来」就没有可恢复的阶段了。
        assert!(
            !BridgeAction::HeartbeatLost.requires_termination(),
            "心跳丢失必须可重试，不得直接进终止路径"
        );
        // 心跳恢复要能把阶段拉回来，否则一次抖动就把桥判死。
        other.note_heartbeat(6);
        assert_eq!(other.phase(), BridgePhase::Running);
        // 运行时长面：30 s 到点，即使一直有请求
        other.note_request(29);
        other.note_heartbeat(29);
        assert_eq!(other.observe(30), BridgeAction::RuntimeElapsed);
    }

    #[test]
    fn output_ceiling_terminates_before_the_timeout_and_beats_heartbeat_logic() {
        let spec = spec_with(60, 600, 100);
        let mut process = BridgeProcess::new(spec, child_at(7), 0);
        assert_eq!(process.note_output(60), BridgeAction::Keep);
        assert_eq!(process.note_output(60), BridgeAction::OutputExceeded);
        assert_eq!(process.output_bytes(), 120);
        // 超限之后即使时间没到，observe 也必须继续报超限（不能因为 Keep 而放回去继续读）。
        assert_eq!(process.observe(1), BridgeAction::OutputExceeded);
        assert_eq!(process.phase(), BridgePhase::Stopping);
    }

    #[test]
    fn kill_is_only_issued_after_the_exit_code_has_been_read_twice() {
        // 「kill 前先看退出码」的可执行面：假桥在第一轮没有退出码，宽限期到点后
        // 仍然没有 ⇒ 才允许 force_kill；且 request_stop 必须先于 force_kill。
        #[derive(Default)]
        struct NeverExits {
            stops: Arc<Mutex<Vec<&'static str>>>,
        }
        impl Supervised for NeverExits {
            fn pid(&self) -> Option<u32> {
                Some(9)
            }
            fn try_exit_code(&mut self) -> Option<i64> {
                None
            }
            fn request_stop(&mut self) {
                if let Ok(mut guard) = self.stops.lock() {
                    guard.push("stop");
                }
            }
            fn force_kill(&mut self) {
                if let Ok(mut guard) = self.stops.lock() {
                    guard.push("kill");
                }
            }
        }
        let recorder = Arc::new(Mutex::new(Vec::new()));
        let child = NeverExits {
            stops: Arc::clone(&recorder),
        };
        let mut process = BridgeProcess::new(spec_with(60, 600, 4096), child, 0);
        // 宽限期未到：只发 request_stop，不发 kill；而且本轮必须给「无结论」而不是编一个退出码。
        let outcome = process.reap(false);
        assert_eq!(outcome, ReapOutcome::StopRequested);
        assert!(outcome.is_pending());
        assert!(!outcome.is_reclaimed(), "宽限期未到不是回收完成");
        assert_eq!(*recorder.lock().expect("录制锁"), vec!["stop"]);
        // 宽限期到：升级为硬杀，但仍收不到退出码 ⇒ 判僵尸候选，必须进审计。
        let outcome = process.reap(true);
        assert_eq!(outcome, ReapOutcome::ZombieSuspected { code: None });
        assert_eq!(*recorder.lock().expect("录制锁"), vec!["stop", "kill"]);
        assert!(outcome.needs_audit());
        assert!(!outcome.is_reclaimed());
        // 已进入 Reclaimed ⇒ Drop 不得再发一次 stop/kill
        drop(process);
        assert_eq!(*recorder.lock().expect("录制锁"), vec!["stop", "kill"]);
    }

    #[test]
    fn a_force_killed_bridge_is_never_reported_as_a_graceful_stop() {
        // 硬杀后拿到了退出码：这条路径以前被 `settle()` 归成了 `StoppedGracefully`，
        // 于是「我们把桥杀了」在审计里长得和「桥响应了 stop 帧」一模一样。
        struct DiesOnlyAfterKill {
            killed: bool,
        }
        impl Supervised for DiesOnlyAfterKill {
            fn pid(&self) -> Option<u32> {
                Some(12)
            }
            fn try_exit_code(&mut self) -> Option<i64> {
                self.killed.then_some(137)
            }
            fn request_stop(&mut self) {}
            fn force_kill(&mut self) {
                self.killed = true;
            }
        }
        let mut process = BridgeProcess::new(
            spec_with(60, 600, 4096),
            DiesOnlyAfterKill { killed: false },
            0,
        );
        assert_eq!(
            process.reap(true),
            ReapOutcome::KilledAfterGrace { code: Some(137) }
        );
        assert!(process.reap_outcome().is_some_and(ReapOutcome::needs_audit));
        assert_eq!(process.phase(), BridgePhase::Reclaimed);
    }

    #[test]
    fn a_process_that_already_exited_is_never_signalled() {
        struct AlreadyGone;
        impl Supervised for AlreadyGone {
            fn pid(&self) -> Option<u32> {
                Some(11)
            }
            fn try_exit_code(&mut self) -> Option<i64> {
                Some(3)
            }
            fn request_stop(&mut self) {
                panic!("已退出的进程不得再被请求停止");
            }
            fn force_kill(&mut self) {
                panic!("已退出的进程不得被 kill");
            }
        }
        let mut process = BridgeProcess::new(spec_with(60, 600, 4096), AlreadyGone, 0);
        // 未 observe 直接 reap：也要先看退出码（reap 的第一件事就是 try_exit_code）。
        assert_eq!(process.reap(true), ReapOutcome::Crashed { code: 3 });
        assert_eq!(process.phase(), BridgePhase::Reclaimed);
        // 幂等：第二次 reap 不得再做任何事。
        assert_eq!(process.reap(true), ReapOutcome::Crashed { code: 3 });
    }

    #[test]
    fn not_started_bridge_reclaims_without_touching_anything() {
        struct Unstarted;
        impl Supervised for Unstarted {
            fn pid(&self) -> Option<u32> {
                None
            }
            fn try_exit_code(&mut self) -> Option<i64> {
                None
            }
            fn request_stop(&mut self) {
                panic!("未启动的桥不能发停止");
            }
            fn force_kill(&mut self) {
                panic!("未启动的桥不能发 kill");
            }
        }
        let mut process = BridgeProcess::new(spec_with(60, 600, 4096), Unstarted, 0);
        // 手工置为 NotStarted（new 之后是 Running，这是唯一能构造出该分支的入口）。
        process.phase = BridgePhase::NotStarted;
        assert_eq!(process.reap(true), ReapOutcome::NotStarted);
        assert!(!process.reap(true).needs_audit());
    }

    /// 本文件非测试源码的有成分行（剔掉 `//` 与 `///`）。
    ///
    /// 同 `budget.rs` 的 `code_lines()` 手法：不剔注释的话，扫「只有一处 `.kill()`」
    /// 会被上面那段说明它的注释自己绊倒（本轮在 budget 里已实跑踩过一次）。
    fn production_lines() -> Vec<String> {
        let source = include_str!("bridge.rs");
        let head = source.split("#[cfg(test)]").next().unwrap_or(source);
        head.lines()
            .map(|line| line.split("//").next().unwrap_or("").trim().to_owned())
            .filter(|line| !line.is_empty())
            .collect()
    }

    #[test]
    fn system_child_has_no_channel_to_the_target() {
        // DoD 硬条件的结构面：“误杀目标”不是靠约定挡住的，而是本模块**根本没有
        // 目标 PID 这个可发消息的入口**。只扫非测试源码（假桥的 panic 不算旁证）。
        let lines = production_lines();
        let kills: Vec<&str> = lines
            .iter()
            .filter(|line| line.contains(".kill()"))
            .map(String::as_str)
            .collect();
        assert_eq!(
            kills,
            vec!["let _ = self.child.kill();"],
            "全模块只允许对自家 child 发 kill，发一次以上就得逐条解释"
        );
        // `SystemChild` 只有一个字段：没有任何地方能装下一个目标 PID。
        let start = lines
            .iter()
            .position(|line| line == "pub struct SystemChild {")
            .expect("SystemChild 必须存在");
        let fields: Vec<&str> = lines[start + 1..]
            .iter()
            .map(String::as_str)
            .take_while(|line| *line != "}")
            .collect();
        assert_eq!(
            fields,
            vec!["child: Child,"],
            "多一个字段就是多一条通向目标的路"
        );
        // 契约默认位必须是 true（翻了它就是在声明“本模块可以杀目标”）。
        let fake = child_at(5);
        assert!(fake.never_signals_the_target());
    }

    #[test]
    fn exit_status_normalisation_keeps_signal_information() {
        // 用合成状态而不是等一个真信号：`ExitStatus::from_raw` 在 Unix 上可造。
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            // raw = 9 << 8 ⇒ 正常退出码 9
            let normal = exit_status_to_code(std::process::ExitStatus::from_raw(9 << 8));
            assert_eq!(normal, 9);
            // raw = 9 ⇒ 被 SIGKILL 终止，没有退出码；必须落成负信号而不是 0
            let killed = exit_status_to_code(std::process::ExitStatus::from_raw(9));
            assert_eq!(killed, -9, "信号终止不得被读成「退出码 0」");
        }
    }

    #[test]
    fn probe_of_a_missing_binary_reports_an_exec_failure_not_a_version_verdict() {
        let error = probe_version(Path::new("/nonexistent/jdk/bin/java"))
            .expect_err("不存在的路径必须报错");
        // 「跑不起来」与「版本不对」是两件事（D-129）：后者必须由 `-version` 输出实校得出。
        assert_eq!(error.kind(), ErrorKind::InternalFailure);
        assert_eq!(error.exit_code(), ExitCode::GeneralFailure);
        assert!(error.summary().contains("-version"));
        // 必须点出是哪一台 java：只说「环境不可用」会迫使调用方自己重跑一遍定位。
        // （诊断键值不透公开访问器：`JpaError::context` 是私有字段且只有 `Debug`，
        // 所以可断言的面就是 summary。）
        assert!(error.summary().contains("/nonexistent/jdk/bin/java"));
    }

    #[test]
    fn bridge_counters_are_thread_local_and_move_together() {
        // 计划 §Stage 3 点名的反证用例在库内的近邻版；跨线程版本在 tests/counters.rs。
        reset_thread_bridge_counters();
        let before = thread_bridge_counters();
        let _process = BridgeProcess::new(spec_with(60, 600, 4096), child_at(1), 0);
        let after_spawn = thread_bridge_counters();
        assert_eq!(after_spawn.0, before.0 + 1, "启动计数没跟上");
        assert_eq!(after_spawn.1, before.1, "没回收就不该有回收计数");

        let observed_in_thread = std::thread::spawn(|| {
            reset_thread_bridge_counters();
            let mut inner = BridgeProcess::new(spec_with(60, 600, 4096), child_at(2), 0);
            inner.phase = BridgePhase::Stopping;
            assert_eq!(inner.reap(false), ReapOutcome::StopRequested);
            // 宽限期未到就离开作用域：§15.6 第 8 条的兜底必须在这一刻接住它。
            drop(inner);
            thread_bridge_counters()
        })
        .join()
        .expect("线程必须正常退出");
        assert_eq!(observed_in_thread, (1, 1), "本线程的计数被别的线程污染了");
        // 主线程不受影响
        assert_eq!(thread_bridge_counters(), after_spawn);
    }

    #[test]
    fn defaults_are_documented_numbers_not_magic() {
        assert_eq!(BRIDGE_MIN_JAVA_MAJOR, 8);
        assert_eq!(DEFAULT_IDLE_TIMEOUT_SECONDS, 60);
        assert_eq!(DEFAULT_MAX_RUNTIME_SECONDS, 600);
        assert_eq!(DEFAULT_MAX_OUTPUT_BYTES, 16 * 1024 * 1024);
        let spec = BridgeSpec::pipes_only(
            installation("/jdk21", 21, "21.0.13.1", false, true),
            "com.jpa.bridge.JmxBridge",
        );
        assert_eq!(spec.idle_timeout.as_secs(), DEFAULT_IDLE_TIMEOUT_SECONDS);
        assert_eq!(spec.max_runtime.as_secs(), DEFAULT_MAX_RUNTIME_SECONDS);
        // 心跳阈值必须早于空闲阈值，否则崩溃会被读成干净回收（observe 里那半值的注释）。
        let idle = spec.idle_timeout.as_secs();
        let heartbeat = idle / 2;
        assert!(heartbeat > 0 && heartbeat < idle);
    }
}
