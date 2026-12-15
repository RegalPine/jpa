//! `Parser` 四元接口的 CPU Profile 实现（JPA-07-004 §4.1、§8）。
//!
//! 能力声明（§4.3）逐条对应实现事实，没有一项是 aspirational：
//!
//! | 能力 | 值 | 依据 |
//! |---|---|---|
//! | `streaming` | true | 逐行 `split_lines` + `BatchWriter` 攒批交付，内存上界 = 唯一栈链数 |
//! | `incremental` | true | 每行独立判定，坏行不影响好行 |
//! | `partial_result` | true | 未识别行走 `LOG_LINE` 保留，降级写进 `confidence_limit` |
//! | `random_access` | false | 文本流无索引 |
//! | `parallel` | false | 单遍顺序扫描，栈去重表是可变共享状态；并行留给 analysis 层 |
//! | `resumable` | false | 没有可外部验证的续读点（行偏移≠已提交批次），不虚报 |
//! | `requires_index` | false | 无需预建索引 |

use crate::detector::{decide, probe, MAX_DEPTH};
use crate::frames::ChainProfile;
use crate::grammar::{
    classify_line, collapse_line, format_version, split_lines, variant_support, LineKind,
};
use crate::normalizer::{
    intern_chain, split_thread_prefix, summable_weight, DeclaredProfileType, DeclaredWeightUnit,
    Session, StackEntry, Tally,
};
use crate::pp_issue;
use crate::{PROFILE_PARSER_ID, PROFILE_PARSER_VERSION};
use jpa_kernel::{Timestamp, U64Range};
use jpa_parser_core::detector::detect_issue;
use jpa_parser_core::input::{read_head, sha256_hex, truncate_text};
use jpa_parser_core::sink::BatchWriter;
use jpa_parser_core::{
    issue_codes, DataFormat, DetectionResult, FormatVersion, ParseIssue, ParseMetadata,
    ParseOptions, ParseReport, ParseSink, ParsedRecord, Parser, ParserCapabilities,
    ParserDescriptor, ParserError, ParserInput, ParserResult, ReadSeek, ValidationResult,
    VersionSupport,
};

/// 识别阶段读取的头部字节数。
///
/// collapsed 没有 header，判定全靠行结构；16 KiB 足够容纳上百行深栈样本，
/// 与 `parser-thread-dump` 同口径（§7 要求识别便宜）。
const DETECT_HEAD_BYTES: usize = 16 * 1024;

/// 验证阶段读取的头部字节数。
const VALIDATE_HEAD_BYTES: usize = 64 * 1024;

/// 识别与验证阶段各自采样的最大行数。
const PROBE_LINE_LIMIT: usize = 256;

impl ProfileParser {
    /// 构造解析器（默认：不声明线程前缀、不声明 profile 类型与权重单位）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 声明「每行第一个分号段是线程名」（async-profiler `-t` 产物）。
    ///
    /// 这是**调用方的声明**而不是解析器的推断：解析器无从验证，因此未调用本方法
    /// 时首段一律留在栈里，线程归属记为 `UNDECIDED`（§8.4、§18.4 第 6 条）。
    #[must_use]
    pub fn with_thread_prefix(mut self, declared: bool) -> Self {
        self.thread_prefix = declared;
        self
    }

    /// 声明采样事件类型（CPU / wall / alloc / lock）。
    #[must_use]
    pub fn with_profile_type(mut self, declared: DeclaredProfileType) -> Self {
        self.profile_type = declared;
        self
    }

    /// 声明权重单位（纳秒 / 样本数 / 字节）。
    #[must_use]
    pub fn with_weight_unit(mut self, declared: DeclaredWeightUnit) -> Self {
        self.weight_unit = declared;
        self
    }

    /// 按变体名取支持档位（`html` / `stack` 显式 Unsupported，§4.3 能力属实）。
    pub fn support_for(variant: &str) -> VersionSupport {
        variant_support(variant).1
    }

    /// 已声明的 profile 类型（下游构造 `AggregationContext` 时读取）。
    pub const fn declared_profile_type(&self) -> DeclaredProfileType {
        self.profile_type
    }

    /// 已声明的权重单位。
    pub const fn declared_weight_unit(&self) -> DeclaredWeightUnit {
        self.weight_unit
    }
}

/// CPU Profile 解析器（§4.1 统一接口的 Profile 实现）。
#[derive(Debug, Clone, Default)]
pub struct ProfileParser {
    /// 调用方声明「首段是线程名」（async-profiler `-t`）
    pub thread_prefix: bool,
    /// 调用方声明的采样事件类型
    pub profile_type: DeclaredProfileType,
    /// 调用方声明的权重单位
    pub weight_unit: DeclaredWeightUnit,
}

impl Parser for ProfileParser {
    fn descriptor(&self) -> ParserDescriptor {
        let descriptor = ParserDescriptor::new(
            PROFILE_PARSER_ID,
            "CPU Profile（async-profiler collapsed）",
            PROFILE_PARSER_VERSION,
            DataFormat::CpuProfile,
        )
        .with_version(
            format_version(),
            VersionSupport::Full,
            "collapsed 文本：`f1;f2;…;fn <weight>`，POC-05 以 GD-P12/GD-P13 + 5 份 hand-crafted 实跑验证",
        )
        .with_version(
            FormatVersion::opaque("async-profiler/stack"),
            VersionSupport::Unsupported,
            "§8.3 登记的 `stack` 多行变体：分行规则在各采集器间不统一，无实测样本前不实装（偏差 D-P4-04）",
        )
        .with_version(
            FormatVersion::opaque("async-profiler/html"),
            VersionSupport::Unsupported,
            "§8.3 登记的 `html` 变体内嵌 JS 数据，本轮未实装解码；识别阶段会明确拒绝而不是当成 collapsed 硬解（偏差 D-P4-04）",
        )
        .with_capabilities(ParserCapabilities {
            streaming: true,
            incremental: true,
            random_access: false,
            parallel: false,
            resumable: false,
            partial_result: true,
            requires_index: false,
        });
        // 描述里没有自由文本位（§4.2 八项不含备注），因此「类型与单位来自外部声明」
        // 这句话住在三条 `with_version` 的 basis 与 `pp_issue` 的三个问题码里，
        // 由数据而不是注释承载（§8.4）。
        descriptor
    }

    fn detect(&self, input: &mut dyn ReadSeek) -> ParserResult<DetectionResult> {
        let head = read_head(input, DETECT_HEAD_BYTES)?;
        if std::str::from_utf8(&head).is_err() {
            return Err(ParserError::InvalidFormat(
                "头部含非 UTF-8 字节，collapsed 是纯文本格式，拒绝按 lossy 认领（§6.2）"
                    .to_string(),
            ));
        }
        let text = String::from_utf8_lossy(&head).into_owned();
        let lowered = text[..text.len().min(512)].to_ascii_lowercase();
        if lowered.contains("<!doctype html") || lowered.contains("<html") {
            return Err(ParserError::UnsupportedVersion(
                "识别为 async-profiler html 变体，本轮解析器只实装 collapsed（§8.3 能力属实，偏差 D-P4-04）"
                    .to_string(),
            ));
        }
        let measured = probe(&text, PROBE_LINE_LIMIT);
        if let Some(reason) = measured.rejection() {
            return Err(ParserError::InvalidFormat(format!(
                "不是 CPU Profile collapsed：{reason}"
            )));
        }
        // 标题行/内容特征齐全但结构只到次要档：仍给 Experimental，让上层决定。
        // `detect` 只拿到字节流、拿不到文件名（`ReadSeek` 无 `label()`），因此
        // 扩展名提示只能留空——不把「无提示」读成「提示为未知」。
        Ok(decide(measured, None))
    }

    fn validate(
        &self,
        input: &mut dyn ReadSeek,
        _options: &ParseOptions,
    ) -> ParserResult<ValidationResult> {
        let head = read_head(input, VALIDATE_HEAD_BYTES)?;
        let text = String::from_utf8_lossy(&head).into_owned();
        let measured = probe(&text, PROBE_LINE_LIMIT);
        let mut issues = Vec::new();
        if measured.considered == 0 {
            return Ok(ValidationResult {
                ok: false,
                input_size: None,
                estimated_records: None,
                issues: vec![ParseIssue::error(
                    detect_issue::NO_PARSER,
                    "头部 64 KiB 内没有非空非注释行，无法确认可解析",
                )],
            });
        }
        if !measured.is_decisive() {
            issues.push(ParseIssue::warning(
                detect_issue::ONLY_SECONDARY_EVIDENCE,
                format!(
                    "结构证据不具决定性（命中 {}/{}），结果可能被标 PARTIAL",
                    measured.matched, measured.considered
                ),
            ));
        }
        if measured.depth_max > MAX_DEPTH {
            issues.push(ParseIssue::error(
                issue_codes::INVALID_RECORD_LENGTH,
                format!("存在帧深度超过 {MAX_DEPTH} 的行，疑似整行被当成单个帧"),
            ));
        }
        if measured.bad_weight > 0 {
            issues.push(ParseIssue::warning(
                crate::pp_issue::WEIGHT_NOT_SUMMABLE,
                format!("{} 行权重不可入账", measured.bad_weight),
            ));
        }
        if measured.comments == 0 {
            issues.push(ParseIssue::info(
                issue_codes::MISSING_REQUIRED_FIELD,
                "文件不含 `#` 注释头，采集参数（事件类型/间隔/线程模式）无文本内证据（§8.3 第 1/6 项）",
            ));
        }
        Ok(ValidationResult {
            ok: measured.rejection().is_none(),
            input_size: None,
            // 只读头部：总行数未知，宁可 None 也不按比例编估计值（§14.1 不得造数）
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
        let measured = probe(&text, usize::MAX);
        if let Some(reason) = measured.rejection() {
            return Err(ParserError::InvalidFormat(format!(
                "输入不符合 collapsed 结构：{reason}（§6.2 结构不兼容必须拒绝）"
            )));
        }
        let lines = split_lines(&text);
        let version = format_version();
        let format_version_text = version.raw.clone();
        let mut metadata = ParseMetadata::started(
            format!("parse-{}", jpa_kernel::Uuid::now_v7()),
            source_id.clone(),
            PROFILE_PARSER_ID,
            PROFILE_PARSER_VERSION,
            DataFormat::CpuProfile,
            input_size,
            started.clone(),
        );
        metadata.format_version = Some(format_version_text.clone());
        let options_fingerprint = options.fingerprint();
        metadata.options_fingerprint = Some(options_fingerprint.clone());
        metadata.input_sha256 = Some(sha256_hex(&bytes));
        metadata.producer_label =
            Some("async-profiler: -o collapsed / -o flamegraph=collapsed".to_string());
        let mut session = Session {
            options_fingerprint,
            source_id: source_id.clone(),
            format_version: format_version_text,
            thread_prefix: self.thread_prefix,
            profile_type: self.profile_type,
            weight_unit: self.weight_unit,
            seq: 0,
            tally: Tally::default(),
            issues: Vec::new(),
            chains: Default::default(),
        };
        if std::str::from_utf8(&bytes).is_err() {
            session.issues.push(ParseIssue::warning(
                issue_codes::INVALID_ENCODING,
                "输入含非 UTF-8 字节，已按 lossy 转换解析：记录里的字节偏移基于转换后文本，\
                 与原始文件偏移可能不一致（§13.2 定位口径说明）",
            ));
        }
        let mut writer = BatchWriter::new(sink, &options, started.clone());
        // 会话记录先落流：下游按 record_type 分派时，会话是其余记录的容器
        let session_record = session.session_record(input_size, lines.len() as u64, None);
        session.emit(&mut writer, vec![session_record], &started)?;
        let mut cancelled = false;
        let mut stack_buffer: Vec<ParsedRecord> = Vec::new();

        for line in &lines {
            if options.is_cancelled() {
                cancelled = true;
                break;
            }
            match classify_line(line.text) {
                LineKind::Blank => continue,
                LineKind::Comment | LineKind::Foreign => {
                    if line.text.trim().is_empty() {
                        continue;
                    }
                    session.tally.foreign_lines += 1;
                    let scope = if line.text.trim_start().starts_with('#') {
                        "注释头"
                    } else {
                        "结构外"
                    };
                    let record = session.log_record(
                        line.text.trim(),
                        line.byte_start,
                        line.byte_end,
                        line.lineno,
                        scope,
                    );
                    session.emit(&mut writer, vec![record], &started)?;
                    continue;
                }
                LineKind::Collapse => {}
            }
            let Some(collapse) = collapse_line(line.text.trim()) else {
                continue;
            };
            let (hint, frames) = split_thread_prefix(&collapse.chain, session.thread_prefix);
            if frames.is_empty() {
                // 声明了 `-t` 但该行只有线程名没有帧：栈为空，不能凭空造一条空栈
                session.tally.foreign_lines += 1;
                let record = session.log_record(
                    line.text.trim(),
                    line.byte_start,
                    line.byte_end,
                    line.lineno,
                    "前缀后无帧",
                );
                session.emit(&mut writer, vec![record], &started)?;
                continue;
            }
            let owned: Vec<String> = frames
                .iter()
                .map(|frame| truncate_text(frame, 1024))
                .collect();
            let weight = summable_weight(&collapse.weight);
            let (stack_id, fresh) = intern_chain(&mut session.chains, &owned, line.lineno);
            if fresh {
                let entry = StackEntry {
                    stack_id: stack_id.clone(),
                    frames: owned.clone(),
                    profile: ChainProfile::of(owned.iter().map(String::as_str)),
                };
                session.tally.stacks += 1;
                session.tally.depth_max = session.tally.depth_max.max(entry.frames.len());
                let record = session.stack_record(&entry, line.lineno);
                stack_buffer.push(record);
                if entry.profile.all_unknown() {
                    session.issues.push(ParseIssue::info(
                        pp_issue::FRAME_KIND_UNDETERMINED,
                        format!(
                            "栈 {stack_id} 的 {} 帧全部无法按命名约定判定形态（§18.4 第 6 条：不得判为 Java）",
                            entry.frames.len()
                        ),
                    ));
                }
            }
            if weight.is_none() {
                session.tally.bad_weight += 1;
            } else if weight == Some(0) {
                session.tally.zero_weight += 1;
            }
            session.tally.samples += 1;
            if let Some(weight) = weight {
                session.tally.weight_total = session.tally.weight_total.saturating_add(weight);
            }
            let sample = session.sample_record(
                &collapse,
                &stack_id,
                hint,
                line.byte_start,
                line.byte_end,
                line.lineno,
                weight,
            );
            // 栈先于样本落流：data-access 只按流内顺序关联，倒过来会让样本找不到栈
            if !stack_buffer.is_empty() {
                let pending = std::mem::take(&mut stack_buffer);
                session.emit(&mut writer, pending, &started)?;
            }
            session.emit(&mut writer, vec![sample], &started)?;
            if options.errors_exhausted(session.tally.counts.failed) {
                session.issues.push(ParseIssue::error(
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
        // 末尾仍可能有未落流的栈（最后一行是新链的样本在 emit 时已清，这里兜底）
        if !stack_buffer.is_empty() {
            let pending = std::mem::take(&mut stack_buffer);
            session.emit(&mut writer, pending, &started)?;
        }
        let recording = session.recording_record(input_size);
        session.emit(&mut writer, vec![recording], &started)?;

        let counts = session.tally.counts;
        let mut issues = std::mem::take(&mut session.issues);
        if session.profile_type == DeclaredProfileType::Undeclared {
            issues.push(ParseIssue::warning(
                pp_issue::PROFILE_TYPE_UNDECLARED,
                "未声明采样事件类型：本批样本的 CPU / wall / alloc 语义不可判定，\
                 domain 的 `AggregationContext::may_sum_with` 将拒绝与其它来源相加（§8.4）",
            ));
        }
        if session.weight_unit == DeclaredWeightUnit::Unknown {
            issues.push(ParseIssue::warning(
                pp_issue::WEIGHT_UNIT_UNDECLARED,
                "未声明权重单位：Self/Total 只能按原始计数呈现，不得换算为时长或字节",
            ));
        }
        if !session.thread_prefix {
            issues.push(ParseIssue::info(
                pp_issue::THREAD_ATTRIBUTION_UNDECIDED,
                "未声明 `-t` 线程前缀：每行首段按栈帧处理，线程归属为 UNDECIDED（§18.4 第 6 条）",
            ));
        }
        if session.tally.zero_weight > 0 {
            issues.push(ParseIssue::info(
                pp_issue::ZERO_WEIGHT_SAMPLE,
                format!(
                    "{} 条样本权重为 0，火焰图宽度为 0，展示层必须显式处理而不是丢弃",
                    session.tally.zero_weight
                ),
            ));
        }
        if session.tally.bad_weight > 0 {
            issues.push(ParseIssue::warning(
                pp_issue::WEIGHT_NOT_SUMMABLE,
                format!(
                    "{} 条样本权重非法，已标 PARTIAL 且未计入权重合计",
                    session.tally.bad_weight
                ),
            ));
        }
        if session.tally.foreign_lines > 0 {
            issues.push(ParseIssue::warning(
                issue_codes::UNKNOWN_RECORD_TYPE,
                format!(
                    "{} 行未按样本入账（原文已保留为 LOG_LINE）",
                    session.tally.foreign_lines
                ),
            ));
        }
        if !bytes.is_empty() && *bytes.last().unwrap_or(&b'\n') != b'\n' {
            issues.push(ParseIssue::info(
                issue_codes::FILE_TRUNCATED,
                "文件末行无换行符，最后一行仍按完整行处理（collapsed 无结束标记）",
            ));
        }
        let affected_range = if bytes.is_empty() {
            None
        } else {
            U64Range::new(0, bytes.len() as u64).ok()
        };
        metadata.finish(Timestamp::now(), &counts, input_size);
        let confidence_limit = derive_confidence(&session.profile_type, &session.tally);
        let batches_written = writer.flushed();
        writer.finish(metadata.clone(), Timestamp::now())?;
        Ok(ParseReport {
            counts,
            affected_range,
            confidence_limit,
            metadata,
            issues,
            batches_written,
            support: if measured.is_decisive() {
                VersionSupport::Full
            } else {
                VersionSupport::Experimental
            },
        })
    }
}

// 行的语法分类已在 [`crate::grammar::classify_line`]，主循环直接复用，不再包一层。

/// 降级上限的推导（§4.1 末句：不允许用 `Ok` 掩盖部分失败）。
///
/// 顺序固定，保证同一输入永远得到同一句话——跨轮 diff 口径要求结论可复现。
fn derive_confidence(profile_type: &DeclaredProfileType, tally: &Tally) -> Option<String> {
    if *profile_type == DeclaredProfileType::Undeclared {
        return Some("采样事件类型未声明，跨来源聚合不可相加".to_string());
    }
    if tally.bad_weight > 0 {
        return Some(format!("{} 条样本权重非法，未进入合计", tally.bad_weight));
    }
    if tally.foreign_lines > 0 {
        return Some(format!("{} 行未识别，只保留原文", tally.foreign_lines));
    }
    None
}

/// 供集成测试与 CLI 预检使用：把整段文本按 collapsed 数一遍
/// (样本行数, 唯一栈数, 权重合计)。**不写 Sink**，因此不产生溯源记录。
#[doc(hidden)]
pub fn debug_counts(text: &str) -> (u64, usize, u64) {
    let mut chains = std::collections::HashMap::new();
    let mut samples = 0u64;
    let mut total = 0u64;
    for line in split_lines(text) {
        if classify_line(line.text) != LineKind::Collapse {
            continue;
        }
        let Some(collapse) = collapse_line(line.text.trim()) else {
            continue;
        };
        let owned: Vec<String> = collapse
            .chain
            .iter()
            .map(|frame| (*frame).to_string())
            .collect();
        intern_chain(&mut chains, &owned, line.lineno);
        samples += 1;
        if let Some(weight) = summable_weight(&collapse.weight) {
            total = total.saturating_add(weight);
        }
    }
    (samples, chains.len(), total)
}
