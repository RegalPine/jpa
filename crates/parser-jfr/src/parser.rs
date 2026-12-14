//! 解析器入口：`JfrParser` 状态机与 §4.1 `Parser` trait 四元接口实现。
//!
//! # WP-P3-003 后的两条通道
//!
//! * **主路径（自研）**：[`crate::native`] 把 record 解到字段级，producer 一律
//!   `native-parser`。这关闭了 R-23 的一半（不再依赖外部进程就能拿到事件）。
//! * **对照路径（外部工具）**：`jfr summary` 只用来与原生计数交叉核对，产出的
//!   是 `JFR_CROSS_CHECK` 记录（producer `cross-check`）；`jfr metadata` /
//!   `jfr print --json` 仅在**原生路径拿不到**对应记录时才作为降级兜底运行，
//!   其产出仍标 `external-tool`。三种 provenance 在数据上互不冒充
//!   （用例 `provenance_distinguishes_native_from_cross_check`）。

use crate::error::{issue_codes, ParseIssue, ParserError, ParserResult};
use crate::input::{sha256_hex, ParserInput, ReadSeek};
use crate::native::decode::{self, DecodeOptions, DecodedFile};
use crate::native::metadata::Metadata;
use crate::native::records;
use crate::options::ParseOptions;
use crate::sink::{BatchWriter, ParseSink};
use crate::traits::Parser;
use crate::*;
use jpa_kernel::{Timestamp, U64Range};
use std::path::{Path, PathBuf};

/// JFR 解析器（§4.1 [`Parser`] 实现）。
///
/// 默认会尝试发现外部 `jfr` 工具；用 [`JfrParser::native_only`] 可关掉子进程调用
/// （单测与受限环境用），此时 record 级解码走 §10 规定的显式降级路径。
#[derive(Debug, Clone, Default)]
pub struct JfrParser {
    pub(crate) tool_override: Option<PathBuf>,
    pub(crate) native_only: bool,
    pub(crate) events: Vec<String>,
}

/// 自研 record 解码的一次产出摘要（供报告与降级判定）。
#[derive(Debug, Default)]
pub struct NativeOutcome {
    /// 解码结果；连一个 chunk 头都读不出来时为 `None`。
    pub decoded: Option<DecodedFile>,
    /// 已产出的 `JFR_CHUNK` 记录数。
    pub chunk_records: usize,
    /// 已产出的 `JFR_EVENT` 记录数。
    pub event_records: usize,
    /// 已产出的 `JFR_EVENT_TYPE` 记录数。
    pub type_records: usize,
    /// 已产出的 `JFR_STACK_TRACE` 记录数。
    pub stack_records: usize,
    /// 已产出的 `JFR_UNSUPPORTED_EVENT_TYPE` 记录数（§7.4 不静默丢弃）。
    pub unsupported_records: usize,
    /// 取消位是否命中。
    pub cancelled: bool,
    /// 事件名 → 原生解码计数（与 `jfr summary` 对照的左半边）。
    pub event_names: Vec<(String, u64)>,
}

impl NativeOutcome {
    /// 原生路径是否拿到了可用的 record 级数据（决定要不要走外部兜底）。
    pub fn has_events(&self) -> bool {
        self.event_records > 0
    }
}

/// 在指定偏移重解一个 chunk 的 metadata 类型表（`JFR_EVENT_TYPE` 记录需要字段声明）。
///
/// 复用 [`decode::parse_metadata_at`]，因此与解码期看到的是同一张表；
/// 失败只记 issue，不影响已产出的事件记录。
fn reload_metadata(bytes: &[u8], report: &crate::native::decode::ChunkReport) -> Option<Metadata> {
    let at = report
        .absolute_start
        .checked_add(report.metadata_offset as usize)?;
    let end = report
        .absolute_start
        .saturating_add(report.chunk_size as usize)
        .min(bytes.len());
    if report.metadata_offset < crate::chunk::CHUNK_HEADER_BYTES as u64 || at >= end {
        return None;
    }
    decode::parse_metadata_at(bytes, at, end).ok()
}

impl JfrParser {
    /// 构造解析器（含外部工具尝试）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 只做原生 chunk 解析，绝不 fork 子进程。
    pub fn native_only() -> Self {
        Self {
            native_only: true,
            ..Self::default()
        }
    }

    /// 指定外部工具路径（测试注入假工具用）。
    pub fn with_tool_path(program: impl Into<PathBuf>) -> Self {
        Self {
            tool_override: Some(program.into()),
            ..Self::default()
        }
    }

    /// 覆盖向 `jfr` 请求的事件类型清单。
    pub fn with_events(events: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            events: events.into_iter().map(Into::into).collect(),
            ..Self::default()
        }
    }

    /// 生效的事件类型清单（空构造时回落到 [`DEFAULT_EVENTS`]）。
    pub fn events(&self) -> Vec<String> {
        if self.events.is_empty() {
            DEFAULT_EVENTS
                .iter()
                .map(|name| (*name).to_string())
                .collect()
        } else {
            self.events.clone()
        }
    }

    /// 描述符里的版本矩阵（`detect` 与 `parse` 共用同一判据，避免口径分叉）。
    pub(crate) fn descriptor_inner() -> ParserDescriptor {
        ParserDescriptor::new(
            JFR_PARSER_ID,
            "JFR（chunk 原生 + 外部 jfr 工具适配器）",
            JFR_PARSER_VERSION,
            DataFormat::Jfr,
        )
        .with_version(
            FormatVersion::numeric(2, 0),
            VersionSupport::Compatible,
            "JDK 11~17 的 JFR 2.0 chunk 头，按 2.1 实测布局推定同构",
        )
        .with_version(
            FormatVersion::numeric(2, 1),
            VersionSupport::Full,
            "GD-001（Temurin 21.0.13）真实样本 + `jfr summary` 实测校准",
        )
        .with_capabilities(ParserCapabilities {
            streaming: false,
            incremental: false,
            random_access: true,
            parallel: false,
            resumable: true,
            partial_result: true,
            requires_index: false,
        })
    }

    /// 定位外部工具；`native_only` 时永远返回 `None`。
    pub fn tool(&self) -> Option<JfrTool> {
        if self.native_only {
            return None;
        }
        if let Some(program) = &self.tool_override {
            return JfrTool::probe(program);
        }
        JfrTool::discover()
    }

    /// 自研 record 解码并产出全部原生记录（WP-P3-003 主路径）。
    ///
    /// 产出顺序：`JFR_CHUNK` → `JFR_EVENT_TYPE` → `JFR_EVENT`/`JFR_STACK_TRACE` →
    /// `JFR_UNSUPPORTED_EVENT_TYPE`。最后一步是硬要求：未知 type id / 非事件类型 /
    /// 解码失败三类必须逐条可见（§7.4），不得因为“解不出来”就从报告里消失。
    pub(crate) fn run_native(
        &self,
        bytes: &[u8],
        options: &ParseOptions,
        writer: &mut BatchWriter<'_, dyn ParseSink + '_>,
        counts: &mut OutcomeCounts,
        issues: &mut Vec<ParseIssue>,
        source: &SourceReference,
    ) -> ParserResult<NativeOutcome> {
        use crate::native::decode::IssueKind;
        let opts = DecodeOptions {
            // 取消位与解析选项共享同一个 Arc：任务层置位后，chunk 循环下一轮就停
            cancel: options.cancellation_flag(),
            ..DecodeOptions::default()
        };
        let decoded = match decode::decode_file(bytes, &opts) {
            Ok(file) => file,
            Err(error) => {
                issues.push(ParseIssue::warning(
                    jfr_issue::NATIVE_DECODE_FAILED,
                    format!(
                        "自研 record 解码在 chunk 级失败：{error}；本次只交付 chunk 头级记录，事件级结论不成立"
                    ),
                ));
                return Ok(NativeOutcome::default());
            }
        };
        let cancelled = decoded.issue_count(IssueKind::Cancelled) > 0;
        let mut out = NativeOutcome {
            decoded: None,
            cancelled,
            ..NativeOutcome::default()
        };
        if cancelled {
            issues.push(ParseIssue::warning(
                jfr_issue::DECODE_CANCELLED,
                "取消位在 chunk 边界命中，后续 chunk 未解码；已解出的记录照常交付（§5.1 CANCELLED）",
            ));
        }

        // ① chunk 记录不在此处产出：严格视图（`scan_chunks`）仍是 chunk 身份的唯一
        //    权威（P2 已验收行为），`parse()` 会把解码摘要合入同一条 `JFR_CHUNK`。
        //    只在两个视图数量不一致时，才为多出来的解码报告单开记录。
        out.chunk_records = decoded.chunks.len();

        // ② 事件类型定义（§7.4）：重解该 chunk 的 metadata，与解码期同一张表
        for report in decoded.chunks.iter().filter(|r| r.status.is_ok()) {
            let Some(md) = reload_metadata(bytes, report) else {
                issues.push(ParseIssue::warning(
                    jfr_issue::NATIVE_DECODE_FAILED,
                    format!(
                        "chunk #{} 的 metadata 类型表不可重读，本 chunk 的 JFR_EVENT_TYPE 记录缺失",
                        report.index
                    ),
                ));
                continue;
            };
            for id in &md.type_order {
                let Some(ty) = md.types.get(id) else {
                    continue;
                };
                if !ty.is_event() {
                    // 非事件类型（jdk.types.* 等）不单开记录：它们只在事件字段里被引用，
                    // 总条数已进 JFR_CHUNK 的 types 字段，丢掉的只是字段声明文本。
                    continue;
                }
                let count = decoded
                    .stats
                    .by_type
                    .get(&(report.index, *id))
                    .map(|entry| entry.events);
                let record = records::event_type_record(
                    ty,
                    report.index,
                    source,
                    &format!("jfr-event-type-{}-{id}", report.index),
                    count,
                );
                emit_record(writer, counts, record)?;
                out.type_records += 1;
            }
        }

        // ③ 事件与栈记录（主产出）
        for (index, event) in decoded.events.iter().enumerate() {
            if options.is_cancelled() {
                issues.push(ParseIssue::warning(
                    jfr_issue::DECODE_CANCELLED,
                    format!("事件记录产出在第 {index} 条处被取消，剩余事件未交付"),
                ));
                out.cancelled = true;
                break;
            }
            let divisor = decoded.divisors.get(event.chunk).copied().unwrap_or(0);
            emit_record(
                writer,
                counts,
                records::event_record(event, source, &format!("jfr-event-{index}"), divisor),
            )?;
            out.event_records += 1;
            if let Some(stack) = records::stack_record(event, source, &format!("jfr-stack-{index}"))
            {
                emit_record(writer, counts, stack)?;
                out.stack_records += 1;
            }
            if options.errors_exhausted(counts.failed) {
                issues.push(ParseIssue::error(
                    issue_codes::RESOURCE_LIMIT_EXCEEDED,
                    "事件解码错误数达到上限，已中途停止（§15.4）",
                ));
                break;
            }
        }

        // ④ 不支持类逐条上报（绝不静默丢弃）
        let stats = &decoded.stats;
        for (unknown_index, (type_id, count)) in stats.unknown_type_ids.iter().enumerate() {
            emit_record(
                writer,
                counts,
                records::unsupported_record(
                    source,
                    &format!("jfr-unsupported-unknown-{unknown_index}"),
                    "unknown-type-id",
                    Some(*type_id),
                    None,
                    *count,
                    "type id 不在该 chunk 的 metadata 类型表中，无法建立字段解析器（跳过后按声明 size 重同步）",
                ),
            )?;
            out.unsupported_records += 1;
        }
        if stats.not_an_event > 0 {
            emit_record(
                writer,
                counts,
                records::unsupported_record(
                    source,
                    "jfr-unsupported-not-an-event",
                    "not-an-event",
                    None,
                    None,
                    stats.not_an_event,
                    "类型存在但 superType != jdk.jfr.Event，JDK 参考实现不为其建 EventParser（计数上报，不算解码失败）",
                ),
            )?;
            out.unsupported_records += 1;
        }
        if stats.failed > 0 || stats.header_errors > 0 || stats.zero_size_events > 0 {
            emit_record(
                writer,
                counts,
                records::unsupported_record(
                    source,
                    "jfr-unsupported-decode-failed",
                    "decode-failed",
                    None,
                    None,
                    stats.failed,
                    &format!(
                        "字段解码失败 {a} 条；事件头错误 {b} 条；size=0 事件 {c} 条；越界 {d} 条（每条仍按声明 size 重同步，不影响后续事件）",
                        a = stats.failed,
                        b = stats.header_errors,
                        c = stats.zero_size_events,
                        d = stats.overrun
                    ),
                ),
            )?;
            out.unsupported_records += 1;
        }

        out.event_names = decoded
            .event_names
            .iter()
            .map(|(name, count)| (name.clone(), *count))
            .collect();
        out.decoded = Some(decoded);
        Ok(out)
    }

    /// 对照/兜底通道：走外部工具。
    ///
    /// WP-P3-003 后它的职责已经从「主产出」降为三件事，且各自失败不影响其余：
    ///
    /// 1. `jfr summary` → 产 `JFR_CROSS_CHECK`（producer `cross-check`），
    ///    逐类给出自研计数与工具计数的差异；
    /// 2. `jfr metadata` → 仅当原生路径**没拿到类型表**时作为兜底（producer
    ///    `external-tool`）；
    /// 3. `jfr print --json` → 仅当原生路径**没拿到事件**时作为兜底。
    ///
    /// 工具完全缺失也不再逐类补 10 条 Unsupported：那是「事件只能来自外部工具」时代的
    /// 降级口径；自研路径已有事件时，缺的只是交叉校验这一路，按 issue 上报即可。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run_external(
        &self,
        tool: &Option<JfrTool>,
        path: Option<&Path>,
        options: &ParseOptions,
        writer: &mut BatchWriter<'_, dyn ParseSink + '_>,
        counts: &mut OutcomeCounts,
        issues: &mut Vec<ParseIssue>,
        source_id: &str,
        version: &str,
        native_chunks: usize,
        native: &NativeOutcome,
    ) -> ParserResult<usize> {
        let reason = match (tool, path) {
            (Some(_), None) => Some(
                "输入不是文件（流/内存），`jfr` 子进程需要真实路径；未落临时文件以避免副作用"
                    .to_string(),
            ),
            (None, _) => Some("未找到可用的 `jfr` 可执行文件".to_string()),
            (Some(_), Some(_)) => None,
        };
        if let Some(reason) = reason {
            issues.push(ParseIssue::warning(
                jfr_issue::EXTERNAL_TOOL_MISSING,
                format!("{reason}；交叉校验通道不可用，事件级结论只能依托自研解码"),
            ));
            // §10 的逐类显式 Unsupported 仅在自研路径也没解出事件时才成立：
            // 否则这 10 条记录会是假降级（明明解出来了却声称不支持）。
            if !native.has_events() {
                for (index, class) in EventClass::ALL.iter().enumerate() {
                    let record = unsupported_record(
                        *class,
                        &SourceReference::native(source_id, JFR_PARSER_ID, JFR_PARSER_VERSION),
                        &format!("jfr-unsupported-{index}"),
                        &format!("{reason}；且自研 record 解码未产出任何事件"),
                    );
                    emit_record(writer, counts, record)?;
                }
            }
            return Ok(0);
        }
        // 上面已排除 `None`，这里取引用而不是拿走所有权（调用方还要用它写报告）
        let tool = tool.as_ref().expect("上面已排除 None");
        let source = external_source(source_id, tool, version, options);
        let mut emitted = 0usize;

        // ① summary：交叉校验通道的唯一职责（不再充当事件来源）
        let summary_counts = match tool.summary(path.expect("已判定为 Some")) {
            Ok(text) => {
                let info = parse_summary(&text);
                match info.chunks {
                    Some(reported) if reported as usize != native_chunks => {
                        issues.push(ParseIssue::error(
                            jfr_issue::CHUNK_SIZE_OUT_OF_RANGE,
                            format!(
                                "chunk 数不一致：`jfr summary` 报 {reported}，原生链式扫描得 {native_chunks}；\
                                 至少一侧的边界判定有误，时间范围结论需人工复核"
                            ),
                        ));
                    }
                    Some(reported) => {
                        issues.push(ParseIssue::info(
                            jfr_issue::SPURIOUS_CHUNK_MAGIC,
                            format!("`jfr summary` 报 {reported} 个 chunk，与原生链式扫描一致（§7.3 交叉校验通过）"),
                        ));
                    }
                    // 工具没给出 chunk 数不算错，只是少了个参照
                    None => {}
                }
                info
            }
            Err(error) => {
                issues.push(ParseIssue::warning(jfr_issue::EXTERNAL_TOOL_FAILED, error));
                SummaryInfo::default()
            }
        };

        // ② 事件计数对照：产一条 `JFR_CROSS_CHECK`，producer 必须是 `cross-check`，
        //    不能混进 `external-tool` 的交付数据（计划 §8 关闭 R-23 的前提）。
        if let Some(decoded) = &native.decoded {
            let cross_source =
                records::cross_check_source(source_id, version, "jfr", tool.version.clone());
            let record = records::cross_check_record(
                decoded,
                &summary_counts.event_counts,
                "jfr",
                tool.version.as_deref(),
                &cross_source,
                "jfr-cross-check-0",
            );
            emit_record(writer, counts, record)?;
            emitted += 1;
        } else if !summary_counts.event_counts.is_empty() {
            issues.push(ParseIssue::warning(
                jfr_issue::NATIVE_DECODE_FAILED,
                "`jfr summary` 给出了逐类计数但自研解码无结果，因此无法产出计数对照；本次的事件级结论不成立",
            ));
        }

        let events = self.events();
        let event_refs: Vec<&str> = events.iter().map(String::as_str).collect();

        // ③ metadata：仅在自研类型表为空时作为兜底跑，避免两条通道重复产出
        if native.type_records == 0 {
            match tool.metadata(path.expect("已判定为 Some"), &event_refs) {
                Ok(text) => {
                    for (index, definition) in parse_metadata(&text).into_iter().enumerate() {
                        let count = summary_counts
                            .event_counts
                            .iter()
                            .find(|(name, _, _)| Some(name.as_str()) == definition.name.as_deref())
                            .map(|(_, count, _)| *count);
                        if let Some(record) = event_type_record(
                            &definition,
                            &source,
                            &format!("jfr-x-event-type-{index}"),
                            count,
                        ) {
                            emit_record(writer, counts, record)?;
                            emitted += 1;
                        }
                    }
                }
                Err(error) => {
                    issues.push(ParseIssue::warning(
                        jfr_issue::EXTERNAL_TOOL_FAILED,
                        format!("自研类型表为空且 jfr metadata 不可用，§7.4 的事件类型定义缺失：{error}"),
                    ));
                }
            }
        }

        // ④ print --json：仅在自研路径一条事件都没解出时兜底（§10 降级通道）
        if native.event_records == 0 {
            match tool.print_json(path.expect("已判定为 Some"), &event_refs) {
                Ok(text) => match parse_print_json(&text) {
                    Ok(items) => {
                        for (index, event) in items.iter().enumerate() {
                            emit_record(
                                writer,
                                counts,
                                event_record(
                                    event,
                                    &source,
                                    &format!("jfr-x-event-{index}"),
                                    Some(version),
                                ),
                            )?;
                            emitted += 1;
                            if event.has_stack() {
                                emit_record(
                                    writer,
                                    counts,
                                    stack_record(event, &source, &format!("jfr-x-stack-{index}")),
                                )?;
                            }
                            if options.errors_exhausted(counts.failed) {
                                issues.push(ParseIssue::error(
                                    issue_codes::RESOURCE_LIMIT_EXCEEDED,
                                    "事件解码错误数达到上限，已中途停止（§15.4）",
                                ));
                                return Ok(emitted);
                            }
                        }
                    }
                    Err(error) => {
                        issues.push(ParseIssue::error(jfr_issue::EXTERNAL_TOOL_FAILED, error));
                    }
                },
                Err(error) => {
                    issues.push(ParseIssue::warning(
                        jfr_issue::EXTERNAL_TOOL_FAILED,
                        format!(
                            "自研路径无事件且 jfr print --json 失败，事件级记录未产出：{error}"
                        ),
                    ));
                }
            }
        } else if !native.event_names.is_empty() {
            // 主路径已交付事件，就不再另把子进程输出灌一遍（同一条数据拿到两种 provenance
            // 会破坏下游去重与溯源）；只记“本次未走兜底”以便审计。
            issues.push(ParseIssue::info(
                jfr_issue::EXTERNAL_FALLBACK_SKIPPED,
                format!(
                    "事件记录全部由自研解码交付（{} 条），未调用 jfr print --json 重复产出",
                    native.event_records
                ),
            ));
        }
        Ok(emitted)
    }
}

impl Parser for JfrParser {
    fn descriptor(&self) -> ParserDescriptor {
        Self::descriptor_inner()
    }

    fn detect(&self, input: &mut dyn ReadSeek) -> ParserResult<DetectionResult> {
        let head = crate::input::read_head(input, CHUNK_HEADER_BYTES + 8)?;
        if head.len() < 8 || head[..4] != JFR_MAGIC {
            return Err(ParserError::InvalidFormat(
                "前 4 字节不是 FLR\\0，不是 JFR chunk 起点".to_string(),
            ));
        }
        let Ok(header) = ChunkHeader::probe(&head, 0, 0) else {
            return Err(ParserError::InvalidFormat(
                "magic 命中但 chunk 头长度不足".to_string(),
            ));
        };
        let version = header.format_version();
        let support = Self::descriptor_inner().support_of(&version);
        let mut issues = Vec::new();
        if !header.size_is_usable() {
            issues.push(ParseIssue::warning(
                jfr_issue::CHUNK_SIZE_OUT_OF_RANGE,
                format!("chunk 声明大小 {} 不合理", header.chunk_size),
            ));
        }
        // §6.2：未落在 Full 档位的版本必须「可解析但标风险」，不能静默放行
        if matches!(
            support,
            VersionSupport::Compatible | VersionSupport::Experimental
        ) {
            issues.push(ParseIssue::warning(
                issue_codes::UNSUPPORTED_VERSION,
                format!(
                    "JFR chunk 格式 {} 未在实测矩阵内，按 {} 处理并标注风险",
                    version.raw,
                    support.label()
                ),
            ));
        }
        if !header.start_time_is_plausible() {
            issues.push(ParseIssue::warning(
                jfr_issue::CHUNK_TIME_IMPLAUSIBLE,
                format!("chunk 起始时间 {} 不在可信区间", header.start_nanos),
            ));
        }
        if !support.allows_parsing() {
            issues.push(ParseIssue::error(
                issue_codes::UNSUPPORTED_VERSION,
                format!("JFR 格式版本 {} 不受支持", version.raw),
            ));
        }
        // magic + 头字段双重证据（§6.1 第 1/3 级），足以单独判定
        Ok(DetectionResult {
            format: DataFormat::Jfr,
            evidence: DetectEvidence::Magic,
            version: Some(version),
            support,
            issues,
            // chunk 起始时刻只在通过可信区间门时透出（同上 CHUNK_TIME_IMPLAUSIBLE）
            source_timestamp_ms: header
                .start_time_is_plausible()
                .then_some(header.start_nanos / 1_000_000),
        })
    }

    fn validate(
        &self,
        input: &mut dyn ReadSeek,
        options: &ParseOptions,
    ) -> ParserResult<ValidationResult> {
        options.validate()?;
        // 体量来头：`ReadSeek` 没有 `size_hint`（只有 `ParserInput` 有），
        // 所以靠 Seek 探尾再归零；探不到就当未知，而不是当 0。
        let size = input
            .seek(std::io::SeekFrom::End(0))
            .ok()
            .filter(|end| *end > 0);
        input.rewind().ok();
        let Some(size) = size else {
            // 不可定位的输入（如流）无法预算，只能交给结构校验
            let head = crate::input::read_head(input, CHUNK_HEADER_BYTES + 8)?;
            let ok = head.len() >= 4 && head[..4] == JFR_MAGIC;
            return Ok(ValidationResult {
                ok,
                input_size: None,
                estimated_records: None,
                issues: if ok {
                    Vec::new()
                } else {
                    vec![ParseIssue::error(
                        issue_codes::INVALID_HEADER,
                        "头部没有 FLR magic，不是 JFR",
                    )]
                },
            });
        };
        if size > options.memory_limit_bytes {
            return Ok(ValidationResult {
                ok: false,
                input_size: Some(size),
                estimated_records: None,
                issues: vec![ParseIssue::error(
                    issue_codes::RESOURCE_LIMIT_EXCEEDED,
                    format!(
                        "输入 {size} 字节超过内存上限 {} 字节；本解析器需整文件随机访问以链式定位 chunk",
                        options.memory_limit_bytes
                    ),
                )],
            });
        }
        let head = crate::input::read_head(input, CHUNK_HEADER_BYTES + 8)?;
        let Ok(header) = ChunkHeader::probe(&head, 0, 0) else {
            return Ok(ValidationResult {
                ok: false,
                input_size: Some(size),
                estimated_records: None,
                issues: vec![ParseIssue::error(
                    issue_codes::INVALID_HEADER,
                    "读不到合法 chunk 头（magic 或长度不符）",
                )],
            });
        };
        let scan = if header.chunk_size >= CHUNK_HEADER_BYTES as u64 {
            scan_chunks(&head)
        } else {
            ChunkScan::default()
        };
        // 每个 chunk 至少产出 1 条记录，再加 recording 聚合与外部 record 的粗估
        let estimated = scan.chunks.len().max(1) as u64 + 1;
        let mut issues = scan.issues.clone();
        if header.chunk_size > size {
            issues.push(ParseIssue::warning(
                jfr_issue::CHUNK_TRUNCATED,
                format!(
                    "首个 chunk 声明 {} 字节但输入仅 {size} 字节，判定为截断",
                    header.chunk_size
                ),
            ));
        }
        Ok(ValidationResult {
            ok: issues.iter().all(|issue| !issue.severity.is_blocking())
                || header.chunk_size <= size,
            input_size: Some(size),
            estimated_records: Some(estimated),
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
        if bytes.len() < CHUNK_HEADER_BYTES || bytes[..4] != JFR_MAGIC {
            return Err(ParserError::InvalidFormat(
                "输入不是 JFR 文件：FLR magic 缺失或头长度不足（§6.2 结构不兼容必须拒绝）"
                    .to_string(),
            ));
        }
        let scan = scan_chunks(&bytes);
        if scan.chunks.is_empty() {
            return Err(ParserError::CorruptedData(
                "chunk 链在第一个 chunk 处即断裂，无法建立任何时间范围".to_string(),
            ));
        }
        let version = scan.chunks[0].header.format_version();
        let support = Self::descriptor_inner().support_of(&version);
        if !support.allows_parsing() {
            return Err(ParserError::UnsupportedVersion(format!(
                "JFR chunk 格式 {} 落在不支持档位",
                version.raw
            )));
        }
        let summary = RecordingSummary::aggregate(&scan);
        let mut metadata = ParseMetadata::started(
            format!("parse-{}", jpa_kernel::Uuid::now_v7()),
            source_id.clone(),
            JFR_PARSER_ID,
            JFR_PARSER_VERSION,
            DataFormat::Jfr,
            input_size,
            started.clone(),
        );
        metadata.format_version = Some(version.raw.clone());
        metadata.options_fingerprint = Some(options.fingerprint());
        metadata.input_sha256 = Some(sha256_hex(&bytes));
        let tool = self.tool();
        let mut native_source =
            SourceReference::native(source_id.clone(), JFR_PARSER_ID, JFR_PARSER_VERSION);
        native_source.format_version = Some(version.raw.clone());
        native_source.options_fingerprint = Some(options.fingerprint());

        let mut counts = OutcomeCounts::default();
        let mut issues: Vec<ParseIssue> = scan.issues.clone();
        let mut writer = BatchWriter::new(sink, &options, started.clone());

        emit_record(
            &mut writer,
            &mut counts,
            recording_record(
                &summary,
                &scan,
                &native_source,
                "jfr-recording-0",
                bytes.len() as u64,
            ),
        )?;

        // 主路径：自研 record 解码（WP-P3-003）。先跑解码再写 chunk 记录，
        // 才能把逐 chunk 的解码摘要合入严格视图的那一条 `JFR_CHUNK`。
        let native = self.run_native(
            &bytes,
            &options,
            &mut writer,
            &mut counts,
            &mut issues,
            &native_source,
        )?;
        let decoded = native.decoded.as_ref();
        // 两个视图对同一个文件数出不同 chunk 数 = 至少一个边界判定错，必须上报
        let views_aligned = decoded.is_some_and(|d| d.chunk_count() == scan.chunks.len());
        if let Some(decoded) = decoded {
            if !views_aligned {
                issues.push(ParseIssue::error(
                    jfr_issue::CHUNK_VIEW_MISMATCH,
                    format!(
                        "严格链式扫描得 {} 个 chunk，恢复视图得 {} 个；两者共用同一份头定义，\
                         分歧只能来自边界判定策略，时间范围与事件归属结论需人工复核",
                        scan.chunks.len(),
                        decoded.chunk_count()
                    ),
                ));
            }
        }
        for chunk in &scan.chunks {
            let report = views_aligned.then(|| {
                decoded
                    .expect("已判定 Some")
                    .chunks
                    .iter()
                    .find(|r| r.index as u64 == chunk.index)
            });
            let record = chunk_record(
                chunk,
                &native_source,
                &format!("jfr-chunk-{}", chunk.index),
                report.flatten(),
            );
            if chunk.truncated {
                issues.push(ParseIssue::error(
                    jfr_issue::CHUNK_TRUNCATED,
                    format!(
                        "chunk #{} 被截断，其时间范围末尾之后的数据不可用",
                        chunk.index
                    ),
                ));
            }
            emit_record(&mut writer, &mut counts, record)?;
            if options.errors_exhausted(counts.failed) {
                return Err(ParserError::InvalidRecord(
                    "错误条数达到上限（§15.4），解析终止".to_string(),
                ));
            }
        }
        // 视图分歧时不强行合并：原生报告单独成记录，宁可多一条也不丢信息
        if let Some(decoded) = decoded {
            if !views_aligned {
                for report in &decoded.chunks {
                    let record = records::chunk_record(
                        report,
                        &native_source,
                        &format!("jfr-native-chunk-{}", report.index),
                    );
                    emit_record(&mut writer, &mut counts, record)?;
                }
            }
        }

        let external_count = self.run_external(
            &tool,
            input.path(),
            &options,
            &mut writer,
            &mut counts,
            &mut issues,
            &source_id,
            &version.raw,
            scan.chunks.len(),
            &native,
        )?;

        // 三种 provenance 必须在报告标签上可区分（计划 §8）
        metadata.producer_label = Some(match &tool {
            Some(tool) if native.has_events() => {
                format!(
                    "native-record-decode + cross-check:{}",
                    tool.version.as_deref().unwrap_or("unknown")
                )
            }
            Some(tool) => format!(
                "native-chunk-scan + external-tool:{}（自研 record 解码未产出事件）",
                tool.version.as_deref().unwrap_or("unknown")
            ),
            None if native.has_events() => {
                "native-record-decode (external jfr unavailable)".to_string()
            }
            None => "native-chunk-scan (external jfr unavailable)".to_string(),
        });

        if let Some(tool) = &tool {
            // 自研已交付事件时，外部通道只负责交叉校验；它没产出事件不算故障
            if external_count == 0 && !native.has_events() {
                issues.push(ParseIssue::warning(
                    jfr_issue::EXTERNAL_TOOL_FAILED,
                    format!(
                        "{} 被调用但未产出可识别的事件（事件清单 {:?}），且自研路径也无事件产出",
                        tool.program.display(),
                        self.events()
                    ),
                ));
            }
        }
        if scan.version_mixed() {
            issues.push(ParseIssue::warning(
                jfr_issue::CHUNK_HEADER_INVALID,
                "chunk 之间的格式版本不一致，跨 chunk 常量池引用的解析依据不唯一（§7.5）",
            ));
        }
        let affected_range = scan
            .chunks
            .iter()
            .find(|chunk| chunk.truncated)
            .and_then(|chunk| {
                U64Range::new(
                    chunk.offset,
                    chunk.offset.saturating_add(chunk.header.chunk_size),
                )
                .ok()
            });
        let confidence_limit = build_confidence_limit(&scan, &summary, &tool, &native);
        metadata.finish(Timestamp::now(), &counts, bytes.len() as u64);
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

/// §18.3 的置信度上界说明（有则必须写，不能留空掩盖降级）。
///
/// 必须是**叠加**而不是取第一条：真实文件几乎总是同时存在头快照 magic
/// 与「栈不区分内联帧」两个限制，早退式写法会把后者隐掉，
/// 于是下游看到了降级却不知道降级到底影响哪一类结论。
///
/// WP-P3-003 后口径变了：外部工具不再等同于事件级结论的唯一来源，
/// 因此「工具缺失」只有在自研也没解出事件时才是全量降级；否则缺的是
/// **交叉校验**，必须单独写出来，不能伪装成「只拿到 chunk 头」。
/// 同样地，§7.7 的内联帧缺口**不会**因为改走自研路径而关闭。
pub(crate) fn build_confidence_limit(
    scan: &ChunkScan,
    summary: &RecordingSummary,
    tool: &Option<JfrTool>,
    native: &NativeOutcome,
) -> Option<String> {
    let mut limits: Vec<String> = Vec::new();
    if !native.has_events() {
        limits.push(match tool {
            Some(_) => format!(
                "自研 record 解码未产出事件（{} 个 chunk），本次事件级记录全部来自外部工具兜底，\
                 因而依赖 `jfr print --json` 的字段命名与栈文本化口径",
                summary.chunk_count
            ),
            None => format!(
                "自研 record 解码未产出事件且外部 `jfr` 不可用：只解析到 {} 个 chunk 的头信息，\
                 §7.8 的十类 record 全部标记为 JFR_UNSUPPORTED_EVENT_TYPE（未静默丢弃，但事件级结论不成立）",
                summary.chunk_count
            ),
        });
    } else if tool.is_none() {
        limits.push(format!(
            "事件由自研解码交付（{} 条），但交叉校验通道不可用（无 `jfr`）：\
             计数与时间换算无第三方参照，与参考实现的差异未被实测覆盖",
            native.event_records
        ));
    }
    if native.cancelled {
        limits.push(
            "取消位命中，自研解码在 chunk/事件边界提前停止（§5.1）：未交付部分不等于不存在"
                .to_string(),
        );
    }
    if scan.has_truncation() {
        limits.push(format!(
            "chunk 链未覆盖整个输入（{} 个 chunk，magic 命中 {} 处），末尾事件可能缺失",
            summary.chunk_count, scan.magic_hits
        ));
    }
    if scan.spurious_magic_count > 0 {
        // POC-03 结论：这些命中绝大多数是 JVM flush 写的 chunk 头快照，不是数据损坏；
        // 把它们继续叫「伪 magic」会让下游误判文件可信度（偏差 D-33）。
        limits.push(format!(
            "数据区有 {} 处 FLR 命中，其中 {} 处已按头快照形态判定为 JVM flush 写的快照；\
             chunk 边界按声明大小判定，未采用 magic 扫描",
            scan.spurious_magic_count, scan.snapshot_count
        ));
    }
    // 内联帧缺口与走哪条通道无关：原生解出的栈也带不出 inline 标志
    limits.push(
        "栈轨迹不区分 JIT 内联帧与物理栈帧（§7.7 缺口不因改走自研解码而关闭），内联相关结论不可下达"
            .to_string(),
    );
    Some(limits.join("；"))
}
