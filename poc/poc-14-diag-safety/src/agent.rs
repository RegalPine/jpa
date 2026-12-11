//! 目标 JVM 的驱动与 agent 自报账目的解析。
//!
//! # 两条装载形态都要跑
//!
//! `lib.rs` 说装载形态是「attach 侧按文件路径 `loadAgent`」，但真机取证必须把
//! **预装载**（`-agentpath:`）与**动态装载**（`jcmd JVMTI.agent_load`）各测一遍：
//! 两者落在 JVMTI 的**不同 phase** 上，而 phase 决定了能力可不可授予。本轮实测：
//! Temurin 21 arm64 上 `can_generate_method_entry_events` 在 `Agent_OnLoad` 返回 0
//! （可授予），在 `Agent_OnAttach` 返回 **98 = `JVMTI_ERROR_CAPABILITY_NOT_SUPPORTED`**
//! ——这是 HotSpot 的 phase 限制，不是本实现的缺陷（偏差 **D-210**）。因此 E1 走预装载、
//! E3 走动态装载并把「判不支持」当作**期望结果**而不是失败。
//!
//! # 为什么 stdout/stderr 落文件而不是管道
//!
//! agent 的账目走 stderr（`printf` 到重定向文件是全缓冲，但 stderr 是无缓冲的），
//! 目标自己的自报行走 stdout。两条都落文件：既避免「子进程写满 64 KB 管道而本进程还在
//! 等它退出」的经典挂死，也让原始证据可以直接进报告目录。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::jdk::Jdk;
use crate::wire::{self, Session};

/// 会话密钥。这是复测夹具自己约定的值，**不是**生产密钥（生产的 token 由
/// `diagnostics::api` 每次会话随机下发），因此可以固定写死以便复跑。
pub const TOKEN_HEX: &str = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";
/// 实例标识（HELLO.instance）。
pub const INSTANCE: &str = "0f1e2d3c-4b5a-4978-8765-4321fedcba09";
/// 下发的方法字典 id。0 是 agent 与核心共同的哨兵，故从 1 起。
pub const PROBE_ID: u64 = 1;

/// 一次跑的全部输入。
#[derive(Clone)]
pub struct Plan {
    pub agent_dylib: PathBuf,
    pub class_dir: PathBuf,
    pub main_class: String,
    /// 探针目标：内部名（`TraceTarget`，不带 `L;`，agent 侧自己归一）。
    pub probe_class: String,
    pub probe_name: String,
    pub probe_sig: String,
    pub calls: usize,
    /// 起跑前的忙等毫秒数：既是 E3 的动态装载窗口，也是给 agent 补扫（D-209）留的
    /// 解算窗口——JVMTI 把 ClassLoad 发在类准备之前，而补扫入口挂在方法回调上，
    /// 所以这一段必须**忙等**（有方法入口）而不是 sleep。
    pub busy_ms: u64,
    /// 计时前的预热调用次数：只有 cost 三臂给非零。被测循环 `work()` 若在计时区内
    /// 才触发 OSR/C2 编译，基线臂的 innerNs 会出现量级差（本轮实测 JDK 8 三样本
    /// [52.8, 14.7, 16.1] ms），离散度判据当场判红——把编译挑到计时区之外才公平。
    pub warm_calls: usize,
}

/// 一次跑的完整观测。
#[derive(serde::Serialize)]
pub struct Run {
    pub mode: String,
    pub java_rc: Option<i32>,
    pub java_killed: bool,
    pub target_stdout: String,
    pub agent_stderr: String,
    /// 逐 phase 解析出的 agent 自报账目（`phase=load` / `phase=final`）。
    pub account: BTreeMap<String, BTreeMap<String, String>>,
    /// `jcmd` 的 rc 与输出（仅动态装载臂有）。
    pub jcmd_rc: Option<i32>,
    pub jcmd_out: String,
    pub session: Session,
    pub accepted: bool,
    pub elapsed_ms: u64,
    /// `/usr/bin/time -l` 的原文（只有计时臂有）。留在结构里是为了：
    /// 失败时要能直接看到原文是什么形状，而不是只有一个 `wall_ms=None`。
    #[serde(default)]
    pub timing: String,
}

impl Run {
    /// agent 自己数出来的终态计数（`phase=final` 优先，退回 `phase=load`，
    /// 再退回本 crate 自己写入的 `timing`——`/usr/bin/time` 的数字与 agent 的账目
    /// 共用一个取数口，判据侧就不必分辨来源）。
    pub fn counter(&self, key: &str) -> Option<u64> {
        for phase in ["final", "load", "timing"] {
            if let Some(v) = self.account.get(phase).and_then(|m| m.get(key)) {
                return v.parse().ok();
            }
        }
        None
    }

    pub fn phase_line(&self, phase: &str) -> Option<&BTreeMap<String, String>> {
        self.account.get(phase)
    }
}

/// 组装 agent 的 options 串。文法由 `jvmti_agent.c` 的 `parse_options` 规定，
/// 未知键一律拒装载——所以这里拼错会立刻暴露，不会被静默默认值掩盖。
pub fn options(port: u16, plan: &Plan) -> String {
    format!(
        "host=127.0.0.1,port={port},token={TOKEN_HEX},instance={INSTANCE},probe={}|{}|{}|{}",
        PROBE_ID, plan.probe_class, plan.probe_name, plan.probe_sig
    )
}

/// 预装载臂：`-agentpath:<dylib>=<options>`。
pub fn run_preload(
    jdk: &Jdk,
    plan: &Plan,
    out_dir: &Path,
    budget: Duration,
) -> Result<Run, String> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let opts = options(port, plan);
    let agent_arg = format!("-agentpath:{}={}", plan.agent_dylib.display(), opts);
    let (out_path, err_path) = paths(out_dir, "preload");
    let started = Instant::now();
    let mut child = Command::new(jdk.java())
        .arg(&agent_arg)
        .arg("-cp")
        .arg(&plan.class_dir)
        .arg(&plan.main_class)
        .arg(plan.calls.to_string())
        .arg(plan.busy_ms.to_string())
        .arg(plan.warm_calls.to_string())
        .stdout(Stdio::from(
            std::fs::File::create(&out_path).map_err(|e| e.to_string())?,
        ))
        .stderr(Stdio::from(
            std::fs::File::create(&err_path).map_err(|e| e.to_string())?,
        ))
        .spawn()
        .map_err(|e| format!("起目标 JVM 失败：{e}"))?;
    finish_run(
        listener, &mut child, "preload", None, started, budget, &out_path, &err_path,
    )
}

/// 动态装载臂：先起一个不带 agent 的目标，再用 JDK 自带的 `jcmd` 装载。
///
/// `jcmd` 会把命令行按**逗号**再切一次（本轮实测：不加引号时 agent 只收到
/// `host`，直接判 options 非法并拒装载），所以 options 必须再套一层双引号。
pub fn run_attach(jdk: &Jdk, plan: &Plan, out_dir: &Path, budget: Duration) -> Result<Run, String> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let opts = options(port, plan);
    let (out_path, err_path) = paths(out_dir, "attach");
    let started = Instant::now();
    let mut child = Command::new(jdk.java())
        .arg("-cp")
        .arg(&plan.class_dir)
        .arg(&plan.main_class)
        .arg(plan.calls.to_string())
        .arg(plan.busy_ms.to_string())
        .arg(plan.warm_calls.to_string())
        .stdout(Stdio::from(
            std::fs::File::create(&out_path).map_err(|e| e.to_string())?,
        ))
        .stderr(Stdio::from(
            std::fs::File::create(&err_path).map_err(|e| e.to_string())?,
        ))
        .spawn()
        .map_err(|e| format!("起目标 JVM 失败：{e}"))?;
    let pid = child.id().to_string();
    // 给目标一点时间进入自循环，否则装载窗口太窄（与本命题无关的时序噪声）。
    std::thread::sleep(Duration::from_millis(700));
    let jcmd = Command::new(jdk.jcmd())
        .arg(&pid)
        .arg("JVMTI.agent_load")
        .arg(&plan.agent_dylib)
        .arg(format!("\"{opts}\""))
        .output();
    let (jcmd_rc, jcmd_out) = match jcmd {
        Ok(o) => (
            o.status.code(),
            format!(
                "{}{}",
                String::from_utf8_lossy(&o.stdout),
                String::from_utf8_lossy(&o.stderr)
            ),
        ),
        Err(e) => (None, format!("jcmd 无法执行：{e}")),
    };
    finish_run(
        listener,
        &mut child,
        "attach",
        Some((jcmd_rc, jcmd_out)),
        started,
        budget,
        &out_path,
        &err_path,
    )
}

fn finish_run(
    listener: std::net::TcpListener,
    child: &mut std::process::Child,
    mode: &str,
    jcmd: Option<(Option<i32>, String)>,
    started: Instant,
    budget: Duration,
    out_path: &Path,
    err_path: &Path,
) -> Result<Run, String> {
    let deadline = started + budget;
    let mut accepted = false;
    let mut stream = None;
    while Instant::now() < deadline {
        match listener.accept() {
            Ok((s, _)) => {
                accepted = true;
                stream = Some(s);
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if child.try_wait().ok().flatten().is_some() && !accepted {
                    // 目标已经退了还没连上：动态装载臂的正常结局之一。
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(format!("accept 失败：{e}")),
        }
    }
    let session = match stream {
        Some(mut s) => wire::read_session(&mut s, deadline, Duration::from_millis(300)),
        None => Session::default(),
    };
    let java_rc = reap(child, deadline)?;
    let java_killed = java_rc.is_none();
    let target_stdout = read_to_string(out_path);
    let agent_stderr = read_to_string(err_path);
    let account = parse_account(&agent_stderr);
    let (jcmd_rc, jcmd_out) = jcmd.unwrap_or((None, String::new()));
    Ok(Run {
        mode: mode.to_string(),
        java_rc,
        java_killed,
        target_stdout,
        agent_stderr,
        account,
        jcmd_rc,
        jcmd_out,
        session,
        accepted,
        elapsed_ms: started.elapsed().as_millis() as u64,
        timing: String::new(),
    })
}

/// 等子进程退出；到点没退就 kill（目标 JVM 挂着不走本身就是判据之一，必须记下来）。
fn reap(child: &mut std::process::Child, deadline: Instant) -> Result<Option<i32>, String> {
    loop {
        if let Some(st) = child.try_wait().map_err(|e| e.to_string())? {
            return Ok(st.code());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn paths(out_dir: &Path, tag: &str) -> (PathBuf, PathBuf) {
    (
        out_dir.join(format!("java-{tag}.out")),
        out_dir.join(format!("java-{tag}.err")),
    )
}

fn read_to_string(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

/// 把 `[jpa-agent] phase=load k=v k=v ...` 解析成 `phase -> {k -> v}`。
///
/// 这是本 crate 唯一信任 agent 的通道，所以它只做**文本抽取**、不做解释：
/// 抽取不到的键一律以 `None` 参与判据，绝不猜默认值。
pub fn parse_account(stderr: &str) -> BTreeMap<String, BTreeMap<String, String>> {
    let mut out: BTreeMap<String, BTreeMap<String, String>> = Default::default();
    for line in stderr.lines() {
        let rest = match line.strip_prefix("[jpa-agent] phase=") {
            Some(r) => r,
            None => continue,
        };
        let mut it = rest.split_whitespace();
        let Some(phase) = it.next().map(str::to_string) else {
            continue;
        };
        let mut map: BTreeMap<String, String> = Default::default();
        for kv in it {
            if let Some((k, v)) = kv.split_once('=') {
                map.insert(k.to_string(), v.to_string());
            }
        }
        // 同名 phase 后写覆盖先写：`load` 只可能一条，`final` 理论上幂等。
        out.insert(phase, map);
    }
    out
}
