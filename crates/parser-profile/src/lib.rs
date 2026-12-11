//! CPU Profile 解析器（JPA-07-004 §8、JPA-02-003 §18）。
//!
//! §8.1 要求支持 async-profiler 的 collapsed 输出，§8.3 列出十二个解析项
//! （Session / Recording / Sample / Weight / SampleType / Interval / Thread /
//! Stack / Frame / Native / Java / Inline），§8.4 给出五类采样语义禁令，
//! §8.5 是六条通过条件。本 crate 覆盖 §8.3 的文本可表达项，并把
//! **文本无法表达的项如实记成缺失**而不是补一个值。
//!
//! 分层纪律与 [`crate::grammar`] / [`crate::frames`] / [`crate::normalizer`]
//! 的分工一一对应：**先语法、再形态证据、最后语义映射**。
//!
//! | 层次 | 实现位置 | 规范依据 |
//! |---|---|---|
//! | 行与权重切分 | [`crate::grammar`] | §8.3 第 4/5 项 + §6.2 未知字段保留 |
//! | 结构识别 | [`crate::detector`] | §6.1 六级证据 |
//! | 帧形态证据 | [`crate::frames`] | §8.3 第 9~12 项 + §18.4 第 6 条 |
//! | 语义映射 | [`crate::normalizer`] | §8.3 第 1~3/8 项 + §8.4 五类语义 |
//! | 统一接口 | [`crate::parser`] | §4.1 四元接口 + §4.3 能力属实 |
//!
//! 三条由 POC-05 实跑（`poc/reports/POC-05-实验报告.md`）校准出来的硬事实，
//! 任何「看起来更聪明」的写法都会踩坑：
//!
//! 1. **collapsed 不携带采样事件类型**。同一行 `main;a 10` 既可能是 10 ns CPU
//!    也可能是 10 次 wall-clock 命中。按文件名或帧名猜类型直接违反 §8.4，因此
//!    本 crate 只接受 [`DeclaredProfileType`] 显式声明，否则写 `UNDECLARED`。
//! 2. **裸词帧不是 Java 帧**。async-profiler 只对 native/inline 加前缀，
//!    `main`、`hotpath` 这类帧没有任何证据表明它是 Java 方法。判成 Java 会让
//!    WP-P4-010 的方法身份候选凭空变大（见 [`crate::frames::classify_frame`]）。
//! 3. **首段是不是线程名不可判定**。`-t` 会产出 `worker-1;task;compute 20`，
//!    而不开 `-t` 时 `main;a 10` 的首段是真正的栈帧。两者文本形状完全相同，
//!    所以线程归属只有「调用方声明」一档，未声明一律 `UNDECIDED`。
//!
//! 落库映射不在本 crate：`ParsedRecord → domain::profile::*` 的单一真相住在
//! `crates/data-access/src/entity_store/profile.rs`，与 JFR 的
//! `jdk.ExecutionSample` 收敛到同一个 `Sample` 构造函数（WP-P4-001「多来源、
//! 一契约」）。

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![warn(missing_debug_implementations)]

// 解析层契约经 crate 根同名可达，与其余三个 parser crate 保持同一套 re-export。
pub use jpa_parser_core::{descriptor, error, input, ir, options, result, sink, timeconv, traits};

pub use jpa_parser_core::{
    issue_codes, BatchWriter, Candidate, CountingSink, DataFormat, DetectEvidence, Detection,
    DetectionResult, FormatDetector, FormatVersion, InputType, Inspection, IssueRelay,
    IssueSeverity, JvmEventPayload, LogPayload, MemorySink, OutcomeCounts, ParseIssue,
    ParseMetadata, ParseOptions, ParseReport, ParseSink, ParsedBatch, ParsedPayload, ParsedRecord,
    ParsedTimestamp, Parser, ParserCapabilities, ParserDescriptor, ParserError, ParserInput,
    ParserRegistry, ParserResult, Producer, ProfileSamplePayload, RawPayloadReference, ReadSeek,
    RecordQuality, SinkError, SourceReference, SupportedVersion, ThreadKind, ThreadSnapshotPayload,
    TraceSpanPayload, ValidationResult, VersionSupport,
};

pub mod detector;
pub mod frames;
pub mod grammar;
pub mod normalizer;
pub mod parser;

pub use detector::{
    decide, extension_hint, probe, Probe, MAX_DEPTH, MIN_DECISIVE_LINES, MIN_HIT_PERMILLE,
};
pub use frames::{classify_frame, ChainOrder, ChainProfile, FrameBasis, FrameEvidence, FrameKind};
pub use grammar::{
    classify_line, collapse_line, split_lines, Collapse, LineKind, TextLine, WeightToken,
};
pub use normalizer::{
    intern_chain, summable_weight, DeclaredProfileType, DeclaredWeightUnit, Tally,
};
pub use parser::{debug_counts, ProfileParser};

/// 解析器标识（§19.1 审计要求可回溯到具体解析器）。
pub const PROFILE_PARSER_ID: &str = "profile";

/// 解析器版本（§4.2）。
pub const PROFILE_PARSER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// §8.3 十二个解析项在 IR 里的落点分类。
///
/// `PROFILE_STACK_TRACE` 与 `PROFILE_SAMPLE` 必须分列：collapsed 是「一条唯一栈
/// 一行、可重复出现」的格式，把链复制进每条样本会让十万样本抄十万遍同一深栈，
/// 与 §17.3 内存上界直接冲突。JFR 侧对栈走的也是同一条批量通道
/// （`entity_store/jfr.rs:340` 已登记该限制），两来源在此收敛为同一契约。
pub mod record_type {
    /// §8.3 第 1 项：一次采集会话（采集器、参数声明、线程模式声明）
    pub const PROFILE_SESSION: &str = "PROFILE_SESSION";
    /// §8.3 第 2 项：Recording（实际入账的结构事实：样本数/唯一栈数/权重合计/深度）
    pub const PROFILE_RECORDING: &str = "PROFILE_RECORDING";
    /// §8.3 第 9 项：栈链（逐帧原文 + 形态计数，独立批量通道）
    pub const PROFILE_STACK_TRACE: &str = "PROFILE_STACK_TRACE";
    /// §8.3 第 3/4/5/8 项：样本（权重 + 栈引用 + 线程归属证据）
    pub const PROFILE_SAMPLE: &str = "PROFILE_SAMPLE";
    /// 未能映射语义的原文行（§13.3 不得静默丢弃）
    pub const LOG_LINE: &str = "LOG_LINE";
    /// 全部类型标签。
    pub const ALL: [&str; 5] = [
        PROFILE_SESSION,
        PROFILE_RECORDING,
        PROFILE_STACK_TRACE,
        PROFILE_SAMPLE,
        LOG_LINE,
    ];
}

/// CPU Profile 专用问题码。
///
/// 与 §15.3 的通用码互不侵占；每一条都对应 §8.4 / §18.4 的一个「必须可见」要求，
/// 也就是说：**没有这些码的时候解析器是不能悄悄成功的**。
pub mod pp_issue {
    /// 采样事件类型未声明（§8.4：不得按字段名判定，未声明即不可相加）
    pub const PROFILE_TYPE_UNDECLARED: &str = "PROFILE_TYPE_UNDECLARED";
    /// 权重单位未声明（不同单位不得比原始 count，§13.4 第 3 条）
    pub const WEIGHT_UNIT_UNDECLARED: &str = "WEIGHT_UNIT_UNDECLARED";
    /// 权重非法：负数 / 小数 / `inf` / `NaN`，本样本不入合计（§8.4）
    pub const WEIGHT_NOT_SUMMABLE: &str = "WEIGHT_NOT_SUMMABLE";
    /// 线程归属未判定（未声明 `-t`，§18.4 第 6 条：推断不得伪装直接采集）
    pub const THREAD_ATTRIBUTION_UNDECIDED: &str = "THREAD_ATTRIBUTION_UNDECIDED";
    /// 帧形态不可判定（裸词帧，不得判为 Java，§8.3 第 10~12 项）
    pub const FRAME_KIND_UNDETERMINED: &str = "FRAME_KIND_UNDETERMINED";
    /// 零权重样本（火焰图宽度为 0，展示层必须显式处理）
    pub const ZERO_WEIGHT_SAMPLE: &str = "ZERO_WEIGHT_SAMPLE";
    /// 全部问题码。
    pub const ALL: [&str; 6] = [
        PROFILE_TYPE_UNDECLARED,
        WEIGHT_UNIT_UNDECLARED,
        WEIGHT_NOT_SUMMABLE,
        THREAD_ATTRIBUTION_UNDECIDED,
        FRAME_KIND_UNDETERMINED,
        ZERO_WEIGHT_SAMPLE,
    ];
}

// 单元用例模块用 `include!` 拼回 crate 根，与其余 parser crate 同约定。
include!("tests.rs");
