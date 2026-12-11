//! `jpa-parser-jfr` —— JFR 解析器（JPA-09-003 §4.5.2；计划 §5 从 `data-format` 拆出）。
//!
//! 拆分是**纯搬迁**：P2 的 `jpa_data_format::jfr` 单文件按 `JPA-07-004` §6.1 的
//! 阶段边界展开为目录树，块内容逐字不变（映射表见
//! `scripts/dev/apply-parser-split.py`，用例名集合 diff 的证据见
//! `docs/reports/evidence/` 的 Stage B-1 自查日志）。
//!
//! §4.5.2 列的 Constant Pool 一项在本 crate 尚无实现文件：P2 只做 chunk 级原生
//! 解码，常量池与 record 解码是 WP-P3-003 的落点（POC-03 已验证可行，ADR-005），
//! 届时新增 `constant_pool.rs`。此处不建空壳。
//! JFR 解析器（JPA-07-004 §7）。
//!
//! # 本模块做什么
//!
//! §7.1 列出 JFR Parser 的十七项解析目标。P2 的口径按计划 §10 的裁定拆成两层：
//!
//! 1. **原生层（本文件纯 Rust 实现）**：Chunk Scanner + Chunk Header Parser，
//!    对应 §7.2 流程图的前两节点与 §7.3 的全部八条 MUST。这一层产出
//!    `JFR_RECORDING` / `JFR_CHUNK` 记录，并做截断、损坏、虚假 magic 的检查。
//! 2. **外部适配层（record 解码）**：`jfr print --json` 子进程适配器。
//!    产出的每条 record 其 [`SourceReference`] 的 producer 是
//!    [`Producer::ExternalTool`]（label `external-tool`），与原生解析在数据上
//!    可区分；工具缺失时**降级为 `PartialResult` 并逐类显式产出
//!    `JFR_UNSUPPORTED_EVENT_TYPE` 记录**，绝不静默丢弃（§13.3）。
//!
//! # 为什么 record 解码走外部工具
//!
//! JFR 的 event 编码依赖 chunk 内 Metadata 与 Constant Pool 的自描述结构，
//! 逐版本变化（§7.4「JFR 事件定义可能随 JDK 版本和用户自定义事件发生变化」）。
//! 在无网络环境下无法取得规范级的字段布局表，硬写一个「看起来能跑」的
//! TLV 解码器等于把未验证的假设伪装成实现，违反 §6.2 的诚实性要求。
//!
//! # chunk 头布局的来源与可信度（务必阅读）
//!
//! JDK 源码 `src.zip` **不含** `jdk.jfr.internal.ChunkFormat`（已核实），因此
//! 下列偏移表**不是**从公开规范抄来的，而是对仓库内真实样本
//! `tests/fixtures/jfr/GD-001-jdk21-darwin-arm64-baseline/raw/recording.jfr`
//! 做字节级实测，并用 `jfr summary` 的输出交叉校准得到的：
//!
//! | 偏移 | 宽度 | 实测值 | 判定依据 |
//! |---|---|---|---|
//! | 0 | 4 | `FLR\0` | magic，公开一致 |
//! | 4 | u16 | 2 | 与 `jfr summary` 的 `Version: 2.1` 主版本吻合 |
//! | 6 | u16 | 1 | 与 `Version: 2.1` 次版本吻合 |
//! | 8 | u64 | 651,633 | **恰等于文件长度**，且末 chunk 的 `offset+68+size` 自洽 → chunk 声明大小 |
//! | 16 | u64 | 651,538 | 小于 @8，差值 95 → chunk 有效内容大小 |
//! | 24 | u64 | 8,261 | 文件内所有出现处恒定；**语义未确证**，原样保留不命名 |
//! | 32 | u64 | 1,795,876,134,884,637,000 | 换算为 2026-11-28 14:28:54 UTC，与 `jfr summary` 的 `Start` 吻合 → epoch ns |
//! | 40 | u64 | 30,011,085,000 | 与 `jfr summary` 的 `Duration: 30 s` 吻合 → 时长 ns |
//! | 48 | u64 | 277,916,667 | **语义未确证**，原样保留 |
//! | 56 | u64 | 1,000,000,000 | 数值像 tick 频率但**未确证**，原样保留 |
//!
//! 表中「未确证」的三个 u64 存进 [`ChunkHeader::opaque_u64_at_24`] 等字段并带
//! 下标命名，不赋语义名——§6.2 禁止把猜测写成事实。
//!
//! # §7.3 最重要的一条实测结论
//!
//! 「不能假设整个 JFR 文件只有一个 Chunk」。真实 GD-001 里 `FLR\0` +
//! `00 02 00 01` 这个 magic 组合出现 **31 次**，而 `jfr summary` 报
//! **`Chunks: 1`**——因为 chunk 头之外的数据区里也会出现同样的字节序列。
//! 所以 [`scan_chunks`] **只能靠 @8 的声明大小链式推进**，扫 magic 会得到 30 个
//! 假阳性。[`ChunkScan::spurious_magic_count`] 就是把这件事变成可断言的证据。
//!
//! # §7.6 时间语义
//!
//! 七种时间（Chunk Start / Event Timestamp / Event Duration / Recording Start /
//! Recording End / Wall Clock / Monotonic）在本模块的落点：
//!
//! - Chunk Start / Duration → [`ChunkHeader::start_time_ns`] / [`ChunkHeader::duration_ns`]，
//!   原始 u64 与换算依据同时保留（[`ParsedTimestamp::raw`] + [`ParsedTimestamp::conversion_note`]）。
//! - Recording Start / End → 由**全部 chunk** 聚合（[`RecordingSummary::aggregate`]），
//!   不是取第一个 chunk 的起止，因为多 chunk 文件的时间范围跨 chunk。
//! - Event Timestamp / Duration → 外部工具的 `startTime` / `duration` 字段。
//! - Wall Clock / Monotonic → 事件带原始值时两者分别落在
//!   [`ParsedTimestamp::normalized`] 与 [`ParsedTimestamp::monotonic_nanos`]。
//!
//! # §7.7 的一处已知能力缺口（必须显式承认）
//!
//! §7.7 要求「JIT 内联帧与物理栈帧需要保留来源语义，不得混为同一种证据」。
//! `jfr print --json` 的 `stackTrace.frames` 是**扁平数组，不区分内联帧与物理帧**
//! （已对 GD-001 的 `jdk.ExecutionSample` 输出实测确认），因此经外部适配器取得的
//! 栈**无法满足该条**：本模块为每份此类栈打上
//! [`jfr_issue::INLINE_FRAME_ORIGIN_UNKNOWN`] 并在报告
//! [`ParseReport::confidence_limit`] 里说明，而不是假装区分了。
//! 原生 chunk 级解码（未实装）是补齐这条的唯一路径。

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![warn(missing_debug_implementations)]

// 解析层契约经 crate 根同名可达：搬迁期间 `crate::descriptor::…` 等旧路径不改写。

pub use jpa_parser_core::{
    descriptor, detector, error, input, ir, options, result, sink, timeconv, traits,
};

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

pub mod chunk;
pub mod event;
pub mod metadata;
// 自研 record 解码器是 crate 内部实现：对外只暴露 `chunk` 扫描与 `Parser` 实现。
// 这么定的理由不是「省文档」，而是 `native/` 里的类型（`DecodedFile`/`Event`）直接
// 反映 JFR 字节布局，把它们当成公开 API 就会把格式变更变成 breaking change。
pub(crate) mod native;
pub mod normalizer;
pub mod parser;
pub mod print_json;
pub mod stack_trace;
pub mod tool;

// 阶段文件里的 `use crate::*;` 依赖下面这组 re-export：兄弟模块的公开项一律经 crate 根可达。

pub use chunk::*;
pub use event::*;
pub use metadata::*;
pub use normalizer::*;
pub use parser::*;
pub use print_json::*;
pub(crate) use stack_trace::*;
pub use tool::*;

// 以下两个模块逐字搬自原文件，留在 crate 根以保持 `crate::record_type::X` 与

// `crate::*_issue::X` 这两条路径在搬迁后仍然成立。

/// JFR 专有错误码（§15.3 的通用码在 [`issue_codes`]，此处只补 JFR 特有的）。
pub mod jfr_issue {
    /// 声明大小越界或为 0：无法链式推进到下一个 chunk
    pub const CHUNK_SIZE_OUT_OF_RANGE: &str = "CHUNK_SIZE_OUT_OF_RANGE";
    /// 数据区里出现但不是 chunk 边界（§7.3 虚假 magic，详见模块文档）
    pub const SPURIOUS_CHUNK_MAGIC: &str = "SPURIOUS_CHUNK_MAGIC";
    /// 文件在某个 chunk 的声明结束前截断
    pub const CHUNK_TRUNCATED: &str = "CHUNK_TRUNCATED";
    /// magic 合法但 chunk 头版本字段异常
    pub const CHUNK_HEADER_INVALID: &str = "CHUNK_HEADER_INVALID";
    /// chunk 时间字段明显不合理（0 或超出行星年龄）
    pub const CHUNK_TIME_IMPLAUSIBLE: &str = "CHUNK_TIME_IMPLAUSIBLE";
    /// `jfr` 外部工具不可用，record 级解码降级
    pub const EXTERNAL_TOOL_MISSING: &str = "EXTERNAL_TOOL_MISSING";
    /// 外部工具执行失败或输出不可解析
    pub const EXTERNAL_TOOL_FAILED: &str = "EXTERNAL_TOOL_FAILED";
    /// 该事件类型未在 §7.8 输出清单内，按原文保留
    pub const EVENT_TYPE_UNMAPPED: &str = "EVENT_TYPE_UNMAPPED";
    /// 外部工具的栈输出不区分 JIT 内联帧（§7.7 缺口）
    pub const INLINE_FRAME_ORIGIN_UNKNOWN: &str = "INLINE_FRAME_ORIGIN_UNKNOWN";
    /// 事件时间戳缺失或无法换算
    pub const EVENT_TIME_UNRESOLVED: &str = "EVENT_TIME_UNRESOLVED";
    /// 数据区的 FLR 命中被确认为 JVM flush 写的 chunk 头快照（信息，非损坏）
    pub const CHUNK_HEADER_SNAPSHOT: &str = "CHUNK_HEADER_SNAPSHOT";
    /// 自研 record 解码在 chunk 级失败（头/metadata 均不可用），已降级
    pub const NATIVE_DECODE_FAILED: &str = "NATIVE_DECODE_FAILED";
    /// 严格视图与恢复视图得到的 chunk 数不一致，边界结论必须人工复核
    pub const CHUNK_VIEW_MISMATCH: &str = "CHUNK_VIEW_MISMATCH";
    /// 取消位命中，自研解码在 chunk 边界停止（已解出部分仍交付）
    pub const DECODE_CANCELLED: &str = "DECODE_CANCELLED";
    /// 自研主路径已交付该类记录，外部工具的同一产出被跳过（信息，非降级）
    pub const EXTERNAL_FALLBACK_SKIPPED: &str = "EXTERNAL_FALLBACK_SKIPPED";

    /// 全部 JFR 错误码（供守护测试核对拼写与覆盖率）。
    pub const ALL: [&str; 15] = [
        CHUNK_SIZE_OUT_OF_RANGE,
        SPURIOUS_CHUNK_MAGIC,
        CHUNK_TRUNCATED,
        CHUNK_HEADER_INVALID,
        CHUNK_TIME_IMPLAUSIBLE,
        EXTERNAL_TOOL_MISSING,
        EXTERNAL_TOOL_FAILED,
        EVENT_TYPE_UNMAPPED,
        INLINE_FRAME_ORIGIN_UNKNOWN,
        EVENT_TIME_UNRESOLVED,
        CHUNK_HEADER_SNAPSHOT,
        NATIVE_DECODE_FAILED,
        CHUNK_VIEW_MISMATCH,
        DECODE_CANCELLED,
        EXTERNAL_FALLBACK_SKIPPED,
    ];
}

/// JFR 记录类型（§7.8「保留原始 Event Type」由 `event_name` 字段承担，
/// 这里的常量是**统一模型侧**的记录分类，不是 JFR 原文类型）。
pub mod record_type {
    /// 整份 recording 的聚合记录（chunk 数、时间范围、格式版本）
    pub const RECORDING: &str = "JFR_RECORDING";
    /// 单个 chunk 的头信息与时间范围（§7.3）
    pub const CHUNK: &str = "JFR_CHUNK";
    /// 一条 JFR 事件（外部工具解码）
    pub const EVENT: &str = "JFR_EVENT";
    /// Metadata 里描述的一个事件类型（§7.4）
    pub const EVENT_TYPE: &str = "JFR_EVENT_TYPE";
    /// Metadata 实体（含 §7.4 的 annotation / 自定义字段）
    pub const METADATA_ENTITY: &str = "JFR_METADATA_ENTITY";
    /// 栈轨迹（§7.7）
    pub const STACK_TRACE: &str = "JFR_STACK_TRACE";
    /// 未能解码的事件类型（§13.3 不静默丢弃）
    pub const UNSUPPORTED_EVENT_TYPE: &str = "JFR_UNSUPPORTED_EVENT_TYPE";
    /// 与外部工具（`jfr summary`）的计数对照结论（producer = cross-check）
    pub const CROSS_CHECK: &str = "JFR_CROSS_CHECK";

    /// 全部记录类型。
    pub const ALL: [&str; 8] = [
        RECORDING,
        CHUNK,
        EVENT,
        EVENT_TYPE,
        METADATA_ENTITY,
        STACK_TRACE,
        UNSUPPORTED_EVENT_TYPE,
        CROSS_CHECK,
    ];
}

// 单元用例模块逐字保留 `#[cfg(test)] mod tests { … }` 外壳（内含 `use super::*`），

// 用 `include!` 拼回 crate 根，断言与夹具一行不改。

include!("tests.rs");
