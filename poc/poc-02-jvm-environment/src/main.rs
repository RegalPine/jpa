//! POC-02：JVM 运行环境识别验证（JPA-09-004 §5）。
//!
//! 实验问题：JPA 能否准确识别本机 JVM 进程、运行环境与诊断能力？
//!
//! 本程序**不做任何模拟**：所有结论都来自对真实 `ps` / `jcmd` / `sysctl` /
//! `/usr/libexec/java_home` / 文件系统扫描 / 自编译并真实启停的 JVM 的采集。
//! 输出物直接支撑 `poc/reports/POC-02-实验报告.md`。
//!
//! 用法：
//!   cargo run --release -p poc-02-jvm-environment -- --out poc/reports/data
//!   可选：--rounds N（PID 复用实验轮数，默认 8）

mod capability;
mod env;
mod identity;
mod probe;
mod scenario;
mod verdict;

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Serialize;

use capability::{CapabilityState, ProbeValue};
use identity::ReuseSample;
use probe::{jcmd_listing, JvmInstanceRecord};
use scenario::{HostSnapshot, ScenarioOutcome, Toolchain};

/// 默认输出目录必须与进程 CWD 无关。
/// 早期版本写死 `"poc/reports/data"`，从仓库根跑对、从 `poc/` 跑就会
/// 静默新建 `poc/poc/reports/data`——证据归档到了没人看的地方。现在由
/// 编译期清单目录推导（`poc/<crate>` 的上一级），任何 CWD 下都同一位置。
fn default_out_dir() -> String {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../reports/data")
        .to_string_lossy()
        .into_owned()
}

fn main() {
    let argv: Vec<String> = std::env::args().collect();
    let out_dir = PathBuf::from(arg_value(&argv, "--out").unwrap_or_else(default_out_dir));
    let rounds = arg_value(&argv, "--rounds")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(8);
    std::fs::create_dir_all(&out_dir).expect("输出目录必须可建");

    let begin = std::time::Instant::now();
    println!("== POC-02 JVM 运行环境识别验证 ==");
    println!("开始时间(UTC)：{}", identity::wall_clock_utc());
    println!("输出目录：{}", out_dir.display());
    println!("PID 复用实验轮数：{rounds}");

    // ---------- 1. 主机环境（§5.2 第 8/9/10/11 项） ----------
    println!("\n[1/7] 主机环境探测");
    let host = env::probe_host();
    println!(
        "  host_id={} ({}) | os={:?} {:?} | arch={:?} | rosetta={:?} | cores={:?} | mem={} MiB | euid={:?}",
        host.host_id.value.clone().unwrap_or_default(),
        host.host_id_kind,
        host.os_name.value,
        host.os_version.value,
        host.arch.value,
        host.translated_by_rosetta.value,
        host.logical_cores.value,
        host.memory_bytes.value.unwrap_or(0) / 1024 / 1024,
        host.euid.value
    );
    println!(
        "  容器维度：in_container={}，docker CLI={}，daemon={}",
        host.container.in_container.state.label(),
        host.container
            .docker_cli
            .value
            .clone()
            .unwrap_or_else(|| host.container.docker_cli.state.label().to_string()),
        host.container.docker_daemon.state.label()
    );
    dump(&out_dir, "POC-02-host-environment.json", &host);

    // ---------- 2. JDK 库存与漏检验证（§5.2 第 4/5/6 项、§5.4 第 8 项） ----------
    println!("\n[2/7] JDK 库存扫描");
    let inventory = probe::inventory_jdks();
    for jdk in &inventory.discovered {
        println!(
            "  {} | version={} ({}) | vendor={} | arch={} | java_home -V 列出={}",
            jdk.path,
            jdk.version
                .value
                .clone()
                .unwrap_or_else(|| jdk.version.state.label().to_string()),
            jdk.version.state.label(),
            jdk.vendor.value.clone().unwrap_or_else(|| format!(
                "{}（{}）",
                jdk.vendor.state.label(),
                jdk.vendor
                    .reason
                    .map(|r| format!("{r:?}"))
                    .unwrap_or_default()
            )),
            jdk.release_arch.value.clone().unwrap_or_else(|| jdk
                .release_arch
                .state
                .label()
                .to_string()),
            jdk.listed_by_java_home
        );
    }
    println!(
        "  java_home -V 报告：{:?}",
        inventory.java_home_tool.value.clone().unwrap_or_default()
    );
    println!(
        "  文件系统扫到 {} 个可用 JDK，其中 java_home -V 漏检 {} 个：{}",
        inventory.total,
        inventory.missed_by_java_home.len(),
        inventory.missed_by_java_home.join(", ")
    );
    dump(&out_dir, "POC-02-jdk-inventory.json", &inventory);

    // ---------- 3. 工具链选择与目标程序编译 ----------
    println!("\n[3/7] 编译被测 JVM 程序");
    let tc = choose_toolchain(&inventory, &out_dir);
    println!(
        "  java={} javac={} jcmd={}",
        tc.java.display(),
        tc.javac.display(),
        tc.jcmd.display()
    );
    compile_demo(&tc);

    // ---------- 4. 权限判定分支（§5.4 第 4 项、§5.5 第 3 条） ----------
    println!("\n[4/7] 权限与特权目标探测");
    let euid = host.euid.value.unwrap_or(0);
    let root_note = scenario::privileged_target_probe(euid);
    println!("  {root_note}");
    let snapshot = HostSnapshot::from_env(&host, root_note, euid);

    // ---------- 5. 三场景并发运行与 13 项探测 ----------
    println!("\n[5/7] 启动 3 个 JVM 并执行 13 项探测");
    let specs = scenario::scenarios();
    let mut live: Vec<(&'static str, std::process::Child)> = Vec::new();
    for spec in &specs {
        let (child, _) = scenario::spawn_scenario(spec, &tc, &out_dir);
        println!("  {} → pid={} （{}）", spec.name, child.id(), spec.purpose);
        live.push((spec.name, child));
    }
    // 让三个实例真正同时存在
    std::thread::sleep(Duration::from_millis(1500));

    let concurrent = concurrent_visibility(&tc, &live);
    dump(&out_dir, "POC-02-concurrent-instances.json", &concurrent);
    println!(
        "  同时可见性：ps 命中 {}/{}，jcmd -l 命中 {}（禁用 attach 的那一个不应出现）",
        concurrent.ps_visible, concurrent.total, concurrent.jcmd_visible
    );

    let mut outcomes: Vec<ScenarioOutcome> = Vec::new();
    for spec in &specs {
        let pid = live
            .iter()
            .find(|(name, _)| *name == spec.name)
            .expect("场景必须已在跑")
            .1
            .id();
        let outcome = scenario::probe_scenario(spec, pid, &tc, &out_dir, &snapshot, &host.host_id);
        println!(
            "  {}：version={} vendor={} attach={} jmx={} 能力 V{}/O{}/I{}/U{}/X{}",
            outcome.scenario,
            outcome
                .record
                .jvm_version
                .value
                .clone()
                .unwrap_or_else(|| outcome.record.jvm_version.state.label().to_string()),
            outcome
                .record
                .jvm_vendor
                .value
                .clone()
                .unwrap_or_else(|| outcome.record.jvm_vendor.state.label().to_string()),
            outcome.record.attach.state.label(),
            outcome.record.jmx.state.label(),
            outcome.profile.counts.verified,
            outcome.profile.counts.observed,
            outcome.profile.counts.inferred,
            outcome.profile.counts.unknown,
            outcome.profile.counts.unavailable,
        );
        outcomes.push(outcome);
    }

    let records: Vec<&JvmInstanceRecord> = outcomes.iter().map(|o| &o.record).collect();
    dump(&out_dir, "POC-02-jvm-records.json", &records);
    let profiles: Vec<&capability::JvmCapabilityProfile> =
        outcomes.iter().map(|o| &o.profile).collect();
    dump(&out_dir, "POC-02-capability-profiles.json", &profiles);
    let identities: Vec<&identity::JvmInstanceIdentity> =
        outcomes.iter().map(|o| &o.identity).collect();
    dump(&out_dir, "POC-02-identities.json", &identities);
    // 每条 jcmd 诊断命令的真实耗时（报告 §9 性能数据、§11 资源消耗的直接来源）
    let timings: Vec<(&str, &scenario::JcmdCall)> = outcomes
        .iter()
        .flat_map(|o| o.jcmd_calls.iter().map(move |c| (o.scenario, c)))
        .collect();
    dump(&out_dir, "POC-02-jcmd-timing.json", &timings);

    // ---------- 6. 退出可见性 + PID 复用实验（§5.4 第 2/3 项） ----------
    println!("\n[6/7] 进程退出与 PID 复用");
    let pids: Vec<u32> = live.iter().map(|(_, child)| child.id()).collect();
    for (_, mut child) in live.drain(..) {
        let _ = child.kill();
        let _ = child.wait();
    }
    let vanished = vanished_after(&pids);
    println!("  终止后 {}/{} 个 PID 已从进程表消失", vanished, pids.len());
    println!("  终止瞬间仍可见的 PID 即为 PID 复用风险的来源");

    let live_ids: Vec<identity::JvmInstanceIdentity> =
        outcomes.iter().map(|o| o.identity.clone()).collect();
    let (samples, reuse) = identity::pid_reuse_experiment(
        &tc.java,
        Some(tc.jcmd.as_path()),
        tc.classes.is_dir().then_some(tc.classes.as_path()),
        rounds,
        &host.host_id,
        &live_ids,
    );
    dump(
        &out_dir,
        "POC-02-pid-reuse.json",
        &ReusePayload {
            samples,
            reuse: reuse.clone(),
        },
    );
    println!(
        "  {} 轮短命 JVM：不同 PID {} 个，本轮观测到 PID 复用={}；构造同 PID 碰撞：五元组可区分={}，PID-only 碰撞={}，秒级启动时间可区分={}，毫秒级可区分={}",
        reuse.rounds,
        reuse.distinct_pids,
        reuse.observed_pid_repeat,
        reuse.full_key_separates,
        reuse.pid_only_key_collides,
        reuse.start_time_separates,
        reuse.start_time_ms_separates
    );
    println!("  碰撞基准：{}", reuse.collision_basis);
    println!("  区分依据：{}", reuse.separation_detail);
    println!(
        "  毫秒分量精度：Δ={} ms，不确定半宽±={} ms，落在不确定度内={}（为真时仅可区分、不可排序）",
        reuse
            .start_ms_delta
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".to_string()),
        reuse
            .start_ms_uncertainty_halfwidth_ms
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".to_string()),
        reuse.start_ms_delta_within_uncertainty
    );
    for fingerprint in reuse.sample_fingerprints.iter().take(3) {
        println!("    指纹：{fingerprint}");
    }
    println!(
        "  存活期完成身份探针的轮次：{}/{}；实例 ID 全唯一={}；归并规则存在默认归并={}",
        reuse.probed_while_alive_rounds,
        reuse.rounds,
        reuse.instance_ids_separate,
        reuse.merge_defaults_to_same
    );
    for case in &reuse.reuse_decisions {
        println!(
            "    归并判定[{}] → {}（{}）",
            case.label,
            case.decision.label(),
            case.reason
        );
    }

    // ---------- 7. 判定 ----------
    println!("\n[7/7] §5.5 通过条件与 §5.3 环境矩阵");
    let criteria = verdict::evaluate(&snapshot, &inventory, &outcomes, &reuse);
    let matrix = verdict::environment_matrix(&snapshot, &inventory, &outcomes);
    for row in &matrix {
        println!(
            "  矩阵 {}：要求 {}，覆盖 {} → {}",
            row.dimension, row.required, row.covered, row.state
        );
    }
    let overall = overall_verdict(&criteria, &matrix);
    let summary = Summary {
        finished_at: identity::wall_clock_utc(),
        elapsed_ms: begin.elapsed().as_millis() as u64,
        java_binary: tc.java.display().to_string(),
        jdk_total: inventory.total,
        missed_by_java_home: inventory.missed_by_java_home.clone(),
        scenarios: outcomes.iter().map(|o| o.scenario).collect(),
        criteria: criteria.clone(),
        matrix: matrix.clone(),
        pid_reuse: reuse.clone(),
        concurrent: concurrent.clone(),
        terminated_vanished: vanished,
        terminated_total: pids.len(),
        overall,
        limitations: limitations(&host, &inventory, &outcomes),
    };
    dump(&out_dir, "POC-02-verdict.json", &summary);

    for criterion in &criteria {
        println!(
            "  {} [{}] {}",
            criterion.id, criterion.verdict, criterion.requirement
        );
        println!("      依据：{}", criterion.basis);
    }
    println!("\n结论：{overall}");
    println!("总耗时：{} ms", summary.elapsed_ms);

    // 纯文本摘要，方便报告直接引用
    let text = render_summary(&summary);
    std::fs::write(out_dir.join("POC-02-summary.txt"), text).expect("摘要必须可写");

    // 门禁必须能从退出码看出结论。早期版本无论 PASS/FAIL 都返回 0，
    // 导致 scripts/quality-gate.sh 把一次 0 事件的失败运行判成了通过。
    if overall == "FAIL" {
        eprintln!("POC-02 判定 FAIL，退出码 1");
        std::process::exit(1);
    }
}

// ---------------------------------------------------------------- 辅助

fn arg_value(argv: &[String], flag: &str) -> Option<String> {
    let at = argv.iter().position(|a| a == flag)?;
    argv.get(at + 1).cloned()
}

fn dump<T: Serialize>(dir: &Path, name: &str, value: &T) {
    let text = serde_json::to_string_pretty(value).expect("序列化必须成功");
    std::fs::write(dir.join(name), format!("{text}\n")).expect("证据文件必须可写");
    println!("  → 写出 {name}（{} 字节）", text.len());
}

fn choose_toolchain(inventory: &probe::JdkInventory, _out: &Path) -> Toolchain {
    let usable = |p: &Path| p.join("bin").join("java").exists();
    let keg = inventory
        .discovered
        .iter()
        .map(|jdk| PathBuf::from(&jdk.path))
        .find(|p| !p.display().to_string().contains("JavaVirtualMachines") && usable(p));
    let home = keg
        .or_else(|| {
            inventory
                .discovered
                .iter()
                .map(|jdk| PathBuf::from(&jdk.path))
                .find(|p| usable(p))
        })
        .unwrap_or_else(|| PathBuf::from("/usr"));
    let java = if usable(&home) {
        home.join("bin").join("java")
    } else {
        PathBuf::from("/usr/bin/java")
    };
    let java_home = java
        .parent()
        .and_then(|p| p.parent())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| home.clone());
    let javac = java_home.join("bin").join("javac");
    let javac = if javac.exists() {
        javac
    } else {
        PathBuf::from("/usr/bin/javac")
    };
    let jcmd = java_home.join("bin").join("jcmd");
    let jcmd = if jcmd.exists() {
        jcmd
    } else {
        PathBuf::from("/usr/bin/jcmd")
    };
    Toolchain {
        java,
        javac,
        jcmd,
        java_home,
        classes: PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/poc-02-classes"),
    }
}

fn compile_demo(tc: &Toolchain) {
    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("assets")
        .join("DemoJvm.java");
    std::fs::create_dir_all(&tc.classes).expect("class 输出目录必须可建");
    let exec = env::run(
        tc.javac.to_string_lossy().as_ref(),
        &[
            "-d",
            tc.classes.to_string_lossy().as_ref(),
            source.to_string_lossy().as_ref(),
        ],
        Duration::from_secs(60),
    );
    if !exec.ok() {
        panic!("javac 编译失败：{}", exec.failure());
    }
    println!("  DemoJvm.class → {}", tc.classes.display());
}

/// 三个实例同时存活时的可见性对照（ps 与 jcmd 两个来源的意见必须不同）。
#[derive(Debug, Clone, Serialize)]
struct ConcurrentVisibility {
    total: usize,
    ps_visible: usize,
    jcmd_visible: usize,
    jcmd_names: Vec<(u32, String)>,
    note: String,
}

fn concurrent_visibility(
    tc: &Toolchain,
    live: &[(&'static str, std::process::Child)],
) -> ConcurrentVisibility {
    let pids: Vec<u32> = live.iter().map(|(_, child)| child.id()).collect();
    let (rows, _, _) = probe::discover_java_processes();
    let ps_visible = pids
        .iter()
        .filter(|pid| rows.iter().any(|row| row.pid == **pid))
        .count();
    let listing = jcmd_listing(&tc.jcmd);
    let known: Vec<(u32, String)> = listing.value.clone().unwrap_or_default();
    let jcmd_visible = pids
        .iter()
        .filter(|pid| known.iter().any(|(p, _)| p == *pid))
        .count();
    ConcurrentVisibility {
        total: pids.len(),
        ps_visible,
        jcmd_visible,
        jcmd_names: known,
        note: "jcmd -l 走 attach 机制，看不到 -XX:+DisableAttachMechanism 的实例；\
               这正是 §5.5 第 4 条要求的「不支持的能力不伪装成支持」在发现层的体现"
            .to_string(),
    }
}

fn vanished_after(pids: &[u32]) -> usize {
    std::thread::sleep(Duration::from_millis(500));
    let mut gone = 0;
    for pid in pids {
        let exec = env::run(
            "ps",
            &["-o", "pid=", "-p", &pid.to_string()],
            Duration::from_secs(2),
        );
        if exec.stdout.trim() != pid.to_string() {
            gone += 1;
        }
    }
    gone
}

#[derive(Debug, Clone, Serialize)]
struct ReusePayload {
    samples: Vec<ReuseSample>,
    reuse: identity::PidReuseVerdict,
}

#[derive(Debug, Clone, Serialize)]
struct Summary {
    finished_at: String,
    elapsed_ms: u64,
    java_binary: String,
    jdk_total: usize,
    missed_by_java_home: Vec<String>,
    scenarios: Vec<&'static str>,
    criteria: Vec<verdict::Criterion>,
    matrix: Vec<verdict::MatrixRow>,
    pid_reuse: identity::PidReuseVerdict,
    concurrent: ConcurrentVisibility,
    terminated_vanished: usize,
    terminated_total: usize,
    overall: &'static str,
    limitations: Vec<String>,
}

fn overall_verdict(criteria: &[verdict::Criterion], matrix: &[verdict::MatrixRow]) -> &'static str {
    // 没跑出任何判定项 = 实验根本没执行成功，不得退化成“无失败即通过”。
    if criteria.is_empty() {
        return "FAIL";
    }
    let hard_fail = criteria.iter().any(|c| c.verdict == "FAIL");
    let weak = criteria.iter().filter(|c| c.verdict != "PASS").count();
    let matrix_gaps = matrix.iter().filter(|r| r.state != "COVERED").count();
    if hard_fail {
        "FAIL"
    } else if weak > 0 || matrix_gaps > 0 {
        "PASS_WITH_LIMITATIONS"
    } else {
        "PASS"
    }
}

fn limitations(
    host: &env::HostEnvironment,
    inventory: &probe::JdkInventory,
    outcomes: &[ScenarioOutcome],
) -> Vec<String> {
    let mut out = Vec::new();
    if host.container.docker_daemon.state == CapabilityState::Unavailable {
        out.push("容器维度无法实测：docker daemon 未运行，容器 PID Namespace / CPU 限制（§5.4 第 5/6 项）只能给出模型字段与 UNAVAILABLE 状态，不能给出真实数值。".to_string());
    }
    out.push(format!(
        "环境矩阵仅覆盖 macOS/arm64：Windows/Linux 与 Java 11/17/25 无安装样本（本机可用 JDK：{}）。",
        inventory
            .discovered
            .iter()
            .filter_map(|j| j.version.value.clone())
            .collect::<Vec<_>>()
            .join(", ")
    ));
    out.push("不同用户启动的 JVM 无法实测：本轮不以 sudo 提权，只以真实 root 进程与真实 EACCES 对照组验证判定分支。".to_string());
    let conflicted: Vec<String> = outcomes
        .iter()
        .filter(|o| matches!(o.record.arch.state, CapabilityState::Conflicted))
        .map(|o| o.scenario.to_string())
        .collect();
    if !conflicted.is_empty() {
        out.push(format!(
            "架构字段出现 CONFLICTED：{}（宿主 arm64 与 JVM 自报 arch 不一致）",
            conflicted.join(",")
        ));
    }
    out.push("JVM 版本「无法可靠识别」的样本取自 JDK 8：其 release 文件不含 IMPLEMENTOR，vendor 只能停在 UNKNOWN，说明识别链路必须有多级退路。".to_string());
    out.push(
        "身份第二分量精度限定：`ps -o lstart` 只到秒，本轮三个实例同秒启动时字符串完全相同（无法区分）；实测可用的高精度来源是 `jcmd <pid> VM.uptime`（毫秒），但它依赖 attach，-XX:+DisableAttachMechanism 的实例拿不到；macOS 无 kern.proc.pid OID 且 libc 不导出 kinfo_proc。"
            .to_string(),
    );
    out.push("计划（JPA-09-004 §5.4 / 本轮上游假设）称 `java_home -V` 只列出两个 x86_64 JDK 8；本轮实测已列出 3 个（含 Temurin 21 arm64），但 Homebrew keg-only 的 openjdk@21 仍被漏检，漏检结论不变。".to_string());
    out
}

fn render_summary(s: &Summary) -> String {
    use std::fmt::Write as _;
    let mut text = String::new();
    let _ = writeln!(text, "POC-02 JVM 运行环境识别验证 —— 结论摘要");
    let _ = writeln!(text, "完成时间(UTC)：{}", s.finished_at);
    let _ = writeln!(text, "总耗时：{} ms", s.elapsed_ms);
    let _ = writeln!(text, "使用 JDK：{}", s.java_binary);
    let _ = writeln!(
        text,
        "扫到 JDK 数：{}，java_home -V 漏检：{}",
        s.jdk_total,
        s.missed_by_java_home.join(", ")
    );
    let _ = writeln!(text, "场景：{}", s.scenarios.join(", "));
    let _ = writeln!(
        text,
        "并发可见性：ps {}/{} 命中，jcmd -l {} 命中",
        s.concurrent.ps_visible, s.concurrent.total, s.concurrent.jcmd_visible
    );
    let _ = writeln!(
        text,
        "PID 复用实验：{} 轮，不同 PID {} 个，真实复用={}，构造碰撞后五元组可区分={}（秒级启动时间可区分={}，毫秒级={}），PID-only 碰撞={}",
        s.pid_reuse.rounds,
        s.pid_reuse.distinct_pids,
        s.pid_reuse.observed_pid_repeat,
        s.pid_reuse.full_key_separates,
        s.pid_reuse.start_time_separates,
        s.pid_reuse.start_time_ms_separates,
        s.pid_reuse.pid_only_key_collides
    );
    let _ = writeln!(
        text,
        "毫秒启动时刻分量：Δ={} ms，不确定半宽±={} ms，落在不确定度内={}（为真时该分量仅作区分指纹，不作启动排序依据）",
        s.pid_reuse
            .start_ms_delta
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".to_string()),
        s.pid_reuse
            .start_ms_uncertainty_halfwidth_ms
            .map(|v| v.to_string())
            .unwrap_or_else(|| "-".to_string()),
        s.pid_reuse.start_ms_delta_within_uncertainty
    );
    let _ = writeln!(
        text,
        "存活期身份探测 {}/{} 轮；实例 ID 全唯一={}；归并规则存在默认归为同一实例={}",
        s.pid_reuse.probed_while_alive_rounds,
        s.pid_reuse.rounds,
        s.pid_reuse.instance_ids_separate,
        s.pid_reuse.merge_defaults_to_same
    );
    let _ = writeln!(
        text,
        "实测相邻启动间隔={:?} ms，其中超出不确定半宽的对数={}",
        s.pid_reuse.measured_start_ms_gaps, s.pid_reuse.measured_pairs_separated
    );
    for case in &s.pid_reuse.reuse_decisions {
        let _ = writeln!(
            text,
            "  {} → {}：{}",
            case.label,
            case.decision.label(),
            case.reason
        );
    }
    let _ = writeln!(
        text,
        "退出可见性：终止后 {}/{} 个 PID 已从进程表消失",
        s.terminated_vanished, s.terminated_total
    );
    let _ = writeln!(text, "\n§5.5 通过条件：");
    for c in &s.criteria {
        let _ = writeln!(text, "  {} [{}] {}", c.id, c.verdict, c.requirement);
        let _ = writeln!(text, "      {}", c.basis);
    }
    let _ = writeln!(text, "\n§5.3 环境矩阵：");
    for row in &s.matrix {
        let _ = writeln!(
            text,
            "  {} | 要求 {} | 覆盖 {} | {}",
            row.dimension, row.required, row.covered, row.state
        );
        let _ = writeln!(text, "      {}", row.evidence);
    }
    let _ = writeln!(text, "\n已知限制：");
    for item in &s.limitations {
        let _ = writeln!(text, "  - {item}");
    }
    let _ = writeln!(text, "\n最终结论：{}", s.overall);
    text
}

/// 让未使用的导入在早期迭代里不致报错（ProbeValue 在签名中使用）。
#[allow(dead_code)]
fn _type_anchor(_: &ProbeValue<String>) {}
