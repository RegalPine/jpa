//! 进程发现、JDK 库存、jcmd 探针与权限判定（JPA-09-004 §5.2 的第 1~7、11~13 项）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;

use crate::capability::{excerpt, CapabilityState, ProbeValue, UnavailableReason};
use crate::env::run;

/// 单条 13 项探测记录（§5.2 逐项对应，字段名即探针名）。
#[derive(Debug, Clone, Serialize)]
pub struct JvmInstanceRecord {
    pub scenario: &'static str,
    /// 1. JVM 进程发现（多源：ps + jcmd -l）
    pub discovery: DiscoveryEvidence,
    /// 2. PID
    pub pid: u32,
    /// 3. 命令行
    pub command_line: ProbeValue<String>,
    /// 4. JVM 版本
    pub jvm_version: ProbeValue<String>,
    /// 5. JVM Vendor
    pub jvm_vendor: ProbeValue<String>,
    /// 6. Java Home
    pub java_home: ProbeValue<String>,
    /// 7. JVM 参数
    pub jvm_flags: ProbeValue<String>,
    /// 8. 操作系统（来自目标进程视角）
    pub os: ProbeValue<String>,
    /// 9. CPU 架构（目标进程实际运行的 ABI）
    pub arch: ProbeValue<String>,
    /// 10. 容器环境
    pub container: ProbeValue<String>,
    /// 11. 进程权限
    pub permission: PermissionVerdict,
    /// 12. Attach 可用性
    pub attach: ProbeValue<String>,
    /// 13. JMX 可用性
    pub jmx: ProbeValue<String>,
    /// 采集时间（与「事件时间」分离，供 POC-06 复用同一口径）
    pub observed_at: String,
}

/// 双源发现证据：ps 与 jcmd 的意见不一致时必须标 CONFLICTED。
#[derive(Debug, Clone, Serialize)]
pub struct DiscoveryEvidence {
    pub ps_pid: bool,
    pub jcmd_lists_it: bool,
    pub state: CapabilityState,
    pub ps_evidence: String,
    pub jcmd_evidence: String,
}

/// `ps -axo pid,lstart,user,comm` 的一行。
#[derive(Debug, Clone, Serialize)]
pub struct PsRow {
    pub pid: u32,
    pub started: String,
    pub user: String,
    pub comm: String,
    pub args: String,
}

/// 进程发现（§5.2 第 1 项）：以 `comm`/`args` 判定 Java 启动器。
pub fn discover_java_processes() -> (Vec<PsRow>, ProbeValue<usize>, String) {
    let exec = run(
        "ps",
        &["-axo", "pid=,lstart=,user=,comm=,args="],
        Duration::from_secs(10),
    );
    if !exec.ok() {
        return (
            Vec::new(),
            ProbeValue::absent(
                CapabilityState::Unavailable,
                UnavailableReason::ProbeFailed,
                &exec.command,
                exec.failure(),
            ),
            String::new(),
        );
    }
    let mut rows = Vec::new();
    for line in exec.stdout.lines() {
        if let Some(row) = parse_ps_row(line) {
            let lowered = row.args.to_lowercase();
            let is_java = row.comm.ends_with("/java")
                || row.comm == "java"
                || row.comm.ends_with("/javaw")
                || lowered.contains("bin/java ")
                || lowered.starts_with("java ");
            if is_java {
                rows.push(row);
            }
        }
    }
    let count = ProbeValue::new(
        rows.len(),
        CapabilityState::Verified,
        &exec.command,
        format!("命中 {} 个 Java 启动器进程", rows.len()),
    );
    (rows, count, excerpt(&exec.stdout, 4000))
}

/// 解析 `pid lstart(5 tokens) user comm args`。
fn parse_ps_row(line: &str) -> Option<PsRow> {
    let mut it = line.split_whitespace();
    let pid = it.next()?.parse::<u32>().ok()?;
    // lstart 固定 5 段：星期 月 日 时间 年
    let mut tokens: Vec<&str> = Vec::with_capacity(5);
    for _ in 0..5 {
        tokens.push(it.next()?);
    }
    if tokens.len() != 5 {
        return None;
    }
    let started = tokens.join(" ");
    let user = it.next()?;
    let rest: Vec<&str> = it.collect();
    // comm 是 args 的前缀，这里只保留 args 以免重复
    let args = rest.join(" ");
    let comm = args
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_string();
    Some(PsRow {
        pid,
        started,
        user: user.to_string(),
        comm,
        args,
    })
}

/// attach 侧的进程清单（`jcmd -l`），与 ps 形成交叉验证。
pub fn jcmd_listing(jcmd: &Path) -> ProbeValue<Vec<(u32, String)>> {
    let exec = run(
        jcmd.to_string_lossy().as_ref(),
        &["-l"],
        Duration::from_secs(10),
    );
    if !exec.ok() {
        return ProbeValue::absent(
            CapabilityState::Unknown,
            UnavailableReason::ProbeFailed,
            &exec.command,
            exec.failure(),
        );
    }
    let mut out = Vec::new();
    for line in exec.stdout.lines() {
        let mut it = line.splitn(2, ' ');
        if let (Some(pid), Some(main)) = (it.next(), it.next()) {
            if let Ok(pid) = pid.parse::<u32>() {
                out.push((pid, main.trim().to_string()));
            }
        }
    }
    ProbeValue::new(
        out,
        CapabilityState::Observed,
        &exec.command,
        excerpt(&exec.stdout, 400),
    )
}

/// 一条 JDK 安装。
#[derive(Debug, Clone, Serialize)]
pub struct JdkHome {
    pub path: String,
    pub version: ProbeValue<String>,
    pub vendor: ProbeValue<String>,
    pub release_arch: ProbeValue<String>,
    /// 是否被 `/usr/libexec/java_home -V` 列出（keg-only 安装会漏检）
    pub listed_by_java_home: bool,
    pub source: &'static str,
}

/// JDK 库存：`java_home -V` 与文件系统扫描的结果差集。
#[derive(Debug, Clone, Serialize)]
pub struct JdkInventory {
    pub java_home_tool: ProbeValue<Vec<String>>,
    pub discovered: Vec<JdkHome>,
    /// 扫描到但 java_home 未列出 → 这就是「只靠 java_home 会漏检」的实证
    pub missed_by_java_home: Vec<String>,
    pub scanned_roots: Vec<String>,
    pub total: usize,
}

fn parse_release(path: &Path) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    if let Ok(text) = crate::env::read_text(path) {
        for line in text.lines() {
            if let Some((key, value)) = line.split_once('=') {
                map.insert(key.trim().to_string(), value.trim_matches('"').to_string());
            }
        }
    }
    map
}

/// 从 java home 目录提取版本/Vendor/架构（§5.2 第 4/5/6/9 项）。
pub fn inspect_jdk(path: &Path, source: &'static str, listed: bool) -> Option<JdkHome> {
    let release = path.join("release");
    if !path.join("bin").join("java").exists() && !release.exists() {
        return None;
    }
    let fields = parse_release(&release);

    let version = match fields
        .get("JAVA_VERSION")
        .or_else(|| fields.get("JAVA_RUNTIME_VERSION"))
    {
        Some(v) => ProbeValue::new(
            v.clone(),
            CapabilityState::Verified,
            &format!("read {}", release.display()),
            format!("JAVA_VERSION={v}"),
        ),
        None => {
            // 退路：跑一次 `java -version`
            let exec = run(
                &path.join("bin").join("java").to_string_lossy(),
                &["-version"],
                Duration::from_secs(10),
            );
            let line = exec.stderr.lines().next().unwrap_or_default().to_string();
            if exec.ok() && !line.is_empty() {
                ProbeValue::new(
                    line,
                    CapabilityState::Observed,
                    &exec.command,
                    "release 文件无 JAVA_VERSION，回退到 java -version",
                )
            } else {
                ProbeValue::absent(
                    CapabilityState::Unknown,
                    UnavailableReason::ProbeFailed,
                    &exec.command,
                    exec.failure(),
                )
            }
        }
    };

    // §5.4 第 8 项「JVM 版本无法可靠识别」的真实样本：JDK 8 的 release 里没有 IMPLEMENTOR
    let vendor = match fields.get("IMPLEMENTOR") {
        Some(impl_) => {
            let detail = fields
                .get("IMPLEMENTOR_VERSION")
                .cloned()
                .unwrap_or_default();
            ProbeValue::new(
                format!("{impl_} {detail}").trim().to_string(),
                CapabilityState::Verified,
                &format!("read {} IMPLEMENTOR", release.display()),
                format!("IMPLEMENTOR={impl_}"),
            )
        }
        None => ProbeValue::absent(
            CapabilityState::Unknown,
            UnavailableReason::ProbeFailed,
            &format!("read {} IMPLEMENTOR", release.display()),
            "release 文件无 IMPLEMENTOR 字段；只能从 JDK 目录名与 build 串推断，不足以判为已识别",
        ),
    };

    let arch = match fields.get("OS_ARCH") {
        Some(a) => ProbeValue::new(a.clone(), CapabilityState::Verified, &format!("read {} OS_ARCH", release.display()), String::new()),
        None => ProbeValue::absent(
            CapabilityState::Inferred,
            UnavailableReason::ProbeFailed,
            &format!("read {} OS_ARCH", release.display()),
            "字段缺失：JDK 9+ 的 release 不再写 OS_ARCH，架构需从 `java -XshowSettings:properties` 取得",
        ),
    };

    Some(JdkHome {
        path: path.display().to_string(),
        version,
        vendor,
        release_arch: arch,
        listed_by_java_home: listed,
        source,
    })
}

/// 汇总 JDK 库存：java_home 工具口径 + 文件系统扫描口径。
pub fn inventory_jdks() -> JdkInventory {
    let mut listed: Vec<String> = Vec::new();

    // macOS 专属工具；其它平台直接记不可用
    let tool = if Path::new("/usr/libexec/java_home").exists() {
        let exec = run("/usr/libexec/java_home", &["-V"], Duration::from_secs(10));
        // 该工具把清单一律打到 stderr，且带版本时退出码为 1
        let text = if exec.stderr.trim().is_empty() {
            exec.stdout.clone()
        } else {
            exec.stderr.clone()
        };
        for line in text.lines() {
            if let Some(idx) = line.rfind(" /") {
                let path = line[idx + 1..].trim().to_string();
                if path.ends_with("Contents/Home") || path.ends_with("Home") {
                    listed.push(path);
                }
            }
        }
        if text.trim().is_empty() {
            ProbeValue::absent(
                CapabilityState::Unknown,
                UnavailableReason::ProbeFailed,
                &exec.command,
                exec.failure(),
            )
        } else {
            ProbeValue::new(
                listed.clone(),
                CapabilityState::Observed,
                &exec.command,
                excerpt(&text, 600),
            )
        }
    } else {
        ProbeValue::absent(
            CapabilityState::Unavailable,
            UnavailableReason::NotSupportedOnPlatform,
            "/usr/libexec/java_home -V",
            "非 macOS 平台，或该机器未安装系统 JVM 注册表",
        )
    };

    // 文件系统扫描：三个常见落点
    let mut candidates: Vec<(PathBuf, &'static str)> = Vec::new();
    for root in [
        "/Library/Java/JavaVirtualMachines",
        "/opt/homebrew/opt",
        "/opt/homebrew/Cellar",
        "/usr/local/opt",
        "/Library/Internet Plug-Ins",
    ] {
        let root = Path::new(root);
        if !root.exists() {
            continue;
        }
        if let Ok(entries) = std::fs::read_dir(root) {
            for entry in entries.flatten() {
                let path = entry.path();
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or_default()
                    .to_string();
                if !name.contains("jdk") && !name.contains("openjdk") && !name.contains("Java") {
                    continue;
                }
                let home_mac = path.join("Contents").join("Home");
                if home_mac.join("bin").join("java").exists() {
                    candidates.push((home_mac, "filesystem-scan"));
                }
                let home_linux = path.join("bin").join("java");
                if home_linux.exists() {
                    candidates.push((path.clone(), "filesystem-scan"));
                }
                // Homebrew keg：opt/openjdk@21 -> ../Cellar/openjdk@21/<ver>/libexec/openjdk.jdk
                if let Ok(linked) = std::fs::canonicalize(&path) {
                    let keg = linked
                        .join("libexec")
                        .join("openjdk.jdk")
                        .join("Contents")
                        .join("Home");
                    if keg.join("bin").join("java").exists() {
                        candidates.push((keg, "homebrew-keg"));
                    }
                    if linked.join("bin").join("java").exists() {
                        candidates.push((linked, "homebrew-keg"));
                    }
                }
            }
        }
    }

    let mut discovered: Vec<JdkHome> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for (path, source) in candidates {
        let key = path.display().to_string();
        if seen.contains(&key) {
            continue;
        }
        let canonical = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        let ckey = canonical.display().to_string();
        if seen.contains(&ckey) {
            continue;
        }
        seen.push(key.clone());
        let listed = listed
            .iter()
            .any(|l| normalize(l) == normalize(&key) || normalize(l) == normalize(&ckey));
        seen.push(ckey);
        if let Some(home) = inspect_jdk(&path, source, listed) {
            discovered.push(home);
        }
    }
    // 直接把 java_home 报告的路径也补进来（可能落在扫描根之外）
    for path in &listed {
        let p = Path::new(path);
        let key = p.display().to_string();
        if seen.iter().any(|s| normalize(s) == normalize(&key)) {
            continue;
        }
        seen.push(key);
        if let Some(home) = inspect_jdk(p, "java_home-tool", true) {
            discovered.push(home);
        }
    }

    let missed_by_java_home: Vec<String> = discovered
        .iter()
        .filter(|jdk| !jdk.listed_by_java_home)
        .map(|jdk| jdk.path.clone())
        .collect();
    let scanned_roots = vec![
        "/Library/Java/JavaVirtualMachines".to_string(),
        "/Library/Internet Plug-Ins/JavaAppletPlugin.plugin/Contents/Home".to_string(),
        "/opt/homebrew/opt/openjdk*".to_string(),
        "/opt/homebrew/Cellar/openjdk*".to_string(),
        "/usr/local/opt/openjdk*".to_string(),
    ];
    let total = discovered.len();
    JdkInventory {
        java_home_tool: tool,
        discovered,
        missed_by_java_home,
        scanned_roots,
        total,
    }
}

fn normalize(path: &str) -> String {
    path.trim_end_matches('/').to_string()
}

/// 进程权限判定（§5.2 第 11 项、§5.4 第 4 项、§5.5 第 3 条）。
#[derive(Debug, Clone, Serialize)]
pub struct PermissionVerdict {
    pub target_user: String,
    pub target_uid: Option<u32>,
    pub euid: u32,
    pub decision: &'static str,
    pub attach_expected: &'static str,
    pub evidence: String,
    /// 用于验证判定规则真的与 OS 一致的真实 EACCES 证据
    pub negative_control: ProbeValue<String>,
    /// 跨用户 attach 的真实失败形态：本轮未以其他 uid 启动 JVM，
    /// 因此该维度**未实测**——既不是「平台不支持」也不是「目标禁用」，
    /// 必须单独归类，否则会与 UNAVAILABLE 混淆（JPA-02-002 §5.5 第 3 条）。
    pub cross_user_attach: ProbeValue<String>,
}

/// 依目标属主与当前 euid 判定可达性；不猜，判不出来就 UNKNOWN。
pub fn judge_permission(row: &PsRow, euid: u32) -> PermissionVerdict {
    let lookup = run("id", &["-u", row.user.as_str()], Duration::from_secs(3));
    let target_uid = lookup.stdout.trim().parse::<u32>().ok();
    let evidence = if lookup.ok() {
        format!("id -u {} → {}", row.user, lookup.stdout.trim())
    } else {
        format!("id -u {} 失败：{}", row.user, lookup.failure())
    };

    let (decision, attach_expected) = match target_uid {
        Some(uid) if uid == euid => (
            "SAME_UID",
            "attach 应可用（同 uid 满足 HotSpot attach 的权限前提）",
        ),
        Some(0) => (
            "PRIVILEGED_TARGET",
            "非 root 进程 attach root JVM 会被拒（PERMISSION_DENIED）",
        ),
        Some(_) => ("OTHER_UID", "跨用户 attach 需同 uid 或提权，默认不可用"),
        None => ("UNKNOWN_USER", "无法解析目标属主 uid，判定不了"),
    };

    PermissionVerdict {
        target_user: row.user.clone(),
        target_uid,
        euid,
        decision,
        attach_expected,
        evidence,
        negative_control: permission_negative_control(),
        cross_user_attach: ProbeValue::absent(
            CapabilityState::Unknown,
            UnavailableReason::OutOfScope,
            "以其他 uid runuser/su 启动 JVM 后执行 jcmd",
            "本轮未创建第二个用户的 JVM（需提权，超出实验边界 §11）；OTHER_UID 的 attach 失败形态仅为推断，不得记为已验证".to_string(),
        ),
    }
}

/// 真实 EACCES 对照组：读一个必然无权限的系统路径，
/// 用来证明本实验的权限分类能把 EACCES 归到 `PermissionDenied` 而不是含糊的 Unknown。
fn permission_negative_control() -> ProbeValue<String> {
    let path = Path::new("/var/root");
    match std::fs::read_dir(path) {
        Ok(_) => ProbeValue::new(
            "实际可读（该机器权限配置异常）".to_string(),
            CapabilityState::Observed,
            "read_dir /var/root",
            String::new(),
        ),
        Err(err) => {
            let state = if err.kind() == std::io::ErrorKind::PermissionDenied {
                CapabilityState::Verified
            } else {
                CapabilityState::Unknown
            };
            ProbeValue::absent(
                state,
                UnavailableReason::PermissionDenied,
                "read_dir /var/root",
                format!("errno 分类={}：{err}", classify_io_error(&err)),
            )
        }
    }
}

pub fn classify_io_error(err: &std::io::Error) -> &'static str {
    match err.kind() {
        std::io::ErrorKind::PermissionDenied => "EACCES",
        std::io::ErrorKind::NotFound => "ENOENT",
        _ => "OTHER",
    }
}

/// 对目标 JVM 执行一条 jcmd 诊断命令（Attach 能力与属性采集的实际手段）。
pub fn jcmd_command(jcmd: &Path, pid: u32, command: &str) -> Exec2 {
    let exec = run(
        jcmd.to_string_lossy().as_ref(),
        &[&pid.to_string(), command],
        Duration::from_secs(20),
    );
    // 先取只读属性，再移动字段，否则 Exec 被部分移动后无法再调用方法
    let ok = exec.ok();
    let failure = exec.failure();
    Exec2 {
        invocation: format!("{} {pid} {command}", jcmd.display()),
        ok,
        stdout: exec.stdout,
        stderr: exec.stderr,
        elapsed_ms: exec.elapsed_ms,
        failure,
    }
}

/// jcmd 结果的简化载体（带 attach 失败特征识别）。
pub struct Exec2 {
    pub invocation: String,
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
    pub elapsed_ms: u64,
    pub failure: String,
}

impl Exec2 {
    /// 失败文本里是否出现「attach 被目标禁用」的特征串。
    pub fn looks_attach_disabled(&self) -> bool {
        let blob = format!("{}{}", self.stdout, self.stderr).to_lowercase();
        blob.contains("attachmechanism")
            || blob.contains("attachnotsupported")
            || blob.contains("attach operation not permitted")
            || blob.contains("disableattachmechanism")
    }

    /// 失败是否更像「权限不足」。
    pub fn looks_permission_denied(&self) -> bool {
        let blob = format!("{}{}", self.stdout, self.stderr).to_lowercase();
        blob.contains("operation not permitted")
            || blob.contains("permission denied")
            || blob.contains("epipes")
    }

    pub fn first_line(&self) -> String {
        let blob = if self.stdout.trim().is_empty() {
            &self.stderr
        } else {
            &self.stdout
        };
        blob.lines().next().unwrap_or_default().trim().to_string()
    }
}

/// 从进程 args 里推断 java home（§5.2 第 6 项的第二来源）。
pub fn java_home_from_args(args: &str) -> Option<String> {
    let first = args.split_whitespace().next()?;
    if first.ends_with("/java") {
        let home = Path::new(first).parent()?.parent()?;
        return Some(home.display().to_string());
    }
    None
}

/// 属性名取值（`jcmd VM.system_properties` 输出为 `key=value` 行）。
pub fn property_of(text: &str, key: &str) -> Option<String> {
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=') {
            if k.trim() == key {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}
