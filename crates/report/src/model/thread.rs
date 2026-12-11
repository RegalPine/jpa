//! `thread` 域的报告 DTO（C10 / **D-338** 自 `application/src/thread_service.rs` 迁出）。
//!
//! 这里只放**数据形状**：判定与取数仍住 application 的 service，本层不做
//! 计算，也不补数据——计划 §Stage 8 写明「纯渲染迁移」。
//! application 侧以 `pub use jpa_report::model::thread::{…}` 保留既有路径。

use jpa_kernel::ExitCode;

/// 来源与口径段。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct DumpSourceSummary {
    pub file: String,
    pub snapshot_count: usize,
    pub thread_blocks: usize,
    pub distinct_threads: usize,
    pub duplicate_names: usize,
    pub jdk_major: Option<u32>,
    pub pid: Option<u64>,
    pub lock_count: usize,
    pub lock_event_count: usize,
    pub ownable_sections: usize,
    pub ownable_entries: usize,
    /// ownable 段是否为采集缺口（缺段 ≠ 条目为 0）
    pub ownable_is_gap: bool,
    pub ownable_absent_reason: Option<&'static str>,
    pub jvm_declared_deadlock_sections: u64,
    pub jvm_declared_deadlock_total: Option<u64>,
    pub event_source_counts: Vec<(String, usize)>,
    /// 归一层产出的事件总数（与 `lock_event_count` 同值，但来自账本而不是实体列表）
    pub normalized_events: usize,
    /// 句式不认识的行数（§8.4：不得就近归到最近的一类）
    pub unsupported_line_count: usize,
    /// 找不到线程身份的锁行数
    pub unattributed_line_count: usize,
    /// 等待侧事件数
    pub wait_event_count: usize,
    /// 持有侧事件数
    pub hold_event_count: usize,
    /// `- waiting to lock` 但 JVM 未声明持有者的条数（§19.7 第 5 条）
    pub wait_without_declared_holder: usize,
    /// 同一锁地址指向多个持有者的冲突次数（宁可报冲突不静默择一）
    pub identity_conflicts: usize,
    /// 归一层报出的采集完备度
    pub normalization_completeness: &'static str,
    /// 归一层报出的死锁等级上限
    pub normalization_grade_ceiling: &'static str,
}

/// 生命周期段。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct LifecycleSummary {
    /// 只有单份快照时为 `true`：此时没有任何迁移可谈，本段只出状态分布
    pub single_snapshot: bool,
    pub before_threads: usize,
    pub after_threads: usize,
    pub window_ms: Option<u64>,
    pub state_changed: usize,
    pub unchanged: usize,
    pub appeared: usize,
    pub vanished: usize,
    pub ambiguous_name: usize,
    pub creation_unobserved: usize,
    pub partial_at_start: usize,
    /// 「消失 ⇒ 终止」的条数——恒 0，非 0 即缺陷（JPA-02-006 §21.2 第 3 条）
    pub absence_derived_terminations: usize,
    pub observation_and_inference_separated: bool,
    pub ambiguous_transitions_are_unpaired: bool,
    pub state_counts: Vec<(String, usize)>,
    pub transitions: Vec<TransitionSummary>,
}

/// 单条迁移（只出前 `top` 条，全量走 JSON 的 `transitions`）。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct TransitionSummary {
    pub thread: String,
    pub kind: &'static str,
    pub from_state: Option<&'static str>,
    pub to_state: Option<&'static str>,
    pub quality: String,
    pub method: String,
    pub confidence: f32,
    pub basis: String,
}

/// 虚拟线程段。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct VirtualThreadSummary {
    pub virtual_threads: usize,
    pub carrier_threads: usize,
    pub mounted_carriers: usize,
    pub snapshot_count: usize,
    /// 单份快照 ⇒ 任何挂载时长都给不出（R-62）
    pub durations_are_derivable: bool,
    pub bounds_total: String,
    pub pinning_still_pinned: usize,
    pub pinning_frame_hits: usize,
    /// 身份违规清单（`audit_identity` 原样带出）
    pub identity_violations: Vec<String>,
    pub tid_overlap_proves_identity: bool,
    pub carrier_cpu_is_attributable: bool,
    pub note: String,
}

/// 线程池段。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct PoolSummary {
    pub pools: Vec<PoolRow>,
    /// 只有线程维度证据时的置信度上限（`PoolReuseConstraint::CEILING`）
    pub evidence_ceiling: String,
    pub may_exceed_ceiling: bool,
    /// 六项池计数是否全缺（线程文本给不出它们，恒 `true` 是事实而不是缺陷）
    pub counters_all_absent: bool,
    pub absent_field_count: usize,
    pub saturation_verdict: String,
    pub saturation_shapes: Vec<String>,
    pub unbounded_backlog_is_not_rejection_risk: bool,
    pub counter_evidence: String,
}

/// 一个池的线程侧画像。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct PoolRow {
    pub key: String,
    pub type_label: String,
    pub thread_count: usize,
    pub states: Vec<(String, usize)>,
}

/// 死锁段。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct DeadlockSummary {
    pub cycle_count: usize,
    pub cycle_thread_count: usize,
    pub grade: &'static str,
    pub graph_completeness: &'static str,
    pub excluded_edge_count: u64,
    pub holder_conflict_count: u64,
    pub unresolvable_thread_count: u64,
    pub dangling_edge_count: u64,
    pub budget_valid: bool,
    pub truncated: bool,
    pub jvm_self_report_sections: u64,
    pub agrees_with_jvm_self_report: bool,
    pub negative_is_assertable: bool,
    pub single_snapshot_ceiling: &'static str,
    pub counter_evidence: String,
    pub cycles: Vec<CycleSummary>,
}

/// 一个环的逐跳。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct CycleSummary {
    pub grade: &'static str,
    pub deadlock_type: String,
    pub node_count: usize,
    pub hop_count: usize,
    pub edge_count: usize,
    pub counter_evidence: String,
    pub self_report: String,
}

/// `jpa thread` 的完整产物。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct ThreadAnalysisReport {
    pub source: DumpSourceSummary,
    pub lifecycle: LifecycleSummary,
    pub virtual_threads: VirtualThreadSummary,
    pub pools: PoolSummary,
    pub deadlock: DeadlockSummary,
    pub disclaimers: Vec<String>,
    /// 关联置信度上限（人读标签；三处入口同一个词）
    pub confidence_limit: String,
    pub partial: bool,
    pub notes: Vec<String>,
    pub exit_code: ExitCode,
}
