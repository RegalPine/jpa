//! 臂 5 —— Thread Dump 双通道差分（WP-P7-009 的独立复测，兼 POC-14 F 臂）。
//!
//! # 这一臂要独立回答的唯一问题
//!
//! `JPA-04-007:34` 与 `:368` 写的是：「`Locked ownable synchronizers` 只有 `jstack -l`
//! 输出，`jcmd Thread.print` **完全不输出**该段」。计划 §Stage 5 照抄了这句。
//!
//! 产品侧 `collector-attach/src/thread_dump.rs` 的模块头已按本机实测把它判成**双变量混淆**
//! （入口文档 **D-156**）：决定该段在不在的是 `-l` 旗标，不是用哪个工具。但那条结论是
//! **产品自己的解析器**数出来的——若解析器有偏差，结论照样会「自洽地错」。本文件用一套
//! 完全独立的计数（只数段头行与 `- <0x` 行，不建任何结构体）在同一台机器上再数一遍，
//! 两边同数才算复现成立。
//!
//! # 为什么目标必须真的持锁
//!
//! 四种组合若都回 0 条，「jcmd 不输出该段」与「目标根本没持锁」在数据上不可区分——
//! 这正是 POC-11 首轮犯过的错（P3 **D-33**）。故本臂只在目标自报 `holders>0` 时出结论。

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::jdk::{run, Jdk};

/// `jstack` 与 `jcmd Thread.print` 都用的段头（逐字，含冒号）。
pub const OWNABLE_HEADER: &str = "Locked ownable synchronizers:";

/// 一条持有行的形状：`- <0x0000007f…> (a java.util.concurrent…)`。
pub const HELD_PREFIX: &str = "- <0x";

/// 被探的通道。`long` 单列成字段而不是拆成四个变体，是为了让「旗标 vs 工具」这两个轴在
/// 数据结构上就是分开的——混成一个枚举正是原文口径出错的那一步。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Channel {
    Jcmd,
    Jstack,
}

impl Channel {
    pub fn label(self) -> &'static str {
        match self {
            Channel::Jcmd => "jcmd Thread.print",
            Channel::Jstack => "jstack",
        }
    }
}

/// 一次通道探测的原始计数 + 耗时（耗时即 POC-14 F 臂的被测量）。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Probe {
    pub channel: Channel,
    pub long: bool,
    pub ok: bool,
    pub timed_out: bool,
    pub millis: u128,
    pub bytes: usize,
    /// 段头出现次数。为 0 ⇒ 该通道这次**没有**这一段（ABSENT 的唯一判据）。
    pub header_rows: usize,
    /// `- <0x` 形式的持有行条数（跨所有线程）。
    pub held_rows: usize,
    /// 线程块首行数（`"name" …`）。用来把「无持有」与「无快照」区分开。
    pub thread_blocks: usize,
    /// 块首行上带独立 `virtual` token 的行数（JPA-04-007 §1 第 3 条的口径）。
    pub virtual_marker_rows: usize,
    /// 载体辅助线程行数（`VirtualThread` 字样出现在**非**块首行时才是载体侧）。
    pub carrier_helper_rows: usize,
    pub error: Option<String>,
}

/// 四组合的合并结论。
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DumpMatrix {
    pub probes: Vec<Probe>,
    /// 规范原文那句断言在本机是否成立。
    pub spec_claim_holds: bool,
    /// 决定该段在不在的那个变量：`flag -l` / `tool` / `mixed` / `undetermined`。
    pub determinant: String,
    pub grade: &'static str,
    pub mean_millis: u128,
    pub max_millis: u128,
    pub notes: Vec<String>,
}

fn excerpt(text: &str, limit: usize) -> String {
    let flat: String = text
        .chars()
        .filter(|c| *c != '\n' && *c != '\r')
        .collect::<String>();
    let take = flat.chars().take(limit).collect::<String>();
    if flat.chars().count() > limit {
        format!("{take}…")
    } else {
        take
    }
}

/// 独立计数：段头、持有行、线程块首行、虚拟线程标记。
///
/// 刻意**不**建解析结构体，也不去看栈帧——本臂的职责只是给出四个整数，用来复核产品侧
/// 的段落结论。数成结构体就会与产品侧共享同一套错误假设，独立性当场归零。
pub fn count(text: &str) -> (usize, usize, usize, usize) {
    let mut header_rows = 0;
    let mut held_rows = 0;
    let mut thread_blocks = 0;
    let mut virtual_markers = 0;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with(OWNABLE_HEADER) {
            header_rows += 1;
        }
        if trimmed.starts_with(HELD_PREFIX) {
            held_rows += 1;
        }
        if trimmed.starts_with('"') {
            thread_blocks += 1;
            // 虚拟线程判据：块首行里一个**独立的** `virtual` token。整串文本 grep 会命中
            // `"VirtualThread-unparker"` 这类载体辅助线程（本机实测唯一命中就是它）。
            let has_virtual = trimmed.split([' ', '\t']).any(|token| token == "virtual");
            if has_virtual {
                virtual_markers += 1;
            }
        }
    }
    (header_rows, held_rows, thread_blocks, virtual_markers)
}

/// 载体辅助字样出现次数（不计块首行）——用来复现 D-160：JDK 21 有 `VirtualThread-unparker`
/// 而 JDK 8 一个都没有，故「grep 到 VirtualThread」绝不能当虚拟线程计数。
pub fn carrier_helper_rows(text: &str) -> usize {
    text.lines()
        .filter(|line| !line.trim_start().starts_with('"'))
        .filter(|line| line.contains("VirtualThread"))
        .count()
}

/// 跑一次通道探测。`long` 决定是否带 `-l`。
pub fn probe(jdk: &Jdk, pid: u32, channel: Channel, long: bool, budget: Duration) -> Probe {
    let (program, args): (&str, Vec<String>) = match channel {
        Channel::Jcmd => (
            "jcmd",
            vec![
                pid.to_string(),
                if long {
                    "Thread.print -l".to_string()
                } else {
                    "Thread.print".to_string()
                },
            ],
        ),
        Channel::Jstack => (
            "jstack",
            if long {
                vec!["-l".to_string(), pid.to_string()]
            } else {
                vec![pid.to_string()]
            },
        ),
    };
    let result = run(
        &jdk.tool(program),
        &args.iter().map(String::as_str).collect::<Vec<&str>>(),
        budget,
    );
    let text = if result.stdout.is_empty() {
        result.stderr.clone()
    } else {
        result.stdout.clone()
    };
    let (header_rows, held_rows, thread_blocks, virtual_markers) = count(&text);
    let error = if result.ok {
        None
    } else if result.timed_out {
        Some(format!("{program} 超时（{}ms 上限）", budget.as_millis()))
    } else {
        Some(excerpt(&result.output(), 200))
    };
    Probe {
        channel,
        long,
        ok: result.ok,
        timed_out: result.timed_out,
        millis: result.millis,
        bytes: text.len(),
        header_rows,
        held_rows,
        thread_blocks,
        virtual_marker_rows: virtual_markers,
        carrier_helper_rows: carrier_helper_rows(&text),
        error,
    }
}

/// 找一次探测结果；缺组合按「全 0」处理（调用方保证四组合齐全，这里只是不 unwrap）。
fn find(probes: &[Probe], channel: Channel, long: bool) -> Probe {
    probes
        .iter()
        .find(|probe| probe.channel == channel && probe.long == long)
        .cloned()
        .unwrap_or_else(|| Probe {
            channel,
            long,
            ok: false,
            timed_out: false,
            millis: 0,
            bytes: 0,
            header_rows: 0,
            held_rows: 0,
            thread_blocks: 0,
            virtual_marker_rows: 0,
            carrier_helper_rows: 0,
            error: Some("该组合未跑".to_string()),
        })
}

/// 把四个组合合成规范断言与「谁是决定变量」的判定。
///
/// 四格签名按 `jcmd / jcmd -l / jstack / jstack -l` 的顺序拼成 4 个字符，`1` = 该组合输出了
/// 段头。逐个签名显式列出而不是写一堆布尔组合，是因为布尔组合正是原文口径出错的那一步：
/// 不同的「谁变了」组合在语义上差得很远，硬合成为一个布尔会丢信息。
///
/// | 签名 | determinant | spec_claim_holds | 含义 |
/// |---|---|---|---|
/// | `0101` | `flag -l` | false | 两个工具都是带 `-l` 才有 ⇒ 决定变量是旗标（本机实测形状，⇒ D-156） |
/// | `0001` | `tool + flag` | **true** | jcmd 怎么都不输出，jstack 只在 `-l` 下输出 ⇒ 规范原文字面成立 |
/// | `1111` | `always` | false | 段恒在 |
/// | `0000` | `absent` | false | 四组都不输出 |
/// | 其余 | `mixed` | false | 不符任何已知模式，必须人工读 |
///
/// 目标不持锁时落 `undetermined` 并判 UNAVAILABLE——**不**落「断言成立」：四个 0 既可以是
/// 「段缺失」也可以是「没锁可显」，这两件事在本臂上不可区分（P3 **D-33** 的根因）。
pub fn judge(probes: &[Probe], target_holds_lock: bool) -> DumpMatrix {
    let plain_jcmd = find(probes, Channel::Jcmd, false);
    let long_jcmd = find(probes, Channel::Jcmd, true);
    let plain_jstack = find(probes, Channel::Jstack, false);
    let long_jstack = find(probes, Channel::Jstack, true);
    let mut notes = Vec::new();
    let all_ok = probes.iter().all(|probe| probe.ok);
    let any_held = probes
        .iter()
        .any(|probe| probe.held_rows > 0 || probe.header_rows > 0);
    let bit = |probe: &Probe| if probe.header_rows > 0 { '1' } else { '0' };
    let signature: String = [
        bit(&plain_jcmd),
        bit(&long_jcmd),
        bit(&plain_jstack),
        bit(&long_jstack),
    ]
    .into_iter()
    .collect();
    let (determinant, spec_claim_holds) = if !target_holds_lock || !any_held {
        notes.push("目标未持锁或四种组合都既无段头又无持有行 ⇒ 本臂无从判定".to_string());
        ("undetermined".to_string(), false)
    } else {
        match signature.as_str() {
            "0101" => {
                notes.push("同一工具带 -l 才有该段，两种工具同形 ⇒ 决定变量是旗标".to_string());
                ("flag -l".to_string(), false)
            }
            "0001" => {
                notes.push(
                    "jcmd 侧无论带不带 -l 都不输出，仅 jstack -l 输出 ⇒ 规范原文形状".to_string(),
                );
                ("tool + flag".to_string(), true)
            }
            "1111" => {
                notes.push("四种组合都输出该段 ⇒ 段恒在".to_string());
                ("always".to_string(), false)
            }
            "0000" => {
                notes.push("四种组合都不输出该段 ⇒ 采集面拿不到持有关系".to_string());
                ("absent".to_string(), false)
            }
            other => {
                notes.push(format!(
                    "组合形状 {} 不符任何已知模式 ⇒ 不套结论，人工判读",
                    other
                ));
                ("mixed".to_string(), false)
            }
        }
    };
    if !all_ok {
        notes.push("有组合未成功退出 ⇒ 计数只能算部分复测".to_string());
    }
    // 无结论与「四个组合全部超时」给同一个标签：前者是没锁可判，后者是根本没拿到数据，
    // 两者都不能算采到了证据；部分失败则降为 PARTIALLY_SUPPORTED 而不是丢掉已数到的那一半。
    let grade = if determinant == "undetermined"
        || (!probes.is_empty() && probes.iter().all(|probe| probe.timed_out))
    {
        "UNAVAILABLE"
    } else if !all_ok {
        "PARTIALLY_SUPPORTED"
    } else {
        "SUPPORTED"
    };
    let ok_millis: Vec<u128> = probes
        .iter()
        .filter(|probe| probe.ok)
        .map(|p| p.millis)
        .collect();
    let mean_millis = if ok_millis.is_empty() {
        0
    } else {
        ok_millis.iter().sum::<u128>() / ok_millis.len() as u128
    };
    DumpMatrix {
        probes: probes.to_vec(),
        spec_claim_holds,
        determinant,
        grade,
        mean_millis,
        max_millis: ok_millis.into_iter().max().unwrap_or(0),
        notes,
    }
}

/// 真跑四组合（各重复 `rounds` 次取耗时，段计数取最后一次）。
pub fn matrix(
    jdk: &Jdk,
    pid: u32,
    target_holds_lock: bool,
    rounds: usize,
    budget: Duration,
) -> DumpMatrix {
    let mut probes = Vec::new();
    for channel in [Channel::Jcmd, Channel::Jstack] {
        for long in [false, true] {
            let mut last = probe(jdk, pid, channel, long, budget);
            for _ in 1..rounds.max(1) {
                let again = probe(jdk, pid, channel, long, budget);
                if again.ok {
                    last.millis = last.millis.max(again.millis);
                    last.bytes = last.bytes.max(again.bytes);
                }
            }
            probes.push(last);
        }
    }
    judge(&probes, target_holds_lock)
}
