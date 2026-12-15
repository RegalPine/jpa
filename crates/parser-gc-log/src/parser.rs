//! 解析器入口：`GcLogParser` 与会话状态机的四元接口实现。

use crate::error::{issue_codes, ParseIssue, ParserError, ParserResult};
use crate::input::{read_head, sha256_hex, ParserInput, ReadSeek};
use crate::options::ParseOptions;
use crate::sink::{BatchWriter, ParseSink};
use crate::timeconv::parse_iso8601_with;
use crate::traits::Parser;
use crate::*;
use jpa_kernel::{ClockDomainId, Duration, RawUnit, TimeScale, Timestamp, U64Range};
use jpa_parser_core::detector::detect_issue;

/// GC Log 解析器（§4.1 统一接口的 GC 实现）。
#[derive(Debug, Clone, Default)]
pub struct GcLogParser {
    /// 无时区时间戳的假定偏移秒数；`None` 表示**不猜**（结果只保留相对时间）
    pub naive_offset_sec: Option<i32>,
}

impl GcLogParser {
    /// 构造解析器（默认**不假定任何时区**）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 显式指定无时区时间戳的偏移秒数（调用方自己确认时区正确）。
    ///
    /// 默认不提供：GC 日志的无时区写法在跨时区机器上会整体偏移数小时，
    /// 与其猜一个 `+08:00`，不如承认「只有相对时间」（与 `timeconv` 同口径）。
    pub fn with_naive_offset(mut self, offset_sec: i32) -> Self {
        self.naive_offset_sec = Some(offset_sec);
        self
    }

    /// §9.3 阶段 1：格式识别。
    ///
    /// 只看结构事实：装饰器前缀 + `gc` 标签 → Unified；`[GC (` / `[Full GC` /
    /// `[Times: user=` → Legacy。仅仅出现「GC」字样**不**构成 GC 日志。
    pub fn classify(text: &str) -> Option<GcLogGeneration> {
        let mut unified = 0usize;
        let mut legacy = 0usize;
        for raw in text.lines().take(4096) {
            if let Some(decorated) = split_decorators(raw) {
                if matches!(
                    TagKind::classify(decorated.tags),
                    TagKind::Gc | TagKind::GcStart | TagKind::GcInit | TagKind::GcDetail
                ) {
                    unified += 1;
                }
            }
            if raw.contains("[Full GC") || raw.contains("[GC ") || raw.contains("[Times: user=") {
                legacy += 1;
            }
        }
        if unified >= legacy && unified > 0 {
            Some(GcLogGeneration::Unified)
        } else if legacy > 0 {
            Some(GcLogGeneration::Legacy)
        } else {
            None
        }
    }

    /// 从头部提取 JDK 主版本号（§6.3 GC Log 的版本识别重点）。
    pub fn jdk_major(text: &str) -> Option<u32> {
        for raw in text.lines().take(4096) {
            if let Some(at) = raw.find("Version: ") {
                let digits: String = raw[at + 9..]
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect();
                if !digits.is_empty() {
                    return digits.parse().ok();
                }
            }
            // 传统日志没有 Version 行；Legacy 证据必须与 [`Self::classify`] 同一套，
            // 否则会出现「判为 LEGACY 却认不出版本」的自相矛盾。GD-V2（JDK 8 + G1）
            // 实测暴露出这个缺口：它的回收行写 `0.256: [GC pause (G1 Evacuation Pause)`，
            // 该行并没有 `[GC (`（那是 Parallel/CMS 的字样）。
            if raw.contains("[Full GC")
                || raw.contains("PSYoungGen")
                || raw.contains("[GC ")
                || raw.contains("[Times: user=")
            {
                return Some(8);
            }
        }
        None
    }

    /// §9.3 阶段 2：版本识别 → 支持档位（§6.2 四条的判定入口）。
    ///
    /// 未实测但结构已知兼容的版本给 [`VersionSupport::Compatible`] 而**不是**
    /// `Full`：档位声明必须属实（§4.3），否则兼容性风险不会随结果传下去。
    pub fn version_support(
        generation: Option<GcLogGeneration>,
        jdk_major: Option<u32>,
    ) -> VersionSupport {
        let Some(generation) = generation else {
            return VersionSupport::Unsupported;
        };
        match generation {
            GcLogGeneration::Legacy => match jdk_major {
                Some(8) | None => VersionSupport::Full,
                Some(major) if major < 8 => VersionSupport::Compatible,
                Some(_) => VersionSupport::Experimental,
            },
            GcLogGeneration::Unified => match jdk_major {
                Some(9..=21) => VersionSupport::Full,
                Some(major) if major > 21 => VersionSupport::Compatible,
                Some(_) => VersionSupport::Experimental,
                None => VersionSupport::Compatible,
            },
        }
    }

    /// §9.3 阶段 3：Tokenization（只切行、只算字节偏移，不判语义）。
    pub fn tokenize(bytes: &[u8]) -> Vec<Line<'_>> {
        let mut lines = Vec::new();
        let mut start = 0usize;
        let mut lineno = 0usize;
        for (index, byte) in bytes.iter().enumerate() {
            if *byte == b'\n' {
                let mut slice = &bytes[start..index];
                if slice.last() == Some(&b'\r') {
                    slice = &slice[..slice.len() - 1];
                }
                lines.push(Line {
                    lineno,
                    byte_start: start as u64,
                    byte_end: index as u64 + 1,
                    text: to_cow(slice),
                });
                lineno += 1;
                start = index + 1;
            }
        }
        if start < bytes.len() {
            lines.push(Line {
                lineno,
                byte_start: start as u64,
                byte_end: bytes.len() as u64,
                text: to_cow(&bytes[start..]),
            });
        }
        lines
    }

    /// 双时间轴锚点（阶段 4 的前置：先建锚，缺墙钟的行才能带不确定度换算）。
    pub(crate) fn build_anchor(&self, lines: &[Line<'_>]) -> Anchor {
        let mut anchor = Anchor::default();
        for line in lines {
            if let Some(decorated) = split_decorators(&line.text) {
                let (Some(wall), Some(uptime)) = (decorated.wall, decorated.uptime_ns) else {
                    continue;
                };
                if let Some(instant) = parse_iso8601_with(wall, self.naive_offset_sec) {
                    if let Some(epoch_ns) = instant.epoch_ns {
                        anchor.observe(epoch_ns, uptime);
                    }
                }
                continue;
            }
            // 传统格式开了 `PrintGCDateStamps`：`2026-…-0800: 0.105: [GC …` 行首就带
            // 墙钟 + 秒表。不采进锚点，整份 jdk8 日志就没有绝对时间（GC 分臂
            // 指标因此全空）。
            let Some(wall) = legacy_date_stamp(&line.text) else {
                continue;
            };
            let Some(uptime) = legacy_uptime(&line.text) else {
                continue;
            };
            if let Some(instant) = parse_iso8601_with(wall, self.naive_offset_sec) {
                if let Some(epoch_ns) = instant.epoch_ns {
                    anchor.observe(epoch_ns, uptime);
                }
            }
        }
        anchor
    }

    /// §9.3 阶段 4/5 的行处理：返回该行产出的记录（**不直接写 Sink**）。
    pub(crate) fn event_time(
        &self,
        decorated: &Decorators<'_>,
        anchor: Anchor,
    ) -> Option<ParsedTimestamp> {
        // 1) 有墙钟：直接按 ISO-8601；无时区且未假定偏移时不产出绝对时间
        if let Some(wall) = decorated.wall {
            let Some(instant) = parse_iso8601_with(wall, self.naive_offset_sec) else {
                return Some(ParsedTimestamp {
                    raw: Some(wall.to_string()),
                    raw_unit: RawUnit::Unknown,
                    normalized: None,
                    precision: None,
                    clock_domain: Some(ClockDomainId::host_wall_clock()),
                    monotonic_nanos: decorated.uptime_ns,
                    conversion_note: Some("墙钟文本无法解析，未产出绝对时间".to_string()),
                });
            };
            let precision = Duration::from_nanos(instant.precision_ns().max(1));
            let normalized = instant.epoch_ns.map(|epoch_ns| {
                Box::new(
                    Timestamp::from_raw(
                        epoch_ns,
                        RawUnit::Nanosecond,
                        ClockDomainId::host_wall_clock(),
                        TimeScale::UnixTime,
                    )
                    .with_uncertainty(precision),
                )
            });
            let drift = anchor.drift_ns();
            let note = if instant.explicit_zone {
                (drift > 0).then(|| {
                    format!(
                        "双时间轴锚点观测漂移 {drift} ns（{}）",
                        gc_issue::TIME_ANCHOR_DRIFT
                    )
                })
            } else {
                Some("墙钟无时区标记，按调用方假定的偏移解释；未假定时不产出绝对时间".to_string())
            };
            return Some(ParsedTimestamp {
                raw: Some(wall.to_string()),
                raw_unit: match instant.frac_digits {
                    0 => RawUnit::Second,
                    1..=3 => RawUnit::Millisecond,
                    4..=6 => RawUnit::Microsecond,
                    _ => RawUnit::Nanosecond,
                },
                normalized,
                precision: Some(precision),
                clock_domain: Some(ClockDomainId::host_wall_clock()),
                monotonic_nanos: decorated.uptime_ns,
                conversion_note: note,
            });
        }
        // 2) 只有单调轴：有锚点则换算并带不确定度
        let uptime_ns = decorated.uptime_ns?;
        let Some(base) = anchor.base_ns() else {
            return Some(ParsedTimestamp {
                raw: None,
                raw_unit: RawUnit::Nanosecond,
                normalized: None,
                precision: Some(Duration::from_nanos(1_000_000)),
                clock_domain: Some(ClockDomainId::new("jvm-uptime")),
                monotonic_nanos: Some(uptime_ns),
                conversion_note: Some(
                    "该行只有 JVM 单调轴且日志内无墙钟锚点，未产出绝对时间".to_string(),
                ),
            });
        };
        // 单调轴本身是 ns 精度，误差来自「墙钟 - 单调」锚点的漂移量
        let uncertainty = Duration::from_nanos(anchor.drift_ns().saturating_add(1_000_000).max(1));
        let Some(absolute_ns) = base.checked_add(uptime_ns) else {
            // 锚点加单调轴超出 i64 纳秒：宁可不产出绝对时刻，也不回绕成一个假时间。
            return Some(ParsedTimestamp {
                raw: None,
                raw_unit: RawUnit::Nanosecond,
                normalized: None,
                precision: Some(uncertainty),
                clock_domain: Some(ClockDomainId::new("jvm-uptime")),
                monotonic_nanos: Some(uptime_ns),
                conversion_note: Some(format!(
                    "锚点 {base} ns 与单调轴 {uptime_ns} ns 之和超出 i64 纳秒可表示范围，未产出绝对时间"
                )),
            });
        };
        Some(ParsedTimestamp {
            raw: None,
            raw_unit: RawUnit::Nanosecond,
            normalized: Some(Box::new(
                Timestamp::from_raw(
                    absolute_ns,
                    RawUnit::Nanosecond,
                    ClockDomainId::host_wall_clock(),
                    TimeScale::UnixTime,
                )
                .with_uncertainty(uncertainty),
            )),
            precision: Some(uncertainty),
            clock_domain: Some(ClockDomainId::host_wall_clock()),
            monotonic_nanos: Some(uptime_ns),
            conversion_note: Some(format!(
                "墙钟缺失，由单调轴经双时间轴锚点换算（样本 {}，漂移 {} ns），已标注 {}",
                anchor.samples,
                anchor.drift_ns(),
                gc_issue::TIME_ANCHOR_DRIFT
            )),
        })
    }
}

impl Parser for GcLogParser {
    fn descriptor(&self) -> ParserDescriptor {
        ParserDescriptor::new(
            GC_LOG_PARSER_ID,
            "GC Log（JDK 统一日志 + 传统格式）",
            GC_LOG_PARSER_VERSION,
            DataFormat::GcLog,
        )
        .with_version(
            FormatVersion::numeric(8, 0),
            VersionSupport::Full,
            "JDK 8 传统格式（[GC/[Full GC 语法）实测",
        )
        .with_version(
            FormatVersion::numeric(9, 0),
            VersionSupport::Full,
            "Unified Logging 起点，装饰器语法",
        )
        .with_version(
            FormatVersion::numeric(11, 0),
            VersionSupport::Full,
            "统一日志成熟格式实测",
        )
        .with_version(
            FormatVersion::numeric(17, 0),
            VersionSupport::Full,
            "统一日志成熟格式实测",
        )
        .with_version(
            FormatVersion::numeric(21, 0),
            VersionSupport::Full,
            "GD-002（JDK 21.0.2）真实样本实测",
        )
        .with_capabilities(ParserCapabilities {
            streaming: true,
            incremental: true,
            random_access: false,
            parallel: false,
            resumable: true,
            partial_result: true,
            requires_index: false,
        })
    }

    fn detect(&self, input: &mut dyn ReadSeek) -> ParserResult<DetectionResult> {
        let head = read_head(input, 16 * 1024)?;
        let text = String::from_utf8_lossy(&head);
        let Some(generation) = Self::classify(&text) else {
            // 只看到 GC 语句内容、没有可判定的语法结构 → 第 5 级证据，不具决定性
            if text.contains("Pause Young") || text.contains("Pause Full") {
                return Ok(DetectionResult {
                    format: DataFormat::GcLog,
                    evidence: DetectEvidence::Content,
                    version: None,
                    support: VersionSupport::Experimental,
                    issues: vec![ParseIssue::warning(
                        detect_issue::ONLY_SECONDARY_EVIDENCE,
                        "只有 GC 语句内容特征、无装饰器或 [GC 语法，判定不具决定性",
                    )],
                    // 识别窗口内的首行时间戳属于事件时间，采集时刻统一由 R2
                    // （JvmRuntimeIdentity）口径承载，不在 detect 层兼职
                    source_timestamp_ms: None,
                });
            }
            return Err(ParserError::InvalidFormat(
                "未见统一日志装饰器或 [GC/[Full GC 语法，不是 GC 日志".to_string(),
            ));
        };
        let major = Self::jdk_major(&text);
        let support = Self::version_support(Some(generation), major);
        let version = match (generation, major) {
            (GcLogGeneration::Unified, Some(major)) => {
                FormatVersion::numeric(major, 0).with_raw(format!("unified/JDK {major}"))
            }
            (GcLogGeneration::Unified, None) => FormatVersion::opaque("unified/unknown-jdk"),
            (GcLogGeneration::Legacy, Some(major)) => {
                FormatVersion::numeric(major, 0).with_raw(format!("legacy/JDK {major}"))
            }
            (GcLogGeneration::Legacy, None) => FormatVersion::opaque("legacy/pre-9"),
        };
        let mut issues = Vec::new();
        if matches!(
            support,
            VersionSupport::Compatible | VersionSupport::Experimental
        ) {
            issues.push(ParseIssue::warning(
                issue_codes::UNSUPPORTED_VERSION,
                format!(
                    "{} 版本未在支持矩阵内（JDK {major:?}），按 {} 处理并标注风险",
                    generation.label(),
                    support.label()
                ),
            ));
        }
        if major.is_none() {
            issues.push(ParseIssue::warning(
                issue_codes::UNKNOWN_SEMANTIC_FIELD,
                "日志内未出现 JDK 版本行，版本判定依据仅为格式结构",
            ));
        }
        Ok(DetectionResult {
            format: DataFormat::GcLog,
            // 装饰器前缀是逐行格式头，足以单独判定（§6.1 第 3 级）
            evidence: DetectEvidence::Header,
            version: Some(version),
            support,
            issues,
            source_timestamp_ms: None,
        })
    }

    fn validate(
        &self,
        input: &mut dyn ReadSeek,
        _options: &ParseOptions,
    ) -> ParserResult<ValidationResult> {
        let head = read_head(input, 64 * 1024)?;
        let text = String::from_utf8_lossy(&head);
        let Some(generation) = Self::classify(&text) else {
            return Ok(ValidationResult {
                ok: false,
                input_size: None,
                estimated_records: None,
                issues: vec![ParseIssue::error(
                    detect_issue::NO_PARSER,
                    "头部 64 KiB 内未出现 GC 日志语法，无法确认可解析",
                )],
            });
        };
        let major = Self::jdk_major(&text);
        let support = Self::version_support(Some(generation), major);
        let mut issues = Vec::new();
        if !support.allows_parsing() {
            issues.push(ParseIssue::fatal(
                issue_codes::UNSUPPORTED_VERSION,
                format!("{} 版本结构不兼容，必须拒绝解析", generation.label()),
            ));
        }
        let decorated = text
            .lines()
            .filter(|raw| split_decorators(raw).is_some())
            .count();
        let total = text.lines().count().max(1);
        if generation == GcLogGeneration::Unified && decorated * 4 < total {
            issues.push(ParseIssue::warning(
                gc_issue::UNDECORATED_LINE,
                format!("统一日志中仅 {decorated}/{total} 行带装饰器，可能存在多行事件或截断"),
            ));
        }
        Ok(ValidationResult {
            ok: support.allows_parsing(),
            input_size: None,
            // 只读了头部，整份行数未知：宁可 None，也不按头部比例编一个估计值
            estimated_records: None,
            issues,
        })
    }

    fn parse(
        &self,
        mut input: ParserInput,
        options: ParseOptions,
        sink: &mut dyn ParseSink,
    ) -> ParserResult<ParseReport> {
        options.validate()?;
        let started = Timestamp::now();
        let input_size = input.size_hint().unwrap_or(0);
        let source_id = input.label();
        let bytes = input.read_limited(options.memory_limit_bytes)?;
        // 合法 UTF-8（绝大多数输入）时借用 `bytes`，不再整份复制一遍；只有含非法字节时才分配。
        let text = String::from_utf8_lossy(&bytes);
        let Some(generation) = Self::classify(&text) else {
            return Err(ParserError::InvalidFormat(
                "输入不含可识别的 GC 日志语法（§6.2 结构不兼容必须拒绝）".to_string(),
            ));
        };
        let major = Self::jdk_major(&text);
        let support = Self::version_support(Some(generation), major);
        if !support.allows_parsing() {
            return Err(ParserError::UnsupportedVersion(format!(
                "{} 且 JDK 版本 {major:?} 落在不支持档位",
                generation.label()
            )));
        }
        let format_version = format!(
            "{}-jdk-{}",
            generation.label(),
            major.map_or_else(|| "unknown".to_string(), |major| major.to_string())
        );
        let mut metadata = ParseMetadata::started(
            format!("parse-{}", jpa_kernel::Uuid::now_v7()),
            source_id.clone(),
            GC_LOG_PARSER_ID,
            GC_LOG_PARSER_VERSION,
            DataFormat::GcLog,
            input_size,
            started.clone(),
        );
        metadata.format_version = Some(format_version.clone());
        let options_fingerprint = options.fingerprint();
        metadata.options_fingerprint = Some(options_fingerprint.clone());
        metadata.input_sha256 = Some(sha256_hex(&bytes));
        metadata.producer_label = Some(
            match generation {
                GcLogGeneration::Unified => "jdk-unified-logging:-Xlog:gc*,safepoint",
                GcLogGeneration::Legacy => "hotspot:-XX:+PrintGCDetails",
            }
            .to_string(),
        );

        let lines = Self::tokenize(&bytes);
        let anchor = self.build_anchor(&lines);
        let mut session = Session {
            parser: self,
            options_fingerprint,
            source_id: source_id.clone(),
            format_version: format_version.clone(),
            anchor,
            collector: Collector::Unknown,
            seq: 0,
            tally: Tally::default(),
        };
        if anchor.drift_ns() > 0 {
            session.tally.issues.push(ParseIssue::warning(
                gc_issue::TIME_ANCHOR_DRIFT,
                format!(
                    "墙钟与单调轴的锚点漂移 {} ns（样本 {}），单调轴换算结果带同量不确定度",
                    anchor.drift_ns(),
                    anchor.samples
                ),
            ));
        }
        let mut writer = BatchWriter::new(sink, &options, started.clone());
        let mut open: Vec<Cycle> = Vec::new();
        let mut segment: u64 = 0u64;
        let mut last_uptime: Option<i64> = None;
        let mut cancelled = false;

        for line in &lines {
            if options.is_cancelled() {
                cancelled = true;
                break;
            }
            session.tally.last_byte = line.byte_end;
            if line.text.trim().is_empty() {
                session.tally.counts.skipped += 1;
                continue;
            }
            let decorated = split_decorators(&line.text);
            let timestamp = decorated
                .as_ref()
                .and_then(|value| self.event_time(value, anchor));
            // 轮转判定：单调轴明显回退 → 新段，且不跨段合并周期（§9.6 第二类）
            if let Some(uptime) = decorated.as_ref().and_then(|value| value.uptime_ns) {
                if let Some(previous) = last_uptime {
                    // 写成「回退量 > 容忍度」而不是「uptime + 容忍度 < previous」：
                    // 后者在 uptime 逼近 i64::MAX 时加法先溢出（fuzz 现场
                    // `parser.rs:516`），饱和进来到这里的路径已被 tokenizer 收紧，
                    // 但这条判定本身必须对任意 i64 输入都是全函数。
                    if previous.saturating_sub(uptime) > ROTATION_TOLERANCE_NS {
                        segment += 1;
                        session.tally.rotations += 1;
                        session.tally.issues.push(ParseIssue::warning(
                            gc_issue::LOG_ROTATION,
                            format!(
                                "第 {} 行单调轴由 {previous} ns 回退到 {uptime} ns，判为日志轮转/拼接，开启第 {} 段并关闭未收尾周期",
                                line.lineno + 1,
                                segment + 1
                            ),
                        ));
                        let drained = session.close_open(&mut open, &lines, gc_issue::LOG_ROTATION);
                        session.emit(&mut writer, drained, &started)?;
                    }
                }
                last_uptime = Some(uptime);
            }
            if let Some(found) = Collector::detect(&line.text).known() {
                session.collector = found;
            }
            let records = match (&decorated, generation) {
                (Some(decorated), GcLogGeneration::Unified) => {
                    let tag = TagKind::classify(decorated.tags);
                    let parsed = UnifiedLine::parse(decorated.message);
                    // §9.4 按 GC ID 合并：开始行开周期，收尾行带时长闭周期
                    match tag {
                        TagKind::GcStart => {
                            if let Some(cycle) = open
                                .iter_mut()
                                .find(|cycle| cycle.gc_id.is_some() && cycle.gc_id == parsed.gc_id)
                            {
                                cycle.phases += 1;
                                cycle.end_lineno = line.lineno;
                                cycle.end_byte = line.byte_end;
                            } else {
                                let mut cycle = Cycle::open(parsed.gc_id, segment, line);
                                cycle.action = parsed.action.unwrap_or("unknown").to_string();
                                cycle.cause = parsed.cause.clone();
                                cycle.pause_level = parsed.pause_level.clone();
                                cycle.concurrent = parsed.is_concurrent();
                                cycle.start_timestamp = timestamp.clone();
                                open.push(cycle);
                            }
                        }
                        TagKind::Gc | TagKind::GcDetail => {
                            // §9.4：只有「GC 概要行」才能闭周期。并发阶段明细行
                            // （如 `GC(2) Concurrent Mark From Roots 12.345ms`）同样带
                            // 时长，但它不是本轮 GC 的结束——误判会把一个并发周期
                            // 拆成多轮 GC，直接违反 §9.4「不能将每一行日志当成独立 GC」。
                            let is_close = tag == TagKind::Gc
                                && !parsed.is_concurrent()
                                && (parsed.duration_ns.is_some() || !parsed.usages.is_empty());
                            if let Some(index) = open.iter().position(|cycle| {
                                cycle.gc_id.is_some() && cycle.gc_id == parsed.gc_id
                            }) {
                                let cycle = &mut open[index];
                                cycle.phases += 1;
                                cycle.end_lineno = line.lineno;
                                cycle.end_byte = line.byte_end;
                                for (label, triple) in &parsed.usages {
                                    if label == "heap" && cycle.heap.is_none() {
                                        cycle.heap = Some(triple.clone());
                                    }
                                }
                                if is_close {
                                    cycle.duration_ns = parsed.duration_ns;
                                    cycle.end_timestamp = timestamp.clone();
                                    cycle.closed = true;
                                    let cycle = open.remove(index);
                                    let records = session.cycle_records(
                                        &cycle,
                                        line,
                                        timestamp.clone(),
                                        None,
                                    );
                                    let mut merged = session.unified_records(
                                        line,
                                        decorated,
                                        &parsed,
                                        tag,
                                        timestamp.as_ref(),
                                        true,
                                    );
                                    merged.extend(records);
                                    session.emit(&mut writer, merged, &started)?;
                                    continue;
                                }
                            } else if is_close {
                                // 只有结束没有开始（§9.6 第六类）：据实建周期并留痕
                                let mut cycle = Cycle::open(parsed.gc_id, segment, line);
                                cycle.action = parsed.action.unwrap_or("unknown").to_string();
                                cycle.cause = parsed.cause.clone();
                                cycle.pause_level = parsed.pause_level.clone();
                                cycle.duration_ns = parsed.duration_ns;
                                cycle.concurrent = parsed.is_concurrent();
                                cycle.end_timestamp = timestamp.clone();
                                cycle.heap = parsed
                                    .usages
                                    .iter()
                                    .find(|(label, _)| label == "heap")
                                    .map(|(_, triple)| triple.clone());
                                cycle.closed = true;
                                session.tally.issues.push(ParseIssue::warning(
                                    gc_issue::CYCLE_UNCLOSED,
                                    format!(
                                        "GC({}) 只见收尾行、未见开始行，开始侧时间不可知",
                                        parsed
                                            .gc_id
                                            .map_or_else(|| "?".to_string(), |id| id.to_string())
                                    ),
                                ));
                                let records =
                                    session.cycle_records(&cycle, line, timestamp.clone(), None);
                                let mut merged = session.unified_records(
                                    line,
                                    decorated,
                                    &parsed,
                                    tag,
                                    timestamp.as_ref(),
                                    true,
                                );
                                merged.extend(records);
                                session.emit(&mut writer, merged, &started)?;
                                continue;
                            }
                        }
                        _ => {}
                    }
                    session.unified_records(
                        line,
                        decorated,
                        &parsed,
                        tag,
                        timestamp.as_ref(),
                        false,
                    )
                }
                (Some(decorated), GcLogGeneration::Legacy) => {
                    // 传统格式带装饰器（JDK 9 迁移期混排）：按统一日志处理
                    let parsed = UnifiedLine::parse(decorated.message);
                    session.unified_records(
                        line,
                        decorated,
                        &parsed,
                        TagKind::classify(decorated.tags),
                        timestamp.as_ref(),
                        false,
                    )
                }
                (None, _) => {
                    if let Some(legacy) = LegacyLine::parse(&line.text) {
                        let time = legacy_uptime(&line.text).and_then(|uptime_ns| {
                            let base = anchor.base_ns()?;
                            let uncertainty = Duration::from_nanos(
                                anchor.drift_ns().saturating_add(1_000_000).max(1),
                            );
                            // 同 event_time 的单调轴分支：超出 i64 纳秒就不产出绝对时刻。
                            let absolute = base.checked_add(uptime_ns);
                            let note = match absolute {
                                Some(_) => format!(
                                    "传统格式只有 JVM 秒表，经双时间轴锚点换算（漂移 {} ns）",
                                    anchor.drift_ns()
                                ),
                                None => format!(
                                    "传统格式只有 JVM 秒表，但锚点 {base} ns 与秒表 {uptime_ns} ns 之和超出 i64 纳秒可表示范围，未产出绝对时间"
                                ),
                            };
                            Some(ParsedTimestamp {
                                raw: None,
                                raw_unit: RawUnit::Nanosecond,
                                normalized: absolute.map(|absolute_ns| {
                                    Box::new(
                                        Timestamp::from_raw(
                                            absolute_ns,
                                            RawUnit::Nanosecond,
                                            ClockDomainId::host_wall_clock(),
                                            TimeScale::UnixTime,
                                        )
                                        .with_uncertainty(uncertainty),
                                    )
                                }),
                                precision: Some(uncertainty),
                                clock_domain: Some(ClockDomainId::host_wall_clock()),
                                monotonic_nanos: Some(uptime_ns),
                                conversion_note: Some(note),
                            })
                        });
                        session.legacy_records(line, &legacy, time)
                    } else {
                        session.tally.unparsed_lines += 1;
                        vec![session.log_record(
                            line,
                            None,
                            "该行无装饰器也不符合传统 GC 语法，原文已保留",
                        )]
                    }
                }
            };
            session.emit(&mut writer, records, &started)?;
            if options.errors_exhausted(session.tally.counts.failed) {
                session.tally.issues.push(ParseIssue::error(
                    issue_codes::RESOURCE_LIMIT_EXCEEDED,
                    format!("问题数达到上限 {}，提前终止解析", options.max_errors),
                ));
                session.tally.first_partial_byte = Some(line.byte_end);
                break;
            }
        }

        // 收尾：未闭合周期一律 PARTIAL，且**不补造时长**（§9.6 末句）
        let drained = session.close_open(&mut open, &lines, gc_issue::CYCLE_UNCLOSED);
        session.emit(&mut writer, drained, &started)?;

        if cancelled {
            writer.flush(Timestamp::now())?;
            return Err(ParserError::Cancelled);
        }
        let counts = session.tally.counts;
        let affected_range = session
            .tally
            .first_partial_byte
            .and_then(|start| U64Range::new(start, session.tally.last_byte.max(start + 1)).ok());
        let mut issues = session.tally.issues.clone();
        if !bytes.is_empty() && *bytes.last().unwrap_or(&b'\n') != b'\n' {
            issues.push(ParseIssue::warning(
                issue_codes::FILE_TRUNCATED,
                "文件末行无换行符，最后一条记录可能被截断",
            ));
        }
        if session.tally.unparsed_lines > 0 {
            issues.push(ParseIssue::warning(
                gc_issue::UNPARSED_LINE,
                format!(
                    "{} 行未映射为 GC 语义，已按 UNPARSED_LINE 原文保留（§13.3 不静默丢弃；其\
                    中 {} 行带完整装饰器、{} 行无装饰器）",
                    session.tally.unparsed_lines,
                    session.tally.unparsed_decorated,
                    session
                        .tally
                        .unparsed_lines
                        .saturating_sub(session.tally.unparsed_decorated)
                ),
            ));
        }
        if session.collector == Collector::Unknown {
            issues.push(ParseIssue::warning(
                issue_codes::UNKNOWN_SEMANTIC_FIELD,
                "日志内未出现可判定收集器的字样，收集器标记为 UNKNOWN",
            ));
        }
        if session.anchor.rejected > 0 {
            // 锚点样本被剔除必须披露：样本数少了会直接改变换算出的绝对时刻与不确定度。
            issues.push(ParseIssue::warning(
                gc_issue::TIME_ANCHOR_DRIFT,
                format!(
                    "{} 行的「墙钟 − 单调」差值超出 i64 纳秒可表示范围，已剔除出双时间轴锚点（剩余样本 {}）",
                    session.anchor.rejected, session.anchor.samples
                ),
            ));
        }
        metadata.finish(Timestamp::now(), &counts, session.tally.last_byte);
        let confidence_limit = if session.tally.rotations > 0 {
            Some(format!(
                "检测到 {} 次日志轮转/拼接，跨段记录未合并",
                session.tally.rotations
            ))
        } else if session.tally.first_partial_byte.is_some() {
            Some("存在未收尾的 GC 周期，时长未由原始日志给出".to_string())
        } else if session.tally.unparsed_lines > 0 {
            Some(format!(
                "{} 行未能映射 GC 语义，已按原文保留",
                session.tally.unparsed_lines
            ))
        } else {
            None
        };
        let batches_written = writer.flushed();
        writer.finish(metadata.clone(), Timestamp::now())?;
        Ok(ParseReport {
            counts,
            affected_range,
            confidence_limit,
            metadata,
            issues,
            batches_written,
            support,
        })
    }
}
