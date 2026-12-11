//! `jpa-parser-thread-dump` —— Thread Dump 解析器（JPA-09-003 §4.5.5；计划 §5 拆出）。
//!
//! 拆分是**纯搬迁**：P2 的 `jpa_data_format::thread_dump` 单文件按 §10 的小节
//! 边界展开为目录树（`detector` = §10.2 识别、`grammar` = §10.3/§10.4 文法、
//! `thread` = §10.5 身份与状态、`normalizer` = §10.6 语义映射），块内容逐字不变，
//! 映射表见 `scripts/dev/apply-parser-split.py`。
//! Thread Dump 解析器（JPA-07-004 §10）。
//!
//! §10.1 要求支持 HotSpot Thread Dump / `jstack` / `kill -3` 与 JDK 8/11/17/21/25，
//! §10.3 要求线程状态严格区分七档，§10.4 要求把多份快照组织成四层结构，
//! §10.6 要求七类输出且「不得仅凭单份快照自动断言系统存在长期死锁」。
//!
//! 与 [`crate::gc_log`] 同样的分层纪律：**先明确语法、后语义映射**，不用一组过宽
//! 正则把整行吞掉。语法层与本文件函数的对应关系：
//!
//! | 层次 | 实现位置 | 规范依据 |
//! |---|---|---|
//! | 快照切分 | [`split_snapshots`] | §10.4 Session / Snapshot 两层 |
//! | 线程块切分 | [`ThreadBlock::extract`] | §10.2 十四个解析项的载体 |
//! | 头部语法 | [`ThreadHeader::parse`] | §10.2 前六项 + §6.2 未知字段保留 |
//! | 状态语义 | [`ThreadState`] | §10.3 七档 + RUNNABLE ≠ CPU_RUNNING 禁令 |
//! | 锁与监视器 | [`MonitorLine::parse`] | §10.2 Monitor Lock / Ownable Synchronizer / Waiting On / Locked Monitor |
//! | 死锁段 | [`DeadlockSection::extract`] | §10.2 Deadlock Section + §10.6 断言边界 |
//! | 语义映射 | `Session::*_records` | §10.6 七类输出 |
//!
//! 三条由真实样本（`tests/fixtures/threaddump/GD-003-*`，JDK 21.0.2 / Darwin arm64）
//! 校准出来的硬事实，任何"看起来更聪明"的写法都会踩坑：
//!
//! 1. **`nid=` 在 macOS/JDK 21 上是十进制**，不是 `0x` 开头的十六进制；因此
//!    [`ThreadHeader::native_thread_id`] 存原文字符串而不是 `u64`，避免把十进制
//!    当十六进制解错。
//! 2. **原生线程行尾的 `runnable` 是 OS 线程描述，不是 Java 状态**（如
//!    `"VM Thread" ... nid=17667 runnable`）。Java 状态**只能**来自
//!    `java.lang.Thread.State:` 行，否则 JVM 内部线程会被伪装成 Java 线程状态。
//! 3. **线程名含 `Virtual` 不等于虚拟线程**：真样本里的
//!    `"VirtualThread-unparker" #53 daemon ... tid=0x..` 是 JDK 自己创建的**平台**
//!    线程。虚拟线程判定只认 `virtual#N` 命名与显式挂载证据（§10.5）。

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
pub mod thread;

// 阶段文件里的 `use crate::*;` 依赖下面这组 re-export：兄弟模块的公开项一律经 crate 根可达。

pub(crate) use detector::*;
pub use grammar::*;
pub(crate) use normalizer::*;
pub use parser::*;
pub use thread::*;

// 以下两个模块逐字搬自原文件，留在 crate 根以保持 `crate::record_type::X` 与

// `crate::*_issue::X` 这两条路径在搬迁后仍然成立。

/// 解析器标识（§19.1 审计要求可回溯到具体解析器）。
pub const THREAD_DUMP_PARSER_ID: &str = "thread-dump";

/// 解析器版本（§4.2）。
pub const THREAD_DUMP_PARSER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// §10.4 四层结构 + §10.6 七类输出，再加 VM 级元数据与不丢数据的兜底行。
///
/// `THREAD_ENTITY` 与 `THREAD_SNAPSHOT` 必须分列：前者是跨快照的稳定身份
/// （§10.4「线程身份必须考虑 JVM Instance、线程 ID、Native Thread ID、名称及
/// 快照上下文」），后者只是某一次快照里的观测。合并成一类就等于把
/// 「同一个线程的三次观测」读成「三个线程」。
pub mod record_type {
    /// §10.4 第 1 层：一次采集会话（可能含多份快照）
    pub const THREAD_SESSION: &str = "THREAD_SESSION";
    /// §10.4 第 2 层：单份 thread dump 快照
    pub const THREAD_DUMP_SNAPSHOT: &str = "THREAD_DUMP_SNAPSHOT";
    /// §10.4 第 3 层：某线程在某快照中的观测
    pub const THREAD_SNAPSHOT: &str = "THREAD_SNAPSHOT";
    /// §10.6 Thread Entity：跨快照的线程身份
    pub const THREAD_ENTITY: &str = "THREAD_ENTITY";
    /// §10.6 Thread Stack
    pub const THREAD_STACK: &str = "THREAD_STACK";
    /// §10.6 Thread State
    pub const THREAD_STATE: &str = "THREAD_STATE";
    /// §10.4 第 4 层：跨快照的状态转移候选（**候选**，不是结论）
    pub const THREAD_STATE_TRANSITION: &str = "THREAD_STATE_TRANSITION";
    /// §10.6 Lock Ownership
    pub const LOCK_OWNERSHIP: &str = "LOCK_OWNERSHIP";
    /// §10.6 Lock Wait
    pub const LOCK_WAIT: &str = "LOCK_WAIT";
    /// §10.6 Deadlock Evidence（仅 JVM 明确报告时产出）
    pub const DEADLOCK_EVIDENCE: &str = "DEADLOCK_EVIDENCE";
    /// VM 级元数据（PID、JVM 版本行、`Threads class SMR info`、JNI 引用计数）
    pub const VM_METADATA: &str = "VM_METADATA";
    /// 未能映射语义的原文行（§13.3 不得静默丢弃）
    pub const LOG_LINE: &str = "LOG_LINE";
    /// 全部类型标签。
    pub const ALL: [&str; 12] = [
        THREAD_SESSION,
        THREAD_DUMP_SNAPSHOT,
        THREAD_SNAPSHOT,
        THREAD_ENTITY,
        THREAD_STACK,
        THREAD_STATE,
        THREAD_STATE_TRANSITION,
        LOCK_OWNERSHIP,
        LOCK_WAIT,
        DEADLOCK_EVIDENCE,
        VM_METADATA,
        LOG_LINE,
    ];
}

/// Thread Dump 专用问题码。
///
/// 与 §15.3 的十四项通用码互不侵占（`td_issue_never_collides_with_spec_codes`）。
pub mod td_issue {
    /// 该线程块没有 `java.lang.Thread.State:` 行（JVM 内部线程属正常情形）
    pub const NO_JAVA_STATE: &str = "NO_JAVA_STATE";
    /// 仅有线程名可用作身份（§10.4 线程名不得单独作身份，降级 PARTIAL）
    pub const NAME_ONLY_IDENTITY: &str = "NAME_ONLY_IDENTITY";
    /// 栈被截断或明确给出 `No stack trace`
    pub const STACK_TRUNCATED: &str = "STACK_TRUNCATED";
    /// 快照缺少可判定的 dump 时刻（**不得用文件时间冒充**）
    pub const MISSING_DUMP_TIME: &str = "MISSING_DUMP_TIME";
    /// 死锁段落声明与实际条目数不一致（JVM 自述不完整）
    pub const UNPAIRED_DEADLOCK_SECTION: &str = "UNPAIRED_DEADLOCK_SECTION";
    /// 等待的锁无法确定持有者（单份快照信息不足，不得推断）
    pub const LOCK_OWNER_UNKNOWN: &str = "LOCK_OWNER_UNKNOWN";
    /// 载体线程状态无法映射到具体挂载的虚拟线程（§10.5 禁止外推）
    pub const VIRTUAL_MOUNT_UNKNOWN: &str = "VIRTUAL_MOUNT_UNKNOWN";
    /// 死锁证据只代表单次快照，不足以支撑「长期死锁」结论（§10.6 末句）
    pub const DEADLOCK_SCOPE_LIMITED: &str = "DEADLOCK_SCOPE_LIMITED";
    /// 全部问题码。
    pub const ALL: [&str; 8] = [
        NO_JAVA_STATE,
        NAME_ONLY_IDENTITY,
        STACK_TRUNCATED,
        MISSING_DUMP_TIME,
        UNPAIRED_DEADLOCK_SECTION,
        LOCK_OWNER_UNKNOWN,
        VIRTUAL_MOUNT_UNKNOWN,
        DEADLOCK_SCOPE_LIMITED,
    ];
}

// 单元用例模块逐字保留 `#[cfg(test)] mod tests { … }` 外壳（内含 `use super::*`），

// 用 `include!` 拼回 crate 根，断言与夹具一行不改。

include!("tests.rs");
