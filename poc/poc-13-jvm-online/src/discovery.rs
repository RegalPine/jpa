//! 臂 1 —— Process Discovery（WP-P7-001 的独立复测）。
//!
//! # 独立在哪
//!
//! 产品侧 `crates/collector-attach/src/discovery.rs` 走的是注入式 runner + 假源单测；
//! 本文件走**真命令**（`ps` 与 `jps`）并且不复用产品侧任何解析代码。两条实现若在同一台
//! 机器上给出同一批 PID，「多路枚举可行」这个结论才不是自证。
//!
//! # 为什么重点不是「数到几台」而是「分歧怎么披露」
//!
//! `JPA-ADR-003 D2` 与计划 §Stage 5 的硬约束是**不一致时降级并披露，不得猜**。真实机器上
//! 两路几乎永不完全一致：`jps` 只看得到**当前用户启动的** JVM，`ps` 看得到所有用户但只给
//! `comm`（拿不到主类）。最微妙的是自污染——**跑这次探测的 `jps` 自己就是一台 JVM**，
//! 本机两代 JDK 实测它**会出现在 `jps -l` 自己的输出里**（描述符为
//! `jdk.jcmd/sun.tools.jps.Jps` / `sun.tools.jps.Jps`），反而**不会**出现在 `ps` 的
//! `comm` 过滤结果里（macOS 上 `jps` 是原生启动器，`comm` 末段不是 `java`）。方向与直觉
//! 相反，而两侧都不排除的话分歧永远不为空 ⇒ 臂 1 恒被误读成「两路不一致」。
//! 故 [`reconcile`] 把这类行单独计数并解释，不并进分歧。

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::jdk::{run, Jdk};

/// 一路枚举的产物。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    pub pid: u32,
    /// `ps` 路给可执行文件路径，`jps` 路给主类或 jar。分歧披露时必须能说出「另一侧看到的是
    /// 什么形状」，只留 PID 就没法解释差异。
    pub descriptor: String,
}

/// 臂 1 的结论。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DiscoveryReport {
    pub ps_rows: usize,
    pub jps_rows: usize,
    /// 两路都认得的 PID。
    pub agreed: Vec<u32>,
    /// 只有 `ps` 认得（含本工具自己的 `jps`/`jcmd` 子进程，另由 `self_tool_rows` 计数）。
    pub ps_only: Vec<Candidate>,
    /// 只有 `jps` 认得。真机上这一路几乎必然是空表：`hsperfdata` 与 `ps` 的快照时刻不可能
    /// 严格同刻，出现「`ps` 看不到而 `jps` 看得到」只能是时间差。
    pub jps_only: Vec<Candidate>,
    /// `ps` 独有行里可归因于本工具自身诊断动作的条数。
    pub self_tool_rows: usize,
    /// `jps` 独有行里属于本工具自身的那部分（实测唯一一条就是 `jps` 列到它自己）。
    pub self_jps_rows: usize,
    /// 既非自身工具、又无法解释的剩余差异——非空即说明枚举不可信，必须披露到报告正文。
    pub unexplained: Vec<Candidate>,
    /// §16.4 七态标签之一。
    pub grade: &'static str,
    pub expected_present: bool,
    pub notes: Vec<String>,
}

/// `comm` 末段是不是 JVM 启动器。刻意只认 `java`/`javaw`：把 `javac`/`javadoc` 也算成 JVM
/// 会让编译期进程混进枚举结果，而它们在 `hsperfdata` 里根本不存在 ⇒ 制造出一条假分歧。
fn is_java_launcher(comm: &str) -> bool {
    let tail = comm.rsplit('/').next().unwrap_or(comm);
    tail == "java" || tail == "javaw"
}

/// 本工具在探测期间自己拉起的进程行。**两路的形状不同，必须都认**（本机实测）：
/// - `ps` 的 `comm` 给可执行文件，macOS 上是 `…/bin/jps` 这种原生启动器；
/// - `jps -l` 给主类全名 `jdk.jcmd/sun.tools.jps.Jps`（JDK 9+ 带模块前缀）或
///   `sun.tools.jps.Jps`（JDK 8）。
///
/// 只按 `comm` 末段匹配的话，`jps` 侧那一行会漏排除——实测它正是唯一那条分歧。
/// 故同时按 `/` 与 `.` 切末段。
fn is_own_tool(candidate: &Candidate) -> bool {
    let tail = candidate
        .descriptor
        .rsplit(['/', '.'])
        .next()
        .unwrap_or_default();
    matches!(
        tail,
        "jps" | "Jps" | "jcmd" | "JCmd" | "jstack" | "jinfo" | "jmap" | "jstat" | "jshell"
    )
}

/// `ps -axo pid=,comm=`：每行「PID 路径」。非数字首段直接丢（表头、`ps` 自己的告警行）。
pub fn parse_ps(text: &str) -> Vec<Candidate> {
    let mut rows = Vec::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let (Some(pid), Some(comm)) = (fields.next(), fields.next()) else {
            continue;
        };
        let Ok(pid) = pid.parse::<u32>() else {
            continue;
        };
        if !is_java_launcher(comm) {
            continue;
        }
        rows.push(Candidate {
            pid,
            descriptor: comm.to_string(),
        });
    }
    rows
}

/// `jps -l`：每行「PID 主类|jar」；无可见 JVM 时输出空文本。
pub fn parse_jps(text: &str) -> Vec<Candidate> {
    let mut rows = Vec::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let Some(pid) = fields.next() else { continue };
        let Ok(pid) = pid.parse::<u32>() else {
            continue;
        };
        let descriptor = fields.next().unwrap_or("");
        rows.push(Candidate {
            pid,
            descriptor: descriptor.to_string(),
        });
    }
    rows
}

/// 把两路结果合成一份带分歧披露的结论（纯函数，`tests/selftest.rs` 直接打它）。
///
/// `ps_ok`/`jps_ok` 与「行数为 0」必须分开传：一路没跑成与一路跑成但没结果是**两种**结论，
/// 压成一个布尔就会把「JDK 精简版没有 jps」读成「本机没有 JVM」。
pub fn reconcile(
    ps: Vec<Candidate>,
    jps: Vec<Candidate>,
    ps_ok: bool,
    jps_ok: bool,
    expected_present: bool,
) -> DiscoveryReport {
    let mut notes = Vec::new();
    let ps_pids: Vec<u32> = ps.iter().map(|row| row.pid).collect();
    let jps_pids: Vec<u32> = jps.iter().map(|row| row.pid).collect();
    let agreed: Vec<u32> = ps_pids
        .iter()
        .copied()
        .filter(|pid| jps_pids.contains(pid))
        .collect();
    let ps_only: Vec<Candidate> = ps
        .iter()
        .filter(|row| !jps_pids.contains(&row.pid))
        .cloned()
        .collect();
    let jps_only: Vec<Candidate> = jps
        .iter()
        .filter(|row| !ps_pids.contains(&row.pid))
        .cloned()
        .collect();
    let (own_tools, unexplained): (Vec<Candidate>, Vec<Candidate>) =
        ps_only.iter().cloned().partition(is_own_tool);
    // 自污染的另一侧：`jps` 把执行枚举的自己列为 `*.Jps`。不排除它就会得出一条永不变的
    // 假分歧，而这正是本机两代 JDK 上 `jps_only` 唯一的那一行。
    let (own_jps, jps_unexplained): (Vec<Candidate>, Vec<Candidate>) =
        jps_only.iter().cloned().partition(is_own_tool);
    if !own_tools.is_empty() {
        let names: Vec<String> = own_tools
            .iter()
            .map(|row| row.descriptor.rsplit('/').next().unwrap_or("?").to_string())
            .collect();
        notes.push(format!(
            "ps 独有 {} 条属本工具自己拉起的诊断子进程（{}），不计入分歧",
            names.len(),
            names.join(",")
        ));
    }
    if !own_jps.is_empty() {
        let names: Vec<String> = own_jps.iter().map(|row| row.descriptor.clone()).collect();
        notes.push(format!(
            "jps 独有 {} 条是 jps 把枚举自身列为 JVM（{}），不计入分歧（⇒ D-164）",
            names.len(),
            names.join(",")
        ));
    }
    let grade = if !ps_ok && !jps_ok {
        notes.push("两路都没跑成 ⇒ 环境不具备，不是「本机无 JVM」".to_string());
        "UNAVAILABLE"
    } else if !jps_ok || !ps_ok {
        notes.push(format!(
            "只有一路可用（ps_ok={ps_ok} jps_ok={jps_ok}）⇒ 无法交叉验证，按降级处理"
        ));
        "PARTIALLY_SUPPORTED"
    } else if ps_pids.is_empty() && jps_pids.is_empty() {
        if expected_present {
            // 两路都成功却都空，而外部事实说「至少有一台」——这就是枚举整体失效。
            notes.push("已拉起一台目标却两路都读不到 ⇒ 枚举失效".to_string());
            "NOT_DETECTED"
        } else {
            "SUPPORTED"
        }
    } else if unexplained.is_empty() && jps_unexplained.is_empty() {
        "SUPPORTED"
    } else {
        notes.push(format!(
            "两路不一致（自身工具之外的差异 ps_only={} jps_only={}）⇒ 不猜，降级并披露",
            unexplained.len(),
            jps_unexplained.len()
        ));
        "PARTIALLY_SUPPORTED"
    };
    DiscoveryReport {
        ps_rows: ps_pids.len(),
        jps_rows: jps_pids.len(),
        agreed,
        self_tool_rows: own_tools.len(),
        self_jps_rows: own_jps.len(),
        ps_only,
        jps_only,
        unexplained,
        grade,
        expected_present,
        notes,
    }
}

/// `ps` 不在 JDK 里，走系统路径常量。
fn ps_path() -> PathBuf {
    Path::new("/bin/ps").to_path_buf()
}

/// 真跑两路并合成。`expect_pid` 是本 PoC 自己拉起的目标 PID——它就是 `expected_present`
/// 的唯一来源，不靠「机器上应该有几台 JVM」的常识。
pub fn collect(jdk: &Jdk, expect_pid: Option<u32>, budget: Duration) -> DiscoveryReport {
    let ps = run(&ps_path(), &["-axo", "pid=,comm="], budget);
    let jps_tool = jdk.tool("jps");
    let jps = run(&jps_tool, &["-l"], budget);
    let mut report = reconcile(
        parse_ps(&ps.stdout),
        parse_jps(&jps.stdout),
        ps.spawn_error.is_none(),
        jps.spawn_error.is_none(),
        expect_pid.is_some(),
    );
    report.notes.push(format!(
        "ps 退出={:?} 耗时={}ms；jps 退出={:?} 耗时={}ms",
        ps.code, ps.millis, jps.code, jps.millis
    ));
    if let Some(pid) = expect_pid {
        if !report.agreed.contains(&pid) {
            report
                .notes
                .push(format!("自拉目标 {pid} 未被两路同时认得 ⇒ 归并存在漏判"));
            if report.grade == "SUPPORTED" {
                report.grade = "PARTIALLY_SUPPORTED";
            }
        }
    }
    // `ps` 的 `comm` 列按平台截断（本机实测长路径会断在半截），因此它给不出足以做身份
    // 分量的路径 ⇒ 与入口文档 D-149 同一结论：身份不能只靠 ps 的 comm。
    report
        .notes
        .push("ps 的 comm 列按平台截断，不足以当身份分量".to_string());
    report
}
