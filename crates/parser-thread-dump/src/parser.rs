//! 解析器入口：`ThreadDumpParser` 与 `Parser` trait 实现。

use crate::error::{issue_codes, ParseIssue, ParserError, ParserResult};
use crate::input::{read_head, sha256_hex, truncate_text, ParserInput, ReadSeek};
use crate::options::ParseOptions;
use crate::sink::{BatchWriter, ParseSink};
use crate::timeconv::{parse_iso8601_with, to_parsed_timestamp};
use crate::traits::Parser;
use crate::*;
use jpa_kernel::{ClockDomainId, RawUnit, TimeScale, Timestamp, U64Range};
use jpa_parser_core::detector::detect_issue;

/// Thread Dump 解析器（§4.1 统一接口的 Thread Dump 实现）。
#[derive(Debug, Clone, Default)]
pub struct ThreadDumpParser {
    /// 无时区 dump 时刻的假定偏移秒；`None` 表示**不猜**，只保留原文
    pub naive_offset_sec: Option<i32>,
}

impl ThreadDumpParser {
    /// 构造解析器（默认不假定任何时区）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 显式指定无时区时间戳的偏移秒数（调用方自己确认时区正确）。
    pub fn with_naive_offset(mut self, offset_sec: i32) -> Self {
        self.naive_offset_sec = Some(offset_sec);
        self
    }

    /// §10.2 Thread State 的映射入口：把 dump 里的状态词映射为 §10.3 七档标签。
    ///
    /// 单独暴露是为了让下游（`analysis` 的线程诊断）复用同一口径，避免两处各写
    /// 一份状态字符串匹配。
    pub fn state_label(token: &str) -> &'static str {
        ThreadState::parse(token).map_or(ThreadState::Unknown.label(), ThreadState::label)
    }

    /// 把 dump 时刻原文转成 [`ParsedTimestamp`]。
    ///
    /// 无时区且未指定偏移时给出 `normalized = None` 并写明依据：**不**退化成 UTC，
    /// 因为 thread dump 的 `2026-11-28 22:29:04` 是本机墙钟，按 UTC 解释会整体
    /// 偏移数小时，比「没有绝对时间」更糟。
    pub(crate) fn dump_time(&self, raw: &str) -> ParsedTimestamp {
        let trimmed = raw.trim();
        let instant = parse_iso8601_with(trimmed, self.naive_offset_sec);
        match instant {
            Some(instant) => {
                let note = match (instant.explicit_zone, self.naive_offset_sec) {
                    (true, _) => Some("时区由原文显式给出".to_string()),
                    (false, Some(offset)) => Some(format!(
                        "原文无时区，按调用方指定偏移 {offset:+} 秒换算（跨时区读取需复核）"
                    )),
                    (false, None) => {
                        Some("原文无时区且未指定偏移，不猜绝对时刻，仅保留相对语义".to_string())
                    }
                };
                to_parsed_timestamp(
                    trimmed,
                    instant,
                    ClockDomainId::host_wall_clock(),
                    TimeScale::UnixTime,
                    note,
                )
            }
            None => ParsedTimestamp {
                raw: Some(truncate_text(trimmed, 64)),
                raw_unit: RawUnit::Unknown,
                normalized: None,
                precision: None,
                clock_domain: Some(ClockDomainId::host_wall_clock()),
                monotonic_nanos: None,
                conversion_note: Some("无法按 ISO 8601 解析，原文已保留".to_string()),
            },
        }
    }
}

impl Parser for ThreadDumpParser {
    fn descriptor(&self) -> ParserDescriptor {
        ParserDescriptor::new(
            THREAD_DUMP_PARSER_ID,
            "Thread Dump（HotSpot / jstack / kill -3）",
            THREAD_DUMP_PARSER_VERSION,
            DataFormat::ThreadDump,
        )
        .with_version(
            FormatVersion::numeric(8, 0),
            VersionSupport::Full,
            "JDK 8 传统 dump 语法（`- waiting to lock`/`Locked ownable synchronizers`）",
        )
        .with_version(
            FormatVersion::numeric(11, 0),
            VersionSupport::Full,
            "标题行 + 线程头 `tid=/nid=` 形式",
        )
        .with_version(
            FormatVersion::numeric(17, 0),
            VersionSupport::Full,
            "同 JDK 11 形式，栈帧带模块名 `java.base@17/`",
        )
        .with_version(
            FormatVersion::numeric(21, 0),
            VersionSupport::Full,
            "GD-003（JDK 21.0.2 / Darwin arm64）真实样本实测",
        )
        .with_version(
            FormatVersion::numeric(25, 0),
            VersionSupport::Experimental,
            "§10.1 要求支持但暂无样本，按格式推导保留（虚拟线程档位待验证）",
        )
        .with_capabilities(ParserCapabilities {
            streaming: true,
            incremental: true,
            random_access: false,
            parallel: false,
            resumable: false,
            partial_result: true,
            requires_index: false,
        })
    }

    fn detect(&self, input: &mut dyn ReadSeek) -> ParserResult<DetectionResult> {
        let head = read_head(input, 16 * 1024)?;
        let text = String::from_utf8_lossy(&head).into_owned();
        let mut issues = Vec::new();
        if std::str::from_utf8(&head).is_err() {
            issues.push(ParseIssue::warning(
                issue_codes::INVALID_ENCODING,
                "头部含非 UTF-8 字节，已按 lossy 转换识别；行偏移以转换后文本计",
            ));
        }
        let titled = text.contains(DUMP_TITLE);
        let has_state_line = text.contains("java.lang.Thread.State:");
        // 线程头模式：行首引号 + 头部含 `tid=` 或 `prio=`（明确形状，不用通配正则）
        let has_thread_header = text.lines().any(|line| {
            ThreadHeader::parse(line).is_some()
                && (line.contains("tid=") || line.contains("prio=") || line.contains("nid="))
        });
        if !titled && !has_state_line && !has_thread_header {
            return Err(ParserError::InvalidFormat(
                "未见 `Full thread dump` 标题、`java.lang.Thread.State:` 行或线程头，\
                 不是 Thread Dump（§6.1 证据不足）"
                    .to_string(),
            ));
        }
        let major = text.lines().find_map(|line| {
            line.trim()
                .starts_with(DUMP_TITLE)
                .then(|| parse_title(line.trim()).1)
                .flatten()
        });
        let support = if titled {
            version_support(major)
        } else {
            // 只有内容特征而无格式标题：第 5 级证据，不具决定性（§6.1）
            issues.push(ParseIssue::warning(
                detect_issue::ONLY_SECONDARY_EVIDENCE,
                "未见 `Full thread dump` 标题行，仅由线程状态行/线程头判定，结论不具决定性",
            ));
            VersionSupport::Experimental
        };
        let version = match major {
            Some(major) => {
                FormatVersion::numeric(major, 0).with_raw(format!("hotspot/jdk-{major}"))
            }
            None => FormatVersion::opaque("hotspot/unknown-jdk"),
        };
        if major.is_none() && titled {
            issues.push(ParseIssue::warning(
                issue_codes::UNKNOWN_SEMANTIC_FIELD,
                "标题行括号内未出现可解析的版本号，JDK 版本标记为未知",
            ));
        }
        Ok(DetectionResult {
            format: DataFormat::ThreadDump,
            evidence: if titled {
                DetectEvidence::Header
            } else {
                DetectEvidence::Content
            },
            version: Some(version),
            support,
            issues,
            // #1 线程转储的采集时刻在 VM_METADATA 表里，需全量解析才可拿到；
            // detect 层不做兼职，该字段统一由 R2（JvmRuntimeIdentity）口径承载
            source_timestamp_ms: None,
        })
    }

    fn validate(
        &self,
        input: &mut dyn ReadSeek,
        _options: &ParseOptions,
    ) -> ParserResult<ValidationResult> {
        let head = read_head(input, 64 * 1024)?;
        let text = String::from_utf8_lossy(&head).into_owned();
        let lines = split_lines(&text);
        let blocks = lines
            .iter()
            .filter(|line| ThreadHeader::parse(line.text).is_some())
            .count();
        let titled = lines
            .iter()
            .any(|line| line.text.trim().starts_with(DUMP_TITLE));
        let mut issues = Vec::new();
        if blocks == 0 && !titled {
            return Ok(ValidationResult {
                ok: false,
                input_size: None,
                estimated_records: None,
                issues: vec![ParseIssue::error(
                    detect_issue::NO_PARSER,
                    "头部 64 KiB 内既无线程头也无 dump 标题，无法确认可解析",
                )],
            });
        }
        if !titled {
            issues.push(ParseIssue::warning(
                issue_codes::INVALID_HEADER,
                "缺少 `Full thread dump` 标题行，快照边界只能按整体处理",
            ));
        }
        if !lines.iter().any(|line| looks_like_timestamp(line.text)) {
            issues.push(ParseIssue::warning(
                td_issue::MISSING_DUMP_TIME,
                "头部范围内未出现 dump 时刻行，快照将缺少绝对时间",
            ));
        }
        if blocks == 0 {
            issues.push(ParseIssue::error(
                issue_codes::MISSING_REQUIRED_FIELD,
                "有标题但头部 64 KiB 内无任何线程头行，dump 可能在标题后即被截断",
            ));
        }
        Ok(ValidationResult {
            ok: blocks > 0,
            input_size: None,
            // 只读了头部：整份线程数未知，宁可 None 也不按头部比例编估计值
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
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let lines = split_lines(&text);
        let snapshots = split_snapshots(&lines);
        let total_blocks: u64 = snapshots
            .iter()
            .map(|snapshot| snapshot.blocks.len() as u64)
            .sum();
        if total_blocks == 0
            && snapshots
                .iter()
                .all(|snapshot| snapshot.title.is_none() && snapshot.deadlocks.is_empty())
        {
            return Err(ParserError::InvalidFormat(
                "输入不含任何线程块或 dump 标题（§6.2 结构不兼容必须拒绝）".to_string(),
            ));
        }
        let major = snapshots
            .iter()
            .find_map(|snapshot| snapshot.jdk_major)
            .or_else(|| {
                text.lines()
                    .find(|line| line.trim().starts_with(DUMP_TITLE))
                    .and_then(|line| {
                        let major = line.trim();
                        let open = major.find('(')?;
                        let head = &major[open + 1..];
                        let digits: String = head
                            .chars()
                            .take_while(|char| char.is_ascii_digit() || *char == '.')
                            .collect();
                        digits.split('.').next().and_then(|part| part.parse().ok())
                    })
            });
        let support = version_support(major);
        if !support.allows_parsing() {
            return Err(ParserError::UnsupportedVersion(format!(
                "JDK 版本 {major:?} 不在 Thread Dump 支持档位内"
            )));
        }
        let format_version = format!(
            "hotspot-jdk-{}",
            major.map_or_else(|| "unknown".to_string(), |major| major.to_string())
        );
        let mut metadata = ParseMetadata::started(
            format!("parse-{}", jpa_kernel::Uuid::now_v7()),
            source_id.clone(),
            THREAD_DUMP_PARSER_ID,
            THREAD_DUMP_PARSER_VERSION,
            DataFormat::ThreadDump,
            input_size,
            started.clone(),
        );
        metadata.format_version = Some(format_version.clone());
        metadata.options_fingerprint = Some(options.fingerprint());
        metadata.input_sha256 = Some(sha256_hex(&bytes));
        metadata.producer_label =
            Some("hotspot:Thread::print (jstack / jcmd Thread.print / kill -3)".to_string());
        // §10.4 要求线程身份考虑 JVM Instance。拼接的多份 dump 通常只有首份带
        // `78006:` 前导行，因此实例键取整份输入里第一个可见 PID 而不是逐快照取 PID，
        // 否则第二份快照的键会退化成裸 `jid-1`，跨快照身份直接断裂。
        // 全篇没有 PID 时退回来源键：来源键同样能把身份限定在这份输入内，
        // 远比伪造一个 kernel / cgroup 标识诚实。
        let instance_key = snapshots
            .iter()
            .find_map(|snapshot| snapshot.pid)
            .map(|pid| format!("pid-{pid}"))
            .unwrap_or_else(|| format!("src-{source_id}"));
        let mut session = Session {
            options: &options,
            source_id: source_id.clone(),
            format_version: format_version.clone(),
            instance_key: Some(instance_key),
            seq: 0,
            tally: Tally::default(),
        };
        if std::str::from_utf8(&bytes).is_err() {
            session.tally.issues.push(ParseIssue::warning(
                issue_codes::INVALID_ENCODING,
                "输入含非 UTF-8 字节，已按 lossy 转换解析：记录里的字节偏移基于转换后文本，\
                 与原始文件偏移可能不一致（§13.2 定位口径说明）",
            ));
        }
        let mut writer = BatchWriter::new(sink, &options, started.clone());
        let mut cancelled = false;

        // 先算快照时刻，会话记录也要带上（§10.4 会话是快照的容器）
        let dump_times: Vec<Option<ParsedTimestamp>> = snapshots
            .iter()
            .map(|snapshot| snapshot.time_raw.map(|raw| self.dump_time(raw)))
            .collect();
        if snapshots.iter().any(|snapshot| snapshot.time_raw.is_none()) {
            // 无 dump 时刻时不得用文件时间戳冒充事件时间，只在记录里保留相对顺序
            session.tally.issues.push(ParseIssue::warning(
                td_issue::MISSING_DUMP_TIME,
                format!(
                    "{} 份快照未出现可判定的 dump 时刻，未使用文件修改时间替代（§14.1 不得造数）",
                    snapshots
                        .iter()
                        .filter(|snapshot| snapshot.time_raw.is_none())
                        .count()
                ),
            ));
        }
        let first_time = dump_times.iter().find_map(Option::as_ref);
        let session_record = session.session_record(&snapshots, total_blocks, first_time.cloned());
        session.emit(&mut writer, vec![session_record], &started)?;

        for (position, snapshot) in snapshots.iter().enumerate() {
            if options.is_cancelled() {
                cancelled = true;
                break;
            }
            let timestamp = dump_times[position].clone();
            if let Some(previous) = position.checked_sub(1).map(|index| &snapshots[index]) {
                let transitions =
                    session.transition_records(previous, snapshot, timestamp.as_ref());
                session.emit(&mut writer, transitions, &started)?;
            }
            let records = session.snapshot_records(snapshot, timestamp.clone());
            session.emit(&mut writer, records, &started)?;
            let deadlocks = session.deadlock_records(snapshot, timestamp.as_ref());
            session.emit(&mut writer, deadlocks, &started)?;
            for block in &snapshot.blocks {
                let records = session.block_records(block, snapshot, timestamp.as_ref());
                session.emit(&mut writer, records, &started)?;
            }
            for line in &snapshot.other_lines {
                // 结构行之外的杂项一律原文保留（§13.3 不静默丢弃）
                let holder = TextLine {
                    text: line,
                    byte_start: snapshot.byte_start,
                    byte_end: snapshot.byte_end,
                    lineno: 0,
                };
                let record = session.log_record(&holder, snapshot.index, "块外");
                // 走 emit 而不是直接 push：否则该记录不进入结果计数，
                // `metadata.records_total == counts.total()` 的一致性断言会失真
                session.emit(&mut writer, vec![record], &started)?;
            }
            session.tally.last_byte = snapshot.byte_end;
            if options.errors_exhausted(session.tally.counts.failed) {
                session.tally.issues.push(ParseIssue::error(
                    issue_codes::RESOURCE_LIMIT_EXCEEDED,
                    format!("问题记录数达到上限 {}，提前终止解析", options.max_errors),
                ));
                break;
            }
        }

        if cancelled {
            writer.flush(Timestamp::now())?;
            return Err(ParserError::Cancelled);
        }
        let counts = session.tally.counts;
        let mut issues = session.tally.issues.clone();
        if snapshots.len() < 2 {
            issues.push(ParseIssue::info(
                issue_codes::MISSING_REQUIRED_FIELD,
                "只有 1 份快照：§10.4 的 Thread State Transition Candidate 与跨快照状态\
                 序列均不可得，且 §10.6 明确不得仅凭单份快照断言系统存在长期死锁",
            ));
        }
        if session.tally.unmatched_smr > 0 {
            issues.push(ParseIssue::warning(
                issue_codes::INVALID_REFERENCE,
                format!(
                    "{} 份快照的 `Threads class SMR info` 自报长度与实际状态行数不一致",
                    session.tally.unmatched_smr
                ),
            ));
        }
        if session.tally.name_only > 0 {
            issues.push(ParseIssue::warning(
                td_issue::NAME_ONLY_IDENTITY,
                format!(
                    "{} 个线程块只能靠名称识别身份，已标 PARTIAL 且不参与跨快照合并\
                     （§10.4 线程名不得单独作唯一身份）",
                    session.tally.name_only
                ),
            ));
        }
        if session.tally.without_java_state > 0 {
            issues.push(ParseIssue::info(
                td_issue::NO_JAVA_STATE,
                format!(
                    "{} 个线程无 `java.lang.Thread.State:` 行（多为 JVM 内部线程），\
                     状态按 §10.3 UNKNOWN 处理，未把头部 OS 描述当 Java 状态",
                    session.tally.without_java_state
                ),
            ));
        }
        if session.tally.deadlocks > 0 {
            issues.push(ParseIssue::info(
                td_issue::DEADLOCK_SCOPE_LIMITED,
                format!(
                    "提取到 {} 段 JVM 明确报告的死锁信息；这是**该次快照**的证据，\
                     不足以断言系统存在长期死锁（§10.6）",
                    session.tally.deadlocks
                ),
            ));
        }
        if !bytes.is_empty() && *bytes.last().unwrap_or(&b'\n') != b'\n' {
            issues.push(ParseIssue::warning(
                issue_codes::FILE_TRUNCATED,
                "文件末行无换行符，最后一个线程块可能被截断",
            ));
        }
        let affected_range = if bytes.is_empty() {
            None
        } else {
            U64Range::new(0, bytes.len() as u64).ok()
        };
        metadata.finish(Timestamp::now(), &counts, session.tally.last_byte);
        let confidence_limit = if session.tally.unmatched_smr > 0 {
            Some("SMR 自报线程数与实际状态行数不一致，快照可能被截断".to_string())
        } else if session.tally.name_only > 0 {
            Some(format!(
                "{} 个线程仅有名称可作身份，未参与跨快照合并",
                session.tally.name_only
            ))
        } else if snapshots.len() < 2 {
            Some("单份快照：无状态转移候选，不得断言长期死锁".to_string())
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
