//! 调用链分析用例（P6 计划 §Stage 6.2，WP-P6-007~012 出口）。
//!
//! # 读取通道为什么是解析层门面
//!
//! 与 [`crate::thread_service`] 同理由：架构守护禁止 application 直连 `parser-*`，
//! OTLP 一律经 `jpa_data_format::otel`（即 `parser-otel` 的重导出别名）进入。本层用
//! [`jpa_data_format::otel::OtelParser::census`] 而不是 `parse`，因为产品视图要的是
//! **归一层事实**（孤儿父对、带属性 Span 数、标识书写风格分档……），`ParseReport` 只有
//! 条数与 issue 计数。Stage 5 在 `analysis-trace/tests/common` 里那份手写 JSON 读取器
//! 是 golden 对账的独立通道（R-23），与本层不构成两份真相。
//!
//! # 三条免责段与两条硬护栏
//!
//! 免责段与 thread / lock 完全同源（[`crate::thread_service::disclaimers`]），三处入口
//! 一字不差；本层另加两条**必须在产品字段里可见**的护栏：
//!
//! 1. **时间重叠不是调用关系**（JPA-04-009 §11）：[`critical_path::CriticalPathReport::edges_from_overlap`]
//!    与 [`logical_call::LogicalCallReport::overlap_derived_relations`] 恒 0，本层把它们
//!    原样带出并在 `notes` 里说明，不在这里改判也不在这里兜底。
//! 2. **不伪造父链**（JPA-02-008 §8.4）：[`tree::TraceTree::filled_parent_count`] 与
//!    [`tree::TraceTree::synthesized_root_count`] 恒 0，悬空父逐对列在 `orphan_pairs`。
//!
//! # 离线批次的诚实空臂
//!
//! `jvm_link` 需要 Profile 采样与 GC 事件两路输入。本层的入口是 **OTLP 文件**，没有
//! JFR 文本读取器，因此这两路一律传空切片——报告里的 `samples_matched` /
//! `gc_cooccurrence_pairs` 是「未提供该路证据」而不是「关联不上」。这一点写进
//! [`TraceLinkSummary::arms_that_were_supplied`]，否则一个 0 会被读成一条否定结论。

use std::path::PathBuf;

use jpa_analysis_trace::{async_context, critical_path, jvm_link, logical_call, tree};
use jpa_data_format::otel::{ir::ParsedPayload, OtelParser};
use jpa_domain::kernel::{SpanId, TraceId};
use jpa_domain::trace::{ParentRelation, ParentState, Span, SpanIdentity, SpanKind};
use jpa_kernel::{ClockDomainId, ExitCode, JpaError, RawUnit, TimeScale, Timestamp};

use crate::service::ApplicationService;
use crate::thread_service::{disclaimers, DumpBundle, ThreadAnalyzeOptions};
// C10 / D-338：报告 DTO 已迁出为 `jpa-report`（本层只做取数与组装），
// 这里保留既有路径以免入口与测试的 import 被动漂移。
pub use jpa_report::model::trace::{
    TraceAnalysisReport, TraceAsyncSummary, TraceLinkSummary, TraceLogicalSummary,
    TracePathSummary, TraceSourceSummary, TraceTreeSummary,
};

/// OTLP 文件的字节上限（与 `parser-otel::wire` 的上限护栏同族，但这一层挡的是
/// 「整份读进内存」这一步：调用链是请求级自包含文档，必须整体解析）。
const MAX_OTLP_BYTES: u64 = 512 * 1024 * 1024;

/// 调用链分析的入口旋钮。
#[derive(Debug, Clone, Default)]
pub struct TraceAnalyzeOptions {
    /// OTLP 文件路径（JSON 或 protobuf，由解析器选臂）
    pub file: PathBuf,
    /// 同批 Thread Dump；给出后 `link` 维度才有线程实体可对账
    pub thread_dump: Option<PathBuf>,
    /// 关键路径的重叠对照组（Span 名）
    pub focus: Option<String>,
    /// 父链上溯跳数上限；`None` 用 `tree::MAX_HOPS`
    pub max_hops: Option<usize>,
}

/// 调用链用例入口。
#[derive(Debug, Default)]
pub struct TraceService {
    _priv: (),
}

impl TraceService {
    /// 从 [`ApplicationService`] 构造。
    pub fn from_service(_service: &ApplicationService) -> Result<Self, JpaError> {
        Ok(Self { _priv: () })
    }

    /// 三条免责段（与 thread / lock 同源同序）。
    #[must_use]
    pub fn disclaimers() -> Vec<String> {
        disclaimers().into_iter().map(str::to_string).collect()
    }

    /// OTLP → domain Span → 五件分析串起来一次出全量视图。
    pub fn analyze(&self, options: &TraceAnalyzeOptions) -> Result<TraceAnalysisReport, JpaError> {
        let operation = "trace.analyze";
        let bytes = std::fs::read(&options.file).map_err(|error| {
            JpaError::invalid_input(format!("无法读取 {}: {error}", options.file.display()))
                .with_operation(operation.to_string())
        })?;
        let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        if len > MAX_OTLP_BYTES {
            return Err(JpaError::invalid_input(format!(
                "OTLP 输入 {len} 字节超过单文件上限 {MAX_OTLP_BYTES}：本层不做分片解码"
            ))
            .with_operation(operation.to_string()));
        }
        let normalized = OtelParser::new()
            .census(&bytes, &options.file.display().to_string())
            .map_err(|error| {
                JpaError::invalid_input(format!(
                    "OTLP 解析失败 {}: {error:?}",
                    options.file.display()
                ))
                .with_operation(operation.to_string())
            })?;

        let mut spans: Vec<Span> = Vec::with_capacity(normalized.records.len());
        let mut spans_without_identity = 0usize;
        for record in &normalized.records {
            let ParsedPayload::TraceSpan(payload) = &record.payload else {
                continue;
            };
            let internal = SpanId::new();
            let Some(identity) =
                SpanIdentity::new(payload.trace_id.clone(), payload.span_id.clone(), internal)
            else {
                // 身份缺一半就是没有身份（JPA-02-008 §5.2）：不补、不指认。
                spans_without_identity += 1;
                continue;
            };
            let mut span = Span::new(
                internal,
                TraceId::new(),
                unix_ns(payload.start_unix_ns),
                kind_of(payload.kind.as_deref()),
            );
            span.identity = Some(identity);
            span.span_name = payload.name.clone();
            span.end_time = payload.end_unix_ns.map(|value| unix_ns(Some(value)));
            span.span_attributes = payload.fields.clone();
            match &payload.parent_span_id {
                None => span.parent = ParentRelation::root(),
                Some(parent) => {
                    span.parent = ParentRelation {
                        state: ParentState::ParentPresent,
                        parent_internal_id: None,
                        parent_span_id_raw: Some(parent.clone()),
                        // OTLP 的 parentSpanId 恒属同一 traceId，父键用自身 trace。
                        parent_trace_id_raw: Some(payload.trace_id.clone()),
                    }
                }
            }
            spans.push(span);
        }

        // 线程实体：只有给了 Thread Dump 才有「名字 ↔ #N」双向索引这一路证据。
        let bundle = match &options.thread_dump {
            Some(path) => Some(DumpBundle::load(&ThreadAnalyzeOptions {
                file: path.clone(),
                second_file: None,
                // 链路侧不报池分组，因此不扩展命名模式表
                extra_pool_prefix: Vec::new(),
            })?),
            None => None,
        };
        let threads: Vec<jpa_domain::thread::Thread> = bundle
            .as_ref()
            .map_or_else(Vec::new, |item| item.threads.clone());
        let lock_events = bundle
            .as_ref()
            .map_or_else(Vec::new, |item| item.events.clone());

        let built = tree::TraceTree::build(&tree::TreeInput {
            spans: &spans,
            max_hops: options.max_hops,
        });
        let context = async_context::AsyncContextReport::build(&async_context::AsyncInput {
            spans: &spans,
            tree: &built,
            threads: &threads,
            // 池复用负样本是**真值声明**，只存在于测试通道；产品输入里拿不到，
            // 因此本段 sample_groups 恒 0（拿不到 ≠ 不存在，写进 notes）。
            cases: &[],
        });
        let budget = critical_path::PathBudget::CONSERVATIVE;
        let path = critical_path::CriticalPathReport::build(&critical_path::CriticalPathInput {
            spans: &spans,
            tree: &built,
            focus: options.focus.as_deref(),
            budget: &budget,
        });
        let logical = logical_call::LogicalCallReport::build(&logical_call::LogicalCallInput {
            spans: &spans,
            tree: &built,
            overlap_pairs: path.overlap.pairs,
        });
        let linked = jvm_link::JvmLinkReport::build(&jvm_link::JvmLinkInput {
            spans: &spans,
            tree: &built,
            threads: &threads,
            lock_events: &lock_events,
            // 本轮没有 JFR 文本读取器：这两路是「未提供」而不是「关联不上」。
            samples: &[],
            gc_events: &[],
            window_slack_ns: 1_000_000,
            budget: &budget,
        });

        let mut notes = Vec::new();
        notes.push(
            "关键路径与逻辑调用两段的表只沿**已连边**下行：时间重叠对数单独披露，\
             既不生成边也不生成关系。"
                .to_string(),
        );
        if context.sample_groups == 0 {
            notes.push(
                "本次输入没有池复用负样本声明（那是测试通道的真值件），\
                 因此 C3/C4 的负样本核对在产品视图里是「未执行」而不是「通过」。"
                    .to_string(),
            );
        }
        if threads.is_empty() {
            notes.push(
                "没有提供 Thread Dump：Span ↔ 线程 / Span ↔ 锁 两维只能落「未关联」，\
                 其 0 是「缺这一路证据」而不是「没有关联」。"
                    .to_string(),
            );
        }
        notes.push(
            "Profile 采样与 GC 事件两路证据本轮未接入（没有 JFR 文本读取器），\
             对应维度的共现数为 0 属于未提供，不得读成否定结论。"
                .to_string(),
        );
        if built.dangling_parent_count > 0 {
            notes.push(format!(
                "有 {} 条 Span 的父标识在本批数据里查不到，逐对列在 orphan_pairs；\
                 本层不为它们补父，也不把它们当根。",
                built.dangling_parent_count
            ));
        }

        let partial = !built.completeness_is_honest()
            || !normalized.rejected.is_empty()
            || spans_without_identity > 0
            || options.thread_dump.is_none();

        Ok(TraceAnalysisReport {
            source: TraceSourceSummary {
                file: options.file.display().to_string(),
                bytes: len,
                spans_emitted: normalized.spans_emitted,
                resource_spans: normalized.resource_spans,
                scope_spans: normalized.scope_spans,
                rejected_spans: normalized.rejected.len(),
                unknown_fields: normalized.unknown_fields,
                unsupported_values: normalized.unsupported_values,
                id_style_counts: normalized
                    .id_style_counts
                    .iter()
                    .map(|(key, count)| ((*key).to_string(), *count))
                    .collect(),
                zero_start_time_spans: normalized.zero_start_time_spans,
                missing_required_spans: normalized.missing_required_spans,
                end_before_start_spans: normalized.end_before_start_spans,
                spans_without_thread_name: normalized.spans_without_thread_name,
                spans_without_thread_id: normalized.spans_without_thread_id,
                root_spans: normalized.root_spans,
                unsupported_kind_spans: normalized.unsupported_kind_spans,
                orphan_parent_spans: normalized.orphan_parent_spans,
                self_parent_spans: normalized.self_parent_spans,
                span_events: normalized.span_events,
                span_links: normalized.span_links,
                status_error_spans: normalized.status_error_spans,
                spans_with_attributes: normalized.spans_with_attributes,
                domain_spans: spans.len(),
                spans_without_identity,
            },
            tree: TraceTreeSummary {
                span_total: built.span_total,
                root_count: built.root_count,
                attached_edges: built.attached_edges,
                dangling_parent_count: built.dangling_parent_count,
                filled_parent_count: built.filled_parent_count,
                synthesized_root_count: built.synthesized_root_count,
                too_deep_count: built.too_deep_count,
                unindexed_count: built.unindexed_count,
                orphan_pairs: built.orphan_pairs.clone(),
                completeness: format!("{:?}", built.completeness),
                orphans_are_itemised: built.orphans_are_itemised(),
                fabrication_is_absent: built.fabrication_is_absent(),
                completeness_is_honest: built.completeness_is_honest(),
            },
            async_context: TraceAsyncSummary {
                async_span_count: context.async_span_count,
                traceable_to_root: context.traceable_to_root,
                broken_chain: context.broken_chain,
                too_deep: context.too_deep,
                reuse_worker_count: context.reuse_worker_count,
                reuse_groups: context
                    .reuse_groups
                    .iter()
                    .map(|group| {
                        format!(
                            "{}: traces={} spans={}",
                            group.worker, group.trace_count, group.span_count
                        )
                    })
                    .collect(),
                link_count: context.links.len(),
                misattributed: context
                    .misattributed
                    .iter()
                    .map(|item| format!("{item:?}"))
                    .collect(),
                sample_groups: context.sample_groups,
                same_worker_span_pairs: context.same_worker_span_pairs,
                carrier_unidentified: context.carrier_unidentified,
                queue_wait_computable: context.queue_wait_computable,
                attribution_ceiling: format!("{:?}", async_context::attribution_ceiling(false)),
                counter_evidence: async_context::counter_evidence().to_string(),
                c3_passes: context.passes_c3(),
                c4_passes: context.passes_c4(),
                queue_wait_is_absent: context.queue_wait_is_absent(),
                counter_evidence_is_attached: context.counter_evidence_is_attached(),
                attribution_ignores_worker_identity: context.attribution_ignores_worker_identity(),
            },
            logical_call: TraceLogicalSummary {
                relation_count: logical.relations.len(),
                by_kind: logical
                    .by_kind
                    .iter()
                    .map(|(kind, count)| (format!("{kind:?}"), *count))
                    .collect(),
                overlap_derived_relations: logical.overlap_derived_relations,
                rejected_cross_trace: logical.rejected_cross_trace,
                unclassifiable: logical.unclassifiable,
                overlap_pairs: logical.overlap_pairs,
                all_carry_the_triple: logical.all_carry_the_triple(),
                cross_thread_relations_carry_counter_evidence: logical
                    .cross_thread_relations_carry_counter_evidence(),
                overlap_never_became_a_call: logical.overlap_never_became_a_call(),
                is_well_formed: logical.is_well_formed(),
            },
            critical_path: TracePathSummary {
                path_count: path.paths.len(),
                paths: path
                    .paths
                    .iter()
                    .map(|item| {
                        format!(
                            "{}: nodes={} serial_ns={} branches={} async_hops={}",
                            item.trace_raw,
                            item.nodes.len(),
                            item.serial_ns,
                            item.parallel_branch_count,
                            item.async_hops
                        )
                    })
                    .collect(),
                overlap_pairs: path.overlap.pairs,
                cross_trace_overlap: path.overlap.cross_trace,
                same_trace_overlap: path.overlap.same_trace,
                incomparable_skipped: path.overlap.incomparable_skipped,
                untimeable_skipped: path.overlap.untimeable_skipped,
                examined_pairs: path.overlap.examined,
                overlap_truncated: path.overlap.truncated,
                edges_from_overlap: path.edges_from_overlap,
                branching_traces: path.branching_traces,
                async_hops: path.async_hops,
                pruned_span_count: path.pruned_span_count,
                unrooted_span_count: path.unrooted_span_count,
                budget_is_valid: path.budget_is_valid,
                is_truncated: path.is_truncated(),
                has_gaps: path.has_gaps(),
                degradation_is_declared: path.degradation_is_declared(),
                rejection_is_visible: path.rejection_is_visible(),
                overlap_never_became_an_edge: path.overlap_never_became_an_edge(),
                summary_lines: path.summary_lines(),
            },
            jvm_link: TraceLinkSummary {
                buckets: jvm_link::LinkDimension::ALL
                    .iter()
                    .map(|dimension| {
                        let bucket = linked.bucket_of(*dimension);
                        (
                            format!("{dimension:?}"),
                            bucket.observed,
                            bucket.inferred,
                            bucket.unlinked,
                        )
                    })
                    .collect(),
                rows: linked.rows.len(),
                name_attr_missing: linked.name_attr_missing,
                name_empty: linked.name_empty,
                identity_conflicts: linked.identity_conflicts,
                events_legal: linked.events_legal,
                events_total: linked.events_total,
                spans_with_events: linked.spans_with_events,
                lock_events_attributed: linked.lock_events_attributed,
                blocked_wrong_thread: linked.blocked_wrong_thread,
                lock_events_unattributed: linked.lock_events_unattributed,
                nested_candidates: linked.nested_candidates,
                gc_events_with_window: linked.gc_events_with_window,
                gc_cooccurrence_pairs: linked.gc_cooccurrence_pairs,
                samples_matched: linked.samples_matched,
                unstable_sample_references: linked.unstable_sample_references,
                asserted_absent: linked.asserted_absent,
                causal_claims: linked.causal_claims,
                budget_is_valid: linked.budget_is_valid,
                unlinked_is_retained: linked.unlinked_is_retained(),
                absence_is_not_nonexistence: linked.absence_is_not_nonexistence(),
                no_causal_claim: linked.no_causal_claim(),
                every_dimension_is_reported: linked.every_dimension_is_reported(),
                inferred_rows_carry_counter_evidence: linked.inferred_rows_carry_counter_evidence(),
                single_evidence_is_capped: linked.single_evidence_is_capped(),
                arms_that_were_supplied: arms_that_were_supplied(options, &threads, &lock_events),
                summary_lines: linked.summary_lines(),
            },
            disclaimers: Self::disclaimers(),
            confidence_limit: if linked.single_evidence_is_capped() {
                "MEDIUM".to_string()
            } else {
                "LOW".to_string()
            },
            partial,
            notes,
            exit_code: if partial {
                ExitCode::PartialSuccess
            } else {
                ExitCode::Success
            },
        })
    }
}

/// `OTLP` 的纳秒原文 → 绝对时刻（`UnixTime` 尺度，OTLP 规范明确是 Unix epoch）。
fn unix_ns(value: Option<u64>) -> Timestamp {
    Timestamp::from_raw(
        i64::try_from(value.unwrap_or(0)).unwrap_or(i64::MAX),
        RawUnit::Nanosecond,
        ClockDomainId::host_wall_clock(),
        TimeScale::UnixTime,
    )
}

/// 归一层的 `kind` 标签 → 领域 `SpanKind`。未知编号落 `Unknown`，不就近归到 `Internal`。
fn kind_of(label: Option<&str>) -> SpanKind {
    match label {
        Some("SERVER") => SpanKind::Server,
        Some("CLIENT") => SpanKind::Client,
        Some("PRODUCER") => SpanKind::Producer,
        Some("CONSUMER") => SpanKind::Consumer,
        Some("INTERNAL") => SpanKind::Internal,
        _ => SpanKind::Unknown,
    }
}

/// 本次真的提供了哪几路证据。
fn arms_that_were_supplied(
    options: &TraceAnalyzeOptions,
    threads: &[jpa_domain::thread::Thread],
    lock_events: &[jpa_domain::lock::LockEvent],
) -> Vec<String> {
    let mut out = vec!["otlp-spans".to_string()];
    if options.thread_dump.is_some() && !threads.is_empty() {
        out.push("thread-dump-threads".to_string());
    }
    if !lock_events.is_empty() {
        out.push("thread-dump-lock-events".to_string());
    }
    out
}
