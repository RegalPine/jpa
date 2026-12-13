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
use crate::model::memory::{MemoryAnalysisReport, ReferencePathSummary};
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
            "- 记录：{}（部分 {} / 未知 {} / issue {}）\n",
            report.parse.records,
            report.parse.partial_records,
            report.parse.unknown_records,
            report.parse.issues
        ));
        // 分解写成等式而不是括号列表（**D-395**）：旧文案只列五项，与 `heap_sub_records`
        // 加不起来，读者无从判断是「少了一类」还是「写错了」。八项相加必须等于总数。
        out.push_str(&format!(
            "- Heap 子记录：{} = Class {} + Instance {} + ObjArr {} + PrimArr {} + Root {} + LoadClass {} + 未建模 {} + 其他 {}\n",
            report.parse.heap_sub_records,
            report.parse.class_dumps,
            report.parse.instance_dumps,
            report.parse.object_arrays,
            report.parse.primitive_arrays,
            report.parse.gc_roots,
            report.parse.load_classes,
            report.parse.unmodeled_heap_records,
            report.parse.other_heap_records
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
        out.push_str("\n## 解析问题\n\n");
        if report.parse.issue_details.is_empty() {
            out.push_str("_（解析层未报任何问题）_\n");
        } else {
            out.push_str(
                "| # | 码 | 严重度 | 可恢复 | 说明 |\n| ---: | :--- | :--- | :--- | :--- |\n",
            );
            for (i, issue) in report.parse.issue_details.iter().enumerate() {
                out.push_str(&format!(
                    "| {} | {} | {} | {} | {} |\n",
                    i + 1,
                    issue.code,
                    issue.severity,
                    if issue.recoverable { "是" } else { "否" },
                    issue.message,
                ));
            }
        }
        out.push_str("\n## 类直方图 Top-N\n\n");
        if report.top_classes.is_empty() {
            out.push_str("_（无数据）_\n");
        } else {
            // 两列 retained 分开放（**D-384**）：`retained↑` 是逐节点支配子树相加、含嵌套
            // 重复计数；`by-idom` 按直接支配者归因、每个节点只计一次，才是可对账的那列。
            out.push_str("| # | class | class_idx | instances | shallow | retained↑ | by-idom |\n| ---: | :--- | ---: | ---: | ---: | ---: | ---: |\n");
            for (i, e) in report.top_classes.iter().enumerate() {
                out.push_str(&format!(
                    "| {} | {} | {} | {} | {} | {} | {} |\n",
                    i + 1,
                    // 未解析就写未解析，不拿 class_idx 冒充类名
                    e.class_name.as_deref().unwrap_or("(类名未解析)"),
                    e.class_idx,
                    e.instance_count,
                    e.shallow_sum,
                    e.retained_sum,
                    e.retained_by_idom,
                ));
            }
            out.push_str(
                "\n_retained↑ = 逐节点支配子树之和，同类节点互相支配时嵌套重复计数，只作上界读；\
                          by-idom = 按直接支配者所属类归因，每个节点的 shallow 只计一次，\
                          可与 shallow 列及可达堆合计对账。\n",
            );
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
            // 引用路径（WP-P5-006）：逐个大对象给出超级根→目标的最短路径。
            if report.big_objects.iter().any(|b| b.path.is_some()) {
                out.push_str("\n### 大对象引用路径\n\n");
                for b in &report.big_objects {
                    if let Some(path) = &b.path {
                        out.push_str(&format!(
                            "- obj_id = {}：{}\n",
                            b.obj_id,
                            Self::path_line(path)
                        ));
                    }
                }
            }
        }
        out.push_str("\n## 大集合候选 Top-N\n\n");
        if report.big_collections.is_empty() {
            out.push_str("_（无超过阈值的大集合候选）_\n");
        } else {
            out.push_str("| # | obj_id | kind | shallow | retained |\n| ---: | ---: | :--- | ---: | ---: |\n");
            for (i, c) in report.big_collections.iter().enumerate() {
                out.push_str(&format!(
                    "| {} | {} | {} | {} | {} |\n",
                    i + 1,
                    c.obj_id,
                    c.kind,
                    c.shallow,
                    c.retained,
                ));
            }
            out.push_str(
                "\n_shallow 为近似值，不等于集合元素数（真正 size 需读 array length / map size）。_\n",
            );
        }
        out.push_str("\n## ClassLoader 保留量\n\n");
        if report.classloader_retained.is_empty() {
            out.push_str(
                "_（本快照未判定出 ClassLoader 节点；判定依据与已知盲区见「口径注意事项」）_\n",
            );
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
                if let Some(path) = &c.path {
                    out.push_str(&format!("   - 引用路径：{}\n", Self::path_line(path)));
                }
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

    /// 把一条引用路径排成单行：`SUPER_ROOT → A@id → … → 目标@id（N 跳…）`。
    ///
    /// 不可达时不把空链当「干净」，而是显式写「不可达」（与 `nearest_path` 的
    /// `PathTermination::Unreachable` 同口径）。`alternate_shortest > 0` 必须标注「最短不唯一」。
    fn path_line(path: &ReferencePathSummary) -> String {
        if path.unreachable || path.hops.is_empty() {
            return format!(
                "不可达（目标 obj_id = {} 在当前 policy 下不在可达堆内）",
                path.target_obj_id
            );
        }
        let mut chain = path.hops[0].from_label.clone();
        for hop in &path.hops {
            chain.push_str(" → ");
            chain.push_str(&hop.to_label);
        }
        let mut suffix = format!("（{} 跳", path.length);
        if path.alternate_shortest > 0 {
            suffix.push_str(&format!("，最短不唯一: {} 备选", path.alternate_shortest));
        }
        suffix.push('）');
        format!("{chain}{suffix}")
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
        BigCollectionSummary, ClassHistogramSummary, DominatorSummary, GraphSummary,
        LeakCandidateSummary, ParseIssueSummary, ParseSummary, PathHopSummary,
        ReferencePathSummary,
    };
    use std::collections::BTreeMap;

    fn sample() -> MemoryAnalysisReport {
        MemoryAnalysisReport {
            file: "/tmp/x.hprof".into(),
            dataset_id: None,
            parse: ParseSummary {
                records: 10,
                partial_records: 0,
                issues: 1,
                issue_details: vec![ParseIssueSummary {
                    code: "INDEX_BUDGET_FORECAST".into(),
                    severity: "WARNING".into(),
                    message: "索引预算预警".into(),
                    recoverable: true,
                }],
                heap_sub_records: 8,
                class_dumps: 1,
                instance_dumps: 4,
                object_arrays: 1,
                primitive_arrays: 1,
                gc_roots: 1,
                load_classes: 0,
                unmodeled_heap_records: 0,
                other_heap_records: 0,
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
                class_name: Some("java.lang.String".into()),
                instance_count: 4,
                shallow_sum: 64,
                retained_sum: 100,
                // 夹具里给一个不超过 shallow 的归因值，让「可对账列」的渲染本身可验
                retained_by_idom: 64,
            }],
            big_objects: Vec::new(),
            big_collections: Vec::new(),
            classloader_retained: Vec::new(),
            leak_candidates: vec![LeakCandidateSummary {
                heuristic: "H1_DOMINATOR_CONCENTRATION".into(),
                confidence: "MEDIUM".into(),
                obj_id: 42,
                retained_bytes: 1_000_000,
                reason: "单节点 retained 占比 ≥ 30%".into(),
                disproof: "也可能是合法缓存".into(),
                path: None,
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
        assert_eq!(value["schema_version"], 2);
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
    fn histogram_locks_class_name_and_both_retained_calibers() {
        // **D-386**：直方图必须出类名，只有 class_idx 数字等于没有类维度。
        // **D-384**：两列 retained 必须同时出并标注口径，只出 `retained_sum` 会被
        // 读者当成「这类占了多少堆」，而它是嵌套重复计数后的上界。
        let r = sample();
        let text = MemoryReport::new(&r).markdown();
        assert!(text.contains("java.lang.String"), "类名列必须渲染：{text}");
        assert!(text.contains("by-idom"), "可对账列的表头必须存在");
        assert!(text.contains("嵌套重复计数"), "上界口径必须随表披露");
        // 夹具值：retained_sum=100（上界）、retained_by_idom=64（可对账）
        assert!(text.contains("| 100 | 64 |"), "两列必须各出各的数：{text}");
    }

    #[test]
    fn markdown_renders_reconcilable_heap_equation_and_issue_details() {
        // **D-395**：分解必须是等式（八项相加等于总数），且解析问题明细要渲染出来。
        let r = sample();
        let text = MemoryReport::new(&r).markdown();
        assert!(text.contains("= Class 1 + Instance 4"), "{text}");
        assert!(
            text.contains("+ LoadClass 0 + 未建模 0 + 其他 0"),
            "八项分解必须完整：{text}"
        );
        assert!(text.contains("## 解析问题"), "{text}");
        assert!(text.contains("INDEX_BUDGET_FORECAST"), "{text}");
        assert!(text.contains("| WARNING |"), "{text}");
    }

    #[test]
    fn classloader_empty_state_does_not_claim_there_are_no_loaders() {
        let r = sample();
        let text = MemoryReport::new(&r).markdown();
        assert!(text.contains("未判定出 ClassLoader 节点"), "{text}");
        assert!(
            !text.contains("无 ClassLoader 记录"),
            "空态文案不得把「本层没判定」说成「快照里没有」：{text}"
        );
    }

    #[test]
    fn reference_paths_and_big_collections_render() {
        // WP-P5-006 接线后，引用路径与大集合候选必须同时进 Markdown。
        let mut r = sample();
        r.big_collections = vec![BigCollectionSummary {
            idx: 7,
            obj_id: 99,
            shallow: 2_000_000,
            retained: 2_000_000,
            kind: "ARRAY".into(),
        }];
        r.leak_candidates[0].path = Some(ReferencePathSummary {
            target_obj_id: 42,
            length: 2,
            terminated: "ReachedTarget".into(),
            unreachable: false,
            alternate_shortest: 1,
            hops: vec![
                PathHopSummary {
                    from_label: "SUPER_ROOT".into(),
                    to_label: "java.lang.Thread@7".into(),
                    strength: "STRONG".into(),
                    root_kind: Some("ThreadObject".into()),
                },
                PathHopSummary {
                    from_label: "java.lang.Thread@7".into(),
                    to_label: "com.acme.Cache@42".into(),
                    strength: "STRONG".into(),
                    root_kind: None,
                },
            ],
        });
        let text = MemoryReport::new(&r).markdown();
        assert!(text.contains("## 大集合候选 Top-N"), "{text}");
        assert!(
            text.contains("不等于集合元素数"),
            "大集合口径必须随表披露：{text}"
        );
        assert!(text.contains("引用路径"), "{text}");
        assert!(
            text.contains("SUPER_ROOT → java.lang.Thread@7 → com.acme.Cache@42"),
            "路径链必须逐跳渲染：{text}"
        );
        assert!(
            text.contains("最短不唯一: 1"),
            "alternate_shortest 必须标注：{text}"
        );
    }

    #[test]
    fn unreachable_reference_path_is_disclosed_not_hidden() {
        // 不可达不得渲染成空链「干净」，而要显式写「不可达」。
        let mut r = sample();
        r.leak_candidates[0].path = Some(ReferencePathSummary {
            target_obj_id: 42,
            length: 0,
            terminated: "Unreachable".into(),
            unreachable: true,
            alternate_shortest: 0,
            hops: Vec::new(),
        });
        let text = MemoryReport::new(&r).markdown();
        assert!(text.contains("不可达（目标 obj_id = 42"), "{text}");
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
