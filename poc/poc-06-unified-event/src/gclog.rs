//! GC Log（JDK 统一日志格式）→ 统一事件。
//!
//! 这一路最有价值的不是事件本身，而是**双时间轴**：每行同时带墙钟
//! `[2026-11-28T22:28:54.610+0800]` 与 JVM 单调 `[0.003s]`。
//! 二者之差即 JVM 启动时刻的估计值；本轮真实统计它在整个日志里的漂移量，
//! 用来给「单调→墙钟映射」定不确定度（§9.4 的「精度」「时间不确定性」两项）。

use serde_json::Value;

use crate::model::{
    new_event_id, now_epoch_ms, ClockDomain, DataQuality, EntityRef, EventType, Provenance,
    SourceKind, TimeScale, UnifiedEvent,
};
use crate::source::{text_locator, TextSource};
use crate::timeconv::{parse_iso8601, parse_relative_seconds_ns, timestamp};

/// GD-002 使用的 fixture id（JPA-08-004 Golden Dataset 编号）。
pub const FIXTURE: &str = "GD-002";

struct Decorated<'a> {
    wall: &'a str,
    uptime: &'a str,
    level: &'a str,
    tags: &'a str,
    message: &'a str,
}

/// 解析 `[墙钟][单调][级别][tags ] 正文`。装饰器顺序固定但宽度会被填充。
fn parse_line(line: &str) -> Option<Decorated<'_>> {
    let mut rest = line;
    let mut fields: Vec<&str> = Vec::with_capacity(4);
    while let Some(stripped) = rest.strip_prefix('[') {
        let at = stripped.find(']')?;
        fields.push(&stripped[..at]);
        rest = &stripped[at + 1..];
    }
    if fields.len() < 4 {
        return None;
    }
    Some(Decorated {
        wall: fields[0],
        uptime: fields[1],
        level: fields[2].trim(),
        tags: fields[3].trim(),
        message: rest.trim(),
    })
}

fn gc_id(message: &str) -> Option<u64> {
    let at = message.find("GC(")?;
    // "GC(" 占 3 个字符，数字从 at+3 起（写成 at+4 会把 GC(12) 误读成 2）
    let digits = message[at + 3..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>();
    digits.parse().ok()
}

/// 提取 `96M->10M(192M)` 这类堆变化。
fn heap_change(message: &str) -> Option<Value> {
    let at = message.find("M->")?;
    let before: u64 = message[..at]
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .chars()
        .rev()
        .collect::<String>()
        .parse()
        .ok()?;
    let tail = &message[at + 3..];
    let after: u64 = tail
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .ok()?;
    let total = tail.find('(').and_then(|p| {
        tail[p + 1..]
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse::<u64>()
            .ok()
    });
    let mut v = serde_json::json!({ "before_mb": before, "after_mb": after });
    if let Some(t) = total {
        v["total_mb"] = Value::Number(t.into());
    }
    Some(v)
}

/// 取行尾时长：`… Set: 0.0ms` / `… Total: 37833 ns`。
fn tail_duration_ns(message: &str) -> Option<i64> {
    let token = message.split_whitespace().last()?;
    let (digits, unit_ns) = token
        .strip_suffix("ms")
        .map(|d| (d, 1_000_000i64))
        .or_else(|| token.strip_suffix("ns").map(|d| (d, 1)))
        .or_else(|| token.strip_suffix("us").map(|d| (d, 1_000)))?;
    let value: f64 = digits.trim_start_matches('(').parse().ok()?;
    Some((value * unit_ns as f64).round() as i64)
}

pub struct GcLogParse {
    pub events: Vec<UnifiedEvent>,
    pub line_count: usize,
    pub undecorated_lines: usize,
    /// (墙钟 - 单调) 的 min/max，单位 epoch ns；用于给映射定不确定度
    pub anchor_min_ns: Option<i64>,
    pub anchor_max_ns: Option<i64>,
}

pub fn parse(source: &TextSource) -> GcLogParse {
    let collected_at = now_epoch_ms();
    let lines = source.lines();
    let mut events = Vec::new();
    let mut undecorated = 0usize;
    let mut anchor_min: Option<i64> = None;
    let mut anchor_max: Option<i64> = None;

    for (line_no, byte_start, byte_end, text) in &lines {
        let Some(d) = parse_line(text) else {
            undecorated += 1;
            continue;
        };
        let Some((wall_ns, frac)) = parse_iso8601(d.wall) else {
            undecorated += 1;
            continue;
        };
        let uptime_ns = parse_relative_seconds_ns(d.uptime).unwrap_or(0);
        // 墙钟精度 = 自报小数位（+0800 格式给到 ms）；单调侧给到 ns 字面但打印 3 位小数
        let precision_ns = 10i64.pow(9u32.saturating_sub(frac.min(9) as u32)).max(1);
        let lo = wall_ns - uptime_ns;
        anchor_min = Some(anchor_min.map_or(lo, |v: i64| v.min(lo)));
        anchor_max = Some(anchor_max.map_or(lo, |v: i64| v.max(lo)));

        let event_type = if d.tags == "safepoint" {
            EventType::JvmInternalEvent
        } else {
            EventType::GcEvent
        };
        let id = gc_id(d.message);
        let subject = id.map(|n| EntityRef {
            kind: "GC_CYCLE",
            key: format!("gc:{n}"),
            method: "GC_LOG_DECORATED_ID",
        });

        let mut payload = serde_json::json!({
            "tags": d.tags,
            "level": d.level,
            "uptime_ns": uptime_ns,
            "message": d.message,
        });
        if let Some(h) = heap_change(d.message) {
            payload["heap"] = h;
        }
        if let Some(dn) = tail_duration_ns(d.message) {
            payload["duration_ns"] = Value::Number(dn.into());
        }
        // safepoint 行的 "Total: 37833 ns"
        if let Some(at) = d.message.find("Total:") {
            if let Some(v) = tail_duration_ns(&d.message[at + 6..]) {
                payload["safepoint_total_ns"] = Value::Number(v.into());
            }
            if let Some(q) = d.message.find('"') {
                if let Some(r) = d.message[q + 1..].find('"') {
                    payload["safepoint_op"] =
                        Value::String(d.message[q + 1..q + 1 + r].to_string());
                }
            }
        }

        let has_subject = subject.is_some();
        events.push(UnifiedEvent {
            event_id: new_event_id(),
            event_type,
            source: text_locator(source, SourceKind::GcLog, FIXTURE, *line_no, *byte_start, *byte_end),
            timestamp: timestamp(
                d.wall.to_string(),
                wall_ns,
                frac >= 3,
                TimeScale::EpochMillis,
                ClockDomain::CollectorWallclock,
                precision_ns,
                precision_ns,
                collected_at,
                crate::model::ComparableState::Direct,
            ),
            subject,
            payload,
            quality: DataQuality {
                state: "VERIFIED",
                completeness: if has_subject { 1.0 } else { 0.8 },
                notes: vec![
                    "GC 日志带墙钟与 JVM 单调双时间轴，此处以墙钟为事件时间，单调值进 payload.uptime_ns".to_string(),
                ],
            },
            provenance: Provenance {
                producer: "jdk-unified-logging (-Xlog:gc*,gc+age=trace,safepoint)".to_string(),
                schema_version: "JDK21-UnifiedLogging".to_string(),
                parser: "poc-06/gclog.rs 自研装饰器解析".to_string(),
                origin: "GOLDEN_FIXTURE",
                observed_at_epoch_ms: collected_at,
            },
            jvm_instance_id: None,
        });
    }

    GcLogParse {
        events,
        line_count: lines.len(),
        undecorated_lines: undecorated,
        anchor_min_ns: anchor_min,
        anchor_max_ns: anchor_max,
    }
}
