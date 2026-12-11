//! GC 日志解析（§14.1 的数据基础）。
//!
//! 两种格式，自动识别，**不靠猜**：
//! - **统一格式**（JDK 9+）：每行以 `[墙钟][uptime][级别][标签]` 开头，
//!   事件按 `GC(n)` 分组散在多行（`gc,start` / `gc,heap` / `gc,phases` / `gc,cpu` /
//!   `gc,metaspace` / `gc` 汇总行），必须先聚合再算指标。
//! - **传统格式**（JDK 8）：一行内嵌 `[GC (原因) [代: before->after(容量), 用时] ...]`，
//!   单位是 K，且汇总信息在 `[Times: user= sys= real=]` 里。
//!
//! 不同收集器的词汇差异（本轮实测，全部进断言）：
//!
//! | 收集器 | 周期标题 | 堆形态 | 分代明细 |
//! |---|---|---|---|
//! | G1 | `Pause Young (Normal) (G1 Evacuation Pause)` / `Pause Young (Mixed)` / `Pause Full (G1 Compaction Pause)` / `Pause Remark` / `Pause Cleanup` / `Concurrent Mark Cycle` | `A->B(C) x ms` | `Eden regions: 9->0(7)` |
//! | Serial | `Pause Young (Allocation Failure)` / `Pause Full (...)` | 同上 | `DefNew: aK(cK)->dK(eK) Eden: ... From: ...` + `Tenured:` |
//! | Parallel | `Pause Young (Allocation Failure)` | 同上 | `PSYoungGen:` + `ParOldGen:` |
//! | ZGC | `Garbage Collection (Allocation Stall)`，相位里才有 `Pause Mark Start` / `Pause Relocate Start` | `256M(100%)->46M(18%)`，**汇总行没有毫秒** | 无分代明细 |
//!
//! ZGC 那一行是本模块最容易写错的地方：如果用「汇总行必须带 ms」做前置条件，
//! ZGC 的堆变化会被整批丢掉（表现为「ZGC 样本一个事件都没有」）。

use std::collections::BTreeMap;
use std::path::Path;

use crate::parse_ms;
use crate::parse_size;
use crate::Provenance;

/// GC 周期类别（§14.1 第 6 项要区分的四类 + 两类并发阶段）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
pub enum GcKind {
    Young,
    Mixed,
    Full,
    Remark,
    Cleanup,
    /// 并发标记周期本身（不是 stop-the-world）。
    Concurrent,
    Other,
}

impl GcKind {
    pub fn name(self) -> &'static str {
        match self {
            GcKind::Young => "Young",
            GcKind::Mixed => "Mixed",
            GcKind::Full => "Full",
            GcKind::Remark => "Remark",
            GcKind::Cleanup => "Cleanup",
            GcKind::Concurrent => "Concurrent",
            GcKind::Other => "Other",
        }
    }
    /// 是否为 stop-the-world 阶段（并发周期不是）。
    pub fn is_pause(self) -> bool {
        !matches!(self, GcKind::Concurrent)
    }
}

/// 检测到的日志格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum LogFormat {
    /// JDK 9+ `-Xlog:gc*`
    Unified,
    /// JDK 8 `-XX:+PrintGCDetails`
    Legacy,
    Unknown,
}

/// 一个 GC 周期（跨行聚合后的结果）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct GcEvent {
    pub id: u64,
    pub kind: GcKind,
    /// 触发原因原文（`G1 Evacuation Pause` / `Allocation Failure` / `System.gc()` …）。
    pub cause: Option<String>,
    /// 周期标题原文（不含 `GC(n)` 前缀）。
    pub title: String,
    pub uptime_s: Option<f64>,
    pub wall: Option<String>,
    /// stop-the-world 时长（ms）。ZGC 的汇总行没有，会从相位里取不到而留 None。
    pub pause_ms: Option<f64>,
    pub heap_before: Option<u64>,
    pub heap_after: Option<u64>,
    pub heap_capacity: Option<u64>,
    /// ZGC 形态下的使用率百分比（`256M(100%)->46M(18%)`）。
    pub before_pct: Option<u64>,
    pub after_pct: Option<u64>,
    /// 分代明细：`(代名, before, after, capacity)`，单位字节。
    pub generations: Vec<(String, u64, u64, u64)>,
    /// 相位耗时（`gc,phases` 与 ZGC 的相位行）。
    pub phases: Vec<(String, f64)>,
    /// `gc,cpu` 的 User/Sys/Real 秒。
    pub cpu: Option<(f64, f64, f64)>,
    /// `gc,age` 推出的本次晋升字节（age table 总量差或 survivor→old 统计）。
    pub promoted_bytes: Option<u64>,
    /// 汇总行的来源（§14.4 第 5 条：每个数字都要能指回原文）。
    pub prov: Option<Provenance>,
    /// `gc,start` 行的来源。
    pub start_prov: Option<Provenance>,
    /// 只来自 start 行（还没拿到汇总）——指标计算时要显式处理，不得当成 0。
    pub incomplete: bool,
}

impl GcEvent {
    fn new(id: u64) -> Self {
        Self {
            id,
            kind: GcKind::Other,
            cause: None,
            title: String::new(),
            uptime_s: None,
            wall: None,
            pause_ms: None,
            heap_before: None,
            heap_after: None,
            heap_capacity: None,
            before_pct: None,
            after_pct: None,
            generations: Vec::new(),
            phases: Vec::new(),
            cpu: None,
            promoted_bytes: None,
            prov: None,
            start_prov: None,
            incomplete: true,
        }
    }
}

/// 一次 safepoint 记录（§14.4 第 5 条：Pause ≠ 请求延迟，但 safepoint 是
/// 「应用被停下来多久」的直接证据，必须与 GC 事件并列保存而不是混为一谈）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct Safepoint {
    pub op: String,
    pub total_ns: u64,
    pub reach_ns: u64,
    pub at_safepoint_ns: u64,
    pub uptime_s: Option<f64>,
    pub prov: Provenance,
}

/// 解析结果。
#[derive(Debug, Clone, serde::Serialize)]
pub struct GcLog {
    pub file: String,
    pub format: LogFormat,
    /// `Using G1` / `Using Serial` / `Using Parallel` / ZGC 的 `Using ZGC`
    pub collector: Option<String>,
    pub collector_prov: Option<Provenance>,
    pub events: Vec<GcEvent>,
    pub safepoints: Vec<Safepoint>,
    pub lines: usize,
    pub parsed_ids: usize,
    /// 无法归类的 `gc` 标签行数（不静默丢弃）
    pub unparsed: usize,
    /// 汇总行缺失（只有 start 行）的周期数
    pub incomplete_cycles: usize,
}

/// 拆统一格式行的装饰段。返回 `(wall, uptime_s, level, tags, message)`。
fn split_decor(line: &str) -> Option<(Option<String>, Option<f64>, String, String, String)> {
    if !line.starts_with('[') {
        return None;
    }
    let mut rest = line;
    let mut wall = None;
    let mut uptime = None;
    let mut level = String::new();
    let mut tags = String::new();
    // 装饰段固定是「时间戳、uptime、级别、标签」四段，但时间戳/uptime 可能缺一个，
    // 因此按内容特征判定而不是按位置硬取。
    for _ in 0..4 {
        let inner = rest.strip_prefix('[')?;
        let close = inner.find(']')?;
        let field = inner[..close].trim().to_string();
        rest = &inner[close + 1..];
        if field.ends_with('s') && field[..field.len() - 1].parse::<f64>().is_ok() {
            uptime = field[..field.len() - 1].parse::<f64>().ok();
        } else if field.contains('T') || field.chars().all(|c| c.is_ascii_digit()) {
            wall = Some(field);
        } else if matches!(
            field.as_str(),
            "info" | "debug" | "trace" | "warning" | "error"
        ) {
            level = field;
        } else {
            tags = field;
        }
        if !rest.starts_with('[') {
            break;
        }
    }
    Some((wall, uptime, level, tags, rest.trim().to_string()))
}

/// 堆链解析结果：`(before, after, capacity, before_pct, after_pct, pause_ms)`。
type HeapChain = (
    Option<u64>,
    Option<u64>,
    Option<u64>,
    Option<u64>,
    Option<u64>,
    Option<f64>,
);

/// 解析 `9M->1M(192M)` 或 `256M(100%)->46M(18%)`，允许尾随 ` 0.531ms`。
///
/// 实现方式是「围绕 `->` 向两侧扫合法字符」而不是「取整段前缀」：ZGC 的汇总行
/// 形如 `Garbage Collection (Allocation Stall) 256M(100%)->46M(18%)`，标题里带括号，
/// 取前缀会把 `(Allocation Stall)` 当成尺寸括号解析。
fn parse_heap_chain(msg: &str) -> HeapChain {
    let arrow = match msg.find("->") {
        Some(i) => i,
        None => return (None, None, None, None, None, None),
    };
    let lhs = scan_left(msg, arrow);
    let rhs_all = &msg[arrow + 2..];
    let (before, bp) = parse_size_token(lhs);
    // 右侧可能跟 ` 0.531ms`，先把它摘掉
    let (rhs_token, ms) = match rhs_all.find(' ') {
        Some(sp) => {
            let head = &rhs_all[..sp];
            let tail = rhs_all[sp..].trim();
            let m = if tail.contains("ms") || (tail.ends_with('s') && tail != "s") {
                parse_ms(tail.trim_end_matches("secs").trim_end_matches("sec").trim())
                    .or_else(|| parse_ms(tail))
            } else {
                None
            };
            (head, m)
        }
        None => (rhs_all, None),
    };
    let (after, ap, cap) = parse_after_token(rhs_token);
    (before, after, cap, bp, ap, ms)
}

/// 从 `arrow` 处向左扫出尺寸 token（含紧跟的括号组）。
fn scan_left(msg: &str, arrow: usize) -> &str {
    let bytes = msg.as_bytes();
    let mut i = arrow;
    while i > 0 && size_char(bytes[i - 1]) {
        i -= 1;
    }
    &msg[i..arrow]
}

fn size_char(c: u8) -> bool {
    c.is_ascii_digit()
        || matches!(
            c,
            b'.' | b'K' | b'M' | b'G' | b'B' | b'k' | b'm' | b'g' | b'(' | b')' | b'%'
        )
}

/// `256M(100%)` / `9M` → (字节, 百分比)
fn parse_size_token(tok: &str) -> (Option<u64>, Option<u64>) {
    let t = tok.trim();
    match t.find('(') {
        Some(o) => {
            let head = t[..o].trim();
            let inner = t[o + 1..].trim_end_matches(')');
            (
                parse_size(head),
                inner
                    .strip_suffix('%')
                    .and_then(|v| v.trim().parse::<u64>().ok()),
            )
        }
        None => (parse_size(t), None),
    }
}

/// `1M(192M)` → (字节, None, 容量)；`46M(18%)` → (字节, 百分比, None)
fn parse_after_token(tok: &str) -> (Option<u64>, Option<u64>, Option<u64>) {
    let t = tok.trim();
    let o = match t.find('(') {
        Some(o) => o,
        None => return (parse_size(t), None, None),
    };
    let head = parse_size(t[..o].trim());
    let rest = &t[o..];
    let mut pct = None;
    let mut cap = None;
    let mut idx = 0usize;
    while let Some(open) = rest[idx..].find('(') {
        let abs = idx + open;
        let close = match rest[abs..].find(')') {
            Some(c) => abs + c,
            None => break,
        };
        let inner = rest[abs + 1..close].trim();
        if let Some(v) = inner.strip_suffix('%') {
            pct = v.trim().parse::<u64>().ok();
        } else if let Some(v) = parse_size(inner) {
            cap = Some(v);
        }
        idx = close + 1;
    }
    (head, pct, cap)
}

/// 从 `Pause Young (Mixed) (G1 Evacuation Pause)` 之类的标题里取类别与原因。
fn classify(title: &str) -> (GcKind, Option<String>) {
    let t = title.trim();
    let mut cause: Option<String> = None;
    let mut kind = GcKind::Other;
    if t.starts_with("Pause Young (Mixed)") {
        kind = GcKind::Mixed;
    } else if t.starts_with("Pause Young") {
        kind = GcKind::Young;
    } else if t.starts_with("Pause Full") || t.contains("Full GC") {
        kind = GcKind::Full;
    } else if t.starts_with("Pause Remark") {
        kind = GcKind::Remark;
    } else if t.starts_with("Pause Cleanup") {
        kind = GcKind::Cleanup;
    } else if t.starts_with("Concurrent Mark Cycle") {
        kind = GcKind::Concurrent;
    } else if t.starts_with("Garbage Collection") {
        // ZGC 的一次完整周期：有并发也有停顿，归到 Concurrent 由调用方按相位再判
        kind = GcKind::Concurrent;
    }
    // 括号段里最后一个不是收集器短语的即原因
    let mut depth = 0usize;
    let mut parens: Vec<String> = Vec::new();
    let mut cur = String::new();
    for ch in t.chars() {
        match ch {
            '(' => {
                depth += 1;
                if depth == 1 {
                    cur.clear();
                } else {
                    cur.push('(');
                }
            }
            ')' => {
                if depth == 1 {
                    parens.push(cur.trim().to_string());
                    cur.clear();
                } else if depth > 1 {
                    cur.push(')');
                }
                depth = depth.saturating_sub(1);
            }
            _ if depth > 0 => cur.push(ch),
            _ => {}
        }
    }
    for p in parens.iter().rev() {
        let pl = p.to_ascii_lowercase();
        // 只排除「阶段描述词」。`G1 Evacuation Pause` / `G1 Compaction Pause`
        // 在 JDK 里就是触发原因本身，早期版本把它们排掉导致 cause 恒为 None。
        let looks_cause = !matches!(
            pl.as_str(),
            "normal"
                | "mixed"
                | "initial mark"
                | "young"
                | "old"
                | "full"
                | "remark"
                | "cleanup"
                | "coot"
        ) && !pl.starts_with("pause");
        if looks_cause && !p.is_empty() {
            cause = Some(p.clone());
            break;
        }
    }
    (kind, cause)
}

/// 提取 `GC(123)` 前缀，返回 `(id, 剩余文本)`。
fn split_id(msg: &str) -> Option<(u64, String)> {
    let rest = msg.strip_prefix("GC(")?;
    let close = rest.find(')')?;
    let id = rest[..close].parse::<u64>().ok()?;
    Some((id, rest[close + 1..].trim().to_string()))
}

/// 解析 `DefNew: 34931K(39296K)->260K(39296K)` 形态的分代明细行。
fn parse_gen_line(msg: &str) -> Option<(String, u64, u64, u64)> {
    let colon = msg.find(':')?;
    let name = msg[..colon].trim().to_string();
    if name.is_empty() || name.contains(' ') {
        // G1 的 `Eden regions: 9->0(7)` 是区域数不是字节，这里不吞（另处处理）
        if !name.ends_with("regions") {
            return None;
        }
    }
    let body = msg[colon + 1..].trim();
    // `34931K(39296K)->260K(39296K)` 或 `1056K(87424K)->1056K(87424K)`
    let arrow = body.find("->")?;
    let lhs = &body[..arrow];
    let rhs = &body[arrow + 2..];
    let (before, cap1) = split_paren_size(lhs);
    let (after, cap2) = split_paren_size(rhs.split(' ').next().unwrap_or(rhs));
    let cap = cap2.or(cap1);
    Some((name, before?, after?, cap.unwrap_or(0)))
}

fn split_paren_size(tok: &str) -> (Option<u64>, Option<u64>) {
    let t = tok.trim();
    match t.find('(') {
        Some(o) => {
            let head = t[..o].trim();
            let inner = t[o + 1..].trim_end_matches(')');
            (parse_size(head), parse_size(inner))
        }
        None => (parse_size(t), None),
    }
}

/// 解析 GC 日志。
pub fn parse(path: &Path) -> Result<GcLog, String> {
    let text =
        std::fs::read_to_string(path).map_err(|e| format!("读 {} 失败：{e}", path.display()))?;
    let file = crate::redact(&path.display().to_string());
    let mut log = GcLog {
        file,
        format: LogFormat::Unknown,
        collector: None,
        collector_prov: None,
        events: Vec::new(),
        safepoints: Vec::new(),
        lines: 0,
        parsed_ids: 0,
        unparsed: 0,
        incomplete_cycles: 0,
    };
    let mut by_id: BTreeMap<u64, GcEvent> = BTreeMap::new();

    for (idx, raw) in text.lines().enumerate() {
        log.lines += 1;
        let line = raw.trim_end();
        if line.is_empty() {
            continue;
        }
        let line_no = idx + 1;
        if let Some((wall, uptime, _level, tags, msg)) = split_decor(line) {
            if log.format == LogFormat::Unknown {
                log.format = LogFormat::Unified;
            }
            // 注意不能按逗号截断标签：`gc,start` 与 `gc` 是不同语义（前者是周期开始，
            // 后者是汇总行）。截断会把所有 start 行当汇总行处理，kind/cause 全丢。
            let tags = tags.trim().to_string();
            // 收集器声明
            // 只认 `[gc] Using <Collector>` 这一种行。ZGC 日志里的
            // `[gc,init] Using legacy single-generation mode` 与 `[gc,task] Using 2
            // workers` 都不是收集器声明——按「第一条以 Using 开头的消息」取会取错。
            if msg.starts_with("Using ") {
                if tags == "gc" && log.collector.is_none() {
                    log.collector =
                        Some(msg.strip_prefix("Using ").unwrap_or("").trim().to_string());
                    log.collector_prov = Some(Provenance::new(&log.file, line_no, line));
                }
                continue;
            }
            if tags == "safepoint" {
                if let Some(sp) = parse_safepoint(&log.file, line_no, line, &msg, uptime) {
                    log.safepoints.push(sp);
                }
                continue;
            }
            if tags != "gc"
                && tags != "gc,start"
                && tags != "gc,heap"
                && tags != "gc,phases"
                && tags != "gc,cpu"
                && tags != "gc,metaspace"
                && tags != "gc,alloc"
                && tags != "gc,age"
                && tags != "gc,task"
                && tags != "gc,refine"
                && tags != "gc,remset"
                && tags != "gc,phase"
            {
                continue;
            }
            let (id, rest) = match split_id(&msg) {
                Some(v) => v,
                None => {
                    // 不带 GC(n) 的 gc 标签行（如 `Memory: ...`）不参与周期聚合
                    if tags == "gc" || tags == "gc,heap" {
                        log.unparsed += 1;
                    }
                    continue;
                }
            };
            let ev = by_id.entry(id).or_insert_with(|| GcEvent::new(id));
            ev.uptime_s = ev.uptime_s.or(uptime);
            ev.wall = ev.wall.clone().or(wall);
            match tags.as_str() {
                "gc,start" => {
                    let (kind, cause) = classify(&rest);
                    ev.kind = kind;
                    ev.cause = cause;
                    if ev.title.is_empty() {
                        ev.title = rest.clone();
                    }
                    ev.start_prov = Some(Provenance::new(&log.file, line_no, line));
                }
                "gc" => {
                    // 并发周期行没有堆链（`Concurrent Mark Cycle 1.582ms`），
                    // 但有总时长：它必须被认成周期，且**不能**计入 STW 停顿。
                    if !rest.contains("->") {
                        if let Some(sp) = rest.rfind(' ') {
                            let tail = rest[sp + 1..].trim();
                            let has_ms = tail.ends_with("ms") && parse_ms(tail).is_some();
                            let title = rest[..sp].trim();
                            let is_cycle = has_ms || rest.contains(" Cycle");
                            if is_cycle && !title.is_empty() {
                                let (kind, cause) = classify(title);
                                ev.kind = kind;
                                ev.cause = ev.cause.clone().or(cause);
                                if ev.title.is_empty() {
                                    ev.title = title.to_string();
                                }
                                // 并发阶段的时长不是 pause_ms（不阻塞应用线程）
                                ev.incomplete = false;
                                ev.prov = Some(Provenance::new(&log.file, line_no, line));
                            }
                        }
                        continue;
                    }
                    // 汇总行：带堆链或毫秒
                    let (b, a, c, bp, ap, ms) = parse_heap_chain(&rest);
                    if b.is_some() || ms.is_some() {
                        ev.heap_before = b;
                        ev.heap_after = a;
                        ev.heap_capacity = c;
                        ev.before_pct = bp;
                        ev.after_pct = ap;
                        // 只有汇总行自带毫秒时才覆盖：ZGC 的汇总行没有毫秒，
                        // 无条件赋值会把相位里已经取到的停顿擦成 None。
                        if ms.is_some() {
                            ev.pause_ms = ms;
                        }
                        if ev.title.is_empty() {
                            let cut = rest.find(char_is_digit).unwrap_or(rest.len());
                            ev.title = rest[..cut].trim().to_string();
                        }
                        if ev.kind == GcKind::Other {
                            let (kind, cause) = classify(&rest);
                            ev.kind = kind;
                            if ev.cause.is_none() {
                                ev.cause = cause;
                            }
                        }
                        ev.prov = Some(Provenance::new(&log.file, line_no, line));
                        ev.incomplete = false;
                    }
                }
                "gc,phases" => {
                    if let Some((name, ms)) = parse_phase(&rest) {
                        ev.phases.push((name.clone(), ms));
                        // ZGC 的 STW 只出现在相位行（`Pause Mark Start 0.010ms`），
                        // 一个周期有多段：累计求和才是该周期真正停住的时长。
                        if name.starts_with("Pause ") {
                            ev.pause_ms = Some(ev.pause_ms.unwrap_or(0.0) + ms);
                        }
                    }
                }
                "gc,heap" => {
                    if let Some(g) = parse_gen_line(&rest) {
                        ev.generations.push(g);
                    }
                }
                "gc,cpu" => {
                    ev.cpu = parse_cpu(&rest);
                }
                "gc,age" => {
                    if let Some(bytes) = parse_age_total(&rest) {
                        ev.promoted_bytes = Some(bytes);
                    }
                }
                _ => {}
            }
        } else if line.starts_with("20") || line.contains(": [GC ") || line.contains(": [Full GC ")
        {
            // JDK 8 传统格式
            if log.format == LogFormat::Unknown {
                log.format = LogFormat::Legacy;
            }
            if let Some(ev) = parse_legacy(&log.file, line_no, line) {
                let id = ev.id;
                by_id.insert(id, ev);
            } else {
                log.unparsed += 1;
            }
        }
    }

    log.parsed_ids = by_id.len();
    log.incomplete_cycles = by_id.values().filter(|e| e.incomplete).count();
    log.events = by_id.into_values().collect();
    Ok(log)
}

fn char_is_digit(c: char) -> bool {
    c.is_ascii_digit()
}

/// `Safepoint "G1CollectForAllocation", ... At safepoint: 548959 ns, ..., Total: 553417 ns`
fn parse_safepoint(
    file: &str,
    line_no: usize,
    line: &str,
    msg: &str,
    uptime: Option<f64>,
) -> Option<Safepoint> {
    let head = msg.strip_prefix("Safepoint \"")?;
    let op = head.split('"').next()?.to_string();
    let total_ns = field_ns(msg, "Total:")?;
    Some(Safepoint {
        op,
        total_ns,
        reach_ns: field_ns(msg, "Reaching safepoint:").unwrap_or(0),
        at_safepoint_ns: field_ns(msg, "At safepoint:").unwrap_or(0),
        uptime_s: uptime,
        prov: Provenance::new(file, line_no, line),
    })
}

/// 取 `键: 数值 ns` 里的纳秒数。
fn field_ns(msg: &str, key: &str) -> Option<u64> {
    let at = msg.find(key)? + key.len();
    let tail = msg[at..].trim_start();
    let end = tail.find(char_is_not_digit).unwrap_or(tail.len());
    if end == 0 {
        return None;
    }
    tail[..end].parse::<u64>().ok()
}

fn char_is_not_digit(c: char) -> bool {
    !c.is_ascii_digit()
}

/// 相位行：`Evacuate Collection Set: 1.0ms` 或 `Pause Mark Start 0.010ms`。
fn parse_phase(msg: &str) -> Option<(String, f64)> {
    if let Some(colon) = msg.find(": ") {
        let name = msg[..colon].trim().to_string();
        let ms = parse_ms(msg[colon + 2..].trim())?;
        return Some((name, ms));
    }
    // ZGC 形态：末尾是 `<num>ms`
    let last_space = msg.rfind(' ')?;
    let ms = parse_ms(msg[last_space + 1..].trim())?;
    Some((msg[..last_space].trim().to_string(), ms))
}

/// `User=0.00s Sys=0.00s Real=0.00s`
fn parse_cpu(msg: &str) -> Option<(f64, f64, f64)> {
    let grab = |key: &str| -> Option<f64> {
        let at = msg.find(key)? + key.len();
        let tail = msg[at..].trim_start();
        let end = tail.find(' ').unwrap_or(tail.len());
        parse_ms(&tail[..end]).map(|v| v / 1000.0)
    };
    Some((grab("User=")?, grab("Sys=")?, grab("Real=")?))
}

/// `Age table with threshold ...` / `- age   1:  1582224 bytes, 1582224 total`
/// —— 取 age table 的总量作为「本次周期存活并被年龄记账」的字节数。
fn parse_age_total(msg: &str) -> Option<u64> {
    let body = msg.split("- age").nth(1)?;
    let at = body.find(':')? + 1;
    let rest = body[at..].trim();
    let first = rest.split(',').next()?.trim();
    first.strip_suffix("bytes")?.trim().parse::<u64>().ok()
}

/// JDK 8 传统格式一行一个周期。
fn parse_legacy(file: &str, line_no: usize, line: &str) -> Option<GcEvent> {
    let tag_at = line.find("[GC ").or_else(|| line.find("[Full GC "))?;
    let before = &line[..tag_at];
    // 形如 `2026-12-01T06:26:34.386-0800: 0.105: ` —— 日期里也有冒号，
    // 用 split(": ").last() 会取到日期分片（本轮 uptime 恒为 0 就是这个原因），
    // 必须找「纯数字.数字」那一段。
    let uptime = before
        .split_whitespace()
        .rev()
        .map(|t| t.trim_end_matches(':'))
        .find(|t| t.contains('.') && t.chars().all(|c| c.is_ascii_digit() || c == '.'))
        .and_then(|t| t.parse::<f64>().ok());
    let body = &line[tag_at + 1..];
    let is_full = body.starts_with("Full GC");
    let (kind, cause) = if is_full {
        (GcKind::Full, legacy_cause(body))
    } else {
        (GcKind::Young, legacy_cause(body))
    };
    let mut id = uptime
        .map(|u| (u * 1000.0) as u64)
        .unwrap_or(line_no as u64);
    // 同一毫秒内多次 GC 会撞 id：退化用行号保证唯一
    if id == 0 {
        id = line_no as u64;
    }
    let mut ev = GcEvent {
        id,
        kind,
        cause,
        title: body.split(']').next().unwrap_or(body).to_string(),
        uptime_s: uptime,
        wall: before.split(": ").next().map(|s| s.to_string()),
        pause_ms: None,
        heap_before: None,
        heap_after: None,
        heap_capacity: None,
        before_pct: None,
        after_pct: None,
        generations: Vec::new(),
        phases: Vec::new(),
        cpu: None,
        promoted_bytes: None,
        prov: Some(Provenance::new(file, line_no, line)),
        start_prov: Some(Provenance::new(file, line_no, line)),
        incomplete: false,
    };
    // 堆链：取最后一个 `A->B(C)` 且 C 不带逗号
    let (b, a, c) = legacy_heap_chain(body);
    ev.heap_before = b;
    ev.heap_after = a;
    ev.heap_capacity = c;
    // 代明细：`[DefNew: 26195K->397K(29504K), 0.0021141 secs]`
    for g in [
        "DefNew",
        "Tenured",
        "PSYoungGen",
        "ParOldGen",
        "Perm",
        "Metaspace",
    ] {
        if let Some(pos) = body.find(&format!("[{g}: ")) {
            let inner = &body[pos + g.len() + 3..];
            let close = match inner.find(']') {
                Some(x) => x,
                None => continue,
            };
            let seg = inner[..close].trim_end_matches(',').trim();
            let arrow = match seg.find("->") {
                Some(x) => x,
                None => continue,
            };
            let (bb, cap1) = split_paren_size(&seg[..arrow]);
            let (aa, cap2) = split_paren_size(&seg[arrow + 2..]);
            if let (Some(x), Some(y)) = (bb, aa) {
                ev.generations
                    .push((g.to_string(), x, y, cap2.or(cap1).unwrap_or(0)));
            }
        }
    }
    // 用时：`0.0023228 secs]` 是整次停顿；代内的 0.0021141 是子阶段
    ev.pause_ms = legacy_pause(body);
    if let Some(pos) = body.find("[Times:") {
        let seg = &body[pos + 7..];
        let grab = |k: &str| -> Option<f64> {
            let at = seg.find(k)? + k.len();
            let tail = seg[at..].trim_start();
            let end = tail.find(' ').unwrap_or(tail.len());
            parse_ms(&tail[..end]).map(|v| v / 1000.0)
        };
        if let (Some(u), Some(s), Some(r)) = (grab("user="), grab("sys="), grab("real=")) {
            ev.cpu = Some((u, s, r));
        }
    }
    Some(ev)
}

fn legacy_cause(body: &str) -> Option<String> {
    let open = body.find('(')?;
    let close = body[open..].find(')')? + open;
    let c = body[open + 1..close].trim();
    if c.is_empty() {
        None
    } else {
        Some(c.to_string())
    }
}

/// 取整次停顿：最后一个 `X.X secs]`（代内的是子阶段，不能用）。
fn legacy_pause(body: &str) -> Option<f64> {
    let mut best = None;
    let mut idx = 0usize;
    // `[Times: user=.. sys=.. real=.. secs]` 的 real 是墙钟分解量，
    // 整次停顿要取它之前最后一个 `X secs]`，否则会取到 0.00
    let limit = body.find("[Times:").unwrap_or(body.len());
    while idx < limit && body[idx..limit].find(" secs]").is_some() {
        let p = body[idx..limit].find(" secs]").unwrap();
        let abs = idx + p;
        // 往前找数字起点
        let start = body[..abs]
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .count();
        if let Ok(v) = body[abs - start..abs].parse::<f64>() {
            best = Some(v * 1000.0);
        }
        idx = abs + 1;
    }
    best
}

/// 传统格式的堆链 `26195K->397K(95040K)`：取最后一个不在方括号代名里的组合。
fn legacy_heap_chain(body: &str) -> (Option<u64>, Option<u64>, Option<u64>) {
    let mut out = (None, None, None);
    let bytes = body.as_bytes();
    let mut i = 0usize;
    while let Some(p) = body[i..].find("->") {
        let abs = i + p;
        let start = body[..abs]
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit() || *c == 'K' || *c == 'M' || *c == 'G')
            .count();
        let lhs = &body[abs - start..abs];
        let rhs = &body[abs + 2..];
        let lhs_end = rhs
            .find(|ch: char| !(ch.is_ascii_digit() || ch == 'K' || ch == 'M' || ch == 'G'))
            .unwrap_or(0);
        let rhs_size = &rhs[..lhs_end];
        let rest = &rhs[lhs_end..];
        let cap = if rest.starts_with('(') {
            let close = rest.find(')').unwrap_or(0);
            parse_size(&rest[1..close])
        } else {
            None
        };
        if let (Some(b), Some(a)) = (parse_size(lhs), parse_size(rhs_size)) {
            out = (Some(b), Some(a), cap.or_else(|| last_capacity(bytes, abs)));
        }
        i = abs + 2;
    }
    out
}

fn last_capacity(_b: &[u8], _at: usize) -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNIFIED: &str = "\
[2026-12-01T01:47:11.884+0800][0.011s][info][gc,init] CardTable entry size: 512
[2026-12-01T01:47:11.884+0800][0.011s][info][gc     ] Using G1
[2026-12-01T01:47:11.891+0800][0.018s][info ][gc,start    ] GC(0) Pause Young (Normal) (G1 Evacuation Pause)
[2026-12-01T01:47:11.891+0800][0.018s][info ][gc,task     ] GC(0) Using 4 workers of 8 for evacuation
[2026-12-01T01:47:11.891+0800][0.018s][info ][gc,phases   ] GC(0)   Evacuate Collection Set: 1.0ms
[2026-12-01T01:47:11.891+0800][0.018s][info ][gc,heap     ] GC(0) Eden regions: 9->0(7)
[2026-12-01T01:47:11.891+0800][0.018s][info ][gc,heap     ] GC(0) Survivor regions: 0->2(2)
[2026-12-01T01:47:11.891+0800][0.018s][info ][gc,heap     ] GC(0) Old regions: 12->14
[2026-12-01T01:47:11.891+0800][0.018s][info ][gc,metaspace] GC(0) Metaspace: 76K(320K)->76K(320K) NonClass: 72K(192K)->72K(192K)
[2026-12-01T01:47:11.891+0800][0.018s][info ][gc,cpu      ] GC(0) User=0.00s Sys=0.00s Real=0.00s
[2026-12-01T01:47:11.891+0800][0.018s][info ][gc          ] GC(0) Pause Young (Normal) (G1 Evacuation Pause) 9M->1M(192M) 0.531ms
[2026-12-01T01:47:11.891+0800][0.018s][info ][safepoint   ] Safepoint \"G1CollectForAllocation\", Time since last: 7788667 ns, Reaching safepoint: 1292 ns, Cleanup: 1916 ns, At safepoint: 548959 ns, Leaving safepoint: 1250 ns, Total: 553417 ns
[2026-12-01T01:47:16.001+0800][0.031s][info ][gc,start    ] GC(5) Pause Remark
[2026-12-01T01:47:16.001+0800][0.031s][info ][gc          ] GC(5) Pause Remark 103M->20M(22M) 0.208ms
";

    const ZGC: &str = "\
[2026-12-01T01:47:36.614+0800][0.041s][info][gc] Using ZGC
[2026-12-01T01:47:36.614+0800][0.041s][info][gc,start    ] GC(0) Garbage Collection (Allocation Stall)
[2026-12-01T01:47:36.614+0800][0.042s][info][gc,phases   ] GC(0) Pause Mark Start 0.010ms
[2026-12-01T01:47:36.619+0800][0.046s][info][gc,phases   ] GC(0) Pause Relocate Start 0.005ms
[2026-12-01T01:47:36.619+0800][0.047s][info][gc          ] GC(0) Garbage Collection (Allocation Stall) 256M(100%)->46M(18%)
";

    const LEGACY: &str = "\
Java HotSpot(TM) 64-Bit Server VM (25.202-b08) for bsd-amd64 JRE (1.8.0_202-b08)
CommandLine flags: -XX:MaxHeapSize=100663296 -XX:+UseSerialGC
2026-12-01T01:47:40.780-0800: 0.091: [GC (Allocation Failure) 2026-12-01T01:47:40.780-0800: 0.091: [DefNew: 26195K->397K(29504K), 0.0021141 secs] 26195K->397K(95040K), 0.0023228 secs] [Times: user=0.00 sys=0.00, real=0.00 secs]
2026-12-01T01:47:52.585-0800: 12.585: [Full GC (Heap Inspection Initiated GC) 2026-12-01T01:47:52.585-0800: 12.585: [Tenured: 60000K->59000K(87424K), 0.5000000 secs] 86000K->59000K(95040K), [Metaspace: 2000K->2000K(1056512K)], 0.6000000 secs] [Times: user=0.60 sys=0.00, real=0.60 secs]
";

    fn write_tmp(name: &str, body: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("poc11-{name}-{}.log", std::process::id()));
        std::fs::write(&p, body).unwrap();
        p
    }

    #[test]
    fn unified_aggregates_one_cycle_across_lines() {
        let f = write_tmp("unified", UNIFIED);
        let log = parse(&f).unwrap();
        std::fs::remove_file(&f).ok();
        assert_eq!(log.format, LogFormat::Unified);
        assert_eq!(log.collector.as_deref(), Some("G1"));
        assert!(log.events.iter().any(|e| e.id == 0));
        let e0 = log.events.iter().find(|e| e.id == 0).unwrap();
        assert_eq!(e0.kind, GcKind::Young);
        assert_eq!(e0.cause.as_deref(), Some("G1 Evacuation Pause"));
        assert_eq!(e0.heap_before, Some(9 * 1024 * 1024));
        assert_eq!(e0.heap_after, Some(1024 * 1024));
        assert_eq!(e0.heap_capacity, Some(192 * 1024 * 1024));
        assert_eq!(e0.pause_ms, Some(0.531));
        assert_eq!(e0.cpu, Some((0.0, 0.0, 0.0)));
        assert!(e0
            .phases
            .iter()
            .any(|(n, _)| n == "Evacuate Collection Set"));
        assert!(!e0.incomplete);
        // 汇总行与 start 行都要留下出处
        assert!(e0.prov.is_some() && e0.start_prov.is_some());
        assert_eq!(e0.prov.as_ref().unwrap().line, 11);
        // safepoint 单独成表，不混进 GC 事件
        assert_eq!(log.safepoints.len(), 1);
        assert_eq!(log.safepoints[0].op, "G1CollectForAllocation");
        assert_eq!(log.safepoints[0].total_ns, 553417);
        assert_eq!(log.safepoints[0].at_safepoint_ns, 548959);
        // Remark 是独立类别
        assert_eq!(
            log.events.iter().find(|e| e.id == 5).unwrap().kind,
            GcKind::Remark
        );
    }

    #[test]
    fn zgc_cycle_has_heap_change_without_summary_millis() {
        // 关键反例：汇总行没有 `x ms`，如果用「必须有毫秒」当条件，ZGC 会被整体丢弃
        let f = write_tmp("zgc", ZGC);
        let log = parse(&f).unwrap();
        std::fs::remove_file(&f).ok();
        assert_eq!(log.collector.as_deref(), Some("ZGC"));
        let e = log.events.iter().find(|e| e.id == 0).unwrap();
        assert_eq!(e.heap_before, Some(256 * 1024 * 1024));
        assert_eq!(e.heap_after, Some(46 * 1024 * 1024));
        assert_eq!(e.before_pct, Some(100));
        assert_eq!(e.after_pct, Some(18));
        assert_eq!(e.cause.as_deref(), Some("Allocation Stall"));
        assert!(!e.incomplete, "ZGC 汇总行虽无毫秒，仍算完整周期");
        // 停顿时长只能从相位来，且一个周期的多段 STW 要**求和**
        // （0.010 Pause Mark Start + 0.005 Pause Relocate Start）
        assert_eq!(e.pause_ms, Some(0.015));
        assert!(e.phases.iter().any(|(n, _)| n == "Pause Relocate Start"));
    }

    #[test]
    fn legacy_jdk8_parses_pause_generations_and_full_flag() {
        let f = write_tmp("legacy", LEGACY);
        let log = parse(&f).unwrap();
        std::fs::remove_file(&f).ok();
        assert_eq!(log.format, LogFormat::Legacy);
        assert_eq!(log.events.len(), 2, "两个周期都要认出来");
        let young = log.events.iter().find(|e| e.kind == GcKind::Young).unwrap();
        assert_eq!(young.cause.as_deref(), Some("Allocation Failure"));
        // 整次停顿 0.0023228 secs，而不是代内的 0.0021141
        assert_eq!(young.pause_ms, Some(2.3228));
        assert_eq!(young.heap_before, Some(26195 * 1024));
        assert_eq!(young.heap_after, Some(397 * 1024));
        assert_eq!(young.heap_capacity, Some(95040 * 1024));
        assert!(young.generations.iter().any(|(n, ..)| n == "DefNew"));
        let full = log.events.iter().find(|e| e.kind == GcKind::Full).unwrap();
        assert_eq!(full.cause.as_deref(), Some("Heap Inspection Initiated GC"));
        assert!(
            full.pause_ms.unwrap() > 500.0,
            "Full GC 停顿取最后一个 secs"
        );
        assert!(full.generations.iter().any(|(n, ..)| n == "Tenured"));
    }

    #[test]
    fn decor_splitter_tolerates_missing_fields() {
        let (w, u, l, t, m) = split_decor("[0.011s][info][gc     ] Using G1").unwrap();
        assert_eq!(w, None);
        assert_eq!(u, Some(0.011));
        assert_eq!(l, "info");
        assert_eq!(t, "gc");
        assert_eq!(m, "Using G1");
        assert!(split_decor("Java HotSpot(TM) ...").is_none());
    }

    #[test]
    fn classify_covers_all_observed_titles() {
        let cases = [
            (
                "Pause Young (Normal) (G1 Evacuation Pause)",
                GcKind::Young,
                Some("G1 Evacuation Pause"),
            ),
            (
                "Pause Young (Mixed) (G1 Evacuation Pause)",
                GcKind::Mixed,
                Some("G1 Evacuation Pause"),
            ),
            (
                "Pause Young (Allocation Failure)",
                GcKind::Young,
                Some("Allocation Failure"),
            ),
            (
                "Pause Full (G1 Compaction Pause)",
                GcKind::Full,
                Some("G1 Compaction Pause"),
            ),
            ("Pause Remark", GcKind::Remark, None),
            ("Pause Cleanup", GcKind::Cleanup, None),
            ("Concurrent Mark Cycle", GcKind::Concurrent, None),
            (
                "Garbage Collection (Allocation Stall)",
                GcKind::Concurrent,
                Some("Allocation Stall"),
            ),
        ];
        for (title, want, want_cause) in cases {
            let (k, c) = classify(title);
            assert_eq!(k, want, "{title}");
            assert_eq!(c.as_deref(), want_cause, "{title}");
        }
        // 只有暂停类才能进 Pause 统计
        assert!(!GcKind::Concurrent.is_pause());
        assert!(GcKind::Full.is_pause());
    }

    #[test]
    fn real_fixtures_parse_with_events() {
        // 真样本：只要 fixtures 在就必须解析出事件（缺失时跳过而不是假绿）
        let dir = match fixtures_dir() {
            Some(d) => d,
            None => return,
        };
        for name in [
            "g1-churn.log",
            "g1-promote.log",
            "g1-full.log",
            "g1-hum.log",
            "serial-churn.log",
            "parallel-churn.log",
            "zgc-churn.log",
        ] {
            let p = dir.join(name);
            if !p.exists() {
                continue;
            }
            let log = parse(&p).unwrap();
            assert_eq!(log.format, LogFormat::Unified, "{name}");
            assert!(log.collector.is_some(), "{name} 没有 Using 行？");
            assert!(!log.events.is_empty(), "{name} 一个周期都没解析出来");
            let done: Vec<_> = log.events.iter().filter(|e| !e.incomplete).collect();
            assert!(
                done.len() >= 3,
                "{name} 完整周期过少：{} / {}",
                done.len(),
                log.events.len()
            );
            assert!(
                done.iter()
                    .any(|e| e.heap_before.is_some() && e.heap_after.is_some()),
                "{name} 缺 Before/After"
            );
        }
        let j8 = dir.join("jdk8-serial.log");
        if j8.exists() {
            let log = parse(&j8).unwrap();
            assert_eq!(log.format, LogFormat::Legacy);
            assert!(
                log.events.len() > 10,
                "JDK8 样本事件过少：{}",
                log.events.len()
            );
        }
    }

    pub fn fixtures_dir() -> Option<std::path::PathBuf> {
        let here = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/gc");
        here.is_dir().then_some(here)
    }
}
