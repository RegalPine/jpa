//! 臂 8 —— JVM Capability Detection（WP-P7-002 的独立复测）。
//!
//! # 这一臂与前三臂的分工
//!
//! 臂 1/4/5 各测一种**能力本身**；臂 8 测的是「**站在目标外面，能不能判断这台 JVM 支持
//! 什么**」。后者的证据源只有两个：`jcmd help` 的命令清单，和真去试一次看它回什么。
//!
//! 本机最重要的一个例子（入口文档 **D-152**）：JDK 8u202 的 `jcmd help` **含**
//! `JFR.start/stop/dump/check`，而 `JFR.check` 回 `Java Flight Recorder not enabled.
//! Use VM.unlock_commercial_features to enable.` —— 只看命令清单会把 JFR 判成「支持」，
//! 只按「8u 无 JFR」的先验写 `UNSUPPORTED` 又与清单事实冲突。正确落点是
//! UNAVAILABLE（能力存在但被目标侧门控关掉），而**这一步必须真跑 `JFR.check` 才知道**。
//!
//! # 为什么另外四条只给指针不给标签
//!
//! JMX / Heap Dump / CPU Profiler 的权威结论已在 `poc/reports/POC-13-实验报告.md §8.2`
//! 与后续 Stage 的交付里。本 crate 若再各自打一个标签，就出现同一事实两处维护（PD-31 族）；
//! 一旦两处漂移，报告读者无从判断哪个是准的。故这些行的 `label` 恒为 `NOT_DETECTED`
//! （本臂确实没测），权威指向写在 `evidence` 里。

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::attach::AttachReport;
use crate::discovery::DiscoveryReport;
use crate::jdk::{run, Jdk};
use crate::thread_dump::DumpMatrix;

/// `JPA-09-004 §16.2` 的八项实验内容（逐字）。
///
/// 这个数组**由测试与规范原文对账**（`tests/selftest.rs::the_arm_list_matches_the_spec`），
/// 抄错一个字就判红——否则「我们验的八项」与「规范要求的八项」可以悄悄分家。
pub const ARMS_16_2: [&str; 8] = [
    "Process Discovery",
    "JMX",
    "JFR Recording",
    "Attach",
    "Thread Dump",
    "Heap Dump",
    "CPU Profiler",
    "JVM Capability Detection",
];

/// `JPA-09-004 §16.4` 的七态标签（逐字、且**只有**这七个）。
pub const LABELS_16_4: [&str; 7] = [
    "SUPPORTED",
    "PARTIALLY_SUPPORTED",
    "UNSUPPORTED",
    "UNAVAILABLE",
    "PERMISSION_DENIED",
    "NOT_DETECTED",
    "UNKNOWN",
];

/// 一项能力的判定行。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CapabilityRow {
    pub capability: &'static str,
    pub label: &'static str,
    /// 为什么是这个标签（`UNAVAILABLE` 与 `PERMISSION_DENIED` 的区分全在这一句里）。
    pub reason: String,
    /// 支撑标签的实测证据（命令 + 结果摘要），或「本臂未测，权威见 …」的指针。
    pub evidence: String,
    /// `measured:poc-13` = 本 crate 真跑出来的；`pointer` = 只给指向，不给结论。
    pub measured_by: &'static str,
}

/// `jcmd help` 里 JFR 相关行 + `JFR.check` 原文。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JfrProbe {
    pub command_present: bool,
    pub help_lines: Vec<String>,
    pub check_output: String,
    pub gated: bool,
    pub grade: &'static str,
}

/// `ManagementAgent.start_local` 的探测结果。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AgentProbe {
    pub ok: bool,
    pub raw: String,
    pub grade: &'static str,
}

fn one_line(text: &str, limit: usize) -> String {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.chars().all(|c| c == '-'))
        .collect::<Vec<&str>>()
        .join(" | ")
        .chars()
        .take(limit)
        .collect()
}

/// 探 JFR：命令在位性 + 是否被门控。
pub fn measure_jfr(jdk: &Jdk, pid: u32, budget: Duration) -> JfrProbe {
    let help = run(&jdk.tool("jcmd"), &[&pid.to_string(), "help"], budget);
    let help_lines: Vec<String> = help
        .stdout
        .lines()
        .map(str::trim_start)
        .filter(|line| line.starts_with("JFR."))
        .map(|line| line.split_whitespace().next().unwrap_or("").to_string())
        .collect();
    let command_present = help_lines.iter().any(|line| line == "JFR.start");
    let check = run(&jdk.tool("jcmd"), &[&pid.to_string(), "JFR.check"], budget);
    let check_output = one_line(&check.output(), 240);
    let gated =
        check_output.contains("not enabled") || check_output.contains("unlock_commercial_features");
    let grade = if !command_present {
        // 清单里没有 ⇒ 这个构建确实不提供该命令。
        "UNSUPPORTED"
    } else if gated {
        // 命令在位但被目标侧开关关掉 ⇒ 不是「不支持」，是「当前不可用」。
        "UNAVAILABLE"
    } else {
        "SUPPORTED"
    };
    JfrProbe {
        command_present,
        help_lines,
        check_output,
        gated,
        grade,
    }
}

/// 探本地管理代理能否起来（JMX 连接器的实际前置；同时是 **D-161** 自污染的来源）。
pub fn measure_local_agent(jdk: &Jdk, pid: u32, budget: Duration) -> AgentProbe {
    let result = run(
        &jdk.tool("jcmd"),
        &[&pid.to_string(), "ManagementAgent.start_local"],
        budget,
    );
    let raw = one_line(&result.output(), 240);
    let already = raw.contains("Agent already started") || raw.contains("jmxremote.local-port");
    let grade = if result.ok || already {
        "SUPPORTED"
    } else if raw.contains("AttachNotSupported") || raw.contains("not responding") {
        "UNAVAILABLE"
    } else {
        "UNKNOWN"
    };
    AgentProbe {
        ok: result.ok || already,
        raw,
        grade,
    }
}

/// 合成八行表（§16.4 逐行）。
///
/// `PERMISSION_DENIED` 在这里**刻意不会出现**：本臂全部走同用户 `jcmd`，拿不到 EACCES 形状
/// 的失败。产品侧 `capabilities.rs` 有该判定的单测，而「本机没能造出真 EACCES」这件事本身
/// 就是一行需要披露的限制（入口文档 §4「无 Linux target」同族）。
pub fn probe(
    jdk: &Jdk,
    pid: u32,
    discovery: &DiscoveryReport,
    attach: &AttachReport,
    dumps: &DumpMatrix,
    budget: Duration,
) -> Vec<CapabilityRow> {
    let jfr = measure_jfr(jdk, pid, budget);
    let agent = measure_local_agent(jdk, pid, budget);
    let heap_help = run(&jdk.tool("jcmd"), &[&pid.to_string(), "help"], budget);
    let help_ok = heap_help.ok && !heap_help.stdout.is_empty();
    let heap_present = heap_help
        .stdout
        .lines()
        .any(|line| line.trim_start().starts_with("GC.heap_dump"));
    let mut rows = Vec::new();
    for name in ARMS_16_2 {
        let row = match name {
            "Process Discovery" => CapabilityRow {
                capability: name,
                label: discovery.grade,
                reason: if discovery.grade == "SUPPORTED" {
                    "两路枚举在同一批 PID 上达成一致".to_string()
                } else {
                    "存在未解释的分歧或某一路不可用，见 notes".to_string()
                },
                evidence: format!(
                    "ps={} jps={} agreed={} 无法解释={}",
                    discovery.ps_rows,
                    discovery.jps_rows,
                    discovery.agreed.len(),
                    discovery.unexplained.len()
                ),
                measured_by: "measured:poc-13",
            },
            "JMX" => CapabilityRow {
                capability: name,
                label: "NOT_DETECTED",
                reason: "本 crate 不建 JMX 连接，只在 §16.5 侧证本地连接器可起".to_string(),
                evidence: format!(
                    "ManagementAgent.start_local => {}；权威逐项判定见 POC-13-实验报告.md §8.2 第 2 行",
                    agent.raw
                ),
                measured_by: "pointer",
            },
            "JFR Recording" => CapabilityRow {
                capability: name,
                label: jfr.grade,
                reason: if jfr.gated {
                    "命令在位但被目标侧商业开关关掉 ⇒ 不可用而非不支持".to_string()
                } else if jfr.command_present {
                    "命令在位且 JFR.check 未报门控".to_string()
                } else {
                    "该构建的 jcmd help 不含 JFR.start".to_string()
                },
                evidence: format!(
                    "help 含 {:?}；JFR.check => {}",
                    jfr.help_lines, jfr.check_output
                ),
                measured_by: "measured:poc-13",
            },
            "Attach" => CapabilityRow {
                capability: name,
                label: attach.grade,
                reason: if attach.grade == "SUPPORTED" {
                    "正向全通且负面臂能识别并归因被拒".to_string()
                } else {
                    "有命令未往返成功，或负面臂未跑（未证明失败可识别）".to_string()
                },
                evidence: format!(
                    "jcmd 往返 {} 条；负面臂 {} => {}",
                    attach.operations.len(),
                    attach.negative.classification,
                    attach.negative.raw
                ),
                measured_by: "measured:poc-13",
            },
            "Thread Dump" => CapabilityRow {
                capability: name,
                label: dumps.grade,
                reason: format!("四组合决定变量判为 {}", dumps.determinant),
                evidence: format!(
                    "段头 {} 条 / 持有 {} 条（jcmd -l）；块首 {} 段；均值 {} ms",
                    header_rows_of(dumps),
                    held_rows_of(dumps),
                    blocks_of(dumps),
                    dumps.mean_millis
                ),
                measured_by: "measured:poc-13",
            },
            "Heap Dump" => CapabilityRow {
                capability: name,
                label: if heap_present { "NOT_DETECTED" } else { "UNAVAILABLE" },
                reason: "本臂只验命令在位性，实际堆转储随 WP-P7-010（Stage 6）".to_string(),
                evidence: format!("jcmd help 含 GC.heap_dump = {heap_present}"),
                measured_by: "pointer",
            },
            "CPU Profiler" => CapabilityRow {
                capability: name,
                label: "NOT_DETECTED",
                reason: "按 O6 不纳入 P7；本机亦无 async-profiler/perf（入口文档 §4 实测）".to_string(),
                evidence: "权威行见 POC-13-实验报告.md §8.2 第 7 行".to_string(),
                measured_by: "pointer",
            },
            "JVM Capability Detection" => CapabilityRow {
                capability: name,
                // 判据是「能不能从外面把上面这些结论都取到」，而不是某一项能力的成败：
                // 只要 help 读得回来（其余探测全部建在它上面）就算成，JFR 本身回
                // UNSUPPORTED/UNAVAILABLE 不影响这一行——那恰恰是探测成功的证据。
                label: if help_ok { "SUPPORTED" } else { "PARTIALLY_SUPPORTED" },
                reason: "jcmd help + 真试一次这两步都能产出可判读证据".to_string(),
                evidence: format!(
                    "help 行数={} JFR={} agent={}",
                    heap_help.stdout.lines().count(),
                    jfr.grade,
                    agent.grade
                ),
                measured_by: "measured:poc-13",
            },
            other => CapabilityRow {
                capability: other,
                label: "UNKNOWN",
                reason: "§16.2 列表与本表分支不一致".to_string(),
                evidence: String::new(),
                measured_by: "pointer",
            },
        };
        assert!(
            LABELS_16_4.contains(&row.label),
            "标签 {} 不在 §16.4 七态之内",
            row.label
        );
        rows.push(row);
    }
    rows
}

/// 下面三个取值器只为拼证据串：从四组合里取「jcmd 带 -l」那一侧的读数。
fn long_probe(dumps: &DumpMatrix) -> Option<&crate::thread_dump::Probe> {
    dumps
        .probes
        .iter()
        .find(|probe| probe.channel == crate::thread_dump::Channel::Jcmd && probe.long)
}

fn header_rows_of(dumps: &DumpMatrix) -> usize {
    long_probe(dumps)
        .map(|probe| probe.header_rows)
        .unwrap_or(0)
}

fn held_rows_of(dumps: &DumpMatrix) -> usize {
    long_probe(dumps).map(|probe| probe.held_rows).unwrap_or(0)
}

fn blocks_of(dumps: &DumpMatrix) -> usize {
    long_probe(dumps)
        .map(|probe| probe.thread_blocks)
        .unwrap_or(0)
}
