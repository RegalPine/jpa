//! POC-13 四臂的驱动器：起一台真目标 → 跑四臂 → 落 JSON 证据。
//!
//! 用法（由 `poc/poc-13-jvm-online/run-arms.sh` 负责编译与 JDK 定位）：
//!
//! ```text
//! POC13_JDK=/…/Contents/Home \
//! POC13_CLASSES=target/attach-bridge/jdk21/classes \
//! POC13_OUT=poc/reports/data/POC-13-arms-jdk21.json \
//! cargo run --release --manifest-path poc/Cargo.toml -p poc-13-jvm-online
//! ```
//!
//! 目标负载**复用产品侧那一份源**（`crates/collector-attach/java/com/jpa/smoke/LockTarget.java`），
//! 由脚本编译后把类目录传进来。这是刻意的：§17.4 的「固定条件」要求对照臂跑**同一份字节码**，
//! 在 poc 目录下留一份副本的话，两处的 `HOLDERS` 迟早漂移，而漂移后的两份结论看着都自洽。

use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use poc_13_jvm_online::attach;
use poc_13_jvm_online::capability;
use poc_13_jvm_online::discovery;
use poc_13_jvm_online::jdk::Jdk;
use poc_13_jvm_online::thread_dump;
use poc_13_jvm_online::{EXIT_FAIL, EXIT_PASS, EXIT_SKIPPED};

const MAIN_CLASS: &str = "com.jpa.smoke.LockTarget";

/// 从目标自报行里取一个整数字段（`holders=2` ⇒ 2）。取不到回 None，由调用方决定是
/// 报错还是降级——在这里默认成 0 会把「没读到」伪装成「目标没持锁」。
fn field_u32(text: &str, key: &str) -> Option<u32> {
    let needle = format!("{key}=");
    for line in text.lines() {
        let Some(at) = line.find(&needle) else {
            continue;
        };
        let tail = &line[at + needle.len()..];
        let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(value) = digits.parse::<u32>() {
            return Some(value);
        }
    }
    None
}

/// 起目标并等它自报 PID。子进程 stdout 是阻塞读，故整体有一个硬上限，
/// 读不到 `pid=` 就收尸返回 None（不留僵尸，R-71 的 PoC 侧对应物）。
fn spawn_target(
    jdk: &Jdk,
    classes: &str,
    life: u64,
) -> Result<(u32, u32, std::process::Child), String> {
    let mut child = Command::new(jdk.tool("java"))
        .arg("-Xmx128m")
        .arg("-cp")
        .arg(classes)
        .arg(MAIN_CLASS)
        .arg("--life-seconds")
        .arg(life.to_string())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("起目标失败: {error}"))?;
    let mut buf = String::new();
    let deadline = Instant::now() + Duration::from_secs(40);
    if let Some(handle) = child.stdout.as_mut() {
        let mut chunk = [0u8; 4096];
        while Instant::now() < deadline && !buf.contains("pid=") {
            match handle.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => buf.push_str(&String::from_utf8_lossy(&chunk[..n])),
                Err(_) => break,
            }
        }
    }
    let Some(pid) = buf.lines().find_map(attach::parse_pid_line) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(format!("目标 40 s 内没自报 PID；已读到: {:?}", buf.trim()));
    };
    let holders = field_u32(&buf, "holders").unwrap_or(0);
    println!("目标已起 pid={pid} holders={holders}");
    Ok((pid, holders, child))
}

/// 环境快照。`tools` 逐件实探而非按 JDK 版本推断：精简版 JDK 完全可以有 `java` 而无 `jstack`。
fn environment(jdk: &Jdk, budget: Duration) -> serde_json::Value {
    let tools: Vec<(String, bool)> = ["jcmd", "jstack", "jps", "jinfo", "jmap", "jstat"]
        .into_iter()
        .map(|name| (name.to_string(), jdk.has_tool(name)))
        .collect();
    let peers = Jdk::installed(budget);
    serde_json::json!({
        "jdk_home": jdk.home.to_string_lossy(),
        "jdk_major": jdk.major,
        "version_line": jdk.version_line,
        "tools": tools,
        "installed_jdks": peers.iter().map(|peer| peer.major).collect::<Vec<u32>>(),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "rust_target": std::env::consts::FAMILY,
    })
}

fn main() {
    let budget = Duration::from_secs(
        std::env::var("POC13_BUDGET_SECS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(30),
    );
    let jdk = match Jdk::from_env() {
        Ok(jdk) => jdk,
        Err(reason) => {
            eprintln!("SKIPPED: {reason}");
            std::process::exit(EXIT_SKIPPED);
        }
    };
    for tool in ["jcmd", "jstack", "jps"] {
        if !jdk.has_tool(tool) {
            eprintln!(
                "SKIPPED: {} 缺 {tool}（环境事实，不是「不支持」）",
                jdk.home.display()
            );
            std::process::exit(EXIT_SKIPPED);
        }
    }
    let classes = std::env::var("POC13_CLASSES")
        .ok()
        .filter(|value| !value.is_empty());
    // 一次性转成 PathBuf 存住：`run_arm` 要的是 `Option<&Path>`，就地 `.map(PathBuf::from)`
    // 造出的是临时值，编译期就活不过那条语句。
    let class_dir = classes.as_deref().map(PathBuf::from);
    let rounds: usize = std::env::var("POC13_ROUNDS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(3);
    let life: u64 = std::env::var("POC13_TARGET_LIFE")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(180);

    // 目标起不来时，臂 1 仍能单独跑一次「机器上现在有几台 JVM」——那是有意义的信息，
    // 但拿不到 target_holds_lock，臂 5 必须落 undetermined 而不是「断言成立」。
    let spawned = classes
        .as_deref()
        .map(|dir| spawn_target(&jdk, dir, life))
        .transpose();
    let (pid, holders, mut target) = match spawned {
        Ok(Some((pid, holders, child))) => (Some(pid), holders, Some(child)),
        Ok(None) => (None, 0, None),
        Err(error) => {
            eprintln!("SKIPPED: {error}");
            std::process::exit(EXIT_SKIPPED);
        }
    };

    let mut findings: Vec<String> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let discovery = discovery::collect(&jdk, pid, budget);
    let (attach, dumps) = match pid {
        Some(pid) => {
            let dumps = thread_dump::matrix(&jdk, pid, holders > 0, rounds, budget);
            let attach = attach::run_arm(&jdk, pid, class_dir.as_deref(), life, budget);
            (attach, dumps)
        }
        None => {
            notes.push("无目标进程 ⇒ 臂 4/5/8 只跑了枚举侧".to_string());
            (
                attach::AttachReport {
                    operations: Vec::new(),
                    negative: attach::NegativeProbe {
                        attempted: false,
                        spawn_ok: false,
                        target_pid: None,
                        attach_rejected: false,
                        target_alive: false,
                        flag_present: false,
                        raw: String::new(),
                        classification: "未跑：无目标进程".to_string(),
                        notes: Vec::new(),
                    },
                    grade: "UNAVAILABLE",
                    notes: Vec::new(),
                },
                thread_dump::DumpMatrix {
                    probes: Vec::new(),
                    spec_claim_holds: false,
                    determinant: "undetermined".to_string(),
                    grade: "UNAVAILABLE",
                    mean_millis: 0,
                    max_millis: 0,
                    notes: Vec::new(),
                },
            )
        }
    };
    let capabilities = match pid {
        Some(pid) => capability::probe(&jdk, pid, &discovery, &attach, &dumps, budget),
        None => Vec::new(),
    };

    // 四格归因矩阵：真值由本脚本控制变量得到，所以下面每一行都是「文本读对了没」的直接对照。
    // 它不进 `findings`——读错是 HotSpot 的事实，不是本件要报的缺陷。
    let matrix = attach::denial_matrix(&jdk, class_dir.as_deref(), life, budget);
    if matrix.is_empty() {
        notes.push("归因矩阵未拿到任何格（jcmd 本身跑不起来）".to_string());
    } else {
        let agreed = matrix.iter().filter(|cell| cell.agrees).count();
        notes.push(format!(
            "归因矩阵：{agreed}/{} 格能被文本读对（错的格就是「不能只靠文本归因」的证据）",
            matrix.len()
        ));
    }

    // 目标自报持锁而四种组合一律拿不到段头 ⇒ 这是矛盾，不是「不支持」：要么工具不对，
    // 要么计数不对。留 rc=1 逼人来读，而不是让报告把它念成一条负面结论。
    if holders > 0 && dumps.probes.iter().all(|probe| probe.header_rows == 0) {
        findings.push(format!(
            "矛盾：目标自报 holders={holders}，但四种组合的段头计数全为 0"
        ));
    }
    if let Some(pid) = pid {
        if attach.negative.attach_rejected && !attach.negative.flag_present {
            findings.push(format!(
                "负面臂被拒但 ps 没读到旗标（pid={}）⇒ 归因不成立，需人工判读",
                attach.negative.target_pid.unwrap_or(pid)
            ));
        }
    }

    let report = serde_json::json!({
        "poc": "POC-13",
        "arms": ["Process Discovery", "Attach", "Thread Dump", "JVM Capability Detection"],
        "spec": "JPA-09-004 §16.2 / §16.4 / §16.5",
        "stage": "P7 Stage 5",
        "environment": environment(&jdk, budget),
        "target": { "pid": pid, "holders": holders, "rounds": rounds, "life_seconds": life },
        "discovery": discovery,
        "attach": attach,
        "denial_matrix": matrix,
        "thread_dump": dumps,
        "capabilities": capabilities,
        "findings": findings,
        "notes": notes,
        "independence": "本件由 poc-13-jvm-online 产出，不依赖 crates/collector-attach 的任何代码",
    });
    let text = serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".to_string());
    if let Ok(out) = std::env::var("POC13_OUT") {
        if let Err(error) = std::fs::write(&out, format!("{text}\n")) {
            eprintln!("写 {out} 失败: {error}");
            std::process::exit(EXIT_FAIL);
        }
        println!("证据已落 {out}");
    } else {
        println!("{text}");
    }

    if let Some(mut child) = target.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    let measured =
        !dumps.probes.is_empty() && !capabilities.is_empty() && !attach.operations.is_empty();
    if !findings.is_empty() {
        for finding in &findings {
            eprintln!("FINDING: {finding}");
        }
        std::process::exit(EXIT_FAIL);
    }
    if measured && attach.grade != "UNAVAILABLE" && dumps.grade != "UNAVAILABLE" {
        std::process::exit(EXIT_PASS);
    }
    eprintln!(
        "SKIPPED: 四臂未全部实测（attach={} thread_dump={} capabilities={}）",
        attach.grade,
        dumps.grade,
        capabilities.len()
    );
    std::process::exit(EXIT_SKIPPED);
}
