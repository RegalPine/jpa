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
//! | 引用强度分布（JPA-02-004 §7.3） | `## 引用强度分布` | ReachabilityPolicy 的实际生效证据 |
//! | 口径 caveat（`MemoryAnalysisReport.caveats`） | `## 口径注意事项` | 与 cpu 报告同规矩——转引 service 侧文本 |

use serde::Serialize;

use crate::cpu::ReportFormat;
use crate::model::memory::{MemoryAnalysisReport, ReferencePathSummary};
use jpa_analysis_memory::singleton::{RuleSource, KNOWN_SINGLETON_CLASSES};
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
            // v4：新增 `header_timestamp_ms` 与 `cross_dump` 段（**M3**）；两者都是
            // `skip_serializing_if = Option::is_none`，单次快照的输出体不变，
            // 但字段集合确实扩了一轮，号必须升。
            // v5：新增 `singleton_observations`（**M4**），同样 `skip_serializing_if`；
            // 升号只因为字段集合又扩了一轮，不因为单次快照的 JSON 变了。
            // v6：新增 `singleton_rules_extra`（同样 `skip`）与观察行的 `source` /
            // `overridden_builtin_max` 两列（**M4 跨项目化**）。前两个受 skip 控制，
            // 未开旋钮的报告输出体不变；但 `source` 是无条件新增的键——只要咨询段
            // 有观察，JSON 就多一行。这是有意的字段集合扩，不拿「逐字节不变」兜底。
            // v7：新增 `top_classes_by_shallow`（浅堆口径的第二榜）。字段集合又扩了一轮，
            // 但它不是装饰：只出 retained 榜的报告会系统性漏掉小对象风暴。
            schema_version: 7,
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
        if let Some(ms) = report.header_timestamp_ms {
            // 本层不依赖 application，拿不到 ISO 渲染器；这里只给文件头原值，
            // 人读侧要 ISO 就走 `jpa data inspect` 的 `header_timestamp_iso`。
            out.push_str(&format!("- 采集时刻：{ms}（HPROF 文件头 epoch ms）\n"));
        }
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
        // 浅堆榜：与上面的 retained 榜同源（同一批桶、另一根排序键），不是另一份数据。
        // 单独成段是因为它专门接住「个数刺眼、单个很小」那一类——retained 榜永远
        // 不会把它们送进来（D-384 的两列都不能回答「谁把浅堆吃掉了」）。
        out.push_str("\n## 类浅堆 Top-N（按 shallow 重排，小对象风暴出口）\n\n");
        if report.top_classes_by_shallow.is_empty() {
            out.push_str("_（本轮未产出浅堆榜：类桶为空）_\n");
        } else {
            out.push_str("| # | class | instances | shallow | by-idom |\n| ---: | :--- | ---: | ---: | ---: |\n");
            for (i, e) in report.top_classes_by_shallow.iter().enumerate() {
                out.push_str(&format!(
                    "| {} | {} | {} | {} | {} |\n",
                    i + 1,
                    e.class_name.as_deref().unwrap_or("(类名未解析)"),
                    e.instance_count,
                    e.shallow_sum,
                    e.retained_by_idom,
                ));
            }
            out.push_str(
                "\n_本榜的排序键是 shallow（该类实例自身的字节合计），不看 instances 会低估小对象；\
                  两榜同属一份全量桶，只是换了一根键，因此同一档的数字可直接对读。\n",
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
                "| # | loader_class | obj_id | loaded_classes | retained |\n| ---: | --- | ---: | ---: | ---: |\n",
            );
            for (i, c) in report.classloader_retained.iter().enumerate() {
                out.push_str(&format!(
                    "| {} | {} | {} | {} | {} |\n",
                    i + 1,
                    c.loader_class.as_deref().unwrap_or("(未解析)"),
                    c.obj_id,
                    c.loaded_classes,
                    c.retained,
                ));
            }
        }
        out.push_str("\n## 单例类实例数观察\n\n");
        if !report.singleton_rules_extra.is_empty() {
            // 行后必须空一行：下一行不是表格就是斜体段落，紧挨着列表项就会被
            // 吞成该列表项的续行（CommonMark 懒惰续行），表格直接不成立。
            out.push_str(&format!(
                "- 补充规则：{}\n\n",
                report.singleton_rules_extra.join(", ")
            ));
        }
        if report.singleton_observations.is_empty() {
            out.push_str(&format!(
                "_（本轮对照内置 {builtin} 条单例规则{scope}，表内的类均未超过期望上限；\
                 本项只对照这张表，表外的类一律沉默——未列出不等于实例数正常。）_\n",
                builtin = KNOWN_SINGLETON_CLASSES.len(),
                scope = if report.singleton_rules_extra.is_empty() {
                    String::new()
                } else {
                    format!(" + 调用方补充 {} 条", report.singleton_rules_extra.len())
                },
            ));
        } else {
            out.push_str(
                "| # | class_name | instance_count | expected_max | 来源 | 依据 |\n| ---: | --- | ---: | ---: | --- | --- |\n",
            );
            for (i, o) in report.singleton_observations.iter().enumerate() {
                out.push_str(&format!(
                    "| {} | `{}` | {} | {} | {} | {} |\n",
                    i + 1,
                    o.class_name,
                    o.instance_count,
                    o.expected_max,
                    // 来源只回答“上限是谁定的”，不带任何判定语气。
                    match (o.source, o.overridden_builtin_max) {
                        (RuleSource::Builtin, _) => "内置".to_string(),
                        (RuleSource::User, _) => "补充".to_string(),
                        (RuleSource::UserOverride, Some(builtin)) => {
                            format!("补充（覆盖内置 {builtin}）")
                        }
                        (RuleSource::UserOverride, None) => "补充（覆盖内置）".to_string(),
                    },
                    o.rationale,
                ));
            }
            // 措辞纪律（M4）：只陈述「与常见单例约定不符」，不写成因、更不写结论。
            out.push_str(
                "\n_本节是咨询性对照：它不进下面的泄漏候选，也不参与任何启发式判定；\"\
                 超过上限只说明与该类的常见单例约定不符，可能是重复初始化，也可能是\"\
                 多个 ClassLoader 各加载一份，需结合加载次数与配置自行判断。_\n",
            );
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
                if let Some(trend) = c.cross_dump_trend {
                    out.push_str(&format!("   - 跨 dump 走势：{trend}\n"));
                }
            }
        }
        if let Some(cross) = &report.cross_dump {
            out.push_str("\n## 跨 dump 对比\n\n");
            out.push_str(&format!(
                "- 基线侧：`{}`；对比侧：`{}`\n",
                cross.baseline_label, cross.current_label
            ));
            out.push_str(&format!("- 可比性档：`{}`\n", cross.comparability));
            if cross.swapped {
                out.push_str(
                    "- ❗ 基线侧的文件头时刻反而不早于对比侧：两侧标签按入参顺序给，未换序。\n",
                );
            }
            out.push_str(&format!("- {}\n", cross.note));
            out.push_str("\n### 类直方图差分\n\n");
            out.push_str(&format!(
                "- 档数：基线 {} / 对比 {}；两侧都有 {}，只在基线 {}，只在对比 {}\n",
                cross.histogram.baseline_class_count,
                cross.histogram.current_class_count,
                cross.histogram.both_count,
                cross.histogram.baseline_only_count,
                cross.histogram.current_only_count
            ));
            if cross.histogram.rows.is_empty() {
                out.push_str("\n_（两侧类名一个都没对上）_\n");
            } else {
                out.push_str("\n| # | class | 基线实例 | 对比实例 | Δ实例 | 基线 retained | 对比 retained | Δretained | 存在性 |\n| ---: | :--- | ---: | ---: | ---: | ---: | ---: | ---: | :--- |\n");
                for (i, row) in cross.histogram.rows.iter().enumerate() {
                    out.push_str(&format!(
                        "| {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
                        i + 1,
                        row.class_name,
                        row.baseline_instance_count
                            .map_or("—".into(), |v| v.to_string()),
                        row.current_instance_count
                            .map_or("—".into(), |v| v.to_string()),
                        row.instance_count_delta_signed,
                        row.baseline_retained_bytes
                            .map_or("—".into(), |v| v.to_string()),
                        row.current_retained_bytes
                            .map_or("—".into(), |v| v.to_string()),
                        row.retained_delta_signed,
                        row.presence,
                    ));
                }
                if cross.histogram.truncated_rows > 0 {
                    out.push_str(&format!(
                        "\n_上表按 |Δretained| 降序截取，另有 {} 档未列出。_\n",
                        cross.histogram.truncated_rows
                    ));
                }
            }
            out.push_str("\n### 候选配对\n\n");
            if cross.candidates.is_empty() {
                out.push_str("_（两侧候选没配对上一个匹配键）_\n");
            } else {
                out.push_str("| # | heuristic | class | 路径签名 | 基线 retained | 对比 retained | Δretained | 存在性 |\n| ---: | :--- | :--- | :--- | ---: | ---: | ---: | :--- |\n");
                for (i, row) in cross.candidates.iter().enumerate() {
                    out.push_str(&format!(
                        "| {} | {} | {} | `{}` | {} | {} | {} | {} |\n",
                        i + 1,
                        row.heuristic,
                        row.class_name.as_deref().unwrap_or("(类名未解析)"),
                        row.root_path_signature,
                        row.baseline_retained_bytes
                            .map_or("—".into(), |v| v.to_string()),
                        row.current_retained_bytes
                            .map_or("—".into(), |v| v.to_string()),
                        row.retained_delta_signed,
                        row.presence,
                    ));
                }
            }
            if let Some(trend) = &cross.reachability {
                out.push_str("\n### 不可达占比走势\n\n");
                out.push_str("| # | 快照 | 节点总数 | 不可达 | 占比‰ | 可达堆字节 | Δ可达堆 |\n| ---: | :--- | ---: | ---: | ---: | ---: | ---: |\n");
                for (i, point) in trend.points.iter().enumerate() {
                    out.push_str(&format!(
                        "| {} | {} | {} | {} | {} | {} | {} |\n",
                        i + 1,
                        point.label,
                        point.total_nodes,
                        point.unreachable_nodes,
                        point
                            .unreachable_permille
                            .map_or("—".into(), |v| v.to_string()),
                        point.reachable_bytes,
                        point
                            .reachable_delta_signed
                            .map_or("—".into(), |v| v.to_string()),
                    ));
                }
                out.push_str(&format!(
                    "\n_不可达节点数：{}；可达堆字节：{}。本表只报读数序列，不判断这一变化意味着什么。_\n",
                    trend.unreachable_trend, trend.reachable_trend
                ));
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
        BigCollectionSummary, ClassHistogramSummary, CrossDumpSection, DominatorSummary,
        GraphSummary, LeakCandidateSummary, ParseIssueSummary, ParseSummary, PathHopSummary,
        ReferencePathSummary,
    };
    use jpa_analysis_memory::singleton::{RuleSource, SingletonObservation};
    use jpa_analysis_memory::timeline::{self, CandidateSample, HistogramSample, MemorySnapshot};
    use std::collections::BTreeMap;

    fn sample() -> MemoryAnalysisReport {
        MemoryAnalysisReport {
            file: "/tmp/x.hprof".into(),
            dataset_id: None,
            header_timestamp_ms: None,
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
            // 浅堆榜刻意给一个不在 retained 榜上的档：小对象风暴的唯一痕迹就是
            // 「instances / shallow 很大而 retained 很小」，拿同一行填两榜等于
            // 本段渲染从未被验证过。
            top_classes_by_shallow: vec![ClassHistogramSummary {
                class_idx: 2,
                class_name: Some("java.lang.Integer".into()),
                instance_count: 900,
                shallow_sum: 14_400,
                retained_sum: 14_400,
                retained_by_idom: 14_400,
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
                cross_dump_trend: None,
            }],
            singleton_observations: Vec::new(),
            singleton_rules_extra: Vec::new(),
            cross_dump: None,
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
        assert_eq!(value["schema_version"], 7);
        assert_eq!(value["conclusion"]["code"], 0);
        assert_eq!(value["conclusion"]["label"], "SUCCESS");
        // 泄漏候选必须完整进 JSON——不能只在 Markdown 里出。
        assert_eq!(value["leak_candidates"].as_array().unwrap().len(), 1);
    }

    /// 浅堆榜必须是一段独立的出口：只出 retained 榜的报告会把小对象风暴整段吞掉。
    #[test]
    fn the_shallow_ranking_is_a_separate_outlet_from_the_retained_one() {
        let r = sample();
        let text = MemoryReport::new(&r).markdown();
        assert!(text.contains("## 类浅堆 Top-N"), "{text}");
        assert!(
            text.contains("java.lang.Integer"),
            "浅堆榜的行必须真被渲染：{text}"
        );
        let json: serde_json::Value =
            serde_json::from_str(&MemoryReport::new(&r).json()).expect("合法 JSON");
        assert_eq!(json["top_classes"][0]["class_name"], "java.lang.String");
        assert_eq!(
            json["top_classes_by_shallow"][0]["class_name"], "java.lang.Integer",
            "两榜是同一批桶的两根排序键，不得互相覆盖"
        );

        // 空榜不进 JSON（与 `singleton_observations` 同一套 skip 纪律）。
        let mut empty = r.clone();
        empty.top_classes_by_shallow.clear();
        let value: serde_json::Value =
            serde_json::from_str(&MemoryReport::new(&empty).json()).expect("合法 JSON");
        assert!(
            value.get("top_classes_by_shallow").is_none(),
            "空榜不得往 JSON 里添空数组"
        );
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

    /// 单次快照必须 **看不到** 跨 dump 的东西（M3 的红线）。
    ///
    /// 新字段都带 `skip_serializing_if = Option::is_none`，所以「没跑基线」时的
    /// JSON 与 Markdown 必须与 M3 之前逐字节同形；一旦缺省成「两份没差异」的空段，
    /// 读者就会把「没比」读成「比过且干净」。
    #[test]
    fn a_single_snapshot_carries_no_cross_dump_section_at_all() {
        let r = sample();
        let json = MemoryReport::new(&r).json();
        assert!(!json.contains("cross_dump"), "单次快照不该出现该键：{json}");
        assert!(!json.contains("header_timestamp_ms"), "{json}");
        let text = MemoryReport::new(&r).markdown();
        assert!(!text.contains("## 跨 dump 对比"), "{text}");
    }

    fn histo<'a>(name: &'a str, count: u64, retained: u64) -> HistogramSample<'a> {
        HistogramSample {
            class_name: name,
            instance_count: count,
            shallow_bytes: count * 16,
            retained_bytes: retained,
        }
    }

    fn cand<'a>(
        heuristic: &'a str,
        name: &'a str,
        path: Vec<&'a str>,
        retained: u64,
    ) -> CandidateSample<'a> {
        CandidateSample {
            heuristic,
            class_name: Some(name),
            root_path_classes: path,
            retained_bytes: retained,
            instance_count: 1,
        }
    }

    #[test]
    fn cross_dump_section_renders_direction_without_concluding() {
        let baseline = MemorySnapshot {
            label: "before.hprof".into(),
            captured_at_ms: Some(1_700_000_000_000),
            histogram: vec![
                histo("com/x/Session", 10, 1_000),
                histo("com/x/Gone", 3, 30),
            ],
            candidates: vec![cand(
                "DominatedRetained",
                "com/x/Session",
                vec!["SUPER_ROOT", "com/x/Holder"],
                900,
            )],
            reachability: Some(timeline::ReachabilitySample {
                label: "before.hprof",
                total_nodes: 100,
                unreachable_nodes: 86,
                reachable_bytes: 4_000,
            }),
            comparability: jpa_domain::profile::ComparabilityVerdict::ComparableWithWarning,
        };
        let current = MemorySnapshot {
            label: "after.hprof".into(),
            captured_at_ms: Some(1_700_000_060_000),
            histogram: vec![histo("com/x/Session", 9_616, 961_600)],
            candidates: vec![cand(
                "DominatedRetained",
                "com/x/Session",
                vec!["SUPER_ROOT", "com/x/Holder"],
                12_000,
            )],
            reachability: Some(timeline::ReachabilitySample {
                label: "after.hprof",
                total_nodes: 120,
                unreachable_nodes: 40,
                reachable_bytes: 5_000,
            }),
            comparability: jpa_domain::profile::ComparabilityVerdict::ComparableWithWarning,
        };
        let diff = timeline::diff_snapshots(&baseline, &current);
        let trend = timeline::reachability_trend(
            baseline
                .reachability
                .iter()
                .chain(current.reachability.iter())
                .copied()
                .collect::<Vec<_>>()
                .as_slice(),
        );
        let mut r = sample();
        r.header_timestamp_ms = current.captured_at_ms;
        r.cross_dump = Some(CrossDumpSection::new(&diff, Some(&trend)));
        r.leak_candidates[0].cross_dump_trend = Some("MONOTONIC_INCREASING");

        let text = MemoryReport::new(&r).markdown();
        assert!(text.contains("## 跨 dump 对比"), "{text}");
        assert!(text.contains("before.hprof"), "{text}");
        assert!(
            text.contains("NORMALIZATION_REQUIRED") || text.contains("COMPARABLE_WITH_WARNING"),
            "{text}"
        );
        // 方向必须写进表头而不是靠列序暗示
        assert!(text.contains("Δretained"), "{text}");
        assert!(
            text.contains("跨 dump 走势：MONOTONIC_INCREASING"),
            "{text}"
        );
        // 只有两侧都在的档才给差值，缺侧读作「没再出现」而不是 0
        assert!(text.contains("BASELINE_ONLY"), "{text}");

        let json: serde_json::Value = serde_json::from_str(&MemoryReport::new(&r).json()).unwrap();
        assert_eq!(json["header_timestamp_ms"], 1_700_000_060_000u64);
        assert_eq!(json["cross_dump"]["swapped"], false);
        assert_eq!(json["cross_dump"]["histogram"]["baseline_class_count"], 2);

        // 红线：渲染层不得替读者下结论。
        for forbidden in ["确认死锁", "导致了", "必然是", "可以断定", "根因是"] {
            assert!(!text.contains(forbidden), "出现结论词 {forbidden}：{text}");
        }
    }

    /// 基线侧时刻反而更晚时必须当场说出来，而不是悄悄换序。
    #[test]
    fn a_swapped_pair_is_disclosed_in_the_markdown() {
        let late = MemorySnapshot {
            label: "late.hprof".into(),
            captured_at_ms: Some(200),
            histogram: vec![histo("com/x/A", 5, 50)],
            candidates: Vec::new(),
            reachability: None,
            comparability: jpa_domain::profile::ComparabilityVerdict::Comparable,
        };
        let early = MemorySnapshot {
            label: "early.hprof".into(),
            captured_at_ms: Some(100),
            histogram: vec![histo("com/x/A", 7, 70)],
            candidates: Vec::new(),
            reachability: None,
            comparability: jpa_domain::profile::ComparabilityVerdict::Comparable,
        };
        let diff = timeline::diff_snapshots(&late, &early);
        assert!(diff.swapped);
        let mut r = sample();
        r.cross_dump = Some(CrossDumpSection::new(&diff, None));
        let text = MemoryReport::new(&r).markdown();
        assert!(text.contains("未换序"), "{text}");
        // 拿不到图计数时走势段不进 JSON，而不是给一张空表。
        let json: serde_json::Value = serde_json::from_str(&MemoryReport::new(&r).json()).unwrap();
        assert!(
            json["cross_dump"].get("reachability").is_none(),
            "None 不得被序列化成空段：{json}"
        );
    }

    /// **M4**：空观察集不进 JSON（单次快照的输出体逐字节不变），
    /// 但人读侧必须把「沉默 ≠ 正常」说出来——否则「本节没报」会被读成「没有异常」。
    #[test]
    fn an_empty_singleton_section_is_absent_from_json_yet_explained_in_markdown() {
        let r = sample();
        let json: serde_json::Value = serde_json::from_str(&MemoryReport::new(&r).json()).unwrap();
        assert!(
            json.get("singleton_observations").is_none(),
            "空集不得被序列化成 `[]` 占位：{json}"
        );
        let text = MemoryReport::new(&r).markdown();
        assert!(text.contains("## 单例类实例数观察"), "{text}");
        assert!(text.contains("未列出不等于实例数正常"), "{text}");
    }

    /// **M4** 的分离纪律：咨询段与候选段各说各话，字段集不相交。
    #[test]
    fn singleton_observations_never_join_the_leak_candidates() {
        let mut r = sample();
        r.singleton_observations.push(SingletonObservation {
            class_name: "com.fasterxml.jackson.databind.ObjectMapper".into(),
            instance_count: 32,
            expected_max: 4,
            rationale: "JSON 序列化器通常单例（线程安全，按应用一份）",
            source: RuleSource::Builtin,
            overridden_builtin_max: None,
        });
        let leak_before = r.leak_candidates.len();
        let json: serde_json::Value = serde_json::from_str(&MemoryReport::new(&r).json()).unwrap();
        let rows = json["singleton_observations"]
            .as_array()
            .expect("观察集进 JSON");
        assert_eq!(rows.len(), 1);
        assert_eq!(
            json["leak_candidates"].as_array().unwrap().len(),
            leak_before,
            "两段不得互相注入"
        );
        // 观察行只带事实字段：候选的判定字段一个都不许出现。
        for key in [
            "heuristic",
            "confidence",
            "obj_id",
            "reason",
            "disproof",
            "retained_bytes",
        ] {
            assert!(
                rows[0].get(key).is_none(),
                "观察行混进候选字段 {key}：{}",
                rows[0]
            );
        }
        assert_eq!(rows[0]["instance_count"], 32);
        assert_eq!(rows[0]["expected_max"], 4);
        // v6 新增的两列：`source` 无条件在，`overridden_builtin_max` 受 skip 控制。
        assert_eq!(rows[0]["source"], "BUILTIN");
        assert!(
            rows[0].get("overridden_builtin_max").is_none(),
            "未覆盖时不得给出 null 占位：{}",
            rows[0]
        );

        let text = MemoryReport::new(&r).markdown();
        let section = text.find("## 单例类实例数观察").expect("咨询段存在");
        let leak = text.find("## 泄漏候选").expect("候选段存在");
        assert!(section < leak, "咨询段在候选段之前");
        let body = &text[section..leak];
        assert!(
            body.contains("com.fasterxml.jackson.databind.ObjectMapper"),
            "{body}"
        );
        assert!(body.contains("咨询性对照"), "{body}");
        // 措辞纪律：本段不得自带判定语气（候选段的反证文字里含「合法缓存」，故只约束本段）。
        for forbidden in ["内存泄漏", "确认泄漏", "缺陷", "错误", "必然是"] {
            assert!(
                !body.contains(forbidden),
                "咨询段出现判定词 {forbidden}：{body}"
            );
        }
    }

    /// **M4 跨项目化**：来源列与补充规则回显必须同时出现在两个出口——
    /// 读者光看「上限 16」无法知道这个 16 是我们定的还是他自己定的。
    #[test]
    fn the_source_column_and_the_echoed_rules_reach_both_outputs() {
        let mut r = sample();
        r.singleton_rules_extra = vec![
            "org.redisson.Redisson=4".into(),
            "!com.zaxxer.hikari.HikariDataSource=16".into(),
        ];
        r.singleton_observations.push(SingletonObservation {
            class_name: "org.redisson.Redisson".into(),
            instance_count: 12,
            expected_max: 4,
            rationale: "调用方补充的单例类规则（内置表外）",
            source: RuleSource::User,
            overridden_builtin_max: None,
        });
        r.singleton_observations.push(SingletonObservation {
            class_name: "com.zaxxer.hikari.HikariDataSource".into(),
            instance_count: 20,
            expected_max: 16,
            rationale: "数据源按库一份；`javax.sql.DataSource` 是接口，直方图里只有实现类那一档",
            source: RuleSource::UserOverride,
            overridden_builtin_max: Some(8),
        });

        let json: serde_json::Value = serde_json::from_str(&MemoryReport::new(&r).json()).unwrap();
        assert_eq!(json["singleton_rules_extra"].as_array().unwrap().len(), 2);
        let rows = json["singleton_observations"].as_array().expect("观察段在");
        assert_eq!(rows[0]["source"], "USER");
        assert_eq!(rows[1]["source"], "USER_OVERRIDE");
        assert_eq!(rows[1]["overridden_builtin_max"], 8, "内置基线不得丢");

        let text = MemoryReport::new(&r).markdown();
        let leak = text.find("## 泄漏候选").expect("候选段存在");
        let body = &text[text.find("## 单例类实例数观察").expect("咨询段")..leak];
        assert!(
            body.contains(
                "补充规则：org.redisson.Redisson=4, !com.zaxxer.hikari.HikariDataSource=16"
            ),
            "{body}"
        );
        assert!(body.contains("| 来源 |"), "表头没有来源列：{body}");
        assert!(body.contains("补充（覆盖内置 8）"), "{body}");
        // 回显行与表格之间必须空一行，否则表格被当成列表项的懒惰续行。
        assert!(
            body.contains("\n\n| # | class_name |"),
            "补充规则行与表格之间缺空行：{body}"
        );
        // 措辞纪律不因为多了一列而破。
        for forbidden in ["内存泄漏", "确认泄漏", "缺陷", "错误", "必然是"] {
            assert!(
                !body.contains(forbidden),
                "咨询段出现判定词 {forbidden}：{body}"
            );
        }
    }
}
