//! Thread Dump（`jcmd <pid> Thread.print -l`）→ 统一事件。
//!
//! 语义要点（也是最容易做错的地方）：thread dump 是**快照**，不是发生序列。
//! 所有线程事件的「事件时间」都是同一次 dump 的时刻，且只精确到秒；
//! 线程自己的 `elapsed=9.90s` 是相对 JVM 启动的存活时长，属于**状态量**而非事件时间。
//! 把这两者混成一个数，就会违反 §9.5 第 3 条。

use serde_json::Value;

use crate::model::{
    new_event_id, now_epoch_ms, ClockDomain, DataQuality, EntityRef, EventType, Provenance,
    SourceKind, TimeScale, UnifiedEvent,
};
use crate::source::{text_locator, TextSource};
use crate::timeconv::{parse_iso8601, parse_relative_seconds_ns, timestamp};

pub const FIXTURE: &str = "GD-003";

pub struct ThreadDumpParse {
    pub events: Vec<UnifiedEvent>,
    pub pid: Option<u32>,
    pub dump_wall: Option<String>,
    pub vm_line: Option<String>,
    pub thread_count: usize,
    pub state_counts: Vec<(String, usize)>,
    pub blocked_threads: Vec<String>,
}

/// 线程头行判定：行首是 `"`，有闭合引号，且带 `#N` / `nid=` / `os_prio=` 三者之一。
/// 栈帧行与锁行都缩进，不会误命中。
fn is_thread_header(line: &str) -> bool {
    line.starts_with('"')
        && line[1..].contains('"')
        && (line.contains("\" #") || line.contains("nid=") || line.contains("os_prio="))
}

fn kv(text: &str, key: &str) -> Option<String> {
    let at = text.find(key)?;
    let rest = &text[at + key.len()..];
    let value = rest.split_whitespace().next()?;
    Some(value.trim_end_matches(',').to_string())
}

pub fn parse(source: &TextSource) -> ThreadDumpParse {
    let collected_at = now_epoch_ms();
    let lines = source.lines();
    let mut pid: Option<u32> = None;
    let mut dump_wall = None;
    let mut vm_line = None;
    let mut events = Vec::new();
    let mut state_counts: Vec<(String, usize)> = Vec::new();
    let mut blocked = Vec::new();

    // 先扫头部三行：PID / 日期 / VM 说明
    for (_, _, _, text) in lines.iter().take(4) {
        let t = text.trim();
        if let Some(head) = t.strip_suffix(':') {
            if !t.contains(' ') && head.chars().all(|c| c.is_ascii_digit()) {
                pid = head.parse().ok();
            }
        } else if t.len() >= 19 && t.as_bytes()[4] == b'-' && dump_wall.is_none() {
            dump_wall = Some(t.to_string());
        } else if t.starts_with("Full thread dump") && vm_line.is_none() {
            vm_line = Some(t.to_string());
        }
    }

    let (dump_ns, dump_frac) = dump_wall
        .as_deref()
        .and_then(parse_iso8601)
        .unwrap_or((0, 0));

    // 线程块：从线程头行起，到下一个头行或文件结束。
    // 头行不只是 `"name" #N` 形式——VM Thread / GC Thread / G1 Concurrent 等
    // 原生线程没有 `#N`，但它们带 nid=，且与 JFR eventThread 直接对应，不能漏。
    let starts: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, (_, _, _, text))| is_thread_header(text))
        .map(|(i, _)| i)
        .collect();

    for (slot, idx) in starts.iter().enumerate() {
        let (line_no, byte_start, _, header) = &lines[*idx];
        let end_idx = starts.get(slot + 1).copied().unwrap_or(lines.len());
        // 块尾字节：到下一块起始行之前的换行处
        let byte_end = if end_idx < lines.len() {
            lines[end_idx].1
        } else {
            source.bytes.len()
        };

        let name = header
            .trim_start_matches('"')
            .split('"')
            .next()
            .unwrap_or("")
            .to_string();
        let java_id = header.find("\" #").and_then(|p| {
            let rest = &header[p + 3..];
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<u64>().ok()
        });
        let bracket_nid = header
            .split_whitespace()
            .nth(2)
            .and_then(|t| t.strip_prefix('['))
            .and_then(|t| t.strip_suffix(']'))
            .map(str::to_string);
        let nid = kv(header, "nid=").or(bracket_nid.clone());
        let tid = kv(header, "tid=").or_else(|| kv(header, "tid=0x"));
        let daemon = header.contains("daemon");
        let prio = kv(header, "prio=").unwrap_or_default();
        let cpu_ms = kv(header, "cpu=").and_then(|v| v.strip_suffix("ms").map(str::to_string));
        let elapsed = kv(header, "elapsed=").and_then(|v| v.strip_suffix('s').map(str::to_string));
        let state_desc = header
            .split(']')
            .next_back()
            .map(str::trim)
            .unwrap_or_default()
            .trim_start_matches("tid=")
            .to_string();

        let mut java_state = String::new();
        let mut frames: Vec<String> = Vec::new();
        let mut locks: Vec<String> = Vec::new();
        for (_, _, _, body) in lines.iter().take(end_idx).skip(idx + 1) {
            let t = body.trim();
            if let Some(st) = t.strip_prefix("java.lang.Thread.State:") {
                java_state = st.trim().to_string();
            } else if let Some(at) = t.strip_prefix("at ") {
                frames.push(at.to_string());
            } else if t.starts_with("- ")
                && (t.contains("locked") || t.contains("waiting to lock") || t.contains("held by"))
            {
                locks.push(t.to_string());
            }
        }

        // 线程没有 Java 状态时（GC / G1 / VM / Signal 等 native 线程无 `java.lang.Thread.State` 行）：
        // 必须给一个**语义明确**的档位，不能回退到拿表头首 token 当状态（会产出 `"GC` 这类假状态）。
        let state_key = java_state
            .split(' ')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("NO_JAVA_STATE")
            .to_string();
        match state_counts.iter_mut().find(|(k, _)| *k == state_key) {
            Some((_, n)) => *n += 1,
            None => state_counts.push((state_key.clone(), 1)),
        }
        let is_blocked =
            state_key == "BLOCKED" || locks.iter().any(|l| l.contains("waiting to lock"));
        if is_blocked {
            blocked.push(name.clone());
        }

        let subject = EntityRef {
            kind: "THREAD",
            key: {
                let mut k = format!("thread:{name}");
                if let Some(id) = java_id {
                    k.push_str(&format!(";jtid={id}"));
                }
                if let Some(n) = &nid {
                    k.push_str(&format!(";ntid={n}"));
                }
                k
            },
            method: "THREAD_DUMP_HEADER",
        };

        let mut payload = serde_json::json!({
            "thread_name": name,
            "java_thread_id": java_id,
            "nid": nid,
            "tid": tid,
            "daemon": daemon,
            "priority": prio,
            "os_state": state_desc,
            "java_state": java_state,
            "frame_count": frames.len(),
            "top_frame": frames.first().cloned().unwrap_or_default(),
            "frames": frames.iter().take(8).cloned().collect::<Vec<_>>(),
            "locks": locks,
            "snapshot": true,
        });
        if let Some(c) = cpu_ms {
            payload["cpu_ms"] = Value::String(c);
        }
        if let Some(e) = elapsed {
            if let Some(ns) = e.parse::<f64>().ok().map(|v| (v * 1e9).round() as i64) {
                payload["elapsed_since_jvm_start_ns"] = Value::Number(ns.into());
            }
        }
        if let Some(p) = pid {
            payload["pid"] = Value::Number(p.into());
        }

        let notes = vec![
            "快照语义：本事件的时间是 dump 时刻，不是线程进入该状态的时刻".to_string(),
            format!("dump 墙钟打印精度只到 1 s（小数位 {dump_frac}），与 JFR/GC 日志比较时不可判定亚秒级先后"),
            "PID 来自 dump 首部独立行，非每条线程自带".to_string(),
            "首部时间戳无时区标记，按本机 +08:00 解释（与 GD-001/GD-002 同域）；若按 UTC 解释将整体偏 8 h".to_string(),
        ];

        events.push(UnifiedEvent {
            event_id: new_event_id(),
            event_type: EventType::ThreadEvent,
            source: text_locator(
                source,
                SourceKind::ThreadDump,
                FIXTURE,
                *line_no,
                *byte_start,
                byte_end,
            ),
            timestamp: timestamp(
                dump_wall.clone().unwrap_or_default(),
                dump_ns,
                false,
                TimeScale::EpochMillis,
                ClockDomain::SystemWallclock,
                if dump_frac == 0 {
                    1_000_000_000
                } else {
                    10i64
                        .pow(9u32.saturating_sub(dump_frac.min(9) as u32))
                        .max(1)
                },
                1_000_000_000,
                collected_at,
                crate::model::ComparableState::Indeterminate,
            ),
            subject: Some(subject),
            payload,
            quality: DataQuality {
                state: if java_state.is_empty() {
                    "OBSERVED"
                } else {
                    "VERIFIED"
                },
                completeness: if frames.is_empty() { 0.7 } else { 1.0 },
                notes,
            },
            provenance: Provenance {
                producer: "jcmd <pid> Thread.print -l (JDK 21.0.2)".to_string(),
                schema_version: "HotSpot-ThreadPrint-21".to_string(),
                parser: "poc-06/threaddump.rs 自研分块解析".to_string(),
                origin: "GOLDEN_FIXTURE",
                observed_at_epoch_ms: collected_at,
            },
            jvm_instance_id: None,
        });
    }

    state_counts.sort_by_key(|entry| std::cmp::Reverse(entry.1));
    ThreadDumpParse {
        events,
        pid,
        dump_wall,
        vm_line,
        thread_count: starts.len(),
        state_counts,
        blocked_threads: blocked,
    }
}

/// 相对秒数解析复用（给 main.rs 的 elapsed 交叉验证用）。
#[allow(dead_code)]
pub fn relative_ns(text: &str) -> Option<i64> {
    parse_relative_seconds_ns(text)
}
