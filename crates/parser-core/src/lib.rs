//! `jpa-parser-core` —— 解析器基础设施（JPA-07-004、JPA-09-003 §4.5.1；计划 §5）。
//!
//! ## 本 crate 从 `jpa-data-format` 拆出（P3 Stage B-1，纯搬迁）
//!
//! `JPA-09-003` §4.5.1 把 Parser Trait / Parser Registry / Parse Request / Parse
//! Result / Parse Error / Parse Progress / Streaming Parser / Parsing Quality 列为
//! `jpa-parser-core` 的职责。P2 把这八件事合并进了 `data-format`（D-4 遗留「拆分
//! 留待 P3」），本轮按 `JPA-09-005` §4.4 与计划 §5 关闭该遗留。
//!
//! ### 搬迁映射（旧路径 → 新路径，逐文件）
//!
//! | 旧 `jpa-data-format::` | 新 `jpa-parser-core::` | 规范落点 | 变化 |
//! | --- | --- | --- | --- |
//! | `traits` | `traits` | §4.1 Parser trait 四元接口、§5.1 九主状态 + 五异常状态、§15 `IssueRelay` | 仅换 crate |
//! | `descriptor` | `descriptor` | §6.2 版本识别四档声明、§6.3 版本矩阵 | 仅换 crate |
//! | `detector` | `detector` | §6.1 六级识别优先级（magic > 结构特征 > 格式头 > 版本字段 > 内容特征 > 扩展名） | 仅换 crate |
//! | `registry` | `registry` | §6 识别与分派编排、§7.4 结构不兼容必须拒绝解析 | **`with_builtin_parsers` / `builtin_ids` 移出**（见下） |
//! | `input` | `input` | §16 大文件与流式解析的输入边界 | 仅换 crate |
//! | `ir` | `ir` | §13 中间表示模型 + §14 统一数据模型映射；来源语义 JPA-02-012 §24 | 仅换 crate |
//! | `result` | `result` | §15 数据质量管理 + §19 解析元数据与审计 → kernel `PartialResult` | 仅换 crate |
//! | `sink` | `sink` | §21 存储与索引协作：解析器只交批次，不持有连接 | 仅换 crate |
//! | `options` | `options` | §4 解析选项（严格度、事件白名单、配额） | 仅换 crate |
//! | `error` | `error` | §17 防御性解析 + §18 错误处理；`ParseIssue` 与 `ParserError` 分开建模 | 仅换 crate |
//! | `timeconv` | `timeconv` | JPA-02-011 §6~§9 时间语义换算 | 仅换 crate |
//!
//! 未搬迁、仍留在 `jpa-data-format` 的是 `columnar`（JPA-07-005 §7/§8 的列式契约，
//! 依赖 `jpa-storage`，与计划 §5 的禁边 `parser-* → storage` 冲突）与三个具体解析器
//! （`jpa-parser-jfr` / `jpa-parser-gc-log` / `jpa-parser-thread-dump`）。
//!
//! ## 内置解析器清单为什么不在这里
//!
//! §4.5.1 把 `parser-registry` 并入本 crate（内置清单单点维护，P2 已登记同一理由），
//! 但 P2 的 `ParserRegistry::with_builtin_parsers()` 直接 `new` 了三个具体解析器——
//! 一旦拆 crate，这条边就是 `parser-core → parser-jfr`，而三个解析器又必须依赖
//! `parser-core` 的 trait，**构成 cargo 拒绝的循环**。因此清单上移到组合根
//! `jpa-data-format::builtin`（它同时依赖四个 parser crate，方向合法），本 crate 只
//! 保留通用的注册表。为不改动调用方写法，`builtin` 以 extension trait
//! [`jpa_data_format::BuiltinParsers`] 的形式把 `with_builtin_parsers()` /
//! `builtin_ids()` 挂回 `ParserRegistry`，「哪些格式能导入」仍是单点维护。
//!
//! ## 最小可见性（JPA-09-003 §6.3）
//!
//! 阶段函数与内部状态机类型不作为对外入口：本 crate 只导出 trait、契约类型、
//! 注册表、检测器与换算函数。

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![warn(missing_debug_implementations)]

pub mod descriptor;
pub mod detector;
pub mod error;
pub mod input;
pub mod ir;
pub mod options;
pub mod registry;
pub mod result;
pub mod sink;
pub mod timeconv;
pub mod traits;

pub use descriptor::{
    DataFormat, FormatVersion, InputType, ParserCapabilities, ParserDescriptor, SupportedVersion,
    VersionSupport,
};
pub use detector::{extension_matches, Candidate, Detection, FormatDetector};
pub use error::{issue_codes, IssueSeverity, ParseIssue, ParserError, ParserResult};
pub use input::{read_head, sha256_hex, truncate_text, ParserInput, ReadSeek};
pub use ir::{
    HeapRecordDetail, HeapRecordPayload, HprofClassDump, HprofConstantPoolEntry,
    HprofExtensionRecord, HprofFieldDescriptor, HprofFieldValue, HprofGcRoot, HprofInstanceDump,
    HprofLoadClass, HprofObjectArray, HprofPrimitiveArray, JvmEventPayload, LogPayload,
    MetricPayload, ParsedPayload, ParsedRecord, ParsedTimestamp, Producer, ProfileSamplePayload,
    RawPayloadReference, RecordQuality, SourceReference, ThreadKind, ThreadSnapshotPayload,
    TraceSpanPayload,
};
pub use options::ParseOptions;
pub use registry::{Inspection, ParserRegistry};
pub use result::{
    DetectEvidence, DetectionResult, OutcomeCounts, ParseMetadata, ParseReport, ValidationResult,
};
pub use sink::{BatchWriter, CountingSink, MemorySink, ParseSink, ParsedBatch, SinkError};
pub use timeconv::{
    local_offset_sec, parse_duration_with_unit, parse_iso8601, parse_iso8601_with,
    parse_iso_duration_ns, parse_relative_seconds_ns, to_parsed_timestamp, IsoInstant,
};
pub use traits::{IssueRelay, Parser};
