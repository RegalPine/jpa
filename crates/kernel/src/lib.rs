//! JPA 基础类型系统（JPA-09-002 WP-P1-002 / WP-P1-003）。
//!
//! 职责边界来自 JPA-09-003 §4.1.1：基础标识符、时间类型、数值单位、通用错误、
//! 版本类型、基础序列化约定、通用分页与范围类型。
//!
//! 本 Crate 不包含 JVM 业务实体、数据库访问、UI 与采集器实现。
//! 依赖约束：仅 `serde` / `uuid` / `thiserror`，不依赖 tokio，不依赖任何内部 Crate，
//! 因此可被所有核心 Crate 使用（JPA-09-003 §5.2「Kernel 可以被所有核心 Crate 使用」）。
//!
//! 序列化约定（JPA-09-003 §8.2/§8.3）：数值与时间一律携带单位/尺度标签，
//! 枚举使用 `SCREAMING_SNAKE_CASE` 规范标签，禁止输出无标签裸整数。
//! 例：[`Duration`] → `{"value":1500000000,"unit":"NANOSECOND"}`，
//! [`Severity`] → `"CRITICAL"`。
//!
//! unsafe 边界（WP-P1-007 + R6）：`procres` 必须调用 `getrusage` / `statvfs` / `getrlimit`
//! 才能给出**真实** RSS 与磁盘水位（估算值会让资源保护形同虚设，R-15 的根因正是估算）；
//! `console` 必须调用 `GetConsoleOutputCP` / `SetConsoleOutputCP` 才能把 Windows 控制台
//! 输出码页切成 UTF-8（痛点 18，且不为两个函数拉一个 `windows-sys` 依赖）。
//! 因此 crate 级从 `forbid(unsafe_code)` 降为 `deny(unsafe_code)`，仅这两个模块局部
//! `allow`，且 `tests/unsafe_boundary.rs` 守护「除登记过的模块之外不得出现 unsafe」。
//! 依赖约束相应放宽为：`serde` / `uuid` / `thiserror` / `libc`（仅 unix）。

#![deny(unsafe_code)]
#![warn(missing_docs)]

mod confidence;
mod console;
mod datasize;
mod duration;
mod error;
mod id;
mod paging;
mod procres;
mod provenance;
mod quality;
mod severity;
mod source;
mod timestamp;
mod version;

pub use confidence::{Confidence, ConfidenceError, ConfidenceLevel};
pub use console::{
    console_output_codepage, force_requested, should_switch, switch_console_output_to_utf8,
    ConsoleSwitch, CP_UTF8, FORCE_ENV_VAR,
};
pub use datasize::{DataSize, DataSizeError, DataUnit};
pub use duration::{Duration, DurationError, DurationUnit};
pub use error::{
    is_forbidden_diagnostic_key, sanitize_diagnostic_value, CodeOwner, ErrorContext, ErrorKind,
    ExitCode, JpaError, JpaResult, PartialResult, ResultCompliance, FORBIDDEN_DIAGNOSTIC_KEYS,
};
pub use id::{
    AgentSessionId, ApprovalId, AuditCorrelationId, DataSourceId, DatasetId, DiagnosticSessionId,
    EventId, EvidenceId, FindingId, JvmInstanceId, SpanId, TaskId, TraceId, WorkspaceId,
};
pub use paging::{Page, PageRequest, PagingError, U64Range, DEFAULT_PAGE_SIZE, MAX_PAGE_SIZE};
pub use procres::{
    check_memory_evidence, check_memory_evidence_against, current_page_size_bytes,
    disk_available_bytes, file_handle_limit, normalize_maxrss, process_memory, usable_disk_bytes,
    AllocatorSnapshot, CountingGlobalAllocator, CrossCheck, DeviationDirection, DiskHeadroom,
    InconclusiveReason, MemoryEvidence, MemorySample, RssUnit, DEFAULT_RSS_BASELINE_BYTES, KIB,
    MAXRSS_RAW_UNIT, MAX_DEVIATION_FACTOR, MIB, MIN_COMPARABLE_BYTES,
};
pub use provenance::{DataLocation, LocationKind, Provenance, ProvenanceOrigin};
pub use quality::QualityState;
pub use severity::Severity;
pub use source::{SourceKind, SourceMetadata};
pub use timestamp::{
    ClockDomainId, ClockMapping, CompareOutcome, IndeterminateReason, RawUnit, TimeScale, Timestamp,
};
pub use version::{VersionComponent, VersionInfo};

/// 底层 UUID 类型（供 `define_id!` 宏在下游 Crate 展开时使用，避免调用方各自声明依赖）。
pub use uuid::Uuid;

/// 常用类型的预导入（prelude），供内部 Crate 一次性引入。
pub mod prelude {
    pub use crate::{
        Confidence, ConfidenceLevel, DataSize, DataSourceId, DatasetId, Duration, DurationUnit,
        ErrorContext, ErrorKind, EventId, EvidenceId, ExitCode, FindingId, JpaError, JpaResult,
        JvmInstanceId, Page, PageRequest, PartialResult, Provenance, QualityState, Severity,
        SourceKind, SourceMetadata, SpanId, TaskId, TimeScale, Timestamp, TraceId, VersionInfo,
        WorkspaceId,
    };
}
