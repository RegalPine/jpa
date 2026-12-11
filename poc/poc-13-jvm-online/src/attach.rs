//! 臂 4 —— Attach（WP-P7-004 的独立复测）。
//!
//! # 独立在哪
//!
//! 产品侧走的是自研 `AttachBridge.java` 子进程 + `com.sun.tools.attach`（入口文档 **D-159**：
//! JDK 9+ 不把 `sun.tools.attach` 导出给 unnamed module，只能从公开超类查方法）。本臂刻意
//! **不起桥**，只用 JDK 自带的 `jcmd`——它内部同样走 attach 机制，于是「外部进程能不能连上
//! 一台活 JVM」这件事有了第二个独立证人：若桥说能连而 `jcmd` 说不能，问题在我们自己写的
//! 胶水层；若两者都说不能，才是环境或目标的问题。
//!
//! # 负面臂真正的发现（不是「能不能拒」，而是「拒了以后凭什么归因」）
//!
//! 本臂跑了四种已知真值的 PID 状态（[`denial_matrix`]），把「真实原因」与「只看 jcmd
//! 文本会读成什么」并排入档。本机实测（temurin-21.0.13.1 与 Oracle 8u202）：
//!
//! | 真值 | JDK 21 | JDK 8 |
//! |---|---|---|
//! | `-XX:+DisableAttachMechanism` | `The VM does not support the attach mechanism` | 同左 |
//! | PID 未分配 | `pid: N, state is not ready to participate in attach handshake!` | `java.io.IOException: No such process` |
//! | 活着的非 JVM | 与上一格**同一句** | `Unable to open socket file: target process not responding or HotSpot VM not loaded` |
//! | 已退出的 JVM | 与上两格**同一句** | `No such process` |
//!
//! 两个结论：① JDK 21 把「不存在 / 非 JVM / 已退出」合成了同一句 ⇒ 仅凭文本连这三格都分不开；
//! ② `Unable to open socket file: …` 在 Linux HotSpot 上是「目标禁用 attach」的标准输出，
//! 在本机 JDK 8 上却属于「PID 不是 JVM」⇒ 同一句文本跨平台指向两种归因。因此产品侧的
//! `DisabledByTarget` 必须拿**不走 attach 的旁证**定因（`ps` 是唯一不需要 attach 就能读到
//! JVM 命令行的通道）⇒ 入口文档 D-153 与 D-163。
//!
//! 旁证之外还有一个时长事实：`jcmd` 对一台活着的非 JVM 要跑满 **≈6 s** 才失败（本机两代
//! JDK 实测），而不是立即报错——它是在等 attach 握手。所以「给 attach 配一个比它更短的超时」
//! 会把一次本可归因的失败读成 `TIMEOUT`（产品侧默认 10 s，高于此值，⇒ POC-13 报告 §8.2）。

use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::jdk::{run, Jdk};

const MAIN_CLASS: &str = "com.jpa.smoke.LockTarget";

/// 一次 `jcmd` 往返。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Operation {
    pub command: &'static str,
    pub ok: bool,
    pub millis: u128,
    pub excerpt: String,
}

/// 负面臂（`-XX:+DisableAttachMechanism`）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NegativeProbe {
    pub attempted: bool,
    pub spawn_ok: bool,
    pub target_pid: Option<u32>,
    pub attach_rejected: bool,
    /// 探测结束时目标是否还活着（`ps` 判定，不靠 attach）。
    pub target_alive: bool,
    /// 目标命令行里是否真的带着那面旗标。
    pub flag_present: bool,
    pub raw: String,
    pub classification: String,
    pub notes: Vec<String>,
}

impl NegativeProbe {
    fn not_attempted(why: &str) -> NegativeProbe {
        NegativeProbe {
            attempted: false,
            spawn_ok: false,
            target_pid: None,
            attach_rejected: false,
            target_alive: false,
            flag_present: false,
            raw: String::new(),
            classification: format!("未跑：{why}"),
            notes: Vec::new(),
        }
    }
}

/// 臂 4 的结论。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AttachReport {
    pub operations: Vec<Operation>,
    pub negative: NegativeProbe,
    pub grade: &'static str,
    pub notes: Vec<String>,
}

/// 从目标 stdout 里读 `pid=NNN`（`LockTarget` 的 `report()` 行）。
///
/// 只认**纯数字**尾巴：真机那行形如 `LOCK_TARGET holders=2 … pid=48123`，而 JDK 8 的
/// `RuntimeMXBean#getName()` 会给 `48123@host`——若目标改用 host 形式，这里必须回 None
/// 让调用方报错，而不是把 `48123@host` 塞进 `parse` 然后静默丢一个 None。
pub fn parse_pid_line(text: &str) -> Option<u32> {
    for line in text.lines() {
        let Some(at) = line.find("pid=") else {
            continue;
        };
        let tail = &line[at + 4..];
        let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(pid) = digits.parse::<u32>() {
            return Some(pid);
        }
    }
    None
}

fn excerpt(text: &str, limit: usize) -> String {
    let flat: String = text
        .chars()
        .filter(|c| *c != '\n' && *c != '\r')
        .collect::<String>();
    let take: String = flat.chars().take(limit).collect();
    if flat.chars().count() > limit {
        format!("{take}…")
    } else {
        take
    }
}

/// 不靠 attach 的存活/命令行探测：`/bin/ps -p PID -o pid=,args=`。
fn ps_args(pid: u32, budget: Duration) -> Option<String> {
    let result = run(
        Path::new("/bin/ps"),
        &["-p", &pid.to_string(), "-o", "pid=,args="],
        budget,
    );
    result.ok.then_some(result.stdout)
}

/// 目标自己有没有退出。`ps` 返回非零即「没有这个进程」。
fn alive(pid: u32, budget: Duration) -> bool {
    run(Path::new("/bin/ps"), &["-p", &pid.to_string()], budget).ok
}

/// 只看文本会得到什么结论——**故意不掺任何旁证**，这一列的存在就是为了与 `truth` 对摊。
#[must_use]
pub fn looks_like(text: &str) -> &'static str {
    let lowered = text.to_ascii_lowercase();
    if lowered.contains("does not support the attach mechanism")
        || lowered.contains("disableattachmechanism")
        || lowered.contains("unable to open socket file")
    {
        // 最后那条是 Linux HotSpot 的禁用口径；在本机 JDK 8 它属于「PID 不是 JVM」。
        "disabled"
    } else if lowered.contains("not ready to participate in attach handshake") {
        // JDK 21 用它同时表示「不存在」「非 JVM」「已退出的 JVM」。
        "ambiguous"
    } else if lowered.contains("no such process") || lowered.contains("process not found") {
        "gone"
    } else {
        "other"
    }
}

/// 一格归因对照：真值、原文、只读文本的结论、耗时。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DenialCell {
    /// 我们**知道**的真实原因（由脚本控制变量得到，不是推断）
    pub truth: &'static str,
    /// 按真值应当读成什么
    pub expected: &'static str,
    /// 只看文本读成的东西
    pub looks_like: &'static str,
    /// 文本与真值是否一致
    pub agrees: bool,
    pub millis: u128,
    pub raw: String,
}

/// 起一台自报 PID 的目标，拿它的 pid。
fn spawn_reported(
    jdk: &Jdk,
    class_dir: &Path,
    extra_args: &[&str],
    life: u64,
) -> Option<(u32, std::process::Child)> {
    use std::io::Read;
    let mut cmd = std::process::Command::new(jdk.tool("java"));
    cmd.args(extra_args)
        .arg("-Xmx96m")
        .arg("-cp")
        .arg(class_dir)
        .arg(MAIN_CLASS)
        .arg("--life-seconds")
        .arg(life.to_string())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().ok()?;
    let mut buf = String::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    if let Some(handle) = child.stdout.as_mut() {
        let mut chunk = [0u8; 4096];
        while std::time::Instant::now() < deadline && !buf.contains("pid=") {
            match handle.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => buf.push_str(&String::from_utf8_lossy(&chunk[..n])),
                Err(_) => break,
            }
        }
    }
    parse_pid_line(&buf).map(|pid| (pid, child))
}

/// 对某个 pid 跑一次 `jcmd VM.version` 并成格。
fn cell(
    jdk: &Jdk,
    truth: &'static str,
    expected: &'static str,
    pid: u32,
    budget: Duration,
) -> DenialCell {
    let attempt = run(&jdk.tool("jcmd"), &[&pid.to_string(), "VM.version"], budget);
    let raw = attempt.output();
    let looks = looks_like(&raw);
    DenialCell {
        truth,
        expected,
        looks_like: looks,
        agrees: looks == expected,
        millis: attempt.millis,
        raw: excerpt(&raw, 240),
    }
}

/// 四格归因矩阵。`classes` 缺席时只跑不需目标的两格（枚举面仍能跑）。
///
/// 为什么不能只跑「禁用」那一格：单拿一句禁用文本证不了「文本不足以定因」——
/// 必须把已知真值的四种状态同批跑一遍，才能把「哪一格读错了」算出来。
pub fn denial_matrix(
    jdk: &Jdk,
    classes: Option<&Path>,
    life: u64,
    budget: Duration,
) -> Vec<DenialCell> {
    let mut cells = Vec::new();
    // 格 1：肯定未分配的 PID（macOS 的 kern.maxpid 远小于 999999）。
    cells.push(cell(jdk, "PID 未分配", "gone", 999_999, budget));
    // 格 2：一台活着的非 JVM——`/bin/sleep`，它与 JVM 的唯一共同点是都有 pid。
    let sleeper = std::process::Command::new("/bin/sleep").arg("60").spawn();
    if let Ok(mut child) = sleeper {
        let pid = child.id();
        cells.push(cell(jdk, "活着的非 JVM", "not-a-jvm", pid, budget));
        let _ = child.kill();
        let _ = child.wait();
    }
    let Some(dir) = classes else { return cells };
    // 格 3：目标主动禁用 attach。
    if let Some((pid, mut child)) = spawn_reported(jdk, dir, &["-XX:+DisableAttachMechanism"], life)
    {
        cells.push(cell(jdk, "目标禁用 attach", "disabled", pid, budget));
        let _ = child.kill();
        let _ = child.wait();
    }
    // 格 4：自己退出的 JVM——这一格才是「目标已退出」的真形，不能拿「未分配」代替。
    if let Some((pid, mut child)) = spawn_reported(jdk, dir, &[], 1) {
        let _ = child.wait();
        cells.push(cell(jdk, "已退出的 JVM", "gone", pid, budget));
    }
    cells
}

/// 正向臂：对活目标跑一串 `jcmd` 命令。
fn operations(jdk: &Jdk, pid: u32, budget: Duration) -> Vec<Operation> {
    [
        "VM.version",
        "VM.system_properties",
        "VM.flags",
        "Thread.print",
        "GC.heap_info",
        "help",
    ]
    .into_iter()
    .map(|command| {
        let result = run(&jdk.tool("jcmd"), &[&pid.to_string(), command], budget);
        Operation {
            command,
            ok: result.ok && !result.stdout.is_empty(),
            millis: result.millis,
            excerpt: excerpt(&result.output(), 160),
        }
    })
    .collect()
}

/// 负面臂：另起一台明确禁用 attach 的目标，看失败**能否被识别并归因**。
///
/// 这一步必须真起新进程：拿正在用的目标去加旗标是不可能的（旗标只在启动期生效），
/// 而复用同一台又会把两臂的生命周期缠在一起。
fn negative(jdk: &Jdk, classes: Option<&Path>, life: u64, budget: Duration) -> NegativeProbe {
    let Some(classes) = classes else {
        return NegativeProbe::not_attempted("未给 POC13_CLASSES，无法起负面目标");
    };
    let class_dir = classes.to_string_lossy().into_owned();
    let spawned = std::process::Command::new(jdk.tool("java"))
        .arg("-XX:+DisableAttachMechanism")
        .arg("-Xmx96m")
        .arg("-cp")
        .arg(&class_dir)
        .arg(MAIN_CLASS)
        .arg("--life-seconds")
        .arg(life.to_string())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn();
    let Ok(mut child) = spawned else {
        return NegativeProbe {
            attempted: true,
            spawn_ok: false,
            target_pid: None,
            attach_rejected: false,
            target_alive: false,
            flag_present: false,
            raw: format!(
                "起进程失败: {}",
                spawned.err().map(|e| e.to_string()).unwrap_or_default()
            ),
            classification: "SpawnFailed".to_string(),
            notes: Vec::new(),
        };
    };
    // 等目标自报 PID（它先起线程再打一行），最多 15 s。
    let stdout = {
        use std::io::Read;
        let mut buf = String::new();
        if let Some(handle) = child.stdout.as_mut() {
            let mut chunk = [0u8; 4096];
            let deadline = std::time::Instant::now() + Duration::from_secs(15);
            while std::time::Instant::now() < deadline {
                match handle.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        buf.push_str(&String::from_utf8_lossy(&chunk[..n]));
                        if buf.contains("pid=") {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        }
        buf
    };
    let Some(pid) = parse_pid_line(&stdout) else {
        let _ = child.kill();
        let _ = child.wait();
        return NegativeProbe {
            attempted: true,
            spawn_ok: true,
            target_pid: None,
            attach_rejected: false,
            target_alive: false,
            flag_present: false,
            raw: excerpt(&stdout, 200),
            classification: "NoPidLine".to_string(),
            notes: vec!["目标没打出 pid= 行，负面臂未能归因".to_string()],
        };
    };
    let probe_pid = pid;
    let attempt = run(
        &jdk.tool("jcmd"),
        &[&probe_pid.to_string(), "VM.version"],
        budget,
    );
    let raw = attempt.output();
    let rejected =
        !attempt.ok || raw.contains("not responding") || raw.contains("AttachNotSupported");
    let args = ps_args(probe_pid, budget).unwrap_or_default();
    let flag_present = args.contains("-XX:+DisableAttachMechanism");
    let target_alive = alive(probe_pid, budget);
    let classification = if !rejected {
        "NotRejected".to_string()
    } else if target_alive && flag_present {
        // 唯一能定为 DisabledByTarget 的形状：进程还在、旗标确实在、attach 被拒。
        "DisabledByTarget(经 ps 读目标命令行确认)".to_string()
    } else if !target_alive {
        "TargetGone(与 DisabledByTarget 同文本，仅凭 jcmd 输出无法区分)".to_string()
    } else {
        "AttachFailedUnattributed".to_string()
    };
    let mut notes = vec![format!(
        "jcmd 退出={:?} 耗时={}ms；存活={target_alive}；旗标在位={flag_present}",
        attempt.code, attempt.millis
    )];
    if rejected {
        notes.push(
            "失败文本与「目标已退出」同形 ⇒ 归因必须来自 ps，不能来自 jcmd 输出（⇒ D-153）"
                .to_string(),
        );
    } else {
        notes.push("旗标未拦住 attach ⇒ 该 JDK 构建不尊重此旗标，须如实披露".to_string());
    }
    let _ = child.kill();
    let _ = child.wait();
    NegativeProbe {
        attempted: true,
        spawn_ok: true,
        target_pid: Some(probe_pid),
        attach_rejected: rejected,
        target_alive,
        flag_present,
        raw: excerpt(&raw, 240),
        classification,
        notes,
    }
}

/// 跑臂 4。`classes` 缺席时负面臂标未跑，正向臂照跑——两臂互不阻塞。
pub fn run_arm(
    jdk: &Jdk,
    pid: u32,
    classes: Option<&Path>,
    life: u64,
    budget: Duration,
) -> AttachReport {
    let ops = operations(jdk, pid, budget);
    let succeeded = ops.iter().filter(|op| op.ok).count();
    let notes = vec![format!("{}/{} 条 jcmd 命令成功往返", succeeded, ops.len())];
    let neg = negative(jdk, classes, life, budget);
    let grade = if succeeded == 0 {
        "UNAVAILABLE"
    } else if succeeded == ops.len() && neg.attempted && (neg.attach_rejected || !neg.flag_present)
    {
        "SUPPORTED"
    } else if succeeded == ops.len() && !neg.attempted {
        // 正面全通但负面臂没跑：可识别失败这一半没被证明，按部分支持处理。
        "PARTIALLY_SUPPORTED"
    } else {
        "PARTIALLY_SUPPORTED"
    };
    AttachReport {
        operations: ops,
        negative: neg,
        grade,
        notes,
    }
}
