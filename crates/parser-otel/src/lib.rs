//! `jpa-parser-otel` —— OTLP 离线接入解析器（JPA-09-003 §4.5；P6 计划 Stage 1 建档、
//! Stage 3 落地实现；WP-P6-009）。
//!
//! 规范依据：`JPA-03-009` §18（OTLP 接入：§18.1 模块划分 protocol/decoder/normalizer/
//! resource 四段、§18.2 五条实现要求、§18.3 信号范围）、`JPA-07-004` §6.1（六级识别）、
//! §4.3（**能力声明必须属实**）、`JPA-03-009` §16.4（原文「不应把 Trace 文件
//! 错误标记为 HPROF 或 Thread Dump」，本 crate 落成**歧义一律判不识别**）、
//! `JPA-04-009` §5（Span 语义）、`JPA-02-011` §7（时间语义）。
//!
//! ## 交付状态（Stage 3 起）
//!
//! 五个模块全部落地，能力档位随之从 `Unsupported` 改为 **`Compatible`**：
//!
//! | WP | 主题 | 模块 |
//! |---|---|---|
//! | WP-P6-009 | protobuf wire reader（四类 wire type / 未知字段保留 / 深度与长度上限） | [`wire`] |
//! | WP-P6-009 | OTLP Trace 字段号表（每号写来源注释，全仓唯一权威） | [`messages`] |
//! | WP-P6-009 | proto3 JSON 映射（base64 与 hex 标识 / 64 位整数字符串 / 枚举双接受） | [`json`] |
//! | WP-P6-009 | 无魔数的内容识别（结构证据 + 必需字段回读双门槛） | [`detector`] |
//! | WP-P6-009 | Resource / Scope / Span 归一到统一事件模型 | [`normalizer`] |
//! | — | Metrics / Logs 信号 | 显式 `Unsupported` **计数**（P6 计划「明确不做」第 2 条） |
//!
//! **为什么是 `Compatible` 而不是 `Full`**：本轮全部证据来自 POC-12 的**自产导出器**
//! 生成的四批 OTLP（GD-P25 ~ GD-P29），未接真实 OTel SDK 产物 ⇒ 入口文档 **D-96** /
//! 风险 **R-57**。`Full` 会声明「任何符合 v1 的 OTLP 都能完整解析」，而 R-59 恰恰
//! 记着「自研字段覆盖不全是已知代价」。`JPA-07-004 §4.3` 禁止能力声明超出证据。
//!
//! ## 三条写代码前必须知道的硬事实（POC-12 实测，非推测）
//!
//! 证据：`poc/reports/POC-12-实验报告.md`、`poc/reports/data/POC-12-{console,cross-decode}.txt`、
//! 独立清单器 `tests/fixtures/scripts/otlp-census.py`。
//!
//! 1. **OTLP 没有魔数**（`JPA-03-009 §18.2` 第 1 条），判定只能靠内容证据：JSON 键形状
//!    或 protobuf 帧自洽 + 必需字段回读。因此本 crate 的 `detect` 与其余五个解析器
//!    **范式不同**——HPROF 有 `JAVA PROFILE` 魔数、JFR 有 chunk 头，OTLP 两者皆无。
//!    扩展面还特别危险：`DataFormat::Otlp.extensions()` 是 `["json","pb"]`，而
//!    `["json"]` 同时属于 `JmxSnapshot`（`descriptor.rs:67`）——**扩展名在这里连辅助
//!    线索都算不上**，只用它判定必然把 JMX 快照导出误标成 OTLP（§16.4 禁令）。
//! 2. **字段号写错会「自洽地全错」**。POC-12 实跑期间踩到一次：`Span` 的
//!    `attributes` / `events` / `links` / `status` 真实字段号是 **9 / 11 / 13 / 15**，
//!    误读成连续号段 9/10/11/12 后，span 数、trace 数、父子链**全部仍对得上**，
//!    只有属性整片为空——计数相等完全不等于同一批数据。因此 [`messages`] 是全仓库
//!    **唯一**权威号码表，每个号写来源注释；夹具侧 `otlp-census.py` 的表分开书写、
//!    互不回读，两表不一致即由 DS-TRACE 逐数对账翻红
//!    （P6 入口文档 **D-98** / **R-63** / **PD-24**）。
//! 3. **缺字段不得读成零值**。GD-P27 负样本实测：三条 Span 全部缺必需字段，
//!    文件口径仍是 3 条而解码口径保留 2 条（逐条拒收 `#0 bad-trace-id`，不是整份失败）。
//!    `startTimeUnixNano` 缺失时读 0 会把「没有该字段」伪装成「时间戳是 epoch」。
//!    两个口径必须同时保留（`tests/golden/trace/GD-P27-negative-and-GD-P20-synthetic.yaml`）。
//!
//! ## 依赖纪律（三条，被守护测试钉住）
//!
//! 1. 只允许 `jpa-kernel` + `jpa-parser-core` + `serde`/`serde_json`；
//! 2. **不碰 `domain` / `storage` / `data-access` / `query`**——解析器只交批次，
//!    `Span → domain::trace::Span` 的映射住在 `data-access`（与 WP-P5-004 的
//!    `entity_store/hprof.rs` 同构），编号池见 P6 计划 §Stage 2；
//! 3. **不引用兄弟解析器**，尤其不得借 `parser-thread-dump::detector` 复用判据
//!    （反喂负例要求「把 OTLP 喂进 thread-dump 检测器必须仍判不匹配」，共享代码
//!    会让这条反例变成同义反复）。

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![warn(missing_debug_implementations)]

// 解析层契约经 crate 根同名可达，与其余五个解析器 crate 保持同一写法。
pub use jpa_parser_core::{descriptor, error, input, ir, options, result, sink, traits};

pub use jpa_parser_core::{
    read_head, sha256_hex, BatchWriter, Candidate, DataFormat, DetectEvidence, Detection,
    DetectionResult, FormatDetector, FormatVersion, InputType, Inspection, IssueSeverity,
    MemorySink, OutcomeCounts, ParseIssue, ParseMetadata, ParseOptions, ParseReport, ParseSink,
    ParsedBatch, ParsedPayload, ParsedRecord, ParsedTimestamp, Parser, ParserCapabilities,
    ParserDescriptor, ParserError, ParserInput, ParserRegistry, ParserResult, RawPayloadReference,
    ReadSeek, RecordQuality, SourceReference, SupportedVersion, TraceSpanPayload, ValidationResult,
    VersionSupport,
};

pub mod detector;
pub mod json;
pub mod messages;
pub mod normalizer;
pub mod wire;

use detector::Encoding;
use jpa_kernel::{Timestamp, U64Range};
use json::SignalCounts;
use normalizer::{NormalizeContext, OtelNormalizer, TraceNormalizer};

/// OTLP 格式标识（`DataFormat::Otlp`，`descriptor.rs:20` 已预置，本 crate 是第一个消费者）。
pub const OTLP_FORMAT: DataFormat = DataFormat::Otlp;

/// 解析器 id（注册表分派键；写进 `data_source.parser_id`，是审计事实）。
pub const OTLP_PARSER_ID: &str = "otel-otlp";

/// 解析器语义版本。**与 OTLP 协议版本刻意不同步**：协议是 1.1，本实现是 0.1.0，
/// 混用会让「协议升级」与「实现修 bug」在 `raw_record_index` 里无法区分。
pub const OTLP_PARSER_VERSION: &str = "0.1.0";

/// OTLP 协议档位（`opentelemetry-proto` collector `v1`）。
pub const OTLP_PROTOCOL_VERSION: &str = "v1";

/// 本实现声明的协议版本对象（`detect` 与 descriptor 共用一处构造，避免两处漂移）。
pub fn otlp_format_version() -> FormatVersion {
    FormatVersion::numeric(1, 1).with_raw(OTLP_PROTOCOL_VERSION.to_string())
}

/// issue 码命名空间（与 `hprof_issue` / `jfr_issue` 同一范式：码前缀即来源模块，
/// 报告里出现 `otlp-*` 不需要额外上下文就能定位）。
pub mod otlp_issue {
    /// 无魔数，仅结构证据（每次 `detect` 命中都出一条，让「这是判定而非魔数」可审计）
    pub const CONTENT_ONLY: &str = "otlp-content-only-evidence";
    /// 未知字段被保留（§18.2 第 3 条）
    pub const UNKNOWN_FIELD_KEPT: &str = "otlp-unknown-field-kept";
    /// Metrics / Logs 信号不在本轮范围（计数上报，不静默丢弃）
    pub const SIGNAL_UNSUPPORTED: &str = "otlp-signal-unsupported";
    /// 输入不被认领为 OTLP（`validate` 用它替代 `Err`，好让调用方拿到完整理由）
    pub const NOT_CLAIMED: &str = "otlp-not-claimed";
    /// Resource 给不出 `JvmInstance` 标识（保持 `None`，不硬凑）
    pub const NO_JVM_INSTANCE: &str = "otlp-no-jvm-instance";
    /// `AnyValue` 有未识别分支（值为 `<unsupported …>` 而非零值）
    pub const ATTR_UNSUPPORTED: &str = "otlp-attribute-unsupported";
    /// 属性键占用了解析器的私有命名空间 `jpa.otlp.*`（用户数据胜出并出声）
    pub const NAMESPACE_CLASH: &str = "otlp-attribute-namespace-clash";
    /// 逐条拒收的 Span（§18.2 第 4 条：部分成功而不是整份判废）
    pub const SPAN_REJECTED: &str = "otlp-span-rejected";
    /// `detect` 只看窗口内字节，超限输入的最终计数以 `parse` 为准
    pub const WINDOW_TRUNCATED: &str = "otlp-detect-window-truncated";
}

/// OTLP 解析器（WP-P6-009 的承载体）。
#[derive(Debug, Default, Clone, Copy)]
pub struct OtelParser;

impl OtelParser {
    /// 新建解析器。
    pub const fn new() -> Self {
        Self
    }

    /// 读窗口内字节并判定编码臂（`detect` 与 `parse` 共用同一判据，不分两套）。
    ///
    /// `read_head` **不 seek**（`input.rs:220`），因此必须先 `rewind`——与
    /// `parser-hprof::detect` / `parser-jfr::detect` 同一写法。
    fn probe_of(input: &mut dyn ReadSeek) -> ParserResult<detector::Probe> {
        input.rewind().ok();
        let head = read_head(input, detector::DETECT_WINDOW)?;
        detector::probe(&head).map_err(|reject| ParserError::InvalidFormat(reject.message()))
    }

    /// 选臂 + 解码（`parse` 与 [`OtelParser::census`] 的唯一一条解码线）。
    ///
    /// 抽出来不是为了少写几行：两遍实现选臂判据必然漂移，而「`detect` 说 JSON、
    /// `parse` 按 protobuf 解」的症状是静默产 0 条记录。
    fn decode(bytes: &[u8], probe: &detector::Probe) -> ParserResult<Decoded> {
        match probe.encoding {
            Encoding::Json => {
                let text = String::from_utf8_lossy(bytes).into_owned();
                // 三信号计数从原文取：宽松臂按原始 Value 逐条走，不带文档级键统计
                let signals = json::signal_counts(&text).unwrap_or_default();
                let (docs, rejects) = json::decode_json_lenient(&text);
                Ok(Decoded {
                    docs,
                    rejects,
                    signals,
                })
            }
            Encoding::Protobuf => {
                // protobuf 臂没有逐条拒收：长度前缀坏了就不知道下一条 Span 从哪开始
                // （`messages::decode_protobuf` 的头注）。线型层面读不通即整份判废，
                // 不能退化成「0 条 Span 的合法文档」——那是把损坏读成空。
                Ok(Decoded {
                    docs: messages::decode_protobuf(bytes)
                        .map_err(|error| ParserError::CorruptedData(error.to_string()))?,
                    rejects: Vec::new(),
                    signals: SignalCounts::default(),
                })
            }
        }
    }

    /// 结构事实清单：整份输入解到归一层并原样交出去。
    ///
    /// 存在的理由是 golden 对账的**独立性**（PD-24 / R-23）：
    /// `tests/golden/trace/*.yaml` 的承重项是归一层的事实（孤儿父 6、事件成员数 12、
    /// 带属性 Span 数 180……），而 `ParseReport` 只有条数与 issue。若这些数不外露，
    /// 集成测试就只能照着 census 脚本再实现一遍判据——那等于把被测实现与期望值
    /// 做成同源，正是首轮 POC-12 假绿的形态。
    ///
    /// 两编码臂的线型错误在此返回 `Err`（与 `parse` 同一分类），**不**返回半份清单。
    pub fn census(&self, bytes: &[u8], source_id: &str) -> ParserResult<normalizer::Normalized> {
        let probe = detector::probe(&bytes[..bytes.len().min(detector::DETECT_WINDOW)])
            .map_err(|reject| ParserError::InvalidFormat(reject.message()))?;
        let decoded = Self::decode(bytes, &probe)?;
        let context = NormalizeContext {
            signals: decoded.signals,
            ..NormalizeContext::new(
                source_id,
                format!("{}-{}", OTLP_PROTOCOL_VERSION, probe.encoding.label()),
                probe.encoding,
            )
        };
        TraceNormalizer
            .normalize((decoded.docs, decoded.rejects), &context)
            .map_err(|error| ParserError::Normalization(error.message()))
    }
}

/// [`OtelParser::decode`] 的产物（选臂结论由调用方的 `probe` 带着，不重复存一份）。
struct Decoded {
    docs: Vec<messages::ExportTrace>,
    rejects: Vec<json::SpanReject>,
    signals: SignalCounts,
}

impl Parser for OtelParser {
    fn descriptor(&self) -> ParserDescriptor {
        // 能力声明按**已交付的部分**给，一项都不提前点亮：
        // · `streaming = false`——OTLP 是请求级自包含文档，protobuf 臂的长度前缀
        //   必须整体校验（`wire.rs` 的上限护栏按整份输入生效），无法流式产出；
        // · `requires_index = false`——无 HPROF 那样的两遍扫描；
        // · `random_access = false`——protobuf 无偏移表，JSON 也无索引；
        // · `partial_result = true`——逐条拒收非法 Span 而不整份失败是 §18.2 第 4 条
        //   的硬要求，且 GD-P27 已把该行为钉成 golden（3 条 / 保留 2 条）；
        // · `parallel = false` / `incremental = false` / `resumable = false`——同 HPROF 理由。
        ParserDescriptor::new(OTLP_PARSER_ID, "OTLP", OTLP_PARSER_VERSION, OTLP_FORMAT)
            .with_capabilities(ParserCapabilities {
                partial_result: true,
                ..ParserCapabilities::NONE
            })
            .with_version(
                otlp_format_version(),
                VersionSupport::Compatible,
                "OTLP/HTTP `collector/v1` 协议档（JSON 与 Protobuf 两编码等价支持，\
             JPA-03-009 §18.2 第 2 条）。给 Compatible 而非 Full 的依据：本轮证据只到 \
             POC-12 自产导出器的四批夹具（GD-P25~GD-P29），未接真实 OTel SDK 产物\
             （入口文档 D-96 / 风险 R-57），且自研字段号表的覆盖不全是已登记代价（R-59）。\
             Unsupported 已被 Stage 3 的实现替换——那会让 `allows_parsing()` 恒假，\
             注册即等于拒绝。",
            )
    }

    fn detect(&self, input: &mut dyn ReadSeek) -> ParserResult<DetectionResult> {
        let probe = Self::probe_of(input)?;
        // `probe_of` 之后流的读位置 = 窗口内实际读到的字节数（`read_head` 不 rewind）：
        // 用它而不是输入总长来判断「判定是否被窗口截断」，否则短输入也会被判超限。
        let head_len = input.stream_position().ok().unwrap_or(0) as usize;
        let mut issues = vec![ParseIssue::info(
            otlp_issue::CONTENT_ONLY,
            format!(
                "OTLP 无魔数：本判定由 {} 臂的结构证据给出——{} 个 `resourceSpans`、\
                 {} 条 Span 的必需标识回读通过（判定窗口 {} 字节，证据级别 STRUCTURE）",
                probe.encoding.label(),
                probe.resource_spans,
                probe.readback_spans,
                head_len,
            ),
        )];
        if !probe.other_signals.is_empty() {
            // §18.2 第 4 条 + 「明确不做」第 2 条：非 Trace 信号必须点名计数
            issues.push(ParseIssue::warning(
                otlp_issue::SIGNAL_UNSUPPORTED,
                format!(
                    "文档顶层还含 {}（本轮不解码，Metrics / Logs 不在 WP-P6-009 范围）",
                    probe.other_signals.join(" / ")
                ),
            ));
        }
        if probe.invalid_id_spans > 0 {
            issues.push(ParseIssue::warning(
                otlp_issue::SPAN_REJECTED,
                format!(
                    "窗口内 {} 条 Span 的 traceId/spanId 长度不符合规范（{} 条回读通过）：\
                     文件口径与解码口径必须分开报，不得整份判废也不得补成零值",
                    probe.invalid_id_spans, probe.readback_spans
                ),
            ));
        }
        if head_len >= detector::DETECT_WINDOW {
            issues.push(ParseIssue::info(
                otlp_issue::WINDOW_TRUNCATED,
                format!(
                    "输入超过判定窗口 {} 字节，识别只依据窗口内证据；记录数与未知字段数\
                     以 `parse` 的全量解码为准",
                    detector::DETECT_WINDOW
                ),
            ));
        }
        Ok(DetectionResult {
            format: OTLP_FORMAT,
            evidence: detector::EVIDENCE,
            version: Some(otlp_format_version()),
            support: VersionSupport::Compatible,
            issues,
            source_timestamp_ms: None,
        })
    }

    fn validate(
        &self,
        input: &mut dyn ReadSeek,
        _options: &ParseOptions,
    ) -> ParserResult<ValidationResult> {
        // 体量：seek 到末尾取长度，失败（不可Seek 的流）就是 `None`，不按 0 报。
        let input_size = input.seek(std::io::SeekFrom::End(0)).ok();
        input.rewind().ok();
        let mut issues = Vec::new();
        let head = read_head(input, detector::DETECT_WINDOW)?;
        let truncated = head.len() >= detector::DETECT_WINDOW;
        let probe = match detector::probe(&head) {
            Ok(probe) => probe,
            Err(reject) => {
                // `ok = false` + 不带任何数字：在认领不了的输入上估记录数等于编数字
                issues.push(ParseIssue::error(
                    otlp_issue::NOT_CLAIMED,
                    format!(
                        "{}（依据见 JPA-03-009 §18.2 第 1 条 / §16.4）",
                        reject.message()
                    ),
                ));
                return Ok(ValidationResult {
                    ok: false,
                    input_size,
                    estimated_records: None,
                    issues,
                });
            }
        };
        issues.push(ParseIssue::info(
            otlp_issue::CONTENT_ONLY,
            format!(
                "{} 臂判定成立：{} 个 `resourceSpans` / {} 条 Span / {} 条标识回读通过",
                probe.encoding.label(),
                probe.resource_spans,
                probe.spans_seen,
                probe.readback_spans
            ),
        ));
        if probe.invalid_id_spans > 0 {
            issues.push(ParseIssue::warning(
                otlp_issue::SPAN_REJECTED,
                format!(
                    "{} 条 Span 的必需标识非法，`parse` 会逐条拒收（部分成功，不整份判废）",
                    probe.invalid_id_spans
                ),
            ));
        }
        if !probe.other_signals.is_empty() {
            issues.push(ParseIssue::warning(
                otlp_issue::SIGNAL_UNSUPPORTED,
                format!("顶层还含 {}，本轮不解码", probe.other_signals.join(" / ")),
            ));
        }
        if truncated {
            // 只读了窗口：整份 Span 数未知，宁可 None 也不按窗口比例编估计值
            issues.push(ParseIssue::info(
                otlp_issue::WINDOW_TRUNCATED,
                format!(
                    "输入超出判定窗口 {} 字节，未给出记录数估计（H2 口径：未知就是未知）",
                    detector::DETECT_WINDOW
                ),
            ));
        }
        Ok(ValidationResult {
            ok: true,
            input_size,
            estimated_records: (!truncated).then_some(probe.spans_seen as u64),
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
        // 识别与解码同源于 `detector::probe`：两臂的选择必须与 `detect` 给上游的
        // 结论一致，否则「已识别为 OTLP/json」却按 protobuf 解——那会静默产 0 条。
        let head = &bytes[..bytes.len().min(detector::DETECT_WINDOW)];
        let probe =
            detector::probe(head).map_err(|reject| ParserError::InvalidFormat(reject.message()))?;
        let format_version = format!("{}-{}", OTLP_PROTOCOL_VERSION, probe.encoding.label());
        let mut metadata = ParseMetadata::started(
            format!("parse-{}", jpa_kernel::Uuid::now_v7()),
            source_id.clone(),
            OTLP_PARSER_ID,
            OTLP_PARSER_VERSION,
            OTLP_FORMAT,
            input_size,
            started.clone(),
        );
        metadata.format_version = Some(format_version.clone());
        metadata.options_fingerprint = Some(options.fingerprint());
        metadata.input_sha256 = Some(sha256_hex(&bytes));
        metadata.producer_label = Some(
            "opentelemetry-proto collector/v1 (OTLP/HTTP JSON + Protobuf, 自研解码)".to_string(),
        );

        let mut issues = vec![ParseIssue::info(
            otlp_issue::CONTENT_ONLY,
            format!(
                "按 {} 臂解码（无魔数，结构证据判定；窗口内标识回读通过 {} 条）",
                probe.encoding.label(),
                probe.readback_spans
            ),
        )];
        // 解码走与 `census` 完全同一条线（选臂 + 两臂解码 + 线型错误判废）。
        let decoded = Self::decode(&bytes, &probe)?;
        let (docs, rejects, signals) = (decoded.docs, decoded.rejects, decoded.signals);
        let context = NormalizeContext {
            signals,
            ..NormalizeContext::new(source_id.clone(), format_version.clone(), probe.encoding)
                .with_fingerprint(options.fingerprint())
        };
        let normalized = TraceNormalizer
            .normalize((docs, rejects), &context)
            .map_err(|error| ParserError::Normalization(error.message()))?;
        // `Normalized` 的字段要分头消费（records 被移动进写入循环、issues 被整段搬走），
        // 所以先把后面还要用的标量一次性读干净——手里留半个对象必然借用失败。
        let signal_issues = normalized.signal_issues();
        let has_instance_id = normalized.resource_has_jvm_instance_id();
        let unsupported_signals = normalized.signals.unsupported_total();
        let unknown_fields = normalized.unknown_fields;
        let emitted = normalized.spans_emitted;
        let rejected: Vec<String> = normalized
            .rejected
            .iter()
            .map(|reject| reject.label())
            .collect();
        let records = normalized.records;
        issues.extend(signal_issues);
        issues.extend(normalized.issues);
        if !rejected.is_empty() {
            issues.push(ParseIssue::warning(
                otlp_issue::SPAN_REJECTED,
                format!(
                    "逐条拒收 {} 条 Span：{}（文件口径 {} 条 / 解码口径 {} 条，两个数必须同时上报）",
                    rejected.len(),
                    rejected.join(", "),
                    emitted + rejected.len(),
                    emitted
                ),
            ));
        }
        if unknown_fields > 0 {
            issues.push(ParseIssue::info(
                otlp_issue::UNKNOWN_FIELD_KEPT,
                format!(
                    "全份共 {} 个规范外字段（含容器层）：已逐层计数保留，未误读成零值，\
                     也没有任何规范字段因未知字段而丢失",
                    unknown_fields
                ),
            ));
        }

        let mut writer = BatchWriter::new(sink, &options, started.clone());
        let mut counts = OutcomeCounts::default();
        let mut cancelled = false;
        for record in records {
            // 三档分开而不是只看 `partial`：缺时间/缺 kind 的记录既不是成功也不是
            // 失败，落 `unknown` 才不会被上游读成「全部解析成功」（§18.3 四分计数）。
            if record.quality.has_blocking_issue() {
                counts.failed += 1;
            } else if record.quality.partial
                || record.quality.state == jpa_kernel::QualityState::Observed
            {
                counts.unknown += 1;
            } else {
                counts.success += 1;
            }
            writer.push(record, started.clone())?;
            if options.is_cancelled() {
                cancelled = true;
                break;
            }
            if options.errors_exhausted(counts.failed) {
                return Err(ParserError::ResourceLimitExceeded(format!(
                    "问题记录数达到上限 {}",
                    options.max_errors
                )));
            }
        }
        // 被逐条拒收的 Span 走 `skipped`：不认识其必需字段，但可安全略过且已出声
        counts.skipped = rejected.len() as u64;
        if cancelled {
            writer.flush(Timestamp::now())?;
            return Err(ParserError::Cancelled);
        }
        let affected_range = if bytes.is_empty() {
            None
        } else {
            U64Range::new(0, bytes.len() as u64).ok()
        };
        metadata.finish(Timestamp::now(), &counts, bytes.len() as u64);
        let confidence_limit = if !rejected.is_empty() {
            Some(format!(
                "{} 条 Span 因必需标识非法被逐条拒收，返回的是 Partial Result",
                rejected.len()
            ))
        } else if !has_instance_id {
            Some(
                "Resource 未给出 jvm.instance.id：Span 的实例归属保持 None，跨域关联只能按来源键分组"
                    .to_string(),
            )
        } else if unsupported_signals > 0 {
            Some(format!(
                "文档含 {} 个 Metrics / Logs 元素，本轮不解码（已计数上报）",
                unsupported_signals
            ))
        } else {
            None
        };
        // 先把尾批推下去再取计数：`finish(self, ..)` 拿走所有权，它做的 flush
        // 不会回到 `flushed()`——不先 flush 就会把「已交付 N 批」报成 N-1 批。
        writer.flush(Timestamp::now())?;
        let batches_written = writer.flushed();
        writer.finish(metadata.clone(), Timestamp::now())?;
        Ok(ParseReport {
            counts,
            affected_range,
            confidence_limit,
            metadata,
            issues,
            batches_written,
            support: VersionSupport::Compatible,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 一条合法 OTLP/JSON（规范链 + 标识齐备）。
    const JSON_DOC: &str = r#"{"resourceSpans":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"svc"}}]},"scopeSpans":[{"scope":{"name":"poc","version":"1"},"spans":[{"traceId":"q6urq6urq6urq6urq6urqw==","spanId":"zc3Nzc3Nzc0=","name":"root","kind":"SPAN_KIND_SERVER","startTimeUnixNano":"1700000000000000000","endTimeUnixNano":"1700000000500000000"}]}]}]}"#;

    /// 一条合法 OTLP/Protobuf（与 `messages::testmsg` 共用号码表）。
    fn protobuf_doc() -> Vec<u8> {
        use messages::testmsg::{export_of, fixed64, lened, num};
        use messages::{span_field, SPAN_ID_LEN, TRACE_ID_LEN};
        let mut span = lened(span_field::TRACE_ID, &[0xAB; TRACE_ID_LEN]);
        span.extend(lened(span_field::SPAN_ID, &[0xCD; SPAN_ID_LEN]));
        span.extend(lened(span_field::NAME, b"root"));
        span.extend(num(span_field::KIND, 2));
        // 规范线型是 fixed64（`span_field` 注释），与导出器实写一致
        span.extend(fixed64(
            span_field::START_TIME_UNIX_NANO,
            1_700_000_000_000_000_000,
        ));
        span.extend(fixed64(
            span_field::END_TIME_UNIX_NANO,
            1_700_000_000_000_500_000,
        ));
        export_of(&span)
    }

    fn parse_bytes(bytes: Vec<u8>) -> ParseReport {
        let mut sink = MemorySink::default();
        OtelParser::new()
            .parse(
                ParserInput::memory(bytes),
                ParseOptions::default(),
                &mut sink,
            )
            .expect("两编码的真件形状必须解析成功")
    }

    #[test]
    fn capability_claim_matches_delivered_code() {
        let descriptor = OtelParser::new().descriptor();
        assert_eq!(descriptor.id, OTLP_PARSER_ID);
        assert_eq!(descriptor.format, OTLP_FORMAT);
        assert_eq!(descriptor.supported_versions.len(), 1, "只声明一个协议档");
        let declared = &descriptor.supported_versions[0];
        assert_eq!(declared.support, VersionSupport::Compatible);
        assert!(
            declared.support.allows_parsing(),
            "Stage 3 已落地，档位必须真的允许解析"
        );
        assert!(
            declared.basis.contains("D-96"),
            "档位理由要写清为什么不是 Full：{}",
            declared.basis
        );
        assert!(descriptor.capabilities.partial_result);
        assert!(
            !descriptor.capabilities.streaming,
            "protobuf 长度前缀要整体校验，声明流式即超出证据"
        );
    }

    #[test]
    fn detect_claims_both_encodings_with_decisive_evidence() {
        let parser = OtelParser::new();
        for (name, bytes) in [
            ("json", JSON_DOC.as_bytes().to_vec()),
            ("protobuf", protobuf_doc()),
        ] {
            let mut cursor = std::io::Cursor::new(bytes);
            let detection = parser
                .detect(&mut cursor)
                .unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_eq!(detection.format, OTLP_FORMAT);
            assert_eq!(detection.evidence, DetectEvidence::Structure);
            assert!(
                detection.evidence.is_decisive(),
                "Content 级证据在注册表看来等于没判定"
            );
            assert!(detection.should_parse());
            assert_eq!(
                detection.version.as_ref().map(|v| v.raw.as_str()),
                Some("v1")
            );
            assert!(detection
                .issues
                .iter()
                .any(|issue| issue.code == otlp_issue::CONTENT_ONLY));
        }
    }

    #[test]
    fn detect_rejects_inputs_it_cannot_claim() {
        let parser = OtelParser::new();
        // 线程快照文本（§16.4 的双向反例面在 parser-thread-dump 侧另有一条）
        let dump = b"Full thread dump OpenJDK 64-Bit Server VM (21.0.2 mixed mode):\n\"main\" #1\n";
        let mut cursor = std::io::Cursor::new(dump.to_vec());
        let error = parser
            .detect(&mut cursor)
            .expect_err("文本载体不得被认成 OTLP");
        assert!(
            matches!(error, ParserError::InvalidFormat(_)),
            "实际: {error:?}"
        );
        // 空输入同样判废而不是判「空 OTLP」
        let mut empty = std::io::Cursor::new(Vec::new());
        assert!(parser.detect(&mut empty).is_err());
    }

    #[test]
    fn validate_estimates_only_when_the_window_is_not_truncated() {
        let parser = OtelParser::new();
        let mut cursor = std::io::Cursor::new(JSON_DOC.as_bytes().to_vec());
        let validation = parser
            .validate(&mut cursor, &ParseOptions::default())
            .expect("validate 不报错");
        assert!(validation.ok);
        assert_eq!(
            validation.estimated_records,
            Some(1),
            "窗口未截断时可以给真实条数"
        );
        assert_eq!(validation.input_size, Some(JSON_DOC.len() as u64));

        let mut foreign = std::io::Cursor::new(b"{}".to_vec());
        let rejected = parser
            .validate(&mut foreign, &ParseOptions::default())
            .expect("拒绝也走 Ok");
        assert!(!rejected.ok);
        assert_eq!(
            rejected.estimated_records, None,
            "认领不了的输入不给任何数字"
        );
        assert_eq!(rejected.issues[0].code, otlp_issue::NOT_CLAIMED);
    }

    #[test]
    fn json_and_protobuf_arms_produce_the_same_records() {
        // §18.2 第 2 条「两编码等价」的机械形式：同一批事实两臂必须给同样的数
        let json_report = parse_bytes(JSON_DOC.as_bytes().to_vec());
        let pb_report = parse_bytes(protobuf_doc());
        for report in [&json_report, &pb_report] {
            assert_eq!(report.counts.total(), 1, "一条 Span 一条记录");
            assert_eq!(report.counts.failed, 0);
            assert_eq!(report.counts.skipped, 0);
            assert!(report.batches_written >= 1);
            assert_eq!(report.support, VersionSupport::Compatible);
        }
        let mut json_sink = MemorySink::default();
        OtelParser::new()
            .parse(
                ParserInput::memory(JSON_DOC.as_bytes().to_vec()),
                ParseOptions::default(),
                &mut json_sink,
            )
            .expect("json 臂");
        let mut pb_sink = MemorySink::default();
        OtelParser::new()
            .parse(
                ParserInput::memory(protobuf_doc()),
                ParseOptions::default(),
                &mut pb_sink,
            )
            .expect("pb 臂");
        for sink in [&json_sink, &pb_sink] {
            let record = &sink.records()[0];
            let ParsedPayload::TraceSpan(payload) = &record.payload else {
                panic!("必须是 TraceSpan");
            };
            assert_eq!(record.record_type, normalizer::record_type::TRACE_SPAN);
            assert_eq!(payload.trace_id, "abababababababababababababababab");
            assert_eq!(payload.span_id, "cdcdcdcdcdcdcdcd");
            assert_eq!(payload.name.as_deref(), Some("root"));
            assert_eq!(payload.kind.as_deref(), Some("SERVER"));
            assert_eq!(payload.start_unix_ns, Some(1_700_000_000_000_000_000));
            assert!(
                payload.jvm_instance_id.is_none(),
                "只有 service.name，凑不出实例"
            );
            assert!(record.timestamp.is_some());
        }
        // 标识书写风格两臂不同且必须分开计（GD-P25 base64 / GD-P26 bytes）
        let style = |sink: &MemorySink| {
            let record = sink.records()[0];
            record
                .payload
                .field(normalizer::field::ID_STYLE)
                .unwrap_or_default()
                .to_string()
        };
        assert_eq!(style(&json_sink), "base64");
        assert_eq!(style(&pb_sink), "bytes");
    }

    #[test]
    fn parse_keeps_valid_spans_and_skips_invalid_ones() {
        // GD-P27 的形状：三条 Span，第 0 条标识非法 ⇒ 2 条记录 + 1 条 skipped
        let negative = r#"{"resourceSpans":[{"scopeSpans":[{"spans":[{"traceId":"!!!not-base64!!!","spanId":"ZZ","name":"bad-b64"},{"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAAAAA=","name":"ok-1"},{"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAAAAA=","name":"ok-2"}]}]}]}"#;
        let mut sink = MemorySink::default();
        let report = OtelParser::new()
            .parse(
                ParserInput::memory(negative.as_bytes().to_vec()),
                ParseOptions::default(),
                &mut sink,
            )
            .expect("逐条拒收不得让整份失败");
        assert_eq!(sink.records().len(), 2);
        assert_eq!(
            report.counts.skipped, 1,
            "拒收条数必须落在 skipped，不能悄悄消失"
        );
        assert_eq!(report.counts.success + report.counts.unknown, 2);
        let limit = report.confidence_limit.expect("部分成功必须声明上限");
        assert!(limit.contains("逐条拒收"), "实际: {limit}");
        assert!(
            report
                .issues
                .iter()
                .any(|issue| issue.code == otlp_issue::SPAN_REJECTED
                    && issue.message.contains("#0 bad-trace-id")),
            "golden 断言的 `#0 bad-trace-id` 字面量要能在 issue 里找到"
        );
    }

    #[test]
    fn document_without_any_span_is_refused_not_empty_batch() {
        // 键链齐但没有任何合法 Span：`detect` 已在回读门槛判废，`parse` 不得产空报告
        let empty_spans = r#"{"resourceSpans":[{"scopeSpans":[{"spans":[{}]}]}]}"#;
        let mut sink = MemorySink::default();
        let error = OtelParser::new()
            .parse(
                ParserInput::memory(empty_spans.as_bytes().to_vec()),
                ParseOptions::default(),
                &mut sink,
            )
            .expect_err("空批次会被上游读成「这份 OTLP 里没有 Span」");
        assert!(
            matches!(error, ParserError::InvalidFormat(_)),
            "实际: {error:?}"
        );
        assert!(sink.records().is_empty());
    }

    #[test]
    fn metadata_carries_the_seven_traceability_fields() {
        let report = parse_bytes(JSON_DOC.as_bytes().to_vec());
        let metadata = &report.metadata;
        assert_eq!(metadata.parser_id, OTLP_PARSER_ID);
        assert_eq!(metadata.parser_version, OTLP_PARSER_VERSION);
        assert_eq!(metadata.format, OTLP_FORMAT);
        assert_eq!(metadata.format_version.as_deref(), Some("v1-json"));
        assert_eq!(
            metadata.input_sha256.as_deref(),
            Some(sha256_hex(JSON_DOC.as_bytes()).as_str())
        );
        assert!(metadata.options_fingerprint.is_some());
        assert!(metadata
            .producer_label
            .as_deref()
            .unwrap()
            .contains("collector/v1"));
        assert_eq!(
            metadata.records_total,
            report.counts.total(),
            "§18.3：元数据计数与报告计数必须同源"
        );
        assert!(
            metadata.completed_at.is_some(),
            "finish() 未跑就不会有完成时刻"
        );
    }

    #[test]
    fn metrics_only_document_is_not_claimed_and_says_which_signal() {
        let metrics = r#"{"resourceMetrics":[{"scopeMetrics":[{"metrics":[]}]}]}"#;
        let mut cursor = std::io::Cursor::new(metrics.as_bytes().to_vec());
        let error = OtelParser::new()
            .detect(&mut cursor)
            .expect_err("Metrics 不是 Trace，本轮不接");
        let why = error.to_string();
        assert!(why.contains("resourceMetrics"), "要点名是哪个信号：{why}");
    }

    #[test]
    fn mixed_document_claims_trace_and_reports_the_rest() {
        let mixed = r#"{"resourceSpans":[{"scopeSpans":[{"spans":[{"traceId":"AAAAAAAAAAAAAAAAAAAAAA==","spanId":"AAAAAAAAAAA=","name":"s"}]}]}],"resourceLogs":[{"logRecords":[]}]}"#;
        let mut cursor = std::io::Cursor::new(mixed.as_bytes().to_vec());
        let detection = OtelParser::new()
            .detect(&mut cursor)
            .expect("Trace 信号成立");
        let named = detection
            .issues
            .iter()
            .find(|issue| issue.code == otlp_issue::SIGNAL_UNSUPPORTED)
            .expect("非 Trace 信号必须出声");
        assert!(named.message.contains("resourceLogs"));
    }

    #[test]
    fn window_size_is_advertised_in_detection_and_probe() {
        // detect 的窗口常量必须与实现同一处，否则「窗口内证据」这句话无法核对
        assert_eq!(detector::DETECT_WINDOW, 1024 * 1024);
        assert!(detector::EVIDENCE.is_decisive());
        let parser = OtelParser::new();
        let mut cursor = std::io::Cursor::new(vec![b' '; 8]);
        assert!(parser.detect(&mut cursor).is_err(), "空白填充不是 OTLP");
    }
}
