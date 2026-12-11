//! 事件流解码与事件级抽取（§6.2 第 5、8、9、10 项）。
//!
//! 权威依据：`jdk.jfr.internal.consumer.ChunkParser.readEvent()` +
//! `EventParser.parse()`。逐条照抄的语义：
//!
//! ```text
//! while (position < chunkEnd):
//!   pos = position
//!   size = readLong()            // 0 ⇒ "Event can't have zero size"，无法推进
//!   typeId = readLong()
//!   typeId == 0 → metadata 事件（跳过）
//!   typeId == 1 → in-stream checkpoint（跳过；池已由 fillConstantPools 建好）
//!   其它且无 EventParser → "Unknown event type N"（跳过，但必须计数）
//!   EventParser.parse:
//!     startTicks = readLong()
//!     if hasDuration: durationTicks = readLong()   // startIndex = 2，否则 1
//!     按 fields[startIndex..] 逐个解析 payload      // startTime/duration 不在 payload 里
//!   position = pos + size        // 参考实现按 size 前进，不校验 consumed == size
//! ```
//!
//! 四条本模块的硬约束：
//! 1. **不支持的事件不得静默丢弃**（`JPA-09-001` §18）：未知 type id、非事件类型、
//!    解码失败三类各自计数并保留 `(type_id, 偏移, 原因)`，绝不混入「已解析事件」。
//! 2. **单事件失败不终止全流**：失败后仍按声明 `size` 重同步，只把该事件标为
//!    `Failed`，后续事件继续（这是自研解码器相对「一处报错全文件不可读」的底线）。
//! 3. 头字段 `startTime`/`duration` 的值来自事件头的 tick，**不在 payload 里**；
//!    因此 `Event::values` 从 `payload_start_index()` 开始，与 Java 的
//!    `startIndex = hasDuration ? 2 : 1` 严格同型。
//! 4. 额外做一件参考实现**不做**的事：比较 `consumed` 与 `size`。参考实现信任
//!    size，字段解错时不会立刻暴露；本 PoC 把差异计成 `size_mismatch` 并给出
//!    最大字节偏差，作为「格式理解是否正确」的独立可度量证据（§6.4 第 4 层）。

use std::collections::BTreeMap;

use super::constant_pool::Pools;
use super::fields::{self, FieldStats};
use super::metadata::{Metadata, TypeDef};
use super::timestamp::{TimeConverter, TimestampQuality};
use super::value::{StructValue, Value};
use super::ChunkHeader;
use super::{Error, Input, Result};

/// 事件区内一个位置的处置结论（跳过类原因，均计入统计）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipReason {
    /// typeId 0：本 chunk 的 metadata 事件。
    Metadata,
    /// typeId 1：落在事件区里的 checkpoint。
    Checkpoint,
    /// type id 不在 metadata 类型表中。
    UnknownType { type_id: u64 },
    /// 类型存在但 `superType != jdk.jfr.Event`，参考实现不为其建 EventParser。
    NotAnEvent { type_id: u64, name: String },
    /// payload 解码失败，已按 size 重同步。
    Failed { type_id: u64, detail: String },
}

/// 一条已解码事件。
#[derive(Debug, Clone)]
pub struct Event {
    /// 所属 chunk 序号。
    pub chunk: usize,
    /// 事件头（size varint）的绝对偏移，§6.5 可追溯定位。
    pub position: usize,
    pub type_id: u64,
    pub type_name: String,
    /// 头里声明的字节数（含 size varint 自身）。
    pub declared_size: i64,
    /// 实际消费字节数。
    pub consumed: usize,
    /// `consumed == declared_size`；参考实现不校验，本 PoC 必须度量。
    pub size_ok: bool,
    pub start_ticks: i64,
    pub duration_ticks: i64,
    /// 换算后的 epoch 纳秒与时长纳秒。
    pub start_nanos: i64,
    pub duration_nanos: i64,
    /// 时间换算质量（timestamp / timespan 各一个）。
    pub time_quality: (TimestampQuality, TimestampQuality),
    /// payload 字段（不含 startTime/duration——它们的值来自事件头）。
    pub values: Vec<(String, Value)>,
}

impl Event {
    pub fn get(&self, name: &str) -> Option<&Value> {
        self.values.iter().find(|(k, _)| k == name).map(|(_, v)| v)
    }

    pub fn struct_of(&self, name: &str) -> Option<&StructValue> {
        self.get(name).and_then(Value::as_struct)
    }

    pub fn long(&self, name: &str) -> Option<i64> {
        self.get(name).and_then(Value::as_i64)
    }

    /// 线程展示名（§6.2 第 8 项）。
    ///
    /// `java.lang.Thread` 池条目同时带 `osName` 与 `javaName`（GD-001 metadata
    /// 实证：osName, osThreadId, javaName, javaThreadId, group, virtual），两者不等价：
    /// 虚拟线程的 `osName` 是显式 null，原生线程的 `javaName` 是空串。
    /// 这里按「有 Java 名用 Java 名，否则用 OS 名」取值；要精确比对请直接用
    /// [`Event::thread_java_name`] / [`Event::thread_os_name`]。
    ///
    /// 只有声明了线程字段的事件才有线程信息；取不到时返回 `None`
    /// 而不是「unknown」，避免把「无此字段」误报成「线程名未知」。
    pub fn thread_name(&self) -> Option<&str> {
        self.thread_struct()
            .and_then(|t| non_empty(t.get("javaName")).or_else(|| non_empty(t.get("osName"))))
    }

    /// `javaName` 原值（未做非空过滤；JDK `RecordedThread.getJavaName()` 同字段）。
    pub fn thread_java_name(&self) -> Option<&str> {
        self.thread_struct()
            .and_then(|t| t.get("javaName"))
            .and_then(Value::as_str)
    }

    /// `osName` 原值（JDK `RecordedThread.getOSName()` 同字段）。
    pub fn thread_os_name(&self) -> Option<&str> {
        self.thread_struct()
            .and_then(|t| t.get("osName"))
            .and_then(Value::as_str)
    }

    /// 线程结构本体：不同事件类的字段名不统一（`eventThread` / `thread` /
    /// `newThread` / `parentThread`），按声明序取第一个存在的。
    pub fn thread_struct(&self) -> Option<&StructValue> {
        ["eventThread", "thread", "newThread", "parentThread"]
            .iter()
            .find_map(|k| self.struct_of(k))
    }

    /// 线程 id（`eventThread.osThreadId`）。
    pub fn thread_id(&self) -> Option<i64> {
        self.thread_struct()
            .and_then(|t| t.get("osThreadId"))
            .and_then(Value::as_i64)
    }

    /// Java 线程 id（`javaThreadId`；JDK `getJavaThreadId()` 读同一字段，
    /// 但会把 0 展示成 -1，本侧保留原值）。
    pub fn java_thread_id(&self) -> Option<i64> {
        self.thread_struct()
            .and_then(|t| t.get("javaThreadId"))
            .and_then(Value::as_i64)
    }

    /// 是否虚拟线程（`virtual`）。
    pub fn thread_virtual(&self) -> Option<bool> {
        self.thread_struct()
            .and_then(|t| t.get("virtual"))
            .and_then(Value::as_bool)
    }

    /// `stackTrace` 结构（§6.2 第 9 项）。
    pub fn stack_trace(&self) -> Option<&StructValue> {
        self.struct_of("stackTrace")
    }

    pub fn stack_trace_truncated(&self) -> Option<bool> {
        self.stack_trace()
            .and_then(|st| st.get("truncated"))
            .and_then(Value::as_bool)
    }

    /// 调用帧列表（§6.2 第 9 项）；无 stackTrace 时为空。
    pub fn frames(&self) -> Vec<Frame> {
        let Some(st) = self.stack_trace() else {
            return Vec::new();
        };
        let Some(frames) = st.get("frames").and_then(Value::as_array) else {
            return Vec::new();
        };
        frames.iter().map(Frame::from_value).collect()
    }

    /// 该事件是否仍有未解析的常量池引用（解码完整性证据）。
    pub fn has_unresolved(&self) -> bool {
        self.values.iter().any(|(_, v)| v.has_unresolved())
    }
}

/// 把值取成非空字符串；空串、Null 和非字符串都当作「无名字」（None）。
fn non_empty(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str).filter(|s| !s.is_empty())
}

/// 一帧的可读形式（`jdk.types.Frame` → `jdk.types.Method` → `jdk.types.Class`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub class: String,
    pub method: String,
    pub descriptor: String,
    pub line: i64,
    pub file: String,
    /// 该帧的 method/class 至少有一处仍是未解析引用。
    pub unresolved: bool,
    /// 值树里没找到 `method` 字段（损坏或类型定义异常）。
    pub malformed: bool,
}

impl Frame {
    fn from_value(v: &Value) -> Self {
        let Some(f) = v.as_struct() else {
            return Self {
                class: v.compact(),
                method: String::new(),
                descriptor: String::new(),
                line: 0,
                file: String::new(),
                unresolved: matches!(v, Value::UnresolvedRef { .. }),
                malformed: true,
            };
        };
        let method = f.get("method");
        let malformed = method.is_none();
        let unresolved = method.map(Value::has_unresolved).unwrap_or(false);
        // method 可能是结构，也可能因池缺失留成 ref(t,k)
        let ms = method.and_then(Value::as_struct);
        let class = ms
            .and_then(|m| m.get("type"))
            .map(render_symbol)
            .unwrap_or_else(|| method.map(render_symbol).unwrap_or_default());
        Self {
            class,
            method: ms
                .and_then(|m| m.get("name"))
                .map(render_symbol)
                .unwrap_or_default(),
            descriptor: ms
                .and_then(|m| m.get("descriptor"))
                .map(render_symbol)
                .unwrap_or_default(),
            line: f.get("lineNumber").and_then(Value::as_i64).unwrap_or(0),
            file: f
                .get("sourceFileName")
                .map(render_symbol)
                .unwrap_or_default(),
            unresolved,
            malformed,
        }
    }

    /// `com.Foo#bar():123` 形式（火焰图/调用链的最小公共表示）。
    pub fn qualified(&self) -> String {
        if self.class.is_empty() {
            format!("{}():{}", self.method, self.line)
        } else {
            format!("{}.{}():{}", self.class, self.method, self.line)
        }
    }
}

/// 把值渲染成符号名：字符串直取，其余走 `compact()`（保留 `ref(t,k)` 证据）。
fn render_symbol(v: &Value) -> String {
    match v {
        Value::Str(s) => s.clone(),
        // Class / Method / Thread 这类符号型结构：名字在 `name` 字段里
        Value::Struct(s) => s
            .get("name")
            .map(render_symbol)
            .unwrap_or_else(|| v.compact()),
        other => other.compact(),
    }
}

/// 一个类型 id 的累计出现。
#[derive(Debug, Clone, Default)]
pub struct TypeCount {
    pub name: String,
    pub events: u64,
    pub bytes: u64,
    pub size_mismatch: u64,
    pub failed: u64,
}

/// 事件流累计统计（§6.4 判定与 §6.5 数据质量的输入）。
#[derive(Debug, Clone, Default)]
pub struct EventStats {
    pub total: u64,
    /// 按 `(chunk, type id)` 计类型分布。
    ///
    /// **为何不能只用 type id**：JFR 的 type id 是 chunk 内编号，每个 chunk 自带一张
    /// 类型表（`metadataId` 可以变），所以同一数字在不同 chunk 可以指向不同类型，
    /// 同一类型名也会在不同 chunk 拿到不同 id。按裸 id 合并会把两个类型当成一个
    /// （名称被后写入方覆盖）：two.jfr 实测 `jdk.ActiveRecording` 本侧报 1、层 (2) 报 3，
    /// `jdk.DirectBufferStatistics` 本侧报 3、层 (2) 报 1，均属该撞键而非解码错误。
    /// 按名汇总才是层 (2) 的可比口径（见 [`super::crosscheck::compare_counts`]）。
    pub by_type: BTreeMap<(usize, u64), TypeCount>,
    pub skipped_metadata: u64,
    pub skipped_checkpoint: u64,
    pub unknown_types: u64,
    /// 出现过的未知 type id → 次数（供报告逐条列出）。
    pub unknown_type_ids: BTreeMap<u64, u64>,
    pub not_an_event: u64,
    pub failed: u64,
    /// 事件头本身读失败（size/typeId 越界）。
    pub header_errors: u64,
    pub zero_size_events: u64,
    /// 声明 size 越过 chunk 尾，导致遍历提前结束。
    pub overrun: u64,
    pub size_mismatch: u64,
    pub max_size_gap: i64,
    pub bytes_ahead: i64,
    pub limit_reached: bool,
    // §6.2 第 8/9/10 项抽取计数
    pub with_thread: u64,
    pub without_thread: u64,
    pub with_stack_trace: u64,
    pub frames_total: u64,
    pub frames_unresolved: u64,
    pub frames_malformed: u64,
    pub stack_traces_truncated: u64,
    pub with_unresolved: u64,
    pub time_quality_bad: u64,
    pub field_stats: FieldStats,
}

impl EventStats {
    /// 已解码事件里「类型未知/非事件/失败」的合计——这三类都不计入 `total`。
    pub fn unsupported_total(&self) -> u64 {
        self.unknown_types + self.not_an_event + self.failed
    }

    pub fn bytes_consumed(&self) -> u64 {
        self.by_type.values().map(|c| c.bytes).sum()
    }

    /// 出现过的**裸 type id** 去重个数（golden `distinctEventTypes` 口径）。
    ///
    /// 单 chunk 文件等于 `by_type.len()`；多 chunk 且类型表变过时，同一个数字在
    /// 不同 chunk 代指不同类型，这个值会低估类型数，只用作与单 chunk 基线对账。
    pub fn distinct_type_ids(&self) -> usize {
        let mut ids: Vec<u64> = self.by_type.keys().map(|(_, id)| *id).collect();
        ids.sort_unstable();
        ids.dedup();
        ids.len()
    }

    /// 某个裸 type id 在所有 chunk 里的事件数之和（golden `topTypes` 口径）。
    ///
    /// 跨 chunk 的裸 id 不同义，因此本函数只在「单 chunk」或「类型表未变」时
    /// 严格等价于该类型的计数；多 chunk 类型表变更时它是个上界混合值，
    /// 逐类型的真实分布应按 `by_type` 的 `(chunk, id)` 看。
    pub fn sum_events_of_type_id(&self, id: u64) -> u64 {
        self.by_type
            .iter()
            .filter(|((_, i), _)| *i == id)
            .map(|(_, c)| c.events)
            .sum()
    }

    /// 事件字节自洽率（§6.4 第 4 层核心指标；期望 1.0）。
    pub fn size_self_consistency(&self) -> f64 {
        if self.total == 0 {
            return 1.0;
        }
        1.0 - (self.size_mismatch as f64 / self.total as f64)
    }

    /// 事件区是否被完整走完（未因说谎 size / 零 size / 头读失败 / limit 提前停止）。
    pub fn walk_completed(&self) -> bool {
        !self.limit_reached
            && self.overrun == 0
            && self.zero_size_events == 0
            && self.header_errors == 0
    }

    /// 累加另一个 chunk/阶段的统计（多 chunk 编排用，§6.2 第 1 项）。
    pub fn merge(&mut self, other: &EventStats) {
        self.total += other.total;
        self.skipped_metadata += other.skipped_metadata;
        self.skipped_checkpoint += other.skipped_checkpoint;
        self.unknown_types += other.unknown_types;
        self.not_an_event += other.not_an_event;
        self.failed += other.failed;
        self.header_errors += other.header_errors;
        self.zero_size_events += other.zero_size_events;
        self.overrun += other.overrun;
        self.size_mismatch += other.size_mismatch;
        self.max_size_gap = self.max_size_gap.max(other.max_size_gap);
        self.bytes_ahead += other.bytes_ahead;
        self.limit_reached |= other.limit_reached;
        self.with_thread += other.with_thread;
        self.without_thread += other.without_thread;
        self.with_stack_trace += other.with_stack_trace;
        self.frames_total += other.frames_total;
        self.frames_unresolved += other.frames_unresolved;
        self.frames_malformed += other.frames_malformed;
        self.stack_traces_truncated += other.stack_traces_truncated;
        self.with_unresolved += other.with_unresolved;
        self.time_quality_bad += other.time_quality_bad;
        for (id, c) in &other.by_type {
            let e = self.by_type.entry(*id).or_default();
            e.name = c.name.clone();
            e.events += c.events;
            e.bytes += c.bytes;
            e.size_mismatch += c.size_mismatch;
            e.failed += c.failed;
        }
        for (id, n) in &other.unknown_type_ids {
            *self.unknown_type_ids.entry(*id).or_insert(0) += n;
        }
        self.field_stats.merge(&other.field_stats);
    }

    fn note_skip(&mut self, r: &SkipReason) {
        match r {
            SkipReason::Metadata => self.skipped_metadata += 1,
            SkipReason::Checkpoint => self.skipped_checkpoint += 1,
            SkipReason::UnknownType { type_id } => {
                self.unknown_types += 1;
                *self.unknown_type_ids.entry(*type_id).or_insert(0) += 1;
            }
            SkipReason::NotAnEvent { .. } => self.not_an_event += 1,
            SkipReason::Failed { .. } => self.failed += 1,
        }
    }
}

/// 事件区内一个位置的处置结果。
#[derive(Debug, Clone)]
pub enum Outcome {
    Event(Event),
    Skipped(SkipReason),
}

/// 读一条事件；调用方负责将游标推进到 `pos + size`。
///
/// `input` 必须停在事件头 `size` 处。返回 `(size, 结论)`。
pub fn read_event(
    input: &mut Input<'_>,
    chunk: usize,
    md: &Metadata,
    pools: &Pools,
    conv: &TimeConverter,
    stats: &mut EventStats,
) -> Result<(i64, Outcome)> {
    let pos = input.position();
    let size = input.read_long()?;
    if size <= 0 {
        return Err(Error::ZeroEventSize);
    }
    let type_id = input.read_long()? as u64;
    if type_id == super::METADATA_TYPE_ID {
        let r = SkipReason::Metadata;
        stats.note_skip(&r);
        return Ok((size, Outcome::Skipped(r)));
    }
    if type_id == super::CHECKPOINT_TYPE_ID {
        let r = SkipReason::Checkpoint;
        stats.note_skip(&r);
        return Ok((size, Outcome::Skipped(r)));
    }
    let Some(ty) = md.type_of(type_id) else {
        let r = SkipReason::UnknownType { type_id };
        stats.note_skip(&r);
        return Ok((size, Outcome::Skipped(r)));
    };
    if !ty.is_event() {
        let r = SkipReason::NotAnEvent {
            type_id,
            name: ty.name.clone(),
        };
        stats.note_skip(&r);
        return Ok((size, Outcome::Skipped(r)));
    }
    // EventParser.parse：先头 tick，再 payload 字段。
    // 体读取限制在 [pos, pos+size) 内 —— size 少报会让字段撞墙而不是泄漏到下一条事件。
    let body_end = pos.saturating_add(size as usize);
    let mut body_in = input.subwindow(body_end);
    let body = parse_body(&mut body_in, ty, md, pools, stats);
    let (start_ticks, duration_ticks, values) = match body {
        Ok(v) => v,
        Err(e) => {
            let detail = e.to_string();
            let c = stats.by_type.entry((chunk, type_id)).or_default();
            c.name = ty.name.clone();
            c.failed += 1;
            let r = SkipReason::Failed { type_id, detail };
            stats.note_skip(&r);
            return Ok((size, Outcome::Skipped(r)));
        }
    };
    let consumed = body_in.position() - pos;
    let size_ok = consumed == size as usize;
    let gap = consumed as i64 - size;
    if !size_ok {
        stats.size_mismatch += 1;
        stats.max_size_gap = stats.max_size_gap.max(gap.abs());
        // 正数 = 声明 size 比实际消费多走（重同步跳过的字节）
        stats.bytes_ahead -= gap;
    }
    let (start_nanos, q1) = conv.convert_timestamp(start_ticks);
    let (duration_nanos, q2) = conv.convert_timespan(duration_ticks);
    if q1 != TimestampQuality::Ok || q2 != TimestampQuality::Ok {
        stats.time_quality_bad += 1;
    }
    let event = Event {
        chunk,
        position: pos,
        type_id,
        type_name: ty.name.clone(),
        declared_size: size,
        consumed,
        size_ok,
        start_ticks,
        duration_ticks,
        start_nanos,
        duration_nanos,
        time_quality: (q1, q2),
        values,
    };
    extract(&event, stats);
    stats.total += 1;
    let c = stats.by_type.entry((chunk, type_id)).or_default();
    c.name = ty.name.clone();
    c.events += 1;
    c.bytes += size as u64;
    if !size_ok {
        c.size_mismatch += 1;
    }
    Ok((size, Outcome::Event(event)))
}

/// 解事件头的 tick 与 payload 字段（不含重同步、不含时间换算）。
fn parse_body(
    input: &mut Input<'_>,
    ty: &TypeDef,
    md: &Metadata,
    pools: &Pools,
    stats: &mut EventStats,
) -> Result<(i64, i64, Vec<(String, Value)>)> {
    let start_ticks = input.read_long()?;
    let duration_ticks = if ty.has_duration {
        input.read_long()?
    } else {
        0
    };
    let mut values = Vec::with_capacity(ty.fields.len().saturating_sub(ty.payload_start_index()));
    for f in ty.fields.iter().skip(ty.payload_start_index()) {
        let v = fields::read_field(input, md, pools, f, &mut stats.field_stats, 0)?;
        values.push((f.name.clone(), v));
    }
    Ok((start_ticks, duration_ticks, values))
}

/// §6.2 第 8/9/10 项：线程、调用栈、方法/类的抽取计数。
fn extract(ev: &Event, stats: &mut EventStats) {
    if ev.thread_name().is_some() {
        stats.with_thread += 1;
    } else {
        stats.without_thread += 1;
    }
    if ev.stack_trace().is_some() {
        stats.with_stack_trace += 1;
        if ev.stack_trace_truncated() == Some(true) {
            stats.stack_traces_truncated += 1;
        }
        for f in ev.frames() {
            stats.frames_total += 1;
            if f.unresolved {
                stats.frames_unresolved += 1;
            }
            if f.malformed {
                stats.frames_malformed += 1;
            }
        }
    }
    if ev.has_unresolved() {
        stats.with_unresolved += 1;
    }
}

/// 遍历一个 chunk 的事件区并收集事件。
///
/// 终止条件依次可能是：正常走到 chunk 尾、`limit` 命中、size ≤ 0、
/// 声明 size 越过 chunk 尾、事件头读取失败；后三种都会留下统计。
pub fn collect_chunk_events(
    buf: &[u8],
    header: &ChunkHeader,
    md: &Metadata,
    pools: &Pools,
    conv: &TimeConverter,
    limit: Option<usize>,
    stats: &mut EventStats,
) -> Vec<Event> {
    let end = header.absolute_end(buf.len());
    let mut out = Vec::new();
    let mut input = Input::window(buf, header.event_start(), end);
    while input.position() < end {
        if let Some(n) = limit {
            if out.len() >= n {
                stats.limit_reached = true;
                break;
            }
        }
        let pos = input.position();
        match read_event(&mut input, header.index, md, pools, conv, stats) {
            Ok((size, outcome)) => {
                let next = pos.checked_add(size as usize);
                let ok = matches!(next, Some(n) if n <= end)
                    && input.set_position(next.unwrap()).is_ok();
                if let Outcome::Event(ev) = outcome {
                    // 本条已完整解出：即使下一步无法定位也必须保留（不得静默丢弃）
                    out.push(ev);
                }
                if !ok {
                    // size 说谎到区外：无法定位下一条，只能停止（证据已留）
                    stats.overrun += 1;
                    break;
                }
            }
            Err(Error::ZeroEventSize) => {
                stats.zero_size_events += 1;
                break;
            }
            Err(_) => {
                stats.header_errors += 1;
                break;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::constant_pool::{synthetic_header, Pools};
    use crate::native::metadata::{FieldDef, TypeDef};
    use crate::native::value::StructValue;

    fn ty(id: u64, name: &str, super_type: Option<&str>, fields: Vec<FieldDef>) -> TypeDef {
        let has_duration = fields.iter().any(|f| f.name == "duration");
        TypeDef {
            id,
            name: name.into(),
            super_type: super_type.map(str::to_string),
            simple_type: false,
            fields,
            annotations: vec![],
            has_duration,
        }
    }

    fn fd(name: &str, type_id: u64, dim: u32, cp: bool) -> FieldDef {
        FieldDef {
            name: name.into(),
            type_id,
            dimension: dim,
            constant_pool: cp,
        }
    }

    fn vi(v: i64) -> Vec<u8> {
        crate::native::reader::encode_varlong(v)
    }

    /// long=1, String=2, Thread=10（含 osName/osThreadId）, Event=100
    fn md() -> Metadata {
        Metadata::for_types(vec![
            ty(1, "long", None, vec![]),
            ty(2, "java.lang.String", None, vec![]),
            ty(
                10,
                "java.lang.Thread",
                None,
                vec![fd("osName", 2, 0, false), fd("osThreadId", 1, 0, false)],
            ),
            ty(
                100,
                "jdk.TestEvent",
                Some(crate::native::metadata::SUPER_TYPE_EVENT),
                vec![
                    fd("startTime", 1, 0, false),
                    fd("duration", 1, 0, false),
                    fd("eventThread", 10, 0, true),
                    fd("value", 1, 0, false),
                ],
            ),
        ])
    }

    fn conv_at(start_ticks: i64) -> TimeConverter {
        TimeConverter {
            start_ticks,
            start_nanos: 5_000,
            ticks_per_second: 1_000_000_000,
            divisor: 1,
            offset_millis: 0,
        }
    }

    fn conv() -> TimeConverter {
        conv_at(1_000)
    }

    /// 一条事件：startTicks=2000, duration=50, eventThread→池, value=7
    fn one_event(pool_thread: bool) -> (Vec<u8>, Pools) {
        let mut pools = Pools::default();
        if pool_thread {
            pools.insert(
                10,
                3,
                0,
                Value::Struct(StructValue {
                    type_id: 10,
                    type_name: "java.lang.Thread".into(),
                    fields: vec![
                        ("osName".into(), Value::Str("main".into())),
                        ("osThreadId".into(), Value::Long(1)),
                    ],
                }),
            );
        }
        let mut body = Vec::new();
        body.extend_from_slice(&vi(2000)); // startTicks
        body.extend_from_slice(&vi(50)); // durationTicks
        body.extend_from_slice(&vi(if pool_thread { 3 } else { 99 })); // eventThread key
        body.extend_from_slice(&vi(7)); // value
        let mut out = vi((body.len() + 2) as i64); // size 含 size varint 与 typeId varint
        out.extend_from_slice(&vi(100)); // typeId
        out.extend_from_slice(&body);
        debug_assert_eq!(out.len(), body.len() + 2);
        (out, pools)
    }

    fn decode_with(
        bytes: &[u8],
        pools: &Pools,
        md: &Metadata,
        conv: &TimeConverter,
        limit: Option<usize>,
        stats: &mut EventStats,
    ) -> Vec<Event> {
        let chunk_size = crate::native::HEADER_SIZE as u64 + bytes.len() as u64;
        let buf = {
            let mut b = synthetic_header(chunk_size, chunk_size - 1, chunk_size - 1);
            b.extend_from_slice(bytes);
            b
        };
        let h = ChunkHeader::parse(&buf, 0, 0).unwrap();
        collect_chunk_events(&buf, &h, md, pools, conv, limit, stats)
    }

    fn decode_one(
        bytes: &[u8],
        pools: &Pools,
        md: &Metadata,
        stats: &mut EventStats,
    ) -> Vec<Event> {
        decode_with(bytes, pools, md, &conv(), None, stats)
    }

    #[test]
    fn header_ticks_are_not_read_from_payload_fields() {
        let (bytes, pools) = one_event(true);
        let md = md();
        let mut stats = EventStats::default();
        let evs = decode_one(&bytes, &pools, &md, &mut stats);
        assert_eq!(evs.len(), 1);
        let e = &evs[0];
        // payload 只有 eventThread + value，共 2 个字段（startTime/duration 来自头）
        assert_eq!(
            e.values.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
            vec!["eventThread", "value"]
        );
        assert_eq!(e.start_ticks, 2000);
        assert_eq!(e.duration_ticks, 50);
        assert_eq!(e.start_nanos, 5_000 + (2000 - 1000));
        assert_eq!(e.duration_nanos, 50);
        assert_eq!(e.thread_name(), Some("main"));
        assert_eq!(e.thread_id(), Some(1));
        assert_eq!(e.long("value"), Some(7));
        assert!(e.size_ok, "consumed 应等于声明 size");
        assert_eq!(stats.size_mismatch, 0);
        assert_eq!(stats.total, 1);
        assert_eq!(stats.with_thread, 1);
        assert_eq!(stats.by_type[&(0, 100)].events, 1);
    }

    #[test]
    fn missing_pool_entry_stays_visible_as_unresolved() {
        let (bytes, pools) = one_event(false);
        let md = md();
        let mut stats = EventStats::default();
        let evs = decode_one(&bytes, &pools, &md, &mut stats);
        assert_eq!(evs.len(), 1, "池缺失不得让整条事件消失");
        let e = &evs[0];
        assert_eq!(
            e.get("eventThread"),
            Some(&Value::UnresolvedRef {
                type_id: 10,
                key: 99
            })
        );
        assert!(e.has_unresolved());
        assert_eq!(e.thread_name(), None);
        assert_eq!(stats.without_thread, 1);
        assert_eq!(stats.with_unresolved, 1);
        assert_eq!(stats.field_stats.unresolved_refs, 1);
    }

    #[test]
    fn unknown_and_non_event_types_are_skipped_by_size_but_counted() {
        let md = md();
        let mut pools = Pools::default();
        pools.insert(10, 3, 0, Value::Str("x".into()));
        // typeId 999 未知（varint 占 2 字节），塞 3 个杂字节 ⇒ 共 6 字节
        let mut a = vi((3 + 1 + 2) as i64);
        a.extend_from_slice(&vi(999));
        a.extend_from_slice(&[0xAA, 0xBB, 0xCC]);
        // typeId 10（java.lang.Thread）存在但非事件
        let mut b = vi((1 + 1 + 1) as i64);
        b.extend_from_slice(&vi(10));
        b.extend_from_slice(&[0x01]);
        let (c, cp) = one_event(true);
        let bytes = [a.as_slice(), b.as_slice(), &c].concat();
        let mut stats = EventStats::default();
        let evs = decode_one(&bytes, &cp, &md, &mut stats);
        assert_eq!(evs.len(), 1, "只有事件类型被解析");
        assert_eq!(stats.unknown_types, 1);
        assert_eq!(stats.unknown_type_ids.get(&999), Some(&1));
        assert_eq!(stats.not_an_event, 1);
        assert_eq!(stats.total, 1);
        assert_eq!(stats.unsupported_total(), 2, "两类不支持项各计一次");
        assert!(stats.walk_completed(), "跳过项按 size 前进，不算中断");
    }

    #[test]
    fn metadata_and_checkpoint_type_ids_are_not_events() {
        let md = md();
        let pools = Pools::default();
        let mut a = vi(4); // size varint + typeId varint + 2 杂字节
        a.extend_from_slice(&vi(crate::native::METADATA_TYPE_ID as i64));
        a.extend_from_slice(&[0x00, 0x00]);
        let mut b = vi(4);
        b.extend_from_slice(&vi(crate::native::CHECKPOINT_TYPE_ID as i64));
        b.extend_from_slice(&[0x00, 0x00]);
        let bytes = [a.as_slice(), b.as_slice()].concat();
        let mut stats = EventStats::default();
        let evs = decode_one(&bytes, &pools, &md, &mut stats);
        assert!(evs.is_empty());
        assert_eq!(stats.skipped_metadata, 1);
        assert_eq!(stats.skipped_checkpoint, 1);
        assert_eq!(stats.unknown_types, 0, "0/1 是保留 id，不得记成未知类型");
    }

    #[test]
    fn lying_size_repositions_to_declared_end() {
        // 事件声明 size 比实际消费大 2 字节：mismatch 计数，但仍按 size 前进
        let (mut bytes, pools) = one_event(true);
        bytes[0] += 2;
        let md = md();
        let mut extra = vec![0u8; 2];
        // 追加一条正常事件，验证重同步位置正确
        let (tail, _) = one_event(true);
        extra.extend_from_slice(&tail);
        let all = [bytes.as_slice(), extra.as_slice()].concat();
        let mut stats = EventStats::default();
        let evs = decode_one(&all, &pools, &md, &mut stats);
        assert_eq!(evs.len(), 2, "说谎的 size 不得让后续事件丢失");
        assert_eq!(stats.size_mismatch, 1);
        assert_eq!(stats.max_size_gap, 2);
        assert_eq!(stats.bytes_ahead, 2, "size 比 consumed 多走 2 字节");
        assert!(!evs[0].size_ok);
        assert!(evs[1].size_ok, "第二条应回到对齐位置");
    }

    #[test]
    fn zero_size_event_stops_walk_and_is_counted_not_hung() {
        let md = md();
        let pools = Pools::default();
        let mut bytes = vi(0); // size = 0
        bytes.extend_from_slice(&vi(100));
        let mut stats = EventStats::default();
        let evs = decode_one(&bytes, &pools, &md, &mut stats);
        assert!(evs.is_empty());
        assert_eq!(stats.zero_size_events, 1);
        assert!(!stats.walk_completed());
    }

    #[test]
    fn size_beyond_chunk_end_stops_walk_without_overflow() {
        let md = md();
        let (mut bytes, pools) = one_event(true);
        bytes[0] += 100; // 谎报到 chunk 之外
        let mut stats = EventStats::default();
        let evs = decode_one(&bytes, &pools, &md, &mut stats);
        assert_eq!(evs.len(), 1, "本条仍被解析（payload 合法），中断只影响后续");
        assert_eq!(stats.overrun, 1);
        assert!(!stats.walk_completed());
    }

    #[test]
    fn payload_failure_resyncs_and_keeps_later_events() {
        // 第一条声明 size 比字段实际需要的字节少 1 ⇒ 体读取在限窗内撞墙
        let md = md();
        let mut pools = Pools::default();
        pools.insert(
            10,
            3,
            0,
            Value::Struct(StructValue {
                type_id: 10,
                type_name: "java.lang.Thread".into(),
                fields: vec![("osName".into(), Value::Str("main".into()))],
            }),
        );
        let mut bad = Vec::new();
        bad.extend_from_slice(&vi(2000));
        bad.extend_from_slice(&vi(1));
        bad.push(0x63); // eventThread key；value(long) 已越出声明 size
        let mut bad_ev = vi((bad.len() + 2) as i64);
        bad_ev.extend_from_slice(&vi(100));
        bad_ev.extend_from_slice(&bad);
        // bad 事件里 value 落在声明 size 之外 ⇒ Failed（而非无声读下一条）
        let (good, gp) = one_event(true);
        pools = gp;
        let bytes = [bad_ev.as_slice(), good.as_slice()].concat();
        let mut stats = EventStats::default();
        let evs = decode_one(&bytes, &pools, &md, &mut stats);
        assert_eq!(stats.failed, 1, "非法编码必须记 Failed");
        assert_eq!(evs.len(), 1, "后续事件继续");
        assert_eq!(evs[0].type_id, 100);
        assert!(stats.walk_completed(), "Failed 走 size 重同步，不算中断");
    }

    #[test]
    fn limit_stops_walk_and_is_reported() {
        let md = md();
        let (one, pools) = one_event(true);
        let bytes = [one.as_slice(), one.as_slice(), one.as_slice()].concat();
        let mut stats = EventStats::default();
        let evs = {
            let chunk_size = crate::native::HEADER_SIZE as u64 + bytes.len() as u64;
            let mut buf = synthetic_header(chunk_size, chunk_size - 1, chunk_size - 1);
            buf.extend_from_slice(&bytes);
            let h = ChunkHeader::parse(&buf, 0, 0).unwrap();
            collect_chunk_events(&buf, &h, &md, &pools, &conv(), Some(2), &mut stats)
        };
        assert_eq!(evs.len(), 2);
        assert!(stats.limit_reached);
        assert!(
            !stats.walk_completed(),
            "limit 命中就是没走完，不得假装完整"
        );
    }

    #[test]
    fn frames_resolve_through_method_and_class_pools() {
        // Frame{method→11, lineNumber, sourceFileName}；Method{name, descriptor, type→12}
        let md_types = vec![
            ty(1, "long", None, vec![]),
            ty(2, "java.lang.String", None, vec![]),
            ty(3, "int", None, vec![]),
            ty(4, "boolean", None, vec![]),
            ty(
                11,
                "jdk.types.Method",
                None,
                vec![
                    fd("name", 2, 0, false),
                    fd("descriptor", 2, 0, false),
                    fd("type", 12, 0, true),
                ],
            ),
            ty(12, "jdk.types.Class", None, vec![fd("name", 2, 0, false)]),
            ty(
                20,
                "jdk.types.Frame",
                None,
                vec![
                    fd("method", 11, 0, true),
                    fd("sourceFileName", 2, 0, false),
                    fd("lineNumber", 3, 0, false),
                ],
            ),
            ty(
                21,
                "jdk.types.StackTrace",
                None,
                vec![fd("truncated", 4, 0, false), fd("frames", 20, 1, false)],
            ),
            ty(
                100,
                "jdk.Exec",
                Some(crate::native::metadata::SUPER_TYPE_EVENT),
                vec![fd("startTime", 1, 0, false), fd("stackTrace", 21, 0, true)],
            ),
        ];
        let md = Metadata::for_types(md_types);
        let mut pools = Pools::default();
        // jdk.types.Class 的 name 是字符串常量池项
        pools.insert(2, 5, 0, Value::Str("java.lang.String".into()));
        pools.insert(2, 6, 0, Value::Str("com.acme.Order".into()));
        pools.insert(
            11,
            1,
            0,
            Value::Struct(StructValue {
                type_id: 11,
                type_name: "jdk.types.Method".into(),
                fields: vec![
                    ("name".into(), Value::Str("total".into())),
                    ("descriptor".into(), Value::Str("()I".into())),
                    (
                        "type".into(),
                        Value::Struct(StructValue {
                            type_id: 12,
                            type_name: "jdk.types.Class".into(),
                            fields: vec![("name".into(), Value::Str("com.acme.Order".into()))],
                        }),
                    ),
                ],
            }),
        );
        // StackTrace 池条目（key 2）
        pools.insert(
            21,
            2,
            0,
            Value::Struct(StructValue {
                type_id: 21,
                type_name: "jdk.types.StackTrace".into(),
                fields: vec![
                    ("truncated".into(), Value::Bool(true)),
                    (
                        "frames".into(),
                        Value::Array(vec![Value::Struct(StructValue {
                            type_id: 20,
                            type_name: "jdk.types.Frame".into(),
                            fields: vec![
                                (
                                    "method".into(),
                                    Value::UnresolvedRef {
                                        type_id: 11,
                                        key: 1,
                                    },
                                ),
                                ("sourceFileName".into(), Value::Str("Order.java".into())),
                                ("lineNumber".into(), Value::Int(42)),
                            ],
                        })]),
                    ),
                ],
            }),
        );
        // 事件：stackTrace → key 2；帧里的 method 引用先留 UnresolvedRef，
        // resolve_pending 后应被补成结构
        let mut body = Vec::new();
        body.extend_from_slice(&vi(9_000)); // startTicks
        body.extend_from_slice(&vi(2)); // stackTrace key
        let mut ev = vi((body.len() + 2) as i64);
        ev.extend_from_slice(&vi(100));
        ev.extend_from_slice(&body);
        let chunk_size = crate::native::HEADER_SIZE as u64 + ev.len() as u64;
        let mut buf = synthetic_header(chunk_size, chunk_size - 1, chunk_size - 1);
        buf.extend_from_slice(&ev);
        let h = ChunkHeader::parse(&buf, 0, 0).unwrap();
        let mut stats = EventStats::default();
        let evs = collect_chunk_events(&buf, &h, &md, &pools, &conv(), None, &mut stats);
        assert_eq!(evs.len(), 1);
        let e = &evs[0];
        assert_eq!(e.stack_trace_truncated(), Some(true));
        let frames = e.frames();
        assert_eq!(frames.len(), 1);
        // method 是 UnresolvedRef ⇒ 帧标 malformed=false 但 unresolved=true，
        // class 退化为 ref(11,1) 的可读证据而不是空串
        assert!(frames[0].unresolved, "池里查不到时不得伪造成已解析");
        assert_eq!(frames[0].line, 42);
        assert_eq!(frames[0].file, "Order.java");
        assert_eq!(stats.frames_total, 1);
        assert_eq!(stats.frames_unresolved, 1);
        assert_eq!(stats.with_stack_trace, 1);
        assert_eq!(stats.stack_traces_truncated, 1);
        // 若先消解引用，同一帧应能拿到类名与方法名
        let mut rp = pools.clone();
        rp.resolve_pending();
        let mut st2 = EventStats::default();
        let evs2 = collect_chunk_events(&buf, &h, &md, &rp, &conv(), None, &mut st2);
        let f2 = evs2[0].frames();
        assert_eq!(f2[0].method, "total");
        assert_eq!(f2[0].class, "com.acme.Order");
        assert_eq!(f2[0].qualified(), "com.acme.Order.total():42");
        assert!(!f2[0].unresolved);
    }

    #[test]
    fn event_without_duration_reads_single_header_tick() {
        // 类型没有 duration 字段 ⇒ startIndex = 1，payload 从第 1 个字段开始
        let md_types = vec![
            ty(1, "long", None, vec![]),
            ty(
                100,
                "jdk.NoDuration",
                Some(crate::native::metadata::SUPER_TYPE_EVENT),
                vec![fd("startTime", 1, 0, false), fd("value", 1, 0, false)],
            ),
        ];
        let md = Metadata::for_types(md_types);
        let pools = Pools::default();
        let mut body = Vec::new();
        body.extend_from_slice(&vi(3_000)); // startTicks（无 durationTicks）
        body.extend_from_slice(&vi(11)); // value
        let mut ev = vi((body.len() + 2) as i64);
        ev.extend_from_slice(&vi(100));
        ev.extend_from_slice(&body);
        let mut stats = EventStats::default();
        let evs = decode_one(&ev, &pools, &md, &mut stats);
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].duration_ticks, 0);
        assert_eq!(evs[0].duration_nanos, 0);
        assert_eq!(evs[0].long("value"), Some(11));
        assert_eq!(evs[0].values.len(), 1, "只有 value 进 payload");
        assert!(evs[0].size_ok);
    }

    #[test]
    fn event_before_chunk_start_is_flagged_not_dropped() {
        let (bytes, pools) = one_event(true);
        let md = md();
        let mut stats = EventStats::default();
        // chunk 的 startTicks 晚于事件 tick ⇒ 换算得到负偏移，必须标记而非丢弃
        let evs = decode_with(&bytes, &pools, &md, &conv_at(3_000), None, &mut stats);
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].time_quality.0, TimestampQuality::BeforeChunkStart);
        assert_eq!(stats.time_quality_bad, 1);
        assert!(evs[0].size_ok, "时间异常不影响字节自洽");
    }

    #[test]
    fn chunk_window_prevents_reading_past_chunk_end() {
        // 事件的 payload 越过 chunk 尾 ⇒ 头读失败或截断，不得读到后续字节
        let md = md();
        let (bytes, pools) = one_event(true);
        let chunk_size = crate::native::HEADER_SIZE as u64 + (bytes.len() - 2) as u64;
        let mut buf = synthetic_header(chunk_size, chunk_size - 1, chunk_size - 1);
        buf.extend_from_slice(&bytes);
        buf.extend_from_slice(&[0xFF, 0xFF]); // 属于下一个 chunk 的字节
        let h = ChunkHeader::parse(&buf, 0, 0).unwrap();
        let mut stats = EventStats::default();
        let evs = collect_chunk_events(&buf, &h, &md, &pools, &conv(), None, &mut stats);
        assert!(evs.is_empty(), "越界 payload 不得被当成完整事件");
        assert_eq!(stats.failed, 1, "必须留下 Failed 证据");
    }

    #[test]
    fn empty_event_region_yields_no_events_and_no_errors() {
        let md = md();
        let pools = Pools::default();
        let mut stats = EventStats::default();
        let buf = synthetic_header(
            crate::native::HEADER_SIZE as u64,
            crate::native::HEADER_SIZE as u64 - 1,
            67,
        );
        let h = ChunkHeader::parse(&buf, 0, 0).unwrap();
        let evs = collect_chunk_events(&buf, &h, &md, &pools, &conv(), None, &mut stats);
        assert!(evs.is_empty());
        assert_eq!(stats.total, 0);
        assert_eq!(stats.header_errors, 0);
        assert_eq!(stats.size_self_consistency(), 1.0, "零事件时的约定基线");
    }

    #[test]
    fn type_count_table_tracks_names_and_bytes() {
        let (one, pools) = one_event(true);
        let md = md();
        let mut stats = EventStats::default();
        let bytes = [one.as_slice(), one.as_slice()].concat();
        let _ = decode_one(&bytes, &pools, &md, &mut stats);
        let c = &stats.by_type[&(0, 100)];
        assert_eq!(c.name, "jdk.TestEvent");
        assert_eq!(c.events, 2);
        assert_eq!(c.bytes, stats.bytes_consumed(), "只有一个类型时两者相等");
        assert_eq!(c.failed, 0);
    }
}
