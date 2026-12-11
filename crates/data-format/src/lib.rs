//! `jpa-data-format` —— 列式后端契约 + 解析器兼容门面（JPA-07-005 §7/§8、JPA-07-004；WP-P2-009）。
//!
//! ## 本 crate 现在承担的两件事
//!
//! 1. **列式后端契约**（[`columnar`]）：`JPA-07-005` §7.1 把 Arrow 定位为「内存列式
//!    表示」，§7.3/§7.4/§7.5 定义了批次、Schema 管理与 Schema 演进。本机 cargo 缓存
//!    内无 arrow/parquet（已双向核实，`JPA-ADR-004` 记 `NOT_COMPARABLE`），因此 P2
//!    实装的是自研分块列式文件（在 `jpa-storage::columnar`），而 **§7 的 Arrow 定位
//!    以 trait 保留**：[`ColumnarBackend`] 是替换点，[`ArrowBackend`] 是可注册的未实现
//!    后端占位。切换后端不得改动 `storage` 的 Manifest 与批次语义（R-22/R-25）。
//! 2. **解析器门面**（[`builtin`] + 下面两组 re-export）：把 `parser-core` 与五个具体
//!    解析器 crate 装配成一个稳定的导入入口，并持有**内置解析器清单**这一唯一事实。
//!
//! ## P3 Stage B-1 的 crate 拆分（计划 §5，关闭 D-4 遗留「拆分留待 P3」）
//!
//! P2 把解析层整体放在本 crate（16 635 行）。本轮按 `JPA-09-003` §4.5 拆出四个 crate，
//! 搬迁映射与逐符号归属记在 `scripts/dev/apply-parser-split.py`：
//!
//! | 旧路径 | 新 crate | 理由 |
//! | --- | --- | --- |
//! | `traits`/`descriptor`/`input`/`options`/`result`/`sink`/`error`/`timeconv`/`ir`/`registry`/`detector` | `jpa-parser-core` | §4.5.1 的解析器基础设施 |
//! | `jfr` | `jpa-parser-jfr`（展开为 `chunk`/`metadata`/`event`/`stack_trace`/`print_json`/`tool`/`normalizer`/`parser`） | §4.5.2 |
//! | `gc_log` | `jpa-parser-gc-log`（`detector`/`tokenizer`/`grammar`/`normalizer`/`parser`） | §4.5.4 |
//! | `thread_dump` | `jpa-parser-thread-dump`（`detector`/`grammar`/`thread`/`normalizer`/`parser`） | §4.5.5 |
//! | `columnar` | **留在本 crate** | 它依赖 `jpa-storage`，而计划 §5 明令禁边 `parser-* → storage` |
//!
//! 两条**结构性**改动（不是随手挪）：
//!
//! - `registry.rs` 的 `with_builtin_parsers` / `builtin_ids` 从 `parser-core` 上移到
//!   [`builtin`]。留在 `parser-core` 会形成 `parser-core → parser-jfr → parser-core`
//!   的循环，cargo 直接拒绝；内置清单仍是单点，只是这个点必须是组合根。
//! - 单元用例模块随各自 crate 走（`include!("tests.rs")` 逐字保留），因此用例的
//!   完全限定名前缀由 `jfr::tests::X` 变为 `tests::X`；**叶子名与断言一条未改**，
//!   跨轮可复现性按计划 §11 用集合 diff 证明。
//!
//! ## 兼容层与移除计划
//!
//! 下面的 re-export 让旧路径 `jpa_data_format::{...}` 与 `jpa_data_format::jfr::{...}`
//! 继续可用，唯一调用方 `crates/data-access` 只需为 extension trait 补一行作用域导入。
//! **登记 0.6.0 移除**（计划 §5）：届时调用方一律直接依赖 `jpa-parser-*`。
//!
//! §20.1 的 `parser-testkit` 仍属后续轮，此处不建空壳模块。
//! `parser-profile`（P4 Stage 1）与 `parser-hprof`（P5 Stage 1）已落地并入下面的
//! 兼容层（各自计划 §Stage 1）。**HPROF 进门面时的能力状态是「已识别、未支持」**：
//! 它的 `detect` 按文件头魔数给出决定性证据，但那时 `VersionSupport::Unsupported` +
//! `CAPABILITY_NOT_DELIVERED`，`parse` 直接拒绝并点名 WP-P5-001~003。那一行已随
//! **P5 Stage 3** 的实现解除（现档位 `Full` / `Experimental`）；保留这句话是为了
//! 记下「注册与能力解耦」这条装配纪律的出处，P6 的 OTLP 沿用同一做法。
//!
//! `parser-otel`（P6 Stage 1 建档、Stage 3 落地，即 `JPA-07-004 §20.1` 表里的
//! `parser-otlp`）也已入兼容层，但它与 HPROF **进门面的形态不同**：HPROF 有
//! `JAVA PROFILE` 魔数，识别结论一眼成立；OTLP **无魔数**（`JPA-03-009 §18.2` 第 1 条），
//! 可用的判据只有内容证据（JSON 键形状 / protobuf 帧自洽 + 必需字段回读双门槛）。
//! 因此它的 `detect` 返回的是 `DetectEvidence::Structure` 而**不是**魔数级证据，
//! 且 `DataFormat::Otlp` 与 `JmxSnapshot` 共享 `json` 扩展名（`descriptor.rs:67`）——
//! 扩展名在这里连辅助线索都算不上（`JPA-07-004 §6.1` 末句），误标面是真实的，
//! `JPA-03-009 §16.4` 以「不应把 Trace 文件错误标记为 HPROF 或 Thread Dump」
//! 约束这条路径（歧义时判不识别是本仓库选的处置，P6 入口文档 **R-58**，判据住在
//! `parser-otel::detector`，与 `parser-thread-dump::detector` **不得共享代码**，
//! 否则 §16.4 的反喂负例变成同义反复）。

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![warn(missing_debug_implementations)]

pub mod builtin;
pub mod columnar;

// —— 兼容层：旧模块路径（0.6.0 移除）——
pub use jpa_parser_core::{
    descriptor, detector, error, input, ir, options, registry, result, sink, timeconv, traits,
};
pub use jpa_parser_gc_log as gc_log;
pub use jpa_parser_hprof as hprof;
pub use jpa_parser_jfr as jfr;
pub use jpa_parser_otel as otel;
pub use jpa_parser_profile as profile;
pub use jpa_parser_thread_dump as thread_dump;

pub use builtin::BuiltinParsers;
pub use columnar::{
    ArrowBackend, BackendAvailability, BackendFailure, BackendKind, BackendResult, BatchCommit,
    ChunkedBackend, ColumnPayload, ColumnType, ColumnarBackend, DataBatch, Evolution, FieldChange,
    PushdownEvidence, ScanOutcome, ScanPlan, SchemaField, TableSchema, TypeChange,
};
// 解析层契约直接由 `jpa-parser-core` 透出，本 crate 不再重复定义。
pub use jpa_parser_core::{
    extension_matches, issue_codes, local_offset_sec, parse_duration_with_unit, parse_iso8601,
    parse_iso8601_with, parse_iso_duration_ns, parse_relative_seconds_ns, read_head,
    to_parsed_timestamp, BatchWriter, Candidate, CountingSink, DataFormat, DetectEvidence,
    Detection, DetectionResult, FormatDetector, FormatVersion, InputType, Inspection, IsoInstant,
    IssueRelay, IssueSeverity, JvmEventPayload, MemorySink, MetricPayload, OutcomeCounts,
    ParseIssue, ParseMetadata, ParseOptions, ParseReport, ParseSink, ParsedBatch, ParsedPayload,
    ParsedRecord, ParsedTimestamp, Parser, ParserCapabilities, ParserDescriptor, ParserError,
    ParserInput, ParserRegistry, ParserResult, Producer, ProfileSamplePayload, RawPayloadReference,
    ReadSeek, RecordQuality, SinkError, SourceReference, SupportedVersion, ThreadKind,
    ValidationResult, VersionSupport,
};
pub use jpa_parser_gc_log::{
    gc_issue, record_type as gc_record_type, Collector, GcLogGeneration, GcLogParser,
    Line as GcLine, SizeUnit, SizeValue, TagKind, UnifiedLine, UsageTriple, GC_LOG_PARSER_ID,
    GC_LOG_PARSER_VERSION,
};
/// HPROF 堆转储（P5 WP-P5-001~003）。脚手架阶段只透出识别与契约层符号：
/// [`HprofHeaderVersion`] 是文件头版本的唯一判据入口，`hprof::hprof_issue` 是唯一
/// 问题码模块。记录遍历与负载类型属 Stage 3，现在不会出现在本 crate 里。
pub use jpa_parser_hprof::{
    hprof_issue, HprofHeaderVersion, HprofParser, HPROF_FORMAT, HPROF_PARSER_ID,
    HPROF_PARSER_VERSION,
};
pub use jpa_parser_jfr::record_type as jfr_record_type;
pub use jpa_parser_jfr::{
    classify_event, jfr_issue, parse_metadata, parse_print_json, parse_summary, scan_chunks,
    scan_chunks_recovering, scan_magic, Chunk, ChunkHeader, ChunkIssue, ChunkIssueKind, ChunkScan,
    EventClass, EventTypeDefinition, ExternalEvent, JfrParser, JfrTool, MagicScan, NativeOutcome,
    RecordingSummary, SummaryInfo, CHUNK_HEADER_BYTES, DEFAULT_EVENTS, JFR_MAGIC, JFR_PARSER_ID,
    JFR_PARSER_VERSION,
};
/// **chunk 头布局的唯一权威**（WP-P3-003 / B-4a）：偏移量与标志位以常量组导出，
/// 目的是让门禁脚本、验收报告与解析器对同一份字节布局作断言。它们在
/// `jpa-parser-jfr` 里已随 `pub use chunk::*` 透出，但「只能有一份真相」这条
/// 约束需要门面把它们说成公开契约：否则 P4 的采集侧会从 `jfr.rs` 里再抄
/// 一份偏移量。与之对比，`find_next_magic` / `snapshot_form` 这些是解析层
/// 内部实现，仅经 `jfr::` 别名可达，不进门面稳定面。
pub use jpa_parser_jfr::{
    FILE_MAGIC, FLAG_BYTE_POSITION, MASK_FINAL_CHUNK, OFF_CHUNK_SIZE, OFF_CONSTANT_POOL_POS,
    OFF_DURATION_NANOS, OFF_FILE_STATE, OFF_MAJOR, OFF_METADATA_POS, OFF_MINOR, OFF_START_NANOS,
    OFF_START_TICKS, OFF_TICKS_PER_SECOND, SUPPORTED_MAJOR, UPDATING_CHUNK_HEADER,
};
pub use jpa_parser_otel::normalizer::{field as otlp_field, record_type as otlp_record_type};
/// OTLP 离线接入（P6 WP-P6-009，Stage 3 起为真实现）。
/// [`OtelParser`] 是第六个内置解析器，[`otlp_issue`] 是唯一问题码模块，
/// [`otlp_format_version`] 是协议档的唯一构造处（descriptor 与 detect 共用，
/// 避免两处漂移）；[`otlp_record_type`] / [`otlp_field`] 是统一事件模型里
/// `TRACE_SPAN` 记录及其 `jpa.otlp.*` 结构事实键名的唯一权威——报告侧与
/// `data-access` 必须从这里取，不得自行拼键名字符串（D-98 的假绿形态之一）。
/// wire / messages / json / detector / normalizer 五个模块经 [`otel`] 别名可达。
pub use jpa_parser_otel::{
    otlp_format_version, otlp_issue, OtelParser, OTLP_FORMAT, OTLP_PARSER_ID, OTLP_PARSER_VERSION,
    OTLP_PROTOCOL_VERSION,
};
/// CPU Profile（P4 WP-P4-001）的记录类型；与 `thread_record_type` 同样取带
/// 限定名的别名，避免四个解析器的 `record_type` 在同一作用域下相互遮蔽。
pub use jpa_parser_profile::record_type as profile_record_type;
pub use jpa_parser_profile::{
    classify_frame, pp_issue, ChainOrder, ChainProfile, DeclaredProfileType, DeclaredWeightUnit,
    FrameBasis, FrameEvidence, FrameKind, ProfileParser, PROFILE_PARSER_ID, PROFILE_PARSER_VERSION,
};
/// 线程快照的记录类型；与 `gc_record_type` 同样改用带限定名的别名，避免
/// 两个解析器的 `record_type` 在同一作域下相互遮蔽。
pub use jpa_parser_thread_dump::record_type as thread_record_type;
pub use jpa_parser_thread_dump::{
    split_lines, split_snapshots, td_issue, DeadlockSection, DumpSnapshot, MonitorKind,
    MonitorLine, TextLine, ThreadBlock, ThreadDumpParser, ThreadHeader, ThreadState,
    THREAD_DUMP_PARSER_ID, THREAD_DUMP_PARSER_VERSION,
};
