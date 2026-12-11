//! `jpa-parser-gc-log` —— GC Log 解析器（JPA-09-003 §4.5.4；计划 §5 从 `data-format` 拆出）。
//!
//! 拆分是**纯搬迁**：P2 的 `jpa_data_format::gc_log` 单文件按 §9.3 五阶段展开为
//! 目录树（`tokenizer` = 阶段 3、`grammar` = 阶段 4、`normalizer` = 阶段 5，
//! 阶段 1/2 在 `detector`），块内容逐字不变，映射表见
//! `scripts/dev/apply-parser-split.py`。
//! GC Log 解析器（JPA-07-004 §9）。
//!
//! §9.3 要求解析按**五个显式阶段**推进，且「优先使用明确的语法解析器，避免依赖
//! 一组过于宽泛的正则表达式」。本文件的阶段边界与规范逐条对应：
//!
//! | §9.3 阶段 | 实现位置 |
//! |---|---|
//! | 1 格式识别 | [`GcLogParser::classify`]（装饰器前缀 + `gc` 标签 → Unified；`[GC (`/`[Full GC` → Legacy） |
//! | 2 版本识别 | [`GcLogParser::jdk_major`] + [`GcLogParser::version_support`]（§6.3 三要点） |
//! | 3 Tokenization | [`GcLogParser::tokenize`] + [`split_decorators`]（只切字段，不判语义） |
//! | 4 Grammar Parsing | [`UnifiedLine::parse`] / [`LegacyLine::parse`] + [`collect_usages`] |
//! | 5 Semantic Mapping | [`GcLogParser::phase_records`] / [`GcLogParser::cycle_records`]（§9.5 八类输出） |
//!
//! 两条硬纪律（§9.4 / §9.6）由类型与测试共同钉住：
//!
//! - **一轮 GC 跨多条日志**：`gc,start` 开周期、主标签 `gc` 带堆变化与时长闭周期，
//!   按 GC ID 合并进 [`Cycle`]，绝不把每行当成一轮独立 GC；
//! - **不完整日志不得补造**：只有开始没有结束的周期标 `PARTIAL` 且时长为 `None`，
//!   问题码 [`gc_issue::CYCLE_UNCLOSED`] 说明为何没有时长。

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![warn(missing_debug_implementations)]

// 解析层契约经 crate 根同名可达：搬迁期间 `crate::descriptor::…` 等旧路径不改写。

// 本 crate 自己的 `detector`（§10.2 / §9.3 阶段 1）与 `jpa_parser_core::detector`
// 同名，因此核心侧只按项透出，模块名让给本 crate 的识别阶段。
pub use jpa_parser_core::{descriptor, error, input, ir, options, result, sink, timeconv, traits};

pub use jpa_parser_core::{
    issue_codes, local_offset_sec, parse_duration_with_unit, parse_iso8601, parse_iso8601_with,
    parse_iso_duration_ns, parse_relative_seconds_ns, read_head, sha256_hex, to_parsed_timestamp,
    truncate_text, BatchWriter, Candidate, CountingSink, DataFormat, DetectEvidence, Detection,
    DetectionResult, FormatDetector, FormatVersion, HeapRecordPayload, InputType, Inspection,
    IsoInstant, IssueRelay, IssueSeverity, JvmEventPayload, LogPayload, MemorySink, MetricPayload,
    OutcomeCounts, ParseIssue, ParseMetadata, ParseOptions, ParseReport, ParseSink, ParsedBatch,
    ParsedPayload, ParsedRecord, ParsedTimestamp, Parser, ParserCapabilities, ParserDescriptor,
    ParserError, ParserInput, ParserRegistry, ParserResult, Producer, ProfileSamplePayload,
    RawPayloadReference, ReadSeek, RecordQuality, SinkError, SourceReference, SupportedVersion,
    ThreadKind, ThreadSnapshotPayload, TraceSpanPayload, ValidationResult, VersionSupport,
};

pub mod detector;
pub mod grammar;
pub mod normalizer;
pub mod parser;
pub mod tokenizer;

// 阶段文件里的 `use crate::*;` 依赖下面这组 re-export：兄弟模块的公开项一律经 crate 根可达。

pub use detector::*;
pub use grammar::*;
pub use normalizer::*;
pub use parser::*;
pub use tokenizer::*;

// 以下两个模块逐字搬自原文件，留在 crate 根以保持 `crate::record_type::X` 与

// `crate::*_issue::X` 这两条路径在搬迁后仍然成立。

/// 解析器标识（§19.1 审计与 §13.2 溯源都必须能回溯到具体解析器）。
pub const GC_LOG_PARSER_ID: &str = "gc-log";

/// 解析器版本（§4.2 要求可追溯，与 crate 版本一致）。
pub const GC_LOG_PARSER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 单调轴回退容忍量：1 ms 以内的抖动算打印误差，超过则判为轮转/拼接。
const ROTATION_TOLERANCE_NS: i64 = 1_000_000;

/// §9.5 要求的八类 GC 输出，外加 §9.2 点名的 Safepoint 与不丢数据的兜底行。
///
/// `SAFEPOINT` 在 §9.2 是解析目标、在 §9.5 未单独列类，本实现的归类口径是
/// 「属于 GC Diagnostic Metadata 家族但保留独立类型标签」——下游按类型过滤时
/// 既能拿到安全点，也不会把它误当成一轮 GC。
pub mod record_type {
    /// GC 周期（按 GC ID 合并后的事件）
    pub const GC_EVENT: &str = "GC_EVENT";
    /// GC 阶段
    pub const GC_PHASE: &str = "GC_PHASE";
    /// GC 停顿
    pub const GC_PAUSE: &str = "GC_PAUSE";
    /// 堆使用快照
    pub const HEAP_USAGE_SNAPSHOT: &str = "HEAP_USAGE_SNAPSHOT";
    /// 分代使用
    pub const GENERATION_USAGE: &str = "GENERATION_USAGE";
    /// 元空间使用
    pub const METASPACE_USAGE: &str = "METASPACE_USAGE";
    /// 并发阶段
    pub const CONCURRENT_PHASE: &str = "CONCURRENT_PHASE";
    /// GC 诊断元数据
    pub const GC_DIAGNOSTIC_METADATA: &str = "GC_DIAGNOSTIC_METADATA";
    /// 安全点（§9.2）
    pub const SAFEPOINT: &str = "SAFEPOINT";
    /// 未能映射为 GC 语义的原文行（§13.3 不得静默丢弃；WP-P3-006 点名
    /// 的 `UnparsedLine` 质量记录，与 [`gc_issue::UNPARSED_LINE`] 一一对应）
    pub const UNPARSED_LINE: &str = "UNPARSED_LINE";
    /// 全部类型标签。
    pub const ALL: [&str; 10] = [
        GC_EVENT,
        GC_PHASE,
        GC_PAUSE,
        HEAP_USAGE_SNAPSHOT,
        GENERATION_USAGE,
        METASPACE_USAGE,
        CONCURRENT_PHASE,
        GC_DIAGNOSTIC_METADATA,
        SAFEPOINT,
        UNPARSED_LINE,
    ];
}

/// GC 日志专用问题码。
///
/// §15.3 的标题是「常见问题」而不是封闭枚举（`ParseIssue::code` 是 `String`），
/// 因此这里补充格式专有码，并与 §15.3 的十四项互不侵占
/// （`gc_issue_never_collides_with_spec_codes` 断言两组码不相交）。
pub mod gc_issue {
    /// 该行未映射为 GC 语义（逐行产出 `UNPARSED_LINE` 记录并计入数据质量报告）。
    ///
    /// 早先这一语义顶用的是 `UNDECORATED_LINE`，但它盖的是两类事实：
    /// 「带装饰器但与 GC 无关」与「无装饰器也不符合传统语法」——前者装饰器完整，
    /// 称它 undecorated 是误标。现拆为两码，装饰器齐全度只归 `UNDECORATED_LINE`
    /// （文件级判定，见下）而不再逐行发码（WP-P3-006）。
    pub const UNPARSED_LINE: &str = "UNPARSED_LINE";
    /// 文件级观察：判为 Unified 的日志里只有少数行带装饰器（可能存在多行事件/截断）。
    pub const UNDECORATED_LINE: &str = "UNDECORATED_LINE";
    /// 检测到日志轮转 / 多段拼接（单调轴回退）
    pub const LOG_ROTATION: &str = "LOG_ROTATION";
    /// 周期只有开始没有结束（**不得补造时长**）
    pub const CYCLE_UNCLOSED: &str = "CYCLE_UNCLOSED";
    /// 原始日志未给出时长（不得由首尾时间推算）
    pub const DURATION_NOT_REPORTED: &str = "DURATION_NOT_REPORTED";
    /// 双时间轴的墙钟-单调锚点存在漂移，映射带不确定度
    pub const TIME_ANCHOR_DRIFT: &str = "TIME_ANCHOR_DRIFT";
    /// 数值缺少单位，按未知单位保留
    pub const UNIT_UNKNOWN: &str = "UNIT_UNKNOWN";
    /// 全部问题码。
    pub const ALL: [&str; 7] = [
        UNPARSED_LINE,
        UNDECORATED_LINE,
        LOG_ROTATION,
        CYCLE_UNCLOSED,
        DURATION_NOT_REPORTED,
        TIME_ANCHOR_DRIFT,
        UNIT_UNKNOWN,
    ];
}

// 单元用例模块逐字保留 `#[cfg(test)] mod tests { … }` 外壳（内含 `use super::*`），

// 用 `include!` 拼回 crate 根，断言与夹具一行不改。

include!("tests.rs");
