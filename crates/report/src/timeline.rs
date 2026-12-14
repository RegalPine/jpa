//! 时间轴聚合报告的交付形态（**M3**，`jpa report timeline`）。
//!
//! 与其他渲染器同规矩：**只排版，不判定**。走势标签、Δ、可比性档全部在
//! `jpa-application::timeline_service` 里由 `jpa-analysis-memory::timeline` 算完，
//! 本层把它们排给人看。这里出现任何「于是可以认为……」都是开第二个真相。
//!
//! # 两份必写的披露
//!
//! 1. **排轴依据**（[`TimelineReport::ordering_basis`]）：读的人必须先知道
//!    轴是按文件头时刻排的还是按文件名排的——后者的顺序只是命名巧合。
//! 2. **输入回执**：K 份里读不出来的那份必须点名，不能静默少一份。
//!    时间轴上「少一个点」与「那个点没涨」在图上长得一模一样。
//!
//! 免责段放在所有表格之前：这一段的产物天生就是「序列」，而工具对单次快照
//! 的历史推断能力没有变化（POC-04 §7.6），把 K 份排起来也不构成趋势结论。

use serde::Serialize;

use crate::cpu::ReportFormat;
use crate::model::memory::ReachabilityTrendSection;
use crate::model::timeline::{TimelineReport, TrendRow};
use jpa_kernel::ExitCode;

/// JSON 报告外层信封。
#[derive(Debug, Serialize)]
struct Envelope<'a> {
    /// 文档类型标签
    kind: &'static str,
    /// 信封结构版本；字段增删才递增
    schema_version: u8,
    /// 产出本报告的 crate 版本
    analysis_version: &'static str,
    /// 生成时刻（epoch 毫秒）；`None` = 未注入时钟
    generated_at_unix_ms: Option<i64>,
    /// 结论三件套
    conclusion: Conclusion,
    /// 完整聚合产物
    #[serde(flatten)]
    report: &'a TimelineReport,
}

/// 结论段。判定不在本层比较字段，直接取 [`TimelineReport::exit_code`]。
#[derive(Debug, Serialize)]
struct Conclusion {
    /// 进程退出码数值
    code: i32,
    /// 退出码标签
    label: &'static str,
    /// 是否部分成功
    partial: bool,
}

/// 时间轴报告渲染入口（不持有状态，只做排版）。
#[derive(Debug, Clone, Copy)]
pub struct TimelineReportRenderer<'a> {
    report: &'a TimelineReport,
    /// 生成时刻；`None` 时 JSON 里也是 `null`，不拿假时间冒充
    generated_at_unix_ms: Option<i64>,
}

/// `Option<T>` 单元格：缺侧显示破折号，不显示 0 也不显示 N/A。
fn cell<T: std::fmt::Display>(value: Option<T>) -> String {
    value.map_or_else(|| "—".to_string(), |item| item.to_string())
}

/// 带方向的整数：正数显式带 `+`，`None` 表示只有单点读数、无从作差。
fn signed(value: Option<i64>) -> String {
    match value {
        Some(delta) if delta > 0 => format!("+{delta}"),
        Some(delta) => delta.to_string(),
        None => "—".to_string(),
    }
}

impl<'a> TimelineReportRenderer<'a> {
    /// 由聚合产物构造（默认不带时间戳，保证同输入同输出逐字节可复现）。
    #[must_use]
    pub const fn new(report: &'a TimelineReport) -> Self {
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
            kind: "jpa-timeline-report",
            // v2：`points[]` 加了锁侧四列（`lock_count` / `contention_records` /
            // `hotspot_locks` / `max_distinct_waiters`）。M3 首版把 `jpa-lock-report`
            // 当成“不入时间轴”的产物，拿不到锁趋势的下游只能自己拼，现在它占了
            // 与内存/线程同形的一类点（JPA-04-012 §5.4 声明的锁域输入）。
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
        out.push_str("# JPA 跨快照时间轴报告\n\n");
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
        out.push_str(&format!(
            "- 纳入份数：内存 {} 份 / 线程 {} 份 / 锁 {} 份\n",
            report.memory_count(),
            report.thread_count(),
            report.lock_input_count(),
        ));
        out.push_str(&format!(
            "- 排轴依据：**{}**\n",
            match report.ordering_basis {
                "HEADER_TIMESTAMP" => "HEADER_TIMESTAMP（各份文件头声明的采集时刻）",
                _ => "FILE_NAME（有输入缺采集时刻，退回按文件名排序）",
            }
        ));

        out.push_str("\n## 免责声明\n\n");
        out.push_str("- 时间轴只是把**各自独立分析过的产物**排在一起，每个数字都来自某一份输入 JSON 的同名字段；本层不重跑分析、不产生新观测。\n");
        out.push_str("- 走势标签（`MONOTONIC_*` / `FLUCTUATING` / `FLAT`）是**读数序列的形态描述**，不是结论：单调上升不等于「正在泄漏」，单调下降也不等于「已经修好」。\n");
        out.push_str("- 差分一律带方向（`delta_signed` = 末点 − 首点），不使用不含方向的措辞。\n");
        out.push_str("- 「某份里没有这项」显示为 —，**不显示 0**：没出现与降到零是两件事。\n");

        push_inputs(&mut out, report);
        push_points(&mut out, report);
        if let Some(trend) = &report.reachability {
            push_reachability(&mut out, trend);
        }
        if !report.class_trends.is_empty() {
            push_trends(&mut out, "类档走势", "类名", &report.class_trends);
        }
        if !report.candidate_trends.is_empty() {
            push_trends(
                &mut out,
                "候选匹配键走势",
                "启发式 / 类名 / 路径签名",
                &report.candidate_trends,
            );
        }

        if !report.notes.is_empty() {
            out.push_str("\n## 口径注意事项\n\n");
            for note in &report.notes {
                out.push_str(&format!("- {note}\n"));
            }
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

/// 输入回执表：读不出来的那份也要出现在这里。
fn push_inputs(out: &mut String, report: &TimelineReport) {
    out.push_str("\n## 输入回执\n\n");
    if report.inputs.is_empty() {
        out.push_str("- 没有收到任何输入。\n");
        return;
    }
    out.push_str("| # | 域 | 路径 | 纳入 | 说明 |\n| ---: | --- | --- | --- | --- |\n");
    for (index, input) in report.inputs.iter().enumerate() {
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} |\n",
            index + 1,
            input.domain,
            input.path,
            if input.ok { "是" } else { "否" },
            input.detail
        ));
    }
    let skipped = report.inputs.iter().filter(|input| !input.ok).count();
    if skipped > 0 {
        out.push_str(&format!(
            "\n> 有 {skipped} 份输入未纳入时间轴，上表已逐份说明缺了哪一项。\n"
        ));
    }
}

/// 逐份读数表。
fn push_points(out: &mut String, report: &TimelineReport) {
    out.push_str("\n## 逐份读数\n\n");
    if report.points.is_empty() {
        out.push_str("- 没有可排的读数。\n");
        return;
    }
    out.push_str("| # | 域 | 标签 | 采集时刻(ms) | 节点数 | 不可达节点 | 不可达‰ | 可达字节 | 直方图首档 | 首档 retained | 候选数 | 线程块 | 去重线程 | 锁把数 | 竞争条数 | 热点锁数 | 最挤一把的等待者 |\n");
    out.push_str("| ---: | --- | --- | ---: | ---: | ---: | ---: | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n");
    for (index, point) in report.points.iter().enumerate() {
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
            index + 1,
            point.domain,
            point.label,
            cell(point.captured_at_ms),
            cell(point.total_nodes),
            cell(point.unreachable_nodes),
            cell(point.unreachable_permille),
            cell(point.reachable_bytes),
            point.top_class.as_deref().unwrap_or("—"),
            cell(point.top_class_retained),
            cell(point.candidate_count),
            cell(point.thread_blocks),
            cell(point.distinct_threads),
            cell(point.lock_count),
            cell(point.contention_records),
            cell(point.hotspot_locks),
            cell(point.max_distinct_waiters),
        ));
    }
    out.push_str("\n> 「直方图首档」只是该份 Top-N 表的第 1 行类名，不代表它是最可疑的对象。\n");
    out.push_str(
        "> 锁侧四列分别是 `graph.lock_count`、`contention.records`、`contention.hotspots` 的行数\\
         与其中最挤一把的 `distinct_waiters`。「竞争条数」不区分获取阻塞与条件等待，\\
         切这一刀的是锁报告热点榜的「等待形态 / 含获取阻塞」两列（`jpa-lock-report` v2），\\
         时间轴不拿它重做一遍判定；榜为空时最后一列是 — 而不是 0。\n",
    );
}

/// 不可达占比走势（与内存报告 `### 不可达占比走势` 同一套字段名）。
fn push_reachability(out: &mut String, trend: &ReachabilityTrendSection) {
    out.push_str("\n## 不可达占比走势\n\n");
    out.push_str(&format!(
        "- 不可达节点数序列形态：**{}**；可达堆字节序列形态：**{}**\n\n",
        trend.unreachable_trend, trend.reachable_trend
    ));
    out.push_str("| 标签 | 节点数 | 不可达节点 | 不可达‰ | 可达字节 | Δ可达字节 |\n");
    out.push_str("| --- | ---: | ---: | ---: | ---: | ---: |\n");
    for row in &trend.points {
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} |\n",
            row.label,
            row.total_nodes,
            row.unreachable_nodes,
            cell(row.unreachable_permille),
            row.reachable_bytes,
            signed(row.reachable_delta_signed)
        ));
    }
    out.push_str("\n> 本表只报读数序列，不判断这一变化意味着什么。\n");
}

/// 走势表：主体 + 形态 + 带方向 Δ + 与逐份读数同长的序列。
fn push_trends(out: &mut String, section: &str, subject: &str, rows: &[TrendRow]) {
    let slots = rows.iter().map(|row| row.series.len()).max().unwrap_or(0);
    out.push_str(&format!("\n## {section}\n\n"));
    out.push('|');
    out.push_str(&format!(" {subject} | 走势 | Δ(末点−首点) |"));
    for slot in 1..=slots {
        out.push_str(&format!(" 份{slot} |"));
    }
    out.push('\n');
    out.push_str("| --- | --- | --- |");
    for _ in 0..slots {
        out.push_str(" ---: |");
    }
    out.push('\n');
    for row in rows {
        out.push_str(&format!(
            "| {} | {} | {} |",
            row.key,
            row.trend,
            signed(row.delta_signed)
        ));
        for value in &row.series {
            out.push_str(&format!(" {} |", cell(*value)));
        }
        out.push('\n');
    }
    out.push_str(&format!(
        "\n> 「份N」列与《逐份读数》表的第 N 行同一输入，不是时间间隔相等。{}\n",
        if rows.iter().any(|row| row.truncated_input) {
            "标 `truncated_input = true` 的行受 Top-N 截断影响：某一档在靠后那份里「没配上」可能只是掉出榜单，不是归零。"
        } else {
            "本表各行在所有输入里都配上了，无截断空档。"
        }
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(
        label: &str,
        captured: Option<u64>,
        unreachable: Option<u64>,
    ) -> crate::model::timeline::TimelinePoint {
        crate::model::timeline::TimelinePoint {
            source: format!("out/{label}.json"),
            domain: "MEMORY",
            captured_at_ms: captured,
            label: label.to_string(),
            total_nodes: Some(1000),
            unreachable_nodes: unreachable,
            unreachable_permille: unreachable.map(|value| (value * 1000 / 1000) as u32),
            reachable_bytes: Some(4096),
            top_class: Some("java.lang.String".to_string()),
            top_class_retained: Some(1024),
            candidate_count: Some(3),
            thread_blocks: None,
            distinct_threads: None,
            lock_count: None,
            contention_records: None,
            hotspot_locks: None,
            max_distinct_waiters: None,
        }
    }

    fn report() -> TimelineReport {
        TimelineReport {
            points: vec![
                point("a", Some(1_700_000_000_000), Some(860)),
                point("b", Some(1_700_000_060_000), Some(400)),
            ],
            reachability: None,
            class_trends: vec![TrendRow {
                key: "com.demo.Session".to_string(),
                series: vec![Some(120), Some(9_616)],
                trend: "MONOTONIC_INCREASING",
                delta_signed: Some(9_496),
                truncated_input: false,
            }],
            candidate_trends: vec![TrendRow {
                key: "RETAINED_PATH_DOMINATOR / com.demo.Session / abcdef".to_string(),
                series: vec![Some(5_000_000), Some(4_000_000)],
                trend: "MONOTONIC_DECREASING",
                delta_signed: Some(-1_000_000),
                truncated_input: true,
            }],
            ordering_basis: "HEADER_TIMESTAMP",
            inputs: vec![
                crate::model::timeline::InputReceipt {
                    path: "out/a.json".to_string(),
                    domain: "MEMORY",
                    ok: true,
                    detail: "已纳入".to_string(),
                },
                crate::model::timeline::InputReceipt {
                    path: "out/x.json".to_string(),
                    domain: "THREAD",
                    ok: false,
                    detail: "缺 thread 段，未纳入".to_string(),
                },
            ],
            notes: vec!["两份输入的 pid 未经校验".to_string()],
            exit_code: ExitCode::PartialSuccess,
        }
    }

    #[test]
    fn markdown_always_discloses_ordering_and_receipts() {
        let text = TimelineReportRenderer::new(&report()).markdown();
        assert!(text.contains("排轴依据：**HEADER_TIMESTAMP"));
        assert!(text.contains("## 输入回执"));
        // 读不出的那份必须被点名，不能被静默丢掉
        assert!(text.contains("out/x.json"));
        assert!(text.contains("未纳入"));
        assert!(text.contains("纳入份数：内存 2 份 / 线程 0 份 / 锁 0 份"));
        assert!(text.contains("exit_code = 17"));
    }

    #[test]
    fn missing_readings_render_as_dash_not_zero() {
        let mut item = report();
        item.points.push(crate::model::timeline::TimelinePoint {
            captured_at_ms: None,
            label: "c".to_string(),
            total_nodes: None,
            unreachable_nodes: None,
            unreachable_permille: None,
            reachable_bytes: None,
            top_class: None,
            top_class_retained: None,
            candidate_count: None,
            ..item.points[0].clone()
        });
        let text = TimelineReportRenderer::new(&item).markdown();
        let line = text
            .lines()
            .find(|line| line.contains("| 3 | MEMORY | c |"))
            .expect("第三行读数必须存在");
        assert!(!line.contains(" 0 | "), "缺读数不得排成 0：{line}");
        assert!(line.contains('—'));
    }

    #[test]
    fn trend_rows_keep_direction_and_truncation_disclosure() {
        let text = TimelineReportRenderer::new(&report()).markdown();
        assert!(text.contains("| com.demo.Session | MONOTONIC_INCREASING | +9496 |"));
        assert!(text.contains("| 120 | 9616 |") || text.contains("| 120 | 9616 |"));
        assert!(text.contains("MONOTONIC_DECREASING | -1000000"));
        assert!(text.contains("truncated_input = true"));
    }

    /// 真跑现场抽到的缺陷回归守卫：走势表的表头、分隔符、数据行列数曾不一致，
    /// markdown 直接塌成一段纯文本。**每张表的列数必须全行相等**。
    #[test]
    fn every_markdown_table_keeps_one_column_count() {
        let text = TimelineReportRenderer::new(&report()).markdown();
        let mut tables: Vec<Vec<usize>> = Vec::new();
        let mut current: Vec<usize> = Vec::new();
        for line in text.lines() {
            if line.starts_with('|') {
                current.push(line.matches('|').count());
            } else if !current.is_empty() {
                tables.push(std::mem::take(&mut current));
            }
        }
        if !current.is_empty() {
            tables.push(current);
        }
        assert!(
            tables.len() >= 4,
            "至少该有输入回执/逐份读数/走势四张表，实际 {}",
            tables.len()
        );
        for table in &tables {
            let width = table[0];
            assert!(
                width >= 2 && table.iter().all(|count| *count == width),
                "同一张表的列数不齐（markdown 会塌成纯文本）：{table:?}\n{text}"
            );
        }
    }

    #[test]
    fn json_envelope_flattens_report_fields() {
        let text = TimelineReportRenderer::new(&report()).json();
        let value: serde_json::Value = serde_json::from_str(&text).expect("JSON 可解析");
        assert_eq!(value["kind"], "jpa-timeline-report");
        assert_eq!(value["schema_version"], 2);
        assert_eq!(value["conclusion"]["code"], 17);
        // 域字段平铺在顶层，与其余报告的信封一致
        assert!(value["points"].is_array());
        assert_eq!(value["ordering_basis"], "HEADER_TIMESTAMP");
        assert!(value["inputs"]
            .as_array()
            .is_some_and(|rows| rows.len() == 2));
    }

    /// 锁侧四个读数要能在表里读出来，且不能反过来污染内存行的空档纪律。
    #[test]
    fn a_lock_point_shows_its_four_readings_and_the_other_domains_stay_blank() {
        let mut item = report();
        item.points.push(crate::model::timeline::TimelinePoint {
            source: "out/lock.json".to_string(),
            domain: "LOCK",
            captured_at_ms: None,
            label: "lock".to_string(),
            total_nodes: None,
            unreachable_nodes: None,
            unreachable_permille: None,
            reachable_bytes: None,
            top_class: None,
            top_class_retained: None,
            candidate_count: None,
            thread_blocks: None,
            distinct_threads: None,
            lock_count: Some(18),
            contention_records: Some(16),
            hotspot_locks: Some(8),
            max_distinct_waiters: Some(2),
        });
        let text = TimelineReportRenderer::new(&item).markdown();
        assert!(
            text.contains("纳入份数：内存 2 份 / 线程 0 份 / 锁 1 份"),
            "{text}"
        );
        // 背书只能指《逐份读数》那一张：输入回执表同样以 `| N | MEMORY |` 开头
        let board = &text[text.find("## 逐份读数").expect("读数表在")..];
        let line = board
            .lines()
            .find(|line| line.contains("| 3 | LOCK |"))
            .expect("锁点必须进逐份读数表");
        assert!(
            line.contains("| 18 | 16 | 8 | 2 |"),
            "锁侧四列没排出来：{line}"
        );
        // 内存行的锁列必须是 —，不能排成 0（没取数与取到 0 是两件事）
        let memory_line = board
            .lines()
            .find(|line| line.starts_with("| 1 | MEMORY |"))
            .expect("内存点");
        assert!(memory_line.ends_with("| — | — | — | — |"), "{memory_line}");
        assert!(
            text.contains("「竞争条数」不区分获取阻塞与条件等待"),
            "{text}"
        );
    }

    #[test]
    fn renderer_emits_no_conclusion_words() {
        const FORBIDDEN: [&str; 8] = [
            "确认死锁",
            "已死锁",
            "卡死",
            "导致了",
            "因为",
            "必然是",
            "可以断定",
            "根因是",
        ];
        let text = TimelineReportRenderer::new(&report()).render(ReportFormat::Markdown);
        for word in FORBIDDEN {
            assert!(!text.contains(word), "渲染结果含结论级禁词 {word}");
        }
    }
}
