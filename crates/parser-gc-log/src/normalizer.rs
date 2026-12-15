//! §9.3 阶段 5 Semantic Mapping：GC 周期聚合、Pause/堆变化记录与 Collector 归一化。

use crate::error::{issue_codes, ParseIssue, ParserResult};
use crate::input::truncate_text;
use crate::sink::{BatchWriter, ParseSink};
use crate::timeconv::parse_duration_with_unit;
use crate::*;
use jpa_kernel::{Duration, Timestamp};

/// 收集器族（§9.1 明确列出 G1 / Parallel / Serial / ZGC / Shenandoah / CMS）。
///
/// Epsilon、JVMCI 等未列入支持清单的收集器归为 [`Collector::Unknown`]，
/// 但**原文名保留在记录的 `collector_raw` 字段**——不支持不等于可以删掉。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Collector {
    /// Serial GC
    Serial,
    /// Parallel GC（`PS*` 前缀）
    Parallel,
    /// G1 GC
    G1,
    /// CMS（历史格式）
    Cms,
    /// ZGC
    Zgc,
    /// Shenandoah
    Shenandoah,
    /// 未列入支持清单
    Unknown,
}

impl Collector {
    /// 全部取值。
    pub const ALL: [Collector; 7] = [
        Collector::Serial,
        Collector::Parallel,
        Collector::G1,
        Collector::Cms,
        Collector::Zgc,
        Collector::Shenandoah,
        Collector::Unknown,
    ];

    /// 规范标签。
    pub const fn label(self) -> &'static str {
        match self {
            Collector::Serial => "SERIAL",
            Collector::Parallel => "PARALLEL",
            Collector::G1 => "G1",
            Collector::Cms => "CMS",
            Collector::Zgc => "ZGC",
            Collector::Shenandoah => "SHENANDOAH",
            Collector::Unknown => "UNKNOWN",
        }
    }

    /// 识别成功时返回自身，[`Collector::Unknown`] 视为「未识别」返回 `None`。
    ///
    /// 有这个入口才不会把 `UNKNOWN` 当成一次有效识别去覆盖已知的收集器结论。
    pub const fn known(self) -> Option<Collector> {
        match self {
            Collector::Unknown => None,
            other => Some(other),
        }
    }

    /// 从日志原文识别收集器。
    ///
    /// 判定依据只能是 JVM 自己写出的名字（`Using G1`、`PSYoungGen`…），
    /// 不能靠停顿时长反推——猜出来的收集器类型会污染整条 GC 分析结论链。
    pub fn detect(text: &str) -> Collector {
        let lower = text.to_ascii_lowercase();
        if lower.contains("using g1")
            || lower.contains("g1 evacuation")
            || lower.contains("g1 concurrent")
            || lower.contains("g1 mixed")
        {
            Collector::G1
        } else if lower.contains("psyounggen")
            || lower.contains("psscavenge")
            || lower.contains("psoldgen")
            || lower.contains("using parallel")
        {
            Collector::Parallel
        } else if lower.contains("using serial")
            || lower.contains("defnew")
            || lower.contains("mark-compact")
            || lower.contains("markcompact")
        {
            Collector::Serial
        } else if lower.contains("concurrent mark-sweep")
            || lower.contains("concurrent marksweep")
            || lower.contains("par new")
            || lower.contains("using cms")
        {
            Collector::Cms
        } else if lower.contains("zgc")
            || lower.contains("zcollect")
            // JDK 21 的 `[gc,init] Using The Z Garbage Collector` 里根本没有
            // `ZGC` 这个缩写（GD-V4 实测判成 UNKNOWN），只认得到全名
            || lower.contains("z garbage collector")
            || lower.contains("using z ")
        {
            Collector::Zgc
        } else if lower.contains("shenandoah") {
            Collector::Shenandoah
        } else {
            Collector::Unknown
        }
    }
}

/// 合并中的一轮 GC（§9.4）。
///
/// `start_timestamp` / `end_timestamp` 只在对应行**确实出现过**时才填：
/// 「只见收尾行」的周期（§9.6 第六类）开始侧时间不可知，留 `None` 并在记录里
/// 用 `time_semantic` 字段声明，绝不由 `end - duration` 反推一个开始时间。
#[derive(Debug, Clone)]
pub(crate) struct Cycle {
    pub(crate) gc_id: Option<u64>,
    pub(crate) segment: u64,
    pub(crate) action: String,
    pub(crate) cause: Option<String>,
    pub(crate) pause_level: Option<String>,
    pub(crate) concurrent: bool,
    pub(crate) legacy: bool,
    pub(crate) start_lineno: usize,
    pub(crate) start_byte: u64,
    pub(crate) end_lineno: usize,
    pub(crate) end_byte: u64,
    pub(crate) start_timestamp: Option<ParsedTimestamp>,
    pub(crate) end_timestamp: Option<ParsedTimestamp>,
    pub(crate) duration_ns: Option<i64>,
    pub(crate) heap: Option<UsageTriple>,
    pub(crate) phases: u64,
    pub(crate) closed: bool,
}

impl Cycle {
    pub(crate) fn open(gc_id: Option<u64>, segment: u64, line: &Line<'_>) -> Self {
        Self {
            gc_id,
            segment,
            action: String::new(),
            cause: None,
            pause_level: None,
            concurrent: false,
            legacy: false,
            start_lineno: line.lineno,
            start_byte: line.byte_start,
            end_lineno: line.lineno,
            end_byte: line.byte_end,
            start_timestamp: None,
            end_timestamp: None,
            duration_ns: None,
            heap: None,
            phases: 0,
            closed: false,
        }
    }

    /// 事件时间：优先周期开始侧，只有开始侧缺失时才退到收尾侧。
    pub(crate) fn event_timestamp(
        &self,
        fallback: Option<&ParsedTimestamp>,
    ) -> Option<ParsedTimestamp> {
        self.start_timestamp.clone().or_else(|| fallback.cloned())
    }

    /// 收尾侧单调时间（用于 `end_monotonic_ns` 字段，不做减法推算）。
    pub(crate) fn end_monotonic_ns(&self) -> Option<i64> {
        self.end_timestamp
            .as_ref()
            .and_then(|value| value.monotonic_nanos)
    }
}

/// 墙钟-单调双时间轴锚点（§14.1「不确定信息不得伪装为确定事实」的落地）。
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Anchor {
    pub(crate) min_ns: Option<i64>,
    pub(crate) max_ns: Option<i64>,
    pub(crate) samples: u64,
    /// 因「墙钟 − 单调」超出 i64 纳秒可表示范围而被剔除的候选数（必须披露，不得静默）。
    pub(crate) rejected: u64,
}

impl Anchor {
    pub(crate) fn observe(&mut self, wall_ns: i64, uptime_ns: i64) {
        // 差值装不进 i64 纳秒就不是可用的锚点样本：饱和成 i64::MIN/MAX 会把整段日志
        // 的绝对时刻整体推飞且毫无告警，因此丢弃该样本并留数（fuzz 现场的同族溢出点）。
        let Some(value) = wall_ns.checked_sub(uptime_ns) else {
            self.rejected += 1;
            return;
        };
        self.min_ns = Some(self.min_ns.map_or(value, |current| current.min(value)));
        self.max_ns = Some(self.max_ns.map_or(value, |current| current.max(value)));
        self.samples += 1;
    }

    /// JVM 启动时刻估计值（取观测区间中点）。
    pub(crate) fn base_ns(&self) -> Option<i64> {
        match (self.min_ns, self.max_ns) {
            (Some(min), Some(max)) => Some(min / 2 + max / 2),
            _ => None,
        }
    }

    /// 映射不确定度（观测漂移量，纳秒）。
    pub(crate) fn drift_ns(&self) -> i64 {
        match (self.min_ns, self.max_ns) {
            (Some(min), Some(max)) => max.saturating_sub(min),
            _ => 0,
        }
    }
}

/// 单次解析的中转统计。
#[derive(Debug, Default)]
pub(crate) struct Tally {
    pub(crate) counts: OutcomeCounts,
    pub(crate) issues: Vec<ParseIssue>,
    pub(crate) cycles: u64,
    pub(crate) closed_cycles: u64,
    pub(crate) safepoints: u64,
    pub(crate) rotations: u64,
    /// 未映射为 GC 语义的原文行数（两类合计，WP-P3-006 的 `UnparsedLine` 计数）
    pub(crate) unparsed_lines: u64,
    /// 其中「带完整装饰器但与 GC 无关」的行数；其余是连装饰器都没有的行。
    /// 两者都是 `UNPARSED_LINE`，分开计是为了让汇总说明能指出差异。
    pub(crate) unparsed_decorated: u64,
    pub(crate) first_partial_byte: Option<u64>,
    pub(crate) last_byte: u64,
}

/// 由时长纳秒构造 `Duration`；无值为 `None`，绝不填 0 冒充「零停顿」。
fn duration_from_nanos(value: Option<i64>) -> Option<Duration> {
    value.map(|nanos| Duration::from_nanos(nanos.max(0)))
}

/// 使用量归属名 → §9.5 输出类别。
fn usage_record_type(label: &str) -> &'static str {
    if label.contains("metaspace") || label.contains("class") || label.starts_with("data") {
        record_type::METASPACE_USAGE
    } else if label == "heap" {
        record_type::HEAP_USAGE_SNAPSHOT
    } else {
        record_type::GENERATION_USAGE
    }
}

/// 一次解析的可变上下文（集中管理 seq / 计数 / 收集器结论，避免十余个参数穿透）。
#[derive(Debug)]
pub(crate) struct Session<'o> {
    pub(crate) parser: &'o GcLogParser,
    /// `options.fingerprint()` 是一次 SHA-256 加 64 次 `format!`，整份输入内不会变，
    /// 因此会话开始时算一次，逐记录的来源引用只克隆它（原先是每条记录算一次）。
    pub(crate) options_fingerprint: String,
    pub(crate) source_id: String,
    pub(crate) format_version: String,
    pub(crate) anchor: Anchor,
    pub(crate) collector: Collector,
    pub(crate) seq: u64,
    pub(crate) tally: Tally,
}

impl<'o> Session<'o> {
    /// 下一个记录 ID（批内唯一，§13.2）。
    fn next_id(&mut self) -> String {
        self.seq += 1;
        format!("gcr-{}", self.seq)
    }

    /// 构造带完整定位的来源引用（§13.2 七段溯源的原料）。
    fn reference(&self, line: &Line<'_>) -> SourceReference {
        SourceReference::native(&self.source_id, GC_LOG_PARSER_ID, GC_LOG_PARSER_VERSION)
            .with_bytes(line.byte_start, line.byte_end - line.byte_start)
            .with_record(line.lineno as u64)
            .with_format_version(&self.format_version)
            .with_options_fingerprint(self.options_fingerprint.clone())
    }

    /// 构造覆盖**整轮 GC** 的来源引用。
    ///
    /// §9.4 合并后的一条 `GC_EVENT` 原料上来自开→闭的多行，只指向收尾行会让
    /// 溯源回到错误的原文位置；这里用字节区间覆盖整个周期，`record_index`
    /// 取开始行（与 §9.4「以 GC ID 为主键」一致）。
    fn cycle_reference(&self, cycle: &Cycle, last_line: &Line<'_>) -> SourceReference {
        let start = cycle.start_byte;
        let end = cycle.end_byte.max(last_line.byte_end);
        SourceReference::native(&self.source_id, GC_LOG_PARSER_ID, GC_LOG_PARSER_VERSION)
            .with_bytes(start, end.saturating_sub(start))
            .with_record(cycle.start_lineno as u64)
            .with_format_version(&self.format_version)
            .with_options_fingerprint(self.options_fingerprint.clone())
    }

    /// 交付记录并更新计数：`PARTIAL` 计入 `unknown`（既非成功也非失败）。
    pub(crate) fn emit(
        &mut self,
        writer: &mut BatchWriter<'_, dyn ParseSink + '_>,
        records: Vec<ParsedRecord>,
        at: &Timestamp,
    ) -> ParserResult<()> {
        for record in records {
            if record.is_partial() {
                self.tally.counts.unknown += 1;
            } else {
                self.tally.counts.success += 1;
            }
            writer.push(record, at.clone())?;
        }
        Ok(())
    }

    /// 记录某行原始文本（兜底不丢数据，§13.3）。
    pub(crate) fn log_record(
        &mut self,
        line: &Line<'_>,
        decorated: Option<&Decorators<'_>>,
        reason: &str,
    ) -> ParsedRecord {
        let reference = self.reference(line);
        let (level, tags, message) = match decorated {
            Some(value) => (
                value.level.map(str::to_string),
                value
                    .tags
                    .unwrap_or_default()
                    .split(',')
                    .map(|tag| tag.trim().to_string())
                    .filter(|tag| !tag.is_empty())
                    .collect(),
                truncate_text(value.message, 512),
            ),
            None => (None, Vec::new(), truncate_text(&line.text, 512)),
        };
        let mut quality = RecordQuality::verified()
            .with_issue(ParseIssue::warning(gc_issue::UNPARSED_LINE, reason));
        // 未能映射语义的记录不是「成功解析」，降级为 OBSERVED（§15.2）
        quality.state = jpa_kernel::QualityState::Observed;
        ParsedRecord::new(
            self.next_id(),
            reference,
            record_type::UNPARSED_LINE,
            ParsedPayload::Log(LogPayload {
                level,
                tags,
                message,
            }),
            quality,
        )
    }

    /// §9.5 使用量输出：一个三段式 → 最多三条指标记录。
    ///
    /// 拆成 `before/after/capacity` 三条而不是塞进一条，同时满足 §9.5
    /// 「Heap Usage Snapshot」的独立输出与列式后端的按列下推；GC 事件记录里
    /// 另有同名字段，两处口径一致（都取原文数值）。
    ///
    /// 归属哪一轮 GC 由记录自带的 `file + byte range + 行号` 判定（§13.2 定位），
    /// 不重复塞进指标名——指标名要保持跨来源可对齐。
    fn usage_records(
        &mut self,
        line: &Line<'_>,
        timestamp: Option<&ParsedTimestamp>,
        usages: &[(String, UsageTriple)],
    ) -> Vec<ParsedRecord> {
        let reference = self.reference(line);
        let mut out = Vec::new();
        for (label, triple) in usages {
            let kind = usage_record_type(label);
            let parts: [(&str, Option<&SizeValue>); 3] = [
                ("before", Some(&triple.before)),
                ("after", Some(&triple.after)),
                (
                    "capacity",
                    triple
                        .capacity
                        .as_ref()
                        .filter(|value| !value.value.is_empty()),
                ),
            ];
            for (slot, value) in parts {
                let Some(value) = value else { continue };
                let mut quality = if value.value.is_empty() {
                    RecordQuality::verified().partial("使用量数值为空，按缺失处理")
                } else {
                    RecordQuality::verified()
                };
                if value.is_unknown() {
                    quality = quality.with_issue(ParseIssue::warning(
                        gc_issue::UNIT_UNKNOWN,
                        format!("{label}.{slot} 原文未给单位，未换算为字节"),
                    ));
                }
                let mut record = ParsedRecord::new(
                    self.next_id(),
                    reference.clone(),
                    kind,
                    ParsedPayload::Metric(MetricPayload {
                        name: format!("{label}.{slot}"),
                        value: value.value.clone(),
                        unit: Some(SizeValue::unit_label(value.unit).to_string()),
                    }),
                    quality,
                );
                // Metric 载荷本身没有时间槽位（§13.2），记录级时间必须补上，
                // 否则堆使用曲线无法与其它来源做时间关联
                record.timestamp = timestamp.cloned();
                out.push(record);
            }
        }
        out
    }

    /// 一轮 GC 的合并输出（§9.4 + §9.5）：`GC_EVENT`（+ 有实测时长时的 `GC_PAUSE`）。
    ///
    /// 未收尾的周期**只出 `GC_EVENT` 且时长为 `None`**：§9.6 末句禁止补造暂停时长，
    /// 因此宁缺这条 `GC_PAUSE`，也不伪造一个。
    pub(crate) fn cycle_records(
        &mut self,
        cycle: &Cycle,
        line: &Line<'_>,
        timestamp: Option<ParsedTimestamp>,
        close_reason: Option<&'static str>,
    ) -> Vec<ParsedRecord> {
        let reference = self.cycle_reference(cycle, line);
        // §9.4 合并后的事件时间语义是「周期开始」；收尾行时间只作为 `end_*` 字段
        // 保留，不把 GC_EVENT 的时间换成收尾行导致停顿区间错位。
        let event_time = cycle.event_timestamp(timestamp.as_ref());
        let mut quality = RecordQuality::verified();
        if let Some(reason) = close_reason {
            // 记录自身也要带上原因码：只看聚合 issue 列表的下游会漏掉这一条
            quality = quality
                .with_issue(ParseIssue::warning(
                    reason,
                    format!(
                        "GC({}) 周期未收尾，暂停时长不可知",
                        cycle
                            .gc_id
                            .map_or_else(|| "?".to_string(), |id| id.to_string())
                    ),
                ))
                .partial(format!(
                    "{reason}：该周期未收尾，时长未由原始日志给出，不做补造"
                ));
            self.tally
                .first_partial_byte
                .get_or_insert(cycle.start_byte);
        }
        if cycle.heap.is_none() && !cycle.legacy {
            quality = quality.with_issue(ParseIssue::warning(
                gc_issue::DURATION_NOT_REPORTED,
                "该周期收尾行未给出堆使用量（可能只有开始侧或格式差异）",
            ));
        }
        let mut fields = vec![
            (
                "gc_id".to_string(),
                cycle
                    .gc_id
                    .map_or_else(|| "UNKNOWN".to_string(), |id| id.to_string()),
            ),
            ("action".to_string(), cycle.action.clone()),
            ("collector".to_string(), self.collector.label().to_string()),
            ("segment".to_string(), cycle.segment.to_string()),
            ("phase_lines".to_string(), cycle.phases.to_string()),
            ("closed".to_string(), cycle.closed.to_string()),
            (
                "start_line".to_string(),
                (cycle.start_lineno + 1).to_string(),
            ),
            ("end_line".to_string(), (cycle.end_lineno + 1).to_string()),
            (
                "time_semantic".to_string(),
                if cycle.start_timestamp.is_some() {
                    "CYCLE_START".to_string()
                } else {
                    "CLOSE_ONLY_START_UNKNOWN".to_string()
                },
            ),
        ];
        if let Some(uptime_ns) = cycle.end_monotonic_ns() {
            fields.push(("end_monotonic_ns".to_string(), uptime_ns.to_string()));
        }
        if let Some(level) = &cycle.pause_level {
            fields.push(("pause_level".to_string(), level.clone()));
        }
        if let Some(cause) = &cycle.cause {
            fields.push(("cause".to_string(), cause.clone()));
        }
        if cycle.concurrent {
            fields.push(("concurrent".to_string(), "true".to_string()));
        }
        if let Some(triple) = &cycle.heap {
            push_usage_fields("heap", triple, &mut fields);
        }
        if let Some(reason) = close_reason {
            self.tally.issues.push(ParseIssue::warning(
                reason,
                format!(
                    "GC({}) 在第 {} 行开启后未收尾，周期标记 PARTIAL 且不补造时长",
                    cycle
                        .gc_id
                        .map_or_else(|| "?".to_string(), |id| id.to_string()),
                    cycle.start_lineno + 1
                ),
            ));
        }
        let mut out = vec![ParsedRecord::new(
            self.next_id(),
            reference.clone(),
            record_type::GC_EVENT,
            ParsedPayload::JvmEvent(JvmEventPayload {
                event_name: if cycle.action.is_empty() {
                    "GC".to_string()
                } else {
                    cycle.action.clone()
                },
                duration: duration_from_nanos(cycle.duration_ns),
                timestamp: event_time.clone(),
                fields,
                ..Default::default()
            }),
            quality.clone(),
        )];
        self.tally.cycles += 1;
        if cycle.closed && cycle.duration_ns.is_some() {
            // 周期级 `GC_PAUSE` 必须自带动作名与收集器：只给 `gc_id` 的话，下游
            // 想按 JPA-02-005 §6.3 给停顿分类就只能去 join 另一条记录，而
            // WP-P3-007 要的「停顿序列」正是按类型直接取用的那一类。
            // `pause_source` 用来区分「一次周期停顿」与「一个带时长的阶段」——
            // 两者都落 `GC_PAUSE`，不分家的话一轮 Young 会被数成 6 次停顿。
            let mut pause_fields = vec![(
                "gc_id".to_string(),
                cycle
                    .gc_id
                    .map_or_else(|| "UNKNOWN".to_string(), |id| id.to_string()),
            )];
            pause_fields.push((
                "action".to_string(),
                if cycle.action.is_empty() {
                    "GC".to_string()
                } else {
                    cycle.action.clone()
                },
            ));
            pause_fields.push(("collector".to_string(), self.collector.label().to_string()));
            pause_fields.push(("pause_source".to_string(), "CYCLE".to_string()));
            if let Some(level) = &cycle.pause_level {
                pause_fields.push(("pause_level".to_string(), level.clone()));
            }
            if let Some(cause) = &cycle.cause {
                pause_fields.push(("cause".to_string(), cause.clone()));
            }
            out.push(ParsedRecord::new(
                self.next_id(),
                reference,
                record_type::GC_PAUSE,
                ParsedPayload::JvmEvent(JvmEventPayload {
                    event_name: format!("{} pause", cycle.action),
                    duration: duration_from_nanos(cycle.duration_ns),
                    timestamp: event_time,
                    fields: pause_fields,
                    ..Default::default()
                }),
                RecordQuality::verified(),
            ));
            self.tally.closed_cycles += 1;
        }
        out
    }

    /// 统一日志单行的语义映射（§9.5 阶段/并发/元数据/安全点四类）。
    ///
    /// `close_line` 为真时表示该行就是周期收尾行——它的语义已经由
    /// [`Session::cycle_records`] 以 `GC_EVENT` + `GC_PAUSE` 交付，这里只再补
    /// 使用量指标，不再重复产出一条同名 `GC_PHASE`（否则一次停顿会被计两次）。
    pub(crate) fn unified_records(
        &mut self,
        line: &Line<'_>,
        decorated: &Decorators<'_>,
        parsed: &UnifiedLine<'_>,
        tag: TagKind,
        timestamp: Option<&ParsedTimestamp>,
        close_line: bool,
    ) -> Vec<ParsedRecord> {
        let reference = self.reference(line);
        let mut out = Vec::new();
        match tag {
            TagKind::GcInit => {
                let mut fields = vec![(
                    "tags".to_string(),
                    decorated.tags.unwrap_or_default().to_string(),
                )];
                if let Some(at) = decorated.message.find("Version: ") {
                    if let Some(value) = decorated.message[at + 9..].split_whitespace().next() {
                        fields.push(("jdk_version".to_string(), value.to_string()));
                    }
                }
                if let Some(at) = decorated.message.find("Using ") {
                    let value = decorated.message[at + 6..]
                        .split_whitespace()
                        .next()
                        .unwrap_or_default();
                    fields.push(("collector_raw".to_string(), value.to_string()));
                }
                out.push(ParsedRecord::new(
                    self.next_id(),
                    reference,
                    record_type::GC_DIAGNOSTIC_METADATA,
                    ParsedPayload::JvmEvent(JvmEventPayload {
                        event_name: "gc,init".to_string(),
                        timestamp: timestamp.cloned(),
                        fields,
                        ..Default::default()
                    }),
                    RecordQuality::verified(),
                ));
            }
            TagKind::Safepoint => {
                self.tally.safepoints += 1;
                let mut fields =
                    vec![("message".to_string(), truncate_text(decorated.message, 512))];
                if let Some(at) = decorated.message.find('"') {
                    if let Some(close) = decorated.message[at + 1..].find('"') {
                        fields.push((
                            "safepoint_op".to_string(),
                            decorated.message[at + 1..at + 1 + close].to_string(),
                        ));
                    }
                }
                if let Some(at) = decorated.message.find("Total:") {
                    if let Some(ns) = decorated.message[at + 6..]
                        .split_whitespace()
                        .next()
                        .and_then(parse_duration_with_unit)
                    {
                        fields.push(("safepoint_total_ns".to_string(), ns.to_string()));
                    }
                }
                if let Some(at) = decorated.message.find("Time since last:") {
                    if let Some(value) = decorated.message[at + 16..]
                        .split_whitespace()
                        .next()
                        .and_then(|token| token.strip_suffix("ns"))
                    {
                        if let Ok(ns) = value.parse::<i64>() {
                            fields.push(("time_since_last_ns".to_string(), ns.to_string()));
                        }
                    }
                }
                let total = fields
                    .iter()
                    .find(|(name, _)| name == "safepoint_total_ns")
                    .and_then(|(_, value)| value.parse::<i64>().ok());
                out.push(ParsedRecord::new(
                    self.next_id(),
                    reference,
                    record_type::SAFEPOINT,
                    ParsedPayload::JvmEvent(JvmEventPayload {
                        event_name: "safepoint".to_string(),
                        duration: duration_from_nanos(total),
                        timestamp: timestamp.cloned(),
                        fields,
                        ..Default::default()
                    }),
                    RecordQuality::verified(),
                ));
            }
            TagKind::Gc | TagKind::GcStart | TagKind::GcDetail => {
                // JVM 的**声明行**（GD-S03/S04 实测为 `[gc] Using G1`）既没有 GC ID，
                // 也没有时长与使用量，而且说的不是一次回收动作——它描述的是配置。
                // 把它当成 `GC_PHASE` 会有两个后果：阶段计数被启动期横幅撑大，
                // 以及收集器的原文措辞无处落库（WP-P3-007 的 Collector 归一化
                // 只能拿到我们推算的枚举值，拿不到「JVM 自己说它用了什么」）。
                // 动作名以 `Pause`/`Concurrent` 开头的行不参与该判定：那是真的阶段
                // 行（即使丢了 GC ID 也必须留在阶段桶里以便对账）。
                let activity = parsed.action.unwrap_or("");
                let declares = !(activity.starts_with("Pause")
                    || activity.contains("Concurrent")
                    || activity.contains("Collection"));
                if parsed.gc_id.is_none()
                    && parsed.duration_ns.is_none()
                    && parsed.usages.is_empty()
                    && declares
                {
                    let mut fields = vec![(
                        "tags".to_string(),
                        decorated.tags.unwrap_or_default().to_string(),
                    )];
                    fields.push(("message".to_string(), truncate_text(decorated.message, 512)));
                    if let Some(at) = decorated.message.find("Using ") {
                        let value = decorated.message[at + 6..]
                            .split_whitespace()
                            .next()
                            .unwrap_or_default();
                        fields.push(("collector_raw".to_string(), value.to_string()));
                    }
                    out.push(ParsedRecord::new(
                        self.next_id(),
                        reference,
                        record_type::GC_DIAGNOSTIC_METADATA,
                        ParsedPayload::JvmEvent(JvmEventPayload {
                            event_name: activity.to_string(),
                            timestamp: timestamp.cloned(),
                            fields,
                            ..Default::default()
                        }),
                        RecordQuality::verified(),
                    ));
                    return out;
                }
                let kind = parsed.record_type();
                // `close_line` 只意味着「该行的停顿语义已由 GC_EVENT + GC_PAUSE 交付」，
                // 并发阶段记录不属于任何停顿，不得顺带抑制（§9.5 第七类）。
                let suppress_phase = close_line && kind != record_type::CONCURRENT_PHASE;
                let mut quality = RecordQuality::verified();
                if parsed.gc_id.is_none() {
                    quality = quality.with_issue(ParseIssue::warning(
                        issue_codes::MISSING_REQUIRED_FIELD,
                        "该行没有 GC ID，未并入任何周期（§9.6 第五类）",
                    ));
                }
                if parsed.duration_unit_missing {
                    quality = quality.with_issue(ParseIssue::warning(
                        gc_issue::UNIT_UNKNOWN,
                        "该行末尾给了数字但没给单位，未换算为纳秒（§14.3 不猜单位）",
                    ));
                }
                if !parsed.extra_qualifiers.is_empty() {
                    for group in &parsed.extra_qualifiers {
                        quality = quality.with_issue(ParseIssue::warning(
                            issue_codes::UNKNOWN_SEMANTIC_FIELD,
                            format!("未识别的括号语法位 \"{group}\" 已原文保留，未映射为已知语义"),
                        ));
                    }
                }
                for extra in &decorated.extra {
                    quality = quality.with_issue(ParseIssue::warning(
                        issue_codes::UNKNOWN_SEMANTIC_FIELD,
                        format!("未识别的装饰器字段 \"{extra}\" 已保留"),
                    ));
                }
                let mut fields = vec![
                    (
                        "tags".to_string(),
                        decorated.tags.unwrap_or_default().to_string(),
                    ),
                    (
                        "level".to_string(),
                        decorated.level.unwrap_or("").to_string(),
                    ),
                    (
                        "action".to_string(),
                        parsed.action.unwrap_or("").to_string(),
                    ),
                ];
                if let Some(gc_id) = parsed.gc_id {
                    fields.push(("gc_id".to_string(), gc_id.to_string()));
                }
                if let Some(level) = &parsed.pause_level {
                    fields.push(("pause_level".to_string(), level.clone()));
                }
                if let Some(cause) = &parsed.cause {
                    fields.push(("cause".to_string(), cause.clone()));
                }
                if !parsed.extra_qualifiers.is_empty() {
                    fields.push((
                        "extra_qualifiers".to_string(),
                        parsed.extra_qualifiers.join("|"),
                    ));
                }
                for (label, triple) in &parsed.usages {
                    push_usage_fields(label, triple, &mut fields);
                }
                let record = ParsedRecord::new(
                    self.next_id(),
                    reference.clone(),
                    kind,
                    ParsedPayload::JvmEvent(JvmEventPayload {
                        event_name: parsed
                            .action
                            .unwrap_or(match tag {
                                TagKind::GcStart => "gc,start",
                                TagKind::Gc => "gc",
                                _ => "gc,detail",
                            })
                            .to_string(),
                        duration: duration_from_nanos(parsed.duration_ns),
                        timestamp: timestamp.cloned(),
                        fields,
                        ..Default::default()
                    }),
                    quality,
                );
                if parsed.duration_ns.is_some()
                    && kind == record_type::GC_PHASE
                    && !parsed.is_concurrent()
                    && !suppress_phase
                {
                    // 阶段自带实测时长：除 `GC_PHASE` 外再出一条 `GC_PAUSE`，
                    // 让「停顿序列」可直接按类型取用而不必先解 payload
                    let mut pause = record.clone();
                    pause.record_id = self.next_id();
                    pause.record_type = record_type::GC_PAUSE.to_string();
                    if let ParsedPayload::JvmEvent(payload) = &mut pause.payload {
                        payload
                            .fields
                            .push(("pause_source".to_string(), "PHASE".to_string()));
                    }
                    out.push(pause);
                }
                if !suppress_phase {
                    out.push(record);
                }
                out.extend(self.usage_records(line, timestamp, &parsed.usages));
            }
            TagKind::Other => {
                out.push(self.log_record(
                    line,
                    Some(decorated),
                    "带装饰器但与 GC 无关，按原文行保留",
                ));
                self.tally.unparsed_lines += 1;
                self.tally.unparsed_decorated += 1;
            }
        }
        out
    }

    /// 传统格式行的语义映射（一行一轮 GC，无 GC ID 必须留痕）。
    pub(crate) fn legacy_records(
        &mut self,
        line: &Line<'_>,
        legacy: &LegacyLine,
        timestamp: Option<ParsedTimestamp>,
    ) -> Vec<ParsedRecord> {
        let reference = self.reference(line);
        let mut quality = RecordQuality::verified().with_issue(ParseIssue::warning(
            issue_codes::MISSING_REQUIRED_FIELD,
            "传统格式无 GC ID，周期归属由同一行的语法边界确定",
        ));
        if legacy.duration_ns.is_none() {
            quality = quality.partial(gc_issue::DURATION_NOT_REPORTED);
        }
        let mut fields = vec![
            ("pause".to_string(), legacy.pause.clone()),
            (
                "format".to_string(),
                GcLogGeneration::Legacy.label().to_string(),
            ),
            ("collector".to_string(), self.collector.label().to_string()),
            ("gc_id_source".to_string(), "LINE_POSITION".to_string()),
        ];
        if let Some(cause) = &legacy.cause {
            fields.push(("cause".to_string(), cause.clone()));
        }
        if let Some(real_ns) = legacy.real_ns {
            fields.push(("real_ns".to_string(), real_ns.to_string()));
        }
        if let Some(uptime_ns) = legacy_uptime(&line.text) {
            fields.push(("uptime_ns".to_string(), uptime_ns.to_string()));
        }
        for (label, triple) in &legacy.usages {
            push_usage_fields(label, triple, &mut fields);
        }
        let event = ParsedRecord::new(
            self.next_id(),
            reference.clone(),
            record_type::GC_EVENT,
            ParsedPayload::JvmEvent(JvmEventPayload {
                event_name: format!("Legacy {}", legacy.pause),
                duration: duration_from_nanos(legacy.duration_ns),
                timestamp: timestamp.clone(),
                fields,
                ..Default::default()
            }),
            quality,
        );
        self.tally.cycles += 1;
        let mut out = vec![event];
        if legacy.duration_ns.is_some() {
            // 同周期级 `GC_PAUSE`：传统格式一行就是一轮，停顿的动作名就是 `pause`
            // （`GC` / `Full GC`），不带它下游只能把每次停顿判成 UNKNOWN_PAUSE。
            let pause_fields = vec![
                ("pause".to_string(), legacy.pause.clone()),
                ("action".to_string(), legacy.pause.clone()),
                ("collector".to_string(), self.collector.label().to_string()),
                (
                    "format".to_string(),
                    GcLogGeneration::Legacy.label().to_string(),
                ),
                ("pause_source".to_string(), "CYCLE".to_string()),
            ];
            let pause = ParsedRecord::new(
                self.next_id(),
                reference.clone(),
                record_type::GC_PAUSE,
                ParsedPayload::JvmEvent(JvmEventPayload {
                    event_name: format!("{} pause", legacy.pause),
                    duration: duration_from_nanos(legacy.duration_ns),
                    timestamp: timestamp.clone(),
                    fields: pause_fields,
                    ..Default::default()
                }),
                RecordQuality::verified(),
            );
            out.push(pause);
            self.tally.closed_cycles += 1;
        }
        let usages = legacy.usages.clone();
        out.extend(self.usage_records(line, timestamp.as_ref(), &usages));
        out
    }

    /// 关闭所有未收尾周期（轮转或文件结束），逐个产出 `PARTIAL` 的 `GC_EVENT`。
    pub(crate) fn close_open(
        &mut self,
        open: &mut Vec<Cycle>,
        lines: &[Line<'_>],
        reason: &'static str,
    ) -> Vec<ParsedRecord> {
        let mut out = Vec::new();
        if !lines.is_empty() {
            for cycle in open.drain(..) {
                let line = &lines[cycle.start_lineno.min(lines.len() - 1)];
                let timestamp = split_decorators(&line.text)
                    .as_ref()
                    .and_then(|decorated| self.parser.event_time(decorated, self.anchor));
                let mut closed = cycle;
                closed.closed = false;
                out.extend(self.cycle_records(&closed, line, timestamp, Some(reason)));
            }
        }
        out
    }
}

/// 把使用量写进事件字段（单位在名字里显式给出，§13.2 口径）。
fn push_usage_fields(label: &str, triple: &UsageTriple, fields: &mut Vec<(String, String)>) {
    let prefix = label.to_ascii_lowercase();
    if triple.before.value.is_empty() && triple.after.value.is_empty() {
        return;
    }
    fields.push((format!("{prefix}_before"), triple.before.value.clone()));
    fields.push((format!("{prefix}_after"), triple.after.value.clone()));
    fields.push((
        format!("{prefix}_before_unit"),
        SizeValue::unit_label(triple.before.unit).to_string(),
    ));
    fields.push((
        format!("{prefix}_after_unit"),
        SizeValue::unit_label(triple.after.unit).to_string(),
    ));
    if let Some(capacity) = &triple.capacity {
        fields.push((format!("{prefix}_capacity"), capacity.value.clone()));
        fields.push((
            format!("{prefix}_capacity_unit"),
            SizeValue::unit_label(capacity.unit).to_string(),
        ));
    }
    if let Some(bytes) = triple.after.as_bytes() {
        fields.push((format!("{prefix}_after_bytes"), bytes.to_string()));
    }
}
