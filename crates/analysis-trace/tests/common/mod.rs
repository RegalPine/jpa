//! 最小 OTLP/JSON、jstack 文本与 groundtruth 读取器（**仅测试用**，不是解析器的替身）。
//!
//! # 为什么测试里要自带读取器
//!
//! 架构守护（`application/tests/architecture_guard.rs`）禁止 `analysis-*` →
//! `parser-*` 的依赖，而 Stage 5 的验收要求把 GD-P25 的 §15.5 五通过条件**逐数字**
//! 对账。端到端链路（`parser-otel → data-access → domain`）的验证在
//! `parser-otel/tests/real_dump.rs` 里做；本文件要验证的是**纯关联语义**，因此按
//! golden 头注释明的口径把 JSON 直接投影成 domain 对象——与
//! `crates/analysis-thread/tests/common/mod.rs` 同一先例。
//!
//! # 这不是重复实现 parser-otel
//!
//! 这里只承认关联需要的四类信息：`(traceId, spanId, parentSpanId)` 的 hex 原文、
//! `jpa.*` 属性、`events[].timeUnixNano`、`kind`。**不做**格式识别（protobuf vs
//! JSON）、不做 id_style 分档、不做 unknown field 计数、不做上限护栏——那些是
//! `parser-otel` 的职责并有自己的用例集（GD-P25 结构面 22 项逐数）。
//!
//! 期望值不写在本文件里：本文件只产**实测值**，期望值是 golden 表里人工核对后写死
//! 的字面量（R-23 / PD-24 的同源自证禁令）。

#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jpa_domain::ids::ThreadId as EntityThreadId;
use jpa_domain::kernel::{SpanId, TraceId};
use jpa_domain::thread::{Thread as ThreadEntity, ThreadId as LogicalThreadId, ThreadType};
use jpa_domain::trace::{ParentRelation, ParentState, Span, SpanEvent, SpanIdentity, SpanKind};
use jpa_kernel::{ClockDomainId, JvmInstanceId, RawUnit, TimeScale, Timestamp};
use serde_json::Value;

/// workspace 根（与 `analysis-thread/tests/deadlock.rs` 同法）。
pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("workspace 根")
}

/// GD-P25 的入库夹具（OTLP/JSON 1.1）。
pub fn gd_p25_otlp() -> PathBuf {
    root().join("tests/fixtures/trace/GD-P25-jdk21-otlp-json-spans/raw/otlp-trace.json")
}

/// GD-P20 合成件（hex id + 官方语义约定属性名，ghost-thread 负样本的载体）。
pub fn gd_p20_otlp() -> PathBuf {
    root().join("tests/fixtures/trace/GD-P20-synthetic-otlp-spans.json")
}

/// POC-12 的两份 `jstack -l` 快照（golden 的 `jstack_l_1 / jstack_l_2`）。
pub fn jstack_snapshot(which: u8) -> PathBuf {
    root().join(format!(
        "poc/poc-12-trace/fixtures/threaddump/jstack-l-{which}.txt"
    ))
}

/// POC-12 的 `jcmd Thread.print` 快照（golden 的 `jcmd_print_1 / jcmd_print_2`）。
///
/// 单独一个读取器是为了钉住 R-31：同一 JVM、同一时刻，`jcmd` 的 ownable 段恒为 0
/// 而 `jstack -l` 有 2 条。「读不到」是来源能力差异，不是「没有持有」。
pub fn jcmd_snapshot(which: u8) -> PathBuf {
    root().join(format!(
        "poc/poc-12-trace/fixtures/threaddump/jcmd-print-{which}.txt"
    ))
}

/// POC-12 的真值侧（`pool_reuse` 负样本声明 + 故意丢弃的父 Span）。
pub fn groundtruth() -> PathBuf {
    root().join("poc/poc-12-trace/fixtures/otlp/groundtruth.json")
}

pub fn read_json(path: &Path) -> Value {
    let text =
        std::fs::read_to_string(path).unwrap_or_else(|e| panic!("读不到 {}：{e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{} 不是合法 JSON：{e}", path.display()))
}

pub fn read_text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("读不到 {}：{e}", path.display()))
}

/// `Timestamp` 直接落在纳秒原始值上，钟域与 POC 同取宿主墙钟。
pub fn ns(value: i64) -> Timestamp {
    Timestamp::from_raw(
        value,
        RawUnit::Nanosecond,
        ClockDomainId::host_wall_clock(),
        TimeScale::UnixTime,
    )
}

// --------------------------------------------------------------------------------------
// OTLP/JSON → domain Span
// --------------------------------------------------------------------------------------

/// base64 → 小写 hex（只在 `id_to_hex` 认不出 hex 时走这条）。
///
/// 只认标准字母表并拒绝长度非法——与 `parser-otel::json::base64_decode` 同判据。
fn base64_to_hex(input: &str) -> Option<String> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut acc: u32 = 0;
    let mut bits = 0u32;
    let mut bytes = Vec::new();
    for byte in input.bytes() {
        if byte == b'=' {
            break;
        }
        let value = ALPHABET.iter().position(|&c| c == byte)? as u32;
        acc = (acc << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((acc >> bits) as u8);
        }
    }
    if bytes.is_empty() {
        return None;
    }
    Some(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// OTLP/JSON 的 id → 小写 hex，**hex 优先、再试 base64**。
///
/// 与 `tests/fixtures/scripts/otlp-census.py::_json_id` 逐字同口径：OTLP/JSON 规范
/// 写的是 base64（GD-P25~GD-P29 三件都是），而 GD-P20 合成件手写的是 hex。只支持
/// 一种会把另一件读成 0 条 Span——那是一个看起来像通过的失败。
///
/// 歧义（既是合法 hex 又解码成同长度的 base64）在本批夹具里实测为 0 条，故「先 hex」
/// 不会改变 GD-P25 的读数；`gd_p25_ids_are_base64_not_hex` 钉住这一事实。
fn id_to_hex(raw: &str, size: usize) -> Option<String> {
    if raw.len() == size * 2 && raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Some(raw.to_ascii_lowercase());
    }
    base64_to_hex(raw).filter(|hex| hex.len() == size * 2)
}

fn as_i64(value: &Value) -> Option<i64> {
    match value {
        Value::String(text) => text.parse().ok(),
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_u64().and_then(|v| i64::try_from(v).ok())),
        _ => None,
    }
}

/// AnyValue → 字符串（属性值在 OTLP 里是 tagged union，不是裸量）。
///
/// `intValue` 保持十进制原文：`jpa.tid` 的取值正是靠它反查 `#N`。布尔与空值也各自
/// 留痕，不用 `null`——`null` 与「属性不存在」在关联判据里是两件事。
fn any_value_to_text(value: &Value) -> Option<String> {
    let union = value.get("value").unwrap_or(value);
    for key in ["stringValue", "bytesValue"] {
        if let Some(text) = union.get(key).and_then(Value::as_str) {
            return Some(text.to_string());
        }
    }
    if let Some(number) = union.get("intValue").and_then(as_i64) {
        return Some(number.to_string());
    }
    if let Some(bool) = union.get("boolValue").and_then(Value::as_bool) {
        return Some(bool.to_string());
    }
    if union.get("doubleValue").is_some() {
        return Some(
            union["doubleValue"]
                .as_f64()
                .map(|v| v.to_string())
                .unwrap_or_else(|| "unknown-double".to_string()),
        );
    }
    None
}

fn attributes_of(node: &Value) -> Vec<(String, String)> {
    node.get("attributes")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let key = item.get("key")?.as_str()?.to_string();
                    let value = item.get("value").and_then(any_value_to_text)?;
                    Some((key, value))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn kind_of(raw: Option<&str>) -> SpanKind {
    match raw {
        Some("SPAN_KIND_SERVER") => SpanKind::Server,
        Some("SPAN_KIND_CLIENT") => SpanKind::Client,
        Some("SPAN_KIND_PRODUCER") => SpanKind::Producer,
        Some("SPAN_KIND_CONSUMER") => SpanKind::Consumer,
        _ => SpanKind::Internal,
    }
}

/// 把 OTLP/JSON 的一批 Span 投影成 domain `Span`。
///
/// 顺序保持文件顺序（POC-12 按数组序枚举，计数才可比）。`identity` 用 hex 原文，
/// 因为 golden 的 `orphan_parent_pairs` 与 groundtruth 的 `span_id` 都是 hex。
pub fn otlp_spans(document: &Value) -> Vec<Span> {
    let mut spans = Vec::new();
    for rs in document
        .get("resourceSpans")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let service = rs
            .get("resource")
            .and_then(|r| r.get("attributes"))
            .and_then(|a| {
                a.as_array()?.iter().find_map(|item| {
                    (item.get("key")?.as_str()? == "service.name")
                        .then(|| any_value_to_text(item.get("value")?))
                        .flatten()
                })
            });
        for ss in rs
            .get("scopeSpans")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            for raw in ss
                .get("spans")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let Some(trace_raw) = raw.get("traceId").and_then(Value::as_str) else {
                    continue;
                };
                let Some(span_raw) = raw.get("spanId").and_then(Value::as_str) else {
                    continue;
                };
                let (Some(trace_hex), Some(span_hex)) =
                    (id_to_hex(trace_raw, 16), id_to_hex(span_raw, 8))
                else {
                    continue;
                };
                let start = raw
                    .get("startTimeUnixNano")
                    .and_then(as_i64)
                    .unwrap_or_default();
                let mut span = Span::new(
                    SpanId::new(),
                    TraceId::new(),
                    ns(start),
                    kind_of(raw.get("kind").and_then(Value::as_str)),
                );
                span.identity =
                    SpanIdentity::new(trace_hex.clone(), span_hex.clone(), span.span_id);
                span.span_name = raw.get("name").and_then(Value::as_str).map(str::to_string);
                span.end_time = raw.get("endTimeUnixNano").and_then(as_i64).map(ns);
                span.span_attributes = attributes_of(raw);
                span.service_name = service.clone();
                match raw.get("parentSpanId").and_then(Value::as_str) {
                    None => span.parent = ParentRelation::root(),
                    Some(parent) => {
                        let parent_hex = id_to_hex(parent, 8).unwrap_or_default();
                        span.parent = ParentRelation {
                            state: ParentState::ParentPresent,
                            parent_internal_id: None,
                            parent_span_id_raw: Some(parent_hex),
                            // OTLP 的 parentSpanId 恒指同一 traceId，因此父键用自身 trace。
                            parent_trace_id_raw: Some(trace_hex.clone()),
                        };
                    }
                }
                for event in raw
                    .get("events")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let at = event
                        .get("timeUnixNano")
                        .and_then(as_i64)
                        .unwrap_or_default();
                    let mut item = SpanEvent::new(
                        format!("{span_hex}:{}", span.events.len()),
                        span.span_id,
                        event
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default(),
                        ns(at),
                    );
                    item.attributes = attributes_of(event);
                    span.events.push(item);
                }
                spans.push(span);
            }
        }
    }
    spans
}

// --------------------------------------------------------------------------------------
// jstack -l → domain Thread
// --------------------------------------------------------------------------------------

/// 解析 `jstack -l` 的线程头，产出「名字 ↔ `#N`」两侧都能查的实体表。
///
/// 只认**带 `#N` 的线程头行**与名字非空者。两个排除项都不是偷懒：
///
/// - 名字里带 `#` 而无 `#javaThreadId` 令牌的行（`"GC Thread#7"`、`"G1 Conc#1"`、
///   `"VM Thread"`）是 JVM 内部线程，它们**参与头计数**（见
///   [`jstack_header_names`]）但没有可交叉核对的线程号；
/// - 名字空者不入索引（空名是虚拟线程匿名命名，`jstack -l` 根本不列它）。
///
/// 与 POC-12 `evidence::parse_dump` 的差别只在「是否要求 `#N`」：那一层要的是线程
/// 清单，本层要的是能做 name↔tid 双向查的**关联索引**，因此 `golden_trace.rs` 里
/// 两者的条数本来就该不同（49 vs 34）。
pub fn jstack_threads(text: &str, jvm: &JvmInstanceId) -> Vec<ThreadEntity> {
    let mut out = Vec::new();
    for line in text.lines() {
        if !line.starts_with('"') {
            continue;
        }
        let Some(name) = quoted(line) else { continue };
        if name.is_empty() {
            continue;
        }
        let Some(number) = thread_number(line) else {
            continue;
        };
        let mut entity = ThreadEntity::new(
            EntityThreadId::from_uuid(jpa_kernel::Uuid::from_u128(fnv128("thread", &name))),
            LogicalThreadId {
                jvm_instance_id: *jvm,
                jvm_thread_id: number,
                thread_type: if name.contains("Virtual") {
                    ThreadType::Virtual
                } else {
                    ThreadType::Platform
                },
                native_thread_id: None,
            },
        );
        entity.thread_name = Some(name);
        out.push(entity);
    }
    out
}

/// 两份快照合并成一份索引（POC-12 的 `dump_index()` 同样是两源的并集：线程可能在
/// 两份之间结束，只读一份会把「快照未覆盖」误算成「不可关联」）。
pub fn jstack_threads_both() -> Vec<ThreadEntity> {
    let jvm = JvmInstanceId::new();
    let mut out = jstack_threads(&read_text(&jstack_snapshot(1)), &jvm);
    out.extend(jstack_threads(&read_text(&jstack_snapshot(2)), &jvm));
    out
}

/// 线程头名字清单（POC-12 `threads=` 的口径：以 `"` 开头即一条，不要求带 `#N`）。
pub fn jstack_header_names(text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| line.starts_with('"'))
        .filter_map(quoted)
        .filter(|name| !name.is_empty())
        .collect()
}

/// 带 `#javaThreadId` 的线程头名字集合（可参与 tid 交叉核对的那一批）。
pub fn jstack_indexable_names(text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| line.starts_with('"') && thread_number(line).is_some())
        .filter_map(quoted)
        .collect()
}

/// `"name" #N …` 里的 `#N`。只认**独立成词**的 `#数字`：`"GC Thread#7"` 的 `#` 属于
/// 名字本身，不能当线程号用（当成线程号就是把 GC 线程读成可关联对象）。
fn thread_number(line: &str) -> Option<u64> {
    line.split_whitespace().find_map(|token| {
        token
            .strip_prefix('#')
            .and_then(|rest| rest.parse::<u64>().ok())
    })
}

/// `Locked ownable synchronizers` 段的**存在**条数（golden 的 `ownable_sections`）。
///
/// 与 [`ownable_entries`] 是两个量：jcmd 那份是「段存在 0 条 / 持有 0 条」，
/// 只能读成 ABSENT（R-31），不能读成「没有线程持有锁」。
pub fn ownable_section_count(text: &str) -> usize {
    text.lines()
        .filter(|line| line.trim().starts_with("Locked ownable synchronizers"))
        .count()
}

/// `Locked ownable synchronizers:` 段下 `- <0x…> (a …)` 的条目数（非 `- None` 者）。
///
/// 必须**按段取**：`- locked <0x…>` 是 monitor 持有、`- waiting on <0x…>` 是等待，
/// 两者在两份快照里各有 8 条；把它们算进 ownable 会得到 16 而不是 golden 的 2。
/// 判据与 POC-12 `evidence::parse_dump` 逐字同：段头开启、遇非 `- <0x` 且非
/// `- None` 的行即关闭。
pub fn ownable_entries(text: &str) -> usize {
    let mut in_section = false;
    let mut count = 0usize;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("Locked ownable synchronizers") {
            in_section = true;
            continue;
        }
        if !in_section {
            continue;
        }
        if trimmed.starts_with("- <0x") {
            count += 1;
        } else if trimmed != "- None" && !trimmed.is_empty() {
            in_section = false;
        }
    }
    count
}

fn quoted(line: &str) -> Option<String> {
    let rest = line.get(1..)?;
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

/// 名字 → 稳定实体身份。FNV-1a 而不是随机 UUID：同一线程名在两份快照里必须指回同
/// 一个 `ThreadId`，否则「按内容定位」只是注释里的一句话。
fn fnv128(tag: &str, value: &str) -> u128 {
    const PRIME: u128 = 0x0000_0100_0000_0000_0000_0000_0000_01b3;
    let mut hash: u128 = 0xcbf2_9ce4_8422_2325_86c4_291c_c542_8afa;
    for byte in tag
        .bytes()
        .chain(std::iter::once(b':'))
        .chain(value.bytes())
    {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    hash
}

// --------------------------------------------------------------------------------------
// groundtruth → 负样本声明
// --------------------------------------------------------------------------------------

/// 一条池复用负样本（`worker` 先后服务 `trace_a` / `trace_b`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GtPoolReuse {
    /// 样本标识
    pub key: String,
    /// 被复用的 worker 线程名
    pub worker: String,
    /// 先到请求的 traceId hex
    pub trace_a: String,
    /// 后到请求的 traceId hex
    pub trace_b: String,
}

/// 真值侧声明的负样本清单。只认 `category == "pool_reuse_case"`。
pub fn pool_reuse_cases(document: &Value) -> Vec<GtPoolReuse> {
    payload_cases(
        document,
        "pool_reuse_case",
        &["key", "worker", "trace_a", "trace_b"],
    )
    .into_iter()
    .map(|mut row| GtPoolReuse {
        key: row.remove("key").unwrap_or_default(),
        worker: row.remove("worker").unwrap_or_default(),
        trace_a: row.remove("trace_a").unwrap_or_default(),
        trace_b: row.remove("trace_b").unwrap_or_default(),
    })
    .collect()
}

/// 真值侧故意丢弃的父 Span id（C5 的「不许补齐」对照集）。
pub fn dropped_span_ids(document: &Value) -> Vec<String> {
    document
        .get("dropped_span_ids")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// `category` 分派的通用取法（未知类别一律忽略而不是 panic：真值格式在 P7 还会加
/// 类别，测试侧不该因为多一类就崩）。
fn payload_cases(document: &Value, category: &str, keys: &[&str]) -> Vec<BTreeMap<String, String>> {
    document
        .get("records")
        .and_then(Value::as_array)
        .map(|records| {
            records
                .iter()
                .filter(|rec| {
                    rec.get("category")
                        .and_then(Value::as_str)
                        .is_some_and(|c| c == category)
                })
                .map(|rec| {
                    let mut row = BTreeMap::new();
                    for key in keys {
                        let value = rec
                            .get("payload")
                            .and_then(|p| p.get(*key))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        row.insert((*key).to_string(), value);
                    }
                    row
                })
                .collect()
        })
        .unwrap_or_default()
}
