//! 线程分析报告的最小交付形态（P6 计划 §Stage 6.2）。
//!
//! 与 [`crate::report::gc`] 同范式：JSON 与 Markdown 共享同一份
//! [`ThreadAnalysisReport`]，Markdown 只负责排版，**不做判定**。
//!
//! # 三件必交付的内容（每条都在 Markdown 里有固定段落）
//!
//! | 要求 | 落点 | 承接字段 |
//! | --- | --- | --- |
//! | 单次快照不断言长期阻塞 | `## 免责声明` 第 1 条 | [`crate::model::thread::SINGLE_SNAPSHOT_DISCLAIMER`] |
//! | 时间重叠 ≠ 因果 | `## 免责声明` 第 2 条 | [`crate::model::thread::OVERLAP_IS_NOT_CAUSALITY_DISCLAIMER`] |
//! | 已观测 vs 推断分区 | `## 免责声明` 第 3 条 | [`crate::model::thread::OBSERVED_VS_INFERRED_DISCLAIMER`] |
//!
//! 免责段必须出现在任何数字**之前**：报告读者先看结论表就会把「2 个死锁候选」读成
//! 「进程卡死了」，这是 JPA-04-007 §11.2 点名的误读形态。

use serde::Serialize;

use crate::cpu::ReportFormat;
use crate::model::thread::{ThreadAnalysisReport, VirtualThreadSummary};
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
    report: &'a ThreadAnalysisReport,
}

/// 结论段。
#[derive(Debug, Serialize)]
struct Conclusion {
    /// 进程退出码数值（JPA-06-002 §23.1）
    code: i32,
    /// 退出码标签
    label: &'static str,
    /// 是否部分成功
    partial: bool,
}

/// 线程报告渲染入口。
#[derive(Debug, Clone, Copy)]
pub struct ThreadReport<'a> {
    report: &'a ThreadAnalysisReport,
    generated_at_unix_ms: Option<i64>,
}

impl<'a> ThreadReport<'a> {
    /// 由分析产物构造（默认不带时间戳，保证同输入同输出逐字节可复现）。
    #[must_use]
    pub const fn new(report: &'a ThreadAnalysisReport) -> Self {
        Self {
            report,
            generated_at_unix_ms: None,
        }
    }

    /// 注入生成时刻（CLI 落盘时用；测试不注入）。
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
            kind: "jpa-thread-report",
            // v2：新增 `stacks`（M1）与 `cross_dump`（M3）两段。两者都是
            // `skip_serializing_if = Option::is_none`，不产出时信封与 v1 逐字节同形；
            // 但字段集合确实扩了两轮，号必须升（JPA-06-002 §23 要求输出格式对用户稳定）。
            schema_version: 2,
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
        let mut out = String::new();
        out.push_str("# JPA 线程分析报告\n\n");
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

        // 免责段必须排在任何计数之前：先看表会把「2 个死锁候选」读成「进程卡死」。
        out.push_str("\n## 免责声明\n\n");
        for line in &report.disclaimers {
            out.push_str(&format!("- {line}\n"));
        }
        out.push_str(&format!(
            "- **关联置信度上限**：{}（本报告的跨源关联一律不超过此档）。\n",
            report.confidence_limit
        ));
        out.push_str(&format!(
            "- 来源：{}（快照 {} 份，线程块 {}，去重线程 {}）\n",
            report.source.file,
            report.source.snapshot_count,
            report.source.thread_blocks,
            report.source.distinct_threads,
        ));

        out.push_str("\n## 归一口径\n\n");
        out.push_str(&format!(
            "| 项 | 值 |\n| :--- | :--- |\n| JDK 主版本 | {} |\n| PID | {} |\n| 锁实体 | {} |\n| 锁事件 | {} |\n| 等待侧 / 持有侧 | {} / {} |\n| 句式不认识 | {} |\n| 找不到线程身份 | {} |\n| 等待但 JVM 未声明持有者 | {} |\n| 持有者冲突 | {} |\n| ownable 段出现次数 | {} |\n| ownable 持有条目 | {} |\n| ownable 是否为采集缺口 | {} |\n| ownable 缺段原因 | {} |\n| JVM 自述死锁段 / 总数 | {} / {} |\n| 归一完备度 | {} |\n| 死锁等级上限 | {} |\n\n",
            opt_u32(report.source.jdk_major),
            opt_u64(report.source.pid),
            report.source.lock_count,
            report.source.normalized_events,
            report.source.wait_event_count,
            report.source.hold_event_count,
            report.source.unsupported_line_count,
            report.source.unattributed_line_count,
            report.source.wait_without_declared_holder,
            report.source.identity_conflicts,
            report.source.ownable_sections,
            report.source.ownable_entries,
            report.source.ownable_is_gap,
            report
                .source
                .ownable_absent_reason
                .unwrap_or("N/A"),
            report.source.jvm_declared_deadlock_sections,
            opt_u64(report.source.jvm_declared_deadlock_total),
            report.source.normalization_completeness,
            report.source.normalization_grade_ceiling,
        ));

        let lifecycle = &report.lifecycle;
        out.push_str("## 线程生命周期\n\n");
        out.push_str(&format!(
            "- 单快照：{}（此时本段只出状态分布，不产出迁移）\n",
            yes_no(lifecycle.single_snapshot)
        ));
        out.push_str(&format!(
            "- 前后线程数：{} → {}；窗口 = {}\n",
            lifecycle.before_threads,
            lifecycle.after_threads,
            opt_u64(lifecycle.window_ms),
        ));
        out.push_str(&format!(
            "- 状态变化 {} / 未变 {} / 新出现 {} / 消失 {}\n",
            lifecycle.state_changed, lifecycle.unchanged, lifecycle.appeared, lifecycle.vanished
        ));
        out.push_str(&format!(
            "- 歧义名不配对 {}；创建未被观测 {}；起点即部分 {}\n",
            lifecycle.ambiguous_name, lifecycle.creation_unobserved, lifecycle.partial_at_start
        ));
        out.push_str(&format!(
            "- 「消失 ⇒ 终止」条数：{}（非 0 即缺陷，JPA-02-006 §21.2 第 3 条）\n",
            lifecycle.absence_derived_terminations
        ));
        out.push_str(&format!(
            "- 观测与推断分离：{}；歧义迁移不配对：{}\n",
            yes_no(lifecycle.observation_and_inference_separated),
            yes_no(lifecycle.ambiguous_transitions_are_unpaired)
        ));
        if !lifecycle.state_counts.is_empty() {
            out.push_str("\n### 状态分布\n\n| 状态 | 条数 |\n| :--- | ---: |\n");
            for (state, count) in &lifecycle.state_counts {
                out.push_str(&format!("| {state} | {count} |\n"));
            }
        }
        if !lifecycle.transitions.is_empty() {
            out.push_str(
                "\n### 迁移（推断）\n\n| 线程 | 类型 | 起 | 止 | 质量 | 关联方法 | 置信 | 依据 |\n",
            );
            out.push_str("| :--- | :--- | :--- | :--- | :--- | :--- | ---: | :--- |\n");
            for item in &lifecycle.transitions {
                out.push_str(&format!(
                    "| {} | {} | {} | {} | {} | {} | {:.2} | {} |\n",
                    item.thread,
                    item.kind,
                    item.from_state.unwrap_or("N/A"),
                    item.to_state.unwrap_or("N/A"),
                    item.quality,
                    item.method,
                    item.confidence,
                    item.basis,
                ));
            }
        }

        if let Some(rows) = lifecycle.threads.as_deref() {
            // L3：头行的 `cpu=` / `elapsed=` 以前只存在于 thread dump 原文，拿它当证据
            // 得人工逐行抠。这里只把原值排出来，不给「哪条线程忙」的结论。
            out.push_str("\n### 线程计时（观测）\n\n");
            out.push_str(&format!(
                "- 至少有一项计数的线程：{}；本表行数：{}（{}）\n",
                lifecycle.threads_with_counters.unwrap_or(0),
                rows.len(),
                if lifecycle.threads_are_top_n == Some(true) {
                    "按 cpu 降序取前 N，余下未列"
                } else {
                    "全量"
                }
            ));
            out.push_str(
                "- 两个值都是累计状态量（JPA-02-011 §5.4）：只用于排序定位，不参与时序对齐\n",
            );
            out.push_str("\n| 线程 | 状态 | cpu_ms | elapsed_ms | 依据 |\n");
            out.push_str("| :--- | :--- | ---: | ---: | :--- |\n");
            for row in rows {
                out.push_str(&format!(
                    "| {} | {} | {} | {} | {} |\n",
                    row.name,
                    row.state,
                    opt_u64(row.cpu_time_ms),
                    opt_u64(row.elapsed_ms),
                    row.source,
                ));
            }
        }

        let virtual_threads = &report.virtual_threads;
        out.push_str("\n## 虚拟线程\n\n");
        out.push_str(&format!(
            "- 虚拟线程 {}，载体线程 {}，其中挂载中的载体 {}\n",
            virtual_threads.virtual_threads,
            virtual_threads.carrier_threads,
            virtual_threads.mounted_carriers
        ));
        out.push_str(&format!(
            "- 挂载时长可推导：{}；合计：{}\n",
            yes_no(virtual_threads.durations_are_derivable),
            virtual_threads.bounds_total
        ));
        out.push_str(&format!(
            "- pinning 仍处钉住 {}；栈内 parkOnCarrierThread 命中 {}\n",
            virtual_threads.pinning_still_pinned, virtual_threads.pinning_frame_hits
        ));
        out.push_str(&format!(
            "- tid 重叠能否证明身份：{}（恒 false，POC-11 实测四例编号交叠）\n",
            yes_no(virtual_threads.tid_overlap_proves_identity)
        ));
        out.push_str(&format!(
            "- 载体 CPU 可否归因到虚拟线程：{}\n",
            yes_no(virtual_threads.carrier_cpu_is_attributable)
        ));
        out.push_str(&format!("- 说明：{}\n", virtual_threads.note));
        if !virtual_threads.identity_violations.is_empty() {
            out.push_str("\n### 身份违规清单\n\n");
            for item in &virtual_threads.identity_violations {
                out.push_str(&format!("- {item}\n"));
            }
        }

        out.push_str("\n## 线程池\n\n");
        out.push_str(&format!(
            "- 证据置信度上限：{}；是否可越界：{}\n",
            report.pools.evidence_ceiling,
            yes_no(report.pools.may_exceed_ceiling)
        ));
        out.push_str(&format!(
            "- 六项池计数是否全缺：{}（缺项数 {}）——线程文本给不出它们，这是事实而不是缺陷\n",
            yes_no(report.pools.counters_all_absent),
            report.pools.absent_field_count
        ));
        out.push_str(&format!(
            "- 饱和判定：{}；形态：{}\n",
            report.pools.saturation_verdict,
            if report.pools.saturation_shapes.is_empty() {
                "N/A".to_string()
            } else {
                report.pools.saturation_shapes.join(", ")
            }
        ));
        out.push_str(&format!(
            "- 无界队列 ≠ 拒绝风险：{}；反证：{}\n",
            yes_no(report.pools.unbounded_backlog_is_not_rejection_risk),
            report.pools.counter_evidence
        ));
        if !report.pools.pools.is_empty() {
            out.push_str("\n### 按池名分组\n\n| 池键 | 归一类型 | 线程条数 | 命名模式 |\n| :--- | :--- | ---: | :--- |\n");
            for row in &report.pools.pools {
                out.push_str(&format!(
                    "| {} | {} | {} | {} |\n",
                    row.key,
                    row.type_label,
                    row.thread_count,
                    row.pattern_cell(),
                ));
            }
        }

        // M1：栈观测在 markdown 里同样只出一份——它与 CLI 摘要读的是同一份注解。
        if let Some(stacks) = report.stacks.as_ref() {
            out.push_str("\n## 栈观测\n\n");
            out.push_str(&format!(
                "- 读取范围：线程块 {}（栈帧 {}）；分桶与组件按最后一份快照统计\n",
                stacks.scanned_threads, stacks.scanned_frames
            ));
            out.push_str(&format!(
                "- 栈顶形态：{}\n",
                count_pairs(&stacks.wait_buckets)
            ));
            out.push_str(&format!(
                "- 组件命中：{}\n",
                count_pairs(&stacks.components)
            ));
            out.push_str(&format!(
                "- 事务边界帧与远程读写帧同栈的线程 {} 条；命中池命名模式的线程 {} 条\n",
                stacks.co_occurrence_threads, stacks.pool_pattern_hits
            ));
            if !stacks.extra_pool_prefixes.is_empty() {
                out.push_str(&format!(
                    "- 补充模式：{}\n",
                    stacks.extra_pool_prefixes.join(", ")
                ));
            }
            out.push_str(&format!("- {}\n", stacks.note));
            if !stacks.observations.is_empty() {
                out.push_str(&format!(
                    "\n### 模式命中的线程（{} 行，{}）\n\n| 线程 | 栈顶 | 组件 | 事务帧 | 读写帧 | 共现 | 依据 |\n\
                     | :--- | :--- | :--- | ---: | ---: | :--- | :--- |\n",
                    stacks.observations.len(),
                    if stacks.truncated {
                        "按累计 cpu 降序取前 50，余下见 --json"
                    } else {
                        "全量"
                    }
                ));
                for row in &stacks.observations {
                    out.push_str(&format!(
                        "| {} | {} | {} | {} | {} | {} | {} |\n",
                        row.thread,
                        row.wait_bucket,
                        if row.components.is_empty() {
                            "N/A".to_string()
                        } else {
                            row.components.join(",")
                        },
                        row.transactional_frame_idx
                            .map_or_else(|| "N/A".to_string(), |value| value.to_string()),
                        row.remote_io_frame_idx
                            .map_or_else(|| "N/A".to_string(), |value| value.to_string()),
                        if row.co_occurrence {
                            "同栈"
                        } else {
                            "未同栈"
                        },
                        row.basis,
                    ));
                }
            }
        }

        if let Some(cross) = &report.cross_dump {
            out.push_str("\n## 跨快照线程对比\n\n");
            out.push_str(&format!(
                "- 基线侧：`{}`；对比侧：`{}`\n",
                cross.baseline_label, cross.current_label
            ));
            out.push_str(&format!(
                "- 线程条数：基线 {} / 对比 {}（Δ = {}）\n",
                cross.baseline_thread_count,
                cross.current_thread_count,
                cross.thread_count_delta_signed
            ));
            out.push_str(&format!(
                "- 形态计数：{}\n",
                count_pairs(
                    &cross
                        .verdict_counts
                        .iter()
                        .map(|(label, count)| ((*label).to_string(), *count))
                        .collect::<Vec<(String, usize)>>()
                )
            ));
            out.push_str(&format!(
                "- 等待桶读数差：{}\n",
                cross
                    .wait_bucket_deltas
                    .iter()
                    .map(|row| format!(
                        "{} {}→{}（Δ{}）",
                        row.bucket,
                        row.baseline_threads,
                        row.current_threads,
                        row.threads_delta_signed
                    ))
                    .collect::<Vec<_>>()
                    .join("、")
            ));
            out.push_str(&format!("- 可比性档：`{}`\n", cross.comparability));
            if cross.swapped {
                out.push_str(
                    "- ❗ 基线侧的时间行反而不早于对比侧：两侧标签按入参顺序给，未换序。\n",
                );
            }
            out.push_str(&format!("- {}\n", cross.note));
            if cross.rows.is_empty() {
                out.push_str("\n_（两侧没配对上一个（名字, 栈顶帧）键）_\n");
            } else {
                out.push_str(&format!(
                    "\n### 逐线程差分（{} 行，{}）\n\n| 线程 | 栈顶帧 | 基线条数 | 对比条数 | Δ条数 | 基线形态 | 对比形态 | 基线 cpu | 对比 cpu | Δcpu | 判定 |\n\
                     | :--- | :--- | ---: | ---: | ---: | :--- | :--- | ---: | ---: | ---: | :--- |\n",
                    cross.rows.len(),
                    if cross.truncated_rows > 0 {
                        "按变化优先度取前 N，余下见 --json"
                    } else {
                        "全量"
                    }
                ));
                // 缺侧写「—」而不是 N/A：N/A 在本报告其他段是「该字段没采到」，
                // 而这里的空代子是「这一侧根本没有这个键」，两件事不能共用一个占位符。
                let side =
                    |value: Option<u64>| value.map_or_else(|| "—".to_string(), |v| v.to_string());
                for row in &cross.rows {
                    out.push_str(&format!(
                        "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
                        row.name,
                        row.stack_top_frame.as_deref().unwrap_or("（无栈）"),
                        side(row.baseline_occurrences),
                        side(row.current_occurrences),
                        row.occurrences_delta_signed,
                        if row.baseline_wait_buckets.is_empty() {
                            "—".to_string()
                        } else {
                            row.baseline_wait_buckets.join(",")
                        },
                        if row.current_wait_buckets.is_empty() {
                            "—".to_string()
                        } else {
                            row.current_wait_buckets.join(",")
                        },
                        side(row.baseline_cpu_time_ms),
                        side(row.current_cpu_time_ms),
                        row.cpu_time_delta_signed
                            .map_or("—".to_string(), |v| v.to_string()),
                        row.verdict,
                    ));
                }
                if cross.truncated_rows > 0 {
                    out.push_str(&format!(
                        "\n_差分共 {} 行，上表列出 {} 行，未列出 {} 行（都是同键同形态的那一批）。_\n",
                        cross.total_rows,
                        cross.rows.len(),
                        cross.truncated_rows
                    ));
                }
            }
        }

        let deadlock = &report.deadlock;
        out.push_str("\n## 死锁候选\n\n");
        out.push_str(&format!(
            "- 候选环 {}，涉及线程 {}；等级 **{}**（图完备度 {}，单快照封顶 {}）\n",
            deadlock.cycle_count,
            deadlock.cycle_thread_count,
            deadlock.grade,
            deadlock.graph_completeness,
            deadlock.single_snapshot_ceiling
        ));
        out.push_str(&format!(
            "- 被排除的边 {}；持有者冲突 {}；线程不可解析 {}；悬挂边 {}\n",
            deadlock.excluded_edge_count,
            deadlock.holder_conflict_count,
            deadlock.unresolvable_thread_count,
            deadlock.dangling_edge_count
        ));
        out.push_str(&format!(
            "- 遍历预算合法：{}；结果被截断：{}\n",
            yes_no(deadlock.budget_valid),
            yes_no(deadlock.truncated)
        ));
        out.push_str(&format!(
            "- JVM 自述死锁段 {}；本层与自述一致：{}；可断言「无死锁」：{}\n",
            deadlock.jvm_self_report_sections,
            yes_no(deadlock.agrees_with_jvm_self_report),
            yes_no(deadlock.negative_is_assertable)
        ));
        out.push_str(&format!("- 反证：{}\n", deadlock.counter_evidence));
        if !deadlock.cycles.is_empty() {
            out.push_str("\n### 逐环\n\n| 等级 | 类型 | 节点 | 跳数 | 边数 | 自述 | 反证 |\n");
            out.push_str("| :--- | :--- | ---: | ---: | ---: | :--- | :--- |\n");
            for cycle in &deadlock.cycles {
                out.push_str(&format!(
                    "| {} | {} | {} | {} | {} | {} | {} |\n",
                    cycle.grade,
                    cycle.deadlock_type,
                    cycle.node_count,
                    cycle.hop_count,
                    cycle.edge_count,
                    cycle.self_report,
                    cycle.counter_evidence,
                ));
            }
        }

        out.push_str("\n## 口径注意事项\n\n");
        if report.notes.is_empty() {
            out.push_str("_（无）_\n");
        }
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

fn opt_u32(value: Option<u32>) -> String {
    value.map_or_else(|| "N/A".to_string(), |item| item.to_string())
}

fn opt_u64(value: Option<u64>) -> String {
    value.map_or_else(|| "N/A".to_string(), |item| item.to_string())
}

/// `(标签, 条数)` 清单折成一行；空清单给 `N/A`。
fn count_pairs(items: &[(String, usize)]) -> String {
    if items.is_empty() {
        return "N/A".to_string();
    }
    items
        .iter()
        .map(|(label, count)| format!("{label} {count}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// 虚拟线程段的空视图（供只跑 thread dump 主段时占位，不在渲染层造数）。
#[must_use]
pub fn unavailable_virtual_threads() -> VirtualThreadSummary {
    VirtualThreadSummary {
        virtual_threads: 0,
        carrier_threads: 0,
        mounted_carriers: 0,
        snapshot_count: 0,
        durations_are_derivable: false,
        bounds_total: "N/A".to_string(),
        pinning_still_pinned: 0,
        pinning_frame_hits: 0,
        identity_violations: Vec::new(),
        tid_overlap_proves_identity: false,
        carrier_cpu_is_attributable: false,
        note: "本段未执行".to_string(),
    }
}
