//! 单个 JVM 实例场景的执行与 13 项探测（JPA-09-004 §5.2、§5.4）。

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Serialize;

use crate::capability::{
    excerpt, Capability, CapabilityState, JvmCapabilityProfile, ProbeValue, UnavailableReason,
};
use crate::env::{run, HostEnvironment};
use crate::identity::{build_with, JvmInstanceIdentity};
use crate::probe::{
    classify_io_error, discover_java_processes, java_home_from_args, jcmd_command, jcmd_listing,
    judge_permission, property_of, DiscoveryEvidence, Exec2, JvmInstanceRecord,
};

/// 一个待测场景。
pub struct Scenario {
    pub name: &'static str,
    pub flags: &'static [&'static str],
    pub purpose: &'static str,
}

/// 三套场景：正常可 Attach / 禁用 Attach / 开启 JMX（§5.4 第 1/2/7 项）。
pub fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            name: "A-normal",
            flags: &["-Xmx128m", "-XX:+UseSerialGC"],
            purpose: "基线：Attach/JFR/诊断命令应全部可用",
        },
        Scenario {
            name: "B-no-attach",
            flags: &["-Xmx128m", "-XX:+DisableAttachMechanism"],
            purpose: "目标主动禁用 attach，能力必须落到 UNAVAILABLE 而不是猜",
        },
        Scenario {
            name: "C-jmx",
            flags: &[
                "-Xmx128m",
                "-Dcom.sun.management.jmxremote",
                "-Dcom.sun.management.jmxremote.local.only=true",
            ],
            purpose: "本地 JMX connector 打开，验证 JMX 可用性判定",
        },
    ]
}

/// 主机侧快照（把 env 的 ProbeValue 摊平给判定层用）。
#[derive(Debug, Clone, Serialize)]
pub struct HostSnapshot {
    pub logical_cores: ProbeValue<usize>,
    pub os_name: ProbeValue<String>,
    pub os_kernel: ProbeValue<String>,
    pub arch: ProbeValue<String>,
    pub translated: ProbeValue<bool>,
    pub container_state: CapabilityState,
    pub container_note: String,
    pub root_process_note: String,
    pub euid: u32,
}

impl HostSnapshot {
    pub fn from_env(host: &HostEnvironment, root_note: String, euid: u32) -> Self {
        Self {
            logical_cores: host.logical_cores.clone(),
            os_name: host.os_name.clone(),
            os_kernel: host.os_kernel.clone(),
            arch: host.arch.clone(),
            translated: host.translated_by_rosetta.clone(),
            container_state: host.container.in_container.state,
            container_note: host.container.notes.join("；"),
            root_process_note: root_note,
            euid,
        }
    }
}

pub struct Toolchain {
    pub java: PathBuf,
    pub javac: PathBuf,
    pub jcmd: PathBuf,
    pub java_home: PathBuf,
    pub classes: PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScenarioOutcome {
    pub scenario: &'static str,
    pub purpose: &'static str,
    pub record: JvmInstanceRecord,
    pub identity: JvmInstanceIdentity,
    pub profile: JvmCapabilityProfile,
    pub vm_version_line: String,
    pub jcmd_calls: Vec<JcmdCall>,
    pub identity_components: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct JcmdCall {
    pub invocation: String,
    pub ok: bool,
    pub elapsed_ms: u64,
    pub detail: String,
}

/// 架构名归一：JVM 的 os.arch 与 uname -m 用词不同，不能直接字面比较。
fn normalize_arch(raw: &str) -> &str {
    match raw {
        "aarch64" | "arm64" => "arm64",
        "x86_64" | "amd64" | "x64" => "amd64",
        other => other,
    }
}

/// 启动一个场景 JVM（不探测），返回子进程与输出落盘路径。
///
/// 主流程先并发拉起 A/B/C 三个 JVM、再逐个探测、最后统一回收：
/// 这样每一次探测发生时其他实例仍然存活，§5.4 第 1 项「多个 JVM 同时运行」才是真证据。
pub fn spawn_scenario(
    spec: &Scenario,
    tc: &Toolchain,
    out_dir: &Path,
) -> (std::process::Child, PathBuf) {
    let log_path = out_dir.join(format!("POC-02-{}-stdout.txt", spec.name));
    let log = std::fs::File::create(&log_path).ok();

    let mut args: Vec<String> = spec.flags.iter().map(|s| s.to_string()).collect();
    args.push("-cp".to_string());
    args.push(tc.classes.display().to_string());
    args.push("DemoJvm".to_string());
    args.push("45".to_string());

    let mut command = std::process::Command::new(&tc.java);
    command.args(&args);
    if let Some(file) = log {
        // 用文件承接输出：管道缓冲区写满会把被测进程阻塞住，污染时序
        command
            .stdout(Stdio::from(file.try_clone().expect("复制句柄失败")))
            .stderr(Stdio::from(file));
    } else {
        command.stdout(Stdio::null()).stderr(Stdio::null());
    }

    match command.spawn() {
        Ok(child) => (child, log_path),
        Err(err) => panic!("场景 {} 的 JVM 启动失败：{err}", spec.name),
    }
}

/// 对一个存活的 JVM 完成 13 项探测与能力档案。
pub fn probe_scenario(
    spec: &Scenario,
    pid: u32,
    tc: &Toolchain,
    out_dir: &Path,
    host: &HostSnapshot,
    host_id: &ProbeValue<String>,
) -> ScenarioOutcome {
    let log_path = out_dir.join(format!("POC-02-{}-stdout.txt", spec.name));
    let rendered = format!("{} {}", tc.java.display(), spec.flags.join(" "));

    // 等 JVM 真正进入进程表（§5.4 第 2 项：启动可见性）
    let appeared_after_ms = wait_until_visible(pid);

    let jcmd = jcmd_command(&tc.jcmd, pid, "VM.system_properties");
    let sys_props = if jcmd.ok {
        jcmd.stdout.clone()
    } else {
        String::new()
    };
    let command_line = jcmd_command(&tc.jcmd, pid, "VM.command_line");
    let flags = jcmd_command(&tc.jcmd, pid, "VM.flags");
    let version = jcmd_command(&tc.jcmd, pid, "VM.version");
    let jfr = jcmd_command(&tc.jcmd, pid, "JFR.check");
    let help = jcmd_command(&tc.jcmd, pid, "help");
    let heap = jcmd_command(&tc.jcmd, pid, "GC.heap_info");
    let threads = jcmd_command(&tc.jcmd, pid, "Thread.print");

    let jcmd_calls = vec![
        call(&jcmd),
        call(&command_line),
        call(&flags),
        call(&version),
        call(&jfr),
        call(&help),
        call(&heap),
        call(&threads),
    ];

    // --- §5.2 第 1 项：进程发现（双源交叉） ---
    let (rows, _count, _ps_excerpt) = discover_java_processes();
    let self_row = rows.iter().find(|row| row.pid == pid).cloned();
    let listing = jcmd_listing(&tc.jcmd);
    let jcmd_lists_it = listing
        .value
        .as_ref()
        .map(|list| list.iter().any(|(p, _)| *p == pid))
        .unwrap_or(false);
    let discovery_state = match (self_row.is_some(), listing.value.is_some(), jcmd_lists_it) {
        (true, true, true) => CapabilityState::Verified,
        (true, true, false) if spec.flags.contains(&"-XX:+DisableAttachMechanism") => {
            CapabilityState::Observed
        }
        (true, _, _) => CapabilityState::Inferred,
        (false, _, _) => CapabilityState::Unknown,
    };
    let discovery = DiscoveryEvidence {
        ps_pid: self_row.is_some(),
        jcmd_lists_it,
        state: discovery_state,
        ps_evidence: self_row
            .as_ref()
            .map(|row| {
                format!(
                    "ps 命中：pid={} user={} started={}",
                    row.pid, row.user, row.started
                )
            })
            .unwrap_or_else(|| "ps 未命中该 PID".to_string()),
        jcmd_evidence: format!(
            "jcmd -l {}；{}",
            listing.state.label(),
            excerpt(&listing.evidence, 200)
        ),
    };

    // --- §5.2 第 3 项：命令行 ---
    let command_line_value = if command_line.ok {
        let vm = property_of(&command_line.stdout, "command")
            .or_else(|| {
                command_line
                    .stdout
                    .lines()
                    .find(|l| l.contains("java-command"))
                    .map(|l| l.to_string())
            })
            .unwrap_or_else(|| command_line.stdout.replace('\n', " "));
        ProbeValue::new(
            vm,
            CapabilityState::Verified,
            &command_line.invocation,
            excerpt(&command_line.stdout, 300),
        )
    } else if let Some(row) = &self_row {
        ProbeValue::new(
            row.args.clone(),
            CapabilityState::Observed,
            "ps -axo args（attach 不可用时的退路）",
            format!("attach 失败：{}", command_line.failure),
        )
    } else {
        ProbeValue::absent(
            CapabilityState::Unknown,
            UnavailableReason::ProbeFailed,
            &command_line.invocation,
            command_line.failure.clone(),
        )
    };

    // --- §5.2 第 4 项：JVM 版本 ---
    let jvm_version = match property_of(&sys_props, "java.version") {
        Some(v) => ProbeValue::new(
            v.clone(),
            CapabilityState::Verified,
            &jcmd.invocation,
            format!("java.version={v}"),
        ),
        None => {
            // 退路 1：VM.version 的 HotSpot 行；退路 2：我们自己知道启动的是哪个 home
            if version.ok {
                ProbeValue::new(
                    version.first_line(),
                    CapabilityState::Observed,
                    &version.invocation,
                    excerpt(&version.stdout, 200),
                )
            } else {
                ProbeValue::absent(
                    CapabilityState::Unknown,
                    UnavailableReason::ProbeFailed,
                    &jcmd.invocation,
                    jcmd.failure.clone(),
                )
            }
        }
    };

    // --- §5.2 第 5 项：Vendor ---
    let jvm_vendor = match property_of(&sys_props, "java.vendor")
        .or_else(|| property_of(&sys_props, "java.vm.vendor"))
    {
        Some(v) => ProbeValue::new(
            v.clone(),
            CapabilityState::Verified,
            &jcmd.invocation,
            format!("java.vendor={v}"),
        ),
        None => {
            // attach 不可用时：从 java home 的 release 文件推断，状态必须是 INFERRED
            ProbeValue::absent(
                CapabilityState::Inferred,
                UnavailableReason::DisabledByTarget,
                &format!("read {}/release", tc.java_home.display()),
                format!("attach 不可用（{}），只能按安装目录推断厂商", jcmd.failure),
            )
        }
    };

    // --- §5.2 第 6 项：Java Home ---
    let java_home_value = match property_of(&sys_props, "java.home") {
        Some(h) => ProbeValue::new(
            h,
            CapabilityState::Verified,
            &jcmd.invocation,
            String::new(),
        ),
        None => match (
            &command_line_value.value,
            self_row.as_ref().and_then(|r| java_home_from_args(&r.args)),
        ) {
            (_, Some(home)) => ProbeValue::new(
                home,
                CapabilityState::Inferred,
                "ps args 首段回推可执行文件的上上级",
                jcmd.failure.clone(),
            ),
            _ => ProbeValue::absent(
                CapabilityState::Unknown,
                UnavailableReason::ProbeFailed,
                &jcmd.invocation,
                jcmd.failure.clone(),
            ),
        },
    };

    // --- §5.2 第 7 项：JVM 参数 ---
    let jvm_flags = if flags.ok {
        ProbeValue::new(
            flags.stdout.trim().to_string(),
            CapabilityState::Verified,
            &flags.invocation,
            excerpt(&flags.stdout, 200),
        )
    } else if let Some(row) = &self_row {
        ProbeValue::new(
            row.args.clone(),
            CapabilityState::Observed,
            "ps args 中的 -X/-XX 片段（attach 被拒时的退路）",
            flags.failure.clone(),
        )
    } else {
        ProbeValue::absent(
            CapabilityState::Unknown,
            UnavailableReason::ProbeFailed,
            &flags.invocation,
            flags.failure.clone(),
        )
    };

    // --- §5.2 第 8/9 项：OS 与架构（目标进程视角） ---
    let os_value = match property_of(&sys_props, "os.name") {
        Some(v) => ProbeValue::new(
            v.clone(),
            CapabilityState::Verified,
            &jcmd.invocation,
            format!("os.name={v}"),
        ),
        None => ProbeValue::absent(
            CapabilityState::Inferred,
            UnavailableReason::DisabledByTarget,
            "jcmd VM.system_properties os.name",
            format!("取不到，退回宿主探测值 {:?}", host.os_name.value),
        ),
    };
    let arch_value = match property_of(&sys_props, "os.arch") {
        Some(v) => {
            // 宿主 arch 与 JVM 报告的 arch 不一致时（Rosetta）必须标 CONFLICTED
            // aarch64/x86_64 是 JVM 侧叫法，与 uname 的 arm64/amd64 必须归一后再比，
            // 否则会把同一架构误判成 CONFLICTED
            let mismatch = host
                .arch
                .value
                .as_deref()
                .map(|h| normalize_arch(h) != normalize_arch(&v))
                .unwrap_or(false);
            if mismatch {
                ProbeValue::absent(
                    CapabilityState::Conflicted,
                    UnavailableReason::ProbeFailed,
                    "jcmd VM.system_properties os.arch",
                    format!(
                        "JVM 报 {v}，宿主报 {:?}：目标进程运行在转译/异构 ABI 下",
                        host.arch.value
                    ),
                )
            } else {
                ProbeValue::new(
                    v.clone(),
                    CapabilityState::Verified,
                    &jcmd.invocation,
                    format!("os.arch={v}"),
                )
            }
        }
        None => ProbeValue::absent(
            CapabilityState::Inferred,
            UnavailableReason::DisabledByTarget,
            "jcmd os.arch",
            format!("退回宿主 {:?}", host.arch.value),
        ),
    };

    // --- §5.2 第 10 项：容器环境 ---
    let container_value = match host.container_state {
        CapabilityState::Unavailable => ProbeValue::absent(
            CapabilityState::Unavailable,
            UnavailableReason::NotSupportedOnPlatform,
            "readlink /proc/<pid>/ns/pid + /proc/1/cgroup",
            host.container_note.clone(),
        ),
        _ => ProbeValue::absent(
            CapabilityState::Unknown,
            UnavailableReason::ProbeFailed,
            "cgroup 探针",
            host.container_note.clone(),
        ),
    };

    // --- §5.2 第 11 项：进程权限 ---
    let row_for_permission = self_row.clone().unwrap_or(crate::probe::PsRow {
        pid,
        started: String::new(),
        user: std::env::var("USER").unwrap_or_else(|_| "<unknown>".to_string()),
        comm: tc.java.display().to_string(),
        args: rendered.clone(),
    });
    let permission = judge_permission(&row_for_permission, host.euid);

    // --- §5.2 第 12 项：Attach 可用性 ---
    let attach = if version.ok {
        ProbeValue::new(
            version.stdout.trim().to_string(),
            CapabilityState::Verified,
            &version.invocation,
            format!("发现耗时 {appeared_after_ms} ms"),
        )
    } else if version.looks_attach_disabled() {
        ProbeValue::absent(
            CapabilityState::Unavailable,
            UnavailableReason::DisabledByTarget,
            &version.invocation,
            format!(
                "{}（发现耗时 {appeared_after_ms} ms）",
                excerpt(&version.failure, 200)
            ),
        )
    } else {
        ProbeValue::absent(
            CapabilityState::Unknown,
            UnavailableReason::ProbeFailed,
            &version.invocation,
            version.failure.clone(),
        )
    };

    // --- §5.2 第 13 项：JMX 可用性 ---
    let jmx_property = property_of(&sys_props, "com.sun.management.jmxremote");
    let jmx = match (
        jmx_property,
        spec.flags.contains(&"-Dcom.sun.management.jmxremote"),
    ) {
        (Some(v), _) => ProbeValue::new(
            format!("com.sun.management.jmxremote={v}"),
            CapabilityState::Verified,
            &jcmd.invocation,
            format!(
                "ManagementAgent 命令可用：{}",
                help.stdout.contains("ManagementAgent")
            ),
        ),
        (None, true) => ProbeValue::new(
            "启动参数含 -Dcom.sun.management.jmxremote".to_string(),
            CapabilityState::UserProvided,
            "启动参数回读（attach 不可用，无法二次校验）",
            jcmd.failure.clone(),
        ),
        (None, false) => ProbeValue::absent(
            CapabilityState::Unavailable,
            UnavailableReason::DisabledByTarget,
            &jcmd.invocation,
            "目标未开启 jmxremote 属性，且无 ManagementAgent 启动证据",
        ),
    };

    let identity = build_with(host_id, pid, Some(&tc.jcmd));
    let mut capabilities = build_capabilities(
        &jcmd,
        &version,
        &jfr,
        &help,
        &heap,
        &threads,
        spec,
        host,
        container_value.state,
    );
    // 身份第二分量的精度必须单独成档：`ps -o lstart` 只到秒，
    // 同秒启动的实例仅靠它无法区分（本轮实测），高精度来源才是真证据。
    capabilities.push(match identity.start_time_ms.state {
        CapabilityState::Verified => Capability::available(
            "INSTANCE_START_TIME_PRECISION",
            CapabilityState::Verified,
            &identity.start_time_ms.method,
            format!(
                "start_ms={}（{}）；ps lstart='{}' 仅秒级",
                identity.start_time_ms.value.unwrap_or_default(),
                identity.start_time_ms.evidence,
                identity
                    .process_start_time
                    .value
                    .clone()
                    .unwrap_or_default(),
            ),
            "PID 复用时的实例区分依据",
        ),
        state => Capability::blocked(
            "INSTANCE_START_TIME_PRECISION",
            state,
            identity
                .start_time_ms
                .reason
                .unwrap_or(UnavailableReason::ProbeFailed),
            &identity.start_time_ms.method,
            format!(
                "毫秒级启动时刻不可得：{}；秒级 lstart='{}'",
                excerpt(&identity.start_time_ms.evidence, 120),
                identity
                    .process_start_time
                    .value
                    .clone()
                    .unwrap_or_default(),
            ),
            "PID 复用时的实例区分依据",
        ),
    });
    let profile = JvmCapabilityProfile::new(
        identity.jvm_instance_id.clone(),
        pid,
        spec.name,
        capabilities,
    );
    let identity_components = identity.identity_components;

    let record = JvmInstanceRecord {
        scenario: spec.name,
        discovery,
        pid,
        command_line: command_line_value,
        jvm_version,
        jvm_vendor,
        java_home: java_home_value,
        jvm_flags,
        os: os_value,
        arch: arch_value,
        container: container_value,
        permission,
        attach,
        jmx,
        observed_at: crate::identity::wall_clock_utc(),
    };

    let vm_version_line = if version.ok {
        version.first_line()
    } else {
        format!("attach 不可用：{}", excerpt(&version.failure, 80))
    };

    // 收尾由主流程统一执行（保持三个实例在探测期间同时存活）
    let self_stdout = std::fs::read_to_string(&log_path).unwrap_or_default();

    let mut outcome = ScenarioOutcome {
        scenario: spec.name,
        purpose: spec.purpose,
        record,
        identity,
        profile,
        vm_version_line,
        jcmd_calls,
        identity_components,
    };
    // 把 DemoJvm 自报的 pid 追加进记录证据，用于交叉验证 `child.id()` 与 JVM 自见 PID
    outcome.record.discovery.ps_evidence = format!(
        "{}；JVM 自报：{}",
        outcome.record.discovery.ps_evidence,
        excerpt(&self_stdout, 200)
    );
    outcome
}

fn call(exec: &Exec2) -> JcmdCall {
    JcmdCall {
        invocation: exec.invocation.clone(),
        ok: exec.ok,
        elapsed_ms: exec.elapsed_ms,
        detail: if exec.ok {
            excerpt(&exec.stdout, 200)
        } else {
            excerpt(&exec.failure, 200)
        },
    }
}

/// 等到目标 PID 出现在进程表里，返回耗时（毫秒）。
fn wait_until_visible(pid: u32) -> u64 {
    let begin = std::time::Instant::now();
    loop {
        let exec = run(
            "ps",
            &["-o", "pid=", "-p", &pid.to_string()],
            Duration::from_secs(2),
        );
        if exec.ok() && exec.stdout.trim() == pid.to_string() {
            return begin.elapsed().as_millis() as u64;
        }
        if begin.elapsed() > Duration::from_secs(10) {
            return begin.elapsed().as_millis() as u64;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// 组装能力档案。每条都写清「判定依据」，不允许无证据的 AVAILABLE。
#[allow(clippy::too_many_arguments)]
fn build_capabilities(
    props: &Exec2,
    version: &Exec2,
    jfr: &Exec2,
    help: &Exec2,
    heap: &Exec2,
    threads: &Exec2,
    spec: &Scenario,
    host: &HostSnapshot,
    container_state: CapabilityState,
) -> Vec<Capability> {
    let attach_ok = version.ok;
    let disabled = version.looks_attach_disabled();
    let impact_attach = "在线诊断（JPA-05 全部域）";
    let mut caps = Vec::new();

    caps.push(if attach_ok {
        Capability::available(
            "ATTACH",
            CapabilityState::Verified,
            &version.invocation,
            excerpt(&version.stdout, 160),
            impact_attach,
        )
    } else {
        Capability::blocked(
            "ATTACH",
            if disabled {
                CapabilityState::Unavailable
            } else {
                CapabilityState::Unknown
            },
            if disabled {
                UnavailableReason::DisabledByTarget
            } else {
                UnavailableReason::ProbeFailed
            },
            &version.invocation,
            excerpt(&version.failure, 160),
            impact_attach,
        )
    });

    // 诊断命令面（决定 JFR/heap/thread 三项能否落地）
    let command_surface = if help.ok {
        let list = [
            "JFR.start",
            "JFR.check",
            "GC.heap_info",
            "Thread.print",
            "ManagementAgent",
        ];
        let present: Vec<&str> = list
            .iter()
            .copied()
            .filter(|name| help.stdout.contains(name))
            .collect();
        Capability::available(
            "JCMD_DIAGNOSTIC_COMMANDS",
            CapabilityState::Verified,
            &help.invocation,
            format!("可用：{}", present.join(",")),
            "在线诊断命令编排",
        )
    } else {
        Capability::blocked(
            "JCMD_DIAGNOSTIC_COMMANDS",
            if disabled {
                CapabilityState::Unavailable
            } else {
                CapabilityState::Unknown
            },
            if disabled {
                UnavailableReason::DisabledByTarget
            } else {
                UnavailableReason::ProbeFailed
            },
            &help.invocation,
            excerpt(&help.failure, 160),
            "在线诊断命令编排",
        )
    };
    caps.push(command_surface);

    caps.push(if jfr.ok {
        Capability::available(
            "JFR_CONTROL",
            CapabilityState::Verified,
            &jfr.invocation,
            excerpt(&jfr.stdout, 160),
            "JFR 采集（JPA-03-003）",
        )
    } else {
        Capability::blocked(
            "JFR_CONTROL",
            if disabled {
                CapabilityState::Unavailable
            } else {
                CapabilityState::Unknown
            },
            if disabled {
                UnavailableReason::DisabledByTarget
            } else {
                UnavailableReason::ProbeFailed
            },
            &jfr.invocation,
            excerpt(&jfr.failure, 160),
            "JFR 采集（JPA-03-003）",
        )
    });

    caps.push(if heap.ok {
        Capability::available(
            "MEMORY_MBEAN",
            CapabilityState::Verified,
            &heap.invocation,
            excerpt(&heap.stdout, 160),
            "内存/GC 分析（JPA-01-004/005）",
        )
    } else {
        Capability::blocked(
            "MEMORY_MBEAN",
            if disabled {
                CapabilityState::Unavailable
            } else {
                CapabilityState::Unknown
            },
            if disabled {
                UnavailableReason::DisabledByTarget
            } else {
                UnavailableReason::ProbeFailed
            },
            &heap.invocation,
            excerpt(&heap.failure, 160),
            "内存/GC 分析（JPA-01-004/005）",
        )
    });

    caps.push(if threads.ok {
        Capability::available(
            "THREAD_INSPECTION",
            CapabilityState::Verified,
            &threads.invocation,
            excerpt(&threads.stdout, 160),
            "线程与锁分析（JPA-01-006）",
        )
    } else {
        Capability::blocked(
            "THREAD_INSPECTION",
            if disabled {
                CapabilityState::Unavailable
            } else {
                CapabilityState::Unknown
            },
            if disabled {
                UnavailableReason::DisabledByTarget
            } else {
                UnavailableReason::ProbeFailed
            },
            &threads.invocation,
            excerpt(&threads.failure, 160),
            "线程与锁分析（JPA-01-006）",
        )
    });

    // 系统属性面：版本/家目录/OS 语义的权威来源
    caps.push(if props.ok {
        Capability::available(
            "SYSTEM_PROPERTY_INSPECTION",
            CapabilityState::Verified,
            &props.invocation,
            excerpt(&props.stdout, 160),
            "JVM 版本与路径识别（JPA-02-002 §5）",
        )
    } else {
        Capability::blocked(
            "SYSTEM_PROPERTY_INSPECTION",
            if disabled {
                CapabilityState::Unavailable
            } else {
                CapabilityState::Unknown
            },
            if disabled {
                UnavailableReason::DisabledByTarget
            } else {
                UnavailableReason::ProbeFailed
            },
            &props.invocation,
            excerpt(&props.failure, 160),
            "JVM 版本与路径识别（JPA-02-002 §5）",
        )
    });

    // 容器感知：依赖 /proc，本平台结构性不可用
    caps.push(match container_state {
        CapabilityState::Unavailable => Capability::blocked(
            "CONTAINER_AWARENESS",
            CapabilityState::Unavailable,
            UnavailableReason::NotSupportedOnPlatform,
            "readlink /proc/<pid>/ns/pid",
            "macOS 无 /proc；docker daemon 未运行，无法构造容器样本",
            "Container CPU Limit / PID namespace 识别（JPA-02-002 §21.1）",
        ),
        _ => Capability::available(
            "CONTAINER_AWARENESS",
            CapabilityState::Observed,
            "cgroup 探针",
            "见容器维度记录",
            "容器资源上限识别",
        ),
    });

    // 宿主 CPU 容量 vs 容器配额：两个字段必须同时存在且语义不同
    caps.push(Capability::new_capacity(host, spec.name));

    caps
}

/// 给能力档案补一条「宿主容量已识别」的记录（§5.5 第 2 条的前半部分）。
impl Capability {
    fn new_capacity(host: &HostSnapshot, _scenario: &str) -> Capability {
        match &host.logical_cores.value {
            Some(cores) => Capability {
                name: "HOST_CPU_CAPACITY",
                state: host.logical_cores.state,
                method: host.logical_cores.method.clone(),
                evidence: format!(
                    "逻辑核 {cores}；与 Container CPU Limit 是两个独立字段，不可混用"
                ),
                reason: None,
                impact: "采集节流与任务并发上限（JPA-07-008 §5）",
            },
            None => Capability::blocked(
                "HOST_CPU_CAPACITY",
                CapabilityState::Unknown,
                UnavailableReason::ProbeFailed,
                "sysctl -n hw.logicalcpu",
                "宿主逻辑核读取失败",
                "采集节流与任务并发上限（JPA-07-008 §5）",
            ),
        }
    }
}

/// 用一个 root 属主的真实进程验证权限判定分支（§5.4 第 4 项）。
pub fn privileged_target_probe(euid: u32) -> String {
    let exec = run("ps", &["-axo", "pid=,user=,comm="], Duration::from_secs(8));
    let root_row = exec.stdout.lines().find_map(|line| {
        let mut it = line.split_whitespace();
        let pid = it.next()?.parse::<u32>().ok()?;
        let user = it.next()?;
        if user == "root" && pid != 0 {
            Some((pid, it.next().unwrap_or("").to_string()))
        } else {
            None
        }
    });
    match root_row {
        Some((pid, comm)) => {
            // 不真的 attach（那不是 JVM），只验证两个可观测事实：属主可读、提权不可得
            let id_exec = run("id", &["-u"], Duration::from_secs(2));
            let attempt = run(
                "jcmd",
                &[&pid.to_string(), "VM.version"],
                Duration::from_secs(8),
            );
            let denied = std::fs::read_dir("/var/root");
            let errno = match denied {
                Err(err) => format!(
                    "read_dir /var/root → {}",
                    match err.kind() {
                        std::io::ErrorKind::PermissionDenied =>
                            format!("EACCES（{}）", classify_io_error(&err)),
                        other => format!("{other:?}"),
                    }
                ),
                Ok(_) => "read_dir /var/root 实际可读".to_string(),
            };
            format!(
                "真实 root 进程 pid={pid} comm={comm}：属主可由 ps 读到；euid={}；对非 JVM 的 root 进程执行 jcmd 结果={}；提权对照：{errno}",
                id_exec.stdout.trim(),
                if attempt.ok() { "意外成功" } else { "失败（与判定规则一致）" }
            )
        }
        None => format!("未找到 root 属主进程（euid={euid}），权限维度缺样本"),
    }
}
