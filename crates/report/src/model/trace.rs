//! `trace` 域的报告 DTO（C10 / **D-338** 自 `application/src/trace_service.rs` 迁出）。
//!
//! 这里只放**数据形状**：判定与取数仍住 application 的 service，本层不做
//! 计算，也不补数据——计划 §Stage 8 写明「纯渲染迁移」。
//! application 侧以 `pub use jpa_report::model::trace::{…}` 保留既有路径。

use jpa_kernel::ExitCode;

/// 线型与归一层事实段。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct TraceSourceSummary {
    pub file: String,
    pub bytes: u64,
    /// 归出的 Span 记录数
    pub spans_emitted: usize,
    pub resource_spans: usize,
    pub scope_spans: usize,
    /// 宽松臂逐条拒收的 Span 数（部分成功而不是整份判废）
    pub rejected_spans: usize,
    pub unknown_fields: usize,
    pub unsupported_values: usize,
    /// 标识书写风格分档（键是 `IdStyle::as_str`）
    pub id_style_counts: Vec<(String, usize)>,
    pub zero_start_time_spans: usize,
    pub missing_required_spans: usize,
    pub end_before_start_spans: usize,
    pub spans_without_thread_name: usize,
    pub spans_without_thread_id: usize,
    pub root_spans: usize,
    pub unsupported_kind_spans: usize,
    pub orphan_parent_spans: usize,
    pub self_parent_spans: usize,
    pub span_events: usize,
    pub span_links: usize,
    pub status_error_spans: usize,
    pub spans_with_attributes: usize,
    pub domain_spans: usize,
    /// 因缺 `(traceId, spanId)` 而无法建身份的 Span 数（解析归出但进不了图）
    pub spans_without_identity: usize,
}

/// 调用树段。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct TraceTreeSummary {
    pub span_total: usize,
    pub root_count: usize,
    pub attached_edges: usize,
    pub dangling_parent_count: usize,
    /// 恒 0：非 0 即「为闭合断链补了假父」
    pub filled_parent_count: usize,
    /// 恒 0：非 0 即「为闭合断链造了虚拟根」
    pub synthesized_root_count: usize,
    pub too_deep_count: usize,
    pub unindexed_count: usize,
    /// 逐对悬空父 `(span 原始 id, parent 原始 id)`
    pub orphan_pairs: Vec<(String, String)>,
    pub completeness: String,
    pub orphans_are_itemised: bool,
    pub fabrication_is_absent: bool,
    pub completeness_is_honest: bool,
}

/// 异步上下文段。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct TraceAsyncSummary {
    pub async_span_count: usize,
    pub traceable_to_root: usize,
    pub broken_chain: usize,
    pub too_deep: usize,
    pub reuse_worker_count: usize,
    pub reuse_groups: Vec<String>,
    pub link_count: usize,
    /// 期望为空；非空即跨请求错误归属
    pub misattributed: Vec<String>,
    pub sample_groups: usize,
    pub same_worker_span_pairs: usize,
    pub carrier_unidentified: usize,
    pub queue_wait_computable: usize,
    pub attribution_ceiling: String,
    pub counter_evidence: String,
    pub c3_passes: bool,
    pub c4_passes: bool,
    pub queue_wait_is_absent: bool,
    pub counter_evidence_is_attached: bool,
    pub attribution_ignores_worker_identity: bool,
}

/// 逻辑调用关系段。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct TraceLogicalSummary {
    pub relation_count: usize,
    pub by_kind: Vec<(String, usize)>,
    /// 恒 0：非 0 即「把时间重叠读成了调用」
    pub overlap_derived_relations: usize,
    pub rejected_cross_trace: usize,
    pub unclassifiable: usize,
    pub overlap_pairs: usize,
    pub all_carry_the_triple: bool,
    pub cross_thread_relations_carry_counter_evidence: bool,
    pub overlap_never_became_a_call: bool,
    pub is_well_formed: bool,
}

/// 关键路径段。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct TracePathSummary {
    pub path_count: usize,
    /// 每条路径的摘要行（`trace / 节点数 / 串行 ns / 并行分支 / 异步边`）
    pub paths: Vec<String>,
    pub overlap_pairs: usize,
    pub cross_trace_overlap: usize,
    pub same_trace_overlap: usize,
    pub incomparable_skipped: usize,
    pub untimeable_skipped: usize,
    pub examined_pairs: usize,
    pub overlap_truncated: bool,
    /// 恒 0：重叠只能被披露，不能被建成边
    pub edges_from_overlap: usize,
    pub branching_traces: usize,
    pub async_hops: usize,
    pub pruned_span_count: usize,
    pub unrooted_span_count: usize,
    pub budget_is_valid: bool,
    pub is_truncated: bool,
    pub has_gaps: bool,
    pub degradation_is_declared: bool,
    pub rejection_is_visible: bool,
    pub overlap_never_became_an_edge: bool,
    pub summary_lines: Vec<String>,
}

/// 跨域关联段。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct TraceLinkSummary {
    /// 五维各自的 `(已观测, 推断, 未关联)`
    pub buckets: Vec<(String, usize, usize, usize)>,
    pub rows: usize,
    pub name_attr_missing: usize,
    pub name_empty: usize,
    pub identity_conflicts: usize,
    pub events_legal: usize,
    pub events_total: usize,
    pub spans_with_events: usize,
    pub lock_events_attributed: usize,
    pub blocked_wrong_thread: usize,
    pub lock_events_unattributed: usize,
    pub nested_candidates: usize,
    pub gc_events_with_window: usize,
    pub gc_cooccurrence_pairs: usize,
    pub samples_matched: usize,
    pub unstable_sample_references: usize,
    /// 恒 0：非 0 即「把没关联上读成不存在」
    pub asserted_absent: usize,
    /// 恒 0：非 0 即「主张了因果」
    pub causal_claims: usize,
    pub budget_is_valid: bool,
    pub unlinked_is_retained: bool,
    pub absence_is_not_nonexistence: bool,
    pub no_causal_claim: bool,
    pub every_dimension_is_reported: bool,
    pub inferred_rows_carry_counter_evidence: bool,
    pub single_evidence_is_capped: bool,
    /// 本次真的提供了哪几路证据（缺的那一路的 0 不是否定结论）
    pub arms_that_were_supplied: Vec<String>,
    pub summary_lines: Vec<String>,
}

/// `jpa trace` 的完整产物。
#[derive(Debug, Clone, serde::Serialize)]
#[allow(missing_docs)]
pub struct TraceAnalysisReport {
    pub source: TraceSourceSummary,
    pub tree: TraceTreeSummary,
    pub async_context: TraceAsyncSummary,
    pub logical_call: TraceLogicalSummary,
    pub critical_path: TracePathSummary,
    pub jvm_link: TraceLinkSummary,
    pub disclaimers: Vec<String>,
    pub confidence_limit: String,
    pub partial: bool,
    pub notes: Vec<String>,
    pub exit_code: ExitCode,
}
