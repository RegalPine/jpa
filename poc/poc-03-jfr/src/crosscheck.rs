//! 交叉验证第 (2)(3) 层（计划 §2 / `JPA-09-004` §6.4）。
//!
//! - 层 (2)：外部 `jfr summary` 的 chunk 数与逐类型计数/字节数。
//! - 层 (3)：自写 Java 对照程序（`java/JfrExport.java`，走
//!   `jdk.jfr.consumer.RecordingFile`）导出的字段值 JSON。
//!
//! **两层的证据边界必须写进报告**：`jfr` 命令行与 `RecordingFile` 都建立在
//! JDK 自带的 `jdk.jfr.internal.consumer` 解析器之上，与自研实现读的是同一份
//! 格式理解，因此对「格式理解错误」这一类缺陷是**同源不敏感**的（R-23 的验证
//! 循环）；只有第 (4) 层字节级 golden 期望是独立证据。本模块的输出只用于
//! 「同一份理解下两处实现是否一致」，不用于证明该理解本身正确。

use std::path::Path;
use std::process::Command;

use crate::event::EventStats;
use crate::metadata::Metadata;
use crate::value::Value;

/// `jfr summary` 的一行事件类型计数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummaryRow {
    pub name: String,
    pub count: u64,
    pub bytes: u64,
}

/// `jfr summary` 的解析结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JfrSummary {
    pub version: String,
    pub chunks: u64,
    pub start: String,
    pub duration: String,
    pub rows: Vec<SummaryRow>,
}

impl JfrSummary {
    pub fn row(&self, name: &str) -> Option<&SummaryRow> {
        self.rows.iter().find(|r| r.name == name)
    }

    pub fn total_counted(&self) -> u64 {
        self.rows.iter().map(|r| r.count).sum()
    }

    /// `jfr summary` 里计数非零的行（0 计数行是「类型已定义但无实例」）。
    pub fn non_zero(&self) -> Vec<&SummaryRow> {
        self.rows.iter().filter(|r| r.count > 0).collect()
    }
}

/// 解析 `jfr summary` 文本。返回 `Err(说明)` 而不是 panic——外部工具的输出
/// 属于不可控输入。
pub fn parse_summary(text: &str) -> std::result::Result<JfrSummary, String> {
    let mut out = JfrSummary::default();
    let mut in_table = false;
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.chars().all(|c| c == '=') {
            continue;
        }
        if let Some(v) = t.strip_prefix("Version:") {
            out.version = v.trim().to_string();
            continue;
        }
        if let Some(v) = t.strip_prefix("Chunks:") {
            out.chunks = v
                .trim()
                .parse()
                .map_err(|e| format!("Chunks 行无法解析：{e}"))?;
            continue;
        }
        if let Some(v) = t.strip_prefix("Start:") {
            out.start = v.trim().to_string();
            continue;
        }
        if let Some(v) = t.strip_prefix("Duration:") {
            out.duration = v.trim().to_string();
            continue;
        }
        // 表头行：`Event Type  Count  Size (bytes)`
        if t.starts_with("Event Type") {
            in_table = true;
            continue;
        }
        if !in_table {
            continue;
        }
        // 名称后跟 1~2 个数字（部分版本无 Size 列）
        let fields: Vec<&str> = t.split_whitespace().collect();
        if fields.len() < 2 {
            return Err(format!("表格行字段过少：{line:?}"));
        }
        let name = fields[0].to_string();
        let count = fields[1]
            .parse::<u64>()
            .map_err(|e| format!("Count 无法解析（{line:?}）：{e}"))?;
        let bytes = match fields.get(2) {
            Some(v) => v
                .parse::<u64>()
                .map_err(|e| format!("Size 无法解析（{line:?}）：{e}"))?,
            None => 0,
        };
        out.rows.push(SummaryRow { name, count, bytes });
    }
    if out.version.is_empty() {
        return Err("未找到 Version: 行，可能不是 jfr summary 输出".into());
    }
    if out.rows.is_empty() {
        return Err("事件类型表为空".into());
    }
    Ok(out)
}

/// 调用外部 `jfr summary`（层 (2) 的采集动作）。
pub fn run_jfr_summary(jfr_bin: &Path, file: &Path) -> std::result::Result<String, String> {
    let out = Command::new(jfr_bin)
        .arg("summary")
        .arg(file)
        .output()
        .map_err(|e| format!("执行 {} 失败：{e}", jfr_bin.display()))?;
    if !out.status.success() {
        return Err(format!(
            "jfr summary 退出码 {:?}：{}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// `jfr summary` 里由消费端合成、不来自 metadata 类型表的计数行。
///
/// 口径来自 JDK 21 `jdk.jfr.internal.tool.Summary#printInformation`：
/// `stats.put(0L, …Metadata)`、`stats.put(1L, …Checkpoint)` 是仅有的两行合成项，
/// **`jdk.Flush` 不在其中**——它是 metadata 里声明但未必有实例的事件类型（计数 0）。
/// 早期版本把 `jdk.Flush` 映射成「flush=true 的 checkpoint 数」，属理解错误，
/// 已按源码修正（GD-001 上「88 ≠ 0」就是这个假映射造成的假红）。
pub const SYNTHETIC_ROWS: [&str; 2] = ["jdk.Checkpoint", "jdk.Metadata"];

/// 未知 type id 行的命名形式（同一源码：`eventTypeId + " (missing event metadata)"`）。
pub const MISSING_METADATA_SUFFIX: &str = " (missing event metadata)";

/// 逐类型计数对账的一行差异（只收集**不一致**项）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CountDiff {
    pub name: String,
    pub type_id: Option<u64>,
    pub ours: u64,
    pub theirs: u64,
    pub ours_bytes: u64,
    pub theirs_bytes: u64,
    /// 该类型在 metadata 里不是事件类型（如 jdk.Checkpoint）时的说明。
    pub note: String,
}

impl CountDiff {
    /// 证据行文案：**只打印真正不一致的维度**。
    ///
    /// 判红条件同时含计数与字节两个维度（字节维度仅在双方都非零时参与），
    /// 若固定写成 `{ours}≠{theirs}`，纯字节差异会渲染成「360≠360」——
    /// 看上去像对账工具本身算错了（two.jfr 实测踩过）。合成项的字节列恒为 0，
    /// 不能拿去与层 (2) 的字节比，故同样跳过。
    pub fn describe(&self) -> String {
        let mut dims = Vec::new();
        if self.ours != self.theirs {
            dims.push(format!("计数 {}≠{}", self.ours, self.theirs));
        }
        if self.ours_bytes != 0 && self.theirs_bytes != 0 && self.ours_bytes != self.theirs_bytes {
            dims.push(format!("字节 {}≠{}", self.ours_bytes, self.theirs_bytes));
        }
        if dims.is_empty() {
            dims.push(format!("计数 {} / 字节 {}", self.ours, self.ours_bytes));
        }
        let mut s = format!("{} {}", self.name, dims.join(" / "));
        if !self.note.is_empty() {
            s.push_str(&format!("（{}）", self.note));
        }
        s
    }
}

/// 把层 (2) 的计数与自研解码结果逐类型对账。
///
/// 计数口径：自研侧「事件」不含 metadata/checkpoint 记录，它们分别落在
/// [`EventStats::skipped_metadata`] / [`EventStats::skipped_checkpoint`] 与
/// 池统计的 flush 计数里，这里显式映射，避免整表看起来「少了解码器不认识的项」。
///
/// **按类型名分组而非逐行比**：`jfr summary` 对多 chunk 文件会按 (chunk, type id)
/// 出行，同一类型名在不同 chunk 因 id 不同而重复出现（two.jfr 实测
/// `jdk.ActiveSetting` 同时有 1478/10050 与 1506/10391 两行）。旧实现用
/// 「名 → 唯一 id」去查自研侧的 per-id 计数，于是拿 A chunk 的字节去比 B chunk 的
/// 行，在合法拼接文件上造出 5 项假红。现在两侧都先按名聚合，给出的是
/// **全文件口径**的一致性；逐 chunk 口径由层 (4) golden 与 gate 9 的 chunk 数承担。
pub fn compare_counts(
    md: &Metadata,
    stats: &EventStats,
    _flush_checkpoints: u64,
    summary: &JfrSummary,
) -> Vec<CountDiff> {
    // 首次出现顺序聚合（不用 HashMap，保证差异行顺序可复现）。
    let mut order: Vec<String> = Vec::new();
    let mut agg: Vec<(u64, u64, usize)> = Vec::new(); // (count, bytes, 同名行数)
    for row in &summary.rows {
        match order.iter().position(|n| n == &row.name) {
            Some(i) => {
                agg[i].0 += row.count;
                agg[i].1 += row.bytes;
                agg[i].2 += 1;
            }
            None => {
                order.push(row.name.clone());
                agg.push((row.count, row.bytes, 1));
            }
        }
    }
    // 自研侧同样按**类型名**聚合，且直接取 `TypeCount::name`：by_type 的 key 是
    // chunk 内的 type id，同一类型名在不同 chunk 会落成多个 key（two.jfr 实测
    // 1478 + 1506 各 360 条）。只查「名→单一 id」会把 720 报成 360。
    let mut our_order: Vec<String> = Vec::new();
    let mut our_agg: Vec<(u64, u64, Vec<u64>)> = Vec::new(); // (events, bytes, ids)
    for ((chunk, id), c) in &stats.by_type {
        let _ = chunk; // chunk 维度只用于分键，汇总口径是全文件
        match our_order.iter().position(|n| *n == c.name) {
            Some(i) => {
                our_agg[i].0 += c.events;
                our_agg[i].1 += c.bytes;
                our_agg[i].2.push(*id);
            }
            None => {
                our_order.push(c.name.clone());
                our_agg.push((c.events, c.bytes, vec![*id]));
            }
        }
    }
    for v in our_agg.iter_mut() {
        v.2.sort_unstable();
    }
    let mut diffs = Vec::new();
    for (name, (count, bytes, n_rows)) in order.into_iter().zip(agg) {
        // 未知 type id 行：按「<id> (missing event metadata)」与自研侧逐 id 计数对账
        if let Some(prefix) = name.strip_suffix(MISSING_METADATA_SUFFIX) {
            let id = prefix.trim().parse::<u64>().ok();
            let ours = id
                .and_then(|i| stats.unknown_type_ids.get(&i))
                .copied()
                .unwrap_or(0);
            if ours != count {
                diffs.push(CountDiff {
                    name: name.clone(),
                    type_id: id,
                    ours,
                    theirs: count,
                    ours_bytes: 0,
                    theirs_bytes: bytes,
                    note: "未知 type id 行".into(),
                });
            }
            continue;
        }
        let (ours, ours_bytes, ids, known) = match name.as_str() {
            "jdk.Checkpoint" => (stats.skipped_checkpoint, 0, Vec::new(), true),
            "jdk.Metadata" => (stats.skipped_metadata, 0, Vec::new(), true),
            _ => match our_order.iter().position(|n| n == &name) {
                Some(i) => (our_agg[i].0, our_agg[i].1, our_agg[i].2.clone(), true),
                // 本侧一条都没解到：只能回到 metadata 类型表判断「存不存在」。
                // 注意 `md` 通常只是 chunk #0 的类型表，多 chunk 下未命中不代表类型不存在，
                // 故 note 只在两边都空时给「不在表中」，否则给「本侧无实例」。
                None => {
                    let md_ids = md.ids_of_name(&name);
                    (0, 0, md_ids.clone(), !md_ids.is_empty())
                }
            },
        };
        let mut note = if name == "jdk.Checkpoint" {
            "消费端合成项：按 type id 1 计数".to_string()
        } else if name == "jdk.Metadata" {
            "消费端合成项：按 type id 0 计数".to_string()
        } else if ours == 0 && !known {
            "类型不在 metadata 表中".to_string()
        } else {
            String::new()
        };
        // 多 chunk 形态必须在 note 里留下来源，否则差异行无法解释同名为何只比一次。
        let mut shape = Vec::new();
        if ids.len() > 1 {
            shape.push(format!("自研侧同名 {} 个 type id {ids:?}", ids.len()));
        }
        if n_rows > 1 {
            shape.push(format!("层 (2) 同名 {n_rows} 行（多 chunk 各自出行）"));
        }
        if !shape.is_empty() {
            note = if note.is_empty() {
                shape.join("；")
            } else {
                format!("{note}；{}", shape.join("；"))
            };
        }
        if ours != count || (ours_bytes != 0 && bytes != 0 && ours_bytes != bytes) {
            diffs.push(CountDiff {
                name,
                type_id: ids.first().copied(),
                ours,
                theirs: count,
                ours_bytes,
                theirs_bytes: bytes,
                note,
            });
        }
    }
    diffs
}

/// 层 (3) 导出的一条事件记录。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ExportedEvent {
    pub kind: String,
    pub start_nanos: i64,
    pub duration_nanos: i64,
    pub thread: Option<String>,
    /// `RecordedThread.getOSName()` —— 与 `javaName` 是 `java.lang.Thread` 的不同字段。
    pub os_thread: Option<String>,
    pub java_thread_id: Option<i64>,
    pub os_thread_id: Option<i64>,
    pub virtual_thread: Option<bool>,
    pub fields: Vec<(String, Value)>,
}

/// `JfrExport.java` 的导出文档。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ExportDoc {
    pub version: u64,
    pub events: Vec<ExportedEvent>,
    /// `RecordingFile` 实际读到的事件总数（未采样前），用于与自研计数直接对账。
    pub total_read: Option<u64>,
    /// 写出的事件条数（受 `--limit/--types` 约束）。
    pub written: Option<u64>,
}

/// 解析层 (3) 的 JSON 导出（`serde_json::Value` 手工取值，格式独立于自研解码器）。
pub fn parse_export(text: &str) -> std::result::Result<ExportDoc, String> {
    let root: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("导出 JSON 解析失败：{e}"))?;
    let version = root
        .get("version")
        .and_then(|v| v.as_u64())
        .ok_or_else(|| "缺少 version 字段".to_string())?;
    let arr = root
        .get("events")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "缺少 events 数组".to_string())?;
    let mut events = Vec::with_capacity(arr.len());
    for e in arr {
        let kind = e
            .get("type")
            .and_then(|v| v.as_str())
            .ok_or_else(|| "事件缺少 type".to_string())?
            .to_string();
        let start_nanos = e
            .get("startNanos")
            .and_then(|v| v.as_i64())
            .ok_or_else(|| format!("{kind} 缺少 startNanos"))?;
        let duration_nanos = e.get("durationNanos").and_then(|v| v.as_i64()).unwrap_or(0);
        let thread = json_string(e.get("thread"));
        let os_thread = json_string(e.get("osThread"));
        let java_thread_id = e.get("javaThreadId").and_then(|v| v.as_i64());
        let os_thread_id = e.get("osThreadId").and_then(|v| v.as_i64());
        let virtual_thread = e.get("virtual").and_then(|v| v.as_bool());
        let mut fields = Vec::new();
        if let Some(o) = e.get("fields").and_then(|v| v.as_object()) {
            for (k, v) in o {
                fields.push((k.clone(), json_to_value(v)));
            }
            fields.sort_by(|a, b| a.0.cmp(&b.0));
        }
        events.push(ExportedEvent {
            kind,
            start_nanos,
            duration_nanos,
            thread,
            os_thread,
            java_thread_id,
            os_thread_id,
            virtual_thread,
            fields,
        });
    }
    Ok(ExportDoc {
        version,
        events,
        total_read: root.get("totalRead").and_then(|v| v.as_u64()),
        written: root.get("written").and_then(|v| v.as_u64()),
    })
}

/// JSON 里的字符串字段：`null` 和「键不存在」都归为 `None`。
fn json_string(v: Option<&serde_json::Value>) -> Option<String> {
    v?.as_str().map(str::to_string)
}

fn json_to_value(v: &serde_json::Value) -> Value {
    use serde_json::Value as J;
    match v {
        J::Null => Value::Null,
        J::Bool(b) => Value::Bool(*b),
        J::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::Long(i)
            } else if let Some(f) = n.as_f64() {
                Value::Double(f)
            } else {
                Value::Null
            }
        }
        J::String(s) => Value::Str(s.clone()),
        J::Array(a) => Value::Array(a.iter().map(json_to_value).collect()),
        J::Object(_) => Value::Str(v.to_string()),
    }
}

/// 对账结果：一条差异。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValueDiff {
    pub kind: String,
    /// 差异所在事件在自研结果里的偏移（层 (3) 无偏移，故用 tick 时间定位）。
    pub start_nanos: i64,
    pub field: String,
    pub ours: String,
    pub theirs: String,
}

// 线程对账的归一化统计（口径写进报告 §12）。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ThreadNorm {
    /// 参与线程比对的对数（导出侧写了任一线程字段）。
    pub compared: usize,
    /// 一侧是显式 null、另一侧是空串，归一化后判等的次数。
    pub null_vs_empty: usize,
    /// 导出侧没有任何线程字段、无法比对的条数。
    pub skipped: usize,
}

/// 名字比对：`None`（字段缺失或显式 null）与 `Some("")`（空串）等价。
///
/// 依据：JDK `RecordedThread.getJavaName()` = `getTyped("javaName", String.class, null)`，
/// 即字段不存在时返回 null；而写入侧对无 Java 名的线程写空串。两者语义
/// 都是「没有名字」，归一化后相等；原始形态不同另计入 `null_vs_empty` 上报。
fn name_eq(a: Option<&str>, b: Option<&str>, norm: &mut ThreadNorm) -> bool {
    if a == b {
        return true;
    }
    if a.unwrap_or("").is_empty() && b.unwrap_or("").is_empty() {
        norm.null_vs_empty += 1;
        return true;
    }
    false
}

/// 逐字段比 `java.lang.Thread`：javaName / osName / javaThreadId / osThreadId / virtual。
///
/// 关键纠偏：之前拿本侧 `osName` 去比导出侧 `getJavaName()`，同一线程两个
/// 不同字段必然大量错配；GD-001 metadata 证实 `java.lang.Thread` 同时声明
/// 6 个字段，因此必须同名对同名。
fn compare_thread(
    o: &crate::event::Event,
    t: &ExportedEvent,
    diffs: &mut Vec<ValueDiff>,
    norm: &mut ThreadNorm,
) {
    let ids = (t.java_thread_id.unwrap_or(0) != 0) | (t.os_thread_id.unwrap_or(0) != 0);
    if t.thread.is_none() && t.os_thread.is_none() && !ids && t.virtual_thread.is_none() {
        norm.skipped += 1;
        return;
    }
    norm.compared += 1;
    if o.thread_struct().is_none() {
        diffs.push(ValueDiff {
            kind: t.kind.clone(),
            start_nanos: t.start_nanos,
            field: "<线程结构>".into(),
            ours: "本侧无 eventThread/thread 结构".into(),
            theirs: format!("javaName={:?} osName={:?}", t.thread, t.os_thread),
        });
        return;
    }
    let mut push = |field: &str, ours: String, theirs: String| {
        diffs.push(ValueDiff {
            kind: t.kind.clone(),
            start_nanos: t.start_nanos,
            field: field.into(),
            ours,
            theirs,
        })
    };
    if !name_eq(o.thread_java_name(), t.thread.as_deref(), norm) {
        push(
            "javaName",
            o.thread_java_name().unwrap_or("").to_string(),
            t.thread.clone().unwrap_or_default(),
        );
    }
    if !name_eq(o.thread_os_name(), t.os_thread.as_deref(), norm) {
        push(
            "osName",
            o.thread_os_name().unwrap_or("").to_string(),
            t.os_thread.clone().unwrap_or_default(),
        );
    }
    if let Some(x) = t.java_thread_id {
        if o.java_thread_id() != Some(x) {
            push(
                "javaThreadId",
                format!("{:?}", o.java_thread_id()),
                x.to_string(),
            );
        }
    }
    if let Some(x) = t.os_thread_id {
        if o.thread_id() != Some(x) {
            push("osThreadId", format!("{:?}", o.thread_id()), x.to_string());
        }
    }
    if let Some(x) = t.virtual_thread {
        if o.thread_virtual() != Some(x) {
            push(
                "virtual",
                format!("{:?}", o.thread_virtual()),
                x.to_string(),
            );
        }
    }
}

/// 按 `(类型, startNanos)` 配对，比较 duration / thread / 原语字段。
///
/// 时间戳是这里最有价值的对照项：它同时检验 tick→epoch 换算、
/// `startTicks` 基准与 `duration` 字段位置三处实现。
pub fn compare_values(ours: &[crate::event::Event], theirs: &[ExportedEvent]) -> Vec<ValueDiff> {
    compare_values_with_norm(ours, theirs).0
}

/// 同上，额外返回线程归一化统计（报告 §12 要引用）。
pub fn compare_values_with_norm(
    ours: &[crate::event::Event],
    theirs: &[ExportedEvent],
) -> (Vec<ValueDiff>, ThreadNorm) {
    use std::collections::BTreeMap;
    let mut theirs_by_key: BTreeMap<(&str, i64), Vec<&ExportedEvent>> = BTreeMap::new();
    for e in theirs {
        theirs_by_key
            .entry((e.kind.as_str(), e.start_nanos))
            .or_default()
            .push(e);
    }
    let mut diffs = Vec::new();
    let mut norm = ThreadNorm::default();
    for o in ours {
        let Some(bucket) = theirs_by_key.get_mut(&(o.type_name.as_str(), o.start_nanos)) else {
            diffs.push(ValueDiff {
                kind: o.type_name.clone(),
                start_nanos: o.start_nanos,
                field: "<存在性>".into(),
                ours: format!("decoded(consumed={} B)", o.consumed),
                theirs: "层 (3) 未导出该事件".into(),
            });
            continue;
        };
        let Some(t) = bucket.pop() else { continue };
        if t.duration_nanos != o.duration_nanos {
            diffs.push(ValueDiff {
                kind: o.type_name.clone(),
                start_nanos: o.start_nanos,
                field: "duration".into(),
                ours: o.duration_nanos.to_string(),
                theirs: t.duration_nanos.to_string(),
            });
        }
        compare_thread(o, t, &mut diffs, &mut norm);
        for (name, tv) in &t.fields {
            // 只比原语/字符串：结构体的字段展开口径两边不一致（层 (3) 会给出
            // `toString()`），留给报告按类型抽样人工确认。
            if !matches!(
                tv,
                Value::Long(_)
                    | Value::Bool(_)
                    | Value::Str(_)
                    | Value::Double(_)
                    | Value::Float(_)
            ) {
                continue;
            }
            match field_of(o, name) {
                Some(ov) if values_equal(&ov, tv) => {}
                Some(ov) => diffs.push(ValueDiff {
                    kind: o.type_name.clone(),
                    start_nanos: o.start_nanos,
                    field: name.clone(),
                    ours: ov.compact(),
                    theirs: tv.compact(),
                }),
                None => diffs.push(ValueDiff {
                    kind: o.type_name.clone(),
                    start_nanos: o.start_nanos,
                    field: name.clone(),
                    ours: "<字段缺失>".into(),
                    theirs: tv.compact(),
                }),
            }
        }
    }
    (diffs, norm)
}

/// 取一条事件的对比基准值。`startTime` / `duration` 在层 (3) 里是**原始 tick 值**
/// （`RecordedEvent.getValue("startTime")` 不经过时间换算），自研侧存在
/// `Event::start_ticks` / `duration_ticks` 而非 `values`，这里显式映射。
fn field_of(o: &crate::event::Event, name: &str) -> Option<Value> {
    match name {
        "startTime" => Some(Value::Long(o.start_ticks)),
        "duration" => Some(Value::Long(o.duration_ticks)),
        _ => o.get(name).cloned(),
    }
}

/// 采样式对账：以导出集（层 (3) 可控的一侧）为主驱动，避免「全量导出 vs 采样
/// 导出」把未导出的事件全算成存在性差异。返回（差异列表，配对成功数）。
pub fn compare_sampled(
    ours: &[crate::event::Event],
    theirs: &[ExportedEvent],
) -> (Vec<ValueDiff>, usize) {
    let (diffs, paired, _) = compare_sampled_with_norm(ours, theirs);
    (diffs, paired)
}

/// 同上，额外给出线程归一化统计。
pub fn compare_sampled_with_norm(
    ours: &[crate::event::Event],
    theirs: &[ExportedEvent],
) -> (Vec<ValueDiff>, usize, ThreadNorm) {
    use std::collections::BTreeMap;
    let mut ours_by_key: BTreeMap<(&str, i64), Vec<&crate::event::Event>> = BTreeMap::new();
    for o in ours {
        ours_by_key
            .entry((o.type_name.as_str(), o.start_nanos))
            .or_default()
            .push(o);
    }
    let mut diffs = Vec::new();
    let mut paired = 0usize;
    let mut norm = ThreadNorm::default();
    for t in theirs {
        let Some(bucket) = ours_by_key.get_mut(&(t.kind.as_str(), t.start_nanos)) else {
            diffs.push(ValueDiff {
                kind: t.kind.clone(),
                start_nanos: t.start_nanos,
                field: "<存在性>".into(),
                ours: "自研未解出该事件".into(),
                theirs: format!("exported({} 字段)", t.fields.len()),
            });
            continue;
        };
        // 同 (type, startNanos) 的并行事件（如 GCPhaseParallel 的多个 worker）
        // 必须在桶内按文件顺序 FIFO 配对：两侧都是顺序读取，序号即身份。
        // 用 pop()（LIFO）会把同刻事件错配，制造出一堆假差异。
        if bucket.is_empty() {
            continue;
        }
        let o = bucket.remove(0);
        paired += 1;
        if t.duration_nanos != o.duration_nanos {
            diffs.push(ValueDiff {
                kind: t.kind.clone(),
                start_nanos: t.start_nanos,
                field: "duration".into(),
                ours: o.duration_nanos.to_string(),
                theirs: t.duration_nanos.to_string(),
            });
        }
        compare_thread(o, t, &mut diffs, &mut norm);
        for (name, tv) in &t.fields {
            if !matches!(
                tv,
                Value::Long(_)
                    | Value::Bool(_)
                    | Value::Str(_)
                    | Value::Double(_)
                    | Value::Float(_)
            ) {
                continue;
            }
            match field_of(o, name) {
                Some(ov) if values_equal(&ov, tv) => {}
                Some(ov) => diffs.push(ValueDiff {
                    kind: t.kind.clone(),
                    start_nanos: t.start_nanos,
                    field: name.clone(),
                    ours: ov.compact(),
                    theirs: tv.compact(),
                }),
                // 导出侧有、自研侧没这个字段：可能是解析失败，也可能是字段名差异
                None => diffs.push(ValueDiff {
                    kind: t.kind.clone(),
                    start_nanos: t.start_nanos,
                    field: name.clone(),
                    ours: "<字段缺失>".into(),
                    theirs: tv.compact(),
                }),
            }
        }
    }
    (diffs, paired, norm)
}

/// 数值宽松相等：`Long` 与 `Int` 同值；任一侧是 `Float` 时按 f32 位型比，
/// 否则 `Double`/`Float` 允许 1e-9 相对误差。
///
/// 为何要按 f32 比：GD-001 里 `jdk.CPULoad.machineTotal`、`jdk.G1BasicIHOP.thresholdPercentage`
/// 在 metadata 里声明为 `float`（`jfr metadata` 可复现），导出侧 `Float.toString()`
/// 写最短往返十进制，JSON 读回来是 f64，与原 f32 差到 1e-9 量级；按 f64 容差
/// 判会制造一批假差异。Java 的 `Float.toString` 保证回折 f32 与原始位型相等。
fn values_equal(a: &Value, b: &Value) -> bool {
    if a == b {
        return true;
    }
    if let (Some(x), Some(y)) = (a.as_i64(), b.as_i64()) {
        return x == y;
    }
    if let (Some(x), Some(y)) = (a.as_f64(), b.as_f64()) {
        if matches!(a, Value::Float(_)) || matches!(b, Value::Float(_)) {
            return (x as f32).to_bits() == (y as f32).to_bits();
        }
        return (x - y).abs() <= 1e-9 * x.abs().max(1.0);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 取自 JDK 21.0.13.1 `jfr summary GD-001` 的真实输出片段（脱敏前原样）。
    const SAMPLE: &str = r#"
 Version: 2.1
 Chunks: 1
 Start: 2026-11-28 14:28:54 (UTC)
 Duration: 30 s

 Event Type                              Count  Size (bytes)
=============================================================
 jdk.ThreadSleep                          4824         88739
 jdk.ExecutionSample                       284          2841
 jdk.Checkpoint                            135         86226
 jdk.GarbageCollection                       0             0
"#;

    #[test]
    fn summary_header_and_table_parse() {
        let s = parse_summary(SAMPLE).unwrap();
        assert_eq!(s.version, "2.1");
        assert_eq!(s.chunks, 1);
        assert_eq!(s.duration, "30 s");
        assert_eq!(s.rows.len(), 4);
        assert_eq!(s.row("jdk.ThreadSleep").unwrap().count, 4824);
        assert_eq!(s.row("jdk.Checkpoint").unwrap().bytes, 86_226);
        assert_eq!(s.total_counted(), 4824 + 284 + 135);
        assert_eq!(s.non_zero().len(), 3, "0 计数行不得混进非零集合");
    }

    #[test]
    fn summary_without_size_column_is_accepted() {
        let text = " Version: 1.0\n Chunks: 2\n Event Type   Count\n jdk.CPULoad  7\n";
        let s = parse_summary(text).unwrap();
        assert_eq!(
            s.rows[0],
            SummaryRow {
                name: "jdk.CPULoad".into(),
                count: 7,
                bytes: 0
            }
        );
    }

    #[test]
    fn summary_rejects_garbage() {
        assert!(parse_summary("hello world").is_err());
        assert!(parse_summary(" Version: 2.0\n").is_err());
        assert!(parse_summary(" Version: 2.0\n Chunks: x\n").is_err());
    }

    fn md_with(names: &[(&str, u64)]) -> Metadata {
        let types = names
            .iter()
            .map(|(n, id)| crate::metadata::TypeDef {
                id: *id,
                name: (*n).into(),
                super_type: Some(crate::metadata::SUPER_TYPE_EVENT.into()),
                simple_type: false,
                fields: vec![],
                annotations: vec![],
                has_duration: false,
            })
            .collect::<Vec<_>>();
        Metadata::for_types(types)
    }

    #[test]
    fn checkpoint_rows_map_to_skipped_counters() {
        let md = md_with(&[("jdk.ThreadSleep", 48)]);
        let mut stats = EventStats {
            skipped_checkpoint: 135,
            skipped_metadata: 1,
            ..Default::default()
        };
        stats.by_type.insert(
            (0, 48),
            crate::event::TypeCount {
                name: "jdk.ThreadSleep".into(),
                events: 4824,
                bytes: 88739,
                size_mismatch: 0,
                failed: 0,
            },
        );
        let s = parse_summary(SAMPLE).unwrap();
        let diffs = compare_counts(&md, &stats, 0, &s);
        // 层 (2) 与自研一致的项不得出现在差异里
        assert!(
            !diffs.iter().any(|d| d.name == "jdk.ThreadSleep"),
            "{diffs:?}"
        );
        assert!(
            !diffs.iter().any(|d| d.name == "jdk.Checkpoint"),
            "{diffs:?}"
        );
        // jdk.GarbageCollection：层 (2) 计 0、自研侧无该类型 ⇒ 两边相等，不记差异
        assert!(
            !diffs.iter().any(|d| d.name == "jdk.GarbageCollection"),
            "{diffs:?}"
        );
    }

    #[test]
    fn unknown_type_row_is_reported_with_note() {
        let md = md_with(&[("jdk.ThreadSleep", 48)]);
        let stats = EventStats::default();
        let s = parse_summary(
            " Version: 2.1\n Chunks: 1\n Event Type  Count  Size (bytes)\n jdk.NewThing  7  91\n",
        )
        .unwrap();
        let diffs = compare_counts(&md, &stats, 0, &s);
        let d = diffs.iter().find(|x| x.name == "jdk.NewThing").unwrap();
        assert_eq!(d.type_id, None);
        assert_eq!(d.note, "类型不在 metadata 表中");
        assert_eq!((d.ours, d.theirs), (0, 7));
    }

    #[test]
    fn count_mismatch_is_reported() {
        let md = md_with(&[("jdk.ThreadSleep", 48)]);
        let mut stats = EventStats {
            skipped_checkpoint: 135,
            ..Default::default()
        };
        stats.by_type.insert(
            (0, 48),
            crate::event::TypeCount {
                name: "jdk.ThreadSleep".into(),
                events: 4823,
                bytes: 88739,
                size_mismatch: 0,
                failed: 0,
            },
        );
        let s = parse_summary(SAMPLE).unwrap();
        let diffs = compare_counts(&md, &stats, 0, &s);
        let d = diffs.iter().find(|x| x.name == "jdk.ThreadSleep").unwrap();
        assert_eq!((d.ours, d.theirs), (4823, 4824));
    }

    #[test]
    fn same_name_across_chunks_is_aggregated_not_row_matched() {
        // two.jfr 的真实形态：层 (2) 对 jdk.ActiveSetting 出两行（每个 chunk 一行，
        // type id 不同），自研侧 by_type 也有两个 id。旧实现拿 id 1506 的 360/10391
        // 去比 1478 那行的 360/10050，判成「计数相等但字节不符」的假红。
        let md = md_with(&[("jdk.ActiveSetting", 1478), ("jdk.ActiveSetting", 1506)]);
        let mut stats = EventStats::default();
        stats.by_type.insert(
            (0, 1478),
            crate::event::TypeCount {
                name: "jdk.ActiveSetting".into(),
                events: 360,
                bytes: 10050,
                size_mismatch: 0,
                failed: 0,
            },
        );
        stats.by_type.insert(
            (1, 1506),
            crate::event::TypeCount {
                name: "jdk.ActiveSetting".into(),
                events: 360,
                bytes: 10391,
                size_mismatch: 0,
                failed: 0,
            },
        );
        let s = parse_summary(
            " Version: 2.1\n Chunks: 2\n Event Type  Count  Size (bytes)\n jdk.ActiveSetting  360  10050\n jdk.ActiveSetting  360  10391\n",
        )
        .unwrap();
        assert!(
            compare_counts(&md, &stats, 0, &s).is_empty(),
            "{:?}",
            compare_counts(&md, &stats, 0, &s)
        );
        // 反例：第二个 chunk 少 1 条必须抓得到，且差异行要说清是两个 id 汇总出来的
        let mut bad = EventStats::default();
        bad.by_type.insert(
            (0, 1478),
            crate::event::TypeCount {
                name: "jdk.ActiveSetting".into(),
                events: 359,
                bytes: 10050,
                size_mismatch: 0,
                failed: 0,
            },
        );
        bad.by_type.insert(
            (1, 1506),
            crate::event::TypeCount {
                name: "jdk.ActiveSetting".into(),
                events: 360,
                bytes: 10391,
                size_mismatch: 0,
                failed: 0,
            },
        );
        let diffs = compare_counts(&md, &bad, 0, &s);
        let d = diffs
            .iter()
            .find(|x| x.name == "jdk.ActiveSetting")
            .unwrap();
        assert_eq!((d.ours, d.theirs), (719, 720), "{d:?}");
        assert!(d.note.contains("2 个 type id"), "{d:?}");
        assert!(d.note.contains("同名 2 行"), "{d:?}");
    }

    #[test]
    fn describe_prints_only_the_differing_dimension() {
        // 纯字节差异绝不能渲染成「360≠360」。
        let byte_only = CountDiff {
            name: "jdk.ActiveSetting".into(),
            type_id: Some(1506),
            ours: 360,
            theirs: 360,
            ours_bytes: 10391,
            theirs_bytes: 10050,
            note: String::new(),
        };
        let text = byte_only.describe();
        assert_eq!(text, "jdk.ActiveSetting 字节 10391≠10050");
        assert!(!text.contains("360≠360"), "{text}");
        let both = CountDiff {
            ours: 60,
            theirs: 56,
            ours_bytes: 1080,
            theirs_bytes: 1007,
            ..byte_only.clone()
        };
        assert_eq!(
            both.describe(),
            "jdk.ActiveSetting 计数 60≠56 / 字节 1080≠1007"
        );
        // 合成项的字节列恒为 0，不参与比较也不上屏
        let synth = CountDiff {
            name: "jdk.Checkpoint".into(),
            type_id: Some(1),
            ours: 134,
            theirs: 135,
            ours_bytes: 0,
            theirs_bytes: 27_419,
            note: "消费端合成项：按 type id 1 计数".into(),
        };
        assert_eq!(
            synth.describe(),
            "jdk.Checkpoint 计数 134≠135（消费端合成项：按 type id 1 计数）"
        );
    }

    #[test]
    fn export_json_round_trips_primitives() {
        let text = r#"{"version":1,"events":[{"type":"jdk.GarbageCollection","startNanos":1795876134884637000,"durationNanos":1200000,"thread":"main","fields":{"cause":"Allocation Failure","gcTime":1200000,"oldGeneration":false}}]}"#;
        let d = parse_export(text).unwrap();
        assert_eq!(d.version, 1);
        assert_eq!(d.events.len(), 1);
        let e = &d.events[0];
        assert_eq!(e.start_nanos, 1_795_876_134_884_637_000);
        assert_eq!(e.duration_nanos, 1_200_000);
        assert_eq!(e.thread.as_deref(), Some("main"));
        assert_eq!(e.fields[0].0, "cause");
        assert_eq!(e.fields[0].1, Value::Str("Allocation Failure".into()));
        assert_eq!(e.fields[1].0, "gcTime");
        assert_eq!(e.fields[1].1, Value::Long(1_200_000));
        assert_eq!(e.fields[2].0, "oldGeneration");
        assert_eq!(e.fields[2].1, Value::Bool(false));
    }

    #[test]
    fn export_rejects_missing_required_fields() {
        assert!(parse_export("{}").is_err());
        assert!(parse_export(r#"{"version":1,"events":[{"type":"x"}]}"#).is_err());
    }

    fn our_event(
        name: &str,
        start: i64,
        dur: i64,
        fields: Vec<(&str, Value)>,
    ) -> crate::event::Event {
        crate::event::Event {
            chunk: 0,
            position: 68,
            type_id: 1,
            type_name: name.into(),
            declared_size: 10,
            consumed: 10,
            size_ok: true,
            start_ticks: start,
            duration_ticks: dur,
            start_nanos: start,
            duration_nanos: dur,
            time_quality: (
                crate::timestamp::TimestampQuality::Ok,
                crate::timestamp::TimestampQuality::Ok,
            ),
            values: fields
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
        }
    }

    #[test]
    fn value_diff_detects_presence_duration_and_field() {
        let ours = vec![
            our_event("jdk.A", 100, 5, vec![("x", Value::Long(1))]),
            our_event("jdk.B", 200, 7, vec![]),
        ];
        let theirs = vec![ExportedEvent {
            kind: "jdk.A".into(),
            start_nanos: 100,
            duration_nanos: 6,
            thread: Some("worker-1".into()),
            fields: vec![("x".into(), Value::Long(2))],
            ..Default::default()
        }];
        let diffs = compare_values(&ours, &theirs);
        // A 的 duration / 线程结构 / x 三处不一致 + B 的存在性缺失
        assert_eq!(diffs.len(), 4, "{diffs:?}");
        assert!(diffs
            .iter()
            .any(|d| d.kind == "jdk.B" && d.field == "<存在性>"));
        assert!(diffs.iter().any(|d| d.field == "duration"));
        assert!(diffs.iter().any(|d| d.field == "<线程结构>"));
        assert!(diffs
            .iter()
            .any(|d| d.field == "x" && d.ours == "1" && d.theirs == "2"));
    }

    #[test]
    fn equal_values_and_loose_numeric_produce_no_diff() {
        let ours = vec![our_event(
            "jdk.A",
            100,
            5,
            vec![("n", Value::Long(7)), ("f", Value::Double(1.0))],
        )];
        let theirs = vec![ExportedEvent {
            kind: "jdk.A".into(),
            start_nanos: 100,
            duration_nanos: 5,
            thread: None,
            fields: vec![
                ("n".into(), Value::Long(7)),
                ("f".into(), Value::Double(1.0000000001)),
            ],
            ..Default::default()
        }];
        assert!(compare_values(&ours, &theirs).is_empty());
    }

    fn thread_struct(fields: Vec<(&str, Value)>) -> Value {
        Value::Struct(crate::value::StructValue {
            type_id: 176,
            type_name: "java.lang.Thread".into(),
            fields: fields
                .into_iter()
                .map(|(k, v)| (k.to_string(), v))
                .collect(),
        })
    }

    #[test]
    fn thread_names_compare_field_for_field_not_across_os_and_java() {
        // 本侧 javaName="workload-1"、osName=""；导出侧 thread=javaName、osThread=osName。
        // 旧的错口径（拿 osName 比 getJavaName）会把这一对判成差异。
        let ours = vec![our_event(
            "jdk.ThreadSleep",
            100,
            5,
            vec![(
                "eventThread",
                thread_struct(vec![
                    ("osName", Value::Str(String::new())),
                    ("javaName", Value::Str("workload-1".into())),
                    ("javaThreadId", Value::Long(7)),
                ]),
            )],
        )];
        let theirs = vec![ExportedEvent {
            kind: "jdk.ThreadSleep".into(),
            start_nanos: 100,
            duration_nanos: 5,
            thread: Some("workload-1".into()),
            os_thread: Some(String::new()),
            java_thread_id: Some(7),
            ..Default::default()
        }];
        let (diffs, norm) = compare_values_with_norm(&ours, &theirs);
        assert!(diffs.is_empty(), "同名对同名不应有差异：{diffs:?}");
        assert_eq!((norm.compared, norm.skipped), (1, 0));
        // 反例：把导出侧的 javaName 改成另一个名字必须抓得到
        let mut bad = theirs.clone();
        bad[0].thread = Some("other".into());
        let d = compare_values(&ours, &bad);
        assert!(d.iter().any(|x| x.field == "javaName"), "{d:?}");
    }

    #[test]
    fn null_and_empty_thread_name_are_equivalent_but_counted() {
        // 虚拟线程：GD-001 字节里 osName 是显式 null（本侧 Value::Null），而写入侧
        // 对无名字的另一个线程写空串。两者语义都是「没名字」→ 归一化后
        // 相等但上报计数，不静默抹掉形态差异。
        let ours = vec![our_event(
            "jdk.ThreadSleep",
            100,
            5,
            vec![(
                "eventThread",
                thread_struct(vec![
                    ("osName", Value::Str(String::new())),
                    ("javaName", Value::Null),
                    ("virtual", Value::Bool(true)),
                ]),
            )],
        )];
        let theirs = vec![ExportedEvent {
            kind: "jdk.ThreadSleep".into(),
            start_nanos: 100,
            duration_nanos: 5,
            thread: Some(String::new()),
            os_thread: None,
            virtual_thread: Some(true),
            ..Default::default()
        }];
        let (diffs, norm) = compare_values_with_norm(&ours, &theirs);
        assert!(diffs.is_empty(), "{diffs:?}");
        assert_eq!(
            norm.null_vs_empty, 2,
            "两个名字字段都是 null≡空串，应各自计一"
        );
    }

    #[test]
    fn float_declared_field_compares_at_f32_precision() {
        // jdk.CPULoad.machineTotal 在 metadata 里是 float；导出侧经 JSON 回到 f64。
        let ours = vec![our_event(
            "jdk.CPULoad",
            100,
            0,
            vec![("machineTotal", Value::Float(0.127_633_21))],
        )];
        let theirs = vec![ExportedEvent {
            kind: "jdk.CPULoad".into(),
            start_nanos: 100,
            duration_nanos: 0,
            fields: vec![("machineTotal".into(), Value::Double(0.127_633_21))],
            ..Default::default()
        }];
        assert!(compare_values(&ours, &theirs).is_empty());
        // 但真的不相等时不能靠宽容差糊过去
        let mut bad = theirs.clone();
        bad[0].fields[0].1 = Value::Double(0.127_634);
        assert!(!compare_values(&ours, &bad).is_empty());
    }
}
