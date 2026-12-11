//! 调用链报告的最小交付形态（P6 计划 §Stage 6.2）。
//!
//! # 五段的排列顺序不是审美选择
//!
//! `source → tree → async_context → logical_call → critical_path → jvm_link` 就是
//! 数据依赖的顺序：后四段全部消费同一次 `TraceTree::build` 的产物。倒过来排会让人
//! 以为关键路径先于树存在，而 §8.4 要的正是「路径只沿已连边下行」。
//!
//! # 两条护栏必须在报告里可见，而不是只在代码注释里
//!
//! | 护栏 | 渲染位置 | 非 0 即缺陷 |
//! | --- | --- | --- |
//! | 时间重叠不建边（JPA-04-009 §11） | `关键路径` 段的 `edges_from_overlap` | 是 |
//! | 时间重叠不建关系 | `逻辑调用` 段的 `overlap_derived_relations` | 是 |
//! | 不伪造父链（JPA-02-008 §8.4） | `调用树` 段的 `filled_parent_count` / `synthesized_root_count` | 是 |
//! | 没关联上 ≠ 不存在 | `跨域关联` 段的 `asserted_absent` / `causal_claims` | 是 |

use serde::Serialize;

use crate::cpu::ReportFormat;
use crate::model::trace::TraceAnalysisReport;
use jpa_kernel::ExitCode;

/// JSON 报告外层信封。
#[derive(Debug, Serialize)]
struct Envelope<'a> {
    kind: &'static str,
    schema_version: u8,
    analysis_version: &'static str,
    generated_at_unix_ms: Option<i64>,
    conclusion: Conclusion,
    #[serde(flatten)]
    report: &'a TraceAnalysisReport,
}

/// 结论段。
#[derive(Debug, Serialize)]
struct Conclusion {
    code: i32,
    label: &'static str,
    partial: bool,
}

/// 调用链报告渲染入口。
#[derive(Debug, Clone, Copy)]
pub struct TraceReport<'a> {
    report: &'a TraceAnalysisReport,
    generated_at_unix_ms: Option<i64>,
}

impl<'a> TraceReport<'a> {
    /// 由分析产物构造。
    #[must_use]
    pub const fn new(report: &'a TraceAnalysisReport) -> Self {
        Self {
            report,
            generated_at_unix_ms: None,
        }
    }

    /// 注入生成时刻。
    #[must_use]
    pub const fn generated_at(mut self, millis: Option<i64>) -> Self {
        self.generated_at_unix_ms = millis;
        self
    }

    /// 按格式渲染。
    #[must_use]
    pub fn render(&self, format: ReportFormat) -> String {
        match format {
            ReportFormat::Json => self.json(),
            ReportFormat::Markdown => self.markdown(),
        }
    }

    /// JSON 形态。
    #[must_use]
    pub fn json(&self) -> String {
        let envelope = Envelope {
            kind: "jpa-trace-report",
            schema_version: 1,
            analysis_version: env!("CARGO_PKG_VERSION"),
            generated_at_unix_ms: self.generated_at_unix_ms,
            conclusion: self.conclusion(),
            report: self.report,
        };
        let value = serde_json::to_value(&envelope).expect("报告字段都可序列化");
        let mut text = serde_json::to_string_pretty(&value).expect("序列化不落盘失败");
        text.push('\n');
        text
    }

    /// Markdown 形态。
    #[must_use]
    pub fn markdown(&self) -> String {
        let report = self.report;
        let conclusion = self.conclusion();
        let source = &report.source;
        let mut out = String::new();
        out.push_str("# JPA 调用链分析报告\n\n");
        out.push_str(&format!(
            "- 结论：**{}** (exit_code = {}, {})\n",
            conclusion.label,
            conclusion.code,
            if conclusion.partial {
                "部分成功"
            } else {
                "完全"
            },
        ));
        out.push_str("\n## 免责声明\n\n");
        for line in &report.disclaimers {
            out.push_str(&format!("- {line}\n"));
        }
        out.push_str(
            "- **父链缺口逐对列出**：悬空父 Span 不补父、不当根、不合成虚拟根，缺口本身是交付内容。\n",
        );
        out.push_str(&format!(
            "- **关联置信度上限**：{}（单证据一律降级，跨域共现只披露次数）。\n",
            report.confidence_limit
        ));
        out.push_str(&format!(
            "- 来源：{}（{} 字节，归出 Span {} 条，进入领域模型 {} 条）\n",
            source.file, source.bytes, source.spans_emitted, source.domain_spans,
        ));

        out.push_str("\n## 线型与归一层事实\n\n");
        out.push_str(&format!(
            "| 项 | 值 |\n| :--- | ---: |\n| resourceSpans / scopeSpans | {} / {} |\n| 逐条拒收 Span | {} |\n| 未知字段合计 | {} |\n| AnyValue 不支持合计 | {} |\n| 标识书写风格 | {} |\n| 缺起始时间 | {} |\n| 必需字段缺失 | {} |\n| 区间倒置 | {} |\n| 缺线程名 | {} |\n| 缺线程号 | {} |\n| 根 Span | {} |\n| kind 落 UNKNOWN | {} |\n| 孤儿父 Span | {} |\n| 自环 Span | {} |\n| Span 事件 / 链接 | {} / {} |\n| status = ERROR | {} |\n| 至少带一个属性 | {} |\n| 缺身份因而进不了图 | {} |\n\n",
            source.resource_spans,
            source.scope_spans,
            source.rejected_spans,
            source.unknown_fields,
            source.unsupported_values,
            style_text(&source.id_style_counts),
            source.zero_start_time_spans,
            source.missing_required_spans,
            source.end_before_start_spans,
            source.spans_without_thread_name,
            source.spans_without_thread_id,
            source.root_spans,
            source.unsupported_kind_spans,
            source.orphan_parent_spans,
            source.self_parent_spans,
            source.span_events,
            source.span_links,
            source.status_error_spans,
            source.spans_with_attributes,
            source.spans_without_identity,
        ));

        let tree = &report.tree;
        out.push_str("## 调用树\n\n");
        out.push_str(&format!(
            "- Span {} 条；根 {} 个；已连边 {} 条；悬空父 {} 个\n",
            tree.span_total, tree.root_count, tree.attached_edges, tree.dangling_parent_count
        ));
        out.push_str(&format!(
            "- 补出来的假父 {}；合成的虚拟根 {}（两者非 0 即为缺陷）\n",
            tree.filled_parent_count, tree.synthesized_root_count
        ));
        out.push_str(&format!(
            "- 上溯超限 {}；无原始标识因而未索引 {}；完整性 **{}**\n",
            tree.too_deep_count, tree.unindexed_count, tree.completeness
        ));
        out.push_str(&format!(
            "- 孤儿逐对可列：{}；无伪造：{}；完整性自述诚实：{}\n",
            yes_no(tree.orphans_are_itemised),
            yes_no(tree.fabrication_is_absent),
            yes_no(tree.completeness_is_honest)
        ));
        if !tree.orphan_pairs.is_empty() {
            out.push_str("\n### 悬空父逐对（span → parent）\n\n");
            for (span, parent) in &tree.orphan_pairs {
                out.push_str(&format!("- `{span}` → `{parent}`\n"));
            }
        }

        let context = &report.async_context;
        out.push_str("\n## 异步上下文\n\n");
        out.push_str(&format!(
            "- 带异步传播标记 {} 条；可上溯到根 {}；父确实缺失 {}；上溯超限 {}\n",
            context.async_span_count,
            context.traceable_to_root,
            context.broken_chain,
            context.too_deep
        ));
        out.push_str(&format!(
            "- 复用 worker {} 个；建立异步链接 {} 条；载体判不出 {}\n",
            context.reuse_worker_count, context.link_count, context.carrier_unidentified
        ));
        out.push_str(&format!(
            "- 跨请求错误归属 {} 条（期望为空）；负样本组 {}；同 worker 跨请求 Span 对 {}\n",
            context.misattributed.len(),
            context.sample_groups,
            context.same_worker_span_pairs
        ));
        out.push_str(&format!(
            "- 队列等待可算 {} 条；本层「队列等待缺失」护栏：{}\n",
            context.queue_wait_computable,
            yes_no(context.queue_wait_is_absent)
        ));
        out.push_str(&format!(
            "- 归属上限：{}；归属不看 worker 身份：{}；反证已附：{}\n",
            context.attribution_ceiling,
            yes_no(context.attribution_ignores_worker_identity),
            yes_no(context.counter_evidence_is_attached)
        ));
        out.push_str(&format!("- 反证：{}\n", context.counter_evidence));
        if !context.reuse_groups.is_empty() {
            out.push_str("\n### 复用事实（纯由数据导出）\n\n");
            for group in &context.reuse_groups {
                out.push_str(&format!("- {group}\n"));
            }
        }

        let logical = &report.logical_call;
        out.push_str("\n## 逻辑调用关系\n\n");
        out.push_str(&format!(
            "- 关系 {} 条；四类分布：{}\n",
            logical.relation_count,
            style_text(&logical.by_kind)
        ));
        out.push_str(&format!(
            "- 由时间重叠生成的关系 {} 条（恒 0）；父落在别的 traceId 而被拒 {}；无法判定 {}\n",
            logical.overlap_derived_relations, logical.rejected_cross_trace, logical.unclassifiable
        ));
        out.push_str(&format!(
            "- 透传的重叠对数 {}（证明本表不是空跑）；重叠从未变成调用：{}\n",
            logical.overlap_pairs,
            yes_no(logical.overlap_never_became_a_call)
        ));
        out.push_str(&format!(
            "- 每条带三元组：{}；跨线程关系带反证：{}；整体良构：{}\n",
            yes_no(logical.all_carry_the_triple),
            yes_no(logical.cross_thread_relations_carry_counter_evidence),
            yes_no(logical.is_well_formed)
        ));

        let path = &report.critical_path;
        out.push_str("\n## 关键路径\n\n");
        out.push_str(&format!(
            "- 路径 {} 条；有并行分支的 trace {}；异步交接边 {}\n",
            path.path_count, path.branching_traces, path.async_hops
        ));
        out.push_str(&format!(
            "- 重叠观测：对 {}（跨 trace {} / 同 trace {}）；钟域不可比跳过 {}；缺结束时间跳过 {}；实际检视 {}\n",
            path.overlap_pairs,
            path.cross_trace_overlap,
            path.same_trace_overlap,
            path.incomparable_skipped,
            path.untimeable_skipped,
            path.examined_pairs
        ));
        out.push_str(&format!(
            "- **由重叠生成的边：{}（恒 0）**；重叠从未变成边：{}\n",
            path.edges_from_overlap,
            yes_no(path.overlap_never_became_an_edge)
        ));
        out.push_str(&format!(
            "- 预算合法：{}；被预算截断：{}；因预算放弃 {} 个 Span；因数据缺口上溯不到根 {} 个\n",
            yes_no(path.budget_is_valid),
            yes_no(path.is_truncated),
            path.pruned_span_count,
            path.unrooted_span_count
        ));
        out.push_str(&format!(
            "- 降级已声明：{}；拒绝可见：{}；存在缺口：{}\n",
            yes_no(path.degradation_is_declared),
            yes_no(path.rejection_is_visible),
            yes_no(path.has_gaps)
        ));
        if !path.paths.is_empty() {
            out.push_str("\n### 逐条路径\n\n");
            for line in &path.paths {
                out.push_str(&format!("- {line}\n"));
            }
        }

        let linked = &report.jvm_link;
        out.push_str("\n## 跨域关联\n\n");
        out.push_str(&format!(
            "- 本次提供的证据臂：{}\n",
            if linked.arms_that_were_supplied.is_empty() {
                "N/A".to_string()
            } else {
                linked.arms_that_were_supplied.join(", ")
            }
        ));
        out.push_str("| 维度 | 已观测 | 推断 | 未关联 |\n| :--- | ---: | ---: | ---: |\n");
        for (dimension, observed, inferred, unlinked) in &linked.buckets {
            out.push_str(&format!(
                "| {dimension} | {observed} | {inferred} | {unlinked} |\n"
            ));
        }
        out.push_str(&format!(
            "\n- 证据行 {} 条；缺线程名属性 {}；名字为空 {}；名字与 #N 互斥 {}\n",
            linked.rows, linked.name_attr_missing, linked.name_empty, linked.identity_conflicts
        ));
        out.push_str(&format!(
            "- 事件：合法 {} / 总数 {}；带事件的 Span {}\n",
            linked.events_legal, linked.events_total, linked.spans_with_events
        ));
        out.push_str(&format!(
            "- 锁事件：可归属 {}；仅时间重叠但线程不符被挡下 {}；无法归属 {}\n",
            linked.lock_events_attributed,
            linked.blocked_wrong_thread,
            linked.lock_events_unattributed
        ));
        out.push_str(&format!(
            "- 同线程嵌套候选 {}（不择优）；GC 可核对窗口 {}；GC 共现对 {}；采样命中 {}；thread_id 无生命周期而被跳过的采样 {}\n",
            linked.nested_candidates,
            linked.gc_events_with_window,
            linked.gc_cooccurrence_pairs,
            linked.samples_matched,
            linked.unstable_sample_references
        ));
        out.push_str(&format!(
            "- **主张「线程不存在」{} 次；主张因果 {} 次**（两者恒 0）\n",
            linked.asserted_absent, linked.causal_claims
        ));
        out.push_str(&format!(
            "- 未关联者保留在表里：{}；缺失 ≠ 不存在：{}；无因果主张：{}\n",
            yes_no(linked.unlinked_is_retained),
            yes_no(linked.absence_is_not_nonexistence),
            yes_no(linked.no_causal_claim)
        ));
        out.push_str(&format!(
            "- 五维全部上报：{}；推断行带反证：{}；单证据已降级：{}\n",
            yes_no(linked.every_dimension_is_reported),
            yes_no(linked.inferred_rows_carry_counter_evidence),
            yes_no(linked.single_evidence_is_capped)
        ));

        out.push_str("\n## 口径注意事项\n\n");
        for note in &report.notes {
            out.push_str(&format!("- {note}\n"));
        }
        out
    }

    fn conclusion(&self) -> Conclusion {
        let code = self.report.exit_code;
        Conclusion {
            code: code.as_i32(),
            label: code.label(),
            partial: code == ExitCode::PartialSuccess,
        }
    }
}

fn yes_no(value: bool) -> &'static str {
    if value {
        "是"
    } else {
        "否"
    }
}

/// `(键, 计数)` 列表的人读形态；空表写 `N/A` 而不是空串。
fn style_text(rows: &[(String, usize)]) -> String {
    if rows.is_empty() {
        return "N/A".to_string();
    }
    rows.iter()
        .map(|(key, count)| format!("{key}={count}"))
        .collect::<Vec<_>>()
        .join(", ")
}
