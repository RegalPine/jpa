//! 第二/第三观测源：JFR 文本转写、`jstack -l` 快照、GC log。
//!
//! 这三份是 §15.3「十项关联数据全部有真实来源」的兑现物，也是 §15.4 策略 S3/S4/S5
//! 的输入。解析刻意只用文本（`jfr print` 的机器可读输出），不引第三方 JFR 解码器——
//! PoC 的结论必须是「换个实现也能得到」的，否则交叉验证退化成自证。

use std::collections::BTreeMap;

// ── 时间基准 ────────────────────────────────────────────────────────────────

/// Howard Hinnant 的 civil→days 算法，避免为了算 epoch 引 chrono。
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// `2026-12-03` + `11:13:23.261` + 时区偏移（秒）→ unix 纳秒。
pub fn wall_to_epoch_ns(date: &str, time: &str, offset_secs: i64) -> Option<u64> {
    let mut dp = date.split('-');
    let (y, mo, d) = match (dp.next(), dp.next(), dp.next()) {
        (Some(y), Some(mo), Some(d)) => (
            y.parse::<i64>().ok()?,
            mo.parse::<i64>().ok()?,
            d.parse::<i64>().ok()?,
        ),
        _ => return None,
    };
    let mut tp = time.split(':');
    let (h, mi, rest) = match (tp.next(), tp.next(), tp.next()) {
        (Some(h), Some(mi), Some(r)) => (h, mi, r),
        _ => return None,
    };
    let (se, frac) = match rest.split_once('.') {
        Some((s, f)) => (s.parse::<i64>().ok()?, f),
        None => (rest.parse::<i64>().ok()?, ""),
    };
    // 全程只在最后一步跨到纳秒，中途混用微秒会把时间戳整体缩小 1000 倍
    let secs: i64 = days_from_civil(y, mo, d) * 86_400
        + h.parse::<i64>().ok()? * 3600
        + mi.parse::<i64>().ok()? * 60
        + se;
    // 小数位数不定：JFR 给 3 位（ms），GC log 给 3 位，补零到 9 位
    let mut f = frac.to_string();
    while f.len() < 9 {
        f.push('0');
    }
    let out = secs * 1_000_000_000 + f[..9].parse::<i64>().ok()? - offset_secs * 1_000_000_000;
    (out >= 0).then_some(out as u64)
}

/// 从 GC log 的首行 `[2026-12-03T11:13:22.937+0800]` 取时区偏移。
/// 这是唯一有依据的换算方式：JFR 文本只给本地墙上时间，不写时区。
pub fn tz_offset_from_gclog(text: &str) -> Option<i64> {
    for line in text.lines() {
        let Some(inner) = line.strip_prefix('[').and_then(|s| s.split(']').next()) else {
            continue;
        };
        let idx = match inner.rfind(['+', '-']) {
            Some(i) if i > 10 => i,
            _ => continue,
        };
        let off = &inner[idx..];
        if off.len() != 5 {
            continue;
        }
        let sign = if off.starts_with('-') { -1 } else { 1 };
        let hh: i64 = off[1..3].parse().ok()?;
        let mm: i64 = off[3..5].parse().ok()?;
        return Some(sign * (hh * 3600 + mm * 60));
    }
    None
}

// ── JFR ─────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct JfrEvent {
    pub kind: String,
    /// 已换算成 unix 纳秒（依赖 GC log 提供的时区偏移）。
    pub start_ns: Option<u64>,
    pub duration_ns: u64,
    pub thread: String,
    pub thread_id: Option<u64>,
    pub monitor_class: Option<String>,
    pub parked_class: Option<String>,
    pub previous_owner: Option<(String, Option<u64>)>,
    pub notifier: Option<(String, Option<u64>)>,
    pub address: Option<u64>,
    pub state: Option<String>,
    pub gc_name: Option<String>,
    pub stack: Vec<String>,
}

impl JfrEvent {
    pub fn end_ns(&self) -> Option<u64> {
        self.start_ns.map(|s| s.saturating_add(self.duration_ns))
    }
}

fn quoted(v: &str) -> Option<String> {
    let mut it = v.splitn(2, '"');
    it.next();
    it.next()
        .and_then(|s| s.split('"').next())
        .map(|s| s.to_string())
}

fn thread_id_of(v: &str) -> Option<u64> {
    v.split("javaThreadId = ")
        .nth(1)
        .and_then(|s| s.split(')').next())
        .and_then(|s| s.trim().parse().ok())
}

/// 兼容两种写法：`1.654ms`（GC 行）与 `33583 ns`（safepoint 行的 `Total:` 后）。
/// 取不到单位一律返回 0 —— 单位不明时宁可丢样本，也不把未知数当成纳秒。
fn parse_duration(v: &str) -> u64 {
    let v = v.trim();
    let end = v
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(v.len());
    let (num, rest) = v.split_at(end);
    if num.is_empty() {
        return 0;
    }
    let unit = rest
        .trim_start()
        .split(|c: char| !(c == 'n' || c == 'u' || c == 'm' || c == 's'))
        .next()
        .unwrap_or("")
        .trim();
    let mul: u64 = match unit {
        "ns" => 1,
        "us" => 1_000,
        "ms" => 1_000_000,
        "s" => 1_000_000_000,
        _ => return 0,
    };
    match num.parse::<f64>() {
        Ok(x) => (x * mul as f64) as u64,
        Err(_) => 0,
    }
}

fn class_only(v: &str) -> String {
    v.split(" (").next().unwrap_or(v).trim().to_string()
}

/// 解析 `jfr print --events ...` 的文本输出。未知字段不报错，只是不建模。
pub fn parse_jfr(text: &str) -> Vec<JfrEvent> {
    let mut out: Vec<JfrEvent> = Vec::new();
    let mut in_stack = false;
    for raw in text.lines() {
        let t = raw.trim();
        if t.ends_with('{') && t.starts_with("jdk.") {
            out.push(JfrEvent {
                kind: t.trim_end_matches(" {").to_string(),
                start_ns: None,
                duration_ns: 0,
                thread: String::new(),
                thread_id: None,
                monitor_class: None,
                parked_class: None,
                previous_owner: None,
                notifier: None,
                address: None,
                state: None,
                gc_name: None,
                stack: Vec::new(),
            });
            in_stack = false;
            continue;
        }
        if t == "}" {
            in_stack = false;
            continue;
        }
        if in_stack {
            if t == "]" {
                in_stack = false;
            } else if !t.is_empty() && !t.starts_with("...") {
                if let Some(ev) = out.last_mut() {
                    ev.stack.push(t.to_string());
                }
            }
            continue;
        }
        if t.starts_with("stackTrace = [") {
            in_stack = true;
            continue;
        }
        let Some(ev) = out.last_mut() else { continue };
        let Some((k, v)) = t.split_once('=') else {
            continue;
        };
        let k = k.trim();
        let v = v.trim();
        match k {
            "startTime" => {
                // "11:13:23.261 (2026-12-03)" —— 先按本地墙上时间暂存，偏移量后由 rebase_jfr 统一换算
                ev.start_ns = parse_local_pair(v);
            }
            "duration" => ev.duration_ns = parse_duration(v),
            "timeout" => {}
            "eventThread" | "sampledThread" | "terminatedThread" => {
                ev.thread = quoted(v).unwrap_or_default();
                ev.thread_id = thread_id_of(v);
            }
            "previousOwner" => ev.previous_owner = quoted(v).map(|n| (n, thread_id_of(v))),
            "notifier" => ev.notifier = quoted(v).map(|n| (n, thread_id_of(v))),
            "monitorClass" => ev.monitor_class = Some(class_only(v)),
            "parkedClass" => {
                if v != "N/A" {
                    ev.parked_class = Some(class_only(v));
                }
            }
            "address" => {
                ev.address = v
                    .strip_prefix("0x")
                    .and_then(|h| u64::from_str_radix(h, 16).ok())
            }
            "state" => ev.state = quoted(v),
            "name" => ev.gc_name = quoted(v),
            _ => {}
        }
    }
    out
}

/// 先按「秒内偏移」暂存，真正的 epoch 换算需要时区，故这里存的是
/// `days*86400 + tod` 的裸值，由 [`rebase_jfr`] 减偏移。
fn parse_local_pair(v: &str) -> Option<u64> {
    let (time, date) = v
        .split_once(" (")
        .map(|(a, b)| (a, b.trim_end_matches(')')))?;
    let days = {
        let mut dp = date.split('-');
        let (y, m, d) = (
            dp.next()?.parse::<i64>().ok()?,
            dp.next()?.parse::<i64>().ok()?,
            dp.next()?.parse::<i64>().ok()?,
        );
        days_from_civil(y, m, d)
    };
    let mut tp = time.split(':');
    let h: i64 = tp.next()?.parse().ok()?;
    let mi: i64 = tp.next()?.parse().ok()?;
    let rest = tp.next()?;
    let (se, frac) = rest.split_once('.').unwrap_or((rest, "0"));
    let se: i64 = se.parse().ok()?;
    let mut f = frac.to_string();
    while f.len() < 9 {
        f.push('0');
    }
    let nanos: i64 = f[..9].parse().ok()?;
    let secs = days * 86_400 + h * 3600 + mi * 60 + se;
    Some((secs as u64) * 1_000_000_000 + nanos as u64)
}

/// 把 [`parse_jfr`] 得到的「本地墙上时间」整体搬到 epoch 轴。
/// 偏移取不到就返回 false —— 宁可让上层显式声明时间轴不可用，
/// 也不得默认 +0（那会把 8 小时当成观测误差）。
pub fn rebase_jfr(events: &mut [JfrEvent], offset_secs: i64) -> bool {
    if offset_secs == 0 {
        return false;
    }
    let delta = (offset_secs as i128) * 1_000_000_000;
    for ev in events.iter_mut() {
        if let Some(s) = ev.start_ns {
            let v = (s as i128) - delta;
            ev.start_ns = if v >= 0 { Some(v as u64) } else { None };
        }
    }
    true
}

// ── jstack -l ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct DumpThread {
    pub name: String,
    /// `#N`，与 JFR 的 `javaThreadId` / OTLP 的 `jpa.tid` 同轴（本夹具已实测一致）。
    pub java_no: Option<u64>,
    pub nid: Option<u64>,
    pub state: Option<String>,
    /// `Locked ownable synchronizers` 段里 `- <0x..> (a 类名)` 的类名。
    pub ownable: Vec<(u64, String)>,
    /// 该段是 `- None`（明确「没持有」）还是整段缺失（`jcmd Thread.print` 就是这样）。
    pub ownable_none: bool,
    pub ownable_section: bool,
    pub frames: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Dump {
    pub label: String,
    pub threads: Vec<DumpThread>,
    /// 全文里有没有 virtual 线程条目（JDK 21 的 `jstack -l` 不列未挂载的虚拟线程）。
    pub mentions_virtual: bool,
}

impl Dump {
    pub fn by_java_no(&self, tid: u64) -> Option<&DumpThread> {
        self.threads.iter().find(|t| t.java_no == Some(tid))
    }
    pub fn by_name(&self, name: &str) -> Option<&DumpThread> {
        self.threads.iter().find(|t| t.name == name)
    }
    /// 快照里出现过的线程名集合。
    pub fn names(&self) -> BTreeMap<&str, &DumpThread> {
        self.threads.iter().map(|t| (t.name.as_str(), t)).collect()
    }
}

/// 解析 `jstack -l` / `jcmd Thread.print` 输出。
/// 两者的关键差异必须能被这份解析器如实反映：后者根本没有
/// `Locked ownable synchronizers` 段（本夹具实测 sections=0），
/// 读出来只能是「ABSENT」，不能读成「没有线程持有锁」。
pub fn parse_dump(label: &str, text: &str) -> Dump {
    let mut d = Dump {
        label: label.to_string(),
        ..Default::default()
    };
    d.mentions_virtual = text.contains("VirtualThread") || text.contains("virtual");
    let mut cur: Option<DumpThread> = None;
    let mut in_ownable = false;
    for line in text.lines() {
        if line.starts_with('"') {
            if let Some(t) = cur.take() {
                d.threads.push(t);
            }
            let name = quoted(line).unwrap_or_default();
            let mut t = DumpThread {
                name,
                ..Default::default()
            };
            for tok in line.split_whitespace() {
                if let Some(rest) = tok.strip_prefix('#') {
                    t.java_no = rest.parse().ok();
                }
                if let Some(rest) = tok.strip_prefix("nid=") {
                    t.nid = u64::from_str_radix(rest.trim_end_matches(' '), 16)
                        .ok()
                        .or_else(|| rest.parse().ok());
                }
            }
            // `"main" #1 [4867]`：中括号里也是 nid（十进制），nid= 是十六进制，二者取其一
            if t.nid.is_none() {
                if let Some(b) = line
                    .split_once('[')
                    .and_then(|(_, r)| r.split_once(']'))
                    .map(|(x, _)| x)
                {
                    t.nid = b.parse().ok();
                }
            }
            cur = Some(t);
            in_ownable = false;
            continue;
        }
        let Some(t) = cur.as_mut() else { continue };
        let ts = line.trim();
        if ts.starts_with("java.lang.Thread.State:") {
            t.state = ts
                .split_once(':')
                .map(|(_, v)| v.trim().split(' ').next().unwrap_or("").to_string());
            in_ownable = false;
            continue;
        }
        if ts.starts_with("Locked ownable synchronizers") {
            in_ownable = true;
            t.ownable_section = true;
            continue;
        }
        if in_ownable {
            if let Some(rest) = ts.strip_prefix("- <") {
                let addr = rest
                    .split('>')
                    .next()
                    .unwrap_or("")
                    .trim_start_matches("0x");
                let cls = rest
                    .split_once("(a ")
                    .map(|(_, c)| c.trim_end_matches(')').to_string())
                    .unwrap_or_default();
                if let Ok(a) = u64::from_str_radix(addr, 16) {
                    t.ownable.push((a, cls));
                }
                continue;
            }
            if ts == "- None" {
                t.ownable_none = true;
                continue;
            }
            if !ts.is_empty() {
                in_ownable = false;
            }
        }
        if let Some(frame) = ts.strip_prefix("at ") {
            t.frames.push(frame.to_string());
        }
    }
    if let Some(t) = cur.take() {
        d.threads.push(t);
    }
    d
}

// ── GC log ──────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct GcLog {
    pub pauses: Vec<(u64, u64, String)>,
    pub lines: usize,
    pub offset_secs: Option<i64>,
    /// 同一文件里出现过多个时区偏移（= 文件被拼接过），时间轴不可信。
    pub offset_mixed: bool,
}

impl GcLog {
    /// 落在 [a,b] 内的 GC 暂停次数——§15.3 的「GC 与 span 时间窗对齐」用得上。
    pub fn pauses_in(&self, a: u64, b: u64) -> usize {
        self.pauses
            .iter()
            .filter(|(t, _, _)| *t >= a && *t <= b)
            .count()
    }
}

/// 解析 `-Xlog:gc*,safepoint` 的文本。只取带可测时长的暂停行，其余行只计数。
/// 时间戳带显式时区后缀（`+0800`），所以上面不需要猜偏移——
/// 这也是本文件敢把 JFR 的本地墙上时间搬到 epoch 轴的唯一依据。
pub fn parse_gclog(text: &str) -> GcLog {
    let mut g = GcLog {
        lines: text.lines().count(),
        offset_secs: tz_offset_from_gclog(text),
        ..Default::default()
    };
    let off = g.offset_secs.unwrap_or(0);
    for line in text.lines() {
        let Some(stamp) = line.strip_prefix('[').and_then(|s| s.split(']').next()) else {
            continue;
        };
        let Some((date, rest)) = stamp.split_once('T') else {
            continue;
        };
        let sign = rest.as_bytes().get(12).copied();
        if !matches!(sign, Some(b'+') | Some(b'-')) {
            continue;
        }
        let (wall, zone) = rest.split_at(12);
        let zone_off = parse_zone(zone);
        let Some(epoch) = wall_to_epoch_ns(date, wall, zone_off) else {
            continue;
        };
        if off != zone_off {
            // 同一份日志里的时区不会变；真变了就是文件被拼过，得让报告知道
            g.offset_mixed = true;
        }
        let tags = &line[stamp.len() + 2..].lines().next().unwrap_or("");
        let tag_list: Vec<&str> = tags.split(']').map(|s| s.trim_start_matches('[')).collect();
        let is_sp = tag_list
            .iter()
            .any(|t| t.split(',').any(|x| x.trim() == "safepoint"));
        let is_gc = tag_list.iter().any(|t| {
            t.split(',')
                .any(|x| x.trim() == "gc" || x.trim().starts_with("gc,"))
        });
        if is_sp {
            let d = line
                .split("Total: ")
                .nth(1)
                .map(parse_duration)
                .unwrap_or(0);
            if d > 0 {
                g.pauses.push((
                    epoch,
                    d,
                    line.split('"').nth(1).unwrap_or("Safepoint").to_string(),
                ));
            }
        } else if is_gc && line.contains("Pause") {
            let d = line
                .rsplit_once(' ')
                .map(|(_, v)| parse_duration(v))
                .unwrap_or(0);
            if d > 0 {
                g.pauses.push((epoch, d, gc_name(line)));
            }
        }
    }
    g
}

fn parse_zone(s: &str) -> i64 {
    let sign = if s.starts_with('-') { -1 } else { 1 };
    let hh: i64 = s[1..3].parse().unwrap_or(0);
    let mm: i64 = s[3..5].parse().unwrap_or(0);
    sign * (hh * 3600 + mm * 60)
}

/// `[info][gc           ] G1 Young Generation...` → 取消息里的世代名，否则记 "GC"。
fn gc_name(line: &str) -> String {
    let msg = line.rsplit(']').next().unwrap_or("").trim();
    msg.split_whitespace().next().unwrap_or("GC").to_string()
}

// ── 汇总入口 ────────────────────────────────────────────────────────────────

#[derive(Debug, Default)]
pub struct Evidence {
    pub jfr: Vec<JfrEvent>,
    pub dumps: Vec<Dump>,
    pub gc: GcLog,
    pub jfr_rebased: bool,
}

impl Evidence {
    /// 任一 JFR 事件线程名 → javaThreadId 的一致性表（用于 §15.4 S2 的身份交叉核对）。
    pub fn jfr_thread_ids(&self) -> BTreeMap<String, u64> {
        let mut m = BTreeMap::new();
        for ev in &self.jfr {
            if !ev.thread.is_empty() {
                if let Some(id) = ev.thread_id {
                    m.insert(ev.thread.clone(), id);
                }
            }
        }
        m
    }

    pub fn events_of(&self, kind: &str) -> Vec<&JfrEvent> {
        self.jfr.iter().filter(|e| e.kind == kind).collect()
    }
}
