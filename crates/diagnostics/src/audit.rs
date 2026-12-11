//! `audit` —— 探针操作审计（`JPA-05-002 §19.1` 的 `audit/`）。
//!
//! §19.1 在这一目录只放一个文件（`audit/probe_audit`），本层不自行加第二个：
//! 审计的**存储与链完整性**已经由 `jpa-audit` 承担（`SecuredAuditLog` + 哈希链 +
//! `IntegrityReport`），本 crate 只负责「探针这一侧要记什么、缺一行怎么办」。
//! 在本目录再建一个 `sink.rs` 或 `chain.rs` 就是造第二套审计真相——
//! `JPA-07-009 §7.4` 的同步同源教训说的正是这种事。
//!
//! 与 [`crate::policy::security`] 的分工写在其模块头：闸门落**决策那一条**，
//! 本层落**每一次探针操作那一条**，两者用 `AuditRef` 的两个字段互相回指。

pub mod probe_audit;

pub use probe_audit::{
    audit_action_of, authorization_label, authorize_capture, critical_gate, describe_sampling,
    exit_code_of, CaptureGrant, CaptureItem, CaptureRefusal, CaptureRequest, CaptureTier,
    CollectionOverhead, ProbeAudit, ProbeAuditError, ProbeAuditLedger, ProbeConfigRecord,
    QuarantinedAudit, AUDIT_FIELD_COUNT, DEFAULT_COLLECTION_SCOPE, IMPACT_FIELD_TAG,
    PROBE_AUDIT_FIELDS, PROHIBITED_CAPTURE_ITEMS,
};
