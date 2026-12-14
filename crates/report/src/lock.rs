//! 锁分析报告的最小交付形态（P6 计划 §Stage 6.2）。
//!
//! # 本层最容易被写错的一件事
//!
//! **把四口径求和**。JPA-04-007 §9.1 的四类时长（`ACTUAL` / `SAMPLED_ESTIMATE` /
//! `SNAPSHOT_INTERVAL_INFERRED` / `JVM_REPORTED`）性质不同——精确值、估算、下界、
//! 依实现——相加得到的是一个没有口径的数。本层因此只渲染
//! [`LockContentionSummary::totals_by_caliber`] 的分组表，`publishable_total_ns`
//! 只在 service 判定「恰好单一口径」时才有值；渲染层不做这个判定。
//!
//! 免责段同样必须在数字之前：单次快照的「竞争条数」极易被读成「竞争很严重」，
//! 而 §9.4 的结论是**单次快照不能证明持续锁竞争**。
//!
//! 同一件事在**热点榜**上还有一个更隐蔽的版本：榜的排序键是「观测到的竞争条数」，
//! 而条数不区分「被锁挡住」（`MONITOR_ENTER_CONTENTION`）与「在等被唤醒」
//! （`CONDITION_WAIT`）。所以每行必须带形态分布与「含获取阻塞」两列（v2），
//! 且判定住在分析层的 `LockHotspot::acquisition_blocking_is_observed`——
//! 本层只渲染结论，不在表格里重新分类。

use serde::Serialize;

use crate::cpu::ReportFormat;
use crate::model::lock::LockAnalysisReport;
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
    report: &'a LockAnalysisReport,
}

/// 结论段。
#[derive(Debug, Serialize)]
struct Conclusion {
    code: i32,
    label: &'static str,
    partial: bool,
}

/// 锁报告渲染入口。
#[derive(Debug, Clone, Copy)]
pub struct LockReport<'a> {
    report: &'a LockAnalysisReport,
    generated_at_unix_ms: Option<i64>,
}

impl<'a> LockReport<'a> {
    /// 由分析产物构造。
    #[must_use]
    pub const fn new(report: &'a LockAnalysisReport) -> Self {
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
            kind: "jpa-lock-report",
            // v2：`contention.hotspots[]` 加了 `wait_forms` 与
            // `acquisition_blocking_is_observed` 两字段。两者都不是可选段（老读者
            // 拿不到它们就会把条件等待读成锁争用），而字段集合扩了，号必须升
            // （JPA-06-002 §23 要求输出格式对用户稳定）。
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
        let contention = &report.contention;
        let graph = &report.graph;
        let mut out = String::new();
        out.push_str("# JPA 锁分析报告\n\n");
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
            "- **四口径不合并**：JPA-04-007 §9.1 的四类时长性质不同，本报告只分口径列表，不求和也不取平均。\n",
        );
        out.push_str(
            "- **持有时间只能括住**：三源（Thread Dump 文本 / ownable 段 / JVM 自述）都没有释放事件，精确持有时长永远给不出。\n",
        );
        out.push_str(&format!(
            "- 来源：{}（快照 {} 份，锁事件 {} 条）\n",
            report.source_file, report.snapshot_count, report.event_count,
        ));

        out.push_str("\n## 竞争（分口径，不合并）\n\n");
        out.push_str(&format!(
            "- 记录 {} 条；可进统计 {} 条；无口径 {} 条；无证据被拒 {} 条；等待仍未闭合 {} 条\n",
            contention.records,
            contention.aggregatable,
            contention.uncalibrated,
            contention.rejected_without_evidence,
            contention.open_waits
        ));
        // 「时长给不出」的成因必须一起出，否则两份同秒采集会被读成只采了一份（T-6a）。
        let basis = contention
            .snapshot_only_basis
            .as_deref()
            .map_or_else(String::new, |code| {
                format!(
                    "（成因 {code}，快照 {} 份，跨快照间隔 {}，可对齐的等待关系 {} 条）",
                    report.snapshot_count,
                    contention
                        .cross_snapshot_interval_ms
                        .map_or_else(|| "取不到".to_string(), |ms| format!("{ms} ms")),
                    contention.cross_snapshot_repeat_pairs,
                )
            });
        out.push_str(&format!(
            "- 单次快照口径（本段无任何时长）：{}{}；能否断言持续竞争：{}\n",
            yes_no(contention.snapshot_only),
            basis,
            yes_no(contention.sustained_is_assertable)
        ));
        out.push_str(&format!(
            "- 可对外发布的总时长：{}（口径 {}）——多口径并存时这一行必须是 N/A\n",
            contention
                .publishable_total_ns
                .map_or_else(|| "N/A".to_string(), |ns| format!("{ns} ns")),
            contention
                .publishable_caliber
                .clone()
                .unwrap_or_else(|| "N/A".to_string()),
        ));
        out.push_str(&format!(
            "- 进入统计的记录 {} 条，对应不同等待关系 {} 个（合计按事件计，跨快照的同一关系会重复计入）\n",
            contention.aggregatable, contention.distinct_relations_in_stats
        ));
        out.push_str("\n### 分口径合计\n\n");
        if contention.totals_by_caliber.is_empty() {
            out.push_str("_（没有任何口径进入统计：单次快照是典型情形）_\n");
        } else {
            out.push_str(
                "| 口径 | 记录 | 合计 ns | 是否整体为下界 |\n| :--- | ---: | ---: | :--- |\n",
            );
            for row in &contention.totals_by_caliber {
                out.push_str(&format!(
                    "| {} | {} | {} | {} |\n",
                    row.caliber,
                    row.records,
                    row.sum_ns
                        .map_or_else(|| "N/A".to_string(), |v| v.to_string()),
                    yes_no(row.all_are_lower_bounds),
                ));
            }
        }
        out.push_str("\n### 热点榜（按观测到的竞争条数，不是按时长）\n\n");
        if contention.hotspots.is_empty() {
            out.push_str("_（无等待侧事件）_\n");
        } else {
            out.push_str(
                "| 锁 | 竞争条数 | 等待形态 | 含获取阻塞 | 不同等待者 | 持有者已知 | 参与口径 | 下界 ns |\n",
            );
            out.push_str("| :--- | ---: | :--- | :--- | ---: | :--- | :--- | ---: |\n");
            for row in &contention.hotspots {
                out.push_str(&format!(
                    "| {} | {} | {} | {} | {} | {} | {} | {} |\n",
                    row.lock,
                    row.contention_count,
                    join_forms(&row.wait_forms),
                    yes_no(row.acquisition_blocking_is_observed),
                    row.distinct_waiters,
                    yes_no(row.owner_is_known),
                    if row.calibers.is_empty() {
                        "N/A".to_string()
                    } else {
                        row.calibers.join("+")
                    },
                    row.lower_bound_ns
                        .map_or_else(|| "N/A".to_string(), |v| v.to_string()),
                ));
            }
            out.push_str(
                "\n_等待形态取 JPA-02-006 §13.5 六类。「含获取阻塞」为否的行，本锁上没有任何一条\
                 `MONITOR_ENTER_CONTENTION` / `EXPLICIT_LOCK_CONTENTION`：竞争条数全部来自等被唤醒\
                 （`CONDITION_WAIT`）、等许可（`SEMAPHORE_WAIT`）或队列性质不明（`AQS_QUEUE_WAIT` \
                 同见于 `ReentrantLock` 的获取队列与 `ConditionObject` 的等待队列，不替它选边）。\
                 那些行只能读成「这么多线程挂在这把锁相关的条件上」，不能读成锁竞争激烈。_\n",
            );
        }

        out.push_str("\n## 锁图投影\n\n");
        out.push_str(&format!(
            "- 边 {} 条，投影覆盖 {} 条；每条边都落进恰好一个视图：{}\n",
            graph.edge_count,
            graph.projected_edge_count,
            yes_no(graph.covers_every_edge)
        ));
        out.push_str(&format!(
            "- 持有者已知的边 {} 条（= 边数 − 悬挂边数，与 golden 的 wait_for_edge_count 同口径）\n",
            graph.resolved_edge_count
        ));
        out.push_str(&format!(
            "- 只被声明、无等待关系的锁节点 {}；锁实体 {} 把\n",
            graph.declared_without_edges, graph.lock_count
        ));
        out.push_str(&format!(
            "- 悬挂边 {}；持有者冲突 {}；线程不可解析 {}\n",
            graph.dangling_edge_count, graph.holder_conflict_count, graph.unresolvable_thread_count
        ));
        out.push_str(&format!(
            "- 完备度 **{}**；死锁等级上限 **{}**；遍历预算合法：{}\n",
            graph.graph_completeness,
            graph.grade_ceiling,
            yes_no(graph.traversal_budget_is_valid)
        ));
        out.push_str(&format!(
            "- 有竞争但持有者未知 {} 把（只进「待补证据」桶，不参与竞争结论）；持有者已知且被等 {} 把；持有者自己也在等 {} 把\n",
            graph.contended_without_owner,
            graph.contended_with_known_owner,
            graph.holder_is_also_waiting
        ));
        if !graph.views.is_empty() {
            out.push_str("\n### 逐锁视图\n\n| 锁 | 等待者 | 持有者 | 关系数 | 持有者未知 | 有可参与环检测的边 |\n");
            out.push_str("| :--- | :--- | :--- | ---: | :--- | :--- |\n");
            for view in &graph.views {
                let waiters = join_or_dash(&view.waiters);
                let holders = join_or_dash(&view.holders);
                out.push_str(&format!(
                    "| {} | {} | {} | {} | {} | {} |\n",
                    view.lock,
                    waiters,
                    holders,
                    view.relation_count,
                    yes_no(view.owner_is_unknown),
                    yes_no(view.has_cycle_admissible_edge),
                ));
            }
        }

        out.push_str("\n## 事件来源分布\n\n");
        for (source, count) in &report.event_sources {
            out.push_str(&format!("- {source} = {count}\n"));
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

fn join_or_dash(items: &[String]) -> String {
    if items.is_empty() {
        "—".to_string()
    } else {
        items.join(", ")
    }
}

/// 等待形态单元格：`CONDITION_WAIT×7` 的形式。空列表给破折号而不是空单元格——
/// 「没形态记录」与「全是获取阻塞」在表里必须不同形。
fn join_forms(items: &[(String, usize)]) -> String {
    if items.is_empty() {
        return "—".to_string();
    }
    items
        .iter()
        .map(|(tag, count)| format!("{tag}×{count}"))
        .collect::<Vec<_>>()
        .join(" ")
}
