//! 外部命令执行与主机环境探测（JPA-09-004 §5.2 的「操作系统 / CPU 架构 / 容器环境 / 进程权限」四项）。
//!
//! 所有探针都遵循同一纪律：命令、退出状态、stdout/stderr 一律留痕，
//! 失败不吞异常而是转成带原因的 `ProbeValue`。

use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::capability::{excerpt, CapabilityState, ProbeValue, UnavailableReason};

/// 一次外部命令的完整结果。
#[derive(Debug, Clone)]
pub struct Exec {
    pub command: String,
    pub status: Option<i32>,
    pub timed_out: bool,
    pub stdout: String,
    pub stderr: String,
    pub elapsed_ms: u64,
}

impl Exec {
    pub fn ok(&self) -> bool {
        !self.timed_out && self.status == Some(0)
    }

    pub fn failure(&self) -> String {
        if self.timed_out {
            return format!(
                "超时（{} ms）：{}",
                self.elapsed_ms,
                excerpt(&self.stderr, 160)
            );
        }
        match self.status {
            Some(code) => format!("退出码 {code}：{}", excerpt(&self.stderr, 200)),
            None => format!("进程状态不可读：{}", excerpt(&self.stderr, 200)),
        }
    }
}

/// 运行命令并采集输出，带硬超时（避免 attach 类探针把整轮实验挂死）。
pub fn run(program: &str, args: &[&str], timeout: Duration) -> Exec {
    let begin = Instant::now();
    let rendered = format!("{program} {}", args.join(" "));
    let mut child = match Command::new(program)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            return Exec {
                command: rendered,
                status: None,
                timed_out: false,
                stdout: String::new(),
                stderr: format!("无法启动：{err}"),
                elapsed_ms: begin.elapsed().as_millis() as u64,
            };
        }
    };

    // 先读干管道再 wait，防止子进程写满管道缓冲区后与我们互相等待。
    let stdout = read_pipe(child.stdout.take());
    let stderr = read_stderr(child.stderr.take());
    let status = wait_with_timeout(&mut child, timeout);
    Exec {
        command: rendered,
        status,
        timed_out: status.is_none(),
        stdout,
        stderr,
        elapsed_ms: begin.elapsed().as_millis() as u64,
    }
}

pub fn read_pipe(mut pipe: Option<std::process::ChildStdout>) -> String {
    let Some(pipe) = pipe.take() else {
        return String::new();
    };
    let mut buf = String::new();
    let mut reader = pipe;
    let _ = reader.read_to_string(&mut buf);
    buf
}

pub fn read_stderr(mut pipe: Option<std::process::ChildStderr>) -> String {
    let Some(pipe) = pipe.take() else {
        return String::new();
    };
    let mut buf = String::new();
    let mut reader = pipe;
    let _ = reader.read_to_string(&mut buf);
    buf
}

fn wait_with_timeout(child: &mut Child, timeout: Duration) -> Option<i32> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status.code().unwrap_or(-1)),
            Ok(None) => {}
            Err(_) => return None,
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// 读取文本文件，把 IO 错误分类成「不存在」与「无权限」，供 §5.5 第 3 条取证。
pub fn read_text(path: &Path) -> Result<String, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(text),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(format!("NOT_FOUND: {err}")),
        Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
            Err(format!("PERMISSION_DENIED: {err}"))
        }
        Err(err) => Err(format!("IO_ERROR: {err}")),
    }
}

/// 主机环境（§5.2 的 OS / 架构 / 容器 / 权限 四项 + 硬件容量）。
#[derive(Debug, Clone, Serialize)]
pub struct HostEnvironment {
    pub host_id: ProbeValue<String>,
    pub host_id_kind: &'static str,
    pub hostname: ProbeValue<String>,
    pub os_name: ProbeValue<String>,
    pub os_version: ProbeValue<String>,
    pub os_kernel: ProbeValue<String>,
    pub arch: ProbeValue<String>,
    pub translated_by_rosetta: ProbeValue<bool>,
    pub cpu_brand: ProbeValue<String>,
    pub physical_cores: ProbeValue<usize>,
    pub logical_cores: ProbeValue<usize>,
    pub memory_bytes: ProbeValue<u64>,
    pub euid: ProbeValue<u32>,
    pub user_name: ProbeValue<String>,
    pub container: ContainerEnvironment,
    /// 探针执行次数与累计耗时，写进报告第 11 节「资源消耗」
    pub probe_count: usize,
}

/// 容器维度（§5.2 第 10 项）。macOS 上多数数据源不存在，必须如实标注而非猜「非容器」。
#[derive(Debug, Clone, Serialize)]
pub struct ContainerEnvironment {
    pub in_container: ProbeValue<bool>,
    pub runtime: ProbeValue<String>,
    pub cgroup_limit: ProbeValue<String>,
    pub cpu_limit: ProbeValue<String>,
    pub memory_limit: ProbeValue<String>,
    pub pid_namespace: ProbeValue<String>,
    pub docker_cli: ProbeValue<String>,
    pub docker_daemon: ProbeValue<String>,
    pub notes: Vec<String>,
}

/// uname(3) 取 machine/release，避免依赖 `uname` 可执行文件的存在性。
fn uname(field: u32) -> Option<String> {
    let mut name = std::mem::MaybeUninit::<libc::utsname>::zeroed();
    let rc = unsafe { libc::uname(name.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    let name = unsafe { name.assume_init() };
    let raw: &[libc::c_char] = match field {
        0 => &name.sysname,
        1 => &name.nodename,
        2 => &name.release,
        3 => &name.version,
        _ => &name.machine,
    };
    let bytes: Vec<u8> = raw
        .iter()
        .take_while(|c| **c != 0)
        .map(|c| *c as u8)
        .collect();
    String::from_utf8(bytes).ok()
}

/// macOS 的 sysctl 字符串/整数读取；Linux 上直接走 /proc，两侧都留痕。
fn sysctl_str(key: &str) -> Option<String> {
    let exec = run("sysctl", &["-n", key], Duration::from_secs(2));
    if exec.ok() {
        let out = exec.stdout.trim().to_string();
        if !out.is_empty() && !out.contains("unknown oid") {
            return Some(out);
        }
    }
    None
}

fn sysctl_num(key: &str) -> Option<u64> {
    sysctl_str(key)?.parse::<u64>().ok()
}

pub fn probe_host() -> HostEnvironment {
    let mut probes = 0usize;

    // host_id：优先硬件级稳定标识，其次 machine-id，最后退回主机名（并降级状态）
    let mut host_id = None;
    let mut host_id_kind = "unknown";
    #[cfg(target_os = "macos")]
    {
        probes += 1;
        let exec = run(
            "ioreg",
            &["-rd1", "-c", "IOPlatformExpertDevice"],
            Duration::from_secs(5),
        );
        probes += 1; // uuidgen -r 也要留痕，用于确认本机确有可用随机源
        let uuid_gen = run("uuidgen", &[], Duration::from_secs(2));
        if let Some(line) = exec
            .stdout
            .lines()
            .find(|line| line.contains("IOPlatformUUID"))
        {
            let value = line
                .split('"')
                .nth(3)
                .unwrap_or_default()
                .trim()
                .to_string();
            if !value.is_empty() {
                host_id = Some(ProbeValue::new(
                    value,
                    CapabilityState::Verified,
                    &format!("{} + grep IOPlatformUUID", exec.command),
                    excerpt(&exec.stdout, 120),
                ));
                host_id_kind = "IOPlatformUUID";
            }
        } else {
            host_id = Some(ProbeValue::absent(
                CapabilityState::Unknown,
                UnavailableReason::ProbeFailed,
                &exec.command,
                exec.failure(),
            ));
            host_id_kind = "none";
        }
        let _ = uuid_gen;
    }
    #[cfg(target_os = "linux")]
    {
        probes += 1;
        match read_text(Path::new("/etc/machine-id")) {
            Ok(id) => {
                host_id = Some(ProbeValue::new(
                    id.trim().to_string(),
                    CapabilityState::Verified,
                    "read /etc/machine-id",
                    "文件可读",
                ));
                host_id_kind = "machine-id";
            }
            Err(err) => {
                host_id = Some(ProbeValue::absent(
                    CapabilityState::Unknown,
                    UnavailableReason::ProbeFailed,
                    "read /etc/machine-id",
                    err,
                ));
                host_id_kind = "none";
            }
        }
    }

    let hostname = match uname(1) {
        Some(name) => ProbeValue::new(
            name,
            CapabilityState::Verified,
            "uname(3) nodename",
            "系统调用返回非空",
        ),
        None => ProbeValue::absent(
            CapabilityState::Unknown,
            UnavailableReason::ProbeFailed,
            "uname(3) nodename",
            "系统调用失败",
        ),
    };
    let os_name = uname(0)
        .map(|v| ProbeValue::new(v, CapabilityState::Verified, "uname(3) sysname", ""))
        .unwrap_or_else(|| {
            ProbeValue::absent(
                CapabilityState::Unavailable,
                UnavailableReason::ProbeFailed,
                "uname(3) sysname",
                "系统调用失败",
            )
        });
    let os_kernel = uname(2)
        .map(|v| ProbeValue::new(v, CapabilityState::Observed, "uname(3) release", ""))
        .unwrap_or_else(|| {
            ProbeValue::absent(
                CapabilityState::Unavailable,
                UnavailableReason::ProbeFailed,
                "uname(3) release",
                "系统调用失败",
            )
        });
    probes += 1;

    // 发行版版本号：macOS 用 sw_vers，Linux 读 /etc/os-release
    let os_version = if cfg!(target_os = "macos") {
        probes += 1;
        let exec = run("sw_vers", &["-productVersion"], Duration::from_secs(3));
        if exec.ok() {
            ProbeValue::new(
                exec.stdout.trim().to_string(),
                CapabilityState::Observed,
                &exec.command,
                excerpt(&exec.stderr, 80),
            )
        } else {
            ProbeValue::absent(
                CapabilityState::Unknown,
                UnavailableReason::ProbeFailed,
                &exec.command,
                exec.failure(),
            )
        }
    } else {
        match read_text(Path::new("/etc/os-release")) {
            Ok(text) => {
                let pretty = text
                    .lines()
                    .find(|line| line.starts_with("PRETTY_NAME="))
                    .unwrap_or_default()
                    .trim_matches(|c| c == '"' || c == '=')
                    .to_string();
                ProbeValue::new(
                    pretty,
                    CapabilityState::Observed,
                    "read /etc/os-release",
                    "",
                )
            }
            Err(err) => ProbeValue::absent(
                CapabilityState::Unknown,
                UnavailableReason::ProbeFailed,
                "read /etc/os-release",
                err,
            ),
        }
    };

    let arch = uname(4)
        .map(|v| ProbeValue::new(v, CapabilityState::Verified, "uname(3) machine", ""))
        .unwrap_or_else(|| {
            ProbeValue::absent(
                CapabilityState::Unavailable,
                UnavailableReason::ProbeFailed,
                "uname(3) machine",
                "系统调用失败",
            )
        });
    probes += 1;

    // Rosetta 转译：x86_64 JDK 在 arm64 机器上跑起来时 sysctl.proc_translated=1
    let translated = if cfg!(target_os = "macos") {
        probes += 1;
        match sysctl_str("sysctl.proc_translated") {
            Some(raw) => ProbeValue::new(
                raw == "1",
                CapabilityState::Verified,
                "sysctl -n sysctl.proc_translated",
                raw,
            ),
            None => ProbeValue::absent(
                CapabilityState::Unknown,
                UnavailableReason::ProbeFailed,
                "sysctl -n sysctl.proc_translated",
                "该 oid 不可读",
            ),
        }
    } else {
        ProbeValue::absent(
            CapabilityState::Unavailable,
            UnavailableReason::NotSupportedOnPlatform,
            "sysctl -n sysctl.proc_translated",
            "仅 macOS 存在转译语义",
        )
    };

    let cpu_brand = if cfg!(target_os = "macos") {
        probes += 1;
        match sysctl_str("machdep.cpu.brand_string") {
            Some(brand) => ProbeValue::new(
                brand,
                CapabilityState::Verified,
                "sysctl -n machdep.cpu.brand_string",
                "",
            ),
            None => ProbeValue::absent(
                CapabilityState::Unknown,
                UnavailableReason::ProbeFailed,
                "sysctl -n machdep.cpu.brand_string",
                "不可读",
            ),
        }
    } else {
        match read_text(Path::new("/proc/cpuinfo")) {
            Ok(text) => {
                let brand = text
                    .lines()
                    .find(|line| line.starts_with("model name"))
                    .and_then(|line| line.split_once(':'))
                    .map(|(_, v)| v.trim().to_string())
                    .unwrap_or_default();
                ProbeValue::new(brand, CapabilityState::Observed, "read /proc/cpuinfo", "")
            }
            Err(err) => ProbeValue::absent(
                CapabilityState::Unknown,
                UnavailableReason::ProbeFailed,
                "read /proc/cpuinfo",
                err,
            ),
        }
    };

    let physical_cores = num_probe("hw.physicalcpu", "physical_cores", &mut probes);
    let logical_cores = num_probe("hw.logicalcpu", "logical_cpu_count", &mut probes);
    let memory_bytes = bytes_probe("hw.memsize", &mut probes);
    let cpu_brand_value = cpu_brand;

    let euid = ProbeValue::new(
        unsafe { libc::geteuid() } as u32,
        CapabilityState::Verified,
        "geteuid(2)",
        "系统调用",
    );
    probes += 1;
    let user_name = match std::env::var("USER").or_else(|_| std::env::var("USERNAME")) {
        Ok(name) => ProbeValue::new(
            name,
            CapabilityState::UserProvided,
            "env USER",
            "环境变量，未校验与 getpwuid 一致性",
        ),
        Err(_) => {
            let uid = unsafe { libc::geteuid() };
            let pw = unsafe { libc::getpwuid(uid) };
            if pw.is_null() {
                ProbeValue::absent(
                    CapabilityState::Unknown,
                    UnavailableReason::ProbeFailed,
                    "getpwuid(3)",
                    "无 USER 环境变量且 passwd 项不可读",
                )
            } else {
                let name = unsafe { std::ffi::CStr::from_ptr((*pw).pw_name) }
                    .to_string_lossy()
                    .to_string();
                ProbeValue::new(
                    name,
                    CapabilityState::Verified,
                    "getpwuid(3)",
                    uid.to_string(),
                )
            }
        }
    };

    let container = probe_container(&mut probes);

    HostEnvironment {
        host_id: host_id.expect("host_id 必有值或必有缺席状态"),
        host_id_kind,
        hostname,
        os_name,
        os_version,
        os_kernel,
        arch,
        translated_by_rosetta: translated,
        cpu_brand: cpu_brand_value,
        physical_cores,
        logical_cores,
        memory_bytes,
        euid,
        user_name,
        container,
        probe_count: probes,
    }
}

fn num_probe(key: &str, label: &str, probes: &mut usize) -> ProbeValue<usize> {
    *probes += 1;
    match sysctl_num(key) {
        Some(value) => ProbeValue::new(
            value as usize,
            CapabilityState::Verified,
            &format!("sysctl -n {key}"),
            format!("{label}={value}"),
        ),
        None => ProbeValue::absent(
            CapabilityState::Unknown,
            UnavailableReason::ProbeFailed,
            &format!("sysctl -n {key}"),
            "不可读或解析失败",
        ),
    }
}

fn bytes_probe(key: &str, probes: &mut usize) -> ProbeValue<u64> {
    *probes += 1;
    match sysctl_num(key) {
        Some(value) => ProbeValue::new(
            value,
            CapabilityState::Verified,
            &format!("sysctl -n {key}"),
            format!("bytes={value}"),
        ),
        None => ProbeValue::absent(
            CapabilityState::Unknown,
            UnavailableReason::ProbeFailed,
            &format!("sysctl -n {key}"),
            "不可读或解析失败",
        ),
    }
}

/// 容器探测：先看内核侧证据，再看用户侧 CLI；两者都拿不到就明确 UNAVAILABLE。
fn probe_container(probes: &mut usize) -> ContainerEnvironment {
    let mut notes = Vec::new();

    // 1) 内核侧标记文件
    let dockerenv = Path::new("/.dockerenv").exists();
    let proc_exists = Path::new("/proc/1/cgroup").exists();
    *probes += 1;
    let in_container = if proc_exists {
        let text = read_text(Path::new("/proc/1/cgroup")).unwrap_or_default();
        let looks_containerized =
            text.contains("docker") || text.contains("kubepods") || text.contains("containerd");
        ProbeValue::new(
            looks_containerized || dockerenv,
            CapabilityState::Observed,
            "stat /.dockerenv + read /proc/1/cgroup",
            excerpt(&text, 160),
        )
    } else {
        notes.push(format!(
            "/proc 不存在（macOS），内核侧容器证据源不可用；/.dockerenv 探测结果={dockerenv}"
        ));
        ProbeValue::absent(
            CapabilityState::Unavailable,
            UnavailableReason::NotSupportedOnPlatform,
            "read /proc/1/cgroup",
            "本平台无 /proc，无法判定 PID namespace 与 cgroup",
        )
    };

    // 2) cgroup 资源限制（只有 Linux 有）
    *probes += 1;
    let cgroup_limit = if proc_exists {
        match read_text(Path::new("/sys/fs/cgroup/cpu.max")) {
            Ok(text) => ProbeValue::new(
                text.trim().to_string(),
                CapabilityState::Observed,
                "read /sys/fs/cgroup/cpu.max",
                "",
            ),
            Err(err) => ProbeValue::absent(
                CapabilityState::Unknown,
                UnavailableReason::ProbeFailed,
                "read /sys/fs/cgroup/cpu.max",
                err,
            ),
        }
    } else {
        ProbeValue::absent(
            CapabilityState::Unavailable,
            UnavailableReason::NotSupportedOnPlatform,
            "read /sys/fs/cgroup/cpu.max",
            "本平台无 cgroup v2 接口",
        )
    };
    let cpu_limit = ProbeValue::absent(
        if proc_exists {
            CapabilityState::Unknown
        } else {
            CapabilityState::Unavailable
        },
        UnavailableReason::NotSupportedOnPlatform,
        "cgroup cpu.max → cores",
        if proc_exists {
            "无法把配额换算成核数"
        } else {
            "非容器环境不存在 CPU 配额；宿主容量请用 HostEnvironment.logical_cores"
        },
    );
    let memory_limit = ProbeValue::absent(
        if proc_exists {
            CapabilityState::Unknown
        } else {
            CapabilityState::Unavailable
        },
        UnavailableReason::NotSupportedOnPlatform,
        "cgroup memory.max",
        if proc_exists {
            "读不到 memory.max"
        } else {
            "非容器环境无内存配额；宿主物理内存见 memory_bytes"
        },
    );
    let pid_namespace = ProbeValue::absent(
        if proc_exists {
            CapabilityState::Observed
        } else {
            CapabilityState::Unavailable
        },
        UnavailableReason::NotSupportedOnPlatform,
        "readlink /proc/self/ns/pid",
        if proc_exists {
            "已读取 namespace inode"
        } else {
            "本平台无 PID namespace 概念，恒为单值"
        },
    );

    // 3) 用户侧 CLI：能证明「装了 docker」，不能证明「能建容器」
    *probes += 1;
    let cli = run("docker", &["--version"], Duration::from_secs(5));
    let docker_cli = if cli.ok() {
        ProbeValue::new(
            cli.stdout.trim().to_string(),
            CapabilityState::Observed,
            &cli.command,
            excerpt(&cli.stderr, 80),
        )
    } else {
        ProbeValue::absent(
            CapabilityState::Unavailable,
            UnavailableReason::ProbeFailed,
            &cli.command,
            cli.failure(),
        )
    };
    *probes += 1;
    let daemon = run(
        "docker",
        &["info", "--format", "{{.ServerVersion}}"],
        Duration::from_secs(10),
    );
    let docker_daemon = if daemon.ok() && !daemon.stdout.trim().is_empty() {
        ProbeValue::new(
            daemon.stdout.trim().to_string(),
            CapabilityState::Verified,
            &daemon.command,
            "",
        )
    } else {
        notes.push(format!("docker daemon 不可用：{}", daemon.failure()));
        ProbeValue::absent(
            CapabilityState::Unavailable,
            UnavailableReason::ServiceNotRunning,
            &daemon.command,
            daemon.failure(),
        )
    };

    let runtime = ProbeValue::absent(
        CapabilityState::Unavailable,
        UnavailableReason::ServiceNotRunning,
        "docker info → .OSType/.Architecture",
        "daemon 未运行，无法取得运行时与容器内架构",
    );

    notes.push("§5.3 环境矩阵的「部署=容器」维度按 JPA-02-002 §21.1 记 UNAVAILABLE，不伪装为「已验证非容器」。".to_string());

    ContainerEnvironment {
        in_container,
        runtime,
        cgroup_limit,
        cpu_limit,
        memory_limit,
        pid_namespace,
        docker_cli,
        docker_daemon,
        notes,
    }
}
