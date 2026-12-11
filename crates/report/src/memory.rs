//! 内存分析报告的最小交付形态（P5 计划 §Stage 7.2）。
//!
//! 与 [`crate::report::cpu`] 同范式：JSON 与 Markdown 共享同一份
//! [`MemoryAnalysisReport`]，**不可能**出现「JSON 里有候选而 Markdown 里没有」
//! 这类分叉。Markdown 只是把同一批字段排给人看。
//!
//! # 四件必交付的内容（P5 计划 §Stage 7.2）
//!
//! | 要求 | 落点 | 为什么必须在报告里 |
//! | --- | --- | --- |
//! | 快照不证历史（POC-04 §7.6） | `## 免责声明` 首行 | 内存分析最容易被误读为时间序列结论 |
//! | 只出候选不出「泄漏」结论（P5 Stage 5.3） | `## 免责声明` 次行 + `## 泄漏候选` 段头 | 文案级红线，任何出口都必须披露 |
//! | 引用强度分布（JPA-02-004 §4.3） | `## 引用强度分布` | ReachabilityPolicy 的实际生效证据 |
//! | 口径 caveat（`MemoryAnalysisReport.caveats`） | `## 口径注意事项` | 与 cpu 报告同规矩——转引 service 侧文本 |

use serde::Serialize;

use crate::cpu::ReportFormat;
use crate::model::memory::MemoryAnalysisReport;
use jpa_kernel::ExitCode;

/// JSON 报告的外层信封（结构仿 [`crate::report::cpu::CpuReport`]）。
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
    /// 完整分析产物
    #[serde(flatten)]
    report: &'a MemoryAnalysisReport,
}

/// 结论段。判定不在本层比较字段，直接取 [`MemoryAnalysisReport::exit_code`]。
#[derive(Debug, Serialize)]
struct Conclusion {
    /// 进程退出码数值（JPA-06-002 §23.1 的 0..=18）
    code: i32,
    /// 退出码标签（与 code 一一对应）
    label: &'static str,
    /// 是否部分成功
    partial: bool,
}

/// 一份内存报告的渲染入口（不持有状态，只做排版）。
#[derive(Debug, Clone, Copy)]
pub struct MemoryReport<'a> {
    report: &'a MemoryAnalysisReport,
    /// 生成时刻；`None` 时 JSON 里也是 `null`，不拿假时间冒充
    generated_at_unix_ms: Option<i64>,
}

impl<'a> MemoryReport<'a> {
    /// 由分析产物构造（默认不带时间戳，保证同输入同输出逐字节可复现）。
    #[must_use]
    pub const fn new(report: &'a MemoryAnalysisReport) -> Self {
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
            kind: "jpa-memory-report",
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
        let mut out = String::new();
        out.push_str("# JPA 内存分析报告\n\n");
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
        out.push_str(&format!("- 输入文件：`{}`\n", report.file));
        if let Some(id) = report.dataset_id {
            out.push_str(&format!("- 数据集：`{id}`\n"));
        }
        out.push_str("\n## 免责声明\n\n");
        out.push_str("- **本记录是堆快照的静态视图**，不能证明历史分配次数、泄漏时间序列与调用栈（POC-04 §7.6）。\n");
        out.push_str(
            "- 只出 **LeakCandidate**，不出「内存泄漏」结论（P5 计划 Stage 5.3 硬纪律）。\n",
        );
        out.push_str("\n## 摘要\n\n");
        out.push_str("### 解析阶段\n\n");
        out.push_str(&format!(
            "- 记录：{}（部分 {} / 未知 {}）\n",
            report.parse.records, report.parse.partial_records, report.parse.unknown_records
        ));
        out.push_str(&format!(
            "- Heap 子记录：{}（Class {} / Instance {} / ObjArr {} / PrimArr {} / Root {}）\n",
            report.parse.heap_sub_records,
            report.parse.class_dumps,
            report.parse.instance_dumps,
            report.parse.object_arrays,
            report.parse.primitive_arrays,
            report.parse.gc_roots
        ));
        if let Some(limit) = &report.parse.confidence_limit {
            out.push_str(&format!("- 置信度降级：{limit}\n"));
        }
        out.push_str("\n### 图与支配树\n\n");
        out.push_str(&format!(
            "- 节点 {} / 边 {} / 根 {}（策略 {}，验收 {:?}）\n",
            report.graph.node_count,
            report.graph.edge_count,
            report.graph.root_count,
            report.graph.policy,
            report.graph.verdict,
        ));
        out.push_str(&format!(
            "- 可达 {} / 不可达 {} / 悬挂边 {}（super-root retained = {} 字节，不含数组根 = {}）\n",
            report.dominator.reachable_nodes,
            report.dominator.unreachable_nodes,
            report.dominator.dangling_edges,
            report.dominator.super_root_retained,
            report.dominator.retained_excl_arrays_root,
        ));
        out.push_str("\n## 类直方图 Top-N\n\n");
        if report.top_classes.is_empty() {
            out.push_str("_（无数据）_\n");
        } else {
            out.push_str("| # | class_idx | instances | shallow | retained |\n| ---: | ---: | ---: | ---: | ---: |\n");
            for (i, e) in report.top_classes.iter().enumerate() {
                out.push_str(&format!(
                    "| {} | {} | {} | {} | {} |\n",
                    i + 1,
                    e.class_idx,
                    e.instance_count,
                    e.shallow_sum,
                    e.retained_sum,
                ));
            }
        }
        out.push_str("\n## 大对象 Top-N\n\n");
        if report.big_objects.is_empty() {
            out.push_str("_（无超过阈值的大对象）_\n");
        } else {
            out.push_str("| # | obj_id | kind | shallow | retained |\n| ---: | ---: | :--- | ---: | ---: |\n");
            for (i, b) in report.big_objects.iter().enumerate() {
                out.push_str(&format!(
                    "| {} | {} | {} | {} | {} |\n",
                    i + 1,
                    b.obj_id,
                    b.kind,
                    b.shallow,
                    b.retained,
                ));
            }
        }
        out.push_str("\n## ClassLoader 保留量\n\n");
        if report.classloader_retained.is_empty() {
            out.push_str("_（无 ClassLoader 记录）_\n");
        } else {
            out.push_str(
                "| # | obj_id | loaded_classes | retained |\n| ---: | ---: | ---: | ---: |\n",
            );
            for (i, c) in report.classloader_retained.iter().enumerate() {
                out.push_str(&format!(
                    "| {} | {} | {} | {} |\n",
                    i + 1,
                    c.obj_id,
                    c.loaded_classes,
                    c.retained,
                ));
            }
        }
        out.push_str("\n## 泄漏候选\n\n");
        if report.leak_candidates.is_empty() {
            out.push_str("_（未触发任何启发式）_\n");
        } else {
            for (i, c) in report.leak_candidates.iter().enumerate() {
                out.push_str(&format!(
                    "{}. [{} / {}] obj_id = {} retained = {} 字节\n",
                    i + 1,
                    c.heuristic,
                    c.confidence,
                    c.obj_id,
                    c.retained_bytes,
                ));
                out.push_str(&format!("   - 依据：{}\n", c.reason));
                out.push_str(&format!("   - 反证：{}\n", c.disproof));
            }
        }
        out.push_str("\n## 引用强度分布\n\n");
        out.push_str("| 强度 | 边数 |\n| :--- | ---: |\n");
        for (k, v) in &report.strength_counts {
            out.push_str(&format!("| {k} | {v} |\n"));
        }
        out.push_str("\n## 口径注意事项\n\n");
        for c in &report.caveats {
            out.push_str(&format!("- {c}\n"));
        }
        out
    }

    /// 结论段：判定不在本层比较字段，直接取 `exit_code`。
    fn conclusion(&self) -> Conclusion {
        let code = self.report.exit_code;
        Conclusion {
            code: code.as_i32(),
            label: code.label(),
            partial: code == ExitCode::PartialSuccess,
        }
    }
}

#[cfg(test)]
mod tests {
    // C10 / D-338：本文件的顶层 use 就是渲染器的口径面（DTO 走
    // `crate::model::<域>`），用例继承它才等于「测的是同一个出口」。
    use super::*;
    use crate::model::memory::{
        ClassHistogramSummary, DominatorSummary, GraphSummary, LeakCandidateSummary, ParseSummary,
    };
    use std::collections::BTreeMap;

    fn sample() -> MemoryAnalysisReport {
        MemoryAnalysisReport {
            file: "/tmp/x.hprof".into(),
            dataset_id: None,
            parse: ParseSummary {
                records: 10,
                partial_records: 0,
                issues: 0,
                heap_sub_records: 8,
                class_dumps: 1,
                instance_dumps: 4,
                object_arrays: 1,
                primitive_arrays: 1,
                gc_roots: 1,
                unknown_records: 0,
                confidence_limit: None,
            },
            graph: GraphSummary {
                node_count: 5,
                edge_count: 3,
                root_count: 1,
                policy: "StrongOnly".into(),
                verdict: "Accepted".into(),
            },
            dominator: DominatorSummary {
                reachable_nodes: 5,
                unreachable_nodes: 0,
                dangling_edges: 0,
                super_root_retained: 128,
                retained_excl_arrays_root: 96,
                verdict: "Accepted".into(),
            },
            top_classes: vec![ClassHistogramSummary {
                class_idx: 1,
                instance_count: 4,
                shallow_sum: 64,
                retained_sum: 100,
            }],
            big_objects: Vec::new(),
            classloader_retained: Vec::new(),
            leak_candidates: vec![LeakCandidateSummary {
                heuristic: "H1_DOMINATOR_CONCENTRATION".into(),
                confidence: "MEDIUM".into(),
                obj_id: 42,
                retained_bytes: 1_000_000,
                reason: "单节点 retained 占比 ≥ 30%".into(),
                disproof: "也可能是合法缓存".into(),
            }],
            strength_counts: BTreeMap::from([("STRONG".to_string(), 3u64)]),
            caveats: vec!["测试 caveat".into()],
            exit_code: ExitCode::Success,
        }
    }

    #[test]
    fn json_envelope_carries_kind_and_schema() {
        let r = sample();
        let text = MemoryReport::new(&r).json();
        let value: serde_json::Value = serde_json::from_str(&text).expect("合法 JSON");
        assert_eq!(value["kind"], "jpa-memory-report");
        assert_eq!(value["schema_version"], 1);
        assert_eq!(value["conclusion"]["code"], 0);
        assert_eq!(value["conclusion"]["label"], "SUCCESS");
        // 泄漏候选必须完整进 JSON——不能只在 Markdown 里出。
        assert_eq!(value["leak_candidates"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn markdown_has_disclaimer_before_any_numbers() {
        let r = sample();
        let text = MemoryReport::new(&r).markdown();
        let disclaimer = text.find("## 免责声明").expect("免责声明段存在");
        let summary = text.find("## 摘要").expect("摘要段存在");
        assert!(disclaimer < summary, "免责声明必须在数字之前");
        assert!(text.contains("堆快照的静态视图"));
        assert!(text.contains("LeakCandidate"));
        // 红线双保险：候选文案不得越线。
        assert!(!text.contains("已确认内存泄漏"));
    }

    #[test]
    fn exit_code_two_maps_to_general_failure() {
        let mut r = sample();
        r.exit_code = ExitCode::GeneralFailure;
        let text = MemoryReport::new(&r).json();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["conclusion"]["code"], 1);
        assert_eq!(value["conclusion"]["label"], "GENERAL_FAILURE");
        assert_eq!(value["conclusion"]["partial"], false);
    }
}
